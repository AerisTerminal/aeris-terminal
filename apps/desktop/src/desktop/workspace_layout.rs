use super::toaster::{ToastLayer, ToastStack, toast_stack};
use super::*;
use aeris_desktop::command_registry::{self, WorkspaceShortcut};
use aeris_localization::{panels, tr};

/// The workspace's chart panes; `edges` names the grid's sides that face a gap.
pub(super) fn workspace_pane_grid(
    terminal: &Entity<TerminalApp>,
    workspace: &WorkspaceTab,
    edges: PanelEdges,
    toaster: &Toaster,
    theme: &AerisTheme,
    cx: &App,
) -> AnyElement {
    let grid = PaneGrid {
        terminal,
        workspace,
        toaster,
        theme,
        cx,
    };
    if let Some(pane_id) = workspace.maximized_pane {
        return grid.pane(pane_id, edges);
    }
    grid.layout(&workspace.layout.layout(), edges).element
}

struct PaneGrid<'a> {
    terminal: &'a Entity<TerminalApp>,
    workspace: &'a WorkspaceTab,
    toaster: &'a Toaster,
    theme: &'a AerisTheme,
    cx: &'a App,
}

// Carry the adjacent leaf IDs up the render traversal so a split never needs
// separate allocations and walks of both subtrees to identify its handle.
struct RenderedLayout {
    first: u64,
    last: u64,
    element: AnyElement,
}

/// Toasts that belong to the workspace rather than one chart, such as fills, stack on the pane
/// in its top-right corner.
pub(super) fn toast_host(workspace: &WorkspaceTab) -> Option<ToastStack> {
    let pane_id = workspace
        .maximized_pane
        .unwrap_or_else(|| top_right_pane(&workspace.layout.layout()));
    workspace
        .panes
        .iter()
        .find(|pane| pane.id == pane_id)
        .map(|pane| ToastStack::of(&pane.surface))
}

fn top_right_pane(layout: &ChartWorkspaceLayout) -> u64 {
    match layout {
        ChartWorkspaceLayout::Cell { id } => *id,
        ChartWorkspaceLayout::Split {
            direction: ChartSplitDirection::Horizontal,
            b: right,
            ..
        } => top_right_pane(right),
        ChartWorkspaceLayout::Split {
            direction: ChartSplitDirection::Vertical,
            a: top,
            ..
        } => top_right_pane(top),
    }
}

/// The chart notice a pane shows now, from its chart state, connection and data.
pub(super) fn pane_chart_notice(
    surface: &WorkspaceSurface,
    cx: &App,
) -> Option<ChartSurfaceNotice> {
    let connection_state = surface
        .connection_state
        .unwrap_or(FeedConnectionState::Disconnected);
    let chart_has_market_data = surface
        .chart
        .as_ref()
        .is_some_and(|chart| chart.read(cx).has_market_data());
    let chart_state =
        connectivity_chart_state(surface.chart_state, connection_state, chart_has_market_data);
    let detail = if connection_state == FeedConnectionState::Stopped
        && let Some(detail) = surface.provider_failure_detail.as_deref()
    {
        detail.to_string()
    } else {
        chart_status_detail(
            chart_state,
            connection_state,
            surface.chart_failure,
            surface.chart_pane_controller.pending_interval(),
        )
    };
    chart_surface_notice(
        chart_state,
        chart_has_market_data,
        surface.showing_superseded_series(),
        detail.as_str(),
    )
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum WorkspaceMaximizeTransition {
    Ignore,
    Set(Option<u64>),
}

pub(super) fn workspace_maximize_transition(
    current: Option<u64>,
    pane_id: u64,
    pane_count: usize,
) -> WorkspaceMaximizeTransition {
    if pane_count < 2 && current.is_none() {
        return WorkspaceMaximizeTransition::Ignore;
    }
    WorkspaceMaximizeTransition::Set(if current == Some(pane_id) {
        None
    } else {
        Some(pane_id)
    })
}

impl PaneGrid<'_> {
    fn layout(&self, layout: &ChartWorkspaceLayout, edges: PanelEdges) -> RenderedLayout {
        match layout {
            ChartWorkspaceLayout::Cell { id } => RenderedLayout {
                first: *id,
                last: *id,
                element: self.pane(*id, edges),
            },
            ChartWorkspaceLayout::Split {
                direction,
                ratio,
                a,
                b,
            } => {
                let (first_edges, second_edges) = split_edges(*direction, edges);
                let first = self.layout(a, first_edges);
                let second = self.layout(b, second_edges);
                let drag = WorkspaceSplitDrag {
                    workspace_id: self.workspace.id,
                    left_pane_id: first.last,
                    right_pane_id: second.first,
                    direction: *direction,
                };
                RenderedLayout {
                    first: first.first,
                    last: second.last,
                    element: split_group(
                        self.terminal,
                        drag,
                        ratio.to_f32().unwrap_or(0.5).clamp(0.05, 0.95),
                        first.element,
                        second.element,
                    ),
                }
            }
        }
    }
}

