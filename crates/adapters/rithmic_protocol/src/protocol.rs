use core::fmt;
use std::error::Error;
use zeroize::Zeroize;

/// An installed R|Protocol kit was not available when this crate was built.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RithmicKitUnavailable;

/// Runtime-selected protocol backend.
#[derive(Debug)]
pub enum RithmicProtocolBackend {
    Kit,
    Unavailable(RithmicKitUnavailable),
}

impl RithmicProtocolBackend {
    /// Selects the kit-backed codec when build-time protocol generation succeeded.
    #[must_use]
    pub const fn detected() -> Self {
        #[cfg(rithmic_kit)]
        {
            Self::Kit
        }
        #[cfg(not(rithmic_kit))]
        {
            Self::Unavailable(RithmicKitUnavailable)
        }
    }

    /// Reports whether the installed kit was available during this build.
    #[must_use]
    pub const fn is_available(&self) -> bool {
        matches!(self, Self::Kit)
    }

    /// Encodes one allowlisted request when the kit is available.
    ///
    /// # Errors
    ///
    /// Returns a bounded protocol error or [`ProtocolError::KitUnavailable`].
    pub fn encode(&self, request: OutboundRequest<'_>) -> Result<SensitiveFrame, ProtocolError> {
        match self {
            Self::Kit => RithmicProtocolCodec::encode(request),
            Self::Unavailable(_) => Err(ProtocolError::KitUnavailable),
        }
    }

    /// Decodes one bounded control response when the kit is available.
    ///
    /// # Errors
    ///
    /// Returns a bounded protocol error or [`ProtocolError::KitUnavailable`].
    pub fn decode_control(&self, frame: &[u8]) -> Result<DecodedControlMessage, ProtocolError> {
        match self {
            Self::Kit => RithmicProtocolCodec::decode_control(frame),
            Self::Unavailable(_) => Err(ProtocolError::KitUnavailable),
        }
    }

    /// Decodes one bounded read-only market-data update when the kit is available.
    /// Returns `Ok(None)` for a schema-valid marker frame that carries no
    /// market content; the session layer skips those without an event.
    ///
    /// # Errors
    ///
    /// Returns a bounded protocol error or [`ProtocolError::KitUnavailable`].
    pub fn decode_market(
        &self,
        frame: &[u8],
    ) -> Result<Option<crate::DecodedMarketMessage>, ProtocolError> {
        match self {
            Self::Kit => RithmicProtocolCodec::decode_market(frame),
            Self::Unavailable(_) => Err(ProtocolError::KitUnavailable),
        }
    }

    /// Decodes one bounded symbol-search or instrument-reference response.
    ///
    /// # Errors
    ///
    /// Returns a bounded protocol error or [`ProtocolError::KitUnavailable`].
    pub fn decode_catalog(
        &self,
        frame: &[u8],
    ) -> Result<crate::DecodedCatalogMessage, ProtocolError> {
        match self {
            Self::Kit => RithmicProtocolCodec::decode_catalog(frame),
            Self::Unavailable(_) => Err(ProtocolError::KitUnavailable),
        }
    }

    /// Decodes one bounded live or replay bar response.
    ///
    /// # Errors
    ///
    /// Returns a bounded protocol error or [`ProtocolError::KitUnavailable`].
    pub fn decode_history(
        &self,
        frame: &[u8],
    ) -> Result<crate::DecodedHistoryMessage, ProtocolError> {
        match self {
            Self::Kit => RithmicProtocolCodec::decode_history(frame),
            Self::Unavailable(_) => Err(ProtocolError::KitUnavailable),
        }
    }

    /// Decodes one bounded order-plant reply or notification. Returns
    /// `Ok(None)` for a schema-valid no-data row that carries no content.
    ///
    /// # Errors
    ///
    /// Returns a bounded protocol error or [`ProtocolError::KitUnavailable`].
    pub fn decode_order(
        &self,
        frame: &[u8],
    ) -> Result<Option<crate::DecodedOrderMessage>, ProtocolError> {
        match self {
            Self::Kit => RithmicProtocolCodec::decode_order(frame),
            Self::Unavailable(_) => Err(ProtocolError::KitUnavailable),
        }
    }

    /// Decodes one bounded PnL-plant reply or update.
    ///
    /// # Errors
    ///
    /// Returns a bounded protocol error or [`ProtocolError::KitUnavailable`].
    pub fn decode_pnl(&self, frame: &[u8]) -> Result<crate::DecodedPnlMessage, ProtocolError> {
        match self {
            Self::Kit => RithmicProtocolCodec::decode_pnl(frame),
            Self::Unavailable(_) => Err(ProtocolError::KitUnavailable),
        }
    }

    /// Decodes one bounded Repository-plant reply.
    ///
    /// # Errors
    ///
    /// Returns a bounded protocol error or [`ProtocolError::KitUnavailable`].
    pub fn decode_repository(
        &self,
        frame: &[u8],
    ) -> Result<crate::DecodedRepositoryMessage, ProtocolError> {
        match self {
            Self::Kit => RithmicProtocolCodec::decode_repository(frame),
            Self::Unavailable(_) => Err(ProtocolError::KitUnavailable),
        }
    }
}

/// Credentials and identity required for one plant login.
#[derive(Clone, Copy)]
pub struct LoginRequest<'a> {
    pub user: &'a str,
    pub password: &'a str,
    pub app_name: &'a str,
    pub app_version: &'a str,
    pub system_name: &'a str,
    pub plant: RithmicPlant,
}

impl fmt::Debug for LoginRequest<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LoginRequest")
            .field("user", &"[REDACTED]")
            .field("password", &"[REDACTED]")
            .field("app_name", &self.app_name)
            .field("app_version", &self.app_version)
            .field("system_name", &self.system_name)
            .field("plant", &self.plant)
            .finish()
    }
}

/// Rithmic infrastructure plants used by the terminal. Each authenticated
/// connection belongs to exactly one plant.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RithmicPlant {
    Ticker,
    History,
    Order,
    Pnl,
    Repository,
}

impl RithmicPlant {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Ticker => "ticker",
            Self::History => "history",
            Self::Order => "order",
            Self::Pnl => "pnl",
            Self::Repository => "repository",
        }
    }
}

/// Independent data families on the ticker plant's market-data subscription.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RithmicDataFamily {
    Trades = 1,
    Quotes = 2,
    OrderBook = 4,
}

/// Read-only market-data families enabled for one selected instrument.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RithmicReadOnlySubscription(u8);

impl RithmicReadOnlySubscription {
    pub const ALL: Self = Self(Self::LEVEL_ONE.0 | RithmicDataFamily::OrderBook as u8);
    pub const QUOTES_AND_DEPTH: Self =
        Self(RithmicDataFamily::Quotes as u8 | RithmicDataFamily::OrderBook as u8);
    pub const LEVEL_ONE: Self =
        Self(RithmicDataFamily::Trades as u8 | RithmicDataFamily::Quotes as u8);

    pub(crate) fn level_one_fallback(self) -> Option<Self> {
        let level_one = Self(self.0 & Self::LEVEL_ONE.0);
        (self.order_book() && !level_one.is_empty()).then_some(level_one)
    }

    #[cfg(test)]
    pub(crate) const EMPTY: Self = Self(0);

    /// Creates a non-empty read-only market-data selection.
    ///
    /// # Errors
    ///
    /// Returns an error when every market-data family is disabled.
    pub fn try_new(
        families: impl IntoIterator<Item = RithmicDataFamily>,
    ) -> Result<Self, ProtocolError> {
        let selection = Self(
            families
                .into_iter()
                .fold(0, |mask, family| mask | family as u8),
        );
        if selection.is_empty() {
            return Err(ProtocolError::EmptyMarketDataSelection);
        }
        Ok(selection)
    }

    pub(crate) const fn is_empty(self) -> bool {
        self.0 == 0
    }

    #[must_use]
    pub const fn trades(self) -> bool {
        self.0 & RithmicDataFamily::Trades as u8 != 0
    }

    #[must_use]
    pub const fn quotes(self) -> bool {
        self.0 & RithmicDataFamily::Quotes as u8 != 0
    }

    #[must_use]
    pub const fn order_book(self) -> bool {
        self.0 & RithmicDataFamily::OrderBook as u8 != 0
    }
}

/// Complete market-data subscription request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MarketDataSubscription<'a> {
    pub symbol: &'a str,
    pub exchange: &'a str,
    pub action: SubscriptionAction,
    pub subscription: RithmicReadOnlySubscription,
}

/// Read-only depth-by-order subscription request.
///
/// Rithmic's DBO stream is distinct from the aggregate order-book bit carried
/// by [`MarketDataSubscription`]. The ticker plant acknowledges this request
/// before emitting order-level image/update messages.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DepthByOrderSubscription<'a> {
    pub symbol: &'a str,
    pub exchange: &'a str,
    pub action: SubscriptionAction,
}

/// Read-only covering depth-by-order snapshot request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DepthByOrderSnapshotRequest<'a> {
    pub symbol: &'a str,
    pub exchange: &'a str,
}

/// Whether a complete market-data selection is installed or removed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SubscriptionAction {
    Subscribe,
    Unsubscribe,
}

/// Match behavior for a bounded provider symbol search.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SearchPattern {
    Equals,
    Contains,
}

