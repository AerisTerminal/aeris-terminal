//! OKX V5 public market-provider registration, catalog worker, history fetcher,
//! and realtime dual-socket (`public` for books/trades, `business` for candles) worker.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc, RwLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{Receiver, RecvTimeoutError},
    },
    time::{Duration, Instant},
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
use aeris_okx_market_adapter::{
    OKX_BUSINESS_WS_URL, OKX_PUBLIC_WS_URL, OkxBookApplyOutcome, OkxBookState, OkxCatalog,
    OkxHttpClient, OkxMarketKind, OkxWsEvent, build_ping, build_subscribe, build_unsubscribe,
    decode_books, decode_live_candle, decode_trades, decode_ws_liquidations,
    okx_interval_for_period, parse_provider_symbol, parse_ws_frame, period_for_okx_interval,
};
use aeris_platform_runtime::{MarketSocket, MarketSocketPoll};

use crate::crypto_runtime::{
    CATALOG_POLL_INTERVAL, CATALOG_REFRESH_INTERVAL, CONNECT_TIMEOUT, CryptoCandleBatcher,
    CryptoCatalogControl, CryptoCatalogEvent, CryptoDemand, CryptoEventSender, CryptoHistorySource,
    CryptoInstrumentDemand, CryptoRealtimeControl, CryptoRealtimeEvent, CryptoTradeBatcher,
    READ_TIMEOUT, SharedCryptoCatalogs, build_install_instrument, crypto_provider_spec, emit_data,
    emit_lifecycle, next_session_sink, now_unix_nanos, publish_catalog_event, reject_catalog,
};

pub(crate) const OKX_PUBLIC_ACCOUNT_ID: &str = "okx-public";
pub(crate) const OKX_PUBLIC_ENTITLEMENT_ID: &str = "okx-public";
const CATALOG_WORKER_NAME: &str = "aeris-okx-catalog";
const PROVIDER_WORKER_NAME: &str = "aeris-okx-provider";
const PING_INTERVAL: Duration = Duration::from_secs(20);
const SILENCE_TIMEOUT: Duration = Duration::from_secs(45);
const ONE_FIXED: i64 = 100_000_000;

pub(crate) const OKX_PRESENTATION: ProviderPresentationDescriptor =
    ProviderPresentationDescriptor {
        id: "okx",
        display_name: "OKX",
        chart_interval_labels: crate::resample::DERIVED_CRYPTO_INTERVAL_LABELS,
        daily_bars: ProviderDailyBarCadence::FixedDay,
        search_hint: "Search OKX perpetual swaps & spot",
        logo_key: "okx",
        broker_venue_id: None,
        attribution: None,
        catalog_symbol: ProviderCatalogSymbol::ProviderSymbol,
        selection_entitlement_id: OKX_PUBLIC_ENTITLEMENT_ID,
        catalog_refresh_on_startup: true,
        ready_label_suffix: "",
        feed_level: ProviderFeedLevel::PriceLevels,
        search_categories_available: false,
        market_screen_available: false,
        market_scan_available: false,
        trades_available: true,
        connection_kind: ProviderConnectionKind::Public,
    };

pub(crate) const OKX_DESCRIPTOR: ProviderDescriptor = ProviderDescriptor {
    id: "okx",
    presentation: &OKX_PRESENTATION,
    login_schema: None,
    capabilities: OKX_CAPABILITIES,
    demand_flush: DemandFlushPolicy::Dirty,
};

const OKX_CAPABILITIES: ProviderCapabilities = ProviderCapabilities {
    account_id: OKX_PUBLIC_ACCOUNT_ID,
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
        worker: "aeris-okx-history",
        supported_period: crate::bybit::bybit_supported_period,
    },
    recovery_policy: ProviderRecoveryPolicy::WorkerReconcilesDemand,
    alert_demand_update: AlertDemandUpdate::MarkDirty,
    live_model: LiveModel::ProviderCandles,
    calendar_bar_stamp: CalendarBarStamp::TradingDateMidnightUtc,
    overflow_recovery_detail: "Local market event queue overflow; repairing continuity",
    candle_requires_connected: true,
    candle_correction_detail: "OKX candle replacement requires covering history",
    candle_wire_interval: Some(okx_candle_interval),
    candle_demand_policy: CandleDemandPolicy::ReconcileAfterSelection,
    trade_demand_policy: TradeDemandPolicy::SessionManaged,
    instrument_missing_detail: "OKX instrument is not installed",
    catalog_session_binding: CatalogSessionBinding::CurrentSession,
    maximum_order_level_instruments: 0,
    recovers_silence: true,
};

