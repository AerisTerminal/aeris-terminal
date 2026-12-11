use super::*;
use aeris_localization::{chart_menu, tr};

/// What the window lends a pane's header menus: the Connections tab it drives and the saved
/// indicator templates the indicator menu offers.
#[derive(Clone, Copy)]
pub(super) struct ChromeOverlayHost<'a> {
    pub(super) connections: accounts_panel::ConnectionsView<'a>,
    pub(super) indicator_templates: &'a [WorkspaceIndicatorTemplateState],
}

impl<'a> ChromeOverlayHost<'a> {
    fn indicator_dialog_templates(self) -> IndicatorDialogTemplates<'a> {
        IndicatorDialogTemplates {
            terminal: self.connections.terminal,
            saved: self.indicator_templates,
        }
    }
}

pub(super) fn chrome_overlay_layer(
    app_state: &WorkspaceSurface,
    app: &Entity<WorkspaceSurface>,
    host: ChromeOverlayHost<'_>,
    theme: &AerisTheme,
    chrome_height: f32,
    viewport: gpui::Size<Pixels>,
    cx: &App,
) -> Option<AnyElement> {
    let overlay = app_state.chrome.overlay()?;
    let compact_panel = matches!(
        overlay,
        ChromeOverlay::Timeframe
            | ChromeOverlay::QuickTimeframe
            | ChromeOverlay::ChartType
            | ChromeOverlay::TimeZone
    );
    let anchored_menu = matches!(
        overlay,
        ChromeOverlay::Timeframe | ChromeOverlay::ChartType | ChromeOverlay::TimeZone
    );
    let quick_timeframe = overlay == ChromeOverlay::QuickTimeframe;
    // Menu overlays draw their own `MenuPanel` surfaces; the frame only places and animates them.
    let menu_overlay = matches!(
        overlay,
        ChromeOverlay::Timeframe | ChromeOverlay::ChartType | ChromeOverlay::TimeZone
    );
    let extent = chrome_menu_extent(viewport, chrome_height);
    // The Accounts panel floats over the whole window, centered until it is dragged.
    let floating = (overlay == ChromeOverlay::Accounts)
        .then(|| accounts_panel::accounts_panel_bounds(app_state, viewport));
    let menu_left = compact_menu_left(overlay, app_state, viewport);
    let animation_origin =
        chrome_overlay_animation_origin(overlay, app_state, menu_left, viewport, floating);
    let phase = app_state.chrome.overlay_phase();
    let generation = app_state.chrome.overlay_generation();
    let closing = phase == ChromeOverlayPhase::Closing;
    let panel = chrome_overlay_content(app_state, app, overlay, host, extent, viewport, theme, cx);
    let close_app = app.clone();
    let move_app = app.clone();
    let panel = chrome_overlay_panel(
        panel,
        theme,
        ChromeOverlayPanelStyle {
            interval_popup: compact_panel,
            surface: if menu_overlay {
                ChromeOverlaySurface::Frameless
            } else if matches!(
                overlay,
                ChromeOverlay::Instrument | ChromeOverlay::Indicator | ChromeOverlay::Accounts
            ) {
                ChromeOverlaySurface::Primary
            } else {
                ChromeOverlaySurface::Floating
            },
        },
        closing,
        generation,
        phase,
        animation_origin,
    );
    let panel = match floating {
        Some(bounds) => div()
            .absolute()
            .left(bounds.origin.x)
            .top(bounds.origin.y)
            .child(panel)
            .into_any_element(),
        None => panel.into_any_element(),
    };
    Some(
        div()
            .id("chrome_overlay_scrim")
            .absolute()
            .map(|scrim| match floating {
                Some(_) => scrim.top_0(),
                None => scrim.top(px(chrome_height)),
            })
            .left_0()
            .right_0()
            .bottom_0()
            .occlude()
            .flex()
            .when(anchored_menu, |scrim| {
                scrim.items_start().justify_start().pl(menu_left)
            })
            .when(quick_timeframe, |scrim| {
                scrim
                    .items_start()
                    .justify_center()
                    .pt(px(QUICK_TIMEFRAME_POPUP_TOP))
            })
            .when(
                !anchored_menu && !quick_timeframe && floating.is_none(),
                |scrim| scrim.items_center().justify_center(),
            )
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                close_app.update(cx, |app, app_cx| {
                    app.close_chrome_overlay(window, app_cx);
                });
                cx.stop_propagation();
            })
            .on_drag_move::<accounts_panel::AccountsPanelMoveDrag>(move |event, _, cx| {
                move_app.update(cx, |app, app_cx| {
                    app.move_accounts_panel(event.event.position, app_cx);
                });
            })
            .child(panel)
            .into_any_element(),
    )
}