/// Optional provider instrument class used to narrow symbol search.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InstrumentType {
    Future,
    FutureOption,
    FutureStrategy,
    Equity,
    EquityOption,
    EquityStrategy,
    Index,
    IndexOption,
    Spread,
    Synthetic,
}

/// Bounded symbol search request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SymbolSearchRequest<'a> {
    pub search_text: &'a str,
    pub exchange: Option<&'a str>,
    pub product_code: Option<&'a str>,
    pub instrument_type: Option<InstrumentType>,
    pub pattern: SearchPattern,
}

/// Exact instrument metadata lookup.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InstrumentReferenceRequest<'a> {
    pub symbol: &'a str,
    pub exchange: &'a str,
}

/// Provider-supported time-bar family.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TimeBarType {
    Second,
    Minute,
    Daily,
    Weekly,
}

/// Live time-bar subscription.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TimeBarSubscription<'a> {
    pub symbol: &'a str,
    pub exchange: &'a str,
    pub action: SubscriptionAction,
    pub bar_type: TimeBarType,
    pub period: i32,
}

/// Forward time-bar history request over an inclusive Unix-second range.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TimeBarReplayRequest<'a> {
    pub symbol: &'a str,
    pub exchange: &'a str,
    pub bar_type: TimeBarType,
    pub period: i32,
    pub start_seconds: i32,
    pub finish_seconds: i32,
    pub maximum_bars: u16,
    pub correlation_id: Option<&'a str>,
}

/// Live regular tick-bar subscription.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TickBarSubscription<'a> {
    pub symbol: &'a str,
    pub exchange: &'a str,
    pub action: SubscriptionAction,
    pub trades_per_bar: u16,
}

/// Forward regular tick-bar history request over an inclusive Unix-second range.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TickBarReplayRequest<'a> {
    pub symbol: &'a str,
    pub exchange: &'a str,
    pub trades_per_bar: u16,
    pub start_seconds: i32,
    pub finish_seconds: i32,
    pub maximum_bars: u16,
    pub correlation_id: Option<&'a str>,
}