fn split_group(
    terminal: &Entity<TerminalApp>,
    drag: WorkspaceSplitDrag,
    ratio: f32,
    first_element: AnyElement,
    second_element: AnyElement,
) -> AnyElement {
    let WorkspaceSplitDrag {
        workspace_id,
        left_pane_id,
        right_pane_id,
        direction,
    } = drag;
    let split_id = format!("workspace_split_{workspace_id}_{left_pane_id}_{right_pane_id}");
    let drag_terminal = terminal.clone();
    let handle_drag = drag;
    let handle_id = format!("{split_id}_handle");
    let first = div()
        .flex_none()
        .min_w_0()
        .min_h_0()
        .when(direction == ChartSplitDirection::Horizontal, |panel| {
            panel.w(relative(ratio)).h_full()
        })
        .when(direction == ChartSplitDirection::Vertical, |panel| {
            panel.h(relative(ratio)).w_full()
        })
        .child(first_element);
    let second = div().flex_1().min_w_0().min_h_0().child(second_element);
    let handle = workspace_split_handle(handle_id, direction, ratio, handle_drag);
    div()
        .id(split_id)
        .relative()
        .size_full()
        .min_w_0()
        .min_h_0()
        .flex()
        .when(direction == ChartSplitDirection::Vertical, |group| {
            group.flex_col()
        })
        .on_drag_move::<WorkspaceSplitDrag>(move |event, _, cx| {
            let drag = event.drag(cx);
            if drag.workspace_id != workspace_id
                || drag.left_pane_id != left_pane_id
                || drag.right_pane_id != right_pane_id
            {
                return;
            }
            let Some(ratio) =
                workspace_split_ratio(drag.direction, event.event.position, event.bounds)
            else {
                return;
            };
            drag_terminal.update(cx, |terminal, terminal_cx| {
                terminal.resize_workspace_split(
                    workspace_id,
                    left_pane_id,
                    right_pane_id,
                    ratio,
                    terminal_cx,
                );
            });
        })
        .child(first)
        .child(split_gap(direction))
        .child(second)
        .child(handle)
        .into_any_element()
}

/// The edges of a split's two sides: each faces a gap toward the other.
const fn split_edges(
    direction: ChartSplitDirection,
    edges: PanelEdges,
) -> (PanelEdges, PanelEdges) {
    match direction {
        ChartSplitDirection::Horizontal => (
            edges.with(PanelEdges::RIGHT, true),
            edges.with(PanelEdges::LEFT, true),
        ),
        ChartSplitDirection::Vertical => (
            edges.with(PanelEdges::BOTTOM, true),
            edges.with(PanelEdges::TOP, true),
        ),
    }
}

/// The space between a split's two sides; the backdrop behind the panes shows through it.
fn split_gap(direction: ChartSplitDirection) -> Div {
    match direction {
        ChartSplitDirection::Horizontal => div().flex_none().w(px(PANEL_GAP)).h_full(),
        ChartSplitDirection::Vertical => div().flex_none().h(px(PANEL_GAP)).w_full(),
    }
}

/// Thickness of a pane split's drag target, centered on the gap between its panes.
const WORKSPACE_SPLIT_HANDLE_SIZE: f32 = 8.0;

pub(super) fn workspace_split_handle(
    id: String,
    direction: ChartSplitDirection,
    ratio: f32,
    drag: WorkspaceSplitDrag,
) -> impl IntoElement {
    let offset = px((PANEL_GAP - WORKSPACE_SPLIT_HANDLE_SIZE) / 2.0);
    div()
        .id(id)
        .absolute()
        .occlude()
        .when(direction == ChartSplitDirection::Horizontal, |handle| {
            handle
                .top_0()
                .left(relative(ratio))
                .ml(offset)
                .h_full()
                .w(px(WORKSPACE_SPLIT_HANDLE_SIZE))
                .cursor_col_resize()
        })
        .when(direction == ChartSplitDirection::Vertical, |handle| {
            handle
                .left_0()
                .top(relative(ratio))
                .mt(offset)
                .w_full()
                .h(px(WORKSPACE_SPLIT_HANDLE_SIZE))
                .cursor_row_resize()
        })
        .on_drag(drag, move |drag, _, _, cx| cx.new(|_| drag.clone()))
}

pub(super) fn workspace_split_ratio(
    direction: ChartSplitDirection,
    pointer: gpui::Point<Pixels>,
    bounds: gpui::Bounds<Pixels>,
) -> Option<f64> {
    let (position, origin, extent) = match direction {
        ChartSplitDirection::Horizontal => (pointer.x, bounds.left(), bounds.size.width),
        ChartSplitDirection::Vertical => (pointer.y, bounds.top(), bounds.size.height),
    };
    let extent = f32::from(extent);
    if !extent.is_finite() || extent <= 0.0 {
        return None;
    }
    let ratio = (f32::from(position) - f32::from(origin)) / extent;
    ratio
        .is_finite()
        .then(|| f64::from(ratio.clamp(0.05, 0.95)))
}

/// The settings dialog open on a pane, drawn over that pane only.
fn pane_settings_dialog(
    entity: &Entity<WorkspaceSurface>,
    surface: &WorkspaceSurface,
    theme: &AerisTheme,
    cx: &App,
) -> Option<AnyElement> {
    match surface.indicator_settings_dialog.as_ref()? {
        IndicatorSettingsDialog::Study(dialog) => {
            Some(study_settings_dialog_layer(entity, dialog, theme, cx))
        }
        IndicatorSettingsDialog::Volume(dialog) => Some(volume_dialog_layer(entity, dialog, theme)),
        IndicatorSettingsDialog::SessionProfile(dialog) => {
            Some(session_profile_dialog_layer(entity, dialog, theme))
        }
        IndicatorSettingsDialog::Drawing(dialog) => {
            drawing_settings_dialog_layer(entity, dialog, theme, cx)
        }
    }
}

