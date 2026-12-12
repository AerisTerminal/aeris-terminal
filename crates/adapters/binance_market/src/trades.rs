//! Binance WebSocket aggregate trade (`aggTrade`) decoding.

use aeris_crypto_common::{
    BorrowedDecimal, CryptoError, CryptoResult, NORMALIZED_PRICE_SCALE, NORMALIZED_QUANTITY_SCALE,
};
use aeris_market_data::{AggressorSide, EventMetadata, MarketTrade, QualifiedTimestamp};
use serde::Deserialize;

const NANOS_PER_MILLI: i64 = 1_000_000;

#[derive(Deserialize)]
struct WireAggTrade<'a> {
    #[serde(rename = "s")]
    symbol: &'a str,
    #[serde(rename = "a")]
    agg_trade_id: u64,
    #[serde(rename = "p", borrow)]
    price: BorrowedDecimal<'a>,
    #[serde(rename = "q", borrow)]
    quantity: BorrowedDecimal<'a>,
    #[serde(rename = "T")]
    trade_time_ms: i64,
    #[serde(rename = "m")]
    buyer_is_maker: bool,
}

/// Decoded Binance `aggTrade` fields prior to instrument-identity binding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodedAggTrade {
    pub wire_symbol: String,
    pub agg_trade_id: u64,
    pub price: i64,
    pub quantity: i64,
    pub exchange_nanos: i64,
    pub aggressor: AggressorSide,
}

impl DecodedAggTrade {
    /// Materializes a validated [`MarketTrade`] for the matched instrument.
    ///
    /// # Errors
    /// Returns an error if the resulting `MarketTrade` fails validation.
    pub fn into_market_trade(
        self,
        instrument_id: &str,
        entitlement_id: &str,
        session_generation: u64,
        source_sequence: u64,
        received_unix_nanos: i64,
    ) -> CryptoResult<(String, u64, MarketTrade)> {
        let trade = MarketTrade {
            metadata: EventMetadata {
                provider_id: "binance".to_string(),
                instrument_id: instrument_id.to_string(),
                entitlement_id: entitlement_id.to_string(),
                source_sequence,
                session_generation,
                timestamps: QualifiedTimestamp {
                    exchange_unix_nanos: Some(self.exchange_nanos),
                    provider_unix_nanos: Some(self.exchange_nanos),
                    received_unix_nanos,
                },
            },
            trade_id: self.agg_trade_id.to_string(),
            price: self.price,
            quantity: self.quantity,
            aggressor: self.aggressor,
        };
        trade
            .validate()
            .map_err(|error| CryptoError::MalformedPayload(error.to_string()))?;
        Ok((self.wire_symbol, self.agg_trade_id, trade))
    }
}

/// Decodes one Binance `aggTrade` JSON payload once without binding an instrument identity.
///
/// # Errors
/// Returns an error if the JSON payload or trade fields are invalid.
pub fn decode_agg_trade_raw(
    payload: &serde_json::value::RawValue,
) -> CryptoResult<DecodedAggTrade> {
    let wire: WireAggTrade = serde_json::from_str(payload.get()).map_err(|_| {
        CryptoError::MalformedPayload("binance aggTrade payload is malformed".to_string())
    })?;
    let price = wire.price.to_fixed(NORMALIZED_PRICE_SCALE)?;
    let quantity = wire.quantity.to_fixed(NORMALIZED_QUANTITY_SCALE)?;
    if price <= 0 || quantity <= 0 {
        return Err(CryptoError::MalformedPayload(
            "binance aggTrade price or quantity is non-positive".to_string(),
        ));
    }
    let exchange_nanos = wire
        .trade_time_ms
        .checked_mul(NANOS_PER_MILLI)
        .ok_or_else(|| {
            CryptoError::MalformedPayload("binance aggTrade timestamp overflowed".to_string())
        })?;
    let aggressor = if wire.buyer_is_maker {
        AggressorSide::Sell
    } else {
        AggressorSide::Buy
    };
    Ok(DecodedAggTrade {
        wire_symbol: wire.symbol.to_ascii_uppercase(),
        agg_trade_id: wire.agg_trade_id,
        price,
        quantity,
        exchange_nanos,
        aggressor,
    })
}

/// Decodes one Binance `aggTrade` payload into `(wire_symbol, agg_trade_id, MarketTrade)`.
///
/// # Errors
/// Returns an error if the JSON payload or trade fields are invalid.
pub fn decode_agg_trade(
    payload: &serde_json::value::RawValue,
    instrument_id: &str,
    entitlement_id: &str,
    session_generation: u64,
    source_sequence: u64,
    received_unix_nanos: i64,
) -> CryptoResult<(String, u64, MarketTrade)> {
    decode_agg_trade_raw(payload)?.into_market_trade(
        instrument_id,
        entitlement_id,
        session_generation,
        source_sequence,
        received_unix_nanos,
    )
}

