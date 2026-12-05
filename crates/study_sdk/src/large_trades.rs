//! Built-in Large Trades study composed purely from domain-agnostic `Circle` / sector
//! scene primitives (`StudyCircleObject`) and canonical market bars + retained trades.

use std::collections::BTreeMap;

use aeris_market_data::AggressorSide;
use aeris_market_runtime::MarketStream;

use crate::{
    BUILTIN_LARGE_TRADES_IDENTIFIER, BUILTIN_LARGE_TRADES_OUTPUT_IDENTIFIER,
    MAXIMUM_STUDY_SCENE_OBJECTS, NativeStudyProgram, NativeStudyRegistration, StudyBarField,
    StudyCircleObject, StudyColor, StudyDecimal, StudyDefinition, StudyDependency,
    StudyExecutionContext, StudyHorizontalAnchor, StudyInvalidationPolicy, StudyOutputSpec,
    StudyPaneTarget, StudyPlotKind, StudyPoint, StudyPointStyle, StudyScaleTarget, StudySdkError,
    StudySettingChoiceOption, StudySettingCondition, StudySettingControl, StudySettingPresentation,
    StudySettingSpec, StudySettingValue, StudySettings, StudyTextOverflow, StudyTextSize,
    StudyThemePalette, StudyViewportGeometry, fixed_point_to_f64,
};
use crate::{
    StudyExecutionInputs, StudyLiveMarketData, StudySceneError, StudySceneState, StudyTradeWindow,
};

pub const LARGE_TRADES_FILTER_MODE_SETTING: &str = "filter_mode";
pub const LARGE_TRADES_INTENSITY_SETTING: &str = "intensity";
pub const LARGE_TRADES_MIN_VOLUME_SETTING: &str = "min_volume";
pub const LARGE_TRADES_CLUSTER_MODE_SETTING: &str = "cluster_mode";
pub const LARGE_TRADES_CLUSTER_WINDOW_MS_SETTING: &str = "cluster_window_ms";
pub const LARGE_TRADES_SIZE_SCALE_SETTING: &str = "size_scale";
pub const LARGE_TRADES_SHOW_VOLUME_SETTING: &str = "show_volume";
pub const LARGE_TRADES_MAX_BUBBLES_SETTING: &str = "max_bubbles";
pub const LARGE_TRADES_FILL_OPACITY_SETTING: &str = "fill_opacity";
pub const LARGE_TRADES_RING_WIDTH_SETTING: &str = "ring_width";
pub const LARGE_TRADES_SPLIT_BY_SIDE_SETTING: &str = "split_by_side";

#[derive(Clone, Debug)]
struct TradeCluster {
    bar_idx: usize,
    anchor_ts_ns: i64,
    first_ts_ns: i64,
    weighted_price_sum: f64,
    total_vol: f64,
    buy_vol: f64,
    sell_vol: f64,
}

impl TradeCluster {
    fn vwap_price(&self) -> f64 {
        if self.total_vol > 0.0 {
            self.weighted_price_sum / self.total_vol
        } else {
            0.0
        }
    }
}

fn choice_spec(
    identifier: &str,
    default: &str,
    label: &str,
    description: &str,
    group: &str,
    options: &[(&str, &str)],
    visible_when: Option<StudySettingCondition>,
) -> StudySettingSpec {
    let choice_options: Vec<StudySettingChoiceOption> = options
        .iter()
        .map(|(value, title)| StudySettingChoiceOption {
            identifier: (*value).to_string(),
            label: (*title).to_string(),
        })
        .collect();
    StudySettingSpec::new(identifier, StudySettingValue::Choice(default.to_string()))
        .with_presentation(StudySettingPresentation {
            label: label.to_string(),
            description: Some(description.to_string()),
            group: Some(group.to_string()),
            control: StudySettingControl::Choice {
                options: choice_options,
            },
            visible_when,
            enabled_when: None,
        })
}

/// An integer setting's default and its allowed, stepped range.
#[derive(Clone, Copy)]
struct IntRange {
    default: i64,
    minimum: i64,
    maximum: i64,
    step: i64,
}

