#[cfg(target_family = "wasm")]
use crate::network::ClientConfig;
#[cfg(not(target_family = "wasm"))]
use crate::network::is_cancellation;
use crate::network::{
    ConnectionAbort, RithmicWebSocket, begin_shutdown, connect_websocket, default_tls_config,
    set_deadline, set_stop, stop_requested,
};
use crate::{
    DecodedCatalogMessage, DecodedControlMessage, DecodedHistoryMessage, DecodedMarketMessage,
    DepthByOrderSnapshotRequest, DepthByOrderSubscription, InstrumentReferenceRequest,
    LoginRequest, MarketDataSubscription, OutboundRequest, ProtocolError, ReplayKind,
    RithmicGateway, RithmicOrderConnection, RithmicPlant, RithmicPnlConnection,
    RithmicProtocolBackend, RithmicProtocolCodec, RithmicRepositoryConnection, RithmicSessionError,
    RithmicSessionLimits, SymbolSearchRequest, TickBarReplayRequest, TimeBarReplayRequest,
    endpoint::RithmicEndpoint,
};
use aeris_observability::diagnostic;
use chrono::{DateTime, SecondsFormat, Utc};
#[cfg(not(target_family = "wasm"))]
use rustls::ClientConfig;
use std::{
    collections::BTreeMap,
    fmt,
    sync::{Arc, Mutex, OnceLock, atomic::AtomicBool},
    time::Duration,
};
#[cfg(not(target_family = "wasm"))]
use tungstenite::{Bytes, Message};
#[cfg(target_family = "wasm")]
type Bytes = Vec<u8>;
use web_time::{Instant, SystemTime, UNIX_EPOCH};

/// Logout budget once the session owner has requested a stop. Shutdown paths
/// must finish within the desktop's shutdown budget, so a stopping session
/// waits at most this long for the provider's logout acknowledgement even when
/// the configured `close_timeout` is longer.
pub(crate) const STOPPING_LOGOUT_TIMEOUT: Duration = Duration::from_secs(1);

/// How long discovered system names for a public Rithmic gateway are reused
/// across plant logins (`TICKER_PLANT`, `HISTORY_PLANT`, `ORDER_PLANT`,
/// `PNL_PLANT`, `REPOSITORY_PLANT`) so subsequent plants skip the redundant
/// discovery TLS+WSS round-trip.
const DISCOVERY_CACHE_TTL: Duration = Duration::from_mins(15);

struct GatewayDiscoveryEntry {
    discovered_at: Instant,
    systems: Vec<String>,
}

fn gateway_discovery_cache() -> &'static Mutex<BTreeMap<RithmicGateway, GatewayDiscoveryEntry>> {
    static CACHE: OnceLock<Mutex<BTreeMap<RithmicGateway, GatewayDiscoveryEntry>>> =
        OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(BTreeMap::new()))
}

fn gateway_discovery_flight_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

fn cached_gateway_has_system(gateway: RithmicGateway, system_name: &str, now: Instant) -> bool {
    let cache = gateway_discovery_cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    cache.get(&gateway).is_some_and(|entry| {
        now.saturating_duration_since(entry.discovered_at) < DISCOVERY_CACHE_TTL
            && entry.systems.iter().any(|name| name == system_name)
    })
}

fn record_gateway_systems(gateway: RithmicGateway, systems: Vec<String>, now: Instant) {
    let mut cache = gateway_discovery_cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    cache.insert(
        gateway,
        GatewayDiscoveryEntry {
            discovered_at: now,
            systems,
        },
    );
}

fn invalidate_gateway_systems(gateway: RithmicGateway) {
    let mut cache = gateway_discovery_cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    cache.remove(&gateway);
}

#[derive(Clone, Copy)]
struct PlantLogin<'a> {
    credentials: RithmicCredentials<'a>,
    application: RithmicApplication<'a>,
    plant: RithmicPlant,
}

#[derive(Clone, Default)]
pub(crate) struct ConnectionControl<'a> {
    pub(crate) stop: Option<Arc<AtomicBool>>,
    pub(crate) abort: Option<&'a ConnectionAbort>,
}

impl ConnectionControl<'_> {
    fn is_stopped(&self) -> bool {
        self.stop
            .as_ref()
            .is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Acquire))
    }
}

/// One borrowed Rithmic login used only during one synchronous connection
/// attempt: the server and system it signs in to, and the user's credentials.
#[derive(Clone, Copy)]
pub struct RithmicCredentials<'a> {
    pub gateway: RithmicGateway,
    pub system_name: &'a str,
    pub user: &'a str,
    pub password: &'a str,
}

impl fmt::Debug for RithmicCredentials<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RithmicCredentials")
            .field("gateway", &self.gateway)
            .field("system_name", &self.system_name)
            .field("user", &"[REDACTED]")
            .field("password", &"[REDACTED]")
            .finish()
    }
}

/// Non-secret application identity sent during login.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RithmicApplication<'a> {
    pub name: &'a str,
    pub version: &'a str,
}

/// Provider-issued identity and UTC start time for one authenticated plant
/// connection. Rithmic support uses this metadata to find a reviewed session
/// in its server logs.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RithmicLoginMetadata {
    pub plant: RithmicPlant,
    pub gateway: RithmicGateway,
    pub system_name: String,
    pub unique_user_id: Option<String>,
    pub started_at_utc: String,
}

/// One sanitized inbound message from an authenticated ticker or history session.
#[derive(Clone, Debug, PartialEq)]
pub enum RithmicSessionMessage {
    Control(DecodedControlMessage),
    Catalog(DecodedCatalogMessage),
    Market(DecodedMarketMessage),
    History(DecodedHistoryMessage),
}

