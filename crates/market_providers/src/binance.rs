//! Binance public market-provider registration, catalog worker, history fetcher,
//! and realtime dual-segment (USDT-M Perpetual + Spot) WebSocket worker.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Receiver, SyncSender},
    },
    time::{Duration, Instant},
};

use aeris_binance_market_adapter::{
    BINANCE_FUTURES_MARKET_WS_URL, BINANCE_FUTURES_PUBLIC_WS_URL, BINANCE_SPOT_WS_URL,
    BinanceHttpClient, BinanceHttpConfig, BinanceMarketKind, BinanceOrderBookSync, BinanceWsEvent,
    binance_interval_for_period,
    book::{BinanceDepthSnapshot, BookSyncOutcome},
    build_subscribe, build_unsubscribe, decode_agg_trade_raw, decode_book_ticker_raw,
    decode_depth_update, decode_force_order, decode_live_candle, parse_provider_symbol,
    parse_ws_frame,
};
use aeris_crypto_common::{CryptoError, CryptoResult, LiquidationLedger, TradeDedupRing};
use aeris_market_data::BarPeriod;
use aeris_market_runtime::engine::{
    MarketStream, ProviderCapabilities as EngineProviderCapabilities, StreamRequirements,
};
use aeris_market_runtime::{
    ProviderCatalogSymbol, ProviderConnectionKind, ProviderDailyBarCadence, ProviderFeedLevel,
    ProviderPresentationDescriptor,
    plugin::{
        AlertDemandUpdate, CalendarBarStamp, CandleAdmission, CandleDemandPolicy, CatalogPublisher,
        CatalogSessionBinding, ConcurrencyLimits, DemandFlushPolicy, DepthCapabilities, LiveModel,
        ProviderCapabilities, ProviderCoordinatorWake, ProviderDescriptor,
        ProviderHistoryCapabilities, ProviderRecoveryPolicy, ProviderRuntimeSpec, QuoteCapability,
        ReconnectPolicy, TradeDemandPolicy,
    },
};
use aeris_observability::diagnostic;
use aeris_platform_runtime::{MarketSocket, MarketSocketPoll};

use crate::crypto_runtime::{
    CONNECT_TIMEOUT, CatalogWorker, CryptoCatalogControl, CryptoCatalogEvent, CryptoDemand,
    CryptoEventSender, CryptoHistorySource, CryptoInstrument, CryptoInstrumentDemand,
    CryptoRealtimeControl, CryptoRealtimeEvent, CryptoWorkerConfig, DirectFeed, DirectSockets,
    READ_TIMEOUT, SharedCryptoCatalogs, SocketStatus, crypto_provider_spec, now_unix_nanos,
    run_direct,
};

pub(crate) const BINANCE_PUBLIC_ACCOUNT_ID: &str = "binance-public";
pub(crate) const BINANCE_PUBLIC_ENTITLEMENT_ID: &str = "binance-public";
const CATALOG_WORKER_NAME: &str = "aeris-binance-catalog";
const PROVIDER_WORKER_NAME: &str = "aeris-binance-provider";
const PING_INTERVAL: Duration = Duration::from_secs(20);
const SILENCE_TIMEOUT: Duration = Duration::from_secs(45);
const RESYNC_COOLDOWN: Duration = Duration::from_secs(2);
const MAXIMUM_RECENT_DEPTH_REPAIRS: usize = 128;

pub(crate) const BINANCE_PRESENTATION: ProviderPresentationDescriptor =
    ProviderPresentationDescriptor {
        id: "binance",
        display_name: "Binance",
        chart_interval_labels: crate::resample::DERIVED_CRYPTO_INTERVAL_LABELS,
        daily_bars: ProviderDailyBarCadence::FixedDay,
        search_hint: "Search Binance perpetuals & spot",
        logo_key: "binance",
        broker_venue_id: None,
        attribution: None,
        catalog_symbol: ProviderCatalogSymbol::ProviderSymbol,
        selection_entitlement_id: BINANCE_PUBLIC_ENTITLEMENT_ID,
        catalog_refresh_on_startup: true,
        ready_label_suffix: "",
        feed_level: ProviderFeedLevel::PriceLevels,
        search_categories_available: false,
        market_screen_available: false,
        market_scan_available: false,
        trades_available: true,
        connection_kind: ProviderConnectionKind::Public,
    };

pub(crate) const BINANCE_DESCRIPTOR: ProviderDescriptor = ProviderDescriptor {
    id: "binance",
    presentation: &BINANCE_PRESENTATION,
    login_schema: None,
    capabilities: BINANCE_CAPABILITIES,
    demand_flush: DemandFlushPolicy::Dirty,
};

const BINANCE_CAPABILITIES: ProviderCapabilities = ProviderCapabilities {
    account_id: BINANCE_PUBLIC_ACCOUNT_ID,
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
    reconnect: ReconnectPolicy::hyperliquid(),
    history: ProviderHistoryCapabilities {
        worker: "aeris-binance-history",
        supported_period: binance_supported_period,
    },
    recovery_policy: ProviderRecoveryPolicy::WorkerReconcilesDemand,
    alert_demand_update: AlertDemandUpdate::MarkDirty,
    live_model: LiveModel::ProviderCandles,
    calendar_bar_stamp: CalendarBarStamp::TradingDateMidnightUtc,
    overflow_recovery_detail: "Local market event queue overflow; repairing continuity",
    candle_admission: CandleAdmission::Connected,
    candle_correction_detail: "Binance candle replacement requires covering history",
    candle_wire_interval: Some(binance_candle_interval),
    candle_demand_policy: CandleDemandPolicy::ReconcileAfterSelection,
    trade_demand_policy: TradeDemandPolicy::SessionManaged,
    instrument_missing_detail: "Binance instrument is not installed",
    catalog_session_binding: CatalogSessionBinding::CurrentSession,
    maximum_order_level_instruments: 0,
    recovers_silence: true,
};

