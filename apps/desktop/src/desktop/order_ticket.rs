//! Market order panel and chart limit drafts share quantity, account and protection settings.

use super::order_templates_view::{OrderTemplateChoice, OrderTemplateDraft};
use super::*;
use aeris_localization::{Text, order_templates, panels, tr, tr_count};
use aeris_trading_runtime::{DistanceUnit, OrderTemplate, order_template_key};
use gpui::ClickEvent;
use std::fmt::Write as _;

const FIELD_HEIGHT: f32 = 28.0;
const GAP: f32 = 4.0;
const STEP_BUTTON_SIZE: f32 = 18.0;
const SELECT_MENU_MAX_HEIGHT: f32 = 240.0;
/// The largest tick distance a ticket field accepts.
const MAXIMUM_TICKS: u32 = 999;
/// Synthetic chart order identifier for the order ticket's unconfirmed Limit draft line.
pub(super) const TICKET_LIMIT_DRAFT_ORDER_ID: &str = "ticket-draft:limit";
const TICKET_LIMIT_DRAFT_STOP_ID: &str = "ticket-draft:stop";
const TICKET_LIMIT_DRAFT_TARGET_ID: &str = "ticket-draft:target";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct TicketSettings {
    pub(super) distance_unit: DistanceUnit,
    /// While on, every ticket order carries a stop and a target.
    pub(super) bracket_enabled: bool,
    pub(super) stop: u32,
    pub(super) target: u32,
}

impl Default for TicketSettings {
    fn default() -> Self {
        let (stop, target) = default_ticket_distances(DistanceUnit::Ticks);
        Self {
            distance_unit: DistanceUnit::Ticks,
            bracket_enabled: false,
            stop,
            target,
        }
    }
}

const fn default_ticket_distances(unit: DistanceUnit) -> (u32, u32) {
    match unit {
        DistanceUnit::Ticks => (8, 16),
        DistanceUnit::Percent => (10, 20),
    }
}

impl TicketSettings {
    const fn bracket(self) -> Option<TicketBracketDistances> {
        if self.bracket_enabled {
            Some(TicketBracketDistances {
                unit: self.distance_unit,
                stop: self.stop,
                target: self.target,
            })
        } else {
            None
        }
    }

    /// Switches the ticket's distances to `unit`, each at that unit's default.
    const fn set_distance_unit(&mut self, unit: DistanceUnit) {
        let (stop, target) = default_ticket_distances(unit);
        self.distance_unit = unit;
        self.stop = stop;
        self.target = target;
    }
}

/// The ticket's own stop and target, in its distance unit.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct TicketBracketDistances {
    pub(super) unit: DistanceUnit,
    pub(super) stop: u32,
    pub(super) target: u32,
}

impl TicketBracketDistances {
    /// The stop and target in whole ticks from `reference`, the entry price, on a grid of
    /// `tick_units` there. Tick distances need neither; a percent needs both.
    pub(super) fn ticks(
        self,
        reference: Option<i64>,
        tick_units: Option<i64>,
    ) -> Result<aeris_desktop::trading::TicketBracket, &'static str> {
        let (reference, tick) = match self.unit {
            DistanceUnit::Ticks => (0, 0),
            DistanceUnit::Percent => (
                reference.ok_or(tr!(panels::TICKET_PRICE_WAITING))?,
                tick_units
                    .filter(|tick| *tick > 0)
                    .ok_or(tr!(panels::TICKET_PRICE_INCREMENT_UNKNOWN))?,
            ),
        };
        let convert = |distance| {
            self.unit
                .ticks(distance, reference, tick)
                .ok_or(tr!(panels::TICKET_PRICE_INVALID))
        };
        Ok(aeris_desktop::trading::TicketBracket {
            stop_ticks: convert(self.stop)?,
            target_ticks: convert(self.target)?,
        })
    }
}

/// A typed percent with at most two decimals, in hundredths (`"0.25"` is 25); zero is a
/// percent, a sign or exponent is not.
pub(super) fn parse_percent_distance(text: &str) -> Option<u32> {
    let text = text.trim();
    let (whole, fraction) = text.split_once('.').unwrap_or((text, ""));
    let digits = |part: &str| part.bytes().all(|byte| byte.is_ascii_digit());
    if (whole.is_empty() && fraction.is_empty())
        || fraction.len() > 2
        || !digits(whole)
        || !digits(fraction)
    {
        return None;
    }
    let whole = if whole.is_empty() {
        0
    } else {
        whole.parse::<u32>().ok()?
    };
    let fraction = format!("{fraction:0<2}").parse::<u32>().ok()?;
    whole.checked_mul(100)?.checked_add(fraction)
}

/// A distance in hundredths of a percent as its field text, with two decimals (`"0.25"`).
pub(super) fn percent_distance_text(hundredths: u32) -> String {
    format!("{}.{:02}", hundredths / 100, hundredths % 100)
}

/// The ticket's typed tick distances.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TicketNumber {
    Stop,
    Target,
}

impl TicketNumber {
    const ALL: [Self; 2] = [Self::Stop, Self::Target];

    const fn index(self) -> usize {
        match self {
            Self::Stop => 0,
            Self::Target => 1,
        }
    }

    /// A typed distance in `unit`: whole ticks up to [`MAXIMUM_TICKS`], or a percent with at
    /// most two decimals up to [`DistanceUnit::maximum`].
    fn parse(text: &str, unit: DistanceUnit) -> Option<u32> {
        let (distance, maximum) = match unit {
            DistanceUnit::Ticks => (text.trim().parse::<u32>().ok(), MAXIMUM_TICKS),
            DistanceUnit::Percent => (parse_percent_distance(text), unit.maximum()),
        };
        distance.filter(|distance| (1..=maximum).contains(distance))
    }

    const fn value(self, settings: &TicketSettings) -> u32 {
        match self {
            Self::Stop => settings.stop,
            Self::Target => settings.target,
        }
    }

    /// The field text of this distance in the ticket's unit.
    fn text(self, settings: &TicketSettings) -> String {
        ticket_distance_text(self.value(settings), settings.distance_unit)
    }

    const fn set(self, settings: &mut TicketSettings, distance: u32) {
        match self {
            Self::Stop => settings.stop = distance,
            Self::Target => settings.target = distance,
        }
    }
}

