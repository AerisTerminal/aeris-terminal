//! Native GPUI Strategy Tester panel: KPI cards, Aeris Charts equity & drawdown curves, and trade ledger.

use super::native_ui::theme::platform_border_width;
use super::*;
use aeris_chart_integration::{ChartColor, GeneralCurveChart, GeneralCurveSpec, chart_color_hex};
use aeris_design_system::ThemeColor;
use aeris_study_sdk::strategy::{StrategyDirection, StrategyReport};

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn theme_color_hex(c: ThemeColor) -> String {
    let rgba: gpui::Rgba = gpui_color(c).into();
    let to_u8 = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    chart_color_hex(ChartColor::rgba(
        to_u8(rgba.r),
        to_u8(rgba.g),
        to_u8(rgba.b),
        to_u8(rgba.a),
    ))
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum StrategyTesterSubtab {
    #[default]
    Overview,
    Trades,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct StrategyReportKey {
    pub(super) total_trades: usize,
    pub(super) equity_len: usize,
    pub(super) net_profit_bits: u64,
    pub(super) max_dd_bits: u64,
}

impl StrategyReportKey {
    pub(super) fn of(report: &StrategyReport) -> Self {
        Self {
            total_trades: report.total_trades,
            equity_len: report.equity_curve.len(),
            net_profit_bits: report.net_profit.to_bits(),
            max_dd_bits: report.max_drawdown.to_bits(),
        }
    }
}

pub(super) fn empty_curve_chart(
    title: &str,
    color: ThemeColor,
    theme: &AerisTheme,
    cx: &mut Context<TerminalApp>,
) -> Entity<GeneralCurveChart> {
    let spec = GeneralCurveSpec {
        series_title: title.to_string(),
        categories: vec!["0".to_string()],
        values: vec![0.0],
        color_hex: theme_color_hex(color),
        y_domain: None,
        baseline: None,
    };
    let theme = *theme;
    cx.new(|_| GeneralCurveChart::new(&spec, theme))
}

/// Downsamples a curve to at most `max_points` while keeping bucket min/max extremes intact.
fn downsample_curve(values: &[f64], max_points: usize) -> (Vec<String>, Vec<f64>) {
    if values.is_empty() {
        return (vec!["0".to_string()], vec![0.0]);
    }
    if values.len() <= max_points {
        let cats = (0..values.len()).map(|i| i.to_string()).collect();
        return (cats, values.to_vec());
    }
    let bucket_count = (max_points / 2).max(1);
    let mut cats = Vec::with_capacity(max_points + 2);
    let mut out = Vec::with_capacity(max_points + 2);
    for b in 0..bucket_count {
        let start = b.saturating_mul(values.len()) / bucket_count;
        let end = ((b + 1).saturating_mul(values.len()) / bucket_count)
            .max(start + 1)
            .min(values.len());
        let mut min_idx = start;
        let mut max_idx = start;
        for (idx, &v) in values[start..end].iter().enumerate() {
            let abs_idx = start + idx;
            if v < values[min_idx] {
                min_idx = abs_idx;
            }
            if v > values[max_idx] {
                max_idx = abs_idx;
            }
        }
        match min_idx.cmp(&max_idx) {
            std::cmp::Ordering::Equal => {
                cats.push(min_idx.to_string());
                out.push(values[min_idx]);
            }
            std::cmp::Ordering::Less => {
                cats.push(min_idx.to_string());
                out.push(values[min_idx]);
                cats.push(max_idx.to_string());
                out.push(values[max_idx]);
            }
            std::cmp::Ordering::Greater => {
                cats.push(max_idx.to_string());
                out.push(values[max_idx]);
                cats.push(min_idx.to_string());
                out.push(values[min_idx]);
            }
        }
    }
    (cats, out)
}

pub(super) fn build_equity_and_drawdown_specs(
    report: &StrategyReport,
    theme: &AerisTheme,
) -> (GeneralCurveSpec, GeneralCurveSpec) {
    let curve = if report.equity_curve.is_empty() {
        vec![report.initial_capital]
    } else {
        report.equity_curve.clone()
    };

    let (eq_cats, eq_vals) = downsample_curve(&curve, 260);
    let mut eq_min = f64::INFINITY;
    let mut eq_max = f64::NEG_INFINITY;
    for &v in &eq_vals {
        if v.is_finite() {
            eq_min = eq_min.min(v);
            eq_max = eq_max.max(v);
        }
    }
    let eq_domain = if eq_min.is_finite() && eq_max.is_finite() {
        if (eq_max - eq_min).abs() < 1e-6 {
            Some([eq_min - 1.0, eq_max + 1.0])
        } else {
            Some([eq_min, eq_max])
        }
    } else {
        None
    };
    let eq_color = if report.net_profit >= 0.0 {
        theme_color_hex(theme.colors.positive)
    } else {
        theme_color_hex(theme.colors.danger)
    };
    let equity_spec = GeneralCurveSpec {
        series_title: "Equity".to_string(),
        categories: eq_cats,
        values: eq_vals,
        color_hex: eq_color,
        y_domain: eq_domain,
        baseline: eq_domain.map(|d| d[0]),
    };

    // Drawdown % curve (negative percentages below 0)
    let mut peak = curve[0].max(1e-9);
    let mut dd_pct = Vec::with_capacity(curve.len());
    let mut min_dd = 0.0_f64;
    for &eq in &curve {
        if eq > peak {
            peak = eq;
        }
        let pct = if peak > 0.0 {
            -((peak - eq) / peak) * 100.0
        } else {
            0.0
        };
        min_dd = min_dd.min(pct);
        dd_pct.push(pct);
    }
    let (dd_cats, dd_vals) = downsample_curve(&dd_pct, 260);
    let dd_domain = Some([min_dd.min(-0.5), 0.0]);
    let drawdown_spec = GeneralCurveSpec {
        series_title: "Drawdown %".to_string(),
        categories: dd_cats,
        values: dd_vals,
        color_hex: theme_color_hex(theme.colors.danger),
        y_domain: dd_domain,
        baseline: Some(0.0),
    };

    (equity_spec, drawdown_spec)
}

fn format_timestamp_short(unix_nanos: i64) -> String {
    if unix_nanos <= 0 {
        return "—".to_string();
    }
    let dt = chrono::DateTime::from_timestamp_nanos(unix_nanos);
    dt.format("%Y-%m-%d %H:%M").to_string()
}

fn format_money(val: f64) -> String {
    if !val.is_finite() {
        return "—".to_string();
    }
    let sign = if val < 0.0 { "-" } else { "" };
    format!("{sign}${:.2}", val.abs())
}

fn kpi_card(
    label: &str,
    value: String,
    sub: Option<String>,
    value_color: gpui::Hsla,
    theme: &AerisTheme,
) -> AnyElement {
    let colors = theme.colors;
    div()
        .flex_1()
        .min_w(px(110.0))
        .px_2p5()
        .py_1p5()
        .rounded(px(f32::from(
            aeris_design_system::RadiusToken::Xl.logical_pixels(),
        )))
        .bg(gpui_color(colors.surface_secondary))
        .border_1()
        .border_color(gpui_color(colors.border_secondary))
        .flex()
        .flex_col()
        .gap(px(2.0))
        .child(
            div()
                .text_xs()
                .text_color(gpui_color(colors.text_tertiary))
                .child(label.to_string()),
        )
        .child(
            numeric_text(div())
                .text_sm()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(value_color)
                .child(value),
        )
        .when_some(sub, |card, sub_text| {
            card.child(
                numeric_text(div())
                    .text_xs()
                    .text_color(gpui_color(colors.text_secondary))
                    .child(sub_text),
            )
        })
        .into_any_element()
}

#[allow(clippy::too_many_lines)]
pub(super) fn strategy_tester_drawer(
    app: &Entity<TerminalApp>,
    editor: &super::study_editor_dialog::StudyEditorDialogState,
    report: Option<&StrategyReport>,
    symbol_timeframe: &str,
    theme: &AerisTheme,
) -> AnyElement {
    let colors = theme.colors;
    let overview_app = app.clone();
    let trades_app = app.clone();
    let close_app = app.clone();
    let trade_count = report.map_or(0, |r| r.total_trades);
    let subtab = editor.strategy_subtab;

    let header = div()
        .h(px(30.0))
        .px_3()
        .flex_none()
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .bg(gpui_color(colors.surface_secondary))
        .border_b(platform_border_width(theme))
        .border_color(gpui_color(colors.border_secondary))
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .text_xs()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(gpui_color(colors.text_default))
                        .child("Strategy Tester"),
                )
                .when(!symbol_timeframe.is_empty(), |row| {
                    row.child(
                        div()
                            .px_1p5()
                            .py(px(1.0))
                            .rounded(px(f32::from(
                                aeris_design_system::RadiusToken::Lg.logical_pixels(),
                            )))
                            .bg(gpui_color(colors.surface_primary))
                            .border_1()
                            .border_color(gpui_color(colors.border_secondary))
                            .text_xs()
                            .text_color(gpui_color(colors.text_secondary))
                            .child(symbol_timeframe.to_string()),
                    )
                })
                .when_some(report, |row, rep| {
                    row.child(
                        numeric_text(div())
                            .text_xs()
                            .text_color(gpui_color(colors.text_tertiary))
                            .child(format!("Capital {}", format_money(rep.initial_capital))),
                    )
                }),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap_1()
                .child(
                    Button::new("strategy_tester_tab_overview", theme)
                        .variant(ButtonVariant::Ghost)
                        .button_size(ButtonSize::Sm)
                        .label("Overview")
                        .selected(subtab == StrategyTesterSubtab::Overview)
                        .on_click(move |_, _, cx| {
                            overview_app.update(cx, |surface, cx| {
                                surface
                                    .set_strategy_tester_subtab(StrategyTesterSubtab::Overview, cx);
                            });
                        }),
                )
                .child(
                    Button::new("strategy_tester_tab_trades", theme)
                        .variant(ButtonVariant::Ghost)
                        .button_size(ButtonSize::Sm)
                        .label(format!("Trades ({trade_count})"))
                        .selected(subtab == StrategyTesterSubtab::Trades)
                        .on_click(move |_, _, cx| {
                            trades_app.update(cx, |surface, cx| {
                                surface
                                    .set_strategy_tester_subtab(StrategyTesterSubtab::Trades, cx);
                            });
                        }),
                )
                .child(
                    Button::new("strategy_tester_close", theme)
                        .variant(ButtonVariant::Ghost)
                        .button_size(ButtonSize::Sm)
                        .icon(header_icon(HugeIcon::Close))
                        .on_click(move |_, _, cx| {
                            close_app.update(cx, TerminalApp::close_study_editor_console);
                        }),
                ),
        );

    let body: AnyElement = if let Some(rep) = report {
        match subtab {
            StrategyTesterSubtab::Overview => {
                let net_color = if rep.net_profit >= 0.0 {
                    gpui_color(colors.positive)
                } else {
                    gpui_color(colors.danger)
                };
                let dd_color = gpui_color(colors.danger);
                let wr_color = if rep.win_rate_pct >= 45.0 {
                    gpui_color(colors.positive)
                } else {
                    gpui_color(colors.text_default)
                };
                let pf_text = if rep.profit_factor.is_infinite() {
                    "∞".to_string()
                } else {
                    format!("{:.2}", rep.profit_factor)
                };
                let bh_color = if rep.buy_and_hold_return_pct >= 0.0 {
                    gpui_color(colors.positive)
                } else {
                    gpui_color(colors.danger)
                };

                let net_sub = if rep.open_profit.abs() >= 0.01 {
                    format!(
                        "{} (Open {})",
                        format_money(rep.net_profit),
                        format_money(rep.open_profit)
                    )
                } else {
                    format_money(rep.net_profit)
                };
                let trades_sub = if rep.trades_truncated || rep.commands_truncated {
                    format!("{} trades (truncated)", rep.total_trades)
                } else {
                    format!("{} trades", rep.total_trades)
                };

                let kpis = div()
                    .w_full()
                    .flex_none()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(kpi_card(
                        "Net Profit (Closed)",
                        format!("{:+.2}%", rep.net_profit_pct),
                        Some(net_sub),
                        net_color,
                        theme,
                    ))
                    .child(kpi_card(
                        "Max Drawdown",
                        format!("-{:.2}%", rep.max_drawdown_pct),
                        Some(format!("-{}", format_money(rep.max_drawdown))),
                        dd_color,
                        theme,
                    ))
                    .child(kpi_card(
                        "Win Rate",
                        format!("{:.1}%", rep.win_rate_pct),
                        Some(format!(
                            "{} W / {} L",
                            rep.winning_trades, rep.losing_trades
                        )),
                        wr_color,
                        theme,
                    ))
                    .child(kpi_card(
                        "Profit Factor",
                        pf_text,
                        Some(trades_sub),
                        net_color,
                        theme,
                    ))
                    .child(kpi_card(
                        "Expectancy",
                        format_money(rep.expectancy),
                        Some("per trade".to_string()),
                        net_color,
                        theme,
                    ))
                    .child(kpi_card(
                        "Sharpe / Sortino",
                        format!("{:.2} / {:.2}", rep.sharpe_ratio, rep.sortino_ratio),
                        Some(format!("Avg W {}", format_money(rep.avg_win))),
                        gpui_color(colors.text_default),
                        theme,
                    ))
                    .child(kpi_card(
                        "Buy & Hold",
                        format!("{:+.2}%", rep.buy_and_hold_return_pct),
                        Some("benchmark".to_string()),
                        bh_color,
                        theme,
                    ));

                let charts_row = div()
                    .flex_1()
                    .min_h(px(140.0))
                    .w_full()
                    .flex()
                    .flex_row()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .h_full()
                            .min_w_0()
                            .rounded(px(f32::from(
                                aeris_design_system::RadiusToken::Xl.logical_pixels(),
                            )))
                            .border_1()
                            .border_color(gpui_color(colors.border_secondary))
                            .bg(gpui_color(colors.surface_secondary))
                            .flex()
                            .flex_col()
                            .overflow_hidden()
                            .child(
                                div()
                                    .px_2()
                                    .py_1()
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .text_color(gpui_color(colors.text_secondary))
                                    .child("Equity Curve ($)"),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_h_0()
                                    .w_full()
                                    .child(editor.strategy_equity_chart.clone()),
                            ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .h_full()
                            .min_w_0()
                            .rounded(px(f32::from(
                                aeris_design_system::RadiusToken::Xl.logical_pixels(),
                            )))
                            .border_1()
                            .border_color(gpui_color(colors.border_secondary))
                            .bg(gpui_color(colors.surface_secondary))
                            .flex()
                            .flex_col()
                            .overflow_hidden()
                            .child(
                                div()
                                    .px_2()
                                    .py_1()
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .text_color(gpui_color(colors.text_secondary))
                                    .child("Drawdown (%)"),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_h_0()
                                    .w_full()
                                    .child(editor.strategy_drawdown_chart.clone()),
                            ),
                    );

                div()
                    .flex_1()
                    .min_h_0()
                    .p_2()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .overflow_hidden()
                    .child(kpis)
                    .child(charts_row)
                    .into_any_element()
            }
            StrategyTesterSubtab::Trades => {
                let mut rows = div()
                    .id("strategy_tester_trades_list")
                    .flex_1()
                    .min_h_0()
                    .p_2()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap_1();

                rows = rows.child(
                    div()
                        .w_full()
                        .px_2()
                        .py_1()
                        .rounded(px(f32::from(
                            aeris_design_system::RadiusToken::Lg.logical_pixels(),
                        )))
                        .bg(gpui_color(colors.surface_secondary))
                        .flex()
                        .items_center()
                        .gap_2()
                        .text_xs()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(gpui_color(colors.text_tertiary))
                        .child(div().w(px(36.0)).child("#"))
                        .child(div().w(px(54.0)).child("Side"))
                        .child(div().w(px(120.0)).child("Entry Time"))
                        .child(div().w(px(120.0)).child("Exit Time"))
                        .child(div().flex_1().child("Entry"))
                        .child(div().flex_1().child("Exit"))
                        .child(div().w(px(72.0)).child("Qty"))
                        .child(div().w(px(72.0)).child("Comm"))
                        .child(div().w(px(96.0)).text_right().child("Net PnL")),
                );

                for (idx, trade) in rep.trades.iter().enumerate().rev() {
                    let (side_text, side_col) = match trade.direction {
                        StrategyDirection::Long => ("LONG", gpui_color(colors.positive)),
                        StrategyDirection::Short => ("SHORT", gpui_color(colors.danger)),
                    };
                    let pnl_col = if trade.net_pnl >= 0.0 {
                        gpui_color(colors.positive)
                    } else {
                        gpui_color(colors.danger)
                    };
                    rows = rows.child(
                        numeric_text(div())
                            .w_full()
                            .px_2()
                            .py(px(3.0))
                            .border_b(platform_border_width(theme))
                            .border_color(gpui_color(colors.border_secondary))
                            .flex()
                            .items_center()
                            .gap_2()
                            .text_xs()
                            .text_color(gpui_color(colors.text_default))
                            .child(
                                div()
                                    .w(px(36.0))
                                    .text_color(gpui_color(colors.text_tertiary))
                                    .child(format!("#{}", idx + 1)),
                            )
                            .child(
                                div()
                                    .w(px(54.0))
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(side_col)
                                    .child(side_text),
                            )
                            .child(
                                div()
                                    .w(px(120.0))
                                    .text_color(gpui_color(colors.text_secondary))
                                    .child(format_timestamp_short(trade.entry_timestamp_ns)),
                            )
                            .child(
                                div()
                                    .w(px(120.0))
                                    .text_color(gpui_color(colors.text_secondary))
                                    .child(format_timestamp_short(trade.exit_timestamp_ns)),
                            )
                            .child(div().flex_1().child(format!("{:.2}", trade.entry_price)))
                            .child(div().flex_1().child(format!("{:.2}", trade.exit_price)))
                            .child(div().w(px(72.0)).child(format!("{:.3}", trade.qty)))
                            .child(
                                div()
                                    .w(px(72.0))
                                    .text_color(gpui_color(colors.text_tertiary))
                                    .child(format!("{:.2}", trade.commission)),
                            )
                            .child(
                                div()
                                    .w(px(96.0))
                                    .text_right()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(pnl_col)
                                    .child(format!("{:+.2}", trade.net_pnl)),
                            ),
                    );
                }

                rows.into_any_element()
            }
        }
    } else {
        div()
            .flex_1()
            .p_4()
            .flex()
            .items_center()
            .justify_center()
            .text_xs()
            .text_color(gpui_color(colors.text_tertiary))
            .child("Run Preview or Add to Chart on a strategy!(...) script to view equity curve, drawdown, and trade metrics.")
            .into_any_element()
    };

    div()
        .h(px(280.0))
        .flex_none()
        .flex()
        .flex_col()
        .bg(gpui_color(colors.surface_primary))
        .border_t(platform_border_width(theme))
        .border_color(gpui_color(colors.border_primary))
        .child(header)
        .child(body)
        .into_any_element()
}
