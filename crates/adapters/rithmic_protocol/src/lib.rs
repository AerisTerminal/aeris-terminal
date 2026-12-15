//! Bounded R|Protocol encoding, decoding, and plant sessions for market data,
//! history, orders, and P&L.

/// Canonical application identity registered with Rithmic and sent in every
/// R|Protocol login. Keep this as the single source of truth so production,
/// smoke tools, and protocol fixtures cannot drift in capitalization.
pub const RITHMIC_APPLICATION_NAME: &str = "Aeris";

// Kitless builds still retain `prost` in Cargo's non-optional dependencies
// because `build.rs` detects `rithmic_proto_kit/proto` after dependency resolution.
#[cfg(not(rithmic_kit))]
use prost as _;

#[cfg(rithmic_kit)]
#[allow(
    dead_code,
    clippy::all,
    clippy::pedantic,
    reason = "Generated prost protobuf bindings"
)]
mod generated {
    include!(concat!(env!("OUT_DIR"), "/rithmic.protobuf.rs"));
}

pub mod bar_cache;
mod book;
mod catalog;
pub mod catalog_cache;
mod collectors;
mod credentials;
mod decimal;
mod endpoint;
mod history;
mod history_adapter;
pub mod history_fetch;
mod instrument_id;
pub mod login;
mod market;
#[cfg(not(target_family = "wasm"))]
mod network;
#[cfg(target_family = "wasm")]
mod web_network;
#[cfg(target_family = "wasm")]
use web_network as network;
mod order_plant;
mod order_session;
mod plant_common;
mod pnl_plant;
mod protocol;
mod provider_runtime;
mod provider_session;
mod repository_plant;
mod session;
mod session_contract;
#[cfg(test)]
mod session_tests;
pub mod tick_cache;
pub mod venue;

