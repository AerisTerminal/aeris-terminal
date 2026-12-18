//! Typed native mapping of the `Aeris` `platform.css` contract.
//!
//! Token source expressions and resolved sRGB values share one registry. The
//! checked CSS manifest uses generated custom-property names, while painting
//! code consumes typed values without string lookup.

#[macro_use]
mod color_registry;
#[cfg(test)]
mod token_compiler;

include!(concat!(env!("OUT_DIR"), "/platform_tokens.rs"));

/// Canonical portable stylesheet shared with the native presentation layer.
pub const PLATFORM_CSS: &str = include_str!("../platform.css");

/// One bundled static face of the platform family at a single weight.
#[derive(Clone, Copy)]
pub struct PlatformFontFace {
    pub weight: u16,
    pub bytes: &'static [u8],
}

/// The bundled Inter faces referenced by `platform.css` (`--font-sans`), one static file
/// per platform weight (Regular 400 and Medium 500 per `CSS.md`). Static faces are bundled
/// instead of Inter's variable font because DirectWrite selects a variable font's named instance
/// by weight and renders the platform weights too light.
pub static PLATFORM_FONT_FACES: [PlatformFontFace; 2] = [
    PlatformFontFace {
        weight: 400,
        bytes: include_bytes!("../assets/fonts/inter_regular.ttf"),
    },
    PlatformFontFace {
        weight: 500,
        bytes: include_bytes!("../assets/fonts/inter_medium.ttf"),
    },
];

/// The bundled variable Manrope face referenced by `platform.css` (`--font-numeric`) for
/// prices, quantities and other numeric readouts. Its weight axis covers 200 through 800.
pub static NUMERIC_FONT_BYTES: &[u8] = include_bytes!("../assets/fonts/manrope_variable.ttf");

/// Bundled Aeris brand face. It is intentionally separate from the platform
/// typography so only explicit brand lockups opt into it.
pub static BRAND_FONT_BYTES: &[u8] =
    include_bytes!("../assets/fonts/faculty-glyphic/FacultyGlyphic-Regular.ttf");

/// The display face used for the Aeris wordmark in native chrome.
pub const BRAND_FONT_FAMILY: &str = "Faculty Glyphic";

/// Semantic roles in the canonical platform typography hierarchy (strictly 2 weights: 400 and 500).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TypographyRole {
    /// Regular (400): body text, descriptions, table cells, inputs, numeric values, menu labels.
    Normal,
    /// Medium (500): headings, titles, form labels, buttons, tabs, badges, emphasis.
    Emphasis,
}

/// Typed native projection of the typography values owned by `platform.css`.
///
/// GPUI does not consume CSS, so native views ask this projection for the same
/// family, semantic weights, and OpenType feature tag instead of duplicating
/// those decisions in presentation code.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PlatformTypography {
    stack: &'static str,
    family: &'static str,
    numeric_stack: &'static str,
    numeric_family: &'static str,
    normal_weight: u16,
    emphasis_weight: u16,
    tabular_numerals_feature: &'static str,
}

impl PlatformTypography {
    #[must_use]
    pub const fn stack(self) -> &'static str {
        self.stack
    }

    #[must_use]
    pub const fn family(self) -> &'static str {
        self.family
    }

    #[must_use]
    pub const fn numeric_stack(self) -> &'static str {
        self.numeric_stack
    }

    #[must_use]
    pub const fn numeric_family(self) -> &'static str {
        self.numeric_family
    }

    #[must_use]
    pub const fn weight(self, role: TypographyRole) -> u16 {
        match role {
            TypographyRole::Normal => self.normal_weight,
            TypographyRole::Emphasis => self.emphasis_weight,
        }
    }

    #[must_use]
    pub const fn tabular_numerals_feature(self) -> &'static str {
        self.tabular_numerals_feature
    }
}

/// Returns the canonical typography contract projected from `platform.css`.
#[must_use]
pub fn platform_typography() -> PlatformTypography {
    PlatformTypography {
        stack: FONT_STACK,
        family: FONT_FAMILY,
        numeric_stack: NUMERIC_FONT_STACK,
        numeric_family: NUMERIC_FONT_FAMILY,
        normal_weight: FONT_WEIGHT_NORMAL,
        emphasis_weight: FONT_WEIGHT_EMPHASIS,
        tabular_numerals_feature: TABULAR_FEATURE,
    }
}

/// Returns the `--font-sans` value from `platform.css`.
///
/// Native GPUI does not interpret CSS directly, so native consumers resolve
/// the same canonical declaration here instead of duplicating a font name.
#[must_use]
pub fn platform_font_stack() -> &'static str {
    platform_typography().stack()
}

/// Returns the primary family from the canonical `--font-sans` CSS value.
#[must_use]
pub fn platform_font_family() -> &'static str {
    platform_typography().family()
}

/// Returns the `--font-numeric` value from `platform.css`.
#[must_use]
pub fn platform_numeric_font_stack() -> &'static str {
    platform_typography().numeric_stack()
}

