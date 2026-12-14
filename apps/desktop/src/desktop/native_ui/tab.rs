//! Shared tab components. [`TabList`] + [`Tab`] are the Theme System `.ui-tabs` / `.ui-tab`
//! underlined tabs for navigation and one-tap presets; [`TabList::track`] with [`Tab::track`] is
//! the `.ui-tabs-normal` / `.ui-tab-normal` pill-track switcher; [`TabList::sidebar`] with
//! [`Tab::sidebar`] is the vertical section navigation of settings panels. Callers add only
//! layout and spacing, never colors, borders or radii.

use aeris_design_system::{
    AerisTheme, RadiusToken, ThemeColor, TypographyRole, platform_font_family,
};
use gpui::{
    AnyElement, App, Bounds, Div, ElementId, InteractiveElement, Interactivity, IntoElement,
    Orientation, ParentElement, PathBuilder, Pixels, RenderOnce, SharedString, Stateful,
    StyleRefinement, Styled, Window, canvas, div, fill, point, prelude::*, px, size,
};
use gpui_base::Button as BaseButton;

use super::{
    platform_font_weight,
    rem_scale::design_rems,
    theme::{gpui_color, platform_border_width},
};

/// Theme System tab geometry: the list is `h-7 gap-4` over a `--border` baseline and each
/// tab is `h-7 text-xs` with a 2px underline that turns `--primary` while selected.
const TAB_LIST_HEIGHT: Pixels = px(28.0);
const TAB_GAP: Pixels = px(16.0);
const TAB_UNDERLINE_WIDTH: Pixels = px(2.0);
/// Compact tabs for dense panel headers: a shorter list with tighter spacing.
const COMPACT_TAB_LIST_HEIGHT: Pixels = px(22.0);
const COMPACT_TAB_GAP: Pixels = px(12.0);
/// Normal (track) tabs (`.ui-tabs-normal` / `.ui-tab-normal`): 2px inset track with 24px pill tabs.
const TRACK_PADDING: Pixels = px(2.0);
const TRACK_TAB_GAP: Pixels = px(2.0);
const TRACK_TAB_HEIGHT: Pixels = px(24.0);
const TRACK_TAB_PADDING_X: Pixels = px(10.0);
const TRACK_TAB_LINE_HEIGHT: Pixels = px(14.0);
/// Sidebar sections are spaced like the former segmented track inset.
const SIDEBAR_TAB_GAP: Pixels = px(2.0);
/// Sidebar sections are a comfortable 36 px click target that grows with a scaled panel.
const SIDEBAR_TAB_HEIGHT: f32 = 36.0;
/// Attached browser-style chrome tab geometry (sits flush to the bottom edge of the 42px title bar).
/// Active and inactive tabs share the exact same outer box, padding and border width so switching
/// tabs never shifts icons, text, percentage change or close buttons. Top corners stay tighter than
/// the sweeping concave bottom flares (`top = 10.5px`, `bottom flare = 14.5px`, `inactive hover = 8px`).
const CHROME_TAB_ACTIVE_HEIGHT: f32 = 39.0;
const CHROME_TAB_ACTIVE_PADDING_BOTTOM: f32 = 3.0;
const CHROME_TAB_INACTIVE_TOP_INSET: f32 = 2.0;
const CHROME_TAB_INACTIVE_BOTTOM_INSET: f32 = 5.0;
const CHROME_TAB_TOP_RADIUS: f32 = 10.5;
const CHROME_TAB_FLARE_RADIUS: f32 = 14.5;
const CHROME_TAB_INACTIVE_RADIUS: f32 = 8.0;
const CHROME_TAB_GROUP: &str = "aeris_chrome_tab";
/// Cubic Bezier handle length for a true quarter-circle arc: `4/3 * (sqrt(2) - 1)`.
const QUARTER_CIRCLE_KAPPA: f32 = 0.552_284_8;

const SEGMENT_GAP: f32 = 2.0;
const SEGMENT_FRAME_PADDING: f32 = 4.0;
const SEGMENT_HEIGHT: f32 = 20.0;

fn tab_radius() -> Pixels {
    px(f32::from(RadiusToken::Full.logical_pixels()))
}

fn sidebar_tab_radius() -> Pixels {
    px(f32::from(RadiusToken::Df.logical_pixels()))
}

/// The `.ui-tabs` list: [`Tab`]s side by side over a 1px `border` baseline.
#[derive(IntoElement)]
pub(crate) struct TabList {
    base: Stateful<Div>,
}

