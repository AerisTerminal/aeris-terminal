//! Shared runtime plumbing for public cryptocurrency exchange providers
//! (Binance, Bybit, OKX, Coinbase, and the Aggregated multi-venue feed).

use std::{
    collections::BTreeSet,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Receiver, SyncSender, TrySendError},
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use aeris_contracts::{InstallProviderInstrument, ProviderContractMetadata};
use aeris_crypto_common::{
    CryptoError, CryptoResult, LiquidationLedger, NORMALIZED_PRICE_SCALE, NORMALIZED_QUANTITY_SCALE,
};
use aeris_market_data::{BarPeriod, DepthSnapshot, MarketBar, MarketTrade, TopOfBookQuote};
use aeris_market_engine::{
    MarketStream,
    fence::{Epoch, Fenced, ProviderTag},
};
use aeris_market_runtime::{
    ProviderCatalogRejected, ProviderCatalogRejectionReason, ProviderInstrumentSearchResult,
    SearchProviderInstruments, SelectProviderInstrument,
    plugin::{
        ActiveWorkerGuard, COMMAND_CAPACITY, CatalogPublisher, HistoryRequest, HistorySnapshot,
        HistorySource, ProviderCandleSymbol, ProviderCatalogChannelImpl, ProviderCatalogChannels,
        ProviderCatalogCommand, ProviderCatalogEvent, ProviderCoordinatorWake, ProviderDemand,
        ProviderDescriptor, ProviderDisconnect, ProviderEvent, ProviderEventKind,
        ProviderEventSink, ProviderFault, ProviderFaultKind, ProviderRealtimeChannels,
        ProviderRuntimeRecord, ProviderRuntimeSpec, ProviderSession, ProviderSessionError,
        ProviderStartHandle, ProviderTradeBatch, REALTIME_CAPACITY, WireProviderEvent,
        history_instrument_from_install, try_control, try_send_catalog_control,
    },
};

pub(crate) const REALTIME_CONTROL_CAPACITY: usize = 2;
pub(crate) const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
pub(crate) const READ_TIMEOUT: Duration = Duration::from_millis(15);
pub(crate) const IDLE_CONTROL_POLL: Duration = Duration::from_secs(1);
pub(crate) const LIFECYCLE_EMIT_BACKPRESSURE: Duration = Duration::from_secs(2);
pub(crate) const LIFECYCLE_EMIT_POLL: Duration = Duration::from_millis(20);
pub(crate) const CATALOG_REFRESH_INTERVAL: Duration = Duration::from_mins(5);
pub(crate) const CATALOG_POLL_INTERVAL: Duration = Duration::from_secs(1);

/// Instrument routing identity carried in a provider demand update.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct CryptoInstrumentDemand {
    pub provider_symbol: String,
    pub instrument_id: String,
    pub entitlement_id: String,
    pub price_scale: u8,
    pub quantity_scale: u8,
}

/// One demanded candle feed with its native provider interval string.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct CryptoCandleDemand {
    pub instrument: CryptoInstrumentDemand,
    pub interval: String,
}

/// Shared bounded live liquidation ledgers across standalone perpetual providers and the
/// aggregated multi-venue feed so live liquidations captured on any session are immediately
/// available everywhere without duplicating WebSocket traffic.
#[derive(Default)]
pub(crate) struct SharedLiquidationLedgers {
    pub binance: Arc<LiquidationLedger>,
    pub bybit: Arc<LiquidationLedger>,
    pub okx: Arc<LiquidationLedger>,
}

/// Complete desired subscription set for one crypto provider.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct CryptoDemand {
    pub candles: Vec<CryptoCandleDemand>,
    pub trades: Vec<CryptoInstrumentDemand>,
    pub quotes: Vec<CryptoInstrumentDemand>,
    pub books: Vec<CryptoInstrumentDemand>,
}

/// Control messages delivered to a crypto provider's realtime worker.
pub(crate) enum CryptoRealtimeControl {
    Connect(ProviderEventSink),
    Subscribe(CryptoDemand),
    Stop,
}

/// Control messages delivered to a crypto provider's catalog worker.
pub(crate) enum CryptoCatalogControl {
    Search(SearchProviderInstruments),
    Select(SelectProviderInstrument),
}

/// Events published by a crypto provider's catalog worker.
pub(crate) enum CryptoCatalogEvent {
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
    RefreshFailed {
        detail: String,
    },
}

impl From<CryptoCatalogEvent> for ProviderCatalogEvent {
    fn from(event: CryptoCatalogEvent) -> Self {
        match event {
            CryptoCatalogEvent::SearchCompleted(result) => Self::SearchCompleted(result),
            CryptoCatalogEvent::SelectionResolved {
                consumer_id,
                command_generation,
                instrument,
            } => Self::SelectionResolved {
                consumer_id,
                command_generation,
                instrument,
            },
            CryptoCatalogEvent::Rejected {
                rejection,
                selection,
            } => Self::Rejected {
                rejection,
                selection,
            },
            CryptoCatalogEvent::RefreshFailed { detail } => Self::RefreshFailed(detail),
        }
    }
}

/// Events published by a crypto provider's realtime worker.
pub(crate) enum CryptoRealtimeEvent {
    Connecting(u64),
    Connected(u64),
    Candle(u64, String, String, MarketBar),
    Trades(u64, Vec<MarketTrade>),
    Quote(u64, TopOfBookQuote),
    Depth(u64, DepthSnapshot),
    Heartbeat(u64, Option<u64>),
    Recovering(u64),
    Disconnected(u64),
}

