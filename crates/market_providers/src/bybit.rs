//! Bybit V5 public market-provider registration, catalog worker, history fetcher,
//! and realtime dual-segment (Linear Perpetual + Spot) WebSocket worker.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::Receiver,
    },
    time::Duration,
};
use web_time::Instant;

use aeris_bybit_market_adapter::{
    BYBIT_LINEAR_WS_URL, BYBIT_SPOT_WS_URL, BybitBookState, BybitHttpClient, BybitMarketKind,
    BybitWsEvent, build_ping, build_subscribe, build_unsubscribe, bybit_interval_for_period,
    decode_liquidations, decode_live_candle, decode_orderbook, decode_public_trades,
    parse_provider_symbol, parse_ws_frame,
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

pub(crate) const BYBIT_PUBLIC_ACCOUNT_ID: &str = "bybit-public";
pub(crate) const BYBIT_PUBLIC_ENTITLEMENT_ID: &str = "bybit-public";
const CATALOG_WORKER_NAME: &str = "aeris-bybit-catalog";
const PROVIDER_WORKER_NAME: &str = "aeris-bybit-provider";
const PING_INTERVAL: Duration = Duration::from_secs(20);
const SILENCE_TIMEOUT: Duration = Duration::from_secs(45);

pub(crate) const BYBIT_PRESENTATION: ProviderPresentationDescriptor =
    ProviderPresentationDescriptor {
        id: "bybit",
        display_name: "Bybit",
        chart_interval_labels: crate::resample::DERIVED_CRYPTO_INTERVAL_LABELS,
        daily_bars: ProviderDailyBarCadence::FixedDay,
        search_hint: "Search Bybit perpetuals & spot",
        logo_key: "bybit",
        broker_venue_id: None,
        attribution: None,
        catalog_symbol: ProviderCatalogSymbol::ProviderSymbol,
        selection_entitlement_id: BYBIT_PUBLIC_ENTITLEMENT_ID,
        catalog_refresh_on_startup: true,
        ready_label_suffix: "",
        feed_level: ProviderFeedLevel::PriceLevels,
        search_categories_available: false,
        market_screen_available: false,
        market_scan_available: false,
        trades_available: true,
        connection_kind: ProviderConnectionKind::Public,
    };

pub(crate) const BYBIT_DESCRIPTOR: ProviderDescriptor = ProviderDescriptor {
    id: "bybit",
    presentation: &BYBIT_PRESENTATION,
    login_schema: None,
    capabilities: BYBIT_CAPABILITIES,
    demand_flush: DemandFlushPolicy::Dirty,
};

const BYBIT_CAPABILITIES: ProviderCapabilities = ProviderCapabilities {
    account_id: BYBIT_PUBLIC_ACCOUNT_ID,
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
        worker: "aeris-bybit-history",
        supported_period: bybit_supported_period,
    },
    recovery_policy: ProviderRecoveryPolicy::WorkerReconcilesDemand,
    alert_demand_update: AlertDemandUpdate::MarkDirty,
    live_model: LiveModel::ProviderCandles,
    calendar_bar_stamp: CalendarBarStamp::TradingDateMidnightUtc,
    overflow_recovery_detail: "Local market event queue overflow; repairing continuity",
    candle_admission: CandleAdmission::Connected,
    candle_correction_detail: "Bybit candle replacement requires covering history",
    candle_wire_interval: Some(bybit_candle_interval),
    candle_demand_policy: CandleDemandPolicy::ReconcileAfterSelection,
    trade_demand_policy: TradeDemandPolicy::SessionManaged,
    instrument_missing_detail: "Bybit instrument is not installed",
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
        BYBIT_DESCRIPTOR,
        CryptoHistorySource::Bybit(BybitHttpClient::default()),
        realtime_enabled,
        CryptoWorkerConfig {
            catalog_worker_name: CATALOG_WORKER_NAME,
            realtime_worker_name: PROVIDER_WORKER_NAME,
            recovering_detail: "Bybit live session is recovering",
            interval_for_period: bybit_interval_for_period,
        },
        move |controls, events, ws_gen, stop| {
            run_catalog(controls, events, ws_gen, stop, &shared_catalogs);
        },
        move |controls, events, stop, ws_gen, wake| {
            run_realtime(controls, events, stop, ws_gen, wake, &liq_for_rt);
        },
    )
    .with_open_interest(Arc::new(
        aeris_bybit_market_adapter::open_interest::fetch_open_interest,
    ))
    .with_liquidations(Arc::new(move |request, stop| {
        aeris_bybit_market_adapter::liquidations::fetch_liquidations(
            &liquidation_ledger,
            request,
            stop,
        )
    }))
    .with_liquidation_breakdown(Arc::new(move |provider_symbol, period, max_points| {
        let Ok(sym_ref) = aeris_bybit_market_adapter::parse_provider_symbol(provider_symbol) else {
            return Vec::new();
        };
        if sym_ref.kind != BybitMarketKind::Linear {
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
                venue_id: "bybit",
                samples,
            }]
        }
    }))
}

