//! The order quantity a surface's order controls share: the order ticket's quantity field and
//! the Buy / quantity / Sell bar under the chart's symbol legend, with its quantity menu. The
//! quantity itself stays in the surface's order entry; this module only edits and shows it.

use super::order_ticket::trade_variant;
use super::*;
use aeris_desktop::trading::{
    MAXIMUM_ORDER_QUANTITY, MAXIMUM_ORDER_QUANTITY_DECIMALS, OrderQuantity,
};
use aeris_localization::{tr, trading};
use gpui::{anchored, deferred};

/// The quantities the chart's quantity menu offers under its custom field.
pub(super) const QUANTITY_PRESETS: [u64; 8] = [1, 2, 3, 5, 10, 15, 20, 25];

pub(super) fn cursor_quantities(current: OrderQuantity) -> Vec<OrderQuantity> {
    std::iter::once(current)
        .chain(
            QUANTITY_PRESETS
                .into_iter()
                .filter_map(OrderQuantity::whole)
                .filter(|&preset| preset != current),
        )
        .collect()
}
const QUANTITY_MENU_WIDTH: f32 = 168.0;
const QUANTITY_FIELD_HEIGHT: f32 = 28.0;
const TRADE_BAR_BUTTON_WIDTH: f32 = 56.0;
/// Keeps the quantity menu clear of the window edges when it has to slide inside.
const QUANTITY_MENU_WINDOW_MARGIN: f32 = 8.0;

#[derive(Clone, Copy, Eq, PartialEq)]
enum QuantityMenu {
    Closed,
    Editing,
    Invalid,
}

/// The editing state of the surface's quantity controls.
pub(super) struct OrderQuantityControls {
    ticket_input: Entity<InputState>,
    /// The ticket field holds text that is not a valid quantity; the order entry keeps the
    /// last valid one until the field is corrected or left.
    ticket_invalid: bool,
    menu_input: Entity<InputState>,
    menu: QuantityMenu,
    /// Window bounds of the chart bar's quantity trigger from the latest prepaint.
    menu_trigger: Option<Bounds<Pixels>>,
}

impl OrderQuantityControls {
    pub(super) fn new(quantity: OrderQuantity, window: &mut Window, cx: &mut App) -> Self {
        let ticket_input = cx.new(|input_cx| InputState::new(window, input_cx));
        ticket_input.update(cx, |input, input_cx| {
            input.set_text_align(gpui::TextAlign::Right, input_cx);
            input.set_value(quantity.to_string(), window, input_cx);
        });
        let menu_input = cx.new(|input_cx| {
            InputState::new(window, input_cx).placeholder(tr!(trading::CUSTOM_QUANTITY))
        });
        Self {
            ticket_input,
            ticket_invalid: false,
            menu_input,
            menu: QuantityMenu::Closed,
            menu_trigger: None,
        }
    }

    /// The ticket field holds text that is not a valid quantity.
    pub(super) const fn ticket_invalid(&self) -> bool {
        self.ticket_invalid
    }
    pub(super) const fn menu_invalid(&self) -> bool {
        matches!(self.menu, QuantityMenu::Invalid)
    }

    pub(super) const fn menu_open(&self) -> bool {
        !matches!(self.menu, QuantityMenu::Closed)
    }
}

#[cfg(test)]
impl OrderQuantityControls {
    pub(super) const fn ticket_input(&self) -> &Entity<InputState> {
        &self.ticket_input
    }

    pub(super) const fn menu_input(&self) -> &Entity<InputState> {
        &self.menu_input
    }
}