/// A ticket distance's text in `unit`: whole ticks, or a percent with two decimals.
fn ticket_distance_text(distance: u32, unit: DistanceUnit) -> String {
    match unit {
        DistanceUnit::Ticks => distance.to_string(),
        DistanceUnit::Percent => percent_distance_text(distance),
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct ChartLimit {
    side: aeris_trading::OrderSide,
    instrument: String,
    scale: u8,
    units: i64,
}

/// The instrument the ticket prices, with the touch its prices are measured from.
#[derive(Clone, Debug)]
struct TicketMarket {
    scale: u8,
    touch: TicketTouch,
}
enum ConfirmationError {
    WaitingForPrice,
    NoAccount,
    Locked(String),
    Protection(&'static str),
}
impl ConfirmationError {
    fn message(self) -> String {
        match self {
            Self::WaitingForPrice => tr!(panels::TICKET_PRICE_WAITING).to_string(),
            Self::NoAccount => tr!(aeris_localization::trading::CHOOSE_TRADING_ACCOUNT).to_string(),
            Self::Locked(message) => message,
            Self::Protection(reason) => reason.to_string(),
        }
    }
}

/// The ticket's select menus; at most one is open.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum TicketMenu {
    Broker,
    Account,
    BracketMode,
    OrderTemplate,
}

/// The ticket's editing state: its tick fields and which menu is open. The values themselves
/// stay in the surface's order entry.
pub(super) struct OrderTicketControls {
    inputs: [Entity<InputState>; 2],
    invalid: [bool; 2],
    pending_bracket_sync: bool,
    chart_limit: Option<ChartLimit>,
    open_menu: Option<TicketMenu>,
}

impl OrderTicketControls {
    pub(super) fn new(settings: TicketSettings, window: &mut Window, cx: &mut App) -> Self {
        let mut right_aligned = |value: String| {
            let input = cx.new(|input_cx| InputState::new(window, input_cx));
            input.update(cx, |input, input_cx| {
                input.set_text_align(gpui::TextAlign::Right, input_cx);
                input.set_value(value, window, input_cx);
            });
            input
        };
        let inputs = TicketNumber::ALL.map(|number| right_aligned(number.text(&settings)));
        Self {
            inputs,
            invalid: [false; 2],
            pending_bracket_sync: false,
            chart_limit: None,
            open_menu: None,
        }
    }

    const fn input(&self, number: TicketNumber) -> &Entity<InputState> {
        &self.inputs[number.index()]
    }

    const fn invalid(&self, number: TicketNumber) -> bool {
        self.invalid[number.index()]
    }
}

/// Routes the ticket's tick fields' edits to their surface.
pub(super) fn subscribe_order_ticket_inputs(
    surface: &Entity<WorkspaceSurface>,
    window: &mut Window,
    cx: &mut App,
) {
    for number in TicketNumber::ALL {
        let input = surface.read(cx).order_ticket.input(number).clone();
        let target = surface.downgrade();
        window
            .subscribe(&input, cx, move |_, event: &InputEvent, window, cx| {
                let Some(target) = target.upgrade() else {
                    return;
                };
                target.update(cx, |surface, surface_cx| match event {
                    InputEvent::Change => surface.apply_ticket_number_text(number, surface_cx),
                    // Leaving or submitting the field shows the value orders will use.
                    InputEvent::PressEnter { .. } | InputEvent::Blur => {
                        surface.show_ticket_number(number, window, surface_cx);
                    }
                    InputEvent::Focus => {}
                });
            })
            .detach();
    }
}
impl WorkspaceSurface {
    fn apply_ticket_number_text(&mut self, number: TicketNumber, cx: &mut Context<Self>) {
        let text = self.order_ticket.input(number).read(cx).value();
        let unit = self.trading_pnl.order_entry.ticket.distance_unit;
        match TicketNumber::parse(text.as_ref(), unit) {
            Some(ticks) => {
                number.set(&mut self.trading_pnl.order_entry.ticket, ticks);
                self.order_ticket.invalid[number.index()] = false;
                self.sync_chart_limit_draft(cx);
            }
            // An emptied field is mid-edit, not an error yet.
            None => self.order_ticket.invalid[number.index()] = !text.trim().is_empty(),
        }
        cx.notify();
    }

    fn show_ticket_number(
        &mut self,
        number: TicketNumber,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let settings = self.trading_pnl.order_entry.ticket;
        let distance = number.value(&settings);
        self.order_ticket.invalid[number.index()] = false;
        let input = self.order_ticket.input(number).clone();
        if TicketNumber::parse(input.read(cx).value().as_ref(), settings.distance_unit)
            != Some(distance)
        {
            input.update(cx, |input, input_cx| {
                input.set_value(number.text(&settings), window, input_cx);
            });
        }
        cx.notify();
    }

    /// Measures the stop and target in `unit`, each at its default, and
    /// shows the new values in their fields.
    fn set_ticket_distance_unit(
        &mut self,
        unit: DistanceUnit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let settings = &mut self.trading_pnl.order_entry.ticket;
        if settings.distance_unit == unit {
            return;
        }
        settings.set_distance_unit(unit);
        let settings = *settings;
        self.order_ticket.invalid = [false; 2];
        for number in TicketNumber::ALL {
            let input = self.order_ticket.input(number).clone();
            input.update(cx, |input, input_cx| {
                input.set_value(number.text(&settings), window, input_cx);
            });
        }
        cx.notify();
    }

    /// Sync bracket edits from the chart into the panel.
    pub(super) fn flush_pending_bracket_inputs(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if std::mem::take(&mut self.order_ticket.pending_bracket_sync) {
            self.show_ticket_number(TicketNumber::Stop, window, cx);
            self.show_ticket_number(TicketNumber::Target, window, cx);
        }
    }

    pub(super) fn dismiss_ticket_limit_draft(&mut self, cx: &mut Context<Self>) {
        if self.order_ticket.chart_limit.take().is_some() {
            self.sync_chart_limit_draft(cx);
            cx.notify();
        }
    }

    pub(super) fn prepare_cursor_limit(
        &mut self,
        side: aeris_trading::OrderSide,
        price: f64,
        cx: &mut Context<Self>,
    ) -> Option<ChartLimit> {
        let product = self.product.as_ref()?;
        let limit = ChartLimit {
            side,
            instrument: product.instrument_id.clone(),
            scale: u8::try_from(product.price_scale).ok()?,
            units: snapped_chart_price_units(price, product.price_scale, product.price_increment)?,
        };
        self.order_ticket.chart_limit = Some(limit.clone());
        self.sync_chart_limit_draft(cx);
        cx.notify();
        Some(limit)
    }

    pub(super) fn current_chart_limit(&self) -> Option<&ChartLimit> {
        let product = self.product.as_ref()?;
        self.order_ticket.chart_limit.as_ref().filter(|limit| {
            limit.instrument == product.instrument_id
                && u32::from(limit.scale) == product.price_scale
        })
    }

    pub(super) fn apply_chart_limit_draft_price(
        &mut self,
        order_id: &str,
        price: f64,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(limit) = self.current_chart_limit() else {
            return false;
        };
        order_id == TICKET_LIMIT_DRAFT_ORDER_ID
            && self.prepare_cursor_limit(limit.side, price, cx).is_some()
    }

    /// Submits the Limit order placed by the chart gesture.
    pub(super) fn commit_chart_limit_draft_price(
        &mut self,
        order_id: &str,
        price: f64,
        cx: &mut Context<Self>,
    ) {
        if !self.apply_chart_limit_draft_price(order_id, price, cx) {
            return;
        }
        let Some(limit) = self.current_chart_limit().cloned() else {
            return;
        };
        let side = limit.side;
        if !self.chart_chrome.trading_shortcuts.one_click() {
            cx.emit(trading_hotkeys::ChartTradeRequest::Limit(side, limit));
            return;
        }
        match self.summarize_ticket_order(side, Some(&limit), cx) {
            Ok(_) => self.dispatch_ticket_order_now(side, Some(&limit), cx),
            Err(reason) => {
                self.lifecycle
                    .trading_feedback()
                    .record_for_pane(&self.trading_pane_token, Err(reason));
                cx.notify();
            }
        }
    }

    fn confirmation_account(
        &self,
        side: aeris_trading::OrderSide,
        price_units: Option<i64>,
        market: Option<&TicketMarket>,
        cx: &App,
    ) -> Result<String, ConfirmationError> {
        let settings = self.trading_pnl.order_entry.ticket;
        Ok(if self.bar_replay_on(cx) {
            let replay = self
                .bar_replay_ticket(cx)
                .and_then(|replay| replay.touch)
                .ok_or(ConfirmationError::WaitingForPrice)?;
            self.order_template_choice(cx)
                .replay_bracket(
                    settings.bracket(),
                    price_units.unwrap_or(replay.close_units),
                    replay.tick_units,
                )
                .map_err(ConfirmationError::Protection)?;
            tr!(panels::REPLAY_ACCOUNT).to_string()
        } else {
            let store = self.lifecycle.trading_store();
            let set = store.as_ref().and_then(|store| store.read(cx).current());
            let selected = self.trading_pnl.order_entry.selected_account_id.as_ref();
            let account = selected
                .and_then(|id| set.and_then(|set| set.accounts.iter().find(|a| &a.id == id)))
                .ok_or(ConfirmationError::NoAccount)?;
            if let Some(reason) = self.selected_account_lock_reason(cx) {
                return Err(ConfirmationError::Locked(tr!(
                    aeris_localization::trading::ACCOUNT_LOCKED_REASON,
                    account = account.display_name,
                    reason = reason
                )));
            }
            let touch = market.map_or_default(|market| market.touch);
            self.order_template_choice(cx)
                .ticket_protection(
                    settings.bracket(),
                    touch.entry_reference(side, price_units),
                    touch.tick,
                )
                .map_err(ConfirmationError::Protection)?;
            account.display_name.clone()
        })
    }
    fn describe_ticket_legs(
        &self,
        order_quantity: f64,
        cx: &App,
        mut append: impl FnMut(TicketNumber, u32, DistanceUnit, f64) -> Option<()>,
    ) {
        let settings = self.trading_pnl.order_entry.ticket;
        match self.order_template_choice(cx) {
            OrderTemplateChoice::Template(template) => {
                append(
                    TicketNumber::Stop,
                    template.stop_offset,
                    template.distance_unit,
                    order_quantity,
                );
                for target in template.targets {
                    append(
                        TicketNumber::Target,
                        target.offset,
                        template.distance_unit,
                        order_quantity * f64::from(target.quantity) / f64::from(template.quantity),
                    );
                }
            }
            OrderTemplateChoice::None if settings.bracket_enabled => {
                append(
                    TicketNumber::Stop,
                    settings.stop,
                    settings.distance_unit,
                    order_quantity,
                );
                append(
                    TicketNumber::Target,
                    settings.target,
                    settings.distance_unit,
                    order_quantity,
                );
            }
            _ => {}
        }
    }
    fn append_ticket_prices(
        &self,
        message: &mut String,
        limit: &ChartLimit,
        side: aeris_trading::OrderSide,
        tick: i64,
        cx: &App,
    ) -> Result<(), &'static str> {
        let Some(product) = self.product.as_ref() else {
            return Err(tr!(aeris_localization::trading::CHOOSE_SYMBOL_FIRST));
        };
        let quantity = self.trading_pnl.order_entry.quantity;
        let metadata = self
            .chart
            .as_ref()
            .map(|chart| chart.read(cx).trading_snapshot().instrument);
        let long = side == aeris_trading::OrderSide::Buy;
        let order_quantity = quantity
            .chart_size()
            .ok_or(tr!(aeris_localization::trading::ORDER_PRICE_INVALID))?;
        self.describe_ticket_legs(
            order_quantity,
            cx,
            |leg: TicketNumber, distance: u32, unit: DistanceUnit, size: f64| -> Option<()> {
                let ticks = unit.ticks(distance, limit.units, tick)?;
                let offset = i64::from(ticks)
                    .checked_mul(tick)?
                    .checked_mul(side.sign())?;
                let (name, level) = match leg {
                    TicketNumber::Stop => ("SL", limit.units.checked_sub(offset)?),
                    TicketNumber::Target => ("TP", limit.units.checked_add(offset)?),
                };
                write!(
                    message,
                    "\n{name} {}",
                    market_price_text(level, product.price_scale)
                )
                .ok()?;
                if let Some(metadata) = &metadata
                    && let Some(currency) = metadata.currency.as_deref()
                    && let Some(pnl) = metadata.projected_pnl(
                        chart_decimal(limit.units, limit.scale)?,
                        chart_decimal(level, limit.scale)?,
                        long,
                        size,
                    )
                {
                    write!(message, " · {pnl:+.2} {currency}").ok()?;
                }
                Some(())
            },
        );
        Ok(())
    }
    /// Validates the order ticket's current order for `side` and formats its confirmation message.
    pub(super) fn summarize_ticket_order(
        &mut self,
        side: aeris_trading::OrderSide,
        limit: Option<&ChartLimit>,
        cx: &App,
    ) -> Result<String, String> {
        if self.recording_replay_on() {
            return Err(tr!(panels::RECORDING_REPLAY_NO_TRADING).to_string());
        }
        if self.bar_replay_on(cx) {
            self.prepare_replay_ticket(cx)?;
        }
        let product = self
            .product
            .as_ref()
            .ok_or_else(|| tr!(aeris_localization::trading::CHOOSE_SYMBOL_FIRST).to_string())?;
        let quantity = self.trading_pnl.order_entry.quantity;
        let market = self.current_ticket_market(cx);
        let price_units = limit.map(|limit| limit.units);
        let account_name = self
            .confirmation_account(side, price_units, market.as_ref(), cx)
            .map_err(ConfirmationError::message)?;
        let side_label = match side {
            aeris_trading::OrderSide::Buy => tr!(aeris_localization::trading::BUY_ACTION),
            aeris_trading::OrderSide::Sell => tr!(aeris_localization::trading::SELL_ACTION),
        };
        let summary = match price_units {
            None => tr!(panels::TICKET_SUMMARY_MARKET).to_string(),
            Some(units) => tr!(
                panels::TICKET_SUMMARY_PRICED,
                kind = tr!(panels::TICKET_TYPE_LIMIT),
                price = market_price_text(units, product.price_scale)
            ),
        };
        let mut message = format!(
            "{side_label} {quantity} {} ({summary}) — {account_name}",
            product.display_symbol
        );
        if let Some(limit) = limit
            && let Some(market) = market
            && let Some(tick) = market.touch.tick
        {
            self.append_ticket_prices(&mut message, limit, side, tick, cx)?;
        }
        Ok(message)
    }

    /// Sends the order ticket's current order for `side` directly to the trading owner or bar
    /// replay session, clearing the Limit draft line once dispatched.
    pub(super) fn dispatch_ticket_order_now(
        &mut self,
        side: aeris_trading::OrderSide,
        limit: Option<&ChartLimit>,
        cx: &mut Context<Self>,
    ) {
        if self.recording_replay_on() {
            self.refuse_recording_replay_order();
            return;
        }
        let settings = self.trading_pnl.order_entry.ticket;
        if limit
            .is_some_and(|draft| Some(draft) != self.current_chart_limit() || side != draft.side)
        {
            self.lifecycle.trading_feedback().record_for_pane(
                &self.trading_pane_token,
                Err(tr!(panels::TICKET_PRICE_INVALID).to_string()),
            );
            return;
        }
        let quantity = self.trading_pnl.order_entry.quantity;
        let price_units = limit.map(|limit| limit.units);
        let market = self.current_ticket_market(cx);
        if self.bar_replay_on(cx) {
            self.place_replay_ticket_order(settings, side, quantity, price_units, cx);
            if limit.is_some() {
                self.dismiss_ticket_limit_draft(cx);
            }
            return;
        }
        let Some(product) = self.product.clone() else {
            return;
        };
        let account = self
            .trading_pnl
            .order_entry
            .selected_account_id
            .as_ref()
            .map(|id| id.as_str().to_string());
        let service = self.lifecycle.trading().clone();
        let feedback = self.lifecycle.trading_feedback().clone();
        let pane = self.trading_pane_token.clone();
        let touch = market.as_ref().map_or_default(|market| market.touch);
        let protection = match self.order_template_choice(cx).ticket_protection(
            settings.bracket(),
            touch.entry_reference(side, price_units),
            touch.tick,
        ) {
            Ok(protection) => protection,
            Err(reason) => {
                feedback.record_for_pane(&pane, Err(reason.to_string()));
                return;
            }
        };
        aeris_desktop::trading::dispatch_ticket_order(
            &service,
            &feedback,
            &pane,
            &product,
            aeris_desktop::trading::TicketOrder {
                side,
                account_key: account,
                quantity,
                price_units,
                protection,
            },
            cx,
        );
        if limit.is_some() {
            self.dismiss_ticket_limit_draft(cx);
        }
    }

    /// Re-projects the chart's trading snapshot so the Limit draft line stays in sync with the
    /// order ticket.
    pub(super) fn sync_chart_limit_draft(&mut self, cx: &mut Context<Self>) {
        if let Some(store) = self.lifecycle.trading_store() {
            workspace_layout::apply_trading_snapshot(self, &store, cx);
        }
    }

    fn current_ticket_market(&self, cx: &App) -> Option<TicketMarket> {
        let product = self.product.as_ref()?;
        let scale = u8::try_from(product.price_scale).ok()?;
        let replay = self.bar_replay_ticket(cx);
        let frame = self.order_book.read(cx).shared_frame();
        let mut touch = match replay.as_ref() {
            Some(replay) => replay.touch.map_or_default(TicketTouch::of_replay),
            None => frame
                .as_deref()
                .filter(|frame| frame.instrument_id == product.instrument_id)
                .map_or_default(TicketTouch::of_frame),
        };
        if touch.tick.is_none() {
            touch.tick = product.price_increment;
        }
        Some(TicketMarket { scale, touch })
    }

    pub(super) fn ticket_limit_draft_order(&self) -> Option<ChartWorkingOrder> {
        if self.recording_replay_on() {
            return None;
        }
        let product = self.product.as_ref()?;
        let limit = self.current_chart_limit()?;
        let quantity = u8::try_from(product.quantity_scale)
            .ok()
            .and_then(|scale| self.trading_pnl.order_entry.quantity.fixed_point(scale))
            .and_then(chart_quantity)?;
        build_ticket_limit_draft_order(limit.units, limit.scale, limit.side, quantity)
    }

    pub(super) fn ticket_limit_draft_protection(
        &self,
        entry: &ChartWorkingOrder,
        cx: &App,
    ) -> Option<[ChartWorkingOrder; 2]> {
        if self.order_template_choice(cx) != OrderTemplateChoice::None {
            return None;
        }
        let settings = self.trading_pnl.order_entry.ticket;
        let market = self.current_ticket_market(cx)?;
        let tick = market.touch.tick.filter(|tick| *tick > 0)?;
        let reference = chart_price_fixed_point(entry.price, u32::from(market.scale))?.units();
        let bracket = settings
            .bracket()?
            .ticks(Some(reference), Some(tick))
            .ok()?;
        let side = self.current_chart_limit()?.side;
        let direction = side.sign();
        let leg = |id, role, kind, ticks, sign| {
            let distance = tick.checked_mul(i64::from(ticks))?.checked_mul(sign)?;
            let price = chart_decimal(reference.checked_add(distance)?, market.scale)?;
            if price <= 0.0 {
                return None;
            }
            Some(ChartWorkingOrder {
                id: ChartOrderId::new(id).ok()?,
                side: chart_order_side(match side {
                    aeris_trading::OrderSide::Buy => aeris_trading::OrderSide::Sell,
                    aeris_trading::OrderSide::Sell => aeris_trading::OrderSide::Buy,
                }),
                kind,
                role,
                price,
                stop_price: (kind == ChartOrderKind::Stop).then_some(price),
                parent_order_id: Some(entry.id.clone()),
                ..entry.clone()
            })
        };
        Some([
            leg(
                TICKET_LIMIT_DRAFT_STOP_ID,
                ChartOrderRole::StopLoss,
                ChartOrderKind::Stop,
                bracket.stop_ticks,
                -direction,
            )?,
            leg(
                TICKET_LIMIT_DRAFT_TARGET_ID,
                ChartOrderRole::TakeProfit,
                ChartOrderKind::Limit,
                bracket.target_ticks,
                direction,
            )?,
        ])
    }

    fn set_ticket_draft_protection(
        &mut self,
        number: TicketNumber,
        price: Option<f64>,
        cx: &mut Context<Self>,
    ) -> Option<()> {
        if self.order_template_choice(cx) != OrderTemplateChoice::None {
            return None;
        }
        let market = self.current_ticket_market(cx)?;
        let tick = market.touch.tick.filter(|tick| *tick > 0)?;
        let entry = self.ticket_limit_draft_order()?;
        let reference = chart_price_fixed_point(entry.price, u32::from(market.scale))?.units();
        let level = snapped_chart_price_units(price?, u32::from(market.scale), Some(tick))?;
        let direction = self.current_chart_limit()?.side.sign();
        let settings = &mut self.trading_pnl.order_entry.ticket;
        let signed = level.checked_sub(reference)?.checked_mul(direction)?;
        let distance = if number == TicketNumber::Stop {
            signed.checked_neg()?
        } else {
            signed
        };
        let value = match settings.distance_unit {
            DistanceUnit::Ticks if distance % tick == 0 => u32::try_from(distance / tick).ok()?,
            DistanceUnit::Ticks => return None,
            DistanceUnit::Percent => u32::try_from(
                (i128::from(distance) * 10_000 + i128::from(reference) / 2) / i128::from(reference),
            )
            .ok()?,
        };
        let maximum = match settings.distance_unit {
            DistanceUnit::Ticks => aeris_trading_runtime::MAXIMUM_ORDER_TEMPLATE_TICKS,
            DistanceUnit::Percent => settings.distance_unit.maximum(),
        };
        if !(1..=maximum).contains(&value) {
            return None;
        }
        number.set(settings, value);
        settings.bracket_enabled = true;
        self.order_ticket.pending_bracket_sync = true;
        Some(())
    }

    /// Applies chart edits to the ticket's draft and its protection settings.
    pub(super) fn handle_ticket_limit_draft_intent(
        &mut self,
        chart: &Entity<AerisChartView>,
        intent: &ChartTradingIntent,
        cx: &mut Context<Self>,
    ) {
        let leg = match intent.order_id.as_ref().map(ChartOrderId::as_str) {
            Some(TICKET_LIMIT_DRAFT_STOP_ID) => Some(TicketNumber::Stop),
            Some(TICKET_LIMIT_DRAFT_TARGET_ID) => Some(TicketNumber::Target),
            _ => None,
        };
        let accepted = match intent.action {
            ChartTradingIntentAction::CreateStopLoss => self
                .set_ticket_draft_protection(TicketNumber::Stop, intent.price, cx)
                .is_some(),
            ChartTradingIntentAction::CreateTakeProfit => self
                .set_ticket_draft_protection(TicketNumber::Target, intent.price, cx)
                .is_some(),
            ChartTradingIntentAction::ModifyOrder if let Some(number) = leg => self
                .set_ticket_draft_protection(number, intent.price, cx)
                .is_some(),
            ChartTradingIntentAction::CancelOrder if leg.is_some() => {
                self.trading_pnl.order_entry.ticket.bracket_enabled = false;
                true
            }
            ChartTradingIntentAction::ModifyOrder => intent.price.is_some_and(|price| {
                self.apply_chart_limit_draft_price(TICKET_LIMIT_DRAFT_ORDER_ID, price, cx)
            }),
            ChartTradingIntentAction::CancelOrder => {
                self.dismiss_ticket_limit_draft(cx);
                true
            }
            _ => false,
        };
        chart.update(cx, |chart, chart_cx| {
            chart.resolve_trading_intent(intent.sequence, accepted, chart_cx);
        });
        if accepted {
            self.sync_chart_limit_draft(cx);
            cx.notify();
        }
    }

    fn place_replay_ticket_order(
        &mut self,
        settings: TicketSettings,
        side: aeris_trading::OrderSide,
        quantity: aeris_desktop::trading::OrderQuantity,
        price_units: Option<i64>,
        cx: &mut Context<Self>,
    ) {
        let order = super::bar_replay_trading::ReplayTicketOrder {
            side,
            quantity,
            limit_units: price_units,
            bracket: settings.bracket(),
        };
        self.place_bar_replay_ticket_order(order, cx);
    }

    fn update_ticket(&mut self, change: impl FnOnce(&mut TicketSettings), cx: &mut Context<Self>) {
        change(&mut self.trading_pnl.order_entry.ticket);
        self.sync_chart_limit_draft(cx);
        cx.notify();
    }

    fn toggle_ticket_menu(&mut self, menu: TicketMenu, cx: &mut Context<Self>) {
        self.order_ticket.open_menu = (self.order_ticket.open_menu != Some(menu)).then_some(menu);
        cx.notify();
    }

    fn close_ticket_menu(&mut self, cx: &mut Context<Self>) {
        if self.order_ticket.open_menu.take().is_some() {
            cx.notify();
        }
    }

    /// Makes `account_id` the account every order control on this surface trades on.
    pub(super) fn select_trading_account(
        &mut self,
        account_id: aeris_trading::TradingAccountId,
        cx: &mut Context<Self>,
    ) {
        self.trading_pnl.order_entry.selected_account_id = Some(account_id);
        self.order_ticket.open_menu = None;
        cx.notify();
    }
}

/// Which venue holds an account's orders, as the ticket's broker field names it. Demo and
/// live broker accounts share the broker venue; accounts of a venue this build no longer
/// routes are never offered.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum TicketBroker {
    Practice,
    Broker,
}