pub use catalog::{
    DecodedCatalogMessage, InstrumentReference, ProductCodeResult, SymbolSearchResult,
};
pub use collectors::{
    CollectedHistory, CollectedProducts, CollectedSymbols, CollectionProgress, CollectorError,
    HistoryBars, HistoryCollectionRequest, HistoryCollector, HistorySeries, ObservedHistoryRange,
    ProductCodeCollector, SymbolSearchCollectionRequest, SymbolSearchCollector,
};
pub use credentials::{
    MAXIMUM_RITHMIC_CREDENTIAL_BLOB_BYTES, MAXIMUM_RITHMIC_CREDENTIAL_FIELD_BYTES,
    MAXIMUM_RITHMIC_SYSTEM_NAME_BYTES, RithmicCredentialBytes, RithmicCredentialError,
    RithmicLoginRevision,
};
pub use decimal::{MAXIMUM_RITHMIC_DECIMAL_SCALE, RithmicDecimal};
pub use endpoint::{RetryDisposition, RithmicGateway, RithmicSessionError, RithmicSessionLimits};
pub use history::{
    BarIdentity, DecodedHistoryMessage, DecodedTickBar, DecodedTimeBar, DecodedTimeBarType,
    HistorySource, Ohlc, ReplayKind, TickBarKey,
};
pub use history_adapter::{
    RITHMIC_TEST_MARKET_DATA_ACCOUNT_ID, RithmicBarContinuity, RithmicCoveringRecoveryEvidence,
    RithmicHistoryAdapterError, RithmicHistoryCapabilityAdapter, RithmicHistoryLimits,
    RithmicHistorySessionTransport, RithmicHistoryTransport, RithmicSessionHistory,
    RithmicTimeBarResolution, canonical_rithmic_tick_bar, canonical_rithmic_time_bar,
    collect_rithmic_chart_history, collect_rithmic_covering_recovery_evidence,
    collect_rithmic_footprint_ticks, collect_rithmic_session_history,
    collect_rithmic_trade_history, covering_snapshot_from_page, decode_rithmic_history_bar,
    rithmic_chart_aggregation,
};
pub use instrument_id::{legacy_display_label, parse_rithmic_instrument_id, rithmic_instrument_id};
pub use login::{
    LOGIN_SCHEMA as RITHMIC_LOGIN_SCHEMA, RithmicLogin, RithmicLoginSummary, RithmicServer,
};
pub use market::{
    DecodedMarketMessage, DepthByOrderEndEvent, DepthByOrderMutation, DepthByOrderMutationKind,
    DepthByOrderSide, DepthByOrderSnapshotLevel, DepthByOrderSnapshotMessage,
    DepthByOrderSnapshotOrder, DepthByOrderSnapshotOutcome, DepthByOrderSnapshotRejection,
    DepthByOrderUpdate, JopTimestamp, MarketIdentity, OrderBookLevel, OrderBookSides,
    OrderBookUpdate, OrderBookUpdateKind, ProviderTimestamp, QuoteLevel, QuoteSideUpdate,
    QuoteUpdate, SourceTimestamp, TradeAggressor, TradeUpdate,
};
pub use order_plant::{
    AccountListRequest, AccountRmsInfoRequest, BracketLevelUpdateRequest, BracketOrderRequest,
    CancelAllOrdersRequest, CancelOrderRequest, DecodedOrderMessage, ExchangePermissionsRequest,
    ExecutionReplayRequest, ExitPositionRequest, FillHistoryRequest, MAXIMUM_BRACKET_LEVELS,
    MAXIMUM_FILL_HISTORY_RECORDS, MAXIMUM_FILL_HISTORY_WINDOW_SECONDS, ModifyOrderRequest,
    NewOrderRequest, OrderPlantRequest, RithmicAccount, RithmicAccountRmsInfo, RithmicBracketLevel,
    RithmicBracketLevelRow, RithmicBracketLevelState, RithmicBracketSide, RithmicBracketUpdate,
    RithmicExchangeNotifyType, RithmicExchangeOrderNotification, RithmicExchangePermission,
    RithmicFill, RithmicFillHistoryRow, RithmicLoginInfo, RithmicOrderCommandReply,
    RithmicOrderDetails, RithmicOrderDuration, RithmicOrderNotification, RithmicOrderNotifyType,
    RithmicOrderPlacement, RithmicOrderSide, RithmicOrderType, RithmicPositionExitReply,
    RithmicReportedBracketType, RithmicReportedPriceType, RithmicReportedSide,
    RithmicRequestCompletion, RithmicTradeRoute, RithmicUserType, TradeRoutesRequest,
};
pub use order_session::{
    MAXIMUM_STREAM_START_MESSAGES, MAXIMUM_TRACKED_RITHMIC_ACCOUNTS, RithmicOrderConnection,
    RithmicOrderPlantMessage, RithmicPnlConnection, RithmicPnlPlantMessage,
};
pub use plant_common::{
    RithmicAccountKey, RithmicAccountRef, RithmicRequestKind, RithmicRequestOutcome,
};
pub use pnl_plant::{
    DecodedPnlMessage, PnlPlantRequest, PnlPositionUpdatesRequest, RithmicAccountPnl,
    RithmicInstrumentPnl, RithmicPositionQuantities,
};
pub use protocol::{
    DecodedControlMessage, DepthByOrderSnapshotRequest, DepthByOrderSubscription,
    InstrumentReferenceRequest, InstrumentType, LoginRequest, MarketDataSubscription,
    OutboundRequest, ProtocolError, RithmicDataFamily, RithmicKitUnavailable, RithmicPlant,
    RithmicProtocolBackend, RithmicProtocolCodec, RithmicReadOnlySubscription, SearchPattern,
    SensitiveFrame, SubscriptionAction, SymbolSearchRequest, TickBarReplayRequest,
    TickBarSubscription, TimeBarReplayRequest, TimeBarSubscription, TimeBarType,
};
pub use provider_runtime::{
    ConnectTrigger, NetworkEvent, ProviderCredentialRequirement, ProviderSessionDriver,
    RecoveryReason, RithmicProviderRuntime, RithmicProviderRuntimeConfig,
    RithmicProviderRuntimeError, RithmicProviderRuntimeState, SessionGeneration,
};
pub use provider_session::{
    AppliedRithmicEvent, MAXIMUM_RITHMIC_RETAINED_SEARCHES, MAXIMUM_RITHMIC_SEARCH_RESULTS,
    RITHMIC_LOGIN_VAULT_KEY, RITHMIC_VAULT_SERVICE, RithmicAuthorizedSilenceEvidenceFault,
    RithmicCallbackLimits, RithmicCatalogCallback, RithmicCatalogEvent, RithmicCatalogRejection,
    RithmicEnvironmentEvent, RithmicInstrumentSelection, RithmicProductListing,
    RithmicProviderCallback, RithmicProviderCommandError, RithmicProviderConfig,
    RithmicProviderConfigError, RithmicProviderDriver, RithmicProviderDriverError,
    RithmicProviderEventError, RithmicProviderEvents, RithmicProviderInstrument,
    RithmicRetryScheduler, RithmicRetryTicket, RithmicSessionTiming, RithmicSymbolSearch,
    apply_rithmic_environment_event, try_recv_rithmic_event,
};
pub use repository_plant::{
    AgreementBodyChunk, DecodedRepositoryMessage, RITHMIC_WEB_AGREEMENTS_URL,
    RepositoryPlantRequest, RithmicAgreementDocument, RithmicRepositoryConnection,
    UnacceptedAgreementSummary, usage_capacity_wire_value,
};
pub use session::{
    RithmicApplication, RithmicCredentials, RithmicHistoryConnection, RithmicLoginMetadata,
    RithmicSession, RithmicSessionMessage, RithmicTickerConnection,
};
pub use session_contract::{
    AuthenticationState, InstrumentContractMetadata, InstrumentDescriptor,
    MAXIMUM_DISCOVERY_FIELD_BYTES, ProviderContractError, ProviderEnvironment,
    ProviderInvalidationReason, ProviderSessionCommand, ProviderSessionEvent, ProviderSubscription,
};
