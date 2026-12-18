//! Engine-owned Rithmic trade-session lifecycle.

use aeris_observability::diagnostic;
use std::{
    collections::{BTreeMap, VecDeque},
    mem,
    num::NonZeroUsize,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TryRecvError, TrySendError},
    },
    thread,
    time::{Duration, Instant},
};

use aeris_contracts::{InstallProviderInstrument, ProviderContractMetadata};
use aeris_market_data::{
    DepthSnapshot, MarketEvent, MarketTrade, OrderLevelEvent, OrderLevelInterruption,
    OrderLevelUpdate, TopOfBookQuote,
};
use aeris_market_runtime::{
    ProviderCatalogRejected, ProviderCatalogRejectionReason, ProviderInstrumentKind,
    ProviderInstrumentSearchResult, ProviderInstrumentSummary, SearchProviderInstruments,
    SelectProviderInstrument,
    plugin::{CatalogPublisher, ProviderCoordinatorWake},
};
use aeris_platform_runtime::{
    NativeCredentialVault, NativeNetworkMonitor, NativeNetworkMonitorCancellation,
    NativePowerMonitor, NativePowerMonitorCancellation, NetworkEvent, PowerEvent,
};
use aeris_rithmic_protocol_adapter::{
    AppliedRithmicEvent, InstrumentContractMetadata, InstrumentDescriptor, InstrumentType,
    MAXIMUM_RITHMIC_CREDENTIAL_BLOB_BYTES, MAXIMUM_RITHMIC_RETAINED_SEARCHES,
    MAXIMUM_RITHMIC_SEARCH_RESULTS, ProductCodeResult, ProviderInvalidationReason,
    ProviderSessionEvent, RITHMIC_APPLICATION_NAME, RITHMIC_LOGIN_VAULT_KEY, RITHMIC_VAULT_SERVICE,
    RithmicCallbackLimits, RithmicCatalogCallback, RithmicCatalogEvent as AdapterCatalogEvent,
    RithmicCatalogRejection, RithmicDataFamily, RithmicEnvironmentEvent,
    RithmicInstrumentSelection, RithmicProductListing, RithmicProviderCommandError,
    RithmicProviderConfig, RithmicProviderDriver, RithmicProviderEvents, RithmicProviderInstrument,
    RithmicProviderRuntime, RithmicProviderRuntimeConfig, RithmicProviderRuntimeError,
    RithmicProviderRuntimeState, RithmicReadOnlySubscription, RithmicRetryScheduler,
    RithmicSessionLimits, RithmicSymbolSearch, SearchPattern, SessionGeneration,
    SymbolSearchCollectionRequest, SymbolSearchResult, apply_rithmic_environment_event,
    catalog_cache::{
        CachedProduct, CachedResolvedInstrument, CachedSymbol, RithmicCatalogCache, unix_now_secs,
    },
    try_recv_rithmic_event,
};

const CALLBACK_CAPACITY: usize = 2_048;
pub(crate) const WORKER_NAME: &str = "aeris-rithmic-provider";
const CALLBACK_BYTES: usize = 16 * 1024 * 1024;
const CALLBACK_DEPTH_LEVELS: usize = 4_096;
/// Tight bound for adapter/control queues that cannot wake the blocking
/// provider loop directly. Warm symbol replacement should not inherit a frame-
/// sized scheduling delay before it reaches the authenticated session.
// Rithmic's adapter-owned control and transport channels remain independent
// of the waitable desktop consumer outbox.
const ADAPTER_CONTROL_WAIT: Duration = Duration::from_millis(2);
const MESSAGE_SILENCE: Duration = Duration::from_mins(2);
const ENVIRONMENT_CAPACITY: usize = 8;
/// Aeris charts Rithmic futures only, and contract searches filter to them.
const LISTED_PRODUCT_ASSET_CLASS: &str = "futures";

use aeris_market_runtime::engine::{MarketStream, StreamRequirements};

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RithmicInstrumentDemand {
    pub(crate) instrument: InstallProviderInstrument,
    pub(crate) streams: StreamRequirements,
    pub(crate) order_levels: bool,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct RithmicRealtimeDemand {
    pub(crate) instruments: Vec<RithmicInstrumentDemand>,
}

impl RithmicRealtimeDemand {
    fn requested_generation(&self) -> u64 {
        self.instruments
            .iter()
            .map(|demand| demand.instrument.session_generation)
            .max()
            .unwrap_or(0)
    }

    fn is_empty(&self) -> bool {
        self.instruments.is_empty()
    }
}

pub(crate) enum RithmicRealtimeControl {
    Subscribe(RithmicRealtimeDemand),
    Stop,
}

pub(crate) enum RithmicCatalogControl {
    Search(SearchProviderInstruments),
    Select(SelectProviderInstrument),
}

pub(crate) enum RithmicCatalogEvent {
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
}

pub(crate) enum RithmicRealtimeEvent {
    Connecting(u64),
    Failed(u64, RithmicProviderRuntimeError),
    Connected(u64),
    Trade(u64, MarketTrade),
    Quote(u64, TopOfBookQuote),
    Depth(u64, DepthSnapshot),
    OrderLevels(u64, OrderLevelEvent),
    Heartbeat(u64, Option<u64>),
    Recovering(u64, Option<ProviderInvalidationReason>),
    Disconnected(u64, Option<ProviderInvalidationReason>),
}

impl RithmicRealtimeEvent {
    pub(crate) fn generation(&self) -> u64 {
        match self {
            RithmicRealtimeEvent::Failed(g, _)
            | RithmicRealtimeEvent::Connecting(g)
            | RithmicRealtimeEvent::Connected(g)
            | RithmicRealtimeEvent::Recovering(g, _)
            | RithmicRealtimeEvent::Disconnected(g, _)
            | RithmicRealtimeEvent::Heartbeat(g, _)
            | RithmicRealtimeEvent::Trade(g, _)
            | RithmicRealtimeEvent::Quote(g, _)
            | RithmicRealtimeEvent::Depth(g, _)
            | RithmicRealtimeEvent::OrderLevels(g, _) => *g,
        }
    }
}

type Runtime = RithmicProviderRuntime<NativeCredentialVault, RithmicProviderDriver>;

/// Revision of the saved Rithmic login. Saving or forgetting the login
/// advances it; the provider worker then retires any session that signed in
/// under an older login, so the next connection reads the vault again. A
/// counter rather than a queued control coalesces repeated saves and can never
/// be dropped by a full control queue.
pub(crate) use aeris_rithmic_protocol_adapter::RithmicLoginRevision;

#[derive(Clone, Copy)]
pub(crate) struct ProviderChannels<'a> {
    pub(crate) catalog_controls: &'a Receiver<RithmicCatalogControl>,
    pub(crate) catalog_publications: &'a CatalogPublisher<RithmicCatalogEvent>,
    pub(crate) realtime_controls: &'a Receiver<RithmicRealtimeControl>,
    pub(crate) realtime_publications: &'a SyncSender<RithmicRealtimeEvent>,
    pub(crate) coordinator_wake: &'a ProviderCoordinatorWake,
    pub(crate) reconnect_delay: Duration,
    pub(crate) login: &'a RithmicLoginRevision,
    pub(crate) history_prewarm: &'a AtomicBool,
}

impl ProviderChannels<'_> {
    /// Signals the history worker to proactively open a warm `HISTORY_PLANT`
    /// connection in parallel with live subscriptions.
    fn signal_history_prewarm(&self) {
        self.history_prewarm.store(true, Ordering::Release);
    }
    /// Whether the saved login changed after a session read revision `seen`.
    fn login_changed(&self, seen: u64) -> bool {
        self.login.current() != seen
    }

    fn publish_realtime(&self, event: RithmicRealtimeEvent) {
        let generation = event.generation();
        if self.coordinator_wake.overflowed("rithmic", generation) {
            return;
        }
        match self.realtime_publications.try_send(event) {
            Ok(()) => self.coordinator_wake.notify(),
            Err(TrySendError::Full(RithmicRealtimeEvent::Trade(..))) => {
                self.coordinator_wake
                    .report_trade_loss("rithmic", generation);
            }
            Err(TrySendError::Full(_)) => {
                self.coordinator_wake.report_overflow("rithmic", generation);
            }
            Err(TrySendError::Disconnected(_)) => {
                diagnostic!("Rithmic realtime receiver closed at generation {generation}");
                // Fence the entire undeliverable generation, as for a lost control event.
                self.coordinator_wake.report_overflow("rithmic", generation);
            }
        }
    }

    fn publish_catalog(&self, event: RithmicCatalogEvent) {
        if self.catalog_publications.send(event).is_ok() {
            self.coordinator_wake.notify();
        }
    }
}

enum EnvironmentMessage {
    Event(RithmicEnvironmentEvent),
    Failed,
}

#[derive(Clone, Copy)]
struct EnvironmentState {
    network: NetworkEvent,
    suspended: bool,
}

struct EnvironmentMonitors {
    events: Option<Receiver<EnvironmentMessage>>,
    state: EnvironmentState,
    network_cancellation: Option<NativeNetworkMonitorCancellation>,
    power_cancellation: Option<NativePowerMonitorCancellation>,
    network_worker: Option<thread::JoinHandle<()>>,
    power_worker: Option<thread::JoinHandle<()>>,
}

impl EnvironmentMonitors {
    fn parts(&mut self) -> (&Receiver<EnvironmentMessage>, &mut EnvironmentState) {
        let Some(events) = self.events.as_ref() else {
            unreachable!("environment receiver exists until monitor shutdown");
        };
        (events, &mut self.state)
    }

    fn shutdown(&mut self) -> Vec<&'static str> {
        drop(self.events.take());
        if let Some(cancellation) = self.network_cancellation.take() {
            cancellation.cancel();
        }
        if let Some(cancellation) = self.power_cancellation.take() {
            cancellation.cancel();
        }
        let mut panicked = Vec::new();
        if self
            .network_worker
            .take()
            .is_some_and(|worker| worker.join().is_err())
        {
            panicked.push("aeris-engine-rithmic-network-monitor");
        }
        if self
            .power_worker
            .take()
            .is_some_and(|worker| worker.join().is_err())
        {
            panicked.push("aeris-engine-rithmic-power-monitor");
        }
        panicked
    }
}

impl Drop for EnvironmentMonitors {
    fn drop(&mut self) {
        let panicked = self.shutdown();
        assert!(
            panicked.is_empty() || thread::panicking(),
            "native environment monitor workers panicked: {}",
            panicked.join(", ")
        );
    }
}

impl EnvironmentState {
    fn observe(&mut self, event: RithmicEnvironmentEvent) {
        match event {
            RithmicEnvironmentEvent::Network(network) => self.network = network,
            RithmicEnvironmentEvent::Power(PowerEvent::Suspending) => self.suspended = true,
            RithmicEnvironmentEvent::Power(PowerEvent::Resumed) => self.suspended = false,
        }
    }
}

/// One authenticated ticker-plant login together with the bookkeeping that
/// must follow it when ownership moves from catalog service to live demand.
///
/// Rithmic permits one ticker-plant login per account. Stopping the catalog
/// session and opening a second login for realtime left a window in which
/// every catalog command was rejected and two logins overlapped, so the
/// session is handed over intact instead.
struct CatalogHandoff {
    runtime: Runtime,
    events: RithmicProviderEvents,
    retries: RithmicRetryScheduler,
    /// Saved-login revision the session signed in under.
    login: u64,
    commands: CatalogCommands,
}

/// The consumer that issued one catalog command and that command's own
/// generation, which every publication answering it carries.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct CatalogIssuer {
    consumer_id: u64,
    generation: u64,
}

/// Why a catalog command was not sent to the adapter session.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CatalogDispatchFailure {
    NoActiveSession,
    InvalidRequest,
    WireGenerationExhausted,
    /// The selection names a search the adapter session no longer retains.
    UnretainedSearch,
    Command(RithmicProviderCommandError),
}

impl CatalogDispatchFailure {
    const fn reason(self) -> ProviderCatalogRejectionReason {
        match self {
            Self::UnretainedSearch => ProviderCatalogRejectionReason::SupersededSearch,
            Self::NoActiveSession
            | Self::InvalidRequest
            | Self::WireGenerationExhausted
            | Self::Command(_) => ProviderCatalogRejectionReason::DispatchUnavailable,
        }
    }
}

/// The ticker-login command that serves one consumer search.
#[derive(Debug, Eq, PartialEq)]
enum CatalogSearchRequest {
    Symbols(RithmicSymbolSearch),
    MonthPrefix(RithmicSymbolSearch),
    /// An empty query lists products; their contracts are a later symbol search.
    Products(RithmicProductListing),
}

impl CatalogSearchRequest {
    const fn generation(&self) -> NonZeroUsize {
        match self {
            Self::Symbols(search) | Self::MonthPrefix(search) => search.generation(),
            Self::Products(listing) => listing.generation(),
        }
    }

    const fn lane(&self) -> SearchLane {
        match self {
            Self::MonthPrefix(_) => SearchLane::MonthPrefix,
            Self::Symbols(_) => SearchLane::Symbols,
            Self::Products(_) => SearchLane::Listing,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SearchLane {
    Symbols,
    MonthPrefix,
    Listing,
}

impl SearchLane {
    const fn name(self) -> &'static str {
        match self {
            Self::Symbols => "symbols",
            Self::MonthPrefix => "month prefix",
            Self::Listing => "listing",
        }
    }
}

/// The one caller-requested search the adapter session is answering.
#[derive(Debug)]
struct SentSearch {
    issuer: CatalogIssuer,
    wire: NonZeroUsize,
    session: SessionGeneration,
    lane: SearchLane,
    /// Original query string (uppercased for symbols, empty for listing).
    query: String,
    /// The consumer's exchange and result bound. A listing is requested
    /// unfiltered at the session limit so it can be cached, and these are
    /// applied to its answer instead.
    exchange: Option<String>,
    maximum_results: usize,
    sent: Instant,
}

impl SentSearch {
    fn contracts(&self, results: Vec<SymbolSearchResult>) -> Vec<ProviderInstrumentSummary> {
        let mut rows: Vec<_> = results.into_iter().map(contract_summary).collect();
        if self.lane == SearchLane::MonthPrefix {
            rows.retain(|row| {
                row.kind == ProviderInstrumentKind::Instrument
                    && row.symbol.strip_prefix(&self.query).is_some_and(|year| {
                        !year.is_empty() && year.bytes().all(|b| b.is_ascii_digit())
                    })
            });
        }
        rows.sort_by(front_month_first);
        rows.truncate(self.maximum_results);
        rows
    }

    fn log_answered(&self, results: usize) {
        diagnostic!(
            "Aeris Rithmic catalog {} search answered in {} ms with {results} results",
            self.lane.name(),
            self.sent.elapsed().as_millis()
        );
    }

    fn log_unanswered(&self) {
        diagnostic!(
            "Aeris Rithmic catalog {} search rejected after {} ms",
            self.lane.name(),
            self.sent.elapsed().as_millis()
        );
    }
}

/// The unfiltered product listing of one adapter session.
struct CachedListing {
    session: SessionGeneration,
    products: Vec<ProviderInstrumentSummary>,
}

/// A rejected catalog command, by lane.
enum RejectedCommand {
    Search(SentSearch),
    Selection(CatalogIssuer),
}

/// The listing products for one consumer: its exchange, then its bound.
fn listing_answer(
    products: &[ProviderInstrumentSummary],
    exchange: Option<&str>,
    maximum_results: usize,
) -> Vec<ProviderInstrumentSummary> {
    products
        .iter()
        .filter(|product| exchange.is_none_or(|exchange| product.exchange == exchange))
        .take(maximum_results)
        .cloned()
        .collect()
}

/// Catalog commands sent on the one shared ticker login.
///
/// Every consumer numbers its own searches and selections, so different
/// consumers reuse the same generations. Each command sent to the adapter
/// therefore carries a unique wire generation, and adapter callbacks are
/// routed only by that wire generation.
///
/// The adapter session answers one catalog command at a time, so at most one
/// search is sent to it. Searches arriving meanwhile wait here, at most one per
/// consumer (bounded by the coordinator's consumer registry): a consumer's
/// newer search replaces its waiting one, so typing never queues requests
/// behind a slow answer. Selections are sent immediately.
#[derive(Default)]
struct CatalogCommands {
    last_wire: Option<NonZeroUsize>,
    search: Option<SentSearch>,
    queued_searches: VecDeque<SearchProviderInstruments>,
    /// Answers empty queries without a session command until the session ends.
    listing: Option<CachedListing>,
    /// Optional disk-backed cache of product listings, symbol searches, and
    /// resolved reference metadata (enabled in production; `None` in unit tests).
    disk_cache: Option<RithmicCatalogCache>,
    selections: BTreeMap<NonZeroUsize, CatalogIssuer>,
    /// Completed searches a selection may still name, oldest first. The
    /// adapter session retains the same number of completed searches.
    completed_searches: VecDeque<(CatalogIssuer, NonZeroUsize)>,
}

impl CatalogCommands {
    fn disk_backed() -> Self {
        Self {
            disk_cache: Some(RithmicCatalogCache::default_disk_backed()),
            ..Self::default()
        }
    }
    fn mint(&mut self) -> Result<NonZeroUsize, CatalogDispatchFailure> {
        let wire = match self.last_wire {
            None => NonZeroUsize::MIN,
            Some(last) => last
                .checked_add(1)
                .ok_or(CatalogDispatchFailure::WireGenerationExhausted)?,
        };
        self.last_wire = Some(wire);
        Ok(wire)
    }

    // Rithmic EQUALS accepts a product root or a full symbol, not a partial
    // month code. Never shorten a product that is itself listed (e.g. MNQ).
    fn month_prefix_root<'a>(&self, query: &'a str) -> Option<&'a str> {
        let (month, root) = query.as_bytes().split_last()?;
        if root.is_empty() || !b"FGHJKMNQUVXZ".contains(month) {
            return None;
        }
        let root = query.get(..root.len())?;
        let products = self
            .disk_cache
            .as_ref()?
            .products_or_core_seed(unix_now_secs());
        let listed = |code: &str| {
            products
                .iter()
                .any(|p| p.product_code.eq_ignore_ascii_case(code))
        };
        (listed(root) && !listed(query)).then_some(root)
    }

    fn search_request(
        &mut self,
        search: &SearchProviderInstruments,
    ) -> Result<CatalogSearchRequest, CatalogDispatchFailure> {
        let maximum_results = bounded_search_results(search.maximum_results)
            .ok_or(CatalogDispatchFailure::InvalidRequest)?;
        let wire = self.mint()?;
        if search.query.trim().is_empty() {
            return RithmicProductListing::try_new(wire, nonzero(MAXIMUM_RITHMIC_SEARCH_RESULTS))
                .map(CatalogSearchRequest::Products)
                .map_err(|_| CatalogDispatchFailure::InvalidRequest);
        }
        let query = search.query.trim().to_ascii_uppercase();
        let root = self.month_prefix_root(&query);
        // Fetch the whole bounded root before narrowing by month. The nearest
        // matches can occur after the caller's limit in the wire response.
        // Aeris charts Rithmic futures only; filtering at the provider keeps a
        // broad query's options and strategies from filling the bounded result
        // set ahead of the futures contracts.
        RithmicSymbolSearch::try_new(
            wire,
            root.unwrap_or(&query),
            SymbolSearchCollectionRequest {
                exchange: search.exchange.clone(),
                product_code: None,
                maximum_results: if root.is_some() {
                    nonzero(MAXIMUM_RITHMIC_SEARCH_RESULTS)
                } else {
                    maximum_results
                },
            },
            Some(InstrumentType::Future),
            SearchPattern::Equals,
        )
        .map(if root.is_some() {
            CatalogSearchRequest::MonthPrefix
        } else {
            CatalogSearchRequest::Symbols
        })
        .map_err(|_| CatalogDispatchFailure::InvalidRequest)
    }