impl TicketBroker {
    const ALL: [Self; 2] = [Self::Practice, Self::Broker];

    pub(super) fn of(account: &aeris_trading::TradingAccount) -> Option<Self> {
        match account.environment {
            aeris_trading::AccountEnvironment::Simulated => Some(Self::Practice),
            aeris_trading::AccountEnvironment::Demo | aeris_trading::AccountEnvironment::Live
                if account.venue_id == aeris_trading::venue::BROKER_VENUE_ID =>
            {
                Some(Self::Broker)
            }
            _ => None,
        }
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Practice => tr!(panels::TICKET_BROKER_PRACTICE),
            Self::Broker => aeris_market_providers::built_in_provider_presentations()
                .iter()
                .find(|descriptor| {
                    descriptor.broker_venue_id == Some(aeris_trading::venue::BROKER_VENUE_ID)
                })
                .map_or(tr!(panels::TICKET_BROKER), |descriptor| {
                    descriptor.display_name
                }),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct TradingOrderControlsState<'a> {
    pub(super) app: &'a Entity<WorkspaceSurface>,
    pub(super) terminal: &'a Entity<TerminalApp>,
    pub(super) frame: Option<&'a aeris_market_data::OrderBookFrame>,
    pub(super) product: Option<&'a InstallProviderInstrument>,
    pub(super) store: &'a trading_store::TradingStore,
    pub(super) trading: &'a super::TradingPaneState,
    pub(super) quantity: &'a super::order_quantity::OrderQuantityControls,
    pub(super) controls: &'a OrderTicketControls,
    /// The order template the surface's chart chrome names.
    pub(super) order_template: Option<std::num::NonZeroU64>,
    /// Set while the pane's chart replays: orders then trade the replay, not the account.
    pub(super) replay: Option<&'a super::bar_replay_trading::ReplayTicket>,
    pub(super) theme: &'a AerisTheme,
}

/// What the ticket shows and may do for the selected account and instrument.
struct TicketView<'a> {
    account: Option<&'a aeris_trading::TradingAccount>,
    broker: Option<TicketBroker>,
    position: Option<&'a aeris_trading_runtime::PositionPnl>,
    working_orders: usize,
    /// Orders may be placed: an unlocked account and instrument, or an instrument while the
    /// chart replays.
    ready: bool,
    replay: Option<&'a super::bar_replay_trading::ReplayTicket>,
}

