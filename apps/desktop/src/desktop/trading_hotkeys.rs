//! Keyboard trading: the held-key guard and the order confirmation that one-click trading skips.
//! Drawing, panel and cursor orders share the confirmation. While the active chart replays,
//! orders, cancels and flattens trade
//! the replay's session instead of the account; the kill switch still locks every account.

use super::chart_chrome::TradingShortcutMode;
use super::*;
use aeris_localization::{panels, tr, trading};
use std::fmt::Write as _;

/// A trading command sent by a shortcut or the command palette.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum TradingHotkey {
    BuyMarket,
    SellMarket,
    CancelAll,
    FlattenAccount,
    KillSwitch,
}

impl TradingHotkey {
    fn confirm_label(self) -> &'static str {
        match self {
            Self::BuyMarket => tr!(trading::BUY_ACTION),
            Self::SellMarket => tr!(trading::SELL_ACTION),
            Self::CancelAll => tr!(trading::HOTKEY_CANCEL_ORDERS),
            Self::FlattenAccount => tr!(trading::HOTKEY_FLATTEN),
            Self::KillSwitch => tr!(trading::HOTKEY_LOCK_ACCOUNTS),
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::BuyMarket => tr!(trading::TITLE_BUY_MARKET),
            Self::SellMarket => tr!(trading::TITLE_SELL_MARKET),
            Self::CancelAll => tr!(trading::TITLE_CANCEL_ALL),
            Self::FlattenAccount => tr!(trading::TITLE_FLATTEN_ACCOUNT),
            Self::KillSwitch => tr!(trading::TITLE_LOCK_EVERY_ACCOUNT),
        }
    }

    /// Orders open risk; the other commands only remove it.
    const fn tone(self) -> ConfirmationTone {
        match self {
            Self::BuyMarket | Self::SellMarket => ConfirmationTone::Positive,
            Self::CancelAll | Self::FlattenAccount | Self::KillSwitch => {
                ConfirmationTone::Destructive
            }
        }
    }

    const fn side(self) -> Option<aeris_trading::OrderSide> {
        match self {
            Self::BuyMarket => Some(aeris_trading::OrderSide::Buy),
            Self::SellMarket => Some(aeris_trading::OrderSide::Sell),
            Self::CancelAll | Self::FlattenAccount | Self::KillSwitch => None,
        }
    }
}

/// Keyboard trading state for this run of the app.
#[derive(Default)]
pub(super) struct KeyboardTrading {
    focus_confirmation: bool,
    /// Set when a shortcut runs and cleared by the next key release, so holding a chord sends
    /// once instead of once per key repeat.
    key_latched: bool,
    confirmation: Option<TradingConfirmation>,
}

impl KeyboardTrading {
    pub(super) const fn confirming(&self) -> bool {
        self.confirmation.is_some()
    }

    pub(super) fn release_key(&mut self) {
        self.key_latched = false;
    }

    /// Claims the shortcut for this key press. A repeat of a held key, or any trading key while
    /// the confirmation is open, gets `false`.
    fn claim_key(&mut self) -> bool {
        if self.key_latched || self.confirmation.is_some() {
            return false;
        }
        self.key_latched = true;
        true
    }
}

pub(super) enum ChartTradeRequest {
    Edit(Entity<AerisChartView>, Box<ChartTradingIntent>),
    Limit(aeris_trading::OrderSide, order_ticket::ChartLimit),
}

#[derive(PartialEq)]
struct TicketContext {
    product: Option<InstallProviderInstrument>,
    entry: TradingOrderEntryState,
    template: order_templates_view::OrderTemplateChoice,
    chart: Option<Entity<AerisChartView>>,
}

impl TicketContext {
    fn capture(pane: &WorkspaceSurface, cx: &App) -> Self {
        Self {
            product: pane.product.clone(),
            entry: pane.trading_pnl.order_entry.clone(),
            template: pane.order_template_choice(cx),
            chart: pane.chart.clone(),
        }
    }
}

/// Only the order family being edited affects whether a confirmation is still current.
#[derive(PartialEq)]
struct ChartEditContext {
    instrument: ChartInstrumentMetadata,
    orders: Vec<ChartWorkingOrder>,
    position: Option<ChartTradingPosition>,
}

