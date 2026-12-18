#![cfg(test)]

use super::*;
use crate::market_service::{
    HistorySource, history::run_history_worker, history_instrument_from_install,
};
use aeris_rithmic_protocol_adapter::{
    BarIdentity, CollectedHistory, DecodedTimeBar, DecodedTimeBarType, HistoryBars,
    HistoryCollectionRequest, Ohlc, RithmicHistoryAdapterError, RithmicHistoryTransport,
    bar_cache::{RithmicBarCache, SeriesBarCache},
    history_fetch::fixture,
};
use std::{
    fs,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    time::UNIX_EPOCH,
};

const OPEN: i64 = 30_000_180; // Friday 11:00 UTC
const MIN: i64 = 60_000_000_000;

#[derive(Clone)]
struct Plant {
    dir: PathBuf,
    rows: Arc<Vec<MarketBar>>,
    calls: Arc<AtomicUsize>,
    now: i64,
    initial: i64,
    fail: bool,
}

struct Disk(PathBuf);
impl Drop for Disk {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn plant(rows: Vec<MarketBar>, now: i64) -> (Disk, Plant) {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "aeris-oracle-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir(&dir).expect("isolated disk");
    (
        Disk(dir.clone()),
        Plant {
            dir,
            rows: Arc::new(rows),
            calls: Arc::default(),
            now,
            initial: now,
            fail: false,
        },
    )
}

impl RithmicHistoryTransport for Plant {
    fn collect_history(
        &mut self,
        request: HistoryCollectionRequest,
    ) -> Result<CollectedHistory, RithmicHistoryAdapterError> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        let bars = self
            .rows
            .iter()
            .filter_map(|row| {
                let marker = i32::try_from(row.exchange_timestamp_seconds + 60).expect("marker");
                (request.start_seconds..=request.finish_seconds)
                    .contains(&marker)
                    .then(|| DecodedTimeBar {
                        identity: BarIdentity {
                            symbol: request.symbol.clone(),
                            exchange: request.exchange.clone(),
                        },
                        bar_type: DecodedTimeBarType::Minute,
                        period: "60".into(),
                        marker_seconds: marker,
                        ohlc: Ohlc {
                            open: 100.,
                            high: 102.,
                            low: 99.,
                            close: 101.,
                        },
                        trades: None,
                        volume: Some(row.volume.unsigned_abs()),
                        bid_volume: None,
                        ask_volume: None,
                    })
            })
            .take(request.maximum_bars.get())
            .collect::<Vec<_>>();
        if self.fail && !bars.is_empty() {
            return Err(RithmicHistoryAdapterError::IncompleteCoverage);
        }
        Ok(CollectedHistory {
            request,
            bars: HistoryBars::Time(bars),
            observed_range: None,
            duplicate_count: 0,
        })
    }
}

impl HistorySource for Plant {
    fn fetch(&mut self, r: &HistoryRequest) -> Result<HistorySnapshot, String> {
        assert_eq!(
            r.series.period,
            BarPeriod::time(60).expect("canonical minute")
        );
        let installed = history_instrument_from_install(r.instrument.as_ref().expect("metadata"));
        let now = UNIX_EPOCH + Duration::from_secs(u64::try_from(self.now * 60).expect("time"));
        fixture::replay(
            self,
            self.dir.clone(),
            &installed,
            r.req_window(),
            r.range.is_none(),
            now,
        )
        .map_err(|error| error.to_string())
    }
}

fn oracle(start: i64, count: usize) -> Vec<MarketBar> {
    let mut bars = minute_bars(start, count);
    for row in &mut bars {
        row.open = 10_000;
        row.high = 10_200;
        row.low = 9_900;
        row.close = 10_100;
        row.volume = row.exchange_timestamp_seconds.div_euclid(60).rem_euclid(5) + 1;
    }
    bars
}

impl Plant {
    fn deliver(&self, b: &mut Boundary, request: HistoryRequest) -> Vec<MarketRuntimeEvent> {
        assert_eq!(request.provider_generation.0.get(), 1);
        let (tx, rx) = mpsc::sync_channel(1);
        let (out, events) = mpsc::sync_channel(2);
        tx.send(request).expect("queue");
        drop(tx);
        run_history_worker(
            Box::new(self.clone()),
            &rx,
            &out,
            &AtomicBool::new(false),
            &Arc::default(),
        );
        let Command::HistoryCompleted(_, generation, range, result, ticket) =
            events.try_recv().expect("completion")
        else {
            panic!("history")
        };
        if self.fail {
            assert!(result.is_err());
        } else if let Err(e) = &result {
            panic!("{e}");
        }
        b.events();
        b.coordinator
            .history_completed(&ticket, generation, range, result);
        b.events()
    }