pub(super) fn ticket_scope<'a>(
    store: &'a trading_store::TradingStore,
    selected: Option<&aeris_trading::TradingAccountId>,
    instrument: Option<&aeris_instruments::InstrumentId>,
) -> (
    Option<&'a aeris_trading::TradingAccount>,
    Option<&'a aeris_trading_runtime::PositionPnl>,
    usize,
) {
    let Some(set) = store.current() else {
        return (None, None, 0);
    };
    let account = selected.and_then(|id| set.accounts.iter().find(|account| &account.id == id));
    let Some((account, instrument)) = account.zip(instrument) else {
        return (account, None, 0);
    };
    let position = set.position_pnl.iter().find(|position| {
        position.position.account_id == account.id && &position.position.instrument_id == instrument
    });
    let working_orders = store
        .pane_view(&account.id, instrument)
        .orders()
        .filter(|order| {
            order.status.is_open() && order.status != aeris_trading::OrderStatus::Inactive
        })
        .count();
    (Some(account), position, working_orders)
}

impl<'a> TicketView<'a> {
    fn new(state: &TradingOrderControlsState<'a>) -> Self {
        let trading = state.trading;
        let set = state.store.current();
        let instrument_id = state
            .product
            .map(|product| product.instrument_id.as_str())
            .or_else(|| state.frame.map(|frame| frame.instrument_id.as_str()));
        let instrument = instrument_id
            .and_then(|id| aeris_instruments::InstrumentId::try_new(id.to_string()).ok());
        let (account, position, working_orders) = ticket_scope(
            state.store,
            trading.order_entry.selected_account_id.as_ref(),
            instrument.as_ref(),
        );
        let account_connected = account.is_some_and(|account| {
            account.environment == aeris_trading::AccountEnvironment::Simulated
                || set.is_some_and(|set| set.connected_broker_accounts.contains(&account.id))
        });
        let account_ready = account_connected
            && super::selected_account_lock_reason(super::PaneLockView {
                selected_account: trading.order_entry.selected_account_id.as_ref(),
                locks: set.map_or(&[], |set| set.risk_locks.as_slice()),
            })
            .is_none();
        Self {
            account,
            broker: account.and_then(TicketBroker::of),
            position,
            working_orders: state
                .replay
                .map_or(working_orders, |replay| replay.working_orders),
            ready: (state.replay.is_some() || account_ready) && instrument.is_some(),
            replay: state.replay,
        }
    }

    fn account_key(&self) -> Option<String> {
        self.account.map(|account| account.id.as_str().to_string())
    }

    fn net_quantity(&self) -> Option<aeris_trading::FixedPoint> {
        match self.replay {
            Some(replay) => replay.net_quantity,
            None => self.position.map(|position| position.position.net_quantity),
        }
    }
}

pub(super) fn trading_order_controls(
    state: &TradingOrderControlsState<'_>,
) -> impl IntoElement + use<> {
    let view = TicketView::new(state);
    let theme = state.theme;
    let colors = theme.colors;
    div()
        .relative()
        .flex_none()
        .flex()
        .flex_col()
        .gap(px(GAP))
        .p_2()
        .text_xs()
        .bg(gpui_color(colors.surface_primary))
        .text_color(gpui_color(colors.text_primary))
        .child(symbol_field(state))
        .when(view.replay.is_some(), |ticket| {
            ticket.child(
                div()
                    .debug_selector(|| "ticket_replay_notice".into())
                    .mx(px(2.0))
                    .text_size(px(11.0))
                    .text_color(gpui_color(colors.text_secondary))
                    .child(tr!(panels::REPLAY_TICKET_NOTICE)),
            )
        })
        .child(position_stats(state, &view))
        .child(quantity_field(state))
        .child(
            // `.ticket-pair`: broker and account side by side, sharing the row equally.
            div()
                .flex()
                .gap(px(GAP))
                .child(div().flex_1().min_w_0().child(broker_field(state, &view)))
                .child(div().flex_1().min_w_0().child(account_field(state, &view))),
        )
        .child(div().my_1().h_px().bg(gpui_color(colors.border_primary)))
        .child(order_template_field(state))
        .child(bracket_header(state))
        .when(state.trading.order_entry.ticket.bracket_enabled, |panel| {
            panel.child(unit_picker(state))
        })
        .child(bracket_fields(state, &view))
        .child(submit_buttons(state, &view))
        .child(action_buttons(state, &view))
        .child(div().my_1().h_px().bg(gpui_color(colors.border_primary)))
        .child(
            div()
                .mx(px(2.0))
                .mt(px(2.0))
                .text_size(px(11.0))
                .text_color(gpui_color(colors.text_secondary))
                .child(ticket_status(view.net_quantity(), view.working_orders)),
        )
        .children(status_rows(
            state.trading.feedback.as_ref(),
            state
                .store
                .current()
                .and_then(|set| set.market_observation_error.as_ref())
                .map(|error| tr!(panels::TICKET_MARKET_UPDATE_FAILED, error = error))
                .as_deref(),
            theme,
        ))
}

fn radius(token: RadiusToken) -> Pixels {
    px(f32::from(token.logical_pixels()))
}

/// The frame every ticket field and statistic shares.
fn field_frame(theme: &AerisTheme) -> Div {
    let colors = theme.colors;
    div()
        .h(px(FIELD_HEIGHT))
        .flex_none()
        .px_2()
        .flex()
        .items_center()
        .gap_2()
        .border(platform_border_width(theme))
        .border_color(gpui_color(field_border(theme)))
        .rounded(radius(RadiusToken::Df))
        .bg(gpui_color(colors.surface_secondary))
}

/// A field inside the switched-off bracket section: no edge, the disabled fill, muted text.
fn locked_field(theme: &AerisTheme) -> Div {
    let colors = theme.colors;
    field_frame(theme)
        .border_color(gpui::transparent_black())
        .bg(gpui_color(colors.disabled_bg))
        .text_color(gpui_color(colors.text_tertiary))
}

fn field_label(label: &'static str, color: ThemeColor) -> Div {
    div().flex_none().text_color(gpui_color(color)).child(label)
}

fn field_value(value: impl Into<SharedString>) -> Div {
    div()
        .flex_1()
        .min_w_0()
        .flex()
        .justify_end()
        .child(div().truncate().child(value.into()))
}

/// A ticket dropdown: a secondary trigger button with its label on the left and its value
/// against the caret.
fn select_trigger(
    id: &'static str,
    label: Option<&'static str>,
    value: impl Into<SharedString>,
    theme: &AerisTheme,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Button {
    let colors = theme.colors;
    let value = value.into();
    let button = Button::new(id, theme)
        .variant(ButtonVariant::Secondary)
        .trigger()
        .full_width()
        .text_xs()
        .caret(chevron(colors.text_secondary))
        .aria_label(label.map_or_else(|| value.clone(), |label| format!("{label}: {value}").into()))
        .on_click(on_click);
    match label {
        Some(label) => button
            .leading(field_label(label, colors.text_secondary))
            .child(field_value(value)),
        None => button.child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .font_weight(platform_font_weight(TypographyRole::Emphasis))
                .child(value),
        ),
    }
}

fn chevron(color: ThemeColor) -> Icon {
    header_icon(HugeIcon::ChevronDown)
        .with_size(px(12.0))
        .color(gpui_color(color))
}

/// A select field: its trigger plus, while open, its menu stretched under it.
fn ticket_select(
    app: &Entity<WorkspaceSurface>,
    id: &'static str,
    trigger: Button,
    menu: Option<MenuPanel>,
) -> MenuAnchor {
    let dismiss = app.clone();
    MenuAnchor::new(id, trigger)
        .full_width()
        .menu(menu)
        .on_dismiss(move |_, cx| {
            dismiss.update(cx, WorkspaceSurface::close_ticket_menu);
        })
}

fn select_menu(id: &'static str, theme: &AerisTheme) -> MenuPanel {
    MenuPanel::new(
        id,
        MenuPlacement::Anchored {
            side: MenuSide::Below,
            align: MenuAlign::Stretch,
        },
        theme,
    )
    .max_height(px(SELECT_MENU_MAX_HEIGHT))
    .animate_from(PopupAnimationOrigin::TOP_LEFT)
}

fn menu_toggle(
    app: &Entity<WorkspaceSurface>,
    menu: TicketMenu,
) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    let app = app.clone();
    move |_, _, cx| {
        app.update(cx, |surface, surface_cx| {
            surface.toggle_ticket_menu(menu, surface_cx);
        });
    }
}

fn symbol_field(state: &TradingOrderControlsState<'_>) -> impl IntoElement + use<> {
    let symbol = state.product.map_or_else(
        || tr!(panels::TICKET_CHOOSE_SYMBOL).to_string(),
        |product| product.display_symbol.clone(),
    );
    let open = state.app.clone();
    select_trigger(
        "ticket_symbol",
        None,
        symbol,
        state.theme,
        move |_, window, cx| {
            open.update(cx, |surface, surface_cx| {
                surface.open_chrome_overlay(ChromeOverlay::Instrument, window, surface_cx);
            });
        },
    )
}

/// The open and daily P/L the ticket shows, with their currency: the replay session's open
/// and realized P/L while the chart replays, the selected account's otherwise.
fn ticket_money<'a>(
    state: &TradingOrderControlsState<'a>,
    view: &TicketView<'a>,
) -> (
    &'a str,
    Option<aeris_trading::FixedPoint>,
    Option<aeris_trading::FixedPoint>,
) {
    if let Some(replay) = view.replay {
        let currency = replay.currency.as_deref().unwrap_or("USD");
        return (currency, replay.open_pnl, replay.realized_pnl);
    }
    let currency = view
        .account
        .map_or("USD", |account| account.currency.as_str());
    let zero_money = view
        .account
        .and_then(|account| aeris_trading::FixedPoint::try_new(0, account.currency_scale).ok());
    // A broker account whose venue is unreachable has no known open P/L.
    let open_pnl_known = state
        .store
        .current()
        .into_iter()
        .flat_map(|set| &set.account_pnl)
        .find(|pnl| {
            view.account
                .is_some_and(|account| account.id == pnl.account_id)
        })
        .is_none_or(|pnl| pnl.unrealized.is_some());
    let open_pnl = open_pnl_known
        .then(|| {
            view.position
                .map(|position| position.position.unrealized_pnl)
                .or(zero_money)
        })
        .flatten();
    let daily_pnl = view.account.and_then(|account| {
        let set = state.store.current()?;
        set.risk_meters
            .iter()
            .find(|meter| meter.account_id == account.id && meter.enabled)
            .map(|meter| meter.current_realized_pnl)
            .or_else(|| {
                set.account_pnl
                    .iter()
                    .find(|pnl| pnl.account_id == account.id)
                    .and_then(|pnl| pnl.broker_day_pnl)
            })
    });
    (currency, open_pnl, daily_pnl)
}