    fn selection_request(
        &mut self,
        selection: &SelectProviderInstrument,
    ) -> Result<RithmicInstrumentSelection, CatalogDispatchFailure> {
        let search = self
            .completed_search(selection.consumer_id, selection.search_generation)
            .ok_or(CatalogDispatchFailure::UnretainedSearch)?;
        let wire = self.mint()?;
        // Resolve terms only, even on a cold catalog ticker. Once admitted,
        // the coordinator's demand owns the actual market-data subscription.
        RithmicInstrumentSelection::try_new_reference_only(
            wire,
            search,
            selection.symbol.as_str(),
            selection.exchange.as_str(),
            selection.entitlement_id.as_str(),
            RithmicReadOnlySubscription::LEVEL_ONE,
        )
        .map_err(|_| CatalogDispatchFailure::InvalidRequest)
    }

    fn search_sent(
        &mut self,
        wire: NonZeroUsize,
        lane: SearchLane,
        session: SessionGeneration,
        search: &SearchProviderInstruments,
        sent: Instant,
    ) {
        self.search = Some(SentSearch {
            issuer: search_issuer(search),
            wire,
            session,
            lane,
            query: search.query.trim().to_ascii_uppercase(),
            exchange: search.exchange.clone(),
            maximum_results: bounded_search_results(search.maximum_results)
                .map_or(0, NonZeroUsize::get),
            sent,
        });
    }

    const fn search_in_flight(&self) -> bool {
        self.search.is_some()
    }

    /// Holds a search until the one in flight is answered, returning the
    /// consumer's waiting search it replaces.
    fn queue_search(
        &mut self,
        search: SearchProviderInstruments,
    ) -> Option<SearchProviderInstruments> {
        if let Some(queued) = self
            .queued_searches
            .iter_mut()
            .find(|queued| queued.consumer_id == search.consumer_id)
        {
            return Some(mem::replace(queued, search));
        }
        self.queued_searches.push_back(search);
        None
    }

    fn remove_queued_search(&mut self, consumer_id: u64) -> Option<SearchProviderInstruments> {
        let index = self
            .queued_searches
            .iter()
            .position(|queued| queued.consumer_id == consumer_id)?;
        self.queued_searches.remove(index)
    }

    fn next_queued_search(&mut self) -> Option<SearchProviderInstruments> {
        self.queued_searches.pop_front()
    }

    /// The cached listing's answer to an empty-query search on `session`,
    /// falling back to the persistent disk cache or built-in core futures seed.
    fn cached_listing(
        &self,
        session: Option<SessionGeneration>,
        search: &SearchProviderInstruments,
    ) -> Option<Vec<ProviderInstrumentSummary>> {
        if !search.query.trim().is_empty() {
            return None;
        }
        let started = Instant::now();
        let maximum_results = bounded_search_results(search.maximum_results)?;
        if let Some(listing) = self.listing.as_ref()
            && session == Some(listing.session)
        {
            let answer = listing_answer(
                &listing.products,
                search.exchange.as_deref(),
                maximum_results.get(),
            );
            diagnostic!(
                "Aeris Rithmic symbol listing cache HIT (memory) count={} symbol_search_ms={}",
                answer.len(),
                started.elapsed().as_millis()
            );
            return Some(answer);
        }
        let cache = self.disk_cache.as_ref()?;
        let products = cache.products_or_core_seed(unix_now_secs());
        if products.is_empty() {
            return None;
        }
        let summaries: Vec<ProviderInstrumentSummary> =
            products.iter().map(cached_product_to_summary).collect();
        let answer = listing_answer(
            &summaries,
            search.exchange.as_deref(),
            maximum_results.get(),
        );
        diagnostic!(
            "Aeris Rithmic symbol listing cache HIT (disk/seed) count={} symbol_search_ms={}",
            answer.len(),
            started.elapsed().as_millis()
        );
        Some(answer)
    }

    /// Instant answer for a non-empty symbol search when the disk cache holds
    /// both the search result and fresh reference metadata for every selectable
    /// contract it returns (so startup chart restores bypass `TICKER_PLANT`),
    /// or when the query matches local product descriptions (e.g. `"Gold"`).
    fn cached_selectable_search(
        &self,
        search: &SearchProviderInstruments,
    ) -> Option<Vec<ProviderInstrumentSummary>> {
        let query = search.query.trim();
        if query.is_empty() {
            return None;
        }
        let started = Instant::now();
        let maximum_results = bounded_search_results(search.maximum_results)?;
        let cache = self.disk_cache.as_ref()?;
        let now = unix_now_secs();
        if let Some(items) = cache.fresh_selectable_search(query, search.exchange.as_deref(), now) {
            let answer: Vec<ProviderInstrumentSummary> = items
                .iter()
                .take(maximum_results.get())
                .map(cached_symbol_to_summary)
                .collect();
            diagnostic!(
                "Aeris Rithmic symbol search cache HIT query={query:?} count={} symbol_search_ms={}",
                answer.len(),
                started.elapsed().as_millis()
            );
            return Some(answer);
        }
        if let Some(item) =
            cache.fresh_exact_instrument_search(query, search.exchange.as_deref(), now)
        {
            diagnostic!(
                "Aeris Rithmic exact instrument cache HIT query={query:?} symbol={}:{} symbol_search_ms={}",
                item.exchange,
                item.symbol,
                started.elapsed().as_millis()
            );
            return Some(vec![cached_symbol_to_summary(&item)]);
        }
        let desc_matches = cache.search_products_by_description(
            query,
            search.exchange.as_deref(),
            maximum_results.get(),
            now,
        );
        if !desc_matches.is_empty() {
            let answer: Vec<ProviderInstrumentSummary> =
                desc_matches.iter().map(cached_product_to_summary).collect();
            diagnostic!(
                "Aeris Rithmic symbol description search HIT query={query:?} count={} symbol_search_ms={}",
                answer.len(),
                started.elapsed().as_millis()
            );
            return Some(answer);
        }
        None
    }

    /// Instant answer for a contract selection whose reference metadata is
    /// already fresh in the disk cache.
    fn cached_resolved_instrument(
        &self,
        selection: &SelectProviderInstrument,
        provider_generation: u64,
    ) -> Option<InstallProviderInstrument> {
        let cached = self.disk_cache.as_ref()?.fresh_instrument(
            &selection.exchange,
            &selection.symbol,
            unix_now_secs(),
        )?;
        Some(cached_instrument_to_install(
            cached,
            provider_generation,
            selection.selection_generation,
        ))
    }

    /// Releases the search in flight when its session is no longer active,
    /// because no callback from that session can answer it.
    fn take_lost_search(&mut self, active: Option<SessionGeneration>) -> Option<SentSearch> {
        if self
            .search
            .as_ref()
            .is_some_and(|search| Some(search.session) != active)
        {
            return self.search.take();
        }
        None
    }

    fn take_search(&mut self, wire: NonZeroUsize) -> Option<SentSearch> {
        if self
            .search
            .as_ref()
            .is_some_and(|search| search.wire == wire)
        {
            return self.search.take();
        }
        None
    }

    fn selection_sent(&mut self, wire: NonZeroUsize, selection: &SelectProviderInstrument) {
        self.selections.insert(
            wire,
            CatalogIssuer {
                consumer_id: selection.consumer_id,
                generation: selection.selection_generation,
            },
        );
    }

    /// Wire generation of the newest retained search this consumer issued
    /// under `search_generation`.
    fn completed_search(&self, consumer_id: u64, search_generation: u64) -> Option<NonZeroUsize> {
        self.completed_searches
            .iter()
            .rev()
            .find(|(issuer, _)| {
                issuer.consumer_id == consumer_id && issuer.generation == search_generation
            })
            .map(|(_, wire)| *wire)
    }

    fn search_completed(&mut self, wire: NonZeroUsize) -> Option<SentSearch> {
        let search = self.take_search(wire)?;
        if self.completed_searches.len() >= MAXIMUM_RITHMIC_RETAINED_SEARCHES {
            self.completed_searches.pop_front();
        }
        self.completed_searches.push_back((search.issuer, wire));
        Some(search)
    }

    /// Caches the session's unfiltered listing and returns the consumer's
    /// answer. A product listing holds no selectable instruments, so it is not
    /// retained and cannot evict a completed search a selection may name.
    fn listing_completed(
        &mut self,
        wire: NonZeroUsize,
        session: SessionGeneration,
        products: Vec<ProviderInstrumentSummary>,
    ) -> Option<(SentSearch, Vec<ProviderInstrumentSummary>)> {
        let search = self.take_search(wire)?;
        let answer = listing_answer(
            &products,
            search.exchange.as_deref(),
            search.maximum_results,
        );
        if let Some(cache) = self.disk_cache.as_mut() {
            let cached: Vec<CachedProduct> = products
                .iter()
                .map(|product| CachedProduct {
                    product_code: product
                        .product_code
                        .clone()
                        .unwrap_or_else(|| product.symbol.clone()),
                    exchange: product.exchange.clone(),
                    name: product.name.clone(),
                })
                .collect();
            cache.store_products(cached, unix_now_secs());
        }
        self.listing = Some(CachedListing { session, products });
        Some((search, answer))
    }

    fn selection_installed(&mut self, wire: NonZeroUsize) -> Option<CatalogIssuer> {
        self.selections.remove(&wire)
    }

    fn rejected(&mut self, wire: NonZeroUsize) -> Option<RejectedCommand> {
        if let Some(search) = self.take_search(wire) {
            return Some(RejectedCommand::Search(search));
        }
        self.selections
            .remove(&wire)
            .map(RejectedCommand::Selection)
    }

    fn has_pending(&self) -> bool {
        self.search.is_some() || !self.queued_searches.is_empty() || !self.selections.is_empty()
    }

    /// Ends the adapter session the commands were sent on. Returns every
    /// pending command, searches first, flagging selections, and forgets the
    /// completed searches and the cached listing because a new session
    /// retains neither.
    fn retire(&mut self) -> Vec<(CatalogIssuer, bool)> {
        self.completed_searches.clear();
        self.listing = None;
        let sent = self.search.take().map(|search| {
            search.log_unanswered();
            (search.issuer, false)
        });
        let queued = mem::take(&mut self.queued_searches)
            .into_iter()
            .map(|search| (search_issuer(&search), false));
        let selections = mem::take(&mut self.selections)
            .into_values()
            .map(|issuer| (issuer, true));
        sent.into_iter().chain(queued).chain(selections).collect()
    }
}

enum CatalogSessionExit {
    /// A non-empty realtime demand arrived while the catalog session was
    /// authenticated; the same login now serves that demand. The handoff is
    /// boxed so the far more common retry and closed exits stay small.
    Demand {
        handoff: Box<CatalogHandoff>,
        generation: u64,
        demand: RithmicRealtimeDemand,
    },
    Retry(u64),
    Closed,
}

fn run_catalog_session(
    runtime: Runtime,
    events: RithmicProviderEvents,
    channels: ProviderChannels<'_>,
    monitors: &mut EnvironmentMonitors,
    mut generation: u64,
    initial_control: RithmicCatalogControl,
) -> CatalogSessionExit {
    let mut session = CatalogHandoff {
        runtime,
        events,
        retries: RithmicRetryScheduler::default(),
        login: channels.login.current(),
        commands: CatalogCommands::disk_backed(),
    };
    let mut history_prewarmed_session = None;
    if let Err(error) = apply_current_environment(
        &mut session.runtime,
        &session.events,
        &mut session.retries,
        monitors.state,
    ) {
        diagnostic!("Aeris Rithmic catalog session could not start: {error}");
        reject_catalog_control(
            channels.catalog_publications,
            &initial_control,
            Some(generation),
        );
        return retry_catalog_session(&mut session.runtime, generation);
    }
    let mut initial_control = Some(initial_control);
    loop {
        match session.poll_catalog(monitors, channels, &mut generation) {
            Ok(true) => continue,
            Ok(false) => {}
            Err(exit) => return exit,
        }
        match channels.realtime_controls.try_recv() {
            Ok(RithmicRealtimeControl::Subscribe(demand)) if !demand.is_empty() => {
                return CatalogSessionExit::Demand {
                    handoff: Box::new(session),
                    generation,
                    demand,
                };
            }
            Ok(RithmicRealtimeControl::Subscribe(_) | RithmicRealtimeControl::Stop)
            | Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => {
                stop_runtime(&mut session.runtime);
                return CatalogSessionExit::Closed;
            }
        }
        if !drive_catalog_commands(
            &AdapterSession {
                runtime: &session.runtime,
                events: &session.events,
            },
            channels,
            generation,
            &mut session.commands,
            initial_control.take(),
            &mut history_prewarmed_session,
        ) {
            stop_runtime(&mut session.runtime);
            return CatalogSessionExit::Closed;
        }
        if let Err(exit) = advance_catalog_session(&mut session, channels, &mut generation) {
            return exit;
        }
        thread::sleep(ADAPTER_CONTROL_WAIT);
    }
}

impl CatalogHandoff {
    fn poll_catalog(
        &mut self,
        monitors: &mut EnvironmentMonitors,
        channels: ProviderChannels<'_>,
        generation: &mut u64,
    ) -> Result<bool, CatalogSessionExit> {
        let (environment, environment_state) = monitors.parts();
        match poll_catalog_environment(
            environment,
            environment_state,
            &mut self.runtime,
            &self.events,
            &mut self.retries,
        ) {
            Ok(true) => {
                let pending = self.commands.has_pending();
                *generation = retire_pending_catalog_generation(
                    channels.catalog_publications,
                    *generation,
                    &mut self.commands,
                );
                if pending {
                    // Restart an offline-born session after retiring its
                    // pending demand so consumers re-demand on the fresh
                    // *generation.
                    return Err(retry_catalog_session(&mut self.runtime, *generation));
                }
                return Ok(true);
            }
            Ok(false) => {}
            Err(()) => {
                stop_runtime(&mut self.runtime);
                return Err(CatalogSessionExit::Closed);
            }
        }
        if channels.login_changed(self.login) {
            *generation = retire_pending_catalog_generation(
                channels.catalog_publications,
                *generation,
                &mut self.commands,
            );
            return Err(retry_catalog_session(&mut self.runtime, *generation));
        }
        Ok(false)
    }
}
fn drive_catalog_commands(
    session: &impl CatalogSession,
    channels: ProviderChannels<'_>,
    generation: u64,
    commands: &mut CatalogCommands,
    mut initial_control: Option<RithmicCatalogControl>,
    history_prewarmed_session: &mut Option<SessionGeneration>,
) -> bool {
    loop {
        let control = initial_control
            .take()
            .map_or_else(|| channels.catalog_controls.try_recv(), Ok);
        match control {
            Ok(control) => dispatch_catalog_control(
                session,
                channels.catalog_publications,
                generation,
                commands,
                control,
            ),
            Err(TryRecvError::Empty) => break,
            Err(TryRecvError::Disconnected) => return false,
        }
    }
    while let Some(callback) = session.try_recv_catalog() {
        if session.active_generation() != Some(callback.generation) {
            continue;
        }
        if let Some(selection) = publish_catalog_callback(
            channels.catalog_publications,
            generation,
            callback.event,
            commands,
        ) {
            // The login stays open: the coordinator answers a resolved
            // selection with a realtime demand for this same generation,
            // and further catalog commands keep working meanwhile.
            channels.publish_catalog(selection);
        }
    }
    dispatch_queued_searches(session, channels.catalog_publications, generation, commands);
    if let Some(ready_generation) = session.streaming_generation()
        && *history_prewarmed_session != Some(ready_generation)
    {
        *history_prewarmed_session = Some(ready_generation);
        channels.signal_history_prewarm();
    }
    true
}

fn advance_catalog_session(
    session: &mut CatalogHandoff,
    channels: ProviderChannels<'_>,
    generation: &mut u64,
) -> Result<(), CatalogSessionExit> {
    let CatalogHandoff {
        runtime,
        events,
        retries,
        commands,
        ..
    } = session;
    if catalog_session_failed(runtime, events, retries) {
        *generation =
            retire_pending_catalog_generation(channels.catalog_publications, *generation, commands);
        return Err(retry_catalog_session(runtime, *generation));
    }
    let restarted = match retries.retry_due(runtime, Instant::now()) {
        Ok(started) => started.is_some(),
        Err(error) => {
            diagnostic!("Aeris Rithmic reconnect start failed: {error}");
            if retries.ticket().is_none() {
                reject_pending_catalog(channels.catalog_publications, *generation, commands);
                return Err(retry_catalog_session(runtime, *generation));
            }
            false
        }
    };
    if restarted {
        *generation =
            retire_pending_catalog_generation(channels.catalog_publications, *generation, commands);
    }
    Ok(())
}

fn catalog_session_failed(
    runtime: &mut Runtime,
    events: &RithmicProviderEvents,
    retries: &mut RithmicRetryScheduler,
) -> bool {
    while events.has_ready() {
        match try_recv_rithmic_event(runtime, events, retries, Instant::now()) {
            Ok(Some(AppliedRithmicEvent::RetryScheduled(_)) | None) => break,
            Ok(Some(AppliedRithmicEvent::TerminalFailure { reason, .. })) => {
                diagnostic!("Aeris Rithmic catalog session failed: {reason:?}");
                return true;
            }
            Err(error) => {
                diagnostic!("Aeris Rithmic catalog callback failed: {error}");
                return true;
            }
            Ok(Some(AppliedRithmicEvent::Semantic(_))) => {}
        }
    }
    false
}

fn poll_catalog_environment(
    environment: &Receiver<EnvironmentMessage>,
    state: &mut EnvironmentState,
    runtime: &mut Runtime,
    events: &RithmicProviderEvents,
    retries: &mut RithmicRetryScheduler,
) -> Result<bool, ()> {
    let event = match environment.try_recv() {
        Ok(EnvironmentMessage::Event(event)) => event,
        Ok(EnvironmentMessage::Failed) | Err(TryRecvError::Disconnected) => return Err(()),
        Err(TryRecvError::Empty) => return Ok(false),
    };
    state.observe(event);
    apply_rithmic_environment_event(runtime, events, retries, event)
        .map(|started| started.is_some())
        .map_err(|_| ())
}

/// The adapter session catalog commands are sent on.
trait CatalogSession {
    fn active_generation(&self) -> Option<SessionGeneration>;

    fn streaming_generation(&self) -> Option<SessionGeneration>;

    fn try_recv_catalog(&self) -> Option<RithmicCatalogCallback>;

    fn search_symbols(
        &self,
        generation: SessionGeneration,
        request: RithmicSymbolSearch,
    ) -> Result<(), RithmicProviderCommandError>;

    fn list_products(
        &self,
        generation: SessionGeneration,
        request: RithmicProductListing,
    ) -> Result<(), RithmicProviderCommandError>;

    fn select_instrument(
        &self,
        generation: SessionGeneration,
        request: RithmicInstrumentSelection,
    ) -> Result<(), RithmicProviderCommandError>;
}

struct AdapterSession<'a> {
    runtime: &'a Runtime,
    events: &'a RithmicProviderEvents,
}

impl CatalogSession for AdapterSession<'_> {
    fn active_generation(&self) -> Option<SessionGeneration> {
        active_generation(self.runtime)
    }

    fn streaming_generation(&self) -> Option<SessionGeneration> {
        match self.runtime.state().ok()? {
            RithmicProviderRuntimeState::Streaming { generation } => Some(generation),
            _ => None,
        }
    }

    fn try_recv_catalog(&self) -> Option<RithmicCatalogCallback> {
        self.events.try_recv_catalog()
    }

    fn search_symbols(
        &self,
        generation: SessionGeneration,
        request: RithmicSymbolSearch,
    ) -> Result<(), RithmicProviderCommandError> {
        self.events.search_symbols(generation, request)
    }

    fn list_products(
        &self,
        generation: SessionGeneration,
        request: RithmicProductListing,
    ) -> Result<(), RithmicProviderCommandError> {
        self.events.list_products(generation, request)
    }

    fn select_instrument(
        &self,
        generation: SessionGeneration,
        request: RithmicInstrumentSelection,
    ) -> Result<(), RithmicProviderCommandError> {
        self.events.select_instrument(generation, request)
    }
}

