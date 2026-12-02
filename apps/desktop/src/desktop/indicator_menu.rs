use super::indicator_templates_view::indicator_templates_in_menu_order;
use super::pane_chrome_state::IndicatorMenuSection;
use super::*;
use crate::desktop::workspace_surface::{IndicatorMenuEntry, IndicatorMenuGroup};
use aeris_localization::{chart_menu, tr};

use super::chrome_menu::{
    ChromeMenuExtent, chrome_menu_empty, chrome_menu_group_heading, chrome_menu_scroll_body,
    chrome_menu_search_header, chrome_menu_surface, compact_menu_add_button, favorite_star_button,
    scrollable_menu_body,
};

pub(super) fn indicator_selector(
    app: Entity<WorkspaceSurface>,
    _input: Entity<InputState>,
    enabled: bool,
    theme: &AerisTheme,
) -> impl IntoElement {
    chrome_tooltip(
        "indicator_selector",
        tr!(chart_menu::INDICATORS),
        Button::new("indicator_selector", theme)
            .variant(ButtonVariant::Ghost)
            .button_size(ButtonSize::Lg)
            .icon(header_icon(HugeIcon::Chart))
            .aria_label(tr!(chart_menu::INDICATORS))
            .disabled(!enabled)
            .on_click(move |event, window, cx| {
                app.update(cx, |app, app_cx| {
                    app.open_chrome_overlay_at(
                        ChromeOverlay::Indicator,
                        event.position(),
                        window,
                        app_cx,
                    );
                });
            }),
        theme,
    )
}

#[derive(Clone, Copy)]
pub(super) struct IndicatorDialogState<'a> {
    pub(super) extent: ChromeMenuExtent,
    pub(super) input: &'a Entity<InputState>,
    pub(super) section: IndicatorMenuSection,
    pub(super) keyboard_selection: usize,
    pub(super) keyboard_active: bool,
    pub(super) scroll: &'a ScrollHandle,
    pub(super) templates: IndicatorDialogTemplates<'a>,
}

/// The saved indicator templates the menu offers under "My templates", and the window that
/// owns and applies them.
#[derive(Clone, Copy)]
pub(super) struct IndicatorDialogTemplates<'a> {
    pub(super) terminal: &'a Entity<TerminalApp>,
    pub(super) saved: &'a [WorkspaceIndicatorTemplateState],
}

fn entry_source_badge(entry: &IndicatorMenuEntry) -> &'static str {
    match entry {
        IndicatorMenuEntry::UserScript { .. } => "My script",
        IndicatorMenuEntry::OrderFlow(_) => "Order flow",
        IndicatorMenuEntry::Indicator(_) | IndicatorMenuEntry::Builtin(_) => "Built-in",
    }
}

