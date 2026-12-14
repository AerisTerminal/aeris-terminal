use super::{
    AerisChartView, FootprintDisplayMode, FootprintExtension, OrderFlowAggregation,
    OrderFlowApplyError, OrderFlowDefaultColors, OrderFlowSettings, OrderFlowStream,
    OrderFlowTapeChange, OrderFlowTrade, chart_color_hex,
};
use num_traits::ToPrimitive;

use aeris_charts_engine::{
    FootprintAggregationOptions, FootprintBarAggregation, FootprintCellMode,
    FootprintImbalanceOptions, FootprintTrade, FootprintVisualOptions, OrderFlowPresentation,
    OrderFlowPresentationOptions,
};

/// The product price series, the engine's first series, which the footprint replaces.
const PRODUCT_PRICE_SERIES: u32 = 0;

pub(super) struct OrderFlowChartState {
    identity: String,
    provider_generation: u64,
    aggregation: OrderFlowAggregation,
    tick_size_bits: u64,
    /// Newest applied print ordinal. Observation only; the host's
    /// Append/Replace decision never reads it.
    applied_through: Option<u64>,
    /// Set once a covering window is installed; an append requires it.
    window_installed: bool,
    pub(super) presentation: OrderFlowPresentation,
}

impl AerisChartView {
    #[must_use]
    pub fn order_flow_settings(&self) -> OrderFlowSettings {
        self.order_flow_settings
    }

    /// Sets the durable order-flow presentation. The drawn presentation is reconfigured in
    /// place, so its footprint history survives row and display changes. Returns whether the
    /// settings changed.
    pub fn set_order_flow_settings(&mut self, settings: OrderFlowSettings) -> bool {
        if self.order_flow_settings == settings {
            return false;
        }
        self.order_flow_settings = settings;
        self.reconfigure_order_flow();
        self.mark_user_state_changed();
        true
    }

    /// The colors the footprint draws where its settings leave a color unset, as `#RRGGBB`.
    #[must_use]
    pub fn order_flow_default_colors() -> OrderFlowDefaultColors {
        let footprint = FootprintVisualOptions::default();
        OrderFlowDefaultColors {
            delta_positive: chart_color_hex(footprint.positive_delta_color),
            delta_negative: chart_color_hex(footprint.negative_delta_color),
        }
    }

    /// Instrument ticks per footprint row currently drawn, resolving the automatic size.
    #[must_use]
    pub fn footprint_ticks_per_row(&self) -> Option<u32> {
        self.order_flow_state
            .as_ref()
            .filter(|state| state.presentation.footprint_series().is_some())
            .map(|state| state.presentation.ticks_per_row())
    }

    /// Returns the footprint to candle history when its trade tape is unavailable.
    pub fn clear_order_flow_trades(&mut self) {
        self.teardown_order_flow();
    }

    /// Whether the chart is currently showing or retaining an order-flow tape
    /// presentation that needs incoming trade-tape updates.
    #[must_use]
    pub fn follows_order_flow_trades(&self) -> bool {
        self.order_flow_presentation_requested() || self.order_flow_state.is_some()
    }

    /// Whether the chart requests an order-flow tape presentation but does not yet hold an
    /// installed covering tape window (for example on first enable or after a teardown).
    #[must_use]
    pub fn needs_order_flow_tape_window(&self) -> bool {
        self.order_flow_presentation_requested()
            && self
                .order_flow_state
                .as_ref()
                .is_none_or(|state| !state.window_installed)
    }