fn int_spec(
    identifier: &str,
    range: IntRange,
    label: &str,
    description: &str,
    group: &str,
    visible_when: Option<StudySettingCondition>,
) -> StudySettingSpec {
    StudySettingSpec::new(identifier, StudySettingValue::Integer(range.default)).with_presentation(
        StudySettingPresentation {
            label: label.to_string(),
            description: Some(description.to_string()),
            group: Some(group.to_string()),
            control: StudySettingControl::Integer {
                minimum: Some(range.minimum),
                maximum: Some(range.maximum),
                step: Some(range.step),
            },
            visible_when,
            enabled_when: None,
        },
    )
}

fn bool_spec(
    identifier: &str,
    default: bool,
    label: &str,
    description: &str,
    group: &str,
) -> StudySettingSpec {
    StudySettingSpec::new(identifier, StudySettingValue::Boolean(default)).with_presentation(
        StudySettingPresentation {
            label: label.to_string(),
            description: Some(description.to_string()),
            group: Some(group.to_string()),
            control: StudySettingControl::Boolean,
            visible_when: None,
            enabled_when: None,
        },
    )
}

#[must_use]
pub fn large_trades_setting_specs() -> Vec<StudySettingSpec> {
    let mut specs = filtering_setting_specs();
    specs.extend(presentation_setting_specs());
    specs
}

/// The Filtering settings: the filter mode and the threshold each mode uses.
fn filtering_setting_specs() -> Vec<StudySettingSpec> {
    vec![
        choice_spec(
            LARGE_TRADES_FILTER_MODE_SETTING,
            "adaptive",
            "Filter Mode",
            "Adaptive uses rolling volume statistics; Fixed uses an explicit minimum trade volume.",
            "Filtering",
            &[("adaptive", "Adaptive"), ("fixed", "Fixed")],
            None,
        ),
        choice_spec(
            LARGE_TRADES_INTENSITY_SETTING,
            "normal",
            "Sensitivity",
            "How selective the adaptive volume threshold is.",
            "Filtering",
            &[
                ("conservative", "Conservative"),
                ("normal", "Normal"),
                ("aggressive", "Aggressive"),
            ],
            Some(StudySettingCondition {
                setting_identifier: LARGE_TRADES_FILTER_MODE_SETTING.to_string(),
                equals: StudySettingValue::Choice("adaptive".to_string()),
            }),
        ),
        StudySettingSpec::new(
            LARGE_TRADES_MIN_VOLUME_SETTING,
            StudySettingValue::Decimal(StudyDecimal {
                mantissa: 50,
                scale: 0,
            }),
        )
        .with_presentation(StudySettingPresentation {
            label: "Minimum Volume".to_string(),
            description: Some("Minimum trade or cluster volume to display.".to_string()),
            group: Some("Filtering".to_string()),
            control: StudySettingControl::Decimal {
                minimum: Some(StudyDecimal {
                    mantissa: 1,
                    scale: 4,
                }),
                maximum: Some(StudyDecimal {
                    mantissa: 100_000_000,
                    scale: 0,
                }),
                step: None,
            },
            visible_when: Some(StudySettingCondition {
                setting_identifier: LARGE_TRADES_FILTER_MODE_SETTING.to_string(),
                equals: StudySettingValue::Choice("fixed".to_string()),
            }),
            enabled_when: None,
        }),
    ]
}

