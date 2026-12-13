use std::{cell::Cell, collections::BTreeMap};

use num_traits::ToPrimitive as _;

use aeris_market_data::AggressorTradeVolumes;

use crate::OrderBookFrame;
use crate::order_book::compact_dom_quantity_text;

use super::layout::{ceil_price_to_tick, floor_price_to_tick};

/// The side whose aggressors dominated the volume traded at one price.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum TradeImbalance {
    Buyers,
    Sellers,
}

pub(super) fn trade_imbalance(
    volumes: AggressorTradeVolumes,
    ratio: Option<u32>,
) -> Option<TradeImbalance> {
    let ratio = i128::from(ratio?);
    if volumes.buy <= 0 || volumes.sell <= 0 {
        return None;
    }
    let buy = i128::from(volumes.buy);
    let sell = i128::from(volumes.sell);
    if buy >= sell * ratio {
        Some(TradeImbalance::Buyers)
    } else if sell >= buy * ratio {
        Some(TradeImbalance::Sellers)
    } else {
        None
    }
}

pub(super) fn is_large_lot(
    quantity: Option<i64>,
    quantity_scale: u8,
    threshold: Option<u32>,
) -> bool {
    let (Some(quantity), Some(threshold)) = (quantity, threshold) else {
        return false;
    };
    10_i128
        .checked_pow(u32::from(quantity_scale))
        .and_then(|unit| unit.checked_mul(i128::from(threshold)))
        .is_some_and(|minimum| i128::from(quantity) >= minimum)
}

/// Buy-aggressor minus sell-aggressor volume, the Delta column's value.
pub(super) const fn price_delta(volumes: AggressorTradeVolumes) -> i64 {
    volumes.buy.saturating_sub(volumes.sell)
}

pub(super) const fn price_volume(volumes: AggressorTradeVolumes) -> i64 {
    volumes.buy.saturating_add(volumes.sell)
}

/// The ladder row holding the most traded volume of the retained tape.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct VolumeProfilePeak {
    pub(super) price: i64,
    pub(super) total: i64,
}

/// The point of control on the rows the ladder shows: price-grid rows group volume
/// by the active effective tick, and the real-level ladder reads each exact price.
pub(super) fn volume_profile_peak(
    frame: &OrderBookFrame,
    effective_tick: Option<i64>,
) -> Option<VolumeProfilePeak> {
    let tick = effective_tick.filter(|tick| *tick > 0).unwrap_or(1);
    grouped_volume_peak(&frame.traded_volumes, tick)
}

/// Sells group down and buys group up to their row. Both projections stay in
/// ascending row order, so one merge visits each row once; a tie keeps the lower price.
pub(super) fn grouped_volume_peak(
    traded_volumes: &BTreeMap<i64, AggressorTradeVolumes>,
    tick: i64,
) -> Option<VolumeProfilePeak> {
    let mut sells = traded_volumes
        .iter()
        .filter(|(_, volumes)| volumes.sell > 0)
        .filter_map(|(price, volumes)| Some((floor_price_to_tick(*price, tick)?, volumes.sell)))
        .peekable();
    let mut buys = traded_volumes
        .iter()
        .filter(|(_, volumes)| volumes.buy > 0)
        .filter_map(|(price, volumes)| Some((ceil_price_to_tick(*price, tick)?, volumes.buy)))
        .peekable();
    let mut peak: Option<VolumeProfilePeak> = None;
    let mut row: Option<VolumeProfilePeak> = None;
    loop {
        let sell_first = match (sells.peek(), buys.peek()) {
            (Some(sell), Some(buy)) => sell.0 <= buy.0,
            (Some(_), None) => true,
            (None, Some(_)) => false,
            (None, None) => break,
        };
        let next = if sell_first {
            sells.next()
        } else {
            buys.next()
        };
        let Some((price, volume)) = next else {
            break;
        };
        if let Some(current) = row.as_mut().filter(|current| current.price == price) {
            current.total = current.total.saturating_add(volume);
        } else if let Some(finished) = row.replace(VolumeProfilePeak {
            price,
            total: volume,
        }) {
            peak = Some(higher_peak(peak, finished));
        }
    }
    row.map_or(peak, |finished| Some(higher_peak(peak, finished)))
}

