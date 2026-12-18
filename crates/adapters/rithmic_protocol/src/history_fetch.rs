//! Engine-owned authenticated Rithmic history collection and bounded replay planning.

use std::{
    num::NonZeroUsize,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use crate::{
    InstrumentContractMetadata, InstrumentDescriptor, RITHMIC_APPLICATION_NAME,
    RITHMIC_LOGIN_VAULT_KEY, RITHMIC_VAULT_SERVICE, RithmicApplication, RithmicCredentialBytes,
    RithmicHistorySessionTransport, RithmicHistoryTransport, RithmicLoginRevision,
    RithmicProviderInstrument, RithmicSession, RithmicSessionLimits,
    bar_cache::RithmicBarCache,
    collect_rithmic_chart_history, collect_rithmic_footprint_ticks,
    collect_rithmic_session_history, collect_rithmic_trade_history, rithmic_chart_aggregation,
    tick_cache::{CachedTick, MAXIMUM_CACHED_TICKS_PER_SYMBOL, RithmicTickCache},
};
use aeris_market_data::{
    BarPeriod, BarSeriesKey, ChartAggregation, ChartInterval, EventMetadata, MarketBar,
    MarketTrade, QualifiedTimestamp, RithmicChartAggregation, RithmicDailyAggregation,
};
use aeris_platform_runtime::{CredentialVault, NativeCredentialVault};
use aeris_provider_spi::HistoryRange;
use aeris_provider_spi::{
    FormingBar, HistoryFetchWindow, HistoryInstrument, ProviderHistorySnapshot,
};
use std::collections::BTreeMap;
use zeroize::Zeroize;

#[cfg(feature = "replay-fixtures")]
pub mod fixture;

const REPLAY_TIMEOUT: Duration = Duration::from_secs(30);
const MAXIMUM_CONTROL_MESSAGES: usize = 64;
const MAXIMUM_REPLAY_BARS: usize = 10_000;
const MAXIMUM_NON_TRADING_GAP_SECONDS: u64 = 4 * 24 * 60 * 60;
const NANOS_PER_SECOND: i64 = 1_000_000_000;
/// Upper bound on the one-trade replay that rebuilds an open tick bundle.
const MAXIMUM_FORMING_TRADES: usize = 1_000;
/// Maximum idle duration a warm history-plant session is kept open between
/// consecutive requests (kept alive with protocol heartbeats) before logging
/// out and closing cleanly.
const HISTORY_SESSION_IDLE_TIMEOUT: Duration = Duration::from_secs(600);
/// Upper bound between keep-alive heartbeats on an idle warm history session.
const MAXIMUM_HISTORY_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(20);
/// Minimum heartbeat interval floor.
const MINIMUM_HISTORY_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(5);
/// Maximum gap (seconds) between the newest cached closed bar and now for a
/// fast tail-only history refresh instead of a full lookback replay.
const BAR_CACHE_TAIL_MAX_GAP_SECONDS: i64 = 24 * 60 * 60;
/// A switch may issue only this many additional, disjoint cache repair requests.
const MAXIMUM_CACHE_REPAIR_RANGES: usize = 4;

#[derive(Clone, Copy)]
struct FootprintSession {
    provider_generation: u64,
    login_revision: u64,
}

struct WarmHistorySession {
    transport: RithmicHistorySessionTransport,
    login_revision: u64,
    provider_generation: u64,
    last_used: Instant,
    last_heartbeat: Instant,
}

impl WarmHistorySession {
    fn new(
        transport: RithmicHistorySessionTransport,
        login_revision: u64,
        provider_generation: u64,
        now: Instant,
    ) -> Self {
        Self {
            transport,
            login_revision,
            provider_generation,
            last_used: now,
            last_heartbeat: now,
        }
    }

    fn is_stale_generation(&self, provider_generation: u64) -> bool {
        self.provider_generation != 0 && provider_generation > self.provider_generation
    }

    fn heartbeat_cadence(&self) -> Duration {
        let half = self.transport.heartbeat_interval() / 2;
        if half.is_zero() {
            MAXIMUM_HISTORY_HEARTBEAT_INTERVAL
        } else {
            half.clamp(
                MINIMUM_HISTORY_HEARTBEAT_INTERVAL,
                MAXIMUM_HISTORY_HEARTBEAT_INTERVAL,
            )
        }
    }

    fn heartbeat_due(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.last_heartbeat) >= self.heartbeat_cadence()
    }

    fn is_expired(&self, current_login: u64, now: Instant) -> bool {
        self.login_revision != current_login
            || now.saturating_duration_since(self.last_used) >= HISTORY_SESSION_IDLE_TIMEOUT
    }
}

/// Default historical footprint lookback window (2 hours) fetched via 1-tick
/// `RequestTickBarReplay` and cached locally per `(exchange, symbol)`.
const FOOTPRINT_BACKFILL_LOOKBACK_SECONDS: i64 = 2 * 60 * 60;
/// Cache freshness tolerance (seconds) before fetching a small tail gap on
/// timeframe switches or chart rebuilds.
const FOOTPRINT_CACHE_FRESHNESS_SECONDS: i64 = 15;

/// Stateful Rithmic history client owned by the single history worker thread.
///
/// Reuses at most one authenticated history-plant session across consecutive
/// timeframe switches, symbol changes, and backfill scrolls, keeping it warm
/// with heartbeats and closing it cleanly with a confirmed logout after idle
/// timeout, a login change, or shutdown.
pub struct RithmicHistoryClient {
    login: RithmicLoginRevision,
    warm: Option<WarmHistorySession>,
    bar_cache: Option<RithmicBarCache>,
    tick_cache: Option<RithmicTickCache>,
    prewarm_requested: Option<Arc<AtomicBool>>,
}

impl RithmicHistoryClient {
    #[must_use]
    pub const fn new(login: RithmicLoginRevision) -> Self {
        Self {
            login,
            warm: None,
            bar_cache: None,
            tick_cache: None,
            prewarm_requested: None,
        }
    }

    /// Creates a client that proactively opens a warm `HISTORY_PLANT` session
    /// during idle ticks whenever `prewarm_requested` is signaled (for example
    /// right after `TICKER_PLANT` authenticates on startup).
    #[must_use]
    pub const fn with_prewarm_signal(
        login: RithmicLoginRevision,
        prewarm_requested: Arc<AtomicBool>,
    ) -> Self {
        Self {
            login,
            warm: None,
            bar_cache: None,
            tick_cache: None,
            prewarm_requested: Some(prewarm_requested),
        }
    }

    /// Returns an immediate local-cache preview snapshot (`< 5 ms`) for current
    /// fixed-interval requests so the chart can paint Frame 1 while the
    /// authoritative delta fetch runs asynchronously against `HISTORY_PLANT`.
    pub fn cached_snapshot(
        &mut self,
        series: &BarSeriesKey,
        provider_generation: u64,
        installed: &HistoryInstrument,
        window: HistoryFetchWindow,
    ) -> Option<ProviderHistorySnapshot> {
        let started = Instant::now();
        let mut plan = prepare_history_plan(series, provider_generation, installed, window).ok()?;
        let interval_seconds =
            cacheable_fixed_interval_seconds(plan.interval, window.range.is_none())?;
        let mut bars = self.cached_prefix(&mut plan, interval_seconds)?;
        if bars.len() > plan.maximum_visible_bars {
            bars.drain(..bars.len() - plan.maximum_visible_bars);
        }
        if bars.is_empty() {
            return None;
        }
        for (index, bar) in bars.iter_mut().enumerate() {
            bar.source_sequence = u64::try_from(index).ok()?.checked_add(1)?;
        }
        let boundary = bars.last().map_or(plan.replay.range.end_unix_nanos, |bar| {
            bar.exchange_timestamp_unix_nanos
        });
        aeris_observability::diagnostic!(
            "Aeris Rithmic cached preview {}:{} {}s bars={} cache_read_ms={}",
            plan.instrument.descriptor.venue_id,
            plan.instrument.descriptor.provider_symbol,
            interval_seconds,
            bars.len(),
            started.elapsed().as_millis()
        );
        Some(history_snapshot(&plan.instrument, bars, None, boundary))
    }

    /// Fetches one bounded Rithmic history replay page, reusing the warm
    /// history-plant session and local completed-bar cache when valid.
    ///
    /// # Errors
    /// Returns an error for inconsistent identity, unsupported intervals, missing
    /// vault credentials, transport failure, or cancellation.
    pub fn fetch(
        &mut self,
        identity: (&BarSeriesKey, u64),
        installed: &HistoryInstrument,
        window: HistoryFetchWindow,
        current: bool,
        stop: &Arc<AtomicBool>,
    ) -> Result<ProviderHistorySnapshot, String> {
        let (series, provider_generation) = identity;
        if stop.load(Ordering::Acquire) {
            return Err("Rithmic history request was cancelled".to_string());
        }
        let plan = prepare_history_plan(series, provider_generation, installed, window)
            .map_err(|error| error.0)?;
        self.execute_plan(plan, current, window.range, stop, |client, plan, cached| {
            client.fetch_replay_with_warm(plan, cached, provider_generation, stop)
        })
        .map_err(|e| e.0)
    }

    fn execute_plan(
        &mut self,
        mut plan: PreparedHistoryPlan,
        current: bool,
        range: Option<HistoryRange>,
        stop: &Arc<AtomicBool>,
        collect: impl FnOnce(
            &mut Self,
            &PreparedHistoryPlan,
            Option<&[MarketBar]>,
        ) -> Result<ReplayResult, HistoryPlanError>,
    ) -> Result<ProviderHistorySnapshot, HistoryPlanError> {
        let started = Instant::now();
        let login = self.login.current();
        let check_current = |client: &Self| {
            if stop.load(Ordering::Acquire) || client.login.current() != login {
                return Err(String::from("Rithmic history request was retired"));
            }
            Ok(())
        };
        let repair = range.filter(|_| current);
        plan.live_repair(repair)?;
        let cache_key = cacheable_fixed_interval_seconds(plan.interval, current);
        let cache_started = Instant::now();
        let mut cached_bars = None;
        if let Some(seconds) = cache_key.filter(|_| repair.is_none()) {
            if seconds == 60
                && let Some(snapshot) = self.verified_window(&plan, seconds)
            {
                check_current(self)?;
                return Ok(snapshot);
            }
            cached_bars = self.cached_prefix(&mut plan, seconds);
        }
        let cache_read_ms = cache_started.elapsed().as_millis();
        let history_req_sent_ms = started.elapsed().as_millis();
        let (bars, forming, handoff_boundary_unix_nanos) =
            collect(self, &plan, cached_bars.as_deref())?;
        check_current(self)?;
        let history_resolved_ms = started.elapsed().as_millis();
        if let Some(interval_seconds) = cache_key {
            aeris_observability::diagnostic!(
                "Aeris Rithmic history {}:{} {}s mode={} bars={} forming={} cache_read_ms={} history_req_sent_ms={} history_resolved_ms={}",
                plan.instrument.descriptor.venue_id,
                plan.instrument.descriptor.provider_symbol,
                interval_seconds,
                if cached_bars.is_some() {
                    "tail"
                } else {
                    "full"
                },
                bars.len(),
                forming.is_some(),
                cache_read_ms,
                history_req_sent_ms,
                history_resolved_ms
            );
            let cache = self
                .bar_cache
                .get_or_insert_with(RithmicBarCache::default_disk_backed);
            plan.store_completed(cache, interval_seconds, &bars, forming.is_some());
        }
        Ok(history_snapshot(
            &plan.instrument,
            bars,
            forming,
            handoff_boundary_unix_nanos,
        ))
    }

