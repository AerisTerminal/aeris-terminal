// Deterministic coordinator replay through commands, the real registry, and consumer output.
use super::{boundary::Boundary, *};
use crate::engine::fence::{Epoch, ProviderTag};
use crate::market_service::{
    HistoryRequest, ProviderDemand,
    provider_session::{ProviderEventSink, ProviderSession, ProviderSessionError},
};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::Duration,
};

const MAX_REPLAY_REQUESTS: usize = 128;

#[derive(Default)]
struct Transcript {
    connects: Vec<u64>,
    history: VecDeque<HistoryRequest>,
    demands: Vec<ProviderDemand>,
}

struct ScriptedRegistry(Arc<Mutex<Transcript>>);

impl ProviderSession for ScriptedRegistry {
    fn adapter_retries_transport(&self) -> bool {
        true
    }
    fn connect(
        &self,
        epoch: Epoch<ProviderTag>,
        _: ProviderEventSink,
    ) -> Result<bool, ProviderSessionError> {
        self.0
            .lock()
            .expect("transcript")
            .connects
            .push(epoch.get().get());
        Ok(true)
    }

    fn rebind(
        &self,
        epoch: Epoch<ProviderTag>,
        sink: ProviderEventSink,
    ) -> Result<bool, ProviderSessionError> {
        self.connect(epoch, sink)
    }

    fn apply_demand(&self, demand: &ProviderDemand) -> Result<bool, ProviderSessionError> {
        self.0
            .lock()
            .expect("transcript")
            .demands
            .push(demand.clone());
        Ok(true)
    }

    fn request_history(&self, request: HistoryRequest) -> Result<bool, ProviderSessionError> {
        let mut transcript = self.0.lock().expect("transcript");
        if transcript.history.len() == MAX_REPLAY_REQUESTS {
            return Ok(false);
        }
        transcript.history.push_back(request);
        Ok(true)
    }

    fn release_idle(&self) -> Result<bool, ProviderSessionError> {
        Ok(true)
    }

    fn shutdown(&self) {}
}

enum ReplayStep {
    Demand(BarSeriesKey, u64),
    Seed(Vec<MarketBar>, MarketBar),
    Trade(u64, i64),
    Advance(Duration),
}

struct ReplayHarness {
    boundary: Boundary,
    transcript: Arc<Mutex<Transcript>>,
}

impl ReplayHarness {
    fn new() -> Self {
        let mut boundary = Boundary::new();
        let transcript = Arc::new(Mutex::new(Transcript::default()));
        boundary.register_replay_session(Box::new(ScriptedRegistry(Arc::clone(&transcript))));
        Self {
            boundary,
            transcript,
        }
    }

    fn run(&mut self, steps: impl IntoIterator<Item = ReplayStep>) {
        for step in steps {
            match step {
                ReplayStep::Demand(series, epoch) => self.boundary.demand(series, epoch),
                ReplayStep::Seed(bars, forming) => {
                    let request = self
                        .transcript
                        .lock()
                        .expect("transcript")
                        .history
                        .pop_front()
                        .expect("seed was requested");
                    self.boundary.complete(request, bars, Some(forming));
                }
                ReplayStep::Trade(sequence, minute) => self.boundary.trade(sequence, minute),
                ReplayStep::Advance(duration) => self.boundary.advance(duration),
            }
        }
    }

    fn requests(&self) -> Vec<HistoryRequest> {
        self.transcript
            .lock()
            .expect("transcript")
            .history
            .iter()
            .cloned()
            .collect()
    }
}

fn switch_replay_series(harness: &mut ReplayHarness, first: &BarSeriesKey) -> BarSeriesKey {
    let mut second_instrument = instrument();
    second_instrument.instrument_id = "instrument:rithmic:CME:ESU6".into();
    second_instrument.provider_symbol = "ESU6".into();
    second_instrument.display_symbol = "ES Sep 2026".into();
    second_instrument.entitlement_id = "rithmic-test:CME:ESU6".into();
    harness.boundary.install(second_instrument.clone());
    let mut second = first.clone();
    second.instrument_id = second_instrument.instrument_id;
    second.entitlement_id = second_instrument.entitlement_id;
    for epoch in 1..=50 {
        let selected = if epoch % 2 == 0 { &second } else { first };
        harness.run([ReplayStep::Demand(selected.clone(), epoch)]);
        if epoch > 1 {
            let retired = if epoch % 2 == 0 { first } else { &second };
            let mut trade = rithmic_trade_for_series(
                retired,
                1_000 + epoch,
                (1_000 + i64::try_from(epoch).expect("bounded replay selection")) * 60_000_000_000,
            );
            trade.metadata.session_generation = 1;
            harness
                .boundary
                .provider_event(RithmicRealtimeEvent::Trade(1, trade));
        }
    }
    second
}