/// Routes the quantity fields' edits to their surface.
pub(super) fn subscribe_order_quantity_inputs(
    surface: &Entity<WorkspaceSurface>,
    window: &mut Window,
    cx: &mut App,
) {
    let (ticket_input, menu_input) = {
        let controls = &surface.read(cx).order_quantity;
        (controls.ticket_input.clone(), controls.menu_input.clone())
    };
    let ticket_surface = surface.downgrade();
    window
        .subscribe(
            &ticket_input,
            cx,
            move |_, event: &InputEvent, window, cx| {
                let Some(ticket_surface) = ticket_surface.upgrade() else {
                    return;
                };
                ticket_surface.update(cx, |surface, surface_cx| match event {
                    InputEvent::Change => surface.apply_ticket_quantity_text(surface_cx),
                    // Leaving or submitting the field shows the quantity orders will use.
                    InputEvent::PressEnter { .. } | InputEvent::Blur => {
                        surface.show_order_quantity_in_ticket(window, surface_cx);
                    }
                    InputEvent::Focus => {}
                });
            },
        )
        .detach();
    let menu_surface = surface.downgrade();
    window
        .subscribe(&menu_input, cx, move |_, event: &InputEvent, window, cx| {
            let Some(menu_surface) = menu_surface.upgrade() else {
                return;
            };
            menu_surface.update(cx, |surface, surface_cx| match event {
                InputEvent::Change => {
                    if surface.order_quantity.menu_invalid() {
                        surface.order_quantity.menu = QuantityMenu::Editing;
                        surface_cx.notify();
                    }
                }
                InputEvent::PressEnter { .. } => {
                    surface.submit_order_quantity_menu(window, surface_cx);
                }
                InputEvent::Focus | InputEvent::Blur => {}
            });
        })
        .detach();
}

impl WorkspaceSurface {
    /// Sets the quantity every order control on this surface sends.
    pub(super) fn set_order_quantity(
        &mut self,
        quantity: OrderQuantity,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.trading_pnl.order_entry.quantity = quantity;
        self.show_order_quantity_in_ticket(window, cx);
        self.sync_chart_limit_draft(cx);
    }

    fn show_order_quantity_in_ticket(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let quantity = self.trading_pnl.order_entry.quantity;
        self.order_quantity.ticket_invalid = false;
        let input = self.order_quantity.ticket_input.clone();
        if OrderQuantity::parse(input.read(cx).value().as_ref()) != Some(quantity) {
            input.update(cx, |input, input_cx| {
                input.set_value(quantity.to_string(), window, input_cx);
            });
        }
        cx.notify();
    }

    pub(super) fn apply_ticket_quantity_text(&mut self, cx: &mut Context<Self>) {
        let text = self.order_quantity.ticket_input.read(cx).value();
        match OrderQuantity::parse(text.as_ref()) {
            Some(quantity) => {
                self.trading_pnl.order_entry.quantity = quantity;
                self.order_quantity.ticket_invalid = false;
                self.sync_chart_limit_draft(cx);
            }
            // An emptied field is mid-edit, not an error yet.
            None => self.order_quantity.ticket_invalid = !text.trim().is_empty(),
        }
        cx.notify();
    }

    pub(super) fn toggle_order_quantity_menu(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.order_quantity.menu_open() {
            self.close_order_quantity_menu(window, cx);
            return;
        }
        self.order_quantity.menu = QuantityMenu::Editing;
        self.order_quantity
            .menu_input
            .update(cx, |input, input_cx| {
                input.set_value("", window, input_cx);
                input.focus(window, input_cx);
            });
        cx.notify();
    }

    pub(super) fn close_order_quantity_menu(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.order_quantity.menu_open() {
            return;
        }
        self.order_quantity.menu = QuantityMenu::Closed;
        self.focus_keyboard(window, cx);
        cx.notify();
    }

    fn choose_order_quantity(
        &mut self,
        quantity: OrderQuantity,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_order_quantity(quantity, window, cx);
        self.close_order_quantity_menu(window, cx);
    }

    pub(super) fn submit_order_quantity_menu(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.order_quantity.menu_open() {
            return;
        }
        let text = self.order_quantity.menu_input.read(cx).value();
        if let Some(quantity) = OrderQuantity::parse(text.as_ref()) {
            self.choose_order_quantity(quantity, window, cx);
        } else {
            self.order_quantity.menu = QuantityMenu::Invalid;
            cx.notify();
        }
    }

    /// Records where the chart bar's quantity trigger is, so its menu opens under it.
    fn record_order_quantity_trigger(&mut self, bounds: Bounds<Pixels>, cx: &mut Context<Self>) {
        if self.order_quantity.menu_trigger == Some(bounds) {
            return;
        }
        self.order_quantity.menu_trigger = Some(bounds);
        if self.order_quantity.menu_open() {
            cx.notify();
        }
    }
}

