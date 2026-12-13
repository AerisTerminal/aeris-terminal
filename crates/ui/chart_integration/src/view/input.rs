//! GPUI listeners. Every interaction decision is made by the Aeris Charts input controller; this
//! module binds the shared GPUI adapter and turns the engine's host requests into product state.

use super::{
    AerisChartView, ChartContextKind, ChartContextRequest, ChartHostEvent, ChartSettingsRequest,
    Context, KeyDownEvent, ModifiersChangedEvent, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    PointerInteractionState, ScrollEvent, SelectionRemoval, SharedString, Window, px,
};
use aeris_charts_engine::{ChartContextMenu, ChartInputEvent, ChartRegion, PriceScaleTarget};
use aeris_charts_render_gpui::input::cursor_style;
#[cfg(feature = "diagnostics")]
use aeris_observability::diagnostic;
use gpui::{CursorStyle, KeyUpEvent, PinchEvent, Point};
use num_traits::ToPrimitive;

impl AerisChartView {
    /// Cancels transient pointer state before a host-owned modal occludes the chart.
    pub fn suspend_pointer_interaction(&mut self) {
        self.pointer_interaction = PointerInteractionState::Suspended;
        self.active_draft_order_drag = None;
        self.hovering_draft_order = false;
        self.engine.input_cancel();
    }

    /// Restores pointer handling after the host-owned modal has closed.
    pub fn resume_pointer_interaction(&mut self) {
        self.pointer_interaction = PointerInteractionState::Active;
        self.invalidate_series_frame();
    }

    fn pointer_suspended(&self) -> bool {
        self.pointer_interaction == PointerInteractionState::Suspended
    }

    /// The platform cursor for the engine's pointer feedback; inert while a host modal occludes
    /// the chart.
    pub(super) fn cursor_style(&self) -> CursorStyle {
        if self.pointer_suspended() {
            CursorStyle::Arrow
        } else if self.active_draft_order_drag.is_some() || self.hovering_draft_order {
            CursorStyle::ResizeUpDown
        } else {
            cursor_style(self.engine.input_cursor())
        }
    }

    fn pane_coords(&self, position: Point<gpui::Pixels>) -> (f64, f64) {
        let x = f64::from(f32::from(position.x - self.viewport_bounds.origin.x))
            - self.engine.pane_left;
        let y = f64::from(f32::from(position.y - self.viewport_bounds.origin.y));
        (x, y)
    }

    /// Returns the draggable draft order id when `(x, y)` hits its badge or horizontal line
    /// (excluding its `×` cancel button, which stays owned by the engine).
    fn draft_order_hit_at(&self, x: f64, y: f64) -> Option<String> {
        let draft_id = self.draggable_draft_order_id.as_deref()?;
        if self.engine.active_drawing_tool().is_some() {
            return None;
        }
        if let Some(hit) = self.engine.trading_hit_at(x, y) {
            if matches!(
                hit.kind,
                aeris_charts_engine::TradingHitKind::CancelButton
                    | aeris_charts_engine::TradingHitKind::TakeProfitButton
                    | aeris_charts_engine::TradingHitKind::StopLossButton
            ) {
                return None;
            }
            if hit.kind == aeris_charts_engine::TradingHitKind::OrderLine {
                return matches!(&hit.object, aeris_charts_engine::TradingObjectId::Order(id) if id.as_str() == draft_id)
                    .then(|| draft_id.to_string());
            }
        }
        if x < 0.0 || x > self.engine.pane_w {
            return None;
        }
        let snapshot = self.engine.trading_snapshot();
        let order = snapshot
            .orders
            .iter()
            .find(|order| order.id.as_str() == draft_id)?;
        let line_y = self.engine.series_price_to_coordinate(0, order.price)?;
        ((y - line_y).abs() <= 6.0).then(|| draft_id.to_string())
    }

