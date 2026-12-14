//! Order templates (ATM strategies): the template the order ticket, the trading shortcuts and
//! the chart trade bar place their brackets with, and the dialog that creates, edits and
//! duplicates a template, with its delete confirmation. The trading owner holds and validates
//! every template; the chart chrome keeps only which one orders use.

use super::order_ticket::{TicketBracketDistances, parse_percent_distance, percent_distance_text};
use super::*;
use aeris_desktop::trading::{TicketBracket, TicketProtection};
use aeris_localization::{common, order_templates, tr};
use aeris_trading_runtime::{
    DistanceUnit, MAXIMUM_BRACKET_TARGETS, MAXIMUM_ORDER_TEMPLATE_NAME_CHARS,
    MAXIMUM_ORDER_TEMPLATE_QUANTITY, MAXIMUM_ORDER_TEMPLATES, OrderTemplate, OrderTemplateError,
    OrderTemplateInvalid, OrderTemplateTarget, OrderTemplateTrailing, order_template_id,
    order_template_key,
};
use std::num::NonZeroU64;

/// The template orders use, as the chart chrome names it and the trading owner publishes it.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum OrderTemplateChoice {
    /// No template: the ticket's own bracket, if any, protects its orders.
    None,
    Template(OrderTemplate),
    /// The chosen template is not among the owner's saved templates, so no order may stand in
    /// for it.
    Missing,
}

impl OrderTemplateChoice {
    /// `saved` is `None` until the trading owner has published its templates.
    pub(super) fn resolve(saved: Option<&[OrderTemplate]>, key: Option<NonZeroU64>) -> Self {
        let Some(key) = key else {
            return Self::None;
        };
        let template_id = order_template_id(key);
        saved
            .and_then(|saved| {
                saved
                    .iter()
                    .find(|template| template.template_id == template_id)
            })
            .cloned()
            .map_or(Self::Missing, Self::Template)
    }

    /// The template an account order is placed with, or why none may be placed.
    pub(super) fn template_id(&self) -> Result<Option<String>, &'static str> {
        match self {
            Self::None => Ok(None),
            Self::Template(template) => Ok(Some(template.template_id.clone())),
            Self::Missing => Err(tr!(order_templates::SELECTED_MISSING)),
        }
    }

    /// The exits an order-ticket entry carries: the template's bracket (the trading owner
    /// measures its distances), or else the ticket's, in ticks from `reference`, the entry
    /// price, on a grid of `tick_units` there.
    pub(super) fn ticket_protection(
        &self,
        ticket: Option<TicketBracketDistances>,
        reference: Option<i64>,
        tick_units: Option<i64>,
    ) -> Result<TicketProtection, &'static str> {
        Ok(match self.template_id()? {
            Some(template_id) => TicketProtection::Template(template_id),
            None => match ticket {
                Some(ticket) => TicketProtection::Bracket(ticket.ticks(reference, tick_units)?),
                None => TicketProtection::None,
            },
        })
    }

    /// The stop and target a bar replay trades, in ticks from `reference`, the replay entry:
    /// the replay holds one of each, so only a template with one target and no trailing stop
    /// can trade there.
    pub(super) fn replay_bracket(
        &self,
        ticket: Option<TicketBracketDistances>,
        reference: i64,
        tick_units: Option<i64>,
    ) -> Result<Option<TicketBracket>, &'static str> {
        match self {
            Self::None => ticket
                .map(|ticket| ticket.ticks(Some(reference), tick_units))
                .transpose(),
            Self::Template(template) => match template.targets.as_slice() {
                [target] if template.trailing_stop.is_none() => TicketBracketDistances {
                    unit: template.distance_unit,
                    stop: template.stop_offset,
                    target: target.offset,
                }
                .ticks(Some(reference), tick_units)
                .map(Some),
                _ => Err(tr!(order_templates::REPLAY_UNSUPPORTED)),
            },
            Self::Missing => Err(tr!(order_templates::SELECTED_MISSING)),
        }
    }
}

impl WorkspaceSurface {
    /// The template this surface's orders use, resolved at the click or key.
    pub(super) fn order_template_choice(&self, cx: &App) -> OrderTemplateChoice {
        let key = self.chart_chrome.order_template;
        match self.lifecycle.trading_store() {
            Some(store) => OrderTemplateChoice::resolve(
                store
                    .read(cx)
                    .current()
                    .map(|set| set.order_templates.as_slice()),
                key,
            ),
            None => OrderTemplateChoice::resolve(None, key),
        }
    }
}

/// A fresh template identity from the clock, stepping past any identity already saved; with
/// at most [`MAXIMUM_ORDER_TEMPLATES`] saved, that many steps always find a free one.
fn fresh_order_template_id(now_unix_nanos: i64, saved: &[OrderTemplate]) -> String {
    let mut key = u64::try_from(now_unix_nanos).unwrap_or(1);
    let mut template_id = order_template_id(NonZeroU64::new(key).unwrap_or(NonZeroU64::MIN));
    for _ in 0..=MAXIMUM_ORDER_TEMPLATES {
        if !saved
            .iter()
            .any(|template| template.template_id == template_id)
        {
            break;
        }
        key = key.wrapping_add(1);
        template_id = order_template_id(NonZeroU64::new(key).unwrap_or(NonZeroU64::MIN));
    }
    template_id
}

/// One editor field. The stop, target offsets and trailing fields hold distances in the
/// editor's [`DistanceUnit`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum EditorField {
    Name,
    Quantity,
    Stop,
    TargetOffset(usize),
    TargetQuantity(usize),
    TrailingActivation,
    TrailingDistance,
}

const EDITOR_FIELD_COUNT: usize = 5 + 2 * MAXIMUM_BRACKET_TARGETS;

impl EditorField {
    const fn index(self) -> usize {
        match self {
            Self::Name => 0,
            Self::Quantity => 1,
            Self::Stop => 2,
            Self::TrailingActivation => 3,
            Self::TrailingDistance => 4,
            Self::TargetOffset(target) => 5 + 2 * target,
            Self::TargetQuantity(target) => 6 + 2 * target,
        }
    }
}

/// Why the editor could not save its template.
#[derive(Clone, Debug, PartialEq)]
enum EditorProblem {
    /// A quantity or tick field that does not hold a whole number.
    NotAWholeNumber(EditorField),
    /// A percent field that does not hold a number with at most two decimals.
    NotAPercent(EditorField),
    Refused(OrderTemplateError),
}

