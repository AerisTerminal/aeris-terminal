// Scripted coordinator driver. Fixtures stay here; scenarios observe commands,
// published consumer events, and provider history requests only.
use super::*;

pub(super) struct Boundary {
    pub(super) coordinator: Coordinator<'static>,
    commands: std::sync::mpsc::SyncSender<Command>,
    command_receiver: std::sync::mpsc::Receiver<Command>,
    provider_events: std::sync::mpsc::SyncSender<RithmicRealtimeEvent>,
    provider_requests: std::sync::mpsc::Receiver<crate::rithmic_realtime::RithmicRealtimeControl>,
    history: std::sync::mpsc::Receiver<super::super::super::HistoryRequest>,
    series: BarSeriesKey,
    consumer: ConsumerId,
    provider_generation: u64,
    clock: std::sync::Arc<super::super::super::clock::ScriptedClock>,
}

impl Boundary {
    pub(super) fn resume_after_sleep(&mut self, duration: std::time::Duration) {
        self.clock.advance_wall(duration);
        self.tick();
    }

    pub(super) fn new() -> Self {
        Self::start(true)
    }

    /// A provider session that has begun connecting but has not come online.
    pub(super) fn connecting() -> Self {
        Self::start(false)
    }

    fn start(online: bool) -> Self {
        let clock = std::sync::Arc::new(super::super::super::clock::ScriptedClock::new(
            1_800_000_000_000_000_000,
        ));
        let (coordinator, history, provider_events, provider_requests) = scripted_rithmic_coordinator(
            Arc::<crate::market_service::clock::ScriptedClock>::clone(&clock),
        );
        let (commands, command_receiver) = std::sync::mpsc::sync_channel(32);
        let mut boundary = Self {
            coordinator,
            commands,
            command_receiver,
            provider_events,
            provider_requests,
            history,
            series: series(),
            consumer: consumer(1),
            provider_generation: 1,
            clock,
        };
        boundary.provider_event(RithmicRealtimeEvent::Connecting(1));
        if online {
            boundary.provider_event(RithmicRealtimeEvent::Connected(1));
        }
        boundary.install(instrument());
        let consumer = consumer(1);
        let (reply, received) = std::sync::mpsc::sync_channel(1);
        boundary.command(Command::Attach(client(1), reply));
        received.recv().expect("attach reply").expect("attach succeeds");
        let (reply, received) = std::sync::mpsc::sync_channel(1);
        boundary.command(Command::Register(
            ConsumerIdentity {
                client_id: client(1),
                workspace_id: WorkspaceId(nonzero(1)),
                consumer_id: consumer,
            },
            reply,
        ));
        received.recv().expect("register reply").expect("register succeeds");
        boundary
    }

    pub(super) fn register_replay_session(
        &mut self,
        session: Box<dyn super::super::super::provider_session::ProviderSession>,
    ) {
        self.coordinator.provider_registry.register(
            "rithmic",
            session,
            super::super::super::reconnect::ReconnectPolicy::rithmic_recovery(),
            self.clock.as_ref(),
        );
        assert!(self.coordinator.ensure_provider_connection("rithmic"));
    }

    pub(super) fn advance(&mut self, duration: std::time::Duration) {
        self.clock.advance(duration);
        self.tick();
    }

    pub(super) fn registry_epoch(&self) -> u64 {
        self.coordinator.provider_registry.epoch("rithmic")
            .expect("scripted registry connection").get().get()
    }

    fn command(&mut self, command: Command) {
        self.commands.send(command).expect("bounded coordinator command");
        self.tick();
    }

    pub(super) fn series(&self) -> BarSeriesKey { self.series.clone() }

    pub(super) fn demand(&mut self, series: BarSeriesKey, generation_number: u64) {
        self.demand_with_streams(series, generation_number, StreamRequirements::BARS);
    }

    pub(super) fn demand_with_streams(
        &mut self,
        series: BarSeriesKey,
        generation_number: u64,
        streams: StreamRequirements,
    ) {
        self.demand_for(self.consumer, series, generation_number, streams);
    }

