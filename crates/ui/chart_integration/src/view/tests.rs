#![cfg(test)]

use super::legend::{LegendControl, legend_control_element_id, legend_palette};
use super::*;
use aeris_application::{Provenanced, ReplayTailOperation, ReplayTailUpdate};
use aeris_charts_engine::ChartTheme;
use aeris_charts_engine::{
    AppearanceColor, AxisTextMidpoint, ChartCursor, ChartKey, DrawingKind, DrawingModifiers,
    InputModifiers, PointerInput, WheelSample,
};
use aeris_design_system::{ThemeMode, ThemePreset};
use gpui::CursorStyle;
use std::collections::HashSet;

// Input helpers drive the Aeris Charts input controller exactly as the GPUI listeners do: the
// shared adapter forwards one normalized event, then the view turns engine requests into product
// state.

fn pointer(x: f64, y: f64) -> PointerInput {
    PointerInput {
        x,
        y,
        ..PointerInput::default()
    }
}

fn with_modifiers(x: f64, y: f64, modifiers: InputModifiers) -> PointerInput {
    PointerInput {
        modifiers,
        ..pointer(x, y)
    }
}

const SHIFT: InputModifiers = InputModifiers {
    shift: true,
    control: false,
    alt: false,
    meta: false,
};

const CTRL: InputModifiers = InputModifiers {
    shift: false,
    control: true,
    alt: false,
    meta: false,
};

fn press_with(chart: &mut AerisChartView, input: PointerInput, click_count: u32) {
    chart.engine.input_pointer_down(input, click_count);
    chart.process_input_events();
}

fn press(chart: &mut AerisChartView, x: f64, y: f64) {
    press_with(chart, pointer(x, y), 1);
}

fn move_to(chart: &mut AerisChartView, input: PointerInput, pressed: bool) {
    chart.engine.input_pointer_move(input, pressed);
    chart.process_input_events();
}

fn hover(chart: &mut AerisChartView, x: f64, y: f64) {
    move_to(chart, pointer(x, y), false);
}

fn release_with(chart: &mut AerisChartView, input: PointerInput) {
    chart.engine.input_pointer_up(input);
    chart.process_input_events();
}

fn release(chart: &mut AerisChartView, x: f64, y: f64) {
    release_with(chart, pointer(x, y));
}

fn click(chart: &mut AerisChartView, x: f64, y: f64) {
    press(chart, x, y);
    release(chart, x, y);
}

fn double_click(chart: &mut AerisChartView, x: f64, y: f64) {
    click(chart, x, y);
    press_with(chart, pointer(x, y), 2);
    release(chart, x, y);
}

/// Press, move through intermediate samples past the drag threshold, and release.
fn drag_with(
    chart: &mut AerisChartView,
    from: (f64, f64),
    to: (f64, f64),
    modifiers: InputModifiers,
) {
    press_with(chart, with_modifiers(from.0, from.1, modifiers), 1);
    for step in 1..=4 {
        let t = f64::from(step) / 4.0;
        let x = from.0 + (to.0 - from.0) * t;
        let y = from.1 + (to.1 - from.1) * t;
        move_to(chart, with_modifiers(x, y, modifiers), true);
    }
    release_with(chart, with_modifiers(to.0, to.1, modifiers));
}

fn drag(chart: &mut AerisChartView, from: (f64, f64), to: (f64, f64)) {
    drag_with(chart, from, to, InputModifiers::default());
}

fn key_with(chart: &mut AerisChartView, key: ChartKey, modifiers: InputModifiers) -> bool {
    let handled = chart.engine.input_key_down(key, modifiers, false, 0.0);
    chart.process_input_events();
    handled
}

fn key(chart: &mut AerisChartView, key: ChartKey) -> bool {
    key_with(chart, key, InputModifiers::default())
}

fn cursor(chart: &AerisChartView) -> ChartCursor {
    chart.engine.input_cursor()
}

fn custom_color(color: &str) -> AppearanceColor {
    AppearanceColor::Custom(color.to_string())
}

fn study_output(
    chart: &AerisChartView,
    study_id: u64,
    output_index: usize,
) -> aeris_charts_engine::ExternalStudyOutputInfo {
    chart
        .engine
        .external_study_output_info(study_id, output_index)
        .expect("study output is tracked by Aeris Charts")
}

fn study_series_ids(chart: &AerisChartView, study_id: u64) -> Vec<u32> {
    chart
        .engine
        .external_study_outputs()
        .into_iter()
        .filter_map(|output| (output.study_id == study_id).then_some(output.series_id))
        .collect()
}

/// The one context-menu request among a listener's host events.
fn context_menu_request(events: Vec<ChartHostEvent>) -> Option<ChartContextRequest> {
    let mut requests = events.into_iter().filter_map(|event| match event {
        ChartHostEvent::ContextMenu(request) => Some(request),
        _ => None,
    });
    let request = requests.next();
    assert!(
        requests.next().is_none(),
        "one right-click asks for one menu"
    );
    request
}

fn interactive_chart() -> AerisChartView {
    let mut chart = AerisChartView::new();
    chart
        .engine
        .recompute_layout_with_measure(true, |_, _| 48.0, |_, _| 48.0);
    chart.engine.fit_content();
    chart
        .engine
        .recompute_layout_with_measure(true, |_, _| 48.0, |_, _| 48.0);
    chart.fitted = true;
    chart
}

fn order_flow_trade(ordinal: u64, timestamp_micros: i64, volume: f64) -> OrderFlowTrade {
    OrderFlowTrade {
        ingestion_ordinal: ordinal,
        timestamp_micros,
        price: 100.0 + ordinal.to_f64().expect("small ordinal") * 0.25,
        volume,
        aggressor: if ordinal.is_multiple_of(2) {
            aeris_charts_engine::AggressorSide::Sell
        } else {
            aeris_charts_engine::AggressorSide::Buy
        },
        session_id: Some(7),
    }
}

fn footprint_total_volume(chart: &AerisChartView) -> f64 {
    chart
        .engine
        .footprint_bars(chart.footprint_series_id().expect("footprint"))
        .expect("footprint bars")
        .iter()
        .map(|bar| bar.total_volume)
        .sum()
}

#[test]
fn footprint_rewrites_its_window_and_keeps_history_across_a_reconnect() {
    let mut chart = AerisChartView::empty();
    chart.set_chart_type(ChartType::Footprint);
    let aggregation = OrderFlowAggregation::TimeMicros(60_000_000);
    let mut trades = vec![
        order_flow_trade(1, 1_000_000, 2.0),
        order_flow_trade(2, 2_000_000, 3.0),
    ];
    chart
        .apply_order_flow_trades(
            "instrument:test",
            7,
            aggregation,
            0.25,
            &trades,
            OrderFlowTapeChange::ReplaceWindow,
        )
        .unwrap();
    // A correction rewrites the retained prefix; the runtime sends the covering
    // window again and it replaces only the span it covers.
    trades[0].volume = 5.0;
    chart
        .apply_order_flow_trades(
            "instrument:test",
            7,
            aggregation,
            0.25,
            &trades,
            OrderFlowTapeChange::ReplaceWindow,
        )
        .unwrap();
    assert!((footprint_total_volume(&chart) - 8.0).abs() < f64::EPSILON);
    let stream = chart
        .order_flow_state
        .as_ref()
        .unwrap()
        .presentation
        .trade_stream();

    // The reconnected session restarts its tape with a covering window; a print
    // the chart already holds is not counted twice, and the session's new
    // prints continue the same bars.
    let reconnected = [
        order_flow_trade(1, 2_000_000, 3.0),
        order_flow_trade(2, 3_000_000, 4.0),
    ];
    chart
        .apply_order_flow_trades(
            "instrument:test",
            8,
            aggregation,
            0.25,
            &reconnected,
            OrderFlowTapeChange::ReplaceWindow,
        )
        .unwrap();
    assert_eq!(
        chart
            .order_flow_state
            .as_ref()
            .unwrap()
            .presentation
            .trade_stream(),
        stream
    );
    assert!((footprint_total_volume(&chart) - 12.0).abs() < f64::EPSILON);
    assert_eq!(
        chart.order_flow_applied_through("instrument:test", 8, aggregation, 0.25),
        Some(2)
    );
    assert!(
        matches!(
            chart.apply_order_flow_trades(
                "instrument:test",
                7,
                aggregation,
                0.25,
                &trades,
                OrderFlowTapeChange::ReplaceWindow,
            ),
            Err(OrderFlowApplyError::Failed(_))
        ),
        "a retired provider session never mutates the chart"
    );
    chart
        .apply_order_flow_trades(
            "instrument:test",
            8,
            aggregation,
            0.25,
            &reconnected,
            OrderFlowTapeChange::ReplaceWindow,
        )
        .unwrap();
    assert!((footprint_total_volume(&chart) - 12.0).abs() < f64::EPSILON);
}

#[test]
fn a_restarted_tape_in_the_same_session_keeps_older_footprint_bars() {
    let mut chart = AerisChartView::empty();
    chart.set_chart_type(ChartType::Footprint);
    let aggregation = OrderFlowAggregation::TimeMicros(60_000_000);
    let history = (1..=3)
        .map(|ordinal| order_flow_trade(ordinal, i64::try_from(ordinal).unwrap() * 60_000_000, 2.0))
        .collect::<Vec<_>>();
    chart
        .apply_order_flow_trades(
            "instrument:test",
            7,
            aggregation,
            0.25,
            &history,
            OrderFlowTapeChange::ReplaceWindow,
        )
        .unwrap();

    // The runtime cleared its window without a new provider session: its
    // ordinals restart and it holds only the prints since the reset, which the
    // covering window replaces while the older bars stay.
    let restarted = [
        order_flow_trade(1, 181_000_000, 4.0),
        order_flow_trade(2, 241_000_000, 1.0),
    ];
    chart
        .apply_order_flow_trades(
            "instrument:test",
            7,
            aggregation,
            0.25,
            &restarted,
            OrderFlowTapeChange::ReplaceWindow,
        )
        .unwrap();
    let footprint = chart.footprint_series_id().expect("footprint");
    let starts = chart
        .engine
        .footprint_bars(footprint)
        .expect("footprint bars")
        .iter()
        .map(|bar| bar.start_timestamp_micros / 60_000_000)
        .collect::<Vec<_>>();
    assert_eq!(starts, [1, 2, 3, 4]);
    assert!((footprint_total_volume(&chart) - 11.0).abs() < f64::EPSILON);
    assert_eq!(
        chart.order_flow_applied_through("instrument:test", 7, aggregation, 0.25),
        Some(2)
    );

    // The restarted window keeps streaming as an append onto the same bars.
    chart
        .apply_order_flow_trades(
            "instrument:test",
            7,
            aggregation,
            0.25,
            &[order_flow_trade(3, 242_000_000, 3.0)],
            OrderFlowTapeChange::Append,
        )
        .unwrap();
    assert!((footprint_total_volume(&chart) - 14.0).abs() < f64::EPSILON);
}

#[test]
fn order_flow_settings_and_chart_type_changes_keep_footprint_history() {
    let mut chart = AerisChartView::empty();
    chart.set_chart_type(ChartType::Footprint);
    let aggregation = OrderFlowAggregation::TimeMicros(60_000_000);
    let first = vec![
        order_flow_trade(1, 1_000_000, 2.0),
        order_flow_trade(2, 61_000_000, 3.0),
    ];
    chart
        .apply_order_flow_trades(
            "instrument:test",
            7,
            aggregation,
            0.25,
            &first,
            OrderFlowTapeChange::ReplaceWindow,
        )
        .unwrap();
    let stream = chart
        .order_flow_state
        .as_ref()
        .unwrap()
        .presentation
        .trade_stream();
    // The runtime window has since evicted both prints; only the new print streams.
    let window = [order_flow_trade(3, 121_000_000, 5.0)];
    chart
        .apply_order_flow_trades(
            "instrument:test",
            7,
            aggregation,
            0.25,
            &window,
            OrderFlowTapeChange::Append,
        )
        .unwrap();
    assert!((footprint_total_volume(&chart) - 10.0).abs() < f64::EPSILON);

    let mut settings = chart.order_flow_settings();
    settings.ticks_per_row = 4;
    settings.display_mode = FootprintDisplayMode::Delta;
    settings.show_cumulative_delta = true;
    settings.big_trades = Some(BigTradesSettings::default());
    assert!(chart.set_order_flow_settings(settings).unwrap());
    assert_eq!(chart.footprint_ticks_per_row(), Some(4));
    assert!(chart.has_order_flow_study(OrderFlowStudy::CumulativeDelta));
    assert!(chart.drawn_big_trades().is_some());
    assert!((footprint_total_volume(&chart) - 10.0).abs() < f64::EPSILON);

    settings.show_cumulative_delta = false;
    settings.big_trades = None;
    assert!(chart.set_order_flow_settings(settings).unwrap());
    // Candles with no tape study still follow the stream, so the footprint returns whole.
    chart.set_chart_type(ChartType::Candles);
    assert!(chart.footprint_series_id().is_none());
    let window = [order_flow_trade(4, 122_000_000, 1.0)];
    chart
        .apply_order_flow_trades(
            "instrument:test",
            7,
            aggregation,
            0.25,
            &window,
            OrderFlowTapeChange::Append,
        )
        .unwrap();
    chart.set_chart_type(ChartType::Footprint);
    assert!(chart.has_footprint_bars());
    assert!((footprint_total_volume(&chart) - 11.0).abs() < f64::EPSILON);
    assert_eq!(
        chart
            .order_flow_state
            .as_ref()
            .unwrap()
            .presentation
            .trade_stream(),
        stream
    );
}

#[test]
fn cumulative_delta_style_converts_the_drawn_cvd_in_place() {
    let mut chart = AerisChartView::empty();
    let mut settings = chart.order_flow_settings();
    settings.show_cumulative_delta = true;
    assert!(chart.set_order_flow_settings(settings).unwrap());
    let aggregation = OrderFlowAggregation::TimeMicros(60_000_000);
    chart
        .apply_order_flow_trades(
            "instrument:test",
            7,
            aggregation,
            0.25,
            &[order_flow_trade(1, 60_000_000, 2.0)],
            OrderFlowTapeChange::ReplaceWindow,
        )
        .unwrap();
    let cvd = |chart: &AerisChartView| {
        chart
            .order_flow_state
            .as_ref()
            .and_then(|state| state.study_series(OrderFlowStudy::CumulativeDelta))
            .and_then(|series| chart.engine.series_kind(series))
    };
    // Aeris Charts draws CVD as candles by default.
    assert_eq!(
        cvd(&chart),
        Some(aeris_charts_engine::SeriesKind::Candlestick)
    );

    settings.cumulative_delta.style = CumulativeDeltaStyle::Line;
    assert!(chart.set_order_flow_settings(settings).unwrap());
    assert_eq!(cvd(&chart), Some(aeris_charts_engine::SeriesKind::Line));

    settings.cumulative_delta.style = CumulativeDeltaStyle::Candles;
    assert!(chart.set_order_flow_settings(settings).unwrap());
    assert_eq!(
        cvd(&chart),
        Some(aeris_charts_engine::SeriesKind::Candlestick)
    );
}

#[test]
fn order_flow_study_reset_and_colors_restyle_the_drawn_series_in_place() {
    let mut chart = AerisChartView::empty();
    let mut settings = chart.order_flow_settings();
    settings.show_cumulative_delta = true;
    settings.show_delta_histogram = true;
    assert!(chart.set_order_flow_settings(settings).unwrap());
    chart
        .apply_order_flow_trades(
            "instrument:test",
            7,
            OrderFlowAggregation::TimeMicros(60_000_000),
            0.25,
            &[order_flow_trade(1, 60_000_000, 2.0)],
            OrderFlowTapeChange::ReplaceWindow,
        )
        .unwrap();
    let series = |chart: &AerisChartView, study| {
        chart
            .order_flow_state
            .as_ref()
            .and_then(|state| state.study_series(study))
            .expect("study drawn")
    };
    let cvd = series(&chart, OrderFlowStudy::CumulativeDelta);
    let delta = series(&chart, OrderFlowStudy::Delta);
    assert_eq!(series_entry(&chart, cvd).line_color, None);

    let line = ChartColor::rgb(0x12, 0x34, 0x56);
    let up = ChartColor::rgba(0x00, 0xff, 0x00, 0x80);
    settings.cumulative_delta = CumulativeDeltaSettings {
        reset: CumulativeDeltaReset::Continuous,
        line_color: Some(line),
        up_color: Some(up),
        ..settings.cumulative_delta
    };
    settings.delta_histogram = DeltaHistogramSettings {
        up_color: Some(up),
        down_color: None,
    };
    assert!(chart.set_order_flow_settings(settings).unwrap());
    assert_eq!(series(&chart, OrderFlowStudy::CumulativeDelta), cvd);
    assert_eq!(series(&chart, OrderFlowStudy::Delta), delta);
    let entry = series_entry(&chart, cvd);
    assert_eq!(entry.line_color.as_deref(), Some(line.to_css().as_str()));
    assert_eq!(entry.up_color.as_deref(), Some(up.to_css().as_str()));
    assert_eq!(entry.down_color, None);

    let defaults = chart.order_flow_default_colors();
    assert_eq!(
        defaults.cumulative_delta_line,
        chart_color_hex(aeris_charts_engine::DEFAULT_LINE_COLOR)
    );
    assert_eq!(chart_color_hex(up), "#00FF0080");
}

#[test]
fn order_flow_indicator_legend_rows_offer_settings() {
    let mut chart = AerisChartView::empty();
    let mut settings = chart.order_flow_settings();
    settings.show_cumulative_delta = true;
    settings.show_delta_histogram = true;
    settings.order_book_depth = Some(OrderBookDepthSettings::default());
    assert!(chart.set_order_flow_settings(settings).unwrap());
    chart
        .apply_order_flow_trades(
            "instrument:test",
            7,
            OrderFlowAggregation::TimeMicros(60_000_000),
            0.25,
            &[order_flow_trade(1, 60_000_000, 2.0)],
            OrderFlowTapeChange::ReplaceWindow,
        )
        .unwrap();
    let rows = chart.legend_rows();
    for item in [
        LegendItem::OrderFlow(OrderFlowStudy::CumulativeDelta),
        LegendItem::OrderFlow(OrderFlowStudy::Delta),
        LegendItem::OrderBookDepth,
    ] {
        assert!(
            rows.iter()
                .any(|row| row.item == item && row.settings_available),
            "{item:?} offers its settings"
        );
    }
}

#[test]
fn order_book_settings_restyle_the_drawn_bars_in_place_and_reject_out_of_range_values() {
    let level = |price, size| ChartDepthLevel {
        price,
        size,
        order_count: None,
    };
    let mut chart = AerisChartView::empty();
    let mut settings = chart.order_flow_settings();
    settings.order_book_depth = Some(OrderBookDepthSettings::default());
    assert!(chart.set_order_flow_settings(settings).unwrap());
    chart
        .apply_order_book_depth(
            "instrument:test",
            0.25,
            vec![level(100.0, 3.0)],
            vec![level(100.25, 2.0)],
        )
        .unwrap();
    let drawn = |chart: &AerisChartView| {
        chart
            .order_book_depth_state
            .as_ref()
            .map(|state| (state.stream, state.profile))
    };
    let before = drawn(&chart).expect("bars drawn");

    settings.order_book_depth = Some(OrderBookDepthSettings {
        levels_per_side: 10,
        max_width: 200,
        opacity_percent: 80,
        show_sizes: false,
        bid_color: Some(ChartColor::rgb(0x11, 0x22, 0x33)),
        ..OrderBookDepthSettings::default()
    });
    assert!(chart.set_order_flow_settings(settings).unwrap());
    assert_eq!(
        drawn(&chart),
        Some(before),
        "the drawn book is restyled in place"
    );
    assert!(chart.engine.depth_book(before.0).is_some());

    for invalid in [
        OrderBookDepthSettings {
            levels_per_side: 0,
            ..OrderBookDepthSettings::default()
        },
        OrderBookDepthSettings {
            max_width: 401,
            ..OrderBookDepthSettings::default()
        },
        OrderBookDepthSettings {
            opacity_percent: 5,
            ..OrderBookDepthSettings::default()
        },
    ] {
        let mut rejected = settings;
        rejected.order_book_depth = Some(invalid);
        assert!(chart.set_order_flow_settings(rejected).is_err());
    }
    assert_eq!(chart.order_flow_settings(), settings);
}

#[test]
fn order_book_depth_follows_the_indicator_and_its_legend_row() {
    let level = |price, size| ChartDepthLevel {
        price,
        size,
        order_count: None,
    };
    let book = || {
        (
            vec![level(100.0, 3.0), level(99.75, 5.0)],
            vec![level(100.25, 2.0)],
        )
    };
    let drawn = |chart: &AerisChartView| {
        chart
            .order_book_depth_state
            .as_ref()
            .and_then(|state| chart.engine.depth_book(state.stream))
            .map(|book| book.ladder(10, 0.0, None).len())
    };
    let mut chart = AerisChartView::empty();
    let (bids, asks) = book();
    chart
        .apply_order_book_depth("instrument:test", 0.25, bids, asks)
        .unwrap();
    assert_eq!(
        drawn(&chart),
        None,
        "the book is ignored until the indicator is added"
    );

    let mut settings = chart.order_flow_settings();
    settings.order_book_depth = Some(OrderBookDepthSettings::default());
    assert!(chart.set_order_flow_settings(settings).unwrap());
    let (bids, asks) = book();
    chart
        .apply_order_book_depth("instrument:test", 0.25, bids, asks)
        .unwrap();
    assert_eq!(drawn(&chart), Some(3));
    assert!(
        chart
            .legend_rows()
            .iter()
            .any(|row| row.item == LegendItem::OrderBookDepth && row.visible)
    );

    // A crossed book is rejected and leaves no stale bars behind.
    let crossed = chart.apply_order_book_depth(
        "instrument:test",
        0.25,
        vec![level(100.5, 1.0)],
        vec![level(100.25, 1.0)],
    );
    assert!(crossed.is_err());
    assert_eq!(drawn(&chart), None);

    assert!(chart.set_legend_item_visible(LegendItem::OrderBookDepth, false));
    assert_eq!(
        chart
            .order_flow_settings()
            .order_book_depth
            .map(|book| book.visible),
        Some(false)
    );
    let (bids, asks) = book();
    chart
        .apply_order_book_depth("instrument:test", 0.25, bids, asks)
        .unwrap();
    assert_eq!(drawn(&chart), None, "a hidden indicator draws nothing");

    assert!(chart.remove_legend_indicator(LegendItem::OrderBookDepth));
    assert_eq!(chart.order_flow_settings().order_book_depth, None);
    assert!(
        !chart
            .legend_rows()
            .iter()
            .any(|row| row.item == LegendItem::OrderBookDepth)
    );
}

#[test]
fn order_flow_applied_through_scopes_observation_and_appends_skip_forced_layout() {
    let mut chart = AerisChartView::empty();
    chart.set_chart_type(ChartType::Footprint);
    let aggregation = OrderFlowAggregation::TimeMicros(60_000_000);
    let applied = |chart: &AerisChartView, generation, tick| {
        chart.order_flow_applied_through("instrument:test", generation, aggregation, tick)
    };
    assert_eq!(applied(&chart, 7, 0.25), None);
    let tape = (1..=6)
        .map(|ordinal| order_flow_trade(ordinal, i64::try_from(ordinal).unwrap() * 1_000_000, 1.0))
        .collect::<Vec<_>>();
    chart
        .apply_order_flow_trades(
            "instrument:test",
            7,
            aggregation,
            0.25,
            &tape[..4],
            OrderFlowTapeChange::ReplaceWindow,
        )
        .expect("covering tape");
    assert!(chart.layout_dirty, "a covering install lays out");
    assert_eq!(applied(&chart, 7, 0.25), Some(4));
    assert_eq!(
        applied(&chart, 8, 0.25),
        None,
        "another provider generation"
    );
    assert_eq!(applied(&chart, 7, 0.5), None, "another price increment");
    assert_eq!(
        chart.order_flow_applied_through("instrument:other", 7, aggregation, 0.25),
        None
    );

    // The host sends only the new suffix; the chart trusts it.
    chart.layout_dirty = false;
    chart
        .apply_order_flow_trades(
            "instrument:test",
            7,
            aggregation,
            0.25,
            &tape[4..],
            OrderFlowTapeChange::Append,
        )
        .expect("suffix append");
    assert!(
        !chart.layout_dirty,
        "a tip append invalidates only the frame"
    );
    assert_eq!(applied(&chart, 7, 0.25), Some(6));

    let mut full = AerisChartView::empty();
    full.set_chart_type(ChartType::Footprint);
    full.apply_order_flow_trades(
        "instrument:test",
        7,
        aggregation,
        0.25,
        &tape,
        OrderFlowTapeChange::ReplaceWindow,
    )
    .expect("full tape");
    let bars = |chart: &AerisChartView| {
        chart
            .engine
            .footprint_bars(chart.footprint_series_id().expect("footprint"))
            .expect("bars")
    };
    assert_eq!(bars(&chart), bars(&full));
}

#[test]
fn an_append_before_the_covering_window_is_rejected_for_a_resend() {
    let mut chart = AerisChartView::empty();
    chart.set_chart_type(ChartType::Footprint);
    let aggregation = OrderFlowAggregation::TimeMicros(60_000_000);
    let trades = [order_flow_trade(1, 1_000_000, 2.0)];
    assert_eq!(
        chart.apply_order_flow_trades(
            "instrument:test",
            7,
            aggregation,
            0.25,
            &trades,
            OrderFlowTapeChange::Append,
        ),
        Err(OrderFlowApplyError::AwaitingCoveringWindow),
        "nothing is installed yet, so the host must resend the covering window"
    );
    chart
        .apply_order_flow_trades(
            "instrument:test",
            7,
            aggregation,
            0.25,
            &trades,
            OrderFlowTapeChange::ReplaceWindow,
        )
        .expect("covering window installs");
    assert_eq!(
        chart.apply_order_flow_trades(
            "instrument:test",
            8,
            aggregation,
            0.25,
            &trades,
            OrderFlowTapeChange::Append,
        ),
        Err(OrderFlowApplyError::AwaitingCoveringWindow),
        "a reconnected session restarts from its covering window"
    );
}
#[test]
#[ignore = "measurement harness; run with --ignored --nocapture"]
fn order_flow_tape_apply_100k_measurement() {
    use std::time::Instant;
    let aggregation = OrderFlowAggregation::TimeMicros(60_000_000);
    let trades = (1..=100_000_u64)
        .map(|ordinal| order_flow_trade(ordinal, i64::try_from(ordinal).unwrap() * 1_000, 2.0))
        .collect::<Vec<_>>();

    let mut chart = AerisChartView::empty();
    chart.set_chart_type(ChartType::Footprint);
    let start = Instant::now();
    chart
        .apply_order_flow_trades(
            "instrument:test",
            7,
            aggregation,
            0.25,
            &trades,
            OrderFlowTapeChange::ReplaceWindow,
        )
        .expect("covering apply");
    println!("covering 100k-trade window apply: {:?}", start.elapsed());

    // Steady state after M7.11: each revision appends only its new prints.
    let start = Instant::now();
    for revision in 0..10_u64 {
        let ordinal = 100_001 + revision;
        chart
            .apply_order_flow_trades(
                "instrument:test",
                7,
                aggregation,
                0.25,
                &[order_flow_trade(
                    ordinal,
                    i64::try_from(ordinal).unwrap() * 1_000,
                    2.0,
                )],
                OrderFlowTapeChange::Append,
            )
            .expect("revision append");
    }
    println!("10 single-print revision appends: {:?}", start.elapsed());
}

fn enable_cvd_and_delta(
    chart: &mut AerisChartView,
    aggregation: OrderFlowAggregation,
    trades: &[OrderFlowTrade],
) -> u32 {
    let mut settings = chart.order_flow_settings();
    settings.show_cumulative_delta = true;
    settings.show_delta_histogram = true;
    assert!(
        chart
            .set_order_flow_settings(settings)
            .expect("settings apply")
    );
    chart
        .apply_order_flow_trades(
            "instrument:test",
            7,
            aggregation,
            0.25,
            trades,
            OrderFlowTapeChange::ReplaceWindow,
        )
        .expect("selected studies are added");
    chart
        .footprint_series_id()
        .expect("reconfigured footprint series")
}

#[test]
fn cvd_and_delta_run_on_every_primary_chart_presentation() {
    let mut chart = AerisChartView::empty();
    let aggregation = OrderFlowAggregation::TimeMicros(60_000_000);
    let mut trades = vec![
        order_flow_trade(1, 1_000_000, 2.0),
        order_flow_trade(2, 2_000_000, 3.0),
    ];
    let mut settings = chart.order_flow_settings();
    settings.show_cumulative_delta = true;
    settings.show_delta_histogram = true;
    assert!(
        chart
            .set_order_flow_settings(settings)
            .expect("settings apply")
    );

    chart
        .apply_order_flow_trades(
            "instrument:test",
            7,
            aggregation,
            0.25,
            &trades,
            OrderFlowTapeChange::ReplaceWindow,
        )
        .expect("candlestick chart accepts order-flow studies");
    assert!(chart.footprint_series_id().is_none());
    assert!(chart.has_order_flow_study(OrderFlowStudy::CumulativeDelta));
    assert!(chart.has_order_flow_study(OrderFlowStudy::Delta));
    assert_eq!(series_entry(&chart, 0).render_before_time, None);
    assert!(chart.order_flow_state.is_some());

    chart.set_chart_type(ChartType::Line);
    assert!(
        chart.order_flow_state.is_some(),
        "switching between ordinary price presentations preserves the shared stream"
    );
    assert!(chart.has_order_flow_study(OrderFlowStudy::CumulativeDelta));
    assert!(chart.has_order_flow_study(OrderFlowStudy::Delta));
    trades.push(order_flow_trade(3, 3_000_000, 5.0));
    chart
        .apply_order_flow_trades(
            "instrument:test",
            7,
            aggregation,
            0.25,
            &trades[2..],
            OrderFlowTapeChange::Append,
        )
        .expect("line chart advances order-flow studies");

    chart.set_chart_type(ChartType::Footprint);
    assert!(
        chart.footprint_series_id().is_some(),
        "the footprint joins the existing stream"
    );
    assert!(chart.has_footprint_bars());
    chart
        .apply_order_flow_trades(
            "instrument:test",
            7,
            aggregation,
            0.25,
            &[],
            OrderFlowTapeChange::Append,
        )
        .expect("footprint advances on the shared presentation");
    assert!(chart.has_order_flow_study(OrderFlowStudy::CumulativeDelta));
    assert!(chart.has_order_flow_study(OrderFlowStudy::Delta));

    chart.set_chart_type(ChartType::Bars);
    assert!(chart.order_flow_state.is_some());
    chart
        .apply_order_flow_trades(
            "instrument:test",
            7,
            aggregation,
            0.25,
            &[],
            OrderFlowTapeChange::Append,
        )
        .expect("bars keep only the study panes");
    assert!(chart.footprint_series_id().is_none());
    assert!(chart.has_order_flow_study(OrderFlowStudy::CumulativeDelta));
    assert!(chart.has_order_flow_study(OrderFlowStudy::Delta));
    assert_eq!(series_entry(&chart, 0).render_before_time, None);
}

#[test]
fn footprint_keeps_bars_after_runtime_prefix_eviction_and_across_a_gap() {
    let mut chart = AerisChartView::empty();
    chart.set_chart_type(ChartType::Footprint);
    let aggregation = OrderFlowAggregation::TimeMicros(60_000_000);
    let apply =
        |chart: &mut AerisChartView, trades: &[OrderFlowTrade], change: OrderFlowTapeChange| {
            chart.apply_order_flow_trades("instrument:test", 7, aggregation, 0.25, trades, change)
        };
    apply(
        &mut chart,
        &[
            order_flow_trade(1, 1_000_000, 2.0),
            order_flow_trade(2, 1_500_000, 3.0),
        ],
        OrderFlowTapeChange::ReplaceWindow,
    )
    .expect("initial covering tape");
    let footprint_series = chart
        .engine
        .series
        .iter()
        .find(|series| series.kind == aeris_charts_engine::SeriesKind::Footprint && !series.removed)
        .map(|series| series.id)
        .expect("footprint series");
    let bars_len = |chart: &AerisChartView| {
        chart
            .engine
            .footprint_bars(footprint_series)
            .expect("footprint bars")
            .len()
    };
    let total_volume = |chart: &AerisChartView| {
        chart
            .engine
            .footprint_bars(footprint_series)
            .expect("footprint bars")
            .iter()
            .map(|bar| bar.total_volume)
            .sum::<f64>()
    };
    let after_covering = chart
        .engine
        .footprint_work_stats(footprint_series)
        .expect("stats");
    apply(
        &mut chart,
        std::slice::from_ref(&order_flow_trade(3, 2_000_000, 5.0)),
        OrderFlowTapeChange::Append,
    )
    .expect("tip suffix");
    let after_tip = chart
        .engine
        .footprint_work_stats(footprint_series)
        .expect("stats");
    assert!(after_tip.incremental_ticks > after_covering.incremental_ticks);

    // The runtime's sliding window evicts trade 1, then every trade, while the
    // chart keeps the bars it already built from them.
    apply(
        &mut chart,
        std::slice::from_ref(&order_flow_trade(4, 61_000_000, 7.0)),
        OrderFlowTapeChange::Append,
    )
    .expect("suffix after prefix eviction");
    apply(&mut chart, &[], OrderFlowTapeChange::Append).expect("empty window after full eviction");
    assert!((total_volume(&chart) - 17.0).abs() < f64::EPSILON);
    assert_eq!(bars_len(&chart), 2);

    // A gap means unseen trades were evicted; the built bars stay and the window continues them.
    apply(
        &mut chart,
        &[
            order_flow_trade(8, 61_000_000, 7.0),
            order_flow_trade(9, 121_000_000, 11.0),
        ],
        OrderFlowTapeChange::Append,
    )
    .expect("window continues the bars after a gap");
    assert!(
        (total_volume(&chart) - 35.0).abs() < f64::EPSILON,
        "a new print sharing the newest print's microsecond still counts"
    );
    assert_eq!(bars_len(&chart), 3);
}