/// The Clustering, Display and Appearance settings, in the order the editor lists them.
fn presentation_setting_specs() -> Vec<StudySettingSpec> {
    vec![
        choice_spec(
            LARGE_TRADES_CLUSTER_MODE_SETTING,
            "per_bar",
            "Clustering",
            "Coalesce consecutive prints by bar or millisecond time window.",
            "Clustering",
            &[
                ("off", "Off"),
                ("per_bar", "Per Bar"),
                ("time_window", "Time Window"),
            ],
            None,
        ),
        int_spec(
            LARGE_TRADES_CLUSTER_WINDOW_MS_SETTING,
            IntRange {
                default: 500,
                minimum: 50,
                maximum: 60_000,
                step: 50,
            },
            "Cluster Window (ms)",
            "Maximum duration in milliseconds for grouping consecutive prints.",
            "Clustering",
            Some(StudySettingCondition {
                setting_identifier: LARGE_TRADES_CLUSTER_MODE_SETTING.to_string(),
                equals: StudySettingValue::Choice("time_window".to_string()),
            }),
        ),
        choice_spec(
            LARGE_TRADES_SIZE_SCALE_SETTING,
            "medium",
            "Bubble Size",
            "Relative screen-space radius range for displayed prints.",
            "Display",
            &[("small", "Small"), ("medium", "Medium"), ("large", "Large")],
            None,
        ),
        bool_spec(
            LARGE_TRADES_SHOW_VOLUME_SETTING,
            true,
            "Show Volume Labels",
            "Draw compact volume text inside bubbles when space permits.",
            "Display",
        ),
        int_spec(
            LARGE_TRADES_MAX_BUBBLES_SETTING,
            IntRange {
                default: 250,
                minimum: 20,
                maximum: 1000,
                step: 10,
            },
            "Max Bubbles",
            "Maximum number of largest prints rendered in the visible window.",
            "Display",
            None,
        ),
        int_spec(
            LARGE_TRADES_FILL_OPACITY_SETTING,
            IntRange {
                default: 65,
                minimum: 10,
                maximum: 100,
                step: 5,
            },
            "Fill Opacity (%)",
            "Fill opacity percentage for trade bubbles.",
            "Appearance",
            None,
        ),
        int_spec(
            LARGE_TRADES_RING_WIDTH_SETTING,
            IntRange {
                default: 2,
                minimum: 0,
                maximum: 4,
                step: 1,
            },
            "Border Width",
            "Outline stroke width in pixels around each bubble.",
            "Appearance",
            None,
        ),
        bool_spec(
            LARGE_TRADES_SPLIT_BY_SIDE_SETTING,
            true,
            "Split Buy / Sell Sectors",
            "Render mixed-side clusters as proportional buy and sell sectors.",
            "Appearance",
        ),
    ]
}

pub(crate) fn large_trades_registration(
    dependencies: Vec<StudyDependency>,
    overrides: BTreeMap<String, StudySettingValue>,
) -> Result<NativeStudyRegistration, StudySdkError> {
    if !matches!(
        dependencies.as_slice(),
        [StudyDependency::Market(input)]
            if input.streams.contains(MarketStream::Bars)
                && input.streams.contains(MarketStream::Trades)
    ) {
        return Err(StudySdkError::InvalidDependencyContract(
            BUILTIN_LARGE_TRADES_IDENTIFIER.to_string(),
        ));
    }

    let settings_spec = large_trades_setting_specs();
    let settings = StudySettings::with_overrides(&settings_spec, overrides)?;

    Ok(NativeStudyRegistration {
        definition: StudyDefinition {
            identifier: BUILTIN_LARGE_TRADES_IDENTIFIER.to_string(),
            dependencies,
            settings: settings_spec,
            outputs: vec![StudyOutputSpec {
                identifier: BUILTIN_LARGE_TRADES_OUTPUT_IDENTIFIER.to_string(),
                title: "Large Trades".to_string(),
                legend_label: Some("Large Trades".to_string()),
                plot: StudyPlotKind::Line,
                pane: StudyPaneTarget::Price,
                scale: StudyScaleTarget::Primary,
                threshold_region: None,
                point_style: StudyPointStyle::Uniform,
            }],
            invalidation: StudyInvalidationPolicy::FromFirstChanged,
        },
        settings,
        program: NativeStudyProgram::stateless(calculate_large_trades).with_chart_context(),
    })
}

fn setting_choice<'a>(settings: &'a StudySettings, key: &str, default: &'a str) -> &'a str {
    match settings.get(key) {
        Some(StudySettingValue::Choice(v)) => v.as_str(),
        _ => default,
    }
}

fn setting_int(settings: &StudySettings, key: &str, default: i64) -> i64 {
    match settings.get(key) {
        Some(StudySettingValue::Integer(v)) => *v,
        _ => default,
    }
}

fn setting_bool(settings: &StudySettings, key: &str, default: bool) -> bool {
    match settings.get(key) {
        Some(StudySettingValue::Boolean(v)) => *v,
        _ => default,
    }
}

fn setting_decimal_f64(settings: &StudySettings, key: &str, default: f64) -> f64 {
    match settings.get(key) {
        Some(StudySettingValue::Decimal(d)) => {
            fixed_point_to_f64(d.mantissa, d.scale).unwrap_or(default)
        }
        _ => default,
    }
}

