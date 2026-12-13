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

/// The chip marking a script the Scripts API reports as published by Aeris.
fn official_script_chip(theme: &AerisTheme) -> Div {
    let colors = theme.colors;
    div()
        .flex_none()
        .px_1p5()
        .py_0p5()
        .rounded(px(f32::from(
            aeris_design_system::RadiusToken::Df.logical_pixels(),
        )))
        .bg(gpui_color(colors.accent_subtle))
        .text_size(px(10.0))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(gpui_color(colors.accent))
        .child("Aeris")
}

/// The source text after an entry's name, and whether the entry is an official Aeris script.
/// An official script's chip names its publisher, so the text then carries only the version.
fn entry_source_badge(
    entry: &IndicatorMenuEntry,
    user_scripts: &[aeris_study_sdk::project::StudyProjectManifest],
) -> (String, bool) {
    match entry {
        IndicatorMenuEntry::UserScript { identifier, .. } => {
            if let Some(cloud) = user_scripts
                .iter()
                .find(|m| m.identifier == *identifier)
                .and_then(|m| m.cloud.as_ref())
            {
                let version = cloud
                    .latest_known_version
                    .filter(|&v| v > cloud.installed_version)
                    .map_or_else(
                        || format!("v{}", cloud.installed_version),
                        |latest| format!("v{} -> v{latest}", cloud.installed_version),
                    );
                if cloud.official {
                    (version, true)
                } else {
                    (format!("by {} · {version}", cloud.publisher_name), false)
                }
            } else {
                ("My script".to_string(), false)
            }
        }
        IndicatorMenuEntry::Indicator(_) => ("Built-in".to_string(), false),
    }
}