/// The order ticket's editable quantity, drawn inside the ticket's own field frame.
pub(super) fn ticket_quantity_field(controls: &OrderQuantityControls) -> impl IntoElement + use<> {
    Input::new(&controls.ticket_input)
        .appearance(false)
        .bordered(false)
        .flex_1()
}

/// The Buy / quantity / Sell bar the chart shows under its symbol legend. It reads the
/// surface's order entry and order book each frame and sends through the same market-order
/// path as the order ticket.
pub(super) struct ChartTradeBar {
    surface: WeakEntity<WorkspaceSurface>,
}

/// Puts the surface's trade bar under the symbol legend of a chart the surface now shows,
/// unless the chart trade buttons are turned off.
pub(super) fn attach_chart_trade_bar(
    chart: &Entity<AerisChartView>,
    cx: &mut Context<WorkspaceSurface>,
) {
    let surface = cx.weak_entity();
    let chart = chart.clone();
    // The surface is mid-update here, so its preference is read once that update ends.
    cx.defer(move |cx| {
        if let Some(surface) = surface.upgrade() {
            surface.update(cx, |surface, surface_cx| {
                surface.show_chart_trade_bar(&chart, surface_cx);
            });
        }
    });
}

impl WorkspaceSurface {
    /// Shows or hides the trade bar on this surface's chart and remembers the choice.
    pub(super) fn set_chart_trade_buttons(
        &mut self,
        visibility: chart_chrome::ChromeVisibility,
        cx: &mut Context<Self>,
    ) {
        self.chart_chrome.chart_trade_buttons = visibility;
        if let Some(chart) = self.chart.clone() {
            self.show_chart_trade_bar(&chart, cx);
        }
    }

    fn show_chart_trade_bar(&self, chart: &Entity<AerisChartView>, cx: &mut Context<Self>) {
        let trade_bar = self.chart_chrome.chart_trade_buttons.shown().then(|| {
            let surface = cx.entity();
            gpui::AnyView::from(cx.new(|bar_cx| {
                // The bar draws from surface state inside the chart's cached view, so it
                // repaints whenever that surface changes.
                bar_cx
                    .observe(&surface, |_, _, bar_cx| bar_cx.notify())
                    .detach();
                ChartTradeBar {
                    surface: surface.downgrade(),
                }
            }))
        });
        chart.update(cx, |chart, chart_cx| {
            chart.set_legend_accessory(trade_bar);
            chart_cx.notify();
        });
    }
}

impl Render for ChartTradeBar {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(surface) = self.surface.upgrade() else {
            return div().into_any_element();
        };
        let state = surface.read(cx);
        let theme = state
            .chart
            .as_ref()
            .map_or(state.theme, |chart| chart.read(cx).canvas_overlay_theme());
        let trading = &state.trading_pnl;
        let product = state.product.clone();
        let account = trading
            .order_entry
            .selected_account_id
            .as_ref()
            .map(|id| id.as_str().to_string());
        // A replaying chart shows past prices, so its bar trades the replay's own session
        // instead of the account.
        let replaying = state.bar_replay_on(cx);
        let ready = product.is_some()
            && !state.recording_replay_on()
            && (replaying
                || (account.is_some() && state.selected_account_lock_reason(cx).is_none()));
        let order = MarketOrderTarget {
            surface: surface.clone(),
            product,
            account,
            quantity: trading.order_entry.quantity,
            ready,
        };
        div()
            .flex()
            .items_center()
            .gap_1()
            .child(trade_bar_order_button(
                "chart_trade_buy",
                tr!(trading::BUY_ACTION),
                aeris_trading::OrderSide::Buy,
                &order,
                &theme,
            ))
            .child(quantity_trigger(
                surface.clone(),
                order.quantity,
                state.order_quantity.menu_open(),
                &theme,
            ))
            .child(trade_bar_order_button(
                "chart_trade_sell",
                tr!(trading::SELL_ACTION),
                aeris_trading::OrderSide::Sell,
                &order,
                &theme,
            ))
            .into_any_element()
    }
}

/// What a bar order sends, captured at render like the order ticket's buttons.
struct MarketOrderTarget {
    surface: Entity<WorkspaceSurface>,
    product: Option<InstallProviderInstrument>,
    account: Option<String>,
    quantity: OrderQuantity,
    ready: bool,
}