#[test]
fn footprint_rebuilds_rows_when_refreshed_metadata_corrects_the_tick_size() {
    let mut chart = AerisChartView::empty();
    chart.set_chart_type(ChartType::Footprint);
    let mut trades = vec![
        order_flow_trade(1, 1_000_000, 2.0),
        order_flow_trade(2, 1_500_000, 3.0),
    ];
    trades[0].price = 100.0;
    trades[1].price = 101.0;
    let aggregation = OrderFlowAggregation::TimeMicros(60_000_000);
    chart
        .apply_order_flow_trades(
            "instrument:test",
            7,
            aggregation,
            1e-8,
            &trades,
            OrderFlowTapeChange::ReplaceWindow,
        )
        .expect("fallback tick");
    // The corrected increment rebuilds the rows; the host answers the
    // append's `AwaitingCoveringWindow` by resending the covering window.
    assert_eq!(
        chart.apply_order_flow_trades(
            "instrument:test",
            7,
            aggregation,
            1.0,
            &trades,
            OrderFlowTapeChange::Append,
        ),
        Err(OrderFlowApplyError::AwaitingCoveringWindow)
    );
    chart
        .apply_order_flow_trades(
            "instrument:test",
            7,
            aggregation,
            1.0,
            &trades,
            OrderFlowTapeChange::ReplaceWindow,
        )
        .expect("corrected tick rebuilds instead of rejecting the tape");
    let footprints = chart
        .engine
        .series
        .iter()
        .filter(|series| {
            series.kind == aeris_charts_engine::SeriesKind::Footprint && !series.removed
        })
        .map(|series| series.id)
        .collect::<Vec<_>>();
    assert_eq!(footprints.len(), 1, "the stale footprint series is removed");
    let bars = chart
        .engine
        .footprint_bars(footprints[0])
        .expect("footprint bars");
    assert_eq!(bars.len(), 1);
    assert_eq!(bars[0].levels.len(), 2);
}

fn apply_two_print_tape(chart: &mut AerisChartView) {
    let trades = [
        order_flow_trade(1, 1_000_000, 2.0),
        order_flow_trade(2, 2_000_000, 3.0),
    ];
    let aggregation = OrderFlowAggregation::TimeMicros(60_000_000);
    chart
        .apply_order_flow_trades(
            "instrument:test",
            7,
            aggregation,
            0.25,
            &trades,
            OrderFlowTapeChange::ReplaceWindow,
        )
        .expect("tape applies");
}

fn candle_chart_with_big_trades(
    big_trades: BigTradesSettings,
) -> (AerisChartView, aeris_charts_engine::NativePrimitiveId) {
    let mut chart = AerisChartView::empty();
    let mut settings = chart.order_flow_settings();
    settings.big_trades = Some(big_trades);
    assert!(
        chart
            .set_order_flow_settings(settings)
            .expect("settings apply")
    );
    apply_two_print_tape(&mut chart);
    let id = chart.drawn_big_trades().expect("big trades over candles");
    (chart, id)
}

#[test]
fn big_trades_follow_durable_settings_on_every_price_presentation() {
    let mut chart = AerisChartView::empty();
    apply_two_print_tape(&mut chart);
    assert!(
        chart.order_flow_state.is_none(),
        "a candle chart requests no tape before big trades are added"
    );

    let (mut chart, id) = candle_chart_with_big_trades(BigTradesSettings {
        size: BigTradesSize::Large,
        ..BigTradesSettings::default()
    });
    assert!(chart.has_indicators());
    assert!(chart.footprint_series_id().is_none());
    let colors = AerisTheme::dark().colors;
    let options = chart.engine.big_trades_options(id).expect("options");
    assert_eq!(options.buy_color, colors.buy_bubble.css_rgba());
    assert_eq!(options.sell_color, colors.sell_bubble.css_rgba());
    assert_eq!(options.buy_border_color, colors.bullish.css_rgba());
    assert_eq!(options.sell_border_color, colors.bearish.css_rgba());
    let row = chart
        .legend_rows()
        .into_iter()
        .find(|row| row.item == LegendItem::BigTrades)
        .expect("big trades legend row");
    assert_eq!(row.title, "Big Trades");
    assert!(row.visible && row.settings_available);

    // The footprint rebuild keeps the bubbles over the shared product price series.
    chart.set_chart_type(ChartType::Footprint);
    apply_two_print_tape(&mut chart);
    assert!(chart.footprint_series_id().is_some());
    let id = chart
        .drawn_big_trades()
        .expect("big trades over the footprint");
    assert_eq!(
        chart.engine.big_trades_options(id).expect("options").size,
        BigTradesSize::Large
    );

    assert!(chart.remove_legend_indicator(LegendItem::BigTrades));
    assert_eq!(chart.order_flow_settings().big_trades, None);
    assert!(
        !chart
            .legend_rows()
            .iter()
            .any(|row| row.item == LegendItem::BigTrades)
    );
    apply_two_print_tape(&mut chart);
    assert_eq!(chart.drawn_big_trades(), None);
    assert!(!chart.has_indicators());
}

#[test]
fn big_trades_settings_restyle_the_drawn_indicator_in_place() {
    let (mut chart, id) = candle_chart_with_big_trades(BigTradesSettings::default());
    assert!(chart.set_legend_item_visible(LegendItem::BigTrades, false));
    assert!(
        !chart
            .order_flow_settings()
            .big_trades
            .expect("added")
            .visible
    );
    assert_eq!(chart.drawn_big_trades(), Some(id));
    assert!(
        !chart
            .engine
            .big_trades_options(id)
            .expect("options")
            .visible
    );
    let mut settings = chart.order_flow_settings();
    settings.big_trades = Some(BigTradesSettings {
        filter: BigTradesFilter::Fixed {
            minimum_volume: 2.0,
        },
        size: BigTradesSize::Large,
        show_volume: false,
        visible: true,
    });
    assert!(chart.set_order_flow_settings(settings).expect("restyle"));
    assert_eq!(chart.drawn_big_trades(), Some(id));
    let options = chart.engine.big_trades_options(id).expect("options");
    assert_eq!(options.size, BigTradesSize::Large);
    assert!(!options.show_volume && options.visible);
    assert_eq!(chart.big_trades_threshold(), Some(2.0));
    assert_eq!(
        chart
            .engine
            .big_trades_snapshot(id)
            .expect("snapshot")
            .bubbles
            .len(),
        2
    );
    let mut invalid = settings;
    invalid.big_trades = Some(BigTradesSettings {
        filter: BigTradesFilter::Fixed {
            minimum_volume: 0.0,
        },
        ..BigTradesSettings::default()
    });
    assert!(chart.set_order_flow_settings(invalid).is_err());
    assert_eq!(chart.order_flow_settings(), settings);

    chart.set_theme(AerisTheme::light());
    assert_eq!(chart.drawn_big_trades(), Some(id));
    assert_eq!(
        chart
            .engine
            .big_trades_options(id)
            .expect("options")
            .buy_color,
        AerisTheme::light().colors.buy_bubble.css_rgba()
    );
}

#[test]
#[ignore = "manual release-mode order-flow burst frame measurement"]
fn measured_order_flow_burst_frame_work_stays_inside_one_frame() {
    const BURST_FRAMES: u64 = 512;
    const TRADES_PER_FRAME: u64 = 128;
    const FRAME_BUDGET_NANOS: u128 = 16_000_000;
    let mut chart = AerisChartView::empty();
    chart.set_chart_type(ChartType::Footprint);
    let mut trades = Vec::with_capacity(
        usize::try_from(BURST_FRAMES * TRADES_PER_FRAME).expect("bounded burst"),
    );
    let burst_started = std::time::Instant::now();
    let mut maximum_frame_nanos = 0_u128;
    for frame in 0..BURST_FRAMES {
        let frame_start = trades.len();
        for offset in 0..TRADES_PER_FRAME {
            let ordinal = frame * TRADES_PER_FRAME + offset + 1;
            let mut trade = order_flow_trade(
                ordinal,
                i64::try_from(ordinal * 1_000).expect("bounded timestamp"),
                1.0 + (ordinal % 20).to_f64().expect("small volume"),
            );
            trade.price = 100.0 + (ordinal % 64).to_f64().expect("small price") * 0.25;
            trades.push(trade);
        }
        let frame_started = std::time::Instant::now();
        chart
            .apply_order_flow_trades(
                "instrument:burst",
                7,
                OrderFlowAggregation::TimeMicros(60_000_000),
                0.25,
                &trades[frame_start..],
                if frame == 0 {
                    OrderFlowTapeChange::ReplaceWindow
                } else {
                    OrderFlowTapeChange::Append
                },
            )
            .expect("bounded tape applies");
        std::hint::black_box(chart.engine.build_frame());
        maximum_frame_nanos = maximum_frame_nanos.max(frame_started.elapsed().as_nanos());
    }
    let elapsed = burst_started.elapsed();
    eprintln!(
        "Order-flow burst: {} trades across {BURST_FRAMES} frames in {elapsed:?}; max frame={}ns",
        trades.len(),
        maximum_frame_nanos
    );

    assert_eq!(
        trades.len(),
        usize::try_from(BURST_FRAMES * TRADES_PER_FRAME).expect("bounded burst")
    );
    assert!(maximum_frame_nanos <= FRAME_BUDGET_NANOS);
}

fn series_entry(chart: &AerisChartView, id: u32) -> &aeris_charts_engine::SeriesEntry {
    chart
        .engine
        .series_entries()
        .iter()
        .find(|series| series.id == id && !series.removed)
        .expect("live series identity resolves")
}

fn legend_text(row: &LegendRow) -> String {
    row.values
        .iter()
        .map(|value| value.text.as_str())
        .collect::<Vec<_>>()
        .join(" ")
}

/// The chart paints the platform palette of `platform` over the Aeris Charts theme of its mode.
fn assert_platform_chart_theme(chart: &AerisChartView, platform: &AerisTheme) {
    let mut reference = ChartEngine::new(1.0, 1.0, 1.0);
    reference.set_theme(chart_theme(platform.mode));
    let expected = reference.options.get();
    let palette = PresetPalette::for_platform(platform);
    let defaults = palette.defaults();
    let layout = palette.layout_patch();
    let options = chart.engine.options.get();
    assert_eq!(options.layout.background.color, defaults.background);
    assert_eq!(options.layout.text_color, defaults.text);
    assert_eq!(
        options.layout.muted_text_color,
        layout["mutedTextColor"]
            .as_str()
            .expect("muted text is a color")
    );
    assert_eq!(
        options.left_price_scale.text_color.as_deref(),
        Some(defaults.text.as_str())
    );
    assert_eq!(
        options.right_price_scale.text_color.as_deref(),
        Some(defaults.text.as_str())
    );
    assert_eq!(
        options.layout.font_family,
        aeris_design_system::platform_numeric_font_stack()
    );
    assert_eq!(
        options.layout.font_weight,
        aeris_design_system::platform_typography()
            .weight(aeris_design_system::TypographyRole::Normal)
    );
    assert_eq!(
        options.watermark.font_family,
        aeris_design_system::platform_font_stack()
    );
    assert_eq!(options.grid.vert_lines.color, defaults.grid);
    assert_eq!(options.crosshair.vert_line.color, defaults.crosshair);
    assert_eq!(
        options.crosshair.vert_line.label_background_color,
        expected.crosshair.vert_line.label_background_color
    );
    assert_eq!(options.layout.bullish_color, defaults.bullish);
    assert_eq!(options.layout.bearish_color, defaults.bearish);
}

fn visible_series_point(chart: &AerisChartView, id: u32) -> (f64, f64) {
    chart
        .engine
        .series_data(id)
        .into_iter()
        .rev()
        .find_map(|point| {
            let x = chart.engine.time_to_coordinate(point.time.to_f64()?)?;
            let y = chart.engine.series_price_to_coordinate(id, point.close)?;
            (x >= 0.0 && x <= chart.engine.pane_w && y >= 0.0 && y <= chart.engine.pane_h)
                .then_some((x, y))
        })
        .expect("series has a visible point")
}

#[test]
fn crosshair_alert_action_reaches_the_host_with_aeris_charts_price_context() {
    let mut chart = interactive_chart();
    let price = chart
        .engine
        .series_data(0)
        .last()
        .expect("fixture price")
        .close;
    let y = chart
        .engine
        .series_price_to_coordinate(0, price)
        .expect("price coordinate");
    let center = chart.engine.pane_w / 2.0;
    hover(&mut chart, center, y);
    let action_x = (-100..=4_096)
        .map(f64::from)
        .find(|x| chart.engine.alert_create_hit_at(*x, y))
        .expect("alert action is hit-testable");
    hover(&mut chart, action_x, y);
    assert_eq!(cursor(&chart), ChartCursor::Pointer);
    click(&mut chart, action_x, y);
    let requests = chart.take_alert_create_requests();
    assert_eq!(requests.len(), 1);
    assert!((requests[0].price - price).abs() < f64::EPSILON);
    assert_eq!(
        requests[0].condition,
        aeris_charts_engine::AlertCondition::Crossing
    );
}

#[test]
fn empty_chart_surface_accepts_its_first_real_snapshot() {
    let mut chart = AerisChartView::empty();
    assert!(!chart.has_market_data());
    assert_eq!(chart.queued_replay_update_count(), 0);
    assert_eq!(chart.expected_replay_sequence(), None);
    assert_eq!(chart.replay_bridge_metrics(), ChartBridgeMetrics::default());
    assert!(chart.latest_market_provenance().is_none());

    let replay = EmbeddedReplaySource
        .load_snapshot(LoadEmbeddedReplay { bar_count: 16 })
        .expect("embedded replay validates");
    chart.load_replay(&replay).expect("first snapshot installs");
    assert!(chart.has_market_data());
    assert_eq!(series_entry(&chart, 0).title, "AXF");
    assert_eq!(chart.legend_rows()[0].title, "AXF · 1m · XNAS");
    assert_eq!(
        chart.expected_replay_sequence(),
        replay.stream().last_sequence().checked_add(1)
    );
    assert!(chart.latest_market_provenance().is_some());
}

#[test]
fn externally_applied_time_range_is_not_echoed_to_the_link_coordinator() {
    let replay = EmbeddedReplaySource
        .load_snapshot(LoadEmbeddedReplay { bar_count: 16 })
        .expect("embedded replay validates");
    let mut source = AerisChartView::with_replay(&replay);
    let mut target = AerisChartView::with_replay(&replay);
    for chart in [&mut source, &mut target] {
        chart
            .engine
            .recompute_layout_with_measure(true, |_, _| 48.0, |_, _| 48.0);
        chart.engine.fit_content();
        chart
            .engine
            .recompute_layout_with_measure(true, |_, _| 48.0, |_, _| 48.0);
    }
    let times = source
        .engine
        .data_layer()
        .series_data(0)
        .expect("primary series")
        .0;
    let from = times[3].to_f64().expect("time");
    let to = times[9].to_f64().expect("time");
    source.engine.set_visible_time_range(from, to);
    let event = source
        .take_sync_events()
        .into_iter()
        .find(|event| {
            matches!(
                event.kind,
                aeris_charts_engine::ChartSyncEventKind::VisibleTimeRange { .. }
            )
        })
        .expect("local range event");
    target.apply_external_sync_event(&event.kind);
    assert_eq!(
        target.take_sync_events(),
        [] as [aeris_charts_engine::ChartSyncEvent; 0]
    );
    assert_eq!(target.engine.visible_time_range(), Some((from, to)));
}

#[test]
fn a_linked_crosshair_names_the_instrument_so_other_symbols_share_only_its_time() {
    let replay = EmbeddedReplaySource
        .load_snapshot(LoadEmbeddedReplay { bar_count: 16 })
        .expect("embedded replay validates");
    let mut chart = AerisChartView::with_replay(&replay);
    chart
        .engine
        .recompute_layout_with_measure(true, |_, _| 48.0, |_, _| 48.0);
    chart.engine.fit_content();
    let time = chart
        .engine
        .data_layer()
        .series_data(0)
        .expect("primary series")
        .0[4]
        .to_f64()
        .expect("time");
    assert!(chart.engine.set_crosshair_position(1.0, time, 0));
    let price_key = chart
        .take_sync_events()
        .into_iter()
        .find_map(|event| match event.kind {
            aeris_charts_engine::ChartSyncEventKind::Crosshair { position } => position.price_key,
            _ => None,
        });
    assert_eq!(
        price_key.as_deref(),
        Some(replay.instrument().instrument_id.as_str())
    );
}

#[test]
fn covering_forming_snapshot_recovers_the_aeris_charts_view_without_a_new_candle() {
    let baseline = EmbeddedReplaySource
        .load_snapshot(LoadEmbeddedReplay { bar_count: 2 })
        .expect("replay");
    let mut chart = AerisChartView::with_replay(&baseline);
    chart.mark_replay_stream_invalid();
    let mut request_id = 0;
    assert!(
        chart
            .try_dispatch_replay_recovery(|request| {
                request_id = request.request_id;
                Ok::<(), ()>(())
            })
            .expect("dispatch")
    );
    let fresh = baseline
        .clone()
        .try_with_publication_generation(baseline.evidence().publication_generation + 1)
        .expect("forming revision");
    assert!(
        chart
            .install_replay_recovery(request_id, &fresh)
            .expect("install")
    );
    assert!(!chart.replay_bridge_metrics().recovery_pending);
    assert!(!chart.replay_bridge_metrics().snapshot_required);
    assert_eq!(
        chart.expected_replay_sequence(),
        fresh.evidence().last_sequence.checked_add(1)
    );
    assert_eq!(chart.engine.series_data(0).len(), 2);
}

#[test]
fn host_chart_type_survives_snapshot_install() {
    let replay = EmbeddedReplaySource
        .load_snapshot(LoadEmbeddedReplay { bar_count: 16 })
        .expect("embedded replay validates");
    let mut chart = AerisChartView::empty();
    assert_eq!(chart.chart_type(), ChartType::Candles);
    chart.set_chart_type(ChartType::Line);
    assert_eq!(chart.chart_type(), ChartType::Line);
    assert_eq!(
        series_entry(&chart, 0).kind,
        aeris_charts_engine::SeriesKind::Line
    );

    chart.load_replay(&replay).expect("first snapshot installs");
    assert_eq!(chart.chart_type(), ChartType::Line);
    assert_eq!(
        series_entry(&chart, 0).kind,
        aeris_charts_engine::SeriesKind::Line
    );
    assert_eq!(
        series_entry(&chart, chart.product_series.volume).kind,
        aeris_charts_engine::SeriesKind::Histogram
    );
}

#[test]
fn line_with_markers_survives_replay_and_appearance_reset_without_leaking_to_other_types() {
    let replay = EmbeddedReplaySource
        .load_snapshot(LoadEmbeddedReplay { bar_count: 16 })
        .expect("embedded replay validates");
    let mut chart = AerisChartView::empty();

    assert_eq!(
        ChartType::from_identifier("line_with_markers"),
        Some(ChartType::LineWithMarkers)
    );
    assert!(ChartType::ALL.contains(&ChartType::LineWithMarkers));
    chart.set_chart_type(ChartType::LineWithMarkers);
    assert_eq!(
        series_entry(&chart, 0).kind,
        aeris_charts_engine::SeriesKind::Line
    );
    assert!(series_entry(&chart, 0).point_markers);

    chart.load_replay(&replay).expect("snapshot installs");
    assert_eq!(chart.chart_type(), ChartType::LineWithMarkers);
    assert!(series_entry(&chart, 0).point_markers);
    let bars = chart.engine.series_data(0).len();

    chart.reset_appearance_settings();
    assert!(series_entry(&chart, 0).point_markers);
    chart.set_chart_type(ChartType::Line);
    assert!(!series_entry(&chart, 0).point_markers);
    chart.set_chart_type(ChartType::LineWithMarkers);
    assert!(series_entry(&chart, 0).point_markers);
    chart.set_chart_type(ChartType::Candles);
    assert!(!series_entry(&chart, 0).point_markers);
    assert_eq!(chart.engine.series_data(0).len(), bars);
}

fn heikin_ashi_projection(chart: &AerisChartView) -> bool {
    chart
        .engine
        .series
        .iter()
        .find(|series| series.id == 0 && !series.removed)
        .expect("product price series")
        .heikin_ashi
}

#[test]
fn heikin_ashi_is_the_engine_projection_of_the_unchanged_product_bars() {
    let replay = EmbeddedReplaySource
        .load_snapshot(LoadEmbeddedReplay { bar_count: 16 })
        .expect("embedded replay validates");
    assert_eq!(
        ChartType::from_identifier("heikin_ashi"),
        Some(ChartType::HeikinAshi)
    );
    assert_eq!(ChartType::HeikinAshi.label(), "Heikin Ashi");
    let mut chart = AerisChartView::empty();
    chart.set_chart_type(ChartType::HeikinAshi);
    assert_eq!(
        series_entry(&chart, 0).kind,
        aeris_charts_engine::SeriesKind::Candlestick
    );
    assert!(heikin_ashi_projection(&chart));

    chart.load_replay(&replay).expect("snapshot installs");
    assert_eq!(chart.chart_type(), ChartType::HeikinAshi);
    assert!(heikin_ashi_projection(&chart));
    let raw = replay
        .bars()
        .iter()
        .map(|item| crate::engine_bridge::fixed_price(item.value().close, chart.price_divisor))
        .collect::<Vec<_>>();
    let closes = chart
        .engine
        .series_data(0)
        .into_iter()
        .map(|point| point.close)
        .collect::<Vec<_>>();
    assert_eq!(closes, raw, "the price series keeps the product's own OHLC");

    chart.reset_appearance_settings();
    assert!(heikin_ashi_projection(&chart));
    for other in [ChartType::Candles, ChartType::Bars, ChartType::Line] {
        chart.set_chart_type(other);
        assert!(!heikin_ashi_projection(&chart), "{other:?}");
    }
    chart.set_chart_type(ChartType::HeikinAshi);
    assert!(heikin_ashi_projection(&chart));
}

#[test]
fn hollow_candles_are_engine_owned_and_never_leak_into_the_user_appearance() {
    let replay = EmbeddedReplaySource
        .load_snapshot(LoadEmbeddedReplay { bar_count: 16 })
        .expect("embedded replay validates");
    let mut chart = AerisChartView::empty();
    chart.load_replay(&replay).expect("snapshot installs");
    let solid = chart.appearance_settings();
    for (chart_type, identifier) in [
        (ChartType::HollowCandles, "hollow_candles"),
        (ChartType::HollowCandlesBullish, "hollow_candles_bullish"),
        (ChartType::HollowCandlesBearish, "hollow_candles_bearish"),
    ] {
        assert_eq!(ChartType::from_identifier(identifier), Some(chart_type));
        assert!(ChartType::ALL.contains(&chart_type));
    }

    chart.set_chart_type(ChartType::HollowCandlesBullish);
    let series = series_entry(&chart, 0);
    assert_eq!(series.kind, aeris_charts_engine::SeriesKind::Candlestick);
    assert_eq!(
        chart.engine.candle_body(0),
        Some(aeris_charts_engine::CandleBody::HollowBullish)
    );
    assert_eq!(
        series.up_color.as_deref(),
        Some(chart.theme_defaults().bullish.as_str()),
        "the engine owns the hollow body; the series keeps its solid color, no transparent sentinel"
    );
    assert_eq!(
        series.border_up_color, None,
        "an unset frame follows the direction's solid body color inside the engine"
    );
    assert_eq!(
        chart.appearance_settings(),
        solid,
        "readback and persistence keep the user's colors"
    );

    chart.set_chart_type(ChartType::HollowCandles);
    assert_eq!(
        chart.engine.candle_body(0),
        Some(aeris_charts_engine::CandleBody::Hollow)
    );

    // The rendered frame: bodies stay unfilled while each frame carries its direction color.
    chart
        .engine
        .recompute_layout_with_measure(true, |_, _| 48.0, |_, _| 48.0);
    chart.engine.fit_content();
    chart
        .engine
        .recompute_layout_with_measure(true, |_, _| 48.0, |_, _| 48.0);
    let defaults = chart.theme_defaults();
    let parse = |color, theme_color| {
        aeris_charts_render::color::Color::parse_css(&effective_color(color, theme_color))
            .expect("theme color parses")
    };
    let up = parse(&solid.up_color, &defaults.bullish);
    let down = parse(&solid.down_color, &defaults.bearish);
    let frame = chart.engine.build_frame();
    let main = &frame.panes[0].main;
    assert!(
        main.iter()
            .any(|prim| matches!(prim, Prim::Rect { rect, color } if rect.w > 2 && color.a() == 0)),
        "hollow bodies stay unfilled"
    );
    assert!(
        main.iter().any(
            |prim| matches!(prim, Prim::RectFrame { color, .. } if *color == up || *color == down)
        ),
        "the body frame carries the direction color"
    );
    assert!(
        !main.iter().any(|prim| matches!(prim, Prim::Rect { rect, color } if rect.w > 2 && (*color == up || *color == down))),
        "no solid body fill survives a hollow chart type"
    );

    // A theme switch repins only the body to the new palette; frames keep following it.
    let other_theme = chart.platform.toggled();
    chart.set_theme(other_theme);
    let series = series_entry(&chart, 0);
    assert_eq!(
        series.up_color.as_deref(),
        Some(chart.theme_defaults().bullish.as_str())
    );
    assert_eq!(series.border_down_color, None);
    assert_eq!(
        chart.engine.candle_body(0),
        Some(aeris_charts_engine::CandleBody::Hollow)
    );

    // A user color edit while hollow is stored as the body color; the engine paints it on the
    // frame and wick, and solid candles keep it.
    let mut edited = chart.appearance_settings();
    edited.up_color = aeris_charts_engine::AppearanceColor::Custom("#123456".into());
    assert!(chart.set_series_appearance_settings(&edited));
    assert_eq!(series_entry(&chart, 0).up_color.as_deref(), Some("#123456"));
    let frame = chart.engine.build_frame();
    assert!(
        frame.panes[0].main.iter().any(|prim| matches!(prim, Prim::RectFrame { color, .. } if *color == aeris_charts_render::color::Color::rgb(0x12, 0x34, 0x56))),
        "a body color edit while hollow becomes the frame color"
    );
    chart.set_chart_type(ChartType::Candles);
    assert_eq!(series_entry(&chart, 0).up_color.as_deref(), Some("#123456"));
    assert_eq!(chart.appearance_settings().up_color, edited.up_color);
    assert_eq!(
        chart.engine.candle_body(0),
        Some(aeris_charts_engine::CandleBody::Solid)
    );
}

#[test]
fn a_trading_projection_without_an_account_still_names_the_instrument_tick() {
    let mut chart = AerisChartView::empty();
    chart
        .set_trading_snapshot(TradingSnapshot::default())
        .expect("empty projection installs");
    let tick = chart.price_tick_size();
    assert_eq!(chart.trading_snapshot().instrument.tick_size, Some(tick));
    // A projection that already names a tick keeps it.
    let mut named = TradingSnapshot::default();
    named.instrument.tick_size = Some(0.25);
    chart
        .set_trading_snapshot(named)
        .expect("projection installs");
    assert_eq!(chart.trading_snapshot().instrument.tick_size, Some(0.25));
}

#[test]
fn order_line_extension_changes_style_without_replacing_trading_state() {
    let mut chart = AerisChartView::empty();
    let before = chart.trading_snapshot();
    assert!(chart.order_lines_extend_left());
    assert_eq!(chart.set_order_lines_extend_left(false), Ok(true));
    assert!(!chart.order_lines_extend_left());
    assert_eq!(chart.trading_snapshot(), before);
    assert_eq!(chart.set_order_lines_extend_left(false), Ok(false));
    assert_eq!(chart.set_order_lines_extend_left(true), Ok(true));
    assert!(chart.order_lines_extend_left());
}

#[test]
fn session_plan_levels_are_bounded_transient_lines_restored_with_the_price_series() {
    let replay = EmbeddedReplaySource
        .load_snapshot(LoadEmbeddedReplay { bar_count: 16 })
        .expect("embedded replay validates");
    let mut chart = AerisChartView::with_replay(&replay);
    let levels = vec![
        (10_250.25, "opening range".to_string()),
        (10_200.0, "invalidation".to_string()),
    ];

    chart
        .replace_session_plan_levels(levels.clone())
        .expect("valid plan levels install");
    assert_eq!(chart.session_plan_levels(), levels);
    assert_eq!(series_entry(&chart, 0).price_lines.len(), 2);
    assert!(
        series_entry(&chart, 0)
            .price_lines
            .iter()
            .all(|line| line.title.starts_with("PLAN · "))
    );

    chart.set_chart_type(ChartType::Line);
    assert_eq!(chart.session_plan_levels(), levels);
    assert_eq!(series_entry(&chart, 0).price_lines.len(), 2);
    assert_eq!(chart.engine.drawings_json(), "[]");

    chart
        .replace_session_plan_levels(Vec::new())
        .expect("empty projection clears plan lines");
    assert_eq!(chart.session_plan_levels(), [] as [(f64, String); 0]);
    assert!(series_entry(&chart, 0).price_lines.is_empty());
}

#[test]
fn invalid_session_plan_level_projection_preserves_the_current_lines() {
    let mut chart = AerisChartView::new();
    let levels = vec![(100.0, "planned entry".to_string())];
    chart
        .replace_session_plan_levels(levels.clone())
        .expect("valid plan level installs");

    assert!(
        chart
            .replace_session_plan_levels(vec![(f64::NAN, "bad".to_string())])
            .is_err()
    );
    assert_eq!(chart.session_plan_levels(), levels);
    assert_eq!(series_entry(&chart, 0).price_lines.len(), 1);
}

#[test]
fn selected_price_precision_survives_snapshot_install_and_restores_a_replacement_chart() {
    let replay = EmbeddedReplaySource
        .load_snapshot(LoadEmbeddedReplay { bar_count: 16 })
        .expect("embedded replay validates");
    let mut chart = AerisChartView::empty();
    assert!(chart.apply_price_axis_menu_action(
        0,
        false,
        PriceAxisMenuAction::SetPrecision(Some(0))
    ));

    chart
        .load_replay(&replay)
        .expect("the first snapshot keeps chart presentation state");
    assert_eq!(chart.selected_price_precision(), Some(0));
    assert_eq!(series_entry(&chart, 0).price_format.precision, 0);

    let retained_precision = chart.selected_price_precision();
    let mut replacement = AerisChartView::with_replay(&replay);
    assert!(replacement.apply_price_axis_menu_action(
        0,
        false,
        PriceAxisMenuAction::SetPrecision(retained_precision)
    ));
    assert_eq!(replacement.selected_price_precision(), Some(0));
    assert_eq!(series_entry(&replacement, 0).price_format.precision, 0);
}

#[test]
fn brushable_area_composes_over_area_series_and_restores_ohlc() {
    let replay = EmbeddedReplaySource
        .load_snapshot(LoadEmbeddedReplay { bar_count: 16 })
        .expect("embedded replay validates");
    let mut chart = AerisChartView::with_replay(&replay);
    let original = chart.engine.series_data(0);
    assert_ne!(original, [] as [aeris_charts_engine::SeriesDataPoint; 0]);
    let original_high = original[0].high;

    chart.set_chart_type(ChartType::BrushableArea);
    assert_eq!(chart.chart_type(), ChartType::BrushableArea);
    assert_eq!(
        series_entry(&chart, 0).kind,
        aeris_charts_engine::SeriesKind::Area
    );
    assert_eq!(chart.engine.feature_series_kind(0), None);
    let aeris_line_width = serde_json::from_str::<serde_json::Value>(
        &chart
            .engine
            .series_options_json(0)
            .expect("brushable options"),
    )
    .expect("brushable options are JSON")["line_width"]
        .as_f64()
        .expect("Aeris Charts supplies a brushable line width");
    chart
        .engine
        .recompute_layout_with_measure(true, |_, _| 48.0, |_, _| 48.0);
    assert!(chart.engine.is_brushable_area(0));
    let start = chart.engine.time_scale.index_to_coordinate(2);
    let end = chart.engine.time_scale.index_to_coordinate(8);
    // A plain drag still pans; Shift+drag compares a range instead.
    let scroll = chart.engine.scroll_position();
    drag(&mut chart, (start, 200.0), (end, 200.0));
    assert_ne!(chart.engine.scroll_position().to_bits(), scroll.to_bits());
    assert_eq!(chart.engine.brushable_area_range(0), None);
    let start = chart.engine.time_scale.index_to_coordinate(2);
    let end = chart.engine.time_scale.index_to_coordinate(8);
    let scroll = chart.engine.scroll_position();
    drag_with(&mut chart, (start, 200.0), (end, 200.0), SHIFT);
    assert_eq!(chart.engine.scroll_position().to_bits(), scroll.to_bits());
    let selected = chart
        .engine
        .brushable_area_range(0)
        .expect("shift-drag installs a comparison range");
    assert!(selected.from < selected.to);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(
            &chart.engine.series_options_json(0).expect("area options")
        )
        .expect("area options are JSON")["line_width"]
            .as_f64(),
        Some(aeris_line_width)
    );

    chart.set_chart_type(ChartType::Candles);
    assert_eq!(
        series_entry(&chart, 0).kind,
        aeris_charts_engine::SeriesKind::Candlestick
    );
    assert_eq!(
        chart.engine.series_data(0)[0].high.to_bits(),
        original_high.to_bits()
    );
}

