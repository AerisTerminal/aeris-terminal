use super::super::{
    ChartAppearanceColor, ChartAppearanceSettings, ChartAxisAppearance, ChartIndicator,
    ChartIndicatorState, ChartInterval, ChartLegendOptions, ChartStudyInputRequirements,
    ChartStudyInputStream, ChartStudyPaneTarget, ChartStudyPlotKind, ChartStudyPointStyle,
    ChartStudyScaleTarget, ChartStudyThresholdRegion, FootprintDisplayMode, MarketStream,
    OrderFlowSettings, RejectedSavedPresentation, SessionProfileKind, SessionProfileSettings,
    SessionVolumeProfileSettings, StreamRequirements, StudyPaneTarget, StudyPlotKind,
    StudyPointStyle, StudyScaleTarget, StudyThresholdRegion, ToPrimitive, TpoCells, TpoSettings,
    VolumeAverageKind, VolumeAverageSettings, VolumePlacement, VolumeSettings,
    WorkspaceChartAppearanceState, WorkspaceChartIndicatorState, WorkspaceChartLegendState,
    WorkspaceChartState, WorkspaceOrderFlowSettingsState, WorkspaceSessionProfileState,
    WorkspaceVolumeSettingsState,
};
use aeris_localization::{tr, workspace};

/// Saved legend switches, or the default legend when an older workspace has none: everything on,
/// its indicator rows unfolded.
pub(in crate::desktop) fn restored_chart_legend(
    legend: Option<WorkspaceChartLegendState>,
) -> ChartLegendOptions {
    let legend = legend.unwrap_or_default();
    ChartLegendOptions {
        symbol: legend.show_symbol.unwrap_or(true),
        symbol_values: legend.show_symbol_values.unwrap_or(true),
        symbol_logo: legend.show_symbol_logo.unwrap_or(true),
        indicators: legend.show_indicators.unwrap_or(true),
        indicator_values: legend.show_indicator_values.unwrap_or(true),
        indicators_collapsed: legend.indicators_collapsed.unwrap_or(false),
    }
}

pub(in crate::desktop) fn persisted_chart_appearance(
    appearance: &ChartAppearanceSettings,
    axis: &ChartAxisAppearance,
) -> WorkspaceChartAppearanceState {
    WorkspaceChartAppearanceState {
        grid_visible: appearance.grid_visible,
        grid_color: persisted_appearance_color(&appearance.grid_color),
        grid_style: u32::from(appearance.grid_style),
        crosshair_color: persisted_appearance_color(&appearance.crosshair_color),
        crosshair_width: u32::from(appearance.crosshair_width),
        crosshair_style: u32::from(appearance.crosshair_style),
        up_color: persisted_appearance_color(&appearance.up_color),
        down_color: persisted_appearance_color(&appearance.down_color),
        wick_up_color: persisted_appearance_color(&appearance.wick_up_color),
        wick_down_color: persisted_appearance_color(&appearance.wick_down_color),
        border_up_color: persisted_appearance_color(&appearance.border_up_color),
        border_down_color: persisted_appearance_color(&appearance.border_down_color),
        wick_visible: appearance.wick_visible,
        border_visible: appearance.border_visible,
        open_visible: appearance.open_visible,
        thin_bars: appearance.thin_bars,
        line_color: persisted_appearance_color(&appearance.line_color),
        line_width: u32::from(appearance.line_width),
        line_style: u32::from(appearance.line_style),
        area_top_color: persisted_appearance_color(&appearance.area_top_color),
        area_bottom_color: persisted_appearance_color(&appearance.area_bottom_color),
        baseline_top_color: persisted_appearance_color(&appearance.baseline_top_color),
        baseline_bottom_color: persisted_appearance_color(&appearance.baseline_bottom_color),
        background_color: persisted_appearance_color(&appearance.background_color),
        text_color: persisted_appearance_color(&appearance.text_color),
        crosshair_style_custom: Some(
            appearance.crosshair_style != ChartAppearanceSettings::default().crosshair_style,
        ),
        axis_border_color: persisted_appearance_color(&axis.border_color),
        axis_text_color: persisted_appearance_color(&axis.text_color),
        axis_borders_visible: Some(axis.border_visible),
    }
}

/// The dashed style Aeris Charts drew the crosshair with by default when layouts were saved
/// without style provenance; those layouts stored it as a plain number.
const LEGACY_DEFAULT_CROSSHAIR_STYLE: u8 = 2;

/// A style the user chose survives; one that only recorded the chart default, including the
/// former dashed default in a legacy layout, follows the current default.
fn restored_crosshair_style(stored: u8, custom: Option<bool>) -> u8 {
    let custom = custom.unwrap_or(stored != LEGACY_DEFAULT_CROSSHAIR_STYLE);
    if custom {
        stored
    } else {
        ChartAppearanceSettings::default().crosshair_style
    }
}

