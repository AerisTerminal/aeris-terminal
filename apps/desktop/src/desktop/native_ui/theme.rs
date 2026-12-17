use aeris_design_system::{
    AerisTheme, RadiusToken, ThemeColor, ThemeMode, TypographyRole, platform_font_family,
    platform_typography,
};
use gpui::{Div, FontWeight, Hsla, Pixels, Styled, div, px};
use gpui_base::{Theme, ThemeAppearance};

/// Text-field tokens (`platform-CSS.md` base rules): a `border-secondary` field on
/// `surface-secondary` in every theme, placed on `surface` panels and dialogs,
/// strengthening its border to `border-secondary-hover` on hover (Rule 4), the shared 1px
/// `ring-primary` focus outline, and a `danger` border with a 3px `danger-ring` halo while invalid.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct InputAppearance {
    pub(crate) fill: ThemeColor,
    pub(crate) border: ThemeColor,
    pub(crate) hover_border: ThemeColor,
    pub(crate) focus_ring: ThemeColor,
    pub(crate) invalid_border: ThemeColor,
    pub(crate) invalid_ring: ThemeColor,
}

pub(crate) fn input_appearance(theme: &AerisTheme) -> InputAppearance {
    let colors = &theme.colors;
    InputAppearance {
        fill: field_surface(theme),
        border: field_border(theme),
        hover_border: colors.border_secondary_hover,
        focus_ring: colors.ring_primary,
        invalid_border: colors.danger,
        invalid_ring: colors.danger_ring,
    }
}

/// The Theme Studio field fill: `surface-secondary` in both light and dark modes so inputs and
/// setting rows sit cleanly on `surface` panels and form dialogs.
pub(crate) const fn field_surface(theme: &AerisTheme) -> ThemeColor {
    theme.colors.surface_secondary
}

/// The field edge: `border-secondary` in both modes, the border that pairs with the field's
/// `surface-secondary` fill.
pub(crate) const fn field_border(theme: &AerisTheme) -> ThemeColor {
    theme.colors.border_secondary
}

/// Text selection: `primary` at 30% opacity, the platform `::selection` rule (`CSS.md`).
pub(crate) fn selection_color(theme: &AerisTheme) -> Hsla {
    let mut selection = gpui_color(theme.colors.primary);
    selection.a *= 0.30;
    selection
}

/// Sides of a docked panel. The sides facing gaps determine which corners are rounded.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct PanelEdges(u8);

impl PanelEdges {
    pub(crate) const TOP: Self = Self(1);
    pub(crate) const RIGHT: Self = Self(1 << 1);
    pub(crate) const BOTTOM: Self = Self(1 << 2);
    pub(crate) const LEFT: Self = Self(1 << 3);
    /// All four sides.
    pub(crate) const INNER: Self =
        Self(Self::TOP.0 | Self::RIGHT.0 | Self::BOTTOM.0 | Self::LEFT.0);

    /// These edges with `side` facing a gap or not.
    pub(crate) const fn with(self, side: Self, gap: bool) -> Self {
        if gap {
            Self(self.0 | side.0)
        } else {
            Self(self.0 & !side.0)
        }
    }

    pub(crate) const fn has(self, side: Self) -> bool {
        self.0 & side.0 == side.0
    }

    /// Top-left, top-right, bottom-right and bottom-left: a corner is rounded only between
    /// two gap sides.
    const fn rounded_corners(self) -> [bool; 4] {
        [
            self.has(Self(Self::TOP.0 | Self::LEFT.0)),
            self.has(Self(Self::TOP.0 | Self::RIGHT.0)),
            self.has(Self(Self::BOTTOM.0 | Self::RIGHT.0)),
            self.has(Self(Self::BOTTOM.0 | Self::LEFT.0)),
        ]
    }
}

