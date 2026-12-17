//! Bounded per-venue WebSocket workers for the aggregated cryptocurrency feed.
//!
//! Each exchange lane runs on its own dedicated thread with independent
//! connection setup, keepalive heartbeats, silence detection, exponential
//! backoff, zero-copy frame parsing, and local order-book maintenance so a
//! single slow, geo-blocked, or disconnecting exchange never stalls or forces
//! recovery on healthy peer venues.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender, TrySendError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use aeris_binance_market_adapter::{
    BINANCE_FUTURES_MARKET_WS_URL, BINANCE_FUTURES_PUBLIC_WS_URL, BINANCE_SPOT_WS_URL,
    BinanceHttpClient, BinanceHttpConfig, BinanceMarketKind, BinanceOrderBookSync, BinanceWsEvent,
    book::BookSyncOutcome as BinanceBookOutcome,
};
use aeris_bybit_market_adapter::{
    BYBIT_LINEAR_WS_URL, BYBIT_SPOT_WS_URL, BybitBookState, BybitWsEvent,
};
use aeris_coinbase_market_adapter::{
    COINBASE_WS_URL, CoinbaseBookApplyOutcome, CoinbaseBookState, CoinbaseWsEvent,
};
use aeris_crypto_common::{BookLevelUpdate, LocalOrderBook};
use aeris_hyperliquid_market_adapter::{HYPERLIQUID_WS_URL, WsClientEvent as HlWsEvent};
use aeris_market_data::AggressorSide;
use aeris_observability::diagnostic;
use aeris_okx_market_adapter::{OKX_PUBLIC_WS_URL, OkxBookApplyOutcome, OkxBookState, OkxWsEvent};
use aeris_platform_runtime::{MarketSocket, MarketSocketPoll, MarketSocketShutdown};

use crate::crypto_runtime::{SharedLiquidationLedgers, now_unix_nanos};

pub(crate) const AGGREGATED_VENUE_TIMEOUT: Duration = Duration::from_secs(3);
pub(crate) const BOOK_PUBLISH_INTERVAL: Duration = Duration::from_millis(75);
pub(crate) const ALL_VENUES_DOWN_GRACE: Duration = Duration::from_secs(2);
const VENUE_SILENCE_TIMEOUT: Duration = Duration::from_secs(45);
const PING_INTERVAL: Duration = Duration::from_secs(20);
const RESYNC_COOLDOWN: Duration = Duration::from_secs(2);
const VENUE_BACKOFF_INITIAL: Duration = Duration::from_secs(1);
const VENUE_BACKOFF_MAX: Duration = Duration::from_secs(60);
const VENUE_HEALTHY_RESET_AFTER: Duration = Duration::from_secs(10);
const VENUE_INGRESS_CAPACITY: usize = 1_024;
const VENUE_TRADE_FLUSH_COUNT: usize = 64;
const VENUE_IDLE_READ_TIMEOUT: Duration = Duration::from_millis(25);
const VENUE_ACTIVE_READ_TIMEOUT: Duration = Duration::from_millis(8);
const MAX_FRAMES_PER_POLL: usize = 256;
const DEPTH_SNAPSHOT_CAP: usize = 1_000;
const DEPTH_RESYNC_CHANNEL_CAP: usize = 32;
const INGRESS_RETRY_SLEEP: Duration = Duration::from_millis(2);
const IDLE_WAIT_INTERVAL: Duration = Duration::from_millis(250);
/// Short static placeholder passed to exchange decoders whose output is unpacked
/// into compact `VenueTradeItem` values on the same venue thread.
const VENUE_TEMP_TAG: &str = "v";

/// Compact interned identifier for an active aggregated instrument inside one realtime session.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct AggSymbolId(pub u32);

/// Constituent exchange identity for an aggregated instrument.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum VenueKind {
    Binance,
    Bybit,
    Okx,
    Coinbase,
    Hyperliquid,
}

impl VenueKind {
    pub(crate) const COUNT: usize = 5;

    #[must_use]
    pub(crate) const fn index(self) -> usize {
        match self {
            Self::Binance => 0,
            Self::Bybit => 1,
            Self::Okx => 2,
            Self::Coinbase => 3,
            Self::Hyperliquid => 4,
        }
    }

    #[must_use]
    pub(crate) const fn prefix(self) -> &'static str {
        match self {
            Self::Binance => "bin",
            Self::Bybit => "byb",
            Self::Okx => "okx",
            Self::Coinbase => "cb",
            Self::Hyperliquid => "hl",
        }
    }
}

/// Independent exchange WebSocket lane owned by its own bounded worker thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum VenueLane {
    BinanceFuturesMarket,
    BinanceFuturesPublic,
    BinanceSpot,
    BybitLinear,
    BybitSpot,
    OkxPublic,
    CoinbaseSpot,
    Hyperliquid,
}

impl VenueLane {
    pub(crate) const ALL: [Self; 8] = [
        Self::BinanceFuturesMarket,
        Self::BinanceFuturesPublic,
        Self::BinanceSpot,
        Self::BybitLinear,
        Self::BybitSpot,
        Self::OkxPublic,
        Self::CoinbaseSpot,
        Self::Hyperliquid,
    ];

    #[must_use]
    pub(crate) const fn venue(self) -> VenueKind {
        match self {
            Self::BinanceFuturesMarket | Self::BinanceFuturesPublic | Self::BinanceSpot => {
                VenueKind::Binance
            }
            Self::BybitLinear | Self::BybitSpot => VenueKind::Bybit,
            Self::OkxPublic => VenueKind::Okx,
            Self::CoinbaseSpot => VenueKind::Coinbase,
            Self::Hyperliquid => VenueKind::Hyperliquid,
        }
    }

    #[must_use]
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::BinanceFuturesMarket => "Binance Futures Market",
            Self::BinanceFuturesPublic => "Binance Futures Depth",
            Self::BinanceSpot => "Binance Spot",
            Self::BybitLinear => "Bybit Linear",
            Self::BybitSpot => "Bybit Spot",
            Self::OkxPublic => "OKX Public",
            Self::CoinbaseSpot => "Coinbase Spot",
            Self::Hyperliquid => "Hyperliquid",
        }
    }

    #[must_use]
    const fn thread_name(self) -> &'static str {
        match self {
            Self::BinanceFuturesMarket => "aeris-agg-bin-fut-mkt",
            Self::BinanceFuturesPublic => "aeris-agg-bin-fut-pub",
            Self::BinanceSpot => "aeris-agg-bin-spot",
            Self::BybitLinear => "aeris-agg-byb-lin",
            Self::BybitSpot => "aeris-agg-byb-spot",
            Self::OkxPublic => "aeris-agg-okx-pub",
            Self::CoinbaseSpot => "aeris-agg-cb-spot",
            Self::Hyperliquid => "aeris-agg-hl",
        }
    }

    #[must_use]
    const fn ws_url(self) -> &'static str {
        match self {
            Self::BinanceFuturesMarket => BINANCE_FUTURES_MARKET_WS_URL,
            Self::BinanceFuturesPublic => BINANCE_FUTURES_PUBLIC_WS_URL,
            Self::BinanceSpot => BINANCE_SPOT_WS_URL,
            Self::BybitLinear => BYBIT_LINEAR_WS_URL,
            Self::BybitSpot => BYBIT_SPOT_WS_URL,
            Self::OkxPublic => OKX_PUBLIC_WS_URL,
            Self::CoinbaseSpot => COINBASE_WS_URL,
            Self::Hyperliquid => HYPERLIQUID_WS_URL,
        }
    }
}

/// Compact deduplication key shared by live WebSocket prints and REST backfill trades.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum TradeDedupKey {
    Numeric(VenueKind, AggSymbolId, u64),
    Text(VenueKind, AggSymbolId, String),
}

/// Compact representation of a venue trade ID before the aggregator attaches the venue prefix.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum TradeIdRepr {
    Numeric(u64),
    Text(String),
}

impl TradeIdRepr {
    #[must_use]
    pub(crate) fn format_prefixed(&self, venue: VenueKind) -> String {
        match self {
            Self::Numeric(id) => format!("{}:{id}", venue.prefix()),
            Self::Text(id) => format!("{}:{id}", venue.prefix()),
        }
    }
}