pub(in crate::desktop) fn restored_chart_appearance(
    appearance: &WorkspaceChartAppearanceState,
) -> Option<ChartAppearanceSettings> {
    let grid_style = u8::try_from(appearance.grid_style).ok()?.min(4);
    let crosshair_width = u8::try_from(appearance.crosshair_width).ok()?.clamp(1, 4);
    let crosshair_style = restored_crosshair_style(
        u8::try_from(appearance.crosshair_style).ok()?.min(4),
        appearance.crosshair_style_custom,
    );
    let line_width = u8::try_from(appearance.line_width).ok()?.clamp(1, 4);
    let line_style = u8::try_from(appearance.line_style).ok()?.min(4);
    Some(ChartAppearanceSettings {
        background_color: restored_theme_color(&appearance.background_color),
        text_color: restored_theme_color(&appearance.text_color),
        grid_visible: appearance.grid_visible,
        grid_color: restored_theme_color(&appearance.grid_color),
        grid_style,
        crosshair_color: restored_theme_color(&appearance.crosshair_color),
        crosshair_width,
        crosshair_style,
        up_color: restored_theme_color(&appearance.up_color),
        down_color: restored_theme_color(&appearance.down_color),
        wick_up_color: restored_theme_color(&appearance.wick_up_color),
        wick_down_color: restored_theme_color(&appearance.wick_down_color),
        border_up_color: restored_theme_color(&appearance.border_up_color),
        border_down_color: restored_theme_color(&appearance.border_down_color),
        wick_visible: appearance.wick_visible,
        border_visible: appearance.border_visible,
        open_visible: appearance.open_visible,
        thin_bars: appearance.thin_bars,
        line_color: restored_theme_color(&appearance.line_color),
        line_width,
        line_style,
        area_top_color: restored_theme_color(&appearance.area_top_color),
        area_bottom_color: restored_theme_color(&appearance.area_bottom_color),
        baseline_top_color: restored_theme_color(&appearance.baseline_top_color),
        baseline_bottom_color: restored_theme_color(&appearance.baseline_bottom_color),
    })
}

pub(in crate::desktop) fn restored_chart_axis(
    appearance: &WorkspaceChartAppearanceState,
) -> ChartAxisAppearance {
    ChartAxisAppearance {
        border_color: restored_theme_color(&appearance.axis_border_color),
        text_color: restored_theme_color(&appearance.axis_text_color),
        border_visible: appearance
            .axis_borders_visible
            .unwrap_or(ChartAxisAppearance::default().border_visible),
    }
}

/// Durable marker for an appearance color that follows the active chart theme.
pub(in crate::desktop) const THEME_APPEARANCE_COLOR: &str = "theme";

fn persisted_appearance_color(color: &ChartAppearanceColor) -> String {
    match color {
        ChartAppearanceColor::Theme => THEME_APPEARANCE_COLOR.to_string(),
        ChartAppearanceColor::Custom(color) => color.clone(),
    }
}

/// A stored appearance color: schema 3 documents carry provenance (the theme marker or an
/// empty value follows the theme), and the migration chain canonicalizes every older document
/// before restore.
fn restored_theme_color(color: &str) -> ChartAppearanceColor {
    if color.is_empty() || color == THEME_APPEARANCE_COLOR {
        ChartAppearanceColor::Theme
    } else {
        ChartAppearanceColor::Custom(color.to_string())
    }
}

pub(super) fn parse_volume_average_length(text: &str) -> Result<u16, String> {
    text.trim()
        .parse::<u16>()
        .ok()
        .filter(|length| VolumeSettings::AVERAGE_LENGTHS.contains(length))
        .ok_or_else(|| {
            tr!(
                workspace::LENGTH_RANGE_INVALID,
                min = *VolumeSettings::AVERAGE_LENGTHS.start(),
                max = *VolumeSettings::AVERAGE_LENGTHS.end()
            )
        })
}

/// Display-mode numbers are stable. The first three keep the meaning of the released bid/ask,
/// total and delta modes; the retired ladder, imbalance and histogram modes restore as the bid/ask
/// profile.
pub(super) fn persisted_order_flow_settings(
    settings: OrderFlowSettings,
) -> WorkspaceOrderFlowSettingsState {
    WorkspaceOrderFlowSettingsState {
        display_mode: match settings.display_mode {
            FootprintDisplayMode::BidAskProfile => 0,
            FootprintDisplayMode::VolumeProfile => 1,
            FootprintDisplayMode::DeltaProfile => 2,
            FootprintDisplayMode::DeltaVolumeSplit => 3,
            FootprintDisplayMode::BidAskBox => 4,
            FootprintDisplayMode::VolumeBox => 5,
        },
        ticks_per_row: settings.ticks_per_row,
        show_naked_pocs: settings.footprint_extensions.show_naked_pocs,
        show_stacked_imbalance_zones: settings.footprint_extensions.show_stacked_imbalance_zones,
        show_unfinished_auctions: settings.footprint_extensions.show_unfinished_auctions,
        show_extended_summary: settings.show_extended_summary,
        live_only: settings.live_only,
        ..WorkspaceOrderFlowSettingsState::default()
    }
}