    pub(super) fn demand_for(
        &mut self,
        consumer_id: ConsumerId,
        series: BarSeriesKey,
        generation_number: u64,
        streams: StreamRequirements,
    ) {
        let (reply, received) = std::sync::mpsc::sync_channel(1);
        self.command(Command::Demand(
            client(1), consumer_id, generation(generation_number),
            series, streams, reply,
        ));
        received.recv().expect("demand reply").expect("demand succeeds");
    }

    pub(super) fn replace_alerts(&mut self, alerts: Vec<crate::MarketPriceAlert>) {
        let (reply, received) = std::sync::mpsc::sync_channel(1);
        self.command(Command::ReplacePriceAlerts(client(1), consumer(2), alerts, reply));
        received.recv().expect("alert reply").expect("alerts accepted");
    }

    pub(super) fn register_alert_consumer(&mut self) {
        self.register_consumer(consumer(2));
    }

    pub(super) fn register_consumer(&mut self, consumer_id: ConsumerId) {
        let (reply, received) = std::sync::mpsc::sync_channel(1);
        self.command(Command::Register(
            ConsumerIdentity {
                client_id: client(1),
                workspace_id: WorkspaceId(nonzero(1)),
                consumer_id,
            },
            reply,
        ));
        received.recv().expect("register reply").expect("consumer registers");
    }

    pub(super) fn remove_consumer(&mut self) {
        let (reply, received) = std::sync::mpsc::sync_channel(1);
        self.command(Command::Remove(client(1), self.consumer, reply));
        received.recv().expect("remove reply").expect("consumer removed");
    }

    pub(super) fn viewport(&mut self, generation_number: u64, start: i64, end: i64) {
        let (reply, received) = std::sync::mpsc::sync_channel(1);
        self.command(Command::Viewport(
            client(1), self.consumer, generation(generation_number),
            crate::engine::Viewport::try_new(start, end).expect("valid viewport"), reply,
        ));
        received.recv().expect("viewport reply").expect("viewport accepted");
    }

    pub(super) fn select(
        &mut self,
        generation_number: u64,
        instrument: super::super::super::descriptors::InstrumentRequest,
        interval: aeris_market_data::ChartInterval,
    ) -> super::super::super::descriptors::SelectionOutcome {
        let (reply, received) = std::sync::mpsc::sync_channel(1);
        self.command(Command::SelectAndDemand(
            client(1),
            super::super::super::descriptors::SelectionRequest {
                consumer_id: self.consumer.0.get(),
                generation: generation_number,
                instrument,
                interval,
                streams: StreamRequirements::BARS,
                viewport: None,
            },
            reply,
        ));
        received.recv().expect("selection accepted").expect("transport");
        let outcomes = self.events().into_iter().filter_map(|event| match event {
            MarketRuntimeEvent::SelectionOutcome(outcome) => Some(outcome),
            _ => None,
        }).collect::<Vec<_>>();
        assert_eq!(outcomes.len(), 1, "exactly one selection outcome");
        outcomes.into_iter().next().expect("selection outcome")
    }

    pub(super) fn history_request(&self) -> super::super::super::HistoryRequest {
        self.history.try_recv().expect("provider history request")
    }

    pub(super) fn discard_history_requests(&self) {
        self.history.try_iter().for_each(drop);
    }

    pub(super) fn provider_requests(&self) -> Vec<crate::rithmic_realtime::RithmicRealtimeControl> {
        self.provider_requests.try_iter().collect()
    }

    pub(super) fn complete(
        &mut self,
        request: super::super::super::HistoryRequest,
        bars: Vec<MarketBar>,
        forming: Option<MarketBar>,
    ) {
        self.complete_with_exhaustion(request, bars, forming, false);
    }

    pub(super) fn complete_with_exhaustion(
        &mut self,
        request: super::super::super::HistoryRequest,
        bars: Vec<MarketBar>,
        forming: Option<MarketBar>,
        backwards_exhausted: bool,
    ) {
        self.command(Command::HistoryCompleted(
            request.series,
            request.provider_generation,
            request.range,
            Ok(HistorySnapshot {
                price_scale: 2,
                quantity_scale: 0,
                bars,
                forming: forming.map(|bar| FormingBar { bar, trades: None }),
                handoff_boundary_unix_nanos: Some(180_000_000_000),
                backwards_exhausted,
            }),
            request.ticket,
        ));
    }