impl CryptoRealtimeEvent {
    const fn generation(&self) -> u64 {
        match self {
            Self::Connecting(generation)
            | Self::Connected(generation)
            | Self::Candle(generation, ..)
            | Self::Trades(generation, _)
            | Self::Quote(generation, _)
            | Self::Depth(generation, _)
            | Self::Heartbeat(generation, _)
            | Self::Recovering(generation)
            | Self::Disconnected(generation) => *generation,
        }
    }

    /// Trades and candles are increments of a sequence: losing one leaves a hole that no later
    /// event covers. Quotes, depth images and heartbeats are latest values the next one replaces.
    const fn is_sequenced(&self) -> bool {
        matches!(self, Self::Candle(..) | Self::Trades(..))
    }
}

/// One crypto provider's bounded realtime event queue, tagged with the provider identity so a
/// lost sequenced event is reported to the coordinator as an overflow of that provider.
#[derive(Clone)]
pub(crate) struct CryptoEventSender {
    events: SyncSender<Fenced<ProviderTag, CryptoRealtimeEvent>>,
    provider: &'static str,
}

impl CryptoEventSender {
    pub(crate) const fn new(
        events: SyncSender<Fenced<ProviderTag, CryptoRealtimeEvent>>,
        provider: &'static str,
    ) -> Self {
        Self { events, provider }
    }
}

/// Projects a [`ProviderDemand`] into a [`CryptoDemand`] using the provider's interval mapper.
pub(crate) fn crypto_demand_from_provider(
    demand: &ProviderDemand,
    interval_for_period: fn(BarPeriod) -> CryptoResult<&'static str>,
    bars_from_trades: bool,
) -> CryptoDemand {
    let mut candles = BTreeSet::new();
    let mut trades = BTreeSet::new();
    let mut quotes = BTreeSet::new();
    let mut books = BTreeSet::new();

    for (series, streams, instrument) in &demand.candle_series {
        let (Ok(price_scale), Ok(quantity_scale)) = (
            u8::try_from(instrument.price_scale),
            u8::try_from(instrument.quantity_scale),
        ) else {
            continue;
        };
        let mapping = CryptoInstrumentDemand {
            provider_symbol: instrument.provider_symbol.clone(),
            instrument_id: series.instrument_id.clone(),
            entitlement_id: series.entitlement_id.clone(),
            price_scale,
            quantity_scale,
        };
        if streams.contains(MarketStream::Bars) {
            if let Ok(interval) = interval_for_period(series.period) {
                candles.insert(CryptoCandleDemand {
                    instrument: mapping.clone(),
                    interval: interval.to_string(),
                });
            } else {
                trades.insert(mapping.clone());
            }
        }
        if streams.contains(MarketStream::Trades) {
            trades.insert(mapping.clone());
        }
        if streams.contains(MarketStream::Quotes) || streams.contains(MarketStream::Depth) {
            quotes.insert(mapping.clone());
        }
        if streams.contains(MarketStream::Depth) {
            books.insert(mapping);
        }
    }

    for requested in &demand.instruments {
        let instrument = &requested.instrument;
        let (Ok(price_scale), Ok(quantity_scale)) = (
            u8::try_from(instrument.price_scale),
            u8::try_from(instrument.quantity_scale),
        ) else {
            continue;
        };
        let mapping = CryptoInstrumentDemand {
            provider_symbol: instrument.provider_symbol.clone(),
            instrument_id: instrument.instrument_id.clone(),
            entitlement_id: instrument.entitlement_id.clone(),
            price_scale,
            quantity_scale,
        };
        if requested.streams.contains(MarketStream::Trades)
            || (bars_from_trades && requested.streams.contains(MarketStream::Bars))
        {
            trades.insert(mapping.clone());
        }
        if requested.streams.contains(MarketStream::Quotes)
            || requested.streams.contains(MarketStream::Depth)
        {
            quotes.insert(mapping.clone());
        }
        if requested.streams.contains(MarketStream::Depth) {
            books.insert(mapping);
        }
    }

    CryptoDemand {
        candles: candles.into_iter().collect(),
        trades: trades.into_iter().collect(),
        quotes: quotes.into_iter().collect(),
        books: books.into_iter().collect(),
    }
}

/// Converts a [`CryptoRealtimeEvent`] into a provider-neutral [`WireProviderEvent`].
pub(crate) fn into_wire_provider_event(
    provider_id: &'static str,
    recovering_detail: &'static str,
    event: CryptoRealtimeEvent,
) -> WireProviderEvent {
    let generation = match &event {
        CryptoRealtimeEvent::Connecting(g)
        | CryptoRealtimeEvent::Connected(g)
        | CryptoRealtimeEvent::Candle(g, ..)
        | CryptoRealtimeEvent::Trades(g, _)
        | CryptoRealtimeEvent::Quote(g, _)
        | CryptoRealtimeEvent::Depth(g, _)
        | CryptoRealtimeEvent::Heartbeat(g, _)
        | CryptoRealtimeEvent::Recovering(g)
        | CryptoRealtimeEvent::Disconnected(g) => *g,
    };
    let transient = ProviderFault {
        kind: ProviderFaultKind::Transient,
        auto_recovers: false,
        detail: recovering_detail,
    };
    let kind = match event {
        CryptoRealtimeEvent::Connecting(_) => ProviderEventKind::Connecting,
        CryptoRealtimeEvent::Connected(_) => ProviderEventKind::Connected,
        CryptoRealtimeEvent::Heartbeat(_, rtt) => ProviderEventKind::Heartbeat(rtt),
        CryptoRealtimeEvent::Recovering(_) => ProviderEventKind::recovering_from_fault(transient),
        CryptoRealtimeEvent::Disconnected(_) => {
            ProviderEventKind::Disconnected(ProviderDisconnect::from_fault(transient))
        }
        CryptoRealtimeEvent::Candle(_, coin, interval, bar) => ProviderEventKind::Candle {
            symbol: ProviderCandleSymbol { coin, interval },
            bar,
        },
        CryptoRealtimeEvent::Trades(_, trades) => {
            ProviderEventKind::Trades(ProviderTradeBatch::Many(trades))
        }
        CryptoRealtimeEvent::Quote(_, quote) => ProviderEventKind::Quote(quote),
        CryptoRealtimeEvent::Depth(_, snapshot) => ProviderEventKind::Depth(snapshot),
    };
    WireProviderEvent {
        provider: provider_id,
        generation,
        kind,
    }
}

