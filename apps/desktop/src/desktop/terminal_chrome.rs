use super::app_navigation::app_navigation_button;
use super::platform_menu::account_avatar_button;
use super::*;
use crate::desktop::native_ui::rem_scale::design_rems;
use crate::desktop::native_ui::tooltip::TooltipPlacement;
use aeris_localization::{Text, panels, shell, tr};
use aeris_market_runtime::{MarketSessionPhase, MarketSessionStatus};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum WindowCommand {
    MaximizeOrRestore,
    ToggleFullscreen,
}

impl WindowCommand {
    pub(super) fn execute(self, window: &mut Window) {
        match self {
            Self::MaximizeOrRestore if window.is_fullscreen() => window.toggle_fullscreen(),
            Self::MaximizeOrRestore => window.zoom_window(),
            Self::ToggleFullscreen => window.toggle_fullscreen(),
        }
    }
}

/// The watchlist row a step lands on, wrapping at both ends. A chart showing a symbol that is
/// not in the watchlist starts from the first row going forward and the last going back.
pub(super) fn watchlist_step(current: Option<usize>, len: usize, forward: bool) -> Option<usize> {
    if len == 0 {
        return None;
    }
    Some(match (current, forward) {
        (Some(index), true) => (index + 1) % len,
        (Some(index), false) => (index + len - 1) % len,
        (None, true) => 0,
        (None, false) => len - 1,
    })
}

/// The watchlist row an Up or Down press lands on: the neighboring row, stopping at either end
/// instead of wrapping. A chart showing a symbol that is not in the watchlist starts from the
/// first row going down and the last going up.
pub(super) fn watchlist_arrow_step(
    current: Option<usize>,
    len: usize,
    forward: bool,
) -> Option<usize> {
    if len == 0 {
        return None;
    }
    match (current, forward) {
        (Some(index), true) => Some(index + 1).filter(|next| *next < len),
        (Some(index), false) => index.checked_sub(1),
        (None, true) => Some(0),
        (None, false) => Some(len - 1),
    }
}