pub(crate) fn provider_spec(
    realtime_enabled: bool,
    shared_catalogs: Arc<SharedCryptoCatalogs>,
    liquidation_ledger: Arc<LiquidationLedger>,
) -> ProviderRuntimeSpec {
    let ct_vals: Arc<RwLock<BTreeMap<String, i64>>> = Arc::new(RwLock::new(BTreeMap::new()));
    let ct_vals_cat = Arc::clone(&ct_vals);
    let ct_vals_rt = Arc::clone(&ct_vals);
    let ct_vals_liq = Arc::clone(&ct_vals);
    let liq_for_rt = Arc::clone(&liquidation_ledger);
    let liq_for_breakdown = Arc::clone(&liquidation_ledger);
    crypto_provider_spec(
        OKX_DESCRIPTOR,
        CryptoHistorySource::Okx(OkxHttpClient::default()),
        realtime_enabled,
        CATALOG_WORKER_NAME,
        PROVIDER_WORKER_NAME,
        "OKX live session is recovering",
        okx_interval_for_period,
        move |controls, events, ws_gen, stop| {
            run_catalog(
                controls,
                events,
                ws_gen,
                stop,
                &ct_vals_cat,
                &shared_catalogs,
            );
        },
        move |controls, events, stop, ws_gen, wake| {
            run_realtime(
                controls,
                events,
                stop,
                ws_gen,
                wake,
                &ct_vals_rt,
                &liq_for_rt,
            );
        },
    )
    .with_open_interest(Arc::new(
        aeris_okx_market_adapter::open_interest::fetch_open_interest,
    ))
    .with_liquidations(Arc::new(move |request, stop| {
        aeris_okx_market_adapter::liquidations::fetch_liquidations(
            &liquidation_ledger,
            &ct_vals_liq,
            request,
            stop,
        )
    }))
    .with_liquidation_breakdown(Arc::new(move |provider_symbol, period, max_points| {
        let Ok(sym_ref) = aeris_okx_market_adapter::parse_provider_symbol(provider_symbol) else {
            return Vec::new();
        };
        if sym_ref.kind != OkxMarketKind::Swap {
            return Vec::new();
        }
        let samples: Vec<aeris_provider_spi::LiquidationSample> = liq_for_breakdown
            .snapshot_buckets(&sym_ref.inst_id, period, max_points)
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
                venue_id: "okx",
                samples,
            }]
        }
    }))
}

fn okx_candle_interval(period: BarPeriod) -> Result<String, String> {
    okx_interval_for_period(period)
        .map(str::to_owned)
        .map_err(|_| "OKX history is unavailable for this interval".to_string())
}

fn update_ct_vals(ct_vals: &RwLock<BTreeMap<String, i64>>, catalog: &OkxCatalog) {
    if let Ok(mut guard) = ct_vals.write() {
        for item in catalog.instruments() {
            guard.insert(item.inst_id.clone(), item.ct_val_fixed);
        }
    }
}

