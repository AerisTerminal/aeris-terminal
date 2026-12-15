//! Single-owner in-process market runtime and provider workers.

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    num::{NonZeroU64, NonZeroUsize},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError},
    },
    thread,
    time::Duration,
};
use web_time::Instant;

use crate::engine::{
    ClientId, ConsumerId, ConsumerIdentity, ConsumerResourceClass, EngineError, GenerationId,
    InstrumentStreamKey, LeaseOwner, MarketDataLeaseId, MarketEngine, MarketEngineConfig,
    MarketStream, ProviderCapabilities as EngineProviderCapabilities, ProviderConfig,
    ProviderGeneration, ProviderHealth, ProviderRequest, SeriesSnapshot, SeriesTailOperation,
    StreamRequirements, Viewport, WorkspaceId,
};
use crate::{
    EngineFaultCode, FailureStage, ProviderCatalogRejected, ProviderCatalogRejectionReason,
    ProviderCatalogSymbol, ProviderConnectionState, ProviderInstrumentSearchResult,
    ProviderMarketScan, ProviderMarketScreen, ProviderPresentationDescriptor, ProviderState,
    ScanProviderMarkets, ScreenProviderMarkets, SearchProviderInstruments,
    SelectProviderInstrument, SeriesLoadState,
};
use crate::{
    MarketRuntimeEvent,
    study::{
        MAXIMUM_STUDY_DEPENDENCIES_PER_INSTANCE, MAXIMUM_STUDY_OUTPUTS_PER_INSTANCE,
        NativeStudyRegistration, StudyInstanceId, StudyMarketLeaseChangeKind, StudyOutputId,
        StudyRuntime, StudyRuntimeConfig,
    },
};
use aeris_contracts::InstallProviderInstrument;
use aeris_market_data::{
    AggressorSide, AggressorTradeVolumes, BarPeriod, BarSeriesKey, DepthSnapshot, MarketBar,
    MarketTrade, OrderBook, OrderBookApplyOutcome, OrderBookState as CanonicalOrderBookState,
    OrderLevelApplyOutcome, OrderLevelBook, OrderLevelEvent, OrderLevelInterruption,
    OrderLevelState, TopOfBookQuote, merge_live_candle,
};
use aeris_provider_spi::HistoryRange;

mod alerts;
pub mod descriptors;
pub use descriptors::{
    InstrumentDescriptor, InstrumentRequest, ResolvedSeries, SelectionOutcome, SelectionRequest,
};
mod error;
pub use error::{MarketServiceError, ProviderAuthError};
pub mod plugin;
mod provider_auth;
#[cfg(test)]
use crate::test_shims::providers;
mod quotes;
pub use quotes::{QuoteSourceKind, QuoteState};
mod trading_feed;
pub use trading_feed::TradingFeedLink;
pub use trading_feed::instrument_terms_from_install;
#[cfg(any(test, feature = "replay"))]
mod scripted_provider;
#[cfg(any(test, feature = "replay"))]
pub use scripted_provider::ScriptedQuoteProvider;
pub(crate) mod clock;
pub(crate) mod reconnect;
mod recording;
use alerts::PriceAlertRegistry;
pub use recording::{
    DEFAULT_RECORDING_CAPACITY_BYTES, MAXIMUM_RECORDED_INSTRUMENTS,
    MAXIMUM_RECORDING_CAPACITY_BYTES, MAXIMUM_RECORDING_REPLAYS, MINIMUM_RECORDING_CAPACITY_BYTES,
    MarketRecordingError, MarketRecordingFailure, MarketRecordingSession, MarketRecordingSettings,
    MarketRecordingStatus, MarketRecordingUsage, RECORDINGS_DIRECTORY, RecordedInstrument,
    RecordingReplayControl, RecordingReplayError, RecordingReplayId, RecordingReplayPlayback,
    RecordingReplaySpeed, RecordingReplayStatus,
};

pub const COMMAND_CAPACITY: usize = 64;
const HISTORY_CAPACITY: usize = 8;
pub const REALTIME_CAPACITY: usize = 16_384;
const REALTIME_DRAIN_BUDGET: usize = 1_024;
/// Bar updates a consumer may fall behind by before the oldest is dropped.
const CONSUMER_SERIES_QUEUE_CAPACITY: usize = 1_024;
/// Incremental tape updates a consumer may fall behind by before the whole
/// queue is replaced with one covering `Reset`, since dropping the oldest
/// append would open an undetectable hole in a strictly sequenced tape.
const CONSUMER_TAPE_UPDATE_CAPACITY: usize = 64;
const COORDINATOR_TICK: Duration = Duration::from_millis(16);
const HISTORY_RETRY_DELAY: Duration = Duration::from_secs(1);
/// After the bounded automatic retry budget is exhausted, keep the identical
/// ranged request in a failed cooldown like Flowsurface's `RequestHandler`.
const HISTORY_FAILED_RETRY_COOLDOWN: Duration = Duration::from_secs(30);
/// An exhausted covering request belongs to a series that has gone live-only
/// from the trade stream; it keeps one slow probe so a recovered provider
/// rejoins without restarting the fast retry budget.
const HISTORY_UNAVAILABLE_RETRY_DELAY: Duration = Duration::from_secs(300);
const HISTORY_CAPACITY_EXHAUSTED: &str = "provider history capacity is temporarily exhausted";
const MAXIMUM_HISTORY_RETRIES: u8 = 3;
const MAXIMUM_CONSUMERS: usize = 256;
const MAXIMUM_SERIES: usize = 64;
const MAXIMUM_DATA_LEASES: usize = MAXIMUM_SERIES + aeris_trading::market::MAXIMUM_QUOTE_INTEREST;
const MAXIMUM_STUDIES: usize = MAXIMUM_CONSUMERS * 16;
const MAXIMUM_STUDY_DEPENDENCIES: usize = MAXIMUM_STUDY_DEPENDENCIES_PER_INSTANCE;
const MAXIMUM_STUDY_OUTPUTS: usize = MAXIMUM_STUDY_OUTPUTS_PER_INSTANCE;
/// Upper bound for one provider history request. Retained chart history itself
/// is managed separately by the canonical working-window watermarks below.
const MAXIMUM_HISTORY_BARS_PER_REQUEST: usize = 8_192;
/// Canonical history compacts to this many bars after crossing the high watermark.
const HISTORY_SERIES_TARGET_BARS: usize = 12_288;
/// Hard runtime working-set watermark for one canonical series.
const HISTORY_SERIES_HIGH_WATERMARK: usize = 16_384;
/// Global canonical bar ceiling. Provider/live buffers are independently bounded.
const MAXIMUM_STORED_BARS: usize = MAXIMUM_SERIES * HISTORY_SERIES_HIGH_WATERMARK;
const MAXIMUM_STUDY_POINTS_PER_OUTPUT: usize = HISTORY_SERIES_HIGH_WATERMARK;
const MAXIMUM_STUDY_TOTAL_OUTPUT_POINTS: usize = MAXIMUM_STORED_BARS;
// Stateful formulas and sandboxed WASM studies may retain both a confirmed
// linear-memory snapshot (up to 64 MiB) and a pending forming-bar snapshot
// simultaneously. Bound one instance at 128 MiB (2x sandbox memory) and the
// runtime-wide total at 512 MiB so complex order-flow / multi-buffer strategies
// never trip an artificial host cap while keeping overall memory bounded.
const MAXIMUM_STUDY_STATE_BYTES_PER_INSTANCE: usize = 128 * 1024 * 1024;
const MAXIMUM_STUDY_TOTAL_STATE_BYTES: usize = 512 * 1024 * 1024;
/// First history page for a newly selected series, served in one provider round trip.
/// Charts open on their latest ~600 bars; the remaining 1,000 bars are indicator warm-up
/// (five periods of a 200-bar average), so studies are converged at the visible left edge
/// instead of filling in after a second viewport-driven fetch.
const INITIAL_HISTORY_BARS: usize = 1_600;
/// Initial history page for `TradeBuilt` (e.g. Rithmic) series, served in one warm
/// `HISTORY_PLANT` replay so the chart opens with deep multi-week history immediately
/// (~3 weeks on 5m, ~3 days on 1m, ~8 months on 1h) and caches the full window on disk.
const TRADE_BUILT_INITIAL_HISTORY_BARS: usize = 4_000;
const VIEWPORT_LIVE_TAIL_RESERVE: usize = 512;
const MAXIMUM_CATALOG_INSTRUMENTS: usize = 4_096;
const MAXIMUM_CATALOG_FIELD_BYTES: usize = 256;
const LIVE_BUFFER_CAPACITY: usize = 16_384;
const LIVE_HANDOFF_HISTORY_BARS: usize = VIEWPORT_LIVE_TAIL_RESERVE + 1;
pub const MAXIMUM_RECENT_LADDER_TRADES: usize = 65_536;
/// The provider-clock age past which a retained print leaves the tape and its per-price
/// aggressor volumes; together with `MAXIMUM_RECENT_LADDER_TRADES` it bounds the window
/// every order-book traded-volume column reads.
pub const RECENT_LADDER_TRADE_RETENTION_NANOS: i64 = 8 * 60 * 1_000_000_000;

type Reply<T> = SyncSender<Result<T, String>>;
pub(crate) type MarketOpResult<T = ()> = Result<T, String>;

/// Cloneable command boundary for the desktop-owned market coordinator.
#[derive(Clone)]
pub struct MarketService {
    commands: SyncSender<Command>,
    runtime: Arc<MarketRuntime>,
}

/// Releases instrument demand on drop without blocking the caller's thread.
/// The coordinator drains the bounded pending-release slot on its next turn.
pub struct QuoteSubscription {
    lease_id: MarketDataLeaseId,
    owner: LeaseOwner,
    key: InstrumentStreamKey,
    runtime: Arc<MarketRuntime>,
}

impl QuoteSubscription {
    #[must_use]
    pub const fn owner(&self) -> LeaseOwner {
        self.owner
    }

    #[must_use]
    pub fn latest(&self) -> Option<QuoteState> {
        self.runtime
            .quotes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .latest(&self.key)
    }
}

