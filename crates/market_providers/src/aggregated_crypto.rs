//! Aggregated multi-exchange cryptocurrency market-data provider.
//!
//! Combines Binance (USDT-M Perps & Spot), Bybit (Linear & Spot), OKX
//! (Perpetual Swaps & Spot), Coinbase (Spot & unified USD/USDC book), and
//! Hyperliquid (Perps) into one unified feed:
//! - **Aggregated Trades**: streams every fill from all active constituent
//!   venues in base-asset units, powering combined footprints, CVD, tape,
//!   sweeps, and volume profiles.
//! - **Aggregated L2 Order Book**: maintains per-venue local books and merges
//!   all healthy venues via tick-bucketed summation (`merge_books`), dropping
//!   disconnected or stale venues automatically.
//! - **History**: fetches covering history from Binance with automatic
//!   failover to Bybit -> OKX -> Coinbase -> Hyperliquid.

use std::{
    collections::{BTreeMap, BTreeSet, HashSet, VecDeque},
    sync::{
        Arc, RwLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender},
    },
    thread,
    time::{Duration, Instant},
};

use aeris_binance_market_adapter::{
    BinanceHttpClient, BinanceHttpConfig, BinanceMarketKind, binance_interval_for_period,
    period_for_binance_interval,
};
use aeris_bybit_market_adapter::{BybitHttpClient, BybitMarketKind};
use aeris_coinbase_market_adapter::{CoinbaseHttpClient, CoinbaseHttpConfig};
use aeris_crypto_common::{
    CanonicalCryptoKey, CryptoError, CryptoMarketKind, CryptoResult, LiquidationBucket,
    LocalOrderBook, TradeDedupRing, merge_books,
};
use aeris_hyperliquid_market_adapter::{
    HyperliquidHttpClient, HyperliquidHttpConfig, HyperliquidMarketKind,
};
use aeris_market_data::{BarPeriod, EventMetadata, MarketBar, MarketTrade, QualifiedTimestamp};
use aeris_market_runtime::engine::{
    MarketStream, ProviderCapabilities as EngineProviderCapabilities, StreamRequirements,
};
use aeris_market_runtime::{
    ProviderCatalogSymbol, ProviderConnectionKind, ProviderDailyBarCadence, ProviderFeedLevel,
    ProviderInstrumentKind, ProviderInstrumentSearchResult, ProviderInstrumentSummary,
    ProviderPresentationDescriptor,
    plugin::{
        AlertDemandUpdate, COMMAND_CAPACITY, CalendarBarStamp, CandleAdmission, CandleDemandPolicy,
        CatalogPublisher, CatalogSessionBinding, ConcurrencyLimits, DemandFlushPolicy,
        DepthCapabilities, HistoryRequest, HistorySnapshot, LiveModel, ProviderCandleRepair,
        ProviderCandleSymbol, ProviderCapabilities, ProviderCoordinatorWake, ProviderDescriptor,
        ProviderEventSink, ProviderHistoryCapabilities, ProviderRecoveryPolicy,
        ProviderRuntimeSpec, QuoteCapability, ReconnectPolicy, TradeDemandPolicy,
    },
};
use aeris_observability::diagnostic;
use aeris_okx_market_adapter::{OkxHttpClient, OkxMarketKind};
use aeris_provider_spi::HistoryInstrument;

use crate::{
    aggregated_crypto_venues::{
        AGGREGATED_VENUE_TIMEOUT, AggSymbolId, AggregateConnectivity, BOOK_PUBLISH_INTERVAL,
        ConnectivityAction, TradeDedupKey, VenueIngress, VenueKind, VenueLane, VenueLaneTargets,
        VenuePool, VenueSymbolTarget, VenueTradeItem,
    },
    crypto_runtime::{
        CATALOG_POLL_INTERVAL, CATALOG_REFRESH_INTERVAL, CatalogWorker, CryptoCandleBatcher,
        CryptoCatalogControl, CryptoCatalogEvent, CryptoDemand, CryptoEventSender,
        CryptoHistorySource, CryptoInstrument, CryptoRealtimeControl, CryptoRealtimeEvent,
        CryptoTradeBatcher, CryptoWorkerConfig, SHARED_CATALOG_TTL, SharedCryptoCatalogs,
        SharedLiquidationLedgers, TimedCatalog, crypto_provider_spec, emit_data, emit_lifecycle,
        next_session_sink, now_unix_nanos, publish_catalog_event,
    },
};

pub(crate) const AGGREGATED_ACCOUNT_ID: &str = "crypto-agg-public";
pub(crate) const AGGREGATED_ENTITLEMENT_ID: &str = "crypto-agg-public";
const CATALOG_COMPLETION_POLL: Duration = Duration::from_millis(100);
const CATALOG_WORKER_NAME: &str = "aeris-crypto-agg-catalog";
const PROVIDER_WORKER_NAME: &str = "aeris-crypto-agg-provider";
const CANDLE_PUBLISH_INTERVAL: Duration = Duration::from_millis(33);
const INITIAL_CONNECT_TIMEOUT: Duration = Duration::from_secs(12);
const VENUE_STALE_TIMEOUT: Duration = Duration::from_secs(30);
const AGGREGATOR_POLL_TIMEOUT: Duration = Duration::from_millis(8);
const ONE_FIXED: i64 = 100_000_000;
/// Maximum aggregated book levels published per side. Keeps the combined outer price span
/// across Binance (1,000), Bybit (500), OKX (400), and Coinbase (1,000) without trimming deep
/// resting walls before chart-side row aggregation.
const MAXIMUM_AGGREGATED_BOOK_LEVELS: usize = 2_000;
const TRADE_DEDUP_CAPACITY: usize = 16_384;
const CLOSED_BUCKET_REPAIR_LIMIT: usize = 4;
const TRADE_IDS_PER_REPAIR_BUCKET: usize = 2_048;
/// Small grace window before socket subscribe time so only real-time trades (never initial WS
/// snapshots) build live candlesticks.
const SNAPSHOT_GRACE_NANOS: i64 = 1_500_000_000;

pub(crate) const AGGREGATED_PRESENTATION: ProviderPresentationDescriptor =
    ProviderPresentationDescriptor {
        id: "crypto_agg",
        display_name: "Aggregated",
        chart_interval_labels: crate::resample::DERIVED_CRYPTO_INTERVAL_LABELS,
        daily_bars: ProviderDailyBarCadence::FixedDay,
        search_hint: "Search aggregated multi-exchange crypto",
        logo_key: "all-providers",
        broker_venue_id: None,
        attribution: None,
        catalog_symbol: ProviderCatalogSymbol::ProviderSymbol,
        selection_entitlement_id: AGGREGATED_ENTITLEMENT_ID,
        catalog_refresh_on_startup: true,
        ready_label_suffix: "",
        feed_level: ProviderFeedLevel::PriceLevels,
        search_categories_available: false,
        market_screen_available: false,
        market_scan_available: false,
        trades_available: true,
        connection_kind: ProviderConnectionKind::Public,
    };

pub(crate) const AGGREGATED_DESCRIPTOR: ProviderDescriptor = ProviderDescriptor {
    id: "crypto_agg",
    presentation: &AGGREGATED_PRESENTATION,
    login_schema: None,
    capabilities: AGGREGATED_CAPABILITIES,
    demand_flush: DemandFlushPolicy::Dirty,
};

const AGGREGATED_CAPABILITIES: ProviderCapabilities = ProviderCapabilities {
    account_id: AGGREGATED_ACCOUNT_ID,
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
        worker: "aeris-crypto-agg-history",
        supported_period: crate::binance::binance_supported_period,
    },
    recovery_policy: ProviderRecoveryPolicy::WorkerReconcilesDemand,
    alert_demand_update: AlertDemandUpdate::MarkDirty,
    live_model: LiveModel::ProviderCandles,
    calendar_bar_stamp: CalendarBarStamp::TradingDateMidnightUtc,
    overflow_recovery_detail: "Local market event queue overflow; repairing continuity",
    candle_admission: CandleAdmission::Connected,
    candle_correction_detail: "Aggregated candle replacement requires covering history",
    candle_wire_interval: Some(crate::binance::binance_candle_interval),
    candle_demand_policy: CandleDemandPolicy::ReconcileAfterSelection,
    trade_demand_policy: TradeDemandPolicy::SessionManaged,
    instrument_missing_detail: "Aggregated instrument is not installed",
    catalog_session_binding: CatalogSessionBinding::CurrentSession,
    maximum_order_level_instruments: 0,
    recovers_silence: false,
};

/// Constituent venue mappings for one canonical aggregated crypto instrument.
#[derive(Clone, Debug)]
pub(crate) struct AggregatedInstrument {
    pub key: CanonicalCryptoKey,
    pub provider_symbol: String,
    pub instrument_id: String,
    pub display_symbol: String,
    pub price_decimals: u8,
    pub quantity_decimals: u8,
    pub tick_size_fixed: i64,
    pub combined_volume_24h: u64,
    pub binance: Option<(BinanceMarketKind, String)>,
    pub bybit: Option<(BybitMarketKind, String)>,
    pub okx: Option<(OkxMarketKind, String, i64)>,
    pub coinbase: Option<String>,
    pub hyperliquid: Option<String>,
}

impl AggregatedInstrument {
    fn summary(&self) -> ProviderInstrumentSummary {
        let kind_label = match self.key.kind {
            CryptoMarketKind::Perp => "Perpetual",
            CryptoMarketKind::Spot => "Spot",
        };
        ProviderInstrumentSummary {
            kind: ProviderInstrumentKind::Instrument,
            symbol: self.provider_symbol.clone(),
            display_symbol: self.display_symbol.clone(),
            exchange: match self.key.kind {
                CryptoMarketKind::Perp => "AGG-PERP".to_string(),
                CryptoMarketKind::Spot => "AGG-SPOT".to_string(),
            },
            name: Some(format!(
                "{}/{} {kind_label} ({})",
                self.key.base,
                self.key.quote,
                self.venue_label()
            )),
            product_code: Some(self.key.base.clone()),
            instrument_type: Some(kind_label.to_string()),
            expiration_date: None,
            asset_class: Some("Crypto".to_string()),
        }
    }
    fn venue_count(&self) -> usize {
        usize::from(self.binance.is_some())
            + usize::from(self.bybit.is_some())
            + usize::from(self.okx.is_some())
            + usize::from(self.coinbase.is_some())
            + usize::from(self.hyperliquid.is_some())
    }