/// Outbound requests accepted by the protocol boundary.
#[derive(Clone, Copy)]
pub enum OutboundRequest<'a> {
    DiscoverSystems,
    Login(LoginRequest<'a>),
    Logout,
    Heartbeat,
    MarketData(MarketDataSubscription<'a>),
    DepthByOrder(DepthByOrderSubscription<'a>),
    DepthByOrderSnapshot(DepthByOrderSnapshotRequest<'a>),
    SearchSymbols(SymbolSearchRequest<'a>),
    /// Lists the time-of-interest product codes of every exchange.
    ProductCodes,
    InstrumentReference(InstrumentReferenceRequest<'a>),
    TimeBarUpdate(TimeBarSubscription<'a>),
    TimeBarReplay(TimeBarReplayRequest<'a>),
    TickBarUpdate(TickBarSubscription<'a>),
    TickBarReplay(TickBarReplayRequest<'a>),
    Order(crate::OrderPlantRequest<'a>),
    Pnl(crate::PnlPlantRequest<'a>),
    Repository(crate::RepositoryPlantRequest<'a>),
}

impl OutboundRequest<'_> {
    /// Reports whether this request may be sent on an authenticated session of
    /// `plant`. Session-level requests are valid on every plant.
    #[must_use]
    pub const fn permitted_on(&self, plant: RithmicPlant) -> bool {
        match self {
            Self::DiscoverSystems | Self::Login(_) | Self::Logout | Self::Heartbeat => true,
            Self::MarketData(_)
            | Self::DepthByOrder(_)
            | Self::DepthByOrderSnapshot(_)
            | Self::SearchSymbols(_)
            | Self::ProductCodes
            | Self::InstrumentReference(_) => matches!(plant, RithmicPlant::Ticker),
            Self::TimeBarUpdate(_)
            | Self::TimeBarReplay(_)
            | Self::TickBarUpdate(_)
            | Self::TickBarReplay(_) => matches!(plant, RithmicPlant::History),
            Self::Order(_) => matches!(plant, RithmicPlant::Order),
            Self::Pnl(_) => matches!(plant, RithmicPlant::Pnl),
            Self::Repository(_) => matches!(plant, RithmicPlant::Repository),
        }
    }
}

impl fmt::Debug for OutboundRequest<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DiscoverSystems => formatter.write_str("DiscoverSystems"),
            Self::Login(request) => request.fmt(formatter),
            Self::Logout => formatter.write_str("Logout"),
            Self::Heartbeat => formatter.write_str("Heartbeat"),
            Self::MarketData(_) => formatter.write_str("MarketData"),
            Self::DepthByOrder(_) => formatter.write_str("DepthByOrder"),
            Self::DepthByOrderSnapshot(_) => formatter.write_str("DepthByOrderSnapshot"),
            Self::SearchSymbols(_) => formatter.write_str("SearchSymbols"),
            Self::ProductCodes => formatter.write_str("ProductCodes"),
            Self::InstrumentReference(_) => formatter.write_str("InstrumentReference"),
            Self::TimeBarUpdate(_) => formatter.write_str("TimeBarUpdate"),
            Self::TimeBarReplay(_) => formatter.write_str("TimeBarReplay"),
            Self::TickBarUpdate(_) => formatter.write_str("TickBarUpdate"),
            Self::TickBarReplay(_) => formatter.write_str("TickBarReplay"),
            Self::Order(request) => request.fmt(formatter),
            Self::Pnl(request) => request.fmt(formatter),
            Self::Repository(request) => request.fmt(formatter),
        }
    }
}

/// Encoded binary WebSocket message that clears its bytes on drop.
pub struct SensitiveFrame(Vec<u8>);

impl SensitiveFrame {
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

impl AsRef<[u8]> for SensitiveFrame {
    fn as_ref(&self) -> &[u8] {
        self.as_bytes()
    }
}

impl fmt::Debug for SensitiveFrame {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SensitiveFrame")
            .field("length", &self.0.len())
            .finish()
    }
}

impl Drop for SensitiveFrame {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

/// Structured reason why a Rithmic `ResponseLogin` (template 11) was refused.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LoginRejectionReason {
    ConcurrentLogin,
    AgreementRequired,
    Other,
}

/// Sanitized control-plane message decoded from one provider WebSocket message.
#[derive(Clone, Debug, PartialEq)]
pub enum DecodedControlMessage {
    Reject,
    ForcedLogout,
    Systems {
        accepted: bool,
        names: Vec<String>,
    },
    Login {
        accepted: bool,
        heartbeat_seconds: Option<f64>,
        unique_user_id: Option<String>,
        rejection: Option<LoginRejectionReason>,
    },
    Logout {
        accepted: bool,
    },
    Heartbeat {
        accepted: bool,
        seconds: Option<i32>,
        microseconds: Option<i32>,
    },
    MarketDataSubscription {
        accepted: bool,
    },
    DepthByOrderSubscription {
        accepted: bool,
    },
}

/// Stateless R|Protocol message codec generated from the installed kit.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RithmicProtocolCodec;

impl RithmicProtocolCodec {
    /// Encodes one allowlisted request as one binary WebSocket message.
    ///
    /// # Errors
    ///
    /// Returns a bounded validation, encoding, or kit-availability error.
    pub fn encode(request: OutboundRequest<'_>) -> Result<SensitiveFrame, ProtocolError> {
        encode_request(request)
    }

    /// Decodes one bounded control-plane WebSocket message.
    ///
    /// # Errors
    ///
    /// Returns an error for oversized, malformed, unsupported, or unbounded input.
    pub fn decode_control(frame: &[u8]) -> Result<DecodedControlMessage, ProtocolError> {
        decode_control(frame)
    }

    /// Decodes one bounded read-only market-data WebSocket message.
    /// Returns `Ok(None)` for a schema-valid marker frame that carries no
    /// market content.
    ///
    /// # Errors
    ///
    /// Returns an error for oversized, malformed, unsupported, or unbounded input.
    pub fn decode_market(
        frame: &[u8],
    ) -> Result<Option<crate::DecodedMarketMessage>, ProtocolError> {
        crate::market::decode(frame)
    }

    /// Decodes one bounded symbol-search or instrument-reference message.
    ///
    /// # Errors
    ///
    /// Returns an error for oversized, malformed, unsupported, or unbounded input.
    pub fn decode_catalog(frame: &[u8]) -> Result<crate::DecodedCatalogMessage, ProtocolError> {
        crate::catalog::decode(frame)
    }

    /// Decodes one bounded live or replay bar message.
    ///
    /// # Errors
    ///
    /// Returns an error for oversized, malformed, unsupported, or unbounded input.
    pub fn decode_history(frame: &[u8]) -> Result<crate::DecodedHistoryMessage, ProtocolError> {
        crate::history::decode(frame)
    }

    /// Decodes one bounded order-plant WebSocket message. Returns `Ok(None)` for
    /// a schema-valid no-data row that carries no content.
    ///
    /// # Errors
    ///
    /// Returns an error for oversized, malformed, unsupported, or unbounded input.
    pub fn decode_order(frame: &[u8]) -> Result<Option<crate::DecodedOrderMessage>, ProtocolError> {
        crate::order_plant::decode(frame)
    }

    /// Decodes one bounded PnL-plant WebSocket message.
    ///
    /// # Errors
    ///
    /// Returns an error for oversized, malformed, unsupported, or unbounded input.
    pub fn decode_pnl(frame: &[u8]) -> Result<crate::DecodedPnlMessage, ProtocolError> {
        crate::pnl_plant::decode(frame)
    }

    /// Decodes one bounded Repository-plant WebSocket message.
    ///
    /// # Errors
    ///
    /// Returns an error for oversized, malformed, unsupported, or unbounded input.
    pub fn decode_repository(
        frame: &[u8],
    ) -> Result<crate::DecodedRepositoryMessage, ProtocolError> {
        crate::repository_plant::decode(frame)
    }
}

/// Bounded protocol or kit-availability failure.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProtocolError {
    KitUnavailable,
    EmptyField(&'static str),
    FieldTooLong {
        field: &'static str,
        maximum: usize,
    },
    ControlCharacter(&'static str),
    InvalidHeartbeat,
    TemplateVersionMismatch,
    EmptyMarketDataSelection,
    InvalidRange,
    RangeTooLong {
        maximum_seconds: i32,
    },
    InvalidQuantity,
    /// A bracket order breaks the named field's rule: it needs at least one
    /// level, positive and distinct tick distances per side, and each side's
    /// quantities must cover the entry exactly.
    InvalidBracket(&'static str),
    UnrepresentableDecimal(&'static str),
    InvalidPeriod,
    InvalidMaximumBars,
    FrameTooLarge {
        requested: usize,
        maximum: usize,
    },
    Decode,
    MissingField(&'static str),
    InvalidNumber(&'static str),
    InvalidPresenceBits,
    InconsistentFields(&'static str),
    ParallelFieldLength(&'static str),
    UnknownEnum(&'static str),
    ResponseCodeShape,
    RejectedDataFrame,
    ForbiddenOutboundTemplate(i32),
    UnsupportedTemplate(i32),
    RepeatedFieldLimitExceeded {
        field: &'static str,
        maximum: usize,
    },
}

impl fmt::Display for ProtocolError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "Rithmic protocol boundary failed: {self:?}")
    }
}

impl Error for ProtocolError {}

#[cfg(rithmic_kit)]
fn encode_request(request: OutboundRequest<'_>) -> Result<SensitiveFrame, ProtocolError> {
    kit::encode_request(request)
}

#[cfg(not(rithmic_kit))]
fn encode_request(_request: OutboundRequest<'_>) -> Result<SensitiveFrame, ProtocolError> {
    Err(ProtocolError::KitUnavailable)
}

#[cfg(rithmic_kit)]
fn decode_control(frame: &[u8]) -> Result<DecodedControlMessage, ProtocolError> {
    kit::decode_control(frame)
}

#[cfg(not(rithmic_kit))]
fn decode_control(_frame: &[u8]) -> Result<DecodedControlMessage, ProtocolError> {
    Err(ProtocolError::KitUnavailable)
}

#[cfg(rithmic_kit)]
mod kit {
    use super::{
        DecodedControlMessage, DepthByOrderSnapshotRequest, InstrumentReferenceRequest,
        InstrumentType, LoginRequest, MarketDataSubscription, OutboundRequest, ProtocolError,
        RithmicPlant, SearchPattern, SensitiveFrame, SubscriptionAction, SymbolSearchRequest,
        TickBarReplayRequest, TickBarSubscription, TimeBarReplayRequest, TimeBarSubscription,
        TimeBarType,
    };
    use crate::generated::rti;
    use prost::Message;
    use zeroize::Zeroize;

    const MAX_FRAME_BYTES: usize = 1024 * 1024;
    const MAX_IDENTITY_BYTES: usize = 256;
    const MAX_TEMPLATE_VERSION_BYTES: usize = 32;
    const MAX_RESPONSE_CODES: usize = 8;
    const MAX_SYSTEMS: usize = 64;
    const MAX_HEARTBEAT_INTERVAL_SECONDS: f64 = 300.0;
    const TEMPLATE_VERSION: &str = env!("RITHMIC_TEMPLATE_VERSION");
    const SYSTEM_INFO_REQUEST: i32 = 16;
    const SYSTEM_INFO_RESPONSE: i32 = 17;
    const LOGIN_REQUEST: i32 = 10;
    const LOGIN_RESPONSE: i32 = 11;
    const LOGOUT_REQUEST: i32 = 12;
    const LOGOUT_RESPONSE: i32 = 13;
    const HEARTBEAT_REQUEST: i32 = 18;
    const HEARTBEAT_RESPONSE: i32 = 19;
    const MARKET_DATA_REQUEST: i32 = 100;
    const MARKET_DATA_RESPONSE: i32 = 101;
    const DEPTH_BY_ORDER_SNAPSHOT_REQUEST: i32 = 115;
    const DEPTH_BY_ORDER_UPDATES_REQUEST: i32 = 117;
    const DEPTH_BY_ORDER_UPDATES_RESPONSE: i32 = 118;
    const REFERENCE_DATA_REQUEST: i32 = 14;
    const SEARCH_SYMBOLS_REQUEST: i32 = 109;
    const PRODUCT_CODES_REQUEST: i32 = 111;
    const TIME_BAR_UPDATE_REQUEST: i32 = 200;
    const TIME_BAR_REPLAY_REQUEST: i32 = 202;
    const TICK_BAR_UPDATE_REQUEST: i32 = 204;
    const TICK_BAR_REPLAY_REQUEST: i32 = 206;
    const REJECT: i32 = 75;
    const FORCED_LOGOUT: i32 = 77;
    /// Session, ticker, and history templates; order- and PnL-plant templates are
    /// allowlisted by their own modules.
    pub(super) const MARKET_OUTBOUND_TEMPLATES: &[i32] = &[
        LOGIN_REQUEST,
        LOGOUT_REQUEST,
        REFERENCE_DATA_REQUEST,
        SYSTEM_INFO_REQUEST,
        HEARTBEAT_REQUEST,
        MARKET_DATA_REQUEST,
        DEPTH_BY_ORDER_SNAPSHOT_REQUEST,
        DEPTH_BY_ORDER_UPDATES_REQUEST,
        SEARCH_SYMBOLS_REQUEST,
        PRODUCT_CODES_REQUEST,
        TIME_BAR_UPDATE_REQUEST,
        TIME_BAR_REPLAY_REQUEST,
        TICK_BAR_UPDATE_REQUEST,
        TICK_BAR_REPLAY_REQUEST,
    ];

    pub(super) fn encode_request(
        request: OutboundRequest<'_>,
    ) -> Result<SensitiveFrame, ProtocolError> {
        let bytes = match request {
            OutboundRequest::DiscoverSystems => rti::RequestRithmicSystemInfo {
                template_id: SYSTEM_INFO_REQUEST,
                user_msg: Vec::new(),
            }
            .encode_to_vec(),
            OutboundRequest::Login(request) => encode_login(request)?,
            OutboundRequest::Logout => rti::RequestLogout {
                template_id: LOGOUT_REQUEST,
                user_msg: Vec::new(),
            }
            .encode_to_vec(),
            OutboundRequest::Heartbeat => rti::RequestHeartbeat {
                template_id: HEARTBEAT_REQUEST,
                user_msg: Vec::new(),
                ssboe: None,
                usecs: None,
            }
            .encode_to_vec(),
            OutboundRequest::MarketData(request) => encode_market_data(request)?,
            OutboundRequest::DepthByOrder(request) => encode_depth_by_order(request)?,
            OutboundRequest::DepthByOrderSnapshot(request) => {
                encode_depth_by_order_snapshot(request)?
            }
            OutboundRequest::SearchSymbols(request) => encode_symbol_search(request)?,
            OutboundRequest::ProductCodes => rti::RequestProductCodes {
                template_id: PRODUCT_CODES_REQUEST,
                user_msg: Vec::new(),
                exchange: None,
                give_toi_products_only: Some(true),
            }
            .encode_to_vec(),
            OutboundRequest::InstrumentReference(request) => encode_instrument_reference(request)?,
            OutboundRequest::TimeBarUpdate(request) => encode_time_bar_update(request)?,
            OutboundRequest::TimeBarReplay(request) => encode_time_bar_replay(request)?,
            OutboundRequest::TickBarUpdate(request) => encode_tick_bar_update(request)?,
            OutboundRequest::TickBarReplay(request) => encode_tick_bar_replay(request)?,
            OutboundRequest::Order(request) => crate::order_plant::encode(request)?,
            OutboundRequest::Pnl(request) => crate::pnl_plant::encode(request)?,
            OutboundRequest::Repository(request) => crate::repository_plant::encode(request)?,
        };
        bound_outbound_frame(bytes)
    }

    pub(super) fn is_outbound_template(template: i32) -> bool {
        MARKET_OUTBOUND_TEMPLATES.contains(&template)
            || crate::order_plant::OUTBOUND_TEMPLATES.contains(&template)
            || crate::pnl_plant::OUTBOUND_TEMPLATES.contains(&template)
            || crate::repository_plant::OUTBOUND_TEMPLATES.contains(&template)
    }

    fn encode_login(request: LoginRequest<'_>) -> Result<Vec<u8>, ProtocolError> {
        validate_field("user", request.user)?;
        validate_field("password", request.password)?;
        validate_field("app_name", request.app_name)?;
        validate_field("app_version", request.app_version)?;
        validate_field("system_name", request.system_name)?;
        let (infra_type, aggregated_quotes) = match request.plant {
            RithmicPlant::Ticker => (rti::request_login::SysInfraType::TickerPlant, Some(false)),
            RithmicPlant::History => (rti::request_login::SysInfraType::HistoryPlant, None),
            RithmicPlant::Order => (rti::request_login::SysInfraType::OrderPlant, None),
            RithmicPlant::Pnl => (rti::request_login::SysInfraType::PnlPlant, None),
            RithmicPlant::Repository => (rti::request_login::SysInfraType::RepositoryPlant, None),
        };
        let mut message = rti::RequestLogin {
            template_id: LOGIN_REQUEST,
            template_version: Some(TEMPLATE_VERSION.to_string()),
            user_msg: Vec::new(),
            user: Some(request.user.to_string()),
            password: Some(request.password.to_string()),
            app_name: Some(request.app_name.to_string()),
            app_version: Some(request.app_version.to_string()),
            system_name: Some(request.system_name.to_string()),
            infra_type: Some(infra_type.into()),
            mac_addr: Vec::new(),
            os_version: None,
            os_platform: None,
            aggregated_quotes,
        };
        let encoded = message.encode_to_vec();
        message.user.as_mut().into_iter().for_each(Zeroize::zeroize);
        message
            .password
            .as_mut()
            .into_iter()
            .for_each(Zeroize::zeroize);
        Ok(encoded)
    }

    fn encode_market_data(request: MarketDataSubscription<'_>) -> Result<Vec<u8>, ProtocolError> {
        validate_field("symbol", request.symbol)?;
        validate_field("exchange", request.exchange)?;
        let update_bits = u32::from(request.subscription.0);
        if update_bits == 0 {
            return Err(ProtocolError::EmptyMarketDataSelection);
        }
        let operation = match request.action {
            SubscriptionAction::Subscribe => rti::request_market_data_update::Request::Subscribe,
            SubscriptionAction::Unsubscribe => {
                rti::request_market_data_update::Request::Unsubscribe
            }
        };
        Ok(rti::RequestMarketDataUpdate {
            template_id: MARKET_DATA_REQUEST,
            user_msg: Vec::new(),
            symbol: Some(request.symbol.to_string()),
            exchange: Some(request.exchange.to_string()),
            request: Some(operation.into()),
            update_bits: Some(update_bits),
        }
        .encode_to_vec())
    }

    fn encode_depth_by_order(
        request: super::DepthByOrderSubscription<'_>,
    ) -> Result<Vec<u8>, ProtocolError> {
        validate_field("symbol", request.symbol)?;
        validate_field("exchange", request.exchange)?;
        let operation = match request.action {
            SubscriptionAction::Subscribe => {
                rti::request_depth_by_order_updates::Request::Subscribe
            }
            SubscriptionAction::Unsubscribe => {
                rti::request_depth_by_order_updates::Request::Unsubscribe
            }
        };
        Ok(rti::RequestDepthByOrderUpdates {
            template_id: DEPTH_BY_ORDER_UPDATES_REQUEST,
            user_msg: Vec::new(),
            request: Some(operation.into()),
            symbol: Some(request.symbol.to_string()),
            exchange: Some(request.exchange.to_string()),
            depth_price: None,
        }
        .encode_to_vec())
    }

    fn encode_depth_by_order_snapshot(
        request: DepthByOrderSnapshotRequest<'_>,
    ) -> Result<Vec<u8>, ProtocolError> {
        validate_field("symbol", request.symbol)?;
        validate_field("exchange", request.exchange)?;
        Ok(rti::RequestDepthByOrderSnapshot {
            template_id: DEPTH_BY_ORDER_SNAPSHOT_REQUEST,
            user_msg: Vec::new(),
            symbol: Some(request.symbol.to_string()),
            exchange: Some(request.exchange.to_string()),
            depth_price: None,
        }
        .encode_to_vec())
    }

    fn encode_symbol_search(request: SymbolSearchRequest<'_>) -> Result<Vec<u8>, ProtocolError> {
        validate_field("search_text", request.search_text)?;
        validate_optional_field("exchange", request.exchange)?;
        validate_optional_field("product_code", request.product_code)?;
        let pattern = match request.pattern {
            SearchPattern::Equals => rti::request_search_symbols::Pattern::Equals,
            SearchPattern::Contains => rti::request_search_symbols::Pattern::Contains,
        };
        let instrument_type = request.instrument_type.map(|instrument_type| {
            match instrument_type {
                InstrumentType::Future => rti::request_search_symbols::InstrumentType::Future,
                InstrumentType::FutureOption => {
                    rti::request_search_symbols::InstrumentType::FutureOption
                }
                InstrumentType::FutureStrategy => {
                    rti::request_search_symbols::InstrumentType::FutureStrategy
                }
                InstrumentType::Equity => rti::request_search_symbols::InstrumentType::Equity,
                InstrumentType::EquityOption => {
                    rti::request_search_symbols::InstrumentType::EquityOption
                }
                InstrumentType::EquityStrategy => {
                    rti::request_search_symbols::InstrumentType::EquityStrategy
                }
                InstrumentType::Index => rti::request_search_symbols::InstrumentType::Index,
                InstrumentType::IndexOption => {
                    rti::request_search_symbols::InstrumentType::IndexOption
                }
                InstrumentType::Spread => rti::request_search_symbols::InstrumentType::Spread,
                InstrumentType::Synthetic => rti::request_search_symbols::InstrumentType::Synthetic,
            }
            .into()
        });
        Ok(rti::RequestSearchSymbols {
            template_id: SEARCH_SYMBOLS_REQUEST,
            user_msg: Vec::new(),
            search_text: Some(request.search_text.to_string()),
            exchange: request.exchange.map(str::to_string),
            product_code: request.product_code.map(str::to_string),
            instrument_type,
            pattern: Some(pattern.into()),
        }
        .encode_to_vec())
    }

    fn encode_instrument_reference(
        request: InstrumentReferenceRequest<'_>,
    ) -> Result<Vec<u8>, ProtocolError> {
        validate_identity(request.symbol, request.exchange)?;
        Ok(rti::RequestReferenceData {
            template_id: REFERENCE_DATA_REQUEST,
            user_msg: Vec::new(),
            symbol: Some(request.symbol.to_string()),
            exchange: Some(request.exchange.to_string()),
        }
        .encode_to_vec())
    }

    fn encode_time_bar_update(request: TimeBarSubscription<'_>) -> Result<Vec<u8>, ProtocolError> {
        validate_identity(request.symbol, request.exchange)?;
        let (bar_type, period) = time_bar_fields(request.bar_type, request.period)?;
        Ok(rti::RequestTimeBarUpdate {
            template_id: TIME_BAR_UPDATE_REQUEST,
            user_msg: Vec::new(),
            symbol: Some(request.symbol.to_string()),
            exchange: Some(request.exchange.to_string()),
            request: Some(subscription_action(request.action).into()),
            bar_type: Some(bar_type),
            bar_type_period: Some(period),
        }
        .encode_to_vec())
    }

    fn encode_time_bar_replay(request: TimeBarReplayRequest<'_>) -> Result<Vec<u8>, ProtocolError> {
        validate_identity(request.symbol, request.exchange)?;
        validate_replay_range(
            request.start_seconds,
            request.finish_seconds,
            request.maximum_bars,
        )?;
        let (bar_type, period) = time_bar_fields(request.bar_type, request.period)?;
        Ok(rti::RequestTimeBarReplay {
            template_id: TIME_BAR_REPLAY_REQUEST,
            user_msg: request
                .correlation_id
                .map_or_else(Vec::new, |id| vec![id.to_string()]),
            symbol: Some(request.symbol.to_string()),
            exchange: Some(request.exchange.to_string()),
            bar_type: Some(bar_type),
            bar_type_period: Some(period),
            start_index: Some(request.start_seconds),
            finish_index: Some(request.finish_seconds),
            user_max_count: Some(i32::from(request.maximum_bars)),
            direction: Some(rti::request_time_bar_replay::Direction::First.into()),
            time_order: Some(rti::request_time_bar_replay::TimeOrder::Forwards.into()),
            resume_bars: Some(false),
        }
        .encode_to_vec())
    }

    fn encode_tick_bar_update(request: TickBarSubscription<'_>) -> Result<Vec<u8>, ProtocolError> {
        validate_identity(request.symbol, request.exchange)?;
        let trades = validate_trades_per_bar(request.trades_per_bar)?;
        Ok(rti::RequestTickBarUpdate {
            template_id: TICK_BAR_UPDATE_REQUEST,
            user_msg: Vec::new(),
            symbol: Some(request.symbol.to_string()),
            exchange: Some(request.exchange.to_string()),
            request: Some(tick_subscription_action(request.action).into()),
            bar_type: Some(rti::request_tick_bar_update::BarType::TickBar.into()),
            bar_sub_type: Some(rti::request_tick_bar_update::BarSubType::Regular.into()),
            bar_type_specifier: Some(trades),
            custom_session_open_ssm: None,
            custom_session_close_ssm: None,
        }
        .encode_to_vec())
    }

    fn encode_tick_bar_replay(request: TickBarReplayRequest<'_>) -> Result<Vec<u8>, ProtocolError> {
        validate_identity(request.symbol, request.exchange)?;
        validate_replay_range(
            request.start_seconds,
            request.finish_seconds,
            request.maximum_bars,
        )?;
        let trades = validate_trades_per_bar(request.trades_per_bar)?;
        Ok(rti::RequestTickBarReplay {
            template_id: TICK_BAR_REPLAY_REQUEST,
            user_msg: request
                .correlation_id
                .map_or_else(Vec::new, |id| vec![id.to_string()]),
            symbol: Some(request.symbol.to_string()),
            exchange: Some(request.exchange.to_string()),
            bar_type: Some(rti::request_tick_bar_replay::BarType::TickBar.into()),
            bar_sub_type: Some(rti::request_tick_bar_replay::BarSubType::Regular.into()),
            bar_type_specifier: Some(trades),
            start_index: Some(request.start_seconds),
            finish_index: Some(request.finish_seconds),
            user_max_count: Some(i32::from(request.maximum_bars)),
            custom_session_open_ssm: None,
            custom_session_close_ssm: None,
            direction: Some(rti::request_tick_bar_replay::Direction::First.into()),
            time_order: Some(rti::request_tick_bar_replay::TimeOrder::Forwards.into()),
            resume_bars: Some(false),
        }
        .encode_to_vec())
    }

    fn validate_identity(symbol: &str, exchange: &str) -> Result<(), ProtocolError> {
        validate_field("symbol", symbol)?;
        validate_field("exchange", exchange)
    }

    fn validate_optional_field(
        field: &'static str,
        value: Option<&str>,
    ) -> Result<(), ProtocolError> {
        value.map_or(Ok(()), |value| validate_field(field, value))
    }

    fn subscription_action(action: SubscriptionAction) -> rti::request_time_bar_update::Request {
        match action {
            SubscriptionAction::Subscribe => rti::request_time_bar_update::Request::Subscribe,
            SubscriptionAction::Unsubscribe => rti::request_time_bar_update::Request::Unsubscribe,
        }
    }

    fn tick_subscription_action(
        action: SubscriptionAction,
    ) -> rti::request_tick_bar_update::Request {
        match action {
            SubscriptionAction::Subscribe => rti::request_tick_bar_update::Request::Subscribe,
            SubscriptionAction::Unsubscribe => rti::request_tick_bar_update::Request::Unsubscribe,
        }
    }

    fn time_bar_fields(bar_type: TimeBarType, period: i32) -> Result<(i32, i32), ProtocolError> {
        let maximum = match bar_type {
            TimeBarType::Second => 86_400,
            TimeBarType::Minute => 1_440,
            TimeBarType::Daily | TimeBarType::Weekly => 365,
        };
        if !(1..=maximum).contains(&period) {
            return Err(ProtocolError::InvalidPeriod);
        }
        let bar_type = match bar_type {
            TimeBarType::Second => rti::request_time_bar_update::BarType::SecondBar,
            TimeBarType::Minute => rti::request_time_bar_update::BarType::MinuteBar,
            TimeBarType::Daily => rti::request_time_bar_update::BarType::DailyBar,
            TimeBarType::Weekly => rti::request_time_bar_update::BarType::WeeklyBar,
        };
        Ok((bar_type.into(), period))
    }

    fn validate_replay_range(
        start_seconds: i32,
        finish_seconds: i32,
        maximum_bars: u16,
    ) -> Result<(), ProtocolError> {
        if start_seconds < 0 || start_seconds > finish_seconds {
            return Err(ProtocolError::InvalidRange);
        }
        if maximum_bars == 0 || maximum_bars > 10_000 {
            return Err(ProtocolError::InvalidMaximumBars);
        }
        Ok(())
    }

    fn validate_trades_per_bar(trades_per_bar: u16) -> Result<String, ProtocolError> {
        if trades_per_bar == 0 || trades_per_bar > 10_000 {
            return Err(ProtocolError::InvalidPeriod);
        }
        Ok(trades_per_bar.to_string())
    }

    fn bound_outbound_frame(bytes: Vec<u8>) -> Result<SensitiveFrame, ProtocolError> {
        if bytes.len() > MAX_FRAME_BYTES {
            return Err(ProtocolError::FrameTooLarge {
                requested: bytes.len(),
                maximum: MAX_FRAME_BYTES,
            });
        }
        let template = rti::MessageType::decode(bytes.as_slice())
            .map_err(|_| ProtocolError::Decode)?
            .template_id;
        if !is_outbound_template(template) {
            return Err(ProtocolError::ForbiddenOutboundTemplate(template));
        }
        Ok(SensitiveFrame(bytes))
    }

    pub(super) fn decode_control(frame: &[u8]) -> Result<DecodedControlMessage, ProtocolError> {
        if frame.len() > MAX_FRAME_BYTES {
            return Err(ProtocolError::FrameTooLarge {
                requested: frame.len(),
                maximum: MAX_FRAME_BYTES,
            });
        }
        let message_type = rti::MessageType::decode(frame).map_err(|_| ProtocolError::Decode)?;
        match message_type.template_id {
            REJECT => {
                let response = rti::Reject::decode(frame).map_err(|_| ProtocolError::Decode)?;
                validate_response_fields(&response.user_msg, &response.rp_code)?;
                aeris_observability::diagnostic!(
                    "Aeris Rithmic control reject (template 75): rp_code={:?}",
                    response.rp_code
                );
                Ok(DecodedControlMessage::Reject)
            }
            FORCED_LOGOUT => {
                let _response =
                    rti::ForcedLogout::decode(frame).map_err(|_| ProtocolError::Decode)?;
                aeris_observability::diagnostic!("Aeris Rithmic forced logout (template 77)");
                Ok(DecodedControlMessage::ForcedLogout)
            }
            SYSTEM_INFO_RESPONSE => decode_systems(frame),
            LOGIN_RESPONSE => decode_login(frame),
            LOGOUT_RESPONSE => decode_logout(frame),
            HEARTBEAT_RESPONSE => {
                let response =
                    rti::ResponseHeartbeat::decode(frame).map_err(|_| ProtocolError::Decode)?;
                validate_response_fields(&response.user_msg, &response.rp_code)?;
                validate_heartbeat(response.ssboe, response.usecs)?;
                Ok(DecodedControlMessage::Heartbeat {
                    accepted: accepted(&response.rp_code),
                    seconds: response.ssboe,
                    microseconds: response.usecs,
                })
            }
            MARKET_DATA_RESPONSE => {
                let response = rti::ResponseMarketDataUpdate::decode(frame)
                    .map_err(|_| ProtocolError::Decode)?;
                Ok(DecodedControlMessage::MarketDataSubscription {
                    accepted: subscription_accepted(
                        &response.user_msg,
                        &response.rp_code,
                        MARKET_DATA_RESPONSE,
                    )?,
                })
            }
            DEPTH_BY_ORDER_UPDATES_RESPONSE => {
                let response = rti::ResponseDepthByOrderUpdates::decode(frame)
                    .map_err(|_| ProtocolError::Decode)?;
                Ok(DecodedControlMessage::DepthByOrderSubscription {
                    accepted: subscription_accepted(
                        &response.user_msg,
                        &response.rp_code,
                        DEPTH_BY_ORDER_UPDATES_RESPONSE,
                    )?,
                })
            }
            template => Err(ProtocolError::UnsupportedTemplate(template)),
        }
    }

    fn decode_logout(frame: &[u8]) -> Result<DecodedControlMessage, ProtocolError> {
        let response = rti::ResponseLogout::decode(frame).map_err(|_| ProtocolError::Decode)?;
        validate_response_fields(&response.user_msg, &response.rp_code)?;
        let accepted = accepted(&response.rp_code);
        if !accepted {
            aeris_observability::diagnostic!(
                "Aeris Rithmic logout rejected (template 13): rp_code={:?}",
                response.rp_code
            );
        }
        Ok(DecodedControlMessage::Logout { accepted })
    }

    fn subscription_accepted(
        user_msg: &[String],
        codes: &[String],
        template: i32,
    ) -> Result<bool, ProtocolError> {
        validate_response_fields(user_msg, codes)?;
        let accepted = accepted(codes);
        if !accepted {
            aeris_observability::diagnostic!(
                "Aeris Rithmic subscription rejected (template {template}): rp_code={codes:?}"
            );
        }
        Ok(accepted)
    }

    fn decode_systems(frame: &[u8]) -> Result<DecodedControlMessage, ProtocolError> {
        let response =
            rti::ResponseRithmicSystemInfo::decode(frame).map_err(|_| ProtocolError::Decode)?;
        validate_response_fields(&response.user_msg, &response.rp_code)?;
        bound_repeated(
            "system_info.system_name",
            response.system_name.len(),
            MAX_SYSTEMS,
        )?;
        bound_repeated(
            "system_info.has_aggregated_quotes",
            response.has_aggregated_quotes.len(),
            MAX_SYSTEMS,
        )?;
        for name in &response.system_name {
            validate_field("system_name", name)?;
        }
        Ok(DecodedControlMessage::Systems {
            accepted: accepted(&response.rp_code),
            names: response.system_name,
        })
    }

    fn decode_login(frame: &[u8]) -> Result<DecodedControlMessage, ProtocolError> {
        let response = rti::ResponseLogin::decode(frame).map_err(|_| ProtocolError::Decode)?;
        validate_response_fields(&response.user_msg, &response.rp_code)?;
        let is_accepted = accepted(&response.rp_code);
        if !is_accepted {
            aeris_observability::diagnostic!(
                "Aeris Rithmic login rejected (template 11): rp_code={:?}",
                response.rp_code
            );
        }
        if is_accepted
            && !response
                .template_version
                .as_deref()
                .is_some_and(valid_template_version)
        {
            return Err(ProtocolError::TemplateVersionMismatch);
        }
        let heartbeat_seconds = response.heartbeat_interval;
        if is_accepted
            && heartbeat_seconds.is_none_or(|value| {
                !value.is_finite() || value <= 0.0 || value > MAX_HEARTBEAT_INTERVAL_SECONDS
            })
        {
            return Err(ProtocolError::InvalidHeartbeat);
        }
        if let Some(unique_user_id) = response.unique_user_id.as_deref() {
            validate_field("unique_user_id", unique_user_id)?;
        }
        let rejection =
            (!is_accepted).then(|| classify_login_rejection(&response.rp_code, &response.user_msg));
        Ok(DecodedControlMessage::Login {
            accepted: is_accepted,
            heartbeat_seconds,
            unique_user_id: response.unique_user_id,
            rejection,
        })
    }

    fn classify_login_rejection(
        rp_code: &[String],
        user_msg: &[String],
    ) -> super::LoginRejectionReason {
        for field in rp_code.iter().chain(user_msg.iter()) {
            let lower = field.to_ascii_lowercase();
            if lower.contains("concurrent")
                || lower.contains("already logged in")
                || lower.contains("another session")
                || lower.contains("active session")
                || lower.contains("duplicate login")
                || lower.contains("session limit")
                || lower.contains("max logins")
                || lower.contains("maximum logins")
                || lower.contains("exceeded")
            {
                return super::LoginRejectionReason::ConcurrentLogin;
            }
            if lower.contains("agreement") || lower.contains("not signed") {
                return super::LoginRejectionReason::AgreementRequired;
            }
        }
        super::LoginRejectionReason::Other
    }

    fn valid_template_version(version: &str) -> bool {
        !version.is_empty()
            && version.len() <= MAX_TEMPLATE_VERSION_BYTES
            && version
                .chars()
                .all(|character| character.is_ascii_digit() || character == '.')
            && version.chars().any(|character| character.is_ascii_digit())
    }

    fn validate_response_fields(
        user_messages: &[String],
        codes: &[String],
    ) -> Result<(), ProtocolError> {
        bound_repeated("user_msg", user_messages.len(), 2)?;
        for message in user_messages {
            validate_field("user_msg", message)?;
        }
        if codes == ["0"] {
            return Ok(());
        }
        let Some((code, details)) = codes.split_first() else {
            return Err(ProtocolError::ResponseCodeShape);
        };
        if codes.len() > MAX_RESPONSE_CODES || !code.parse::<u32>().is_ok_and(|value| value > 0) {
            return Err(ProtocolError::ResponseCodeShape);
        }
        validate_field("rp_code", code)?;
        for detail in details {
            validate_field("rp_code_detail", detail)?;
        }
        Ok(())
    }

    fn accepted(codes: &[String]) -> bool {
        codes.len() == 1 && codes[0] == "0"
    }

    fn validate_heartbeat(
        seconds: Option<i32>,
        microseconds: Option<i32>,
    ) -> Result<(), ProtocolError> {
        if seconds.is_some_and(|value| value < 0)
            || microseconds.is_some_and(|value| !(0..1_000_000).contains(&value))
            || seconds.is_some() != microseconds.is_some()
        {
            return Err(ProtocolError::InvalidHeartbeat);
        }
        Ok(())
    }

    fn validate_field(field: &'static str, value: &str) -> Result<(), ProtocolError> {
        if value.is_empty() {
            return Err(ProtocolError::EmptyField(field));
        }
        if value.len() > MAX_IDENTITY_BYTES {
            return Err(ProtocolError::FieldTooLong {
                field,
                maximum: MAX_IDENTITY_BYTES,
            });
        }
        if value.chars().any(char::is_control) {
            return Err(ProtocolError::ControlCharacter(field));
        }
        Ok(())
    }

    fn bound_repeated(
        field: &'static str,
        length: usize,
        maximum: usize,
    ) -> Result<(), ProtocolError> {
        if length > maximum {
            return Err(ProtocolError::RepeatedFieldLimitExceeded { field, maximum });
        }
        Ok(())
    }
}

#[cfg(all(test, rithmic_kit))]
mod tests {
    use super::*;
    use crate::{RITHMIC_APPLICATION_NAME, generated::rti};
    use prost::Message;

    fn template_id(frame: &SensitiveFrame) -> i32 {
        rti::MessageType::decode(frame.as_bytes())
            .expect("allowlisted frame has a template ID")
            .template_id
    }

    const FIXTURE_ACCOUNT: crate::RithmicAccountKey<'static> = crate::RithmicAccountKey {
        fcm: "fixture-fcm",
        ib: "fixture-ib",
        account_id: "fixture-account",
    };

    fn fixture_price(units: i64) -> crate::RithmicDecimal {
        crate::RithmicDecimal::try_new(units, 2).expect("fixture scale is bounded")
    }

    use crate::{
        AccountListRequest, AccountRmsInfoRequest, BracketLevelUpdateRequest, BracketOrderRequest,
        CancelAllOrdersRequest, CancelOrderRequest, ExchangePermissionsRequest,
        ExecutionReplayRequest, ExitPositionRequest, FillHistoryRequest, ModifyOrderRequest,
        NewOrderRequest, OrderPlantRequest, PnlPlantRequest, PnlPositionUpdatesRequest,
        RithmicBracketLevel, RithmicOrderDuration, RithmicOrderPlacement, RithmicOrderSide,
        RithmicOrderType, RithmicUserType, TradeRoutesRequest,
    };

    fn ticker_requests() -> [OutboundRequest<'static>; 10] {
        [
            OutboundRequest::DiscoverSystems,
            OutboundRequest::Login(LoginRequest {
                user: "fixture-user",
                password: "fixture-password",
                app_name: RITHMIC_APPLICATION_NAME,
                app_version: "0.1.0",
                system_name: "Rithmic Test",
                plant: RithmicPlant::Ticker,
            }),
            OutboundRequest::Logout,
            OutboundRequest::Heartbeat,
            OutboundRequest::MarketData(MarketDataSubscription {
                symbol: "ESM7",
                exchange: "CME",
                action: SubscriptionAction::Subscribe,
                subscription: crate::RithmicReadOnlySubscription::ALL,
            }),
            OutboundRequest::DepthByOrder(DepthByOrderSubscription {
                symbol: "ESM7",
                exchange: "CME",
                action: SubscriptionAction::Subscribe,
            }),
            OutboundRequest::DepthByOrderSnapshot(DepthByOrderSnapshotRequest {
                symbol: "ESM7",
                exchange: "CME",
            }),
            OutboundRequest::SearchSymbols(SymbolSearchRequest {
                search_text: "ES",
                exchange: Some("CME"),
                product_code: None,
                instrument_type: Some(InstrumentType::Future),
                pattern: SearchPattern::Contains,
            }),
            OutboundRequest::ProductCodes,
            OutboundRequest::InstrumentReference(InstrumentReferenceRequest {
                symbol: "ESM7",
                exchange: "CME",
            }),
        ]
    }

    fn history_requests() -> [OutboundRequest<'static>; 4] {
        [
            OutboundRequest::TimeBarUpdate(TimeBarSubscription {
                symbol: "ESM7",
                exchange: "CME",
                action: SubscriptionAction::Subscribe,
                bar_type: TimeBarType::Minute,
                period: 1,
            }),
            OutboundRequest::TimeBarReplay(TimeBarReplayRequest {
                symbol: "ESM7",
                exchange: "CME",
                bar_type: TimeBarType::Minute,
                period: 1,
                start_seconds: 1_800_000_000,
                finish_seconds: 1_800_003_600,
                maximum_bars: 100,
                correlation_id: Some("req:1"),
            }),
            OutboundRequest::TickBarUpdate(TickBarSubscription {
                symbol: "ESM7",
                exchange: "CME",
                action: SubscriptionAction::Subscribe,
                trades_per_bar: 100,
            }),
            OutboundRequest::TickBarReplay(TickBarReplayRequest {
                symbol: "ESM7",
                exchange: "CME",
                trades_per_bar: 100,
                start_seconds: 1_800_000_000,
                finish_seconds: 1_800_003_600,
                maximum_bars: 100,
                correlation_id: Some("req:2"),
            }),
        ]
    }

    fn entry_request() -> NewOrderRequest<'static> {
        NewOrderRequest {
            account: FIXTURE_ACCOUNT,
            user_tag: "fixture-client-order-1",
            symbol: "ESM7",
            exchange: "CME",
            trade_route: "fixture-route",
            side: RithmicOrderSide::Buy,
            quantity: 1,
            duration: RithmicOrderDuration::Day,
            order_type: RithmicOrderType::Limit {
                price: fixture_price(510_025),
            },
            placement: RithmicOrderPlacement::Manual,
        }
    }

    fn order_requests() -> [OrderPlantRequest<'static>; 10] {
        let entry = entry_request();
        [
            OrderPlantRequest::LoginInfo,
            OrderPlantRequest::AccountList(AccountListRequest {
                fcm_id: Some("fixture-fcm"),
                ib_id: Some("fixture-ib"),
                user_type: Some(RithmicUserType::Trader),
            }),
            OrderPlantRequest::AccountRmsInfo(AccountRmsInfoRequest {
                fcm_id: Some("fixture-fcm"),
                ib_id: Some("fixture-ib"),
                user_type: Some(RithmicUserType::Trader),
            }),
            OrderPlantRequest::ExchangePermissions(ExchangePermissionsRequest {
                user: Some("fixture-user"),
            }),
            OrderPlantRequest::SubscribeOrderUpdates(FIXTURE_ACCOUNT),
            OrderPlantRequest::TradeRoutes(TradeRoutesRequest {
                subscribe_for_updates: true,
            }),
            OrderPlantRequest::NewOrder(entry),
            OrderPlantRequest::ModifyOrder(ModifyOrderRequest {
                account: FIXTURE_ACCOUNT,
                basket_id: "fixture-basket",
                symbol: "ESM7",
                exchange: "CME",
                quantity: 2,
                order_type: RithmicOrderType::Limit {
                    price: fixture_price(510_000),
                },
                placement: RithmicOrderPlacement::Manual,
            }),
            OrderPlantRequest::CancelOrder(CancelOrderRequest {
                account: FIXTURE_ACCOUNT,
                basket_id: "fixture-basket",
                placement: RithmicOrderPlacement::Manual,
            }),
            OrderPlantRequest::ShowOrders(FIXTURE_ACCOUNT),
        ]
    }

    fn bracket_and_account_requests() -> [OrderPlantRequest<'static>; 10] {
        let entry = entry_request();
        let level_update = BracketLevelUpdateRequest {
            account: FIXTURE_ACCOUNT,
            basket_id: "fixture-basket",
            current_ticks: 8,
            new_ticks: 12,
        };
        [
            OrderPlantRequest::BracketOrder(BracketOrderRequest {
                entry,
                user_type: RithmicUserType::Trader,
                targets: &[RithmicBracketLevel {
                    quantity: 1,
                    ticks: 8,
                }],
                stops: &[RithmicBracketLevel {
                    quantity: 1,
                    ticks: 12,
                }],
            }),
            OrderPlantRequest::UpdateTargetLevel(level_update),
            OrderPlantRequest::UpdateStopLevel(level_update),
            OrderPlantRequest::SubscribeBracketUpdates(FIXTURE_ACCOUNT),
            OrderPlantRequest::ShowBrackets(FIXTURE_ACCOUNT),
            OrderPlantRequest::ShowBracketStops(FIXTURE_ACCOUNT),
            OrderPlantRequest::CancelAllOrders(CancelAllOrdersRequest {
                account: FIXTURE_ACCOUNT,
                user_type: RithmicUserType::Trader,
                placement: RithmicOrderPlacement::Manual,
            }),
            OrderPlantRequest::ExitPosition(ExitPositionRequest {
                account: FIXTURE_ACCOUNT,
                symbol: "ESM7",
                exchange: "CME",
                placement: RithmicOrderPlacement::Manual,
            }),
            OrderPlantRequest::ReplayExecutions(ExecutionReplayRequest {
                account: FIXTURE_ACCOUNT,
                start_seconds: 1_800_000_000,
                finish_seconds: 1_800_003_600,
            }),
            OrderPlantRequest::ShowFillHistory(FillHistoryRequest {
                account: FIXTURE_ACCOUNT,
                start_seconds: 1_800_000_000,
                finish_seconds: 1_800_003_600,
                maximum_records: Some(100),
            }),
        ]
    }

    fn every_outbound_request() -> Vec<OutboundRequest<'static>> {
        let mut requests = Vec::from(ticker_requests());
        requests.extend(history_requests());
        requests.extend(
            order_requests()
                .into_iter()
                .chain(bracket_and_account_requests())
                .map(OutboundRequest::Order),
        );
        requests.extend(
            [
                PnlPlantRequest::PositionUpdates(PnlPositionUpdatesRequest {
                    account: FIXTURE_ACCOUNT,
                    action: SubscriptionAction::Subscribe,
                }),
                PnlPlantRequest::PositionSnapshot(FIXTURE_ACCOUNT),
            ]
            .into_iter()
            .map(OutboundRequest::Pnl),
        );
        requests
    }

    #[test]
    fn market_data_wire_bits_preserve_every_stream_combination() {
        use RithmicDataFamily::{OrderBook, Quotes, Trades};
        use rti::request_market_data_update::Request;
        let cases = [
            (
                RithmicReadOnlySubscription::try_new([Trades]).expect("trades"),
                1,
            ),
            (
                RithmicReadOnlySubscription::try_new([Quotes]).expect("quotes"),
                2,
            ),
            (RithmicReadOnlySubscription::LEVEL_ONE, 3),
            (
                RithmicReadOnlySubscription::try_new([OrderBook]).expect("depth"),
                4,
            ),
            (
                RithmicReadOnlySubscription::try_new([Trades, OrderBook])
                    .expect("trades and depth"),
                5,
            ),
            (RithmicReadOnlySubscription::QUOTES_AND_DEPTH, 6),
            (RithmicReadOnlySubscription::ALL, 7),
        ];
        for (action, operation) in [
            (SubscriptionAction::Subscribe, Request::Subscribe),
            (SubscriptionAction::Unsubscribe, Request::Unsubscribe),
        ] {
            for (subscription, bits) in cases {
                let frame = RithmicProtocolCodec::encode(OutboundRequest::MarketData(
                    MarketDataSubscription {
                        action,
                        subscription,
                        symbol: "ESM7",
                        exchange: "CME",
                    },
                ))
                .expect("market update encodes");
                let request = rti::RequestMarketDataUpdate::decode(frame.as_bytes())
                    .expect("market update decodes");
                assert_eq!(request.template_id, 100);
                assert_eq!(request.update_bits, Some(bits));
                assert_eq!(request.request, Some(operation.into()));
            }
        }
    }

    #[test]
    fn outbound_surface_emits_only_allowlisted_templates() {
        let emitted = every_outbound_request()
            .into_iter()
            .map(|request| {
                let frame = RithmicProtocolCodec::encode(request).expect("request encodes");
                template_id(&frame)
            })
            .collect::<Vec<_>>();
        assert_eq!(
            emitted,
            [
                16, 10, 12, 18, 100, 117, 115, 109, 111, 14, 200, 202, 204, 206, 300, 302, 304,
                342, 308, 310, 312, 314, 316, 320, 330, 332, 334, 336, 338, 340, 346, 3504, 3506,
                3512, 400, 402
            ]
        );
        assert_eq!(
            emitted.len(),
            kit::MARKET_OUTBOUND_TEMPLATES.len()
                + crate::order_plant::OUTBOUND_TEMPLATES.len()
                + crate::pnl_plant::OUTBOUND_TEMPLATES.len(),
            "the test must enumerate every public outbound request variant"
        );
        assert!(
            emitted
                .iter()
                .all(|template| kit::is_outbound_template(*template))
        );
        for unsupported in [328, 344, 3500, 3502] {
            assert!(
                !kit::is_outbound_template(unsupported),
                "template {unsupported} is not part of the supported surface"
            );
        }
    }

    #[test]
    fn product_code_listing_asks_every_exchange_for_time_of_interest_products() {
        let frame = RithmicProtocolCodec::encode(OutboundRequest::ProductCodes)
            .expect("product-code listing encodes");
        let request = rti::RequestProductCodes::decode(frame.as_bytes())
            .expect("product-code listing decodes");
        assert_eq!(request.template_id, 111);
        assert_eq!(request.exchange, None);
        assert_eq!(request.give_toi_products_only, Some(true));
    }

    #[test]
    fn plant_scoped_requests_are_permitted_only_on_their_plant() {
        let plants = [
            RithmicPlant::Ticker,
            RithmicPlant::History,
            RithmicPlant::Order,
            RithmicPlant::Pnl,
            RithmicPlant::Repository,
        ];
        for request in every_outbound_request() {
            let permitted = plants
                .into_iter()
                .filter(|plant| request.permitted_on(*plant))
                .collect::<Vec<_>>();
            let expected: &[RithmicPlant] = match request {
                OutboundRequest::DiscoverSystems
                | OutboundRequest::Login(_)
                | OutboundRequest::Logout
                | OutboundRequest::Heartbeat => &plants,
                OutboundRequest::MarketData(_)
                | OutboundRequest::DepthByOrder(_)
                | OutboundRequest::DepthByOrderSnapshot(_)
                | OutboundRequest::SearchSymbols(_)
                | OutboundRequest::ProductCodes
                | OutboundRequest::InstrumentReference(_) => &[RithmicPlant::Ticker],
                OutboundRequest::TimeBarUpdate(_)
                | OutboundRequest::TimeBarReplay(_)
                | OutboundRequest::TickBarUpdate(_)
                | OutboundRequest::TickBarReplay(_) => &[RithmicPlant::History],
                OutboundRequest::Order(_) => &[RithmicPlant::Order],
                OutboundRequest::Pnl(_) => &[RithmicPlant::Pnl],
                OutboundRequest::Repository(_) => &[RithmicPlant::Repository],
            };
            assert_eq!(permitted, expected, "{request:?}");
        }
    }

    #[test]
    fn control_responses_decode_to_bounded_sanitized_messages() {
        let systems = rti::ResponseRithmicSystemInfo {
            template_id: 17,
            user_msg: Vec::new(),
            rp_code: vec!["0".to_string()],
            system_name: vec!["Rithmic Test".to_string()],
            has_aggregated_quotes: vec![false],
        }
        .encode_to_vec();
        assert_eq!(
            RithmicProtocolCodec::decode_control(&systems).expect("systems decode"),
            DecodedControlMessage::Systems {
                accepted: true,
                names: vec!["Rithmic Test".to_string()],
            }
        );

        let reject = rti::Reject {
            template_id: 75,
            user_msg: vec!["provider detail".to_string()],
            rp_code: vec!["1".to_string(), "rejected".to_string()],
        }
        .encode_to_vec();
        assert_eq!(
            RithmicProtocolCodec::decode_control(&reject).expect("reject decodes"),
            DecodedControlMessage::Reject
        );

        let forced_logout = rti::ForcedLogout { template_id: 77 }.encode_to_vec();
        assert_eq!(
            RithmicProtocolCodec::decode_control(&forced_logout).expect("forced logout decodes"),
            DecodedControlMessage::ForcedLogout
        );

        let malformed_codes = rti::ResponseRithmicSystemInfo {
            template_id: 17,
            user_msg: Vec::new(),
            rp_code: Vec::new(),
            system_name: Vec::new(),
            has_aggregated_quotes: Vec::new(),
        }
        .encode_to_vec();
        assert!(matches!(
            RithmicProtocolCodec::decode_control(&malformed_codes),
            Err(ProtocolError::ResponseCodeShape)
        ));

        let rejected_subscription = rti::ResponseMarketDataUpdate {
            template_id: 101,
            user_msg: Vec::new(),
            rp_code: vec!["1".to_string()],
        }
        .encode_to_vec();
        assert_eq!(
            RithmicProtocolCodec::decode_control(&rejected_subscription)
                .expect("single-code rejection decodes"),
            DecodedControlMessage::MarketDataSubscription { accepted: false }
        );

        let accepted_depth = rti::ResponseDepthByOrderUpdates {
            template_id: 118,
            user_msg: Vec::new(),
            rp_code: vec!["0".to_string()],
        }
        .encode_to_vec();
        assert_eq!(
            RithmicProtocolCodec::decode_control(&accepted_depth)
                .expect("DBO subscription acknowledgement decodes"),
            DecodedControlMessage::DepthByOrderSubscription { accepted: true }
        );
    }

    #[test]
    fn login_decodes_heartbeat_and_unique_user() {
        let login = rti::ResponseLogin {
            template_id: 11,
            template_version: Some(env!("RITHMIC_TEMPLATE_VERSION").to_string()),
            user_msg: Vec::new(),
            rp_code: vec!["0".to_string()],
            fcm_id: None,
            ib_id: None,
            country_code: None,
            state_code: None,
            unique_user_id: Some("fixture-unique-user-id".to_string()),
            heartbeat_interval: Some(10.0),
        }
        .encode_to_vec();
        assert_eq!(
            RithmicProtocolCodec::decode_control(&login).expect("login decodes"),
            DecodedControlMessage::Login {
                accepted: true,
                heartbeat_seconds: Some(10.0),
                unique_user_id: Some("fixture-unique-user-id".to_string()),
                rejection: None,
            }
        );
    }

    #[test]
    fn every_login_refusal_decodes_as_a_rejection() {
        let rejection = |codes: &[&str]| {
            rti::ResponseLogin {
                template_id: 11,
                template_version: None,
                user_msg: Vec::new(),
                rp_code: codes.iter().map(ToString::to_string).collect(),
                fcm_id: None,
                ib_id: None,
                country_code: None,
                state_code: None,
                unique_user_id: None,
                heartbeat_interval: None,
            }
            .encode_to_vec()
        };
        // Rithmic answers an unknown user with code 13, "permission denied", on both the
        // production and test gateways, so the code says nothing about the credentials.
        for codes in [
            &["13", "permission denied"][..],
            &["3", "bad username or password"],
        ] {
            assert!(matches!(
                RithmicProtocolCodec::decode_control(&rejection(codes)),
                Ok(DecodedControlMessage::Login {
                    accepted: false,
                    ..
                })
            ));
        }
    }

    #[test]
    fn bounds_and_redaction_fail_closed() {
        let login = LoginRequest {
            user: "fixture-user",
            password: "fixture-password",
            app_name: RITHMIC_APPLICATION_NAME,
            app_version: "0.1.0",
            system_name: "Rithmic Test",
            plant: RithmicPlant::History,
        };
        let debug = format!("{:?}", OutboundRequest::Login(login));
        assert!(!debug.contains("fixture-user"));
        assert!(!debug.contains("fixture-password"));

        assert!(matches!(
            RithmicProtocolCodec::encode(OutboundRequest::MarketData(MarketDataSubscription {
                symbol: "ESM7",
                exchange: "CME",
                action: SubscriptionAction::Subscribe,
                subscription: crate::RithmicReadOnlySubscription::EMPTY,
            })),
            Err(ProtocolError::EmptyMarketDataSelection)
        ));

        let oversized = vec![0_u8; 1024 * 1024 + 1];
        assert!(matches!(
            RithmicProtocolCodec::decode_control(&oversized),
            Err(ProtocolError::FrameTooLarge { .. })
        ));

        for system_name in ["Rithmic Paper Trading", "Rithmic 01", "Apex"] {
            let frame = RithmicProtocolCodec::encode(OutboundRequest::Login(LoginRequest {
                system_name,
                ..login
            }))
            .expect("a discovered system name encodes");
            let wire = rti::RequestLogin::decode(frame.as_bytes()).expect("login wire decodes");
            assert_eq!(wire.system_name.as_deref(), Some(system_name));
        }
        for (system_name, expected) in [
            ("", ProtocolError::EmptyField("system_name")),
            (
                "Rithmic\n01",
                ProtocolError::ControlCharacter("system_name"),
            ),
        ] {
            assert_eq!(
                RithmicProtocolCodec::encode(OutboundRequest::Login(LoginRequest {
                    system_name,
                    ..login
                }))
                .err(),
                Some(expected)
            );
        }

        assert!(matches!(
            RithmicProtocolCodec::encode(OutboundRequest::TimeBarReplay(TimeBarReplayRequest {
                symbol: "ESM7",
                exchange: "CME",
                bar_type: TimeBarType::Minute,
                period: 1,
                start_seconds: 20,
                finish_seconds: 10,
                maximum_bars: 100,
                correlation_id: None,
            })),
            Err(ProtocolError::InvalidRange)
        ));
    }

    #[test]
    fn login_wire_uses_installed_version_and_plant_specific_fields() {
        for (plant, expected_infra, expected_aggregated_quotes) in [
            (
                RithmicPlant::Ticker,
                rti::request_login::SysInfraType::TickerPlant,
                Some(false),
            ),
            (
                RithmicPlant::History,
                rti::request_login::SysInfraType::HistoryPlant,
                None,
            ),
            (
                RithmicPlant::Order,
                rti::request_login::SysInfraType::OrderPlant,
                None,
            ),
            (
                RithmicPlant::Pnl,
                rti::request_login::SysInfraType::PnlPlant,
                None,
            ),
        ] {
            let frame = RithmicProtocolCodec::encode(OutboundRequest::Login(LoginRequest {
                user: "fixture-user",
                password: "fixture-password",
                app_name: RITHMIC_APPLICATION_NAME,
                app_version: "0.1.0",
                system_name: "Rithmic Test",
                plant,
            }))
            .expect("login encodes");
            let wire = rti::RequestLogin::decode(frame.as_bytes()).expect("login wire decodes");
            assert_eq!(
                wire.template_version.as_deref(),
                Some(env!("RITHMIC_TEMPLATE_VERSION"))
            );
            assert_eq!(wire.system_name.as_deref(), Some("Rithmic Test"));
            assert_eq!(wire.infra_type, Some(expected_infra.into()));
            assert_eq!(wire.aggregated_quotes, expected_aggregated_quotes);
        }
    }

    #[test]
    fn successful_login_requires_current_version_and_bounded_heartbeat() {
        let response = |template_version: Option<&str>, heartbeat_interval| {
            rti::ResponseLogin {
                template_id: 11,
                template_version: template_version.map(str::to_string),
                user_msg: Vec::new(),
                rp_code: vec!["0".to_string()],
                fcm_id: None,
                ib_id: None,
                country_code: None,
                state_code: None,
                unique_user_id: None,
                heartbeat_interval,
            }
            .encode_to_vec()
        };
        assert!(matches!(
            RithmicProtocolCodec::decode_control(&response(Some("broken"), Some(10.0))),
            Err(ProtocolError::TemplateVersionMismatch)
        ));
        assert!(matches!(
            RithmicProtocolCodec::decode_control(&response(None, Some(10.0))),
            Err(ProtocolError::TemplateVersionMismatch)
        ));
        assert!(matches!(
            RithmicProtocolCodec::decode_control(&response(
                Some(env!("RITHMIC_SCHEMA_TEMPLATE_VERSION")),
                Some(10.0)
            )),
            Ok(DecodedControlMessage::Login { accepted: true, .. })
        ));
        assert!(matches!(
            RithmicProtocolCodec::decode_control(&response(
                Some(env!("RITHMIC_TEMPLATE_VERSION")),
                Some(301.0)
            )),
            Err(ProtocolError::InvalidHeartbeat)
        ));
    }
}

#[cfg(all(test, not(rithmic_kit)))]
mod kitless_tests {
    use super::*;

    #[test]
    fn detected_backend_fails_closed_without_the_kit() {
        let backend = RithmicProtocolBackend::detected();
        assert!(!backend.is_available());
        assert!(matches!(
            backend.encode(OutboundRequest::DiscoverSystems),
            Err(ProtocolError::KitUnavailable)
        ));
        assert!(matches!(
            backend.decode_control(&[]),
            Err(ProtocolError::KitUnavailable)
        ));
    }
}