fn chrome_overlay_animation_origin(
    overlay: ChromeOverlay,
    app_state: &WorkspaceSurface,
    menu_left: Pixels,
    viewport: gpui::Size<Pixels>,
    floating: Option<Bounds<Pixels>>,
) -> PopupAnimationOrigin {
    let trigger = app_state.chrome.overlay_trigger_position().or_else(|| {
        let trigger = match overlay {
            ChromeOverlay::Timeframe | ChromeOverlay::QuickTimeframe => ChromeTrigger::Timeframe,
            ChromeOverlay::ChartType => ChromeTrigger::ChartType,
            ChromeOverlay::TimeZone => ChromeTrigger::TimeZone,
            ChromeOverlay::Accounts => ChromeTrigger::Accounts,
            ChromeOverlay::Instrument | ChromeOverlay::Indicator => return None,
        };
        app_state
            .chrome
            .trigger_bounds(trigger)
            .map(|bounds| bounds.center())
    });
    let Some(trigger) = trigger else {
        return PopupAnimationOrigin::new(0.5, 0.0);
    };

    let (left, width) = match overlay {
        ChromeOverlay::Timeframe => {
            let groups = timeframe_menu_groups(app_state.available_intervals());
            let flyout = app_state.chrome.timeframe_flyout().and_then(|group| {
                let index = groups.iter().position(|item| *item == group)?;
                Some((
                    index,
                    timeframe_group_intervals(group, app_state.available_intervals()).len(),
                ))
            });
            (menu_left, timeframe_overlay_extent(groups.len(), flyout).0)
        }
        ChromeOverlay::ChartType => (menu_left, TIMEFRAME_MENU_WIDTH),
        ChromeOverlay::TimeZone => (menu_left, TIME_ZONE_MENU_WIDTH),
        ChromeOverlay::Accounts => {
            return floating.map_or(PopupAnimationOrigin::new(0.5, 0.0), |bounds| {
                PopupAnimationOrigin::from_trigger(trigger, bounds)
            });
        }
        ChromeOverlay::QuickTimeframe => (
            ((viewport.width - px(QUICK_TIMEFRAME_POPUP_WIDTH)) / 2.0).max(px(0.0)),
            QUICK_TIMEFRAME_POPUP_WIDTH,
        ),
        ChromeOverlay::Instrument | ChromeOverlay::Indicator => {
            let viewport_width: f32 = viewport.width.into();
            let trigger_x: f32 = trigger.x.into();
            return PopupAnimationOrigin::new(
                if viewport_width > 0.0 {
                    trigger_x / viewport_width
                } else {
                    0.5
                },
                0.0,
            );
        }
    };
    let left: f32 = left.into();
    let trigger_x: f32 = trigger.x.into();
    PopupAnimationOrigin::new((trigger_x - left) / width.max(1.0), 0.0)
}

pub(super) fn compact_menu_left(
    overlay: ChromeOverlay,
    app_state: &WorkspaceSurface,
    viewport: gpui::Size<Pixels>,
) -> Pixels {
    let (trigger, width) = match overlay {
        ChromeOverlay::ChartType => (
            app_state.chrome.trigger_bounds(ChromeTrigger::ChartType),
            TIMEFRAME_MENU_WIDTH,
        ),
        ChromeOverlay::TimeZone => (
            app_state.chrome.trigger_bounds(ChromeTrigger::TimeZone),
            TIME_ZONE_MENU_WIDTH,
        ),
        ChromeOverlay::Timeframe => {
            let intervals = app_state.available_intervals();
            let groups = timeframe_menu_groups(intervals);
            let flyout = app_state.chrome.timeframe_flyout().and_then(|group| {
                let index = groups.iter().position(|item| *item == group)?;
                Some((index, timeframe_group_intervals(group, intervals).len()))
            });
            (
                app_state.chrome.trigger_bounds(ChromeTrigger::Timeframe),
                timeframe_overlay_extent(groups.len(), flyout).0,
            )
        }
        ChromeOverlay::QuickTimeframe => (
            app_state.chrome.trigger_bounds(ChromeTrigger::Timeframe),
            QUICK_TIMEFRAME_POPUP_WIDTH,
        ),
        ChromeOverlay::Instrument | ChromeOverlay::Indicator | ChromeOverlay::Accounts => {
            return px(0.0);
        }
    };
    clamp_anchored_menu_left(timeframe_overlay_left(trigger), viewport, width)
}

/// Anchored menus open under their header trigger, so a trigger near the right edge would run a
/// wide panel off-screen. Slide the panel back inside the window instead of clipping it.
pub(super) fn clamp_anchored_menu_left(
    left: Pixels,
    viewport: gpui::Size<Pixels>,
    width: f32,
) -> Pixels {
    let margin = px(OVERLAY_EDGE_MARGIN);
    let max_left = (viewport.width - px(width) - margin).max(px(0.0));
    left.min(max_left).max(px(0.0))
}

