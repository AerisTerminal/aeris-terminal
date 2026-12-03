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

fn entry_source_badge(
    entry: &IndicatorMenuEntry,
    user_scripts: &[aeris_study_sdk::project::StudyProjectManifest],
) -> String {
    match entry {
        IndicatorMenuEntry::UserScript { identifier, .. } => {
            if let Some(cloud) = user_scripts
                .iter()
                .find(|m| m.identifier == *identifier)
                .and_then(|m| m.cloud.as_ref())
            {
                if let Some(latest) = cloud
                    .latest_known_version
                    .filter(|&v| v > cloud.installed_version)
                {
                    format!(
                        "by {} · v{} -> v{}",
                        cloud.publisher_name, cloud.installed_version, latest
                    )
                } else {
                    format!("by {} · v{}", cloud.publisher_name, cloud.installed_version)
                }
            } else {
                "My script".to_string()
            }
        }
        IndicatorMenuEntry::OrderFlow(_) => "Order flow".to_string(),
        IndicatorMenuEntry::Indicator(_) | IndicatorMenuEntry::Builtin(_) => "Built-in".to_string(),
    }
}

fn indicator_menu_row(
    app: &Entity<WorkspaceSurface>,
    terminal: &Entity<TerminalApp>,
    index: usize,
    entry: &IndicatorMenuEntry,
    user_scripts: &[aeris_study_sdk::project::StudyProjectManifest],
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
                .child(entry_source_badge(entry, user_scripts)),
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

fn cloud_script_matches_query(
    summary: &aeris_account_runtime::CloudScriptSummary,
    query_key: &str,
) -> bool {
    chart_chrome::indicator_search_key(&summary.name).contains(query_key)
        || summary
            .short_title
            .as_deref()
            .is_some_and(|s| chart_chrome::indicator_search_key(s).contains(query_key))
        || chart_chrome::indicator_search_key(&summary.publisher_name).contains(query_key)
        || chart_chrome::indicator_search_key(&summary.description).contains(query_key)
}

fn cloud_catalog_info_strip(
    app: &Entity<WorkspaceSurface>,
    loading: bool,
    is_mine: bool,
    theme: &AerisTheme,
) -> AnyElement {
    let colors = theme.colors;
    let refresh_app = app.clone();
    let notice = if is_mine {
        "Scripts you publish appear here. Public and private scripts are stored as raw Rust source and compiled locally on each machine."
    } else {
        "Community scripts are open-source Rust code stored in Aeris Cloud and compiled locally in a zero-network WASM sandbox."
    };
    div()
        .mx_3()
        .my_2()
        .px_2p5()
        .py_2()
        .rounded_md()
        .border_1()
        .border_color(gpui_color(colors.border_subtle))
        .bg(gpui_color(colors.primary).opacity(0.06))
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(px(11.0))
                .text_color(gpui_color(colors.text_secondary))
                .child(notice),
        )
        .child(
            Button::new(
                if is_mine {
                    "my_cloud_refresh"
                } else {
                    "community_cloud_refresh"
                },
                theme,
            )
            .variant(ButtonVariant::Ghost)
            .button_size(ButtonSize::Sm)
            .icon(header_icon(HugeIcon::Refresh))
            .label(if loading { "Loading..." } else { "Refresh" })
            .disabled(loading)
            .on_click(move |_, _, cx| {
                refresh_app.update(cx, |surface, surface_cx| {
                    surface.refresh_community_scripts(surface_cx);
                });
            }),
        )
        .into_any_element()
}

