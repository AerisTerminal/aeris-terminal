//! Zero-dependency Rust syntax highlighter and Study SDK snippet catalog for the
//! in-app Study Editor `TextArea`.
//!
//! All token colors are derived exclusively from `AerisTheme` semantic tokens so
//! syntax highlighting adapts automatically to Dark and Light themes without
//! hardcoded hex values.

use super::native_ui::theme::gpui_color;
use aeris_design_system::AerisTheme;
use aeris_study_sdk::project::{StudyDiagnostic, StudyDiagnosticSeverity};
use gpui::{Hsla, TextRun, UnderlineStyle, px};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex};

/// One-click Rust Study SDK snippet insertable at the editor cursor.
#[derive(Clone, Copy, Debug)]
pub(super) struct StudySnippet {
    pub(super) label: &'static str,
    pub(super) doc: &'static str,
    pub(super) body: &'static str,
}

/// Context-aware API autocomplete item for the Study Editor.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct StudyCompletion {
    pub(super) trigger: &'static str,
    pub(super) insert: &'static str,
    pub(super) signature: &'static str,
    pub(super) doc: &'static str,
}

/// Complete autocomplete catalog for Aeris Study SDK directives, `ta::*`, `of::*`, `strategy::*`,
/// and scene drawing helpers.
pub(super) const STUDY_COMPLETIONS: &[StudyCompletion] = &[
    StudyCompletion {
        trigger: "ta::sma",
        insert: "super::ta::sma(close, 20)",
        signature: "ta::sma(src: &[f64], period: usize) -> Vec<f64>",
        doc: "Simple Moving Average",
    },
    StudyCompletion {
        trigger: "ta::ema",
        insert: "super::ta::ema(close, 20)",
        signature: "ta::ema(src: &[f64], period: usize) -> Vec<f64>",
        doc: "Exponential Moving Average",
    },
    StudyCompletion {
        trigger: "ta::rma",
        insert: "super::ta::rma(close, 14)",
        signature: "ta::rma(src: &[f64], period: usize) -> Vec<f64>",
        doc: "Wilder's Moving Average",
    },
    StudyCompletion {
        trigger: "ta::rsi",
        insert: "super::ta::rsi(close, 14)",
        signature: "ta::rsi(src: &[f64], period: usize) -> Vec<f64>",
        doc: "Relative Strength Index (0..100)",
    },
    StudyCompletion {
        trigger: "ta::atr",
        insert: "super::ta::atr(high, low, close, 14)",
        signature: "ta::atr(high, low, close, period) -> Vec<f64>",
        doc: "Average True Range",
    },
    StudyCompletion {
        trigger: "ta::bb",
        insert: "super::ta::bb(close, 20, 2.0)",
        signature: "ta::bb(src, period, mult) -> (Vec<f64>, Vec<f64>, Vec<f64>)",
        doc: "Bollinger Bands (upper, middle, lower)",
    },
    StudyCompletion {
        trigger: "ta::macd",
        insert: "super::ta::macd(close, 12, 26, 9)",
        signature: "ta::macd(src, fast, slow, signal) -> (Vec<f64>, Vec<f64>, Vec<f64>)",
        doc: "MACD (line, signal, histogram)",
    },
    StudyCompletion {
        trigger: "ta::session_vwap",
        insert: "super::ta::session_vwap(high, low, close, volume)",
        signature: "ta::session_vwap(high, low, close, volume) -> Vec<f64>",
        doc: "Daily-resetting Session VWAP",
    },
    StudyCompletion {
        trigger: "ta::pivothigh",
        insert: "super::ta::pivothigh(high, i, 5, 5)",
        signature: "ta::pivothigh(src, bar_idx, left, right) -> Option<f64>",
        doc: "Confirmed swing pivot high",
    },
    StudyCompletion {
        trigger: "ta::pivotlow",
        insert: "super::ta::pivotlow(low, i, 5, 5)",
        signature: "ta::pivotlow(src, bar_idx, left, right) -> Option<f64>",
        doc: "Confirmed swing pivot low",
    },
    StudyCompletion {
        trigger: "ta::crossover",
        insert: "super::ta::crossover(&a, &b, i)",
        signature: "ta::crossover(a, b, i) -> bool",
        doc: "True when series `a` crosses above `b` at bar `i`",
    },
    StudyCompletion {
        trigger: "ta::crossunder",
        insert: "super::ta::crossunder(&a, &b, i)",
        signature: "ta::crossunder(a, b, i) -> bool",
        doc: "True when series `a` crosses below `b` at bar `i`",
    },
    StudyCompletion {
        trigger: "of::cvd",
        insert: "super::of::cvd(close.len())",
        signature: "of::cvd(len: usize) -> Vec<f64>",
        doc: "Cumulative Volume Delta (requires `// @require: order_flow`)",
    },
    StudyCompletion {
        trigger: "of::delta",
        insert: "super::of::delta(i)",
        signature: "of::delta(bar_index: usize) -> f64",
        doc: "Per-bar aggressor delta (buy_vol - sell_vol)",
    },
    StudyCompletion {
        trigger: "of::has_data",
        insert: "super::of::has_data(i)",
        signature: "of::has_data(bar_idx: usize) -> bool",
        doc: "True when real price-level footprint data exists for bar `bar_idx` (// @require: footprint)",
    },
    StudyCompletion {
        trigger: "of::level_count",
        insert: "super::of::level_count(i)",
        signature: "of::level_count(bar_idx: usize) -> usize",
        doc: "Number of footprint price levels at `bar_idx` (// @require: footprint)",
    },
    StudyCompletion {
        trigger: "theme::bg",
        insert: "super::theme::bg()",
        signature: "theme::bg() -> Color",
        doc: "Active chart canvas background Color (`theme::is_dark()`, `fg()`, `bull()`, `bear()`, `accent()`)",
    },
    StudyCompletion {
        trigger: "viewport::price_to_y",
        insert: "super::viewport::price_to_y(price)",
        signature: "viewport::price_to_y(price: f64) -> f64",
        doc: "Convert price to pane-relative pixel Y (supports linear + log scale)",
    },
    StudyCompletion {
        trigger: "viewport::bar_to_x",
        insert: "super::viewport::bar_to_x(bar_x)",
        signature: "viewport::bar_to_x(bar_x: f64) -> f64",
        doc: "Convert fractional bar index to pane-relative pixel X",
    },
    StudyCompletion {
        trigger: "viewport::x_to_bar",
        insert: "super::viewport::x_to_bar(x)",
        signature: "viewport::x_to_bar(x: f64) -> f64",
        doc: "Convert pane-relative pixel X to fractional bar index",
    },
    StudyCompletion {
        trigger: "text::measure",
        insert: "super::text::measure(\"label\", super::SIZE_NORMAL)",
        signature: "text::measure(s: &str, size: u8) -> (f64, f64)",
        doc: "Measure chart-font text `(width_px, height_px)` on guest",
    },
    StudyCompletion {
        trigger: "ctx.state",
        insert: "ctx.state::<MyState>()",
        signature: "ctx.state::<T: 'static + Default>(&mut self) -> &mut T",
        doc: "Persistent instance state preserved across ticks, viewport pans, and input edits",
    },
    StudyCompletion {
        trigger: "ctx.time",
        insert: "ctx.time()",
        signature: "ctx.time(&self) -> &[i64]",
        doc: "Bar open timestamps in Unix milliseconds",
    },
    StudyCompletion {
        trigger: "liq::venue_short_usd",
        insert: "super::liq::venue_short_usd(0, i)",
        signature: "liq::venue_short_usd(slot: usize, bar_index: usize) -> f64",
        doc: "Short liquidation USD notional on constituent venue `slot` (`// @require: liquidations`)",
    },
    StudyCompletion {
        trigger: "liq::venue_long_usd",
        insert: "super::liq::venue_long_usd(0, i)",
        signature: "liq::venue_long_usd(slot: usize, bar_index: usize) -> f64",
        doc: "Long liquidation USD notional on constituent venue `slot` (`// @require: liquidations`)",
    },
    StudyCompletion {
        trigger: "liq::total_short_usd",
        insert: "super::liq::total_short_usd(i)",
        signature: "liq::total_short_usd(bar_index: usize) -> f64",
        doc: "Aggregated short liquidation USD notional across all active venues",
    },
    StudyCompletion {
        trigger: "liq::total_long_usd",
        insert: "super::liq::total_long_usd(i)",
        signature: "liq::total_long_usd(bar_index: usize) -> f64",
        doc: "Aggregated long liquidation USD notional across all active venues",
    },
    StudyCompletion {
        trigger: "strategy::entry",
        insert: "super::strategy::entry(i, \"Long\", true, 1.0);",
        signature: "strategy::entry(bar_idx, id, is_long, qty)",
        doc: "Open or reverse a backtest position",
    },
    StudyCompletion {
        trigger: "strategy::exit",
        insert: "super::strategy::exit(i, \"Exit\", \"Long\", tp, sl);",
        signature: "strategy::exit(bar_idx, id, from_entry, tp, sl)",
        doc: "Attach take-profit / stop-loss bracket",
    },
    StudyCompletion {
        trigger: "strategy::entry_order",
        insert: "super::strategy::entry_order(i, \"Break\", true, 1.0, f64::NAN, stop_px, \"OCA\");",
        signature: "strategy::entry_order(bar_idx, id, is_long, qty, limit, stop, oca_group)",
        doc: "Resting limit, stop, or stop-limit order with optional OCA group",
    },
    StudyCompletion {
        trigger: "strategy::exit_trailing",
        insert: "super::strategy::exit_trailing(i, \"Trail\", \"Long\", tp, sl, f64::NAN, trail_dist);",
        signature: "strategy::exit_trailing(bar_idx, id, from_entry, tp, sl, trail_price, trail_offset)",
        doc: "Attach bracket with trailing stop distance & optional activation price",
    },
    StudyCompletion {
        trigger: "strategy::cancel",
        insert: "super::strategy::cancel(i, \"Break\");",
        signature: "strategy::cancel(bar_idx, id)",
        doc: "Cancel a resting pending strategy order by id",
    },
    StudyCompletion {
        trigger: "ta::SmaState",
        insert: "let mut sma = super::ta::SmaState::new(20);",
        signature: "ta::SmaState::new(period).next(val) -> f64",
        doc: "O(1)-per-bar incremental SMA state for on_bar studies",
    },
    StudyCompletion {
        trigger: "ta::EmaState",
        insert: "let mut ema = super::ta::EmaState::new(20);",
        signature: "ta::EmaState::new(period).next(val) -> f64",
        doc: "O(1)-per-bar incremental EMA state for on_bar studies",
    },
    StudyCompletion {
        trigger: "ta::RsiState",
        insert: "let mut rsi = super::ta::RsiState::new(14);",
        signature: "ta::RsiState::new(period).next(val) -> f64",
        doc: "O(1)-per-bar incremental Wilder RSI state for on_bar studies",
    },
    StudyCompletion {
        trigger: "ta::SeriesMemo",
        insert: "let mut memo = super::ta::SeriesMemo::new();",
        signature: "ta::SeriesMemo::new().ema(slot, src, period) -> &[f64]",
        doc: "Lazy call-site-memoized TA series cache",
    },
    StudyCompletion {
        trigger: "draw_box_text",
        insert: "super::draw_box_text(x1, top, x2, bot, border, fill, 1, super::LINE_SOLID, text_col, \"FVG\");",
        signature: "draw_box_text(x1, top, x2, bot, border, fill, w, style, text_col, text)",
        doc: "Draw rectangular zone with label text",
    },
    StudyCompletion {
        trigger: "draw_line_fill",
        insert: "super::draw_line_fill(line_a, line_b, fill_rgba);",
        signature: "draw_line_fill(line_a, line_b, color_rgba)",
        doc: "Shade region between two drawn lines",
    },
    StudyCompletion {
        trigger: "plot_shape",
        insert: "super::plot_shape(i, super::LOC_BELOW_BAR, 0.0, super::LABEL_TRIANGLE_UP, col, white, \"BUY\");",
        signature: "plot_shape(bar_idx, location, price, shape, color, text_color, text)",
        doc: "Plot marker above/below bar or at price",
    },
    StudyCompletion {
        trigger: "set_plot_color",
        insert: "super::set_plot_color(0, i, color_rgba);",
        signature: "set_plot_color(output_idx, bar_idx, color_rgba)",
        doc: "Dynamic per-bar plot color override",
    },
    StudyCompletion {
        trigger: "emit_alert",
        insert: "super::emit_alert(i, \"signal\", \"Alert triggered\", super::ALERT_ONCE_PER_BAR_CLOSE);",
        signature: "emit_alert(bar_idx, condition_id, message, frequency)",
        doc: "Emit deduplicated alert to Aeris notification center",
    },
    StudyCompletion {
        trigger: "log_info",
        insert: "super::log_info(&format!(\"val={}\", close[i]));",
        signature: "log_info(message: &str)",
        doc: "Print debug message to Study Editor Console",
    },
    StudyCompletion {
        trigger: "@input:",
        insert: "// @input: len | int | 20 | Length | min=1 | max=200 | group=Core",
        signature: "// @input: id | type | default | label | ...",
        doc: "Declare typed Settings UI input",
    },
    StudyCompletion {
        trigger: "@request_tf:",
        insert: "// @request_tf: htf | 15m | confirmed | carry",
        signature: "// @request_tf: alias | tf | confirmed|forming | carry|gaps",
        doc: "Request non-repainting higher-timeframe series",
    },
    StudyCompletion {
        trigger: "@use:",
        insert: "// @use: user.my_lib",
        signature: "// @use: <library_project_id>",
        doc: "Import reusable helper functions from another study project",
    },
    StudyCompletion {
        trigger: "//@version=2",
        insert: "//@version=2\nindicator!(title = \"My Indicator\", shorttitle = \"MI\", overlay = true);\n\npub fn run(ctx: &mut super::Ctx<'_>) {\n    ctx.plot(0, ctx.close);\n}",
        signature: "//@version=2",
        doc: "Aeris Script v2 header + indicator!() + run(ctx) entrypoint",
    },
    StudyCompletion {
        trigger: "indicator!",
        insert: "indicator!(title = \"My Indicator\", shorttitle = \"MI\", overlay = true);",
        signature: "indicator!(title = \"...\", shorttitle = \"...\", overlay = true|false, calc_mode = \"every_tick\"|\"bar_close\")",
        doc: "Pine-style indicator metadata declaration",
    },
    StudyCompletion {
        trigger: "strategy!",
        insert: "strategy!(title = \"My Strategy\", overlay = true, initial_capital = 10000.0, commission_bps = 4.0);",
        signature: "strategy!(title = \"...\", overlay = true|false, initial_capital = ..., commission_bps = ...)",
        doc: "Pine-style backtesting strategy declaration",
    },
    StudyCompletion {
        trigger: "library!",
        insert: "library!(title = \"My Library\");",
        signature: "library!(title = \"...\")",
        doc: "Reusable library module declaration (excluded from Indicators menu)",
    },
    StudyCompletion {
        trigger: "ta::supertrend",
        insert: "super::ta::supertrend(ctx.high, ctx.low, ctx.close, 10, 3.0)",
        signature: "ta::supertrend(high, low, close, atr_period, factor) -> (Vec<f64>, Vec<f64>)",
        doc: "Supertrend (value, direction +1/-1)",
    },
    StudyCompletion {
        trigger: "ta::dmi",
        insert: "super::ta::dmi(ctx.high, ctx.low, ctx.close, 14, 14)",
        signature: "ta::dmi(high, low, close, di_len, adx_len) -> (Vec<f64>, Vec<f64>, Vec<f64>)",
        doc: "ADX, +DI, -DI directional movement index",
    },
    StudyCompletion {
        trigger: "ta::stoch",
        insert: "super::ta::stoch(ctx.high, ctx.low, ctx.close, 14, 3)",
        signature: "ta::stoch(high, low, close, k_period, d_period) -> (Vec<f64>, Vec<f64>)",
        doc: "Stochastic Oscillator (%K, %D)",
    },
    StudyCompletion {
        trigger: "ta::linreg",
        insert: "super::ta::linreg(ctx.close, 20, 0)",
        signature: "ta::linreg(src, period, offset) -> Vec<f64>",
        doc: "Linear regression moving curve",
    },
    StudyCompletion {
        trigger: "syminfo::",
        insert: "super::syminfo::tick_size()",
        signature: "syminfo::{symbol, ticker, prefix, exchange, asset_class, tick_size, mintick, timeframe_seconds}",
        doc: "Chart instrument metadata",
    },
    StudyCompletion {
        trigger: "barstate::",
        insert: "super::barstate::isconfirmed()",
        signature: "barstate::{isfirst, islast, ishistory, isrealtime, isnew, isconfirmed}",
        doc: "Current bar execution state",
    },
    StudyCompletion {
        trigger: "quote::",
        insert: "super::quote::spread()",
        signature: "quote::{bid, ask, mid, spread, microprice}",
        doc: "Live top-of-book L1 quote (requires // @require: quotes)",
    },
    StudyCompletion {
        trigger: "book::",
        insert: "super::book::imbalance(5)",
        signature: "book::{bid_depth, ask_depth, imbalance}",
        doc: "Live L2 order-book depth metrics (requires // @require: depth)",
    },
    StudyCompletion {
        trigger: "tape::",
        insert: "super::tape::price(0)",
        signature: "tape::{len, time_hms, price, qty, side, level_count, level_price, level_buy_vol, level_sell_vol}",
        doc: "Live recent trade prints & full-window tape volume profile (requires // @require: trades)",
    },
    StudyCompletion {
        trigger: "oi::",
        insert: "super::oi::open_interest(i)",
        signature: "oi::{open_interest, change}",
        doc: "Per-bar Open Interest (requires // @require: open_interest)",
    },
    StudyCompletion {
        trigger: "BoxZone::new",
        insert: "super::BoxZone::new(x1, top, x2, bottom)",
        signature: "BoxZone::new(x1, top, x2, bottom) -> BoxZone",
        doc: "Box zone builder (supports .anchor_left(), .anchor_right(), .fill(), .border(), .text())",
    },
    StudyCompletion {
        trigger: "Polyline::new",
        insert: "super::Polyline::new()",
        signature: "Polyline::new() -> Polyline",
        doc: "Multi-vertex polyline builder (supports .point(x, y), .closed(true), .fill(color), .anchor_left(), .anchor_right(), .draw())",
    },
    StudyCompletion {
        trigger: "Circle::at",
        insert: "super::Circle::at(x, y, radius_px)",
        signature: "Circle::at(x: f64, y: f64, radius_px: f64) -> Circle",
        doc: "Circle or circular sector builder (supports .sector(), .offset_px(), .fill(), .stroke(), .text(), .text_overflow(), .text_auto_contrast(), .draw())",
    },
    StudyCompletion {
        trigger: "anchor_right",
        insert: ".anchor_right()",
        signature: ".anchor_right() -> Self",
        doc: "Clamp horizontal x coordinates to CSS pixels inward from the right price axis",
    },
    StudyCompletion {
        trigger: "anchor_left",
        insert: ".anchor_left()",
        signature: ".anchor_left() -> Self",
        doc: "Clamp horizontal x coordinates to CSS pixels inward from the left chart edge",
    },
    StudyCompletion {
        trigger: "Table::new",
        insert: "let mut tbl = super::Table::new(super::POS_TOP_RIGHT, 2, 2);",
        signature: "Table::new(position, cols, rows) -> Table",
        doc: "Dashboard HUD table object",
    },
];