    fn reopen(&self, venue: &str) -> SeriesBarCache {
        let mut cache = RithmicBarCache::with_directory(Some(self.dir.clone()));
        cache
            .get(venue, "MNQU6", 60, (2, 0))
            .expect("AXRBR002")
            .clone()
    }

    fn check_disk(&self, venue: &str) {
        let cache = self.reopen(venue);
        let mut rows: Vec<_> = self
            .rows
            .iter()
            .copied()
            .filter(|r| r.exchange_timestamp_unix_nanos < self.now * MIN)
            .collect();
        rows.drain(..rows.len().saturating_sub(2000));
        number(&mut rows);
        assert_eq!(cache.bars, rows);
        assert_eq!(cache.verified_spans.len(), 1);
        assert_eq!(cache.verified_spans[0].end, self.now * MIN);
        let start = if rows.len() == 2000 {
            rows[0].exchange_timestamp_unix_nanos
        } else {
            // Current page plus the four-hour closure allowance.
            (self.initial - 8192 - 240) * MIN
        };
        assert_eq!(cache.verified_spans[0].start, start);
    }
}

fn number(rows: &mut [MarketBar]) {
    for (seq, row) in (1..).zip(rows) {
        row.source_sequence = seq;
    }
}

fn reset(events: Vec<MarketRuntimeEvent>, forming: bool) -> Vec<MarketBar> {
    let mut snapshots = events.into_iter().filter_map(|e| match e {
        MarketRuntimeEvent::SeriesSnapshot(p) => {
            assert_eq!(p.snapshot.forming, forming);
            Some(p.snapshot.bars.to_vec())
        }
        MarketRuntimeEvent::SeriesUpdate(_) => panic!("incremental repair"),
        _ => None,
    });
    let rows = snapshots.next().expect("emitted chart reset");
    assert!(snapshots.next().is_none());
    rows
}

