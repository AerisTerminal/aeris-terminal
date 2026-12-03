//! Chart colors projected from the platform theme. Every preset, Aeris included, pins the
//! chart's theme-following colors to its platform tokens, so the engine never knows presets
//! exist and the chart always matches the platform surfaces around it.

use super::export::chart_color;
use super::{ChartAppearanceSettings, chart_color_hex};
use aeris_charts_engine::{AppearanceColor, ChartTheme};
use aeris_charts_render::color::Color;
use aeris_design_system::{AerisTheme, ThemeColor, ThemeMode};

/// WCAG 2.1 relative-luminance crossover (`sqrt(1.05 * 0.05) - 0.05 ~= 0.179`)
/// where dark ink (`#000000`) and light ink (`#FFFFFF`) achieve equal contrast.
const LIGHT_CANVAS_LUMINANCE_THRESHOLD: f32 = 0.179;

/// Resolves the [`AerisTheme`] for elements painted directly on the chart canvas
/// (symbol and indicator legends, collapse toggle, on-chart trade bar, symbol mark,
/// exported legend text, and theme-following axis/grid/crosshair colors).
///
/// When the chart canvas background is customized (for example a white canvas inside
/// a Dark terminal), its effective RGBA composited over the platform surface picks
/// [`ThemeMode::Light`] or [`ThemeMode::Dark`] under the active platform preset so
/// on-canvas chrome keeps full legibility. When the background follows the theme,
/// the platform theme is returned unchanged.
pub(super) fn canvas_overlay_theme(
    platform: &AerisTheme,
    background: &AppearanceColor,
) -> AerisTheme {
    let AppearanceColor::Custom(css_color) = background else {
        return *platform;
    };
    let Some(parsed) = Color::parse_css(css_color) else {
        return *platform;
    };
    let alpha = f32::from(parsed.a()) / 255.0;
    let backdrop = platform.colors.surface;
    let composite = |fg: u8, bg: f32| (f32::from(fg) / 255.0) * alpha + bg * (1.0 - alpha);
    let r = composite(parsed.r(), backdrop.red());
    let g = composite(parsed.g(), backdrop.green());
    let b = composite(parsed.b(), backdrop.blue());
    let mode = if relative_luminance(r, g, b) > LIGHT_CANVAS_LUMINANCE_THRESHOLD {
        ThemeMode::Light
    } else {
        ThemeMode::Dark
    };
    AerisTheme::resolve(platform.preset, mode)
}

fn srgb_to_linear(channel: f32) -> f32 {
    let c = channel.clamp(0.0, 1.0);
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn relative_luminance(r: f32, g: f32, b: f32) -> f32 {
    0.2126 * srgb_to_linear(r) + 0.7152 * srgb_to_linear(g) + 0.0722 * srgb_to_linear(b)
}

/// The Aeris Charts theme for a platform color mode.
pub(super) const fn chart_theme(mode: ThemeMode) -> ChartTheme {
    match mode {
        ThemeMode::Light => ChartTheme::Light,
        ThemeMode::Dark => ChartTheme::Dark,
    }
}

/// `color` when pinned, else the color its theme role paints.
pub(super) fn effective_color(color: &AppearanceColor, theme_color: &str) -> String {
    match color {
        AppearanceColor::Theme => theme_color.to_owned(),
        AppearanceColor::Custom(color) => color.clone(),
    }
}

/// Durable axis colors. `Theme` follows the chart: the axis border paints the theme border
/// and the price-axis labels paint the chart text color.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ChartAxisAppearance {
    /// The price- and time-axis border lines, which pane separators also follow.
    pub border_color: AppearanceColor,
    /// The price-axis labels. Time-axis labels keep the chart text color.
    pub text_color: AppearanceColor,
    /// Whether the price- and time-axis border lines and their tick marks are painted.
    pub border_visible: bool,
}

impl Default for ChartAxisAppearance {
    fn default() -> Self {
        Self {
            border_color: AppearanceColor::Theme,
            text_color: AppearanceColor::Theme,
            border_visible: false,
        }
    }
}

/// The colors theme-following chart appearance fields paint under the chart's platform theme,
/// as CSS colors for settings swatches.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ChartThemeDefaults {
    pub background: String,
    pub text: String,
    pub grid: String,
    pub crosshair: String,
    pub bullish: String,
    pub bearish: String,
    pub axis_border: String,
}

/// Chart colors of a platform preset, derived from its tokens the way Aeris Charts derives
/// its own theme from the Aeris tokens.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct PresetPalette {
    defaults: ChartThemeDefaults,
    muted_text: String,
    separator_hover: String,
}

impl PresetPalette {
    pub(super) fn for_platform(theme: &AerisTheme) -> Self {
        let colors = theme.colors;
        let opaque = |color: ThemeColor| css(color.over(colors.surface));
        let border = opaque(colors.border);
        Self {
            defaults: ChartThemeDefaults {
                background: css(colors.surface),
                text: css(colors.text_default),
                grid: border.clone(),
                // Aeris Charts' crosshair is a translucent ink over the canvas.
                crosshair: css(colors.active_bg),
                bullish: css(colors.bullish),
                bearish: css(colors.bearish),
                axis_border: border,
            },
            muted_text: opaque(colors.text_secondary),
            separator_hover: opaque(colors.hover_bg),
        }
    }