impl Drop for QuoteSubscription {
    fn drop(&mut self) {
        let mut releases = self
            .runtime
            .quote_releases
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // No more than maximum_data_leases distinct live guards can exist.
        assert!(
            releases.len() < MAXIMUM_DATA_LEASES,
            "quote release capacity exceeded"
        );
        releases.push(self.lease_id);
        drop(releases);
        let _ = self.runtime.shutdown_wake.try_send(Command::ProviderWake);
    }
}

/// Bounded coordinator-owned lifecycle and memory snapshot for authenticated diagnostics.
#[derive(Clone, Debug, PartialEq)]
pub struct MarketServiceStatus {
    pub connected_desktop_clients: usize,
    /// Calculation lane is isolated while a calculation abandoned at its deadline
    /// finishes, or permanently after the worker failed to start.
    pub study_execution_failed: bool,
    pub providers: Vec<ProviderState>,
    pub retained_series: usize,
    pub retained_bars: usize,
    pub approximate_series_bytes: usize,
    #[cfg(feature = "probe")]
    pub probe: ProbeStatus,
}

/// Read-only, bounded coordinator diagnostics compiled only for headless probes.
#[cfg(feature = "probe")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProbeStatus {
    pub provider_sessions: BTreeMap<String, u64>,
    pub stale_events: u64,
    pub stale_history: u64,
    pub maximum_queued_series_updates: usize,
    pub retry_attempts: Vec<ProbeRetry>,
}

#[cfg(feature = "probe")]
impl ProbeStatus {
    /// Successful session count observed for `provider_id`.
    #[must_use]
    pub fn sessions(&self, provider_id: &str) -> u64 {
        self.provider_sessions
            .get(provider_id)
            .copied()
            .unwrap_or(0)
    }
}

#[cfg(feature = "probe")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProbeRetry {
    pub attempt: u32,
    pub delay_ms: u64,
    pub failed_age_ms: u64,
    pub resumed_age_ms: Option<u64>,
}

struct MarketRuntime {
    shutdown: Arc<AtomicBool>,
    shutdown_wake: SyncSender<Command>,
    provider_presentations: Vec<ProviderPresentationDescriptor>,
    /// Stamp each provider gives its calendar bars, used to fold secondary series onto them.
    calendar_bar_stamps: BTreeMap<&'static str, calendar::CalendarBarStamp>,
    open_interest_sources: BTreeMap<&'static str, Arc<aeris_provider_spi::OpenInterestSource>>,
    open_interest_cache: Arc<Mutex<OpenInterestCache>>,
    liquidation_sources: BTreeMap<&'static str, Arc<aeris_provider_spi::LiquidationSource>>,
    liquidation_cache: Mutex<LiquidationCache>,
    provider_auth: provider_auth::ProviderAuthRegistry,
    broker_venue_runners: Mutex<broker_venue::BrokerVenueRunnerRegistry>,
    attached_broker_venues: Mutex<BTreeSet<(String, String)>>,
    active_provider_workers: Arc<Mutex<BTreeSet<String>>>,
    workers: Mutex<Option<Vec<thread::JoinHandle<()>>>>,
    quote_releases: Arc<Mutex<Vec<MarketDataLeaseId>>>,
    quotes: Arc<Mutex<quotes::QuoteBook>>,
    trading_feed: Arc<trading_feed::TradingFeedOutbox>,
    outbox: Arc<outbox::ConsumerOutbox>,
    recording: Arc<recording::MarketRecording>,
    recording_replays: Arc<recording::RecordingReplays>,
    #[cfg(target_family = "wasm")]
    web_coordinator_id: u64,
}

/// Bounded in-process TTL cache for provider open-interest series so multiple panes sharing an
/// instrument and timeframe reuse one fetch.
const OPEN_INTEREST_CACHE_CAPACITY: usize = 64;
const OPEN_INTEREST_CACHE_TTL: Duration = Duration::from_secs(30);

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct OpenInterestCacheKey {
    provider: String,
    instrument_id: String,
    period: aeris_market_data::BarPeriod,
}

#[derive(Default)]
struct OpenInterestCache {
    entries: BTreeMap<OpenInterestCacheKey, (Instant, Vec<aeris_provider_spi::OpenInterestSample>)>,
}

impl OpenInterestCache {
    fn get_any(
        &self,
        key: &OpenInterestCacheKey,
    ) -> Option<&[aeris_provider_spi::OpenInterestSample]> {
        self.entries.get(key).map(|(_, samples)| samples.as_slice())
    }

    fn get(
        &self,
        key: &OpenInterestCacheKey,
        now: Instant,
    ) -> Option<Vec<aeris_provider_spi::OpenInterestSample>> {
        let (fetched_at, samples) = self.entries.get(key)?;
        if now.saturating_duration_since(*fetched_at) <= OPEN_INTEREST_CACHE_TTL {
            Some(samples.clone())
        } else {
            None
        }
    }

    fn insert(
        &mut self,
        key: OpenInterestCacheKey,
        now: Instant,
        samples: Vec<aeris_provider_spi::OpenInterestSample>,
    ) {
        if self.entries.len() >= OPEN_INTEREST_CACHE_CAPACITY
            && !self.entries.contains_key(&key)
            && let Some(oldest_key) = self
                .entries
                .iter()
                .min_by_key(|(_, (fetched_at, _))| *fetched_at)
                .map(|(candidate, _)| candidate.clone())
        {
            self.entries.remove(&oldest_key);
        }
        self.entries.insert(key, (now, samples));
    }
}

struct MarketServiceProviders {
    presentations: Vec<ProviderPresentationDescriptor>,
    calendar_bar_stamps: BTreeMap<&'static str, calendar::CalendarBarStamp>,
    open_interest_sources: BTreeMap<&'static str, Arc<aeris_provider_spi::OpenInterestSource>>,
    liquidation_sources: BTreeMap<&'static str, Arc<aeris_provider_spi::LiquidationSource>>,
}

/// Bounded short-TTL cache for provider liquidation series so multiple panes sharing an
/// instrument and timeframe share one fetch while live WebSocket updates surface promptly.
const LIQUIDATION_CACHE_CAPACITY: usize = 64;
const LIQUIDATION_CACHE_TTL: Duration = Duration::from_secs(4);

#[derive(Default)]
struct LiquidationCache {
    entries: BTreeMap<OpenInterestCacheKey, (Instant, Vec<aeris_provider_spi::LiquidationSample>)>,
}

impl LiquidationCache {
    fn get(
        &self,
        key: &OpenInterestCacheKey,
        now: Instant,
    ) -> Option<Vec<aeris_provider_spi::LiquidationSample>> {
        let (fetched_at, samples) = self.entries.get(key)?;
        if now.saturating_duration_since(*fetched_at) <= LIQUIDATION_CACHE_TTL {
            Some(samples.clone())
        } else {
            None
        }
    }

    fn insert(
        &mut self,
        key: OpenInterestCacheKey,
        now: Instant,
        samples: Vec<aeris_provider_spi::LiquidationSample>,
    ) {
        if self.entries.len() >= LIQUIDATION_CACHE_CAPACITY
            && !self.entries.contains_key(&key)
            && let Some(oldest_key) = self
                .entries
                .iter()
                .min_by_key(|(_, (fetched_at, _))| *fetched_at)
                .map(|(candidate, _)| candidate.clone())
        {
            self.entries.remove(&oldest_key);
        }
        self.entries.insert(key, (now, samples));
    }
}

impl Drop for MarketRuntime {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        // A full queue already makes the coordinator runnable.
        let _ = self.shutdown_wake.try_send(Command::ProviderWake);
        self.trading_feed.wake();
        self.outbox.notify_attached();
    }
}

