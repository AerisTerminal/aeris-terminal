//! The single ordered registry of color custom properties in `platform.css`.
//!
//! `build.rs` expands it to resolve every token and `lib.rs` expands it to the
//! typed `ThemeColors` projection, so neither side keeps a parallel index list.
//! The build fails when `platform.css` declares a color missing from this list.

macro_rules! platform_color_registry {
    ($expand:ident) => {
        $expand! {
            surface_primary => "surface-primary",
            surface_secondary => "surface-secondary",
            surface_control => "surface-control",
            /// The workspace backdrop that shows through the gaps between docked panels.
            surface_backdrop => "surface-backdrop",
            border_primary => "border-primary",
            border_primary_hover => "border-primary-hover",
            border_secondary => "border-secondary",
            border_secondary_hover => "border-secondary-hover",
            border_divider => "border-divider",
            border_divider_hover => "border-divider-hover",
            border_divider_strong => "border-divider-strong",
            text_primary => "text-primary",
            text_secondary => "text-secondary",
            text_tertiary => "text-tertiary",
            text_dim => "text-dim",
            text_default => "text-default",
            text_inverse => "text-inverse",
            text_positive => "text-positive",
            text_negative => "text-negative",
            text_danger => "text-danger",
            text_warning => "text-warning",
            hover_bg => "hover-bg",
            active_bg => "active-bg",
            hover_bg_subtle => "hover-bg-subtle",
            hover_bg_secondary => "hover-bg-secondary",
            active_bg_secondary => "active-bg-secondary",
            hover_bg_secondary_subtle => "hover-bg-secondary-subtle",
            disabled_bg => "disabled-bg",
            accent => "accent",
            accent_hover => "accent-hover",
            accent_active => "accent-active",
            accent_disabled => "accent-disabled",
            accent_disabled_foreground => "accent-disabled-foreground",
            accent_subtle => "accent-subtle",
            /// The one focus ring for every control; always the `accent` color.
            ring_primary => "ring-primary",
            danger => "danger",
            danger_hover => "danger-hover",
            danger_disabled => "danger-disabled",
            danger_disabled_foreground => "danger-disabled-foreground",
            danger_ring => "danger-ring",
            danger_foreground => "danger-foreground",
            warning => "warning",
            warning_hover => "warning-hover",
            warning_foreground => "warning-foreground",
            warning_subtle => "warning-subtle",
            button_inverse_bg => "button-inverse-bg",
            button_inverse_text => "button-inverse-text",
            button_inverse_hover => "button-inverse-hover",
            /// Pricing-plan label colors. The native app shows one plan, so only the website
            /// reads them; the registry keeps the stylesheet identical to the Theme System.
            text_plan_free => "text-plan-free",
            text_plan_plus => "text-plan-plus",
            text_plan_pro => "text-plan-pro",
            text_plan_ultra => "text-plan-ultra",
            text_plan_price_free => "text-plan-price-free",
            /// Gains and bid or buy fills: bars, the mid price and status chips.
            positive => "positive",
            positive_subtle => "positive-subtle",
            /// Losses and ask or sell fills in dark mode: bars and status chips.
            negative => "negative",
            negative_subtle => "negative-subtle",
            /// The chart crosshair line, Aeris Charts' dedicated `--crosshair` token.
            crosshair => "crosshair",
            indigo => "indigo",
            indigo_subtle => "indigo-subtle",
            purple => "purple",
            purple_subtle => "purple-subtle",
            button_fill => "button-fill",
            button_fill_hover => "button-fill-hover",
            button_fill_active => "button-fill-active",
            button_fill_foreground => "button-fill-foreground",
            button_fill_subtle => "button-fill-subtle",
            /// Color picker swatches. Color choices are the same in every mode.
            swatch_gray => "swatch-gray",
            swatch_blue => "swatch-blue",
            swatch_orange => "swatch-orange",
            swatch_red => "swatch-red",
            swatch_green => "swatch-green",
            swatch_amber => "swatch-amber",
            swatch_violet => "swatch-violet",
            swatch_sky => "swatch-sky",
            /// The color a new user color choice (such as a watchlist flag) starts with.
            swatch_default => "swatch-default",
            /// The session-plan price level drawn on charts.
            session_plan_level => "session-plan-level",
        }
    };
}