/// Returns up to `limit` API completions matching `query` (case-insensitive substring match).
#[must_use]
pub(super) fn matching_completions(query: &str, limit: usize) -> Vec<&'static StudyCompletion> {
    let q = query.trim().to_ascii_lowercase();
    STUDY_COMPLETIONS
        .iter()
        .filter(|c| {
            q.is_empty()
                || c.trigger.to_ascii_lowercase().contains(&q)
                || c.doc.to_ascii_lowercase().contains(&q)
        })
        .take(limit)
        .collect()
}

/// Curated Study SDK snippets for rapid indicator authoring.
pub(super) const STUDY_SNIPPETS: &[StudySnippet] = &[
    StudySnippet {
        label: "+ ta::ema",
        doc: "Built-in Exponential Moving Average via `super::ta::ema`",
        body: "    let fast = super::ta::ema(close, 20);\n    out.copy_from_slice(&fast);\n",
    },
    StudySnippet {
        label: "+ ta::rsi",
        doc: "Built-in Wilder RSI via `super::ta::rsi`",
        body: "    let rsi = super::ta::rsi(close, 14);\n    out.copy_from_slice(&rsi);\n",
    },
    StudySnippet {
        label: "+ Session VWAP",
        doc: "Daily-resetting Session VWAP using bar timestamps",
        body: "    let vwap = super::ta::session_vwap(high, low, close, volume);\n    out.copy_from_slice(&vwap);\n",
    },
    StudySnippet {
        label: "+ Alert",
        doc: "Emit a deduplicated alert to Aeris's notification center",
        body: "    let last = close.len().saturating_sub(1);\n    if super::ta::crossover(close, out, last) {\n        super::emit_alert(last, \"cross_up\", \"Price crossed above indicator\", super::ALERT_ONCE_PER_BAR_CLOSE);\n    }\n",
    },
    StudySnippet {
        label: "+ Log",
        doc: "Print a debug message to the Study Editor Console",
        body: "    super::log_info(&format!(\"{} @ {}s bars={}\", super::syminfo::symbol(), super::syminfo::timeframe_seconds(), close.len()));\n",
    },
];