impl ChartEditContext {
    fn proposed_change(&self, intent: &ChartTradingIntent) -> Option<(ChartOrderRole, f64, f64)> {
        let order = self
            .orders
            .iter()
            .find(|o| Some(&o.id) == intent.order_id.as_ref());
        let role = match intent.action {
            ChartTradingIntentAction::CreateStopLoss => ChartOrderRole::StopLoss,
            ChartTradingIntentAction::CreateTakeProfit => ChartOrderRole::TakeProfit,
            _ => order?.role,
        };
        let quantity = intent
            .quantity
            .or_else(|| order.map(|o| o.quantity - o.filled_quantity))
            .or_else(|| self.position.as_ref().map(|p| p.quantity.abs()))?;
        let price = intent.price.or_else(|| order.map(|o| o.price))?;
        Some((role, quantity, price))
    }

    fn anchor(&self) -> Option<(f64, bool)> {
        if let Some(entry) = self
            .orders
            .iter()
            .find(|o| o.role == ChartOrderRole::Working)
        {
            return Some((entry.price, entry.side == ChartOrderSide::Buy));
        }
        let position = self.position.as_ref()?;
        Some((
            position.average_price,
            position.side == ChartPositionSide::Long,
        ))
    }

    fn related_exits(
        &self,
        intent: &ChartTradingIntent,
    ) -> impl Iterator<Item = &ChartWorkingOrder> {
        let edited = intent.order_id.clone();
        self.orders.iter().filter(move |leg| {
            leg.role != ChartOrderRole::Working && Some(&leg.id) != edited.as_ref()
        })
    }
}

/// What an accepted confirmation sends.
enum ConfirmedTrade {
    ChartEdit {
        context: Box<ChartEditContext>,
        surface: Entity<WorkspaceSurface>,
        chart: Entity<AerisChartView>,
        intent: Box<ChartTradingIntent>,
    },
    Hotkey(TradingHotkey),
    /// The bracket a long or short position drawing describes, at the ticket quantity.
    DrawingBracket {
        chart: Entity<AerisChartView>,
        drawing: ChartDrawingId,
    },
    /// An order from the order ticket or its interactive chart Limit line.
    TicketOrder {
        surface: Entity<WorkspaceSurface>,
        side: aeris_trading::OrderSide,
        limit: Option<order_ticket::ChartLimit>,
    },
}

impl ConfirmedTrade {
    fn title(&self) -> &'static str {
        match self {
            Self::ChartEdit { intent, .. } => {
                if intent.action == ChartTradingIntentAction::CancelOrder {
                    tr!(trading::CHART_CANCEL_ORDER)
                } else {
                    tr!(trading::CHART_MODIFY_ORDER)
                }
            }
            Self::Hotkey(hotkey) => hotkey.title(),
            Self::DrawingBracket { .. } => tr!(trading::TITLE_PLACE_BRACKET),
            Self::TicketOrder { .. } => tr!(trading::CONFIRM_PLACE_ORDER),
        }
    }

    fn confirm_label(&self) -> &'static str {
        match self {
            Self::ChartEdit { .. } => self.title(),
            Self::Hotkey(hotkey) => hotkey.confirm_label(),
            Self::DrawingBracket { .. } => tr!(trading::CONFIRM_PLACE_ORDER),
            Self::TicketOrder { side, .. } => match side {
                aeris_trading::OrderSide::Buy => tr!(trading::BUY_ACTION),
                aeris_trading::OrderSide::Sell => tr!(trading::SELL_ACTION),
            },
        }
    }

    const fn tone(&self) -> ConfirmationTone {
        match self {
            Self::ChartEdit { intent, .. } => match intent.action {
                ChartTradingIntentAction::CancelOrder => ConfirmationTone::Destructive,
                _ => ConfirmationTone::Positive,
            },
            Self::Hotkey(hotkey) => hotkey.tone(),
            Self::DrawingBracket { .. } | Self::TicketOrder { .. } => ConfirmationTone::Positive,
        }
    }
}

// The order goes to the pane's selected product, so the confirmation names that product's
// display symbol; the order-book frame carries only the opaque instrument identifier.
fn market_order_message(
    side: &str,
    quantity: aeris_desktop::trading::OrderQuantity,
    product: &InstallProviderInstrument,
    account: &str,
) -> String {
    tr!(
        trading::MARKET_ORDER_MESSAGE,
        side = side,
        quantity = quantity,
        symbol = product.display_symbol,
        account = account
    )
}

fn drawing_bracket_message(
    long: bool,
    quantity: aeris_desktop::trading::OrderQuantity,
    product: &InstallProviderInstrument,
    account: &str,
) -> String {
    let side = if long {
        tr!(trading::BUY_ACTION)
    } else {
        tr!(trading::SELL_ACTION)
    };
    tr!(
        trading::DRAWING_BRACKET_MESSAGE,
        side = side,
        quantity = quantity,
        symbol = product.display_symbol,
        account = account
    )
}