/// Returns the primary family from the canonical `--font-numeric` CSS value.
#[must_use]
pub fn platform_numeric_font_family() -> &'static str {
    platform_typography().numeric_family()
}

/// Returns the dedicated Aeris brand font family.
#[must_use]
pub const fn brand_font_family() -> &'static str {
    BRAND_FONT_FAMILY
}

/// A calendar date in the platform format, `DD-MM-YY`: day first, two-digit year.
#[must_use]
pub fn platform_date_label(year: i32, month: u32, day: u32) -> String {
    format!("{day:02}-{month:02}-{:02}", year.rem_euclid(100))
}

/// The application-wide color mode.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ThemeMode {
    Light,
    Dark,
}

impl ThemeMode {
    /// Returns the opposite application color mode.
    #[must_use]
    pub const fn toggled(self) -> Self {
        match self {
            Self::Light => Self::Dark,
            Self::Dark => Self::Light,
        }
    }

    /// Returns the stable label used by settings and accessibility text.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }

    /// Parses a color mode from its stable label.
    #[must_use]
    pub fn from_label(value: &str) -> Option<Self> {
        match value.trim() {
            "light" => Some(Self::Light),
            "dark" => Some(Self::Dark),
            _ => None,
        }
    }
}

/// A resolved sRGB color with an independent alpha channel.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ThemeColor {
    red: f32,
    green: f32,
    blue: f32,
    alpha: f32,
}

impl ThemeColor {
    /// Fully transparent: the fill a button state empties to.
    pub const TRANSPARENT: Self = Self::from_rgba8(0, 0, 0, 0);

    /// Resolves an eight-bit sRGB color.
    #[must_use]
    pub const fn from_rgb8(red: u8, green: u8, blue: u8) -> Self {
        Self::from_rgba8(red, green, blue, 255)
    }

    /// Resolves an eight-bit sRGB color with an eight-bit alpha channel.
    #[must_use]
    pub const fn from_rgba8(red: u8, green: u8, blue: u8, alpha: u8) -> Self {
        Self {
            red: red as f32 / 255.0,
            green: green as f32 / 255.0,
            blue: blue as f32 / 255.0,
            alpha: alpha as f32 / 255.0,
        }
    }

    /// Returns this color with a replaced alpha channel.
    #[must_use]
    pub fn with_alpha(self, alpha: f32) -> Self {
        Self {
            alpha: alpha.clamp(0.0, 1.0),
            ..self
        }
    }

    /// Composites this token over `backdrop` in sRGB (source-over).
    ///
    /// CSS interaction tokens such as `--hover-bg` describe a translucent mix
    /// over the resting fill. Painting them as a replacement fill lets the GPU
    /// blend through HSL and shift the hue, so native hover/active states
    /// resolve the mix here. Achromatic results keep identical channels so the
    /// overlay cannot introduce a conversion tint.
    ///
    /// The result is opaque only when the backdrop is, so resolve a translucent
    /// fill over the opaque surface it sits on before using it as a replacement fill.
    #[must_use]
    pub fn over(self, backdrop: ThemeColor) -> Self {
        let top = self.alpha;
        let under = backdrop.alpha * (1.0 - top);
        let alpha = top + under;
        if alpha <= f32::EPSILON {
            return Self {
                alpha: 0.0,
                ..backdrop
            };
        }
        let mix = |top_channel: f32, under_channel: f32| {
            (top_channel * top + under_channel * under) / alpha
        };
        let red = mix(self.red, backdrop.red);
        let green = mix(self.green, backdrop.green);
        let blue = mix(self.blue, backdrop.blue);
        let max = red.max(green.max(blue));
        let min = red.min(green.min(blue));
        let (red, green, blue) = if max - min < 0.005 {
            let gray = (red + green + blue) / 3.0;
            (gray, gray, gray)
        } else {
            (red, green, blue)
        };
        Self {
            red,
            green,
            blue,
            alpha: alpha.min(1.0),
        }
    }

    /// Returns the red sRGB channel in the inclusive `0.0..=1.0` range.
    #[must_use]
    pub const fn red(self) -> f32 {
        self.red
    }

    /// Returns the green sRGB channel in the inclusive `0.0..=1.0` range.
    #[must_use]
    pub const fn green(self) -> f32 {
        self.green
    }

    /// Returns the blue sRGB channel in the inclusive `0.0..=1.0` range.
    #[must_use]
    pub const fn blue(self) -> f32 {
        self.blue
    }

    /// Returns the alpha channel in the inclusive `0.0..=1.0` range.
    #[must_use]
    pub const fn alpha(self) -> f32 {
        self.alpha
    }

    /// Returns the CSS `rgba()` form for renderers that take CSS color strings.
    #[must_use]
    pub fn css_rgba(self) -> String {
        format!(
            "rgba({}, {}, {}, {:.4})",
            channel_to_u8(self.red),
            channel_to_u8(self.green),
            channel_to_u8(self.blue),
            self.alpha.clamp(0.0, 1.0)
        )
    }