fn bybit_candle_interval(period: BarPeriod) -> Result<String, String> {
    bybit_interval_for_period(period)
        .map(str::to_owned)
        .map_err(|_| "Bybit history is unavailable for this interval".to_string())
}

pub(crate) const BYBIT_NATIVE_SECONDS: &[u32] = &[
    60, 180, 300, 900, 1_800, 3_600, 7_200, 14_400, 21_600, 43_200, 86_400,
];

pub(crate) fn bybit_supported_period(period: BarPeriod) -> Result<(), String> {
    if bybit_interval_for_period(period).is_ok() {
        return Ok(());
    }
    crate::resample::supports_or_derives(period, BYBIT_NATIVE_SECONDS)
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
        provider: "bybit",
    }
    .run(
        |refresh| {
            let loaded = shared_catalogs.get_or_fetch_bybit(refresh)?;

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
                    is_spot: item.kind == BybitMarketKind::Spot,
                    quote_asset: &item.quote_asset,
                }
                .install(
                    "bybit",
                    BYBIT_PUBLIC_ENTITLEMENT_ID,
                    ws_generation.load(Ordering::Acquire),
                    selection_generation,
                ),
            )
        },
    );
}

struct BybitSegmentSocket {
    kind: BybitMarketKind,
    url: &'static str,
    socket: Option<MarketSocket>,
    active_topics: BTreeSet<String>,
    last_activity: Instant,
    last_ping: Instant,
    books: BTreeMap<String, BybitBookState>,
    trade_dedup: BTreeMap<String, TradeDedupRing<String>>,
}

impl BybitSegmentSocket {
    fn new(kind: BybitMarketKind, url: &'static str) -> Self {
        let now = Instant::now();
        Self {
            kind,
            url,
            socket: None,
            active_topics: BTreeSet::new(),
            last_activity: now,
            last_ping: now,
            books: BTreeMap::new(),
            trade_dedup: BTreeMap::new(),
        }
    }

    fn close(&mut self) {
        if let Some(mut sock) = self.socket.take() {
            sock.close();
        }
        self.active_topics.clear();
        self.books.clear();
        self.trade_dedup.clear();
    }

    fn desired_topics(&self, demand: &CryptoDemand) -> BTreeSet<String> {
        let mut topics = BTreeSet::new();
        for c in &demand.candles {
            if let Ok(sym) = parse_provider_symbol(&c.instrument.provider_symbol)
                && sym.kind == self.kind
            {
                topics.insert(format!("kline.{}.{}", c.interval, sym.wire_symbol));
            }
        }
        for t in &demand.trades {
            if let Ok(sym) = parse_provider_symbol(&t.provider_symbol)
                && sym.kind == self.kind
            {
                topics.insert(format!("publicTrade.{}", sym.wire_symbol));
            }
        }
        for inst in demand.quotes.iter().chain(&demand.books) {
            if let Ok(sym) = parse_provider_symbol(&inst.provider_symbol)
                && sym.kind == self.kind
            {
                topics.insert(format!("orderbook.200.{}", sym.wire_symbol));
            }
        }
        if self.kind == BybitMarketKind::Linear {
            for inst in demand
                .candles
                .iter()
                .map(|c| &c.instrument)
                .chain(&demand.trades)
                .chain(&demand.quotes)
                .chain(&demand.books)
            {
                if let Ok(sym) = parse_provider_symbol(&inst.provider_symbol)
                    && sym.kind == BybitMarketKind::Linear
                {
                    topics.insert(format!("allLiquidation.{}", sym.wire_symbol));
                }
            }
        }
        topics
    }

    fn reconcile(&mut self, demand: &CryptoDemand, stop: &Arc<AtomicBool>) -> CryptoResult<()> {
        let desired = self.desired_topics(demand);
        if desired.is_empty() {
            self.close();
            return Ok(());
        }
        if self.socket.is_none() {
            let (sock, _) = MarketSocket::connect(self.url, CONNECT_TIMEOUT, stop)
                .map_err(|e| CryptoError::Transport(e.to_string()))?;
            self.socket = Some(sock);
            self.last_activity = Instant::now();
            self.last_ping = Instant::now();
            self.active_topics.clear();
        }
        let to_unsub: Vec<String> = self.active_topics.difference(&desired).cloned().collect();
        let to_sub: Vec<String> = desired.difference(&self.active_topics).cloned().collect();

        if let Some(sock) = self.socket.as_mut() {
            for chunk in to_unsub.chunks(10) {
                sock.send_text(&build_unsubscribe(chunk))
                    .map_err(|e| CryptoError::Transport(e.to_string()))?;
            }
            for t in to_unsub {
                self.active_topics.remove(&t);
            }
            for chunk in to_sub.chunks(10) {
                sock.send_text(&build_subscribe(chunk))
                    .map_err(|e| CryptoError::Transport(e.to_string()))?;
            }
            for t in to_sub {
                self.active_topics.insert(t);
            }
        }
        Ok(())
    }
}