fn position_stats(state: &TradingOrderControlsState<'_>, view: &TicketView<'_>) -> Div {
    let theme = state.theme;
    let colors = theme.colors;
    let (currency, open_pnl, daily_pnl) = ticket_money(state, view);
    let net = view.net_quantity();
    let tint = match net.map(|net| net.units().signum()) {
        Some(1) => Some((colors.positive_subtle, colors.text_positive)),
        Some(-1) => Some((colors.negative_subtle, colors.text_negative)),
        _ => None,
    };
    // A long or short position tints its row with the side's subtle fill.
    let (label_color, value_color) = tint
        .map_or((colors.text_secondary, colors.text_primary), |(_, text)| {
            (text, text)
        });
    let open_qty = field_frame(theme)
        .justify_between()
        .when_some(tint, |row, (fill, _)| {
            row.border_color(gpui::transparent_black())
                .bg(gpui_color(fill))
        })
        .child(field_label(tr!(panels::TICKET_OPEN_QTY), label_color))
        .child(
            div()
                .flex_none()
                .font_weight(platform_font_weight(TypographyRole::Emphasis))
                .text_color(gpui_color(value_color))
                .child(net.map_or_else(|| "0".to_string(), format_quantity)),
        );
    div()
        .flex()
        .flex_col()
        .gap(px(GAP))
        .child(open_qty)
        .child(money_stat(
            tr!(panels::TICKET_OPEN_PNL),
            open_pnl,
            currency,
            theme,
        ))
        .child(money_stat(
            tr!(panels::TICKET_DAILY_PNL),
            daily_pnl,
            currency,
            theme,
        ))
}

fn money_stat(
    label: &'static str,
    value: Option<aeris_trading::FixedPoint>,
    currency: &str,
    theme: &AerisTheme,
) -> Div {
    let colors = theme.colors;
    let color = match value.map(|value| value.units().signum()) {
        Some(1) => colors.text_positive,
        Some(-1) => colors.text_negative,
        _ => colors.text_tertiary,
    };
    field_frame(theme)
        .justify_between()
        .child(field_label(label, colors.text_secondary))
        .child(
            div()
                .flex_none()
                .font_weight(platform_font_weight(TypographyRole::Emphasis))
                .text_color(gpui_color(color))
                .child(
                    value.map_or_else(|| "—".to_string(), |value| format_money(currency, value)),
                ),
        )
}

fn quantity_field(state: &TradingOrderControlsState<'_>) -> impl IntoElement + use<> {
    let theme = state.theme;
    let colors = theme.colors;
    let quantity = state.trading.order_entry.quantity;
    let step = |id: &'static str, plus: bool| {
        let app = state.app.clone();
        let aria = if plus {
            tr!(panels::TICKET_INCREASE_QUANTITY)
        } else {
            tr!(panels::TICKET_DECREASE_QUANTITY)
        };
        step_button(id, plus, aria, theme).on_click(move |_, window, cx| {
            app.update(cx, |surface, surface_cx| {
                surface.set_order_quantity(quantity.stepped(plus), window, surface_cx);
            });
        })
    };
    field_frame(theme)
        .when(state.quantity.ticket_invalid(), |field| {
            field.border_color(gpui_color(colors.danger))
        })
        .child(field_label(tr!(panels::TICKET_QTY), colors.text_secondary))
        .child(super::order_quantity::ticket_quantity_field(state.quantity))
        .child(
            div()
                .flex_none()
                .flex()
                .gap(px(2.0))
                .mr(px(-4.0))
                .child(step("ticket_quantity_decrement", false))
                .child(step("ticket_quantity_increment", true)),
        )
}

/// A ghost button sized to sit inside the quantity or price field; its glyph is smaller than
/// a button icon, so it is a child rather than the button's icon.
fn step_button(
    id: &'static str,
    plus: bool,
    aria_label: &'static str,
    theme: &AerisTheme,
) -> Button {
    Button::new(id, theme)
        .variant(ButtonVariant::Ghost)
        .button_size(ButtonSize::Sm)
        .aria_label(aria_label)
        .size(px(STEP_BUTTON_SIZE))
        .p_0()
        .justify_center()
        .child(
            header_icon(if plus { HugeIcon::Add } else { HugeIcon::Minus })
                .with_size(px(12.0))
                .color(gpui_color(theme.colors.text_secondary)),
        )
}

fn broker_field(state: &TradingOrderControlsState<'_>, view: &TicketView<'_>) -> MenuAnchor {
    let theme = state.theme;
    let open = state.controls.open_menu == Some(TicketMenu::Broker);
    let menu = open.then(|| {
        select_menu("ticket_broker_menu", theme).children(TicketBroker::ALL.map(|broker| {
            let account = state
                .store
                .current()
                .and_then(|set| first_account(set, broker))
                .map(|account| account.id.clone());
            let choose = state.app.clone();
            MenuRow::compact(
                ("ticket_broker_option", broker as usize),
                broker.label(),
                theme,
            )
            .checked(view.broker == Some(broker))
            .disabled(account.is_none())
            .on_click(move |_, _, cx| {
                let Some(account) = account.clone() else {
                    return;
                };
                choose.update(cx, |surface, surface_cx| {
                    let selected_broker = surface.lifecycle.trading_store().and_then(|store| {
                        let store = store.read(surface_cx);
                        let id = surface
                            .trading_pnl
                            .order_entry
                            .selected_account_id
                            .as_ref()?;
                        store
                            .current()?
                            .accounts
                            .iter()
                            .find(|account| &account.id == id)
                            .and_then(TicketBroker::of)
                    });
                    if selected_broker == Some(broker) {
                        surface.close_ticket_menu(surface_cx);
                    } else {
                        surface.select_trading_account(account, surface_cx);
                    }
                });
            })
        }))
    });
    let value = view.broker.map_or(tr!(panels::CHOOSE), TicketBroker::label);
    ticket_select(
        state.app,
        "ticket_broker_field",
        select_trigger(
            "ticket_broker",
            Some(tr!(panels::TICKET_BROKER)),
            value,
            theme,
            menu_toggle(state.app, TicketMenu::Broker),
        ),
        menu,
    )
}

/// The account a broker choice switches to: a connected broker account before one whose
/// venue is unreachable.
fn first_account(
    set: &aeris_trading_runtime::WorkingSet,
    broker: TicketBroker,
) -> Option<&aeris_trading::TradingAccount> {
    let mut accounts = set
        .accounts
        .iter()
        .filter(|account| TicketBroker::of(account) == Some(broker));
    let first = accounts.clone().next();
    accounts
        .find(|account| {
            broker == TicketBroker::Practice || set.connected_broker_accounts.contains(&account.id)
        })
        .or(first)
}

fn account_field(state: &TradingOrderControlsState<'_>, view: &TicketView<'_>) -> MenuAnchor {
    let theme = state.theme;
    let open = state.controls.open_menu == Some(TicketMenu::Account);
    let menu = open.then(|| {
        let accounts = state
            .store
            .current()
            .into_iter()
            .flat_map(|set| {
                set.accounts.iter().filter(move |account| {
                    view.broker.is_some()
                        && TicketBroker::of(account) == view.broker
                        && (account.environment == aeris_trading::AccountEnvironment::Simulated
                            || set.connected_broker_accounts.contains(&account.id)
                            || view
                                .account
                                .is_some_and(|selected| selected.id == account.id))
                })
            })
            .enumerate();
        select_menu("ticket_account_menu", theme).children(accounts.map(|(index, account)| {
            let choose = state.app.clone();
            let account_id = account.id.clone();
            let mut row = MenuRow::compact(
                ("ticket_account_option", index),
                account.display_name.clone(),
                theme,
            )
            .checked(
                view.account
                    .is_some_and(|selected| selected.id == account.id),
            );
            if TicketBroker::of(account) == Some(TicketBroker::Broker)
                && !state
                    .store
                    .current()
                    .is_some_and(|set| set.connected_broker_accounts.contains(&account.id))
            {
                row = row.detail(tr!(panels::TICKET_NOT_CONNECTED));
            }
            row.on_click(move |_, _, cx| {
                choose.update(cx, |surface, surface_cx| {
                    surface.select_trading_account(account_id.clone(), surface_cx);
                });
            })
        }))
    });
    let value = view.account.map_or_else(
        || tr!(panels::CHOOSE).to_string(),
        |account| account.display_name.clone(),
    );
    ticket_select(
        state.app,
        "ticket_account_field",
        select_trigger(
            "ticket_account",
            Some(tr!(panels::TICKET_ACCOUNT)),
            value,
            theme,
            menu_toggle(state.app, TicketMenu::Account),
        ),
        menu,
    )
}

/// A typed tick distance: the editable field while `enabled`, else its value, muted.
fn ticks_value(
    state: &TradingOrderControlsState<'_>,
    number: TicketNumber,
    enabled: bool,
) -> AnyElement {
    if enabled {
        Input::new(state.controls.input(number))
            .appearance(false)
            .bordered(false)
            .flex_1()
            .into_any_element()
    } else {
        field_value(number.text(&state.trading.order_entry.ticket))
            .text_color(gpui_color(state.theme.colors.text_tertiary))
            .into_any_element()
    }
}

/// The touch a ticket price is measured from, in price units.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct TicketTouch {
    bid: Option<i64>,
    ask: Option<i64>,
    tick: Option<i64>,
}

impl TicketTouch {
    /// The book's best bid and ask on its price grid.
    fn of_frame(frame: &aeris_market_data::OrderBookFrame) -> Self {
        Self {
            bid: frame.best_bid.as_ref().map(|level| level.price),
            ask: frame.best_ask.as_ref().map(|level| level.price),
            tick: frame.price_increment,
        }
    }

    /// A replaying chart's touch: the newest revealed close is both the bid and the ask.
    const fn of_replay(replay: super::bar_replay_trading::ReplayTouch) -> Self {
        Self {
            bid: Some(replay.close_units),
            ask: Some(replay.close_units),
            tick: replay.tick_units,
        }
    }

    /// The price a percent bracket is measured from: the order's own price, or for a market
    /// order the touch it takes (the ask for a buy, the bid for a sell).
    const fn entry_reference(
        self,
        side: aeris_trading::OrderSide,
        price_units: Option<i64>,
    ) -> Option<i64> {
        match (price_units, side) {
            (Some(price), _) => Some(price),
            (None, aeris_trading::OrderSide::Buy) => self.ask,
            (None, aeris_trading::OrderSide::Sell) => self.bid,
        }
    }
}

/// Unit for the OCO stop and target distances.
fn unit_picker(state: &TradingOrderControlsState<'_>) -> TabList {
    let selected = state.trading.order_entry.ticket.distance_unit;
    let mut picker = TabList::segmented(
        "ticket_distance_units",
        tr!(order_templates::DISTANCE_UNIT_LABEL),
        state.theme,
    )
    .flex_none();
    for (index, (unit, label)) in [
        (DistanceUnit::Ticks, order_templates::UNIT_TICKS),
        (DistanceUnit::Percent, panels::TICKET_UNIT_PERCENT),
    ]
    .into_iter()
    .enumerate()
    {
        let app = state.app.clone();
        picker = picker.child(
            Tab::new(("ticket_distance_unit", index), state.theme)
                .segment()
                .selected(unit == selected)
                .on_click(move |_, window, cx| {
                    app.update(cx, |surface, surface_cx| {
                        surface.set_ticket_distance_unit(unit, window, surface_cx);
                    });
                })
                .child(tr!(label)),
        );
    }
    picker
}

