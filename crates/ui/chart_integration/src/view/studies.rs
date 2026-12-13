//! Thin GPUI integration for engine-owned external-study projections.

use super::{
    AerisChartView, ChartStudyInputRequirements, ChartStudyOutputDescriptor, ChartStudyOutputError,
};
use aeris_charts_engine::IndicatorOutputStyle;
use aeris_charts_render::color::Color;

/// One output slot within a host study.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ChartStudyOutputId {
    pub study_id: u64,
    pub output_index: usize,
}

/// Presentation of a study-owned OHLC series.
#[derive(Clone, Copy, Debug)]
pub struct ChartStudyCandleStyle<'a> {
    pub title: &'a str,
    pub pane: super::ChartStudyPaneTarget,
    pub scale: super::ChartStudyScaleTarget,
    pub as_bars: bool,
}

/// Stroke width Aeris Charts gives a study output until the host chooses one.
pub const DEFAULT_STUDY_LINE_WIDTH: u8 = 2;
/// Widest selectable study stroke, matching the chart's other line-width controls.
pub const MAXIMUM_STUDY_LINE_WIDTH: u8 = 4;

/// Right-axis value formatting requested for a study's outputs.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ChartStudyValueFormat {
    #[default]
    Default,
    Volume,
    UsdCompact,
    Percent,
    FixedDecimals(u8),
}

fn format_compact_usd(value: f64) -> Option<String> {
    if !value.is_finite() {
        return None;
    }
    let abs = value.abs();
    if abs < 0.5 {
        return Some("$0".to_string());
    }
    let sign = if value < 0.0 { "-" } else { "" };
    let formatted = if abs >= 1_000_000_000.0 {
        let b = abs / 1_000_000_000.0;
        if (b - b.round()).abs() < 0.05 {
            format!("{sign}${:.0}b", b.round())
        } else {
            format!("{sign}${b:.1}b")
        }
    } else if abs >= 1_000_000.0 {
        let m = abs / 1_000_000.0;
        if (m - m.round()).abs() < 0.05 {
            format!("{sign}${:.0}m", m.round())
        } else {
            format!("{sign}${m:.1}m")
        }
    } else if abs >= 1_000.0 {
        let k = abs / 1_000.0;
        if (k - k.round()).abs() < 0.05 {
            format!("{sign}${:.0}k", k.round())
        } else {
            format!("{sign}${k:.1}k")
        }
    } else {
        format!("{sign}${abs:.0}")
    };
    Some(formatted)
}

/// Update availability badge displayed as a green action button in a study's chart legend row.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ChartStudyUpdateBadge {
    pub installed_version: u32,
    pub latest_version: u32,
    pub publisher_name: String,
    pub updating: bool,
}

/// Host-chosen presentation of one external study, kept for outputs installed later.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) struct StudyStyle {
    line_width: Option<u8>,
    /// Per-output line-width overrides (`linewidth=N`); `None` falls back to `line_width`.
    output_line_widths: Vec<Option<u8>>,
    /// Indexed by output; `None` keeps the chart's default color for that output.
    output_colors: Vec<Option<String>>,
    value_format: ChartStudyValueFormat,
}

impl AerisChartView {
    #[must_use]
    pub fn study_output_input_requirements(
        &self,
        study_id: u64,
        output_index: usize,
    ) -> Option<ChartStudyInputRequirements> {
        self.engine
            .external_study_output_info(study_id, output_index)
            .map(|output| output.input_requirements)
    }

    #[must_use]
    pub fn study_visible(&self, study_id: u64) -> Option<bool> {
        self.engine.external_study_visible(study_id)
    }

    pub fn set_study_visible(&mut self, study_id: u64, visible: bool) -> bool {
        let changed = self.engine.set_external_study_visible(study_id, visible);
        if changed {
            self.invalidate_series_layout();
            self.mark_user_state_changed();
        }
        changed
    }