    // Only an entirely closed, verified request can bypass the live tail.
    fn verified_window(
        &mut self,
        plan: &PreparedHistoryPlan,
        seconds: u32,
    ) -> Option<ProviderHistorySnapshot> {
        let FormingPlan::Bucket {
            closed_before_unix_nanos: end,
        } = plan.replay.forming
        else {
            return None;
        };
        let start = plan.replay.range.start_unix_nanos;
        if plan.replay.range.end_unix_nanos != end {
            return None;
        }
        let entry = self.cache_entry(plan, seconds)?;
        if !entry
            .verified_spans
            .iter()
            .any(|span| span.start <= start && end <= span.end)
        {
            return None;
        }
        let right = entry
            .bars
            .partition_point(|b| b.exchange_timestamp_unix_nanos < end);
        let left = entry
            .bars
            .partition_point(|b| b.exchange_timestamp_unix_nanos < start)
            .max(right.saturating_sub(plan.maximum_visible_bars));
        let mut bars = entry.bars[left..right].to_vec();
        for (sequence, bar) in (1..).zip(&mut bars) {
            bar.source_sequence = sequence;
        }
        Some(history_snapshot(&plan.instrument, bars, None, end - 1))
    }

    fn cache_entry(
        &mut self,
        plan: &PreparedHistoryPlan,
        interval_seconds: u32,
    ) -> Option<&crate::bar_cache::SeriesBarCache> {
        let cache = self
            .bar_cache
            .get_or_insert_with(RithmicBarCache::default_disk_backed);
        cache.get(
            plan.instrument.descriptor.venue_id.as_str(),
            plan.instrument.descriptor.provider_symbol.as_str(),
            interval_seconds,
            (
                plan.instrument.descriptor.price_scale,
                plan.instrument.descriptor.quantity_scale,
            ),
        )
    }

    fn cached_prefix(
        &mut self,
        plan: &mut PreparedHistoryPlan,
        interval_seconds: u32,
    ) -> Option<Vec<MarketBar>> {
        let entry = self.cache_entry(plan, interval_seconds)?;
        let tail = build_bar_cache_tail_envelope(
            plan.replay,
            interval_seconds,
            entry.verified_spans.last()?.end,
        )?;
        let mut start = plan.replay.range.start_unix_nanos;
        if entry.bars.len() >= plan.maximum_visible_bars {
            let first = entry.bars.len() - plan.maximum_visible_bars;
            start = start.max(entry.bars[first].exchange_timestamp_unix_nanos);
        }
        plan.cache_repairs = cache_interior_repairs(
            &entry.verified_spans,
            interval_seconds,
            start..tail.range.start_unix_nanos,
        )?;
        plan.replay = tail;
        Some(entry.bars.clone())
    }

    fn fetch_replay_with_warm(
        &mut self,
        plan: &PreparedHistoryPlan,
        cached_bars: Option<&[MarketBar]>,
        provider_generation: u64,
        stop: &Arc<AtomicBool>,
    ) -> Result<ReplayResult, HistoryPlanError> {
        let current_login = self.login.current();
        self.close_expired_warm(current_login, Instant::now());
        if let Some(mut warm) = self.warm.take() {
            if warm.is_stale_generation(provider_generation) {
                // Previous provider generation retired (e.g. Wi-Fi drop/reconnect):
                // drop the dead socket immediately without blocking on a logout ACK.
                drop(warm.transport);
            } else {
                warm.transport.set_stop(Some(Arc::clone(stop)));
                let collected = collect_replay(&mut warm.transport, plan, cached_bars, stop);
                warm.transport.set_stop(None);
                match collected {
                    Ok(result) => {
                        if self.login.current() == current_login && !stop.load(Ordering::Acquire) {
                            let now = Instant::now();
                            warm.provider_generation = provider_generation;
                            warm.last_used = now;
                            warm.last_heartbeat = now;
                            self.warm = Some(warm);
                        } else {
                            close_transport_for_shutdown(warm.transport);
                        }
                        return Ok(result);
                    }
                    Err(error) => {
                        if stop.load(Ordering::Acquire) {
                            close_transport_for_shutdown(warm.transport);
                            return Err(error);
                        }
                        // Transport failed on the warm socket; drop immediately so
                        // we don't stall up to 1s waiting for a logout ACK on a dead TCP peer.
                        drop(warm.transport);
                    }
                }
            }
        }
        let connection = connect(Arc::clone(stop))?;
        let mut transport = RithmicHistorySessionTransport::try_new(
            connection,
            REPLAY_TIMEOUT,
            NonZeroUsize::new(MAXIMUM_CONTROL_MESSAGES).unwrap_or(NonZeroUsize::MIN),
        )
        .map_err(|_| "Rithmic history transport is unavailable".to_string())?;
        let collected = collect_replay(&mut transport, plan, cached_bars, stop);
        transport.set_stop(None);
        let result = collected?;
        if self.login.current() == current_login && !stop.load(Ordering::Acquire) {
            self.warm = Some(WarmHistorySession::new(
                transport,
                current_login,
                provider_generation,
                Instant::now(),
            ));
        } else {
            close_transport_for_shutdown(transport);
        }
        Ok(result)
    }

    /// Maintains the warm history-plant session: closes it if idle/expired,
    /// sends keep-alive heartbeats while warm, or pre-warms it in the
    /// background when signaled by `TICKER_PLANT`.
    pub fn on_idle(&mut self) {
        let current_login = self.login.current();
        let now = Instant::now();
        self.close_expired_warm(current_login, now);
        if let Some(warm) = self.warm.as_mut() {
            if warm.heartbeat_due(now) {
                match warm.transport.send_heartbeat() {
                    Ok(()) => warm.last_heartbeat = now,
                    Err(error) => {
                        aeris_observability::diagnostic!(
                            "Aeris Rithmic warm history heartbeat failed ({error}); closing idle session"
                        );
                        if let Some(stale) = self.warm.take() {
                            close_transport_for_shutdown(stale.transport);
                        }
                    }
                }
            }
            return;
        }
        let should_prewarm = self
            .prewarm_requested
            .as_ref()
            .is_some_and(|flag| flag.swap(false, Ordering::AcqRel));
        if !should_prewarm {
            return;
        }
        let started = Instant::now();
        match connect(Arc::new(AtomicBool::new(false))) {
            Ok(connection) => {
                match RithmicHistorySessionTransport::try_new(
                    connection,
                    REPLAY_TIMEOUT,
                    NonZeroUsize::new(MAXIMUM_CONTROL_MESSAGES).unwrap_or(NonZeroUsize::MIN),
                ) {
                    Ok(transport) => {
                        if self.login.current() == current_login {
                            aeris_observability::diagnostic!(
                                "Aeris Rithmic HISTORY_PLANT pre-warmed in {} ms",
                                started.elapsed().as_millis()
                            );
                            self.warm = Some(WarmHistorySession::new(
                                transport,
                                current_login,
                                0,
                                Instant::now(),
                            ));
                        } else {
                            close_transport_for_shutdown(transport);
                        }
                    }
                    Err(error) => {
                        aeris_observability::diagnostic!(
                            "Aeris Rithmic HISTORY_PLANT pre-warm transport failed: {error}"
                        );
                    }
                }
            }
            Err(error) => {
                aeris_observability::diagnostic!(
                    "Aeris Rithmic HISTORY_PLANT pre-warm skipped: {error}"
                );
            }
        }
    }

