//! Bybit V5 public market-provider registration, catalog worker, history fetcher,
//! and realtime dual-segment (Linear Perpetual + Spot) WebSocket worker.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{Receiver, RecvTimeoutError},
    },
    time::{Duration, Instant},
};

use aeris_bybit_market_adapter::{
    BYBIT_LINEAR_WS_URL, BYBIT_SPOT_WS_URL, BybitBookState, BybitCatalog, BybitHttpClient,
    BybitMarketKind, BybitWsEvent, build_ping, build_subscribe, build_unsubscribe,
    bybit_interval_for_period, decode_liquidations, decode_live_candle, decode_orderbook,
    decode_public_trades, parse_provider_symbol, parse_ws_frame,
};
use aeris_crypto_common::{CryptoError, CryptoResult, LiquidationLedger, TradeDedupRing};
use aeris_market_data::BarPeriod;
use aeris_market_runtime::engine::{
    MarketStream, ProviderCapabilities as EngineProviderCapabilities, StreamRequirements,
};
use aeris_market_runtime::{
    ProviderCatalogRejectionReason, ProviderCatalogSymbol, ProviderConnectionKind,
    ProviderDailyBarCadence, ProviderFeedLevel, ProviderPresentationDescriptor,
    plugin::{
        AlertDemandUpdate, CalendarBarStamp, CandleDemandPolicy, CatalogPublisher,
        CatalogSessionBinding, ConcurrencyLimits, DemandFlushPolicy, DepthCapabilities, LiveModel,
        ProviderCapabilities, ProviderCoordinatorWake, ProviderDescriptor, ProviderEventSink,
        ProviderHistoryCapabilities, ProviderRecoveryPolicy, ProviderRuntimeSpec, QuoteCapability,
        ReconnectPolicy, TradeDemandPolicy,
    },
};
use aeris_observability::diagnostic;
use aeris_platform_runtime::{MarketSocket, MarketSocketPoll};