fn dispatch_catalog_control(
    session: &impl CatalogSession,
    publications: &CatalogPublisher<RithmicCatalogEvent>,
    provider_generation: u64,
    commands: &mut CatalogCommands,
    control: RithmicCatalogControl,
) {
    match control {
        RithmicCatalogControl::Search(search) => {
            submit_search(session, publications, provider_generation, commands, search);
        }
        RithmicCatalogControl::Select(selection) => {
            if let Some(instrument) =
                commands.cached_resolved_instrument(&selection, provider_generation)
            {
                diagnostic!(
                    "Aeris Rithmic catalog selection {}:{} resolved from disk cache",
                    selection.exchange,
                    selection.symbol
                );
                if publications
                    .send(RithmicCatalogEvent::SelectionResolved {
                        consumer_id: selection.consumer_id,
                        command_generation: selection.selection_generation,
                        instrument,
                    })
                    .is_err()
                {
                    // Coordinator closed while shutting down.
                }
                return;
            }
            if let Err(failure) = send_selection(session, commands, &selection) {
                reject_undispatched(
                    publications,
                    provider_generation,
                    &RithmicCatalogControl::Select(selection),
                    failure,
                );
            }
        }
    }
}

/// Answers a search from the cached listing, holds it behind the search in
/// flight, or sends it to the session.
fn submit_search(
    session: &impl CatalogSession,
    publications: &CatalogPublisher<RithmicCatalogEvent>,
    provider_generation: u64,
    commands: &mut CatalogCommands,
    search: SearchProviderInstruments,
) {
    release_lost_search(session, publications, provider_generation, commands);
    if let Some(instruments) = commands.cached_listing(session.active_generation(), &search) {
        if let Some(replaced) = commands.remove_queued_search(search.consumer_id) {
            reject_superseded_search(publications, provider_generation, &replaced);
        }
        diagnostic!(
            "Aeris Rithmic catalog listing search answered from cache with {} results",
            instruments.len()
        );
        publish_search_result(
            publications,
            provider_generation,
            search_issuer(&search),
            instruments,
        );
        return;
    }
    if let Some(instruments) = commands.cached_selectable_search(&search) {
        if let Some(replaced) = commands.remove_queued_search(search.consumer_id) {
            reject_superseded_search(publications, provider_generation, &replaced);
        }
        diagnostic!(
            "Aeris Rithmic catalog symbols search '{}' answered from disk cache with {} results",
            search.query,
            instruments.len()
        );
        publish_search_result(
            publications,
            provider_generation,
            search_issuer(&search),
            instruments,
        );
        return;
    }
    if commands.search_in_flight() {
        if let Some(replaced) = commands.queue_search(search) {
            reject_superseded_search(publications, provider_generation, &replaced);
        }
        return;
    }
    if let Err(failure) = send_search(session, commands, &search) {
        reject_undispatched(
            publications,
            provider_generation,
            &RithmicCatalogControl::Search(search),
            failure,
        );
    }
}

/// Sends waiting searches, oldest consumer first, until one is in flight.
fn dispatch_queued_searches(
    session: &impl CatalogSession,
    publications: &CatalogPublisher<RithmicCatalogEvent>,
    provider_generation: u64,
    commands: &mut CatalogCommands,
) {
    if !commands.search_in_flight() && commands.queued_searches.is_empty() {
        return;
    }
    release_lost_search(session, publications, provider_generation, commands);
    while !commands.search_in_flight()
        && let Some(search) = commands.next_queued_search()
    {
        submit_search(session, publications, provider_generation, commands, search);
    }
}

fn release_lost_search(
    session: &impl CatalogSession,
    publications: &CatalogPublisher<RithmicCatalogEvent>,
    provider_generation: u64,
    commands: &mut CatalogCommands,
) {
    if let Some(lost) = commands.take_lost_search(session.active_generation()) {
        lost.log_unanswered();
        reject_catalog_generation(
            publications,
            lost.issuer,
            Some(provider_generation),
            false,
            ProviderCatalogRejectionReason::DispatchUnavailable,
        );
    }
}

fn reject_superseded_search(
    publications: &CatalogPublisher<RithmicCatalogEvent>,
    provider_generation: u64,
    search: &SearchProviderInstruments,
) {
    reject_catalog_generation(
        publications,
        search_issuer(search),
        Some(provider_generation),
        false,
        ProviderCatalogRejectionReason::SupersededSearch,
    );
}

fn send_search(
    session: &impl CatalogSession,
    commands: &mut CatalogCommands,
    search: &SearchProviderInstruments,
) -> Result<(), CatalogDispatchFailure> {
    let session_generation = session
        .active_generation()
        .ok_or(CatalogDispatchFailure::NoActiveSession)?;
    let request = commands.search_request(search)?;
    let (wire, lane) = (request.generation(), request.lane());
    let sent = Instant::now();
    match request {
        CatalogSearchRequest::Symbols(request) | CatalogSearchRequest::MonthPrefix(request) => {
            session.search_symbols(session_generation, request)
        }
        CatalogSearchRequest::Products(request) => {
            session.list_products(session_generation, request)
        }
    }
    .map_err(CatalogDispatchFailure::Command)?;
    commands.search_sent(wire, lane, session_generation, search, sent);
    Ok(())
}

fn send_selection(
    session: &impl CatalogSession,
    commands: &mut CatalogCommands,
    selection: &SelectProviderInstrument,
) -> Result<(), CatalogDispatchFailure> {
    let session_generation = session
        .active_generation()
        .ok_or(CatalogDispatchFailure::NoActiveSession)?;
    let request = commands.selection_request(selection)?;
    let wire = request.generation();
    session
        .select_instrument(session_generation, request)
        .map_err(CatalogDispatchFailure::Command)?;
    commands.selection_sent(wire, selection);
    Ok(())
}

fn publish_search_result(
    publications: &CatalogPublisher<RithmicCatalogEvent>,
    provider_generation: u64,
    issuer: CatalogIssuer,
    instruments: Vec<ProviderInstrumentSummary>,
) {
    let _ = publications.send(RithmicCatalogEvent::SearchCompleted(
        ProviderInstrumentSearchResult {
            consumer_id: issuer.consumer_id,
            provider: "rithmic".to_string(),
            provider_generation,
            search_generation: issuer.generation,
            instruments,
        },
    ));
}

fn reject_undispatched(
    publications: &CatalogPublisher<RithmicCatalogEvent>,
    provider_generation: u64,
    control: &RithmicCatalogControl,
    failure: CatalogDispatchFailure,
) {
    let (issuer, selection) = catalog_issuer(control);
    let lane = if selection { "selection" } else { "search" };
    diagnostic!("Aeris Rithmic catalog {lane} was not dispatched: {failure:?}");
    reject_catalog_generation(
        publications,
        issuer,
        Some(provider_generation),
        selection,
        failure.reason(),
    );
}

fn contract_summary(result: SymbolSearchResult) -> ProviderInstrumentSummary {
    ProviderInstrumentSummary {
        kind: if is_front_month_alias(&result) {
            ProviderInstrumentKind::FrontMonthAlias
        } else {
            ProviderInstrumentKind::Instrument
        },
        display_symbol: result.symbol.clone(),
        symbol: result.symbol,
        exchange: result.exchange,
        name: result.name,
        product_code: result.product_code,
        instrument_type: result.instrument_type,
        expiration_date: result.expiration_date,
        asset_class: None,
    }
}

fn product_summary(product: ProductCodeResult) -> ProviderInstrumentSummary {
    ProviderInstrumentSummary {
        kind: ProviderInstrumentKind::Product,
        symbol: product.product_code.clone(),
        display_symbol: product.product_code.clone(),
        exchange: product.exchange,
        name: product.name,
        product_code: Some(product.product_code),
        instrument_type: None,
        expiration_date: None,
        asset_class: Some(LISTED_PRODUCT_ASSET_CLASS.to_string()),
    }
}

fn cached_product_to_summary(product: &CachedProduct) -> ProviderInstrumentSummary {
    ProviderInstrumentSummary {
        kind: ProviderInstrumentKind::Product,
        symbol: product.product_code.clone(),
        display_symbol: product.product_code.clone(),
        exchange: product.exchange.clone(),
        name: product.name.clone(),
        product_code: Some(product.product_code.clone()),
        instrument_type: None,
        expiration_date: None,
        asset_class: Some(LISTED_PRODUCT_ASSET_CLASS.to_string()),
    }
}

fn cached_symbol_to_summary(symbol: &CachedSymbol) -> ProviderInstrumentSummary {
    ProviderInstrumentSummary {
        kind: if symbol.is_front_month_alias {
            ProviderInstrumentKind::FrontMonthAlias
        } else {
            ProviderInstrumentKind::Instrument
        },
        display_symbol: symbol.symbol.clone(),
        symbol: symbol.symbol.clone(),
        exchange: symbol.exchange.clone(),
        name: symbol.name.clone(),
        product_code: symbol.product_code.clone(),
        instrument_type: symbol.instrument_type.clone(),
        expiration_date: symbol.expiration_date.clone(),
        asset_class: None,
    }
}

fn cached_instrument_to_install(
    cached: &CachedResolvedInstrument,
    provider_generation: u64,
    selection_generation: u64,
) -> InstallProviderInstrument {
    let has_contract = cached.point_value.is_some()
        || cached.currency.is_some()
        || cached.contract_expiry.is_some()
        || cached.first_notice_date.is_some()
        || cached.last_trade_date.is_some()
        || cached.instrument_class.is_some();
    InstallProviderInstrument {
        provider: "rithmic".to_string(),
        session_generation: provider_generation,
        selection_generation,
        instrument_id: cached.instrument_id.clone(),
        provider_symbol: cached.provider_symbol.clone(),
        display_symbol: cached.display_symbol.clone(),
        venue_id: cached.venue_id.clone(),
        price_scale: cached.price_scale,
        quantity_scale: cached.quantity_scale,
        entitlement_id: cached.entitlement_id.clone(),
        price_increment: cached.price_increment,
        contract_metadata: has_contract.then(|| {
            Box::new(ProviderContractMetadata {
                point_value: cached.point_value.map(|(value, _)| value),
                point_value_scale: cached.point_value.map(|(_, scale)| scale),
                currency: cached.currency.clone(),
                contract_expiry: cached.contract_expiry.clone(),
                first_notice_date: cached.first_notice_date.clone(),
                last_trade_date: cached.last_trade_date.clone(),
                session_hours: Vec::new(),
                order_quantity_increment: None,
                instrument_class: cached.instrument_class,
                ..Default::default()
            })
        }),
    }
}

fn install_to_cached_instrument(
    installed: &InstallProviderInstrument,
    cached_at_unix_secs: u64,
) -> CachedResolvedInstrument {
    let contract = installed.contract_metadata.as_deref();
    CachedResolvedInstrument {
        cached_at_unix_secs,
        instrument_id: installed.instrument_id.clone(),
        provider_symbol: installed.provider_symbol.clone(),
        display_symbol: installed.display_symbol.clone(),
        venue_id: installed.venue_id.clone(),
        price_scale: installed.price_scale,
        quantity_scale: installed.quantity_scale,
        entitlement_id: installed.entitlement_id.clone(),
        price_increment: installed.price_increment,
        point_value: contract.and_then(|meta| Some((meta.point_value?, meta.point_value_scale?))),
        currency: contract.and_then(|meta| meta.currency.clone()),
        contract_expiry: contract.and_then(|meta| meta.contract_expiry.clone()),
        first_notice_date: contract.and_then(|meta| meta.first_notice_date.clone()),
        last_trade_date: contract.and_then(|meta| meta.last_trade_date.clone()),
        instrument_class: contract.and_then(|meta| meta.instrument_class),
    }
}

fn cache_search_results(
    commands: &mut CatalogCommands,
    search: &SentSearch,
    instruments: &[ProviderInstrumentSummary],
) {
    if let Some(cache) = commands.disk_cache.as_mut() {
        let cached: Vec<CachedSymbol> = instruments
            .iter()
            .map(|summary| CachedSymbol {
                is_front_month_alias: summary.kind == ProviderInstrumentKind::FrontMonthAlias,
                symbol: summary.symbol.clone(),
                exchange: summary.exchange.clone(),
                name: summary.name.clone(),
                product_code: summary.product_code.clone(),
                instrument_type: summary.instrument_type.clone(),
                expiration_date: summary.expiration_date.clone(),
            })
            .collect();
        cache.store_search(
            &search.query,
            search.exchange.as_deref(),
            cached,
            unix_now_secs(),
        );
    }
}

fn reject_adapter_command(
    commands: &mut CatalogCommands,
    generation: NonZeroUsize,
) -> Option<(CatalogIssuer, bool)> {
    Some(match commands.rejected(generation)? {
        RejectedCommand::Search(search) => {
            search.log_unanswered();
            (search.issuer, false)
        }
        RejectedCommand::Selection(issuer) => (issuer, true),
    })
}

fn resolve_selection(
    commands: &mut CatalogCommands,
    provider_generation: u64,
    selection_generation: NonZeroUsize,
    instrument: InstrumentDescriptor,
    entitlement_id: String,
) -> Option<RithmicCatalogEvent> {
    let issuer = commands.selection_installed(selection_generation)?;
    let installed = protocol_instrument(
        provider_generation,
        issuer.generation,
        instrument,
        entitlement_id,
    );
    if let Some(cache) = commands.disk_cache.as_mut() {
        cache.store_instrument(install_to_cached_instrument(&installed, unix_now_secs()));
    }
    Some(RithmicCatalogEvent::SelectionResolved {
        consumer_id: issuer.consumer_id,
        command_generation: issuer.generation,
        instrument: installed,
    })
}

fn publish_catalog_callback(
    publications: &CatalogPublisher<RithmicCatalogEvent>,
    provider_generation: u64,
    event: AdapterCatalogEvent,
    commands: &mut CatalogCommands,
) -> Option<RithmicCatalogEvent> {
    match event {
        AdapterCatalogEvent::SearchCompleted {
            search_generation,
            symbols,
            ..
        } => {
            let search = commands.search_completed(search_generation)?;
            let instruments = search.contracts(symbols.results);
            search.log_answered(instruments.len());
            cache_search_results(commands, &search, &instruments);
            publish_search_result(
                publications,
                provider_generation,
                search.issuer,
                instruments,
            );
            None
        }
        AdapterCatalogEvent::ProductsListed {
            session_generation,
            listing_generation,
            products,
        } => {
            // The adapter orders featured products first, then the rest by code.
            let products = products.products.into_iter().map(product_summary).collect();
            let (search, instruments) =
                commands.listing_completed(listing_generation, session_generation, products)?;
            search.log_answered(instruments.len());
            publish_search_result(
                publications,
                provider_generation,
                search.issuer,
                instruments,
            );
            None
        }
        AdapterCatalogEvent::SelectionInstalled {
            selection_generation,
            instrument,
            entitlement_id,
            ..
        } => resolve_selection(
            commands,
            provider_generation,
            selection_generation,
            instrument,
            entitlement_id,
        ),
        AdapterCatalogEvent::CommandRejected {
            command_generation,
            reason,
            ..
        } => {
            let (issuer, selection) = reject_adapter_command(commands, command_generation)?;
            reject_catalog_generation(
                publications,
                issuer,
                Some(provider_generation),
                selection,
                protocol_rejection(reason),
            );
            None
        }
    }
}

/// Rithmic lists a product's front month a second time under the bare product
/// code ("MNQ", "Front Month for MNQ - MNQZ6.CME"). It is a moving alias, not a
/// contract, and the dated contract it points at is listed beside it.
fn is_front_month_alias(result: &SymbolSearchResult) -> bool {
    result.product_code.as_deref() == Some(result.symbol.as_str())
}

/// Orders search results by product, then each exchange's contracts front month
/// first. Rithmic returns them alphabetically, which lists far-dated contracts
/// before the active one. Its expiration dates are `YYYYMMDD`, so text order is
/// date order, and a real-time exchange such as `CME` lists all its contracts
/// before its `CME-Delayed` variant.
fn front_month_first(
    left: &ProviderInstrumentSummary,
    right: &ProviderInstrumentSummary,
) -> std::cmp::Ordering {
    left.product_code
        .cmp(&right.product_code)
        .then_with(|| left.exchange.cmp(&right.exchange))
        .then_with(|| {
            left.expiration_date
                .is_none()
                .cmp(&right.expiration_date.is_none())
        })
        .then_with(|| left.expiration_date.cmp(&right.expiration_date))
        .then_with(|| left.symbol.cmp(&right.symbol))
}

fn protocol_instrument(
    provider_generation: u64,
    selection_generation: u64,
    instrument: InstrumentDescriptor,
    entitlement_id: String,
) -> InstallProviderInstrument {
    let InstrumentDescriptor {
        instrument_id,
        provider_symbol,
        display_symbol,
        venue_id,
        price_scale,
        quantity_scale,
        price_increment,
        contract,
    } = instrument;
    let contract = contract.map(|contract| *contract);
    InstallProviderInstrument {
        provider: "rithmic".to_string(),
        session_generation: provider_generation,
        selection_generation,
        instrument_id,
        provider_symbol,
        display_symbol,
        venue_id,
        price_scale: u32::from(price_scale),
        quantity_scale: u32::from(quantity_scale),
        entitlement_id,
        price_increment,
        contract_metadata: contract.map(|value| {
            Box::new(ProviderContractMetadata {
                point_value: value.point_value.map(|value| value.0),
                point_value_scale: value.point_value.map(|value| u32::from(value.1)),
                currency: value.currency,
                contract_expiry: value.expiration_date,
                first_notice_date: value.first_notice_date,
                last_trade_date: value.last_trade_date,
                session_hours: Vec::new(),
                order_quantity_increment: None,
                instrument_class: value
                    .instrument_class
                    .map(aeris_instruments::InstrumentClass::to_wire_i32),
                ..Default::default()
            })
        }),
    }
}

const fn search_issuer(search: &SearchProviderInstruments) -> CatalogIssuer {
    CatalogIssuer {
        consumer_id: search.consumer_id,
        generation: search.search_generation,
    }
}

/// The issuer of a catalog control and whether it is a selection.
const fn catalog_issuer(control: &RithmicCatalogControl) -> (CatalogIssuer, bool) {
    match control {
        RithmicCatalogControl::Search(search) => (search_issuer(search), false),
        RithmicCatalogControl::Select(selection) => (
            CatalogIssuer {
                consumer_id: selection.consumer_id,
                generation: selection.selection_generation,
            },
            true,
        ),
    }
}

fn reject_catalog_control(
    publications: &CatalogPublisher<RithmicCatalogEvent>,
    control: &RithmicCatalogControl,
    provider_generation: Option<u64>,
) {
    let (issuer, selection) = catalog_issuer(control);
    reject_catalog_generation(
        publications,
        issuer,
        provider_generation,
        selection,
        ProviderCatalogRejectionReason::DispatchUnavailable,
    );
}

fn reject_catalog_generation(
    publications: &CatalogPublisher<RithmicCatalogEvent>,
    issuer: CatalogIssuer,
    provider_generation: Option<u64>,
    selection: bool,
    reason: ProviderCatalogRejectionReason,
) {
    let _ = publications.send(RithmicCatalogEvent::Rejected {
        rejection: ProviderCatalogRejected {
            consumer_id: issuer.consumer_id,
            provider: "rithmic".to_string(),
            provider_generation,
            command_generation: issuer.generation,
            reason,
        },
        selection,
    });
}