/// The footprint settings of a saved document. Options of removed features (big trades, book on
/// chart, heatmap, open interest, liquidations, cumulative delta and delta histogram) stay
/// decoded in the document and are ignored.
pub(super) fn restored_order_flow_settings(
    settings: &WorkspaceOrderFlowSettingsState,
) -> Option<OrderFlowSettings> {
    let display_mode = match settings.display_mode {
        0 | 6 => FootprintDisplayMode::BidAskProfile,
        1 => FootprintDisplayMode::VolumeProfile,
        2 => FootprintDisplayMode::DeltaProfile,
        3 => FootprintDisplayMode::DeltaVolumeSplit,
        4 => FootprintDisplayMode::BidAskBox,
        5 => FootprintDisplayMode::VolumeBox,
        _ => return None,
    };
    let mut restored = OrderFlowSettings {
        display_mode,
        ticks_per_row: settings.ticks_per_row,
        show_extended_summary: settings.show_extended_summary,
        live_only: settings.live_only,
        ..OrderFlowSettings::default()
    };
    let extensions = &mut restored.footprint_extensions;
    extensions.show_naked_pocs = settings.show_naked_pocs;
    extensions.show_stacked_imbalance_zones = settings.show_stacked_imbalance_zones;
    extensions.show_unfinished_auctions = settings.show_unfinished_auctions;
    Some(restored)
}

impl RejectedSavedPresentation {
    pub(super) fn of(state: &WorkspaceChartState) -> Self {
        Self {
            appearance: state
                .appearance
                .as_ref()
                .is_some_and(|appearance| restored_chart_appearance(appearance).is_none()),
            order_flow: state
                .order_flow
                .as_ref()
                .is_some_and(|settings| restored_order_flow_settings(settings).is_none()),
        }
    }

    pub(super) const fn any(self) -> bool {
        self.appearance || self.order_flow
    }
}

pub(super) const fn chart_study_plot(plot: StudyPlotKind) -> ChartStudyPlotKind {
    match plot {
        StudyPlotKind::Line => ChartStudyPlotKind::Line,
        StudyPlotKind::LineWithBreaks => ChartStudyPlotKind::LineWithBreaks,
        StudyPlotKind::StepLine => ChartStudyPlotKind::StepLine,
        StudyPlotKind::Histogram => ChartStudyPlotKind::Histogram,
        StudyPlotKind::Columns => ChartStudyPlotKind::Columns,
        StudyPlotKind::Area => ChartStudyPlotKind::Area,
        StudyPlotKind::Circles => ChartStudyPlotKind::Circles,
        StudyPlotKind::Cross => ChartStudyPlotKind::Cross,
    }
}

pub(super) const fn chart_study_line_style(
    style: aeris_market_runtime::study::StudyLineStyle,
) -> aeris_chart_integration::ChartStudyLineStyle {
    match style {
        aeris_market_runtime::study::StudyLineStyle::Solid => {
            aeris_chart_integration::ChartStudyLineStyle::Solid
        }
        aeris_market_runtime::study::StudyLineStyle::Dashed => {
            aeris_chart_integration::ChartStudyLineStyle::Dashed
        }
        aeris_market_runtime::study::StudyLineStyle::Dotted => {
            aeris_chart_integration::ChartStudyLineStyle::Dotted
        }
    }
}

const fn chart_study_text_align(
    align: aeris_market_runtime::study::StudyTextAlign,
) -> aeris_chart_integration::ChartStudyTextAlign {
    match align {
        aeris_market_runtime::study::StudyTextAlign::Left => {
            aeris_chart_integration::ChartStudyTextAlign::Left
        }
        aeris_market_runtime::study::StudyTextAlign::Center => {
            aeris_chart_integration::ChartStudyTextAlign::Center
        }
        aeris_market_runtime::study::StudyTextAlign::Right => {
            aeris_chart_integration::ChartStudyTextAlign::Right
        }
    }
}

const fn chart_study_text_valign(
    valign: aeris_market_runtime::study::StudyTextVAlign,
) -> aeris_chart_integration::ChartStudyTextVAlign {
    match valign {
        aeris_market_runtime::study::StudyTextVAlign::Top => {
            aeris_chart_integration::ChartStudyTextVAlign::Top
        }
        aeris_market_runtime::study::StudyTextVAlign::Middle => {
            aeris_chart_integration::ChartStudyTextVAlign::Middle
        }
        aeris_market_runtime::study::StudyTextVAlign::Bottom => {
            aeris_chart_integration::ChartStudyTextVAlign::Bottom
        }
    }
}

