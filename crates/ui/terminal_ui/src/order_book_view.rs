mod analytics;
mod columns;
mod layout;
mod sticky_trades;

#[cfg(test)]
use analytics::grouped_volume_peak;
use analytics::{
    TradeImbalance, VolumeProfilePeak, depth_totals, is_large_lot, price_delta, price_volume,
    smooth_reference_max, trade_imbalance, volume_profile_peak,
};
pub use columns::{
    OrderBookColumn, OrderBookColumnVisibility, OrderBookConnectionState, OrderBookHighlights,
    OrderBookRefreshCadence,
};
use layout::{
    GroupedBookLevels, LadderItemIndex, LadderLayout, PriceGridLayout, base_price_increment,
    ceil_price_to_tick, default_grouping_multiplier, display_best_ask, display_best_bid,
    floor_price_to_tick, grouped_trade_volumes_at_price, grouped_working_order_at,
    grouping_multiplier_choices, ladder_item_index, ladder_layout, ladder_recenter_index_with_grid,
    ladder_visible_p90_quantity, ladder_visible_p90_trade_quantity,
    price_grid_visible_p90_quantity, price_grid_visible_p90_trade_quantity,
    resolve_static_price_grid, row_side_for_price,
};
#[cfg(test)]
use layout::{
    effective_tick_size, grid_recenter_index, grouped_level_at_price, observed_price_increment,
    price_grid_layout, real_level_at_price,
};
use sticky_trades::{SizeChangeCueTracker, SizeChangeDirection, StickyInsideTrades};

#[cfg(test)]
use crate::OrderBookRow;
use crate::order_book::{
    compact_dom_quantity_text, compact_quantity_text, fixed_tick_price_text,
    grouped_fixed_point_text,
};
use crate::{OrderBookColumnLevel, OrderBookFrame};
use aeris_design_system::{
    AerisTheme, RadiusToken, ThemeColor, TypographyRole, platform_font_family,
    platform_numeric_font_family, platform_typography,
};
use aeris_localization::{chart_ui, tr};
use aeris_market_data::{
    AggressorTradeVolumes, OrderBookRecoveryReason, OrderBookState, OrderQueueLevel,
    OrderQueueState,
};
use aeris_trading::{FixedPoint, OrderSide, project_unrealized_pnl};
use gpui::{
    AnyElement, Context, Div, Entity, EventEmitter, Hsla, IntoElement, Render, ScrollStrategy,
    UniformListScrollHandle, Window, div, prelude::*, px, relative, uniform_list,
};
#[cfg(test)]
use std::collections::BTreeMap;
use std::{
    cell::Cell,
    sync::Arc,
    time::{Duration, Instant},
};

const HEADER_HEIGHT: f32 = 24.0;
/// Fixed L1 / spread / tick-grouping strip above the column headers (replaces the jumping
/// mid-ladder spread divider row).
const L1_SUMMARY_BAR_HEIGHT: f32 = 26.0;
const ROW_HEIGHT: f32 = 22.0;
const FOOTER_HEIGHT: f32 = 28.0;
const TEXT_SIZE: f32 = 12.0;
const HEADER_TEXT_SIZE: f32 = 11.0;
const BAR_INSET_Y: f32 = 2.0;
/// Minimum cooldown between automatic inner-band re-centers so price motion never jerks the DOM.
const AUTO_CENTER_COOLDOWN: Duration = Duration::from_millis(750);
const MAXIMUM_TRADE_PRICES_FOR_GRID_INFERENCE: usize = 64;
// Match the reference ladder's four-significant-figure Hyperliquid grouping.
// Derive this from price magnitude rather than the current top-20 snapshot's
// sparse level gaps, which can otherwise make BTC jump between $10 and $100
// rows as liquidity changes.
const HYPERLIQUID_DISPLAY_SIGNIFICANT_FIGURES: u32 = 4;
/// A continuous presentation grid extends at least this many authoritative
/// ticks above and below the spread when a provider supplied a real increment.
/// This is UI runway only; canonical depth remains untouched and real levels
/// farther away extend the grid as needed.
const MINIMUM_PRICE_GRID_ROWS_PER_SIDE: usize = 4_096;
/// Protect GPUI/f32 layout precision from pathological sparse books. Crossing
/// this limit falls back to the all-real-level virtual ladder, so no depth is
/// hidden or truncated.
// 524,288 rows * 16 px ~= 8.4M px, comfortably below f32's 2^24
// integer-exact boundary. Wider sparse spans fall back to the real-level list.
const MAXIMUM_PRICE_GRID_ROWS: usize = 524_288;

/// Which side of the ladder a trading click targets.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OrderBookLevelSide {
    Bid,
    Ask,
}

/// Provider-neutral ladder intent emitted to the desktop command adapter.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OrderBookLevelClick {
    pub price: i64,
    pub side: OrderBookLevelSide,
}

/// Provider-neutral ladder intent for moving a working order between price levels.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OrderBookLevelDrop {
    pub source_price: i64,
    pub source_side: OrderBookLevelSide,
    pub target_price: i64,
    pub target_side: OrderBookLevelSide,
}

/// Bounded presentation data for a working simulated order at a ladder price.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OrderBookWorkingOrder {
    pub price: i64,
    /// Ladder side the order rests on; a buy stop rests on the ask side.
    pub side: OrderBookLevelSide,
    /// Buy or sell direction of the order itself, independent of its ladder side.
    pub order_side: OrderSide,
    pub quantity: i64,
    pub quantity_scale: u8,
}

/// Bounded presentation data for the selected net position's average-entry level.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OrderBookPositionMarker {
    pub price: i64,
    pub side: OrderBookLevelSide,
    pub quantity: i64,
    pub quantity_scale: u8,
    pub point_value: Option<FixedPoint>,
    pub currency_scale: u8,
}

/// Bounded construction-time telemetry for the virtualized ladder render tree.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct OrderBookRenderMetrics {
    pub sample_count: u64,
    pub last_nanos: u64,
    pub maximum_nanos: u64,
}

impl OrderBookRenderMetrics {
    fn record(&mut self, elapsed_nanos: u128) {
        let elapsed_nanos = u64::try_from(elapsed_nanos).unwrap_or(u64::MAX);
        self.sample_count = self.sample_count.saturating_add(1);
        self.last_nanos = elapsed_nanos;
        self.maximum_nanos = self.maximum_nanos.max(elapsed_nanos);
    }
}
// The narrow columns hold an uppercase 11 px header; at 0.15 the longest
// shipped translation (Spanish and Portuguese "COMPRA") still fits.
const PNL_WIDTH: f32 = 0.10;
const BOOK_WIDTH: f32 = 0.22;
const TRADE_WIDTH: f32 = 0.13;
const PRICE_WIDTH: f32 = 0.30;
const ORDERS_WIDTH: f32 = 0.15;
const QUEUE_WIDTH: f32 = 0.30;
const DELTA_WIDTH: f32 = 0.13;
const VOLUME_WIDTH: f32 = 0.16;
/// A queue cell lists at most this many leading orders; the rest show as a count.
const MAXIMUM_QUEUE_CELL_ORDERS: usize = 12;

fn platform_font_weight(role: TypographyRole) -> gpui::FontWeight {
    gpui::FontWeight(f32::from(platform_typography().weight(role)))
}

fn platform_tabular_numerals() -> gpui::FontFeatures {
    gpui::FontFeatures(Arc::new(vec![(
        platform_typography().tabular_numerals_feature().to_owned(),
        1,
    )]))
}

/// Flush, square-edged GPUI view for one immutable read-only Order Book frame.
pub struct ReadOnlyOrderBookView {
    frame: Option<Arc<OrderBookFrame>>,
    /// Stationary price grid anchored to a fixed top price so rows never jump on live ticks.
    static_grid: Option<PriceGridLayout>,
    /// Optional user-selected tick-grouping multiplier (`None` = smart per-instrument default).
    grouping_override: Option<i64>,
    /// Fixed visual repaint cadence (default 75ms) decoupled from 0ms book ingestion.
    refresh_cadence: OrderBookRefreshCadence,
    pending_frame: Option<Arc<OrderBookFrame>>,
    last_visual_install: Option<Instant>,
    cadence_flush_task: Option<gpui::Task<()>>,
    working_orders: Vec<OrderBookWorkingOrder>,
    position_marker: Option<OrderBookPositionMarker>,
    unavailable: bool,
    connection_state: OrderBookConnectionState,
    theme: AerisTheme,
    ladder_scroll: UniformListScrollHandle,
    follow_center: bool,
    /// True while the user's cursor is hovering inside the DOM; pauses auto-centering.
    is_hovered: bool,
    last_auto_center: Option<Instant>,
    /// Last rendered visible item range reported by `uniform_list` for inner-band auto-centering.
    visible_range: Arc<Cell<Option<(usize, usize)>>>,
    /// EMA-smoothed 90th-percentile visible depth/trade reference scales (stops bar flicker).
    smoothed_depth_max: Arc<Cell<f64>>,
    smoothed_trade_max: Arc<Cell<f64>>,
    /// Jigsaw/Quantower-style sticky inside-market recent `SELL`/`BUY` trades + last print.
    sticky_trades: StickyInsideTrades,
    /// Subtle 180ms size-change cues per resting price level.
    size_cues: SizeChangeCueTracker,
    columns: OrderBookColumnVisibility,
    highlights: OrderBookHighlights,
    /// Computed once per installed frame, and only while the Volume column shows.
    volume_peak: Option<VolumeProfilePeak>,
    render_metrics: OrderBookRenderMetrics,
}

impl EventEmitter<OrderBookLevelClick> for ReadOnlyOrderBookView {}
impl EventEmitter<OrderBookLevelDrop> for ReadOnlyOrderBookView {}

impl ReadOnlyOrderBookView {
    #[must_use]
    pub fn new(theme: AerisTheme) -> Self {
        Self {
            frame: None,
            static_grid: None,
            grouping_override: None,
            refresh_cadence: OrderBookRefreshCadence::default(),
            pending_frame: None,
            last_visual_install: None,
            cadence_flush_task: None,
            working_orders: Vec::new(),
            position_marker: None,
            unavailable: false,
            connection_state: OrderBookConnectionState::Online,
            theme,
            ladder_scroll: UniformListScrollHandle::new(),
            follow_center: true,
            is_hovered: false,
            last_auto_center: None,
            visible_range: Arc::new(Cell::new(None)),
            smoothed_depth_max: Arc::new(Cell::new(0.0)),
            smoothed_trade_max: Arc::new(Cell::new(0.0)),
            sticky_trades: StickyInsideTrades::default(),
            size_cues: SizeChangeCueTracker::default(),
            columns: OrderBookColumnVisibility::default(),
            highlights: OrderBookHighlights::default(),
            volume_peak: None,
            render_metrics: OrderBookRenderMetrics::default(),
        }
    }

    #[must_use]
    pub fn frame(&self) -> Option<&OrderBookFrame> {
        self.frame.as_deref()
    }

    /// The installed frame as a shared handle, for a caller that must keep it past this
    /// view's borrow without copying the book.
    #[must_use]
    pub fn shared_frame(&self) -> Option<Arc<OrderBookFrame>> {
        self.frame.clone()
    }

    pub fn set_working_orders(
        &mut self,
        working_orders: Vec<OrderBookWorkingOrder>,
        cx: &mut Context<Self>,
    ) {
        if self.working_orders != working_orders {
            self.working_orders = working_orders;
            cx.notify();
        }
    }

    pub fn set_position_marker(
        &mut self,
        position_marker: Option<OrderBookPositionMarker>,
        cx: &mut Context<Self>,
    ) {
        if self.position_marker != position_marker {
            self.position_marker = position_marker;
            cx.notify();
        }
    }

    #[must_use]
    pub const fn columns(&self) -> OrderBookColumnVisibility {
        self.columns
    }

    /// Returns bounded ladder render-tree construction telemetry.
    #[must_use]
    pub const fn render_metrics(&self) -> OrderBookRenderMetrics {
        self.render_metrics
    }

    pub fn toggle_column(&mut self, column: OrderBookColumn, cx: &mut Context<Self>) {
        if self.columns.toggle(column) {
            self.refresh_volume_peak();
            cx.notify();
        }
    }

    /// Restores persisted column choices (`OrderBookColumnVisibility::chosen_bits`).
    pub fn set_chosen_columns(&mut self, bits: u16, cx: &mut Context<Self>) {
        let columns = self.columns.with_chosen_bits(bits);
        if self.columns != columns {
            self.columns = columns;
            self.refresh_volume_peak();
            cx.notify();
        }
    }

    #[must_use]
    pub const fn highlights(&self) -> OrderBookHighlights {
        self.highlights
    }

    pub fn set_highlights(&mut self, highlights: OrderBookHighlights, cx: &mut Context<Self>) {
        if self.highlights != highlights {
            self.highlights = highlights;
            cx.notify();
        }
    }

    #[must_use]
    pub const fn refresh_cadence(&self) -> OrderBookRefreshCadence {
        self.refresh_cadence
    }

    pub fn cycle_refresh_cadence(&mut self, cx: &mut Context<Self>) {
        self.set_refresh_cadence(self.refresh_cadence.next(), cx);
    }

    pub fn set_refresh_cadence(
        &mut self,
        cadence: OrderBookRefreshCadence,
        cx: &mut Context<Self>,
    ) {
        if self.refresh_cadence != cadence {
            self.refresh_cadence = cadence;
            cx.notify();
        }
    }

    /// Steps tick grouping to the next clean choice (wrapping around when cycling).
    pub fn cycle_tick_grouping(&mut self, cx: &mut Context<Self>) {
        let Some(frame) = self.frame.as_deref() else {
            return;
        };
        let Some(base_tick) = base_price_increment(frame) else {
            return;
        };
        let choices = grouping_multiplier_choices(frame, base_tick);
        let current = self
            .grouping_override
            .unwrap_or_else(|| default_grouping_multiplier(frame, base_tick));
        let next_idx = choices
            .iter()
            .position(|&m| m == current)
            .map_or(0, |i| (i + 1) % choices.len());
        let next_mult = choices[next_idx];
        self.apply_grouping_multiplier(Some(next_mult), cx);
    }

    /// Adjusts tick grouping coarser (`coarser == true`) or finer (`coarser == false`).
    pub fn step_tick_grouping(&mut self, coarser: bool, cx: &mut Context<Self>) {
        let Some(frame) = self.frame.as_deref() else {
            return;
        };
        let Some(base_tick) = base_price_increment(frame) else {
            return;
        };
        let choices = grouping_multiplier_choices(frame, base_tick);
        let current = self
            .grouping_override
            .unwrap_or_else(|| default_grouping_multiplier(frame, base_tick));
        let pos = choices
            .iter()
            .position(|&m| m >= current)
            .unwrap_or(choices.len().saturating_sub(1));
        let next_idx = if coarser {
            (pos + 1).min(choices.len().saturating_sub(1))
        } else {
            pos.saturating_sub(1)
        };
        self.apply_grouping_multiplier(Some(choices[next_idx]), cx);
    }

    fn apply_grouping_multiplier(&mut self, multiplier: Option<i64>, cx: &mut Context<Self>) {
        if self.grouping_override == multiplier {
            return;
        }
        self.grouping_override = multiplier;
        if let Some(frame) = self.frame.clone() {
            self.static_grid =
                resolve_static_price_grid(None, frame.as_ref(), self.grouping_override);
            self.smoothed_depth_max.set(0.0);
            self.smoothed_trade_max.set(0.0);
            self.size_cues.clear();
            self.refresh_volume_peak();
            self.follow_center = true;
            if let Some(index) = ladder_recenter_index_with_grid(self.static_grid, frame.as_ref()) {
                self.ladder_scroll
                    .scroll_to_item_strict(index, ScrollStrategy::Center);
                self.last_auto_center = Some(Instant::now());
            }
        }
        cx.notify();
    }

    /// Clears sticky inside-market `SELL` and `BUY` trade accumulators immediately.
    pub fn reset_sticky_trades(&mut self, cx: &mut Context<Self>) {
        self.sticky_trades.clear();
        self.smoothed_trade_max.set(0.0);
        cx.notify();
    }

    #[must_use]
    pub const fn is_hovered(&self) -> bool {
        self.is_hovered
    }

    fn set_hovered(&mut self, hovered: bool) {
        self.is_hovered = hovered;
    }

    fn refresh_volume_peak(&mut self) {
        self.volume_peak = if self.columns.is_visible(OrderBookColumn::Volume) {
            let tick = self.static_grid.map(|grid| grid.tick);
            self.frame
                .as_deref()
                .and_then(|frame| volume_profile_peak(frame, tick))
        } else {
            None
        };
    }

    /// Offers the queue column while the selected provider streams resting orders.
    pub fn set_order_queues_offered(&mut self, offered: bool, cx: &mut Context<Self>) {
        if self.columns.offer_order_queues(offered) {
            cx.notify();
        }
    }

    /// A deliberate ladder scroll suspends automatic spread following until reset.
    fn pause_auto_center(&mut self) {
        self.follow_center = false;
    }

    /// Returns to the current mid-price immediately and resumes smart inner-band following.
    pub fn recenter_ladder(&mut self, cx: &mut Context<Self>) {
        self.follow_center = true;
        if let Some(frame) = self.frame.as_deref()
            && let Some(index) = ladder_recenter_index_with_grid(self.static_grid, frame)
        {
            self.ladder_scroll
                .scroll_to_item_strict(index, ScrollStrategy::Center);
            self.last_auto_center = Some(Instant::now());
            cx.notify();
        }
    }