#[allow(clippy::too_many_arguments)] // each parameter is a distinct overlay-rendering input (state, host, extent, viewport, theme, context).
pub(super) fn chrome_overlay_content(
    app_state: &WorkspaceSurface,
    app: &Entity<WorkspaceSurface>,
    overlay: ChromeOverlay,
    host: ChromeOverlayHost<'_>,
    extent: super::chrome_menu::ChromeMenuExtent,
    viewport: gpui::Size<Pixels>,
    theme: &AerisTheme,
    cx: &App,
) -> AnyElement {
    let pending = app_state.chart_pane_controller.selection_in_progress();
    match overlay {
        ChromeOverlay::Instrument => instrument_dialog_content(
            app,
            extent,
            &InstrumentSelectorState {
                label: terminal_instrument_label(app_state),
                message: app_state.symbol_selector_status(),
                instruments: app_state.instrument_entries(cx),
                input: app_state.symbol_entry.input().cloned(),
                availability: InstrumentSelectorAvailability {
                    selection_pending: app_state.market_state.symbol_selection_pending,
                    enabled: true,
                },
                provider: app_state.provider,
                scope: app_state.symbol_entry.browser().scope(),
                menu: InstrumentSelectorMenu {
                    keyboard_selection: app_state.chrome.selection(),
                    keyboard_active: app_state.chrome.list_keyboard_active(),
                },
                scroll: app_state.scrolls.instrument.clone(),
                target: app_state.symbol_entry.target(),
                connect_provider: app_state
                    .symbol_entry
                    .browser()
                    .scoped_provider()
                    .filter(|provider| host.connections.data.disconnected(*provider)),
                provider_menu_open: app_state.chrome.symbol_provider_menu_open(),
                flyout_provider: app_state.chrome.symbol_scope_flyout_provider(),
                learned_exchanges: app_state
                    .symbol_entry
                    .browser()
                    .learned_exchanges()
                    .to_vec(),
                search_categories: app_state.chart_chrome.symbol_search_categories,
            },
            theme,
        )
        .into_any_element(),
        ChromeOverlay::Indicator => indicator_dialog_content(
            app,
            IndicatorDialogState {
                extent,
                input: &app_state.indicator_input,
                section: app_state.chrome.indicator_section(),
                keyboard_selection: app_state.chrome.selection(),
                keyboard_active: app_state.chrome.list_keyboard_active(),
                scroll: &app_state.scrolls.indicator,
                templates: host.indicator_dialog_templates(),
            },
            theme,
            cx,
        )
        .into_any_element(),
        ChromeOverlay::Timeframe => timeframe_overlay_content(
            app,
            app_state.available_intervals(),
            TimeframeOverlayState {
                selected: app_state.selected_interval(),
                flyout: app_state.chrome.timeframe_flyout(),
                keyboard_selection: app_state.chrome.selection(),
                keyboard_active: app_state.chrome.timeframe_flyout_keyboard(),
                pending,
                favorites: app_state.chart_chrome.timeframe_favorites,
            },
            theme,
        )
        .into_any_element(),
        ChromeOverlay::QuickTimeframe => quick_timeframe_overlay_content(
            &app_state.timeframe_input,
            app_state.chrome.quick_timeframe_error(),
            theme,
        )
        .into_any_element(),
        ChromeOverlay::ChartType => chart_type_overlay_content(
            app,
            &super::provider_chart_types(app_state.provider),
            app_state.chart_type(cx),
            app_state.chrome.selection(),
            theme,
        )
        .into_any_element(),
        ChromeOverlay::TimeZone => {
            time_zone_overlay_content(app_state, app, theme, cx).into_any_element()
        }
        ChromeOverlay::Accounts => {
            let store = app_state.lifecycle.trading_store();
            let working_set = store.as_ref().and_then(|store| store.read(cx).current());
            accounts_panel::accounts_panel_content(
                app_state,
                app,
                host.connections,
                working_set,
                accounts_panel::accounts_panel_size(viewport),
                theme,
                cx,
            )
            .into_any_element()
        }
    }
}