const fn chart_study_text_size(
    size: aeris_market_runtime::study::StudyTextSize,
) -> aeris_chart_integration::ChartStudyTextSize {
    match size {
        aeris_market_runtime::study::StudyTextSize::Tiny => {
            aeris_chart_integration::ChartStudyTextSize::Tiny
        }
        aeris_market_runtime::study::StudyTextSize::Small => {
            aeris_chart_integration::ChartStudyTextSize::Small
        }
        aeris_market_runtime::study::StudyTextSize::Normal => {
            aeris_chart_integration::ChartStudyTextSize::Normal
        }
        aeris_market_runtime::study::StudyTextSize::Large
        | aeris_market_runtime::study::StudyTextSize::Huge => {
            aeris_chart_integration::ChartStudyTextSize::Large
        }
    }
}

#[allow(clippy::too_many_lines)]
pub(super) fn chart_study_scene_deltas(
    deltas: &[aeris_market_runtime::study::StudySceneDelta],
) -> Vec<aeris_chart_integration::ChartStudySceneDelta> {
    use aeris_chart_integration::{
        ChartStudyHorizontalAnchor, ChartStudyLabelPlacement, ChartStudyLabelShape,
        ChartStudySceneBox, ChartStudySceneDelta, ChartStudySceneLabel, ChartStudySceneLine,
        ChartStudySceneLineFill, ChartStudySceneObject, ChartStudyScenePolyline,
        ChartStudySceneTable, ChartStudySceneTableCell, ChartStudyTablePosition,
    };
    use aeris_market_runtime::study::{
        StudyHorizontalAnchor, StudyLabelStyle, StudyLineExtend, StudySceneDelta, StudySceneObject,
        StudyTablePosition,
    };

    let convert_anchor = |anchor: StudyHorizontalAnchor| match anchor {
        StudyHorizontalAnchor::Time => ChartStudyHorizontalAnchor::Time,
        StudyHorizontalAnchor::LeftEdgePx => ChartStudyHorizontalAnchor::LeftEdgePx,
        StudyHorizontalAnchor::RightEdgePx => ChartStudyHorizontalAnchor::RightEdgePx,
    };

    let convert_object = |object: &StudySceneObject| -> Option<ChartStudySceneObject> {
        match object {
            StudySceneObject::Line(line) => {
                Some(ChartStudySceneObject::Line(ChartStudySceneLine {
                    x1_unix_nanos: line.start.timestamp_unix_nanos,
                    y1: line.start.price,
                    x2_unix_nanos: line.end.timestamp_unix_nanos,
                    y2: line.end.price,
                    color_rgba: line.color.to_rgba_u32(),
                    width: line.width,
                    style: chart_study_line_style(line.style),
                    extend_left: matches!(
                        line.extend,
                        StudyLineExtend::Left | StudyLineExtend::Both
                    ),
                    extend_right: matches!(
                        line.extend,
                        StudyLineExtend::Right | StudyLineExtend::Both
                    ),
                    x_anchor: convert_anchor(line.x_anchor),
                }))
            }
            StudySceneObject::LineFill(fill) => {
                Some(ChartStudySceneObject::LineFill(ChartStudySceneLineFill {
                    first_object_id: fill.first_line.0,
                    second_object_id: fill.second_line.0,
                    color_rgba: fill.color.to_rgba_u32(),
                }))
            }
            StudySceneObject::Box(rect) => Some(ChartStudySceneObject::Box(ChartStudySceneBox {
                left_unix_nanos: rect.top_left.timestamp_unix_nanos,
                top: rect.top_left.price,
                right_unix_nanos: rect.bottom_right.timestamp_unix_nanos,
                bottom: rect.bottom_right.price,
                border_color_rgba: Some(rect.border_color.to_rgba_u32()),
                fill_color_rgba: rect
                    .fill_color
                    .map(aeris_market_runtime::study::StudyColor::to_rgba_u32),
                border_width: rect.border_width,
                border_style: chart_study_line_style(rect.border_style),
                extend_left: matches!(rect.extend, StudyLineExtend::Left | StudyLineExtend::Both),
                extend_right: matches!(rect.extend, StudyLineExtend::Right | StudyLineExtend::Both),
                text: rect.text.clone(),
                text_color_rgba: rect
                    .text_color
                    .map(aeris_market_runtime::study::StudyColor::to_rgba_u32),
                text_halign: chart_study_text_align(rect.text_halign),
                text_valign: chart_study_text_valign(rect.text_valign),
                text_size: chart_study_text_size(rect.text_size),
                text_overflow: match rect.text_overflow {
                    aeris_market_runtime::study::StudyTextOverflow::Visible => {
                        aeris_chart_integration::ChartStudyTextOverflow::Visible
                    }
                    aeris_market_runtime::study::StudyTextOverflow::Clip => {
                        aeris_chart_integration::ChartStudyTextOverflow::Clip
                    }
                    aeris_market_runtime::study::StudyTextOverflow::Hide => {
                        aeris_chart_integration::ChartStudyTextOverflow::Hide
                    }
                },
                text_padding: Some(f64::from(rect.text_padding_millipx.max(0)) / 1000.0),
                text_auto_contrast: rect.text_auto_contrast,
                x_anchor: convert_anchor(rect.x_anchor),
            })),
            StudySceneObject::Polyline(poly) => {
                Some(ChartStudySceneObject::Polyline(ChartStudyScenePolyline {
                    points: poly
                        .points
                        .iter()
                        .map(|pt| (pt.timestamp_unix_nanos, pt.price))
                        .collect(),
                    closed: poly.closed,
                    line_color_rgba: poly.color.to_rgba_u32(),
                    fill_color_rgba: poly
                        .fill_color
                        .map(aeris_market_runtime::study::StudyColor::to_rgba_u32),
                    width: poly.width,
                    style: chart_study_line_style(poly.style),
                    x_anchor: convert_anchor(poly.x_anchor),
                }))
            }
            StudySceneObject::Circle(circle) => Some(ChartStudySceneObject::Circle(
                aeris_chart_integration::ChartStudySceneCircle {
                    x_unix_nanos: circle.center.timestamp_unix_nanos,
                    y: circle.center.price,
                    radius_px: circle.radius_px,
                    dx_px: circle.dx_px,
                    dy_px: circle.dy_px,
                    start_angle_rad: circle.start_angle_rad,
                    sweep_angle_rad: circle.sweep_angle_rad,
                    fill_color_rgba: circle
                        .fill_color
                        .map(aeris_market_runtime::study::StudyColor::to_rgba_u32),
                    border_color_rgba: circle
                        .border_color
                        .map(aeris_market_runtime::study::StudyColor::to_rgba_u32),
                    border_width: circle.border_width,
                    text: circle.text.clone(),
                    text_color_rgba: circle
                        .text_color
                        .map(aeris_market_runtime::study::StudyColor::to_rgba_u32),
                    text_size: chart_study_text_size(circle.text_size),
                    x_anchor: convert_anchor(circle.x_anchor),
                    text_overflow: match circle.text_overflow {
                        aeris_market_runtime::study::StudyTextOverflow::Visible => {
                            aeris_chart_integration::ChartStudyTextOverflow::Visible
                        }
                        aeris_market_runtime::study::StudyTextOverflow::Clip => {
                            aeris_chart_integration::ChartStudyTextOverflow::Clip
                        }
                        aeris_market_runtime::study::StudyTextOverflow::Hide => {
                            aeris_chart_integration::ChartStudyTextOverflow::Hide
                        }
                    },
                    text_auto_contrast: circle.text_auto_contrast,
                },
            )),
            StudySceneObject::Label(label) => {
                let (placement, shape) = match label.style {
                    StudyLabelStyle::LabelDown => (
                        ChartStudyLabelPlacement::Above,
                        ChartStudyLabelShape::CalloutDown,
                    ),
                    StudyLabelStyle::LabelUp => (
                        ChartStudyLabelPlacement::Below,
                        ChartStudyLabelShape::CalloutUp,
                    ),
                    StudyLabelStyle::LabelLeft => (
                        ChartStudyLabelPlacement::Right,
                        ChartStudyLabelShape::CalloutLeft,
                    ),
                    StudyLabelStyle::LabelRight => (
                        ChartStudyLabelPlacement::Left,
                        ChartStudyLabelShape::CalloutRight,
                    ),
                    StudyLabelStyle::TextOnly => {
                        let text_placement = match label.x_anchor {
                            StudyHorizontalAnchor::RightEdgePx => ChartStudyLabelPlacement::Left,
                            StudyHorizontalAnchor::LeftEdgePx => ChartStudyLabelPlacement::Right,
                            StudyHorizontalAnchor::Time => ChartStudyLabelPlacement::Center,
                        };
                        (text_placement, ChartStudyLabelShape::TextOnly)
                    }
                    StudyLabelStyle::Circle => (
                        ChartStudyLabelPlacement::Center,
                        ChartStudyLabelShape::Circle,
                    ),
                    StudyLabelStyle::TriangleUp => (
                        ChartStudyLabelPlacement::Below,
                        ChartStudyLabelShape::TriangleUp,
                    ),
                    StudyLabelStyle::TriangleDown => (
                        ChartStudyLabelPlacement::Above,
                        ChartStudyLabelShape::TriangleDown,
                    ),
                    StudyLabelStyle::ArrowUp => (
                        ChartStudyLabelPlacement::Below,
                        ChartStudyLabelShape::ArrowUp,
                    ),
                    StudyLabelStyle::ArrowDown => (
                        ChartStudyLabelPlacement::Above,
                        ChartStudyLabelShape::ArrowDown,
                    ),
                    StudyLabelStyle::Cross => (
                        ChartStudyLabelPlacement::Center,
                        ChartStudyLabelShape::Cross,
                    ),
                    StudyLabelStyle::Diamond => (
                        ChartStudyLabelPlacement::Center,
                        ChartStudyLabelShape::Diamond,
                    ),
                    StudyLabelStyle::Square => (
                        ChartStudyLabelPlacement::Center,
                        ChartStudyLabelShape::Square,
                    ),
                    StudyLabelStyle::Flag => {
                        (ChartStudyLabelPlacement::Above, ChartStudyLabelShape::Flag)
                    }
                };
                let bg = (label.color.a > 0).then(|| label.color.to_rgba_u32());
                Some(ChartStudySceneObject::Label(ChartStudySceneLabel {
                    x_unix_nanos: label.point.timestamp_unix_nanos,
                    y: label.point.price,
                    text: label.text.clone(),
                    text_color_rgba: label.text_color.to_rgba_u32(),
                    background_color_rgba: bg,
                    placement,
                    shape,
                    size: chart_study_text_size(label.size),
                    x_anchor: convert_anchor(label.x_anchor),
                }))
            }
            StudySceneObject::Table(table) => {
                let position = match table.position {
                    StudyTablePosition::TopLeft => ChartStudyTablePosition::TopLeft,
                    StudyTablePosition::TopCenter => ChartStudyTablePosition::TopCenter,
                    StudyTablePosition::TopRight => ChartStudyTablePosition::TopRight,
                    StudyTablePosition::MiddleLeft => ChartStudyTablePosition::MiddleLeft,
                    StudyTablePosition::MiddleCenter => ChartStudyTablePosition::MiddleCenter,
                    StudyTablePosition::MiddleRight => ChartStudyTablePosition::MiddleRight,
                    StudyTablePosition::BottomLeft => ChartStudyTablePosition::BottomLeft,
                    StudyTablePosition::BottomCenter => ChartStudyTablePosition::BottomCenter,
                    StudyTablePosition::BottomRight => ChartStudyTablePosition::BottomRight,
                };
                let cells = table
                    .cells
                    .iter()
                    .map(|(&(col, row), cell)| ChartStudySceneTableCell {
                        row,
                        col,
                        text: cell.text.clone(),
                        text_color_rgba: cell
                            .text_color
                            .map(aeris_market_runtime::study::StudyColor::to_rgba_u32),
                        background_color_rgba: cell
                            .background_color
                            .map(aeris_market_runtime::study::StudyColor::to_rgba_u32),
                        align: Some(chart_study_text_align(cell.align)),
                        text_size: chart_study_text_size(cell.text_size),
                        bold: cell.bold,
                        colspan: cell.colspan.max(1),
                        rowspan: cell.rowspan.max(1),
                    })
                    .collect();
                Some(ChartStudySceneObject::Table(ChartStudySceneTable {
                    position,
                    rows: table.rows,
                    cols: table.columns,
                    border_color_rgba: table
                        .border_color
                        .map(aeris_market_runtime::study::StudyColor::to_rgba_u32),
                    background_color_rgba: None,
                    border_width: table.border_width.max(1),
                    cells,
                }))
            }
        }
    };

    deltas
        .iter()
        .filter_map(|delta| match delta {
            StudySceneDelta::Create { id, object } => {
                convert_object(object).map(|object| ChartStudySceneDelta::Create {
                    object_id: id.0,
                    object,
                })
            }
            StudySceneDelta::Update { id, object } => {
                convert_object(object).map(|object| ChartStudySceneDelta::Update {
                    object_id: id.0,
                    object,
                })
            }
            StudySceneDelta::Delete { id } => {
                Some(ChartStudySceneDelta::Delete { object_id: id.0 })
            }
        })
        .collect()
}