impl RithmicSessionMessage {
    /// Names the message kind without any of its contents.
    #[must_use]
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::Control(message) => match message {
                DecodedControlMessage::Reject => "control-reject",
                DecodedControlMessage::ForcedLogout => "control-forced-logout",
                DecodedControlMessage::Systems { .. } => "control-systems",
                DecodedControlMessage::Login { .. } => "control-login",
                DecodedControlMessage::Logout { .. } => "control-logout",
                DecodedControlMessage::Heartbeat { .. } => "control-heartbeat",
                DecodedControlMessage::MarketDataSubscription { .. } => {
                    "control-market-data-subscription"
                }
                DecodedControlMessage::DepthByOrderSubscription { .. } => {
                    "control-dbo-subscription"
                }
            },
            Self::Catalog(message) => match message {
                DecodedCatalogMessage::SearchResult(_) => "catalog-search-result",
                DecodedCatalogMessage::SearchComplete { .. } => "catalog-search-complete",
                DecodedCatalogMessage::ProductCode(_) => "catalog-product-code",
                DecodedCatalogMessage::ProductCodesComplete { .. } => {
                    "catalog-product-codes-complete"
                }
                DecodedCatalogMessage::InstrumentReference(_) => "catalog-reference",
            },
            Self::Market(message) => match message {
                DecodedMarketMessage::Trade(_) => "market-trade",
                DecodedMarketMessage::Quote(_) => "market-quote",
                DecodedMarketMessage::OrderBook(_) => "market-book",
                DecodedMarketMessage::DepthByOrderSnapshot(_) => "market-dbo-snapshot",
                DecodedMarketMessage::DepthByOrder(_) => "market-dbo",
                DecodedMarketMessage::DepthByOrderEnd(_) => "market-dbo-end",
            },
            Self::History(_) => "history",
        }
    }
}

/// Rithmic session connector for the server named by each login.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RithmicSession;

impl RithmicSession {
    /// Lists the Rithmic systems one server offers, on a single WSS connection
    /// that is closed before returning. Discovery needs no credentials.
    ///
    /// # Errors
    ///
    /// Returns a redacted terminal or transient session failure.
    pub fn discover_systems(
        gateway: RithmicGateway,
        limits: RithmicSessionLimits,
        stop: Option<Arc<AtomicBool>>,
    ) -> Result<Vec<String>, RithmicSessionError> {
        let tls_config = default_tls_config()?;
        Self::discover_systems_with(
            RithmicEndpoint::for_gateway(gateway),
            limits,
            ConnectionControl { stop, abort: None },
            tls_config,
        )
    }

    /// Performs system discovery on one WSS connection, closes it, then logs in
    /// to the ticker plant on a fresh WSS connection.
    ///
    /// # Errors
    ///
    /// Returns a redacted terminal or transient session failure.
    pub fn discover_and_login(
        credentials: RithmicCredentials<'_>,
        application: RithmicApplication<'_>,
        limits: RithmicSessionLimits,
        stop: Option<Arc<AtomicBool>>,
    ) -> Result<RithmicTickerConnection, RithmicSessionError> {
        let tls_config = default_tls_config()?;
        Self::connect_public_plant(
            credentials,
            application,
            limits,
            ConnectionControl { stop, abort: None },
            tls_config,
            RithmicPlant::Ticker,
        )
        .map(RithmicTickerConnection::new)
    }

    /// Performs system discovery, then logs in to the history plant on a fresh
    /// WSS connection.
    ///
    /// # Errors
    ///
    /// Returns a redacted terminal or transient session failure.
    pub fn discover_and_login_history(
        credentials: RithmicCredentials<'_>,
        application: RithmicApplication<'_>,
        limits: RithmicSessionLimits,
        stop: Option<Arc<AtomicBool>>,
    ) -> Result<RithmicHistoryConnection, RithmicSessionError> {
        let tls_config = default_tls_config()?;
        Self::connect_public_plant(
            credentials,
            application,
            limits,
            ConnectionControl { stop, abort: None },
            tls_config,
            RithmicPlant::History,
        )
        .map(RithmicHistoryConnection::new)
    }

    /// Performs system discovery, then logs in to the order plant on a fresh
    /// WSS connection.
    ///
    /// # Errors
    ///
    /// Returns a redacted terminal or transient session failure.
    pub fn discover_and_login_orders(
        credentials: RithmicCredentials<'_>,
        application: RithmicApplication<'_>,
        limits: RithmicSessionLimits,
        stop: Option<Arc<AtomicBool>>,
    ) -> Result<RithmicOrderConnection, RithmicSessionError> {
        let tls_config = default_tls_config()?;
        Self::connect_public_plant(
            credentials,
            application,
            limits,
            ConnectionControl { stop, abort: None },
            tls_config,
            RithmicPlant::Order,
        )
        .map(RithmicOrderConnection::new)
    }

    /// Performs system discovery, then logs in to the P&L plant on a fresh WSS
    /// connection.
    ///
    /// # Errors
    ///
    /// Returns a redacted terminal or transient session failure.
    pub fn discover_and_login_pnl(
        credentials: RithmicCredentials<'_>,
        application: RithmicApplication<'_>,
        limits: RithmicSessionLimits,
        stop: Option<Arc<AtomicBool>>,
    ) -> Result<RithmicPnlConnection, RithmicSessionError> {
        let tls_config = default_tls_config()?;
        Self::connect_public_plant(
            credentials,
            application,
            limits,
            ConnectionControl { stop, abort: None },
            tls_config,
            RithmicPlant::Pnl,
        )
        .map(RithmicPnlConnection::new)
    }