fn indicator_menu_row(
    app: &Entity<WorkspaceSurface>,
    terminal: &Entity<TerminalApp>,
    index: usize,
    entry: &IndicatorMenuEntry,
    state: (bool, bool),
    theme: &AerisTheme,
) -> AnyElement {
    let (highlighted, favorite) = state;
    let colors = theme.colors;
    let row_app = app.clone();
    let add_app = app.clone();
    let star_app = app.clone();
    let edit_app = app.clone();
    let edit_terminal = terminal.clone();
    let row_entry = entry.clone();
    let add_entry = entry.clone();
    let script_id_for_edit = match entry {
        IndicatorMenuEntry::UserScript { identifier, .. } => Some(identifier.clone()),
        _ => None,
    };
    let script_id_for_star = script_id_for_edit.clone();
    let static_identifier = entry.static_favorite_identifier();

    let mut trailing = div()
        .flex()
        .items_center()
        .gap_1p5()
        .child(
            div()
                .px_1p5()
                .text_size(px(11.0))
                .text_color(gpui_color(colors.text_muted))
                .child(entry_source_badge(entry)),
        )
        .child(
            favorite_star_button(("indicator_favorite_star", index), favorite, theme)
                .debug_selector(|| "indicator_favorite_star".into())
                .on_click(move |_, _, cx| {
                    if let Some(script_id) = &script_id_for_star {
                        star_app.update(cx, |surface, app_cx| {
                            surface.toggle_user_script_favorite(script_id, app_cx);
                        });
                    } else if let Some(identifier) = static_identifier {
                        star_app.update(cx, |_, app_cx| {
                            app_cx.emit(IndicatorFavoriteToggledEvent(identifier));
                        });
                    }
                    cx.stop_propagation();
                }),
        );

    if let Some(script_id) = script_id_for_edit {
        trailing = trailing.child(
            Button::new(("edit_user_script", index), theme)
                .variant(ButtonVariant::Ghost)
                .button_size(ButtonSize::Sm)
                .label("Edit")
                .on_click(move |_, window, cx| {
                    edit_app.update(cx, |app, app_cx| {
                        app.close_chrome_overlay(window, app_cx);
                    });
                    edit_terminal.update(cx, |terminal, terminal_cx| {
                        terminal.open_study_editor_for_project(&script_id, window, terminal_cx);
                    });
                    cx.stop_propagation();
                }),
        );
    }

    trailing = trailing.child(
        compact_menu_add_button(("add_indicator", index), theme).on_click(move |_, window, cx| {
            if add_app.update(cx, |app, cx| {
                app.add_indicator_menu_entry(add_entry.clone(), cx)
            }) {
                add_app.update(cx, |app, app_cx| {
                    app.close_chrome_overlay(window, app_cx);
                });
            }
        }),
    );

    MenuRow::search_result(("indicator_dialog_row", index), entry.label(), theme)
        .highlighted(highlighted)
        .on_click(move |_, window, cx| {
            if row_app.update(cx, |app, cx| {
                app.add_indicator_menu_entry(row_entry.clone(), cx)
            }) {
                row_app.update(cx, |app, app_cx| {
                    app.close_chrome_overlay(window, app_cx);
                });
            }
        })
        .trailing(trailing)
        .into_any_element()
}

/// A saved template under "My templates": the row replaces the chart's indicators with the
/// template's, its star keeps the template at the top of the template menus.
fn indicator_template_row(
    app: &Entity<WorkspaceSurface>,
    templates: IndicatorDialogTemplates<'_>,
    index: usize,
    template: &WorkspaceIndicatorTemplateState,
    theme: &AerisTheme,
) -> AnyElement {
    let colors = theme.colors;
    let apply = templates.terminal.clone();
    let star = templates.terminal.clone();
    let close_app = app.clone();
    MenuRow::search_result(
        ("indicator_dialog_template", index),
        template.name.clone(),
        theme,
    )
    .on_click(move |_, window, cx| {
        apply.update(cx, |terminal, terminal_cx| {
            terminal.apply_indicator_template(index, terminal_cx);
        });
        close_app.update(cx, |app, app_cx| app.close_chrome_overlay(window, app_cx));
    })
    .trailing(
        div()
            .flex()
            .items_center()
            .gap_1p5()
            .child(
                div()
                    .px_1p5()
                    .text_size(px(11.0))
                    .text_color(gpui_color(colors.text_muted))
                    .child("Template"),
            )
            .child(
                favorite_star_button(
                    ("indicator_template_favorite_star", index),
                    template.favorite,
                    theme,
                )
                .on_click(move |_, _, cx| {
                    star.update(cx, |terminal, terminal_cx| {
                        terminal.toggle_indicator_template_favorite(index, terminal_cx);
                    });
                    cx.stop_propagation();
                }),
            ),
    )
    .into_any_element()
}

#[derive(Clone, Copy)]
struct SidebarNavItem {
    id: &'static str,
    label: &'static str,
    icon: HugeIcon,
    count: Option<usize>,
    section: IndicatorMenuSection,
    active: bool,
}