/// Rounds the corners of a docked workspace panel that face gaps to `--radius-small`; add it
/// as the panel's last painted child. GPUI clips children to rectangles only, so a chart
/// canvas or a filled row would still paint square corners. This ring paints
/// `page-background` over each rounded corner outside the radius: the shader draws a
/// border's inner corner with the outer radius minus the border width, so a ring one radius
/// wide sits exactly on the panel's rounded edge, and at a square corner (outer radius 0) it
/// stays outside the panel. It reaches one radius past the panel, never beyond the gap.
pub(crate) fn panel_corners(theme: &AerisTheme, edges: PanelEdges) -> Option<Div> {
    let radius = f32::from(RadiusToken::Sm.logical_pixels());
    let [top_left, top_right, bottom_right, bottom_left] = edges
        .rounded_corners()
        .map(|rounded| px(if rounded { radius * 2.0 } else { 0.0 }));
    edges.rounded_corners().contains(&true).then(|| {
        div()
            .absolute()
            .top(px(-radius))
            .left(px(-radius))
            .right(px(-radius))
            .bottom(px(-radius))
            .rounded_tl(top_left)
            .rounded_tr(top_right)
            .rounded_br(bottom_right)
            .rounded_bl(bottom_left)
            .border(px(radius))
            .border_color(gpui_color(theme.colors.page_background))
    })
}

/// Paint only the requested sides inside the panel without changing layout.
pub(crate) fn panel_border(theme: &AerisTheme, sides: PanelEdges) -> Div {
    panel_outline(theme, sides, sides)
}

/// Outline every side, rounding only the corners between panel gaps.
pub(crate) fn full_panel_border(theme: &AerisTheme, edges: PanelEdges) -> Div {
    panel_outline(theme, PanelEdges::INNER, edges)
}

fn panel_outline(theme: &AerisTheme, sides: PanelEdges, gaps: PanelEdges) -> Div {
    let width = platform_border_width(theme);
    let edge = |side| if sides.has(side) { width } else { px(0.0) };
    let radius = f32::from(RadiusToken::Sm.logical_pixels());
    let [top_left, top_right, bottom_right, bottom_left] = gaps
        .rounded_corners()
        .map(|rounded| px(if rounded { radius } else { 0.0 }));
    div()
        .absolute()
        .inset_0()
        .border_t(edge(PanelEdges::TOP))
        .border_r(edge(PanelEdges::RIGHT))
        .border_b(edge(PanelEdges::BOTTOM))
        .border_l(edge(PanelEdges::LEFT))
        .border_color(gpui_color(theme.colors.border_primary))
        .rounded_tl(top_left)
        .rounded_tr(top_right)
        .rounded_br(bottom_right)
        .rounded_bl(bottom_left)
}

pub(crate) fn gpui_color(color: ThemeColor) -> Hsla {
    let (h, s, l, a) = color.hsla_components();
    Hsla { h, s, l, a }
}

pub(crate) fn platform_border_width(theme: &AerisTheme) -> Pixels {
    px(theme.dimensions.border_width)
}

/// The tokens of the floating layers (dropdowns, context menus, flyouts, select menus,
/// popovers, toasts and hints) and of the rows and ghost controls inside them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PopoverColors {
    pub(crate) fill: ThemeColor,
    pub(crate) border: ThemeColor,
    pub(crate) hover: ThemeColor,
    pub(crate) active: ThemeColor,
}

/// The light theme's floating layers sit on `surface-primary` with a `border-primary` edge,
/// keeping `surface-secondary` for secondary buttons and inputs; the dark theme's sit on
/// `surface-secondary` with a `border-secondary` edge.
pub(crate) const fn popover_colors(theme: &AerisTheme) -> PopoverColors {
    let colors = &theme.colors;
    match theme.mode {
        ThemeMode::Light => PopoverColors {
            fill: colors.surface_primary,
            border: colors.border_primary,
            hover: colors.hover_bg,
            active: colors.active_bg,
        },
        ThemeMode::Dark => PopoverColors {
            fill: colors.surface_secondary,
            border: colors.border_secondary,
            hover: colors.hover_bg_secondary,
            active: colors.active_bg_secondary,
        },
    }
}

/// Floating-layer chrome: the [`popover_colors`] fill with a 1px edge of its paired border.
pub(crate) fn popover_surface<E: Styled>(element: E, theme: &AerisTheme, radius: Pixels) -> E {
    let popover = popover_colors(theme);
    element
        .rounded(radius)
        .border(platform_border_width(theme))
        .border_color(gpui_color(popover.border))
        .bg(gpui_color(popover.fill))
}