pub(super) fn risk_increasing_trade_refusal(account: &str, reason: Option<&str>) -> Option<String> {
    reason.map(|reason| {
        tr!(
            trading::ACCOUNT_LOCKED_REASON,
            account = account,
            reason = reason
        )
    })
}

struct TradingConfirmation {
    context: Option<TicketContext>,
    trade: ConfirmedTrade,
    message: String,
    skip_next_time: bool,
    /// Whether the message described the replay's session; a confirmation answered after
    /// replay started or ended would send somewhere else than it said.
    replaying: bool,
}

impl TerminalApp {
    pub(super) fn focus_chart_confirmation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.keyboard_trading.focus_confirmation)
            && self.keyboard_trading.confirming()
        {
            self.window.chrome_focus().focus(window, cx);
        }
    }

    pub(super) fn request_chart_trade(
        &mut self,
        surface: Entity<WorkspaceSurface>,
        request: &ChartTradeRequest,
        cx: &mut Context<Self>,
    ) {
        if self.keyboard_trading.confirming() || surface != self.active_surface() {
            return;
        }
        let (trade, message) = match request {
            ChartTradeRequest::Edit(chart, intent) => {
                let Some((message, context)) = self.chart_edit_message(&surface, chart, intent, cx)
                else {
                    self.lifecycle.trading_feedback().record_for_pane(
                        &surface.read(cx).trading_pane_token,
                        Err(aeris_desktop::trading::stale_order_notice().to_string()),
                    );
                    return;
                };
                (
                    ConfirmedTrade::ChartEdit {
                        context: Box::new(context),
                        surface,
                        chart: chart.clone(),
                        intent: intent.clone(),
                    },
                    message,
                )
            }
            ChartTradeRequest::Limit(side, limit) => {
                let message = surface.update(cx, |pane, cx| {
                    pane.summarize_ticket_order(*side, Some(limit), cx)
                });
                let message = match message {
                    Ok(message) => message,
                    Err(error) => {
                        self.lifecycle
                            .trading_feedback()
                            .record_for_pane(&surface.read(cx).trading_pane_token, Err(error));
                        return;
                    }
                };
                (
                    ConfirmedTrade::TicketOrder {
                        surface,
                        side: *side,
                        limit: Some(limit.clone()),
                    },
                    message,
                )
            }
        };
        self.open_trade_confirmation(trade, message, cx);
        self.keyboard_trading.focus_confirmation = true;
        cx.notify();
    }

    fn chart_edit_message(
        &self,
        surface: &Entity<WorkspaceSurface>,
        chart: &Entity<AerisChartView>,
        intent: &ChartTradingIntent,
        cx: &App,
    ) -> Option<(String, ChartEditContext)> {
        let pane = surface.read(cx);
        if pane.chart.as_ref() != Some(chart) || surface != &self.active_surface() {
            return None;
        }
        let product = pane.product.as_ref()?;
        let account = if pane.bar_replay_on(cx) {
            tr!(panels::REPLAY_ACCOUNT).to_string()
        } else {
            self.selected_trading_account_name(cx)?
        };
        let snapshot = chart.read(cx).trading_snapshot();
        let context = Self::chart_edit_context(&snapshot, intent)?;
        let message = Self::describe_chart_edit(&context, product, &account, intent)?;
        Some((message, context))
    }

    fn chart_edit_context(
        snapshot: &ChartTradingSnapshot,
        intent: &ChartTradingIntent,
    ) -> Option<ChartEditContext> {
        let order = snapshot
            .orders
            .iter()
            .find(|order| Some(&order.id) == intent.order_id.as_ref());
        if intent.order_id.is_some()
            && order.is_none_or(|order| order.revision != intent.base_revision)
        {
            return None;
        }
        let parent = order.and_then(|leg| {
            snapshot
                .orders
                .iter()
                .find(|parent| Some(&parent.id) == leg.parent_order_id.as_ref())
        });
        let position_id = intent
            .position_id
            .as_ref()
            .or_else(|| order.and_then(|order| order.position_id.as_ref()));
        let position = snapshot
            .positions
            .iter()
            .find(|p| Some(&p.id) == position_id);
        let entry = parent.or(order.filter(|o| o.role == ChartOrderRole::Working));
        let mut orders: Vec<_> = order.into_iter().chain(parent).cloned().collect();
        for leg in &snapshot.orders {
            if leg.role == ChartOrderRole::Working || Some(&leg.id) == intent.order_id.as_ref() {
                continue;
            }
            if entry.is_some_and(|o| leg.parent_order_id.as_ref() == Some(&o.id))
                || position_id.is_some_and(|id| leg.position_id.as_ref() == Some(id))
            {
                orders.push(leg.clone());
            }
        }
        let mut position = position.cloned();
        if let Some(position) = &mut position {
            // A new mark changes open P&L without changing the trade under review.
            position.display_pnl = None;
        }
        Some(ChartEditContext {
            instrument: snapshot.instrument.clone(),
            orders,
            position,
        })
    }

    fn describe_chart_edit(
        context: &ChartEditContext,
        product: &InstallProviderInstrument,
        account: &str,
        intent: &ChartTradingIntent,
    ) -> Option<String> {
        let (anchor, long) = context.anchor()?;
        let (role, quantity, price) = context.proposed_change(intent)?;
        let side = if long {
            tr!(trading::BUY_ACTION)
        } else {
            tr!(trading::SELL_ACTION)
        };
        let label = match role {
            ChartOrderRole::Working => tr!(panels::TICKET_TYPE_LIMIT),
            ChartOrderRole::StopLoss => "SL",
            ChartOrderRole::TakeProfit => "TP",
        };
        let fmt = |p| {
            chart_price_fixed_point(p, product.price_scale)
                .map(|value| market_price_text(value.units(), product.price_scale))
        };
        let mut message = format!(
            "{account} · {}\n{side} {quantity} · {}",
            product.display_symbol,
            fmt(anchor)?
        );
        let reference = if role == ChartOrderRole::Working {
            price
        } else {
            anchor
        };
        let append_exit = |message: &mut String, name: &str, level, size| -> Option<()> {
            write!(message, "\n{name} {}", fmt(level)?).ok()?;
            if let Some(value) = context
                .instrument
                .projected_pnl(reference, level, long, size)
                && let Some(currency) = context.instrument.currency.as_deref()
            {
                write!(message, " · {value:+.2} {currency}").ok()?;
            }
            Some(())
        };
        if role == ChartOrderRole::Working {
            write!(message, " · {label}").ok()?;
            if intent.action == ChartTradingIntentAction::ModifyOrder {
                write!(message, " → {}", fmt(price)?).ok()?;
            }
        } else {
            append_exit(&mut message, label, price, quantity)?;
        }
        for leg in context.related_exits(intent) {
            let level = leg.price + (reference - anchor);
            let name = if leg.role == ChartOrderRole::TakeProfit {
                "TP"
            } else {
                "SL"
            };
            append_exit(
                &mut message,
                name,
                level,
                leg.quantity - leg.filled_quantity,
            )?;
        }
        Some(message)
    }

    pub(super) fn toggle_one_click_trading(
        &mut self,
        _: &ToggleOneClickTrading,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mode = if self.chrome.preferences().trading_shortcuts.one_click() {
            TradingShortcutMode::Confirm
        } else {
            TradingShortcutMode::OneClick
        };
        self.set_trading_shortcut_mode(mode, cx);
    }

    fn set_trading_shortcut_mode(&mut self, mode: TradingShortcutMode, cx: &mut Context<Self>) {
        self.chrome.preferences_mut().trading_shortcuts = mode;
        // Surfaces save their own copy of the chrome preferences, so each one must carry the
        // new value or its next save would restore the old one.
        for workspace in self.tabs.iter() {
            for pane in &workspace.panes {
                pane.surface.update(cx, |surface, _| {
                    surface.chart_chrome.trading_shortcuts = mode;
                });
            }
        }
        self.save_chart_chrome_preferences(cx);
        aeris_desktop::trading::record_notice(
            self.lifecycle.trading_feedback(),
            Ok(if mode.one_click() {
                tr!(trading::ONE_CLICK_ON).to_string()
            } else {
                tr!(trading::ONE_CLICK_OFF).to_string()
            }),
        );
        cx.notify();
    }

    /// Runs a trading shortcut. Returns `false` when the key is not for trading here (another
    /// page or a field outside the workspace has focus), so the key can reach that target.
    pub(super) fn run_trading_hotkey(
        &mut self,
        hotkey: TradingHotkey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.trading_hotkeys_enabled(window, cx) {
            return false;
        }
        if !self.keyboard_trading.claim_key() {
            return true;
        }
        let message = match self.trading_hotkey_summary(hotkey, cx) {
            Ok(message) => message,
            Err(reason) => {
                let pane = self.active_surface().read(cx).trading_pane_token.clone();
                self.lifecycle
                    .trading_feedback()
                    .record_for_pane(&pane, Err(reason));
                cx.notify();
                return true;
            }
        };
        self.confirm_or_send_trade(ConfirmedTrade::Hotkey(hotkey), message, window, cx);
        true
    }

    /// Places the bracket of a long or short position drawing on the active chart at the
    /// ticket quantity, after the same confirmation as keyboard orders.
    pub(super) fn request_drawing_bracket_order(
        &mut self,
        chart: Entity<AerisChartView>,
        drawing: ChartDrawingId,
        long: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.keyboard_trading.confirming() {
            return;
        }
        match self.drawing_bracket_summary(long, cx) {
            Ok(message) => self.confirm_or_send_trade(
                ConfirmedTrade::DrawingBracket { chart, drawing },
                message,
                window,
                cx,
            ),
            Err(reason) => {
                let pane = self.active_surface().read(cx).trading_pane_token.clone();
                self.lifecycle
                    .trading_feedback()
                    .record_for_pane(&pane, Err(reason));
                cx.notify();
            }
        }
    }

    /// Submits an order through the ticket buttons using the configured confirmation preference.
    pub(super) fn request_ticket_order(
        &mut self,
        surface: Entity<WorkspaceSurface>,
        side: aeris_trading::OrderSide,
        limit: Option<order_ticket::ChartLimit>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.keyboard_trading.confirming() {
            return;
        }
        match surface.update(cx, |pane, cx| {
            pane.summarize_ticket_order(side, limit.as_ref(), cx)
        }) {
            Ok(message) => self.confirm_or_send_trade(
                ConfirmedTrade::TicketOrder {
                    surface,
                    side,
                    limit,
                },
                message,
                window,
                cx,
            ),
            Err(reason) => {
                let pane = surface.read(cx).trading_pane_token.clone();
                self.lifecycle
                    .trading_feedback()
                    .record_for_pane(&pane, Err(reason));
                cx.notify();
            }
        }
    }

    /// One-click trading sends at once; otherwise the confirmation opens.
    fn confirm_or_send_trade(
        &mut self,
        trade: ConfirmedTrade,
        message: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.chrome.preferences().trading_shortcuts.one_click() {
            self.send_confirmed_trade(&trade, cx);
        } else {
            self.open_trade_confirmation(trade, message, cx);
            self.window.chrome_focus().focus(window, cx);
        }
        cx.notify();
    }

    fn open_trade_confirmation(&mut self, trade: ConfirmedTrade, message: String, cx: &App) {
        let context = match &trade {
            ConfirmedTrade::TicketOrder { surface, .. }
            | ConfirmedTrade::ChartEdit { surface, .. } => {
                Some(TicketContext::capture(surface.read(cx), cx))
            }
            _ => None,
        };
        self.keyboard_trading.confirmation = Some(TradingConfirmation {
            context,
            trade,
            message,
            skip_next_time: false,
            replaying: self.active_surface().read(cx).bar_replay_on(cx),
        });
    }

    fn selected_trading_account_name(&self, cx: &App) -> Option<String> {
        let surface = self.active_surface();
        let surface = surface.read(cx);
        let trading = &surface.trading_pnl;
        let store = self.services.trading_store().read(cx);
        trading
            .order_entry
            .selected_account_id
            .as_ref()
            .and_then(|id| {
                store
                    .current()?
                    .accounts
                    .iter()
                    .find(|account| &account.id == id)
            })
            .map(|account| account.display_name.clone())
    }

    fn drawing_bracket_summary(&self, long: bool, cx: &App) -> Result<String, String> {
        let surface = self.active_surface().read(cx);
        if surface.recording_replay_on() {
            return Err(tr!(panels::RECORDING_REPLAY_NO_TRADING).to_string());
        }
        if surface.bar_replay_on(cx) {
            let product = surface
                .product
                .as_ref()
                .ok_or(tr!(trading::CHOOSE_SYMBOL_FIRST))?;
            return Ok(drawing_bracket_message(
                long,
                surface.trading_pnl.order_entry.quantity,
                product,
                tr!(panels::REPLAY_ACCOUNT),
            ));
        }
        let account = self
            .selected_trading_account_name(cx)
            .ok_or(tr!(trading::CHOOSE_TRADING_ACCOUNT))?;
        let surface = self.active_surface();
        let surface = surface.read(cx);
        let trading = &surface.trading_pnl;
        if let Some(message) = risk_increasing_trade_refusal(
            &account,
            surface.selected_account_lock_reason(cx).as_deref(),
        ) {
            return Err(message);
        }
        self.trading_order_frame(cx)
            .ok_or(tr!(trading::NO_ORDER_BOOK))?;
        let product = surface
            .product
            .as_ref()
            .ok_or(tr!(trading::CHOOSE_SYMBOL_FIRST))?;
        Ok(drawing_bracket_message(
            long,
            trading.order_entry.quantity,
            product,
            &account,
        ))
    }

    /// What the command will do, or why it cannot run now.
    fn trading_hotkey_summary(&self, hotkey: TradingHotkey, cx: &App) -> Result<String, String> {
        let surface = self.active_surface();
        let surface = surface.read(cx);
        let trading = &surface.trading_pnl;
        if hotkey != TradingHotkey::KillSwitch && surface.recording_replay_on() {
            return Err(tr!(panels::RECORDING_REPLAY_NO_TRADING).to_string());
        }
        if surface.bar_replay_on(cx) {
            return replay_hotkey_summary(hotkey, surface).map_err(str::to_string);
        }
        let account = self.selected_trading_account_name(cx);
        match hotkey {
            TradingHotkey::BuyMarket | TradingHotkey::SellMarket => {
                let account = account.ok_or(tr!(trading::CHOOSE_TRADING_ACCOUNT))?;
                // Risk-reducing commands stay available on a locked account; new orders do not.
                if let Some(message) = risk_increasing_trade_refusal(
                    &account,
                    surface.selected_account_lock_reason(cx).as_deref(),
                ) {
                    return Err(message);
                }
                self.trading_order_frame(cx)
                    .ok_or(tr!(trading::NO_ORDER_BOOK))?;
                let product = surface
                    .product
                    .as_ref()
                    .ok_or(tr!(trading::CHOOSE_SYMBOL_FIRST))?;
                Ok(market_order_message(
                    hotkey.confirm_label(),
                    trading.order_entry.quantity,
                    product,
                    &account,
                ))
            }
            TradingHotkey::CancelAll => Ok(tr!(trading::CANCEL_ALL_SUMMARY).to_string()),
            TradingHotkey::FlattenAccount => {
                let account = account.ok_or(tr!(trading::CHOOSE_TRADING_ACCOUNT))?;
                Ok(tr!(trading::FLATTEN_ACCOUNT_SUMMARY, account = account))
            }
            TradingHotkey::KillSwitch => Ok(tr!(trading::KILL_SWITCH_SUMMARY).to_string()),
        }
    }

    fn send_confirmed_trade(&self, trade: &ConfirmedTrade, cx: &mut Context<Self>) {
        match trade {
            ConfirmedTrade::ChartEdit {
                surface,
                chart,
                intent,
                ..
            } => surface.update(cx, |pane, cx| {
                dispatch_chart_trading_intent(chart.clone(), intent, pane, cx);
            }),
            ConfirmedTrade::Hotkey(hotkey) => self.send_trading_hotkey(*hotkey, cx),
            ConfirmedTrade::DrawingBracket { chart, drawing } => {
                // A replaying chart sends the bracket to its replay session, which no account
                // lock covers.
                if !chart.read(cx).bar_replay_on() && self.trading_order_entry_locked(cx) {
                    return;
                }
                let quantity = self.trading_order_entry(cx).1;
                // Aeris Charts turns the drawing into a bracket intent, which the chart's pane
                // dispatches like any other chart order.
                let placed = match quantity.chart_size() {
                    Some(quantity) => chart.update(cx, |chart, chart_cx| {
                        let placed = chart.place_bracket_order_from_drawing(*drawing, quantity);
                        chart_cx.notify();
                        placed
                    }),
                    None => Err(ChartIntentRejection::InvalidQuantity.message().to_string()),
                };
                if let Err(reason) = placed {
                    let pane = self.active_surface().read(cx).trading_pane_token.clone();
                    self.lifecycle
                        .trading_feedback()
                        .record_for_pane(&pane, Err(reason));
                }
            }
            ConfirmedTrade::TicketOrder {
                surface,
                side,
                limit,
            } => {
                let side = *side;
                surface.update(cx, |surface, surface_cx| {
                    surface.dispatch_ticket_order_now(side, limit.as_ref(), surface_cx);
                });
            }
        }
    }

    fn send_trading_hotkey(&self, hotkey: TradingHotkey, cx: &mut Context<Self>) {
        let surface = self.active_surface().clone();
        // Checked at the key: a replay opened after the confirmation never trades.
        if hotkey != TradingHotkey::KillSwitch && surface.read(cx).recording_replay_on() {
            surface.read(cx).refuse_recording_replay_order();
            return;
        }
        if hotkey != TradingHotkey::KillSwitch && surface.read(cx).bar_replay_on(cx) {
            let quantity = self.trading_order_entry(cx).1;
            surface.update(cx, |surface, surface_cx| match hotkey {
                TradingHotkey::BuyMarket | TradingHotkey::SellMarket => {
                    if let Some(side) = hotkey.side() {
                        surface.place_bar_replay_market_order(side, quantity, surface_cx);
                    }
                }
                TradingHotkey::CancelAll => surface.cancel_bar_replay_orders(surface_cx),
                TradingHotkey::FlattenAccount => surface.flatten_bar_replay(surface_cx),
                TradingHotkey::KillSwitch => {}
            });
            return;
        }
        let pane = surface.read(cx).trading_pane_token.clone();
        match hotkey {
            TradingHotkey::BuyMarket | TradingHotkey::SellMarket => {
                if self.trading_order_entry_locked(cx) {
                    return;
                }
                let (Some(product), Some(side)) = (
                    self.active_surface().read(cx).product.clone(),
                    hotkey.side(),
                ) else {
                    return;
                };
                // The order ticket's template brackets the order; a template that is no longer
                // saved refuses it rather than sending it unprotected.
                let template_id = match surface.read(cx).order_template_choice(cx).template_id() {
                    Ok(template_id) => template_id,
                    Err(reason) => {
                        self.lifecycle
                            .trading_feedback()
                            .record_for_pane(&pane, Err(reason.to_string()));
                        return;
                    }
                };
                let (account_id, quantity, order_type, time_in_force) =
                    self.trading_order_entry(cx);
                aeris_desktop::trading::dispatch_simulated_selected_order(
                    self.lifecycle.trading(),
                    self.lifecycle.trading_feedback(),
                    &product,
                    side,
                    aeris_desktop::trading::SimulatedOrderSelection {
                        account_key: account_id,
                        quantity,
                        order_type,
                        time_in_force,
                        template_id,
                    },
                    &pane,
                    cx,
                );
            }
            TradingHotkey::CancelAll => {
                aeris_desktop::trading::cancel_simulated_accounts(
                    self.lifecycle.trading(),
                    self.lifecycle.trading_feedback(),
                    &pane,
                    cx,
                );
            }
            TradingHotkey::FlattenAccount => {
                aeris_desktop::trading::flatten_simulated_account(
                    self.lifecycle.trading(),
                    self.lifecycle.trading_feedback(),
                    &pane,
                    self.trading_order_entry(cx).0,
                    cx,
                );
            }
            TradingHotkey::KillSwitch => {
                aeris_desktop::trading::kill_simulated_accounts(
                    self.lifecycle.trading(),
                    self.lifecycle.trading_feedback(),
                    &pane,
                    cx,
                );
            }
        }
    }

    /// Sends the confirmed command against the workspace as it is now. Choosing "Don't ask
    /// again" turns on one-click trading.
    pub(super) fn confirm_trading_hotkey(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(confirmation) = self.keyboard_trading.confirmation.take() else {
            return;
        };
        let surface = self.active_surface().read(cx);
        if surface.bar_replay_on(cx) != confirmation.replaying {
            self.lifecycle.trading_feedback().record_for_pane(
                &surface.trading_pane_token,
                Err(tr!(panels::REPLAY_TRADING_CHANGED).to_string()),
            );
            self.focus_workspace(window, cx);
            cx.notify();
            return;
        }
        let valid = match &confirmation.trade {
            ConfirmedTrade::ChartEdit {
                surface,
                chart,
                intent,
                context,
            } => self
                .chart_edit_message(surface, chart, intent, cx)
                .is_some_and(|(_, current)| current == **context),
            ConfirmedTrade::TicketOrder { surface, limit, .. } => {
                surface == &self.active_surface()
                    && limit
                        .as_ref()
                        .is_none_or(|limit| surface.read(cx).current_chart_limit() == Some(limit))
            }
            _ => true,
        };
        if !valid
            || confirmation
                .context
                .is_some_and(|prior| prior != TicketContext::capture(surface, cx))
        {
            self.lifecycle.trading_feedback().record_for_pane(
                &surface.trading_pane_token,
                Err(aeris_desktop::trading::stale_order_notice().to_string()),
            );
        } else {
            if confirmation.skip_next_time {
                self.set_trading_shortcut_mode(TradingShortcutMode::OneClick, cx);
            }
            self.send_confirmed_trade(&confirmation.trade, cx);
        }
        self.focus_workspace(window, cx);
        cx.notify();
    }

    pub(super) fn cancel_trading_hotkey(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(confirmation) = self.keyboard_trading.confirmation.take() {
            if let ConfirmedTrade::TicketOrder {
                surface,
                limit: Some(limit),
                ..
            } = confirmation.trade
            {
                surface.update(cx, |pane, cx| {
                    if pane.current_chart_limit() == Some(&limit) {
                        pane.dismiss_ticket_limit_draft(cx);
                    }
                });
            }
            self.focus_workspace(window, cx);
            cx.notify();
        }
    }

    fn set_trading_confirmation_skip(&mut self, skip: bool, cx: &mut Context<Self>) {
        if let Some(confirmation) = &mut self.keyboard_trading.confirmation {
            confirmation.skip_next_time = skip;
            cx.notify();
        }
    }

    /// Enter confirms and Escape cancels while the dialog is open. A held Enter does not
    /// confirm, so the key that opened the dialog cannot also answer it.
    pub(super) fn trading_confirmation_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.keyboard_trading.confirming() {
            return false;
        }
        match event.keystroke.key.as_str() {
            "enter" if !event.is_held => self.confirm_trading_hotkey(window, cx),
            "escape" => self.cancel_trading_hotkey(window, cx),
            _ => return false,
        }
        true
    }

    pub(super) fn trading_confirmation_layer(&self, terminal: &Entity<Self>) -> Option<AnyElement> {
        let confirmation = self.keyboard_trading.confirmation.as_ref()?;
        let trade = &confirmation.trade;
        let cancel = terminal.clone();
        let confirm = terminal.clone();
        let skip = terminal.clone();
        Some(
            ConfirmationDialog::new(
                "trading_hotkey_confirmation",
                trade.title(),
                trade.tone(),
                &self.theme,
                move |window, cx| {
                    cancel.update(cx, |terminal, terminal_cx| {
                        terminal.cancel_trading_hotkey(window, terminal_cx);
                    });
                },
                move |window, cx| {
                    confirm.update(cx, |terminal, terminal_cx| {
                        terminal.confirm_trading_hotkey(window, terminal_cx);
                    });
                },
            )
            .message(confirmation.message.clone())
            .confirm_label(trade.confirm_label())
            .child(
                SwitchRow::new(
                    "trading_hotkey_skip_confirmation",
                    tr!(trading::SKIP_CONFIRMATION),
                    confirmation.skip_next_time,
                    &self.theme,
                )
                .description(tr!(trading::SKIP_CONFIRMATION_DESCRIPTION))
                .on_change(move |checked, _, _, cx| {
                    skip.update(cx, |terminal, terminal_cx| {
                        terminal.set_trading_confirmation_skip(checked, terminal_cx);
                    });
                }),
            )
            .into_any_element(),
        )
    }
}

