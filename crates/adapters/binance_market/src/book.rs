//! Binance deep L2 order book synchronization (REST snapshot + WS diff-depth)
//! and `bookTicker` top-of-book decoding.

use std::collections::VecDeque;

use aeris_crypto_common::{
    BookLevelUpdate, BorrowedDecimal, CryptoError, CryptoResult, LocalOrderBook,
    NORMALIZED_PRICE_SCALE, NORMALIZED_QUANTITY_SCALE,
};
use aeris_market_data::{
    DepthSnapshot, EventMetadata, QualifiedTimestamp, QuoteLevel, TopOfBookQuote,
};
use serde::Deserialize;

use crate::identity::BinanceMarketKind;

/// Maximum depth levels synchronized per side (Binance `/depth?limit=1000`).
pub const MAXIMUM_BINANCE_BOOK_LEVELS: usize = 1_000;
const MAXIMUM_BUFFERED_DELTAS: usize = 256;
const NANOS_PER_MILLI: i64 = 1_000_000;

/// One decoded Binance `depthUpdate` WebSocket message.
#[derive(Clone, Debug)]
pub struct BinanceDepthUpdate {
    pub symbol: String,
    pub event_time_ms: i64,
    pub first_update_id: u64,
    pub final_update_id: u64,
    /// Present on USDT-M Futures (`pu`); `None` on Spot.
    pub prev_final_update_id: Option<u64>,
    pub bids: Vec<BookLevelUpdate>,
    pub asks: Vec<BookLevelUpdate>,
}

/// One decoded Binance REST `/depth` snapshot.
#[derive(Clone, Debug)]
pub struct BinanceDepthSnapshot {
    pub last_update_id: u64,
    pub bids: Vec<BookLevelUpdate>,
    pub asks: Vec<BookLevelUpdate>,
}

/// Outcome of applying one WS `depthUpdate` to [`BinanceOrderBookSync`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BookSyncOutcome {
    /// Book is synced and updated; caller may publish a new `DepthSnapshot`.
    Updated,
    /// Waiting for the initial REST snapshot; delta was buffered.
    BufferedAwaitingSnapshot,
    /// Sequence gap or crossed book detected; caller must fetch a fresh REST snapshot.
    NeedsResync,
}

/// Strict Binance snapshot+delta order book synchronizer.
#[derive(Debug)]
pub struct BinanceOrderBookSync {
    kind: BinanceMarketKind,
    book: LocalOrderBook,
    last_update_id: Option<u64>,
    /// True after a REST snapshot is installed before the first covering WS
    /// delta has bridged `last_update_id`. On Binance Futures, the first
    /// post-snapshot WS event satisfies `U <= lastUpdateId <= u` (with
    /// `pu < lastUpdateId`); `pu == prev_u` applies only to subsequent events.
    awaiting_first_bridge: bool,
    buffered: VecDeque<BinanceDepthUpdate>,
}

impl BinanceOrderBookSync {
    /// Creates a new unsynced book synchronizer for a Binance market segment.
    #[must_use]
    pub fn new(kind: BinanceMarketKind) -> Self {
        Self {
            kind,
            book: LocalOrderBook::new(MAXIMUM_BINANCE_BOOK_LEVELS),
            last_update_id: None,
            awaiting_first_bridge: false,
            buffered: VecDeque::new(),
        }
    }

    /// Returns true once synchronized with a REST snapshot and live deltas.
    #[must_use]
    pub const fn is_synced(&self) -> bool {
        self.book.is_synced() && self.last_update_id.is_some()
    }

    /// Resets the synchronizer, clearing the local book and buffered deltas.
    pub fn reset(&mut self) {
        self.book.clear();
        self.last_update_id = None;
        self.awaiting_first_bridge = false;
        self.buffered.clear();
    }