fn cloud_script_action_button(
    app: &Entity<WorkspaceSurface>,
    id_prefix: &'static str,
    index: usize,
    summary: &aeris_account_runtime::CloudScriptSummary,
    installed_version: Option<u32>,
    installing_id: Option<&str>,
    theme: &AerisTheme,
) -> AnyElement {
    let colors = theme.colors;
    let is_installing = installing_id == Some(summary.script_id.as_str());
    let any_installing = installing_id.is_some();
    let has_update = installed_version.is_some_and(|v| summary.latest_version > v);
    let button_app = app.clone();
    let button_summary = summary.clone();

    if is_installing {
        Button::new((id_prefix, index + 10_000), theme)
            .variant(ButtonVariant::Secondary)
            .button_size(ButtonSize::Sm)
            .label("Compiling...")
            .disabled(true)
            .into_any_element()
    } else if has_update {
        div()
            .id((id_prefix, index + 20_000))
            .flex_none()
            .px_2()
            .h(px(24.0))
            .rounded_md()
            .border_1()
            .border_color(gpui_color(colors.positive).opacity(0.5))
            .bg(gpui_color(colors.positive).opacity(0.16))
            .hover(|el| el.bg(gpui_color(colors.positive).opacity(0.28)))
            .cursor_pointer()
            .flex()
            .items_center()
            .gap_1()
            .text_size(px(11.0))
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .text_color(gpui_color(colors.positive))
            .child(header_icon(HugeIcon::Refresh).with_size(px(12.0)))
            .child(format!("Update v{}", summary.latest_version))
            .on_click(move |_, _, cx| {
                if !any_installing {
                    button_app.update(cx, |surface, surface_cx| {
                        surface.install_cloud_script(button_summary.clone(), surface_cx);
                    });
                }
                cx.stop_propagation();
            })
            .into_any_element()
    } else {
        let mut group = div().flex_none().flex().items_center().gap_1p5();
        if installed_version.is_some() {
            group = group.child(
                div()
                    .px_1p5()
                    .py_0p5()
                    .rounded_sm()
                    .bg(gpui_color(colors.positive).opacity(0.12))
                    .text_size(px(10.0))
                    .text_color(gpui_color(colors.positive))
                    .child("Installed"),
            );
        }
        group
            .child(
                Button::new((id_prefix, index + 30_000), theme)
                    .variant(ButtonVariant::Secondary)
                    .button_size(ButtonSize::Sm)
                    .icon(header_icon(HugeIcon::Add))
                    .label("Add")
                    .disabled(any_installing)
                    .on_click(move |_, _, cx| {
                        button_app.update(cx, |surface, surface_cx| {
                            surface.install_cloud_script(button_summary.clone(), surface_cx);
                        });
                        cx.stop_propagation();
                    }),
            )
            .into_any_element()
    }
}

fn cloud_script_summary_column(
    summary: &aeris_account_runtime::CloudScriptSummary,
    show_visibility: bool,
    theme: &AerisTheme,
) -> Div {
    let colors = theme.colors;
    let is_private = summary.visibility.eq_ignore_ascii_case("private");
    let mut meta_parts = vec![format!("by {}", summary.publisher_name)];
    if summary.installs > 0 {
        meta_parts.push(format!("{} installs", summary.installs));
    }
    if !summary.kind.is_empty() {
        meta_parts.push(summary.kind.clone());
    }
    let meta_text = meta_parts.join(" · ");

    let mut title_row = div()
        .flex()
        .items_center()
        .gap_1p5()
        .min_w_0()
        .child(
            div()
                .truncate()
                .text_size(px(13.0))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(gpui_color(colors.text_default))
                .child(summary.name.clone()),
        )
        .child(
            div()
                .flex_none()
                .px_1p5()
                .py_0p5()
                .rounded_sm()
                .bg(gpui_color(colors.active_bg))
                .text_size(px(10.0))
                .text_color(gpui_color(colors.text_secondary))
                .child(format!("v{}", summary.latest_version.max(1))),
        );

    if show_visibility {
        title_row = title_row.child(
            div()
                .flex_none()
                .px_1p5()
                .py_0p5()
                .rounded_sm()
                .bg(if is_private {
                    gpui_color(colors.warning).opacity(0.14)
                } else {
                    gpui_color(colors.positive).opacity(0.14)
                })
                .text_size(px(10.0))
                .text_color(if is_private {
                    gpui_color(colors.warning)
                } else {
                    gpui_color(colors.positive)
                })
                .child(if is_private { "Private" } else { "Public" }),
        );
    }

    let mut left = div()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .gap_0p5()
        .child(title_row)
        .child(
            div()
                .truncate()
                .text_size(px(11.0))
                .text_color(gpui_color(colors.text_muted))
                .child(meta_text),
        );

    if !summary.description.trim().is_empty() {
        left = left.child(
            div()
                .truncate()
                .text_size(px(11.0))
                .text_color(gpui_color(colors.text_secondary))
                .child(summary.description.clone()),
        );
    }
    left
}