    fn venue_label(&self) -> String {
        let mut names = Vec::with_capacity(5);
        if self.binance.is_some() {
            names.push("Binance");
        }
        if self.bybit.is_some() {
            names.push("Bybit");
        }
        if self.okx.is_some() {
            names.push("OKX");
        }
        if self.coinbase.is_some() {
            names.push("Coinbase");
        }
        if self.hyperliquid.is_some() {
            names.push("Hyperliquid");
        }
        names.join(" + ")
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct AggregatedCatalog {
    instruments: Vec<AggregatedInstrument>,
    by_provider_symbol: BTreeMap<String, usize>,
    verified_until: Option<Instant>,
}

impl AggregatedCatalog {
    fn from_instruments(mut instruments: Vec<AggregatedInstrument>) -> Self {
        instruments.sort_by(|a, b| {
            b.combined_volume_24h
                .cmp(&a.combined_volume_24h)
                .then_with(|| a.display_symbol.cmp(&b.display_symbol))
        });
        let by_provider_symbol = instruments
            .iter()
            .enumerate()
            .map(|(idx, item)| (item.provider_symbol.clone(), idx))
            .collect();
        Self {
            instruments,
            by_provider_symbol,
            verified_until: None,
        }
    }

    fn is_empty(&self) -> bool {
        self.instruments.is_empty()
    }

    fn can_resolve_selection(&self) -> bool {
        self.verified_until
            .is_some_and(|until| Instant::now() < until)
    }

    fn get(&self, provider_symbol: &str) -> Option<&AggregatedInstrument> {
        self.by_provider_symbol
            .get(provider_symbol)
            .and_then(|idx| self.instruments.get(*idx))
    }

    fn search(
        &self,
        query: &str,
        limit: usize,
        consumer_id: u64,
        provider_generation: u64,
        search_generation: u64,
    ) -> ProviderInstrumentSearchResult {
        let needle = query.trim().to_ascii_uppercase();
        let cap = limit.clamp(1, 200);
        let mut exact = Vec::new();
        let mut prefix = Vec::new();
        let mut contains = Vec::new();

        for item in &self.instruments {
            if needle.is_empty() {
                contains.push(item);
                if contains.len() >= cap {
                    break;
                }
                continue;
            }
            let sym = item.display_symbol.to_ascii_uppercase();
            let base = item.key.base.to_ascii_uppercase();
            let provider_sym = item.provider_symbol.to_ascii_uppercase();
            let inst_id = item.instrument_id.to_ascii_uppercase();
            if sym == needle || base == needle || provider_sym == needle || inst_id == needle {
                exact.push(item);
            } else if sym.starts_with(&needle)
                || base.starts_with(&needle)
                || provider_sym.starts_with(&needle)
            {
                prefix.push(item);
            } else if sym.contains(&needle) || provider_sym.contains(&needle) {
                contains.push(item);
            }
        }

        let instruments = exact
            .into_iter()
            .chain(prefix)
            .chain(contains)
            .take(cap)
            .map(AggregatedInstrument::summary)
            .collect();

        ProviderInstrumentSearchResult {
            consumer_id,
            provider: "crypto_agg".to_string(),
            provider_generation,
            search_generation,
            instruments,
        }
    }
}

/// Shared catalog state accessible by both history and realtime workers.
pub(crate) type SharedAggregatedCatalog = Arc<RwLock<AggregatedCatalog>>;
/// Shared forming-bar seeds written by covering history fetches so live trade-built
/// candles preserve the full open/high/low/volume of a bar opened mid-period.
pub(crate) type SharedFormingSeeds = Arc<RwLock<BTreeMap<(String, String), FormingSeed>>>;
pub(crate) struct FormingSeed {
    bar: MarketBar,
    received_nanos: i64,
    generation: u64,
    cancelled: Arc<AtomicBool>,
}

impl FormingSeed {
    fn current_bar(&self, generation: u64, open_nanos: i64) -> Option<(MarketBar, i64)> {
        (self.generation == generation
            && !self.cancelled.load(Ordering::Acquire)
            && self.bar.exchange_timestamp_unix_nanos == open_nanos)
            .then_some((self.bar, self.received_nanos))
    }
}
const MAXIMUM_FORMING_SEEDS: usize = 128;

fn aggregate_history_source(
    shared_catalog: &SharedAggregatedCatalog,
    shared_seeds: &SharedFormingSeeds,
) -> CryptoHistorySource {
    CryptoHistorySource::Aggregated(Box::new(crate::crypto_runtime::AggregatedHistorySource {
        catalog: Arc::clone(shared_catalog),
        forming_seeds: Arc::clone(shared_seeds),
        binance: BinanceHttpClient::default(),
        bybit: BybitHttpClient::default(),
        okx: OkxHttpClient::default(),
        coinbase: CoinbaseHttpClient::default(),
        hyperliquid: HyperliquidHttpClient::default(),
    }))
}

pub(crate) fn provider_spec(
    realtime_enabled: bool,
    shared_catalogs: Arc<SharedCryptoCatalogs>,
    shared_liquidations: Arc<SharedLiquidationLedgers>,
) -> ProviderRuntimeSpec {
    let shared_catalog: SharedAggregatedCatalog =
        Arc::new(RwLock::new(AggregatedCatalog::default()));
    let shared_seeds: SharedFormingSeeds = Arc::new(RwLock::new(BTreeMap::new()));
    let history = aggregate_history_source(&shared_catalog, &shared_seeds);
    let cat_for_cat = Arc::clone(&shared_catalog);
    let cat_for_rt = Arc::clone(&shared_catalog);
    let cat_for_oi = Arc::clone(&shared_catalog);
    let cat_for_liq = Arc::clone(&shared_catalog);
    let cat_for_liq_breakdown = Arc::clone(&shared_catalog);
    let liq_for_rt = Arc::clone(&shared_liquidations);
    let liq_for_breakdown = Arc::clone(&shared_liquidations);
    let seeds_for_rt = Arc::clone(&shared_seeds);
    let shared_cats_for_rt = Arc::clone(&shared_catalogs);
    crypto_provider_spec(
        AGGREGATED_DESCRIPTOR,
        history,
        realtime_enabled,
        CryptoWorkerConfig {
            catalog_worker_name: CATALOG_WORKER_NAME,
            realtime_worker_name: PROVIDER_WORKER_NAME,
            recovering_detail: "Aggregated crypto session is recovering",
            interval_for_period: binance_interval_for_period,
        },
        move |controls, events, ws_gen, stop| {
            run_catalog(
                &aggregate_catalog_worker(controls, events, ws_gen, stop),
                &cat_for_cat,
                |refresh| fetch_combined_catalog(&shared_catalogs, refresh),
            );
        },
        move |controls, events, stop, ws_gen, wake| {
            run_realtime(
                controls,
                events,
                stop,
                ws_gen,
                wake,
                &AggregateResources {
                    catalog: &cat_for_rt,
                    catalogs: &shared_cats_for_rt,
                    seeds: &seeds_for_rt,
                    liquidations: &liq_for_rt,
                },
            );
        },
    )
    .with_open_interest(Arc::new(move |request, stop| {
        fetch_aggregated_open_interest(&cat_for_oi, request, stop)
    }))
    .with_liquidations(Arc::new(move |request, stop| {
        fetch_aggregated_liquidations(&cat_for_liq, &shared_liquidations, request, stop)
    }))
    .with_liquidation_breakdown(Arc::new(move |provider_symbol, period, max_points| {
        snapshot_aggregated_liquidation_breakdown(
            &cat_for_liq_breakdown,
            &liq_for_breakdown,
            provider_symbol,
            period,
            max_points,
        )
    }))
}

type AggregatedPerpVenues = (Option<String>, Option<String>, Option<(String, f64)>);

fn resolve_aggregated_perp_venues(
    catalog: &SharedAggregatedCatalog,
    symbol: &str,
) -> Option<AggregatedPerpVenues> {
    let guard = catalog
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(inst) = guard.get(symbol) {
        if inst.key.kind != CryptoMarketKind::Perp {
            return None;
        }
        return Some((
            inst.binance
                .as_ref()
                .filter(|(k, _)| *k == BinanceMarketKind::UsdmPerp)
                .map(|(_, s)| s.clone()),
            inst.bybit
                .as_ref()
                .filter(|(k, _)| *k == BybitMarketKind::Linear)
                .map(|(_, s)| s.clone()),
            inst.okx
                .as_ref()
                .filter(|(k, _, _)| *k == OkxMarketKind::Swap)
                .map(|(_, s, ct)| {
                    (
                        s.clone(),
                        aeris_okx_market_adapter::liquidations::ct_val_scale(*ct),
                    )
                }),
        ));
    }
    let pair = symbol.strip_prefix("perp:")?;
    let (base, quote) = pair.split_once('-')?;
    Some((
        Some(format!("{base}{quote}")),
        Some(format!("{base}{quote}")),
        Some((format!("{base}-{quote}-SWAP"), 1.0)),
    ))
}

/// Combines bar-aligned liquidation volumes across Binance USD-M, Bybit Linear, and OKX Swap
/// (live WebSocket ledgers plus OKX public REST historical backfill). Each venue is deduplicated
/// and bucketed independently before summing per bar timestamp so simultaneous fills across
/// exchanges are never dropped. Spot instruments return an empty series.
fn fetch_aggregated_liquidations(
    catalog: &SharedAggregatedCatalog,
    ledgers: &SharedLiquidationLedgers,
    request: &aeris_provider_spi::LiquidationRequest,
    stop: &Arc<AtomicBool>,
) -> Result<Vec<aeris_provider_spi::LiquidationSample>, String> {
    if stop.load(Ordering::Acquire) {
        return Err("Aggregated liquidations request was cancelled".to_string());
    }
    let symbol = request.instrument.provider_symbol.as_str();
    if symbol.starts_with("spot:") {
        return Ok(Vec::new());
    }
    let Some((binance_sym, bybit_sym, okx_sym_ct)) =
        resolve_aggregated_perp_venues(catalog, symbol)
    else {
        return Ok(Vec::new());
    };

    let period = request.period;
    let maximum_points = request.maximum_points;
    let mut combined: BTreeMap<i64, LiquidationBucket> = BTreeMap::new();
    let mut merge_buckets = |buckets| merge_liquidation_buckets(&mut combined, buckets);

    if let Some(sym) = binance_sym.as_deref() {
        merge_buckets(
            ledgers
                .binance
                .snapshot_buckets(sym, period, maximum_points),
        );
    }
    if let Some(sym) = bybit_sym.as_deref() {
        merge_buckets(ledgers.bybit.snapshot_buckets(sym, period, maximum_points));
    }
    if let Some((inst_id, ct_val)) = okx_sym_ct.as_ref() {
        if let Ok(rest_events) =
            aeris_okx_market_adapter::liquidations::fetch_swap_liquidations_rest(
                inst_id, *ct_val, stop,
            )
        {
            for ev in &rest_events {
                ledgers.okx.record(inst_id, *ev);
            }
        }
        merge_buckets(
            ledgers
                .okx
                .snapshot_buckets(inst_id, period, maximum_points),
        );
    }

    if stop.load(Ordering::Acquire) {
        return Err("Aggregated liquidations request was cancelled".to_string());
    }

    let mut out: Vec<aeris_provider_spi::LiquidationSample> = combined
        .into_values()
        .map(|bucket| aeris_provider_spi::LiquidationSample {
            timestamp_unix_nanos: bucket.timestamp_unix_nanos,
            long_usd: bucket.long_usd,
            short_usd: bucket.short_usd,
            long_contracts: bucket.long_contracts,
            short_contracts: bucket.short_contracts,
        })
        .collect();
    if out.len() > maximum_points {
        let keep_from = out.len() - maximum_points;
        out.drain(..keep_from);
    }
    Ok(out)
}

fn merge_liquidation_buckets(
    combined: &mut BTreeMap<i64, LiquidationBucket>,
    buckets: Vec<LiquidationBucket>,
) {
    for bucket in buckets {
        let entry = combined
            .entry(bucket.timestamp_unix_nanos)
            .or_insert_with(|| LiquidationBucket {
                timestamp_unix_nanos: bucket.timestamp_unix_nanos,
                ..LiquidationBucket::default()
            });
        entry.long_usd += bucket.long_usd;
        entry.short_usd += bucket.short_usd;
        entry.long_contracts += bucket.long_contracts;
        entry.short_contracts += bucket.short_contracts;
    }
}

/// Returns non-blocking per-venue bar-aligned liquidation series (`binance`, `bybit`, `okx`)
/// from in-memory [`SharedLiquidationLedgers`] for sandboxed and native studies.
fn snapshot_aggregated_liquidation_breakdown(
    catalog: &SharedAggregatedCatalog,
    ledgers: &SharedLiquidationLedgers,
    symbol: &str,
    period: BarPeriod,
    maximum_points: usize,
) -> Vec<aeris_provider_spi::VenueLiquidationSeries> {
    if symbol.starts_with("spot:") {
        return Vec::new();
    }
    let Some((binance_sym, bybit_sym, okx_sym_ct)) =
        resolve_aggregated_perp_venues(catalog, symbol)
    else {
        return Vec::new();
    };
    let map_buckets =
        |buckets: Vec<LiquidationBucket>| -> Vec<aeris_provider_spi::LiquidationSample> {
            buckets
                .into_iter()
                .map(|b| aeris_provider_spi::LiquidationSample {
                    timestamp_unix_nanos: b.timestamp_unix_nanos,
                    long_usd: b.long_usd,
                    short_usd: b.short_usd,
                    long_contracts: b.long_contracts,
                    short_contracts: b.short_contracts,
                })
                .collect()
        };
    let mut venues = Vec::with_capacity(3);
    if let Some(sym) = binance_sym.as_deref() {
        venues.push(aeris_provider_spi::VenueLiquidationSeries {
            venue_id: "binance",
            samples: map_buckets(
                ledgers
                    .binance
                    .snapshot_buckets(sym, period, maximum_points),
            ),
        });
    }
    if let Some(sym) = bybit_sym.as_deref() {
        venues.push(aeris_provider_spi::VenueLiquidationSeries {
            venue_id: "bybit",
            samples: map_buckets(ledgers.bybit.snapshot_buckets(sym, period, maximum_points)),
        });
    }
    if let Some((inst_id, _)) = okx_sym_ct.as_ref() {
        venues.push(aeris_provider_spi::VenueLiquidationSeries {
            venue_id: "okx",
            samples: map_buckets(
                ledgers
                    .okx
                    .snapshot_buckets(inst_id, period, maximum_points),
            ),
        });
    }
    venues
}

/// Fetches historical and live open interest from all constituent perpetual exchanges in parallel
/// (Binance USD-M + Bybit Linear + OKX Swap) and sums base-coin contracts at every shared bar
/// timestamp. Spot instruments return an empty series.
fn fetch_aggregated_open_interest(
    catalog: &SharedAggregatedCatalog,
    request: &aeris_provider_spi::OpenInterestRequest,
    stop: &Arc<AtomicBool>,
) -> Result<Vec<aeris_provider_spi::OpenInterestSample>, String> {
    if stop.load(Ordering::Acquire) {
        return Err("Aggregated open interest request was cancelled".to_string());
    }
    let symbol = request.instrument.provider_symbol.as_str();
    if symbol.starts_with("spot:") {
        return Ok(Vec::new());
    }

    let Some((binance_sym, bybit_sym, okx)) = resolve_aggregated_perp_venues(catalog, symbol)
    else {
        return Ok(Vec::new());
    };
    let okx_sym = okx.map(|(symbol, _)| symbol);

    let period = request.period;
    let maximum_points = request.maximum_points;
    let (binance_oi, bybit_oi, okx_oi) = std::thread::scope(|scope| {
        let b_task = binance_sym.as_deref().map(|sym| {
            scope.spawn(move || {
                aeris_binance_market_adapter::open_interest::fetch_usdm_open_interest(
                    sym,
                    period,
                    maximum_points,
                    stop,
                )
                .ok()
            })
        });
        let y_task = bybit_sym.as_deref().map(|sym| {
            scope.spawn(move || {
                aeris_bybit_market_adapter::open_interest::fetch_linear_open_interest(
                    sym,
                    period,
                    maximum_points,
                    stop,
                )
                .ok()
            })
        });
        let o_task = okx_sym.as_deref().map(|sym| {
            scope.spawn(move || {
                aeris_okx_market_adapter::open_interest::fetch_swap_open_interest(
                    sym,
                    period,
                    maximum_points,
                    stop,
                )
                .ok()
            })
        });
        (
            b_task
                .and_then(|t| t.join().ok().flatten())
                .unwrap_or_default(),
            y_task
                .and_then(|t| t.join().ok().flatten())
                .unwrap_or_default(),
            o_task
                .and_then(|t| t.join().ok().flatten())
                .unwrap_or_default(),
        )
    });

    if stop.load(Ordering::Acquire) {
        return Err("Aggregated open interest request was cancelled".to_string());
    }

    Ok(merge_venue_open_interest(&[binance_oi, bybit_oi, okx_oi]))
}

/// Combines per-venue open-interest series into one aggregated base-coin series.
/// Only timestamps where every active venue has data (within the common overlapping span) are
/// summed when multiple venues have history, preventing sudden step cliffs where a shorter-history
/// exchange (such as OKX's 100-bar cap) starts or stops.
fn merge_venue_open_interest(
    venues: &[Vec<aeris_provider_spi::OpenInterestSample>],
) -> Vec<aeris_provider_spi::OpenInterestSample> {
    let active: Vec<BTreeMap<i64, aeris_provider_spi::OpenInterestSample>> = venues
        .iter()
        .filter(|series| !series.is_empty())
        .map(|series| {
            series
                .iter()
                .copied()
                .map(|sample| (sample.timestamp_unix_nanos, sample))
                .collect()
        })
        .collect();
    if active.is_empty() {
        return Vec::new();
    }
    if active.len() == 1 {
        return active[0].values().copied().collect();
    }

    // Collect the union of timestamps starting from the latest first-timestamp across venues
    // that have substantial overlap, so all venues contribute continuously without cliff artifacts.
    let mut all_timestamps = BTreeSet::new();
    for map in &active {
        for &ts in map.keys() {
            all_timestamps.insert(ts);
        }
    }
    let common_start = active
        .iter()
        .filter_map(|map| map.keys().next().copied())
        .max()
        .unwrap_or(i64::MIN);

    let mut last_seen: Vec<Option<aeris_provider_spi::OpenInterestSample>> =
        vec![None; active.len()];
    let mut merged = Vec::new();
    for ts in all_timestamps {
        for (idx, map) in active.iter().enumerate() {
            if let Some(&sample) = map.get(&ts) {
                last_seen[idx] = Some(sample);
            }
        }
        if ts < common_start {
            continue;
        }
        if last_seen.iter().all(Option::is_some) {
            merged.push(sum_venue_interest(ts, &last_seen));
        }
    }
    merged
}

#[cfg(test)]
mod open_interest_tests {
    use super::merge_venue_open_interest;
    use aeris_provider_spi::OpenInterestSample;

    #[test]
    fn sums_overlapping_venues_without_history_start_cliff() {
        let binance = vec![
            OpenInterestSample {
                timestamp_unix_nanos: 1_000,
                contracts: 100.0,
                high_contracts: Some(105.0),
                low_contracts: Some(98.0),
                notional_usd: Some(6_000_000.0),
            },
            OpenInterestSample {
                timestamp_unix_nanos: 2_000,
                contracts: 110.0,
                high_contracts: Some(115.0),
                low_contracts: Some(104.0),
                notional_usd: Some(6_600_000.0),
            },
            OpenInterestSample {
                timestamp_unix_nanos: 3_000,
                contracts: 120.0,
                high_contracts: Some(122.0),
                low_contracts: Some(110.0),
                notional_usd: Some(7_200_000.0),
            },
        ];
        let okx = vec![
            OpenInterestSample {
                timestamp_unix_nanos: 2_000,
                contracts: 30.0,
                high_contracts: Some(32.0),
                low_contracts: Some(29.0),
                notional_usd: Some(1_800_000.0),
            },
            OpenInterestSample {
                timestamp_unix_nanos: 3_000,
                contracts: 35.0,
                high_contracts: Some(36.0),
                low_contracts: Some(31.0),
                notional_usd: Some(2_100_000.0),
            },
        ];
        let merged = merge_venue_open_interest(&[binance, okx]);
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].timestamp_unix_nanos, 2_000);
        assert!((merged[0].contracts - 140.0).abs() < 1e-6);
        assert!((merged[0].notional_usd.expect("usd") - 8_400_000.0).abs() < 1.0);
        assert_eq!(merged[1].timestamp_unix_nanos, 3_000);
        assert!((merged[1].contracts - 155.0).abs() < 1e-6);
    }
}

pub(crate) fn record_forming_seed(
    seeds: &SharedFormingSeeds,
    request: &HistoryRequest,
    installed: &HistoryInstrument,
    snapshot: &HistorySnapshot,
) {
    if request.range.is_some() || request.stop.load(Ordering::Acquire) {
        return;
    }
    let Some(forming) = snapshot.forming else {
        return;
    };
    let Ok(wire_iv) = binance_interval_for_period(request.series.period) else {
        return;
    };
    if let Ok(mut guard) = seeds.write() {
        if guard.len() >= MAXIMUM_FORMING_SEEDS
            && !guard.contains_key(&(installed.provider_symbol.clone(), wire_iv.to_string()))
        {
            guard.clear();
        }
        guard.insert(
            (installed.provider_symbol.clone(), wire_iv.to_string()),
            FormingSeed {
                bar: forming.bar,
                received_nanos: now_unix_nanos(),
                generation: request.provider_generation.0.get(),
                cancelled: Arc::clone(&request.stop),
            },
        );
    }
}

