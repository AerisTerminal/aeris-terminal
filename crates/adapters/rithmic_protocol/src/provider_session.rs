use crate::network::ConnectionAbort;
use crate::{
    AuthenticationState, CollectedSymbols, CollectionProgress, CollectorError,
    DecodedCatalogMessage, DecodedControlMessage, DecodedMarketMessage,
    DepthByOrderEndEvent as DecodedDepthByOrderEndEvent, DepthByOrderMutation,
    DepthByOrderMutationKind, DepthByOrderSide, DepthByOrderSnapshotLevel,
    DepthByOrderSnapshotMessage, DepthByOrderSnapshotOutcome, DepthByOrderSnapshotRejection,
    InstrumentDescriptor, InstrumentReference, InstrumentReferenceRequest, MarketDataSubscription,
    MarketIdentity, ProductCodeCollector, ProductCodeResult, ProviderEnvironment,
    ProviderInvalidationReason, ProviderSessionDriver, ProviderSessionEvent, ProviderTimestamp,
    QuoteLevel, QuoteSideUpdate, RetryDisposition, RithmicApplication, RithmicCredentialBytes,
    RithmicCredentials, RithmicSession, RithmicSessionError, RithmicSessionLimits,
    RithmicSessionMessage, RithmicTickerConnection, SessionGeneration, SourceTimestamp,
    SubscriptionAction, SymbolSearchCollector, SymbolSearchResult, TradeAggressor,
};
#[cfg(test)]
use crate::{
    ConnectTrigger, InstrumentType, NetworkEvent, RecoveryReason, RithmicProviderRuntime,
    RithmicProviderRuntimeState, SearchPattern,
};
use aeris_market_data::{
    AggressorSide, BookSide, DepthLevel, DepthSnapshot, EventMetadata, MarketEvent, MarketTrade,
    OrderLevelChange, OrderLevelEvent, QualifiedTimestamp, RestingOrder, TopOfBookQuote,
};
use aeris_observability::diagnostic;
#[cfg(test)]
use aeris_platform_runtime::{CredentialVault, PowerEvent};
use std::{
    collections::{BTreeMap, VecDeque},
    fmt,
    mem::size_of,
    num::NonZeroUsize,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, RecvTimeoutError, SyncSender, TryRecvError, sync_channel},
    },
    thread::{self, JoinHandle},
    time::Duration,
};
use web_time::{Instant, SystemTime, UNIX_EPOCH};

const PROVIDER_ID: &str = "rithmic";
const SYSTEM_ID: &str = "RITHMIC_TEST";
const ENVIRONMENT: &str = "Test";
/// Native credential-vault service for the `Aeris` terminal.
pub const RITHMIC_VAULT_SERVICE: &str = "com.aeris.terminal";
/// Non-secret vault key for the saved Rithmic login: server, system, user and password.
pub const RITHMIC_LOGIN_VAULT_KEY: &str = "provider-rithmic-login-v2";
const MAXIMUM_INSTRUMENTS: usize = 128;
/// Largest result bound one direct-session symbol search accepts.
pub const MAXIMUM_RITHMIC_SEARCH_RESULTS: usize = MAXIMUM_INSTRUMENTS;
/// Completed searches one session retains for later selections. One login
/// serves every catalog consumer, so a selection may name a search that other
/// consumers' searches have since followed.
pub const MAXIMUM_RITHMIC_RETAINED_SEARCHES: usize = 8;
const MAXIMUM_IDENTITY_BYTES: usize = 256;
const SESSION_COMMAND_CAPACITY: usize = 8;
const SESSION_COMMAND_BATCH: usize = 4;
/// Maximum time a quiet provider socket may defer a newly queued read-only
/// market command. This is deliberately much smaller than a UI frame so warm
/// symbol changes reach the live session without a human-visible pause.
const SESSION_COMMAND_POLL_INTERVAL: Duration = Duration::from_millis(15);
/// How long a stopping session may take to leave its read loop and log out
/// before the driver aborts its socket. Stop-aware socket I/O notices the stop
/// within one 100 ms poll slice, the stopping logout is bounded by
/// `STOPPING_LOGOUT_TIMEOUT`, and the remaining margin covers the close frame,
/// keeping the whole stop well inside the 2 s desktop shutdown budget.
const SESSION_STOP_GRACE: Duration =
    crate::session::STOPPING_LOGOUT_TIMEOUT.saturating_add(Duration::from_millis(250));
const MAXIMUM_INITIAL_SUBSCRIPTION_MESSAGES: usize = 256;
const MAXIMUM_INITIAL_DBO_SNAPSHOT_MESSAGES: usize = 8_192;
const MAXIMUM_CALLBACK_EVENTS: usize = 4_096;
const MAXIMUM_CALLBACK_BYTES: usize = 256 * 1024 * 1024;
const MAXIMUM_SILENCE_TIMEOUT: Duration = Duration::from_mins(5);
const RETRY_DELAYS: [Duration; 7] = [
    Duration::from_millis(250),
    Duration::from_millis(500),
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
    Duration::from_secs(8),
    Duration::from_secs(8),
];

mod callbacks;
mod catalog;
mod retry;

#[cfg(test)]
use crate::{RithmicDataFamily, RithmicReadOnlySubscription};
use callbacks::valid_identity;
pub use callbacks::{
    RithmicAuthorizedSilenceEvidenceFault, RithmicCallbackLimits, RithmicCatalogCallback,
    RithmicProviderCallback, RithmicProviderConfig, RithmicProviderConfigError,
    RithmicProviderDriverError, RithmicProviderEvents, RithmicSessionTiming,
};
pub use catalog::{
    RithmicCatalogEvent, RithmicCatalogRejection, RithmicInstrumentSelection,
    RithmicProductListing, RithmicProviderCommandError, RithmicProviderInstrument,
    RithmicSymbolSearch,
};
use catalog::{RithmicSelectionMode, validate_provider_instruments};
pub use retry::{
    AppliedRithmicEvent, RithmicEnvironmentEvent, RithmicProviderEventError, RithmicRetryScheduler,
    RithmicRetryTicket, apply_rithmic_environment_event, try_recv_rithmic_event,
};

type SessionTask = dyn Fn(
        RithmicProviderConfig,
        SessionGeneration,
        RithmicCredentialBytes,
        Arc<AtomicBool>,
        Arc<ConnectionAbort>,
        Receiver<RithmicSessionCommand>,
        SessionEmitter,
    ) + Send
    + Sync
    + 'static;

struct ActiveSession {
    generation: SessionGeneration,
    stop: Arc<AtomicBool>,
    abort: Arc<ConnectionAbort>,
    /// Disconnects when the session thread exits, giving stop a timed wait.
    finished: Receiver<()>,
    handle: JoinHandle<()>,
}

impl ActiveSession {
    /// Requests a graceful stop so the session thread can log out, then
    /// aborts the socket only if the thread outlives the bounded grace period.
    fn stop_and_join(self) {
        self.stop.store(true, Ordering::Release);
        if matches!(
            self.finished.recv_timeout(SESSION_STOP_GRACE),
            Err(RecvTimeoutError::Timeout)
        ) {
            self.abort.abort();
        }
        let _ = self.handle.join();
    }
}

enum RithmicSessionCommand {
    Search(RithmicSymbolSearch),
    ListProducts(RithmicProductListing),
    Select(RithmicInstrumentSelection),
    ReplaceSubscriptions(Vec<RithmicProviderInstrument>),
}

impl fmt::Debug for RithmicSessionCommand {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Search(request) => formatter.debug_tuple("Search").field(request).finish(),
            Self::ListProducts(request) => formatter
                .debug_tuple("ListProducts")
                .field(request)
                .finish(),
            Self::Select(request) => formatter.debug_tuple("Select").field(request).finish(),
            Self::ReplaceSubscriptions(instruments) => formatter
                .debug_struct("ReplaceSubscriptions")
                .field("instrument_count", &instruments.len())
                .finish(),
        }
    }
}

struct QueuedCallback {
    generation: SessionGeneration,
    event: ProviderSessionEvent,
    retry: Option<RetryDisposition>,
    retained_bytes: usize,
}

struct CallbackState {
    queue: VecDeque<QueuedCallback>,
    queued_bytes: usize,
    terminal: Option<QueuedCallback>,
    failed: bool,
}

struct QueuedCatalogCallback {
    generation: SessionGeneration,
    event: RithmicCatalogEvent,
    retained_bytes: usize,
}

struct CatalogCallbackState {
    queue: VecDeque<QueuedCatalogCallback>,
    queued_bytes: usize,
}

struct SharedCallbacks {
    limits: RithmicCallbackLimits,
    maximum_instruments: NonZeroUsize,
    state: Mutex<CallbackState>,
    catalog: Mutex<CatalogCallbackState>,
    timing: Mutex<Option<RithmicSessionTiming>>,
    commands: Mutex<Option<(SessionGeneration, SyncSender<RithmicSessionCommand>)>>,
    wake: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl SharedCallbacks {
    fn reset_for_session(&self) {
        {
            let mut callbacks = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            callbacks.queue.clear();
            callbacks.queued_bytes = 0;
            callbacks.terminal = None;
            callbacks.failed = false;
        }
        {
            let mut catalog = self
                .catalog
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            catalog.queue.clear();
            catalog.queued_bytes = 0;
        }
        *self
            .timing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }
}

#[derive(Clone)]
struct SessionEmitter {
    generation: SessionGeneration,
    callbacks: Arc<SharedCallbacks>,
}

impl SessionEmitter {
    fn record_timing(
        &self,
        heartbeat_interval: Duration,
        response_timeout: Duration,
        message_silence_timeout: Duration,
    ) -> bool {
        let Some(timing) = RithmicSessionTiming::try_new(
            self.generation,
            heartbeat_interval,
            response_timeout,
            message_silence_timeout,
        ) else {
            return false;
        };
        let mut snapshot = self
            .callbacks
            .timing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if snapshot.is_some() {
            return false;
        }
        *snapshot = Some(timing);
        true
    }

    fn send(&self, event: ProviderSessionEvent) -> bool {
        let generation_mismatch =
            event_generation(&event).is_some_and(|generation| generation != self.generation);
        let invalid = event
            .validate(
                NonZeroUsize::MIN,
                self.callbacks.maximum_instruments,
                self.callbacks.limits.maximum_depth.get(),
            )
            .is_err();
        if generation_mismatch || invalid {
            diagnostic!(
                "Rithmic callback validation failed: event={} generation_mismatch={generation_mismatch}",
                provider_event_kind(&event)
            );
            self.invalid(
                ProviderInvalidationReason::MalformedMessage,
                RetryDisposition::Terminal,
            );
            return false;
        }
        let Some(retained_bytes) = retained_event_bytes(&event) else {
            self.invalid(
                ProviderInvalidationReason::QueueOverflow,
                RetryDisposition::Transient,
            );
            return false;
        };
        let mut state = self
            .callbacks
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let next_bytes = state.queued_bytes.checked_add(retained_bytes);
        let (accepted, notify) = if state.failed {
            (false, false)
        } else if state.queue.len() >= self.callbacks.limits.event_capacity.get()
            || next_bytes.is_none_or(|bytes| bytes > self.callbacks.limits.byte_capacity.get())
        {
            latch_terminal(
                &mut state,
                self.generation,
                ProviderInvalidationReason::QueueOverflow,
                RetryDisposition::Transient,
            );
            (false, true)
        } else {
            state.queued_bytes = next_bytes.unwrap_or(state.queued_bytes);
            state.queue.push_back(QueuedCallback {
                generation: self.generation,
                event,
                retry: None,
                retained_bytes,
            });
            (true, true)
        };
        drop(state);
        if notify {
            self.wake();
        }
        accepted
    }

    fn invalid(&self, reason: ProviderInvalidationReason, retry: RetryDisposition) {
        let mut state = self
            .callbacks
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let notify = if state.failed {
            false
        } else {
            latch_terminal(&mut state, self.generation, reason, retry);
            true
        };
        drop(state);
        if notify {
            self.wake();
        }
    }

    fn send_catalog(&self, event: RithmicCatalogEvent) -> bool {
        if catalog_event_generation(&event) != Some(self.generation) {
            self.invalid(
                ProviderInvalidationReason::MalformedMessage,
                RetryDisposition::Terminal,
            );
            return false;
        }
        let Some(retained_bytes) = retained_catalog_event_bytes(&event) else {
            self.invalid(
                ProviderInvalidationReason::QueueOverflow,
                RetryDisposition::Transient,
            );
            return false;
        };
        let mut catalog = self
            .callbacks
            .catalog
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let next_bytes = catalog.queued_bytes.checked_add(retained_bytes);
        let accepted = catalog.queue.len() < self.callbacks.limits.event_capacity.get()
            && next_bytes.is_some_and(|bytes| bytes <= self.callbacks.limits.byte_capacity.get());
        if accepted {
            catalog.queued_bytes = next_bytes.unwrap_or(catalog.queued_bytes);
            catalog.queue.push_back(QueuedCatalogCallback {
                generation: self.generation,
                event,
                retained_bytes,
            });
        }
        drop(catalog);
        if accepted {
            self.wake();
        } else {
            self.invalid(
                ProviderInvalidationReason::QueueOverflow,
                RetryDisposition::Transient,
            );
        }
        accepted
    }

    fn wake(&self) {
        if let Some(wake) = &self.callbacks.wake {
            wake();
        }
    }
}

fn latch_terminal(
    state: &mut CallbackState,
    generation: SessionGeneration,
    reason: ProviderInvalidationReason,
    retry: RetryDisposition,
) {
    state.failed = true;
    state.terminal = Some(QueuedCallback {
        generation,
        event: ProviderSessionEvent::Invalidated {
            generation: Some(generation),
            reason,
        },
        retry: Some(retry),
        retained_bytes: 0,
    });
}

/// Cancellable one-generation-at-a-time Rithmic session driver.
pub struct RithmicProviderDriver {
    config: RithmicProviderConfig,
    callbacks: Arc<SharedCallbacks>,
    task: Arc<SessionTask>,
    active: Option<ActiveSession>,
}

impl RithmicProviderDriver {
    #[must_use]
    pub fn new(
        config: RithmicProviderConfig,
        callback_limits: RithmicCallbackLimits,
    ) -> (Self, RithmicProviderEvents) {
        Self::with_task_and_wake(config, callback_limits, direct_session_task(), None)
    }