fn with_alpha(color: StudyColor, alpha: u8) -> StudyColor {
    StudyColor::rgba(color.r, color.g, color.b, alpha)
}

fn format_compact_volume(vol: f64) -> String {
    if !vol.is_finite() || vol <= 0.0 {
        return "0".to_string();
    }
    if vol >= 1_000_000.0 {
        format!("{:.1}M", vol / 1_000_000.0)
    } else if vol >= 10_000.0 {
        format!("{:.0}K", vol / 1_000.0)
    } else if vol >= 1_000.0 {
        format!("{:.1}K", vol / 1_000.0)
    } else if vol >= 100.0 {
        format!("{vol:.0}")
    } else if vol >= 10.0 {
        format!("{vol:.1}")
    } else {
        format!("{vol:.2}")
    }
}

fn price_to_y(vp: StudyViewportGeometry, price: f64) -> Option<f64> {
    if !price.is_finite()
        || !vp.pane_height_px.is_finite()
        || vp.pane_height_px <= 0.0
        || !vp.price_min.is_finite()
        || !vp.price_max.is_finite()
    {
        return None;
    }
    let span = if vp.pane_height_px > 1.0 {
        vp.pane_height_px - 1.0
    } else {
        vp.pane_height_px
    };
    let map = |p: f64| -> f64 {
        if vp.is_log_scale {
            ((p + vp.log_coord_offset).max(1e-12)).log10() + f64::from(vp.log_logical_offset)
        } else {
            p
        }
    };
    let lo = map(vp.price_min);
    let hi = map(vp.price_max);
    let denom = hi - lo;
    if !denom.is_finite() || denom.abs() <= 1e-15 {
        return None;
    }
    Some(((hi - map(price)) / denom) * span)
}

fn bar_to_x(vp: StudyViewportGeometry, bar_idx: usize) -> Option<f64> {
    if !vp.bar_spacing_px.is_finite() || vp.bar_spacing_px <= 0.0 || !vp.x_bar0_px.is_finite() {
        return None;
    }
    Some(vp.x_bar0_px + count_to_f64(bar_idx) * vp.bar_spacing_px)
}

fn count_to_f64(count: usize) -> f64 {
    f64::from(u32::try_from(count).unwrap_or(u32::MAX))
}

/// The Large Trades settings that select, cluster and size bubbles, read once per pass.
struct LargeTradesOptions<'a> {
    filter_mode: &'a str,
    intensity: &'a str,
    min_volume: f64,
    cluster_mode: &'a str,
    cluster_window_ns: i64,
    size_scale: &'a str,
    max_bubbles: usize,
    style: BubbleStyle,
}

/// How accepted bubbles are drawn; owns no borrow, so drawing can take the scene mutably.
#[derive(Clone, Copy)]
struct BubbleStyle {
    show_volume: bool,
    fill_alpha: u8,
    ring_width: u8,
    split_by_side: bool,
}

impl<'a> LargeTradesOptions<'a> {
    fn read(settings: &'a StudySettings) -> Self {
        let fill_opacity =
            setting_int(settings, LARGE_TRADES_FILL_OPACITY_SETTING, 65).clamp(10, 100);
        Self {
            filter_mode: setting_choice(settings, LARGE_TRADES_FILTER_MODE_SETTING, "adaptive"),
            intensity: setting_choice(settings, LARGE_TRADES_INTENSITY_SETTING, "normal"),
            min_volume: setting_decimal_f64(settings, LARGE_TRADES_MIN_VOLUME_SETTING, 50.0),
            cluster_mode: setting_choice(settings, LARGE_TRADES_CLUSTER_MODE_SETTING, "per_bar"),
            cluster_window_ns: setting_int(settings, LARGE_TRADES_CLUSTER_WINDOW_MS_SETTING, 500)
                .max(50)
                .saturating_mul(1_000_000),
            size_scale: setting_choice(settings, LARGE_TRADES_SIZE_SCALE_SETTING, "medium"),
            max_bubbles: usize::try_from(setting_int(
                settings,
                LARGE_TRADES_MAX_BUBBLES_SETTING,
                250,
            ))
            .unwrap_or(1)
            .clamp(1, MAXIMUM_STUDY_SCENE_OBJECTS / 2),
            style: BubbleStyle {
                show_volume: setting_bool(settings, LARGE_TRADES_SHOW_VOLUME_SETTING, true),
                fill_alpha: u8::try_from((fill_opacity * 255 / 100).clamp(1, 255))
                    .unwrap_or(u8::MAX),
                ring_width: u8::try_from(
                    setting_int(settings, LARGE_TRADES_RING_WIDTH_SETTING, 2).clamp(0, 4),
                )
                .unwrap_or(0),
                split_by_side: setting_bool(settings, LARGE_TRADES_SPLIT_BY_SIDE_SETTING, true),
            },
        }
    }
}