    /// Applies one incremental tape publication to the chart-owned footprint
    /// cache. The pane's order-flow presenter owns tape continuity from the
    /// runtime's `Reset`/`Append` stream: a [`OrderFlowTapeChange::ReplaceWindow`]
    /// installs the covering retained window, replacing the span it covers while
    /// bars older than the window are kept; an [`OrderFlowTapeChange::Append`]
    /// extends the installed window with prints newer than every applied print.
    ///
    /// Once drawn, the presentation keeps following the tape while no order-flow view is
    /// shown, so switching back to a footprint finds its history.
    ///
    /// # Errors
    /// Returns [`OrderFlowApplyError::AwaitingCoveringWindow`] when an append
    /// arrives before this stream's covering window is installed, and
    /// [`OrderFlowApplyError::Failed`] for invalid identity, aggregation,
    /// fixed-point projection, or chart resource exhaustion.
    pub fn apply_order_flow_trades(
        &mut self,
        stream: OrderFlowStream<'_>,
        trades: &[OrderFlowTrade],
        change: OrderFlowTapeChange,
    ) -> Result<(), OrderFlowApplyError> {
        if !self.order_flow_presentation_requested() && self.order_flow_state.is_none() {
            return Ok(());
        }
        let was_replaced = self.footprint_replaces_price_series();
        let had_state = self.order_flow_state.is_some();
        self.prepare_order_flow(stream, change)?;
        let configured_fresh = !had_state && self.order_flow_state.is_some();
        let converted = match trades
            .iter()
            .map(|trade| order_flow_trade(trade, stream.tick_size))
            .collect::<Result<Vec<_>, _>>()
        {
            Ok(converted) => converted,
            Err(error) => {
                if configured_fresh {
                    self.teardown_order_flow();
                }
                return Err(OrderFlowApplyError::Failed(error));
            }
        };
        let presentation = self
            .order_flow_state
            .as_ref()
            .map(|state| state.presentation)
            .ok_or_else(|| {
                OrderFlowApplyError::Failed("order-flow chart state was not configured".to_string())
            })?;
        let apply_result = match change {
            OrderFlowTapeChange::ReplaceWindow => self
                .engine
                .replace_order_flow_window(presentation, converted),
            OrderFlowTapeChange::Append => self
                .engine
                .update_order_flow_presentation(presentation, converted, true)
                .map(|_| ()),
        };
        if let Err(error) = apply_result {
            if configured_fresh {
                self.teardown_order_flow();
            }
            return Err(OrderFlowApplyError::Failed(error.to_string()));
        }
        let newest = trades.last().map(|trade| trade.ingestion_ordinal);
        if let Some(state) = self.order_flow_state.as_mut() {
            match change {
                OrderFlowTapeChange::ReplaceWindow => {
                    state.provider_generation = stream.provider_generation;
                    state.window_installed = true;
                    state.applied_through = newest;
                    self.invalidate_series_layout();
                }
                OrderFlowTapeChange::Append => {
                    // The engine invalidates only the updated layer on an append.
                    state.applied_through = state.applied_through.max(newest);
                }
            }
        }
        if self.footprint_replaces_price_series() != was_replaced {
            self.sync_primary_price_series();
        }
        Ok(())
    }

    fn prepare_order_flow(
        &mut self,
        stream: OrderFlowStream<'_>,
        change: OrderFlowTapeChange,
    ) -> Result<(), OrderFlowApplyError> {
        let OrderFlowStream {
            identity,
            provider_generation,
            aggregation,
            tick_size,
        } = stream;
        if identity.is_empty() || !tick_size.is_finite() || tick_size <= 0.0 {
            return Err(OrderFlowApplyError::Failed(
                "order-flow identity and tick size must be valid".to_string(),
            ));
        }
        if let Some(state) = &self.order_flow_state
            && (state.identity != identity
                || state.provider_generation > provider_generation
                || state.aggregation != aggregation)
        {
            return Err(OrderFlowApplyError::Failed(
                "order-flow tape identity changed without replacing the chart".to_string(),
            ));
        }
        // Refreshed provider metadata can correct the price increment of the
        // same instrument; footprint rows are keyed by it, so rebuild them.
        if self
            .order_flow_state
            .as_ref()
            .is_some_and(|state| state.tick_size_bits != tick_size.to_bits())
        {
            self.teardown_order_flow();
        }
        if change == OrderFlowTapeChange::Append
            && self.order_flow_state.as_ref().is_none_or(|state| {
                !state.window_installed || state.provider_generation != provider_generation
            })
        {
            return Err(OrderFlowApplyError::AwaitingCoveringWindow);
        }
        if self.order_flow_state.is_none() {
            self.configure_order_flow(identity, provider_generation, aggregation, tick_size)
                .map_err(OrderFlowApplyError::Failed)?;
        }
        Ok(())
    }

    /// The newest tape ordinal this chart applied for exactly this stream.
    /// Observation only: the host's Append/Replace decision never reads it.
    #[must_use]
    pub fn order_flow_applied_through(
        &self,
        identity: &str,
        provider_generation: u64,
        aggregation: OrderFlowAggregation,
        tick_size: f64,
    ) -> Option<u64> {
        self.order_flow_state
            .as_ref()
            .filter(|state| {
                state.identity == identity
                    && state.provider_generation == provider_generation
                    && state.aggregation == aggregation
                    && state.tick_size_bits == tick_size.to_bits()
            })
            .and_then(|state| state.applied_through)
    }

    fn configure_order_flow(
        &mut self,
        identity: &str,
        provider_generation: u64,
        aggregation: OrderFlowAggregation,
        tick_size: f64,
    ) -> Result<(), String> {
        let options = self.order_flow_presentation_options(FootprintAggregationOptions {
            tick_size,
            ticks_per_row: self.order_flow_settings.ticks_per_row,
            // Footprint bars share the price series' bar opens (weekly bars do not
            // open on the epoch's Thursday), so both presentations use one grid.
            bars: chart_aggregation(aggregation, self.product_bars.last_time())?,
            imbalance: FootprintImbalanceOptions::default(),
        });
        let presentation = self
            .engine
            .add_order_flow_presentation(identity, PRODUCT_PRICE_SERIES, options)
            .map_err(|error| error.to_string())?;
        self.order_flow_state = Some(OrderFlowChartState {
            identity: identity.to_string(),
            provider_generation,
            aggregation,
            tick_size_bits: tick_size.to_bits(),
            applied_through: None,
            window_installed: false,
            presentation,
        });
        self.link_footprint_history();
        Ok(())
    }