fn sum_venue_interest(
    ts: i64,
    last_seen: &[Option<aeris_provider_spi::OpenInterestSample>],
) -> aeris_provider_spi::OpenInterestSample {
    let mut total_contracts = 0.0;
    let mut total_high = 0.0;
    let mut total_low = 0.0;
    let mut total_usd = 0.0;
    let mut all_have_usd = true;
    for sample in last_seen.iter().flatten() {
        total_contracts += sample.contracts;
        total_high += sample.high_contracts.unwrap_or(sample.contracts);
        total_low += sample.low_contracts.unwrap_or(sample.contracts);
        if let Some(usd) = sample.notional_usd {
            total_usd += usd;
        } else {
            all_have_usd = false;
        }
    }
    aeris_provider_spi::OpenInterestSample {
        timestamp_unix_nanos: ts,
        contracts: total_contracts,
        high_contracts: Some(total_high.max(total_contracts)),
        low_contracts: Some(total_low.min(total_contracts)),
        notional_usd: all_have_usd.then_some(total_usd),
    }
}

pub(crate) fn fetch_aggregated_history(
    source: &mut crate::crypto_runtime::AggregatedHistorySource,
    request: &HistoryRequest,
    installed: &HistoryInstrument,
    provider_gen: u64,
) -> CryptoResult<HistorySnapshot> {
    let agg_inst = {
        let guard = source
            .catalog
            .read()
            .map_err(|_| CryptoError::History("aggregated catalog lock poisoned".to_string()))?;
        guard.get(&installed.provider_symbol).cloned()
    };
    let Some(agg) = agg_inst else {
        return Err(CryptoError::History(
            "Aggregated instrument is not loaded in catalog".to_string(),
        ));
    };
    let mut base = installed.clone();

    // Primary: Binance -> Fallback: Bybit -> OKX -> Coinbase -> Hyperliquid
    if let Some((kind, sym)) = &agg.binance {
        base.provider = "binance".to_string();
        base.provider_symbol = format!("{}:{sym}", kind.prefix());
        if let Ok(snap) = aeris_binance_market_adapter::history::fetch(
            &mut source.binance,
            &request.series,
            provider_gen,
            &base,
            request.req_window(),
            &request.stop,
        ) {
            return Ok(snap);
        }
    }
    if let Some((kind, sym)) = &agg.bybit {
        base.provider = "bybit".to_string();
        base.provider_symbol = format!("{}:{sym}", kind.category());
        if let Ok(snap) = aeris_bybit_market_adapter::history::fetch(
            &mut source.bybit,
            &request.series,
            provider_gen,
            &base,
            request.req_window(),
            &request.stop,
        ) {
            return Ok(snap);
        }
    }
    fetch_remaining_history(source, request, base, provider_gen, &agg)
}

fn fetch_remaining_history(
    source: &mut crate::crypto_runtime::AggregatedHistorySource,
    request: &HistoryRequest,
    mut base: HistoryInstrument,
    provider_gen: u64,
    agg: &AggregatedInstrument,
) -> CryptoResult<HistorySnapshot> {
    if let Some((kind, inst_id, _)) = &agg.okx {
        base.provider = "okx".to_string();
        base.provider_symbol = format!("{}:{inst_id}", kind.prefix());
        if let Ok(snap) = aeris_okx_market_adapter::history::fetch(
            &mut source.okx,
            &request.series,
            provider_gen,
            &base,
            request.req_window(),
            &request.stop,
        ) {
            return Ok(snap);
        }
    }
    if let Some(product_id) = &agg.coinbase {
        base.provider = "coinbase".to_string();
        base.provider_symbol = format!("spot:{product_id}");
        if let Ok(snap) = aeris_coinbase_market_adapter::history::fetch(
            &mut source.coinbase,
            &request.series,
            provider_gen,
            &base,
            request.req_window(),
            &request.stop,
        ) {
            return Ok(snap);
        }
    }
    if let Some(coin) = &agg.hyperliquid {
        base.provider = "hyperliquid".to_string();
        base.provider_symbol.clone_from(coin);
        if let Ok(snap) = aeris_hyperliquid_market_adapter::history::fetch(
            &mut source.hyperliquid,
            &request.series,
            provider_gen,
            &base,
            request.req_window(),
            &request.stop,
        ) {
            return Ok(snap);
        }
    }
    Err(CryptoError::History(
        "Aggregated history is unavailable from all constituent exchanges".to_string(),
    ))
}

struct VenueCatalogs {
    binance: Option<TimedCatalog<aeris_binance_market_adapter::BinanceCatalog>>,
    bybit: Option<TimedCatalog<aeris_bybit_market_adapter::BybitCatalog>>,
    okx: Option<TimedCatalog<aeris_okx_market_adapter::OkxCatalog>>,
    coinbase: Option<TimedCatalog<aeris_coinbase_market_adapter::CoinbaseCatalog>>,
    hyperliquid: Option<aeris_hyperliquid_market_adapter::HyperliquidCatalog>,
}

fn fetch_venue_catalogs(
    shared_catalogs: &SharedCryptoCatalogs,
    force_refresh: bool,
) -> VenueCatalogs {
    thread::scope(|scope| {
        let binance_task = scope.spawn(|| {
            shared_catalogs
                .get_or_fetch_binance_with_timeout(force_refresh, Some(AGGREGATED_VENUE_TIMEOUT))
                .ok()
        });
        let bybit_task = scope.spawn(|| {
            shared_catalogs
                .get_or_fetch_bybit_with_timeout(force_refresh, Some(AGGREGATED_VENUE_TIMEOUT))
                .ok()
        });
        let okx_task = scope.spawn(|| {
            shared_catalogs
                .get_or_fetch_okx_with_timeout(force_refresh, Some(AGGREGATED_VENUE_TIMEOUT))
                .ok()
        });
        let coinbase_task = scope.spawn(|| {
            shared_catalogs
                .get_or_fetch_coinbase_with_timeout(force_refresh, Some(AGGREGATED_VENUE_TIMEOUT))
                .ok()
        });
        let hl_task = scope.spawn(|| {
            aeris_hyperliquid_market_adapter::fetch_meta_bundle(HyperliquidHttpConfig {
                timeout: AGGREGATED_VENUE_TIMEOUT,
                ..HyperliquidHttpConfig::default()
            })
            .ok()
        });
        VenueCatalogs {
            binance: binance_task.join().ok().flatten(),
            bybit: bybit_task.join().ok().flatten(),
            okx: okx_task.join().ok().flatten(),
            coinbase: coinbase_task.join().ok().flatten(),
            hyperliquid: hl_task.join().ok().flatten(),
        }
    })
}

fn merge_listing(
    grouped: &mut BTreeMap<CanonicalCryptoKey, AggregatedInstrument>,
    key: CanonicalCryptoKey,
    price_decimals: u8,
    quantity_decimals: u8,
    tick_size_fixed: i64,
    volume_24h_quote: u64,
) -> &mut AggregatedInstrument {
    let entry = grouped
        .entry(key.clone())
        .or_insert_with(|| AggregatedInstrument {
            provider_symbol: key.to_string(),
            instrument_id: key.aggregated_instrument_id(),
            display_symbol: key.display_symbol(),
            key,
            price_decimals,
            quantity_decimals,
            tick_size_fixed,
            combined_volume_24h: 0,
            binance: None,
            bybit: None,
            okx: None,
            coinbase: None,
            hyperliquid: None,
        });
    entry.combined_volume_24h = entry.combined_volume_24h.saturating_add(volume_24h_quote);
    entry.tick_size_fixed = entry.tick_size_fixed.max(tick_size_fixed);
    entry.price_decimals = entry.price_decimals.min(price_decimals);
    entry
}

fn merge_coinbase(
    grouped: &mut BTreeMap<CanonicalCryptoKey, AggregatedInstrument>,
    cat: &aeris_coinbase_market_adapter::CoinbaseCatalog,
) {
    // Coinbase spot pairs join exact quote-currency keys (`USDT` / `USDC`). For USD spot pairs
    // whose matching engine also aliases `<BASE>-USDC` on a unified 1:1 USD/USDC order book,
    // route that canonical streaming product ID into the `<BASE>-USDC-SPOT` aggregated key.
    for item in cat.instruments() {
        let usdc_alias = format!("{}-USDC", item.base_asset);
        let agg_key = if matches!(item.quote_asset.as_str(), "USDC" | "USDT") {
            Some(item.canonical_key())
        } else if item.quote_asset == "USD"
            && item.alias_to.iter().any(|alias| alias == &usdc_alias)
        {
            Some(CanonicalCryptoKey::new(
                &item.base_asset,
                "USDC",
                CryptoMarketKind::Spot,
            ))
        } else {
            None
        };
        if let Some(key) = agg_key {
            let entry = merge_listing(
                grouped,
                key,
                item.price_decimals,
                item.quantity_decimals,
                item.tick_size_fixed,
                item.volume_24h_quote,
            );
            entry.coinbase = Some(item.product_id.clone());
        }
    }
}

fn fetch_combined_catalog(
    shared_catalogs: &SharedCryptoCatalogs,
    force_refresh: bool,
) -> CryptoResult<AggregatedCatalog> {
    merge_venue_catalogs(fetch_venue_catalogs(shared_catalogs, force_refresh))
}

impl VenueCatalogs {
    fn verification_deadline(&self) -> Option<Instant> {
        [
            self.binance.as_ref().map(|cat| cat.0),
            self.bybit.as_ref().map(|cat| cat.0),
            self.okx.as_ref().map(|cat| cat.0),
            self.coinbase.as_ref().map(|cat| cat.0),
        ]
        .into_iter()
        .flatten()
        .min()
        .map(|at| at + SHARED_CATALOG_TTL)
    }
}

fn merge_venue_catalogs(catalogs: VenueCatalogs) -> CryptoResult<AggregatedCatalog> {
    let verified_until = catalogs.verification_deadline();
    let mut grouped: BTreeMap<CanonicalCryptoKey, AggregatedInstrument> = BTreeMap::new();
    if let Some((_, cat)) = catalogs.binance {
        for item in cat.instruments() {
            let entry = merge_listing(
                &mut grouped,
                item.canonical_key(),
                item.price_decimals,
                item.quantity_decimals,
                item.tick_size_fixed,
                item.volume_24h_quote,
            );
            entry.binance = Some((item.kind, item.wire_symbol.clone()));
        }
    }
    if let Some((_, cat)) = catalogs.bybit {
        for item in cat.instruments() {
            let entry = merge_listing(
                &mut grouped,
                item.canonical_key(),
                item.price_decimals,
                item.quantity_decimals,
                item.tick_size_fixed,
                item.volume_24h_quote,
            );
            entry.bybit = Some((item.kind, item.wire_symbol.clone()));
        }
    }
    if let Some((_, cat)) = catalogs.okx {
        for item in cat.instruments() {
            let entry = merge_listing(
                &mut grouped,
                item.canonical_key(),
                item.price_decimals,
                item.quantity_decimals,
                item.tick_size_fixed,
                item.volume_24h_quote,
            );
            entry.okx = Some((item.kind, item.inst_id.clone(), item.ct_val_fixed));
        }
    }
    if let Some((_, cat)) = catalogs.coinbase {
        merge_coinbase(&mut grouped, &cat);
    }
    if let Some(cat) = catalogs.hyperliquid {
        merge_hyperliquid(&mut grouped, &cat);
    }

    let multi_venue: Vec<AggregatedInstrument> = grouped
        .into_values()
        .filter(|item| item.venue_count() >= 2)
        .collect();
    if multi_venue.is_empty() {
        return Err(CryptoError::Transport(
            "aggregated crypto catalog could not reach constituent exchanges".to_string(),
        ));
    }
    let mut catalog = AggregatedCatalog::from_instruments(multi_venue);
    catalog.verified_until = verified_until;
    Ok(catalog)
}

// Hyperliquid core perps are USDC-margined; keep them in USDC pairs so USDT
// aggregated feeds never mix USDC/USDT basis spreads into the same price ladder.
fn merge_hyperliquid(
    grouped: &mut BTreeMap<CanonicalCryptoKey, AggregatedInstrument>,
    cat: &aeris_hyperliquid_market_adapter::HyperliquidCatalog,
) {
    for item in cat.instruments.values() {
        if matches!(item.kind, HyperliquidMarketKind::CorePerp) {
            let key = CanonicalCryptoKey::new(&item.wire_coin, "USDC", CryptoMarketKind::Perp);
            if let Some(entry) = grouped.get_mut(&key) {
                entry.hyperliquid = Some(item.wire_coin.clone());
            }
        }
    }
}

fn load_catalog(
    shared: &SharedAggregatedCatalog,
    loaded: CryptoResult<AggregatedCatalog>,
) -> CryptoResult<()> {
    let loaded = loaded?;
    let mut guard = shared
        .write()
        .map_err(|_| CryptoError::Transport("aggregated catalog lock poisoned".into()))?;
    *guard = loaded;
    Ok(())
}

fn resolve_catalog_command(
    worker: &CatalogWorker<'_>,
    catalog: &AggregatedCatalog,
    command: &CryptoCatalogControl,
    selection_generation: &mut u64,
) -> Option<CryptoCatalogEvent> {
    match command {
        CryptoCatalogControl::Search(search) => {
            let result = catalog.search(
                &search.query,
                usize::try_from(search.maximum_results).unwrap_or(50),
                search.consumer_id,
                worker.ws_generation.load(Ordering::Acquire).max(1),
                search.search_generation,
            );
            Some(CryptoCatalogEvent::SearchCompleted(result))
        }
        CryptoCatalogControl::Select(select) => {
            let item = catalog.get(&select.symbol)?.clone();
            *selection_generation = selection_generation.saturating_add(1);
            let venue_id = match item.key.kind {
                CryptoMarketKind::Perp => "AGG-PERP".to_string(),
                CryptoMarketKind::Spot => "AGG-SPOT".to_string(),
            };
            let install = CryptoInstrument {
                instrument_id: item.instrument_id,
                provider_symbol: item.provider_symbol,
                display_symbol: item.display_symbol,
                venue_id,
                quantity_decimals: item.quantity_decimals,
                tick_size_fixed: item.tick_size_fixed,
                is_spot: item.key.kind == CryptoMarketKind::Spot,
                quote_asset: &item.key.quote,
            }
            .install(
                "crypto_agg",
                AGGREGATED_ENTITLEMENT_ID,
                worker.ws_generation.load(Ordering::Acquire),
                *selection_generation,
            );
            Some(CryptoCatalogEvent::SelectionResolved {
                consumer_id: select.consumer_id,
                command_generation: select.selection_generation,
                instrument: install,
            })
        }
    }
}

fn aggregate_catalog_worker<'a>(
    controls: &'a Receiver<CryptoCatalogControl>,
    events: &'a CatalogPublisher<CryptoCatalogEvent>,
    ws_generation: &'a AtomicU64,
    stop: &'a Arc<AtomicBool>,
) -> CatalogWorker<'a> {
    CatalogWorker {
        controls,
        events,
        ws_generation,
        stop,
        provider: "crypto_agg",
    }
}

fn run_catalog(
    worker: &CatalogWorker<'_>,
    shared: &SharedAggregatedCatalog,
    fetch: impl Fn(bool) -> CryptoResult<AggregatedCatalog> + Send,
) {
    thread::scope(|scope| {
        let (start, jobs) = mpsc::sync_channel(1);
        let (finished, replies) = mpsc::sync_channel(1);
        scope.spawn(move || {
            while let Ok(refresh) = jobs.recv() {
                if finished.send(fetch(refresh)).is_err() {
                    return;
                }
            }
        });
        drive_catalog(worker, shared, &start, &replies);
    });
}

