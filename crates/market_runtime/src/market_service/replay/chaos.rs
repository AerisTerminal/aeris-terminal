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
    seconds: Option<bool>,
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
            seconds: None,
        },
    )
}

fn sparse_seconds(request: HistoryCollectionRequest, minute: i64) -> CollectedHistory {
    let bars = (0..58)
        .filter(|s| *s != 34)
        .map(|s| DecodedTimeBar {
            identity: BarIdentity {
                symbol: request.symbol.clone(),
                exchange: request.exchange.clone(),
            },
            bar_type: DecodedTimeBarType::Second,
            period: "1".into(),
            marker_seconds: i32::try_from(minute * 60 + 1 + s).expect("marker"),
            ohlc: Ohlc {
                open: 28_054.25,
                high: 28_060.75,
                low: 28_045.75,
                close: 28_046.,
            },
            trades: None,
            volume: Some(1),
            bid_volume: None,
            ask_volume: None,
        })
        .collect();
    CollectedHistory {
        request,
        bars: HistoryBars::Time(bars),
        observed_range: None,
        duplicate_count: 0,
    }
}

impl RithmicHistoryTransport for Plant {
    fn collect_history(
        &mut self,
        request: HistoryCollectionRequest,
    ) -> Result<CollectedHistory, RithmicHistoryAdapterError> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        if matches!(
            request.series,
            aeris_rithmic_protocol_adapter::HistorySeries::Time {
                bar_type: DecodedTimeBarType::Second,
                ..
            }
        ) {
            if self.seconds != Some(true) {
                return Err(RithmicHistoryAdapterError::IncompleteCoverage);
            }
            return Ok(sparse_seconds(request, self.now));
        }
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
        let now = UNIX_EPOCH
            + Duration::from_secs(
                u64::try_from(self.now * 60 + if self.seconds.is_some() { 59 } else { 0 })
                    .expect("time"),
            );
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
        assert_eq!(
            request.provider_generation.0.get(),
            if self.seconds.is_some() { 4 } else { 1 }
        );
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

const NQ: i64 = 29_960_375; // 2026-12-18 14:35 UTC-5
const SECOND: i64 = 1_000_000_000;

#[test]
fn reconnect_sparse_seconds_publish_each_trade() {
    reconnect_tail(5, true);
}

#[test]
fn reconnect_failed_seconds_publish_then_settle() {
    for minutes in [5, 60] {
        reconnect_tail(minutes, false);
    }
}

fn reconnected(minutes: i64, clean: bool) -> (ReplayHarness, BarSeriesKey, Plant, Disk) {
    let mut harness = ReplayHarness::new();
    replace_replay_transport(&mut harness);
    replace_replay_transport(&mut harness);
    let b = &mut harness.boundary;
    let mut installed = instrument();
    installed.session_generation = 3;
    installed.selection_generation = 2;
    installed.provider_symbol = "NQH7".into();
    installed.instrument_id = "instrument:rithmic:CME:NQH7".into();
    installed.entitlement_id = "rithmic-test:CME:NQH7".into();
    b.install(installed.clone());
    let mut key = b.series();
    key.instrument_id = installed.instrument_id;
    key.entitlement_id = installed.entitlement_id;
    key.period = BarPeriod::time(u32::try_from(minutes * 60).expect("period")).expect("fixed");
    let start = NQ - NQ.rem_euclid(minutes);
    let take = |h: &ReplayHarness| {
        h.transcript
            .lock()
            .expect("history")
            .history
            .pop_front()
            .expect("request")
    };
    b.demand(key.clone(), 1);
    let seed = take(&harness);
    assert_eq!(seed.provider_generation.0.get(), 3);
    harness
        .boundary
        .complete(seed, oracle(start - minutes, 1), None);
    replace_replay_transport(&mut harness);
    let request = take(&harness);
    let b = &mut harness.boundary;
    let (disk, mut feed) = plant(
        oracle(start - minutes, usize::try_from(2 * minutes).expect("rows")),
        NQ,
    );
    feed.seconds = Some(clean);
    feed.deliver(b, request);
    (harness, key, feed, disk)
}

fn reconnect_tail(minutes: i64, clean: bool) {
    let (harness, key, feed, _disk) = reconnected(minutes, clean);
    let mut b = harness.boundary;
    let start = NQ - NQ.rem_euclid(minutes);
    let next = (start + minutes) * MIN;
    let mut expected = oracle(start, 1)[0];
    expected.source_sequence = 2;
    expected.volume = (NQ - start) * 3 + 1;
    if clean {
        expected.open = 2_805_425;
        expected.high = 2_806_075;
        expected.low = 2_804_575;
        expected.close = 2_804_600;
        expected.volume = 57;
        // A delayed print during the confirmed quiet tail is already fenced.
        send_print(&mut b, &key, 1, NQ * MIN + 58 * SECOND, 9000);
        assert!(
            b.events()
                .iter()
                .all(|e| !matches!(e, MarketRuntimeEvent::SeriesUpdate(_)))
        );
    }
    for (seq, offset, price) in [(2, 64, 2_806_200), (3, 137, 2_804_225), (4, 239, 2_803_650)] {
        send_print(&mut b, &key, seq, NQ * MIN + offset * SECOND, price);
        expected.high = expected.high.max(price);
        expected.low = expected.low.min(price);
        expected.close = price;
        expected.volume += 3;
        assert_eq!(published(&mut b), expected);
    }
    let mut opened = MarketBar {
        source_sequence: 3,
        exchange_timestamp_seconds: next / SECOND,
        exchange_timestamp_unix_nanos: next,
        open: 2_804_900,
        high: 2_804_900,
        low: 2_804_900,
        close: 2_804_900,
        volume: 3,
    };
    send_print(&mut b, &key, 5, next, opened.open);
    let repair = harness
        .transcript
        .lock()
        .expect("history")
        .history
        .pop_front();
    if clean {
        assert!(repair.is_none());
        assert_eq!(published(&mut b), opened);
    } else {
        let rows = reset(feed.deliver(&mut b, repair.expect("reconcile")), true);
        let mut closed = oracle(start, 1)[0];
        closed.source_sequence = 2;
        closed.volume = minutes * 3;
        assert_eq!(rows[1], closed);
        assert_eq!(rows[2], opened);
        check_settlement(&feed, next);
    }
    send_print(&mut b, &key, 6, next + SECOND, 2_805_000);
    opened.high = 2_805_000;
    opened.close = opened.high;
    opened.volume = 6;
    assert_eq!(published(&mut b), opened);
}

fn check_settlement(feed: &Plant, end: i64) {
    let mut disk = RithmicBarCache::with_directory(Some(feed.dir.clone()));
    let closed = disk
        .get("CME", "NQH7", 60, (2, 0))
        .expect("reopened repaired minutes");
    assert_eq!(closed.bars, *feed.rows);
    assert_eq!(closed.verified_spans.last().expect("coverage").end, end);
}

fn send_print(b: &mut Boundary, key: &BarSeriesKey, seq: u64, at: i64, price: i64) {
    let mut trade = rithmic_trade_for_series(key, seq, at);
    trade.metadata.session_generation = 4;
    trade.price = price;
    trade.quantity = 3;
    b.coordinator
        .handle_provider_event(crate::rithmic_realtime::into_wire_provider_event(
            RithmicRealtimeEvent::Trade(4, trade),
        ));
    b.advance(Duration::from_millis(250));
}

fn published(b: &mut Boundary) -> MarketBar {
    let rows: Vec<_> = b
        .events()
        .into_iter()
        .filter_map(|e| match e {
            MarketRuntimeEvent::SeriesUpdate(u) if u.forming => Some(u.bar),
            _ => None,
        })
        .collect();
    assert_eq!(rows.len(), 1, "one flushed forming update");
    rows[0]
}