pub(super) const fn chart_study_pane(pane: StudyPaneTarget) -> ChartStudyPaneTarget {
    match pane {
        StudyPaneTarget::Price => ChartStudyPaneTarget::Price,
        StudyPaneTarget::Dedicated { group } => ChartStudyPaneTarget::Dedicated { group },
    }
}

pub(super) const fn chart_study_scale(scale: StudyScaleTarget) -> ChartStudyScaleTarget {
    match scale {
        StudyScaleTarget::Primary => ChartStudyScaleTarget::Primary,
        StudyScaleTarget::Left => ChartStudyScaleTarget::Left,
        StudyScaleTarget::Overlay => ChartStudyScaleTarget::Overlay,
    }
}

pub(super) const fn chart_study_point_style(style: StudyPointStyle) -> ChartStudyPointStyle {
    match style {
        StudyPointStyle::Uniform | StudyPointStyle::PerPoint => ChartStudyPointStyle::Uniform,
        StudyPointStyle::MomentumHistogram => ChartStudyPointStyle::MomentumHistogram,
    }
}

pub(super) const fn chart_study_input_requirements(
    requirements: StreamRequirements,
) -> ChartStudyInputRequirements {
    let mut mapped = ChartStudyInputRequirements::NONE;
    if requirements.contains(MarketStream::Bars) {
        mapped = mapped.with(ChartStudyInputStream::Bars);
    }
    if requirements.contains(MarketStream::Trades) {
        mapped = mapped.with(ChartStudyInputStream::Trades);
    }
    if requirements.contains(MarketStream::Quotes) {
        mapped = mapped.with(ChartStudyInputStream::Quotes);
    }
    if requirements.contains(MarketStream::Depth) {
        mapped = mapped.with(ChartStudyInputStream::Depth);
    }
    mapped
}