fn drive_catalog(
    worker: &CatalogWorker<'_>,
    shared: &SharedAggregatedCatalog,
    start: &SyncSender<bool>,
    replies: &Receiver<CryptoResult<AggregatedCatalog>>,
) {
    let mut next_refresh = Instant::now();
    let mut refreshing = false;
    let mut pending = VecDeque::new();
    let mut selection_generation = 0;
    while !worker.stop.load(Ordering::Acquire) {
        let (loaded, verified) = shared.read().map_or((false, false), |catalog| {
            (!catalog.is_empty(), catalog.can_resolve_selection())
        });
        if !refreshing
            && ((loaded && Instant::now() >= next_refresh) || (!verified && !pending.is_empty()))
        {
            if start.try_send(loaded).is_err() {
                return;
            }
            refreshing = true;
        }

        let failure = replies.try_recv().ok().and_then(|result| {
            refreshing = false;
            next_refresh = Instant::now() + CATALOG_REFRESH_INTERVAL;
            load_catalog(shared, result).err()
        });
        if let Some(error) = &failure
            && publish_catalog_event(
                worker.events,
                CryptoCatalogEvent::RefreshFailed {
                    detail: error.to_string(),
                },
                worker.stop,
            )
        {
            return;
        }
        if answer_catalog_commands(
            worker,
            shared,
            &mut pending,
            &mut selection_generation,
            failure.is_some(),
        ) {
            return;
        }

        let wait = if refreshing {
            CATALOG_COMPLETION_POLL
        } else if loaded {
            next_refresh
                .saturating_duration_since(Instant::now())
                .min(CATALOG_POLL_INTERVAL)
        } else {
            CATALOG_POLL_INTERVAL
        };
        match worker.controls.recv_timeout(wait) {
            Ok(first) => {
                if queue_catalog_batch(worker, &mut pending, first) {
                    return;
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

fn queue_catalog_batch(
    worker: &CatalogWorker<'_>,
    pending: &mut VecDeque<CryptoCatalogControl>,
    first: CryptoCatalogControl,
) -> bool {
    // Coalesce already queued replacements before delivering a ready refresh.
    std::iter::once(first)
        .chain(worker.controls.try_iter().take(COMMAND_CAPACITY - 1))
        .any(|command| {
            queue_catalog_command(pending, command).is_some_and(|old| worker.reject(&old))
        })
}

fn queue_catalog_command(
    pending: &mut VecDeque<CryptoCatalogControl>,
    command: CryptoCatalogControl,
) -> Option<CryptoCatalogControl> {
    if let CryptoCatalogControl::Search(search) = &command
        && !search.startup_resolve
        && search.consumer_id != 0
    {
        pending.retain(|queued| {
            !matches!(queued, CryptoCatalogControl::Search(old)
            if !old.startup_resolve && old.consumer_id == search.consumer_id)
        });
    }
    if pending.len() >= COMMAND_CAPACITY {
        Some(command)
    } else {
        pending.push_back(command);
        None
    }
}

fn answer_catalog_commands(
    worker: &CatalogWorker<'_>,
    shared: &SharedAggregatedCatalog,
    pending: &mut VecDeque<CryptoCatalogControl>,
    selection_generation: &mut u64,
    failed: bool,
) -> bool {
    if pending.is_empty() {
        return false;
    }
    // A retained catalog is useful to the live session even after these terms expire,
    // but it cannot complete a new picker search or authorize an instrument.
    let catalog = shared
        .read()
        .ok()
        .filter(|catalog| catalog.can_resolve_selection());
    if catalog.is_none() && !failed {
        return false;
    }
    while let Some(command) = pending.pop_front() {
        let event = catalog.as_deref().and_then(|catalog| {
            resolve_catalog_command(worker, catalog, &command, selection_generation)
        });
        if event.map_or_else(
            || worker.reject(&command),
            |event| publish_catalog_event(worker.events, event, worker.stop),
        ) {
            return true;
        }
    }
    false
}

/// Live OHLCV accumulator built directly from the aggregated trade stream so
/// candlestick and footprint charts stay in exact sync.
struct AggregatedLiveBar {
    period: BarPeriod,
    current: Option<MarketBar>,
    coverage: BucketCoverage,
    ordering: Option<LiveBucketTrades>,
    closed: VecDeque<(MarketBar, LiveBucketTrades)>,
    dirty: bool,
    last_emit: Instant,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum BucketCoverage {
    /// The worker joined part-way through this bucket.
    Partial,
    /// The REST response has no last trade ID. Merge only prints past receipt.
    History(i64),
    /// The worker observed the transition into this bucket.
    Live,
}

// Only buckets assembled entirely from identifiable trades are eligible for
// reconnect corrections. Losing any IDs disqualifies a bucket for repair.
struct LiveBucketTrades {
    first: (i64, TradeDedupKey),
    last: (i64, TradeDedupKey),
    ids: Option<HashSet<TradeDedupKey>>,
}

impl LiveBucketTrades {
    fn new(ts_nanos: i64, id: &TradeDedupKey) -> Self {
        Self {
            first: (ts_nanos, id.clone()),
            last: (ts_nanos, id.clone()),
            ids: Some(HashSet::from([id.clone()])),
        }
    }

    fn add_live(&mut self, bar: &mut MarketBar, print: CandlePrint<'_>) -> bool {
        if let Some(ids) = self.ids.as_mut() {
            if ids.contains(print.id) {
                return false;
            }
            if ids.len() == TRADE_IDS_PER_REPAIR_BUCKET {
                self.ids = None;
            } else {
                ids.insert(print.id.clone());
            }
        }
        self.add(bar, print);
        true
    }

    fn add(&mut self, bar: &mut MarketBar, print: CandlePrint<'_>) {
        let order = (print.ts_nanos, print.id);
        if order < (self.first.0, &self.first.1) {
            self.first = (print.ts_nanos, print.id.clone());
            bar.open = print.price;
        }
        if order >= (self.last.0, &self.last.1) {
            self.last = (print.ts_nanos, print.id.clone());
            bar.close = print.price;
        }
        bar.source_sequence = print.revision;
        bar.high = bar.high.max(print.price);
        bar.low = bar.low.min(print.price);
        bar.volume = bar.volume.saturating_add(print.quantity);
    }
}

#[derive(Clone, Copy)]
struct CandlePrint<'a> {
    ts_nanos: i64,
    price: i64,
    quantity: i64,
    revision: u64,
    id: &'a TradeDedupKey,
}

impl AggregatedLiveBar {
    fn new(period: BarPeriod) -> Self {
        Self {
            period,
            current: None,
            coverage: BucketCoverage::Partial,
            ordering: None,
            closed: VecDeque::new(),
            dirty: false,
            last_emit: Instant::now()
                .checked_sub(CANDLE_PUBLISH_INTERVAL)
                .unwrap_or_else(Instant::now),
        }
    }

    /// Seeds the bootstrap bucket only. REST is authoritative for this bucket:
    /// its OHLCV does not identify which websocket trade IDs it already includes.
    fn merge_seed(&mut self, seed: MarketBar, received_nanos: i64) {
        let seed_open = seed.exchange_timestamp_unix_nanos;
        if self.coverage == BucketCoverage::Partial
            && self
                .current
                .is_none_or(|bar| bar.exchange_timestamp_unix_nanos == seed_open)
        {
            self.current = Some(seed);
            self.coverage = BucketCoverage::History(received_nanos);
            self.ordering = None;
            self.dirty = false;
        }
    }

    /// Applies one aggregated trade, returning any bars that must be emitted
    /// immediately (a closing revision and a newly opened bar).
    fn on_live_trade(&mut self, print: CandlePrint<'_>) -> Vec<MarketBar> {
        let open_nanos = bucket_open_unix_nanos(print.ts_nanos, self.period);
        let mut immediate = Vec::new();
        let rolled = self.current.is_some();
        if let Some(cur) = &mut self.current {
            if open_nanos < cur.exchange_timestamp_unix_nanos {
                // Late cross-exchange trade from the prior bucket; keep candle
                // open timestamps strictly monotonic.
                return immediate;
            }
            if open_nanos == cur.exchange_timestamp_unix_nanos {
                self.add_to_current(print, false);
                return immediate;
            }
            // Roll over to a newer bar: flush the closing bar first.
            if self.dirty {
                immediate.push(*cur);
            }
            if let Some(ordering) = self.ordering.take()
                && self.coverage == BucketCoverage::Live
                && ordering.ids.is_some()
            {
                if self.closed.len() == CLOSED_BUCKET_REPAIR_LIMIT {
                    drop(self.closed.pop_front());
                }
                self.closed.push_back((*cur, ordering));
            }
        }
        let next = MarketBar {
            source_sequence: print.revision,
            exchange_timestamp_seconds: open_nanos.div_euclid(1_000_000_000),
            exchange_timestamp_unix_nanos: open_nanos,
            open: print.price,
            high: print.price,
            low: print.price,
            close: print.price,
            volume: print.quantity,
        };
        self.current = Some(next);
        self.ordering = Some(LiveBucketTrades::new(print.ts_nanos, print.id));
        self.dirty = false;
        self.last_emit = Instant::now();
        if rolled {
            self.coverage = BucketCoverage::Live;
            immediate.push(next);
        }
        immediate
    }

    fn add_to_current(&mut self, print: CandlePrint<'_>, recovered: bool) {
        let Some(bar) = &mut self.current else { return };
        if bucket_open_unix_nanos(print.ts_nanos, self.period) != bar.exchange_timestamp_unix_nanos
        {
            return;
        }
        if let BucketCoverage::History(received) = self.coverage {
            if print.ts_nanos <= received {
                return;
            }
            // Keep the seed's open even if a post-response print arrives out of order.
            self.ordering.get_or_insert_with(|| LiveBucketTrades {
                first: (received, print.id.clone()),
                last: (received, print.id.clone()),
                ids: Some(HashSet::new()),
            });
        }
        if let Some(ordering) = &mut self.ordering
            && (!recovered || ordering.ids.is_some())
            && ordering.add_live(bar, print)
        {
            self.dirty |= self.coverage != BucketCoverage::Partial;
        }
    }

    fn has_repairable_trades(&self) -> bool {
        self.closed.iter().any(|(_, ordering)| {
            ordering
                .ids
                .as_ref()
                .is_some_and(|ids| ids.len() < TRADE_IDS_PER_REPAIR_BUCKET)
        }) || (self.coverage != BucketCoverage::Partial
            && self
                .ordering
                .as_ref()
                .and_then(|ordering| ordering.ids.as_ref())
                .is_some())
    }

    fn repair_closed(&mut self, print: CandlePrint<'_>) -> Option<(MarketBar, MarketBar)> {
        let open_nanos = bucket_open_unix_nanos(print.ts_nanos, self.period);
        let (bar, ordering) = self
            .closed
            .iter_mut()
            .find(|(bar, _)| bar.exchange_timestamp_unix_nanos == open_nanos)?;
        let ids = ordering.ids.as_mut()?;
        if ids.contains(print.id) {
            return None;
        }
        if ids.len() == TRADE_IDS_PER_REPAIR_BUCKET {
            ordering.ids = None;
            return None;
        }
        ids.insert(print.id.clone());
        let before = *bar;
        ordering.add(bar, print);
        Some((before, *bar))
    }

    #[cfg(test)]
    fn on_trade(&mut self, ts_nanos: i64, price: i64, quantity: i64) -> Vec<MarketBar> {
        let id =
            TradeDedupKey::Numeric(VenueKind::Binance, AggSymbolId(1), ts_nanos.unsigned_abs());
        self.on_live_trade(CandlePrint {
            ts_nanos,
            price,
            quantity,
            revision: ts_nanos.unsigned_abs().saturating_add(1),
            id: &id,
        })
    }
}

/// Aligns a Unix nanosecond timestamp down to the UTC bar open boundary.
fn bucket_open_unix_nanos(ts_nanos: i64, period: BarPeriod) -> i64 {
    const NANOS_PER_SEC: i64 = 1_000_000_000;
    const NANOS_PER_DAY: i64 = 86_400 * NANOS_PER_SEC;
    const NANOS_PER_WEEK: i64 = 7 * NANOS_PER_DAY;
    // 1970-01-01 was a Thursday; adding 3 days aligns Monday 00:00 UTC to 0 mod week.
    const THURSDAY_TO_MONDAY_OFFSET: i64 = 3 * NANOS_PER_DAY;
    match period {
        BarPeriod::Time { seconds } => {
            let dur = i64::from(seconds).saturating_mul(NANOS_PER_SEC).max(1);
            ts_nanos.div_euclid(dur).saturating_mul(dur)
        }
        BarPeriod::Session { days } => {
            let dur = i64::from(days).saturating_mul(NANOS_PER_DAY).max(1);
            ts_nanos.div_euclid(dur).saturating_mul(dur)
        }
        BarPeriod::Week { .. } => {
            let shifted = ts_nanos.saturating_add(THURSDAY_TO_MONDAY_OFFSET);
            shifted
                .div_euclid(NANOS_PER_WEEK)
                .saturating_mul(NANOS_PER_WEEK)
                .saturating_sub(THURSDAY_TO_MONDAY_OFFSET)
        }
        BarPeriod::Month { .. } => {
            let days = ts_nanos.div_euclid(NANOS_PER_DAY);
            let (year, month) = civil_year_month_from_days(days);
            days_from_civil_first_of_month(year, month).saturating_mul(NANOS_PER_DAY)
        }
        BarPeriod::Tick { .. } => ts_nanos,
    }
}

/// Howard Hinnant's civil-from-days algorithm returning `(year, month 1..=12)`.
const fn civil_year_month_from_days(z: i64) -> (i64, i64) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (year, m)
}

/// Howard Hinnant's days-from-civil algorithm for the 1st of `(year, month)`.
const fn days_from_civil_first_of_month(year: i64, month: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Per-instrument aggregated state holding each constituent venue's latest synced book
/// snapshot and trade-built live candles.
struct AggregatedInstrumentState {
    symbol_id: AggSymbolId,
    meta: AggregatedInstrument,
    venue_books: [Option<(LocalOrderBook, Instant)>; VenueKind::COUNT],
    live_bars: BTreeMap<String, AggregatedLiveBar>,
    last_book_publish: Instant,
    book_dirty: bool,
}

impl AggregatedInstrumentState {
    fn new(symbol_id: AggSymbolId, meta: AggregatedInstrument) -> Self {
        Self {
            symbol_id,
            meta,
            venue_books: std::array::from_fn(|_| None),
            live_bars: BTreeMap::new(),
            last_book_publish: Instant::now()
                .checked_sub(BOOK_PUBLISH_INTERVAL)
                .unwrap_or_else(Instant::now),
            book_dirty: false,
        }
    }

    fn sync_candle_intervals(&mut self, demand: &CryptoDemand, seeds: &SharedFormingSeeds) {
        let mut wanted = BTreeSet::new();
        for c in &demand.candles {
            if c.instrument.provider_symbol == self.meta.provider_symbol {
                wanted.insert(c.interval.clone());
            }
        }
        self.live_bars.retain(|iv, _| {
            if wanted.contains(iv) {
                return true;
            }
            if let Ok(mut guard) = seeds.write() {
                guard.remove(&(self.meta.provider_symbol.clone(), iv.clone()));
            }
            false
        });
        for iv in wanted {
            if !self.live_bars.contains_key(&iv)
                && let Some(period) = period_for_binance_interval(&iv)
            {
                self.live_bars.insert(iv, AggregatedLiveBar::new(period));
            }
        }
    }

    fn apply_forming_seeds(&mut self, seeds: &SharedFormingSeeds, generation: u64, now_nanos: i64) {
        if self.live_bars.is_empty() {
            return;
        }
        let Ok(guard) = seeds.read() else {
            return;
        };
        for (interval, bar_state) in &mut self.live_bars {
            if let Some(seed) = guard.get(&(self.meta.provider_symbol.clone(), interval.clone()))
                && let Some((bar, received_nanos)) = seed.current_bar(
                    generation,
                    bucket_open_unix_nanos(now_nanos, bar_state.period),
                )
            {
                bar_state.merge_seed(bar, received_nanos);
            }
        }
    }

    fn record_trade(
        &mut self,
        venue_connected_nanos: i64,
        trade: &MarketTrade,
        id: &TradeDedupKey,
        candle_batcher: &mut CryptoCandleBatcher<'_>,
    ) {
        if self.live_bars.is_empty() {
            return;
        }
        let ts_nanos = trade
            .metadata
            .timestamps
            .exchange_unix_nanos
            .unwrap_or(trade.metadata.timestamps.received_unix_nanos);
        if !is_live_bar_trade(venue_connected_nanos, ts_nanos) {
            return;
        }
        for (interval, bar_state) in &mut self.live_bars {
            let print = CandlePrint {
                ts_nanos,
                price: trade.price,
                quantity: trade.quantity,
                revision: trade.metadata.source_sequence,
                id,
            };
            for bar in bar_state.on_live_trade(print) {
                candle_batcher.push((self.meta.provider_symbol.clone(), interval.clone(), bar));
            }
        }
    }

    fn repair_trade(
        &mut self,
        trade: &MarketTrade,
        id: &TradeDedupKey,
        revision: u64,
        repairs: &mut BTreeMap<(String, i64), (MarketBar, MarketBar)>,
    ) {
        let Some(ts_nanos) = trade.metadata.timestamps.exchange_unix_nanos else {
            return;
        };
        let print = CandlePrint {
            ts_nanos,
            price: snap_price_to_tick(trade.price, self.meta.tick_size_fixed),
            quantity: trade.quantity,
            revision,
            id,
        };
        for (interval, bar_state) in &mut self.live_bars {
            bar_state.add_to_current(print, true);
            if let Some((before, after)) = bar_state.repair_closed(print) {
                repairs
                    .entry((interval.clone(), before.exchange_timestamp_unix_nanos))
                    .and_modify(|(_, latest)| *latest = after)
                    .or_insert((before, after));
            }
        }
    }

    fn flush_dirty_candles(&mut self, now: Instant, candle_batcher: &mut CryptoCandleBatcher<'_>) {
        for (interval, bar_state) in &mut self.live_bars {
            if bar_state.dirty
                && now.saturating_duration_since(bar_state.last_emit) >= CANDLE_PUBLISH_INTERVAL
                && let Some(bar) = bar_state.current
            {
                candle_batcher.push((self.meta.provider_symbol.clone(), interval.clone(), bar));
                bar_state.dirty = false;
                bar_state.last_emit = now;
            }
        }
    }

    fn clear_lane_book(&mut self, lane: VenueLane) {
        let owns_book = match lane {
            VenueLane::BinanceFuturesPublic => {
                matches!(self.meta.binance, Some((BinanceMarketKind::UsdmPerp, _)))
            }
            VenueLane::BinanceSpot => {
                matches!(self.meta.binance, Some((BinanceMarketKind::Spot, _)))
            }
            VenueLane::BinanceFuturesMarket => false,
            VenueLane::BybitLinear => {
                matches!(self.meta.bybit, Some((BybitMarketKind::Linear, _)))
            }
            VenueLane::BybitSpot => matches!(self.meta.bybit, Some((BybitMarketKind::Spot, _))),
            VenueLane::OkxPublic => self.meta.okx.is_some(),
            VenueLane::CoinbaseSpot => self.meta.coinbase.is_some(),
            VenueLane::Hyperliquid => self.meta.hyperliquid.is_some(),
        };
        if owns_book && self.venue_books[lane.venue().index()].take().is_some() {
            self.book_dirty = true;
        }
    }

    fn healthy_books(&self, now: Instant) -> Vec<&LocalOrderBook> {
        let mut out = Vec::with_capacity(VenueKind::COUNT);
        for slot in self.venue_books.iter().flatten() {
            let (book, updated_at) = slot;
            if book.is_synced() && now.saturating_duration_since(*updated_at) <= VENUE_STALE_TIMEOUT
            {
                out.push(book);
            }
        }
        out
    }
}

/// Whether a venue trade belongs in the live candles. Only the replayed snapshot a venue sends
/// on subscribe is excluded: covering history already holds those prints. Every other trade
/// is a real fill on the same market kind, however late our processing or far its price moved,
/// so neither arrival lag nor its distance from another venue's price rejects it.
fn is_live_bar_trade(venue_connected_nanos: i64, exchange_nanos: i64) -> bool {
    venue_connected_nanos <= 0
        || exchange_nanos.saturating_add(SNAPSHOT_GRACE_NANOS) >= venue_connected_nanos
}

/// Quantizes a constituent venue's trade price onto the aggregated instrument's
/// canonical tick grid (nearest tick, clamped to at least one tick for positive prices)
/// so trades, live candles, and the merged order book share one price increment.
fn snap_price_to_tick(price: i64, tick_size: i64) -> i64 {
    let tick = i128::from(tick_size.max(1));
    let value = i128::from(price);
    if value <= 0 {
        return price;
    }
    let snapped = ((value + tick / 2) / tick).saturating_mul(tick).max(tick);
    i64::try_from(snapped).unwrap_or(price)
}

fn restamp_trade(
    mut trade: MarketTrade,
    venue: VenueKind,
    instrument_id: &str,
    tick_size: i64,
    generation: u64,
    seq: u64,
) -> MarketTrade {
    trade.metadata.provider_id = "crypto_agg".to_string();
    trade.metadata.instrument_id = instrument_id.to_string();
    trade.metadata.entitlement_id = AGGREGATED_ENTITLEMENT_ID.to_string();
    trade.metadata.session_generation = generation;
    trade.metadata.source_sequence = seq;
    trade.trade_id = format!("{}:{}", venue.prefix(), trade.trade_id);
    trade.price = snap_price_to_tick(trade.price, tick_size);
    trade
}

fn materialize_venue_trade(
    venue: VenueKind,
    item: &VenueTradeItem,
    instrument_id: &str,
    tick_size: i64,
    generation: u64,
    seq: u64,
) -> Option<MarketTrade> {
    let trade = MarketTrade {
        metadata: EventMetadata {
            provider_id: "crypto_agg".to_string(),
            instrument_id: instrument_id.to_string(),
            entitlement_id: AGGREGATED_ENTITLEMENT_ID.to_string(),
            source_sequence: seq,
            session_generation: generation,
            timestamps: QualifiedTimestamp {
                exchange_unix_nanos: Some(item.exchange_unix_nanos),
                provider_unix_nanos: Some(item.exchange_unix_nanos),
                received_unix_nanos: item.received_unix_nanos,
            },
        },
        trade_id: item.trade_id.format_prefixed(venue),
        price: snap_price_to_tick(item.price, tick_size),
        quantity: item.quantity,
        aggressor: item.aggressor,
    };
    trade.validate().ok()?;
    Some(trade)
}

fn build_venue_targets(
    states: &BTreeMap<String, AggregatedInstrumentState>,
) -> BTreeMap<VenueLane, VenueLaneTargets> {
    let mut targets: BTreeMap<VenueLane, VenueLaneTargets> = BTreeMap::new();
    let mut add = |lane, symbol: &str, target| {
        targets
            .entry(lane)
            .or_default()
            .symbols
            .insert(symbol.to_owned(), target);
    };
    for state in states.values() {
        let base_target = VenueSymbolTarget {
            symbol_id: state.symbol_id,
            ct_val_fixed: ONE_FIXED,
            is_perp: state.meta.key.kind == CryptoMarketKind::Perp,
        };
        if let Some((kind, sym)) = &state.meta.binance {
            match kind {
                BinanceMarketKind::UsdmPerp => {
                    add(VenueLane::BinanceFuturesMarket, sym, base_target);
                    add(VenueLane::BinanceFuturesPublic, sym, base_target);
                }
                BinanceMarketKind::Spot => {
                    add(VenueLane::BinanceSpot, sym, base_target);
                }
            }
        }
        if let Some((kind, sym)) = &state.meta.bybit {
            let lane = match kind {
                BybitMarketKind::Linear => VenueLane::BybitLinear,
                BybitMarketKind::Spot => VenueLane::BybitSpot,
            };
            add(lane, sym, base_target);
        }
        if let Some((kind, inst_id, ct_val)) = &state.meta.okx {
            add(
                VenueLane::OkxPublic,
                inst_id,
                VenueSymbolTarget {
                    symbol_id: state.symbol_id,
                    ct_val_fixed: *ct_val,
                    is_perp: *kind == OkxMarketKind::Swap,
                },
            );
        }
        if let Some(product_id) = &state.meta.coinbase {
            add(VenueLane::CoinbaseSpot, product_id, base_target);
        }
        if let Some(coin) = &state.meta.hyperliquid {
            add(VenueLane::Hyperliquid, coin, base_target);
        }
    }
    targets
}

struct AggregateResources<'a> {
    catalog: &'a SharedAggregatedCatalog,
    catalogs: &'a SharedCryptoCatalogs,
    seeds: &'a SharedFormingSeeds,
    liquidations: &'a Arc<SharedLiquidationLedgers>,
}

struct AggregateSession<'a> {
    sink: ProviderEventSink,
    events: &'a CryptoEventSender,
    wake: &'a ProviderCoordinatorWake,
    stop: &'a Arc<AtomicBool>,
    generation: u64,
    states: BTreeMap<String, AggregatedInstrumentState>,
    by_symbol_id: BTreeMap<AggSymbolId, String>,
    next_symbol_id: u32,
    dedup: TradeDedupRing<TradeDedupKey>,
    trade_batcher: CryptoTradeBatcher,
    candle_batcher: CryptoCandleBatcher<'a>,
    connectivity: AggregateConnectivity,
    initial_connect_deadline: Option<Instant>,
    backfilled_binance: BTreeSet<String>,
    backfilled_coinbase: BTreeSet<String>,
    backfilled_okx_liqs: BTreeSet<String>,
    backfill_tx: SyncSender<BackfillResultBatch>,
    backfill_rx: Receiver<BackfillResultBatch>,
    backfill_inflight: Arc<AtomicBool>,
    backfill_pending: bool,
    seq: u64,
}

enum SessionEnd {
    Terminate,
    Idle,
    Reconnect(ProviderEventSink),
    Failed,
}

fn run_realtime(
    controls: &Receiver<CryptoRealtimeControl>,
    events: &CryptoEventSender,
    stop: &Arc<AtomicBool>,
    ws_generation: &Arc<AtomicU64>,
    wake: &ProviderCoordinatorWake,
    resources: &AggregateResources<'_>,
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

        let (mut pool, ingress_rx) = VenuePool::new(
            Arc::clone(stop),
            Arc::clone(resources.liquidations),
            generation,
        );
        let mut session = AggregateSession::new(sink, events, wake, stop, generation);
        let end = session.drive(controls, &mut demand, resources, &mut pool, &ingress_rx);
        pool.shutdown(ingress_rx);
        match end {
            SessionEnd::Terminate => return,
            SessionEnd::Reconnect(next) => reconnect = Some(next),
            SessionEnd::Failed if !stop.load(Ordering::Acquire) => {
                for event in [
                    CryptoRealtimeEvent::Recovering(generation),
                    CryptoRealtimeEvent::Disconnected(generation),
                ] {
                    if !emit_lifecycle(sink, events, event, wake, stop) {
                        return;
                    }
                }
            }
            SessionEnd::Idle | SessionEnd::Failed => {}
        }
    }
}

impl<'a> AggregateSession<'a> {
    fn new(
        sink: ProviderEventSink,
        events: &'a CryptoEventSender,
        wake: &'a ProviderCoordinatorWake,
        stop: &'a Arc<AtomicBool>,
        generation: u64,
    ) -> Self {
        let (backfill_tx, backfill_rx) = mpsc::sync_channel::<BackfillResultBatch>(32);
        Self {
            sink,
            events,
            wake,
            stop,
            generation,
            backfill_tx,
            backfill_rx,
            states: BTreeMap::new(),
            by_symbol_id: BTreeMap::new(),
            next_symbol_id: 1,
            dedup: TradeDedupRing::new(TRADE_DEDUP_CAPACITY),
            trade_batcher: CryptoTradeBatcher::new(),
            candle_batcher: CryptoCandleBatcher::new(sink, events, wake, generation),
            connectivity: AggregateConnectivity::default(),
            backfilled_binance: BTreeSet::new(),
            backfilled_coinbase: BTreeSet::new(),
            backfilled_okx_liqs: BTreeSet::new(),
            backfill_inflight: Arc::new(AtomicBool::new(false)),
            seq: 0,
            backfill_pending: false,
            initial_connect_deadline: None,
        }
    }

    fn drive(
        &mut self,
        controls: &Receiver<CryptoRealtimeControl>,
        demand: &mut CryptoDemand,
        resources: &AggregateResources<'_>,
        pool: &mut VenuePool,
        ingress_rx: &Receiver<VenueIngress>,
    ) -> SessionEnd {
        let mut demand_dirty = true;
        loop {
            if self.stop.load(Ordering::Acquire) {
                return SessionEnd::Terminate;
            }
            while let Ok(control) = controls.try_recv() {
                match control {
                    CryptoRealtimeControl::Connect(next) => return SessionEnd::Reconnect(next),
                    CryptoRealtimeControl::Stop => return SessionEnd::Idle,
                    CryptoRealtimeControl::Subscribe(next) => {
                        *demand = next;
                        demand_dirty = true;
                    }
                }
            }
            if demand_dirty {
                self.reconcile(demand, resources, pool);
                demand_dirty = false;
            }
            let mut next = match ingress_rx.recv_timeout(AGGREGATOR_POLL_TIMEOUT) {
                Ok(msg) => Some(msg),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return SessionEnd::Failed,
            };
            let now_nanos = now_unix_nanos();
            for state in self.states.values_mut() {
                state.apply_forming_seeds(resources.seeds, self.generation, now_nanos);
            }
            while let Some(msg) = next {
                if !self.handle_venue_ingress(msg) {
                    return SessionEnd::Terminate;
                }
                next = ingress_rx.try_recv().ok();
            }
            let now = Instant::now();
            if let Some(end) = self.check_connection(now, resources.seeds) {
                return end;
            }
            self.drain_backfill(demand);
            if self.backfill_pending && !self.backfill_inflight.load(Ordering::Acquire) {
                self.schedule_background_rest_sync(demand, resources.liquidations);
                self.backfill_pending = false;
            }
            self.flush(now);
        }
    }

    fn reconcile(
        &mut self,
        demand: &CryptoDemand,
        resources: &AggregateResources<'_>,
        pool: &mut VenuePool,
    ) {
        let AggregateResources {
            catalog: shared_catalog,
            catalogs: shared_catalogs,
            seeds: shared_seeds,
            ..
        } = *resources;
        let needed_keys = collect_needed_keys(demand);
        self.states.retain(|key, state| {
            if needed_keys.contains(key) {
                return true;
            }
            if let Ok(mut guard) = shared_seeds.write() {
                for interval in state.live_bars.keys() {
                    guard.remove(&(key.clone(), interval.clone()));
                }
            }
            false
        });
        self.by_symbol_id.retain(|_, sym| needed_keys.contains(sym));
        if !needed_keys.is_empty()
            && shared_catalog.read().is_ok_and(|cat| cat.is_empty())
            && let Ok(loaded) = fetch_combined_catalog(shared_catalogs, false)
            && let Ok(mut guard) = shared_catalog.write()
            && guard.is_empty()
        {
            *guard = loaded;
        }
        if let Ok(cat) = shared_catalog.read() {
            for key in &needed_keys {
                if !self.states.contains_key(key)
                    && let Some(meta) = cat.get(key)
                {
                    let symbol_id = AggSymbolId(self.next_symbol_id);
                    self.next_symbol_id = self.next_symbol_id.saturating_add(1).max(1);
                    self.by_symbol_id.insert(symbol_id, key.clone());
                    self.states.insert(
                        key.clone(),
                        AggregatedInstrumentState::new(symbol_id, meta.clone()),
                    );
                }
            }
        }
        for state in self.states.values_mut() {
            state.sync_candle_intervals(demand, shared_seeds);
        }
        self.candle_batcher.retain_demand(demand);

        // Reconcile per-venue worker targets without blocking on network I/O.
        pool.reconcile_targets(build_venue_targets(&self.states));
        if self.states.is_empty() {
            self.connectivity.on_demand_cleared();
            self.initial_connect_deadline = None;
        } else if !self.connectivity.is_connected() && self.initial_connect_deadline.is_none() {
            self.initial_connect_deadline = Some(Instant::now() + INITIAL_CONNECT_TIMEOUT);
        }
        self.backfill_pending = true;
    }

    fn check_connection(&mut self, now: Instant, seeds: &SharedFormingSeeds) -> Option<SessionEnd> {
        let Self {
            sink,
            events,
            wake,
            stop,
            generation,
            ..
        } = *self;
        // Emit Recovering only when ALL active venues are down continuously past the grace
        // window. Individual venue drops stay isolated with zero chart interruption.

        if self
            .connectivity
            .poll_recovery(!self.states.is_empty(), now)
        {
            diagnostic!(
                "Aeris aggregated feed entering recovery at generation {generation}: all active venues down past grace window"
            );
            self.trade_batcher.clear();
            self.candle_batcher.clear();
            if let Ok(mut guard) = seeds.write() {
                guard.clear();
            }
            for state in self.states.values_mut() {
                for bar in state.live_bars.values_mut() {
                    bar.current = None;
                    bar.coverage = BucketCoverage::Partial;
                    bar.ordering = None;
                    bar.dirty = false;
                }
            }
            if !emit_lifecycle(
                sink,
                events,
                CryptoRealtimeEvent::Recovering(generation),
                wake,
                stop,
            ) {
                return Some(SessionEnd::Terminate);
            }
        }
        if !self.connectivity.is_connected()
            && !self.states.is_empty()
            && self
                .initial_connect_deadline
                .is_some_and(|deadline| now >= deadline)
        {
            diagnostic!(
                "Aeris aggregated feed initial connect timed out at generation {generation}: no constituent venue connected"
            );
            return Some(SessionEnd::Failed);
        }
        None
    }

    fn drain_backfill(&mut self, demand: &CryptoDemand) {
        let Self {
            sink,
            events,
            wake,
            generation,
            ..
        } = *self;
        // Drain background REST trade backfill batches with single-owner self.dedup + batching.
        while let Ok(batch_msg) = self.backfill_rx.try_recv() {
            if let Some(provider_symbol) = self.by_symbol_id.get(&batch_msg.symbol_id)
                && let Some(state) = self.states.get_mut(provider_symbol)
            {
                let wants_tape = demand
                    .trades
                    .iter()
                    .any(|requested| requested.provider_symbol == *provider_symbol);
                let mut repairs = BTreeMap::new();
                for (dedup_key, raw_trade) in batch_msg.items {
                    self.seq = self.seq.saturating_add(1).max(1);
                    state.repair_trade(&raw_trade, &dedup_key, self.seq, &mut repairs);
                    if wants_tape && self.dedup.insert(dedup_key) {
                        let stamped = restamp_trade(
                            raw_trade,
                            batch_msg.venue,
                            &state.meta.instrument_id,
                            state.meta.tick_size_fixed,
                            generation,
                            self.seq,
                        );
                        self.trade_batcher
                            .push(stamped, sink, events, wake, generation);
                    }
                }
                for ((interval, _), (before, after)) in repairs {
                    emit_data(
                        sink,
                        events,
                        CryptoRealtimeEvent::CandleRepair(
                            generation,
                            ProviderCandleRepair {
                                symbol: ProviderCandleSymbol {
                                    coin: provider_symbol.clone(),
                                    interval,
                                },
                                before,
                                after,
                            },
                        ),
                        wake,
                    );
                }
            }
        }
    }

    fn flush(&mut self, now: Instant) {
        let Self {
            sink,
            events,
            wake,
            generation,
            ..
        } = *self;
        // Flush trade-built aggregated candles (30fps), merged order books (10fps),
        // and any due trade/candle batches.
        let received_nanos = now_unix_nanos();
        for state in self.states.values_mut() {
            state.flush_dirty_candles(now, &mut self.candle_batcher);
            if !state.book_dirty
                || now.saturating_duration_since(state.last_book_publish) < BOOK_PUBLISH_INTERVAL
            {
                continue;
            }
            let healthy = state.healthy_books(now);
            if healthy.is_empty() {
                continue;
            }
            self.seq = self.seq.saturating_add(1).max(1);
            let metadata = EventMetadata {
                provider_id: "crypto_agg".to_string(),
                instrument_id: state.meta.instrument_id.clone(),
                entitlement_id: AGGREGATED_ENTITLEMENT_ID.to_string(),
                source_sequence: self.seq,
                session_generation: generation,
                timestamps: QualifiedTimestamp {
                    exchange_unix_nanos: Some(received_nanos),
                    provider_unix_nanos: Some(received_nanos),
                    received_unix_nanos: received_nanos,
                },
            };
            if let Ok(snapshot) = merge_books(
                healthy,
                state.meta.tick_size_fixed.max(1),
                MAXIMUM_AGGREGATED_BOOK_LEVELS,
                metadata.clone(),
            ) {
                publish_book(snapshot, metadata, sink, events, wake, generation);
            }
            state.last_book_publish = now;
            state.book_dirty = false;
        }

        self.trade_batcher.flush_due(sink, events, wake, generation);
        self.candle_batcher.flush();
    }

    fn accept_trade(&mut self, venue: VenueKind, item: &VenueTradeItem) {
        let Self {
            sink,
            events,
            wake,
            generation,
            ..
        } = *self;
        let Some(provider_symbol) = self.by_symbol_id.get(&item.symbol_id) else {
            return;
        };
        let Some(state) = self.states.get_mut(provider_symbol) else {
            return;
        };
        if !self.dedup.insert(item.dedup_key.clone()) {
            return;
        }
        self.seq = self.seq.saturating_add(1).max(1);
        if let Some(trade) = materialize_venue_trade(
            venue,
            item,
            &state.meta.instrument_id,
            state.meta.tick_size_fixed,
            generation,
            self.seq,
        ) {
            state.record_trade(
                item.subscribed_unix_nanos,
                &trade,
                &item.dedup_key,
                &mut self.candle_batcher,
            );
            self.trade_batcher
                .push(trade, sink, events, wake, generation);
        }
    }

    fn handle_venue_ingress(&mut self, msg: VenueIngress) -> bool {
        match msg {
            VenueIngress::Connected { lane } => return self.connected(lane),
            VenueIngress::Disconnected { lane } => {
                self.connectivity.on_lane_disconnected(
                    lane,
                    !self.states.is_empty(),
                    Instant::now(),
                );
                for state in self.states.values_mut() {
                    state.clear_lane_book(lane);
                }
            }
            VenueIngress::Trades { venue, items } => {
                for item in items {
                    self.accept_trade(venue, &item);
                }
            }
            VenueIngress::BookSnapshot {
                venue,
                symbol_id,
                book,
                updated_at,
            } => {
                if let Some(provider_symbol) = self.by_symbol_id.get(&symbol_id)
                    && let Some(state) = self.states.get_mut(provider_symbol)
                {
                    state.venue_books[venue.index()] = Some((book, updated_at));
                    state.book_dirty = true;
                }
            }
            VenueIngress::BookCleared { venue, symbol_id } => {
                if let Some(provider_symbol) = self.by_symbol_id.get(&symbol_id)
                    && let Some(state) = self.states.get_mut(provider_symbol)
                    && state.venue_books[venue.index()].take().is_some()
                {
                    state.book_dirty = true;
                }
            }
        }
        true
    }
    fn connected(&mut self, lane: VenueLane) -> bool {
        let Self {
            sink,
            events,
            wake,
            stop,
            generation,
            ..
        } = *self;
        if self.connectivity.on_lane_connected(lane) == Some(ConnectivityAction::EmitConnected) {
            self.initial_connect_deadline = None;
            self.backfilled_binance.clear();
            self.backfilled_coinbase.clear();
            if !emit_lifecycle(
                sink,
                events,
                CryptoRealtimeEvent::Connected(generation),
                wake,
                stop,
            ) {
                return false;
            }
        } else {
            // Single venue reconnected while peers stayed live: refill only that venue's
            // recent prints via background REST backfill without flashing Recovering.
            match lane {
                VenueLane::BinanceFuturesMarket => {
                    self.backfilled_binance.retain(|sym| {
                        !self.states.get(sym).is_some_and(|s| {
                            matches!(s.meta.binance, Some((BinanceMarketKind::UsdmPerp, _)))
                        })
                    });
                }
                VenueLane::BinanceSpot => {
                    self.backfilled_binance.retain(|sym| {
                        !self.states.get(sym).is_some_and(|s| {
                            matches!(s.meta.binance, Some((BinanceMarketKind::Spot, _)))
                        })
                    });
                }
                VenueLane::CoinbaseSpot => {
                    self.backfilled_coinbase.clear();
                }
                _ => {}
            }
        }
        self.backfill_pending = true;
        true
    }
}

fn publish_book(
    snapshot: aeris_market_data::DepthSnapshot,
    metadata: EventMetadata,
    sink: ProviderEventSink,
    events: &CryptoEventSender,
    wake: &ProviderCoordinatorWake,
    generation: u64,
) {
    let quote = aeris_market_data::TopOfBookQuote {
        metadata,
        bid: snapshot
            .bids
            .first()
            .map(|l| aeris_market_data::QuoteLevel {
                price: l.price,
                quantity: Some(l.quantity),
                order_count: l.order_count,
            }),
        ask: snapshot
            .asks
            .first()
            .map(|l| aeris_market_data::QuoteLevel {
                price: l.price,
                quantity: Some(l.quantity),
                order_count: l.order_count,
            }),
    };
    emit_data(
        sink,
        events,
        CryptoRealtimeEvent::Depth(generation, snapshot),
        wake,
    );
    if quote.bid.is_some() || quote.ask.is_some() {
        emit_data(
            sink,
            events,
            CryptoRealtimeEvent::Quote(generation, quote),
            wake,
        );
    }
}

struct BackfillResultBatch {
    symbol_id: AggSymbolId,
    venue: VenueKind,
    items: Vec<(TradeDedupKey, MarketTrade)>,
}

fn collect_needed_keys(demand: &CryptoDemand) -> BTreeSet<String> {
    let mut needed_keys = BTreeSet::new();
    for c in &demand.candles {
        needed_keys.insert(c.instrument.provider_symbol.clone());
    }
    for i in demand
        .trades
        .iter()
        .chain(&demand.quotes)
        .chain(&demand.books)
    {
        needed_keys.insert(i.provider_symbol.clone());
    }
    needed_keys
}

impl AggregateSession<'_> {
    fn schedule_background_rest_sync(
        &mut self,
        demand: &CryptoDemand,
        shared_liquidations: &Arc<SharedLiquidationLedgers>,
    ) {
        let Self {
            states,
            connectivity,
            backfilled_binance,
            backfilled_coinbase,
            backfilled_okx_liqs,
            backfill_inflight,
            ..
        } = self;
        backfilled_binance.retain(|sym| wants_trade_backfill(demand, sym));
        backfilled_coinbase.retain(|sym| wants_trade_backfill(demand, sym));
        backfilled_okx_liqs.retain(|sym| states.contains_key(sym));

        let (trade_jobs, marked_binance, marked_coinbase) = collect_trade_backfill_jobs(
            demand,
            states,
            connectivity,
            backfilled_binance,
            backfilled_coinbase,
        );
        let (marked_okx_liqs, okx_liq_jobs) =
            liquidation_jobs(states, connectivity, backfilled_okx_liqs);
        if trade_jobs.is_empty() && okx_liq_jobs.is_empty() {
            return;
        }

        let mut unmark = || {
            unmark_backfill_pass(
                backfilled_binance,
                backfilled_coinbase,
                backfilled_okx_liqs,
                &marked_binance,
                &marked_coinbase,
                &marked_okx_liqs,
            );
        };
        if backfill_inflight
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            unmark();
            return;
        }

        let tx = self.backfill_tx.clone();
        let liq_ledgers = Arc::clone(shared_liquidations);
        let stop_flag = Arc::clone(self.stop);
        let inflight_flag = Arc::clone(backfill_inflight);
        let generation = self.generation;
        let spawned = thread::Builder::new()
            .name("aeris-crypto-agg-backfill".to_string())
            .spawn(move || {
                run_background_rest_sync(
                    okx_liq_jobs,
                    trade_jobs,
                    generation,
                    &liq_ledgers,
                    &tx,
                    &stop_flag,
                );
                inflight_flag.store(false, Ordering::Release);
            });
        if let Err(error) = spawned {
            backfill_inflight.store(false, Ordering::Release);
            diagnostic!("Aeris aggregated history backfill could not start: {error}");
            unmark();
        }
    }
}
fn liquidation_jobs(
    states: &BTreeMap<String, AggregatedInstrumentState>,
    connectivity: &AggregateConnectivity,
    backfilled_okx_liqs: &mut BTreeSet<String>,
) -> (Vec<String>, Vec<(String, f64)>) {
    let mut marked_okx_liqs = Vec::new();
    let mut okx_liq_jobs = Vec::new();
    if connectivity.is_lane_open(VenueLane::OkxPublic) {
        for (key, state) in states {
            if !backfilled_okx_liqs.insert(key.clone()) {
                continue;
            }
            marked_okx_liqs.push(key.clone());
            if let Some((OkxMarketKind::Swap, inst_id, ct)) = &state.meta.okx {
                okx_liq_jobs.push((
                    inst_id.clone(),
                    aeris_okx_market_adapter::liquidations::ct_val_scale(*ct),
                ));
            }
        }
    }
    (marked_okx_liqs, okx_liq_jobs)
}