/// Fails every pending catalog search and selection with an actionable
/// rejection when their generation is retired. Callers restart the session
/// afterwards so re-demand lands on a generation that can actually connect.
fn reject_pending_catalog(
    publications: &CatalogPublisher<RithmicCatalogEvent>,
    provider_generation: u64,
    commands: &mut CatalogCommands,
) {
    for (issuer, selection) in commands.retire() {
        reject_catalog_generation(
            publications,
            issuer,
            Some(provider_generation),
            selection,
            ProviderCatalogRejectionReason::DispatchUnavailable,
        );
    }
}

/// Retires one provider generation and resolves every command that can no
/// longer receive a callback from it. Consumers can then re-demand on the
/// fresh generation instead of waiting for their outer deadline.
fn retire_pending_catalog_generation(
    publications: &CatalogPublisher<RithmicCatalogEvent>,
    generation: u64,
    commands: &mut CatalogCommands,
) -> u64 {
    reject_pending_catalog(publications, generation, commands);
    next_generation(generation, generation)
}

fn retry_catalog_session(runtime: &mut Runtime, generation: u64) -> CatalogSessionExit {
    stop_runtime(runtime);
    CatalogSessionExit::Retry(generation)
}

fn stop_runtime(runtime: &mut Runtime) {
    if let Err(error) = runtime.stop() {
        diagnostic!("Aeris Rithmic session shutdown failed: {error}");
    }
}

const fn protocol_rejection(reason: RithmicCatalogRejection) -> ProviderCatalogRejectionReason {
    match reason {
        RithmicCatalogRejection::SearchRejected => ProviderCatalogRejectionReason::SearchRejected,
        RithmicCatalogRejection::SupersededSearch => {
            ProviderCatalogRejectionReason::SupersededSearch
        }
        RithmicCatalogRejection::InstrumentUnavailable => {
            ProviderCatalogRejectionReason::InstrumentUnavailable
        }
        RithmicCatalogRejection::SubscriptionRejected => {
            ProviderCatalogRejectionReason::SubscriptionRejected
        }
        RithmicCatalogRejection::SearchDispatchUnavailable
        | RithmicCatalogRejection::SelectionDispatchUnavailable => {
            ProviderCatalogRejectionReason::DispatchUnavailable
        }
    }
}

fn active_generation(runtime: &Runtime) -> Option<SessionGeneration> {
    match runtime.state().ok()? {
        RithmicProviderRuntimeState::Connecting { generation, .. }
        | RithmicProviderRuntimeState::Streaming { generation } => Some(generation),
        RithmicProviderRuntimeState::RecoveryRequired { generation, .. } => generation,
        RithmicProviderRuntimeState::Disconnected
        | RithmicProviderRuntimeState::StopUnconfirmed { .. }
        | RithmicProviderRuntimeState::Suspended
        | RithmicProviderRuntimeState::NetworkUnavailable
        | RithmicProviderRuntimeState::Stopped => None,
    }
}

/// A consumer's result count is an upper bound, so it is capped at the
/// direct-session limit instead of rejecting the whole search.
fn bounded_search_results(requested: u32) -> Option<NonZeroUsize> {
    usize::try_from(requested)
        .ok()
        .map(|requested| requested.min(MAXIMUM_RITHMIC_SEARCH_RESULTS))
        .and_then(NonZeroUsize::new)
}

pub(crate) fn run(channels: ProviderChannels<'_>) {
    let mut environment: Option<EnvironmentMonitors> = None;
    let mut last_generation = 0_u64;
    loop {
        match channels.realtime_controls.try_recv() {
            Ok(RithmicRealtimeControl::Subscribe(demand)) if !demand.is_empty() => {
                let Some(env) = ensure_environment(&mut environment, channels) else {
                    channels.publish_realtime(RithmicRealtimeEvent::Disconnected(
                        demand.requested_generation(),
                        None,
                    ));
                    reject_unavailable_provider(channels);
                    return;
                };
                let generation = next_generation(last_generation, demand.requested_generation());
                match serve_demand(demand, generation, None, channels, env) {
                    DemandExit::Idle(generation) => last_generation = generation,
                    DemandExit::Closed => return,
                }
                continue;
            }
            Ok(RithmicRealtimeControl::Subscribe(_) | RithmicRealtimeControl::Stop)
            | Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => return,
        }

        let control = match channels.catalog_controls.try_recv() {
            Ok(control) => control,
            Err(TryRecvError::Empty) => {
                thread::park_timeout(Duration::from_secs(1));
                continue;
            }
            Err(TryRecvError::Disconnected) => return,
        };
        let Some(env) = ensure_environment(&mut environment, channels) else {
            reject_catalog_control(channels.catalog_publications, &control, None);
            reject_unavailable_provider(channels);
            return;
        };
        match handle_idle_catalog(env, channels, last_generation, control) {
            IdleCatalogOutcome::Unchanged => {}
            IdleCatalogOutcome::Retired(generation) => last_generation = generation,
            IdleCatalogOutcome::Demand {
                handoff,
                generation,
                demand,
            } => {
                let generation = handoff_generation(generation, demand.requested_generation());
                match serve_demand(demand, generation, Some(handoff), channels, env) {
                    DemandExit::Idle(generation) => last_generation = generation,
                    DemandExit::Closed => return,
                }
            }
            IdleCatalogOutcome::Closed => return,
        }
    }
}

fn ensure_environment<'a>(
    slot: &'a mut Option<EnvironmentMonitors>,
    _channels: ProviderChannels<'_>,
) -> Option<&'a mut EnvironmentMonitors> {
    if slot.is_none() {
        match start_environment_monitors() {
            Ok(monitors) => *slot = Some(monitors),
            Err(error) => {
                diagnostic!("Aeris Rithmic provider is unavailable: {error}");
                return None;
            }
        }
    }
    slot.as_mut()
}

enum DemandExit {
    /// Demand ended; the last generation label used.
    Idle(u64),
    Closed,
}

/// Serves realtime demand until it is stopped or emptied, replacing the
/// session only after a transport failure. A handed-over catalog login is used
/// for the first session instead of opening a second ticker-plant login.
fn serve_demand(
    mut demand: RithmicRealtimeDemand,
    mut generation: u64,
    mut handoff: Option<Box<CatalogHandoff>>,
    channels: ProviderChannels<'_>,
    environment: &mut EnvironmentMonitors,
) -> DemandExit {
    let mut transport_recovery = false;
    let mut replacing = false;
    let mut recovery = aeris_market_runtime::plugin::Backoff::new(
        aeris_market_runtime::plugin::ReconnectPolicy::rithmic_recovery(),
        &aeris_market_runtime::plugin::SystemClock,
        0x5249_5448,
    );
    loop {
        let mut stop_requested = false;
        while let Ok(control) = channels.realtime_controls.try_recv() {
            match control {
                RithmicRealtimeControl::Subscribe(newer) => {
                    demand = newer;
                    stop_requested = false;
                }
                RithmicRealtimeControl::Stop => stop_requested = true,
            }
        }
        if stop_requested || demand.is_empty() {
            if let Some(mut handoff) = handoff.take() {
                reject_pending_catalog(
                    channels.catalog_publications,
                    generation,
                    &mut handoff.commands,
                );
                stop_runtime(&mut handoff.runtime);
            }
            return DemandExit::Idle(generation);
        }
        // The adapter scheduler alone retries transport. Non-transport
        // replacements are bounded here and never race an immediate login.
        if let Some(delay) = replacement_delay(replacing, transport_recovery, &mut recovery) {
            thread::park_timeout(delay);
        }
        let (environment_events, environment_state) = environment.parts();
        match run_demand(
            demand,
            generation,
            handoff.take(),
            channels,
            environment_events,
            environment_state,
        ) {
            SelectionExit::Replace {
                demand: replacement,
                generation: replaced,
                transport_recovery: replacement_transport_recovery,
            } => {
                demand = replacement;
                generation = next_generation(replaced, demand.requested_generation());
                transport_recovery = replacement_transport_recovery;
                replacing = true;
            }
            SelectionExit::Idle { generation } => {
                channels.publish_realtime(RithmicRealtimeEvent::Disconnected(generation, None));
                return DemandExit::Idle(generation);
            }
            SelectionExit::Closed { generation } => {
                channels.publish_realtime(RithmicRealtimeEvent::Disconnected(generation, None));
                return DemandExit::Closed;
            }
        }
    }
}

fn replacement_delay(
    replacing: bool,
    transport_recovery: bool,
    recovery: &mut aeris_market_runtime::plugin::Backoff,
) -> Option<Duration> {
    if !replacing || transport_recovery {
        return None;
    }
    let aeris_market_runtime::plugin::RetryDecision::Wait(delay) =
        recovery.failure(aeris_market_runtime::plugin::RetryClass::Transient)
    else {
        unreachable!("Rithmic non-transport recovery has no budget");
    };
    Some(delay.max(Duration::from_secs(1)))
}

/// Generation label for demand served by a handed-over catalog login.
///
/// The live session keeps its catalog label unless the demand was issued
/// under a newer one; labels never regress, and the session is not replaced
/// merely because the label moves forward.
const fn handoff_generation(session: u64, requested: u64) -> u64 {
    if requested > session {
        requested
    } else {
        session
    }
}

enum IdleCatalogOutcome {
    Unchanged,
    /// The catalog session ended without demand; the last generation label used.
    Retired(u64),
    Demand {
        handoff: Box<CatalogHandoff>,
        generation: u64,
        demand: RithmicRealtimeDemand,
    },
    Closed,
}

fn handle_idle_catalog(
    environment: &mut EnvironmentMonitors,
    channels: ProviderChannels<'_>,
    last_generation: u64,
    control: RithmicCatalogControl,
) -> IdleCatalogOutcome {
    let (runtime, events) = match open_catalog_runtime() {
        Ok(opened) => opened,
        Err(error) => {
            diagnostic!("Aeris Rithmic catalog runtime could not open: {error}");
            reject_catalog_control(channels.catalog_publications, &control, None);
            thread::park_timeout(channels.reconnect_delay);
            return IdleCatalogOutcome::Unchanged;
        }
    };
    let generation = next_generation(last_generation, last_generation);
    match run_catalog_session(runtime, events, channels, environment, generation, control) {
        CatalogSessionExit::Demand {
            handoff,
            generation,
            demand,
        } => IdleCatalogOutcome::Demand {
            handoff,
            generation,
            demand,
        },
        CatalogSessionExit::Retry(generation) => IdleCatalogOutcome::Retired(generation),
        CatalogSessionExit::Closed => IdleCatalogOutcome::Closed,
    }
}

fn reject_unavailable_provider(channels: ProviderChannels<'_>) {
    loop {
        while let Ok(control) = channels.catalog_controls.try_recv() {
            reject_catalog_control(channels.catalog_publications, &control, None);
        }
        loop {
            match channels.realtime_controls.try_recv() {
                Ok(RithmicRealtimeControl::Subscribe(demand)) if !demand.is_empty() => {
                    channels.publish_realtime(RithmicRealtimeEvent::Disconnected(
                        demand.requested_generation(),
                        None,
                    ));
                }
                Ok(RithmicRealtimeControl::Subscribe(_) | RithmicRealtimeControl::Stop) => {}
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return,
            }
        }
        thread::park_timeout(Duration::from_secs(1));
    }
}

enum SelectionExit {
    Replace {
        demand: RithmicRealtimeDemand,
        generation: u64,
        transport_recovery: bool,
    },
    Closed {
        generation: u64,
    },
    Idle {
        generation: u64,
    },
}

fn publish_live_catalog_selection(
    publications: &CatalogPublisher<RithmicCatalogEvent>,
    coordinator_wake: Option<&ProviderCoordinatorWake>,
    selection: RithmicCatalogEvent,
) {
    if publications.send(selection).is_ok()
        && let Some(coordinator_wake) = coordinator_wake
    {
        coordinator_wake.notify();
    }
}

fn handle_live_catalog(
    runtime: &mut Runtime,
    events: &RithmicProviderEvents,
    channels: ProviderChannels<'_>,
    generation: u64,
    commands: &mut CatalogCommands,
) -> Option<SelectionExit> {
    loop {
        match channels.catalog_controls.try_recv() {
            Ok(control) => dispatch_catalog_control(
                &AdapterSession { runtime, events },
                channels.catalog_publications,
                generation,
                commands,
                control,
            ),
            Err(TryRecvError::Empty) => break,
            Err(TryRecvError::Disconnected) => {
                stop_runtime(runtime);
                return Some(SelectionExit::Closed { generation });
            }
        }
    }
    while let Some(callback) = events.try_recv_catalog() {
        if active_generation(runtime) != Some(callback.generation) {
            continue;
        }
        if let Some(selection) = publish_catalog_callback(
            channels.catalog_publications,
            generation,
            callback.event,
            commands,
        ) {
            publish_live_catalog_selection(
                channels.catalog_publications,
                Some(channels.coordinator_wake),
                selection,
            );
        }
    }
    dispatch_queued_searches(
        &AdapterSession { runtime, events },
        channels.catalog_publications,
        generation,
        commands,
    );
    None
}

/// Session state entering live demand: either the catalog login handed over
/// intact or a fresh login that still has to connect.
struct LiveSession {
    runtime: Runtime,
    events: RithmicProviderEvents,
    retries: RithmicRetryScheduler,
    commands: CatalogCommands,
    /// Adapter generation already streaming, when the login is handed over.
    streaming: Option<SessionGeneration>,
}

fn live_session_start(handoff: Option<Box<CatalogHandoff>>) -> Result<LiveSession, String> {
    if let Some(handoff) = handoff {
        let handoff = *handoff;
        let streaming = match handoff.runtime.state() {
            Ok(RithmicProviderRuntimeState::Streaming { generation }) => Some(generation),
            _ => None,
        };
        Ok(LiveSession {
            runtime: handoff.runtime,
            events: handoff.events,
            retries: handoff.retries,
            commands: handoff.commands,
            streaming,
        })
    } else {
        let (runtime, events) = open_catalog_runtime()?;
        Ok(LiveSession {
            runtime,
            events,
            retries: RithmicRetryScheduler::default(),
            commands: CatalogCommands::disk_backed(),
            streaming: None,
        })
    }
}

fn run_demand(
    demand: RithmicRealtimeDemand,
    generation: u64,
    handoff: Option<Box<CatalogHandoff>>,
    channels: ProviderChannels<'_>,
    environment: &Receiver<EnvironmentMessage>,
    environment_state: &mut EnvironmentState,
) -> SelectionExit {
    let handed_over = handoff.is_some();
    // Read before a fresh session loads the vault, so a save racing the
    // connection still retires it.
    let login = handoff
        .as_ref()
        .map_or_else(|| channels.login.current(), |handoff| handoff.login);
    let Ok(mut session) = live_session_start(handoff) else {
        channels.publish_realtime(RithmicRealtimeEvent::Disconnected(generation, None));
        return wait_for_replacement(
            channels,
            login,
            environment,
            environment_state,
            generation,
            true,
        );
    };
    channels.publish_realtime(RithmicRealtimeEvent::Connecting(generation));
    let mut current = LiveDemand {
        demand,
        generation,
        dirty: true,
    };
    if session.streaming.is_some() {
        // The handed-over login already discovered its instruments; the
        // catalog loop consumed that callback, so report readiness here.
        channels.publish_realtime(RithmicRealtimeEvent::Connected(generation));
    }
    if !handed_over
        && apply_current_environment(
            &mut session.runtime,
            &session.events,
            &mut session.retries,
            *environment_state,
        )
        .is_err()
    {
        channels.publish_realtime(RithmicRealtimeEvent::Recovering(generation, None));
    }
    let end = current.drive(
        &mut session,
        channels,
        login,
        environment,
        environment_state,
    );
    let generation = current.generation;
    // Every exit has stopped the session, so no callback can still answer
    // its searches or selections.
    reject_pending_catalog(
        channels.catalog_publications,
        generation,
        &mut session.commands,
    );
    match end {
        LiveSessionEnd::Exit(exit) => exit,
        LiveSessionEnd::Failed { transport_recovery } => wait_for_replacement(
            channels,
            login,
            environment,
            environment_state,
            generation,
            transport_recovery,
        ),
    }
}

struct LiveDemand {
    demand: RithmicRealtimeDemand,
    generation: u64,
    dirty: bool,
}

impl LiveDemand {
    fn drive(
        &mut self,
        session: &mut LiveSession,
        channels: ProviderChannels<'_>,
        login: u64,
        environment: &Receiver<EnvironmentMessage>,
        environment_state: &mut EnvironmentState,
    ) -> LiveSessionEnd {
        loop {
            if channels
                .coordinator_wake
                .overflowed("rithmic", self.generation)
            {
                stop_runtime(&mut session.runtime);
                return LiveSessionEnd::Exit(SelectionExit::Replace {
                    demand: std::mem::take(&mut self.demand),
                    generation: self.generation,
                    transport_recovery: true,
                });
            }
            match poll_environment(
                environment,
                environment_state,
                session,
                channels,
                self.generation,
            ) {
                Ok(Some(updated)) => {
                    // The restarted connection is a new adapter session that can
                    // answer none of the commands sent on the previous one.
                    reject_pending_catalog(
                        channels.catalog_publications,
                        self.generation,
                        &mut session.commands,
                    );
                    self.generation = updated;
                    session.streaming = None;
                    self.dirty = true;
                }
                Ok(None) => {}
                Err(()) => {
                    stop_runtime(&mut session.runtime);
                    return LiveSessionEnd::Exit(SelectionExit::Closed {
                        generation: self.generation,
                    });
                }
            }
            if channels.login_changed(login) {
                // Idle publishes a recoverable disconnect, so the coordinator
                // reissues this demand on a session that reads the new login.
                return LiveSessionEnd::Exit(stop_selection(&mut session.runtime, self.generation));
            }
            if let Some(end) = self.process_controls(session, channels) {
                return end;
            }
            if let Some(end) = self.update_subscriptions(session, channels) {
                return end;
            }
            if let Some(end) = self.retry(session, channels) {
                return end;
            }
            std::thread::sleep(ADAPTER_CONTROL_WAIT);
        }
    }

    fn process_controls(
        &mut self,
        session: &mut LiveSession,
        channels: ProviderChannels<'_>,
    ) -> Option<LiveSessionEnd> {
        loop {
            match channels.realtime_controls.try_recv() {
                Ok(RithmicRealtimeControl::Subscribe(replacement)) => {
                    self.demand = replacement;
                    self.dirty = true;
                    if self.demand.is_empty() {
                        return Some(LiveSessionEnd::Exit(stop_selection(
                            &mut session.runtime,
                            self.generation,
                        )));
                    }
                }
                Ok(RithmicRealtimeControl::Stop) => {
                    return Some(LiveSessionEnd::Exit(stop_selection(
                        &mut session.runtime,
                        self.generation,
                    )));
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    stop_runtime(&mut session.runtime);
                    return Some(LiveSessionEnd::Exit(SelectionExit::Closed {
                        generation: self.generation,
                    }));
                }
            }
        }
        if let Some(exit) = handle_live_catalog(
            &mut session.runtime,
            &session.events,
            channels,
            self.generation,
            &mut session.commands,
        ) {
            return Some(LiveSessionEnd::Exit(exit));
        }
        if drain_live_events(
            &mut session.runtime,
            &session.events,
            &mut session.retries,
            channels,
            self.generation,
            &mut session.streaming,
        ) == LiveDrain::SessionEnded
        {
            return Some(LiveSessionEnd::Failed {
                transport_recovery: true,
            });
        }
        None
    }

    fn update_subscriptions(
        &mut self,
        session: &mut LiveSession,
        channels: ProviderChannels<'_>,
    ) -> Option<LiveSessionEnd> {
        if self.dirty
            && session
                .streaming
                .is_some_and(|ready| active_generation(&session.runtime) == Some(ready))
        {
            match replace_live_subscriptions(&session.events, session.streaming, &self.demand) {
                Ok(()) => self.dirty = false,
                Err(RithmicProviderCommandError::QueueFull) => {}
                Err(
                    RithmicProviderCommandError::SessionUnavailable
                    | RithmicProviderCommandError::StaleGeneration,
                ) => session.streaming = None,
                Err(RithmicProviderCommandError::InvalidRequest) => {
                    channels.publish_realtime(RithmicRealtimeEvent::Disconnected(
                        self.generation,
                        None,
                    ));
                    stop_runtime(&mut session.runtime);
                    return Some(LiveSessionEnd::Failed {
                        transport_recovery: false,
                    });
                }
            }
        }
        None
    }

