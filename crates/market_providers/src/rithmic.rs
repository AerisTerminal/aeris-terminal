//! Rithmic market-provider runtime registration, session binding, history
//! fetcher, and catalog dispatcher.

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender},
    },
    thread,
};

use aeris_market_data::BarPeriod;
use aeris_market_runtime::engine::{
    MarketStream, ProviderCapabilities as EngineProviderCapabilities, StreamRequirements,
    fence::{Epoch, ProviderTag},
};
use aeris_market_runtime::{
    BrokerVenueRunner, ProviderAttribution, ProviderCatalogSymbol, ProviderConnectionKind,
    ProviderDailyBarCadence, ProviderFeedLevel, ProviderPresentationDescriptor,
    plugin::{
        ActiveWorkerGuard, AlertDemandUpdate, COMMAND_CAPACITY, CalendarBarStamp, CandleAdmission,
        CandleDemandPolicy, CatalogPublisher, CatalogSessionBinding, ConcurrencyLimits,
        DemandFlushPolicy, DepthCapabilities, HistoryRequest, HistorySnapshot, HistorySource,
        LiveModel, ProviderCapabilities, ProviderCatalogChannels, ProviderCatalogCommand,
        ProviderCatalogEvent, ProviderDemand, ProviderDescriptor, ProviderEvent, ProviderEventKind,
        ProviderEventSink, ProviderHistoryCapabilities, ProviderRealtimeChannels,
        ProviderRecoveryPolicy, ProviderRuntimeRecord, ProviderRuntimeSpec, ProviderSession,
        ProviderSessionError, ProviderStartHandle, QuoteCapability, REALTIME_CAPACITY,
        ReconnectPolicy, TradeDemandPolicy, history_instrument_from_install, try_control,
        try_send_catalog_control,
    },
};
pub(crate) use aeris_rithmic_protocol_adapter::{
    RITHMIC_LOGIN_SCHEMA, RITHMIC_TEST_MARKET_DATA_ACCOUNT_ID, RithmicLogin,
};
pub use aeris_rithmic_protocol_adapter::{RithmicLoginSummary, RithmicServer};

use crate::rithmic_realtime::{
    RithmicCatalogControl, RithmicCatalogEvent, RithmicInstrumentDemand, RithmicLoginRevision,
    RithmicRealtimeControl, RithmicRealtimeDemand, RithmicRealtimeEvent,
};

const RITHMIC_REALTIME_CONTROL_CAPACITY: usize = 2;

pub(crate) const RITHMIC_PRESENTATION: ProviderPresentationDescriptor =
    ProviderPresentationDescriptor {
        id: "rithmic",
        display_name: "Rithmic",
        chart_interval_labels: &[
            "1s", "5s", "10s", "15s", "30s", "45s", "1m", "2m", "3m", "5m", "10m", "15m", "30m",
            "45m", "1h", "2h", "3h", "4h", "6h", "8h", "12h", "1D", "2D", "3D", "5D", "1W", "2W",
            "1M", "3M", "6M", "12M",
        ],
        daily_bars: ProviderDailyBarCadence::TradingSession,
        search_hint: "Search Rithmic symbols",
        logo_key: "rithmic",
        broker_venue_id: Some(aeris_trading::venue::BROKER_VENUE_ID),
        attribution: Some(ProviderAttribution {
            market_data_logo_key: "rithmic",
            market_data_label: "Market Data by Rithmic",
            powered_by_mark_key: "powered_by_omne",
            notices: &[
                "The R | Protocol API™ software is Copyright © {year} by Rithmic, LLC. All rights reserved.",
                "Trading Platform by Rithmic™ is a trademark of Rithmic, LLC. All rights reserved.",
                "The OMNE™ software is Copyright © {year} by Omnesys, LLC and Omnesys Technologies, Inc. All rights reserved.",
            ],
            powered_by_notice: "is a trademark of Omnesys, LLC and Omnesys Technologies, Inc. All rights reserved.",
        }),
        catalog_symbol: ProviderCatalogSymbol::ProviderSymbol,
        selection_entitlement_id: RITHMIC_TEST_MARKET_DATA_ACCOUNT_ID,
        catalog_refresh_on_startup: false,
        ready_label_suffix: "",
        // Rithmic streams depth by order, not only aggregated price levels.
        feed_level: ProviderFeedLevel::OrderLevels,
        search_categories_available: false,
        market_screen_available: false,
        market_scan_available: false,
        trades_available: true,
        connection_kind: ProviderConnectionKind::Credentials,
    };