fn trade_bar_order_button(
    id: &'static str,
    label: &'static str,
    side: aeris_trading::OrderSide,
    order: &MarketOrderTarget,
    theme: &AerisTheme,
) -> impl IntoElement + use<> {
    let product = order.product.clone();
    let surface = order.surface.clone();
    let account = order.account.clone();
    let quantity = order.quantity;
    div().w(px(TRADE_BAR_BUTTON_WIDTH)).child(
        Button::new(id, theme)
            .debug_selector(|| id.into())
            .variant(trade_variant(side))
            .button_size(ButtonSize::Sm)
            .full_width()
            .label(label)
            .disabled(!order.ready)
            .on_click(move |_, _, cx| {
                // Checked at the click: a bar drawn before replay started must not send an
                // account order from a chart that now shows the past.
                if surface.read(cx).recording_replay_on() {
                    surface.read(cx).refuse_recording_replay_order();
                } else if surface.read(cx).bar_replay_on(cx) {
                    surface.update(cx, |surface, surface_cx| {
                        surface.place_bar_replay_market_order(side, quantity, surface_cx);
                    });
                } else if let Some(product) = product.as_ref() {
                    let service = surface.read(cx).lifecycle.trading().clone();
                    let feedback = surface.read(cx).lifecycle.trading_feedback().clone();
                    let pane = surface.read(cx).trading_pane_token.clone();
                    let template_id = match surface.read(cx).order_template_choice(cx).template_id()
                    {
                        Ok(template_id) => template_id,
                        Err(reason) => {
                            feedback.record_for_pane(&pane, Err(reason.to_string()));
                            return;
                        }
                    };
                    aeris_desktop::trading::dispatch_simulated_selected_order(
                        &service,
                        &feedback,
                        product,
                        aeris_desktop::trading::SimulatedOrderSelection {
                            entry: aeris_desktop::trading::OrderEntry {
                                side,
                                account_key: account.clone(),
                                quantity,
                                order_type: aeris_trading::OrderType::Market,
                                time_in_force: aeris_trading::TimeInForce::Day,
                            },
                            template_id,
                        },
                        &pane,
                        cx,
                    );
                }
            }),
    )
}

fn quantity_trigger(
    surface: Entity<WorkspaceSurface>,
    quantity: OrderQuantity,
    open: bool,
    theme: &AerisTheme,
) -> impl IntoElement + use<> {
    let bounds_surface = surface.clone();
    div()
        .relative()
        .flex_none()
        .child(
            canvas(
                move |bounds, _, cx| {
                    bounds_surface.update(cx, |surface, surface_cx| {
                        surface.record_order_quantity_trigger(bounds, surface_cx);
                    });
                },
                |_, (), _, _| {},
            )
            .absolute()
            .inset_0(),
        )
        .child(
            Button::new("chart_trade_quantity", theme)
                .variant(ButtonVariant::Default)
                .button_size(ButtonSize::Sm)
                .trigger()
                .open(open)
                .aria_label(tr!(trading::ORDER_QUANTITY_ARIA))
                .label(quantity.to_string())
                .caret(header_icon(HugeIcon::ChevronDown))
                .on_click(move |_, window, cx| {
                    surface.update(cx, |surface, surface_cx| {
                        surface.toggle_order_quantity_menu(window, surface_cx);
                    });
                }),
        )
}

/// The quantity menu's validation message: the exact quantity bound and its decimal limit.
fn quantity_invalid_message() -> String {
    tr!(
        trading::QUANTITY_INVALID,
        max = super::market_screener::grouped_decimal(&MAXIMUM_ORDER_QUANTITY.to_string()),
        decimals = MAXIMUM_ORDER_QUANTITY_DECIMALS
    )
}