use crate::crypto_runtime::{
    CATALOG_POLL_INTERVAL, CATALOG_REFRESH_INTERVAL, CONNECT_TIMEOUT, CryptoCandleBatcher,
    CryptoCatalogControl, CryptoCatalogEvent, CryptoDemand, CryptoEventSender, CryptoHistorySource,
    CryptoInstrumentDemand, CryptoRealtimeControl, CryptoRealtimeEvent, CryptoTradeBatcher,
    READ_TIMEOUT, SharedCryptoCatalogs, build_install_instrument, crypto_provider_spec, emit_data,
    emit_lifecycle, next_session_sink, now_unix_nanos, publish_catalog_event, reject_catalog,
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
    candle_requires_connected: true,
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
        CATALOG_WORKER_NAME,
        PROVIDER_WORKER_NAME,
        "Bybit live session is recovering",
        bybit_interval_for_period,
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

#[allow(clippy::too_many_lines)]
fn run_catalog(
    controls: &Receiver<CryptoCatalogControl>,
    events: &CatalogPublisher<CryptoCatalogEvent>,
    ws_generation: &Arc<AtomicU64>,
    stop: &Arc<AtomicBool>,
    shared_catalogs: &SharedCryptoCatalogs,
) {
    let mut catalog: Option<Arc<BybitCatalog>> = None;
    let mut fetched_at: Option<Instant> = None;
    let mut selection_generation: u64 = 0;
    let mut next_refresh = Instant::now();

    loop {
        if stop.load(Ordering::Acquire) {
            return;
        }
        let wait = if catalog.is_none() {
            CATALOG_POLL_INTERVAL
        } else {
            next_refresh
                .saturating_duration_since(Instant::now())
                .min(CATALOG_POLL_INTERVAL)
        };
        match controls.recv_timeout(wait) {
            Ok(CryptoCatalogControl::Search(search)) => {
                if catalog.is_none() {
                    match shared_catalogs.get_or_fetch_bybit(false) {
                        Ok(loaded) => {
                            catalog = Some(loaded);
                            fetched_at = Some(Instant::now());
                            next_refresh = Instant::now() + CATALOG_REFRESH_INTERVAL;
                        }
                        Err(_error) => {
                            if reject_catalog(
                                events,
                                search.consumer_id,
                                "bybit",
                                search.search_generation,
                                ProviderCatalogRejectionReason::SearchRejected,
                                false,
                                stop,
                            ) {
                                return;
                            }
                            continue;
                        }
                    }
                }
                if let Some(cat) = catalog.as_ref() {
                    let result = cat.search(
                        &search.query,
                        usize::try_from(search.maximum_results).unwrap_or(50),
                        search.consumer_id,
                        ws_generation.load(Ordering::Acquire).max(1),
                        search.search_generation,
                    );
                    if publish_catalog_event(
                        events,
                        CryptoCatalogEvent::SearchCompleted(result),
                        stop,
                    ) {
                        return;
                    }
                }
            }
            Ok(CryptoCatalogControl::Select(select)) => {
                if catalog.is_none() {
                    match shared_catalogs.get_or_fetch_bybit(false) {
                        Ok(loaded) => {
                            catalog = Some(loaded);
                            fetched_at = Some(Instant::now());
                            next_refresh = Instant::now() + CATALOG_REFRESH_INTERVAL;
                        }
                        Err(_error) => {
                            if reject_catalog(
                                events,
                                select.consumer_id,
                                "bybit",
                                select.selection_generation,
                                ProviderCatalogRejectionReason::InstrumentUnavailable,
                                true,
                                stop,
                            ) {
                                return;
                            }
                            continue;
                        }
                    }
                }
                let Some(item) = catalog.as_ref().and_then(|c| c.get(&select.symbol)) else {
                    if reject_catalog(
                        events,
                        select.consumer_id,
                        "bybit",
                        select.selection_generation,
                        ProviderCatalogRejectionReason::InstrumentUnavailable,
                        true,
                        stop,
                    ) {
                        return;
                    }
                    continue;
                };
                selection_generation = selection_generation.saturating_add(1).max(1);
                let install = build_install_instrument(
                    "bybit",
                    BYBIT_PUBLIC_ENTITLEMENT_ID,
                    ws_generation.load(Ordering::Acquire),
                    selection_generation,
                    item.instrument_id.clone(),
                    item.provider_symbol.clone(),
                    item.display_symbol.clone(),
                    item.kind.exchange_label().to_string(),
                    item.quantity_decimals,
                    item.tick_size_fixed,
                    item.kind == BybitMarketKind::Spot,
                    &item.quote_asset,
                );
                if publish_catalog_event(
                    events,
                    CryptoCatalogEvent::SelectionResolved {
                        consumer_id: select.consumer_id,
                        command_generation: select.selection_generation,
                        instrument: install,
                    },
                    stop,
                ) {
                    return;
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }

        if let Some(at) = fetched_at {
            next_refresh = next_refresh.max(at + CATALOG_REFRESH_INTERVAL);
        }
        if catalog.is_some() && Instant::now() >= next_refresh {
            match shared_catalogs.get_or_fetch_bybit(true) {
                Ok(loaded) => {
                    catalog = Some(loaded);
                    fetched_at = Some(Instant::now());
                    next_refresh = Instant::now() + CATALOG_REFRESH_INTERVAL;
                }
                Err(error) => {
                    next_refresh = Instant::now() + CATALOG_REFRESH_INTERVAL;
                    if publish_catalog_event(
                        events,
                        CryptoCatalogEvent::RefreshFailed {
                            detail: error.into_message(),
                        },
                        stop,
                    ) {
                        return;
                    }
                }
            }
        }
    }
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

#[allow(clippy::too_many_lines)]
fn run_realtime(
    controls: &Receiver<CryptoRealtimeControl>,
    events: &CryptoEventSender,
    stop: &Arc<AtomicBool>,
    ws_generation: &Arc<AtomicU64>,
    wake: &ProviderCoordinatorWake,
    liquidation_ledger: &LiquidationLedger,
) {
    let mut demand = CryptoDemand::default();

    let mut reconnect = None;

    loop {
        let Some(sink) = next_session_sink(controls, stop, &mut demand, &mut reconnect) else {
            return;
        };

        let generation = sink.epoch.get().get();
        ws_generation.store(generation, Ordering::Release);
        if !emit_lifecycle(
            sink,
            events,
            CryptoRealtimeEvent::Connecting(generation),
            wake,
            stop,
        ) {
            return;
        }

        let mut linear = BybitSegmentSocket::new(BybitMarketKind::Linear, BYBIT_LINEAR_WS_URL);
        let mut spot = BybitSegmentSocket::new(BybitMarketKind::Spot, BYBIT_SPOT_WS_URL);
        let mut seq: u64 = 0;
        let mut demand_dirty = true;
        let mut connected = false;
        let mut failed = false;
        let mut trade_batcher = CryptoTradeBatcher::new();
        let mut candle_batcher = CryptoCandleBatcher::new();

        'session: loop {
            if stop.load(Ordering::Acquire) {
                trade_batcher.clear();
                candle_batcher.clear();
                linear.close();
                spot.close();
                return;
            }
            while let Ok(ctrl) = controls.try_recv() {
                match ctrl {
                    CryptoRealtimeControl::Connect(next) => {
                        trade_batcher.clear();
                        candle_batcher.clear();
                        linear.close();
                        spot.close();
                        reconnect = Some(next);
                        break 'session;
                    }
                    CryptoRealtimeControl::Stop => {
                        trade_batcher.clear();
                        candle_batcher.clear();
                        linear.close();
                        spot.close();
                        break 'session;
                    }
                    CryptoRealtimeControl::Subscribe(next) => {
                        demand = next;
                        demand_dirty = true;
                    }
                }
            }

            if demand_dirty {
                let reconcile_ok = std::thread::scope(|scope| {
                    let lin = scope.spawn(|| linear.reconcile(&demand, stop));
                    let sp = scope.spawn(|| spot.reconcile(&demand, stop));
                    lin.join().is_ok_and(|res| res.is_ok())
                        && sp.join().is_ok_and(|res| res.is_ok())
                });
                if !reconcile_ok {
                    failed = true;
                    break 'session;
                }
                // Immediately publish already-synced books when a consumer opens
                // depth on a symbol whose `orderbook.200` stream was already live for quotes.
                let now_nanos = now_unix_nanos();
                let now_ms = now_nanos / 1_000_000;
                for seg in [&linear, &spot] {
                    for inst in &demand.books {
                        if let Ok(sym_ref) = parse_provider_symbol(&inst.provider_symbol)
                            && sym_ref.kind == seg.kind
                            && let Some(state) = seg.books.get(&sym_ref.wire_symbol)
                            && state.is_synced()
                        {
                            seq = seq.saturating_add(1).max(1);
                            if let Ok(snapshot) = state.to_depth_snapshot(
                                &inst.instrument_id,
                                &inst.entitlement_id,
                                generation,
                                seq,
                                now_ms,
                                now_nanos,
                            ) {
                                emit_data(
                                    sink,
                                    events,
                                    CryptoRealtimeEvent::Depth(generation, snapshot),
                                    wake,
                                );
                            }
                        }
                    }
                }
                demand_dirty = false;
                if !connected && (linear.socket.is_some() || spot.socket.is_some()) {
                    if !emit_lifecycle(
                        sink,
                        events,
                        CryptoRealtimeEvent::Connected(generation),
                        wake,
                        stop,
                    ) {
                        linear.close();
                        spot.close();
                        return;
                    }
                    connected = true;
                }
            }

            let mut any_socket = false;
            for seg in [&mut linear, &mut spot] {
                if seg.socket.is_none() {
                    continue;
                }
                any_socket = true;
                if seg.last_activity.elapsed() > SILENCE_TIMEOUT {
                    diagnostic!("Aeris bybit {:?} silent for >45s; reconnecting", seg.kind);
                    failed = true;
                    break 'session;
                }
                if seg.last_ping.elapsed() >= PING_INTERVAL {
                    if let Some(sock) = seg.socket.as_mut()
                        && let Err(err) = sock.send_text(&build_ping())
                    {
                        diagnostic!(
                            "Aeris bybit {:?} keepalive failed ({err}); reconnecting",
                            seg.kind
                        );
                        failed = true;
                        break 'session;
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
                        text_resync_topic = handle_bybit_frame(
                            seg,
                            text,
                            &demand,
                            liquidation_ledger,
                            &mut trade_batcher,
                            &mut candle_batcher,
                            sink,
                            events,
                            wake,
                            generation,
                            &mut seq,
                        );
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
                        failed = true;
                        break 'session;
                    }
                    seg.socket = Some(sock);
                    match read {
                        Ok(MarketSocketPoll::Text) => {}
                        Ok(MarketSocketPoll::Pong) => {
                            seg.last_activity = Instant::now();
                            emit_data(
                                sink,
                                events,
                                CryptoRealtimeEvent::Heartbeat(generation, None),
                                wake,
                            );
                        }
                        Err(err) if err.is_read_timeout() => break,
                        Err(err) => {
                            diagnostic!(
                                "Aeris bybit {:?} socket disconnected ({err}); reconnecting",
                                seg.kind
                            );
                            failed = true;
                            break 'session;
                        }
                    }
                }
            }

            trade_batcher.flush_due(sink, events, wake, generation);
            candle_batcher.flush(sink, events, wake, generation);

            if !any_socket {
                std::thread::sleep(Duration::from_millis(10));
            }
        }

        trade_batcher.clear();
        candle_batcher.clear();
        linear.close();
        spot.close();
        if failed {
            if !emit_lifecycle(
                sink,
                events,
                CryptoRealtimeEvent::Recovering(generation),
                wake,
                stop,
            ) {
                return;
            }
            if !emit_lifecycle(
                sink,
                events,
                CryptoRealtimeEvent::Disconnected(generation),
                wake,
                stop,
            ) {
                return;
            }
        }
    }
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn handle_bybit_frame(
    seg: &mut BybitSegmentSocket,
    text: &str,
    demand: &CryptoDemand,
    liquidation_ledger: &LiquidationLedger,
    trade_batcher: &mut CryptoTradeBatcher,
    candle_batcher: &mut CryptoCandleBatcher,
    sink: ProviderEventSink,
    events: &CryptoEventSender,
    wake: &ProviderCoordinatorWake,
    generation: u64,
    seq: &mut u64,
) -> Option<String> {
    let Ok(parsed) = parse_ws_frame(text) else {
        return None;
    };
    let received_nanos = now_unix_nanos();
    match parsed {
        BybitWsEvent::Pong => {
            emit_data(
                sink,
                events,
                CryptoRealtimeEvent::Heartbeat(generation, None),
                wake,
            );
        }
        BybitWsEvent::Trades { symbol, data } => {
            let inst = find_bybit_instrument(&demand.trades, seg.kind, &symbol)?;
            if let Ok(decoded) = decode_public_trades(
                &data,
                &inst.instrument_id,
                &inst.entitlement_id,
                generation,
                seq,
                received_nanos,
            ) {
                let ring = seg
                    .trade_dedup
                    .entry(symbol)
                    .or_insert_with(|| TradeDedupRing::new(4_096));
                trade_batcher.push_many(
                    decoded
                        .into_iter()
                        .filter_map(|(id, trade)| ring.insert(id).then_some(trade)),
                    sink,
                    events,
                    wake,
                    generation,
                );
            }
        }
        BybitWsEvent::Orderbook {
            symbol,
            msg_type,
            ts_ms,
            data,
        } => {
            let Ok(msg) = decode_orderbook(&data, &msg_type, ts_ms) else {
                return None;
            };
            let state = seg.books.entry(symbol.clone()).or_default();
            match state.apply(&msg) {
                Ok(true) => {
                    if let Some(inst) = find_bybit_instrument(&demand.books, seg.kind, &symbol) {
                        *seq = seq.saturating_add(1).max(1);
                        if let Ok(snapshot) = state.to_depth_snapshot(
                            &inst.instrument_id,
                            &inst.entitlement_id,
                            generation,
                            *seq,
                            ts_ms,
                            received_nanos,
                        ) {
                            emit_data(
                                sink,
                                events,
                                CryptoRealtimeEvent::Depth(generation, snapshot),
                                wake,
                            );
                        }
                    }
                    if let Some(inst) = find_bybit_instrument(&demand.quotes, seg.kind, &symbol) {
                        *seq = seq.saturating_add(1).max(1);
                        if let Some(quote) = state.to_top_of_book(
                            &inst.instrument_id,
                            &inst.entitlement_id,
                            generation,
                            *seq,
                            ts_ms,
                            received_nanos,
                        ) {
                            emit_data(
                                sink,
                                events,
                                CryptoRealtimeEvent::Quote(generation, quote),
                                wake,
                            );
                        }
                    }
                }
                Ok(false) => {}
                Err(_) => {
                    state.reset();
                    return Some(format!("orderbook.200.{symbol}"));
                }
            }
        }
        BybitWsEvent::Kline { symbol, data } => {
            if let Ok(candles) = decode_live_candle(&data) {
                let provider_symbol = format!("{}:{symbol}", seg.kind.category());
                for (interval, live) in candles {
                    candle_batcher.push(
                        (provider_symbol.clone(), interval, live.bar),
                        sink,
                        events,
                        wake,
                        generation,
                    );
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