pub(super) fn chart_study_threshold(
    region: Option<StudyThresholdRegion>,
) -> Option<ChartStudyThresholdRegion> {
    region.and_then(|region| {
        Some(ChartStudyThresholdRegion {
            lower: region.lower.mantissa.to_f64()? / 10_f64.powi(i32::from(region.lower.scale)),
            upper: region.upper.mantissa.to_f64()? / 10_f64.powi(i32::from(region.upper.scale)),
        })
    })
}

pub(in crate::desktop) const fn runtime_managed_indicator(indicator: ChartIndicator) -> bool {
    matches!(indicator, ChartIndicator::Sma | ChartIndicator::Ema)
}

pub(super) fn persisted_legacy_indicator_states(
    states: impl IntoIterator<Item = ChartIndicatorState>,
) -> Vec<WorkspaceChartIndicatorState> {
    states
        .into_iter()
        .filter(|state| !runtime_managed_indicator(state.indicator))
        .map(|state| WorkspaceChartIndicatorState {
            kind: state.indicator.identifier().to_string(),
            visible: state.visible,
            volume: state.volume.as_ref().map(persisted_volume_settings),
            session_profile: state
                .session_profile
                .map(persisted_session_profile_settings),
        })
        .collect()
}

/// The chart-owned indicators of a saved document; runtime studies and unknown kinds are left
/// out.
pub(super) fn restored_legacy_indicator_states(
    states: &[WorkspaceChartIndicatorState],
) -> Vec<ChartIndicatorState> {
    states
        .iter()
        .filter_map(|item| {
            ChartIndicator::from_identifier(&item.kind).map(|indicator| ChartIndicatorState {
                indicator,
                visible: item.visible,
                volume: item
                    .volume
                    .as_ref()
                    .filter(|_| indicator == ChartIndicator::Volume)
                    .and_then(restored_volume_settings),
                session_profile: SessionProfileKind::of(indicator).and_then(|kind| {
                    item.session_profile
                        .as_ref()
                        .and_then(|state| restored_session_profile_settings(kind, state))
                }),
            })
        })
        .filter(|state| !runtime_managed_indicator(state.indicator))
        .take(ChartIndicator::ALL.len())
        .collect()
}