/// Whether `intent` targets the order ticket's synthetic Limit draft line on the chart.
pub(super) fn is_ticket_limit_draft_intent(intent: &ChartTradingIntent) -> bool {
    intent.order_id.as_ref().is_some_and(|id| {
        matches!(
            id.as_str(),
            TICKET_LIMIT_DRAFT_ORDER_ID | TICKET_LIMIT_DRAFT_STOP_ID | TICKET_LIMIT_DRAFT_TARGET_ID
        )
    })
}

/// Converts a chart drag price to fixed-point units on `price_scale`, snapping to `tick` when
/// the instrument defines a positive price increment.
pub(super) fn snapped_chart_price_units(
    price: f64,
    price_scale: u32,
    tick: Option<i64>,
) -> Option<i64> {
    if !price.is_finite() || price <= 0.0 {
        return None;
    }
    let multiplier = 10_f64.powi(i32::try_from(price_scale).ok()?);
    let scaled = price * multiplier;
    if !scaled.is_finite() {
        return None;
    }
    // Count complete half ticks before rounding up to a whole tick. Doubling
    // preserves the fractional boundary without converting the tick to f64.
    let tick = tick.filter(|tick| *tick > 0).unwrap_or(1);
    let half_ticks = (scaled * 2.0).to_u64()? / u64::try_from(tick).ok()?;
    let snapped = i64::try_from(half_ticks.div_ceil(2))
        .ok()?
        .checked_mul(tick)?;
    (snapped > 0).then_some(snapped)
}

/// Builds the chart working-order projection for the ticket's Limit draft line using the
/// user-selected Buy or Sell side.
fn build_ticket_limit_draft_order(
    price_units: i64,
    price_scale: u8,
    side: aeris_trading::OrderSide,
    quantity: f64,
) -> Option<ChartWorkingOrder> {
    let price = chart_decimal(price_units, price_scale)?;
    let side = match side {
        aeris_trading::OrderSide::Buy => ChartOrderSide::Buy,
        aeris_trading::OrderSide::Sell => ChartOrderSide::Sell,
    };
    Some(ChartWorkingOrder {
        id: ChartOrderId::new(TICKET_LIMIT_DRAFT_ORDER_ID).ok()?,
        account_id: None,
        pane_index: 0,
        price_scale: ChartTradingPriceScale::Right,
        side,
        kind: ChartOrderKind::Limit,
        role: ChartOrderRole::Working,
        status: ChartOrderStatus::Working,
        price,
        stop_price: None,
        trailing_trigger_price: None,
        break_even_trigger_price: None,
        quantity,
        filled_quantity: 0.0,
        position_id: None,
        parent_order_id: None,
        bracket_id: None,
        oco_group_id: None,
        revision: 0,
        annotations: Vec::new(),
    })
}

/// Buy and Sell, the only order buttons: each names its side and quantity and what it sends.
fn submit_buttons(state: &TradingOrderControlsState<'_>, view: &TicketView<'_>) -> Div {
    div()
        .mt_1()
        .grid()
        .grid_cols(2)
        .gap(px(GAP))
        .child(order_button(state, view, aeris_trading::OrderSide::Buy))
        .child(order_button(state, view, aeris_trading::OrderSide::Sell))
}

/// Cancel all and Flatten, the default buttons under the order buttons.
fn action_buttons(state: &TradingOrderControlsState<'_>, view: &TicketView<'_>) -> Div {
    div()
        .grid()
        .grid_cols(2)
        .gap(px(GAP))
        .child(cancel_button(state, view).full_width())
        .child(flat_button(state, view).full_width())
}

/// What a Buy or Sell button says: its side and quantity, and what it will send.
fn order_button_face(
    side: aeris_trading::OrderSide,
    quantity: impl std::fmt::Display,
    summary: String,
) -> Div {
    let quantity = quantity.to_string();
    let title = match side {
        aeris_trading::OrderSide::Buy => tr!(panels::TICKET_BUY_QUANTITY, quantity = quantity),
        aeris_trading::OrderSide::Sell => tr!(panels::TICKET_SELL_QUANTITY, quantity = quantity),
    };
    div()
        .flex()
        .flex_col()
        .items_center()
        .gap(px(2.0))
        .child(title)
        .child(
            div()
                .text_size(px(11.0))
                .line_height(px(12.0))
                .child(summary),
        )
}

fn order_button(
    state: &TradingOrderControlsState<'_>,
    view: &TicketView<'_>,
    side: aeris_trading::OrderSide,
) -> Button {
    let enabled = view.ready;
    let summary = tr!(panels::TICKET_SUMMARY_MARKET).to_string();
    let app = state.app.clone();
    let terminal = state.terminal.clone();
    let quantity = state.trading.order_entry.quantity;
    let side_id = match side {
        aeris_trading::OrderSide::Buy => "ticket_buy",
        aeris_trading::OrderSide::Sell => "ticket_sell",
    };
    Button::new(side_id, state.theme)
        .variant(trade_variant(side))
        .h(px(40.0))
        .full_width()
        .disabled(!enabled)
        .child(order_button_face(side, quantity, summary))
        .on_click(move |_, window, cx| {
            terminal.update(cx, |terminal, terminal_cx| {
                terminal.request_ticket_order(app.clone(), side, None, window, terminal_cx);
            });
        })
}

/// Cancels every working order of the selected account, or of the replay while the chart
/// replays; it needs no book.
fn cancel_button(state: &TradingOrderControlsState<'_>, view: &TicketView<'_>) -> Button {
    let app = state.app.clone();
    let account = view.account_key();
    Button::new("ticket_cancel", state.theme)
        .variant(ButtonVariant::Default)
        .label(tr!(panels::TICKET_CANCEL_ALL))
        .aria_label(tr!(panels::TICKET_CANCEL_WORKING))
        .disabled(view.replay.is_none() && account.is_none())
        .on_click(move |_, _, cx| {
            if app.read(cx).recording_replay_on() {
                app.read(cx).refuse_recording_replay_order();
                return;
            }
            if app.read(cx).bar_replay_on(cx) {
                app.update(cx, WorkspaceSurface::cancel_bar_replay_orders);
                return;
            }
            let service = app.read(cx).lifecycle.trading().clone();
            let feedback = app.read(cx).lifecycle.trading_feedback().clone();
            let pane = app.read(cx).trading_pane_token.clone();
            aeris_desktop::trading::cancel_simulated_account(
                &service,
                &feedback,
                &pane,
                account.clone(),
                cx,
            );
        })
}

/// Cancels the selected account's orders on this instrument and closes its position, or the
/// replay's while the chart replays.
fn flat_button(state: &TradingOrderControlsState<'_>, view: &TicketView<'_>) -> Button {
    let app = state.app.clone();
    let instrument = state
        .product
        .map(|product| product.instrument_id.clone())
        .or_else(|| state.frame.map(|frame| frame.instrument_id.clone()));
    let account = view.account_key();
    Button::new("ticket_flat", state.theme)
        .variant(ButtonVariant::Default)
        .label(tr!(panels::TICKET_FLAT))
        .aria_label(tr!(panels::TICKET_FLATTEN))
        .disabled((view.replay.is_none() && account.is_none()) || instrument.is_none())
        .on_click(move |_, _, cx| {
            if app.read(cx).recording_replay_on() {
                app.read(cx).refuse_recording_replay_order();
                return;
            }
            if app.read(cx).bar_replay_on(cx) {
                app.update(cx, WorkspaceSurface::flatten_bar_replay);
                return;
            }
            let Some(instrument) = instrument.as_ref() else {
                return;
            };
            let service = app.read(cx).lifecycle.trading().clone();
            let feedback = app.read(cx).lifecycle.trading_feedback().clone();
            let pane = app.read(cx).trading_pane_token.clone();
            aeris_desktop::trading::flatten_simulated_account_for(
                &service,
                &feedback,
                &pane,
                instrument,
                account.clone(),
                cx,
            );
        })
}

/// The order template the ticket, the trading shortcuts and the chart trade bar place their
/// brackets with; None keeps the ticket's own bracket.
fn template_menu(
    state: &TradingOrderControlsState<'_>,
    saved: Option<&[OrderTemplate]>,
    choice: &OrderTemplateChoice,
) -> MenuPanel {
    let theme = state.theme;
    let terminal = state.terminal.clone();
    let app = state.app.clone();
    let none = MenuRow::compact(
        "ticket_order_template_none",
        tr!(order_templates::NONE),
        theme,
    )
    .detail(tr!(order_templates::NONE_DETAIL))
    .checked(*choice == OrderTemplateChoice::None)
    .on_click(move |_, _, cx| {
        terminal.update(cx, |terminal, terminal_cx| {
            terminal.select_order_template(None, terminal_cx);
        });
        app.update(cx, WorkspaceSurface::close_ticket_menu);
    });
    let templates = saved
        .unwrap_or_default()
        .iter()
        .enumerate()
        .map(|(index, template)| {
            let chosen = matches!(choice, OrderTemplateChoice::Template(chosen)
                    if chosen.template_id == template.template_id);
            order_template_row(state, index, template, chosen)
        });
    let terminal = state.terminal.clone();
    let app = state.app.clone();
    let new = MenuRow::compact(
        "ticket_order_template_new",
        tr!(order_templates::NEW_TEMPLATE),
        theme,
    )
    .leading_icon(header_icon(HugeIcon::Add))
    .on_click(move |_, window, cx| {
        app.update(cx, WorkspaceSurface::close_ticket_menu);
        terminal.update(cx, |terminal, terminal_cx| {
            terminal.open_order_template_editor(OrderTemplateDraft::New, window, terminal_cx);
        });
    });
    select_menu("ticket_order_template_menu", theme).children(
        std::iter::once(none)
            .chain(templates)
            .chain(std::iter::once(new)),
    )
}
fn order_template_field(state: &TradingOrderControlsState<'_>) -> Div {
    let theme = state.theme;
    let colors = theme.colors;
    let saved = state
        .store
        .current()
        .map(|set| set.order_templates.as_slice());
    let choice = OrderTemplateChoice::resolve(saved, state.order_template);
    let open = state.controls.open_menu == Some(TicketMenu::OrderTemplate);
    let menu = open.then(|| template_menu(state, saved, &choice));
    let value = match &choice {
        OrderTemplateChoice::None => tr!(order_templates::NONE).to_string(),
        OrderTemplateChoice::Template(template) => template.name.clone(),
        OrderTemplateChoice::Missing => tr!(order_templates::MISSING_VALUE).to_string(),
    };
    let note = match choice {
        OrderTemplateChoice::None => None,
        OrderTemplateChoice::Template(_) => Some((
            tr!(order_templates::OVERRIDES_BRACKET),
            colors.text_secondary,
        )),
        OrderTemplateChoice::Missing => {
            Some((tr!(order_templates::SELECTED_MISSING), colors.text_danger))
        }
    };
    div()
        .flex()
        .flex_col()
        .gap(px(GAP))
        .child(ticket_select(
            state.app,
            "ticket_order_template_field",
            select_trigger(
                "ticket_order_template",
                Some(tr!(order_templates::TICKET_LABEL)),
                value,
                theme,
                menu_toggle(state.app, TicketMenu::OrderTemplate),
            ),
            menu,
        ))
        .children(note.map(|(text, color)| {
            div()
                .debug_selector(|| "ticket_order_template_note".into())
                .mx(px(2.0))
                .text_size(px(11.0))
                .text_color(gpui_color(color))
                .child(text)
        }))
}