impl TabList {
    pub(crate) fn new(
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        theme: &AerisTheme,
    ) -> Self {
        Self {
            base: div()
                .id(id)
                .role(gpui::Role::TabList)
                .aria_label(label)
                .relative()
                .flex()
                .flex_none()
                .items_end()
                .h(TAB_LIST_HEIGHT)
                .gap(TAB_GAP)
                // Paint the baseline before tab children: GPUI draws a parent's own border
                // on top of its children, which would cover the selected tab's `--primary` rule.
                .child(
                    div()
                        .absolute()
                        .left_0()
                        .right_0()
                        .bottom_0()
                        .h(platform_border_width(theme))
                        .bg(gpui_color(theme.colors.border_primary)),
                ),
        }
    }

    /// The pill track: a `surface-primary` fill with its `border-primary` edge, `2px` padding
    /// and `2px` gap. Pair it with [`Tab::track`] tabs.
    pub(crate) fn track(
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        theme: &AerisTheme,
    ) -> Self {
        Self {
            base: div()
                .id(id)
                .role(gpui::Role::TabList)
                .aria_label(label)
                .flex()
                .flex_none()
                .items_center()
                .gap(TRACK_TAB_GAP)
                .p(TRACK_PADDING)
                .border(platform_border_width(theme))
                .border_color(gpui_color(theme.colors.border_primary))
                .rounded(tab_radius())
                .bg(gpui_color(theme.colors.surface_primary)),
        }
    }

    /// The Theme System segmented control (such as the bracket distance unit picker): a
    /// `--border-primary` frame with 4px padding and `--radius-df`, holding [`Tab::segment`]s.
    pub(crate) fn segmented(
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        theme: &AerisTheme,
    ) -> Self {
        Self {
            base: div()
                .id(id)
                .role(gpui::Role::TabList)
                .aria_label(label)
                .flex()
                .gap(px(SEGMENT_GAP))
                .p(px(SEGMENT_FRAME_PADDING))
                .border(platform_border_width(theme))
                .border_color(gpui_color(theme.colors.border_primary))
                .rounded(px(f32::from(RadiusToken::Df.logical_pixels()))),
        }
    }

    /// A vertical, trackless list of [`Tab::sidebar`] sections.
    pub(crate) fn sidebar(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self {
            base: div()
                .id(id)
                .role(gpui::Role::TabList)
                .aria_label(label)
                .aria_orientation(Orientation::Vertical)
                .flex()
                .flex_col()
                .gap(SIDEBAR_TAB_GAP),
        }
    }

    /// The short list for dense panel headers; pair it with [`Tab::compact`] tabs.
    pub(crate) fn compact(mut self) -> Self {
        self.base = self.base.h(COMPACT_TAB_LIST_HEIGHT).gap(COMPACT_TAB_GAP);
        self
    }
}

impl Styled for TabList {
    fn style(&mut self) -> &mut StyleRefinement {
        self.base.style()
    }
}

impl ParentElement for TabList {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.base.extend(elements);
    }
}