    /// Performs system discovery, then logs in to the Repository plant on a fresh
    /// ephemeral WSS connection for checking and accepting user agreements.
    ///
    /// # Errors
    ///
    /// Returns a redacted terminal or transient session failure.
    pub fn discover_and_login_repository(
        credentials: RithmicCredentials<'_>,
        application: RithmicApplication<'_>,
        limits: RithmicSessionLimits,
        stop: Option<Arc<AtomicBool>>,
    ) -> Result<RithmicRepositoryConnection, RithmicSessionError> {
        let tls_config = default_tls_config()?;
        Self::connect_public_plant(
            credentials,
            application,
            limits,
            ConnectionControl { stop, abort: None },
            tls_config,
            RithmicPlant::Repository,
        )
        .map(RithmicRepositoryConnection::new)
    }

    #[cfg(all(test, rithmic_kit))]
    pub(crate) fn connect_with(
        endpoint: RithmicEndpoint,
        credentials: RithmicCredentials<'_>,
        application: RithmicApplication<'_>,
        limits: RithmicSessionLimits,
        control: ConnectionControl<'_>,
        tls_config: ClientConfig,
    ) -> Result<RithmicTickerConnection, RithmicSessionError> {
        Self::connect_plant_with(
            endpoint,
            PlantLogin {
                credentials,
                application,
                plant: RithmicPlant::Ticker,
            },
            limits,
            control,
            tls_config,
        )
        .map(RithmicTickerConnection::new)
    }

    pub(crate) fn discover_and_login_with_abort(
        credentials: RithmicCredentials<'_>,
        application: RithmicApplication<'_>,
        limits: RithmicSessionLimits,
        stop: Arc<AtomicBool>,
        abort: &ConnectionAbort,
    ) -> Result<RithmicTickerConnection, RithmicSessionError> {
        let tls_config = default_tls_config()?;
        Self::connect_public_plant(
            credentials,
            application,
            limits,
            ConnectionControl {
                stop: Some(stop),
                abort: Some(abort),
            },
            tls_config,
            RithmicPlant::Ticker,
        )
        .map(RithmicTickerConnection::new)
    }

    #[cfg(all(test, rithmic_kit))]
    pub(crate) fn connect_order_with(
        endpoint: RithmicEndpoint,
        credentials: RithmicCredentials<'_>,
        application: RithmicApplication<'_>,
        limits: RithmicSessionLimits,
        tls_config: ClientConfig,
    ) -> Result<RithmicOrderConnection, RithmicSessionError> {
        Self::connect_plant_with(
            endpoint,
            PlantLogin {
                credentials,
                application,
                plant: RithmicPlant::Order,
            },
            limits,
            ConnectionControl::default(),
            tls_config,
        )
        .map(RithmicOrderConnection::new)
    }

    #[cfg(all(test, rithmic_kit))]
    pub(crate) fn connect_pnl_with(
        endpoint: RithmicEndpoint,
        credentials: RithmicCredentials<'_>,
        application: RithmicApplication<'_>,
        limits: RithmicSessionLimits,
        tls_config: ClientConfig,
    ) -> Result<RithmicPnlConnection, RithmicSessionError> {
        Self::connect_plant_with(
            endpoint,
            PlantLogin {
                credentials,
                application,
                plant: RithmicPlant::Pnl,
            },
            limits,
            ConnectionControl::default(),
            tls_config,
        )
        .map(RithmicPnlConnection::new)
    }

    #[cfg(all(test, rithmic_kit))]
    pub(crate) fn connect_repository_with(
        endpoint: RithmicEndpoint,
        credentials: RithmicCredentials<'_>,
        application: RithmicApplication<'_>,
        limits: RithmicSessionLimits,
        tls_config: ClientConfig,
    ) -> Result<RithmicRepositoryConnection, RithmicSessionError> {
        Self::connect_plant_with(
            endpoint,
            PlantLogin {
                credentials,
                application,
                plant: RithmicPlant::Repository,
            },
            limits,
            ConnectionControl::default(),
            tls_config,
        )
        .map(RithmicRepositoryConnection::new)
    }

    #[cfg(all(test, rithmic_kit))]
    pub(crate) fn connect_history_with(
        endpoint: RithmicEndpoint,
        credentials: RithmicCredentials<'_>,
        application: RithmicApplication<'_>,
        limits: RithmicSessionLimits,
        stop: Option<Arc<AtomicBool>>,
        tls_config: ClientConfig,
    ) -> Result<RithmicHistoryConnection, RithmicSessionError> {
        Self::connect_plant_with(
            endpoint,
            PlantLogin {
                credentials,
                application,
                plant: RithmicPlant::History,
            },
            limits,
            ConnectionControl { stop, abort: None },
            tls_config,
        )
        .map(RithmicHistoryConnection::new)
    }

    #[cfg(all(test, rithmic_kit))]
    pub(crate) fn discover_systems_on(
        endpoint: RithmicEndpoint,
        limits: RithmicSessionLimits,
        tls_config: ClientConfig,
    ) -> Result<Vec<String>, RithmicSessionError> {
        Self::discover_systems_with(
            endpoint,
            limits,
            ConnectionControl {
                stop: None,
                abort: None,
            },
            tls_config,
        )
    }

    fn discover_systems_with(
        endpoint: RithmicEndpoint,
        limits: RithmicSessionLimits,
        control: ConnectionControl<'_>,
        tls_config: ClientConfig,
    ) -> Result<Vec<String>, RithmicSessionError> {
        let endpoint = endpoint.validate()?;
        let limits = limits.validate()?;
        let backend = RithmicProtocolBackend::detected();
        if !backend.is_available() {
            return Err(RithmicSessionError::KitUnavailable);
        }
        let mut discovery =
            connect_websocket(endpoint, limits, control.stop, control.abort, tls_config)?;
        set_deadline(&mut discovery, Instant::now() + limits.response_timeout);
        send_request(&mut discovery, &backend, OutboundRequest::DiscoverSystems)?;
        set_deadline(&mut discovery, Instant::now() + limits.response_timeout);
        let names = match read_control(&mut discovery, &backend)? {
            DecodedControlMessage::Systems {
                accepted: false, ..
            } => return Err(RithmicSessionError::DiscoveryRejected),
            DecodedControlMessage::Systems { names, .. } => names,
            _ => return Err(RithmicSessionError::UnexpectedMessage),
        };
        finish_discovery_close(&mut discovery, limits.close_timeout)?;
        Ok(names)
    }