pub(crate) fn provider_spec(
    realtime_enabled: bool,
    shared_catalogs: Arc<SharedCryptoCatalogs>,
    liquidation_ledger: Arc<LiquidationLedger>,
) -> ProviderRuntimeSpec {
    let liq_for_rt = Arc::clone(&liquidation_ledger);
    let liq_for_breakdown = Arc::clone(&liquidation_ledger);
    crypto_provider_spec(
        BINANCE_DESCRIPTOR,
        CryptoHistorySource::Binance(BinanceHttpClient::default()),
        realtime_enabled,
        CryptoWorkerConfig {
            catalog_worker_name: CATALOG_WORKER_NAME,
            realtime_worker_name: PROVIDER_WORKER_NAME,
            recovering_detail: "Binance live session is recovering",
            interval_for_period: binance_interval_for_period,
        },
        move |controls, events, ws_gen, stop| {
            run_catalog(controls, events, ws_gen, stop, &shared_catalogs);
        },
        move |controls, events, stop, ws_gen, wake| {
            run_realtime(controls, events, stop, ws_gen, wake, &liq_for_rt);
        },
    )
    .with_open_interest(Arc::new(
        aeris_binance_market_adapter::open_interest::fetch_open_interest,
    ))
    .with_liquidations(Arc::new(move |request, stop| {
        aeris_binance_market_adapter::liquidations::fetch_liquidations(
            &liquidation_ledger,
            request,
            stop,
        )
    }))
    .with_liquidation_breakdown(Arc::new(move |provider_symbol, period, max_points| {
        let Ok(sym_ref) = aeris_binance_market_adapter::parse_provider_symbol(provider_symbol)
        else {
            return Vec::new();
        };
        if sym_ref.kind != BinanceMarketKind::UsdmPerp {
            return Vec::new();
        }
        let samples: Vec<aeris_provider_spi::LiquidationSample> = liq_for_breakdown
            .snapshot_buckets(&sym_ref.wire_symbol, period, max_points)
            .into_iter()
            .map(|b| aeris_provider_spi::LiquidationSample {
                timestamp_unix_nanos: b.timestamp_unix_nanos,
                long_usd: b.long_usd,
                short_usd: b.short_usd,
                long_contracts: b.long_contracts,
                short_contracts: b.short_contracts,
            })
            .collect();
        if samples.is_empty() {
            Vec::new()
        } else {
            vec![aeris_provider_spi::VenueLiquidationSeries {
                venue_id: "binance",
                samples,
            }]
        }
    }))
}

pub(crate) fn binance_candle_interval(period: BarPeriod) -> Result<String, String> {
    binance_interval_for_period(period)
        .map(str::to_owned)
        .map_err(|_| "Binance history is unavailable for this interval".to_string())
}

pub(crate) const BINANCE_NATIVE_SECONDS: &[u32] = &[
    60, 180, 300, 900, 1_800, 3_600, 7_200, 14_400, 21_600, 28_800, 43_200, 86_400, 259_200,
];

pub(crate) fn binance_supported_period(period: BarPeriod) -> Result<(), String> {
    if binance_interval_for_period(period).is_ok() {
        return Ok(());
    }
    crate::resample::supports_or_derives(period, BINANCE_NATIVE_SECONDS)
}