impl RenderOnce for TabList {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        self.base
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum TabSurface {
    /// Theme System `.ui-tab` inside a [`TabList`].
    Segmented,
    /// Theme System `.ui-tab-normal` pill inside a [`TabList::track`].
    Track,
    /// A workspace document tab that rests on window chrome instead of a track.
    Chrome {
        resting: ThemeColor,
        selected: ThemeColor,
    },
    /// A segment of a [`TabList::segmented`] control.
    Segment,
    /// A full-width section in a [`TabList::sidebar`].
    Sidebar,
}

/// Theme System tab colors for one selection state. Unselected tabs keep a transparent
/// underline so selecting one never shifts the layout; hover and press change the text only.
#[derive(Clone, Copy, Debug, PartialEq)]
struct SegmentedTabColors {
    fill: Option<ThemeColor>,
    border: Option<ThemeColor>,
    text: ThemeColor,
    hover_text: ThemeColor,
    active_text: ThemeColor,
}

fn segmented_tab_colors(theme: &AerisTheme, selected: bool) -> SegmentedTabColors {
    let colors = theme.colors;
    if selected {
        SegmentedTabColors {
            fill: None,
            border: Some(colors.primary),
            text: colors.text_primary,
            hover_text: colors.text_primary,
            active_text: colors.text_primary,
        }
    } else {
        SegmentedTabColors {
            fill: None,
            border: None,
            text: colors.text_secondary,
            hover_text: colors.text_primary,
            active_text: colors.text_primary,
        }
    }
}

/// Track tab colors (`CSS.md` Section 7): a selected tab matches the default button active state
/// (`active-bg` fill, `border-primary-hover` border, `text-primary` text); inactive tabs sit
/// transparent in `text-secondary` and turn `text-primary` with `hover-bg`/`active-bg` on hover/press.
fn track_tab_colors(theme: &AerisTheme, selected: bool) -> SegmentedTabColors {
    let colors = theme.colors;
    if selected {
        SegmentedTabColors {
            fill: Some(colors.active_bg),
            border: Some(colors.border_primary_hover),
            text: colors.text_primary,
            hover_text: colors.text_primary,
            active_text: colors.text_primary,
        }
    } else {
        SegmentedTabColors {
            fill: None,
            border: None,
            text: colors.text_secondary,
            hover_text: colors.text_primary,
            active_text: colors.text_primary,
        }
    }
}

/// Sidebar sections rest without a fill, take `hover-bg` on hover and stay on `active-bg` while
/// selected.
fn sidebar_tab_colors(theme: &AerisTheme, selected: bool) -> SegmentedTabColors {
    let colors = theme.colors;
    SegmentedTabColors {
        fill: selected.then_some(colors.active_bg),
        border: None,
        text: if selected {
            colors.text_primary
        } else {
            colors.text_secondary
        },
        hover_text: colors.text_primary,
        active_text: colors.text_primary,
    }
}

/// Shared `Aeris` tab. A tab owns its role, selected state, colors, focus treatment and the
/// canonical pill radius; callers own content and activation.
#[derive(IntoElement)]
pub(crate) struct Tab {
    base: BaseButton,
    style: StyleRefinement,
    theme: AerisTheme,
    selected: bool,
    compact: bool,
    surface: TabSurface,
    children: Vec<AnyElement>,
}

impl Tab {
    pub(crate) fn new(id: impl Into<ElementId>, theme: &AerisTheme) -> Self {
        Self {
            base: BaseButton::new(id),
            style: StyleRefinement::default(),
            theme: *theme,
            selected: false,
            compact: false,
            surface: TabSurface::Segmented,
            children: Vec::new(),
        }
    }

    /// A slim segmented tab for a [`TabList::compact`] track in a dense panel header.
    pub(crate) const fn compact(mut self) -> Self {
        self.compact = true;
        self
    }

    pub(crate) const fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    /// Renders a `.ui-tab-normal` pill tab inside a [`TabList::track`].
    pub(crate) const fn track(mut self) -> Self {
        self.surface = TabSurface::Track;
        self
    }

    /// Renders a segment of a [`TabList::segmented`] control: the selected segment is
    /// `--surface-control` with `--text-primary`, the others `--text-dim`, turning
    /// `--text-primary` on hover.
    pub(crate) const fn segment(mut self) -> Self {
        self.surface = TabSurface::Segment;
        self
    }

    /// Renders a section of a [`TabList::sidebar`] on `--surface`.
    pub(crate) const fn sidebar(mut self) -> Self {
        self.surface = TabSurface::Sidebar;
        self
    }

    /// Renders an attached workspace document tab on window chrome: unselected tabs rest flat on
    /// `resting` and the selected tab merges seamlessly into `selected` below with concave
    /// bottom flares. Callers own its width.
    pub(crate) const fn chrome(mut self, resting: ThemeColor, selected: ThemeColor) -> Self {
        self.surface = TabSurface::Chrome { resting, selected };
        self
    }
}

impl Styled for Tab {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

impl ParentElement for Tab {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements);
    }
}

impl InteractiveElement for Tab {
    fn interactivity(&mut self) -> &mut Interactivity {
        self.base.interactivity()
    }
}

impl gpui::StatefulInteractiveElement for Tab {}