fn higher_peak(peak: Option<VolumeProfilePeak>, row: VolumeProfilePeak) -> VolumeProfilePeak {
    match peak {
        Some(peak) if peak.total >= row.total => peak,
        _ => row,
    }
}

pub(super) struct DepthTotals {
    pub(super) bid_pct: i128,
    pub(super) ask_pct: i128,
    pub(super) bid_ratio: f32,
    pub(super) ask_ratio: f32,
    pub(super) bid_total_text: String,
    pub(super) ask_total_text: String,
}

pub(super) fn depth_totals(frame: &OrderBookFrame) -> Option<DepthTotals> {
    let mut total_bid: i128 = 0;
    let mut total_ask: i128 = 0;
    if frame.rows.is_empty() {
        if let Some(quantity) = frame.best_bid.as_ref().and_then(|level| level.quantity)
            && quantity > 0
        {
            total_bid = i128::from(quantity);
        }
        if let Some(quantity) = frame.best_ask.as_ref().and_then(|level| level.quantity)
            && quantity > 0
        {
            total_ask = i128::from(quantity);
        }
    } else {
        for row in &frame.rows {
            if let Some(quantity) = row.bid.as_ref().and_then(|level| level.quantity)
                && quantity > 0
            {
                total_bid = total_bid.saturating_add(i128::from(quantity));
            }
            if let Some(quantity) = row.ask.as_ref().and_then(|level| level.quantity)
                && quantity > 0
            {
                total_ask = total_ask.saturating_add(i128::from(quantity));
            }
        }
    }
    let combined = total_bid.saturating_add(total_ask);
    if combined <= 0 {
        return None;
    }
    let bid_basis_points = total_bid
        .saturating_mul(10_000)
        .checked_div(combined)
        .unwrap_or(5_000)
        .clamp(0, 10_000);
    let bid_pct = (bid_basis_points + 50) / 100;
    let bid_ratio = f32::from(u16::try_from(bid_basis_points).unwrap_or(5_000)) / 10_000.0;
    Some(DepthTotals {
        bid_pct,
        ask_pct: 100 - bid_pct,
        bid_ratio,
        ask_ratio: (1.0 - bid_ratio).clamp(0.0, 1.0),
        bid_total_text: compact_dom_quantity_text(
            i64::try_from(total_bid).unwrap_or(i64::MAX),
            frame.quantity_scale,
        ),
        ask_total_text: compact_dom_quantity_text(
            i64::try_from(total_ask).unwrap_or(i64::MAX),
            frame.quantity_scale,
        ),
    })
}

/// 90th-percentile visible quantity so a single fleeting outlier wall does not collapse every
/// other depth bar on screen.
pub(super) fn percentile_90_quantity(values: &mut [i64]) -> i64 {
    if values.is_empty() {
        return 0;
    }
    values.sort_unstable();
    let idx = (values.len().saturating_sub(1) * 9 + 5) / 10;
    values[idx.min(values.len() - 1)]
}

/// Asymmetric EMA smoother for depth-bar reference scaling: responds promptly to real liquidity
/// expansion (`alpha_up = 0.25`) and decays smoothly (`alpha_down = 0.08`) to stop flicker.
pub(super) fn smooth_reference_max(reference: &Cell<f64>, sample: i64) -> i64 {
    let current = reference.get();
    let target = sample
        .max(0)
        .to_f64()
        .expect("every i64 fits the f64 range");
    let next = smooth_reference(current, target);
    reference.set(next);
    // The largest i64 rounds to 2^63 in f64. Saturate the display scale at that boundary.
    next.round().to_i64().unwrap_or(i64::MAX).max(sample.min(1))
}

fn smooth_reference(current: f64, target: f64) -> f64 {
    if target <= 0.0 {
        return current * 0.92;
    }
    if current <= 0.0 {
        return target;
    }
    let alpha = if target >= current { 0.25 } else { 0.08 };
    current + alpha * (target - current)
}