pub(super) fn fullscreen_escape_command(key: &str, is_fullscreen: bool) -> Option<WindowCommand> {
    if key.eq_ignore_ascii_case("escape") && is_fullscreen {
        return Some(WindowCommand::ToggleFullscreen);
    }
    None
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum CaptionPlatform {
    Windows,
    Linux,
    MacOs,
    Other,
}

pub(super) const fn current_caption_platform() -> CaptionPlatform {
    if cfg!(target_os = "windows") {
        CaptionPlatform::Windows
    } else if cfg!(target_os = "linux") {
        CaptionPlatform::Linux
    } else if cfg!(target_os = "macos") {
        CaptionPlatform::MacOs
    } else {
        CaptionPlatform::Other
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum CaptionPointerOwner {
    Native,
    Application,
    System,
}

pub(super) const fn caption_pointer_owner(platform: CaptionPlatform) -> CaptionPointerOwner {
    match platform {
        CaptionPlatform::Windows => CaptionPointerOwner::Native,
        CaptionPlatform::Linux | CaptionPlatform::Other => CaptionPointerOwner::Application,
        CaptionPlatform::MacOs => CaptionPointerOwner::System,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum CaptionCommand {
    Minimize,
    MaximizeOrRestore,
    Close,
}

impl CaptionCommand {
    const fn window_control_area(self) -> WindowControlArea {
        match self {
            Self::Minimize => WindowControlArea::Min,
            Self::MaximizeOrRestore => WindowControlArea::Max,
            Self::Close => WindowControlArea::Close,
        }
    }

    fn execute(self, terminal: Option<&Entity<TerminalApp>>, window: &mut Window, cx: &mut App) {
        match self {
            Self::Minimize => window.minimize_window(),
            Self::MaximizeOrRestore => window.zoom_window(),
            Self::Close if terminal.is_some() => {
                let Some(terminal) = terminal else {
                    return;
                };
                terminal.update(cx, |terminal, terminal_cx| {
                    terminal.close_window(&CloseWindow, window, terminal_cx);
                });
            }
            Self::Close => window.remove_window(),
        }
    }
}

pub(super) fn caption_keyboard_activates(key: &str) -> bool {
    matches!(key, "enter" | "space")
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum WindowMoveGestureEvent {
    Press,
    Move { left_pressed: bool },
    Cancel,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct WindowMoveGestureTransition {
    pub(super) pending: bool,
    pub(super) start_move: bool,
}

pub(super) const fn window_move_gesture_transition(
    pending: bool,
    event: WindowMoveGestureEvent,
) -> WindowMoveGestureTransition {
    match event {
        WindowMoveGestureEvent::Press => WindowMoveGestureTransition {
            pending: true,
            start_move: false,
        },
        WindowMoveGestureEvent::Move { left_pressed: true } if pending => {
            WindowMoveGestureTransition {
                pending: false,
                start_move: true,
            }
        }
        WindowMoveGestureEvent::Move { .. } | WindowMoveGestureEvent::Cancel => {
            WindowMoveGestureTransition {
                pending: false,
                start_move: false,
            }
        }
    }
}

/// The window-owned menus the header shows beside the pane's own controls.
pub(super) struct HeaderMenus {
    pub(super) indicator_templates: AnyElement,
    pub(super) layout: AnyElement,
}

pub(super) fn terminal_header(
    app: &Entity<WorkspaceSurface>,
    state: HeaderState,
    menus: HeaderMenus,
) -> impl IntoElement + use<> {
    let theme = state.theme;
    let controls = header_controls(app, state, menus);
    let dismiss = app.clone();
    div()
        .id("terminal_header")
        .debug_selector(|| "terminal_header".into())
        // The chart overlay scrim begins below the header. Controls consume their
        // own clicks, so a click reaching this row is on unoccupied header space.
        .on_click(move |_, window, cx| {
            dismiss.update(cx, |surface, cx| surface.close_chrome_overlay(window, cx));
        })
        .w_full()
        .h(px(theme.dimensions.app_header_height))
        .flex()
        .items_center()
        .bg(gpui_color(theme.colors.surface_primary))
        .child(header_brand(&theme))
        .child(div().h_full().min_w_0().flex_1().pr_3().child(controls))
}

fn header_brand(theme: &AerisTheme) -> Stateful<Div> {
    div()
        .id("aeris_header_brand")
        .h_full()
        .flex_none()
        .flex()
        .items_center()
        .gap_2()
        .pl_2()
        .pr_3()
        .child(brand_logo_sized(px(32.0)))
        .child(
            div()
                .text_sm()
                .font_family(aeris_design_system::brand_font_family())
                .font_weight(gpui::FontWeight(400.0))
                .text_color(gpui_color(theme.colors.text_primary))
                .child("Aeris"),
        )
}

#[derive(Clone, Copy)]
pub(super) struct WorkspaceTabBarState<'a> {
    pub(super) reserved_width: Pixels,
    pub(super) workspaces: &'a [WorkspaceTab],
    /// Whether each workspace's layout has unsaved changes, in workspace order.
    pub(super) unsaved: &'a [bool],
    /// The "New tab" placeholder when there is one: whether its start page is shown.
    pub(super) start_page: Option<bool>,
    pub(super) market_summaries: &'a BTreeMap<MarketSummaryKey, MarketSummaryEntry>,
    pub(super) active: usize,
    pub(super) enabled: bool,
    pub(super) error: Option<&'a str>,
    pub(super) workspace_drag: Option<WorkspaceDragState>,
    pub(super) app_view: super::market_screener::AppView,
    pub(super) account: Option<&'a aeris_desktop::account::DesktopAccount>,
    pub(super) update_prompt: Option<super::platform_menu::UpdatePrompt>,
    pub(super) theme: AerisTheme,
}

pub(super) fn workspace_window_drag_region(
    region: Stateful<Div>,
    terminal: &Entity<TerminalApp>,
) -> Stateful<Div> {
    if current_caption_platform() == CaptionPlatform::Windows {
        return region.window_control_area(WindowControlArea::Drag);
    }

    let press_terminal = terminal.clone();
    let move_terminal = terminal.clone();
    let release_terminal = terminal.clone();
    region
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            press_terminal.update(cx, |terminal, _| {
                terminal.handle_window_move_gesture(WindowMoveGestureEvent::Press, window);
            });
        })
        .on_mouse_move(move |event, window, cx| {
            move_terminal.update(cx, |terminal, _| {
                terminal.handle_window_move_gesture(
                    WindowMoveGestureEvent::Move {
                        left_pressed: event.pressed_button == Some(MouseButton::Left),
                    },
                    window,
                );
            });
        })
        .on_mouse_up(MouseButton::Left, move |_, window, cx| {
            release_terminal.update(cx, |terminal, _| {
                terminal.handle_window_move_gesture(WindowMoveGestureEvent::Cancel, window);
            });
        })
        .on_click(|event, window, _| {
            if event.click_count() > 1 {
                if current_caption_platform() == CaptionPlatform::MacOs {
                    window.titlebar_double_click();
                } else {
                    window.zoom_window();
                }
            }
        })
        .when(
            current_caption_platform() == CaptionPlatform::Linux,
            |region| {
                region.on_mouse_down(MouseButton::Right, |event, window, _| {
                    if window.window_controls().window_menu {
                        window.show_window_menu(event.position);
                    }
                })
            },
        )
}

/// The title bar's `surface-secondary` fill resolved over the window's `surface`. Dark
/// `surface-secondary` is a translucent tint, and the bar's tabs and caption controls derive
/// their resting and hover fills from it, so they need the opaque colour actually on screen.
pub(super) fn title_bar_fill(theme: &AerisTheme) -> ThemeColor {
    theme
        .colors
        .surface_secondary
        .over(theme.colors.surface_primary)
}

const CAPTION_BUTTON_WIDTH: f32 = 46.0;
const MIN_DRAG_WIDTH: f32 = 12.0;

// Measure the space left by the actual profile, localized page selector and
// platform window controls. The drag region takes all spare width after the tabs.
fn title_bar_content(terminal: &Entity<TerminalApp>, previous: Pixels) -> Div {
    let owner = terminal.clone();
    div()
        .h_full()
        .min_w_0()
        .flex_1()
        .flex()
        .items_center()
        .overflow_x_hidden()
        .on_children_prepainted(move |bounds, window, cx| {
            let [_, tabs, drag] = bounds.as_slice() else {
                return;
            };
            let reserved =
                (window.viewport_size().width - drag.right() + tabs.left() + px(MIN_DRAG_WIDTH))
                    .ceil();
            if reserved == previous {
                return;
            }
            owner.update(cx, |app, cx| {
                app.tabs.reserved_width = reserved;
                cx.notify();
            });
        })
}

pub(super) fn workspace_title_bar(
    terminal: &Entity<TerminalApp>,
    state: &WorkspaceTabBarState<'_>,
    window: &Window,
    cx: &App,
) -> impl IntoElement + use<> {
    let tabs = workspace_tab_strip(terminal, state, window, cx);
    let theme = state.theme;
    let drag_region = workspace_window_drag_region(
        div()
            .id("workspace_window_drag_region")
            .h_full()
            .min_w(px(MIN_DRAG_WIDTH))
            .flex_1(),
        terminal,
    );
    let account = state
        .account
        .map_or_else(aeris_desktop::account::unavailable_menu_state, |account| {
            account.menu_state()
        });
    let profile_region = div()
        .id("workspace_profile_region")
        .h_full()
        .flex_none()
        .flex()
        .items_center()
        .pl_4()
        .pr_1()
        .gap_2()
        .child(account_avatar_button(
            terminal,
            &account,
            state.update_prompt,
            &theme,
        ))
        .child(app_navigation_button(terminal, state.app_view, &theme));
    div()
        .relative()
        .w_full()
        .h(px(WORKSPACE_TITLE_BAR_HEIGHT))
        .flex_none()
        .flex()
        .items_center()
        .bg(gpui_color(title_bar_fill(&theme)))
        .when(cfg!(target_os = "macos"), |bar| bar.pl(px(80.0)))
        .child(
            div()
                .absolute()
                .left_0()
                .right_0()
                .bottom_0()
                .h(platform_border_width(&theme))
                .bg(gpui_color(theme.colors.border_primary)),
        )
        .child(
            title_bar_content(terminal, state.reserved_width)
                .child(profile_region)
                .child(tabs)
                .child(drag_region),
        )
        .child(workspace_window_controls(terminal, window, &theme))
}

#[derive(Clone, Copy)]
struct CaptionControlSpec {
    id: &'static str,
    icon: HugeIcon,
    label: &'static str,
    command: CaptionCommand,
    close: bool,
}

fn workspace_caption_control(
    terminal: Option<&Entity<TerminalApp>>,
    spec: CaptionControlSpec,
    pointer_owner: CaptionPointerOwner,
    theme: &AerisTheme,
) -> Stateful<Div> {
    let CaptionControlSpec {
        id,
        icon,
        label,
        command,
        close,
    } = spec;
    let colors = theme.colors;
    let hover_fill = colors.hover_bg_secondary;
    let focus_border = platform_border_width(theme);
    let control = div()
        .id(id)
        .w(px(CAPTION_BUTTON_WIDTH))
        .h_full()
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .text_color(gpui_color(colors.text_secondary))
        .hover(move |control| {
            if close {
                control
                    .bg(gpui_color(colors.danger))
                    .text_color(gpui_color(colors.danger_foreground))
            } else {
                control.bg(gpui_color(hover_fill))
            }
        })
        .child(header_icon(icon).small());

    match pointer_owner {
        CaptionPointerOwner::Native => control
            .occlude()
            .window_control_area(command.window_control_area()),
        CaptionPointerOwner::Application => {
            let pointer_terminal = terminal.cloned();
            let key_terminal = terminal.cloned();
            control
                .role(Role::Button)
                .aria_label(label)
                .tab_index(0)
                .focus_visible(move |control| {
                    control
                        .border(focus_border)
                        .border_color(gpui_color(colors.ring_primary))
                })
                .on_key_down(move |event, window, cx| {
                    if caption_keyboard_activates(event.keystroke.key.as_str()) {
                        command.execute(key_terminal.as_ref(), window, cx);
                        cx.stop_propagation();
                    }
                })
                .on_mouse_down(MouseButton::Left, |_, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                })
                .on_click(move |_, window, cx| {
                    command.execute(pointer_terminal.as_ref(), window, cx);
                    cx.stop_propagation();
                })
        }
        CaptionPointerOwner::System => control,
    }
}

#[cfg(target_family = "wasm")]
pub(super) fn workspace_window_controls(
    _terminal: &Entity<TerminalApp>,
    _window: &Window,
    _theme: &AerisTheme,
) -> Div {
    div().h_full()
}

#[cfg(not(target_family = "wasm"))]
pub(super) fn workspace_window_controls(
    terminal: &Entity<TerminalApp>,
    window: &Window,
    theme: &AerisTheme,
) -> Div {
    let pointer_owner = caption_pointer_owner(current_caption_platform());
    if pointer_owner == CaptionPointerOwner::System {
        return div().h_full();
    }
    let supported = window.window_controls();
    let minimize = workspace_caption_control(
        Some(terminal),
        CaptionControlSpec {
            id: "workspace_window_minimize",
            icon: HugeIcon::WindowMinimize,
            label: tr!(shell::CMD_MINIMIZE_WINDOW),
            command: CaptionCommand::Minimize,
            close: false,
        },
        pointer_owner,
        theme,
    );
    let maximize = workspace_caption_control(
        Some(terminal),
        CaptionControlSpec {
            id: "workspace_window_maximize",
            icon: if window.is_maximized() {
                HugeIcon::WindowRestore
            } else {
                HugeIcon::WindowMaximize
            },
            label: if window.is_maximized() {
                tr!(shell::CAPTION_RESTORE)
            } else {
                tr!(shell::CAPTION_MAXIMIZE)
            },
            command: CaptionCommand::MaximizeOrRestore,
            close: false,
        },
        pointer_owner,
        theme,
    );
    let close = workspace_caption_control(
        Some(terminal),
        CaptionControlSpec {
            id: "workspace_window_close",
            icon: HugeIcon::WindowClose,
            label: tr!(shell::CMD_CLOSE_WINDOW),
            command: CaptionCommand::Close,
            close: true,
        },
        pointer_owner,
        theme,
    );
    div()
        .h_full()
        .flex_none()
        .flex()
        .items_center()
        .tab_group()
        .children(supported.minimize.then_some(minimize))
        .children(supported.maximize.then_some(maximize))
        .child(close)
}

/// Feed health plus, once live, the selected product's market session for the header dot.
fn header_connection_presentation(state: &HeaderState) -> ConnectionPresentation {
    connection_presentation(
        state.provider,
        state.connection_state,
        state.transport_rtt_nanos,
    )
    .with_market(
        state.connection_state == FeedConnectionState::Streaming,
        state.market_session.as_ref(),
        &state.time_zone_id,
        state.now_unix_nanos,
    )
}

pub(super) fn header_controls(
    app: &Entity<WorkspaceSurface>,
    state: HeaderState,
    menus: HeaderMenus,
) -> impl IntoElement {
    // Give the global controls an explicit, non-shrinking track. GPUI cannot
    // infer a stable intrinsic width for this mixed Button/avatar group, which
    // previously let the flex item collapse to zero even on wide windows.
    let connection = header_connection_presentation(&state);
    let timeframe_strip = timeframe_strip(app, &state);
    let instrument = InstrumentSelectorState {
        label: state.instrument_label,
        message: String::new(),
        instruments: state.instruments,
        input: state.symbol_input,
        availability: InstrumentSelectorAvailability {
            selection_pending: state.pending.symbol_selection,
            enabled: state.controls.enabled(HeaderControls::INSTRUMENT),
        },
        provider: state.provider,
        scope: SymbolSearchScope::All,
        menu: InstrumentSelectorMenu {
            keyboard_selection: 0,
            keyboard_active: false,
        },
        scroll: state.instrument_scroll,
        target: SymbolSelectionTarget::Chart,
        // The header trigger never renders the menu body that uses these.
        connect_provider: None,
        provider_menu_open: false,
        flyout_provider: None,
        learned_exchanges: Vec::new(),
        search_categories: aeris_market_runtime::InstrumentSearchCategories::ALL,
    };
    let accounts = accounts_selector(app.clone(), state.account_label, &state.theme);
    let time_zone = time_zone_selector(
        app.clone(),
        state.time_zone_clock,
        &state.time_zone_id,
        &state.theme,
    );
    header_track()
        .child(
            market_controls(app, connection, &instrument, timeframe_strip, &state.theme)
                .child(chart_type_selector(
                    app.clone(),
                    state.chart_type,
                    state.controls.enabled(HeaderControls::CHART_TYPE),
                    &state.theme,
                ))
                .child(header_divider(&state.theme))
                .child(indicator_controls(
                    app,
                    state.indicator_input,
                    state.controls.enabled(HeaderControls::INDICATOR),
                    menus.indicator_templates,
                    &state.theme,
                ))
                .child(header_divider(&state.theme))
                .children(history_controls(app, state.chart_history, &state.theme))
                .child(header_divider(&state.theme))
                .child(super::bar_replay::bar_replay_header_control(
                    app,
                    state.bar_replay_phase,
                    state.controls.enabled(HeaderControls::CHART_TYPE) && !state.recording_replay,
                    &state.theme,
                )),
        )
        .child(menus.layout)
        .child(accounts)
        .child(time_zone)
}
fn header_track() -> Div {
    div()
        .gap_1()
        .w_full()
        .h_full()
        .min_w_0()
        .flex_1()
        .flex()
        .items_center()
}
fn market_controls(
    app: &Entity<WorkspaceSurface>,
    connection: ConnectionPresentation,
    instrument: &InstrumentSelectorState,
    timeframe_strip: Div,
    theme: &AerisTheme,
) -> Div {
    div()
        .h_full()
        .min_w_0()
        .flex_1()
        .flex()
        .items_center()
        .gap_2()
        .overflow_x_hidden()
        .child(connection_status_indicator(connection, theme))
        .child(instrument_selector(app.clone(), instrument, theme))
        .child(header_divider(theme))
        .child(timeframe_strip)
        .child(header_divider(theme))
}
fn history_controls(
    app: &Entity<WorkspaceSurface>,
    history: ChartHistoryState,
    theme: &AerisTheme,
) -> impl Iterator<Item = AnyElement> + use<> {
    let app = app.clone();
    let undo = chart_history_control(app.clone(), ChartHistoryControl::Undo, history, theme);
    let redo = chart_history_control(app, ChartHistoryControl::Redo, history, theme);
    [undo.into_any_element(), redo.into_any_element()].into_iter()
}
fn indicator_controls(
    app: &Entity<WorkspaceSurface>,
    input: Entity<InputState>,
    enabled: bool,
    templates: AnyElement,
    theme: &AerisTheme,
) -> Div {
    div()
        .flex_none()
        .flex()
        .items_center()
        .child(indicator_selector(app.clone(), input, enabled, theme))
        .child(templates)
}

/// The vertical rule between the header's chart control groups.
fn header_divider(theme: &AerisTheme) -> Div {
    div()
        .flex_none()
        .w(px(theme.dimensions.border_width))
        .h(px(HEADER_DIVIDER_HEIGHT))
        .bg(gpui_color(theme.colors.border_primary))
}

/// Attribution follows the provider's held session, including recovery.
pub(super) fn attribution_for_session(
    presentations: &[aeris_market_runtime::ProviderPresentationDescriptor],
    provider: ProviderId,
    state: FeedConnectionState,
) -> Option<aeris_market_runtime::ProviderAttribution> {
    if !matches!(
        state,
        FeedConnectionState::Authenticating
            | FeedConnectionState::Streaming
            | FeedConnectionState::Recovering
    ) {
        return None;
    }
    presentations
        .iter()
        .find(|presentation| presentation.id == provider.id())
        .and_then(|presentation| presentation.attribution)
}

/// Draws an attribution mark from the artwork pre-rendered for the window's density, at
/// that artwork's own pixel size, so the GPU never resamples it.
#[derive(IntoElement)]
pub(super) struct AttributionMarkImage {
    pub(super) mark: assets::AttributionMark,
    pub(super) mode: aeris_design_system::ThemeMode,
}

impl RenderOnce for AttributionMarkImage {
    fn render(self, window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let density = assets::MarkDensity::for_scale(window.scale_factor());
        img(self.mark.path(self.mode, density))
            .flex_none()
            .w(px(self.mark.width(self.mode)))
            .h(px(assets::AttributionMark::HEIGHT))
            .object_fit(ObjectFit::Fill)
    }
}

/// The bottom panel carries the provider's mark paired with its market-data attribution text;
/// additional notices stay in About.
pub(super) fn provider_attribution(
    attribution: aeris_market_runtime::ProviderAttribution,
    theme: &AerisTheme,
) -> impl IntoElement + use<> {
    let logo = assets::ExchangeLogo::for_logo_key(attribution.market_data_logo_key);
    let text_color = gpui_color(theme.colors.text_secondary);
    div()
        .id("provider_attribution")
        .h_full()
        .flex_none()
        .flex()
        .items_center()
        .gap_1p5()
        .px_2()
        .children(logo.map(|logo| {
            if logo.is_raster() {
                gpui::img(logo.path())
                    .flex_none()
                    .size(px(14.0))
                    .object_fit(ObjectFit::Contain)
                    .into_any_element()
            } else {
                ColoredSvgMark {
                    path: logo.path(),
                    size: px(14.0),
                }
                .into_any_element()
            }
        }))
        .child(
            div()
                .text_xs()
                .text_color(text_color)
                .child(attribution.market_data_label),
        )
}

/// A `ButtonSize::Default` toggle (28 px) with 4 px of rail on each side.
pub(super) const PANEL_SIDEBAR_WIDTH: f32 = 36.0;

/// What the panel sidebar shows for the active workspace surface.
#[derive(Clone, Copy)]
pub(super) struct PanelSidebarState {
    pub(super) side_panels: SidePanelVisibility,
    pub(super) study_editor_open: bool,
    /// Order book, order entry and Time & Sales need a selected market.
    pub(super) market_selected: bool,
    /// Announcements the notifications bell marks as unread.
    pub(super) unread_notifications: usize,
}

impl PanelSidebarState {
    pub(super) fn of(
        surface: &WorkspaceSurface,
        study_editor_open: bool,
        unread_notifications: usize,
    ) -> Self {
        Self {
            side_panels: surface.chrome.side_panels(),
            study_editor_open,
            market_selected: surface.has_market_selection(),
            unread_notifications,
        }
    }
}

/// Icon-only toggles for the market panels on the workspace's right edge, mirroring the
/// drawing sidebar on the left so the header keeps only chart controls, with the
/// notifications bell at the bottom.
pub(super) fn panel_sidebar(
    terminal: &Entity<TerminalApp>,
    app: &Entity<WorkspaceSurface>,
    state: PanelSidebarState,
    theme: &AerisTheme,
) -> impl IntoElement + use<> {
    let colors = theme.colors;
    let side_panel = |panel: SidePanel| {
        side_panel_toggle(
            app.clone(),
            theme,
            panel,
            !panel.requires_market() || state.market_selected,
            state.side_panels.contains(panel),
        )
    };
    let editor_terminal = terminal.clone();
    let study_editor_toggle = Button::new("study_editor_rail_toggle", theme)
        .variant(ButtonVariant::Ghost)
        .button_size(ButtonSize::Default)
        .icon(header_icon(HugeIcon::CodeSquare))
        .aria_label(tr!(panels::STUDY_EDITOR))
        .tooltip(
            TooltipSpec::new(tr!(panels::STUDY_EDITOR), theme)
                .show_delay(TOOLTIP_OPEN_DELAY)
                .placement(TooltipPlacement::Left),
        )
        .text_toggle()
        .selected(state.study_editor_open)
        .on_click(move |_, window, cx| {
            editor_terminal.update(cx, |terminal, terminal_cx| {
                terminal.toggle_study_editor_panel(window, terminal_cx);
            });
        });
    div()
        .flex_none()
        .h_full()
        .w(px(PANEL_SIDEBAR_WIDTH))
        .flex()
        .flex_col()
        .items_center()
        .gap_1()
        .py_2()
        .relative()
        .bg(gpui_color(colors.surface_primary))
        .child(side_panel(SidePanel::Watchlist))
        .child(side_panel(SidePanel::OrderBook))
        .child(side_panel(SidePanel::OrderEntry))
        .child(side_panel(SidePanel::TimeSales))
        .child(div().flex_1())
        .child(study_editor_toggle)
        .child(notifications_bell(
            terminal,
            state.unread_notifications,
            theme,
        ))
        .children(panel_corners(
            theme,
            PanelEdges::INNER.with(PanelEdges::RIGHT, false),
        ))
}

/// Opens the notifications popover; a dot marks announcements not yet seen.
fn notifications_bell(
    terminal: &Entity<TerminalApp>,
    unread: usize,
    theme: &AerisTheme,
) -> impl IntoElement + use<> {
    let colors = theme.colors;
    let toggle = terminal.clone();
    div()
        .relative()
        .flex_none()
        .child(
            Button::new("notifications_bell", theme)
                .variant(ButtonVariant::Ghost)
                .button_size(ButtonSize::Default)
                .icon(header_icon(HugeIcon::Notification))
                .aria_label(tr!(panels::NOTIFICATIONS))
                .tooltip(
                    TooltipSpec::new(tr!(panels::NOTIFICATIONS), theme)
                        .show_delay(TOOLTIP_OPEN_DELAY)
                        .placement(TooltipPlacement::Left),
                )
                .on_click(move |event, _, cx| {
                    let anchor = event.position();
                    toggle.update(cx, |terminal, terminal_cx| {
                        terminal.toggle_notifications_at(anchor, terminal_cx);
                    });
                }),
        )
        .when(unread > 0, |bell| {
            bell.child(
                div()
                    .debug_selector(|| "notifications_unread_dot".into())
                    .absolute()
                    .top(px(3.0))
                    .right(px(3.0))
                    .size(px(8.0))
                    .rounded_full()
                    .border(px(theme.dimensions.border_width))
                    .border_color(gpui_color(colors.surface_primary))
                    .bg(gpui_color(colors.primary)),
            )
        })
}

fn side_panel_toggle(
    app: Entity<WorkspaceSurface>,
    theme: &AerisTheme,
    panel: SidePanel,
    enabled: bool,
    selected: bool,
) -> AnyElement {
    let (id, icon, toggle, command_id) = match panel {
        SidePanel::OrderBook => (
            "order_book_toggle",
            HugeIcon::OrderBook,
            WorkspaceSurface::toggle_order_book
                as fn(&mut WorkspaceSurface, &mut Context<WorkspaceSurface>),
            aeris_desktop::command_registry::CommandId::ToggleOrderBook,
        ),
        SidePanel::OrderEntry => (
            "order_entry_toggle",
            HugeIcon::OrderEntry,
            WorkspaceSurface::toggle_order_entry
                as fn(&mut WorkspaceSurface, &mut Context<WorkspaceSurface>),
            aeris_desktop::command_registry::CommandId::ToggleOrderEntry,
        ),
        SidePanel::TimeSales => (
            "time_sales_toggle",
            HugeIcon::TimeSales,
            WorkspaceSurface::toggle_time_sales
                as fn(&mut WorkspaceSurface, &mut Context<WorkspaceSurface>),
            aeris_desktop::command_registry::CommandId::ToggleTimeSales,
        ),
        SidePanel::Watchlist => (
            "watchlist_toggle",
            HugeIcon::Watchlist,
            WorkspaceSurface::toggle_watchlist
                as fn(&mut WorkspaceSurface, &mut Context<WorkspaceSurface>),
            aeris_desktop::command_registry::CommandId::ToggleWatchlist,
        ),
    };
    let command = aeris_desktop::command_registry::command(command_id);
    sidebar_toggle(
        &PanelToggleState {
            id,
            icon,
            enabled,
            selected,
            tooltip: tr!(command.title),
            toggle,
        },
        theme,
        app,
    )
}

/// An icon-only panel toggle; the command title is its tooltip and accessible name.
fn sidebar_toggle(
    state: &PanelToggleState,
    theme: &AerisTheme,
    app: Entity<WorkspaceSurface>,
) -> AnyElement {
    let toggle = state.toggle;
    Button::new(state.id, theme)
        .variant(ButtonVariant::Ghost)
        .button_size(ButtonSize::Default)
        .icon(header_icon(state.icon))
        .aria_label(state.tooltip)
        .tooltip(
            TooltipSpec::new(state.tooltip, theme)
                .show_delay(TOOLTIP_OPEN_DELAY)
                .placement(TooltipPlacement::Left),
        )
        .text_toggle()
        .selected(state.selected)
        .disabled(!state.enabled)
        .on_click(move |_, _, cx| {
            app.update(cx, toggle);
        })
        .into_any_element()
}

pub(super) fn connection_status_indicator(
    presentation: ConnectionPresentation,
    theme: &AerisTheme,
) -> impl IntoElement + use<> {
    let dot_color = (presentation.color)(theme);
    let pill_bg = (presentation.pill_bg)(theme);
    let pill_text = (presentation.pill_text)(theme);
    let pill_label = SharedString::from(presentation.pill_label);
    let tooltip = connection_tooltip(presentation, theme);
    with_tooltip(
        ("connection_status", usize::MAX),
        div()
            .id("connection_status_dot")
            .h(px(20.0))
            .px(px(7.0))
            .flex_none()
            .rounded_full()
            .bg(gpui_color(pill_bg))
            .flex()
            .items_center()
            .gap(px(5.0))
            .child(
                div()
                    .size(px(6.0))
                    .flex_none()
                    .rounded_full()
                    .bg(gpui_color(dot_color)),
            )
            .child(
                div()
                    .text_size(px(11.0))
                    .line_height(px(14.0))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(gpui_color(pill_text))
                    .child(pill_label),
            ),
        &tooltip,
    )
}
fn connection_headline(presentation: &ConnectionPresentation, theme: &AerisTheme) -> Div {
    let headline = SharedString::from(presentation.headline);
    let countdown_summary = presentation
        .countdown_summary
        .clone()
        .map(SharedString::from);
    let dot_color = (presentation.color)(theme);
    let halo_color = (presentation.pill_bg)(theme);
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .size(px(14.0))
                        .flex_none()
                        .rounded_full()
                        .bg(gpui_color(halo_color))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(div().size(px(6.0)).rounded_full().bg(gpui_color(dot_color))),
                )
                .child(
                    div()
                        .text_sm()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child(headline),
                ),
        )
        .when_some(countdown_summary, |col, summary| {
            col.child(div().text_xs().child(summary))
        })
}
fn connection_tooltip(presentation: ConnectionPresentation, theme: &AerisTheme) -> TooltipSpec {
    TooltipSpec::rich(
        move |theme| {
            let feed_dot_color = (presentation.feed_color)(theme);
            div()
                .w(px(268.0))
                .flex()
                .flex_col()
                .gap_2()
                .child(connection_headline(&presentation, theme))
                // Visual segmented session timeline bar with current-time marker
                .when_some(presentation.timeline.clone(), |col, bar| {
                    col.child(session_timeline_element(&bar, theme))
                })
                // Divider before provider/latency telemetry
                .child(
                    div()
                        .w_full()
                        .h(px(1.0))
                        .bg(gpui_color(theme.colors.border_primary)),
                )
                // Provider, transport status, RTT latency, and session details
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(connection_tooltip_row(
                            tr!(shell::CONNECTION_PROVIDER),
                            presentation.provider.into(),
                            false,
                        ))
                        .child(connection_tooltip_status_row(
                            tr!(shell::CONNECTION_STATUS),
                            presentation.status.into(),
                            feed_dot_color,
                        ))
                        .child(connection_tooltip_row(
                            tr!(shell::CONNECTION_LATENCY),
                            presentation.latency.clone().into(),
                            true,
                        ))
                        .children(presentation.market_rows.iter().map(|(label, value)| {
                            connection_tooltip_row(label, value.clone().into(), false)
                        })),
                )
                .into_any_element()
        },
        theme,
    )
    .show_delay(TOOLTIP_OPEN_DELAY)
}