pub(crate) const RITHMIC_DESCRIPTOR: ProviderDescriptor = ProviderDescriptor {
    id: "rithmic",
    presentation: &RITHMIC_PRESENTATION,
    login_schema: Some(&RITHMIC_LOGIN_SCHEMA),
    capabilities: ProviderCapabilities {
        account_id: RITHMIC_TEST_MARKET_DATA_ACCOUNT_ID,
        engine: EngineProviderCapabilities {
            historical_bars: true,
            realtime_bars: true,
            streams: StreamRequirements::BARS
                .with(MarketStream::Trades)
                .with(MarketStream::Quotes)
                .with(MarketStream::Depth)
                .with(MarketStream::OrderLevels),
        },
        always_open: false,
        concurrency: ConcurrencyLimits {
            maximum_sessions: 1,
        },
        depth: Some(DepthCapabilities),
        quotes: Some(QuoteCapability::DedicatedTopOfBook),
        reconnect: ReconnectPolicy::rithmic_recovery(),
        history: ProviderHistoryCapabilities {
            worker: "aeris-rithmic-history",
            supported_period: rithmic_supported_period,
        },
        recovery_policy: ProviderRecoveryPolicy::CoordinatorReissuesDemand,
        alert_demand_update: AlertDemandUpdate::Immediate,
        live_model: LiveModel::TradeBuilt,
        calendar_bar_stamp: CalendarBarStamp::SessionOpen,
        overflow_recovery_detail: "Local market event queue overflow; repairing continuity",
        candle_admission: CandleAdmission::CurrentGeneration,
        candle_correction_detail: "Provider candle correction requires covering history",
        candle_wire_interval: None,
        candle_demand_policy: CandleDemandPolicy::SessionManaged,
        trade_demand_policy: TradeDemandPolicy::Immediate,
        instrument_missing_detail: "Rithmic instrument is not installed",
        catalog_session_binding: CatalogSessionBinding::ResolvingSession,
        maximum_order_level_instruments: 8,
        recovers_silence: true,
    },
    demand_flush: DemandFlushPolicy::Pending,
};

pub(crate) struct LiveRithmicHistory {
    client: aeris_rithmic_protocol_adapter::history_fetch::RithmicHistoryClient,
}

impl LiveRithmicHistory {
    pub(crate) const fn with_prewarm_signal(
        login: RithmicLoginRevision,
        history_prewarm: Arc<AtomicBool>,
    ) -> Self {
        Self {
            client: aeris_rithmic_protocol_adapter::history_fetch::RithmicHistoryClient::with_prewarm_signal(
                login,
                history_prewarm,
            ),
        }
    }
}

impl HistorySource for LiveRithmicHistory {
    fn fetch(&mut self, request: &HistoryRequest) -> Result<HistorySnapshot, String> {
        let installed = request
            .instrument
            .as_ref()
            .ok_or_else(|| "Provider instrument is not installed".to_string())?;
        let instrument = history_instrument_from_install(installed);
        self.client.fetch(
            &request.series,
            request.provider_generation.0.get(),
            &instrument,
            request.req_window(),
            &request.stop,
        )
    }

    fn cached_snapshot(&mut self, request: &HistoryRequest) -> Option<HistorySnapshot> {
        let installed = request.instrument.as_ref()?;
        let instrument = history_instrument_from_install(installed);
        self.client.cached_snapshot(
            &request.series,
            request.provider_generation.0.get(),
            &instrument,
            request.req_window(),
        )
    }