impl PaneGrid<'_> {
    fn pane(&self, pane_id: u64, edges: PanelEdges) -> AnyElement {
        let Self {
            terminal,
            workspace,
            toaster,
            theme,
            cx,
        } = *self;
        let Some(pane) = workspace.panes.iter().find(|pane| pane.id == pane_id) else {
            return div().into_any_element();
        };
        let surface = pane.surface.read(cx);
        let chart = surface.chart.as_ref().map(|chart| chart.read(cx));
        let toasts = toast_stack(&ToastLayer {
            host: terminal,
            toaster,
            stack: ToastStack::of(&pane.surface),
            price_axis_width: chart.map_or(0.0, AerisChartView::price_axis_width),
            plot_width: chart.map(AerisChartView::plot_width),
            theme,
            now: Instant::now(),
        });
        let content = market_workspace(MarketWorkspaceState {
            pane_id,
            chart: surface.chart.as_ref(),
            notice: pane_chart_notice(surface, cx),
            toasts,
            theme,
        });
        let indicator_settings_dialog = pane_settings_dialog(&pane.surface, surface, theme, cx);
        let quantity_menu =
            super::order_quantity::order_quantity_menu_layer(&pane.surface, surface, theme);
        let workspace_id = workspace.id;
        // With several panes on screen, the one the user is working in carries the focus edge.
        let focused = workspace.maximized_pane.is_none()
            && workspace.panes.len() > 1
            && workspace
                .panes
                .get(workspace.active_pane)
                .is_some_and(|active| active.id == pane_id);
        pane_frame(terminal, workspace_id, pane_id, theme)
            .child(content)
            .when(focused, |pane| pane.child(panel_focus_border(theme, edges)))
            .children(panel_corners(theme, edges))
            .children(quantity_menu)
            .children(indicator_settings_dialog)
            .into_any_element()
    }
}

fn pane_frame(
    terminal: &Entity<TerminalApp>,
    workspace_id: u64,
    pane_id: u64,
    theme: &AerisTheme,
) -> gpui::Stateful<Div> {
    let select_terminal = terminal.clone();
    let context_terminal = terminal.clone();
    let maximize_terminal = terminal.clone();
    let release_terminal = terminal.clone();
    div()
        .id(("workspace_pane", pane_id))
        .relative()
        .size_full()
        .min_w_0()
        .min_h_0()
        .bg(gpui_color(theme.colors.surface_primary))
        // Keep the chart canvas flush with the pane's right edge. Aeris draws structural
        // indicator separators across its complete viewport; host padding here would shorten
        // every separator and leave a visible break before the workspace boundary.
        .pb(px(WORKSPACE_PANE_BOTTOM_INSET))
        // Match the Aeris Charts grid contract: Alt+primary-click toggles one cell over the full
        // workspace. Capture and consume the press before the chart can pan, select, or place a
        // drawing, then consume the corresponding release after the layout has changed.
        .capture_any_mouse_down(move |event, _, app| {
            let toggled = maximize_terminal.update(app, |terminal, cx| {
                terminal.begin_workspace_pane_alt_click(
                    workspace_id,
                    pane_id,
                    command_registry::workspace_click_shortcut(event.button, event.modifiers)
                        == Some(WorkspaceShortcut::MaximizePane),
                    cx,
                )
            });
            if toggled {
                app.stop_propagation();
            }
        })
        .capture_any_mouse_up(move |_, _, app| {
            let swallow = release_terminal.update(app, |terminal, _| {
                terminal.take_workspace_pane_mouse_up(workspace_id)
            });
            if swallow {
                app.stop_propagation();
            }
        })
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            select_terminal.update(cx, |terminal, terminal_cx| {
                terminal.select_pane(workspace_id, pane_id, terminal_cx);
                terminal.focus_workspace(window, terminal_cx);
            });
        })
        .on_mouse_down(MouseButton::Right, move |event, _, cx| {
            context_terminal.update(cx, |terminal, terminal_cx| {
                terminal.open_chart_context_menu(
                    ChartContextMenu {
                        workspace_id,
                        pane_id,
                        position: event.position,
                        kind: ChartContextKind::Pane,
                        flyout: PriceAxisMenuFlyout::None,
                        capture_flyout_open: false,
                        copy_price: None,
                        copy_feedback: None,
                    },
                    terminal_cx,
                );
            });
            cx.stop_propagation();
        })
}

pub(super) struct WorkspaceMarketArea<'a> {
    pub(super) terminal: &'a Entity<TerminalApp>,
    pub(super) trading_store: &'a Entity<trading_store::TradingStore>,
    pub(super) workspace: &'a WorkspaceTab,
    pub(super) active_surface: &'a Entity<WorkspaceSurface>,
    pub(super) expanded_drawing_toolbar: Option<DrawingSidebar<'a>>,
    pub(super) study_editor: Option<&'a StudyEditorDialogState>,
    pub(super) watchlist: WatchlistPanelState,
    pub(super) toaster: &'a Toaster,
    pub(super) unread_notifications: usize,
    pub(super) theme: &'a AerisTheme,
}