impl EditorProblem {
    fn marks(&self, field: EditorField) -> bool {
        use OrderTemplateInvalid as Invalid;
        match self {
            Self::NotAWholeNumber(problem) | Self::NotAPercent(problem) => *problem == field,
            Self::Refused(OrderTemplateError::Invalid(invalid)) => matches!(
                (invalid, field),
                (Invalid::Name, EditorField::Name)
                    | (
                        Invalid::Quantity | Invalid::TargetTotal,
                        EditorField::Quantity
                    )
                    | (Invalid::StopOffset, EditorField::Stop)
                    | (
                        Invalid::TargetOffset | Invalid::TargetOrder,
                        EditorField::TargetOffset(_)
                    )
                    | (
                        Invalid::TargetQuantity | Invalid::TargetTotal | Invalid::TargetSplit,
                        EditorField::TargetQuantity(_),
                    )
                    | (
                        Invalid::TrailingStop,
                        EditorField::TrailingActivation | EditorField::TrailingDistance,
                    )
            ),
            Self::Refused(_) => false,
        }
    }

    /// The problem's text, with distance limits in the editor's `unit`.
    fn message(&self, unit: DistanceUnit) -> String {
        match self {
            Self::NotAWholeNumber(_) => tr!(order_templates::WHOLE_NUMBER_REQUIRED).to_string(),
            Self::NotAPercent(_) => tr!(order_templates::PERCENT_REQUIRED).to_string(),
            Self::Refused(error) => order_template_error_text(error, unit),
        }
    }
}

/// The text a refused template command shows, chosen by the refusal's kind; distance limits
/// are given in `unit`.
fn order_template_error_text(error: &OrderTemplateError, unit: DistanceUnit) -> String {
    match error {
        OrderTemplateError::Invalid(invalid) => order_template_invalid_text(*invalid, unit),
        OrderTemplateError::TooManyTemplates => {
            tr!(order_templates::TOO_MANY, maximum = MAXIMUM_ORDER_TEMPLATES)
        }
        OrderTemplateError::UnknownTemplate => tr!(order_templates::UNKNOWN_TEMPLATE).to_string(),
        OrderTemplateError::RevisionMustAdvance { .. } => {
            tr!(order_templates::REVISION_MUST_ADVANCE).to_string()
        }
        OrderTemplateError::Owner(detail) => {
            tr!(order_templates::SAVE_FAILED, error = detail)
        }
    }
}

/// A refused stop, target or trailing distance, worded in the template's unit: `ticks` names
/// the limit in ticks, `percent` in percent of the entry.
fn distance_invalid_text(
    ticks: aeris_localization::Text,
    percent: aeris_localization::Text,
    unit: DistanceUnit,
) -> String {
    match unit {
        DistanceUnit::Ticks => tr!(ticks, maximum = unit.maximum()),
        DistanceUnit::Percent => tr!(percent, maximum = percent_distance_text(unit.maximum())),
    }
}

fn order_template_invalid_text(invalid: OrderTemplateInvalid, unit: DistanceUnit) -> String {
    match invalid {
        OrderTemplateInvalid::Identity => tr!(order_templates::INVALID_IDENTITY).to_string(),
        OrderTemplateInvalid::Revision => tr!(order_templates::INVALID_REVISION).to_string(),
        OrderTemplateInvalid::Name => tr!(
            order_templates::INVALID_NAME,
            maximum = MAXIMUM_ORDER_TEMPLATE_NAME_CHARS
        ),
        OrderTemplateInvalid::Quantity => tr!(
            order_templates::INVALID_QUANTITY,
            maximum = MAXIMUM_ORDER_TEMPLATE_QUANTITY
        ),
        OrderTemplateInvalid::StopOffset => distance_invalid_text(
            order_templates::INVALID_STOP,
            order_templates::INVALID_STOP_PERCENT,
            unit,
        ),
        OrderTemplateInvalid::TargetCount => tr!(
            order_templates::INVALID_TARGET_COUNT,
            maximum = MAXIMUM_BRACKET_TARGETS
        ),
        OrderTemplateInvalid::TargetOffset => distance_invalid_text(
            order_templates::INVALID_TARGET_OFFSET,
            order_templates::INVALID_TARGET_OFFSET_PERCENT,
            unit,
        ),
        OrderTemplateInvalid::TargetOrder => tr!(order_templates::INVALID_TARGET_ORDER).to_string(),
        OrderTemplateInvalid::TargetQuantity => {
            tr!(order_templates::INVALID_TARGET_QUANTITY).to_string()
        }
        OrderTemplateInvalid::TargetTotal => tr!(order_templates::INVALID_TARGET_TOTAL).to_string(),
        OrderTemplateInvalid::TargetSplit => tr!(order_templates::INVALID_TARGET_SPLIT).to_string(),
        OrderTemplateInvalid::TrailingStop => distance_invalid_text(
            order_templates::INVALID_TRAILING,
            order_templates::INVALID_TRAILING_PERCENT,
            unit,
        ),
    }
}

fn parse_whole(text: &str) -> Option<u32> {
    let text = text.trim();
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

/// A distance field's text in `unit`: whole ticks, or a percent with at most two decimals in
/// hundredths.
fn parse_distance(text: &str, unit: DistanceUnit) -> Option<u32> {
    match unit {
        DistanceUnit::Ticks => parse_whole(text),
        DistanceUnit::Percent => parse_percent_distance(text),
    }
}

/// A distance's field text in `unit`.
fn distance_text(distance: u32, unit: DistanceUnit) -> String {
    match unit {
        DistanceUnit::Ticks => distance.to_string(),
        DistanceUnit::Percent => percent_distance_text(distance),
    }
}

/// The template the editor's fields describe, checked by the owner's own validation so the
/// editor refuses exactly what the owner would.
fn draft_template(
    template_id: String,
    revision: u32,
    shape: EditorShape,
    text: impl Fn(EditorField) -> String,
) -> Result<OrderTemplate, EditorProblem> {
    let EditorShape {
        unit,
        target_count,
        trailing,
    } = shape;
    let whole = |field| parse_whole(&text(field)).ok_or(EditorProblem::NotAWholeNumber(field));
    let distance = |field| {
        parse_distance(&text(field), unit).ok_or(match unit {
            DistanceUnit::Ticks => EditorProblem::NotAWholeNumber(field),
            DistanceUnit::Percent => EditorProblem::NotAPercent(field),
        })
    };
    let quantity = whole(EditorField::Quantity)?;
    let stop_offset = distance(EditorField::Stop)?;
    let targets = (0..target_count.min(MAXIMUM_BRACKET_TARGETS))
        .map(|target| {
            Ok(OrderTemplateTarget {
                offset: distance(EditorField::TargetOffset(target))?,
                quantity: whole(EditorField::TargetQuantity(target))?,
            })
        })
        .collect::<Result<Vec<_>, EditorProblem>>()?;
    let trailing_stop = if trailing {
        Some(OrderTemplateTrailing {
            activation: distance(EditorField::TrailingActivation)?,
            distance: distance(EditorField::TrailingDistance)?,
        })
    } else {
        None
    };
    let template = OrderTemplate {
        template_id,
        revision,
        name: text(EditorField::Name).trim().to_string(),
        quantity,
        distance_unit: unit,
        stop_offset,
        targets,
        trailing_stop,
    };
    template
        .validate()
        .map_err(|invalid| EditorProblem::Refused(OrderTemplateError::Invalid(invalid)))?;
    Ok(template)
}

/// What the editor opens on.
pub(super) enum OrderTemplateDraft {
    New,
    Edit(OrderTemplate),
    Duplicate(OrderTemplate),
}

/// The open template dialog, the template awaiting delete confirmation and the command in
/// flight.
#[derive(Default)]
pub(super) struct OrderTemplatesUi {
    editor: Option<OrderTemplateEditor>,
    delete_confirmation: Option<OrderTemplate>,
    next_command: u64,
}

impl OrderTemplatesUi {
    pub(super) fn modal_open(&self) -> bool {
        self.editor.is_some() || self.delete_confirmation.is_some()
    }
}

/// The parts of the editor's template its fields do not hold: the distance unit, how many
/// target rows it shows and whether it has a trailing stop.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct EditorShape {
    unit: DistanceUnit,
    target_count: usize,
    trailing: bool,
}