#[test]
fn calendar_month_snapshot_reaches_aeris_charts_with_variable_month_spacing() {
    let baseline = EmbeddedReplaySource
        .load_snapshot(LoadEmbeddedReplay { bar_count: 3 })
        .expect("fixture snapshot");
    let month_starts = [1_704_067_200_i64, 1_706_745_600, 1_709_251_200];
    let bars = baseline
        .bars()
        .iter()
        .zip(month_starts)
        .map(|(item, timestamp)| {
            let mut bar = *item.value();
            bar.exchange_timestamp_seconds = timestamp;
            bar.exchange_timestamp_unix_nanos = timestamp.saturating_mul(1_000_000_000);
            bar
        })
        .collect();
    let mut definition = baseline.bar_definition().clone();
    definition.definition_id = "rithmic:fixture:calendar-months:1".to_string();
    definition.interval_seconds = 0;
    definition.trades_per_bar = None;
    definition.calendar_months = Some(1);
    let replay = ReplaySnapshot::try_new(
        baseline.instrument().clone(),
        baseline.provenance(),
        definition,
        bars,
    )
    .expect("calendar snapshot validates");

    let chart = AerisChartView::with_replay(&replay);
    assert_eq!(series_entry(&chart, 0).title, "AXF");
    assert_eq!(chart.legend_rows()[0].title, "AXF · 1M · XNAS");
    let installed_times = chart
        .engine
        .series_data(0)
        .into_iter()
        .map(|point| point.time)
        .collect::<Vec<_>>();

    assert!(chart.has_market_data());
    assert_eq!(installed_times, month_starts);
    assert_ne!(
        month_starts[1] - month_starts[0],
        month_starts[2] - month_starts[1]
    );
}

#[test]
fn series_updates_dirty_layout_without_discarding_viewport_dimensions() {
    let mut chart = AerisChartView::new();
    chart.built_for = (1280.0, 720.0, 1.25);
    chart.layout_dirty = false;

    chart.invalidate_series_layout();

    assert_eq!(chart.built_for, (1280.0, 720.0, 1.25));
    assert!(chart.layout_dirty);
    assert_eq!(chart.frame.panes, [] as [aeris_charts_engine::FramePane; 0]);
    assert_eq!(chart.axis_prims, [] as [Prim; 0]);
}

#[test]
fn occluded_mouse_up_inside_chart_is_not_geometrically_outside() {
    let mut chart = interactive_chart();
    chart.viewport_bounds = Bounds::new(
        gpui::point(px(100.0), px(80.0)),
        gpui::size(px(640.0), px(360.0)),
    );

    assert!(!chart.release_outside_chart(gpui::point(px(420.0), px(240.0))));
    assert!(!chart.release_outside_chart(gpui::point(px(100.0), px(80.0))));
    assert!(!chart.release_outside_chart(gpui::point(px(739.0), px(439.0))));
    assert!(chart.release_outside_chart(gpui::point(px(99.0), px(240.0))));
    assert!(chart.release_outside_chart(gpui::point(px(420.0), px(441.0))));
}

#[test]
fn chart_applies_live_tail_replace_and_append_in_one_frame_boundary() {
    let replay = EmbeddedReplaySource
        .load_snapshot(LoadEmbeddedReplay { bar_count: 2 })
        .expect("embedded replay validates");
    let mut chart = AerisChartView::with_replay(&replay);
    let initial_expected = chart
        .expected_replay_sequence()
        .expect("snapshot establishes sequence");
    let source = replay.bars().last().cloned().expect("tail exists");
    let mut replacement_bar = *source.value();
    replacement_bar.close = replacement_bar.close.saturating_add(1);
    let mut replacement_provenance = source.provenance().clone();
    replacement_provenance.event_id = "tail-replacement".to_string();
    let replacement = ReplayTailUpdate::try_new(
        Provenanced::new(replacement_bar, replacement_provenance),
        replay.evidence().publication_generation + 1,
        true,
        ReplayTailOperation::Revise,
    )
    .expect("replacement validates");
    chart
        .try_queue_replay_update(ReplayStreamUpdate::Tail(replacement))
        .expect("replacement queues");
    chart.layout_dirty = false;
    assert_eq!(chart.apply_pending_data(), SeriesMutation::TailReplace);
    assert!(!chart.layout_dirty);
    assert_eq!(chart.expected_replay_sequence(), Some(initial_expected));
    assert_eq!(
        chart
            .latest_market_provenance()
            .map(|provenance| provenance.event_id.as_str()),
        Some("tail-replacement")
    );

    let appended = EmbeddedReplaySource
        .load_delta(initial_expected.saturating_sub(1))
        .expect("fixture delta loads")
        .expect("fixture delta exists");
    let appended = ReplayTailUpdate::try_new(
        appended.item().clone(),
        replay.evidence().publication_generation + 2,
        true,
        ReplayTailOperation::Append,
    )
    .expect("append validates");
    chart
        .try_queue_replay_update(ReplayStreamUpdate::Tail(appended))
        .expect("append queues");
    assert_eq!(chart.apply_pending_data(), SeriesMutation::Append);
    assert!(chart.layout_dirty);
    assert_eq!(
        chart.expected_replay_sequence(),
        initial_expected.checked_add(1)
    );
}

#[test]
fn undrawn_chart_applies_a_full_bridge_instead_of_requesting_a_resnapshot() {
    let replay = EmbeddedReplaySource
        .load_snapshot(LoadEmbeddedReplay { bar_count: 2 })
        .expect("embedded replay validates");
    let mut chart = AerisChartView::with_replay(&replay);
    let source = replay.bars().last().cloned().expect("tail exists");
    let mut bar = *source.value();
    // Several times the bridge capacity, with no frame draining it in between.
    for revision in 1..=200_u64 {
        bar.close = bar.close.saturating_add(1);
        bar.high = bar.high.max(bar.close);
        let mut provenance = source.provenance().clone();
        provenance.event_id = format!("revision-{revision}");
        let update = ReplayTailUpdate::try_new(
            Provenanced::new(bar, provenance),
            replay.evidence().publication_generation + revision,
            true,
            ReplayTailOperation::Revise,
        )
        .expect("revision validates");
        chart
            .try_queue_replay_update(ReplayStreamUpdate::Tail(update))
            .expect("an undrawn chart keeps accepting live updates");
    }

    let metrics = chart.replay_bridge_metrics();
    assert_eq!(metrics.queue_overflows, 0);
    assert_eq!(metrics.resnapshot_requests, 0);
    assert!(!metrics.recovery_pending);
    assert!(!metrics.snapshot_required);
    chart.apply_queued_replay_updates();
    assert_eq!(
        chart
            .latest_market_provenance()
            .map(|provenance| provenance.event_id.as_str()),
        Some("revision-200")
    );
}

#[test]
fn live_bars_stay_whitespace_under_a_footprint_and_return_on_candles() {
    let replay = EmbeddedReplaySource
        .load_snapshot(LoadEmbeddedReplay { bar_count: 2 })
        .expect("embedded replay validates");
    let mut chart = AerisChartView::with_replay(&replay);
    chart.set_chart_type(ChartType::Footprint);
    let expected = chart
        .expected_replay_sequence()
        .expect("snapshot establishes sequence");
    let appended = EmbeddedReplaySource
        .load_delta(expected.saturating_sub(1))
        .expect("fixture delta loads")
        .expect("fixture delta exists");
    let appended = ReplayTailUpdate::try_new(
        appended.item().clone(),
        replay.evidence().publication_generation + 1,
        true,
        ReplayTailOperation::Append,
    )
    .expect("append validates");
    chart
        .try_queue_replay_update(ReplayStreamUpdate::Tail(appended))
        .expect("append queues");
    assert_eq!(chart.apply_pending_data(), SeriesMutation::Append);
    let (times, columns) = chart
        .engine
        .data_layer()
        .series_data(0)
        .expect("price data");
    assert_eq!(times.len(), 3);
    assert!(
        columns
            .iter()
            .all(|column| column.iter().all(|value| value.is_nan())),
        "a live bar must not draw a candle under the footprint"
    );

    chart.set_chart_type(ChartType::Candles);
    let (_, columns) = chart
        .engine
        .data_layer()
        .series_data(0)
        .expect("price data");
    assert!(
        columns
            .iter()
            .all(|column| column.iter().all(|value| value.is_finite()))
    );
}

#[cfg(feature = "diagnostics")]
#[test]
fn snapshot_installation_records_queued_and_direct_foreground_durations() {
    let replay = EmbeddedReplaySource
        .load_snapshot(LoadEmbeddedReplay { bar_count: 64 })
        .expect("fixture validates");
    let replacement = EmbeddedReplaySource
        .load_snapshot(LoadEmbeddedReplay { bar_count: 65 })
        .expect("replacement fixture validates")
        .try_with_publication_generation(replay.evidence().publication_generation.saturating_add(1))
        .expect("replacement generation validates");
    let mut chart = AerisChartView::with_replay(&replay);

    assert!(
        chart
            .try_queue_replay_update(ReplayStreamUpdate::Snapshot(replacement))
            .is_ok()
    );
    chart.apply_pending_data();

    assert!(chart.take_snapshot_installation_nanos().is_some());
    assert_eq!(chart.take_snapshot_installation_nanos(), None);

    let direct_replacement = EmbeddedReplaySource
        .load_snapshot(LoadEmbeddedReplay { bar_count: 66 })
        .expect("direct replacement fixture validates")
        .try_with_publication_generation(replay.evidence().publication_generation.saturating_add(2))
        .expect("direct replacement generation validates");
    chart
        .load_replay(&direct_replacement)
        .expect("direct replacement installs");
    assert!(chart.take_snapshot_installation_nanos().is_some());
    assert_eq!(chart.take_snapshot_installation_nanos(), None);
}

#[test]
fn visible_time_range_roundtrips_through_persistent_unix_nanos() {
    let mut chart = interactive_chart();
    let (start, end) = chart
        .visible_time_range_unix_nanos()
        .expect("interactive chart has a viewport");
    let restored = (start + 60_000_000_000, end - 60_000_000_000);
    assert!(chart.set_visible_time_range_unix_nanos(restored.0, restored.1));
    assert_eq!(chart.visible_time_range_unix_nanos(), Some(restored));
}

#[test]
fn visible_time_range_extrapolates_past_loaded_history_for_backfill() {
    let mut chart = interactive_chart();
    let first = chart
        .engine
        .series_data(0)
        .first()
        .and_then(|point| point.time.to_i64())
        .expect("fixture first timestamp");
    chart.engine.set_visible_logical_range(-20.0, 20.0);
    let first_seconds = first.to_f64().expect("fixture timestamp converts");
    let clamped_start = chart
        .engine
        .visible_time_range()
        .expect("clamped Aeris Charts viewport")
        .0;
    assert!((clamped_start - first_seconds).abs() < f64::EPSILON);
    let (start, _) = chart
        .visible_time_range_unix_nanos()
        .expect("host viewport extrapolates");
    assert!(start < first.saturating_mul(1_000_000_000));
}

#[test]
fn chart_series_retention_is_owned_by_market_runtime() {
    let chart = interactive_chart();
    assert_eq!(chart.engine.series_max_points(0), None);
    assert_eq!(
        chart.engine.series_max_points(chart.product_series.volume),
        None
    );
}

#[test]
fn aeris_charts_theme_owns_chart_cosmetics_and_series_defaults() {
    let chart = AerisChartView::empty();
    let series = &chart.engine.series[0];
    assert_platform_chart_theme(&chart, &AerisTheme::dark());
    let defaults = chart.theme_defaults();
    assert!(series.line_color.is_none());
    assert_eq!(series.up_color.as_deref(), Some(defaults.bullish.as_str()));
    assert_eq!(
        series.down_color.as_deref(),
        Some(defaults.bearish.as_str())
    );
    assert!(series.wick_up_color.is_none());
    assert!(series.wick_down_color.is_none());
    assert!(series.border_up_color.is_none());
    assert!(series.border_down_color.is_none());
}

#[test]
fn chart_legend_text_colors_project_platform_chrome() {
    for platform in [
        AerisTheme::light(),
        AerisTheme::dark(),
        AerisTheme::resolve(ThemePreset::Normal, ThemeMode::Light),
    ] {
        let palette = legend_palette(&platform);
        let colors = platform.colors;
        assert_eq!(palette.text, gpui_theme_color(colors.text_default));
        assert_eq!(palette.muted, gpui_theme_color(colors.text_secondary));
        assert_eq!(palette.hover, gpui_theme_color(colors.hover_bg));
        assert_eq!(palette.danger, gpui_theme_color(colors.danger));
    }
}

#[test]
fn last_value_cluster_uses_instrument_title_and_host_clock() {
    let mut chart = interactive_chart();
    let series = series_entry(&chart, 0);
    assert_eq!(series.title, "AXF");
    assert!(series.title_visible);
    assert!(series.countdown_visible);
    assert!(series.last_value_visible);

    let last_time = chart
        .engine
        .series_data(0)
        .last()
        .expect("replay has bars")
        .time
        .to_f64()
        .expect("bar time fits f64");
    let measure =
        |text: &str, _bold: bool| f64::from(u32::try_from(text.len()).unwrap_or(u32::MAX)) * 7.0;
    let _ = chart.engine.build_axis_frame(80.0, measure, measure);
    assert!(!chart.engine.frame_requires_axis());
    chart.pin_host_clock();
    assert!(chart.engine.frame_requires_axis());
    chart.engine.set_now_seconds(last_time + 10.0);
    let texts: Vec<String> = chart
        .engine
        .build_axis_frame(80.0, measure, measure)
        .labels
        .into_iter()
        .map(|label| label.text)
        .collect();
    assert!(
        texts.iter().any(|text| text == "AXF"),
        "title chip missing from last-value cluster: {texts:?}"
    );
    assert!(
        texts.iter().any(|text| text == "00:50"),
        "countdown missing from last-value cluster: {texts:?}"
    );
}

#[test]
fn the_symbol_name_label_toggle_works_on_a_footprint_chart() {
    let mut chart = interactive_chart();
    let last_micros = chart
        .engine
        .series_data(0)
        .last()
        .expect("replay has bars")
        .time
        .to_i64()
        .expect("bar time fits i64")
        * 1_000_000;
    chart.set_chart_type(ChartType::Footprint);
    chart
        .apply_order_flow_trades(
            "instrument:test",
            7,
            OrderFlowAggregation::TimeMicros(60_000_000),
            0.25,
            &[order_flow_trade(1, last_micros, 2.0)],
            OrderFlowTapeChange::ReplaceWindow,
        )
        .unwrap();
    let measure =
        |text: &str, _bold: bool| f64::from(u32::try_from(text.len()).unwrap_or(u32::MAX)) * 7.0;
    let axis_texts = |chart: &mut AerisChartView| -> Vec<String> {
        chart
            .engine
            .recompute_layout_with_measure(true, measure, measure);
        chart
            .engine
            .build_axis_frame(80.0, measure, measure)
            .labels
            .into_iter()
            .map(|label| label.text)
            .collect()
    };
    let texts = axis_texts(&mut chart);
    assert!(
        texts.iter().any(|text| text == "AXF"),
        "the footprint's price label lacks the symbol name: {texts:?}"
    );

    assert!(chart.apply_price_axis_menu_action(0, false, PriceAxisMenuAction::ToggleTitle));
    assert!(
        !chart
            .price_axis_menu_state(0, false)
            .unwrap()
            .enabled(PriceAxisMenuState::TITLE)
    );
    let texts = axis_texts(&mut chart);
    assert!(!texts.iter().any(|text| text == "AXF"), "{texts:?}");

    assert!(chart.apply_price_axis_menu_action(0, false, PriceAxisMenuAction::ToggleTitle));
    let texts = axis_texts(&mut chart);
    assert!(texts.iter().any(|text| text == "AXF"), "{texts:?}");
}

#[test]
fn the_symbol_legend_reports_a_load_only_when_it_turns_over() {
    let mut chart = AerisChartView::empty();
    assert!(!chart.asset_loading.is_present());
    assert!(chart.set_asset_loading(true));
    assert!(chart.asset_loading.is_present());
    // The host mirrors its lifecycle on every poll, so a repeat must not ask
    // for a repaint the surface does not need.
    assert!(!chart.set_asset_loading(true));
    assert!(chart.set_asset_loading(false));
    assert!(!chart.asset_loading.is_present());
}

#[test]
fn indicator_clusters_never_carry_the_candle_close_countdown() {
    let mut chart = interactive_chart();
    for indicator in ChartIndicator::ALL {
        let ids = chart
            .add_indicator(indicator)
            .expect("catalog indicator is available");
        for id in ids {
            assert!(
                !series_entry(&chart, id).countdown_visible,
                "{indicator:?} output {id} counts down to a bar close it does not own"
            );
        }
    }
    assert!(series_entry(&chart, 0).countdown_visible);
}

#[test]
fn every_builtin_indicator_is_created_restored_and_persisted_by_identifier() {
    for builtin in BuiltinIndicator::ALL {
        let indicator = ChartIndicator::Builtin(builtin);
        assert_eq!(
            ChartIndicator::from_identifier(indicator.identifier()),
            Some(indicator),
            "{builtin:?} identifier must round-trip"
        );
        let mut chart = interactive_chart();
        let ids = chart
            .add_indicator(indicator)
            .unwrap_or_else(|error| panic!("{builtin:?} is rejected: {error}"));
        assert!(!ids.is_empty(), "{builtin:?} creates no outputs");
        let states = chart.indicator_states();
        assert_eq!(
            states
                .iter()
                .map(|state| state.indicator)
                .collect::<Vec<_>>(),
            vec![indicator],
            "{builtin:?} must be reported as itself"
        );

        let mut restored = interactive_chart();
        let hidden = ChartIndicatorState {
            visible: false,
            ..states[0].clone()
        };
        restored
            .restore_indicator_states(std::slice::from_ref(&hidden))
            .unwrap_or_else(|error| panic!("{builtin:?} does not restore: {error}"));
        assert_eq!(restored.indicator_states(), vec![hidden]);
    }
    assert_eq!(ChartIndicator::from_identifier("not_an_indicator"), None);
    for retired in [
        "ema_ribbon",
        "market_structure",
        "fair_value_gaps",
        "order_blocks",
    ] {
        assert_eq!(ChartIndicator::from_identifier(retired), None, "{retired}");
    }
}

#[test]
fn depth_heatmap_records_book_history_and_follows_the_touch() {
    let mut chart = interactive_chart();
    let book = |mid: f64, size: f64| {
        (
            vec![ChartDepthLevel {
                price: mid - 0.5,
                size,
                order_count: None,
            }],
            vec![ChartDepthLevel {
                price: mid + 0.5,
                size: size + 2.0,
                order_count: None,
            }],
        )
    };
    let (bids, asks) = book(100.0, 4.0);
    chart
        .apply_depth_heatmap("BTC", 0.5, 1_000_000, bids.clone(), asks.clone())
        .expect("an absent heatmap ignores the book");
    assert_eq!(chart.depth_heatmap_window(), None);

    assert!(
        chart
            .set_order_flow_settings(OrderFlowSettings {
                depth_heatmap: Some(DepthHeatmapSettings::default()),
                ..chart.order_flow_settings()
            })
            .expect("valid settings")
    );
    chart
        .apply_depth_heatmap("BTC", 0.5, 1_000_000, bids, asks)
        .expect("book recorded");
    assert_eq!(chart.depth_heatmap_window(), Some((200, 6.0)));
    assert!(
        chart
            .legend_rows()
            .iter()
            .any(|row| row.item == LegendItem::DepthHeatmap && !row.settings_available)
    );

    // A small drift and a backwards clock keep the window; a size twice the scale rebuilds it.
    let (bids, asks) = book(110.0, 4.0);
    chart
        .apply_depth_heatmap("BTC", 0.5, 500_000, bids, asks)
        .expect("held timestamp");
    assert_eq!(chart.depth_heatmap_window(), Some((200, 6.0)));
    let (bids, asks) = book(110.0, 20.0);
    chart
        .apply_depth_heatmap("BTC", 0.5, 2_000_000, bids, asks)
        .expect("larger book");
    assert_eq!(chart.depth_heatmap_window(), Some((220, 22.0)));
    let (bids, asks) = book(500.0, 20.0);
    chart
        .apply_depth_heatmap("BTC", 0.5, 3_000_000, bids, asks)
        .expect("moved touch");
    assert_eq!(chart.depth_heatmap_window(), Some((1_000, 22.0)));

    assert!(chart.set_legend_item_visible(LegendItem::DepthHeatmap, false));
    assert_eq!(chart.depth_heatmap_window(), None);
    assert!(chart.remove_legend_indicator(LegendItem::DepthHeatmap));
    assert_eq!(chart.order_flow_settings().depth_heatmap, None);
    assert!(!chart.has_indicators());
}

#[test]
fn price_axis_menu_controls_aeris_charts_series_chrome_and_scale() {
    let mut chart = interactive_chart();
    let sma = chart
        .add_indicator(ChartIndicator::Sma)
        .expect("sma is available");
    let volume_precision = series_entry(&chart, chart.product_series.volume)
        .price_format
        .precision;
    let state = chart
        .price_axis_menu_state(0, false)
        .expect("right price scale");
    assert!(state.enabled(PriceAxisMenuState::PRICE_LINE));
    assert!(state.enabled(PriceAxisMenuState::LAST_VALUE));
    assert!(state.enabled(PriceAxisMenuState::TITLE));
    assert!(state.enabled(PriceAxisMenuState::COUNTDOWN));
    assert!(state.enabled(PriceAxisMenuState::AUTO_SCALE));
    assert!(!state.enabled(PriceAxisMenuState::INVERT_SCALE));
    assert!(!state.left);
    assert_eq!(state.mode, 0);
    assert_eq!(state.precision, None);
    assert!(state.enabled(PriceAxisMenuState::INDICATOR_NAMES));
    assert!(state.enabled(PriceAxisMenuState::INDICATOR_VALUES));
    assert!(!state.enabled(PriceAxisMenuState::INDICATOR_PRICE_LINES));
    assert!(!series_entry(&chart, sma[0]).price_line_visible);
    assert!(state.enabled(PriceAxisMenuState::ALIGN_LABELS));
    assert!(!state.enabled(PriceAxisMenuState::BID_ASK));

    assert!(chart.apply_price_axis_menu_action(0, false, PriceAxisMenuAction::ToggleTitle));
    assert!(
        !chart
            .price_axis_menu_state(0, false)
            .unwrap()
            .enabled(PriceAxisMenuState::TITLE)
    );
    assert!(chart.apply_price_axis_menu_action(
        0,
        false,
        PriceAxisMenuAction::ToggleIndicatorNameLabels
    ));
    assert!(!series_entry(&chart, sma[0]).title_visible);
    assert!(series_entry(&chart, sma[0]).last_value_visible);
    assert!(chart.apply_price_axis_menu_action(0, false, PriceAxisMenuAction::ToggleBidAsk));
    assert!(series_entry(&chart, 0).bid_ask_visible);
    assert!(chart.apply_price_axis_menu_action(0, false, PriceAxisMenuAction::ToggleAlignLabels));
    assert!(
        !chart
            .price_axis_menu_state(0, false)
            .unwrap()
            .enabled(PriceAxisMenuState::ALIGN_LABELS)
    );
    assert!(chart.apply_price_axis_menu_action(0, false, PriceAxisMenuAction::SetMode(1)));
    assert!(chart.apply_price_axis_menu_action(0, false, PriceAxisMenuAction::SetLeft(true)));
    let moved = chart
        .price_axis_menu_state(0, true)
        .expect("left price scale");
    assert!(moved.left);
    assert_eq!(moved.mode, 1);
    assert_eq!(
        series_entry(&chart, 0).price_scale_target,
        PriceScaleTarget::Left
    );
    assert!(chart.apply_price_axis_menu_action(
        0,
        true,
        PriceAxisMenuAction::SetPrecision(Some(0))
    ));
    assert_eq!(
        chart.price_axis_menu_state(0, true).unwrap().precision,
        Some(0)
    );
    assert_eq!(series_entry(&chart, 0).price_format.precision, 0);
    assert_eq!(series_entry(&chart, sma[0]).price_format.precision, 0);
    assert_eq!(
        series_entry(&chart, chart.product_series.volume)
            .price_format
            .precision,
        volume_precision,
        "the main price-axis choice must not overwrite the overlay volume format"
    );

    let bands = chart
        .add_indicator(ChartIndicator::Bollinger)
        .expect("Bollinger Bands are available after selecting an explicit precision");
    assert!(
        bands
            .iter()
            .all(|id| series_entry(&chart, *id).price_format.precision == 0),
        "new price indicators must inherit the selected main-axis precision"
    );
}

#[test]
fn restored_price_axis_state_keeps_a_fresh_chart_auto_scaled() {
    let mut source = interactive_chart();
    assert!(source.apply_price_axis_menu_action(0, false, PriceAxisMenuAction::ToggleAutoScale));
    let saved = source
        .price_axis_menu_state(0, false)
        .expect("right price scale");
    assert!(!saved.enabled(PriceAxisMenuState::AUTO_SCALE));

    let mut fresh = AerisChartView::new();
    assert!(fresh.restore_price_axis_menu_state(saved));
    fresh
        .engine
        .recompute_layout_with_measure(true, |_, _| 48.0, |_, _| 48.0);
    assert!(
        fresh
            .price_axis_menu_state(0, false)
            .expect("right price scale")
            .enabled(PriceAxisMenuState::AUTO_SCALE),
        "a manual price range is not persisted, so a new chart must keep fitting its own data"
    );
    assert!(
        fresh
            .engine
            .price_scale_visible_range_for(0, PriceScaleTarget::Right)
            .is_some(),
        "a restored chart must have a price range to draw its candles"
    );
}

#[test]
fn indicator_label_preference_applies_to_every_indicator_and_later_additions() {
    let mut chart = interactive_chart();
    assert!(chart.apply_price_axis_menu_action(
        0,
        false,
        PriceAxisMenuAction::ToggleIndicatorPriceLines
    ));
    assert!(chart.apply_price_axis_menu_action(
        0,
        false,
        PriceAxisMenuAction::ToggleIndicatorNameLabels
    ));
    assert!(chart.apply_price_axis_menu_action(
        0,
        false,
        PriceAxisMenuAction::ToggleIndicatorValueLabels
    ));
    assert!(!chart.indicator_name_labels_visible());
    assert!(!chart.indicator_value_labels_visible());
    let state = chart
        .price_axis_menu_state(0, false)
        .expect("right price scale");
    assert!(!state.enabled(PriceAxisMenuState::INDICATOR_NAMES));
    assert!(!state.enabled(PriceAxisMenuState::INDICATOR_VALUES));

    let sma = chart
        .add_indicator(ChartIndicator::Sma)
        .expect("sma is available");
    let rsi = chart
        .add_indicator(ChartIndicator::Rsi)
        .expect("rsi is available");
    assert_ne!(series_entry(&chart, rsi[0]).pane_index, 0);
    for id in sma.iter().chain(rsi.iter()).copied() {
        let series = series_entry(&chart, id);
        assert!(!series.last_value_visible, "labels stayed on {id}");
        assert!(!series.title_visible, "title stayed on {id}");
        assert!(
            series.price_line_visible,
            "price line followed labels on {id}"
        );
    }

    assert!(chart.apply_price_axis_menu_action(
        0,
        false,
        PriceAxisMenuAction::ToggleIndicatorNameLabels
    ));
    for id in sma.iter().chain(rsi.iter()).copied() {
        let series = series_entry(&chart, id);
        assert!(!series.last_value_visible);
        assert!(series.title_visible);
    }
    assert!(chart.apply_price_axis_menu_action(
        0,
        false,
        PriceAxisMenuAction::ToggleIndicatorValueLabels
    ));
    for id in sma.iter().chain(rsi.iter()).copied() {
        let series = series_entry(&chart, id);
        assert!(series.last_value_visible);
        assert!(series.title_visible);
    }
}

#[test]
fn volume_profile_indicator_round_trips_through_state_legend_and_removal() {
    let mut chart = interactive_chart();
    chart
        .add_indicator(ChartIndicator::VolumeProfile)
        .expect("volume profile binds to price and volume");
    assert!(
        chart.add_indicator(ChartIndicator::VolumeProfile).is_err(),
        "one visible-range profile per chart"
    );
    assert!(chart.indicator_states().contains(&ChartIndicatorState {
        indicator: ChartIndicator::VolumeProfile,
        visible: true,
        volume: None,
        session_profile: None,
    }));
    assert!(
        chart
            .legend_rows()
            .iter()
            .any(|row| row.item == LegendItem::VolumeProfile && row.pane == 0)
    );

    assert!(chart.set_legend_item_visible(LegendItem::VolumeProfile, false));
    assert!(!chart.set_legend_item_visible(LegendItem::VolumeProfile, false));
    assert!(chart.indicator_states().contains(&ChartIndicatorState {
        indicator: ChartIndicator::VolumeProfile,
        visible: false,
        volume: None,
        session_profile: None,
    }));

    let mut restored = interactive_chart();
    restored
        .restore_indicator_states(&chart.indicator_states())
        .expect("persisted profile restores");
    assert_eq!(restored.indicator_states(), chart.indicator_states());

    assert!(chart.remove_legend_indicator(LegendItem::VolumeProfile));
    assert!(
        !chart
            .indicator_states()
            .iter()
            .any(|state| state.indicator == ChartIndicator::VolumeProfile)
    );
    assert_eq!(
        ChartIndicator::from_identifier(ChartIndicator::VolumeProfile.identifier()),
        Some(ChartIndicator::VolumeProfile)
    );
}

#[test]
fn indicator_price_line_preference_applies_to_every_plot() {
    let mut chart = interactive_chart();
    let ema_fast = chart
        .add_indicator(ChartIndicator::Ema)
        .expect("ema is available");
    let ema_slow = chart
        .add_indicator(ChartIndicator::Ema)
        .expect("second ema is available");
    let macd = chart
        .add_indicator(ChartIndicator::Macd)
        .expect("macd is available");
    assert_eq!(ema_fast.len(), 1);
    assert_eq!(ema_slow.len(), 1);
    assert_eq!(macd.len(), 3);
    let macd_pane = series_entry(&chart, macd[0]).pane_index;
    assert_ne!(macd_pane, 0);
    let indicator_ids: Vec<u32> = ema_fast
        .iter()
        .chain(ema_slow.iter())
        .chain(macd.iter())
        .copied()
        .collect();
    assert!(!chart.indicator_price_lines_visible());
    for id in &indicator_ids {
        assert!(
            !series_entry(&chart, *id).price_line_visible,
            "indicator price lines ship hidden, but {id} drew one"
        );
    }

    assert!(chart.apply_price_axis_menu_action(
        0,
        false,
        PriceAxisMenuAction::ToggleIndicatorPriceLines
    ));
    assert!(
        chart
            .price_axis_menu_state(0, false)
            .unwrap()
            .enabled(PriceAxisMenuState::INDICATOR_PRICE_LINES)
    );
    for id in &indicator_ids {
        assert!(
            series_entry(&chart, *id).price_line_visible,
            "price line missing on {id}"
        );
    }

    assert!(chart.apply_price_axis_menu_action(0, false, PriceAxisMenuAction::TogglePriceLine));
    assert!(!series_entry(&chart, 0).price_line_visible);
    for id in &indicator_ids {
        assert!(
            series_entry(&chart, *id).price_line_visible,
            "overlay or oscillator plot {id} followed the symbol price line"
        );
    }

    assert!(chart.apply_price_axis_menu_action(
        macd_pane,
        false,
        PriceAxisMenuAction::TogglePriceLine
    ));
    assert!(series_entry(&chart, 0).price_line_visible);
    for id in &macd {
        assert!(
            series_entry(&chart, *id).price_line_visible,
            "macd plot {id} followed the symbol price line"
        );
    }

    assert!(chart.apply_price_axis_menu_action(
        0,
        false,
        PriceAxisMenuAction::ToggleIndicatorPriceLines
    ));
    assert!(!chart.indicator_price_lines_visible());
    assert!(
        !chart
            .price_axis_menu_state(0, false)
            .unwrap()
            .enabled(PriceAxisMenuState::INDICATOR_PRICE_LINES)
    );
    assert!(series_entry(&chart, 0).price_line_visible);
    for id in &indicator_ids {
        assert!(
            !series_entry(&chart, *id).price_line_visible,
            "indicator plot {id} kept its price line"
        );
    }

    let sma = chart
        .add_indicator(ChartIndicator::Sma)
        .expect("sma is available");
    assert!(!series_entry(&chart, sma[0]).price_line_visible);

    assert!(chart.apply_price_axis_menu_action(
        0,
        false,
        PriceAxisMenuAction::ToggleIndicatorPriceLines
    ));
    for id in indicator_ids.iter().chain(sma.iter()).copied() {
        assert!(
            series_entry(&chart, id).price_line_visible,
            "indicator plot {id} stayed hidden"
        );
    }
}

#[test]
fn appearance_reset_keeps_indicator_chrome_matching_the_price_axis_menu() {
    let mut chart = interactive_chart();
    let sma = chart
        .add_indicator(ChartIndicator::Sma)
        .expect("sma is available");
    assert!(chart.apply_price_axis_menu_action(
        0,
        false,
        PriceAxisMenuAction::ToggleIndicatorNameLabels
    ));

    chart.reset_appearance_settings();

    let state = chart
        .price_axis_menu_state(0, false)
        .expect("right price scale");
    assert!(!state.enabled(PriceAxisMenuState::INDICATOR_PRICE_LINES));
    assert!(!state.enabled(PriceAxisMenuState::INDICATOR_NAMES));
    let series = series_entry(&chart, sma[0]);
    assert!(
        !series.price_line_visible,
        "reset redrew a price line the menu shows as off"
    );
    assert!(
        !series.title_visible,
        "reset redrew a name label the menu shows as off"
    );
}

