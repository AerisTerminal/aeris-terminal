//! `Aeris`'s checkbox: [`CheckboxRow`], a box with its label. It is for an option that refines
//! another setting, such as whether a legend shows its values; a setting of its own uses a
//! [`super::switch::Switch`].

use std::rc::Rc;

use aeris_design_system::{AerisTheme, RadiusToken, ThemeColor};
use gpui::{
    App, ClickEvent, ElementId, IntoElement, MouseButton, ParentElement, RenderOnce, Role,
    SharedString, Styled, Toggled, Window, div, prelude::*, px,
};

use super::{
    icon::Icon,
    rem_scale::design_rems,
    theme::{gpui_color, platform_border_width},
};
use crate::desktop::assets::UiIcon;

type ChangeHandler = Rc<dyn Fn(bool, &ClickEvent, &mut Window, &mut App)>;

const CHECKBOX_GROUP: &str = "aeris-checkbox";

/// The box's colours for one state.
#[derive(Clone, Copy, Debug, PartialEq)]
struct CheckboxInk {
    fill: ThemeColor,
    border: ThemeColor,
    hover_fill: Option<ThemeColor>,
    hover_border: Option<ThemeColor>,
    tick: Option<ThemeColor>,
    label: ThemeColor,
}

fn checkbox_ink(theme: &AerisTheme, checked: bool, disabled: bool) -> CheckboxInk {
    let colors = theme.colors;
    match (checked, disabled) {
        (true, false) => CheckboxInk {
            fill: colors.accent,
            border: colors.accent,
            hover_fill: Some(colors.accent_hover),
            hover_border: Some(colors.accent_hover),
            tick: Some(colors.text_inverse),
            label: colors.text_default,
        },
        (true, true) => CheckboxInk {
            fill: colors.accent_disabled,
            border: colors.accent_disabled,
            hover_fill: None,
            hover_border: None,
            tick: Some(colors.accent_disabled_foreground),
            label: colors.text_tertiary,
        },
        (false, false) => CheckboxInk {
            fill: colors.surface_primary,
            border: colors.border_primary,
            hover_fill: Some(colors.hover_bg_subtle),
            hover_border: Some(colors.border_primary_hover),
            tick: None,
            label: colors.text_default,
        },
        (false, true) => CheckboxInk {
            fill: colors.disabled_bg,
            border: colors.border_secondary,
            hover_fill: None,
            hover_border: None,
            tick: None,
            label: colors.text_tertiary,
        },
    }
}

/// A checkbox and its label. The whole row toggles, by pointer or by Enter or Space when focused.
#[derive(IntoElement)]
pub(crate) struct CheckboxRow {
    id: ElementId,
    label: SharedString,
    checked: bool,
    disabled: bool,
    compact: bool,
    theme: AerisTheme,
    on_change: Option<ChangeHandler>,
}

impl CheckboxRow {
    pub(crate) fn new(
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        checked: bool,
        theme: &AerisTheme,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            checked,
            disabled: false,
            compact: false,
            theme: *theme,
            on_change: None,
        }
    }

    /// The dense size for a label inside a compact form field: a smaller box and
    /// secondary label text, with no minimum row height.
    pub(crate) fn compact(mut self) -> Self {
        self.compact = true;
        self
    }

    /// A checkbox that shows its value but cannot be changed.
    pub(crate) fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Runs with the new value. The change never reaches the surfaces underneath.
    pub(crate) fn on_change(
        mut self,
        handler: impl Fn(bool, &ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_change = Some(Rc::new(handler));
        self
    }
}

impl RenderOnce for CheckboxRow {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let ink = checkbox_ink(&self.theme, self.checked, self.disabled);
        let checked = self.checked;
        let disabled = self.disabled;
        let compact = self.compact;
        let (box_size, tick_size) = if compact { (12.0, 10.0) } else { (16.0, 12.0) };
        let label_color = if compact && !disabled {
            self.theme.colors.text_secondary
        } else {
            ink.label
        };
        let focus_ring = self.theme.colors.ring_primary;
        let focus_handle = window
            .use_keyed_state(self.id.clone(), cx, |_, cx| cx.focus_handle())
            .read(cx)
            .clone();
        let radius = px(f32::from(RadiusToken::Df.logical_pixels()));
        let check_box = div()
            .flex_none()
            .size(design_rems(box_size))
            .flex()
            .items_center()
            .justify_center()
            .rounded(radius)
            .border(platform_border_width(&self.theme))
            .border_color(gpui_color(ink.border))
            .bg(gpui_color(ink.fill))
            .when_some(ink.hover_fill, |check_box, hover_fill| {
                let hover_border = ink.hover_border;
                check_box.group_hover(CHECKBOX_GROUP, move |style| {
                    let style = style.bg(gpui_color(hover_fill));
                    match hover_border {
                        Some(border) => style.border_color(gpui_color(border)),
                        None => style,
                    }
                })
            })
            .children(ink.tick.map(|tick| {
                Icon::new(UiIcon::Tick.path())
                    .with_size(px(tick_size))
                    .color(gpui_color(tick))
            }));
        div()
            .id(self.id)
            .group(CHECKBOX_GROUP)
            .role(Role::CheckBox)
            .aria_toggled(if checked {
                Toggled::True
            } else {
                Toggled::False
            })
            .aria_label(self.label.clone())
            .when(!compact, |row| row.min_h(design_rems(30.0)))
            .flex()
            .items_center()
            .map(|row| if compact { row.gap_1p5() } else { row.gap_2() })
            .rounded(radius)
            .border(platform_border_width(&self.theme))
            .border_color(gpui::transparent_black())
            .focus_visible(move |style| style.border_color(gpui_color(focus_ring)))
            .map(|row| {
                if disabled {
                    row.cursor_not_allowed()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                } else {
                    row.cursor_pointer().track_focus(&focus_handle)
                }
            })
            .when_some(self.on_change.filter(|_| !disabled), |row, on_change| {
                row.on_click(move |event, window, cx| {
                    on_change(!checked, event, window, cx);
                    cx.stop_propagation();
                })
            })
            .child(check_box)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .map(|label| {
                        if compact {
                            label.text_xs()
                        } else {
                            label.text_sm()
                        }
                    })
                    .text_color(gpui_color(label_color))
                    .child(self.label),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checked_boxes_fill_with_primary_and_only_enabled_boxes_react_to_hover() {
        let theme = AerisTheme::dark();
        let colors = theme.colors;
        let checked = checkbox_ink(&theme, true, false);
        assert_eq!(checked.fill, colors.accent);
        assert_eq!(checked.tick, Some(colors.text_inverse));
        assert_eq!(checked.hover_fill, Some(colors.accent_hover));

        let unchecked = checkbox_ink(&theme, false, false);
        assert_eq!(unchecked.tick, None);
        assert_eq!(unchecked.hover_fill, Some(colors.hover_bg_subtle));
        assert_eq!(unchecked.hover_border, Some(colors.border_primary_hover));

        for checked in [true, false] {
            let disabled = checkbox_ink(&theme, checked, true);
            assert_eq!(disabled.hover_fill, None);
            assert_eq!(disabled.label, colors.text_tertiary);
        }
        assert_eq!(
            checkbox_ink(&theme, true, true).tick,
            Some(colors.accent_disabled_foreground)
        );
    }
}
