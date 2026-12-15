mod book;
pub mod clock;
mod copier;
mod core;
mod discipline;
mod history;
mod order_templates;
mod plan;
mod risk;
mod round_trip;
pub(crate) type StoreOpResult<T = ()> = Result<T, String>;

mod service;
#[cfg(not(target_family = "wasm"))]
mod store;
#[cfg(target_family = "wasm")]
mod web_store;
#[cfg(target_family = "wasm")]
use web_store as store;
mod strategy;
pub mod venue;

#[cfg(test)]
pub(crate) use aeris_instruments::{ContractMetadata, InstrumentId};
#[cfg(test)]
pub(crate) use aeris_trading::{
    AccountEnvironment, Fill, OrderEventKind, OrderSide, OrderStatus, OrderType, TimeInForce,
};
pub(crate) use aeris_trading::{
    ClientOrderId, FeeSchedule, FixedPoint, Order, TradingAccount, TradingAccountId,
    TradingProvenance,
};
#[cfg(test)]
pub(crate) use core::REPLY_CAPACITY;
#[cfg(test)]
pub(crate) use core::chart_bracket_template;
pub use core::market::feed::MarketFeedInbox;
pub use core::*;
pub(crate) use core::{BROKER_VENUE_UNAVAILABLE, EQUITY_SAMPLE_INTERVAL, Reply, TradingCore};
pub use history::{
    HistoryCursor, HistoryPage, HistoryQuery, MAXIMUM_HISTORY_PAGE, TradeHistoryCursor,
    TradeHistoryPage, TradeHistoryQuery,
};
pub(crate) use service::Command;
pub(crate) use std::path::PathBuf;
#[cfg(test)]
pub(crate) use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, Weak, atomic::AtomicBool, mpsc},
    time::Duration,
};
pub use venue::{
    BrokerVenueKey, DEFAULT_VENUE_CONNECTION_ID, MAXIMUM_BROKER_VENUES, VenueRegistryError,
};

#[cfg(test)]
mod tests;