fn run_catalog(
    controls: &Receiver<CryptoCatalogControl>,
    events: &CatalogPublisher<CryptoCatalogEvent>,
    ws_generation: &Arc<AtomicU64>,
    stop: &Arc<AtomicBool>,
    shared_catalogs: &SharedCryptoCatalogs,
) {
    CatalogWorker {
        controls,
        events,
        ws_generation,
        stop,
        provider: "binance",
    }
    .run(
        |refresh| {
            let loaded = shared_catalogs.get_or_fetch_binance(refresh)?;

            Ok(loaded)
        },
        |cat, search, generation| {
            cat.search(
                &search.query,
                usize::try_from(search.maximum_results).unwrap_or(50),
                search.consumer_id,
                generation,
                search.search_generation,
            )
        },
        |cat, select, selection_generation| {
            let item = cat.get(&select.symbol)?;
            Some(
                CryptoInstrument {
                    instrument_id: item.instrument_id.clone(),
                    provider_symbol: item.provider_symbol.clone(),
                    display_symbol: item.display_symbol.clone(),
                    venue_id: item.kind.exchange_label().to_string(),
                    quantity_decimals: item.quantity_decimals,
                    tick_size_fixed: item.tick_size_fixed,
                    is_spot: item.kind == BinanceMarketKind::Spot,
                    quote_asset: &item.quote_asset,
                }
                .install(
                    "binance",
                    BINANCE_PUBLIC_ENTITLEMENT_ID,
                    ws_generation.load(Ordering::Acquire),
                    selection_generation,
                ),
            )
        },
    );
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SegmentRole {
    /// Carries all stream types on one combined socket (Binance Spot).
    All,
    /// Carries `@kline_*` and `@aggTrade` (Binance Futures `/market/stream`).
    FuturesMarket,
    /// Carries `@bookTicker` and `@depth@100ms` (Binance Futures `/public/stream`).
    FuturesPublic,
}

impl SegmentRole {
    const fn carries_market_streams(self) -> bool {
        matches!(self, Self::All | Self::FuturesMarket)
    }

    const fn carries_public_streams(self) -> bool {
        matches!(self, Self::All | Self::FuturesPublic)
    }
}

struct SegmentSocket {
    kind: BinanceMarketKind,
    role: SegmentRole,
    url: &'static str,
    socket: Option<MarketSocket>,
    active_streams: BTreeSet<String>,
    last_activity: Instant,
    books: BTreeMap<String, LiveBook>,
    trade_dedup: BTreeMap<String, TradeDedupRing<u64>>,
    req_id: u64,
}

impl SegmentSocket {
    fn new(kind: BinanceMarketKind, role: SegmentRole, url: &'static str) -> Self {
        Self {
            kind,
            role,
            url,
            socket: None,
            active_streams: BTreeSet::new(),
            last_activity: Instant::now(),
            books: BTreeMap::new(),
            trade_dedup: BTreeMap::new(),
            req_id: 1,
        }
    }

    fn close(&mut self) {
        if let Some(mut sock) = self.socket.take() {
            sock.close();
        }
        self.active_streams.clear();
        self.books.clear();
        self.trade_dedup.clear();
    }

    fn desired_streams(&self, demand: &CryptoDemand) -> BTreeSet<String> {
        let mut streams = BTreeSet::new();
        if self.role.carries_market_streams() {
            for c in &demand.candles {
                if let Ok(sym) = parse_provider_symbol(&c.instrument.provider_symbol)
                    && sym.kind == self.kind
                {
                    streams.insert(format!(
                        "{}@kline_{}",
                        sym.wire_symbol.to_ascii_lowercase(),
                        c.interval
                    ));
                }
            }
            for t in &demand.trades {
                if let Ok(sym) = parse_provider_symbol(&t.provider_symbol)
                    && sym.kind == self.kind
                {
                    streams.insert(format!("{}@aggTrade", sym.wire_symbol.to_ascii_lowercase()));
                }
            }
            if self.kind == BinanceMarketKind::UsdmPerp {
                for inst in demand
                    .candles
                    .iter()
                    .map(|c| &c.instrument)
                    .chain(&demand.trades)
                    .chain(&demand.quotes)
                    .chain(&demand.books)
                {
                    if let Ok(sym) = parse_provider_symbol(&inst.provider_symbol)
                        && sym.kind == BinanceMarketKind::UsdmPerp
                    {
                        streams.insert(format!(
                            "{}@forceOrder",
                            sym.wire_symbol.to_ascii_lowercase()
                        ));
                    }
                }
            }
        }
        if self.role.carries_public_streams() {
            for q in &demand.quotes {
                if let Ok(sym) = parse_provider_symbol(&q.provider_symbol)
                    && sym.kind == self.kind
                {
                    streams.insert(format!(
                        "{}@bookTicker",
                        sym.wire_symbol.to_ascii_lowercase()
                    ));
                }
            }
            for b in &demand.books {
                if let Ok(sym) = parse_provider_symbol(&b.provider_symbol)
                    && sym.kind == self.kind
                {
                    streams.insert(format!(
                        "{}@depth@100ms",
                        sym.wire_symbol.to_ascii_lowercase()
                    ));
                }
            }
        }
        streams
    }

    fn reconcile(&mut self, demand: &CryptoDemand, stop: &Arc<AtomicBool>) -> CryptoResult<()> {
        let desired = self.desired_streams(demand);
        if desired.is_empty() {
            self.close();
            return Ok(());
        }
        if self.socket.is_none() {
            let (sock, _) = MarketSocket::connect(self.url, CONNECT_TIMEOUT, stop)
                .map_err(|e| CryptoError::Transport(e.to_string()))?;
            self.socket = Some(sock);
            self.last_activity = Instant::now();
            self.active_streams.clear();
        }
        let to_unsub: Vec<String> = self.active_streams.difference(&desired).cloned().collect();
        let to_sub: Vec<String> = desired.difference(&self.active_streams).cloned().collect();

        if let Some(sock) = self.socket.as_mut() {
            if !to_unsub.is_empty() {
                self.req_id = self.req_id.saturating_add(1);
                let frame = build_unsubscribe(&to_unsub, self.req_id);
                sock.send_text(&frame)
                    .map_err(|e| CryptoError::Transport(e.to_string()))?;
                for s in to_unsub {
                    self.active_streams.remove(&s);
                }
            }
            if !to_sub.is_empty() {
                self.req_id = self.req_id.saturating_add(1);
                let frame = build_subscribe(&to_sub, self.req_id);
                sock.send_text(&frame)
                    .map_err(|e| CryptoError::Transport(e.to_string()))?;
                for s in to_sub {
                    self.active_streams.insert(s);
                }
            }
        }

        // Retain book synchronizers only for demanded books.
        let demanded_books: BTreeSet<String> = demand
            .books
            .iter()
            .filter_map(|b| parse_provider_symbol(&b.provider_symbol).ok())
            .filter(|s| s.kind == self.kind)
            .map(|s| s.wire_symbol)
            .collect();
        self.books.retain(|sym, _| demanded_books.contains(sym));
        Ok(())
    }
}

fn find_instrument<'a>(
    list: &'a [CryptoInstrumentDemand],
    kind: BinanceMarketKind,
    wire_symbol: &str,
) -> Option<&'a CryptoInstrumentDemand> {
    let expected = format!("{}:{wire_symbol}", kind.prefix());
    list.iter().find(|item| item.provider_symbol == expected)
}