    fn fetch_historical_trades_chunked(
        &mut self,
        series: &aeris_market_data::BarSeriesKey,
        provider_generation: u64,
        instrument: &aeris_contracts::InstallProviderInstrument,
        stop: &Arc<AtomicBool>,
        on_chunk: &mut dyn FnMut(Vec<aeris_market_data::MarketTrade>) -> bool,
    ) {
        let history_instrument = history_instrument_from_install(instrument);
        self.client.fetch_historical_trades_chunked(
            series,
            provider_generation,
            &history_instrument,
            stop,
            on_chunk,
        );
    }

    fn fetch_historical_trades(
        &mut self,
        series: &aeris_market_data::BarSeriesKey,
        provider_generation: u64,
        installed: &aeris_contracts::InstallProviderInstrument,
        stop: &std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> Vec<aeris_market_data::MarketTrade> {
        let instrument = history_instrument_from_install(installed);
        self.client
            .fetch_historical_trades(series, provider_generation, &instrument, stop)
    }

    fn on_idle(&mut self) {
        self.client.on_idle();
    }
}

pub(crate) fn rithmic_wire(demand: &ProviderDemand) -> Result<RithmicRealtimeDemand, String> {
    if demand.missing_series_catalog {
        return Err("Rithmic instrument is not installed".to_string());
    }
    Ok(RithmicRealtimeDemand {
        instruments: demand
            .instruments
            .iter()
            .filter_map(|requested| {
                let mut streams = StreamRequirements::NONE;
                if requested.streams.contains(MarketStream::Bars)
                    || requested.streams.contains(MarketStream::Depth)
                {
                    streams = streams.with(MarketStream::Trades);
                }
                for stream in [
                    MarketStream::Trades,
                    MarketStream::Quotes,
                    MarketStream::Depth,
                ] {
                    if requested.streams.contains(stream) {
                        streams = streams.with(stream);
                    }
                }
                let order_levels = requested.order_levels;
                (!streams.is_empty() || order_levels).then(|| RithmicInstrumentDemand {
                    instrument: requested.instrument.clone(),
                    streams,
                    order_levels,
                })
            })
            .collect(),
    })
}

#[derive(Clone, Default)]
pub(crate) struct RithmicWorkerWake(Arc<Mutex<Option<thread::Thread>>>);

impl RithmicWorkerWake {
    pub(crate) fn bind(&self, worker: thread::Thread) {
        *self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(worker);
    }

    pub(crate) fn notify(&self) {
        if let Some(worker) = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
        {
            worker.unpark();
        }
    }
}

pub(crate) struct RithmicControlSender<T> {
    sender: SyncSender<T>,
    wake: RithmicWorkerWake,
}

impl<T> Clone for RithmicControlSender<T> {
    fn clone(&self) -> Self {
        Self {
            sender: self.sender.clone(),
            wake: self.wake.clone(),
        }
    }
}

impl<T> RithmicControlSender<T> {
    pub(crate) fn new(sender: SyncSender<T>, wake: RithmicWorkerWake) -> Self {
        Self { sender, wake }
    }
}

impl<T> Drop for RithmicControlSender<T> {
    fn drop(&mut self) {
        self.wake.notify();
    }
}

struct RithmicCatalogChannel {
    controls: RithmicControlSender<RithmicCatalogControl>,
    events: Receiver<RithmicCatalogEvent>,
}

impl aeris_market_runtime::plugin::ProviderCatalogChannel for RithmicCatalogChannel {
    fn try_recv(&self) -> Option<ProviderCatalogEvent> {
        self.events.try_recv().ok().map(Into::into)
    }

