//! OKX V5 public market-provider registration, catalog worker, history fetcher,
//! and realtime dual-socket (`public` for books/trades, `business` for candles) worker.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc, RwLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::Receiver,
    },
    time::Duration,
};
use web_time::Instant;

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
        ProviderCapabilities, ProviderDescriptor, ProviderHistoryCapabilities,
        ProviderRecoveryPolicy, ProviderRuntimeSpec, QuoteCapability, ReconnectPolicy,
        TradeDemandPolicy,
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
    CONNECT_TIMEOUT, CatalogWorker, CryptoCatalogControl, CryptoCatalogEvent, CryptoDemand,
    CryptoHistorySource, CryptoInstrument, CryptoInstrumentDemand, CryptoRealtimeEvent,
    CryptoWorkerConfig, DirectFeed, DirectSockets, READ_TIMEOUT, SharedCryptoCatalogs,
    SocketStatus, crypto_provider_spec, now_unix_nanos, run_direct,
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
    candle_admission: CandleAdmission::Connected,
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
        CryptoWorkerConfig {
            catalog_worker_name: CATALOG_WORKER_NAME,
            realtime_worker_name: PROVIDER_WORKER_NAME,
            recovering_detail: "OKX live session is recovering",
            interval_for_period: okx_interval_for_period,
        },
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
            run_direct(controls, events, stop, ws_gen, wake, |feed, demand| {
                feed.drive(controls, demand, OkxSession::new(&ct_vals_rt, &liq_for_rt))
            });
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
        liquidation_breakdown(&liq_for_breakdown, provider_symbol, period, max_points)
    }))
}
fn liquidation_breakdown(
    liq_for_breakdown: &LiquidationLedger,
    provider_symbol: &str,
    period: BarPeriod,
    max_points: usize,
) -> Vec<aeris_provider_spi::VenueLiquidationSeries> {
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

fn run_catalog(
    controls: &Receiver<CryptoCatalogControl>,
    events: &CatalogPublisher<CryptoCatalogEvent>,
    ws_generation: &Arc<AtomicU64>,
    stop: &Arc<AtomicBool>,
    ct_vals: &RwLock<BTreeMap<String, i64>>,
    shared_catalogs: &SharedCryptoCatalogs,
) {
    CatalogWorker {
        controls,
        events,
        ws_generation,
        stop,
        provider: "okx",
    }
    .run(
        |refresh| {
            let loaded = shared_catalogs.get_or_fetch_okx(refresh)?;
            update_ct_vals(ct_vals, &loaded);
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
                    is_spot: item.kind == OkxMarketKind::Spot,
                    quote_asset: &item.quote_asset,
                }
                .install(
                    "okx",
                    OKX_PUBLIC_ENTITLEMENT_ID,
                    ws_generation.load(Ordering::Acquire),
                    selection_generation,
                ),
            )
        },
    );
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

