//! The order ticket in the order entry panel: the symbol and its position, the broker and
//! account, one order-type picker (Market, Limit, Stop, Stop limit) with the Stop and Limit
//! price fields the selected type sends (each follows the market until the user sets a price,
//! with tick steppers, direct input, and an interactive chart draft line in Limit mode), the
//! quantity and the Ticks/% diff distance with its inline unit switcher, an optional
//! stop-and-target bracket (the distances typed in ticks or in percent) and the account's
//! workflows. Two buttons send
//! the order: Buy (accent) and Sell (danger), each naming its quantity and what it sends. Cancel
//! all and Flatten are default buttons.

use super::order_templates_view::{OrderTemplateChoice, OrderTemplateDraft};
use super::*;
use aeris_localization::{Text, order_templates, panels, tr, tr_count};
use aeris_trading_runtime::{DistanceUnit, OrderTemplate, order_template_key};
use gpui::ClickEvent;

const FIELD_HEIGHT: f32 = 28.0;
const GAP: f32 = 4.0;
const STEP_BUTTON_SIZE: f32 = 18.0;
const SELECT_MENU_MAX_HEIGHT: f32 = 240.0;
/// The largest tick distance a ticket field accepts.
const MAXIMUM_TICKS: u32 = 999;
const STOP_OFFSET_REQUIRED: Text = panels::TICKET_STOP_OFFSET_REQUIRED;
/// Synthetic chart order identifier for the order ticket's unconfirmed Limit draft line.
pub(super) const TICKET_LIMIT_DRAFT_ORDER_ID: &str = "ticket-draft:limit";
const TICKET_LIMIT_DRAFT_STOP_ID: &str = "ticket-draft:stop";
const TICKET_LIMIT_DRAFT_TARGET_ID: &str = "ticket-draft:target";

/// The ticket's resting-order offset and bracket. Its offset, stop and target share one
/// [`DistanceUnit`]: whole ticks, or hundredths of a percent of the price they are measured
/// from, which become ticks at the click through [`DistanceUnit::ticks`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct TicketSettings {
    /// While on, limit and stop orders rest `offset` away from the touch on their own side
    /// instead of at the stop and limit fields.
    pub(super) offset_enabled: bool,
    pub(super) distance_unit: DistanceUnit,
    pub(super) offset: u32,
    /// The order type Buy and Sell send.
    order_type: TicketAction,
    /// The side chosen for the Limit mode's chart draft line.
    pub(super) limit_side: aeris_trading::OrderSide,
    /// While on, every ticket order carries a stop and a target.
    pub(super) bracket_enabled: bool,
    pub(super) stop: u32,
    pub(super) target: u32,
}

impl Default for TicketSettings {
    fn default() -> Self {
        let (offset, stop, target) = default_ticket_distances(DistanceUnit::Ticks);
        Self {
            offset_enabled: false,
            distance_unit: DistanceUnit::Ticks,
            offset,
            order_type: TicketAction::Market,
            limit_side: aeris_trading::OrderSide::Buy,
            bracket_enabled: false,
            stop,
            target,
        }
    }
}

/// The offset, stop and target a ticket starts with in `unit`: 8 and 16 ticks, or 0.10% and
/// 0.20%.
const fn default_ticket_distances(unit: DistanceUnit) -> (u32, u32, u32) {
    match unit {
        DistanceUnit::Ticks => (0, 8, 16),
        DistanceUnit::Percent => (0, 10, 20),
    }
}

impl TicketSettings {
    /// The Ticks diff distance while it is on; while it is off, orders send the ticket's stop
    /// and limit price fields.
    const fn ticks_diff(self) -> Option<TicketOffset> {
        if self.offset_enabled {
            Some(TicketOffset {
                unit: self.distance_unit,
                distance: self.offset,
            })
        } else {
            None
        }
    }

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
        let (offset, stop, target) = default_ticket_distances(unit);
        self.distance_unit = unit;
        self.offset = offset;
        self.stop = stop;
        self.target = target;
    }
}

/// The Ticks diff distance, in the ticket's unit; zero joins the touch.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct TicketOffset {
    unit: DistanceUnit,
    distance: u32,
}

impl TicketOffset {
    /// The offset in whole ticks from `touch`, on a grid of `tick` there.
    fn ticks(self, touch: i64, tick: i64) -> Option<u32> {
        if self.distance == 0 {
            return Some(0);
        }
        self.unit.ticks(self.distance, touch, tick)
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
    Offset,
    Stop,
    Target,
}

impl TicketNumber {
    const ALL: [Self; 3] = [Self::Offset, Self::Stop, Self::Target];

    const fn index(self) -> usize {
        match self {
            Self::Offset => 0,
            Self::Stop => 1,
            Self::Target => 2,
        }
    }

    /// A zero offset joins the touch; a bracket leg needs a real distance.
    const fn minimum(self) -> u32 {
        match self {
            Self::Offset => 0,
            Self::Stop | Self::Target => 1,
        }
    }

    /// A typed distance in `unit`: whole ticks up to [`MAXIMUM_TICKS`], or a percent with at
    /// most two decimals up to [`DistanceUnit::maximum`].
    fn parse(self, text: &str, unit: DistanceUnit) -> Option<u32> {
        let (distance, maximum) = match unit {
            DistanceUnit::Ticks => (text.trim().parse::<u32>().ok(), MAXIMUM_TICKS),
            DistanceUnit::Percent => (parse_percent_distance(text), unit.maximum()),
        };
        distance.filter(|distance| (self.minimum()..=maximum).contains(distance))
    }

    const fn value(self, settings: &TicketSettings) -> u32 {
        match self {
            Self::Offset => settings.offset,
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
            Self::Offset => settings.offset = distance,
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

/// The ticket's typed prices: a stop's trigger and a limit's price. A stop limit sends both.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TicketPriceField {
    Stop,
    Limit,
}

impl TicketPriceField {
    const ALL: [Self; 2] = [Self::Stop, Self::Limit];

    const fn index(self) -> usize {
        match self {
            Self::Stop => 0,
            Self::Limit => 1,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Stop => tr!(panels::TICKET_TYPE_STOP),
            Self::Limit => tr!(panels::TICKET_TYPE_LIMIT),
        }
    }

    /// Whether orders of `action` send this price.
    const fn used_by(self, action: TicketAction) -> bool {
        match self {
            Self::Stop => matches!(action, TicketAction::Stop | TicketAction::StopLimit),
            Self::Limit => matches!(action, TicketAction::Limit | TicketAction::StopLimit),
        }
    }
}

/// One price field: it follows the market until the user sets a price on this instrument.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum TicketPriceEntry {
    /// The suggested price from the touch at the click.
    #[default]
    Market,
    /// The user's price in price units; `None` while the typed text is not a price.
    Typed(Option<i64>),
}

/// The prices the user set, for the one instrument and price scale they were set on. Another
/// instrument's fields follow its own market again.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct TicketPrices {
    instrument: Option<String>,
    scale: u8,
    entries: [TicketPriceEntry; 2],
}

impl TicketPrices {
    fn entries(&self, instrument: &str, scale: u8) -> [TicketPriceEntry; 2] {
        if self.instrument.as_deref() == Some(instrument) && self.scale == scale {
            self.entries
        } else {
            [TicketPriceEntry::Market; 2]
        }
    }

    /// Makes `instrument` the one the entries belong to, dropping another instrument's prices.
    fn adopt(&mut self, instrument: &str, scale: u8) {
        if self.instrument.as_deref() != Some(instrument) || self.scale != scale {
            *self = Self {
                instrument: Some(instrument.to_string()),
                scale,
                entries: [TicketPriceEntry::Market; 2],
            };
        }
    }
}

/// The instrument the ticket prices, with the touch its prices are measured from.
#[derive(Clone, Debug)]
struct TicketMarket {
    instrument: String,
    scale: u8,
    touch: TicketTouch,
}

/// The ticket's select menus; at most one is open.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum TicketMenu {
    Broker,
    Account,
    LimitSide,
    BracketMode,
    OrderTemplate,
}