/// Shared [`ProviderSession`] implementation for public crypto providers.
pub(crate) struct CryptoSession {
    pub controls: SyncSender<CryptoRealtimeControl>,
    pub history: SyncSender<HistoryRequest>,
    pub interval_for_period: fn(BarPeriod) -> CryptoResult<&'static str>,
    pub bars_from_trades: bool,
}

impl ProviderSession for CryptoSession {
    fn connect(
        &self,
        epoch: Epoch<ProviderTag>,
        sink: ProviderEventSink,
    ) -> Result<bool, ProviderSessionError> {
        debug_assert_eq!(sink.epoch, epoch);
        try_control(&self.controls, CryptoRealtimeControl::Connect(sink))
    }

    fn apply_demand(&self, demand: &ProviderDemand) -> Result<bool, ProviderSessionError> {
        let projected =
            crypto_demand_from_provider(demand, self.interval_for_period, self.bars_from_trades);
        try_control(&self.controls, CryptoRealtimeControl::Subscribe(projected))
    }

    fn request_history(&self, request: HistoryRequest) -> Result<bool, ProviderSessionError> {
        try_control(&self.history, request)
    }

    fn release_idle(&self) -> Result<bool, ProviderSessionError> {
        try_control(&self.controls, CryptoRealtimeControl::Stop)
    }

    fn shutdown(&self) {
        if self.release_idle().is_err() {
            // Worker already stopped.
        }
    }
}

/// Clients owned by the aggregated crypto history fetcher.
pub(crate) struct AggregatedHistorySource {
    pub catalog: crate::aggregated_crypto::SharedAggregatedCatalog,
    pub forming_seeds: crate::aggregated_crypto::SharedFormingSeeds,
    pub binance: aeris_binance_market_adapter::BinanceHttpClient,
    pub bybit: aeris_bybit_market_adapter::BybitHttpClient,
    pub okx: aeris_okx_market_adapter::OkxHttpClient,
    pub coinbase: aeris_coinbase_market_adapter::CoinbaseHttpClient,
    pub hyperliquid: aeris_hyperliquid_market_adapter::HyperliquidHttpClient,
}

/// Shared [`HistorySource`] dispatching to Binance, Bybit, OKX, Coinbase, or Aggregated history.
pub(crate) enum CryptoHistorySource {
    Binance(aeris_binance_market_adapter::BinanceHttpClient),
    Bybit(aeris_bybit_market_adapter::BybitHttpClient),
    Okx(aeris_okx_market_adapter::OkxHttpClient),
    Coinbase(aeris_coinbase_market_adapter::CoinbaseHttpClient),
    Aggregated(Box<AggregatedHistorySource>),
}

impl HistorySource for CryptoHistorySource {
    fn fetch(&mut self, request: &HistoryRequest) -> Result<HistorySnapshot, String> {
        let installed = request
            .instrument
            .as_ref()
            .ok_or_else(|| "Provider instrument is not installed".to_string())?;
        let instrument = history_instrument_from_install(installed);
        let provider_gen = request.provider_generation.0.get();
        let target = request.series.period;
        let native_ok = match self {
            Self::Binance(_) | Self::Aggregated(_) => {
                aeris_binance_market_adapter::candles::binance_interval_for_period(target).is_ok()
            }
            Self::Bybit(_) => {
                aeris_bybit_market_adapter::candles::bybit_interval_for_period(target).is_ok()
            }
            Self::Okx(_) => {
                aeris_okx_market_adapter::candles::okx_interval_for_period(target).is_ok()
            }
            Self::Coinbase(_) => {
                aeris_coinbase_market_adapter::candles::coinbase_interval_for_period(target).is_ok()
            }
        };
        if native_ok {
            return match self {
                Self::Aggregated(agg) => {
                    let snap = crate::aggregated_crypto::fetch_aggregated_history(
                        &agg.catalog,
                        &mut agg.binance,
                        &mut agg.bybit,
                        &mut agg.okx,
                        &mut agg.coinbase,
                        &mut agg.hyperliquid,
                        request,
                        &instrument,
                        provider_gen,
                    )
                    .map_err(CryptoError::into_message)?;
                    crate::aggregated_crypto::record_forming_seed(
                        &agg.forming_seeds,
                        request,
                        &instrument,
                        &snap,
                    );
                    Ok(snap)
                }
                _ => self.fetch_direct(request, &instrument, provider_gen),
            };
        }
        let native_secs = match self {
            Self::Binance(_) | Self::Aggregated(_) => crate::binance::BINANCE_NATIVE_SECONDS,
            Self::Bybit(_) | Self::Okx(_) => crate::bybit::BYBIT_NATIVE_SECONDS,
            Self::Coinbase(_) => crate::coinbase::COINBASE_NATIVE_SECONDS,
        };
        let Some((base_period, ratio)) = crate::resample::select_base_period(target, native_secs)
        else {
            return Err("Provider history is unavailable for this interval".to_string());
        };
        let base_req = crate::resample::derive_base_request(request, base_period, ratio);
        if let Self::Aggregated(agg) = self {
            let base_snap = crate::aggregated_crypto::fetch_aggregated_history(
                &agg.catalog,
                &mut agg.binance,
                &mut agg.bybit,
                &mut agg.okx,
                &mut agg.coinbase,
                &mut agg.hyperliquid,
                &base_req,
                &instrument,
                provider_gen,
            )
            .map_err(CryptoError::into_message)?;
            let resampled = crate::resample::resample_snapshot(target, base_snap)?;
            crate::aggregated_crypto::record_forming_seed(
                &agg.forming_seeds,
                request,
                &instrument,
                &resampled,
            );
            Ok(resampled)
        } else {
            let base_snap = self.fetch_direct(&base_req, &instrument, provider_gen)?;
            crate::resample::resample_snapshot(target, base_snap)
        }
    }
}