pub(super) fn workspace_market_area(
    mut area: WorkspaceMarketArea<'_>,
    cx: &mut Context<TerminalApp>,
) -> impl IntoElement + use<> {
    let center_edges =
        PanelEdges::INNER.with(PanelEdges::LEFT, area.expanded_drawing_toolbar.is_some());
    let study_editor_right = area.right_editor(center_edges, cx);
    let WorkspaceMarketArea {
        terminal,
        active_surface,
        study_editor,
        unread_notifications,
        theme,
        ..
    } = area;
    let surface = active_surface.read(cx);
    let panel_sidebar = super::terminal_chrome::panel_sidebar(
        terminal,
        active_surface,
        super::terminal_chrome::PanelSidebarState::of(
            surface,
            study_editor.is_some(),
            unread_notifications,
        ),
        theme,
    );
    let study_editor_maximized = study_editor
        .is_some_and(|editor| editor.dock == StudyEditorDock::Right && editor.maximized);
    let expanded_drawing_toolbar = area.expanded_drawing_toolbar.take();
    let editor_width_drag_terminal = terminal.clone();
    div()
        .relative()
        .flex()
        .size_full()
        .gap(px(PANEL_GAP))
        .overflow_hidden()
        .track_focus(&surface.chrome_focus)
        .on_drag_move::<StudyEditorWidthDrag>(move |event, _, cx| {
            let right = f32::from(event.bounds.right())
                - super::terminal_chrome::PANEL_SIDEBAR_WIDTH
                - PANEL_GAP;
            let width = right - f32::from(event.event.position.x);
            editor_width_drag_terminal.update(cx, |terminal, terminal_cx| {
                terminal.set_study_editor_width(width, terminal_cx);
            });
        })
        .when(!study_editor_maximized, |el| {
            el.child(area.center(center_edges, cx))
                .children(area.side_panel(cx))
        })
        .children(study_editor_right)
        .child(panel_sidebar)
        .when_some(expanded_drawing_toolbar, |market, sidebar| {
            market.child(drawing_toolbar(
                terminal,
                active_surface,
                surface.drawing_toolbar_state(cx),
                sidebar,
                &surface.scrolls.drawing,
                theme,
            ))
        })
}

impl WorkspaceMarketArea<'_> {
    fn center(&self, edges: PanelEdges, cx: &App) -> Div {
        let grid = workspace_pane_grid(
            self.terminal,
            self.workspace,
            edges,
            self.toaster,
            self.theme,
            cx,
        );
        let editor = self
            .study_editor
            .filter(|editor| editor.dock == StudyEditorDock::Bottom)
            .map(|editor| {
                study_editor_docked_panel(
                    self.terminal,
                    editor,
                    &self.active_surface.read(cx).study_editor_symbol_timeframe(),
                    self.theme,
                    cx,
                )
            });
        let below = [
            docked_replay_panel(self.active_surface, self.theme, cx),
            editor,
        ];
        workspace_center_column(grid, below, edges, self.terminal, self.theme)
    }

    fn right_editor(&self, center_edges: PanelEdges, cx: &App) -> Option<Div> {
        let editor = self
            .study_editor
            .filter(|editor| editor.dock == StudyEditorDock::Right)?;
        let terminal = self.terminal;
        let active_surface = self.active_surface;
        let theme = self.theme;
        let mut container = div().relative().h_full().flex().flex_col();
        container = if editor.maximized {
            container
                .flex_1()
                .min_w_0()
                .when(center_edges.has(PanelEdges::LEFT), |el| {
                    el.ml(px(chart_chrome::CHART_CHROME_HEIGHT + PANEL_GAP))
                })
        } else {
            container
                .flex_none()
                .border_l(super::native_ui::theme::platform_border_width(theme))
                .border_color(gpui_color(theme.colors.border_primary))
        };
        let edges = if editor.maximized {
            center_edges
        } else {
            PanelEdges::INNER
        };
        let editor_toasts = editor.maximized.then(|| {
            toast_stack(&ToastLayer {
                host: terminal,
                toaster: self.toaster,
                stack: ToastStack::of(active_surface),
                price_axis_width: 0.0,
                plot_width: None,
                theme,
                now: Instant::now(),
            })
        });
        Some(
            container
                .child(study_editor_docked_panel(
                    terminal,
                    editor,
                    &active_surface.read(cx).study_editor_symbol_timeframe(),
                    theme,
                    cx,
                ))
                .children(editor_toasts.flatten())
                .children(panel_corners(theme, edges)),
        )
    }
}

impl WorkspaceMarketArea<'_> {
    fn side_panel(self, cx: &App) -> Option<impl IntoElement + use<>> {
        let Self {
            terminal,
            workspace,
            active_surface,
            trading_store,
            watchlist,
            theme,
            ..
        } = self;
        let surface = active_surface.read(cx);
        let side_panels = surface.chrome.side_panels();
        if !side_panels.any() {
            return None;
        }
        let store = trading_store.read(cx);
        let book = surface.order_book.read(cx);
        // Shared, not copied: this runs on every window frame.
        let order_book_frame = book.shared_frame();
        let replay_ticket = surface.bar_replay_ticket(cx);
        Some(workspace_side_panel(WorkspaceSidePanelState {
            app: active_surface.clone(),
            terminal: terminal.clone(),
            workspace_id: workspace.id,
            visible: side_panels,
            width: surface.chrome.side_panel_width(),
            split_basis_points: surface.chrome.side_panel_split_basis_points(),
            order_book: OrderBookPanelState {
                app: active_surface,
                order_book: &surface.order_book,
                column_menu_open: surface.chrome.order_book_column_menu_open(),
                columns: book.columns(),
                highlights: book.highlights(),
                refresh_cadence: book.refresh_cadence(),
                theme,
            },
            order_entry: TradingOrderControlsState {
                app: active_surface,
                terminal,
                frame: order_book_frame.as_deref(),
                product: surface.product.as_ref(),
                store,
                trading: &surface.trading_pnl,
                quantity: &surface.order_quantity,
                controls: &surface.order_ticket,
                order_template: surface.chart_chrome.order_template,
                replay: replay_ticket.as_ref(),
                theme,
            },
            time_sales: TimeSalesPanelState {
                app: active_surface.clone(),
                tape: surface.order_flow.tape(),
                rows_cache: surface.order_flow.time_sales_rows(),
                sweeps: surface.order_flow.sweeps(),
                product: surface.product.as_ref(),
                book: order_book_frame.as_deref(),
                filter: surface.order_flow.time_sales_filter(),
                scroll: &surface.scrolls.time_sales,
                trades_unavailable_from: (!super::provider_trades_available(surface.provider))
                    .then(|| surface.provider.display()),
            },
            watchlist,
            theme,
        }))
    }
}

