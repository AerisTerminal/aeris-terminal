#[cfg(test)]
use std::cmp::Ordering;
use std::collections::HashMap;

use aeris_market_data::AggressorTradeVolumes;

use crate::order_book::{compact_dom_quantity_text, fixed_tick_price_text};
use crate::{OrderBookColumnLevel, OrderBookFrame};

use super::analytics::percentile_90_quantity;
use super::{
    BookColumnSide, HYPERLIQUID_DISPLAY_SIGNIFICANT_FIGURES, MAXIMUM_PRICE_GRID_ROWS,
    MAXIMUM_TRADE_PRICES_FOR_GRID_INFERENCE, MINIMUM_PRICE_GRID_ROWS_PER_SIDE, OrderBookLevelSide,
    OrderBookWorkingOrder,
};

/// Margin from the edge of the static grid runway before re-anchoring `top_price`.
const STATIC_GRID_REANCHOR_MARGIN_ROWS: usize = 256;

/// Presentation-only stationary fixed-tick ladder grid.
///
/// Unlike a spread-anchored grid (which shifts every row index whenever `best_bid` ticks),
/// `top_price` remains completely fixed while live quotes oscillate inside the runway so every
/// price stays locked to the exact same row and pixel coordinate.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct PriceGridLayout {
    /// Highest price in the static grid (index `0`), always an exact multiple of `tick`.
    pub(super) top_price: i64,
    /// Effective tick step (`base_tick * grouping_multiplier`).
    pub(super) tick: i64,
    /// Total consecutive price rows (`price(i) = top_price - i * tick`).
    pub(super) row_count: usize,
}

impl PriceGridLayout {
    pub(super) const fn item_count(self) -> usize {
        self.row_count
    }

    pub(super) fn price_at(self, index: usize) -> Option<i64> {
        if index >= self.row_count || self.tick <= 0 {
            return None;
        }
        let steps = i64::try_from(index).ok()?;
        let delta = self.tick.checked_mul(steps)?;
        let price = self.top_price.checked_sub(delta)?;
        (price > 0).then_some(price)
    }

    pub(super) fn index_of_price(self, price: i64) -> Option<usize> {
        if self.tick <= 0 || self.row_count == 0 || price > self.top_price {
            return None;
        }
        let steps = (self.top_price - price) / self.tick;
        let index = usize::try_from(steps).ok()?;
        (index < self.row_count).then_some(index)
    }

    pub(super) fn contains_with_margin(self, price: i64) -> bool {
        let Some(index) = self.index_of_price(price) else {
            return false;
        };
        let margin = STATIC_GRID_REANCHOR_MARGIN_ROWS.min(self.row_count / 4);
        index >= margin && index + margin < self.row_count
    }
}

/// Resolves the raw base price increment for `frame` without grouping.
pub(super) fn base_price_increment(frame: &OrderBookFrame) -> Option<i64> {
    if frame.provider_id == "hyperliquid" {
        hyperliquid_display_tick(frame)
    } else {
        frame
            .price_increment
            .filter(|increment| *increment > 0)
            .or_else(|| observed_price_increment(frame))
    }
}

/// Smart per-instrument default grouping multiplier so volatile/fine-tick crypto feeds
/// (e.g. BTCUSDT at $0.01/$0.10 ticks) open readable immediately while futures (NQ/ES at
/// 0.25 ticks) default to 1x native tick granularity.
pub(super) fn default_grouping_multiplier(frame: &OrderBookFrame, base_tick: i64) -> i64 {
    if base_tick <= 0 || frame.provider_id == "hyperliquid" {
        return 1;
    }
    let Some(mid) = reference_mid_price(frame) else {
        return 1;
    };
    let ticks_in_price = mid / base_tick;
    // Futures (price_scale <= 2, e.g. ES/NQ/CL/GC) keep 1x native tick by default.
    if frame.price_scale <= 2 && ticks_in_price <= 200_000 {
        return 1;
    }
    if ticks_in_price <= 15_000 {
        return 1;
    }
    // Target ~0.007%–0.015% of price (~7,000–14,000 ticks across the price) snapped to a clean
    // 1 / 2 / 5 * 10^k multiplier (e.g. $5 or $10 on BTCUSDT, $0.50 or $1 on ETHUSDT).
    let target_mult = (ticks_in_price / 14_000).max(1);
    clean_multiplier_at_least(target_mult)
}