pub(super) fn persisted_volume_settings(settings: &VolumeSettings) -> WorkspaceVolumeSettingsState {
    WorkspaceVolumeSettingsState {
        up_color: settings.up_color.clone().unwrap_or_default(),
        down_color: settings.down_color.clone().unwrap_or_default(),
        average_enabled: settings.average.enabled,
        average_kind: match settings.average.kind {
            VolumeAverageKind::Simple => 0,
            VolumeAverageKind::Exponential => 1,
        },
        average_length: u32::from(settings.average.length),
        average_color: settings.average.color.clone().unwrap_or_default(),
        placement: match settings.placement {
            VolumePlacement::PricePane => 0,
            VolumePlacement::OwnPane => 1,
        },
    }
}

/// An empty color follows the Aeris Charts default. A value outside the accepted range is
/// rejected so a damaged layout restores the volume defaults instead of a partial guess.
pub(super) fn restored_volume_settings(
    state: &WorkspaceVolumeSettingsState,
) -> Option<VolumeSettings> {
    let color = |value: &str| (!value.is_empty()).then(|| value.to_string());
    let kind = match state.average_kind {
        0 => VolumeAverageKind::Simple,
        1 => VolumeAverageKind::Exponential,
        _ => return None,
    };
    let placement = match state.placement {
        0 => VolumePlacement::PricePane,
        1 => VolumePlacement::OwnPane,
        _ => return None,
    };
    let length = u16::try_from(state.average_length)
        .ok()
        .filter(|length| VolumeSettings::AVERAGE_LENGTHS.contains(length))?;
    Some(VolumeSettings {
        up_color: color(&state.up_color),
        down_color: color(&state.down_color),
        average: VolumeAverageSettings {
            enabled: state.average_enabled,
            kind,
            length,
            color: color(&state.average_color),
        },
        placement,
    })
}

