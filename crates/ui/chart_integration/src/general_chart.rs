//! Lightweight GPUI host for Aeris Charts general-series curve charts (equity, drawdown).

use aeris_charts_engine::{
    AxisDimension, ChartEngine, ChartFrame, ChartTheme, ContinuousScaleType, GeneralAreaBaseline,
    GeneralAxisDomain, GeneralAxisOptions, GeneralScaleType, GeneralSeriesOptions, GeneralXyInput,
    HorizontalDomain,
};
use aeris_charts_render::draw_list::Prim;
use aeris_charts_render_gpui::backend::measure_text;
use aeris_charts_render_gpui::input::{GpuiChartInput, install_text_metrics};
use aeris_charts_render_gpui::{
    GpuiChartRenderer, GpuiFrameMetrics, PreparedAerisFrame, backend::PrepaintedChart,
};
use aeris_design_system::{
    AerisTheme, ThemeMode, TypographyRole, platform_numeric_font_stack, platform_typography,
};
use gpui::{
    App, Bounds, Context, IntoElement, MouseMoveEvent, Render, Window, canvas, div, prelude::*,
};
use num_traits::ToPrimitive;

/// Data specification for one general-series area/line chart.
#[derive(Clone, Debug, PartialEq)]
pub struct GeneralCurveSpec {
    pub series_title: String,
    pub categories: Vec<String>,
    pub values: Vec<f64>,
    pub color_hex: String,
    pub y_domain: Option<[f64; 2]>,
    pub baseline: Option<f64>,
}

/// Interactive GPUI view backed by Aeris Charts' General Charts engine (`xy_area`).
pub struct GeneralCurveChart {
    engine: ChartEngine,
    renderer: GpuiChartRenderer,
    input: GpuiChartInput,
    frame: ChartFrame,
    axis_prims: Vec<Prim>,
    built_for: (f32, f32, f32),
    dirty: bool,
    planned_frame: Option<(GpuiFrameMetrics, f32)>,
}

impl GeneralCurveChart {
    /// Creates a new General Charts curve view for the supplied data and theme.
    #[must_use]
    pub fn new(spec: &GeneralCurveSpec, theme: &AerisTheme) -> Self {
        let engine = build_general_engine(spec, theme, 480.0, 160.0, 1.0);
        Self {
            engine,
            renderer: GpuiChartRenderer::new(),
            input: GpuiChartInput::default(),
            frame: ChartFrame::default(),
            axis_prims: Vec::new(),
            built_for: (0.0, 0.0, 0.0),
            dirty: true,
            planned_frame: None,
        }
    }

    /// Replaces the plotted curve data while keeping the view alive.
    pub fn set_data(&mut self, spec: &GeneralCurveSpec, theme: &AerisTheme) {
        let (w, h, dpr) = if self.built_for.0 > 0.0 && self.built_for.1 > 0.0 {
            (
                f64::from(self.built_for.0),
                f64::from(self.built_for.1),
                f64::from(self.built_for.2.max(1.0)),
            )
        } else {
            (480.0, 160.0, 1.0)
        };
        self.engine = build_general_engine(spec, theme, w, h, dpr);
        self.dirty = true;
    }

    /// Updates the chart theme in place.
    pub fn set_theme(&mut self, theme: &AerisTheme) {
        let mode = match theme.mode {
            ThemeMode::Light => ChartTheme::Light,
            ThemeMode::Dark => ChartTheme::Dark,
        };
        self.engine.set_theme(mode);
        apply_general_platform_font(&mut self.engine);
        self.dirty = true;
    }

    fn on_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.input.mouse_move(&mut self.engine, event);
        self.dirty = true;
        cx.notify();
    }

    fn prepaint(
        &mut self,
        bounds: Bounds<gpui::Pixels>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<PrepaintedChart> {
        let width: f32 = bounds.size.width.into();
        let height: f32 = bounds.size.height.into();
        let scale_factor = window.scale_factor();
        if width <= 2.0 || height <= 2.0 {
            return None;
        }
        self.input.set_canvas_bounds(bounds);
        install_text_metrics(&mut self.engine, window);
        self.dirty |= self
            .input
            .prepare_frame_with_motion(&mut self.engine, cx.reduce_motion());
        let dimensions = (width, height, scale_factor);
        let dimensions_changed = self.built_for != dimensions;
        if dimensions_changed {
            self.built_for = dimensions;
            self.engine.css_width = f64::from(width);
            self.engine.css_height = f64::from(height);
            self.engine.dpr = f64::from(scale_factor);
            self.renderer.invalidate_caches();
        }
        if self.dirty || dimensions_changed {
            self.planned_frame = None;
            let layout = self.engine.options.get().layout.clone();
            let typography = platform_typography();
            let font_size = layout.font_size.to_f32().unwrap_or(11.0);
            let measure = |text: &str, bold: bool| {
                let weight = if bold {
                    typography.weight(TypographyRole::Emphasis)
                } else {
                    typography.weight(TypographyRole::Normal)
                };
                f64::from(
                    measure_text(window, text, &layout.font_family, font_size, weight, false).width,
                )
            };
            self.engine
                .recompute_layout_with_measure(true, measure, |_, _| 0.0);
            self.frame = self.engine.build_frame();
            let axis = self.engine.build_axis_frame(72.0, measure, |_, _| 0.0);
            self.engine
                .build_axis_primitives_into(&axis, &mut self.axis_prims);
            self.dirty = false;
        }
        let prepared = PreparedAerisFrame::from_engine(&self.frame, &self.engine)
            .with_axis(&self.axis_prims, &[]);
        crate::view::prepaint_chart(
            &mut self.renderer,
            &mut self.planned_frame,
            &prepared,
            bounds,
            window,
            cx,
        )
    }
}