fn session_timeline_element(
    timeline: &SessionTimelineView,
    theme: &AerisTheme,
) -> impl IntoElement + use<> {
    let start_label = SharedString::from(timeline.start_label.clone());
    let end_label = SharedString::from(timeline.end_label.clone());
    let time_zone = SharedString::from(timeline.time_zone.clone());
    let time_label = |label: SharedString| div().map(numeric_text).text_size(px(10.0)).child(label);
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .relative()
                .w_full()
                .h(px(12.0))
                .flex()
                .items_center()
                .child(
                    div()
                        .w_full()
                        .h(px(5.0))
                        .flex()
                        .items_center()
                        .gap(px(2.0))
                        .children(timeline.segments.iter().map(|&(width_frac, tone)| {
                            div()
                                .h_full()
                                .w(relative(width_frac))
                                .rounded_full()
                                .bg(gpui_color(tone.color(theme)))
                        })),
                )
                .when_some(timeline.marker_ratio, |bar, ratio| {
                    bar.child(
                        div()
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .left(relative(ratio.clamp(0.0, 0.99)))
                            .w(px(2.0))
                            .rounded_full()
                            .bg(gpui_color(theme.colors.text_primary)),
                    )
                }),
        )
        .child(
            div()
                .w_full()
                .flex()
                .items_center()
                .justify_between()
                .child(time_label(start_label))
                .child(div().text_size(px(10.0)).child(time_zone))
                .child(time_label(end_label)),
        )
}