pub(super) fn persisted_session_profile_settings(
    settings: SessionProfileSettings,
) -> WorkspaceSessionProfileState {
    match settings {
        SessionProfileSettings::Volume(volume) => WorkspaceSessionProfileState {
            value_area_percent: u32::from(volume.value_area_percent),
            sessions_per_profile: u32::from(volume.sessions_per_profile),
            row_count: u32::from(volume.row_count),
            show_developing: volume.show_developing,
            extend_naked_levels: volume.extend_naked_levels,
            ..WorkspaceSessionProfileState::default()
        },
    }
}

/// The saved settings of one session profile kind. A value outside its accepted range is
/// rejected so a damaged layout restores that profile's defaults instead of a partial guess.
pub(super) fn restored_session_profile_settings(
    kind: SessionProfileKind,
    state: &WorkspaceSessionProfileState,
) -> Option<SessionProfileSettings> {
    let settings = match kind {
        SessionProfileKind::Volume => {
            SessionProfileSettings::Volume(SessionVolumeProfileSettings {
                sessions_per_profile: u8::try_from(state.sessions_per_profile).ok()?,
                row_count: u16::try_from(state.row_count).ok()?,
                value_area_percent: u8::try_from(state.value_area_percent).ok()?,
                show_developing: state.show_developing,
                extend_naked_levels: state.extend_naked_levels,
            })
        }
    };
    settings.is_valid().then_some(settings)
}

/// The timeframes a TPO chart loads, one per TPO period, in minutes.
const TPO_PERIOD_INTERVALS: [(u16, ChartInterval); 6] = [
    (5, ChartInterval::Minute5),
    (15, ChartInterval::Minute15),
    (30, ChartInterval::Minute30),
    (60, ChartInterval::Hour1),
    (120, ChartInterval::Hour2),
    (240, ChartInterval::Hour4),
];

/// The timeframe a TPO of `period_minutes` loads among those the provider offers (all of them
/// when it publishes no list): the longest that is not longer than the period, so every bar
/// falls inside one letter, else the shortest. `None` when it offers none.
pub(super) fn tpo_period_interval(
    period_minutes: u16,
    offered: &[ChartInterval],
) -> Option<ChartInterval> {
    let offered = || {
        TPO_PERIOD_INTERVALS
            .into_iter()
            .filter(|(_, interval)| offered.is_empty() || offered.contains(interval))
    };
    offered()
        .filter(|(minutes, _)| *minutes <= period_minutes)
        .max_by_key(|(minutes, _)| *minutes)
        .or_else(|| offered().min_by_key(|(minutes, _)| *minutes))
        .map(|(_, interval)| interval)
}

/// The TPO period, in minutes, a timeframe choice on a TPO chart stands for: its length,
/// clamped to the TPO periods. Tick and calendar-month bars stand for none.
pub(super) fn tpo_period_minutes(interval: ChartInterval) -> Option<u16> {
    let aeris_market_data::ChartAggregation::FixedSeconds(seconds) = interval.aggregation() else {
        return None;
    };
    let minutes = u16::try_from(seconds.get() / 60).unwrap_or(u16::MAX);
    TPO_PERIOD_INTERVALS
        .into_iter()
        .min_by_key(|(period, _)| period.abs_diff(minutes))
        .map(|(period, _)| period)
}

/// The TPO chart type's settings in the `tpo_*` and value-area fields they have always used.
pub(in crate::desktop) fn persisted_tpo_settings(
    settings: TpoSettings,
) -> WorkspaceSessionProfileState {
    WorkspaceSessionProfileState {
        tpo_cells: match settings.cells {
            TpoCells::Letters => 0,
            TpoCells::Blocks => 1,
        },
        tpo_period_minutes: u32::from(settings.period_minutes),
        tpo_initial_balance_periods: u32::from(settings.initial_balance_periods),
        value_area_percent: u32::from(settings.value_area_percent),
        ..WorkspaceSessionProfileState::default()
    }
}

/// Saved TPO settings; a value outside its accepted range is rejected so a damaged layout
/// opens the TPO on its defaults instead of a partial guess.
pub(in crate::desktop) fn restored_tpo_settings(
    state: &WorkspaceSessionProfileState,
) -> Option<TpoSettings> {
    let settings = TpoSettings {
        cells: match state.tpo_cells {
            0 => TpoCells::Letters,
            1 => TpoCells::Blocks,
            _ => return None,
        },
        period_minutes: u16::try_from(state.tpo_period_minutes).ok()?,
        value_area_percent: u8::try_from(state.value_area_percent).ok()?,
        initial_balance_periods: u8::try_from(state.tpo_initial_balance_periods).ok()?,
    };
    settings.is_valid().then_some(settings)
}