/// The ticket's editing state: its tick fields and which menu is open. The values themselves
/// stay in the surface's order entry.
pub(super) struct OrderTicketControls {
    inputs: [Entity<InputState>; 3],
    invalid: [bool; 3],
    /// The stop and limit price fields, shown while the user holds a price in them.
    price_inputs: [Entity<InputState>; 2],
    /// Formatted price text queued from a chart drag (where no `Window` is available) and
    /// flushed into `price_inputs` at the start of the next frame.
    pending_price_sync: [Option<String>; 2],
    pending_bracket_sync: bool,
    /// Whether the user has explicitly dragged, typed, or stepped the Limit price.
    limit_price_user_placed: bool,
    prices: TicketPrices,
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
        let price_inputs = TicketPriceField::ALL.map(|_| right_aligned(String::new()));
        Self {
            inputs,
            invalid: [false; 3],
            price_inputs,
            pending_price_sync: [None, None],
            pending_bracket_sync: false,
            limit_price_user_placed: false,
            prices: TicketPrices::default(),
            open_menu: None,
        }
    }

    const fn input(&self, number: TicketNumber) -> &Entity<InputState> {
        &self.inputs[number.index()]
    }

    const fn invalid(&self, number: TicketNumber) -> bool {
        self.invalid[number.index()]
    }

    const fn price_input(&self, field: TicketPriceField) -> &Entity<InputState> {
        &self.price_inputs[field.index()]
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
    for field in TicketPriceField::ALL {
        let input = surface.read(cx).order_ticket.price_input(field).clone();
        let target = surface.downgrade();
        window
            .subscribe(&input, cx, move |_, event: &InputEvent, _, cx| {
                let Some(target) = target.upgrade() else {
                    return;
                };
                target.update(cx, |surface, surface_cx| match event {
                    InputEvent::Change => surface.apply_ticket_price_text(field, surface_cx),
                    InputEvent::PressEnter { .. } | InputEvent::Blur => {
                        surface.settle_ticket_price(field, surface_cx);
                    }
                    InputEvent::Focus => {}
                });
            })
            .detach();
    }
}

/// Parses a typed price on the instrument's price scale; zero and negative prices are not
/// prices.
fn parse_ticket_price(text: &str, scale: u8) -> Option<i64> {
    aeris_market_data::parse_decimal_to_fixed(text, u32::from(scale))
        .ok()
        .filter(|units| *units > 0)
}

impl WorkspaceSurface {
    fn apply_ticket_number_text(&mut self, number: TicketNumber, cx: &mut Context<Self>) {
        let text = self.order_ticket.input(number).read(cx).value();
        let unit = self.trading_pnl.order_entry.ticket.distance_unit;
        match number.parse(text.as_ref(), unit) {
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
        if number.parse(input.read(cx).value().as_ref(), settings.distance_unit) != Some(distance) {
            input.update(cx, |input, input_cx| {
                input.set_value(number.text(&settings), window, input_cx);
            });
        }
        cx.notify();
    }

    /// Measures the ticket's offset, stop and target in `unit`, each at its default, and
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
        self.order_ticket.invalid = [false; 3];
        for number in TicketNumber::ALL {
            let input = self.order_ticket.input(number).clone();
            input.update(cx, |input, input_cx| {
                input.set_value(number.text(&settings), window, input_cx);
            });
        }
        cx.notify();
    }

    fn apply_ticket_price_text(&mut self, field: TicketPriceField, cx: &mut Context<Self>) {
        let prices = &mut self.order_ticket.prices;
        if prices.instrument.is_none() {
            return;
        }
        let text = self.order_ticket.price_inputs[field.index()]
            .read(cx)
            .value();
        prices.entries[field.index()] =
            TicketPriceEntry::Typed(parse_ticket_price(text.as_ref(), prices.scale));
        if field == TicketPriceField::Limit {
            self.order_ticket.limit_price_user_placed = true;
            self.sync_chart_limit_draft(cx);
        }
        cx.notify();
    }

    /// Leaving a price field: an emptied field follows the market again.
    fn settle_ticket_price(&mut self, field: TicketPriceField, cx: &mut Context<Self>) {
        let text = self.order_ticket.price_inputs[field.index()]
            .read(cx)
            .value();
        if text.trim().is_empty() {
            self.order_ticket.prices.entries[field.index()] = TicketPriceEntry::Market;
            if field == TicketPriceField::Limit {
                self.order_ticket.limit_price_user_placed = false;
                self.sync_chart_limit_draft(cx);
            }
            cx.notify();
        }
    }

    /// Holds `units` in a price field of `market`'s instrument (an empty field while the
    /// market offers no price), optionally to edit it next.
    fn hold_ticket_price(
        &mut self,
        field: TicketPriceField,
        market: &TicketMarket,
        units: Option<i64>,
        focus: bool,
        user_placed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let prices = &mut self.order_ticket.prices;
        prices.adopt(&market.instrument, market.scale);
        prices.entries[field.index()] = TicketPriceEntry::Typed(units);
        self.order_ticket.pending_price_sync[field.index()] = None;
        if field == TicketPriceField::Limit {
            self.order_ticket.limit_price_user_placed = user_placed;
        }
        let input = self.order_ticket.price_input(field).clone();
        let text = units.map_or_else(String::new, |units| {
            market_price_text(units, u32::from(market.scale))
        });
        input.update(cx, |input, input_cx| {
            input.set_value(text, window, input_cx);
            if focus {
                input.focus(window, input_cx);
            }
        });
        if field == TicketPriceField::Limit {
            self.sync_chart_limit_draft(cx);
        }
        cx.notify();
    }

    /// Flushes any price-input text queued by a chart draft drag into the GPUI `InputState`.
    pub(super) fn flush_pending_ticket_price_inputs(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if std::mem::take(&mut self.order_ticket.pending_bracket_sync) {
            self.show_ticket_number(TicketNumber::Stop, window, cx);
            self.show_ticket_number(TicketNumber::Target, window, cx);
        }
        for field in TicketPriceField::ALL {
            let Some(text) = self.order_ticket.pending_price_sync[field.index()].take() else {
                continue;
            };
            let input = self.order_ticket.price_input(field).clone();
            if input.read(cx).value().as_ref() != text.as_str() {
                input.update(cx, |input, input_cx| {
                    input.set_value(text, window, input_cx);
                });
            }
        }
    }

    /// Switches the ticket's order type. Entering Limit mode anchors an unset limit price
    /// away from the market touch on the chosen side so the chart draft line is immediately
    /// visible and ready to drag.
    pub(super) fn set_ticket_order_type(
        &mut self,
        action: TicketAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.trading_pnl.order_entry.ticket.order_type = action;
        if action != TicketAction::Limit
            && self.order_ticket.open_menu == Some(TicketMenu::LimitSide)
        {
            self.order_ticket.open_menu = None;
        }
        if action == TicketAction::Limit && !self.trading_pnl.order_entry.ticket.offset_enabled {
            let side = self.trading_pnl.order_entry.ticket.limit_side;
            if let Some(market) = self.current_ticket_market(cx) {
                let entry = self
                    .order_ticket
                    .prices
                    .entries(&market.instrument, market.scale)[TicketPriceField::Limit.index()];
                if matches!(entry, TicketPriceEntry::Market)
                    && let Some(units) = initial_limit_price(&market, side)
                {
                    self.hold_ticket_price(
                        TicketPriceField::Limit,
                        &market,
                        Some(units),
                        false,
                        false,
                        window,
                        cx,
                    );
                    return;
                }
            }
        }
        self.sync_chart_limit_draft(cx);
        cx.notify();
    }

    /// Chooses whether the Limit draft line is a Buy Limit or Sell Limit. If the user has not
    /// yet dragged, typed, or stepped the price, re-anchors it on the resting side of the touch.
    fn set_ticket_limit_side(
        &mut self,
        side: aeris_trading::OrderSide,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.trading_pnl.order_entry.ticket.limit_side = side;
        self.order_ticket.open_menu = None;
        if self.trading_pnl.order_entry.ticket.order_type == TicketAction::Limit
            && !self.trading_pnl.order_entry.ticket.offset_enabled
            && !self.order_ticket.limit_price_user_placed
            && let Some(market) = self.current_ticket_market(cx)
            && let Some(units) = initial_limit_price(&market, side)
        {
            self.hold_ticket_price(
                TicketPriceField::Limit,
                &market,
                Some(units),
                false,
                false,
                window,
                cx,
            );
            return;
        }
        self.sync_chart_limit_draft(cx);
        cx.notify();
    }