/// What a trading shortcut does on a replaying chart, or why it cannot run there.
fn replay_hotkey_summary(
    hotkey: TradingHotkey,
    surface: &WorkspaceSurface,
) -> Result<String, &'static str> {
    match hotkey {
        TradingHotkey::BuyMarket | TradingHotkey::SellMarket => {
            let product = surface
                .product
                .as_ref()
                .ok_or(tr!(trading::CHOOSE_SYMBOL_FIRST))?;
            Ok(market_order_message(
                hotkey.confirm_label(),
                surface.trading_pnl.order_entry.quantity,
                product,
                tr!(panels::REPLAY_ACCOUNT),
            ))
        }
        TradingHotkey::CancelAll => Ok(tr!(panels::REPLAY_CANCEL_SUMMARY).to_string()),
        TradingHotkey::FlattenAccount => Ok(tr!(panels::REPLAY_FLATTEN_SUMMARY).to_string()),
        TradingHotkey::KillSwitch => Ok(tr!(trading::KILL_SWITCH_SUMMARY).to_string()),
    }
}

#[cfg(test)]
mod tests {
    use aeris_desktop::trading::OrderQuantity;

    #[test]
    fn order_confirmations_name_the_display_symbol_not_the_instrument_id() {
        let product = aeris_desktop::test_support::fixture_public_crypto();
        let quantity = OrderQuantity::parse("0.00001").expect("quantity");
        assert_eq!(
            super::market_order_message("Buy", quantity, &product, "Practice"),
            "Buy 0.00001 BTC-USDC at market on Practice."
        );
        assert_eq!(
            super::drawing_bracket_message(false, quantity, &product, "Practice"),
            "Sell 0.00001 BTC-USDC when price reaches the drawing's entry, with its stop and target, on Practice."
        );
    }
}