/// Compact API quick-reference line displayed beneath the snippet bar.
pub(super) const STUDY_API_QUICK_REF: &str = "API: super::ta::{sma,ema,rma,rsi,atr,bb,macd,session_vwap,pivothigh,crossover} · super::{time,is_new_day,syminfo,emit_alert,log_info}";

#[derive(Clone, Copy)]
struct RustPalette {
    keyword: Hsla,
    function: Hsla,
    sdk: Hsla,
    ty: Hsla,
    number: Hsla,
    string: Hsla,
    comment: Hsla,
}

impl RustPalette {
    fn from_theme(theme: &AerisTheme) -> Self {
        let colors = theme.colors;
        Self {
            keyword: gpui_color(colors.purple),
            function: gpui_color(colors.accent),
            sdk: gpui_color(colors.indigo),
            ty: gpui_color(colors.positive),
            number: gpui_color(colors.text_warning),
            string: gpui_color(colors.positive),
            comment: gpui_color(colors.text_tertiary),
        }
    }
}

fn is_study_sdk_namespace(word: &str) -> bool {
    matches!(word, "super" | "ta" | "of" | "liq" | "strategy" | "syminfo")
}

type SyntaxHighlighterFn = Arc<dyn Fn(&str, &TextRun) -> Vec<TextRun> + Send + Sync>;
type HighlightCacheEntry = (usize, u64, u64, Hsla, Vec<TextRun>);