struct OrderTemplateEditor {
    /// The identity and revision the save writes: a fresh identity for a new or duplicated
    /// template, the next revision for an edited one.
    template_id: String,
    revision: u32,
    editing: bool,
    fields: [Entity<InputState>; EDITOR_FIELD_COUNT],
    shape: EditorShape,
    problem: Option<EditorProblem>,
    /// The save in flight, which holds further saves until its reply.
    pending: Option<u64>,
    _input_events: Vec<gpui::Subscription>,
}

impl OrderTemplateEditor {
    fn input(&self, field: EditorField) -> &Entity<InputState> {
        &self.fields[field.index()]
    }

    fn marks(&self, field: EditorField) -> bool {
        self.problem
            .as_ref()
            .is_some_and(|problem| problem.marks(field))
    }
}

/// The stop, first target and trailing distances a fresh editor shows in `unit`: an 8-tick
/// stop, a 16-tick target and a trailing stop activating after 8 ticks and trailing by 4, or
/// 0.10%, 0.20%, 0.10% and 0.05% of the entry.
const fn default_distances(unit: DistanceUnit) -> (u32, u32, OrderTemplateTrailing) {
    match unit {
        DistanceUnit::Ticks => (
            8,
            16,
            OrderTemplateTrailing {
                activation: 8,
                distance: 4,
            },
        ),
        DistanceUnit::Percent => (
            10,
            20,
            OrderTemplateTrailing {
                activation: 10,
                distance: 5,
            },
        ),
    }
}

/// The stop, target and trailing fields of a template, written in `unit`.
fn distance_values(
    unit: DistanceUnit,
    stop: u32,
    targets: &[u32],
    trailing: OrderTemplateTrailing,
) -> Vec<(EditorField, String)> {
    let mut values = vec![(EditorField::Stop, distance_text(stop, unit))];
    for (index, offset) in targets.iter().enumerate() {
        values.push((
            EditorField::TargetOffset(index),
            distance_text(*offset, unit),
        ));
    }
    values.push((
        EditorField::TrailingActivation,
        distance_text(trailing.activation, unit),
    ));
    values.push((
        EditorField::TrailingDistance,
        distance_text(trailing.distance, unit),
    ));
    values
}

/// The values the editor opens with: a new template starts at one contract with the tick
/// [`default_distances`].
fn draft_values(template: Option<&OrderTemplate>) -> Vec<(EditorField, String)> {
    let Some(template) = template else {
        let (stop, target, trailing) = default_distances(DistanceUnit::Ticks);
        let mut values = vec![
            (EditorField::Quantity, "1".to_string()),
            (EditorField::TargetQuantity(0), "1".to_string()),
        ];
        values.extend(distance_values(
            DistanceUnit::Ticks,
            stop,
            &[target],
            trailing,
        ));
        return values;
    };
    let unit = template.distance_unit;
    let mut values = vec![
        (EditorField::Name, template.name.clone()),
        (EditorField::Quantity, template.quantity.to_string()),
    ];
    for (index, target) in template.targets.iter().enumerate() {
        values.push((
            EditorField::TargetQuantity(index),
            target.quantity.to_string(),
        ));
    }
    let offsets = template
        .targets
        .iter()
        .map(|target| target.offset)
        .collect::<Vec<_>>();
    let trailing = template.trailing_stop.unwrap_or(default_distances(unit).2);
    values.extend(distance_values(
        unit,
        template.stop_offset,
        &offsets,
        trailing,
    ));
    values
}

/// A template command's reply.
enum TemplateReply {
    Saved(OrderTemplate),
    Removed(OrderTemplate),
}

/// A refused template command; a refused save keeps the unit its distances were typed in.
enum TemplateFailure {
    Save(OrderTemplateError, DistanceUnit),
    Remove(OrderTemplateError),
}

impl TerminalApp {
    /// Makes `key` the template every order control uses. Every surface saves its own copy of
    /// the chart chrome, so each one carries the choice.
    pub(super) fn select_order_template(
        &mut self,
        key: Option<NonZeroU64>,
        cx: &mut Context<Self>,
    ) {
        if self.chrome.preferences().order_template == key {
            return;
        }
        self.chrome.preferences_mut().order_template = key;
        for workspace in self.tabs.iter() {
            for pane in &workspace.panes {
                pane.surface.update(cx, |surface, surface_cx| {
                    surface.chart_chrome.order_template = key;
                    surface_cx.notify();
                });
            }
        }
        self.save_chart_chrome_preferences(cx);
        cx.notify();
    }