    /// Presents the product bars as placeholder clusters wherever the footprint has no tape, so
    /// history older than the retained trade tape stays a continuous candle-and-row grid instead
    /// of an empty pane. The engine owns the placeholder drawing; it draws them from the hidden
    /// product bars, because the shown price series is whitespace under a footprint. In
    /// live-only mode the footprint draws just the bars its tape covers.
    fn link_footprint_history(&mut self) {
        let Some(footprint) = self.footprint_series_id() else {
            return;
        };
        let history =
            (!self.order_flow_settings.live_only).then_some(self.product_series.price_bars);
        if self.engine.footprint_history_series(footprint) == history {
            return;
        }
        // An engine that cannot link the series simply draws no placeholders.
        if self
            .engine
            .set_footprint_history_series(footprint, history)
            .is_ok()
        {
            self.invalidate_series_frame();
        }
    }

    /// Brings the drawn presentation to the durable settings and chart type on its existing
    /// stream, keeping every footprint bar. A presentation the engine cannot reconfigure is
    /// removed and rebuilt from the next tape.
    pub(super) fn reconfigure_order_flow(&mut self) {
        let Some(stream) = self
            .order_flow_state
            .as_ref()
            .map(|state| state.presentation.trade_stream())
        else {
            return;
        };
        let Some(current) = self
            .engine
            .trade_stream(stream)
            .map(aeris_charts_engine::FootprintAggregator::options)
        else {
            self.teardown_order_flow();
            return;
        };
        let options = self.order_flow_presentation_options(FootprintAggregationOptions {
            ticks_per_row: self.order_flow_settings.ticks_per_row,
            ..current
        });
        let reconfigured = self.order_flow_state.as_mut().is_some_and(|state| {
            self.engine
                .reconfigure_order_flow_presentation(&mut state.presentation, options)
                .is_ok()
        });
        if reconfigured {
            self.link_footprint_history();
            self.invalidate_series_layout();
        } else {
            self.teardown_order_flow();
        }
    }

    fn order_flow_presentation_options(
        &self,
        aggregation: FootprintAggregationOptions,
    ) -> OrderFlowPresentationOptions {
        OrderFlowPresentationOptions {
            aggregation,
            visual: footprint_visual_options(self.order_flow_settings),
            show_footprint: self.chart_type == super::ChartType::Footprint,
        }
    }

    pub(super) fn teardown_order_flow(&mut self) {
        let was_replaced = self.footprint_replaces_price_series();
        let Some(state) = self.order_flow_state.take() else {
            return;
        };
        let _ = self
            .engine
            .remove_order_flow_presentation(state.presentation);
        if was_replaced {
            self.sync_primary_price_series();
        } else {
            self.invalidate_series_layout();
        }
    }

    /// Whether the footprint currently owns the primary price pane (replacing Series 0 with
    /// whitespace). Until footprint bars exist, after a failed apply, or after tearing down
    /// order flow, Series 0 keeps OHLC bars so the chart and price scale never collapse.
    pub(super) fn footprint_replaces_price_series(&self) -> bool {
        self.chart_type == super::ChartType::Footprint && self.has_footprint_bars()
    }

    /// The footprint series, which shares the product price legend row.
    pub(super) fn footprint_series_id(&self) -> Option<u32> {
        self.order_flow_state
            .as_ref()
            .and_then(|state| state.presentation.footprint_series())
    }

    /// Whether the footprint has received any trade tape to draw.
    pub(super) fn has_footprint_bars(&self) -> bool {
        self.footprint_series_id()
            .and_then(|id| self.engine.footprint_bar(id, 0))
            .is_some()
    }

    /// Whether the chart shows the footprint, the one presentation drawn from the trade tape.
    #[must_use]
    pub fn order_flow_presentation_requested(&self) -> bool {
        self.chart_type == super::ChartType::Footprint
    }
}

/// Footprint cells keep the engine's order-flow tokens, which both themes share.
fn footprint_visual_options(settings: OrderFlowSettings) -> FootprintVisualOptions {
    FootprintVisualOptions {
        cell_mode: cell_mode(settings.display_mode),
        show_naked_pocs: settings.footprint_extensions[FootprintExtension::NakedPocs],
        show_stacked_imbalance_zones: settings.footprint_extensions
            [FootprintExtension::StackedImbalanceZones],
        show_unfinished_auctions: settings.footprint_extensions
            [FootprintExtension::UnfinishedAuctions],
        show_extended_summary: settings.show_extended_summary,
        ..FootprintVisualOptions::default()
    }
}