#[test]
fn aeris_charts_theme_switch_is_atomic_for_data_viewport_drawings_and_indicators() {
    let mut chart = interactive_chart();
    let volume = chart
        .add_indicator(ChartIndicator::Volume)
        .expect("volume is available");
    let vwap = chart
        .add_indicator(ChartIndicator::Vwap)
        .expect("vwap is available");
    assert!(
        chart
            .engine
            .drawing_create_begin(DrawingKind::HorizontalLine, None)
    );
    assert_eq!(
        chart
            .engine
            .drawing_create_click(300.0, 200.0, DrawingModifiers::default()),
        1
    );
    chart.engine.time_scale.zoom(300.0, 0.5);
    chart.engine.scroll_to_position(-12.0);

    let price_data = chart
        .engine
        .data_layer()
        .series_data(0)
        .map(|(times, columns)| (times.to_vec(), columns.map(<[f64]>::to_vec)))
        .expect("price data");
    let volume_data = chart
        .engine
        .data_layer()
        .series_data(chart.product_series.volume)
        .map(|(times, columns)| (times.to_vec(), columns.map(<[f64]>::to_vec)))
        .expect("volume data");
    let spacing = chart.engine.bar_spacing();
    let offset = chart.engine.right_offset();
    let drawings = chart.engine.drawings_json();
    let pane_count = chart.engine.panes.len();
    let series_count = chart.engine.series.len();

    chart.set_theme(AerisTheme::light());
    assert_platform_chart_theme(&chart, &AerisTheme::light());
    chart.set_theme(AerisTheme::dark());
    assert_platform_chart_theme(&chart, &AerisTheme::dark());
    assert_eq!(
        chart
            .engine
            .data_layer()
            .series_data(0)
            .map(|(times, columns)| { (times.to_vec(), columns.map(<[f64]>::to_vec)) }),
        Some(price_data)
    );
    assert_eq!(
        chart
            .engine
            .data_layer()
            .series_data(chart.product_series.volume)
            .map(|(times, columns)| { (times.to_vec(), columns.map(<[f64]>::to_vec)) }),
        Some(volume_data)
    );
    assert_eq!(chart.engine.bar_spacing().to_bits(), spacing.to_bits());
    assert_eq!(chart.engine.right_offset().to_bits(), offset.to_bits());
    assert_eq!(chart.engine.drawings_json(), drawings);
    assert_eq!(chart.engine.panes.len(), pane_count);
    assert_eq!(chart.engine.series.len(), series_count);
    assert_eq!(volume.len(), 2, "volume columns and their average");
    assert!(series_entry(&chart, volume[0]).visible);
    assert!(
        !series_entry(&chart, volume[1]).visible,
        "the average stays off until enabled"
    );
    assert_eq!(
        chart
            .engine
            .indicator_info(vwap[0])
            .map(|info| info.kind.into_owned()),
        Some("vwap".to_owned())
    );
}

#[test]
fn wheel_zoom_and_horizontal_scroll_mutate_aeris_charts_without_refitting() {
    let mut chart = interactive_chart();
    let wheel = |delta_x, delta_y| WheelSample {
        x: 400.0,
        y: 200.0,
        delta_x,
        delta_y,
        ..WheelSample::default()
    };
    let spacing = chart.engine.bar_spacing();
    assert!(chart.engine.input_wheel(wheel(0.0, 1.0)));
    assert!((chart.engine.bar_spacing() - spacing).abs() > f64::EPSILON);
    let offset = chart.engine.right_offset();
    assert!(chart.engine.input_wheel(wheel(1.0, 0.0)));
    assert!((chart.engine.right_offset() - offset).abs() > f64::EPSILON);
    assert!(chart.fitted);

    // The Terminal keeps professional price-axis wheel zoom.
    let axis_x = chart.engine.pane_w + 10.0;
    let range = chart
        .engine
        .price_scale_visible_range_for(0, PriceScaleTarget::Right);
    assert!(chart.engine.input_wheel(WheelSample {
        x: axis_x,
        ..wheel(0.0, 1.0)
    }));
    assert_ne!(
        chart
            .engine
            .price_scale_visible_range_for(0, PriceScaleTarget::Right),
        range
    );
}

#[test]
fn mouse_pan_and_crosshair_have_bounded_lifecycle() {
    let mut chart = interactive_chart();
    press(&mut chart, 300.0, 200.0);
    assert_eq!(chart.engine.crosshair, Some((300.0, 200.0)));
    let offset = chart.engine.right_offset();
    move_to(&mut chart, pointer(320.0, 200.0), true);
    move_to(&mut chart, pointer(340.0, 200.0), true);
    assert!((chart.engine.right_offset() - offset).abs() > f64::EPSILON);
    assert_eq!(cursor(&chart), ChartCursor::Grabbing);
    release(&mut chart, 340.0, 200.0);
    assert_ne!(cursor(&chart), ChartCursor::Grabbing);
    hover(&mut chart, -1.0, 200.0);
    assert!(chart.engine.crosshair.is_none());
}

#[test]
fn pane_copy_price_uses_aeris_chart_context() {
    let mut chart = interactive_chart();
    let (x, y) = visible_series_point(&chart, 0);
    let context = chart
        .engine
        .chart_context_at(x, y)
        .expect("pane click has Aeris Charts context");
    let expected = chart
        .engine
        .series_format_price(0, context.price)
        .expect("asset price format");
    chart.engine.input_context_menu(x, y);
    let request = context_menu_request(chart.process_input_events())
        .expect("a pane right-click requests the menu");
    assert_eq!(request.kind, ChartContextKind::Pane);
    assert_eq!(request.copy_price.as_deref(), Some(expected.as_str()));
}

#[test]
fn price_axis_context_menu_does_not_copy_price() {
    let mut chart = interactive_chart();
    let axis_x = chart.engine.pane_w + 1.0;
    chart.engine.input_context_menu(axis_x, 200.0);
    let request = context_menu_request(chart.process_input_events())
        .expect("an axis right-click requests the menu");
    assert!(matches!(
        request.kind,
        ChartContextKind::PriceAxis {
            pane: 0,
            left: false
        }
    ));
    assert!(request.copy_price.is_none());
}

#[test]
fn empty_chart_has_no_copy_price() {
    let mut chart = AerisChartView::empty();
    chart.engine.input_context_menu(100.0, 200.0);
    assert!(
        context_menu_request(chart.process_input_events())
            .is_none_or(|request| request.copy_price.is_none())
    );
}

#[test]
fn axes_drag_and_double_click_reset_through_aeris_charts() {
    let mut chart = interactive_chart();
    let time_y = chart.engine.pane_h + 10.0;
    hover(&mut chart, 300.0, time_y);
    assert_eq!(cursor(&chart), ChartCursor::ResizeHorizontal);
    let spacing = chart.engine.bar_spacing();
    drag(&mut chart, (300.0, time_y), (340.0, time_y));
    assert_ne!(chart.engine.bar_spacing().to_bits(), spacing.to_bits());

    let right_axis_x = chart.engine.pane_w + 1.0;
    assert_eq!(
        chart
            .engine
            .price_scale_auto_scale_for(0, PriceScaleTarget::Right),
        Some(true)
    );
    drag(&mut chart, (right_axis_x, 200.0), (right_axis_x, 240.0));
    assert_eq!(
        chart
            .engine
            .price_scale_auto_scale_for(0, PriceScaleTarget::Right),
        Some(false)
    );

    let locked_range = chart
        .engine
        .price_scale_visible_range_for(0, PriceScaleTarget::Right);
    drag(&mut chart, (300.0, 200.0), (300.0, 260.0));
    assert_ne!(
        chart
            .engine
            .price_scale_visible_range_for(0, PriceScaleTarget::Right),
        locked_range
    );
    assert_eq!(
        chart
            .engine
            .price_scale_auto_scale_for(0, PriceScaleTarget::Right),
        Some(false)
    );

    chart.engine.time_scale.start_scroll(0.0);
    chart.engine.time_scale.scroll_to(80.0);
    chart.engine.time_scale.end_scroll();
    let offset = chart.engine.right_offset();
    assert!(offset.abs() > f64::EPSILON);
    double_click(&mut chart, 300.0, time_y);
    assert!(chart.engine.right_offset().abs() < offset.abs());

    // A price-axis double-click restores that scale's automatic range.
    double_click(&mut chart, right_axis_x, 200.0);
    assert_eq!(
        chart
            .engine
            .price_scale_auto_scale_for(0, PriceScaleTarget::Right),
        Some(true)
    );
}

#[test]
fn reset_view_restores_native_time_defaults_and_automatic_price_scaling() {
    let mut chart = interactive_chart();
    chart.engine.time_scale.start_scroll(0.0);
    chart.engine.time_scale.scroll_to(80.0);
    chart.engine.time_scale.end_scroll();
    chart
        .engine
        .set_price_scale_auto_scale_for(0, PriceScaleTarget::Right, false);
    assert!(chart.engine.right_offset().abs() > f64::EPSILON);
    assert_eq!(
        chart
            .engine
            .price_scale_auto_scale_for(0, PriceScaleTarget::Right),
        Some(false)
    );

    chart.reset_view();

    let reset_margin = chart.engine.pane_w * 0.10 / chart.engine.bar_spacing();
    assert!((chart.engine.right_offset() - reset_margin).abs() < f64::EPSILON);
    assert_eq!(
        chart
            .engine
            .price_scale_auto_scale_for(0, PriceScaleTarget::Right),
        Some(true)
    );
    assert!(chart.fitted);
}

#[test]
fn scroll_to_latest_preserves_zoom_and_returns_to_real_time_edge() {
    let mut chart = interactive_chart();
    chart.engine.time_scale.zoom(300.0, 0.5);
    chart.engine.scroll_to_position(-12.0);
    let spacing = chart.engine.bar_spacing();

    chart.scroll_to_latest();

    assert!(chart.is_at_latest());
    assert!((chart.engine.scroll_position() - REAL_TIME_RIGHT_OFFSET_BARS).abs() < f64::EPSILON);
    assert!((chart.engine.bar_spacing() - spacing).abs() < f64::EPSILON);
}

#[test]
fn fixed_time_chart_projects_future_axis_times_without_synthetic_bars() {
    let chart = interactive_chart();
    let (times, _) = chart.engine.data_layer().series_data(0).unwrap();
    assert!(times.len() >= 2);
    let canonical_len = times.len();
    let last = times.last().unwrap().to_f64().unwrap();
    let previous = times[times.len() - 2].to_f64().unwrap();
    let cadence = last - previous;
    assert!(cadence > 0.0);
    let last_index = chart.engine.time_to_index(last, false).unwrap();
    let future_x = chart
        .engine
        .logical_to_coordinate(last_index.to_f64().unwrap() + 1.0)
        .unwrap();

    assert_eq!(
        chart.engine.coordinate_to_time(future_x),
        Some(last + cadence)
    );
    assert_eq!(
        chart.engine.data_layer().series_data(0).unwrap().0.len(),
        canonical_len
    );
}

#[test]
fn indicator_catalog_maps_to_aeris_charts_with_legacy_defaults() {
    let cases = [
        (ChartIndicator::Sma, 1, "sma", "SMA 20"),
        (ChartIndicator::Ema, 1, "ema", "EMA 20"),
        (ChartIndicator::Bollinger, 3, "bollinger", "Bollinger 20 2"),
        (ChartIndicator::Rsi, 1, "rsi", "RSI 14"),
        (ChartIndicator::Macd, 3, "macd", "MACD 12 26 9"),
        (
            ChartIndicator::Stochastic,
            2,
            "stochastic",
            "Stochastic 14 3",
        ),
        (ChartIndicator::Atr, 1, "atr", "ATR 14"),
    ];

    for (indicator, output_count, kind, title) in cases {
        let mut chart = interactive_chart();
        let ids = chart
            .add_indicator(indicator)
            .expect("supported indicator is created");

        assert_eq!(ids.len(), output_count);
        assert_eq!(series_entry(&chart, ids[0]).title, title);
        for id in ids {
            assert_eq!(
                chart
                    .engine
                    .indicator_info(id)
                    .expect("indicator lineage")
                    .kind,
                kind
            );
        }
    }
}

#[test]
fn legend_pane_layout_tracks_the_plot_width_so_legends_stay_off_the_price_axis() {
    let mut chart = interactive_chart();
    chart
        .add_indicator(ChartIndicator::Macd)
        .expect("MACD binds to Aeris Charts");
    for width in [1280.0_f32, 420.0] {
        chart.engine.css_width = f64::from(width);
        chart.engine.css_height = 720.0;
        chart
            .engine
            .recompute_layout_with_measure(true, |_, _| 48.0, |_, _| 48.0);
        assert!(chart.sync_legend_pane_layout() || !chart.legend_panes.is_empty());
        let plot_width = chart.engine.pane_w.to_f32().expect("plot width");
        assert!(
            chart.legend_panes.len() > 1,
            "MACD adds its own pane at {width}"
        );
        for pane in &chart.legend_panes {
            assert!(
                (pane.width - plot_width).abs() < f32::EPSILON,
                "legend width follows the plot"
            );
            assert!(
                pane.left + pane.width <= width,
                "legend stays left of the price axis at {width}"
            );
        }
    }
}

#[test]
fn chart_legends_group_outputs_and_follow_native_indicator_panes() {
    let mut chart = interactive_chart();
    let bollinger = chart
        .add_indicator(ChartIndicator::Bollinger)
        .expect("Bollinger is created");
    let macd = chart
        .add_indicator(ChartIndicator::Macd)
        .expect("MACD is created");
    chart
        .engine
        .recompute_layout_with_measure(true, |_, _| 48.0, |_, _| 48.0);

    let rows = chart.legend_rows();
    let asset = rows.first().expect("asset legend is always first");
    assert_eq!(asset.item, LegendItem::Asset);
    assert_eq!(asset.pane, 0);
    assert!(
        asset
            .values
            .iter()
            .any(|value| value.text.starts_with("O "))
    );
    assert!(
        asset
            .values
            .iter()
            .any(|value| value.text.starts_with("C "))
    );
    assert_eq!(
        rows.iter()
            .filter(|row| row.item == LegendItem::Indicator(bollinger[0]))
            .count(),
        1
    );
    let macd_row = rows
        .iter()
        .find(|row| row.item == LegendItem::Indicator(macd[0]))
        .expect("grouped MACD legend");
    assert!(macd_row.pane > 0);
    let macd_values = legend_text(macd_row);
    assert!(macd_values.contains("MACD"));
    assert!(macd_values.contains("Signal"));
    assert!(macd_values.contains("Histogram"));
}

#[test]
fn asset_legend_shows_ohlc_only_on_candles_and_bars() {
    let mut chart = interactive_chart();
    let asset_values = |chart: &AerisChartView| {
        let row = chart
            .legend_rows()
            .into_iter()
            .find(|row| row.item == LegendItem::Asset)
            .expect("asset legend");
        legend_text(&row)
    };
    assert!(asset_values(&chart).contains("O "));
    assert!(asset_values(&chart).contains("C "));

    chart.set_chart_type(ChartType::Bars);
    assert!(asset_values(&chart).contains("O "));
    assert!(asset_values(&chart).contains("C "));

    for chart_type in [
        ChartType::Line,
        ChartType::Area,
        ChartType::Baseline,
        ChartType::BrushableArea,
    ] {
        chart.set_chart_type(chart_type);
        assert!(
            asset_values(&chart).is_empty(),
            "OHLC stayed on {chart_type:?}"
        );
    }

    chart.set_chart_type(ChartType::Candles);
    assert!(asset_values(&chart).contains("O "));
    assert!(asset_values(&chart).contains("C "));
}

#[test]
fn chart_appearance_round_trips_series_grid_and_crosshair_styles() {
    let mut chart = interactive_chart();
    let revision = chart.user_state_revision();
    let appearance = ChartAppearanceSettings {
        background_color: custom_color("#0B1220"),
        text_color: custom_color("#E2E8F0"),
        grid_visible: false,
        grid_color: custom_color("#334155"),
        grid_style: 1,
        crosshair_color: custom_color("#94A3B8"),
        crosshair_width: 3,
        crosshair_style: 0,
        up_color: custom_color("#10B981"),
        down_color: custom_color("#EF4444"),
        wick_up_color: custom_color("#34D399"),
        wick_down_color: custom_color("#F87171"),
        border_up_color: custom_color("#059669"),
        border_down_color: custom_color("#DC2626"),
        wick_visible: false,
        border_visible: false,
        open_visible: false,
        thin_bars: false,
        line_color: custom_color("#3B82F6"),
        line_width: 4,
        line_style: 2,
        area_top_color: custom_color("#2563EB"),
        area_bottom_color: AppearanceColor::Theme,
        baseline_top_color: custom_color("#22C55E"),
        baseline_bottom_color: custom_color("#F43F5E"),
    };

    assert!(chart.set_appearance_settings(&appearance));
    assert_eq!(chart.appearance_settings(), appearance);
    let series_options = serde_json::from_str::<serde_json::Value>(
        &chart
            .engine
            .series_options_json(0)
            .expect("primary series options"),
    )
    .expect("primary series options are JSON");
    assert_eq!(series_options["area_bottom_color"], "");
    let colors = chart.series_colors().expect("primary series colors");
    assert_eq!(colors.line, "#3B82F6");
    assert_eq!(colors.area_top, "#2563EB");
    // The unpinned bottom fill shows the translucent gradient of the pinned line.
    assert_eq!(colors.area_bottom.len(), "#3B82F6AA".len());
    assert!(colors.area_bottom.starts_with("#3B82F6"));
    assert_eq!(chart.user_state_revision(), revision + 1);
    assert!(!chart.set_appearance_settings(&appearance));
    assert_eq!(chart.user_state_revision(), revision + 1);
}

#[test]
fn chart_time_zone_is_durable_user_state_and_uses_the_shared_parity_list() {
    let mut chart = interactive_chart();
    let revision = chart.user_state_revision();
    assert_eq!(chart.time_zone_id(), aeris_charts_engine::DEFAULT_TIME_ZONE);
    assert!(AerisChartView::supported_time_zones().contains(&"America/New_York"));
    assert!(AerisChartView::supported_time_zones().contains(&"Asia/Astana"));

    assert!(
        chart
            .set_time_zone("America/New_York")
            .expect("supported zone")
    );
    assert_eq!(chart.time_zone_id(), "America/New_York");
    assert_eq!(chart.user_state_revision(), revision + 1);
    assert!(!chart.set_time_zone("America/New_York").expect("same zone"));
    assert_eq!(chart.user_state_revision(), revision + 1);
    assert!(chart.set_time_zone("Mars/Olympus_Mons").is_err());
}

#[test]
fn time_zone_badges_match_tradingview_utc_offset_notation_and_follow_dst() {
    assert_eq!(
        AerisChartView::time_zone_badge_label("America/New_York", 1_768_435_200),
        Some("UTC-5".to_string())
    );
    assert_eq!(
        AerisChartView::time_zone_badge_label("America/New_York", 1_784_073_600),
        Some("UTC-4".to_string())
    );
    assert_eq!(
        AerisChartView::time_zone_badge_label("Asia/Kolkata", 1_784_073_600),
        Some("UTC+5:30".to_string())
    );
    assert_eq!(
        AerisChartView::time_zone_badge_label("Etc/UTC", 1_784_073_600),
        Some("UTC".to_string())
    );
}

#[test]
fn selected_time_zone_clock_uses_the_same_utc_offset_notation_as_the_menu() {
    let mut chart = AerisChartView::new();
    chart
        .set_time_zone("America/New_York")
        .expect("New York zone accepted");

    let winter = chart.time_zone_clock_label_at(1_768_435_200);
    assert!(winter.ends_with("UTC-5"), "{winter}");
    assert!(!winter.contains("EST"), "{winter}");

    let summer = chart.time_zone_clock_label_at(1_784_073_600);
    assert!(summer.ends_with("UTC-4"), "{summer}");
    assert!(!summer.contains("EDT"), "{summer}");
}

#[test]
fn selected_time_zone_date_time_crosses_the_local_calendar_day() {
    let mut chart = AerisChartView::new();
    // 2026-01-15 00:00:00 UTC is still the previous evening in New York.
    assert_eq!(
        chart.time_zone_date_time_label_at(1_768_435_200),
        "15-01-26 00:00:00"
    );
    chart
        .set_time_zone("America/New_York")
        .expect("New York zone accepted");
    assert_eq!(
        chart.time_zone_date_time_label_at(1_768_435_200),
        "14-01-26 19:00:00"
    );
}

#[test]
fn crosshair_dates_read_like_the_rest_of_the_platform() {
    let chart = AerisChartView::new();
    // 2026-10-03 11:10:12 UTC.
    let label = chart.engine.format_crosshair_ts(1_791_025_812);
    assert!(
        label.starts_with(&platform_date_label(2026, 10, 3)),
        "{label}"
    );
}

#[test]
fn canvas_appearance_updates_do_not_rewrite_primary_series_options() {
    let mut chart = interactive_chart();
    let mut series = chart.appearance_settings();
    series.up_color = custom_color("#10B981");
    series.down_color = custom_color("#EF4444");
    series.line_color = custom_color("#3B82F6");
    series.area_top_color = custom_color("#2563EB80");
    assert!(chart.set_series_appearance_settings(&series));

    let before = chart
        .engine
        .series_options_json(0)
        .expect("primary series options");
    let mut canvas = chart.appearance_settings();
    canvas.grid_visible = !canvas.grid_visible;
    canvas.grid_style = 1;
    canvas.crosshair_width = 3;
    assert!(chart.set_canvas_appearance_settings(&canvas));

    assert_eq!(
        chart
            .engine
            .series_options_json(0)
            .expect("primary series options"),
        before
    );
    assert_eq!(
        chart.appearance_settings().area_top_color,
        custom_color("#2563EB80")
    );
}

#[test]
fn series_appearance_updates_do_not_rewrite_canvas_options() {
    let mut chart = interactive_chart();
    let mut canvas = chart.appearance_settings();
    canvas.grid_visible = false;
    canvas.grid_color = custom_color("#334155");
    canvas.grid_style = 1;
    canvas.crosshair_color = custom_color("#94A3B8");
    canvas.crosshair_width = 3;
    canvas.crosshair_style = 0;
    assert!(chart.set_canvas_appearance_settings(&canvas));

    let before = {
        let options = chart.engine.options.get();
        (
            options.grid.vert_lines.visible,
            options.grid.vert_lines.color.clone(),
            options.grid.vert_lines.style,
            options.crosshair.vert_line.color.clone(),
            options.crosshair.vert_line.width,
            options.crosshair.vert_line.style,
        )
    };
    let mut series = chart.appearance_settings();
    series.area_top_color = custom_color("#2563EB80");
    series.line_width = 4;
    assert!(chart.set_series_appearance_settings(&series));
    let options = chart.engine.options.get();
    assert_eq!(
        (
            options.grid.vert_lines.visible,
            options.grid.vert_lines.color.clone(),
            options.grid.vert_lines.style,
            options.crosshair.vert_line.color.clone(),
            options.crosshair.vert_line.width,
            options.crosshair.vert_line.style,
        ),
        before
    );
}

#[test]
fn aeris_charts_default_grid_color_tracks_theme_but_custom_grid_color_does_not() {
    let mut chart = interactive_chart();
    let dark_grid = chart.theme_defaults().grid;
    assert_eq!(chart.engine.options.get().grid.vert_lines.color, dark_grid);

    chart.set_theme(AerisTheme::light());
    let light_grid = chart.theme_defaults().grid;
    assert_ne!(light_grid, dark_grid);
    assert_eq!(chart.engine.options.get().grid.vert_lines.color, light_grid);

    let mut custom = chart.appearance_settings();
    custom.grid_color = custom_color("#334155");
    assert!(chart.set_appearance_settings(&custom));
    chart.set_theme(AerisTheme::dark());
    assert_eq!(chart.engine.options.get().grid.vert_lines.color, "#334155");

    let mut persisted_light_default = chart.appearance_settings();
    persisted_light_default.grid_color = AppearanceColor::Theme;
    assert!(chart.set_appearance_settings(&persisted_light_default));
    assert_eq!(chart.engine.options.get().grid.vert_lines.color, dark_grid);
}

#[test]
fn persisted_light_aeris_charts_market_defaults_stay_unpinned_on_a_dark_chart() {
    let light = AerisChartView::empty_with_theme(AerisTheme::light());
    let persisted = light.appearance_settings();
    let light_defaults = FinancialThemeColors::for_theme(ChartTheme::Light);
    assert_eq!(persisted.up_color, AppearanceColor::Theme);
    assert_eq!(persisted.down_color, AppearanceColor::Theme);
    assert_eq!(
        persisted.effective_up_color(ChartTheme::Light),
        light_defaults.bullish
    );

    let mut dark = AerisChartView::empty_with_theme(AerisTheme::dark());
    let _ = dark.set_appearance_settings(&persisted);

    // The dark chart paints its own palette's pair; wicks and frames follow the body.
    let dark_defaults = dark.theme_defaults();
    assert_eq!(dark_defaults.bullish.to_ascii_lowercase(), "#0b9981");
    assert_eq!(dark_defaults.bearish.to_ascii_lowercase(), "#f23645");
    let series = series_entry(&dark, 0);
    assert_eq!(
        series.up_color.as_deref(),
        Some(dark_defaults.bullish.as_str())
    );
    assert_eq!(
        series.down_color.as_deref(),
        Some(dark_defaults.bearish.as_str())
    );
    assert!(series.wick_up_color.is_none());
    assert!(series.wick_down_color.is_none());
    assert!(series.border_up_color.is_none());
    assert!(series.border_down_color.is_none());

    let effective = dark.appearance_settings();
    assert_eq!(effective.up_color, AppearanceColor::Theme);
    assert_eq!(effective.down_color, AppearanceColor::Theme);
    assert_eq!(effective.wick_up_color, AppearanceColor::Theme);
    assert_eq!(effective.wick_down_color, AppearanceColor::Theme);
    assert_eq!(effective.border_up_color, AppearanceColor::Theme);
    assert_eq!(effective.border_down_color, AppearanceColor::Theme);

    assert_eq!(
        effective_color(&effective.up_color, &dark_defaults.bullish),
        dark_defaults.bullish
    );
    assert_eq!(
        effective_color(&effective.down_color, &dark_defaults.bearish),
        dark_defaults.bearish
    );
}

#[test]
fn the_default_theme_and_volume_paint_the_current_market_pair() {
    let light = AerisChartView::empty_with_theme(AerisTheme::light());
    let dark = AerisChartView::empty_with_theme(AerisTheme::dark());
    let initial = AerisChartView::empty_with_theme(AerisTheme::initial());
    assert_eq!(
        (
            initial.theme_defaults().bullish.to_ascii_lowercase(),
            initial.theme_defaults().bearish.to_ascii_lowercase()
        ),
        ("#0b9981".to_string(), "#f23645".to_string()),
        "the default Aeris dark theme paints its own chart pair"
    );
    let light_volume = light.volume_default_colors();
    assert_eq!(
        (light_volume.up.as_str(), light_volume.down.as_str()),
        ("#0B998180", "#F2364580")
    );
    let dark_volume = dark.volume_default_colors();
    assert_eq!(
        (dark_volume.up.as_str(), dark_volume.down.as_str()),
        ("#0B998180", "#F2364580")
    );
    assert_eq!(initial.volume_default_colors(), dark_volume);
    let unset = VolumeSettings::default();
    assert_eq!(unset.effective_up_color(&light_volume), light_volume.up);
    let picked = VolumeSettings {
        up_color: Some("#112233".to_string()),
        ..VolumeSettings::default()
    };
    assert_eq!(picked.effective_up_color(&light_volume), "#112233");
}

#[test]
fn custom_market_and_crosshair_colors_stay_pinned_across_theme_switches() {
    let mut chart = AerisChartView::empty_with_theme(AerisTheme::dark());
    let aeris_defaults = chart.appearance_settings();
    let mut custom = aeris_defaults.clone();
    custom.up_color = custom_color("#112233");
    custom.down_color = custom_color("#445566");
    custom.wick_up_color = custom_color("#778899");
    custom.wick_down_color = custom_color("#AABBCC");
    custom.border_up_color = custom_color("#123456");
    custom.border_down_color = custom_color("#654321");
    custom.crosshair_color = custom_color("#ABCDEF");
    custom.background_color = custom_color("#0B1220");
    custom.text_color = custom_color("#E2E8F0");
    custom.grid_visible = false;
    custom.grid_style = 2;
    custom.line_width = 4;
    custom.line_style = 2;

    assert!(chart.set_appearance_settings(&custom));
    chart.set_theme(AerisTheme::light());
    assert_eq!(
        chart.engine.options.get().layout.background.color,
        "#0B1220"
    );
    assert_eq!(chart.engine.options.get().layout.text_color, "#E2E8F0");

    let series = series_entry(&chart, 0);
    assert_eq!(series.up_color.as_deref(), Some("#112233"));
    assert_eq!(series.down_color.as_deref(), Some("#445566"));
    assert_eq!(series.wick_up_color.as_deref(), Some("#778899"));
    assert_eq!(series.wick_down_color.as_deref(), Some("#AABBCC"));
    assert_eq!(series.border_up_color.as_deref(), Some("#123456"));
    assert_eq!(series.border_down_color.as_deref(), Some("#654321"));
    assert_eq!(
        chart.engine.options.get().crosshair.vert_line.color,
        "#ABCDEF"
    );

    chart.set_theme(AerisTheme::dark());
    assert_eq!(chart.appearance_settings(), custom);

    let revision = chart.user_state_revision();
    chart.reset_appearance_settings();
    assert_eq!(chart.user_state_revision(), revision + 1);
    let defaults = chart.theme_defaults();
    let series = series_entry(&chart, 0);
    assert_eq!(series.up_color.as_deref(), Some(defaults.bullish.as_str()));
    assert_eq!(
        series.down_color.as_deref(),
        Some(defaults.bearish.as_str())
    );
    assert!(series.wick_up_color.is_none());
    assert!(series.wick_down_color.is_none());
    assert!(series.border_up_color.is_none());
    assert!(series.border_down_color.is_none());
    assert_eq!(chart.appearance_settings(), aeris_defaults);
    let options = chart.engine.options.get();
    assert_eq!(options.crosshair.vert_line.color, defaults.crosshair);
    assert_eq!(options.layout.background.color, defaults.background);
    assert_eq!(options.layout.text_color, defaults.text);
}

#[test]
fn custom_canvas_background_adapts_overlay_theme_and_theme_following_chart_colors() {
    let dark = AerisTheme::dark();
    let light = AerisTheme::light();
    let light_defaults = PresetPalette::for_platform(&light).defaults().clone();
    let dark_defaults = PresetPalette::for_platform(&dark).defaults().clone();

    // Dark platform with a light custom chart canvas: legends, toggle, trade bar, and
    // theme-following canvas text/grid/crosshair adapt to Light contrast.
    let mut chart = AerisChartView::empty_with_theme(dark);
    assert_eq!(chart.canvas_overlay_theme(), dark);

    let mut white_canvas = chart.appearance_settings();
    white_canvas.background_color = custom_color("#FFFFFF");
    assert!(chart.set_canvas_appearance_settings(&white_canvas));
    assert_eq!(chart.canvas_overlay_theme(), light);
    let options = chart.engine.options.get();
    assert_eq!(options.layout.background.color, "#FFFFFF");
    assert_eq!(options.layout.text_color, light_defaults.text);
    assert_eq!(options.crosshair.vert_line.color, light_defaults.crosshair);
    assert_eq!(
        legend::legend_palette(&chart.canvas_overlay_theme()).text,
        gpui_theme_color(light.colors.text_default)
    );
    assert_eq!(
        legend::legend_palette(&chart.canvas_overlay_theme()).surface,
        gpui_theme_color(light.colors.surface)
    );

    // Resetting appearance returns on-canvas chrome to the dark platform theme.
    chart.reset_appearance_settings();
    assert_eq!(chart.canvas_overlay_theme(), dark);
    assert_eq!(
        chart.engine.options.get().layout.text_color,
        dark_defaults.text
    );

    // Light platform with a dark custom chart canvas adapts on-canvas overlays to Dark.
    let mut light_chart = AerisChartView::empty_with_theme(light);
    let mut dark_canvas = light_chart.appearance_settings();
    dark_canvas.background_color = custom_color("#0B1220");
    assert!(light_chart.set_canvas_appearance_settings(&dark_canvas));
    assert_eq!(light_chart.canvas_overlay_theme(), dark);
    assert_eq!(
        light_chart.engine.options.get().layout.background.color,
        "#0B1220"
    );
    assert_eq!(
        light_chart.engine.options.get().layout.text_color,
        dark_defaults.text
    );
}

#[test]
fn canonical_crosshair_color_tracks_aeris_theme() {
    let mut chart = AerisChartView::empty_with_theme(AerisTheme::light());
    let light = chart.theme_defaults().crosshair;
    assert_eq!(chart.engine.options.get().crosshair.vert_line.color, light);

    chart.set_theme(AerisTheme::dark());
    let dark = chart.theme_defaults().crosshair;
    assert_ne!(light, dark);
    assert_eq!(chart.engine.options.get().crosshair.vert_line.color, dark);
}

#[test]
fn legend_values_follow_volume_direction_and_indicator_series_colors() {
    let mut chart = interactive_chart();
    chart
        .add_indicator(ChartIndicator::Volume)
        .expect("volume is created");
    let bands = chart
        .add_indicator(ChartIndicator::Bollinger)
        .expect("Bollinger Bands are created");
    let rows = chart.legend_rows();
    let asset = rows
        .iter()
        .find(|row| row.item == LegendItem::Asset)
        .expect("asset legend");
    let volume = rows
        .iter()
        .find(|row| row.item == LegendItem::Volume)
        .expect("volume legend");
    assert_eq!(asset.values.len(), 4, "O, H, L and C readouts");
    assert!(
        asset.values.iter().all(|value| value.color.is_none()),
        "the symbol's OHLC reads neutral whatever the bar direction"
    );
    let volume_color = volume.values[0].color.clone();
    assert!(volume_color.is_some(), "volume reads in its column hue");

    let mut edited = chart.appearance_settings();
    edited.up_color = aeris_charts_engine::AppearanceColor::Custom("#ffffff".into());
    edited.down_color = aeris_charts_engine::AppearanceColor::Custom("#808080".into());
    assert!(chart.set_series_appearance_settings(&edited));
    let volume_after = chart
        .legend_rows()
        .into_iter()
        .find(|row| row.item == LegendItem::Volume)
        .expect("volume legend");
    assert_eq!(
        volume_after.values[0].color, volume_color,
        "custom candle colors leave the volume legend on the volume colors"
    );

    let bands_row = rows
        .iter()
        .find(|row| row.item == LegendItem::Indicator(bands[0]))
        .expect("Bollinger Bands legend");
    assert_eq!(bands_row.title, "Bollinger 20 2");
    assert_eq!(bands_row.values.len(), bands.len());
    for (value, id) in bands_row.values.iter().zip(bands) {
        assert!(
            value.color.is_some(),
            "every band value reads in a line color"
        );
        if let Some(line_color) = &series_entry(&chart, id).line_color {
            assert_eq!(value.color.as_ref(), Some(line_color));
        }
        assert!(!value.text.contains("Bollinger"));
    }
}