impl RenderOnce for Tab {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let colors = self.theme.colors;
        let selected = self.selected;
        let tab = self
            .base
            .occlude()
            .role(gpui::Role::Tab)
            .aria_selected(selected)
            .font_family(platform_font_family())
            .font_weight(platform_font_weight(TypographyRole::Emphasis))
            .cursor_pointer();
        let border_width = platform_border_width(&self.theme);
        let mut tab = match self.surface {
            TabSurface::Segmented => {
                render_underlined_tab(tab, &self.theme, selected, self.compact)
            }
            TabSurface::Track => render_track_tab(tab, &self.theme, selected, border_width),
            TabSurface::Segment => render_segment_tab(tab, &self.theme, selected),
            TabSurface::Sidebar => {
                let state = sidebar_tab_colors(&self.theme, selected);
                // The base button centers its content; section labels read from the leading edge.
                tab.w_full()
                    .flex()
                    .items_center()
                    .justify_start()
                    .h(design_rems(SIDEBAR_TAB_HEIGHT))
                    .px_3()
                    .text_sm()
                    .border(border_width)
                    .border_color(gpui::transparent_black())
                    .when_some(state.fill, |tab, fill| tab.bg(gpui_color(fill)))
                    .text_color(gpui_color(state.text))
                    .when(!selected, |tab| {
                        tab.hover(move |tab| {
                            tab.bg(gpui_color(colors.hover_bg))
                                .text_color(gpui_color(state.hover_text))
                        })
                    })
                    .focus_visible(move |tab| tab.border_color(gpui_color(colors.ring_primary)))
            }
            TabSurface::Chrome {
                resting,
                selected: selected_fill,
            } => render_chrome_tab(
                tab,
                &self.theme,
                selected,
                resting,
                selected_fill,
                border_width,
            ),
        }
        .children(self.children);
        tab.style().refine(&self.style);
        // Radius is component-owned: callers can size and lay out a tab, but an underlined tab
        // stays square, a track tab is a 999px pill, a sidebar section `--radius-default`, and a
        // chrome tab uses attached top/hover radii rather than a full pill.
        match self.surface {
            TabSurface::Segmented => tab.rounded(px(0.0)),
            TabSurface::Track => tab.rounded(tab_radius()),
            TabSurface::Segment => tab.rounded(px(f32::from(RadiusToken::Df.logical_pixels()))),
            TabSurface::Sidebar => tab.rounded(sidebar_tab_radius()),
            TabSurface::Chrome { .. } if selected => tab
                .rounded_tl(px(CHROME_TAB_TOP_RADIUS))
                .rounded_tr(px(CHROME_TAB_TOP_RADIUS))
                .rounded_bl(px(0.0))
                .rounded_br(px(0.0)),
            TabSurface::Chrome { .. } => tab.rounded(px(CHROME_TAB_INACTIVE_RADIUS)),
        }
    }
}

fn render_underlined_tab(
    tab: BaseButton,
    theme: &AerisTheme,
    selected: bool,
    compact: bool,
) -> BaseButton {
    let colors = theme.colors;
    let state = segmented_tab_colors(theme, selected);
    let height = if compact {
        COMPACT_TAB_LIST_HEIGHT
    } else {
        TAB_LIST_HEIGHT
    };
    // The underline paints on top of the list's baseline child, covering it directly.
    tab.flex()
        .flex_none()
        .items_center()
        .justify_center()
        .h(height)
        .border_b(TAB_UNDERLINE_WIDTH)
        .text_xs()
        .whitespace_nowrap()
        .border_color(
            state
                .border
                .map_or_else(gpui::transparent_black, gpui_color),
        )
        .when_some(state.fill, |tab, fill| tab.bg(gpui_color(fill)))
        .text_color(gpui_color(state.text))
        .hover(move |tab| tab.text_color(gpui_color(state.hover_text)))
        .active(move |tab| tab.text_color(gpui_color(state.active_text)))
        .focus_visible(move |tab| tab.border_color(gpui_color(colors.ring_primary)))
}

fn render_segment_tab(tab: BaseButton, theme: &AerisTheme, selected: bool) -> BaseButton {
    let colors = theme.colors;
    tab.flex()
        .flex_grow(1.0)
        .items_center()
        .justify_center()
        .h(px(SEGMENT_HEIGHT))
        .px_2()
        .text_xs()
        .whitespace_nowrap()
        .text_color(gpui_color(if selected {
            colors.text_primary
        } else {
            colors.text_dim
        }))
        .when(selected, |tab| tab.bg(gpui_color(colors.surface_control)))
        .hover(move |tab| tab.text_color(gpui_color(colors.text_primary)))
        .focus_visible(move |tab| tab.border_color(gpui_color(colors.ring_primary)))
}