struct LiveBook {
    sync: BinanceOrderBookSync,
    exchange_ms: i64,
}

type DepthKey = (BinanceMarketKind, String);

struct DepthRequest {
    key: DepthKey,
    generation: u64,
}

type DepthReply = (DepthRequest, Option<BinanceDepthSnapshot>);

/// One outstanding request across socket generations. A socket never waits for REST.
struct DepthRepairs {
    requests: SyncSender<DepthRequest>,
    replies: Receiver<DepthReply>,
    recent: BTreeMap<DepthKey, Instant>,
    pending: bool,
}

impl DepthRepairs {
    fn request(&mut self, key: DepthKey, generation: u64, now: Instant) {
        if self.pending {
            return;
        }
        self.recent
            .retain(|_, at| now.saturating_duration_since(*at) < RESYNC_COOLDOWN);
        if self.recent.len() < MAXIMUM_RECENT_DEPTH_REPAIRS
            && !self.recent.contains_key(&key)
            && self
                .requests
                .try_send(DepthRequest {
                    key: key.clone(),
                    generation,
                })
                .is_ok()
        {
            self.recent.insert(key, now);
            self.pending = true;
        }
    }

    fn take_reply(&mut self) -> Option<DepthReply> {
        let reply = self.replies.try_recv().ok()?;
        self.pending = false;
        Some(reply)
    }
}

fn run_realtime(
    controls: &Receiver<CryptoRealtimeControl>,
    events: &CryptoEventSender,
    stop: &Arc<AtomicBool>,
    ws_generation: &Arc<AtomicU64>,
    wake: &ProviderCoordinatorWake,
    liquidation_ledger: &LiquidationLedger,
) {
    let (requests, work) = mpsc::sync_channel::<DepthRequest>(1);
    let (results, replies) = mpsc::sync_channel(1);
    let mut repairs = DepthRepairs {
        requests,
        replies,
        recent: BTreeMap::new(),
        pending: false,
    };
    let worker_stop = Arc::new(AtomicBool::new(false));
    std::thread::scope(|scope| {
        let cancel = Arc::clone(&worker_stop);
        scope.spawn(move || {
            let mut http = BinanceHttpClient::default();
            while let Ok(request) = work.recv() {
                let snapshot = http
                    .fetch_depth_snapshot(
                        request.key.0,
                        &request.key.1,
                        1_000,
                        BinanceHttpConfig::default(),
                        &cancel,
                    )
                    .ok();
                if results.send((request, snapshot)).is_err() {
                    return;
                }
            }
        });
        let mut trade_http = BinanceHttpClient::default();
        run_direct(
            controls,
            events,
            stop,
            ws_generation,
            wake,
            |feed, demand| {
                feed.drive(
                    controls,
                    demand,
                    BinanceSockets::new(&mut trade_http, &mut repairs, liquidation_ledger),
                )
            },
        );
        worker_stop.store(true, Ordering::Release);
        drop(repairs);
    });
}

struct BinanceSockets<'a> {
    futures_market: SegmentSocket,
    futures_public: SegmentSocket,
    spot: SegmentSocket,
    trade_http: &'a mut BinanceHttpClient,
    repairs: &'a mut DepthRepairs,
    liquidation_ledger: &'a LiquidationLedger,
    backfilled_trades: BTreeSet<String>,
    last_ping: Instant,
}

impl<'a> BinanceSockets<'a> {
    fn new(
        trade_http: &'a mut BinanceHttpClient,
        repairs: &'a mut DepthRepairs,
        liquidation_ledger: &'a LiquidationLedger,
    ) -> Self {
        Self {
            futures_market: SegmentSocket::new(
                BinanceMarketKind::UsdmPerp,
                SegmentRole::FuturesMarket,
                BINANCE_FUTURES_MARKET_WS_URL,
            ),
            futures_public: SegmentSocket::new(
                BinanceMarketKind::UsdmPerp,
                SegmentRole::FuturesPublic,
                BINANCE_FUTURES_PUBLIC_WS_URL,
            ),
            spot: SegmentSocket::new(
                BinanceMarketKind::Spot,
                SegmentRole::All,
                BINANCE_SPOT_WS_URL,
            ),
            trade_http,
            repairs,
            liquidation_ledger,
            backfilled_trades: BTreeSet::new(),
            last_ping: Instant::now(),
        }
    }
}