#[test]
fn footprint_volume_keeps_each_bars_candle_direction_and_its_title() {
    let mut chart = interactive_chart();
    chart
        .add_indicator(ChartIndicator::Volume)
        .expect("volume is created");
    assert_eq!(
        volume_binding(&chart).source,
        chart.product_series.price_bars,
        "volume is computed over the complete product bars"
    );
    let volume_row = |chart: &AerisChartView, index: usize| {
        chart
            .legend_rows_at(Some(i64::try_from(index).expect("small index")))
            .into_iter()
            .find(|row| row.item == LegendItem::Volume)
            .expect("volume legend")
    };
    let (_, [open, _, _, close]) = chart.engine.data_layer().series_data(0).unwrap();
    let up = (0..close.len())
        .find(|&index| close[index] > open[index])
        .expect("an up bar");
    let down = (0..close.len())
        .find(|&index| close[index] < open[index])
        .expect("a down bar");
    let title = volume_row(&chart, up).title;
    let up_color = volume_row(&chart, up).values[0].color.clone();
    let down_color = volume_row(&chart, down).values[0].color.clone();
    assert_ne!(up_color, down_color);

    // Turning the average on and off reinstalls the indicator, which reuses storage slots.
    let mut settings = chart.volume_settings().expect("volume settings");
    settings.average.enabled = true;
    assert!(chart.set_volume_settings(settings.clone()));
    settings.average.enabled = false;
    assert!(chart.set_volume_settings(settings));
    chart.set_chart_type(ChartType::Footprint);

    assert_eq!(
        volume_row(&chart, up).title,
        title,
        "the row is titled after the columns, not the hidden average"
    );
    assert_eq!(volume_row(&chart, up).values[0].color, up_color);
    assert_eq!(
        volume_row(&chart, down).values[0].color,
        down_color,
        "a bar the tape does not cover keeps its candle direction"
    );
}

#[test]
fn legend_options_hide_rows_or_their_values_without_hiding_series() {
    let mut chart = interactive_chart();
    let ema = chart
        .add_indicator(ChartIndicator::Ema)
        .expect("EMA is created");
    let row = |chart: &AerisChartView, item: LegendItem| {
        chart.legend_rows().into_iter().find(|row| row.item == item)
    };
    let ema_item = LegendItem::Indicator(ema[0]);
    assert_eq!(chart.legend_options(), ChartLegendOptions::default());
    let symbol = row(&chart, LegendItem::Asset).expect("symbol row");
    assert_ne!(symbol.values, [] as [LegendValue; 0]);
    let symbol_title = symbol.title;
    assert_ne!(
        row(&chart, ema_item).expect("EMA row").values,
        [] as [LegendValue; 0]
    );

    let values_hidden = ChartLegendOptions {
        symbol_values: false,
        indicator_values: false,
        ..ChartLegendOptions::default()
    };
    assert!(chart.set_legend_options(values_hidden));
    assert!(!chart.set_legend_options(values_hidden));
    let symbol = row(&chart, LegendItem::Asset).expect("symbol name stays");
    assert_eq!(symbol.title, symbol_title);
    assert_eq!(symbol.values, [] as [LegendValue; 0]);
    let indicator = row(&chart, ema_item).expect("EMA name stays");
    assert_eq!(indicator.values, [] as [LegendValue; 0]);

    assert!(chart.set_legend_options(ChartLegendOptions {
        symbol: false,
        indicators: false,
        ..ChartLegendOptions::default()
    }));
    assert_eq!(chart.legend_rows().len(), 0);
    assert!(series_entry(&chart, ema[0]).visible);
}

#[test]
fn collapsing_the_indicator_legend_folds_only_price_pane_rows_behind_its_toggle() {
    let mut chart = interactive_chart();
    assert_eq!(
        chart.legend_presentation().indicator_toggle,
        None,
        "a price pane without indicator rows has nothing to fold"
    );
    let ema = chart
        .add_indicator(ChartIndicator::Ema)
        .expect("EMA is created");
    let macd = chart
        .add_indicator(ChartIndicator::Macd)
        .expect("MACD is created");
    chart
        .engine
        .recompute_layout_with_measure(true, |_, _| 48.0, |_, _| 48.0);
    let items = |presentation: &LegendPresentation| {
        presentation
            .rows
            .iter()
            .map(|row| row.item)
            .collect::<Vec<_>>()
    };

    let expanded = chart.legend_presentation();
    assert_eq!(
        expanded.indicator_toggle,
        Some(IndicatorLegendToggle::Expanded)
    );
    assert!(items(&expanded).contains(&LegendItem::Indicator(ema[0])));

    assert!(chart.toggle_indicator_legend_collapsed());
    assert!(chart.legend_options().indicators_collapsed);
    let collapsed = chart.legend_presentation();
    assert_eq!(
        collapsed.indicator_toggle,
        Some(IndicatorLegendToggle::Collapsed)
    );
    let shown = items(&collapsed);
    assert!(shown.contains(&LegendItem::Asset), "the symbol row stays");
    assert!(!shown.contains(&LegendItem::Indicator(ema[0])));
    assert!(
        shown.contains(&LegendItem::Indicator(macd[0])),
        "a separate pane keeps its only label"
    );
    assert!(
        series_entry(&chart, ema[0]).visible,
        "folding the legend never hides the indicator"
    );

    assert!(chart.set_legend_options(ChartLegendOptions {
        indicators: false,
        ..chart.legend_options()
    }));
    assert_eq!(
        chart.legend_presentation().indicator_toggle,
        None,
        "a hidden indicator legend has no toggle"
    );
    assert!(chart.set_legend_options(ChartLegendOptions::default()));
    assert!(chart.toggle_indicator_legend_collapsed());
    assert!(chart.toggle_indicator_legend_collapsed());
    assert_eq!(
        chart.legend_presentation(),
        expanded,
        "unfolding brings every row back"
    );
}

#[test]
fn legend_visibility_preserves_rows_and_indicator_removal_clears_bindings() {
    let mut chart = interactive_chart();
    let sma = chart
        .add_indicator(ChartIndicator::Sma)
        .expect("SMA is created")[0];

    assert_ne!(chart.legend_rows()[0].values, [] as [LegendValue; 0]);
    assert!(chart.set_legend_item_visible(LegendItem::Asset, false));
    assert!(!series_entry(&chart, 0).visible);
    assert_eq!(chart.legend_rows()[0].item, LegendItem::Asset);
    assert!(!chart.legend_rows()[0].visible);
    assert_eq!(chart.legend_rows()[0].values, [] as [LegendValue; 0]);
    assert!(chart.set_legend_item_visible(LegendItem::Indicator(sma), false));
    assert!(!series_entry(&chart, sma).visible);
    let sma_row = chart
        .legend_rows()
        .into_iter()
        .find(|row| row.item == LegendItem::Indicator(sma))
        .expect("SMA legend remains while hidden");
    assert!(!sma_row.visible);
    assert_eq!(sma_row.values, [] as [LegendValue; 0]);
    assert!(chart.set_legend_item_visible(LegendItem::Indicator(sma), true));
    assert!(series_entry(&chart, sma).visible);
    assert!(
        chart
            .legend_rows()
            .iter()
            .any(|row| row.item == LegendItem::Indicator(sma)
                && row.visible
                && !row.values.is_empty())
    );
    assert!(chart.remove_legend_indicator(LegendItem::Indicator(sma)));
    assert!(
        chart
            .legend_rows()
            .iter()
            .all(|row| row.item != LegendItem::Indicator(sma))
    );
    assert!(!chart.remove_legend_indicator(LegendItem::Asset));
}

#[test]
fn hidden_volume_keeps_its_legend_until_removed() {
    let mut chart = interactive_chart();
    let volume = chart
        .add_indicator(ChartIndicator::Volume)
        .expect("volume is created")[0];

    assert!(chart.set_legend_item_visible(LegendItem::Volume, false));
    assert!(!series_entry(&chart, volume).visible);
    assert!(chart.has_indicators());
    let volume_row = chart
        .legend_rows()
        .into_iter()
        .find(|row| row.item == LegendItem::Volume)
        .expect("volume legend remains while hidden");
    assert!(!volume_row.visible);
    assert_eq!(volume_row.values, [] as [LegendValue; 0]);
    assert!(chart.remove_legend_indicator(LegendItem::Volume));
    assert!(!chart.has_indicators());
    assert!(
        chart
            .legend_rows()
            .iter()
            .all(|row| row.item != LegendItem::Volume)
    );
}

fn custom_volume_settings() -> VolumeSettings {
    VolumeSettings {
        up_color: Some("#123456".to_string()),
        down_color: Some("#65432180".to_string()),
        average: VolumeAverageSettings {
            enabled: true,
            kind: VolumeAverageKind::Exponential,
            length: 9,
            color: Some("#FF9800".to_string()),
        },
        placement: VolumePlacement::OwnPane,
    }
}

fn volume_binding(chart: &AerisChartView) -> aeris_charts_engine::IndicatorBindingInfo {
    chart
        .engine
        .indicator_bindings()
        .into_iter()
        .find(|binding| matches!(binding.kind, IndicatorKind::Volume { .. }))
        .expect("one engine volume binding")
}

#[test]
fn volume_settings_rebuild_the_engine_indicator_and_keep_its_legend_state() {
    let mut chart = interactive_chart();
    let price_panes = chart.engine.panes.len();
    assert!(!chart.set_volume_settings(VolumeSettings::default()));
    let defaults = chart
        .add_indicator(ChartIndicator::Volume)
        .expect("volume is created");
    assert_eq!(chart.volume_settings(), Some(VolumeSettings::default()));
    assert!(
        !series_entry(&chart, defaults[1]).visible,
        "the average starts off"
    );
    assert_eq!(
        chart.engine.indicator_binding_pane(defaults[0]),
        Some(IndicatorPane::Separate)
    );
    assert_eq!(chart.engine.panes.len(), price_panes + 1);

    let settings = custom_volume_settings();
    assert!(chart.set_legend_item_visible(LegendItem::Volume, false));
    assert!(chart.set_volume_settings(settings.clone()));
    assert!(
        !chart.set_volume_settings(settings.clone()),
        "unchanged settings are a no-op"
    );
    let mut invalid = settings.clone();
    invalid.average.length = 0;
    assert!(!chart.set_volume_settings(invalid));
    assert_eq!(chart.volume_settings(), Some(settings.clone()));

    let binding = volume_binding(&chart);
    assert_eq!(
        binding.kind,
        IndicatorKind::Volume {
            period: 9,
            exponential: true
        }
    );
    let [columns, average] = binding.outputs[..] else {
        panic!("volume has columns and an average");
    };
    assert_eq!(
        chart.engine.indicator_binding_pane(columns),
        Some(IndicatorPane::Separate)
    );
    assert_eq!(chart.engine.panes.len(), price_panes + 1);
    assert!(
        !series_entry(&chart, columns).visible && !series_entry(&chart, average).visible,
        "new settings keep the legend's hidden state"
    );
    assert_eq!(series_entry(&chart, columns).up_color, settings.up_color);
    assert_eq!(
        series_entry(&chart, columns).down_color,
        settings.down_color
    );
    assert_eq!(
        series_entry(&chart, average).line_color,
        settings.average.color
    );
    assert_eq!(
        series_entry(&chart, average).line_width,
        Some(1.0),
        "the average keeps the engine's thin default"
    );
    assert!(chart.set_legend_item_visible(LegendItem::Volume, true));
    assert!(series_entry(&chart, columns).visible && series_entry(&chart, average).visible);
}

#[test]
fn volume_settings_restore_with_the_chart_and_release_their_own_pane() {
    let mut chart = interactive_chart();
    let price_panes = chart.engine.panes.len();
    chart
        .add_indicator(ChartIndicator::Volume)
        .expect("volume is created");
    let settings = custom_volume_settings();
    assert!(chart.set_volume_settings(settings.clone()));

    let states = chart.indicator_states();
    assert_eq!(
        states,
        vec![ChartIndicatorState {
            indicator: ChartIndicator::Volume,
            visible: true,
            volume: Some(settings.clone()),
            session_profile: None,
        }]
    );
    let mut restored = interactive_chart();
    restored
        .restore_indicator_states(&states)
        .expect("persisted volume restores");
    assert_eq!(restored.indicator_states(), states);
    assert_eq!(restored.engine.panes.len(), price_panes + 1);

    let mut disabled = settings;
    disabled.average.enabled = false;
    disabled.placement = VolumePlacement::PricePane;
    assert!(chart.set_volume_settings(disabled));
    let outputs = volume_binding(&chart).outputs;
    assert!(series_entry(&chart, outputs[0]).visible);
    assert!(!series_entry(&chart, outputs[1]).visible);
    assert_eq!(
        chart.engine.panes.len(),
        price_panes,
        "its own pane collapses"
    );
}

#[test]
fn keyboard_delete_of_the_selected_volume_leaves_nothing_to_restore() {
    let mut chart = interactive_chart();
    chart
        .add_indicator(ChartIndicator::Volume)
        .expect("volume is created");
    let columns = volume_binding(&chart).outputs[0];
    let revision = chart.user_state_revision();
    chart.engine.set_selected_series(Some(columns));
    assert!(key(&mut chart, ChartKey::Delete));
    assert_eq!(
        chart.indicator_states(),
        Vec::new(),
        "a deleted volume is not restored, hidden, on the next instrument or interval"
    );
    assert_eq!(chart.volume_settings(), None);
    assert!(
        chart.user_state_revision() > revision,
        "the removal persists"
    );
}

#[test]
fn volume_in_its_own_pane_keeps_its_height_when_settings_change_after_a_resize() {
    let mut chart = interactive_chart();
    chart
        .add_indicator(ChartIndicator::Volume)
        .expect("volume is created");
    let mut settings = VolumeSettings::default();
    assert_eq!(settings.placement, VolumePlacement::OwnPane);
    let layout = |chart: &mut AerisChartView| {
        chart
            .engine
            .recompute_layout_with_measure(true, |_, _| 48.0, |_, _| 48.0);
    };
    layout(&mut chart);
    let volume_pane = chart.engine.panes.len() - 1;
    chart.engine.drag_pane_separator(volume_pane - 1, -20.0);
    layout(&mut chart);
    let resized = chart.engine.panes[volume_pane].height;

    settings.average.enabled = true;
    assert!(chart.set_volume_settings(settings));
    layout(&mut chart);
    let volume_pane = chart.engine.panes.len() - 1;
    assert!(
        chart.engine.panes[volume_pane].height > resized * 0.5,
        "enabling the average keeps the volume pane open: {} after {resized}",
        chart.engine.panes[volume_pane].height
    );
}

#[test]
fn a_resized_volume_pane_keeps_its_height_on_a_rebuilt_chart() {
    let layout = |chart: &mut AerisChartView| {
        chart.sync_pane_heights();
        chart
            .engine
            .recompute_layout_with_measure(true, |_, _| 48.0, |_, _| 48.0);
    };
    let mut chart = interactive_chart();
    chart
        .add_indicator(ChartIndicator::Volume)
        .expect("volume is created");
    layout(&mut chart);
    assert_eq!(chart.engine.panes.len(), 2);
    let default_height = chart.engine.panes[1].height;
    assert!(
        default_height < chart.engine.panes[0].height * 0.2,
        "a fresh volume pane opens small: {default_height}"
    );
    assert!(
        chart.pane_heights().is_empty(),
        "untouched panes persist nothing"
    );

    let revision = chart.user_state_revision();
    let separator = chart.engine.panes[1].top;
    drag(&mut chart, (300.0, separator), (300.0, separator + 25.0));
    layout(&mut chart);
    let resized = chart.engine.panes[1].height / chart.engine.panes[0].height;
    assert!(
        chart.user_state_revision() > revision,
        "the resize persists"
    );
    let heights = chart.pane_heights();
    assert_eq!(heights.len(), 1);
    assert_eq!(heights[0].content, ChartPaneContent::Volume);

    // An interval switch builds a new chart and restores the saved presentation onto it.
    let mut rebuilt = interactive_chart();
    rebuilt
        .add_indicator(ChartIndicator::Volume)
        .expect("volume is created");
    rebuilt.restore_pane_heights(&heights);
    layout(&mut rebuilt);
    let restored = rebuilt.engine.panes[1].height / rebuilt.engine.panes[0].height;
    assert!(
        (restored - resized).abs() < 1e-3,
        "the rebuilt volume pane keeps the chosen height: {restored} vs {resized}"
    );
    assert_eq!(rebuilt.pane_heights(), heights);
}

#[test]
fn pane_content_identifiers_round_trip() {
    for content in [
        ChartPaneContent::Volume,
        ChartPaneContent::CumulativeDelta,
        ChartPaneContent::Delta,
        ChartPaneContent::Indicator {
            indicator: ChartIndicator::Rsi,
            occurrence: 1,
        },
        ChartPaneContent::Study(7),
    ] {
        assert_eq!(
            ChartPaneContent::from_identifier(&content.identifier()),
            Some(content)
        );
    }
    assert_eq!(
        ChartPaneContent::from_identifier("indicator.unknown.0"),
        None
    );
    assert_eq!(ChartPaneContent::from_identifier("study.x"), None);
    assert_eq!(ChartPaneContent::from_identifier(""), None);
}

#[test]
fn native_indicator_hover_selection_and_delete_reach_aeris_charts() {
    let mut chart = interactive_chart();
    let indicator = chart
        .add_indicator(ChartIndicator::Sma)
        .expect("SMA is created")[0];
    chart
        .engine
        .recompute_layout_with_measure(true, |_, _| 48.0, |_, _| 48.0);
    let (x, y) = visible_series_point(&chart, indicator);
    assert_eq!(chart.engine.hit_test_series(x, y), Some(indicator));

    hover(&mut chart, x, y);
    assert_eq!(chart.engine.hovered_series(), Some(indicator));
    assert_eq!(cursor(&chart), ChartCursor::Pointer);
    click(&mut chart, x, y);
    assert_eq!(chart.engine.selected_series(), Some(indicator));
    assert!(chart.has_deletable_selection());

    assert_eq!(chart.remove_selection(), SelectionRemoval::Removed);
    assert!(chart.engine.indicator_info(indicator).is_none());
    assert!(
        chart
            .engine
            .series_entries()
            .iter()
            .all(|series| series.id != indicator || series.removed)
    );
}

#[test]
fn grouped_indicator_delete_removes_every_native_output() {
    let mut chart = interactive_chart();
    let outputs = chart
        .add_indicator(ChartIndicator::Macd)
        .expect("MACD is created");
    chart.engine.set_selected_series(Some(outputs[1]));

    assert_eq!(chart.remove_selection(), SelectionRemoval::Removed);
    for output in outputs {
        assert!(
            chart
                .engine
                .series_entries()
                .iter()
                .all(|series| series.id != output || series.removed)
        );
    }
}

#[test]
fn clear_indicators_removes_every_native_output_including_volume() {
    let mut chart = interactive_chart();
    assert!(!chart.has_indicators());
    let volume = chart
        .add_indicator(ChartIndicator::Volume)
        .expect("volume is shown");
    let macd = chart
        .add_indicator(ChartIndicator::Macd)
        .expect("MACD is created");
    assert!(chart.has_indicators());

    assert!(chart.clear_indicators());
    assert!(!chart.has_indicators());
    assert_eq!(chart.volume_settings(), None);
    for output in volume.into_iter().chain(macd) {
        assert!(
            chart
                .engine
                .series_entries()
                .iter()
                .all(|series| series.id != output || series.removed)
        );
    }
    assert!(!chart.clear_indicators());
    assert!(
        chart
            .engine
            .data_layer()
            .series_data(chart.product_series.volume)
            .is_some_and(|(times, _)| !times.is_empty()),
        "the product volume weights stay for the other readers"
    );
    assert_eq!(
        chart
            .add_indicator(ChartIndicator::Volume)
            .expect("volume can be shown again")
            .len(),
        2
    );
    assert!(chart.has_indicators());
}

#[test]
fn product_series_are_protected_and_volume_remains_reusable() {
    let mut chart = interactive_chart();
    chart.engine.set_selected_series(Some(0));
    assert!(!chart.has_deletable_selection());
    assert_eq!(chart.remove_selection(), SelectionRemoval::Protected);
    assert!(series_entry(&chart, 0).visible);

    chart
        .engine
        .set_selected_series(Some(chart.product_series.volume));
    assert_eq!(chart.remove_selection(), SelectionRemoval::Protected);

    let volume = chart
        .add_indicator(ChartIndicator::Volume)
        .expect("volume is shown");
    chart.engine.set_selected_series(Some(volume[1]));
    assert!(chart.has_deletable_selection());
    assert_eq!(chart.remove_selection(), SelectionRemoval::Removed);
    assert_eq!(chart.volume_settings(), None);
    assert!(
        volume
            .iter()
            .all(|&output| chart.engine.indicator_info(output).is_none()),
        "removing either output removes the whole volume indicator"
    );
    let again = chart
        .add_indicator(ChartIndicator::Volume)
        .expect("volume can be shown again");
    assert!(series_entry(&chart, again[0]).visible);
}

#[test]
fn replay_volume_drives_histogram_and_vwap_with_real_weights() {
    let replay = EmbeddedReplaySource
        .load_snapshot(LoadEmbeddedReplay { bar_count: 16 })
        .expect("embedded replay validates");
    let mut chart = AerisChartView::with_replay(&replay);
    let (_, volume_columns) = chart
        .engine
        .data_layer()
        .series_data(chart.product_series.volume)
        .expect("parallel volume series");
    let expected_volume = replay
        .bars()
        .iter()
        .map(|item| {
            item.value()
                .volume
                .to_f64()
                .expect("fixture volume fits f64")
        })
        .collect::<Vec<_>>();
    assert_eq!(volume_columns[3], expected_volume);
    assert!(!series_entry(&chart, chart.product_series.volume).visible);
    assert!(series_entry(&chart, chart.product_series.volume).histogram_updown);
    assert_eq!(
        series_entry(&chart, chart.product_series.volume).price_scale_target,
        PriceScaleTarget::Overlay
    );

    let volume = chart
        .add_indicator(ChartIndicator::Volume)
        .expect("volume histogram");
    assert!(!series_entry(&chart, chart.product_series.volume).visible);
    let (_, columns) = chart
        .engine
        .data_layer()
        .series_data(volume[0])
        .expect("volume columns");
    assert_eq!(columns[3], expected_volume);
    assert!(series_entry(&chart, volume[0]).visible);

    let vwap = chart
        .add_indicator(ChartIndicator::Vwap)
        .expect("volume-weighted average");
    assert_eq!(vwap.len(), 1);
    assert_eq!(
        chart
            .engine
            .indicator_info(vwap[0])
            .map(|info| info.kind.into_owned()),
        Some("vwap".to_owned())
    );
    let (_, vwap_columns) = chart
        .engine
        .data_layer()
        .series_data(vwap[0])
        .expect("vwap output data");
    assert_eq!(vwap_columns[3].len(), replay.bars().len());
    assert!(vwap_columns[3].iter().all(|value| value.is_finite()));
}