fn quantity_menu_header(
    surface_entity: &Entity<WorkspaceSurface>,
    controls: &OrderQuantityControls,
    theme: &AerisTheme,
) -> Div {
    let submit = surface_entity.clone();
    let mut header = div().flex().flex_col().gap_1().p_1().child(
        div()
            .flex()
            .items_center()
            .gap_1()
            .child(
                div().flex_1().h(px(QUANTITY_FIELD_HEIGHT)).flex().child(
                    Input::new(&controls.menu_input)
                        .platform(theme)
                        .invalid(controls.menu_invalid())
                        .flex_1(),
                ),
            )
            .child(
                Button::new("chart_trade_quantity_apply", theme)
                    .variant(ButtonVariant::Primary)
                    .label(tr!(trading::SET_QUANTITY))
                    .on_click(move |_, window, cx| {
                        submit.update(cx, |surface, surface_cx| {
                            surface.submit_order_quantity_menu(window, surface_cx);
                        });
                    }),
            ),
    );
    if controls.menu_invalid() {
        header = header.child(
            div()
                .px_1()
                .text_xs()
                .text_color(gpui_color(theme.colors.danger))
                .child(quantity_invalid_message()),
        );
    }
    header
}

/// The open quantity menu of a pane's chart bar: a custom field above the preset quantities.
/// It renders beside the chart rather than inside it, so typing in its field never reaches
/// chart keyboard input.
pub(super) fn order_quantity_menu_layer(
    surface_entity: &Entity<WorkspaceSurface>,
    surface: &WorkspaceSurface,
    theme: &AerisTheme,
) -> Option<AnyElement> {
    let controls = &surface.order_quantity;
    if !controls.menu_open() {
        return None;
    }
    let trigger = controls.menu_trigger?;
    let quantity = surface.trading_pnl.order_entry.quantity;
    let header = quantity_menu_header(surface_entity, controls, theme);
    let panel = MenuPanel::new("chart_trade_quantity_menu", MenuPlacement::InFlow, theme)
        .width(px(QUANTITY_MENU_WIDTH))
        .animate_from(PopupAnimationOrigin::TOP_LEFT)
        .header(header)
        .children(QUANTITY_PRESETS.into_iter().filter_map(|preset| {
            let choose = surface_entity.clone();
            let preset_quantity = OrderQuantity::whole(preset)?;
            Some(
                MenuRow::compact(
                    ("chart_trade_quantity_preset", preset),
                    preset.to_string(),
                    theme,
                )
                .checked(quantity == preset_quantity)
                .on_click(move |_, window, cx| {
                    choose.update(cx, |surface, surface_cx| {
                        surface.choose_order_quantity(preset_quantity, window, surface_cx);
                    });
                }),
            )
        }));
    let dismiss = surface_entity.clone();
    let escape = surface_entity.clone();
    let menu = div()
        .id("chart_trade_quantity_menu_layer")
        // A press on the trigger toggles the menu itself; any other press outside closes it.
        .on_mouse_down_out(move |event, window, cx| {
            dismiss.update(cx, |surface, surface_cx| {
                if surface
                    .order_quantity
                    .menu_trigger
                    .is_some_and(|trigger| trigger.contains(&event.position))
                {
                    return;
                }
                surface.close_order_quantity_menu(window, surface_cx);
            });
        })
        .on_key_down(move |event, window, cx| {
            if event.keystroke.key == "escape" {
                escape.update(cx, |surface, surface_cx| {
                    surface.close_order_quantity_menu(window, surface_cx);
                });
                cx.stop_propagation();
            }
        })
        .child(panel);
    Some(
        deferred(
            anchored()
                .position(point(trigger.left(), trigger.bottom() + ANCHOR_GAP))
                .snap_to_window_with_margin(px(QUANTITY_MENU_WINDOW_MARGIN))
                .child(menu),
        )
        .into_any_element(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_defaults_to_panel_quantity_without_duplicates() {
        for value in ["1", "10", "1000", "0.025"] {
            let current = OrderQuantity::parse(value).expect("valid fixture quantity");
            let choices = cursor_quantities(current);
            assert_eq!(choices[0], current);
            assert_eq!(choices.iter().filter(|&&q| q == current).count(), 1);
            for preset in QUANTITY_PRESETS {
                assert!(choices.contains(&OrderQuantity::whole(preset).expect("valid preset")));
            }
        }
    }

    #[test]
    fn every_preset_is_an_accepted_quantity() {
        for preset in QUANTITY_PRESETS {
            assert_eq!(
                OrderQuantity::parse(&preset.to_string()),
                OrderQuantity::whole(preset)
            );
            assert!(OrderQuantity::whole(preset).is_some());
        }
    }
}