    #[must_use]
    pub fn new_with_wake(
        config: RithmicProviderConfig,
        callback_limits: RithmicCallbackLimits,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> (Self, RithmicProviderEvents) {
        Self::with_task_and_wake(config, callback_limits, direct_session_task(), Some(wake))
    }

    #[cfg(test)]
    fn with_task(
        config: RithmicProviderConfig,
        callback_limits: RithmicCallbackLimits,
        task: Arc<SessionTask>,
    ) -> (Self, RithmicProviderEvents) {
        Self::with_task_and_wake(config, callback_limits, task, None)
    }

    /// Driver running the production ticker session against a substituted login.
    #[cfg(all(test, rithmic_kit))]
    pub(crate) fn with_ticker_connector(
        config: RithmicProviderConfig,
        callback_limits: RithmicCallbackLimits,
        connect: Arc<TickerConnector>,
    ) -> (Self, RithmicProviderEvents) {
        Self::with_task_and_wake(config, callback_limits, ticker_session_task(connect), None)
    }

    fn with_task_and_wake(
        config: RithmicProviderConfig,
        callback_limits: RithmicCallbackLimits,
        task: Arc<SessionTask>,
        wake: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> (Self, RithmicProviderEvents) {
        let maximum_instruments =
            NonZeroUsize::new(config.instruments.len()).unwrap_or(NonZeroUsize::MIN);
        let callbacks = Arc::new(SharedCallbacks {
            limits: callback_limits,
            maximum_instruments,
            state: Mutex::new(CallbackState {
                queue: VecDeque::with_capacity(callback_limits.event_capacity.get()),
                queued_bytes: 0,
                terminal: None,
                failed: false,
            }),
            catalog: Mutex::new(CatalogCallbackState {
                queue: VecDeque::with_capacity(callback_limits.event_capacity.get()),
                queued_bytes: 0,
            }),
            timing: Mutex::new(None),
            commands: Mutex::new(None),
            wake,
        });
        (
            Self {
                config,
                callbacks: Arc::clone(&callbacks),
                task,
                active: None,
            },
            RithmicProviderEvents { callbacks },
        )
    }

    fn reap_finished(&mut self) -> Result<(), RithmicProviderDriverError> {
        if self
            .active
            .as_ref()
            .is_some_and(|active| active.handle.is_finished())
        {
            let active = self
                .active
                .take()
                .ok_or(RithmicProviderDriverError::StopUnconfirmed)?;
            self.clear_commands(active.generation);
            let _ = active.handle.join();
        }
        Ok(())
    }

    fn owns_events(&self, events: &RithmicProviderEvents) -> bool {
        Arc::ptr_eq(&self.callbacks, &events.callbacks)
    }

    fn clear_commands(&self, generation: SessionGeneration) {
        let mut commands = self
            .callbacks
            .commands
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if commands
            .as_ref()
            .is_some_and(|(active, _)| *active == generation)
        {
            *commands = None;
        }
    }
}

impl ProviderSessionDriver for RithmicProviderDriver {
    type Error = RithmicProviderDriverError;

    fn start_session(
        &mut self,
        generation: SessionGeneration,
        credentials: &[u8],
    ) -> Result<(), Self::Error> {
        self.reap_finished()?;
        if self.active.is_some() {
            return Err(RithmicProviderDriverError::SessionAlreadyActive);
        }
        let credentials = RithmicCredentialBytes::try_copy_from_vault(credentials)
            .map_err(|_| RithmicProviderDriverError::InvalidCredentials)?;
        self.callbacks.reset_for_session();
        let stop = Arc::new(AtomicBool::new(false));
        let abort = Arc::new(ConnectionAbort::default());
        let (command_tx, command_rx) = sync_channel(SESSION_COMMAND_CAPACITY);
        *self
            .callbacks
            .commands
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((generation, command_tx));
        let task = Arc::clone(&self.task);
        let config = self.config.clone();
        let emitter = SessionEmitter {
            generation,
            callbacks: Arc::clone(&self.callbacks),
        };
        let panic_emitter = emitter.clone();
        let task_stop = Arc::clone(&stop);
        let task_abort = Arc::clone(&abort);
        let (finished_tx, finished) = sync_channel::<()>(0);
        let handle = thread::Builder::new()
            .name(format!("rithmic-session-{}", generation.get()))
            .spawn(move || {
                let _finished = finished_tx;
                if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    task(
                        config,
                        generation,
                        credentials,
                        task_stop,
                        task_abort,
                        command_rx,
                        emitter,
                    );
                }))
                .is_err()
                {
                    panic_emitter.invalid(
                        ProviderInvalidationReason::MalformedMessage,
                        RetryDisposition::Terminal,
                    );
                }
            })
            .map_err(|_| {
                self.clear_commands(generation);
                RithmicProviderDriverError::ThreadUnavailable
            })?;
        self.active = Some(ActiveSession {
            generation,
            stop,
            abort,
            finished,
            handle,
        });
        Ok(())
    }

    fn stop_session(&mut self, generation: SessionGeneration) -> Result<(), Self::Error> {
        let active = self
            .active
            .take()
            .ok_or(RithmicProviderDriverError::StaleGeneration)?;
        if active.generation != generation {
            self.active = Some(active);
            return Err(RithmicProviderDriverError::StaleGeneration);
        }
        self.clear_commands(generation);
        active.stop_and_join();
        Ok(())
    }
}

impl Drop for RithmicProviderDriver {
    fn drop(&mut self) {
        if let Some(active) = self.active.take() {
            self.clear_commands(active.generation);
            active.stop_and_join();
        }
    }
}

/// Retry ticket fenced to the exact generation that failed.
/// Opens the authenticated ticker login for one session generation.
pub(crate) type TickerConnector = dyn Fn(
        RithmicCredentials<'_>,
        RithmicApplication<'_>,
        RithmicSessionLimits,
        Arc<AtomicBool>,
        &ConnectionAbort,
    ) -> Result<RithmicTickerConnection, RithmicSessionError>
    + Send
    + Sync;

fn direct_session_task() -> Arc<SessionTask> {
    ticker_session_task(Arc::new(RithmicSession::discover_and_login_with_abort))
}

fn ticker_session_task(connect: Arc<TickerConnector>) -> Arc<SessionTask> {
    Arc::new(
        move |config, generation, credential_bytes, stop, abort, commands, emitter| {
            if !emitter.send(ProviderSessionEvent::DiscoveryStarted) {
                return;
            }
            let connection = {
                let Ok(credentials) = credential_bytes.credentials() else {
                    emitter.invalid(
                        ProviderInvalidationReason::Authentication,
                        RetryDisposition::Terminal,
                    );
                    return;
                };
                connect(
                    credentials,
                    RithmicApplication {
                        name: &config.application_name,
                        version: &config.application_version,
                    },
                    config.session_limits,
                    Arc::clone(&stop),
                    abort.as_ref(),
                )
            };
            drop(credential_bytes);
            let mut connection = match connection {
                Ok(connection) => connection,
                Err(error) => {
                    if error != RithmicSessionError::Cancelled && !stop.load(Ordering::Acquire) {
                        emit_connection_failure(&emitter, generation, error);
                    }
                    return;
                }
            };
            let result = stream_ticker(
                &mut connection,
                &config,
                generation,
                &stop,
                &commands,
                &emitter,
            );
            if stop.load(Ordering::Acquire) {
                // The connection's session-end record reports whether the
                // provider acknowledged this logout.
                let _ = connection.close();
                return;
            }
            if let Err((reason, retry)) = result {
                emitter.invalid(reason, retry);
            }
        },
    )
}