fn collect_trade_backfill_jobs(
    demand: &CryptoDemand,
    states: &BTreeMap<String, AggregatedInstrumentState>,
    connectivity: &AggregateConnectivity,
    backfilled_binance: &mut BTreeSet<String>,
    backfilled_coinbase: &mut BTreeSet<String>,
) -> (Vec<TradeBackfillJob>, Vec<String>, Vec<String>) {
    let binance_fut_open = connectivity.is_lane_open(VenueLane::BinanceFuturesMarket);
    let binance_spot_open = connectivity.is_lane_open(VenueLane::BinanceSpot);
    let coinbase_open = connectivity.is_lane_open(VenueLane::CoinbaseSpot);
    let mut trade_jobs = Vec::new();
    let mut marked_binance = Vec::new();
    let mut marked_coinbase = Vec::new();

    for (symbol, state) in states {
        if !demand
            .trades
            .iter()
            .any(|trade| trade.provider_symbol == *symbol)
            && !state
                .live_bars
                .values()
                .any(AggregatedLiveBar::has_repairable_trades)
        {
            continue;
        }
        let want_binance = state.meta.binance.as_ref().and_then(|(kind, wire)| {
            let lane_open = match kind {
                BinanceMarketKind::UsdmPerp => binance_fut_open,
                BinanceMarketKind::Spot => binance_spot_open,
            };
            if lane_open && backfilled_binance.insert(symbol.clone()) {
                marked_binance.push(symbol.clone());
                Some((*kind, wire.clone()))
            } else {
                None
            }
        });
        let want_coinbase = if coinbase_open {
            state.meta.coinbase.as_ref().and_then(|product_id| {
                if backfilled_coinbase.insert(symbol.clone()) {
                    marked_coinbase.push(symbol.clone());
                    Some(product_id.clone())
                } else {
                    None
                }
            })
        } else {
            None
        };
        if want_binance.is_some() || want_coinbase.is_some() {
            trade_jobs.push(TradeBackfillJob {
                symbol_id: state.symbol_id,
                instrument_id: state.meta.instrument_id.clone(),
                binance: want_binance,
                coinbase: want_coinbase,
            });
        }
    }
    (trade_jobs, marked_binance, marked_coinbase)
}