    /// Connects to a public Rithmic gateway plant, reusing a recent system
    /// discovery result for the same gateway so secondary plants (history,
    /// order, P&L, repository) do not pay a redundant discovery TLS+WSS
    /// handshake.
    fn connect_public_plant(
        credentials: RithmicCredentials<'_>,
        application: RithmicApplication<'_>,
        limits: RithmicSessionLimits,
        control: ConnectionControl<'_>,
        tls_config: ClientConfig,
        plant: RithmicPlant,
    ) -> Result<AuthenticatedConnection, RithmicSessionError> {
        let endpoint = RithmicEndpoint::for_gateway(credentials.gateway);
        // Serialize initial gateway discovery across concurrent cold-start
        // plants (`TICKER_PLANT`, `HISTORY_PLANT`, `ORDER_PLANT`) so only one
        // discovery TLS+WSS handshake hits the gateway at a time.
        {
            let _flight = gateway_discovery_flight_lock()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if control.is_stopped() {
                return Err(RithmicSessionError::Transport);
            }
            let now = Instant::now();
            if !cached_gateway_has_system(credentials.gateway, credentials.system_name, now) {
                let systems = Self::discover_systems_with(
                    endpoint,
                    limits,
                    control.clone(),
                    tls_config.clone(),
                )?;
                let matched = systems.iter().any(|name| name == credentials.system_name);
                record_gateway_systems(credentials.gateway, systems, Instant::now());
                if !matched {
                    return Err(RithmicSessionError::SystemUnavailable);
                }
            }
        }
        let login = PlantLogin {
            credentials,
            application,
            plant,
        };
        let mut result =
            Self::login_plant_only(endpoint, login, limits, control.clone(), tls_config.clone());
        // Absorb a single transient gateway handshake EOF (e.g., TLS
        // unexpected-eof during multi-plant startup) before surfacing
        // recovery to the UI.
        if matches!(result, Err(RithmicSessionError::Transport)) && !control.is_stopped() {
            invalidate_gateway_systems(credentials.gateway);
            std::thread::sleep(Duration::from_millis(250));
            if !control.is_stopped() {
                result = Self::login_plant_only(endpoint, login, limits, control, tls_config);
            }
        }
        if matches!(
            result,
            Err(RithmicSessionError::LoginRejected
                | RithmicSessionError::SystemUnavailable
                | RithmicSessionError::Transport)
        ) {
            invalidate_gateway_systems(credentials.gateway);
        }
        result
    }

    #[cfg(all(test, rithmic_kit))]
    fn connect_plant_with(
        endpoint: RithmicEndpoint,
        login: PlantLogin<'_>,
        limits: RithmicSessionLimits,
        control: ConnectionControl<'_>,
        tls_config: ClientConfig,
    ) -> Result<AuthenticatedConnection, RithmicSessionError> {
        let systems =
            Self::discover_systems_with(endpoint, limits, control.clone(), tls_config.clone())?;
        if !systems
            .iter()
            .any(|name| name == login.credentials.system_name)
        {
            return Err(RithmicSessionError::SystemUnavailable);
        }
        Self::login_plant_only(endpoint, login, limits, control, tls_config)
    }

    fn login_plant_only(
        endpoint: RithmicEndpoint,
        login: PlantLogin<'_>,
        limits: RithmicSessionLimits,
        control: ConnectionControl<'_>,
        tls_config: ClientConfig,
    ) -> Result<AuthenticatedConnection, RithmicSessionError> {
        let ConnectionControl { stop, abort } = control;
        let endpoint = endpoint.validate()?;
        let limits = limits.validate()?;
        let backend = RithmicProtocolBackend::detected();
        if !backend.is_available() {
            return Err(RithmicSessionError::KitUnavailable);
        }

        let mut socket = connect_websocket(endpoint, limits, stop, abort, tls_config)?;
        set_deadline(&mut socket, Instant::now() + limits.response_timeout);
        send_request(
            &mut socket,
            &backend,
            OutboundRequest::Login(LoginRequest {
                user: login.credentials.user,
                password: login.credentials.password,
                app_name: login.application.name,
                app_version: login.application.version,
                system_name: login.credentials.system_name,
                plant: login.plant,
            }),
        )?;
        set_deadline(&mut socket, Instant::now() + limits.response_timeout);
        let response = read_control(&mut socket, &backend)?;
        Self::finish_login(socket, limits, login, response)
    }

    fn finish_login(
        socket: RithmicWebSocket,
        limits: RithmicSessionLimits,
        login: PlantLogin<'_>,
        response: DecodedControlMessage,
    ) -> Result<AuthenticatedConnection, RithmicSessionError> {
        let PlantLogin {
            credentials, plant, ..
        } = login;
        match response {
            DecodedControlMessage::Login {
                accepted: true,
                heartbeat_seconds: Some(heartbeat_seconds),
                unique_user_id,
                ..
            } => {
                let heartbeat_interval = Duration::from_secs_f64(heartbeat_seconds);
                if heartbeat_interval.is_zero() {
                    return Err(RithmicSessionError::Protocol);
                }
                let metadata = RithmicLoginMetadata {
                    plant,
                    gateway: credentials.gateway,
                    system_name: credentials.system_name.to_string(),
                    unique_user_id,
                    started_at_utc: utc_timestamp(SystemTime::now()),
                };
                log_session_event(&session_event_record("login", &metadata, None));
                Ok(AuthenticatedConnection {
                    socket,
                    heartbeat_interval,
                    limits,
                    metadata,
                    logout_confirmed: false,
                })
            }
            DecodedControlMessage::Login {
                accepted: false,
                rejection,
                ..
            } => {
                diagnostic!(
                    "Aeris Rithmic {} plant login refused on gateway={} system={} rejection={:?}",
                    plant.name(),
                    credentials.gateway.host(),
                    credentials.system_name,
                    rejection
                );
                match rejection {
                    Some(crate::protocol::LoginRejectionReason::ConcurrentLogin) => {
                        Err(RithmicSessionError::ConcurrentLogin)
                    }
                    Some(crate::protocol::LoginRejectionReason::AgreementRequired) => {
                        Err(RithmicSessionError::AgreementRequired)
                    }
                    Some(crate::protocol::LoginRejectionReason::Other) | None => {
                        Err(RithmicSessionError::LoginRejected)
                    }
                }
            }
            _ => Err(RithmicSessionError::UnexpectedMessage),
        }
    }
}