/// Compact trade payload shipped from a venue worker to the aggregator thread without
/// allocating `EventMetadata` strings across threads.
#[derive(Debug)]
pub(crate) struct VenueTradeItem {
    pub symbol_id: AggSymbolId,
    pub dedup_key: TradeDedupKey,
    pub subscribed_unix_nanos: i64,
    pub price: i64,
    pub quantity: i64,
    pub exchange_unix_nanos: i64,
    pub received_unix_nanos: i64,
    pub aggressor: AggressorSide,
    pub trade_id: TradeIdRepr,
}

/// Per-symbol routing metadata sent to a venue worker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct VenueSymbolTarget {
    pub symbol_id: AggSymbolId,
    pub ct_val_fixed: i64,
    pub is_perp: bool,
}

/// Desired symbol subscription set for one venue lane, keyed by wire symbol.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct VenueLaneTargets {
    pub symbols: BTreeMap<String, VenueSymbolTarget>,
}

/// Messages sent from venue worker threads into the single aggregated-crypto coordinator loop.
pub(crate) enum VenueIngress {
    Connected {
        lane: VenueLane,
    },
    Disconnected {
        lane: VenueLane,
    },
    Trades {
        venue: VenueKind,
        items: Vec<VenueTradeItem>,
    },
    BookSnapshot {
        venue: VenueKind,
        symbol_id: AggSymbolId,
        book: LocalOrderBook,
        updated_at: Instant,
    },
    BookCleared {
        venue: VenueKind,
        symbol_id: AggSymbolId,
    },
}

/// Action requested by [`AggregateConnectivity`] when aggregate liveness transitions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ConnectivityAction {
    EmitConnected,
}

/// Tracks liveness across all active venue lanes so a single-venue hiccup never flashes
/// provider-wide `Recovering`, while a full all-venues outage recovers cleanly after
/// [`ALL_VENUES_DOWN_GRACE`].
#[derive(Debug, Default)]
pub(crate) struct AggregateConnectivity {
    connected_once: bool,
    in_recovery: bool,
    open_lanes: BTreeSet<VenueLane>,
    all_down_since: Option<Instant>,
}

impl AggregateConnectivity {
    #[must_use]
    pub(crate) const fn is_connected(&self) -> bool {
        self.connected_once
    }

    #[must_use]
    pub(crate) fn is_lane_open(&self, lane: VenueLane) -> bool {
        self.open_lanes.contains(&lane)
    }

    pub(crate) fn on_lane_connected(&mut self, lane: VenueLane) -> Option<ConnectivityAction> {
        self.open_lanes.insert(lane);
        self.all_down_since = None;
        if !self.connected_once {
            self.connected_once = true;
            return Some(ConnectivityAction::EmitConnected);
        }
        if self.in_recovery {
            self.in_recovery = false;
            return Some(ConnectivityAction::EmitConnected);
        }
        None
    }

    pub(crate) fn on_lane_disconnected(&mut self, lane: VenueLane, has_demand: bool, now: Instant) {
        self.open_lanes.remove(&lane);
        if self.connected_once
            && has_demand
            && self.open_lanes.is_empty()
            && self.all_down_since.is_none()
        {
            self.all_down_since = Some(now);
        }
    }

    pub(crate) const fn on_demand_cleared(&mut self) {
        self.all_down_since = None;
    }

    /// Returns `true` once when all active venues have been down continuously for at least
    /// [`ALL_VENUES_DOWN_GRACE`], signalling the caller to emit provider-wide `Recovering`.
    pub(crate) fn poll_recovery(&mut self, has_demand: bool, now: Instant) -> bool {
        if !has_demand || !self.open_lanes.is_empty() {
            self.all_down_since = None;
            return false;
        }
        if self.connected_once
            && !self.in_recovery
            && self
                .all_down_since
                .is_some_and(|since| now.saturating_duration_since(since) >= ALL_VENUES_DOWN_GRACE)
        {
            self.in_recovery = true;
            return true;
        }
        false
    }
}

struct LaneControlState {
    targets: VenueLaneTargets,
    version: u64,
    stopped: bool,
    shutdown: Option<MarketSocketShutdown>,
}

struct LaneControl {
    state: Mutex<LaneControlState>,
    wake: Condvar,
}

impl LaneControl {
    fn new(targets: VenueLaneTargets) -> Self {
        Self {
            state: Mutex::new(LaneControlState {
                targets,
                version: 1,
                stopped: false,
                shutdown: None,
            }),
            wake: Condvar::new(),
        }
    }

    fn update_targets(&self, targets: VenueLaneTargets) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.targets == targets {
            return;
        }
        guard.targets = targets;
        guard.version = guard.version.saturating_add(1);
        self.wake.notify_all();
    }

    fn set_shutdown(&self, shutdown: Option<MarketSocketShutdown>) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.stopped {
            if let Some(handle) = shutdown {
                handle.shutdown();
            }
            guard.shutdown = None;
            return;
        }
        guard.shutdown = shutdown;
    }

    fn signal_stop(&self) {
        let handle = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.stopped = true;
            let handle = guard.shutdown.take();
            self.wake.notify_all();
            handle
        };
        if let Some(handle) = handle {
            handle.shutdown();
        }
    }

    fn snapshot_if_changed(&self, applied_version: u64) -> Option<(u64, VenueLaneTargets)> {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.version == applied_version {
            None
        } else {
            Some((guard.version, guard.targets.clone()))
        }
    }

    fn wait_until_non_empty_or_stop(
        &self,
        stop: &AtomicBool,
        session_stop: &AtomicBool,
    ) -> Option<(u64, VenueLaneTargets)> {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        loop {
            if guard.stopped || should_stop(stop, session_stop) {
                return None;
            }
            if !guard.targets.symbols.is_empty() {
                return Some((guard.version, guard.targets.clone()));
            }
            let (next_guard, _) = self
                .wake
                .wait_timeout(guard, IDLE_WAIT_INTERVAL)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard = next_guard;
        }
    }

    fn wait_backoff(&self, duration: Duration, stop: &AtomicBool, session_stop: &AtomicBool) {
        let deadline = Instant::now() + duration;
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        loop {
            if guard.stopped || should_stop(stop, session_stop) || guard.targets.symbols.is_empty()
            {
                return;
            }
            let now = Instant::now();
            if now >= deadline {
                return;
            }
            let wait = deadline
                .saturating_duration_since(now)
                .min(IDLE_WAIT_INTERVAL);
            let (next_guard, _) = self
                .wake
                .wait_timeout(guard, wait)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard = next_guard;
        }
    }
}

struct SpawnedLane {
    control: Arc<LaneControl>,
    handle: JoinHandle<()>,
}

/// Bounded pool owning at most one worker thread per needed [`VenueLane`] for one realtime session.
pub(crate) struct VenuePool {
    stop: Arc<AtomicBool>,
    session_stop: Arc<AtomicBool>,
    liquidations: Arc<SharedLiquidationLedgers>,
    generation: u64,
    ingress_tx: SyncSender<VenueIngress>,
    lanes: BTreeMap<VenueLane, SpawnedLane>,
}

impl VenuePool {
    #[must_use]
    pub(crate) fn new(
        stop: Arc<AtomicBool>,
        liquidations: Arc<SharedLiquidationLedgers>,
        generation: u64,
    ) -> (Self, Receiver<VenueIngress>) {
        let (ingress_tx, ingress_rx) = mpsc::sync_channel(VENUE_INGRESS_CAPACITY);
        (
            Self {
                stop,
                session_stop: Arc::new(AtomicBool::new(false)),
                liquidations,
                generation,
                ingress_tx,
                lanes: BTreeMap::new(),
            },
            ingress_rx,
        )
    }