    fn subscribe_template_inputs(
        fields: &[Entity<InputState>],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<gpui::Subscription> {
        fields
            .iter()
            .map(|input| {
                cx.subscribe_in(
                    input,
                    window,
                    |terminal, _, event: &InputEvent, window, cx| match event {
                        InputEvent::PressEnter { .. } => terminal.save_order_template(window, cx),
                        InputEvent::Change => terminal.clear_order_template_problem(cx),
                        InputEvent::Blur | InputEvent::Focus => {}
                    },
                )
            })
            .collect()
    }
    pub(super) fn open_order_template_editor(
        &mut self,
        draft: OrderTemplateDraft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let saved = self
            .services
            .trading_store()
            .read(cx)
            .current()
            .map_or(&[][..], |set| set.order_templates.as_slice());
        let fresh = fresh_order_template_id(self.lifecycle.trading_feedback().now(), saved);
        let (template_id, revision, editing, source) = match draft {
            OrderTemplateDraft::New => (fresh, 1, false, None),
            OrderTemplateDraft::Edit(template) => (
                template.template_id.clone(),
                template.revision.saturating_add(1),
                true,
                Some(template),
            ),
            OrderTemplateDraft::Duplicate(mut template) => {
                template.name = tr!(order_templates::COPY_NAME, name = template.name);
                (fresh, 1, false, Some(template))
            }
        };
        let fields = std::array::from_fn(|index| {
            cx.new(|input_cx| {
                let input = InputState::new(window, input_cx);
                if index == EditorField::Name.index() {
                    input.placeholder(tr!(order_templates::NAME_PLACEHOLDER))
                } else {
                    input
                }
            })
        });
        for (field, value) in draft_values(source.as_ref()) {
            fields[field.index()].update(cx, |input, input_cx| {
                input.set_value(value, window, input_cx);
            });
        }
        let input_events = Self::subscribe_template_inputs(&fields, window, cx);
        fields[EditorField::Name.index()].update(cx, |input, input_cx| {
            input.focus(window, input_cx);
        });
        self.pages.order_templates.delete_confirmation = None;
        self.pages.order_templates.editor = Some(OrderTemplateEditor {
            template_id,
            revision,
            editing,
            fields,
            shape: EditorShape {
                unit: source
                    .as_ref()
                    .map_or(DistanceUnit::Ticks, |template| template.distance_unit),
                target_count: source.as_ref().map_or(1, |template| {
                    template.targets.len().clamp(1, MAXIMUM_BRACKET_TARGETS)
                }),
                trailing: source
                    .as_ref()
                    .is_some_and(|template| template.trailing_stop.is_some()),
            },
            problem: None,
            pending: None,
            _input_events: input_events,
        });
        cx.notify();
    }

    fn clear_order_template_problem(&mut self, cx: &mut Context<Self>) {
        if let Some(editor) = self.pages.order_templates.editor.as_mut()
            && editor.problem.take().is_some()
        {
            cx.notify();
        }
    }

    fn add_order_template_target(&mut self, cx: &mut Context<Self>) {
        if let Some(editor) = self.pages.order_templates.editor.as_mut()
            && editor.shape.target_count < MAXIMUM_BRACKET_TARGETS
        {
            editor.shape.target_count += 1;
            editor.problem = None;
            cx.notify();
        }
    }

    /// Measures the template's distances in `unit`. The stop, target and trailing fields
    /// restart at that unit's defaults, the further targets each one default target apart,
    /// so no number typed as ticks is read as a percent or the other way round.
    fn set_order_template_distance_unit(
        &mut self,
        unit: DistanceUnit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = self.pages.order_templates.editor.as_mut() else {
            return;
        };
        if editor.shape.unit == unit {
            return;
        }
        editor.shape.unit = unit;
        editor.problem = None;
        let (stop, target, trailing) = default_distances(unit);
        let offsets = (1..=MAXIMUM_BRACKET_TARGETS)
            .map(|step| target.saturating_mul(u32::try_from(step).unwrap_or(u32::MAX)))
            .collect::<Vec<_>>();
        for (field, value) in distance_values(unit, stop, &offsets, trailing) {
            editor.input(field).update(cx, |input, input_cx| {
                input.set_value(value, window, input_cx);
            });
        }
        cx.notify();
    }

    /// Removes one target row; the further targets move up into its place.
    fn remove_order_template_target(
        &mut self,
        target: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = self.pages.order_templates.editor.as_mut() else {
            return;
        };
        let count = editor.shape.target_count;
        if count <= 1 || target >= count {
            return;
        }
        for row in target..count {
            for field in [EditorField::TargetOffset, EditorField::TargetQuantity] {
                let value = if row + 1 < count {
                    editor.input(field(row + 1)).read(cx).value().to_string()
                } else {
                    String::new()
                };
                editor.input(field(row)).update(cx, |input, input_cx| {
                    input.set_value(value, window, input_cx);
                });
            }
        }
        editor.shape.target_count -= 1;
        editor.problem = None;
        cx.notify();
    }

    fn set_order_template_trailing(&mut self, trailing: bool, cx: &mut Context<Self>) {
        if let Some(editor) = self.pages.order_templates.editor.as_mut() {
            editor.shape.trailing = trailing;
            editor.problem = None;
            cx.notify();
        }
    }

    /// Checks the editor's template and sends it to the trading owner, or shows why it cannot
    /// be saved.
    pub(super) fn save_order_template(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ui = &mut self.pages.order_templates;
        let Some(editor) = ui.editor.as_mut() else {
            return;
        };
        if editor.pending.is_some() {
            return;
        }
        let draft = draft_template(
            editor.template_id.clone(),
            editor.revision,
            editor.shape,
            |field| editor.input(field).read(cx).value().to_string(),
        );
        let unit = editor.shape.unit;
        let template = match draft {
            Ok(template) => template,
            Err(problem) => {
                editor.problem = Some(problem);
                cx.notify();
                return;
            }
        };
        ui.next_command += 1;
        let token = ui.next_command;
        editor.pending = Some(token);
        editor.problem = None;
        self.send_order_template_command(
            token,
            move |service| {
                service
                    .save_order_template(template)
                    .map(TemplateReply::Saved)
                    .map_err(|error| TemplateFailure::Save(error, unit))
            },
            window,
            cx,
        );
    }

    pub(super) fn request_order_template_delete(
        &mut self,
        template: OrderTemplate,
        cx: &mut Context<Self>,
    ) {
        self.pages.order_templates.editor = None;
        self.pages.order_templates.delete_confirmation = Some(template);
        cx.notify();
    }

    fn delete_order_template(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ui = &mut self.pages.order_templates;
        let Some(template) = ui.delete_confirmation.take() else {
            return;
        };
        ui.next_command += 1;
        let token = ui.next_command;
        self.send_order_template_command(
            token,
            move |service| match service.remove_order_template(template.template_id.clone()) {
                Ok(()) => Ok(TemplateReply::Removed(template)),
                Err(error) => Err(TemplateFailure::Remove(error)),
            },
            window,
            cx,
        );
        self.focus_workspace(window, cx);
    }

    pub(super) fn cancel_order_template_dialog(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pages.order_templates.editor = None;
        self.pages.order_templates.delete_confirmation = None;
        self.focus_workspace(window, cx);
        cx.notify();
    }

    /// Runs a template command off the UI thread; the reply comes back to this window.
    fn send_order_template_command(
        &mut self,
        token: u64,
        command: impl FnOnce(
            &aeris_trading_runtime::TradingService,
        ) -> Result<TemplateReply, TemplateFailure>
        + Send
        + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let service = self.lifecycle.trading().clone();
        cx.spawn_in(window, async move |terminal, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { command(&service) })
                .await;
            if let Err(error) = terminal.update_in(cx, |terminal, window, terminal_cx| {
                terminal.finish_order_template_command(token, result, window, terminal_cx);
            }) && terminal.upgrade().is_some()
            {
                diagnostic!("An order template reply could not reach its window: {error}");
            }
        })
        .detach();
        cx.notify();
    }

    fn finish_order_template_command(
        &mut self,
        token: u64,
        result: Result<TemplateReply, TemplateFailure>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let feedback = self.lifecycle.trading_feedback().clone();
        let ui = &mut self.pages.order_templates;
        let editor = ui
            .editor
            .as_mut()
            .filter(|editor| editor.pending == Some(token));
        match result {
            Ok(TemplateReply::Saved(template)) => {
                if editor.is_some() {
                    ui.editor = None;
                    self.focus_workspace(window, cx);
                }
                feedback.record(Ok(tr!(order_templates::SAVED, name = template.name)));
                self.select_order_template(order_template_key(&template.template_id), cx);
            }
            Ok(TemplateReply::Removed(template)) => {
                feedback.record(Ok(tr!(order_templates::DELETED, name = template.name)));
                if self.chrome.preferences().order_template
                    == order_template_key(&template.template_id)
                {
                    self.select_order_template(None, cx);
                }
            }
            Err(TemplateFailure::Save(error, unit)) => match editor {
                Some(editor) => {
                    editor.pending = None;
                    editor.problem = Some(EditorProblem::Refused(error));
                }
                None => feedback.record(Err(order_template_error_text(&error, unit))),
            },
            Err(TemplateFailure::Remove(error)) => {
                // A removal names no distance, so its unit never shows.
                let detail = order_template_error_text(&error, DistanceUnit::Ticks);
                feedback.record(Err(tr!(order_templates::DELETE_FAILED, error = detail)));
            }
        }
        cx.notify();
    }

    /// The open template dialog, if any.
    pub(super) fn order_templates_dialog_layer(
        &self,
        terminal: &Entity<Self>,
    ) -> Option<AnyElement> {
        let theme = self.theme;
        let ui = &self.pages.order_templates;
        if let Some(template) = ui.delete_confirmation.as_ref() {
            let cancel = terminal.clone();
            let confirm = terminal.clone();
            return Some(
                ConfirmationDialog::new(
                    "order_template_delete_dialog",
                    tr!(order_templates::DELETE_TITLE),
                    ConfirmationTone::Destructive,
                    &theme,
                    move |window, cx| {
                        cancel.update(cx, |terminal, cx| {
                            terminal.cancel_order_template_dialog(window, cx);
                        });
                    },
                    move |window, cx| {
                        confirm.update(cx, |terminal, cx| {
                            terminal.delete_order_template(window, cx);
                        });
                    },
                )
                .confirm_label(tr!(order_templates::DELETE_CONFIRM))
                .message(tr!(
                    order_templates::DELETE_MESSAGE,
                    name = template.name.as_str()
                ))
                .into_any_element(),
            );
        }
        let editor = ui.editor.as_ref()?;
        Some(order_template_editor_dialog(terminal, editor, &theme))
    }
}