fn render_chrome_tab(
    tab: BaseButton,
    theme: &AerisTheme,
    selected: bool,
    resting: ThemeColor,
    selected_fill: ThemeColor,
    border_width: Pixels,
) -> BaseButton {
    let colors = theme.colors;
    // Active and inactive chrome tabs keep identical outer dimensions, padding and border width
    // so switching selection or focusing a tab never shifts its content horizontally or vertically.
    let tab = tab
        .relative()
        .h(px(CHROME_TAB_ACTIVE_HEIGHT))
        .pb(px(CHROME_TAB_ACTIVE_PADDING_BOTTOM))
        .border(border_width)
        .border_color(gpui::transparent_black())
        .bg(gpui::transparent_black())
        .focus_visible(move |tab| tab.border_color(gpui_color(colors.ring_primary)));
    if selected {
        tab.text_color(gpui_color(colors.text_primary))
            .child(attached_chrome_tab_backdrop(
                resting,
                selected_fill,
                colors.border_primary,
                border_width,
            ))
    } else {
        let hover_fill = if resting == colors.surface_secondary {
            colors.hover_bg_secondary
        } else {
            colors.hover_bg.over(resting)
        };
        tab.group(CHROME_TAB_GROUP)
            .text_color(gpui_color(colors.text_secondary))
            .hover(move |tab| tab.text_color(gpui_color(colors.text_primary)))
            .child(inactive_chrome_tab_hover_backdrop(hover_fill, border_width))
    }
}

/// Floating hover pill inside an inactive chrome tab, positioned above the title-bar hairline so
/// it never touches an adjacent active tab's concave flare and never shifts the tab's content box.
fn inactive_chrome_tab_hover_backdrop(
    hover_fill: ThemeColor,
    border_width: Pixels,
) -> impl IntoElement {
    div()
        .absolute()
        .left(-border_width)
        .right(-border_width)
        .top(px(CHROME_TAB_INACTIVE_TOP_INSET) - border_width)
        .bottom(px(CHROME_TAB_INACTIVE_BOTTOM_INSET) - border_width)
        .rounded(px(CHROME_TAB_INACTIVE_RADIUS))
        .group_hover(CHROME_TAB_GROUP, move |style| {
            style.bg(gpui_color(hover_fill))
        })
}

/// Paints the active attached chrome tab as one unified vector silhouette (rounded top corners,
/// straight vertical sides, and concave bottom flares) so the fill seamlessly merges into the
/// primary surface below and the border stroke flows continuously into the title bar hairline.
fn attached_chrome_tab_backdrop(
    resting_fill: ThemeColor,
    fill_color: ThemeColor,
    border_color: ThemeColor,
    border_width: Pixels,
) -> impl IntoElement {
    // Inset past the tab's 1px transparent border box so the backdrop aligns flush with the tab's
    // outer bounds (`y = 3..42`) and extends by `CHROME_TAB_FLARE_RADIUS` beyond its outer walls.
    let horizontal_bleed = px(CHROME_TAB_FLARE_RADIUS) + border_width;
    canvas(
        |_, _, _| {},
        move |bounds, (), window, _| {
            paint_attached_chrome_tab(
                window,
                bounds,
                resting_fill,
                fill_color,
                border_color,
                border_width,
            );
        },
    )
    .absolute()
    .left(-horizontal_bleed)
    .right(-horizontal_bleed)
    .top(-border_width)
    .bottom(-border_width)
}

fn paint_attached_chrome_tab(
    window: &mut Window,
    bounds: Bounds<Pixels>,
    resting_fill: ThemeColor,
    fill_color: ThemeColor,
    border_color: ThemeColor,
    border_width: Pixels,
) {
    let left = f32::from(bounds.left());
    let right = f32::from(bounds.right());
    let top = f32::from(bounds.top());
    let bottom = f32::from(bounds.bottom());
    let bw = f32::from(border_width);
    let half = bw * 0.5;
    let xl = left + CHROME_TAB_FLARE_RADIUS + half;
    let xr = right - CHROME_TAB_FLARE_RADIUS - half;
    let yt = top + half;
    let yb = bottom - half;
    let body_w = (xr - xl).max(0.0);
    let body_h = (yb - yt).max(0.0);
    if body_w <= 0.0 || body_h <= 0.0 {
        return;
    }
    let rb = CHROME_TAB_FLARE_RADIUS.min(body_h * 0.5);
    let rt = CHROME_TAB_TOP_RADIUS
        .min(body_w * 0.5)
        .min((body_h - rb).max(0.0));

    // Clear the title bar's flat bottom hairline across the tab and its flares before drawing
    // the concave skirt so the hairline never shows as a flat shelf under the curves or
    // double-blends with the vector stroke.
    let join_bleed = 0.5;
    let clear_left = xl - rb - join_bleed;
    let clear_right = xr + rb + join_bleed;
    window.paint_quad(fill(
        Bounds::new(
            point(px(clear_left), px(bottom - bw)),
            size(px((clear_right - clear_left).max(0.0)), border_width),
        ),
        gpui_color(resting_fill),
    ));

    let outline = ChromeTabOutline {
        left: xl,
        right: xr,
        top: yt,
        bottom: yb,
        top_radius: rt,
        flare_radius: rb,
    };
    let mut fill_path = PathBuilder::fill();
    fill_path.move_to(point(px(xl - rb), px(bottom)));
    fill_path.line_to(point(px(xl - rb), px(yb)));
    outline.trace(&mut fill_path);
    fill_path.line_to(point(px(xr + rb), px(bottom)));
    fill_path.close();
    if let Ok(path) = fill_path.build() {
        window.paint_path(path, gpui_color(fill_color));
    }

    let mut stroke_path = PathBuilder::stroke(border_width);
    stroke_path.move_to(point(px(clear_left), px(yb)));
    stroke_path.line_to(point(px(xl - rb), px(yb)));
    outline.trace(&mut stroke_path);
    stroke_path.line_to(point(px(clear_right), px(yb)));
    if let Ok(path) = stroke_path.build() {
        window.paint_path(path, gpui_color(border_color));
    }
}