fn clean_multiplier_at_least(target: i64) -> i64 {
    const CLEAN: [i64; 18] = [
        1, 2, 4, 5, 10, 20, 25, 50, 100, 250, 500, 1_000, 2_500, 5_000, 10_000, 25_000, 50_000,
        100_000,
    ];
    for &m in &CLEAN {
        if m >= target {
            return m;
        }
    }
    *CLEAN.last().unwrap_or(&1)
}

/// Ordered tick-grouping multipliers offered in the DOM header selector for `frame`.
pub(super) fn grouping_multiplier_choices(frame: &OrderBookFrame, base_tick: i64) -> Vec<i64> {
    if base_tick <= 0 {
        return vec![1];
    }
    let default_mult = default_grouping_multiplier(frame, base_tick);
    let candidates: &[i64] = if default_mult == 1 {
        // Futures / native-tick instruments (e.g. NQ 0.25 -> 0.25, 0.50, 1.00, 2.00, 5.00, 10.00)
        &[1, 2, 4, 8, 20, 40]
    } else if default_mult <= 10 {
        &[1, 2, 5, 10, 25, 50, 100]
    } else if default_mult <= 100 {
        &[1, 5, 10, 25, 50, 100, 250, 500]
    } else {
        &[10, 50, 100, 250, 500, 1_000, 2_500, 5_000]
    };
    let mut out: Vec<i64> = candidates
        .iter()
        .copied()
        .filter(|m| base_tick.checked_mul(*m).is_some_and(|t| t > 0))
        .collect();
    if !out.contains(&default_mult) && base_tick.checked_mul(default_mult).is_some() {
        out.push(default_mult);
        out.sort_unstable();
    }
    if out.is_empty() {
        out.push(1);
    }
    out
}

/// Effective price step for `frame` given an optional user-selected multiplier override.
pub(super) fn effective_tick_size(
    frame: &OrderBookFrame,
    grouping_override: Option<i64>,
) -> Option<i64> {
    let base_tick = base_price_increment(frame)?;
    let multiplier = grouping_override
        .filter(|m| *m > 0)
        .unwrap_or_else(|| default_grouping_multiplier(frame, base_tick));
    base_tick.checked_mul(multiplier).filter(|t| *t > 0)
}

fn initial_ask_rows(frame: &OrderBookFrame, ask_start: i64, tick: i64) -> Option<usize> {
    let Some(ask) = display_best_ask(frame) else {
        return Some(1);
    };
    let start = ceil_price_to_tick(ask.price, tick)?;
    if start < ask_start {
        return None;
    }
    let distance = start.checked_sub(ask_start)?;
    Some(usize::try_from(distance / tick).ok()?.saturating_add(1))
}

/// Builds a fresh static price grid centered on `frame`'s inside market at `tick`.
pub(super) fn build_static_price_grid(
    frame: &OrderBookFrame,
    tick: i64,
) -> Option<PriceGridLayout> {
    if tick <= 0 {
        return None;
    }
    let anchor_bid = price_grid_anchor_best_bid(frame, tick)?;
    let ask_start = anchor_bid.checked_add(tick)?;

    let mut bid_rows = 1usize;
    let mut ask_rows = initial_ask_rows(frame, ask_start, tick)?;
    for level in frame.rows.iter().filter_map(|row| row.bid.as_ref()) {
        let price = floor_price_to_tick(level.price, tick)?;
        if price <= anchor_bid {
            let distance = anchor_bid.checked_sub(price)?;
            bid_rows = bid_rows.max(usize::try_from(distance / tick).ok()?.saturating_add(1));
        }
    }
    for level in frame.rows.iter().filter_map(|row| row.ask.as_ref()) {
        let price = ceil_price_to_tick(level.price, tick)?;
        if price >= ask_start {
            let distance = price.checked_sub(ask_start)?;
            ask_rows = ask_rows.max(usize::try_from(distance / tick).ok()?.saturating_add(1));
        }
    }

    let bid_capacity = usize::try_from((anchor_bid - 1) / tick)
        .ok()?
        .saturating_add(1);
    let ask_capacity = usize::try_from((i64::MAX - ask_start) / tick)
        .ok()?
        .saturating_add(1);
    bid_rows = bid_rows
        .max(MINIMUM_PRICE_GRID_ROWS_PER_SIDE)
        .min(bid_capacity);
    ask_rows = ask_rows
        .max(MINIMUM_PRICE_GRID_ROWS_PER_SIDE)
        .min(ask_capacity);
    let row_count = ask_rows.checked_add(bid_rows)?;
    if row_count == 0 || row_count > MAXIMUM_PRICE_GRID_ROWS {
        return None;
    }
    let ask_span = i64::try_from(ask_rows.saturating_sub(1)).ok()?;
    let top_price = ask_start.checked_add(tick.checked_mul(ask_span)?)?;
    Some(PriceGridLayout {
        top_price,
        tick,
        row_count,
    })
}

