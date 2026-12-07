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
    collections::{BTreeMap, BTreeSet},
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
    ProviderCatalogRejectionReason, ProviderCatalogSymbol, ProviderConnectionKind,
    ProviderDailyBarCadence, ProviderFeedLevel, ProviderInstrumentKind,
    ProviderInstrumentSearchResult, ProviderInstrumentSummary, ProviderPresentationDescriptor,
    plugin::{
        AlertDemandUpdate, CalendarBarStamp, CandleDemandPolicy, CatalogPublisher,
        CatalogSessionBinding, ConcurrencyLimits, DemandFlushPolicy, DepthCapabilities,
        HistoryRequest, HistorySnapshot, LiveModel, ProviderCapabilities, ProviderCoordinatorWake,
        ProviderDescriptor, ProviderEventSink, ProviderHistoryCapabilities, ProviderRecoveryPolicy,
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
        CATALOG_POLL_INTERVAL, CATALOG_REFRESH_INTERVAL, CryptoCandleBatcher, CryptoCatalogControl,
        CryptoCatalogEvent, CryptoDemand, CryptoEventSender, CryptoHistorySource,
        CryptoRealtimeControl, CryptoRealtimeEvent, CryptoTradeBatcher, SharedCryptoCatalogs,
        SharedLiquidationLedgers, build_install_instrument, crypto_provider_spec, emit_data,
        emit_lifecycle, next_session_sink, now_unix_nanos, publish_catalog_event, reject_catalog,
    },
};