    /// Streams historical 1-tick footprint trades **newest-bars-first** in
    /// small bounded chunks (`<= 2,500` trades per chunk) so the chart's visible
    /// right-edge footprint populates immediately without stalling the UI
    /// thread on a monolithic 50k-trade rebuild.
    ///
    /// Returns `false` from `on_chunk` to cancel remaining older chunks (for
    /// example when the user switches symbols or timeframes).
    pub fn fetch_historical_trades_chunked(
        &mut self,
        series: &BarSeriesKey,
        provider_generation: u64,
        installed: &HistoryInstrument,
        stop: &Arc<AtomicBool>,
        on_chunk: &mut dyn FnMut(Vec<MarketTrade>) -> bool,
    ) {
        if stop.load(Ordering::Acquire) {
            return;
        }
        let Some(instrument) = footprint_instrument(series, provider_generation, installed) else {
            return;
        };
        let Some((now_nanos, earliest, end)) = footprint_window(SystemTime::now()) else {
            return;
        };
        let login = self.login.current();
        let mut first = Some(Instant::now());
        let mut cursor = end;
        while cursor >= earliest && self.login.current() == login && !stop.load(Ordering::Acquire) {
            let start = cursor.saturating_sub(5 * 60).max(earliest);
            let freshness = if cursor == end {
                FOOTPRINT_CACHE_FRESHNESS_SECONDS
            } else {
                0
            };
            let Some(ticks) = self.footprint_chunk(
                &instrument,
                start..=cursor,
                freshness,
                FootprintSession {
                    provider_generation,
                    login_revision: login,
                },
                stop,
            ) else {
                return;
            };
            for slice in ticks.rchunks(2_500) {
                if self.login.current() != login || stop.load(Ordering::Acquire) {
                    return;
                }
                let trades = cached_ticks_to_market_trades(
                    &instrument,
                    provider_generation,
                    now_nanos,
                    slice,
                );
                if trades.is_empty() {
                    continue;
                }
                if let Some(started) = first.take() {
                    aeris_observability::diagnostic!(
                        "Aeris Rithmic footprint visible chunk ready for {}:{} trades={} footprint_visible_ready_ms={}",
                        instrument.descriptor.venue_id,
                        instrument.descriptor.provider_symbol,
                        trades.len(),
                        started.elapsed().as_millis()
                    );
                }
                if self.login.current() != login
                    || stop.load(Ordering::Acquire)
                    || !on_chunk(trades)
                {
                    return;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            // Both cache and wire ranges include their endpoints.
            cursor = start.saturating_sub(1);
        }
    }

    /// Fetches historical 1-tick footprint trades over the recent window using
    /// the local memory+disk cache first and reusing the warm `HISTORY_PLANT`
    /// connection for any uncovered gap.
    ///
    /// Non-fatal errors are logged via diagnostics and return an empty vector so
    /// chart candlesticks stay unaffected.
    pub fn fetch_historical_trades(
        &mut self,
        series: &BarSeriesKey,
        provider_generation: u64,
        installed: &HistoryInstrument,
        stop: &Arc<AtomicBool>,
    ) -> Vec<MarketTrade> {
        let mut all = Vec::new();
        self.fetch_historical_trades_chunked(
            series,
            provider_generation,
            installed,
            stop,
            &mut |chunk| {
                all.extend(chunk);
                true
            },
        );
        all
    }

    fn footprint_chunk(
        &mut self,
        instrument: &RithmicProviderInstrument,
        range: std::ops::RangeInclusive<i64>,
        freshness: i64,
        session: FootprintSession,
        stop: &Arc<AtomicBool>,
    ) -> Option<Vec<CachedTick>> {
        let (start, end) = range.into_inner();
        let exchange = instrument.descriptor.venue_id.as_str();
        let symbol = instrument.descriptor.provider_symbol.as_str();
        let existing = self
            .tick_cache
            .get_or_insert_with(RithmicTickCache::default_disk_backed)
            .get_or_load(exchange, symbol);
        if existing.covers(start, end.saturating_sub(freshness).max(start)) {
            return Some(existing.ticks_in_range(start, end));
        }
        let fetch_start = if existing.covers(start, start) {
            existing.covered_end_seconds.saturating_sub(2).max(start)
        } else {
            start
        };
        // Capture the prefix before a busy, more recent window can evict it.
        let mut chunk = existing.ticks_in_range(start, fetch_start.saturating_sub(1));
        let fetched = self.collect_ticks_with_warm(
            instrument,
            i32::try_from(fetch_start).ok()?..=i32::try_from(end).ok()?,
            session.provider_generation,
            session.login_revision,
            stop,
        )?;
        chunk.extend_from_slice(&fetched);
        self.tick_cache
            .as_mut()?
            .merge_and_persist(exchange, symbol, fetch_start, end, fetched);
        Some(chunk)
    }

    fn collect_ticks_with_warm(
        &mut self,
        instrument: &RithmicProviderInstrument,
        range: std::ops::RangeInclusive<i32>,
        provider_generation: u64,
        current_login: u64,
        stop: &Arc<AtomicBool>,
    ) -> Option<Vec<CachedTick>> {
        let (start_seconds, end_seconds) = range.into_inner();
        if self.login.current() != current_login {
            return None;
        }
        self.close_expired_warm(current_login, Instant::now());
        let mut warm = self
            .warm
            .take()
            .filter(|session| !session.is_stale_generation(provider_generation))
            .map(|session| session.transport);
        loop {
            if stop.load(Ordering::Acquire) || self.login.current() != current_login {
                return None;
            }
            let reused = warm.is_some();
            let mut transport = match warm.take() {
                Some(transport) => transport,
                None => open_footprint_transport(stop)?,
            };
            transport.set_stop(Some(Arc::clone(stop)));
            let result = collect_rithmic_footprint_ticks(
                &mut transport,
                instrument,
                start_seconds,
                end_seconds,
                MAXIMUM_CACHED_TICKS_PER_SYMBOL,
                stop,
            );
            transport.set_stop(None);
            if self.login.current() != current_login || stop.load(Ordering::Acquire) {
                close_transport_for_shutdown(transport);
                return None;
            }
            match result {
                Ok(ticks) => {
                    self.warm = Some(WarmHistorySession::new(
                        transport,
                        current_login,
                        provider_generation,
                        Instant::now(),
                    ));
                    return Some(ticks);
                }
                Err(error) => {
                    aeris_observability::diagnostic!(
                        "Aeris Rithmic footprint tick replay failed for {}: {error}",
                        instrument.descriptor.provider_symbol
                    );
                    if !reused || !matches!(error, crate::RithmicHistoryAdapterError::Session(_)) {
                        return None;
                    }
                }
            }
        }
    }

    fn close_expired_warm(&mut self, current_login: u64, now: Instant) {
        if self
            .warm
            .as_ref()
            .is_some_and(|warm| warm.is_expired(current_login, now))
            && let Some(warm) = self.warm.take()
            && let Err(error) = warm.transport.close()
        {
            aeris_observability::diagnostic!(
                "Aeris Rithmic idle history session close failed: {error}"
            );
        }
    }
}

impl Drop for RithmicHistoryClient {
    fn drop(&mut self) {
        if let Some(warm) = self.warm.take() {
            close_transport_for_shutdown(warm.transport);
        }
    }
}

fn footprint_window(now: SystemTime) -> Option<(i64, i64, i64)> {
    let nanos = i64::try_from(now.duration_since(UNIX_EPOCH).ok()?.as_nanos()).ok()?;
    let end = nanos.div_euclid(NANOS_PER_SECOND);
    let earliest = end
        .saturating_sub(FOOTPRINT_BACKFILL_LOOKBACK_SECONDS)
        .max(0);
    (earliest < end).then_some((nanos, earliest, end))
}

fn footprint_instrument(
    series: &BarSeriesKey,
    provider_generation: u64,
    installed: &HistoryInstrument,
) -> Option<RithmicProviderInstrument> {
    if let Err(error) = validate_history_identity(series, provider_generation, installed) {
        aeris_observability::diagnostic!(
            "Aeris Rithmic footprint backfill skipped (identity): {}",
            error.0
        );
        return None;
    }
    provider_instrument(installed)
        .inspect_err(|error| {
            aeris_observability::diagnostic!(
                "Aeris Rithmic footprint backfill skipped (instrument): {error}"
            );
        })
        .ok()
}

fn open_footprint_transport(stop: &Arc<AtomicBool>) -> Option<RithmicHistorySessionTransport> {
    let connection = connect(Arc::clone(stop))
        .inspect_err(|error| {
            aeris_observability::diagnostic!(
                "Aeris Rithmic footprint history connect skipped: {error}"
            );
        })
        .ok()?;
    RithmicHistorySessionTransport::try_new(
        connection,
        REPLAY_TIMEOUT,
        NonZeroUsize::new(MAXIMUM_CONTROL_MESSAGES).unwrap_or(NonZeroUsize::MIN),
    )
    .inspect_err(|error| {
        aeris_observability::diagnostic!(
            "Aeris Rithmic footprint history transport unavailable: {error}"
        );
    })
    .ok()
}

fn cached_ticks_to_market_trades(
    instrument: &RithmicProviderInstrument,
    provider_generation: u64,
    received_unix_nanos: i64,
    ticks: &[CachedTick],
) -> Vec<MarketTrade> {
    ticks
        .iter()
        .enumerate()
        .filter_map(|(index, tick)| {
            let source_sequence = u64::try_from(index).ok()?.checked_add(1)?;
            let trade = MarketTrade {
                metadata: EventMetadata {
                    provider_id: "rithmic".to_string(),
                    instrument_id: instrument.descriptor.instrument_id.clone(),
                    entitlement_id: instrument.entitlement_id.clone(),
                    session_generation: provider_generation,
                    source_sequence,
                    timestamps: QualifiedTimestamp {
                        exchange_unix_nanos: Some(tick.exchange_unix_nanos),
                        provider_unix_nanos: Some(tick.exchange_unix_nanos),
                        received_unix_nanos,
                    },
                },
                trade_id: format!("hist-{}-{source_sequence}", tick.exchange_unix_nanos),
                price: tick.price,
                quantity: tick.quantity,
                aggressor: tick.aggressor,
            };
            trade.validate().ok().map(|()| trade)
        })
        .collect()
}

fn close_transport_for_shutdown(mut transport: RithmicHistorySessionTransport) {
    transport.set_stop(Some(Arc::new(AtomicBool::new(true))));
    if let Err(error) = transport.close() {
        aeris_observability::diagnostic!(
            "Aeris Rithmic history session shutdown close failed: {error}"
        );
    }
}

#[derive(Debug)]
pub struct HistoryPlanError(String);

impl std::fmt::Display for HistoryPlanError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl HistoryPlanError {
    #[cfg(test)]
    fn ends_with(&self, suffix: &str) -> bool {
        self.0.ends_with(suffix)
    }
}

impl From<String> for HistoryPlanError {
    fn from(message: String) -> Self {
        Self(message)
    }
}

struct PreparedHistoryPlan {
    instrument: RithmicProviderInstrument,
    interval: ChartInterval,
    replay: ReplayEnvelope,
    cache_repairs: Vec<CacheRepair>,
    maximum_visible_bars: usize,
}

impl PreparedHistoryPlan {
    // Only called after the tail and every planned hole completed. The
    // intervening prefix was already verified. Never certify trimmed rows.
    fn store_completed(
        &self,
        cache: &mut RithmicBarCache,
        seconds: u32,
        bars: &[MarketBar],
        forming: bool,
    ) {
        let FormingPlan::Bucket {
            closed_before_unix_nanos: end,
        } = self.replay.forming
        else {
            return;
        };
        let mut start = self
            .cache_repairs
            .first()
            .map_or(self.replay.range.start_unix_nanos, |r| {
                r.range.start_unix_nanos
            });
        if bars.len() + usize::from(forming) >= self.maximum_visible_bars {
            let Some(first) = bars.first() else { return };
            start = start.max(first.exchange_timestamp_unix_nanos);
        } else if let Some(fallback) = self.replay.weekend_fallback_start_unix_nanos
            && bars
                .first()
                .is_some_and(|bar| bar.exchange_timestamp_unix_nanos < start)
        {
            start = fallback;
        }
        let from = bars.partition_point(|bar| bar.exchange_timestamp_unix_nanos < start);
        let descriptor = &self.instrument.descriptor;
        cache.store_closed(
            (&descriptor.venue_id, &descriptor.provider_symbol),
            seconds,
            (descriptor.price_scale, descriptor.quantity_scale),
            &bars[from..],
            start..end,
        );
    }

    fn live_repair(&mut self, window: Option<HistoryRange>) -> Result<(), HistoryPlanError> {
        // A current request with an explicit range is a live repair. Never use
        // the cached prefix or the closed-only viewport handoff for this replay.
        let Some(range) = window else { return Ok(()) };
        let ChartAggregation::FixedSeconds(seconds) = self.interval.aggregation() else {
            return Err(HistoryPlanError(
                "Expected a fixed Rithmic repair interval".into(),
            ));
        };
        let width = i64::from(seconds.get()) * NANOS_PER_SECOND;
        let closed = range.end_unix_nanos.div_euclid(width) * width;
        // collect_time_bars pads both edges before filtering by bucket start.
        let count = (closed - range.start_unix_nanos).div_euclid(width) + 3;
        let limit = usize::try_from(count)
            .ok()
            .and_then(NonZeroUsize::new)
            .filter(|n| n.get() <= MAXIMUM_REPLAY_BARS)
            .ok_or_else(|| HistoryPlanError("Rithmic repair exceeds the replay limit".into()))?;
        self.maximum_visible_bars = limit.get();
        self.replay.maximum_bars = limit;
        // Replay only whole seconds so the trigger's partial second stays buffered.
        let end = range.end_unix_nanos.div_euclid(NANOS_PER_SECOND) * NANOS_PER_SECOND;
        if end > range.start_unix_nanos {
            self.replay.range.end_unix_nanos = end;
        }
        self.replay.forming = FormingPlan::Bucket {
            closed_before_unix_nanos: closed,
        };
        Ok(())
    }
}

fn prepare_history_plan(
    series: &BarSeriesKey,
    provider_generation: u64,
    installed: &HistoryInstrument,
    window: HistoryFetchWindow,
) -> Result<PreparedHistoryPlan, HistoryPlanError> {
    validate_history_identity(series, provider_generation, installed)?;
    let interval = chart_interval(series.period)?;
    let maximum_visible_bars = bounded_visible_bars(window.maximum_bars);
    let replay = match window.range {
        Some(range) => explicit_replay_envelope(maximum_visible_bars, range)?,
        None => replay_envelope(interval, maximum_visible_bars, SystemTime::now())?,
    };
    let instrument = provider_instrument(installed)?;
    Ok(PreparedHistoryPlan {
        instrument,
        interval,
        replay,
        cache_repairs: Vec::new(),
        maximum_visible_bars,
    })
}

fn history_snapshot(
    instrument: &RithmicProviderInstrument,
    bars: Vec<MarketBar>,
    forming: Option<FormingBar>,
    handoff_boundary_unix_nanos: i64,
) -> ProviderHistorySnapshot {
    ProviderHistorySnapshot {
        price_scale: instrument.descriptor.price_scale,
        quantity_scale: instrument.descriptor.quantity_scale,
        bars,
        forming,
        handoff_boundary_unix_nanos: Some(handoff_boundary_unix_nanos),
        backwards_exhausted: false,
    }
}

/// How the trailing open period is separated from closed history.
#[derive(Clone, Copy)]
enum FormingPlan {
    /// A returned bar at or after this instant belongs to the open bucket.
    Bucket { closed_before_unix_nanos: i64 },
    /// Fold the trades after the newest complete bundle into the open bundle.
    Bundle { trades_per_bar: u32 },
    /// The adapter returns the session bucket still trading apart from the closed ones.
    Session,
    /// The provider only serves closed periods for this interval.
    Closed,
}

/// Fetches one bounded Rithmic history replay page for a demanded series.
///
/// # Errors
/// Returns an error for inconsistent identity, unsupported intervals, missing
/// vault credentials, transport failure, or cancellation.
pub fn fetch(
    series: &BarSeriesKey,
    provider_generation: u64,
    installed: &HistoryInstrument,
    window: HistoryFetchWindow,
    stop: &Arc<AtomicBool>,
) -> Result<ProviderHistorySnapshot, String> {
    if stop.load(Ordering::Acquire) {
        return Err("Rithmic history request was cancelled".to_string());
    }
    let plan = prepare_history_plan(series, provider_generation, installed, window)
        .map_err(|error| error.0)?;
    let connection = connect(Arc::clone(stop))?;
    let mut transport = RithmicHistorySessionTransport::try_new(
        connection,
        REPLAY_TIMEOUT,
        NonZeroUsize::new(MAXIMUM_CONTROL_MESSAGES).unwrap_or(NonZeroUsize::MIN),
    )
    .map_err(|_| "Rithmic history transport is unavailable".to_string())?;
    // Both replays run on one session, because the tick case needs a second
    // one-trade pass to rebuild the bundle that is still open.
    let collected = collect_replay(&mut transport, &plan, None, stop).map_err(|error| error.0);
    transport.close().map_err(|error| error.to_string())?;
    let (bars, forming, handoff_boundary_unix_nanos) = collected?;
    Ok(history_snapshot(
        &plan.instrument,
        bars,
        forming,
        handoff_boundary_unix_nanos,
    ))
}

fn bounded_visible_bars(requested: usize) -> usize {
    requested.clamp(1, MAXIMUM_REPLAY_BARS)
}

fn validate_history_identity(
    series: &BarSeriesKey,
    provider_generation: u64,
    installed: &HistoryInstrument,
) -> Result<(), HistoryPlanError> {
    // Instrument metadata is retained across provider reconnects. Its install
    // generation records when that metadata was resolved; the HistoryRequest's
    // provider generation is the current engine/session fence. Requiring those
    // to be equal forces an unrelated catalog re-selection after every
    // reconnect and makes multi-instrument recovery impossible.
    let mismatch = if provider_generation == 0 {
        Some("provider generation is unset")
    } else if installed.provider != "rithmic" {
        Some("installed provider is not Rithmic")
    } else if installed.instrument_id != series.instrument_id {
        Some("installed instrument differs from the series")
    } else if installed.entitlement_id != series.entitlement_id {
        Some("installed entitlement differs from the series")
    } else if installed.session_generation == 0 {
        Some("installed session generation is unset")
    } else if installed.session_generation > provider_generation {
        Some("installed session is newer than the request")
    } else if series.definition_version != 1 {
        Some("series definition version is unsupported")
    } else {
        None
    };
    mismatch.map_or(Ok(()), |reason| {
        Err(HistoryPlanError(format!(
            "Rithmic history identity is inconsistent: {reason}"
        )))
    })
}

type ReplayResult = (Vec<MarketBar>, Option<FormingBar>, i64);

#[derive(Clone, Copy)]
struct CacheRepair {
    range: HistoryRange,
    limit: NonZeroUsize,
}

/// Subtract completed replay spans, including confirmed no-trade periods.
/// Too many holes fall back to the original bounded covering request.
fn cache_interior_repairs(
    verified: &[std::ops::Range<i64>],
    interval_seconds: u32,
    window: std::ops::Range<i64>,
) -> Option<Vec<CacheRepair>> {
    let width = i64::from(interval_seconds) * NANOS_PER_SECOND;
    let mut cursor = window.start;
    let mut repairs = Vec::new();
    for span in verified {
        if cursor >= window.end {
            break;
        }
        let end = span.start.min(window.end);
        if cursor < end {
            let count = usize::try_from((end - cursor + width - 1) / width)
                .ok()?
                .checked_add(4)?;
            if count > MAXIMUM_REPLAY_BARS || repairs.len() == MAXIMUM_CACHE_REPAIR_RANGES {
                return None;
            }
            repairs.push(CacheRepair {
                range: HistoryRange {
                    start_unix_nanos: cursor,
                    end_unix_nanos: end,
                },
                limit: NonZeroUsize::new(count)?,
            });
        }
        cursor = cursor.max(span.end);
    }
    (cursor >= window.end).then_some(repairs)
}

fn fetch_cache_repairs(
    transport: &mut impl RithmicHistoryTransport,
    plan: &PreparedHistoryPlan,
    bars: &mut Vec<MarketBar>,
    stop: &Arc<AtomicBool>,
) -> Result<(), HistoryPlanError> {
    for repair in &plan.cache_repairs {
        if stop.load(Ordering::Acquire) {
            return Err(HistoryPlanError(
                "Rithmic history request was cancelled".into(),
            ));
        }
        bars.extend(
            collect_rithmic_chart_history(
                transport,
                &plan.instrument,
                plan.interval,
                repair.range,
                repair.limit,
            )
            .map_err(|error| error.to_string())?,
        );
    }
    Ok(())
}

fn fetch_replay_bars(
    transport: &mut impl RithmicHistoryTransport,
    plan: &PreparedHistoryPlan,
    stop: &Arc<AtomicBool>,
) -> Result<(Vec<MarketBar>, Option<MarketBar>), HistoryPlanError> {
    let instrument = &plan.instrument;
    let interval = plan.interval;
    let replay = plan.replay;
    Ok(if matches!(replay.forming, FormingPlan::Session) {
        let history = collect_rithmic_session_history(
            transport,
            instrument,
            interval,
            replay.range,
            replay.maximum_bars,
        )
        .map_err(|error| error.to_string())?;
        (history.closed, history.open)
    } else {
        let mut fetched = collect_rithmic_chart_history(
            transport,
            instrument,
            interval,
            replay.range,
            replay.maximum_bars,
        )
        .map_err(|error| error.to_string())?;
        // Fast weekday window may cross a weekend or holiday closure and return
        // significantly fewer bars than requested. Expand once back to the full
        // 4-day closure boundary whenever fewer than 75% of the requested bars
        // arrived, fetching only the earlier non-overlapping slice.
        if fetched.len() < (plan.maximum_visible_bars.saturating_mul(3)) / 4
            && let Some(full_start_unix_nanos) = replay.weekend_fallback_start_unix_nanos
            && full_start_unix_nanos < replay.range.start_unix_nanos
            && !stop.load(Ordering::Acquire)
        {
            let fallback_range = HistoryRange {
                start_unix_nanos: full_start_unix_nanos,
                end_unix_nanos: replay.range.start_unix_nanos,
            };
            let interval_seconds = match interval.aggregation() {
                ChartAggregation::FixedSeconds(seconds) => u64::from(seconds.get()),
                ChartAggregation::Trades(_) | ChartAggregation::CalendarMonth => 60,
            };
            let span_seconds = u64::try_from(
                (fallback_range.end_unix_nanos - fallback_range.start_unix_nanos)
                    .div_euclid(NANOS_PER_SECOND)
                    .max(1),
            )
            .unwrap_or(1);
            let fallback_bars = usize::try_from(span_seconds.div_ceil(interval_seconds))
                .unwrap_or(MAXIMUM_REPLAY_BARS)
                .saturating_add(3)
                .clamp(1, MAXIMUM_REPLAY_BARS);
            let older = collect_rithmic_chart_history(
                transport,
                instrument,
                interval,
                fallback_range,
                NonZeroUsize::new(fallback_bars).unwrap_or(NonZeroUsize::MIN),
            )
            .map_err(|error| error.to_string())?;
            if !older.is_empty() {
                fetched.extend(older);
            }
        }
        (fetched, None)
    })
}

/// Runs replay passes (with adaptive weekend/holiday expansion and optional
/// cached-bar merge) and returns closed history, the open period, and the
/// handoff boundary.
fn collect_replay(
    transport: &mut impl RithmicHistoryTransport,
    plan: &PreparedHistoryPlan,
    cached_bars: Option<&[MarketBar]>,
    stop: &Arc<AtomicBool>,
) -> Result<ReplayResult, HistoryPlanError> {
    let (mut bars, mut open_session) = fetch_replay_bars(transport, plan, stop)?;
    let maximum_visible_bars = plan.maximum_visible_bars;
    let replay = plan.replay;
    if let Some(cached) = cached_bars {
        fetch_cache_repairs(transport, plan, &mut bars, stop)?;
        let mut merged = BTreeMap::<i64, MarketBar>::new();
        // A successful replay supersedes even rows absent from its response.
        for bar in cached {
            if bar.exchange_timestamp_unix_nanos < replay.range.start_unix_nanos {
                merged.insert(bar.exchange_timestamp_unix_nanos, *bar);
            }
        }
        for bar in bars {
            merged.insert(bar.exchange_timestamp_unix_nanos, bar);
        }
        bars = merged.into_values().collect();
    } else {
        bars.sort_unstable_by_key(|bar| bar.exchange_timestamp_unix_nanos);
        bars.dedup_by_key(|bar| bar.exchange_timestamp_unix_nanos);
    }
    if bars.len() > maximum_visible_bars {
        bars.drain(..bars.len() - maximum_visible_bars);
    }
    // One completed bar always has to remain: a series whose only bar is
    // still open has no history to hand over.
    if bars.is_empty() {
        bars.extend(open_session.take());
    }
    if bars.is_empty() {
        if let FormingPlan::Bucket {
            closed_before_unix_nanos,
        } = replay.forming
        {
            let (forming, boundary) =
                split_time_bucket(transport, plan, &mut bars, closed_before_unix_nanos, stop);
            return Ok((bars, forming, boundary));
        }
        return Ok(empty_replay_result(replay));
    }
    for (index, bar) in bars.iter_mut().enumerate() {
        bar.source_sequence = u64::try_from(index)
            .ok()
            .and_then(|value| value.checked_add(1))
            .ok_or_else(|| "Rithmic history sequence overflowed".to_string())?;
    }
    let (forming, boundary) = split_forming_period(transport, plan, &mut bars, open_session, stop)?;
    Ok((bars, forming, boundary))
}

/// A replay that completed with no bars is the provider's answer for that
/// window, not a transport fault: retrying the same window returns the same
/// nothing and costs another history-plant login. It is reported as an empty
/// snapshot so the market service records it once instead of retrying.
fn empty_replay_result(replay: ReplayEnvelope) -> (Vec<MarketBar>, Option<FormingBar>, i64) {
    (Vec::new(), None, replay.range.end_unix_nanos)
}

/// Separates the period the replay caught mid-flight from closed history.
///
/// History is a record of closed periods; a half-built bar written into it stays
/// wrong until the period ends, which on an hourly or daily chart is a long time
/// to show bad data. The open period is handed to the live handoff instead,
/// which is what gives a freshly selected chart the OHLCV that accrued before
/// the trader got there.
///
/// The returned instant is the handoff boundary: every buffered trade at or
/// before it is already inside what is returned here, and replaying it would
/// count it twice.
fn split_forming_period(
    transport: &mut impl RithmicHistoryTransport,
    plan: &PreparedHistoryPlan,
    bars: &mut Vec<MarketBar>,
    open_session: Option<MarketBar>,
    stop: &Arc<AtomicBool>,
) -> Result<(Option<FormingBar>, i64), HistoryPlanError> {
    let replay = plan.replay;
    let instrument = &plan.instrument;
    match replay.forming {
        FormingPlan::Closed => Ok((None, replay.range.end_unix_nanos)),
        FormingPlan::Session => {
            let forming = open_session
                .map(|mut bar| {
                    bar.source_sequence = bars
                        .last()
                        .and_then(|last| last.source_sequence.checked_add(1))
                        .ok_or_else(|| "Rithmic history sequence overflowed".to_string())?;
                    Ok::<_, String>(FormingBar { bar, trades: None })
                })
                .transpose()?;
            // The open trading date was replayed up to the end of the window.
            Ok((forming, replay.range.end_unix_nanos))
        }
        FormingPlan::Bucket {
            closed_before_unix_nanos,
        } => Ok(split_time_bucket(
            transport,
            plan,
            bars,
            closed_before_unix_nanos,
            stop,
        )),
        FormingPlan::Bundle { trades_per_bar } => {
            if stop.load(Ordering::Acquire) {
                return Err(HistoryPlanError(
                    "Rithmic history request was cancelled".to_string(),
                ));
            }
            let newest = bars
                .last()
                .ok_or_else(|| "Rithmic history is empty".to_string())?;
            let after_unix_nanos = newest.exchange_timestamp_unix_nanos;
            let sequence = newest
                .source_sequence
                .checked_add(1)
                .ok_or_else(|| "Rithmic history sequence overflowed".to_string())?;
            let forming = forming_tick_bundle(
                transport,
                instrument,
                trades_per_bar,
                after_unix_nanos,
                replay.range.end_unix_nanos,
                sequence,
            )?;
            let boundary = forming.as_ref().map_or(after_unix_nanos, |forming| {
                forming.bar.exchange_timestamp_unix_nanos
            });
            Ok((forming, boundary))
        }
    }
}

fn split_time_bucket(
    transport: &mut impl RithmicHistoryTransport,
    plan: &PreparedHistoryPlan,
    bars: &mut Vec<MarketBar>,
    closed_before_unix_nanos: i64,
    stop: &Arc<AtomicBool>,
) -> (Option<FormingBar>, i64) {
    let replay = plan.replay;
    let closed =
        bars.partition_point(|bar| bar.exchange_timestamp_unix_nanos < closed_before_unix_nanos);
    let native = bars.get(closed).copied().filter(|bar| {
        bar.exchange_timestamp_unix_nanos == closed_before_unix_nanos && bar.validate().is_ok()
    });
    bars.truncate(closed);
    let full_seconds_end = replay
        .range
        .end_unix_nanos
        .div_euclid(NANOS_PER_SECOND)
        .saturating_mul(NANOS_PER_SECOND);
    if closed_before_unix_nanos < replay.range.end_unix_nanos
        && !stop.load(Ordering::Acquire)
        && let Some(sequence) = bars
            .last()
            .map_or(Some(1), |last| last.source_sequence.checked_add(1))
        && let Some((forming, boundary)) = forming_time_bucket_hierarchical(
            transport,
            plan,
            closed_before_unix_nanos,
            sequence,
            stop,
        )
        && (native.is_none() || boundary == full_seconds_end.saturating_sub(1))
    {
        return (Some(forming), boundary);
    }
    // The native sample has no last trade marker. Retain it for display but
    // put the covered boundary before it, so the runtime won't merge blindly.
    (
        native.map(|bar| FormingBar { bar, trades: None }),
        closed_before_unix_nanos.saturating_sub(1),
    )
}

/// Rebuilds the currently forming time bar hierarchically from 1-minute and
/// 1-second time-bar replays over `[bucket_open_unix_nanos, end_unix_nanos]`
/// when `RequestTimeBarReplay` returned only closed bars.
///
/// Using sub-interval time bars instead of 1-tick replays works for every
/// fixed timeframe (`5s`..`12h`, including `1h`/`4h`) and never hits tick
/// volume caps on active futures (ES/NQ). Stamps the resulting bar strictly on
/// `bucket_open_unix_nanos` and returns the exact exchange-clock end of the
/// newest folded sub-bar as the live-handoff boundary (never local wall time).
fn forming_time_bucket_hierarchical(
    transport: &mut impl RithmicHistoryTransport,
    plan: &PreparedHistoryPlan,
    bucket_open_unix_nanos: i64,
    source_sequence: u64,
    stop: &Arc<AtomicBool>,
) -> Option<(FormingBar, i64)> {
    let instrument = &plan.instrument;
    let end_unix_nanos = plan.replay.range.end_unix_nanos;
    let ChartAggregation::FixedSeconds(interval_seconds) = plan.interval.aggregation() else {
        return None;
    };
    let interval_secs = i64::from(interval_seconds.get());
    if interval_secs <= 1 {
        return None;
    }
    let bucket_open_secs = bucket_open_unix_nanos.div_euclid(NANOS_PER_SECOND);
    let end_secs = end_unix_nanos.div_euclid(NANOS_PER_SECOND);
    if end_secs <= bucket_open_secs {
        return None;
    }

    let mut sub_bars: Vec<(MarketBar, i64)> = Vec::new();
    let mut second_start_secs = bucket_open_secs;

    // Pass 1: for intervals > 1m, cover all closed 1-minute buckets from
    // `bucket_open_secs` up to the latest closed minute boundary.
    if interval_secs > 60 {
        let minute_end_secs = end_secs - end_secs.rem_euclid(60);
        if minute_end_secs > bucket_open_secs && !stop.load(Ordering::Acquire) {
            append_minute_tail(
                transport,
                instrument,
                bucket_open_secs,
                minute_end_secs,
                &mut sub_bars,
            )?;
            second_start_secs = minute_end_secs;
        }
    }

    // Pass 2: cover the remaining sub-minute tail (`<= 59s`, or the full open
    // bucket for `<= 60s` timeframes) using 1-second bars.
    if second_start_secs < end_secs
        && end_secs - second_start_secs <= 120
        && !stop.load(Ordering::Acquire)
    {
        append_second_tail(
            transport,
            instrument,
            second_start_secs,
            end_secs,
            &mut sub_bars,
        )?;
    }

    fold_sub_bars_into_forming_bar(bucket_open_unix_nanos, source_sequence, sub_bars)
}

fn append_minute_tail(
    transport: &mut impl RithmicHistoryTransport,
    instrument: &RithmicProviderInstrument,
    bucket_open_secs: i64,
    minute_end_secs: i64,
    sub_bars: &mut Vec<(MarketBar, i64)>,
) -> Option<()> {
    let minute_span = minute_end_secs - bucket_open_secs;
    let max_minute_bars = usize::try_from(minute_span / 60)
        .unwrap_or(MAXIMUM_REPLAY_BARS)
        .saturating_add(4)
        .clamp(1, MAXIMUM_REPLAY_BARS);
    let range = HistoryRange {
        start_unix_nanos: bucket_open_secs.checked_mul(NANOS_PER_SECOND)?,
        end_unix_nanos: minute_end_secs.checked_mul(NANOS_PER_SECOND)?,
    };
    match collect_rithmic_chart_history(
        transport,
        instrument,
        ChartInterval::Minute1,
        range,
        NonZeroUsize::new(max_minute_bars).unwrap_or(NonZeroUsize::MIN),
    ) {
        Ok(minute_bars) => {
            for bar in minute_bars {
                if bar.exchange_timestamp_seconds >= bucket_open_secs
                    && bar.exchange_timestamp_seconds < minute_end_secs
                {
                    sub_bars.push((bar, 60));
                }
            }
        }
        Err(error) => {
            aeris_observability::diagnostic!(
                "Aeris Rithmic forming-bar 1m tail skipped for {}:{}: {error}",
                instrument.descriptor.venue_id,
                instrument.descriptor.provider_symbol
            );
            return None;
        }
    }
    Some(())
}

fn append_second_tail(
    transport: &mut impl RithmicHistoryTransport,
    instrument: &RithmicProviderInstrument,
    second_start_secs: i64,
    end_secs: i64,
    sub_bars: &mut Vec<(MarketBar, i64)>,
) -> Option<()> {
    let second_span = end_secs - second_start_secs;
    let max_second_bars = usize::try_from(second_span)
        .unwrap_or(120)
        .saturating_add(4)
        .clamp(1, MAXIMUM_REPLAY_BARS);
    let range = HistoryRange {
        start_unix_nanos: second_start_secs.checked_mul(NANOS_PER_SECOND)?,
        end_unix_nanos: end_secs.checked_mul(NANOS_PER_SECOND)?,
    };
    match collect_rithmic_chart_history(
        transport,
        instrument,
        ChartInterval::Second1,
        range,
        NonZeroUsize::new(max_second_bars).unwrap_or(NonZeroUsize::MIN),
    ) {
        Ok(second_bars) => {
            for bar in second_bars {
                if bar.exchange_timestamp_seconds >= second_start_secs
                    && bar.exchange_timestamp_seconds < end_secs
                {
                    sub_bars.push((bar, 1));
                }
            }
        }
        Err(error) => {
            aeris_observability::diagnostic!(
                "Aeris Rithmic forming-bar 1s tail skipped for {}:{}: {error}",
                instrument.descriptor.venue_id,
                instrument.descriptor.provider_symbol
            );
            // If 1m bars already succeeded, still return them with their exact
            // 1m handoff boundary so live/buffered ticks fill the final seconds.
        }
    }
    Some(())
}

/// Folds ordered `(sub_bar, sub_bar_duration_seconds)` entries into a single
/// forming [`MarketBar`] stamped at `bucket_open_unix_nanos`, returning the
/// exact exchange-clock end of the newest folded sub-bar as the handoff
/// boundary.
fn fold_sub_bars_into_forming_bar(
    bucket_open_unix_nanos: i64,
    source_sequence: u64,
    mut sub_bars: Vec<(MarketBar, i64)>,
) -> Option<(FormingBar, i64)> {
    sub_bars.retain(|(bar, _)| bar.exchange_timestamp_unix_nanos >= bucket_open_unix_nanos);
    sub_bars.sort_unstable_by_key(|(bar, _)| bar.exchange_timestamp_unix_nanos);
    let (first, _) = *sub_bars.first()?;
    if first.exchange_timestamp_unix_nanos != bucket_open_unix_nanos {
        return None;
    }
    let mut bar = MarketBar {
        source_sequence,
        exchange_timestamp_seconds: bucket_open_unix_nanos.div_euclid(NANOS_PER_SECOND),
        exchange_timestamp_unix_nanos: bucket_open_unix_nanos,
        volume: 0,
        ..first
    };
    let mut next_open = bucket_open_unix_nanos;
    for (sub, duration_secs) in sub_bars {
        if sub.exchange_timestamp_unix_nanos != next_open {
            break; // No provider watermark proves that an intervening hole is empty.
        }
        bar.high = bar.high.max(sub.high);
        bar.low = bar.low.min(sub.low);
        bar.close = sub.close;
        bar.volume = bar.volume.checked_add(sub.volume)?;
        next_open = next_open.checked_add(duration_secs.checked_mul(NANOS_PER_SECOND)?)?;
    }
    bar.validate().ok()?;
    Some((
        FormingBar { bar, trades: None },
        next_open.saturating_sub(1),
    ))
}

/// Rebuilds the still-open tick bundle from one-trade history.
///
/// Returns `None` when the bundle cannot be reconstructed unambiguously — no
/// trades since the newest complete bundle, or so many that complete bundles
/// must have been missed. Guessing there would put a fabricated candle on the
/// chart, which is worse than opening the bundle on the next live trade.
fn forming_tick_bundle(
    transport: &mut impl RithmicHistoryTransport,
    instrument: &RithmicProviderInstrument,
    trades_per_bar: u32,
    after_unix_nanos: i64,
    end_unix_nanos: i64,
    source_sequence: u64,
) -> Result<Option<FormingBar>, String> {
    let start_unix_nanos = after_unix_nanos
        .div_euclid(NANOS_PER_SECOND)
        .checked_mul(NANOS_PER_SECOND)
        .ok_or_else(|| "Rithmic forming range overflowed".to_string())?;
    if start_unix_nanos >= end_unix_nanos {
        return Ok(None);
    }
    let trades = collect_rithmic_trade_history(
        transport,
        instrument,
        HistoryRange {
            start_unix_nanos,
            end_unix_nanos,
        },
        NonZeroUsize::new(MAXIMUM_FORMING_TRADES).unwrap_or(NonZeroUsize::MIN),
    )
    .map_err(|error| error.to_string())?;
    let mut open = trades
        .into_iter()
        .filter(|trade| trade.exchange_timestamp_unix_nanos > after_unix_nanos)
        .collect::<Vec<_>>();
    open.sort_unstable_by_key(|trade| trade.exchange_timestamp_unix_nanos);
    if open.is_empty() || open.len() >= usize::try_from(trades_per_bar).unwrap_or(usize::MAX) {
        return Ok(None);
    }
    let first = *open
        .first()
        .ok_or_else(|| "Rithmic forming bundle is empty".to_string())?;
    let last = *open
        .last()
        .ok_or_else(|| "Rithmic forming bundle is empty".to_string())?;
    let mut bar = MarketBar {
        source_sequence,
        exchange_timestamp_seconds: last.exchange_timestamp_seconds,
        exchange_timestamp_unix_nanos: last.exchange_timestamp_unix_nanos,
        open: first.open,
        high: first.high,
        low: first.low,
        close: last.close,
        volume: 0,
    };
    for trade in &open {
        bar.high = bar.high.max(trade.high);
        bar.low = bar.low.min(trade.low);
        bar.volume = bar
            .volume
            .checked_add(trade.volume)
            .ok_or_else(|| "Rithmic forming volume overflowed".to_string())?;
    }
    bar.validate().map_err(|error| error.to_string())?;
    Ok(Some(FormingBar {
        bar,
        trades: Some(u32::try_from(open.len()).unwrap_or(trades_per_bar)),
    }))
}

fn provider_instrument(installed: &HistoryInstrument) -> Result<RithmicProviderInstrument, String> {
    Ok(RithmicProviderInstrument {
        descriptor: InstrumentDescriptor {
            instrument_id: installed.instrument_id.clone(),
            provider_symbol: installed.provider_symbol.clone(),
            display_symbol: installed.display_symbol.clone(),
            venue_id: installed.venue_id.clone(),
            price_scale: u8::try_from(installed.price_scale)
                .map_err(|_| "Rithmic price scale is invalid".to_string())?,
            quantity_scale: u8::try_from(installed.quantity_scale)
                .map_err(|_| "Rithmic quantity scale is invalid".to_string())?,
            price_increment: installed.price_increment,
            contract: installed.contract.as_ref().map(|metadata| {
                Box::new(InstrumentContractMetadata {
                    point_value: metadata.point_value,
                    currency: metadata.currency.clone(),
                    expiration_date: metadata.expiration_date.clone(),
                    first_notice_date: metadata.first_notice_date.clone(),
                    last_trade_date: metadata.last_trade_date.clone(),
                    instrument_class: None,
                })
            }),
        },
        entitlement_id: installed.entitlement_id.clone(),
        subscription: crate::RithmicReadOnlySubscription::LEVEL_ONE,
        order_levels: false,
    })
}

fn connect(stop: Arc<AtomicBool>) -> Result<crate::RithmicHistoryConnection, String> {
    let vault = NativeCredentialVault::new(RITHMIC_VAULT_SERVICE)
        .map_err(|_| "native credential vault unavailable".to_string())?;
    let mut stored = vault
        .load(RITHMIC_LOGIN_VAULT_KEY)
        .map_err(|_| "Saved Rithmic login could not be loaded".to_string())?
        .ok_or_else(|| "Connect Rithmic in Accounts to load history".to_string())?;
    let copied = RithmicCredentialBytes::try_copy_from_vault(&stored)
        .map_err(|_| "Saved Rithmic login is unreadable; save it again".to_string());
    stored.zeroize();
    let copied = copied?;
    let credentials = copied
        .credentials()
        .map_err(|_| "Saved Rithmic login is unreadable; save it again".to_string())?;
    RithmicSession::discover_and_login_history(
        credentials,
        RithmicApplication {
            name: RITHMIC_APPLICATION_NAME,
            version: env!("CARGO_PKG_VERSION"),
        },
        RithmicSessionLimits::default(),
        Some(stop),
    )
    .map_err(|error| format!("Rithmic history login failed: {error}"))
}

#[derive(Clone, Copy)]
struct ReplayEnvelope {
    range: HistoryRange,
    maximum_bars: NonZeroUsize,
    forming: FormingPlan,
    /// Optional earlier start boundary covering the full 4-day non-trading gap
    /// when a tight weekday initial replay returns fewer bars than requested.
    weekend_fallback_start_unix_nanos: Option<i64>,
}

/// Tight closure padding for the first replay pass during normal trading days.
/// Covers daily CME maintenance breaks without downloading 4 extra days
/// (~5,760 wasted 1m bars) on every chart load; weekends/holidays fall back
/// automatically via `weekend_fallback_start_unix_nanos`.
const fn fast_closure_padding(interval_seconds: u64) -> u64 {
    if interval_seconds < 60 {
        0
    } else if interval_seconds <= 900 {
        4 * 60 * 60
    } else if interval_seconds <= 3_600 {
        12 * 60 * 60
    } else {
        24 * 60 * 60
    }
}

fn cacheable_fixed_interval_seconds(interval: ChartInterval, is_current: bool) -> Option<u32> {
    if !is_current {
        return None;
    }
    match interval.aggregation() {
        ChartAggregation::FixedSeconds(seconds) if seconds.get() >= 60 => Some(seconds.get()),
        _ => None,
    }
}

fn build_bar_cache_tail_envelope(
    full_replay: ReplayEnvelope,
    interval_seconds: u32,
    verified_end: i64,
) -> Option<ReplayEnvelope> {
    let FormingPlan::Bucket {
        closed_before_unix_nanos,
    } = full_replay.forming
    else {
        return None;
    };
    let covered_end_seconds = verified_end.div_euclid(NANOS_PER_SECOND);
    let closed_before_seconds = closed_before_unix_nanos.div_euclid(NANOS_PER_SECOND);
    let end_seconds = full_replay
        .range
        .end_unix_nanos
        .div_euclid(NANOS_PER_SECOND);
    if covered_end_seconds <= 0
        || closed_before_seconds.saturating_sub(covered_end_seconds)
            > BAR_CACHE_TAIL_MAX_GAP_SECONDS
    {
        return None;
    }
    let overlap_seconds = i64::from(interval_seconds).saturating_mul(2);
    let tail_start_seconds = covered_end_seconds
        .min(closed_before_seconds)
        .saturating_sub(overlap_seconds)
        .max(
            full_replay
                .range
                .start_unix_nanos
                .div_euclid(NANOS_PER_SECOND),
        );
    if tail_start_seconds >= end_seconds {
        return None;
    }
    let span_seconds = u64::try_from(end_seconds - tail_start_seconds).ok()?;
    let tail_bars = usize::try_from(span_seconds.div_ceil(u64::from(interval_seconds)))
        .ok()?
        .saturating_add(4);
    if tail_bars > MAXIMUM_REPLAY_BARS {
        return None;
    }
    let range = history_range(
        u64::try_from(tail_start_seconds).ok()?,
        u64::try_from(end_seconds).ok()?,
    )
    .ok()?;
    Some(ReplayEnvelope {
        range,
        maximum_bars: NonZeroUsize::new(tail_bars).unwrap_or(NonZeroUsize::MIN),
        forming: full_replay.forming,
        weekend_fallback_start_unix_nanos: None,
    })
}

fn forming_plan(
    interval: ChartInterval,
    closed_before_seconds: u64,
) -> Result<FormingPlan, String> {
    Ok(if interval == ChartInterval::Tick100 {
        FormingPlan::Bundle {
            trades_per_bar: match interval.aggregation() {
                ChartAggregation::Trades(trades) => trades.get(),
                ChartAggregation::FixedSeconds(_) | ChartAggregation::CalendarMonth => {
                    return Err("Rithmic tick interval has no trade count".to_string());
                }
            },
        }
    } else {
        FormingPlan::Bucket {
            closed_before_unix_nanos: i64::try_from(closed_before_seconds)
                .ok()
                .and_then(|seconds| seconds.checked_mul(NANOS_PER_SECOND))
                .ok_or_else(|| "Rithmic forming boundary overflowed".to_string())?,
        }
    })
}

fn replay_envelope(
    interval: ChartInterval,
    maximum_visible_bars: usize,
    now: SystemTime,
) -> Result<ReplayEnvelope, String> {
    let now_seconds = now
        .duration_since(UNIX_EPOCH)
        .map_err(|_| "system clock is invalid".to_string())?
        .as_secs();
    if let RithmicChartAggregation::DailySessions { period } = rithmic_chart_aggregation(interval) {
        return aggregate_replay_envelope(now_seconds, period, maximum_visible_bars);
    }
    let interval_seconds = match interval.aggregation() {
        ChartAggregation::FixedSeconds(seconds) => u64::from(seconds.get()),
        ChartAggregation::Trades(_) | ChartAggregation::CalendarMonth => 60,
    };
    // The window runs to *now*, not to the last closed boundary, so the reply
    // also carries the period that is still open. It is split back out in
    // `split_forming_period`; history keeps only closed periods.
    let closed_before_seconds = now_seconds - now_seconds % interval_seconds;
    let end_seconds = now_seconds;
    let forming = forming_plan(interval, closed_before_seconds)?;
    // The replay returns the first bars of its window, so the window has to end at the bars
    // the chart shows. Padding a second-bar window with the longest market closure would fill
    // the replay cap with second bars from days ago. For >= 1m bars we request a tight weekday
    // window first and keep the full 4-day closure boundary as a weekend/holiday fallback.
    let closure_padding = fast_closure_padding(interval_seconds);
    let full_closure_padding = if interval_seconds < 60 {
        0
    } else {
        MAXIMUM_NON_TRADING_GAP_SECONDS
    };
    let span_seconds = interval_seconds
        .checked_mul(maximum_visible_bars as u64)
        .and_then(|span| span.checked_add(closure_padding))
        .ok_or_else(|| "Rithmic visible range overflowed".to_string())?;
    let start_seconds = closed_before_seconds
        .checked_sub(span_seconds)
        .ok_or_else(|| "Rithmic visible range underflowed".to_string())?;
    let weekend_fallback_start_unix_nanos = if full_closure_padding > closure_padding {
        let full_span = interval_seconds
            .checked_mul(maximum_visible_bars as u64)
            .and_then(|span| span.checked_add(full_closure_padding));
        full_span
            .and_then(|span| closed_before_seconds.checked_sub(span))
            .and_then(|secs| i64::try_from(secs).ok())
            .and_then(|secs| secs.checked_mul(NANOS_PER_SECOND))
    } else {
        None
    };
    let theoretical_bars = if interval == ChartInterval::Tick100 {
        MAXIMUM_REPLAY_BARS
    } else {
        usize::try_from(span_seconds.div_ceil(interval_seconds))
            .ok()
            .and_then(|bars| bars.checked_add(3))
            .ok_or_else(|| "Rithmic visible range overflowed".to_string())?
    };
    if theoretical_bars > MAXIMUM_REPLAY_BARS {
        return Err("Rithmic visible range exceeds replay capacity".to_string());
    }
    Ok(ReplayEnvelope {
        range: history_range(start_seconds, end_seconds)?,
        maximum_bars: NonZeroUsize::new(theoretical_bars).unwrap_or(NonZeroUsize::MIN),
        forming,
        weekend_fallback_start_unix_nanos,
    })
}

fn explicit_replay_envelope(
    maximum_visible_bars: usize,
    range: HistoryRange,
) -> Result<ReplayEnvelope, String> {
    if range.start_unix_nanos >= range.end_unix_nanos {
        return Err("Rithmic visible history range is empty".to_string());
    }
    let range = align_explicit_replay_range(range)?;
    Ok(ReplayEnvelope {
        range,
        maximum_bars: NonZeroUsize::new(maximum_visible_bars.clamp(1, MAXIMUM_REPLAY_BARS))
            .unwrap_or(NonZeroUsize::MIN),
        // Viewport repairs are behind the installed live edge, so they never
        // invent an open bucket. The existing realtime handoff remains owner
        // of the forming candle while the repair replaces completed history.
        forming: FormingPlan::Closed,
        weekend_fallback_start_unix_nanos: None,
    })
}

fn align_explicit_replay_range(range: HistoryRange) -> Result<HistoryRange, String> {
    let start_seconds = range.start_unix_nanos.div_euclid(NANOS_PER_SECOND);
    let mut end_seconds = range.end_unix_nanos.div_euclid(NANOS_PER_SECOND);
    if range.end_unix_nanos.rem_euclid(NANOS_PER_SECOND) != 0 {
        end_seconds = end_seconds
            .checked_add(1)
            .ok_or_else(|| "Rithmic visible history range overflowed".to_string())?;
    }
    let start_unix_nanos = start_seconds
        .checked_mul(NANOS_PER_SECOND)
        .ok_or_else(|| "Rithmic visible history range overflowed".to_string())?;
    let end_unix_nanos = end_seconds
        .checked_mul(NANOS_PER_SECOND)
        .ok_or_else(|| "Rithmic visible history range overflowed".to_string())?;
    if start_unix_nanos >= end_unix_nanos {
        return Err("Rithmic visible history range is empty".to_string());
    }
    Ok(HistoryRange {
        start_unix_nanos,
        end_unix_nanos,
    })
}

fn aggregate_replay_envelope(
    now_seconds: u64,
    period: RithmicDailyAggregation,
    maximum_visible_bars: usize,
) -> Result<ReplayEnvelope, String> {
    const DAY_SECONDS: u64 = 24 * 60 * 60;
    let maximum_days_per_bar = match period {
        RithmicDailyAggregation::Days(days) => usize::from(days.get()),
        RithmicDailyAggregation::Week => 7,
        RithmicDailyAggregation::Month => 31,
    };
    // Every bucket is built from one-day bars and a daily replay holds one bar
    // per trading date, so the window never spans more dates than one replay.
    let source_days = maximum_visible_bars
        .saturating_add(1)
        .saturating_mul(maximum_days_per_bar)
        .saturating_add(
            usize::try_from(MAXIMUM_NON_TRADING_GAP_SECONDS / DAY_SECONDS).unwrap_or(usize::MAX),
        )
        .min(MAXIMUM_REPLAY_BARS - 1);
    let span_seconds = u64::try_from(source_days)
        .ok()
        .and_then(|days| days.checked_mul(DAY_SECONDS))
        .ok_or_else(|| "Rithmic aggregate range overflowed".to_string())?;
    let start_seconds = now_seconds
        .checked_sub(span_seconds)
        .ok_or_else(|| "Rithmic aggregate range underflowed".to_string())?;
    Ok(ReplayEnvelope {
        // The window runs to now so the trading date still open is replayed
        // too; the adapter splits its bucket from the closed ones.
        range: history_range(start_seconds, now_seconds)?,
        // A span of whole days touches at most one more trading date.
        maximum_bars: NonZeroUsize::new(source_days + 1).unwrap_or(NonZeroUsize::MIN),
        forming: FormingPlan::Session,
        weekend_fallback_start_unix_nanos: None,
    })
}

fn history_range(start_seconds: u64, end_seconds: u64) -> Result<HistoryRange, String> {
    Ok(HistoryRange {
        start_unix_nanos: i64::try_from(start_seconds)
            .ok()
            .and_then(|seconds| seconds.checked_mul(NANOS_PER_SECOND))
            .ok_or_else(|| "Rithmic history range overflowed".to_string())?,
        end_unix_nanos: i64::try_from(end_seconds)
            .ok()
            .and_then(|seconds| seconds.checked_mul(NANOS_PER_SECOND))
            .ok_or_else(|| "Rithmic history range overflowed".to_string())?,
    })
}

/// Maps a runtime [`BarPeriod`] to the corresponding Rithmic chart interval.
///
/// # Errors
/// Returns an error when Rithmic does not serve history for `period`.
pub fn chart_interval(period: BarPeriod) -> Result<ChartInterval, String> {
    match period {
        BarPeriod::Tick { trades: 100 } => Ok(ChartInterval::Tick100),
        BarPeriod::Time { seconds: 1 } => Ok(ChartInterval::Second1),
        BarPeriod::Time { seconds: 5 } => Ok(ChartInterval::Second5),
        BarPeriod::Time { seconds: 10 } => Ok(ChartInterval::Second10),
        BarPeriod::Time { seconds: 15 } => Ok(ChartInterval::Second15),
        BarPeriod::Time { seconds: 30 } => Ok(ChartInterval::Second30),
        BarPeriod::Time { seconds: 45 } => Ok(ChartInterval::Second45),
        BarPeriod::Time { seconds: 60 } => Ok(ChartInterval::Minute1),
        BarPeriod::Time { seconds: 120 } => Ok(ChartInterval::Minute2),
        BarPeriod::Time { seconds: 180 } => Ok(ChartInterval::Minute3),
        BarPeriod::Time { seconds: 300 } => Ok(ChartInterval::Minute5),
        BarPeriod::Time { seconds: 600 } => Ok(ChartInterval::Minute10),
        BarPeriod::Time { seconds: 900 } => Ok(ChartInterval::Minute15),
        BarPeriod::Time { seconds: 1_800 } => Ok(ChartInterval::Minute30),
        BarPeriod::Time { seconds: 2_700 } => Ok(ChartInterval::Minute45),
        BarPeriod::Time { seconds: 3_600 } => Ok(ChartInterval::Hour1),
        BarPeriod::Time { seconds: 7_200 } => Ok(ChartInterval::Hour2),
        BarPeriod::Time { seconds: 10_800 } => Ok(ChartInterval::Hour3),
        BarPeriod::Time { seconds: 14_400 } => Ok(ChartInterval::Hour4),
        BarPeriod::Time { seconds: 21_600 } => Ok(ChartInterval::Hour6),
        BarPeriod::Time { seconds: 28_800 } => Ok(ChartInterval::Hour8),
        BarPeriod::Time { seconds: 43_200 } => Ok(ChartInterval::Hour12),
        BarPeriod::Session { days: 1 } => Ok(ChartInterval::Day1),
        BarPeriod::Session { days: 2 } => Ok(ChartInterval::Day2),
        BarPeriod::Session { days: 3 } => Ok(ChartInterval::Day3),
        BarPeriod::Session { days: 5 } => Ok(ChartInterval::Day5),
        BarPeriod::Week { weeks: 1 } => Ok(ChartInterval::Week1),
        BarPeriod::Week { weeks: 2 } => Ok(ChartInterval::Week2),
        BarPeriod::Month { months: 1 } => Ok(ChartInterval::Month1),
        BarPeriod::Month { months: 3 } => Ok(ChartInterval::Month3),
        BarPeriod::Month { months: 6 } => Ok(ChartInterval::Month6),
        BarPeriod::Month { months: 12 } => Ok(ChartInterval::Month12),
        BarPeriod::Tick { .. }
        | BarPeriod::Time { .. }
        | BarPeriod::Session { .. }
        | BarPeriod::Week { .. }
        | BarPeriod::Month { .. } => Err("unsupported Rithmic engine interval".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn series() -> BarSeriesKey {
        BarSeriesKey {
            provider_id: "rithmic".to_string(),
            instrument_id: "instrument:rithmic:CME:MNQ".to_string(),
            entitlement_id: "rithmic-test:CME:MNQ".to_string(),
            period: BarPeriod::time(60).expect("period"),
            definition_version: 1,
        }
    }

    fn installed(session_generation: u64) -> HistoryInstrument {
        let series = series();
        HistoryInstrument {
            provider: series.provider_id,
            session_generation,
            instrument_id: series.instrument_id,
            provider_symbol: "MNQU6".to_string(),
            display_symbol: "MNQ Sep 2026".to_string(),
            venue_id: "CME".to_string(),
            price_scale: 2,
            quantity_scale: 0,
            entitlement_id: series.entitlement_id,
            price_increment: Some(25),
            contract: None,
        }
    }

    mod replay_fixtures;

    #[test]
    fn retained_instrument_metadata_is_valid_for_newer_history_generation() {
        assert!(validate_history_identity(&series(), 7, &installed(3)).is_ok());
        assert!(validate_history_identity(&series(), 7, &installed(8)).is_err());
        assert!(validate_history_identity(&series(), 0, &installed(3)).is_err());
    }

    #[test]
    fn identity_rejection_names_the_field_that_disagrees() {
        let newer = validate_history_identity(&series(), 7, &installed(8))
            .expect_err("validate_history_identity should fail");
        assert!(newer.ends_with("installed session is newer than the request"));
        let mut other = installed(3);
        other.entitlement_id = "rithmic-test:CME:ES".to_string();
        let entitlement = validate_history_identity(&series(), 7, &other)
            .expect_err("validate_history_identity should fail");
        assert!(entitlement.ends_with("installed entitlement differs from the series"));
    }

    #[test]
    fn history_budget_preserves_runtime_requests_up_to_protocol_capacity() {
        assert_eq!(bounded_visible_bars(600), 600);
        assert_eq!(bounded_visible_bars(8_192), 8_192);
        assert_eq!(
            bounded_visible_bars(MAXIMUM_REPLAY_BARS + 1),
            MAXIMUM_REPLAY_BARS
        );
    }

    #[test]
    fn explicit_viewport_range_aligns_to_rithmic_whole_seconds() {
        let replay = explicit_replay_envelope(
            600,
            HistoryRange {
                start_unix_nanos: 1_234_567_890,
                end_unix_nanos: 61_234_567_890,
            },
        )
        .expect("fractional viewport range aligns");
        assert_eq!(replay.range.start_unix_nanos, 1_000_000_000);
        assert_eq!(replay.range.end_unix_nanos, 62_000_000_000);

        let (bars, forming, boundary) = empty_replay_result(replay);
        assert_eq!(bars, [] as [MarketBar; 0]);
        assert!(forming.is_none());
        assert_eq!(boundary, 62_000_000_000);
    }

    #[test]
    fn empty_current_replay_is_reported_as_an_empty_snapshot_not_an_error() {
        let now = UNIX_EPOCH + Duration::from_hours(240);
        let replay =
            replay_envelope(ChartInterval::Minute1, 100, now).expect("current replay envelope");

        let (bars, forming, boundary) = empty_replay_result(replay);
        assert_eq!(bars, [] as [MarketBar; 0]);
        assert!(forming.is_none());
        assert_eq!(boundary, replay.range.end_unix_nanos);
    }

    #[test]
    fn session_replay_runs_to_now_within_one_daily_replay() {
        let now_seconds = 1_792_633_200;
        let now = UNIX_EPOCH + Duration::from_secs(now_seconds);
        for interval in [
            ChartInterval::Day1,
            ChartInterval::Day3,
            ChartInterval::Week1,
            ChartInterval::Month1,
        ] {
            let replay = replay_envelope(interval, 1_600, now).expect("session replay envelope");
            assert_eq!(
                replay.range.end_unix_nanos,
                i64::try_from(now_seconds).expect("fixture fits i64") * NANOS_PER_SECOND
            );
            assert!(replay.maximum_bars.get() <= MAXIMUM_REPLAY_BARS);
            assert!(matches!(replay.forming, FormingPlan::Session));
        }
        let daily = replay_envelope(ChartInterval::Day1, 100, now).expect("daily envelope");
        assert_eq!(
            daily.range.end_unix_nanos - daily.range.start_unix_nanos,
            (101 + 4) * 86_400 * NANOS_PER_SECOND
        );
    }

    #[test]
    fn second_bar_replay_window_ends_at_the_visible_bars_without_closure_padding() {
        let now = UNIX_EPOCH + Duration::from_secs(864_003);
        let replay =
            replay_envelope(ChartInterval::Second5, 600, now).expect("five-second envelope");

        assert_eq!(
            replay.range.start_unix_nanos,
            (864_000 - 5 * 600) * NANOS_PER_SECOND
        );
        assert_eq!(replay.range.end_unix_nanos, 864_003 * NANOS_PER_SECOND);
        assert_eq!(replay.maximum_bars.get(), 603);
        assert!(matches!(
            replay.forming,
            FormingPlan::Bucket {
                closed_before_unix_nanos
            } if closed_before_unix_nanos == 864_000 * NANOS_PER_SECOND
        ));
        assert_eq!(
            chart_interval(BarPeriod::time(5).expect("five-second period")),
            Ok(ChartInterval::Second5)
        );
    }

    #[test]
    fn minute_replay_uses_tight_weekday_window_with_four_day_weekend_fallback() {
        let now_seconds: u64 = 1_800_000_000;
        let now = UNIX_EPOCH + Duration::from_secs(now_seconds);
        let replay =
            replay_envelope(ChartInterval::Minute1, 1_600, now).expect("minute replay envelope");
        let expected_fast_span = 1_600 * 60 + 4 * 60 * 60;
        let expected_full_span = 1_600 * 60 + MAXIMUM_NON_TRADING_GAP_SECONDS;
        assert_eq!(
            replay.range.start_unix_nanos,
            i64::try_from(now_seconds - expected_fast_span).expect("fixture fits i64")
                * NANOS_PER_SECOND
        );
        assert_eq!(
            replay.weekend_fallback_start_unix_nanos,
            Some(
                i64::try_from(now_seconds - expected_full_span).expect("fixture fits i64")
                    * NANOS_PER_SECOND
            )
        );
        assert!(replay.maximum_bars.get() < 2_000);

        let tail = build_bar_cache_tail_envelope(
            replay,
            60,
            i64::try_from(now_seconds - 600).expect("fixture fits i64") * NANOS_PER_SECOND,
        )
        .expect("recent cache builds compact tail replay");
        assert!(tail.maximum_bars.get() <= 20);
        assert!(tail.weekend_fallback_start_unix_nanos.is_none());
    }

    #[test]
    fn sparse_subbar_replay_fences_only_the_contiguous_prefix() {
        let bucket_open_secs = 1_800_000_000_i64;
        let bucket_open_nanos = bucket_open_secs * NANOS_PER_SECOND;
        let m0 = MarketBar {
            source_sequence: 1,
            exchange_timestamp_seconds: bucket_open_secs,
            exchange_timestamp_unix_nanos: bucket_open_nanos,
            open: 500_000,
            high: 501_000,
            low: 499_500,
            close: 500_500,
            volume: 120,
        };
        let m41 = MarketBar {
            source_sequence: 2,
            exchange_timestamp_seconds: bucket_open_secs + 41 * 60,
            exchange_timestamp_unix_nanos: (bucket_open_secs + 41 * 60) * NANOS_PER_SECOND,
            open: 500_500,
            high: 502_500,
            low: 498_000,
            close: 499_000,
            volume: 340,
        };
        let s35 = MarketBar {
            source_sequence: 3,
            exchange_timestamp_seconds: bucket_open_secs + 42 * 60 + 35,
            exchange_timestamp_unix_nanos: (bucket_open_secs + 42 * 60 + 35) * NANOS_PER_SECOND,
            open: 499_000,
            high: 499_250,
            low: 497_750,
            close: 498_250,
            volume: 15,
        };
        let (forming, boundary) = fold_sub_bars_into_forming_bar(
            bucket_open_nanos,
            99,
            vec![(m41, 60), (s35, 1), (m0, 60)],
        )
        .expect("hierarchical fold produces forming bar");
        assert_eq!(forming.bar.source_sequence, 99);
        assert_eq!(forming.bar.exchange_timestamp_unix_nanos, bucket_open_nanos);
        assert_eq!(forming.bar.open, 500_000);
        assert_eq!(forming.bar.high, 501_000);
        assert_eq!(forming.bar.low, 499_500);
        assert_eq!(forming.bar.close, 500_500);
        assert_eq!(forming.bar.volume, 120);
        assert_eq!(boundary, (bucket_open_secs + 60) * NANOS_PER_SECOND - 1);
    }
}