/// Modal dialogs, the Accounts panel, and the searchable Symbol/Indicator menus: the Theme System
/// primary `surface` fill with a 1px `border` edge, in every theme.
pub(crate) fn primary_overlay_surface<E: Styled>(
    element: E,
    theme: &AerisTheme,
    radius: Pixels,
) -> E {
    let colors = &theme.colors;
    element
        .rounded(radius)
        .border(platform_border_width(theme))
        .border_color(gpui_color(colors.border_primary))
        .bg(gpui_color(colors.surface_primary))
}

/// Projects `Aeris`'s semantic design contract into the unstyled Base
/// foundation. Base behavior modules can then resolve unset semantics without
/// introducing a second palette or typography source.
pub(crate) fn base_theme(theme: &AerisTheme) -> Theme {
    let colors = theme.colors;
    let mut base = Theme {
        appearance: match theme.mode {
            ThemeMode::Light => ThemeAppearance::Light,
            ThemeMode::Dark => ThemeAppearance::Dark,
        },
        ..Theme::default()
    };
    let selection = selection_color(theme);
    base.tokens.colors.background = gpui_color(colors.surface_primary);
    base.tokens.colors.foreground = gpui_color(colors.text_primary);
    base.tokens.colors.surface = gpui_color(colors.surface_primary);
    base.tokens.colors.surface_foreground = gpui_color(colors.text_primary);
    base.tokens.colors.primary = gpui_color(colors.primary);
    base.tokens.colors.primary_foreground = gpui_color(colors.text_inverse);
    base.tokens.colors.secondary = gpui_color(colors.surface_secondary);
    base.tokens.colors.secondary_foreground = gpui_color(colors.text_primary);
    base.tokens.colors.muted = gpui_color(colors.surface_secondary);
    base.tokens.colors.muted_foreground = gpui_color(colors.text_secondary);
    base.tokens.colors.accent = gpui_color(colors.primary);
    base.tokens.colors.accent_foreground = gpui_color(colors.text_inverse);
    base.tokens.colors.destructive = gpui_color(colors.danger);
    base.tokens.colors.destructive_foreground = gpui_color(colors.danger_foreground);
    base.tokens.colors.border = gpui_color(colors.border_primary);
    base.tokens.colors.input = gpui_color(colors.border_secondary);
    base.tokens.colors.ring = gpui_color(colors.ring_primary);
    base.tokens.colors.selection = selection;
    base.tokens.radius.none = px(0.0);
    base.tokens.radius.sm = px(f32::from(RadiusToken::Sm.logical_pixels()));
    base.tokens.radius.md = px(f32::from(RadiusToken::Df.logical_pixels()));
    base.tokens.radius.lg = px(f32::from(RadiusToken::Lg.logical_pixels()));
    base.tokens.radius.xl = px(f32::from(RadiusToken::Xl.logical_pixels()));
    base.tokens.radius.full = px(f32::from(RadiusToken::Full.logical_pixels()));
    base.tokens.typography.sans = platform_font_family().into();
    let normal_weight = FontWeight(f32::from(
        platform_typography().weight(TypographyRole::Normal),
    ));
    for text_style in [
        &mut base.tokens.typography.xs,
        &mut base.tokens.typography.sm,
        &mut base.tokens.typography.md,
        &mut base.tokens.typography.lg,
        &mut base.tokens.typography.xl,
    ] {
        text_style.weight = normal_weight;
    }
    base
}

#[cfg(test)]
mod tests {
    use aeris_design_system::AerisTheme;

    use gpui::Styled;

    use super::{
        PanelEdges, base_theme, gpui_color, input_appearance, panel_border, popover_surface,
    };