    fn send(&self, provider_id: &str, command: ProviderCatalogCommand) -> Result<(), String> {
        dispatch_catalog(&self.controls, provider_id, command)
    }
}

pub(crate) struct RithmicSession {
    pub(crate) controls: RithmicControlSender<RithmicRealtimeControl>,
    pub(crate) history: SyncSender<HistoryRequest>,
    pub(crate) binding: Arc<Mutex<RithmicBinding>>,
}

#[derive(Default)]
pub(crate) struct RithmicBinding {
    pub(crate) sink: Option<ProviderEventSink>,
    pub(crate) wire_generation: Option<u64>,
    pub(crate) pending: Option<RithmicRealtimeEvent>,
}

impl ProviderSession for RithmicSession {
    fn adapter_retries_transport(&self) -> bool {
        true
    }

    fn adapter_labels_sessions(&self) -> bool {
        true
    }

    fn connect(
        &self,
        epoch: Epoch<ProviderTag>,
        sink: ProviderEventSink,
    ) -> Result<bool, ProviderSessionError> {
        debug_assert_eq!(epoch, sink.epoch);
        self.binding
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .sink = Some(sink);
        Ok(true)
    }

    fn rebind(
        &self,
        epoch: Epoch<ProviderTag>,
        sink: ProviderEventSink,
    ) -> Result<bool, ProviderSessionError> {
        debug_assert_eq!(epoch, sink.epoch);
        let mut binding = self
            .binding
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        binding.sink = Some(sink);
        binding.wire_generation = binding
            .pending
            .as_ref()
            .map(RithmicRealtimeEvent::generation);
        Ok(true)
    }

    fn apply_demand(&self, demand: &ProviderDemand) -> Result<bool, ProviderSessionError> {
        let wire = rithmic_wire(demand).map_err(|_| ProviderSessionError::InvalidDemand)?;
        let sent = try_control(
            &self.controls.sender,
            RithmicRealtimeControl::Subscribe(wire),
        );
        if matches!(sent, Ok(true)) {
            self.controls.wake.notify();
        }
        sent
    }

    fn request_history(&self, request: HistoryRequest) -> Result<bool, ProviderSessionError> {
        try_control(&self.history, request)
    }

    fn release_idle(&self) -> Result<bool, ProviderSessionError> {
        let sent = try_control(&self.controls.sender, RithmicRealtimeControl::Stop);
        if matches!(sent, Ok(true)) {
            self.controls.wake.notify();
        }
        sent
    }