    pub(super) const fn defaults(&self) -> &ChartThemeDefaults {
        &self.defaults
    }

    /// `appearance` with every theme-following canvas color and candle body pinned to this
    /// palette. Wicks and borders that follow their body keep following it.
    pub(super) fn pin(&self, appearance: &ChartAppearanceSettings) -> ChartAppearanceSettings {
        let pinned = |color: &AppearanceColor, theme_color: &str| {
            AppearanceColor::Custom(effective_color(color, theme_color))
        };
        let defaults = &self.defaults;
        ChartAppearanceSettings {
            background_color: pinned(&appearance.background_color, &defaults.background),
            text_color: pinned(&appearance.text_color, &defaults.text),
            grid_color: pinned(&appearance.grid_color, &defaults.grid),
            crosshair_color: pinned(&appearance.crosshair_color, &defaults.crosshair),
            up_color: pinned(&appearance.up_color, &defaults.bullish),
            down_color: pinned(&appearance.down_color, &defaults.bearish),
            ..appearance.clone()
        }
    }

    /// The theme-owned layout colors the typed appearance does not carry.
    pub(super) fn layout_patch(&self) -> serde_json::Value {
        serde_json::json!({
            "mutedTextColor": self.muted_text,
            "bullishColor": self.defaults.bullish,
            "bearishColor": self.defaults.bearish,
            "panes": {
                "separatorColor": self.defaults.axis_border,
                "separatorHoverColor": self.separator_hover,
            },
        })
    }
}

fn css(color: ThemeColor) -> String {
    chart_color_hex(chart_color(color))
}

#[cfg(test)]
mod tests {
    use super::*;
    use aeris_design_system::ThemePreset;

    #[test]
    fn the_aeris_preset_paints_its_own_platform_tokens() {
        let theme = AerisTheme::dark();
        let palette = PresetPalette::for_platform(&theme);
        let defaults = palette.defaults();
        assert_eq!(defaults.background, css(theme.colors.surface));
        assert_eq!(defaults.background, "#000000");
        assert_eq!(defaults.bullish.to_ascii_lowercase(), "#0b9981");
        assert_eq!(defaults.bearish.to_ascii_lowercase(), "#f23645");
        assert_eq!(defaults.axis_border, defaults.grid);
    }

    #[test]
    fn a_preset_pins_only_theme_following_colors_to_its_tokens() {
        let theme = AerisTheme::resolve(ThemePreset::Normal, ThemeMode::Dark);
        let palette = PresetPalette::for_platform(&theme);
        assert_eq!(palette.defaults().background, css(theme.colors.surface));
        assert_eq!(palette.defaults().bullish, css(theme.colors.bullish));
        let custom = AppearanceColor::Custom("#123456".into());
        let appearance = ChartAppearanceSettings {
            grid_color: custom.clone(),
            ..ChartAppearanceSettings::default()
        };
        let pinned = palette.pin(&appearance);
        assert_eq!(pinned.grid_color, custom);
        assert_eq!(
            pinned.background_color,
            AppearanceColor::Custom(palette.defaults().background.clone())
        );
        assert_eq!(
            pinned.down_color,
            AppearanceColor::Custom(palette.defaults().bearish.clone())
        );
        assert_eq!(pinned.wick_up_color, AppearanceColor::Theme);
    }

    #[test]
    fn canvas_overlay_theme_adapts_to_custom_background_rgba_luminance() {
        let dark = AerisTheme::dark();
        let light = AerisTheme::light();
        let normal_dark = AerisTheme::resolve(ThemePreset::Normal, ThemeMode::Dark);

        assert_eq!(
            canvas_overlay_theme(&dark, &AppearanceColor::Theme),
            dark,
            "theme-following canvas keeps the platform theme unchanged"
        );
        assert_eq!(
            canvas_overlay_theme(&dark, &AppearanceColor::Custom("#FFFFFF".into())),
            light,
            "white canvas inside a dark platform switches on-canvas overlays to light mode"
        );
        assert_eq!(
            canvas_overlay_theme(&normal_dark, &AppearanceColor::Custom("#F8FAFC".into())),
            AerisTheme::resolve(ThemePreset::Normal, ThemeMode::Light),
            "light custom canvas preserves the active platform preset"
        );
        assert_eq!(
            canvas_overlay_theme(&light, &AppearanceColor::Custom("#0B1220".into())),
            dark,
            "dark custom canvas inside a light platform switches on-canvas overlays to dark mode"
        );
        // Translucent RGBA composites over the platform surface before luminance check.
        assert_eq!(
            canvas_overlay_theme(
                &dark,
                &AppearanceColor::Custom("rgba(255, 255, 255, 0.2)".into())
            )
            .mode,
            ThemeMode::Dark
        );
        assert_eq!(
            canvas_overlay_theme(
                &dark,
                &AppearanceColor::Custom("rgba(255, 255, 255, 0.85)".into())
            )
            .mode,
            ThemeMode::Light
        );
    }
}