    /// Accepts an authoritative book frame at 0ms while decoupling visual repaints to the
    /// configured fixed refresh cadence (default 75ms). Instrument/selection switches and the
    /// first snapshot install immediately.
    pub fn replace_frame(&mut self, frame: OrderBookFrame, cx: &mut Context<Self>) -> bool {
        let frame = Arc::new(frame);
        let latest = self.pending_frame.as_deref().or(self.frame.as_deref());
        if latest.is_some_and(|current| frame_precedes(frame.as_ref(), current)) {
            return false;
        }
        let immediate = self.frame.as_deref().is_none_or(|current| {
            current.selection_generation != frame.selection_generation
                || current.session_generation != frame.session_generation
                || current.instrument_id != frame.instrument_id
                || current.provider_id != frame.provider_id
        });
        if immediate {
            self.pending_frame = None;
            self.cadence_flush_task = None;
            self.install_frame(frame, cx);
            return true;
        }
        let now = Instant::now();
        let cadence = self.refresh_cadence.duration();
        let elapsed = self
            .last_visual_install
            .map_or(cadence, |last| now.saturating_duration_since(last));
        if elapsed >= cadence {
            self.pending_frame = None;
            self.cadence_flush_task = None;
            self.install_frame(frame, cx);
            return true;
        }
        self.pending_frame = Some(frame);
        if self.cadence_flush_task.is_none() {
            let remaining = cadence.saturating_sub(elapsed);
            self.cadence_flush_task = Some(cx.spawn(async move |view, cx| {
                cx.background_executor().timer(remaining).await;
                if view
                    .update(cx, |view, view_cx| {
                        view.cadence_flush_task = None;
                        if let Some(pending) = view.pending_frame.take() {
                            view.install_frame(pending, view_cx);
                        }
                    })
                    .is_err()
                {}
            }));
        }
        true
    }

    pub fn clear(&mut self, cx: &mut Context<Self>) {
        let had_frames = self.discard_frames();
        let was_unavailable = std::mem::replace(&mut self.unavailable, false);
        if had_frames || was_unavailable {
            cx.notify();
        }
    }

    /// Marks the order book as known-unavailable after a concrete failure (dead
    /// worker, stopped provider). Preserves last valid snapshot during transient reconnects;
    /// clears only on terminal failure.
    pub fn mark_unavailable(&mut self, cx: &mut Context<Self>) {
        let had_frames = self.discard_frames();
        if !self.unavailable || had_frames {
            self.unavailable = true;
            cx.notify();
        }
    }

    fn discard_frames(&mut self) -> bool {
        self.pending_frame = None;
        self.cadence_flush_task = None;
        self.static_grid = None;
        self.grouping_override = None;
        self.last_visual_install = None;
        self.last_auto_center = None;
        self.visible_range.set(None);
        self.smoothed_depth_max.set(0.0);
        self.smoothed_trade_max.set(0.0);
        self.sticky_trades.reset_for_instrument();
        self.size_cues.clear();
        self.volume_peak = None;
        self.frame.take().is_some()
    }

    /// Updates the connectivity banner without discarding the last valid book.
    pub fn set_connection_state(
        &mut self,
        state: OrderBookConnectionState,
        cx: &mut Context<Self>,
    ) {
        if self.connection_state != state {
            self.connection_state = state;
            cx.notify();
        }
    }

    pub fn set_theme(&mut self, theme: AerisTheme, cx: &mut Context<Self>) {
        if self.theme != theme {
            self.theme = theme;
            cx.notify();
        }
    }

    fn install_frame(&mut self, mut frame: Arc<OrderBookFrame>, cx: &mut Context<Self>) {
        let now = Instant::now();
        let instrument_changed = self.frame.as_deref().is_some_and(|current| {
            current.selection_generation != frame.selection_generation
                || current.instrument_id != frame.instrument_id
                || current.provider_id != frame.provider_id
        });
        if instrument_changed {
            self.static_grid = None;
            self.grouping_override = None;
            self.smoothed_depth_max.set(0.0);
            self.smoothed_trade_max.set(0.0);
            self.sticky_trades.reset_for_instrument();
            self.size_cues.clear();
            self.visible_range.set(None);
        }

        // Never flash-blank on reconnect or partial sync: if an empty recovering/stale frame
        // arrives for the SAME instrument while we already hold a valid snapshot, preserve the
        // last valid depth/BBO/trades and update only state & watermarks.
        if let Some(current) = self.frame.as_deref()
            && !instrument_changed
            && frame.rows.is_empty()
            && frame.best_bid.is_none()
            && frame.best_ask.is_none()
            && (!current.rows.is_empty()
                || current.best_bid.is_some()
                || current.best_ask.is_some())
        {
            let mut preserved = current.clone();
            preserved.session_generation = frame.session_generation;
            preserved.revision = frame.revision;
            preserved.source_watermark = frame.source_watermark;
            preserved.bbo_source_watermark = frame.bbo_source_watermark;
            preserved.trade_source_watermark = frame.trade_source_watermark;
            preserved.state = frame.state;
            frame = Arc::new(preserved);
        }

        let prev_grid = self.static_grid;
        let next_grid =
            resolve_static_price_grid(prev_grid, frame.as_ref(), self.grouping_override);
        let grid_reanchored = prev_grid != next_grid;
        let hard_recenter = self.frame.is_none()
            || instrument_changed
            || grid_reanchored
            || (ladder_recenter_index_with_grid(
                prev_grid,
                self.frame.as_deref().unwrap_or(frame.as_ref()),
            )
            .is_none()
                && ladder_recenter_index_with_grid(next_grid, frame.as_ref()).is_some());

        // Update sticky inside-market recent trades and resting size-change cues.
        let best_bid_price = display_best_bid(frame.as_ref()).map(|l| l.price);
        let best_ask_price = display_best_ask(frame.as_ref()).map(|l| l.price);
        self.sticky_trades
            .update(&frame.traded_volumes, best_bid_price, best_ask_price, now);
        if let Some(grid) = next_grid {
            let grouped = GroupedBookLevels::new(frame.as_ref(), grid.tick);
            let bid_iter = frame
                .rows
                .iter()
                .filter_map(|r| r.bid.as_ref())
                .chain(
                    frame
                        .rows
                        .is_empty()
                        .then_some(frame.best_bid.as_ref())
                        .flatten(),
                )
                .filter_map(|l| floor_price_to_tick(l.price, grid.tick))
                .filter_map(|p| grouped.quantity(BookColumnSide::Bid, p).map(|q| (p, q)));
            let ask_iter = frame
                .rows
                .iter()
                .filter_map(|r| r.ask.as_ref())
                .chain(
                    frame
                        .rows
                        .is_empty()
                        .then_some(frame.best_ask.as_ref())
                        .flatten(),
                )
                .filter_map(|l| ceil_price_to_tick(l.price, grid.tick))
                .filter_map(|p| grouped.quantity(BookColumnSide::Ask, p).map(|q| (p, q)));
            self.size_cues.observe_levels(bid_iter, ask_iter, now);
        }

        self.static_grid = next_grid;
        self.frame = Some(frame);
        self.last_visual_install = Some(now);
        self.refresh_volume_peak();
        self.unavailable = false;

        if hard_recenter {
            self.follow_center = true;
            if let Some(index) = self
                .frame
                .as_deref()
                .and_then(|f| ladder_recenter_index_with_grid(self.static_grid, f))
            {
                self.ladder_scroll
                    .scroll_to_item_strict(index, ScrollStrategy::Center);
                self.last_auto_center = Some(now);
            }
        } else if self.follow_center && !self.is_hovered {
            let cooldown_ready = self
                .last_auto_center
                .is_none_or(|last| now.saturating_duration_since(last) >= AUTO_CENTER_COOLDOWN);
            if cooldown_ready
                && let Some(target) = self
                    .frame
                    .as_deref()
                    .and_then(|f| ladder_recenter_index_with_grid(self.static_grid, f))
                && should_soft_auto_center(self.visible_range.get(), target)
            {
                self.ladder_scroll
                    .scroll_to_item_strict(target, ScrollStrategy::Center);
                self.last_auto_center = Some(now);
            }
        }
        cx.notify();
    }
}

/// Returns true only when `target_index` drifts outside the safe inner 60% viewport band
/// (top 20% or bottom 20% of visible rows). Never triggers on every tick!
fn should_soft_auto_center(visible_range: Option<(usize, usize)>, target_index: usize) -> bool {
    let Some((start, end)) = visible_range else {
        return false;
    };
    let span = end.saturating_sub(start);
    if span < 5 {
        return false;
    }
    let outer_band = (span / 5).max(1);
    let safe_top = start.saturating_add(outer_band);
    let safe_bottom = end.saturating_sub(outer_band);
    target_index < safe_top || target_index >= safe_bottom
}

fn frame_precedes(candidate: &OrderBookFrame, current: &OrderBookFrame) -> bool {
    candidate.session_generation < current.session_generation
        || (candidate.session_generation == current.session_generation
            && (candidate.selection_generation < current.selection_generation
                || (candidate.selection_generation == current.selection_generation
                    && (candidate.revision < current.revision
                        || (candidate.revision == current.revision
                            && candidate.trade_source_watermark
                                < current.trade_source_watermark)))))
}

impl Render for ReadOnlyOrderBookView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let render_started = Instant::now();
        let colors = self.theme.colors;
        let state = self.frame.as_deref().map(|frame| frame.state);
        let watermark = self
            .frame
            .as_deref()
            .map_or(0, |frame| frame.source_watermark);
        let empty_copy = empty_book_copy(self.unavailable, self.frame.is_some());
        let frame = self.frame.clone();
        let static_grid = self.static_grid;
        let working_orders = self.working_orders.clone();
        let position_marker = self.position_marker.clone();
        let ladder_scroll = self.ladder_scroll.clone();
        let columns = self.columns;
        let order_book = cx.entity();
        let hover_order_book = order_book.clone();
        let sticky_volumes = Arc::new(self.sticky_trades.volumes().clone());
        let last_traded_price = self.sticky_trades.last_traded_price();
        let size_cues = Arc::new(
            self.frame
                .as_deref()
                .zip(static_grid)
                .map(|(f, grid)| {
                    let mut map = std::collections::HashMap::new();
                    let now = render_started;
                    for row in &f.rows {
                        if let Some(b) = row.bid.as_ref()
                            && let Some(p) = floor_price_to_tick(b.price, grid.tick)
                            && let Some(cue) =
                                self.size_cues.active_cue(BookColumnSide::Bid, p, now)
                        {
                            map.insert((BookColumnSide::Bid, p), cue);
                        }
                        if let Some(a) = row.ask.as_ref()
                            && let Some(p) = ceil_price_to_tick(a.price, grid.tick)
                            && let Some(cue) =
                                self.size_cues.active_cue(BookColumnSide::Ask, p, now)
                        {
                            map.insert((BookColumnSide::Ask, p), cue);
                        }
                    }
                    if f.rows.is_empty() {
                        if let Some(b) = f.best_bid.as_ref()
                            && let Some(p) = floor_price_to_tick(b.price, grid.tick)
                            && let Some(cue) =
                                self.size_cues.active_cue(BookColumnSide::Bid, p, now)
                        {
                            map.insert((BookColumnSide::Bid, p), cue);
                        }
                        if let Some(a) = f.best_ask.as_ref()
                            && let Some(p) = ceil_price_to_tick(a.price, grid.tick)
                            && let Some(cue) =
                                self.size_cues.active_cue(BookColumnSide::Ask, p, now)
                        {
                            map.insert((BookColumnSide::Ask, p), cue);
                        }
                    }
                    map
                })
                .unwrap_or_default(),
        );
        let visible_range = Arc::clone(&self.visible_range);
        let smoothed_depth_max = Arc::clone(&self.smoothed_depth_max);
        let smoothed_trade_max = Arc::clone(&self.smoothed_trade_max);

        let content = div()
            .id("read_only_order_book")
            .flex()
            .flex_col()
            .size_full()
            .overflow_hidden()
            .bg(gpui_color(colors.surface_primary))
            .font_family(platform_font_family())
            .font_weight(platform_font_weight(TypographyRole::Normal))
            .text_color(gpui_color(colors.text_default))
            .on_hover(move |hovered, _, cx| {
                hover_order_book.update(cx, |order_book, _| order_book.set_hovered(*hovered));
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .overflow_hidden()
                    .child(render_header(
                        columns,
                        frame.as_deref(),
                        static_grid.map(|g| g.tick),
                        !sticky_volumes.is_empty(),
                        &order_book,
                        &self.theme,
                    ))
                    .children(connection_status_banner(
                        self.connection_state,
                        self.frame.is_some(),
                        self.unavailable,
                        &self.theme,
                    ))
                    .children(
                        (self.connection_state == OrderBookConnectionState::Online)
                            .then(|| {
                                state.and_then(|state| {
                                    if frame.as_deref().is_some_and(|frame| {
                                        frame.top_of_book_only
                                            && frame.state == OrderBookState::Ready
                                    }) {
                                        None
                                    } else {
                                        status_banner(state, watermark, &self.theme)
                                    }
                                })
                            })
                            .flatten(),
                    )
                    .children(
                        (self.connection_state == OrderBookConnectionState::Online
                            && columns.is_visible(OrderBookColumn::Queue))
                        .then(|| order_queue_banner(frame.as_deref(), &self.theme))
                        .flatten(),
                    )
                    .child(render_ladder(
                        frame.clone(),
                        static_grid,
                        empty_copy,
                        columns,
                        &ladder_scroll,
                        visible_range,
                        smoothed_depth_max,
                        smoothed_trade_max,
                        sticky_volumes,
                        last_traded_price,
                        size_cues,
                        LadderInteraction {
                            theme: &self.theme,
                            order_book: &order_book,
                            working_orders: &working_orders,
                            position_marker: position_marker.as_ref(),
                            highlights: self.highlights,
                            volume_peak: self.volume_peak,
                        },
                    ))
                    .children(
                        frame
                            .as_deref()
                            .and_then(|frame| render_depth_footer(frame, &self.theme)),
                    ),
            );
        self.render_metrics
            .record(render_started.elapsed().as_nanos());
        content
    }
}

fn connection_status_banner(
    state: OrderBookConnectionState,
    has_frame: bool,
    unavailable: bool,
    theme: &AerisTheme,
) -> Option<impl IntoElement + use<>> {
    let label = match state {
        OrderBookConnectionState::Online => return None,
        OrderBookConnectionState::Offline => tr!(chart_ui::BOOK_OFFLINE),
        // Discovering/authenticating and the first provider snapshot all flow
        // through Recovering at the desktop boundary. Until a concrete book
        // has actually been presented, that is ordinary loading rather than
        // a reconnect/failure and the ladder's neutral loading copy is enough.
        OrderBookConnectionState::Recovering if !has_frame && !unavailable => return None,
        OrderBookConnectionState::Recovering => tr!(chart_ui::BOOK_RECONNECTING),
    };
    Some(banner_row(label.to_owned(), BannerTone::Failure, theme))
}

fn feed_depth_badge_label(frame: &OrderBookFrame) -> &'static str {
    if frame.top_of_book_only || frame.rows.is_empty() {
        "L1"
    } else if frame
        .order_queues
        .as_ref()
        .is_some_and(|queues| queues.state == OrderQueueState::Ready)
    {
        "L3"
    } else {
        "L2"
    }
}

