//! Neutral button shading and Manrope labels for the desktop.
use super::theme::gpui_color;
use aeris_design_system::{AerisTheme, ThemeColor, ThemeMode};
use gpui::{Background, linear_color_stop, linear_gradient};

pub(crate) fn label_family() -> &'static str {
    aeris_design_system::platform_numeric_font_family()
}

pub(crate) fn key(theme: &AerisTheme, base: ThemeColor) -> Background {
    let c = theme.colors;
    let highlight = if theme.mode == ThemeMode::Dark {
        0.13
    } else {
        0.76
    };
    let top = c.text_inverse.with_alpha(highlight).over(base);
    let bottom = c.text_secondary.with_alpha(0.10).over(base);
    linear_gradient(
        180.0,
        linear_color_stop(gpui_color(top), 0.0),
        linear_color_stop(gpui_color(bottom), 1.0),
    )
}