/// Bubbles accepted for drawing, largest first, each with its pixel radius.
struct LargeTradeBubbles {
    accepted: Vec<(TradeCluster, f64)>,
    theme: StudyThemePalette,
    style: BubbleStyle,
}

fn calculate_large_trades(context: &mut StudyExecutionContext<'_>) -> Result<(), String> {
    let rows = context.split().0.timestamps().len();
    if let Some(output) = context.output(0) {
        for row in 0..rows {
            output.set(row, None)?;
        }
    }
    context.scene_mut().clear();
    let Some(bubbles) = large_trade_bubbles(&context.split().0) else {
        return Ok(());
    };
    Ok(draw_bubbles(context.scene_mut(), bubbles)?)
}

fn large_trade_bubbles(inputs: &StudyExecutionInputs<'_>) -> Option<LargeTradeBubbles> {
    let timestamps = inputs.timestamps();
    let trades = inputs
        .live_market(0)
        .and_then(StudyLiveMarketData::trades)?;
    if timestamps.is_empty() || trades.is_empty() {
        return None;
    }
    let options = LargeTradesOptions::read(inputs.settings());
    let threshold = volume_threshold(inputs, trades, &options);
    let mut clusters = cluster_trades(trades, timestamps, &options);
    let chart_ctx = inputs.chart_context();
    clusters.retain(|c| {
        c.total_vol >= threshold
            && (chart_ctx.visible_start_unix_nanos.is_none()
                || chart_ctx.contains_timestamp(c.anchor_ts_ns))
    });
    if clusters.is_empty() {
        return None;
    }
    Some(LargeTradeBubbles {
        accepted: place_bubbles(clusters, threshold, &options, chart_ctx.viewport),
        theme: chart_ctx.theme.unwrap_or_default(),
        style: options.style,
    })
}

/// Stage 1: the fixed minimum, or an adaptive threshold from the trade (or bar) volumes.
fn volume_threshold(
    inputs: &StudyExecutionInputs<'_>,
    trades_win: StudyTradeWindow<'_>,
    options: &LargeTradesOptions<'_>,
) -> f64 {
    let min_volume = options.min_volume;
    let qty_scale = trades_win.quantity_scale();
    let n = inputs.timestamps().len();
    if options.filter_mode == "fixed" {
        min_volume.max(1e-8)
    } else {
        let mut count = 0_usize;
        let mut sum = 0.0_f64;
        let mut sum_sq = 0.0_f64;
        for t in trades_win.iter() {
            if let Some(qty) = fixed_point_to_f64(t.quantity, qty_scale)
                && qty.is_finite()
                && qty > 0.0
            {
                count += 1;
                sum += qty;
                sum_sq += qty * qty;
            }
        }
        if count >= 4 {
            let mean = sum / count_to_f64(count);
            let var = (sum_sq / count_to_f64(count) - mean * mean).max(0.0);
            let std = var.sqrt();
            let k = match options.intensity {
                "conservative" => 3.0,
                "aggressive" => 1.25,
                _ => 2.0,
            };
            (mean + k * std).max(1e-8)
        } else if let Some(crate::StudyInputSeries::Market(series)) = inputs.input(0) {
            let vol_series = series.field(StudyBarField::Volume);
            let vol_scale = vol_series.scale();
            let lookback = n.min(50);
            let start = n - lookback;
            let mut b_count = 0_usize;
            let mut b_sum = 0.0_f64;
            let mut b_sq = 0.0_f64;
            for i in start..n {
                if let Some(raw_v) = vol_series.value(i)
                    && let Some(v) = fixed_point_to_f64(raw_v, vol_scale)
                    && v.is_finite()
                    && v > 0.0
                {
                    b_count += 1;
                    b_sum += v;
                    b_sq += v * v;
                }
            }
            if b_count > 0 {
                let mean = b_sum / count_to_f64(b_count);
                let var = (b_sq / count_to_f64(b_count) - mean * mean).max(0.0);
                (mean + 1.5 * var.sqrt()).max(1e-8)
            } else {
                min_volume.max(1e-8)
            }
        } else {
            min_volume.max(1e-8)
        }
    }
}