/// Chrome overlays are flat surfaces: none casts a shadow. The quick timeframe popup
/// marks focus with its `ring-primary` input border instead.
#[derive(Clone, Copy)]
pub(super) struct ChromeOverlayPanelStyle {
    interval_popup: bool,
    surface: ChromeOverlaySurface,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ChromeOverlaySurface {
    /// The content is one or more `MenuPanel`s that draw their own `surface-secondary` surface.
    Frameless,
    /// Full searchable menus and workspace overlays (Symbol menu, Indicator menu, Accounts):
    /// the primary `surface` with a 1px `border` edge.
    Primary,
    /// Compact popups (such as the quick timeframe popup): the floating-layer `popover_surface`.
    Floating,
}

pub(super) fn chrome_overlay_panel(
    content: AnyElement,
    theme: &AerisTheme,
    style: ChromeOverlayPanelStyle,
    closing: bool,
    generation: u64,
    phase: ChromeOverlayPhase,
    animation_origin: PopupAnimationOrigin,
) -> impl IntoElement {
    let enter_offset = animation_origin.enter_offset();
    // Toolbar dropdowns take the default radius, like every menu.
    let radius = px(f32::from(RadiusToken::Df.logical_pixels()));
    let frameless = style.surface == ChromeOverlaySurface::Frameless;
    div()
        .id("chrome_overlay_panel")
        .relative()
        .flex_none()
        .map(|panel| match style.surface {
            ChromeOverlaySurface::Frameless => panel.max_h_full(),
            ChromeOverlaySurface::Primary => primary_overlay_surface(panel, theme, radius),
            ChromeOverlaySurface::Floating => popover_surface(panel, theme, radius),
        })
        .when(style.interval_popup && !frameless, |panel| {
            panel.max_h_full().overflow_y_scroll()
        })
        .when(!style.interval_popup, |panel| {
            panel.max_h_full().overflow_hidden()
        })
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(content)
        .children(closing.then(|| {
            div()
                .id("chrome_overlay_closing_blocker")
                .absolute()
                .top_0()
                .right_0()
                .bottom_0()
                .left_0()
                .occlude()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        }))
        .with_animation(
            ("chrome_overlay_transition", generation),
            Animation::new(if closing {
                CHROME_OVERLAY_EXIT_DURATION
            } else {
                CHROME_OVERLAY_TRANSITION_DURATION
            })
            .with_easing(ease_out_quint()),
            move |panel, delta| {
                let progress = chrome_overlay_progress(phase, delta);
                panel
                    .opacity(0.3 + 0.7 * progress)
                    .top(px(enter_offset.y * (1.0 - progress)))
            },
        )
}

pub(super) fn timeframe_overlay_left(trigger_bounds: Option<Bounds<Pixels>>) -> Pixels {
    trigger_bounds.map_or(px(0.0), |bounds| bounds.origin.x.max(px(0.0)))
}

pub(super) fn timeframe_flyout_offset(group_index: usize) -> f32 {
    CHART_CONTEXT_MENU_ROW_HEIGHT * bounded_menu_count(group_index)
}

pub(super) fn timeframe_flyout_height(interval_count: usize) -> f32 {
    overlay_height(bounded_menu_count(interval_count))
}

fn bounded_menu_count(count: usize) -> f32 {
    f32::from(u16::try_from(count).unwrap_or(u16::MAX))
}

pub(super) fn timeframe_overlay_extent(
    group_count: usize,
    flyout: Option<(usize, usize)>,
) -> (f32, f32) {
    let root_height = overlay_height(bounded_menu_count(group_count));
    let Some((group_index, interval_count)) = flyout else {
        return (TIMEFRAME_MENU_WIDTH, root_height);
    };
    (
        TIMEFRAME_MENU_WIDTH + TIMEFRAME_FLYOUT_GAP + TIMEFRAME_FLYOUT_WIDTH,
        root_height
            .max(timeframe_flyout_offset(group_index) + timeframe_flyout_height(interval_count)),
    )
}

#[derive(Clone, Copy)]
pub(super) struct TimeframeOverlayState {
    selected: ChartInterval,
    flyout: Option<TimeframeMenuGroup>,
    keyboard_selection: usize,
    keyboard_active: bool,
    pending: bool,
    favorites: chart_chrome::TimeframeFavorites,
}

pub(super) fn timeframe_overlay_content(
    app: &Entity<WorkspaceSurface>,
    intervals: &[ChartInterval],
    state: TimeframeOverlayState,
    theme: &AerisTheme,
) -> impl IntoElement {
    let colors = theme.colors;
    let groups = timeframe_menu_groups(intervals);
    let flyout_layout = state.flyout.and_then(|group| {
        groups.iter().position(|item| *item == group).map(|index| {
            (
                group,
                index,
                timeframe_group_intervals(group, intervals).len(),
            )
        })
    });
    let (width, height) = timeframe_overlay_extent(
        groups.len(),
        flyout_layout.map(|(_, index, count)| (index, count)),
    );
    let mut root = MenuPanel::new("timeframe_overlay_root", MenuPlacement::InFlow, theme)
        .width(px(TIMEFRAME_MENU_WIDTH));
    for (index, group) in groups.into_iter().enumerate() {
        let active_in_group = timeframe_group_intervals(group, intervals)
            .into_iter()
            .find(|interval| *interval == state.selected)
            .map(ChartInterval::label);
        let highlighted = state.flyout == Some(group)
            || (state.flyout.is_none() && state.keyboard_selection == index);
        root = root.child(timeframe_group_row(
            app,
            group,
            TimeframeGroupRowState {
                active_label: active_in_group,
                open: highlighted,
                pending: state.pending,
            },
            theme,
        ));
    }

    let mut overlay = div()
        .id("timeframe_overlay")
        .relative()
        .flex_none()
        .w(px(width))
        .h(px(height))
        .occlude()
        .text_color(gpui_color(colors.text_default))
        .child(timeframe_hover_region(
            app,
            "timeframe_overlay_root_region",
            root,
        ));
    if let Some((group, index, count)) = flyout_layout {
        let flyout_height = timeframe_flyout_height(count);
        let bridge_app = app.clone();
        overlay = overlay
            .child(
                div()
                    .id("timeframe_overlay_hover_bridge")
                    .absolute()
                    .left(px(TIMEFRAME_MENU_WIDTH))
                    .top_0()
                    .bottom_0()
                    .w(px(TIMEFRAME_FLYOUT_GAP))
                    .occlude()
                    .on_hover(move |hovered, window, cx| {
                        bridge_app.update(cx, |app, app_cx| {
                            app.hover_timeframe_menu_region(*hovered, window, app_cx);
                        });
                    }),
            )
            .child(timeframe_flyout_host(
                app,
                intervals,
                state,
                group,
                index,
                flyout_height,
                theme,
            ));
    }
    overlay
}

fn timeframe_flyout_host(
    app: &Entity<WorkspaceSurface>,
    intervals: &[ChartInterval],
    state: TimeframeOverlayState,
    group: TimeframeMenuGroup,
    index: usize,
    flyout_height: f32,
    theme: &AerisTheme,
) -> Stateful<Div> {
    let animation_origin = PopupAnimationOrigin::new(
        0.0,
        (CHART_CONTEXT_MENU_ROW_HEIGHT / 2.0 / flyout_height).clamp(0.0, 1.0),
    );
    div()
        .id("timeframe_overlay_flyout_host")
        .absolute()
        .left(px(TIMEFRAME_MENU_WIDTH + TIMEFRAME_FLYOUT_GAP))
        .top(px(timeframe_flyout_offset(index)))
        .w(px(TIMEFRAME_FLYOUT_WIDTH))
        .h(px(flyout_height))
        .flex_none()
        .child(animate_popup_from_origin(
            timeframe_flyout_panel(app, intervals, group, state, theme),
            ("timeframe_flyout_enter", group as usize),
            animation_origin,
        ))
}

pub(super) fn timeframe_flyout_panel(
    app: &Entity<WorkspaceSurface>,
    intervals: &[ChartInterval],
    group: TimeframeMenuGroup,
    state: TimeframeOverlayState,
    theme: &AerisTheme,
) -> Stateful<Div> {
    let selected = state.selected;
    let keyboard_index = state.keyboard_active.then_some(state.keyboard_selection);
    let mut panel = MenuPanel::new(
        ("timeframe_overlay_flyout", group as usize),
        MenuPlacement::InFlow,
        theme,
    )
    .width(px(TIMEFRAME_FLYOUT_WIDTH));
    for (index, interval) in timeframe_group_intervals(group, intervals)
        .into_iter()
        .enumerate()
    {
        panel = panel.child(timeframe_overlay_row(
            app,
            interval,
            index,
            TimeframeRowState {
                active: timeframe_flyout_row_is_active(interval, selected, keyboard_index, index),
                selected: interval == selected,
                pending: state.pending,
            },
            state.favorites.contains(interval),
            theme,
        ));
    }
    timeframe_hover_region(app, "timeframe_overlay_flyout_region", panel)
}

/// The timeframe root list and its flyout keep the menu open while the pointer is over either
/// of them or the bridge between them.
fn timeframe_hover_region(
    app: &Entity<WorkspaceSurface>,
    id: &'static str,
    panel: MenuPanel,
) -> Stateful<Div> {
    let hover = app.clone();
    div()
        .id(id)
        .flex_none()
        .on_hover(move |hovered, window, cx| {
            hover.update(cx, |app, app_cx| {
                app.hover_timeframe_menu_region(*hovered, window, app_cx);
            });
        })
        .child(panel)
}

pub(super) fn timeframe_flyout_row_is_active(
    interval: ChartInterval,
    selected: ChartInterval,
    keyboard_index: Option<usize>,
    row_index: usize,
) -> bool {
    interval == selected || keyboard_index == Some(row_index)
}

pub(super) fn chart_type_overlay_content(
    app: &Entity<WorkspaceSurface>,
    chart_types: &[ChartType],
    selected: ChartType,
    keyboard_selection: usize,
    theme: &AerisTheme,
) -> impl IntoElement {
    MenuPanel::new("chart_type_overlay", MenuPlacement::InFlow, theme)
        .width(px(TIMEFRAME_MENU_WIDTH))
        .max_height(relative(1.0))
        .children(
            chart_types
                .iter()
                .copied()
                .enumerate()
                .map(|(index, chart_type)| {
                    chart_type_overlay_row(
                        app,
                        chart_type,
                        index,
                        ChartTypeRowState {
                            selected: selected == chart_type,
                            keyboard: keyboard_selection == index,
                        },
                        theme,
                    )
                }),
        )
}

pub(super) fn time_zone_overlay_content(
    app_state: &WorkspaceSurface,
    app: &Entity<WorkspaceSurface>,
    theme: &AerisTheme,
    cx: &App,
) -> impl IntoElement {
    let colors = theme.colors;
    let matches = app_state.time_zone_matches(cx);
    let selected = app_state.chart_time_zone_id();
    let utc_seconds = app_state
        .lifecycle
        .clock()
        .wall_unix_nanos()
        .div_euclid(1_000_000_000);
    let rows = matches.into_iter().enumerate().map(|(index, time_zone)| {
        let row_app = app.clone();
        let display_name = time_zone.replace('_', " ");
        let badge = AerisChartView::time_zone_badge_label(time_zone, utc_seconds)
            .unwrap_or_else(|| "UTC".to_string());
        // The UTC badge and the current-zone check share the trailing slot.
        MenuRow::compact(("time_zone_row", index), display_name, theme)
            .highlighted(app_state.chrome.selection() == index)
            .on_click(move |_, window, cx| {
                row_app.update(cx, |app, app_cx| {
                    if app.set_chart_time_zone(time_zone, app_cx) {
                        app.close_chrome_overlay(window, app_cx);
                    }
                });
            })
            .trailing(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(time_zone_badge(badge, theme))
                    .when(time_zone == selected, |trailing| {
                        trailing.child(
                            header_icon(HugeIcon::CheckIcon)
                                .with_size(px(16.0))
                                .color(gpui_color(colors.text_default)),
                        )
                    }),
            )
    });
    MenuPanel::new("time_zone_overlay", MenuPlacement::InFlow, theme)
        .width(px(TIME_ZONE_MENU_WIDTH))
        .max_height(px(TIME_ZONE_MENU_MAX_HEIGHT))
        .header(
            div()
                .p_2()
                .border_b(platform_border_width(theme))
                .border_color(gpui_color(colors.border_secondary))
                .child(Input::new(&app_state.time_zone_input).platform(theme)),
        )
        .track_scroll(&app_state.scrolls.time_zone)
        .children(rows)
}

fn time_zone_badge(label: String, theme: &AerisTheme) -> impl IntoElement {
    let colors = theme.colors;
    div()
        .flex_none()
        .h(px(18.0))
        .px(px(6.0))
        .flex()
        .items_center()
        .rounded(px(f32::from(RadiusToken::Df.logical_pixels())))
        .border_1()
        .border_color(gpui_color(colors.border_secondary))
        .bg(gpui_color(colors.surface_secondary))
        .map(numeric_text)
        .text_xs()
        .text_color(gpui_color(colors.text_tertiary))
        .child(label)
}

pub(super) fn quick_timeframe_overlay_content(
    input: &Entity<InputState>,
    error: Option<&str>,
    theme: &AerisTheme,
) -> impl IntoElement {
    div()
        .w(px(QUICK_TIMEFRAME_POPUP_WIDTH))
        .flex()
        .flex_col()
        .gap_2()
        .p_3()
        .child(
            div()
                .w_full()
                .text_center()
                .text_sm()
                .font_weight(platform_font_weight(TypographyRole::Strong))
                .child(tr!(chart_menu::TIME_FRAME)),
        )
        .child(
            div()
                .w_full()
                .h(px(58.0))
                .text_size(px(18.0))
                .font_weight(platform_font_weight(TypographyRole::Normal))
                .child(
                    Input::new(input)
                        .appearance(true)
                        .bordered(true)
                        .focus_bordered(true)
                        .platform(theme)
                        .invalid(error.is_some())
                        .flex_1(),
                ),
        )
        .children(error.map(|error| {
            div()
                .id("quick_timeframe_error")
                .w_full()
                .text_xs()
                .text_color(gpui_color(theme.colors.text_danger))
                .role(Role::Alert)
                .child(error.to_string())
        }))
}

pub(super) const fn timeframe_interval_group(interval: ChartInterval) -> TimeframeMenuGroup {
    match interval {
        ChartInterval::Tick100 => TimeframeMenuGroup::Ticks,
        ChartInterval::Second1
        | ChartInterval::Second5
        | ChartInterval::Second10
        | ChartInterval::Second15
        | ChartInterval::Second30
        | ChartInterval::Second45 => TimeframeMenuGroup::Seconds,
        ChartInterval::Minute1
        | ChartInterval::Minute2
        | ChartInterval::Minute3
        | ChartInterval::Minute5
        | ChartInterval::Minute10
        | ChartInterval::Minute15
        | ChartInterval::Minute30
        | ChartInterval::Minute45 => TimeframeMenuGroup::Minutes,
        ChartInterval::Hour1
        | ChartInterval::Hour2
        | ChartInterval::Hour3
        | ChartInterval::Hour4
        | ChartInterval::Hour6
        | ChartInterval::Hour8
        | ChartInterval::Hour12 => TimeframeMenuGroup::Hours,
        ChartInterval::Day1 | ChartInterval::Day2 | ChartInterval::Day3 | ChartInterval::Day5 => {
            TimeframeMenuGroup::Days
        }
        ChartInterval::Week1 | ChartInterval::Week2 => TimeframeMenuGroup::Weeks,
        ChartInterval::Month1
        | ChartInterval::Month3
        | ChartInterval::Month6
        | ChartInterval::Month12 => TimeframeMenuGroup::Months,
    }
}

pub(super) fn timeframe_menu_groups(intervals: &[ChartInterval]) -> Vec<TimeframeMenuGroup> {
    let mut groups = Vec::new();
    for interval in intervals.iter().copied() {
        let group = timeframe_interval_group(interval);
        if groups.last() != Some(&group) {
            groups.push(group);
        }
    }
    groups
}

pub(super) fn timeframe_group_intervals(
    group: TimeframeMenuGroup,
    intervals: &[ChartInterval],
) -> Vec<ChartInterval> {
    intervals
        .iter()
        .copied()
        .filter(|interval| timeframe_interval_group(*interval) == group)
        .collect()
}

pub(super) fn timeframe_menu_row_label(interval: ChartInterval) -> &'static str {
    match interval {
        ChartInterval::Tick100 => tr!(chart_menu::INTERVAL_100_TICKS),
        ChartInterval::Second1 => tr!(chart_menu::INTERVAL_1_SECOND),
        ChartInterval::Second5 => tr!(chart_menu::INTERVAL_5_SECONDS),
        ChartInterval::Second10 => tr!(chart_menu::INTERVAL_10_SECONDS),
        ChartInterval::Second15 => tr!(chart_menu::INTERVAL_15_SECONDS),
        ChartInterval::Second30 => tr!(chart_menu::INTERVAL_30_SECONDS),
        ChartInterval::Second45 => tr!(chart_menu::INTERVAL_45_SECONDS),
        ChartInterval::Minute1 => tr!(chart_menu::INTERVAL_1_MINUTE),
        ChartInterval::Minute2 => tr!(chart_menu::INTERVAL_2_MINUTES),
        ChartInterval::Minute3 => tr!(chart_menu::INTERVAL_3_MINUTES),
        ChartInterval::Minute5 => tr!(chart_menu::INTERVAL_5_MINUTES),
        ChartInterval::Minute10 => tr!(chart_menu::INTERVAL_10_MINUTES),
        ChartInterval::Minute15 => tr!(chart_menu::INTERVAL_15_MINUTES),
        ChartInterval::Minute30 => tr!(chart_menu::INTERVAL_30_MINUTES),
        ChartInterval::Minute45 => tr!(chart_menu::INTERVAL_45_MINUTES),
        ChartInterval::Hour1 => tr!(chart_menu::INTERVAL_1_HOUR),
        ChartInterval::Hour2 => tr!(chart_menu::INTERVAL_2_HOURS),
        ChartInterval::Hour3 => tr!(chart_menu::INTERVAL_3_HOURS),
        ChartInterval::Hour4 => tr!(chart_menu::INTERVAL_4_HOURS),
        ChartInterval::Hour6 => tr!(chart_menu::INTERVAL_6_HOURS),
        ChartInterval::Hour8 => tr!(chart_menu::INTERVAL_8_HOURS),
        ChartInterval::Hour12 => tr!(chart_menu::INTERVAL_12_HOURS),
        ChartInterval::Day1 => tr!(chart_menu::INTERVAL_1_DAY),
        ChartInterval::Day2 => tr!(chart_menu::INTERVAL_2_DAYS),
        ChartInterval::Day3 => tr!(chart_menu::INTERVAL_3_DAYS),
        ChartInterval::Day5 => tr!(chart_menu::INTERVAL_5_DAYS),
        ChartInterval::Week1 => tr!(chart_menu::INTERVAL_1_WEEK),
        ChartInterval::Week2 => tr!(chart_menu::INTERVAL_2_WEEKS),
        ChartInterval::Month1 => tr!(chart_menu::INTERVAL_1_MONTH),
        ChartInterval::Month3 => tr!(chart_menu::INTERVAL_3_MONTHS),
        ChartInterval::Month6 => tr!(chart_menu::INTERVAL_6_MONTHS),
        ChartInterval::Month12 => tr!(chart_menu::INTERVAL_12_MONTHS),
    }
}