    fn retry(
        &mut self,
        session: &mut LiveSession,
        channels: ProviderChannels<'_>,
    ) -> Option<LiveSessionEnd> {
        let restarted = match session
            .retries
            .retry_due(&mut session.runtime, Instant::now())
        {
            Ok(started) => started.is_some(),
            Err(error) => {
                diagnostic!("Aeris Rithmic reconnect start failed: {error}");
                if session.retries.ticket().is_none() {
                    channels.publish_realtime(RithmicRealtimeEvent::Failed(self.generation, error));
                    stop_runtime(&mut session.runtime);
                    return Some(LiveSessionEnd::Failed {
                        transport_recovery: false,
                    });
                }
                false
            }
        };
        if restarted {
            self.generation = retire_pending_catalog_generation(
                channels.catalog_publications,
                self.generation,
                &mut session.commands,
            );
            session.streaming = None;
            self.dirty = true;
            channels.publish_realtime(RithmicRealtimeEvent::Connecting(self.generation));
        }
        None
    }
}

/// How one live session loop ended. The session is stopped in both cases.
enum LiveSessionEnd {
    Exit(SelectionExit),
    /// The session failed; wait for the coordinator's replacement demand.
    Failed {
        transport_recovery: bool,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum LiveDrain {
    Open,
    /// The session failed and was stopped; wait for replacement demand.
    SessionEnded,
}

fn queue_market_event(
    pending: &mut PendingBooks,
    channels: ProviderChannels<'_>,
    generation: u64,
    event: MarketEvent,
) {
    match event {
        MarketEvent::Trade(mut trade) => {
            pending.flush(channels, generation);
            channels.login.record_l1_active();
            trade.metadata.session_generation = generation;
            channels.publish_realtime(RithmicRealtimeEvent::Trade(generation, trade));
        }
        MarketEvent::Quote(mut quote) => {
            channels.login.record_l1_active();
            quote.metadata.session_generation = generation;
            pending.queue_quote(channels, generation, quote);
        }
        MarketEvent::DepthSnapshot(mut snapshot) => {
            if snapshot.bids.is_empty() && snapshot.asks.is_empty() {
                channels.login.record_l2_unavailable();
            } else {
                channels.login.record_l2_active();
            }
            snapshot.metadata.session_generation = generation;
            pending.queue_depth(channels, generation, snapshot);
        }
        MarketEvent::OrderLevels(mut event) => {
            let metadata = match &mut event {
                OrderLevelEvent::Snapshot(snapshot) => {
                    if !snapshot.orders.is_empty() {
                        channels.login.record_l3_active();
                    }
                    &mut snapshot.metadata
                }
                OrderLevelEvent::Update(update) => {
                    if !update.changes.is_empty() {
                        channels.login.record_l3_active();
                    }
                    &mut update.metadata
                }
                OrderLevelEvent::Reset(reset) => {
                    if matches!(
                        reset.reason,
                        OrderLevelInterruption::SubscriptionRefused
                            | OrderLevelInterruption::SnapshotRefused
                    ) {
                        channels.login.record_l3_unavailable();
                    }
                    &mut reset.metadata
                }
            };
            metadata.session_generation = generation;
            pending.queue_order_levels(channels, generation, event);
        }
        MarketEvent::DepthDelta(_) => pending.flush(channels, generation),
    }
}

fn drain_live_events(
    runtime: &mut Runtime,
    events: &RithmicProviderEvents,
    retries: &mut RithmicRetryScheduler,
    channels: ProviderChannels<'_>,
    generation: u64,
    subscription_generation: &mut Option<SessionGeneration>,
) -> LiveDrain {
    let mut pending = PendingBooks::default();
    for _ in (0..CALLBACK_CAPACITY).take_while(|_| {
        events.has_ready() && !channels.coordinator_wake.overflowed("rithmic", generation)
    }) {
        match try_recv_rithmic_event(runtime, events, retries, Instant::now()) {
            Ok(Some(AppliedRithmicEvent::Semantic(event))) => match event {
                ProviderSessionEvent::InstrumentsDiscovered {
                    generation: ready_generation,
                    ..
                } => {
                    pending.flush(channels, generation);
                    *subscription_generation = Some(ready_generation);
                    channels.signal_history_prewarm();
                    channels.publish_realtime(RithmicRealtimeEvent::Connected(generation));
                }
                ProviderSessionEvent::Market { event, .. } => {
                    queue_market_event(&mut pending, channels, generation, event);
                }
                ProviderSessionEvent::Heartbeat {
                    transport_rtt_nanos,
                    ..
                } => {
                    pending.flush(channels, generation);
                    publish_heartbeat(channels, generation, transport_rtt_nanos);
                }
                ProviderSessionEvent::DiscoveryStarted
                | ProviderSessionEvent::SystemsDiscovered { .. }
                | ProviderSessionEvent::AuthenticationChanged { .. }
                | ProviderSessionEvent::Invalidated { .. }
                | ProviderSessionEvent::Stopped => {
                    pending.flush(channels, generation);
                }
            },
            Ok(Some(AppliedRithmicEvent::RetryScheduled(ticket))) => {
                pending.flush(channels, generation);
                diagnostic!("Aeris Rithmic live session recovering: {:?}", ticket.reason);
                *subscription_generation = None;
                let reason = Some(ticket.reason);
                channels.publish_realtime(RithmicRealtimeEvent::Recovering(generation, reason));
            }
            Ok(Some(AppliedRithmicEvent::TerminalFailure { reason, .. })) => {
                pending.flush(channels, generation);
                diagnostic!("Aeris Rithmic live session failed: {reason:?}");
                channels
                    .publish_realtime(RithmicRealtimeEvent::Disconnected(generation, Some(reason)));
                stop_runtime(runtime);
                return LiveDrain::SessionEnded;
            }
            Err(error) => {
                pending.flush(channels, generation);
                diagnostic!("Aeris Rithmic live callback failed: {error}");
                channels.publish_realtime(RithmicRealtimeEvent::Disconnected(generation, None));
                stop_runtime(runtime);
                return LiveDrain::SessionEnded;
            }
            Ok(None) => {
                pending.flush(channels, generation);
                break;
            }
        }
    }
    pending.flush(channels, generation);
    LiveDrain::Open
}

fn queue_depth_snapshot(
    pending: &mut Option<DepthSnapshot>,
    next: DepthSnapshot,
) -> Option<DepthSnapshot> {
    if let Some(current) = pending.as_ref()
        && current.metadata.provider_id == next.metadata.provider_id
        && current.metadata.instrument_id == next.metadata.instrument_id
        && current.metadata.entitlement_id == next.metadata.entitlement_id
        && current.metadata.session_generation == next.metadata.session_generation
    {
        if next.metadata.source_sequence > current.metadata.source_sequence {
            *pending = Some(next);
        }
        return None;
    }
    pending.replace(next)
}

/// Book publications coalesced within one drain round: a newer aggregate
/// image supersedes the pending one and contiguous order-level updates of one
/// image merge. The two books are independent, so they coalesce independently;
/// every other event flushes both first.
#[derive(Default)]
struct PendingBooks {
    quote: Option<TopOfBookQuote>,
    depth: Option<DepthSnapshot>,
    order_levels: Option<OrderLevelUpdate>,
}

impl PendingBooks {
    fn queue_quote(
        &mut self,
        channels: ProviderChannels<'_>,
        generation: u64,
        next: TopOfBookQuote,
    ) {
        let same_instrument = self.quote.as_ref().is_some_and(|existing| {
            existing.metadata.provider_id == next.metadata.provider_id
                && existing.metadata.instrument_id == next.metadata.instrument_id
                && existing.metadata.entitlement_id == next.metadata.entitlement_id
                && existing.metadata.session_generation == next.metadata.session_generation
        });
        if same_instrument {
            self.quote = Some(next);
        } else if let Some(previous) = self.quote.replace(next) {
            channels.publish_realtime(RithmicRealtimeEvent::Quote(generation, previous));
        }
    }

    fn queue_depth(
        &mut self,
        channels: ProviderChannels<'_>,
        generation: u64,
        next: DepthSnapshot,
    ) {
        if let Some(previous) = queue_depth_snapshot(&mut self.depth, next) {
            channels.publish_realtime(RithmicRealtimeEvent::Depth(generation, previous));
        }
    }

    fn queue_order_levels(
        &mut self,
        channels: ProviderChannels<'_>,
        generation: u64,
        event: OrderLevelEvent,
    ) {
        let OrderLevelEvent::Update(update) = event else {
            self.flush_order_levels(channels, generation);
            channels.publish_realtime(RithmicRealtimeEvent::OrderLevels(generation, event));
            return;
        };
        let unmerged = match self.order_levels.as_mut() {
            Some(pending) => pending.merge(update),
            None => Some(update),
        };
        if let Some(next) = unmerged {
            self.flush_order_levels(channels, generation);
            self.order_levels = Some(next);
        }
    }

    fn flush_order_levels(&mut self, channels: ProviderChannels<'_>, generation: u64) {
        if let Some(update) = self.order_levels.take() {
            channels.publish_realtime(RithmicRealtimeEvent::OrderLevels(
                generation,
                OrderLevelEvent::Update(update),
            ));
        }
    }

    fn flush(&mut self, channels: ProviderChannels<'_>, generation: u64) {
        if let Some(quote) = self.quote.take() {
            channels.publish_realtime(RithmicRealtimeEvent::Quote(generation, quote));
        }
        if let Some(snapshot) = self.depth.take() {
            channels.publish_realtime(RithmicRealtimeEvent::Depth(generation, snapshot));
        }
        self.flush_order_levels(channels, generation);
    }
}

fn publish_heartbeat(
    channels: ProviderChannels<'_>,
    generation: u64,
    transport_rtt_nanos: Option<u64>,
) {
    channels.publish_realtime(RithmicRealtimeEvent::Heartbeat(
        generation,
        transport_rtt_nanos,
    ));
}

fn stop_selection(runtime: &mut Runtime, generation: u64) -> SelectionExit {
    stop_runtime(runtime);
    SelectionExit::Idle { generation }
}

fn poll_environment(
    environment: &Receiver<EnvironmentMessage>,
    state: &mut EnvironmentState,
    session: &mut LiveSession,
    channels: ProviderChannels<'_>,
    generation: u64,
) -> Result<Option<u64>, ()> {
    let event = match environment.try_recv() {
        Ok(EnvironmentMessage::Event(event)) => event,
        Ok(EnvironmentMessage::Failed) | Err(TryRecvError::Disconnected) => return Err(()),
        Err(TryRecvError::Empty) => return Ok(None),
    };
    state.observe(event);
    match apply_rithmic_environment_event(
        &mut session.runtime,
        &session.events,
        &mut session.retries,
        event,
    ) {
        Ok(Some(_)) => {
            let generation = next_generation(generation, generation);
            channels.publish_realtime(RithmicRealtimeEvent::Connecting(generation));
            Ok(Some(generation))
        }
        Ok(None) => {
            channels.publish_realtime(RithmicRealtimeEvent::Disconnected(generation, None));
            Ok(None)
        }
        Err(_) => {
            channels.publish_realtime(RithmicRealtimeEvent::Recovering(generation, None));
            Ok(None)
        }
    }
}

/// Waits after a failed session for replacement demand. A login saved since
/// the failed session read the vault ends the wait as idle: that publishes a
/// recoverable disconnect, and the coordinator reissues its demand. No session
/// exists meanwhile, so catalog commands are rejected instead of left waiting.
fn wait_for_replacement(
    channels: ProviderChannels<'_>,
    login: u64,
    environment: &Receiver<EnvironmentMessage>,
    environment_state: &mut EnvironmentState,
    generation: u64,
    transport_recovery: bool,
) -> SelectionExit {
    loop {
        match environment.try_recv() {
            Ok(EnvironmentMessage::Event(event)) => environment_state.observe(event),
            Ok(EnvironmentMessage::Failed) | Err(TryRecvError::Disconnected) => {
                return SelectionExit::Closed { generation };
            }
            Err(TryRecvError::Empty) => {}
        }
        loop {
            match channels.catalog_controls.try_recv() {
                Ok(control) => {
                    reject_catalog_control(
                        channels.catalog_publications,
                        &control,
                        Some(generation),
                    );
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return SelectionExit::Closed { generation },
            }
        }
        if channels.login_changed(login) {
            return SelectionExit::Idle { generation };
        }
        match channels
            .realtime_controls
            .recv_timeout(ADAPTER_CONTROL_WAIT)
        {
            Ok(RithmicRealtimeControl::Subscribe(demand)) if !demand.is_empty() => {
                return SelectionExit::Replace {
                    demand,
                    generation,
                    transport_recovery,
                };
            }
            Ok(RithmicRealtimeControl::Subscribe(_) | RithmicRealtimeControl::Stop) => {
                return SelectionExit::Idle { generation };
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                return SelectionExit::Closed { generation };
            }
        }
    }
}

fn apply_current_environment(
    runtime: &mut Runtime,
    events: &RithmicProviderEvents,
    retries: &mut RithmicRetryScheduler,
    state: EnvironmentState,
) -> Result<(), &'static str> {
    if state.network == NetworkEvent::Unavailable {
        apply_rithmic_environment_event(
            runtime,
            events,
            retries,
            RithmicEnvironmentEvent::Network(NetworkEvent::Unavailable),
        )
        .map_err(|_| "Rithmic native network state could not be applied")?;
    }
    if state.suspended {
        apply_rithmic_environment_event(
            runtime,
            events,
            retries,
            RithmicEnvironmentEvent::Power(PowerEvent::Suspending),
        )
        .map_err(|_| "Rithmic native power state could not be applied")?;
    }
    if state.network != NetworkEvent::Unavailable && !state.suspended {
        runtime
            .request_connection()
            .map_err(|_| "Rithmic connection could not start")?;
    }
    Ok(())
}

fn start_environment_monitors() -> Result<EnvironmentMonitors, &'static str> {
    let network = NativeNetworkMonitor::connect()
        .map_err(|_| "Rithmic native network monitor is unavailable")?;
    let initial_network = network.current();
    let network_cancellation = network.cancellation();
    let power =
        NativePowerMonitor::connect().map_err(|_| "Rithmic native power monitor is unavailable")?;
    let power_cancellation = power.cancellation();
    let (sender, receiver) = mpsc::sync_channel(ENVIRONMENT_CAPACITY);
    let mut network = network;
    let network_worker = spawn_environment_monitor(
        "aeris-engine-rithmic-network-monitor",
        sender.clone(),
        move || {
            network
                .next_event()
                .map(RithmicEnvironmentEvent::Network)
                .map_err(|_| ())
        },
    )
    .map_err(|_| "Rithmic native environment monitor could not start")?;
    let mut power = power;
    let Ok(power_worker) =
        spawn_environment_monitor("aeris-engine-rithmic-power-monitor", sender, move || {
            power
                .next_event()
                .map(RithmicEnvironmentEvent::Power)
                .map_err(|_| ())
        })
    else {
        drop(receiver);
        network_cancellation.cancel();
        power_cancellation.cancel();
        let _ = network_worker.join();
        return Err("Rithmic native environment monitor could not start");
    };
    Ok(EnvironmentMonitors {
        events: Some(receiver),
        state: EnvironmentState {
            network: initial_network,
            suspended: false,
        },
        network_cancellation: Some(network_cancellation),
        power_cancellation: Some(power_cancellation),
        network_worker: Some(network_worker),
        power_worker: Some(power_worker),
    })
}

fn spawn_environment_monitor(
    name: &'static str,
    sender: SyncSender<EnvironmentMessage>,
    mut next: impl FnMut() -> Result<RithmicEnvironmentEvent, ()> + Send + 'static,
) -> std::io::Result<thread::JoinHandle<()>> {
    thread::Builder::new()
        .name(name.to_string())
        .spawn(move || {
            loop {
                match next() {
                    Ok(event) if sender.send(EnvironmentMessage::Event(event)).is_ok() => {}
                    Ok(_) => return,
                    Err(()) => {
                        let _ = sender.send(EnvironmentMessage::Failed);
                        return;
                    }
                }
            }
        })
}

fn provider_instrument(
    demand: &RithmicInstrumentDemand,
) -> Result<RithmicProviderInstrument, RithmicProviderCommandError> {
    let selected = &demand.instrument;
    let descriptor = InstrumentDescriptor {
        instrument_id: selected.instrument_id.clone(),
        provider_symbol: selected.provider_symbol.clone(),
        display_symbol: selected.display_symbol.clone(),
        venue_id: selected.venue_id.clone(),
        price_scale: u8::try_from(selected.price_scale)
            .map_err(|_| RithmicProviderCommandError::InvalidRequest)?,
        quantity_scale: u8::try_from(selected.quantity_scale)
            .map_err(|_| RithmicProviderCommandError::InvalidRequest)?,
        price_increment: selected.price_increment,
        contract: selected.contract_metadata.as_deref().map(|metadata| {
            Box::new(InstrumentContractMetadata {
                point_value: metadata
                    .point_value
                    .zip(metadata.point_value_scale)
                    .and_then(|(value, scale)| {
                        u8::try_from(scale).ok().map(|scale| (value, scale))
                    }),
                currency: metadata.currency.clone(),
                expiration_date: metadata.contract_expiry.clone(),
                first_notice_date: metadata.first_notice_date.clone(),
                last_trade_date: metadata.last_trade_date.clone(),
                instrument_class: metadata
                    .instrument_class
                    .and_then(aeris_instruments::InstrumentClass::from_wire_i32),
            })
        }),
    };
    Ok(RithmicProviderInstrument {
        descriptor,
        entitlement_id: selected.entitlement_id.clone(),
        subscription: RithmicReadOnlySubscription::try_new(
            [
                demand
                    .streams
                    .contains(MarketStream::Trades)
                    .then_some(RithmicDataFamily::Trades),
                demand
                    .streams
                    .contains(MarketStream::Quotes)
                    .then_some(RithmicDataFamily::Quotes),
                demand
                    .streams
                    .contains(MarketStream::Depth)
                    .then_some(RithmicDataFamily::OrderBook),
            ]
            .into_iter()
            .flatten(),
        )
        .map_err(|_| RithmicProviderCommandError::InvalidRequest)?,
        order_levels: demand.order_levels,
    })
}

fn replace_live_subscriptions(
    events: &RithmicProviderEvents,
    generation: Option<SessionGeneration>,
    demand: &RithmicRealtimeDemand,
) -> Result<(), RithmicProviderCommandError> {
    let generation = generation.ok_or(RithmicProviderCommandError::SessionUnavailable)?;
    let instruments = demand
        .instruments
        .iter()
        .map(provider_instrument)
        .collect::<Result<Vec<_>, _>>()?;
    events.replace_subscriptions(generation, instruments)
}

fn open_catalog_runtime() -> Result<(Runtime, RithmicProviderEvents), String> {
    open_runtime_with_instruments(Vec::new())
}

fn open_runtime_with_instruments(
    instruments: Vec<RithmicProviderInstrument>,
) -> Result<(Runtime, RithmicProviderEvents), String> {
    let provider = RithmicProviderConfig::try_new(
        RITHMIC_APPLICATION_NAME,
        env!("CARGO_PKG_VERSION"),
        RithmicSessionLimits::default(),
        MESSAGE_SILENCE,
        instruments,
    )
    .map_err(|_| "Rithmic live provider configuration is invalid".to_string())?;
    let limits = RithmicCallbackLimits::try_new(
        nonzero(CALLBACK_CAPACITY),
        nonzero(CALLBACK_BYTES),
        nonzero(CALLBACK_DEPTH_LEVELS),
    )
    .map_err(|_| "Rithmic live callback limits are invalid".to_string())?;
    let (driver, events) = RithmicProviderDriver::new(provider, limits);
    let vault = NativeCredentialVault::new(RITHMIC_VAULT_SERVICE)
        .map_err(|_| "Rithmic live credential vault is unavailable".to_string())?;
    let runtime = RithmicProviderRuntime::try_new(
        vault,
        driver,
        RITHMIC_LOGIN_VAULT_KEY,
        RithmicProviderRuntimeConfig::new(nonzero(MAXIMUM_RITHMIC_CREDENTIAL_BLOB_BYTES)),
    )
    .map_err(|_| "Rithmic live runtime is unavailable".to_string())?;
    Ok((runtime, events))
}

const fn next_generation(previous: u64, requested: u64) -> u64 {
    let incremented = previous.saturating_add(1);
    if requested > incremented {
        requested
    } else {
        incremented
    }
}

const fn nonzero(value: usize) -> NonZeroUsize {
    match NonZeroUsize::new(value) {
        Some(value) => value,
        None => NonZeroUsize::MIN,
    }
}

pub(crate) const fn invalidation_fault(
    reason: Option<ProviderInvalidationReason>,
) -> aeris_market_runtime::plugin::ProviderFault {
    use aeris_market_runtime::plugin::{ProviderFault, ProviderFaultKind};
    match reason {
        Some(ProviderInvalidationReason::Transport) => ProviderFault {
            kind: ProviderFaultKind::Transport,
            auto_recovers: true,
            detail: "Rithmic transport connection failed",
        },
        Some(ProviderInvalidationReason::Authentication) => ProviderFault {
            kind: ProviderFaultKind::Authentication,
            auto_recovers: false,
            detail: "Rithmic refused the saved login; check the user ID, password and system, and that the account has market data and Aeris enabled",
        },
        Some(ProviderInvalidationReason::SessionReplaced) => ProviderFault {
            kind: ProviderFaultKind::SessionReplaced,
            auto_recovers: false,
            detail: "Rithmic disconnected this session because this account was signed in elsewhere. Close the other session and reconnect in Accounts.",
        },
        Some(ProviderInvalidationReason::AgreementRequired) => ProviderFault {
            kind: ProviderFaultKind::AgreementRequired,
            auto_recovers: false,
            detail: "Rithmic account requires an agreement before market data can stream",
        },
        Some(ProviderInvalidationReason::UnsupportedSystem) => ProviderFault {
            kind: ProviderFaultKind::UnsupportedSystem,
            auto_recovers: false,
            detail: "The selected Rithmic system is not offered on this server",
        },
        Some(ProviderInvalidationReason::SchemaMismatch) => ProviderFault {
            kind: ProviderFaultKind::SchemaMismatch,
            auto_recovers: false,
            detail: "Rithmic protocol schema does not match the installed provider kit",
        },
        Some(ProviderInvalidationReason::HeartbeatSilence) => ProviderFault {
            kind: ProviderFaultKind::HeartbeatSilence,
            auto_recovers: true,
            detail: "Rithmic heartbeat response timed out",
        },
        Some(ProviderInvalidationReason::MessageSilence) => ProviderFault {
            kind: ProviderFaultKind::MessageSilence,
            auto_recovers: true,
            detail: "Rithmic market-data stream stopped producing messages",
        },
        Some(ProviderInvalidationReason::SequenceGap) => ProviderFault {
            kind: ProviderFaultKind::SequenceGap,
            auto_recovers: true,
            detail: "Rithmic market-data sequence continuity was lost",
        },
        Some(ProviderInvalidationReason::QueueOverflow) => ProviderFault {
            kind: ProviderFaultKind::QueueOverflow,
            auto_recovers: true,
            detail: "Rithmic callback queue overflowed before market data could be consumed",
        },
        Some(ProviderInvalidationReason::MalformedMessage) => ProviderFault {
            kind: ProviderFaultKind::MalformedMessage,
            auto_recovers: true,
            detail: "Rithmic sent an unexpected protocol frame; reconnecting",
        },
        None => ProviderFault {
            kind: ProviderFaultKind::Transient,
            auto_recovers: true,
            detail: "Rithmic live session is recovering",
        },
    }
}

pub(crate) fn into_wire_provider_event(
    event: RithmicRealtimeEvent,
) -> aeris_market_runtime::plugin::WireProviderEvent {
    use aeris_market_runtime::plugin::{
        ProviderDisconnect, ProviderEventKind, ProviderTradeBatch, WireProviderEvent,
    };
    let generation = event.generation();
    let kind = match event {
        RithmicRealtimeEvent::Connecting(_) => ProviderEventKind::Connecting,
        RithmicRealtimeEvent::Connected(_) => ProviderEventKind::Connected,
        RithmicRealtimeEvent::Heartbeat(_, rtt) => ProviderEventKind::Heartbeat(rtt),
        RithmicRealtimeEvent::Failed(_, _error) => ProviderEventKind::Failed(
            "Rithmic reconnect could not start; check provider configuration".into(),
        ),
        RithmicRealtimeEvent::Recovering(_, reason) => {
            ProviderEventKind::recovering_from_fault(invalidation_fault(reason))
        }
        RithmicRealtimeEvent::Disconnected(_, reason) => ProviderEventKind::Disconnected(
            ProviderDisconnect::from_fault(invalidation_fault(reason)),
        ),
        RithmicRealtimeEvent::Trade(_, trade) => {
            ProviderEventKind::Trades(ProviderTradeBatch::One(trade))
        }
        RithmicRealtimeEvent::Quote(_, quote) => ProviderEventKind::Quote(quote),
        RithmicRealtimeEvent::Depth(_, depth) => ProviderEventKind::Depth(depth),
        RithmicRealtimeEvent::OrderLevels(_, event) => ProviderEventKind::OrderLevels(event),
    };
    WireProviderEvent {
        provider: "rithmic",
        generation,
        kind,
    }
}

#[cfg(test)]
mod tests {
    use std::{
        cell::{Cell, RefCell},
        collections::VecDeque,
        num::{NonZeroU64, NonZeroUsize},
        sync::mpsc,
        time::Instant,
    };

