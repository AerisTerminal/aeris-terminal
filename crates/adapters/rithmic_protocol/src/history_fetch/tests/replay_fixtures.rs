use super::*;
use crate::{
    BarIdentity, CollectedHistory, DecodedTimeBar, DecodedTimeBarType, HistoryBars,
    HistoryCollectionRequest, HistorySeries, Ohlc, RithmicHistoryAdapterError,
};

// 2026-12-15 16:00 CST, the scheduled weekday maintenance break.
const SESSION_CLOSE: i32 = 1_797_372_000;
const MISSING_OPEN: i32 = SESSION_CLOSE + 75 * 60;
const NOW: u64 = 1_797_372_000 + 132 * 60;
const MOST_RECENT_BARS: usize = 90;
const FORMING_OPEN: i32 = SESSION_CLOSE + 84 * 60;

#[derive(Default)]
struct CmeHistoryFixture {
    requests: Vec<HistoryCollectionRequest>,
    quiet_opens: [i32; 4],
}

impl RithmicHistoryTransport for CmeHistoryFixture {
    fn collect_history(
        &mut self,
        request: HistoryCollectionRequest,
    ) -> Result<CollectedHistory, RithmicHistoryAdapterError> {
        let HistorySeries::Time {
            bar_type: DecodedTimeBarType::Minute,
            period,
        } = request.series
        else {
            return Err(RithmicHistoryAdapterError::InvalidRequest);
        };
        let bars = (-20..0)
            .chain(60..132)
            .filter(|offset| offset % period == 0)
            .map(|offset| SESSION_CLOSE + 60 * offset)
            .filter(|open| period != 1 || !self.quiet_opens.contains(open))
            .map(|open| open + 60 * period)
            .filter(|marker| (request.start_seconds..=request.finish_seconds).contains(marker))
            .take(request.maximum_bars.get())
            .map(|marker| fixture_bar(&request, marker, period))
            .collect();
        self.requests.push(request.clone());
        Ok(CollectedHistory {
            request,
            bars: HistoryBars::Time(bars),
            observed_range: None,
            duplicate_count: 0,
        })
    }
}

fn fixture_bar(request: &HistoryCollectionRequest, marker: i32, period: i32) -> DecodedTimeBar {
    let open = 100.0 + f64::from(marker.rem_euclid(913));
    DecodedTimeBar {
        identity: BarIdentity {
            symbol: request.symbol.clone(),
            exchange: request.exchange.clone(),
        },
        bar_type: DecodedTimeBarType::Minute,
        period: (period * 60).to_string(),
        marker_seconds: marker,
        ohlc: Ohlc {
            open,
            high: open + 1.0,
            low: open - 2.0,
            close: open + 0.25,
        },
        trades: None,
        volume: Some(12 + u64::from(marker.unsigned_abs() % 37)),
        bid_volume: None,
        ask_volume: None,
    }
}

fn plan(interval: ChartInterval) -> PreparedHistoryPlan {
    PreparedHistoryPlan {
        instrument: provider_instrument(&installed(1)).expect("fixture identity"),
        interval,
        replay: replay_envelope(
            interval,
            MOST_RECENT_BARS,
            UNIX_EPOCH + Duration::from_secs(NOW),
        )
        .expect("fixture replay envelope"),
        cache_repairs: Vec::new(),
        maximum_visible_bars: MOST_RECENT_BARS,
    }
}

fn switched_cache(control: &[MarketBar]) -> RithmicHistoryClient {
    let request = plan(ChartInterval::Minute1);
    let instrument = installed(1);
    let mut cache = RithmicBarCache::with_directory(None);
    let hole = i64::from(MISSING_OPEN) * NANOS_PER_SECOND;
    let split = control.partition_point(|bar| bar.exchange_timestamp_unix_nanos < hole);
    for (bars, range) in [
        (
            &control[..split],
            request.replay.range.start_unix_nanos..hole,
        ),
        (
            &control[split + 1..],
            hole + 60 * NANOS_PER_SECOND..request.replay.range.end_unix_nanos,
        ),
    ] {
        cache.store_closed(
            (&instrument.venue_id, &instrument.provider_symbol),
            60,
            (2, 0),
            bars,
            range,
        );
    }
    let mut client = RithmicHistoryClient::new(RithmicLoginRevision::default());
    client.bar_cache = Some(cache);
    client
}

#[test]
fn timeframe_return_repairs_missing_bar_but_keeps_cme_maintenance_close() {
    let mut fixture = CmeHistoryFixture::default();
    let stop = Arc::new(AtomicBool::new(false));
    let (control, _, _) = collect_replay(&mut fixture, &plan(ChartInterval::Minute1), None, &stop)
        .expect("unswitched history");
    let mut client = switched_cache(&control);
    let (other, _, _) = collect_replay(&mut fixture, &plan(ChartInterval::Minute5), None, &stop)
        .expect("switch to five-minute history");
    assert_ne!(other, [] as [MarketBar; 0]);
    fixture.requests.clear();
    let mut returned = plan(ChartInterval::Minute1);
    let cached = client
        .cached_prefix(&mut returned, 60)
        .expect("previous timeframe is cached");
    let (settled, _, _) = collect_replay(&mut fixture, &returned, Some(&cached), &stop)
        .expect("switch back to one-minute history");
    assert_eq!(settled, control, "every timestamp and OHLCV field matches");
    assert!(settled.iter().all(|bar| {
        !(i64::from(SESSION_CLOSE)..i64::from(SESSION_CLOSE) + 3_600)
            .contains(&bar.exchange_timestamp_seconds)
    }));
    let repair = fixture
        .requests
        .iter()
        .find(|request| {
            request.start_seconds <= MISSING_OPEN && request.finish_seconds >= MISSING_OPEN + 60
        })
        .expect("the missing open-session candle was requested");
    assert_eq!(repair.start_seconds, MISSING_OPEN - 60);
    assert_eq!(repair.finish_seconds, MISSING_OPEN + 120);
    assert_eq!(fixture.requests.len(), 2, "tail plus one bounded repair");
}