fn startup(seconds: u32, now: i64) -> (Boundary, BarSeriesKey) {
    let mut b = Boundary::new();
    b.advance(Duration::from_secs(
        u64::try_from((now - 30_000_000) * 60).expect("clock"),
    ));
    let mut key = b.series();
    if seconds == 7200 {
        let mut installed = instrument();
        installed.venue_id = "HYPERLIQUID".into(); // continuous calendar, no weekend holes
        installed.selection_generation = 2;
        installed.instrument_id.push_str(":continuous");
        key.instrument_id.clone_from(&installed.instrument_id);
        b.install(installed);
    }
    key.period = BarPeriod::time(seconds).expect("time");
    b.demand(key.clone(), 1);
    (b, key)
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum Fault {
    Skip,
    Lag,
    Sleep,
    Partial,
    Empty,
}

#[test]
fn replay_same_generation_skipped_bucket() {
    interruption(Fault::Skip);
}
#[test]
fn replay_same_generation_channel_lag() {
    interruption(Fault::Lag);
}
#[test]
fn replay_same_generation_wall_jump() {
    interruption(Fault::Sleep);
}
#[test]
fn replay_same_generation_partial_retry() {
    interruption(Fault::Partial);
}
#[test]
fn replay_same_generation_confirmed_empty() {
    interruption(Fault::Empty);
}

fn interruption(fault: Fault) {
    let (mut b, key) = startup(300, OPEN);
    let lag = fault == Fault::Lag;
    let now = OPEN + if lag { 6 } else { 10 };
    let mut rows = oracle(OPEN - 5, if fault == Fault::Empty { 10 } else { 15 });
    if lag {
        rows.truncate(11);
    }
    let (_disk, mut feed) = plant(rows, OPEN);
    let request = b.history_request();
    feed.deliver(&mut b, request);
    let print = |seq, at| {
        let mut trade = rithmic_trade_for_series(&key, seq, at * MIN);
        trade.price = 11_000 + i64::try_from(seq).expect("seq");
        trade.quantity = 3;
        RithmicRealtimeEvent::Trade(1, trade)
    };
    b.provider_event(print(1, OPEN));
    if lag {
        b.trade_loss_after(Duration::from_secs(360));
    }
    if fault == Fault::Sleep {
        b.resume_after_sleep(Duration::from_secs(600));
    }
    let pending = (lag || fault == Fault::Sleep).then(|| b.history_request());
    b.provider_event(print(2, now));
    let mut request = pending.unwrap_or_else(|| b.history_request());
    assert_eq!(
        request
            .req_window()
            .range
            .expect("overlap")
            .start_unix_nanos,
        OPEN * MIN
    );
    b.provider_event(print(3, now));
    feed.now = now;
    if fault == Fault::Partial {
        let before = feed.reopen("CME");
        feed.fail = true;
        feed.deliver(&mut b, request);
        assert_eq!(feed.reopen("CME"), before);
        b.advance(Duration::from_secs(2));
        request = b.history_request();
        feed.fail = false;
    }
    let actual = reset(feed.deliver(&mut b, request), true);
    assert_eq!(actual, settled(fault, now));
    feed.check_disk("CME");
    b.provider_event(print(4, now));
    b.advance(Duration::from_millis(250));
    b.assert_no_history_request();
    if fault == Fault::Empty {
        check_reload(&feed);
    }
}

fn settled(fault: Fault, now: i64) -> Vec<MarketBar> {
    let lag = fault == Fault::Lag;
    let mut expected = fives(if lag || fault == Fault::Empty { 2 } else { 3 });
    let mut tail = oracle(if lag { OPEN + 5 } else { now }, 1)[0];
    tail.high = 11_003;
    tail.close = 11_003;
    tail.volume = if lag { 7 } else { 6 };
    if !lag {
        tail.open = 11_002;
        tail.low = 11_002;
    }
    expected.push(tail);
    number(&mut expected);
    expected
}

fn check_reload(feed: &Plant) {
    let now = feed.now;
    let calls = feed.calls.load(Ordering::Relaxed);
    let (mut restarted, key) = startup(300, now);
    let request = restarted.history_request();
    assert_eq!(
        reset(feed.deliver(&mut restarted, request), false),
        fives(2)
    );
    restarted.provider_event(RithmicRealtimeEvent::Trade(
        1,
        rithmic_trade_for_series(&key, 1, now * MIN),
    ));
    restarted.advance(Duration::from_millis(250));
    restarted.assert_no_history_request();
    assert_eq!(
        feed.calls.load(Ordering::Relaxed),
        calls,
        "confirmed empty refetched"
    );
    feed.check_disk("CME");
}

fn fives(n: usize) -> Vec<MarketBar> {
    let mut rows: Vec<_> = oracle(OPEN - 5, n * 5).into_iter().step_by(5).collect();
    for row in &mut rows {
        row.volume = 15;
    }
    number(&mut rows);
    rows
}

#[test]
fn restart_invalid_cache() {
    use sha2::{Digest, Sha256};
    for legacy in [true, false] {
        let (_disk, feed) = plant(oracle(OPEN - 5, 15), OPEN + 10);
        let (mut first, _) = startup(300, feed.now);
        let request = first.history_request();
        feed.deliver(&mut first, request);
        drop(first);
        let path = fs::read_dir(&feed.dir)
            .expect("cache")
            .next()
            .expect("entry")
            .expect("file")
            .path();
        let mut bytes = fs::read(&path).expect("read");
        assert_eq!(&bytes[..8], b"AXRBR002");
        bytes.truncate(bytes.len() - 32);
        if legacy {
            bytes[..8].copy_from_slice(b"AXRBR001");
            bytes[14..16].fill(0);
            bytes[16..24].copy_from_slice(&((OPEN - 5) * 60).to_le_bytes());
            bytes[24..32].copy_from_slice(&((OPEN + 9) * 60).to_le_bytes());
            bytes[32..36].copy_from_slice(&15u32.to_le_bytes());
        } else {
            // Valid checksum, but coverage stops before the truncated suffix.
            bytes[28..36].copy_from_slice(&(OPEN * MIN).to_le_bytes());
            let end = bytes.len();
            bytes[end - 8..].copy_from_slice(&1i64.to_le_bytes());
            bytes.extend_from_slice(&Sha256::digest(&bytes));
        }
        fs::write(path, bytes).expect("fault");
        let (mut b, _) = startup(300, feed.now);
        let request = b.history_request();
        assert_eq!(reset(feed.deliver(&mut b, request), false), fives(3));
        feed.check_disk("CME");
    }
}

#[test]
fn canonical_paging() {
    let end = OPEN + 60;
    for sparse in [false, true] {
        let rows = oracle(end - 8640, 8640)
            .into_iter()
            .filter(|row| !sparse || row.volume != 5)
            .collect();
        let (_disk, feed) = plant(rows, end);
        let (mut b, _) = startup(7200, end);
        let request = b.history_request();
        let mut actual = reset(feed.deliver(&mut b, request), false);
        let mut expected: Vec<_> = oracle(end - 8640, 8640).into_iter().step_by(120).collect();
        for row in &mut expected {
            row.volume = if sparse { 240 } else { 360 };
        }
        number(&mut expected);
        let first = actual[0].exchange_timestamp_unix_nanos;
        assert_eq!(
            actual[0].volume, expected[0].volume,
            "partial leading candle"
        );
        b.viewport(1, (end - 8640) * MIN, first);
        let older = b.history_request();
        actual = reset(feed.deliver(&mut b, older), false);
        assert_eq!(actual.len(), expected.len());
        assert_eq!(actual, expected);
        feed.check_disk("HYPERLIQUID");
    }
}