pub(super) fn chrome_typeahead_blocked(event: &KeyDownEvent) -> bool {
    let modifiers = event.keystroke.modifiers;
    modifiers.control || modifiers.alt || modifiers.platform || modifiers.function
}

pub(super) fn chrome_typeahead_char(event: &KeyDownEvent) -> Option<char> {
    chrome_typeahead_char_from(
        event.keystroke.key.as_str(),
        event.keystroke.key_char.as_deref(),
        event.keystroke.modifiers.shift,
    )
}

pub(super) fn chrome_typeahead_char_from(
    key: &str,
    key_char: Option<&str>,
    shift: bool,
) -> Option<char> {
    if let Some(text) = key_char {
        let mut chars = text.chars();
        let ch = chars.next()?;
        return (chars.next().is_none() && ch.is_ascii_alphanumeric()).then_some(ch);
    }
    let mut chars = key.chars();
    let ch = chars.next()?;
    if chars.next().is_some() || !ch.is_ascii_alphanumeric() {
        return None;
    }
    if ch.is_ascii_alphabetic() && shift {
        Some(ch.to_ascii_uppercase())
    } else {
        Some(ch)
    }
}

#[derive(Clone, Copy)]
pub(super) struct TimeframeGroupRowState {
    active_label: Option<&'static str>,
    open: bool,
    pending: bool,
}