    /// Installs one generation-fenced host-computed output through Aeris Charts.
    ///
    /// # Errors
    /// Returns the engine's typed validation or bounded-resource failure without partially
    /// replacing the previously installed output.
    pub fn install_study_output(
        &mut self,
        output: ChartStudyOutputId,
        descriptor: ChartStudyOutputDescriptor<'_>,
        generation: u64,
        timestamps_unix_nanos: &[i64],
        values: &[Option<f64>],
    ) -> Result<bool, ChartStudyOutputError> {
        let ChartStudyOutputId {
            study_id,
            output_index,
        } = output;
        let created = self
            .engine
            .external_study_output_info(study_id, output_index)
            .is_none();
        let changed = self.engine.install_external_study_output(
            study_id,
            output_index,
            descriptor,
            generation,
            timestamps_unix_nanos,
            values,
        )?;
        if created {
            // The engine paints a new output in its default color; record it before any host
            // color replaces it so choosing the default again restores exactly that color.
            let default_color = self
                .engine
                .external_study_output_style(study_id, output_index)
                .and_then(|style| style.line_color);
            self.study_default_colors
                .insert((study_id, output_index), default_color);
            self.apply_study_style(study_id, output_index);
        }
        if changed {
            if created {
                self.invalidate_series_layout();
            } else {
                self.invalidate_series_frame();
            }
        }
        Ok(changed)
    }

    /// Sets the stroke width of every output of one study, including outputs installed later.
    pub fn set_study_line_width(&mut self, study_id: u64, width: u8) -> bool {
        let width = width.clamp(1, MAXIMUM_STUDY_LINE_WIDTH);
        let style = self.study_styles.entry(study_id).or_default();
        if style.line_width == Some(width) {
            return false;
        }
        style.line_width = Some(width);
        self.apply_study_styles(study_id)
    }

    /// Sets the right-axis value formatting (`Default`, `Volume`, `UsdCompact`, `Percent`) for
    /// every output of `study_id`, including outputs installed later.
    pub fn set_study_value_format(&mut self, study_id: u64, format: ChartStudyValueFormat) -> bool {
        let style = self.study_styles.entry(study_id).or_default();
        if style.value_format == format {
            return false;
        }
        style.value_format = format;
        self.apply_study_styles(study_id)
    }

    /// Sets each output's line color by output index, including outputs installed later. `None`,
    /// a missing entry, or a color the chart cannot parse keeps the chart's default color.
    pub fn set_study_output_colors(&mut self, study_id: u64, colors: &[Option<String>]) -> bool {
        let colors = colors
            .iter()
            .map(|color| {
                color
                    .as_ref()
                    .filter(|color| Color::parse_css(color).is_some())
                    .cloned()
            })
            .collect::<Vec<_>>();
        let style = self.study_styles.entry(study_id).or_default();
        if style.output_colors == colors {
            return false;
        }
        style.output_colors = colors;
        self.apply_study_styles(study_id)
    }

    /// Sets per-point packed `0xRRGGBBAA` colors (`0` = default) on one external study output.
    pub fn set_study_output_point_colors(
        &mut self,
        study_id: u64,
        output_index: usize,
        packed_rgba: Option<Vec<u32>>,
    ) -> bool {
        let Some(info) = self
            .engine
            .external_study_output_info(study_id, output_index)
        else {
            return false;
        };
        let changed = self
            .engine
            .set_series_point_colors(info.series_id, packed_rgba, None, None);
        if changed {
            self.invalidate_series_frame();
        }
        changed
    }

    /// Toggles point markers (circles) on one external study output.
    pub fn set_study_output_point_markers(
        &mut self,
        study_id: u64,
        output_index: usize,
        point_markers: bool,
    ) -> bool {
        let Some(current) = self
            .engine
            .external_study_output_style(study_id, output_index)
        else {
            return false;
        };
        if current.point_markers == point_markers {
            return false;
        }
        let desired = IndicatorOutputStyle {
            point_markers,
            ..current
        };
        let changed = self
            .engine
            .set_external_study_output_style(study_id, output_index, desired);
        if changed {
            self.invalidate_series_frame();
        }
        changed
    }

    /// Applies sparse `(timestamp_unix_nanos, packed_0xRRGGBBAA)` candle color overrides onto the
    /// chart's primary price series. Passing an empty slice clears all overrides.
    pub fn set_study_bar_colors(&mut self, bar_colors: &[(i64, u32)]) -> bool {
        let Some(series_id) = self.primary_series_id_on_scale(0, super::PriceScaleTarget::Right)
        else {
            return false;
        };
        let packed_rgba = if bar_colors.is_empty() {
            None
        } else {
            let lookup: std::collections::HashMap<i64, u32> = bar_colors
                .iter()
                .copied()
                .filter(|&(_, c)| c != 0)
                .collect();
            if lookup.is_empty() {
                None
            } else {
                let data = self.engine.series_data(series_id);
                let packed = data
                    .iter()
                    .map(|point| {
                        lookup
                            .get(&point.time.saturating_mul(1_000_000_000))
                            .copied()
                            .unwrap_or(0)
                    })
                    .collect::<Vec<_>>();
                Some(packed)
            }
        };
        let changed = self.engine.set_series_point_colors(
            series_id,
            packed_rgba.clone(),
            packed_rgba.clone(),
            packed_rgba,
        );
        if changed {
            self.invalidate_series_frame();
        }
        changed
    }