    pub(crate) fn reconcile_targets(&mut self, mut desired: BTreeMap<VenueLane, VenueLaneTargets>) {
        for lane in VenueLane::ALL {
            let targets = desired.remove(&lane).unwrap_or_default();
            if let Some(existing) = self.lanes.get(&lane) {
                existing.control.update_targets(targets);
                continue;
            }
            if targets.symbols.is_empty() {
                continue;
            }
            let control = Arc::new(LaneControl::new(targets));
            let worker_control = Arc::clone(&control);
            let worker_stop = Arc::clone(&self.stop);
            let worker_session_stop = Arc::clone(&self.session_stop);
            let worker_tx = self.ingress_tx.clone();
            let worker_liqs = Arc::clone(&self.liquidations);
            let generation = self.generation;
            match thread::Builder::new()
                .name(lane.thread_name().to_string())
                .spawn(move || {
                    LaneWorker {
                        lane,
                        control: &worker_control,
                        ingress_tx: &worker_tx,
                        stop: &worker_stop,
                        session_stop: &worker_session_stop,
                        liquidations: &worker_liqs,
                        generation,
                    }
                    .run();
                }) {
                Ok(handle) => {
                    self.lanes.insert(lane, SpawnedLane { control, handle });
                }
                Err(error) => {
                    diagnostic!(
                        "Aeris aggregated {} worker could not start: {error}",
                        lane.label()
                    );
                }
            }
        }
    }

    /// Signals every venue lane to stop, drops the ingress receiver to unblock any pending
    /// sends immediately, and joins every worker thread.
    pub(crate) fn shutdown(self, ingress_rx: Receiver<VenueIngress>) {
        self.session_stop.store(true, Ordering::Release);
        for lane in self.lanes.values() {
            lane.control.signal_stop();
        }
        drop(ingress_rx);
        for (_, spawned) in self.lanes {
            let _ = spawned.handle.join();
        }
    }
}

fn should_stop(stop: &AtomicBool, session_stop: &AtomicBool) -> bool {
    stop.load(Ordering::Acquire) || session_stop.load(Ordering::Acquire)
}

fn send_ingress_checked(
    tx: &SyncSender<VenueIngress>,
    mut message: VenueIngress,
    stop: &AtomicBool,
    session_stop: &AtomicBool,
) -> bool {
    loop {
        if should_stop(stop, session_stop) {
            return false;
        }
        match tx.try_send(message) {
            Ok(()) => return true,
            Err(TrySendError::Full(returned)) => {
                message = returned;
                thread::sleep(INGRESS_RETRY_SLEEP);
            }
            Err(TrySendError::Disconnected(_)) => return false,
        }
    }
}

fn flush_pending_trades(
    lane: VenueLane,
    pending: &mut Vec<VenueTradeItem>,
    ingress_tx: &SyncSender<VenueIngress>,
    stop: &AtomicBool,
    session_stop: &AtomicBool,
) -> bool {
    if pending.is_empty() {
        return true;
    }
    let items = std::mem::take(pending);
    send_ingress_checked(
        ingress_tx,
        VenueIngress::Trades {
            venue: lane.venue(),
            items,
        },
        stop,
        session_stop,
    )
}

struct BinanceBookSlot {
    symbol_id: AggSymbolId,
    sync: BinanceOrderBookSync,
    dirty: bool,
    was_synced: bool,
    updated_at: Instant,
    last_resync: Option<Instant>,
}

struct BybitBookSlot {
    symbol_id: AggSymbolId,
    state: BybitBookState,
    dirty: bool,
    updated_at: Instant,
}

struct OkxBookSlot {
    symbol_id: AggSymbolId,
    state: OkxBookState,
    dirty: bool,
    updated_at: Instant,
}

struct CoinbaseBookSlot {
    symbol_id: AggSymbolId,
    state: CoinbaseBookState,
    dirty: bool,
    updated_at: Instant,
}

struct HlBookSlot {
    symbol_id: AggSymbolId,
    book: LocalOrderBook,
    dirty: bool,
    updated_at: Instant,
}

enum LaneBooks {
    None,
    Binance {
        kind: BinanceMarketKind,
        books: BTreeMap<String, BinanceBookSlot>,
        depth_tx: SyncSender<(
            String,
            Option<aeris_binance_market_adapter::book::BinanceDepthSnapshot>,
        )>,
        depth_rx: Receiver<(
            String,
            Option<aeris_binance_market_adapter::book::BinanceDepthSnapshot>,
        )>,
        inflight: BTreeSet<String>,
    },
    Bybit(BTreeMap<String, BybitBookSlot>),
    Okx(BTreeMap<String, OkxBookSlot>),
    Coinbase(BTreeMap<String, CoinbaseBookSlot>),
    Hyperliquid(BTreeMap<String, HlBookSlot>),
}

impl LaneBooks {
    fn for_lane(lane: VenueLane) -> Self {
        match lane {
            VenueLane::BinanceFuturesMarket => Self::None,
            VenueLane::BinanceFuturesPublic => {
                let (depth_tx, depth_rx) = mpsc::sync_channel(DEPTH_RESYNC_CHANNEL_CAP);
                Self::Binance {
                    kind: BinanceMarketKind::UsdmPerp,
                    books: BTreeMap::new(),
                    depth_tx,
                    depth_rx,
                    inflight: BTreeSet::new(),
                }
            }
            VenueLane::BinanceSpot => {
                let (depth_tx, depth_rx) = mpsc::sync_channel(DEPTH_RESYNC_CHANNEL_CAP);
                Self::Binance {
                    kind: BinanceMarketKind::Spot,
                    books: BTreeMap::new(),
                    depth_tx,
                    depth_rx,
                    inflight: BTreeSet::new(),
                }
            }
            VenueLane::BybitLinear | VenueLane::BybitSpot => Self::Bybit(BTreeMap::new()),
            VenueLane::OkxPublic => Self::Okx(BTreeMap::new()),
            VenueLane::CoinbaseSpot => Self::Coinbase(BTreeMap::new()),
            VenueLane::Hyperliquid => Self::Hyperliquid(BTreeMap::new()),
        }
    }

    fn retain_targets(&mut self, targets: &VenueLaneTargets) {
        match self {
            Self::None => {}
            Self::Binance { books, .. } => {
                books.retain(|sym, _| targets.symbols.contains_key(sym));
            }
            Self::Bybit(books) => books.retain(|sym, _| targets.symbols.contains_key(sym)),
            Self::Okx(books) => books.retain(|sym, _| targets.symbols.contains_key(sym)),
            Self::Coinbase(books) => books.retain(|sym, _| targets.symbols.contains_key(sym)),
            Self::Hyperliquid(books) => books.retain(|sym, _| targets.symbols.contains_key(sym)),
        }
    }

    fn drain_binance_snapshots(&mut self) {
        let Self::Binance {
            books,
            depth_rx,
            inflight,
            ..
        } = self
        else {
            return;
        };
        while let Ok((sym, maybe_snap)) = depth_rx.try_recv() {
            inflight.remove(&sym);
            if let Some(snap) = maybe_snap
                && let Some(slot) = books.get_mut(&sym)
                && slot.sync.apply_rest_snapshot(&snap).is_ok()
            {
                slot.was_synced = true;
                slot.updated_at = Instant::now();
                slot.dirty = true;
            }
        }
    }

    fn publish_dirty(&mut self, lane: VenueLane, ingress_tx: &SyncSender<VenueIngress>) {
        let publish = |dirty: &mut bool, symbol_id, book: &LocalOrderBook, updated_at| {
            *dirty = !send_book(ingress_tx, lane.venue(), symbol_id, book, updated_at);
        };
        match self {
            Self::None => {}
            Self::Binance { books, .. } => {
                for slot in books.values_mut() {
                    if slot.dirty && slot.sync.is_synced() {
                        publish(
                            &mut slot.dirty,
                            slot.symbol_id,
                            slot.sync.local_book(),
                            slot.updated_at,
                        );
                    }
                }
            }
            Self::Bybit(books) => {
                for slot in books.values_mut() {
                    if slot.dirty && slot.state.is_synced() {
                        publish(
                            &mut slot.dirty,
                            slot.symbol_id,
                            slot.state.local_book(),
                            slot.updated_at,
                        );
                    }
                }
            }
            Self::Okx(books) => {
                for slot in books.values_mut() {
                    if slot.dirty && slot.state.is_synced() {
                        publish(
                            &mut slot.dirty,
                            slot.symbol_id,
                            slot.state.local_book(),
                            slot.updated_at,
                        );
                    }
                }
            }
            Self::Coinbase(books) => {
                for slot in books.values_mut() {
                    if slot.dirty && slot.state.is_synced() {
                        publish(
                            &mut slot.dirty,
                            slot.symbol_id,
                            slot.state.local_book(),
                            slot.updated_at,
                        );
                    }
                }
            }
            Self::Hyperliquid(books) => {
                for slot in books.values_mut() {
                    if slot.dirty && slot.book.is_synced() {
                        publish(&mut slot.dirty, slot.symbol_id, &slot.book, slot.updated_at);
                    }
                }
            }
        }
    }
}