#[test]
fn resetting_chart_settings_preserves_mixed_volume_column_colors() {
    let replay = EmbeddedReplaySource
        .load_snapshot(LoadEmbeddedReplay { bar_count: 16 })
        .expect("embedded replay validates");
    let mut chart = AerisChartView::with_replay(&replay);
    let volume = chart
        .add_indicator(ChartIndicator::Volume)
        .expect("volume histogram is available");
    chart
        .engine
        .recompute_layout_with_measure(true, |_, _| 48.0, |_, _| 48.0);
    chart.engine.fit_content();

    let volume_colors = |chart: &mut AerisChartView| {
        let frame = chart.engine.build_frame();
        assert_eq!(
            frame.panes.len(),
            2,
            "volume defaults to its own separate pane"
        );
        frame.panes[1]
            .main
            .iter()
            .filter_map(|primitive| match primitive {
                Prim::Rect { color, .. } if color.a() == 128 => Some(color.0),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let before = volume_colors(&mut chart);
    assert!(
        before.len() >= 2 && before.iter().copied().collect::<HashSet<_>>().len() == 2,
        "the replay must include visible rising and falling volume columns"
    );

    chart.reset_appearance_settings();
    assert!(series_entry(&chart, volume[0]).histogram_updown);
    assert_eq!(
        volume_colors(&mut chart),
        before,
        "settings reset must retain the actual rendered volume direction colors"
    );
}

#[test]
fn indicator_api_rejects_an_empty_chart_without_inventing_series() {
    let mut chart = AerisChartView::empty();
    let initial_series = chart.engine.series.len();

    for indicator in ChartIndicator::ALL {
        assert_eq!(
            chart.add_indicator(indicator),
            Err(ChartIndicatorError::MarketDataUnavailable)
        );
    }

    assert_eq!(chart.engine.series.len(), initial_series);
}

#[test]
fn study_output_projection_preserves_gaps_fences_generations_and_removes_cleanly() {
    let mut chart = AerisChartView::empty();
    let timestamps = [
        60_i64 * 1_000_000_000,
        120_i64 * 1_000_000_000,
        180_i64 * 1_000_000_000,
    ];
    let first = [None, Some(20.0), Some(30.0)];
    let descriptor = ChartStudyOutputDescriptor {
        title: "Test Study",
        legend_label: None,
        plot: ChartStudyPlotKind::Line,
        pane: ChartStudyPaneTarget::Price,
        scale: ChartStudyScaleTarget::Primary,
        settings_available: true,
        threshold_region: None,
        point_style: ChartStudyPointStyle::Uniform,
        input_requirements: ChartStudyInputRequirements::BARS
            .with(ChartStudyInputStream::Trades)
            .with(ChartStudyInputStream::Depth),
    };

    assert_eq!(
        chart.install_study_output(7, 0, descriptor, 1, &timestamps, &first),
        Ok(true)
    );
    let state = study_output(&chart, 7, 0);
    let points = chart.engine.series_data(state.series_id);
    assert_eq!(points.len(), 3);
    assert!(points[0].close.is_nan());
    assert_eq!(points[1].close.to_bits(), 20.0_f64.to_bits());
    assert_eq!(points[2].close.to_bits(), 30.0_f64.to_bits());
    assert_eq!(series_entry(&chart, state.series_id).title, "Test Study");
    assert!(!series_entry(&chart, state.series_id).countdown_visible);
    assert!(chart.has_indicators());
    assert!(!chart.clear_indicators());
    assert_eq!(chart.study_visible(7), Some(true));
    assert!(chart.set_study_visible(7, false));
    assert_eq!(chart.study_visible(7), Some(false));

    let duplicate_generation_values = [Some(1.0), Some(2.0), Some(3.0)];
    assert_eq!(
        chart.install_study_output(
            7,
            0,
            descriptor,
            1,
            &timestamps,
            &duplicate_generation_values,
        ),
        Ok(false)
    );
    assert_eq!(
        chart.engine.series_data(state.series_id)[2].close.to_bits(),
        30.0_f64.to_bits()
    );

    let newer = [Some(10.0), Some(20.0), Some(40.0)];
    assert_eq!(
        chart.install_study_output(7, 0, descriptor, 2, &timestamps, &newer),
        Ok(true)
    );
    assert_eq!(study_output(&chart, 7, 0).series_id, state.series_id);
    assert_eq!(
        chart.engine.series_data(state.series_id)[2].close.to_bits(),
        40.0_f64.to_bits()
    );
    assert_eq!(chart.study_visible(7), Some(false));
    assert!(chart.legend_rows().iter().any(|row| {
        row.item
            == LegendItem::Study {
                study_id: 7,
                series_id: state.series_id,
            }
            && row.title == "Test Study"
            && row.settings_available
    }));

    assert!(chart.remove_study_outputs(&[7]));
    assert_eq!(
        chart.engine.external_study_outputs(),
        [] as [aeris_charts_engine::ExternalStudyOutputInfo; 0]
    );
    assert_eq!(chart.study_visible(7), None);
    assert!(
        chart
            .engine
            .series_entries()
            .iter()
            .all(|series| series.id != state.series_id || series.removed)
    );
    assert!(!chart.remove_study_outputs(&[7]));
}

#[test]
fn study_output_projection_retains_typed_input_requirements() {
    let mut chart = AerisChartView::empty();
    let descriptor = ChartStudyOutputDescriptor {
        title: "Trade depth study",
        legend_label: None,
        plot: ChartStudyPlotKind::Line,
        pane: ChartStudyPaneTarget::Price,
        scale: ChartStudyScaleTarget::Primary,
        settings_available: false,
        threshold_region: None,
        point_style: ChartStudyPointStyle::Uniform,
        input_requirements: ChartStudyInputRequirements::BARS
            .with(ChartStudyInputStream::Trades)
            .with(ChartStudyInputStream::Depth),
    };
    chart
        .install_study_output(9, 0, descriptor, 1, &[60_i64 * 1_000_000_000], &[Some(1.0)])
        .expect("study output installs");
    let requirements = chart
        .study_output_input_requirements(9, 0)
        .expect("study input metadata is retained");
    assert!(requirements.contains(ChartStudyInputStream::Bars));
    assert!(requirements.contains(ChartStudyInputStream::Trades));
    assert!(requirements.contains(ChartStudyInputStream::Depth));
    assert!(!requirements.contains(ChartStudyInputStream::Quotes));
}

#[test]
fn study_output_projection_inherits_native_series_defaults() {
    let mut chart = AerisChartView::empty();
    assert!(
        chart.engine.series_apply_price_format_json(
            0,
            r#"{"type":"price","precision":4,"min_move":0.0001}"#,
        )
    );
    let descriptor = ChartStudyOutputDescriptor {
        title: "Defaults",
        legend_label: None,
        plot: ChartStudyPlotKind::Line,
        pane: ChartStudyPaneTarget::Price,
        scale: ChartStudyScaleTarget::Primary,
        settings_available: false,
        threshold_region: None,
        point_style: ChartStudyPointStyle::Uniform,
        input_requirements: ChartStudyInputRequirements::NONE,
    };
    chart
        .install_study_output(
            88,
            0,
            descriptor,
            1,
            &[60_i64 * 1_000_000_000],
            &[Some(1.0)],
        )
        .expect("study installs");
    let series_id = study_output(&chart, 88, 0).series_id;
    let entry = series_entry(&chart, series_id);
    assert_eq!(entry.line_width, Some(2.0));
    assert_eq!(entry.price_format.precision, 4);
}

#[test]
fn study_output_projection_rejects_invalid_presentation_before_creating_series() {
    let mut chart = AerisChartView::empty();
    let initial_series = chart.engine.series.len();
    let descriptor = ChartStudyOutputDescriptor {
        title: "Invalid Threshold Histogram",
        legend_label: Some("Histogram"),
        plot: ChartStudyPlotKind::Histogram,
        pane: ChartStudyPaneTarget::Dedicated { group: 0 },
        scale: ChartStudyScaleTarget::Primary,
        settings_available: false,
        threshold_region: Some(ChartStudyThresholdRegion {
            lower: 20.0,
            upper: 80.0,
        }),
        point_style: ChartStudyPointStyle::Uniform,
        input_requirements: ChartStudyInputRequirements::NONE,
    };

    assert_eq!(
        chart.install_study_output(
            99,
            0,
            descriptor,
            1,
            &[60_i64 * 1_000_000_000],
            &[Some(50.0)],
        ),
        Err(ChartStudyOutputError::InvalidPresentation)
    );
    assert_eq!(
        chart.engine.external_study_outputs(),
        [] as [aeris_charts_engine::ExternalStudyOutputInfo; 0]
    );
    assert_eq!(chart.engine.series.len(), initial_series);
}

#[test]
fn study_legend_control_ids_do_not_overflow_or_alias_control_kinds() {
    let study = LegendItem::Study {
        study_id: u64::MAX,
        series_id: u32::MAX,
    };
    let visibility = legend_control_element_id(study, LegendControl::Visibility(true));
    let settings = legend_control_element_id(study, LegendControl::Settings);
    let remove = legend_control_element_id(study, LegendControl::Remove);

    assert_eq!(visibility.1, (1_u64 << 63) | u64::from(u32::MAX));
    assert_ne!(visibility, settings);
    assert_ne!(settings, remove);
    assert_ne!(visibility, remove);
    assert_ne!(
        visibility,
        legend_control_element_id(LegendItem::Asset, LegendControl::Visibility(true))
    );
}

#[test]
fn selected_study_output_requests_one_owner_level_removal_without_deleting_a_line() {
    let mut chart = AerisChartView::empty();
    let timestamps = [60_i64 * 1_000_000_000];
    let values = [Some(20.0)];
    let descriptor = ChartStudyOutputDescriptor {
        title: "Bollinger Bands",
        legend_label: None,
        plot: ChartStudyPlotKind::Line,
        pane: ChartStudyPaneTarget::Price,
        scale: ChartStudyScaleTarget::Primary,
        settings_available: true,
        threshold_region: None,
        point_style: ChartStudyPointStyle::Uniform,
        input_requirements: ChartStudyInputRequirements::NONE,
    };
    assert_eq!(
        chart.install_study_output(11, 0, descriptor, 1, &timestamps, &values),
        Ok(true)
    );
    assert_eq!(
        chart.install_study_output(11, 1, descriptor, 1, &timestamps, &values),
        Ok(true)
    );
    let series_ids = study_series_ids(&chart, 11);
    chart.engine.set_selected_series(Some(series_ids[1]));

    assert_eq!(chart.remove_selection(), SelectionRemoval::Study(11));
    assert_eq!(chart.engine.selected_series(), None);
    assert!(
        series_ids
            .iter()
            .all(|id| !series_entry(&chart, *id).removed)
    );
}

#[test]
fn selecting_one_runtime_study_output_selects_the_complete_indicator() {
    let mut chart = interactive_chart();
    let source = chart.engine.series_data(0);
    let timestamps = source
        .iter()
        .map(|point| point.time.saturating_mul(1_000_000_000))
        .collect::<Vec<_>>();
    let upper = source
        .iter()
        .map(|point| Some(point.close + 10.0))
        .collect::<Vec<_>>();
    let lower = source
        .iter()
        .map(|point| Some(point.close - 10.0))
        .collect::<Vec<_>>();
    let descriptor = ChartStudyOutputDescriptor {
        title: "Bollinger Bands",
        legend_label: None,
        plot: ChartStudyPlotKind::Line,
        pane: ChartStudyPaneTarget::Price,
        scale: ChartStudyScaleTarget::Primary,
        settings_available: true,
        threshold_region: None,
        point_style: ChartStudyPointStyle::Uniform,
        input_requirements: ChartStudyInputRequirements::NONE,
    };
    assert_eq!(
        chart.install_study_output(11, 0, descriptor, 1, &timestamps, &upper),
        Ok(true)
    );
    assert_eq!(
        chart.install_study_output(11, 1, descriptor, 1, &timestamps, &lower),
        Ok(true)
    );
    chart
        .engine
        .recompute_layout_with_measure(true, |_, _| 48.0, |_, _| 48.0);
    let series_ids = study_series_ids(&chart, 11);
    let selected = series_ids[1];
    let (x, y) = visible_series_point(&chart, selected);

    click(&mut chart, x, y);
    assert_eq!(chart.engine.selected_series(), Some(selected));
    assert_eq!(
        chart.engine.selected_series_members().collect::<Vec<_>>(),
        series_ids
    );
}

#[test]
fn study_update_badge_propagates_to_legend_row_and_clears_on_removal() {
    let mut chart = AerisChartView::empty();
    let timestamps = [60_i64 * 1_000_000_000];
    let values = [Some(42.0)];
    let descriptor = ChartStudyOutputDescriptor {
        title: "Community SMA",
        legend_label: None,
        plot: ChartStudyPlotKind::Line,
        pane: ChartStudyPaneTarget::Price,
        scale: ChartStudyScaleTarget::Primary,
        settings_available: true,
        threshold_region: None,
        point_style: ChartStudyPointStyle::Uniform,
        input_requirements: ChartStudyInputRequirements::NONE,
    };
    assert_eq!(
        chart.install_study_output(77, 0, descriptor, 1, &timestamps, &values),
        Ok(true)
    );
    let badge = ChartStudyUpdateBadge {
        installed_version: 1,
        latest_version: 2,
        publisher_name: "Alice Trader".to_string(),
        updating: false,
    };
    assert!(chart.set_study_update_badge(77, Some(badge.clone())));
    assert!(!chart.set_study_update_badge(77, Some(badge.clone())));
    assert_eq!(chart.study_update_badge(77), Some(&badge));

    let row = chart
        .legend_rows()
        .into_iter()
        .find(|row| matches!(row.item, LegendItem::Study { study_id: 77, .. }))
        .expect("study row present");
    assert_eq!(row.update_badge, Some(badge));

    assert!(chart.remove_study_outputs(&[77]));
    assert_eq!(chart.study_update_badge(77), None);
}

#[test]
fn multi_output_study_legend_visibility_toggles_the_whole_study() {
    let mut chart = AerisChartView::empty();
    let timestamps = [60_i64 * 1_000_000_000];
    let values = [Some(20.0)];
    let upper = ChartStudyOutputDescriptor {
        title: "Bollinger 20 2",
        legend_label: Some("Upper"),
        plot: ChartStudyPlotKind::Line,
        pane: ChartStudyPaneTarget::Price,
        scale: ChartStudyScaleTarget::Primary,
        settings_available: true,
        threshold_region: None,
        point_style: ChartStudyPointStyle::Uniform,
        input_requirements: ChartStudyInputRequirements::NONE,
    };
    let lower = ChartStudyOutputDescriptor {
        legend_label: Some("Lower"),
        ..upper
    };

    assert_eq!(
        chart.install_study_output(11, 0, upper, 1, &timestamps, &values),
        Ok(true)
    );
    assert_eq!(
        chart.install_study_output(11, 1, lower, 1, &timestamps, &values),
        Ok(true)
    );
    let colors = chart
        .engine
        .external_study_outputs()
        .into_iter()
        .filter(|output| output.study_id == 11)
        .map(|output| {
            series_entry(&chart, output.series_id)
                .line_color
                .clone()
                .expect("study output has a stable color")
        })
        .collect::<HashSet<_>>();
    assert_eq!(colors.len(), 2);
    let legend_rows = chart
        .legend_rows()
        .into_iter()
        .filter(|row| matches!(row.item, LegendItem::Study { study_id: 11, .. }))
        .collect::<Vec<_>>();
    assert_eq!(legend_rows.len(), 1);
    assert_eq!(legend_rows[0].title, "Bollinger 20 2");
    assert!(
        legend_rows[0]
            .values
            .iter()
            .any(|value| value.text.starts_with("Upper "))
    );
    assert!(
        legend_rows[0]
            .values
            .iter()
            .any(|value| value.text.starts_with("Lower "))
    );
    let legend_item = legend_rows[0].item;

    assert!(chart.set_legend_item_visible(legend_item, false));
    assert_eq!(chart.study_visible(11), Some(false));
    assert!(
        chart
            .engine
            .external_study_outputs()
            .iter()
            .filter(|output| output.study_id == 11)
            .all(|output| !series_entry(&chart, output.series_id).visible)
    );
    assert!(chart.set_legend_item_visible(legend_item, true));
    assert_eq!(chart.study_visible(11), Some(true));
}

#[test]
fn study_outputs_inherit_indicator_chrome_and_live_updates_do_not_dirty_layout() {
    let mut chart = AerisChartView::empty();
    chart.apply_indicator_chrome_preferences(false, false, false);
    let timestamps = [60_i64 * 1_000_000_000];
    let descriptor = ChartStudyOutputDescriptor {
        title: "EMA 20",
        legend_label: None,
        plot: ChartStudyPlotKind::Line,
        pane: ChartStudyPaneTarget::Price,
        scale: ChartStudyScaleTarget::Primary,
        settings_available: true,
        threshold_region: None,
        point_style: ChartStudyPointStyle::Uniform,
        input_requirements: ChartStudyInputRequirements::NONE,
    };

    assert_eq!(
        chart.install_study_output(7, 0, descriptor, 1, &timestamps, &[Some(20.0)]),
        Ok(true)
    );
    let series_id = study_output(&chart, 7, 0).series_id;
    let series = series_entry(&chart, series_id);
    assert!(!series.title_visible);
    assert!(!series.last_value_visible);
    assert!(!series.price_line_visible);
    assert!(!series.countdown_visible);

    chart.reset_appearance_settings();
    assert!(
        !series_entry(&chart, series_id).countdown_visible,
        "appearance reset must not give a derived study candle-close ownership"
    );

    chart.layout_dirty = false;
    assert_eq!(
        chart.install_study_output(7, 0, descriptor, 2, &timestamps, &[Some(21.0)]),
        Ok(true)
    );
    assert!(!chart.layout_dirty);
}

#[test]
fn study_output_projection_rejects_subsecond_time_without_mutating_chart_state() {
    let mut chart = AerisChartView::empty();
    let initial_series = chart.engine.series.len();

    assert_eq!(
        chart.install_study_output(
            9,
            0,
            ChartStudyOutputDescriptor {
                title: "Tick Study",
                legend_label: None,
                plot: ChartStudyPlotKind::Line,
                pane: ChartStudyPaneTarget::Price,
                scale: ChartStudyScaleTarget::Primary,
                settings_available: false,
                threshold_region: None,
                point_style: ChartStudyPointStyle::Uniform,
                input_requirements: ChartStudyInputRequirements::NONE,
            },
            1,
            &[1_000_000_001],
            &[Some(1.0)],
        ),
        Err(ChartStudyOutputError::UnsupportedTimestampPrecision)
    );
    assert_eq!(
        chart.engine.external_study_outputs(),
        [] as [aeris_charts_engine::ExternalStudyOutputInfo; 0]
    );
    assert_eq!(chart.engine.series.len(), initial_series);
}

#[test]
fn study_outputs_share_declared_dedicated_pane_with_independent_plot_and_scale_kinds() {
    let mut chart = AerisChartView::empty();
    let timestamps = [60_i64 * 1_000_000_000, 120_i64 * 1_000_000_000];
    let values = [Some(1.0), Some(2.0)];

    assert_eq!(
        chart.install_study_output(
            11,
            0,
            ChartStudyOutputDescriptor {
                title: "Signal",
                legend_label: Some("Signal"),
                plot: ChartStudyPlotKind::Line,
                pane: ChartStudyPaneTarget::Dedicated { group: 3 },
                scale: ChartStudyScaleTarget::Primary,
                settings_available: true,
                threshold_region: None,
                point_style: ChartStudyPointStyle::Uniform,
                input_requirements: ChartStudyInputRequirements::NONE,
            },
            1,
            &timestamps,
            &values,
        ),
        Ok(true)
    );
    assert_eq!(
        chart.install_study_output(
            11,
            1,
            ChartStudyOutputDescriptor {
                title: "Histogram",
                legend_label: Some("Histogram"),
                plot: ChartStudyPlotKind::Histogram,
                pane: ChartStudyPaneTarget::Dedicated { group: 3 },
                scale: ChartStudyScaleTarget::Left,
                settings_available: true,
                threshold_region: None,
                point_style: ChartStudyPointStyle::Uniform,
                input_requirements: ChartStudyInputRequirements::NONE,
            },
            2,
            &timestamps,
            &values,
        ),
        Ok(true)
    );

    let line = study_output(&chart, 11, 0);
    let histogram = study_output(&chart, 11, 1);
    let line_entry = series_entry(&chart, line.series_id);
    let histogram_entry = series_entry(&chart, histogram.series_id);
    assert_eq!(line_entry.kind, aeris_charts_engine::SeriesKind::Line);
    assert_eq!(
        histogram_entry.kind,
        aeris_charts_engine::SeriesKind::Histogram
    );
    assert_ne!(line_entry.pane_index, 0);
    assert_eq!(line_entry.pane_index, histogram_entry.pane_index);
    assert_eq!(line_entry.price_scale_target, PriceScaleTarget::Right);
    assert_eq!(histogram_entry.price_scale_target, PriceScaleTarget::Left);
    let pane_id = chart
        .engine
        .pane_stable_id(line_entry.pane_index)
        .expect("dedicated study pane has a stable identity");
    assert_eq!(
        chart.engine.pane_index_for_id(pane_id),
        Some(line_entry.pane_index)
    );

    assert!(chart.remove_study_outputs(&[11]));
    assert!(chart.engine.pane_index_for_id(pane_id).is_none());
}

#[test]
fn indicator_metadata_matches_the_legacy_picker_copy() {
    assert_eq!(ChartIndicator::ALL.len(), 11);
    assert_eq!(ChartIndicator::from_identifier("wma"), None);
    assert_eq!(ChartIndicator::from_identifier("dema"), None);
    assert_eq!(ChartIndicator::Volume.label(), "Volume");
    assert_eq!(
        ChartIndicator::VolumeProfile.label(),
        "Volume Profile (Visible Range)"
    );
    assert_eq!(ChartIndicator::Vwap.parameters(), "Session anchored");
    assert_eq!(ChartIndicator::Sma.label(), "Simple Moving Average");
    assert_eq!(ChartIndicator::Ema.label(), "Exponential Moving Average");
    assert_eq!(ChartIndicator::Sma.parameters(), "Period 20");
    assert_eq!(
        ChartIndicator::Bollinger.parameters(),
        "Period 20 · Deviation 2"
    );
    assert_eq!(
        ChartIndicator::Macd.parameters(),
        "Fast 12 · Slow 26 · Signal 9"
    );
    assert_eq!(ChartIndicator::Stochastic.parameters(), "%K 14 · %D 3");
    assert_eq!(ChartIndicator::Atr.parameters(), "Period 14");
    assert_eq!(ChartType::Tpo.label(), "TPO (market profile)");
    assert_eq!(
        ChartIndicator::SessionVolumeProfile.label(),
        "Volume Profile (Session)"
    );
}

#[test]
fn anchored_drawing_tools_commit_real_aeris_charts_drawings_and_return_to_cursor() {
    let mut chart = interactive_chart();
    let tools = [
        (DrawingKind::TrendLine, 2, 160.0),
        (DrawingKind::HorizontalLine, 1, 180.0),
        (DrawingKind::VerticalLine, 1, 200.0),
        (DrawingKind::HorizontalRay, 1, 220.0),
        (DrawingKind::Rectangle, 2, 240.0),
        (DrawingKind::Text, 1, 260.0),
    ];
    let anchor_x = [260.0, 340.0];

    for (index, (tool, anchors, y)) in tools.into_iter().enumerate() {
        chart.set_drawing_tool(Some(tool));
        assert_eq!(chart.drawing_tool(), Some(tool));
        assert!(
            !chart.engine.drawing_create_active(),
            "arming must not start a pre-click handle"
        );
        for &x in anchor_x.iter().take(anchors) {
            click(&mut chart, x, y);
        }
        assert_eq!(chart.drawing_count(), index + 1);
        assert_eq!(chart.drawing_tool(), None);
        assert!(!chart.engine.drawing_create_active());
    }
    assert!(
        chart.is_editing_text(),
        "a placed text drawing opens its editor"
    );
}

#[test]
fn straight_line_tools_draw_with_the_aeris_charts_two_pixel_default() {
    let mut chart = interactive_chart();
    let tools = [
        (DrawingKind::TrendLine, 2, 2.0),
        (DrawingKind::Ray, 2, 2.0),
        (DrawingKind::ExtendedLine, 2, 2.0),
        (DrawingKind::InfoLine, 2, 2.0),
        (DrawingKind::TrendAngle, 2, 2.0),
        (DrawingKind::ArrowLine, 2, 2.0),
        (DrawingKind::HorizontalLine, 1, 2.0),
        (DrawingKind::HorizontalRay, 1, 2.0),
        (DrawingKind::VerticalLine, 1, 2.0),
        (DrawingKind::CrossLine, 1, 2.0),
        (DrawingKind::Rectangle, 2, 1.0),
    ];

    let mut y = 120.0;
    for (tool, anchors, width) in tools {
        chart.set_drawing_tool(Some(tool));
        y += 20.0;
        for &x in [260.0, 340.0].iter().take(anchors) {
            click(&mut chart, x, y);
        }
        let drawing = chart
            .engine
            .drawings()
            .last()
            .expect("tool placed a drawing");
        assert_eq!(drawing.kind, tool);
        assert_eq!(drawing.width, width, "{tool:?} default stroke");
    }
}

#[test]
fn every_aeris_charts_drawing_tool_arms_from_the_host_toolbar() {
    let mut chart = interactive_chart();
    let kinds: Vec<_> = (0..=u8::MAX).filter_map(DrawingKind::from_u8).collect();
    assert!(
        kinds.len() >= 85,
        "the engine catalog shrank to {}",
        kinds.len()
    );
    for kind in kinds {
        chart.set_drawing_tool(Some(kind));
        assert_eq!(chart.drawing_tool(), Some(kind), "{kind:?} must arm");
    }
    chart.set_drawing_tool(None);
    assert_eq!(chart.drawing_tool(), None);
}

#[test]
fn data_bound_profile_tools_read_the_product_price_and_volume_series() {
    let mut chart = interactive_chart();
    assert_eq!(
        chart
            .engine
            .series_volume_source(chart.product_series.price_bars),
        Some(chart.product_series.volume),
        "the product bars register their volume with Aeris Charts"
    );
    for (kind, anchors) in [
        (DrawingKind::FixedRangeVolumeProfile, 2),
        (DrawingKind::AnchoredVolumeProfile, 1),
        (DrawingKind::AnchoredVwap, 1),
    ] {
        chart.set_drawing_tool(Some(kind));
        for &x in [220.0, 360.0].iter().take(anchors) {
            click(&mut chart, x, 200.0);
        }
        let id = chart
            .selected_drawing_id()
            .expect("profile drawing commits");
        assert!(
            chart
                .engine
                .drawing(id)
                .is_some_and(|drawing| drawing.profile.is_none()),
            "{kind:?} carries no host binding; Aeris Charts resolves its source"
        );
        match chart.engine.profile_drawing_snapshot(id) {
            Ok(aeris_charts_engine::ProfileDrawingSnapshot::Volume(profile)) => {
                assert_ne!(kind, DrawingKind::AnchoredVwap);
                assert!(profile.candle_approximation, "{kind:?} reads candle volume");
                assert!(!profile.rows.is_empty(), "{kind:?} has volume rows");
            }
            Ok(aeris_charts_engine::ProfileDrawingSnapshot::Vwap(points)) => {
                assert_eq!(kind, DrawingKind::AnchoredVwap);
                assert!(!points.is_empty(), "anchored VWAP has points");
            }
            Err(error) => panic!("{kind:?} has no profile data: {error:?}"),
        }
    }
}

#[test]
fn icon_stamps_place_the_chosen_registered_stamp() {
    let mut chart = interactive_chart();
    let mut x = 200.0;
    for stamp in ChartDrawingStamp::ALL {
        chart.set_drawing_stamp(stamp);
        assert_eq!(chart.drawing_tool(), Some(DrawingKind::IconStamp));
        click(&mut chart, x, 220.0);
        x += 32.0;
        let id = chart.selected_drawing_id().expect("stamp commits");
        assert_eq!(
            chart
                .engine
                .drawing(id)
                .and_then(|drawing| drawing.icon_name.as_deref()),
            Some(stamp.icon_name())
        );
    }
    assert_eq!(chart.drawing_count(), ChartDrawingStamp::ALL.len());
}

#[test]
fn drawings_document_round_trips_after_indicator_panes_are_recreated() {
    let mut source = interactive_chart();
    source
        .add_indicator(ChartIndicator::Rsi)
        .expect("RSI creates its oscillator pane");
    source.set_drawing_tool(Some(DrawingKind::HorizontalLine));
    click(&mut source, 300.0, 180.0);
    assert!(source.set_selected_drawing_locked(true));
    let oscillator_id = source
        .engine
        .add_drawing(
            DrawingKind::HorizontalLine,
            1,
            vec![aeris_charts_engine::DrawingPoint {
                logical: 10.0,
                price: 50.0,
            }],
            None,
        )
        .expect("oscillator drawing creates");
    source.engine.set_selected_drawing(Some(oscillator_id));
    assert!(source.set_selected_drawing_locked(true));
    let json = source.export_drawings_json().expect("drawings export");

    let mut restored = interactive_chart();
    restored
        .add_indicator(ChartIndicator::Rsi)
        .expect("RSI recreates its oscillator pane");
    restored
        .import_drawings_json(&json)
        .expect("drawings restore");

    assert_eq!(restored.drawing_count(), 2);
    assert_eq!(restored.engine.drawings()[0].pane_index, 0);
    assert_eq!(restored.engine.drawings()[1].pane_index, 1);
    assert_eq!(restored.drawings_lock_summary().locked_count, 2);
}

#[test]
fn legacy_drawings_restore_at_their_saved_exchange_time_with_their_locks() {
    let replay = EmbeddedReplaySource
        .load_snapshot(LoadEmbeddedReplay { bar_count: 16 })
        .expect("embedded replay validates");
    let point = |logical| aeris_charts_engine::DrawingPoint {
        logical,
        price: 100.0,
    };
    let mut source = AerisChartView::with_replay(&replay);
    let id = source
        .engine
        .add_drawing(
            DrawingKind::TrendLine,
            0,
            vec![point(7.5), point(12.0)],
            None,
        )
        .expect("drawing creates");
    let document: serde_json::Value =
        serde_json::from_str(&source.export_drawings_json().expect("drawings export"))
            .expect("export is JSON");
    let mut legacy = document["drawings"].clone();
    let saved_time = legacy[0]["points"][0]["time"].take();
    let saved_points = legacy[0]["points"]
        .as_array_mut()
        .expect("anchors are an array");
    for anchor in saved_points.iter_mut() {
        anchor
            .as_object_mut()
            .expect("anchor is an object")
            .remove("time");
    }
    saved_points[0] = serde_json::json!({
        "logical": 5.5,
        "price": 100.0,
        "aeris_anchor_time": saved_time,
    });

    let mut restored = AerisChartView::with_replay(&replay);
    restored
        .import_drawings_json(
            &crate::saved_drawings_document(&legacy.to_string(), &[id])
                .expect("legacy drawings upgrade"),
        )
        .expect("drawings restore");
    let drawing = &restored.engine.drawings()[0];
    assert!((drawing.points[0].logical - 7.5).abs() < 1e-9);
    assert!((drawing.points[1].logical - 12.0).abs() < 1e-9);
    assert!(drawing.locked);
}

#[test]
fn ctrl_leaves_the_cursor_crosshair_raw_without_drawing_work() {
    let mut chart = interactive_chart();
    assert_eq!(chart.drawing_tool(), None);

    let x = chart.engine.time_scale.logical_to_coordinate(32.0);
    let y = 200.0;
    hover(&mut chart, x, y);
    let free = chart.engine.build_frame();
    chart.engine.input_modifiers_changed(CTRL);
    let held = chart.engine.build_frame();
    let crosshair_color = Color::parse_css(&chart.engine.options.get().crosshair.horz_line.color)
        .expect("the package crosshair color is valid");
    let crosshair_y = |frame: &ChartFrame| {
        frame.panes[0].main.iter().find_map(|prim| match prim {
            Prim::HLine { y, color, .. } if *color == crosshair_color => Some(*y),
            _ => None,
        })
    };

    assert_eq!(crosshair_y(&free), crosshair_y(&held));
    assert_eq!(chart.drawing_tool(), None);
}

#[test]
fn armed_ctrl_magnet_snaps_the_crosshair_without_a_preview_dot() {
    let mut chart = interactive_chart();
    chart.set_drawing_tool(Some(DrawingKind::TrendLine));
    assert!(!chart.engine.drawing_create_active());

    let x = chart.engine.time_scale.logical_to_coordinate(32.0);
    let y = 200.0;
    hover(&mut chart, x, y);
    let free = chart.engine.build_frame();
    chart.engine.input_modifiers_changed(CTRL);
    let held = chart.engine.build_frame();
    let crosshair_color = Color::parse_css(&chart.engine.options.get().crosshair.horz_line.color)
        .expect("the package crosshair color is valid");
    let crosshair_y = |frame: &ChartFrame| {
        frame.panes[0].main.iter().find_map(|prim| match prim {
            Prim::HLine { y, color, .. } if *color == crosshair_color => Some(*y),
            _ => None,
        })
    };

    // Ctrl/Cmd is the drawing magnet: with a tool armed it snaps to the bar's rendered prices.
    assert_ne!(crosshair_y(&free), crosshair_y(&held));
    assert_eq!(
        held.panes[0]
            .main
            .iter()
            .filter(|prim| matches!(prim, Prim::Circle { .. }))
            .count(),
        0,
        "arming a tool must not create a pre-click anchor handle"
    );
}

#[test]
fn aeris_charts_upgrade_keeps_crosshair_visible_during_creation_and_after_cancel() {
    let mut chart = interactive_chart();
    let color = Color::parse_css(&chart.engine.options.get().crosshair.horz_line.color)
        .expect("crosshair color");
    let visible = |frame: &ChartFrame| {
        frame.panes[0].main.iter().any(
            |primitive| matches!(primitive, Prim::HLine { color: actual, .. } if *actual == color),
        )
    };
    hover(&mut chart, 300.0, 200.0);
    assert!(visible(&chart.engine.build_frame()));
    chart.set_drawing_tool(Some(DrawingKind::TrendLine));
    hover(&mut chart, 300.0, 200.0);
    assert!(
        visible(&chart.engine.build_frame()),
        "an armed tool keeps the crosshair"
    );
    click(&mut chart, 300.0, 200.0);
    hover(&mut chart, 320.0, 220.0);
    assert!(
        chart.engine.crosshair.is_some(),
        "host pointer coordinates remain available"
    );
    assert!(
        visible(&chart.engine.build_frame()),
        "a pending creation keeps the crosshair"
    );
    chart.cancel_drawing();
    hover(&mut chart, 300.0, 200.0);
    assert!(visible(&chart.engine.build_frame()));
}

#[test]
fn text_tool_place_enters_edit_mode_and_keeps_typed_label() {
    let mut chart = interactive_chart();
    chart.set_drawing_tool(Some(DrawingKind::Text));
    click(&mut chart, 300.0, 200.0);
    assert!(chart.is_editing_text());
    assert_eq!(chart.drawing_tool(), None);

    assert!(chart.engine.drawing_text_edit_insert("NQ"));
    assert_eq!(
        chart.engine.drawing_text_edit().map(|(_, text, _)| text),
        Some("NQ")
    );
    assert!(chart.finish_text_edit());
    assert!(!chart.is_editing_text());
    assert_eq!(chart.drawing_count(), 1);
    assert_eq!(chart.engine.drawings()[0].text, "NQ");
}

#[test]
fn trend_line_hover_and_first_label_click_edit_without_replacing_the_line() {
    let mut chart = interactive_chart();
    chart.set_drawing_tool(Some(DrawingKind::TrendLine));
    click(&mut chart, 260.0, 160.0);
    click(&mut chart, 340.0, 160.0);
    let id = chart.engine.drawings()[0].id;
    let (label_x, label_y, _) = chart.engine.drawing_text_transform(id).unwrap();
    let label_x = label_x - 20.0;
    assert!(chart.engine.hit_test_drawing(label_x, label_y).is_none());

    hover(&mut chart, label_x, label_y);
    assert_eq!(chart.engine.hovered_text(), Some(id));
    assert_eq!(cursor(&chart), ChartCursor::Text);
    assert!(chart.engine.build_frame().panes[0].main.iter().any(
        |primitive| matches!(primitive, Prim::RotatedText { text, .. } if text == "+ Add text")
    ));
    click(&mut chart, label_x, label_y);
    assert_eq!(
        chart
            .engine
            .drawing_text_edit()
            .map(|(editing, _, _)| editing),
        Some(id)
    );
    assert!(chart.engine.drawing_text_edit_insert("Breakout"));
    assert!(chart.finish_text_edit());
    assert_eq!(
        chart
            .engine
            .drawing(id)
            .map(|drawing| drawing.text.as_str()),
        Some("Breakout")
    );

    assert!(chart.engine.begin_drawing_text_edit(id, true));
    assert!(chart.engine.set_drawing_text_edit("Breakout!", 9));
    click(&mut chart, 260.0, 160.0);
    assert!(!chart.is_editing_text());
    assert_eq!(
        chart
            .engine
            .drawing(id)
            .map(|drawing| drawing.text.as_str()),
        Some("Breakout!")
    );

    chart.engine.input_pointer_leave();
    assert_eq!(chart.engine.hovered_text(), None);

    assert!(chart.engine.begin_drawing_text_edit(id, true));
    assert!(chart.engine.set_drawing_text_edit("", 0));
    assert!(chart.finish_text_edit());
    assert_eq!(chart.drawing_count(), 1);
    assert_eq!(
        chart
            .engine
            .drawing(id)
            .map(|drawing| drawing.text.as_str()),
        Some("")
    );
}

#[test]
fn pointer_exit_keeps_the_active_text_edit_session() {
    let mut chart = interactive_chart();
    chart.set_drawing_tool(Some(DrawingKind::Text));
    click(&mut chart, 300.0, 200.0);

    chart.engine.input_pointer_leave();
    chart.engine.input_cancel();

    assert!(chart.is_editing_text());
    assert!(chart.engine.drawing_text_edit_insert("ES"));
    assert_eq!(
        chart.engine.drawing_text_edit().map(|(_, text, _)| text),
        Some("ES")
    );
}

#[test]
fn text_edit_accepts_committed_altgr_and_multicharacter_input() {
    use aeris_charts_render_gpui::input::text_edit_key;
    use gpui::Modifiers;

    let mut chart = interactive_chart();
    chart.set_drawing_tool(Some(DrawingKind::Text));
    click(&mut chart, 300.0, 200.0);
    let event =
        |key: &str, text: &str, modifiers: Modifiers, prefer_character_input| KeyDownEvent {
            keystroke: gpui::Keystroke {
                modifiers,
                key: key.into(),
                key_char: Some(text.into()),
            },
            is_held: false,
            prefer_character_input,
        };
    text_edit_key(
        &mut chart.engine,
        &event(
            "q",
            "@",
            Modifiers {
                control: true,
                alt: true,
                ..Modifiers::default()
            },
            true,
        ),
    );
    text_edit_key(
        &mut chart.engine,
        &event("emoji", "👩‍💻", Modifiers::default(), false),
    );
    assert_eq!(
        chart.engine.drawing_text_edit().map(|(_, text, _)| text),
        Some("@👩‍💻")
    );
}

#[test]
fn unfinished_empty_text_edit_is_removed_on_finish() {
    let mut chart = interactive_chart();
    chart.set_drawing_tool(Some(DrawingKind::Text));
    click(&mut chart, 300.0, 200.0);
    assert!(chart.is_editing_text());
    assert!(chart.finish_text_edit());
    assert!(!chart.is_editing_text());
    assert_eq!(chart.drawing_count(), 0);
}

#[test]
fn freehand_tools_stay_armed_between_strokes_until_a_right_click() {
    for kind in [DrawingKind::Brush, DrawingKind::Highlighter] {
        let mut chart = interactive_chart();
        chart.set_drawing_tool(Some(kind));

        drag(&mut chart, (240.0, 180.0), (320.0, 240.0));
        drag(&mut chart, (340.0, 200.0), (420.0, 260.0));

        assert_eq!(
            chart.drawing_count(),
            2,
            "{kind:?} draws stroke after stroke"
        );
        assert_eq!(chart.drawing_tool(), Some(kind));
        assert!(!chart.engine.brush_create_active());

        chart.engine.input_context_menu(300.0, 200.0);
        assert_eq!(chart.drawing_tool(), None, "a right click disarms {kind:?}");
    }
}

#[test]
fn brush_capture_coalesces_pointer_samples_to_one_knot_per_flush() {
    let mut chart = interactive_chart();
    chart.set_drawing_tool(Some(DrawingKind::Brush));

    press(&mut chart, 100.0, 100.0);
    for offset in 1..=8 {
        let x = 100.0 + f64::from(offset);
        move_to(&mut chart, pointer(x, 100.0 + x), true);
    }
    assert!(
        chart.engine.flush_coalesced_input(),
        "the newest pending sample is captured once"
    );
    assert!(
        !chart.engine.flush_coalesced_input(),
        "an idle flush without a pending sample captures nothing"
    );
    release(&mut chart, 180.0, 180.0);

    let drawing = &chart.engine.drawings()[0];
    assert_eq!(drawing.kind, DrawingKind::Brush);
    assert_eq!(
        drawing.points.len(),
        3,
        "start + one coalesced move + release; intermediate staircase samples must not become knots"
    );
}

#[test]
fn path_stays_armed_until_enter_or_double_click_finishes() {
    let mut chart = interactive_chart();
    chart.set_drawing_tool(Some(DrawingKind::Path));
    assert!(
        !chart.engine.drawing_create_active(),
        "arming must not start a pre-click handle"
    );

    click(&mut chart, 260.0, 180.0);
    click(&mut chart, 340.0, 220.0);
    click(&mut chart, 400.0, 200.0);
    assert_eq!(chart.drawing_count(), 0);
    assert_eq!(chart.drawing_tool(), Some(DrawingKind::Path));
    assert!(key(&mut chart, ChartKey::Backspace));
    assert!(key(&mut chart, ChartKey::Enter));
    assert_eq!(chart.drawing_count(), 1);
    assert_eq!(chart.engine.drawings()[0].kind, DrawingKind::Path);
    assert_eq!(chart.engine.drawings()[0].points.len(), 2);
    assert_eq!(chart.drawing_tool(), None);

    chart.set_drawing_tool(Some(DrawingKind::Path));
    click(&mut chart, 260.0, 200.0);
    double_click(&mut chart, 340.0, 240.0);
    assert_eq!(chart.drawing_count(), 2);
    assert_eq!(chart.drawing_tool(), None);
    assert!(!chart.engine.drawing_create_active());
}

#[test]
fn cursor_selects_and_moves_unlocked_drawings_but_locked_drawings_do_not_drag() {
    let mut chart = interactive_chart();
    chart.set_drawing_tool(Some(DrawingKind::HorizontalLine));
    click(&mut chart, 300.0, 200.0);
    let id = chart.selected_drawing_id().expect("drawing selected");
    let (_, drawing_y) = chart
        .engine
        .drawing_point_to_coordinate(id, 0)
        .expect("drawing coordinate");
    let before = chart.engine.drawing(id).expect("drawing").points.clone();
    chart.set_drawing_tool(None);

    assert!(chart.set_selected_drawing_locked(true));
    drag(&mut chart, (500.0, drawing_y), (500.0, drawing_y + 30.0));
    assert_eq!(chart.engine.drawing(id).expect("drawing").points, before);
    assert_eq!(chart.selected_drawing_id(), Some(id));

    assert!(chart.set_selected_drawing_locked(false));
    press(&mut chart, 500.0, drawing_y);
    assert!(chart.engine.drawing_drag_active());
    assert_eq!(cursor(&chart), ChartCursor::Grabbing);
    move_to(&mut chart, pointer(500.0, drawing_y + 30.0), true);
    release(&mut chart, 500.0, drawing_y + 30.0);
    assert!(!chart.engine.drawing_drag_active());
    assert_ne!(chart.engine.drawing(id).expect("drawing").points, before);
}

#[test]
fn control_drag_box_selection_drives_group_toolbar_actions() {
    let mut chart = interactive_chart();
    for y in [180.0, 240.0, 330.0] {
        chart.set_drawing_tool(Some(DrawingKind::HorizontalLine));
        click(&mut chart, 300.0, y);
    }
    assert_eq!(chart.drawing_count(), 3);
    let ids = chart
        .engine
        .drawings()
        .iter()
        .map(|drawing| drawing.id)
        .collect::<Vec<_>>();

    drag_with(&mut chart, (500.0, 150.0), (560.0, 260.0), CTRL);
    assert_eq!(chart.selected_drawing_count(), 2);
    assert_eq!(chart.engine.selected_drawings(), &ids[..2]);

    assert!(chart.apply_selected_drawings_options(&serde_json::json!({ "color": "#7b1fa2" })));
    let colors = chart
        .engine
        .drawings()
        .iter()
        .map(|drawing| drawing.color.clone())
        .collect::<Vec<_>>();
    assert_eq!(colors[..2], ["#7b1fa2", "#7b1fa2"]);
    assert_ne!(colors[2], "#7b1fa2");

    assert!(chart.set_selected_drawing_locked(true));
    assert!(!chart.set_selected_drawing_locked(true));
    assert!(chart.set_selected_drawing_locked(false));

    assert_eq!(chart.clone_selected_drawings().len(), 2);
    assert_eq!(chart.drawing_count(), 5);
    assert!(key_with(&mut chart, ChartKey::Undo, CTRL));
    assert_eq!(chart.drawing_count(), 3);

    chart.engine.set_selected_drawings(&ids[..2]);
    assert!(key(&mut chart, ChartKey::Delete));
    assert_eq!(chart.drawing_count(), 1);
    assert!(key_with(&mut chart, ChartKey::Undo, CTRL));
    assert_eq!(chart.drawing_count(), 3);
    assert_eq!(chart.selected_drawing_count(), 2);
}
#[test]
fn lock_summary_delete_clear_and_escape_follow_toolbar_contract() {
    let mut chart = interactive_chart();
    chart.set_drawing_tool(Some(DrawingKind::HorizontalLine));
    click(&mut chart, 300.0, 180.0);
    chart.set_drawing_tool(Some(DrawingKind::HorizontalLine));
    click(&mut chart, 300.0, 240.0);
    assert_eq!(chart.drawing_count(), 2);

    assert!(chart.set_all_drawings_locked(true));
    assert_eq!(
        chart.drawings_lock_summary(),
        DrawingsLockSummary {
            total: 2,
            locked_count: 2,
            all_locked: true,
        }
    );
    assert!(key(&mut chart, ChartKey::Delete));
    assert_eq!(chart.drawing_count(), 1);
    assert_eq!(chart.drawings_lock_summary().locked_count, 1);

    assert!(
        !key(&mut chart, ChartKey::Escape),
        "with nothing to cancel, Escape reaches the platform"
    );
    assert_eq!(chart.drawing_tool(), None);
    assert!(!chart.engine.drawing_create_active());
    chart.clear_drawings();
    assert_eq!(
        chart.drawings_lock_summary(),
        DrawingsLockSummary::default()
    );
    assert!(!key(&mut chart, ChartKey::Backspace));
}

#[test]
fn hiding_every_drawing_keeps_each_visibility_and_arming_a_tool_shows_them() {
    let mut chart = interactive_chart();
    for y in [180.0, 240.0] {
        chart.set_drawing_tool(Some(DrawingKind::HorizontalLine));
        click(&mut chart, 300.0, y);
    }
    assert_eq!(chart.drawing_count(), 2);
    let ids = chart
        .engine
        .drawings()
        .iter()
        .map(|drawing| drawing.id)
        .collect::<Vec<_>>();
    chart.engine.set_selected_drawings(&ids[..1]);
    assert!(chart.set_selected_drawings_visible(false));
    assert_eq!(chart.hidden_drawing_count(), 1);
    chart.engine.set_selected_drawings(&ids[1..]);
    chart.set_drawing_tool(Some(DrawingKind::HorizontalLine));

    let revision = chart.drawing_revision();
    assert!(chart.set_drawings_hidden(true));
    assert!(!chart.set_drawings_hidden(true));
    assert!(chart.drawings_hidden());
    assert_eq!(chart.drawing_tool(), None, "hiding disarms the tool");
    assert_eq!(chart.selected_drawing_count(), 0);
    assert_eq!(
        chart.drawing_revision(),
        revision,
        "hiding every drawing is view state, not a drawing edit"
    );
    assert_eq!(chart.hidden_drawing_count(), 1);

    chart.set_drawing_tool(Some(DrawingKind::HorizontalLine));
    assert!(
        !chart.drawings_hidden(),
        "arming a tool shows every drawing"
    );
    chart.set_drawing_tool(None);

    assert_eq!(chart.show_hidden_drawings(), 1);
    assert_eq!(chart.hidden_drawing_count(), 0);
    assert!(
        chart.drawing_revision() > revision,
        "the shown drawing syncs"
    );
    assert_eq!(chart.show_hidden_drawings(), 0);
    assert!(undo_chart(&mut chart));
    assert_eq!(
        chart.hidden_drawing_count(),
        1,
        "showing them is one undo step"
    );
}

fn step_chart_history(chart: &mut AerisChartView, undo: bool) -> (bool, Vec<ChartHostEvent>) {
    let stepped = chart.apply_history_step(undo);
    (stepped, chart.process_input_events())
}

fn undo_chart(chart: &mut AerisChartView) -> bool {
    step_chart_history(chart, true).0
}

fn redo_chart(chart: &mut AerisChartView) -> bool {
    step_chart_history(chart, false).0
}

#[test]
fn clearing_every_drawing_kind_keeps_frames_and_history_working() {
    let mut chart = interactive_chart();
    for kind in (0..=u8::MAX).filter_map(DrawingKind::from_u8) {
        chart.set_drawing_tool(Some(kind));
        for x in [260.0, 340.0, 420.0, 500.0, 580.0] {
            if chart.drawing_tool().is_none() {
                break;
            }
            click(&mut chart, x, 200.0);
        }
        chart.cancel_drawing();
    }
    assert!(chart.drawing_count() > 0);
    click(&mut chart, 300.0, 200.0);
    move_to(&mut chart, pointer(310.0, 205.0), false);
    std::hint::black_box(chart.engine.build_frame());

    chart.clear_drawings();
    chart.cancel_drawing();
    assert_eq!(chart.drawing_count(), 0);
    std::hint::black_box(chart.engine.build_frame());
    move_to(&mut chart, pointer(320.0, 210.0), false);
    std::hint::black_box(chart.engine.build_frame());
    assert!(undo_chart(&mut chart));
    assert!(chart.drawing_count() > 0);
    std::hint::black_box(chart.engine.build_frame());
}

#[test]
fn drawing_history_steps_back_and_forward_and_keeps_the_armed_tool() {
    let mut chart = interactive_chart();
    assert!(!chart.can_undo());
    assert!(!chart.can_redo());
    assert!(!undo_chart(&mut chart));

    let revision = chart.user_state_revision();
    chart.set_drawing_tool(Some(DrawingKind::HorizontalLine));
    click(&mut chart, 300.0, 180.0);
    chart.set_drawing_tool(Some(DrawingKind::HorizontalLine));
    click(&mut chart, 300.0, 240.0);
    assert_eq!(chart.drawing_count(), 2);
    assert!(chart.can_undo());
    assert!(
        chart.user_state_revision() > revision,
        "committed drawings dirty durable state"
    );

    chart.set_drawing_tool(Some(DrawingKind::HorizontalLine));
    let revision = chart.user_state_revision();
    assert!(undo_chart(&mut chart));
    assert!(chart.user_state_revision() > revision);
    assert_eq!(chart.drawing_count(), 1);
    assert!(chart.can_redo());
    assert_eq!(chart.drawing_tool(), Some(DrawingKind::HorizontalLine));
    assert!(
        !chart.engine.drawing_create_active(),
        "stepping history must keep the tool selected without a pre-click handle"
    );

    assert!(redo_chart(&mut chart));
    assert_eq!(chart.drawing_count(), 2);
    assert!(!chart.can_redo());
    assert!(!redo_chart(&mut chart));
}

#[test]
fn drawing_tool_reuses_last_edited_style_and_strips_non_style_fields() {
    let mut chart = interactive_chart();

    // Draw a horizontal line with default width (2.0), then change its width to 1.0 and lock it.
    chart.set_drawing_tool(Some(DrawingKind::HorizontalLine));
    click(&mut chart, 300.0, 180.0);
    let first = chart.selected_drawing_id().expect("first line selected");
    assert_eq!(
        chart
            .drawing_settings(first)
            .expect("settings")
            .number("width"),
        Some(2.0)
    );
    assert!(chart.apply_selected_drawings_options(&serde_json::json!({ "width": 1.0 })));
    assert!(chart.set_drawing_locked(first, true));

    let styles = chart.selected_drawing_style_options();
    assert_eq!(styles.len(), 1);
    assert_eq!(styles[0].0, DrawingKind::HorizontalLine);
    let saved_width_one = styles[0].1.clone();

    // Draw two more horizontal lines with the saved style: both draw at width 1.0 and unlocked.
    for y in [210.0, 240.0] {
        chart.set_drawing_tool_with_options(
            Some(DrawingKind::HorizontalLine),
            Some(&saved_width_one),
        );
        click(&mut chart, 300.0, y);
        let id = chart.selected_drawing_id().expect("new line selected");
        let settings = chart.drawing_settings(id).expect("settings");
        assert_eq!(settings.number("width"), Some(1.0));
        assert!(
            !settings.flag("locked"),
            "non-style locked state is stripped"
        );
    }

    // Change the latest line back to width 2.0 and draw again: width returns to 2.0.
    assert!(chart.apply_selected_drawings_options(&serde_json::json!({ "width": 2.0 })));
    let (kind, saved_width_two) = chart
        .drawing_style_options_json(chart.selected_drawing_id().expect("selected"))
        .expect("style extracted");
    assert_eq!(kind, DrawingKind::HorizontalLine);
    chart.set_drawing_tool_with_options(Some(DrawingKind::HorizontalLine), Some(&saved_width_two));
    click(&mut chart, 300.0, 270.0);
    let fourth = chart.selected_drawing_id().expect("fourth line selected");
    assert_eq!(
        chart
            .drawing_settings(fourth)
            .expect("settings")
            .number("width"),
        Some(2.0)
    );

    // Icon stamps preserve their chosen stamp icon while applying saved style options.
    chart.set_drawing_stamp(ChartDrawingStamp::Star);
    click(&mut chart, 340.0, 200.0);
    let star = chart.selected_drawing_id().expect("star stamp selected");
    assert!(chart.apply_drawing_options(star, &serde_json::json!({ "icon_size": 36.0 })));
    let (stamp_kind, stamp_style) = chart
        .drawing_style_options_json(star)
        .expect("stamp style extracted");
    assert_eq!(stamp_kind, DrawingKind::IconStamp);
    chart.set_drawing_stamp_with_options(ChartDrawingStamp::Bolt, Some(&stamp_style));
    click(&mut chart, 380.0, 200.0);
    let bolt = chart.selected_drawing_id().expect("bolt stamp selected");
    let bolt_settings = chart.drawing_settings(bolt).expect("bolt settings");
    assert_eq!(bolt_settings.number("icon_size"), Some(36.0));
    assert_eq!(
        bolt_settings.text("icon_name"),
        ChartDrawingStamp::Bolt.icon_name()
    );

    // Damaged persisted JSON falls back cleanly so arming a tool never fails.
    chart.set_drawing_tool_with_options(Some(DrawingKind::TrendLine), Some("{invalid json"));
    assert_eq!(chart.drawing_tool(), Some(DrawingKind::TrendLine));
}

fn has_legend_row(chart: &AerisChartView, item: LegendItem) -> bool {
    chart.legend_rows().iter().any(|row| row.item == item)
}

fn indicator_rows(chart: &AerisChartView) -> usize {
    chart
        .legend_rows()
        .iter()
        .filter(|row| matches!(row.item, LegendItem::Indicator(_)))
        .count()
}

#[test]
fn removed_indicators_come_back_on_undo_and_leave_again_on_redo() {
    let mut chart = interactive_chart();
    let sma = chart
        .add_indicator(ChartIndicator::Sma)
        .expect("SMA is created")[0];
    assert!(chart.can_undo());
    assert!(chart.remove_legend_indicator(LegendItem::Indicator(sma)));
    assert_eq!(indicator_rows(&chart), 0);

    let revision = chart.user_state_revision();
    assert!(undo_chart(&mut chart));
    assert_eq!(indicator_rows(&chart), 1, "undo brings the SMA back");
    assert!(chart.user_state_revision() > revision);
    assert!(chart.can_redo());

    assert!(redo_chart(&mut chart));
    assert_eq!(indicator_rows(&chart), 0, "redo removes it again");
    assert!(undo_chart(&mut chart));
    assert!(undo_chart(&mut chart));
    assert_eq!(
        indicator_rows(&chart),
        0,
        "the first undo step removes the added SMA"
    );
    assert!(!chart.can_undo());
}

#[test]
fn undoing_a_volume_removal_restores_its_settings_and_pane() {
    let mut chart = interactive_chart();
    chart
        .add_indicator(ChartIndicator::Volume)
        .expect("volume is created");
    let settings = custom_volume_settings();
    assert!(chart.set_volume_settings(settings.clone()));
    let panes = chart.engine.panes.len();

    assert!(chart.remove_legend_indicator(LegendItem::Volume));
    assert_eq!(chart.volume_settings(), None);
    assert!(undo_chart(&mut chart));
    assert_eq!(chart.volume_settings(), Some(settings.clone()));
    assert!(has_legend_row(&chart, LegendItem::Volume));
    assert_eq!(chart.engine.panes.len(), panes);
    assert_eq!(volume_binding(&chart).outputs.len(), 2);

    // The settings change is its own step: undo returns the defaults, redo the custom ones.
    assert!(undo_chart(&mut chart));
    assert_eq!(chart.volume_settings(), Some(VolumeSettings::default()));
    assert!(redo_chart(&mut chart));
    assert_eq!(chart.volume_settings(), Some(settings));
    assert!(redo_chart(&mut chart));
    assert_eq!(chart.volume_settings(), None);
    assert!(!has_legend_row(&chart, LegendItem::Volume));
}

#[test]
fn undoing_a_volume_profile_removal_tracks_the_restored_profile() {
    let mut chart = interactive_chart();
    chart
        .add_indicator(ChartIndicator::VolumeProfile)
        .expect("volume profile binds to price and volume");
    assert!(chart.remove_legend_indicator(LegendItem::VolumeProfile));
    assert!(!has_legend_row(&chart, LegendItem::VolumeProfile));

    assert!(undo_chart(&mut chart));
    assert!(has_legend_row(&chart, LegendItem::VolumeProfile));
    assert!(
        chart.add_indicator(ChartIndicator::VolumeProfile).is_err(),
        "the restored profile is the chart's one profile"
    );
    assert!(chart.remove_legend_indicator(LegendItem::VolumeProfile));
    assert!(!has_legend_row(&chart, LegendItem::VolumeProfile));
}

#[test]
fn order_flow_indicator_removal_is_undone_through_the_durable_settings() {
    let (mut chart, _) = candle_chart_with_big_trades(BigTradesSettings {
        size: BigTradesSize::Large,
        ..BigTradesSettings::default()
    });
    assert!(chart.remove_legend_indicator(LegendItem::BigTrades));
    assert_eq!(chart.order_flow_settings().big_trades, None);

    let (stepped, events) = step_chart_history(&mut chart, true);
    assert!(stepped);
    assert!(
        events
            .iter()
            .any(|event| matches!(event, ChartHostEvent::OrderFlowSettingsChanged)),
        "the host follows the restored order-flow settings"
    );
    assert_eq!(
        chart.order_flow_settings().big_trades.map(|big| big.size),
        Some(BigTradesSize::Large)
    );
    apply_two_print_tape(&mut chart);
    assert!(chart.drawn_big_trades().is_some());

    assert!(redo_chart(&mut chart));
    assert_eq!(chart.order_flow_settings().big_trades, None);
    apply_two_print_tape(&mut chart);
    assert_eq!(chart.drawn_big_trades(), None);
}

#[test]
fn clearing_indicators_is_one_undo_step() {
    let mut chart = interactive_chart();
    chart
        .add_indicator(ChartIndicator::Volume)
        .expect("volume is shown");
    chart
        .add_indicator(ChartIndicator::Macd)
        .expect("MACD is created");
    chart
        .add_indicator(ChartIndicator::VolumeProfile)
        .expect("volume profile is created");
    let states = chart.indicator_states();

    assert!(chart.clear_indicators());
    assert!(!chart.has_indicators());
    assert!(undo_chart(&mut chart));
    assert_eq!(chart.indicator_states(), states);
    assert!(redo_chart(&mut chart));
    assert!(!chart.has_indicators());
}

#[test]
fn restored_indicators_start_a_fresh_history() {
    let mut chart = interactive_chart();
    chart
        .add_indicator(ChartIndicator::Volume)
        .expect("volume is shown");
    chart
        .add_indicator(ChartIndicator::Sma)
        .expect("SMA is created");
    let mut restored = interactive_chart();
    restored
        .restore_indicator_states(&chart.indicator_states())
        .expect("saved indicators restore");
    assert_eq!(restored.indicator_states(), chart.indicator_states());
    assert!(!restored.can_undo());
    assert!(!restored.can_redo());
}

#[test]
fn cursor_mode_still_falls_through_to_chart_pan_on_a_drawing_miss() {
    let mut chart = interactive_chart();
    let offset = chart.engine.right_offset();
    drag(&mut chart, (300.0, 200.0), (360.0, 200.0));
    assert!((chart.engine.right_offset() - offset).abs() > f64::EPSILON);
    assert_eq!(chart.drawing_count(), 0);
}

#[test]
fn keyboard_navigation_scrolls_zooms_resets_and_ignores_unknown_keys() {
    let mut chart = interactive_chart();
    let offset = chart.engine.scroll_position();
    // Arrow pans are velocity-owned: the key starts an engine animation that key-up ends.
    assert!(key(&mut chart, ChartKey::ArrowRight));
    assert!(chart.engine.input_animating());
    chart.engine.input_tick(200.0);
    assert!(chart.engine.scroll_position() > offset);
    assert!(chart.engine.input_key_up(ChartKey::ArrowRight));
    assert!(!chart.engine.input_animating());

    let before_page = chart.engine.scroll_position();
    assert!(key(&mut chart, ChartKey::PageUp));
    let after_page_up = chart.engine.scroll_position();
    assert!(after_page_up < before_page);
    assert!(key(&mut chart, ChartKey::PageDown));
    assert!(chart.engine.scroll_position() > after_page_up);

    let spacing = chart.engine.bar_spacing();
    assert!(key(&mut chart, ChartKey::ZoomIn));
    assert!((chart.engine.bar_spacing() - spacing).abs() > f64::EPSILON);

    hover(&mut chart, 100.0, 100.0);
    assert!(chart.engine.crosshair.is_some());
    assert!(
        !key(&mut chart, ChartKey::Escape),
        "hover alone leaves Escape to the platform"
    );
    assert!(chart.engine.crosshair.is_none());
    assert!(key(&mut chart, ChartKey::Home));
    let reset_margin = chart.engine.pane_w * 0.10 / chart.engine.bar_spacing();
    assert!((chart.engine.scroll_position() - reset_margin).abs() < f64::EPSILON);
    chart.engine.scroll_to_position(-4.0);
    assert!(!chart.is_at_latest());
    assert!(key(&mut chart, ChartKey::End));
    assert!(chart.is_at_latest());
    assert!(aeris_charts_render_gpui::input::chart_key("a").is_none());
}

#[test]
fn native_pointer_state_ends_a_drag_when_mouse_up_was_lost() {
    let mut chart = interactive_chart();
    press(&mut chart, 300.0, 200.0);
    move_to(&mut chart, pointer(330.0, 200.0), true);
    assert_eq!(cursor(&chart), ChartCursor::Grabbing);

    move_to(&mut chart, pointer(340.0, 200.0), false);

    assert_eq!(cursor(&chart), ChartCursor::Crosshair);
    assert_eq!(chart.engine.crosshair, Some((340.0, 200.0)));
}

#[test]
fn host_modal_suspension_clears_crosshair_and_active_pointer_gestures() {
    let mut chart = interactive_chart();
    press(&mut chart, 300.0, 200.0);
    move_to(&mut chart, pointer(330.0, 200.0), true);
    assert!(chart.engine.crosshair.is_some());
    assert_eq!(cursor(&chart), ChartCursor::Grabbing);

    chart.suspend_pointer_interaction();

    assert!(chart.engine.crosshair.is_none());
    assert!(chart.engine.separator_hover.is_none());
    assert_eq!(
        chart.pointer_interaction,
        PointerInteractionState::Suspended
    );
    assert_eq!(chart.cursor_style(), CursorStyle::Arrow);
    let offset = chart.engine.right_offset();
    move_to(&mut chart, pointer(380.0, 200.0), true);
    assert_eq!(
        chart.engine.right_offset().to_bits(),
        offset.to_bits(),
        "a suspended gesture never resumes"
    );

    chart.resume_pointer_interaction();
    assert_eq!(chart.pointer_interaction, PointerInteractionState::Active);
    assert_eq!(chart.cursor_style(), CursorStyle::Crosshair);
}

#[test]
fn platform_crosshair_time_label_keeps_time_of_day_visible() {
    let mut chart = interactive_chart();
    let time = chart
        .engine
        .series_data(0)
        .last()
        .and_then(|bar| bar.time.to_f64())
        .expect("replay has a representable timestamp");
    let x = chart
        .engine
        .time_to_coordinate(time)
        .expect("replay timestamp is visible");
    chart.engine.crosshair = Some((x, 100.0));
    let measure =
        |text: &str, _bold: bool| f64::from(u32::try_from(text.len()).unwrap_or(u32::MAX)) * 7.0;

    let label = chart
        .engine
        .build_axis_frame(80.0, measure, measure)
        .labels
        .into_iter()
        .find(|label| label.midpoint == AxisTextMidpoint::StableTime)
        .expect("crosshair time label is present");

    assert!(chart.engine.time_visible);
    assert!(!chart.engine.seconds_visible);
    assert!(label.text.contains(':'), "time missing from {}", label.text);
    assert_ne!(
        label.text.split_whitespace().last(),
        Some("00:00"),
        "intraday crosshair collapsed to midnight in {}",
        label.text
    );
}

#[test]
fn platform_crosshair_time_label_omits_midnight_for_weekly_bars() {
    let baseline = EmbeddedReplaySource
        .load_snapshot(LoadEmbeddedReplay { bar_count: 3 })
        .expect("fixture snapshot");
    let week_starts = [1_735_689_600_i64, 1_736_294_400, 1_736_899_200];
    let bars = baseline
        .bars()
        .iter()
        .zip(week_starts)
        .map(|(item, timestamp)| {
            let mut bar = *item.value();
            bar.exchange_timestamp_seconds = timestamp;
            bar.exchange_timestamp_unix_nanos = timestamp.saturating_mul(1_000_000_000);
            bar
        })
        .collect();
    let mut definition = baseline.bar_definition().clone();
    definition.definition_id = "fixture:calendar-weeks:1".to_string();
    definition.interval_seconds = 7 * 86_400;
    definition.trades_per_bar = None;
    definition.calendar_months = None;
    let replay = ReplaySnapshot::try_new(
        baseline.instrument().clone(),
        baseline.provenance(),
        definition,
        bars,
    )
    .expect("weekly snapshot validates");
    let mut chart = AerisChartView::with_replay(&replay);
    chart
        .engine
        .recompute_layout_with_measure(true, |_, _| 48.0, |_, _| 48.0);
    chart.engine.fit_content();
    chart
        .engine
        .recompute_layout_with_measure(true, |_, _| 48.0, |_, _| 48.0);
    let time = week_starts[2]
        .to_f64()
        .expect("weekly timestamp is representable");
    let x = chart
        .engine
        .time_to_coordinate(time)
        .expect("weekly timestamp is visible");
    chart.engine.crosshair = Some((x, 100.0));
    let measure =
        |text: &str, _bold: bool| f64::from(u32::try_from(text.len()).unwrap_or(u32::MAX)) * 7.0;

    let label = chart
        .engine
        .build_axis_frame(80.0, measure, measure)
        .labels
        .into_iter()
        .find(|label| label.midpoint == AxisTextMidpoint::StableTime)
        .expect("weekly crosshair date label is present");

    assert!(!chart.engine.time_visible);
    assert!(!chart.engine.seconds_visible);
    assert!(
        !label.text.contains(':'),
        "weekly label shows time: {}",
        label.text
    );
    chart.set_theme(AerisTheme::light());
    assert!(!chart.engine.time_visible);
}

#[test]
fn second_bars_show_seconds_on_the_time_axis_across_theme_changes() {
    let baseline = EmbeddedReplaySource
        .load_snapshot(LoadEmbeddedReplay { bar_count: 3 })
        .expect("fixture snapshot");
    let first = 1_735_689_600_i64;
    let bars = baseline
        .bars()
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let mut bar = *item.value();
            let timestamp = first + 5 * i64::try_from(index).expect("small fixture index");
            bar.exchange_timestamp_seconds = timestamp;
            bar.exchange_timestamp_unix_nanos = timestamp.saturating_mul(1_000_000_000);
            bar
        })
        .collect();
    let mut definition = baseline.bar_definition().clone();
    definition.definition_id = "fixture:seconds:5".to_string();
    definition.interval_seconds = 5;
    definition.trades_per_bar = None;
    definition.calendar_months = None;
    let replay = ReplaySnapshot::try_new(
        baseline.instrument().clone(),
        baseline.provenance(),
        definition,
        bars,
    )
    .expect("five-second snapshot validates");

    let mut chart = AerisChartView::with_replay(&replay);
    assert!(chart.engine.time_visible);
    assert!(chart.engine.seconds_visible);

    chart.set_theme(AerisTheme::light());
    assert!(chart.engine.seconds_visible);
}

#[test]
fn indicator_separator_resize_has_bounded_native_pointer_state() {
    let mut chart = interactive_chart();
    chart
        .add_indicator(ChartIndicator::Rsi)
        .expect("RSI creates its indicator pane");
    chart
        .engine
        .recompute_layout_with_measure(true, |_, _| 48.0, |_, _| 48.0);
    assert_eq!(chart.engine.panes.len(), 2);
    let separator_y = chart.engine.panes[1].top;
    let first_stretch = chart.engine.panes[0].stretch_factor;
    let first_height = chart.engine.panes[0].height;

    hover(&mut chart, 300.0, separator_y);
    assert_eq!(cursor(&chart), ChartCursor::ResizeRow);
    assert_eq!(chart.engine.separator_hover, Some(0));

    press(&mut chart, 300.0, separator_y);
    assert!(chart.engine.crosshair.is_none());
    move_to(&mut chart, pointer(300.0, separator_y + 20.0), true);
    assert!(chart.engine.panes[0].stretch_factor > first_stretch);
    // Mouse events may arrive faster than chart frames. The latest pointer
    // position must win even before a layout pass updates pane heights.
    move_to(&mut chart, pointer(300.0, separator_y + 40.0), true);
    assert!((chart.engine.panes[0].stretch_factor - (first_height + 40.0)).abs() < 1e-6);
    chart
        .engine
        .recompute_layout_with_measure(true, |_, _| 48.0, |_, _| 48.0);
    assert!((chart.engine.panes[1].top - (separator_y + 40.0)).abs() < 1.0);

    move_to(&mut chart, pointer(300.0, separator_y + 40.0), false);
    assert_eq!(cursor(&chart), ChartCursor::ResizeRow);
}

#[test]
fn escape_cancels_every_active_gesture_and_clears_pointer_state() {
    let mut chart = interactive_chart();
    let time_y = chart.engine.pane_h + 10.0;
    press(&mut chart, 300.0, time_y);
    move_to(&mut chart, pointer(320.0, time_y), true);
    assert_eq!(cursor(&chart), ChartCursor::ResizeHorizontal);

    assert!(key(&mut chart, ChartKey::Escape));

    let spacing = chart.engine.bar_spacing();
    move_to(&mut chart, pointer(360.0, time_y), true);
    assert_eq!(
        chart.engine.bar_spacing().to_bits(),
        spacing.to_bits(),
        "the scale session ended"
    );
    assert!(chart.engine.crosshair.is_none());
}

#[test]
fn pointer_cursor_truthfully_tracks_chart_and_axis_gestures() {
    let mut chart = interactive_chart();
    hover(&mut chart, 300.0, 200.0);
    assert_eq!(cursor(&chart), ChartCursor::Crosshair);
    let time_y = chart.engine.pane_h + 1.0;
    hover(&mut chart, 300.0, time_y);
    assert_eq!(cursor(&chart), ChartCursor::ResizeHorizontal);
    let axis_x = chart.engine.pane_w + 1.0;
    hover(&mut chart, axis_x, 200.0);
    assert_eq!(cursor(&chart), ChartCursor::ResizeVertical);

    press(&mut chart, 300.0, 200.0);
    move_to(&mut chart, pointer(330.0, 200.0), true);
    assert_eq!(cursor(&chart), ChartCursor::Grabbing);
    release(&mut chart, 330.0, 200.0);
    assert_eq!(cursor(&chart), ChartCursor::Crosshair);
}

#[test]
fn chart_cursors_map_to_visible_native_gpui_cursors() {
    use aeris_charts_render_gpui::input::cursor_style;
    #[cfg(target_os = "windows")]
    {
        assert_eq!(
            cursor_style(ChartCursor::VerticalGrab),
            CursorStyle::ResizeUpDown
        );
        assert_eq!(
            cursor_style(ChartCursor::VerticalGrabbing),
            CursorStyle::ResizeUpDown
        );
    }
    #[cfg(not(target_os = "windows"))]
    {
        assert_eq!(
            cursor_style(ChartCursor::VerticalGrab),
            CursorStyle::OpenHand
        );
        assert_eq!(
            cursor_style(ChartCursor::VerticalGrabbing),
            CursorStyle::ClosedHand
        );
    }
    // GPUI names diagonal cursors geometrically; `nwse` runs up-left to down-right.
    assert_eq!(
        cursor_style(ChartCursor::ResizeNwse),
        CursorStyle::ResizeUpLeftDownRight
    );
    assert_eq!(
        cursor_style(ChartCursor::ResizeNesw),
        CursorStyle::ResizeUpRightDownLeft
    );
}

fn price_series_values(chart: &AerisChartView) -> (Vec<i64>, Vec<f64>) {
    let (times, columns) = chart
        .engine
        .data_layer()
        .series_data(0)
        .expect("price data");
    (
        times.to_vec(),
        columns
            .iter()
            .flat_map(|column| column.iter().copied())
            .collect(),
    )
}

fn asset_legend_values(chart: &AerisChartView) -> Vec<String> {
    chart
        .legend_rows()
        .into_iter()
        .find(|row| row.item == LegendItem::Asset)
        .expect("asset row")
        .values
        .into_iter()
        .map(|value| value.text)
        .collect()
}

fn footprint_chart() -> AerisChartView {
    let replay = EmbeddedReplaySource
        .load_snapshot(LoadEmbeddedReplay { bar_count: 16 })
        .expect("embedded replay validates");
    let mut chart = AerisChartView::empty();
    chart.load_replay(&replay).expect("snapshot installs");
    chart.set_chart_type(ChartType::Footprint);
    chart
}

/// Applies a tape that covers only the chart's last bar.
fn apply_last_bar_tape(chart: &mut AerisChartView) -> (OrderFlowAggregation, Vec<OrderFlowTrade>) {
    let (times, _) = price_series_values(chart);
    let spacing = times[1] - times[0];
    let last_micros = *times.last().expect("bars") * 1_000_000;
    let trades = vec![
        order_flow_trade(1, last_micros, 2.0),
        order_flow_trade(2, last_micros + 1, 3.0),
    ];
    let aggregation =
        OrderFlowAggregation::TimeMicros(u64::try_from(spacing * 1_000_000).expect("spacing"));
    chart
        .apply_order_flow_trades(
            "instrument:test",
            7,
            aggregation,
            0.25,
            &trades,
            OrderFlowTapeChange::ReplaceWindow,
        )
        .expect("tape applies");
    (aggregation, trades)
}

#[test]
fn footprint_draws_only_bars_the_trade_tape_covers() {
    let mut chart = footprint_chart();
    let price = series_entry(&chart, 0);
    assert_eq!(price.kind, aeris_charts_engine::SeriesKind::Candlestick);
    assert!(
        price.visible,
        "the price series keeps the bar grid and time axis"
    );
    let (times, values) = price_series_values(&chart);
    assert!(
        values.iter().all(|value| value.is_nan()),
        "a footprint price series is whitespace, so no candle exists to draw"
    );
    assert_eq!(asset_legend_values(&chart), ["Waiting for order flow"]);

    apply_last_bar_tape(&mut chart);
    assert_eq!(series_entry(&chart, 0).render_before_time, None);
    assert_eq!(
        chart
            .engine
            .footprint_bars(chart.footprint_series_id().expect("footprint series"))
            .expect("footprint bars")
            .len(),
        1
    );
    let price = series_entry(&chart, 0);
    assert!(
        price.last_value_visible && price.price_line_visible && price.countdown_visible,
        "the footprint draws the price chrome of its whitespace price series"
    );
    let read_out = asset_legend_values(&chart);
    assert_eq!(
        read_out.len(),
        4,
        "the legend reads the footprint bar's OHLC"
    );
    assert!(
        read_out.iter().all(|value| !value.ends_with("--")),
        "{read_out:?}"
    );

    chart.set_chart_type(ChartType::Candles);
    assert!(chart.footprint_series_id().is_none());
    let (candle_times, candle_values) = price_series_values(&chart);
    assert_eq!(candle_times, times);
    assert!(
        candle_values.iter().all(|value| value.is_finite()),
        "leaving the footprint restores the product OHLC"
    );
}

#[test]
fn footprint_legend_keeps_one_price_row_and_order_flow_rows_follow_settings() {
    let mut chart = footprint_chart();
    let (aggregation, trades) = apply_last_bar_tape(&mut chart);
    let rows = chart.legend_rows();
    let price_rows = rows
        .iter()
        .filter(|row| row.item == LegendItem::Asset)
        .collect::<Vec<_>>();
    assert_eq!(price_rows.len(), 1);
    assert!(price_rows[0].visible);
    assert!(
        !rows
            .iter()
            .any(|row| matches!(row.item, LegendItem::OrderFlow(_)))
    );
    assert!(!chart.has_indicators());

    let footprint = enable_cvd_and_delta(&mut chart, aggregation, &trades);
    let rows = chart.legend_rows();
    assert!(rows.iter().any(|row| {
        row.item == LegendItem::OrderFlow(OrderFlowStudy::CumulativeDelta) && row.title == "CVD"
    }));
    assert!(
        rows.iter()
            .any(|row| row.item == LegendItem::OrderFlow(OrderFlowStudy::Delta))
    );

    assert!(chart.set_legend_item_visible(LegendItem::Asset, false));
    assert!(!series_entry(&chart, 0).visible);
    assert!(!series_entry(&chart, footprint).visible);
    assert!(chart.set_legend_item_visible(LegendItem::Asset, true));

    assert!(chart.set_legend_item_visible(LegendItem::OrderFlow(OrderFlowStudy::Delta), false));
    assert!(chart.remove_legend_indicator(LegendItem::OrderFlow(OrderFlowStudy::Delta)));
    assert!(!chart.order_flow_settings().show_delta_histogram);
    chart
        .apply_order_flow_trades(
            "instrument:test",
            7,
            aggregation,
            0.25,
            &trades,
            OrderFlowTapeChange::ReplaceWindow,
        )
        .expect("tape rebuilds after the settings change");
    let rows = chart.legend_rows();
    assert!(
        !rows
            .iter()
            .any(|row| row.item == LegendItem::OrderFlow(OrderFlowStudy::Delta))
    );

    // Clearing indicators turns order-flow studies off through settings and never
    // deletes the footprint itself.
    assert!(chart.clear_indicators());
    assert!(!chart.order_flow_settings().show_cumulative_delta);
    chart
        .apply_order_flow_trades(
            "instrument:test",
            7,
            aggregation,
            0.25,
            &trades,
            OrderFlowTapeChange::ReplaceWindow,
        )
        .expect("tape rebuilds after clearing indicators");
    assert!(chart.footprint_series_id().is_some());
    assert!(!chart.has_indicators());
}

#[test]
fn fresh_market_opens_on_latest_bars_keeping_warm_up_history_off_screen() {
    let fitted_chart = |bar_count: usize| {
        let replay = EmbeddedReplaySource
            .load_snapshot(LoadEmbeddedReplay { bar_count })
            .expect("embedded replay");
        let mut chart = AerisChartView::with_replay(&replay);
        chart
            .engine
            .recompute_layout_with_measure(true, |_, _| 48.0, |_, _| 48.0);
        chart.engine.fit_content();
        chart
    };

    let mut chart = fitted_chart(1_600);
    let (_, fitted_right) = chart.engine.visible_logical_range().expect("fitted range");
    assert!(chart.narrow_to_initial_window());
    let (left, right) = chart
        .engine
        .visible_logical_range()
        .expect("narrowed range");
    assert!(
        (right - fitted_right).abs() <= 1.0,
        "the latest bar stays in view"
    );
    assert!(right - left <= INITIAL_VISIBLE_BARS + 1.0);
    assert!(left >= 900.0, "warm-up history stays left of the viewport");
    assert!(!chart.narrow_to_initial_window());

    let mut short = fitted_chart(400);
    assert!(!short.narrow_to_initial_window());
}

#[test]
fn study_line_width_applies_to_current_and_later_outputs_and_clears_on_removal() {
    let mut chart = AerisChartView::empty();
    let timestamps = [60_i64 * 1_000_000_000, 120_i64 * 1_000_000_000];
    let values = [Some(10.0), Some(11.0)];
    let descriptor = ChartStudyOutputDescriptor {
        title: "Ribbon",
        legend_label: None,
        plot: ChartStudyPlotKind::Line,
        pane: ChartStudyPaneTarget::Price,
        scale: ChartStudyScaleTarget::Primary,
        settings_available: true,
        threshold_region: None,
        point_style: ChartStudyPointStyle::Uniform,
        input_requirements: ChartStudyInputRequirements::BARS,
    };
    let width_of = |chart: &AerisChartView, output_index: usize| {
        series_entry(chart, study_output(chart, 9, output_index).series_id).line_width
    };

    assert_eq!(
        chart.install_study_output(9, 0, descriptor, 1, &timestamps, &values),
        Ok(true)
    );
    assert_eq!(chart.study_line_width(9), DEFAULT_STUDY_LINE_WIDTH);
    assert!(chart.set_study_line_width(9, 4));
    assert!(!chart.set_study_line_width(9, 4));
    assert_eq!(width_of(&chart, 0), Some(4.0));

    assert_eq!(
        chart.install_study_output(9, 1, descriptor, 1, &timestamps, &values),
        Ok(true)
    );
    assert_eq!(width_of(&chart, 1), Some(4.0));

    assert!(chart.set_study_line_width(9, 1));
    assert!(
        chart.set_study_line_width(9, 9),
        "out-of-range widths clamp to the maximum"
    );
    assert_eq!(chart.study_line_width(9), MAXIMUM_STUDY_LINE_WIDTH);

    assert!(chart.remove_study_outputs(&[9]));
    assert_eq!(chart.study_line_width(9), DEFAULT_STUDY_LINE_WIDTH);
}

#[test]
fn appearance_reset_keeps_host_study_line_widths() {
    let mut chart = AerisChartView::empty();
    let timestamps = [60_i64 * 1_000_000_000, 120_i64 * 1_000_000_000];
    let values = [Some(10.0), Some(11.0)];
    let descriptor = ChartStudyOutputDescriptor {
        title: "Ribbon",
        legend_label: None,
        plot: ChartStudyPlotKind::Line,
        pane: ChartStudyPaneTarget::Price,
        scale: ChartStudyScaleTarget::Primary,
        settings_available: true,
        threshold_region: None,
        point_style: ChartStudyPointStyle::Uniform,
        input_requirements: ChartStudyInputRequirements::BARS,
    };
    chart.set_study_line_width(9, 1);
    assert_eq!(
        chart.install_study_output(9, 0, descriptor, 1, &timestamps, &values),
        Ok(true)
    );
    let series_id = study_output(&chart, 9, 0).series_id;
    assert_eq!(series_entry(&chart, series_id).line_width, Some(1.0));

    chart.reset_appearance_settings();

    assert_eq!(
        series_entry(&chart, series_id).line_width,
        Some(1.0),
        "resetting chart styling must not revert a study to the engine's default stroke"
    );
}

#[test]
fn study_output_colors_apply_to_later_outputs_and_return_to_the_engine_default() {
    let mut chart = AerisChartView::empty();
    let timestamps = [60_i64 * 1_000_000_000, 120_i64 * 1_000_000_000];
    let values = [Some(10.0), Some(11.0)];
    let descriptor = ChartStudyOutputDescriptor {
        title: "Bollinger Bands",
        legend_label: None,
        plot: ChartStudyPlotKind::Line,
        pane: ChartStudyPaneTarget::Price,
        scale: ChartStudyScaleTarget::Primary,
        settings_available: true,
        threshold_region: None,
        point_style: ChartStudyPointStyle::Uniform,
        input_requirements: ChartStudyInputRequirements::BARS,
    };
    chart.set_study_line_width(9, 1);
    chart.set_study_output_colors(9, &[None, Some("#ff00ff".to_string())]);
    for output_index in 0..2 {
        assert_eq!(
            chart.install_study_output(9, output_index, descriptor, 1, &timestamps, &values),
            Ok(true)
        );
    }
    let default_first = chart
        .study_output_default_color(9, 0)
        .expect("engine default color");
    assert_eq!(chart.study_output_color(9, 0), Some(default_first.clone()));
    assert_eq!(chart.study_output_color(9, 1).as_deref(), Some("#ff00ff"));
    let second = study_output(&chart, 9, 1).series_id;
    assert_eq!(series_entry(&chart, second).line_width, Some(1.0));

    chart.reset_appearance_settings();
    assert_eq!(
        chart.study_output_color(9, 1).as_deref(),
        Some("#ff00ff"),
        "resetting chart styling keeps a study's chosen colors"
    );

    assert!(chart.set_study_output_colors(9, &[Some("#123456".to_string()), None]));
    assert_eq!(chart.study_output_color(9, 0).as_deref(), Some("#123456"));
    assert_eq!(
        chart.study_output_color(9, 1),
        chart.study_output_default_color(9, 1),
        "clearing a color restores the engine default"
    );
    chart.set_study_output_colors(9, &[Some("not a color".to_string())]);
    assert_eq!(
        chart.study_output_color(9, 0),
        Some(default_first),
        "an unparsable color keeps the default"
    );
}

#[test]
fn bars_report_their_span_in_the_largest_whole_drawing_interval_unit() {
    let interval = |trades, months, seconds| {
        bar_drawing_interval(trades, months, seconds)
            .map(|interval| (interval.unit, interval.value))
    };
    assert_eq!(
        interval(Some(500), None, 0),
        Some((DrawingIntervalUnit::Ticks, 500.0))
    );
    assert_eq!(
        interval(None, Some(3), 0),
        Some((DrawingIntervalUnit::Months, 3.0))
    );
    assert_eq!(
        interval(None, None, 1_209_600),
        Some((DrawingIntervalUnit::Weeks, 2.0))
    );
    assert_eq!(
        interval(None, None, 86_400),
        Some((DrawingIntervalUnit::Days, 1.0))
    );
    assert_eq!(
        interval(None, None, 14_400),
        Some((DrawingIntervalUnit::Hours, 4.0))
    );
    assert_eq!(
        interval(None, None, 300),
        Some((DrawingIntervalUnit::Minutes, 5.0))
    );
    assert_eq!(
        interval(None, None, 90),
        Some((DrawingIntervalUnit::Seconds, 90.0))
    );
    assert_eq!(
        interval(Some(0), Some(0), 60),
        Some((DrawingIntervalUnit::Minutes, 1.0)),
        "an empty tick or month count falls back to the bar's seconds"
    );
    assert_eq!(interval(None, None, 0), None);
}

#[test]
fn a_platform_preset_paints_its_palette_and_keeps_theme_provenance() {
    let normal = AerisTheme::resolve(ThemePreset::Normal, ThemeMode::Dark);
    let mut chart = AerisChartView::empty_with_theme(AerisTheme::dark());
    let aeris = chart.appearance_settings();
    let mut custom = aeris.clone();
    custom.grid_color = custom_color("#334155");
    assert!(chart.set_appearance_settings(&custom));

    chart.set_theme(normal);
    let palette = PresetPalette::for_platform(&normal);
    let options = chart.engine.options.get();
    assert_eq!(
        options.layout.background.color,
        palette.defaults().background
    );
    assert_eq!(options.layout.text_color, palette.defaults().text);
    assert_eq!(options.grid.vert_lines.color, "#334155");
    assert_eq!(
        options.right_price_scale.border_color,
        palette.defaults().axis_border
    );
    assert_eq!(
        series_entry(&chart, 0).up_color.as_deref(),
        Some(palette.defaults().bullish.as_str())
    );
    assert_eq!(chart.theme_defaults(), palette.defaults().clone());
    assert_eq!(
        chart.appearance_settings(),
        custom,
        "readback and persistence keep theme-following colors semantic"
    );

    // A series edit under the preset keeps the canvas intent and its provenance.
    let mut thinner = custom.clone();
    thinner.line_width = 1;
    assert!(chart.set_series_appearance_settings(&thinner));
    assert_eq!(chart.appearance_settings(), thinner);

    // Back on Aeris, the chart paints the Aeris palette and keeps the same intent.
    chart.set_theme(AerisTheme::dark());
    let aeris_palette = PresetPalette::for_platform(&AerisTheme::dark());
    let options = chart.engine.options.get();
    assert_eq!(
        options.layout.background.color,
        aeris_palette.defaults().background
    );
    assert_eq!(options.layout.text_color, aeris_palette.defaults().text);
    assert_eq!(options.grid.vert_lines.color, "#334155");
    assert_eq!(
        series_entry(&chart, 0).up_color.as_deref(),
        Some(aeris_palette.defaults().bullish.as_str())
    );
    assert_eq!(chart.appearance_settings(), thinner);
    assert_eq!(chart.theme_defaults(), aeris_palette.defaults().clone());
}

#[test]
fn axis_colors_survive_theme_switches_and_canvas_edits_until_reset() {
    let mut chart = AerisChartView::empty_with_theme(AerisTheme::light());
    let defaults = chart.theme_defaults();
    assert_eq!(
        chart.engine.options.get().time_scale.border_color,
        defaults.axis_border
    );
    assert!(!chart.engine.options.get().time_scale.border_visible);
    assert!(!chart.engine.options.get().right_price_scale.border_visible);
    let axis = ChartAxisAppearance {
        border_color: custom_color("#112233"),
        text_color: custom_color("#445566"),
        border_visible: true,
    };
    let revision = chart.user_state_revision();
    assert!(chart.set_axis_appearance(&axis));
    assert!(!chart.set_axis_appearance(&axis));
    assert_eq!(chart.user_state_revision(), revision + 1);

    let assert_axis_painted = |chart: &AerisChartView| {
        let options = chart.engine.options.get();
        assert_eq!(options.left_price_scale.border_color, "#112233");
        assert_eq!(options.right_price_scale.border_color, "#112233");
        assert_eq!(options.time_scale.border_color, "#112233");
        assert!(options.left_price_scale.border_visible);
        assert!(options.right_price_scale.border_visible);
        assert!(options.time_scale.border_visible);
        assert_eq!(
            chart.engine.panes[0]
                .price_scale
                .options()
                .text_color
                .as_deref(),
            Some("#445566")
        );
    };
    assert_axis_painted(&chart);
    chart.set_theme(AerisTheme::dark());
    assert_axis_painted(&chart);
    let mut canvas = chart.appearance_settings();
    canvas.text_color = custom_color("#ABCDEF");
    assert!(chart.set_canvas_appearance_settings(&canvas));
    assert_axis_painted(&chart);
    chart.set_theme(AerisTheme::resolve(ThemePreset::Normal, ThemeMode::Light));
    assert_axis_painted(&chart);
    assert_eq!(chart.axis_appearance(), axis);

    chart.reset_appearance_settings();
    assert_eq!(chart.axis_appearance(), ChartAxisAppearance::default());
    let defaults = chart.theme_defaults();
    let options = chart.engine.options.get();
    assert_eq!(
        options.layout.font_family,
        aeris_design_system::platform_numeric_font_stack()
    );
    assert_eq!(
        options.layout.font_weight,
        aeris_design_system::platform_typography()
            .weight(aeris_design_system::TypographyRole::Normal)
    );
    assert_eq!(
        options.watermark.font_family,
        aeris_design_system::platform_font_stack()
    );
    assert_eq!(options.time_scale.border_color, defaults.axis_border);
    assert!(!options.time_scale.border_visible);
    assert!(!options.right_price_scale.border_visible);
    assert_eq!(
        chart.engine.panes[0]
            .price_scale
            .options()
            .text_color
            .as_deref(),
        Some(defaults.text.as_str())
    );
}

/// Records every host event the chart emits, in order, while the subscription lives.
fn record_host_events(
    chart: &Entity<AerisChartView>,
    cx: &mut gpui::TestAppContext,
) -> (
    std::rc::Rc<std::cell::RefCell<Vec<ChartHostEvent>>>,
    gpui::Subscription,
) {
    let events = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let recorder = std::rc::Rc::clone(&events);
    let subscription = cx.update(|cx| {
        cx.subscribe(chart, move |_, event: &ChartHostEvent, _| {
            recorder.borrow_mut().push(event.clone());
        })
    });
    (events, subscription)
}

#[gpui::test]
fn context_menu_input_emits_exactly_one_host_event(cx: &mut gpui::TestAppContext) {
    let chart = cx.new(|_| interactive_chart());
    let (events, _subscription) = record_host_events(&chart, cx);
    chart.update(cx, |chart, chart_cx| {
        let (x, y) = visible_series_point(chart, 0);
        chart.engine.input_context_menu(x, y);
        chart.after_input(chart_cx);
    });
    cx.run_until_parked();

    let events = events.borrow();
    assert_eq!(events.len(), 1, "one right-click emits one host event");
    assert!(matches!(
        &events[0],
        ChartHostEvent::ContextMenu(request) if request.kind == ChartContextKind::Pane
    ));
}

/// Pane coordinates of the bar `back` places before the newest price bar.
fn bar_before_newest(chart: &AerisChartView, back: usize) -> (f64, f64) {
    let points = chart.engine.series_data(0);
    let point = &points[points.len() - 1 - back];
    let x = chart
        .engine
        .time_to_coordinate(point.time.to_f64().expect("bar time"))
        .expect("the bar is on the time scale");
    (x, chart.engine.pane_h / 2.0)
}

fn replay_change_count(events: &[ChartHostEvent]) -> usize {
    events
        .iter()
        .filter(|event| matches!(event, ChartHostEvent::ReplayChanged))
        .count()
}

#[gpui::test]
fn bar_replay_trims_at_the_clicked_bar_then_steps_and_exits(cx: &mut gpui::TestAppContext) {
    use aeris_charts_engine::ReplayPhase;

    let chart = cx.new(|_| interactive_chart());
    let (events, _subscription) = record_host_events(&chart, cx);
    chart.update(cx, |chart, chart_cx| {
        assert!(!chart.bar_replay_on());
        chart
            .apply_bar_replay(ChartReplayCommand::SelectStart, chart_cx)
            .expect("a chart with bars starts replay selection");
        assert_eq!(chart.bar_replay_state().phase, ReplayPhase::Selecting);
        assert!(chart.bar_replay_on());
        assert_eq!(chart.bar_replay_clock_label(), None);

        let (x, y) = bar_before_newest(chart, 10);
        hover(chart, x, y);
        assert_eq!(cursor(chart), ChartCursor::Trim);
        assert_eq!(chart.cursor_style(), CursorStyle::IBeam);
        click(chart, x, y);
        let trimmed = chart.bar_replay_state();
        assert_eq!(trimmed.phase, ReplayPhase::Paused);
        assert!(trimmed.can_step_forward && trimmed.can_step_back);
        let start = trimmed
            .clock_micros
            .expect("the trim sets the replay clock");
        assert!(chart.bar_replay_clock_label().is_some());

        chart
            .apply_bar_replay(ChartReplayCommand::StepForward, chart_cx)
            .expect("replay steps forward");
        let forward = chart.bar_replay_state().clock_micros.expect("clock");
        assert!(forward > start, "a step forward reveals the next bar");
        chart
            .apply_bar_replay(ChartReplayCommand::StepBack, chart_cx)
            .expect("replay steps back");
        assert_eq!(chart.bar_replay_state().clock_micros, Some(start));

        chart
            .apply_bar_replay(ChartReplayCommand::Exit, chart_cx)
            .expect("replay exits");
        let exited = chart.bar_replay_state();
        assert_eq!(exited.phase, ReplayPhase::Off);
        assert_eq!(exited.clock_micros, None, "exit shows all data again");
    });
    cx.run_until_parked();

    assert!(
        replay_change_count(&events.borrow()) >= 4,
        "every toolbar command reports its replay change to the host"
    );
}

#[gpui::test]
fn bar_replay_rejects_commands_that_need_a_start_bar(cx: &mut gpui::TestAppContext) {
    let chart = cx.new(|_| interactive_chart());
    chart.update(cx, |chart, chart_cx| {
        assert!(
            chart
                .apply_bar_replay(ChartReplayCommand::TogglePlay, chart_cx)
                .is_err()
        );
        assert!(
            chart
                .apply_bar_replay(ChartReplayCommand::SetSpeed(0.0), chart_cx)
                .is_err()
        );
        assert!(!chart.bar_replay_on());
    });
}

#[gpui::test]
fn bar_replay_playback_steps_reach_the_host_from_the_frame_tick(cx: &mut gpui::TestAppContext) {
    use aeris_charts_engine::ReplayPhase;

    let chart = cx.new(|_| interactive_chart());
    let (events, _subscription) = record_host_events(&chart, cx);
    let start = chart.update(cx, |chart, chart_cx| {
        chart
            .apply_bar_replay(ChartReplayCommand::SelectStart, chart_cx)
            .expect("replay selection");
        let (x, y) = bar_before_newest(chart, 10);
        click(chart, x, y);
        chart
            .apply_bar_replay(ChartReplayCommand::SetSpeed(2.0), chart_cx)
            .expect("speed in range");
        chart
            .apply_bar_replay(ChartReplayCommand::TogglePlay, chart_cx)
            .expect("replay plays from its start bar");
        assert_eq!(chart.bar_replay_state().phase, ReplayPhase::Playing);
        assert!(
            chart.input.wake_delay(&chart.engine).is_some(),
            "playback asks the host for a wake"
        );
        chart.bar_replay_state().clock_micros.expect("clock")
    });
    cx.run_until_parked();
    let before = replay_change_count(&events.borrow());

    chart.update(cx, |chart, chart_cx| {
        // The first tick anchors the cadence; one interval later the frame tick steps.
        chart.engine.input_tick(1_000.0);
        chart.engine.input_tick(1_600.0);
        chart.emit_input_events(chart_cx);
        let playing = chart.bar_replay_state();
        assert!(playing.clock_micros.expect("clock") > start);
        assert_eq!(playing.phase, ReplayPhase::Playing);
    });
    cx.run_until_parked();

    assert_eq!(
        replay_change_count(&events.borrow()),
        before + 1,
        "a playback step raised in the frame tick reaches the host"
    );
}

#[test]
fn study_point_colors_markers_and_bar_colors_project_to_engine() {
    let mut chart = AerisChartView::new();
    let timestamps = [
        60_i64 * 1_000_000_000,
        120_i64 * 1_000_000_000,
        180_i64 * 1_000_000_000,
    ];
    let values = [Some(10.0), Some(20.0), Some(30.0)];
    let descriptor = ChartStudyOutputDescriptor {
        title: "Signal Dots",
        legend_label: None,
        plot: ChartStudyPlotKind::Line,
        pane: ChartStudyPaneTarget::Price,
        scale: ChartStudyScaleTarget::Primary,
        settings_available: true,
        threshold_region: None,
        point_style: ChartStudyPointStyle::Uniform,
        input_requirements: ChartStudyInputRequirements::BARS,
    };

    assert!(!chart.set_study_output_point_colors(77, 0, Some(vec![0xFF00_00FF])));
    assert!(!chart.set_study_output_point_markers(77, 0, true));

    assert_eq!(
        chart.install_study_output(77, 0, descriptor, 1, &timestamps, &values),
        Ok(true)
    );
    assert!(chart.set_study_output_point_markers(77, 0, true));
    assert!(!chart.set_study_output_point_markers(77, 0, true));
    assert_eq!(
        chart
            .engine
            .external_study_output_style(77, 0)
            .map(|style| style.point_markers),
        Some(true)
    );

    assert!(chart.set_study_output_point_colors(77, 0, Some(vec![0, 0x22C5_5EFF, 0xEF44_44FF])));
    assert!(chart.set_study_output_point_colors(77, 0, None));

    let first_bar_ns = chart.engine.series_data(0)[0]
        .time
        .saturating_mul(1_000_000_000);
    assert!(chart.set_study_bar_colors(&[(first_bar_ns, 0x22C5_5EFF)]));
    assert!(chart.set_study_bar_colors(&[]));
}

#[test]
#[allow(clippy::too_many_lines)]
fn separate_pane_and_overlay_external_studies_emit_name_chips_and_toggle_from_subpane() {
    let mut chart = interactive_chart();
    let times_ns: Vec<i64> = chart
        .engine
        .series_data(0)
        .iter()
        .map(|point| point.time.saturating_mul(1_000_000_000))
        .collect();
    let overlay_vals: Vec<Option<f64>> = chart
        .engine
        .series_data(0)
        .iter()
        .map(|point| Some(point.close))
        .collect();
    let osc_vals: Vec<Option<f64>> = (0..times_ns.len())
        .map(|i| Some(30.0 + f64::from(u32::try_from(i % 40).unwrap_or(0))))
        .collect();

    assert_eq!(
        chart.install_study_output(
            101,
            0,
            ChartStudyOutputDescriptor {
                title: "My Overlay",
                legend_label: None,
                plot: ChartStudyPlotKind::Line,
                pane: ChartStudyPaneTarget::Price,
                scale: ChartStudyScaleTarget::Primary,
                settings_available: true,
                threshold_region: None,
                point_style: ChartStudyPointStyle::Uniform,
                input_requirements: ChartStudyInputRequirements::BARS,
            },
            1,
            &times_ns,
            &overlay_vals,
        ),
        Ok(true)
    );
    assert_eq!(
        chart.install_study_output(
            102,
            0,
            ChartStudyOutputDescriptor {
                title: "My Oscillator",
                legend_label: None,
                plot: ChartStudyPlotKind::Line,
                pane: ChartStudyPaneTarget::Dedicated { group: 0 },
                scale: ChartStudyScaleTarget::Primary,
                settings_available: true,
                threshold_region: None,
                point_style: ChartStudyPointStyle::Uniform,
                input_requirements: ChartStudyInputRequirements::BARS,
            },
            1,
            &times_ns,
            &osc_vals,
        ),
        Ok(true)
    );

    let overlay_series = study_output(&chart, 101, 0).series_id;
    let osc_series = study_output(&chart, 102, 0).series_id;
    let osc_pane = series_entry(&chart, osc_series).pane_index;
    assert_ne!(osc_pane, 0);

    #[allow(clippy::cast_precision_loss)] // label text lengths are tiny and exact in f64.
    let axis_texts = |chart: &mut AerisChartView| -> Vec<String> {
        let axis = chart.engine.build_axis_frame(
            120.0,
            |text, _| text.len() as f64 * 7.0,
            |text, _| text.len() as f64 * 6.0,
        );
        axis.labels
            .into_iter()
            .filter(|label| label.background.is_some())
            .map(|label| label.text)
            .collect()
    };

    let initial = axis_texts(&mut chart);
    assert!(
        initial.iter().any(|text| text == "My Overlay"),
        "overlay study name chip missing: {initial:?}"
    );
    assert!(
        initial.iter().any(|text| text == "My Oscillator"),
        "separate-pane study name chip missing: {initial:?}"
    );

    // Toggling from the separate pane turns off both overlay and separate-pane name chips.
    assert!(chart.apply_price_axis_menu_action(
        osc_pane,
        false,
        PriceAxisMenuAction::ToggleIndicatorNameLabels
    ));
    assert!(!chart.indicator_name_labels_visible());
    assert!(!series_entry(&chart, overlay_series).title_visible);
    assert!(!series_entry(&chart, osc_series).title_visible);
    let hidden = axis_texts(&mut chart);
    assert!(!hidden.iter().any(|text| text == "My Overlay"));
    assert!(!hidden.iter().any(|text| text == "My Oscillator"));

    // Even when the separate-pane study is hidden, its price-axis menu still reports the true
    // indicator chrome state and lets the user re-enable name chips.
    assert!(chart.set_study_visible(102, false));
    let state = chart
        .price_axis_menu_state(osc_pane, false)
        .expect("sub-pane menu state remains readable while its series is hidden");
    assert!(!state.enabled(PriceAxisMenuState::INDICATOR_NAMES));
    assert!(chart.apply_price_axis_menu_action(
        osc_pane,
        false,
        PriceAxisMenuAction::ToggleIndicatorNameLabels
    ));
    assert!(chart.indicator_name_labels_visible());
    assert!(chart.set_study_visible(102, true));
    let restored = axis_texts(&mut chart);
    assert!(restored.iter().any(|text| text == "My Overlay"));
    assert!(restored.iter().any(|text| text == "My Oscillator"));
}

#[test]
fn chart_type_switches_reuse_installed_order_flow_window_and_ohlc_bars() {
    let mut chart = AerisChartView::new();
    let (initial_times, initial_values) = price_series_values(&chart);
    assert!(!chart.needs_order_flow_tape_window());

    // Switching across non-footprint types preserves primary OHLC data without needing a tape reset.
    for next in [
        ChartType::HollowCandles,
        ChartType::Bars,
        ChartType::Line,
        ChartType::Area,
        ChartType::Baseline,
        ChartType::HeikinAshi,
        ChartType::Candles,
    ] {
        chart.set_chart_type(next);
        assert!(!chart.needs_order_flow_tape_window());
        let (times, values) = price_series_values(&chart);
        assert_eq!(times, initial_times);
        assert_eq!(values, initial_values);
    }

    // Enabling Footprint before any tape window is installed requests one covering window.
    chart.set_chart_type(ChartType::Footprint);
    assert!(chart.needs_order_flow_tape_window());

    apply_last_bar_tape(&mut chart);
    assert!(!chart.needs_order_flow_tape_window());

    // Subsequent chart-type and in-place order-flow changes keep the installed stream and never
    // demand a full tape-window replay.
    chart.set_chart_type(ChartType::Candles);
    assert!(!chart.needs_order_flow_tape_window());
    chart.set_chart_type(ChartType::Line);
    assert!(!chart.needs_order_flow_tape_window());
    chart.set_chart_type(ChartType::Footprint);
    assert!(!chart.needs_order_flow_tape_window());
    assert!(chart.has_footprint_bars());

    let mut settings = chart.order_flow_settings();
    settings.show_cumulative_delta = true;
    settings.ticks_per_row = 4;
    assert!(
        chart
            .set_order_flow_settings(settings)
            .expect("valid settings")
    );
    assert!(!chart.needs_order_flow_tape_window());

    // Clearing order-flow trades tears down the stream so a covering window is requested again.
    chart.clear_order_flow_trades();
    assert!(chart.needs_order_flow_tape_window());
}

#[test]
fn viewport_geometry_and_theme_palette_track_zoom_log_scale_and_theme_switches() {
    let mut chart = AerisChartView::new();
    let (_, initial_prices) = price_series_values(&chart);
    let min_p = initial_prices.iter().copied().fold(f64::INFINITY, f64::min);
    let max_p = initial_prices
        .iter()
        .copied()
        .fold(f64::NEG_INFINITY, f64::max);
    let span = (max_p - min_p).max(1.0);
    chart.engine.fit_content();
    chart
        .engine
        .recompute_layout_with_measure(true, |_, _| 48.0, |_, _| 48.0);
    chart.engine.set_price_scale_visible_range_for(
        0,
        PriceScaleTarget::Right,
        min_p - span * 0.1,
        max_p + span * 0.1,
    );
    chart
        .engine
        .recompute_layout_with_measure(false, |_, _| 48.0, |_, _| 48.0);

    let dark_pal = chart.theme_palette();
    assert!(dark_pal.is_dark);
    assert_ne!(dark_pal.bg_rgba, dark_pal.fg_rgba);
    assert_ne!(dark_pal.bull_rgba, dark_pal.bear_rgba);

    let lin_geom = chart.viewport_geometry().expect("linear geometry");
    assert!(lin_geom.pane_width_px > 0.0);
    assert!(lin_geom.pane_height_px > 0.0);
    assert!(!lin_geom.is_log_scale);
    assert!(lin_geom.price_max > lin_geom.price_min);
    assert!(lin_geom.bar_spacing_px > 0.0);
    let sid = chart
        .primary_series_id_on_scale(0, PriceScaleTarget::Right)
        .unwrap_or(0);
    let mid_price = lin_geom.price_min.midpoint(lin_geom.price_max);
    let engine_y = chart
        .engine
        .series_price_to_coordinate(sid, mid_price)
        .expect("engine y");
    let guest_span = lin_geom.pane_height_px - 1.0;
    let formula_y =
        ((lin_geom.price_max - mid_price) / (lin_geom.price_max - lin_geom.price_min)) * guest_span;
    assert!(
        (engine_y - formula_y).abs() < 1e-6,
        "linear price_to_y must match engine coordinate: engine={engine_y} formula={formula_y}"
    );

    // Switch to Logarithmic price scale and check exact geometry projection.
    chart.engine.set_price_scale_mode_for(
        0,
        PriceScaleTarget::Right,
        aeris_charts_engine::PriceScaleMode::Logarithmic,
    );
    chart
        .engine
        .recompute_layout_with_measure(false, |_, _| 48.0, |_, _| 48.0);
    let log_geom = chart.viewport_geometry().expect("log geometry");
    assert!(log_geom.is_log_scale);
    let to_log = |p: f64| (p.abs() + 0.0001).log10() + 4.0;
    let mid_log_price = log_geom.price_min.midpoint(log_geom.price_max);
    let engine_log_y = chart
        .engine
        .series_price_to_coordinate(sid, mid_log_price)
        .expect("engine log y");
    let formula_log_y = ((to_log(log_geom.price_max) - to_log(mid_log_price))
        / (to_log(log_geom.price_max) - to_log(log_geom.price_min)))
        * (log_geom.pane_height_px - 1.0);
    assert!(
        (engine_log_y - formula_log_y).abs() < 1e-6,
        "log price_to_y must match engine coordinate: engine={engine_log_y} formula={formula_log_y}"
    );

    // Switch theme to Light and verify theme_palette flips is_dark and updates bg/fg.
    chart.set_theme(AerisTheme::light());
    let light_pal = chart.theme_palette();
    assert!(!light_pal.is_dark);
    assert_ne!(light_pal.bg_rgba, dark_pal.bg_rgba);

    // Verify x_bar0_px + bar_spacing_px matches engine.time_scale coordinates.
    assert!(light_pal.bg_rgba != 0);
    let geom = chart.viewport_geometry().expect("geometry");
    assert!(geom.bar_spacing_px > 0.0);
    for idx in [0_i32, 5, 10] {
        let engine_x = chart.engine.time_scale.index_to_coordinate(i64::from(idx));
        let formula_x = geom.x_bar0_px + f64::from(idx) * geom.bar_spacing_px;
        assert!(
            (engine_x - formula_x).abs() < 1e-6,
            "bar {idx}: engine={engine_x} formula={formula_x}"
        );
    }
}