    /// Feeds one live WS `depthUpdate` message.
    pub fn on_ws_delta(&mut self, delta: BinanceDepthUpdate) -> BookSyncOutcome {
        let Some(prev_u) = self.last_update_id else {
            if self.buffered.len() >= MAXIMUM_BUFFERED_DELTAS {
                self.buffered.pop_front();
            }
            self.buffered.push_back(delta);
            return BookSyncOutcome::BufferedAwaitingSnapshot;
        };

        if self.awaiting_first_bridge {
            match self.kind {
                BinanceMarketKind::UsdmPerp => {
                    if delta.final_update_id < prev_u {
                        return BookSyncOutcome::Updated;
                    }
                    let bridges = (delta.first_update_id <= prev_u
                        && delta.final_update_id >= prev_u)
                        || delta.prev_final_update_id == Some(prev_u);
                    if !bridges {
                        self.reset();
                        self.buffered.push_back(delta);
                        return BookSyncOutcome::NeedsResync;
                    }
                }
                BinanceMarketKind::Spot => {
                    if delta.final_update_id <= prev_u {
                        return BookSyncOutcome::Updated;
                    }
                    let next = prev_u.saturating_add(1);
                    let bridges = delta.first_update_id <= next && delta.final_update_id >= next;
                    if !bridges {
                        self.reset();
                        self.buffered.push_back(delta);
                        return BookSyncOutcome::NeedsResync;
                    }
                }
            }
            if self.book.apply_delta(&delta.bids, &delta.asks).is_err() {
                self.reset();
                return BookSyncOutcome::NeedsResync;
            }
            self.last_update_id = Some(delta.final_update_id);
            self.awaiting_first_bridge = false;
            return BookSyncOutcome::Updated;
        }

        if delta.final_update_id <= prev_u {
            return BookSyncOutcome::Updated;
        }

        let contiguous = match self.kind {
            BinanceMarketKind::UsdmPerp => {
                delta.prev_final_update_id.is_some_and(|pu| pu == prev_u)
            }
            BinanceMarketKind::Spot => delta.first_update_id <= prev_u.saturating_add(1),
        };
        if !contiguous {
            self.reset();
            self.buffered.push_back(delta);
            return BookSyncOutcome::NeedsResync;
        }

        if self.book.apply_delta(&delta.bids, &delta.asks).is_err() {
            self.reset();
            return BookSyncOutcome::NeedsResync;
        }
        self.last_update_id = Some(delta.final_update_id);
        BookSyncOutcome::Updated
    }

    /// Applies a REST `/depth` snapshot and replays any covering buffered deltas.
    ///
    /// # Errors
    /// Returns an error if the snapshot itself is invalid, crossed, or older
    /// than already-buffered WebSocket deltas.
    pub fn apply_rest_snapshot(&mut self, snapshot: &BinanceDepthSnapshot) -> CryptoResult<()> {
        let mut cursor = snapshot.last_update_id;
        // Drop buffered deltas strictly older than the snapshot before validating bridge.
        while let Some(front) = self.buffered.front() {
            let stale = match self.kind {
                BinanceMarketKind::UsdmPerp => front.final_update_id < cursor,
                BinanceMarketKind::Spot => front.final_update_id <= cursor,
            };
            if stale {
                self.buffered.pop_front();
            } else {
                break;
            }
        }

        // If a newer buffered delta exists that already starts past the snapshot,
        // the REST snapshot is stale — fail without discarding buffered deltas so
        // the next snapshot fetch can bridge cleanly.
        if let Some(front) = self.buffered.front() {
            let bridges = match self.kind {
                BinanceMarketKind::UsdmPerp => {
                    (front.first_update_id <= cursor && front.final_update_id >= cursor)
                        || front.prev_final_update_id == Some(cursor)
                }
                BinanceMarketKind::Spot => {
                    let next = cursor.saturating_add(1);
                    front.first_update_id <= next && front.final_update_id >= next
                }
            };
            if !bridges {
                return Err(CryptoError::OrderBook(
                    "binance rest snapshot is older than buffered deltas".to_string(),
                ));
            }
        }

        self.book
            .apply_snapshot(&snapshot.bids, &snapshot.asks)
            .map_err(|error| CryptoError::OrderBook(error.to_string()))?;

        let mut bridged = false;
        while let Some(delta) = self.buffered.pop_front() {
            if bridged {
                let contiguous = match self.kind {
                    BinanceMarketKind::UsdmPerp => {
                        delta.prev_final_update_id.is_some_and(|pu| pu == cursor)
                    }
                    BinanceMarketKind::Spot => delta.first_update_id <= cursor.saturating_add(1),
                };
                if !contiguous {
                    self.reset();
                    self.buffered.push_back(delta);
                    return Err(CryptoError::OrderBook(
                        "binance buffered delta sequence gap".to_string(),
                    ));
                }
            } else {
                bridged = true;
            }
            if self.book.apply_delta(&delta.bids, &delta.asks).is_err() {
                self.reset();
                return Err(CryptoError::OrderBook(
                    "binance buffered delta crossed the order book".to_string(),
                ));
            }
            cursor = delta.final_update_id;
        }

        self.last_update_id = Some(cursor);
        self.awaiting_first_bridge = !bridged;
        Ok(())
    }