fn render_header(
    columns: OrderBookColumnVisibility,
    frame: Option<&OrderBookFrame>,
    effective_tick: Option<i64>,
    has_sticky_trades: bool,
    order_book: &Entity<ReadOnlyOrderBookView>,
    theme: &AerisTheme,
) -> impl IntoElement + use<> {
    let colors = theme.colors;
    let l1_bar = frame.map(|frame| {
        let badge = feed_depth_badge_label(frame);
        let best_bid = display_best_bid(frame);
        let best_ask = display_best_ask(frame);
        let spread_text = best_bid.zip(best_ask).and_then(|(bid, ask)| {
            ask.price
                .checked_sub(bid.price)
                .filter(|delta| *delta >= 0)
                .map(|delta| grouped_fixed_point_text(delta, frame.price_scale))
        });
        let tick_label =
            effective_tick.map(|tick| fixed_tick_price_text(tick, frame.price_scale, tick));
        let cycle_step = order_book.clone();
        let reset_trades = order_book.clone();
        div()
            .id("order_book_l1_summary_bar")
            .h(px(L1_SUMMARY_BAR_HEIGHT))
            .flex_none()
            .flex()
            .items_center()
            .justify_between()
            .gap_1()
            .px_2()
            .border_b(px(theme.dimensions.border_width))
            .border_color(gpui_color(colors.border_primary))
            .bg(gpui_color(colors.surface_secondary))
            .font_family(platform_numeric_font_family())
            .font_features(platform_tabular_numerals())
            .text_size(px(HEADER_TEXT_SIZE))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .min_w_0()
                    .overflow_hidden()
                    .child(
                        div()
                            .flex_none()
                            .px(px(4.0))
                            .py(px(1.0))
                            .rounded(px(f32::from(RadiusToken::Sm.logical_pixels())))
                            .border(px(theme.dimensions.border_width))
                            .border_color(gpui_color(colors.border_secondary))
                            .bg(gpui_color(colors.surface_primary))
                            .font_weight(platform_font_weight(TypographyRole::Emphasis))
                            .text_color(gpui_color(colors.text_secondary))
                            .child(badge),
                    )
                    .children(best_bid.map(|bid| {
                        div()
                            .flex_none()
                            .font_weight(platform_font_weight(TypographyRole::Emphasis))
                            .text_color(gpui_color(colors.text_positive))
                            .child(bid.price_text.clone())
                    }))
                    .children(spread_text.map(|spread| {
                        div()
                            .flex_none()
                            .px(px(5.0))
                            .rounded(px(f32::from(RadiusToken::Full.logical_pixels())))
                            .bg(gpui_color(colors.surface_primary))
                            .text_color(gpui_color(colors.text_secondary))
                            .child(spread)
                    }))
                    .children(best_ask.map(|ask| {
                        div()
                            .flex_none()
                            .font_weight(platform_font_weight(TypographyRole::Emphasis))
                            .text_color(gpui_color(colors.text_negative))
                            .child(ask.price_text.clone())
                    })),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_1()
                    .children(tick_label.map(|step| {
                        div()
                            .id("order_book_tick_step_selector")
                            .px(px(5.0))
                            .py(px(1.0))
                            .rounded(px(f32::from(RadiusToken::Sm.logical_pixels())))
                            .border(px(theme.dimensions.border_width))
                            .border_color(gpui_color(colors.border_secondary))
                            .bg(gpui_color(colors.surface_primary))
                            .text_color(gpui_color(colors.text_default))
                            .cursor_pointer()
                            .hover(move |el| el.bg(gpui_color(colors.hover_bg)))
                            .on_click(move |_, _, cx| {
                                cycle_step.update(cx, ReadOnlyOrderBookView::cycle_tick_grouping);
                                cx.stop_propagation();
                            })
                            .child(step)
                    }))
                    .children(has_sticky_trades.then(|| {
                        div()
                            .id("order_book_reset_trades")
                            .px(px(5.0))
                            .py(px(1.0))
                            .rounded(px(f32::from(RadiusToken::Sm.logical_pixels())))
                            .border(px(theme.dimensions.border_width))
                            .border_color(gpui_color(colors.border_secondary))
                            .bg(gpui_color(colors.surface_primary))
                            .text_color(gpui_color(colors.text_secondary))
                            .cursor_pointer()
                            .hover(move |el| el.bg(gpui_color(colors.hover_bg)))
                            .on_click(move |_, _, cx| {
                                reset_trades.update(cx, ReadOnlyOrderBookView::reset_sticky_trades);
                                cx.stop_propagation();
                            })
                            .child("CLR")
                    })),
            )
    });

    let labels = div()
        .relative()
        .h(px(HEADER_HEIGHT))
        .flex_none()
        .flex()
        .items_center()
        .children(
            OrderBookColumn::ALL
                .into_iter()
                .filter(|column| columns.is_visible(*column))
                .map(|column| {
                    header_cell(
                        columns.width(column),
                        column.label().to_uppercase(),
                        column_alignment(column),
                        column == OrderBookColumn::Price,
                        theme,
                    )
                }),
        )
        .children(column_rails(columns, theme));
    div()
        .flex_none()
        .flex()
        .flex_col()
        .border_b(px(theme.dimensions.border_width))
        .border_color(gpui_color(colors.border_primary))
        .text_size(px(HEADER_TEXT_SIZE))
        .font_weight(platform_font_weight(TypographyRole::Emphasis))
        .text_color(gpui_color(colors.text_secondary))
        .bg(gpui_color(colors.surface_primary))
        .children(l1_bar)
        .child(labels)
}

fn render_depth_footer(
    frame: &OrderBookFrame,
    theme: &AerisTheme,
) -> Option<impl IntoElement + use<>> {
    let totals = depth_totals(frame)?;
    let colors = theme.colors;
    Some(
        div()
            .id("order_book_depth_footer")
            .h(px(FOOTER_HEIGHT))
            .flex_none()
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            .border_t(px(theme.dimensions.border_width))
            .border_color(gpui_color(colors.border_primary))
            .bg(gpui_color(colors.surface_primary))
            .font_family(platform_numeric_font_family())
            .font_features(platform_tabular_numerals())
            .text_size(px(HEADER_TEXT_SIZE))
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(
                        div()
                            .font_weight(platform_font_weight(TypographyRole::Emphasis))
                            .text_color(gpui_color(colors.text_positive))
                            .child(format!("{}%", totals.bid_pct)),
                    )
                    .child(
                        div()
                            .text_color(gpui_color(colors.text_secondary))
                            .child(totals.bid_total_text),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(24.0))
                    .h(px(6.0))
                    .flex()
                    .items_center()
                    .gap(px(2.0))
                    .overflow_hidden()
                    .rounded(px(f32::from(RadiusToken::Full.logical_pixels())))
                    .bg(gpui_color(colors.disabled_bg))
                    .children((totals.bid_ratio > 0.0).then(|| {
                        div()
                            .h_full()
                            .w(relative(totals.bid_ratio))
                            .rounded_l(px(f32::from(RadiusToken::Full.logical_pixels())))
                            .bg(gpui_color(colors.positive))
                    }))
                    .children((totals.ask_ratio > 0.0).then(|| {
                        div()
                            .h_full()
                            .w(relative(totals.ask_ratio))
                            .rounded_r(px(f32::from(RadiusToken::Full.logical_pixels())))
                            .bg(gpui_color(theme.book_ask()))
                    })),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(
                        div()
                            .text_color(gpui_color(colors.text_secondary))
                            .child(totals.ask_total_text),
                    )
                    .child(
                        div()
                            .font_weight(platform_font_weight(TypographyRole::Emphasis))
                            .text_color(gpui_color(colors.text_negative))
                            .child(format!("{}%", totals.ask_pct)),
                    ),
            ),
    )
}

/// Empty-panel copy: loading until the first frame, and the unavailable
/// verdict only after a concrete failure marked the book dead. An empty
/// book with no failure behind it is still loading, never an error.
fn empty_book_copy(unavailable: bool, has_frame: bool) -> &'static str {
    if unavailable {
        tr!(chart_ui::BOOK_UNAVAILABLE)
    } else if has_frame {
        tr!(chart_ui::BOOK_WAITING_SNAPSHOT)
    } else {
        tr!(chart_ui::BOOK_LOADING)
    }
}

#[allow(clippy::too_many_arguments)]
fn render_ladder(
    frame: Option<Arc<OrderBookFrame>>,
    static_grid: Option<PriceGridLayout>,
    empty_copy: &'static str,
    columns: OrderBookColumnVisibility,
    ladder_scroll: &UniformListScrollHandle,
    visible_range: Arc<Cell<Option<(usize, usize)>>>,
    smoothed_depth_max: Arc<Cell<f64>>,
    smoothed_trade_max: Arc<Cell<f64>>,
    sticky_volumes: Arc<std::collections::BTreeMap<i64, AggressorTradeVolumes>>,
    last_traded_price: Option<i64>,
    size_cues: Arc<std::collections::HashMap<(BookColumnSide, i64), (SizeChangeDirection, f32)>>,
    interaction: LadderInteraction<'_>,
) -> impl IntoElement + use<> {
    let theme = interaction.theme;
    let body = div()
        .id("read_only_order_book_rows")
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .overflow_hidden();
    let Some(frame) = frame else {
        return body.child(
            div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_sm()
                .text_color(gpui_color(theme.colors.text_secondary))
                .child(empty_copy),
        );
    };
    if frame.rows.is_empty() && static_grid.is_none() {
        return body.child(
            div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_sm()
                .text_color(gpui_color(theme.colors.text_secondary))
                .child(empty_copy),
        );
    }
    let list = render_virtualized_ladder_list(
        &frame,
        static_grid,
        columns,
        ladder_scroll,
        visible_range,
        smoothed_depth_max,
        smoothed_trade_max,
        sticky_volumes,
        last_traded_price,
        size_cues,
        interaction,
    );

    body.child(div().relative().size_full().overflow_hidden().child(list))
}

#[allow(clippy::too_many_arguments)]
fn render_virtualized_ladder_list(
    frame: &Arc<OrderBookFrame>,
    static_grid: Option<PriceGridLayout>,
    columns: OrderBookColumnVisibility,
    ladder_scroll: &UniformListScrollHandle,
    visible_range: Arc<Cell<Option<(usize, usize)>>>,
    smoothed_depth_max: Arc<Cell<f64>>,
    smoothed_trade_max: Arc<Cell<f64>>,
    sticky_volumes: Arc<std::collections::BTreeMap<i64, AggressorTradeVolumes>>,
    last_traded_price: Option<i64>,
    size_cues: Arc<std::collections::HashMap<(BookColumnSide, i64), (SizeChangeDirection, f32)>>,
    interaction: LadderInteraction<'_>,
) -> AnyElement {
    let list_frame = Arc::clone(frame);
    let list_theme = *interaction.theme;
    let list_order_book = interaction.order_book.clone();
    let scroll_order_book = interaction.order_book.clone();
    let fallback_scroll_order_book = interaction.order_book.clone();
    let list_working_orders = interaction.working_orders.to_vec();
    let list_position_marker = interaction.position_marker.cloned();
    let highlights = interaction.highlights;
    let volume_peak = interaction.volume_peak;
    if let Some(grid) = static_grid {
        let best_bid_bucket =
            display_best_bid(frame.as_ref()).and_then(|l| floor_price_to_tick(l.price, grid.tick));
        let best_ask_bucket =
            display_best_ask(frame.as_ref()).and_then(|l| ceil_price_to_tick(l.price, grid.tick));
        let last_trade_bucket = last_traded_price.and_then(|p| floor_price_to_tick(p, grid.tick));
        return uniform_list(
            "read_only_order_book_ladder",
            grid.item_count(),
            move |range, _, _| {
                visible_range.set(Some((range.start, range.end)));
                let levels = GroupedBookLevels::new(list_frame.as_ref(), grid.tick);
                let sample_depth = price_grid_visible_p90_quantity(&levels, grid, range.clone());
                let next_depth = smooth_reference_max(smoothed_depth_max.get(), sample_depth);
                smoothed_depth_max.set(next_depth);
                let maximum_quantity = (next_depth.round() as i64).max(sample_depth.min(1));

                let sample_trade = price_grid_visible_p90_trade_quantity(
                    sticky_volumes.as_ref(),
                    grid,
                    range.clone(),
                );
                let next_trade = smooth_reference_max(smoothed_trade_max.get(), sample_trade);
                smoothed_trade_max.set(next_trade);
                let maximum_trade_quantity = (next_trade.round() as i64).max(sample_trade.min(1));

                range
                    .filter_map(|index| {
                        let price = grid.price_at(index)?;
                        let side = row_side_for_price(list_frame.as_ref(), price, grid.tick);
                        let bid_level =
                            levels.level(list_frame.as_ref(), BookColumnSide::Bid, price);
                        let ask_level =
                            levels.level(list_frame.as_ref(), BookColumnSide::Ask, price);
                        let sticky_vol = grouped_trade_volumes_at_price(
                            sticky_volumes.as_ref(),
                            price,
                            grid.tick,
                        );
                        let profile_vol = grouped_trade_volumes_at_price(
                            &list_frame.traded_volumes,
                            price,
                            grid.tick,
                        );
                        let is_best_bid = best_bid_bucket == Some(price);
                        let is_best_ask = best_ask_bucket == Some(price);
                        let is_last_traded = last_trade_bucket == Some(price);
                        let bid_cue = size_cues.get(&(BookColumnSide::Bid, price)).copied();
                        let ask_cue = size_cues.get(&(BookColumnSide::Ask, price)).copied();
                        Some(render_static_price_row(
                            list_frame.as_ref(),
                            price,
                            grid.tick,
                            side,
                            bid_level.as_ref(),
                            ask_level.as_ref(),
                            bid_cue,
                            ask_cue,
                            is_best_bid,
                            is_best_ask,
                            is_last_traded,
                            columns,
                            maximum_quantity,
                            maximum_trade_quantity,
                            sticky_vol,
                            profile_vol,
                            LadderInteraction {
                                theme: &list_theme,
                                order_book: &list_order_book,
                                working_orders: &list_working_orders,
                                position_marker: list_position_marker.as_ref(),
                                highlights,
                                volume_peak,
                            },
                        ))
                    })
                    .collect::<Vec<_>>()
            },
        )
        .track_scroll(ladder_scroll)
        .on_scroll(move |event, window, cx| {
            if event.delta.pixel_delta(window.line_height()).y != px(0.0) {
                scroll_order_book.update(cx, |order_book, _| order_book.pause_auto_center());
            }
        })
        .size_full()
        .into_any_element();
    }

    let layout = ladder_layout(frame.as_ref());
    uniform_list(
        "read_only_order_book_ladder",
        layout.item_count(),
        move |range, _, _| {
            visible_range.set(Some((range.start, range.end)));
            let sample_depth =
                ladder_visible_p90_quantity(list_frame.as_ref(), layout, range.clone());
            let next_depth = smooth_reference_max(smoothed_depth_max.get(), sample_depth);
            smoothed_depth_max.set(next_depth);
            let maximum_quantity = (next_depth.round() as i64).max(sample_depth.min(1));

            let sample_trade = ladder_visible_p90_trade_quantity(
                list_frame.as_ref(),
                sticky_volumes.as_ref(),
                layout,
                range.clone(),
            );
            let next_trade = smooth_reference_max(smoothed_trade_max.get(), sample_trade);
            smoothed_trade_max.set(next_trade);
            let maximum_trade_quantity = (next_trade.round() as i64).max(sample_trade.min(1));

            range
                .filter_map(|index| {
                    render_ladder_item(
                        list_frame.as_ref(),
                        sticky_volumes.as_ref(),
                        last_traded_price,
                        layout,
                        index,
                        columns,
                        maximum_quantity,
                        maximum_trade_quantity,
                        LadderInteraction {
                            theme: &list_theme,
                            order_book: &list_order_book,
                            working_orders: &list_working_orders,
                            position_marker: list_position_marker.as_ref(),
                            highlights,
                            volume_peak,
                        },
                    )
                })
                .collect::<Vec<_>>()
        },
    )
    .track_scroll(ladder_scroll)
    .on_scroll(move |event, window, cx| {
        if event.delta.pixel_delta(window.line_height()).y != px(0.0) {
            fallback_scroll_order_book.update(cx, |order_book, _| order_book.pause_auto_center());
        }
    })
    .size_full()
    .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_static_price_row(
    frame: &OrderBookFrame,
    price: i64,
    tick: i64,
    side: BookColumnSide,
    bid_level: Option<&OrderBookColumnLevel>,
    ask_level: Option<&OrderBookColumnLevel>,
    bid_cue: Option<(SizeChangeDirection, f32)>,
    ask_cue: Option<(SizeChangeDirection, f32)>,
    is_best_bid: bool,
    is_best_ask: bool,
    is_last_traded: bool,
    columns: OrderBookColumnVisibility,
    maximum_quantity: i64,
    maximum_trade_quantity: i64,
    sticky_volumes: AggressorTradeVolumes,
    profile_volumes: AggressorTradeVolumes,
    interaction: LadderInteraction<'_>,
) -> AnyElement {
    let theme = interaction.theme;
    let colors = theme.colors;
    let appearance = order_book_side_appearance(theme, side);
    let click_side = order_book_level_side(side);
    let order_book = interaction.order_book.clone();
    let drop_order_book = interaction.order_book.clone();
    let working_order =
        grouped_working_order_at(interaction.working_orders, click_side, price, tick);
    let drag = working_order
        .as_ref()
        .map(|order| working_order_drag(order, price, frame.price_scale, theme));
    let position_marker = interaction.position_marker.filter(|marker| {
        let mapped = match marker.side {
            OrderBookLevelSide::Bid => floor_price_to_tick(marker.price, tick),
            OrderBookLevelSide::Ask => ceil_price_to_tick(marker.price, tick),
        };
        mapped == Some(price) && marker.side == click_side
    });
    let active_level = match side {
        BookColumnSide::Bid => bid_level,
        BookColumnSide::Ask => ask_level,
    };
    let price_text = fixed_tick_price_text(price, frame.price_scale, tick);
    let traded_sticky = TradedRow {
        price,
        volumes: sticky_volumes,
        quantity_scale: frame.quantity_scale,
        maximum_trade_quantity,
        highlights: interaction.highlights,
        volume_peak: interaction.volume_peak,
        theme,
    };
    let traded_profile = TradedRow {
        price,
        volumes: profile_volumes,
        quantity_scale: frame.quantity_scale,
        maximum_trade_quantity,
        highlights: interaction.highlights,
        volume_peak: interaction.volume_peak,
        theme,
    };
    let is_inside_market = is_best_bid || is_best_ask;
    let queue = order_queue_at(frame, side, price);

    div()
        .id(("order_book_static_row", signed_price_element_id(price)))
        .w_full()
        .h(px(ROW_HEIGHT))
        .flex_none()
        .flex()
        .items_center()
        .relative()
        .overflow_hidden()
        .cursor_pointer()
        .border_b(px(theme.dimensions.border_width))
        .border_color(gpui_color(colors.border_primary))
        .font_family(platform_numeric_font_family())
        .font_weight(platform_font_weight(TypographyRole::Normal))
        .font_features(platform_tabular_numerals())
        .text_size(px(TEXT_SIZE))
        .hover(move |row| row.bg(gpui_color(colors.hover_bg)))
        .on_click(move |_, _, cx| {
            order_book.update(cx, |_, order_book_cx| {
                order_book_cx.emit(OrderBookLevelClick {
                    price,
                    side: click_side,
                });
            });
        })
        .on_drop(move |drag: &OrderBookLevelDrag, _, cx| {
            drop_order_book.update(cx, |_, order_book_cx| {
                order_book_cx.emit(OrderBookLevelDrop {
                    source_price: drag.price,
                    source_side: drag.side,
                    target_price: price,
                    target_side: click_side,
                });
            });
        })
        .when_some(drag, |row, drag| {
            row.on_drag(drag, |drag, _, _, cx| cx.new(|_| drag.clone()))
        })
        .children(
            OrderBookColumn::ALL
                .into_iter()
                .filter(|column| columns.is_visible(*column))
                .map(|column| {
                    let width = columns.width(column);
                    match column {
                        OrderBookColumn::ProfitLoss => pnl_cell(
                            width,
                            interaction.position_marker,
                            price,
                            frame.price_scale,
                            theme,
                        )
                        .into_any_element(),
                        OrderBookColumn::Bid => resting_quantity_cell_direct(
                            width,
                            bid_level,
                            BookColumnSide::Bid,
                            frame.quantity_scale,
                            maximum_quantity,
                            interaction.highlights,
                            is_best_bid,
                            bid_cue,
                            theme,
                        ),
                        OrderBookColumn::SellTrades => sell_trades_cell(width, traded_sticky),
                        OrderBookColumn::Price => price_spine_cell(
                            width,
                            price_text.clone(),
                            appearance.text,
                            is_best_bid,
                            is_best_ask,
                            is_last_traded,
                            working_order.as_ref(),
                            position_marker,
                            theme,
                        )
                        .into_any_element(),
                        OrderBookColumn::BuyTrades => buy_trades_cell(width, traded_sticky),
                        OrderBookColumn::Ask => resting_quantity_cell_direct(
                            width,
                            ask_level,
                            BookColumnSide::Ask,
                            frame.quantity_scale,
                            maximum_quantity,
                            interaction.highlights,
                            is_best_ask,
                            ask_cue,
                            theme,
                        ),
                        OrderBookColumn::Delta => delta_cell(width, traded_profile),
                        OrderBookColumn::Volume => volume_cell(width, traded_profile),
                        OrderBookColumn::Orders => working_order_cell(
                            width,
                            working_order.as_ref(),
                            position_marker,
                            active_level.and_then(|l| l.order_count),
                            theme,
                        )
                        .into_any_element(),
                        OrderBookColumn::Queue => queue_cell(
                            width,
                            queue,
                            frame.quantity_scale,
                            if is_inside_market {
                                colors.text_primary
                            } else {
                                appearance.text
                            },
                        )
                        .into_any_element(),
                    }
                }),
        )
        .children(column_rails(columns, theme))
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_ladder_item(
    frame: &OrderBookFrame,
    sticky_volumes: &std::collections::BTreeMap<i64, AggressorTradeVolumes>,
    last_traded_price: Option<i64>,
    layout: LadderLayout,
    index: usize,
    columns: OrderBookColumnVisibility,
    maximum_quantity: i64,
    maximum_trade_quantity: i64,
    interaction: LadderInteraction<'_>,
) -> Option<AnyElement> {
    match ladder_item_index(layout, index)? {
        LadderItemIndex::Ask(row_index) => frame.rows.get(row_index)?.ask.as_ref().map(|level| {
            render_level_row(
                frame,
                level,
                BookColumnSide::Ask,
                columns,
                interaction,
                sticky_volumes
                    .get(&level.price)
                    .copied()
                    .unwrap_or_default(),
                last_traded_price == Some(level.price),
                RowRenderStats::raw(maximum_quantity, maximum_trade_quantity),
            )
            .into_any_element()
        }),
        LadderItemIndex::Bid(row_index) => frame.rows.get(row_index)?.bid.as_ref().map(|level| {
            render_level_row(
                frame,
                level,
                BookColumnSide::Bid,
                columns,
                interaction,
                sticky_volumes
                    .get(&level.price)
                    .copied()
                    .unwrap_or_default(),
                last_traded_price == Some(level.price),
                RowRenderStats::raw(maximum_quantity, maximum_trade_quantity),
            )
            .into_any_element()
        }),
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) enum BookColumnSide {
    Bid,
    Ask,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct OrderBookSideAppearance {
    /// The bar's flat fill: the side color at 0.8 opacity.
    fill: ThemeColor,
    /// The bar's 1px edge: the side color at full opacity.
    edge: ThemeColor,
    edge_width: f32,
    text: ThemeColor,
}

/// A side's bar is its bid or ask color: flat fill at 0.8 opacity inside a full-opacity 1px
/// edge. Every number on a bar is `--text-primary`.
fn order_book_side_appearance(theme: &AerisTheme, side: BookColumnSide) -> OrderBookSideAppearance {
    let bar = match side {
        BookColumnSide::Bid => theme.book_bid(),
        BookColumnSide::Ask => theme.book_ask(),
    };
    OrderBookSideAppearance {
        fill: bar.with_alpha(BAR_FILL_OPACITY),
        edge: bar,
        edge_width: theme.dimensions.border_width,
        text: theme.colors.text_primary,
    }
}

/// The depth bar fill opacity of the platform order book style.
const BAR_FILL_OPACITY: f32 = 0.8;

const fn order_book_level_side(side: BookColumnSide) -> OrderBookLevelSide {
    match side {
        BookColumnSide::Bid => OrderBookLevelSide::Bid,
        BookColumnSide::Ask => OrderBookLevelSide::Ask,
    }
}

#[derive(Clone, Copy)]
struct LadderInteraction<'a> {
    theme: &'a AerisTheme,
    order_book: &'a Entity<ReadOnlyOrderBookView>,
    working_orders: &'a [OrderBookWorkingOrder],
    position_marker: Option<&'a OrderBookPositionMarker>,
    highlights: OrderBookHighlights,
    volume_peak: Option<VolumeProfilePeak>,
}

#[derive(Clone)]
struct OrderBookLevelDrag {
    price: i64,
    side: OrderBookLevelSide,
    order_side: OrderSide,
    label: String,
    theme: AerisTheme,
}

impl Render for OrderBookLevelDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let colors = self.theme.colors;
        // Buy reads as the bid color and sell as the ask color, whichever row it rests on.
        let color = match self.order_side {
            OrderSide::Buy => colors.text_positive,
            OrderSide::Sell => colors.text_negative,
        };
        div()
            .h(px(ROW_HEIGHT + 4.0))
            .px_2()
            .flex()
            .items_center()
            .rounded(px(f32::from(RadiusToken::Sm.logical_pixels())))
            .border(px(self.theme.dimensions.border_width))
            .border_color(gpui_color(color))
            .bg(gpui_color(colors.surface_secondary))
            .font_family(platform_numeric_font_family())
            .font_weight(platform_font_weight(TypographyRole::Emphasis))
            .font_features(platform_tabular_numerals())
            .text_size(px(TEXT_SIZE))
            .text_color(gpui_color(color))
            .child(self.label.clone())
    }
}

#[derive(Clone, Copy)]
enum CellAlignment {
    Left,
    Center,
    Right,
}

/// One row's aggressor volumes with what the traded-volume columns need to draw them.
#[derive(Clone, Copy)]
struct TradedRow<'a> {
    price: i64,
    volumes: AggressorTradeVolumes,
    quantity_scale: u8,
    maximum_trade_quantity: i64,
    highlights: OrderBookHighlights,
    volume_peak: Option<VolumeProfilePeak>,
    theme: &'a AerisTheme,
}