fn wants_trade_backfill(demand: &CryptoDemand, symbol: &str) -> bool {
    demand
        .trades
        .iter()
        .any(|trade| trade.provider_symbol == symbol)
        || demand
            .candles
            .iter()
            .any(|candle| candle.instrument.provider_symbol == symbol)
}

fn unmark_backfill_pass(
    backfilled_binance: &mut BTreeSet<String>,
    backfilled_coinbase: &mut BTreeSet<String>,
    backfilled_okx_liqs: &mut BTreeSet<String>,
    marked_binance: &[String],
    marked_coinbase: &[String],
    marked_okx_liqs: &[String],
) {
    for symbol in marked_binance {
        backfilled_binance.remove(symbol);
    }
    for symbol in marked_coinbase {
        backfilled_coinbase.remove(symbol);
    }
    for key in marked_okx_liqs {
        backfilled_okx_liqs.remove(key);
    }
}

struct TradeBackfillJob {
    symbol_id: AggSymbolId,
    instrument_id: String,
    binance: Option<(BinanceMarketKind, String)>,
    coinbase: Option<String>,
}

fn run_background_rest_sync(
    okx_liq_jobs: Vec<(String, f64)>,
    trade_jobs: Vec<TradeBackfillJob>,
    generation: u64,
    liq_ledgers: &Arc<SharedLiquidationLedgers>,
    tx: &SyncSender<BackfillResultBatch>,
    stop_flag: &Arc<AtomicBool>,
) {
    for (inst_id, ct_scale) in okx_liq_jobs {
        if stop_flag.load(Ordering::Acquire) {
            return;
        }
        if let Ok(rest_events) =
            aeris_okx_market_adapter::liquidations::fetch_swap_liquidations_rest(
                &inst_id, ct_scale, stop_flag,
            )
        {
            for ev in rest_events {
                liq_ledgers.okx.record(&inst_id, ev);
            }
        }
    }
    if !trade_jobs.is_empty() {
        let mut clients = BackfillClients::default();
        clients.fetch(trade_jobs, generation, tx, stop_flag);
    }
}