fn connection_tooltip_status_row(
    label: &'static str,
    value: SharedString,
    dot_color: ThemeColor,
) -> impl IntoElement + use<> {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap_4()
        .child(div().text_xs().child(label))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(5.0))
                .child(
                    div()
                        .size(px(6.0))
                        .flex_none()
                        .rounded_full()
                        .bg(gpui_color(dot_color)),
                )
                .child(div().text_xs().child(value)),
        )
}

fn connection_tooltip_row(
    label: &'static str,
    value: SharedString,
    numeric: bool,
) -> impl IntoElement + use<> {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap_4()
        .child(div().text_xs().child(label))
        .child(div().when(numeric, numeric_text).text_xs().child(value))
}

#[derive(Clone)]
struct PanelToggleState {
    id: &'static str,
    icon: HugeIcon,
    enabled: bool,
    selected: bool,
    tooltip: &'static str,
    toggle: fn(&mut WorkspaceSurface, &mut Context<WorkspaceSurface>),
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum ChartHistoryControl {
    Undo,
    Redo,
}

impl ChartHistoryControl {
    pub(super) const fn id(self) -> &'static str {
        match self {
            Self::Undo => "chart_undo",
            Self::Redo => "chart_redo",
        }
    }

    const fn tooltip(self) -> Text {
        match self {
            Self::Undo => shell::UNDO,
            Self::Redo => shell::REDO,
        }
    }

    pub(super) const fn icon(self) -> HugeIcon {
        match self {
            Self::Undo => HugeIcon::Undo,
            Self::Redo => HugeIcon::Redo,
        }
    }

    pub(super) const fn enabled(self, history: ChartHistoryState) -> bool {
        match self {
            Self::Undo => history.can_undo,
            Self::Redo => history.can_redo,
        }
    }

    const fn step(self) -> fn(&mut WorkspaceSurface, &mut Context<WorkspaceSurface>) {
        match self {
            Self::Undo => WorkspaceSurface::undo_chart_edit,
            Self::Redo => WorkspaceSurface::redo_chart_edit,
        }
    }
}