impl CryptoHistorySource {
    fn fetch_direct(
        &mut self,
        request: &HistoryRequest,
        instrument: &aeris_provider_spi::HistoryInstrument,
        provider_gen: u64,
    ) -> Result<HistorySnapshot, String> {
        match self {
            Self::Binance(client) => aeris_binance_market_adapter::history::fetch(
                client,
                &request.series,
                provider_gen,
                instrument,
                request.req_window(),
                &request.stop,
            )
            .map_err(CryptoError::into_message),
            Self::Bybit(client) => aeris_bybit_market_adapter::history::fetch(
                client,
                &request.series,
                provider_gen,
                instrument,
                request.req_window(),
                &request.stop,
            )
            .map_err(CryptoError::into_message),
            Self::Okx(client) => aeris_okx_market_adapter::history::fetch(
                client,
                &request.series,
                provider_gen,
                instrument,
                request.req_window(),
                &request.stop,
            )
            .map_err(CryptoError::into_message),
            Self::Coinbase(client) => aeris_coinbase_market_adapter::history::fetch(
                client,
                &request.series,
                provider_gen,
                instrument,
                request.req_window(),
                &request.stop,
            )
            .map_err(CryptoError::into_message),
            Self::Aggregated(_) => {
                unreachable!("aggregated history handled in HistorySource::fetch")
            }
        }
    }
}

/// Builds a [`ProviderRuntimeSpec`] for a public crypto provider.
#[allow(clippy::too_many_arguments)]
pub(crate) fn crypto_provider_spec<FCat, FRt>(
    descriptor: ProviderDescriptor,
    history: CryptoHistorySource,
    realtime_enabled: bool,
    catalog_worker_name: &'static str,
    realtime_worker_name: &'static str,
    recovering_detail: &'static str,
    interval_for_period: fn(BarPeriod) -> CryptoResult<&'static str>,
    run_catalog: FCat,
    run_realtime: FRt,
) -> ProviderRuntimeSpec
where
    FCat: FnOnce(
            &Receiver<CryptoCatalogControl>,
            &CatalogPublisher<CryptoCatalogEvent>,
            &Arc<AtomicU64>,
            &Arc<AtomicBool>,
        ) + Send
        + 'static,
    FRt: FnOnce(
            &Receiver<CryptoRealtimeControl>,
            &CryptoEventSender,
            &Arc<AtomicBool>,
            &Arc<AtomicU64>,
            &ProviderCoordinatorWake,
        ) + Send
        + 'static,
{
    ProviderRuntimeSpec::new(
        descriptor,
        Some(Box::new(history)),
        realtime_enabled,
        Box::new(move |spec, handle| {
            start_crypto_provider_record(
                spec,
                handle,
                catalog_worker_name,
                realtime_worker_name,
                recovering_detail,
                interval_for_period,
                run_catalog,
                run_realtime,
            )
        }),
    )
}