fn send_book(
    ingress_tx: &SyncSender<VenueIngress>,
    venue: VenueKind,
    symbol_id: AggSymbolId,
    book: &LocalOrderBook,
    updated_at: Instant,
) -> bool {
    ingress_tx
        .try_send(VenueIngress::BookSnapshot {
            venue,
            symbol_id,
            book: book.clone(),
            updated_at,
        })
        .is_ok()
}

#[derive(Clone, Copy)]
struct LaneWorker<'a> {
    lane: VenueLane,
    control: &'a LaneControl,
    ingress_tx: &'a SyncSender<VenueIngress>,
    stop: &'a Arc<AtomicBool>,
    session_stop: &'a Arc<AtomicBool>,
    liquidations: &'a SharedLiquidationLedgers,
    generation: u64,
}

struct LaneFeed<'a> {
    worker: LaneWorker<'a>,
    targets: VenueLaneTargets,
    applied_version: u64,
    subscribed_at: BTreeMap<AggSymbolId, i64>,
    books: LaneBooks,
    pending_trades: Vec<VenueTradeItem>,
    local_seq: u64,
    connected_at: Instant,
    last_activity: Instant,
    last_ping: Instant,
    last_book_publish: Instant,
}

enum LaneUpdate {
    Active,
    Idle,
    Failed,
}

impl LaneWorker<'_> {
    fn run(self) {
        let Self {
            lane,
            control,
            stop,
            session_stop,
            ingress_tx,
            ..
        } = self;
        let mut backoff = VENUE_BACKOFF_INITIAL;
        let mut binance_req_id: u64 = 1;

        loop {
            let Some((applied_version, targets)) =
                control.wait_until_non_empty_or_stop(stop, session_stop)
            else {
                return;
            };
            let Some(mut sock) = self.connect(&targets, &mut binance_req_id, backoff) else {
                if should_stop(stop, session_stop) {
                    return;
                }
                control.wait_backoff(backoff, stop, session_stop);
                backoff = (backoff * 2).min(VENUE_BACKOFF_MAX);
                continue;
            };
            let mut feed = LaneFeed::new(self, applied_version, targets);
            if !send_ingress_checked(
                ingress_tx,
                VenueIngress::Connected { lane },
                stop,
                session_stop,
            ) {
                control.set_shutdown(None);
                sock.close();
                return;
            }
            let idle = feed.drive(&mut sock, &mut binance_req_id, &mut backoff);
            control.set_shutdown(None);
            sock.close();
            if should_stop(stop, session_stop) {
                return;
            }
            if !send_ingress_checked(
                ingress_tx,
                VenueIngress::Disconnected { lane },
                stop,
                session_stop,
            ) {
                return;
            }
            if feed.connected_at.elapsed() >= VENUE_HEALTHY_RESET_AFTER {
                backoff = VENUE_BACKOFF_INITIAL;
            }
            if !idle {
                control.wait_backoff(backoff, stop, session_stop);
                backoff = (backoff * 2).min(VENUE_BACKOFF_MAX);
            }
        }
    }

    fn connect(
        self,
        targets: &VenueLaneTargets,
        binance_req_id: &mut u64,
        backoff: Duration,
    ) -> Option<MarketSocket> {
        let Self {
            lane,
            control,
            stop,
            session_stop,
            ..
        } = self;
        let (mut sock, shutdown_handle) =
            match MarketSocket::connect(lane.ws_url(), AGGREGATED_VENUE_TIMEOUT, session_stop) {
                Ok(pair) => pair,
                Err(error) => {
                    if should_stop(stop, session_stop) {
                        return None;
                    }
                    diagnostic!(
                        "Aeris aggregated {} connect failed ({error}); retrying in {}s",
                        lane.label(),
                        backoff.as_secs()
                    );
                    return None;
                }
            };
        control.set_shutdown(Some(shutdown_handle));

        let empty_targets = VenueLaneTargets::default();
        if let Err(error) = reconcile_lane_subscriptions(
            lane,
            &mut sock,
            &empty_targets,
            targets,
            binance_req_id,
            true,
        ) {
            control.set_shutdown(None);
            sock.close();
            if should_stop(stop, session_stop) {
                return None;
            }
            diagnostic!(
                "Aeris aggregated {} subscribe failed ({error}); retrying in {}s",
                lane.label(),
                backoff.as_secs()
            );
            return None;
        }
        Some(sock)
    }
}

impl<'a> LaneFeed<'a> {
    fn new(worker: LaneWorker<'a>, applied_version: u64, targets: VenueLaneTargets) -> Self {
        let connected_at = Instant::now();
        let now_nanos = now_unix_nanos();
        let subscribed_at: BTreeMap<AggSymbolId, i64> = targets
            .symbols
            .values()
            .map(|target| (target.symbol_id, now_nanos))
            .collect();
        Self {
            worker,
            targets,
            applied_version,
            subscribed_at,
            books: LaneBooks::for_lane(worker.lane),
            pending_trades: Vec::with_capacity(VENUE_TRADE_FLUSH_COUNT),
            local_seq: 0,
            connected_at,
            last_activity: connected_at,
            last_ping: connected_at,
            last_book_publish: connected_at,
        }
    }

    fn drive(
        &mut self,
        sock: &mut MarketSocket,
        binance_req_id: &mut u64,
        backoff: &mut Duration,
    ) -> bool {
        let LaneWorker {
            lane,
            stop,
            session_stop,
            ingress_tx,
            ..
        } = self.worker;
        while !should_stop(stop, session_stop) {
            match self.update(sock, binance_req_id) {
                LaneUpdate::Active => {}
                LaneUpdate::Idle => return true,
                LaneUpdate::Failed => break,
            }
            self.books.drain_binance_snapshots();
            if self.last_ping.elapsed() >= PING_INTERVAL {
                if let Err(error) = send_lane_ping(lane, sock) {
                    diagnostic!(
                        "Aeris aggregated {} keepalive failed ({error}); reconnecting",
                        lane.label()
                    );
                    break;
                }
                self.last_ping = Instant::now();
            }

            if self.last_activity.elapsed() >= VENUE_SILENCE_TIMEOUT {
                diagnostic!(
                    "Aeris aggregated {} silent for {}s; reconnecting",
                    lane.label(),
                    VENUE_SILENCE_TIMEOUT.as_secs()
                );
                break;
            }
            if !self.poll(sock) {
                break;
            }
            if self.last_book_publish.elapsed() >= BOOK_PUBLISH_INTERVAL {
                self.books.publish_dirty(lane, ingress_tx);
                self.last_book_publish = Instant::now();
            }

            if self.connected_at.elapsed() >= VENUE_HEALTHY_RESET_AFTER {
                *backoff = VENUE_BACKOFF_INITIAL;
            }
        }
        false
    }

    fn update(&mut self, sock: &mut MarketSocket, binance_req_id: &mut u64) -> LaneUpdate {
        let LaneWorker { lane, control, .. } = self.worker;
        if let Some((next_version, next_targets)) =
            control.snapshot_if_changed(self.applied_version)
        {
            self.applied_version = next_version;
            if next_targets.symbols.is_empty() {
                return LaneUpdate::Idle;
            }
            if let Err(error) = reconcile_lane_subscriptions(
                lane,
                sock,
                &self.targets,
                &next_targets,
                binance_req_id,
                false,
            ) {
                diagnostic!(
                    "Aeris aggregated {} subscription update failed ({error}); reconnecting",
                    lane.label()
                );
                return LaneUpdate::Failed;
            }
            let updated_nanos = now_unix_nanos();
            let next_ids: BTreeSet<AggSymbolId> =
                next_targets.symbols.values().map(|t| t.symbol_id).collect();
            self.subscribed_at.retain(|id, _| next_ids.contains(id));
            for id in next_ids {
                self.subscribed_at.entry(id).or_insert(updated_nanos);
            }
            self.targets = next_targets;
            self.books.retain_targets(&self.targets);
        }
        LaneUpdate::Active
    }