    fn move_active_draft_order(&mut self, y_pane: f64, cx: &mut Context<Self>) {
        let Some((order_id, _)) = self.active_draft_order_drag.clone() else {
            return;
        };
        let Some(raw_price) = self.engine.series_coordinate_to_price(0, y_pane) else {
            return;
        };
        if !raw_price.is_finite() || raw_price <= 0.0 {
            return;
        }
        let mut snapshot = self.engine.trading_snapshot();
        let price = match snapshot
            .instrument
            .tick_size
            .filter(|tick| tick.is_finite() && *tick > 0.0)
        {
            Some(tick) => (raw_price / tick).round() * tick,
            None => raw_price,
        };
        if !price.is_finite() || price <= 0.0 {
            return;
        }
        if let Some(order) = snapshot
            .orders
            .iter_mut()
            .find(|order| order.id.as_str() == order_id)
        {
            if (order.price - price).abs() <= f64::EPSILON {
                return;
            }
            order.price = price;
            if self.engine.set_trading_snapshot(snapshot).is_ok() {
                self.invalidate_series_frame();
                cx.emit(ChartHostEvent::OrderDraftMoved { order_id, price });
                cx.notify();
            }
        }
    }

    /// Applies the engine's queued input events and returns the host requests among them, in
    /// order.
    pub(super) fn process_input_events(&mut self) -> Vec<ChartHostEvent> {
        let mut host_events = Vec::new();
        for event in self.engine.take_input_events() {
            match event {
                ChartInputEvent::ContextMenu(menu) => {
                    host_events.push(ChartHostEvent::ContextMenu(self.context_menu_request(menu)));
                }
                ChartInputEvent::DrawingSettingsRequested(id) => {
                    host_events.push(ChartHostEvent::Settings(ChartSettingsRequest::Drawing(id)));
                }
                // Terminal has no pane click, crosshair, drawing-created, delta-tooltip range, or
                // general-chart brush and legend subscribers, and the engine runs drawing text
                // editing through the GPUI input adapter.
                ChartInputEvent::Click { .. }
                | ChartInputEvent::DoubleClick { .. }
                | ChartInputEvent::CrosshairLeft
                | ChartInputEvent::TextEditorOpened(_)
                | ChartInputEvent::DrawingCreated(_)
                | ChartInputEvent::DeltaTooltipChanged
                | ChartInputEvent::GeneralBrushChanged
                | ChartInputEvent::GeneralLegendChanged => {}
                ChartInputEvent::RemoveSeries(series) => {
                    let removal = self.remove_series_selection(series);
                    if removal != SelectionRemoval::Protected {
                        self.engine.set_selected_series(None);
                    }
                    host_events.extend(removal.host_event());
                }
                ChartInputEvent::IndicatorRemoved(binding) => self.indicator_removed(binding),
                ChartInputEvent::VolumeProfileRemoved(id) => {
                    self.volume_profile_removed(id);
                    self.invalidate_series_layout();
                    self.mark_user_state_changed();
                }
                ChartInputEvent::HistoryChanged => {
                    host_events.extend(self.follow_history_changes());
                }
                ChartInputEvent::PanesResized => self.remember_pane_heights(),
                ChartInputEvent::ReplayChanged => {
                    host_events.push(ChartHostEvent::ReplayChanged);
                }
            }
        }
        host_events
    }

    fn context_menu_request(&self, menu: ChartContextMenu) -> ChartContextRequest {
        let kind = match menu.region {
            ChartRegion::PriceAxis {
                pane,
                target: PriceScaleTarget::Left,
            } => ChartContextKind::PriceAxis { pane, left: true },
            ChartRegion::PriceAxis {
                pane,
                target: PriceScaleTarget::Right,
            } => ChartContextKind::PriceAxis { pane, left: false },
            _ => ChartContextKind::Pane,
        };
        let copy_price = menu.context.and_then(|context| {
            self.engine
                .series_format_price(context.series.unwrap_or(0), context.price)
                .map(SharedString::from)
        });
        let origin = self.viewport_bounds.origin;
        let x = (menu.x + self.engine.pane_left)
            .to_f32()
            .unwrap_or_default();
        let y = menu.y.to_f32().unwrap_or_default();
        ChartContextRequest {
            position: Point::new(origin.x + px(x), origin.y + px(y)),
            kind,
            copy_price,
        }
    }