#[derive(Default)]
struct BackfillClients {
    binance: BinanceHttpClient,
    coinbase: CoinbaseHttpClient,
}

impl BackfillClients {
    fn fetch(
        &mut self,
        trade_jobs: Vec<TradeBackfillJob>,
        generation: u64,
        tx: &SyncSender<BackfillResultBatch>,
        stop_flag: &Arc<AtomicBool>,
    ) {
        const BACKFILL_PAGES: usize = 3;
        let mut seq = 1u64;
        for job in trade_jobs {
            let symbol_id = job.symbol_id;
            let instrument_id = &job.instrument_id;
            if stop_flag.load(Ordering::Acquire) {
                return;
            }
            if let Some((kind, wire_symbol)) = &job.binance
                && let Ok(trades) = self.binance.fetch_recent_agg_trades(
                    aeris_binance_market_adapter::http::TradeBackfill {
                        kind: *kind,
                        wire_symbol,
                        instrument_id,
                        entitlement_id: AGGREGATED_ENTITLEMENT_ID,
                        session_generation: generation,
                        next_sequence: &mut seq,
                        received_unix_nanos: now_unix_nanos(),
                        max_pages: BACKFILL_PAGES,
                    },
                    BinanceHttpConfig {
                        timeout: AGGREGATED_VENUE_TIMEOUT,
                        ..BinanceHttpConfig::default()
                    },
                    stop_flag,
                )
            {
                let items = trades.into_iter().map(|(agg_id, raw_trade)| {
                    (
                        TradeDedupKey::Numeric(VenueKind::Binance, symbol_id, agg_id),
                        raw_trade,
                    )
                });
                if !send_backfill_chunks(tx, symbol_id, VenueKind::Binance, items) {
                    return;
                }
            }

            if !self.fetch_coinbase(job, generation, tx, stop_flag, &mut seq) {
                return;
            }
        }
    }

    fn fetch_coinbase(
        &mut self,
        job: TradeBackfillJob,
        generation: u64,
        tx: &SyncSender<BackfillResultBatch>,
        stop_flag: &Arc<AtomicBool>,
        seq: &mut u64,
    ) -> bool {
        const COINBASE_BACKFILL_LIMIT: usize = 300;
        let symbol_id = job.symbol_id;
        if let Some(product_id) = job.coinbase
            && let Ok(trades) = self.coinbase.fetch_recent_trades(
                aeris_coinbase_market_adapter::http::TradeBackfill {
                    product_id: &product_id,
                    instrument_id: &job.instrument_id,
                    entitlement_id: AGGREGATED_ENTITLEMENT_ID,
                    session_generation: generation,
                    next_sequence: seq,
                    received_unix_nanos: now_unix_nanos(),
                    limit: COINBASE_BACKFILL_LIMIT,
                },
                CoinbaseHttpConfig {
                    timeout: AGGREGATED_VENUE_TIMEOUT,
                    ..CoinbaseHttpConfig::default()
                },
                stop_flag,
            )
        {
            let items = trades.into_iter().map(|(trade_id, raw_trade)| {
                (
                    TradeDedupKey::Text(VenueKind::Coinbase, symbol_id, trade_id),
                    raw_trade,
                )
            });
            return send_backfill_chunks(tx, symbol_id, VenueKind::Coinbase, items);
        }
        true
    }
}