fn field_label(label: impl Into<SharedString>, theme: &AerisTheme) -> Div {
    div()
        .text_xs()
        .text_color(gpui_color(theme.colors.text_tertiary))
        .child(label.into())
}

/// A labelled editor input that grows to share its row.
fn editor_input(
    editor: &OrderTemplateEditor,
    field: EditorField,
    label: impl Into<SharedString>,
    theme: &AerisTheme,
) -> Div {
    div()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .gap_1()
        .child(field_label(label, theme))
        .child(
            Input::new(editor.input(field))
                .platform(theme)
                .invalid(editor.marks(field)),
        )
}

/// The heading, one row per target and the button that adds one.
fn editor_targets(
    terminal: &Entity<TerminalApp>,
    editor: &OrderTemplateEditor,
    theme: &AerisTheme,
) -> Div {
    let add = terminal.clone();
    let rows = (0..editor.shape.target_count).map(|target| {
        let remove = terminal.clone();
        let number = target + 1;
        div()
            .flex()
            .items_end()
            .gap_2()
            .child(editor_input(
                editor,
                EditorField::TargetOffset(target),
                match editor.shape.unit {
                    DistanceUnit::Ticks => {
                        tr!(order_templates::TARGET_TICKS_LABEL, number = number)
                    }
                    DistanceUnit::Percent => {
                        tr!(order_templates::TARGET_PERCENT_LABEL, number = number)
                    }
                },
                theme,
            ))
            .child(editor_input(
                editor,
                EditorField::TargetQuantity(target),
                tr!(order_templates::TARGET_QUANTITY_LABEL),
                theme,
            ))
            .child(
                Button::new(("order_template_remove_target", target), theme)
                    .variant(ButtonVariant::Ghost)
                    .icon(header_icon(HugeIcon::Close))
                    .aria_label(tr!(order_templates::REMOVE_TARGET_ARIA, number = number))
                    .disabled(editor.shape.target_count <= 1)
                    .on_click(move |_, window, cx| {
                        remove.update(cx, |terminal, terminal_cx| {
                            terminal.remove_order_template_target(target, window, terminal_cx);
                        });
                    }),
            )
    });
    div()
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .text_sm()
                .font_weight(platform_font_weight(TypographyRole::Emphasis))
                .text_color(gpui_color(theme.colors.text_primary))
                .child(tr!(order_templates::TARGETS_HEADING)),
        )
        .children(rows)
        .child(
            div().flex().child(
                Button::new("order_template_add_target", theme)
                    .variant(ButtonVariant::Secondary)
                    .button_size(ButtonSize::Sm)
                    .icon(header_icon(HugeIcon::Add))
                    .label(tr!(order_templates::ADD_TARGET))
                    .disabled(editor.shape.target_count >= MAXIMUM_BRACKET_TARGETS)
                    .on_click(move |_, _, cx| {
                        add.update(cx, TerminalApp::add_order_template_target);
                    }),
            ),
        )
}