#[allow(clippy::too_many_arguments)]
fn cloud_script_row(
    app: &Entity<WorkspaceSurface>,
    id_prefix: &'static str,
    index: usize,
    summary: &aeris_account_runtime::CloudScriptSummary,
    installed_version: Option<u32>,
    installing_id: Option<&str>,
    show_visibility: bool,
    theme: &AerisTheme,
) -> AnyElement {
    let colors = theme.colors;
    let any_installing = installing_id.is_some();
    let click_app = app.clone();
    let click_summary = summary.clone();
    let left = cloud_script_summary_column(summary, show_visibility, theme);
    let action_btn = cloud_script_action_button(
        app,
        id_prefix,
        index,
        summary,
        installed_version,
        installing_id,
        theme,
    );

    div()
        .id((id_prefix, index))
        .mx_2()
        .px_2p5()
        .py_2()
        .rounded_md()
        .flex()
        .items_center()
        .justify_between()
        .gap_3()
        .hover(|el| el.bg(gpui_color(colors.hover_bg)))
        .cursor_pointer()
        .on_click(move |_, _, cx| {
            if !any_installing {
                click_app.update(cx, |surface, surface_cx| {
                    surface.install_cloud_script(click_summary.clone(), surface_cx);
                });
            }
        })
        .child(left)
        .child(action_btn)
        .into_any_element()
}

fn cloud_toolchain_dialog_body(
    prompt: &super::workspace_surface::CloudToolchainPrompt,
    missing_rust: bool,
    theme: &AerisTheme,
) -> Div {
    let colors = theme.colors;
    let requirement_detail = if missing_rust {
        "Rust (`rustc`) and the `wasm32-unknown-unknown` target were not found on this machine. Aeris never compiles or executes user scripts on remote servers—every community and private cloud script is downloaded as open-source Rust and compiled locally inside a zero-network WASM sandbox."
    } else {
        "Rust is installed, but the `wasm32-unknown-unknown` compilation target is missing. Aeris compiles community and private cloud scripts locally into a sandboxed WebAssembly module before attaching them to your chart."
    };

    let mut body = div()
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div()
                .p_3()
                .rounded_md()
                .border_1()
                .border_color(gpui_color(colors.warning).opacity(0.45))
                .bg(gpui_color(colors.warning).opacity(0.10))
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_size(px(12.0))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(gpui_color(colors.warning))
                        .child("Local Rust compilation required"),
                )
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(gpui_color(colors.text_secondary))
                        .child(requirement_detail),
                ),
        )
        .child(
            div()
                .text_size(px(11.0))
                .text_color(gpui_color(colors.text_muted))
                .child(format!(
                    "Once installation completes, Aeris will automatically compile and load `{}`.",
                    prompt.script_name
                )),
        );

    if let Some(error) = &prompt.error {
        body = body.child(
            div()
                .p_2p5()
                .rounded_md()
                .border_1()
                .border_color(gpui_color(colors.danger).opacity(0.45))
                .bg(gpui_color(colors.danger).opacity(0.10))
                .text_size(px(11.0))
                .text_color(gpui_color(colors.danger))
                .child(error.clone()),
        );
    }
    body
}