fn find_bybit_instrument<'a>(
    list: &'a [CryptoInstrumentDemand],
    kind: BybitMarketKind,
    wire_symbol: &str,
) -> Option<&'a CryptoInstrumentDemand> {
    let expected = format!("{}:{wire_symbol}", kind.category());
    list.iter().find(|item| item.provider_symbol == expected)
}

fn run_realtime(
    controls: &Receiver<CryptoRealtimeControl>,
    events: &CryptoEventSender,
    stop: &Arc<AtomicBool>,
    ws_generation: &Arc<AtomicU64>,
    wake: &ProviderCoordinatorWake,
    liquidation_ledger: &LiquidationLedger,
) {
    run_direct(
        controls,
        events,
        stop,
        ws_generation,
        wake,
        |feed, demand| {
            let linear = BybitSegmentSocket::new(BybitMarketKind::Linear, BYBIT_LINEAR_WS_URL);
            let spot = BybitSegmentSocket::new(BybitMarketKind::Spot, BYBIT_SPOT_WS_URL);
            feed.drive(
                controls,
                demand,
                BybitSockets {
                    linear,
                    spot,
                    liquidation_ledger,
                },
            )
        },
    );
}
struct BybitSockets<'a> {
    linear: BybitSegmentSocket,
    spot: BybitSegmentSocket,
    liquidation_ledger: &'a LiquidationLedger,
}
impl DirectSockets for BybitSockets<'_> {
    fn close(&mut self) {
        self.linear.close();
        self.spot.close();
    }
    fn reconcile(&mut self, demand: &CryptoDemand, feed: &mut DirectFeed<'_>) -> SocketStatus {
        let Self { linear, spot, .. } = self;
        let stop = feed.stop;
        let reconcile_ok = std::thread::scope(|scope| {
            let lin = scope.spawn(|| linear.reconcile(demand, stop));
            let sp = scope.spawn(|| spot.reconcile(demand, stop));
            lin.join().is_ok_and(|res| res.is_ok()) && sp.join().is_ok_and(|res| res.is_ok())
        });
        if !reconcile_ok {
            return SocketStatus::Failed;
        }
        // Immediately publish already-synced books when a consumer opens
        // depth on a symbol whose `orderbook.200` stream was already live for quotes.
        let now_nanos = now_unix_nanos();
        let now_ms = now_nanos / 1_000_000;
        for seg in [&*linear, &*spot] {
            for inst in &demand.books {
                if let Ok(sym_ref) = parse_provider_symbol(&inst.provider_symbol)
                    && sym_ref.kind == seg.kind
                    && let Some(state) = seg.books.get(&sym_ref.wire_symbol)
                    && state.is_synced()
                {
                    feed.seq = feed.seq.saturating_add(1).max(1);
                    if let Ok(snapshot) = state.to_depth_snapshot(
                        inst.book_event(feed.generation, feed.seq, now_nanos),
                        now_ms,
                    ) {
                        feed.emit(CryptoRealtimeEvent::Depth(feed.generation, snapshot));
                    }
                }
            }
        }
        if linear.socket.is_some() || spot.socket.is_some() {
            SocketStatus::Active
        } else {
            SocketStatus::Idle
        }
    }
    fn poll(&mut self, demand: &CryptoDemand, feed: &mut DirectFeed<'_>) -> SocketStatus {
        let mut status = SocketStatus::Idle;
        for seg in [&mut self.linear, &mut self.spot] {
            if seg.socket.is_none() {
                continue;
            }
            status = SocketStatus::Active;
            if !poll_segment(seg, demand, self.liquidation_ledger, feed) {
                return SocketStatus::Failed;
            }
        }
        status
    }
}
fn poll_segment(
    seg: &mut BybitSegmentSocket,
    demand: &CryptoDemand,
    liquidation_ledger: &LiquidationLedger,
    feed: &mut DirectFeed<'_>,
) -> bool {
    if seg.last_activity.elapsed() > SILENCE_TIMEOUT {
        diagnostic!("Aeris bybit {:?} silent for >45s; reconnecting", seg.kind);
        return false;
    }
    if seg.last_ping.elapsed() >= PING_INTERVAL {
        if let Some(sock) = seg.socket.as_mut()
            && let Err(err) = sock.send_text(&build_ping())
        {
            diagnostic!(
                "Aeris bybit {:?} keepalive failed ({err}); reconnecting",
                seg.kind
            );
            return false;
        }
        seg.last_ping = Instant::now();
    }
    let deadline = Instant::now() + READ_TIMEOUT;
    for _ in 0..32 {
        let Some(mut sock) = seg.socket.take() else {
            break;
        };
        let mut text_resync_topic: Option<String> = None;
        let read = sock.read_event_with(deadline, |text| {
            seg.last_activity = Instant::now();
            text_resync_topic = handle_bybit_frame(seg, text, demand, liquidation_ledger, feed);
        });
        if let Some(topic) = text_resync_topic
            && (sock
                .send_text(&build_unsubscribe(std::slice::from_ref(&topic)))
                .is_err()
                || sock
                    .send_text(&build_subscribe(std::slice::from_ref(&topic)))
                    .is_err())
        {
            sock.close();
            seg.close();
            return false;
        }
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
                    "Aeris bybit {:?} socket disconnected ({err}); reconnecting",
                    seg.kind
                );
                return false;
            }
        }
    }
    true
}
fn handle_bybit_frame(
    seg: &mut BybitSegmentSocket,
    text: &str,
    demand: &CryptoDemand,
    liquidation_ledger: &LiquidationLedger,
    feed: &mut DirectFeed<'_>,
) -> Option<String> {
    let Ok(parsed) = parse_ws_frame(text) else {
        return None;
    };
    let received_nanos = now_unix_nanos();
    match parsed {
        BybitWsEvent::Pong => {
            feed.emit(CryptoRealtimeEvent::Heartbeat(feed.generation, None));
        }
        BybitWsEvent::Trades { symbol, data } => {
            let inst = find_bybit_instrument(&demand.trades, seg.kind, &symbol)?;
            if let Ok(decoded) = decode_public_trades(
                &data,
                &inst.instrument_id,
                &inst.entitlement_id,
                feed.generation,
                &mut feed.seq,
                received_nanos,
            ) {
                let ring = seg
                    .trade_dedup
                    .entry(symbol)
                    .or_insert_with(|| TradeDedupRing::new(4_096));
                feed.trades.push_many(
                    decoded
                        .into_iter()
                        .filter_map(|(id, trade)| ring.insert(id).then_some(trade)),
                    feed.sink,
                    feed.events,
                    feed.wake,
                    feed.generation,
                );
            }
        }
        BybitWsEvent::Orderbook {
            symbol,
            msg_type,
            ts_ms,
            data,
        } => {
            let msg = decode_orderbook(&data, &msg_type, ts_ms).ok()?;
            return apply_book(seg, &symbol, &msg, demand, (ts_ms, received_nanos), feed);
        }
        BybitWsEvent::Kline { symbol, data } => {
            if let Ok(candles) = decode_live_candle(&data) {
                let provider_symbol = format!("{}:{symbol}", seg.kind.category());
                for (interval, live) in candles {
                    feed.candles
                        .push((provider_symbol.clone(), interval, live.bar));
                }
            }
        }
        BybitWsEvent::Liquidations { symbol, data } => {
            if let Ok(events) = decode_liquidations(&data) {
                for event in events {
                    liquidation_ledger.record(&symbol, event);
                }
            }
        }
        BybitWsEvent::Ack | BybitWsEvent::Ignored => {}
    }
    None
}
fn apply_book(
    seg: &mut BybitSegmentSocket,
    symbol: &str,
    msg: &aeris_bybit_market_adapter::book::BybitBookMessage,
    demand: &CryptoDemand,
    (ts_ms, received_nanos): (i64, i64),
    feed: &mut DirectFeed<'_>,
) -> Option<String> {
    let state = seg.books.entry(symbol.to_owned()).or_default();
    match state.apply(msg) {
        Ok(true) => {
            if let Some(inst) = find_bybit_instrument(&demand.books, seg.kind, symbol) {
                feed.seq = feed.seq.saturating_add(1).max(1);
                if let Ok(snapshot) = state.to_depth_snapshot(
                    inst.book_event(feed.generation, feed.seq, received_nanos),
                    ts_ms,
                ) {
                    feed.emit(CryptoRealtimeEvent::Depth(feed.generation, snapshot));
                }
            }
            if let Some(inst) = find_bybit_instrument(&demand.quotes, seg.kind, symbol) {
                feed.seq = feed.seq.saturating_add(1).max(1);
                if let Some(quote) = state.to_top_of_book(
                    inst.book_event(feed.generation, feed.seq, received_nanos),
                    ts_ms,
                ) {
                    feed.emit(CryptoRealtimeEvent::Quote(feed.generation, quote));
                }
            }
        }
        Ok(false) => {}
        Err(_) => {
            state.reset();
            return Some(format!("orderbook.200.{symbol}"));
        }
    }
    None
}