/// The price alert dialog of whichever pane of the workspace has one open. It is a window-level
/// layer: chart-only fullscreen shows the pane grid without the market area.
pub(super) fn workspace_price_alert_dialog(
    terminal: &Entity<TerminalApp>,
    workspace: &WorkspaceTab,
    viewport: gpui::Size<Pixels>,
    theme: &AerisTheme,
    cx: &App,
) -> Option<AnyElement> {
    workspace.panes.iter().find_map(|pane| {
        let surface = pane.surface.read(cx);
        surface.alerts.dialog().map(|dialog| {
            price_alert_dialog_layer(terminal, &pane.surface, dialog, surface, viewport, theme)
        })
    })
}

/// The Rust toolchain warning dialog of whichever pane needs it to compile a community/cloud
/// indicator or update.
pub(super) fn workspace_cloud_toolchain_dialog(
    workspace: &WorkspaceTab,
    theme: &AerisTheme,
    cx: &App,
) -> Option<AnyElement> {
    workspace.panes.iter().find_map(|pane| {
        let surface = pane.surface.read(cx);
        surface
            .scripts
            .toolchain_prompt
            .as_ref()
            .map(|prompt| cloud_toolchain_dialog_layer(&pane.surface, prompt, theme))
    })
}

/// Chart grid plus the panels docked below it (bar replay, study editor). Its left
/// side faces a gap only beside the drawing toolbar, which it is then inset past; without
/// the toolbar it meets the window's left edge.
fn workspace_center_column(
    grid: impl IntoElement,
    below: [Option<AnyElement>; 2],
    edges: PanelEdges,
    terminal: &Entity<TerminalApp>,
    theme: &AerisTheme,
) -> Div {
    let grid = div().flex_1().min_w_0().min_h_0().child(grid);
    let below = below.into_iter().flatten().map(|panel| {
        div()
            .relative()
            .flex_none()
            .flex()
            .flex_col()
            .child(panel)
            .children(panel_corners(theme, edges))
    });
    let editor_height_drag_terminal = terminal.clone();
    // The drawing toolbar overlays the left edge of the whole center column, so
    // the chart grid and any docked bottom panel share one inset.
    div()
        .h_full()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(PANEL_GAP))
        .overflow_hidden()
        .when(edges.has(PanelEdges::LEFT), |center| {
            center.ml(px(chart_chrome::CHART_CHROME_HEIGHT + PANEL_GAP))
        })
        .child(grid)
        .children(below)
        .on_drag_move::<StudyEditorHeightDrag>(move |event, _, cx| {
            let bottom = f32::from(event.bounds.bottom());
            let available = f32::from(event.bounds.size.height) - BOTTOM_PANEL_MINIMUM_CHART_HEIGHT;
            let height = (bottom - f32::from(event.event.position.y)).min(available);
            editor_height_drag_terminal.update(cx, |terminal, terminal_cx| {
                terminal.set_study_editor_height(height, terminal_cx);
            });
        })
}

/// The active pane's recording replay controls, or else its bar replay controls.
fn docked_replay_panel(
    active_surface: &Entity<WorkspaceSurface>,
    theme: &AerisTheme,
    cx: &App,
) -> Option<AnyElement> {
    super::recording_replay::recording_replay_panel(active_surface, theme, cx)
        .or_else(|| super::bar_replay::bar_replay_panel(active_surface, theme, cx))
}

fn project_working_order_markers(
    state: &WorkspaceSurface,
    store: &trading_store::TradingStore,
    cx: &App,
) -> (
    Vec<aeris_terminal_ui::OrderBookWorkingOrder>,
    Option<aeris_terminal_ui::OrderBookPositionMarker>,
) {
    let selected_account = state.trading_pnl.order_entry.selected_account_id.as_ref();
    let Some((instrument_id, price_scale)) = state
        .order_book
        .read(cx)
        .frame()
        .map(|frame| (frame.instrument_id.as_str(), frame.price_scale))
    else {
        return (Vec::new(), None);
    };
    let view = selected_account
        .zip(aeris_instruments::InstrumentId::try_new(instrument_id.to_string()).ok())
        .and_then(|(account, instrument)| {
            store
                .current()
                .map(|_| store.pane_view(account, &instrument))
        });
    let working_orders = view
        .as_ref()
        .into_iter()
        .flat_map(trading_store::PaneTradingView::orders)
        .filter(|order| order.status.is_open())
        .filter_map(|order| {
            let (side, price) = crate::desktop::order_book_row_price(order)?;
            Some(aeris_terminal_ui::OrderBookWorkingOrder {
                price: price.units(),
                side,
                order_side: order.side,
                quantity: order.quantity.units(),
                quantity_scale: order.quantity.scale(),
            })
        })
        .take(8)
        .collect();
    let position_marker = view.as_ref().and_then(|view| {
        let position = view.positions().next()?;
        // An average entry finer than the book's price grid has no ladder row to mark.
        let price = position
            .position
            .average_entry_price?
            .exact_rescale(price_scale)
            .ok()?;
        let net_quantity = position.position.net_quantity.units();
        if net_quantity == 0 {
            return None;
        }
        let quantity = i64::try_from(net_quantity.unsigned_abs()).ok()?;
        Some(aeris_terminal_ui::OrderBookPositionMarker {
            price: price.units(),
            side: if net_quantity > 0 {
                aeris_terminal_ui::OrderBookLevelSide::Ask
            } else {
                aeris_terminal_ui::OrderBookLevelSide::Bid
            },
            quantity,
            quantity_scale: position.position.net_quantity.scale(),
            point_value: position.point_value,
            currency_scale: position.currency_scale,
        })
    });
    (working_orders, position_marker)
}