    /// Common tail of every listener: process engine requests, emit host requests, schedule
    /// deferred engine work, and repaint.
    pub(super) fn after_input(&mut self, cx: &mut Context<Self>) {
        self.emit_input_events(cx);
        self.schedule_input_wake(cx);
        cx.notify();
    }

    /// Emits the host requests the engine queued, including those a frame's input tick raised
    /// (bar replay playback steps happen there, with no listener to carry them).
    pub(super) fn emit_input_events(&mut self, cx: &mut Context<Self>) {
        for event in self.process_input_events() {
            cx.emit(event);
        }
    }

    /// Replaces the pending wake with one at the engine's next input deadline, if any.
    pub(super) fn schedule_input_wake(&mut self, cx: &mut Context<Self>) {
        let Some(deadline) = self.engine.input_wake_deadline_ms().map(f64::to_bits) else {
            self.input_wake = None;
            return;
        };
        if self
            .input_wake
            .as_ref()
            .is_some_and(|(armed, _)| *armed == deadline)
        {
            return;
        }
        self.input_wake = self.input.wake_delay(&self.engine).map(|delay| {
            let wake = cx.spawn(async move |chart, cx| {
                cx.background_executor().timer(delay).await;
                let _ = chart.update(cx, |chart, chart_cx| {
                    chart.input_wake = None;
                    chart_cx.notify();
                });
            });
            (deadline, wake)
        });
    }