    pub(super) fn events(&mut self) -> Vec<MarketRuntimeEvent> {
        self.events_for(self.consumer)
    }

    pub(super) fn events_for(&mut self, consumer_id: ConsumerId) -> Vec<MarketRuntimeEvent> {
        let (reply, received) = std::sync::mpsc::sync_channel(1);
        self.command(Command::DrainClient(client(1), vec![(consumer_id, 256)], reply));
        received.recv().expect("poll reply").expect("poll succeeds")
            .into_iter().map(|(_, event)| event.value).collect()
    }

    pub(super) fn status(&mut self) -> MarketServiceStatus {
        let (reply, received) = std::sync::mpsc::sync_channel(1);
        self.command(Command::Status(reply));
        received.recv().expect("status reply").expect("status succeeds")
    }

    pub(super) fn provider_event(&mut self, event: RithmicRealtimeEvent) {
        if let RithmicRealtimeEvent::Connecting(next) = &event {
            self.provider_generation = *next;
        }
        self.provider_events.send(event).expect("bounded provider event");
        self.tick();
    }

    pub(super) fn trade(&mut self, sequence: u64, minute: i64) {
        self.trade_for(&self.series.clone(), sequence, minute);
    }

    pub(super) fn trade_for(&mut self, series: &BarSeriesKey, sequence: u64, minute: i64) {
        let mut trade = rithmic_trade_for_series(series, sequence, minute * 60_000_000_000);
        trade.metadata.session_generation = self.provider_generation;
        self.provider_event(RithmicRealtimeEvent::Trade(
            self.provider_generation, trade,
        ));
        self.tick();
    }

    pub(super) fn tick(&mut self) {
        assert!(coordinator_turn(
            &mut self.coordinator,
            &self.command_receiver,
            &[(
                super::super::super::RITHMIC_DESCRIPTOR.id,
                super::super::super::RITHMIC_DESCRIPTOR.demand_flush,
            )],
            &std::sync::atomic::AtomicBool::new(false),
            Some(std::time::Duration::ZERO),
        ));
    }

    pub(super) fn install(&mut self, instrument: InstallProviderInstrument) {
        let (reply, received) = std::sync::mpsc::sync_channel(1);
        self.command(Command::InstallProviderInstrument(instrument, reply));
        received.recv().expect("install reply").expect("instrument installs");
    }
}

fn series_publications(events: Vec<MarketRuntimeEvent>) -> Vec<MarketRuntimeEvent> {
    events.into_iter().filter(|event| matches!(
        event,
        MarketRuntimeEvent::SeriesSnapshot(_) | MarketRuntimeEvent::SeriesUpdate(_)
    )).collect()
}

#[test]
fn trade_built_chart_opens_with_its_forming_bar_whether_or_not_the_feed_is_online() {
    for online in [false, true] {
        let mut boundary = if online { Boundary::new() } else { Boundary::connecting() };
        boundary.demand(boundary.series(), 1);
        let request = boundary.history_request();
        let mut forming = minute_bars(3, 1)[0];
        forming.source_sequence = 4;
        forming.close = 101;
        boundary.complete(request, minute_bars(0, 3), Some(forming));
        let opened = series_publications(boundary.events());
        assert!(
            matches!(opened.as_slice(), [
                MarketRuntimeEvent::SeriesSnapshot(snapshot),
                MarketRuntimeEvent::SeriesUpdate(update),
            ] if snapshot.snapshot.bars.len() == 3
                && update.forming
                && update.bar.exchange_timestamp_unix_nanos == 3 * 60_000_000_000
                && update.bar.source_sequence == 4
                && update.bar.close == 101),
            "online={online}: the first publication must carry the forming bar: {opened:?}"
        );
        if !online {
            boundary.provider_event(RithmicRealtimeEvent::Connected(1));
            assert!(
                series_publications(boundary.events()).is_empty(),
                "going online must not republish the forming bar"
            );
        }
        let mut trade =
            rithmic_trade_for_series(&boundary.series(), 1, 3 * 60_000_000_000 + 30_000_000_000);
        trade.metadata.session_generation = 1;
        boundary.provider_event(RithmicRealtimeEvent::Trade(1, trade));
        let live = series_publications(boundary.events());
        assert!(
            matches!(live.as_slice(), [MarketRuntimeEvent::SeriesUpdate(update)]
                if update.forming
                    && update.bar.source_sequence == 4
                    && update.operation == crate::engine::SeriesTailOperation::Revise),
            "online={online}: a live trade revises the one canonical forming bar: {live:?}"
        );
    }
}