/// Stage 2: assigns each print to its bar and coalesces prints per the clustering mode.
fn cluster_trades(
    trades_win: StudyTradeWindow<'_>,
    timestamps: &[i64],
    options: &LargeTradesOptions<'_>,
) -> Vec<TradeCluster> {
    let price_scale = trades_win.price_scale();
    let qty_scale = trades_win.quantity_scale();
    let cluster_window_ns = options.cluster_window_ns;
    let n = timestamps.len();
    let mut clusters: Vec<TradeCluster> = Vec::new();
    let mut per_bar_map: BTreeMap<usize, usize> = BTreeMap::new();
    let first_bar_ts = timestamps[0];
    let last_bar_ts = timestamps[n - 1];

    for t in trades_win.iter() {
        let Some(price) = fixed_point_to_f64(t.price, price_scale) else {
            continue;
        };
        let Some(qty) = fixed_point_to_f64(t.quantity, qty_scale) else {
            continue;
        };
        if !price.is_finite() || !qty.is_finite() || qty <= 0.0 {
            continue;
        }
        let ts_ns = if t.exchange_timestamp_unix_nanos != 0 {
            t.exchange_timestamp_unix_nanos
        } else {
            t.observed_unix_nanos
        };
        if ts_ns < first_bar_ts {
            continue;
        }
        let bar_idx = if ts_ns >= last_bar_ts {
            n - 1
        } else {
            timestamps
                .partition_point(|&bar_ts| bar_ts <= ts_ns)
                .saturating_sub(1)
        };
        let anchor_ts_ns = timestamps[bar_idx];
        let (buy_add, sell_add) = match t.aggressor {
            AggressorSide::Buy => (qty, 0.0),
            AggressorSide::Sell => (0.0, qty),
            AggressorSide::Unknown => (qty * 0.5, qty * 0.5),
        };

        match options.cluster_mode {
            "off" => {
                clusters.push(TradeCluster {
                    bar_idx,
                    anchor_ts_ns,
                    first_ts_ns: ts_ns,
                    weighted_price_sum: price * qty,
                    total_vol: qty,
                    buy_vol: buy_add,
                    sell_vol: sell_add,
                });
            }
            "time_window" => {
                if let Some(last) = clusters.last_mut()
                    && ts_ns.saturating_sub(last.first_ts_ns) <= cluster_window_ns
                    && last.bar_idx == bar_idx
                {
                    last.weighted_price_sum += price * qty;
                    last.total_vol += qty;
                    last.buy_vol += buy_add;
                    last.sell_vol += sell_add;
                } else {
                    clusters.push(TradeCluster {
                        bar_idx,
                        anchor_ts_ns,
                        first_ts_ns: ts_ns,
                        weighted_price_sum: price * qty,
                        total_vol: qty,
                        buy_vol: buy_add,
                        sell_vol: sell_add,
                    });
                }
            }
            _ => {
                if let Some(&idx) = per_bar_map.get(&bar_idx) {
                    let c = &mut clusters[idx];
                    c.weighted_price_sum += price * qty;
                    c.total_vol += qty;
                    c.buy_vol += buy_add;
                    c.sell_vol += sell_add;
                } else {
                    let idx = clusters.len();
                    per_bar_map.insert(bar_idx, idx);
                    clusters.push(TradeCluster {
                        bar_idx,
                        anchor_ts_ns,
                        first_ts_ns: ts_ns,
                        weighted_price_sum: price * qty,
                        total_vol: qty,
                        buy_vol: buy_add,
                        sell_vol: sell_add,
                    });
                }
            }
        }
    }
    clusters
}