/// Steps the active chart's undo history (drawings and indicators) from the header toolbar. The
/// control greys out when its side of the history is empty, so the header never offers an edit
/// the chart cannot make.
fn chart_history_control(
    app: Entity<WorkspaceSurface>,
    control: ChartHistoryControl,
    history: ChartHistoryState,
    theme: &AerisTheme,
) -> impl IntoElement + use<> {
    let step = control.step();
    Button::new(control.id(), theme)
        .variant(ButtonVariant::Ghost)
        .button_size(ButtonSize::Lg)
        .icon(header_icon(control.icon()))
        .aria_label(tr!(control.tooltip()))
        .tooltip(TooltipSpec::new(tr!(control.tooltip()), theme).show_delay(TOOLTIP_OPEN_DELAY))
        .disabled(!control.enabled(history))
        .on_click(move |_, _, cx| {
            app.update(cx, step);
        })
}

pub(super) fn header_icon(name: HugeIcon) -> Icon {
    Icon::default().path(name.path())
}

pub(super) fn series_icon_kind(chart_type: ChartType) -> assets::SeriesIcon {
    match chart_type {
        ChartType::Candles => assets::SeriesIcon::Candlestick,
        ChartType::Footprint => assets::SeriesIcon::Footprint,
        ChartType::HollowCandles => assets::SeriesIcon::HollowCandles,
        ChartType::HollowCandlesBullish => assets::SeriesIcon::HollowCandlesBullish,
        ChartType::HollowCandlesBearish => assets::SeriesIcon::HollowCandlesBearish,
        ChartType::HeikinAshi => assets::SeriesIcon::HeikinAshi,
        ChartType::Tpo => assets::SeriesIcon::Tpo,
        ChartType::Bars => assets::SeriesIcon::OhlcBar,
        ChartType::Line => assets::SeriesIcon::Line,
        ChartType::Baseline => assets::SeriesIcon::Baseline,
        ChartType::LineWithMarkers => assets::SeriesIcon::LineWithMarkers,
        ChartType::Area => assets::SeriesIcon::Area,
        ChartType::BrushableArea => assets::SeriesIcon::BrushableArea,
    }
}

// GPUI's `img()` rasterizes an SVG once at intrinsic size and stretches that bitmap,
// which pixelates large artwork; its `svg()` element only paints a monochrome mask.
// Rasterize bundled colored marks at the exact device-pixel size they are drawn instead.
struct ColoredMarkCache {
    images: HashMap<(SharedString, u64, u64), Arc<gpui::RenderImage>>,
}

impl ColoredMarkCache {
    fn new() -> Self {
        Self {
            images: HashMap::new(),
        }
    }
}

static MARK_CACHE: std::sync::LazyLock<Mutex<ColoredMarkCache>> =
    std::sync::LazyLock::new(|| Mutex::new(ColoredMarkCache::new()));

pub(super) fn ordered_f32_key(value: f32) -> u64 {
    value.to_bits().into()
}

pub(super) fn rasterize_colored_svg(
    path: &SharedString,
    logical_size: Pixels,
    window_scale: f32,
    cx: &App,
) -> Result<Arc<gpui::RenderImage>, gpui::ImageCacheError> {
    let window_scale = window_scale.max(1.0);
    let size_key = ordered_f32_key(f32::from(logical_size));
    let scale_key = ordered_f32_key(window_scale);
    let key = (path.clone(), size_key, scale_key);

    if let Ok(cache) = MARK_CACHE.lock()
        && let Some(image) = cache.images.get(&key)
    {
        return Ok(Arc::clone(image));
    }

    let bytes = assets::AerisAssets
        .load(path.as_ref())
        .map_err(|error| gpui::ImageCacheError::Other(Arc::new(error)))?
        .ok_or_else(|| {
            gpui::ImageCacheError::Asset(format!("Embedded resource not found: {path}").into())
        })?;
    let intrinsic = native_ui::icon::svg_intrinsic_width(&bytes).ok_or_else(|| {
        gpui::ImageCacheError::Asset(format!("SVG intrinsic width missing: {path}").into())
    })?;
    let target_logical = f32::from(logical_size) * window_scale;
    let scale_factor = (target_logical / intrinsic).max(1.0 / intrinsic);

    let rendered = cx
        .svg_renderer()
        .render_single_frame(&bytes, scale_factor)
        .map_err(|error| gpui::ImageCacheError::Usvg(Arc::new(error)))?;
    let image = without_dark_edge_fringe(&rendered).unwrap_or(rendered);

    if let Ok(mut cache) = MARK_CACHE.lock() {
        cache.images.insert(key, Arc::clone(&image));
    }
    Ok(image)
}

/// GPUI stores rasters with straight alpha, leaves fully transparent texels black and samples
/// them with a linear filter. Sampling a light mark's edge therefore blends in black and draws
/// a dark ring around it; giving the transparent texels the color of their visible neighbours
/// keeps every sampled edge the mark's own color.
fn without_dark_edge_fringe(image: &gpui::RenderImage) -> Option<Arc<gpui::RenderImage>> {
    let size = image.size(0);
    let width = u32::try_from(size.width.0).ok()?;
    let height = u32::try_from(size.height.0).ok()?;
    let mut pixels = image.as_bytes(0)?.to_vec();
    bleed_edge_colors(
        &mut pixels,
        usize::try_from(width).ok()?,
        usize::try_from(height).ok()?,
    );
    let buffer = image::RgbaImage::from_raw(width, height, pixels)?;
    Some(Arc::new(gpui::RenderImage::new([image::Frame::new(
        buffer,
    )])))
}

/// Copies the alpha-weighted color of each fully transparent texel's visible neighbours into
/// it, leaving its alpha at zero. `pixels` holds four bytes per texel with alpha last.
fn bleed_edge_colors(pixels: &mut [u8], width: usize, height: usize) {
    if pixels.len() != width * height * 4 {
        return;
    }
    let source = pixels.to_vec();
    for y in 0..height {
        for x in 0..width {
            let texel = (y * width + x) * 4;
            if source[texel + 3] != 0 {
                continue;
            }
            let mut sums = [0_u32; 3];
            let mut weight = 0_u32;
            for neighbour_y in y.saturating_sub(1)..=(y + 1).min(height - 1) {
                for neighbour_x in x.saturating_sub(1)..=(x + 1).min(width - 1) {
                    let neighbour = &source[(neighbour_y * width + neighbour_x) * 4..][..4];
                    let alpha = u32::from(neighbour[3]);
                    for (sum, channel) in sums.iter_mut().zip(&neighbour[..3]) {
                        *sum += u32::from(*channel) * alpha;
                    }
                    weight += alpha;
                }
            }
            for (channel, sum) in pixels[texel..texel + 3].iter_mut().zip(sums) {
                if let Some(average) = sum.checked_div(weight) {
                    *channel = u8::try_from(average).unwrap_or(u8::MAX);
                }
            }
        }
    }
}

#[derive(Clone, IntoElement)]
struct ColoredSvgMark {
    path: SharedString,
    size: Pixels,
}

impl RenderOnce for ColoredSvgMark {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let scale = window.scale_factor();
        colored_svg_element(
            &self.path,
            native_ui::icon::device_pixel_size(self.size, scale),
            scale,
            cx,
        )
    }
}

pub(super) fn colored_svg_element(
    path: &SharedString,
    size: Pixels,
    window_scale: f32,
    cx: &App,
) -> AnyElement {
    match rasterize_colored_svg(path, size, window_scale, cx) {
        Ok(image) => img(ImageSource::Render(image))
            .size(size)
            .flex_none()
            .object_fit(ObjectFit::Fill)
            .into_any_element(),
        Err(_) => img(path.clone())
            .size(size)
            .flex_none()
            .object_fit(ObjectFit::Fill)
            .into_any_element(),
    }
}

pub(super) fn series_glyph(chart_type: ChartType, size: Pixels) -> impl IntoElement {
    ColoredSvgMark {
        path: series_icon_kind(chart_type).path(),
        size,
    }
}

pub(super) fn exchange_mark(
    logo: assets::ExchangeLogo,
    size: Pixels,
    bordered: bool,
    colors: &aeris_design_system::ThemeColors,
) -> Div {
    let glyph_size = if bordered { size - px(4.0) } else { size };
    if logo.is_raster() {
        div()
            .size(size)
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .when(bordered, |mark| {
                mark.rounded(px(4.0))
                    .border_1()
                    .border_color(gpui_color(colors.border_primary))
            })
            .child(
                gpui::img(logo.path())
                    .size(glyph_size)
                    .object_fit(ObjectFit::Contain),
            )
    } else {
        mark_tile(size, bordered, colors).child(ColoredSvgMark {
            path: logo.path(),
            size: glyph_size,
        })
    }
}

/// Round tile shared by every provider and exchange mark, so the all-providers mark occupies
/// exactly the same footprint as a provider's own logo.
fn mark_tile(size: Pixels, bordered: bool, colors: &aeris_design_system::ThemeColors) -> Div {
    div()
        .size(size)
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .overflow_hidden()
        .when(bordered, |mark| {
            mark.border_1()
                .border_color(gpui_color(colors.border_primary))
        })
}

pub(super) fn brand_logo_sized(size: Pixels) -> impl IntoElement {
    ColoredSvgMark {
        path: assets::BrandAsset::MainLogo.path(),
        size,
    }
}