struct ChromeTabOutline {
    left: f32,
    right: f32,
    top: f32,
    bottom: f32,
    top_radius: f32,
    flare_radius: f32,
}

impl ChromeTabOutline {
    fn trace(&self, path: &mut PathBuilder) {
        let Self {
            left: xl,
            right: xr,
            top: yt,
            bottom: yb,
            top_radius: rt,
            flare_radius: rb,
        } = *self;
        let kb = rb * QUARTER_CIRCLE_KAPPA;
        let kt = rt * QUARTER_CIRCLE_KAPPA;
        // Left concave bottom flare: horizontal tangent at (xl - rb, yb) -> vertical at (xl, yb - rb).
        path.cubic_bezier_to(
            point(px(xl), px(yb - rb)),
            point(px(xl - rb + kb), px(yb)),
            point(px(xl), px(yb - rb + kb)),
        );
        path.line_to(point(px(xl), px(yt + rt)));
        // Top-left convex corner.
        path.cubic_bezier_to(
            point(px(xl + rt), px(yt)),
            point(px(xl), px(yt + rt - kt)),
            point(px(xl + rt - kt), px(yt)),
        );
        path.line_to(point(px(xr - rt), px(yt)));
        // Top-right convex corner.
        path.cubic_bezier_to(
            point(px(xr), px(yt + rt)),
            point(px(xr - rt + kt), px(yt)),
            point(px(xr), px(yt + rt - kt)),
        );
        path.line_to(point(px(xr), px(yb - rb)));
        // Right concave bottom flare: vertical tangent at (xr, yb - rb) -> horizontal at (xr + rb, yb).
        path.cubic_bezier_to(
            point(px(xr + rb), px(yb)),
            point(px(xr), px(yb - rb + kb)),
            point(px(xr + rb - kb), px(yb)),
        );
    }
}

fn render_track_tab(
    tab: BaseButton,
    theme: &AerisTheme,
    selected: bool,
    border_width: Pixels,
) -> BaseButton {
    let colors = theme.colors;
    let state = track_tab_colors(theme, selected);
    tab.flex()
        .flex_none()
        .items_center()
        .justify_center()
        .h(TRACK_TAB_HEIGHT)
        .px(TRACK_TAB_PADDING_X)
        .border(border_width)
        .border_color(
            state
                .border
                .map_or_else(gpui::transparent_black, gpui_color),
        )
        .when_some(state.fill, |tab, fill| tab.bg(gpui_color(fill)))
        .text_xs()
        .line_height(TRACK_TAB_LINE_HEIGHT)
        .whitespace_nowrap()
        .text_color(gpui_color(state.text))
        .when(!selected, |tab| {
            tab.hover(move |tab| {
                tab.bg(gpui_color(colors.hover_bg))
                    .text_color(gpui_color(state.hover_text))
            })
            .active(move |tab| {
                tab.bg(gpui_color(colors.active_bg))
                    .text_color(gpui_color(state.active_text))
            })
        })
        .focus_visible(move |tab| tab.border_color(gpui_color(colors.ring_primary)))
}

#[cfg(test)]
mod tests {
    use aeris_design_system::AerisTheme;
    use gpui::{Styled, px};

    use super::{
        Tab, TabSurface, segmented_tab_colors, sidebar_tab_colors, sidebar_tab_radius, tab_radius,
        track_tab_colors,
    };