// 0 queued, 1 started, 2 cancelled. The start/cancel race has one winner.
struct RequestState(AtomicU8);
impl RequestState {
    fn start(&self) -> bool {
        self.0
            .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }
    fn cancel(&self) -> bool {
        self.0
            .compare_exchange(0, 2, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }
}

enum Command {
    Request(Box<Command>, Arc<RequestState>),
    /// Provider workers use this zero-payload control only to interrupt the
    /// coordinator's bounded idle wait after publishing an event. The actual
    /// provider event remains in its dedicated bounded lane and is drained at
    /// the top of the next coordinator iteration.
    ProviderWake,
    Status(Reply<MarketServiceStatus>),
    #[cfg(feature = "probe")]
    ProbeFailWebSocket(String, u8, Reply<()>),
    AvailableStreams(String, StreamRequirements, Reply<StreamRequirements>),
    Attach(ClientId, Reply<()>),
    Detach(ClientId, Reply<()>),
    Register(ConsumerIdentity, Reply<()>),
    Remove(ClientId, ConsumerId, Reply<()>),
    Viewport(ClientId, ConsumerId, GenerationId, Viewport, Reply<()>),
    ResourceClass(ClientId, ConsumerId, ConsumerResourceClass, Reply<()>),
    Streams(
        ClientId,
        ConsumerId,
        GenerationId,
        StreamRequirements,
        Reply<()>,
    ),
    Demand(
        ClientId,
        ConsumerId,
        GenerationId,
        BarSeriesKey,
        StreamRequirements,
        Reply<()>,
    ),
    SelectAndDemand(ClientId, SelectionRequest, Reply<()>),
    RegisterStudy(
        ClientId,
        ConsumerId,
        NativeStudyRegistration,
        Reply<StudyInstanceId>,
    ),
    ReinitializeStudy(
        ClientId,
        StudyInstanceId,
        NativeStudyRegistration,
        Reply<Vec<StudyInstanceId>>,
    ),
    RemoveStudy(ClientId, StudyInstanceId, Reply<Vec<StudyInstanceId>>),
    SetStudyChartContext(
        ClientId,
        ConsumerId,
        crate::study::StudyChartContext,
        Reply<Vec<StudyInstanceId>>,
    ),
    SearchProviderInstruments(ClientId, SearchProviderInstruments, Reply<()>),
    SelectProviderInstrument(ClientId, SelectProviderInstrument, Reply<()>),
    ScreenProviderMarkets(ClientId, ScreenProviderMarkets, Reply<()>),
    ScanProviderMarkets(ClientId, ScanProviderMarkets, Reply<()>),
    InstallProviderInstrument(InstallProviderInstrument, Reply<()>),
    ReplacePriceAlerts(
        ClientId,
        ConsumerId,
        Vec<crate::MarketPriceAlert>,
        Reply<()>,
    ),
    AcquireQuote(InstrumentStreamKey, Reply<MarketDataLeaseId>),
    SetTradingInterest(aeris_trading::market::QuoteInterest, Reply<()>),
    Drain(
        ClientId,
        ConsumerId,
        Reply<Option<crate::MarketConsumerEvent>>,
    ),
    DrainClient(
        ClientId,
        Vec<(ConsumerId, usize)>,
        Reply<Vec<(u64, crate::MarketConsumerEvent)>>,
    ),
    HistoryCachedPreview {
        series: BarSeriesKey,
        provider_generation: ProviderGeneration,
        snapshot: HistorySnapshot,
    },
    HistoryCompleted(
        BarSeriesKey,
        ProviderGeneration,
        Option<HistoryRange>,
        Result<HistorySnapshot, String>,
        history::tracker::HistoryTicket,
    ),
    HistoricalTradesCompleted {
        provider_id: String,
        instrument_id: String,
        entitlement_id: String,
        provider_generation: ProviderGeneration,
        trades: Vec<MarketTrade>,
    },
}

/// Cloneable no-payload wake edge shared with provider workers.
///
/// A full command queue already guarantees the coordinator is runnable, so a
/// dropped wake in that case cannot delay provider-event draining.
#[derive(Clone)]
pub struct ProviderCoordinatorWake {
    commands: SyncSender<Command>,
    slots: Arc<BTreeMap<&'static str, ProviderWakeSlot>>,
    pending: Arc<AtomicBool>,
    drain_cursor: Arc<std::sync::atomic::AtomicUsize>,
}

#[derive(Default)]
struct ProviderWakeSlot {
    overflow: AtomicU64,
    pending_overflow: AtomicU64,
    pending_failure: AtomicU64,
    catalog_overflow: AtomicBool,
}

impl ProviderCoordinatorWake {
    fn new(
        commands: SyncSender<Command>,
        provider_ids: impl IntoIterator<Item = &'static str>,
    ) -> Self {
        Self {
            commands,
            pending: Arc::new(AtomicBool::new(false)),
            slots: Arc::new(
                provider_ids
                    .into_iter()
                    .map(|id| (id, ProviderWakeSlot::default()))
                    .collect(),
            ),
            drain_cursor: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        }
    }

    /// Constructs a detached coordinator wake for unit tests outside `market_runtime`.
    #[must_use]
    pub fn for_tests() -> Self {
        Self::for_test_providers(["rithmic", "hyperliquid"])
    }

    /// Constructs a detached coordinator wake with one overflow slot per named provider, for
    /// unit tests outside `market_runtime` that observe a provider's reported overflow.
    #[must_use]
    pub fn for_test_providers(provider_ids: impl IntoIterator<Item = &'static str>) -> Self {
        let (commands, _receiver) = mpsc::sync_channel(1);
        Self::new(commands, provider_ids)
    }

    pub fn report_overflow(&self, provider: &str, generation: u64) {
        if let Some(slot) = self.slots.get(provider) {
            slot.overflow.fetch_max(generation, Ordering::AcqRel);
            slot.pending_overflow
                .fetch_max(generation, Ordering::AcqRel);
        }
        self.notify();
    }

    #[must_use]
    pub fn overflowed(&self, provider: &str, generation: u64) -> bool {
        generation != 0
            && self
                .slots
                .get(provider)
                .is_some_and(|slot| slot.overflow.load(Ordering::Acquire) >= generation)
    }

    #[cfg(test)]
    pub(crate) fn report_failure(&self, provider: &str, generation: u64) {
        if let Some(slot) = self.slots.get(provider) {
            slot.pending_failure.fetch_max(generation, Ordering::AcqRel);
        }
        self.notify();
    }

    pub fn notify(&self) {
        if self.pending.swap(true, Ordering::AcqRel) {
            return;
        }
        if self.commands.try_send(Command::ProviderWake).is_err() {
            self.pending.store(false, Ordering::Release);
        }
    }
}

/// Catalog responses must never block the session owner. Saturation rejects
/// outstanding catalog requests through a fixed out-of-band flag.
pub struct CatalogPublisher<T> {
    events: SyncSender<T>,
    provider: &'static str,
    wake: ProviderCoordinatorWake,
}
impl<T> CatalogPublisher<T> {
    #[must_use]
    pub fn new(
        events: SyncSender<T>,
        provider: &'static str,
        wake: ProviderCoordinatorWake,
    ) -> Self {
        Self {
            events,
            provider,
            wake,
        }
    }
    /// # Errors
    /// Returns the unsent event when the bounded catalog lane is full or disconnected.
    pub fn send(&self, event: T) -> Result<(), mpsc::SendError<T>> {
        match self.events.try_send(event) {
            Ok(()) => {
                self.wake.notify();
                Ok(())
            }
            Err(TrySendError::Full(event)) => {
                if let Some(slot) = self.wake.slots.get(self.provider) {
                    slot.catalog_overflow.store(true, Ordering::Release);
                }
                self.wake.notify();
                Err(mpsc::SendError(event))
            }
            Err(TrySendError::Disconnected(event)) => Err(mpsc::SendError(event)),
        }
    }
}

#[derive(Clone)]
pub struct HistoryRequest {
    pub(super) ticket: history::tracker::HistoryTicket,
    pub provider_generation: ProviderGeneration,
    pub series: BarSeriesKey,
    pub instrument: Option<InstallProviderInstrument>,
    pub maximum_bars: usize,
    pub range: Option<HistoryRange>,
    pub stop: Arc<AtomicBool>,
    /// Whether the history worker should enqueue a low-priority 1-tick
    /// historical trade backfill after this current-window bar load completes.
    pub backfill_trades: bool,
}

impl HistoryRequest {
    #[must_use]
    pub const fn req_window(&self) -> HistoryFetchWindow {
        HistoryFetchWindow {
            maximum_bars: self.maximum_bars,
            range: self.range,
        }
    }
}

#[cfg(test)]
fn fixture_history_ticket(series: &BarSeriesKey) -> history::tracker::HistoryTicket {
    use crate::engine::fence::{DemandTag, EpochSequence, ProviderTag};
    history::tracker::HistoryTicket {
        series: series.clone(),
        provider: EpochSequence::<ProviderTag>::default().next(),
        demand: EpochSequence::<DemandTag>::default().next(),
        lane: history::tracker::LaneKind::Current,
        seq: 1,
    }
}

/// A current (unranged) covering request that the provider answered
/// successfully with no bars, e.g. a closed market.
///
/// Repeating the identical request returns the identical nothing, and to
/// providers such as Rithmic that repetition is forbidden polling. The answer
/// is final for its provider generation except for one request justified by
/// new evidence: a live trade newer than the empty replay.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EmptyCurrentHistory {
    /// Covering requests are suppressed until a live trade after this
    /// provider replay boundary arrives.
    AwaitingLiveTrade { boundary_unix_nanos: i64 },
    /// The one trade-triggered covering request has been issued.
    LiveTradeRequested,
    /// The trade-triggered request was empty too; covering requests stay
    /// suppressed until the provider generation or the demanded series changes.
    Final,
}

impl EmptyCurrentHistory {
    const fn suppresses_current_requests(self) -> bool {
        matches!(self, Self::AwaitingLiveTrade { .. } | Self::Final)
    }
}

const HISTORY_UNAVAILABLE_LIVE_DETAIL: &str = "History unavailable; showing live bars";
const HISTORY_UNAVAILABLE_WAITING_DETAIL: &str = "History unavailable; waiting for live trades";
const EMPTY_CURRENT_HISTORY_DETAIL: &str =
    "No market history is available for this period yet; waiting for live trades";
const EMPTY_CURRENT_HISTORY_RETAINED_DETAIL: &str =
    "No current market history is available yet; showing retained history until live trades arrive";

pub(crate) use aeris_provider_spi::HistoryFetchWindow;

pub type HistorySnapshot = aeris_provider_spi::ProviderHistorySnapshot;