    fn poll(&mut self, sock: &mut MarketSocket) -> bool {
        let LaneWorker {
            lane,
            ingress_tx,
            stop,
            session_stop,
            ..
        } = self.worker;
        let poll_window = if self.pending_trades.is_empty() {
            VENUE_IDLE_READ_TIMEOUT
        } else {
            VENUE_ACTIVE_READ_TIMEOUT
        };
        let deadline = Instant::now() + poll_window;
        for _ in 0..MAX_FRAMES_PER_POLL {
            let poll = sock.read_event_with(deadline, |text| self.parse(text));
            match poll {
                Ok(MarketSocketPoll::Text | MarketSocketPoll::Pong) => {
                    self.last_activity = Instant::now();
                    if self.pending_trades.len() >= VENUE_TRADE_FLUSH_COUNT
                        && !flush_pending_trades(
                            lane,
                            &mut self.pending_trades,
                            ingress_tx,
                            stop,
                            session_stop,
                        )
                    {
                        return false;
                    }
                }
                Err(err) if err.is_read_timeout() => break,
                Err(err) => {
                    if !should_stop(stop, session_stop) {
                        diagnostic!(
                            "Aeris aggregated {} disconnected ({err}); reconnecting",
                            lane.label()
                        );
                    }
                    return false;
                }
            }
        }
        flush_pending_trades(
            lane,
            &mut self.pending_trades,
            ingress_tx,
            stop,
            session_stop,
        )
    }
}

fn send_lane_ping(
    lane: VenueLane,
    sock: &mut MarketSocket,
) -> Result<(), aeris_platform_runtime::MarketSocketError> {
    match lane {
        VenueLane::BinanceFuturesMarket
        | VenueLane::BinanceFuturesPublic
        | VenueLane::BinanceSpot
        | VenueLane::CoinbaseSpot => sock.send_ping(),
        VenueLane::BybitLinear | VenueLane::BybitSpot => {
            sock.send_text(&aeris_bybit_market_adapter::build_ping())
        }
        VenueLane::OkxPublic => sock.send_text(&aeris_okx_market_adapter::build_ping()),
        VenueLane::Hyperliquid => sock.send_text(&aeris_hyperliquid_market_adapter::build_ping()),
    }
}

fn binance_streams_for(lane: VenueLane, targets: &VenueLaneTargets) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for sym in targets.symbols.keys() {
        let lower = sym.to_ascii_lowercase();
        match lane {
            VenueLane::BinanceFuturesMarket => {
                out.insert(format!("{lower}@aggTrade"));
                out.insert(format!("{lower}@forceOrder"));
            }
            VenueLane::BinanceFuturesPublic => {
                out.insert(format!("{lower}@depth@100ms"));
            }
            VenueLane::BinanceSpot => {
                out.insert(format!("{lower}@aggTrade"));
                out.insert(format!("{lower}@depth@100ms"));
            }
            _ => {}
        }
    }
    out
}

fn bybit_topics_for(lane: VenueLane, targets: &VenueLaneTargets) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let is_linear = lane == VenueLane::BybitLinear;
    for sym in targets.symbols.keys() {
        out.insert(format!("publicTrade.{sym}"));
        out.insert(format!("orderbook.200.{sym}"));
        if is_linear {
            out.insert(format!("allLiquidation.{sym}"));
        }
    }
    out
}

fn okx_args_for(targets: &VenueLaneTargets) -> BTreeSet<(String, String)> {
    let mut out = BTreeSet::new();
    let mut has_swap = false;
    for (inst_id, target) in &targets.symbols {
        out.insert(("trades".to_string(), inst_id.clone()));
        out.insert(("books".to_string(), inst_id.clone()));
        has_swap |= target.is_perp;
    }
    if has_swap {
        out.insert(("liquidation-orders".to_string(), "SWAP".to_string()));
    }
    out
}

fn reconcile_lane_subscriptions(
    lane: VenueLane,
    sock: &mut MarketSocket,
    current: &VenueLaneTargets,
    desired: &VenueLaneTargets,
    binance_req_id: &mut u64,
    initial: bool,
) -> Result<(), aeris_platform_runtime::MarketSocketError> {
    match lane {
        VenueLane::BinanceFuturesMarket
        | VenueLane::BinanceFuturesPublic
        | VenueLane::BinanceSpot => {
            let old = binance_streams_for(lane, current);
            let new = binance_streams_for(lane, desired);
            let to_unsub: Vec<String> = old.difference(&new).cloned().collect();
            let to_sub: Vec<String> = new.difference(&old).cloned().collect();
            if !to_unsub.is_empty() {
                *binance_req_id = binance_req_id.saturating_add(1);
                sock.send_text(&aeris_binance_market_adapter::build_unsubscribe(
                    &to_unsub,
                    *binance_req_id,
                ))?;
            }
            if !to_sub.is_empty() {
                *binance_req_id = binance_req_id.saturating_add(1);
                sock.send_text(&aeris_binance_market_adapter::build_subscribe(
                    &to_sub,
                    *binance_req_id,
                ))?;
            }
        }
        VenueLane::BybitLinear | VenueLane::BybitSpot => {
            let old = bybit_topics_for(lane, current);
            let new = bybit_topics_for(lane, desired);
            let to_unsub: Vec<String> = old.difference(&new).cloned().collect();
            let to_sub: Vec<String> = new.difference(&old).cloned().collect();
            for chunk in to_unsub.chunks(10) {
                sock.send_text(&aeris_bybit_market_adapter::build_unsubscribe(chunk))?;
            }
            for chunk in to_sub.chunks(10) {
                sock.send_text(&aeris_bybit_market_adapter::build_subscribe(chunk))?;
            }
        }
        VenueLane::OkxPublic => {
            let old = okx_args_for(current);
            let new = okx_args_for(desired);
            let to_unsub: Vec<(String, String)> = old.difference(&new).cloned().collect();
            let to_sub: Vec<(String, String)> = new.difference(&old).cloned().collect();
            if !to_unsub.is_empty() {
                sock.send_text(&aeris_okx_market_adapter::build_unsubscribe(&to_unsub))?;
            }
            if !to_sub.is_empty() {
                sock.send_text(&aeris_okx_market_adapter::build_subscribe(&to_sub))?;
            }
        }
        VenueLane::CoinbaseSpot => {
            reconcile_coinbase_subscriptions(sock, current, desired, initial)?;
        }
        VenueLane::Hyperliquid => {
            reconcile_hyperliquid_subscriptions(sock, current, desired)?;
        }
    }
    Ok(())
}

fn reconcile_coinbase_subscriptions(
    sock: &mut MarketSocket,
    current: &VenueLaneTargets,
    desired: &VenueLaneTargets,
    initial: bool,
) -> Result<(), aeris_platform_runtime::MarketSocketError> {
    if initial {
        sock.send_text(&aeris_coinbase_market_adapter::build_subscribe(
            "heartbeats",
            &[],
        ))?;
    }
    let old: BTreeSet<&str> = current.symbols.keys().map(String::as_str).collect();
    let new: BTreeSet<&str> = desired.symbols.keys().map(String::as_str).collect();
    let to_unsub: Vec<String> = old.difference(&new).map(|s| (*s).to_string()).collect();
    let to_sub: Vec<String> = new.difference(&old).map(|s| (*s).to_string()).collect();
    if !to_unsub.is_empty() {
        sock.send_text(&aeris_coinbase_market_adapter::build_unsubscribe(
            "market_trades",
            &to_unsub,
        ))?;
        sock.send_text(&aeris_coinbase_market_adapter::build_unsubscribe(
            "level2", &to_unsub,
        ))?;
    }
    if !to_sub.is_empty() {
        sock.send_text(&aeris_coinbase_market_adapter::build_subscribe(
            "market_trades",
            &to_sub,
        ))?;
        sock.send_text(&aeris_coinbase_market_adapter::build_subscribe(
            "level2", &to_sub,
        ))?;
    }
    Ok(())
}