    #[test]
    fn track_tabs_match_default_button_active_state() {
        for theme in [AerisTheme::light(), AerisTheme::dark()] {
            let colors = theme.colors;
            let resting = track_tab_colors(&theme, false);
            assert_eq!(resting.fill, None);
            assert_eq!(resting.border, None);
            assert_eq!(resting.text, colors.text_secondary);
            assert_eq!(resting.hover_text, colors.text_primary);
            assert_eq!(resting.active_text, colors.text_primary);

            let selected = track_tab_colors(&theme, true);
            assert_eq!(selected.fill, Some(colors.active_bg));
            assert_eq!(selected.border, Some(colors.border_primary_hover));
            assert_eq!(selected.text, colors.text_primary);
        }
    }

    #[test]
    fn shared_tabs_use_the_platform_radius_tokens() {
        assert_eq!(tab_radius(), px(9999.0));
        assert_eq!(sidebar_tab_radius(), px(3.0));
    }

    #[test]
    fn segmented_tabs_follow_the_theme_system_ui_tab_contract() {
        for theme in [AerisTheme::light(), AerisTheme::dark()] {
            let colors = theme.colors;
            let resting = segmented_tab_colors(&theme, false);
            assert_eq!(resting.fill, None);
            assert_eq!(resting.border, None);
            assert_eq!(resting.text, colors.text_secondary);
            assert_eq!(resting.hover_text, colors.text_primary);
            assert_eq!(resting.active_text, colors.text_primary);

            let selected = segmented_tab_colors(&theme, true);
            assert_eq!(selected.fill, None);
            assert_eq!(selected.border, Some(colors.primary));
            assert_eq!(selected.text, colors.text_primary);
        }
        assert_eq!(super::TAB_UNDERLINE_WIDTH, px(2.0));
        let mut list = super::TabList::new("underline_tabs", "tabs", &AerisTheme::dark());
        assert_eq!(
            list.base.style().border_widths.bottom,
            None,
            "TabList baseline must paint behind tab children, not as an overpainting parent border"
        );
    }

    #[test]
    fn sidebar_sections_fill_only_while_selected() {
        for theme in [AerisTheme::light(), AerisTheme::dark()] {
            let colors = theme.colors;
            let resting = sidebar_tab_colors(&theme, false);
            assert_eq!(resting.fill, None);
            assert_eq!(resting.text, colors.text_secondary);
            let selected = sidebar_tab_colors(&theme, true);
            assert_eq!(selected.fill, Some(colors.active_bg));
            assert_eq!(selected.text, colors.text_primary);
        }
    }

    #[test]
    fn tabs_default_to_the_segmented_contract_and_opt_into_chrome() {
        let theme = AerisTheme::dark();
        assert_eq!(Tab::new("tab", &theme).surface, TabSurface::Segmented);
        let chrome = Tab::new("workspace", &theme)
            .chrome(theme.colors.surface_secondary, theme.colors.surface_primary);
        assert_eq!(
            chrome.surface,
            TabSurface::Chrome {
                resting: theme.colors.surface_secondary,
                selected: theme.colors.surface_primary,
            }
        );
    }

    #[test]
    fn attached_chrome_tab_radius_hierarchy_sweeps_wider_at_the_base() {
        const {
            assert!(super::CHROME_TAB_FLARE_RADIUS > super::CHROME_TAB_TOP_RADIUS);
            assert!(super::CHROME_TAB_TOP_RADIUS > super::CHROME_TAB_INACTIVE_RADIUS);
            assert!(
                super::CHROME_TAB_FLARE_RADIUS + super::CHROME_TAB_TOP_RADIUS
                    < super::CHROME_TAB_ACTIVE_HEIGHT
            );
        }
    }