/// Preserves an existing stationary `PriceGridLayout` across live ticks unless the tick step
/// changed or the current inside market moved near the grid runway boundary.
pub(super) fn resolve_static_price_grid(
    current: Option<PriceGridLayout>,
    frame: &OrderBookFrame,
    grouping_override: Option<i64>,
) -> Option<PriceGridLayout> {
    let tick = effective_tick_size(frame, grouping_override)?;
    if let Some(grid) = current
        && grid.tick == tick
    {
        let center = grid_center_price(frame, tick);
        if center.is_none_or(|price| grid.contains_with_margin(price)) {
            return Some(grid);
        }
    }
    build_static_price_grid(frame, tick)
}

#[cfg(test)]
pub(super) fn price_grid_layout(frame: &OrderBookFrame) -> Option<PriceGridLayout> {
    let tick = effective_tick_size(frame, None)?;
    build_static_price_grid(frame, tick)
}

/// Target mid/inside price aligned to `tick` used for centering the ladder.
pub(super) fn grid_center_price(frame: &OrderBookFrame, tick: i64) -> Option<i64> {
    if tick <= 0 {
        return None;
    }
    match (
        display_best_bid(frame).map(|l| l.price),
        display_best_ask(frame).map(|l| l.price),
    ) {
        (Some(bid), Some(ask)) if bid > 0 && ask > 0 => {
            let mid = bid.saturating_add(ask.saturating_sub(bid) / 2);
            floor_price_to_tick(mid, tick)
        }
        (Some(bid), _) if bid > 0 => floor_price_to_tick(bid, tick),
        (_, Some(ask)) if ask > 0 => ceil_price_to_tick(ask, tick),
        _ => price_grid_anchor_best_bid(frame, tick),
    }
}

pub(super) fn grid_recenter_index(grid: PriceGridLayout, frame: &OrderBookFrame) -> Option<usize> {
    let center = grid_center_price(frame, grid.tick)?;
    grid.index_of_price(center)
}

pub(super) fn ladder_recenter_index_with_grid(
    grid: Option<PriceGridLayout>,
    frame: &OrderBookFrame,
) -> Option<usize> {
    grid.and_then(|g| grid_recenter_index(g, frame))
        .or_else(|| ladder_layout(frame).recenter_index())
}

fn reference_mid_price(frame: &OrderBookFrame) -> Option<i64> {
    match (
        display_best_bid(frame).map(|l| l.price),
        display_best_ask(frame).map(|l| l.price),
    ) {
        (Some(b), Some(a)) if b > 0 && a > 0 => Some(b.saturating_add(a.saturating_sub(b) / 2)),
        (Some(b), None) if b > 0 => Some(b),
        (None, Some(a)) if a > 0 => Some(a),
        _ => frame
            .traded_volumes
            .last_key_value()
            .map(|(p, _)| *p)
            .filter(|p| *p > 0),
    }
}

fn hyperliquid_display_tick(frame: &OrderBookFrame) -> Option<i64> {
    let price = reference_mid_price(frame)?;
    let digits = price.ilog10().saturating_add(1);
    10_i64.checked_pow(digits.saturating_sub(HYPERLIQUID_DISPLAY_SIGNIFICANT_FIGURES))
}

pub(super) fn floor_price_to_tick(price: i64, tick: i64) -> Option<i64> {
    if price <= 0 || tick <= 0 {
        return None;
    }
    price.div_euclid(tick).checked_mul(tick)
}