pub(super) fn chrome_tooltip(
    id: &'static str,
    label: impl Into<gpui::SharedString>,
    trigger: impl IntoElement + 'static,
    theme: &AerisTheme,
) -> AnyElement {
    with_tooltip(
        (id, usize::MAX),
        trigger,
        &TooltipSpec::new(label, theme).show_delay(TOOLTIP_OPEN_DELAY),
    )
    .into_any_element()
}

/// The timeframe menu trigger: a lone chevron beside the timeframe buttons, which already show
/// the selected timeframe.
pub(super) fn series_selector(
    app: Entity<WorkspaceSurface>,
    pending: bool,
    theme: &AerisTheme,
    enabled: bool,
) -> impl IntoElement {
    let open_app = app.clone();
    let bounds_app = app;
    let button = Button::new("series_selector", theme)
        .variant(ButtonVariant::Ghost)
        .button_size(ButtonSize::Lg)
        .loading_icon(header_icon(HugeIcon::Loader))
        .w(design_rems(HEADER_CHEVRON_WIDTH))
        .icon(header_icon(HugeIcon::ChevronDown).with_size(px(HEADER_CHEVRON_ICON)))
        .aria_label(tr!(shell::SELECT_CHART_TIMEFRAME))
        .disabled(!enabled)
        .loading(pending)
        .on_click(move |event, window, cx| {
            open_app.update(cx, |app, app_cx| {
                app.open_chrome_overlay_at(
                    ChromeOverlay::Timeframe,
                    event.position(),
                    window,
                    app_cx,
                );
            });
        });
    let trigger = div()
        .relative()
        .flex_none()
        .child(
            canvas(
                move |bounds, _, cx| {
                    bounds_app.update(cx, |app, app_cx| {
                        if app
                            .chrome
                            .record_trigger_bounds(ChromeTrigger::Timeframe, bounds)
                            && matches!(
                                app.chrome.overlay(),
                                Some(ChromeOverlay::Timeframe | ChromeOverlay::QuickTimeframe)
                            )
                        {
                            app_cx.notify();
                        }
                    });
                },
                |_, (), _, _| {},
            )
            .absolute()
            .inset_0(),
        )
        .child(button);
    chrome_tooltip(
        "series_selector",
        tr!(shell::SELECT_CHART_TIMEFRAME),
        trigger,
        theme,
    )
}

const HEADER_DIVIDER_HEIGHT: f32 = 20.0;

/// The favorites and the timeframe menu trigger sit side by side as one strip, so they keep a
/// narrower inset than the header's other buttons.
const TIMEFRAME_STRIP_PADDING_X: f32 = 8.0;

/// A lone header chevron is a narrow strip at the header button's height, with a glyph the size
/// of a labelled trigger's caret, so it reads as part of the control beside it rather than a
/// header button of its own.
pub(super) const HEADER_CHEVRON_WIDTH: f32 = 20.0;
pub(super) const HEADER_CHEVRON_ICON: f32 = 14.0;

fn timeframe_strip(app: &Entity<WorkspaceSurface>, state: &HeaderState) -> Div {
    div()
        .flex_none()
        .flex()
        .items_center()
        .gap_1()
        .children(timeframe_quick_buttons(app, state))
        .child(series_selector(
            app.clone(),
            state.pending.series,
            &state.theme,
            state.controls.enabled(HeaderControls::SERIES),
        ))
}

/// The starred timeframes' quick buttons, followed by the selected timeframe when it is not
/// starred, so the selection always shows as its own button beside the menu chevron. One press
/// selects a timeframe, like its menu row.
fn timeframe_quick_buttons(app: &Entity<WorkspaceSurface>, state: &HeaderState) -> Vec<AnyElement> {
    let enabled = state.controls.enabled(HeaderControls::SERIES) && !state.pending.series;
    let unstarred_selection = (!state.timeframe_favorites.contains(&state.interval)).then_some((
        "timeframe_selected_button",
        0,
        state.interval,
    ));
    state
        .timeframe_favorites
        .iter()
        .copied()
        .enumerate()
        .map(|(index, interval)| ("timeframe_favorite_button", index, interval))
        .chain(unstarred_selection)
        .map(|(id, index, interval)| {
            let app = app.clone();
            Button::new((id, index), &state.theme)
                .variant(ButtonVariant::Ghost)
                .button_size(ButtonSize::Lg)
                .px(design_rems(TIMEFRAME_STRIP_PADDING_X))
                .label(interval.label())
                .selected(interval == state.interval)
                .disabled(!enabled)
                .on_click(move |_, _, cx| {
                    app.update(cx, |app, app_cx| {
                        app.select_interval(interval, app_cx);
                    });
                })
                .into_any_element()
        })
        .collect()
}

pub(super) fn chart_type_selector(
    app: Entity<WorkspaceSurface>,
    chart_type: ChartType,
    enabled: bool,
    theme: &AerisTheme,
) -> impl IntoElement {
    let open_app = app.clone();
    let bounds_app = app;
    let button = Button::new("chart_type_selector", theme)
        .variant(ButtonVariant::Ghost)
        .button_size(ButtonSize::Lg)
        .leading(series_glyph(chart_type, px(chart_chrome::HEADER_ICON_SIZE)))
        .aria_label(chart_type.label())
        .disabled(!enabled)
        .on_click(move |event, window, cx| {
            open_app.update(cx, |app, app_cx| {
                app.open_chrome_overlay_at(
                    ChromeOverlay::ChartType,
                    event.position(),
                    window,
                    app_cx,
                );
            });
        });
    let trigger = div()
        .relative()
        .flex_none()
        .child(
            canvas(
                move |bounds, _, cx| {
                    bounds_app.update(cx, |app, app_cx| {
                        if app
                            .chrome
                            .record_trigger_bounds(ChromeTrigger::ChartType, bounds)
                            && app.chrome.overlay() == Some(ChromeOverlay::ChartType)
                        {
                            app_cx.notify();
                        }
                    });
                },
                |_, (), _, _| {},
            )
            .absolute()
            .inset_0(),
        )
        .child(button);
    chrome_tooltip(
        "chart_type_selector",
        tr!(shell::SELECT_CHART_TYPE),
        trigger,
        theme,
    )
}

pub(super) fn time_zone_selector(
    app: Entity<WorkspaceSurface>,
    clock: String,
    time_zone_id: &str,
    theme: &AerisTheme,
) -> impl IntoElement {
    // The zone belongs to the pane, not the chart, so it is selectable before data loads.
    let open_app = app.clone();
    let bounds_app = app;
    let button = Button::new("time_zone_selector", theme)
        .variant(ButtonVariant::Ghost)
        .button_size(ButtonSize::Lg)
        .label(clock)
        .tabular_numerals()
        .caret(header_icon(HugeIcon::ChevronDown))
        .on_click(move |event, window, cx| {
            open_app.update(cx, |app, app_cx| {
                app.open_chrome_overlay_at(
                    ChromeOverlay::TimeZone,
                    event.position(),
                    window,
                    app_cx,
                );
            });
        });
    let trigger = div()
        .relative()
        .flex_none()
        .child(
            canvas(
                move |bounds, _, cx| {
                    bounds_app.update(cx, |app, app_cx| {
                        if app
                            .chrome
                            .record_trigger_bounds(ChromeTrigger::TimeZone, bounds)
                            && app.chrome.overlay() == Some(ChromeOverlay::TimeZone)
                        {
                            app_cx.notify();
                        }
                    });
                },
                |_, (), _, _| {},
            )
            .absolute()
            .inset_0(),
        )
        .child(button);
    chrome_tooltip(
        "time_zone_selector",
        tr!(shell::CHART_TIME_ZONE, time_zone = time_zone_id),
        trigger,
        theme,
    )
}

/// Opens the Accounts panel. The label names the practice account this workspace trades on,
/// so the active account is always visible in the header.
fn accounts_selector(
    app: Entity<WorkspaceSurface>,
    account_label: Option<String>,
    theme: &AerisTheme,
) -> impl IntoElement {
    let open_app = app.clone();
    let bounds_app = app;
    let button = Button::new("accounts_selector", theme)
        .variant(ButtonVariant::Ghost)
        .button_size(ButtonSize::Lg)
        .icon(header_icon(HugeIcon::User))
        .label(account_label.unwrap_or_else(|| tr!(shell::ACCOUNTS).to_string()))
        .caret(header_icon(HugeIcon::ChevronDown))
        .on_click(move |event, window, cx| {
            open_app.update(cx, |app, app_cx| {
                app.open_chrome_overlay_at(
                    ChromeOverlay::Accounts,
                    event.position(),
                    window,
                    app_cx,
                );
            });
        });
    let trigger = div()
        .relative()
        .flex_none()
        .child(
            canvas(
                move |bounds, _, cx| {
                    bounds_app.update(cx, |app, app_cx| {
                        if app
                            .chrome
                            .record_trigger_bounds(ChromeTrigger::Accounts, bounds)
                            && app.chrome.overlay() == Some(ChromeOverlay::Accounts)
                        {
                            app_cx.notify();
                        }
                    });
                },
                |_, (), _, _| {},
            )
            .absolute()
            .inset_0(),
        )
        .child(button);
    chrome_tooltip(
        "accounts_selector",
        tr!(shell::ACCOUNTS_AND_CONNECTIONS),
        trigger,
        theme,
    )
}

type ConnectionColor = fn(&AerisTheme) -> ThemeColor;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum SessionTimelineTone {
    Active,
    Extended,
    Post,
    Offline,
}

impl SessionTimelineTone {
    fn color(self, theme: &AerisTheme) -> ThemeColor {
        match self {
            Self::Active => theme.colors.positive,
            Self::Extended => theme.colors.warning,
            Self::Post => theme.colors.primary,
            Self::Offline => theme.colors.border_secondary,
        }
    }
}