fn sidebar_nav_item(
    item: SidebarNavItem,
    app: &Entity<WorkspaceSurface>,
    theme: &AerisTheme,
) -> AnyElement {
    let colors = theme.colors;
    let click_app = app.clone();
    let active = item.active;
    let section = item.section;
    div()
        .id(item.id)
        .h(px(34.0))
        .px_2p5()
        .rounded_md()
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .cursor_pointer()
        .bg(if active {
            gpui_color(colors.active_bg)
        } else {
            gpui::transparent_black()
        })
        .hover(|el| {
            if active {
                el.bg(gpui_color(colors.active_bg))
            } else {
                el.bg(gpui_color(colors.hover_bg))
            }
        })
        .text_size(px(13.0))
        .font_weight(if active {
            gpui::FontWeight::SEMIBOLD
        } else {
            gpui::FontWeight::MEDIUM
        })
        .text_color(if active {
            gpui_color(colors.text_default)
        } else {
            gpui_color(colors.text_secondary)
        })
        .child(
            div()
                .flex()
                .items_center()
                .gap_2p5()
                .min_w_0()
                .child(header_icon(item.icon).with_size(px(15.0)))
                .child(div().truncate().child(item.label)),
        )
        .when_some(item.count.filter(|n| *n > 0), |el, n| {
            el.child(
                div()
                    .text_size(px(11.0))
                    .text_color(gpui_color(colors.text_muted))
                    .child(n.to_string()),
            )
        })
        .on_click(move |_, _, cx| {
            click_app.update(cx, |surface, surface_cx| {
                surface.set_indicator_menu_section(section, surface_cx);
            });
        })
        .into_any_element()
}

fn open_study_editor_action(
    app: &Entity<WorkspaceSurface>,
    terminal: &Entity<TerminalApp>,
    window: &mut Window,
    cx: &mut App,
) {
    app.update(cx, |surface, surface_cx| {
        surface.close_chrome_overlay(window, surface_cx);
    });
    terminal.update(cx, |terminal, terminal_cx| {
        terminal.open_study_editor_dialog(window, terminal_cx);
    });
}