/// Builds a [`ProviderRuntimeRecord`] and spawns the provider's catalog and realtime threads.
///
/// # Errors
/// Returns an error if either worker thread fails to spawn.
#[allow(clippy::too_many_arguments)]
fn start_crypto_provider_record<FCat, FRt>(
    spec: ProviderRuntimeSpec,
    handle: &ProviderStartHandle<'_>,
    catalog_worker_name: &'static str,
    realtime_worker_name: &'static str,
    recovering_detail: &'static str,
    interval_for_period: fn(BarPeriod) -> CryptoResult<&'static str>,
    run_catalog: FCat,
    run_realtime: FRt,
) -> Result<ProviderRuntimeRecord, String>
where
    FCat: FnOnce(
            &Receiver<CryptoCatalogControl>,
            &CatalogPublisher<CryptoCatalogEvent>,
            &Arc<AtomicU64>,
            &Arc<AtomicBool>,
        ) + Send
        + 'static,
    FRt: FnOnce(
            &Receiver<CryptoRealtimeControl>,
            &CryptoEventSender,
            &Arc<AtomicBool>,
            &Arc<AtomicU64>,
            &ProviderCoordinatorWake,
        ) + Send
        + 'static,
{
    let enabled = spec.realtime_enabled;
    let descriptor = spec.descriptor;
    let mut started = handle.start_history_runtime(spec)?;
    let wake = handle.wake();
    let active_workers = handle.active_workers();
    let (catalog_events_tx, catalog_events) = mpsc::sync_channel(COMMAND_CAPACITY);
    let catalog_events_tx = CatalogPublisher::new(catalog_events_tx, descriptor.id, wake.clone());
    let (catalog_controls, catalog_controls_rx) = mpsc::sync_channel(COMMAND_CAPACITY);
    let (realtime_events_tx, realtime_events) = mpsc::sync_channel(REALTIME_CAPACITY);
    let realtime_events_tx = CryptoEventSender::new(realtime_events_tx, descriptor.id);
    let (realtime_controls, realtime_controls_rx) = mpsc::sync_channel(REALTIME_CONTROL_CAPACITY);
    let ws_generation = Arc::new(AtomicU64::new(1));

    if enabled {
        let cat_cancel = Arc::clone(&started.cancellation);
        let cat_lifecycle = Arc::clone(&started.lifecycle);
        let cat_activity = Arc::clone(&active_workers);
        let cat_gen = Arc::clone(&ws_generation);
        let cat_worker = thread::Builder::new()
            .name(catalog_worker_name.to_string())
            .spawn(move || {
                let _guard = ActiveWorkerGuard::register(catalog_worker_name, cat_activity);
                run_catalog(
                    &catalog_controls_rx,
                    &catalog_events_tx,
                    &cat_gen,
                    &cat_cancel,
                );
                if !cat_cancel.load(Ordering::Acquire) {
                    cat_lifecycle
                        .mark_terminal_failure("Provider catalog runtime stopped unexpectedly");
                }
            })
            .map_err(|error| error.to_string())?;
        started.workers.push(cat_worker);

        let rt_cancel = Arc::clone(&started.cancellation);
        let rt_lifecycle = Arc::clone(&started.lifecycle);
        let rt_activity = Arc::clone(&active_workers);
        let rt_wake = wake.clone();
        let rt_worker = thread::Builder::new()
            .name(realtime_worker_name.to_string())
            .spawn(move || {
                let _guard = ActiveWorkerGuard::register(realtime_worker_name, rt_activity);
                run_realtime(
                    &realtime_controls_rx,
                    &realtime_events_tx,
                    &rt_cancel,
                    &ws_generation,
                    &rt_wake,
                );
                if !rt_cancel.load(Ordering::Acquire) {
                    rt_lifecycle.mark_terminal_failure("Provider runtime stopped unexpectedly");
                }
            })
            .map_err(|error| error.to_string())?;
        started.workers.push(rt_worker);
    }

    let provider_id = descriptor.id;
    let bars_from_trades =
        descriptor.capabilities.live_model == aeris_market_runtime::plugin::LiveModel::TradeBuilt;
    let realtime = enabled.then(|| {
        ProviderRealtimeChannels::new(
            move |history| {
                Box::new(CryptoSession {
                    controls: realtime_controls.clone(),
                    history: history.clone(),
                    interval_for_period,
                    bars_from_trades,
                })
            },
            move || {
                let bound = realtime_events.try_recv().ok()?;
                let epoch = bound.epoch;
                let wire = into_wire_provider_event(provider_id, recovering_detail, bound.value);
                (wire.generation == epoch.get().get()).then_some(ProviderEvent::bound(
                    wire.provider,
                    epoch,
                    wire.generation,
                    wire.kind,
                ))
            },
        )
    });

    Ok(ProviderRuntimeRecord {
        descriptor,
        history: started.history,
        cancellation: started.cancellation,
        lifecycle: started.lifecycle,
        realtime,
        display_depth: None,
        catalog: ProviderCatalogChannels {
            enabled,
            channels: Box::new(ProviderCatalogChannelImpl::new(
                catalog_controls,
                catalog_events,
                dispatch_crypto_catalog,
            )),
        },
        workers: started.workers,
    })
}

fn dispatch_crypto_catalog(
    controls: &SyncSender<CryptoCatalogControl>,
    provider: &str,
    command: ProviderCatalogCommand,
) -> Result<(), String> {
    match command {
        ProviderCatalogCommand::Search(search) => {
            try_send_catalog_control(controls, CryptoCatalogControl::Search(search), provider)
        }
        ProviderCatalogCommand::Select(select) => {
            try_send_catalog_control(controls, CryptoCatalogControl::Select(select), provider)
        }
        ProviderCatalogCommand::Screen(_) | ProviderCatalogCommand::Scan(_) => Err(format!(
            "{provider} does not support market screening or scanning"
        )),
    }
}

/// Runtime-scoped shared catalog cache for public crypto venues so `binance`, `bybit`, `okx`,
/// `coinbase`, and `crypto_agg` never duplicate exchange catalog HTTP fetches.
#[derive(Default)]
pub(crate) struct SharedCryptoCatalogs {
    binance: std::sync::Mutex<Option<(Instant, Arc<aeris_binance_market_adapter::BinanceCatalog>)>>,
    bybit: std::sync::Mutex<Option<(Instant, Arc<aeris_bybit_market_adapter::BybitCatalog>)>>,
    okx: std::sync::Mutex<Option<(Instant, Arc<aeris_okx_market_adapter::OkxCatalog>)>>,
    coinbase:
        std::sync::Mutex<Option<(Instant, Arc<aeris_coinbase_market_adapter::CoinbaseCatalog>)>>,
}