    use super::{
        CatalogCommands, CatalogDispatchFailure, CatalogIssuer, CatalogSearchRequest,
        CatalogSession, EnvironmentState, MAXIMUM_RITHMIC_RETAINED_SEARCHES,
        MAXIMUM_RITHMIC_SEARCH_RESULTS, RithmicCatalogCallback, RithmicCatalogControl,
        RithmicCatalogEvent, RithmicInstrumentSelection, RithmicProductListing,
        RithmicProviderCommandError, RithmicRealtimeControl, RithmicRealtimeEvent,
        RithmicSymbolSearch, SearchLane, SentSearch, SessionGeneration, bounded_search_results,
        dispatch_catalog_control, dispatch_queued_searches, next_generation,
        publish_catalog_callback, queue_depth_snapshot, reject_catalog_generation,
        reject_pending_catalog, reject_undispatched, retire_pending_catalog_generation,
    };
    use aeris_market_data::{
        BookSide, DepthSnapshot, EventMetadata, OrderLevelChange, OrderLevelEvent,
        OrderLevelSnapshot, OrderLevelUpdate, QualifiedTimestamp,
    };
    use aeris_market_runtime::{
        InstrumentSearchCategories, ProviderCatalogRejectionReason, ProviderInstrumentKind,
        ProviderInstrumentSearchResult, SearchProviderInstruments, SelectProviderInstrument,
    };
    use aeris_platform_runtime::{NetworkEvent, PowerEvent};
    use aeris_rithmic_protocol_adapter::{
        CollectedProducts, CollectedSymbols, InstrumentType, ProductCodeResult,
        RithmicCatalogEvent as AdapterCatalogEvent, RithmicCatalogRejection,
        RithmicEnvironmentEvent, SearchPattern, SymbolSearchResult,
    };

    #[test]
    fn terminal_rithmic_failures_do_not_auto_resubscribe() {
        use aeris_rithmic_protocol_adapter::ProviderInvalidationReason;
        for reason in [
            ProviderInvalidationReason::Authentication,
            ProviderInvalidationReason::SessionReplaced,
            ProviderInvalidationReason::AgreementRequired,
            ProviderInvalidationReason::UnsupportedSystem,
            ProviderInvalidationReason::SchemaMismatch,
        ] {
            assert!(
                !super::invalidation_fault(Some(reason)).auto_recovers,
                "{reason:?}"
            );
        }
        for reason in [
            ProviderInvalidationReason::Transport,
            ProviderInvalidationReason::HeartbeatSilence,
            ProviderInvalidationReason::MessageSilence,
            ProviderInvalidationReason::SequenceGap,
            ProviderInvalidationReason::QueueOverflow,
            ProviderInvalidationReason::MalformedMessage,
        ] {
            assert!(
                super::invalidation_fault(Some(reason)).auto_recovers,
                "{reason:?}"
            );
        }
        assert!(super::invalidation_fault(None).auto_recovers);
    }

    #[test]
    fn reconnect_transport_uses_only_adapter_and_nontransport_is_bounded() {
        use crate::ScriptedClock;
        use aeris_market_runtime::plugin::{Backoff, ReconnectPolicy};
        let clock = ScriptedClock::new(42);
        let mut backoff = Backoff::new(ReconnectPolicy::rithmic_recovery(), &clock, 10);
        assert_eq!(super::replacement_delay(false, false, &mut backoff), None);
        assert_eq!(super::replacement_delay(true, true, &mut backoff), None);
        for _ in 0..20 {
            let delay = super::replacement_delay(true, false, &mut backoff)
                .expect("super::replacement_delay should be present");
            assert!(delay >= std::time::Duration::from_secs(1));
            assert!(delay <= std::time::Duration::from_secs(30));
        }
    }

    #[test]
    fn oversized_consumer_search_bound_is_capped_at_the_session_limit() {
        assert_eq!(
            bounded_search_results(256).map(NonZeroUsize::get),
            Some(MAXIMUM_RITHMIC_SEARCH_RESULTS)
        );
        assert_eq!(bounded_search_results(32).map(NonZeroUsize::get), Some(32));
        assert_eq!(bounded_search_results(0), None);
    }

    #[test]
    fn engine_generation_never_regresses_across_catalog_replacements_and_retries() {
        assert_eq!(next_generation(0, 7), 7);
        assert_eq!(next_generation(7, 7), 8);
        assert_eq!(next_generation(8, 12), 12);
        assert_eq!(next_generation(u64::MAX, 1), u64::MAX);
    }

    fn depth_snapshot(instrument_id: &str, source_sequence: u64) -> DepthSnapshot {
        DepthSnapshot {
            metadata: EventMetadata {
                provider_id: "rithmic".to_string(),
                instrument_id: instrument_id.to_string(),
                entitlement_id: format!("rithmic-test:{instrument_id}"),
                source_sequence,
                session_generation: 7,
                timestamps: QualifiedTimestamp {
                    exchange_unix_nanos: Some(
                        i64::try_from(source_sequence).expect("test sequence"),
                    ),
                    provider_unix_nanos: None,
                    received_unix_nanos: i64::try_from(source_sequence).expect("test sequence") + 1,
                },
            },
            bids: Vec::new(),
            asks: Vec::new(),
        }
    }

    #[test]
    fn consecutive_depth_snapshots_keep_only_newest_complete_image_per_instrument() {
        let mut pending = None;
        assert!(queue_depth_snapshot(&mut pending, depth_snapshot("MNQ", 1)).is_none());
        assert!(queue_depth_snapshot(&mut pending, depth_snapshot("MNQ", 2)).is_none());
        assert!(
            queue_depth_snapshot(&mut pending, depth_snapshot("MNQ", 1)).is_none(),
            "a stale complete image must not replace the newer pending image"
        );
        assert_eq!(
            pending
                .as_ref()
                .map(|snapshot| snapshot.metadata.source_sequence),
            Some(2)
        );

        let emitted = queue_depth_snapshot(&mut pending, depth_snapshot("ES", 3))
            .expect("a different instrument flushes the previous complete image");
        assert_eq!(emitted.metadata.instrument_id, "MNQ");
        assert_eq!(emitted.metadata.source_sequence, 2);
        assert_eq!(
            pending
                .as_ref()
                .map(|snapshot| snapshot.metadata.instrument_id.as_str()),
            Some("ES")
        );
    }

    fn order_level_update(previous_revision: u64) -> OrderLevelUpdate {
        OrderLevelUpdate {
            metadata: depth_snapshot("MNQ", 10 + previous_revision).metadata,
            image: 1,
            previous_revision,
            revision: previous_revision + 1,
            provider_sequence: Some(10 + previous_revision),
            changes: vec![OrderLevelChange::Delete {
                order_id: format!("order-{previous_revision}"),
                side: BookSide::Bid,
                price: 100,
            }],
        }
    }