pub(crate) struct AuthenticatedConnection {
    socket: RithmicWebSocket,
    heartbeat_interval: Duration,
    limits: RithmicSessionLimits,
    metadata: RithmicLoginMetadata,
    logout_confirmed: bool,
}

impl AuthenticatedConnection {
    pub(crate) const fn heartbeat_interval(&self) -> Duration {
        self.heartbeat_interval
    }

    pub(crate) const fn limits(&self) -> RithmicSessionLimits {
        self.limits
    }

    pub(crate) const fn login_metadata(&self) -> &RithmicLoginMetadata {
        &self.metadata
    }

    pub(crate) fn set_stop(&mut self, stop: Option<Arc<AtomicBool>>) {
        set_stop(&mut self.socket, stop);
    }

    pub(crate) fn send(&mut self, request: OutboundRequest<'_>) -> Result<(), RithmicSessionError> {
        if !request.permitted_on(self.metadata.plant) {
            return Err(RithmicSessionError::RequestNotPermitted);
        }
        set_deadline(
            &mut self.socket,
            Instant::now() + self.limits.response_timeout,
        );
        send_request(
            &mut self.socket,
            &RithmicProtocolBackend::detected(),
            request,
        )
    }

    fn read_next(&mut self) -> Result<RithmicSessionMessage, RithmicSessionError> {
        self.read_next_until(Instant::now() + self.limits.response_timeout)
    }

    fn read_next_until(
        &mut self,
        deadline: Instant,
    ) -> Result<RithmicSessionMessage, RithmicSessionError> {
        loop {
            set_deadline(&mut self.socket, deadline);
            let frame = read_binary_until(&mut self.socket, deadline)?;
            if let Some(message) = decode_session_message(&frame)? {
                return Ok(message);
            }
        }
    }

    /// Reads one binary provider frame for a plant-specific decoder.
    pub(crate) fn read_frame_until(
        &mut self,
        deadline: Instant,
    ) -> Result<Bytes, RithmicSessionError> {
        set_deadline(&mut self.socket, deadline);
        read_binary_until(&mut self.socket, deadline)
    }

    /// Logs out, waits for the provider acknowledgement, then sends the
    /// WebSocket close frame. A session whose owner requested a stop waits at
    /// most [`STOPPING_LOGOUT_TIMEOUT`] for the acknowledgement.
    pub(crate) fn close(mut self) -> Result<(), RithmicSessionError> {
        let timeout = if stop_requested(&self.socket) {
            self.limits.close_timeout.min(STOPPING_LOGOUT_TIMEOUT)
        } else {
            self.limits.close_timeout
        };
        let deadline = Instant::now() + timeout;
        begin_shutdown(&mut self.socket, deadline);
        let backend = RithmicProtocolBackend::detected();
        send_request(&mut self.socket, &backend, OutboundRequest::Logout)?;
        // A streaming plant keeps delivering market frames until the logout is
        // processed, so frames are drained until the acknowledgement or the
        // deadline rather than for a fixed frame count.
        loop {
            let frame = read_binary_until(&mut self.socket, deadline)?;
            let control = match backend.decode_control(&frame) {
                Ok(control) => control,
                Err(ProtocolError::UnsupportedTemplate(_)) => continue,
                Err(error) => return Err(map_protocol_error(error)),
            };
            match control {
                DecodedControlMessage::Logout { accepted: true }
                | DecodedControlMessage::ForcedLogout => break,
                DecodedControlMessage::Reject
                | DecodedControlMessage::Logout { accepted: false } => {
                    return Err(RithmicSessionError::Protocol);
                }
                _ => {}
            }
        }
        self.logout_confirmed = true;
        self.socket
            .close(None)
            .map_err(|_| RithmicSessionError::Transport)
    }
}

impl Drop for AuthenticatedConnection {
    fn drop(&mut self) {
        let ended_at_utc = utc_timestamp(SystemTime::now());
        log_session_event(&session_event_record(
            "end",
            &self.metadata,
            Some(SessionEnd {
                ended_at_utc: &ended_at_utc,
                logout_confirmed: self.logout_confirmed,
            }),
        ));
    }
}

fn utc_timestamp(timestamp: SystemTime) -> String {
    let nanos = timestamp
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|elapsed| i64::try_from(elapsed.as_nanos()).ok())
        .unwrap_or(0);
    DateTime::<Utc>::from_timestamp_nanos(nanos).to_rfc3339_opts(SecondsFormat::Millis, true)
}

struct SessionEnd<'a> {
    ended_at_utc: &'a str,
    logout_confirmed: bool,
}