pub(super) fn ceil_price_to_tick(price: i64, tick: i64) -> Option<i64> {
    let floor = floor_price_to_tick(price, tick)?;
    if floor == price {
        Some(price)
    } else {
        floor.checked_add(tick)
    }
}

pub(super) fn observed_price_increment(frame: &OrderBookFrame) -> Option<i64> {
    let mut anchor = None;
    let mut increment = 0;
    for price in frame
        .best_bid
        .iter()
        .chain(frame.best_ask.iter())
        .map(|level| level.price)
        .chain(
            frame
                .rows
                .iter()
                .flat_map(|row| row.bid.iter().chain(row.ask.iter()))
                .map(|level| level.price),
        )
    {
        observe_price_increment(&mut anchor, &mut increment, price);
    }
    if increment == 0 {
        let sample_per_edge = MAXIMUM_TRADE_PRICES_FOR_GRID_INFERENCE / 2;
        for price in frame
            .traded_volumes
            .keys()
            .take(sample_per_edge)
            .chain(frame.traded_volumes.keys().rev().take(sample_per_edge))
            .copied()
        {
            observe_price_increment(&mut anchor, &mut increment, price);
        }
    }
    (increment > 0).then_some(increment)
}

fn observe_price_increment(anchor: &mut Option<i64>, increment: &mut i64, price: i64) {
    if price <= 0 {
        return;
    }
    let Some(anchor_price) = *anchor else {
        *anchor = Some(price);
        return;
    };
    let gap = (price - anchor_price).abs();
    if gap == 0 {
        return;
    }
    *increment = if *increment == 0 {
        gap
    } else {
        greatest_common_divisor(*increment, gap)
    };
}

const fn greatest_common_divisor(mut left: i64, mut right: i64) -> i64 {
    while right != 0 {
        let remainder = left % right;
        left = right;
        right = remainder;
    }
    left.abs()
}

fn price_grid_anchor_best_bid(frame: &OrderBookFrame, tick: i64) -> Option<i64> {
    if let Some(best_bid) = display_best_bid(frame).map(|level| level.price) {
        return floor_price_to_tick(best_bid, tick).filter(|price| *price > 0);
    }
    if let Some(best_ask) = display_best_ask(frame).map(|level| level.price) {
        return ceil_price_to_tick(best_ask, tick)?
            .checked_sub(tick)
            .filter(|price| *price > 0);
    }

    let (&minimum_trade, _) = frame.traded_volumes.first_key_value()?;
    let (&maximum_trade, _) = frame.traded_volumes.last_key_value()?;
    let distance = maximum_trade.checked_sub(minimum_trade)?;
    if minimum_trade <= 0 || distance % tick != 0 {
        return None;
    }
    let inclusive_steps = distance.checked_div(tick)?.checked_add(1)?;
    floor_price_to_tick(
        maximum_trade
            .checked_sub(tick.checked_mul(inclusive_steps / 2)?)
            .filter(|price| *price > 0)?,
        tick,
    )
}

pub(super) fn display_best_bid(frame: &OrderBookFrame) -> Option<&OrderBookColumnLevel> {
    frame
        .rows
        .iter()
        .find_map(|row| row.bid.as_ref())
        .or(frame.best_bid.as_ref())
}

pub(super) fn display_best_ask(frame: &OrderBookFrame) -> Option<&OrderBookColumnLevel> {
    frame
        .rows
        .iter()
        .find_map(|row| row.ask.as_ref())
        .or(frame.best_ask.as_ref())
}

/// Side classification for one static price row relative to the current inside market.
pub(super) fn row_side_for_price(frame: &OrderBookFrame, price: i64, tick: i64) -> BookColumnSide {
    if let Some(best_bid) = display_best_bid(frame).and_then(|l| floor_price_to_tick(l.price, tick))
    {
        return if price <= best_bid {
            BookColumnSide::Bid
        } else {
            BookColumnSide::Ask
        };
    }
    if let Some(best_ask) = display_best_ask(frame).and_then(|l| ceil_price_to_tick(l.price, tick))
    {
        return if price >= best_ask {
            BookColumnSide::Ask
        } else {
            BookColumnSide::Bid
        };
    }
    BookColumnSide::Bid
}

