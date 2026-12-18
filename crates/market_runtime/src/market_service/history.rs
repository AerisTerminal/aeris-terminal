use super::coordinator::StudyChange;
use super::lifecycle::CandleHandoffSeed;
use super::{
    ActiveWorkerGuard, Arc, AtomicBool, BTreeSet, BarSeriesKey, Command, ConsumerId, Coordinator,
    DemandWaiter, EMPTY_CURRENT_HISTORY_DETAIL, EMPTY_CURRENT_HISTORY_RETAINED_DETAIL,
    EmptyCurrentHistory, FailureStage, GenerationId, HISTORY_CAPACITY_EXHAUSTED,
    HISTORY_SERIES_HIGH_WATERMARK, HISTORY_SERIES_TARGET_BARS, HistoryRange, HistoryRequest,
    HistorySnapshot, HistorySource, INITIAL_HISTORY_BARS, InstallProviderInstrument,
    MAXIMUM_HISTORY_BARS_PER_REQUEST, MAXIMUM_HISTORY_RETRIES, MarketBar, Mutex, Ordering,
    ProviderGeneration, ProviderRequest, Receiver, SeriesLoadState, SeriesSnapshot, SyncSender,
    TRADE_BUILT_INITIAL_HISTORY_BARS, TradeHandoffSeed, VIEWPORT_LIVE_TAIL_RESERVE, Viewport,
    engine_install_failure_stage, fail_waiters, publish_state, series_state, thread,
    try_enqueue_history,
};
use aeris_observability::diagnostic;

mod intraday;
pub(super) mod tracker;
use tracker::{DeferredRequest, HistoryTicket, LaneKind};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ViewportRefillPlan {
    Current,
    Range(HistoryRange),
}

struct CompactedHistory {
    bars: Vec<MarketBar>,
    dropped_newer: bool,
}

struct PreparedHistoryRepair {
    snapshot: HistorySnapshot,
    replace_window: bool,
    detached_from_live: bool,
}

#[derive(Clone, Copy)]
enum CompletedHistoryInstall {
    Initial,
    Covering { reseed_live: bool },
    Window { reseed_live: bool },
}

impl CompletedHistoryInstall {
    const fn reseeds_live(self) -> bool {
        match self {
            Self::Initial => true,
            Self::Covering { reseed_live } | Self::Window { reseed_live } => reseed_live,
        }
    }
}

pub(super) fn reconcile_history_repair(
    current: &SeriesSnapshot,
    repair: Vec<MarketBar>,
) -> Result<Vec<MarketBar>, String> {
    if current.bars.is_empty() || repair.is_empty() {
        return Err("covering history repair is empty".to_string());
    }
    let mut by_timestamp = std::collections::BTreeMap::new();
    let current_completed = if current.forming {
        current
            .bars
            .get(..current.bars.len().saturating_sub(1))
            .unwrap_or(&[])
    } else {
        current.bars.as_ref()
    };
    for bar in current_completed.iter().copied() {
        by_timestamp.insert(bar.exchange_timestamp_unix_nanos, bar);
    }
    // Provider repair is authoritative for overlapping buckets and may extend
    // either edge of a shorter retained local window.
    for bar in repair {
        by_timestamp.insert(bar.exchange_timestamp_unix_nanos, bar);
    }
    // Flowsurface retains every fetched kline in its BTreeMap. Do the same at
    // Aeris's canonical owner: a provider request remains page-bounded, but
    // older successful pages must not be thrown away when the series grows.
    let mut retained = by_timestamp.into_values().collect::<Vec<_>>();
    for (index, bar) in retained.iter_mut().enumerate() {
        bar.source_sequence = u64::try_from(index)
            .ok()
            .and_then(|value| value.checked_add(1))
            .ok_or_else(|| "covering history repair sequence overflowed".to_string())?;
        bar.validate().map_err(|error| error.to_string())?;
    }
    if retained.windows(2).any(|pair| {
        pair[0].source_sequence.checked_add(1) != Some(pair[1].source_sequence)
            || pair[0].exchange_timestamp_unix_nanos >= pair[1].exchange_timestamp_unix_nanos
    }) {
        return Err("covering history repair is not canonical".to_string());
    }
    Ok(retained)
}

fn merge_deferred_request(deferred: &mut DeferredRequest, range: Option<HistoryRange>) {
    match (*deferred, range) {
        (DeferredRequest::Full, _) => {}
        (DeferredRequest::Range(_), None) => *deferred = DeferredRequest::Full,
        (DeferredRequest::Range(mut existing), Some(range)) => {
            existing.start_unix_nanos = existing.start_unix_nanos.min(range.start_unix_nanos);
            existing.end_unix_nanos = existing.end_unix_nanos.max(range.end_unix_nanos);
            *deferred = DeferredRequest::Range(existing);
        }
    }
}

pub(super) fn history_request_bar_limit(
    series: &BarSeriesKey,
    range: Option<HistoryRange>,
) -> usize {
    range.map_or(INITIAL_HISTORY_BARS, |requested| {
        series
            .period
            .duration_nanos()
            .and_then(|duration| {
                let span = requested
                    .end_unix_nanos
                    .saturating_sub(requested.start_unix_nanos);
                let duration = duration.max(1);
                let bars = span
                    .saturating_add(duration.saturating_sub(1))
                    .div_euclid(duration);
                usize::try_from(bars).ok()
            })
            .unwrap_or(INITIAL_HISTORY_BARS)
            .saturating_add(64)
            .clamp(1, MAXIMUM_HISTORY_BARS_PER_REQUEST)
    })
}

fn viewport_history_range(
    series: &BarSeriesKey,
    snapshot: &crate::engine::SeriesSnapshot,
    viewport: Viewport,
) -> Option<HistoryRange> {
    let first = snapshot.bars.first()?;
    if viewport.start_unix_nanos >= first.exchange_timestamp_unix_nanos {
        return None;
    }
    // Match Flowsurface: when the visible left edge escapes retained coverage,
    // fetch one additional visible span behind it so back-scroll has runway.
    let visible_span = viewport
        .end_unix_nanos
        .saturating_sub(viewport.start_unix_nanos);
    let mut start_unix_nanos = viewport.start_unix_nanos.saturating_sub(visible_span);
    let end_unix_nanos = first.exchange_timestamp_unix_nanos;
    if let Some(duration) = series.period.duration_nanos() {
        let maximum = MAXIMUM_HISTORY_BARS_PER_REQUEST
            .saturating_sub(VIEWPORT_LIVE_TAIL_RESERVE)
            .max(1);
        if let Ok(maximum) = i64::try_from(maximum)
            && let Some(span) = duration.checked_mul(maximum)
        {
            start_unix_nanos = start_unix_nanos.max(end_unix_nanos.saturating_sub(span));
        }
    }
    (start_unix_nanos < end_unix_nanos).then_some(HistoryRange {
        start_unix_nanos,
        end_unix_nanos,
    })
}

fn newer_viewport_history_range(
    series: &BarSeriesKey,
    snapshot: &crate::engine::SeriesSnapshot,
    viewport: Viewport,
) -> Option<HistoryRange> {
    let last = snapshot.bars.last()?;
    let visible_span = viewport
        .end_unix_nanos
        .saturating_sub(viewport.start_unix_nanos);
    let start_unix_nanos = last.exchange_timestamp_unix_nanos;
    let mut end_unix_nanos = viewport.end_unix_nanos.saturating_add(visible_span);
    if let Some(duration) = series.period.duration_nanos() {
        let maximum = MAXIMUM_HISTORY_BARS_PER_REQUEST
            .saturating_sub(VIEWPORT_LIVE_TAIL_RESERVE)
            .max(1);
        if let Ok(maximum) = i64::try_from(maximum)
            && let Some(span) = duration.checked_mul(maximum)
        {
            end_unix_nanos = end_unix_nanos.min(start_unix_nanos.saturating_add(span));
        }
    }
    (start_unix_nanos < end_unix_nanos).then_some(HistoryRange {
        start_unix_nanos,
        end_unix_nanos,
    })
}

fn viewport_refill_plan(
    series: &BarSeriesKey,
    snapshot: &crate::engine::SeriesSnapshot,
    viewport: Viewport,
    detached_from_live: bool,
    live_coverage: Option<(i64, i64)>,
) -> Option<ViewportRefillPlan> {
    if let Some(range) = viewport_history_range(series, snapshot, viewport) {
        return Some(ViewportRefillPlan::Range(range));
    }
    if !detached_from_live {
        return None;
    }
    if live_coverage.is_some_and(|(start, _)| viewport.end_unix_nanos >= start) {
        return Some(ViewportRefillPlan::Current);
    }
    newer_viewport_history_range(series, snapshot, viewport).map(ViewportRefillPlan::Range)
}

fn compact_history_window(
    bars: Vec<MarketBar>,
    viewport: Option<Viewport>,
    reserve_forming_tail: bool,
) -> CompactedHistory {
    let reserved = usize::from(reserve_forming_tail);
    let high = HISTORY_SERIES_HIGH_WATERMARK
        .saturating_sub(reserved)
        .max(1);
    if bars.len() < high {
        return CompactedHistory {
            bars,
            dropped_newer: false,
        };
    }
    let retained = HISTORY_SERIES_TARGET_BARS
        .saturating_sub(reserved)
        .max(1)
        .min(bars.len());
    let (start, end) = retained_window_bounds(&bars, viewport, retained);
    CompactedHistory {
        dropped_newer: end < bars.len(),
        bars: bars[start..end].to_vec(),
    }
}

fn retained_window_bounds(
    bars: &[MarketBar],
    viewport: Option<Viewport>,
    retained: usize,
) -> (usize, usize) {
    if retained >= bars.len() {
        return (0, bars.len());
    }
    let Some(viewport) = viewport else {
        return (bars.len() - retained, bars.len());
    };
    let visible_span = viewport
        .end_unix_nanos
        .saturating_sub(viewport.start_unix_nanos);
    let focus_start = viewport.start_unix_nanos.saturating_sub(visible_span);
    let focus_end = viewport.end_unix_nanos;
    let first = bars.partition_point(|bar| bar.exchange_timestamp_unix_nanos < focus_start);
    let last = bars.partition_point(|bar| bar.exchange_timestamp_unix_nanos < focus_end);
    if first >= last {
        let anchor = bars
            .partition_point(|bar| bar.exchange_timestamp_unix_nanos < viewport.start_unix_nanos)
            .min(bars.len().saturating_sub(1));
        let start = anchor
            .saturating_sub(retained / 2)
            .min(bars.len() - retained);
        return (start, start + retained);
    }
    let focus_len = last - first;
    if focus_len >= retained {
        let start = first.min(bars.len() - retained);
        return (start, start + retained);
    }
    let spare = retained - focus_len;
    let mut start = first.saturating_sub(spare / 2);
    let mut end = (last + spare.saturating_sub(first - start)).min(bars.len());
    if end - start < retained {
        start = end.saturating_sub(retained);
    }
    end = start + retained;
    (start, end)
}

/// Removes coverage already owned by the current backwards history request.
fn history_range_after_inflight(
    requested: HistoryRange,
    inflight: HistoryRange,
) -> Option<HistoryRange> {
    if inflight.start_unix_nanos <= requested.start_unix_nanos
        && inflight.end_unix_nanos >= requested.end_unix_nanos
    {
        return None;
    }
    if requested.start_unix_nanos < inflight.start_unix_nanos
        && requested.end_unix_nanos > inflight.start_unix_nanos
        && requested.end_unix_nanos <= inflight.end_unix_nanos
    {
        return Some(HistoryRange {
            start_unix_nanos: requested.start_unix_nanos,
            end_unix_nanos: inflight.start_unix_nanos,
        });
    }
    Some(requested)
}