const SHARED_CATALOG_TTL: Duration = Duration::from_mins(15);

impl SharedCryptoCatalogs {
    pub(crate) fn get_or_fetch_binance(
        &self,
        force_refresh: bool,
    ) -> CryptoResult<Arc<aeris_binance_market_adapter::BinanceCatalog>> {
        self.get_or_fetch_binance_with_timeout(force_refresh, None)
    }

    pub(crate) fn get_or_fetch_binance_with_timeout(
        &self,
        force_refresh: bool,
        timeout: Option<Duration>,
    ) -> CryptoResult<Arc<aeris_binance_market_adapter::BinanceCatalog>> {
        let mut guard = self
            .binance
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !force_refresh
            && let Some((at, catalog)) = guard.as_ref()
            && at.elapsed() < SHARED_CATALOG_TTL
        {
            return Ok(Arc::clone(catalog));
        }
        let mut config = aeris_binance_market_adapter::BinanceHttpConfig::default();
        if let Some(timeout) = timeout {
            config.timeout = timeout;
        }
        let loaded = Arc::new(aeris_binance_market_adapter::fetch_catalog(config)?);
        *guard = Some((Instant::now(), Arc::clone(&loaded)));
        Ok(loaded)
    }

    pub(crate) fn get_or_fetch_bybit(
        &self,
        force_refresh: bool,
    ) -> CryptoResult<Arc<aeris_bybit_market_adapter::BybitCatalog>> {
        self.get_or_fetch_bybit_with_timeout(force_refresh, None)
    }

    pub(crate) fn get_or_fetch_bybit_with_timeout(
        &self,
        force_refresh: bool,
        timeout: Option<Duration>,
    ) -> CryptoResult<Arc<aeris_bybit_market_adapter::BybitCatalog>> {
        let mut guard = self
            .bybit
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !force_refresh
            && let Some((at, catalog)) = guard.as_ref()
            && at.elapsed() < SHARED_CATALOG_TTL
        {
            return Ok(Arc::clone(catalog));
        }
        let mut config = aeris_bybit_market_adapter::BybitHttpConfig::default();
        if let Some(timeout) = timeout {
            config.timeout = timeout;
        }
        let loaded = Arc::new(aeris_bybit_market_adapter::fetch_catalog(config)?);
        *guard = Some((Instant::now(), Arc::clone(&loaded)));
        Ok(loaded)
    }

    pub(crate) fn get_or_fetch_okx(
        &self,
        force_refresh: bool,
    ) -> CryptoResult<Arc<aeris_okx_market_adapter::OkxCatalog>> {
        self.get_or_fetch_okx_with_timeout(force_refresh, None)
    }

    pub(crate) fn get_or_fetch_okx_with_timeout(
        &self,
        force_refresh: bool,
        timeout: Option<Duration>,
    ) -> CryptoResult<Arc<aeris_okx_market_adapter::OkxCatalog>> {
        let mut guard = self
            .okx
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !force_refresh
            && let Some((at, catalog)) = guard.as_ref()
            && at.elapsed() < SHARED_CATALOG_TTL
        {
            return Ok(Arc::clone(catalog));
        }
        let mut config = aeris_okx_market_adapter::OkxHttpConfig::default();
        if let Some(timeout) = timeout {
            config.timeout = timeout;
        }
        let loaded = Arc::new(aeris_okx_market_adapter::fetch_catalog(config)?);
        *guard = Some((Instant::now(), Arc::clone(&loaded)));
        Ok(loaded)
    }

    pub(crate) fn get_or_fetch_coinbase(
        &self,
        force_refresh: bool,
    ) -> CryptoResult<Arc<aeris_coinbase_market_adapter::CoinbaseCatalog>> {
        self.get_or_fetch_coinbase_with_timeout(force_refresh, None)
    }

    pub(crate) fn get_or_fetch_coinbase_with_timeout(
        &self,
        force_refresh: bool,
        timeout: Option<Duration>,
    ) -> CryptoResult<Arc<aeris_coinbase_market_adapter::CoinbaseCatalog>> {
        let mut guard = self
            .coinbase
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !force_refresh
            && let Some((at, catalog)) = guard.as_ref()
            && at.elapsed() < SHARED_CATALOG_TTL
        {
            return Ok(Arc::clone(catalog));
        }
        let mut config = aeris_coinbase_market_adapter::CoinbaseHttpConfig::default();
        if let Some(timeout) = timeout {
            config.timeout = timeout;
        }
        let loaded = Arc::new(aeris_coinbase_market_adapter::fetch_catalog(config)?);
        *guard = Some((Instant::now(), Arc::clone(&loaded)));
        Ok(loaded)
    }
}

/// Normalizes USD-pegged stablecoin quotes (`USDT`, `USDC`, etc.) to `"USD"` for practice-account
/// contract currency compatibility, matching `hyperliquid_realtime`.
fn normalized_contract_currency(quote_asset: &str) -> String {
    match quote_asset.to_ascii_uppercase().as_str() {
        "USD" | "USDT" | "USDC" | "FDUSD" | "USDE" | "DAI" => "USD".to_string(),
        _ => quote_asset.to_string(),
    }
}