/// A saved template: choosing it also sets this ticket's quantity to the template's default
/// quantity, and its buttons edit, duplicate or delete it.
fn order_template_row(
    state: &TradingOrderControlsState<'_>,
    index: usize,
    template: &OrderTemplate,
    chosen: bool,
) -> MenuRow {
    let theme = state.theme;
    let actions = template_actions(state, index, template);
    let terminal = state.terminal.clone();
    let app = state.app.clone();
    let key = order_template_key(&template.template_id);
    let quantity = aeris_desktop::trading::OrderQuantity::whole(u64::from(template.quantity));
    MenuRow::compact(
        ("ticket_order_template_option", index),
        template.name.clone(),
        theme,
    )
    .detail(tr!(
        order_templates::TEMPLATE_DETAIL,
        quantity = template.quantity,
        stop = match template.distance_unit {
            DistanceUnit::Ticks => template.stop_offset.to_string(),
            DistanceUnit::Percent => format!("{}%", percent_distance_text(template.stop_offset)),
        }
    ))
    .checked(chosen)
    .trailing(actions)
    .on_click(move |_, window, cx| {
        terminal.update(cx, |terminal, terminal_cx| {
            terminal.select_order_template(key, terminal_cx);
        });
        app.update(cx, |surface, surface_cx| {
            if let Some(quantity) = quantity {
                surface.set_order_quantity(quantity, window, surface_cx);
            }
            surface.close_ticket_menu(surface_cx);
        });
    })
}
fn template_actions(
    state: &TradingOrderControlsState<'_>,
    index: usize,
    template: &OrderTemplate,
) -> Div {
    let name = template.name.as_str();
    let edit = template.clone();
    let duplicate = template.clone();
    let delete = template.clone();
    div()
        .flex()
        .items_center()
        .gap_1()
        .child(order_template_action(
            state,
            ("ticket_order_template_edit", index),
            HugeIcon::Settings,
            tr!(order_templates::EDIT_ARIA, name = name),
            move |terminal, window, cx| {
                terminal.open_order_template_editor(
                    OrderTemplateDraft::Edit(edit.clone()),
                    window,
                    cx,
                );
            },
        ))
        .child(order_template_action(
            state,
            ("ticket_order_template_duplicate", index),
            HugeIcon::Copy,
            tr!(order_templates::DUPLICATE_ARIA, name = name),
            move |terminal, window, cx| {
                terminal.open_order_template_editor(
                    OrderTemplateDraft::Duplicate(duplicate.clone()),
                    window,
                    cx,
                );
            },
        ))
        .child(
            order_template_action(
                state,
                ("ticket_order_template_delete", index),
                HugeIcon::Trash,
                tr!(order_templates::DELETE_ARIA, name = name),
                move |terminal, _, cx| {
                    terminal.request_order_template_delete(delete.clone(), cx);
                },
            )
            .danger_on_hover(),
        )
}

/// A template row's button; it closes the menu and does not choose the row.
fn order_template_action(
    state: &TradingOrderControlsState<'_>,
    id: (&'static str, usize),
    icon: HugeIcon,
    aria: String,
    run: impl Fn(&mut TerminalApp, &mut Window, &mut Context<TerminalApp>) + 'static,
) -> Button {
    let terminal = state.terminal.clone();
    let app = state.app.clone();
    Button::new(id, state.theme)
        .variant(ButtonVariant::Ghost)
        .button_size(ButtonSize::Sm)
        .icon(header_icon(icon))
        .aria_label(aria)
        .tab_stop(false)
        .on_click(move |_, window, cx| {
            app.update(cx, WorkspaceSurface::close_ticket_menu);
            terminal.update(cx, |terminal, terminal_cx| {
                run(terminal, window, terminal_cx);
            });
            cx.stop_propagation();
        })
}

fn bracket_header(state: &TradingOrderControlsState<'_>) -> Div {
    let toggle = state.app.clone();
    div()
        .p(px(2.0))
        .flex()
        .items_center()
        .justify_between()
        .font_weight(platform_font_weight(TypographyRole::Emphasis))
        .child(tr!(panels::TICKET_OCO_STRATEGY))
        .child(
            Switch::new(
                "ticket_bracket_switch",
                tr!(panels::TICKET_OCO_STRATEGY),
                state.trading.order_entry.ticket.bracket_enabled,
                state.theme,
            )
            .on_change(move |on, _, _, cx| {
                toggle.update(cx, |surface, surface_cx| {
                    surface.update_ticket(|ticket| ticket.bracket_enabled = on, surface_cx);
                });
            }),
        )
}

/// Only paired brackets exist: the owner's bracket template always carries one stop and at
/// least one target, so the single-leg modes are listed but cannot be chosen.
const BRACKET_MODES: [(Text, bool); 3] = [
    (panels::TICKET_BRACKET_SL_TP, true),
    (panels::TICKET_BRACKET_SL_ONLY, false),
    (panels::TICKET_BRACKET_TP_ONLY, false),
];

fn bracket_mode(state: &TradingOrderControlsState<'_>, enabled: bool) -> AnyElement {
    let theme = state.theme;
    let colors = theme.colors;
    if enabled {
        let open = state.controls.open_menu == Some(TicketMenu::BracketMode);
        let menu = open.then(|| {
            select_menu("ticket_bracket_mode_menu", theme).children(
                BRACKET_MODES
                    .iter()
                    .enumerate()
                    .map(|(index, (label, available))| {
                        let choose = state.app.clone();
                        MenuRow::compact(("ticket_bracket_mode_option", index), label.get(), theme)
                            .checked(index == 0)
                            .disabled(!available)
                            .on_click(move |_, _, cx| {
                                choose.update(cx, WorkspaceSurface::close_ticket_menu);
                            })
                    }),
            )
        });
        ticket_select(
            state.app,
            "ticket_bracket_mode_field",
            select_trigger(
                "ticket_bracket_mode",
                Some(tr!(panels::TICKET_MODE)),
                BRACKET_MODES[0].0.get(),
                theme,
                menu_toggle(state.app, TicketMenu::BracketMode),
            ),
            menu,
        )
        .into_any_element()
    } else {
        locked_field(theme)
            .child(field_label(tr!(panels::TICKET_MODE), colors.text_tertiary))
            .child(field_value(BRACKET_MODES[0].0.get()))
            .child(chevron(colors.text_tertiary))
            .into_any_element()
    }
}
fn bracket_fields(state: &TradingOrderControlsState<'_>, view: &TicketView<'_>) -> Div {
    let theme = state.theme;
    let colors = theme.colors;
    let enabled = state.trading.order_entry.ticket.bracket_enabled;
    let mode = bracket_mode(state, enabled);
    let leg = |label: &'static str, number: TicketNumber| {
        let field = if enabled {
            field_frame(theme).when(state.controls.invalid(number), |field| {
                field.border_color(gpui_color(colors.danger))
            })
        } else {
            locked_field(theme)
        };
        field
            .child(field_label(
                label,
                if enabled {
                    colors.text_secondary
                } else {
                    colors.text_tertiary
                },
            ))
            .child(ticks_value(state, number, enabled))
    };
    let (stop_label, target_label) = match state.trading.order_entry.ticket.distance_unit {
        DistanceUnit::Ticks => (tr!(panels::TICKET_SL_TICKS), tr!(panels::TICKET_TP_TICKS)),
        DistanceUnit::Percent => (
            tr!(panels::TICKET_SL_PERCENT),
            tr!(panels::TICKET_TP_PERCENT),
        ),
    };
    // Where the bracket's legs are held follows the account: a broker holds them on its
    // servers, while a practice bracket is managed here.
    let server_held = view.broker == Some(TicketBroker::Broker);
    div()
        .flex()
        .flex_col()
        .gap(px(GAP))
        .child(mode)
        .child(leg(stop_label, TicketNumber::Stop))
        .child(leg(target_label, TicketNumber::Target))
        .child(
            div()
                .flex()
                .gap_4()
                .px(px(2.0))
                .py_1()
                .text_color(gpui_color(colors.text_secondary))
                .child(held_by(
                    tr!(panels::TICKET_SERVER),
                    server_held,
                    enabled,
                    theme,
                ))
                .child(held_by(
                    tr!(panels::TICKET_CLIENT),
                    !server_held,
                    enabled,
                    theme,
                )),
        )
}

/// One read-only choice of where a bracket is held, drawn as a radio.
fn held_by(label: &'static str, selected: bool, enabled: bool, theme: &AerisTheme) -> Div {
    let colors = theme.colors;
    let (ring, dot) = match (enabled, selected) {
        (true, true) => (colors.primary, Some(colors.primary)),
        (false, true) => (colors.border_secondary, Some(colors.text_tertiary)),
        (_, false) => (colors.border_primary, None),
    };
    div()
        .flex()
        .items_center()
        .gap_1p5()
        .when(!enabled, |row| {
            row.text_color(gpui_color(colors.text_tertiary))
        })
        .child(
            div()
                .size(px(12.0))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .rounded(radius(RadiusToken::Full))
                .border(platform_border_width(theme))
                .border_color(gpui_color(ring))
                .children(dot.map(|dot| {
                    div()
                        .size(px(6.0))
                        .rounded(radius(RadiusToken::Full))
                        .bg(gpui_color(dot))
                })),
        )
        .child(label)
}

/// The position and order count the ticket's status line names, such as
/// `Short 1 · no working orders`.
pub(super) fn ticket_status(
    net: Option<aeris_trading::FixedPoint>,
    working_orders: usize,
) -> String {
    let side = match net {
        Some(net) if net.units() > 0 => {
            tr!(panels::TICKET_SIDE_LONG, quantity = format_quantity(net))
        }
        Some(net) if net.units() < 0 => tr!(
            panels::TICKET_SIDE_SHORT,
            quantity = format_quantity(net).trim_start_matches('-')
        ),
        _ => tr!(panels::TICKET_SIDE_FLAT).to_string(),
    };
    let orders = if working_orders == 0 {
        tr!(panels::TICKET_NO_WORKING_ORDERS).to_string()
    } else {
        tr_count!(panels::TICKET_WORKING_ORDERS, working_orders)
    };
    tr!(panels::TICKET_STATUS_LINE, side = side, orders = orders)
}

/// An exact quantity without trailing fractional zeros.
pub(super) fn format_quantity(value: aeris_trading::FixedPoint) -> String {
    let scale = u32::from(value.scale());
    let units = value.units();
    let sign = if units < 0 { "-" } else { "" };
    let magnitude = u128::from(units.unsigned_abs());
    let base = 10_u128.pow(scale);
    let whole = magnitude / base;
    let fraction = format!("{:0width$}", magnitude % base, width = scale as usize);
    let fraction = fraction.trim_end_matches('0');
    if fraction.is_empty() {
        format!("{sign}{whole}")
    } else {
        format!("{sign}{whole}.{fraction}")
    }
}

pub(super) fn format_money(currency: &str, value: aeris_trading::FixedPoint) -> String {
    let scale = usize::from(value.scale());
    let units = value.units();
    let sign = if units < 0 { "-" } else { "" };
    let magnitude = units.unsigned_abs();
    let base = 10_u64.saturating_pow(u32::try_from(scale).unwrap_or(18));
    format!(
        "{sign}{currency} {}.{:0scale$}",
        magnitude / base,
        magnitude % base,
        scale = scale
    )
}