#[cfg(test)]
pub(super) fn real_level_at_price(
    frame: &OrderBookFrame,
    side: BookColumnSide,
    price: i64,
) -> Option<&OrderBookColumnLevel> {
    let index = frame
        .rows
        .binary_search_by(|row| match side {
            BookColumnSide::Ask => row
                .ask
                .as_ref()
                .map_or(Ordering::Greater, |level| level.price.cmp(&price)),
            BookColumnSide::Bid => row
                .bid
                .as_ref()
                .map_or(Ordering::Greater, |level| price.cmp(&level.price)),
        })
        .ok()?;
    match side {
        BookColumnSide::Bid => frame.rows.get(index)?.bid.as_ref(),
        BookColumnSide::Ask => frame.rows.get(index)?.ask.as_ref(),
    }
}

/// One side's book levels summed onto a ladder tick.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct GroupedLevel {
    /// `None` when any level grouped here has no quantity.
    quantity: Option<i64>,
    order_count: Option<u32>,
}

/// The frame's levels grouped onto the ladder tick in one pass over the book, so each
/// ladder row reads its level instead of scanning every row of the book.
///
/// Bids are always bucketed DOWN (`floor`) and Asks UP (`ceil`) so grouped books never cross.
/// On L1-only feeds (`frame.rows.is_empty()`), live `best_bid` and `best_ask` populate the
/// `BID` and `ASK` columns directly instead of leaving them blank.
pub(super) struct GroupedBookLevels {
    bids: HashMap<i64, GroupedLevel>,
    asks: HashMap<i64, GroupedLevel>,
    ungroupable: [bool; 2],
    tick: i64,
}

impl GroupedBookLevels {
    pub(super) fn new(frame: &OrderBookFrame, tick: i64) -> Self {
        let mut grouped = Self {
            bids: HashMap::with_capacity(frame.rows.len().max(2)),
            asks: HashMap::with_capacity(frame.rows.len().max(2)),
            ungroupable: [false; 2],
            tick,
        };
        if frame.rows.is_empty() {
            // L1-only feed (or before covering depth arrives): populate BID/ASK columns directly
            // from authoritative top-of-book quotes so the DOM is immediately readable.
            if let Some(bid) = frame.best_bid.as_ref() {
                grouped.insert_level(BookColumnSide::Bid, bid, tick);
            }
            if let Some(ask) = frame.best_ask.as_ref() {
                grouped.insert_level(BookColumnSide::Ask, ask, tick);
            }
        } else {
            for row in &frame.rows {
                if let Some(bid) = row.bid.as_ref() {
                    grouped.insert_level(BookColumnSide::Bid, bid, tick);
                }
                if let Some(ask) = row.ask.as_ref() {
                    grouped.insert_level(BookColumnSide::Ask, ask, tick);
                }
            }
        }
        // Defensive guard against crossed grouped buckets when an exchange temporarily publishes
        // an equal bid/ask quote at the same tick boundary.
        let overlapping: Vec<i64> = grouped
            .bids
            .keys()
            .copied()
            .filter(|price| grouped.asks.contains_key(price))
            .collect();
        for price in overlapping {
            if let Some(ask_level) = grouped.asks.remove(&price)
                && let Some(shifted) = price.checked_add(tick)
            {
                let entry = grouped.asks.entry(shifted).or_insert(GroupedLevel {
                    quantity: Some(0),
                    order_count: Some(0),
                });
                entry.quantity = entry
                    .quantity
                    .zip(ask_level.quantity)
                    .map(|(a, b)| a.saturating_add(b));
                entry.order_count = entry
                    .order_count
                    .zip(ask_level.order_count)
                    .map(|(a, b)| a.saturating_add(b));
            }
        }
        grouped
    }

    fn insert_level(&mut self, side: BookColumnSide, level: &OrderBookColumnLevel, tick: i64) {
        let (price, levels) = match side {
            BookColumnSide::Bid => (floor_price_to_tick(level.price, tick), &mut self.bids),
            BookColumnSide::Ask => (ceil_price_to_tick(level.price, tick), &mut self.asks),
        };
        let Some(price) = price else {
            self.ungroupable[Self::side_index(side)] = true;
            return;
        };
        let entry = levels.entry(price).or_insert(GroupedLevel {
            quantity: Some(0),
            order_count: Some(0),
        });
        entry.quantity = entry
            .quantity
            .zip(level.quantity)
            .map(|(total, quantity)| total.saturating_add(quantity));
        entry.order_count = entry
            .order_count
            .zip(level.order_count)
            .map(|(total, count)| total.saturating_add(count));
    }