type TimelineSegments = Vec<(f32, SessionTimelineTone)>;

#[derive(Clone, Debug, PartialEq)]
pub(super) struct SessionTimelineView {
    pub(super) segments: TimelineSegments,
    pub(super) marker_ratio: Option<f32>,
    pub(super) start_label: String,
    pub(super) end_label: String,
    pub(super) time_zone: String,
}

pub(super) struct ConnectionPresentation {
    pub(super) provider: &'static str,
    pub(super) status: &'static str,
    pub(super) latency: String,
    pub(super) color: ConnectionColor,
    pub(super) feed_color: ConnectionColor,
    pub(super) pill_label: &'static str,
    pub(super) pill_bg: ConnectionColor,
    pub(super) pill_text: ConnectionColor,
    pub(super) headline: &'static str,
    pub(super) countdown_summary: Option<String>,
    pub(super) timeline: Option<SessionTimelineView>,
    /// Market phase, session hours and countdown rows appended to the status tooltip.
    pub(super) market_rows: Vec<(&'static str, String)>,
}

impl ConnectionPresentation {
    /// Folds the runtime market session into the header status pill and timeline popover.
    /// Feed health keeps priority: only a live feed lets the pill show the market phase
    /// (open, extended hours, or closed).
    pub(super) fn with_market(
        mut self,
        feed_live: bool,
        status: Option<&MarketSessionStatus>,
        time_zone: &str,
        now_unix_nanos: i64,
    ) -> Self {
        let Some(status) = status else {
            return self;
        };
        if feed_live && let Some((dot, bg, text)) = market_phase_palette(status.phase) {
            self.color = dot;
            self.pill_bg = bg;
            self.pill_text = text;
            let phase_label = tr!(market_phase_label(status.phase));
            self.pill_label = phase_label;
            self.headline = phase_label;
        }
        self.countdown_summary = market_countdown_summary(status, now_unix_nanos);
        self.timeline = build_session_timeline(status, time_zone, now_unix_nanos);
        self.market_rows = market_tooltip_rows(status, time_zone, now_unix_nanos);
        self
    }
}

fn market_phase_palette(
    phase: MarketSessionPhase,
) -> Option<(ConnectionColor, ConnectionColor, ConnectionColor)> {
    match phase {
        MarketSessionPhase::Regular | MarketSessionPhase::AlwaysOpen => Some((
            |theme| theme.colors.positive,
            |theme| theme.colors.positive_subtle,
            |theme| theme.colors.text_positive,
        )),
        MarketSessionPhase::PreMarket
        | MarketSessionPhase::PostMarket
        | MarketSessionPhase::Overnight => Some((
            |theme| theme.colors.warning,
            |theme| theme.colors.warning_subtle,
            |theme| theme.colors.text_warning,
        )),
        MarketSessionPhase::Closed => Some((
            |theme| theme.colors.text_tertiary,
            |theme| theme.colors.surface_secondary,
            |theme| theme.colors.text_secondary,
        )),
        MarketSessionPhase::Unknown => None,
    }
}

fn market_countdown_summary(status: &MarketSessionStatus, now_unix_nanos: i64) -> Option<String> {
    match status.phase {
        MarketSessionPhase::Closed => status.next_open_unix_nanos.map(|open| {
            format!(
                "{} {}",
                tr!(shell::OPENS_IN),
                countdown_text(open, now_unix_nanos)
            )
        }),
        MarketSessionPhase::Regular
        | MarketSessionPhase::PreMarket
        | MarketSessionPhase::PostMarket
        | MarketSessionPhase::Overnight => status.session_end_unix_nanos.map(|close| {
            format!(
                "{} {}",
                tr!(shell::CLOSES_IN),
                countdown_text(close, now_unix_nanos)
            )
        }),
        MarketSessionPhase::AlwaysOpen | MarketSessionPhase::Unknown => None,
    }
}

const DAY_NANOS: i64 = 24 * 3_600 * 1_000_000_000;

// Convert only a bounded offset, never a Unix timestamp, into a UI coordinate.
fn timeline_fraction(offset: i64) -> Option<f32> {
    use num_traits::ToPrimitive as _;
    if !(0..=DAY_NANOS).contains(&offset) {
        return None;
    }
    (offset.to_f64()? / DAY_NANOS.to_f64()?).to_f32()
}

fn timeline_segments(
    start: i64,
    end: i64,
    phase: MarketSessionPhase,
) -> Option<(i64, TimelineSegments)> {
    const FUTURES_THRESHOLD_NANOS: i64 = 20 * 3_600 * 1_000_000_000;
    let session_len = end.saturating_sub(start).min(DAY_NANOS);
    let fraction = timeline_fraction(session_len)?;
    let active_tone = match phase {
        MarketSessionPhase::Regular | MarketSessionPhase::AlwaysOpen => SessionTimelineTone::Active,
        MarketSessionPhase::PreMarket | MarketSessionPhase::Overnight => {
            SessionTimelineTone::Extended
        }
        MarketSessionPhase::PostMarket => SessionTimelineTone::Post,
        MarketSessionPhase::Closed | MarketSessionPhase::Unknown => SessionTimelineTone::Offline,
    };
    if session_len >= FUTURES_THRESHOLD_NANOS {
        let active_frac = fraction.clamp(0.05, 1.0);
        let break_frac = (1.0 - active_frac).max(0.0);
        let mut segments = vec![(active_frac, active_tone)];
        if break_frac >= 0.01 {
            segments.push((break_frac, SessionTimelineTone::Offline));
        }
        return Some((start, segments));
    }
    // Standard exchange day (e.g. equities): anchor a 24h window around the session midpoint
    // so pre-market, regular, post-market, and offline spans read clearly left-to-right.
    let midpoint = start.saturating_add(session_len / 2);
    let window_start = midpoint.saturating_sub(DAY_NANOS / 2);
    let active_frac = fraction.clamp(0.10, 0.80);
    let side_frac = (1.0 - active_frac) * 0.5;
    let pre_offline = (side_frac * 0.55).max(0.04);
    let pre_ext = (side_frac - pre_offline).max(0.04);
    let post_ext = (side_frac * 0.45).max(0.04);
    let post_offline = (side_frac - post_ext).max(0.04);
    let segments = vec![
        (pre_offline, SessionTimelineTone::Offline),
        (pre_ext, SessionTimelineTone::Extended),
        (active_frac, active_tone),
        (post_ext, SessionTimelineTone::Post),
        (post_offline, SessionTimelineTone::Offline),
    ];
    Some((window_start, segments))
}

fn build_session_timeline(
    status: &MarketSessionStatus,
    time_zone: &str,
    now_unix_nanos: i64,
) -> Option<SessionTimelineView> {
    let wall = |nanos: i64| {
        AerisChartView::time_zone_wall_time_label(time_zone, nanos.div_euclid(1_000_000_000))
            .unwrap_or_else(|| "--:--".to_string())
    };

    if status.phase == MarketSessionPhase::AlwaysOpen {
        return Some(SessionTimelineView {
            segments: vec![(1.0, SessionTimelineTone::Active)],
            marker_ratio: timeline_fraction(now_unix_nanos.rem_euclid(DAY_NANOS)),
            start_label: "00:00".to_string(),
            end_label: "24:00".to_string(),
            time_zone: time_zone.to_string(),
        });
    }

    if let Some((start, end)) = status
        .session_start_unix_nanos
        .zip(status.session_end_unix_nanos)
        && end > start
    {
        let (window_start, segments) = timeline_segments(start, end, status.phase)?;
        let marker_ratio = now_unix_nanos
            .checked_sub(window_start)
            .and_then(timeline_fraction);
        return Some(SessionTimelineView {
            segments,
            marker_ratio,
            start_label: wall(start),
            end_label: wall(end),
            time_zone: time_zone.to_string(),
        });
    }

    if status.phase == MarketSessionPhase::Closed
        && let Some(next_open) = status.next_open_unix_nanos
    {
        return Some(SessionTimelineView {
            segments: vec![
                (0.84, SessionTimelineTone::Offline),
                (0.16, SessionTimelineTone::Active),
            ],
            marker_ratio: None,
            start_label: tr!(shell::MARKET_CLOSED).to_string(),
            end_label: wall(next_open),
            time_zone: time_zone.to_string(),
        });
    }

    None
}

const fn market_phase_label(phase: MarketSessionPhase) -> Text {
    match phase {
        MarketSessionPhase::Regular => shell::MARKET_OPEN,
        MarketSessionPhase::PreMarket => shell::MARKET_PRE_MARKET,
        MarketSessionPhase::PostMarket => shell::MARKET_POST_MARKET,
        MarketSessionPhase::Overnight => shell::MARKET_OVERNIGHT,
        MarketSessionPhase::Closed => shell::MARKET_CLOSED,
        MarketSessionPhase::AlwaysOpen => shell::MARKET_ALWAYS_OPEN,
        MarketSessionPhase::Unknown => shell::MARKET_HOURS_UNAVAILABLE,
    }
}

fn market_tooltip_rows(
    status: &MarketSessionStatus,
    time_zone: &str,
    now_unix_nanos: i64,
) -> Vec<(&'static str, String)> {
    let mut rows = vec![(
        tr!(shell::MARKET_ROW),
        tr!(market_phase_label(status.phase)).to_string(),
    )];
    let wall = |nanos: i64| {
        AerisChartView::time_zone_wall_time_label(time_zone, nanos.div_euclid(1_000_000_000))
            .unwrap_or_else(|| "--:--".to_string())
    };
    if let Some((start, end)) = status
        .session_start_unix_nanos
        .zip(status.session_end_unix_nanos)
    {
        rows.push((
            tr!(shell::SESSION_ROW),
            format!("{}–{} {time_zone}", wall(start), wall(end)),
        ));
    }
    let countdown = match status.phase {
        MarketSessionPhase::Closed => status
            .next_open_unix_nanos
            .map(|open| (tr!(shell::OPENS_IN), countdown_text(open, now_unix_nanos))),
        MarketSessionPhase::Regular
        | MarketSessionPhase::PreMarket
        | MarketSessionPhase::PostMarket
        | MarketSessionPhase::Overnight => status
            .session_end_unix_nanos
            .map(|close| (tr!(shell::CLOSES_IN), countdown_text(close, now_unix_nanos))),
        MarketSessionPhase::AlwaysOpen | MarketSessionPhase::Unknown => None,
    };
    rows.extend(countdown);
    rows
}

/// Whole minutes until `target`, rounded up so "0m" only appears once the boundary passes.
pub(super) fn countdown_text(target_unix_nanos: i64, now_unix_nanos: i64) -> String {
    const MINUTE: i64 = 60_000_000_000;
    let remaining = target_unix_nanos.saturating_sub(now_unix_nanos).max(0);
    let minutes = remaining.saturating_add(MINUTE - 1) / MINUTE;
    let (hours, minutes) = (minutes / 60, minutes % 60);
    if hours == 0 {
        tr!(shell::DURATION_MINUTES, minutes = minutes)
    } else {
        tr!(
            shell::DURATION_HOURS_MINUTES,
            hours = hours,
            minutes = minutes
        )
    }
}

pub(super) fn connection_presentation(
    provider: ProviderId,
    state: FeedConnectionState,
    transport_rtt_nanos: Option<u64>,
) -> ConnectionPresentation {
    let (status, color, pill_bg, pill_text): (
        &'static str,
        ConnectionColor,
        ConnectionColor,
        ConnectionColor,
    ) = match state {
        FeedConnectionState::Disconnected => (
            tr!(shell::CONNECTION_OFFLINE),
            |theme| theme.colors.danger,
            |theme| theme.colors.negative_subtle,
            |theme| theme.colors.text_negative,
        ),
        FeedConnectionState::Discovering => (
            tr!(shell::CONNECTION_CONNECTING),
            |theme| theme.colors.warning,
            |theme| theme.colors.warning_subtle,
            |theme| theme.colors.text_warning,
        ),
        FeedConnectionState::Authenticating => (
            tr!(shell::CONNECTION_AUTHENTICATING),
            |theme| theme.colors.warning,
            |theme| theme.colors.warning_subtle,
            |theme| theme.colors.text_warning,
        ),
        FeedConnectionState::Streaming => (
            tr!(shell::CONNECTION_LIVE),
            |theme| theme.colors.positive,
            |theme| theme.colors.positive_subtle,
            |theme| theme.colors.text_positive,
        ),
        FeedConnectionState::Recovering => (
            tr!(shell::CONNECTION_RECONNECTING),
            |theme| theme.colors.warning,
            |theme| theme.colors.warning_subtle,
            |theme| theme.colors.text_warning,
        ),
        FeedConnectionState::Stopped => (
            tr!(shell::CONNECTION_STOPPED),
            |theme| theme.colors.danger,
            |theme| theme.colors.negative_subtle,
            |theme| theme.colors.text_negative,
        ),
    };
    ConnectionPresentation {
        provider: provider.display(),
        status,
        latency: if state == FeedConnectionState::Streaming {
            format_transport_rtt(transport_rtt_nanos)
        } else {
            tr!(shell::LATENCY_MEASURING).to_string()
        },
        color,
        feed_color: color,
        pill_label: status,
        pill_bg,
        pill_text,
        headline: status,
        countdown_summary: None,
        timeline: None,
        market_rows: Vec::new(),
    }
}

fn format_transport_rtt(transport_rtt_nanos: Option<u64>) -> String {
    transport_rtt_nanos.map_or_else(
        || tr!(shell::LATENCY_MEASURING).to_string(),
        |nanos| {
            let tenths_of_a_millisecond = nanos / 100_000;
            let latency = format!(
                "{}.{:01}",
                tenths_of_a_millisecond / 10,
                tenths_of_a_millisecond % 10
            );
            tr!(shell::LATENCY_RTT, latency = latency)
        },
    )
}

#[cfg(test)]
mod tests {
    use super::{FeedConnectionState, ProviderId, attribution_for_session, bleed_edge_colors};