/// A completed trading command is information, not a warning; only a failure is raised.
fn trading_result_notice_style(
    is_error: bool,
) -> (
    notification_center::NoticeSeverity,
    notification_center::NoticeTone,
    &'static str,
) {
    if is_error {
        (
            notification_center::NoticeSeverity::Error,
            notification_center::NoticeTone::Loss,
            tr!(panels::TRADING_COMMAND_FAILED),
        )
    } else {
        (
            notification_center::NoticeSeverity::Info,
            notification_center::NoticeTone::Info,
            tr!(panels::TRADING_COMMAND_COMPLETED),
        )
    }
}

/// Apply only a new subscription publication, never a timer or render-path read.
impl TerminalApp {
    pub(super) fn apply_trading_request_results(&mut self, cx: &mut Context<Self>) {
        for (id, origin, result) in self.lifecycle.trading_feedback().take_request_results() {
            let pane = origin.as_ref().and_then(|origin| {
                self.tabs
                    .iter()
                    .flat_map(|workspace| &workspace.panes)
                    .find(|pane| pane.surface.read(cx).trading_pane_token.owns(origin))
                    .map(|pane| pane.surface.clone())
            });
            if let Some(pane) = pane {
                pane.update(cx, |surface, pane_cx| {
                    if let Some(current) = result.stale_order.as_ref() {
                        if let Some(chart) = surface.chart.as_ref() {
                            app_stale_order_notice_and_line(chart, current, pane_cx);
                        } else {
                            post_stale_order_notice(pane_cx);
                        }
                    } else {
                        surface.trading_pnl.feedback = Some(result);
                    }
                    pane_cx.notify();
                });
            } else if let Some(host) = toast_host(self.tabs.active()) {
                self.post_trading_feedback(host, Some(id), result);
                cx.notify();
            }
        }
        let Some(host) = toast_host(self.tabs.active()) else {
            return;
        };
        while let Some(result) = self.lifecycle.trading_feedback().take_unscoped_notice() {
            self.post_trading_feedback(host, None, result);
            cx.notify();
        }
    }

    fn post_trading_feedback(
        &mut self,
        host: ToastStack,
        request: Option<aeris_desktop::trading::RequestId>,
        result: aeris_desktop::trading::TradingCommandFeedback,
    ) {
        use notification_center::NoticeSource;
        let (scope, kind, source) = match request {
            Some(id) => (id.value(), "trading_result", NoticeSource::Trading(id)),
            None => (result.revision, "trading_notice", NoticeSource::Workspace),
        };
        let (severity, tone, title) = trading_result_notice_style(result.is_error);
        self.notices.toaster_mut().post_notice(
            host,
            notification_center::UserNotice {
                key: notification_center::NoticeKey { scope, kind },
                severity,
                tone,
                source,
                title,
                detail: result.message,
                action: None,
                lifetime: notification_center::NoticeLifetime::Timed(Duration::from_secs(6)),
            },
            Instant::now(),
        );
    }

    pub(super) fn refresh_trading_pane_for_selection(
        &self,
        pane: &Entity<WorkspaceSurface>,
        cx: &mut Context<Self>,
    ) {
        let needs_refresh = !trading_projection_current(pane.read(cx));
        if needs_refresh && self.services.trading_store().read(cx).current().is_some() {
            // Selection is rare; the event path is the only regular WorkingSet drain.
            let store = self.services.trading_store().clone();
            pane.update(cx, |state, pane_cx| {
                apply_trading_snapshot(state, &store, pane_cx);
            });
        }
    }

    pub(super) fn apply_trading_publication(&mut self, cx: &mut Context<Self>) {
        let view = self.services.trading_store().update(cx, |store, _| {
            store
                .drain()
                .cloned()
                .map(|snapshot| (snapshot, store.take_resync(), store.take_announcements()))
        });
        let Some((snapshot, resync, announcements)) = view else {
            return;
        };
        let feedback = self.lifecycle.trading_feedback();
        feedback.record_venue_notices(&snapshot.venue_notices);
        if resync {
            self.pages.bottom_panel.invalidate_trading_revision();
        }
        let (changed, accounts_changed) = self
            .pages
            .bottom_panel
            .apply_store(self.services.trading_store().read(cx));
        if changed {
            cx.notify();
        }
        if resync || accounts_changed {
            self.request_history_page(cx);
        }
        self.post_trading_announcements(&announcements, &snapshot, cx);
        for workspace in self.tabs.iter() {
            for pane in &workspace.panes {
                let state = pane.surface.read(cx);
                let selected = state.trading_pnl.order_entry.selected_account_id.as_ref();
                let instrument = state.product.as_ref().and_then(|product| {
                    aeris_instruments::InstrumentId::try_new(product.instrument_id.clone()).ok()
                });
                let changed = self
                    .services
                    .trading_store()
                    .read(cx)
                    .pane_changed(selected, instrument.as_ref());
                if !changed {
                    continue;
                }
                #[cfg(test)]
                self.services.trading_store().read(cx).note_pane_notify();
                pane.surface.update(cx, |state, state_cx| {
                    apply_trading_snapshot(state, self.services.trading_store(), state_cx);
                });
            }
        }
    }
}

/// The pane selection a chart trading projection is computed for.
pub(super) fn pane_trading_selection(
    state: &WorkspaceSurface,
) -> (
    Option<String>,
    Option<aeris_trading::TradingAccountId>,
    ChartTradingVisibilitySettings,
) {
    (
        state
            .product
            .as_ref()
            .map(|product| product.instrument_id.clone()),
        state.trading_pnl.order_entry.selected_account_id.clone(),
        state.chart_trading_visibility,
    )
}