    const fn side_index(side: BookColumnSide) -> usize {
        match side {
            BookColumnSide::Bid => 0,
            BookColumnSide::Ask => 1,
        }
    }

    fn grouped(&self, side: BookColumnSide, price: i64) -> Option<GroupedLevel> {
        if self.ungroupable[Self::side_index(side)] {
            return None;
        }
        match side {
            BookColumnSide::Bid => self.bids.get(&price),
            BookColumnSide::Ask => self.asks.get(&price),
        }
        .copied()
        .filter(|level| level.quantity.is_some())
    }

    /// The summed quantity at `price`, without formatting its text.
    pub(super) fn quantity(&self, side: BookColumnSide, price: i64) -> Option<i64> {
        self.grouped(side, price)?.quantity
    }

    /// The grouped level drawn at `price`.
    pub(super) fn level(
        &self,
        frame: &OrderBookFrame,
        side: BookColumnSide,
        price: i64,
    ) -> Option<OrderBookColumnLevel> {
        let level = self.grouped(side, price)?;
        let quantity = level.quantity?;
        Some(OrderBookColumnLevel {
            price,
            quantity: Some(quantity),
            order_count: level.order_count,
            price_text: fixed_tick_price_text(price, frame.price_scale, self.tick),
            quantity_text: compact_dom_quantity_text(quantity, frame.quantity_scale),
            traded_volume: 0,
            traded_volume_text: String::new(),
            relative_size_bps: 0,
        })
    }
}

/// Aggregates working orders onto the grouped ladder bucket so working orders remain visible
/// across any tick-grouping step.
pub(super) fn grouped_working_order_at(
    orders: &[OrderBookWorkingOrder],
    side: OrderBookLevelSide,
    bucket_price: i64,
    tick: i64,
) -> Option<OrderBookWorkingOrder> {
    let mut matched: Option<OrderBookWorkingOrder> = None;
    for order in orders {
        if order.side != side {
            continue;
        }
        let mapped = match side {
            OrderBookLevelSide::Bid => floor_price_to_tick(order.price, tick),
            OrderBookLevelSide::Ask => ceil_price_to_tick(order.price, tick),
        };
        if mapped != Some(bucket_price) {
            continue;
        }
        match &mut matched {
            Some(existing) => {
                existing.quantity = existing.quantity.saturating_add(order.quantity);
            }
            None => {
                matched = Some(OrderBookWorkingOrder {
                    price: bucket_price,
                    side: order.side,
                    order_side: order.order_side,
                    quantity: order.quantity,
                    quantity_scale: order.quantity_scale,
                });
            }
        }
    }
    matched
}

#[cfg(test)]
pub(super) fn grouped_level_at_price(
    frame: &OrderBookFrame,
    side: BookColumnSide,
    price: i64,
    tick: i64,
) -> Option<OrderBookColumnLevel> {
    GroupedBookLevels::new(frame, tick).level(frame, side, price)
}

pub(super) fn grouped_trade_volumes_at_price(
    traded_volumes: &std::collections::BTreeMap<i64, AggressorTradeVolumes>,
    price: i64,
    tick: i64,
) -> AggressorTradeVolumes {
    if tick <= 0 {
        return AggressorTradeVolumes::default();
    }
    let mut grouped = AggressorTradeVolumes::default();
    if let Some(sell_end) = price.checked_add(tick.saturating_sub(1)) {
        for volumes in traded_volumes
            .range(price..=sell_end)
            .map(|(_, volumes)| *volumes)
        {
            grouped.sell = grouped.sell.saturating_add(volumes.sell);
        }
    }
    if let Some(buy_start) = price
        .checked_sub(tick)
        .and_then(|value| value.checked_add(1))
    {
        for volumes in traded_volumes
            .range(buy_start..=price)
            .map(|(_, volumes)| *volumes)
        {
            grouped.buy = grouped.buy.saturating_add(volumes.buy);
        }
    }
    grouped
}