impl Render for GeneralCurveChart {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let entity = cx.entity();
        let prepaint = entity.clone();
        div()
            .size_full()
            .overflow_hidden()
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .child(
                canvas(
                    move |bounds, window, cx| {
                        prepaint.update(cx, |view, cx| view.prepaint(bounds, window, cx))
                    },
                    move |_, frame, window, cx| {
                        if let Some(frame) = frame {
                            entity.update(cx, |view, cx| {
                                view.planned_frame = Some(crate::view::submit_chart(
                                    &mut view.renderer,
                                    frame,
                                    window,
                                    cx,
                                ));
                            });
                        }
                    },
                )
                .size_full(),
            )
    }
}

fn apply_general_platform_font(engine: &mut ChartEngine) {
    let options = serde_json::json!({
        "layout": {
            "fontFamily": platform_numeric_font_stack(),
            "fontWeight": platform_typography().weight(TypographyRole::Normal),
        },
    })
    .to_string();
    engine
        .apply_options(&options)
        .expect("the platform text options derived from platform.css are valid");
}

fn build_general_engine(
    spec: &GeneralCurveSpec,
    theme: &AerisTheme,
    width: f64,
    height: f64,
    dpr: f64,
) -> ChartEngine {
    let count = spec.categories.len().min(spec.values.len());
    let mut engine = ChartEngine::new_with_initial_domain(
        width,
        height,
        dpr,
        HorizontalDomain::Continuous {
            scale: ContinuousScaleType::Linear,
        },
    )
    .unwrap_or_else(|_| ChartEngine::new(width, height, dpr));
    let _ = engine.set_general_transition_duration_ms(0.0);
    engine.set_theme(match theme.mode {
        ThemeMode::Light => ChartTheme::Light,
        ThemeMode::Dark => ChartTheme::Dark,
    });
    apply_general_platform_font(&mut engine);
    let mut x = GeneralAxisOptions::new("x", 0, AxisDimension::X, GeneralScaleType::Linear);
    if count > 1 {
        x.domain = GeneralAxisDomain::Numeric([
            0.0,
            f64::from(u32::try_from(count - 1).unwrap_or(u32::MAX)),
        ]);
    }
    let _ = engine.add_general_axis(x);
    let mut y = GeneralAxisOptions::new("y", 0, AxisDimension::Y, GeneralScaleType::Linear);
    if let Some([min_y, max_y]) = spec.y_domain {
        let pad = ((max_y - min_y).abs() * 0.08).max(1e-6);
        y.domain = GeneralAxisDomain::Numeric([min_y - pad, max_y + pad]);
    }
    let _ = engine.add_general_axis(y);

    if count > 0 {
        let xs: Vec<f64> = (0..count)
            .map(|i| f64::from(u32::try_from(i).unwrap_or(u32::MAX)))
            .collect();
        if let Ok(dataset) = engine.create_general_xy_dataset(GeneralXyInput::Numeric {
            ids: None,
            x: xs,
            y: spec.values[..count].to_vec(),
            y_valid: None,
        }) {
            let mut options = GeneralSeriesOptions::xy_area(0, dataset, "x", "y");
            options.title.clone_from(&spec.series_title);
            options.color = Some(spec.color_hex.clone());
            options.line_width = 2.0;
            options.fill_opacity = 0.25;
            if let Some(base) = spec.baseline {
                options.baseline_value = Some(base);
            } else {
                options.baseline_policy = GeneralAreaBaseline::Zero;
            }
            let _ = engine.add_general_series(options);
        }
    }
    engine
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[allow(
        clippy::cast_precision_loss,
        reason = "text lengths in this fixture are tiny and exact in f64."
    )]
    fn general_curve_chart_emits_area_and_line_primitives() {
        let spec = GeneralCurveSpec {
            series_title: "Equity".to_string(),
            categories: (0..10).map(|i| i.to_string()).collect(),
            values: vec![
                10000.0, 10200.0, 9900.0, 10500.0, 10400.0, 10800.0, 11000.0, 10900.0, 11200.0,
                11500.0,
            ],
            color_hex: "#10b981".to_string(),
            y_domain: Some([9900.0, 11500.0]),
            baseline: Some(9900.0),
        };
        let mut engine = build_general_engine(&spec, &AerisTheme::dark(), 480.0, 160.0, 1.0);
        assert_eq!(engine.general_dataset_count(), 1, "dataset not created");
        engine.recompute_layout_with_measure(true, |t, _| t.len() as f64 * 7.0, |_, _| 0.0);
        let frame = engine.build_frame();
        assert!(
            !frame.panes.is_empty() && !frame.panes[0].main.is_empty(),
            "expected general chart primitives in pane 0, got: {:?}",
            frame.panes.iter().map(|p| p.main.len()).collect::<Vec<_>>()
        );

        let dd_spec = GeneralCurveSpec {
            series_title: "Drawdown %".to_string(),
            categories: (0..5).map(|i| i.to_string()).collect(),
            values: vec![0.0, -5.0, -12.0, -4.0, -20.0],
            color_hex: "#ef4444".to_string(),
            y_domain: Some([-20.0, 0.0]),
            baseline: Some(0.0),
        };
        let mut dd_engine = build_general_engine(&dd_spec, &AerisTheme::dark(), 480.0, 160.0, 1.0);
        dd_engine.recompute_layout_with_measure(true, |t, _| t.len() as f64 * 7.0, |_, _| 0.0);
        let dd_frame = dd_engine.build_frame();
        assert!(!dd_frame.panes.is_empty() && !dd_frame.panes[0].main.is_empty());
    }
}