/// A distance field's label in `unit`.
fn unit_label(
    unit: DistanceUnit,
    ticks: aeris_localization::Text,
    percent: aeris_localization::Text,
) -> &'static str {
    match unit {
        DistanceUnit::Ticks => tr!(ticks),
        DistanceUnit::Percent => tr!(percent),
    }
}

/// Whether the template measures its stop, targets and trailing stop in ticks or in percent
/// of the entry price.
fn editor_unit_picker(
    terminal: &Entity<TerminalApp>,
    editor: &OrderTemplateEditor,
    theme: &AerisTheme,
) -> Div {
    let mut picker = TabList::segmented(
        "order_template_units",
        tr!(order_templates::DISTANCE_UNIT_LABEL),
        theme,
    );
    for (index, (unit, label)) in [
        (DistanceUnit::Ticks, order_templates::UNIT_TICKS),
        (DistanceUnit::Percent, order_templates::UNIT_PERCENT),
    ]
    .into_iter()
    .enumerate()
    {
        let choose = terminal.clone();
        picker = picker.child(
            Tab::new(("order_template_unit", index), theme)
                .segment()
                .selected(editor.shape.unit == unit)
                .on_click(move |_, window, cx| {
                    choose.update(cx, |terminal, terminal_cx| {
                        terminal.set_order_template_distance_unit(unit, window, terminal_cx);
                    });
                })
                .child(tr!(label)),
        );
    }
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(field_label(
            tr!(order_templates::DISTANCE_UNIT_LABEL),
            theme,
        ))
        .child(picker)
}

/// The trailing stop switch and, while it is on, its activation and distance.
fn editor_trailing(
    terminal: &Entity<TerminalApp>,
    editor: &OrderTemplateEditor,
    theme: &AerisTheme,
) -> Div {
    let trailing = terminal.clone();
    let unit = editor.shape.unit;
    let fields = editor.shape.trailing.then(|| {
        div()
            .flex()
            .gap_2()
            .child(editor_input(
                editor,
                EditorField::TrailingActivation,
                unit_label(
                    unit,
                    order_templates::TRAILING_ACTIVATION_LABEL,
                    order_templates::TRAILING_ACTIVATION_PERCENT_LABEL,
                ),
                theme,
            ))
            .child(editor_input(
                editor,
                EditorField::TrailingDistance,
                unit_label(
                    unit,
                    order_templates::TRAILING_DISTANCE_LABEL,
                    order_templates::TRAILING_DISTANCE_PERCENT_LABEL,
                ),
                theme,
            ))
    });
    div()
        .flex()
        .flex_col()
        .gap_2()
        .child(
            SwitchRow::new(
                "order_template_trailing",
                tr!(order_templates::TRAILING_LABEL),
                editor.shape.trailing,
                theme,
            )
            .description(tr!(order_templates::TRAILING_DESCRIPTION))
            .on_change(move |on, _, _, cx| {
                trailing.update(cx, |terminal, terminal_cx| {
                    terminal.set_order_template_trailing(on, terminal_cx);
                });
            }),
        )
        .children(fields)
}