    /// Borrows the underlying [`LocalOrderBook`] (used by the aggregated crypto feed).
    #[must_use]
    pub const fn local_book(&self) -> &LocalOrderBook {
        &self.book
    }

    /// Projects the synced book into a canonical [`DepthSnapshot`].
    ///
    /// # Errors
    /// Returns an error if validation fails.
    pub fn to_depth_snapshot(
        &self,
        instrument_id: &str,
        entitlement_id: &str,
        session_generation: u64,
        source_sequence: u64,
        exchange_time_ms: i64,
        received_unix_nanos: i64,
    ) -> CryptoResult<DepthSnapshot> {
        let exchange_nanos = exchange_time_ms
            .checked_mul(NANOS_PER_MILLI)
            .ok_or_else(|| {
                CryptoError::OrderBook("binance book timestamp overflowed".to_string())
            })?;
        let metadata = EventMetadata {
            provider_id: "binance".to_string(),
            instrument_id: instrument_id.to_string(),
            entitlement_id: entitlement_id.to_string(),
            source_sequence,
            session_generation,
            timestamps: QualifiedTimestamp {
                exchange_unix_nanos: Some(exchange_nanos),
                provider_unix_nanos: Some(exchange_nanos),
                received_unix_nanos,
            },
        };
        self.book
            .to_depth_snapshot(metadata, MAXIMUM_BINANCE_BOOK_LEVELS)
    }

    /// Projects the synced book's top level into a [`TopOfBookQuote`].
    #[must_use]
    pub fn to_top_of_book(
        &self,
        instrument_id: &str,
        entitlement_id: &str,
        session_generation: u64,
        source_sequence: u64,
        exchange_time_ms: i64,
        received_unix_nanos: i64,
    ) -> Option<TopOfBookQuote> {
        let exchange_nanos = exchange_time_ms.checked_mul(NANOS_PER_MILLI)?;
        let metadata = EventMetadata {
            provider_id: "binance".to_string(),
            instrument_id: instrument_id.to_string(),
            entitlement_id: entitlement_id.to_string(),
            source_sequence,
            session_generation,
            timestamps: QualifiedTimestamp {
                exchange_unix_nanos: Some(exchange_nanos),
                provider_unix_nanos: Some(exchange_nanos),
                received_unix_nanos,
            },
        };
        self.book.to_top_of_book(metadata)
    }
}