fn reconcile_hyperliquid_subscriptions(
    sock: &mut MarketSocket,
    current: &VenueLaneTargets,
    desired: &VenueLaneTargets,
) -> Result<(), aeris_platform_runtime::MarketSocketError> {
    let old: BTreeSet<&str> = current.symbols.keys().map(String::as_str).collect();
    let new: BTreeSet<&str> = desired.symbols.keys().map(String::as_str).collect();
    for coin in old.difference(&new) {
        sock.send_text(&aeris_hyperliquid_market_adapter::build_unsubscribe(
            &serde_json::json!({ "type": "trades", "coin": coin }),
        ))?;
        sock.send_text(&aeris_hyperliquid_market_adapter::build_unsubscribe(
            &serde_json::json!({ "type": "l2Book", "coin": coin }),
        ))?;
    }
    for coin in new.difference(&old) {
        if let Ok(frame) = aeris_hyperliquid_market_adapter::build_trades_subscription(coin) {
            sock.send_text(&frame)?;
        }
        if let Ok(frame) = aeris_hyperliquid_market_adapter::build_l2_subscription(coin) {
            sock.send_text(&frame)?;
        }
    }
    Ok(())
}

fn text_trade(
    venue: VenueKind,
    symbol_id: AggSymbolId,
    sub_nanos: i64,
    id: String,
    trade: &aeris_market_data::MarketTrade,
    received_nanos: i64,
) -> VenueTradeItem {
    let exchange_nanos = trade
        .metadata
        .timestamps
        .exchange_unix_nanos
        .unwrap_or(received_nanos);
    VenueTradeItem {
        symbol_id,
        dedup_key: TradeDedupKey::Text(venue, symbol_id, id.clone()),
        subscribed_unix_nanos: sub_nanos,
        price: trade.price,
        quantity: trade.quantity,
        exchange_unix_nanos: exchange_nanos,
        received_unix_nanos: received_nanos,
        aggressor: trade.aggressor,
        trade_id: TradeIdRepr::Text(id),
    }
}

impl LaneFeed<'_> {
    fn parse(&mut self, text: &str) {
        match self.worker.lane {
            VenueLane::BinanceFuturesMarket
            | VenueLane::BinanceFuturesPublic
            | VenueLane::BinanceSpot => self.parse_binance(text),
            VenueLane::BybitLinear | VenueLane::BybitSpot => self.parse_bybit(text),
            VenueLane::OkxPublic => self.parse_okx(text),
            VenueLane::CoinbaseSpot => self.parse_coinbase(text),
            VenueLane::Hyperliquid => self.parse_hyperliquid(text),
        }
    }

    fn parse_binance(&mut self, text: &str) {
        let Ok(parsed) = aeris_binance_market_adapter::parse_ws_frame(text) else {
            return;
        };
        let received_nanos = now_unix_nanos();
        match parsed {
            BinanceWsEvent::AggTrade(raw) => {
                let Ok(decoded) = aeris_binance_market_adapter::decode_agg_trade_raw(&raw) else {
                    return;
                };
                let Some(target) = self.targets.symbols.get(&decoded.wire_symbol) else {
                    return;
                };
                let sub_nanos = self
                    .subscribed_at
                    .get(&target.symbol_id)
                    .copied()
                    .unwrap_or(0);
                self.pending_trades.push(VenueTradeItem {
                    symbol_id: target.symbol_id,
                    dedup_key: TradeDedupKey::Numeric(
                        VenueKind::Binance,
                        target.symbol_id,
                        decoded.agg_trade_id,
                    ),
                    subscribed_unix_nanos: sub_nanos,
                    price: decoded.price,
                    quantity: decoded.quantity,
                    exchange_unix_nanos: decoded.exchange_nanos,
                    received_unix_nanos: received_nanos,
                    aggressor: decoded.aggressor,
                    trade_id: TradeIdRepr::Numeric(decoded.agg_trade_id),
                });
            }
            BinanceWsEvent::DepthUpdate(raw) => self.binance_depth(&raw),
            BinanceWsEvent::ForceOrder(raw) => {
                if let Ok((sym, event)) = aeris_binance_market_adapter::decode_force_order(&raw) {
                    self.worker.liquidations.binance.record(&sym, event);
                }
            }
            _ => {}
        }
    }

    fn binance_depth(&mut self, raw: &serde_json::value::RawValue) {
        let LaneBooks::Binance {
            kind,
            books: map,
            depth_tx,
            inflight,
            ..
        } = &mut self.books
        else {
            return;
        };
        let Ok(delta) = aeris_binance_market_adapter::decode_depth_update(raw) else {
            return;
        };
        let Some(target) = self.targets.symbols.get(&delta.symbol) else {
            return;
        };
        let sym = delta.symbol.clone();
        let slot = map.entry(sym.clone()).or_insert_with(|| BinanceBookSlot {
            symbol_id: target.symbol_id,
            sync: BinanceOrderBookSync::new(*kind),
            dirty: false,
            was_synced: false,
            updated_at: Instant::now(),
            last_resync: None,
        });
        slot.symbol_id = target.symbol_id;
        match slot.sync.on_ws_delta(delta) {
            BinanceBookOutcome::Updated => {
                slot.was_synced = true;
                slot.updated_at = Instant::now();
                slot.dirty = true;
            }
            BinanceBookOutcome::BufferedAwaitingSnapshot | BinanceBookOutcome::NeedsResync => {
                if slot.was_synced && !slot.sync.is_synced() {
                    slot.was_synced = false;
                    slot.dirty = false;
                    let _ = self.worker.ingress_tx.try_send(VenueIngress::BookCleared {
                        venue: VenueKind::Binance,
                        symbol_id: target.symbol_id,
                    });
                }
                let can = slot
                    .last_resync
                    .is_none_or(|at| at.elapsed() >= RESYNC_COOLDOWN);
                if can {
                    slot.last_resync = Some(Instant::now());
                    spawn_binance_depth_resync(
                        *kind,
                        sym,
                        depth_tx,
                        inflight,
                        self.worker.session_stop,
                    );
                }
            }
        }
    }
}

fn spawn_binance_depth_resync(
    kind: BinanceMarketKind,
    sym: String,
    depth_tx: &SyncSender<(
        String,
        Option<aeris_binance_market_adapter::book::BinanceDepthSnapshot>,
    )>,
    inflight: &mut BTreeSet<String>,
    session_stop: &Arc<AtomicBool>,
) {
    if !inflight.insert(sym.clone()) {
        return;
    }
    let tx = depth_tx.clone();
    let stop_flag = Arc::clone(session_stop);
    let inflight_key = sym.clone();
    let spawned = thread::Builder::new()
        .name("aeris-crypto-agg-depth".to_string())
        .spawn(move || {
            let mut http = BinanceHttpClient::default();
            let snap = http
                .fetch_depth_snapshot(
                    kind,
                    &sym,
                    DEPTH_SNAPSHOT_CAP,
                    BinanceHttpConfig {
                        timeout: AGGREGATED_VENUE_TIMEOUT,
                        ..BinanceHttpConfig::default()
                    },
                    &stop_flag,
                )
                .ok();
            let _ = tx.send((sym, snap));
        });
    if let Err(error) = spawned {
        diagnostic!("Aeris aggregated depth resync could not start: {error}");
        inflight.remove(&inflight_key);
    }
}