/// Builds standard [`ProviderContractMetadata`] for a fixed-tick linear crypto perpetual or spot instrument.
///
/// Fixed-tick venues leave `price_significant_figures` and `price_max_decimals` unset so
/// `instrument_terms_from_install` resolves `PriceGrid::Fixed` from `InstallProviderInstrument::price_increment`.
#[must_use]
pub(crate) fn crypto_contract_metadata(
    is_spot: bool,
    quote_asset: &str,
    quantity_decimals: u8,
) -> ProviderContractMetadata {
    let order_quantity_increment = NORMALIZED_QUANTITY_SCALE
        .checked_sub(u32::from(quantity_decimals))
        .and_then(|digits| 10_i64.checked_pow(digits));
    ProviderContractMetadata {
        point_value: Some(1),
        point_value_scale: Some(0),
        currency: Some(normalized_contract_currency(quote_asset)),
        order_quantity_increment,
        instrument_class: Some(if is_spot {
            aeris_contracts::ProviderInstrumentClass::CryptoSpot
        } else {
            aeris_contracts::ProviderInstrumentClass::CryptoPerpetual
        } as i32),
        ..Default::default()
    }
}

/// Builds an [`InstallProviderInstrument`] for a selected crypto instrument.
#[allow(clippy::too_many_arguments)]
#[must_use]
pub(crate) fn build_install_instrument(
    provider: &str,
    entitlement_id: &str,
    session_generation: u64,
    selection_generation: u64,
    instrument_id: String,
    provider_symbol: String,
    display_symbol: String,
    venue_id: String,
    quantity_decimals: u8,
    tick_size_fixed: i64,
    is_spot: bool,
    quote_asset: &str,
) -> InstallProviderInstrument {
    let terms = crypto_contract_metadata(is_spot, quote_asset, quantity_decimals);
    InstallProviderInstrument {
        provider: provider.to_string(),
        session_generation: session_generation.max(1),
        selection_generation: selection_generation.max(1),
        instrument_id,
        provider_symbol,
        display_symbol,
        venue_id,
        price_scale: NORMALIZED_PRICE_SCALE,
        quantity_scale: NORMALIZED_QUANTITY_SCALE,
        entitlement_id: entitlement_id.to_string(),
        price_increment: Some(tick_size_fixed.max(1)),
        contract_metadata: Some(Box::new(terms)),
    }
}

/// Publishes one catalog event, returning `true` when the worker should stop.
pub(crate) fn publish_catalog_event(
    events: &CatalogPublisher<CryptoCatalogEvent>,
    event: CryptoCatalogEvent,
    stop: &Arc<AtomicBool>,
) -> bool {
    if stop.load(Ordering::Acquire) {
        return true;
    }
    events.send(event).is_err()
}

/// Publishes one rejected catalog search/selection result.
pub(crate) fn reject_catalog(
    events: &CatalogPublisher<CryptoCatalogEvent>,
    consumer_id: u64,
    provider: &str,
    command_generation: u64,
    reason: ProviderCatalogRejectionReason,
    selection: bool,
    stop: &Arc<AtomicBool>,
) -> bool {
    publish_catalog_event(
        events,
        CryptoCatalogEvent::Rejected {
            rejection: ProviderCatalogRejected {
                consumer_id,
                provider: provider.to_string(),
                provider_generation: None,
                command_generation,
                reason,
            },
            selection,
        },
        stop,
    )
}

/// Emits a lifecycle event with bounded backpressure retry; returns `false` if disconnected/stopped.
pub(crate) fn emit_lifecycle(
    sink: ProviderEventSink,
    events: &CryptoEventSender,
    event: CryptoRealtimeEvent,
    wake: &ProviderCoordinatorWake,
    stop: &Arc<AtomicBool>,
) -> bool {
    let generation = event.generation();
    let deadline = Instant::now() + LIFECYCLE_EMIT_BACKPRESSURE;
    let mut pending = Fenced {
        epoch: sink.epoch,
        value: event,
    };
    loop {
        if stop.load(Ordering::Acquire) {
            return false;
        }
        match events.events.try_send(pending) {
            Ok(()) => {
                wake.notify();
                return true;
            }
            Err(TrySendError::Disconnected(_)) => return false,
            Err(TrySendError::Full(returned)) => {
                if Instant::now() >= deadline {
                    // The coordinator never saw this transition; it recovers the session.
                    wake.report_overflow(events.provider, generation);
                    return true;
                }
                pending = returned;
                thread::sleep(LIFECYCLE_EMIT_POLL);
            }
        }
    }
}

/// Emits one market-data event without blocking the socket thread. A full queue drops a
/// latest-value event (the next one replaces it) but reports a lost trade or candle as an
/// overflow, so the coordinator recovers the session and reseeds history over the hole.
/// Nothing more is queued for a generation that already overflowed: the coordinator discards it.
pub(crate) fn emit_data(
    sink: ProviderEventSink,
    events: &CryptoEventSender,
    event: CryptoRealtimeEvent,
    wake: &ProviderCoordinatorWake,
) {
    let generation = event.generation();
    if wake.overflowed(events.provider, generation) {
        return;
    }
    let sequenced = event.is_sequenced();
    match events.events.try_send(sink.stamp(event)) {
        Ok(()) => wake.notify(),
        Err(TrySendError::Full(_)) if sequenced => {
            wake.report_overflow(events.provider, generation);
        }
        Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => {}
    }
}

