//! The single ordered registry of color custom properties in `platform.css`.
//!
//! `build.rs` expands it to resolve every token and `lib.rs` expands it to the
//! typed `ThemeColors` projection, so neither side keeps a parallel index list.
//! The build fails when `platform.css` declares a color missing from this list.

macro_rules! platform_color_registry {
    ($expand:ident) => {
        $expand! {
            // Surfaces
            surface_primary => "surface-primary",
            surface_secondary => "surface-secondary",
            bg_page_body => "bg-page-body",
            page_background => "page-background",
            overlay => "overlay",
            // Borders
            border_primary => "border-primary",
            border_primary_hover => "border-primary-hover",
            border_secondary => "border-secondary",
            border_secondary_hover => "border-secondary-hover",
            // Text
            text_primary => "text-primary",
            text_secondary => "text-secondary",
            text_tertiary => "text-tertiary",
            text_dim => "text-dim",
            text_inverse => "text-inverse",
            text_positive => "text-positive",
            text_negative => "text-negative",
            text_danger => "text-danger",
            text_warning => "text-warning",
            // Interaction fills
            hover_bg => "hover-bg",
            active_bg => "active-bg",
            hover_bg_secondary => "hover-bg-secondary",
            active_bg_secondary => "active-bg-secondary",
            disabled_bg => "disabled-bg",
            // Primary and focus
            primary => "primary",
            primary_hover => "primary-hover",
            primary_active => "primary-active",
            primary_disabled => "primary-disabled",
            primary_disabled_foreground => "primary-disabled-foreground",
            primary_subtle => "primary-subtle",
            /// The one focus ring for every control; always the `primary` color.
            ring_primary => "ring-primary",
            // Danger and warning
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
            // Inverse button
            button_inverse_bg => "button-inverse-bg",
            button_inverse_text => "button-inverse-text",
            button_inverse_hover => "button-inverse-hover",
            // Tones
            tone_stone => "tone-stone",
            tone_blue => "tone-blue",
            tone_gold => "tone-gold",
            tone_violet => "tone-violet",
            // Positive and negative
            /// Gains and bid or buy fills: bars, candles and status chips.
            positive => "positive",
            positive_subtle => "positive-subtle",
            /// Losses and ask or sell fills: bars, candles and status chips.
            negative => "negative",
            negative_subtle => "negative-subtle",
            // Feature palette
            indigo => "indigo",
            indigo_subtle => "indigo-subtle",
            purple => "purple",
            purple_subtle => "purple-subtle",
            // Color choices (same in both themes)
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