/// Builds a theme-aware, cached Rust syntax highlighter callback for `gpui_base::input::TextareaState`
/// that also overlays wavy diagnostic underlines from `diagnostics`.
#[must_use]
pub(super) fn rust_syntax_highlighter_with_diagnostics(
    theme: &AerisTheme,
    diagnostics: Arc<Mutex<Vec<StudyDiagnostic>>>,
) -> SyntaxHighlighterFn {
    let palette = RustPalette::from_theme(theme);
    let err_color = gpui_color(theme.colors.danger);
    let warn_color = gpui_color(theme.colors.text_warning);
    let cache: Mutex<Option<HighlightCacheEntry>> = Mutex::new(None);
    Arc::new(move |text: &str, base: &TextRun| {
        let diags = diagnostics.lock().map_or_default(|g| g.clone());
        let mut hasher = DefaultHasher::new();
        text.hash(&mut hasher);
        let text_hash = hasher.finish();
        let mut diag_hasher = DefaultHasher::new();
        diags.len().hash(&mut diag_hasher);
        for d in &diags {
            d.line.hash(&mut diag_hasher);
            d.column.hash(&mut diag_hasher);
            (d.severity == StudyDiagnosticSeverity::Error).hash(&mut diag_hasher);
        }
        let diag_hash = diag_hasher.finish();

        if let Ok(guard) = cache.lock()
            && let Some((cached_len, cached_text_hash, cached_diag_hash, cached_color, runs)) =
                guard.as_ref()
            && *cached_len == text.len()
            && *cached_text_hash == text_hash
            && *cached_diag_hash == diag_hash
            && *cached_color == base.color
        {
            return runs.clone();
        }
        let mut runs = tokenize_rust_runs(text, base, palette);
        if !diags.is_empty() {
            let mut spans: Vec<(usize, usize, Hsla)> = diags
                .iter()
                .filter_map(|d| {
                    let (start, end) = diagnostic_token_byte_range(text, d.line, d.column);
                    (start < end).then_some((
                        start,
                        end,
                        if d.severity == StudyDiagnosticSeverity::Error {
                            err_color
                        } else {
                            warn_color
                        },
                    ))
                })
                .collect();
            spans.sort_by_key(|(s, _, _)| *s);
            runs = apply_wavy_underlines(runs, &spans);
        }
        if let Ok(mut guard) = cache.lock() {
            *guard = Some((text.len(), text_hash, diag_hash, base.color, runs.clone()));
        }
        runs
    })
}