/// 90th-percentile visible depth quantity across the rendered slice for flicker-free bar scaling.
pub(super) fn price_grid_visible_p90_quantity(
    levels: &GroupedBookLevels,
    layout: PriceGridLayout,
    range: std::ops::Range<usize>,
) -> i64 {
    let mut samples: Vec<i64> = Vec::with_capacity(range.len());
    for index in range {
        let Some(price) = layout.price_at(index) else {
            continue;
        };
        if let Some(q) = levels.quantity(BookColumnSide::Bid, price)
            && q > 0
        {
            samples.push(q);
        }
        if let Some(q) = levels.quantity(BookColumnSide::Ask, price)
            && q > 0
        {
            samples.push(q);
        }
    }
    percentile_90_quantity(&mut samples)
}

pub(super) fn price_grid_visible_p90_trade_quantity(
    traded: &std::collections::BTreeMap<i64, AggressorTradeVolumes>,
    layout: PriceGridLayout,
    range: std::ops::Range<usize>,
) -> i64 {
    let mut samples: Vec<i64> = Vec::with_capacity(range.len());
    for index in range {
        let Some(price) = layout.price_at(index) else {
            continue;
        };
        let m = grouped_trade_volumes_at_price(traded, price, layout.tick).maximum_side();
        if m > 0 {
            samples.push(m);
        }
    }
    percentile_90_quantity(&mut samples)
}

/// Real-level fallback ladder when no tick increment can be inferred.
/// Contains NO mid-ladder spread divider row — asks meet bids directly.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct LadderLayout {
    pub(super) ask_count: usize,
    pub(super) bid_count: usize,
}

impl LadderLayout {
    pub(super) const fn item_count(self) -> usize {
        self.ask_count + self.bid_count
    }

    pub(super) const fn recenter_index(self) -> Option<usize> {
        if self.ask_count > 0 {
            Some(self.ask_count - 1)
        } else if self.bid_count > 0 {
            Some(0)
        } else {
            None
        }
    }
}

pub(super) fn ladder_layout(frame: &OrderBookFrame) -> LadderLayout {
    LadderLayout {
        ask_count: frame.rows.iter().filter(|row| row.ask.is_some()).count(),
        bid_count: frame.rows.iter().filter(|row| row.bid.is_some()).count(),
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum LadderItemIndex {
    Ask(usize),
    Bid(usize),
}

pub(super) fn ladder_item_index(layout: LadderLayout, index: usize) -> Option<LadderItemIndex> {
    if index < layout.ask_count {
        return Some(LadderItemIndex::Ask(layout.ask_count - index - 1));
    }
    let bid_index = index - layout.ask_count;
    if bid_index < layout.bid_count {
        Some(LadderItemIndex::Bid(bid_index))
    } else {
        None
    }
}

pub(super) fn ladder_visible_p90_quantity(
    frame: &OrderBookFrame,
    layout: LadderLayout,
    range: std::ops::Range<usize>,
) -> i64 {
    let mut samples: Vec<i64> = range
        .filter_map(|index| match ladder_item_index(layout, index)? {
            LadderItemIndex::Ask(row_index) => frame.rows.get(row_index)?.ask.as_ref(),
            LadderItemIndex::Bid(row_index) => frame.rows.get(row_index)?.bid.as_ref(),
        })
        .filter_map(|level| level.quantity.filter(|q| *q > 0))
        .collect();
    percentile_90_quantity(&mut samples)
}

pub(super) fn ladder_visible_p90_trade_quantity(
    frame: &OrderBookFrame,
    traded: &std::collections::BTreeMap<i64, AggressorTradeVolumes>,
    layout: LadderLayout,
    range: std::ops::Range<usize>,
) -> i64 {
    let mut samples: Vec<i64> = range
        .filter_map(|index| match ladder_item_index(layout, index)? {
            LadderItemIndex::Ask(row_index) => frame.rows.get(row_index)?.ask.as_ref(),
            LadderItemIndex::Bid(row_index) => frame.rows.get(row_index)?.bid.as_ref(),
        })
        .filter_map(|level| traded.get(&level.price).copied())
        .map(AggressorTradeVolumes::maximum_side)
        .filter(|q| *q > 0)
        .collect();
    percentile_90_quantity(&mut samples)
}