    /// The color one output paints its line with.
    #[must_use]
    pub fn study_output_color(&self, study_id: u64, output_index: usize) -> Option<String> {
        self.engine
            .external_study_output_style(study_id, output_index)
            .and_then(|style| style.line_color)
    }

    /// The color Aeris Charts gave one output before any host color.
    #[must_use]
    pub fn study_output_default_color(&self, study_id: u64, output_index: usize) -> Option<String> {
        self.study_default_colors
            .get(&(study_id, output_index))
            .cloned()
            .flatten()
    }

    /// Restores every study's host-chosen style after the engine restyles its series.
    pub(super) fn reapply_study_styles(&mut self) {
        for output in self.engine.external_study_outputs() {
            self.apply_study_style(output.study_id, output.output_index);
        }
    }

    #[must_use]
    pub fn study_line_width(&self, study_id: u64) -> u8 {
        self.study_styles
            .get(&study_id)
            .and_then(|style| style.line_width)
            .unwrap_or(DEFAULT_STUDY_LINE_WIDTH)
    }

    #[must_use]
    pub fn study_update_badge(&self, study_id: u64) -> Option<&ChartStudyUpdateBadge> {
        self.study_update_badges.get(&study_id)
    }

    /// Sets or clears the green update button badge shown in `study_id`'s indicator legend row.
    pub fn set_study_update_badge(
        &mut self,
        study_id: u64,
        badge: Option<ChartStudyUpdateBadge>,
    ) -> bool {
        let changed = match badge {
            Some(next) => {
                if self.study_update_badges.get(&study_id) == Some(&next) {
                    false
                } else {
                    self.study_update_badges.insert(study_id, next);
                    true
                }
            }
            None => self.study_update_badges.remove(&study_id).is_some(),
        };
        if changed {
            self.invalidate_series_frame();
        }
        changed
    }

    pub fn remove_study_outputs(&mut self, study_ids: &[u64]) -> bool {
        for study_id in study_ids {
            self.study_styles.remove(study_id);
            self.study_update_badges.remove(study_id);
        }
        self.study_default_colors
            .retain(|(study_id, _), _| !study_ids.contains(study_id));
        let changed = self.engine.remove_external_studies(study_ids);
        if changed {
            self.invalidate_series_layout();
        }
        changed
    }

    /// Applies one transactional batch of study-owned semantic scene deltas through Aeris Charts.
    ///
    /// # Errors
    /// Returns the engine's typed validation or bounded-capacity error without partial mutation.
    pub fn apply_study_scene_deltas(
        &mut self,
        study_id: u64,
        deltas: &[super::ChartStudySceneDelta],
    ) -> Result<bool, ChartStudyOutputError> {
        let changed = self
            .engine
            .apply_external_study_scene_deltas(study_id, deltas)?;
        if changed {
            self.invalidate_series_frame();
        }
        Ok(changed)
    }

    /// Returns all currently committed study-owned scene objects for `study_id`.
    #[must_use]
    pub fn study_scene_objects(&self, study_id: u64) -> Vec<(u64, &super::ChartStudySceneObject)> {
        self.engine.external_study_scene_objects(study_id)
    }

    /// Sets a per-output line width override (`linewidth=N`) on an installed external study output.
    pub fn set_study_output_line_width(
        &mut self,
        study_id: u64,
        output_index: usize,
        width: Option<u8>,
    ) -> bool {
        let style = self.study_styles.entry(study_id).or_default();
        if style.output_line_widths.len() <= output_index {
            style.output_line_widths.resize(output_index + 1, None);
        }
        if style.output_line_widths[output_index] == width {
            return false;
        }
        style.output_line_widths[output_index] = width;
        let changed = self.apply_study_style(study_id, output_index);
        if changed {
            self.invalidate_series_frame();
        }
        changed
    }

    /// Sets per-output presentation refinements (`line_style`, `bar_offset`, `histbase`, `precision`,
    /// `price_line_visible`, `last_value_visible`) on an installed external study output.
    pub fn set_study_output_presentation(
        &mut self,
        study_id: u64,
        output_index: usize,
        presentation: super::ChartStudyOutputPresentation,
    ) -> bool {
        let changed = self.engine.set_external_study_output_presentation(
            study_id,
            output_index,
            presentation,
        );
        if changed {
            self.invalidate_series_frame();
        }
        changed
    }