    /// Returns the uppercase CSS hex form (`#RRGGBB`, or `#RRGGBBAA` when translucent) in which
    /// user color choices are stored.
    #[must_use]
    pub fn css_hex(self) -> String {
        let [red, green, blue, alpha] = self.rgba_u32().to_be_bytes();
        if alpha == u8::MAX {
            format!("#{red:02X}{green:02X}{blue:02X}")
        } else {
            format!("#{red:02X}{green:02X}{blue:02X}{alpha:02X}")
        }
    }

    /// Returns a packed `0xRRGGBBAA` value for chart palettes.
    #[must_use]
    pub fn rgba_u32(self) -> u32 {
        (self.rgb_u32() << 8) | u32::from(channel_to_u8(self.alpha))
    }

    /// Returns a packed `0xRRGGBB` value for native UI color constructors.
    #[must_use]
    pub fn rgb_u32(self) -> u32 {
        (u32::from(channel_to_u8(self.red)) << 16)
            | (u32::from(channel_to_u8(self.green)) << 8)
            | u32::from(channel_to_u8(self.blue))
    }

    /// Returns HSLA components in GPUI's `0.0..=1.0` ranges.
    ///
    /// The conversion is exact: every distinct eight-bit token keeps its own shade, so a
    /// cool near-gray such as `#f5f6f7` never collapses to a neutral gray. Only channels
    /// closer than half an eight-bit step are treated as achromatic, which keeps true grays
    /// at zero saturation so they cannot pick up a conversion tint.
    #[must_use]
    pub fn hsla_components(self) -> (f32, f32, f32, f32) {
        const ACHROMATIC_DELTA: f32 = 0.5 / 255.0;
        let (red, green, blue) = (self.red, self.green, self.blue);
        let max = red.max(green.max(blue));
        let min = red.min(green.min(blue));
        let lightness = f32::midpoint(max, min);
        let delta = max - min;
        if delta < ACHROMATIC_DELTA {
            return (0.0, 0.0, lightness, self.alpha);
        }
        let saturation = if lightness <= 0.0 || lightness >= 1.0 {
            0.0
        } else if lightness < 0.5 {
            delta / (2.0 * lightness)
        } else {
            delta / (2.0 - 2.0 * lightness)
        };
        let hue = if (max - red).abs() <= f32::EPSILON {
            ((green - blue) / delta).rem_euclid(6.0) / 6.0
        } else if (max - green).abs() <= f32::EPSILON {
            ((blue - red) / delta + 2.0) / 6.0
        } else {
            ((red - green) / delta + 4.0) / 6.0
        };
        (hue, saturation, lightness, self.alpha)
    }
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "channel is clamped to 0.0..=1.0 before scaling by 255 and rounding"
)]
fn channel_to_u8(channel: f32) -> u8 {
    (channel.clamp(0.0, 1.0) * 255.0).round() as u8
}

fn css_custom_property(canonical_identifier: &str) -> String {
    format!("--{canonical_identifier}")
}

/// One canonical color token and its resolved theme value.
#[derive(Clone, Debug, PartialEq)]
pub struct ColorToken {
    pub canonical_identifier: &'static str,
    pub source_expression: &'static str,
    pub resolved: ThemeColor,
}

impl ColorToken {
    const fn new(
        canonical_identifier: &'static str,
        source_expression: &'static str,
        resolved: ThemeColor,
    ) -> Self {
        Self {
            canonical_identifier,
            source_expression,
            resolved,
        }
    }

    /// Derives the CSS custom-property name from the canonical identifier.
    #[must_use]
    pub fn css_custom_property(&self) -> String {
        css_custom_property(self.canonical_identifier)
    }
}