pub(super) fn timeframe_group_row(
    app: &Entity<WorkspaceSurface>,
    group: TimeframeMenuGroup,
    state: TimeframeGroupRowState,
    theme: &AerisTheme,
) -> impl IntoElement {
    let colors = theme.colors;
    let hover_app = app.clone();
    let click_app = app.clone();
    let mut trailing = div().flex().items_center().gap_1();
    if let Some(label) = state.active_label {
        trailing = trailing.child(
            div()
                .text_xs()
                .text_color(gpui_color(colors.text_secondary))
                .child(label),
        );
    }
    trailing = trailing.child(
        header_icon(HugeIcon::ArrowRight)
            .with_size(px(16.0))
            .color(gpui_color(colors.text_secondary)),
    );
    let row = MenuRow::compact(
        ("timeframe_overlay_group", group as u64),
        group.label(),
        theme,
    )
    .highlighted(state.open)
    .disabled(state.pending)
    .trailing(trailing)
    .on_hover(move |hovered, window, cx| {
        hover_app.update(cx, |app, app_cx| {
            if *hovered {
                app.hover_timeframe_menu_region(true, window, app_cx);
                app.open_timeframe_group(group, false, app_cx);
            } else {
                app.hover_timeframe_menu_region(false, window, app_cx);
            }
        });
    })
    .on_click(move |_, _, cx| {
        click_app.update(cx, |app, app_cx| {
            app.open_timeframe_group(group, false, app_cx);
        });
    });
    div()
        .id(("timeframe_overlay_group_host", group as u64))
        .w_full()
        .child(row)
}