    fn set_ticket_offset_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.trading_pnl.order_entry.ticket.offset_enabled = enabled;
        self.sync_chart_limit_draft(cx);
        cx.notify();
    }

    /// Exits Limit draft mode (returning to Market) and clears any held Limit price so the
    /// chart draft line disappears cleanly.
    pub(super) fn dismiss_ticket_limit_draft(&mut self, cx: &mut Context<Self>) {
        let changed = self.trading_pnl.order_entry.ticket.order_type != TicketAction::Market
            || !matches!(
                self.order_ticket.prices.entries[TicketPriceField::Limit.index()],
                TicketPriceEntry::Market
            );
        self.trading_pnl.order_entry.ticket.order_type = TicketAction::Market;
        self.order_ticket.prices.entries[TicketPriceField::Limit.index()] =
            TicketPriceEntry::Market;
        self.order_ticket.pending_price_sync[TicketPriceField::Limit.index()] = None;
        self.order_ticket.limit_price_user_placed = false;
        if self.order_ticket.open_menu == Some(TicketMenu::LimitSide) {
            self.order_ticket.open_menu = None;
        }
        if changed {
            self.sync_chart_limit_draft(cx);
            cx.notify();
        }
    }

    /// Updates the ticket's Limit price live as the user drags the draft line on the chart.
    pub(super) fn apply_chart_limit_draft_price(
        &mut self,
        order_id: &str,
        price: f64,
        cx: &mut Context<Self>,
    ) -> bool {
        let settings = self.trading_pnl.order_entry.ticket;
        if order_id != TICKET_LIMIT_DRAFT_ORDER_ID
            || settings.order_type != TicketAction::Limit
            || settings.offset_enabled
        {
            return false;
        }
        let Some(product) = self.product.as_ref() else {
            return false;
        };
        let Ok(scale) = u8::try_from(product.price_scale) else {
            return false;
        };
        let Some(units) =
            snapped_chart_price_units(price, product.price_scale, product.price_increment)
        else {
            return false;
        };
        self.order_ticket
            .prices
            .adopt(&product.instrument_id, scale);
        self.order_ticket.prices.entries[TicketPriceField::Limit.index()] =
            TicketPriceEntry::Typed(Some(units));
        self.order_ticket.pending_price_sync[TicketPriceField::Limit.index()] =
            Some(market_price_text(units, u32::from(scale)));
        self.order_ticket.limit_price_user_placed = true;
        self.sync_chart_limit_draft(cx);
        cx.notify();
        true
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
        let side = self.trading_pnl.order_entry.ticket.limit_side;
        match self.summarize_ticket_order(side, cx) {
            Ok(_) => self.dispatch_ticket_order_now(side, cx),
            Err(reason) => {
                self.lifecycle
                    .trading_feedback()
                    .record_for_pane(&self.trading_pane_token, Err(reason));
                cx.notify();
            }
        }
    }

    /// Validates the order ticket's current order for `side` and formats its confirmation message.
    pub(super) fn summarize_ticket_order(
        &self,
        side: aeris_trading::OrderSide,
        cx: &App,
    ) -> Result<String, String> {
        if self.recording_replay_on() {
            return Err(tr!(panels::RECORDING_REPLAY_NO_TRADING).to_string());
        }
        let product = self
            .product
            .as_ref()
            .ok_or_else(|| tr!(aeris_localization::trading::CHOOSE_SYMBOL_FIRST).to_string())?;
        let settings = self.trading_pnl.order_entry.ticket;
        let quantity = self.trading_pnl.order_entry.quantity;
        let market = self.current_ticket_market(cx);
        let entries = market
            .as_ref()
            .map_or([TicketPriceEntry::Market; 2], |market| {
                self.order_ticket
                    .prices
                    .entries(&market.instrument, market.scale)
            });
        let ticks_diff = settings.ticks_diff();
        let account_name = if self.bar_replay_on(cx) {
            let replay = self
                .bar_replay_ticket(cx)
                .and_then(|replay| replay.touch)
                .ok_or_else(|| tr!(panels::TICKET_PRICE_WAITING).to_string())?;
            let touch = TicketTouch::of_replay(replay);
            let pricing = ticket_pricing(settings.order_type, side, ticks_diff, entries, touch)
                .map_err(str::to_string)?;
            self.order_template_choice(cx)
                .replay_bracket(
                    settings.bracket(),
                    pricing.price_units.unwrap_or(replay.close_units),
                    replay.tick_units,
                )
                .map_err(str::to_string)?;
            tr!(panels::REPLAY_ACCOUNT).to_string()
        } else {
            let store = self.lifecycle.trading_store();
            let set = store.as_ref().and_then(|store| store.read(cx).current());
            let selected = self.trading_pnl.order_entry.selected_account_id.as_ref();
            let account = selected
                .and_then(|id| set.and_then(|set| set.accounts.iter().find(|a| &a.id == id)))
                .ok_or_else(|| {
                    tr!(aeris_localization::trading::CHOOSE_TRADING_ACCOUNT).to_string()
                })?;
            if let Some(reason) = self.selected_account_lock_reason(cx) {
                return Err(tr!(
                    aeris_localization::trading::ACCOUNT_LOCKED_REASON,
                    account = account.display_name,
                    reason = reason
                ));
            }
            let frame = self.order_book.read(cx).shared_frame();
            let touch = frame.as_deref().map_or_default(TicketTouch::of_frame);
            let pricing = match (settings.order_type, frame.as_deref()) {
                (TicketAction::Market, _) => TicketPricing::default(),
                (_, Some(_)) => {
                    ticket_pricing(settings.order_type, side, ticks_diff, entries, touch)
                        .map_err(str::to_string)?
                }
                (_, None) => {
                    return Err(tr!(aeris_localization::trading::NO_ORDER_BOOK).to_string());
                }
            };
            self.order_template_choice(cx)
                .ticket_protection(
                    settings.bracket(),
                    touch.entry_reference(side, &pricing),
                    touch.tick,
                )
                .map_err(str::to_string)?;
            account.display_name.clone()
        };
        let side_label = match side {
            aeris_trading::OrderSide::Buy => tr!(aeris_localization::trading::BUY_ACTION),
            aeris_trading::OrderSide::Sell => tr!(aeris_localization::trading::SELL_ACTION),
        };
        let summary = if settings.order_type == TicketAction::Market {
            tr!(panels::TICKET_SUMMARY_MARKET).to_string()
        } else if let Some(offset) = ticks_diff {
            let kind = settings.order_type.label().get();
            match offset.unit {
                DistanceUnit::Ticks => {
                    tr!(
                        panels::TICKET_SUMMARY_RESTING,
                        kind = kind,
                        ticks = offset.distance
                    )
                }
                DistanceUnit::Percent => tr!(
                    panels::TICKET_SUMMARY_RESTING_PERCENT,
                    kind = kind,
                    percent = percent_distance_text(offset.distance)
                ),
            }
        } else {
            let price = market.as_ref().and_then(|market| {
                ticket_pricing(settings.order_type, side, None, entries, market.touch)
                    .ok()
                    .and_then(|pricing| pricing.price_units)
                    .map(|units| market_price_text(units, u32::from(market.scale)))
            });
            tr!(
                panels::TICKET_SUMMARY_PRICED,
                kind = settings.order_type.label().get(),
                price = price.as_deref().unwrap_or("--")
            )
        };
        Ok(format!(
            "{side_label} {quantity} {} ({summary}) — {account_name}",
            product.display_symbol
        ))
    }

    /// Sends the order ticket's current order for `side` directly to the trading owner or bar
    /// replay session, clearing the Limit draft line once dispatched.
    pub(super) fn dispatch_ticket_order_now(
        &mut self,
        side: aeris_trading::OrderSide,
        cx: &mut Context<Self>,
    ) {
        if self.recording_replay_on() {
            self.refuse_recording_replay_order();
            return;
        }
        let settings = self.trading_pnl.order_entry.ticket;
        let action = settings.order_type;
        let quantity = self.trading_pnl.order_entry.quantity;
        let ticks_diff = settings.ticks_diff();
        let market = self.current_ticket_market(cx);
        let entries = market
            .as_ref()
            .map_or([TicketPriceEntry::Market; 2], |market| {
                self.order_ticket
                    .prices
                    .entries(&market.instrument, market.scale)
            });
        if self.bar_replay_on(cx) {
            self.place_replay_ticket_order(settings, side, quantity, entries, cx);
            if action == TicketAction::Limit && ticks_diff.is_none() {
                self.dismiss_ticket_limit_draft(cx);
            }
            return;
        }
        let Some(product) = self.product.clone() else {
            return;
        };
        let frame = self.order_book.read(cx).shared_frame();
        let account = self
            .trading_pnl
            .order_entry
            .selected_account_id
            .as_ref()
            .map(|id| id.as_str().to_string());
        let service = self.lifecycle.trading().clone();
        let feedback = self.lifecycle.trading_feedback().clone();
        let pane = self.trading_pane_token.clone();
        let touch = frame.as_deref().map_or_default(TicketTouch::of_frame);
        let pricing = match (action, frame.as_deref()) {
            (TicketAction::Market, _) => TicketPricing::default(),
            (_, Some(_)) => match ticket_pricing(action, side, ticks_diff, entries, touch) {
                Ok(pricing) => pricing,
                Err(reason) => {
                    feedback.record_for_pane(&pane, Err(reason.to_string()));
                    return;
                }
            },
            _ => return,
        };
        let protection = match self.order_template_choice(cx).ticket_protection(
            settings.bracket(),
            touch.entry_reference(side, &pricing),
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
            frame.as_deref(),
            aeris_desktop::trading::TicketOrder {
                stage_on_cross: ticks_diff.is_none(),
                side,
                order_type: action.order_type(),
                account_key: account,
                quantity,
                price_units: pricing.price_units,
                limit_units: pricing.limit_units,
                protection,
            },
            cx,
        );
        if action == TicketAction::Limit && ticks_diff.is_none() {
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
        Some(TicketMarket {
            instrument: product.instrument_id.clone(),
            scale,
            touch,
        })
    }

    /// Builds the chart's interactive Limit draft line while the ticket is in Limit mode with
    /// explicit pricing (Ticks/% diff off).
    pub(super) fn ticket_limit_draft_order(&self, cx: &App) -> Option<ChartWorkingOrder> {
        if self.recording_replay_on() {
            return None;
        }
        let settings = self.trading_pnl.order_entry.ticket;
        if settings.order_type != TicketAction::Limit || settings.offset_enabled {
            return None;
        }
        let product = self.product.as_ref()?;
        let market = self.current_ticket_market(cx)?;
        let entry = self
            .order_ticket
            .prices
            .entries(&market.instrument, market.scale)[TicketPriceField::Limit.index()];
        let price_units = match entry {
            TicketPriceEntry::Typed(Some(units)) => units,
            TicketPriceEntry::Typed(None) => return None,
            TicketPriceEntry::Market => initial_limit_price(&market, settings.limit_side)?,
        };
        let quantity = u8::try_from(product.quantity_scale)
            .ok()
            .and_then(|scale| self.trading_pnl.order_entry.quantity.fixed_point(scale))
            .and_then(chart_quantity)
            .unwrap_or(1.0);
        build_ticket_limit_draft_order(price_units, market.scale, settings.limit_side, quantity)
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
        let direction = i64::from(settings.limit_side.sign());
        let leg = |id, role, kind, ticks, sign| {
            let distance = tick.checked_mul(i64::from(ticks))?.checked_mul(sign)?;
            let price = chart_decimal(reference.checked_add(distance)?, market.scale)?;
            if price <= 0.0 {
                return None;
            }
            Some(ChartWorkingOrder {
                id: ChartOrderId::new(id).ok()?,
                side: chart_order_side(match settings.limit_side {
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
        let entry = self.ticket_limit_draft_order(cx)?;
        let reference = chart_price_fixed_point(entry.price, u32::from(market.scale))?.units();
        let level = snapped_chart_price_units(price?, u32::from(market.scale), Some(tick))?;
        let settings = &mut self.trading_pnl.order_entry.ticket;
        let direction = i64::from(settings.limit_side.sign());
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
            DistanceUnit::Ticks => MAXIMUM_TICKS,
            DistanceUnit::Percent => settings.distance_unit.maximum(),
        };
        if !(number.minimum()..=maximum).contains(&value) {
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

    /// Sends a Buy or Sell to the chart's replay, priced from its newest revealed close. The
    /// replay rests one entry price: a stop limit's stop.
    fn place_replay_ticket_order(
        &mut self,
        settings: TicketSettings,
        side: aeris_trading::OrderSide,
        quantity: aeris_desktop::trading::OrderQuantity,
        entries: [TicketPriceEntry; 2],
        cx: &mut Context<Self>,
    ) {
        let order = super::bar_replay_trading::ReplayTicketOrder {
            side,
            quantity,
            limit: settings.order_type == TicketAction::Limit,
            stage_on_cross: settings.ticks_diff().is_none(),
            bracket: settings.bracket(),
        };
        self.place_bar_replay_ticket_order(
            order,
            |touch| {
                ticket_pricing(
                    settings.order_type,
                    side,
                    settings.ticks_diff(),
                    entries,
                    TicketTouch::of_replay(touch),
                )
                .map(|pricing| pricing.price_units)
            },
            cx,
        );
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
        .filter(|order| order.status.is_open())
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
        .text_color(gpui_color(colors.text_default))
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
        .child(div().my_1().h_px().bg(gpui_color(colors.border_divider)))
        .child(type_picker(state))
        .children(price_fields(state))
        .child(offset_and_unit_row(state))
        .child(div().my_1().h_px().bg(gpui_color(colors.border_divider)))
        .child(order_template_field(state))
        .child(bracket_header(state))
        .child(bracket_fields(state, &view))
        .child(submit_buttons(state, &view))
        .child(action_buttons(state, &view))
        .child(div().my_1().h_px().bg(gpui_color(colors.border_divider)))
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
                .font_weight(platform_font_weight(TypographyRole::Strong))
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
        .map_or((colors.text_secondary, colors.text_default), |(_, text)| {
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
                .font_weight(platform_font_weight(TypographyRole::Strong))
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
                .font_weight(platform_font_weight(TypographyRole::Strong))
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

fn offset_and_unit_row(state: &TradingOrderControlsState<'_>) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(GAP))
        .child(offset_field(state).flex_1().min_w_0())
        .child(unit_picker(state))
}

fn offset_field(state: &TradingOrderControlsState<'_>) -> Div {
    let theme = state.theme;
    let settings = state.trading.order_entry.ticket;
    let enabled = settings.offset_enabled;
    let toggle = state.app.clone();
    let label = match settings.distance_unit {
        DistanceUnit::Ticks => tr!(panels::TICKET_TICKS_DIFF),
        DistanceUnit::Percent => tr!(panels::TICKET_PERCENT_DIFF),
    };
    field_frame(theme)
        .when(state.controls.invalid(TicketNumber::Offset), |field| {
            field.border_color(gpui_color(theme.colors.danger))
        })
        .child(
            CheckboxRow::new("ticket_offset_toggle", label, enabled, theme)
                .compact()
                .on_change(move |on, _, _, cx| {
                    toggle.update(cx, |surface, surface_cx| {
                        surface.set_ticket_offset_enabled(on, surface_cx);
                    });
                }),
        )
        .child(ticks_value(state, TicketNumber::Offset, enabled))
}

/// The order type the ticket's picker selects; Buy and Sell send it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum TicketAction {
    /// At the market.
    Market,
    /// A limit order at the Limit field, or with Ticks diff on `offset` ticks behind the
    /// touch (with no offset it joins the touch). Like an exchange limit, a price through
    /// the market fills at once at the touch, which is at or better than the limit.
    Limit,
    /// A stop at the Stop field, or with Ticks diff on `offset` ticks beyond the touch.
    Stop,
    /// A stop limit at the Stop and Limit fields; with Ticks diff on its limit is its stop.
    StopLimit,
}

impl TicketAction {
    const TYPES: [Self; 4] = [Self::Market, Self::Limit, Self::Stop, Self::StopLimit];

    fn label(self) -> Text {
        match self {
            Self::Market => panels::TICKET_TYPE_MARKET,
            Self::Limit => panels::TICKET_TYPE_LIMIT,
            Self::Stop => panels::TICKET_TYPE_STOP,
            Self::StopLimit => panels::TICKET_TYPE_STOP_LIMIT,
        }
    }

    const fn order_type(self) -> aeris_trading::OrderType {
        match self {
            Self::Market => aeris_trading::OrderType::Market,
            Self::Limit => aeris_trading::OrderType::Limit,
            Self::Stop => aeris_trading::OrderType::Stop,
            Self::StopLimit => aeris_trading::OrderType::StopLimit,
        }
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

    fn tick(self) -> Result<i64, &'static str> {
        self.tick
            .filter(|tick| *tick > 0)
            .ok_or(tr!(panels::TICKET_PRICE_INCREMENT_UNKNOWN))
    }

    /// The price a percent bracket is measured from: the order's own price, or for a market
    /// order the touch it takes (the ask for a buy, the bid for a sell).
    const fn entry_reference(
        self,
        side: aeris_trading::OrderSide,
        pricing: &TicketPricing,
    ) -> Option<i64> {
        match (pricing.price_units, side) {
            (Some(price), _) => Some(price),
            (None, aeris_trading::OrderSide::Buy) => self.ask,
            (None, aeris_trading::OrderSide::Sell) => self.bid,
        }
    }
}

/// How far beyond the ask a stop field suggests its trigger while it follows the market.
const SUGGESTED_STOP_TICKS: i64 = 4;

/// The price a field shows and sends while it follows the market: a limit at the bid and a
/// stop four ticks above the ask.
fn suggested_price(field: TicketPriceField, touch: TicketTouch) -> Result<i64, &'static str> {
    let waiting = tr!(panels::TICKET_PRICE_WAITING);
    match field {
        TicketPriceField::Limit => touch.bid.ok_or(waiting),
        TicketPriceField::Stop => {
            let ask = touch.ask.ok_or(waiting)?;
            SUGGESTED_STOP_TICKS
                .checked_mul(touch.tick()?)
                .and_then(|distance| ask.checked_add(distance))
                .ok_or(tr!(panels::TICKET_PRICE_INVALID))
        }
    }
}

fn field_price(
    field: TicketPriceField,
    entry: TicketPriceEntry,
    touch: TicketTouch,
) -> Result<i64, &'static str> {
    match entry {
        TicketPriceEntry::Market => suggested_price(field, touch),
        TicketPriceEntry::Typed(Some(units)) => Ok(units),
        TicketPriceEntry::Typed(None) => Err(tr!(panels::TICKET_PRICE_INVALID)),
    }
}

/// The prices one ticket order sends: its limit or stop price (a stop limit's stop), and a
/// stop limit's own limit.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct TicketPricing {
    price_units: Option<i64>,
    limit_units: Option<i64>,
}

/// Prices a ticket order. With Ticks diff on, a resting order is measured from the touch on
/// its own side; otherwise it sends the stop and limit fields, each the user's price or the
/// market's suggestion.
fn ticket_pricing(
    action: TicketAction,
    side: aeris_trading::OrderSide,
    offset: Option<TicketOffset>,
    entries: [TicketPriceEntry; 2],
    touch: TicketTouch,
) -> Result<TicketPricing, &'static str> {
    if let Some(offset) = offset {
        return touch_price(action, side, touch, offset).map(|price_units| TicketPricing {
            price_units,
            limit_units: None,
        });
    }
    let price = |field: TicketPriceField| field_price(field, entries[field.index()], touch);
    Ok(match action {
        TicketAction::Market => TicketPricing::default(),
        TicketAction::Limit => TicketPricing {
            price_units: Some(price(TicketPriceField::Limit)?),
            limit_units: None,
        },
        TicketAction::Stop => TicketPricing {
            price_units: Some(price(TicketPriceField::Stop)?),
            limit_units: None,
        },
        TicketAction::StopLimit => TicketPricing {
            price_units: Some(price(TicketPriceField::Stop)?),
            limit_units: Some(price(TicketPriceField::Limit)?),
        },
    })
}

/// The exact price a ticket action rests at with Ticks diff on, on the book's price grid. A
/// limit rests behind the touch (below the bid for a buy) and a stop beyond it (above the ask
/// for a buy), each `offset` away (a percent of that touch, rounded to the nearest tick); a
/// stop at the touch would trigger at once, so it needs an offset.
fn touch_price(
    action: TicketAction,
    side: aeris_trading::OrderSide,
    TicketTouch { bid, ask, tick }: TicketTouch,
    offset: TicketOffset,
) -> Result<Option<i64>, &'static str> {
    use aeris_trading::OrderSide::{Buy, Sell};
    let (touch, below) = match (action, side) {
        (TicketAction::Market, _) => return Ok(None),
        (TicketAction::Limit, Buy) | (TicketAction::Stop | TicketAction::StopLimit, Sell) => {
            (bid, true)
        }
        (TicketAction::Limit, Sell) | (TicketAction::Stop | TicketAction::StopLimit, Buy) => {
            (ask, false)
        }
    };
    let touch = touch.ok_or(tr!(panels::TICKET_PRICE_WAITING))?;
    if offset.distance == 0 && matches!(action, TicketAction::Stop | TicketAction::StopLimit) {
        return Err(STOP_OFFSET_REQUIRED.get());
    }
    let distance = if offset.distance == 0 {
        0
    } else {
        let tick = tick
            .filter(|tick| *tick > 0)
            .ok_or(tr!(panels::TICKET_PRICE_INCREMENT_UNKNOWN))?;
        offset
            .ticks(touch, tick)
            .and_then(|ticks| i64::from(ticks).checked_mul(tick))
            .ok_or(tr!(panels::TICKET_PRICE_INVALID))?
    };
    if below {
        touch.checked_sub(distance)
    } else {
        touch.checked_add(distance)
    }
    .filter(|price| *price > 0)
    .map(Some)
    .ok_or(tr!(panels::TICKET_PRICE_INVALID))
}

/// The order-type picker: a segmented control whose selected segment is the surface control.
fn type_picker(state: &TradingOrderControlsState<'_>) -> TabList {
    let selected = state.trading.order_entry.ticket.order_type;
    let mut picker =
        TabList::segmented("ticket_types", tr!(panels::TICKET_ORDER_TYPE), state.theme);
    for action in TicketAction::TYPES {
        let app = state.app.clone();
        picker = picker.child(
            Tab::new(("ticket_type", action as usize), state.theme)
                .segment()
                .selected(action == selected)
                .on_click(move |_, window, cx| {
                    app.update(cx, |surface, surface_cx| {
                        surface.set_ticket_order_type(action, window, surface_cx);
                    });
                })
                .child(action.label().get()),
        );
    }
    picker
}

/// The unit the ticket's Ticks diff, stop and target are typed in: compact `Ticks | %` toggle
/// sitting beside the diff row.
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

/// The instrument the ticket prices and its touch: the replay's newest close while the chart
/// replays, else the book's best bid and ask.
fn ticket_market(state: &TradingOrderControlsState<'_>) -> Option<TicketMarket> {
    let product = state.product?;
    let scale = u8::try_from(product.price_scale).ok()?;
    let mut touch = match state.replay {
        Some(replay) => replay.touch.map_or_default(TicketTouch::of_replay),
        None => state
            .frame
            .filter(|frame| frame.instrument_id == product.instrument_id)
            .map_or_default(TicketTouch::of_frame),
    };
    if touch.tick.is_none() {
        touch.tick = product.price_increment;
    }
    Some(TicketMarket {
        instrument: product.instrument_id.clone(),
        scale,
        touch,
    })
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

/// How many ticks away from the touch a fresh Limit draft line starts at minimum.
const INITIAL_LIMIT_OFFSET_TICKS: i64 = 4;

/// The initial limit price anchored when entering Limit mode: resting at least
/// `INITIAL_LIMIT_OFFSET_TICKS` (or ~0.10% of the price, snapped to the tick grid) below the bid
/// for a Buy Limit or above the ask for a Sell Limit, so the line is visibly clear of the live
/// candle on both futures and high-priced crypto.
fn initial_limit_price(market: &TicketMarket, side: aeris_trading::OrderSide) -> Option<i64> {
    let base = match side {
        aeris_trading::OrderSide::Buy => market.touch.bid.or(market.touch.ask)?,
        aeris_trading::OrderSide::Sell => market.touch.ask.or(market.touch.bid)?,
    };
    let offset = market
        .touch
        .tick
        .filter(|tick| *tick > 0)
        .and_then(|tick| {
            let min_offset = tick.checked_mul(INITIAL_LIMIT_OFFSET_TICKS)?;
            let pct_steps = (base / 1_000) / tick;
            let pct_offset = pct_steps.checked_mul(tick).unwrap_or(0);
            Some(min_offset.max(pct_offset))
        })
        .or_else(|| {
            let pct = base / 1_000;
            (pct > 0).then_some(pct)
        });
    match (side, offset) {
        (aeris_trading::OrderSide::Buy, Some(offset)) => base
            .checked_sub(offset)
            .filter(|price| *price > 0)
            .or(Some(base)),
        (aeris_trading::OrderSide::Sell, Some(offset)) => base.checked_add(offset).or(Some(base)),
        (_, None) => Some(base),
    }
}

/// Steps `units` by one tick (`tick > 0`), clamping to a positive price.
fn stepped_ticket_price(units: i64, tick: i64, plus: bool) -> Option<i64> {
    if tick <= 0 {
        return None;
    }
    let next = if plus {
        units.checked_add(tick)?
    } else {
        units.checked_sub(tick)?
    };
    (next > 0).then_some(next)
}

/// Converts a chart drag price to fixed-point units on `price_scale`, snapping to `tick` when
/// the instrument defines a positive price increment.
fn snapped_chart_price_units(price: f64, price_scale: u32, tick: Option<i64>) -> Option<i64> {
    if !price.is_finite() || price <= 0.0 {
        return None;
    }
    let multiplier = 10_f64.powi(i32::try_from(price_scale).ok()?);
    let scaled = price * multiplier;
    if !scaled.is_finite() {
        return None;
    }
    let rounded = scaled.round().to_i64()?;
    let snapped = match tick.filter(|tick| *tick > 0) {
        Some(tick) => {
            let steps = (scaled / (tick as f64)).round().to_i64()?;
            steps.checked_mul(tick)?
        }
        None => rounded,
    };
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

/// The Stop and Limit price rows the selected order type sends.
fn price_fields(state: &TradingOrderControlsState<'_>) -> Vec<AnyElement> {
    let action = state.trading.order_entry.ticket.order_type;
    let market = ticket_market(state);
    TicketPriceField::ALL
        .into_iter()
        .filter(|field| field.used_by(action))
        .map(|field| price_field(state, market.as_ref(), field))
        .collect()
}

/// One price row: the user's price while they hold one, else the market's suggestion, which a
/// click takes over to edit. With Ticks diff on, the row only says where orders rest.
fn price_field(
    state: &TradingOrderControlsState<'_>,
    market: Option<&TicketMarket>,
    field: TicketPriceField,
) -> AnyElement {
    let theme = state.theme;
    let colors = theme.colors;
    let label = field_label(field.label(), colors.text_secondary);
    if let Some(offset) = state.trading.order_entry.ticket.ticks_diff() {
        let from_market = match offset.unit {
            DistanceUnit::Ticks => tr!(panels::TICKET_PRICE_FROM_MARKET, ticks = offset.distance),
            DistanceUnit::Percent => tr!(
                panels::TICKET_PRICE_FROM_MARKET_PERCENT,
                percent = percent_distance_text(offset.distance)
            ),
        };
        return locked_field(theme)
            .child(label)
            .child(field_value(from_market))
            .into_any_element();
    }
    let entry = market.map_or(TicketPriceEntry::Market, |market| {
        state
            .controls
            .prices
            .entries(&market.instrument, market.scale)[field.index()]
    });
    let suggestion = market.and_then(|market| suggested_price(field, market.touch).ok());
    let current_units = match entry {
        TicketPriceEntry::Typed(units) => units,
        TicketPriceEntry::Market => suggestion,
    };
    let row = match entry {
        TicketPriceEntry::Typed(units) => field_frame(theme)
            .when(units.is_none(), |row| {
                row.border_color(gpui_color(colors.danger))
            })
            .child(label)
            .child(
                Input::new(state.controls.price_input(field))
                    .appearance(false)
                    .bordered(false)
                    .flex_1(),
            ),
        TicketPriceEntry::Market => {
            let text = match (suggestion, market) {
                (Some(units), Some(market)) => market_price_text(units, u32::from(market.scale)),
                _ => "--".to_string(),
            };
            let app = state.app.clone();
            let take_over = market.cloned();
            field_frame(theme)
                .cursor_text()
                .child(label)
                .child(field_value(text))
                .when_some(take_over, |row, market| {
                    row.on_mouse_down(gpui::MouseButton::Left, move |_, window, cx| {
                        app.update(cx, |surface, surface_cx| {
                            surface.hold_ticket_price(
                                field, &market, suggestion, true, true, window, surface_cx,
                            );
                        });
                    })
                })
        }
    };
    let price_row = row.child(price_step_buttons(state, market, field, current_units));
    if field == TicketPriceField::Limit
        && state.trading.order_entry.ticket.order_type == TicketAction::Limit
    {
        return div()
            .flex()
            .items_center()
            .gap(px(GAP))
            .child(limit_side_picker(state))
            .child(price_row.flex_1().min_w_0())
            .into_any_element();
    }
    price_row.into_any_element()
}

/// Compact Buy / Sell side dropdown for Limit mode so the user explicitly chooses whether the
/// chart draft line is a Buy Limit or Sell Limit.
fn limit_side_picker(state: &TradingOrderControlsState<'_>) -> MenuAnchor {
    let theme = state.theme;
    let colors = theme.colors;
    let selected = state.trading.order_entry.ticket.limit_side;
    let open = state.controls.open_menu == Some(TicketMenu::LimitSide);
    let side_label = |side: aeris_trading::OrderSide| match side {
        aeris_trading::OrderSide::Buy => tr!(panels::ORDER_SIDE_BUY),
        aeris_trading::OrderSide::Sell => tr!(panels::ORDER_SIDE_SELL),
    };
    let side_color = match selected {
        aeris_trading::OrderSide::Buy => colors.text_positive,
        aeris_trading::OrderSide::Sell => colors.text_negative,
    };
    let menu = open.then(|| {
        select_menu("ticket_limit_side_menu", theme).children(
            [
                aeris_trading::OrderSide::Buy,
                aeris_trading::OrderSide::Sell,
            ]
            .into_iter()
            .enumerate()
            .map(|(index, side)| {
                let choose = state.app.clone();
                MenuRow::compact(("ticket_limit_side_option", index), side_label(side), theme)
                    .checked(side == selected)
                    .on_click(move |_, window, cx| {
                        choose.update(cx, |surface, surface_cx| {
                            surface.set_ticket_limit_side(side, window, surface_cx);
                        });
                    })
            }),
        )
    });
    let trigger = Button::new("ticket_limit_side", theme)
        .variant(ButtonVariant::Secondary)
        .trigger()
        .text_xs()
        .caret(chevron(colors.text_secondary))
        .aria_label(side_label(selected))
        .on_click(menu_toggle(state.app, TicketMenu::LimitSide))
        .child(
            div()
                .font_weight(platform_font_weight(TypographyRole::Strong))
                .text_color(gpui_color(side_color))
                .child(side_label(selected)),
        );
    let dismiss = state.app.clone();
    MenuAnchor::new("ticket_limit_side_field", trigger)
        .menu(menu)
        .on_dismiss(move |_, cx| {
            dismiss.update(cx, WorkspaceSurface::close_ticket_menu);
        })
}

/// `-` and `+` tick steppers for the Limit and Stop price fields.
fn price_step_buttons(
    state: &TradingOrderControlsState<'_>,
    market: Option<&TicketMarket>,
    field: TicketPriceField,
    current_units: Option<i64>,
) -> Div {
    let theme = state.theme;
    let tick = market
        .and_then(|market| market.touch.tick)
        .filter(|tick| *tick > 0);
    let step = |id: &'static str, plus: bool| {
        let app = state.app.clone();
        let next =
            market
                .cloned()
                .zip(current_units)
                .zip(tick)
                .and_then(|((market, units), tick)| {
                    stepped_ticket_price(units, tick, plus).map(|price| (market, price))
                });
        let aria = if plus {
            tr!(panels::TICKET_INCREASE_PRICE)
        } else {
            tr!(panels::TICKET_DECREASE_PRICE)
        };
        step_button(id, plus, aria, theme)
            .tab_stop(false)
            .disabled(next.is_none())
            .on_click(move |_, window, cx| {
                let Some((market, price)) = next.as_ref() else {
                    return;
                };
                app.update(cx, |surface, surface_cx| {
                    surface.hold_ticket_price(
                        field,
                        market,
                        Some(*price),
                        false,
                        true,
                        window,
                        surface_cx,
                    );
                });
            })
    };
    let (dec_id, inc_id) = match field {
        TicketPriceField::Limit => ("ticket_limit_decrement", "ticket_limit_increment"),
        TicketPriceField::Stop => ("ticket_stop_decrement", "ticket_stop_increment"),
    };
    div()
        .flex_none()
        .flex()
        .gap(px(2.0))
        .mr(px(-4.0))
        .child(step(dec_id, false))
        .child(step(inc_id, true))
}

/// What Buy and Sell send on `side`, as their buttons summarize it.
fn order_summary(
    state: &TradingOrderControlsState<'_>,
    market: Option<&TicketMarket>,
    side: aeris_trading::OrderSide,
) -> String {
    let settings = state.trading.order_entry.ticket;
    let action = settings.order_type;
    if action == TicketAction::Market {
        return tr!(panels::TICKET_SUMMARY_MARKET).to_string();
    }
    if let Some(offset) = settings.ticks_diff() {
        let kind = action.label().get();
        return match offset.unit {
            DistanceUnit::Ticks => tr!(
                panels::TICKET_SUMMARY_RESTING,
                kind = kind,
                ticks = offset.distance
            ),
            DistanceUnit::Percent => tr!(
                panels::TICKET_SUMMARY_RESTING_PERCENT,
                kind = kind,
                percent = percent_distance_text(offset.distance)
            ),
        };
    }
    let price = market.and_then(|market| {
        let entries = state
            .controls
            .prices
            .entries(&market.instrument, market.scale);
        ticket_pricing(action, side, None, entries, market.touch)
            .ok()
            .and_then(|pricing| pricing.price_units)
            .map(|units| market_price_text(units, u32::from(market.scale)))
    });
    tr!(
        panels::TICKET_SUMMARY_PRICED,
        kind = action.label().get(),
        price = price.as_deref().unwrap_or("--")
    )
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
    let settings = state.trading.order_entry.ticket;
    let action = settings.order_type;
    // A replaying chart prices every order from its newest revealed close, never the book.
    let enabled = view.ready
        && (view.replay.is_some() || action == TicketAction::Market || state.frame.is_some());
    let market = ticket_market(state);
    let summary = order_summary(state, market.as_ref(), side);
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
                terminal.request_ticket_order(app.clone(), side, window, terminal_cx);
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
fn order_template_field(state: &TradingOrderControlsState<'_>) -> Div {
    let theme = state.theme;
    let colors = theme.colors;
    let saved = state
        .store
        .current()
        .map(|set| set.order_templates.as_slice());
    let choice = OrderTemplateChoice::resolve(saved, state.order_template);
    let open = state.controls.open_menu == Some(TicketMenu::OrderTemplate);
    let menu = open.then(|| {
        let terminal = state.terminal.clone();
        let app = state.app.clone();
        let none = MenuRow::compact(
            "ticket_order_template_none",
            tr!(order_templates::NONE),
            theme,
        )
        .detail(tr!(order_templates::NONE_DETAIL))
        .checked(choice == OrderTemplateChoice::None)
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
                let chosen = matches!(&choice, OrderTemplateChoice::Template(chosen)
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
    });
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
    let name = template.name.as_str();
    let edit = template.clone();
    let duplicate = template.clone();
    let delete = template.clone();
    let actions = div()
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
        );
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

fn bracket_fields(state: &TradingOrderControlsState<'_>, view: &TicketView<'_>) -> Div {
    let theme = state.theme;
    let colors = theme.colors;
    let enabled = state.trading.order_entry.ticket.bracket_enabled;
    let mode = if enabled {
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
    };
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
        (true, true) => (colors.accent, Some(colors.accent)),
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
        aeris_trading::OrderSide::Buy => ButtonVariant::Accent,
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

    fn level(price: i64) -> aeris_market_data::OrderBookColumnLevel {
        aeris_market_data::OrderBookColumnLevel {
            price,
            quantity: Some(1),
            order_count: Some(1),
            price_text: price.to_string(),
            quantity_text: "1".to_string(),
            traded_volume: 0,
            traded_volume_text: "0".to_string(),
            relative_size_bps: 10_000,
        }
    }

    /// A 0.25-tick book quoting 100.00 bid and 100.25 ask at scale 2.
    fn book() -> aeris_market_data::OrderBookFrame {
        aeris_market_data::OrderBookFrame {
            provider_id: "test-provider".to_string(),
            instrument_id: "test:instrument".to_string(),
            entitlement_id: "test-entitlement".to_string(),
            session_generation: 1,
            selection_generation: 1,
            revision: 1,
            source_watermark: 7,
            bbo_source_watermark: 7,
            state: aeris_market_data::OrderBookState::Ready,
            price_scale: 2,
            quantity_scale: 0,
            price_increment: Some(25),
            best_bid: Some(level(10_000)),
            best_ask: Some(level(10_025)),
            traded_volumes: std::collections::BTreeMap::new(),
            trade_source_watermark: 7,
            top_of_book_only: false,
            rows: Vec::new(),
            order_queues: None,
        }
    }

    #[test]
    fn market_buttons_use_the_dedicated_trade_variants() {
        // The variants' token ramps are covered in `native_ui::button`.
        use aeris_trading::OrderSide::{Buy, Sell};
        assert_eq!(trade_variant(Buy), ButtonVariant::Accent);
        assert_eq!(trade_variant(Sell), ButtonVariant::Danger);
    }

    #[test]
    fn the_picker_offers_the_four_order_types() {
        use aeris_trading::OrderType::{Limit, Market, Stop, StopLimit};
        assert_eq!(
            TicketAction::TYPES.map(TicketAction::order_type),
            [Market, Limit, Stop, StopLimit]
        );
        assert_eq!(TicketSettings::default().order_type, TicketAction::Market);
    }

    /// The price an order rests at with Ticks diff on `offset` ticks.
    fn ticket_price(
        action: TicketAction,
        side: aeris_trading::OrderSide,
        frame: &aeris_market_data::OrderBookFrame,
        offset: u32,
    ) -> Result<Option<i64>, &'static str> {
        ticket_pricing(
            action,
            side,
            Some(ticks(offset)),
            [TicketPriceEntry::Market; 2],
            TicketTouch::of_frame(frame),
        )
        .map(|pricing| pricing.price_units)
    }

    fn replay_ticket_price(
        action: TicketAction,
        side: aeris_trading::OrderSide,
        touch: super::super::bar_replay_trading::ReplayTouch,
        offset: u32,
    ) -> Result<Option<i64>, &'static str> {
        ticket_pricing(
            action,
            side,
            Some(ticks(offset)),
            [TicketPriceEntry::Market; 2],
            TicketTouch::of_replay(touch),
        )
        .map(|pricing| pricing.price_units)
    }

    #[test]
    fn price_fields_follow_the_market_until_the_user_sets_a_price() {
        use aeris_trading::OrderSide::{Buy, Sell};
        let touch = TicketTouch::of_frame(&book());
        let market = [TicketPriceEntry::Market; 2];
        let pricing = |action, side, entries| ticket_pricing(action, side, None, entries, touch);
        // A following limit sits at the bid and a following stop four ticks above the ask.
        assert_eq!(
            pricing(TicketAction::Limit, Sell, market),
            Ok(TicketPricing {
                price_units: Some(10_000),
                limit_units: None
            })
        );
        assert_eq!(
            pricing(TicketAction::Stop, Buy, market),
            Ok(TicketPricing {
                price_units: Some(10_125),
                limit_units: None
            })
        );
        // A stop limit sends its own stop and limit.
        let typed = [
            TicketPriceEntry::Typed(Some(10_200)),
            TicketPriceEntry::Typed(Some(10_250)),
        ];
        assert_eq!(
            pricing(TicketAction::StopLimit, Buy, typed),
            Ok(TicketPricing {
                price_units: Some(10_200),
                limit_units: Some(10_250)
            })
        );
        assert_eq!(
            pricing(TicketAction::Market, Buy, typed),
            Ok(TicketPricing::default())
        );
        // A field holding text that is not a price refuses the order it is used by only.
        let broken_stop = [TicketPriceEntry::Typed(None), TicketPriceEntry::Market];
        assert!(pricing(TicketAction::Stop, Buy, broken_stop).is_err());
        assert!(pricing(TicketAction::StopLimit, Buy, broken_stop).is_err());
        assert_eq!(
            pricing(TicketAction::Limit, Buy, broken_stop).map(|p| p.price_units),
            Ok(Some(10_000))
        );
        // Ticks diff measures from the touch and ignores the fields.
        assert_eq!(
            ticket_pricing(TicketAction::Limit, Buy, Some(ticks(2)), typed, touch)
                .map(|p| p.price_units),
            Ok(Some(9_950))
        );
        // Without a quote a following field has nothing to send.
        assert!(pricing(TicketAction::Limit, Buy, market).is_ok());
        assert!(
            ticket_pricing(
                TicketAction::Limit,
                Buy,
                None,
                market,
                TicketTouch::default()
            )
            .is_err()
        );
    }

    #[test]
    fn typed_prices_belong_to_their_instrument_and_parse_on_its_scale() {
        let mut prices = TicketPrices::default();
        prices.adopt("test:a", 2);
        prices.entries[TicketPriceField::Limit.index()] = TicketPriceEntry::Typed(Some(10_025));
        assert_eq!(
            prices.entries("test:a", 2)[TicketPriceField::Limit.index()],
            TicketPriceEntry::Typed(Some(10_025))
        );
        assert_eq!(
            prices.entries("test:b", 2),
            [TicketPriceEntry::Market; 2],
            "another instrument follows its own market"
        );
        prices.adopt("test:b", 2);
        assert_eq!(prices.entries("test:a", 2), [TicketPriceEntry::Market; 2]);
        assert_eq!(parse_ticket_price("100.25", 2), Some(10_025));
        assert_eq!(parse_ticket_price(" 100 ", 2), Some(10_000));
        for rejected in ["", "0", "-1", "abc"] {
            assert_eq!(parse_ticket_price(rejected, 2), None, "{rejected:?}");
        }
    }

    #[test]
    fn ticket_prices_rest_behind_the_touch_for_limits_and_beyond_it_for_stops() {
        use aeris_trading::OrderSide::{Buy, Sell};
        let frame = book();
        assert_eq!(ticket_price(TicketAction::Market, Buy, &frame, 4), Ok(None));
        assert_eq!(
            ticket_price(TicketAction::Limit, Buy, &frame, 0),
            Ok(Some(10_000))
        );
        assert_eq!(
            ticket_price(TicketAction::Limit, Buy, &frame, 2),
            Ok(Some(9_950))
        );
        assert_eq!(
            ticket_price(TicketAction::Limit, Sell, &frame, 2),
            Ok(Some(10_075))
        );
        assert_eq!(
            ticket_price(TicketAction::Stop, Buy, &frame, 2),
            Ok(Some(10_075))
        );
        assert_eq!(
            ticket_price(TicketAction::StopLimit, Sell, &frame, 2),
            Ok(Some(9_950))
        );
        assert_eq!(
            ticket_price(TicketAction::Stop, Buy, &frame, 0),
            Err(STOP_OFFSET_REQUIRED.get())
        );
        // An offset through zero is refused rather than sent as a non-positive price.
        assert!(ticket_price(TicketAction::Limit, Buy, &frame, 400).is_err());
        let mut no_grid = book();
        no_grid.price_increment = None;
        assert!(ticket_price(TicketAction::Limit, Buy, &no_grid, 1).is_err());
        assert_eq!(
            ticket_price(TicketAction::Limit, Buy, &no_grid, 0),
            Ok(Some(10_000))
        );
        let mut no_bid = book();
        no_bid.best_bid = None;
        assert!(ticket_price(TicketAction::Limit, Buy, &no_bid, 0).is_err());
    }

    #[test]
    fn replay_ticket_prices_measure_from_the_newest_close() {
        use aeris_trading::OrderSide::{Buy, Sell};
        let touch = super::super::bar_replay_trading::ReplayTouch {
            close_units: 10_000,
            tick_units: Some(25),
        };
        let price = |action, side, offset| replay_ticket_price(action, side, touch, offset);
        assert_eq!(price(TicketAction::Market, Buy, 2), Ok(None));
        assert_eq!(price(TicketAction::Limit, Buy, 2), Ok(Some(9_950)));
        assert_eq!(price(TicketAction::Limit, Sell, 2), Ok(Some(10_050)));
        assert_eq!(price(TicketAction::Stop, Buy, 2), Ok(Some(10_050)));
        assert_eq!(price(TicketAction::StopLimit, Sell, 2), Ok(Some(9_950)));
        let no_tick = super::super::bar_replay_trading::ReplayTouch {
            tick_units: None,
            ..touch
        };
        assert!(replay_ticket_price(TicketAction::Limit, Buy, no_tick, 1).is_err());
    }

    const fn ticks(distance: u32) -> TicketOffset {
        TicketOffset {
            unit: DistanceUnit::Ticks,
            distance,
        }
    }

    #[test]
    fn typed_ticks_stay_within_each_fields_range() {
        let parse = |number: TicketNumber, text| number.parse(text, DistanceUnit::Ticks);
        assert_eq!(parse(TicketNumber::Offset, " 0 "), Some(0));
        assert_eq!(parse(TicketNumber::Stop, "0"), None);
        assert_eq!(parse(TicketNumber::Target, "16"), Some(16));
        for rejected in ["", "-1", "1.5", "1000", "ten"] {
            assert_eq!(parse(TicketNumber::Stop, rejected), None, "{rejected:?}");
        }
        let mut settings = TicketSettings::default();
        TicketNumber::Offset.set(&mut settings, 3);
        assert_eq!(
            settings.ticks_diff(),
            None,
            "with Ticks diff off orders send the price fields"
        );
        settings.offset_enabled = true;
        assert_eq!(settings.ticks_diff(), Some(ticks(3)));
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
        let parse = |number: TicketNumber, text| number.parse(text, DistanceUnit::Percent);
        assert_eq!(parse(TicketNumber::Offset, "0"), Some(0));
        assert_eq!(parse(TicketNumber::Stop, "0"), None);
        assert_eq!(parse(TicketNumber::Stop, " 0.25 "), Some(25));
        assert_eq!(parse(TicketNumber::Stop, ".5"), Some(50));
        assert_eq!(parse(TicketNumber::Target, "1."), Some(100));
        assert_eq!(parse(TicketNumber::Target, "50"), Some(5_000));
        for rejected in ["", ".", "-1", "0.125", "50.01", "1e2", "1,5", "ten"] {
            assert_eq!(parse(TicketNumber::Stop, rejected), None, "{rejected:?}");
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
        let percent = |distance| TicketOffset {
            unit: DistanceUnit::Percent,
            distance,
        };
        // 0.10% behind the bid is 80 ticks; 0 joins the touch.
        assert_eq!(
            touch_price(TicketAction::Limit, Buy, touch, percent(10)),
            Ok(Some(1_999_975 - 80 * 25))
        );
        assert_eq!(
            touch_price(TicketAction::Limit, Sell, touch, percent(0)),
            Ok(Some(2_000_000))
        );
        let bracket = TicketBracketDistances {
            unit: DistanceUnit::Percent,
            stop: 10,
            target: 25,
        };
        // A market buy's bracket is measured from the ask it takes.
        let reference = touch.entry_reference(Buy, &TicketPricing::default());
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
    fn limit_draft_order_uses_explicit_user_side_and_resting_initial_offset() {
        let touch = TicketTouch::of_frame(&book());
        let market = TicketMarket {
            instrument: "test:instrument".to_string(),
            scale: 2,
            touch,
        };
        // Initial Buy Limit starts below bid (100.00 - 1.00 = 99.00);
        // initial Sell Limit starts above ask (100.25 + 1.00 = 101.25).
        assert_eq!(
            initial_limit_price(&market, aeris_trading::OrderSide::Buy),
            Some(9_900)
        );
        assert_eq!(
            initial_limit_price(&market, aeris_trading::OrderSide::Sell),
            Some(10_125)
        );
        // On high-priced fine-tick crypto (e.g. $70,000.00 with $0.01 tick), the initial offset
        // scales (~0.10% = $70.00) instead of sitting $0.04 from the touch.
        let crypto = TicketMarket {
            instrument: "test:crypto".to_string(),
            scale: 2,
            touch: TicketTouch {
                bid: Some(7_000_000),
                ask: Some(7_000_001),
                tick: Some(1),
            },
        };
        assert_eq!(
            initial_limit_price(&crypto, aeris_trading::OrderSide::Buy),
            Some(6_993_000)
        );
        assert_eq!(
            initial_limit_price(&crypto, aeris_trading::OrderSide::Sell),
            Some(7_007_001)
        );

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
        assert!(buy_draft.annotations.is_empty());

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
    fn price_stepping_and_chart_drag_snapping_stay_on_tick() {
        assert_eq!(stepped_ticket_price(10_000, 25, true), Some(10_025));
        assert_eq!(stepped_ticket_price(10_000, 25, false), Some(9_975));
        assert_eq!(stepped_ticket_price(25, 25, false), None);
        assert_eq!(stepped_ticket_price(10_000, 0, true), None);

        assert_eq!(snapped_chart_price_units(100.13, 2, Some(25)), Some(10_025));
        assert_eq!(snapped_chart_price_units(100.12, 2, Some(25)), Some(10_000));
        assert_eq!(snapped_chart_price_units(100.12, 2, None), Some(10_012));
        assert_eq!(snapped_chart_price_units(0.0, 2, Some(25)), None);
        assert_eq!(snapped_chart_price_units(f64::NAN, 2, Some(25)), None);
    }
}