#[derive(Clone)]
struct LevelCellContext<'a> {
    columns: OrderBookColumnVisibility,
    price_color: ThemeColor,
    theme: &'a AerisTheme,
    maximum_quantity: i64,
    traded: TradedRow<'a>,
    profile_traded: TradedRow<'a>,
    quantity_scale: u8,
    price_scale: u8,
    working_order: Option<&'a OrderBookWorkingOrder>,
    position_marker: Option<&'a OrderBookPositionMarker>,
    pnl_position: Option<&'a OrderBookPositionMarker>,
    queue: Option<&'a OrderQueueLevel>,
    is_best_bid: bool,
    is_best_ask: bool,
    is_last_traded: bool,
}

#[derive(Clone, Copy)]
struct RowRenderStats {
    maximum_quantity: i64,
    maximum_trade_quantity: i64,
}

impl RowRenderStats {
    const fn raw(maximum_quantity: i64, maximum_trade_quantity: i64) -> Self {
        Self {
            maximum_quantity,
            maximum_trade_quantity,
        }
    }
}

fn is_inside_market_level(frame: &OrderBookFrame, side: BookColumnSide, price: i64) -> bool {
    match side {
        BookColumnSide::Bid => display_best_bid(frame).is_some_and(|best| best.price == price),
        BookColumnSide::Ask => display_best_ask(frame).is_some_and(|best| best.price == price),
    }
}

#[allow(clippy::too_many_arguments)]
fn render_level_row(
    frame: &OrderBookFrame,
    level: &OrderBookColumnLevel,
    side: BookColumnSide,
    columns: OrderBookColumnVisibility,
    interaction: LadderInteraction<'_>,
    sticky_volumes: AggressorTradeVolumes,
    is_last_traded: bool,
    stats: RowRenderStats,
) -> impl IntoElement + use<> {
    let theme = interaction.theme;
    let colors = theme.colors;
    let appearance = order_book_side_appearance(theme, side);
    let row_id = match side {
        BookColumnSide::Bid => "order_book_bid_row",
        BookColumnSide::Ask => "order_book_ask_row",
    };
    let click_side = order_book_level_side(side);
    let click_price = level.price;
    let order_book = interaction.order_book.clone();
    let drop_order_book = interaction.order_book.clone();
    let profile_volumes = frame
        .traded_volumes
        .get(&level.price)
        .copied()
        .unwrap_or_default();
    let working_order = interaction
        .working_orders
        .iter()
        .find(|order| order.price == level.price && order.side == order_book_level_side(side));
    let drag = working_order
        .map(|order| working_order_drag(order, level.price, frame.price_scale, interaction.theme));
    let is_inside_market = is_inside_market_level(frame, side, level.price);
    let is_best_bid = side == BookColumnSide::Bid && is_inside_market;
    let is_best_ask = side == BookColumnSide::Ask && is_inside_market;
    let context = LevelCellContext {
        columns,
        price_color: appearance.text,
        theme,
        maximum_quantity: stats.maximum_quantity,
        traded: TradedRow {
            price: level.price,
            volumes: sticky_volumes,
            quantity_scale: frame.quantity_scale,
            maximum_trade_quantity: stats.maximum_trade_quantity,
            highlights: interaction.highlights,
            volume_peak: interaction.volume_peak,
            theme,
        },
        profile_traded: TradedRow {
            price: level.price,
            volumes: profile_volumes,
            quantity_scale: frame.quantity_scale,
            maximum_trade_quantity: stats.maximum_trade_quantity,
            highlights: interaction.highlights,
            volume_peak: interaction.volume_peak,
            theme,
        },
        quantity_scale: frame.quantity_scale,
        price_scale: frame.price_scale,
        working_order,
        position_marker: interaction.position_marker.filter(|marker| {
            marker.price == level.price && marker.side == order_book_level_side(side)
        }),
        pnl_position: interaction.position_marker,
        queue: order_queue_at(frame, side, level.price),
        is_best_bid,
        is_best_ask,
        is_last_traded,
    };
    div()
        .id((row_id, signed_price_element_id(level.price)))
        .w_full()
        .h(px(ROW_HEIGHT))
        .flex_none()
        .flex()
        .items_center()
        .relative()
        .overflow_hidden()
        .cursor_pointer()
        .border_b(px(theme.dimensions.border_width))
        .border_color(gpui_color(colors.border_primary))
        .font_family(platform_numeric_font_family())
        .font_weight(platform_font_weight(TypographyRole::Normal))
        .font_features(platform_tabular_numerals())
        .text_size(px(TEXT_SIZE))
        .hover(move |row| row.bg(gpui_color(colors.hover_bg)))
        .on_click(move |_, _, cx| {
            order_book.update(cx, |_, order_book_cx| {
                order_book_cx.emit(OrderBookLevelClick {
                    price: click_price,
                    side: click_side,
                });
            });
        })
        .on_drop(move |drag: &OrderBookLevelDrag, _, cx| {
            drop_order_book.update(cx, |_, order_book_cx| {
                order_book_cx.emit(OrderBookLevelDrop {
                    source_price: drag.price,
                    source_side: drag.side,
                    target_price: click_price,
                    target_side: click_side,
                });
            });
        })
        .when_some(drag, |row, drag| {
            row.on_drag(drag, |drag, _, _, cx| cx.new(|_| drag.clone()))
        })
        .children(
            OrderBookColumn::ALL
                .into_iter()
                .filter(|column| columns.is_visible(*column))
                .map(|column| render_level_cell(column, level, side, &context)),
        )
        .children(column_rails(columns, theme))
}

fn working_order_drag(
    order: &OrderBookWorkingOrder,
    price: i64,
    price_scale: u8,
    theme: &AerisTheme,
) -> OrderBookLevelDrag {
    let side = match order.order_side {
        OrderSide::Buy => tr!(chart_ui::BOOK_DRAG_BUY),
        OrderSide::Sell => tr!(chart_ui::BOOK_DRAG_SELL),
    };
    OrderBookLevelDrag {
        price,
        side: order.side,
        order_side: order.order_side,
        label: format!(
            "{side} {} @ {}",
            compact_quantity_text(order.quantity, order.quantity_scale),
            grouped_fixed_point_text(price, price_scale),
        ),
        theme: *theme,
    }
}

const fn signed_price_element_id(price: i64) -> u64 {
    u64::from_ne_bytes(price.to_ne_bytes())
}

fn render_level_cell(
    column: OrderBookColumn,
    level: &OrderBookColumnLevel,
    side: BookColumnSide,
    context: &LevelCellContext<'_>,
) -> gpui::AnyElement {
    let width = context.columns.width(column);
    match column {
        OrderBookColumn::ProfitLoss => pnl_cell(
            width,
            context.pnl_position,
            level.price,
            context.price_scale,
            context.theme,
        )
        .into_any_element(),
        OrderBookColumn::Bid => resting_quantity_cell_direct(
            width,
            (side == BookColumnSide::Bid).then_some(level),
            BookColumnSide::Bid,
            context.quantity_scale,
            context.maximum_quantity,
            context.traded.highlights,
            context.is_best_bid,
            None,
            context.theme,
        ),
        OrderBookColumn::SellTrades => sell_trades_cell(width, context.traded),
        OrderBookColumn::Price => price_spine_cell(
            width,
            level.price_text.clone(),
            context.price_color,
            context.is_best_bid,
            context.is_best_ask,
            context.is_last_traded,
            context.working_order,
            context.position_marker,
            context.theme,
        )
        .into_any_element(),
        OrderBookColumn::BuyTrades => buy_trades_cell(width, context.traded),
        OrderBookColumn::Ask => resting_quantity_cell_direct(
            width,
            (side == BookColumnSide::Ask).then_some(level),
            BookColumnSide::Ask,
            context.quantity_scale,
            context.maximum_quantity,
            context.traded.highlights,
            context.is_best_ask,
            None,
            context.theme,
        ),
        OrderBookColumn::Delta => delta_cell(width, context.profile_traded),
        OrderBookColumn::Volume => volume_cell(width, context.profile_traded),
        OrderBookColumn::Orders => working_order_cell(
            width,
            context.working_order,
            context.position_marker,
            level.order_count,
            context.theme,
        )
        .into_any_element(),
        OrderBookColumn::Queue => queue_cell(
            width,
            context.queue,
            context.quantity_scale,
            context.price_color,
        )
        .into_any_element(),
    }
}

#[allow(clippy::too_many_arguments)]
fn price_spine_cell(
    width: f32,
    price_text: String,
    price_color: ThemeColor,
    is_best_bid: bool,
    is_best_ask: bool,
    is_last_traded: bool,
    working_order: Option<&OrderBookWorkingOrder>,
    position_marker: Option<&OrderBookPositionMarker>,
    theme: &AerisTheme,
) -> Div {
    let colors = theme.colors;
    let is_inside_market = is_best_bid || is_best_ask;
    let accent = if position_marker.is_some() {
        Some(colors.accent)
    } else if let Some(order) = working_order {
        Some(match order.order_side {
            OrderSide::Buy => colors.text_positive,
            OrderSide::Sell => colors.text_negative,
        })
    } else if is_last_traded {
        Some(colors.accent)
    } else if is_best_bid {
        Some(colors.text_positive)
    } else if is_best_ask {
        Some(colors.text_negative)
    } else {
        None
    };
    let bg = if position_marker.is_some() {
        colors.accent_subtle
    } else if is_last_traded {
        colors.accent.with_alpha(0.18)
    } else if is_best_bid {
        colors.positive_subtle
    } else if is_best_ask {
        colors.negative_subtle
    } else {
        colors.surface_secondary
    };
    let text_color = if position_marker.is_some() {
        colors.accent
    } else if is_last_traded {
        colors.text_primary
    } else if is_best_bid {
        colors.text_positive
    } else if is_best_ask {
        colors.text_negative
    } else {
        price_color
    };
    let mut cell = table_cell(width)
        .relative()
        .px_1()
        .justify_center()
        .text_center()
        .bg(gpui_color(bg))
        .text_color(gpui_color(text_color));
    if position_marker.is_some() || is_last_traded {
        cell = cell.font_weight(platform_font_weight(TypographyRole::Strong));
    } else if is_inside_market || working_order.is_some() {
        cell = cell.font_weight(platform_font_weight(TypographyRole::Emphasis));
    }
    cell.children(accent.map(|color| {
        div()
            .absolute()
            .top(px(BAR_INSET_Y))
            .bottom(px(BAR_INSET_Y))
            .left(px(theme.dimensions.border_width))
            .w(px(2.0))
            .bg(gpui_color(color))
    }))
    .child(div().relative().truncate().child(price_text))
}