/// Removes a provider-confirmed empty suffix from a backwards viewport fetch.
///
/// Historical viewport requests end at the first retained canonical bar. An
/// empty provider result therefore describes the newest missing suffix at that
/// edge. Repeating the same viewport is suppressed; scrolling farther left
/// requests only the older prefix that has not yet been classified.
fn history_range_after_confirmed_empty(
    requested: HistoryRange,
    confirmed_empty: HistoryRange,
) -> Option<HistoryRange> {
    if confirmed_empty.start_unix_nanos <= requested.start_unix_nanos
        && confirmed_empty.end_unix_nanos >= requested.end_unix_nanos
    {
        return None;
    }
    if requested.start_unix_nanos < confirmed_empty.start_unix_nanos
        && requested.end_unix_nanos > confirmed_empty.start_unix_nanos
        && confirmed_empty.end_unix_nanos >= requested.end_unix_nanos
    {
        return Some(HistoryRange {
            start_unix_nanos: requested.start_unix_nanos,
            end_unix_nanos: confirmed_empty.start_unix_nanos,
        });
    }
    if confirmed_empty.start_unix_nanos <= requested.start_unix_nanos
        && confirmed_empty.end_unix_nanos > requested.start_unix_nanos
        && requested.end_unix_nanos > confirmed_empty.end_unix_nanos
    {
        return Some(HistoryRange {
            start_unix_nanos: confirmed_empty.end_unix_nanos,
            end_unix_nanos: requested.end_unix_nanos,
        });
    }
    Some(requested)
}

fn merge_confirmed_empty_range(existing: &mut HistoryRange, range: HistoryRange) {
    if range.start_unix_nanos <= existing.end_unix_nanos
        && existing.start_unix_nanos <= range.end_unix_nanos
    {
        existing.start_unix_nanos = existing.start_unix_nanos.min(range.start_unix_nanos);
        existing.end_unix_nanos = existing.end_unix_nanos.max(range.end_unix_nanos);
    } else {
        // A disjoint empty range can only arise after the canonical left edge
        // has moved. Keep the newest observation; older internal gaps no longer
        // participate in backwards-edge request planning.
        *existing = range;
    }
}

pub(super) struct HistoryChannels {
    pub(super) requests: Receiver<HistoryRequest>,
    pub(super) completions: SyncSender<Command>,
}

pub(super) fn spawn_history_worker(
    name: &'static str,
    source: Box<dyn HistorySource>,
    channels: HistoryChannels,
    shutdown: Arc<AtomicBool>,
    backfill_preempt: Arc<AtomicBool>,
    active_workers: Arc<Mutex<BTreeSet<String>>>,
) -> Result<thread::JoinHandle<()>, String> {
    thread::Builder::new()
        .name(name.to_string())
        .spawn(move || {
            let _activity = ActiveWorkerGuard::register(name, active_workers);
            run_history_worker(
                source,
                &channels.requests,
                &channels.completions,
                &shutdown,
                &backfill_preempt,
            );
        })
        .map_err(|error| error.to_string())
}

struct PendingTradeBackfill {
    series: BarSeriesKey,
    provider_generation: ProviderGeneration,
    instrument: InstallProviderInstrument,
    stop: Arc<AtomicBool>,
}

fn fetch_trade_backfill(
    source: &mut dyn HistorySource,
    backfill: &PendingTradeBackfill,
    requests: &Receiver<HistoryRequest>,
    completions: &SyncSender<Command>,
    shutdown: &AtomicBool,
    backfill_preempt: &Arc<AtomicBool>,
) -> Result<Option<HistoryRequest>, ()> {
    let mut next = None;
    let mut channel_closed = false;
    let provider_id = &backfill.series.provider_id;
    let instrument_id = &backfill.series.instrument_id;
    let entitlement_id = &backfill.series.entitlement_id;
    let provider_generation = backfill.provider_generation;
    source.fetch_historical_trades_chunked(
        &backfill.series,
        provider_generation.0.get(),
        &backfill.instrument,
        backfill_preempt,
        &mut |trades| {
            if shutdown.load(Ordering::Acquire)
                || backfill.stop.load(Ordering::Acquire)
                || backfill_preempt.load(Ordering::Acquire)
            {
                return false;
            }
            if !trades.is_empty()
                && completions
                    .send(Command::HistoricalTradesCompleted {
                        provider_id: provider_id.clone(),
                        instrument_id: instrument_id.clone(),
                        entitlement_id: entitlement_id.clone(),
                        provider_generation,
                        trades,
                    })
                    .is_err()
            {
                channel_closed = true;
                return false;
            }
            // Yield immediately if a new chart bar request arrived.
            if let Ok(next_request) = requests.try_recv() {
                next = Some(next_request);
                return false;
            }
            true
        },
    );
    if channel_closed { Err(()) } else { Ok(next) }
}

