//! Local-first Hyperliquid public market-data adapter.
//!
//! This crate owns every Hyperliquid wire concern: direct mainnet
//! HTTPS/WebSocket requests, JSON decoding, metadata mapping, decimal to
//! fixed-point conversion, and connection mechanics. Provider wire types stay
//! private; the public surface returns normalized domain events
//! ([`aeris_market_data`]) plus adapter metadata.
//!
//! Market data only: no orders, wallet signing, execution, or paper trading.
//! Supported markets are core perpetuals, spot pairs, and builder-deployed
//! (HIP-3) perpetual namespaces. Depth is the documented public snapshot
//! (up to the documented public snapshot depth); the adapter exposes available
//! depth honestly and never advertises full-depth or order-level data.

mod book;
mod budget;
mod candles;
mod context;
mod decimal;
pub mod display_depth;
mod endpoints;
pub mod history;
mod http;
mod identity;
mod meta;
pub mod open_interest;
pub mod screen;
mod statistics;
mod trades;
mod ws;

/// Canonical market and access scope for events on a wire subscription.
#[derive(Clone, Copy)]
pub struct MarketIdentity<'a> {
    pub instrument_id: &'a str,
    pub entitlement_id: &'a str,
}

#[cfg(test)]
const BTC_PERP: MarketIdentity<'static> = MarketIdentity {
    instrument_id: "hyperliquid:perp:BTC",
    entitlement_id: "hyperliquid:public",
};

pub use book::{
    DecodedBook, MAXIMUM_HYPERLIQUID_BOOK_LEVELS, decode_bbo_quote, decode_book_snapshot,
};
pub use budget::{HYPERLIQUID_BUDGET_EXHAUSTED, HyperliquidRequestPriority};
pub use candles::{
    HyperliquidCandlePage, HyperliquidLiveCandle, MAXIMUM_HYPERLIQUID_CANDLES, decode_candle_page,
    decode_live_candle, hyperliquid_interval_for_period, period_for_hyperliquid_interval,
};
pub use context::{HyperliquidMarketContext, decode_asset_context};
pub use decimal::{
    FUNDING_RATE_SCALE, MAXIMUM_HYPERLIQUID_DECIMALS, NORMALIZED_PRICE_SCALE,
    NORMALIZED_QUANTITY_SCALE, NOTIONAL_SCALE, RawDecimal, funding_for_rate,
    parse_decimal_to_fixed, quantity_for_size, scale_for_market as decimal_scale_for_market,
};
pub use endpoints::{HYPERLIQUID_INFO_URL, HYPERLIQUID_WS_URL};
pub use http::{
    CandleSnapshotRequest, HyperliquidHttpClient, HyperliquidHttpConfig, fetch_candle_snapshot,
    fetch_market_statistics, fetch_meta_bundle, post_info,
};
pub use identity::{
    HyperliquidInstrument, HyperliquidMarketKind, instrument_id_for, legacy_display_label,
    wire_coin_for,
};
pub use meta::{HyperliquidCatalog, RawMetaBundle, decode_catalog};
pub use statistics::{
    FUNDING_INTERVAL_SECONDS, HyperliquidMarketStatistics, STATISTICS_NOTIONAL_SCALE,
    decode_market_statistics,
};
pub use trades::{DeliveredTradeIds, HyperliquidTradeBatch, decode_trades_batch};
pub use ws::{
    WsClientEvent, build_aggregated_l2_subscription, build_bbo_subscription,
    build_candle_subscription, build_l2_subscription, build_ping, build_trades_subscription,
    build_unsubscribe, parse_ws_frame,
};
