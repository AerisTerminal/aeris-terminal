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
    BINANCE_FUTURES_MARKET_WS_URL, BINANCE_FUTURES_PUBLIC_WS_URL, BINANCE_SPOT_WS_URL,
    BinanceHttpClient, BinanceHttpConfig, BinanceMarketKind, BinanceOrderBookSync, BinanceWsEvent,
    binance_interval_for_period, book::BookSyncOutcome as BinanceBookOutcome,
    period_for_binance_interval,
};
use aeris_bybit_market_adapter::{
    BYBIT_LINEAR_WS_URL, BYBIT_SPOT_WS_URL, BybitBookState, BybitHttpClient, BybitMarketKind,
    BybitWsEvent,
};
use aeris_coinbase_market_adapter::{
    COINBASE_WS_URL, CoinbaseBookApplyOutcome, CoinbaseBookState, CoinbaseHttpClient,
    CoinbaseHttpConfig, CoinbaseWsEvent,
};
use aeris_crypto_common::{
    BookLevelUpdate, CanonicalCryptoKey, CryptoError, CryptoMarketKind, CryptoResult,
    LiquidationBucket, LiquidationLedger, LocalOrderBook, TradeDedupRing, merge_books,
};
use aeris_hyperliquid_market_adapter::{
    HYPERLIQUID_WS_URL, HyperliquidHttpClient, HyperliquidHttpConfig, HyperliquidMarketKind,
    WsClientEvent as HlWsEvent,
};
use aeris_market_data::{BarPeriod, EventMetadata, MarketBar, MarketTrade, QualifiedTimestamp};
use aeris_market_engine::{
    MarketStream, ProviderCapabilities as EngineProviderCapabilities, StreamRequirements,
    fence::{Fenced, ProviderTag},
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
use aeris_okx_market_adapter::{
    OKX_PUBLIC_WS_URL, OkxBookApplyOutcome, OkxBookState, OkxHttpClient, OkxMarketKind, OkxWsEvent,
};
use aeris_platform_runtime::{MarketSocket, MarketSocketEvent};
use aeris_provider_spi::HistoryInstrument;

use crate::crypto_runtime::{
    CATALOG_POLL_INTERVAL, CATALOG_REFRESH_INTERVAL, CryptoCatalogControl, CryptoCatalogEvent,
    CryptoDemand, CryptoHistorySource, CryptoRealtimeControl, CryptoRealtimeEvent,
    IDLE_CONTROL_POLL, SharedCryptoCatalogs, SharedLiquidationLedgers, build_install_instrument,
    crypto_provider_spec, emit_data, emit_lifecycle, now_unix_nanos, publish_catalog_event,
    reject_catalog,
};

pub(crate) const AGGREGATED_ACCOUNT_ID: &str = "crypto-agg-public";
pub(crate) const AGGREGATED_ENTITLEMENT_ID: &str = "crypto-agg-public";
const CATALOG_WORKER_NAME: &str = "aeris-crypto-agg-catalog";
const PROVIDER_WORKER_NAME: &str = "aeris-crypto-agg-provider";
const BOOK_PUBLISH_INTERVAL: Duration = Duration::from_millis(100);
const CANDLE_PUBLISH_INTERVAL: Duration = Duration::from_millis(33);
const MAX_GAP_FILL_BARS: usize = 10;
/// Bounded per-venue timeout for best-effort multi-venue catalog and socket
/// startup so one unreachable or geo-blocked exchange cannot stall the whole
/// aggregated feed.
const AGGREGATED_VENUE_TIMEOUT: Duration = Duration::from_secs(3);
const VENUE_STALE_TIMEOUT: Duration = Duration::from_secs(15);
const VENUE_RECONNECT_INTERVAL: Duration = Duration::from_secs(5);
const PING_INTERVAL: Duration = Duration::from_secs(20);
const RESYNC_COOLDOWN: Duration = Duration::from_secs(2);
const ONE_FIXED: i64 = 100_000_000;
/// Maximum aggregated book levels published per side. Keeps the combined outer price span
/// across Binance (1,000), Bybit (500), OKX (400), and Coinbase (1,000) without trimming deep
/// resting walls before chart-side row aggregation.
const MAXIMUM_AGGREGATED_BOOK_LEVELS: usize = 2_000;
const MAX_FRAMES_PER_POLL: usize = 256;
const SOCKET_POLL_TIMEOUT: Duration = Duration::from_millis(1);
const IDLE_POLL_SLEEP: Duration = Duration::from_millis(2);
const CANDLE_EMIT_BACKPRESSURE: Duration = Duration::from_millis(250);
const CANDLE_EMIT_POLL: Duration = Duration::from_millis(5);
/// Maximum exchange-clock lag allowed for a trade to mutate live OHLC candlesticks.
const MAX_LIVE_TRADE_LAG_NANOS: i64 = 3_000_000_000;
/// Small grace window before socket subscribe time so only real-time trades (never initial WS
/// snapshots) build live candlesticks.
const SNAPSHOT_GRACE_NANOS: i64 = 1_500_000_000;
/// Secondary venue ticks more than 1.5s behind the primary venue's latest exchange timestamp or
/// diverging by more than 0.30% from a fresh primary price do not pull candle OHLC off-market.
const PRIMARY_CLOCK_LAG_GUARD_NANOS: i64 = 1_500_000_000;
const PRIMARY_PRICE_FRESHNESS: Duration = Duration::from_secs(5);
const PRIMARY_OUTLIER_BPS: u128 = 30;
const DEPTH_SNAPSHOT_CAP: usize = 1_000;
const DEPTH_RESYNC_CHANNEL_CAP: usize = 32;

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

/// Venue that supplied the canonical history/forming bar seed for an aggregated symbol.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum AggregatedHistoryVenue {
    Binance,
    Bybit,
    Okx,
    Coinbase,
    Hyperliquid,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct FormingSeedEntry {
    pub bar: MarketBar,
    pub venue: AggregatedHistoryVenue,
}

/// Shared catalog state accessible by both history and realtime workers.
pub(crate) type SharedAggregatedCatalog = Arc<RwLock<AggregatedCatalog>>;
/// Shared forming-bar seeds written by covering history fetches so live trade-built
/// candles preserve the full open/high/low/volume of a bar opened mid-period.
pub(crate) type SharedFormingSeeds = Arc<RwLock<BTreeMap<(String, String), FormingSeedEntry>>>;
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
    venue: AggregatedHistoryVenue,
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
            FormingSeedEntry {
                bar: forming.bar,
                venue,
            },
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
) -> CryptoResult<(HistorySnapshot, AggregatedHistoryVenue)> {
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
            return Ok((snap, AggregatedHistoryVenue::Binance));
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
            return Ok((snap, AggregatedHistoryVenue::Bybit));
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
            return Ok((snap, AggregatedHistoryVenue::Okx));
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
            return Ok((snap, AggregatedHistoryVenue::Coinbase));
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
            return Ok((snap, AggregatedHistoryVenue::Hyperliquid));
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

/// Emits a candle update with short bounded backpressure so bar rollovers are never silently
/// dropped by transient `Trades`/`Depth` bursts.
fn emit_candle(
    sink: ProviderEventSink,
    events: &SyncSender<Fenced<ProviderTag, CryptoRealtimeEvent>>,
    event: CryptoRealtimeEvent,
    wake: &ProviderCoordinatorWake,
    stop: &Arc<AtomicBool>,
) {
    let deadline = Instant::now() + CANDLE_EMIT_BACKPRESSURE;
    let mut pending = Fenced {
        epoch: sink.epoch,
        value: event,
    };
    loop {
        if stop.load(Ordering::Acquire) {
            return;
        }
        match events.try_send(pending) {
            Ok(()) => {
                wake.notify();
                return;
            }
            Err(mpsc::TrySendError::Disconnected(_)) => return,
            Err(mpsc::TrySendError::Full(returned)) => {
                if Instant::now() >= deadline {
                    return;
                }
                pending = returned;
                thread::sleep(CANDLE_EMIT_POLL);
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

/// Per-instrument aggregated state holding each constituent venue's live book
/// and trade-built live candles.
struct AggregatedInstrumentState {
    meta: AggregatedInstrument,
    primary_venue: AggregatedHistoryVenue,
    primary_price: Option<(i64, i64, Instant)>,
    binance_book: BinanceOrderBookSync,
    binance_updated_at: Option<Instant>,
    bybit_book: BybitBookState,
    bybit_updated_at: Option<Instant>,
    okx_book: OkxBookState,
    okx_updated_at: Option<Instant>,
    coinbase_book: CoinbaseBookState,
    coinbase_updated_at: Option<Instant>,
    hl_book: LocalOrderBook,
    hl_updated_at: Option<Instant>,
    live_bars: BTreeMap<String, AggregatedLiveBar>,
    last_book_publish: Instant,
    book_dirty: bool,
    last_resync: Option<Instant>,
}

impl AggregatedInstrumentState {
    fn new(meta: AggregatedInstrument) -> Self {
        let bin_kind = meta
            .binance
            .as_ref()
            .map_or(BinanceMarketKind::UsdmPerp, |(k, _)| *k);
        let primary_venue = if meta.binance.is_some() {
            AggregatedHistoryVenue::Binance
        } else if meta.bybit.is_some() {
            AggregatedHistoryVenue::Bybit
        } else if meta.okx.is_some() {
            AggregatedHistoryVenue::Okx
        } else if meta.coinbase.is_some() {
            AggregatedHistoryVenue::Coinbase
        } else {
            AggregatedHistoryVenue::Hyperliquid
        };
        Self {
            meta,
            primary_venue,
            primary_price: None,
            binance_book: BinanceOrderBookSync::new(bin_kind),
            binance_updated_at: None,
            bybit_book: BybitBookState::new(),
            bybit_updated_at: None,
            okx_book: OkxBookState::new(),
            okx_updated_at: None,
            coinbase_book: CoinbaseBookState::new(),
            coinbase_updated_at: None,
            hl_book: LocalOrderBook::new(20),
            hl_updated_at: None,
            live_bars: BTreeMap::new(),
            last_book_publish: Instant::now(),
            book_dirty: false,
            last_resync: None,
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
            if let Some(entry) = guard.get(&(self.meta.provider_symbol.clone(), interval.clone())) {
                self.primary_venue = entry.venue;
                bar_state.merge_seed(entry.bar);
            }
        }
    }

    fn should_accept_live_bar_trade(
        &mut self,
        venue: AggregatedHistoryVenue,
        venue_connected_nanos: i64,
        ts_nanos: i64,
        received_nanos: i64,
        price: i64,
    ) -> bool {
        // Drop initial WS subscription snapshots and stalled backlog trades (> 3s old).
        if venue_connected_nanos > 0
            && ts_nanos.saturating_add(SNAPSHOT_GRACE_NANOS) < venue_connected_nanos
        {
            return false;
        }
        if received_nanos.saturating_sub(ts_nanos) > MAX_LIVE_TRADE_LAG_NANOS {
            return false;
        }
        let now = Instant::now();
        if venue == self.primary_venue {
            let should_update = self
                .primary_price
                .is_none_or(|(_, last_ts, _)| ts_nanos >= last_ts);
            if should_update {
                self.primary_price = Some((price, ts_nanos, now));
            }
            return true;
        }
        if let Some((primary_px, primary_ts, observed_at)) = self.primary_price
            && now.saturating_duration_since(observed_at) <= PRIMARY_PRICE_FRESHNESS
            && primary_px > 0
        {
            if ts_nanos.saturating_add(PRIMARY_CLOCK_LAG_GUARD_NANOS) < primary_ts {
                return false;
            }
            let diff = i128::from(price).abs_diff(i128::from(primary_px));
            let outlier_limit = u128::try_from(primary_px)
                .unwrap_or(0)
                .saturating_mul(PRIMARY_OUTLIER_BPS);
            if diff.saturating_mul(10_000) > outlier_limit {
                return false;
            }
        }
        true
    }

    #[allow(clippy::too_many_arguments)]
    fn record_trade(
        &mut self,
        venue: AggregatedHistoryVenue,
        venue_connected_nanos: i64,
        trade: &MarketTrade,
        sink: ProviderEventSink,
        events: &SyncSender<Fenced<ProviderTag, CryptoRealtimeEvent>>,
        wake: &ProviderCoordinatorWake,
        stop: &Arc<AtomicBool>,
        generation: u64,
    ) {
        if self.live_bars.is_empty() {
            return;
        }
        let received_nanos = trade.metadata.timestamps.received_unix_nanos;
        let ts_nanos = trade
            .metadata
            .timestamps
            .exchange_unix_nanos
            .unwrap_or(received_nanos);
        if !self.should_accept_live_bar_trade(
            venue,
            venue_connected_nanos,
            ts_nanos,
            received_nanos,
            trade.price,
        ) {
            return;
        }
        for (interval, bar_state) in &mut self.live_bars {
            for bar in bar_state.on_trade(ts_nanos, trade.price, trade.quantity) {
                emit_candle(
                    sink,
                    events,
                    CryptoRealtimeEvent::Candle(
                        generation,
                        self.meta.provider_symbol.clone(),
                        interval.clone(),
                        bar,
                    ),
                    wake,
                    stop,
                );
            }
        }
    }

    fn flush_dirty_candles(
        &mut self,
        now: Instant,
        sink: ProviderEventSink,
        events: &SyncSender<Fenced<ProviderTag, CryptoRealtimeEvent>>,
        wake: &ProviderCoordinatorWake,
        stop: &Arc<AtomicBool>,
        generation: u64,
    ) {
        for (interval, bar_state) in &mut self.live_bars {
            if bar_state.dirty
                && now.saturating_duration_since(bar_state.last_emit) >= CANDLE_PUBLISH_INTERVAL
                && let Some(bar) = bar_state.current
            {
                emit_candle(
                    sink,
                    events,
                    CryptoRealtimeEvent::Candle(
                        generation,
                        self.meta.provider_symbol.clone(),
                        interval.clone(),
                        bar,
                    ),
                    wake,
                    stop,
                );
                bar_state.dirty = false;
                bar_state.last_emit = now;
            }
        }
    }

    fn healthy_books(&self, now: Instant) -> Vec<&LocalOrderBook> {
        let mut out = Vec::with_capacity(5);
        if self.binance_book.is_synced()
            && self
                .binance_updated_at
                .is_some_and(|t| now.saturating_duration_since(t) <= VENUE_STALE_TIMEOUT)
        {
            out.push(self.binance_book.local_book());
        }
        if self.bybit_book.is_synced()
            && self
                .bybit_updated_at
                .is_some_and(|t| now.saturating_duration_since(t) <= VENUE_STALE_TIMEOUT)
        {
            out.push(self.bybit_book.local_book());
        }
        if self.okx_book.is_synced()
            && self
                .okx_updated_at
                .is_some_and(|t| now.saturating_duration_since(t) <= VENUE_STALE_TIMEOUT)
        {
            out.push(self.okx_book.local_book());
        }
        if self.coinbase_book.is_synced()
            && self
                .coinbase_updated_at
                .is_some_and(|t| now.saturating_duration_since(t) <= VENUE_STALE_TIMEOUT)
        {
            out.push(self.coinbase_book.local_book());
        }
        if self.hl_book.is_synced()
            && self
                .hl_updated_at
                .is_some_and(|t| now.saturating_duration_since(t) <= VENUE_STALE_TIMEOUT)
        {
            out.push(&self.hl_book);
        }
        out
    }
}

fn restamp_trade(
    mut trade: MarketTrade,
    venue_prefix: &str,
    instrument_id: &str,
    generation: u64,
    seq: u64,
) -> MarketTrade {
    trade.metadata.provider_id = "crypto_agg".to_string();
    trade.metadata.instrument_id = instrument_id.to_string();
    trade.metadata.entitlement_id = AGGREGATED_ENTITLEMENT_ID.to_string();
    trade.metadata.session_generation = generation;
    trade.metadata.source_sequence = seq;
    trade.trade_id = format!("{venue_prefix}:{}", trade.trade_id);
    trade
}

#[allow(clippy::too_many_lines, clippy::too_many_arguments)]
fn run_realtime(
    controls: &Receiver<CryptoRealtimeControl>,
    events: &SyncSender<Fenced<ProviderTag, CryptoRealtimeEvent>>,
    stop: &Arc<AtomicBool>,
    ws_generation: &Arc<AtomicU64>,
    wake: &ProviderCoordinatorWake,
    shared_catalog: &SharedAggregatedCatalog,
    shared_catalogs: &SharedCryptoCatalogs,
    shared_seeds: &SharedFormingSeeds,
    shared_liquidations: &Arc<SharedLiquidationLedgers>,
) {
    let mut demand = CryptoDemand::default();

    loop {
        if stop.load(Ordering::Acquire) {
            return;
        }
        let sink = match controls.recv_timeout(IDLE_CONTROL_POLL) {
            Ok(CryptoRealtimeControl::Connect(sink)) => sink,
            Ok(CryptoRealtimeControl::Subscribe(next)) => {
                demand = next;
                continue;
            }
            Ok(CryptoRealtimeControl::Stop) | Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => return,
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

        let mut states: BTreeMap<String, AggregatedInstrumentState> = BTreeMap::new();
        let mut sockets = VenueSockets::default();
        let mut last_ping = Instant::now();
        let mut last_reconnect_attempt = Instant::now();
        let mut dedup: TradeDedupRing<String> = TradeDedupRing::new(8_192);
        let mut backfilled_trades: BTreeSet<String> = BTreeSet::new();
        let mut backfilled_okx_liqs: BTreeSet<String> = BTreeSet::new();
        let (backfill_tx, backfill_rx) = mpsc::sync_channel::<BackfillResultBatch>(32);
        let (depth_tx, depth_rx) = mpsc::sync_channel::<(
            BinanceMarketKind,
            String,
            Option<aeris_binance_market_adapter::book::BinanceDepthSnapshot>,
        )>(DEPTH_RESYNC_CHANNEL_CAP);
        let mut depth_inflight: BTreeSet<(BinanceMarketKind, String)> = BTreeSet::new();
        let mut seq: u64 = 0;
        let mut demand_dirty = true;
        let mut connected = false;
        let mut failed = false;

        'session: loop {
            if stop.load(Ordering::Acquire) {
                sockets.close_all();
                return;
            }
            while let Ok(ctrl) = controls.try_recv() {
                match ctrl {
                    CryptoRealtimeControl::Connect(_) | CryptoRealtimeControl::Stop => {
                        sockets.close_all();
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
                            states
                                .insert(key.clone(), AggregatedInstrumentState::new(meta.clone()));
                        }
                    }
                }
                for state in states.values_mut() {
                    state.sync_candle_intervals(&demand, shared_seeds);
                }

                // Incrementally reconcile venue sockets without closing already-healthy connections.
                reconcile_venue_sockets(&states, stop, &mut sockets);
                last_reconnect_attempt = Instant::now();
                if !sockets.has_any_socket() && !needed_keys.is_empty() {
                    failed = true;
                    break 'session;
                }
                if !connected && sockets.has_any_socket() {
                    if !emit_lifecycle(
                        sink,
                        events,
                        CryptoRealtimeEvent::Connected(generation),
                        wake,
                        stop,
                    ) {
                        sockets.close_all();
                        return;
                    }
                    connected = true;
                    last_ping = Instant::now();
                }

                // Launch REST trade backfill & OKX swap liquidation fetch off the WS thread.
                schedule_background_rest_sync(
                    &demand,
                    &states,
                    &sockets,
                    &mut backfilled_trades,
                    &mut backfilled_okx_liqs,
                    shared_liquidations,
                    &backfill_tx,
                    stop,
                    generation,
                );
                demand_dirty = false;
            } else if !states.is_empty()
                && last_reconnect_attempt.elapsed() >= VENUE_RECONNECT_INTERVAL
                && sockets.has_missing_needed(&states)
            {
                reconcile_venue_sockets(&states, stop, &mut sockets);
                last_reconnect_attempt = Instant::now();
            }

            if last_ping.elapsed() >= PING_INTERVAL {
                send_venue_pings(&mut sockets);
                last_ping = Instant::now();
            }

            let mut frames_processed: usize = 0;

            // Drain completed background REST depth snapshots without blocking WS.
            while let Ok((kind, sym, maybe_snap)) = depth_rx.try_recv() {
                depth_inflight.remove(&(kind, sym.clone()));
                if let Some(snap) = maybe_snap
                    && let Some(state) = states
                        .values_mut()
                        .find(|s| s.meta.binance.as_ref() == Some(&(kind, sym.clone())))
                    && state.binance_book.apply_rest_snapshot(&snap).is_ok()
                {
                    state.binance_updated_at = Some(Instant::now());
                    state.book_dirty = true;
                    frames_processed += 1;
                }
            }

            // Drain background REST trade backfill batches with single-owner dedup + seq.
            while let Ok(batch_msg) = backfill_rx.try_recv() {
                if let Some(state) = states.get(&batch_msg.provider_symbol) {
                    let mut out = Vec::new();
                    for (dedup_key, raw_trade) in batch_msg.items {
                        if dedup.insert(dedup_key) {
                            seq = seq.saturating_add(1).max(1);
                            out.push(restamp_trade(
                                raw_trade,
                                batch_msg.venue_prefix,
                                &state.meta.instrument_id,
                                generation,
                                seq,
                            ));
                        }
                    }
                    if !out.is_empty() {
                        frames_processed += out.len();
                        emit_data(
                            sink,
                            events,
                            CryptoRealtimeEvent::Trades(generation, out),
                            wake,
                        );
                    }
                }
            }

            // 1. Binance Futures (market + public) & Spot
            for (kind, slot, active_streams, connected_nanos) in [
                (
                    BinanceMarketKind::UsdmPerp,
                    &mut sockets.bin_fut_market,
                    &mut sockets.bin_fut_market_streams,
                    sockets.bin_fut_market_connected_nanos,
                ),
                (
                    BinanceMarketKind::UsdmPerp,
                    &mut sockets.bin_fut_public,
                    &mut sockets.bin_fut_public_streams,
                    sockets.bin_fut_public_connected_nanos,
                ),
                (
                    BinanceMarketKind::Spot,
                    &mut sockets.bin_spot,
                    &mut sockets.bin_spot_streams,
                    sockets.bin_spot_connected_nanos,
                ),
            ] {
                if slot.is_some() {
                    frames_processed += drain_socket(slot, |text| {
                        poll_binance_agg(
                            kind,
                            connected_nanos,
                            text,
                            &mut states,
                            &depth_tx,
                            &mut depth_inflight,
                            &shared_liquidations.binance,
                            &mut dedup,
                            sink,
                            events,
                            wake,
                            stop,
                            generation,
                            &mut seq,
                        );
                    });
                    if slot.is_none() {
                        active_streams.clear();
                    }
                }
            }

            // 2. Bybit Linear & Spot
            for (kind, slot, active_topics, connected_nanos) in [
                (
                    BybitMarketKind::Linear,
                    &mut sockets.byb_lin,
                    &mut sockets.byb_lin_topics,
                    sockets.byb_lin_connected_nanos,
                ),
                (
                    BybitMarketKind::Spot,
                    &mut sockets.byb_spot,
                    &mut sockets.byb_spot_topics,
                    sockets.byb_spot_connected_nanos,
                ),
            ] {
                if slot.is_some() {
                    frames_processed += drain_socket(slot, |text| {
                        poll_bybit_agg(
                            kind,
                            connected_nanos,
                            text,
                            &mut states,
                            &shared_liquidations.bybit,
                            &mut dedup,
                            sink,
                            events,
                            wake,
                            stop,
                            generation,
                            &mut seq,
                        );
                    });
                    if slot.is_none() {
                        active_topics.clear();
                    }
                }
            }

            // 3. OKX Public
            if sockets.okx.is_some() {
                let connected_nanos = sockets.okx_connected_nanos;
                frames_processed += drain_socket(&mut sockets.okx, |text| {
                    poll_okx_agg(
                        connected_nanos,
                        text,
                        &mut states,
                        &shared_liquidations.okx,
                        &mut dedup,
                        sink,
                        events,
                        wake,
                        stop,
                        generation,
                        &mut seq,
                    );
                });
                if sockets.okx.is_none() {
                    sockets.okx_args.clear();
                }
            }

            // 4. Coinbase Spot
            if sockets.coinbase.is_some() {
                let connected_nanos = sockets.coinbase_connected_nanos;
                frames_processed += drain_socket(&mut sockets.coinbase, |text| {
                    poll_coinbase_agg(
                        connected_nanos,
                        text,
                        &mut states,
                        &mut dedup,
                        sink,
                        events,
                        wake,
                        stop,
                        generation,
                        &mut seq,
                    );
                });
                if sockets.coinbase.is_none() {
                    sockets.cb_products.clear();
                }
            }

            // 5. Hyperliquid
            if sockets.hl.is_some() {
                let connected_nanos = sockets.hl_connected_nanos;
                frames_processed += drain_socket(&mut sockets.hl, |text| {
                    poll_hl_agg(
                        connected_nanos,
                        text,
                        &mut states,
                        &mut dedup,
                        sink,
                        events,
                        wake,
                        stop,
                        generation,
                        &mut seq,
                    );
                });
                if sockets.hl.is_none() {
                    sockets.hl_coins.clear();
                }
            }

            // 6. Flush trade-built aggregated candles (30fps) and merged order books (10fps)
            let now = Instant::now();
            let received_nanos = now_unix_nanos();
            for state in states.values_mut() {
                state.apply_forming_seeds(shared_seeds);
                state.flush_dirty_candles(now, sink, events, wake, stop, generation);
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

            if frames_processed == 0 {
                thread::sleep(if sockets.has_any_socket() {
                    IDLE_POLL_SLEEP
                } else {
                    Duration::from_millis(10)
                });
            }
        }

        sockets.close_all();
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

struct BackfillResultBatch {
    provider_symbol: String,
    venue_prefix: &'static str,
    items: Vec<(String, MarketTrade)>,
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

fn send_venue_pings(sockets: &mut VenueSockets) {
    if let Some(s) = sockets.byb_lin.as_mut()
        && s.send_text(&aeris_bybit_market_adapter::build_ping())
            .is_err()
    {
        if let Some(mut closed) = sockets.byb_lin.take() {
            closed.close();
        }
        sockets.byb_lin_topics.clear();
    }
    if let Some(s) = sockets.byb_spot.as_mut()
        && s.send_text(&aeris_bybit_market_adapter::build_ping())
            .is_err()
    {
        if let Some(mut closed) = sockets.byb_spot.take() {
            closed.close();
        }
        sockets.byb_spot_topics.clear();
    }
    if let Some(s) = sockets.okx.as_mut()
        && s.send_text(&aeris_okx_market_adapter::build_ping())
            .is_err()
    {
        if let Some(mut closed) = sockets.okx.take() {
            closed.close();
        }
        sockets.okx_args.clear();
    }
    if let Some(s) = sockets.hl.as_mut()
        && s.send_text(&aeris_hyperliquid_market_adapter::build_ping())
            .is_err()
    {
        if let Some(mut closed) = sockets.hl.take() {
            closed.close();
        }
        sockets.hl_coins.clear();
    }
}

#[derive(Default)]
struct VenueSockets {
    bin_fut_market: Option<MarketSocket>,
    bin_fut_market_streams: BTreeSet<String>,
    bin_fut_market_connected_nanos: i64,
    bin_fut_public: Option<MarketSocket>,
    bin_fut_public_streams: BTreeSet<String>,
    bin_fut_public_connected_nanos: i64,
    bin_spot: Option<MarketSocket>,
    bin_spot_streams: BTreeSet<String>,
    bin_spot_connected_nanos: i64,
    bin_req_id: u64,
    byb_lin: Option<MarketSocket>,
    byb_lin_topics: BTreeSet<String>,
    byb_lin_connected_nanos: i64,
    byb_spot: Option<MarketSocket>,
    byb_spot_topics: BTreeSet<String>,
    byb_spot_connected_nanos: i64,
    okx: Option<MarketSocket>,
    okx_args: BTreeSet<(String, String)>,
    okx_connected_nanos: i64,
    coinbase: Option<MarketSocket>,
    cb_products: BTreeSet<String>,
    coinbase_connected_nanos: i64,
    hl: Option<MarketSocket>,
    hl_coins: BTreeSet<String>,
    hl_connected_nanos: i64,
}

impl VenueSockets {
    const fn has_any_socket(&self) -> bool {
        self.bin_fut_market.is_some()
            || self.bin_fut_public.is_some()
            || self.bin_spot.is_some()
            || self.byb_lin.is_some()
            || self.byb_spot.is_some()
            || self.okx.is_some()
            || self.coinbase.is_some()
            || self.hl.is_some()
    }

    fn has_missing_needed(&self, states: &BTreeMap<String, AggregatedInstrumentState>) -> bool {
        let mut need_bin_fut = false;
        let mut need_bin_spot = false;
        let mut need_byb_lin = false;
        let mut need_byb_spot = false;
        let mut need_okx = false;
        let mut need_cb = false;
        let mut need_hl = false;
        for state in states.values() {
            if let Some((k, _)) = &state.meta.binance {
                match k {
                    BinanceMarketKind::UsdmPerp => need_bin_fut = true,
                    BinanceMarketKind::Spot => need_bin_spot = true,
                }
            }
            if let Some((k, _)) = &state.meta.bybit {
                match k {
                    BybitMarketKind::Linear => need_byb_lin = true,
                    BybitMarketKind::Spot => need_byb_spot = true,
                }
            }
            need_okx |= state.meta.okx.is_some();
            need_cb |= state.meta.coinbase.is_some();
            need_hl |= state.meta.hyperliquid.is_some();
        }
        (need_bin_fut && (self.bin_fut_market.is_none() || self.bin_fut_public.is_none()))
            || (need_bin_spot && self.bin_spot.is_none())
            || (need_byb_lin && self.byb_lin.is_none())
            || (need_byb_spot && self.byb_spot.is_none())
            || (need_okx && self.okx.is_none())
            || (need_cb && self.coinbase.is_none())
            || (need_hl && self.hl.is_none())
    }

    fn close_all(&mut self) {
        for slot in [
            &mut self.bin_fut_market,
            &mut self.bin_fut_public,
            &mut self.bin_spot,
            &mut self.byb_lin,
            &mut self.byb_spot,
            &mut self.okx,
            &mut self.coinbase,
            &mut self.hl,
        ] {
            if let Some(mut sock) = slot.take() {
                sock.close();
            }
        }
        self.bin_fut_market_streams.clear();
        self.bin_fut_public_streams.clear();
        self.bin_spot_streams.clear();
        self.byb_lin_topics.clear();
        self.byb_spot_topics.clear();
        self.okx_args.clear();
        self.cb_products.clear();
        self.hl_coins.clear();
    }
}

fn drain_socket(slot: &mut Option<MarketSocket>, mut on_text: impl FnMut(&str)) -> usize {
    let mut count = 0usize;
    for idx in 0..MAX_FRAMES_PER_POLL {
        let timeout = if idx == 0 {
            SOCKET_POLL_TIMEOUT
        } else {
            Duration::from_millis(1)
        };
        let Some(sock) = slot.as_mut() else {
            return count;
        };
        match sock.read_event(Instant::now() + timeout) {
            Ok(MarketSocketEvent::Text(text)) => {
                count += 1;
                on_text(&text);
            }
            Ok(MarketSocketEvent::Pong) => {}
            Err(err) if err.is_read_timeout() => return count,
            Err(_) => {
                if let Some(mut s) = slot.take() {
                    s.close();
                }
                return count;
            }
        }
    }
    count
}

#[allow(clippy::too_many_arguments)]
fn schedule_background_rest_sync(
    demand: &CryptoDemand,
    states: &BTreeMap<String, AggregatedInstrumentState>,
    sockets: &VenueSockets,
    backfilled_trades: &mut BTreeSet<String>,
    backfilled_okx_liqs: &mut BTreeSet<String>,
    shared_liquidations: &Arc<SharedLiquidationLedgers>,
    backfill_tx: &SyncSender<BackfillResultBatch>,
    stop: &Arc<AtomicBool>,
    generation: u64,
) {
    backfilled_trades.retain(|sym| demand.trades.iter().any(|t| t.provider_symbol == *sym));
    backfilled_okx_liqs.retain(|sym| states.contains_key(sym));

    let mut trade_jobs = Vec::new();
    let binance_connected = sockets.bin_fut_market.is_some() || sockets.bin_spot.is_some();
    let coinbase_connected = sockets.coinbase.is_some();
    for inst in &demand.trades {
        if !backfilled_trades.insert(inst.provider_symbol.clone()) {
            continue;
        }
        if let Some(state) = states.get(&inst.provider_symbol) {
            trade_jobs.push(TradeBackfillJob {
                provider_symbol: inst.provider_symbol.clone(),
                instrument_id: state.meta.instrument_id.clone(),
                binance: state.meta.binance.clone(),
                coinbase: state.meta.coinbase.clone(),
            });
        }
    }

    let mut okx_liq_jobs = Vec::new();
    if sockets.okx.is_some() {
        for (key, state) in states {
            if backfilled_okx_liqs.insert(key.clone())
                && let Some((OkxMarketKind::Swap, inst_id, ct)) = &state.meta.okx
            {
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

    let tx = backfill_tx.clone();
    let liq_ledgers = Arc::clone(shared_liquidations);
    let stop_flag = Arc::clone(stop);
    let _ = thread::Builder::new()
        .name("aeris-crypto-agg-backfill".to_string())
        .spawn(move || {
            run_background_rest_sync(
                okx_liq_jobs,
                trade_jobs,
                binance_connected,
                coinbase_connected,
                generation,
                &liq_ledgers,
                &tx,
                &stop_flag,
            );
        });
}

struct TradeBackfillJob {
    provider_symbol: String,
    instrument_id: String,
    binance: Option<(BinanceMarketKind, String)>,
    coinbase: Option<String>,
}

#[allow(clippy::too_many_arguments)]
fn run_background_rest_sync(
    okx_liq_jobs: Vec<(String, f64)>,
    trade_jobs: Vec<TradeBackfillJob>,
    binance_connected: bool,
    coinbase_connected: bool,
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
        provider_symbol,
        instrument_id,
        binance: binance_meta,
        coinbase: coinbase_meta,
    } in trade_jobs
    {
        if stop_flag.load(Ordering::Acquire) {
            return;
        }
        let mut fetched_primary = false;
        if binance_connected
            && let Some((kind, wire_symbol)) = binance_meta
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
            let items = trades
                .into_iter()
                .map(|(agg_id, raw_trade)| (format!("bin:{agg_id}"), raw_trade));
            if !send_backfill_chunks(tx, &provider_symbol, "bin", items) {
                return;
            }
        }

        if !fetched_primary
            && coinbase_connected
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
            let items = trades
                .into_iter()
                .map(|(trade_id, raw_trade)| (format!("cb:{product_id}:{trade_id}"), raw_trade));
            if !send_backfill_chunks(tx, &provider_symbol, "cb", items) {
                return;
            }
        }
    }
}

fn send_backfill_chunks(
    tx: &SyncSender<BackfillResultBatch>,
    provider_symbol: &str,
    venue_prefix: &'static str,
    trades: impl Iterator<Item = (String, MarketTrade)>,
) -> bool {
    const CHUNK_SIZE: usize = 500;
    let mut chunk = Vec::with_capacity(CHUNK_SIZE);
    for item in trades {
        chunk.push(item);
        if chunk.len() >= CHUNK_SIZE
            && tx
                .send(BackfillResultBatch {
                    provider_symbol: provider_symbol.to_string(),
                    venue_prefix,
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
                provider_symbol: provider_symbol.to_string(),
                venue_prefix,
                items: chunk,
            })
            .is_ok()
}

fn reconcile_string_set_socket(
    slot: &mut Option<MarketSocket>,
    active: &mut BTreeSet<String>,
    desired: &BTreeSet<String>,
    connected_nanos: &mut i64,
    build_sub: impl Fn(&[String]) -> String,
    build_unsub: impl Fn(&[String]) -> String,
) {
    if desired.is_empty() {
        if let Some(mut s) = slot.take() {
            s.close();
        }
        active.clear();
        *connected_nanos = 0;
        return;
    }
    let Some(sock) = slot.as_mut() else {
        return;
    };
    let to_unsub: Vec<String> = active.difference(desired).cloned().collect();
    let to_sub: Vec<String> = desired.difference(active).cloned().collect();
    if !to_unsub.is_empty() {
        if sock.send_text(&build_unsub(&to_unsub)).is_err() {
            if let Some(mut s) = slot.take() {
                s.close();
            }
            active.clear();
            *connected_nanos = 0;
            return;
        }
        for s in to_unsub {
            active.remove(&s);
        }
    }
    if !to_sub.is_empty() {
        if sock.send_text(&build_sub(&to_sub)).is_err() {
            if let Some(mut s) = slot.take() {
                s.close();
            }
            active.clear();
            *connected_nanos = 0;
            return;
        }
        *connected_nanos = now_unix_nanos();
        for s in to_sub {
            active.insert(s);
        }
    }
}

#[allow(clippy::too_many_lines)]
fn reconcile_venue_sockets(
    states: &BTreeMap<String, AggregatedInstrumentState>,
    stop: &Arc<AtomicBool>,
    sockets: &mut VenueSockets,
) {
    let mut bin_fut_market_streams = BTreeSet::new();
    let mut bin_fut_public_streams = BTreeSet::new();
    let mut bin_spot_streams = BTreeSet::new();
    let mut byb_lin_topics = BTreeSet::new();
    let mut byb_spot_topics = BTreeSet::new();
    let mut okx_args = BTreeSet::new();
    let mut cb_products = BTreeSet::new();
    let mut hl_coins = BTreeSet::new();

    let mut okx_has_swap = false;
    for state in states.values() {
        if let Some((kind, sym)) = &state.meta.binance {
            let lower = sym.to_ascii_lowercase();
            match kind {
                BinanceMarketKind::UsdmPerp => {
                    bin_fut_market_streams.insert(format!("{lower}@aggTrade"));
                    bin_fut_market_streams.insert(format!("{lower}@forceOrder"));
                    bin_fut_public_streams.insert(format!("{lower}@depth@100ms"));
                }
                BinanceMarketKind::Spot => {
                    bin_spot_streams.insert(format!("{lower}@aggTrade"));
                    bin_spot_streams.insert(format!("{lower}@depth@100ms"));
                }
            }
        }
        if let Some((kind, sym)) = &state.meta.bybit {
            let target = match kind {
                BybitMarketKind::Linear => &mut byb_lin_topics,
                BybitMarketKind::Spot => &mut byb_spot_topics,
            };
            target.insert(format!("publicTrade.{sym}"));
            target.insert(format!("orderbook.200.{sym}"));
            if *kind == BybitMarketKind::Linear {
                target.insert(format!("allLiquidation.{sym}"));
            }
        }
        if let Some((kind, inst_id, _)) = &state.meta.okx {
            okx_args.insert(("trades".to_string(), inst_id.clone()));
            okx_args.insert(("books".to_string(), inst_id.clone()));
            if *kind == OkxMarketKind::Swap {
                okx_has_swap = true;
            }
        }
        if let Some(product_id) = &state.meta.coinbase {
            cb_products.insert(product_id.clone());
        }
        if let Some(coin) = &state.meta.hyperliquid {
            hl_coins.insert(coin.clone());
        }
    }
    if okx_has_swap {
        okx_args.insert(("liquidation-orders".to_string(), "SWAP".to_string()));
    }

    sockets.bin_req_id = sockets.bin_req_id.saturating_add(1);
    let bin_id = sockets.bin_req_id;
    reconcile_string_set_socket(
        &mut sockets.bin_fut_market,
        &mut sockets.bin_fut_market_streams,
        &bin_fut_market_streams,
        &mut sockets.bin_fut_market_connected_nanos,
        |s| aeris_binance_market_adapter::build_subscribe(s, bin_id),
        |s| aeris_binance_market_adapter::build_unsubscribe(s, bin_id),
    );
    reconcile_string_set_socket(
        &mut sockets.bin_fut_public,
        &mut sockets.bin_fut_public_streams,
        &bin_fut_public_streams,
        &mut sockets.bin_fut_public_connected_nanos,
        |s| aeris_binance_market_adapter::build_subscribe(s, bin_id + 1),
        |s| aeris_binance_market_adapter::build_unsubscribe(s, bin_id + 1),
    );
    reconcile_string_set_socket(
        &mut sockets.bin_spot,
        &mut sockets.bin_spot_streams,
        &bin_spot_streams,
        &mut sockets.bin_spot_connected_nanos,
        |s| aeris_binance_market_adapter::build_subscribe(s, bin_id + 2),
        |s| aeris_binance_market_adapter::build_unsubscribe(s, bin_id + 2),
    );
    sockets.bin_req_id = sockets.bin_req_id.saturating_add(2);

    reconcile_string_set_socket(
        &mut sockets.byb_lin,
        &mut sockets.byb_lin_topics,
        &byb_lin_topics,
        &mut sockets.byb_lin_connected_nanos,
        aeris_bybit_market_adapter::build_subscribe,
        aeris_bybit_market_adapter::build_unsubscribe,
    );
    reconcile_string_set_socket(
        &mut sockets.byb_spot,
        &mut sockets.byb_spot_topics,
        &byb_spot_topics,
        &mut sockets.byb_spot_connected_nanos,
        aeris_bybit_market_adapter::build_subscribe,
        aeris_bybit_market_adapter::build_unsubscribe,
    );

    if okx_args.is_empty() {
        if let Some(mut s) = sockets.okx.take() {
            s.close();
        }
        sockets.okx_args.clear();
        sockets.okx_connected_nanos = 0;
    } else if let Some(sock) = sockets.okx.as_mut() {
        let to_unsub: Vec<(String, String)> =
            sockets.okx_args.difference(&okx_args).cloned().collect();
        let to_sub: Vec<(String, String)> =
            okx_args.difference(&sockets.okx_args).cloned().collect();
        let mut ok = true;
        if !to_unsub.is_empty() {
            ok &= sock
                .send_text(&aeris_okx_market_adapter::build_unsubscribe(&to_unsub))
                .is_ok();
        }
        if ok && !to_sub.is_empty() {
            ok &= sock
                .send_text(&aeris_okx_market_adapter::build_subscribe(&to_sub))
                .is_ok();
            if ok {
                sockets.okx_connected_nanos = now_unix_nanos();
            }
        }
        if ok {
            sockets.okx_args.clone_from(&okx_args);
        } else {
            if let Some(mut s) = sockets.okx.take() {
                s.close();
            }
            sockets.okx_args.clear();
            sockets.okx_connected_nanos = 0;
        }
    }

    if cb_products.is_empty() {
        if let Some(mut s) = sockets.coinbase.take() {
            s.close();
        }
        sockets.cb_products.clear();
        sockets.coinbase_connected_nanos = 0;
    } else if let Some(sock) = sockets.coinbase.as_mut() {
        let to_unsub: Vec<String> = sockets
            .cb_products
            .difference(&cb_products)
            .cloned()
            .collect();
        let to_sub: Vec<String> = cb_products
            .difference(&sockets.cb_products)
            .cloned()
            .collect();
        let mut ok = true;
        if !to_unsub.is_empty() {
            ok &= sock
                .send_text(&aeris_coinbase_market_adapter::build_unsubscribe(
                    "market_trades",
                    &to_unsub,
                ))
                .is_ok();
            ok &= sock
                .send_text(&aeris_coinbase_market_adapter::build_unsubscribe(
                    "level2", &to_unsub,
                ))
                .is_ok();
        }
        if ok && !to_sub.is_empty() {
            ok &= sock
                .send_text(&aeris_coinbase_market_adapter::build_subscribe(
                    "market_trades",
                    &to_sub,
                ))
                .is_ok();
            ok &= sock
                .send_text(&aeris_coinbase_market_adapter::build_subscribe(
                    "level2", &to_sub,
                ))
                .is_ok();
            if ok {
                sockets.coinbase_connected_nanos = now_unix_nanos();
            }
        }
        if ok {
            sockets.cb_products.clone_from(&cb_products);
        } else {
            if let Some(mut s) = sockets.coinbase.take() {
                s.close();
            }
            sockets.cb_products.clear();
            sockets.coinbase_connected_nanos = 0;
        }
    }

    if hl_coins.is_empty() {
        if let Some(mut s) = sockets.hl.take() {
            s.close();
        }
        sockets.hl_coins.clear();
        sockets.hl_connected_nanos = 0;
    } else if let Some(sock) = sockets.hl.as_mut() {
        let to_unsub: Vec<String> = sockets.hl_coins.difference(&hl_coins).cloned().collect();
        let to_sub: Vec<String> = hl_coins.difference(&sockets.hl_coins).cloned().collect();
        let mut ok = true;
        for coin in &to_unsub {
            ok &= sock
                .send_text(&aeris_hyperliquid_market_adapter::build_unsubscribe(
                    &serde_json::json!({ "type": "trades", "coin": coin }),
                ))
                .is_ok();
            ok &= sock
                .send_text(&aeris_hyperliquid_market_adapter::build_unsubscribe(
                    &serde_json::json!({ "type": "l2Book", "coin": coin }),
                ))
                .is_ok();
        }
        for coin in &to_sub {
            if let Ok(frame) = aeris_hyperliquid_market_adapter::build_trades_subscription(coin) {
                ok &= sock.send_text(&frame).is_ok();
            }
            if let Ok(frame) = aeris_hyperliquid_market_adapter::build_l2_subscription(coin) {
                ok &= sock.send_text(&frame).is_ok();
            }
        }
        if ok {
            if !to_sub.is_empty() {
                sockets.hl_connected_nanos = now_unix_nanos();
            }
            sockets.hl_coins.clone_from(&hl_coins);
        } else {
            if let Some(mut s) = sockets.hl.take() {
                s.close();
            }
            sockets.hl_coins.clear();
            sockets.hl_connected_nanos = 0;
        }
    }

    // Connect only missing venue sockets in parallel.
    let need_bin_fut_market =
        sockets.bin_fut_market.is_none() && !bin_fut_market_streams.is_empty();
    let need_bin_fut_public =
        sockets.bin_fut_public.is_none() && !bin_fut_public_streams.is_empty();
    let need_bin_spot = sockets.bin_spot.is_none() && !bin_spot_streams.is_empty();
    let need_bybit_linear = sockets.byb_lin.is_none() && !byb_lin_topics.is_empty();
    let need_bybit_spot = sockets.byb_spot.is_none() && !byb_spot_topics.is_empty();
    let need_okx_ws = sockets.okx.is_none() && !okx_args.is_empty();
    let need_coinbase_ws = sockets.coinbase.is_none() && !cb_products.is_empty();
    let need_hyperliquid_ws = sockets.hl.is_none() && !hl_coins.is_empty();

    if !(need_bin_fut_market
        || need_bin_fut_public
        || need_bin_spot
        || need_bybit_linear
        || need_bybit_spot
        || need_okx_ws
        || need_coinbase_ws
        || need_hyperliquid_ws)
    {
        return;
    }

    let bin_fut_market_list: Vec<String> = bin_fut_market_streams.iter().cloned().collect();
    let bin_fut_public_list: Vec<String> = bin_fut_public_streams.iter().cloned().collect();
    let bin_spot_list: Vec<String> = bin_spot_streams.iter().cloned().collect();
    let bybit_linear_list: Vec<String> = byb_lin_topics.iter().cloned().collect();
    let bybit_spot_list: Vec<String> = byb_spot_topics.iter().cloned().collect();
    let okx_arg_list: Vec<(String, String)> = okx_args.iter().cloned().collect();
    let coinbase_product_list: Vec<String> = cb_products.iter().cloned().collect();
    let hyperliquid_coin_list: Vec<String> = hl_coins.iter().cloned().collect();

    thread::scope(|scope| {
        let bin_fut_market = need_bin_fut_market.then(|| {
            scope.spawn(|| {
                let (mut sock, _) = MarketSocket::connect(
                    BINANCE_FUTURES_MARKET_WS_URL,
                    AGGREGATED_VENUE_TIMEOUT,
                    stop,
                )
                .ok()?;
                sock.send_text(&aeris_binance_market_adapter::build_subscribe(
                    &bin_fut_market_list,
                    1,
                ))
                .ok()?;
                Some((sock, now_unix_nanos()))
            })
        });
        let bin_fut_public = need_bin_fut_public.then(|| {
            scope.spawn(|| {
                let (mut sock, _) = MarketSocket::connect(
                    BINANCE_FUTURES_PUBLIC_WS_URL,
                    AGGREGATED_VENUE_TIMEOUT,
                    stop,
                )
                .ok()?;
                sock.send_text(&aeris_binance_market_adapter::build_subscribe(
                    &bin_fut_public_list,
                    1,
                ))
                .ok()?;
                Some((sock, now_unix_nanos()))
            })
        });
        let bin_spot = need_bin_spot.then(|| {
            scope.spawn(|| {
                let (mut sock, _) =
                    MarketSocket::connect(BINANCE_SPOT_WS_URL, AGGREGATED_VENUE_TIMEOUT, stop)
                        .ok()?;
                sock.send_text(&aeris_binance_market_adapter::build_subscribe(
                    &bin_spot_list,
                    1,
                ))
                .ok()?;
                Some((sock, now_unix_nanos()))
            })
        });
        let byb_lin = need_bybit_linear.then(|| {
            scope.spawn(|| {
                let (mut sock, _) =
                    MarketSocket::connect(BYBIT_LINEAR_WS_URL, AGGREGATED_VENUE_TIMEOUT, stop)
                        .ok()?;
                bybit_linear_list
                    .chunks(10)
                    .all(|chunk| {
                        sock.send_text(&aeris_bybit_market_adapter::build_subscribe(chunk))
                            .is_ok()
                    })
                    .then(|| (sock, now_unix_nanos()))
            })
        });
        let byb_spot = need_bybit_spot.then(|| {
            scope.spawn(|| {
                let (mut sock, _) =
                    MarketSocket::connect(BYBIT_SPOT_WS_URL, AGGREGATED_VENUE_TIMEOUT, stop)
                        .ok()?;
                bybit_spot_list
                    .chunks(10)
                    .all(|chunk| {
                        sock.send_text(&aeris_bybit_market_adapter::build_subscribe(chunk))
                            .is_ok()
                    })
                    .then(|| (sock, now_unix_nanos()))
            })
        });
        let okx = need_okx_ws.then(|| {
            scope.spawn(|| {
                let (mut sock, _) =
                    MarketSocket::connect(OKX_PUBLIC_WS_URL, AGGREGATED_VENUE_TIMEOUT, stop)
                        .ok()?;
                sock.send_text(&aeris_okx_market_adapter::build_subscribe(&okx_arg_list))
                    .ok()?;
                Some((sock, now_unix_nanos()))
            })
        });
        let coinbase = need_coinbase_ws.then(|| {
            scope.spawn(|| {
                let (mut sock, _) =
                    MarketSocket::connect(COINBASE_WS_URL, AGGREGATED_VENUE_TIMEOUT, stop).ok()?;
                sock.send_text(&aeris_coinbase_market_adapter::build_subscribe(
                    "heartbeats",
                    &[],
                ))
                .ok()?;
                sock.send_text(&aeris_coinbase_market_adapter::build_subscribe(
                    "market_trades",
                    &coinbase_product_list,
                ))
                .ok()?;
                sock.send_text(&aeris_coinbase_market_adapter::build_subscribe(
                    "level2",
                    &coinbase_product_list,
                ))
                .ok()?;
                Some((sock, now_unix_nanos()))
            })
        });
        let hl = need_hyperliquid_ws.then(|| {
            scope.spawn(|| {
                let (mut sock, _) =
                    MarketSocket::connect(HYPERLIQUID_WS_URL, AGGREGATED_VENUE_TIMEOUT, stop)
                        .ok()?;
                for coin in &hyperliquid_coin_list {
                    if let Ok(frame) =
                        aeris_hyperliquid_market_adapter::build_trades_subscription(coin)
                        && sock.send_text(&frame).is_err()
                    {
                        return None;
                    }
                    if let Ok(frame) = aeris_hyperliquid_market_adapter::build_l2_subscription(coin)
                        && sock.send_text(&frame).is_err()
                    {
                        return None;
                    }
                }
                Some((sock, now_unix_nanos()))
            })
        });

        if let Some((sock, ts)) = bin_fut_market.and_then(|h| h.join().ok().flatten()) {
            sockets.bin_fut_market = Some(sock);
            sockets.bin_fut_market_streams = bin_fut_market_streams;
            sockets.bin_fut_market_connected_nanos = ts;
        }
        if let Some((sock, ts)) = bin_fut_public.and_then(|h| h.join().ok().flatten()) {
            sockets.bin_fut_public = Some(sock);
            sockets.bin_fut_public_streams = bin_fut_public_streams;
            sockets.bin_fut_public_connected_nanos = ts;
        }
        if let Some((sock, ts)) = bin_spot.and_then(|h| h.join().ok().flatten()) {
            sockets.bin_spot = Some(sock);
            sockets.bin_spot_streams = bin_spot_streams;
            sockets.bin_spot_connected_nanos = ts;
        }
        if let Some((sock, ts)) = byb_lin.and_then(|h| h.join().ok().flatten()) {
            sockets.byb_lin = Some(sock);
            sockets.byb_lin_topics = byb_lin_topics;
            sockets.byb_lin_connected_nanos = ts;
        }
        if let Some((sock, ts)) = byb_spot.and_then(|h| h.join().ok().flatten()) {
            sockets.byb_spot = Some(sock);
            sockets.byb_spot_topics = byb_spot_topics;
            sockets.byb_spot_connected_nanos = ts;
        }
        if let Some((sock, ts)) = okx.and_then(|h| h.join().ok().flatten()) {
            sockets.okx = Some(sock);
            sockets.okx_args = okx_args;
            sockets.okx_connected_nanos = ts;
        }
        if let Some((sock, ts)) = coinbase.and_then(|h| h.join().ok().flatten()) {
            sockets.coinbase = Some(sock);
            sockets.cb_products = cb_products;
            sockets.coinbase_connected_nanos = ts;
        }
        if let Some((sock, ts)) = hl.and_then(|h| h.join().ok().flatten()) {
            sockets.hl = Some(sock);
            sockets.hl_coins = hl_coins;
            sockets.hl_connected_nanos = ts;
        }
    });
}

fn spawn_binance_depth_resync(
    kind: BinanceMarketKind,
    sym: String,
    depth_tx: &SyncSender<(
        BinanceMarketKind,
        String,
        Option<aeris_binance_market_adapter::book::BinanceDepthSnapshot>,
    )>,
    inflight: &mut BTreeSet<(BinanceMarketKind, String)>,
    stop: &Arc<AtomicBool>,
) {
    if !inflight.insert((kind, sym.clone())) {
        return;
    }
    let tx = depth_tx.clone();
    let stop_flag = Arc::clone(stop);
    let _ = thread::Builder::new()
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
            let _ = tx.send((kind, sym, snap));
        });
}

#[allow(clippy::too_many_arguments)]
fn poll_binance_agg(
    kind: BinanceMarketKind,
    connected_nanos: i64,
    text: &str,
    states: &mut BTreeMap<String, AggregatedInstrumentState>,
    depth_tx: &SyncSender<(
        BinanceMarketKind,
        String,
        Option<aeris_binance_market_adapter::book::BinanceDepthSnapshot>,
    )>,
    depth_inflight: &mut BTreeSet<(BinanceMarketKind, String)>,
    liquidation_ledger: &LiquidationLedger,
    dedup: &mut TradeDedupRing<String>,
    sink: ProviderEventSink,
    events: &SyncSender<Fenced<ProviderTag, CryptoRealtimeEvent>>,
    wake: &ProviderCoordinatorWake,
    stop: &Arc<AtomicBool>,
    generation: u64,
    seq: &mut u64,
) {
    let Ok(parsed) = aeris_binance_market_adapter::parse_ws_frame(text) else {
        return;
    };
    let received_nanos = now_unix_nanos();
    match parsed {
        BinanceWsEvent::AggTrade(raw) => {
            for state in states.values_mut() {
                if state.meta.binance.as_ref().is_some_and(|(k, _)| *k == kind) {
                    *seq = seq.saturating_add(1).max(1);
                    if let Ok((sym, id, trade)) = aeris_binance_market_adapter::decode_agg_trade(
                        &raw,
                        &state.meta.instrument_id,
                        AGGREGATED_ENTITLEMENT_ID,
                        generation,
                        *seq,
                        received_nanos,
                    ) && state.meta.binance.as_ref().is_some_and(|(_, s)| s == &sym)
                    {
                        if dedup.insert(format!("bin:{sym}:{id}")) {
                            let stamped = restamp_trade(
                                trade,
                                "bin",
                                &state.meta.instrument_id,
                                generation,
                                *seq,
                            );
                            state.record_trade(
                                AggregatedHistoryVenue::Binance,
                                connected_nanos,
                                &stamped,
                                sink,
                                events,
                                wake,
                                stop,
                                generation,
                            );
                            emit_data(
                                sink,
                                events,
                                CryptoRealtimeEvent::Trades(generation, vec![stamped]),
                                wake,
                            );
                        }
                        break;
                    }
                }
            }
        }
        BinanceWsEvent::DepthUpdate(raw) => {
            let Ok(delta) = aeris_binance_market_adapter::decode_depth_update(&raw) else {
                return;
            };
            let sym = delta.symbol.clone();
            let Some(state) = states
                .values_mut()
                .find(|s| s.meta.binance.as_ref() == Some(&(kind, sym.clone())))
            else {
                return;
            };
            match state.binance_book.on_ws_delta(delta) {
                BinanceBookOutcome::Updated => {
                    state.binance_updated_at = Some(Instant::now());
                    state.book_dirty = true;
                }
                BinanceBookOutcome::BufferedAwaitingSnapshot | BinanceBookOutcome::NeedsResync => {
                    let can = state
                        .last_resync
                        .is_none_or(|at| at.elapsed() >= RESYNC_COOLDOWN);
                    if can {
                        state.last_resync = Some(Instant::now());
                        spawn_binance_depth_resync(kind, sym, depth_tx, depth_inflight, stop);
                    }
                }
            }
        }
        BinanceWsEvent::ForceOrder(raw) => {
            if let Ok((sym, event)) = aeris_binance_market_adapter::decode_force_order(&raw) {
                liquidation_ledger.record(&sym, event);
            }
        }
        _ => {}
    }
}

#[allow(clippy::too_many_arguments)]
fn poll_bybit_agg(
    kind: BybitMarketKind,
    connected_nanos: i64,
    text: &str,
    states: &mut BTreeMap<String, AggregatedInstrumentState>,
    liquidation_ledger: &LiquidationLedger,
    dedup: &mut TradeDedupRing<String>,
    sink: ProviderEventSink,
    events: &SyncSender<Fenced<ProviderTag, CryptoRealtimeEvent>>,
    wake: &ProviderCoordinatorWake,
    stop: &Arc<AtomicBool>,
    generation: u64,
    seq: &mut u64,
) {
    let Ok(parsed) = aeris_bybit_market_adapter::parse_ws_frame(text) else {
        return;
    };
    let received_nanos = now_unix_nanos();
    match parsed {
        BybitWsEvent::Trades { symbol, data } => {
            let Some(state) = states
                .values_mut()
                .find(|s| s.meta.bybit.as_ref() == Some(&(kind, symbol.clone())))
            else {
                return;
            };
            if let Ok(decoded) = aeris_bybit_market_adapter::decode_public_trades(
                &data,
                &state.meta.instrument_id,
                AGGREGATED_ENTITLEMENT_ID,
                generation,
                seq,
                received_nanos,
            ) {
                let fresh: Vec<_> = decoded
                    .into_iter()
                    .filter_map(|(id, t)| {
                        dedup.insert(format!("byb:{symbol}:{id}")).then(|| {
                            let t_seq = t.metadata.source_sequence;
                            restamp_trade(t, "byb", &state.meta.instrument_id, generation, t_seq)
                        })
                    })
                    .collect();
                if !fresh.is_empty() {
                    for trade in &fresh {
                        state.record_trade(
                            AggregatedHistoryVenue::Bybit,
                            connected_nanos,
                            trade,
                            sink,
                            events,
                            wake,
                            stop,
                            generation,
                        );
                    }
                    emit_data(
                        sink,
                        events,
                        CryptoRealtimeEvent::Trades(generation, fresh),
                        wake,
                    );
                }
            }
        }
        BybitWsEvent::Orderbook {
            symbol,
            msg_type,
            ts_ms,
            data,
        } => {
            let Some(state) = states
                .values_mut()
                .find(|s| s.meta.bybit.as_ref() == Some(&(kind, symbol.clone())))
            else {
                return;
            };
            if let Ok(msg) = aeris_bybit_market_adapter::decode_orderbook(&data, &msg_type, ts_ms)
                && state.bybit_book.apply(&msg).unwrap_or(false)
            {
                state.bybit_updated_at = Some(Instant::now());
                state.book_dirty = true;
            }
        }
        BybitWsEvent::Liquidations { symbol, data } => {
            if let Ok(events) = aeris_bybit_market_adapter::decode_liquidations(&data) {
                for event in events {
                    liquidation_ledger.record(&symbol, event);
                }
            }
        }
        _ => {}
    }
}

#[allow(clippy::too_many_arguments)]
fn poll_okx_agg(
    connected_nanos: i64,
    text: &str,
    states: &mut BTreeMap<String, AggregatedInstrumentState>,
    liquidation_ledger: &LiquidationLedger,
    dedup: &mut TradeDedupRing<String>,
    sink: ProviderEventSink,
    events: &SyncSender<Fenced<ProviderTag, CryptoRealtimeEvent>>,
    wake: &ProviderCoordinatorWake,
    stop: &Arc<AtomicBool>,
    generation: u64,
    seq: &mut u64,
) {
    let Ok(parsed) = aeris_okx_market_adapter::parse_ws_frame(text) else {
        return;
    };
    let received_nanos = now_unix_nanos();
    match parsed {
        OkxWsEvent::Trades { inst_id, data } => {
            let Some(state) = states
                .values_mut()
                .find(|s| s.meta.okx.as_ref().is_some_and(|(_, id, _)| id == &inst_id))
            else {
                return;
            };
            let ct_val = state.meta.okx.as_ref().map_or(ONE_FIXED, |(_, _, v)| *v);
            if let Ok(decoded) = aeris_okx_market_adapter::decode_trades(
                &data,
                &state.meta.instrument_id,
                AGGREGATED_ENTITLEMENT_ID,
                ct_val,
                generation,
                seq,
                received_nanos,
            ) {
                let fresh: Vec<_> = decoded
                    .into_iter()
                    .filter_map(|(id, t)| {
                        dedup.insert(format!("okx:{inst_id}:{id}")).then(|| {
                            let t_seq = t.metadata.source_sequence;
                            restamp_trade(t, "okx", &state.meta.instrument_id, generation, t_seq)
                        })
                    })
                    .collect();
                if !fresh.is_empty() {
                    for trade in &fresh {
                        state.record_trade(
                            AggregatedHistoryVenue::Okx,
                            connected_nanos,
                            trade,
                            sink,
                            events,
                            wake,
                            stop,
                            generation,
                        );
                    }
                    emit_data(
                        sink,
                        events,
                        CryptoRealtimeEvent::Trades(generation, fresh),
                        wake,
                    );
                }
            }
        }
        OkxWsEvent::Books {
            inst_id,
            action,
            data,
        } => {
            let Some(state) = states
                .values_mut()
                .find(|s| s.meta.okx.as_ref().is_some_and(|(_, id, _)| id == &inst_id))
            else {
                return;
            };
            let ct_val = state.meta.okx.as_ref().map_or(ONE_FIXED, |(_, _, v)| *v);
            if let Ok(msgs) = aeris_okx_market_adapter::decode_books(&data, &action, ct_val) {
                for msg in msgs {
                    if state.okx_book.apply(&msg) == OkxBookApplyOutcome::Updated {
                        state.okx_updated_at = Some(Instant::now());
                        state.book_dirty = true;
                    }
                }
            }
        }
        OkxWsEvent::Liquidations { data } => {
            if let Ok(decoded) =
                aeris_okx_market_adapter::decode_ws_liquidations(&data, &|inst_id| {
                    states
                        .values()
                        .find_map(|s| {
                            s.meta
                                .okx
                                .as_ref()
                                .filter(|(_, id, _)| id.eq_ignore_ascii_case(inst_id))
                                .map(|(_, _, ct)| {
                                    aeris_okx_market_adapter::liquidations::ct_val_scale(*ct)
                                })
                        })
                        .unwrap_or(1.0)
                })
            {
                for (inst_id, event) in decoded {
                    liquidation_ledger.record(&inst_id, event);
                }
            }
        }
        _ => {}
    }
}

#[allow(clippy::too_many_arguments)]
fn poll_coinbase_agg(
    connected_nanos: i64,
    text: &str,
    states: &mut BTreeMap<String, AggregatedInstrumentState>,
    dedup: &mut TradeDedupRing<String>,
    sink: ProviderEventSink,
    events: &SyncSender<Fenced<ProviderTag, CryptoRealtimeEvent>>,
    wake: &ProviderCoordinatorWake,
    stop: &Arc<AtomicBool>,
    generation: u64,
    seq: &mut u64,
) {
    let Ok(parsed) = aeris_coinbase_market_adapter::parse_ws_frame(text) else {
        return;
    };
    let received_nanos = now_unix_nanos();
    match parsed {
        CoinbaseWsEvent::MarketTrades {
            events: raw_events, ..
        } => {
            let Ok(decoded) = aeris_coinbase_market_adapter::decode_ws_trades(
                &raw_events,
                |product_id| {
                    states
                        .values()
                        .find(|s| s.meta.coinbase.as_deref() == Some(product_id))
                        .map(|s| {
                            (
                                s.meta.instrument_id.clone(),
                                AGGREGATED_ENTITLEMENT_ID.to_string(),
                            )
                        })
                },
                generation,
                seq,
                received_nanos,
            ) else {
                return;
            };
            let mut per_instrument: BTreeMap<String, Vec<MarketTrade>> = BTreeMap::new();
            for (product_id, trade_id, trade) in decoded {
                if dedup.insert(format!("cb:{product_id}:{trade_id}")) {
                    *seq = seq.saturating_add(1).max(1);
                    let instrument_id = trade.metadata.instrument_id.clone();
                    let stamped = restamp_trade(trade, "cb", &instrument_id, generation, *seq);
                    per_instrument.entry(product_id).or_default().push(stamped);
                }
            }
            for (product_id, fresh) in per_instrument {
                if let Some(state) = states
                    .values_mut()
                    .find(|s| s.meta.coinbase.as_deref() == Some(product_id.as_str()))
                {
                    for trade in &fresh {
                        state.record_trade(
                            AggregatedHistoryVenue::Coinbase,
                            connected_nanos,
                            trade,
                            sink,
                            events,
                            wake,
                            stop,
                            generation,
                        );
                    }
                    emit_data(
                        sink,
                        events,
                        CryptoRealtimeEvent::Trades(generation, fresh),
                        wake,
                    );
                }
            }
        }
        CoinbaseWsEvent::L2Data {
            timestamp_nanos,
            events: raw_events,
            ..
        } => {
            let fallback_ts = if timestamp_nanos > 0 {
                timestamp_nanos
            } else {
                received_nanos
            };
            let Ok(msgs) =
                aeris_coinbase_market_adapter::decode_l2_events(&raw_events, fallback_ts)
            else {
                return;
            };
            for msg in msgs {
                if let Some(state) = states
                    .values_mut()
                    .find(|s| s.meta.coinbase.as_deref() == Some(msg.product_id.as_str()))
                    && state.coinbase_book.apply(&msg) == CoinbaseBookApplyOutcome::Updated
                {
                    state.coinbase_updated_at = Some(Instant::now());
                    state.book_dirty = true;
                }
            }
        }
        CoinbaseWsEvent::Heartbeat { .. }
        | CoinbaseWsEvent::Subscriptions { .. }
        | CoinbaseWsEvent::Ignored { .. } => {}
    }
}

#[allow(clippy::too_many_arguments)]
fn poll_hl_agg(
    connected_nanos: i64,
    text: &str,
    states: &mut BTreeMap<String, AggregatedInstrumentState>,
    dedup: &mut TradeDedupRing<String>,
    sink: ProviderEventSink,
    events: &SyncSender<Fenced<ProviderTag, CryptoRealtimeEvent>>,
    wake: &ProviderCoordinatorWake,
    stop: &Arc<AtomicBool>,
    generation: u64,
    seq: &mut u64,
) {
    let Ok(parsed) = aeris_hyperliquid_market_adapter::parse_ws_frame(text) else {
        return;
    };
    let received_nanos = now_unix_nanos();
    match parsed {
        HlWsEvent::Trades { coin, trades: raw } => {
            if let Some(state) = states
                .values_mut()
                .find(|s| s.meta.hyperliquid.as_deref() == Some(coin.as_str()))
            {
                let next_seq = seq.saturating_add(1).max(1);
                if let Ok(batch) = aeris_hyperliquid_market_adapter::decode_trades_batch(
                    &raw,
                    &coin,
                    &state.meta.instrument_id,
                    AGGREGATED_ENTITLEMENT_ID,
                    generation,
                    received_nanos,
                    next_seq,
                ) {
                    let mut fresh = Vec::new();
                    for t in batch.trades {
                        if dedup.insert(format!("hl:{}", t.trade_id)) {
                            *seq = seq.saturating_add(1).max(1);
                            fresh.push(restamp_trade(
                                t,
                                "hl",
                                &state.meta.instrument_id,
                                generation,
                                *seq,
                            ));
                        }
                    }
                    if !fresh.is_empty() {
                        for trade in &fresh {
                            state.record_trade(
                                AggregatedHistoryVenue::Hyperliquid,
                                connected_nanos,
                                trade,
                                sink,
                                events,
                                wake,
                                stop,
                                generation,
                            );
                        }
                        emit_data(
                            sink,
                            events,
                            CryptoRealtimeEvent::Trades(generation, fresh),
                            wake,
                        );
                    }
                }
            }
        }
        HlWsEvent::Book { coin, book: raw } => {
            if let Some(state) = states
                .values_mut()
                .find(|s| s.meta.hyperliquid.as_deref() == Some(coin.as_str()))
                && let Ok(decoded) = aeris_hyperliquid_market_adapter::decode_book_snapshot(
                    &raw,
                    &coin,
                    &state.meta.instrument_id,
                    AGGREGATED_ENTITLEMENT_ID,
                    generation,
                    1,
                    received_nanos,
                )
            {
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
                if state.hl_book.apply_snapshot(&bids, &asks).is_ok() {
                    state.hl_updated_at = Some(Instant::now());
                    state.book_dirty = true;
                }
            }
        }
        _ => {}
    }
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
    fn aggregated_live_bar_keeps_monotonic_close_and_filters_snapshots_and_outliers() {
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

        let key = CanonicalCryptoKey::new("BTC", "USDC", CryptoMarketKind::Spot);
        let mut state = AggregatedInstrumentState::new(AggregatedInstrument {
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
        });
        let connected = 1_000_000_000_000_i64;
        let now_ts = connected + 5_000_000_000;
        // Primary trade establishes fresh anchor price.
        assert!(state.should_accept_live_bar_trade(
            AggregatedHistoryVenue::Binance,
            connected,
            now_ts,
            now_ts + 20_000_000,
            100_000,
        ));
        // Initial WS snapshot from before connection is rejected.
        assert!(!state.should_accept_live_bar_trade(
            AggregatedHistoryVenue::Coinbase,
            connected,
            connected - 5_000_000_000,
            now_ts + 30_000_000,
            99_000,
        ));
        // Delayed backlog trade (>3s lag) is rejected.
        assert!(!state.should_accept_live_bar_trade(
            AggregatedHistoryVenue::Coinbase,
            connected,
            now_ts - 4_000_000_000,
            now_ts + 40_000_000,
            100_000,
        ));
        // Secondary venue price >0.30% off fresh primary price is rejected.
        assert!(!state.should_accept_live_bar_trade(
            AggregatedHistoryVenue::Coinbase,
            connected,
            now_ts,
            now_ts + 40_000_000,
            99_500,
        ));
        // Normal aligned secondary venue trade passes.
        assert!(state.should_accept_live_bar_trade(
            AggregatedHistoryVenue::Coinbase,
            connected,
            now_ts,
            now_ts + 40_000_000,
            100_100,
        ));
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