fn coalesce_history_requests(
    queued: &mut Vec<(HistoryRequest, bool)>,
    requests: &Receiver<HistoryRequest>,
) {
    // Brief coalescing window so sibling panes restored on cold launch
    // arrive together and all paint their local disk-cache previews
    // before the first blocking network fetch begins.
    let coalesce_deadline = std::time::Instant::now() + std::time::Duration::from_millis(15);
    while queued.len() < super::HISTORY_CAPACITY {
        let remaining = coalesce_deadline.saturating_duration_since(std::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        match requests.recv_timeout(remaining) {
            Ok(request) => queued.push((request, false)),
            Err(super::RecvTimeoutError::Timeout | super::RecvTimeoutError::Disconnected) => break,
        }
    }
}

fn emit_history_previews(
    source: &mut dyn HistorySource,
    queued: &mut [(HistoryRequest, bool)],
    completions: &SyncSender<Command>,
) -> bool {
    // Emit local disk-cache previews for every queued initial pane request
    // BEFORE blocking on the first network fetch, so all restored panes in
    // a multi-chart layout paint Frame 1 immediately.
    for (queued_request, preview_emitted) in queued {
        if !*preview_emitted
            && queued_request.range.is_none()
            && !queued_request.stop.load(Ordering::Acquire)
        {
            *preview_emitted = true;
            let base = intraday::base_request(std::slice::from_ref(queued_request));
            if let Some(preview) = source.cached_snapshot(&base)
                && let Ok(preview) = intraday::project(queued_request, &base, preview)
                && completions
                    .send(Command::HistoryCachedPreview {
                        series: queued_request.series.clone(),
                        provider_generation: queued_request.provider_generation,
                        snapshot: preview,
                    })
                    .is_err()
            {
                return false;
            }
        }
    }
    true
}

fn take_history_request(
    queued: &mut Vec<(HistoryRequest, bool)>,
    current_burst: &mut usize,
) -> HistoryRequest {
    // Current repair/initial load precede optional backfill, but every
    // fourth slot serves the oldest waiting request to prevent starvation.
    let index = if *current_burst < 3 {
        queued
            .iter()
            .position(|(request, _)| request.range.is_none())
            .unwrap_or(0)
    } else {
        queued
            .iter()
            .position(|(request, _)| request.range.is_some())
            .unwrap_or(0)
    };
    let (request, _) = queued.remove(index);
    *current_burst = if request.range.is_some() || *current_burst == 3 {
        0
    } else {
        *current_burst + 1
    };
    request
}

fn finish_history_request(
    result: Result<HistorySnapshot, String>,
    request: HistoryRequest,
    completions: &SyncSender<Command>,
    shutdown: &AtomicBool,
    pending_backfills: &mut std::collections::VecDeque<PendingTradeBackfill>,
) -> bool {
    const MAXIMUM_PENDING_TRADE_BACKFILLS: usize = 8;
    let HistoryRequest {
        series,
        provider_generation,
        range,
        instrument,
        stop,
        ticket,
        backfill_trades,
        ..
    } = request;
    let backfill_instrument = (backfill_trades && range.is_none() && result.is_ok())
        .then_some(instrument)
        .flatten();
    let completion =
        Command::HistoryCompleted(series.clone(), provider_generation, range, result, ticket);
    if completions.send(completion).is_err() {
        return false;
    }
    if let Some(instrument) = backfill_instrument
        && !shutdown.load(Ordering::Acquire)
        && !stop.load(Ordering::Acquire)
    {
        pending_backfills.retain(|entry| {
            !(entry.series.provider_id == series.provider_id
                && entry.series.instrument_id == series.instrument_id)
        });
        while pending_backfills.len() >= MAXIMUM_PENDING_TRADE_BACKFILLS {
            pending_backfills.pop_front();
        }
        pending_backfills.push_back(PendingTradeBackfill {
            series,
            provider_generation,
            instrument,
            stop,
        });
    }
    true
}

fn fetch_group(
    source: &mut dyn HistorySource,
    request: HistoryRequest,
    queued: &mut Vec<(HistoryRequest, bool)>,
    requests: &Receiver<HistoryRequest>,
) -> (
    Vec<HistoryRequest>,
    HistoryRequest,
    Result<HistorySnapshot, String>,
) {
    let mut group = vec![request];
    let mut index = 0;
    while index < queued.len() {
        if intraday::siblings(&group[0], &queued[index].0) {
            group.push(queued.remove(index).0);
        } else {
            index += 1;
        }
    }
    let mut base = intraday::base_request(&group);
    if group.len() > 1 {
        // A retired pane must not cancel its siblings' replay.
        base.stop = Arc::default();
    }
    let result = if base.stop.load(Ordering::Acquire) {
        Err("history request cancelled before fetch".to_string())
    } else {
        source.fetch(&base)
    };
    // Sibling demands may arrive while the blocking network call is running.
    // A narrower successful response cannot serve a wider or newer repair.
    while queued.len() + group.len() < super::HISTORY_CAPACITY {
        let Ok(next) = requests.try_recv() else { break };
        if intraday::siblings(&base, &next) && (result.is_err() || intraday::covers(&base, &next)) {
            group.push(next);
        } else {
            queued.push((next, false));
        }
    }
    (group, base, result)
}

fn complete_group(
    group: Vec<HistoryRequest>,
    base: &HistoryRequest,
    result: Result<HistorySnapshot, String>,
    completions: &SyncSender<Command>,
    shutdown: &AtomicBool,
    pending_backfills: &mut std::collections::VecDeque<PendingTradeBackfill>,
) -> bool {
    // All panes see the same failure and retain their bounded tracker backoff.
    let replies = std::iter::repeat_n(result, group.len());
    for (request, reply) in group.into_iter().zip(replies) {
        let projected = reply.and_then(|snapshot| intraday::project(&request, base, snapshot));
        if !finish_history_request(projected, request, completions, shutdown, pending_backfills) {
            return false;
        }
    }
    true
}

pub(super) fn run_history_worker(
    mut source: Box<dyn HistorySource>,
    requests: &Receiver<HistoryRequest>,
    completions: &SyncSender<Command>,
    shutdown: &AtomicBool,
    backfill_preempt: &Arc<AtomicBool>,
) {
    const HISTORY_IDLE_POLL: std::time::Duration = std::time::Duration::from_millis(250);
    let mut queued = Vec::<(HistoryRequest, bool)>::new();
    let mut pending_backfills = std::collections::VecDeque::<PendingTradeBackfill>::new();
    let mut current_burst = 0usize;
    while !shutdown.load(Ordering::Acquire) {
        while queued.len() < super::HISTORY_CAPACITY {
            let Ok(request) = requests.try_recv() else {
                break;
            };
            queued.push((request, false));
        }
        if queued.is_empty() {
            if let Some(backfill) = pending_backfills.pop_front() {
                if !backfill.stop.load(Ordering::Acquire) {
                    backfill_preempt.store(false, Ordering::Release);
                    if let Ok(next_request) = requests.try_recv() {
                        queued.push((next_request, false));
                        pending_backfills.push_front(backfill);
                        continue;
                    }
                    match fetch_trade_backfill(
                        source.as_mut(),
                        &backfill,
                        requests,
                        completions,
                        shutdown,
                        backfill_preempt,
                    ) {
                        Ok(Some(next)) => queued.push((next, false)),
                        Ok(None) => {}
                        Err(()) => return,
                    }
                }
                continue;
            }
            match requests.recv_timeout(HISTORY_IDLE_POLL) {
                Ok(request) => queued.push((request, false)),
                Err(super::RecvTimeoutError::Timeout) => {
                    source.on_idle();
                    continue;
                }
                Err(super::RecvTimeoutError::Disconnected) => return,
            }
        }
        if queued.iter().any(|(r, seen)| !seen && r.range.is_none()) {
            coalesce_history_requests(&mut queued, requests);
        }
        if !emit_history_previews(source.as_mut(), &mut queued, completions) {
            return;
        }
        let request = take_history_request(&mut queued, &mut current_burst);
        let (group, base, result) = fetch_group(source.as_mut(), request, &mut queued, requests);
        if !complete_group(
            group,
            &base,
            result,
            completions,
            shutdown,
            &mut pending_backfills,
        ) {
            return;
        }
    }
}

impl Coordinator<'_> {
    /// Enqueues history required to recover an already accepted live series.
    ///
    /// Queue pressure retains one coordinator-tick-driven retry per series. A
    /// reconnect or publication failure must not depend on a later provider
    /// heartbeat to retry the covering request, and repeated recovery signals
    /// must not grow duplicate work.
    pub(super) fn enqueue_history_recovery(
        &mut self,
        series: &BarSeriesKey,
        generation: ProviderGeneration,
    ) -> Result<(), &'static str> {
        self.enqueue_history_request_with_capacity_retry(series, generation, None)
    }

    /// Retains one bounded retry ticket and publishes an observable series state
    /// when an immediate recovery request cannot enter the history worker.
    pub(super) fn request_series_history_recovery(
        &mut self,
        series: &BarSeriesKey,
        generation: ProviderGeneration,
    ) {
        if let Err(error) = self.enqueue_history_recovery(series, generation) {
            diagnostic!(
                "Aeris market history enqueue failed for {}: {error}",
                series.instrument_id
            );
            self.schedule_history_retry(series, generation, None, error);
            self.broadcast_series_resolution_for(
                series,
                SeriesLoadState::Partial,
                Some("Current market history is unavailable; recovery will retry"),
            );
        }
    }

    pub(super) fn enqueue_history_request_with_capacity_retry(
        &mut self,
        series: &BarSeriesKey,
        generation: ProviderGeneration,
        range: Option<HistoryRange>,
    ) -> Result<(), &'static str> {
        match self.enqueue_history_request(series, generation, range) {
            Err(HISTORY_CAPACITY_EXHAUSTED) => {
                diagnostic!(
                    "Aeris market history queue full for {}; bounded retry scheduled",
                    series.instrument_id
                );
                self.broadcast_series_resolution_for(
                    series,
                    SeriesLoadState::Partial,
                    Some("Current market history is queued for retry"),
                );
                Ok(())
            }
            result => result,
        }
    }
    pub(super) fn prepare_cached_demand(
        &mut self,
        series: &BarSeriesKey,
        provider_generation: ProviderGeneration,
        snapshot: &Arc<crate::engine::SeriesSnapshot>,
    ) -> Result<bool, String> {
        let needs_covering_repair = snapshot.provider_generation != provider_generation;
        if needs_covering_repair {
            if let Err(detail) = self.enqueue_history(series, provider_generation) {
                self.broadcast_series_resolution_for(
                    series,
                    SeriesLoadState::Partial,
                    Some(detail),
                );
            }
        } else if self.series_uses_candles(series) {
            self.restore_candle_from_snapshot(series, snapshot)?;
        } else {
            self.restore_trade_from_snapshot(series, snapshot)?;
        }
        Ok(needs_covering_repair)
    }
    pub(super) fn start_uncached_demand(
        &mut self,
        series: &BarSeriesKey,
        provider_generation: ProviderGeneration,
        waiter: DemandWaiter,
    ) {
        if self.current_history_known_empty(series, provider_generation) {
            // The provider already answered this series for this generation.
            // A re-stated demand is answered from that record, not re-fetched.
            if let Some(events) = self.events.get_mut(&waiter.consumer_id) {
                events.series_state = Some(series_state(
                    waiter.consumer_id,
                    waiter.generation,
                    series.clone(),
                    SeriesLoadState::Empty,
                    Some(EMPTY_CURRENT_HISTORY_DETAIL.to_string()),
                ));
            }
            return;
        }
        let first = !self.pending.contains_key(series);
        if let Some(events) = self.events.get_mut(&waiter.consumer_id) {
            events.series_state = Some(series_state(
                waiter.consumer_id,
                waiter.generation,
                series.clone(),
                SeriesLoadState::Resolving,
                None,
            ));
        }
        self.pending.entry(series.clone()).or_default().push(waiter);
        if !first {
            return;
        }
        if let Err(detail) =
            self.enqueue_history_request_with_capacity_retry(series, provider_generation, None)
            && let Some(waiters) = self.pending.remove(series)
        {
            fail_waiters(
                &mut self.events,
                waiters,
                series,
                FailureStage::ProviderHistory,
                detail,
            );
        }
    }

    pub(super) fn schedule_history_retry(
        &mut self,
        series: &BarSeriesKey,
        generation: ProviderGeneration,
        range: Option<HistoryRange>,
        error: &str,
    ) -> bool {
        let Some(epoch) = self
            .provider_epochs
            .current(&series.provider_id, generation.0.get())
        else {
            diagnostic!(
                "Aeris engine {} history failed for {} at retired generation {}: {error}",
                series.provider_id,
                series.instrument_id,
                generation.0.get()
            );
            return false;
        };
        let kind = LaneKind::for_range(range);
        let attempt = self.history.attempts(series, epoch, kind).saturating_add(1);
        diagnostic!(
            "Aeris engine {} history attempt {attempt} failed for {}: {error}",
            series.provider_id,
            series.instrument_id
        );
        let retry = self
            .history
            .schedule(series.clone(), epoch, range, self.clock.as_ref(), false);
        // An older-range page sits behind the published series; retrying it
        // leaves the current series state untouched.
        if retry && range.is_none() {
            if self
                .series
                .trade(series)
                .is_some_and(super::TradeModel::is_live_only)
            {
                // A live-only series keeps its unavailable notice; the slow
                // probe must not look like a fresh recovery to consumers.
                self.broadcast_series_history_unavailable(series);
            } else {
                self.broadcast_series_recovery_for(series, "Current market history is retrying");
            }
        }
        retry
    }

    pub(super) fn retry_history(&mut self) {
        let now = self.clock.monotonic();
        let Some((series, epoch, _kind, range)) = self.history.retry_due(now) else {
            return;
        };
        let current_generation = self
            .engine
            .provider_status(&series.provider_id)
            .and_then(|status| status.generation);
        let Some(generation) = current_generation else {
            return;
        };
        if !self.engine.has_subscription(&series)
            || self
                .provider_epochs
                .current(&series.provider_id, generation.0.get())
                != Some(epoch)
        {
            self.prune_history_tracking();
            return;
        }
        if let Err(error) = self.enqueue_history_request(&series, generation, range) {
            self.schedule_history_retry(&series, generation, range, error);
            if range.is_none() {
                if self
                    .series
                    .trade(&series)
                    .is_some_and(super::TradeModel::is_live_only)
                {
                    self.broadcast_series_history_unavailable(&series);
                } else {
                    self.broadcast_series_resolution_for(
                        &series,
                        SeriesLoadState::Partial,
                        Some("Current market history is unavailable; recovery will retry"),
                    );
                }
            }
        }
    }

    pub(super) fn provider_generation_for_series(
        &self,
        series: &BarSeriesKey,
    ) -> Result<ProviderGeneration, String> {
        self.providers
            .validate_period(&series.provider_id, series.period)?;
        if series.definition_version != 1 {
            return Err("unsupported Provider engine series definition".to_string());
        }
        let installed = self.installed_instrument(series)?;
        if installed.entitlement_id != series.entitlement_id {
            return Err("Provider series entitlement is inconsistent".to_string());
        }
        self.engine
            .provider_status(&series.provider_id)
            .and_then(|status| status.generation)
            .ok_or_else(|| "Provider engine session is unavailable".to_string())
    }

    pub(super) fn installed_instrument(
        &self,
        series: &BarSeriesKey,
    ) -> Result<&InstallProviderInstrument, String> {
        self.catalog
            .get(&(series.provider_id.clone(), series.instrument_id.clone()))
            .ok_or_else(|| "Provider instrument is not installed".to_string())
    }
    pub(super) fn enqueue_history(
        &mut self,
        series: &BarSeriesKey,
        generation: ProviderGeneration,
    ) -> Result<(), &'static str> {
        self.enqueue_history_request(series, generation, None)
    }
    pub(super) fn request_viewport_history(
        &mut self,
        consumer_id: ConsumerId,
        generation: GenerationId,
        viewport: Viewport,
    ) -> Result<(), String> {
        let Some(demand) = self.engine.current_demand(consumer_id) else {
            return Err("market consumer is unavailable".to_string());
        };
        if demand.generation != Some(generation) {
            return Ok(());
        }
        if !demand.resource_class.retains_subscription() {
            // Viewport intent may still be queued when a consumer is demoted to
            // Warm/Detached. The demand registry owns that lifecycle: once the
            // consumer no longer retains an upstream subscription, stale
            // presentation commands must not schedule cache or provider work.
            return Ok(());
        }
        let Some(series) = demand.series.clone() else {
            return Ok(());
        };
        if self.engine.primary_retained_viewport(&series).is_some_and(
            |(primary, primary_generation, _)| {
                primary != consumer_id || primary_generation != generation
            },
        ) {
            // One canonical bounded window cannot follow two disjoint visible
            // ranges at once. Foreground ConsumerId ordering is deterministic;
            // only the primary viewport schedules provider work.
            return Ok(());
        }
        let Some(snapshot) = self.engine.series_snapshot(&series) else {
            // Initial history already owns the unresolved series. Once the
            // first covering snapshot lands, later viewport movement can ask
            // for older coverage without duplicating startup work.
            return Ok(());
        };
        let provider_generation = self.provider_generation_for_series(&series)?;
        let detached = self
            .provider_epochs
            .current(&series.provider_id, provider_generation.0.get())
            .is_some_and(|epoch| self.history.is_detached(&series, epoch));
        let Some(plan) = viewport_refill_plan(
            &series,
            &snapshot,
            viewport,
            detached,
            self.live_history_coverage(&series),
        ) else {
            return Ok(());
        };
        match plan {
            ViewportRefillPlan::Current => {
                self.begin_live_history_reseed(&series);
                let result = self.enqueue_history_request_with_capacity_retry(
                    &series,
                    provider_generation,
                    None,
                );
                if result.is_err() {
                    let _ = self.cancel_live_history_reseed(&series);
                }
                result
            }
            ViewportRefillPlan::Range(range) => self.enqueue_history_request_with_capacity_retry(
                &series,
                provider_generation,
                Some(range),
            ),
        }
        .map_err(str::to_string)
    }

    fn live_history_coverage(&self, series: &BarSeriesKey) -> Option<(i64, i64)> {
        if self.series_uses_candles(series) {
            self.series.candle(series)?.coverage()
        } else {
            self.series.trade(series)?.coverage()
        }
    }

    fn begin_live_history_reseed(&mut self, series: &BarSeriesKey) {
        if self.series_uses_candles(series) {
            if let Some(live) = self.series.candle_mut(series) {
                live.begin_history_reseed();
            }
        } else if let Some(live) = self.series.trade_lifecycle_mut(series) {
            live.begin_trade_history_reseed();
        }
    }

    fn cancel_live_history_reseed(&mut self, series: &BarSeriesKey) -> Result<(), String> {
        if self.series_uses_candles(series) {
            if let Some(live) = self.series.candle_mut(series) {
                live.cancel_history_reseed()?;
            }
        } else if let Some(live) = self.series.trade_lifecycle_mut(series) {
            live.cancel_trade_history_reseed()?;
        }
        Ok(())
    }

    /// Schedules a covering or page-bounded older-history request. A second
    /// request for the same series is deferred until the active page completes.
    fn history_epoch_for_request(
        &mut self,
        series: &BarSeriesKey,
        generation: ProviderGeneration,
    ) -> Result<crate::engine::fence::Epoch<crate::engine::fence::ProviderTag>, &'static str> {
        if !self.ensure_provider_connection(&series.provider_id) {
            return Err("provider connection is not ready");
        }
        #[cfg(not(test))]
        let _ = generation;
        #[cfg(test)]
        if !self.provider_registry.contains(&series.provider_id) {
            return self
                .provider_epochs
                .stamp(
                    &series.provider_id,
                    generation.0.get(),
                    &mut self.provider_registry,
                )
                .ok_or("history request belongs to a retired provider session");
        }
        self.provider_registry
            .epoch(&series.provider_id)
            .ok_or("provider connection is not yet reserved")
    }

    pub(super) fn enqueue_history_request(
        &mut self,
        series: &BarSeriesKey,
        generation: ProviderGeneration,
        range: Option<HistoryRange>,
    ) -> Result<(), &'static str> {
        self.engine
            .verify_provider_request(&series.provider_id, ProviderRequest::HistoricalBars)
            .map_err(|_| "provider does not support historical bars")?;
        let epoch = self.history_epoch_for_request(series, generation)?;
        let kind = LaneKind::for_range(range);
        let range = if let Some(requested) = range {
            let Some(missing) = self.uncovered_history_range(series, epoch, requested) else {
                // The provider already answered this older range empty; repeat that answer.
                self.broadcast_history_start_for(series);
                return Ok(());
            };
            Some(missing)
        } else {
            if self.current_history_known_empty(series, generation) {
                // Every recovery trigger (heartbeat, re-stated demand, study
                // lease, retry ticket) funnels through here; none of them is new
                // evidence against the provider's empty answer.
                return Ok(());
            }
            None
        };
        if let Some((_, inflight)) = self.history.inflight(series, epoch) {
            if inflight.is_none() && range.is_none() {
                // A study lease and its chart may request the same covering
                // snapshot in one turn. The active request already owns both.
                return Ok(());
            }
            let range = match (inflight, range) {
                (Some(inflight), Some(requested)) => {
                    let Some(missing) = history_range_after_inflight(requested, inflight) else {
                        return Ok(());
                    };
                    Some(missing)
                }
                _ => range,
            };
            self.history.defer_next(series, epoch, kind, range);
            return Ok(());
        }
        if !self.history_retry_ready(series, epoch, kind, range) {
            return Ok(());
        }
        self.dispatch_ready_history(series, generation, epoch, range)
    }

    fn dispatch_ready_history(
        &mut self,
        series: &BarSeriesKey,
        generation: ProviderGeneration,
        epoch: crate::engine::fence::Epoch<crate::engine::fence::ProviderTag>,
        range: Option<HistoryRange>,
    ) -> Result<(), &'static str> {
        let kind = LaneKind::for_range(range);
        let instrument = self.history_request_instrument(series);
        let ticket = self
            .history
            .begin(series.clone(), epoch, kind, range, self.clock.as_ref());
        let stop = self.history.cancel_token(&ticket);
        let maximum_bars = if range.is_none() && !self.series_uses_candles(series) {
            TRADE_BUILT_INITIAL_HISTORY_BARS
        } else {
            history_request_bar_limit(series, range)
        };
        let backfill_trades = range.is_none()
            && self
                .order_books
                .contains_key(&(series.provider_id.clone(), series.instrument_id.clone()));
        let request = HistoryRequest {
            ticket: ticket.clone(),
            series: series.clone(),
            provider_generation: generation,
            instrument,
            maximum_bars,
            repair: self
                .series
                .trade(series)
                .and_then(|model| model.repair)
                .filter(|_| range.is_none()),
            range,
            stop,
            backfill_trades,
        };
        let dispatched = self.dispatch_history_request(request, &ticket, range)?;
        match dispatched {
            Ok(()) => {
                if range.is_none() && self.series_uses_candles(series) {
                    self.transition_candle_series(
                        series,
                        super::lifecycle::SeriesInput::HistoryRequested(&ticket),
                    );
                }
                if range.is_none() {
                    diagnostic!(
                        "Aeris market covering history requested for {} generation={}",
                        series.instrument_id,
                        generation.0.get()
                    );
                }
                Ok(())
            }
            Err(error) => {
                self.history.defer(&ticket, range);
                self.history
                    .schedule(series.clone(), epoch, range, self.clock.as_ref(), true);
                Err(error)
            }
        }
    }

    fn dispatch_history_request(
        &mut self,
        request: HistoryRequest,
        ticket: &super::history::tracker::HistoryTicket,
        range: Option<HistoryRange>,
    ) -> Result<Result<(), &'static str>, &'static str> {
        let provider = request.series.provider_id.clone();
        Ok(if self.provider_registry.contains(&provider) {
            match self.provider_registry.request_history(&provider, request) {
                Ok(true) => Ok(()),
                Ok(false) => Err(HISTORY_CAPACITY_EXHAUSTED),
                Err(_) => Err("provider history worker is unavailable"),
            }
        } else {
            let history = match self.providers.history(&provider) {
                Ok(history) => history,
                Err(error) => {
                    self.history.defer(ticket, range);
                    return Err(error);
                }
            };
            try_enqueue_history(history, request)
        })
    }

    /// A failed request holds its whole lane until the retry deadline. Provider
    /// failures such as rate limits apply to every range, so a viewport that keeps
    /// moving retargets the pending retry instead of bypassing its backoff, and
    /// the failed attempts count across ranges until one succeeds.
    fn history_retry_ready(
        &mut self,
        series: &BarSeriesKey,
        epoch: crate::engine::fence::Epoch<crate::engine::fence::ProviderTag>,
        kind: LaneKind,
        range: Option<HistoryRange>,
    ) -> bool {
        if let Some((retry_at, _, attempts)) = self.history.pending(series, epoch, kind) {
            if self.clock.monotonic() < retry_at {
                self.history.retarget_retry(series, epoch, kind, range);
                return false;
            }
            if attempts > MAXIMUM_HISTORY_RETRIES && kind == LaneKind::Backfill {
                // The failed cooldown expired; start with a fresh retry budget.
                // An exhausted current lane instead keeps the slow live-only
                // probe cadence the tracker armed for it.
                self.history.clear_retry(series, epoch, kind);
            }
        }
        true
    }

    fn history_request_instrument(
        &self,
        series: &BarSeriesKey,
    ) -> Option<InstallProviderInstrument> {
        self.providers.live_model(&series.provider_id)?;
        self.catalog
            .get(&(series.provider_id.clone(), series.instrument_id.clone()))
            .cloned()
    }

    fn series_uses_candles(&self, series: &BarSeriesKey) -> bool {
        if self.series.candle_contains_key(series) {
            return true;
        }
        if self.series.trade_contains_key(series) {
            return false;
        }
        self.providers
            .descriptor(&series.provider_id)
            .is_some_and(|descriptor| {
                descriptor.capabilities.live_model == super::LiveModel::ProviderCandles
                    && descriptor
                        .capabilities
                        .candle_wire_interval
                        .is_some_and(|resolve| resolve(series.period).is_ok())
            })
    }
    fn backwards_history_exhausted(
        &self,
        series: &BarSeriesKey,
        epoch: crate::engine::fence::Epoch<crate::engine::fence::ProviderTag>,
        requested: HistoryRange,
    ) -> bool {
        self.history
            .coverage(series, epoch)
            .is_some_and(|coverage| coverage.backwards_exhausted)
            && self.engine.series_segments(series).is_some_and(|segments| {
                segments.first().is_some_and(|first| {
                    requested.end_unix_nanos <= first.exchange_timestamp_unix_nanos
                })
            })
    }
    /// Whether an older page holds nothing before the retained first bar, as when a
    /// provider repeats the bar at the range end. Installing it would clear the
    /// confirmed-empty range and send the same request again, without end.
    fn older_page_reaches_nothing_older(
        &self,
        series: &BarSeriesKey,
        range: Option<HistoryRange>,
        snapshot: &HistorySnapshot,
    ) -> bool {
        let Some(requested) = range else {
            return false;
        };
        let Some(first_retained) = self.engine.series_segments(series).and_then(|segments| {
            segments
                .first()
                .map(|first| first.exchange_timestamp_unix_nanos)
        }) else {
            return false;
        };
        requested.end_unix_nanos <= first_retained
            && snapshot
                .bars
                .iter()
                .all(|bar| bar.exchange_timestamp_unix_nanos >= first_retained)
    }
    fn uncovered_history_range(
        &self,
        series: &BarSeriesKey,
        epoch: crate::engine::fence::Epoch<crate::engine::fence::ProviderTag>,
        requested: HistoryRange,
    ) -> Option<HistoryRange> {
        if self.backwards_history_exhausted(series, epoch, requested) {
            return None;
        }
        self.history
            .coverage(series, epoch)
            .and_then(|coverage| coverage.confirmed_empty)
            .map_or(Some(requested), |confirmed| {
                history_range_after_confirmed_empty(requested, confirmed)
            })
    }
    pub(super) fn history_failed(
        &mut self,
        series: &BarSeriesKey,
        _generation: ProviderGeneration,
    ) {
        if self.engine.series_bar_count(series).is_some() {
            self.pending.remove(series);
            self.broadcast_series_resolution_for(
                series,
                SeriesLoadState::Partial,
                Some("Current provider history is unavailable; recovery will retry"),
            );
        } else if let Some(waiters) = self.pending.remove(series) {
            fail_waiters(
                &mut self.events,
                waiters,
                series,
                FailureStage::ProviderHistory,
                "Market historical bars are unavailable",
            );
        }
    }
    /// Covering history exhausted its retry budget for a trade-built series:
    /// the live edge opens from the trade stream alone while the tracker
    /// keeps one slow probe armed for the recovered provider.
    fn install_live_only_trade_series(
        &mut self,
        series: &BarSeriesKey,
        generation: ProviderGeneration,
    ) {
        let scales = self
            .catalog
            .get(&(series.provider_id.clone(), series.instrument_id.clone()))
            .and_then(|instrument| {
                Some((
                    u8::try_from(instrument.price_scale).ok()?,
                    u8::try_from(instrument.quantity_scale).ok()?,
                ))
            });
        let installed = match scales {
            Some((price_scale, quantity_scale)) => self
                .ensure_realtime(series)
                .and_then(|()| {
                    self.series
                        .trade_lifecycle_mut(series)
                        .ok_or_else(|| "Trade-built lifecycle is unavailable".to_string())?
                        .mark_trade_live_only(price_scale, quantity_scale)
                })
                .map_err(|error| {
                    diagnostic!(
                        "Aeris market live-only series for {} failed to open: {error}",
                        series.instrument_id
                    );
                    error
                })
                .is_ok(),
            None => false,
        };
        if !installed
            || !self
                .series
                .trade(series)
                .is_some_and(super::TradeModel::is_live_only)
        {
            self.history_failed(series, generation);
            return;
        }
        self.pending.remove(series);
        diagnostic!(
            "Aeris market covering history for {} generation={} stays unavailable; the series is live-only from the trade stream",
            series.instrument_id,
            generation.0.get()
        );
        self.broadcast_series_history_unavailable(series);
    }

    pub(super) fn accept_history_completion(
        &mut self,
        ticket: &HistoryTicket,
        generation: ProviderGeneration,
        range: Option<HistoryRange>,
        result: Result<HistorySnapshot, String>,
    ) -> Option<HistorySnapshot> {
        let series = &ticket.series;
        let Some(cancelled) = self.history.finish(ticket, range, result.is_ok()) else {
            diagnostic!(
                "Aeris market history completion for {} generation={} dropped: request is no longer tracked",
                series.instrument_id,
                generation.0.get()
            );
            self.provider_epochs.drop_history();
            return None;
        };
        let current = self
            .engine
            .provider_status(&series.provider_id)
            .and_then(|status| status.generation);
        if current != Some(generation) {
            self.prune_history_tracking();
            return None;
        }
        if cancelled {
            if self.engine.has_subscription(series) {
                self.request_series_history_recovery(series, generation);
            }
            return None;
        }
        match result {
            Ok(snapshot) => {
                if range.is_none() {
                    diagnostic!(
                        "Aeris market covering history completed for {} generation={} bars={}",
                        series.instrument_id,
                        generation.0.get(),
                        snapshot.bars.len()
                    );
                }
                Some(snapshot)
            }
            Err(error) => {
                let retry = self.schedule_history_retry(series, generation, range, &error);
                if retry && range.is_none() && self.series_uses_candles(series) {
                    self.transition_candle_series(
                        series,
                        super::lifecycle::SeriesInput::HistoryFailed,
                    );
                }
                self.dispatch_deferred_history(ticket, generation);
                if !retry {
                    self.handle_exhausted_history(series, generation, range);
                }
                None
            }
        }
    }
    fn handle_exhausted_history(
        &mut self,
        series: &BarSeriesKey,
        generation: ProviderGeneration,
        range: Option<HistoryRange>,
    ) {
        if range.is_none() {
            if self.series_uses_candles(series) {
                self.transition_candle_series(
                    series,
                    super::lifecycle::SeriesInput::HistoryRetryExhausted,
                );
                let _ = self.cancel_live_history_reseed(series);
                self.history_failed(series, generation);
            } else {
                let _ = self.cancel_live_history_reseed(series);
                self.install_live_only_trade_series(series, generation);
            }
        } else {
            self.broadcast_older_history_error_for(
                series,
                "Visible history backfill is temporarily unavailable",
            );
        }
    }
    fn repair_and_realign_history(
        &mut self,
        ticket: &HistoryTicket,
        generation: ProviderGeneration,
        range: Option<HistoryRange>,
        snapshot: HistorySnapshot,
        replacing_existing: bool,
    ) -> Option<bool> {
        let series = &ticket.series;
        // A live-only series merges its trade-built bars with the recovered
        // covering history; the canonical result reseeds the live handoff.
        let live_only_rejoin = range.is_none()
            && self
                .series
                .trade(series)
                .is_some_and(super::TradeModel::is_live_only);
        let Some(prepared) = self.prepare_history_repair(series, generation, range, snapshot)
        else {
            if range.is_none() {
                let _ = self.cancel_live_history_reseed(series);
            }
            self.history_failed(series, generation);
            return None;
        };
        let detached_from_live = prepared.detached_from_live;
        // The merge result reseeds the live handoff from canonical instead of
        // the provider-forming seed, so retained trade-built bars survive.
        let reseed_live =
            range.is_none() && !detached_from_live && !(live_only_rejoin && replacing_existing);
        let install = if prepared.replace_window {
            CompletedHistoryInstall::Window { reseed_live }
        } else if replacing_existing {
            CompletedHistoryInstall::Covering { reseed_live }
        } else {
            CompletedHistoryInstall::Initial
        };
        let seeds_live = install.reseeds_live();
        if !self.install_completed_history(ticket, generation, &prepared.snapshot, install) {
            if range.is_none() {
                let _ = self.cancel_live_history_reseed(series);
            }
            return None;
        }
        if detached_from_live {
            self.history
                .set_detached(series, ticket.provider, true, self.clock.as_ref());
        } else if range.is_none() {
            self.history
                .set_detached(series, ticket.provider, false, self.clock.as_ref());
        }
        if !self.realign_live_after_history_install(
            series,
            generation,
            range,
            live_only_rejoin && replacing_existing,
            detached_from_live,
        ) {
            return None;
        }
        Some(seeds_live)
    }

    pub(super) fn history_completed(
        &mut self,
        ticket: &HistoryTicket,
        generation: ProviderGeneration,
        range: Option<HistoryRange>,
        result: Result<HistorySnapshot, String>,
    ) {
        let series = &ticket.series;
        let Some(snapshot) = self.accept_history_completion(ticket, generation, range, result)
        else {
            return;
        };
        let repair = self
            .series
            .trade(series)
            .and_then(|model| model.repair)
            .filter(|_| range.is_none());
        if repair.is_none()
            && self.install_forming_only_history(ticket, generation, range, &snapshot)
        {
            return;
        }
        if (snapshot.bars.is_empty() && repair.is_none())
            || self.older_page_reaches_nothing_older(series, range, &snapshot)
        {
            self.handle_empty_history(ticket, generation, range, &snapshot);
            return;
        }
        let repaired_timestamp_span = range.and_then(|_| {
            snapshot
                .bars
                .first()
                .zip(snapshot.bars.last())
                .map(|(first, last)| {
                    (
                        first.exchange_timestamp_unix_nanos,
                        last.exchange_timestamp_unix_nanos,
                    )
                })
        });
        let replacing_existing = self.engine.series_bar_count(series).is_some();
        let seeds_live = if let Some(window) = repair {
            if !self.install_trade_repair(ticket, generation, window, snapshot) {
                self.history_failed(series, generation);
                return;
            }
            false // The reset already contains the drained live tail.
        } else if let Some(seeded) =
            self.repair_and_realign_history(ticket, generation, range, snapshot, replacing_existing)
        {
            seeded
        } else {
            return;
        };
        self.pending.remove(series);
        self.series_live_if_ready(series);
        self.execute_studies_after_history_install(series, repaired_timestamp_span);
        if (!seeds_live || self.publish_seeded_handoff(series)) && range.is_none() {
            self.report_trade_recovery(ticket);
        }
        if let Some(coverage) = self.history.coverage_mut(series, ticket.provider) {
            coverage.confirmed_empty = None;
            if range.is_none() {
                coverage.current_empty = None;
            }
        }
        // Re-check visible coverage after every successful non-empty install.
        // A provider may return a partial page; the canonical snapshot remains
        // the sole coverage fact and determines whether more older data is due.
        let viewport_demands = self.engine.retained_viewports(series);
        for (consumer_id, consumer_generation, viewport) in viewport_demands {
            let _ = self.request_viewport_history(consumer_id, consumer_generation, viewport);
        }
        self.dispatch_deferred_history(ticket, generation);
    }

    fn install_trade_repair(
        &mut self,
        ticket: &HistoryTicket,
        generation: ProviderGeneration,
        window: HistoryRange,
        mut snapshot: HistorySnapshot,
    ) -> bool {
        let series = &ticket.series;
        // Remove the old suffix even if the provider returned no rows for it.
        let mut bars = self
            .engine
            .series_snapshot(series)
            .map_or_else(Vec::new, |current| {
                let prefix = current.bars.partition_point(|bar| {
                    bar.exchange_timestamp_unix_nanos < window.start_unix_nanos
                });
                current.bars[..prefix].to_vec()
            });
        snapshot
            .bars
            .sort_unstable_by_key(|bar| bar.exchange_timestamp_unix_nanos);
        for mut bar in snapshot.bars {
            if bar.exchange_timestamp_unix_nanos >= window.start_unix_nanos {
                bar.source_sequence = bars
                    .last()
                    .map_or(1, |last| last.source_sequence.saturating_add(1));
                bars.push(bar);
            }
        }
        if let Some(forming) = &mut snapshot.forming {
            forming.bar.source_sequence = bars
                .last()
                .map_or(1, |last| last.source_sequence.saturating_add(1));
        }
        snapshot.bars = bars;
        if !self.seed_completed_history(ticket, generation, &snapshot) {
            return false;
        }
        let model = self.series.trade_mut(series).expect("seeded trade series");
        let tails = model.drain_publication();
        let forming = tails.is_some();
        for bar in tails.into_iter().flatten() {
            if snapshot.bars.last().is_some_and(|last| {
                last.exchange_timestamp_unix_nanos == bar.exchange_timestamp_unix_nanos
            }) {
                snapshot.bars.pop();
            }
            snapshot.bars.push(bar);
        }
        let scales =
            crate::engine::SeriesScales::new(snapshot.price_scale, snapshot.quantity_scale);
        let installed = self
            .engine
            .replace_chart_window(generation, series, scales, &snapshot.bars, forming)
            .and_then(|_| self.engine.publish_series_snapshot(series));
        match installed {
            Ok(publications) => {
                model.repair = None;
                self.publish_installed_history(&publications);
                true
            }
            Err(error) => {
                diagnostic!(
                    "Trade history repair failed for {}: {error}",
                    series.instrument_id
                );
                false
            }
        }
    }

    fn report_trade_recovery(&mut self, ticket: &HistoryTicket) {
        if !self.history.is_detached(&ticket.series, ticket.provider)
            && let Some(live) = self.series.get_mut(&ticket.series)
            && live.trade_model().is_some()
        {
            live.finish_feed_recovery();
        }
    }

    fn install_forming_only_history(
        &mut self,
        ticket: &HistoryTicket,
        generation: ProviderGeneration,
        range: Option<HistoryRange>,
        snapshot: &HistorySnapshot,
    ) -> bool {
        if range.is_some() || !snapshot.bars.is_empty() {
            return false;
        }
        let series = &ticket.series;
        let Some(forming) = snapshot.forming else {
            return false;
        };
        if self.series_uses_candles(series) {
            return false;
        }
        let seed = TradeHandoffSeed {
            price_scale: snapshot.price_scale,
            quantity_scale: snapshot.quantity_scale,
            bars: &[],
            forming: Some(forming),
            handoff_boundary_unix_nanos: snapshot.handoff_boundary_unix_nanos,
        };
        if self.install_trade_seed(series, seed).is_err() {
            return false;
        }
        self.pending.remove(series);
        self.series_live_if_ready(series);
        self.publish_seeded_handoff(series);
        if let Some(coverage) = self.history.coverage_mut(series, ticket.provider) {
            coverage.confirmed_empty = None;
            coverage.current_empty = None;
        }
        self.dispatch_deferred_history(ticket, generation);
        true
    }

    /// Realigns the live handoff onto the canonical snapshot after an install
    /// that merged into existing bars, and clears the live-only phase once the
    /// covering history rejoins. Returns false when the series failed instead.
    fn realign_live_after_history_install(
        &mut self,
        series: &BarSeriesKey,
        generation: ProviderGeneration,
        range: Option<HistoryRange>,
        live_only_merge: bool,
        detached_from_live: bool,
    ) -> bool {
        let realign_live = range.is_some() || live_only_merge;
        if realign_live && !detached_from_live {
            let Some(canonical) = self.engine.series_snapshot(series) else {
                self.history_failed(series, generation);
                return false;
            };
            let realigned = if self.series_uses_candles(series) {
                self.restore_candle_from_snapshot(series, &canonical)
            } else {
                self.restore_trade_from_snapshot(series, &canonical)
            };
            if realigned.is_err() {
                self.history_failed(series, generation);
                return false;
            }
        }
        if live_only_merge && let Some(model) = self.series.trade_mut(series) {
            model.mark_history_rejoined();
        }
        true
    }

    fn record_empty_range(
        &mut self,
        ticket: &HistoryTicket,
        range: HistoryRange,
        backwards_exhausted: bool,
    ) {
        let series = &ticket.series;
        if let Some(coverage) = self.history.coverage_mut(series, ticket.provider) {
            if backwards_exhausted {
                coverage.backwards_exhausted = true;
            }
            match &mut coverage.confirmed_empty {
                Some(existing) => merge_confirmed_empty_range(existing, range),
                none @ None => *none = Some(range),
            }
        }
        self.broadcast_history_start_for(series);
    }

    fn handle_empty_history(
        &mut self,
        ticket: &HistoryTicket,
        generation: ProviderGeneration,
        range: Option<HistoryRange>,
        snapshot: &HistorySnapshot,
    ) {
        let series = &ticket.series;
        let epoch = ticket.provider;
        if let Some(range) = range {
            self.record_empty_range(ticket, range, snapshot.backwards_exhausted);
            self.dispatch_deferred_history(ticket, generation);
            return;
        }
        let _ = self.cancel_live_history_reseed(series);
        if self.live_history_ready(series) {
            if self
                .series
                .trade(series)
                .is_some_and(super::TradeModel::is_live_only)
            {
                // A live-only probe answered empty; the trade stream stays
                // authoritative and the unavailable notice stands.
                self.pending.remove(series);
                self.broadcast_series_history_unavailable(series);
                self.dispatch_deferred_history(ticket, generation);
                return;
            }
            // A live edge is already installed; this was only a refill of a
            // detached window and the live handoff remains authoritative.
            self.history_failed(series, generation);
            self.dispatch_deferred_history(ticket, generation);
            return;
        }
        let recorded = match self.history.current_empty(series, epoch) {
            Some(EmptyCurrentHistory::LiveTradeRequested | EmptyCurrentHistory::Final) => {
                EmptyCurrentHistory::Final
            }
            Some(EmptyCurrentHistory::AwaitingLiveTrade { .. }) | None => {
                EmptyCurrentHistory::AwaitingLiveTrade {
                    boundary_unix_nanos: snapshot.handoff_boundary_unix_nanos.unwrap_or(i64::MIN),
                }
            }
        };
        diagnostic!(
            "Aeris market covering history for {} generation={} is empty; {}",
            series.instrument_id,
            generation.0.get(),
            if recorded == EmptyCurrentHistory::Final {
                "no further requests this session"
            } else {
                "waiting for a live trade"
            }
        );
        // Only the generation being answered can still be current; keeping one
        // record per series bounds this map across repeated reconnects.
        if let Some(coverage) = self.history.coverage_mut(series, epoch) {
            coverage.current_empty = Some(recorded);
        }
        self.pending.remove(series);
        if self.series_uses_candles(series) {
            self.transition_candle_series(
                series,
                super::lifecycle::SeriesInput::HistoryEmpty(Some(ticket)),
            );
        }
        let detail = if self.engine.series_bar_count(series).is_some() {
            EMPTY_CURRENT_HISTORY_RETAINED_DETAIL
        } else {
            EMPTY_CURRENT_HISTORY_DETAIL
        };
        self.broadcast_series_resolution_for(series, SeriesLoadState::Empty, Some(detail));
        self.dispatch_deferred_history(ticket, generation);
    }

    pub(super) fn current_history_known_empty(
        &self,
        series: &BarSeriesKey,
        generation: ProviderGeneration,
    ) -> bool {
        self.provider_epochs
            .current(&series.provider_id, generation.0.get())
            .and_then(|epoch| self.history.current_empty(series, epoch))
            .is_some_and(EmptyCurrentHistory::suppresses_current_requests)
    }

    /// Load state and detail for a retained snapshot whose covering repair is
    /// outstanding, or that the provider has already answered with no bars.
    pub(super) fn covering_repair_state(
        &self,
        series: &BarSeriesKey,
    ) -> (SeriesLoadState, &'static str) {
        let known_empty = self
            .engine
            .provider_status(&series.provider_id)
            .and_then(|status| status.generation)
            .is_some_and(|generation| self.current_history_known_empty(series, generation));
        if known_empty {
            (
                SeriesLoadState::Empty,
                EMPTY_CURRENT_HISTORY_RETAINED_DETAIL,
            )
        } else {
            (SeriesLoadState::Partial, "Refreshing provider coverage")
        }
    }

    /// Issues the single covering request an empty current answer allows, once
    /// a live trade proves the provider now has data after that answer.
    pub(super) fn request_current_history_after_live_trade(
        &mut self,
        provider: &str,
        generation: ProviderGeneration,
        instrument_id: &str,
        entitlement_id: &str,
        history_unix_nanos: i64,
    ) {
        let Some(epoch) = self.provider_epochs.current(provider, generation.0.get()) else {
            return;
        };
        let due = self.history.current_empty_due(
            provider,
            epoch,
            instrument_id,
            entitlement_id,
            history_unix_nanos,
        );
        for series in due {
            if let Some(coverage) = self.history.coverage_mut(&series, epoch) {
                coverage.current_empty = Some(EmptyCurrentHistory::LiveTradeRequested);
            }
            diagnostic!(
                "Aeris market live trade arrived for {} generation={}; requesting covering history",
                series.instrument_id,
                generation.0.get()
            );
            self.request_series_history_recovery(&series, generation);
        }
    }

    fn live_history_ready(&self, series: &BarSeriesKey) -> bool {
        self.series
            .trade_lifecycle(series)
            .is_some_and(super::lifecycle::SeriesLifecycle::history_ready)
            || self
                .series
                .candle(series)
                .is_some_and(super::lifecycle::SeriesLifecycle::history_ready)
    }

    fn execute_studies_after_history_install(
        &mut self,
        series: &BarSeriesKey,
        repaired_timestamp_span: Option<(i64, i64)>,
    ) {
        let study_execution = match repaired_timestamp_span {
            Some((first_changed_unix_nanos, last_changed_unix_nanos)) => self.execute_study_change(
                StudyChange::History(series, first_changed_unix_nanos, last_changed_unix_nanos),
            ),
            None => self.execute_study_change(StudyChange::Market(series)),
        };
        match study_execution {
            Ok(batch) => {
                self.publish_study_outputs(&batch.executed);
                for error in batch.errors {
                    diagnostic!("Aeris study execution after history install failed: {error}");
                }
            }
            Err(error) => {
                diagnostic!("Aeris study execution after history install failed: {error}");
            }
        }
    }

    fn dispatch_deferred_history(
        &mut self,
        ticket: &HistoryTicket,
        generation: ProviderGeneration,
    ) {
        let series = &ticket.series;
        if self
            .provider_epochs
            .current(&series.provider_id, generation.0.get())
            != Some(ticket.provider)
        {
            return;
        }
        let Some(deferred) = self.history.take_deferred(series, ticket.provider) else {
            return;
        };
        let range = match deferred {
            DeferredRequest::Full => None,
            DeferredRequest::Range(range) => Some(range),
        };
        if let Err(error) =
            self.enqueue_history_request_with_capacity_retry(series, generation, range)
        {
            diagnostic!(
                "Aeris market deferred history enqueue failed for {}: {error}",
                series.instrument_id
            );
            self.schedule_history_retry(series, generation, range, error);
            if range.is_none() {
                self.broadcast_series_resolution_for(
                    series,
                    SeriesLoadState::Partial,
                    Some("Current market history is unavailable; recovery will retry"),
                );
            }
        }
    }
    fn install_completed_history(
        &mut self,
        ticket: &HistoryTicket,
        generation: ProviderGeneration,
        snapshot: &HistorySnapshot,
        install: CompletedHistoryInstall,
    ) -> bool {
        let series = &ticket.series;
        let scales =
            crate::engine::SeriesScales::new(snapshot.price_scale, snapshot.quantity_scale);
        let bars = &snapshot.bars;
        let installed = match install {
            CompletedHistoryInstall::Window { .. } => self
                .engine
                .replace_history_window(generation, series, scales, bars, true),
            CompletedHistoryInstall::Covering { .. } => self
                .engine
                .replace_covering_history(generation, series, scales, bars, true),
            CompletedHistoryInstall::Initial => {
                self.engine
                    .install_history(generation, series, scales.price, scales.quantity, bars)
            }
        };
        let publications = match installed {
            Ok(publications) => publications,
            Err(error) => {
                if let Some(waiters) = self.pending.remove(series) {
                    fail_waiters(
                        &mut self.events,
                        waiters,
                        series,
                        engine_install_failure_stage(&error),
                        &error.to_string(),
                    );
                }
                return false;
            }
        };
        self.publish_installed_history(&publications);
        !install.reseeds_live() || self.seed_completed_history(ticket, generation, snapshot)
    }

    fn seed_completed_history(
        &mut self,
        ticket: &HistoryTicket,
        generation: ProviderGeneration,
        snapshot: &HistorySnapshot,
    ) -> bool {
        let series = &ticket.series;
        let price_scale = snapshot.price_scale;
        let quantity_scale = snapshot.quantity_scale;
        let handoff_boundary_unix_nanos = snapshot.handoff_boundary_unix_nanos;
        let provider_forming = self
            .providers
            .live_model(&series.provider_id)
            .and(snapshot.forming);
        let bars = &snapshot.bars;
        if self.series_uses_candles(series) {
            if let Err(error) = self.install_candle_seed(
                series,
                generation,
                CandleHandoffSeed {
                    price_scale,
                    quantity_scale,
                    bars,
                    forming: provider_forming,
                },
                Some(ticket),
            ) {
                self.fail_history_handoff(series, &error);
                return false;
            }
        } else if let Err(error) = self.install_trade_seed(
            series,
            TradeHandoffSeed {
                price_scale,
                quantity_scale,
                bars,
                forming: provider_forming,
                handoff_boundary_unix_nanos,
            },
        ) {
            self.fail_history_handoff(series, &error);
            return false;
        }
        true
    }

    fn fail_history_handoff(&mut self, series: &BarSeriesKey, error: &str) {
        if let Some(waiters) = self.pending.remove(series) {
            fail_waiters(
                &mut self.events,
                waiters,
                series,
                FailureStage::Handoff,
                error,
            );
        }
    }

    /// Publishes one installed covering snapshot to every matching consumer.
    pub(super) fn publish_installed_history(
        &mut self,
        publications: &[crate::engine::ConsumerPublication],
    ) {
        for publication in publications {
            if let Some(events) = self.events.get_mut(&publication.consumer_id) {
                publish_state(events, publication, SeriesLoadState::Ready, None);
            }
        }
    }

    /// Keeps a live canonical series inside its per-series high watermark.
    ///
    /// The provider-owned handoff remains authoritative for current live state.
    /// If viewport-focused compaction has to discard the live edge, the canonical
    /// series is explicitly detached and later live publications are drained but
    /// not installed until current history rejoins it.
    pub(super) fn compact_live_series_if_needed(
        &mut self,
        series: &BarSeriesKey,
        generation: ProviderGeneration,
    ) -> Result<bool, String> {
        let epoch = self
            .provider_epochs
            .current(&series.provider_id, generation.0.get());
        if epoch.is_some_and(|epoch| self.history.is_detached(series, epoch)) {
            return Ok(true);
        }
        if self.engine.series_bar_count(series).unwrap_or(0) < HISTORY_SERIES_HIGH_WATERMARK {
            return Ok(false);
        }
        let snapshot = self
            .engine
            .series_snapshot(series)
            .ok_or_else(|| "canonical series disappeared before compaction".to_string())?;
        let viewport = self
            .engine
            .primary_retained_viewport(series)
            .map(|(_, _, viewport)| viewport);
        let compacted = compact_history_window(snapshot.bars.to_vec(), viewport, false);
        let publications = if compacted.dropped_newer {
            self.engine.replace_history_window(
                generation,
                series,
                crate::engine::SeriesScales::new(snapshot.price_scale, snapshot.quantity_scale),
                compacted.bars,
                true,
            )
        } else {
            self.engine.replace_covering_history(
                generation,
                series,
                crate::engine::SeriesScales::new(snapshot.price_scale, snapshot.quantity_scale),
                compacted.bars,
                true,
            )
        }
        .map_err(|error| error.to_string())?;
        self.publish_installed_history(&publications);
        if compacted.dropped_newer {
            if let Some(epoch) = epoch {
                self.history
                    .set_detached(series, epoch, true, self.clock.as_ref());
            }
            return Ok(true);
        }
        Ok(false)
    }

    fn prepare_history_repair(
        &mut self,
        series: &BarSeriesKey,
        generation: ProviderGeneration,
        range: Option<HistoryRange>,
        mut snapshot: HistorySnapshot,
    ) -> Option<PreparedHistoryRepair> {
        let was_detached = self
            .provider_epochs
            .current(&series.provider_id, generation.0.get())
            .is_some_and(|epoch| self.history.is_detached(series, epoch));
        let viewport = self
            .engine
            .primary_retained_viewport(series)
            .map(|(_, _, viewport)| viewport);
        let current = self.engine.series_snapshot(series);
        let rejoining_current = range.is_none() && was_detached;
        let settles_opaque_forming = range.is_none()
            && self.history_settles_opaque_forming(series, current.as_deref(), &snapshot.bars);
        let disjoint_newer = current.as_ref().is_some_and(|current| {
            range.is_some_and(|requested| {
                requested.start_unix_nanos
                    >= current
                        .bars
                        .last()
                        .map_or(i64::MAX, |bar| bar.exchange_timestamp_unix_nanos)
                    && snapshot.bars.first().is_some_and(|bar| {
                        current.bars.last().is_some_and(|last| {
                            bar.exchange_timestamp_unix_nanos > last.exchange_timestamp_unix_nanos
                        })
                    })
            })
        });
        let bars = if rejoining_current || disjoint_newer {
            snapshot.bars
        } else if let Some(current) = current.as_ref() {
            let Ok(merged) = reconcile_history_repair(current, snapshot.bars) else {
                self.history_failed(series, generation);
                return None;
            };
            merged
        } else {
            snapshot.bars
        };
        let reserve_forming_tail = current.as_ref().is_some_and(|current| current.forming)
            && !was_detached
            && !rejoining_current
            && !disjoint_newer
            && !settles_opaque_forming;
        let compacted = compact_history_window(bars, viewport, reserve_forming_tail);
        let detached_from_live = if rejoining_current {
            false
        } else {
            was_detached || disjoint_newer || compacted.dropped_newer
        };
        snapshot.bars = compacted.bars;
        if let Some(forming) = snapshot.forming.as_mut() {
            let next_sequence = snapshot
                .bars
                .last()
                .map_or(1, |bar| bar.source_sequence.saturating_add(1));
            forming.bar.source_sequence = next_sequence;
        }
        Some(PreparedHistoryRepair {
            snapshot,
            replace_window: detached_from_live || rejoining_current || settles_opaque_forming,
            detached_from_live,
        })
    }

    // A provider-confirmed close at the same timestamp supersedes an opaque
    // native fallback, unlike ordinary covering history that retains a live forming tail.
    fn history_settles_opaque_forming(
        &self,
        series: &BarSeriesKey,
        current: Option<&SeriesSnapshot>,
        completed: &[MarketBar],
    ) -> bool {
        self.series
            .trade(series)
            .is_some_and(super::TradeModel::has_opaque_forming)
            && current
                .filter(|current| current.forming)
                .and_then(|current| current.bars.last())
                .is_some_and(|tail| {
                    completed.iter().any(|bar| {
                        bar.exchange_timestamp_unix_nanos == tail.exchange_timestamp_unix_nanos
                    })
                })
    }

    pub(super) fn prune_history_tracking(&mut self) {
        // Timeframe/symbol changes supersede the old series immediately. Cancel
        // its queued/in-flight provider work so one user rapidly changing the
        // chart cannot occupy the bounded history queue with obsolete fetches.
        let demanded = self
            .engine
            .demanded_series()
            .into_iter()
            .filter_map(|series| {
                let generation = self
                    .engine
                    .provider_status(&series.provider_id)?
                    .generation?;
                let epoch = self
                    .provider_epochs
                    .current(&series.provider_id, generation.0.get())?;
                Some((series, epoch))
            })
            .collect::<BTreeSet<_>>();
        self.history.retain_demanded(&demanded);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aeris_market_data::BarPeriod;
    use std::num::NonZeroU64;
    use std::sync::{Arc as StdArc, Mutex as StdMutex, mpsc};
    use std::time::Duration;

    fn test_series(instrument_id: &str) -> BarSeriesKey {
        BarSeriesKey {
            provider_id: "rithmic".to_string(),
            instrument_id: instrument_id.to_string(),
            entitlement_id: "fixture-entitlement".to_string(),
            period: BarPeriod::time(60).expect("fixture period"),
            definition_version: 1,
        }
    }

    fn test_history_request(instrument_id: &str) -> HistoryRequest {
        let series = test_series(instrument_id);
        HistoryRequest {
            ticket: super::super::fixture_history_ticket(&series),
            series,
            provider_generation: ProviderGeneration(NonZeroU64::MIN),
            instrument: None,
            maximum_bars: 10,
            repair: None,
            range: None,
            stop: Arc::new(AtomicBool::new(false)),
            backfill_trades: false,
        }
    }

    fn test_bar(sequence: u64, minute: i64) -> MarketBar {
        let timestamp = minute * 60_i64 * 1_000_000_000;
        MarketBar {
            source_sequence: sequence,
            exchange_timestamp_seconds: minute * 60,
            exchange_timestamp_unix_nanos: timestamp,
            open: 100,
            high: 101,
            low: 99,
            close: 100,
            volume: 1,
        }
    }

    #[test]
    fn historical_backfill_is_retained_beyond_one_provider_page_limit() {
        let existing = 8_500usize;
        let older = 1_000usize;
        let current = SeriesSnapshot {
            series: test_series("deep-history"),
            provider_generation: ProviderGeneration(NonZeroU64::MIN),
            publication_generation: 1,
            price_scale: 2,
            quantity_scale: 0,
            forming: false,
            bars: (0..existing)
                .map(|index| {
                    test_bar(
                        u64::try_from(index + 1).expect("bounded sequence"),
                        i64::try_from(index + older).expect("bounded minute"),
                    )
                })
                .collect::<Vec<_>>()
                .into(),
        };
        let repair = (0..older)
            .map(|index| {
                test_bar(
                    u64::try_from(index + 1).expect("bounded sequence"),
                    i64::try_from(index).expect("bounded minute"),
                )
            })
            .collect();

        let merged = reconcile_history_repair(&current, repair).expect("history merges");
        assert_eq!(merged.len(), existing + older);
        assert_eq!(
            merged.first().map(|bar| bar.exchange_timestamp_seconds),
            Some(0)
        );
        assert_eq!(
            merged.last().map(|bar| bar.exchange_timestamp_seconds),
            Some(i64::try_from(existing + older - 1).expect("bounded minute") * 60)
        );
    }

    #[test]
    fn history_compaction_is_bounded_and_preserves_visible_prefetch_focus() {
        let total = HISTORY_SERIES_HIGH_WATERMARK + 1_000;
        let bars = (0..total)
            .map(|index| {
                test_bar(
                    u64::try_from(index + 1).expect("bounded sequence"),
                    i64::try_from(index).expect("bounded minute"),
                )
            })
            .collect::<Vec<_>>();
        let minute = 60_i64 * 1_000_000_000;
        let viewport = Viewport::try_new(2_000 * minute, 2_200 * minute).expect("viewport");

        let compacted = compact_history_window(bars, Some(viewport), false);

        assert_eq!(compacted.bars.len(), HISTORY_SERIES_TARGET_BARS);
        assert!(compacted.dropped_newer);
        let first = compacted
            .bars
            .first()
            .expect("bounded window has a first bar");
        let last = compacted
            .bars
            .last()
            .expect("bounded window has a last bar");
        assert!(first.exchange_timestamp_unix_nanos <= 1_800 * minute);
        assert!(last.exchange_timestamp_unix_nanos >= viewport.end_unix_nanos);
        assert!(compacted.bars.windows(2).all(|pair| {
            pair[0].source_sequence.checked_add(1) == Some(pair[1].source_sequence)
                && pair[0].exchange_timestamp_unix_nanos < pair[1].exchange_timestamp_unix_nanos
        }));
    }

    #[test]
    fn detached_viewport_refill_continues_left_moves_right_and_rejoins_live() {
        let minute = 60_i64 * 1_000_000_000;
        let series = test_series("movable-window");
        let snapshot = crate::engine::SeriesSnapshot {
            series: series.clone(),
            provider_generation: ProviderGeneration(NonZeroU64::MIN),
            publication_generation: 1,
            price_scale: 2,
            quantity_scale: 0,
            forming: false,
            bars: (1_000..1_100)
                .enumerate()
                .map(|(index, minute_index)| {
                    test_bar(
                        u64::try_from(index + 1).expect("bounded sequence"),
                        minute_index,
                    )
                })
                .collect::<Vec<_>>()
                .into(),
        };

        let older = Viewport::try_new(900 * minute, 980 * minute).expect("older viewport");
        assert!(matches!(
            viewport_refill_plan(&series, &snapshot, older, true, Some((10_000 * minute, 10_500 * minute))),
            Some(ViewportRefillPlan::Range(range))
                if range.end_unix_nanos == 1_000 * minute
                    && range.start_unix_nanos < older.start_unix_nanos
        ));

        let newer = Viewport::try_new(1_200 * minute, 1_300 * minute).expect("newer viewport");
        assert!(matches!(
            viewport_refill_plan(&series, &snapshot, newer, true, Some((10_000 * minute, 10_500 * minute))),
            Some(ViewportRefillPlan::Range(range))
                if range.start_unix_nanos == 1_099 * minute
                    && range.end_unix_nanos > newer.end_unix_nanos
        ));

        let recent = Viewport::try_new(10_100 * minute, 10_200 * minute).expect("recent viewport");
        assert_eq!(
            viewport_refill_plan(
                &series,
                &snapshot,
                recent,
                true,
                Some((10_000 * minute, 10_500 * minute)),
            ),
            Some(ViewportRefillPlan::Current)
        );
    }

    struct Minutes(StdArc<StdMutex<Vec<BarPeriod>>>);
    impl HistorySource for Minutes {
        fn fetch(&mut self, request: &HistoryRequest) -> Result<HistorySnapshot, String> {
            self.0.lock().expect("calls").push(request.series.period);
            Ok(HistorySnapshot {
                price_scale: 2,
                quantity_scale: 0,
                bars: vec![
                    test_bar(1, 570),
                    MarketBar {
                        high: 109,
                        low: 96,
                        close: 105,
                        volume: 4,
                        ..test_bar(2, 574)
                    },
                    test_bar(3, 575),
                    test_bar(4, 630),
                ],
                forming: None,
                handoff_boundary_unix_nanos: Some(631 * 60_000_000_000 - 1),
                backwards_exhausted: false,
            })
        }
    }
    #[test]
    fn canonical_intraday_replay_shares_one_fetch_and_anchors_at_session_open() {
        let calls = StdArc::new(StdMutex::new(Vec::new()));
        let (tx, rx) = mpsc::sync_channel(2);
        let (out, results) = mpsc::sync_channel(2);
        for seconds in [300, 3600] {
            let mut request = test_history_request("session");
            request.series.period = BarPeriod::time(seconds).expect("intraday");
            request.ticket = super::super::fixture_history_ticket(&request.series);
            request.instrument = Some(InstallProviderInstrument {
                instrument_id: "session".into(),
                contract_metadata: Some(Box::new(aeris_contracts::ProviderContractMetadata {
                    session_hours: vec![aeris_contracts::ProviderSessionHours {
                        weekday: 4,
                        open_seconds: 570 * 60,
                        close_seconds: 960 * 60,
                        timezone: "UTC".into(),
                    }],
                    ..Default::default()
                })),
                ..Default::default()
            });
            tx.send(request).expect("queue sibling");
        }
        drop(tx);
        run_history_worker(
            Box::new(Minutes(StdArc::clone(&calls))),
            &rx,
            &out,
            &AtomicBool::new(false),
            &Arc::new(AtomicBool::new(false)),
        );
        assert_eq!(
            *calls.lock().expect("calls"),
            [BarPeriod::time(60).expect("minute")]
        );
        for seconds in [300, 3600] {
            let Command::HistoryCompleted(series, _, None, Ok(snapshot), _) =
                results.try_recv().expect("pane")
            else {
                panic!("missing history")
            };
            assert_eq!(series.period, BarPeriod::time(seconds).expect("requested"));
            let mut expected = vec![MarketBar {
                high: 109,
                low: 96,
                close: 105,
                volume: if seconds == 300 { 5 } else { 6 },
                ..test_bar(1, 570)
            }];
            if seconds == 300 {
                expected.push(test_bar(2, 575));
            } else {
                expected[0].close = 100;
            }
            assert_eq!(snapshot.bars, expected);
            assert_eq!(
                snapshot
                    .forming
                    .expect("10:30 open")
                    .bar
                    .exchange_timestamp_seconds,
                630 * 60
            );
        }
    }

    #[test]
    fn canonical_intraday_failure_reaches_a_sibling_queued_during_fetch() {
        struct Interrupted {
            tx: Option<mpsc::SyncSender<HistoryRequest>>,
            calls: StdArc<std::sync::atomic::AtomicUsize>,
        }
        impl HistorySource for Interrupted {
            fn fetch(&mut self, request: &HistoryRequest) -> Result<HistorySnapshot, String> {
                self.calls.fetch_add(1, Ordering::Relaxed);
                if let Some(tx) = self.tx.take() {
                    let mut sibling = test_history_request("late");
                    sibling.instrument.clone_from(&request.instrument);
                    sibling.series.period = BarPeriod::time(300).expect("five minutes");
                    sibling.ticket = super::super::fixture_history_ticket(&sibling.series);
                    tx.send(sibling).expect("concurrent demand");
                }
                Err("deadline".into())
            }
        }
        let (tx, rx) = mpsc::sync_channel(2);
        let (out, results) = mpsc::sync_channel(2);
        let mut request = test_history_request("late");
        request.instrument = Some(InstallProviderInstrument {
            instrument_id: "late".into(),
            venue_id: "CME".into(),
            ..Default::default()
        });
        request.series.period = BarPeriod::time(3600).expect("hour");
        request.ticket = super::super::fixture_history_ticket(&request.series);
        tx.send(request).expect("initial pane");
        let calls = StdArc::new(std::sync::atomic::AtomicUsize::new(0));
        run_history_worker(
            Box::new(Interrupted {
                tx: Some(tx),
                calls: StdArc::clone(&calls),
            }),
            &rx,
            &out,
            &AtomicBool::new(false),
            &Arc::default(),
        );
        for seconds in [3600, 300] {
            assert!(
                matches!(results.try_recv(), Ok(Command::HistoryCompleted(series, _, None, Err(detail), ticket))
                if series.period == BarPeriod::Time { seconds } && ticket.series == series && detail == "deadline")
            );
        }
        assert_eq!(
            calls.load(Ordering::Relaxed),
            1,
            "no sibling retry before backoff"
        );
    }

    struct RecordingHistorySource {
        calls: StdArc<StdMutex<Vec<String>>>,
    }

    impl HistorySource for RecordingHistorySource {
        fn fetch(&mut self, request: &HistoryRequest) -> Result<HistorySnapshot, String> {
            self.calls
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(request.series.instrument_id.clone());
            Ok(HistorySnapshot {
                price_scale: 2,
                quantity_scale: 0,
                bars: Vec::new(),
                forming: None,
                handoff_boundary_unix_nanos: None,
                backwards_exhausted: false,
            })
        }
    }

    #[test]
    fn history_worker_prioritizes_current_work_and_skips_cancelled_fetches() {
        let calls = StdArc::new(StdMutex::new(Vec::new()));
        let (requests, receiver) = mpsc::sync_channel(3);
        let (completions, _results) = mpsc::sync_channel(3);
        let mut backfill = test_history_request("backfill");
        backfill.range = Some(HistoryRange {
            start_unix_nanos: 1,
            end_unix_nanos: 2,
        });
        requests.send(backfill).expect("send test message");
        let cancelled = test_history_request("cancelled");
        cancelled.stop.store(true, Ordering::Release);
        requests.send(cancelled).expect("send test message");
        requests
            .send(test_history_request("current"))
            .expect("send test message");
        drop(requests);
        run_history_worker(
            Box::new(RecordingHistorySource {
                calls: StdArc::clone(&calls),
            }),
            &receiver,
            &completions,
            &AtomicBool::new(false),
            &Arc::new(AtomicBool::new(false)),
        );
        assert_eq!(
            *calls.lock().expect("unpoisoned test lock"),
            ["current", "backfill"]
        );
    }

    #[test]
    fn history_worker_processes_provider_requests_serially_in_queue_order() {
        let calls = StdArc::new(StdMutex::new(Vec::new()));
        let (requests_tx, requests_rx) = mpsc::sync_channel(2);
        let (completions_tx, completions_rx) = mpsc::sync_channel(2);
        requests_tx
            .send(test_history_request("first"))
            .expect("first request queues");
        requests_tx
            .send(test_history_request("second"))
            .expect("second request queues");
        drop(requests_tx);

        run_history_worker(
            Box::new(RecordingHistorySource {
                calls: StdArc::clone(&calls),
            }),
            &requests_rx,
            &completions_tx,
            &AtomicBool::new(false),
            &Arc::new(AtomicBool::new(false)),
        );

        assert_eq!(
            *calls
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            ["first".to_string(), "second".to_string()]
        );
        assert!(matches!(
            completions_rx.try_recv(),
            Ok(Command::HistoryCompleted(series, _, None, Ok(_), _)) if series.instrument_id == "first"
        ));
        assert!(matches!(
            completions_rx.try_recv(),
            Ok(Command::HistoryCompleted(series, _, None, Ok(_), _)) if series.instrument_id == "second"
        ));
    }

    #[test]
    fn history_worker_blocks_on_full_completion_channel() {
        let calls = StdArc::new(StdMutex::new(Vec::new()));
        let (requests_tx, requests_rx) = mpsc::sync_channel(2);
        let (completions_tx, completions_rx) = mpsc::sync_channel(1);
        completions_tx
            .send(Command::ProviderWake)
            .expect("send test message");
        requests_tx
            .send(test_history_request("first"))
            .expect("send test message");
        requests_tx
            .send(test_history_request("second"))
            .expect("send test message");
        drop(requests_tx);
        let observed = StdArc::clone(&calls);
        let worker = thread::spawn(move || {
            run_history_worker(
                Box::new(RecordingHistorySource { calls: observed }),
                &requests_rx,
                &completions_tx,
                &AtomicBool::new(false),
                &Arc::new(AtomicBool::new(false)),
            );
        });
        assert!(matches!(
            completions_rx.recv_timeout(Duration::from_secs(1)),
            Ok(Command::ProviderWake)
        ));
        assert!(matches!(
            completions_rx.recv_timeout(Duration::from_secs(1)),
            Ok(Command::HistoryCompleted(series, _, _, _, _)) if series.instrument_id == "first"
        ));
        assert!(matches!(
            completions_rx.recv_timeout(Duration::from_secs(1)),
            Ok(Command::HistoryCompleted(series, _, _, _, _)) if series.instrument_id == "second"
        ));
        worker.join().expect("worker exits after draining");
        assert_eq!(
            *calls.lock().expect("unpoisoned test lock"),
            ["first", "second"]
        );
    }

    #[test]
    fn history_worker_serves_oldest_backfill_in_every_fourth_slot() {
        let calls = StdArc::new(StdMutex::new(Vec::new()));
        let (requests_tx, requests_rx) = mpsc::sync_channel(super::super::HISTORY_CAPACITY);
        let (completions_tx, _completions_rx) = mpsc::sync_channel(super::super::HISTORY_CAPACITY);
        for name in ["current-a", "current-b", "current-c", "current-d"] {
            requests_tx
                .send(test_history_request(name))
                .expect("send test message");
        }
        for name in ["backfill-old", "backfill-new"] {
            let mut request = test_history_request(name);
            request.range = Some(HistoryRange {
                start_unix_nanos: 1,
                end_unix_nanos: 2,
            });
            requests_tx.send(request).expect("send test message");
        }
        drop(requests_tx);
        run_history_worker(
            Box::new(RecordingHistorySource {
                calls: StdArc::clone(&calls),
            }),
            &requests_rx,
            &completions_tx,
            &AtomicBool::new(false),
            &Arc::new(AtomicBool::new(false)),
        );
        assert_eq!(
            *calls.lock().expect("unpoisoned test lock"),
            [
                "current-a",
                "current-b",
                "current-c",
                "backfill-old",
                "current-d",
                "backfill-new"
            ]
        );
    }

    #[test]
    fn deferred_history_coalesces_ranges_and_full_request_supersedes_them() {
        let mut deferred = DeferredRequest::Range(HistoryRange {
            start_unix_nanos: 100,
            end_unix_nanos: 200,
        });
        merge_deferred_request(
            &mut deferred,
            Some(HistoryRange {
                start_unix_nanos: 50,
                end_unix_nanos: 150,
            }),
        );
        assert_eq!(
            deferred,
            DeferredRequest::Range(HistoryRange {
                start_unix_nanos: 50,
                end_unix_nanos: 200,
            })
        );

        merge_deferred_request(&mut deferred, None);
        assert_eq!(deferred, DeferredRequest::Full);
        merge_deferred_request(
            &mut deferred,
            Some(HistoryRange {
                start_unix_nanos: 0,
                end_unix_nanos: 300,
            }),
        );
        assert_eq!(deferred, DeferredRequest::Full);
    }

    #[test]
    fn viewport_history_prefetches_one_visible_span_before_the_left_edge() {
        let minute = 60_i64 * 1_000_000_000;
        let series = test_series("prefetch");
        let snapshot = crate::engine::SeriesSnapshot {
            series: series.clone(),
            provider_generation: ProviderGeneration(NonZeroU64::MIN),
            publication_generation: 1,
            price_scale: 2,
            quantity_scale: 0,
            forming: false,
            bars: vec![MarketBar {
                source_sequence: 1,
                exchange_timestamp_seconds: 520 * 60,
                exchange_timestamp_unix_nanos: 520 * minute,
                open: 100,
                high: 100,
                low: 100,
                close: 100,
                volume: 1,
            }]
            .into(),
        };
        let viewport = Viewport::try_new(500 * minute, 550 * minute).expect("viewport");

        assert_eq!(
            viewport_history_range(&series, &snapshot, viewport),
            Some(HistoryRange {
                start_unix_nanos: 450 * minute,
                end_unix_nanos: 520 * minute,
            })
        );

        let partial = crate::engine::SeriesSnapshot {
            bars: vec![MarketBar {
                source_sequence: 1,
                exchange_timestamp_seconds: 510 * 60,
                exchange_timestamp_unix_nanos: 510 * minute,
                open: 100,
                high: 100,
                low: 100,
                close: 100,
                volume: 1,
            }]
            .into(),
            ..snapshot
        };
        assert_eq!(
            viewport_history_range(&series, &partial, viewport),
            Some(HistoryRange {
                start_unix_nanos: 450 * minute,
                end_unix_nanos: 510 * minute,
            })
        );
    }

    #[test]
    fn inflight_viewport_coverage_suppresses_duplicates_and_trims_older_extension() {
        let inflight = HistoryRange {
            start_unix_nanos: 100,
            end_unix_nanos: 200,
        };
        assert_eq!(
            history_range_after_inflight(
                HistoryRange {
                    start_unix_nanos: 120,
                    end_unix_nanos: 180,
                },
                inflight,
            ),
            None
        );
        assert_eq!(
            history_range_after_inflight(
                HistoryRange {
                    start_unix_nanos: 50,
                    end_unix_nanos: 200,
                },
                inflight,
            ),
            Some(HistoryRange {
                start_unix_nanos: 50,
                end_unix_nanos: 100,
            })
        );
        let disjoint = HistoryRange {
            start_unix_nanos: 10,
            end_unix_nanos: 90,
        };
        assert_eq!(
            history_range_after_inflight(disjoint, inflight),
            Some(disjoint)
        );
    }

    #[test]
    fn confirmed_empty_history_suppresses_repeats_and_only_fetches_older_extension() {
        let empty = HistoryRange {
            start_unix_nanos: 100,
            end_unix_nanos: 200,
        };
        assert_eq!(history_range_after_confirmed_empty(empty, empty), None);
        assert_eq!(
            history_range_after_confirmed_empty(
                HistoryRange {
                    start_unix_nanos: 50,
                    end_unix_nanos: 200,
                },
                empty,
            ),
            Some(HistoryRange {
                start_unix_nanos: 50,
                end_unix_nanos: 100,
            })
        );

        let mut accumulated = empty;
        merge_confirmed_empty_range(
            &mut accumulated,
            HistoryRange {
                start_unix_nanos: 50,
                end_unix_nanos: 100,
            },
        );
        assert_eq!(
            accumulated,
            HistoryRange {
                start_unix_nanos: 50,
                end_unix_nanos: 200,
            }
        );
        assert_eq!(
            history_range_after_confirmed_empty(
                HistoryRange {
                    start_unix_nanos: 0,
                    end_unix_nanos: 200,
                },
                accumulated,
            ),
            Some(HistoryRange {
                start_unix_nanos: 0,
                end_unix_nanos: 50,
            })
        );
        assert_eq!(
            history_range_after_confirmed_empty(
                HistoryRange {
                    start_unix_nanos: 50,
                    end_unix_nanos: 250,
                },
                accumulated,
            ),
            Some(HistoryRange {
                start_unix_nanos: 200,
                end_unix_nanos: 250,
            })
        );
    }
}