    pub(super) fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.stop_propagation();
        if self.pointer_suspended() {
            return;
        }
        #[cfg(feature = "diagnostics")]
        if self.diagnostics.live_evidence_enabled && self.diagnostics.live_evidence_mouse_downs < 8
        {
            self.diagnostics.live_evidence_mouse_downs =
                self.diagnostics.live_evidence_mouse_downs.saturating_add(1);
            let x: f32 = event.position.x.into();
            let y: f32 = event.position.y.into();
            diagnostic!("AERIS_CHART_MOUSE_DOWN {{\"x\":{x},\"y\":{y}}}");
        }
        if let Some(focus_handle) = &self.focus_handle {
            window.focus(focus_handle, cx);
        }
        self.clear_active_legend_item();
        cx.emit(ChartHostEvent::Activate);
        if event.button == gpui::MouseButton::Left {
            self.action_menu_origin = event.position;
            let (x, y) = self.pane_coords(event.position);
            if let Some(order_id) = self.draft_order_hit_at(x, y)
                && let Some(order) = self
                    .engine
                    .trading_snapshot()
                    .orders
                    .into_iter()
                    .find(|order| order.id.as_str() == order_id)
            {
                self.active_draft_order_drag = Some((order_id, order.price));
                self.hovering_draft_order = true;
                cx.notify();
                return;
            }
        }
        self.input.mouse_down(&mut self.engine, event);
        self.after_input(cx);
    }

    pub(super) fn on_context_menu(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.stop_propagation();
        if self.pointer_suspended() {
            return;
        }
        if let Some(focus_handle) = &self.focus_handle {
            window.focus(focus_handle, cx);
        }
        self.clear_active_legend_item();
        cx.emit(ChartHostEvent::Activate);
        self.input.context_menu(&mut self.engine, event);
        self.after_input(cx);
    }

    pub(super) fn on_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.pointer_suspended() {
            return;
        }
        let (x, y) = self.pane_coords(event.position);
        if self.active_draft_order_drag.is_some() {
            self.move_active_draft_order(y, cx);
            return;
        }
        let hovering = self.draft_order_hit_at(x, y).is_some();
        if hovering != self.hovering_draft_order {
            self.hovering_draft_order = hovering;
        }
        self.input.mouse_move(&mut self.engine, event);
        self.after_input(cx);
    }

    pub(super) fn on_mouse_up(
        &mut self,
        event: &MouseUpEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.pointer_suspended() {
            return;
        }
        if let Some((order_id, initial_price)) = self.active_draft_order_drag.take() {
            let price = self
                .engine
                .trading_snapshot()
                .orders
                .iter()
                .find(|order| order.id.as_str() == order_id)
                .map(|order| order.price);
            if let Some(price) = price
                && (price - initial_price).abs() > f64::EPSILON
            {
                cx.emit(ChartHostEvent::OrderDraftCommitted { order_id, price });
            }
            cx.stop_propagation();
            cx.notify();
            return;
        }
        self.input.mouse_up(&mut self.engine, event);
        cx.stop_propagation();
        self.after_input(cx);
    }

    /// GPUI dispatches `on_mouse_up_out` whenever this hitbox is not hovered, which includes a
    /// release inside the chart while an Aeris menu occludes it. Only a release geometrically
    /// outside the chart is a lost release; the window keeps receiving it.
    pub(super) fn on_mouse_up_out(
        &mut self,
        event: &MouseUpEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.pointer_suspended() || !self.release_outside_chart(event.position) {
            return;
        }
        if self.active_draft_order_drag.take().is_some() {
            self.hovering_draft_order = false;
            cx.notify();
            return;
        }
        self.input.mouse_up(&mut self.engine, event);
        self.after_input(cx);
    }

    /// Whether a release lies outside the chart canvas, with the same edge rule GPUI hitboxes use.
    pub(super) fn release_outside_chart(&self, position: Point<gpui::Pixels>) -> bool {
        !self.viewport_bounds.contains(&position)
    }

    pub(super) fn window_activation_changed(&mut self, active: bool) -> bool {
        if !self
            .input
            .window_activation_changed(&mut self.engine, active)
        {
            return false;
        }
        self.active_draft_order_drag = None;
        self.hovering_draft_order = false;
        true
    }

    pub(super) fn on_pointer_left(&mut self, cx: &mut Context<Self>) {
        self.hovering_draft_order = false;
        self.input.hover_changed(&mut self.engine, false);
        self.after_input(cx);
    }

    pub(super) fn on_scroll_wheel(
        &mut self,
        event: &ScrollEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.pointer_suspended() {
            return;
        }
        if self.input.scroll_wheel(&mut self.engine, event) {
            cx.stop_propagation();
            self.after_input(cx);
        }
    }

    /// Trackpad pinch zooms around the pinch point; the engine owns the anchor rule.
    pub(super) fn on_pinch(
        &mut self,
        event: &PinchEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.pointer_suspended() {
            return;
        }
        if self.input.pinch(&mut self.engine, event) {
            cx.stop_propagation();
            self.after_input(cx);
        }
    }

    pub(super) fn on_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.pointer_suspended() {
            return;
        }
        let cleared_legend = event.keystroke.key == "escape" && self.clear_active_legend_item();
        let editing = self.engine.drawing_text_edit().is_some();
        let handled = self.input.key_down(&mut self.engine, event, cx);
        if handled || cleared_legend {
            if editing {
                window.prevent_default();
            }
            cx.stop_propagation();
        }
        // An unconsumed key can still change the chart: Escape always drops hover.
        if handled || cleared_legend || self.engine.frame_pending() {
            self.after_input(cx);
        }
    }

    pub(super) fn on_key_up(
        &mut self,
        event: &KeyUpEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.input.key_up(&mut self.engine, event) {
            cx.stop_propagation();
            self.after_input(cx);
        }
    }

    pub(super) fn on_modifiers_changed(
        &mut self,
        event: &ModifiersChangedEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.pointer_suspended() {
            return;
        }
        self.input.modifiers_changed(&mut self.engine, event);
        self.after_input(cx);
    }
}