/// Whether the pane's chart already shows the trading projection of its current selection.
pub(super) fn trading_projection_current(state: &WorkspaceSurface) -> bool {
    state.trading_pnl.applied_selection.as_ref() == Some(&pane_trading_selection(state))
}

fn select_available_account(
    state: &mut WorkspaceSurface,
    snapshot: &aeris_trading_runtime::WorkingSet,
) {
    let selectable = |account: &aeris_trading::TradingAccount| {
        account.environment == aeris_trading::AccountEnvironment::Simulated
            || snapshot.connected_broker_accounts.contains(&account.id)
    };
    if state
        .trading_pnl
        .order_entry
        .selected_account_id
        .as_ref()
        .is_none_or(|account_id| {
            !snapshot
                .accounts
                .iter()
                .any(|account| &account.id == account_id && selectable(account))
        })
    {
        state.trading_pnl.order_entry.selected_account_id = snapshot
            .accounts
            .iter()
            .find(|account| {
                account.environment != aeris_trading::AccountEnvironment::Simulated
                    && snapshot.connected_broker_accounts.contains(&account.id)
            })
            .or_else(|| snapshot.accounts.iter().find(|account| selectable(account)))
            .or_else(|| snapshot.accounts.first())
            .map(|account| account.id.clone());
    }
}

fn project_ticket_draft(
    state: &WorkspaceSurface,
    chart_snapshot: &mut Option<ChartTradingSnapshot>,
    state_cx: &App,
) -> Option<String> {
    let draft = state.ticket_limit_draft_order()?;
    let id = draft.id.as_str().to_string();
    let target = chart_snapshot.get_or_insert_with(|| {
        let instrument = state
            .product
            .as_ref()
            .and_then(|product| crate::desktop::chart_instrument_metadata(product, "USD"))
            .unwrap_or_default();
        ChartTradingSnapshot {
            instrument,
            ..ChartTradingSnapshot::default()
        }
    });
    target.orders.extend(
        state
            .ticket_limit_draft_protection(&draft, state_cx)
            .into_iter()
            .flatten(),
    );
    target.orders.push(draft);
    Some(id)
}

pub(super) fn apply_trading_snapshot(
    state: &mut WorkspaceSurface,
    store_entity: &Entity<trading_store::TradingStore>,
    state_cx: &mut Context<WorkspaceSurface>,
) {
    let store = store_entity.read(state_cx);
    let Some(snapshot) = store.current() else {
        return;
    };
    select_available_account(state, snapshot);
    let selected_account_id = state.trading_pnl.order_entry.selected_account_id.clone();
    let instrument = state.product.as_ref().and_then(|product| {
        aeris_instruments::InstrumentId::try_new(product.instrument_id.clone()).ok()
    });
    // A replaying chart shows the replay's own trading in place of the account's.
    let mut chart_snapshot = state
        .bar_replay_chart_trading(state_cx)
        .or_else(|| {
            selected_account_id
                .as_ref()
                .zip(instrument.as_ref())
                .and_then(|(account, instrument)| {
                    crate::desktop::chart_trading_snapshot(
                        snapshot,
                        &store.pane_view(account, instrument),
                        state.product.as_ref(),
                        Some(account),
                    )
                })
        })
        .map(|snapshot| apply_chart_trading_visibility(snapshot, state.chart_trading_visibility));
    let draggable_draft_id = project_ticket_draft(state, &mut chart_snapshot, state_cx);
    let host_overlay =
        crate::desktop::chart_session_plan_overlay(snapshot, selected_account_id.as_ref());
    let session_plan_levels = crate::desktop::chart_session_plan_levels(
        snapshot,
        state.product.as_ref(),
        selected_account_id.as_ref(),
    );
    state.trading_pnl.applied_selection = Some(pane_trading_selection(state));
    let (working_orders, position_marker) = project_working_order_markers(state, store, state_cx);
    state
        .order_book
        .update(state_cx, |order_book, order_book_cx| {
            order_book.set_working_orders(working_orders, order_book_cx);
            order_book.set_position_marker(position_marker, order_book_cx);
        });
    if let Some(chart) = state.chart.as_ref() {
        chart.update(state_cx, |chart, _| {
            chart.set_draggable_draft_order_id(draggable_draft_id);
        });
        refresh_chart_trading_projection(
            chart,
            chart_snapshot,
            host_overlay,
            session_plan_levels,
            state_cx,
        );
    }
    state_cx.notify();
}

pub(super) fn refresh_chart_trading_projection(
    chart: &Entity<AerisChartView>,
    trading: Option<ChartTradingSnapshot>,
    host_overlay: ChartHostOverlaySnapshot,
    session_plan_levels: Vec<(f64, String)>,
    cx: &mut Context<WorkspaceSurface>,
) {
    // `None` is authoritative too: it means the selected account/product no longer projects any
    // trading state. Leaving the previous snapshot installed is how cancelled/deleted practice
    // orders can appear to remain stuck on the chart after the runtime has already removed them.
    let trading = authoritative_chart_trading_projection(trading);
    let mut failed = false;
    if chart.read(cx).trading_snapshot() != trading {
        failed |= chart
            .update(cx, |chart, chart_cx| {
                let result = chart.set_trading_snapshot(trading);
                if result.is_ok() {
                    chart_cx.notify();
                }
                result
            })
            .is_err();
    }
    if chart.read(cx).host_overlay() != host_overlay {
        failed |= chart
            .update(cx, |chart, chart_cx| {
                let result = chart.set_host_overlay(host_overlay);
                if result.is_ok() {
                    chart_cx.notify();
                }
                result
            })
            .is_err();
    }
    if chart.read(cx).session_plan_levels() != session_plan_levels {
        failed |= chart
            .update(cx, |chart, chart_cx| {
                let result = chart.replace_session_plan_levels(session_plan_levels);
                if result.is_ok() {
                    chart_cx.notify();
                }
                result
            })
            .is_err();
    }
    if failed {
        aeris_observability::diagnostic!("Aeris chart trading projection could not be applied");
        WorkspaceSurface::post_indicator_failure(
            "trading_projection",
            tr!(panels::CHART_TRADING_UNAVAILABLE),
            tr!(panels::CHART_TRADING_UNAVAILABLE_DETAIL),
            cx,
        );
    } else {
        WorkspaceSurface::clear_indicator_failure("trading_projection", cx);
    }
}