fn session_event_record(
    event: &str,
    metadata: &RithmicLoginMetadata,
    end: Option<SessionEnd<'_>>,
) -> serde_json::Value {
    let mut record = serde_json::json!({
        "event": event,
        "gateway": metadata.gateway.host(),
        "system": metadata.system_name,
        "plant": metadata.plant.name(),
        "unique_user_id": metadata.unique_user_id,
        "started_at_utc": metadata.started_at_utc,
        "ended_at_utc": end.as_ref().map(|end| end.ended_at_utc),
    });
    if let (Some(end), Some(fields)) = (end, record.as_object_mut()) {
        let logout = if end.logout_confirmed {
            "confirmed"
        } else {
            "unconfirmed"
        };
        fields.insert("logout".to_string(), logout.into());
    }
    record
}

fn log_session_event(record: &serde_json::Value) {
    diagnostic!("AERIS_RITHMIC_SESSION {record}");
}

/// Authenticated ticker-plant connection.
pub struct RithmicTickerConnection {
    connection: AuthenticatedConnection,
    /// A symbol search or product listing awaits its terminal frame. Their
    /// result frames carry no request identity, so only one may be open.
    search_in_flight: bool,
}

impl fmt::Debug for RithmicTickerConnection {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RithmicTickerConnection")
            .field("heartbeat_interval", &self.connection.heartbeat_interval)
            .field("limits", &self.connection.limits)
            .finish_non_exhaustive()
    }
}

impl RithmicTickerConnection {
    const fn new(connection: AuthenticatedConnection) -> Self {
        Self {
            connection,
            search_in_flight: false,
        }
    }

    #[must_use]
    pub const fn heartbeat_interval(&self) -> Duration {
        self.connection.heartbeat_interval()
    }

    /// Returns the provider identity and UTC start time for this ticker login.
    #[must_use]
    pub const fn login_metadata(&self) -> &RithmicLoginMetadata {
        self.connection.login_metadata()
    }

    /// Sends a provider heartbeat request.
    ///
    /// # Errors
    ///
    /// Returns a redacted protocol or transport failure.
    pub fn send_heartbeat(&mut self) -> Result<(), RithmicSessionError> {
        self.send(OutboundRequest::Heartbeat)
    }

    /// Starts one bounded symbol search.
    ///
    /// # Errors
    ///
    /// Returns a redacted protocol or transport failure.
    pub fn search_symbols(
        &mut self,
        request: SymbolSearchRequest<'_>,
    ) -> Result<(), RithmicSessionError> {
        if self.search_in_flight {
            return Err(RithmicSessionError::RequestInFlight);
        }
        self.send(OutboundRequest::SearchSymbols(request))?;
        self.search_in_flight = true;
        Ok(())
    }

    /// Starts one product-code listing across every exchange.
    ///
    /// # Errors
    ///
    /// Returns a redacted protocol or transport failure, or
    /// `RequestInFlight` while a search or listing is still open.
    pub fn list_product_codes(&mut self) -> Result<(), RithmicSessionError> {
        if self.search_in_flight {
            return Err(RithmicSessionError::RequestInFlight);
        }
        self.send(OutboundRequest::ProductCodes)?;
        self.search_in_flight = true;
        Ok(())
    }

    /// Requests exact metadata for one provider instrument.
    ///
    /// # Errors
    ///
    /// Returns a redacted protocol or transport failure.
    pub fn request_instrument_reference(
        &mut self,
        request: InstrumentReferenceRequest<'_>,
    ) -> Result<(), RithmicSessionError> {
        self.send(OutboundRequest::InstrumentReference(request))
    }

    /// Updates one read-only trade/quote/aggregate-book subscription.
    ///
    /// # Errors
    ///
    /// Returns a redacted protocol or transport failure.
    pub fn update_market_data(
        &mut self,
        request: MarketDataSubscription<'_>,
    ) -> Result<(), RithmicSessionError> {
        self.send(OutboundRequest::MarketData(request))
    }

    /// Updates one read-only depth-by-order subscription.
    ///
    /// # Errors
    ///
    /// Returns a redacted protocol or transport failure.
    pub fn update_depth_by_order(
        &mut self,
        request: DepthByOrderSubscription<'_>,
    ) -> Result<(), RithmicSessionError> {
        self.send(OutboundRequest::DepthByOrder(request))
    }

    /// Requests one covering read-only depth-by-order image.
    ///
    /// # Errors
    ///
    /// Returns a redacted protocol or transport failure.
    pub fn request_depth_by_order_snapshot(
        &mut self,
        request: DepthByOrderSnapshotRequest<'_>,
    ) -> Result<(), RithmicSessionError> {
        self.send(OutboundRequest::DepthByOrderSnapshot(request))
    }

    /// Reads and decodes one bounded provider message.
    ///
    /// # Errors
    ///
    /// Returns a redacted deadline, transport, or protocol failure.
    pub fn read_next(&mut self) -> Result<RithmicSessionMessage, RithmicSessionError> {
        let message = self.connection.read_next()?;
        self.observe_search_completion(&message);
        Ok(message)
    }

    pub(crate) fn read_next_until(
        &mut self,
        deadline: Instant,
    ) -> Result<RithmicSessionMessage, RithmicSessionError> {
        let message = self.connection.read_next_until(deadline)?;
        self.observe_search_completion(&message);
        Ok(message)
    }

    fn observe_search_completion(&mut self, message: &RithmicSessionMessage) {
        if matches!(
            message,
            RithmicSessionMessage::Catalog(
                DecodedCatalogMessage::SearchComplete { .. }
                    | DecodedCatalogMessage::ProductCodesComplete { .. }
            )
        ) {
            self.search_in_flight = false;
        }
    }

    /// Closes the authenticated WebSocket within the configured close deadline.
    ///
    /// # Errors
    ///
    /// Returns a redacted transport failure if the close frame cannot be sent.
    pub fn close(self) -> Result<(), RithmicSessionError> {
        self.connection.close()
    }