/// Stage 3: keeps the largest clusters up to the bubble limit, skipping ones that would
/// overlap an already placed bubble on screen.
fn place_bubbles(
    mut clusters: Vec<TradeCluster>,
    threshold: f64,
    options: &LargeTradesOptions<'_>,
    vp: Option<StudyViewportGeometry>,
) -> Vec<(TradeCluster, f64)> {
    let max_bubbles = options.max_bubbles;
    clusters.sort_by(|a, b| b.total_vol.total_cmp(&a.total_vol));
    let max_vol = clusters
        .first()
        .map_or(threshold, |largest| largest.total_vol.max(threshold));
    let (min_r, max_r) = match options.size_scale {
        "small" => (6.0_f64, 18.0_f64),
        "large" => (10.0_f64, 40.0_f64),
        _ => (8.0_f64, 28.0_f64),
    };

    let mut accepted: Vec<(TradeCluster, f64)> =
        Vec::with_capacity(max_bubbles.min(clusters.len()));
    let mut placed_px: Vec<(f64, f64, f64)> = Vec::new();

    for cluster in clusters {
        if accepted.len() >= max_bubbles {
            break;
        }
        let ratio = (cluster.total_vol / max_vol).clamp(0.0, 1.0).sqrt();
        let radius = min_r + (max_r - min_r) * ratio;
        if let Some(vp) = vp
            && let (Some(px), Some(py)) = (
                bar_to_x(vp, cluster.bar_idx),
                price_to_y(vp, cluster.vwap_price()),
            )
        {
            let overlaps = placed_px.iter().any(|&(ox, oy, or)| {
                let min_dist = (radius + or) * 0.55;
                (px - ox).hypot(py - oy) < min_dist
            });
            if overlaps {
                continue;
            }
            placed_px.push((px, py, radius));
        }
        accepted.push((cluster, radius));
    }
    accepted
}

