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

#[derive(Default)]
struct CmeHistoryFixture {
    requests: Vec<HistoryCollectionRequest>,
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
            .map(|offset| SESSION_CLOSE + 60 * offset + 60 * period)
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
    let mut cache = RithmicBarCache::with_directory(None);
    let incomplete = control
        .iter()
        .copied()
        .filter(|bar| bar.exchange_timestamp_seconds != i64::from(MISSING_OPEN))
        .collect::<Vec<_>>();
    let instrument = installed(1);
    cache.store_closed(
        &instrument.venue_id,
        &instrument.provider_symbol,
        60,
        (2, 0),
        &incomplete,
    );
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