    fn with_test_channels(
        test: impl FnOnce(super::ProviderChannels<'_>, std::sync::mpsc::Receiver<RithmicRealtimeEvent>),
    ) {
        let (_catalog_sender, catalog_controls) = mpsc::sync_channel(1);
        let (catalog_events, _catalog_published) = mpsc::sync_channel(1);
        let catalog_publications = super::CatalogPublisher::new(
            catalog_events,
            "rithmic",
            aeris_market_runtime::plugin::ProviderCoordinatorWake::for_tests(),
        );
        let (_realtime_sender, realtime_controls) = mpsc::sync_channel(1);
        let (realtime_publications, published) = mpsc::sync_channel(8);
        let coordinator_wake = aeris_market_runtime::plugin::ProviderCoordinatorWake::for_tests();
        let login = super::RithmicLoginRevision::default();
        let history_prewarm = std::sync::atomic::AtomicBool::new(false);
        let channels = super::ProviderChannels {
            catalog_controls: &catalog_controls,
            catalog_publications: &catalog_publications,
            realtime_controls: &realtime_controls,
            realtime_publications: &realtime_publications,
            coordinator_wake: &coordinator_wake,
            reconnect_delay: std::time::Duration::ZERO,
            login: &login,
            history_prewarm: &history_prewarm,
        };
        test(channels, published);
    }

    #[test]
    fn closed_rithmic_event_lane_invalidates_delivery() {
        with_test_channels(|channels, published| {
            drop(published);
            channels.publish_realtime(super::RithmicRealtimeEvent::Connected(7));
            assert!(channels.coordinator_wake.overflowed("rithmic", 7));
        });
    }

    #[test]
    fn a_drain_round_merges_contiguous_order_level_updates_independently_of_depth() {
        with_test_channels(|channels, published| {
            let mut pending = super::PendingBooks::default();

            pending.queue_order_levels(channels, 7, OrderLevelEvent::Update(order_level_update(0)));
            pending.queue_depth(channels, 7, depth_snapshot("MNQ", 5));
            pending.queue_order_levels(channels, 7, OrderLevelEvent::Update(order_level_update(1)));
            pending.queue_depth(channels, 7, depth_snapshot("MNQ", 6));
            assert!(
                published.try_recv().is_err(),
                "contiguous updates and a newer aggregate image stay pending"
            );

            pending.queue_order_levels(channels, 7, OrderLevelEvent::Update(order_level_update(3)));
            let Ok(RithmicRealtimeEvent::OrderLevels(7, OrderLevelEvent::Update(merged))) =
                published.try_recv()
            else {
                panic!("a discontinuous update flushes the merged one first");
            };
            assert_eq!(
                (
                    merged.previous_revision,
                    merged.revision,
                    merged.changes.len(),
                    merged.provider_sequence
                ),
                (0, 2, 2, Some(11))
            );

            pending.queue_order_levels(
                channels,
                7,
                OrderLevelEvent::Snapshot(OrderLevelSnapshot {
                    metadata: depth_snapshot("MNQ", 20).metadata,
                    image: 2,
                    revision: 0,
                    provider_sequence: Some(20),
                    orders: Vec::new(),
                }),
            );
            assert!(matches!(
                published.try_recv(),
                Ok(RithmicRealtimeEvent::OrderLevels(7, OrderLevelEvent::Update(update)))
                    if (update.previous_revision, update.revision) == (3, 4)
            ));
            assert!(
                matches!(
                    published.try_recv(),
                    Ok(RithmicRealtimeEvent::OrderLevels(7, OrderLevelEvent::Snapshot(snapshot)))
                        if snapshot.image == 2
                ),
                "a covering image is never held behind an older update"
            );

            pending.flush(channels, 7);
            assert!(matches!(
                published.try_recv(),
                Ok(RithmicRealtimeEvent::Depth(7, snapshot)) if snapshot.metadata.source_sequence == 6
            ));
            assert!(published.try_recv().is_err());
        });
    }
    type Publications = (
        super::CatalogPublisher<RithmicCatalogEvent>,
        mpsc::Receiver<RithmicCatalogEvent>,
    );

    fn publications(capacity: usize) -> Publications {
        let (sender, published) = mpsc::sync_channel(capacity);
        (
            super::CatalogPublisher::new(
                sender,
                "rithmic",
                aeris_market_runtime::plugin::ProviderCoordinatorWake::for_tests(),
            ),
            published,
        )
    }

    const fn issuer(consumer_id: u64, generation: u64) -> CatalogIssuer {
        CatalogIssuer {
            consumer_id,
            generation,
        }
    }

    fn wire(value: usize) -> NonZeroUsize {
        NonZeroUsize::new(value).expect("wire generations are non-zero")
    }

    fn search_control(consumer_id: u64, generation: u64, query: &str) -> SearchProviderInstruments {
        SearchProviderInstruments {
            consumer_id,
            search_generation: generation,
            startup_resolve: false,
            provider: "rithmic".into(),
            query: query.into(),
            maximum_results: 32,
            categories: InstrumentSearchCategories::ALL,
            exchange: None,
        }
    }

    fn selection_control(
        consumer_id: u64,
        selection_generation: u64,
        search_generation: u64,
        symbol: &str,
    ) -> SelectProviderInstrument {
        SelectProviderInstrument {
            consumer_id,
            selection_generation,
            search_generation,
            provider: "rithmic".into(),
            symbol: symbol.into(),
            exchange: "CME".into(),
            entitlement_id: format!("rithmic-test:CME:{symbol}"),
            ..SelectProviderInstrument::default()
        }
    }

    fn session_generation(value: u64) -> SessionGeneration {
        SessionGeneration::new(NonZeroU64::new(value).expect("session generations are non-zero"))
    }

    fn sent_search(issuer: CatalogIssuer, wire: NonZeroUsize) -> SentSearch {
        SentSearch {
            issuer,
            wire,
            session: session_generation(1),
            lane: SearchLane::Symbols,
            query: String::new(),
            exchange: None,
            maximum_results: 32,
            sent: Instant::now(),
        }
    }

    fn issue_search(
        commands: &mut CatalogCommands,
        search: &SearchProviderInstruments,
    ) -> NonZeroUsize {
        let request = commands.search_request(search).expect("search validates");
        let wire = request.generation();
        commands.search_sent(
            wire,
            request.lane(),
            session_generation(1),
            search,
            Instant::now(),
        );
        wire
    }

    /// A command the adapter session received.
    #[derive(Debug, Eq, PartialEq)]
    enum SessionCommand {
        Symbols {
            query: String,
            exchange: Option<String>,
        },
        Listing {
            maximum_results: usize,
        },
        Selection,
    }

    /// An adapter session that records what reaches it.
    struct RecordingSession {
        generation: Cell<Option<SessionGeneration>>,
        received: RefCell<Vec<(NonZeroUsize, SessionCommand)>>,
        callbacks: RefCell<VecDeque<RithmicCatalogCallback>>,
    }

    impl RecordingSession {
        fn on(generation: u64) -> Self {
            Self {
                generation: Cell::new(Some(session_generation(generation))),
                received: RefCell::new(Vec::new()),
                callbacks: RefCell::default(),
            }
        }

        fn take(&self) -> Vec<(NonZeroUsize, SessionCommand)> {
            self.received.take()
        }

        fn respond(&self, event: AdapterCatalogEvent) {
            self.callbacks
                .borrow_mut()
                .push_back(RithmicCatalogCallback {
                    generation: self.generation.get().expect("connected fixture"),
                    event,
                });
        }
    }

    impl CatalogSession for RecordingSession {
        fn active_generation(&self) -> Option<SessionGeneration> {
            self.generation.get()
        }

        fn streaming_generation(&self) -> Option<SessionGeneration> {
            self.active_generation()
        }

        fn try_recv_catalog(&self) -> Option<RithmicCatalogCallback> {
            self.callbacks.borrow_mut().pop_front()
        }

        fn search_symbols(
            &self,
            _: SessionGeneration,
            request: RithmicSymbolSearch,
        ) -> Result<(), RithmicProviderCommandError> {
            self.received.borrow_mut().push((
                request.generation(),
                SessionCommand::Symbols {
                    query: request.query().to_string(),
                    exchange: request.exchange().map(str::to_string),
                },
            ));
            Ok(())
        }

        fn list_products(
            &self,
            _: SessionGeneration,
            request: RithmicProductListing,
        ) -> Result<(), RithmicProviderCommandError> {
            self.received.borrow_mut().push((
                request.generation(),
                SessionCommand::Listing {
                    maximum_results: request.maximum_results().get(),
                },
            ));
            Ok(())
        }

        fn select_instrument(
            &self,
            _: SessionGeneration,
            request: RithmicInstrumentSelection,
        ) -> Result<(), RithmicProviderCommandError> {
            self.received
                .borrow_mut()
                .push((request.generation(), SessionCommand::Selection));
            Ok(())
        }
    }

    fn submit(
        session: &RecordingSession,
        publications: &super::CatalogPublisher<RithmicCatalogEvent>,
        commands: &mut CatalogCommands,
        search: SearchProviderInstruments,
    ) {
        dispatch_catalog_control(
            session,
            publications,
            7,
            commands,
            RithmicCatalogControl::Search(search),
        );
    }

    fn symbols(query: &str) -> SessionCommand {
        SessionCommand::Symbols {
            query: query.to_string(),
            exchange: None,
        }
    }

    fn listed(products: &[(&str, &str)]) -> CollectedProducts {
        CollectedProducts {
            products: products
                .iter()
                .map(|(product_code, exchange)| ProductCodeResult {
                    product_code: (*product_code).to_string(),
                    exchange: (*exchange).to_string(),
                    name: None,
                })
                .collect(),
            duplicate_count: 0,
        }
    }

    fn complete_listing(
        publications: &super::CatalogPublisher<RithmicCatalogEvent>,
        commands: &mut CatalogCommands,
        session_generation: u64,
        wire: NonZeroUsize,
        products: CollectedProducts,
    ) {
        let callback = AdapterCatalogEvent::products_listed(
            NonZeroU64::new(session_generation).expect("non-zero session"),
            wire,
            products,
        );
        assert!(publish_catalog_callback(publications, 7, callback, commands).is_none());
    }

    /// Consumer, search generation and symbols of one published answer.
    fn answer(event: RithmicCatalogEvent) -> (u64, u64, Vec<String>) {
        let result = search_result(event);
        (
            result.consumer_id,
            result.search_generation,
            result
                .instruments
                .into_iter()
                .map(|instrument| format!("{}@{}", instrument.symbol, instrument.exchange))
                .collect(),
        )
    }

    /// Consumer, command generation and reason of one published search rejection.
    fn search_rejection(event: RithmicCatalogEvent) -> (u64, u64, ProviderCatalogRejectionReason) {
        match event {
            RithmicCatalogEvent::Rejected {
                rejection,
                selection: false,
            } => (
                rejection.consumer_id,
                rejection.command_generation,
                rejection.reason,
            ),
            _ => panic!("expected a search rejection"),
        }
    }

    fn found(symbols: &[(&str, &str, &str, Option<&str>)]) -> CollectedSymbols {
        CollectedSymbols {
            results: symbols
                .iter()
                .map(
                    |(symbol, exchange, product_code, expiration_date)| SymbolSearchResult {
                        symbol: (*symbol).to_string(),
                        exchange: (*exchange).to_string(),
                        name: None,
                        product_code: Some((*product_code).to_string()),
                        instrument_type: Some("FUTURE".to_string()),
                        expiration_date: expiration_date.map(str::to_string),
                    },
                )
                .collect(),
            duplicate_count: 0,
        }
    }

    fn complete_search(
        publications: &super::CatalogPublisher<RithmicCatalogEvent>,
        commands: &mut CatalogCommands,
        wire: NonZeroUsize,
        symbols: CollectedSymbols,
    ) {
        let callback = AdapterCatalogEvent::search_completed(NonZeroU64::MIN, wire, symbols);
        assert!(publish_catalog_callback(publications, 7, callback, commands).is_none());
    }

    fn installed(wire: NonZeroUsize, symbol: &str) -> AdapterCatalogEvent {
        AdapterCatalogEvent::selection_installed(
            NonZeroU64::MIN,
            wire,
            super::InstrumentDescriptor {
                instrument_id: format!("{symbol}-CME"),
                provider_symbol: symbol.to_string(),
                display_symbol: symbol.to_string(),
                venue_id: "CME".to_string(),
                price_scale: 2,
                quantity_scale: 0,
                price_increment: None,
                contract: None,
            },
            format!("rithmic-test:CME:{symbol}"),
        )
        .expect("valid selection callback")
    }

    fn search_result(event: RithmicCatalogEvent) -> ProviderInstrumentSearchResult {
        match event {
            RithmicCatalogEvent::SearchCompleted(result) => result,
            _ => panic!("expected a search result"),
        }
    }

    #[test]
    fn resolved_selection_is_deferred_to_the_session_owner() {
        let (publications, published) = publications(1);
        let mut commands = CatalogCommands::default();
        commands.selections.insert(wire(5), issuer(41, 1));

        let deferred =
            publish_catalog_callback(&publications, 7, installed(wire(5), "MNQU6"), &mut commands)
                .expect("selection is deferred to the session owner");

        assert!(published.try_recv().is_err());
        assert!(matches!(
            deferred,
            RithmicCatalogEvent::SelectionResolved {
                consumer_id: 41,
                command_generation: 1,
                instrument
            } if instrument.session_generation == 7
                && instrument.selection_generation == 1
                && instrument.provider_symbol == "MNQU6"
        ));
    }

    #[test]
    fn unconfirmed_catalog_close_rejects_the_deferred_selection() {
        let (publications, published) = publications(1);

        reject_catalog_generation(
            &publications,
            issuer(41, 3),
            Some(7),
            true,
            ProviderCatalogRejectionReason::DispatchUnavailable,
        );

        assert!(matches!(
            published.recv().expect("close failure is published"),
            RithmicCatalogEvent::Rejected {
                rejection,
                selection: true,
            } if rejection.consumer_id == 41
                && rejection.provider_generation == Some(7)
                && rejection.command_generation == 3
                && rejection.reason == ProviderCatalogRejectionReason::DispatchUnavailable
        ));
    }

    #[test]
    fn retired_generation_rejects_pending_searches_and_selections() {
        let (publications, published) = publications(4);
        let mut commands = CatalogCommands {
            search: Some(sent_search(issuer(41, 2), wire(2))),
            ..CatalogCommands::default()
        };
        commands.selections.insert(wire(3), issuer(42, 3));
        commands
            .completed_searches
            .push_back((issuer(43, 1), wire(1)));

        reject_pending_catalog(&publications, 9, &mut commands);

        assert!(!commands.has_pending());
        assert!(commands.completed_searches.is_empty());
        assert!(matches!(
            published.recv().expect("search rejection is published"),
            RithmicCatalogEvent::Rejected {
                rejection,
                selection: false,
            } if rejection.consumer_id == 41
                && rejection.provider_generation == Some(9)
                && rejection.command_generation == 2
        ));
        assert!(matches!(
            published.recv().expect("selection rejection is published"),
            RithmicCatalogEvent::Rejected {
                rejection,
                selection: true,
            } if rejection.consumer_id == 42
                && rejection.provider_generation == Some(9)
                && rejection.command_generation == 3
        ));
        assert!(published.try_recv().is_err());
    }

    #[test]
    fn retry_advances_generation_and_rejects_every_pending_catalog_command() {
        let (publications, published) = publications(2);
        let mut commands = CatalogCommands {
            search: Some(sent_search(issuer(41, 2), wire(2))),
            ..CatalogCommands::default()
        };
        commands.selections.insert(wire(3), issuer(42, 3));
        commands
            .completed_searches
            .push_back((issuer(43, 1), wire(1)));

        let generation = retire_pending_catalog_generation(&publications, 9, &mut commands);

        assert_eq!(generation, 10);
        assert!(!commands.has_pending());
        assert!(commands.completed_searches.is_empty());
        let rejections = [
            published.recv().expect("search rejection is published"),
            published.recv().expect("selection rejection is published"),
        ];
        assert!(rejections.iter().all(|event| matches!(
            event,
            RithmicCatalogEvent::Rejected { rejection, .. }
                if rejection.provider_generation == Some(9)
        )));
    }

    #[test]
    fn rejection_lane_comes_from_the_command_that_holds_the_wire_generation() {
        let (publications, published) = publications(2);
        let mut commands = CatalogCommands {
            search: Some(sent_search(issuer(41, 2), wire(2))),
            ..CatalogCommands::default()
        };
        commands.selections.insert(wire(3), issuer(42, 2));
        let rejected = |wire, reason| {
            AdapterCatalogEvent::command_rejected(Some(NonZeroU64::MIN), wire, reason)
        };

        for (command, reason) in [
            (wire(3), RithmicCatalogRejection::SupersededSearch),
            (wire(2), RithmicCatalogRejection::SubscriptionRejected),
            (wire(9), RithmicCatalogRejection::SearchRejected),
        ] {
            assert!(
                publish_catalog_callback(
                    &publications,
                    7,
                    rejected(command, reason),
                    &mut commands
                )
                .is_none()
            );
        }

        assert!(matches!(
            published.recv().expect("selection rejection is published"),
            RithmicCatalogEvent::Rejected {
                rejection,
                selection: true,
            } if rejection.consumer_id == 42
                && rejection.command_generation == 2
                && rejection.reason == ProviderCatalogRejectionReason::SupersededSearch
        ));
        assert!(matches!(
            published.recv().expect("search rejection is published"),
            RithmicCatalogEvent::Rejected {
                rejection,
                selection: false,
            } if rejection.consumer_id == 41
                && rejection.command_generation == 2
                && rejection.reason == ProviderCatalogRejectionReason::SubscriptionRejected
        ));
        assert!(
            published.try_recv().is_err(),
            "an unknown wire generation answers nobody"
        );
        assert!(!commands.has_pending());
    }

    #[test]
    fn consumers_reusing_a_search_generation_each_receive_their_own_result() {
        let (publications, published) = publications(2);
        let mut commands = CatalogCommands::default();
        let first = issue_search(&mut commands, &search_control(41, 1, "MNQ"));
        complete_search(
            &publications,
            &mut commands,
            first,
            found(&[("MNQZ6", "CME", "MNQ", Some("20261218"))]),
        );
        let second = issue_search(&mut commands, &search_control(42, 1, "ES"));
        assert_ne!(first, second);
        complete_search(
            &publications,
            &mut commands,
            first,
            found(&[("ESZ6", "CME", "ES", Some("20261218"))]),
        );
        complete_search(
            &publications,
            &mut commands,
            second,
            found(&[("ESZ6", "CME", "ES", Some("20261218"))]),
        );

        let mnq = search_result(published.recv().expect("first consumer's result"));
        let es = search_result(published.recv().expect("second consumer's result"));
        assert!(
            published.try_recv().is_err(),
            "an answered wire generation answers nobody again"
        );
        assert_eq!((mnq.consumer_id, mnq.search_generation), (41, 1));
        assert_eq!(mnq.instruments[0].symbol, "MNQZ6");
        assert_eq!((es.consumer_id, es.search_generation), (42, 1));
        assert_eq!(es.instruments[0].symbol, "ESZ6");
        assert!(!commands.has_pending());
    }

    #[test]
    fn selection_after_another_consumers_search_names_its_own_search_wire_generation() {
        let (publications, published) = publications(2);
        let mut commands = CatalogCommands::default();
        let own = issue_search(&mut commands, &search_control(41, 1, "MNQ"));
        complete_search(
            &publications,
            &mut commands,
            own,
            found(&[("MNQZ6", "CME", "MNQ", Some("20261218"))]),
        );
        let other = issue_search(&mut commands, &search_control(0, 1, "ES"));
        complete_search(
            &publications,
            &mut commands,
            other,
            found(&[("ESZ6", "CME", "ES", Some("20261218"))]),
        );

        let selection = selection_control(41, 3, 1, "MNQZ6");
        let request = commands
            .selection_request(&selection)
            .expect("the consumer's retained search is still selectable");
        assert_eq!(request.search_generation(), own);
        let selection_wire = request.generation();
        assert!(selection_wire > other);
        assert_eq!(
            request,
            RithmicInstrumentSelection::try_new_reference_only(
                selection_wire,
                own,
                selection.symbol.as_str(),
                selection.exchange.as_str(),
                selection.entitlement_id.as_str(),
                super::RithmicReadOnlySubscription::LEVEL_ONE,
            )
            .expect("reference-only catalog selection"),
            "a retained catalog search must never subscribe before the chart owns demand",
        );
        commands.selection_sent(selection_wire, &selection);

        let resolved = publish_catalog_callback(
            &publications,
            7,
            installed(selection_wire, "MNQZ6"),
            &mut commands,
        );
        assert!(matches!(
            resolved,
            Some(RithmicCatalogEvent::SelectionResolved {
                consumer_id: 41,
                command_generation: 3,
                instrument,
            }) if instrument.selection_generation == 3
        ));
        assert_eq!(
            published.try_iter().count(),
            2,
            "only the two search results"
        );
    }

    #[test]
    fn selection_naming_an_unretained_search_is_rejected_as_superseded() {
        let (publications, published) = publications(MAXIMUM_RITHMIC_RETAINED_SEARCHES + 2);
        let mut commands = CatalogCommands::default();
        let never_searched = selection_control(41, 2, 1, "MNQZ6");
        let failure = commands
            .selection_request(&never_searched)
            .expect_err("no search was retained");
        assert_eq!(failure, CatalogDispatchFailure::UnretainedSearch);

        reject_undispatched(
            &publications,
            7,
            &RithmicCatalogControl::Select(never_searched),
            failure,
        );
        assert!(matches!(
            published.recv().expect("rejection is published"),
            RithmicCatalogEvent::Rejected {
                rejection,
                selection: true,
            } if rejection.consumer_id == 41
                && rejection.command_generation == 2
                && rejection.provider_generation == Some(7)
                && rejection.reason == ProviderCatalogRejectionReason::SupersededSearch
        ));

        let evicted = issue_search(&mut commands, &search_control(41, 1, "MNQ"));
        complete_search(&publications, &mut commands, evicted, found(&[]));
        for generation in 1..=MAXIMUM_RITHMIC_RETAINED_SEARCHES {
            let generation = u64::try_from(generation).expect("small generation");
            let wire = issue_search(&mut commands, &search_control(42, generation, "ES"));
            complete_search(&publications, &mut commands, wire, found(&[]));
        }
        assert_eq!(
            commands.selection_request(&selection_control(41, 3, 1, "MNQZ6")),
            Err(CatalogDispatchFailure::UnretainedSearch)
        );
        assert!(
            commands
                .selection_request(&selection_control(42, 4, 1, "ESZ6"))
                .is_ok(),
            "the oldest search inside the bound stays selectable"
        );
    }

    #[test]
    fn completed_searches_are_forgotten_when_the_session_retires() {
        let (publications, published) = publications(1);
        let mut commands = CatalogCommands::default();
        let searched = issue_search(&mut commands, &search_control(41, 1, "MNQ"));
        complete_search(&publications, &mut commands, searched, found(&[]));
        let _ = published.recv().expect("search result is published");

        reject_pending_catalog(&publications, 7, &mut commands);

        assert!(published.try_recv().is_err(), "nothing was pending");
        assert_eq!(
            commands.selection_request(&selection_control(41, 2, 1, "MNQZ6")),
            Err(CatalogDispatchFailure::UnretainedSearch)
        );
        let next = issue_search(&mut commands, &search_control(41, 2, "MNQ"));
        assert!(next > searched, "wire generations never repeat");
    }

    #[test]
    fn month_prefix_search_keeps_the_matching_dated_contracts_selectable() {
        let session = RecordingSession::on(1);
        let (publications, published) = publications(1);
        let mut commands = CatalogCommands {
            disk_cache: Some(super::RithmicCatalogCache::with_path(None)),
            ..CatalogCommands::default()
        };
        let mut search = search_control(41, 1, "nqh");
        search.maximum_results = 2;
        submit(&session, &publications, &mut commands, search);
        let sent = session.take();
        assert_eq!(commands_of(&sent), [&symbols("NQ")]);
        complete_search(
            &publications,
            &mut commands,
            sent[0].0,
            found(&[
                ("NQ", "CME", "NQ", Some("20270319")),
                ("NQZ6", "CME", "NQ", Some("20261218")),
                ("NQH8", "CME", "NQ", Some("20280317")),
                ("NQH7", "CME", "NQ", Some("20270319")),
                ("NQH7", "CME-Delayed", "NQ", Some("20270319")),
            ]),
        );
        let result = search_result(published.recv().expect("prefix reply"));
        assert_eq!(
            result
                .instruments
                .iter()
                .map(|row| row.symbol.as_str())
                .collect::<Vec<_>>(),
            ["NQH7", "NQH8"]
        );
        commands
            .selection_request(&selection_control(41, 2, 1, "NQH7"))
            .expect("retained search");
        submit(
            &session,
            &publications,
            &mut commands,
            search_control(41, 2, "NQH7"),
        );
        assert_eq!(commands_of(&session.take()), [&symbols("NQH7")]);
    }

    #[test]
    fn search_query_is_upper_cased_for_the_exact_symbol_match() {
        let mut commands = CatalogCommands::default();
        let Ok(CatalogSearchRequest::Symbols(request)) =
            commands.search_request(&search_control(41, 1, "mnq"))
        else {
            panic!("a typed query searches symbols");
        };

        assert_eq!(request.query(), "MNQ");
        assert_eq!(request.pattern(), SearchPattern::Equals);
        assert_eq!(request.instrument_type(), Some(InstrumentType::Future));
    }

    #[test]
    fn empty_query_lists_products_within_the_session_result_bound() {
        let mut commands = CatalogCommands::default();
        for query in ["", "  "] {
            let mut search = search_control(41, 1, query);
            search.maximum_results = 1_000;
            let Ok(CatalogSearchRequest::Products(listing)) = commands.search_request(&search)
            else {
                panic!("an empty query lists products");
            };
            assert_eq!(
                listing.maximum_results().get(),
                MAXIMUM_RITHMIC_SEARCH_RESULTS
            );
        }
    }

    fn nasdaq_products() -> CollectedProducts {
        CollectedProducts {
            products: vec![
                ProductCodeResult {
                    product_code: "MNQ".to_string(),
                    exchange: "CME".to_string(),
                    name: Some("Micro E-mini Nasdaq-100".to_string()),
                },
                ProductCodeResult {
                    product_code: "NQ".to_string(),
                    exchange: "CME".to_string(),
                    name: None,
                },
            ],
            duplicate_count: 0,
        }
    }

    #[test]
    fn product_listing_publishes_unselectable_products_without_evicting_searches() {
        let (publications, published) = publications(1);
        let mut commands = CatalogCommands::default();
        let searched = issue_search(&mut commands, &search_control(41, 1, "MNQ"));
        complete_search(
            &publications,
            &mut commands,
            searched,
            found(&[("MNQZ6", "CME", "MNQ", Some("20261218"))]),
        );
        let _ = published.recv().expect("search result is published");

        for generation in
            2..=u64::try_from(MAXIMUM_RITHMIC_RETAINED_SEARCHES + 1).expect("retention bound fits")
        {
            let listed = issue_search(&mut commands, &search_control(41, generation, ""));
            let products = nasdaq_products();
            let callback = AdapterCatalogEvent::products_listed(NonZeroU64::MIN, listed, products);
            assert!(publish_catalog_callback(&publications, 7, callback, &mut commands).is_none());
            let result = search_result(published.recv().expect("listing is published"));
            assert_eq!(result.search_generation, generation);
            let rows = result
                .instruments
                .iter()
                .map(|product| {
                    (
                        product.kind,
                        product.symbol.as_str(),
                        product.product_code.as_deref(),
                        product.name.as_deref(),
                        product.asset_class.as_deref(),
                    )
                })
                .collect::<Vec<_>>();
            assert_eq!(
                rows,
                [
                    (
                        ProviderInstrumentKind::Product,
                        "MNQ",
                        Some("MNQ"),
                        Some("Micro E-mini Nasdaq-100"),
                        Some("futures"),
                    ),
                    (
                        ProviderInstrumentKind::Product,
                        "NQ",
                        Some("NQ"),
                        None,
                        Some("futures"),
                    ),
                ]
            );
            assert_eq!(
                commands.selection_request(&selection_control(41, 100, generation, "MNQ")),
                Err(CatalogDispatchFailure::UnretainedSearch),
                "a product listing is never a selection source"
            );
        }
        assert!(
            commands
                .selection_request(&selection_control(41, 101, 1, "MNQZ6"))
                .is_ok(),
            "listings never evict a retained contract search"
        );
        assert!(!commands.has_pending());
    }

    #[test]
    fn exhausted_wire_generation_rejects_the_command() {
        let mut commands = CatalogCommands {
            last_wire: Some(NonZeroUsize::MAX),
            ..CatalogCommands::default()
        };

        let failure = commands
            .search_request(&search_control(41, 1, "MNQ"))
            .expect_err("no wire generation is left");

        assert_eq!(failure, CatalogDispatchFailure::WireGenerationExhausted);
        assert_eq!(
            failure.reason(),
            ProviderCatalogRejectionReason::DispatchUnavailable
        );
    }

    #[test]
    fn search_results_list_each_exchange_front_month_first_and_mark_the_alias() {
        let (publications, published) = publications(1);
        let mut commands = CatalogCommands::default();
        let searched = issue_search(&mut commands, &search_control(41, 1, "MNQ"));

        complete_search(
            &publications,
            &mut commands,
            searched,
            found(&[
                ("ESZ6", "CME", "ES", Some("20261218")),
                ("MNQ", "CME-Delayed", "MNQ", Some("20261218")),
                ("MNQH7", "CME", "MNQ", Some("20270319")),
                ("MNQSPREAD", "CME", "MNQ", None),
                ("MNQZ6", "CME-Delayed", "MNQ", Some("20261218")),
                ("MNQZ6", "CME", "MNQ", Some("20261218")),
            ]),
        );

        let ordered = search_result(published.recv().expect("search result is published"))
            .instruments
            .into_iter()
            .map(|instrument| {
                let alias = instrument.kind == ProviderInstrumentKind::FrontMonthAlias;
                format!(
                    "{}@{}{}",
                    instrument.symbol,
                    instrument.exchange,
                    if alias { " alias" } else { "" }
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            ordered,
            [
                "ESZ6@CME",
                "MNQZ6@CME",
                "MNQH7@CME",
                "MNQSPREAD@CME",
                "MNQ@CME-Delayed alias",
                "MNQZ6@CME-Delayed",
            ]
        );
    }

    #[test]
    fn catalog_commands_are_rejected_while_waiting_for_a_replacement_session() {
        let (catalog_sender, catalog_controls) = mpsc::sync_channel(2);
        let (publications, published) = mpsc::sync_channel(2);
        let catalog_publications = super::CatalogPublisher::new(
            publications,
            "rithmic",
            aeris_market_runtime::plugin::ProviderCoordinatorWake::for_tests(),
        );
        let (realtime_sender, realtime_controls) = mpsc::sync_channel(1);
        let (realtime_publications, _realtime_events) = mpsc::sync_channel(1);
        let coordinator_wake = aeris_market_runtime::plugin::ProviderCoordinatorWake::for_tests();
        let login = super::RithmicLoginRevision::default();
        let history_prewarm = std::sync::atomic::AtomicBool::new(false);
        let channels = super::ProviderChannels {
            catalog_controls: &catalog_controls,
            catalog_publications: &catalog_publications,
            realtime_controls: &realtime_controls,
            realtime_publications: &realtime_publications,
            coordinator_wake: &coordinator_wake,
            reconnect_delay: std::time::Duration::ZERO,
            login: &login,
            history_prewarm: &history_prewarm,
        };
        let (_environment_sender, environment) = mpsc::sync_channel(1);
        let mut environment_state = EnvironmentState {
            network: NetworkEvent::Available,
            suspended: false,
        };
        catalog_sender
            .send(RithmicCatalogControl::Search(SearchProviderInstruments {
                consumer_id: 41,
                search_generation: 5,
                startup_resolve: false,
                provider: "rithmic".into(),
                query: "MNQ".into(),
                maximum_results: 32,
                categories: InstrumentSearchCategories::ALL,
                exchange: None,
            }))
            .expect("search queued");
        realtime_sender
            .send(RithmicRealtimeControl::Stop)
            .expect("stop queued");

        let exit = super::wait_for_replacement(
            channels,
            login.current(),
            &environment,
            &mut environment_state,
            9,
            false,
        );

        assert!(matches!(exit, super::SelectionExit::Idle { generation: 9 }));
        assert!(matches!(
            published.try_recv().expect("search rejection is published"),
            RithmicCatalogEvent::Rejected {
                rejection,
                selection: false,
            } if rejection.consumer_id == 41
                && rejection.command_generation == 5
                && rejection.provider_generation == Some(9)
        ));
    }

    fn commands_of(sent: &[(NonZeroUsize, SessionCommand)]) -> Vec<&SessionCommand> {
        sent.iter().map(|(_, command)| command).collect()
    }

    #[test]
    fn only_the_latest_waiting_search_follows_the_one_in_flight() {
        let (publications, published) = publications(8);
        let session = RecordingSession::on(1);
        let mut commands = CatalogCommands::default();

        for (generation, query) in [(1, "MNQ"), (2, "MN"), (3, "M2K")] {
            submit(
                &session,
                &publications,
                &mut commands,
                search_control(41, generation, query),
            );
        }

        let first = session.take();
        assert_eq!(commands_of(&first), [&symbols("MNQ")]);
        assert_eq!(
            search_rejection(published.try_recv().expect("replaced search is rejected")),
            (41, 2, ProviderCatalogRejectionReason::SupersededSearch)
        );
        assert!(published.try_recv().is_err());

        complete_search(
            &publications,
            &mut commands,
            first[0].0,
            found(&[("MNQZ6", "CME", "MNQ", Some("20261218"))]),
        );
        dispatch_queued_searches(&session, &publications, 7, &mut commands);
        assert_eq!(
            answer(published.try_recv().expect("first search is answered")),
            (41, 1, vec!["MNQZ6@CME".to_string()])
        );
        let last = session.take();
        assert_eq!(commands_of(&last), [&symbols("M2K")]);

        dispatch_catalog_control(
            &session,
            &publications,
            7,
            &mut commands,
            RithmicCatalogControl::Select(selection_control(41, 9, 1, "MNQZ6")),
        );
        assert_eq!(
            commands_of(&session.take()),
            [&SessionCommand::Selection],
            "a selection never waits behind a search"
        );

        complete_search(&publications, &mut commands, last[0].0, found(&[]));
        dispatch_queued_searches(&session, &publications, 7, &mut commands);
        assert_eq!(
            answer(published.try_recv().expect("latest search is answered")),
            (41, 3, Vec::new())
        );
        assert_eq!(session.take(), [] as [(NonZeroUsize, SessionCommand); 0]);
        assert!(commands.search.is_none() && commands.queued_searches.is_empty());
    }

    #[test]
    fn waiting_searches_are_sent_in_consumer_order_after_a_rejection() {
        let (publications, published) = publications(8);
        let session = RecordingSession::on(1);
        let mut commands = CatalogCommands::default();
        for (consumer, query) in [(40, "ES"), (41, "MNQ"), (42, "NQ")] {
            submit(
                &session,
                &publications,
                &mut commands,
                search_control(consumer, 1, query),
            );
        }
        let in_flight = session.take();
        assert_eq!(commands_of(&in_flight), [&symbols("ES")]);

        let rejected = AdapterCatalogEvent::command_rejected(
            Some(NonZeroU64::MIN),
            in_flight[0].0,
            RithmicCatalogRejection::SearchRejected,
        );
        assert!(publish_catalog_callback(&publications, 7, rejected, &mut commands).is_none());
        dispatch_queued_searches(&session, &publications, 7, &mut commands);
        assert_eq!(
            search_rejection(published.try_recv().expect("rejection is published")),
            (40, 1, ProviderCatalogRejectionReason::SearchRejected)
        );
        let second = session.take();
        assert_eq!(commands_of(&second), [&symbols("MNQ")]);

        complete_search(&publications, &mut commands, second[0].0, found(&[]));
        dispatch_queued_searches(&session, &publications, 7, &mut commands);
        assert_eq!(answer(published.try_recv().expect("answer")).0, 41);
        assert_eq!(commands_of(&session.take()), [&symbols("NQ")]);
    }

    #[test]
    fn listing_is_cached_unfiltered_and_answers_empty_queries_without_the_session() {
        let (publications, published) = publications(8);
        let session = RecordingSession::on(1);
        let mut commands = CatalogCommands::default();
        let mut truncated = search_control(41, 1, "");
        truncated.maximum_results = 1;
        submit(&session, &publications, &mut commands, truncated);
        let listing = session.take();
        assert_eq!(
            commands_of(&listing),
            [&SessionCommand::Listing {
                maximum_results: MAXIMUM_RITHMIC_SEARCH_RESULTS
            }],
            "the listing is requested at the session limit, not the consumer bound"
        );
        complete_listing(
            &publications,
            &mut commands,
            1,
            listing[0].0,
            listed(&[("MNQ", "CME"), ("NQ", "CME"), ("CL", "NYMEX")]),
        );
        assert_eq!(
            answer(published.try_recv().expect("listing answer")),
            (41, 1, vec!["MNQ@CME".to_string()])
        );

        let mut nymex = search_control(42, 1, "  ");
        nymex.exchange = Some("NYMEX".into());
        for control in [nymex, search_control(43, 1, "")] {
            submit(&session, &publications, &mut commands, control);
        }
        assert!(session.take().is_empty(), "cached listings send no command");
        assert_eq!(
            answer(published.try_recv().expect("filtered answer")),
            (42, 1, vec!["CL@NYMEX".to_string()])
        );
        assert_eq!(
            answer(published.try_recv().expect("unfiltered answer")).2,
            ["MNQ@CME", "NQ@CME", "CL@NYMEX"]
        );

        for (consumer, generation, query) in [(44, 1, "ES"), (45, 1, "NQ"), (45, 2, "")] {
            submit(
                &session,
                &publications,
                &mut commands,
                search_control(consumer, generation, query),
            );
        }
        assert_eq!(commands_of(&session.take()), [&symbols("ES")]);
        assert_eq!(
            search_rejection(published.try_recv().expect("waiting search is replaced")),
            (45, 1, ProviderCatalogRejectionReason::SupersededSearch)
        );
        assert_eq!(
            answer(
                published
                    .try_recv()
                    .expect("cached answer while a search is in flight")
            )
            .1,
            2
        );
        assert!(commands.queued_searches.is_empty());
    }

    #[test]
    fn cached_listing_is_not_reused_by_another_session_generation() {
        let (publications, published) = publications(8);
        let session = RecordingSession::on(1);
        let mut commands = CatalogCommands::default();
        submit(
            &session,
            &publications,
            &mut commands,
            search_control(41, 1, ""),
        );
        let listing = session.take();
        complete_listing(
            &publications,
            &mut commands,
            1,
            listing[0].0,
            listed(&[("MNQ", "CME")]),
        );
        let _ = published.try_recv().expect("listing answer");

        session.generation.set(Some(session_generation(2)));
        submit(
            &session,
            &publications,
            &mut commands,
            search_control(41, 2, ""),
        );
        assert_eq!(
            commands_of(&session.take()),
            [&SessionCommand::Listing {
                maximum_results: MAXIMUM_RITHMIC_SEARCH_RESULTS
            }]
        );
        assert!(published.try_recv().is_err());

        reject_pending_catalog(&publications, 7, &mut commands);
        assert!(
            commands.listing.is_none(),
            "a retired session keeps no listing"
        );
    }

    #[test]
    fn search_in_flight_on_a_replaced_session_is_rejected_and_the_queue_continues() {
        let (publications, published) = publications(8);
        let session = RecordingSession::on(1);
        let mut commands = CatalogCommands::default();
        submit(
            &session,
            &publications,
            &mut commands,
            search_control(41, 1, "MNQ"),
        );
        submit(
            &session,
            &publications,
            &mut commands,
            search_control(42, 1, "ES"),
        );
        assert_eq!(commands_of(&session.take()), [&symbols("MNQ")]);

        session.generation.set(Some(session_generation(2)));
        dispatch_queued_searches(&session, &publications, 7, &mut commands);

        assert_eq!(
            search_rejection(published.try_recv().expect("lost search is rejected")),
            (41, 1, ProviderCatalogRejectionReason::DispatchUnavailable)
        );
        assert_eq!(commands_of(&session.take()), [&symbols("ES")]);
        assert_eq!(
            commands.search.as_ref().map(|search| search.session),
            Some(session_generation(2))
        );
    }

    #[test]
    fn waiting_searches_are_rejected_when_the_session_retires() {
        let (publications, published) = publications(8);
        let session = RecordingSession::on(1);
        let mut commands = CatalogCommands::default();
        submit(
            &session,
            &publications,
            &mut commands,
            search_control(41, 1, "MNQ"),
        );
        submit(
            &session,
            &publications,
            &mut commands,
            search_control(42, 1, "ES"),
        );

        reject_pending_catalog(&publications, 7, &mut commands);

        let rejected = published
            .try_iter()
            .map(search_rejection)
            .collect::<Vec<_>>();
        assert_eq!(
            rejected,
            [
                (41, 1, ProviderCatalogRejectionReason::DispatchUnavailable),
                (42, 1, ProviderCatalogRejectionReason::DispatchUnavailable),
            ]
        );
        assert!(!commands.has_pending());
    }

    #[test]
    fn symbol_search_carries_the_exchange_filter_to_the_session() {
        let session = RecordingSession::on(1);
        let (publications, _published) = publications(1);
        let mut commands = CatalogCommands::default();
        let mut search = search_control(41, 1, "mnq");
        search.exchange = Some("CME".into());
        submit(&session, &publications, &mut commands, search);

        assert_eq!(
            commands_of(&session.take()),
            [&SessionCommand::Symbols {
                query: "MNQ".into(),
                exchange: Some("CME".into()),
            }]
        );
    }

    #[test]
    fn native_environment_state_survives_provider_selection_replacement() {
        let mut state = EnvironmentState {
            network: NetworkEvent::Available,
            suspended: false,
        };
        state.observe(RithmicEnvironmentEvent::Network(NetworkEvent::Unavailable));
        state.observe(RithmicEnvironmentEvent::Power(PowerEvent::Suspending));
        assert_eq!(state.network, NetworkEvent::Unavailable);
        assert!(state.suspended);
        state.observe(RithmicEnvironmentEvent::Network(NetworkEvent::Available));
        state.observe(RithmicEnvironmentEvent::Power(PowerEvent::Resumed));
        assert_eq!(state.network, NetworkEvent::Available);
        assert!(!state.suspended);
    }

    #[test]
    fn protocol_instrument_propagates_instrument_class_for_chart_descriptors() {
        let descriptor = super::InstrumentDescriptor {
            instrument_id: "instrument:rithmic:CME:NQZ6".to_string(),
            provider_symbol: "NQZ6".to_string(),
            display_symbol: "NQZ6".to_string(),
            venue_id: "CME".to_string(),
            price_scale: 2,
            quantity_scale: 0,
            price_increment: Some(25),
            contract: Some(Box::new(super::InstrumentContractMetadata {
                point_value: Some((20, 0)),
                currency: Some("USD".to_string()),
                expiration_date: Some("2026-12-18".to_string()),
                first_notice_date: None,
                last_trade_date: None,
                instrument_class: Some(aeris_instruments::InstrumentClass::Future),
            })),
        };
        let installed =
            super::protocol_instrument(4, 1, descriptor, "rithmic-test-cme".to_string());
        let chart_descriptor = aeris_market_runtime::InstrumentDescriptor::from_install(
            &installed,
            &crate::rithmic::RITHMIC_PRESENTATION,
            true,
        )
        .expect("Rithmic future descriptor validates");
        assert_eq!(
            chart_descriptor.asset_class,
            aeris_instruments::InstrumentClass::Future
        );
        assert_eq!(chart_descriptor.currency.as_deref(), Some("USD"));
    }

    #[test]
    fn ready_ticker_answers_dated_search_and_selection_without_a_listing_reply() {
        let (publications, published) = publications(4);
        let session = RecordingSession::on(1);
        let (catalog_sender, catalog_controls) = mpsc::sync_channel(2);
        with_test_channels(|channels, _| {
            let channels = super::ProviderChannels {
                catalog_controls: &catalog_controls,
                catalog_publications: &publications,
                ..channels
            };
            let mut commands = CatalogCommands::default();
            let mut history_prewarmed_session = None;
            let mut tick = || {
                assert!(super::drive_catalog_commands(
                    &session,
                    channels,
                    7,
                    &mut commands,
                    None,
                    &mut history_prewarmed_session,
                ));
            };

            // Login is ready, but this ticker never answers RequestProductCodes.
            tick();
            let prewarm = channels.history_prewarm;
            assert!(prewarm.load(std::sync::atomic::Ordering::Acquire));
            let search = search_control(41, 1, "MNQZ6");
            catalog_sender
                .send(RithmicCatalogControl::Search(search))
                .expect("queue dated search");
            tick();
            let wire = session.take();
            assert_eq!(
                commands_of(&wire),
                [&symbols("MNQZ6")],
                "an unanswered speculative listing must never occupy the foreground search lane",
            );
            session.respond(AdapterCatalogEvent::search_completed(
                NonZeroU64::MIN,
                wire[0].0,
                found(&[("MNQZ6", "CME", "MNQ", Some("20261218"))]),
            ));
            tick();
            assert_eq!(
                answer(published.try_recv().expect("dated search completed")),
                (41, 1, vec!["MNQZ6@CME".to_string()]),
            );

            let selection = selection_control(41, 2, 1, "MNQZ6");
            catalog_sender
                .send(RithmicCatalogControl::Select(selection))
                .expect("queue dated selection");
            tick();
            let wire = session.take();
            assert_eq!(commands_of(&wire), [&SessionCommand::Selection]);
            session.respond(installed(wire[0].0, "MNQZ6"));
            tick();
            assert!(matches!(
                published.try_recv().expect("same ticker resolves selection"),
                RithmicCatalogEvent::SelectionResolved { consumer_id: 41, command_generation: 2, instrument }
                    if instrument.provider_symbol == "MNQZ6"
                    && instrument.venue_id == "CME"
                    && instrument.session_generation == 7
            ));
            assert_eq!(session.take(), Vec::new());
        });
    }
}