pub(super) const fn trade_variant(side: aeris_trading::OrderSide) -> ButtonVariant {
    match side {
        aeris_trading::OrderSide::Buy => ButtonVariant::Primary,
        aeris_trading::OrderSide::Sell => ButtonVariant::Danger,
    }
}

fn status_rows(
    feedback: Option<&aeris_desktop::trading::TradingCommandFeedback>,
    market_error: Option<&str>,
    theme: &AerisTheme,
) -> Vec<Div> {
    feedback
        .map(|feedback| {
            div()
                .mx(px(2.0))
                .text_size(px(11.0))
                .text_color(gpui_color(if feedback.is_error {
                    theme.colors.danger
                } else {
                    theme.colors.text_tertiary
                }))
                .child(feedback.message.clone())
        })
        .into_iter()
        .chain(market_error.map(|error| {
            div()
                .mx(px(2.0))
                .text_size(px(11.0))
                .text_color(gpui_color(theme.colors.danger))
                .child(error.to_string())
        }))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn broker_ticket_uses_registered_venue_display_name() {
        let descriptor = aeris_market_providers::built_in_provider_presentations()
            .iter()
            .find(|descriptor| {
                descriptor.broker_venue_id == Some(aeris_trading::venue::BROKER_VENUE_ID)
            })
            .expect("attached broker venue has a presentation");
        assert_eq!(TicketBroker::Broker.label(), descriptor.display_name);
        assert_eq!(TicketBroker::Practice.label(), "Practice");
    }

    fn point(units: i64, scale: u8) -> aeris_trading::FixedPoint {
        aeris_trading::FixedPoint::try_new(units, scale).expect("fixed point")
    }

    #[test]
    fn market_buttons_use_the_dedicated_trade_variants() {
        // The variants' token ramps are covered in `native_ui::button`.
        use aeris_trading::OrderSide::{Buy, Sell};
        assert_eq!(trade_variant(Buy), ButtonVariant::Primary);
        assert_eq!(trade_variant(Sell), ButtonVariant::Danger);
    }

    #[test]
    fn typed_ticks_stay_within_each_fields_range() {
        let parse = |text| TicketNumber::parse(text, DistanceUnit::Ticks);
        assert_eq!(parse("0"), None);
        assert_eq!(parse("16"), Some(16));
        for rejected in ["", "-1", "1.5", "1000", "ten"] {
            assert_eq!(parse(rejected), None, "{rejected:?}");
        }
        let mut settings = TicketSettings::default();
        assert_eq!(settings.bracket(), None);
        settings.bracket_enabled = true;
        assert_eq!(
            settings.bracket().map(|bracket| bracket.ticks(None, None)),
            Some(Ok(aeris_desktop::trading::TicketBracket {
                stop_ticks: 8,
                target_ticks: 16
            }))
        );
    }

    #[test]
    fn typed_percents_have_at_most_two_decimals_and_read_back_the_same() {
        let parse = |text| TicketNumber::parse(text, DistanceUnit::Percent);
        assert_eq!(parse("0"), None);
        assert_eq!(parse(" 0.25 "), Some(25));
        assert_eq!(parse(".5"), Some(50));
        assert_eq!(parse("1."), Some(100));
        assert_eq!(parse("50"), Some(5_000));
        for rejected in ["", ".", "-1", "0.125", "50.01", "1e2", "1,5", "ten"] {
            assert_eq!(parse(rejected), None, "{rejected:?}");
        }
        assert_eq!(percent_distance_text(25), "0.25");
        assert_eq!(percent_distance_text(5_000), "50.00");
        let mut settings = TicketSettings::default();
        settings.set_distance_unit(DistanceUnit::Percent);
        assert_eq!(TicketNumber::Stop.text(&settings), "0.10");
        assert_eq!(TicketNumber::Target.text(&settings), "0.20");
    }

    #[test]
    fn percent_distances_become_ticks_of_the_price_they_measure_from() {
        use aeris_trading::OrderSide::{Buy, Sell};
        // A 20,000.00 book on a 0.25 grid, in hundredths.
        let touch = TicketTouch {
            bid: Some(1_999_975),
            ask: Some(2_000_000),
            tick: Some(25),
        };
        assert_eq!(touch.entry_reference(Sell, None), touch.bid);
        assert_eq!(touch.entry_reference(Buy, Some(100)), Some(100));
        let bracket = TicketBracketDistances {
            unit: DistanceUnit::Percent,
            stop: 10,
            target: 25,
        };
        // A market buy's bracket is measured from the ask it takes.
        let reference = touch.entry_reference(Buy, None);
        assert_eq!(reference, Some(2_000_000));
        assert_eq!(
            bracket.ticks(reference, touch.tick),
            Ok(aeris_desktop::trading::TicketBracket {
                stop_ticks: 80,
                target_ticks: 200
            })
        );
        assert!(bracket.ticks(None, touch.tick).is_err());
        assert!(bracket.ticks(reference, None).is_err());
    }

    #[test]
    fn the_status_line_names_the_position_and_working_orders() {
        assert_eq!(
            ticket_status(Some(point(-1, 0)), 0),
            "Short 1 · no working orders"
        );
        assert_eq!(
            ticket_status(Some(point(2, 0)), 1),
            "Long 2 · 1 working order"
        );
        assert_eq!(ticket_status(None, 3), "Flat · 3 working orders");
        assert_eq!(
            ticket_status(Some(point(0, 0)), 0),
            "Flat · no working orders"
        );
    }

    #[test]
    fn trading_projection_baseline_ticket_account_and_status_labels() {
        let mut account = aeris_trading::TradingAccount {
            id: aeris_trading::TradingAccountId::try_new("fixture-account").expect("account"),
            display_name: "Fixture practice".to_string(),
            environment: aeris_trading::AccountEnvironment::Simulated,
            venue_id: "aeris-sim".to_string(),
            broker_ref: None,
            currency: "USD".to_string(),
            currency_scale: 2,
            starting_equity: None,
        };
        assert_eq!(
            TicketBroker::of(&account).map(TicketBroker::label),
            Some("Practice")
        );
        assert_eq!(account.display_name, "Fixture practice");
        assert_eq!(ticket_status(None, 2), "Flat · 2 working orders");
        account.environment = aeris_trading::AccountEnvironment::Demo;
        account.venue_id = aeris_trading::venue::BROKER_VENUE_ID.to_string();
        let broker_label = aeris_market_providers::built_in_provider_presentations()
            .iter()
            .find(|descriptor| descriptor.broker_venue_id == Some(account.venue_id.as_str()))
            .map(|descriptor| descriptor.display_name);
        assert_eq!(
            TicketBroker::of(&account).map(TicketBroker::label),
            broker_label
        );
        account.environment = aeris_trading::AccountEnvironment::Live;
        assert_eq!(
            TicketBroker::of(&account).map(TicketBroker::label),
            broker_label
        );
        account.venue_id = "retired-venue".to_string();
        assert_eq!(TicketBroker::of(&account), None);
    }

    #[test]
    fn quantities_and_money_keep_their_exact_scale() {
        assert_eq!(format_quantity(point(-1, 0)), "-1");
        assert_eq!(format_quantity(point(1_500, 3)), "1.5");
        assert_eq!(format_quantity(point(-5, 8)), "-0.00000005");
        assert_eq!(format_quantity(point(2_000, 3)), "2");
        assert_eq!(format_money("USD", point(-12_345_678, 2)), "-USD 123456.78");
    }

    #[test]
    fn limit_draft_order_uses_explicit_user_side() {
        // User-selected Buy stays Buy even above the ask; Sell stays Sell even below the bid.
        let buy_draft =
            build_ticket_limit_draft_order(10_150, 2, aeris_trading::OrderSide::Buy, 2.0)
                .expect("buy draft order");
        assert_eq!(buy_draft.id.as_str(), TICKET_LIMIT_DRAFT_ORDER_ID);
        assert_eq!(buy_draft.side, ChartOrderSide::Buy);
        assert_eq!(buy_draft.kind, ChartOrderKind::Limit);
        assert_eq!(buy_draft.status, ChartOrderStatus::Working);
        assert_eq!(buy_draft.price, 101.5);
        assert_eq!(buy_draft.quantity, 2.0);
        assert_eq!(buy_draft.annotations.len(), 0);

        let sell_draft =
            build_ticket_limit_draft_order(9_850, 2, aeris_trading::OrderSide::Sell, 1.0)
                .expect("sell draft order");
        assert_eq!(sell_draft.side, ChartOrderSide::Sell);
        assert_eq!(sell_draft.price, 98.5);

        let intent = ChartTradingIntent {
            sequence: 1,
            action: ChartTradingIntentAction::ModifyOrder,
            account_id: None,
            drawing_id: None,
            order_id: Some(buy_draft.id),
            position_id: None,
            pane_index: None,
            price_scale: None,
            side: None,
            kind: None,
            role: None,
            price: Some(99.75),
            price_tick_index: None,
            stop_price: None,
            stop_loss_price: None,
            take_profit_price: None,
            quantity: None,
            bracket_id: None,
            oco_group_id: None,
            base_revision: 0,
        };
        assert!(is_ticket_limit_draft_intent(&intent));
    }

    #[test]
    fn chart_drag_rounds_once_at_the_half_tick() {
        for (price, expected) in [
            (100.0, 10_000),
            (100.125_f64.next_down(), 10_000),
            (100.125, 10_025),
            (100.125_f64.next_up(), 10_025),
        ] {
            assert_eq!(
                snapped_chart_price_units(price, 2, Some(25)),
                Some(expected)
            );
        }
        assert_eq!(snapped_chart_price_units(14.99, 0, Some(10)), Some(10));
        assert_eq!(snapped_chart_price_units(15.0, 0, Some(10)), Some(20));
        assert_eq!(snapped_chart_price_units(4.99, 0, Some(10)), None);
        for tick in [None, Some(0), Some(-1)] {
            assert_eq!(snapped_chart_price_units(1.5, 0, tick), Some(2));
        }
    }

    #[test]
    fn chart_drag_keeps_large_ticks_exact_and_rejects_overflow() {
        let tick = (1_i64 << 53) + 1;
        assert_eq!(
            snapped_chart_price_units(2_f64.powi(52), 0, Some(tick)),
            None
        );
        assert_eq!(
            snapped_chart_price_units(2_f64.powi(53), 0, Some(tick)),
            Some(tick)
        );
        assert_eq!(
            snapped_chart_price_units(9.0e18, 0, Some(5_000_000_000_000_000_000)),
            None
        );
        for price in [-1.0, f64::INFINITY, f64::MAX, 2_f64.powi(63)] {
            assert_eq!(snapped_chart_price_units(price, 0, Some(1)), None);
        }
        assert_eq!(snapped_chart_price_units(1.0, u32::MAX, None), None);
    }

    #[test]
    fn chart_drag_snapping_stays_on_tick() {
        assert_eq!(snapped_chart_price_units(100.13, 2, Some(25)), Some(10_025));
        assert_eq!(snapped_chart_price_units(100.12, 2, Some(25)), Some(10_000));
        assert_eq!(snapped_chart_price_units(100.12, 2, None), Some(10_012));
        assert_eq!(snapped_chart_price_units(0.0, 2, Some(25)), None);
        assert_eq!(snapped_chart_price_units(f64::NAN, 2, Some(25)), None);
    }
}