#[must_use]
pub fn history_instrument_from_install(
    installed: &InstallProviderInstrument,
) -> aeris_provider_spi::HistoryInstrument {
    descriptors::resolved_from_install(installed).to_history_instrument()
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProviderInstrumentDemand {
    pub instrument: InstallProviderInstrument,
    pub streams: StreamRequirements,
    pub display_depth: bool,
    /// Order levels are demanded and the instrument holds one of the
    /// provider's order-level subscriptions.
    pub order_levels: bool,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ProviderDemand {
    pub instruments: Vec<ProviderInstrumentDemand>,
    pub candle_series: Vec<(BarSeriesKey, StreamRequirements, InstallProviderInstrument)>,
    pub explicit_trade_ids: BTreeSet<String>,
    pub missing_catalog: bool,
    pub missing_series_catalog: bool,
}

impl ProviderDemand {
    fn has_immediate_instrument_demand(&self) -> bool {
        self.instruments.iter().any(|requested| {
            requested.streams.contains(MarketStream::Bars)
                || requested.streams.contains(MarketStream::Trades)
                || requested.streams.contains(MarketStream::Quotes)
                || requested.streams.contains(MarketStream::Depth)
                || requested.order_levels
        })
    }

    fn has_dirty_stream_demand(
        &self,
        candle_wire_interval: Option<CandleWireInterval>,
        allow_trade_fallback: bool,
    ) -> bool {
        let has_candle_series = self
            .candle_series
            .iter()
            .any(|(series, streams, instrument)| {
                u8::try_from(instrument.price_scale).is_ok()
                    && u8::try_from(instrument.quantity_scale).is_ok()
                    && (allow_trade_fallback
                        || candle_wire_interval
                            .is_none_or(|resolve| resolve(series.period).is_ok()))
                    && (streams.contains(MarketStream::Bars)
                        || streams.contains(MarketStream::Trades)
                        || streams.contains(MarketStream::Quotes)
                        || streams.contains(MarketStream::Depth))
            });
        if has_candle_series {
            return true;
        }
        self.instruments.iter().any(|requested| {
            u8::try_from(requested.instrument.price_scale).is_ok()
                && u8::try_from(requested.instrument.quantity_scale).is_ok()
                && (requested.streams.contains(MarketStream::Trades)
                    || requested.streams.contains(MarketStream::Quotes)
                    || requested.streams.contains(MarketStream::Depth))
        })
    }
}

#[derive(Default)]
struct ProviderControlState {
    accepted: Option<ProviderDemand>,
    pending: Option<ProviderDemand>,
    stop_pending: Option<ProviderGeneration>,
    engaged: bool,
    demand_dirty: bool,
    catalog_degraded: Option<ProviderGeneration>,
}

/// Everything one trade-built series needs to close its history/live seam.
#[derive(Clone, Copy)]
struct TradeHandoffSeed<'a> {
    price_scale: u8,
    quantity_scale: u8,
    /// Periods the provider closed, already installed as canonical history.
    bars: &'a [MarketBar],
    /// The period the provider caught open, held live rather than in history.
    forming: Option<FormingBar>,
    /// Every trade at or before this instant is already inside what the provider
    /// returned, so replaying it would count it twice.
    handoff_boundary_unix_nanos: Option<i64>,
}

pub(crate) use lifecycle::FormingBar;

struct DemandWaiter {
    consumer_id: ConsumerId,
    generation: GenerationId,
    started_at: Instant,
}

/// Bounded per-consumer outbox.
///
/// The series channel is a queue, not a slot, because bar identity is a strict
/// sequence: silently replacing a pending update loses a bar, and the consumer
/// reads the resulting gap as corruption it can only repair with a full
/// resnapshot. Every other channel stays latest-value, because a newer order
/// book, provider state, or catalog result fully supersedes the one before it.
#[derive(Clone, Default)]
struct ConsumerEvents {
    selection_outcomes: VecDeque<MarketRuntimeEvent>,
    catalog_ready: Option<MarketRuntimeEvent>,
    provider: Option<MarketRuntimeEvent>,
    series: VecDeque<MarketRuntimeEvent>,
    #[cfg(feature = "probe")]
    maximum_series_depth: usize,
    /// Set when the series queue could not hold one more distinct bar. The
    /// coordinator resolves it by replacing the whole queue with a covering
    /// snapshot, because dropping the oldest update opens a sequence gap the
    /// consumer can only read as corruption.
    series_overflowed: bool,
    series_state: Option<MarketRuntimeEvent>,
    demand_error: Option<MarketRuntimeEvent>,
    /// Latest immutable snapshot per study output. A newer generation fully
    /// supersedes an older queued image for the same output.
    study_outputs: BTreeMap<StudyOutputId, MarketRuntimeEvent>,
    study_invalidated: Option<MarketRuntimeEvent>,
    /// Removal is infrequent and subtree-sized. Consecutive removals are merged
    /// into one bounded event before reaching presentation.
    study_removed: Option<MarketRuntimeEvent>,
    /// Latest committed per-bar style overlay per study instance.
    study_style_overlays: BTreeMap<StudyInstanceId, MarketRuntimeEvent>,
    /// Bounded compact scene deltas coalesced per study instance.
    study_scene_deltas: BTreeMap<StudyInstanceId, MarketRuntimeEvent>,
    /// Bounded FIFO of committed study alerts awaiting host delivery.
    study_alerts: VecDeque<MarketRuntimeEvent>,
    order_book: Option<MarketRuntimeEvent>,
    /// The consumer's incremental tape stream. A `Reset` always covers
    /// everything queued before it, so overflow replaces the queue with one
    /// covering reset instead of dropping an append.
    tape_updates: VecDeque<MarketRuntimeEvent>,
    /// Continuity cursor of the incremental tape stream queued for this
    /// consumer; a new selection, provider session or prefix rewrite starts a
    /// new stream with a `Reset`.
    tape_cursor: Option<TapeStreamCursor>,
    price_alerts: VecDeque<MarketRuntimeEvent>,
    /// Latest interactive search answer per provider, so a picker searching
    /// several providers at once receives every provider's answer. Keys are
    /// fenced provider identities, bounded by the registered providers.
    catalog_search: BTreeMap<String, MarketRuntimeEvent>,
    catalog_selection: Option<MarketRuntimeEvent>,
    /// Startup re-resolution runs beside interactive picker commands on the same
    /// consumer; a shared slot let a picker result silently replace it.
    startup_catalog_search: Option<MarketRuntimeEvent>,
    startup_catalog_selection: Option<MarketRuntimeEvent>,
    catalog_screen: Option<MarketRuntimeEvent>,
    /// Newest scan publication or rejection; each replaces the previous one.
    catalog_scan: Option<MarketRuntimeEvent>,
}

/// Identity of one consumer's incremental tape stream plus the newest
/// ingestion ordinal queued on it. Any field change restarts the stream.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct TapeStreamCursor {
    generation: GenerationId,
    provider_generation: u64,
    rewrite_generation: u64,
    through_ordinal: u64,
}

mod bar_alignment;
mod lifecycle;
mod order_book;
mod trade_sweeps;
use lifecycle::TradeModel;
use order_book::{OrderLevelSubscription, ProviderOrderBook};
pub(crate) mod provider_event;
pub(crate) mod provider_session;
mod realtime;
mod watchdog;
#[cfg(test)]
use provider_event::WireProviderEvent;
use provider_event::{
    ProviderDisconnect, ProviderEpochRegistry, ProviderEvent, ProviderEventKind, ProviderTradeBatch,
};

/// A live bar that neither continues the published tail nor revises it in place
/// cannot be appended, so the whole series is republished instead.
pub trait HistorySource: Send + 'static {
    /// # Errors
    /// Returns a provider-supplied error detail when historical bars cannot be loaded.
    fn fetch(&mut self, request: &HistoryRequest) -> Result<HistorySnapshot, String>;

    /// Optional fast local-cache preview snapshot returned before the network
    /// `fetch()` runs so the chart can paint cached bars on Frame 1 (<50 ms).
    fn cached_snapshot(&mut self, _request: &HistoryRequest) -> Option<HistorySnapshot> {
        None
    }

    /// Optional historical trade backfill executed on the history worker after
    /// current chart bars load, reusing the warm history transport so footprints
    /// populate immediately without extra logins.
    fn fetch_historical_trades(
        &mut self,
        _series: &BarSeriesKey,
        _provider_generation: u64,
        _instrument: &InstallProviderInstrument,
        _stop: &Arc<AtomicBool>,
    ) -> Vec<MarketTrade> {
        Vec::new()
    }

    /// Optional progressive chunked historical trade backfill (newest-bars-first).
    /// Returning `false` from `on_chunk` cancels remaining older chunks.
    fn fetch_historical_trades_chunked(
        &mut self,
        series: &BarSeriesKey,
        provider_generation: u64,
        instrument: &InstallProviderInstrument,
        stop: &Arc<AtomicBool>,
        on_chunk: &mut dyn FnMut(Vec<MarketTrade>) -> bool,
    ) {
        let trades = self.fetch_historical_trades(series, provider_generation, instrument, stop);
        if !trades.is_empty() {
            // There is no following chunk to cancel in the single-batch fallback.
            on_chunk(trades);
        }
    }

    /// Periodic idle hook invoked on the history worker thread while waiting
    /// for the next request so stateful transports can release idle sessions.
    fn on_idle(&mut self) {}
}

/// How the coordinator flushes queued demand updates for a provider.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DemandFlushPolicy {
    Pending,
    Dirty,
    SessionManaged,
}

#[derive(Clone, Copy)]
pub struct ProviderDescriptor {
    pub id: &'static str,
    pub presentation: ProviderPresentation,
    pub login_schema: Option<&'static descriptors::LoginSchema>,
    pub capabilities: ProviderCapabilities,
    pub demand_flush: DemandFlushPolicy,
}

/// User-facing metadata; never used to decide market-session behavior.
type ProviderPresentation = &'static ProviderPresentationDescriptor;
type CandleWireInterval = fn(BarPeriod) -> Result<String, String>;

/// Provider-owned market behavior consumed by the generic coordinator.
#[derive(Clone, Copy)]
pub struct ProviderCapabilities {
    pub account_id: &'static str,
    pub engine: EngineProviderCapabilities,
    pub always_open: bool,
    pub concurrency: ConcurrencyLimits,
    pub depth: Option<DepthCapabilities>,
    pub quotes: Option<QuoteCapability>,
    pub reconnect: reconnect::ReconnectPolicy,
    pub history: ProviderHistoryCapabilities,
    pub recovery_policy: ProviderRecoveryPolicy,
    pub alert_demand_update: AlertDemandUpdate,
    pub live_model: LiveModel,
    /// Timestamp convention of the provider's session, week and month bars,
    /// which trade-built bars must reproduce to stay one bar per period.
    pub calendar_bar_stamp: calendar::CalendarBarStamp,
    pub overflow_recovery_detail: &'static str,
    pub candle_admission: CandleAdmission,
    pub candle_correction_detail: &'static str,
    pub candle_wire_interval: Option<CandleWireInterval>,
    pub candle_demand_policy: CandleDemandPolicy,
    pub trade_demand_policy: TradeDemandPolicy,
    pub instrument_missing_detail: &'static str,
    pub catalog_session_binding: CatalogSessionBinding,
    /// Instruments that may hold an order-level subscription at once. Each
    /// canonical order-level book holds at most `MAXIMUM_ORDER_LEVEL_ORDERS`.
    pub maximum_order_level_instruments: usize,
    /// Whether a live series silent while its calendar is open is recovered.
    /// A source whose silence is chosen (a paused replay) never recovers for it.
    pub recovers_silence: bool,
}