#[test]
fn verified_span_skips_quiet_minutes_but_fetches_the_unverified_hole() {
    let mut fixture = CmeHistoryFixture {
        quiet_opens: [81, 92, 103, 114].map(|minute| SESSION_CLOSE + 60 * minute),
        ..Default::default()
    };
    let stop = Arc::new(AtomicBool::new(false));
    let (control, _, _) = collect_replay(&mut fixture, &plan(ChartInterval::Minute1), None, &stop)
        .expect("uninterrupted history");
    let mut client = switched_cache(&control);
    let mut returned_bars = Vec::new();
    for expected in [2, 1] {
        collect_replay(&mut fixture, &plan(ChartInterval::Minute5), None, &stop)
            .expect("switch away");
        fixture.requests.clear();
        let mut returned = plan(ChartInterval::Minute1);
        let prefix = client.cached_prefix(&mut returned, 60);
        (returned_bars, _, _) =
            collect_replay(&mut fixture, &returned, prefix.as_deref(), &stop).expect("switch back");
        assert_eq!(
            fixture.requests.len(),
            expected,
            "only the overlap and outstanding holes"
        );
        returned.store_completed(
            client.bar_cache.as_mut().expect("cached"),
            60,
            &returned_bars,
            false,
        );
    }
    assert_eq!(
        returned_bars, control,
        "quiet intervals can't hide the older provider bar"
    );
    assert!(
        returned_bars
            .iter()
            .any(|bar| bar.exchange_timestamp_seconds == i64::from(MISSING_OPEN))
    );
}

struct FormingHistoryFixture {
    completed_second: bool,
}

impl RithmicHistoryTransport for FormingHistoryFixture {
    fn collect_history(
        &mut self,
        request: HistoryCollectionRequest,
    ) -> Result<CollectedHistory, RithmicHistoryAdapterError> {
        let bars = match request.series {
            HistorySeries::Time {
                bar_type: DecodedTimeBarType::Minute,
                period: 1,
            } => {
                let mut bars = vec![fixture_bar(&request, FORMING_OPEN, 1)];
                if !self.completed_second {
                    bars.push(fixture_bar(&request, FORMING_OPEN + 60, 1));
                }
                bars
            }
            HistorySeries::Time {
                bar_type: DecodedTimeBarType::Second,
                period: 1,
            } if self.completed_second => vec![forming_second(&request)],
            HistorySeries::Time {
                bar_type: DecodedTimeBarType::Second,
                period: 1,
            } => return Err(RithmicHistoryAdapterError::IncompleteCoverage),
            _ => return Err(RithmicHistoryAdapterError::InvalidRequest),
        };
        Ok(CollectedHistory {
            request,
            bars: HistoryBars::Time(bars),
            observed_range: None,
            duplicate_count: 0,
        })
    }
}

fn forming_second(request: &HistoryCollectionRequest) -> DecodedTimeBar {
    let mut bar = fixture_bar(request, FORMING_OPEN + 1, 1);
    bar.bar_type = DecodedTimeBarType::Second;
    bar.period = "1".into();
    bar
}

fn forming_fixture_plan() -> PreparedHistoryPlan {
    let mut plan = plan(ChartInterval::Minute1);
    let start = u64::try_from(FORMING_OPEN).expect("positive timestamp");
    plan.replay = replay_envelope(
        ChartInterval::Minute1,
        1,
        UNIX_EPOCH + Duration::from_secs(start + 2),
    )
    .expect("forming replay");
    plan
}

#[test]
fn replay_handoff_covers_quiet_seconds_but_excludes_the_partial_second() {
    let mut plan = forming_fixture_plan();
    let mut window = plan.replay.range;
    window.end_unix_nanos += 500_000_000;
    plan.live_repair(Some(window))
        .expect("overlapping live repair");
    let (_, forming, cutoff) = collect_replay(
        &mut FormingHistoryFixture {
            completed_second: true,
        },
        &plan,
        None,
        &Arc::new(AtomicBool::new(false)),
    )
    .expect("forming history");
    let forming = forming.expect("seeded forming bar");
    assert_eq!(
        forming.bar.exchange_timestamp_seconds,
        i64::from(FORMING_OPEN)
    );
    assert_eq!(cutoff, i64::from(FORMING_OPEN + 2) * NANOS_PER_SECOND - 1);
}

#[test]
fn failed_forming_reconstruction_preserves_the_native_bar_without_claiming_coverage() {
    let (closed, forming, cutoff) = collect_replay(
        &mut FormingHistoryFixture {
            completed_second: false,
        },
        &forming_fixture_plan(),
        None,
        &Arc::new(AtomicBool::new(false)),
    )
    .expect("forming history");
    assert_eq!(
        closed.len(),
        1,
        "a partial must not pose as a closed candle"
    );
    assert_eq!(
        forming
            .expect("native forming bar is retained")
            .bar
            .exchange_timestamp_seconds,
        i64::from(FORMING_OPEN)
    );
    assert_eq!(cutoff, i64::from(FORMING_OPEN) * NANOS_PER_SECOND - 1);
}