#[test]
fn select_and_demand_rejects_invalid_interval_without_retiring_previous_series() {
    use super::super::super::descriptors::{InstrumentRef, InstrumentRequest, SelectionOutcome};

    let mut boundary = Boundary::new();
    let series = boundary.series();
    boundary.demand(series, 1);
    let initial = boundary.history_request();
    boundary.complete(initial, minute_bars(0, 3), Some(minute_bars(3, 1)[0]));
    boundary.events();
    let reference = InstrumentRequest::Ref(InstrumentRef {
        provider_id: "rithmic".into(),
        instrument_id: boundary.series().instrument_id,
        entitlement_id: boundary.series().entitlement_id,
        query: None,
    });
    let failed = boundary.select(2, reference, aeris_market_data::ChartInterval::Day3);
    assert!(matches!(failed, SelectionOutcome::Failed { .. }));
    boundary.trade(1, 4);
    assert!(boundary.events().iter().any(|event| matches!(
        event,
        MarketRuntimeEvent::SeriesUpdate(update) if update.generation == generation(1)
    )));
}

#[test]
fn select_and_demand_resolves_once_and_rejects_retired_generation() {
    use super::super::super::descriptors::{InstrumentRef, InstrumentRequest, SelectionOutcome};

    let mut boundary = Boundary::new();
    let reference = InstrumentRequest::Ref(InstrumentRef {
        provider_id: "rithmic".into(),
        instrument_id: boundary.series().instrument_id,
        entitlement_id: boundary.series().entitlement_id,
        query: None,
    });
    let selected = boundary.select(2, reference.clone(), aeris_market_data::ChartInterval::Minute1);
    assert!(matches!(selected, SelectionOutcome::Selected { generation: selected, .. } if selected == generation(2)));
    let stale = boundary.select(1, reference, aeris_market_data::ChartInterval::Minute1);
    assert!(matches!(stale, SelectionOutcome::Failed { generation: retired, .. } if retired == generation(1)));
    assert_eq!(
        boundary.coordinator.engine.current_demand(boundary.consumer)
            .and_then(|demand| demand.generation),
        Some(generation(2)),
    );
}

#[test]
fn select_and_demand_supersedes_pending_catalog_and_drops_late_callback() {
    use super::super::super::descriptors::{
        InstrumentRef, InstrumentRequest, SelectionError, SelectionOutcome, SelectionRequest,
    };
    let mut boundary = Boundary::new();
    let reference = InstrumentRequest::Ref(InstrumentRef {
        provider_id: "rithmic".into(),
        instrument_id: boundary.series().instrument_id,
        entitlement_id: boundary.series().entitlement_id,
        query: None,
    });
    let pending = SelectionRequest {
        consumer_id: boundary.consumer.0.get(),
        generation: 2,
        instrument: reference.clone(),
        interval: aeris_market_data::ChartInterval::Minute1,
        streams: StreamRequirements::BARS,
        viewport: None,
    };
    boundary.coordinator.command_fences.record(
        boundary.consumer,
        "rithmic".into(),
        super::super::super::CommandKind::Selection,
        pending.generation,
        boundary.coordinator.clock.monotonic(),
    );
    boundary.coordinator.pending_selections.insert(
        boundary.consumer,
        (client(1), pending, "rithmic".into()),
    );
    let (reply, received) = std::sync::mpsc::sync_channel(1);
    boundary.command(Command::SelectAndDemand(client(1), SelectionRequest {
        consumer_id: boundary.consumer.0.get(),
        generation: 3,
        instrument: reference,
        interval: aeris_market_data::ChartInterval::Minute1,
        streams: StreamRequirements::BARS,
        viewport: None,
    }, reply));
    received.recv().expect("accepted").expect("owned consumer");
    let outcomes = boundary.events().into_iter().filter_map(|event| match event {
        MarketRuntimeEvent::SelectionOutcome(outcome) => Some(outcome),
        _ => None,
    }).collect::<Vec<_>>();
    assert!(matches!(outcomes.as_slice(), [
        SelectionOutcome::Failed { generation: first, error: SelectionError::Superseded },
        SelectionOutcome::Selected { generation: last, .. },
    ] if *first == generation(2) && *last == generation(3)));
    boundary.coordinator.handle_catalog_selection(
        boundary.consumer.0.get(), 2, instrument(),
    );
    assert!(boundary.events().into_iter().all(|event|
        !matches!(event, MarketRuntimeEvent::SelectionOutcome(_))));
}