    #[test]
    fn panel_border_keeps_one_token_width_inside_the_panel() {
        for theme in [AerisTheme::light(), AerisTheme::dark()] {
            let width = gpui::px(theme.dimensions.border_width);
            let zero = gpui::px(0.0);
            for (edges, expected) in [
                (PanelEdges::TOP, [width, zero, zero, zero]),
                (PanelEdges::RIGHT, [zero, width, zero, zero]),
                (PanelEdges::BOTTOM, [zero, zero, width, zero]),
                (PanelEdges::LEFT, [zero, zero, zero, width]),
                (
                    PanelEdges::RIGHT.with(PanelEdges::TOP, true),
                    [width, width, zero, zero],
                ),
                (
                    PanelEdges::LEFT.with(PanelEdges::TOP, true),
                    [width, zero, zero, width],
                ),
                (
                    PanelEdges::INNER.with(PanelEdges::LEFT, false),
                    [width, width, width, zero],
                ),
                (
                    PanelEdges::INNER.with(PanelEdges::RIGHT, false),
                    [width, zero, width, width],
                ),
                (PanelEdges::INNER, [width; 4]),
            ] {
                let mut border = panel_border(&theme, edges);
                let style = border.style();
                assert_eq!(
                    style.border_color,
                    Some(gpui_color(theme.colors.border_primary))
                );
                assert_eq!(style.inset.top, Some(zero.into()));
                let widths = &style.border_widths;
                assert_eq!(
                    [widths.top, widths.right, widths.bottom, widths.left],
                    expected.map(|value| Some(value.into()))
                );
            }
        }
    }

    #[test]
    fn only_panel_corners_between_two_gaps_are_rounded() {
        assert_eq!(PanelEdges::INNER.rounded_corners(), [true; 4]);
        assert_eq!(PanelEdges::default().rounded_corners(), [false; 4]);
        // A panel against the window's left edge, like the drawing toolbar.
        let left_edge = PanelEdges::INNER.with(PanelEdges::LEFT, false);
        assert_eq!(left_edge.rounded_corners(), [false, true, true, false]);
        assert!(!left_edge.has(PanelEdges::LEFT) && left_edge.has(PanelEdges::RIGHT));
    }

    #[test]
    fn panel_corner_ring_stays_inside_the_gap_between_panels() {
        assert!(
            f32::from(aeris_design_system::RadiusToken::Sm.logical_pixels())
                <= super::super::super::PANEL_GAP
        );
    }

    #[test]
    fn floating_layers_sit_on_primary_in_light_and_secondary_in_dark() {
        let light = AerisTheme::light();
        let dark = AerisTheme::dark();
        for (theme, fill, border) in [
            (
                light,
                light.colors.surface_primary,
                light.colors.border_primary,
            ),
            (
                dark,
                dark.colors.surface_secondary,
                dark.colors.border_secondary,
            ),
        ] {
            let mut layer = popover_surface(gpui::div(), &theme, gpui::px(6.0));
            let style = layer.style();
            assert_eq!(style.background, Some(gpui_color(fill).into()));
            assert_eq!(style.border_color, Some(gpui_color(border)));
            assert_eq!(style.box_shadow, None);
            assert_eq!(
                style.border_widths.top,
                Some(gpui::px(theme.dimensions.border_width).into())
            );
        }
    }

    #[test]
    fn input_appearance_follows_platform_aliases_in_both_modes() {
        for theme in [AerisTheme::light(), AerisTheme::dark()] {
            let field = input_appearance(&theme);
            assert_eq!(field.fill, theme.colors.surface_secondary);
            assert_eq!(field.border, theme.colors.border_secondary);
            assert_eq!(field.hover_border, theme.colors.border_secondary_hover);
            assert_eq!(field.focus_ring, theme.colors.ring_primary);
            assert_eq!(field.invalid_border, theme.colors.danger);
            assert_eq!(field.invalid_ring, theme.colors.danger_ring);
        }
    }

    #[test]
    fn base_semantics_are_projected_from_aeris_tokens() {
        for theme in [AerisTheme::light(), AerisTheme::dark()] {
            let base = base_theme(&theme);
            assert_eq!(
                base.tokens.colors.foreground,
                gpui_color(theme.colors.text_primary)
            );
            assert_eq!(base.tokens.colors.accent, gpui_color(theme.colors.primary));
            assert_eq!(
                base.tokens.colors.ring,
                gpui_color(theme.colors.ring_primary)
            );
            assert_eq!(
                base.tokens.radius.md,
                gpui::px(f32::from(
                    aeris_design_system::RadiusToken::Df.logical_pixels()
                ))
            );
            assert_eq!(
                base.tokens.typography.sans.as_ref(),
                aeris_design_system::platform_font_family()
            );
        }
    }
}