macro_rules! theme_colors {
    ($($(#[$meta:meta])* $field:ident => $identifier:literal,)*) => {
        /// Every color token in `platform.css`, resolved for one application mode.
        #[derive(Clone, Copy, Debug, PartialEq)]
        pub struct ThemeColors {
            $($(#[$meta])* pub $field: ThemeColor,)*
        }

        /// Canonical identifiers in registry order, parallel to the generated arrays.
        const COLOR_IDENTIFIERS: [&str; PLATFORM_COLOR_COUNT] = [$($identifier),*];

        impl ThemeColors {
            fn from_generated(values: [[u8; 4]; PLATFORM_COLOR_COUNT]) -> Self {
                let [$($field),*] = values;
                Self {
                    $($field: ThemeColor::from_rgba8($field[0], $field[1], $field[2], $field[3]),)*
                }
            }

            const fn in_registry_order(self) -> [ThemeColor; PLATFORM_COLOR_COUNT] {
                [$(self.$field),*]
            }
        }
    };
}

platform_color_registry!(theme_colors);

/// Native application dimensions that are not part of the portable CSS token contract.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ThemeDimensions {
    pub app_header_height: f32,
    /// Width of every control and layer edge: the `--border-width` token.
    pub border_width: f32,
}

/// A fully resolved `Aeris` theme suitable for a single paint revision.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AerisTheme {
    pub mode: ThemeMode,
    pub colors: ThemeColors,
    pub dimensions: ThemeDimensions,
}

impl AerisTheme {
    /// Resolves all foundational tokens in one mode.
    #[must_use]
    pub fn for_mode(mode: ThemeMode) -> Self {
        let generated = match mode {
            ThemeMode::Light => LIGHT_COLORS,
            ThemeMode::Dark => DARK_COLORS,
        };
        Self {
            mode,
            colors: ThemeColors::from_generated(generated),
            dimensions: ThemeDimensions {
                app_header_height: 44.0,
                border_width: f32::from(BORDER_WIDTH),
            },
        }
    }

    /// Resolves the theme the desktop opens with: dark mode.
    #[must_use]
    pub fn initial() -> Self {
        Self::dark()
    }

    /// Resolves the dark theme.
    #[must_use]
    pub fn dark() -> Self {
        Self::for_mode(ThemeMode::Dark)
    }

    /// Resolves the light theme.
    #[must_use]
    pub fn light() -> Self {
        Self::for_mode(ThemeMode::Light)
    }

    /// Resolves the opposite mode as one complete theme value.
    #[must_use]
    pub fn toggled(self) -> Self {
        Self::for_mode(self.mode.toggled())
    }

    /// Returns canonical source metadata for every color token resolved here.
    #[must_use]
    pub fn color_tokens(self) -> [ColorToken; PLATFORM_COLOR_COUNT] {
        let colors = self.colors.in_registry_order();
        let sources = match self.mode {
            ThemeMode::Light => LIGHT_COLOR_SOURCES,
            ThemeMode::Dark => DARK_COLOR_SOURCES,
        };
        std::array::from_fn(|index| {
            ColorToken::new(COLOR_IDENTIFIERS[index], sources[index], colors[index])
        })
    }
}

impl Default for AerisTheme {
    fn default() -> Self {
        Self::initial()
    }
}

/// The complete set of concrete radius tokens (`CSS.md` Section 11: 6 tokens only).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RadiusToken {
    /// `--radius-xs`: 1px.
    Xs,
    /// `--radius-sm`: 2px.
    Sm,
    /// `--radius-df`: 3px, the default button, input, tooltip and menu-row radius.
    Df,
    /// `--radius-lg`: 4px.
    Lg,
    /// `--radius-xl`: 6px.
    Xl,
    /// `--radius-full`: 9999px pill.
    Full,
}

impl RadiusToken {
    /// Returns the canonical platform identifier.
    #[must_use]
    pub const fn canonical_identifier(self) -> &'static str {
        match self {
            Self::Xs => "radius-xs",
            Self::Sm => "radius-sm",
            Self::Df => "radius-df",
            Self::Lg => "radius-lg",
            Self::Xl => "radius-xl",
            Self::Full => "radius-full",
        }
    }

    /// Derives the CSS custom-property name from the canonical identifier.
    #[must_use]
    pub fn css_custom_property(self) -> String {
        css_custom_property(self.canonical_identifier())
    }

    /// Returns the governing concrete radius in logical pixels.
    #[must_use]
    pub const fn logical_pixels(self) -> u16 {
        match self {
            Self::Xs => RADIUS_XS,
            Self::Sm => RADIUS_SM,
            Self::Df => RADIUS_DF,
            Self::Lg => RADIUS_LG,
            Self::Xl => RADIUS_XL,
            Self::Full => RADIUS_FULL,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        AerisTheme, ColorToken, PLATFORM_FONT_FACES, RadiusToken, ThemeColor, ThemeMode,
        TypographyRole, brand_font_family, platform_date_label, platform_font_family,
        platform_font_stack, platform_numeric_font_family, platform_numeric_font_stack,
        platform_typography,
    };

    #[test]
    fn platform_dates_read_day_month_two_digit_year() {
        assert_eq!(platform_date_label(2026, 10, 9), "09-10-26");
        assert_eq!(platform_date_label(2000, 1, 1), "01-01-00");
    }

    fn token_source<'a>(tokens: &'a [ColorToken], identifier: &str) -> &'a str {
        tokens
            .iter()
            .find(|token| token.canonical_identifier == identifier)
            .map(|token| token.source_expression)
            .expect("theme color token exists")
    }

    fn assert_rgb8_entries(entries: &[(ThemeColor, [u8; 3])]) {
        for (index, &(actual, [red, green, blue])) in entries.iter().enumerate() {
            assert_eq!(
                actual,
                ThemeColor::from_rgb8(red, green, blue),
                "entry {index}"
            );
        }
    }

    fn assert_light_palette(light: &super::ThemeColors) {
        assert_rgb8_entries(&[
            (light.surface_primary, [255, 255, 255]),
            (light.surface_secondary, [0xf5; 3]),
            (light.border_primary, [0xc3, 0xc3, 0xc3]),
            (light.border_primary_hover, [0x9b, 0x9b, 0x9b]),
            (light.border_secondary, [0xc3, 0xc3, 0xc3]),
            (light.border_secondary_hover, [0xa3; 3]),
            (light.text_primary, [0x22, 0x22, 0x22]),
            (light.text_secondary, [0x64, 0x64, 0x65]),
            (light.text_tertiary, [0xb8, 0xb8, 0xb8]),
            (light.text_dim, [0x80, 0x80, 0x80]),
            (light.text_inverse, [255, 255, 255]),
            (light.primary, [0x25, 0x63, 0xeb]),
            (light.danger, [0xf7, 0x52, 0x5f]),
            (light.positive, [0x08, 0x99, 0x81]),
            (light.negative, [0xf7, 0x52, 0x5f]),
            (light.text_positive, [0x08, 0x99, 0x81]),
            (light.text_negative, [0xf7, 0x52, 0x5f]),
            (light.text_danger, [0xf7, 0x52, 0x5f]),
        ]);
    }

    fn assert_dark_palette(dark: &super::ThemeColors) {
        assert_rgb8_entries(&[
            (dark.surface_primary, [0x14; 3]),
            (dark.surface_secondary, [0x2e; 3]),
            (dark.bg_page_body, [0x23; 3]),
            (dark.border_primary, [0x33, 0x33, 0x33]),
            (dark.border_primary_hover, [0x44, 0x44, 0x44]),
            (dark.border_secondary, [0x55, 0x55, 0x55]),
            (dark.border_secondary_hover, [0x66; 3]),
            (dark.text_primary, [0xee, 0xee, 0xee]),
            (dark.text_secondary, [0xb5, 0xb5, 0xb5]),
            (dark.text_tertiary, [0x5c, 0x5c, 0x5c]),
            (dark.text_dim, [0x8c, 0x8c, 0x8c]),
            (dark.text_positive, [0x08, 0x99, 0x81]),
            (dark.text_negative, [0xf7, 0x52, 0x5f]),
            (dark.text_danger, [0xf7, 0x52, 0x5f]),
        ]);
    }

    #[test]
    fn native_palettes_match_the_platform_contract() {
        let light = AerisTheme::light().colors;
        let dark = AerisTheme::dark().colors;
        assert_light_palette(&light);
        assert_dark_palette(&dark);
        assert_eq!(light.page_background, light.bg_page_body);
        assert_eq!(light.bg_page_body, light.surface_secondary);
        assert_eq!(dark.page_background, dark.bg_page_body);
        assert_eq!(light.overlay, ThemeColor::from_rgba8(0, 0, 0, 0));
        assert_eq!(dark.overlay, ThemeColor::from_rgba8(0, 0, 0, 0x99));

        // The primary, danger, positive and negative fills are one value in both modes.
        assert_eq!(dark.primary, light.primary);
        assert_eq!(dark.danger, light.danger);
        assert_eq!(dark.positive, light.positive);
        assert_eq!(dark.negative, light.negative);
        assert_eq!(dark.text_positive, light.text_positive);
        assert_eq!(dark.text_negative, light.text_negative);
        assert_eq!(dark.text_danger, light.text_danger);
    }

    #[test]
    fn interaction_fills_step_from_hover_to_pressed() {
        let light = AerisTheme::light().colors;
        let dark = AerisTheme::dark().colors;
        assert_rgb8_entries(&[
            (light.hover_bg, [0xf2, 0xf2, 0xf2]),
            (light.active_bg, [0xeb, 0xeb, 0xeb]),
            (dark.hover_bg, [0x27, 0x27, 0x27]),
            (dark.active_bg, [0x2e, 0x2e, 0x2e]),
            (light.hover_bg_secondary, [0xe8; 3]),
            (light.active_bg_secondary, [0xde; 3]),
            (dark.hover_bg_secondary, [0x3b; 3]),
            (dark.active_bg_secondary, [0x44; 3]),
            (light.disabled_bg, [0xf0, 0xf0, 0xf0]),
            (dark.disabled_bg, [0x1e, 0x1e, 0x1e]),
        ]);
        // The pressed fill reads a step stronger than hover in both modes.
        assert!(light.active_bg.red() < light.hover_bg.red());
        assert!(dark.active_bg.red() > dark.hover_bg.red());
        for color in [
            light.hover_bg,
            light.active_bg,
            dark.hover_bg,
            dark.active_bg,
        ] {
            let (_, saturation, _, _) = color.hsla_components();
            assert!(saturation.abs() < f32::EPSILON);
        }
    }

    /// The inverse of `hsla_components`, the conversion GPUI applies when it paints a fill.
    fn rgb_from_hsl(hue: f32, saturation: f32, lightness: f32) -> (f32, f32, f32) {
        let chroma = (1.0 - (2.0 * lightness - 1.0).abs()) * saturation;
        let sector = hue * 6.0;
        let second = chroma * (1.0 - (sector.rem_euclid(2.0) - 1.0).abs());
        let (red, green, blue) = match sector {
            s if s < 1.0 => (chroma, second, 0.0),
            s if s < 2.0 => (second, chroma, 0.0),
            s if s < 3.0 => (0.0, chroma, second),
            s if s < 4.0 => (0.0, second, chroma),
            s if s < 5.0 => (second, 0.0, chroma),
            _ => (chroma, 0.0, second),
        };
        let offset = lightness - chroma / 2.0;
        (red + offset, green + offset, blue + offset)
    }

    #[test]
    fn every_color_token_paints_its_exact_shade() {
        let to_u8 = super::channel_to_u8;
        for theme in [AerisTheme::light(), AerisTheme::dark()] {
            for token in theme.color_tokens() {
                let color = token.resolved;
                let (hue, saturation, lightness, alpha) = color.hsla_components();
                let (red, green, blue) = rgb_from_hsl(hue, saturation, lightness);
                assert_eq!(
                    (to_u8(red), to_u8(green), to_u8(blue)),
                    (
                        to_u8(color.red()),
                        to_u8(color.green()),
                        to_u8(color.blue())
                    ),
                    "{:?} --{} changes shade when painted",
                    theme.mode,
                    token.canonical_identifier,
                );
                assert!((alpha - color.alpha()).abs() < f32::EPSILON);
            }
        }
        // A near-neutral sample must retain its blue cast.
        let (_, saturation, _, _) = ThemeColor::from_rgb8(0xf5, 0xf6, 0xf7).hsla_components();
        assert!(saturation > 0.0);
    }

    #[test]
    fn compositing_over_a_translucent_tint_keeps_its_transparency() {
        let first = ThemeColor::from_rgba8(250, 250, 250, 31);
        let second = ThemeColor::from_rgba8(250, 250, 250, 13);
        let tinted = first.over(second);
        assert!(tinted.alpha() < 1.0);
        assert!(tinted.alpha() > first.alpha());

        let dark = AerisTheme::dark().colors;
        let secondary = dark.surface_secondary;
        assert!((secondary.alpha() - 1.0).abs() < f32::EPSILON);
        let hover = dark.hover_bg.over(secondary);
        assert!((hover.alpha() - 1.0).abs() < f32::EPSILON);
        assert!(hover.red() < 0.3);
    }

    #[test]
    fn button_tokens_match_the_platform_contract() {
        let light = AerisTheme::light().colors;
        let dark = AerisTheme::dark().colors;

        assert_eq!(
            light.button_inverse_bg,
            ThemeColor::from_rgb8(0x0b, 0x11, 0x0d)
        );
        assert_eq!(dark.button_inverse_bg, ThemeColor::from_rgb8(255, 255, 255));
        assert_eq!(dark.button_inverse_text, ThemeColor::from_rgb8(0, 0, 0));
        assert_eq!(light.primary_active, ThemeColor::from_rgb8(0, 0x50, 0xb2));
        // `--danger-hover`: 90% danger + 10% black in light, 85% danger + 15% white in dark.
        assert_eq!(light.danger_hover, ThemeColor::from_rgb8(0xde, 0x4a, 0x56));
        assert_eq!(dark.danger_hover, ThemeColor::from_rgb8(0xf8, 0x6c, 0x77));

        // Primary buttons draw translucent hover; the stored value keeps its alpha.
        let hover = light.primary_hover;
        assert!((hover.alpha() - 0.8).abs() < 0.01);
        assert_eq!(light.ring_primary, light.primary);
        assert_eq!(dark.ring_primary, dark.primary);
    }

    #[test]
    fn color_choices_keep_their_stored_values_in_every_mode() {
        let colors = AerisTheme::dark().colors;
        let swatches = [
            colors.swatch_gray,
            colors.swatch_blue,
            colors.swatch_orange,
            colors.swatch_red,
            colors.swatch_green,
            colors.swatch_amber,
            colors.swatch_violet,
            colors.swatch_sky,
        ]
        .map(ThemeColor::css_hex);
        assert_eq!(
            swatches,
            [
                "#6B7280", "#335CFF", "#FF7A45", "#F7525F", "#089981", "#F5A623", "#7C4DFF",
                "#45B8F2",
            ]
        );
        assert_eq!(colors.swatch_default.css_hex(), "#335CFF");
        assert_eq!(colors.session_plan_level.css_hex(), "#F5A623");
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            let tokens = AerisTheme::for_mode(mode).color_tokens();
            for identifier in crate::token_compiler::MODE_INVARIANT_COLORS {
                let resolved = |tokens: &[ColorToken]| {
                    tokens
                        .iter()
                        .find(|token| token.canonical_identifier == identifier)
                        .map(|token| token.resolved)
                };
                assert_eq!(
                    resolved(&tokens),
                    resolved(&AerisTheme::dark().color_tokens()),
                    "--{identifier} changed in {}",
                    mode.label()
                );
            }
        }
    }

    #[test]
    fn css_hex_is_uppercase_and_keeps_translucency() {
        assert_eq!(ThemeColor::from_rgb8(0x0a, 0xbc, 0xff).css_hex(), "#0ABCFF");
        assert_eq!(
            ThemeColor::from_rgba8(0x33, 0x5c, 0xff, 0x80).css_hex(),
            "#335CFF80"
        );
    }

    /// Retired legacy tokens must not return.
    #[test]
    fn retired_tokens_are_gone() {
        for theme in [AerisTheme::light(), AerisTheme::dark()] {
            for retired in [
                "ring",
                "primary-ring",
                "accent",
                "accent-hover",
                "accent-active",
                "accent-disabled",
                "accent-disabled-foreground",
                "accent-subtle",
                "surface",
                "surface-backdrop",
                "surface-control",
                "border",
                "border-divider",
                "border-divider-hover",
                "border-divider-strong",
                "text-default",
                "text-muted",
                "hover-bg-subtle",
                "hover-bg-secondary-subtle",
                "button-fill",
                "button-fill-hover",
                "button-fill-active",
                "button-fill-foreground",
                "button-fill-subtle",
                "text-plan-free",
                "text-plan-plus",
                "text-plan-pro",
                "text-plan-ultra",
                "text-plan-price-free",
                "crosshair",
                "buy",
                "sell",
                "buy-ring",
                "sell-ring",
                "book-bid-fill",
                "book-ask-fill",
                "bullish",
                "bearish",
            ] {
                assert!(
                    theme
                        .color_tokens()
                        .iter()
                        .all(|token| token.canonical_identifier != retired),
                    "retired token --{retired} is back"
                );
            }
        }
    }

    #[test]
    fn semantic_status_tokens_match_the_platform_contract() {
        let light = AerisTheme::light().colors;
        let dark = AerisTheme::dark().colors;
        assert_eq!(
            light.positive_subtle,
            ThemeColor::from_rgb8(0xe1, 0xf3, 0xf0)
        );
        assert_eq!(
            dark.positive_subtle,
            ThemeColor::from_rgb8(0x12, 0x2f, 0x2a)
        );
        assert_eq!(
            light.negative_subtle,
            ThemeColor::from_rgb8(0xfe, 0xea, 0xec)
        );
        assert_eq!(
            dark.negative_subtle,
            ThemeColor::from_rgb8(0x41, 0x20, 0x23)
        );

        let light_tokens = AerisTheme::light().color_tokens();
        let dark_tokens = AerisTheme::dark().color_tokens();
        assert_eq!(
            token_source(&light_tokens, "text-positive"),
            "var(--positive)"
        );
        assert_eq!(
            token_source(&dark_tokens, "text-positive"),
            "var(--positive)"
        );
        assert_eq!(
            token_source(&dark_tokens, "positive-subtle"),
            "color-mix(in srgb, var(--positive) 20%, var(--surface-primary))"
        );
        assert_eq!(
            token_source(&light_tokens, "negative-subtle"),
            "color-mix(in srgb, var(--negative) 12%, var(--surface-primary))"
        );
    }

    #[test]
    fn radius_tokens_match_the_platform_contract() {
        let scale = [
            (RadiusToken::Xs, 1, "--radius-xs"),
            (RadiusToken::Sm, 2, "--radius-sm"),
            (RadiusToken::Df, 3, "--radius-df"),
            (RadiusToken::Lg, 4, "--radius-lg"),
            (RadiusToken::Xl, 6, "--radius-xl"),
            (RadiusToken::Full, 9999, "--radius-full"),
        ];
        for (token, pixels, property) in scale {
            assert_eq!(token.logical_pixels(), pixels);
            assert_eq!(token.css_custom_property(), property);
        }
    }

    #[test]
    fn border_width_matches_the_platform_contract() {
        let css = include_str!("../platform.css");
        assert!((AerisTheme::light().dimensions.border_width - 1.0).abs() < f32::EPSILON);
        assert!((AerisTheme::dark().dimensions.border_width - 1.0).abs() < f32::EPSILON);
        assert_eq!(
            css.matches("--border-width:").count(),
            css.matches("--border-width: 1px;").count()
        );
    }

    #[test]
    fn modes_toggle_and_the_desktop_opens_dark() {
        let light = AerisTheme::light();
        let dark = light.toggled();
        assert_eq!(dark.mode, ThemeMode::Dark);
        assert_ne!(light.colors.surface_primary, dark.colors.surface_primary);
        assert_eq!(light.dimensions, dark.dimensions);
        assert_eq!(ThemeMode::from_label("light"), Some(ThemeMode::Light));
        assert_eq!(ThemeMode::from_label("dark"), Some(ThemeMode::Dark));
        assert_eq!(ThemeMode::from_label(" light "), Some(ThemeMode::Light));
        assert_eq!(ThemeMode::from_label("sepia"), None);
        let initial = AerisTheme::initial();
        assert_eq!(initial, AerisTheme::dark());
        assert_eq!(AerisTheme::default(), initial);
        assert_eq!(
            initial.colors.surface_primary,
            ThemeColor::from_rgb8(20, 20, 20)
        );
        assert_eq!(
            token_source(&initial.color_tokens(), "border-secondary"),
            "#555555"
        );
    }

    #[test]
    fn bundled_platform_fonts_keep_platform_faces_separate_from_the_brand_face() {
        let font_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/fonts");
        let mut bundled_fonts = std::fs::read_dir(&font_dir)
            .expect("platform font directory is readable")
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| {
                path.extension().is_some_and(|extension| {
                    matches!(
                        extension.to_string_lossy().to_ascii_lowercase().as_str(),
                        "ttf" | "otf" | "woff" | "woff2"
                    )
                })
            })
            .filter_map(|path| {
                path.file_name()
                    .map(|name| name.to_string_lossy().into_owned())
            })
            .collect::<Vec<_>>();
        bundled_fonts.sort();
        assert_eq!(
            bundled_fonts,
            [
                "inter_medium.ttf",
                "inter_regular.ttf",
                "manrope_variable.ttf"
            ]
        );
        assert!(font_dir.join("inter_license.txt").is_file());
        assert!(font_dir.join("manrope_license.txt").is_file());
        let brand_font = font_dir.join("faculty-glyphic/FacultyGlyphic-Regular.ttf");
        let brand_license = font_dir.join("faculty-glyphic/OFL.txt");
        assert!(brand_font.is_file());
        assert!(brand_license.is_file());
        assert_eq!(brand_font_family(), "Faculty Glyphic");
    }

    #[test]
    fn css_manifest_contains_every_rust_color_token_and_mode_value() {
        let css = include_str!("../platform.css").replace("\r\n", "\n");
        for theme in [AerisTheme::light(), AerisTheme::dark()] {
            for token in theme.color_tokens() {
                let declaration = format!(
                    "{}: {};",
                    token.css_custom_property(),
                    token.source_expression
                );
                assert!(
                    css.contains(&declaration),
                    "CSS manifest is missing `{declaration}`"
                );
            }
        }
        // The retired palette names and theme presets must not return.
        for retired in [
            "--surface:",
            "--surface-backdrop:",
            "--border:",
            "--border-divider",
            "--text-default:",
            "--text-muted:",
            "--accent",
            "--hover-bg-subtle",
            "--hover-bg-secondary-subtle",
            "--button-fill",
            "--text-plan-",
            "--crosshair:",
            "--buy",
            "--sell",
            "--book-",
            "--bullish",
            "--bearish",
            "--radius-small",
            "--radius-default",
            "--radius-large",
            "--radius-2xl",
            "--radius-circle",
            "--surface-control:",
        ] {
            assert!(!css.contains(retired), "retired token `{retired}` returned");
        }
        let dark_alias = r#"[data-theme="dark"]"#;
        assert!(css.contains(&format!(".dark,\n{dark_alias} {{")));
        assert!(!css.replace(dark_alias, "").contains("data-theme"));
    }

    #[test]
    fn css_manifest_carries_the_order_book_and_button_contract() {
        let css = include_str!("../platform.css");
        for required in [
            "--font-sans: \"Inter\", sans-serif;",
            "--font-numeric: \"Manrope\", sans-serif;",
            "--font-weight-normal: 400;",
            "--font-weight-emphasis: 500;",
            "--font-feature-tabular-numerals: \"tnum\";",
            "outline: var(--border-width) solid var(--ring-primary);",
            "@media (prefers-reduced-motion: reduce)",
            ".button-default",
            ".button-secondary",
            ".button-inverse",
            ".button-primary",
            ".button-primary-hollow",
            ".button-danger",
            ".button-ghost",
            ":is(.order-book, .footprint) .book-bar { position: absolute; opacity: 0.6; }",
            ":is(.order-book, .footprint) [data-book-side=\"bid\"] .book-bar { background: var(--positive); }",
            ":is(.order-book, .footprint) [data-book-side=\"ask\"] .book-bar { background: var(--negative); }",
        ] {
            assert!(css.contains(required), "CSS is missing `{required}`");
        }
        assert_eq!(platform_font_family(), "Inter");
        assert_eq!(platform_font_stack(), "\"Inter\", sans-serif");
        assert_eq!(platform_numeric_font_family(), "Manrope");
        assert_eq!(platform_numeric_font_stack(), "\"Manrope\", sans-serif");

        let typography = platform_typography();
        assert_eq!(typography.weight(TypographyRole::Normal), 400);
        assert_eq!(typography.weight(TypographyRole::Emphasis), 500);
        assert_eq!(typography.tabular_numerals_feature(), "tnum");
    }

    #[test]
    fn every_platform_weight_has_a_bundled_static_face() {
        let css = include_str!("../platform.css");
        let typography = platform_typography();
        for role in [TypographyRole::Normal, TypographyRole::Emphasis] {
            let weight = typography.weight(role);
            assert!(
                PLATFORM_FONT_FACES.iter().any(|face| face.weight == weight),
                "no bundled platform face for {role:?} weight {weight}"
            );
        }
        for face in &PLATFORM_FONT_FACES {
            assert!(face.bytes.starts_with(&[0, 1, 0, 0]), "not a TrueType face");
            assert!(
                css.contains(&format!("font-weight: {};", face.weight)),
                "platform.css declares no face at weight {}",
                face.weight
            );
        }
    }
}