    fn shutdown(&self) {
        let _ = self.release_idle();
    }
}

impl RithmicBinding {
    pub(crate) fn take(
        &mut self,
        events: &Receiver<RithmicRealtimeEvent>,
    ) -> Option<ProviderEvent> {
        let sink = self.sink?;
        let event = match self.pending.take() {
            Some(event) => event,
            None => events.try_recv().ok()?,
        };
        let wire_generation = event.generation();
        match self.wire_generation {
            Some(current) if wire_generation < current => None,
            Some(current) if wire_generation > current => {
                self.pending = Some(event);
                Some(ProviderEvent::bound(
                    RITHMIC_DESCRIPTOR.id,
                    sink.epoch,
                    wire_generation,
                    ProviderEventKind::TransportReplaced,
                ))
            }
            _ => {
                self.wire_generation = Some(wire_generation);
                let wire = crate::rithmic_realtime::into_wire_provider_event(event);
                Some(ProviderEvent::bound(
                    wire.provider,
                    sink.epoch,
                    wire_generation,
                    wire.kind,
                ))
            }
        }
    }
}

pub(crate) fn realtime_channels(
    controls: RithmicControlSender<RithmicRealtimeControl>,
    events: Receiver<RithmicRealtimeEvent>,
    binding: Arc<Mutex<RithmicBinding>>,
) -> ProviderRealtimeChannels {
    let session_binding = Arc::clone(&binding);
    ProviderRealtimeChannels::new(
        move |history| {
            Box::new(RithmicSession {
                controls: controls.clone(),
                history: history.clone(),
                binding: Arc::clone(&session_binding),
            })
        },
        move || {
            binding
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take(&events)
        },
    )
}

pub(crate) fn dispatch_catalog(
    controls: &RithmicControlSender<RithmicCatalogControl>,
    provider: &str,
    command: ProviderCatalogCommand,
) -> Result<(), String> {
    let control = match command {
        ProviderCatalogCommand::Search(value) => RithmicCatalogControl::Search(value),
        ProviderCatalogCommand::Select(value) => RithmicCatalogControl::Select(value),
        ProviderCatalogCommand::Screen(_) => {
            return Err(format!("{provider} does not provide a market screen"));
        }
        ProviderCatalogCommand::Scan(_) => {
            return Err(format!("{provider} does not provide a market scan"));
        }
    };
    let result = try_send_catalog_control(&controls.sender, control, provider);
    if result.is_ok() {
        controls.wake.notify();
    }
    result
}

impl From<RithmicCatalogEvent> for ProviderCatalogEvent {
    fn from(event: RithmicCatalogEvent) -> Self {
        match event {
            RithmicCatalogEvent::SearchCompleted(result) => Self::SearchCompleted(result),
            RithmicCatalogEvent::SelectionResolved {
                consumer_id,
                command_generation,
                instrument,
            } => Self::SelectionResolved {
                consumer_id,
                command_generation,
                instrument,
            },
            RithmicCatalogEvent::Rejected {
                rejection,
                selection,
            } => Self::Rejected {
                rejection,
                selection,
            },
        }
    }
}

pub(crate) fn provider_spec(
    history: Box<dyn HistorySource>,
    realtime_enabled: bool,
    login: RithmicLoginRevision,
    history_prewarm: Arc<AtomicBool>,
) -> ProviderRuntimeSpec {
    ProviderRuntimeSpec::new(
        RITHMIC_DESCRIPTOR,
        Some(history),
        realtime_enabled,
        Box::new(move |spec, handle| {
            start_rithmic_runtime(spec, handle, login, Arc::clone(&history_prewarm))
        }),
    )
}

fn rithmic_supported_period(period: BarPeriod) -> Result<(), String> {
    aeris_rithmic_protocol_adapter::history_fetch::chart_interval(period).map(|_| ())
}

fn start_rithmic_runtime(
    spec: ProviderRuntimeSpec,
    handle: &ProviderStartHandle<'_>,
    login: RithmicLoginRevision,
    history_prewarm: Arc<AtomicBool>,
) -> Result<ProviderRuntimeRecord, String> {
    let enabled = spec.realtime_enabled;
    let descriptor = spec.descriptor;
    let reconnect_delay = enabled
        .then(|| handle.configured_reconnect_delay(descriptor.id))
        .transpose()?;
    let mut started = handle.start_history_runtime(spec)?;
    let wake = handle.wake();
    let (catalog_events_tx, catalog_events) = mpsc::sync_channel(COMMAND_CAPACITY);
    let catalog_events_tx = CatalogPublisher::new(catalog_events_tx, descriptor.id, wake.clone());
    let (catalog_controls_tx, catalog_controls_rx) = mpsc::sync_channel(COMMAND_CAPACITY);
    let (realtime_events_tx, realtime_events) = mpsc::sync_channel(REALTIME_CAPACITY);
    let binding = Arc::new(Mutex::new(RithmicBinding::default()));
    let (realtime_controls_tx, realtime_controls_rx) =
        mpsc::sync_channel(RITHMIC_REALTIME_CONTROL_CAPACITY);
    let worker_wake = RithmicWorkerWake::default();
    let catalog_controls = RithmicControlSender::new(catalog_controls_tx, worker_wake.clone());
    let realtime_controls = RithmicControlSender::new(realtime_controls_tx, worker_wake.clone());
    if let Some(reconnect_delay) = reconnect_delay
        && let Err(error) = spawn_rithmic_worker(
            &mut started,
            handle,
            RithmicWorkerInputs {
                catalog_controls_rx,
                catalog_events_tx,
                realtime_controls_rx,
                realtime_events_tx,
                wake,
                reconnect_delay,
                login,
                history_prewarm,
                worker_wake,
            },
        )
    {
        started.cancel_and_join();
        return Err(error);
    }
    Ok(ProviderRuntimeRecord {
        descriptor,
        history: started.history,
        cancellation: started.cancellation,
        lifecycle: started.lifecycle,
        // A history-only runtime has no realtime receiver. Do not
        // register its intentionally closed control channel as a session.
        realtime: enabled.then(|| realtime_channels(realtime_controls, realtime_events, binding)),
        display_depth: None,
        catalog: catalog_channels(enabled, catalog_controls, catalog_events),
        workers: started.workers,
    })
}

struct RithmicWorkerInputs {
    catalog_controls_rx: Receiver<RithmicCatalogControl>,
    catalog_events_tx: CatalogPublisher<RithmicCatalogEvent>,
    realtime_controls_rx: Receiver<RithmicRealtimeControl>,
    realtime_events_tx: SyncSender<RithmicRealtimeEvent>,
    wake: aeris_market_runtime::plugin::ProviderCoordinatorWake,
    reconnect_delay: std::time::Duration,
    login: RithmicLoginRevision,
    history_prewarm: Arc<AtomicBool>,
    worker_wake: RithmicWorkerWake,
}

#[cfg(target_family = "wasm")]
fn spawn_rithmic_worker(
    started: &mut aeris_market_runtime::plugin::StartedProviderRuntime,
    _handle: &ProviderStartHandle<'_>,
    inputs: RithmicWorkerInputs,
) -> crate::ProviderOpResult {
    let worker_cancellation = Arc::clone(&started.cancellation);
    let catalog_controls_rx = inputs.catalog_controls_rx;
    let realtime_controls_rx = inputs.realtime_controls_rx;
    wasm_bindgen_futures::spawn_local(async move {
        while !worker_cancellation.load(Ordering::Acquire) {
            while catalog_controls_rx.try_recv().is_ok() {}
            while realtime_controls_rx.try_recv().is_ok() {}
            aeris_platform_runtime::sleep_ms(100).await;
        }
    });
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
fn spawn_rithmic_worker(
    started: &mut aeris_market_runtime::plugin::StartedProviderRuntime,
    handle: &ProviderStartHandle<'_>,
    inputs: RithmicWorkerInputs,
) -> crate::ProviderOpResult {
    let worker_cancellation = Arc::clone(&started.cancellation);
    let worker_lifecycle = Arc::clone(&started.lifecycle);
    let worker_activity = handle.active_workers();
    let provider = thread::Builder::new()
        .name(crate::rithmic_realtime::WORKER_NAME.to_string())
        .spawn(move || {
            inputs.worker_wake.bind(thread::current());
            let _activity =
                ActiveWorkerGuard::register(crate::rithmic_realtime::WORKER_NAME, worker_activity);
            crate::rithmic_realtime::run(crate::rithmic_realtime::ProviderChannels {
                catalog_controls: &inputs.catalog_controls_rx,
                catalog_publications: &inputs.catalog_events_tx,
                realtime_controls: &inputs.realtime_controls_rx,
                realtime_publications: &inputs.realtime_events_tx,
                coordinator_wake: &inputs.wake,
                reconnect_delay: inputs.reconnect_delay,
                login: &inputs.login,
                history_prewarm: &inputs.history_prewarm,
            });
            if !worker_cancellation.load(Ordering::Acquire) {
                worker_lifecycle.mark_terminal_failure("Provider runtime stopped unexpectedly");
            }
        })
        .map_err(|error| error.to_string())?;
    started.workers.push(provider);
    Ok(())
}

fn catalog_channels(
    enabled: bool,
    controls: RithmicControlSender<RithmicCatalogControl>,
    events: Receiver<RithmicCatalogEvent>,
) -> ProviderCatalogChannels {
    ProviderCatalogChannels {
        enabled,
        channels: Box::new(RithmicCatalogChannel { controls, events }),
    }
}

pub(crate) fn default_broker_venue_runner(revision: RithmicLoginRevision) -> BrokerVenueRunner {
    Arc::new(move |link, shutdown| {
        aeris_rithmic_protocol_adapter::venue::run(link, &shutdown, &revision);
    })
}