    /// Installs or updates a study-owned custom OHLC candlestick or bar series (`plotcandle` / `plotbar`).
    ///
    /// # Errors
    /// Returns the engine's typed validation or bounded-capacity error without partial mutation.
    pub fn set_study_candles(
        &mut self,
        output: ChartStudyOutputId,
        style: ChartStudyCandleStyle<'_>,
        generation: u64,
        candles: &[super::ChartStudyCandleBar],
    ) -> Result<bool, ChartStudyOutputError> {
        let ChartStudyOutputId {
            study_id,
            output_index,
        } = output;
        let created = self
            .engine
            .external_study_output_info(study_id, output_index)
            .is_none();
        let changed = self.engine.set_external_study_candles(
            study_id,
            output_index,
            style.title,
            style.pane,
            style.scale,
            style.as_bars,
            generation,
            candles,
        )?;
        if created {
            self.apply_study_style(study_id, output_index);
        }
        if changed {
            if created {
                self.invalidate_series_layout();
            } else {
                self.invalidate_series_frame();
            }
        }
        Ok(changed)
    }

    /// Sets or clears study-owned background tints, horizontal levels, and fill-between-series
    /// bands through Aeris Charts.
    ///
    /// # Errors
    /// Returns the engine's typed validation or bounded-capacity error without partial mutation.
    pub fn set_study_overlay(
        &mut self,
        study_id: u64,
        background_colors: Vec<(i64, u32)>,
        levels: Vec<super::ChartStudyLevel>,
        fills: Vec<super::ChartStudyFill>,
    ) -> Result<bool, ChartStudyOutputError> {
        let changed =
            self.engine
                .set_external_study_overlay(study_id, background_colors, levels, fills)?;
        if changed {
            self.invalidate_series_frame();
        }
        Ok(changed)
    }

    fn apply_study_styles(&mut self, study_id: u64) -> bool {
        let outputs = self
            .engine
            .external_study_outputs()
            .into_iter()
            .filter(|output| output.study_id == study_id)
            .map(|output| output.output_index)
            .collect::<Vec<_>>();
        let mut changed = false;
        for output_index in outputs {
            changed |= self.apply_study_style(study_id, output_index);
        }
        if changed {
            self.invalidate_series_frame();
        }
        changed
    }

    /// Writes the host width and color onto one output through the engine's style API,
    /// leaving visibility and every other style field as the engine holds them.
    fn apply_study_style(&mut self, study_id: u64, output_index: usize) -> bool {
        let Some(current) = self
            .engine
            .external_study_output_style(study_id, output_index)
        else {
            return false;
        };
        let style = self.study_styles.get(&study_id);
        let line_width = style
            .and_then(|style| {
                style
                    .output_line_widths
                    .get(output_index)
                    .copied()
                    .flatten()
            })
            .or_else(|| style.and_then(|style| style.line_width))
            .map(f64::from)
            .or(current.line_width);
        let line_color = style
            .and_then(|style| style.output_colors.get(output_index).cloned().flatten())
            .or_else(|| self.study_output_default_color(study_id, output_index))
            .or_else(|| current.line_color.clone());
        let desired = IndicatorOutputStyle {
            line_width,
            line_color,
            ..current.clone()
        };
        let mut changed = desired != current
            && self
                .engine
                .set_external_study_output_style(study_id, output_index, desired);
        let value_format = self
            .study_styles
            .get(&study_id)
            .map_or_default(|s| s.value_format);
        if value_format != ChartStudyValueFormat::Default
            && let Some(info) = self
                .engine
                .external_study_output_info(study_id, output_index)
        {
            changed |= match value_format {
                ChartStudyValueFormat::Default => false,
                ChartStudyValueFormat::Volume => self.engine.series_apply_price_format_json(
                    info.series_id,
                    r#"{"type":"volume","precision":1}"#,
                ),
                ChartStudyValueFormat::Percent => self.engine.series_apply_price_format_json(
                    info.series_id,
                    r#"{"type":"percent","precision":2}"#,
                ),
                ChartStudyValueFormat::UsdCompact => self
                    .engine
                    .set_series_price_formatter(info.series_id, Box::new(format_compact_usd)),
                ChartStudyValueFormat::FixedDecimals(decimals) => {
                    let dec = decimals.min(8);
                    let min_move = 10_f64.powi(-i32::from(dec));
                    let json =
                        format!(r#"{{"type":"price","precision":{dec},"min_move":{min_move}}}"#);
                    self.engine
                        .series_apply_price_format_json(info.series_id, &json)
                }
            };
        }
        changed
    }
}