impl LaneFeed<'_> {
    fn parse_bybit(&mut self, text: &str) {
        let Ok(parsed) = aeris_bybit_market_adapter::parse_ws_frame(text) else {
            return;
        };
        let received_nanos = now_unix_nanos();
        match parsed {
            BybitWsEvent::Trades { symbol, data } => {
                let Some(target) = self.targets.symbols.get(&symbol) else {
                    return;
                };
                let sub_nanos = self
                    .subscribed_at
                    .get(&target.symbol_id)
                    .copied()
                    .unwrap_or(0);
                if let Ok(decoded) = aeris_bybit_market_adapter::decode_public_trades(
                    &data,
                    VENUE_TEMP_TAG,
                    VENUE_TEMP_TAG,
                    self.worker.generation,
                    &mut self.local_seq,
                    received_nanos,
                ) {
                    for (id, trade) in decoded {
                        self.pending_trades.push(text_trade(
                            VenueKind::Bybit,
                            target.symbol_id,
                            sub_nanos,
                            id,
                            &trade,
                            received_nanos,
                        ));
                    }
                }
            }
            BybitWsEvent::Orderbook {
                symbol,
                msg_type,
                ts_ms,
                data,
            } => {
                self.bybit_book(symbol, &data, &msg_type, ts_ms);
            }
            BybitWsEvent::Liquidations { symbol, data } => {
                if let Ok(events) = aeris_bybit_market_adapter::decode_liquidations(&data) {
                    for event in events {
                        self.worker.liquidations.bybit.record(&symbol, event);
                    }
                }
            }
            _ => {}
        }
    }

    fn bybit_book(
        &mut self,
        symbol: String,
        data: &serde_json::value::RawValue,
        msg_type: &str,
        ts_ms: i64,
    ) {
        let LaneBooks::Bybit(map) = &mut self.books else {
            return;
        };
        let Some(target) = self.targets.symbols.get(&symbol) else {
            return;
        };
        if let Ok(msg) = aeris_bybit_market_adapter::decode_orderbook(data, msg_type, ts_ms) {
            let slot = map.entry(symbol).or_insert_with(|| BybitBookSlot {
                symbol_id: target.symbol_id,
                state: BybitBookState::new(),
                dirty: false,
                updated_at: Instant::now(),
            });
            slot.symbol_id = target.symbol_id;
            if slot.state.apply(&msg).unwrap_or(false) {
                slot.updated_at = Instant::now();
                slot.dirty = true;
            }
        }
    }

    fn parse_okx(&mut self, text: &str) {
        let Ok(parsed) = aeris_okx_market_adapter::parse_ws_frame(text) else {
            return;
        };
        let received_nanos = now_unix_nanos();
        match parsed {
            OkxWsEvent::Trades { inst_id, data } => {
                let Some(target) = self.targets.symbols.get(&inst_id) else {
                    return;
                };
                let sub_nanos = self
                    .subscribed_at
                    .get(&target.symbol_id)
                    .copied()
                    .unwrap_or(0);
                if let Ok(decoded) = aeris_okx_market_adapter::decode_trades(
                    &data,
                    aeris_okx_market_adapter::TradeInstrument {
                        instrument_id: VENUE_TEMP_TAG,
                        entitlement_id: VENUE_TEMP_TAG,
                        ct_val_fixed: target.ct_val_fixed,
                    },
                    self.worker.generation,
                    &mut self.local_seq,
                    received_nanos,
                ) {
                    for (id, trade) in decoded {
                        self.pending_trades.push(text_trade(
                            VenueKind::Okx,
                            target.symbol_id,
                            sub_nanos,
                            id,
                            &trade,
                            received_nanos,
                        ));
                    }
                }
            }
            OkxWsEvent::Books {
                inst_id,
                action,
                data,
            } => {
                self.okx_book(inst_id, &action, &data);
            }
            OkxWsEvent::Liquidations { data } => {
                if let Ok(decoded) =
                    aeris_okx_market_adapter::decode_ws_liquidations(&data, &|inst_id| {
                        self.targets.symbols.get(inst_id).map_or(1.0, |target| {
                            aeris_okx_market_adapter::liquidations::ct_val_scale(
                                target.ct_val_fixed,
                            )
                        })
                    })
                {
                    for (inst_id, event) in decoded {
                        self.worker.liquidations.okx.record(&inst_id, event);
                    }
                }
            }
            _ => {}
        }
    }

    fn okx_book(&mut self, inst_id: String, action: &str, data: &serde_json::value::RawValue) {
        let LaneBooks::Okx(map) = &mut self.books else {
            return;
        };
        let Some(target) = self.targets.symbols.get(&inst_id) else {
            return;
        };
        if let Ok(msgs) = aeris_okx_market_adapter::decode_books(data, action, target.ct_val_fixed)
        {
            let slot = map.entry(inst_id).or_insert_with(|| OkxBookSlot {
                symbol_id: target.symbol_id,
                state: OkxBookState::new(),
                dirty: false,
                updated_at: Instant::now(),
            });
            slot.symbol_id = target.symbol_id;
            for msg in msgs {
                if slot.state.apply(&msg) == OkxBookApplyOutcome::Updated {
                    slot.updated_at = Instant::now();
                    slot.dirty = true;
                }
            }
        }
    }

    fn parse_coinbase(&mut self, text: &str) {
        let Ok(parsed) = aeris_coinbase_market_adapter::parse_ws_frame(text) else {
            return;
        };
        let targets = &self.targets;
        let received_nanos = now_unix_nanos();
        match parsed {
            CoinbaseWsEvent::MarketTrades {
                events: raw_events, ..
            } => {
                let Ok(decoded) = aeris_coinbase_market_adapter::decode_ws_trades(
                    &raw_events,
                    |product_id| {
                        targets
                            .symbols
                            .contains_key(product_id)
                            .then(|| (VENUE_TEMP_TAG.to_string(), VENUE_TEMP_TAG.to_string()))
                    },
                    self.worker.generation,
                    &mut self.local_seq,
                    received_nanos,
                ) else {
                    return;
                };
                for (product_id, trade_id, trade) in decoded {
                    let Some(target) = self.targets.symbols.get(&product_id) else {
                        continue;
                    };
                    let sub_nanos = self
                        .subscribed_at
                        .get(&target.symbol_id)
                        .copied()
                        .unwrap_or(0);
                    self.pending_trades.push(text_trade(
                        VenueKind::Coinbase,
                        target.symbol_id,
                        sub_nanos,
                        trade_id,
                        &trade,
                        received_nanos,
                    ));
                }
            }
            CoinbaseWsEvent::L2Data {
                timestamp_nanos,
                events: raw_events,
                ..
            } => {
                self.coinbase_book(&raw_events, timestamp_nanos, received_nanos);
            }
            CoinbaseWsEvent::Heartbeat { .. }
            | CoinbaseWsEvent::Subscriptions { .. }
            | CoinbaseWsEvent::Ignored { .. } => {}
        }
    }

    fn coinbase_book(
        &mut self,
        raw_events: &serde_json::value::RawValue,
        timestamp_nanos: i64,
        received_nanos: i64,
    ) {
        let LaneBooks::Coinbase(map) = &mut self.books else {
            return;
        };
        let fallback_ts = if timestamp_nanos > 0 {
            timestamp_nanos
        } else {
            received_nanos
        };
        let Ok(msgs) = aeris_coinbase_market_adapter::decode_l2_events(raw_events, fallback_ts)
        else {
            return;
        };
        for msg in msgs {
            let Some(target) = self.targets.symbols.get(&msg.product_id) else {
                continue;
            };
            let slot = map
                .entry(msg.product_id.clone())
                .or_insert_with(|| CoinbaseBookSlot {
                    symbol_id: target.symbol_id,
                    state: CoinbaseBookState::new(),
                    dirty: false,
                    updated_at: Instant::now(),
                });
            slot.symbol_id = target.symbol_id;
            if slot.state.apply(&msg) == CoinbaseBookApplyOutcome::Updated {
                slot.updated_at = Instant::now();
                slot.dirty = true;
            }
        }
    }

    fn parse_hyperliquid(&mut self, text: &str) {
        let Ok(parsed) = aeris_hyperliquid_market_adapter::parse_ws_frame(text) else {
            return;
        };
        let received_nanos = now_unix_nanos();
        match parsed {
            HlWsEvent::Trades { coin, trades: raw } => {
                let Some(target) = self.targets.symbols.get(&coin) else {
                    return;
                };
                let sub_nanos = self
                    .subscribed_at
                    .get(&target.symbol_id)
                    .copied()
                    .unwrap_or(0);
                self.local_seq = self.local_seq.saturating_add(1).max(1);
                if let Ok(batch) = aeris_hyperliquid_market_adapter::decode_trades_batch(
                    &raw,
                    &coin,
                    aeris_hyperliquid_market_adapter::MarketIdentity {
                        instrument_id: VENUE_TEMP_TAG,
                        entitlement_id: VENUE_TEMP_TAG,
                    },
                    self.worker.generation,
                    received_nanos,
                    self.local_seq,
                ) {
                    for trade in batch.trades {
                        let exchange_nanos = trade
                            .metadata
                            .timestamps
                            .exchange_unix_nanos
                            .unwrap_or(received_nanos);
                        let (dedup_key, trade_id) =
                            hyperliquid_trade_id(target.symbol_id, trade.trade_id);
                        self.pending_trades.push(VenueTradeItem {
                            symbol_id: target.symbol_id,
                            dedup_key,
                            subscribed_unix_nanos: sub_nanos,
                            price: trade.price,
                            quantity: trade.quantity,
                            exchange_unix_nanos: exchange_nanos,
                            received_unix_nanos: received_nanos,
                            aggressor: trade.aggressor,
                            trade_id,
                        });
                    }
                }
            }
            HlWsEvent::Book { coin, book: raw } => {
                apply_hyperliquid_book(
                    &coin,
                    &raw,
                    &self.targets,
                    &mut self.books,
                    self.worker.generation,
                    received_nanos,
                );
            }
            _ => {}
        }
    }
}