/// Modal warning surfaced whenever a user attempts to load or update a community/cloud script
/// without the local Rust + `wasm32-unknown-unknown` toolchain installed.
pub(super) fn cloud_toolchain_dialog_layer(
    app: &Entity<WorkspaceSurface>,
    prompt: &super::workspace_surface::CloudToolchainPrompt,
    theme: &AerisTheme,
) -> AnyElement {
    let dismiss = app.clone();
    let cancel = app.clone();
    let install = app.clone();
    let missing_rust = matches!(
        prompt.status,
        aeris_study_sdk::toolchain::StudyDevPackStatus::Unavailable
    );
    let action_label = if prompt.installing {
        "Installing toolchain..."
    } else if missing_rust {
        "Install Rust Toolchain"
    } else {
        "Install WASM Target"
    };

    Dialog::new(
        "cloud_toolchain_dialog",
        DialogSize::Md,
        theme,
        move |_, cx| {
            dismiss.update(cx, WorkspaceSurface::dismiss_cloud_toolchain_prompt);
        },
    )
    .title("Rust Toolchain Required")
    .subtitle(format!(
        "Needed to compile `{}` locally",
        prompt.script_name
    ))
    .child(cloud_toolchain_dialog_body(prompt, missing_rust, theme))
    .action(
        Button::new("cloud_toolchain_cancel", theme)
            .variant(ButtonVariant::Secondary)
            .label(tr!(aeris_localization::common::CANCEL))
            .disabled(prompt.installing)
            .on_click(move |_, _, cx| {
                cancel.update(cx, WorkspaceSurface::dismiss_cloud_toolchain_prompt);
            }),
    )
    .action(
        Button::new("cloud_toolchain_install", theme)
            .variant(ButtonVariant::Primary)
            .icon(header_icon(HugeIcon::Download))
            .label(action_label)
            .disabled(prompt.installing)
            .on_click(move |_, _, cx| {
                install.update(
                    cx,
                    WorkspaceSurface::install_rust_toolchain_for_cloud_script,
                );
            }),
    )
    .into_any_element()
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
    let user_scripts = surface.cached_user_scripts.as_slice();
    let installed_cloud_versions: std::collections::HashMap<&str, u32> = user_scripts
        .iter()
        .filter_map(|m| {
            m.cloud
                .as_ref()
                .map(|c| (c.cloud_id.as_str(), c.installed_version))
        })
        .collect();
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
    let community_scripts = surface
        .cached_community_scripts
        .iter()
        .filter(|s| !is_searching || cloud_script_matches_query(s, &query_key))
        .collect::<Vec<_>>();
    let my_cloud_scripts = surface
        .cached_my_cloud_scripts
        .iter()
        .filter(|s| !is_searching || cloud_script_matches_query(s, &query_key))
        .collect::<Vec<_>>();
    let installing_id = surface.installing_cloud_script_id.as_deref();
    let cloud_loading = surface.community_scripts_loading;
    let cloud_error = surface.community_scripts_error.as_deref();
    let signed_in = surface.lifecycle.account_service().is_authenticated();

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
    let community_count = surface.cached_community_scripts.len();
    let my_cloud_count = surface.cached_my_cloud_scripts.len();

    let highlighted = state.keyboard_active.then_some(state.keyboard_selection);
    let mut list = chrome_menu_scroll_body();

    if is_searching {
        if entries.is_empty()
            && templates.is_empty()
            && community_scripts.is_empty()
            && my_cloud_scripts.is_empty()
        {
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
                    user_scripts,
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
            if !community_scripts.is_empty() {
                list = list.child(chrome_menu_group_heading("COMMUNITY", &colors));
                for (index, summary) in community_scripts.iter().enumerate() {
                    let installed_ver = installed_cloud_versions
                        .get(summary.script_id.as_str())
                        .copied();
                    list = list.child(cloud_script_row(
                        app,
                        "search_community_script",
                        index,
                        summary,
                        installed_ver,
                        installing_id,
                        false,
                        theme,
                    ));
                }
            }
            if !my_cloud_scripts.is_empty() {
                list = list.child(chrome_menu_group_heading("MY CLOUD", &colors));
                for (index, summary) in my_cloud_scripts.iter().enumerate() {
                    let installed_ver = installed_cloud_versions
                        .get(summary.script_id.as_str())
                        .copied();
                    list = list.child(cloud_script_row(
                        app,
                        "search_my_cloud_script",
                        index,
                        summary,
                        installed_ver,
                        installing_id,
                        true,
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
                            user_scripts,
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
                            user_scripts,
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
                            user_scripts,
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
                            user_scripts,
                            (highlighted == Some(index), is_fav),
                            theme,
                        ));
                    }
                }
            }
            IndicatorMenuSection::Community => {
                list = list.child(cloud_catalog_info_strip(app, cloud_loading, false, theme));
                if let Some(error) = cloud_error {
                    list = list.child(chrome_menu_empty(
                        "Could not load Community scripts",
                        error,
                        &colors,
                    ));
                } else if cloud_loading && community_scripts.is_empty() {
                    list = list.child(chrome_menu_empty(
                        "Loading Community scripts...",
                        "Fetching the latest open-source scripts published by Aeris users.",
                        &colors,
                    ));
                } else if community_scripts.is_empty() {
                    list = list.child(chrome_menu_empty(
                        "No Community scripts published yet",
                        "Publish your first public indicator from the Study Editor to share it here.",
                        &colors,
                    ));
                } else {
                    for (index, summary) in community_scripts.iter().enumerate() {
                        let installed_ver = installed_cloud_versions
                            .get(summary.script_id.as_str())
                            .copied();
                        list = list.child(cloud_script_row(
                            app,
                            "community_script",
                            index,
                            summary,
                            installed_ver,
                            installing_id,
                            false,
                            theme,
                        ));
                    }
                }
            }
            IndicatorMenuSection::MyCloud => {
                list = list.child(cloud_catalog_info_strip(app, cloud_loading, true, theme));
                if !signed_in {
                    list = list.child(chrome_menu_empty(
                        "Sign in to view your cloud scripts",
                        "Your private and published public scripts sync to your Aeris account.",
                        &colors,
                    ));
                } else if let Some(error) = cloud_error {
                    list = list.child(chrome_menu_empty(
                        "Could not load your cloud scripts",
                        error,
                        &colors,
                    ));
                } else if cloud_loading && my_cloud_scripts.is_empty() {
                    list = list.child(chrome_menu_empty(
                        "Loading your cloud scripts...",
                        "Fetching your private and public scripts from Aeris Cloud.",
                        &colors,
                    ));
                } else if my_cloud_scripts.is_empty() {
                    let empty_app = app.clone();
                    let empty_terminal = state.templates.terminal.clone();
                    list = list
                        .child(chrome_menu_empty(
                            "No cloud scripts published yet",
                            "Open the Study Editor and click Publish to save a private or public script to Aeris Cloud.",
                            &colors,
                        ))
                        .child(
                            div().flex().justify_center().pb_4().child(
                                Button::new("my_cloud_empty_open_editor", theme)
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
                    for (index, summary) in my_cloud_scripts.iter().enumerate() {
                        let installed_ver = installed_cloud_versions
                            .get(summary.script_id.as_str())
                            .copied();
                        list = list.child(cloud_script_row(
                            app,
                            "my_cloud_script",
                            index,
                            summary,
                            installed_ver,
                            installing_id,
                            true,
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
        .child(
            div()
                .pt_3()
                .child(chrome_menu_group_heading("CLOUD", &colors)),
        )
        .child(sidebar_nav_item(
            SidebarNavItem {
                id: "ind_nav_community",
                label: "Community",
                icon: HugeIcon::Download,
                count: Some(community_count),
                section: IndicatorMenuSection::Community,
                active: !is_searching && state.section == IndicatorMenuSection::Community,
            },
            app,
            theme,
        ))
        .child(sidebar_nav_item(
            SidebarNavItem {
                id: "ind_nav_my_cloud",
                label: "My Cloud",
                icon: HugeIcon::User,
                count: Some(my_cloud_count),
                section: IndicatorMenuSection::MyCloud,
                active: !is_searching && state.section == IndicatorMenuSection::MyCloud,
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