#[test]
fn catalog_symbol_selection_commits_only_after_its_fenced_resolution() {
    use super::super::super::descriptors::{
        InstrumentRequest, SelectionOutcome, SelectionRequest,
    };
    let mut boundary = Boundary::new();
    boundary.demand(boundary.series(), 1);
    let selected = instrument();
    let request = SelectionRequest {
        consumer_id: boundary.consumer.0.get(),
        generation: 2,
        instrument: InstrumentRequest::CatalogSymbol {
            provider_id: selected.provider.clone(),
            symbol: selected.provider_symbol.clone(),
            exchange: selected.venue_id.clone(),
            entitlement_id: selected.entitlement_id.clone(),
            search_generation: 1,
        },
        interval: aeris_market_data::ChartInterval::Minute1,
        streams: StreamRequirements::BARS,
        viewport: None,
    };
    boundary.coordinator.command_fences.record_selection(
        boundary.consumer,
        selected.provider.clone(),
        super::super::super::CommandKind::Selection,
        request.generation,
        boundary.coordinator.clock.monotonic(),
    );
    boundary.coordinator.pending_selections.insert(
        boundary.consumer,
        (client(1), request, selected.provider.clone()),
    );
    assert!(boundary.events().into_iter().all(|event|
        !matches!(event, MarketRuntimeEvent::SelectionOutcome(_))));
    boundary.coordinator.handle_provider_catalog(
        &selected.provider,
        super::super::super::ProviderCatalogEvent::SelectionResolved {
            consumer_id: boundary.consumer.0.get(),
            command_generation: 2,
            instrument: selected.clone(),
        },
    );
    let outcomes = boundary.events().into_iter().filter_map(|event| match event {
        MarketRuntimeEvent::SelectionOutcome(outcome) => Some(outcome),
        _ => None,
    }).collect::<Vec<_>>();
    assert!(matches!(outcomes.as_slice(),
        [SelectionOutcome::Selected { generation: epoch, descriptor, .. }]
            if *epoch == generation(2) && descriptor.instrument.instrument_id == selected.instrument_id));
    boundary.coordinator.handle_provider_catalog(
        &selected.provider,
        super::super::super::ProviderCatalogEvent::SelectionResolved {
            consumer_id: boundary.consumer.0.get(),
            command_generation: 2,
            instrument: selected.clone(),
        },
    );
    assert!(boundary.events().into_iter().all(|event|
        !matches!(event, MarketRuntimeEvent::SelectionOutcome(_))));
}

impl Boundary {
    pub(super) fn trade_loss_after(&mut self, duration: std::time::Duration) {
        self.clock.advance(duration);
        let wake = Box::leak(Box::new(
            crate::market_service::ProviderCoordinatorWake::for_tests(),
        ));
        self.coordinator.providers.wake = Some(wake);
        wake.report_trade_loss("rithmic", self.provider_generation);
        self.tick();
    }

    pub(super) fn assert_no_history_request(&self) {
        assert!(matches!(
            self.history.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Empty)
        ));
    }
}