/// The ready queue resting at `price` on `side`; a queue that is loading or
/// recovering is never shown as if it were current.
fn order_queue_at(
    frame: &OrderBookFrame,
    side: BookColumnSide,
    price: i64,
) -> Option<&OrderQueueLevel> {
    let queues = frame
        .order_queues
        .as_ref()
        .filter(|queues| queues.state == OrderQueueState::Ready)?;
    match side {
        BookColumnSide::Bid => queues.bids.get(&price),
        BookColumnSide::Ask => queues.asks.get(&price),
    }
}

fn queue_cell(
    width: f32,
    queue: Option<&OrderQueueLevel>,
    quantity_scale: u8,
    color: ThemeColor,
) -> Div {
    table_cell(width)
        .px_1()
        .text_left()
        .text_color(gpui_color(color))
        .child(
            div()
                .w_full()
                .truncate()
                .child(queue.map_or_else(String::new, |queue| queue_text(queue, quantity_scale))),
        )
}

/// Leading order quantities front first, then a count of the orders not listed.
fn queue_text(queue: &OrderQueueLevel, quantity_scale: u8) -> String {
    let mut parts = queue
        .quantities
        .iter()
        .take(MAXIMUM_QUEUE_CELL_ORDERS)
        .map(|quantity| compact_quantity_text(*quantity, quantity_scale))
        .collect::<Vec<_>>();
    let hidden = queue.order_count.saturating_sub(parts.len());
    if hidden > 0 {
        parts.push(format!("+{hidden}"));
    }
    parts.join(" ")
}

fn working_order_cell(
    width: f32,
    working_order: Option<&OrderBookWorkingOrder>,
    position_marker: Option<&OrderBookPositionMarker>,
    order_count: Option<u32>,
    theme: &AerisTheme,
) -> Div {
    table_cell(width)
        .px_1()
        .text_right()
        .text_color(gpui_color(
            if working_order.is_some() || position_marker.is_some() {
                theme.colors.accent
            } else {
                theme.colors.text_secondary
            },
        ))
        .child(working_order.map_or_else(
            || {
                position_marker.map_or_else(
                    || order_count.map_or_else(String::new, |count| count.to_string()),
                    |marker| {
                        tr!(
                            chart_ui::BOOK_POSITION,
                            quantity =
                                compact_quantity_text(marker.quantity, marker.quantity_scale)
                        )
                    },
                )
            },
            |order| {
                tr!(
                    chart_ui::BOOK_OWN_ORDER,
                    quantity = compact_quantity_text(order.quantity, order.quantity_scale)
                )
            },
        ))
}

fn pnl_at_price(
    marker: &OrderBookPositionMarker,
    price: i64,
    price_scale: u8,
) -> Option<FixedPoint> {
    let point_value = marker.point_value?;
    let signed_quantity = match marker.side {
        OrderBookLevelSide::Ask => marker.quantity,
        OrderBookLevelSide::Bid => marker.quantity.checked_neg()?,
    };
    project_unrealized_pnl(
        FixedPoint::try_new(marker.price, price_scale).ok()?,
        FixedPoint::try_new(price, price_scale).ok()?,
        FixedPoint::try_new(signed_quantity, marker.quantity_scale).ok()?,
        point_value,
        marker.currency_scale,
    )
    .ok()
}

/// Ladder P/L sits inside the order book, where the status tokens fail contrast,
/// so gains and losses borrow the book's contrast-tuned text tokens.
fn pnl_color(pnl: Option<FixedPoint>, theme: &AerisTheme) -> ThemeColor {
    pnl.map_or(theme.colors.text_secondary, |value| {
        match value.units().cmp(&0) {
            std::cmp::Ordering::Greater => theme.colors.text_positive,
            std::cmp::Ordering::Less => theme.colors.text_negative,
            std::cmp::Ordering::Equal => theme.colors.text_secondary,
        }
    })
}

fn pnl_cell(
    width: f32,
    marker: Option<&OrderBookPositionMarker>,
    price: i64,
    price_scale: u8,
    theme: &AerisTheme,
) -> Div {
    let pnl = marker.and_then(|marker| pnl_at_price(marker, price, price_scale));
    let color = pnl_color(pnl, theme);
    let label = pnl.map_or_else(String::new, |value| {
        let text = grouped_fixed_point_text(value.units(), value.scale());
        if value.units() > 0 {
            format!("+{text}")
        } else {
            text
        }
    });
    table_cell(width)
        .px_1()
        .text_right()
        .text_color(gpui_color(color))
        .child(label)
}

fn table_cell(width: f32) -> Div {
    div()
        .w(relative(width))
        .h_full()
        .flex()
        .items_center()
        .flex_none()
        .overflow_hidden()
        .whitespace_nowrap()
}

fn header_cell(
    width: f32,
    label: String,
    alignment: CellAlignment,
    is_price_spine: bool,
    theme: &AerisTheme,
) -> impl IntoElement {
    let cell = table_cell(width)
        .px_2()
        .when(is_price_spine, |cell| {
            cell.bg(gpui_color(theme.colors.surface_secondary))
        })
        .child(div().w_full().truncate().child(label));
    match alignment {
        CellAlignment::Left => cell.text_left(),
        CellAlignment::Center => cell.text_center(),
        CellAlignment::Right => cell.text_right(),
    }
}

const fn column_alignment(column: OrderBookColumn) -> CellAlignment {
    match column {
        OrderBookColumn::Ask
        | OrderBookColumn::BuyTrades
        | OrderBookColumn::Volume
        | OrderBookColumn::Queue => CellAlignment::Left,
        OrderBookColumn::Price => CellAlignment::Center,
        OrderBookColumn::ProfitLoss
        | OrderBookColumn::Bid
        | OrderBookColumn::Orders
        | OrderBookColumn::SellTrades
        | OrderBookColumn::Delta => CellAlignment::Right,
    }
}

/// An outline in the cell's own text token, with strong text, marks a highlighted
/// value without changing its fill. The outline is an overlay painted after the
/// quantity bar and text, inset on the left by one border width so the row's
/// column rail at the cell's left edge never paints over its corners.
fn highlight_cell(cell: Div, highlighted: bool, color: ThemeColor, theme: &AerisTheme) -> Div {
    if highlighted {
        let border_width = px(theme.dimensions.border_width);
        cell.font_weight(platform_font_weight(TypographyRole::Strong))
            .child(
                div()
                    .absolute()
                    .top(border_width)
                    .bottom(border_width)
                    .left(border_width)
                    .right(border_width)
                    .border(border_width)
                    .border_color(gpui_color(color)),
            )
    } else {
        cell
    }
}

#[allow(clippy::too_many_arguments)]
fn resting_quantity_cell_direct(
    width: f32,
    level: Option<&OrderBookColumnLevel>,
    column_side: BookColumnSide,
    quantity_scale: u8,
    maximum_quantity: i64,
    highlights: OrderBookHighlights,
    is_inside_market: bool,
    size_cue: Option<(SizeChangeDirection, f32)>,
    theme: &AerisTheme,
) -> AnyElement {
    let appearance = order_book_side_appearance(theme, column_side);
    let large_lot = level.is_some_and(|level| {
        is_large_lot(
            level.quantity,
            quantity_scale,
            highlights.large_lot_quantity(),
        )
    });
    let mut cell = quantity_cell(
        width,
        level,
        appearance,
        column_side == BookColumnSide::Bid,
        maximum_quantity,
    );
    if let Some((direction, intensity)) = size_cue {
        let cue_color = match direction {
            SizeChangeDirection::Increased => appearance.edge.with_alpha(0.22 * intensity),
            SizeChangeDirection::Decreased => {
                theme.colors.text_secondary.with_alpha(0.14 * intensity)
            }
        };
        cell = cell.bg(gpui_color(cue_color));
    }
    if level.is_some() && is_inside_market {
        cell = cell.font_weight(platform_font_weight(TypographyRole::Emphasis));
    }
    highlight_cell(cell, large_lot, appearance.text, theme).into_any_element()
}

fn sell_trades_cell(width: f32, row: TradedRow<'_>) -> AnyElement {
    let appearance = order_book_side_appearance(row.theme, BookColumnSide::Ask);
    highlight_cell(
        trade_volume_cell(
            width,
            row.volumes.sell,
            row.quantity_scale,
            appearance,
            true,
            row.maximum_trade_quantity,
        ),
        trade_imbalance(row.volumes, row.highlights.imbalance_ratio())
            == Some(TradeImbalance::Sellers),
        appearance.text,
        row.theme,
    )
    .into_any_element()
}

fn buy_trades_cell(width: f32, row: TradedRow<'_>) -> AnyElement {
    let appearance = order_book_side_appearance(row.theme, BookColumnSide::Bid);
    highlight_cell(
        trade_volume_cell(
            width,
            row.volumes.buy,
            row.quantity_scale,
            appearance,
            false,
            row.maximum_trade_quantity,
        ),
        trade_imbalance(row.volumes, row.highlights.imbalance_ratio())
            == Some(TradeImbalance::Buyers),
        appearance.text,
        row.theme,
    )
    .into_any_element()
}

/// Buyers' delta reads in the bid text token and sellers' in the ask text token,
/// matching the Buy and Sell columns.
fn delta_cell(width: f32, row: TradedRow<'_>) -> AnyElement {
    let delta = price_delta(row.volumes);
    let colors = row.theme.colors;
    let (color, text) = match delta.cmp(&0) {
        std::cmp::Ordering::Greater => (
            colors.text_positive,
            format!("+{}", compact_quantity_text(delta, row.quantity_scale)),
        ),
        std::cmp::Ordering::Less => (
            colors.text_negative,
            compact_quantity_text(delta, row.quantity_scale),
        ),
        std::cmp::Ordering::Equal if price_volume(row.volumes) > 0 => (
            colors.text_secondary,
            compact_quantity_text(0, row.quantity_scale),
        ),
        std::cmp::Ordering::Equal => (colors.text_secondary, String::new()),
    };
    table_cell(width)
        .px_1()
        .text_right()
        .text_color(gpui_color(color))
        .child(div().w_full().truncate().child(text))
        .into_any_element()
}

/// The profile bar scales to the point of control, so its row is the one full bar;
/// each fill keeps its paired text token.
fn volume_cell(width: f32, row: TradedRow<'_>) -> AnyElement {
    let total = price_volume(row.volumes);
    let point_of_control = total > 0 && row.volume_peak.is_some_and(|peak| peak.price == row.price);
    let colors = row.theme.colors;
    let (fill, text_color) = if point_of_control {
        (colors.warning_subtle, colors.text_warning)
    } else {
        (colors.accent_subtle, colors.text_default)
    };
    let bar_width = visible_quantity_width(total, row.volume_peak.map_or(0, |peak| peak.total));
    let text = if total > 0 {
        compact_dom_quantity_text(total, row.quantity_scale)
    } else {
        String::new()
    };
    let cell = table_cell(width)
        .relative()
        .px_2()
        .text_color(gpui_color(text_color))
        .children((total > 0).then(|| {
            div()
                .absolute()
                .top(px(BAR_INSET_Y))
                .bottom(px(BAR_INSET_Y))
                .left_0()
                .w(relative(bar_width))
                .bg(gpui_color(fill))
        }))
        .child(div().relative().w_full().truncate().child(text));
    if point_of_control {
        cell.font_weight(platform_font_weight(TypographyRole::Strong))
    } else {
        cell
    }
    .into_any_element()
}

fn trade_volume_cell(
    column_width: f32,
    quantity: i64,
    quantity_scale: u8,
    appearance: OrderBookSideAppearance,
    align_right: bool,
    maximum_trade_quantity: i64,
) -> Div {
    let width = visible_quantity_width(quantity, maximum_trade_quantity);
    let bar = div()
        .absolute()
        .top(px(BAR_INSET_Y))
        .bottom(px(BAR_INSET_Y))
        .w(relative(width))
        .border(px(appearance.edge_width))
        .border_color(gpui_color(appearance.edge))
        .bg(gpui_color(appearance.fill));
    let text = if quantity > 0 {
        compact_dom_quantity_text(quantity, quantity_scale)
    } else {
        String::new()
    };
    let cell = table_cell(column_width)
        .relative()
        .px_1()
        .text_color(gpui_color(appearance.text))
        .children((quantity > 0).then(|| {
            if align_right {
                bar.right_0().into_any_element()
            } else {
                bar.left_0().into_any_element()
            }
        }))
        .child(div().relative().w_full().truncate().child(text));
    if align_right { cell.text_right() } else { cell }
}

fn quantity_cell(
    column_width: f32,
    level: Option<&OrderBookColumnLevel>,
    appearance: OrderBookSideAppearance,
    align_right: bool,
    maximum_quantity: i64,
) -> Div {
    let width = level
        .and_then(|level| level.quantity)
        .map_or(0.0, |quantity| {
            visible_quantity_width(quantity, maximum_quantity)
        });
    let bar = div()
        .absolute()
        .top(px(BAR_INSET_Y))
        .bottom(px(BAR_INSET_Y))
        .w(relative(width))
        .border(px(appearance.edge_width))
        .border_color(gpui_color(appearance.edge))
        .bg(gpui_color(appearance.fill));
    let cell = table_cell(column_width)
        .relative()
        .px_2()
        .text_color(gpui_color(appearance.text))
        .children(level.map(|_| {
            if align_right {
                bar.right_0().into_any_element()
            } else {
                bar.left_0().into_any_element()
            }
        }))
        .child(
            div()
                .relative()
                .w_full()
                .truncate()
                .child(level.map_or_else(String::new, |level| level.quantity_text.clone())),
        );
    if align_right { cell.text_right() } else { cell }
}

fn visible_quantity_width(quantity: i64, maximum_quantity: i64) -> f32 {
    if quantity <= 0 || maximum_quantity <= 0 {
        return 0.0;
    }
    let quantity = u128::try_from(quantity).unwrap_or_default();
    let maximum = u128::try_from(maximum_quantity).unwrap_or(1);
    let basis_points = quantity
        .saturating_mul(10_000)
        .checked_div(maximum)
        .unwrap_or_default()
        .min(10_000);
    let basis_points = u16::try_from(basis_points).unwrap_or(10_000);
    f32::from(basis_points) / 10_000.0
}

/// Column dividers drawn inside each price row, so the spread row between
/// asks and bids stays one uninterrupted band.
fn column_rails(
    columns: OrderBookColumnVisibility,
    theme: &AerisTheme,
) -> impl Iterator<Item = gpui::AnyElement> + use<> {
    let border = gpui_color(theme.colors.border_primary);
    let border_width = theme.dimensions.border_width;
    let mut edge = 0.0;
    OrderBookColumn::ALL
        .into_iter()
        .filter(move |column| columns.is_visible(*column))
        .filter_map(move |column| {
            edge += columns.width(column);
            (edge < 0.999).then_some(edge)
        })
        .enumerate()
        .map(move |(index, edge)| {
            div()
                .id(("order_book_column_rail", index))
                .absolute()
                .top_0()
                .bottom_0()
                .left(relative(edge))
                .w(px(border_width))
                .bg(border)
                .into_any_element()
        })
}

fn status_banner(
    state: OrderBookState,
    watermark: u64,
    theme: &AerisTheme,
) -> Option<impl IntoElement + use<>> {
    let (label, tone) = status_presentation(state, watermark)?;
    Some(banner_row(label, tone, theme))
}

/// Banner fill and text travel as declared token pairs, never as an ad-hoc
/// alpha tint of a solid color.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum BannerTone {
    Neutral,
    Failure,
}

impl BannerTone {
    const fn colors(self, theme: &AerisTheme) -> (ThemeColor, ThemeColor) {
        match self {
            Self::Neutral => (theme.colors.surface_secondary, theme.colors.text_secondary),
            Self::Failure => (theme.colors.negative_subtle, theme.colors.text_negative),
        }
    }
}

fn banner_row(label: String, tone: BannerTone, theme: &AerisTheme) -> Div {
    let (fill, text) = tone.colors(theme);
    div()
        .h(px(ROW_HEIGHT))
        .flex_none()
        .flex()
        .items_center()
        .px_2()
        .border_b(px(theme.dimensions.border_width))
        .border_color(gpui_color(theme.colors.border_primary))
        .bg(gpui_color(fill))
        .text_size(px(TEXT_SIZE))
        .text_color(gpui_color(text))
        .child(label)
}