fn authoritative_chart_trading_projection(
    trading: Option<ChartTradingSnapshot>,
) -> ChartTradingSnapshot {
    trading.unwrap_or_default()
}

pub(crate) fn apply_chart_trading_visibility(
    mut trading: ChartTradingSnapshot,
    visibility: ChartTradingVisibilitySettings,
) -> ChartTradingSnapshot {
    if !visibility.show_order_management_lines {
        trading.positions.clear();
        trading.orders.clear();
    }
    if !visibility.show_execution_marks {
        trading.executions.clear();
    }
    trading
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completed_trading_commands_notify_as_info_and_failures_as_errors() {
        assert_eq!(
            trading_result_notice_style(false),
            (
                notification_center::NoticeSeverity::Info,
                notification_center::NoticeTone::Info,
                "Trading command completed",
            )
        );
        assert_eq!(
            trading_result_notice_style(true),
            (
                notification_center::NoticeSeverity::Error,
                notification_center::NoticeTone::Loss,
                "Trading command failed",
            )
        );
    }

    #[test]
    fn absent_authoritative_trading_projection_clears_stale_chart_state() {
        let stale = ChartTradingSnapshot {
            orders: vec![aeris_chart_integration::ChartWorkingOrder {
                id: aeris_chart_integration::ChartOrderId::new("stale-order").expect("order id"),
                account_id: None,
                pane_index: 0,
                price_scale: aeris_chart_integration::ChartTradingPriceScale::Right,
                side: aeris_chart_integration::ChartOrderSide::Buy,
                kind: aeris_chart_integration::ChartOrderKind::Limit,
                role: aeris_chart_integration::ChartOrderRole::Working,
                status: aeris_chart_integration::ChartOrderStatus::Working,
                price: 100.0,
                stop_price: None,
                trailing_trigger_price: None,
                break_even_trigger_price: None,
                quantity: 1.0,
                filled_quantity: 0.0,
                position_id: None,
                parent_order_id: None,
                bracket_id: None,
                oco_group_id: None,
                revision: 1,
                annotations: Vec::new(),
            }],
            ..ChartTradingSnapshot::default()
        };
        assert_eq!(stale.orders.len(), 1);

        let cleared = authoritative_chart_trading_projection(None);
        assert_eq!(
            cleared.orders,
            [] as [aeris_chart_integration::ChartWorkingOrder; 0]
        );
        assert_eq!(
            cleared.positions,
            [] as [aeris_chart_integration::ChartTradingPosition; 0]
        );
    }

    #[test]
    fn chart_trading_visibility_filters_presentation_without_mutating_runtime_truth() {
        let snapshot = ChartTradingSnapshot {
            positions: vec![aeris_chart_integration::ChartTradingPosition {
                id: aeris_chart_integration::ChartPositionId::new("position:test")
                    .expect("position id"),
                account_id: None,
                pane_index: 0,
                price_scale: aeris_chart_integration::ChartTradingPriceScale::Right,
                side: aeris_chart_integration::ChartPositionSide::Long,
                average_price: 100.0,
                quantity: 1.0,
                display_pnl: Some(0.0),
                currency: Some("USD".to_string()),
                annotations: Vec::new(),
            }],
            executions: vec![aeris_chart_integration::ChartTradingExecution {
                id: aeris_chart_integration::ChartExecutionId::new("execution:test")
                    .expect("execution id"),
                account_id: None,
                pane_index: 0,
                price_scale: aeris_chart_integration::ChartTradingPriceScale::Right,
                side: aeris_chart_integration::ChartOrderSide::Buy,
                kind: aeris_chart_integration::ChartExecutionKind::PartialFill,
                time: 1,
                price: 100.0,
                quantity: 1.0,
                order_id: None,
                position_id: None,
                marker_shape: aeris_chart_integration::ChartExecutionMarkerShape::default(),
                size_by_quantity: false,
            }],
            ..ChartTradingSnapshot::default()
        };

        let filtered = apply_chart_trading_visibility(
            snapshot.clone(),
            ChartTradingVisibilitySettings {
                show_order_management_lines: false,
                show_execution_marks: true,
                ..ChartTradingVisibilitySettings::default()
            },
        );
        assert_eq!(
            filtered.positions,
            [] as [aeris_chart_integration::ChartTradingPosition; 0]
        );
        assert_eq!(filtered.executions.len(), 1);
        assert_eq!(snapshot.positions.len(), 1);

        let filtered = apply_chart_trading_visibility(
            snapshot,
            ChartTradingVisibilitySettings {
                show_order_management_lines: true,
                show_execution_marks: false,
                ..ChartTradingVisibilitySettings::default()
            },
        );
        assert_eq!(filtered.positions.len(), 1);
        assert_eq!(
            filtered.executions,
            [] as [aeris_chart_integration::ChartTradingExecution; 0]
        );
    }
}