    fn send(&mut self, request: OutboundRequest<'_>) -> Result<(), RithmicSessionError> {
        self.connection.send(request)
    }
}

/// Authenticated history-plant connection.
pub struct RithmicHistoryConnection {
    connection: AuthenticatedConnection,
    replay_in_flight: Option<ReplayKind>,
}

impl fmt::Debug for RithmicHistoryConnection {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RithmicHistoryConnection")
            .field("heartbeat_interval", &self.connection.heartbeat_interval)
            .field("limits", &self.connection.limits)
            .finish_non_exhaustive()
    }
}

impl RithmicHistoryConnection {
    const fn new(connection: AuthenticatedConnection) -> Self {
        Self {
            connection,
            replay_in_flight: None,
        }
    }

    #[must_use]
    pub const fn heartbeat_interval(&self) -> Duration {
        self.connection.heartbeat_interval()
    }

    /// Returns the provider identity and UTC start time for this history login.
    #[must_use]
    pub const fn login_metadata(&self) -> &RithmicLoginMetadata {
        self.connection.login_metadata()
    }

    pub(crate) fn set_stop(&mut self, stop: Option<Arc<AtomicBool>>) {
        self.connection.set_stop(stop);
    }

    /// Sends a provider heartbeat request.
    ///
    /// # Errors
    ///
    /// Returns a redacted protocol or transport failure.
    pub fn send_heartbeat(&mut self) -> Result<(), RithmicSessionError> {
        self.connection.send(OutboundRequest::Heartbeat)
    }

    /// Starts one bounded time-bar replay.
    ///
    /// # Errors
    ///
    /// Returns a redacted protocol or transport failure.
    pub fn replay_time_bars(
        &mut self,
        request: TimeBarReplayRequest<'_>,
    ) -> Result<(), RithmicSessionError> {
        self.start_replay(ReplayKind::Time, OutboundRequest::TimeBarReplay(request))
    }

    /// Starts one bounded tick-bar replay.
    ///
    /// # Errors
    ///
    /// Returns a redacted protocol or transport failure.
    pub fn replay_tick_bars(
        &mut self,
        request: TickBarReplayRequest<'_>,
    ) -> Result<(), RithmicSessionError> {
        self.start_replay(ReplayKind::Tick, OutboundRequest::TickBarReplay(request))
    }

    /// Reads and decodes one bounded provider message.
    ///
    /// # Errors
    ///
    /// Returns a redacted deadline, transport, or protocol failure.
    pub fn read_next(&mut self) -> Result<RithmicSessionMessage, RithmicSessionError> {
        self.read_next_until(Instant::now() + self.connection.limits.response_timeout)
    }

    pub(crate) fn read_next_until(
        &mut self,
        deadline: Instant,
    ) -> Result<RithmicSessionMessage, RithmicSessionError> {
        let message = self.connection.read_next_until(deadline)?;
        if let RithmicSessionMessage::History(DecodedHistoryMessage::ReplayComplete {
            kind, ..
        }) = &message
            && self.replay_in_flight.as_ref() == Some(kind)
        {
            self.replay_in_flight = None;
        }
        Ok(message)
    }

    /// Logs out and closes within the configured close deadline.
    ///
    /// # Errors
    ///
    /// Returns a redacted protocol or transport failure.
    pub fn close(self) -> Result<(), RithmicSessionError> {
        self.connection.close()
    }

    fn start_replay(
        &mut self,
        kind: ReplayKind,
        request: OutboundRequest<'_>,
    ) -> Result<(), RithmicSessionError> {
        if self.replay_in_flight.is_some() {
            return Err(RithmicSessionError::RequestInFlight);
        }
        self.connection.send(request)?;
        self.replay_in_flight = Some(kind);
        Ok(())
    }
}

fn send_request(
    socket: &mut RithmicWebSocket,
    backend: &RithmicProtocolBackend,
    request: OutboundRequest<'_>,
) -> Result<(), RithmicSessionError> {
    let frame = backend.encode(request).map_err(map_protocol_error)?;
    #[cfg(target_family = "wasm")]
    {
        socket.send_binary(frame.as_ref())
    }
    #[cfg(not(target_family = "wasm"))]
    {
        socket
            .send(Message::Binary(Bytes::from_owner(frame)))
            .map_err(map_websocket_error)
    }
}

fn read_control(
    socket: &mut RithmicWebSocket,
    backend: &RithmicProtocolBackend,
) -> Result<DecodedControlMessage, RithmicSessionError> {
    #[cfg(target_family = "wasm")]
    {
        let frame = socket.read_binary()?;
        backend.decode_control(&frame).map_err(map_protocol_error)
    }
    #[cfg(not(target_family = "wasm"))]
    loop {
        match socket.read().map_err(map_websocket_error)? {
            Message::Binary(frame) => {
                return backend.decode_control(&frame).map_err(map_protocol_error);
            }
            Message::Ping(_) | Message::Pong(_) => {
                socket.flush().map_err(map_websocket_error)?;
            }
            Message::Close(frame) => {
                diagnostic!("Aeris Rithmic WebSocket closed by peer: {frame:?}");
                return Err(RithmicSessionError::Transport);
            }
            Message::Text(_) | Message::Frame(_) => {
                return Err(RithmicSessionError::UnexpectedMessage);
            }
        }
    }
}

#[cfg(target_family = "wasm")]
fn read_binary_until(
    socket: &mut RithmicWebSocket,
    deadline: Instant,
) -> Result<Vec<u8>, RithmicSessionError> {
    if Instant::now() >= deadline {
        return Err(RithmicSessionError::Deadline);
    }
    socket.read_binary()
}