/// Current monotonic-ish wall-clock Unix nanoseconds for `received_unix_nanos`.
#[must_use]
pub(crate) fn now_unix_nanos() -> i64 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(1, |d| d.as_nanos());
    i64::try_from(nanos).unwrap_or(i64::MAX).max(1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use aeris_instruments::{InstrumentClass, InstrumentDecimal, PriceGrid};
    use aeris_market_runtime::market_service::instrument_terms_from_install;

    #[test]
    fn a_burst_that_fills_the_queue_reports_lost_prints_instead_of_dropping_them_silently() {
        let (sender, received) = mpsc::sync_channel(1);
        let events = CryptoEventSender::new(sender, "binance");
        let wake = ProviderCoordinatorWake::for_test_providers(["binance"]);
        let sink = ProviderEventSink {
            epoch: aeris_market_engine::fence::EpochSequence::<ProviderTag>::default().next(),
        };
        emit_data(
            sink,
            &events,
            CryptoRealtimeEvent::Heartbeat(3, None),
            &wake,
        );
        // A latest-value event the next one replaces is dropped without forcing recovery.
        emit_data(
            sink,
            &events,
            CryptoRealtimeEvent::Heartbeat(3, None),
            &wake,
        );
        assert!(!wake.overflowed("binance", 3));
        // A lost trade batch leaves a hole: the provider is marked overflowed so the coordinator
        // recovers the session and reseeds history over it.
        emit_data(
            sink,
            &events,
            CryptoRealtimeEvent::Trades(3, Vec::new()),
            &wake,
        );
        assert!(wake.overflowed("binance", 3));
        assert!(received.try_recv().is_ok());
        // Nothing more is queued for the overflowed generation; the next session's data flows.
        emit_data(
            sink,
            &events,
            CryptoRealtimeEvent::Heartbeat(3, None),
            &wake,
        );
        assert!(received.try_recv().is_err());
        emit_data(
            sink,
            &events,
            CryptoRealtimeEvent::Heartbeat(4, None),
            &wake,
        );
        assert!(received.try_recv().is_ok());
    }

    #[test]
    fn a_lost_candle_is_reported_like_a_lost_trade() {
        let (sender, _received) = mpsc::sync_channel(1);
        let events = CryptoEventSender::new(sender, "bybit");
        let wake = ProviderCoordinatorWake::for_test_providers(["bybit"]);
        let sink = ProviderEventSink {
            epoch: aeris_market_engine::fence::EpochSequence::<ProviderTag>::default().next(),
        };
        emit_data(
            sink,
            &events,
            CryptoRealtimeEvent::Heartbeat(5, None),
            &wake,
        );
        let bar = MarketBar {
            source_sequence: 1,
            exchange_timestamp_seconds: 60,
            exchange_timestamp_unix_nanos: 60_000_000_000,
            open: 10,
            high: 11,
            low: 9,
            close: 10,
            volume: 1,
        };
        emit_data(
            sink,
            &events,
            CryptoRealtimeEvent::Candle(5, "BTCUSDT".into(), "1m".into(), bar),
            &wake,
        );
        assert!(wake.overflowed("bybit", 5));
    }

    #[test]
    fn fixed_tick_crypto_providers_produce_valid_practice_trading_terms() {
        let cases = [
            (
                "crypto_agg",
                "instrument:crypto_agg:BTCUSDT.P",
                "PERP:BTC:USDT",
                "BTCUSDT.P",
                "AGG-PERP",
                3_u8,
                10_000_000_i64,
                false,
                InstrumentClass::CryptoPerpetual,
            ),
            (
                "crypto_agg",
                "instrument:crypto_agg:BTCUSDT",
                "SPOT:BTC:USDT",
                "BTCUSDT",
                "AGG-SPOT",
                5_u8,
                1_000_000_i64,
                true,
                InstrumentClass::CryptoSpot,
            ),
            (
                "binance",
                "instrument:binance:usdm:BTCUSDT",
                "usdm:BTCUSDT",
                "BTCUSDT.P",
                "BINANCE-FUTURES",
                3_u8,
                10_000_000_i64,
                false,
                InstrumentClass::CryptoPerpetual,
            ),
            (
                "bybit",
                "instrument:bybit:linear:BTCUSDT",
                "linear:BTCUSDT",
                "BTCUSDT.P",
                "BYBIT-LINEAR",
                3_u8,
                10_000_000_i64,
                false,
                InstrumentClass::CryptoPerpetual,
            ),
            (
                "okx",
                "instrument:okx:swap:BTC-USDT-SWAP",
                "swap:BTC-USDT-SWAP",
                "BTCUSDT.P",
                "OKX-SWAP",
                2_u8,
                10_000_000_i64,
                false,
                InstrumentClass::CryptoPerpetual,
            ),
        ];

        for (
            provider,
            instrument_id,
            provider_symbol,
            display_symbol,
            venue_id,
            qty_decimals,
            tick_size_fixed,
            is_spot,
            expected_class,
        ) in cases
        {
            let install = build_install_instrument(
                provider,
                "public",
                1,
                1,
                instrument_id.to_string(),
                provider_symbol.to_string(),
                display_symbol.to_string(),
                venue_id.to_string(),
                qty_decimals,
                tick_size_fixed,
                is_spot,
                "USDT",
            );
            let terms = instrument_terms_from_install(&install).unwrap_or_else(|err| {
                panic!("{provider} ({display_symbol}) must produce valid trading terms: {err}")
            });
            assert_eq!(terms.instrument_class, expected_class);
            assert_eq!(
                terms.price_grid,
                PriceGrid::Fixed(
                    InstrumentDecimal::try_new(tick_size_fixed, 8).expect("fixed tick")
                )
            );
            assert_eq!(terms.currency, "USD");
            assert_eq!(terms.route.provider_id, provider);
        }
    }
}