/// Runs one authenticated ticker login until stop or failure. Every return
/// with `stop` set leaves the logout to the caller.
fn stream_ticker(
    connection: &mut RithmicTickerConnection,
    config: &RithmicProviderConfig,
    generation: SessionGeneration,
    stop: &AtomicBool,
    commands: &Receiver<RithmicSessionCommand>,
    emitter: &SessionEmitter,
) -> Result<(), (ProviderInvalidationReason, RetryDisposition)> {
    if !emitter.record_timing(
        connection.heartbeat_interval(),
        config.session_limits.response_timeout,
        config.message_silence_timeout,
    ) {
        return Err((
            ProviderInvalidationReason::MalformedMessage,
            RetryDisposition::Terminal,
        ));
    }
    if !emitter.send(ProviderSessionEvent::SystemsDiscovered {
        environments: vec![RithmicProviderConfig::environment()],
    }) || !emitter.send(ProviderSessionEvent::AuthenticationChanged {
        generation,
        state: AuthenticationState::Accepted,
    }) {
        stop.store(true, Ordering::Release);
    }
    if stop.load(Ordering::Acquire) {
        return Ok(());
    }
    let installed = match install_subscriptions(connection, config, stop) {
        Ok(installed) => installed,
        Err(_) if stop.load(Ordering::Acquire) => return Ok(()),
        Err(error) => return Err(session_failure(error)),
    };
    if !emitter.send(ProviderSessionEvent::InstrumentsDiscovered {
        generation,
        instruments: config
            .instruments
            .iter()
            .map(|instrument| instrument.descriptor.clone())
            .collect(),
    }) {
        stop.store(true, Ordering::Release);
        return Ok(());
    }
    collect_market(
        connection,
        config,
        session_worker::SessionOutput {
            generation,
            emitter,
            stop,
        },
        commands,
        installed,
    )
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum InitialSubscriptionAck {
    MarketData,
    DepthByOrder,
}

enum PendingCatalogCommand {
    Search {
        generation: NonZeroUsize,
        collector: SymbolSearchCollector,
        deadline: Instant,
    },
    Products {
        generation: NonZeroUsize,
        collector: ProductCodeCollector,
        deadline: Instant,
    },
    Reference {
        selection: RithmicInstrumentSelection,
        deadline: Instant,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SubscriptionPhase {
    UnsubscribeMarket(usize),
    UnsubscribeDepth(usize),
    SubscribeMarket(usize),
    SubscribeDepth(usize),
    SubscribeDepthSnapshot(usize),
}

struct PendingSubscription {
    selection: Option<(RithmicInstrumentSelection, RithmicProviderInstrument)>,
    removed: Vec<RithmicProviderInstrument>,
    added: Vec<RithmicProviderInstrument>,
    phase: SubscriptionPhase,
    deadline: Instant,
}

type SymbolKey = (String, String);
/// One completed search generation and the `(exchange, symbol)` pairs it returned,
/// together with each result's parsed provider instrument class.
type RetainedSymbolSearch = (
    NonZeroUsize,
    BTreeMap<SymbolKey, Option<aeris_instruments::InstrumentClass>>,
);

#[derive(Default)]
struct CatalogCommandState {
    pending_catalog: Option<PendingCatalogCommand>,
    pending_subscription: Option<PendingSubscription>,
    /// Most recent completed searches, oldest first, at most
    /// [`MAXIMUM_RITHMIC_RETAINED_SEARCHES`].
    retained_searches: VecDeque<RetainedSymbolSearch>,
}

impl CatalogCommandState {
    fn retain_search(&mut self, generation: NonZeroUsize, symbols: &CollectedSymbols) {
        self.retained_searches
            .retain(|(retained, _)| *retained != generation);
        if self.retained_searches.len() >= MAXIMUM_RITHMIC_RETAINED_SEARCHES {
            self.retained_searches.pop_front();
        }
        self.retained_searches.push_back((
            generation,
            symbols
                .results
                .iter()
                .map(|symbol| {
                    (
                        (symbol.exchange.clone(), symbol.symbol.clone()),
                        symbol
                            .instrument_type
                            .as_deref()
                            .and_then(crate::session_contract::parse_instrument_class),
                    )
                })
                .collect(),
        ));
    }

    /// Why a selection cannot be served from the retained searches, if it cannot.
    fn selection_rejection(
        &self,
        selection: &RithmicInstrumentSelection,
    ) -> Option<RithmicCatalogRejection> {
        let Some((_, symbols)) = self
            .retained_searches
            .iter()
            .find(|(generation, _)| *generation == selection.search_generation)
        else {
            return Some(RithmicCatalogRejection::SupersededSearch);
        };
        let key = (selection.exchange.clone(), selection.symbol.clone());
        (!symbols.contains_key(&key)).then_some(RithmicCatalogRejection::InstrumentUnavailable)
    }

    /// Provider instrument class recorded on the retained search result for `selection`.
    fn retained_instrument_class(
        &self,
        selection: &RithmicInstrumentSelection,
    ) -> Option<aeris_instruments::InstrumentClass> {
        let (_, symbols) = self
            .retained_searches
            .iter()
            .find(|(generation, _)| *generation == selection.search_generation)?;
        symbols
            .get(&(selection.exchange.clone(), selection.symbol.clone()))
            .copied()
            .flatten()
    }
}

struct DirectSessionState {
    last_message: Instant,
    next_heartbeat: Instant,
    heartbeat_deadline: Option<Instant>,
    response_timeout: Duration,
    source_ordinal: u64,
    catalog: CatalogCommandState,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SubscriptionAcknowledgement {
    MarketData(bool),
    DepthByOrder(bool),
}

impl SubscriptionAcknowledgement {
    const fn accepted(self) -> bool {
        match self {
            Self::MarketData(accepted) | Self::DepthByOrder(accepted) => accepted,
        }
    }
}

mod canonical_market;
use canonical_market::{CanonicalSessionState, MAXIMUM_MBO_ORDERS, malformed, unix_nanos_now};

fn session_failure(error: RithmicSessionError) -> (ProviderInvalidationReason, RetryDisposition) {
    let reason = match error {
        RithmicSessionError::LoginRejected => ProviderInvalidationReason::Authentication,
        RithmicSessionError::ConcurrentLogin | RithmicSessionError::ForcedLogout => {
            ProviderInvalidationReason::SessionReplaced
        }
        RithmicSessionError::AgreementRequired => ProviderInvalidationReason::AgreementRequired,
        RithmicSessionError::SystemUnavailable => ProviderInvalidationReason::UnsupportedSystem,
        RithmicSessionError::SchemaMismatch | RithmicSessionError::KitUnavailable => {
            ProviderInvalidationReason::SchemaMismatch
        }
        RithmicSessionError::Protocol
        | RithmicSessionError::UnexpectedMessage
        | RithmicSessionError::RequestInFlight
        | RithmicSessionError::RequestNotPermitted
        | RithmicSessionError::RequestRejected
        | RithmicSessionError::InvalidEndpoint
        | RithmicSessionError::InvalidLimits => ProviderInvalidationReason::MalformedMessage,
        RithmicSessionError::Cancelled
        | RithmicSessionError::Resolve
        | RithmicSessionError::Connect
        | RithmicSessionError::Tls
        | RithmicSessionError::Handshake
        | RithmicSessionError::Deadline
        | RithmicSessionError::Transport
        | RithmicSessionError::DiscoveryRejected
        | RithmicSessionError::DiscoveryClose => ProviderInvalidationReason::Transport,
    };
    (reason, error.retry_disposition())
}

fn retained_market_bytes(event: &MarketEvent) -> Option<usize> {
    let metadata = event.metadata();
    let bytes = metadata
        .provider_id
        .capacity()
        .checked_add(metadata.instrument_id.capacity())?
        .checked_add(metadata.entitlement_id.capacity())?;
    match event {
        MarketEvent::Trade(trade) => bytes.checked_add(trade.trade_id.capacity()),
        MarketEvent::DepthSnapshot(snapshot) => {
            let levels = snapshot
                .bids
                .capacity()
                .checked_add(snapshot.asks.capacity())?;
            bytes.checked_add(levels.checked_mul(size_of::<DepthLevel>())?)
        }
        MarketEvent::OrderLevels(event) => bytes.checked_add(order_level_event_bytes(event)?),
        MarketEvent::Quote(_) | MarketEvent::DepthDelta(_) => Some(bytes),
    }
}

fn retained_event_bytes(event: &ProviderSessionEvent) -> Option<usize> {
    let mut bytes = size_of::<ProviderSessionEvent>();
    let mut add = |value: usize| {
        bytes = bytes.checked_add(value)?;
        Some(())
    };
    match event {
        ProviderSessionEvent::SystemsDiscovered { environments } => {
            add(environments
                .len()
                .checked_mul(size_of::<ProviderEnvironment>())?)?;
            for environment in environments {
                add(environment.provider_id.capacity())?;
                add(environment.system_id.capacity())?;
                add(environment.environment.capacity())?;
            }
        }
        ProviderSessionEvent::InstrumentsDiscovered { instruments, .. } => {
            add(instruments
                .len()
                .checked_mul(size_of::<InstrumentDescriptor>())?)?;
            for instrument in instruments {
                add(instrument.instrument_id.capacity())?;
                add(instrument.provider_symbol.capacity())?;
                add(instrument.display_symbol.capacity())?;
                add(instrument.venue_id.capacity())?;
            }
        }
        ProviderSessionEvent::Market { event, .. } => add(retained_market_bytes(event)?)?,
        ProviderSessionEvent::DiscoveryStarted
        | ProviderSessionEvent::AuthenticationChanged { .. }
        | ProviderSessionEvent::Heartbeat { .. }
        | ProviderSessionEvent::Invalidated { .. }
        | ProviderSessionEvent::Stopped => {}
    }
    Some(bytes)
}

fn order_level_event_bytes(event: &OrderLevelEvent) -> Option<usize> {
    let mut bytes = 0_usize;
    let mut add = |value: usize| {
        bytes = bytes.checked_add(value)?;
        Some(())
    };
    match event {
        OrderLevelEvent::Snapshot(snapshot) => {
            add(snapshot
                .orders
                .capacity()
                .checked_mul(size_of::<RestingOrder>())?)?;
            for order in &snapshot.orders {
                add(order.order_id.capacity())?;
            }
        }
        OrderLevelEvent::Update(update) => {
            add(update
                .changes
                .capacity()
                .checked_mul(size_of::<OrderLevelChange>())?)?;
            for change in &update.changes {
                add(match change {
                    OrderLevelChange::Add(order) | OrderLevelChange::Change(order) => {
                        order.order_id.capacity()
                    }
                    OrderLevelChange::Delete { order_id, .. } => order_id.capacity(),
                })?;
            }
        }
        OrderLevelEvent::Reset(_) => {}
    }
    Some(bytes)
}

fn retained_catalog_event_bytes(event: &RithmicCatalogEvent) -> Option<usize> {
    let mut bytes = size_of::<RithmicCatalogEvent>();
    let mut add = |value: usize| {
        bytes = bytes.checked_add(value)?;
        Some(())
    };
    match event {
        RithmicCatalogEvent::SearchCompleted { symbols, .. } => {
            add(symbols
                .results
                .len()
                .checked_mul(size_of::<SymbolSearchResult>())?)?;
            for symbol in &symbols.results {
                add(symbol.symbol.capacity())?;
                add(symbol.exchange.capacity())?;
                for field in [
                    &symbol.name,
                    &symbol.product_code,
                    &symbol.instrument_type,
                    &symbol.expiration_date,
                ]
                .into_iter()
                .flatten()
                {
                    add(field.capacity())?;
                }
            }
        }
        RithmicCatalogEvent::ProductsListed { products, .. } => {
            add(products
                .products
                .len()
                .checked_mul(size_of::<ProductCodeResult>())?)?;
            for product in &products.products {
                add(product.product_code.capacity())?;
                add(product.exchange.capacity())?;
                if let Some(name) = &product.name {
                    add(name.capacity())?;
                }
            }
        }
        RithmicCatalogEvent::SelectionInstalled {
            instrument,
            entitlement_id,
            ..
        } => {
            add(instrument.instrument_id.capacity())?;
            add(instrument.provider_symbol.capacity())?;
            add(instrument.display_symbol.capacity())?;
            add(instrument.venue_id.capacity())?;
            add(entitlement_id.capacity())?;
        }
        RithmicCatalogEvent::CommandRejected { .. } => {}
    }
    Some(bytes)
}

const fn catalog_event_generation(event: &RithmicCatalogEvent) -> Option<SessionGeneration> {
    match event {
        RithmicCatalogEvent::SearchCompleted {
            session_generation, ..
        }
        | RithmicCatalogEvent::ProductsListed {
            session_generation, ..
        }
        | RithmicCatalogEvent::SelectionInstalled {
            session_generation, ..
        } => Some(*session_generation),
        RithmicCatalogEvent::CommandRejected {
            session_generation, ..
        } => *session_generation,
    }
}

fn event_generation(event: &ProviderSessionEvent) -> Option<SessionGeneration> {
    match event {
        ProviderSessionEvent::AuthenticationChanged { generation, .. }
        | ProviderSessionEvent::InstrumentsDiscovered { generation, .. }
        | ProviderSessionEvent::Market { generation, .. }
        | ProviderSessionEvent::Heartbeat { generation, .. } => Some(*generation),
        ProviderSessionEvent::Invalidated { generation, .. } => *generation,
        ProviderSessionEvent::DiscoveryStarted
        | ProviderSessionEvent::SystemsDiscovered { .. }
        | ProviderSessionEvent::Stopped => None,
    }
}

const fn provider_event_kind(event: &ProviderSessionEvent) -> &'static str {
    match event {
        ProviderSessionEvent::DiscoveryStarted => "discovery_started",
        ProviderSessionEvent::SystemsDiscovered { .. } => "systems_discovered",
        ProviderSessionEvent::AuthenticationChanged { .. } => "authentication_changed",
        ProviderSessionEvent::InstrumentsDiscovered { .. } => "instruments_discovered",
        ProviderSessionEvent::Market { event, .. } => match event {
            MarketEvent::Trade(_) => "trade",
            MarketEvent::Quote(_) => "quote",
            MarketEvent::DepthSnapshot(_) => "depth",
            MarketEvent::DepthDelta(_) => "depth_delta",
            MarketEvent::OrderLevels(_) => "order_levels",
        },
        ProviderSessionEvent::Heartbeat { .. } => "heartbeat",
        ProviderSessionEvent::Invalidated { .. } => "invalidated",
        ProviderSessionEvent::Stopped => "stopped",
    }
}

mod session_worker;
#[cfg(test)]
use session_worker::{
    catalog_command_timed_out, heartbeat_due, heartbeat_transport_rtt_nanos, market_data_exchange,
    search_command_failure, selected_instrument, silence_invalidation,
};
use session_worker::{collect_market, emit_connection_failure, install_subscriptions};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RithmicProviderRuntimeConfig;
    use crate::{
        MAXIMUM_RITHMIC_CREDENTIAL_BLOB_BYTES, OrderBookSides, OrderBookUpdate,
        OrderBookUpdateKind, QuoteUpdate, TradeUpdate,
    };
    use aeris_market_data::{BookSide, DepthDelta, OrderLevelInterruption};
    use std::{
        io::Read,
        net::{TcpListener, TcpStream},
        num::NonZeroU64,
        sync::Barrier,
        thread,
    };

    struct MemoryVault(Vec<u8>);

    impl CredentialVault for MemoryVault {
        type Error = ();

        fn store(&self, _key: &str, _secret: &[u8]) -> Result<(), Self::Error> {
            Ok(())
        }

        fn load(&self, _key: &str) -> Result<Option<Vec<u8>>, Self::Error> {
            Ok(Some(self.0.clone()))
        }

        fn delete(&self, _key: &str) -> Result<(), Self::Error> {
            Ok(())
        }
    }

    fn nonzero(value: usize) -> NonZeroUsize {
        NonZeroUsize::new(value).unwrap_or(NonZeroUsize::MIN)
    }

    pub(super) fn generation(value: u64) -> SessionGeneration {
        SessionGeneration::new(NonZeroU64::new(value).unwrap_or(NonZeroU64::MIN))
    }

    pub(super) fn identity() -> MarketIdentity {
        MarketIdentity {
            symbol: "ESM7".to_string(),
            exchange: "CME".to_string(),
        }
    }

    pub(super) fn timestamp() -> ProviderTimestamp {
        ProviderTimestamp {
            seconds: 1_700_000_000,
            microseconds: 123_456,
        }
    }

    pub(super) fn instrument() -> RithmicProviderInstrument {
        RithmicProviderInstrument {
            descriptor: InstrumentDescriptor {
                instrument_id: "future-cme-es-2027-06".to_string(),
                provider_symbol: "ESM7".to_string(),
                display_symbol: "ES Jun 2027".to_string(),
                venue_id: "CME".to_string(),
                price_scale: 2,
                quantity_scale: 2,
                price_increment: Some(25),
                contract: Some(Box::new(crate::InstrumentContractMetadata {
                    point_value: Some((5_000, 2)),
                    currency: Some("USD".to_string()),
                    expiration_date: Some("2027-06-18".to_string()),
                    first_notice_date: None,
                    last_trade_date: None,
                    instrument_class: Some(aeris_instruments::InstrumentClass::Future),
                })),
            },
            entitlement_id: "rithmic-test-cme".to_string(),
            subscription: full_subscription(),
            order_levels: true,
        }
    }

    fn config() -> RithmicProviderConfig {
        RithmicProviderConfig::try_new(
            crate::RITHMIC_APPLICATION_NAME,
            "0.1.0",
            RithmicSessionLimits::default(),
            Duration::from_secs(30),
            vec![instrument()],
        )
        .expect("fixture configuration validates")
    }

    #[test]
    fn canonical_session_accepts_multiple_instruments_and_removes_only_retired_identity() {
        let mut second = instrument();
        second.descriptor.instrument_id = "future-cme-nq-2027-06".to_string();
        second.descriptor.provider_symbol = "NQM7".to_string();
        second.descriptor.display_symbol = "NQ Jun 2027".to_string();
        let config = RithmicProviderConfig::try_new(
            crate::RITHMIC_APPLICATION_NAME,
            "0.1.0",
            RithmicSessionLimits::default(),
            Duration::from_secs(30),
            Vec::new(),
        )
        .expect("empty live set validates");
        let mut canonical = CanonicalSessionState::new(&config, generation(1));

        canonical.add_instrument(instrument()).expect("first");
        canonical.add_instrument(second.clone()).expect("second");
        assert_eq!(canonical.instruments().len(), 2);
        canonical.remove_instrument("future-cme-es-2027-06");
        assert_eq!(canonical.instruments(), vec![second]);
    }

    #[test]
    fn replacement_set_rejects_duplicate_provider_or_canonical_identity() {
        let first = instrument();
        let mut duplicate_provider = first.clone();
        duplicate_provider.descriptor.instrument_id = "different-id".to_string();
        assert_eq!(
            validate_provider_instruments(&[first.clone(), duplicate_provider]),
            Err(RithmicProviderCommandError::InvalidRequest)
        );

        let mut duplicate_canonical = first.clone();
        duplicate_canonical.descriptor.provider_symbol = "NQM7".to_string();
        assert_eq!(
            validate_provider_instruments(&[first, duplicate_canonical]),
            Err(RithmicProviderCommandError::InvalidRequest)
        );
    }

    #[test]
    fn discovery_only_configuration_does_not_require_a_guessed_instrument() {
        let config = RithmicProviderConfig::try_new(
            crate::RITHMIC_APPLICATION_NAME,
            "0.1.0",
            RithmicSessionLimits::default(),
            Duration::from_secs(30),
            Vec::new(),
        )
        .expect("discovery-only configuration validates");

        assert_eq!(config.instruments, [] as [RithmicProviderInstrument; 0]);
        assert_eq!(
            RithmicProviderConfig::environment(),
            ProviderEnvironment {
                provider_id: "rithmic".to_string(),
                system_id: "RITHMIC_TEST".to_string(),
                environment: "Test".to_string(),
            }
        );
    }

    #[test]
    fn silence_deadlines_select_exact_transient_invalidation_reason() {
        let config = config();
        let started = Instant::now();
        let state = DirectSessionState {
            last_message: started,
            next_heartbeat: started + Duration::from_secs(10),
            heartbeat_deadline: Some(started + Duration::from_secs(5)),
            response_timeout: Duration::from_secs(5),
            source_ordinal: 0,
            catalog: CatalogCommandState::default(),
        };
        assert_eq!(
            silence_invalidation(&state, &config, started + Duration::from_secs(5)),
            Some((
                ProviderInvalidationReason::HeartbeatSilence,
                RetryDisposition::Transient
            ))
        );
        assert_eq!(
            silence_invalidation(&state, &config, started + Duration::from_secs(30)),
            Some((
                ProviderInvalidationReason::MessageSilence,
                RetryDisposition::Transient
            ))
        );
    }

    #[test]
    fn heartbeat_rtt_uses_only_local_monotonic_send_and_receive_instants() {
        let started = Instant::now();
        let state = DirectSessionState {
            last_message: started,
            next_heartbeat: started + Duration::from_secs(10),
            heartbeat_deadline: Some(started + Duration::from_secs(5)),
            response_timeout: Duration::from_secs(5),
            source_ordinal: 0,
            catalog: CatalogCommandState::default(),
        };
        assert_eq!(
            heartbeat_transport_rtt_nanos(&state, started + Duration::from_millis(18)),
            Some(18_000_000)
        );

        let no_pending = DirectSessionState {
            heartbeat_deadline: None,
            ..state
        };
        assert_eq!(heartbeat_transport_rtt_nanos(&no_pending, started), None);
    }

    #[test]
    fn first_heartbeat_is_due_as_soon_as_initial_messages_are_drained() {
        let started = Instant::now();
        let state = DirectSessionState {
            last_message: started,
            next_heartbeat: started,
            heartbeat_deadline: None,
            response_timeout: Duration::from_secs(5),
            source_ordinal: 0,
            catalog: CatalogCommandState::default(),
        };

        assert!(!heartbeat_due(&state, started, true));
        assert!(heartbeat_due(&state, started, false));
    }

    #[test]
    fn catalog_commands_expire_at_the_provider_response_deadline() {
        let started = Instant::now();
        let deadline = started + Duration::from_secs(15);
        let selection = RithmicInstrumentSelection::try_new(
            NonZeroUsize::MIN,
            NonZeroUsize::MIN,
            "MNQU6",
            "CME",
            "rithmic-test:CME:MNQU6",
            full_subscription(),
        )
        .expect("selection validates");
        let state = CatalogCommandState {
            pending_catalog: Some(PendingCatalogCommand::Reference {
                selection,
                deadline,
            }),
            ..CatalogCommandState::default()
        };

        assert!(!catalog_command_timed_out(
            &state,
            deadline
                .checked_sub(Duration::from_nanos(1))
                .expect("deadline has a preceding instant")
        ));
        assert!(catalog_command_timed_out(&state, deadline));
    }

    #[test]
    fn product_listings_are_bounded_and_expire_at_the_provider_response_deadline() {
        assert_eq!(
            RithmicProductListing::try_new(NonZeroUsize::MIN, nonzero(MAXIMUM_INSTRUMENTS + 1)),
            Err(RithmicProviderCommandError::InvalidRequest)
        );
        let listing = RithmicProductListing::try_new(nonzero(3), nonzero(MAXIMUM_INSTRUMENTS))
            .expect("listing at the instrument bound validates");
        assert_eq!(listing.generation(), nonzero(3));
        let deadline = Instant::now() + Duration::from_secs(15);
        let state = CatalogCommandState {
            pending_catalog: Some(PendingCatalogCommand::Products {
                generation: listing.generation(),
                collector: ProductCodeCollector::try_new(listing.maximum_results())
                    .expect("listing collector validates"),
                deadline,
            }),
            ..CatalogCommandState::default()
        };
        assert!(!catalog_command_timed_out(
            &state,
            deadline
                .checked_sub(Duration::from_nanos(1))
                .expect("deadline has a preceding instant")
        ));
        assert!(catalog_command_timed_out(&state, deadline));
    }

    fn searched(symbols: &[(&str, &str)]) -> CollectedSymbols {
        CollectedSymbols {
            results: symbols
                .iter()
                .map(|(exchange, symbol)| SymbolSearchResult {
                    symbol: (*symbol).to_string(),
                    exchange: (*exchange).to_string(),
                    name: None,
                    product_code: None,
                    instrument_type: Some("FUTURE".to_string()),
                    expiration_date: None,
                })
                .collect(),
            duplicate_count: 0,
        }
    }

    fn selection_from(search_generation: usize, symbol: &str) -> RithmicInstrumentSelection {
        RithmicInstrumentSelection::try_new(
            nonzero(100),
            nonzero(search_generation),
            symbol,
            "CME",
            "rithmic-test:CME:selection",
            full_subscription(),
        )
        .expect("selection validates")
    }

    #[test]
    fn selection_may_name_an_older_retained_search_after_a_newer_one_completed() {
        let mut state = CatalogCommandState::default();
        state.retain_search(nonzero(1), &searched(&[("CME", "MNQZ6")]));
        state.retain_search(nonzero(2), &searched(&[("CME", "ESZ6")]));

        assert_eq!(state.selection_rejection(&selection_from(1, "MNQZ6")), None);
        assert_eq!(state.selection_rejection(&selection_from(2, "ESZ6")), None);
        assert_eq!(
            state.selection_rejection(&selection_from(1, "ESZ6")),
            Some(RithmicCatalogRejection::InstrumentUnavailable),
            "a retained search answers only for the symbols it returned"
        );
        assert_eq!(
            state.selection_rejection(&selection_from(3, "MNQZ6")),
            Some(RithmicCatalogRejection::SupersededSearch)
        );
    }

    #[test]
    fn searches_beyond_the_retention_bound_evict_the_oldest_as_superseded() {
        let mut state = CatalogCommandState::default();
        for generation in 1..=MAXIMUM_RITHMIC_RETAINED_SEARCHES + 1 {
            state.retain_search(nonzero(generation), &searched(&[("CME", "MNQZ6")]));
        }

        assert_eq!(
            state.retained_searches.len(),
            MAXIMUM_RITHMIC_RETAINED_SEARCHES
        );
        assert_eq!(
            state.selection_rejection(&selection_from(1, "MNQZ6")),
            Some(RithmicCatalogRejection::SupersededSearch)
        );
        assert_eq!(state.selection_rejection(&selection_from(2, "MNQZ6")), None);
        assert_eq!(
            state.selection_rejection(&selection_from(
                MAXIMUM_RITHMIC_RETAINED_SEARCHES + 1,
                "MNQZ6"
            )),
            None
        );
    }

    fn silence_fault_task() -> Arc<SessionTask> {
        Arc::new(|config, generation, _, stop, _, _, emitter| {
            if !emitter.send(ProviderSessionEvent::DiscoveryStarted)
                || !emitter.send(ProviderSessionEvent::SystemsDiscovered {
                    environments: vec![RithmicProviderConfig::environment()],
                })
                || !emitter.send(ProviderSessionEvent::AuthenticationChanged {
                    generation,
                    state: AuthenticationState::Accepted,
                })
                || !emitter.send(ProviderSessionEvent::InstrumentsDiscovered {
                    generation,
                    instruments: Vec::new(),
                })
            {
                return;
            }
            if let Some(fault) = config.silence_evidence_fault(generation) {
                let reason = match fault {
                    RithmicAuthorizedSilenceEvidenceFault::Heartbeat => {
                        ProviderInvalidationReason::HeartbeatSilence
                    }
                    RithmicAuthorizedSilenceEvidenceFault::Message => {
                        ProviderInvalidationReason::MessageSilence
                    }
                };
                emitter.invalid(reason, RetryDisposition::Transient);
                return;
            }
            while !stop.load(Ordering::Acquire) {
                thread::yield_now();
            }
        })
    }

    #[test]
    fn silence_evidence_faults_are_generation_scoped_and_reconnect_stops_cleanly() {
        let task = silence_fault_task();
        let config = config()
            .with_authorized_silence_evidence_fault(
                generation(1),
                RithmicAuthorizedSilenceEvidenceFault::Message,
            )
            .with_authorized_silence_evidence_fault(
                generation(2),
                RithmicAuthorizedSilenceEvidenceFault::Heartbeat,
            );
        let (mut driver, events) =
            RithmicProviderDriver::with_task(config, callback_limits(16, 64 * 1_024), task);
        let credentials = credentials();

        for (current, expected) in [
            (generation(1), ProviderInvalidationReason::MessageSilence),
            (generation(2), ProviderInvalidationReason::HeartbeatSilence),
        ] {
            driver
                .start_session(current, credentials.as_bytes())
                .expect("fault generation starts");
            let terminal = loop {
                let callback = wait_event(&events);
                if matches!(callback.event, ProviderSessionEvent::Invalidated { .. }) {
                    break callback;
                }
            };
            assert_eq!(
                terminal.event,
                ProviderSessionEvent::Invalidated {
                    generation: Some(current),
                    reason: expected,
                }
            );
            assert_eq!(terminal.retry, Some(RetryDisposition::Transient));
            driver
                .stop_session(current)
                .expect("finished fault generation joins cleanly");
        }

        let recovered = generation(3);
        driver
            .start_session(recovered, credentials.as_bytes())
            .expect("fresh recovery generation starts");
        let mut established = false;
        while !established {
            established = matches!(
                wait_event(&events).event,
                ProviderSessionEvent::InstrumentsDiscovered {
                    generation: callback_generation,
                    ..
                } if callback_generation == recovered
            );
        }
        driver
            .stop_session(recovered)
            .expect("recovered generation stops cleanly");
    }

    fn callback_limits(events: usize, bytes: usize) -> RithmicCallbackLimits {
        RithmicCallbackLimits::try_new(nonzero(events), nonzero(bytes), nonzero(32))
            .expect("fixture callback limits validate")
    }

    fn credentials() -> RithmicCredentialBytes {
        RithmicCredentialBytes::try_encode(RithmicCredentials {
            gateway: crate::RithmicGateway::Test,
            system_name: "Rithmic Test",
            user: "fixture-user",
            password: "fixture-password",
        })
        .expect("fixture credentials encode")
    }

    fn wait_event(events: &RithmicProviderEvents) -> RithmicProviderCallback {
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            if let Some(event) = events.try_recv() {
                return event;
            }
            assert!(Instant::now() < deadline, "Rithmic callback timed out");
            thread::yield_now();
        }
    }

    fn runtime_task() -> Arc<SessionTask> {
        Arc::new(|config, generation, _, _, _, _, emitter| {
            if !emitter.send(ProviderSessionEvent::DiscoveryStarted)
                || !emitter.send(ProviderSessionEvent::SystemsDiscovered {
                    environments: vec![RithmicProviderConfig::environment()],
                })
                || !emitter.send(ProviderSessionEvent::AuthenticationChanged {
                    generation,
                    state: AuthenticationState::Accepted,
                })
                || !emitter.send(ProviderSessionEvent::InstrumentsDiscovered {
                    generation,
                    instruments: config
                        .instruments
                        .iter()
                        .map(|instrument| instrument.descriptor.clone())
                        .collect(),
                })
            {
                return;
            }
            emitter.invalid(
                ProviderInvalidationReason::Transport,
                RetryDisposition::Transient,
            );
        })
    }

    fn stable_runtime_task() -> Arc<SessionTask> {
        Arc::new(|config, generation, _, stop, _, _, emitter| {
            if !emitter.send(ProviderSessionEvent::DiscoveryStarted)
                || !emitter.send(ProviderSessionEvent::SystemsDiscovered {
                    environments: vec![RithmicProviderConfig::environment()],
                })
                || !emitter.send(ProviderSessionEvent::AuthenticationChanged {
                    generation,
                    state: AuthenticationState::Accepted,
                })
                || !emitter.send(ProviderSessionEvent::InstrumentsDiscovered {
                    generation,
                    instruments: config
                        .instruments
                        .iter()
                        .map(|instrument| instrument.descriptor.clone())
                        .collect(),
                })
                || !emitter.send(ProviderSessionEvent::Heartbeat {
                    generation,
                    received_unix_nanos: 1,
                    transport_rtt_nanos: None,
                })
            {
                return;
            }
            while !stop.load(Ordering::Acquire) {
                thread::yield_now();
            }
        })
    }

    fn diagnostic_events(generation: SessionGeneration) -> [MarketEvent; 4] {
        let metadata = |source_sequence| {
            let source_offset =
                i64::try_from(source_sequence).expect("diagnostic source sequence fits i64");
            EventMetadata {
                provider_id: PROVIDER_ID.to_string(),
                instrument_id: "future-cme-es-2027-06".to_string(),
                entitlement_id: "rithmic-test-cme".to_string(),
                source_sequence,
                session_generation: generation.get(),
                timestamps: QualifiedTimestamp {
                    exchange_unix_nanos: Some(1_800_000_000_000_000_000 + source_offset),
                    provider_unix_nanos: None,
                    received_unix_nanos: 1_800_000_001_000_000_000 + source_offset,
                },
            }
        };
        [
            MarketEvent::Trade(MarketTrade {
                metadata: metadata(1),
                trade_id: "trade-1".to_string(),
                price: 510_025,
                quantity: 1,
                aggressor: AggressorSide::Buy,
            }),
            MarketEvent::Quote(TopOfBookQuote {
                metadata: metadata(2),
                bid: Some(aeris_market_data::QuoteLevel {
                    price: 510_000,
                    quantity: Some(2),
                    order_count: Some(1),
                }),
                ask: Some(aeris_market_data::QuoteLevel {
                    price: 510_025,
                    quantity: Some(3),
                    order_count: Some(1),
                }),
            }),
            MarketEvent::DepthSnapshot(DepthSnapshot {
                metadata: metadata(3),
                bids: vec![DepthLevel {
                    price: 510_000,
                    quantity: 2,
                    order_count: Some(1),
                }],
                asks: vec![DepthLevel {
                    price: 510_025,
                    quantity: 3,
                    order_count: Some(1),
                }],
            }),
            MarketEvent::DepthDelta(DepthDelta {
                metadata: metadata(4),
                side: BookSide::Bid,
                level: DepthLevel {
                    price: 509_975,
                    quantity: 4,
                    order_count: Some(2),
                },
            }),
        ]
    }

    fn diagnostic_market_task() -> Arc<SessionTask> {
        Arc::new(|config, generation, _, stop, _, _, emitter| {
            if !emitter.send(ProviderSessionEvent::DiscoveryStarted)
                || !emitter.send(ProviderSessionEvent::SystemsDiscovered {
                    environments: vec![RithmicProviderConfig::environment()],
                })
                || !emitter.send(ProviderSessionEvent::AuthenticationChanged {
                    generation,
                    state: AuthenticationState::Accepted,
                })
                || !emitter.send(ProviderSessionEvent::InstrumentsDiscovered {
                    generation,
                    instruments: config
                        .instruments
                        .iter()
                        .map(|instrument| instrument.descriptor.clone())
                        .collect(),
                })
            {
                return;
            }
            for event in diagnostic_events(generation) {
                if !emitter.send(ProviderSessionEvent::Market { generation, event }) {
                    return;
                }
            }
            while !stop.load(Ordering::Acquire) {
                thread::yield_now();
            }
        })
    }

    fn open_worker(
        driver: RithmicProviderDriver,
    ) -> RithmicProviderRuntime<MemoryVault, RithmicProviderDriver> {
        let encoded = credentials();
        RithmicProviderRuntime::try_new(
            MemoryVault(encoded.as_bytes().to_vec()),
            driver,
            RITHMIC_LOGIN_VAULT_KEY,
            RithmicProviderRuntimeConfig::new(nonzero(MAXIMUM_RITHMIC_CREDENTIAL_BLOB_BYTES))
                .with_diagnostics(RithmicProviderConfig::environment(), None)
                .expect("diagnostics identity validates"),
        )
        .expect("provider runtime opens")
    }

    fn wait_applied(
        worker: &mut RithmicProviderRuntime<MemoryVault, RithmicProviderDriver>,
        events: &RithmicProviderEvents,
        retries: &mut RithmicRetryScheduler,
        now: Instant,
    ) -> AppliedRithmicEvent {
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            if let Some(event) =
                try_recv_rithmic_event(worker, events, retries, now).expect("callback applies")
            {
                return event;
            }
            assert!(Instant::now() < deadline, "Rithmic callback timed out");
            thread::yield_now();
        }
    }

    #[test]
    fn configuration_requires_unique_explicit_registry_entries() {
        let duplicate = instrument();
        assert_eq!(
            RithmicProviderConfig::try_new(
                crate::RITHMIC_APPLICATION_NAME,
                "0.1.0",
                RithmicSessionLimits::default(),
                Duration::from_secs(30),
                vec![instrument(), duplicate],
            ),
            Err(RithmicProviderConfigError)
        );

        let mut unselected = instrument();
        unselected.subscription = RithmicReadOnlySubscription::EMPTY;
        assert_eq!(
            RithmicProviderConfig::try_new(
                crate::RITHMIC_APPLICATION_NAME,
                "0.1.0",
                RithmicSessionLimits::default(),
                Duration::from_secs(30),
                vec![unselected],
            ),
            Err(RithmicProviderConfigError)
        );
    }

    #[test]
    fn shipping_boundary_records_every_market_class_in_feed_diagnostics() {
        let (driver, events) = RithmicProviderDriver::with_task(
            config(),
            callback_limits(16, 64 * 1_024),
            diagnostic_market_task(),
        );
        let mut worker = open_worker(driver);
        let mut retries = RithmicRetryScheduler::default();
        let active = worker
            .connect(ConnectTrigger::Initial)
            .expect("vault-backed diagnostic session starts");
        let now = Instant::now();
        for _ in 0..4 {
            let _ = wait_applied(&mut worker, &events, &mut retries, now);
        }
        for expected in ["trade", "quote", "depth snapshot", "depth delta"] {
            assert!(
                matches!(
                    wait_applied(&mut worker, &events, &mut retries, now),
                    AppliedRithmicEvent::Semantic(ProviderSessionEvent::Market {
                        generation,
                        ..
                    }) if generation == active
                ),
                "{expected} reaches the shipping boundary"
            );
        }

        let snapshot = worker
            .try_diagnostics_snapshot()
            .expect("diagnostics remain available")
            .expect("first snapshot publishes");
        assert_eq!(snapshot.counters.trades, 1);
        assert_eq!(snapshot.counters.quotes, 1);
        assert_eq!(snapshot.counters.depth_snapshots, 1);
        assert_eq!(snapshot.counters.depth_deltas, 1);
        assert_eq!(format!("{:?}", snapshot.order_book_state), "Ready");

        worker.stop().expect("diagnostic session stops cleanly");
        drop(worker);
    }

    #[test]
    fn trade_conversion_uses_registry_identity_scales_and_local_ordering() {
        let config = config();
        let mut canonical = CanonicalSessionState::new(&config, generation(7));
        let converted = canonical
            .convert(
                DecodedMarketMessage::Trade(TradeUpdate {
                    identity: identity(),
                    price: 5_100.25,
                    size: 3,
                    aggressor: Some(TradeAggressor::Buy),
                    is_snapshot: false,
                    timestamp: timestamp(),
                    exchange_order_id: None,
                    aggressor_exchange_order_id: None,
                    source_timestamp: None,
                    jop_timestamp: None,
                }),
                11,
                1_700_000_000_999_000_000,
            )
            .expect("trade converts")
            .expect("trade produces an event");

        let MarketEvent::Trade(trade) = converted else {
            panic!("trade input must produce a trade event");
        };
        assert_eq!(trade.metadata.provider_id, PROVIDER_ID);
        assert_eq!(trade.metadata.instrument_id, "future-cme-es-2027-06");
        assert_eq!(trade.metadata.entitlement_id, "rithmic-test-cme");
        assert_eq!(trade.metadata.source_sequence, 11);
        assert_eq!(trade.metadata.session_generation, 7);
        assert_eq!(
            trade.metadata.timestamps.provider_unix_nanos,
            Some(1_700_000_000_123_456_000),
            "the gateway clock publishes as the provider time"
        );
        assert_eq!(
            trade.metadata.timestamps.exchange_unix_nanos, None,
            "a trade without an exchange clock is never given one"
        );
        assert_eq!(trade.trade_id, "rithmic-local-7-11");
        assert_eq!(trade.price, 510_025);
        assert_eq!(trade.quantity, 300);
        assert_eq!(trade.aggressor, AggressorSide::Buy);

        assert_eq!(
            canonical.convert(
                DecodedMarketMessage::Trade(TradeUpdate {
                    identity: identity(),
                    price: 5_100.251,
                    size: 1,
                    aggressor: None,
                    is_snapshot: false,
                    timestamp: timestamp(),
                    exchange_order_id: None,
                    aggressor_exchange_order_id: None,
                    source_timestamp: None,
                    jop_timestamp: None,
                }),
                12,
                1_700_000_001_000_000_000,
            ),
            Ok(None),
            "sub-tick / unrepresentable prices are withheld instead of killing the session"
        );
    }

    #[test]
    fn exchange_nanoseconds_survive_into_published_trades_and_order_levels() {
        let config = config();
        let mut canonical = CanonicalSessionState::new(&config, generation(7));
        let source = SourceTimestamp {
            seconds: 1_700_000_000,
            microseconds: Some(123_455),
            nanoseconds: Some(123_455_789),
        };
        let Some(MarketEvent::Trade(trade)) = canonical
            .convert(
                DecodedMarketMessage::Trade(TradeUpdate {
                    identity: identity(),
                    price: 5_100.25,
                    size: 3,
                    aggressor: Some(TradeAggressor::Sell),
                    is_snapshot: false,
                    exchange_order_id: Some("6400001".to_string()),
                    aggressor_exchange_order_id: Some("6400002".to_string()),
                    timestamp: timestamp(),
                    source_timestamp: Some(source),
                    jop_timestamp: None,
                }),
                1,
                1_700_000_000_999_000_000,
            )
            .expect("trade converts")
        else {
            panic!("trade input must produce a trade event");
        };
        assert_eq!(
            trade.metadata.timestamps,
            QualifiedTimestamp {
                exchange_unix_nanos: Some(1_700_000_000_123_455_789),
                provider_unix_nanos: Some(1_700_000_000_123_456_000),
                received_unix_nanos: 1_700_000_000_999_000_000,
            }
        );

        assert_order_level_timestamps(&mut canonical, source);
    }

    fn assert_order_level_timestamps(
        canonical: &mut CanonicalSessionState,
        source: SourceTimestamp,
    ) {
        let level = DecodedMarketMessage::DepthByOrderSnapshot(DepthByOrderSnapshotMessage::Level(
            crate::DepthByOrderSnapshotLevel {
                identity: identity(),
                sequence_number: None,
                side: DepthByOrderSide::Bid,
                price: 5_100.00,
                orders: vec![crate::DepthByOrderSnapshotOrder {
                    size: 2,
                    priority: 1,
                    exchange_order_id: "bid-1".to_string(),
                }],
            },
        ));
        assert_eq!(canonical.convert(level, 2, 2), Ok(None));
        let complete =
            DecodedMarketMessage::DepthByOrderSnapshot(DepthByOrderSnapshotMessage::Complete {
                outcome: DepthByOrderSnapshotOutcome::Accepted,
                identity: Some(identity()),
                sequence_number: None,
            });
        assert!(matches!(
            canonical.convert(complete, 3, 3),
            Ok(Some(MarketEvent::OrderLevels(OrderLevelEvent::Snapshot(_))))
        ));
        let Some(MarketEvent::OrderLevels(OrderLevelEvent::Update(update))) = canonical
            .convert(
                DecodedMarketMessage::DepthByOrder(crate::DepthByOrderUpdate {
                    identity: identity(),
                    sequence_number: Some(10),
                    mutations: vec![crate::DepthByOrderMutation {
                        kind: crate::DepthByOrderMutationKind::New,
                        side: DepthByOrderSide::Bid,
                        price: 5_100.00,
                        previous_price: None,
                        size: 1,
                        priority: 2,
                        exchange_order_id: "bid-2".to_string(),
                    }],
                    timestamp: Some(timestamp()),
                    source_timestamp: Some(source),
                    jop_timestamp: None,
                }),
                4,
                4,
            )
            .expect("live update converts")
        else {
            panic!("a ready book publishes each live update");
        };
        assert_eq!(
            update.metadata.timestamps.exchange_unix_nanos,
            Some(1_700_000_000_123_455_789)
        );
        assert_eq!(
            update.metadata.timestamps.provider_unix_nanos,
            Some(1_700_000_000_123_456_000)
        );
    }

    #[test]
    fn refused_order_level_snapshot_requests_a_resnapshot_without_failing_the_session() {
        let config = config();
        let mut canonical = CanonicalSessionState::new(&config, generation(7));
        assert_eq!(
            canonical.convert(
                DecodedMarketMessage::DepthByOrderSnapshot(
                    DepthByOrderSnapshotMessage::LevelRejected {
                        identity: Some(identity()),
                        rejection: DepthByOrderSnapshotRejection { code: 7 },
                    }
                ),
                1,
                1,
            ),
            Ok(None)
        );
        assert_eq!(
            canonical.convert(
                DecodedMarketMessage::DepthByOrderSnapshot(DepthByOrderSnapshotMessage::Complete {
                    outcome: DepthByOrderSnapshotOutcome::Accepted,
                    identity: Some(identity()),
                    sequence_number: None,
                }),
                2,
                2,
            ),
            Ok(Some(MarketEvent::OrderLevels(OrderLevelEvent::Reset(
                aeris_market_data::OrderLevelReset {
                    metadata: EventMetadata {
                        provider_id: PROVIDER_ID.to_string(),
                        instrument_id: instrument().descriptor.instrument_id,
                        entitlement_id: instrument().entitlement_id,
                        source_sequence: 2,
                        session_generation: 7,
                        timestamps: QualifiedTimestamp {
                            exchange_unix_nanos: None,
                            provider_unix_nanos: None,
                            received_unix_nanos: 2,
                        },
                    },
                    image: 0,
                    reason: OrderLevelInterruption::SnapshotRefused,
                    resnapshot: true,
                }
            )))),
            "a refused image never publishes; its reset announces the resnapshot"
        );
        assert_eq!(canonical.take_depth_resnapshots(), vec![instrument()]);
    }

    #[test]
    fn refused_order_level_subscription_publishes_one_terminal_reset() {
        let config = config();
        let mut canonical = CanonicalSessionState::new(&config, generation(7));
        canonical.refuse_order_levels(&instrument().descriptor.instrument_id);
        canonical.refuse_order_levels(&instrument().descriptor.instrument_id);
        let resets = canonical
            .take_order_level_resets(3, 3)
            .expect("resets publish");
        let [MarketEvent::OrderLevels(OrderLevelEvent::Reset(reset))] = resets.as_slice() else {
            panic!("one refusal publishes exactly one reset, got {resets:?}");
        };
        assert_eq!(reset.reason, OrderLevelInterruption::SubscriptionRefused);
        assert!(!reset.resnapshot, "a refused subscription is not retried");
        assert_eq!(
            canonical.take_depth_resnapshots(),
            Vec::<RithmicProviderInstrument>::new()
        );
        assert_eq!(canonical.take_order_level_resets(4, 4), Ok(Vec::new()));
    }

    #[test]
    fn a_removed_order_level_book_is_released_and_re_added_above_its_image() {
        let config = config();
        let mut canonical = CanonicalSessionState::new(&config, generation(7));
        let snapshot = |canonical: &mut CanonicalSessionState, ordinal| {
            canonical
                .convert(
                    DecodedMarketMessage::DepthByOrderSnapshot(DepthByOrderSnapshotMessage::Level(
                        crate::DepthByOrderSnapshotLevel {
                            identity: identity(),
                            sequence_number: None,
                            side: DepthByOrderSide::Bid,
                            price: 5_100.00,
                            orders: vec![crate::DepthByOrderSnapshotOrder {
                                size: 2,
                                priority: 1,
                                exchange_order_id: "bid-1".to_string(),
                            }],
                        },
                    )),
                    ordinal,
                    1,
                )
                .expect("level converts");
            let Ok(Some(MarketEvent::OrderLevels(OrderLevelEvent::Snapshot(image)))) = canonical
                .convert(
                    DecodedMarketMessage::DepthByOrderSnapshot(
                        DepthByOrderSnapshotMessage::Complete {
                            outcome: DepthByOrderSnapshotOutcome::Accepted,
                            identity: Some(identity()),
                            sequence_number: None,
                        },
                    ),
                    ordinal + 1,
                    1,
                )
            else {
                panic!("a completed snapshot publishes its image");
            };
            image.image
        };
        assert_eq!(snapshot(&mut canonical, 1), 1);
        canonical.remove_instrument(&instrument().descriptor.instrument_id);
        let released = canonical
            .take_order_level_resets(3, 3)
            .expect("the release publishes");
        let [MarketEvent::OrderLevels(OrderLevelEvent::Reset(reset))] = released.as_slice() else {
            panic!("a removed order-level book publishes one release, got {released:?}");
        };
        assert_eq!(
            (reset.image, reset.reason, reset.resnapshot),
            (1, OrderLevelInterruption::Released, false)
        );
        assert_eq!(canonical.take_order_level_resets(4, 4), Ok(Vec::new()));
        canonical
            .add_instrument(instrument())
            .expect("the instrument is added again");
        assert_eq!(snapshot(&mut canonical, 5), 2);
    }

    #[test]
    fn unattributed_completion_with_several_owed_books_disables_them_instead_of_guessing() {
        let mut second = instrument();
        second.descriptor.instrument_id = "future-cme-nq-2027-06".to_string();
        second.descriptor.provider_symbol = "NQM7".to_string();
        let config = RithmicProviderConfig::try_new(
            crate::RITHMIC_APPLICATION_NAME,
            "0.1.0",
            RithmicSessionLimits::default(),
            Duration::from_secs(30),
            vec![instrument(), second],
        )
        .expect("two-book configuration validates");
        let mut canonical = CanonicalSessionState::new(&config, generation(7));
        let anonymous =
            DecodedMarketMessage::DepthByOrderSnapshot(DepthByOrderSnapshotMessage::Complete {
                outcome: DepthByOrderSnapshotOutcome::Accepted,
                identity: None,
                sequence_number: None,
            });
        assert_eq!(canonical.convert(anonymous.clone(), 1, 1), Ok(None));
        assert_eq!(
            canonical.take_depth_resnapshots(),
            Vec::<RithmicProviderInstrument>::new()
        );
        let level = DecodedMarketMessage::DepthByOrderSnapshot(DepthByOrderSnapshotMessage::Level(
            crate::DepthByOrderSnapshotLevel {
                identity: identity(),
                sequence_number: None,
                side: DepthByOrderSide::Bid,
                price: 5_100.00,
                orders: vec![crate::DepthByOrderSnapshotOrder {
                    size: 2,
                    priority: 1,
                    exchange_order_id: "bid-1".to_string(),
                }],
            },
        ));
        assert_eq!(canonical.convert(level, 2, 2), Ok(None));
        assert_eq!(
            canonical.convert(
                DecodedMarketMessage::DepthByOrderSnapshot(DepthByOrderSnapshotMessage::Complete {
                    outcome: DepthByOrderSnapshotOutcome::Accepted,
                    identity: Some(identity()),
                    sequence_number: None,
                }),
                3,
                3,
            ),
            Ok(None),
            "a disabled book never publishes an order-level image"
        );
        assert_eq!(canonical.convert(anonymous, 4, 4), Ok(None));
    }

    #[test]
    fn pending_subscription_accepts_market_data_before_provider_acknowledgement() {
        let empty = RithmicProviderConfig::try_new(
            crate::RITHMIC_APPLICATION_NAME,
            "0.1.0",
            RithmicSessionLimits::default(),
            Duration::from_secs(30),
            Vec::new(),
        )
        .expect("empty dynamic catalog config validates");
        let mut canonical = CanonicalSessionState::new(&empty, generation(9));
        canonical
            .add_instrument(instrument())
            .expect("pending instrument installs before subscribe");

        let event = canonical
            .convert(
                DecodedMarketMessage::Trade(TradeUpdate {
                    identity: identity(),
                    price: 5_100.25,
                    size: 1,
                    aggressor: None,
                    is_snapshot: false,
                    timestamp: timestamp(),
                    exchange_order_id: None,
                    aggressor_exchange_order_id: None,
                    source_timestamp: None,
                    jop_timestamp: None,
                }),
                1,
                1_700_000_000_999_000_000,
            )
            .expect("market-before-ack converts")
            .expect("trade produces an event");
        assert!(matches!(event, MarketEvent::Trade(_)));
    }

    fn assert_bid_only(event: &MarketEvent) {
        assert!(matches!(
            event,
            MarketEvent::Quote(TopOfBookQuote {
                bid: Some(_),
                ask: None,
                ..
            })
        ));
    }

    #[test]
    fn quote_conversion_preserves_unchanged_and_cleared_sides() {
        let config = config();
        let mut canonical = CanonicalSessionState::new(&config, generation(3));
        let bid = QuoteLevel {
            price: 5_100.25,
            size: 2,
            orders: Some(1),
            implied_size: None,
        };
        let ask = QuoteLevel {
            price: 5_100.50,
            size: 4,
            orders: Some(2),
            implied_size: None,
        };
        let partial = canonical
            .convert(
                quote(QuoteSideUpdate::Value(bid), QuoteSideUpdate::Unchanged),
                1,
                1,
            )
            .expect("partial quote converts")
            .expect("partial quote publishes replacement BBO state");
        assert_bid_only(&partial);
        let both = canonical
            .convert(
                quote(QuoteSideUpdate::Unchanged, QuoteSideUpdate::Value(ask)),
                2,
                2,
            )
            .expect("quote converts")
            .expect("both sides produce a quote");
        assert!(matches!(
            both,
            MarketEvent::Quote(TopOfBookQuote {
                bid: Some(aeris_market_data::QuoteLevel {
                    price: 510_025,
                    quantity: Some(200),
                    order_count: Some(1),
                }),
                ask: Some(aeris_market_data::QuoteLevel {
                    price: 510_050,
                    quantity: Some(400),
                    order_count: Some(2),
                }),
                ..
            })
        ));
        let cleared = canonical
            .convert(
                quote(QuoteSideUpdate::Unchanged, QuoteSideUpdate::Cleared),
                3,
                3,
            )
            .expect("clear converts")
            .expect("clear publishes replacement BBO state");
        assert_bid_only(&cleared);
    }

    fn quote(bid: QuoteSideUpdate, ask: QuoteSideUpdate) -> DecodedMarketMessage {
        DecodedMarketMessage::Quote(QuoteUpdate {
            identity: identity(),
            bid,
            ask,
            is_snapshot: false,
            timestamp: timestamp(),
        })
    }

    fn quote_side(price: f64, size: u32) -> QuoteSideUpdate {
        QuoteSideUpdate::Value(QuoteLevel {
            price,
            size,
            orders: Some(1),
            implied_size: None,
        })
    }

    /// A futures book in pre-open is crossed; it must not end the session
    /// that serves every chart, and the next representable quote publishes.
    #[test]
    fn crossed_pre_open_quote_is_withheld_and_the_next_quote_publishes() {
        let config = config();
        let mut canonical = CanonicalSessionState::new(&config, generation(3));
        assert_eq!(
            canonical.convert(
                quote(quote_side(5_100.50, 2), quote_side(5_100.25, 4)),
                1,
                1
            ),
            Ok(None)
        );
        let Some(MarketEvent::Quote(published)) = canonical
            .convert(
                quote(QuoteSideUpdate::Unchanged, quote_side(5_100.75, 4)),
                2,
                2,
            )
            .expect("uncrossed quote converts")
        else {
            panic!("an uncrossed quote must publish");
        };
        assert_eq!(published.bid.map(|level| level.price), Some(510_050));
        assert_eq!(published.ask.map(|level| level.price), Some(510_075));
    }

    #[test]
    fn zero_size_and_non_positive_frames_do_not_fail_the_session() {
        let config = config();
        let mut canonical = CanonicalSessionState::new(&config, generation(4));
        assert_eq!(
            canonical.convert(
                DecodedMarketMessage::Trade(TradeUpdate {
                    identity: identity(),
                    price: 5_100.25,
                    size: 0,
                    aggressor: None,
                    is_snapshot: true,
                    timestamp: timestamp(),
                    exchange_order_id: None,
                    aggressor_exchange_order_id: None,
                    source_timestamp: None,
                    jop_timestamp: None,
                }),
                1,
                1,
            ),
            Ok(None)
        );
        assert_eq!(
            canonical.convert(quote(quote_side(-0.25, 2), quote_side(0.25, 4)), 2, 2),
            Ok(None)
        );
        let Some(MarketEvent::Quote(published)) = canonical
            .convert(
                quote(quote_side(5_100.25, 0), quote_side(5_100.50, 4)),
                3,
                3,
            )
            .expect("zero-size side converts")
        else {
            panic!("a quote with one liquid side must publish");
        };
        assert_eq!(published.bid, None, "a zero-size side has no liquidity");
        assert_eq!(published.ask.map(|level| level.price), Some(510_050));
    }

    /// Order levels are published unfiltered: a pre-open book is legitimately
    /// crossed, and withholding any update would break continuity.
    fn buffer_crossed_image(canonical: &mut CanonicalSessionState) {
        for (ordinal, (side, price, order_id)) in [
            (DepthByOrderSide::Bid, 5_100.50, "bid-1"),
            (DepthByOrderSide::Ask, 5_100.25, "ask-1"),
        ]
        .into_iter()
        .enumerate()
        {
            let ordinal = u64::try_from(ordinal).expect("small ordinal") + 1;
            assert_eq!(
                canonical.convert(
                    DecodedMarketMessage::DepthByOrderSnapshot(DepthByOrderSnapshotMessage::Level(
                        crate::DepthByOrderSnapshotLevel {
                            identity: identity(),
                            sequence_number: None,
                            side,
                            price,
                            orders: vec![crate::DepthByOrderSnapshotOrder {
                                size: 2,
                                priority: ordinal,
                                exchange_order_id: order_id.to_string(),
                            }],
                        }
                    )),
                    ordinal,
                    1,
                ),
                Ok(None)
            );
        }
    }

    #[test]
    fn crossed_order_level_image_publishes_every_resting_order() {
        let config = config();
        let mut canonical = CanonicalSessionState::new(&config, generation(5));
        buffer_crossed_image(&mut canonical);
        assert_eq!(
            canonical
                .convert(
                    DecodedMarketMessage::DepthByOrderSnapshot(
                        DepthByOrderSnapshotMessage::Complete {
                            outcome: DepthByOrderSnapshotOutcome::Accepted,
                            identity: Some(identity()),
                            sequence_number: None,
                        }
                    ),
                    3,
                    1,
                )
                .map(|event| match event {
                    Some(MarketEvent::OrderLevels(OrderLevelEvent::Snapshot(image))) => {
                        image.orders.len()
                    }
                    _ => 0,
                }),
            Ok(2),
            "a crossed pre-open image publishes, not a session failure"
        );
        let Some(MarketEvent::OrderLevels(OrderLevelEvent::Update(update))) = canonical
            .convert(
                DecodedMarketMessage::DepthByOrder(crate::DepthByOrderUpdate {
                    identity: identity(),
                    sequence_number: Some(10),
                    mutations: vec![crate::DepthByOrderMutation {
                        kind: crate::DepthByOrderMutationKind::Delete,
                        side: DepthByOrderSide::Bid,
                        price: 5_100.50,
                        previous_price: None,
                        size: 0,
                        priority: 1,
                        exchange_order_id: "bid-1".to_string(),
                    }],
                    timestamp: Some(timestamp()),
                    source_timestamp: None,
                    jop_timestamp: None,
                }),
                4,
                2,
            )
            .expect("live update applies to the retained image")
        else {
            panic!("the live update must publish");
        };
        assert_eq!(
            update.changes,
            [OrderLevelChange::Delete {
                order_id: "bid-1".to_string(),
                side: BookSide::Bid,
                price: 510_050,
            }]
        );
    }

    fn price_level_frame(
        kind: OrderBookUpdateKind,
        bids: &[(f64, u32)],
        asks: &[(f64, u32)],
    ) -> DecodedMarketMessage {
        let levels = |levels: &[(f64, u32)]| {
            levels
                .iter()
                .map(|(price, size)| crate::OrderBookLevel {
                    price: *price,
                    size: *size,
                    orders: Some(1),
                    implied_size: None,
                })
                .collect::<Vec<_>>()
        };
        DecodedMarketMessage::OrderBook(OrderBookUpdate {
            identity: identity(),
            kind,
            present_sides: OrderBookSides {
                bids: !bids.is_empty(),
                asks: !asks.is_empty(),
            },
            bids: levels(bids),
            asks: levels(asks),
            timestamp: Some(timestamp()),
        })
    }

    type Sides = (Vec<(i64, i64)>, Vec<(i64, i64)>);

    fn published_depth(
        event: Result<Option<MarketEvent>, (ProviderInvalidationReason, RetryDisposition)>,
    ) -> Sides {
        let Ok(Some(MarketEvent::DepthSnapshot(depth))) = event else {
            panic!("an authoritative aggregate change publishes depth, got {event:?}");
        };
        let side = |levels: &[DepthLevel]| {
            levels
                .iter()
                .map(|level| (level.price, level.quantity))
                .collect::<Vec<_>>()
        };
        (side(&depth.bids), side(&depth.asks))
    }

    /// Aggregate depth comes from the provider's price-level stream, never
    /// from order levels, in the observed image-then-upsert shape.
    #[test]
    fn price_level_frames_build_the_aggregate_book_and_withhold_crossed_images() {
        use OrderBookUpdateKind::{Begin, Clear, End, Snapshot, Solo};
        let config = config();
        let mut canonical = CanonicalSessionState::new(&config, generation(5));
        assert_eq!(
            canonical.convert(price_level_frame(Solo, &[(5_100.0, 1)], &[]), 1, 1),
            Ok(None),
            "no update applies before the first image"
        );
        assert_eq!(
            published_depth(canonical.convert(
                price_level_frame(Snapshot, &[(5_100.0, 5), (5_099.75, 7)], &[(5_100.25, 3)]),
                2,
                2
            )),
            (vec![(510_000, 500), (509_975, 700)], vec![(510_025, 300)])
        );
        assert_eq!(
            published_depth(canonical.convert(price_level_frame(Solo, &[(5_100.0, 0)], &[]), 3, 3)),
            (vec![(509_975, 700)], vec![(510_025, 300)]),
            "a zero size removes the level"
        );
        assert_eq!(
            canonical.convert(price_level_frame(Begin, &[], &[(5_100.25, 0)]), 4, 4),
            Ok(None),
            "an open group publishes nothing"
        );
        assert_eq!(
            published_depth(canonical.convert(price_level_frame(End, &[], &[(5_100.5, 2)]), 5, 5)),
            (vec![(509_975, 700)], vec![(510_050, 200)])
        );
        assert_eq!(
            canonical.convert(price_level_frame(Solo, &[(5_100.75, 1)], &[]), 6, 6),
            Ok(None),
            "a crossed image is withheld, not a session failure"
        );
        assert_eq!(
            published_depth(canonical.convert(price_level_frame(Clear, &[], &[]), 7, 7)),
            (vec![], vec![])
        );
        assert_eq!(
            canonical.convert(price_level_frame(End, &[(5_100.0, 1)], &[]), 8, 8),
            Err((
                ProviderInvalidationReason::SequenceGap,
                RetryDisposition::Transient
            )),
            "a broken group replaces the session to rebuild the image"
        );
    }

    #[test]
    fn an_instrument_without_order_level_demand_keeps_no_order_level_book() {
        let mut quiet = instrument();
        quiet.order_levels = false;
        let config = RithmicProviderConfig::try_new(
            crate::RITHMIC_APPLICATION_NAME,
            "0.1.0",
            RithmicSessionLimits::default(),
            Duration::from_secs(30),
            vec![quiet],
        )
        .expect("configuration validates");
        let mut canonical = CanonicalSessionState::new(&config, generation(5));
        assert_eq!(
            published_depth(canonical.convert(
                price_level_frame(OrderBookUpdateKind::Snapshot, &[(5_100.0, 5)], &[]),
                1,
                1
            )),
            (vec![(510_000, 500)], vec![])
        );
        assert_eq!(
            canonical.convert(
                DecodedMarketMessage::DepthByOrderSnapshot(DepthByOrderSnapshotMessage::Complete {
                    outcome: DepthByOrderSnapshotOutcome::Accepted,
                    identity: Some(identity()),
                    sequence_number: None,
                }),
                2,
                2,
            ),
            Ok(None),
            "stale or unsubscribed order-level frames are ignored instead of killing the session"
        );
    }

    #[test]
    fn driver_fences_stop_to_the_exact_active_generation() {
        let task: Arc<SessionTask> = Arc::new(|_, _, _, stop, _, _, _| {
            while !stop.load(Ordering::Acquire) {
                thread::yield_now();
            }
        });
        let (mut driver, _events) =
            RithmicProviderDriver::with_task(config(), callback_limits(4, 4_096), task);
        assert_eq!(
            driver.start_session(generation(1), &[]),
            Err(RithmicProviderDriverError::InvalidCredentials)
        );
        let credentials = credentials();
        driver
            .start_session(generation(1), credentials.as_bytes())
            .expect("session starts");
        assert_eq!(
            driver.stop_session(generation(2)),
            Err(RithmicProviderDriverError::StaleGeneration)
        );
        driver
            .stop_session(generation(1))
            .expect("owning generation stops");
    }

    #[test]
    fn driver_stop_aborts_an_unresponsive_socket_after_the_grace_period() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind local abort fixture");
        let client = TcpStream::connect(listener.local_addr().expect("read fixture address"))
            .expect("connect local abort fixture");
        let (server, _) = listener.accept().expect("accept local abort fixture");
        let server = Arc::new(Mutex::new(Some(server)));
        let (ready_tx, ready_rx) = sync_channel(1);
        let task_server = Arc::clone(&server);
        let task: Arc<SessionTask> = Arc::new(move |_, _, _, _, abort, _, _| {
            let stream = Arc::new(
                task_server
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .take()
                    .expect("fixture stream is used once"),
            );
            abort
                .register(Arc::clone(&stream))
                .expect("register active fixture socket");
            stream
                .set_read_timeout(Some(Duration::from_millis(100)))
                .expect("fixture read polls");
            ready_tx.send(()).expect("publish fixture readiness");
            let mut byte = [0_u8; 1];
            // Session reads poll like `DeadlineTcpStream`, so the abort's
            // shutdown ends them within one interval.
            while (&*stream).read(&mut byte).is_err_and(|error| {
                matches!(
                    error.kind(),
                    std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
                )
            }) {}
        });
        let (mut driver, _events) =
            RithmicProviderDriver::with_task(config(), callback_limits(4, 4_096), task);
        let credentials = credentials();
        driver
            .start_session(generation(8), credentials.as_bytes())
            .expect("session starts");
        ready_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("fixture reaches blocking read");

        let (stopped_tx, stopped_rx) = sync_channel(1);
        let started = Instant::now();
        let stopper = thread::spawn(move || {
            let result = driver.stop_session(generation(8));
            let _ = stopped_tx.send(result);
        });
        let stop_result = stopped_rx.recv_timeout(SESSION_STOP_GRACE + Duration::from_secs(1));
        let elapsed = started.elapsed();
        drop(client);
        stopper.join().expect("stopper thread joins");
        assert_eq!(stop_result, Ok(Ok(())));
        assert!(elapsed >= SESSION_STOP_GRACE);
        assert!(elapsed < Duration::from_secs(2));
    }

    fn full_subscription() -> RithmicReadOnlySubscription {
        use RithmicDataFamily::{OrderBook, Quotes, Trades};
        RithmicReadOnlySubscription::try_new([Trades, Quotes, OrderBook])
            .expect("read-only selection validates")
    }

    #[test]
    fn subscription_rejects_empty_and_keeps_streams_independent() {
        use RithmicDataFamily::{OrderBook, Quotes, Trades};
        assert_eq!(
            RithmicReadOnlySubscription::try_new([]),
            Err(crate::ProtocolError::EmptyMarketDataSelection)
        );
        for families in [
            &[Trades][..],
            &[Quotes],
            &[OrderBook],
            &[Trades, Quotes],
            &[Trades, OrderBook],
            &[Quotes, OrderBook],
            &[Trades, Quotes, OrderBook],
            &[Quotes, Quotes],
        ] {
            let subscription =
                RithmicReadOnlySubscription::try_new(families.iter().copied()).expect("nonempty");
            assert_eq!(subscription.trades(), families.contains(&Trades));
            assert_eq!(subscription.quotes(), families.contains(&Quotes));
            assert_eq!(subscription.order_book(), families.contains(&OrderBook));
            let fallback = subscription.level_one_fallback();
            assert_eq!(
                fallback.is_some(),
                families.contains(&OrderBook)
                    && (families.contains(&Quotes) || families.contains(&Trades))
            );
            if let Some(level_one) = fallback {
                assert_eq!(level_one.trades(), subscription.trades());
                assert_eq!(level_one.quotes(), subscription.quotes());
                assert!(!level_one.order_book());
            }
        }
    }

    fn search(search_generation: usize) -> RithmicSymbolSearch {
        RithmicSymbolSearch::try_new(
            NonZeroUsize::new(search_generation).expect("search generation is nonzero"),
            "ES",
            crate::SymbolSearchCollectionRequest {
                exchange: Some("CME".to_string()),
                product_code: None,
                maximum_results: nonzero(16),
            },
            Some(InstrumentType::Future),
            SearchPattern::Contains,
        )
        .expect("search validates")
    }

    #[test]
    fn catalog_commands_validate_bounds_and_redact_provider_text() {
        let search = search(1);
        let search_debug = format!("{search:?}");
        assert!(search_debug.contains("[REDACTED]"));
        assert!(!search_debug.contains("ES"));
        assert!(!search_debug.contains("CME"));
        assert_eq!(
            RithmicSymbolSearch::try_new(
                NonZeroUsize::MIN,
                "x".repeat(MAXIMUM_IDENTITY_BYTES + 1),
                crate::SymbolSearchCollectionRequest {
                    exchange: None,
                    product_code: None,
                    maximum_results: nonzero(1),
                },
                None,
                SearchPattern::Equals,
            ),
            Err(RithmicProviderCommandError::InvalidRequest)
        );
        assert_eq!(
            RithmicSymbolSearch::try_new(
                NonZeroUsize::MIN,
                "ES",
                crate::SymbolSearchCollectionRequest {
                    exchange: None,
                    product_code: None,
                    maximum_results: nonzero(MAXIMUM_INSTRUMENTS + 1),
                },
                None,
                SearchPattern::Equals,
            ),
            Err(RithmicProviderCommandError::InvalidRequest)
        );

        let selection = RithmicInstrumentSelection::try_new(
            NonZeroUsize::MIN,
            NonZeroUsize::MIN,
            "ESM7",
            "CME",
            "private-entitlement",
            full_subscription(),
        )
        .expect("selection validates");
        let selection_debug = format!("{selection:?}");
        assert!(selection_debug.contains("[REDACTED]"));
        assert!(!selection_debug.contains("ESM7"));
        assert!(!selection_debug.contains("private-entitlement"));
        assert_eq!(market_data_exchange("CME-Delayed"), "CME");
        assert_eq!(market_data_exchange("CME"), "CME");
        assert_eq!(
            RithmicInstrumentSelection::try_new(
                NonZeroUsize::MIN,
                NonZeroUsize::MIN,
                "ESM7",
                "CME",
                "entitlement",
                RithmicReadOnlySubscription::EMPTY,
            ),
            Err(RithmicProviderCommandError::InvalidRequest)
        );
    }

    #[test]
    fn delayed_catalog_selection_preserves_entitlement_while_using_the_base_market_venue() {
        let entitlement_id = "rithmic-test:CME-Delayed:MNQU6";
        let selection = RithmicInstrumentSelection::try_new(
            NonZeroUsize::MIN,
            NonZeroUsize::MIN,
            "MNQU6",
            "CME-Delayed",
            entitlement_id,
            full_subscription(),
        )
        .expect("delayed selection validates");
        let selected = selected_instrument(
            &selection,
            InstrumentReference {
                symbol: "MNQU6".to_string(),
                exchange: "CME".to_string(),
                exchange_symbol: None,
                name: Some("Micro E-mini Nasdaq-100".to_string()),
                product_code: Some("MNQ".to_string()),
                instrument_type: Some("FUTURE".to_string()),
                underlying_symbol: None,
                expiration_date: None,
                currency: Some("USD".to_string()),
                price_display_format: None,
                minimum_price_change: Some(0.25),
                single_point_value: Some(2.0),
                price_precision: Some(2),
            },
        )
        .expect("base-venue reference installs");

        assert_eq!(selected.descriptor.venue_id, "CME");
        assert_eq!(
            selected.descriptor.display_symbol, "MNQU6",
            "the long reference name never becomes the label"
        );
        assert_eq!(selected.descriptor.price_increment, Some(25));
        let terms = selected
            .descriptor
            .contract
            .as_ref()
            .expect("reference terms");
        assert_eq!(terms.currency.as_deref(), Some("USD"));
        assert_eq!(terms.point_value, Some((2, 0)));
        assert_eq!(
            terms.instrument_class,
            Some(aeris_instruments::InstrumentClass::Future)
        );
        assert_eq!(selected.entitlement_id, entitlement_id);
        let callback = RithmicCatalogEvent::SelectionInstalled {
            session_generation: generation(1),
            selection_generation: NonZeroUsize::MIN,
            instrument: selected.descriptor,
            entitlement_id: selected.entitlement_id,
        };
        let debug = format!("{callback:?}");
        assert!(debug.contains("[REDACTED]"));
        assert!(!debug.contains("MNQU6"));
        assert!(!debug.contains("CME-Delayed"));
        assert!(!debug.contains(entitlement_id));
    }

    #[test]
    fn active_session_command_queue_is_bounded_generation_fenced_and_closed_on_stop() {
        let task_started = Arc::new(Barrier::new(2));
        let session_started = Arc::clone(&task_started);
        let task: Arc<SessionTask> = Arc::new(move |_, _, _, stop, _, _, _| {
            session_started.wait();
            while !stop.load(Ordering::Acquire) {
                thread::yield_now();
            }
        });
        let (mut driver, events) =
            RithmicProviderDriver::with_task(config(), callback_limits(16, 64 * 1_024), task);
        let credentials = credentials();
        driver
            .start_session(generation(11), credentials.as_bytes())
            .expect("session starts");
        task_started.wait();

        assert_eq!(
            events.search_symbols(generation(10), search(1)),
            Err(RithmicProviderCommandError::StaleGeneration)
        );
        for command_generation in 1..=SESSION_COMMAND_CAPACITY {
            events
                .search_symbols(generation(11), search(command_generation))
                .expect("bounded command queues");
        }
        assert_eq!(
            events.search_symbols(generation(11), search(SESSION_COMMAND_CAPACITY + 1)),
            Err(RithmicProviderCommandError::QueueFull)
        );

        driver
            .stop_session(generation(11))
            .expect("active command path stops");
        assert_eq!(
            events.search_symbols(generation(11), search(12)),
            Err(RithmicProviderCommandError::SessionUnavailable)
        );
    }

    #[test]
    fn session_timing_snapshot_is_exact_generation_bounded_and_immutable() {
        let timing_recorded = Arc::new(Barrier::new(2));
        let task_recorded = Arc::clone(&timing_recorded);
        let task: Arc<SessionTask> = Arc::new(move |config, _, _, stop, _, _, emitter| {
            assert!(emitter.record_timing(
                Duration::from_secs(10),
                config.session_limits.response_timeout,
                config.message_silence_timeout,
            ));
            assert!(!emitter.record_timing(
                Duration::from_secs(11),
                config.session_limits.response_timeout,
                config.message_silence_timeout,
            ));
            task_recorded.wait();
            while !stop.load(Ordering::Acquire) {
                thread::yield_now();
            }
        });
        let expected_config = config();
        let expected_response_timeout = expected_config.session_limits.response_timeout;
        let expected_message_timeout = expected_config.message_silence_timeout;
        let (mut driver, events) =
            RithmicProviderDriver::with_task(expected_config, callback_limits(4, 4_096), task);
        let credentials = credentials();
        driver
            .start_session(generation(21), credentials.as_bytes())
            .expect("session starts");
        timing_recorded.wait();

        assert_eq!(events.session_timing(generation(20)), None);
        assert_eq!(
            events.session_timing(generation(21)),
            Some(RithmicSessionTiming {
                generation: generation(21),
                heartbeat_interval: Duration::from_secs(10),
                response_timeout: expected_response_timeout,
                message_silence_timeout: expected_message_timeout,
            })
        );
        driver
            .stop_session(generation(21))
            .expect("timing session stops");
        assert_eq!(
            events
                .session_timing(generation(21))
                .map(|timing| timing.heartbeat_interval),
            Some(Duration::from_secs(10))
        );
    }

    #[test]
    fn invalid_timing_snapshot_fails_closed() {
        let task: Arc<SessionTask> = Arc::new(|config, _, _, _, _, _, emitter| {
            assert!(!emitter.record_timing(
                Duration::ZERO,
                config.session_limits.response_timeout,
                config.message_silence_timeout,
            ));
        });
        let (mut driver, events) =
            RithmicProviderDriver::with_task(config(), callback_limits(4, 4_096), task);
        let credentials = credentials();
        driver
            .start_session(generation(22), credentials.as_bytes())
            .expect("session starts");
        driver
            .stop_session(generation(22))
            .expect("timing session stops");
        assert_eq!(events.session_timing(generation(22)), None);
    }

    #[test]
    fn overlapping_provider_search_is_rejected_without_invalidating_the_session() {
        assert_eq!(
            search_command_failure(RithmicSessionError::RequestInFlight),
            Ok(RithmicCatalogRejection::SearchRejected)
        );
        assert_eq!(
            search_command_failure(RithmicSessionError::Transport),
            Err((
                ProviderInvalidationReason::Transport,
                RetryDisposition::Transient,
            ))
        );
    }

    fn catalog_symbols() -> CollectedSymbols {
        CollectedSymbols {
            results: vec![SymbolSearchResult {
                symbol: "ESM7".to_string(),
                exchange: "CME".to_string(),
                name: Some("E-mini S&P 500".to_string()),
                product_code: Some("ES".to_string()),
                instrument_type: Some("FUTURE".to_string()),
                expiration_date: Some("202706".to_string()),
            }],
            duplicate_count: 0,
        }
    }

    #[test]
    fn catalog_callbacks_are_bounded_generation_fenced_and_redacted() {
        let producer_done = Arc::new(Barrier::new(2));
        let task_done = Arc::clone(&producer_done);
        let send_results = Arc::new(Mutex::new(None));
        let task_results = Arc::clone(&send_results);
        let task: Arc<SessionTask> = Arc::new(move |_, generation, _, _, _, _, emitter| {
            let symbols = catalog_symbols();
            let first = emitter.send_catalog(RithmicCatalogEvent::SearchCompleted {
                session_generation: generation,
                search_generation: NonZeroUsize::MIN,
                symbols: symbols.clone(),
            });
            let second = emitter.send_catalog(RithmicCatalogEvent::SearchCompleted {
                session_generation: generation,
                search_generation: nonzero(2),
                symbols,
            });
            *task_results
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((first, second));
            task_done.wait();
        });
        let (mut driver, events) =
            RithmicProviderDriver::with_task(config(), callback_limits(1, 64 * 1_024), task);
        let credentials = credentials();
        driver
            .start_session(generation(12), credentials.as_bytes())
            .expect("session starts");
        producer_done.wait();
        assert_eq!(
            *send_results
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            Some((true, false))
        );

        let deadline = Instant::now() + Duration::from_secs(1);
        let catalog = loop {
            if let Some(catalog) = events.try_recv_catalog() {
                break catalog;
            }
            assert!(Instant::now() < deadline, "catalog callback timed out");
            thread::yield_now();
        };
        assert_eq!(catalog.generation, generation(12));
        let debug = format!("{catalog:?}");
        assert!(debug.contains("result_count"));
        assert!(!debug.contains("ESM7"));
        assert!(!debug.contains("E-mini"));
        assert_eq!(
            wait_event(&events).event,
            ProviderSessionEvent::Invalidated {
                generation: Some(generation(12)),
                reason: ProviderInvalidationReason::QueueOverflow,
            }
        );
        driver
            .stop_session(generation(12))
            .expect("finished catalog producer joins");
    }

    #[test]
    fn panicked_session_task_latches_terminal_invalidation() {
        let task: Arc<SessionTask> = Arc::new(|_, _, _, _, _, _, _| {
            panic!("controlled session task panic");
        });
        let (mut driver, events) =
            RithmicProviderDriver::with_task(config(), callback_limits(2, 4_096), task);
        let credentials = credentials();
        driver
            .start_session(generation(3), credentials.as_bytes())
            .expect("session starts");

        let terminal = wait_event(&events);
        assert_eq!(terminal.generation, generation(3));
        assert_eq!(
            terminal.event,
            ProviderSessionEvent::Invalidated {
                generation: Some(generation(3)),
                reason: ProviderInvalidationReason::MalformedMessage,
            }
        );
        assert_eq!(terminal.retry, Some(RetryDisposition::Terminal));
        driver
            .stop_session(generation(3))
            .expect("panicked task is joined after invalidation");
    }

    #[test]
    fn callback_queue_latches_item_overflow_after_accepted_work() {
        let producer_done = Arc::new(Barrier::new(2));
        let task_done = Arc::clone(&producer_done);
        let send_results = Arc::new(Mutex::new(None));
        let task_results = Arc::clone(&send_results);
        let task: Arc<SessionTask> = Arc::new(move |_, _, _, _, _, _, emitter| {
            let first = emitter.send(ProviderSessionEvent::DiscoveryStarted);
            let second = emitter.send(ProviderSessionEvent::DiscoveryStarted);
            *task_results
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((first, second));
            task_done.wait();
        });
        let (mut driver, events) =
            RithmicProviderDriver::with_task(config(), callback_limits(1, 4_096), task);
        let credentials = credentials();
        driver
            .start_session(generation(4), credentials.as_bytes())
            .expect("session starts");
        producer_done.wait();
        assert_eq!(
            *send_results
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            Some((true, false))
        );

        let accepted = wait_event(&events);
        assert_eq!(accepted.generation, generation(4));
        assert_eq!(accepted.event, ProviderSessionEvent::DiscoveryStarted);
        assert_eq!(accepted.retry, None);
        let terminal = wait_event(&events);
        assert_eq!(terminal.generation, generation(4));
        assert_eq!(
            terminal.event,
            ProviderSessionEvent::Invalidated {
                generation: Some(generation(4)),
                reason: ProviderInvalidationReason::QueueOverflow,
            }
        );
        assert_eq!(terminal.retry, Some(RetryDisposition::Transient));
        assert_eq!(events.try_recv(), None);
        driver
            .stop_session(generation(4))
            .expect("finished session is joined");
    }

    #[test]
    fn callback_queue_fails_closed_on_byte_or_generation_bounds() {
        let byte_task: Arc<SessionTask> = Arc::new(|_, _, _, _, _, _, emitter| {
            assert!(!emitter.send(ProviderSessionEvent::DiscoveryStarted));
        });
        let (mut byte_driver, byte_events) =
            RithmicProviderDriver::with_task(config(), callback_limits(2, 1), byte_task);
        let credentials = credentials();
        byte_driver
            .start_session(generation(6), credentials.as_bytes())
            .expect("session starts");
        assert_eq!(
            wait_event(&byte_events).event,
            ProviderSessionEvent::Invalidated {
                generation: Some(generation(6)),
                reason: ProviderInvalidationReason::QueueOverflow,
            }
        );
        byte_driver
            .stop_session(generation(6))
            .expect("finished session is joined");

        let generation_task: Arc<SessionTask> = Arc::new(|_, _, _, _, _, _, emitter| {
            assert!(!emitter.send(ProviderSessionEvent::AuthenticationChanged {
                generation: generation(8),
                state: AuthenticationState::Accepted,
            }));
        });
        let (mut generation_driver, generation_events) =
            RithmicProviderDriver::with_task(config(), callback_limits(2, 4_096), generation_task);
        generation_driver
            .start_session(generation(7), credentials.as_bytes())
            .expect("session starts");
        let terminal = wait_event(&generation_events);
        assert_eq!(terminal.generation, generation(7));
        assert_eq!(
            terminal.event,
            ProviderSessionEvent::Invalidated {
                generation: Some(generation(7)),
                reason: ProviderInvalidationReason::MalformedMessage,
            }
        );
        assert_eq!(terminal.retry, Some(RetryDisposition::Terminal));
        generation_driver
            .stop_session(generation(7))
            .expect("finished session is joined");
    }

    #[test]
    fn synchronous_retry_start_failure_rearms_exact_new_generation() {
        let mut retries = RithmicRetryScheduler::default();
        let now = Instant::now();
        let failed = RithmicProviderRuntimeState::RecoveryRequired {
            generation: Some(generation(11)),
            reason: RecoveryReason::ProviderFailure,
        };
        retries.record_start_failure(failed, now);
        let ticket = retries
            .ticket()
            .expect("failed startup retains retry intent");
        assert_eq!(ticket.failed_generation, generation(11));
        assert!(!retries.take_due(failed, now));
        assert!(retries.take_due(failed, ticket.due_at));
        assert!(retries.ticket().is_none());
        retries.record_start_failure(
            RithmicProviderRuntimeState::RecoveryRequired {
                generation: None,
                reason: RecoveryReason::CredentialUnavailable,
            },
            now,
        );
        assert!(
            retries.ticket().is_none(),
            "credentials require user action"
        );
    }

    #[test]
    fn retry_schedule_is_capped_resettable_and_exact_generation_fenced() {
        let mut retries = RithmicRetryScheduler::default();
        let now = Instant::now();
        let transient = |scheduler: &mut RithmicRetryScheduler| {
            scheduler.record_invalid(
                generation(9),
                ProviderInvalidationReason::Transport,
                RetryDisposition::Transient,
                now,
            )
        };
        for expected in RETRY_DELAYS {
            let ticket = transient(&mut retries).expect("transient failure schedules retry");
            assert_eq!(ticket.reason, ProviderInvalidationReason::Transport);
            assert_eq!(ticket.due_at.duration_since(now), expected);
        }
        let capped = transient(&mut retries).expect("capped retry remains scheduled");
        assert_eq!(capped.due_at.duration_since(now), Duration::from_secs(8));
        assert_eq!(
            retries.record_invalid(
                generation(9),
                ProviderInvalidationReason::Transport,
                RetryDisposition::Terminal,
                now,
            ),
            None
        );
        assert_eq!(retries.ticket(), None);

        retries.established();
        let reset = transient(&mut retries).expect("established session resets the delay");
        assert_eq!(reset.due_at.duration_since(now), Duration::from_millis(250));
        assert!(!retries.take_due(
            RithmicProviderRuntimeState::RecoveryRequired {
                generation: Some(generation(10)),
                reason: RecoveryReason::TransportInvalid,
            },
            reset.due_at,
        ));
        assert_eq!(retries.ticket(), None);

        retries.established();
        let exact = transient(&mut retries).expect("retry schedules");
        assert!(retries.take_due(
            RithmicProviderRuntimeState::RecoveryRequired {
                generation: Some(generation(9)),
                reason: RecoveryReason::SemanticQueueOverflow,
            },
            exact.due_at,
        ));
        assert_eq!(retries.ticket(), None);
    }

    fn counted_runtime_task() -> (Arc<SessionTask>, Arc<std::sync::atomic::AtomicUsize>) {
        let active_logins = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let peak_logins = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let scripted_session = runtime_task();
        let task: Arc<SessionTask> = {
            let active_logins = Arc::clone(&active_logins);
            let peak_logins = Arc::clone(&peak_logins);
            Arc::new(
                move |config, generation, credentials, stop, abort, commands, emitter| {
                    let current = active_logins.fetch_add(1, Ordering::AcqRel) + 1;
                    peak_logins.fetch_max(current, Ordering::AcqRel);
                    scripted_session(
                        config,
                        generation,
                        credentials,
                        stop,
                        abort,
                        commands,
                        emitter,
                    );
                    active_logins.fetch_sub(1, Ordering::AcqRel);
                },
            )
        };
        (task, peak_logins)
    }

    fn assert_initial_stream(
        worker: &mut RithmicProviderRuntime<MemoryVault, RithmicProviderDriver>,
        events: &RithmicProviderEvents,
        retries: &mut RithmicRetryScheduler,
        now: Instant,
        first: SessionGeneration,
    ) {
        assert!(matches!(
            wait_applied(worker, events, retries, now),
            AppliedRithmicEvent::Semantic(ProviderSessionEvent::DiscoveryStarted)
        ));
        assert!(matches!(
            wait_applied(worker, events, retries, now),
            AppliedRithmicEvent::Semantic(ProviderSessionEvent::SystemsDiscovered { .. })
        ));
        assert!(matches!(
            wait_applied(worker, events, retries, now),
            AppliedRithmicEvent::Semantic(ProviderSessionEvent::AuthenticationChanged {
                generation,
                state: AuthenticationState::Accepted,
            }) if generation == first
        ));
        assert!(matches!(
            wait_applied(worker, events, retries, now),
            AppliedRithmicEvent::Semantic(ProviderSessionEvent::InstrumentsDiscovered {
                generation,
                ..
            }) if generation == first
        ));
        assert_eq!(
            worker.state().expect("state reads"),
            RithmicProviderRuntimeState::Streaming { generation: first }
        );
    }

    #[test]
    fn vault_callbacks_drive_shared_runtime_recovery_and_exact_retry() {
        let (task, peak_logins) = counted_runtime_task();
        let (driver, events) =
            RithmicProviderDriver::with_task(config(), callback_limits(8, 64 * 1_024), task);
        let mut worker = open_worker(driver);
        let mut retries = RithmicRetryScheduler::default();
        let first = worker
            .connect(ConnectTrigger::Initial)
            .expect("vault-backed session starts");
        assert_eq!(first, generation(1));
        let now = Instant::now();

        assert_initial_stream(&mut worker, &events, &mut retries, now, first);

        let AppliedRithmicEvent::RetryScheduled(ticket) =
            wait_applied(&mut worker, &events, &mut retries, now)
        else {
            panic!("transient invalidation must schedule a retry");
        };
        assert_eq!(ticket.failed_generation, first);
        assert_eq!(ticket.reason, ProviderInvalidationReason::Transport);
        assert_eq!(
            ticket.due_at.duration_since(now),
            Duration::from_millis(250)
        );
        assert_eq!(
            worker.state().expect("state reads"),
            RithmicProviderRuntimeState::RecoveryRequired {
                generation: Some(first),
                reason: RecoveryReason::TransportInvalid,
            }
        );
        assert_eq!(
            retries
                .retry_due(&mut worker, now)
                .expect("early retry is ignored"),
            None
        );
        let second = retries
            .retry_due(&mut worker, ticket.due_at)
            .expect("due retry starts")
            .expect("exact recovery ticket is consumed");
        assert_eq!(second, generation(2));
        assert_eq!(
            peak_logins.load(Ordering::Acquire),
            1,
            "a transport failure must retire its login before retry"
        );

        let (foreign_driver, foreign_events) =
            RithmicProviderDriver::with_task(config(), callback_limits(2, 4_096), runtime_task());
        assert!(matches!(
            try_recv_rithmic_event(&mut worker, &foreign_events, &mut retries, ticket.due_at,),
            Err(RithmicProviderEventError::CallbackSourceMismatch)
        ));
        drop(foreign_driver);

        for _ in 0..5 {
            let _ = wait_applied(&mut worker, &events, &mut retries, ticket.due_at);
        }
        assert_eq!(
            worker.state().expect("state reads"),
            RithmicProviderRuntimeState::RecoveryRequired {
                generation: Some(second),
                reason: RecoveryReason::TransportInvalid,
            }
        );
        drop(worker);
    }

    fn assert_network_loss(
        worker: &mut RithmicProviderRuntime<MemoryVault, RithmicProviderDriver>,
        events: &RithmicProviderEvents,
        retries: &mut RithmicRetryScheduler,
    ) {
        assert_eq!(
            apply_rithmic_environment_event(
                worker,
                events,
                retries,
                RithmicEnvironmentEvent::Network(NetworkEvent::Unavailable),
            )
            .expect("network loss fences the session"),
            None
        );
        assert_eq!(retries.ticket(), None);
        assert_eq!(events.try_recv(), None);
        assert_eq!(events.try_recv_catalog(), None);
        assert_eq!(
            worker.state().expect("state reads"),
            RithmicProviderRuntimeState::NetworkUnavailable
        );
    }

    #[test]
    fn native_environment_fences_callbacks_retries_and_reconnects_fresh() {
        let (driver, events) = RithmicProviderDriver::with_task(
            config(),
            callback_limits(16, 64 * 1_024),
            stable_runtime_task(),
        );
        let mut worker = open_worker(driver);
        let mut retries = RithmicRetryScheduler::default();
        let first = worker
            .request_connection()
            .expect("connection intent starts")
            .expect("initial generation starts");
        let now = Instant::now();
        for _ in 0..4 {
            let _ = wait_applied(&mut worker, &events, &mut retries, now);
        }
        assert_eq!(
            worker.state().expect("state reads"),
            RithmicProviderRuntimeState::Streaming { generation: first }
        );
        retries.record_invalid(
            first,
            ProviderInvalidationReason::Transport,
            RetryDisposition::Transient,
            now,
        );

        assert_network_loss(&mut worker, &events, &mut retries);

        let second = apply_rithmic_environment_event(
            &mut worker,
            &events,
            &mut retries,
            RithmicEnvironmentEvent::Network(NetworkEvent::Available),
        )
        .expect("network restoration is applied")
        .expect("network restoration starts a fresh generation");
        assert!(second > first);
        for _ in 0..4 {
            let _ = wait_applied(&mut worker, &events, &mut retries, now);
        }

        assert_eq!(
            apply_rithmic_environment_event(
                &mut worker,
                &events,
                &mut retries,
                RithmicEnvironmentEvent::Power(PowerEvent::Suspending),
            )
            .expect("suspend fences the replacement session"),
            None
        );
        let third = apply_rithmic_environment_event(
            &mut worker,
            &events,
            &mut retries,
            RithmicEnvironmentEvent::Power(PowerEvent::Resumed),
        )
        .expect("resume is applied")
        .expect("resume starts a fresh generation");
        assert!(third > second);

        drop(worker);
    }

    #[test]
    fn offline_startup_waits_for_native_restoration_before_loading_vault() {
        let (driver, events) = RithmicProviderDriver::with_task(
            config(),
            callback_limits(16, 64 * 1_024),
            stable_runtime_task(),
        );
        let mut worker = open_worker(driver);
        let mut retries = RithmicRetryScheduler::default();
        apply_rithmic_environment_event(
            &mut worker,
            &events,
            &mut retries,
            RithmicEnvironmentEvent::Network(NetworkEvent::Unavailable),
        )
        .expect("initial offline state is applied");
        assert_eq!(
            worker
                .request_connection()
                .expect("offline connection intent is retained"),
            None
        );
        assert_eq!(
            worker.state().expect("state reads"),
            RithmicProviderRuntimeState::NetworkUnavailable
        );
        let restored_generation = apply_rithmic_environment_event(
            &mut worker,
            &events,
            &mut retries,
            RithmicEnvironmentEvent::Network(NetworkEvent::Available),
        )
        .expect("network restoration is applied")
        .expect("restoration starts the requested session");
        assert_eq!(restored_generation, generation(1));

        drop(worker);
    }

    #[test]
    fn session_failures_distinguish_terminal_protocol_from_transient_transport() {
        assert_eq!(
            session_failure(RithmicSessionError::LoginRejected),
            (
                ProviderInvalidationReason::Authentication,
                RetryDisposition::Terminal,
            )
        );
        assert_eq!(
            session_failure(RithmicSessionError::SchemaMismatch),
            (
                ProviderInvalidationReason::SchemaMismatch,
                RetryDisposition::Terminal,
            )
        );
        assert_eq!(
            session_failure(RithmicSessionError::Deadline),
            (
                ProviderInvalidationReason::Transport,
                RetryDisposition::Transient,
            )
        );
    }
}