#[cfg(not(target_family = "wasm"))]
fn read_binary_until(
    socket: &mut RithmicWebSocket,
    deadline: Instant,
) -> Result<Bytes, RithmicSessionError> {
    loop {
        if Instant::now() >= deadline {
            return Err(RithmicSessionError::Deadline);
        }
        match socket.read().map_err(map_websocket_error)? {
            Message::Binary(frame) => return Ok(frame),
            Message::Ping(_) | Message::Pong(_) => {
                socket.flush().map_err(map_websocket_error)?;
            }
            Message::Close(frame) => {
                diagnostic!("Aeris Rithmic WebSocket closed by peer: {frame:?}");
                return Err(RithmicSessionError::Transport);
            }
            Message::Text(_) | Message::Frame(_) => {
                return Err(RithmicSessionError::UnexpectedMessage);
            }
        }
    }
}

fn decode_session_message(
    frame: &[u8],
) -> Result<Option<RithmicSessionMessage>, RithmicSessionError> {
    match RithmicProtocolCodec::decode_control(frame) {
        Ok(message) => return Ok(Some(RithmicSessionMessage::Control(message))),
        Err(ProtocolError::UnsupportedTemplate(_)) => {}
        Err(error) => return Err(map_protocol_error(error)),
    }
    match RithmicProtocolCodec::decode_catalog(frame) {
        Ok(message) => return Ok(Some(RithmicSessionMessage::Catalog(message))),
        Err(ProtocolError::UnsupportedTemplate(_)) => {}
        Err(error) => return Err(map_protocol_error(error)),
    }
    match RithmicProtocolCodec::decode_market(frame) {
        Ok(Some(message)) => return Ok(Some(RithmicSessionMessage::Market(message))),
        Ok(None) => return Ok(None),
        Err(ProtocolError::UnsupportedTemplate(_)) => {}
        Err(error) => return Err(map_protocol_error(error)),
    }
    RithmicProtocolCodec::decode_history(frame)
        .map(|message| Some(RithmicSessionMessage::History(message)))
        .map_err(map_protocol_error)
}

#[cfg(target_family = "wasm")]
fn finish_discovery_close(
    socket: &mut RithmicWebSocket,
    _timeout: Duration,
) -> Result<(), RithmicSessionError> {
    socket.close_now();
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
fn finish_discovery_close(
    socket: &mut RithmicWebSocket,
    timeout: Duration,
) -> Result<(), RithmicSessionError> {
    let deadline = Instant::now() + timeout;
    set_deadline(socket, deadline);
    loop {
        if Instant::now() >= deadline {
            return Err(RithmicSessionError::DiscoveryClose);
        }
        match socket.read() {
            Ok(Message::Close(_)) => {
                socket
                    .flush()
                    .map_err(|_| RithmicSessionError::DiscoveryClose)?;
                return Ok(());
            }
            Ok(Message::Ping(_) | Message::Pong(_)) => {
                socket
                    .flush()
                    .map_err(|_| RithmicSessionError::DiscoveryClose)?;
            }
            Err(tungstenite::Error::ConnectionClosed) => return Ok(()),
            Ok(_) | Err(_) => return Err(RithmicSessionError::DiscoveryClose),
        }
    }
}

pub(crate) fn map_protocol_error(error: ProtocolError) -> RithmicSessionError {
    diagnostic!("Rithmic protocol category: {error:?}");
    match error {
        ProtocolError::KitUnavailable => RithmicSessionError::KitUnavailable,
        ProtocolError::TemplateVersionMismatch => RithmicSessionError::SchemaMismatch,
        _ => RithmicSessionError::Protocol,
    }
}

#[cfg(not(target_family = "wasm"))]
fn map_websocket_error(error: tungstenite::Error) -> RithmicSessionError {
    match error {
        tungstenite::Error::Io(error) if is_cancellation(&error) => RithmicSessionError::Cancelled,
        tungstenite::Error::Io(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
            ) =>
        {
            RithmicSessionError::Deadline
        }
        tungstenite::Error::Capacity(detail) => {
            diagnostic!("Aeris Rithmic WebSocket capacity error: {detail}");
            RithmicSessionError::Transport
        }
        other => {
            diagnostic!("Aeris Rithmic WebSocket transport error: {other}");
            RithmicSessionError::Transport
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SYSTEM: &str = "Rithmic Paper Trading";

    fn metadata() -> RithmicLoginMetadata {
        RithmicLoginMetadata {
            plant: RithmicPlant::Ticker,
            gateway: RithmicGateway::Chicago,
            system_name: SYSTEM.to_string(),
            unique_user_id: Some("fixture-unique-user-id".to_string()),
            started_at_utc: "2026-01-02T03:04:05.006Z".to_string(),
        }
    }

    #[test]
    fn session_end_record_distinguishes_confirmed_from_unconfirmed_logout() {
        let login = session_event_record("login", &metadata(), None);
        assert_eq!(
            login,
            serde_json::json!({
                "event": "login",
                "gateway": "rprotocol.rithmic.com",
                "system": SYSTEM,
                "plant": "ticker",
                "unique_user_id": "fixture-unique-user-id",
                "started_at_utc": "2026-01-02T03:04:05.006Z",
                "ended_at_utc": null,
            })
        );
        for (logout_confirmed, logout) in [(true, "confirmed"), (false, "unconfirmed")] {
            let end = session_event_record(
                "end",
                &metadata(),
                Some(SessionEnd {
                    ended_at_utc: "2026-01-02T03:05:00.000Z",
                    logout_confirmed,
                }),
            );
            assert_eq!(
                end,
                serde_json::json!({
                    "event": "end",
                    "gateway": "rprotocol.rithmic.com",
                    "system": SYSTEM,
                    "plant": "ticker",
                    "unique_user_id": "fixture-unique-user-id",
                    "started_at_utc": "2026-01-02T03:04:05.006Z",
                    "ended_at_utc": "2026-01-02T03:05:00.000Z",
                    "logout": logout,
                })
            );
        }
    }
}