fn apply_wavy_underlines(runs: Vec<TextRun>, spans: &[(usize, usize, Hsla)]) -> Vec<TextRun> {
    if spans.is_empty() {
        return runs;
    }
    let mut out = Vec::with_capacity(runs.len() + spans.len() * 2);
    let mut offset = 0usize;
    for run in runs {
        let run_start = offset;
        let run_end = offset + run.len;
        offset = run_end;
        let mut cur = run_start;
        for &(sp_start, sp_end, color) in spans {
            if sp_end <= cur || sp_start >= run_end {
                continue;
            }
            let overlap_start = cur.max(sp_start);
            let overlap_end = run_end.min(sp_end);
            if overlap_start > cur {
                let mut before = run.clone();
                before.len = overlap_start - cur;
                out.push(before);
            }
            if overlap_end > overlap_start {
                let mut underlined = run.clone();
                underlined.len = overlap_end - overlap_start;
                underlined.underline = Some(UnderlineStyle {
                    thickness: px(1.5),
                    color: Some(color),
                    wavy: true,
                });
                out.push(underlined);
                cur = overlap_end;
            }
        }
        if cur < run_end {
            let mut tail = run;
            tail.len = run_end - cur;
            out.push(tail);
        }
    }
    out
}

/// Computes a tight token/line byte range for an inline diagnostic squiggle.
#[must_use]
pub(super) fn diagnostic_token_byte_range(source: &str, line: u32, column: u32) -> (usize, usize) {
    let (start, line_end) = line_column_to_byte_range(source, line, column);
    if start >= line_end {
        return (start, line_end);
    }
    let slice = &source[start..line_end];
    let tok_len = slice
        .char_indices()
        .find(|&(i, ch)| i > 0 && !(ch.is_ascii_alphanumeric() || matches!(ch, '_' | ':' | '!')))
        .map_or(slice.len(), |(i, _)| i);
    (start, (start + tok_len).min(line_end).max(start))
}