impl DirectSockets for BinanceSockets<'_> {
    fn close(&mut self) {
        self.futures_market.close();
        self.futures_public.close();
        self.spot.close();
    }
    fn reconcile(&mut self, demand: &CryptoDemand, feed: &mut DirectFeed<'_>) -> SocketStatus {
        let Self {
            futures_market,
            futures_public,
            spot,
            ..
        } = self;
        let stop = feed.stop;
        let reconcile_ok = std::thread::scope(|scope| {
            let fm = scope.spawn(|| futures_market.reconcile(demand, stop));
            let fp = scope.spawn(|| futures_public.reconcile(demand, stop));
            let sp = scope.spawn(|| spot.reconcile(demand, stop));
            fm.join().is_ok_and(|res| res.is_ok())
                && fp.join().is_ok_and(|res| res.is_ok())
                && sp.join().is_ok_and(|res| res.is_ok())
        });
        if !reconcile_ok {
            return SocketStatus::Failed;
        }
        backfill_binance_trades(
            demand,
            &mut self.backfilled_trades,
            self.trade_http,
            &mut futures_market.trade_dedup,
            &mut spot.trade_dedup,
            feed,
        );
        // Immediately republish any already-synced order book when a new
        // consumer demands depth on an already-active symbol.
        let now_nanos = now_unix_nanos();
        let now_ms = now_nanos / 1_000_000;
        for seg in [&*futures_public, &*spot] {
            for inst in &demand.books {
                if let Ok(sym_ref) = parse_provider_symbol(&inst.provider_symbol)
                    && sym_ref.kind == seg.kind
                    && let Some(sync) = seg.books.get(&sym_ref.wire_symbol)
                    && sync.sync.is_synced()
                {
                    feed.seq = feed.seq.saturating_add(1).max(1);
                    if let Ok(snapshot) = sync.sync.to_depth_snapshot(
                        inst.book_event(feed.generation, feed.seq, now_nanos),
                        now_ms,
                    ) {
                        feed.emit(CryptoRealtimeEvent::Depth(feed.generation, snapshot));
                    }
                }
            }
        }
        if futures_market.socket.is_some()
            || futures_public.socket.is_some()
            || spot.socket.is_some()
        {
            SocketStatus::Active
        } else {
            SocketStatus::Idle
        }
    }
    fn poll(&mut self, demand: &CryptoDemand, feed: &mut DirectFeed<'_>) -> SocketStatus {
        if let Some((request, Some(snapshot))) = self.repairs.take_reply()
            && request.generation == feed.generation
        {
            let (kind, symbol) = request.key;
            let seg = match kind {
                BinanceMarketKind::UsdmPerp => &mut self.futures_public,
                BinanceMarketKind::Spot => &mut self.spot,
            };
            if let Some(inst) = find_instrument(&demand.books, kind, &symbol)
                && let Some(book) = seg.books.get_mut(&symbol)
                && book.sync.apply_rest_snapshot(&snapshot).is_ok()
                && book.sync.is_synced()
            {
                publish_depth(book, inst, now_unix_nanos(), feed);
            }
        }
        let send_ping = self.last_ping.elapsed() >= PING_INTERVAL;
        let mut status = SocketStatus::Idle;
        for seg in [
            &mut self.futures_market,
            &mut self.futures_public,
            &mut self.spot,
        ] {
            if seg.socket.is_none() {
                continue;
            }
            status = SocketStatus::Active;
            if !poll_segment(
                seg,
                send_ping,
                demand,
                self.repairs,
                self.liquidation_ledger,
                feed,
            ) {
                return SocketStatus::Failed;
            }
        }
        if send_ping {
            self.last_ping = Instant::now();
        }
        status
    }
}

fn poll_segment(
    seg: &mut SegmentSocket,
    send_ping: bool,
    demand: &CryptoDemand,
    repairs: &mut DepthRepairs,
    liquidation_ledger: &LiquidationLedger,
    feed: &mut DirectFeed<'_>,
) -> bool {
    if seg.last_activity.elapsed() > SILENCE_TIMEOUT {
        diagnostic!("Aeris binance {:?} silent for >45s; reconnecting", seg.kind);
        return false;
    }
    if send_ping
        && let Some(sock) = seg.socket.as_mut()
        && let Err(err) = sock.send_ping()
    {
        diagnostic!(
            "Aeris binance {:?} keepalive failed ({err}); reconnecting",
            seg.kind
        );
        return false;
    }
    let deadline = Instant::now() + READ_TIMEOUT;
    for _ in 0..32 {
        let Some(mut sock) = seg.socket.take() else {
            break;
        };
        let read = sock.read_event_with(deadline, |text| {
            seg.last_activity = Instant::now();
            handle_binance_frame(seg, text, demand, repairs, liquidation_ledger, feed);
        });
        seg.socket = Some(sock);
        match read {
            Ok(MarketSocketPoll::Text) => {}
            Ok(MarketSocketPoll::Pong) => {
                seg.last_activity = Instant::now();
                feed.emit(CryptoRealtimeEvent::Heartbeat(feed.generation, None));
            }
            Err(err) if err.is_read_timeout() => break,
            Err(err) => {
                diagnostic!(
                    "Aeris binance {:?} socket disconnected ({err}); reconnecting",
                    seg.kind
                );
                return false;
            }
        }
    }
    true
}