struct OkxSession<'a> {
    public_ws: OkxSocket,
    business_ws: OkxSocket,
    market: OkxMarket<'a>,
}
struct OkxMarket<'a> {
    ct_vals: &'a RwLock<BTreeMap<String, i64>>,
    liquidation_ledger: &'a LiquidationLedger,
    books: BTreeMap<String, OkxBookState>,
    trade_dedup: BTreeMap<String, TradeDedupRing<String>>,
}
impl<'a> OkxSession<'a> {
    fn new(
        ct_vals: &'a RwLock<BTreeMap<String, i64>>,
        liquidation_ledger: &'a LiquidationLedger,
    ) -> Self {
        Self {
            public_ws: OkxSocket::new(OKX_PUBLIC_WS_URL),
            business_ws: OkxSocket::new(OKX_BUSINESS_WS_URL),
            market: OkxMarket {
                ct_vals,
                liquidation_ledger,
                books: BTreeMap::new(),
                trade_dedup: BTreeMap::new(),
            },
        }
    }
}
impl DirectSockets for OkxSession<'_> {
    fn close(&mut self) {
        self.public_ws.close();
        self.business_ws.close();
    }
    fn reconcile(&mut self, demand: &CryptoDemand, feed: &mut DirectFeed<'_>) -> SocketStatus {
        let Self {
            public_ws,
            business_ws,
            market,
        } = self;
        let stop = feed.stop;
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
            return SocketStatus::Failed;
        }
        market.backfill(&swap_inst_ids, stop);
        if public_ws.socket.is_some() || business_ws.socket.is_some() {
            SocketStatus::Active
        } else {
            SocketStatus::Idle
        }
    }
    fn poll(&mut self, demand: &CryptoDemand, feed: &mut DirectFeed<'_>) -> SocketStatus {
        let mut status = SocketStatus::Idle;
        for (is_public, ws) in [(true, &mut self.public_ws), (false, &mut self.business_ws)] {
            if ws.socket.is_none() {
                continue;
            }
            status = SocketStatus::Active;
            if !self.market.read_frames(ws, is_public, demand, feed) {
                return SocketStatus::Failed;
            }
        }
        status
    }
}
impl OkxMarket<'_> {
    fn backfill(&self, swap_inst_ids: &BTreeSet<String>, stop: &Arc<AtomicBool>) {
        for inst_id in swap_inst_ids {
            let ct_scale = self
                .ct_vals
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
                    self.liquidation_ledger.record(inst_id, ev);
                }
            }
        }
    }
    fn read_frames(
        &mut self,
        ws: &mut OkxSocket,
        is_public: bool,
        demand: &CryptoDemand,
        feed: &mut DirectFeed<'_>,
    ) -> bool {
        if ws.last_activity.elapsed() > SILENCE_TIMEOUT {
            diagnostic!(
                "Aeris okx {} silent for >45s; reconnecting",
                if is_public { "public" } else { "business" }
            );
            return false;
        }
        if ws.last_ping.elapsed() >= PING_INTERVAL {
            if let Some(sock) = ws.socket.as_mut()
                && let Err(err) = sock.send_text(&build_ping())
            {
                diagnostic!(
                    "Aeris okx {} keepalive failed ({err}); reconnecting",
                    if is_public { "public" } else { "business" }
                );
                return false;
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
                resync_inst = self.handle_frame(is_public, text, demand, feed);
            });
            if let Some(inst_id) = resync_inst {
                let arg = [("books".to_string(), inst_id)];
                if sock.send_text(&build_unsubscribe(&arg)).is_err()
                    || sock.send_text(&build_subscribe(&arg)).is_err()
                {
                    sock.close();
                    ws.close();
                    return false;
                }
            }
            ws.socket = Some(sock);
            match read {
                Ok(MarketSocketPoll::Text) => {}
                Ok(MarketSocketPoll::Pong) => {
                    ws.last_activity = Instant::now();
                    feed.emit(CryptoRealtimeEvent::Heartbeat(feed.generation, None));
                }
                Err(err) if err.is_read_timeout() => break,
                Err(err) => {
                    diagnostic!(
                        "Aeris okx {} socket disconnected ({err}); reconnecting",
                        if is_public { "public" } else { "business" }
                    );
                    return false;
                }
            }
        }
        true
    }
    fn handle_frame(
        &mut self,
        is_public: bool,
        text: &str,
        demand: &CryptoDemand,
        feed: &mut DirectFeed<'_>,
    ) -> Option<String> {
        let Ok(parsed) = parse_ws_frame(text) else {
            return None;
        };
        let received_nanos = now_unix_nanos();
        match parsed {
            OkxWsEvent::Pong => {
                feed.emit(CryptoRealtimeEvent::Heartbeat(feed.generation, None));
            }
            OkxWsEvent::Trades { inst_id, data } if is_public => {
                self.trade(inst_id, &data, demand, feed, received_nanos);
            }
            OkxWsEvent::Books {
                inst_id,
                action,
                data,
            } if is_public => {
                let messages = decode_books(&data, &action, self.contract_value(&inst_id)).ok()?;
                return self.apply_books(inst_id, messages, demand, feed, received_nanos);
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
                        feed.candles
                            .push((provider_symbol.clone(), interval.clone(), live.bar));
                    }
                }
            }
            OkxWsEvent::Liquidations { data } if is_public => {
                if let Ok(decoded) = decode_ws_liquidations(&data, &|inst_id| {
                    self.ct_vals
                        .read()
                        .ok()
                        .and_then(|map| map.get(inst_id).copied())
                        .map_or(1.0, aeris_okx_market_adapter::liquidations::ct_val_scale)
                }) {
                    for (inst_id, event) in decoded {
                        self.liquidation_ledger.record(&inst_id, event);
                    }
                }
            }
            _ => {}
        }
        None
    }
    fn contract_value(&self, id: &str) -> i64 {
        self.ct_vals
            .read()
            .ok()
            .and_then(|map| map.get(id).copied())
            .unwrap_or(ONE_FIXED)
    }
    fn trade(
        &mut self,
        inst_id: String,
        data: &serde_json::value::RawValue,
        demand: &CryptoDemand,
        feed: &mut DirectFeed<'_>,
        received_nanos: i64,
    ) {
        let Some(inst) = find_okx_instrument(&demand.trades, &inst_id) else {
            return;
        };
        let ct_val = self.contract_value(&inst_id);
        if let Ok(decoded) = decode_trades(
            data,
            aeris_okx_market_adapter::TradeInstrument {
                instrument_id: &inst.instrument_id,
                entitlement_id: &inst.entitlement_id,
                ct_val_fixed: ct_val,
            },
            feed.generation,
            &mut feed.seq,
            received_nanos,
        ) {
            let ring = self
                .trade_dedup
                .entry(inst_id)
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
    fn apply_books(
        &mut self,
        inst_id: String,
        messages: Vec<aeris_okx_market_adapter::OkxBookMessage>,
        demand: &CryptoDemand,
        feed: &mut DirectFeed<'_>,
        received_nanos: i64,
    ) -> Option<String> {
        let state = self.books.entry(inst_id.clone()).or_default();
        for msg in messages {
            match state.apply(&msg) {
                OkxBookApplyOutcome::Updated => {
                    if let Some(inst) = find_okx_instrument(&demand.books, &inst_id) {
                        feed.seq = feed.seq.saturating_add(1).max(1);
                        if let Ok(snapshot) = state.to_depth_snapshot(
                            inst.book_event(feed.generation, feed.seq, received_nanos),
                            msg.ts_ms,
                        ) {
                            feed.emit(CryptoRealtimeEvent::Depth(feed.generation, snapshot));
                        }
                    }
                    if let Some(inst) = find_okx_instrument(&demand.quotes, &inst_id) {
                        feed.seq = feed.seq.saturating_add(1).max(1);
                        if let Some(quote) = state.to_top_of_book(
                            inst.book_event(feed.generation, feed.seq, received_nanos),
                            msg.ts_ms,
                        ) {
                            feed.emit(CryptoRealtimeEvent::Quote(feed.generation, quote));
                        }
                    }
                }
                OkxBookApplyOutcome::NoChange => {}
                OkxBookApplyOutcome::NeedsResync => {
                    return Some(inst_id);
                }
            }
        }
        None
    }
}