    #[test]
    fn timeline_marker_stays_inside_one_day() {
        use super::{DAY_NANOS, timeline_fraction};
        assert_eq!(timeline_fraction(-1), None);
        assert_eq!(timeline_fraction(0), Some(0.0));
        assert_eq!(timeline_fraction(DAY_NANOS / 2), Some(0.5));
        assert_eq!(timeline_fraction(DAY_NANOS), Some(1.0));
        assert_eq!(timeline_fraction(DAY_NANOS + 1), None);
    }

    #[test]
    fn transparent_texels_take_their_visible_neighbours_color() {
        // A white opaque texel, a transparent edge texel beside it and a far transparent one.
        let mut pixels = vec![255, 255, 255, 255, 0, 0, 0, 0, 0, 0, 0, 0];
        bleed_edge_colors(&mut pixels, 3, 1);
        assert_eq!(
            &pixels[4..8],
            &[255, 255, 255, 0],
            "edge keeps the mark's color"
        );
        assert_eq!(
            &pixels[8..12],
            &[0, 0, 0, 0],
            "only direct neighbours are filled"
        );
        assert_eq!(
            &pixels[..4],
            &[255, 255, 255, 255],
            "visible texels never change"
        );
    }

    #[test]
    fn attribution_follows_held_provider_session() {
        let presentations = aeris_market_providers::built_in_provider_presentations();
        let attributed = presentations
            .iter()
            .find(|p| p.attribution.is_some())
            .expect("matching entry");
        let public = presentations
            .iter()
            .find(|p| p.attribution.is_none())
            .expect("matching entry");
        for state in [
            FeedConnectionState::Authenticating,
            FeedConnectionState::Streaming,
            FeedConnectionState::Recovering,
        ] {
            let attribution =
                attribution_for_session(presentations, ProviderId(attributed.id), state)
                    .expect("attribution_for_session should be present");
            assert_eq!(attribution.notices.len(), 3);
            assert!(
                super::assets::ExchangeLogo::for_logo_key(attribution.market_data_logo_key)
                    .is_some()
            );
            assert_ne!(attribution.market_data_label, "");
            assert!(
                super::assets::AttributionMark::for_key(attribution.powered_by_mark_key).is_some()
            );
            assert!(attribution_for_session(presentations, ProviderId(public.id), state).is_none());
        }
        for state in [
            FeedConnectionState::Disconnected,
            FeedConnectionState::Discovering,
            FeedConnectionState::Stopped,
        ] {
            assert!(
                attribution_for_session(presentations, ProviderId(attributed.id), state).is_none()
            );
        }
        assert_fixture_attribution(attributed);
        assert_attribution_assets(attributed);
    }

    fn assert_fixture_attribution(
        attributed: &aeris_market_runtime::ProviderPresentationDescriptor,
    ) {
        let fixture = aeris_market_runtime::ProviderPresentationDescriptor {
            id: "fixture",
            attribution: None,
            ..*attributed
        };
        assert!(
            attribution_for_session(
                &[fixture],
                ProviderId("fixture"),
                FeedConnectionState::Streaming
            )
            .is_none()
        );
        let fixture_attribution = aeris_market_runtime::ProviderAttribution {
            market_data_logo_key: "fixture_logo",
            market_data_label: "Market Data by Fixture",
            powered_by_mark_key: "fixture_powered",
            notices: &["Fixture copyright © {year}"],
            powered_by_notice: "Fixture notice",
        };
        let fixture_attributed = aeris_market_runtime::ProviderPresentationDescriptor {
            attribution: Some(fixture_attribution),
            ..fixture
        };
        assert_eq!(
            attribution_for_session(
                &[fixture_attributed],
                ProviderId("fixture"),
                FeedConnectionState::Recovering
            ),
            Some(fixture_attribution)
        );
    }

    fn assert_attribution_assets(
        attributed: &aeris_market_runtime::ProviderPresentationDescriptor,
    ) {
        let logo = super::assets::ExchangeLogo::for_logo_key(
            attributed
                .attribution
                .expect("attributed.attribution should be present")
                .market_data_logo_key,
        )
        .expect("super::assets::ExchangeLogo::for_logo_key should be present");
        assert!(
            gpui::AssetSource::load(&super::assets::AerisAssets, &logo.path())
                .expect("gpui::AssetSource::load should succeed")
                .is_some()
        );
        for mode in [
            aeris_design_system::ThemeMode::Light,
            aeris_design_system::ThemeMode::Dark,
        ] {
            let mark = super::assets::AttributionMark::for_key(
                attributed
                    .attribution
                    .expect("attributed.attribution should be present")
                    .powered_by_mark_key,
            )
            .expect("super::assets::AttributionMark::for_key should be present");
            for density in super::assets::MarkDensity::ALL {
                assert!(
                    gpui::AssetSource::load(&super::assets::AerisAssets, &mark.path(mode, density))
                        .expect("gpui::AssetSource::load should succeed")
                        .is_some()
                );
            }
        }
    }
}