#[derive(Clone, Copy)]
pub(super) struct TimeframeRowState {
    active: bool,
    selected: bool,
    pending: bool,
}

pub(super) fn timeframe_overlay_row(
    app: &Entity<WorkspaceSurface>,
    interval: ChartInterval,
    index: usize,
    state: TimeframeRowState,
    favorite: bool,
    theme: &AerisTheme,
) -> impl IntoElement {
    let row_app = app.clone();
    let hover_app = app.clone();
    MenuRow::compact(
        ("timeframe_overlay_row", index),
        timeframe_menu_row_label(interval),
        theme,
    )
    .highlighted(state.active)
    .disabled(state.pending)
    .checked(state.selected)
    .trailing(timeframe_favorite_star(
        app, interval, index, favorite, theme,
    ))
    .on_hover(move |hovered, window, cx| {
        hover_app.update(cx, |app, app_cx| {
            app.hover_timeframe_menu_region(*hovered, window, app_cx);
        });
    })
    .on_click(move |_, window, cx| {
        row_app.update(cx, |app, app_cx| {
            if app.select_interval(interval, app_cx) {
                app.close_chrome_overlay(window, app_cx);
            }
        });
    })
}

/// The row's own star target. It handles hover and press independently so hovering the star
/// highlights only the star button (not the row) while keeping the timeframe flyout open.
fn timeframe_favorite_star(
    app: &Entity<WorkspaceSurface>,
    interval: ChartInterval,
    index: usize,
    favorite: bool,
    theme: &AerisTheme,
) -> impl IntoElement + use<> {
    let toggle = app.clone();
    let hover_app = app.clone();
    super::chrome_menu::favorite_star_button(("timeframe_favorite_star", index), favorite, theme)
        .on_popover_surface()
        .debug_selector(|| "timeframe_favorite_star".into())
        .on_hover(move |hovered, window, cx| {
            hover_app.update(cx, |app, app_cx| {
                app.hover_timeframe_menu_region(*hovered, window, app_cx);
            });
        })
        .on_press(move |_, _, cx| {
            toggle.update(cx, |_, app_cx| {
                app_cx.emit(TimeframeFavoriteToggledEvent(interval));
            });
        })
}

#[derive(Clone, Copy)]
pub(super) struct ChartTypeRowState {
    selected: bool,
    keyboard: bool,
}

pub(super) fn chart_type_overlay_row(
    app: &Entity<WorkspaceSurface>,
    chart_type: ChartType,
    index: usize,
    state: ChartTypeRowState,
    theme: &AerisTheme,
) -> impl IntoElement {
    let row_app = app.clone();
    MenuRow::compact(("chart_type_overlay_row", index), chart_type.label(), theme)
        .leading(series_glyph(chart_type, px(chart_chrome::HEADER_ICON_SIZE)))
        .highlighted(state.keyboard)
        .checked(state.selected)
        .on_click(move |_, window, cx| {
            row_app.update(cx, |app, app_cx| {
                app.set_chart_type(chart_type, app_cx);
                app.close_chrome_overlay(window, app_cx);
            });
        })
}