#[allow(clippy::too_many_lines)]
pub(super) fn indicator_dialog_content(
    app: &Entity<WorkspaceSurface>,
    state: IndicatorDialogState<'_>,
    theme: &AerisTheme,
    cx: &App,
) -> impl IntoElement + use<> {
    const COLUMN_HEADER_HEIGHT: f32 = 30.0;
    const SIDEBAR_WIDTH: f32 = 204.0;

    let colors = theme.colors;
    let surface = app.read(cx);
    let entries = surface.indicator_menu_entries(cx);
    let favorites = surface.chart_chrome.indicator_favorites;
    let query_key = chart_chrome::indicator_search_key(&state.input.read(cx).value());
    let is_searching = !query_key.is_empty();
    let saved = if surface.chart.is_some() {
        state.templates.saved
    } else {
        &[]
    };
    let templates = indicator_templates_in_menu_order(saved)
        .into_iter()
        .filter(|(_, template)| {
            chart_chrome::indicator_search_key(&template.name).contains(&query_key)
        })
        .collect::<Vec<_>>();

    let fav_count = entries
        .iter()
        .filter(|e| e.group(favorites) == IndicatorMenuGroup::Favorites)
        .count()
        + templates.iter().filter(|(_, t)| t.favorite).count();
    let scripts_count = entries
        .iter()
        .filter(|e| matches!(e, IndicatorMenuEntry::UserScript { .. }))
        .count();
    let templates_count = templates.len();

    let highlighted = state.keyboard_active.then_some(state.keyboard_selection);
    let mut list = chrome_menu_scroll_body();

    if is_searching {
        if entries.is_empty() && templates.is_empty() {
            list = list.child(chrome_menu_empty(
                tr!(chart_menu::NO_MATCHING_INDICATORS),
                tr!(chart_menu::NO_MATCHING_INDICATORS_HINT),
                &colors,
            ));
        } else {
            let mut previous_group = None;
            for (index, entry) in entries.iter().enumerate() {
                let group = entry.group(favorites);
                if previous_group != Some(group) {
                    let heading = match group {
                        IndicatorMenuGroup::Favorites => tr!(chart_menu::FAVORITES),
                        IndicatorMenuGroup::UserScripts => tr!(chart_menu::MY_SCRIPTS),
                        IndicatorMenuGroup::OrderFlow => tr!(chart_menu::ORDER_FLOW),
                        IndicatorMenuGroup::Indicators => tr!(chart_menu::INDICATORS),
                    };
                    list = list.child(chrome_menu_group_heading(heading, &colors));
                    previous_group = Some(group);
                }
                list = list.child(indicator_menu_row(
                    app,
                    state.templates.terminal,
                    index,
                    entry,
                    (
                        highlighted == Some(index),
                        group == IndicatorMenuGroup::Favorites,
                    ),
                    theme,
                ));
            }
            if !templates.is_empty() {
                list = list.child(chrome_menu_group_heading(
                    tr!(chart_menu::MY_TEMPLATES),
                    &colors,
                ));
                for (index, template) in templates {
                    list = list.child(indicator_template_row(
                        app,
                        state.templates,
                        index,
                        template,
                        theme,
                    ));
                }
            }
        }
    } else {
        match state.section {
            IndicatorMenuSection::Favorites => {
                let fav_entries: Vec<(usize, &IndicatorMenuEntry)> = entries
                    .iter()
                    .enumerate()
                    .filter(|(_, e)| e.group(favorites) == IndicatorMenuGroup::Favorites)
                    .collect();
                let fav_templates: Vec<(usize, &WorkspaceIndicatorTemplateState)> =
                    templates.into_iter().filter(|(_, t)| t.favorite).collect();
                if fav_entries.is_empty() && fav_templates.is_empty() {
                    list = list.child(chrome_menu_empty(
                        "No favorites yet",
                        "Click the star on any indicator, script, or template to pin it here.",
                        &colors,
                    ));
                } else {
                    for (index, entry) in fav_entries {
                        list = list.child(indicator_menu_row(
                            app,
                            state.templates.terminal,
                            index,
                            entry,
                            (highlighted == Some(index), true),
                            theme,
                        ));
                    }
                    for (index, template) in fav_templates {
                        list = list.child(indicator_template_row(
                            app,
                            state.templates,
                            index,
                            template,
                            theme,
                        ));
                    }
                }
            }
            IndicatorMenuSection::MyScripts => {
                let script_entries: Vec<(usize, &IndicatorMenuEntry)> = entries
                    .iter()
                    .enumerate()
                    .filter(|(_, e)| matches!(e, IndicatorMenuEntry::UserScript { .. }))
                    .collect();
                if script_entries.is_empty() {
                    let empty_app = app.clone();
                    let empty_terminal = state.templates.terminal.clone();
                    list = list
                        .child(chrome_menu_empty(
                            "No custom scripts yet",
                            "Write Aeris Script indicators in Rust inside the Study Editor.",
                            &colors,
                        ))
                        .child(
                            div().flex().justify_center().pb_4().child(
                                Button::new("indicator_empty_open_editor", theme)
                                    .variant(ButtonVariant::Primary)
                                    .button_size(ButtonSize::Default)
                                    .icon(header_icon(HugeIcon::CodeSquare))
                                    .label(tr!(aeris_localization::panels::STUDY_EDITOR))
                                    .on_click(move |_, window, cx| {
                                        open_study_editor_action(
                                            &empty_app,
                                            &empty_terminal,
                                            window,
                                            cx,
                                        );
                                    }),
                            ),
                        );
                } else {
                    for (index, entry) in script_entries {
                        let is_fav = entry.group(favorites) == IndicatorMenuGroup::Favorites;
                        list = list.child(indicator_menu_row(
                            app,
                            state.templates.terminal,
                            index,
                            entry,
                            (highlighted == Some(index), is_fav),
                            theme,
                        ));
                    }
                }
            }
            IndicatorMenuSection::MyTemplates => {
                if templates.is_empty() {
                    list = list.child(chrome_menu_empty(
                        "No saved templates",
                        "Save a chart's indicator stack as a template to reuse it here.",
                        &colors,
                    ));
                } else {
                    for (index, template) in templates {
                        list = list.child(indicator_template_row(
                            app,
                            state.templates,
                            index,
                            template,
                            theme,
                        ));
                    }
                }
            }
            IndicatorMenuSection::Technicals => {
                let tech_entries: Vec<(usize, &IndicatorMenuEntry)> = entries
                    .iter()
                    .enumerate()
                    .filter(|(_, e)| {
                        matches!(
                            e,
                            IndicatorMenuEntry::Indicator(_) | IndicatorMenuEntry::Builtin(_)
                        )
                    })
                    .collect();
                if tech_entries.is_empty() {
                    list = list.child(chrome_menu_empty(
                        tr!(chart_menu::NO_MATCHING_INDICATORS),
                        tr!(chart_menu::NO_MATCHING_INDICATORS_HINT),
                        &colors,
                    ));
                } else {
                    for (index, entry) in tech_entries {
                        let is_fav = entry.group(favorites) == IndicatorMenuGroup::Favorites;
                        list = list.child(indicator_menu_row(
                            app,
                            state.templates.terminal,
                            index,
                            entry,
                            (highlighted == Some(index), is_fav),
                            theme,
                        ));
                    }
                }
            }
            IndicatorMenuSection::OrderFlow => {
                let of_entries: Vec<(usize, &IndicatorMenuEntry)> = entries
                    .iter()
                    .enumerate()
                    .filter(|(_, e)| matches!(e, IndicatorMenuEntry::OrderFlow(_)))
                    .collect();
                if of_entries.is_empty() {
                    list = list.child(chrome_menu_empty(
                        "No order-flow studies available",
                        "Open a chart with live trade or depth data to add order-flow studies.",
                        &colors,
                    ));
                } else {
                    for (index, entry) in of_entries {
                        let is_fav = entry.group(favorites) == IndicatorMenuGroup::Favorites;
                        list = list.child(indicator_menu_row(
                            app,
                            state.templates.terminal,
                            index,
                            entry,
                            (highlighted == Some(index), is_fav),
                            theme,
                        ));
                    }
                }
            }
        }
    }

    let show_sidebar = state.extent.width >= 520.0;
    let list_width = if show_sidebar {
        (state.extent.width - SIDEBAR_WIDTH).max(200.0)
    } else {
        state.extent.width
    };
    let body_height = state.extent.list_height;
    let scroll_extent = ChromeMenuExtent {
        width: list_width,
        list_height: (body_height - COLUMN_HEADER_HEIGHT).max(0.0),
    };

    let editor_app = app.clone();
    let editor_terminal = state.templates.terminal.clone();

    let sidebar = div()
        .flex_none()
        .w(px(SIDEBAR_WIDTH))
        .h(px(body_height))
        .px_2p5()
        .py_3()
        .flex()
        .flex_col()
        .gap_0p5()
        .border_r_1()
        .border_color(gpui_color(colors.border_subtle))
        .child(chrome_menu_group_heading("PERSONAL", &colors))
        .child(sidebar_nav_item(
            SidebarNavItem {
                id: "ind_nav_favorites",
                label: tr!(chart_menu::FAVORITES),
                icon: HugeIcon::Star,
                count: Some(fav_count),
                section: IndicatorMenuSection::Favorites,
                active: !is_searching && state.section == IndicatorMenuSection::Favorites,
            },
            app,
            theme,
        ))
        .child(sidebar_nav_item(
            SidebarNavItem {
                id: "ind_nav_my_scripts",
                label: tr!(chart_menu::MY_SCRIPTS),
                icon: HugeIcon::CodeSquare,
                count: Some(scripts_count),
                section: IndicatorMenuSection::MyScripts,
                active: !is_searching && state.section == IndicatorMenuSection::MyScripts,
            },
            app,
            theme,
        ))
        .child(sidebar_nav_item(
            SidebarNavItem {
                id: "ind_nav_my_templates",
                label: tr!(chart_menu::MY_TEMPLATES),
                icon: HugeIcon::Template,
                count: Some(templates_count),
                section: IndicatorMenuSection::MyTemplates,
                active: !is_searching && state.section == IndicatorMenuSection::MyTemplates,
            },
            app,
            theme,
        ))
        .child(
            div()
                .pt_3()
                .child(chrome_menu_group_heading("BUILT-IN", &colors)),
        )
        .child(sidebar_nav_item(
            SidebarNavItem {
                id: "ind_nav_technicals",
                label: "Technicals",
                icon: HugeIcon::Chart,
                count: None,
                section: IndicatorMenuSection::Technicals,
                active: !is_searching && state.section == IndicatorMenuSection::Technicals,
            },
            app,
            theme,
        ))
        .child(sidebar_nav_item(
            SidebarNavItem {
                id: "ind_nav_order_flow",
                label: tr!(chart_menu::ORDER_FLOW),
                icon: HugeIcon::OrderBook,
                count: None,
                section: IndicatorMenuSection::OrderFlow,
                active: !is_searching && state.section == IndicatorMenuSection::OrderFlow,
            },
            app,
            theme,
        ))
        .child(div().flex_1())
        .child(
            div().pt_2().child(
                Button::new("open_study_editor", theme)
                    .variant(ButtonVariant::Secondary)
                    .button_size(ButtonSize::Default)
                    .w_full()
                    .icon(header_icon(HugeIcon::CodeSquare))
                    .label(tr!(aeris_localization::panels::STUDY_EDITOR))
                    .on_click(move |_, window, cx| {
                        open_study_editor_action(&editor_app, &editor_terminal, window, cx);
                    }),
            ),
        );

    let column_header = div()
        .flex_none()
        .h(px(COLUMN_HEADER_HEIGHT))
        .px_4()
        .flex()
        .items_center()
        .justify_between()
        .border_b_1()
        .border_color(gpui_color(colors.border_subtle))
        .text_size(px(10.0))
        .font_weight(platform_font_weight(TypographyRole::Normal))
        .text_color(gpui_color(colors.text_muted))
        .child(if is_searching {
            "SEARCH RESULTS"
        } else {
            "SCRIPT NAME"
        })
        .child("SOURCE");

    let right_pane = div()
        .flex_1()
        .min_w_0()
        .h(px(body_height))
        .flex()
        .flex_col()
        .child(column_header)
        .child(scrollable_menu_body(
            list,
            state.scroll,
            colors.text_secondary,
            scroll_extent,
        ));

    chrome_menu_surface(&colors, state.extent)
        .child(chrome_menu_search_header(state.input, theme, app))
        .child(
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_row()
                .when(show_sidebar, |el| el.child(sidebar))
                .child(right_pane),
        )
}

pub(super) const fn native_indicator(kind: chart_chrome::IndicatorKind) -> ChartIndicator {
    match kind {
        chart_chrome::IndicatorKind::Sma => ChartIndicator::Sma,
        chart_chrome::IndicatorKind::Ema => ChartIndicator::Ema,
        chart_chrome::IndicatorKind::BollingerBands => ChartIndicator::Bollinger,
        chart_chrome::IndicatorKind::Vwap => ChartIndicator::Vwap,
        chart_chrome::IndicatorKind::Volume => ChartIndicator::Volume,
        chart_chrome::IndicatorKind::Rsi => ChartIndicator::Rsi,
        chart_chrome::IndicatorKind::Macd => ChartIndicator::Macd,
        chart_chrome::IndicatorKind::Stochastic => ChartIndicator::Stochastic,
        chart_chrome::IndicatorKind::Atr => ChartIndicator::Atr,
        chart_chrome::IndicatorKind::VolumeProfile => ChartIndicator::VolumeProfile,
        chart_chrome::IndicatorKind::SessionVolumeProfile => ChartIndicator::SessionVolumeProfile,
    }
}