fn order_queue_banner(
    frame: Option<&OrderBookFrame>,
    theme: &AerisTheme,
) -> Option<impl IntoElement + use<>> {
    let state = frame?
        .order_queues
        .as_ref()
        .map_or(OrderQueueState::Loading, |queues| queues.state);
    let (label, tone) = order_queue_presentation(state)?;
    Some(banner_row(label.to_owned(), tone, theme))
}

fn order_queue_presentation(state: OrderQueueState) -> Option<(&'static str, BannerTone)> {
    match state {
        OrderQueueState::Ready => None,
        OrderQueueState::Loading => Some((tr!(chart_ui::QUEUES_LOADING), BannerTone::Neutral)),
        OrderQueueState::Recovering => {
            Some((tr!(chart_ui::QUEUES_RECOVERING), BannerTone::Failure))
        }
        OrderQueueState::Unavailable => {
            Some((tr!(chart_ui::QUEUES_UNAVAILABLE), BannerTone::Failure))
        }
        OrderQueueState::LimitReached => {
            Some((tr!(chart_ui::QUEUES_LIMIT_REACHED), BannerTone::Neutral))
        }
    }
}

fn status_presentation(state: OrderBookState, watermark: u64) -> Option<(String, BannerTone)> {
    match state {
        OrderBookState::Ready => None,
        OrderBookState::Stale => Some((
            tr!(chart_ui::BOOK_STALE, watermark = watermark),
            BannerTone::Failure,
        )),
        // Awaiting the first snapshot is still loading, not a failure, so
        // it renders neutral. Red is reserved for a book that broke.
        OrderBookState::Recovering(OrderBookRecoveryReason::AwaitingSnapshot) => Some((
            tr!(
                chart_ui::BOOK_RECOVERING,
                reason = recovery_label(OrderBookRecoveryReason::AwaitingSnapshot)
            ),
            BannerTone::Neutral,
        )),
        OrderBookState::Recovering(reason) => Some((
            tr!(chart_ui::BOOK_RECOVERING, reason = recovery_label(reason)),
            BannerTone::Failure,
        )),
    }
}

fn recovery_label(reason: OrderBookRecoveryReason) -> &'static str {
    match reason {
        OrderBookRecoveryReason::AwaitingSnapshot => tr!(chart_ui::RECOVERY_AWAITING_SNAPSHOT),
        OrderBookRecoveryReason::SequenceGap => tr!(chart_ui::RECOVERY_SEQUENCE_GAP),
        OrderBookRecoveryReason::CrossedBook => tr!(chart_ui::RECOVERY_CROSSED_BOOK),
        OrderBookRecoveryReason::InvalidUpdate => tr!(chart_ui::RECOVERY_INVALID_UPDATE),
    }
}