/// Extracts the identifier/directive prefix immediately preceding `cursor` for live autocomplete.
#[must_use]
pub(super) fn completion_prefix_at_cursor(source: &str, cursor: usize) -> Option<(usize, String)> {
    let clamped = cursor.min(source.len());
    if !source.is_char_boundary(clamped) {
        return None;
    }
    let prefix_slice = &source[..clamped];
    let start = prefix_slice
        .char_indices()
        .rfind(|&(_, ch)| !(ch.is_ascii_alphanumeric() || matches!(ch, '_' | ':' | '@' | '!')))
        .map_or(0, |(idx, ch)| idx + ch.len_utf8());
    let token = &source[start..clamped];
    if token.len() < 2 {
        return None;
    }
    Some((start, token.to_string()))
}

/// Looks up Study SDK hover documentation for the token under `byte_offset`.
#[must_use]
pub(super) fn doc_at_byte_offset(
    source: &str,
    byte_offset: usize,
) -> Option<&'static StudyCompletion> {
    if byte_offset >= source.len() || !source.is_char_boundary(byte_offset) {
        return None;
    }
    let is_tok = |ch: char| ch.is_ascii_alphanumeric() || matches!(ch, '_' | ':' | '@' | '!');
    let left = source[..byte_offset]
        .char_indices()
        .rfind(|&(_, ch)| !is_tok(ch))
        .map_or(0, |(i, ch)| i + ch.len_utf8());
    let right = source[byte_offset..]
        .char_indices()
        .find(|&(_, ch)| !is_tok(ch))
        .map_or(source.len(), |(i, _)| byte_offset + i);
    let token = source.get(left..right)?;
    if token.len() < 2 {
        return None;
    }
    let normalized = token.strip_prefix("super::").unwrap_or(token);
    STUDY_COMPLETIONS
        .iter()
        .find(|c| c.trigger == normalized || c.trigger.trim_end_matches(':') == normalized)
}