fn backfill_binance_trades(
    demand: &CryptoDemand,
    backfilled: &mut BTreeSet<String>,
    http_client: &mut BinanceHttpClient,
    futures_dedup: &mut BTreeMap<String, TradeDedupRing<u64>>,
    spot_dedup: &mut BTreeMap<String, TradeDedupRing<u64>>,
    feed: &mut DirectFeed<'_>,
) {
    const BACKFILL_PAGES: usize = 5;
    backfilled.retain(|sym| demand.trades.iter().any(|t| t.provider_symbol == *sym));
    for inst in &demand.trades {
        if feed.stop.load(Ordering::Acquire) {
            return;
        }
        if !backfilled.insert(inst.provider_symbol.clone()) {
            continue;
        }
        let Ok(sym) = parse_provider_symbol(&inst.provider_symbol) else {
            continue;
        };
        let Ok(trades) = http_client.fetch_recent_agg_trades(
            aeris_binance_market_adapter::http::TradeBackfill {
                kind: sym.kind,
                wire_symbol: &sym.wire_symbol,
                instrument_id: &inst.instrument_id,
                entitlement_id: &inst.entitlement_id,
                session_generation: feed.generation,
                next_sequence: &mut feed.seq,
                received_unix_nanos: now_unix_nanos(),
                max_pages: BACKFILL_PAGES,
            },
            BinanceHttpConfig::default(),
            feed.stop,
        ) else {
            continue;
        };
        let dedup_map = match sym.kind {
            BinanceMarketKind::UsdmPerp => &mut *futures_dedup,
            BinanceMarketKind::Spot => &mut *spot_dedup,
        };
        let dedup = dedup_map
            .entry(sym.wire_symbol.clone())
            .or_insert_with(|| TradeDedupRing::new(8_192));
        feed.trades.push_many(
            trades
                .into_iter()
                .filter_map(|(agg_id, trade)| dedup.insert(agg_id).then_some(trade)),
            feed.sink,
            feed.events,
            feed.wake,
            feed.generation,
        );
    }
    feed.trades
        .flush_now(feed.sink, feed.events, feed.wake, feed.generation);
}

fn handle_binance_frame(
    seg: &mut SegmentSocket,
    text: &str,
    demand: &CryptoDemand,
    repairs: &mut DepthRepairs,
    liquidation_ledger: &LiquidationLedger,
    feed: &mut DirectFeed<'_>,
) {
    let Ok(parsed) = parse_ws_frame(text) else {
        return;
    };
    let received_nanos = now_unix_nanos();
    match parsed {
        BinanceWsEvent::AggTrade(raw) => {
            binance_trade(seg, &raw, demand, received_nanos, feed);
        }
        BinanceWsEvent::BookTicker(raw) => {
            let Ok(decoded) = decode_book_ticker_raw(&raw) else {
                return;
            };
            let Some(inst) = demand.quotes.iter().find(|inst| {
                parse_provider_symbol(&inst.provider_symbol).is_ok_and(|sym_ref| {
                    sym_ref.kind == seg.kind && sym_ref.wire_symbol == decoded.wire_symbol
                })
            }) else {
                return;
            };
            feed.seq = feed.seq.saturating_add(1).max(1);
            if let Ok((_, quote)) = decoded.into_top_of_book_quote(
                &inst.instrument_id,
                &inst.entitlement_id,
                feed.generation,
                feed.seq,
                received_nanos,
            ) {
                feed.emit(CryptoRealtimeEvent::Quote(feed.generation, quote));
            }
        }
        BinanceWsEvent::Kline(raw) => {
            if let Ok((sym, interval, live)) = decode_live_candle(&raw) {
                let provider_symbol = format!("{}:{sym}", seg.kind.prefix());
                feed.candles.push((provider_symbol, interval, live.bar));
            }
        }
        BinanceWsEvent::DepthUpdate(raw) => {
            binance_depth(seg, &raw, demand, repairs, received_nanos, feed);
        }
        BinanceWsEvent::ForceOrder(raw) => {
            if let Ok((sym, event)) = decode_force_order(&raw) {
                liquidation_ledger.record(&sym, event);
            }
        }
        BinanceWsEvent::Ack | BinanceWsEvent::Ignored => {}
    }
}
fn binance_trade(
    seg: &mut SegmentSocket,
    raw: &serde_json::value::RawValue,
    demand: &CryptoDemand,
    received_nanos: i64,
    feed: &mut DirectFeed<'_>,
) {
    let Ok(decoded) = decode_agg_trade_raw(raw) else {
        return;
    };
    let Some(inst) = demand.trades.iter().find(|inst| {
        parse_provider_symbol(&inst.provider_symbol).is_ok_and(|sym_ref| {
            sym_ref.kind == seg.kind && sym_ref.wire_symbol == decoded.wire_symbol
        })
    }) else {
        return;
    };
    feed.seq = feed.seq.saturating_add(1).max(1);
    if let Ok((sym, agg_id, trade)) = decoded.into_market_trade(
        &inst.instrument_id,
        &inst.entitlement_id,
        feed.generation,
        feed.seq,
        received_nanos,
    ) {
        let ring = seg
            .trade_dedup
            .entry(sym)
            .or_insert_with(|| TradeDedupRing::new(4_096));
        if ring.insert(agg_id) {
            feed.trades
                .push(trade, feed.sink, feed.events, feed.wake, feed.generation);
        }
    }
}
fn binance_depth(
    seg: &mut SegmentSocket,
    raw: &serde_json::value::RawValue,
    demand: &CryptoDemand,
    repairs: &mut DepthRepairs,
    received_nanos: i64,
    feed: &mut DirectFeed<'_>,
) {
    let Ok(delta) = decode_depth_update(raw) else {
        return;
    };
    let sym = delta.symbol.clone();
    let Some(inst) = find_instrument(&demand.books, seg.kind, &sym) else {
        return;
    };
    let book = seg.books.entry(sym.clone()).or_insert_with(|| LiveBook {
        sync: BinanceOrderBookSync::new(seg.kind),
        exchange_ms: delta.event_time_ms,
    });
    book.exchange_ms = delta.event_time_ms;
    match book.sync.on_ws_delta(delta) {
        BookSyncOutcome::Updated if book.sync.is_synced() => {
            publish_depth(book, inst, received_nanos, feed);
            if let Some(quote) = book.sync.to_top_of_book(
                inst.book_event(feed.generation, feed.seq, received_nanos),
                book.exchange_ms,
            ) {
                feed.emit(CryptoRealtimeEvent::Quote(feed.generation, quote));
            }
        }
        BookSyncOutcome::Updated => {}
        BookSyncOutcome::BufferedAwaitingSnapshot | BookSyncOutcome::NeedsResync => {
            repairs.request((seg.kind, sym), feed.generation, Instant::now());
        }
    }
}