fn send_backfill_chunks(
    tx: &SyncSender<BackfillResultBatch>,
    symbol_id: AggSymbolId,
    venue: VenueKind,
    trades: impl Iterator<Item = (TradeDedupKey, MarketTrade)>,
) -> bool {
    const CHUNK_SIZE: usize = 500;
    let mut chunk = Vec::with_capacity(CHUNK_SIZE);
    for item in trades {
        chunk.push(item);
        if chunk.len() >= CHUNK_SIZE
            && tx
                .send(BackfillResultBatch {
                    symbol_id,
                    venue,
                    items: std::mem::take(&mut chunk),
                })
                .is_err()
        {
            return false;
        }
    }
    chunk.is_empty()
        || tx
            .send(BackfillResultBatch {
                symbol_id,
                venue,
                items: chunk,
            })
            .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timeframe_switch_replay_preserves_rest_overlap_and_never_invents_candles() {
        let minute = 60_000_000_000;
        let seed = MarketBar {
            source_sequence: 1,
            exchange_timestamp_seconds: 120,
            exchange_timestamp_unix_nanos: 2 * minute,
            open: 100,
            high: 130,
            low: 90,
            close: 120,
            volume: 10,
        };
        let period = BarPeriod::time(60).expect("minute");
        let cancelled = Arc::new(AtomicBool::new(false));
        let stale = FormingSeed {
            bar: seed,
            received_nanos: 2 * minute + 1,
            generation: 1,
            cancelled: Arc::clone(&cancelled),
        };
        assert!(stale.current_bar(1, 2 * minute).is_some());
        assert!(stale.current_bar(2, 2 * minute).is_none());
        assert!(stale.current_bar(1, 4 * minute).is_none());
        cancelled.store(true, Ordering::Release);
        assert!(stale.current_bar(1, 2 * minute).is_none());
        let mut baseline = AggregatedLiveBar::new(period);
        baseline.merge_seed(seed, 2 * minute + 1);
        assert_eq!(baseline.on_trade(2 * minute + 1, 115, 3).len(), 0);
        let expected = baseline.on_trade(4 * minute + 1, 125, 4);

        // A new accumulation starts part-way through the selected period.
        // Its first print overlaps the authoritative bucket, which completes
        // only after the first trade of the new bucket has arrived.
        let mut switched = AggregatedLiveBar::new(period);
        let provisional = switched.on_trade(2 * minute + 1, 115, 3);
        let actual = switched.on_trade(4 * minute + 1, 125, 4);
        switched.merge_seed(seed, 2 * minute + 1);
        assert!(
            provisional.is_empty(),
            "do not publish a partial bootstrap bucket"
        );
        assert_eq!(actual, expected, "switching cannot change live OHLCV");
        assert_eq!(
            actual.len(),
            1,
            "missing data must not become synthetic candles"
        );
        assert_eq!(actual[0].exchange_timestamp_unix_nanos, 4 * minute);
        assert_eq!(
            (actual[0].open, actual[0].close, actual[0].volume),
            (125, 125, 4)
        );
    }

    #[test]
    fn reconnect_replay_repairs_two_closed_buckets_to_exact_uninterrupted_ohlcv() {
        let minute = 60_000_000_000_i64;
        let mut baseline = AggregatedLiveBar::new(BarPeriod::time(60).expect("minute"));
        let mut interrupted = AggregatedLiveBar::new(baseline.period);
        let input = [
            (minute - 1, 98, 1, false),
            (minute + 1, 101, 3, true),
            (minute + 2, 102, 1, false),
            (minute + 3, 94, 2, true),
            (2 * minute + 2, 113, 2, false),
            (2 * minute + 3, 123, 8, true),
            (3 * minute, 110, 2, false),
        ];
        let ids = input.map(|(timestamp, _, _, _)| {
            TradeDedupKey::Numeric(VenueKind::Binance, AggSymbolId(1), timestamp.unsigned_abs())
        });
        for (index, ((ts_nanos, price, quantity, missing), id)) in
            input.iter().copied().zip(&ids).enumerate()
        {
            let print = CandlePrint {
                ts_nanos,
                price,
                quantity,
                revision: index as u64 + 1,
                id,
            };
            drop(baseline.on_live_trade(print));
            if !missing {
                drop(interrupted.on_live_trade(print));
            }
        }
        assert_ne!(interrupted.closed[0].0, baseline.closed[0].0);
        for (revision, (index, accepted)) in
            (8..).zip([(5, true), (3, true), (2, false), (1, true), (1, false)])
        {
            let (ts_nanos, price, quantity, _) = input[index];
            let print = CandlePrint {
                ts_nanos,
                price,
                quantity,
                revision,
                id: &ids[index],
            };
            assert!(
                interrupted.on_live_trade(print).is_empty(),
                "ordinary late ticks cannot repair"
            );
            let repair = interrupted.repair_closed(print);
            assert_eq!(repair.is_some(), accepted);
        }
        for ((actual, _), (expected, _)) in interrupted.closed.iter().zip(&baseline.closed) {
            assert_eq!(
                *actual,
                MarketBar {
                    source_sequence: actual.source_sequence,
                    ..*expected
                }
            );
        }
        assert_eq!(
            interrupted.current, baseline.current,
            "repairs cannot replace the forming tail"
        );
    }

    #[test]
    fn aggregated_live_bar_merges_trades_rolls_over_and_ignores_stale_cross_venue_ticks() {
        let period = BarPeriod::time(60).expect("valid bar period");
        let mut live = AggregatedLiveBar::new(period);

        // First trade opens the 1m bucket at t=60s.
        let t0 = 60_000_000_000_i64;
        assert_eq!(live.on_trade(t0 - 1, 100, 1).len(), 0);
        let emitted = live.on_trade(t0 + 5_000_000_000, 100, 2);
        assert_eq!(emitted.len(), 1);
        assert_eq!(emitted[0].exchange_timestamp_unix_nanos, t0);
        assert_eq!(emitted[0].open, 100);
        assert_eq!(emitted[0].volume, 2);

        // Second & third trades in same minute update H/L/C/V and mark dirty.
        assert_eq!(live.on_trade(t0 + 10_000_000_000, 110, 3).len(), 0);
        assert_eq!(live.on_trade(t0 + 20_000_000_000, 95, 5).len(), 0);
        assert!(live.dirty);
        let cur = live.current.expect("live.current should be present");
        assert_eq!(
            (cur.open, cur.high, cur.low, cur.close, cur.volume),
            (100, 110, 95, 95, 10)
        );

        assert_rollover(live, t0);
    }

    fn assert_rollover(mut live: AggregatedLiveBar, t0: i64) {
        // The missing 120s bucket must be repaired by covering history, not
        // made up by repeating the prior close.
        let t2 = 180_000_000_000_i64;
        let rolled = live.on_trade(t2 + 1_000_000_000, 105, 4);
        assert_eq!(rolled.len(), 2);
        assert_eq!(rolled[0].exchange_timestamp_unix_nanos, t0);
        assert_eq!(rolled[0].volume, 10);
        assert_eq!(rolled[1].exchange_timestamp_unix_nanos, t2);
        assert_eq!(rolled[1].open, 105);

        // Late cross-exchange trade from t=179.9s is ignored so open timestamps never regress.
        assert_eq!(live.on_trade(t2 - 100_000_000, 99, 1).len(), 0);
        assert_eq!(
            live.current
                .expect("live.current should be present")
                .exchange_timestamp_unix_nanos,
            t2
        );
        assert_eq!(
            live.current.expect("live.current should be present").volume,
            4
        );
    }

    #[test]
    fn forming_seed_preserves_history_and_resumes_live_updates_in_the_open_interval() {
        let period = BarPeriod::time(60).expect("valid bar period");
        let t0 = 60_000_000_000_i64;
        let seed = MarketBar {
            source_sequence: 1,
            exchange_timestamp_seconds: 60,
            exchange_timestamp_unix_nanos: t0,
            open: 60_611,
            high: 60_660,
            low: 60_610,
            close: 60_641,
            volume: 158,
        };

        // Case 1: History seed arrives before first live trade.
        let mut live_before = AggregatedLiveBar::new(period);
        live_before.merge_seed(seed, t0 + 57_000_000_000);
        assert!(!live_before.dirty);
        assert_eq!(
            live_before.on_trade(t0 + 58_000_000_000, 60_645, 2).len(),
            0
        );
        assert!(live_before.dirty);
        let cur = live_before
            .current
            .expect("live_before.current should be present");
        assert_eq!(
            (cur.open, cur.high, cur.low, cur.close, cur.volume),
            (60_611, 60_660, 60_610, 60_645, 160)
        );

        // Case 2: Live trade arrives at :58 before history seed finishes.
        let mut live_after = AggregatedLiveBar::new(period);
        assert_eq!(live_after.on_trade(t0 + 58_000_000_000, 60_641, 1).len(), 0);
        live_after.merge_seed(seed, t0 + 58_000_000_000);
        assert!(!live_after.dirty);
        let cur = live_after
            .current
            .expect("live_after.current should be present");
        assert_eq!(
            (cur.open, cur.high, cur.low, cur.close, cur.volume),
            (60_611, 60_660, 60_610, 60_641, 158)
        );
    }

    #[test]
    fn aggregated_live_bar_keeps_monotonic_close_and_every_real_venue_trade() {
        let period = BarPeriod::time(60).expect("valid bar period");
        let mut live = AggregatedLiveBar::new(period);
        let t0 = 60_000_000_000_i64;
        assert_eq!(live.on_trade(t0 - 1, 100, 1).len(), 0);
        assert_eq!(live.on_trade(t0 + 10_000_000_000, 100, 2).len(), 1);
        assert_eq!(live.on_trade(t0 + 20_000_000_000, 120, 3).len(), 0);
        // Delayed trade from 15s earlier inside the same bar updates volume but never pulls close back.
        assert_eq!(live.on_trade(t0 + 5_000_000_000, 90, 4).len(), 0);
        let cur = live.current.expect("live.current should be present");
        assert_eq!(cur.close, 120);
        assert_eq!(cur.volume, 9);

        let connected = 1_000_000_000_000_i64;
        // The replayed subscribe snapshot from before the connection stays out of the candles.
        assert!(!is_live_bar_trade(connected, connected - 5_000_000_000));
        assert!(is_live_bar_trade(connected, connected - 1_000_000_000));
        assert!(is_live_bar_trade(0, 1));

        // A volatility burst: prints our socket thread reads seconds late, on a venue moving
        // 1.5% away from another, are real fills and all of them shape the candle.
        let burst_open = connected + 60_000_000_000;
        let mut burst = AggregatedLiveBar::new(period);
        let prints = [
            (burst_open + 1_000_000_000, 100_000, 5),
            (burst_open + 2_000_000_000, 101_500, 7),
            (burst_open + 3_000_000_000, 99_000, 11),
        ];
        for (exchange_nanos, price, quantity) in prints {
            assert!(is_live_bar_trade(connected, exchange_nanos));
            burst.on_trade(exchange_nanos, price, quantity);
        }
        let bar = burst.current.expect("burst bar");
        assert_eq!(
            (bar.open, bar.high, bar.low, bar.close, bar.volume),
            (100_000, 101_500, 99_000, 99_000, 23)
        );
    }

    fn btc_spot_fixture() -> AggregatedInstrument {
        let key = CanonicalCryptoKey::new("BTC", "USDC", CryptoMarketKind::Spot);
        AggregatedInstrument {
            provider_symbol: key.to_string(),
            instrument_id: key.aggregated_instrument_id(),
            display_symbol: key.display_symbol(),
            key,
            price_decimals: 2,
            quantity_decimals: 8,
            tick_size_fixed: 1_000_000,
            combined_volume_24h: 1_000_000,
            binance: Some((BinanceMarketKind::Spot, "BTCUSDC".to_string())),
            bybit: None,
            okx: None,
            coinbase: Some("BTC-USD".to_string()),
            hyperliquid: None,
        }
    }

    #[test]
    fn aggregated_instrument_includes_coinbase_in_venue_count_and_label() {
        let inst = btc_spot_fixture();
        assert_eq!(inst.venue_count(), 2);
        assert_eq!(inst.venue_label(), "Binance + Coinbase");
    }

    #[test]
    fn candle_only_rest_repairs_wait_for_a_trade_built_bucket() {
        use crate::crypto_runtime::{CryptoCandleDemand, CryptoInstrumentDemand};
        let state = AggregatedInstrumentState::new(AggSymbolId(1), btc_spot_fixture());
        let symbol = state.meta.provider_symbol.clone();
        let mut states = BTreeMap::from([(symbol.clone(), state)]);
        let demand = CryptoDemand {
            candles: vec![CryptoCandleDemand {
                instrument: CryptoInstrumentDemand {
                    provider_symbol: symbol.clone(),
                    ..Default::default()
                },
                interval: "1m".into(),
            }],
            ..Default::default()
        };
        let mut connections = AggregateConnectivity::default();
        connections.on_lane_connected(VenueLane::BinanceSpot);
        let jobs = |states: &BTreeMap<String, AggregatedInstrumentState>| {
            collect_trade_backfill_jobs(
                &demand,
                states,
                &connections,
                &mut BTreeSet::new(),
                &mut BTreeSet::new(),
            )
            .0
        };
        assert!(jobs(&states).is_empty(), "no eligible candle is held");
        let mut live = AggregatedLiveBar::new(BarPeriod::time(60).expect("minute"));
        live.on_trade(59_000_000_000, 100, 1);
        live.on_trade(61_000_000_000, 101, 1);
        states
            .get_mut(&symbol)
            .expect("fixture state")
            .live_bars
            .insert("1m".into(), live);
        assert_eq!(jobs(&states).len(), 1);
    }

    #[test]
    fn recovered_trade_reaches_the_forming_bar_even_when_the_tape_dedups_live() {
        let mut state = AggregatedInstrumentState::new(AggSymbolId(1), btc_spot_fixture());
        let mut live = AggregatedLiveBar::new(BarPeriod::time(60).expect("minute"));
        live.on_trade(59_000_000_000, 100, 1);
        live.on_trade(61_000_000_000, 100_000_000, 2);
        state.live_bars.insert("1m".into(), live);
        let id = TradeDedupKey::Numeric(VenueKind::Binance, state.symbol_id, 42);
        let item = VenueTradeItem {
            symbol_id: state.symbol_id,
            dedup_key: id.clone(),
            subscribed_unix_nanos: 60_000_000_000,
            price: 102_000_000,
            quantity: 3,
            exchange_unix_nanos: 62_000_000_000,
            received_unix_nanos: 62_000_000_000,
            aggressor: aeris_market_data::AggressorSide::Buy,
            trade_id: crate::aggregated_crypto_venues::TradeIdRepr::Numeric(42),
        };
        let trade = materialize_venue_trade(
            VenueKind::Binance,
            &item,
            &state.meta.instrument_id,
            state.meta.tick_size_fixed,
            1,
            3,
        )
        .expect("trade");
        let mut tape = TradeDedupRing::new(16);
        let mut repairs = BTreeMap::new();
        state.repair_trade(&trade, &id, 3, &mut repairs);
        assert!(tape.insert(id.clone()));
        state.repair_trade(&trade, &id, 4, &mut repairs);
        assert!(!tape.insert(id));
        let bar = state.live_bars["1m"].current.expect("forming candle");
        assert_eq!(
            (bar.close, bar.volume, bar.source_sequence),
            (102_000_000, 5, 3)
        );
        assert!(repairs.is_empty(), "forming update isn't a closed repair");
    }

    #[test]
    fn clearing_one_venue_lane_isolates_books_without_touching_healthy_peers() {
        let key = CanonicalCryptoKey::new("BTC", "USDT", CryptoMarketKind::Perp);
        let meta = AggregatedInstrument {
            provider_symbol: key.to_string(),
            instrument_id: key.aggregated_instrument_id(),
            display_symbol: key.display_symbol(),
            key,
            price_decimals: 1,
            quantity_decimals: 3,
            tick_size_fixed: 10_000_000,
            combined_volume_24h: 10_000_000,
            binance: Some((BinanceMarketKind::UsdmPerp, "BTCUSDT".to_string())),
            bybit: Some((BybitMarketKind::Linear, "BTCUSDT".to_string())),
            okx: Some((OkxMarketKind::Swap, "BTC-USDT-SWAP".to_string(), ONE_FIXED)),
            coinbase: None,
            hyperliquid: None,
        };
        let mut state = AggregatedInstrumentState::new(AggSymbolId(1), meta);
        let now = Instant::now();
        let make_synced_book = |bid: i64, ask: i64| {
            let mut book = LocalOrderBook::new(10);
            book.apply_snapshot(
                &[aeris_crypto_common::BookLevelUpdate {
                    price: bid,
                    quantity: 100_000_000,
                    order_count: None,
                }],
                &[aeris_crypto_common::BookLevelUpdate {
                    price: ask,
                    quantity: 100_000_000,
                    order_count: None,
                }],
            )
            .expect("valid snapshot");
            book
        };
        state.venue_books[VenueKind::Binance.index()] = Some((make_synced_book(100, 101), now));
        state.venue_books[VenueKind::Bybit.index()] = Some((make_synced_book(100, 101), now));
        state.venue_books[VenueKind::Okx.index()] = Some((make_synced_book(100, 101), now));
        assert_eq!(state.healthy_books(now).len(), 3);

        // BinanceFuturesMarket carries trades/liquidations only: its disconnect must keep Binance depth.
        state.clear_lane_book(VenueLane::BinanceFuturesMarket);
        assert_eq!(state.healthy_books(now).len(), 3);

        // BinanceFuturesPublic owns UsdmPerp depth: its disconnect removes only Binance, keeping Bybit+OKX.
        state.book_dirty = false;
        state.clear_lane_book(VenueLane::BinanceFuturesPublic);
        assert!(state.book_dirty);
        assert_eq!(state.healthy_books(now).len(), 2);
        assert!(state.venue_books[VenueKind::Binance.index()].is_none());
        assert!(state.venue_books[VenueKind::Bybit.index()].is_some());
        assert!(state.venue_books[VenueKind::Okx.index()].is_some());
    }

    #[test]
    fn aggregated_trades_snap_subtick_constituent_prints_onto_the_canonical_tick() {
        let tick = 10_000_000_i64; // 0.1 at 10^8 scale (e.g. OKX/Bybit merged over Binance 0.01)
        assert_eq!(
            snap_price_to_tick(8_500_000_000_000, tick),
            8_500_000_000_000
        );
        assert_eq!(
            snap_price_to_tick(8_500_004_000_000, tick),
            8_500_000_000_000
        );
        assert_eq!(
            snap_price_to_tick(8_500_005_000_000, tick),
            8_500_010_000_000
        );
        assert_eq!(snap_price_to_tick(1, tick), tick);

        let item = VenueTradeItem {
            symbol_id: AggSymbolId(1),
            dedup_key: TradeDedupKey::Numeric(VenueKind::Binance, AggSymbolId(1), 42),
            subscribed_unix_nanos: 1_000_000_000,
            price: 8_500_005_000_000, // 85000.05 on Binance 0.01 grid
            quantity: 100_000_000,
            exchange_unix_nanos: 1_000_000_000,
            received_unix_nanos: 1_000_000_000,
            aggressor: aeris_market_data::AggressorSide::Buy,
            trade_id: crate::aggregated_crypto_venues::TradeIdRepr::Numeric(42),
        };
        let live = materialize_venue_trade(
            VenueKind::Binance,
            &item,
            "crypto_agg:spot:BTC-USDT",
            tick,
            1,
            1,
        )
        .expect("snapped live trade");
        assert_eq!(live.price, 8_500_010_000_000);
        assert_eq!(live.price % tick, 0);

        let mut raw_backfill = live;
        raw_backfill.price = 8_500_003_000_000; // 85000.03 from REST backfill
        let stamped = restamp_trade(
            raw_backfill,
            VenueKind::Coinbase,
            "crypto_agg:spot:BTC-USDT",
            tick,
            1,
            2,
        );
        assert_eq!(stamped.price, 8_500_000_000_000);
        assert_eq!(stamped.price % tick, 0);
    }

    #[test]
    #[ignore = "drives live public Binance, Bybit, OKX, Coinbase, and Hyperliquid catalogs"]
    fn live_aggregated_catalog_includes_coinbase_in_btc_spot_feeds() {
        let shared = SharedCryptoCatalogs::default();
        let catalog = fetch_combined_catalog(&shared, false).expect("combined catalog");
        let unified_spot = catalog
            .get("BTC-USDC-SPOT")
            .expect("BTC-USDC-SPOT in aggregated catalog");
        assert_eq!(unified_spot.coinbase.as_deref(), Some("BTC-USD"));
        assert!(unified_spot.venue_count() >= 2);
        let tether_spot = catalog
            .get("BTC-USDT-SPOT")
            .expect("BTC-USDT-SPOT in aggregated catalog");
        assert_eq!(tether_spot.coinbase.as_deref(), Some("BTC-USDT"));
        assert!(tether_spot.venue_count() >= 2);
    }
    fn picker_fixture_catalog(base: &str) -> AggregatedCatalog {
        let mut grouped = BTreeMap::new();
        let row = merge_listing(
            &mut grouped,
            CanonicalCryptoKey::new(base, "USDT", CryptoMarketKind::Spot),
            2,
            8,
            10,
            100,
        );
        let pair = format!("{base}USDT");
        row.binance = Some((BinanceMarketKind::Spot, pair.clone()));
        row.bybit = Some((BybitMarketKind::Spot, pair));
        let mut catalog = AggregatedCatalog::from_instruments(grouped.into_values().collect());
        catalog.verified_until = Some(Instant::now() + SHARED_CATALOG_TTL);
        catalog
    }

    fn picker_search(generation: u64) -> CryptoCatalogControl {
        CryptoCatalogControl::Search(aeris_provider_spi::SearchProviderInstruments {
            consumer_id: 2,
            search_generation: generation,
            maximum_results: 20,
            ..Default::default()
        })
    }

    fn picker_select(symbol: &str, generation: u64) -> CryptoCatalogControl {
        CryptoCatalogControl::Select(aeris_provider_spi::SelectProviderInstrument {
            consumer_id: 2,
            selection_generation: generation,
            symbol: symbol.to_owned(),
            ..Default::default()
        })
    }

    fn assert_picker_answer(event: CryptoCatalogEvent, generation: u64, symbol: &str) {
        let CryptoCatalogEvent::SearchCompleted(answer) = event else {
            panic!("expected known listing");
        };
        assert_eq!(
            (answer.search_generation, answer.provider_generation),
            (generation, 7)
        );
        assert_eq!(answer.instruments[0].symbol, symbol);
    }

    fn assert_catalog_recheck(
        send: &SyncSender<CryptoCatalogControl>,
        recv: impl Fn() -> CryptoCatalogEvent,
    ) {
        send.send(picker_select("BTC-USDT-SPOT", 10))
            .expect("obsolete selection");
        assert!(
            matches!(recv(), CryptoCatalogEvent::Rejected { rejection, selection: true }
            if rejection.command_generation == 10)
        );
        send.send(picker_select("ETH-USDT-SPOT", 11))
            .expect("verified selection");
        assert!(
            matches!(recv(), CryptoCatalogEvent::SelectionResolved { command_generation: 11, instrument, .. }
            if instrument.provider_symbol == "ETH-USDT-SPOT" && instrument.session_generation == 7)
        );
    }

    fn replay_catalog_wait(local: AggregatedCatalog, warm: bool) {
        let (send, controls) = mpsc::sync_channel(4);
        let (tx, events) = mpsc::sync_channel(4);
        let publisher =
            CatalogPublisher::new(tx, "crypto_agg", ProviderCoordinatorWake::for_tests());
        let ws_gen = AtomicU64::new(7);
        let stop = Arc::new(AtomicBool::new(false));
        let shared = Arc::new(RwLock::new(local));
        let (refresh, started) = mpsc::sync_channel(1);
        let (release, hold) = mpsc::sync_channel(1);
        send.send(picker_search(8)).expect("open dropdown");
        if !warm {
            send.send(picker_search(9))
                .expect("supersede first pending search");
        }
        thread::scope(|scope| {
            scope.spawn(move || {
                run_catalog(
                    &aggregate_catalog_worker(&controls, &publisher, &ws_gen, &stop),
                    &shared,
                    move |_| {
                        refresh.try_send(()).expect("one refresh");
                        hold.recv_timeout(Duration::from_secs(5))
                            .expect("release refresh");
                        Ok(picker_fixture_catalog("ETH"))
                    },
                );
            });
            let recv = || {
                events
                    .recv_timeout(Duration::from_secs(2))
                    .expect("catalog output")
            };
            started
                .recv_timeout(Duration::from_secs(2))
                .expect("refresh started");
            if warm {
                assert_picker_answer(recv(), 8, "BTC-USDT-SPOT");
                release.send(()).expect("finish refresh after warm answer");
            } else {
                let premature = events.recv_timeout(Duration::from_millis(200));
                release.send(()).expect("finish authoritative refresh");
                assert!(
                    premature.is_err(),
                    "a cold or stale listing must stay pending"
                );
                assert_picker_answer(recv(), 9, "ETH-USDT-SPOT");
                assert_catalog_recheck(&send, recv);
            }
            drop(send);
        });
    }

    #[test]
    fn aggregate_picker_answers_only_from_confirmed_catalog_without_blocking_warm_browse() {
        replay_catalog_wait(picker_fixture_catalog("BTC"), true);
        replay_catalog_wait(AggregatedCatalog::default(), false);
        let mut stale = picker_fixture_catalog("BTC");
        stale.verified_until = Some(Instant::now());
        replay_catalog_wait(stale, false);
    }
}
