//! Shared runtime plumbing for public cryptocurrency exchange providers
//! (Binance, Bybit, OKX, Coinbase, and the Aggregated multi-venue feed).

use std::{
    collections::{BTreeSet, VecDeque},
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
    CryptoError, CryptoResult, LiquidationLedger, NORMALIZED_PRICE_SCALE,
    NORMALIZED_QUANTITY_SCALE, book::BookEvent,
};
use aeris_market_data::{BarPeriod, DepthSnapshot, MarketBar, MarketTrade, TopOfBookQuote};
use aeris_market_runtime::engine::{
    MarketStream,
    fence::{Epoch, Fenced, ProviderTag},
};
use aeris_market_runtime::{
    ProviderCatalogRejected, ProviderCatalogRejectionReason, ProviderInstrumentSearchResult,
    SearchProviderInstruments, SelectProviderInstrument,
    plugin::{
        ActiveWorkerGuard, COMMAND_CAPACITY, CatalogPublisher, HistoryRequest, HistorySnapshot,
        HistorySource, ProviderCandleRepair, ProviderCandleSymbol, ProviderCatalogChannelImpl,
        ProviderCatalogChannels, ProviderCatalogCommand, ProviderCatalogEvent,
        ProviderCoordinatorWake, ProviderDemand, ProviderDescriptor, ProviderDisconnect,
        ProviderEvent, ProviderEventKind, ProviderEventSink, ProviderFault, ProviderFaultKind,
        ProviderRealtimeChannels, ProviderRuntimeRecord, ProviderRuntimeSpec, ProviderSession,
        ProviderSessionError, ProviderStartHandle, ProviderTradeBatch, REALTIME_CAPACITY,
        WireProviderEvent, history_instrument_from_install, try_control, try_send_catalog_control,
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
pub(crate) const TRADE_BATCH_SIZE: usize = 128;
pub(crate) const TRADE_BATCH_FLUSH_INTERVAL: Duration = Duration::from_millis(12);
pub(crate) const MAXIMUM_PENDING_TRADES: usize = 16_384;
pub(crate) const MAXIMUM_PENDING_CANDLES: usize = 512;

/// Instrument routing identity carried in a provider demand update.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct CryptoInstrumentDemand {
    pub provider_symbol: String,
    pub instrument_id: String,
    pub entitlement_id: String,
    pub price_scale: u8,
    pub quantity_scale: u8,
}

impl CryptoInstrumentDemand {
    pub(crate) fn book_event(
        &self,
        session_generation: u64,
        source_sequence: u64,
        received_unix_nanos: i64,
    ) -> BookEvent<'_> {
        BookEvent {
            instrument_id: &self.instrument_id,
            entitlement_id: &self.entitlement_id,
            session_generation,
            source_sequence,
            received_unix_nanos,
        }
    }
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
    CandleRepair(u64, ProviderCandleRepair),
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
            | Self::CandleRepair(generation, ..)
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
        matches!(
            self,
            Self::Candle(..) | Self::CandleRepair(..) | Self::Trades(..)
        )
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

fn instrument_demand(
    instrument: &InstallProviderInstrument,
    instrument_id: &str,
    entitlement_id: &str,
) -> Option<CryptoInstrumentDemand> {
    Some(CryptoInstrumentDemand {
        provider_symbol: instrument.provider_symbol.clone(),
        instrument_id: instrument_id.to_owned(),
        entitlement_id: entitlement_id.to_owned(),
        price_scale: u8::try_from(instrument.price_scale).ok()?,
        quantity_scale: u8::try_from(instrument.quantity_scale).ok()?,
    })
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
        let Some(mapping) =
            instrument_demand(instrument, &series.instrument_id, &series.entitlement_id)
        else {
            continue;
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
        let Some(mapping) = instrument_demand(
            instrument,
            &instrument.instrument_id,
            &instrument.entitlement_id,
        ) else {
            continue;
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
        | CryptoRealtimeEvent::CandleRepair(g, ..)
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
        CryptoRealtimeEvent::CandleRepair(_, repair) => ProviderEventKind::CandleRepair(repair),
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
        let snapshot = if native_ok {
            self.fetch_direct(request, &instrument, provider_gen)?
        } else {
            let native_secs = match self {
                Self::Binance(_) | Self::Aggregated(_) => crate::binance::BINANCE_NATIVE_SECONDS,
                Self::Bybit(_) | Self::Okx(_) => crate::bybit::BYBIT_NATIVE_SECONDS,
                Self::Coinbase(_) => crate::coinbase::COINBASE_NATIVE_SECONDS,
            };
            let Some((base_period, ratio)) =
                crate::resample::select_base_period(target, native_secs)
            else {
                return Err("Provider history is unavailable for this interval".to_string());
            };
            let base_req = crate::resample::derive_base_request(request, base_period, ratio);
            let base_snap = self.fetch_direct(&base_req, &instrument, provider_gen)?;
            crate::resample::resample_snapshot(target, base_snap)?
        };
        if let Self::Aggregated(agg) = self {
            crate::aggregated_crypto::record_forming_seed(
                &agg.forming_seeds,
                request,
                &instrument,
                &snapshot,
            );
        }
        Ok(snapshot)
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
            Self::Aggregated(agg) => crate::aggregated_crypto::fetch_aggregated_history(
                agg,
                request,
                instrument,
                provider_gen,
            )
            .map_err(CryptoError::into_message),
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct CryptoWorkerConfig {
    pub catalog_worker_name: &'static str,
    pub realtime_worker_name: &'static str,
    pub recovering_detail: &'static str,
    pub interval_for_period: fn(BarPeriod) -> CryptoResult<&'static str>,
}

/// Builds a [`ProviderRuntimeSpec`] for a public crypto provider.
pub(crate) fn crypto_provider_spec<FCat, FRt>(
    descriptor: ProviderDescriptor,
    history: CryptoHistorySource,
    realtime_enabled: bool,
    config: CryptoWorkerConfig,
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
            start_crypto_provider_record(spec, handle, config, run_catalog, run_realtime)
        }),
    )
}

/// Builds a [`ProviderRuntimeRecord`] and spawns the provider's catalog and realtime threads.
///
/// # Errors
/// Returns an error if either worker thread fails to spawn.
fn start_crypto_provider_record<FCat, FRt>(
    spec: ProviderRuntimeSpec,
    handle: &ProviderStartHandle<'_>,
    config: CryptoWorkerConfig,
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
    let (catalog_events_tx, catalog_events) = mpsc::sync_channel(COMMAND_CAPACITY);
    let catalog_events_tx = CatalogPublisher::new(catalog_events_tx, descriptor.id, wake.clone());
    let (catalog_controls, catalog_controls_rx) = mpsc::sync_channel(COMMAND_CAPACITY);
    let (realtime_events_tx, realtime_events) = mpsc::sync_channel(REALTIME_CAPACITY);
    let realtime_events_tx = CryptoEventSender::new(realtime_events_tx, descriptor.id);
    let (realtime_controls, realtime_controls_rx) = mpsc::sync_channel(REALTIME_CONTROL_CAPACITY);
    let ws_generation = Arc::new(AtomicU64::new(1));

    if enabled {
        let cat_gen = Arc::clone(&ws_generation);
        spawn_crypto_worker(
            &mut started,
            handle,
            config.catalog_worker_name,
            "Provider catalog runtime stopped unexpectedly",
            move |cat_cancel| {
                run_catalog(
                    &catalog_controls_rx,
                    &catalog_events_tx,
                    &cat_gen,
                    cat_cancel,
                );
            },
        )
        .map_err(|error| error.to_string())?;
        spawn_crypto_worker(
            &mut started,
            handle,
            config.realtime_worker_name,
            "Provider runtime stopped unexpectedly",
            move |rt_cancel| {
                run_realtime(
                    &realtime_controls_rx,
                    &realtime_events_tx,
                    rt_cancel,
                    &ws_generation,
                    &wake,
                );
            },
        )
        .map_err(|error| error.to_string())?;
    }

    let realtime =
        enabled.then(|| realtime_channels(descriptor, config, realtime_controls, realtime_events));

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

fn spawn_crypto_worker(
    started: &mut aeris_market_runtime::plugin::StartedProviderRuntime,
    handle: &ProviderStartHandle<'_>,
    name: &'static str,
    failure: &'static str,
    run: impl FnOnce(&Arc<AtomicBool>) + Send + 'static,
) -> std::io::Result<()> {
    let cancellation = Arc::clone(&started.cancellation);
    let lifecycle = Arc::clone(&started.lifecycle);
    let activity = handle.active_workers();
    let worker = thread::Builder::new()
        .name(name.to_owned())
        .spawn(move || {
            let _guard = ActiveWorkerGuard::register(name, activity);
            run(&cancellation);
            if !cancellation.load(Ordering::Acquire) {
                lifecycle.mark_terminal_failure(failure);
            }
        })?;
    started.workers.push(worker);
    Ok(())
}

fn realtime_channels(
    descriptor: ProviderDescriptor,
    config: CryptoWorkerConfig,
    realtime_controls: SyncSender<CryptoRealtimeControl>,
    realtime_events: Receiver<Fenced<ProviderTag, CryptoRealtimeEvent>>,
) -> ProviderRealtimeChannels {
    let CryptoWorkerConfig {
        interval_for_period,
        recovering_detail,
        ..
    } = config;
    let provider_id = descriptor.id;
    let bars_from_trades =
        descriptor.capabilities.live_model == aeris_market_runtime::plugin::LiveModel::TradeBuilt;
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
    binance: std::sync::Mutex<Option<TimedCatalog<aeris_binance_market_adapter::BinanceCatalog>>>,
    bybit: std::sync::Mutex<Option<TimedCatalog<aeris_bybit_market_adapter::BybitCatalog>>>,
    okx: std::sync::Mutex<Option<TimedCatalog<aeris_okx_market_adapter::OkxCatalog>>>,
    coinbase:
        std::sync::Mutex<Option<TimedCatalog<aeris_coinbase_market_adapter::CoinbaseCatalog>>>,
}

pub(crate) type TimedCatalog<C> = (Instant, Arc<C>);
pub(crate) const SHARED_CATALOG_TTL: Duration = Duration::from_mins(15);

impl SharedCryptoCatalogs {
    pub(crate) fn get_or_fetch_binance(
        &self,
        force_refresh: bool,
    ) -> CryptoResult<Arc<aeris_binance_market_adapter::BinanceCatalog>> {
        self.get_or_fetch_binance_with_timeout(force_refresh, None)
            .map(|(_, catalog)| catalog)
    }

    pub(crate) fn get_or_fetch_binance_with_timeout(
        &self,
        force_refresh: bool,
        timeout: Option<Duration>,
    ) -> CryptoResult<TimedCatalog<aeris_binance_market_adapter::BinanceCatalog>> {
        let mut guard = self
            .binance
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !force_refresh
            && let Some((at, catalog)) = guard.as_ref()
            && at.elapsed() < SHARED_CATALOG_TTL
        {
            return Ok((*at, Arc::clone(catalog)));
        }
        let mut config = aeris_binance_market_adapter::BinanceHttpConfig::default();
        if let Some(timeout) = timeout {
            config.timeout = timeout;
        }
        let loaded = Arc::new(aeris_binance_market_adapter::fetch_catalog(config)?);
        let loaded_at = Instant::now();
        *guard = Some((loaded_at, Arc::clone(&loaded)));
        Ok((loaded_at, loaded))
    }

    pub(crate) fn get_or_fetch_bybit(
        &self,
        force_refresh: bool,
    ) -> CryptoResult<Arc<aeris_bybit_market_adapter::BybitCatalog>> {
        self.get_or_fetch_bybit_with_timeout(force_refresh, None)
            .map(|(_, catalog)| catalog)
    }

    pub(crate) fn get_or_fetch_bybit_with_timeout(
        &self,
        force_refresh: bool,
        timeout: Option<Duration>,
    ) -> CryptoResult<TimedCatalog<aeris_bybit_market_adapter::BybitCatalog>> {
        let mut guard = self
            .bybit
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !force_refresh
            && let Some((at, catalog)) = guard.as_ref()
            && at.elapsed() < SHARED_CATALOG_TTL
        {
            return Ok((*at, Arc::clone(catalog)));
        }
        let mut config = aeris_bybit_market_adapter::BybitHttpConfig::default();
        if let Some(timeout) = timeout {
            config.timeout = timeout;
        }
        let loaded = Arc::new(aeris_bybit_market_adapter::fetch_catalog(config)?);
        let loaded_at = Instant::now();
        *guard = Some((loaded_at, Arc::clone(&loaded)));
        Ok((loaded_at, loaded))
    }

    pub(crate) fn get_or_fetch_okx(
        &self,
        force_refresh: bool,
    ) -> CryptoResult<Arc<aeris_okx_market_adapter::OkxCatalog>> {
        self.get_or_fetch_okx_with_timeout(force_refresh, None)
            .map(|(_, catalog)| catalog)
    }

    pub(crate) fn get_or_fetch_okx_with_timeout(
        &self,
        force_refresh: bool,
        timeout: Option<Duration>,
    ) -> CryptoResult<TimedCatalog<aeris_okx_market_adapter::OkxCatalog>> {
        let mut guard = self
            .okx
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !force_refresh
            && let Some((at, catalog)) = guard.as_ref()
            && at.elapsed() < SHARED_CATALOG_TTL
        {
            return Ok((*at, Arc::clone(catalog)));
        }
        let mut config = aeris_okx_market_adapter::OkxHttpConfig::default();
        if let Some(timeout) = timeout {
            config.timeout = timeout;
        }
        let loaded = Arc::new(aeris_okx_market_adapter::fetch_catalog(config)?);
        let loaded_at = Instant::now();
        *guard = Some((loaded_at, Arc::clone(&loaded)));
        Ok((loaded_at, loaded))
    }

    pub(crate) fn get_or_fetch_coinbase(
        &self,
        force_refresh: bool,
    ) -> CryptoResult<Arc<aeris_coinbase_market_adapter::CoinbaseCatalog>> {
        self.get_or_fetch_coinbase_with_timeout(force_refresh, None)
            .map(|(_, catalog)| catalog)
    }

    pub(crate) fn get_or_fetch_coinbase_with_timeout(
        &self,
        force_refresh: bool,
        timeout: Option<Duration>,
    ) -> CryptoResult<TimedCatalog<aeris_coinbase_market_adapter::CoinbaseCatalog>> {
        let mut guard = self
            .coinbase
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !force_refresh
            && let Some((at, catalog)) = guard.as_ref()
            && at.elapsed() < SHARED_CATALOG_TTL
        {
            return Ok((*at, Arc::clone(catalog)));
        }
        let mut config = aeris_coinbase_market_adapter::CoinbaseHttpConfig::default();
        if let Some(timeout) = timeout {
            config.timeout = timeout;
        }
        let loaded = Arc::new(aeris_coinbase_market_adapter::fetch_catalog(config)?);
        let loaded_at = Instant::now();
        *guard = Some((loaded_at, Arc::clone(&loaded)));
        Ok((loaded_at, loaded))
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

pub(crate) struct CryptoInstrument<'a> {
    pub instrument_id: String,
    pub provider_symbol: String,
    pub display_symbol: String,
    pub venue_id: String,
    pub quantity_decimals: u8,
    pub tick_size_fixed: i64,
    pub is_spot: bool,
    pub quote_asset: &'a str,
}

impl CryptoInstrument<'_> {
    /// Builds an [`InstallProviderInstrument`] for a selected crypto instrument.
    #[must_use]
    pub(crate) fn install(
        self,
        provider: &str,
        entitlement_id: &str,
        session_generation: u64,
        selection_generation: u64,
    ) -> InstallProviderInstrument {
        let Self {
            instrument_id,
            provider_symbol,
            display_symbol,
            venue_id,
            quantity_decimals,
            tick_size_fixed,
            is_spot,
            quote_asset,
        } = self;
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
}

pub(crate) struct CatalogWorker<'a> {
    pub controls: &'a Receiver<CryptoCatalogControl>,
    pub events: &'a CatalogPublisher<CryptoCatalogEvent>,
    pub ws_generation: &'a AtomicU64,
    pub stop: &'a Arc<AtomicBool>,
    pub provider: &'static str,
}

impl CatalogWorker<'_> {
    pub(crate) fn run<C>(
        &self,
        fetch: impl Fn(bool) -> CryptoResult<Arc<C>>,
        search: impl Fn(&C, &SearchProviderInstruments, u64) -> ProviderInstrumentSearchResult,
        select: impl Fn(&C, &SelectProviderInstrument, u64) -> Option<InstallProviderInstrument>,
    ) {
        let mut catalog = None;
        let mut selection_generation = 0_u64;
        let mut next_refresh = Instant::now();
        while !self.stop.load(Ordering::Acquire) {
            let wait = if catalog.is_some() {
                next_refresh
                    .saturating_duration_since(Instant::now())
                    .min(CATALOG_POLL_INTERVAL)
            } else {
                CATALOG_POLL_INTERVAL
            };
            match self.controls.recv_timeout(wait) {
                Ok(command) => {
                    if catalog.is_none() {
                        catalog = fetch(false).ok();
                        next_refresh = Instant::now() + CATALOG_REFRESH_INTERVAL;
                    }
                    let Some(current) = catalog.as_deref() else {
                        if self.reject(&command) {
                            return;
                        }
                        continue;
                    };
                    let event = match &command {
                        CryptoCatalogControl::Search(request) => {
                            CryptoCatalogEvent::SearchCompleted(search(
                                current,
                                request,
                                self.ws_generation.load(Ordering::Acquire).max(1),
                            ))
                        }
                        CryptoCatalogControl::Select(request) => {
                            let next = selection_generation.saturating_add(1);
                            let Some(instrument) = select(current, request, next) else {
                                if self.reject(&command) {
                                    return;
                                }
                                continue;
                            };
                            selection_generation = next;
                            CryptoCatalogEvent::SelectionResolved {
                                consumer_id: request.consumer_id,
                                command_generation: request.selection_generation,
                                instrument,
                            }
                        }
                    };
                    if publish_catalog_event(self.events, event, self.stop) {
                        return;
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            }
            if catalog.is_some()
                && Instant::now() >= next_refresh
                && self.refresh(&mut catalog, &mut next_refresh, &fetch)
            {
                return;
            }
        }
    }

    fn refresh<C>(
        &self,
        catalog: &mut Option<Arc<C>>,
        next_refresh: &mut Instant,
        fetch: &impl Fn(bool) -> CryptoResult<Arc<C>>,
    ) -> bool {
        let refreshed = fetch(true);
        *next_refresh = Instant::now() + CATALOG_REFRESH_INTERVAL;
        match refreshed {
            Ok(loaded) => {
                *catalog = Some(loaded);
                false
            }
            Err(error) => publish_catalog_event(
                self.events,
                CryptoCatalogEvent::RefreshFailed {
                    detail: error.into_message(),
                },
                self.stop,
            ),
        }
    }

    pub(crate) fn reject(&self, command: &CryptoCatalogControl) -> bool {
        let (consumer, generation, reason) = match command {
            CryptoCatalogControl::Search(search) => (
                search.consumer_id,
                search.search_generation,
                ProviderCatalogRejectionReason::SearchRejected,
            ),
            CryptoCatalogControl::Select(select) => (
                select.consumer_id,
                select.selection_generation,
                ProviderCatalogRejectionReason::InstrumentUnavailable,
            ),
        };
        reject_catalog(
            self.events,
            consumer,
            self.provider,
            generation,
            reason,
            self.stop,
        )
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
fn reject_catalog(
    events: &CatalogPublisher<CryptoCatalogEvent>,
    consumer_id: u64,
    provider: &str,
    command_generation: u64,
    reason: ProviderCatalogRejectionReason,
    stop: &Arc<AtomicBool>,
) -> bool {
    let selection = matches!(
        reason,
        ProviderCatalogRejectionReason::InstrumentUnavailable
    );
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

/// Bounded per-session trade batcher that coalesces high-frequency exchange prints into
/// multi-trade channel messages and absorbs transient coordinator backpressure before
/// declaring an overflow.
pub(crate) struct CryptoTradeBatcher {
    pending: VecDeque<MarketTrade>,
    last_flush: Instant,
}

impl CryptoTradeBatcher {
    pub(crate) fn new() -> Self {
        Self {
            pending: VecDeque::with_capacity(TRADE_BATCH_SIZE * 2),
            last_flush: Instant::now(),
        }
    }

    pub(crate) fn clear(&mut self) {
        self.pending.clear();
        self.last_flush = Instant::now();
    }

    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    pub(crate) fn push(
        &mut self,
        trade: MarketTrade,
        sink: ProviderEventSink,
        events: &CryptoEventSender,
        wake: &ProviderCoordinatorWake,
        generation: u64,
    ) {
        if wake.overflowed(events.provider, generation) {
            self.pending.clear();
            return;
        }
        self.pending.push_back(trade);
        if self.pending.len() >= TRADE_BATCH_SIZE {
            self.flush_internal(false, sink, events, wake, generation);
        }
    }

    pub(crate) fn push_many(
        &mut self,
        trades: impl IntoIterator<Item = MarketTrade>,
        sink: ProviderEventSink,
        events: &CryptoEventSender,
        wake: &ProviderCoordinatorWake,
        generation: u64,
    ) {
        if wake.overflowed(events.provider, generation) {
            self.pending.clear();
            return;
        }
        self.pending.extend(trades);
        if self.pending.len() >= TRADE_BATCH_SIZE {
            self.flush_internal(false, sink, events, wake, generation);
        }
    }

    pub(crate) fn flush_due(
        &mut self,
        sink: ProviderEventSink,
        events: &CryptoEventSender,
        wake: &ProviderCoordinatorWake,
        generation: u64,
    ) {
        self.flush_internal(false, sink, events, wake, generation);
    }

    pub(crate) fn flush_now(
        &mut self,
        sink: ProviderEventSink,
        events: &CryptoEventSender,
        wake: &ProviderCoordinatorWake,
        generation: u64,
    ) {
        self.flush_internal(true, sink, events, wake, generation);
    }

    fn flush_internal(
        &mut self,
        force: bool,
        sink: ProviderEventSink,
        events: &CryptoEventSender,
        wake: &ProviderCoordinatorWake,
        generation: u64,
    ) {
        if wake.overflowed(events.provider, generation) {
            self.pending.clear();
            return;
        }
        while !self.pending.is_empty()
            && (force
                || self.pending.len() >= TRADE_BATCH_SIZE
                || self.last_flush.elapsed() >= TRADE_BATCH_FLUSH_INTERVAL)
        {
            let count = self.pending.len().min(TRADE_BATCH_SIZE);
            let batch: Vec<MarketTrade> = self.pending.drain(..count).collect();
            match events
                .events
                .try_send(sink.stamp(CryptoRealtimeEvent::Trades(generation, batch)))
            {
                Ok(()) => {
                    wake.notify();
                    self.last_flush = Instant::now();
                }
                Err(TrySendError::Full(fenced)) => {
                    if let CryptoRealtimeEvent::Trades(_, returned) = fenced.value {
                        for trade in returned.into_iter().rev() {
                            self.pending.push_front(trade);
                        }
                    }
                    break;
                }
                Err(TrySendError::Disconnected(_)) => {
                    self.pending.clear();
                    return;
                }
            }
        }
        if self.pending.len() > MAXIMUM_PENDING_TRADES {
            self.pending.clear();
            wake.report_overflow(events.provider, generation);
        }
    }
}

/// Bounded per-session candle queue that absorbs brief channel pressure and coalesces
/// repeated updates for the same `(symbol, interval, open_timestamp)` before falling back
/// to overflow recovery.
pub(crate) struct CryptoCandleBatcher<'a> {
    sink: ProviderEventSink,
    events: &'a CryptoEventSender,
    wake: &'a ProviderCoordinatorWake,
    generation: u64,
    pending: VecDeque<(String, String, MarketBar)>,
}

impl<'a> CryptoCandleBatcher<'a> {
    pub(crate) fn new(
        sink: ProviderEventSink,
        events: &'a CryptoEventSender,
        wake: &'a ProviderCoordinatorWake,
        generation: u64,
    ) -> Self {
        Self {
            sink,
            events,
            wake,
            generation,
            pending: VecDeque::with_capacity(64),
        }
    }

    pub(crate) fn clear(&mut self) {
        self.pending.clear();
    }

    pub(crate) fn retain_demand(&mut self, demand: &CryptoDemand) {
        self.pending.retain(|(symbol, interval, _)| {
            demand
                .candles
                .iter()
                .any(|c| c.instrument.provider_symbol == *symbol && c.interval == *interval)
        });
    }

    pub(crate) fn push(&mut self, candle: (String, String, MarketBar)) {
        if self.wake.overflowed(self.events.provider, self.generation) {
            self.pending.clear();
            return;
        }
        let (symbol, interval, bar) = candle;
        if let Some(existing) = self.pending.iter_mut().rev().find(|(s, iv, b)| {
            s == &symbol
                && iv == &interval
                && b.exchange_timestamp_unix_nanos == bar.exchange_timestamp_unix_nanos
        }) {
            existing.2 = bar;
        } else {
            self.pending.push_back((symbol, interval, bar));
        }
        self.flush();
    }

    pub(crate) fn flush(&mut self) {
        let (sink, events, wake, generation) = (self.sink, self.events, self.wake, self.generation);
        if wake.overflowed(events.provider, generation) {
            self.pending.clear();
            return;
        }
        while let Some((symbol, interval, bar)) = self.pending.pop_front() {
            match events
                .events
                .try_send(sink.stamp(CryptoRealtimeEvent::Candle(
                    generation, symbol, interval, bar,
                ))) {
                Ok(()) => wake.notify(),
                Err(TrySendError::Full(fenced)) => {
                    if let CryptoRealtimeEvent::Candle(_, symbol, interval, bar) = fenced.value {
                        self.pending.push_front((symbol, interval, bar));
                    }
                    break;
                }
                Err(TrySendError::Disconnected(_)) => {
                    self.pending.clear();
                    return;
                }
            }
        }
        if self.pending.len() > MAXIMUM_PENDING_CANDLES {
            self.pending.clear();
            wake.report_overflow(events.provider, generation);
        }
    }
}

/// Waits on an idle realtime worker's controls for the sink of its next session, keeping the
/// latest demand. A `Connect` the worker took while a session was running ends that session
/// and arrives here as `reconnect`: it starts the next session at once, because the
/// coordinator sends one `Connect` per session generation and never repeats it. Returns
/// `None` when the worker must exit.
pub(crate) fn next_session_sink(
    controls: &Receiver<CryptoRealtimeControl>,
    stop: &AtomicBool,
    demand: &mut CryptoDemand,
    reconnect: &mut Option<ProviderEventSink>,
) -> Option<ProviderEventSink> {
    loop {
        if stop.load(Ordering::Acquire) {
            return None;
        }
        if let Some(sink) = reconnect.take() {
            return Some(sink);
        }
        match controls.recv_timeout(IDLE_CONTROL_POLL) {
            Ok(CryptoRealtimeControl::Connect(sink)) => return Some(sink),
            Ok(CryptoRealtimeControl::Subscribe(next)) => *demand = next,
            Ok(CryptoRealtimeControl::Stop) | Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return None,
        }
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

/// One direct exchange connection. A replacement sink starts with empty batches
/// and a fresh sequence while retaining the worker's current demand.
pub(crate) struct DirectFeed<'a> {
    pub sink: ProviderEventSink,
    pub events: &'a CryptoEventSender,
    pub wake: &'a ProviderCoordinatorWake,
    pub stop: &'a Arc<AtomicBool>,
    pub generation: u64,
    pub seq: u64,
    pub trades: CryptoTradeBatcher,
    pub candles: CryptoCandleBatcher<'a>,
}

pub(crate) enum SocketStatus {
    Active,
    Idle,
    Failed,
}

pub(crate) trait DirectSockets {
    fn reconcile(&mut self, demand: &CryptoDemand, feed: &mut DirectFeed<'_>) -> SocketStatus;
    fn poll(&mut self, demand: &CryptoDemand, feed: &mut DirectFeed<'_>) -> SocketStatus;
    fn close(&mut self);
}

pub(crate) enum DirectExit {
    Terminate,
    Idle,
    Reconnect(ProviderEventSink),
    Failed,
}

impl<'a> DirectFeed<'a> {
    pub fn new(
        sink: ProviderEventSink,
        events: &'a CryptoEventSender,
        wake: &'a ProviderCoordinatorWake,
        stop: &'a Arc<AtomicBool>,
        generation: u64,
    ) -> Self {
        Self {
            sink,
            events,
            wake,
            stop,
            generation,
            seq: 0,
            trades: CryptoTradeBatcher::new(),
            candles: CryptoCandleBatcher::new(sink, events, wake, generation),
        }
    }

    fn lifecycle(&self, event: CryptoRealtimeEvent) -> bool {
        emit_lifecycle(self.sink, self.events, event, self.wake, self.stop)
    }

    pub fn emit(&self, event: CryptoRealtimeEvent) {
        emit_data(self.sink, self.events, event, self.wake);
    }

    pub fn drive(
        &mut self,
        controls: &Receiver<CryptoRealtimeControl>,
        demand: &mut CryptoDemand,
        mut sockets: impl DirectSockets,
    ) -> DirectExit {
        let exit = self.poll_session(controls, demand, &mut sockets);
        self.trades.clear();
        self.candles.clear();
        sockets.close();
        exit
    }

    fn poll_session(
        &mut self,
        controls: &Receiver<CryptoRealtimeControl>,
        demand: &mut CryptoDemand,
        sockets: &mut impl DirectSockets,
    ) -> DirectExit {
        let mut dirty = true;
        let mut connected = false;
        while !self.stop.load(Ordering::Acquire) {
            while let Ok(control) = controls.try_recv() {
                match control {
                    CryptoRealtimeControl::Connect(next) => return DirectExit::Reconnect(next),
                    CryptoRealtimeControl::Stop => return DirectExit::Idle,
                    CryptoRealtimeControl::Subscribe(next) => {
                        *demand = next;
                        dirty = true;
                    }
                }
            }
            if dirty {
                match sockets.reconcile(demand, self) {
                    SocketStatus::Failed => return DirectExit::Failed,
                    SocketStatus::Active if !connected => {
                        if !self.lifecycle(CryptoRealtimeEvent::Connected(self.generation)) {
                            return DirectExit::Terminate;
                        }
                        connected = true;
                    }
                    SocketStatus::Idle | SocketStatus::Active => {}
                }
                dirty = false;
            }
            let idle = match sockets.poll(demand, self) {
                SocketStatus::Failed => return DirectExit::Failed,
                SocketStatus::Active => false,
                SocketStatus::Idle => true,
            };
            self.trades
                .flush_due(self.sink, self.events, self.wake, self.generation);
            self.candles.flush();
            if idle {
                thread::sleep(Duration::from_millis(10));
            }
        }
        DirectExit::Terminate
    }
}

pub(crate) fn run_direct(
    controls: &Receiver<CryptoRealtimeControl>,
    events: &CryptoEventSender,
    stop: &Arc<AtomicBool>,
    ws_generation: &AtomicU64,
    wake: &ProviderCoordinatorWake,
    mut session: impl FnMut(&mut DirectFeed<'_>, &mut CryptoDemand) -> DirectExit,
) {
    let mut demand = CryptoDemand::default();
    let mut reconnect = None;
    while let Some(sink) = next_session_sink(controls, stop, &mut demand, &mut reconnect) {
        let generation = sink.epoch.get().get();
        ws_generation.store(generation, Ordering::Release);
        let mut feed = DirectFeed::new(sink, events, wake, stop, generation);
        if !feed.lifecycle(CryptoRealtimeEvent::Connecting(generation)) {
            return;
        }
        match session(&mut feed, &mut demand) {
            DirectExit::Terminate => return,
            DirectExit::Idle => {}
            DirectExit::Reconnect(next) => reconnect = Some(next),
            DirectExit::Failed => {
                if !feed.lifecycle(CryptoRealtimeEvent::Recovering(generation))
                    || !feed.lifecycle(CryptoRealtimeEvent::Disconnected(generation))
                {
                    return;
                }
            }
        }
    }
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
            epoch: aeris_market_runtime::engine::fence::EpochSequence::<ProviderTag>::default()
                .next(),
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

    struct RetiringSockets<'a>(&'a mut bool);

    impl DirectSockets for RetiringSockets<'_> {
        fn reconcile(&mut self, _: &CryptoDemand, _: &mut DirectFeed<'_>) -> SocketStatus {
            panic!("queued replacement must precede subscription")
        }

        fn poll(&mut self, _: &CryptoDemand, _: &mut DirectFeed<'_>) -> SocketStatus {
            panic!("retired sockets must never be polled")
        }

        fn close(&mut self) {
            *self.0 = true;
        }
    }

    #[test]
    fn direct_reconnect_retires_batches_before_next_session_and_keeps_demand() {
        let mut epochs =
            aeris_market_runtime::engine::fence::EpochSequence::<ProviderTag>::default();
        let first = ProviderEventSink {
            epoch: epochs.next(),
        };
        let next = ProviderEventSink {
            epoch: epochs.next(),
        };
        let (send, controls) = mpsc::sync_channel(2);
        send.try_send(CryptoRealtimeControl::Connect(first))
            .expect("first session");
        send.try_send(CryptoRealtimeControl::Connect(next))
            .expect("replacement");
        drop(send);
        let (tx, rx) = mpsc::sync_channel(4);
        let events = CryptoEventSender::new(tx, "binance");
        let stop = Arc::new(AtomicBool::new(false));
        let mut closed = false;
        let mut resumed = false;
        run_direct(
            &controls,
            &events,
            &stop,
            &AtomicU64::new(0),
            &ProviderCoordinatorWake::for_tests(),
            |feed, demand| {
                if feed.sink.epoch == first.epoch {
                    demand.trades.push(CryptoInstrumentDemand::default());
                    feed.seq = 42;
                    feed.trades.pending.push_back(make_test_trade(42));
                    let exit = feed.drive(&controls, demand, RetiringSockets(&mut closed));
                    assert!(feed.trades.is_empty());
                    return exit;
                }
                assert!(closed);
                assert_eq!(feed.sink.epoch, next.epoch);
                assert_eq!(feed.seq, 0);
                assert!(feed.trades.is_empty());
                assert_eq!(demand.trades.len(), 1);
                resumed = true;
                DirectExit::Terminate
            },
        );
        assert!(resumed);
        for sink in [first, next] {
            let event = rx.try_recv().expect("connecting");
            assert_eq!(event.epoch, sink.epoch);
            assert!(matches!(event.value, CryptoRealtimeEvent::Connecting(_)));
        }
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn a_reconnect_taken_mid_session_starts_the_next_session_without_another_connect() {
        let mut epochs =
            aeris_market_runtime::engine::fence::EpochSequence::<ProviderTag>::default();
        let first = ProviderEventSink {
            epoch: epochs.next(),
        };
        let recovered = ProviderEventSink {
            epoch: epochs.next(),
        };
        let (controls_tx, controls) = mpsc::sync_channel(REALTIME_CONTROL_CAPACITY);
        let stop = AtomicBool::new(false);
        let mut demand = CryptoDemand::default();
        let mut reconnect = None;

        controls_tx
            .send(CryptoRealtimeControl::Connect(first))
            .expect("control lane");
        let started = next_session_sink(&controls, &stop, &mut demand, &mut reconnect)
            .expect("first session");
        assert_eq!(started.epoch, first.epoch);

        // An overflow recovery: the coordinator sends one Connect while the session still runs,
        // the session loop takes it and ends, and nothing else arrives on the control lane.
        reconnect = Some(recovered);
        let resumed = next_session_sink(&controls, &stop, &mut demand, &mut reconnect)
            .expect("recovered session");
        assert_eq!(resumed.epoch, recovered.epoch);
        assert!(reconnect.is_none());

        // Demand received while idle is kept for the next session.
        let latest = CryptoDemand {
            trades: vec![CryptoInstrumentDemand::default()],
            ..CryptoDemand::default()
        };
        controls_tx
            .send(CryptoRealtimeControl::Subscribe(latest.clone()))
            .expect("control lane");
        controls_tx
            .send(CryptoRealtimeControl::Connect(first))
            .expect("control lane");
        next_session_sink(&controls, &stop, &mut demand, &mut reconnect).expect("next session");
        assert_eq!(demand, latest);

        // Stopping the worker wins over a pending reconnect.
        reconnect = Some(recovered);
        stop.store(true, Ordering::Release);
        assert!(next_session_sink(&controls, &stop, &mut demand, &mut reconnect).is_none());
    }

    #[test]
    fn a_lost_candle_is_reported_like_a_lost_trade() {
        let (sender, _received) = mpsc::sync_channel(1);
        let events = CryptoEventSender::new(sender, "bybit");
        let wake = ProviderCoordinatorWake::for_test_providers(["bybit"]);
        let sink = ProviderEventSink {
            epoch: aeris_market_runtime::engine::fence::EpochSequence::<ProviderTag>::default()
                .next(),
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

    type TradingTermsCase = (
        &'static str,
        &'static str,
        &'static str,
        &'static str,
        &'static str,
        u8,
        i64,
        bool,
        InstrumentClass,
    );

    fn trading_terms_cases() -> [TradingTermsCase; 5] {
        [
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
        ]
    }

    #[test]
    fn fixed_tick_crypto_providers_produce_valid_practice_trading_terms() {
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
        ) in trading_terms_cases()
        {
            let install = CryptoInstrument {
                instrument_id: instrument_id.to_string(),
                provider_symbol: provider_symbol.to_string(),
                display_symbol: display_symbol.to_string(),
                venue_id: venue_id.to_string(),
                quantity_decimals: qty_decimals,
                tick_size_fixed,
                is_spot,
                quote_asset: "USDT",
            }
            .install(provider, "public", 1, 1);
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

    fn make_test_trade(seq: u64) -> MarketTrade {
        MarketTrade {
            metadata: aeris_market_data::EventMetadata {
                provider_id: "crypto_agg".to_string(),
                instrument_id: "instrument:crypto_agg:BTCUSDT.P".to_string(),
                entitlement_id: "crypto-agg-public".to_string(),
                source_sequence: seq,
                session_generation: 3,
                timestamps: aeris_market_data::QualifiedTimestamp {
                    exchange_unix_nanos: Some(
                        1_000_000_000 + i64::try_from(seq).expect("fixture fits i64"),
                    ),
                    provider_unix_nanos: Some(
                        1_000_000_000 + i64::try_from(seq).expect("fixture fits i64"),
                    ),
                    received_unix_nanos: 1_000_000_000
                        + i64::try_from(seq).expect("fixture fits i64"),
                },
            },
            trade_id: format!("bin:{seq}"),
            price: 6_500_000_000_000,
            quantity: 10_000_000,
            aggressor: aeris_market_data::AggressorSide::Buy,
        }
    }

    #[test]
    fn trade_batcher_coalesces_batches_and_absorbs_transient_channel_full_in_order() {
        // Capacity 2: pushing 500 trades fills the channel after 2 batches (256 trades),
        // leaving 244 buffered inside the batcher WITHOUT triggering overflow.
        let (sender, received) = mpsc::sync_channel(2);
        let events = CryptoEventSender::new(sender, "crypto_agg");
        let wake = ProviderCoordinatorWake::for_test_providers(["crypto_agg"]);
        let sink = ProviderEventSink {
            epoch: aeris_market_runtime::engine::fence::EpochSequence::<ProviderTag>::default()
                .next(),
        };
        let mut batcher = CryptoTradeBatcher::new();
        for seq in 1..=500_u64 {
            batcher.push(make_test_trade(seq), sink, &events, &wake, 3);
        }
        assert!(
            !wake.overflowed("crypto_agg", 3),
            "transient TrySendError::Full must be absorbed by the bounded batcher"
        );

        let mut drained = Vec::new();
        // Drain initial 2 batches (2 * 128 = 256 trades), then flush the rest in order.
        for _ in 0..2 {
            let msg = received.try_recv().expect("queued batch").value;
            let CryptoRealtimeEvent::Trades(generation, trades) = msg else {
                panic!("expected Trades batch");
            };
            assert_eq!(generation, 3);
            assert_eq!(trades.len(), TRADE_BATCH_SIZE);
            drained.extend(trades.into_iter().map(|t| t.metadata.source_sequence));
        }
        assert_eq!(drained.len(), TRADE_BATCH_SIZE * 2);

        // Now flush the remaining 244 trades across subsequent drains.
        while !batcher.is_empty() {
            batcher.flush_now(sink, &events, &wake, 3);
            while let Ok(fenced) = received.try_recv() {
                let CryptoRealtimeEvent::Trades(_, trades) = fenced.value else {
                    panic!("expected Trades batch");
                };
                assert!(trades.len() <= TRADE_BATCH_SIZE);
                drained.extend(trades.into_iter().map(|t| t.metadata.source_sequence));
            }
        }
        assert!(!wake.overflowed("crypto_agg", 3));
        assert_eq!(drained, (1..=500_u64).collect::<Vec<_>>());
    }

    #[test]
    fn trade_batcher_reports_overflow_only_when_pending_bound_is_exceeded() {
        let (sender, _received) = mpsc::sync_channel(1);
        let events = CryptoEventSender::new(sender, "crypto_agg");
        let wake = ProviderCoordinatorWake::for_test_providers(["crypto_agg"]);
        let sink = ProviderEventSink {
            epoch: aeris_market_runtime::engine::fence::EpochSequence::<ProviderTag>::default()
                .next(),
        };
        let mut batcher = CryptoTradeBatcher::new();
        // Fill the 1-slot channel with the first batch of 128 trades.
        for seq in 1..=u64::try_from(TRADE_BATCH_SIZE).expect("fixture fits u64") {
            batcher.push(make_test_trade(seq), sink, &events, &wake, 3);
        }
        // Up to MAXIMUM_PENDING_TRADES buffered without overflow.
        for seq in 1..=u64::try_from(MAXIMUM_PENDING_TRADES).expect("fixture fits u64") {
            batcher.push(make_test_trade(1_000 + seq), sink, &events, &wake, 3);
        }
        assert!(!wake.overflowed("crypto_agg", 3));
        // One trade past the bound triggers explicit overflow recovery.
        batcher.push(make_test_trade(999_999), sink, &events, &wake, 3);
        assert!(wake.overflowed("crypto_agg", 3));
        assert!(batcher.is_empty());
    }

    #[test]
    fn catalog_rejections_preserve_command_identity_and_retry_initial_load() {
        let (tx, controls) = mpsc::sync_channel(2);
        tx.send(CryptoCatalogControl::Search(SearchProviderInstruments {
            consumer_id: 11,
            search_generation: 17,
            ..Default::default()
        }))
        .expect("search");
        tx.send(CryptoCatalogControl::Select(SelectProviderInstrument {
            consumer_id: 12,
            selection_generation: 18,
            ..Default::default()
        }))
        .expect("selection");
        drop(tx);
        let (sender, events) = mpsc::sync_channel(2);
        let attempts = std::cell::Cell::new(0);
        CatalogWorker {
            controls: &controls,
            events: &CatalogPublisher::new(sender, "binance", ProviderCoordinatorWake::for_tests()),
            ws_generation: &AtomicU64::new(1),
            stop: &Arc::new(AtomicBool::new(false)),
            provider: "binance",
        }
        .run(
            |refresh| {
                assert!(!refresh);
                attempts.set(attempts.get() + 1);
                if attempts.get() == 1 {
                    Err(CryptoError::Transport("offline".into()))
                } else {
                    Ok(Arc::new(()))
                }
            },
            |(), _, _| panic!("failed load must reject search"),
            |(), _, generation| {
                assert_eq!(generation, 1);
                None
            },
        );
        assert_eq!(attempts.get(), 2);
        assert_catalog_rejection(
            &events,
            11,
            17,
            ProviderCatalogRejectionReason::SearchRejected,
            false,
        );
        assert_catalog_rejection(
            &events,
            12,
            18,
            ProviderCatalogRejectionReason::InstrumentUnavailable,
            true,
        );
    }

    #[track_caller]
    fn assert_catalog_rejection(
        events: &Receiver<CryptoCatalogEvent>,
        consumer: u64,
        generation: u64,
        reason: ProviderCatalogRejectionReason,
        is_selection: bool,
    ) {
        let CryptoCatalogEvent::Rejected {
            rejection,
            selection,
        } = events.try_recv().expect("rejection")
        else {
            panic!("expected catalog rejection");
        };
        assert_eq!(rejection.provider, "binance");
        assert_eq!(rejection.consumer_id, consumer);
        assert_eq!(rejection.command_generation, generation);
        assert_eq!(rejection.reason, reason);
        assert_eq!(selection, is_selection);
    }

    #[test]
    fn failed_catalog_refresh_keeps_last_good_snapshot_and_schedules_retry() {
        let (_, controls) = mpsc::sync_channel(1);
        let (sender, events) = mpsc::sync_channel(1);
        let worker = CatalogWorker {
            controls: &controls,
            events: &CatalogPublisher::new(sender, "binance", ProviderCoordinatorWake::for_tests()),
            ws_generation: &AtomicU64::new(1),
            stop: &Arc::new(AtomicBool::new(false)),
            provider: "binance",
        };
        let mut catalog = Some(Arc::new(42));
        let before = Instant::now();
        let mut deadline = before;
        assert!(!worker.refresh(&mut catalog, &mut deadline, &|refresh| {
            assert!(refresh);
            Err(CryptoError::Transport("offline".into()))
        }));
        assert_eq!(catalog.as_deref(), Some(&42));
        assert!(deadline >= before + CATALOG_REFRESH_INTERVAL);
        assert!(
            matches!(events.try_recv(),Ok(CryptoCatalogEvent::RefreshFailed {detail}) if detail.contains("offline"))
        );
    }

    #[test]
    fn candle_batcher_coalesces_same_bar_under_backpressure_without_overflow() {
        let (sender, received) = mpsc::sync_channel(1);
        let events = CryptoEventSender::new(sender, "crypto_agg");
        let wake = ProviderCoordinatorWake::for_test_providers(["crypto_agg"]);
        let sink = ProviderEventSink {
            epoch: aeris_market_runtime::engine::fence::EpochSequence::<ProviderTag>::default()
                .next(),
        };
        // Occupy the single channel slot so subsequent pushes buffer inside the candle batcher.
        emit_data(
            sink,
            &events,
            CryptoRealtimeEvent::Heartbeat(9, None),
            &wake,
        );
        let mut batcher = CryptoCandleBatcher::new(sink, &events, &wake, 9);
        for close in 100..=1_000_i64 {
            let bar = MarketBar {
                source_sequence: 1,
                exchange_timestamp_seconds: 60,
                exchange_timestamp_unix_nanos: 60_000_000_000,
                open: 100,
                high: close,
                low: 100,
                close,
                volume: close - 99,
            };
            batcher.push(("BTC-USDT-PERP".to_string(), "1m".to_string(), bar));
        }
        assert!(
            !wake.overflowed("crypto_agg", 9),
            "900 updates to the same forming bar must coalesce to 1 pending slot"
        );
        // Drain heartbeat, flush candle batcher, and verify the latest coalesced bar arrives.
        let _ = received.try_recv().expect("heartbeat");
        batcher.flush();
        let msg = received.try_recv().expect("coalesced candle").value;
        match msg {
            CryptoRealtimeEvent::Candle(generation, sym, iv, bar) => {
                assert_eq!(generation, 9);
                assert_eq!(sym, "BTC-USDT-PERP");
                assert_eq!(iv, "1m");
                assert_eq!(bar.close, 1_000);
                assert_eq!(bar.high, 1_000);
            }
            _ => panic!("expected Candle event"),
        }
        assert!(received.try_recv().is_err());
    }
}