fn publish_depth(
    book: &LiveBook,
    inst: &CryptoInstrumentDemand,
    received_nanos: i64,
    feed: &mut DirectFeed<'_>,
) {
    feed.seq = feed.seq.saturating_add(1).max(1);
    if let Ok(snapshot) = book.sync.to_depth_snapshot(
        inst.book_event(feed.generation, feed.seq, received_nanos),
        book.exchange_ms,
    ) {
        feed.emit(CryptoRealtimeEvent::Depth(feed.generation, snapshot));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn make_demand_inst(wire: &str) -> CryptoInstrumentDemand {
        CryptoInstrumentDemand {
            instrument_id: format!("binance:usdm:{wire}"),
            provider_symbol: format!("usdm:{wire}"),
            entitlement_id: "binance.public".to_string(),
            price_scale: 8,
            quantity_scale: 8,
        }
    }

    fn multi_symbol_demand() -> CryptoDemand {
        let instruments = vec![
            make_demand_inst("BTCUSDT"),
            make_demand_inst("ETHUSDT"),
            make_demand_inst("SOLUSDT"),
        ];
        CryptoDemand {
            trades: instruments.clone(),
            quotes: instruments,
            ..Default::default()
        }
    }

    fn test_sink() -> aeris_market_runtime::plugin::ProviderEventSink {
        aeris_market_runtime::plugin::ProviderEventSink {
            epoch: aeris_market_runtime::engine::fence::EpochSequence::<
                aeris_market_runtime::engine::fence::ProviderTag,
            >::default()
            .next(),
        }
    }

    #[test]
    fn single_decode_routes_agg_trade_and_book_ticker_to_matching_symbol_only() {
        let mut seg = SegmentSocket::new(
            BinanceMarketKind::UsdmPerp,
            SegmentRole::FuturesPublic,
            BINANCE_FUTURES_PUBLIC_WS_URL,
        );
        let demand = multi_symbol_demand();
        let (tx, rx) = mpsc::sync_channel(16);
        let events = CryptoEventSender::new(tx, "binance");
        let sink = test_sink();
        let wake = ProviderCoordinatorWake::for_tests();
        let (requests, _work) = mpsc::sync_channel(1);
        let (_tx, replies) = mpsc::sync_channel(1);
        let mut repairs = DepthRepairs {
            requests,
            replies,
            recent: BTreeMap::new(),
            pending: false,
        };
        let stop = Arc::new(AtomicBool::new(false));
        let liquidation_ledger = LiquidationLedger::new();
        let mut feed = DirectFeed::new(sink, &events, &wake, &stop, 7);
        let mut dispatch = |frame: &str| {
            handle_binance_frame(
                &mut seg,
                frame,
                &demand,
                &mut repairs,
                &liquidation_ledger,
                &mut feed,
            );
            feed.trades.flush_now(sink, &events, &wake, 7);
            feed.seq
        };

        // Trade for SOLUSDT (3rd instrument) should bump seq once and emit one trade for SOLUSDT.
        let seq = dispatch(
            r#"{"stream":"solusdt@aggTrade","data":{"e":"aggTrade","E":1700000000100,"s":"SOLUSDT","a":42,"p":"150.25","q":"2.5","f":1,"l":1,"T":1700000000050,"m":false}}"#,
        );
        assert_eq!(seq, 1);
        match rx.try_recv().expect("trade event").value {
            CryptoRealtimeEvent::Trades(generation, trades) => {
                assert_eq!(generation, 7);
                assert_eq!(trades.len(), 1);
                assert_eq!(trades[0].metadata.instrument_id, "binance:usdm:SOLUSDT");
                assert_eq!(trades[0].metadata.source_sequence, 1);
            }
            _ => panic!("expected Trades event"),
        }

        // Unmatched symbol must not bump seq or emit.
        let seq = dispatch(
            r#"{"stream":"dogeusdt@aggTrade","data":{"e":"aggTrade","E":1700000000200,"s":"DOGEUSDT","a":99,"p":"0.20","q":"100","f":1,"l":1,"T":1700000000150,"m":true}}"#,
        );
        assert_eq!(seq, 1);
        assert!(rx.try_recv().is_err());

        // BookTicker for ETHUSDT (2nd instrument) should bump seq once and emit quote for ETHUSDT.
        let seq = dispatch(
            r#"{"stream":"ethusdt@bookTicker","data":{"e":"bookTicker","u":10,"s":"ETHUSDT","b":"3200.50","B":"1.5","a":"3200.60","A":"2.0","T":1700000000300,"E":1700000000301}}"#,
        );
        assert_eq!(seq, 2);
        match rx.try_recv().expect("quote event").value {
            CryptoRealtimeEvent::Quote(generation, quote) => {
                assert_eq!(generation, 7);
                assert_eq!(quote.metadata.instrument_id, "binance:usdm:ETHUSDT");
                assert_eq!(quote.metadata.source_sequence, 2);
            }
            _ => panic!("expected Quote event"),
        }
    }

    fn depth_frame(symbol: &str) -> String {
        format!(
            r#"{{"stream":"{symbol}@depth@100ms","data":{{"e":"depthUpdate","E":1700000000050,"s":"{symbol}","U":120,"u":130,"pu":119,"b":[["100","2"]],"a":[]}}}}"#
        )
    }

    fn reply_with_depth_image(results: &SyncSender<DepthReply>, request: DepthRequest) {
        let image = aeris_binance_market_adapter::decode_depth_snapshot(
            br#"{"lastUpdateId":125,"bids":[["100","1"]],"asks":[["101","1"]]}"#,
        )
        .expect("valid snapshot");
        results
            .try_send((request, Some(image)))
            .expect("return REST snapshot");
    }

    fn fake_depth_worker() -> (DepthRepairs, Receiver<DepthRequest>, SyncSender<DepthReply>) {
        let (requests, work) = mpsc::sync_channel(1);
        let (results, replies) = mpsc::sync_channel(1);
        (
            DepthRepairs {
                requests,
                replies,
                recent: BTreeMap::new(),
                pending: false,
            },
            work,
            results,
        )
    }

    #[test]
    fn stalled_depth_repair_does_not_block_quotes_or_repeat_on_reconnect() {
        let (mut repairs, work, results) = fake_depth_worker();
        let (tx, rx) = mpsc::sync_channel(16);
        let events = CryptoEventSender::new(tx, "binance");
        let sink = test_sink();
        let wake = ProviderCoordinatorWake::for_tests();
        let stop = Arc::new(AtomicBool::new(false));
        let mut trade_http = BinanceHttpClient::default();
        let ledger = LiquidationLedger::new();
        let mut sockets = BinanceSockets::new(&mut trade_http, &mut repairs, &ledger);
        let mut demand = multi_symbol_demand();
        demand.books = demand.quotes.clone();
        let dispatch = |sockets: &mut BinanceSockets<'_>, text: &str, feed: &mut DirectFeed<'_>| {
            handle_binance_frame(
                &mut sockets.futures_public,
                text,
                &demand,
                sockets.repairs,
                &ledger,
                feed,
            );
        };

        let btc = depth_frame("BTCUSDT");
        let before_request = Instant::now();
        let mut feed = DirectFeed::new(sink, &events, &wake, &stop, 7);
        dispatch(&mut sockets, &btc, &mut feed);
        let stalled = work.try_recv().expect("one BTC snapshot requested");
        for _ in 0..16 {
            dispatch(&mut sockets, &btc, &mut feed);
        }
        let quote = r#"{"stream":"ethusdt@bookTicker","data":{"e":"bookTicker","u":10,"s":"ETHUSDT","b":"100","B":"2","a":"101","A":"2","T":1700000000300,"E":1700000000301}}"#;
        dispatch(&mut sockets, quote, &mut feed);
        let event = rx.try_recv().expect("quote while REST stalled").value;
        assert!(matches!(event, CryptoRealtimeEvent::Quote(7, _)));
        assert!(work.try_recv().is_err());

        sockets.close();
        let mut feed = DirectFeed::new(sink, &events, &wake, &stop, 8);
        dispatch(&mut sockets, &btc, &mut feed);
        assert!(work.try_recv().is_err(), "no duplicate in-flight repair");
        reply_with_depth_image(&results, stalled);
        sockets.poll(&demand, &mut feed);
        assert!(rx.try_recv().is_err(), "old result cannot publish");
        let key = (BinanceMarketKind::UsdmPerp, "BTCUSDT".to_owned());
        sockets
            .repairs
            .request(key, 8, before_request + Duration::from_secs(1));
        assert!(work.try_recv().is_err(), "socket change preserves cooldown");

        dispatch(&mut sockets, &depth_frame("ETHUSDT"), &mut feed);
        reply_with_depth_image(&results, work.try_recv().expect("new active market repair"));
        sockets.poll(&demand, &mut feed);
        let event = rx.try_recv().expect("publish bridged depth").value;
        let CryptoRealtimeEvent::Depth(8, depth) = event else {
            panic!("expected current bridged depth");
        };
        assert_eq!(depth.metadata.instrument_id, "binance:usdm:ETHUSDT");
        assert_eq!(depth.bids[0].quantity, 200_000_000, "live bridge quantity");
    }
}