fn hyperliquid_trade_id(symbol_id: AggSymbolId, id: String) -> (TradeDedupKey, TradeIdRepr) {
    match id.parse::<u64>() {
        Ok(num) => (
            TradeDedupKey::Numeric(VenueKind::Hyperliquid, symbol_id, num),
            TradeIdRepr::Numeric(num),
        ),
        Err(_) => (
            TradeDedupKey::Text(VenueKind::Hyperliquid, symbol_id, id.clone()),
            TradeIdRepr::Text(id),
        ),
    }
}

fn apply_hyperliquid_book(
    coin: &str,
    raw: &serde_json::value::RawValue,
    targets: &VenueLaneTargets,
    books: &mut LaneBooks,
    generation: u64,
    received_nanos: i64,
) {
    let LaneBooks::Hyperliquid(map) = books else {
        return;
    };
    let Some(target) = targets.symbols.get(coin) else {
        return;
    };
    let Ok(decoded) = aeris_hyperliquid_market_adapter::decode_book_snapshot(
        raw,
        coin,
        aeris_hyperliquid_market_adapter::MarketIdentity {
            instrument_id: VENUE_TEMP_TAG,
            entitlement_id: VENUE_TEMP_TAG,
        },
        generation,
        1,
        received_nanos,
    ) else {
        return;
    };
    let bids: Vec<BookLevelUpdate> = decoded
        .snapshot
        .bids
        .iter()
        .map(|l| BookLevelUpdate {
            price: l.price,
            quantity: l.quantity,
            order_count: l.order_count,
        })
        .collect();
    let asks: Vec<BookLevelUpdate> = decoded
        .snapshot
        .asks
        .iter()
        .map(|l| BookLevelUpdate {
            price: l.price,
            quantity: l.quantity,
            order_count: l.order_count,
        })
        .collect();
    let slot = map.entry(coin.to_string()).or_insert_with(|| HlBookSlot {
        symbol_id: target.symbol_id,
        book: LocalOrderBook::new(20),
        dirty: false,
        updated_at: Instant::now(),
    });
    slot.symbol_id = target.symbol_id;
    if slot.book.apply_snapshot(&bids, &asks).is_ok() {
        slot.updated_at = Instant::now();
        slot.dirty = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_ingress_keeps_book_dirty_until_latest_snapshot_is_sent() {
        let (tx, rx) = mpsc::sync_channel(1);
        let lane = VenueLane::Hyperliquid;
        tx.try_send(VenueIngress::Connected { lane })
            .expect("occupy queue");
        let mut book = LocalOrderBook::new(20);
        let level = |price| BookLevelUpdate {
            price,
            quantity: 1,
            order_count: None,
        };
        book.apply_snapshot(&[level(100)], &[level(102)])
            .expect("valid snapshot");
        let mut books = LaneBooks::Hyperliquid(BTreeMap::from([(
            "BTC".into(),
            HlBookSlot {
                symbol_id: AggSymbolId(1),
                book,
                dirty: true,
                updated_at: Instant::now(),
            },
        )]));
        books.publish_dirty(lane, &tx);
        assert!(matches!(rx.try_recv(), Ok(VenueIngress::Connected { .. })));
        let LaneBooks::Hyperliquid(map) = &mut books else {
            unreachable!()
        };
        let slot = map.get_mut("BTC").expect("book");
        assert!(slot.dirty);
        let latest = Instant::now();
        slot.updated_at = latest;
        books.publish_dirty(lane, &tx);
        assert!(
            matches!(rx.try_recv(),Ok(VenueIngress::BookSnapshot {updated_at,..}) if updated_at==latest)
        );
        books.publish_dirty(lane, &tx);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn single_venue_drop_and_reconnect_never_triggers_provider_recovery() {
        let mut conn = AggregateConnectivity::default();
        let t0 = Instant::now();

        assert_eq!(
            conn.on_lane_connected(VenueLane::BinanceFuturesMarket),
            Some(ConnectivityAction::EmitConnected)
        );
        assert_eq!(conn.on_lane_connected(VenueLane::BybitLinear), None);
        assert_eq!(conn.on_lane_connected(VenueLane::OkxPublic), None);

        // One venue drops while peers stay healthy.
        conn.on_lane_disconnected(VenueLane::BinanceFuturesMarket, true, t0);
        assert!(!conn.poll_recovery(true, t0 + Duration::from_secs(10)));

        // That venue reconnects seamlessly without triggering Connected/Recovering churn.
        assert_eq!(
            conn.on_lane_connected(VenueLane::BinanceFuturesMarket),
            None
        );
        assert!(!conn.poll_recovery(true, t0 + Duration::from_secs(11)));
    }

    #[test]
    fn all_venues_down_recovers_only_after_grace_and_reconnects_cleanly() {
        let mut conn = AggregateConnectivity::default();
        let t0 = Instant::now();

        assert_eq!(
            conn.on_lane_connected(VenueLane::BybitLinear),
            Some(ConnectivityAction::EmitConnected)
        );
        assert_eq!(conn.on_lane_connected(VenueLane::OkxPublic), None);

        conn.on_lane_disconnected(VenueLane::BybitLinear, true, t0);
        conn.on_lane_disconnected(VenueLane::OkxPublic, true, t0);

        // Within grace window: no recovery yet.
        assert!(!conn.poll_recovery(true, t0 + Duration::from_millis(1_500)));

        // Past grace window: emit Recovering exactly once.
        assert!(conn.poll_recovery(true, t0 + ALL_VENUES_DOWN_GRACE));
        assert!(!conn.poll_recovery(true, t0 + ALL_VENUES_DOWN_GRACE + Duration::from_secs(1)));

        // First venue back transitions out of recovery with EmitConnected.
        assert_eq!(
            conn.on_lane_connected(VenueLane::BybitLinear),
            Some(ConnectivityAction::EmitConnected)
        );
        // Second venue back is quiet.
        assert_eq!(conn.on_lane_connected(VenueLane::OkxPublic), None);
    }

    #[test]
    fn brief_all_venues_blip_under_grace_does_not_flash_recovering() {
        let mut conn = AggregateConnectivity::default();
        let t0 = Instant::now();

        assert_eq!(
            conn.on_lane_connected(VenueLane::Hyperliquid),
            Some(ConnectivityAction::EmitConnected)
        );
        conn.on_lane_disconnected(VenueLane::Hyperliquid, true, t0);
        assert!(!conn.poll_recovery(true, t0 + Duration::from_millis(900)));
        assert_eq!(conn.on_lane_connected(VenueLane::Hyperliquid), None);
        assert!(!conn.poll_recovery(true, t0 + Duration::from_secs(5)));
    }

    #[test]
    fn clearing_demand_suppresses_recovery_when_lanes_close_for_idle() {
        let mut conn = AggregateConnectivity::default();
        let t0 = Instant::now();

        assert_eq!(
            conn.on_lane_connected(VenueLane::CoinbaseSpot),
            Some(ConnectivityAction::EmitConnected)
        );
        conn.on_demand_cleared();
        conn.on_lane_disconnected(VenueLane::CoinbaseSpot, false, t0);
        assert!(!conn.poll_recovery(false, t0 + Duration::from_secs(10)));
    }
}