#[test]
fn replay_switch_storm() {
    let mut harness = ReplayHarness::new();
    let first = harness.boundary.series();
    let second = switch_replay_series(&mut harness, &first);
    let requests = harness.requests();
    assert_eq!(
        requests.len(),
        50,
        "every selection leaves history in flight"
    );
    let current = requests.last().expect("final request").clone();
    for request in requests.iter().take(requests.len() - 1) {
        harness
            .boundary
            .complete(request.clone(), minute_bars(1_000, 2), None);
    }
    harness.boundary.complete(current, minute_bars(0, 3), None);
    let events = harness.boundary.events();
    let final_snapshots = events
        .iter()
        .filter_map(|event| match event {
            MarketRuntimeEvent::SeriesSnapshot(snapshot)
                if snapshot.generation == generation(50) =>
            {
                Some(snapshot)
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    assert!(!final_snapshots.is_empty(), "final selection must publish");
    assert!(
        final_snapshots.iter().all(|publication| {
            publication.snapshot.series == second
                && publication
                    .snapshot
                    .bars
                    .iter()
                    .map(|bar| bar.exchange_timestamp_unix_nanos)
                    .collect::<Vec<_>>()
                    == vec![0, 60_000_000_000, 120_000_000_000]
        }),
        "retired history and live data must not enter the final binding"
    );
    assert!(events.iter().all(|event| match event {
        MarketRuntimeEvent::SeriesUpdate(update) if update.generation == generation(50) =>
            update.series == second
                && update.bar.exchange_timestamp_unix_nanos < 1_000 * 60_000_000_000,
        _ => true,
    }));
    assert_eq!(
        harness
            .transcript
            .lock()
            .expect("unpoisoned test lock")
            .connects
            .len(),
        1,
        "switching selections must not reconnect the provider"
    );
}

fn replace_replay_transport(harness: &mut ReplayHarness) {
    let current = harness.boundary.registry_epoch();
    harness.boundary.coordinator.handle_bound_provider_event(
        crate::market_service::provider_event::ProviderEvent {
            provider: "rithmic",
            generation: harness
                .boundary
                .coordinator
                .provider_registry
                .epoch("rithmic")
                .expect("epoch"),
            wire_generation: current,
            kind: crate::market_service::provider_event::ProviderEventKind::TransportReplaced,
        },
    );
    assert_eq!(harness.boundary.registry_epoch(), current + 1);
    let epoch = harness
        .boundary
        .coordinator
        .provider_registry
        .epoch("rithmic")
        .expect("epoch");
    connect_replay_epoch(harness, epoch, current + 1);
    harness.boundary.tick();
}
fn connect_replay_epoch(
    harness: &mut ReplayHarness,
    new_epoch: Epoch<ProviderTag>,
    wire_generation: u64,
) {
    for kind in [
        crate::market_service::provider_event::ProviderEventKind::Connecting,
        crate::market_service::provider_event::ProviderEventKind::Connected,
    ] {
        harness.boundary.coordinator.handle_bound_provider_event(
            crate::market_service::provider_event::ProviderEvent {
                provider: "rithmic",
                generation: new_epoch,
                wire_generation,
                kind,
            },
        );
    }
}

#[test]
fn replay_reseed_during_live_flow() {
    let mut harness = ReplayHarness::new();
    harness.run([
        ReplayStep::Demand(harness.boundary.series(), 1),
        ReplayStep::Seed(minute_bars(0, 3), minute_bars(3, 1)[0]),
        ReplayStep::Trade(1, 3),
        ReplayStep::Advance(Duration::from_secs(1)),
    ]);
    harness.boundary.events();
    replace_replay_transport(&mut harness);
    harness.run([ReplayStep::Seed(minute_bars(0, 4), minute_bars(4, 1)[0])]);
    harness.run([ReplayStep::Trade(6, 4)]);
    let events = harness.boundary.events();
    assert_contiguous_replay_history(&events);
    let forming = events
        .iter()
        .filter_map(|event| match event {
            MarketRuntimeEvent::SeriesUpdate(update) if update.forming => Some(update),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(forming.len(), 1, "one live forming bar follows reconnect");
    assert_eq!(
        forming[0].bar.exchange_timestamp_unix_nanos,
        4 * 60_000_000_000
    );
    let series = harness.boundary.series();
    let live = harness
        .boundary
        .coordinator
        .series
        .trade_lifecycle(&series)
        .expect("trade lifecycle");
    assert!(matches!(
        live.state(),
        crate::market_service::lifecycle::SeriesState::Live { .. }
    ));
    assert_eq!(
        live.trade_model()
            .expect("trade_model should be present")
            .forming_tail_sequence,
        live.trade_model()
            .expect("trade model")
            .bars
            .last()
            .map(|bar| bar.source_sequence)
    );
    assert_eq!(
        harness
            .transcript
            .lock()
            .expect("unpoisoned test lock")
            .connects
            .len(),
        2
    );
}

#[test]
fn replay_handoff_matches_continuous_feed_with_late_seed_overlap() {
    let active_open = 180_000_000_000;
    let first = (active_open + 250_000_000, 104, 3);
    let second = (active_open + 750_000_000, 99, 2);
    let after_boundary = (active_open + 1_000_000_000, 108, 5);
    let last = (active_open + 2_500_000_000, 103, 7);
    let (mut continuous, request) = setup_overlap_replay();
    continuous.complete(request, minute_bars(0, 3), None);
    deliver_overlap_trades(&mut continuous, [first, second, after_boundary, last]);

    let (mut switched, request) = setup_overlap_replay();
    // The same seed-covered print can be delivered with a later ingestion
    // ordinal than the first uncovered live print.
    deliver_overlap_trades(&mut switched, [first, after_boundary, second, last]);
    let mut forming = minute_bars(3, 1)[0];
    (
        forming.open,
        forming.high,
        forming.low,
        forming.close,
        forming.volume,
    ) = (104, 104, 99, 99, 5);
    switched.coordinator.history_completed(
        &request.ticket,
        request.provider_generation,
        request.range,
        Ok(HistorySnapshot {
            price_scale: 2,
            quantity_scale: 0,
            bars: minute_bars(0, 3),
            forming: Some(FormingBar {
                bar: forming,
                trades: None,
            }),
            handoff_boundary_unix_nanos: Some(after_boundary.0 - 1),
            backwards_exhausted: false,
        }),
    );
    switched.tick();

    let expected = settled_overlap_replay(&continuous);
    assert_eq!(expected.last().expect("forming candle").volume, 17);
    assert_eq!(settled_overlap_replay(&switched), expected);
}

#[test]
fn replay_preserves_uncertain_native_prints_until_the_provider_closes_the_bucket() {
    let (mut boundary, request) = setup_overlap_replay();
    let mut native = minute_bars(3, 1)[0];
    native.volume = 5;
    boundary.coordinator.history_completed(
        &request.ticket,
        request.provider_generation,
        request.range,
        Ok(HistorySnapshot {
            price_scale: 2,
            quantity_scale: 0,
            bars: minute_bars(0, 3),
            forming: Some(FormingBar {
                bar: native,
                trades: None,
            }),
            handoff_boundary_unix_nanos: Some(native.exchange_timestamp_unix_nanos - 1),
            backwards_exhausted: false,
        }),
    );
    let live = &boundary.series();
    let next_open = 240_000_000_000;
    let print = |ordinal, at, price, quantity| {
        let mut trade = rithmic_trade_for_series(live, ordinal, at);
        trade.price = price;
        trade.quantity = quantity;
        RithmicRealtimeEvent::Trade(1, trade)
    };
    boundary.provider_event(print(1, 181_000_000_000, 104, 3));
    assert_eq!(
        settled_overlap_replay(&boundary)
            .last()
            .expect("native bar")
            .volume,
        5
    );
    boundary.provider_event(print(2, next_open, 109, 2));
    boundary.provider_event(print(3, next_open + 1_000_000_000, 111, 4));
    let recovery = boundary.history_request();
    let mut history = minute_bars(0, 4);
    history.last_mut().expect("closed bar").volume = 8;
    boundary.complete(recovery, history, None);
    let bars = settled_overlap_replay(&boundary);
    assert_eq!(
        bars[3].volume, 8,
        "only the provider closes the opaque candle"
    );
    let live_bar = bars.last().expect("newly formed bar");
    assert_eq!(
        (
            live_bar.exchange_timestamp_unix_nanos,
            live_bar.open,
            live_bar.close,
            live_bar.volume
        ),
        (next_open, 109, 111, 6)
    );
}

fn setup_overlap_replay() -> (Boundary, HistoryRequest) {
    let mut boundary = Boundary::new();
    boundary.demand(boundary.series(), 1);
    let request = boundary.history_request();
    (boundary, request)
}

fn deliver_overlap_trades(boundary: &mut Boundary, prints: [(i64, i64, i64); 4]) {
    for (index, (at, price, quantity)) in prints.into_iter().enumerate() {
        let mut trade = rithmic_trade_for_series(
            &boundary.series(),
            u64::try_from(index + 1).expect("fixture ordinal"),
            at,
        );
        trade.price = price;
        trade.quantity = quantity;
        boundary.provider_event(RithmicRealtimeEvent::Trade(1, trade));
    }
}

fn settled_overlap_replay(boundary: &Boundary) -> Vec<MarketBar> {
    boundary
        .coordinator
        .engine
        .series_snapshot(&boundary.series())
        .expect("canonical chart series")
        .bars
        .to_vec()
}

#[test]
fn replay_stale_epoch_completion() {
    let mut harness = ReplayHarness::new();
    harness.run([ReplayStep::Demand(harness.boundary.series(), 1)]);
    let stale = harness.requests().pop().expect("first epoch request");
    let old_epoch = stale.ticket.provider;
    let epoch = harness
        .boundary
        .coordinator
        .provider_registry
        .epoch("rithmic")
        .expect("epoch");
    harness.boundary.coordinator.handle_bound_provider_event(
        crate::market_service::provider_event::ProviderEvent {
            provider: "rithmic",
            generation: epoch,
            wire_generation: epoch.get().get(),
            kind: crate::market_service::provider_event::ProviderEventKind::TransportReplaced,
        },
    );
    harness.boundary.tick();
    let new_epoch = harness
        .boundary
        .coordinator
        .provider_registry
        .epoch("rithmic")
        .expect("epoch");
    assert_ne!(old_epoch, new_epoch);
    connect_replay_epoch(&mut harness, new_epoch, epoch.get().get() + 1);
    harness.boundary.tick();
    let fresh = harness
        .requests()
        .pop()
        .expect("reconnected history request");
    assert_eq!(fresh.ticket.provider, new_epoch);
    harness
        .boundary
        .complete(fresh, minute_bars(0, 3), Some(minute_bars(3, 1)[0]));
    harness.boundary.events();
    let coordinator = &harness.boundary.coordinator;
    let before = coordinator
        .engine
        .series_snapshot(&harness.boundary.series())
        .expect("new epoch seeded the current series");
    let drops = coordinator.provider_epochs.stale_counts();
    harness
        .boundary
        .complete(stale, minute_bars(1_000, 3), None);
    let coordinator = &harness.boundary.coordinator;
    assert_eq!(
        coordinator
            .engine
            .series_snapshot(&harness.boundary.series()),
        Some(before)
    );
    assert_eq!(coordinator.provider_epochs.stale_counts().1, drops.1 + 1);
    assert!(!harness.boundary.events().iter().any(|event| matches!(
        event,
        MarketRuntimeEvent::SeriesSnapshot(_) | MarketRuntimeEvent::SeriesUpdate(_)
    )));
}

fn inject_sequence_gap(harness: &mut ReplayHarness) {
    use crate::market_service::provider_event::{
        ProviderEvent, ProviderEventKind, ProviderFault, ProviderFaultKind,
    };
    let epoch = harness
        .boundary
        .coordinator
        .provider_registry
        .epoch("rithmic")
        .expect("epoch");
    harness
        .boundary
        .coordinator
        .handle_bound_provider_event(ProviderEvent {
            provider: "rithmic",
            generation: epoch,
            wire_generation: 1,
            kind: ProviderEventKind::recovering_from_fault(ProviderFault {
                kind: ProviderFaultKind::SequenceGap,
                auto_recovers: true,
                detail: "Sequence gap",
            }),
        });
    assert!(matches!(
        harness
            .boundary
            .coordinator
            .series
            .trade_lifecycle(&harness.boundary.series())
            .expect("trade lifecycle")
            .state(),
        crate::market_service::lifecycle::SeriesState::Recovering {
            reason: crate::market_service::lifecycle::RecoveryReason::SequenceGap,
            ..
        }
    ));
}

#[test]
fn replay_gap_recovery() {
    let mut harness = ReplayHarness::new();
    harness.run([
        ReplayStep::Demand(harness.boundary.series(), 1),
        ReplayStep::Seed(minute_bars(0, 3), minute_bars(3, 1)[0]),
    ]);
    harness.boundary.events();
    inject_sequence_gap(&mut harness);
    harness.boundary.tick();
    harness.run([ReplayStep::Seed(minute_bars(0, 4), minute_bars(4, 1)[0])]);
    harness
        .boundary
        .provider_event(RithmicRealtimeEvent::Connected(1));
    harness.run([ReplayStep::Trade(6, 4)]);
    let events = harness.boundary.events();
    assert_contiguous_replay_history(&events);
    let series = harness.boundary.series();
    let live = harness
        .boundary
        .coordinator
        .series
        .trade_lifecycle(&series)
        .expect("trade lifecycle");
    assert!(matches!(
        live.state(),
        crate::market_service::lifecycle::SeriesState::Live { .. }
    ));
    let model = live.trade_model().expect("trade_model should be present");
    assert_eq!(
        model.forming_tail_sequence,
        model.bars.last().map(|bar| bar.source_sequence)
    );
    assert_eq!(
        model.bars.len(),
        5,
        "four completed periods and one forming tail"
    );
    assert!(
        model
            .bars
            .windows(2)
            .all(|pair| pair[1].exchange_timestamp_unix_nanos
                - pair[0].exchange_timestamp_unix_nanos
                == 60_000_000_000),
        "the trade lifecycle has zero interior gaps"
    );
}

/// Folds the newest covering snapshot and the tail updates after it into the
/// consumer's view. A covering snapshot may still carry the forming tail the
/// consumer was already shown; the reseed's own forming bar then appends after
/// it, so the view is four contiguous completed periods and one forming bar.
fn assert_contiguous_replay_history(events: &[MarketRuntimeEvent]) {
    let start = events
        .iter()
        .rposition(|event| matches!(event, MarketRuntimeEvent::SeriesSnapshot(_)))
        .expect("recovery publishes completed history");
    let MarketRuntimeEvent::SeriesSnapshot(publication) = &events[start] else {
        unreachable!("rposition matched a snapshot");
    };
    let mut view = publication.snapshot.bars.to_vec();
    let mut forming = publication.snapshot.forming;
    for event in &events[start + 1..] {
        let MarketRuntimeEvent::SeriesUpdate(update) = event else {
            continue;
        };
        match update.operation {
            crate::engine::SeriesTailOperation::Append => view.push(update.bar),
            crate::engine::SeriesTailOperation::Revise => {
                *view.last_mut().expect("a revision follows a bar") = update.bar;
            }
        }
        forming = update.forming;
    }
    assert!(
        forming,
        "the consumer view ends on one forming bar: {view:?}"
    );
    assert_eq!(view.len(), 5, "four completed periods and one forming bar");
    assert!(
        view.windows(2)
            .all(|pair| pair[1].exchange_timestamp_unix_nanos
                - pair[0].exchange_timestamp_unix_nanos
                == 60_000_000_000
                && pair[1].source_sequence > pair[0].source_sequence),
        "the consumer view has zero interior gaps: {view:?}"
    );
}

#[test]
fn replay_sanitized_public_fixture() {
    let fixture: serde_json::Value = serde_json::from_str(include_str!(
        "../../../tests/fixtures/replay/hyperliquid_candles.json"
    ))
    .expect("public fixture JSON");
    let bars = fixture["candles"].as_array().expect("candle array");
    assert!(
        bars.windows(2)
            .all(|pair| pair[1]["t"].as_i64().expect("as i64")
                - pair[0]["t"].as_i64().expect("as i64")
                == 60_000)
    );
}

#[test]
fn replay_day3_round_trip() {
    use aeris_contracts::{SeriesCadence, SeriesKey};
    use aeris_market_data::{BarPeriod, ChartInterval};
    for (cadence, value, period) in [
        (
            SeriesCadence::FixedSeconds,
            259_200,
            BarPeriod::time(259_200).expect("valid bar period"),
        ),
        (
            SeriesCadence::SessionDays,
            3,
            BarPeriod::session(3).expect("BarPeriod::session should succeed"),
        ),
    ] {
        let series = SeriesKey {
            cadence: cadence.into(),
            cadence_value: value,
            ..Default::default()
        };
        assert_eq!(
            crate::cadence::legacy_interval(&series),
            Some(ChartInterval::Day3)
        );
        assert_eq!(crate::cadence::legacy_series_period(&series), Some(period));
        assert_eq!(
            crate::cadence::persisted_interval(ChartInterval::Day3.label()),
            Some(ChartInterval::Day3)
        );
    }
}

fn utc_ms(text: &str) -> i64 {
    chrono::DateTime::parse_from_rfc3339(text)
        .expect("chrono::DateTime::parse_from_rfc3339 should succeed")
        .timestamp_millis()
}

#[test]
fn replay_cme_roll_across_dst() {
    use crate::market_service::calendar::{CalendarSource, ExchangeRule, MarketCalendarService};
    let mut calendar = MarketCalendarService::default();
    calendar.insert(
        "future".into(),
        CalendarSource::ExchangeRule(ExchangeRule::CmeGlobex),
    );
    for (before, roll, after) in [
        (
            "2026-02-08T22:59:00Z",
            "2026-02-08T23:00:00Z",
            "2026-02-08T23:01:00Z",
        ),
        (
            "2026-03-08T21:59:00Z",
            "2026-03-08T22:00:00Z",
            "2026-03-08T22:01:00Z",
        ),
        (
            "2026-11-01T22:59:00Z",
            "2026-11-01T23:00:00Z",
            "2026-11-01T23:01:00Z",
        ),
    ] {
        let prior = calendar
            .session_window("future", utc_ms(before))
            .expect("session window");
        let next = calendar
            .session_window("future", utc_ms(after))
            .expect("session window");
        assert_eq!(prior.open_utc_ms, utc_ms(roll));
        assert_eq!(next.open_utc_ms, utc_ms(roll));
        assert_eq!(
            calendar.phase("future", utc_ms(before)),
            aeris_instruments::SessionPhase::Closed
        );
        assert_eq!(
            calendar.phase("future", utc_ms(after)),
            aeris_instruments::SessionPhase::Open
        );
    }
}

#[test]
fn replay_non_cme_calendar_resolution() {
    use crate::market_service::calendar::{CalendarSource, MarketCalendarService};
    use aeris_instruments::{CalendarSourceKind, SessionPhase};
    let mut calendar = MarketCalendarService::default();
    calendar.insert("public".into(), CalendarSource::AlwaysOpen);
    assert_eq!(
        calendar.phase("public", utc_ms("2026-10-18T12:00:00Z")),
        SessionPhase::AlwaysOpen
    );
    assert_eq!(
        calendar.source_kind("public"),
        CalendarSourceKind::AlwaysOpen
    );
    assert_eq!(
        calendar.phase("unresolved", utc_ms("2026-10-18T12:00:00Z")),
        SessionPhase::Unknown
    );
    let fx = crate::market_service::InstallProviderInstrument {
        instrument_id: "fx".into(),
        contract_metadata: Some(Box::new(aeris_contracts::ProviderContractMetadata {
            session_hours: vec![aeris_contracts::ProviderSessionHours {
                weekday: 1,
                open_seconds: 0,
                close_seconds: 3_600,
                timezone: "UTC".into(),
            }],
            ..Default::default()
        })),
        ..Default::default()
    };
    calendar.resolve(&fx);
    assert_eq!(
        calendar.source_kind("fx"),
        CalendarSourceKind::ContractHours
    );
    assert_eq!(
        calendar.phase("fx", utc_ms("2026-10-19T00:30:00Z")),
        SessionPhase::Open
    );
}

#[test]
fn replay_backoff_schedules() {
    use crate::market_service::{
        clock::ScriptedClock,
        reconnect::{Backoff, ReconnectPolicy, RetryClass, RetryDecision},
    };
    let clock = ScriptedClock::new(42);
    let mut hyperliquid = Backoff::new(ReconnectPolicy::hyperliquid(), &clock, 19);
    let mut repeated = Backoff::new(ReconnectPolicy::hyperliquid(), &clock, 19);
    let mut rithmic = Backoff::new(ReconnectPolicy::rithmic_recovery(), &clock, 19);
    for attempt in 0..10 {
        let upper = Duration::from_millis(500 * (1 << attempt)).min(Duration::from_secs(30));
        let wait = hyperliquid.failure(RetryClass::Transient);
        assert_eq!(wait, repeated.failure(RetryClass::Transient));
        assert!(matches!(wait, RetryDecision::Wait(delay) if delay <= upper));
        let rithmic_wait = rithmic.failure(RetryClass::Transient);
        let rithmic_upper = Duration::from_secs(1 << attempt).min(Duration::from_secs(30));
        assert!(matches!(rithmic_wait, RetryDecision::Wait(delay)
            if delay >= rithmic_upper / 2 && delay <= rithmic_upper));
    }
}

#[test]
fn replay_superseded_generations() {
    use crate::market_service::descriptors::{InstrumentRef, InstrumentRequest, SelectionOutcome};
    let mut harness = ReplayHarness::new();
    let selected = harness.boundary.series();
    let reference = InstrumentRequest::Ref(InstrumentRef {
        provider_id: selected.provider_id,
        instrument_id: selected.instrument_id,
        entitlement_id: selected.entitlement_id,
        query: None,
    });
    assert!(matches!(
        harness.boundary.select(
            2,
            reference.clone(),
            aeris_market_data::ChartInterval::Minute1
        ),
        SelectionOutcome::Selected { .. }
    ));
    assert!(matches!(
        harness
            .boundary
            .select(1, reference, aeris_market_data::ChartInterval::Minute1),
        SelectionOutcome::Failed { .. }
    ));
    assert_eq!(
        harness
            .transcript
            .lock()
            .expect("unpoisoned test lock")
            .connects
            .len(),
        1
    );
}

#[test]
fn replay_overflow_covering_snapshot() {
    let mut boundary = Boundary::new();
    boundary.demand(boundary.series(), 1);
    let request = boundary.history_request();
    boundary.complete(request, minute_bars(0, 3), Some(minute_bars(3, 1)[0]));
    boundary.events();
    for minute in 4..=4 + 1_025 {
        boundary.trade(
            u64::try_from(minute).expect("positive fixture minute"),
            minute,
        );
    }
    assert!(boundary.events().iter().any(|event| matches!(event,
        MarketRuntimeEvent::SeriesSnapshot(snapshot) if snapshot.snapshot.bars.len() > 1_024)));
}

#[test]
fn replay_quote_lease_share_release() {
    use crate::engine::{MarketStream, StreamRequirements};
    let mut harness = ReplayHarness::new();
    let series = harness.boundary.series();
    let engine = &mut harness.boundary.coordinator.engine;
    let (chart, _) = engine
        .acquire_data_lease(&series, StreamRequirements::BARS.with(MarketStream::Quotes))
        .expect("acquire data lease");
    let key = crate::market_service::InstrumentStreamKey {
        provider: series.provider_id.clone(),
        instrument: aeris_instruments::InstrumentId::try_new(series.instrument_id.clone())
            .expect("valid instrument id"),
        entitlement: Some(series.entitlement_id.clone()),
    };
    let trading = engine
        .acquire_instrument_lease(&key, StreamRequirements::NONE.with(MarketStream::Quotes))
        .expect("acquire instrument lease");
    let alert = engine
        .acquire_instrument_lease(&key, StreamRequirements::NONE.with(MarketStream::Quotes))
        .expect("acquire instrument lease");
    assert_eq!(engine.instrument_subscriptions().count(), 1);
    for lease in [chart, trading] {
        assert!(engine.release_data_lease(lease));
        assert_eq!(engine.instrument_subscriptions().count(), 1);
    }
    assert!(engine.release_data_lease(alert));
    assert_eq!(engine.instrument_subscriptions().count(), 0);
}

fn assert_exhausted_series_live(
    harness: &ReplayHarness,
    series: &BarSeriesKey,
    provider_epoch: Epoch<ProviderTag>,
) {
    assert!(
        harness
            .boundary
            .coordinator
            .history
            .coverage(series, provider_epoch)
            .is_some_and(|coverage| coverage.backwards_exhausted)
    );
    assert!(harness.boundary.coordinator.engine.has_subscription(series));
    assert!(
        harness
            .boundary
            .coordinator
            .engine
            .series_snapshot(series)
            .is_some_and(|snapshot| snapshot.bars.len() == 4 && snapshot.forming),
        "three completed periods and the seeded forming bar stay canonical"
    );
    assert!(matches!(
        harness
            .boundary
            .coordinator
            .series
            .trade_lifecycle(series)
            .expect("exhausted series lifecycle")
            .state(),
        crate::market_service::lifecycle::SeriesState::Live { .. }
    ));
}

#[test]
fn replay_history_exhaustion() {
    let mut harness = ReplayHarness::new();
    let series = harness.boundary.series();
    harness.run([ReplayStep::Demand(series.clone(), 1)]);
    let request = harness
        .transcript
        .lock()
        .expect("unpoisoned test lock")
        .history
        .pop_front()
        .expect("pop front");
    let provider_epoch = request.ticket.provider;
    harness
        .boundary
        .complete(request, minute_bars(10, 3), Some(minute_bars(13, 1)[0]));
    harness
        .boundary
        .viewport(1, 0, minute_bars(10, 1)[0].exchange_timestamp_unix_nanos);
    let older = harness
        .transcript
        .lock()
        .expect("unpoisoned test lock")
        .history
        .pop_front()
        .expect("older page");
    assert!(older.range.is_some());
    harness
        .boundary
        .complete_with_exhaustion(older, Vec::new(), None, true);
    assert_exhausted_series_live(&harness, &series, provider_epoch);
    assert!(harness.requests().is_empty());
    harness
        .boundary
        .viewport(1, 0, minute_bars(10, 1)[0].exchange_timestamp_unix_nanos);
    assert!(
        harness.requests().is_empty(),
        "exhausted edge must not request again"
    );
}

fn stall_series() -> BarSeriesKey {
    BarSeriesKey {
        provider_id: "fixture".into(),
        instrument_id: "fixture:EURUSD".into(),
        entitlement_id: "fixture".into(),
        period: aeris_market_data::BarPeriod::time(60)
            .expect("aeris_market_data::BarPeriod::time should succeed"),
        definition_version: 1,
    }
}

fn replay_series_stall(
    phase: aeris_instruments::SessionPhase,
) -> crate::market_service::lifecycle::SeriesState {
    use crate::engine::{
        ProviderGeneration,
        fence::{DemandTag, EpochSequence},
    };
    use crate::market_service::{
        clock::{Clock, ScriptedClock},
        history::tracker::{HistoryTicket, LaneKind},
        lifecycle::{EffectBuf, RecoveryReason, SeriesInput, SeriesLifecycle, StepContext},
    };
    let clock = Arc::new(ScriptedClock::new(
        utc_ms("2026-10-19T00:30:00Z") * 1_000_000,
    ));
    let series = stall_series();
    let provider = EpochSequence::<ProviderTag>::default().next();
    let ticket = HistoryTicket {
        series: series.clone(),
        provider,
        demand: EpochSequence::<DemandTag>::default().next(),
        lane: LaneKind::Current,
        seq: 1,
    };
    let mut lifecycle = SeriesLifecycle::with_clock(
        series,
        ProviderGeneration(provider.get()),
        "EURUSD",
        "1m",
        Arc::<ScriptedClock>::clone(&clock),
    );
    let mut effects = EffectBuf::default();
    for input in [
        SeriesInput::Online(provider),
        SeriesInput::HistoryRequested(&ticket),
        SeriesInput::Seeded(Some(&ticket)),
    ] {
        lifecycle.step(
            input,
            &StepContext {
                clock: clock.as_ref(),
                phase: aeris_instruments::SessionPhase::Open,
                next_transition: None,
            },
            &mut effects,
        );
    }
    assert!(matches!(
        lifecycle.state(),
        crate::market_service::lifecycle::SeriesState::Live { .. }
    ));
    clock.advance(crate::market_service::watchdog::OPEN_STALL_THRESHOLD + Duration::from_secs(1));
    lifecycle.step(
        SeriesInput::Recover(RecoveryReason::StalledWhileOpen),
        &StepContext {
            clock: clock.as_ref(),
            phase,
            next_transition: None,
        },
        &mut effects,
    );
    let _ = clock.monotonic();
    lifecycle.state().clone()
}

#[test]
fn replay_stall_while_open() {
    assert!(matches!(
        replay_series_stall(aeris_instruments::SessionPhase::Open),
        crate::market_service::lifecycle::SeriesState::Recovering { .. }
    ));
}

#[test]
fn replay_stall_while_closed() {
    assert!(matches!(
        replay_series_stall(aeris_instruments::SessionPhase::Closed),
        crate::market_service::lifecycle::SeriesState::Live { .. }
    ));
}

#[test]
fn replay_same_generation_skipped_bucket() {
    replay_interruption(false, false);
}

#[test]
fn replay_same_generation_channel_lag() {
    replay_interruption(true, false);
}

#[test]
fn replay_same_generation_confirmed_empty() {
    replay_interruption(false, true);
}

fn replay_interruption(lag: bool, empty: bool) {
    const OPEN: i64 = 30_000_180; // Friday 11:00 UTC
    const MIN: i64 = 60_000_000_000;
    let mut b = Boundary::new();
    b.advance(Duration::from_secs(10800));
    let mut key = b.series();
    key.period = BarPeriod::time(300).expect("five minutes");
    b.demand(key.clone(), 1);
    b.complete(b.history_request(), minute_bars(OPEN - 5, 1), None);
    let print = |seq, minute| {
        let mut t = rithmic_trade_for_series(&key, seq, (OPEN + minute) * MIN);
        t.price = 110 + minute;
        t.quantity = 3;
        RithmicRealtimeEvent::Trade(1, t)
    };
    b.provider_event(print(1, 0));
    if lag {
        b.trade_loss_after(Duration::from_secs(360));
    }
    let now = if lag { 6 } else { 10 };
    b.provider_event(print(2, now));
    let request = b.history_request();
    assert_eq!(request.provider_generation.0.get(), 1);
    let window = request
        .req_window()
        .range
        .expect("forced overlapping replay");
    assert_eq!(window.start_unix_nanos, OPEN * MIN);
    assert!(window.end_unix_nanos >= (OPEN + now / 5 * 5) * MIN);
    b.provider_event(print(3, now));
    let mut closed = minute_bars(OPEN, 1);
    closed[0].volume = 27;
    if !empty && !lag {
        let mut second = minute_bars(OPEN + 5, 1)[0];
        second.source_sequence = 2;
        closed.push(second);
    }
    let forming = lag.then(|| MarketBar {
        source_sequence: 2,
        volume: 7,
        ..minute_bars(OPEN + 5, 1)[0]
    });
    b.events();
    b.coordinator.history_completed(
        &request.ticket,
        request.provider_generation,
        request.range,
        Ok(HistorySnapshot {
            price_scale: 2,
            quantity_scale: 0,
            bars: closed.clone(),
            forming: forming.map(|bar| FormingBar { bar, trades: None }),
            handoff_boundary_unix_nanos: Some((OPEN + now) * MIN - 1),
            backwards_exhausted: false,
        }),
    );
    assert_repair_reset(&b.events(), lag);
    b.provider_event(print(4, now));
    b.advance(Duration::from_millis(250));
    b.assert_no_history_request();
    let snapshot = b
        .coordinator
        .engine
        .series_snapshot(&key)
        .expect("settled chart");
    assert_repaired_bars(&snapshot.bars, closed, (OPEN + now / 5 * 5) * MIN, lag);
}

fn assert_repair_reset(events: &[MarketRuntimeEvent], lag: bool) {
    let resets: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            MarketRuntimeEvent::SeriesSnapshot(publication) => Some(&publication.snapshot),
            MarketRuntimeEvent::SeriesUpdate(_) => panic!("incremental repair"),
            _ => None,
        })
        .collect();
    assert_eq!(resets.len(), 1);
    assert!(resets[0].forming);
    assert_eq!(
        resets[0].bars.last().expect("reset tail").volume,
        if lag { 13 } else { 6 }
    );
}

fn assert_repaired_bars(bars: &[MarketBar], closed: Vec<MarketBar>, at: i64, lag: bool) {
    assert_eq!(bars.len(), closed.len() + 2);
    for (actual, expected) in bars[1..].iter().zip(closed) {
        assert_eq!(
            *actual,
            MarketBar {
                source_sequence: actual.source_sequence,
                ..expected
            }
        );
    }
    let tail = bars.last().expect("forming bar");
    assert_eq!(tail.exchange_timestamp_unix_nanos, at);
    assert_eq!(
        (tail.open, tail.high, tail.low, tail.close, tail.volume),
        if lag {
            (100, 116, 99, 116, 16)
        } else {
            (120, 120, 120, 120, 9)
        }
    );
}