fn quantity_and_stop(editor: &OrderTemplateEditor, theme: &AerisTheme) -> gpui::Div {
    div()
        .flex()
        .gap_2()
        .child(editor_input(
            editor,
            EditorField::Quantity,
            tr!(order_templates::QUANTITY_LABEL),
            theme,
        ))
        .child(editor_input(
            editor,
            EditorField::Stop,
            unit_label(
                editor.shape.unit,
                order_templates::STOP_LABEL,
                order_templates::STOP_PERCENT_LABEL,
            ),
            theme,
        ))
}
fn order_template_editor_dialog(
    terminal: &Entity<TerminalApp>,
    editor: &OrderTemplateEditor,
    theme: &AerisTheme,
) -> AnyElement {
    let dismiss = terminal.clone();
    let cancel = terminal.clone();
    let save = terminal.clone();
    let title = if editor.editing {
        tr!(order_templates::EDIT_TITLE)
    } else {
        tr!(order_templates::NEW_TITLE)
    };
    let problem = editor.problem.as_ref().map(|problem| {
        div()
            .debug_selector(|| "order_template_problem".into())
            .text_xs()
            .text_color(gpui_color(theme.colors.text_danger))
            .child(problem.message(editor.shape.unit))
    });
    Dialog::new(
        "order_template_dialog",
        DialogSize::Md,
        theme,
        move |window, cx| {
            dismiss.update(cx, |terminal, cx| {
                terminal.cancel_order_template_dialog(window, cx);
            });
        },
    )
    .title(title)
    .child(editor_input(
        editor,
        EditorField::Name,
        tr!(order_templates::NAME_LABEL),
        theme,
    ))
    .child(editor_unit_picker(terminal, editor, theme))
    .child(quantity_and_stop(editor, theme))
    .child(editor_targets(terminal, editor, theme))
    .child(editor_trailing(terminal, editor, theme))
    .children(problem)
    .action(
        Button::new("order_template_cancel", theme)
            .variant(ButtonVariant::Secondary)
            .label(tr!(common::CANCEL))
            .on_click(move |_, window, cx| {
                cancel.update(cx, |terminal, cx| {
                    terminal.cancel_order_template_dialog(window, cx);
                });
            }),
    )
    .action(
        Button::new("order_template_save", theme)
            .variant(ButtonVariant::Primary)
            .label(tr!(order_templates::SAVE))
            .loading(editor.pending.is_some())
            .disabled(editor.pending.is_some())
            .on_click(move |_, window, cx| {
                save.update(cx, |terminal, cx| terminal.save_order_template(window, cx));
            }),
    )
    .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn key(value: u64) -> NonZeroU64 {
        NonZeroU64::new(value).expect("non-zero key")
    }

    fn template(value: u64, targets: &[(u32, u32)], trailing: bool) -> OrderTemplate {
        OrderTemplate {
            template_id: order_template_id(key(value)),
            revision: 1,
            name: format!("Template {value}"),
            quantity: targets.iter().map(|&(_, quantity)| quantity).sum(),
            distance_unit: DistanceUnit::Ticks,
            stop_offset: 8,
            targets: targets
                .iter()
                .map(|&(offset, quantity)| OrderTemplateTarget { offset, quantity })
                .collect(),
            trailing_stop: trailing.then_some(OrderTemplateTrailing {
                activation: 6,
                distance: 4,
            }),
        }
    }

    const fn shape(unit: DistanceUnit, target_count: usize, trailing: bool) -> EditorShape {
        EditorShape {
            unit,
            target_count,
            trailing,
        }
    }

    /// A 20,000.00 entry on a 0.25 grid, in price units.
    const ENTRY: i64 = 2_000_000;
    const QUARTER: Option<i64> = Some(25);

    const fn ticks_bracket(stop: u32, target: u32) -> TicketBracketDistances {
        TicketBracketDistances {
            unit: DistanceUnit::Ticks,
            stop,
            target,
        }
    }

    #[test]
    fn a_choice_names_a_saved_template_or_refuses_one_that_is_gone() {
        let saved = template(0x2a, &[(16, 1)], false);
        let set = [saved.clone()];
        assert_eq!(
            OrderTemplateChoice::resolve(Some(&set), None),
            OrderTemplateChoice::None
        );
        let chosen = OrderTemplateChoice::resolve(Some(&set), Some(key(0x2a)));
        assert_eq!(chosen, OrderTemplateChoice::Template(saved));
        assert_eq!(chosen.template_id(), Ok(Some("user-2a".to_string())));
        for missing in [
            OrderTemplateChoice::resolve(Some(&set), Some(key(0x2b))),
            OrderTemplateChoice::resolve(None, Some(key(0x2a))),
        ] {
            assert_eq!(missing, OrderTemplateChoice::Missing);
            assert_eq!(
                missing.template_id(),
                Err(tr!(order_templates::SELECTED_MISSING))
            );
        }
    }

    #[test]
    fn the_ticket_uses_the_template_bracket_before_its_own() {
        let own = ticks_bracket(4, 12);
        let protection = |choice: &OrderTemplateChoice, ticket| {
            choice.ticket_protection(ticket, Some(ENTRY), QUARTER)
        };
        assert_eq!(
            protection(&OrderTemplateChoice::None, Some(own)),
            Ok(TicketProtection::Bracket(TicketBracket {
                stop_ticks: 4,
                target_ticks: 12,
            }))
        );
        assert_eq!(
            protection(&OrderTemplateChoice::None, None),
            Ok(TicketProtection::None)
        );
        // 0.10% and 0.25% of a 20,000.00 entry on a 0.25 grid are 80 and 200 ticks.
        let percent = TicketBracketDistances {
            unit: DistanceUnit::Percent,
            stop: 10,
            target: 25,
        };
        assert_eq!(
            protection(&OrderTemplateChoice::None, Some(percent)),
            Ok(TicketProtection::Bracket(TicketBracket {
                stop_ticks: 80,
                target_ticks: 200,
            }))
        );
        assert!(
            OrderTemplateChoice::None
                .ticket_protection(Some(percent), Some(ENTRY), None)
                .is_err(),
            "a percent bracket needs the price increment"
        );
        let chosen = OrderTemplateChoice::Template(template(0x2a, &[(8, 1), (16, 1)], false));
        assert_eq!(
            protection(&chosen, Some(percent)),
            Ok(TicketProtection::Template("user-2a".to_string()))
        );
        assert!(
            protection(&OrderTemplateChoice::Missing, Some(own)).is_err(),
            "a vanished template never falls back to an unprotected or other bracket"
        );
    }

    #[test]
    fn a_replay_trades_only_a_single_target_template_without_trailing() {
        let own = ticks_bracket(4, 12);
        assert_eq!(
            OrderTemplateChoice::None.replay_bracket(Some(own), ENTRY, QUARTER),
            Ok(Some(TicketBracket {
                stop_ticks: 4,
                target_ticks: 12,
            }))
        );
        assert_eq!(
            OrderTemplateChoice::Template(template(1, &[(16, 2)], false))
                .replay_bracket(None, ENTRY, QUARTER),
            Ok(Some(TicketBracket {
                stop_ticks: 8,
                target_ticks: 16
            }))
        );
        // A percent template is measured from the replay entry.
        let mut percent = template(1, &[(20, 2)], false);
        percent.distance_unit = DistanceUnit::Percent;
        percent.stop_offset = 10;
        assert_eq!(
            OrderTemplateChoice::Template(percent).replay_bracket(None, ENTRY, QUARTER),
            Ok(Some(TicketBracket {
                stop_ticks: 80,
                target_ticks: 160
            }))
        );
        for unsupported in [
            template(1, &[(8, 1), (16, 1)], false),
            template(1, &[(16, 1)], true),
        ] {
            assert_eq!(
                OrderTemplateChoice::Template(unsupported).replay_bracket(
                    Some(own),
                    ENTRY,
                    QUARTER
                ),
                Err(tr!(order_templates::REPLAY_UNSUPPORTED))
            );
        }
        assert_eq!(
            OrderTemplateChoice::Missing.replay_bracket(None, ENTRY, QUARTER),
            Err(tr!(order_templates::SELECTED_MISSING))
        );
    }

    #[test]
    fn fresh_identities_step_past_saved_ones() {
        let saved = vec![
            template(0x10, &[(16, 1)], false),
            template(0x11, &[(16, 1)], false),
        ];
        assert_eq!(fresh_order_template_id(0x10, &saved), "user-12");
        assert_eq!(fresh_order_template_id(0x20, &saved), "user-20");
        assert_eq!(fresh_order_template_id(-5, &[]), "user-1");
    }

    fn texts(values: &[(EditorField, &str)]) -> impl Fn(EditorField) -> String {
        let values = values
            .iter()
            .map(|&(field, text)| (field.index(), text.to_string()))
            .collect::<HashMap<_, _>>();
        move |field| values.get(&field.index()).cloned().unwrap_or_default()
    }

    #[test]
    fn the_editor_builds_the_template_its_fields_describe() {
        let fields = texts(&[
            (EditorField::Name, "  Scalp  "),
            (EditorField::Quantity, "3"),
            (EditorField::Stop, "8"),
            (EditorField::TargetOffset(0), "4"),
            (EditorField::TargetQuantity(0), "1"),
            (EditorField::TargetOffset(1), "12"),
            (EditorField::TargetQuantity(1), "2"),
            // A hidden row and switched-off trailing fields are not read.
            (EditorField::TargetOffset(2), "x"),
            (EditorField::TrailingActivation, "x"),
        ]);
        let ticks = shape(DistanceUnit::Ticks, 2, false);
        let built =
            draft_template("user-2a".to_string(), 3, ticks, &fields).expect("a valid template");
        assert_eq!(
            built,
            OrderTemplate {
                template_id: "user-2a".to_string(),
                revision: 3,
                name: "Scalp".to_string(),
                quantity: 3,
                distance_unit: DistanceUnit::Ticks,
                stop_offset: 8,
                targets: vec![
                    OrderTemplateTarget {
                        offset: 4,
                        quantity: 1
                    },
                    OrderTemplateTarget {
                        offset: 12,
                        quantity: 2
                    },
                ],
                trailing_stop: None,
            }
        );
        assert_eq!(
            draft_template(
                "user-2a".to_string(),
                3,
                shape(DistanceUnit::Ticks, 2, true),
                &fields
            ),
            Err(EditorProblem::NotAWholeNumber(
                EditorField::TrailingActivation
            ))
        );
    }

    #[test]
    fn a_percent_editor_reads_its_distances_in_hundredths_of_a_percent() {
        let fields = texts(&[
            (EditorField::Name, "Swing"),
            (EditorField::Quantity, "2"),
            (EditorField::Stop, "0.25"),
            (EditorField::TargetOffset(0), ".5"),
            (EditorField::TargetQuantity(0), "1"),
            (EditorField::TargetOffset(1), "1"),
            (EditorField::TargetQuantity(1), "1"),
            (EditorField::TrailingActivation, "0.3"),
            (EditorField::TrailingDistance, "0.15"),
        ]);
        let built = draft_template(
            "user-2a".to_string(),
            1,
            shape(DistanceUnit::Percent, 2, true),
            &fields,
        )
        .expect("a valid percent template");
        assert_eq!(built.distance_unit, DistanceUnit::Percent);
        assert_eq!(built.stop_offset, 25);
        assert_eq!(
            built
                .targets
                .iter()
                .map(|target| target.offset)
                .collect::<Vec<_>>(),
            vec![50, 100]
        );
        assert_eq!(
            built.trailing_stop,
            Some(OrderTemplateTrailing {
                activation: 30,
                distance: 15,
            })
        );
        // Its fields read back as the same percents.
        let values = draft_values(Some(&built));
        assert!(values.contains(&(EditorField::Stop, "0.25".to_string())));
        assert!(values.contains(&(EditorField::TargetOffset(1), "1.00".to_string())));
    }

    #[test]
    fn percent_stops_reject_excess_precision_and_excess_distance() {
        let mut three_decimals = vec![(EditorField::Stop, "0.125")];
        three_decimals.extend([
            (EditorField::Quantity, "2"),
            (EditorField::TargetOffset(0), "0.5"),
            (EditorField::TargetQuantity(0), "2"),
        ]);
        let refused = draft_template(
            "user-2a".to_string(),
            1,
            shape(DistanceUnit::Percent, 1, false),
            texts(&three_decimals),
        );
        assert_eq!(refused, Err(EditorProblem::NotAPercent(EditorField::Stop)));
        let too_far = texts(&[
            (EditorField::Name, "Far"),
            (EditorField::Quantity, "1"),
            (EditorField::Stop, "60"),
            (EditorField::TargetOffset(0), "1"),
            (EditorField::TargetQuantity(0), "1"),
        ]);
        let problem = draft_template(
            "user-2a".to_string(),
            1,
            shape(DistanceUnit::Percent, 1, false),
            too_far,
        )
        .expect_err("beyond 50%");
        assert_eq!(
            problem.message(DistanceUnit::Percent),
            tr!(order_templates::INVALID_STOP_PERCENT, maximum = "50.00")
        );
    }

    #[test]
    fn the_editor_names_the_refused_field() {
        let base = [
            (EditorField::Name, "Scalp"),
            (EditorField::Quantity, "2"),
            (EditorField::Stop, "8"),
            (EditorField::TargetOffset(0), "4"),
            (EditorField::TargetQuantity(0), "1"),
        ];
        let refused = |change: (EditorField, &'static str)| {
            let mut values = base.to_vec();
            values.push(change);
            draft_template(
                "user-2a".to_string(),
                1,
                shape(DistanceUnit::Ticks, 1, false),
                texts(&values),
            )
            .expect_err("refused")
        };
        let not_a_number = refused((EditorField::Stop, "-8"));
        assert_eq!(
            not_a_number,
            EditorProblem::NotAWholeNumber(EditorField::Stop)
        );
        assert!(not_a_number.marks(EditorField::Stop));
        assert!(!not_a_number.marks(EditorField::Quantity));
        let total = refused((EditorField::Quantity, "2"));
        assert_eq!(
            total,
            EditorProblem::Refused(OrderTemplateError::Invalid(
                OrderTemplateInvalid::TargetTotal
            ))
        );
        assert!(total.marks(EditorField::Quantity));
        assert!(total.marks(EditorField::TargetQuantity(0)));
        assert!(!total.marks(EditorField::Name));
        let name = refused((EditorField::Name, "   "));
        assert!(name.marks(EditorField::Name));
        assert_eq!(
            name.message(DistanceUnit::Ticks),
            tr!(
                order_templates::INVALID_NAME,
                maximum = MAXIMUM_ORDER_TEMPLATE_NAME_CHARS
            )
        );
    }

    #[test]
    fn every_refusal_reads_as_its_own_text() {
        let texts = [
            OrderTemplateError::TooManyTemplates,
            OrderTemplateError::UnknownTemplate,
            OrderTemplateError::RevisionMustAdvance { current: 3 },
            OrderTemplateError::Owner("disk full".to_string()),
        ]
        .iter()
        .map(|error| order_template_error_text(error, DistanceUnit::Ticks))
        .collect::<Vec<_>>();
        assert_eq!(
            texts[0],
            "At most 64 order templates can be saved. Delete one first."
        );
        assert_eq!(texts[3], "The template could not be saved: disk full");
        let distinct = texts.iter().collect::<std::collections::BTreeSet<_>>();
        assert_eq!(distinct.len(), texts.len());
    }

    #[test]
    fn an_edited_template_opens_with_its_own_values() {
        let saved = template(0x2a, &[(4, 1), (12, 2)], true);
        let values = draft_values(Some(&saved));
        let built = draft_template(
            saved.template_id.clone(),
            saved.revision,
            shape(DistanceUnit::Ticks, saved.targets.len(), true),
            |field| {
                values
                    .iter()
                    .find(|(candidate, _)| *candidate == field)
                    .map_or_default(|(_, value)| value.clone())
            },
        );
        assert_eq!(built, Ok(saved));
        let fields = [
            EditorField::Name,
            EditorField::Quantity,
            EditorField::Stop,
            EditorField::TrailingActivation,
            EditorField::TrailingDistance,
        ]
        .into_iter()
        .chain((0..MAXIMUM_BRACKET_TARGETS).flat_map(|target| {
            [
                EditorField::TargetOffset(target),
                EditorField::TargetQuantity(target),
            ]
        }))
        .map(EditorField::index)
        .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(fields.len(), EDITOR_FIELD_COUNT);
        assert_eq!(fields.last(), Some(&(EDITOR_FIELD_COUNT - 1)));
    }
}