fn indicator_menu_row(
    menu: &IndicatorMenu<'_>,
    index: usize,
    entry: &IndicatorMenuEntry,
    favorite: bool,
) -> AnyElement {
    let app = menu.app;
    let theme = menu.theme;
    let highlighted = menu.state.keyboard_active && menu.state.keyboard_selection == index;
    let trailing = indicator_controls(menu, index, entry, favorite);
    let row_app = app.clone();
    let add_app = app.clone();
    let row_entry = entry.clone();
    let add_entry = entry.clone();
    let trailing = trailing.child(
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

fn indicator_controls(
    menu: &IndicatorMenu<'_>,
    index: usize,
    entry: &IndicatorMenuEntry,
    favorite: bool,
) -> Div {
    let app = menu.app;
    let terminal = menu.state.templates.terminal;
    let theme = menu.theme;
    let user_scripts = &menu.surface.scripts.local;
    let colors = theme.colors;
    let star_app = app.clone();
    let edit_app = app.clone();
    let edit_terminal = terminal.clone();
    let script_id_for_edit = match entry {
        IndicatorMenuEntry::UserScript { identifier, .. } => Some(identifier.clone()),
        IndicatorMenuEntry::Indicator(_) => None,
    };
    let script_id_for_star = script_id_for_edit.clone();
    let static_identifier = entry.static_favorite_identifier();
    let (source, official) = entry_source_badge(entry, user_scripts);

    let mut trailing = div()
        .flex()
        .items_center()
        .gap_1p5()
        .when(official, |el| el.child(official_script_chip(theme)))
        .child(
            div()
                .px_1p5()
                .text_size(px(11.0))
                .text_color(gpui_color(colors.text_tertiary))
                .child(source),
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

    trailing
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
                    .text_color(gpui_color(colors.text_tertiary))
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
        .rounded(px(f32::from(
            aeris_design_system::RadiusToken::Df.logical_pixels(),
        )))
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .bg(if active {
            gpui_color(colors.active_bg)
        } else {
            gpui::transparent_black()
        })
        .when(!active, |el| {
            el.hover(move |el| {
                el.bg(gpui_color(colors.hover_bg))
                    .text_color(gpui_color(colors.text_default))
            })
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
                    .text_color(gpui_color(colors.text_tertiary))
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
    theme: &AerisTheme,
) -> AnyElement {
    let colors = theme.colors;
    let refresh_app = app.clone();
    let notice = "Community scripts are open-source Rust code stored in Aeris Cloud and compiled locally in a zero-network WASM sandbox.";
    div()
        .mx_3()
        .my_2()
        .px_2p5()
        .py_2()
        .rounded(px(f32::from(
            aeris_design_system::RadiusToken::Df.logical_pixels(),
        )))
        .border_1()
        .border_color(gpui_color(colors.border_divider))
        .bg(gpui_color(colors.accent_subtle))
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
            Button::new("community_cloud_refresh", theme)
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
    (id_prefix, index): (&'static str, usize),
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
        Button::new((id_prefix, index + 20_000), theme)
            .variant(ButtonVariant::Accent)
            .button_size(ButtonSize::Sm)
            .icon(header_icon(HugeIcon::Refresh))
            .label(format!("Update v{}", summary.latest_version))
            .disabled(any_installing)
            .on_click(move |_, _, cx| {
                button_app.update(cx, |surface, surface_cx| {
                    surface.install_cloud_script(button_summary.clone(), surface_cx);
                });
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
                    .rounded(px(f32::from(
                        aeris_design_system::RadiusToken::Df.logical_pixels(),
                    )))
                    .bg(gpui_color(colors.positive_subtle))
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

/// The version tag and the publisher shown after a cloud script's name; an official script
/// shows the Aeris chip in place of its publisher name.
fn cloud_script_tags(
    summary: &aeris_account_runtime::CloudScriptSummary,
    theme: &AerisTheme,
) -> Div {
    let colors = theme.colors;
    div()
        .flex_none()
        .flex()
        .items_center()
        .gap_1p5()
        .child(
            div()
                .flex_none()
                .px_1p5()
                .py_0p5()
                .rounded(px(f32::from(
                    aeris_design_system::RadiusToken::Df.logical_pixels(),
                )))
                .bg(gpui_color(colors.active_bg))
                .text_size(px(10.0))
                .text_color(gpui_color(colors.text_secondary))
                .child(format!("v{}", summary.latest_version.max(1))),
        )
        .when(summary.official, |el| el.child(official_script_chip(theme)))
        .when(
            !summary.official && !summary.publisher_name.is_empty(),
            |el| {
                el.child(
                    div()
                        .flex_none()
                        .max_w(px(110.0))
                        .truncate()
                        .text_size(px(11.0))
                        .text_color(gpui_color(colors.text_tertiary))
                        .child(summary.publisher_name.clone()),
                )
            },
        )
}

fn cloud_script_row(
    app: &Entity<WorkspaceSurface>,
    id: (&'static str, usize),
    summary: &aeris_account_runtime::CloudScriptSummary,
    installed_version: Option<u32>,
    installing_id: Option<&str>,
    theme: &AerisTheme,
) -> AnyElement {
    let any_installing = installing_id.is_some();
    let click_app = app.clone();
    let click_summary = summary.clone();
    let action_btn =
        cloud_script_action_button(app, id, summary, installed_version, installing_id, theme);

    MenuRow::search_result(id, summary.name.clone(), theme)
        .on_click(move |_, _, cx| {
            if !any_installing {
                click_app.update(cx, |surface, surface_cx| {
                    surface.install_cloud_script(click_summary.clone(), surface_cx);
                });
            }
        })
        .trailing(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(cloud_script_tags(summary, theme))
                .child(action_btn),
        )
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
                .rounded(px(f32::from(
                    aeris_design_system::RadiusToken::Df.logical_pixels(),
                )))
                .border_1()
                .border_color(gpui_color(colors.warning))
                .bg(gpui_color(colors.warning_subtle))
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_size(px(12.0))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(gpui_color(colors.text_warning))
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
                .text_color(gpui_color(colors.text_tertiary))
                .child(format!(
                    "Once installation completes, Aeris will automatically compile and load `{}`.",
                    prompt.script_name
                )),
        );

    if let super::workspace_surface::CloudToolchainInstallState::Failed(error) =
        &prompt.install_state
    {
        body = body.child(
            div()
                .p_2p5()
                .rounded(px(f32::from(
                    aeris_design_system::RadiusToken::Df.logical_pixels(),
                )))
                .border_1()
                .border_color(gpui_color(colors.danger))
                .text_size(px(11.0))
                .text_color(gpui_color(colors.text_danger))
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
    let installing = matches!(
        prompt.install_state,
        super::workspace_surface::CloudToolchainInstallState::Installing
    );
    let action_label = if installing {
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
            .disabled(installing)
            .on_click(move |_, _, cx| {
                cancel.update(cx, WorkspaceSurface::dismiss_cloud_toolchain_prompt);
            }),
    )
    .action(
        Button::new("cloud_toolchain_install", theme)
            .variant(ButtonVariant::Accent)
            .icon(header_icon(HugeIcon::Download))
            .label(action_label)
            .disabled(installing)
            .on_click(move |_, _, cx| {
                install.update(
                    cx,
                    WorkspaceSurface::install_rust_toolchain_for_cloud_script,
                );
            }),
    )
    .into_any_element()
}

struct IndicatorMenu<'a> {
    app: &'a Entity<WorkspaceSurface>,
    surface: &'a WorkspaceSurface,
    theme: &'a AerisTheme,
    state: IndicatorDialogState<'a>,
    entries: Vec<IndicatorMenuEntry>,
    templates: Vec<(usize, &'a WorkspaceIndicatorTemplateState)>,
    query_key: String,
}

const SIDEBAR_WIDTH: f32 = 204.0;

impl IndicatorMenu<'_> {
    fn list(&self) -> Div {
        let mut list = chrome_menu_scroll_body();
        let searching = !self.query_key.is_empty();
        let section = self.state.section;
        let colors = self.theme.colors;
        let favorites = self.surface.chart_chrome.indicator_favorites;
        let mut previous_group = None;
        for (index, entry) in self.entries.iter().enumerate() {
            let group = entry.group(favorites);
            let favorite = group == IndicatorMenuGroup::Favorites;
            if searching {
                if previous_group != Some(group) {
                    let heading = match group {
                        IndicatorMenuGroup::Favorites => tr!(chart_menu::FAVORITES),
                        IndicatorMenuGroup::UserScripts => tr!(chart_menu::MY_SCRIPTS),
                        IndicatorMenuGroup::Indicators => tr!(chart_menu::INDICATORS),
                    };
                    list = list.child(chrome_menu_group_heading(heading, &colors));
                }
            } else if !match section {
                IndicatorMenuSection::Favorites => favorite,
                IndicatorMenuSection::MyScripts => {
                    matches!(entry, IndicatorMenuEntry::UserScript { .. })
                }
                IndicatorMenuSection::Technicals => {
                    matches!(entry, IndicatorMenuEntry::Indicator(_))
                }
                IndicatorMenuSection::Community | IndicatorMenuSection::MyTemplates => false,
            } {
                continue;
            }
            previous_group = Some(group);
            list = list.child(indicator_menu_row(self, index, entry, favorite));
        }
        let mut any = previous_group.is_some();
        if searching && !self.templates.is_empty() {
            list = list.child(chrome_menu_group_heading(
                tr!(chart_menu::MY_TEMPLATES),
                &colors,
            ));
        }
        for &(index, template) in &self.templates {
            if searching
                || section == IndicatorMenuSection::MyTemplates
                || (section == IndicatorMenuSection::Favorites && template.favorite)
            {
                any = true;
                list = list.child(indicator_template_row(
                    self.app,
                    self.state.templates,
                    index,
                    template,
                    self.theme,
                ));
            }
        }
        if searching || section == IndicatorMenuSection::Community {
            return self.community(list, any);
        }
        if any { list } else { self.empty(list) }
    }

    fn empty(&self, mut list: Div) -> Div {
        let colors = self.theme.colors;
        let theme = self.theme;
        let app = self.app;
        let state = &self.state;
        match state.section {
            IndicatorMenuSection::Favorites => {
                list = list.child(chrome_menu_empty(
                    "No favorites yet",
                    "Click the star on any indicator, script, or template to pin it here.",
                    &colors,
                ));
            }
            IndicatorMenuSection::MyScripts => {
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
                                .variant(ButtonVariant::Accent)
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
            }
            IndicatorMenuSection::MyTemplates => {
                list = list.child(chrome_menu_empty(
                    "No saved templates",
                    "Save a chart's indicator stack as a template to reuse it here.",
                    &colors,
                ));
            }
            IndicatorMenuSection::Technicals | IndicatorMenuSection::Community => {
                list = list.child(chrome_menu_empty(
                    tr!(chart_menu::NO_MATCHING_INDICATORS),
                    tr!(chart_menu::NO_MATCHING_INDICATORS_HINT),
                    &colors,
                ));
            }
        }
        list
    }

    fn community(&self, mut list: Div, has_local_results: bool) -> Div {
        let surface = self.surface;
        let app = self.app;
        let theme = self.theme;
        let colors = theme.colors;
        let is_searching = !self.query_key.is_empty();
        let query_key = &self.query_key;
        let mut community_scripts = surface
            .scripts
            .community
            .iter()
            .filter(|s| !is_searching || cloud_script_matches_query(s, query_key))
            .peekable();
        let cloud_loading = surface.scripts.loading;
        let cloud_error = surface.scripts.error.as_deref();
        let prefix = if is_searching {
            if community_scripts.peek().is_none() {
                if !has_local_results {
                    list = list.child(chrome_menu_empty(
                        tr!(chart_menu::NO_MATCHING_INDICATORS),
                        tr!(chart_menu::NO_MATCHING_INDICATORS_HINT),
                        &colors,
                    ));
                }
                return list;
            }
            list = list.child(chrome_menu_group_heading("COMMUNITY", &colors));
            "search_community_script"
        } else {
            list = list.child(cloud_catalog_info_strip(app, cloud_loading, theme));
            if let Some(error) = cloud_error {
                list = list.child(chrome_menu_empty(
                    "Could not load Community scripts",
                    error,
                    &colors,
                ));
                return list;
            } else if cloud_loading && community_scripts.peek().is_none() {
                list = list.child(chrome_menu_empty(
                    "Loading Community scripts...",
                    "Fetching the latest open-source scripts published by Aeris users.",
                    &colors,
                ));
                return list;
            } else if community_scripts.peek().is_none() {
                list = list.child(chrome_menu_empty(
                    "No Community scripts published yet",
                    "Publish your first public indicator from the Study Editor to share it here.",
                    &colors,
                ));
                return list;
            }
            "community_script"
        };
        self.cloud_rows(list, prefix, community_scripts)
    }

    fn cloud_rows<'a>(
        &self,
        mut list: Div,
        prefix: &'static str,
        community_scripts: impl Iterator<Item = &'a aeris_account_runtime::CloudScriptSummary>,
    ) -> Div {
        let app = self.app;
        let theme = self.theme;
        let surface = self.surface;
        let installing_id = surface.scripts.installing.as_deref();
        let user_scripts = surface.scripts.local.as_slice();
        let installed_cloud_versions: std::collections::HashMap<&str, u32> = user_scripts
            .iter()
            .filter_map(|m| {
                m.cloud
                    .as_ref()
                    .map(|c| (c.cloud_id.as_str(), c.installed_version))
            })
            .collect();
        for (index, summary) in community_scripts.enumerate() {
            let installed_ver = installed_cloud_versions
                .get(summary.script_id.as_str())
                .copied();
            list = list.child(cloud_script_row(
                app,
                (prefix, index),
                summary,
                installed_ver,
                installing_id,
                theme,
            ));
        }
        list
    }

    fn navigation_item(&self, section: IndicatorMenuSection) -> AnyElement {
        let (id, label, icon, count) = match section {
            IndicatorMenuSection::Community => (
                "ind_nav_community",
                "Community",
                HugeIcon::Download,
                Some(self.surface.scripts.community.len()),
            ),
            IndicatorMenuSection::Favorites => {
                let favorites = self.surface.chart_chrome.indicator_favorites;
                let entries = &self.entries;
                let templates = &self.templates;
                let fav_count = entries
                    .iter()
                    .filter(|e| e.group(favorites) == IndicatorMenuGroup::Favorites)
                    .count()
                    + templates.iter().filter(|(_, t)| t.favorite).count();
                (
                    "ind_nav_favorites",
                    tr!(chart_menu::FAVORITES),
                    HugeIcon::Star,
                    Some(fav_count),
                )
            }
            IndicatorMenuSection::MyScripts => {
                let entries = &self.entries;
                let scripts_count = entries
                    .iter()
                    .filter(|e| matches!(e, IndicatorMenuEntry::UserScript { .. }))
                    .count();
                (
                    "ind_nav_my_scripts",
                    tr!(chart_menu::MY_SCRIPTS),
                    HugeIcon::CodeSquare,
                    Some(scripts_count),
                )
            }
            IndicatorMenuSection::MyTemplates => (
                "ind_nav_my_templates",
                tr!(chart_menu::MY_TEMPLATES),
                HugeIcon::Template,
                Some(self.templates.len()),
            ),
            IndicatorMenuSection::Technicals => {
                ("ind_nav_technicals", "Technicals", HugeIcon::Chart, None)
            }
        };
        sidebar_nav_item(
            SidebarNavItem {
                id,
                label,
                icon,
                count,
                section,
                active: self.query_key.is_empty() && self.state.section == section,
            },
            self.app,
            self.theme,
        )
    }

    fn sidebar(&self) -> Div {
        let app = self.app;
        let theme = self.theme;
        let colors = theme.colors;
        let state = &self.state;
        let body_height = state.extent.list_height;
        let editor_app = app.clone();
        let editor_terminal = state.templates.terminal.clone();
        div()
            .flex_none()
            .w(px(SIDEBAR_WIDTH))
            .h(px(body_height))
            .px_2p5()
            .py_3()
            .flex()
            .flex_col()
            .gap_0p5()
            .border_r_1()
            .border_color(gpui_color(colors.border_divider))
            .child(chrome_menu_group_heading("CLOUD", &colors))
            .child(self.navigation_item(IndicatorMenuSection::Community))
            .child(
                div()
                    .pt_3()
                    .child(chrome_menu_group_heading("PERSONAL", &colors)),
            )
            .child(self.navigation_item(IndicatorMenuSection::Favorites))
            .child(self.navigation_item(IndicatorMenuSection::MyScripts))
            .child(self.navigation_item(IndicatorMenuSection::MyTemplates))
            .child(
                div()
                    .pt_3()
                    .child(chrome_menu_group_heading("BUILT-IN", &colors)),
            )
            .child(self.navigation_item(IndicatorMenuSection::Technicals))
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
            )
    }
}

pub(super) fn indicator_dialog_content(
    app: &Entity<WorkspaceSurface>,
    state: IndicatorDialogState<'_>,
    theme: &AerisTheme,
    cx: &App,
) -> impl IntoElement + use<> {
    let colors = theme.colors;
    let surface = app.read(cx);
    let entries = surface.indicator_menu_entries(cx);
    let query_key = chart_chrome::indicator_search_key(&state.input.read(cx).value());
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
    let menu = IndicatorMenu {
        app,
        surface,
        theme,
        state,
        entries,
        templates,
        query_key,
    };
    let state = &menu.state;
    let list = menu.list();
    let show_sidebar = state.extent.width >= 520.0;
    let list_width = if show_sidebar {
        (state.extent.width - SIDEBAR_WIDTH).max(200.0)
    } else {
        state.extent.width
    };
    let body_height = state.extent.list_height;
    let scroll_extent = ChromeMenuExtent {
        width: list_width,
        list_height: body_height,
    };
    let right_pane = div()
        .flex_1()
        .min_w_0()
        .h(px(body_height))
        .flex()
        .flex_col()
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
                .when(show_sidebar, |el| el.child(menu.sidebar()))
                .child(right_pane),
        )
}

pub(super) const fn native_indicator(kind: chart_chrome::IndicatorKind) -> ChartIndicator {
    match kind {
        chart_chrome::IndicatorKind::Sma => ChartIndicator::Sma,
        chart_chrome::IndicatorKind::Ema => ChartIndicator::Ema,
        chart_chrome::IndicatorKind::Volume => ChartIndicator::Volume,
        chart_chrome::IndicatorKind::VolumeProfile => ChartIndicator::VolumeProfile,
        chart_chrome::IndicatorKind::SessionVolumeProfile => ChartIndicator::SessionVolumeProfile,
    }
}