fn gpui_color(color: ThemeColor) -> Hsla {
    let (h, s, l, a) = color.hsla_components();
    Hsla { h, s, l, a }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn order_book_bars_are_a_flat_fill_inside_a_full_opacity_edge_with_primary_text() {
        for theme in [AerisTheme::light(), AerisTheme::dark()] {
            for (side, bar) in [
                (BookColumnSide::Bid, theme.colors.positive),
                (BookColumnSide::Ask, theme.book_ask()),
            ] {
                let appearance = order_book_side_appearance(&theme, side);
                assert_eq!(appearance.edge, bar);
                assert!((appearance.edge.alpha() - 1.0).abs() < f32::EPSILON);
                assert!((appearance.fill.alpha() - BAR_FILL_OPACITY).abs() < f32::EPSILON);
                assert_eq!(appearance.text, theme.colors.text_primary);
            }
        }
        assert_eq!(
            AerisTheme::light().book_ask(),
            ThemeColor::from_rgb8(255, 172, 191)
        );
        assert_eq!(
            AerisTheme::dark().book_ask(),
            AerisTheme::dark().colors.negative
        );
    }

    #[test]
    fn ladder_pnl_uses_book_text_tokens_instead_of_status_colors() {
        for theme in [AerisTheme::light(), AerisTheme::dark()] {
            let at = |units| Some(FixedPoint::try_new(units, 2).expect("valid P/L"));
            assert_eq!(pnl_color(at(125), &theme), theme.colors.text_positive);
            assert_eq!(pnl_color(at(-125), &theme), theme.colors.text_negative);
            assert_eq!(pnl_color(at(0), &theme), theme.colors.text_secondary);
            assert_eq!(pnl_color(None, &theme), theme.colors.text_secondary);
        }
    }

    fn frame(
        selection_generation: u64,
        session_generation: u64,
        revision: u64,
        state: OrderBookState,
        has_rows: bool,
    ) -> OrderBookFrame {
        OrderBookFrame {
            provider_id: "rithmic".into(),
            instrument_id: "BTC-USD".into(),
            entitlement_id: "public".into(),
            session_generation,
            selection_generation,
            revision,
            source_watermark: revision,
            bbo_source_watermark: revision,
            state,
            price_scale: 2,
            quantity_scale: 0,
            price_increment: None,
            best_bid: None,
            best_ask: None,
            traded_volumes: std::collections::BTreeMap::default(),
            trade_source_watermark: revision,
            top_of_book_only: false,
            rows: has_rows
                .then_some(OrderBookRow {
                    bid: None,
                    ask: None,
                })
                .into_iter()
                .collect(),
            order_queues: None,
        }
    }

    #[test]
    fn retiring_a_book_discards_the_displayed_frame() {
        let mut view = ReadOnlyOrderBookView::new(AerisTheme::dark());
        view.frame = Some(Arc::new(frame(1, 8, 40, OrderBookState::Ready, true)));
        assert!(view.discard_frames());
        assert!(view.frame.is_none());
        assert!(!view.discard_frames());
    }

    #[test]
    fn empty_book_reports_loading_until_a_concrete_failure() {
        assert_eq!(empty_book_copy(false, false), "Loading order book…");
        assert_eq!(
            empty_book_copy(false, true),
            "Waiting for order-book snapshot"
        );
        assert_eq!(empty_book_copy(true, false), "Order Book unavailable");
        assert_eq!(empty_book_copy(true, true), "Order Book unavailable");
    }

    #[test]
    fn trading_columns_start_hidden_and_can_be_enabled() {
        let mut columns = OrderBookColumnVisibility::default();
        assert!(!columns.is_visible(OrderBookColumn::ProfitLoss));
        assert!(columns.toggle(OrderBookColumn::ProfitLoss));
        assert!(columns.is_visible(OrderBookColumn::ProfitLoss));
    }

    #[test]
    fn working_order_drag_is_visible_and_preserves_exact_source_identity() {
        let order = OrderBookWorkingOrder {
            price: 20_000,
            side: OrderBookLevelSide::Ask,
            order_side: OrderSide::Sell,
            quantity: 2,
            quantity_scale: 0,
        };
        let drag = working_order_drag(&order, order.price, 2, &AerisTheme::dark());

        assert_eq!(drag.price, 20_000);
        assert_eq!(drag.side, OrderBookLevelSide::Ask);
        assert_eq!(drag.label, "SELL 2 @ 200.00");
    }

    #[test]
    fn working_order_drag_labels_the_order_direction_not_the_ladder_side() {
        // A buy stop rests on the ask side of the ladder but is still a buy.
        let buy_stop = OrderBookWorkingOrder {
            price: 20_000,
            side: OrderBookLevelSide::Ask,
            order_side: OrderSide::Buy,
            quantity: 1,
            quantity_scale: 0,
        };
        let drag = working_order_drag(&buy_stop, buy_stop.price, 2, &AerisTheme::dark());

        assert_eq!(drag.side, OrderBookLevelSide::Ask);
        assert_eq!(drag.label, "BUY 1 @ 200.00");
    }

    #[test]
    fn render_metrics_retain_constant_space_peak_and_latest_cost() {
        let mut metrics = OrderBookRenderMetrics::default();
        metrics.record(400);
        metrics.record(250);

        assert_eq!(metrics.sample_count, 2);
        assert_eq!(metrics.last_nanos, 250);
        assert_eq!(metrics.maximum_nanos, 400);
    }

    #[gpui::test]
    #[ignore = "manual release-mode DOM burst render measurement"]
    fn measured_ladder_render_cost_stays_inside_one_frame(cx: &mut gpui::TestAppContext) {
        const BURST_FRAMES: u64 = 512;
        const FRAME_BUDGET_NANOS: u64 = 16_000_000;
        let (view, cx) = cx.add_window_view(|_, _| ReadOnlyOrderBookView::new(AerisTheme::dark()));
        view.update(cx, |view, _| {
            view.working_orders = (0..32)
                .map(|index| OrderBookWorkingOrder {
                    price: 20_000 + i64::from(index) * 25,
                    side: if index % 2 == 0 {
                        OrderBookLevelSide::Ask
                    } else {
                        OrderBookLevelSide::Bid
                    },
                    order_side: if index % 2 == 0 {
                        OrderSide::Sell
                    } else {
                        OrderSide::Buy
                    },
                    quantity: i64::from(index + 1),
                    quantity_scale: 0,
                })
                .collect();
        });
        let burst_started = Instant::now();
        for revision in 1..=BURST_FRAMES {
            let mut frame = price_grid_frame();
            frame.revision = revision;
            frame.source_watermark = revision;
            frame.trade_source_watermark = revision;
            frame.traded_volumes.insert(
                20_025,
                AggressorTradeVolumes {
                    buy: i64::try_from(revision).expect("bounded revision"),
                    sell: i64::try_from(BURST_FRAMES - revision).expect("bounded revision"),
                },
            );
            view.update(cx, |view, view_cx| {
                view.install_frame(Arc::new(frame), view_cx);
            });
            cx.update(|window, app| window.draw(app).clear(app));
        }
        let elapsed = burst_started.elapsed();
        let metrics = cx.update(|_, app| view.read(app).render_metrics());
        eprintln!(
            "DOM burst: {BURST_FRAMES} frames in {elapsed:?}; render tree last={}ns max={}ns",
            metrics.last_nanos, metrics.maximum_nanos
        );

        assert!(metrics.sample_count >= BURST_FRAMES);
        assert!(metrics.sample_count <= BURST_FRAMES.saturating_mul(3));
        assert!(metrics.maximum_nanos <= FRAME_BUDGET_NANOS);
    }

    #[test]
    fn ladder_pnl_uses_canonical_fixed_point_projection_for_long_and_short_positions() {
        let long = OrderBookPositionMarker {
            price: 10_000,
            side: OrderBookLevelSide::Ask,
            quantity: 2,
            quantity_scale: 0,
            point_value: Some(FixedPoint::try_new(5_000, 2).expect("point value")),
            currency_scale: 2,
        };
        assert_eq!(
            pnl_at_price(&long, 10_025, 2),
            Some(FixedPoint::try_new(2_500, 2).expect("long pnl"))
        );
        let short = OrderBookPositionMarker {
            side: OrderBookLevelSide::Bid,
            ..long
        };
        assert_eq!(
            pnl_at_price(&short, 10_025, 2),
            Some(FixedPoint::try_new(-2_500, 2).expect("short pnl"))
        );
    }

    #[test]
    fn available_columns_toggle_and_renormalize_widths() {
        let mut columns = OrderBookColumnVisibility::default();
        assert_eq!(
            OrderBookColumn::ALL
                .into_iter()
                .filter(|column| columns.is_visible(*column))
                .collect::<Vec<_>>(),
            vec![
                OrderBookColumn::Bid,
                OrderBookColumn::SellTrades,
                OrderBookColumn::Price,
                OrderBookColumn::BuyTrades,
                OrderBookColumn::Ask,
                OrderBookColumn::Delta,
                OrderBookColumn::Volume,
            ]
        );
        assert!(columns.toggle(OrderBookColumn::Orders));
        assert!(columns.is_visible(OrderBookColumn::Orders));
        let width = OrderBookColumn::ALL
            .into_iter()
            .filter(|column| columns.is_visible(*column))
            .map(|column| columns.width(column))
            .sum::<f32>();
        assert!((width - 1.0).abs() < 1e-6);
    }

    #[test]
    fn queue_column_shows_only_while_its_provider_streams_resting_orders() {
        let mut columns = OrderBookColumnVisibility::default();
        assert!(!columns.is_offered(OrderBookColumn::Queue));
        assert!(
            !columns.toggle(OrderBookColumn::Queue),
            "a provider without order levels cannot choose the queue column"
        );
        assert!(columns.offer_order_queues(true));
        assert!(
            !columns.offer_order_queues(true),
            "an unchanged offer is not a change"
        );
        assert!(columns.toggle(OrderBookColumn::Queue));
        assert!(columns.is_visible(OrderBookColumn::Queue));
        assert!(columns.offer_order_queues(false));
        assert!(!columns.is_visible(OrderBookColumn::Queue));
        let width = OrderBookColumn::ALL
            .into_iter()
            .filter(|column| columns.is_visible(*column))
            .map(|column| columns.width(column))
            .sum::<f32>();
        assert!(
            (width - 1.0).abs() < 1e-6,
            "a withdrawn column takes no width"
        );
        assert!(columns.offer_order_queues(true));
        assert!(
            columns.is_visible(OrderBookColumn::Queue),
            "the trader's choice returns with the next provider that offers it"
        );
    }

    #[test]
    fn queue_cells_show_only_a_ready_queue_at_the_rows_side_and_price() {
        let mut frame = price_grid_frame();
        let queue = OrderQueueLevel {
            order_count: 15,
            quantities: (1..=14).collect(),
        };
        frame.order_queues = Some(aeris_market_data::OrderQueueFrame {
            state: OrderQueueState::Ready,
            bids: std::collections::BTreeMap::from([(20_000, queue.clone())]),
            asks: std::collections::BTreeMap::new(),
        });
        assert_eq!(
            order_queue_at(&frame, BookColumnSide::Bid, 20_000),
            Some(&queue)
        );
        assert_eq!(order_queue_at(&frame, BookColumnSide::Ask, 20_000), None);
        assert_eq!(order_queue_at(&frame, BookColumnSide::Bid, 19_975), None);
        assert_eq!(
            queue_text(&queue, 0),
            "1 2 3 4 5 6 7 8 9 10 11 12 +3",
            "the cell lists the front of the queue and counts the rest"
        );
        for state in [
            OrderQueueState::Loading,
            OrderQueueState::Recovering,
            OrderQueueState::Unavailable,
            OrderQueueState::LimitReached,
        ] {
            if let Some(queues) = frame.order_queues.as_mut() {
                queues.state = state;
            }
            assert_eq!(
                order_queue_at(&frame, BookColumnSide::Bid, 20_000),
                None,
                "{state:?} queues are never shown as current"
            );
            assert!(order_queue_presentation(state).is_some());
        }
        assert!(order_queue_presentation(OrderQueueState::Ready).is_none());
    }

    #[test]
    fn ready_state_has_no_banner() {
        assert!(status_presentation(OrderBookState::Ready, 12).is_none());
    }

    #[test]
    fn provider_connectivity_has_stable_actionable_book_feedback() {
        let theme = AerisTheme::default();
        assert!(
            connection_status_banner(OrderBookConnectionState::Online, false, false, &theme)
                .is_none()
        );
        assert!(
            connection_status_banner(OrderBookConnectionState::Offline, false, false, &theme)
                .is_some()
        );
        assert!(
            connection_status_banner(OrderBookConnectionState::Recovering, true, false, &theme)
                .is_some()
        );
        assert!(
            connection_status_banner(OrderBookConnectionState::Recovering, false, true, &theme)
                .is_some()
        );
    }

    #[test]
    fn first_snapshot_recovery_is_presented_as_loading_not_reconnecting() {
        let theme = AerisTheme::default();
        assert!(
            connection_status_banner(OrderBookConnectionState::Recovering, false, false, &theme)
                .is_none()
        );
        assert_eq!(empty_book_copy(false, false), "Loading order book…");
    }

    #[test]
    fn stale_and_recovery_states_are_explicit() {
        let stale = status_presentation(OrderBookState::Stale, 42)
            .map(|value| value.0)
            .expect("stale banner");
        assert_eq!(stale, "Order Book stale · last sequence 42");
        for (reason, expected) in [
            (
                OrderBookRecoveryReason::AwaitingSnapshot,
                "awaiting snapshot",
            ),
            (OrderBookRecoveryReason::SequenceGap, "sequence gap"),
            (OrderBookRecoveryReason::CrossedBook, "crossed book"),
            (OrderBookRecoveryReason::InvalidUpdate, "invalid update"),
        ] {
            let label = status_presentation(OrderBookState::Recovering(reason), 0)
                .map(|value| value.0)
                .expect("recovery banner");
            assert_eq!(label, format!("Order Book recovering · {expected}"));
        }
        // Awaiting the first snapshot is loading, not failure: it must not
        // share the failure color used by stale and broken books.
        let awaiting = status_presentation(
            OrderBookState::Recovering(OrderBookRecoveryReason::AwaitingSnapshot),
            0,
        )
        .expect("awaiting banner");
        let stale = status_presentation(OrderBookState::Stale, 0).expect("stale banner");
        let gap = status_presentation(
            OrderBookState::Recovering(OrderBookRecoveryReason::SequenceGap),
            0,
        )
        .expect("gap banner");
        assert_eq!(awaiting.1, BannerTone::Neutral);
        assert_eq!(stale.1, BannerTone::Failure);
        assert_eq!(gap.1, BannerTone::Failure);
        let theme = AerisTheme::default();
        assert_eq!(
            BannerTone::Failure.colors(&theme),
            (theme.colors.negative_subtle, theme.colors.text_negative)
        );
    }

    #[test]
    fn frame_ordering_resets_revision_only_for_a_new_session() {
        let current = frame(2, 4, 10, OrderBookState::Ready, true);
        assert!(frame_precedes(
            &frame(2, 4, 9, OrderBookState::Ready, true),
            &current
        ));
        assert!(!frame_precedes(
            &frame(1, 5, 1, OrderBookState::Ready, true),
            &current
        ));
        assert!(frame_precedes(
            &frame(9, 3, 99, OrderBookState::Ready, true),
            &current
        ));

        let mut stale_trade_frame = current.clone();
        stale_trade_frame.trade_source_watermark = current.trade_source_watermark.saturating_sub(1);
        assert!(frame_precedes(&stale_trade_frame, &current));
    }

    #[test]
    fn static_price_grid_stays_stationary_when_inside_market_moves() {
        let first = price_grid_frame();
        let grid = resolve_static_price_grid(None, &first, None).expect("initial static grid");
        let idx_20000 = grid.index_of_price(20_000).expect("200.00 in grid");
        let idx_20025 = grid.index_of_price(20_025).expect("200.25 in grid");
        assert_eq!(idx_20000, idx_20025 + 1);

        // Inside market ticks up by 25: the stationary grid MUST keep the exact same top_price
        // and row indexes so prices never jump underneath the cursor.
        let mut next = first.clone();
        next.best_bid = Some(grid_level(20_025, 5));
        next.best_ask = Some(grid_level(20_125, 7));
        next.rows[0].bid = Some(grid_level(20_025, 5));
        next.rows[0].ask = Some(grid_level(20_125, 7));
        let kept = resolve_static_price_grid(Some(grid), &next, None).expect("grid stays fixed");
        assert_eq!(kept, grid);
        assert_eq!(kept.index_of_price(20_000), Some(idx_20000));
        assert_eq!(kept.index_of_price(20_025), Some(idx_20025));
    }

    #[test]
    fn smart_auto_center_only_triggers_outside_inner_sixty_percent_band() {
        // Visible range 100..150 (50 rows): outer 20% = 10 rows -> safe inner band is 110..140.
        assert!(!should_soft_auto_center(Some((100, 150)), 125));
        assert!(!should_soft_auto_center(Some((100, 150)), 110));
        assert!(!should_soft_auto_center(Some((100, 150)), 139));
        assert!(should_soft_auto_center(Some((100, 150)), 109));
        assert!(should_soft_auto_center(Some((100, 150)), 140));
        assert!(!should_soft_auto_center(None, 125));
    }

    #[gpui::test]
    fn ladder_centers_initially_pauses_on_hover_and_scroll_and_resumes_on_recenter(
        cx: &mut gpui::TestAppContext,
    ) {
        let (view, cx) = cx.add_window_view(|_, _| ReadOnlyOrderBookView::new(AerisTheme::dark()));
        let first = price_grid_frame();
        view.update(cx, |view, view_cx| {
            view.install_frame(Arc::new(first.clone()), view_cx);
            let grid = view.static_grid.expect("static grid built");
            let center = grid_recenter_index(grid, &first).expect("center index");
            let queued = view
                .ladder_scroll
                .0
                .borrow_mut()
                .deferred_scroll_to_item
                .take();
            assert_eq!(queued.map(|scroll| scroll.item_index), Some(center));

            // Next tick inside the safe band must NOT trigger a scroll jump!
            view.visible_range
                .set(Some((center.saturating_sub(25), center + 25)));
            view.last_auto_center = Some(Instant::now() - Duration::from_secs(2));
            let mut next = first.clone();
            next.revision += 1;
            next.source_watermark += 1;
            next.trade_source_watermark += 1;
            view.install_frame(Arc::new(next.clone()), view_cx);
            assert!(
                view.ladder_scroll
                    .0
                    .borrow()
                    .deferred_scroll_to_item
                    .is_none(),
                "mid inside safe inner band must not re-center on every tick"
            );

            // Even when mid drifts outside safe band, hovering pauses auto-centering!
            view.set_hovered(true);
            view.visible_range.set(Some((0, 40)));
            view.last_auto_center = Some(Instant::now() - Duration::from_secs(2));
            let mut drifted = next.clone();
            drifted.revision += 1;
            view.install_frame(Arc::new(drifted.clone()), view_cx);
            assert!(
                view.ladder_scroll
                    .0
                    .borrow()
                    .deferred_scroll_to_item
                    .is_none(),
                "hovering inside DOM must freeze auto-centering"
            );

            // Manual Space/Center recenter ALWAYS snaps immediately even while hovered!
            view.recenter_ladder(view_cx);
            let queued = view
                .ladder_scroll
                .0
                .borrow_mut()
                .deferred_scroll_to_item
                .take();
            assert_eq!(queued.map(|scroll| scroll.item_index), Some(center));

            // Reconnect empty frame for the same instrument preserves last valid snapshot!
            let mut empty_recovering = drifted.clone();
            empty_recovering.revision += 1;
            empty_recovering.state = OrderBookState::Stale;
            empty_recovering.rows.clear();
            empty_recovering.best_bid = None;
            empty_recovering.best_ask = None;
            view.install_frame(Arc::new(empty_recovering), view_cx);
            let installed = view.frame().expect("frame preserved");
            assert_eq!(installed.state, OrderBookState::Stale);
            assert!(!installed.rows.is_empty(), "never flash-blank on reconnect");

            // Selection change preserves the existing UniformListScrollHandle.
            let handle_before = view.ladder_scroll.clone();
            let mut wider = next;
            wider.selection_generation += 1;
            view.install_frame(Arc::new(wider), view_cx);
            assert!(std::rc::Rc::ptr_eq(&handle_before.0, &view.ladder_scroll.0));
        });
    }

    #[test]
    fn level_one_only_feed_populates_bid_ask_columns_and_footer_totals() {
        let mut l1 = price_grid_frame();
        l1.rows.clear();
        l1.top_of_book_only = true;
        l1.best_bid = Some(grid_level(20_000, 14));
        l1.best_ask = Some(grid_level(20_025, 6));

        let grouped = GroupedBookLevels::new(&l1, 25);
        assert_eq!(grouped.quantity(BookColumnSide::Bid, 20_000), Some(14));
        assert_eq!(grouped.quantity(BookColumnSide::Ask, 20_025), Some(6));
        assert_eq!(feed_depth_badge_label(&l1), "L1");

        let totals = depth_totals(&l1).expect("L1 quotes produce footer totals");
        assert_eq!(totals.bid_pct, 70);
        assert_eq!(totals.ask_pct, 30);
    }

    #[test]
    fn crypto_btc_auto_groups_to_readable_step_without_crossing() {
        let mut btc = price_grid_frame();
        btc.provider_id = "crypto_agg".into();
        btc.instrument_id = "BTCUSDT.P".into();
        btc.price_scale = 8;
        btc.quantity_scale = 8;
        // $0.10 tick at scale 8 = 10_000_000; BTC at $70,000.00 = 7_000_000_000_000
        btc.price_increment = Some(10_000_000);
        btc.best_bid = Some(grid_level(7_000_000_000_000, 150_000_000_000));
        btc.best_ask = Some(grid_level(7_000_010_000_000, 200_000_000_000));
        btc.rows = vec![OrderBookRow {
            bid: btc.best_bid.clone(),
            ask: btc.best_ask.clone(),
        }];
        let mult = default_grouping_multiplier(&btc, 10_000_000);
        assert!(
            mult >= 50,
            "BTC $0.10 tick auto-groups to at least $5 (got mult={mult})"
        );
        let tick = effective_tick_size(&btc, None).expect("effective tick");
        let grouped = GroupedBookLevels::new(&btc, tick);
        let bid_bucket = floor_price_to_tick(7_000_000_000_000, tick).unwrap();
        let ask_bucket = ceil_price_to_tick(7_000_010_000_000, tick).unwrap();
        assert!(
            bid_bucket < ask_bucket,
            "grouped bids floor and asks ceil without crossing"
        );
        assert_eq!(
            grouped.quantity(BookColumnSide::Bid, bid_bucket),
            Some(150_000_000_000)
        );
        assert_eq!(
            grouped.quantity(BookColumnSide::Ask, ask_bucket),
            Some(200_000_000_000)
        );
        assert_eq!(compact_dom_quantity_text(150_000_000_000, 8), "1.5K");
        assert_eq!(compact_dom_quantity_text(480_000_000_000_000, 8), "4.8M");
    }

    #[test]
    fn divergent_independent_bbo_does_not_collapse_the_canonical_depth_grid() {
        let mut frame = price_grid_frame();
        frame.best_bid = Some(grid_level(19_000, 8));
        frame.best_ask = Some(grid_level(19_025, 9));

        let grid = price_grid_layout(&frame).expect("canonical depth keeps a continuous grid");
        assert_eq!(
            display_best_bid(&frame).map(|level| level.price),
            Some(20_000)
        );
        assert_eq!(
            display_best_ask(&frame).map(|level| level.price),
            Some(20_100)
        );
        let idx_bid = grid.index_of_price(20_000).expect("200.00 in grid");
        assert_eq!(grid.price_at(idx_bid - 1), Some(20_025));
        assert_eq!(grid.price_at(idx_bid), Some(20_000));
    }

    #[test]
    fn btc_like_grid_places_mid_at_the_center_without_injected_spread_row() {
        let mut frame = price_grid_frame();
        frame.price_increment = Some(1);
        frame.best_bid = Some(grid_level(77_110, 5));
        frame.best_ask = Some(grid_level(77_111, 7));
        frame.rows = vec![
            OrderBookRow {
                bid: Some(grid_level(77_110, 5)),
                ask: Some(grid_level(77_111, 7)),
            },
            OrderBookRow {
                bid: Some(grid_level(77_109, 3)),
                ask: Some(grid_level(77_112, 2)),
            },
        ];
        frame.traded_volumes.clear();

        let grid = price_grid_layout(&frame).expect("BTC-like grid");
        let idx_ask = grid.index_of_price(77_111).expect("best ask");
        let idx_bid = grid.index_of_price(77_110).expect("best bid");
        assert_eq!(idx_bid, idx_ask + 1, "no mid-ladder spread divider row");
        assert_eq!(grid.price_at(idx_ask), Some(77_111));
        assert_eq!(grid.price_at(idx_bid), Some(77_110));
    }

    #[test]
    fn hyperliquid_display_uses_reference_ten_tick_rows() {
        let mut frame = price_grid_frame();
        frame.provider_id = "hyperliquid".into();
        frame.price_scale = 0;
        frame.price_increment = Some(1);
        frame.best_bid = Some(grid_level(77_110, 5));
        frame.best_ask = Some(grid_level(77_111, 7));
        frame.rows = vec![
            OrderBookRow {
                bid: Some(grid_level(77_110, 5)),
                ask: Some(grid_level(77_111, 7)),
            },
            OrderBookRow {
                bid: Some(grid_level(77_099, 3)),
                ask: Some(grid_level(77_135, 2)),
            },
        ];
        frame.traded_volumes = std::collections::BTreeMap::from([
            (77_110, AggressorTradeVolumes { buy: 3, sell: 5 }),
            (77_149, AggressorTradeVolumes { buy: 0, sell: 6 }),
            (77_150, AggressorTradeVolumes { buy: 4, sell: 0 }),
        ]);

        let grid = price_grid_layout(&frame).expect("Hyperliquid display grid");
        assert_eq!(grid.tick, 10);
        let idx_ask = grid.index_of_price(77_120).expect("ask bucket");
        let idx_bid = grid.index_of_price(77_110).expect("bid bucket");
        assert_eq!(idx_bid, idx_ask + 1);
        assert_eq!(
            grouped_level_at_price(&frame, BookColumnSide::Ask, 77_120, grid.tick)
                .and_then(|level| level.quantity),
            Some(7)
        );
        assert_eq!(
            grouped_level_at_price(&frame, BookColumnSide::Bid, 77_110, grid.tick)
                .and_then(|level| level.quantity),
            Some(5)
        );
        assert_eq!(
            grouped_trade_volumes_at_price(&frame.traded_volumes, 77_150, grid.tick),
            AggressorTradeVolumes { buy: 4, sell: 0 }
        );
        assert_eq!(
            grouped_trade_volumes_at_price(&frame.traded_volumes, 77_110, grid.tick),
            AggressorTradeVolumes { buy: 3, sell: 5 }
        );
        assert_eq!(
            frame.rows.len(),
            2,
            "display grouping must not mutate canonical rows"
        );
    }

    #[test]
    fn hyperliquid_display_tick_stays_stable_when_snapshot_level_gaps_widen() {
        let mut frame = price_grid_frame();
        frame.provider_id = "hyperliquid".into();
        frame.price_scale = 0;
        frame.price_increment = None;
        frame.best_bid = Some(grid_level(77_110, 5));
        frame.best_ask = Some(grid_level(77_120, 7));
        frame.rows = vec![
            OrderBookRow {
                bid: Some(grid_level(77_100, 5)),
                ask: Some(grid_level(77_200, 7)),
            },
            OrderBookRow {
                bid: Some(grid_level(77_000, 3)),
                ask: Some(grid_level(77_300, 2)),
            },
        ];
        frame.traded_volumes.clear();

        assert_eq!(observed_price_increment(&frame), Some(10));
        let grid = price_grid_layout(&frame).expect("aggregated provider book keeps display grid");
        assert_eq!(grid.tick, 10);
        let idx_ask = grid.index_of_price(77_110).expect("77110");
        let idx_bid = grid.index_of_price(77_100).expect("77100");
        assert_eq!(idx_bid, idx_ask + 1);
    }

    #[test]
    fn deep_ladder_indexes_every_real_level_once_without_spread_row() {
        let layout = LadderLayout {
            ask_count: 4_096,
            bid_count: 4_096,
        };
        assert_eq!(layout.item_count(), 8_192);
        assert_eq!(layout.recenter_index(), Some(4_095));
        assert_eq!(
            ladder_item_index(layout, 0),
            Some(LadderItemIndex::Ask(4_095))
        );
        assert_eq!(
            ladder_item_index(layout, 4_095),
            Some(LadderItemIndex::Ask(0))
        );
        assert_eq!(
            ladder_item_index(layout, 4_096),
            Some(LadderItemIndex::Bid(0))
        );
        assert_eq!(
            ladder_item_index(layout, 8_191),
            Some(LadderItemIndex::Bid(4_095))
        );
        assert_eq!(ladder_item_index(layout, 8_192), None);
    }

    #[test]
    fn one_sided_ladder_recenters_on_the_best_real_level_without_inventing_rows() {
        let asks = LadderLayout {
            ask_count: 5,
            bid_count: 0,
        };
        assert_eq!(asks.item_count(), 5);
        assert_eq!(asks.recenter_index(), Some(4));
        assert_eq!(ladder_item_index(asks, 4), Some(LadderItemIndex::Ask(0)));

        let bids = LadderLayout {
            ask_count: 0,
            bid_count: 5,
        };
        assert_eq!(bids.item_count(), 5);
        assert_eq!(bids.recenter_index(), Some(0));
        assert_eq!(ladder_item_index(bids, 4), Some(LadderItemIndex::Bid(4)));
    }

    fn grid_level(price: i64, quantity: i64) -> OrderBookColumnLevel {
        OrderBookColumnLevel {
            price,
            quantity: Some(quantity),
            order_count: Some(1),
            price_text: grouped_fixed_point_text(price, 2),
            quantity_text: quantity.to_string(),
            traded_volume: 0,
            traded_volume_text: String::new(),
            relative_size_bps: 10_000,
        }
    }

    fn price_grid_frame() -> OrderBookFrame {
        OrderBookFrame {
            provider_id: "rithmic".into(),
            instrument_id: "MNQ".into(),
            entitlement_id: "test".into(),
            session_generation: 1,
            selection_generation: 1,
            revision: 1,
            source_watermark: 1,
            bbo_source_watermark: 1,
            state: OrderBookState::Ready,
            price_scale: 2,
            quantity_scale: 0,
            price_increment: Some(25),
            best_bid: Some(grid_level(20_000, 5)),
            best_ask: Some(grid_level(20_100, 7)),
            traded_volumes: std::collections::BTreeMap::from([(
                20_025,
                AggressorTradeVolumes { buy: 8, sell: 3 },
            )]),
            trade_source_watermark: 2,
            top_of_book_only: false,
            rows: vec![
                OrderBookRow {
                    bid: Some(grid_level(20_000, 5)),
                    ask: Some(grid_level(20_100, 7)),
                },
                OrderBookRow {
                    bid: Some(grid_level(19_950, 3)),
                    ask: Some(grid_level(20_150, 2)),
                },
            ],
            order_queues: None,
        }
    }

    #[test]
    fn authoritative_tick_builds_blank_price_rows_without_synthesizing_depth() {
        let frame = price_grid_frame();
        let grid = price_grid_layout(&frame).expect("Rithmic tick builds grid");
        let idx_20000 = grid.index_of_price(20_000).expect("200.00");
        assert_eq!(grid.price_at(idx_20000 - 1), Some(20_025));
        assert!(real_level_at_price(&frame, BookColumnSide::Ask, 20_025).is_none());
        assert_eq!(
            frame.traded_volumes.get(&20_025).copied(),
            Some(AggressorTradeVolumes { buy: 8, sell: 3 })
        );
        assert_eq!(
            price_grid_visible_p90_trade_quantity(
                &frame.traded_volumes,
                grid,
                (idx_20000 - 1)..idx_20000
            ),
            8
        );
        assert_eq!(grid.price_at(idx_20000 - 4), Some(20_100));
        assert_eq!(
            real_level_at_price(&frame, BookColumnSide::Ask, 20_100)
                .and_then(|level| level.quantity),
            Some(7)
        );
        assert_eq!(grid.price_at(idx_20000), Some(20_000));
        assert_eq!(grid.price_at(idx_20000 + 2), Some(19_950));
    }

    #[test]
    fn authoritative_grid_survives_one_sided_depth_and_trade_only_recovery() {
        let mut ask_only = price_grid_frame();
        ask_only.best_bid = None;
        for row in &mut ask_only.rows {
            row.bid = None;
        }
        let grid = price_grid_layout(&ask_only).expect("ask-only depth keeps the provider grid");
        let idx_ask = grid.index_of_price(20_100).expect("201.00");
        assert_eq!(grid.price_at(idx_ask), Some(20_100));
        assert_eq!(grid.price_at(idx_ask + 1), Some(20_075));
        assert!(real_level_at_price(&ask_only, BookColumnSide::Bid, 20_075).is_none());

        let mut trade_only = price_grid_frame();
        trade_only.best_bid = None;
        trade_only.best_ask = None;
        trade_only.rows.clear();
        trade_only.traded_volumes = std::collections::BTreeMap::from([
            (20_025, AggressorTradeVolumes { buy: 0, sell: 5 }),
            (20_075, AggressorTradeVolumes { buy: 8, sell: 0 }),
        ]);
        let grid =
            price_grid_layout(&trade_only).expect("retained trades anchor the provider grid");
        let idx_hi = grid.index_of_price(20_075).expect("200.75");
        let idx_lo = grid.index_of_price(20_025).expect("200.25");
        assert_eq!(idx_lo, idx_hi + 2);
        assert_eq!(
            price_grid_visible_p90_trade_quantity(
                &trade_only.traded_volumes,
                grid,
                idx_hi..idx_lo + 1
            ),
            8
        );
    }

    #[test]
    fn missing_tick_metadata_uses_real_depth_lattice_for_presentation() {
        let mut frame = price_grid_frame();
        frame.price_increment = None;
        let grid = price_grid_layout(&frame).expect("real depth infers a presentation lattice");
        assert_eq!(grid.tick, 50);
        assert_eq!(frame.rows.len(), 2);

        // Retained trades are presentation annotations, not the authority for
        // rebuilding the depth lattice. An old off-lattice print must not force
        // a full retained-trade scan or collapse a healthy depth grid.
        frame
            .traded_volumes
            .insert(20_013, AggressorTradeVolumes { buy: 1, sell: 0 });
        assert_eq!(
            price_grid_layout(&frame)
                .expect("depth lattice survives retained trade noise")
                .tick,
            50
        );
    }

    #[test]
    fn insufficient_tick_evidence_falls_back_but_coarse_display_accepts_raw_levels() {
        let mut frame = price_grid_frame();
        frame.price_increment = None;
        frame.rows.truncate(1);
        frame.best_bid = None;
        frame.best_ask = None;
        frame.rows[0].ask = None;
        frame.traded_volumes.clear();
        assert!(price_grid_layout(&frame).is_none());

        let mut frame = price_grid_frame();
        frame.price_increment = Some(25);
        frame.rows[1].bid.as_mut().expect("bid").price = 19_949;
        let grid = price_grid_layout(&frame).expect("raw levels are grouped onto display ticks");
        assert_eq!(grid.tick, 25);
        assert_eq!(
            grouped_level_at_price(&frame, BookColumnSide::Bid, 19_925, grid.tick)
                .and_then(|level| level.quantity),
            Some(3)
        );
    }

    #[test]
    fn grouped_levels_sum_per_tick_and_an_ungroupable_level_empties_only_its_side() {
        let mut frame = price_grid_frame();
        let ask = frame.rows[0].ask.clone().expect("ask");
        let grouped = GroupedBookLevels::new(&frame, 50);
        assert_eq!(
            grouped.quantity(BookColumnSide::Ask, ask.price),
            ask.quantity,
            "one pass finds the level the per-row scan found"
        );

        // A bid that cannot be grouped onto the tick leaves every bid empty, as the scan
        // did, while asks still resolve.
        frame.rows[1].bid.as_mut().expect("bid").price = 0;
        let grouped = GroupedBookLevels::new(&frame, 50);
        let bid_price = frame.rows[0].bid.as_ref().expect("bid").price;
        assert_eq!(grouped.quantity(BookColumnSide::Bid, bid_price), None);
        assert_eq!(
            grouped.quantity(BookColumnSide::Ask, ask.price),
            ask.quantity
        );
    }

    #[test]
    fn sparse_real_level_lookup_handles_descending_bids_and_ascending_asks() {
        let mut frame = price_grid_frame();
        frame.rows[1].ask.as_mut().expect("ask").quantity = Some(99);
        assert_eq!(
            real_level_at_price(&frame, BookColumnSide::Bid, 19_950)
                .and_then(|level| level.quantity),
            Some(3)
        );
        assert_eq!(
            real_level_at_price(&frame, BookColumnSide::Ask, 20_150)
                .and_then(|level| level.quantity),
            Some(99)
        );
        assert!(real_level_at_price(&frame, BookColumnSide::Bid, 19_975).is_none());
        assert!(real_level_at_price(&frame, BookColumnSide::Ask, 20_025).is_none());

        let grid = price_grid_layout(&frame).expect("grid");
        let idx_20000 = grid.index_of_price(20_000).expect("200.00");
        // The 99-lot ask at 201.50 is outside this visible slice (201.00..=199.75), so
        // the visible 7-lot ask sets the visible scale.
        assert_eq!(
            price_grid_visible_p90_quantity(
                &GroupedBookLevels::new(&frame, grid.tick),
                grid,
                idx_20000 - 4..idx_20000 + 2
            ),
            7
        );
        assert!((visible_quantity_width(7, 7) - 1.0).abs() < f32::EPSILON);
        assert!((visible_quantity_width(3, 7) - (3.0 / 7.0)).abs() < 0.0001);
    }

    #[test]
    fn price_grid_runway_stops_at_the_positive_price_boundary() {
        let mut frame = price_grid_frame();
        frame.best_bid = Some(grid_level(50, 5));
        frame.best_ask = Some(grid_level(75, 7));
        frame.rows = vec![OrderBookRow {
            bid: Some(grid_level(50, 5)),
            ask: Some(grid_level(75, 7)),
        }];
        let grid = price_grid_layout(&frame).expect("low price still supports a grid");
        let idx_50 = grid.index_of_price(50).expect("50");
        assert_eq!(grid.price_at(idx_50), Some(50));
        assert_eq!(grid.price_at(idx_50 + 1), Some(25));
        assert_eq!(grid.price_at(idx_50 + 2), None);
    }

    #[test]
    fn delta_and_volume_columns_start_visible_and_persist_as_stable_bits() {
        let mut columns = OrderBookColumnVisibility::default();
        assert!(columns.is_visible(OrderBookColumn::Delta));
        assert!(columns.is_visible(OrderBookColumn::Volume));
        assert!(columns.is_offered(OrderBookColumn::Delta));
        assert!(columns.is_offered(OrderBookColumn::Volume));
        assert_eq!(columns.chosen_bits(), 0b11_0011_1110);

        assert!(columns.toggle(OrderBookColumn::Delta));
        assert!(columns.toggle(OrderBookColumn::Volume));
        assert_eq!(columns.chosen_bits(), 0b11_1110);
        let width = OrderBookColumn::ALL
            .into_iter()
            .filter(|column| columns.is_visible(*column))
            .map(|column| columns.width(column))
            .sum::<f32>();
        assert!((width - 1.0).abs() < 1e-6);

        let restored = OrderBookColumnVisibility::default().with_chosen_bits(columns.chosen_bits());
        assert_eq!(restored, columns);
        let queue_and_unknown = OrderBookColumnVisibility::default()
            .with_chosen_bits(OrderBookColumn::Queue.bit() | 1 << 15);
        assert_eq!(
            queue_and_unknown.chosen_bits(),
            OrderBookColumn::Queue.bit(),
            "unknown bits are dropped and an unoffered choice is kept"
        );
        assert!(!queue_and_unknown.is_visible(OrderBookColumn::Queue));
        assert!(matches!(
            column_alignment(OrderBookColumn::Delta),
            CellAlignment::Right
        ));
        assert!(matches!(
            column_alignment(OrderBookColumn::Volume),
            CellAlignment::Left
        ));
    }

    #[test]
    fn delta_and_volume_combine_both_aggressor_sides_of_a_price() {
        let volumes = AggressorTradeVolumes { buy: 12, sell: 5 };
        assert_eq!(price_delta(volumes), 7);
        assert_eq!(price_volume(volumes), 17);
        let sold = AggressorTradeVolumes { buy: 2, sell: 9 };
        assert_eq!(price_delta(sold), -7);
        assert_eq!(price_volume(sold), 11);
        let extreme = AggressorTradeVolumes {
            buy: i64::MAX,
            sell: i64::MIN,
        };
        assert_eq!(price_delta(extreme), i64::MAX, "delta saturates");
        assert_eq!(
            price_volume(AggressorTradeVolumes {
                buy: i64::MAX,
                sell: 1
            }),
            i64::MAX
        );

        // A grouped grid row reads its delta and volume from the grouped aggressor sides.
        let mut frame = price_grid_frame();
        frame.traded_volumes = BTreeMap::from([
            (101, AggressorTradeVolumes { buy: 4, sell: 1 }),
            (105, AggressorTradeVolumes { buy: 0, sell: 6 }),
            (110, AggressorTradeVolumes { buy: 2, sell: 0 }),
            (119, AggressorTradeVolumes { buy: 0, sell: 3 }),
        ]);
        let row_100 = grouped_trade_volumes_at_price(&frame.traded_volumes, 100, 10);
        let row_110 = grouped_trade_volumes_at_price(&frame.traded_volumes, 110, 10);
        assert_eq!((price_delta(row_100), price_volume(row_100)), (-7, 7));
        assert_eq!((price_delta(row_110), price_volume(row_110)), (3, 9));
    }

    #[test]
    fn volume_profile_peak_groups_rows_like_the_ladder_and_keeps_the_lower_price_on_a_tie() {
        let traded = BTreeMap::from([
            (101, AggressorTradeVolumes { buy: 4, sell: 1 }),
            (105, AggressorTradeVolumes { buy: 0, sell: 6 }),
            (110, AggressorTradeVolumes { buy: 2, sell: 0 }),
            (119, AggressorTradeVolumes { buy: 0, sell: 3 }),
        ]);
        assert_eq!(
            grouped_volume_peak(&traded, 10),
            Some(VolumeProfilePeak {
                price: 110,
                total: 9
            })
        );
        assert_eq!(
            grouped_volume_peak(&traded, 1),
            Some(VolumeProfilePeak {
                price: 105,
                total: 6
            })
        );
        let tie = BTreeMap::from([
            (100, AggressorTradeVolumes { buy: 5, sell: 0 }),
            (200, AggressorTradeVolumes { buy: 0, sell: 5 }),
        ]);
        assert_eq!(
            grouped_volume_peak(&tie, 1),
            Some(VolumeProfilePeak {
                price: 100,
                total: 5
            })
        );
        assert_eq!(grouped_volume_peak(&BTreeMap::new(), 1), None);

        let frame = price_grid_frame();
        assert_eq!(
            volume_profile_peak(&frame, effective_tick_size(&frame, None)),
            Some(VolumeProfilePeak {
                price: 20_025,
                total: 11
            }),
            "the frame's own grid tick groups the profile"
        );
    }

    #[test]
    fn imbalance_needs_the_ratio_on_a_price_that_traded_both_ways() {
        let at = |buy, sell| AggressorTradeVolumes { buy, sell };
        assert_eq!(
            trade_imbalance(at(9, 3), Some(3)),
            Some(TradeImbalance::Buyers)
        );
        assert_eq!(trade_imbalance(at(8, 3), Some(3)), None);
        assert_eq!(
            trade_imbalance(at(3, 9), Some(3)),
            Some(TradeImbalance::Sellers)
        );
        assert_eq!(
            trade_imbalance(at(4, 2), Some(2)),
            Some(TradeImbalance::Buyers)
        );
        assert_eq!(
            trade_imbalance(at(40, 0), Some(3)),
            None,
            "a price traded by one side only is not an imbalance"
        );
        assert_eq!(trade_imbalance(at(9, 3), None), None, "off");
        assert_eq!(
            trade_imbalance(at(i64::MAX, i64::MAX / 4), Some(3)),
            Some(TradeImbalance::Buyers),
            "the comparison cannot overflow"
        );
    }

    #[test]
    fn large_lot_threshold_counts_whole_units_at_the_quantity_scale() {
        assert!(is_large_lot(Some(50), 0, Some(50)));
        assert!(!is_large_lot(Some(49), 0, Some(50)));
        assert!(is_large_lot(Some(1_500), 3, Some(1)), "1.500 lots");
        assert!(!is_large_lot(Some(999), 3, Some(1)));
        assert!(!is_large_lot(Some(1_000_000), 0, None), "off");
        assert!(!is_large_lot(None, 0, Some(1)), "unknown size");
        assert!(
            !is_large_lot(Some(i64::MAX), 60, Some(1)),
            "an unrepresentable threshold"
        );
    }

    #[test]
    fn highlights_default_to_off_and_cycle_through_offered_choices() {
        let highlights = OrderBookHighlights::default();
        assert_eq!(highlights.imbalance_ratio(), None);
        assert_eq!(highlights.large_lot_quantity(), None);
        let ratios = std::iter::successors(Some(highlights), |current| {
            Some(current.with_next_imbalance_ratio())
        })
        .take(6)
        .map(OrderBookHighlights::imbalance_ratio)
        .collect::<Vec<_>>();
        assert_eq!(ratios, [None, Some(2), Some(3), Some(4), Some(5), None]);
        let lots = std::iter::successors(Some(highlights), |current| {
            Some(current.with_next_large_lot_quantity())
        })
        .take(11)
        .map(OrderBookHighlights::large_lot_quantity)
        .collect::<Vec<_>>();
        assert_eq!(
            lots,
            [
                None,
                Some(1),
                Some(5),
                Some(10),
                Some(25),
                Some(50),
                Some(100),
                Some(250),
                Some(500),
                Some(1_000),
                None
            ]
        );
        let chosen = OrderBookHighlights::from_choices(None, Some(250)).expect("offered choices");
        assert_eq!(chosen.imbalance_ratio(), None);
        assert_eq!(chosen.large_lot_quantity(), Some(250));
        assert_eq!(OrderBookHighlights::from_choices(Some(7), None), None);
        assert_eq!(OrderBookHighlights::from_choices(Some(3), Some(3)), None);
    }

    #[gpui::test]
    fn volume_profile_follows_the_installed_selection_and_its_retained_tape(
        cx: &mut gpui::TestAppContext,
    ) {
        let (view, cx) = cx.add_window_view(|_, _| ReadOnlyOrderBookView::new(AerisTheme::dark()));
        let first = price_grid_frame();
        view.update(cx, |view, view_cx| {
            view.install_frame(Arc::new(first.clone()), view_cx);
            assert_eq!(
                view.volume_peak,
                Some(VolumeProfilePeak {
                    price: 20_025,
                    total: 11
                })
            );
            view.toggle_column(OrderBookColumn::Volume, view_cx);
            assert_eq!(
                view.volume_peak, None,
                "a hidden Volume column computes nothing"
            );
            view.toggle_column(OrderBookColumn::Volume, view_cx);
            assert_eq!(
                view.volume_peak,
                Some(VolumeProfilePeak {
                    price: 20_025,
                    total: 11
                })
            );

            let mut next_selection = first.clone();
            next_selection.selection_generation += 1;
            next_selection.traded_volumes =
                BTreeMap::from([(20_050, AggressorTradeVolumes { buy: 1, sell: 0 })]);
            assert!(view.replace_frame(next_selection.clone(), view_cx));
            assert_eq!(
                view.volume_peak,
                Some(VolumeProfilePeak {
                    price: 20_050,
                    total: 1
                }),
                "nothing carries over from the previous selection"
            );
            let frame = view.frame().expect("installed frame");
            assert_eq!(
                price_delta(grouped_trade_volumes_at_price(
                    &frame.traded_volumes,
                    20_025,
                    25
                )),
                0
            );
            assert_eq!(
                price_delta(grouped_trade_volumes_at_price(
                    &frame.traded_volumes,
                    20_050,
                    25
                )),
                1
            );

            let mut session_reset = next_selection;
            session_reset.session_generation += 1;
            session_reset.traded_volumes.clear();
            assert!(view.replace_frame(session_reset, view_cx));
            assert_eq!(view.volume_peak, None, "a reset tape has no profile");

            view.clear(view_cx);
            assert_eq!(view.volume_peak, None);
        });
    }
}