/// Which provider session a resolved catalog instrument belongs to.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CatalogSessionBinding {
    /// The metadata is valid only for the session that resolved it, so a
    /// resolution from a retired session is rejected as stale.
    ResolvingSession,
    /// The metadata does not depend on the transport session. The adapter
    /// stamps the session it last saw, which a concurrent selection may have
    /// replaced before the resolution installs; it joins the current session.
    CurrentSession,
}

#[derive(Clone, Copy)]
pub struct ConcurrencyLimits {
    pub maximum_sessions: u8,
}

#[derive(Clone, Copy)]
pub struct DepthCapabilities;

/// Runtime dispatch and supported periods; the adapter's historical dataset
/// limits remain in `aeris_provider_history::HistoryCapabilities`.
#[derive(Clone, Copy)]
pub struct ProviderHistoryCapabilities {
    /// Name of the dedicated history worker thread.
    pub worker: &'static str,
    pub supported_period: fn(BarPeriod) -> Result<(), String>,
}

#[derive(Clone, Copy)]
pub enum QuoteCapability {
    DedicatedTopOfBook,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LiveModel {
    TradeBuilt,
    ProviderCandles,
}

/// Shared runtime-owned state that provider runtime starters attach to.
struct ProviderStartContext {
    recording_replays: Arc<recording::RecordingReplays>,
}

/// Opaque handle passed to a provider plugin's starter closure.
pub struct ProviderStartHandle<'a> {
    completions: &'a SyncSender<Command>,
    wake: ProviderCoordinatorWake,
    engine: &'a MarketEngine,
    active_workers: &'a Arc<Mutex<BTreeSet<String>>>,
    context: &'a ProviderStartContext,
}

impl ProviderStartHandle<'_> {
    /// Starts the bounded history worker for `spec` and returns the initialized handle.
    ///
    /// # Errors
    /// Returns an error when the history source is missing or the worker thread cannot spawn.
    pub fn start_history_runtime(
        &self,
        spec: ProviderRuntimeSpec,
    ) -> Result<StartedProviderRuntime, String> {
        ProviderRuntimeRegistry::start_history_runtime(spec, self.completions, self.active_workers)
    }

    /// Starts a browser-cooperative async history worker on `wasm32` using `fetch`.
    #[cfg(target_family = "wasm")]
    pub fn start_web_history_runtime<F, Fut>(&self, fetch: F) -> StartedProviderRuntime
    where
        F: Fn(HistoryRequest) -> Fut + 'static,
        Fut: std::future::Future<Output = MarketOpResult<HistorySnapshot>> + 'static,
    {
        let cancellation = Arc::new(AtomicBool::new(false));
        let lifecycle = Arc::new(ProviderRuntimeLifecycle::default());
        let (history_tx, history_rx) = mpsc::sync_channel::<HistoryRequest>(HISTORY_CAPACITY);
        let completions = self.completions.clone();
        let cancel = Arc::clone(&cancellation);
        wasm_bindgen_futures::spawn_local(async move {
            while !cancel.load(Ordering::Acquire) {
                let mut processed = false;
                while let Ok(request) = history_rx.try_recv() {
                    processed = true;
                    if cancel.load(Ordering::Acquire) {
                        return;
                    }
                    let result = if request.stop.load(Ordering::Acquire) {
                        Err("history request cancelled before fetch".to_string())
                    } else {
                        fetch(request.clone()).await
                    };
                    let completion = Command::HistoryCompleted(
                        request.series,
                        request.provider_generation,
                        request.range,
                        result,
                        request.ticket,
                    );
                    if completions.try_send(completion).is_err() {
                        aeris_observability::diagnostic!(
                            "Aeris web history completion channel unavailable"
                        );
                    }
                }
                if !processed {
                    aeris_platform_runtime::sleep_ms(20).await;
                }
            }
        });
        StartedProviderRuntime {
            history: history_tx,
            cancellation,
            lifecycle,
            workers: Vec::new(),
        }
    }

    #[must_use]
    pub fn wake(&self) -> ProviderCoordinatorWake {
        self.wake.clone()
    }

    /// Returns the configured initial reconnect delay for `provider_id`.
    ///
    /// # Errors
    /// Returns an error when `provider_id` is not registered in the engine.
    pub fn configured_reconnect_delay(&self, provider_id: &str) -> Result<Duration, String> {
        configured_reconnect_delay(self.engine, provider_id)
    }

    #[must_use]
    pub fn active_workers(&self) -> Arc<Mutex<BTreeSet<String>>> {
        Arc::clone(self.active_workers)
    }

    pub(in crate::market_service) fn recording_replays(&self) -> &Arc<recording::RecordingReplays> {
        &self.context.recording_replays
    }
}

pub type ProviderRuntimeStarter = Box<
    dyn FnOnce(
            ProviderRuntimeSpec,
            &ProviderStartHandle<'_>,
        ) -> Result<ProviderRuntimeRecord, String>
        + Send,