fn chart_aggregation(
    aggregation: OrderFlowAggregation,
    price_bar_open_seconds: Option<f64>,
) -> Result<FootprintBarAggregation, String> {
    match aggregation {
        OrderFlowAggregation::TimeMicros(interval_micros) if interval_micros > 0 => {
            let anchor_micros = price_bar_open_seconds
                .map(|seconds| seconds * 1_000_000.0)
                .filter(|micros| micros.is_finite() && micros.abs() < 9.0e15)
                .and_then(|micros| micros.round().to_i64())
                .unwrap_or(0);
            Ok(FootprintBarAggregation::Time {
                interval_micros,
                anchor_micros,
            })
        }
        OrderFlowAggregation::Trades(trades_per_bar) if trades_per_bar > 0 => {
            Ok(FootprintBarAggregation::Trades { trades_per_bar })
        }
        OrderFlowAggregation::Volume(volume_per_bar)
            if volume_per_bar.is_finite() && volume_per_bar > 0.0 =>
        {
            Ok(FootprintBarAggregation::Volume { volume_per_bar })
        }
        _ => Err("order-flow aggregation must be finite and positive".to_string()),
    }
}

const fn cell_mode(mode: FootprintDisplayMode) -> FootprintCellMode {
    match mode {
        FootprintDisplayMode::VolumeProfile => FootprintCellMode::VolumeProfile,
        FootprintDisplayMode::BidAskProfile => FootprintCellMode::BidAskProfile,
        FootprintDisplayMode::DeltaProfile => FootprintCellMode::DeltaProfile,
        FootprintDisplayMode::DeltaVolumeSplit => FootprintCellMode::DeltaVolumeSplit,
        FootprintDisplayMode::BidAskBox => FootprintCellMode::BidAskBox,
        FootprintDisplayMode::VolumeBox => FootprintCellMode::VolumeBox,
    }
}

fn snap_order_flow_price(price: f64, tick_size: f64) -> Option<f64> {
    const MAX_EXACT_F64_INT: f64 = 9_007_199_254_740_991.0;
    let scaled = price / tick_size;
    if !scaled.is_finite() || scaled.abs() > MAX_EXACT_F64_INT {
        return None;
    }
    let snapped = scaled.round() * tick_size;
    snapped.is_finite().then_some(snapped)
}

fn order_flow_trade(trade: &OrderFlowTrade, tick_size: f64) -> Result<FootprintTrade, String> {
    if !trade.price.is_finite() || !trade.volume.is_finite() || trade.volume <= 0.0 {
        return Err("order-flow trade contains a non-finite price or volume".to_string());
    }
    let price = snap_order_flow_price(trade.price, tick_size).ok_or_else(|| {
        "order-flow trade price cannot be projected onto the tick grid".to_string()
    })?;
    Ok(FootprintTrade {
        timestamp_micros: trade.timestamp_micros,
        price,
        volume: trade.volume,
        aggressor: trade.aggressor,
        bid: None,
        ask: None,
        sequence: Some(trade.ingestion_ordinal),
        // Provider trade identifiers are opaque strings. Never hash them into
        // false numeric sequence/correction semantics.
        trade_id: None,
        conditions: 0,
        session_id: trade.session_id,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_footprint_display_mode_is_bid_ask_profile() {
        assert_eq!(
            FootprintDisplayMode::default(),
            FootprintDisplayMode::BidAskProfile
        );
        assert_eq!(
            OrderFlowSettings::default().display_mode,
            FootprintDisplayMode::BidAskProfile
        );
        assert_eq!(
            cell_mode(OrderFlowSettings::default().display_mode),
            FootprintCellMode::BidAskProfile
        );
    }

    #[test]
    fn footprint_time_bars_share_the_price_series_bar_opens() {
        const WEEK_MICROS: u64 = 7 * 24 * 60 * 60 * 1_000_000;
        // Monday 2026-09-21 00:00 UTC; the Unix epoch fell on a Thursday.
        let monday_open = 1_790_035_200.0;
        let FootprintBarAggregation::Time {
            interval_micros,
            anchor_micros,
        } = chart_aggregation(
            OrderFlowAggregation::TimeMicros(WEEK_MICROS),
            Some(monday_open),
        )
        .expect("weekly aggregation")
        else {
            panic!("time aggregation expected");
        };
        assert_eq!(interval_micros, WEEK_MICROS);
        assert_eq!(anchor_micros, 1_790_035_200_000_000);
        assert!(matches!(
            chart_aggregation(OrderFlowAggregation::TimeMicros(WEEK_MICROS), None),
            Ok(FootprintBarAggregation::Time {
                anchor_micros: 0,
                ..
            })
        ));
    }
}