fn is_rust_keyword(word: &str) -> bool {
    matches!(
        word,
        "as" | "break"
            | "const"
            | "continue"
            | "else"
            | "enum"
            | "false"
            | "fn"
            | "for"
            | "if"
            | "impl"
            | "in"
            | "let"
            | "loop"
            | "match"
            | "mod"
            | "mut"
            | "pub"
            | "ref"
            | "return"
            | "self"
            | "Self"
            | "struct"
            | "trait"
            | "true"
            | "type"
            | "use"
            | "where"
            | "while"
    )
}

fn is_rust_type(word: &str) -> bool {
    matches!(
        word,
        "bool"
            | "char"
            | "f32"
            | "f64"
            | "i8"
            | "i16"
            | "i32"
            | "i64"
            | "i128"
            | "isize"
            | "u8"
            | "u16"
            | "u32"
            | "u64"
            | "u128"
            | "usize"
            | "str"
            | "Option"
            | "Result"
            | "Some"
            | "None"
            | "Ok"
            | "Err"
            | "Vec"
            | "String"
            | "NAN"
            | "INFINITY"
            | "NEG_INFINITY"
            | "Ctx"
            | "BoxZone"
            | "Polyline"
            | "Circle"
            | "Line"
            | "LineFill"
            | "Label"
            | "Table"
            | "Color"
            | "ANCHOR_TIME"
            | "ANCHOR_LEFT"
            | "ANCHOR_RIGHT"
            | "HtfSeries"
            | "IntrabarSlice"
            | "syminfo"
            | "barstate"
            | "time_ctx"
            | "quote"
            | "book"
            | "tape"
            | "oi"
    )
}

fn push_run(runs: &mut Vec<TextRun>, len: usize, color: Hsla, base: &TextRun) {
    if len == 0 {
        return;
    }
    if let Some(last) = runs.last_mut()
        && last.color == color
    {
        last.len += len;
        return;
    }
    runs.push(TextRun {
        len,
        color,
        ..base.clone()
    });
}

fn push_line_comment_runs(
    comment_slice: &str,
    runs: &mut Vec<TextRun>,
    base: &TextRun,
    palette: RustPalette,
) {
    if let Some(at_pos) = comment_slice.find('@') {
        let rest = &comment_slice[at_pos + 1..];
        let tag_len = rest
            .bytes()
            .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
            .count();
        let tag = &rest[..tag_len];
        if matches!(
            tag,
            "input" | "request_tf" | "require" | "use" | "overlay" | "pane"
        ) {
            let colon = usize::from(rest.as_bytes().get(tag_len) == Some(&b':'));
            let directive_len = 1 + tag_len + colon;
            push_run(runs, at_pos, palette.comment, base);
            push_run(runs, directive_len, palette.sdk, base);
            push_run(
                runs,
                comment_slice.len() - at_pos - directive_len,
                palette.comment,
                base,
            );
            return;
        }
    }
    push_run(runs, comment_slice.len(), palette.comment, base);
}

fn tokenize_rust_runs(text: &str, base: &TextRun, palette: RustPalette) -> Vec<TextRun> {
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut runs = Vec::with_capacity(32);
    let mut i = 0;

    while i < len {
        // Line comment: // ... \n (highlighting Study SDK `@directive` tags)
        if bytes[i] == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
            let start = i;
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            push_line_comment_runs(&text[start..i], &mut runs, base, palette);
            continue;
        }
        // Block comment: /* ... */
        if bytes[i] == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            let start = i;
            i += 2;
            while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(len);
            push_run(&mut runs, i - start, palette.comment, base);
            continue;
        }
        // Attribute: #[...]
        if bytes[i] == b'#' && i + 1 < len && bytes[i + 1] == b'[' {
            let start = i;
            i += 2;
            let mut depth = 1usize;
            while i < len && depth > 0 {
                if bytes[i] == b'[' {
                    depth += 1;
                } else if bytes[i] == b']' {
                    depth -= 1;
                }
                i += 1;
            }
            push_run(&mut runs, i - start, palette.sdk, base);
            continue;
        }
        // String literal: "..."
        if bytes[i] == b'"' {
            let start = i;
            i += 1;
            while i < len {
                if bytes[i] == b'\\' && i + 1 < len {
                    i += 2;
                    continue;
                }
                if bytes[i] == b'"' {
                    i += 1;
                    break;
                }
                i += 1;
            }
            push_run(&mut runs, i - start, palette.string, base);
            continue;
        }
        // Number literal
        if bytes[i].is_ascii_digit() {
            let start = i;
            while i < len
                && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'.' || bytes[i] == b'_')
            {
                i += 1;
            }
            push_run(&mut runs, i - start, palette.number, base);
            continue;
        }
        // Identifier / keyword / SDK namespace / type / function / macro
        if bytes[i].is_ascii_alphabetic() || bytes[i] == b'_' {
            let start = i;
            while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let word = &text[start..i];
            if i < len && bytes[i] == b'!' {
                i += 1;
                push_run(&mut runs, i - start, palette.function, base);
                continue;
            }
            let is_call = bytes.get(i) == Some(&b'(');
            let color = if is_rust_keyword(word) {
                palette.keyword
            } else if is_study_sdk_namespace(word) {
                palette.sdk
            } else if is_rust_type(word) {
                palette.ty
            } else if is_call {
                palette.function
            } else {
                base.color
            };
            push_run(&mut runs, i - start, color, base);
            continue;
        }
        // Any other UTF-8 character (punctuation, whitespace, non-ASCII).
        let ch_len = text[i..].chars().next().map_or(1, char::len_utf8);
        push_run(&mut runs, ch_len, base.color, base);
        i += ch_len;
    }

    runs
}