pub(crate) const AGGREGATED_ACCOUNT_ID: &str = "crypto-agg-public";
pub(crate) const AGGREGATED_ENTITLEMENT_ID: &str = "crypto-agg-public";
const CATALOG_WORKER_NAME: &str = "aeris-crypto-agg-catalog";
const PROVIDER_WORKER_NAME: &str = "aeris-crypto-agg-provider";
const CANDLE_PUBLISH_INTERVAL: Duration = Duration::from_millis(33);
const MAX_GAP_FILL_BARS: usize = 10;
const INITIAL_CONNECT_TIMEOUT: Duration = Duration::from_secs(12);
const VENUE_STALE_TIMEOUT: Duration = Duration::from_secs(30);
const AGGREGATOR_POLL_TIMEOUT: Duration = Duration::from_millis(8);
const ONE_FIXED: i64 = 100_000_000;
/// Maximum aggregated book levels published per side. Keeps the combined outer price span
/// across Binance (1,000), Bybit (500), OKX (400), and Coinbase (1,000) without trimming deep
/// resting walls before chart-side row aggregation.
const MAXIMUM_AGGREGATED_BOOK_LEVELS: usize = 2_000;
const TRADE_DEDUP_CAPACITY: usize = 16_384;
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
    candle_requires_connected: true,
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
        }
    }

    fn is_empty(&self) -> bool {
        self.instruments.is_empty()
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
            .map(|item| {
                let kind_label = match item.key.kind {
                    CryptoMarketKind::Perp => "Perpetual",
                    CryptoMarketKind::Spot => "Spot",
                };
                ProviderInstrumentSummary {
                    kind: ProviderInstrumentKind::Instrument,
                    symbol: item.provider_symbol.clone(),
                    display_symbol: item.display_symbol.clone(),
                    exchange: match item.key.kind {
                        CryptoMarketKind::Perp => "AGG-PERP".to_string(),
                        CryptoMarketKind::Spot => "AGG-SPOT".to_string(),
                    },
                    name: Some(format!(
                        "{}/{} {kind_label} ({})",
                        item.key.base,
                        item.key.quote,
                        item.venue_label()
                    )),
                    product_code: Some(item.key.base.clone()),
                    instrument_type: Some(kind_label.to_string()),
                    expiration_date: None,
                    asset_class: Some("Crypto".to_string()),
                }
            })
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
pub(crate) type SharedFormingSeeds = Arc<RwLock<BTreeMap<(String, String), MarketBar>>>;
const MAXIMUM_FORMING_SEEDS: usize = 128;

pub(crate) fn provider_spec(
    realtime_enabled: bool,
    shared_catalogs: Arc<SharedCryptoCatalogs>,
    shared_liquidations: Arc<SharedLiquidationLedgers>,
) -> ProviderRuntimeSpec {
    let shared_catalog: SharedAggregatedCatalog =
        Arc::new(RwLock::new(AggregatedCatalog::default()));
    let shared_seeds: SharedFormingSeeds = Arc::new(RwLock::new(BTreeMap::new()));
    let history =
        CryptoHistorySource::Aggregated(Box::new(crate::crypto_runtime::AggregatedHistorySource {
            catalog: Arc::clone(&shared_catalog),
            forming_seeds: Arc::clone(&shared_seeds),
            binance: BinanceHttpClient::default(),
            bybit: BybitHttpClient::default(),
            okx: OkxHttpClient::default(),
            coinbase: CoinbaseHttpClient::default(),
            hyperliquid: HyperliquidHttpClient::default(),
        }));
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
        CATALOG_WORKER_NAME,
        PROVIDER_WORKER_NAME,
        "Aggregated crypto session is recovering",
        binance_interval_for_period,
        move |controls, events, ws_gen, stop| {
            run_catalog(
                controls,
                events,
                ws_gen,
                stop,
                &cat_for_cat,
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
                &cat_for_rt,
                &shared_cats_for_rt,
                &seeds_for_rt,
                &liq_for_rt,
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
    let mut merge_buckets = |buckets: Vec<LiquidationBucket>| {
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
    };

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

    let (binance_sym, bybit_sym, okx_sym) = {
        let guard = catalog
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(inst) = guard.get(symbol) {
            if inst.key.kind != CryptoMarketKind::Perp {
                return Ok(Vec::new());
            }
            (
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
                    .map(|(_, s, _)| s.clone()),
            )
        } else if let Some(pair) = symbol.strip_prefix("perp:")
            && let Some((base, quote)) = pair.split_once('-')
        {
            // Cold-start fallback before the aggregated catalog finishes its first build.
            (
                Some(format!("{base}{quote}")),
                Some(format!("{base}{quote}")),
                Some(format!("{base}-{quote}-SWAP")),
            )
        } else {
            return Ok(Vec::new());
        }
    };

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
            merged.push(aeris_provider_spi::OpenInterestSample {
                timestamp_unix_nanos: ts,
                contracts: total_contracts,
                high_contracts: Some(total_high.max(total_contracts)),
                low_contracts: Some(total_low.min(total_contracts)),
                notional_usd: all_have_usd.then_some(total_usd),
            });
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
    if request.range.is_some() {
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
            forming.bar,
        );
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn fetch_aggregated_history(
    catalog: &SharedAggregatedCatalog,
    binance: &mut BinanceHttpClient,
    bybit: &mut BybitHttpClient,
    okx: &mut OkxHttpClient,
    coinbase: &mut CoinbaseHttpClient,
    hyperliquid: &mut HyperliquidHttpClient,
    request: &HistoryRequest,
    installed: &HistoryInstrument,
    provider_gen: u64,
) -> CryptoResult<HistorySnapshot> {
    let agg_inst = {
        let guard = catalog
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
            binance,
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
            bybit,
            &request.series,
            provider_gen,
            &base,
            request.req_window(),
            &request.stop,
        ) {
            return Ok(snap);
        }
    }
    if let Some((kind, inst_id, _)) = &agg.okx {
        base.provider = "okx".to_string();
        base.provider_symbol = format!("{}:{inst_id}", kind.prefix());
        if let Ok(snap) = aeris_okx_market_adapter::history::fetch(
            okx,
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
            coinbase,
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
            hyperliquid,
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

#[allow(clippy::too_many_lines)]
fn fetch_combined_catalog(
    shared_catalogs: &SharedCryptoCatalogs,
    force_refresh: bool,
) -> CryptoResult<AggregatedCatalog> {
    let (binance, bybit, okx, coinbase, hyperliquid) = thread::scope(|scope| {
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
        (
            binance_task.join().ok().flatten(),
            bybit_task.join().ok().flatten(),
            okx_task.join().ok().flatten(),
            coinbase_task.join().ok().flatten(),
            hl_task.join().ok().flatten(),
        )
    });

    let mut grouped: BTreeMap<CanonicalCryptoKey, AggregatedInstrument> = BTreeMap::new();

    if let Some(cat) = binance {
        for item in cat.instruments() {
            let key = item.canonical_key();
            let entry = grouped
                .entry(key.clone())
                .or_insert_with(|| AggregatedInstrument {
                    provider_symbol: key.to_string(),
                    instrument_id: key.aggregated_instrument_id(),
                    display_symbol: key.display_symbol(),
                    key,
                    price_decimals: item.price_decimals,
                    quantity_decimals: item.quantity_decimals,
                    tick_size_fixed: item.tick_size_fixed,
                    combined_volume_24h: 0,
                    binance: None,
                    bybit: None,
                    okx: None,
                    coinbase: None,
                    hyperliquid: None,
                });
            entry.binance = Some((item.kind, item.wire_symbol.clone()));
            entry.combined_volume_24h = entry
                .combined_volume_24h
                .saturating_add(item.volume_24h_quote);
            entry.tick_size_fixed = entry.tick_size_fixed.max(item.tick_size_fixed);
            entry.price_decimals = entry.price_decimals.min(item.price_decimals);
        }
    }

    if let Some(cat) = bybit {
        for item in cat.instruments() {
            let key = item.canonical_key();
            let entry = grouped
                .entry(key.clone())
                .or_insert_with(|| AggregatedInstrument {
                    provider_symbol: key.to_string(),
                    instrument_id: key.aggregated_instrument_id(),
                    display_symbol: key.display_symbol(),
                    key,
                    price_decimals: item.price_decimals,
                    quantity_decimals: item.quantity_decimals,
                    tick_size_fixed: item.tick_size_fixed,
                    combined_volume_24h: 0,
                    binance: None,
                    bybit: None,
                    okx: None,
                    coinbase: None,
                    hyperliquid: None,
                });
            entry.bybit = Some((item.kind, item.wire_symbol.clone()));
            entry.combined_volume_24h = entry
                .combined_volume_24h
                .saturating_add(item.volume_24h_quote);
            entry.tick_size_fixed = entry.tick_size_fixed.max(item.tick_size_fixed);
            entry.price_decimals = entry.price_decimals.min(item.price_decimals);
        }
    }

    if let Some(cat) = okx {
        for item in cat.instruments() {
            let key = item.canonical_key();
            let entry = grouped
                .entry(key.clone())
                .or_insert_with(|| AggregatedInstrument {
                    provider_symbol: key.to_string(),
                    instrument_id: key.aggregated_instrument_id(),
                    display_symbol: key.display_symbol(),
                    key,
                    price_decimals: item.price_decimals,
                    quantity_decimals: item.quantity_decimals,
                    tick_size_fixed: item.tick_size_fixed,
                    combined_volume_24h: 0,
                    binance: None,
                    bybit: None,
                    okx: None,
                    coinbase: None,
                    hyperliquid: None,
                });
            entry.okx = Some((item.kind, item.inst_id.clone(), item.ct_val_fixed));
            entry.combined_volume_24h = entry
                .combined_volume_24h
                .saturating_add(item.volume_24h_quote);
            entry.tick_size_fixed = entry.tick_size_fixed.max(item.tick_size_fixed);
            entry.price_decimals = entry.price_decimals.min(item.price_decimals);
        }
    }

    // Coinbase spot pairs join exact quote-currency keys (`USDT` / `USDC`). For USD spot pairs
    // whose matching engine also aliases `<BASE>-USDC` on a unified 1:1 USD/USDC order book,
    // route that canonical streaming product ID into the `<BASE>-USDC-SPOT` aggregated key.
    if let Some(cat) = coinbase {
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
                let entry = grouped
                    .entry(key.clone())
                    .or_insert_with(|| AggregatedInstrument {
                        provider_symbol: key.to_string(),
                        instrument_id: key.aggregated_instrument_id(),
                        display_symbol: key.display_symbol(),
                        key,
                        price_decimals: item.price_decimals,
                        quantity_decimals: item.quantity_decimals,
                        tick_size_fixed: item.tick_size_fixed,
                        combined_volume_24h: 0,
                        binance: None,
                        bybit: None,
                        okx: None,
                        coinbase: None,
                        hyperliquid: None,
                    });
                entry.coinbase = Some(item.product_id.clone());
                entry.combined_volume_24h = entry
                    .combined_volume_24h
                    .saturating_add(item.volume_24h_quote);
                entry.tick_size_fixed = entry.tick_size_fixed.max(item.tick_size_fixed);
                entry.price_decimals = entry.price_decimals.min(item.price_decimals);
            }
        }
    }

    // Hyperliquid core perps are USDC-margined; keep them in USDC pairs so USDT
    // aggregated feeds never mix USDC/USDT basis spreads into the same price ladder.
    if let Some(cat) = hyperliquid {
        for item in cat.instruments.values() {
            if matches!(item.kind, HyperliquidMarketKind::CorePerp) {
                let key = CanonicalCryptoKey::new(&item.wire_coin, "USDC", CryptoMarketKind::Perp);
                if let Some(entry) = grouped.get_mut(&key) {
                    entry.hyperliquid = Some(item.wire_coin.clone());
                }
            }
        }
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
    Ok(AggregatedCatalog::from_instruments(multi_venue))
}

#[allow(clippy::too_many_lines)]
fn run_catalog(
    controls: &Receiver<CryptoCatalogControl>,
    events: &CatalogPublisher<CryptoCatalogEvent>,
    ws_generation: &Arc<AtomicU64>,
    stop: &Arc<AtomicBool>,
    shared: &SharedAggregatedCatalog,
    shared_catalogs: &SharedCryptoCatalogs,
) {
    let mut fetched_at: Option<Instant> = None;
    let mut selection_generation: u64 = 0;
    let mut next_refresh = Instant::now();

    loop {
        if stop.load(Ordering::Acquire) {
            return;
        }
        let is_loaded = shared.read().is_ok_and(|c| !c.is_empty());
        let wait = if is_loaded {
            next_refresh
                .saturating_duration_since(Instant::now())
                .min(CATALOG_POLL_INTERVAL)
        } else {
            CATALOG_POLL_INTERVAL
        };
        match controls.recv_timeout(wait) {
            Ok(CryptoCatalogControl::Search(search)) => {
                if !is_loaded {
                    match fetch_combined_catalog(shared_catalogs, false) {
                        Ok(loaded) => {
                            if let Ok(mut guard) = shared.write() {
                                *guard = loaded;
                            }
                            fetched_at = Some(Instant::now());
                            next_refresh = Instant::now() + CATALOG_REFRESH_INTERVAL;
                        }
                        Err(_error) => {
                            if reject_catalog(
                                events,
                                search.consumer_id,
                                "crypto_agg",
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
                if let Ok(guard) = shared.read() {
                    let result = guard.search(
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
                if !is_loaded {
                    match fetch_combined_catalog(shared_catalogs, false) {
                        Ok(loaded) => {
                            if let Ok(mut guard) = shared.write() {
                                *guard = loaded;
                            }
                            fetched_at = Some(Instant::now());
                            next_refresh = Instant::now() + CATALOG_REFRESH_INTERVAL;
                        }
                        Err(_error) => {
                            if reject_catalog(
                                events,
                                select.consumer_id,
                                "crypto_agg",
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
                let found = shared
                    .read()
                    .ok()
                    .and_then(|c| c.get(&select.symbol).cloned());
                let Some(item) = found else {
                    if reject_catalog(
                        events,
                        select.consumer_id,
                        "crypto_agg",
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
                let venue_id = match item.key.kind {
                    CryptoMarketKind::Perp => "AGG-PERP".to_string(),
                    CryptoMarketKind::Spot => "AGG-SPOT".to_string(),
                };
                let install = build_install_instrument(
                    "crypto_agg",
                    AGGREGATED_ENTITLEMENT_ID,
                    ws_generation.load(Ordering::Acquire),
                    selection_generation,
                    item.instrument_id.clone(),
                    item.provider_symbol.clone(),
                    item.display_symbol.clone(),
                    venue_id,
                    item.quantity_decimals,
                    item.tick_size_fixed,
                    item.key.kind == CryptoMarketKind::Spot,
                    &item.key.quote,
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
        if is_loaded && Instant::now() >= next_refresh {
            match fetch_combined_catalog(shared_catalogs, true) {
                Ok(loaded) => {
                    if let Ok(mut guard) = shared.write() {
                        *guard = loaded;
                    }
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

/// Live OHLCV accumulator built directly from the aggregated trade stream so
/// candlestick and footprint charts stay in exact sync.
struct AggregatedLiveBar {
    period: BarPeriod,
    current: Option<MarketBar>,
    /// Open timestamp of the forming bar already seeded from covering REST history so
    /// opening mid-bar never overwrites the bar's earlier open/high/low/volume.
    seeded_open_nanos: Option<i64>,
    /// Latest exchange timestamp whose price updated `current.close`, preventing delayed
    /// cross-exchange trades from pulling `close` backward within the same bar.
    last_close_ts_nanos: i64,
    dirty: bool,
    last_emit: Instant,
}

impl AggregatedLiveBar {
    fn new(period: BarPeriod) -> Self {
        Self {
            period,
            current: None,
            seeded_open_nanos: None,
            last_close_ts_nanos: 0,
            dirty: false,
            last_emit: Instant::now()
                .checked_sub(CANDLE_PUBLISH_INTERVAL)
                .unwrap_or_else(Instant::now),
        }
    }

    /// Merges the covering REST history's forming bar into this accumulator.
    /// Safe whether called before the first live trade or after live trades have
    /// already started arriving for the same open period.
    fn merge_seed(&mut self, seed: MarketBar) {
        let seed_open = seed.exchange_timestamp_unix_nanos;
        if self.seeded_open_nanos == Some(seed_open) {
            return;
        }
        if let Some(cur) = &mut self.current {
            if cur.exchange_timestamp_unix_nanos == seed_open {
                cur.open = seed.open;
                cur.high = cur.high.max(seed.high);
                cur.low = cur.low.min(seed.low);
                cur.volume = cur.volume.max(seed.volume);
                if self.last_close_ts_nanos <= seed_open {
                    cur.close = seed.close;
                    self.last_close_ts_nanos = seed_open;
                }
                self.seeded_open_nanos = Some(seed_open);
                self.dirty = true;
            }
        } else {
            self.current = Some(seed);
            self.seeded_open_nanos = Some(seed_open);
            self.last_close_ts_nanos = seed_open;
            self.dirty = false;
        }
    }

    /// Applies one aggregated trade, returning any bars that must be emitted
    /// immediately (closing bar + gap fills + newly opened bar).
    fn on_trade(&mut self, ts_nanos: i64, price: i64, quantity: i64) -> Vec<MarketBar> {
        let open_nanos = bucket_open_unix_nanos(ts_nanos, self.period);
        let mut immediate = Vec::new();
        if let Some(cur) = &mut self.current {
            if open_nanos < cur.exchange_timestamp_unix_nanos {
                // Late cross-exchange trade from the prior bucket; keep candle
                // open timestamps strictly monotonic.
                return immediate;
            }
            if open_nanos == cur.exchange_timestamp_unix_nanos {
                cur.high = cur.high.max(price);
                cur.low = cur.low.min(price);
                if ts_nanos >= self.last_close_ts_nanos {
                    cur.close = price;
                    self.last_close_ts_nanos = ts_nanos;
                }
                cur.volume = cur.volume.saturating_add(quantity);
                self.dirty = true;
                return immediate;
            }
            // Roll over to a newer bar: flush the closing bar first.
            if self.dirty {
                immediate.push(*cur);
            }
            if let Some(dur) = self.period.duration_nanos() {
                let mut fill_open = cur.exchange_timestamp_unix_nanos.saturating_add(dur);
                let mut filled = 0usize;
                while fill_open < open_nanos && filled < MAX_GAP_FILL_BARS {
                    immediate.push(MarketBar {
                        source_sequence: 1,
                        exchange_timestamp_seconds: fill_open.div_euclid(1_000_000_000),
                        exchange_timestamp_unix_nanos: fill_open,
                        open: cur.close,
                        high: cur.close,
                        low: cur.close,
                        close: cur.close,
                        volume: 0,
                    });
                    fill_open = fill_open.saturating_add(dur);
                    filled += 1;
                }
            }
            let next = MarketBar {
                source_sequence: 1,
                exchange_timestamp_seconds: open_nanos.div_euclid(1_000_000_000),
                exchange_timestamp_unix_nanos: open_nanos,
                open: price,
                high: price,
                low: price,
                close: price,
                volume: quantity,
            };
            *cur = next;
            self.last_close_ts_nanos = ts_nanos;
            self.dirty = false;
            self.last_emit = Instant::now();
            immediate.push(next);
        } else {
            let first = MarketBar {
                source_sequence: 1,
                exchange_timestamp_seconds: open_nanos.div_euclid(1_000_000_000),
                exchange_timestamp_unix_nanos: open_nanos,
                open: price,
                high: price,
                low: price,
                close: price,
                volume: quantity,
            };
            self.current = Some(first);
            self.last_close_ts_nanos = ts_nanos;
            self.dirty = false;
            self.last_emit = Instant::now();
            immediate.push(first);
        }
        immediate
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
        self.live_bars.retain(|iv, _| wanted.contains(iv));
        for iv in wanted {
            if !self.live_bars.contains_key(&iv)
                && let Some(period) = period_for_binance_interval(&iv)
            {
                self.live_bars.insert(iv, AggregatedLiveBar::new(period));
            }
        }
        self.apply_forming_seeds(seeds);
    }

    fn apply_forming_seeds(&mut self, seeds: &SharedFormingSeeds) {
        if self.live_bars.is_empty() {
            return;
        }
        let Ok(guard) = seeds.read() else {
            return;
        };
        for (interval, bar_state) in &mut self.live_bars {
            if let Some(seed) = guard.get(&(self.meta.provider_symbol.clone(), interval.clone())) {
                bar_state.merge_seed(*seed);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn record_trade(
        &mut self,
        venue_connected_nanos: i64,
        trade: &MarketTrade,
        candle_batcher: &mut CryptoCandleBatcher,
        sink: ProviderEventSink,
        events: &CryptoEventSender,
        wake: &ProviderCoordinatorWake,
        generation: u64,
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
            for bar in bar_state.on_trade(ts_nanos, trade.price, trade.quantity) {
                candle_batcher.push(
                    (self.meta.provider_symbol.clone(), interval.clone(), bar),
                    sink,
                    events,
                    wake,
                    generation,
                );
            }
        }
    }

    fn flush_dirty_candles(
        &mut self,
        now: Instant,
        candle_batcher: &mut CryptoCandleBatcher,
        sink: ProviderEventSink,
        events: &CryptoEventSender,
        wake: &ProviderCoordinatorWake,
        generation: u64,
    ) {
        for (interval, bar_state) in &mut self.live_bars {
            if bar_state.dirty
                && now.saturating_duration_since(bar_state.last_emit) >= CANDLE_PUBLISH_INTERVAL
                && let Some(bar) = bar_state.current
            {
                candle_batcher.push(
                    (self.meta.provider_symbol.clone(), interval.clone(), bar),
                    sink,
                    events,
                    wake,
                    generation,
                );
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

fn restamp_trade(
    mut trade: MarketTrade,
    venue: VenueKind,
    instrument_id: &str,
    generation: u64,
    seq: u64,
) -> MarketTrade {
    trade.metadata.provider_id = "crypto_agg".to_string();
    trade.metadata.instrument_id = instrument_id.to_string();
    trade.metadata.entitlement_id = AGGREGATED_ENTITLEMENT_ID.to_string();
    trade.metadata.session_generation = generation;
    trade.metadata.source_sequence = seq;
    trade.trade_id = format!("{}:{}", venue.prefix(), trade.trade_id);
    trade
}

fn materialize_venue_trade(
    venue: VenueKind,
    item: &VenueTradeItem,
    instrument_id: &str,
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
        price: item.price,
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
    for state in states.values() {
        let base_target = VenueSymbolTarget {
            symbol_id: state.symbol_id,
            ct_val_fixed: ONE_FIXED,
            is_perp: state.meta.key.kind == CryptoMarketKind::Perp,
        };
        if let Some((kind, sym)) = &state.meta.binance {
            match kind {
                BinanceMarketKind::UsdmPerp => {
                    targets
                        .entry(VenueLane::BinanceFuturesMarket)
                        .or_default()
                        .symbols
                        .insert(sym.clone(), base_target);
                    targets
                        .entry(VenueLane::BinanceFuturesPublic)
                        .or_default()
                        .symbols
                        .insert(sym.clone(), base_target);
                }
                BinanceMarketKind::Spot => {
                    targets
                        .entry(VenueLane::BinanceSpot)
                        .or_default()
                        .symbols
                        .insert(sym.clone(), base_target);
                }
            }
        }
        if let Some((kind, sym)) = &state.meta.bybit {
            let lane = match kind {
                BybitMarketKind::Linear => VenueLane::BybitLinear,
                BybitMarketKind::Spot => VenueLane::BybitSpot,
            };
            targets
                .entry(lane)
                .or_default()
                .symbols
                .insert(sym.clone(), base_target);
        }
        if let Some((kind, inst_id, ct_val)) = &state.meta.okx {
            targets
                .entry(VenueLane::OkxPublic)
                .or_default()
                .symbols
                .insert(
                    inst_id.clone(),
                    VenueSymbolTarget {
                        symbol_id: state.symbol_id,
                        ct_val_fixed: *ct_val,
                        is_perp: *kind == OkxMarketKind::Swap,
                    },
                );
        }
        if let Some(product_id) = &state.meta.coinbase {
            targets
                .entry(VenueLane::CoinbaseSpot)
                .or_default()
                .symbols
                .insert(product_id.clone(), base_target);
        }
        if let Some(coin) = &state.meta.hyperliquid {
            targets
                .entry(VenueLane::Hyperliquid)
                .or_default()
                .symbols
                .insert(coin.clone(), base_target);
        }
    }
    targets
}

#[allow(clippy::too_many_lines, clippy::too_many_arguments)]
fn run_realtime(
    controls: &Receiver<CryptoRealtimeControl>,
    events: &CryptoEventSender,
    stop: &Arc<AtomicBool>,
    ws_generation: &Arc<AtomicU64>,
    wake: &ProviderCoordinatorWake,
    shared_catalog: &SharedAggregatedCatalog,
    shared_catalogs: &SharedCryptoCatalogs,
    shared_seeds: &SharedFormingSeeds,
    shared_liquidations: &Arc<SharedLiquidationLedgers>,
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
            Arc::clone(shared_liquidations),
            generation,
        );
        let mut states: BTreeMap<String, AggregatedInstrumentState> = BTreeMap::new();
        let mut by_symbol_id: BTreeMap<AggSymbolId, String> = BTreeMap::new();
        let mut next_symbol_id: u32 = 1;
        let mut dedup: TradeDedupRing<TradeDedupKey> = TradeDedupRing::new(TRADE_DEDUP_CAPACITY);
        let mut trade_batcher = CryptoTradeBatcher::new();
        let mut candle_batcher = CryptoCandleBatcher::new();
        let mut connectivity = AggregateConnectivity::default();
        let mut backfilled_binance: BTreeSet<String> = BTreeSet::new();
        let mut backfilled_coinbase: BTreeSet<String> = BTreeSet::new();
        let mut backfilled_okx_liqs: BTreeSet<String> = BTreeSet::new();
        let backfill_inflight = Arc::new(AtomicBool::new(false));
        let (backfill_tx, backfill_rx) = mpsc::sync_channel::<BackfillResultBatch>(32);
        let mut seq: u64 = 0;
        let mut demand_dirty = true;
        let mut backfill_pending = false;
        let mut initial_connect_deadline: Option<Instant> = None;
        let mut failed = false;

        'session: loop {
            if stop.load(Ordering::Acquire) {
                trade_batcher.clear();
                candle_batcher.clear();
                pool.shutdown(ingress_rx);
                return;
            }
            while let Ok(ctrl) = controls.try_recv() {
                match ctrl {
                    CryptoRealtimeControl::Connect(next) => {
                        reconnect = Some(next);
                        break 'session;
                    }
                    CryptoRealtimeControl::Stop => {
                        break 'session;
                    }
                    CryptoRealtimeControl::Subscribe(next) => {
                        demand = next;
                        demand_dirty = true;
                    }
                }
            }

            if demand_dirty {
                let needed_keys = collect_needed_keys(&demand);
                states.retain(|k, _| needed_keys.contains(k));
                by_symbol_id.retain(|_, sym| needed_keys.contains(sym));
                if !needed_keys.is_empty()
                    && shared_catalog.read().is_ok_and(|cat| cat.is_empty())
                    && let Ok(loaded) = fetch_combined_catalog(shared_catalogs, false)
                    && let Ok(mut guard) = shared_catalog.write()
                {
                    *guard = loaded;
                }
                if let Ok(cat) = shared_catalog.read() {
                    for key in &needed_keys {
                        if !states.contains_key(key)
                            && let Some(meta) = cat.get(key)
                        {
                            let symbol_id = AggSymbolId(next_symbol_id);
                            next_symbol_id = next_symbol_id.saturating_add(1).max(1);
                            by_symbol_id.insert(symbol_id, key.clone());
                            states.insert(
                                key.clone(),
                                AggregatedInstrumentState::new(symbol_id, meta.clone()),
                            );
                        }
                    }
                }
                for state in states.values_mut() {
                    state.sync_candle_intervals(&demand, shared_seeds);
                }

                // Reconcile per-venue worker targets without blocking on network I/O.
                pool.reconcile_targets(build_venue_targets(&states));
                if states.is_empty() {
                    connectivity.on_demand_cleared();
                    initial_connect_deadline = None;
                } else if !connectivity.is_connected() && initial_connect_deadline.is_none() {
                    initial_connect_deadline = Some(Instant::now() + INITIAL_CONNECT_TIMEOUT);
                }
                backfill_pending = true;
                demand_dirty = false;
            }

            // Wait briefly for venue ingress (or wake immediately when frames arrive),
            // then drain all queued ingress messages in one pass.
            let first_ingress = match ingress_rx.recv_timeout(AGGREGATOR_POLL_TIMEOUT) {
                Ok(msg) => Some(msg),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => {
                    failed = true;
                    break 'session;
                }
            };
            let mut next_ingress = first_ingress;
            while let Some(msg) = next_ingress {
                let keep_going = handle_venue_ingress(
                    msg,
                    &mut states,
                    &by_symbol_id,
                    &mut connectivity,
                    &mut initial_connect_deadline,
                    &mut backfilled_binance,
                    &mut backfilled_coinbase,
                    &mut backfill_pending,
                    &mut dedup,
                    &mut trade_batcher,
                    &mut candle_batcher,
                    sink,
                    events,
                    wake,
                    stop,
                    generation,
                    &mut seq,
                );
                if !keep_going {
                    trade_batcher.clear();
                    candle_batcher.clear();
                    pool.shutdown(ingress_rx);
                    return;
                }
                next_ingress = ingress_rx.try_recv().ok();
            }

            // Emit Recovering only when ALL active venues are down continuously past the grace
            // window. Individual venue drops stay isolated with zero chart interruption.
            let now = Instant::now();
            if connectivity.poll_recovery(!states.is_empty(), now) {
                diagnostic!(
                    "Aeris aggregated feed entering recovery at generation {generation}: all active venues down past grace window"
                );
                trade_batcher.clear();
                candle_batcher.clear();
                if !emit_lifecycle(
                    sink,
                    events,
                    CryptoRealtimeEvent::Recovering(generation),
                    wake,
                    stop,
                ) {
                    pool.shutdown(ingress_rx);
                    return;
                }
            }

            if !connectivity.is_connected()
                && !states.is_empty()
                && initial_connect_deadline.is_some_and(|deadline| now >= deadline)
            {
                diagnostic!(
                    "Aeris aggregated feed initial connect timed out at generation {generation}: no constituent venue connected"
                );
                failed = true;
                break 'session;
            }

            // Drain background REST trade backfill batches with single-owner dedup + batching.
            while let Ok(batch_msg) = backfill_rx.try_recv() {
                if let Some(provider_symbol) = by_symbol_id.get(&batch_msg.symbol_id)
                    && let Some(state) = states.get(provider_symbol)
                {
                    for (dedup_key, raw_trade) in batch_msg.items {
                        if dedup.insert(dedup_key) {
                            seq = seq.saturating_add(1).max(1);
                            let stamped = restamp_trade(
                                raw_trade,
                                batch_msg.venue,
                                &state.meta.instrument_id,
                                generation,
                                seq,
                            );
                            trade_batcher.push(stamped, sink, events, wake, generation);
                        }
                    }
                }
            }

            if backfill_pending && !backfill_inflight.load(Ordering::Acquire) {
                schedule_background_rest_sync(
                    &demand,
                    &states,
                    &connectivity,
                    &mut backfilled_binance,
                    &mut backfilled_coinbase,
                    &mut backfilled_okx_liqs,
                    shared_liquidations,
                    &backfill_tx,
                    &backfill_inflight,
                    stop,
                    generation,
                );
                backfill_pending = false;
            }

            // Flush trade-built aggregated candles (30fps), merged order books (10fps),
            // and any due trade/candle batches.
            let received_nanos = now_unix_nanos();
            for state in states.values_mut() {
                state.apply_forming_seeds(shared_seeds);
                state.flush_dirty_candles(now, &mut candle_batcher, sink, events, wake, generation);
                if !state.book_dirty
                    || now.saturating_duration_since(state.last_book_publish)
                        < BOOK_PUBLISH_INTERVAL
                {
                    continue;
                }
                let healthy = state.healthy_books(now);
                if healthy.is_empty() {
                    continue;
                }
                seq = seq.saturating_add(1).max(1);
                let metadata = EventMetadata {
                    provider_id: "crypto_agg".to_string(),
                    instrument_id: state.meta.instrument_id.clone(),
                    entitlement_id: AGGREGATED_ENTITLEMENT_ID.to_string(),
                    source_sequence: seq,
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
                state.last_book_publish = now;
                state.book_dirty = false;
            }

            trade_batcher.flush_due(sink, events, wake, generation);
            candle_batcher.flush(sink, events, wake, generation);
        }

        trade_batcher.clear();
        candle_batcher.clear();
        pool.shutdown(ingress_rx);
        if failed && !stop.load(Ordering::Acquire) {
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

#[allow(clippy::too_many_arguments)]
fn handle_venue_ingress(
    msg: VenueIngress,
    states: &mut BTreeMap<String, AggregatedInstrumentState>,
    by_symbol_id: &BTreeMap<AggSymbolId, String>,
    connectivity: &mut AggregateConnectivity,
    initial_connect_deadline: &mut Option<Instant>,
    backfilled_binance: &mut BTreeSet<String>,
    backfilled_coinbase: &mut BTreeSet<String>,
    backfill_pending: &mut bool,
    dedup: &mut TradeDedupRing<TradeDedupKey>,
    trade_batcher: &mut CryptoTradeBatcher,
    candle_batcher: &mut CryptoCandleBatcher,
    sink: ProviderEventSink,
    events: &CryptoEventSender,
    wake: &ProviderCoordinatorWake,
    stop: &Arc<AtomicBool>,
    generation: u64,
    seq: &mut u64,
) -> bool {
    match msg {
        VenueIngress::Connected { lane } => {
            if connectivity.on_lane_connected(lane) == Some(ConnectivityAction::EmitConnected) {
                *initial_connect_deadline = None;
                backfilled_binance.clear();
                backfilled_coinbase.clear();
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
                        backfilled_binance.retain(|sym| {
                            !states.get(sym).is_some_and(|s| {
                                matches!(s.meta.binance, Some((BinanceMarketKind::UsdmPerp, _)))
                            })
                        });
                    }
                    VenueLane::BinanceSpot => {
                        backfilled_binance.retain(|sym| {
                            !states.get(sym).is_some_and(|s| {
                                matches!(s.meta.binance, Some((BinanceMarketKind::Spot, _)))
                            })
                        });
                    }
                    VenueLane::CoinbaseSpot => {
                        backfilled_coinbase.clear();
                    }
                    _ => {}
                }
            }
            *backfill_pending = true;
        }
        VenueIngress::Disconnected { lane } => {
            connectivity.on_lane_disconnected(lane, !states.is_empty(), Instant::now());
            for state in states.values_mut() {
                state.clear_lane_book(lane);
            }
        }
        VenueIngress::Trades { venue, items } => {
            for item in items {
                let Some(provider_symbol) = by_symbol_id.get(&item.symbol_id) else {
                    continue;
                };
                let Some(state) = states.get_mut(provider_symbol) else {
                    continue;
                };
                if !dedup.insert(item.dedup_key.clone()) {
                    continue;
                }
                *seq = seq.saturating_add(1).max(1);
                if let Some(trade) = materialize_venue_trade(
                    venue,
                    &item,
                    &state.meta.instrument_id,
                    generation,
                    *seq,
                ) {
                    state.record_trade(
                        item.subscribed_unix_nanos,
                        &trade,
                        candle_batcher,
                        sink,
                        events,
                        wake,
                        generation,
                    );
                    trade_batcher.push(trade, sink, events, wake, generation);
                }
            }
        }
        VenueIngress::BookSnapshot {
            venue,
            symbol_id,
            book,
            updated_at,
        } => {
            if let Some(provider_symbol) = by_symbol_id.get(&symbol_id)
                && let Some(state) = states.get_mut(provider_symbol)
            {
                state.venue_books[venue.index()] = Some((book, updated_at));
                state.book_dirty = true;
            }
        }
        VenueIngress::BookCleared { venue, symbol_id } => {
            if let Some(provider_symbol) = by_symbol_id.get(&symbol_id)
                && let Some(state) = states.get_mut(provider_symbol)
                && state.venue_books[venue.index()].take().is_some()
            {
                state.book_dirty = true;
            }
        }
    }
    true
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

#[allow(clippy::too_many_arguments)]
fn schedule_background_rest_sync(
    demand: &CryptoDemand,
    states: &BTreeMap<String, AggregatedInstrumentState>,
    connectivity: &AggregateConnectivity,
    backfilled_binance: &mut BTreeSet<String>,
    backfilled_coinbase: &mut BTreeSet<String>,
    backfilled_okx_liqs: &mut BTreeSet<String>,
    shared_liquidations: &Arc<SharedLiquidationLedgers>,
    backfill_tx: &SyncSender<BackfillResultBatch>,
    backfill_inflight: &Arc<AtomicBool>,
    stop: &Arc<AtomicBool>,
    generation: u64,
) {
    backfilled_binance.retain(|sym| demand.trades.iter().any(|t| t.provider_symbol == *sym));
    backfilled_coinbase.retain(|sym| demand.trades.iter().any(|t| t.provider_symbol == *sym));
    backfilled_okx_liqs.retain(|sym| states.contains_key(sym));

    let (trade_jobs, marked_binance, marked_coinbase) = collect_trade_backfill_jobs(
        demand,
        states,
        connectivity,
        backfilled_binance,
        backfilled_coinbase,
    );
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

    if trade_jobs.is_empty() && okx_liq_jobs.is_empty() {
        return;
    }

    if backfill_inflight
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        unmark_backfill_pass(
            backfilled_binance,
            backfilled_coinbase,
            backfilled_okx_liqs,
            &marked_binance,
            &marked_coinbase,
            &marked_okx_liqs,
        );
        return;
    }

    let tx = backfill_tx.clone();
    let liq_ledgers = Arc::clone(shared_liquidations);
    let stop_flag = Arc::clone(stop);
    let inflight_flag = Arc::clone(backfill_inflight);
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
        unmark_backfill_pass(
            backfilled_binance,
            backfilled_coinbase,
            backfilled_okx_liqs,
            &marked_binance,
            &marked_coinbase,
            &marked_okx_liqs,
        );
    }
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

    for inst in &demand.trades {
        let Some(state) = states.get(&inst.provider_symbol) else {
            continue;
        };
        let want_binance = state.meta.binance.as_ref().and_then(|(kind, wire)| {
            let lane_open = match kind {
                BinanceMarketKind::UsdmPerp => binance_fut_open,
                BinanceMarketKind::Spot => binance_spot_open,
            };
            if lane_open && backfilled_binance.insert(inst.provider_symbol.clone()) {
                marked_binance.push(inst.provider_symbol.clone());
                Some((*kind, wire.clone()))
            } else {
                None
            }
        });
        let want_coinbase = if want_binance.is_none() && coinbase_open {
            state.meta.coinbase.as_ref().and_then(|product_id| {
                if backfilled_coinbase.insert(inst.provider_symbol.clone()) {
                    marked_coinbase.push(inst.provider_symbol.clone());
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
    const BACKFILL_PAGES: usize = 3;
    const COINBASE_BACKFILL_LIMIT: usize = 300;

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

    if trade_jobs.is_empty() {
        return;
    }
    let mut binance_http = BinanceHttpClient::default();
    let mut coinbase_http = CoinbaseHttpClient::default();
    let mut seq = 1u64;

    for TradeBackfillJob {
        symbol_id,
        instrument_id,
        binance: binance_meta,
        coinbase: coinbase_meta,
    } in trade_jobs
    {
        if stop_flag.load(Ordering::Acquire) {
            return;
        }
        let mut fetched_primary = false;
        if let Some((kind, wire_symbol)) = binance_meta
            && let Ok(trades) = binance_http.fetch_recent_agg_trades(
                kind,
                &wire_symbol,
                &instrument_id,
                AGGREGATED_ENTITLEMENT_ID,
                generation,
                &mut seq,
                now_unix_nanos(),
                BACKFILL_PAGES,
                BinanceHttpConfig {
                    timeout: AGGREGATED_VENUE_TIMEOUT,
                    ..BinanceHttpConfig::default()
                },
                stop_flag,
            )
        {
            fetched_primary = !trades.is_empty();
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

        if !fetched_primary
            && let Some(product_id) = coinbase_meta
            && let Ok(trades) = coinbase_http.fetch_recent_trades(
                &product_id,
                &instrument_id,
                AGGREGATED_ENTITLEMENT_ID,
                generation,
                &mut seq,
                now_unix_nanos(),
                COINBASE_BACKFILL_LIMIT,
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
            if !send_backfill_chunks(tx, symbol_id, VenueKind::Coinbase, items) {
                return;
            }
        }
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
    fn aggregated_live_bar_merges_trades_rolls_over_and_ignores_stale_cross_venue_ticks() {
        let period = BarPeriod::time(60).unwrap();
        let mut live = AggregatedLiveBar::new(period);

        // First trade opens the 1m bucket at t=60s.
        let t0 = 60_000_000_000_i64;
        let emitted = live.on_trade(t0 + 5_000_000_000, 100, 2);
        assert_eq!(emitted.len(), 1);
        assert_eq!(emitted[0].exchange_timestamp_unix_nanos, t0);
        assert_eq!(emitted[0].open, 100);
        assert_eq!(emitted[0].volume, 2);

        // Second & third trades in same minute update H/L/C/V and mark dirty.
        assert_eq!(live.on_trade(t0 + 10_000_000_000, 110, 3).len(), 0);
        assert_eq!(live.on_trade(t0 + 20_000_000_000, 95, 5).len(), 0);
        assert!(live.dirty);
        let cur = live.current.unwrap();
        assert_eq!(
            (cur.open, cur.high, cur.low, cur.close, cur.volume),
            (100, 110, 95, 95, 10)
        );

        // Trade in t=180s (skipping 120s) flushes 60s, gap-fills 120s, and opens 180s.
        let t2 = 180_000_000_000_i64;
        let rolled = live.on_trade(t2 + 1_000_000_000, 105, 4);
        assert_eq!(rolled.len(), 3);
        assert_eq!(rolled[0].exchange_timestamp_unix_nanos, t0);
        assert_eq!(rolled[0].volume, 10);
        assert_eq!(rolled[1].exchange_timestamp_unix_nanos, 120_000_000_000);
        assert_eq!(rolled[1].close, 95);
        assert_eq!(rolled[1].volume, 0);
        assert_eq!(rolled[2].exchange_timestamp_unix_nanos, t2);
        assert_eq!(rolled[2].open, 105);

        // Late cross-exchange trade from t=179.9s is ignored so open timestamps never regress.
        assert_eq!(live.on_trade(t2 - 100_000_000, 99, 1).len(), 0);
        assert_eq!(live.current.unwrap().exchange_timestamp_unix_nanos, t2);
        assert_eq!(live.current.unwrap().volume, 4);
    }

    #[test]
    fn forming_seed_preserves_mid_bar_open_high_low_before_or_after_first_trade() {
        let period = BarPeriod::time(60).unwrap();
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
        live_before.merge_seed(seed);
        assert!(!live_before.dirty);
        assert_eq!(
            live_before.on_trade(t0 + 58_000_000_000, 60_645, 2).len(),
            0
        );
        let cur = live_before.current.unwrap();
        assert_eq!(
            (cur.open, cur.high, cur.low, cur.close, cur.volume),
            (60_611, 60_660, 60_610, 60_645, 160)
        );

        // Case 2: Live trade arrives at :58 before history seed finishes.
        let mut live_after = AggregatedLiveBar::new(period);
        assert_eq!(live_after.on_trade(t0 + 58_000_000_000, 60_641, 1).len(), 1);
        live_after.merge_seed(seed);
        assert!(live_after.dirty);
        let cur = live_after.current.unwrap();
        assert_eq!(
            (cur.open, cur.high, cur.low, cur.close, cur.volume),
            (60_611, 60_660, 60_610, 60_641, 158)
        );
    }

    #[test]
    fn aggregated_live_bar_keeps_monotonic_close_and_every_real_venue_trade() {
        let period = BarPeriod::time(60).unwrap();
        let mut live = AggregatedLiveBar::new(period);
        let t0 = 60_000_000_000_i64;
        assert_eq!(live.on_trade(t0 + 10_000_000_000, 100, 2).len(), 1);
        assert_eq!(live.on_trade(t0 + 20_000_000_000, 120, 3).len(), 0);
        // Delayed trade from 15s earlier inside the same bar updates volume but never pulls close back.
        assert_eq!(live.on_trade(t0 + 5_000_000_000, 90, 4).len(), 0);
        let cur = live.current.unwrap();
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

    #[test]
    fn aggregated_instrument_includes_coinbase_in_venue_count_and_label() {
        let key = CanonicalCryptoKey::new("BTC", "USDC", CryptoMarketKind::Spot);
        let inst = AggregatedInstrument {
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
        };
        assert_eq!(inst.venue_count(), 2);
        assert_eq!(inst.venue_label(), "Binance + Coinbase");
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
}