    #[gpui::test]
    fn attached_chrome_tab_backdrop_extends_beyond_tab_walls_for_flares(
        cx: &mut gpui::TestAppContext,
    ) {
        use std::cell::RefCell;
        use std::rc::Rc;

        use gpui::{Context, Render, Window, canvas, div, prelude::*, px};

        struct Probe {
            bounds: Rc<RefCell<Option<gpui::Bounds<gpui::Pixels>>>>,
        }

        impl Render for Probe {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> impl IntoElement {
                let theme = AerisTheme::dark();
                let captured = Rc::clone(&self.bounds);
                let border_width = super::platform_border_width(&theme);
                let horizontal_bleed = px(super::CHROME_TAB_FLARE_RADIUS) + border_width;
                div().w(px(400.0)).h(px(42.0)).flex().items_end().child(
                    Tab::new("probe_tab", &theme)
                        .chrome(theme.colors.surface_secondary, theme.colors.surface_primary)
                        .selected(true)
                        .w(px(180.0))
                        .child(
                            canvas(
                                move |bounds, _, _| {
                                    *captured.borrow_mut() = Some(bounds);
                                },
                                |_, (), _, _| {},
                            )
                            .absolute()
                            .left(-horizontal_bleed)
                            .right(-horizontal_bleed)
                            .top(-border_width)
                            .bottom(-border_width),
                        ),
                )
            }
        }

        let captured = Rc::new(RefCell::new(None));
        let probe_bounds = Rc::clone(&captured);
        let (_view, cx) = cx.add_window_view(move |_, _| Probe {
            bounds: probe_bounds,
        });
        cx.refresh().expect("refresh should succeed");
        let bounds = captured.borrow().expect("backdrop canvas must paint");
        assert!(
            (f32::from(bounds.size.width) - (180.0 + 2.0 * super::CHROME_TAB_FLARE_RADIUS)).abs()
                < 0.5,
            "unexpected backdrop width: {:?}",
            bounds.size.width
        );
        assert!(
            (f32::from(bounds.size.height) - super::CHROME_TAB_ACTIVE_HEIGHT).abs() < 0.5,
            "unexpected backdrop height: {:?}",
            bounds.size.height
        );
        assert!(
            (f32::from(bounds.bottom()) - 42.0).abs() < 0.5,
            "backdrop must attach flush to bottom of 42px title bar: {:?}",
            bounds.bottom()
        );
    }

    #[gpui::test]
    fn selected_and_unselected_chrome_tabs_align_content_without_shift(
        cx: &mut gpui::TestAppContext,
    ) {
        use std::cell::RefCell;
        use std::rc::Rc;

        use gpui::{Bounds, Context, Pixels, Render, Window, canvas, div, prelude::*, px};

        struct Probe {
            active_content: Rc<RefCell<Option<Bounds<Pixels>>>>,
            inactive_content: Rc<RefCell<Option<Bounds<Pixels>>>>,
        }

        impl Render for Probe {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> impl IntoElement {
                let theme = AerisTheme::dark();
                let active_slot = Rc::clone(&self.active_content);
                let inactive_slot = Rc::clone(&self.inactive_content);
                let tab_probe =
                    |id: &'static str,
                     selected: bool,
                     slot: Rc<RefCell<Option<Bounds<Pixels>>>>| {
                        Tab::new(id, &theme)
                            .chrome(theme.colors.surface_secondary, theme.colors.surface_primary)
                            .selected(selected)
                            .w(px(180.0))
                            .flex()
                            .items_center()
                            .px_3()
                            .child(
                                div().flex_1().h(px(16.0)).relative().child(
                                    canvas(
                                        move |bounds, _, _| {
                                            *slot.borrow_mut() = Some(bounds);
                                        },
                                        |_, (), _, _| {},
                                    )
                                    .size_full(),
                                ),
                            )
                    };
                div()
                    .w(px(440.0))
                    .h(px(42.0))
                    .flex()
                    .items_end()
                    .gap(px(8.0))
                    .child(tab_probe("active_tab", true, active_slot))
                    .child(tab_probe("inactive_tab", false, inactive_slot))
            }
        }

        let active_content = Rc::new(RefCell::new(None));
        let inactive_content = Rc::new(RefCell::new(None));
        let active_capture = Rc::clone(&active_content);
        let inactive_capture = Rc::clone(&inactive_content);
        let (_view, cx) = cx.add_window_view(move |_, _| Probe {
            active_content: active_capture,
            inactive_content: inactive_capture,
        });
        cx.refresh().expect("refresh should succeed");
        let active = active_content.borrow().expect("active content bounds");
        let inactive = inactive_content.borrow().expect("inactive content bounds");
        assert_content_alignment(active, inactive);
    }

    fn assert_content_alignment(
        active: gpui::Bounds<gpui::Pixels>,
        inactive: gpui::Bounds<gpui::Pixels>,
    ) {
        assert!(
            (f32::from(active.origin.y) - f32::from(inactive.origin.y)).abs() < 0.01,
            "vertical shift between active ({:?}) and inactive ({:?})",
            active.origin.y,
            inactive.origin.y
        );
        assert!(
            (f32::from(active.size.width) - f32::from(inactive.size.width)).abs() < 0.01,
            "width shift between active ({:?}) and inactive ({:?})",
            active.size.width,
            inactive.size.width
        );
        let expected_x_delta = 180.0 + 8.0;
        let actual_x_delta = f32::from(inactive.origin.x) - f32::from(active.origin.x);
        assert!(
            (actual_x_delta - expected_x_delta).abs() < 0.01,
            "horizontal shift between active and inactive: expected delta {expected_x_delta}, got {actual_x_delta}"
        );
    }
}