#[derive(Deserialize)]
struct WireDepthSnapshot<'a> {
    #[serde(rename = "lastUpdateId")]
    last_update_id: u64,
    #[serde(borrow)]
    bids: Vec<[BorrowedDecimal<'a>; 2]>,
    #[serde(borrow)]
    asks: Vec<[BorrowedDecimal<'a>; 2]>,
}

#[derive(Deserialize)]
struct WireDepthUpdate<'a> {
    #[serde(rename = "E")]
    event_time_ms: i64,
    #[serde(rename = "s")]
    symbol: &'a str,
    #[serde(rename = "U")]
    first_update_id: u64,
    #[serde(rename = "u")]
    final_update_id: u64,
    #[serde(rename = "pu", default)]
    prev_final_update_id: Option<u64>,
    #[serde(rename = "b", borrow)]
    bids: Vec<[BorrowedDecimal<'a>; 2]>,
    #[serde(rename = "a", borrow)]
    asks: Vec<[BorrowedDecimal<'a>; 2]>,
}

#[derive(Deserialize)]
struct WireBookTicker<'a> {
    #[serde(rename = "s")]
    symbol: &'a str,
    #[serde(rename = "b", borrow)]
    bid_price: BorrowedDecimal<'a>,
    #[serde(rename = "B", borrow)]
    bid_qty: BorrowedDecimal<'a>,
    #[serde(rename = "a", borrow)]
    ask_price: BorrowedDecimal<'a>,
    #[serde(rename = "A", borrow)]
    ask_qty: BorrowedDecimal<'a>,
    #[serde(rename = "T", default)]
    transaction_time_ms: Option<i64>,
    #[serde(rename = "E", default)]
    event_time_ms: Option<i64>,
}

fn decode_levels(raw: &[[BorrowedDecimal<'_>; 2]]) -> CryptoResult<Vec<BookLevelUpdate>> {
    let mut out = Vec::with_capacity(raw.len());
    for pair in raw {
        let price = pair[0].to_fixed(NORMALIZED_PRICE_SCALE)?;
        let quantity = pair[1].to_fixed(NORMALIZED_QUANTITY_SCALE)?;
        out.push(BookLevelUpdate {
            price,
            quantity,
            order_count: None,
        });
    }
    Ok(out)
}

/// Decodes a REST `/depth` snapshot JSON response.
///
/// # Errors
/// Returns an error if the JSON or any price/quantity is malformed.
pub fn decode_depth_snapshot(raw: &[u8]) -> CryptoResult<BinanceDepthSnapshot> {
    let wire: WireDepthSnapshot = serde_json::from_slice(raw).map_err(|_| {
        CryptoError::MalformedPayload("binance depth snapshot payload is malformed".to_string())
    })?;
    Ok(BinanceDepthSnapshot {
        last_update_id: wire.last_update_id,
        bids: decode_levels(&wire.bids)?,
        asks: decode_levels(&wire.asks)?,
    })
}

/// Decodes a WebSocket `depthUpdate` payload.
///
/// # Errors
/// Returns an error if the JSON or any price/quantity is malformed.
pub fn decode_depth_update(
    payload: &serde_json::value::RawValue,
) -> CryptoResult<BinanceDepthUpdate> {
    let wire: WireDepthUpdate = serde_json::from_str(payload.get()).map_err(|_| {
        CryptoError::MalformedPayload("binance depthUpdate payload is malformed".to_string())
    })?;
    Ok(BinanceDepthUpdate {
        symbol: wire.symbol.to_ascii_uppercase(),
        event_time_ms: wire.event_time_ms,
        first_update_id: wire.first_update_id,
        final_update_id: wire.final_update_id,
        prev_final_update_id: wire.prev_final_update_id,
        bids: decode_levels(&wire.bids)?,
        asks: decode_levels(&wire.asks)?,
    })
}

/// Decoded Binance `bookTicker` fields prior to instrument-identity binding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodedBookTicker {
    pub wire_symbol: String,
    pub bid: Option<QuoteLevel>,
    pub ask: Option<QuoteLevel>,
    pub exchange_nanos: Option<i64>,
}

impl DecodedBookTicker {
    /// Materializes a validated [`TopOfBookQuote`] for the matched instrument.
    ///
    /// # Errors
    /// Returns an error if the resulting `TopOfBookQuote` fails validation.
    pub fn into_top_of_book_quote(
        self,
        instrument_id: &str,
        entitlement_id: &str,
        session_generation: u64,
        source_sequence: u64,
        received_unix_nanos: i64,
    ) -> CryptoResult<(String, TopOfBookQuote)> {
        let quote = TopOfBookQuote {
            metadata: EventMetadata {
                provider_id: "binance".to_string(),
                instrument_id: instrument_id.to_string(),
                entitlement_id: entitlement_id.to_string(),
                source_sequence,
                session_generation,
                timestamps: QualifiedTimestamp {
                    exchange_unix_nanos: self.exchange_nanos,
                    provider_unix_nanos: self.exchange_nanos,
                    received_unix_nanos,
                },
            },
            bid: self.bid,
            ask: self.ask,
        };
        quote
            .validate()
            .map_err(|error| CryptoError::MalformedPayload(error.to_string()))?;
        Ok((self.wire_symbol, quote))
    }
}

/// Decodes a WebSocket `bookTicker` payload once without binding an instrument identity.
///
/// # Errors
/// Returns an error if the JSON or quote values are invalid.
pub fn decode_book_ticker_raw(
    payload: &serde_json::value::RawValue,
) -> CryptoResult<DecodedBookTicker> {
    let wire: WireBookTicker = serde_json::from_str(payload.get()).map_err(|_| {
        CryptoError::MalformedPayload("binance bookTicker payload is malformed".to_string())
    })?;
    let bid_price = wire.bid_price.to_fixed(NORMALIZED_PRICE_SCALE)?;
    let bid_qty = wire.bid_qty.to_fixed(NORMALIZED_QUANTITY_SCALE)?;
    let ask_price = wire.ask_price.to_fixed(NORMALIZED_PRICE_SCALE)?;
    let ask_qty = wire.ask_qty.to_fixed(NORMALIZED_QUANTITY_SCALE)?;
    let exchange_nanos = wire
        .transaction_time_ms
        .or(wire.event_time_ms)
        .and_then(|ms| ms.checked_mul(NANOS_PER_MILLI));
    Ok(DecodedBookTicker {
        wire_symbol: wire.symbol.to_ascii_uppercase(),
        bid: (bid_price > 0 && bid_qty > 0).then_some(QuoteLevel {
            price: bid_price,
            quantity: Some(bid_qty),
            order_count: None,
        }),
        ask: (ask_price > 0 && ask_qty > 0).then_some(QuoteLevel {
            price: ask_price,
            quantity: Some(ask_qty),
            order_count: None,
        }),
        exchange_nanos,
    })
}

/// Decodes a WebSocket `bookTicker` payload into `(symbol, TopOfBookQuote)`.
///
/// # Errors
/// Returns an error if the JSON or quote values are invalid.
pub fn decode_book_ticker(
    payload: &serde_json::value::RawValue,
    instrument_id: &str,
    entitlement_id: &str,
    session_generation: u64,
    source_sequence: u64,
    received_unix_nanos: i64,
) -> CryptoResult<(String, TopOfBookQuote)> {
    decode_book_ticker_raw(payload)?.into_top_of_book_quote(
        instrument_id,
        entitlement_id,
        session_generation,
        source_sequence,
        received_unix_nanos,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn futures_sync_buffers_deltas_and_detects_pu_gap() {
        let mut sync = BinanceOrderBookSync::new(BinanceMarketKind::UsdmPerp);
        let d1 = BinanceDepthUpdate {
            symbol: "BTCUSDT".to_string(),
            event_time_ms: 1_700_000_000_000,
            first_update_id: 100,
            final_update_id: 105,
            prev_final_update_id: Some(99),
            bids: vec![BookLevelUpdate {
                price: 5_000_000_000_000,
                quantity: 200_000_000,
                order_count: None,
            }],
            asks: vec![],
        };
        assert_eq!(
            sync.on_ws_delta(d1),
            BookSyncOutcome::BufferedAwaitingSnapshot
        );

        let snap = BinanceDepthSnapshot {
            last_update_id: 102,
            bids: vec![BookLevelUpdate {
                price: 5_000_000_000_000,
                quantity: 100_000_000,
                order_count: None,
            }],
            asks: vec![BookLevelUpdate {
                price: 5_001_000_000_000,
                quantity: 100_000_000,
                order_count: None,
            }],
        };
        sync.apply_rest_snapshot(&snap).unwrap();
        assert!(sync.is_synced());
        assert_eq!(
            sync.local_book().best_bid(),
            Some((5_000_000_000_000, 200_000_000))
        );

        // Next delta with gap in pu triggers NeedsResync
        let gap = BinanceDepthUpdate {
            symbol: "BTCUSDT".to_string(),
            event_time_ms: 1_700_000_000_100,
            first_update_id: 108,
            final_update_id: 110,
            prev_final_update_id: Some(107),
            bids: vec![],
            asks: vec![],
        };
        assert_eq!(sync.on_ws_delta(gap), BookSyncOutcome::NeedsResync);
        assert!(!sync.is_synced());
    }

    #[test]
    fn futures_sync_bridges_first_live_delta_when_rest_snapshot_leads_buffer() {
        let mut sync = BinanceOrderBookSync::new(BinanceMarketKind::UsdmPerp);
        // First WS delta arrived before REST snapshot completed.
        let pre = BinanceDepthUpdate {
            symbol: "BTCUSDT".to_string(),
            event_time_ms: 1_700_000_000_000,
            first_update_id: 100,
            final_update_id: 110,
            prev_final_update_id: Some(95),
            bids: vec![],
            asks: vec![],
        };
        assert_eq!(
            sync.on_ws_delta(pre),
            BookSyncOutcome::BufferedAwaitingSnapshot
        );

        // REST snapshot returns a newer lastUpdateId (125) that falls inside the next WS batch.
        let snap = BinanceDepthSnapshot {
            last_update_id: 125,
            bids: vec![BookLevelUpdate {
                price: 5_000_000_000_000,
                quantity: 100_000_000,
                order_count: None,
            }],
            asks: vec![BookLevelUpdate {
                price: 5_001_000_000_000,
                quantity: 100_000_000,
                order_count: None,
            }],
        };
        sync.apply_rest_snapshot(&snap).unwrap();
        assert!(sync.is_synced());

        // Still-older in-flight WS frame (u=120 < 125) is dropped cleanly.
        let older = BinanceDepthUpdate {
            symbol: "BTCUSDT".to_string(),
            event_time_ms: 1_700_000_000_050,
            first_update_id: 111,
            final_update_id: 120,
            prev_final_update_id: Some(110),
            bids: vec![],
            asks: vec![],
        };
        assert_eq!(sync.on_ws_delta(older), BookSyncOutcome::Updated);

        // Bridging WS batch has U=121 <= 125 <= u=130 with pu=120 (< 125).
        let bridge = BinanceDepthUpdate {
            symbol: "BTCUSDT".to_string(),
            event_time_ms: 1_700_000_000_100,
            first_update_id: 121,
            final_update_id: 130,
            prev_final_update_id: Some(120),
            bids: vec![BookLevelUpdate {
                price: 5_000_000_000_000,
                quantity: 350_000_000,
                order_count: None,
            }],
            asks: vec![],
        };
        assert_eq!(sync.on_ws_delta(bridge), BookSyncOutcome::Updated);
        assert_eq!(
            sync.local_book().best_bid(),
            Some((5_000_000_000_000, 350_000_000))
        );

        // Following delta must now chain strictly via pu == 130.
        let next = BinanceDepthUpdate {
            symbol: "BTCUSDT".to_string(),
            event_time_ms: 1_700_000_000_200,
            first_update_id: 131,
            final_update_id: 140,
            prev_final_update_id: Some(130),
            bids: vec![BookLevelUpdate {
                price: 5_000_000_000_000,
                quantity: 450_000_000,
                order_count: None,
            }],
            asks: vec![],
        };
        assert_eq!(sync.on_ws_delta(next), BookSyncOutcome::Updated);
        assert_eq!(
            sync.local_book().best_bid(),
            Some((5_000_000_000_000, 450_000_000))
        );
    }
}