>;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProviderRecoveryPolicy {
    CoordinatorReissuesDemand,
    WorkerReconcilesDemand,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AlertDemandUpdate {
    Immediate,
    MarkDirty,
}

/// When a current-generation candle may enter the live series.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CandleAdmission {
    CurrentGeneration,
    Connected,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CandleDemandPolicy {
    SessionManaged,
    ReconcileAfterSelection,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TradeDemandPolicy {
    Immediate,
    SessionManaged,
}

/// Local recordings replayed as their own source; never searched or listed
/// as a connection, and opened only from the market recording list.
const RECORDING_REPLAY_PRESENTATION: ProviderPresentationDescriptor =
    ProviderPresentationDescriptor {
        id: recording::REPLAY_PROVIDER_ID,
        display_name: "Recording replay",
        chart_interval_labels: &[
            "1s", "5s", "10s", "15s", "30s", "1m", "3m", "5m", "15m", "30m", "1h", "2h", "4h",
        ],
        daily_bars: crate::ProviderDailyBarCadence::FixedDay,
        search_hint: "",
        logo_key: "",
        broker_venue_id: None,
        attribution: None,
        catalog_symbol: ProviderCatalogSymbol::ProviderSymbol,
        selection_entitlement_id: recording::REPLAY_ENTITLEMENT_ID,
        catalog_refresh_on_startup: false,
        ready_label_suffix: "",
        feed_level: crate::ProviderFeedLevel::PriceLevels,
        search_categories_available: false,
        market_screen_available: false,
        market_scan_available: false,
        trades_available: true,
        connection_kind: crate::ProviderConnectionKind::Local,
    };

const RECORDING_REPLAY_DESCRIPTOR: ProviderDescriptor = ProviderDescriptor {
    id: recording::REPLAY_PROVIDER_ID,
    presentation: &RECORDING_REPLAY_PRESENTATION,
    login_schema: None,
    capabilities: ProviderCapabilities {
        account_id: recording::REPLAY_ENTITLEMENT_ID,
        engine: EngineProviderCapabilities {
            historical_bars: true,
            realtime_bars: true,
            streams: StreamRequirements::BARS
                .with(MarketStream::Trades)
                .with(MarketStream::Quotes)
                .with(MarketStream::Depth),
        },
        // Replays run on their own clock, so the venue's wall-clock calendar
        // never closes one.
        always_open: true,
        concurrency: ConcurrencyLimits {
            maximum_sessions: 1,
        },
        depth: Some(DepthCapabilities),
        quotes: Some(QuoteCapability::DedicatedTopOfBook),
        reconnect: reconnect::ReconnectPolicy::hyperliquid(),
        history: ProviderHistoryCapabilities {
            worker: recording::REPLAY_HISTORY_WORKER_NAME,
            supported_period: recording_replay_supported_period,
        },
        recovery_policy: ProviderRecoveryPolicy::WorkerReconcilesDemand,
        alert_demand_update: AlertDemandUpdate::MarkDirty,
        live_model: LiveModel::TradeBuilt,
        calendar_bar_stamp: calendar::CalendarBarStamp::TradingDateMidnightUtc,
        overflow_recovery_detail: "Local market event queue overflow; repairing continuity",
        candle_admission: CandleAdmission::CurrentGeneration,
        candle_correction_detail: "Recording replay serves no provider candles",
        candle_wire_interval: None,
        candle_demand_policy: CandleDemandPolicy::SessionManaged,
        trade_demand_policy: TradeDemandPolicy::SessionManaged,
        instrument_missing_detail: "Recording replay is closed",
        catalog_session_binding: CatalogSessionBinding::CurrentSession,
        maximum_order_level_instruments: 0,
        recovers_silence: false,
    },
    demand_flush: DemandFlushPolicy::SessionManaged,
};

/// Returns the local recording-replay provider descriptor for composition roots.
#[must_use]
pub const fn recording_replay_descriptor() -> ProviderDescriptor {
    RECORDING_REPLAY_DESCRIPTOR
}

/// Whether a provider identity is the local recording replay source. Its
/// instruments never trade, and surfaces never persist or default to them.
#[must_use]
pub fn is_recording_replay_provider(provider_id: &str) -> bool {
    provider_id == RECORDING_REPLAY_DESCRIPTOR.id
}

#[cfg(any(test, feature = "replay"))]
const TEST_CANDLE_PRESENTATION: ProviderPresentationDescriptor = ProviderPresentationDescriptor {
    id: "hyperliquid",
    display_name: "Hyperliquid",
    chart_interval_labels: &[
        "1m", "3m", "5m", "15m", "30m", "1h", "2h", "4h", "8h", "12h", "1D", "3D", "1W", "1M",
    ],
    daily_bars: crate::ProviderDailyBarCadence::FixedDay,
    search_hint: "Search Hyperliquid markets",
    logo_key: "hyperliquid",
    broker_venue_id: None,
    attribution: None,
    catalog_symbol: ProviderCatalogSymbol::ProviderSymbol,
    selection_entitlement_id: "hyperliquid-public",
    catalog_refresh_on_startup: true,
    ready_label_suffix: "",
    feed_level: crate::ProviderFeedLevel::PriceLevels,
    search_categories_available: false,
    market_screen_available: true,
    market_scan_available: true,
    trades_available: true,
    connection_kind: crate::ProviderConnectionKind::Public,
};

#[cfg(any(test, feature = "replay"))]
fn test_candle_wire_interval(period: BarPeriod) -> Result<String, String> {
    match period {
        BarPeriod::Time { seconds: 60 } => Ok("1m".into()),
        BarPeriod::Time { seconds: 180 } => Ok("3m".into()),
        BarPeriod::Time { seconds: 300 } => Ok("5m".into()),
        BarPeriod::Time { seconds: 900 } => Ok("15m".into()),
        BarPeriod::Time { seconds: 1_800 } => Ok("30m".into()),
        BarPeriod::Time { seconds: 3_600 } => Ok("1h".into()),
        BarPeriod::Time { seconds: 7_200 } => Ok("2h".into()),
        BarPeriod::Time { seconds: 14_400 } => Ok("4h".into()),
        BarPeriod::Time { seconds: 28_800 } => Ok("8h".into()),
        BarPeriod::Time { seconds: 43_200 } => Ok("12h".into()),
        BarPeriod::Time { seconds: 86_400 } | BarPeriod::Session { days: 1 } => Ok("1d".into()),
        BarPeriod::Time { seconds: 259_200 } => Ok("3d".into()),
        BarPeriod::Week { weeks: 1 } => Ok("1w".into()),
        BarPeriod::Month { months: 1 } => Ok("1M".into()),
        _ => Err(format!("unsupported test candle period: {period:?}")),
    }
}

#[cfg(any(test, feature = "replay"))]
pub(super) const TEST_CANDLE_DESCRIPTOR: ProviderDescriptor = ProviderDescriptor {
    id: "hyperliquid",
    presentation: &TEST_CANDLE_PRESENTATION,
    login_schema: None,
    capabilities: ProviderCapabilities {
        account_id: "hyperliquid-public",
        engine: EngineProviderCapabilities {
            historical_bars: true,
            realtime_bars: true,
            streams: StreamRequirements::BARS
                .with(MarketStream::Trades)
                .with(MarketStream::Quotes)
                .with(MarketStream::Depth),
        },
        always_open: true,
        concurrency: ConcurrencyLimits {
            maximum_sessions: 1,
        },
        depth: Some(DepthCapabilities),
        quotes: Some(QuoteCapability::DedicatedTopOfBook),
        reconnect: reconnect::ReconnectPolicy::hyperliquid(),
        history: ProviderHistoryCapabilities {
            worker: "aeris-test-candle-history",
            supported_period: |period| test_candle_wire_interval(period).map(|_| ()),
        },
        recovery_policy: ProviderRecoveryPolicy::WorkerReconcilesDemand,
        alert_demand_update: AlertDemandUpdate::MarkDirty,
        live_model: LiveModel::ProviderCandles,
        calendar_bar_stamp: calendar::CalendarBarStamp::TradingDateMidnightUtc,
        overflow_recovery_detail: "Local market event queue overflow; repairing continuity",
        candle_admission: CandleAdmission::Connected,
        candle_correction_detail: "Provider candle correction requires covering history",
        candle_wire_interval: Some(test_candle_wire_interval),
        candle_demand_policy: CandleDemandPolicy::ReconcileAfterSelection,
        trade_demand_policy: TradeDemandPolicy::SessionManaged,
        instrument_missing_detail: "Test candle instrument is not installed",
        catalog_session_binding: CatalogSessionBinding::CurrentSession,
        maximum_order_level_instruments: 0,
        recovers_silence: true,
    },
    demand_flush: DemandFlushPolicy::Dirty,
};

#[cfg(test)]
pub(super) const TEST_TRADE_BUILT_ACCOUNT_ID: &str = "rithmic-test";

#[cfg(test)]
pub(super) const RITHMIC_PRESENTATION: ProviderPresentationDescriptor =
    ProviderPresentationDescriptor {
        id: "rithmic",
        display_name: "Rithmic",
        chart_interval_labels: &[
            "1s", "5s", "10s", "15s", "30s", "1m", "3m", "5m", "15m", "30m", "1h", "2h", "4h",
            "8h", "12h", "1D", "1W", "1M",
        ],
        daily_bars: crate::ProviderDailyBarCadence::TradingSession,
        search_hint: "Search Rithmic symbols",
        logo_key: "rithmic",
        broker_venue_id: Some(aeris_trading::venue::BROKER_VENUE_ID),
        attribution: None,
        catalog_symbol: ProviderCatalogSymbol::ProviderSymbol,
        selection_entitlement_id: TEST_TRADE_BUILT_ACCOUNT_ID,
        catalog_refresh_on_startup: false,
        ready_label_suffix: "",
        feed_level: crate::ProviderFeedLevel::OrderLevels,
        search_categories_available: false,
        market_screen_available: false,
        market_scan_available: false,
        trades_available: true,
        connection_kind: crate::ProviderConnectionKind::Credentials,
    };

#[cfg(test)]
const TEST_LOGIN_SCHEMA: descriptors::LoginSchema = descriptors::LoginSchema {
    fields: &[
        descriptors::LoginField {
            id: "server",
            kind: descriptors::LoginFieldKind::Server,
            secret: false,
        },
        descriptors::LoginField {
            id: "system",
            kind: descriptors::LoginFieldKind::System,
            secret: false,
        },
        descriptors::LoginField {
            id: "user",
            kind: descriptors::LoginFieldKind::UserId,
            secret: false,
        },
        descriptors::LoginField {
            id: "password",
            kind: descriptors::LoginFieldKind::Password,
            secret: true,
        },
    ],
    discover_servers: true,
    default_system: None,
    helper_hint: None,
};

#[cfg(test)]
fn test_trade_built_supported_period(period: BarPeriod) -> Result<(), String> {
    match period {
        BarPeriod::Time {
            seconds:
                1 | 5 | 10 | 15 | 30 | 60 | 180 | 300 | 900 | 1_800 | 3_600 | 7_200 | 14_400 | 28_800
                | 43_200,
        }
        | BarPeriod::Session { days: 1 }
        | BarPeriod::Week { weeks: 1 }
        | BarPeriod::Month { months: 1 } => Ok(()),
        _ => Err(format!("unsupported test period: {period:?}")),
    }
}

#[cfg(test)]
pub(super) const TEST_TRADE_BUILT_DESCRIPTOR: ProviderDescriptor = ProviderDescriptor {
    id: "rithmic",
    presentation: &RITHMIC_PRESENTATION,
    login_schema: Some(&TEST_LOGIN_SCHEMA),
    capabilities: ProviderCapabilities {
        account_id: TEST_TRADE_BUILT_ACCOUNT_ID,
        engine: EngineProviderCapabilities {
            historical_bars: true,
            realtime_bars: true,
            streams: StreamRequirements::BARS
                .with(MarketStream::Trades)
                .with(MarketStream::Quotes)
                .with(MarketStream::Depth)
                .with(MarketStream::OrderLevels),
        },
        always_open: false,
        concurrency: ConcurrencyLimits {
            maximum_sessions: 1,
        },
        depth: Some(DepthCapabilities),
        quotes: Some(QuoteCapability::DedicatedTopOfBook),
        reconnect: reconnect::ReconnectPolicy::rithmic_recovery(),
        history: ProviderHistoryCapabilities {
            worker: "aeris-test-trade-history",
            supported_period: test_trade_built_supported_period,
        },
        recovery_policy: ProviderRecoveryPolicy::CoordinatorReissuesDemand,
        alert_demand_update: AlertDemandUpdate::Immediate,
        live_model: LiveModel::TradeBuilt,
        calendar_bar_stamp: calendar::CalendarBarStamp::SessionOpen,
        overflow_recovery_detail: "Local market event queue overflow; repairing continuity",
        candle_admission: CandleAdmission::CurrentGeneration,
        candle_correction_detail: "Provider candle correction requires covering history",
        candle_wire_interval: None,
        candle_demand_policy: CandleDemandPolicy::SessionManaged,
        trade_demand_policy: TradeDemandPolicy::Immediate,
        instrument_missing_detail: "Test trade-built instrument is not installed",
        catalog_session_binding: CatalogSessionBinding::ResolvingSession,
        maximum_order_level_instruments: 8,
        recovers_silence: true,
    },
    demand_flush: DemandFlushPolicy::Pending,
};

#[cfg(test)]
pub(super) const HYPERLIQUID_DESCRIPTOR: ProviderDescriptor = TEST_CANDLE_DESCRIPTOR;

#[cfg(test)]
pub(super) const RITHMIC_DESCRIPTOR: ProviderDescriptor = TEST_TRADE_BUILT_DESCRIPTOR;

#[cfg(test)]
const BUILT_IN_PROVIDER_DESCRIPTORS: &[ProviderDescriptor] = &[
    TEST_TRADE_BUILT_DESCRIPTOR,
    TEST_CANDLE_DESCRIPTOR,
    RECORDING_REPLAY_DESCRIPTOR,
];

#[cfg(test)]
pub(crate) fn test_built_in_provider_presentations() -> &'static [ProviderPresentationDescriptor] {
    static PRESENTATIONS: std::sync::OnceLock<Vec<ProviderPresentationDescriptor>> =
        std::sync::OnceLock::new();
    PRESENTATIONS
        .get_or_init(|| {
            BUILT_IN_PROVIDER_DESCRIPTORS
                .iter()
                .map(|descriptor| *descriptor.presentation)
                .collect()
        })
        .as_slice()
}

#[cfg(test)]
pub(super) fn published_provider_descriptors() -> &'static [descriptors::ProviderDescriptor] {
    static DESCRIPTORS: std::sync::OnceLock<Vec<descriptors::ProviderDescriptor>> =
        std::sync::OnceLock::new();
    DESCRIPTORS
        .get_or_init(|| {
            BUILT_IN_PROVIDER_DESCRIPTORS
                .iter()
                .map(descriptors::ProviderDescriptor::from_registration)
                .collect()
        })
        .as_slice()
}

/// Replays build fixed-period bars from recorded trades; calendar periods
/// would need the recorded venue's sessions at the replay clock.
fn recording_replay_supported_period(period: BarPeriod) -> Result<(), String> {
    match period {
        BarPeriod::Time { seconds } if seconds > 0 => Ok(()),
        _ => Err("Recording replay serves time-based bars only".to_string()),
    }
}