#[derive(Deserialize)]
struct WireRestAggTrade<'a> {
    #[serde(rename = "a")]
    agg_trade_id: u64,
    #[serde(rename = "p", borrow)]
    price: BorrowedDecimal<'a>,
    #[serde(rename = "q", borrow)]
    quantity: BorrowedDecimal<'a>,
    #[serde(rename = "T")]
    trade_time_ms: i64,
    #[serde(rename = "m")]
    buyer_is_maker: bool,
}

/// Decodes a Binance REST `/aggTrades` JSON array into `(agg_trade_id, MarketTrade)` pairs.
///
/// # Errors
/// Returns an error if the JSON array or any trade field is malformed.
pub fn decode_rest_agg_trades(
    bytes: &[u8],
    instrument_id: &str,
    entitlement_id: &str,
    session_generation: u64,
    next_sequence: &mut u64,
    received_unix_nanos: i64,
) -> CryptoResult<Vec<(u64, MarketTrade)>> {
    let items: Vec<WireRestAggTrade> = serde_json::from_slice(bytes).map_err(|_| {
        CryptoError::MalformedPayload("binance REST aggTrades payload is malformed".to_string())
    })?;
    let mut out = Vec::with_capacity(items.len());
    for wire in items {
        let price = wire.price.to_fixed(NORMALIZED_PRICE_SCALE)?;
        let quantity = wire.quantity.to_fixed(NORMALIZED_QUANTITY_SCALE)?;
        if price <= 0 || quantity <= 0 {
            continue;
        }
        let exchange_nanos = wire
            .trade_time_ms
            .checked_mul(NANOS_PER_MILLI)
            .ok_or_else(|| {
                CryptoError::MalformedPayload("binance aggTrade timestamp overflowed".to_string())
            })?;
        let aggressor = if wire.buyer_is_maker {
            AggressorSide::Sell
        } else {
            AggressorSide::Buy
        };
        *next_sequence = next_sequence.saturating_add(1).max(1);
        let trade = MarketTrade {
            metadata: EventMetadata {
                provider_id: "binance".to_string(),
                instrument_id: instrument_id.to_string(),
                entitlement_id: entitlement_id.to_string(),
                source_sequence: *next_sequence,
                session_generation,
                timestamps: QualifiedTimestamp {
                    exchange_unix_nanos: Some(exchange_nanos),
                    provider_unix_nanos: Some(exchange_nanos),
                    received_unix_nanos,
                },
            },
            trade_id: wire.agg_trade_id.to_string(),
            price,
            quantity,
            aggressor,
        };
        trade
            .validate()
            .map_err(|error| CryptoError::MalformedPayload(error.to_string()))?;
        out.push((wire.agg_trade_id, trade));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_rest_agg_trades_page() {
        let payload = br#"[{"a":100,"p":"65000.1","q":"0.5","f":1,"l":1,"T":1700000000000,"m":false},{"a":101,"p":"65000.0","q":"1.2","f":2,"l":2,"T":1700000000500,"m":true}]"#;
        let mut seq = 0_u64;
        let trades = decode_rest_agg_trades(
            payload,
            "instrument:binance:usdm:BTCUSDT",
            "binance-public",
            1,
            &mut seq,
            1_700_000_001_000_000_000,
        )
        .expect("decode rest aggTrades");
        assert_eq!(trades.len(), 2);
        assert_eq!(trades[0].0, 100);
        assert_eq!(trades[0].1.aggressor, AggressorSide::Buy);
        assert_eq!(trades[1].0, 101);
        assert_eq!(trades[1].1.aggressor, AggressorSide::Sell);
    }

    #[test]
    fn decodes_agg_trade_aggressor_side_correctly() {
        let raw = serde_json::value::RawValue::from_string(
            r#"{"e":"aggTrade","E":1700000000001,"s":"BTCUSDT","a":42,"p":"65000.5","q":"0.25","T":1700000000000,"m":true}"#.to_string(),
        )
        .expect("parse aggTrade raw fixture");
        let (sym, id, trade) = decode_agg_trade(
            &raw,
            "binance:usdm:BTCUSDT",
            "binance-public",
            1,
            1,
            1_700_000_000_002_000_000,
        )
        .expect("decode aggTrade");
        assert_eq!(sym, "BTCUSDT");
        assert_eq!(id, 42);
        assert_eq!(trade.aggressor, AggressorSide::Sell);
        assert_eq!(trade.price, 6_500_050_000_000);
        assert_eq!(trade.quantity, 25_000_000);
    }
}