/// Converts a 1-based `(line, column)` diagnostic coordinate into a UTF-8 byte range
/// covering that token/line for cursor navigation in `TextareaState`.
#[must_use]
pub(super) fn line_column_to_byte_range(source: &str, line: u32, column: u32) -> (usize, usize) {
    let target_line = line.saturating_sub(1) as usize;
    let target_col = column.saturating_sub(1) as usize;
    let mut offset = 0usize;
    for (idx, line_str) in source.split('\n').enumerate() {
        if idx == target_line {
            let clean_line = line_str.strip_suffix('\r').unwrap_or(line_str);
            let col_byte = clean_line
                .char_indices()
                .nth(target_col)
                .map_or(clean_line.len(), |(b, _)| b);
            let start = offset + col_byte;
            let end = offset + clean_line.len();
            return (start, end.max(start));
        }
        offset += line_str.len() + 1;
    }
    (source.len(), source.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rust_highlighter_preserves_exact_utf8_byte_length_and_colors_tokens() {
        for theme in [AerisTheme::dark(), AerisTheme::light()] {
            let palette = RustPalette::from_theme(&theme);
            let base = TextRun {
                len: 0,
                font: gpui::font("Inter"),
                color: gpui_color(theme.colors.text_default),
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let src = "// @input: len | int | 20 | Length — café\npub fn calculate(close: &[f64], out: &mut [f64]) {\n    let ema = super::ta::ema(close, 20);\n    let msg = format!(\"hi\");\n    out[0] = 42.5;\n}\n";
            let runs = tokenize_rust_runs(src, &base, palette);
            assert_eq!(runs.iter().map(|r| r.len).sum::<usize>(), src.len());
            assert!(runs.iter().any(|r| r.color == palette.comment));
            assert!(runs.iter().any(|r| r.color == palette.sdk));
            assert!(runs.iter().any(|r| r.color == palette.keyword));
            assert!(runs.iter().any(|r| r.color == palette.function));
            assert!(runs.iter().any(|r| r.color == palette.ty));
            assert!(runs.iter().any(|r| r.color == palette.string));
            assert!(runs.iter().any(|r| r.color == palette.number));
        }
    }

    #[test]
    fn line_column_to_byte_range_maps_diagnostic_coordinates() {
        let src = "fn a() {\n    out[0] = \"bad\";\n}\n";
        let (start, end) = line_column_to_byte_range(src, 2, 5);
        assert_eq!(&src[start..end], "out[0] = \"bad\";");
    }

    #[test]
    fn highlighter_attaches_wavy_underlines_and_completion_helpers_resolve_tokens() {
        let theme = AerisTheme::dark();
        let diags = Arc::new(Mutex::new(vec![StudyDiagnostic {
            severity: StudyDiagnosticSeverity::Error,
            line: 1,
            column: 5,
            code: Some("E0425".to_string()),
            message: "cannot find value".to_string(),
        }]));
        let hl = rust_syntax_highlighter_with_diagnostics(&theme, diags);
        let src = "let x = super::ta::ema(close, 20);";
        let base = TextRun {
            len: 0,
            font: gpui::font("Inter"),
            color: gpui_color(theme.colors.text_default),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let runs = hl(src, &base);
        assert_eq!(runs.iter().map(|r| r.len).sum::<usize>(), src.len());
        assert!(
            runs.iter().any(|r| r.underline.is_some_and(|u| u.wavy)),
            "expected wavy diagnostic underline"
        );
        let (p_start, p_tok) = completion_prefix_at_cursor("let v = ta::em", 14).unwrap();
        assert_eq!(p_start, 8);
        assert_eq!(p_tok, "ta::em");
        let doc = doc_at_byte_offset(src, 20).expect("ta::ema doc");
        assert_eq!(doc.trigger, "ta::ema");
    }
}