pub struct ProviderRuntimeSpec {
    pub descriptor: ProviderDescriptor,
    pub(super) history: Option<Box<dyn HistorySource>>,
    pub(super) open_interest: Option<Arc<aeris_provider_spi::OpenInterestSource>>,
    pub(super) liquidations: Option<Arc<aeris_provider_spi::LiquidationSource>>,
    pub(super) liquidation_breakdown: Option<Arc<aeris_provider_spi::LiquidationBreakdownSnapshot>>,
    pub realtime_enabled: bool,
    pub(super) starter: ProviderRuntimeStarter,
}

impl ProviderRuntimeSpec {
    /// Creates a provider runtime registration for [`MarketServiceBuilder::register_provider`].
    #[must_use]
    pub fn new(
        descriptor: ProviderDescriptor,
        history: Option<Box<dyn HistorySource>>,
        realtime_enabled: bool,
        starter: ProviderRuntimeStarter,
    ) -> Self {
        Self {
            descriptor,
            history,
            open_interest: None,
            liquidations: None,
            liquidation_breakdown: None,
            realtime_enabled,
            starter,
        }
    }

    /// Registers an optional provider-neutral open-interest fetcher for this provider.
    #[must_use]
    pub fn with_open_interest(
        mut self,
        source: Arc<aeris_provider_spi::OpenInterestSource>,
    ) -> Self {
        self.open_interest = Some(source);
        self
    }

    /// Registers an optional provider-neutral liquidation fetcher for this provider.
    #[must_use]
    pub fn with_liquidations(mut self, source: Arc<aeris_provider_spi::LiquidationSource>) -> Self {
        self.liquidations = Some(source);
        self
    }

    /// Registers an optional non-blocking venue liquidation breakdown snapshot reader for studies.
    #[must_use]
    pub fn with_liquidation_breakdown(
        mut self,
        snapshot: Arc<aeris_provider_spi::LiquidationBreakdownSnapshot>,
    ) -> Self {
        self.liquidation_breakdown = Some(snapshot);
        self
    }

    /// The replay starter supplies its own history source from the recordings.
    pub(super) fn recording_replay() -> Self {
        Self {
            descriptor: RECORDING_REPLAY_DESCRIPTOR,
            history: None,
            open_interest: None,
            liquidations: None,
            liquidation_breakdown: None,
            realtime_enabled: true,
            starter: Box::new(recording::start_replay_runtime),
        }
    }
}

#[derive(Default)]
pub struct ProviderRuntimeLifecycle {
    generation: AtomicU64,
    reconnecting: AtomicBool,
    transport_rtt_nanos: AtomicU64,
    terminal_failure: Mutex<Option<String>>,
    history_backfill_preempt: Arc<AtomicBool>,
}

impl ProviderRuntimeLifecycle {
    pub(super) fn preempt_history_backfill(&self) {
        self.history_backfill_preempt.store(true, Ordering::Release);
    }

    pub(super) fn history_backfill_preempt(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.history_backfill_preempt)
    }
    fn observe_generation(&self, generation: u64, reconnecting: bool) {
        let previous = self.generation.swap(generation, Ordering::AcqRel);
        if previous != generation || reconnecting {
            self.transport_rtt_nanos.store(0, Ordering::Release);
        }
        self.reconnecting.store(reconnecting, Ordering::Release);
    }

    fn observe_transport_rtt(&self, generation: u64, transport_rtt_nanos: u64) {
        if self.generation.load(Ordering::Acquire) == generation
            && !self.reconnecting.load(Ordering::Acquire)
        {
            self.transport_rtt_nanos
                .store(transport_rtt_nanos.max(1), Ordering::Release);
        }
    }

    fn transport_rtt_nanos(&self) -> Option<u64> {
        let value = self.transport_rtt_nanos.load(Ordering::Acquire);
        (value != 0).then_some(value)
    }

    pub fn mark_terminal_failure(&self, detail: impl Into<String>) {
        *self
            .terminal_failure
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(detail.into());
    }

    fn detail(&self) -> Option<String> {
        self.terminal_failure
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
            .or_else(|| {
                (self.generation.load(Ordering::Acquire) > 1
                    && self.reconnecting.load(Ordering::Acquire))
                .then(|| {
                    "Market data connection interrupted; reconnecting automatically.".to_string()
                })
            })
    }
}

type ProviderSessionFactory =
    Box<dyn Fn(&SyncSender<HistoryRequest>) -> Box<dyn provider_session::ProviderSession> + Send>;

/// Provider-neutral realtime control session factory and bound event source.
/// Concrete provider workers bind their own control/event channels behind this
/// pair so `ProviderRuntimeRecord`, `ProviderDispatch`, and `Coordinator` never
/// branch on concrete provider channel types.
pub struct ProviderRealtimeChannels {
    session_factory: ProviderSessionFactory,
    take_event: Box<dyn Fn() -> Option<ProviderEvent> + Send>,
}

impl ProviderRealtimeChannels {
    pub fn new<F, T>(session_factory: F, take_event: T) -> Self
    where
        F: Fn(&SyncSender<HistoryRequest>) -> Box<dyn provider_session::ProviderSession>
            + Send
            + 'static,
        T: Fn() -> Option<ProviderEvent> + Send + 'static,
    {
        Self {
            session_factory: Box::new(session_factory),
            take_event: Box::new(take_event),
        }
    }

    fn create_session(
        &self,
        history: &SyncSender<HistoryRequest>,
    ) -> Box<dyn provider_session::ProviderSession> {
        (self.session_factory)(history)
    }

    fn take_event(&self) -> Option<ProviderEvent> {
        (self.take_event)()
    }

    fn recorded(
        controls: SyncSender<recording::ReplayWorkerMessage>,
        events: Receiver<ProviderEvent>,
    ) -> Self {
        Self::new(
            move |history| {
                Box::new(recording::ReplaySession {
                    controls: controls.clone(),
                    history: history.clone(),
                })
            },
            move || events.try_recv().ok(),
        )
    }
}

/// Provider-neutral request for one instrument's display-depth book stream.
pub struct DisplayDepthRequest {
    pub instrument: InstallProviderInstrument,
    pub provider_generation: u64,
}

type DisplayDepthDemandSender = Box<dyn Fn(&[DisplayDepthRequest]) -> Result<bool, String> + Send>;

/// Provider-neutral display-depth control sender and event source.
pub struct ProviderDisplayDepthChannels {
    send_demand: DisplayDepthDemandSender,
    take_event: Box<dyn Fn() -> Option<ProviderDisplayDepthEvent> + Send>,
}

impl ProviderDisplayDepthChannels {
    pub fn new<S, T>(send_demand: S, take_event: T) -> Self
    where
        S: Fn(&[DisplayDepthRequest]) -> Result<bool, String> + Send + 'static,
        T: Fn() -> Option<ProviderDisplayDepthEvent> + Send + 'static,
    {
        Self {
            send_demand: Box::new(send_demand),
            take_event: Box::new(take_event),
        }
    }

    fn send_demand(&self, requests: &[DisplayDepthRequest]) -> Result<bool, String> {
        (self.send_demand)(requests)
    }

    fn take_event(&self) -> Option<ProviderDisplayDepthEvent> {
        (self.take_event)()
    }
}

pub struct ProviderCatalogChannels {
    pub enabled: bool,
    pub channels: Box<dyn ProviderCatalogChannel>,
}

pub trait ProviderCatalogChannel: Send {
    fn try_recv(&self) -> Option<ProviderCatalogEvent>;
    /// # Errors
    /// Returns an error when the catalog worker rejects or cannot accept `command`.
    fn send(&self, provider_id: &str, command: ProviderCatalogCommand) -> Result<(), String>;
}

type CatalogDispatch<C> = fn(&SyncSender<C>, &str, ProviderCatalogCommand) -> Result<(), String>;

pub struct ProviderCatalogChannelImpl<C, E> {
    controls: SyncSender<C>,
    events: Receiver<E>,
    dispatch: CatalogDispatch<C>,
}

impl<C, E> ProviderCatalogChannelImpl<C, E> {
    #[must_use]
    pub fn new(controls: SyncSender<C>, events: Receiver<E>, dispatch: CatalogDispatch<C>) -> Self {
        Self {
            controls,
            events,
            dispatch,
        }
    }
}

impl<C: Send, E: Into<ProviderCatalogEvent> + Send> ProviderCatalogChannel
    for ProviderCatalogChannelImpl<C, E>
{
    fn try_recv(&self) -> Option<ProviderCatalogEvent> {
        self.events.try_recv().ok().map(Into::into)
    }

    fn send(&self, provider_id: &str, command: ProviderCatalogCommand) -> Result<(), String> {
        (self.dispatch)(&self.controls, provider_id, command)
    }
}

pub struct ProviderRuntimeRecord {
    pub descriptor: ProviderDescriptor,
    pub history: SyncSender<HistoryRequest>,
    pub cancellation: Arc<AtomicBool>,
    pub lifecycle: Arc<ProviderRuntimeLifecycle>,
    pub realtime: Option<ProviderRealtimeChannels>,
    pub display_depth: Option<ProviderDisplayDepthChannels>,
    pub catalog: ProviderCatalogChannels,
    pub workers: Vec<thread::JoinHandle<()>>,
}

pub struct StartedProviderRuntime {
    pub history: SyncSender<HistoryRequest>,
    pub cancellation: Arc<AtomicBool>,
    pub lifecycle: Arc<ProviderRuntimeLifecycle>,
    pub workers: Vec<thread::JoinHandle<()>>,
}

impl StartedProviderRuntime {
    pub fn cancel_and_join(self) {
        self.cancellation.store(true, Ordering::Release);
        drop(self.history);
        join_runtime_workers(self.workers);
    }
}

/// Engine-owned bounded runtime records keyed by provider identity.
///
/// `MarketEngine` remains the capability and generation authority. This registry owns only the
/// concrete adapter workers and their bounded dispatch/lifecycle state.
struct ProviderRuntimeRegistry {
    wake: ProviderCoordinatorWake,
    records: BTreeMap<&'static str, ProviderRuntimeRecord>,
    order: Vec<&'static str>,
}