/// Stage 4: draws each accepted bubble as one circle, or as buy and sell sectors.
fn draw_bubbles(
    scene: &mut StudySceneState,
    bubbles: LargeTradeBubbles,
) -> Result<(), StudySceneError> {
    let LargeTradeBubbles {
        accepted,
        theme,
        style:
            BubbleStyle {
                show_volume,
                fill_alpha,
                ring_width,
                split_by_side,
            },
    } = bubbles;
    let bull_fill = with_alpha(theme.bull, fill_alpha);
    let bear_fill = with_alpha(theme.bear, fill_alpha);
    let bull_ring = with_alpha(theme.bull, 235);
    let bear_ring = with_alpha(theme.bear, 235);

    for (cluster, radius_px) in accepted {
        let price = cluster.vwap_price();
        let label = show_volume.then(|| format_compact_volume(cluster.total_vol));
        let is_buy_dominant = cluster.buy_vol >= cluster.sell_vol;

        if split_by_side && cluster.buy_vol > 0.0 && cluster.sell_vol > 0.0 {
            let buy_frac = (cluster.buy_vol / cluster.total_vol).clamp(0.0, 1.0);
            let buy_sweep = core::f64::consts::TAU * buy_frac;
            let sell_sweep = core::f64::consts::TAU - buy_sweep;
            let start = -core::f64::consts::FRAC_PI_2;

            scene.create_circle(StudyCircleObject {
                center: StudyPoint::new(cluster.anchor_ts_ns, price),
                radius_px,
                dx_px: 0.0,
                dy_px: 0.0,
                start_angle_rad: start,
                sweep_angle_rad: buy_sweep,
                fill_color: Some(bull_fill),
                border_color: (ring_width > 0).then_some(bull_ring),
                border_width: ring_width,
                text: None,
                text_color: None,
                text_size: StudyTextSize::Small,
                x_anchor: StudyHorizontalAnchor::Time,
                text_overflow: StudyTextOverflow::Hide,
                text_auto_contrast: true,
            })?;

            let dominant_fill = if is_buy_dominant {
                bull_fill
            } else {
                bear_fill
            };
            scene.create_circle(StudyCircleObject {
                center: StudyPoint::new(cluster.anchor_ts_ns, price),
                radius_px,
                dx_px: 0.0,
                dy_px: 0.0,
                start_angle_rad: start + buy_sweep,
                sweep_angle_rad: sell_sweep,
                fill_color: Some(bear_fill),
                border_color: (ring_width > 0).then_some(bear_ring),
                border_width: ring_width,
                text: label,
                text_color: Some(dominant_fill),
                text_size: StudyTextSize::Small,
                x_anchor: StudyHorizontalAnchor::Time,
                text_overflow: StudyTextOverflow::Hide,
                text_auto_contrast: true,
            })?;
        } else {
            let (fill, ring) = if is_buy_dominant {
                (bull_fill, bull_ring)
            } else {
                (bear_fill, bear_ring)
            };
            scene.create_circle(StudyCircleObject {
                center: StudyPoint::new(cluster.anchor_ts_ns, price),
                radius_px,
                dx_px: 0.0,
                dy_px: 0.0,
                start_angle_rad: 0.0,
                sweep_angle_rad: core::f64::consts::TAU,
                fill_color: Some(fill),
                border_color: (ring_width > 0).then_some(ring),
                border_width: ring_width,
                text: label,
                text_color: None,
                text_size: StudyTextSize::Small,
                x_anchor: StudyHorizontalAnchor::Time,
                text_overflow: StudyTextOverflow::Hide,
                text_auto_contrast: true,
            })?;
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BUILTIN_LARGE_TRADES_IMPLEMENTATION_REVISION, restore_native_registration};
    use aeris_market_data::{BarPeriod, BarSeriesKey};
    use aeris_market_runtime::study::StudyMarketInput;

    fn test_series_key() -> BarSeriesKey {
        BarSeriesKey {
            provider_id: "test".to_string(),
            instrument_id: "TEST-USD".to_string(),
            entitlement_id: "default".to_string(),
            period: BarPeriod::time(60).expect("minute period"),
            definition_version: 1,
        }
    }

    #[test]
    fn restore_native_registration_builds_large_trades_with_all_11_settings() {
        let deps = vec![StudyDependency::Market(StudyMarketInput {
            series: test_series_key(),
            streams: aeris_market_runtime::StreamRequirements::BARS.with(MarketStream::Trades),
        })];
        let reg = restore_native_registration(
            BUILTIN_LARGE_TRADES_IDENTIFIER,
            BUILTIN_LARGE_TRADES_IMPLEMENTATION_REVISION,
            deps,
            BTreeMap::new(),
        )
        .expect("large trades registration");
        assert_eq!(reg.definition.identifier, BUILTIN_LARGE_TRADES_IDENTIFIER);
        assert_eq!(reg.definition.settings.len(), 11);
    }

    #[test]
    fn large_trades_rejects_bars_only_dependency() {
        let deps = vec![StudyDependency::Market(StudyMarketInput {
            series: test_series_key(),
            streams: aeris_market_runtime::StreamRequirements::BARS,
        })];
        let Err(err) = restore_native_registration(
            BUILTIN_LARGE_TRADES_IDENTIFIER,
            BUILTIN_LARGE_TRADES_IMPLEMENTATION_REVISION,
            deps,
            BTreeMap::new(),
        ) else {
            panic!("requires trades stream");
        };
        assert!(matches!(err, StudySdkError::InvalidDependencyContract(_)));
    }

    #[test]
    fn compact_volume_and_viewport_projection_work_as_expected() {
        assert_eq!(format_compact_volume(1_500_000.0), "1.5M");
        assert_eq!(format_compact_volume(12_400.0), "12K");
        assert_eq!(format_compact_volume(1_250.0), "1.2K");
        assert_eq!(format_compact_volume(80.0), "80.0");

        let vp = StudyViewportGeometry {
            pane_width_px: 800.0,
            pane_height_px: 400.0,
            dpr: 1.0,
            price_min: 100.0,
            price_max: 200.0,
            is_log_scale: false,
            bar_spacing_px: 10.0,
            x_bar0_px: 50.0,
            ..Default::default()
        };
        assert_eq!(bar_to_x(vp, 3), Some(80.0));
        let y_mid = price_to_y(vp, 150.0).expect("y_mid");
        assert!((y_mid - 199.5).abs() < 1e-6);
    }
}