#[allow(clippy::too_many_lines)]
fn run_catalog(
    controls: &Receiver<CryptoCatalogControl>,
    events: &CatalogPublisher<CryptoCatalogEvent>,
    ws_generation: &Arc<AtomicU64>,
    stop: &Arc<AtomicBool>,
    ct_vals: &RwLock<BTreeMap<String, i64>>,
    shared_catalogs: &SharedCryptoCatalogs,
) {
    let mut catalog: Option<Arc<OkxCatalog>> = None;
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
                    match shared_catalogs.get_or_fetch_okx(false) {
                        Ok(loaded) => {
                            update_ct_vals(ct_vals, &loaded);
                            catalog = Some(loaded);
                            fetched_at = Some(Instant::now());
                            next_refresh = Instant::now() + CATALOG_REFRESH_INTERVAL;
                        }
                        Err(_error) => {
                            if reject_catalog(
                                events,
                                search.consumer_id,
                                "okx",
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
                    match shared_catalogs.get_or_fetch_okx(false) {
                        Ok(loaded) => {
                            update_ct_vals(ct_vals, &loaded);
                            catalog = Some(loaded);
                            fetched_at = Some(Instant::now());
                            next_refresh = Instant::now() + CATALOG_REFRESH_INTERVAL;
                        }
                        Err(_error) => {
                            if reject_catalog(
                                events,
                                select.consumer_id,
                                "okx",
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
                        "okx",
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
                    "okx",
                    OKX_PUBLIC_ENTITLEMENT_ID,
                    ws_generation.load(Ordering::Acquire),
                    selection_generation,
                    item.instrument_id.clone(),
                    item.provider_symbol.clone(),
                    item.display_symbol.clone(),
                    item.kind.exchange_label().to_string(),
                    item.quantity_decimals,
                    item.tick_size_fixed,
                    item.kind == OkxMarketKind::Spot,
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
            match shared_catalogs.get_or_fetch_okx(true) {
                Ok(loaded) => {
                    update_ct_vals(ct_vals, &loaded);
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

struct OkxSocket {
    url: &'static str,
    socket: Option<MarketSocket>,
    active_args: BTreeSet<(String, String)>,
    last_activity: Instant,
    last_ping: Instant,
}

impl OkxSocket {
    fn new(url: &'static str) -> Self {
        let now = Instant::now();
        Self {
            url,
            socket: None,
            active_args: BTreeSet::new(),
            last_activity: now,
            last_ping: now,
        }
    }

    fn close(&mut self) {
        if let Some(mut sock) = self.socket.take() {
            sock.close();
        }
        self.active_args.clear();
    }

    fn reconcile(
        &mut self,
        desired: &BTreeSet<(String, String)>,
        stop: &Arc<AtomicBool>,
    ) -> CryptoResult<()> {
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
            self.active_args.clear();
        }
        let to_unsub: Vec<(String, String)> =
            self.active_args.difference(desired).cloned().collect();
        let to_sub: Vec<(String, String)> =
            desired.difference(&self.active_args).cloned().collect();
        if let Some(sock) = self.socket.as_mut() {
            if !to_unsub.is_empty() {
                sock.send_text(&build_unsubscribe(&to_unsub))
                    .map_err(|e| CryptoError::Transport(e.to_string()))?;
                for a in to_unsub {
                    self.active_args.remove(&a);
                }
            }
            if !to_sub.is_empty() {
                sock.send_text(&build_subscribe(&to_sub))
                    .map_err(|e| CryptoError::Transport(e.to_string()))?;
                for a in to_sub {
                    self.active_args.insert(a);
                }
            }
        }
        Ok(())
    }
}

fn find_okx_instrument<'a>(
    list: &'a [CryptoInstrumentDemand],
    inst_id: &str,
) -> Option<&'a CryptoInstrumentDemand> {
    list.iter().find(|item| {
        parse_provider_symbol(&item.provider_symbol).is_ok_and(|sym| sym.inst_id == inst_id)
    })
}

#[allow(clippy::too_many_lines)]
fn run_realtime(
    controls: &Receiver<CryptoRealtimeControl>,
    events: &CryptoEventSender,
    stop: &Arc<AtomicBool>,
    ws_generation: &Arc<AtomicU64>,
    wake: &ProviderCoordinatorWake,
    ct_vals: &RwLock<BTreeMap<String, i64>>,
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

        let mut public_ws = OkxSocket::new(OKX_PUBLIC_WS_URL);
        let mut business_ws = OkxSocket::new(OKX_BUSINESS_WS_URL);
        let mut books: BTreeMap<String, OkxBookState> = BTreeMap::new();
        let mut trade_dedup: BTreeMap<String, TradeDedupRing<String>> = BTreeMap::new();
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
                public_ws.close();
                business_ws.close();
                return;
            }
            while let Ok(ctrl) = controls.try_recv() {
                match ctrl {
                    CryptoRealtimeControl::Connect(next) => {
                        trade_batcher.clear();
                        candle_batcher.clear();
                        public_ws.close();
                        business_ws.close();
                        reconnect = Some(next);
                        break 'session;
                    }
                    CryptoRealtimeControl::Stop => {
                        trade_batcher.clear();
                        candle_batcher.clear();
                        public_ws.close();
                        business_ws.close();
                        break 'session;
                    }
                    CryptoRealtimeControl::Subscribe(next) => {
                        demand = next;
                        demand_dirty = true;
                    }
                }
            }

            if demand_dirty {
                let mut pub_args = BTreeSet::new();
                for t in &demand.trades {
                    if let Ok(sym) = parse_provider_symbol(&t.provider_symbol) {
                        pub_args.insert(("trades".to_string(), sym.inst_id));
                    }
                }
                for inst in demand.quotes.iter().chain(&demand.books) {
                    if let Ok(sym) = parse_provider_symbol(&inst.provider_symbol) {
                        pub_args.insert(("books".to_string(), sym.inst_id));
                    }
                }
                let swap_inst_ids: BTreeSet<String> = demand
                    .candles
                    .iter()
                    .map(|c| &c.instrument)
                    .chain(&demand.trades)
                    .chain(&demand.quotes)
                    .chain(&demand.books)
                    .filter_map(|inst| parse_provider_symbol(&inst.provider_symbol).ok())
                    .filter(|sym| sym.kind == OkxMarketKind::Swap)
                    .map(|sym| sym.inst_id)
                    .collect();
                if !swap_inst_ids.is_empty() {
                    pub_args.insert(("liquidation-orders".to_string(), "SWAP".to_string()));
                }
                let mut biz_args = BTreeSet::new();
                for c in &demand.candles {
                    if let Ok(sym) = parse_provider_symbol(&c.instrument.provider_symbol) {
                        biz_args.insert((format!("candle{}", c.interval), sym.inst_id));
                    }
                }
                let reconcile_ok = std::thread::scope(|scope| {
                    let pub_task = scope.spawn(|| public_ws.reconcile(&pub_args, stop));
                    let biz_task = scope.spawn(|| business_ws.reconcile(&biz_args, stop));
                    pub_task.join().is_ok_and(|res| res.is_ok())
                        && biz_task.join().is_ok_and(|res| res.is_ok())
                });
                if !reconcile_ok {
                    failed = true;
                    break 'session;
                }
                for inst_id in &swap_inst_ids {
                    let ct_scale = ct_vals
                        .read()
                        .ok()
                        .and_then(|m| m.get(inst_id).copied())
                        .map_or(1.0, aeris_okx_market_adapter::liquidations::ct_val_scale);
                    if let Ok(rest_events) =
                        aeris_okx_market_adapter::liquidations::fetch_swap_liquidations_rest(
                            inst_id, ct_scale, stop,
                        )
                    {
                        for ev in rest_events {
                            liquidation_ledger.record(inst_id, ev);
                        }
                    }
                }
                demand_dirty = false;
                if !connected && (public_ws.socket.is_some() || business_ws.socket.is_some()) {
                    if !emit_lifecycle(
                        sink,
                        events,
                        CryptoRealtimeEvent::Connected(generation),
                        wake,
                        stop,
                    ) {
                        public_ws.close();
                        business_ws.close();
                        return;
                    }
                    connected = true;
                }
            }

            let mut any_socket = false;
            for (is_public, ws) in [(true, &mut public_ws), (false, &mut business_ws)] {
                if ws.socket.is_none() {
                    continue;
                }
                any_socket = true;
                if ws.last_activity.elapsed() > SILENCE_TIMEOUT {
                    diagnostic!(
                        "Aeris okx {} silent for >45s; reconnecting",
                        if is_public { "public" } else { "business" }
                    );
                    failed = true;
                    break 'session;
                }
                if ws.last_ping.elapsed() >= PING_INTERVAL {
                    if let Some(sock) = ws.socket.as_mut()
                        && let Err(err) = sock.send_text(&build_ping())
                    {
                        diagnostic!(
                            "Aeris okx {} keepalive failed ({err}); reconnecting",
                            if is_public { "public" } else { "business" }
                        );
                        failed = true;
                        break 'session;
                    }
                    ws.last_ping = Instant::now();
                }
                let deadline = Instant::now() + READ_TIMEOUT;
                for _ in 0..32 {
                    let Some(mut sock) = ws.socket.take() else {
                        break;
                    };
                    let mut resync_inst: Option<String> = None;
                    let read = sock.read_event_with(deadline, |text| {
                        ws.last_activity = Instant::now();
                        resync_inst = handle_okx_frame(
                            is_public,
                            text,
                            &demand,
                            ct_vals,
                            liquidation_ledger,
                            &mut books,
                            &mut trade_dedup,
                            &mut trade_batcher,
                            &mut candle_batcher,
                            sink,
                            events,
                            wake,
                            generation,
                            &mut seq,
                        );
                    });
                    if let Some(inst_id) = resync_inst {
                        let arg = [("books".to_string(), inst_id)];
                        if sock.send_text(&build_unsubscribe(&arg)).is_err()
                            || sock.send_text(&build_subscribe(&arg)).is_err()
                        {
                            sock.close();
                            ws.close();
                            failed = true;
                            break 'session;
                        }
                    }
                    ws.socket = Some(sock);
                    match read {
                        Ok(MarketSocketPoll::Text) => {}
                        Ok(MarketSocketPoll::Pong) => {
                            ws.last_activity = Instant::now();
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
                                "Aeris okx {} socket disconnected ({err}); reconnecting",
                                if is_public { "public" } else { "business" }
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
        public_ws.close();
        business_ws.close();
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
fn handle_okx_frame(
    is_public: bool,
    text: &str,
    demand: &CryptoDemand,
    ct_vals: &RwLock<BTreeMap<String, i64>>,
    liquidation_ledger: &LiquidationLedger,
    books: &mut BTreeMap<String, OkxBookState>,
    trade_dedup: &mut BTreeMap<String, TradeDedupRing<String>>,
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
        OkxWsEvent::Pong => {
            emit_data(
                sink,
                events,
                CryptoRealtimeEvent::Heartbeat(generation, None),
                wake,
            );
        }
        OkxWsEvent::Trades { inst_id, data } if is_public => {
            let inst = find_okx_instrument(&demand.trades, &inst_id)?;
            let ct_val = ct_vals
                .read()
                .ok()
                .and_then(|map| map.get(&inst_id).copied())
                .unwrap_or(ONE_FIXED);
            if let Ok(decoded) = decode_trades(
                &data,
                &inst.instrument_id,
                &inst.entitlement_id,
                ct_val,
                generation,
                seq,
                received_nanos,
            ) {
                let ring = trade_dedup
                    .entry(inst_id)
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
        OkxWsEvent::Books {
            inst_id,
            action,
            data,
        } if is_public => {
            let ct_val = ct_vals
                .read()
                .ok()
                .and_then(|map| map.get(&inst_id).copied())
                .unwrap_or(ONE_FIXED);
            let Ok(messages) = decode_books(&data, &action, ct_val) else {
                return None;
            };
            let state = books.entry(inst_id.clone()).or_default();
            for msg in messages {
                match state.apply(&msg) {
                    OkxBookApplyOutcome::Updated => {
                        if let Some(inst) = find_okx_instrument(&demand.books, &inst_id) {
                            *seq = seq.saturating_add(1).max(1);
                            if let Ok(snapshot) = state.to_depth_snapshot(
                                &inst.instrument_id,
                                &inst.entitlement_id,
                                generation,
                                *seq,
                                msg.ts_ms,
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
                        if let Some(inst) = find_okx_instrument(&demand.quotes, &inst_id) {
                            *seq = seq.saturating_add(1).max(1);
                            if let Some(quote) = state.to_top_of_book(
                                &inst.instrument_id,
                                &inst.entitlement_id,
                                generation,
                                *seq,
                                msg.ts_ms,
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
                    OkxBookApplyOutcome::NoChange => {}
                    OkxBookApplyOutcome::NeedsResync => {
                        return Some(inst_id);
                    }
                }
            }
        }
        OkxWsEvent::Candle {
            inst_id,
            interval,
            data,
        } if !is_public => {
            let period = period_for_okx_interval(&interval)?;
            let kind = if inst_id.ends_with("-SWAP") {
                OkxMarketKind::Swap
            } else {
                OkxMarketKind::Spot
            };
            let provider_symbol = format!("{}:{inst_id}", kind.prefix());
            if let Ok(candles) = decode_live_candle(&data, kind, period) {
                for live in candles {
                    candle_batcher.push(
                        (provider_symbol.clone(), interval.clone(), live.bar),
                        sink,
                        events,
                        wake,
                        generation,
                    );
                }
            }
        }
        OkxWsEvent::Liquidations { data } if is_public => {
            if let Ok(decoded) = decode_ws_liquidations(&data, &|inst_id| {
                ct_vals
                    .read()
                    .ok()
                    .and_then(|map| map.get(inst_id).copied())
                    .map_or(1.0, aeris_okx_market_adapter::liquidations::ct_val_scale)
            }) {
                for (inst_id, event) in decoded {
                    liquidation_ledger.record(&inst_id, event);
                }
            }
        }
        _ => {}
    }
    None
}