pub struct ActiveWorkerGuard {
    name: &'static str,
    active: Arc<Mutex<BTreeSet<String>>>,
}

impl ActiveWorkerGuard {
    #[must_use]
    pub fn register(name: &'static str, active: Arc<Mutex<BTreeSet<String>>>) -> Self {
        active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(name.to_string());
        Self { name, active }
    }
}

impl Drop for ActiveWorkerGuard {
    fn drop(&mut self) {
        self.active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(self.name);
    }
}

struct ProviderDispatch<'a> {
    wake: Option<&'a ProviderCoordinatorWake>,
    records: BTreeMap<&'static str, ProviderDispatchRecord<'a>>,
    lanes: Vec<ProviderEventLane>,
}

#[derive(Clone, Copy)]
enum ProviderEventLane {
    Realtime(&'static str),
    Catalog(&'static str),
    DisplayDepth(&'static str),
}

struct ProviderDispatchRecord<'a> {
    descriptor: ProviderDescriptor,
    history: &'a SyncSender<HistoryRequest>,
    lifecycle: Option<&'a ProviderRuntimeLifecycle>,
    realtime: Option<&'a ProviderRealtimeChannels>,
    display_depth: Option<&'a ProviderDisplayDepthChannels>,
    catalog: Option<&'a dyn ProviderCatalogChannel>,
}

pub enum ProviderCatalogCommand {
    Search(SearchProviderInstruments),
    Select(SelectProviderInstrument),
    Screen(ScreenProviderMarkets),
    Scan(ScanProviderMarkets),
}

impl ProviderCatalogCommand {
    fn provider(&self) -> &str {
        match self {
            Self::Search(search) => &search.provider,
            Self::Select(selection) => &selection.provider,
            Self::Screen(screen) => &screen.provider,
            Self::Scan(scan) => &scan.provider,
        }
    }
}

enum ProviderRuntimeEvent {
    #[cfg(test)]
    Realtime(WireProviderEvent),
    BoundRealtime(ProviderEvent),
    DisplayDepth(&'static str, ProviderDisplayDepthEvent),
    Catalog(&'static str, ProviderCatalogEvent),
}

pub enum ProviderDisplayDepthEvent {
    Reset {
        display_generation: u64,
    },
    Snapshot {
        provider_generation: u64,
        display_generation: u64,
        snapshot: DepthSnapshot,
    },
}

pub enum ProviderCatalogEvent {
    SearchCompleted(ProviderInstrumentSearchResult),
    SelectionResolved {
        consumer_id: u64,
        command_generation: u64,
        instrument: InstallProviderInstrument,
    },
    Rejected {
        rejection: ProviderCatalogRejected,
        selection: bool,
    },
    ScreenCompleted(ProviderMarketScreen),
    ScreenRejected(ProviderCatalogRejected),
    ScanUpdated(ProviderMarketScan),
    ScanRejected(ProviderCatalogRejected),
    RefreshFailed(String),
}

#[derive(Clone, Copy)]
struct ProviderEventMetadata {
    provider: &'static str,
    generation: u64,
    reconnecting: bool,
    transport_rtt_nanos: Option<u64>,
}

impl ProviderRuntimeEvent {
    fn metadata(&self) -> Option<ProviderEventMetadata> {
        let (provider, generation, reconnecting, transport_rtt_nanos) = match self {
            #[cfg(test)]
            Self::Realtime(event) => (
                event.provider,
                event.generation,
                matches!(
                    event.kind,
                    ProviderEventKind::Connecting
                        | ProviderEventKind::Recovering { .. }
                        | ProviderEventKind::Failed(..)
                        | ProviderEventKind::Disconnected(..)
                ),
                match event.kind {
                    ProviderEventKind::Heartbeat(rtt) => rtt,
                    _ => None,
                },
            ),
            Self::BoundRealtime(event) => (
                event.provider,
                event.wire_generation,
                matches!(
                    event.kind,
                    ProviderEventKind::Connecting
                        | ProviderEventKind::Recovering { .. }
                        | ProviderEventKind::Failed(..)
                        | ProviderEventKind::Disconnected(..)
                ),
                match event.kind {
                    ProviderEventKind::Heartbeat(rtt) => rtt,
                    _ => None,
                },
            ),
            Self::Catalog(..) | Self::DisplayDepth(..) => return None,
        };
        Some(ProviderEventMetadata {
            provider,
            generation,
            reconnecting,
            transport_rtt_nanos,
        })
    }
}

mod broker_venue;
pub mod calendar;
pub use broker_venue::{BrokerVenueLink, BrokerVenueRunner};
mod runtime;
pub use runtime::MarketServiceBuilder;
use runtime::join_runtime_workers;

mod command_fences;
mod consumer_registry;
mod coordinator;
use command_fences::{CommandFences, CommandKind};

/// Offline coordinator workload used by the release benchmark example.
///
/// It starts no provider workers or network sessions.
///
/// # Errors
/// Returns an error if fixture setup, a canonical update, or overflow recovery fails.
pub fn coordinator_performance_baseline() -> Result<serde_json::Value, String> {
    coordinator::performance_baseline()
}

/// Measures the coordinator-to-bridge wake and a real 30-second idle wait.
///
/// # Errors
/// Returns an error if the bounded benchmark cannot deliver a publication.
pub fn bridge_wake_performance() -> Result<serde_json::Value, String> {
    coordinator::bridge_wake_performance()
}
#[cfg(target_family = "wasm")]
use coordinator::{
    Coordinator, OwnedCoordinatorChannels, register_web_coordinator, shutdown_web_coordinator,
    step_web_coordinator,
};
#[cfg(not(target_family = "wasm"))]
use coordinator::{Coordinator, OwnedCoordinatorChannels, spawn_coordinator};

fn try_enqueue_history(
    history: &SyncSender<HistoryRequest>,
    request: HistoryRequest,
) -> Result<(), &'static str> {
    match history.try_send(request) {
        Ok(()) => Ok(()),
        Err(TrySendError::Full(_)) => Err(HISTORY_CAPACITY_EXHAUSTED),
        Err(TrySendError::Disconnected(_)) => Err("provider history worker is unavailable"),
    }
}

fn authorize_consumer(
    engine: &MarketEngine,
    client_id: ClientId,
    consumer_id: ConsumerId,
) -> Result<(), String> {
    engine
        .current_demand(consumer_id)
        .filter(|demand| demand.identity.client_id == client_id)
        .map(|_| ())
        .ok_or_else(|| "consumer is not owned by the attached client".to_string())
}

fn configured_reconnect_delay(engine: &MarketEngine, provider: &str) -> Result<Duration, String> {
    engine
        .provider_reconnect_delay(provider)
        .ok_or_else(|| format!("{provider} reconnect policy is unavailable"))
}

#[cfg(test)]
fn configured_engine() -> Result<MarketEngine, String> {
    configured_engine_from_descriptors(BUILT_IN_PROVIDER_DESCRIPTORS)
}

fn publishes_order_levels(descriptor: &ProviderDescriptor) -> bool {
    descriptor.presentation.feed_level == crate::ProviderFeedLevel::OrderLevels
}

fn configured_engine_from_descriptors(
    descriptors: &[ProviderDescriptor],
) -> Result<MarketEngine, String> {
    let mut engine = MarketEngine::with_lease_capacity(
        MarketEngineConfig {
            consumers: NonZeroUsize::new(MAXIMUM_CONSUMERS).unwrap_or(NonZeroUsize::MIN),
            series: NonZeroUsize::new(MAXIMUM_SERIES).unwrap_or(NonZeroUsize::MIN),
            // SeriesStore performs no eager allocation for this logical capacity;
            // runtime compaction keeps each series at/below its high watermark.
            bars: NonZeroUsize::new(MAXIMUM_STORED_BARS).unwrap_or(NonZeroUsize::MIN),
        },
        NonZeroUsize::new(MAXIMUM_DATA_LEASES).unwrap_or(NonZeroUsize::MIN),
    );
    for descriptor in descriptors {
        let capabilities = &descriptor.capabilities;
        if descriptor.presentation.id != descriptor.id
            || descriptor.presentation.feed_level.depth_available() != capabilities.depth.is_some()
            || descriptor.presentation.feed_level.quotes_available()
                != capabilities.quotes.is_some()
            || descriptor.presentation.trades_available
                != capabilities.engine.streams.contains(MarketStream::Trades)
            || capabilities.concurrency.maximum_sessions == 0
            || capabilities.depth.is_some()
                != capabilities.engine.streams.contains(MarketStream::Depth)
            || capabilities.quotes.is_some()
                != capabilities.engine.streams.contains(MarketStream::Quotes)
            || publishes_order_levels(descriptor)
                != capabilities
                    .engine
                    .streams
                    .contains(MarketStream::OrderLevels)
            || publishes_order_levels(descriptor)
                != (capabilities.maximum_order_level_instruments > 0)
        {
            return Err(format!(
                "{} has inconsistent market capabilities",
                descriptor.id
            ));
        }
        engine
            .register_provider(
                descriptor.id.to_string(),
                ProviderConfig {
                    account_id: descriptor.capabilities.account_id.to_string(),
                    capabilities: descriptor.capabilities.engine,
                    reconnect_delay: descriptor.capabilities.reconnect.initial_delay(),
                },
            )
            .map_err(|error| error.to_string())?;
    }
    Ok(engine)
}

mod outbox;
mod publication;
use publication::{
    engine_install_failure_stage, fail_waiters, publish_state, series_state, series_state_payload,
    series_update_message,
};

mod instrument_selection;
#[cfg(test)]
use instrument_selection::InvalidMarketRequest;
pub use instrument_selection::try_send_catalog_control;
use instrument_selection::{
    id, validate_provider_instrument, validate_provider_scan, validate_provider_screen,
    validate_provider_search, validate_provider_selection,
};

mod history;
use history::spawn_history_worker;

#[cfg(test)]
pub(crate) mod tests;
