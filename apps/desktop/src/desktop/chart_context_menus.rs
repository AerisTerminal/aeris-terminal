use super::settings_layout::{settings_group, settings_groups};
use super::*;
use aeris_localization::{chart_menu, tr};
use drawing_context_toolbar::{choice_glyph, width_glyph};

pub(super) fn overlay_height(rows: f32) -> f32 {
    scaled_overlay_height(rows, MenuScale::BASE)
}

pub(super) fn scaled_overlay_height(rows: f32, scale: MenuScale) -> f32 {
    // The `MenuPanel` inset plus a 1px border allowance on each side, around the rows.
    2.0 * (scale.len(MENU_PANEL_INSET) + 1.0) + scale.len(CHART_CONTEXT_MENU_ROW_HEIGHT) * rows
}

const ACTION_HEIGHT: f32 = 24.0;
const ACTION_GAP: f32 = 2.0;
const ACTION_STEP: f32 = ACTION_HEIGHT + ACTION_GAP;
const CAPTURE_OFFSET: f32 = ACTION_STEP * 2.0;
const PANEL_CHROME: f32 = 2.0 * (MENU_PANEL_INSET + 1.0);
pub(super) const CAPTURE_HEIGHT: f32 = PANEL_CHROME + ACTION_STEP + ACTION_HEIGHT;

pub(super) fn chart_action_height(split: bool, extra_rows: u8) -> f32 {
    let split_height = if split { 32.0 } else { 0.0 };
    let divider = if extra_rows > 0 { 6.0 } else { 0.0 };
    PANEL_CHROME + 4.0 * ACTION_STEP - ACTION_GAP
        + split_height
        + divider
        + f32::from(extra_rows) * ACTION_STEP
}

/// Top of a panel's first row below its origin: the 1px border allowance and the scaled inset.
fn first_row_offset(scale: MenuScale) -> Pixels {
    px(1.0 + scale.len(MENU_PANEL_INSET))
}

pub(super) fn clamp_chart_context_menu_origin(
    origin: gpui::Point<Pixels>,
    viewport: gpui::Size<Pixels>,
    extent: gpui::Size<Pixels>,
) -> gpui::Point<Pixels> {
    clamp_panel_origin_within(origin, viewport, extent, px(OVERLAY_EDGE_MARGIN))
}

/// The capture chart submenu opens beside its row, to the right when it fits and otherwise
/// to the left, and stays inside the window.
pub(super) fn clamp_chart_capture_flyout_origin(
    root: gpui::Point<Pixels>,
    root_width: Pixels,
    viewport: gpui::Size<Pixels>,
) -> gpui::Point<Pixels> {
    let scale = MenuScale::BASE;
    let width = scale.px(CHART_CAPTURE_FLYOUT_WIDTH);
    let height = px(CAPTURE_HEIGHT);
    let margin = px(OVERLAY_EDGE_MARGIN);
    let gap = px(CHART_CAPTURE_FLYOUT_GAP);
    let right_x = root.x + root_width + gap;
    let left_x = root.x - width - gap;
    let max_x = (viewport.width - width - margin).max(margin);
    let x = if right_x <= max_x || left_x < margin {
        right_x.min(max_x)
    } else {
        left_x
    };
    let row_y = root.y + px(CAPTURE_OFFSET);
    point(
        x.max(margin),
        row_y
            .max(margin)
            .min((viewport.height - height - margin).max(margin)),
    )
}

/// Prefer opening the Y-axis menu into the chart, then keep an edge margin so it
/// never sits flush against the window.
pub(super) fn clamp_price_axis_menu_origin(
    origin: gpui::Point<Pixels>,
    viewport: gpui::Size<Pixels>,
    axis_on_left: bool,
) -> gpui::Point<Pixels> {
    let scale = MenuScale::BASE;
    let width = scale.px(CHART_CONTEXT_MENU_WIDTH);
    let height = px(scaled_overlay_height(7.0, scale));
    let margin = px(OVERLAY_EDGE_MARGIN);
    let gap = px(PRICE_AXIS_MENU_GAP);
    let preferred_x = if axis_on_left {
        origin.x + gap
    } else {
        origin.x - width - gap
    };
    let max_x = (viewport.width - width - margin).max(margin);
    let max_y = (viewport.height - height - margin).max(margin);
    point(
        preferred_x.max(margin).min(max_x),
        origin.y.max(margin).min(max_y),
    )
}

pub(super) fn clamp_price_axis_flyout_origin(
    root: gpui::Point<Pixels>,
    viewport: gpui::Size<Pixels>,
    flyout: PriceAxisMenuFlyout,
) -> gpui::Point<Pixels> {
    let (rows, row) = flyout.geometry();
    clamp_chart_flyout_origin(root, viewport, rows, row, PRICE_AXIS_FLYOUT_WIDTH)
}

pub(super) fn clamp_chart_flyout_origin(
    root: gpui::Point<Pixels>,
    viewport: gpui::Size<Pixels>,
    rows: f32,
    row: f32,
    width: f32,
) -> gpui::Point<Pixels> {
    let scale = MenuScale::BASE;
    let width = scale.px(width);
    let height = px(scaled_overlay_height(rows, scale));
    let margin = px(OVERLAY_EDGE_MARGIN);
    let gap = px(PRICE_AXIS_FLYOUT_GAP);
    let parent_y = root.y + scale.px(CHART_CONTEXT_MENU_ROW_HEIGHT) * row;
    let left_x = root.x - width - gap;
    let right_x = root.x + scale.px(CHART_CONTEXT_MENU_WIDTH) + gap;
    let max_x = (viewport.width - width - margin).max(margin);
    let x = if left_x >= margin {
        left_x
    } else if right_x <= max_x {
        right_x
    } else if left_x.max(margin) + width <= viewport.width - margin {
        left_x.max(margin)
    } else {
        right_x.min(max_x)
    };
    point(
        x.max(margin).min(max_x),
        parent_y
            .max(margin)
            .min((viewport.height - height - margin).max(margin)),
    )
}

fn chart_menu_scrim(
    id: &'static str,
    terminal: &Entity<TerminalApp>,
    close: fn(&mut TerminalApp, &mut Context<TerminalApp>),
) -> Stateful<Div> {
    let dismiss = terminal.clone();
    menu_scrim(id, move |_, cx| {
        dismiss.update(cx, close);
    })
}

struct ChartActions {
    main: [ChartContextMenuItem; 4],
    split: Option<[ChartContextMenuItem; 2]>,
    extra: Vec<ChartContextMenuItem>,
}

impl ChartActions {
    fn new(state: ChartContextMenuState) -> Self {
        let [
            reset,
            copy,
            capture,
            settings,
            horizontal,
            vertical,
            hidden,
            drawings,
            indicators,
            close,
        ] = chart_context_menu_items(state);
        Self {
            main: [reset, copy, capture, settings],
            split: horizontal.enabled.then_some([horizontal, vertical]),
            extra: [hidden, drawings, indicators, close]
                .into_iter()
                .filter(|item| item.enabled)
                .collect(),
        }
    }

    fn extent(&self, menu: &ChartContextMenu, window: &Window) -> gpui::Size<Pixels> {
        let measure = |label: &str, size, numeric| {
            let mut font = gpui::font(aeris_design_system::platform_font_family());
            if numeric {
                font = gpui::font(aeris_design_system::platform_numeric_font_family());
                font.weight = platform_font_weight(TypographyRole::Emphasis);
                font.features = native_ui::platform_tabular_numerals();
            }
            let run = gpui::TextRun {
                len: label.len(),
                font,
                ..Default::default()
            };
            f32::from(
                window
                    .text_system()
                    .layout_line(label, px(size), &[run], None)
                    .width,
            )
            .ceil()
        };
        let mut width = CHART_ACTION_MENU_MIN_WIDTH;
        for item in self.main.iter().chain(&self.extra) {
            let trailing = match item.action {
                ChartContextAction::CopyPrice => menu
                    .copy_price
                    .as_ref()
                    .map_or(0.0, |price| measure(price, 12.0, true) + 14.0),
                ChartContextAction::CaptureMenu => 20.0,
                _ => 0.0,
            };
            // Two 6px insets, a 14px icon and a 6px gap.
            width = width.max(PANEL_CHROME + 32.0 + measure(item.label, 12.0, false) + trailing);
        }
        if let Some(split) = self.split {
            for item in split {
                width =
                    width.max(PANEL_CHROME + 4.0 + 2.0 * (26.0 + measure(item.label, 11.0, false)));
            }
        }
        let height = chart_action_height(
            self.split.is_some(),
            u8::try_from(self.extra.len()).unwrap_or(4),
        );
        let viewport = window.viewport_size();
        let fit = |value: f32, limit: Pixels| {
            px(value.min((f32::from(limit) - 2.0 * OVERLAY_EDGE_MARGIN).max(0.0)))
        };
        size(fit(width, viewport.width), fit(height, viewport.height))
    }

    fn content(
        self,
        terminal: &Entity<TerminalApp>,
        menu: &ChartContextMenu,
        theme: &AerisTheme,
    ) -> Div {
        let row =
            |item| chart_context_menu_item(terminal, item, theme, menu.clone(), MenuScale::BASE);
        let mut body = div()
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(ACTION_GAP))
            .children(self.main.map(row));
        if let Some(split) = self.split {
            body = body.child(
                div()
                    .flex()
                    .gap(px(4.0))
                    .pt(px(2.0))
                    .children(split.map(|item| div().flex_1().min_w_0().child(row(item)))),
            );
        }
        if !self.extra.is_empty() {
            body = body
                .child(
                    div()
                        .h(px(4.0))
                        .mx(px(-MENU_PANEL_INSET))
                        .border_b(platform_border_width(theme))
                        .border_color(gpui_color(theme.colors.border_primary)),
                )
                .children(self.extra.into_iter().map(row));
        }
        body
    }
}

pub(super) fn chart_context_menu_layer(
    terminal: &Entity<TerminalApp>,
    menu: &ChartContextMenu,
    state: ChartContextMenuState,
    window: &Window,
    theme: &AerisTheme,
) -> AnyElement {
    let viewport = window.viewport_size();
    let actions = ChartActions::new(state);
    let extent = actions.extent(menu, window);
    let origin = clamp_chart_context_menu_origin(menu.position, viewport, extent);
    let bounds = Bounds::new(origin, extent);
    let panel = MenuPanel::new("chart_context_menu", MenuPlacement::At(origin), theme)
        .width(extent.width)
        .max_height(extent.height)
        .animate_from(PopupAnimationOrigin::from_trigger(menu.position, bounds))
        .child(actions.content(terminal, menu, theme));
    let mut layer = chart_menu_scrim(
        "chart_context_menu_scrim",
        terminal,
        TerminalApp::close_chart_context_menu,
    )
    .child(panel);
    if menu.capture_flyout_open {
        let flyout_origin = clamp_chart_capture_flyout_origin(origin, extent.width, viewport);
        let flyout_bounds = Bounds::new(
            flyout_origin,
            size(px(CHART_CAPTURE_FLYOUT_WIDTH), px(CAPTURE_HEIGHT)),
        );
        let parent_y =
            origin.y + first_row_offset(MenuScale::BASE) + px(CAPTURE_OFFSET + ACTION_HEIGHT / 2.0);
        let parent_x = if flyout_origin.x < origin.x {
            origin.x
        } else {
            origin.x + extent.width
        };
        let flyout = MenuPanel::new(
            "capture_chart_menu",
            MenuPlacement::At(flyout_origin),
            theme,
        )
        .width(flyout_bounds.size.width)
        .animate_from(PopupAnimationOrigin::from_trigger(
            point(parent_x, parent_y),
            flyout_bounds,
        ))
        .child(div().flex().flex_col().gap(px(ACTION_GAP)).children(
            chart_capture_menu_items(state).map(|item| {
                chart_context_menu_item(terminal, item, theme, menu.clone(), MenuScale::BASE)
            }),
        ));
        layer = layer.child(flyout);
    }
    layer.into_any_element()
}

fn split_menu_item(direction: ChartSplitDirection, enabled: bool) -> ChartContextMenuItem {
    let (id, icon, label) = match direction {
        ChartSplitDirection::Horizontal => (
            "chart_context_split_horizontal",
            HugeIcon::SplitSideBySide,
            tr!(chart_menu::SIDE_BY_SIDE),
        ),
        ChartSplitDirection::Vertical => (
            "chart_context_split_vertical",
            HugeIcon::SplitStacked,
            tr!(chart_menu::STACKED),
        ),
    };
    ChartContextMenuItem {
        id,
        icon,
        label,
        enabled,
        action: ChartContextAction::Split(direction),
    }
}

pub(super) fn chart_context_menu_items(state: ChartContextMenuState) -> [ChartContextMenuItem; 10] {
    let split = state.enabled(ChartContextMenuState::SPLIT);
    [
        ChartContextMenuItem {
            id: "chart_context_reset_view",
            icon: HugeIcon::RefreshV2,
            label: tr!(chart_menu::RESET_VIEW),
            enabled: state.enabled(ChartContextMenuState::READY),
            action: ChartContextAction::Reset,
        },
        ChartContextMenuItem {
            id: "chart_context_copy_price",
            icon: HugeIcon::Copy,
            label: tr!(chart_menu::COPY_PRICE),
            enabled: state.enabled(ChartContextMenuState::COPY_PRICE),
            action: ChartContextAction::CopyPrice,
        },
        ChartContextMenuItem {
            id: "chart_context_capture",
            icon: HugeIcon::Camera,
            label: tr!(chart_menu::CAPTURE_CHART),
            enabled: state.enabled(ChartContextMenuState::READY),
            action: ChartContextAction::CaptureMenu,
        },
        ChartContextMenuItem {
            id: "chart_context_settings",
            icon: HugeIcon::Settings,
            label: tr!(chart_menu::SETTINGS),
            enabled: true,
            action: ChartContextAction::Settings,
        },
        split_menu_item(ChartSplitDirection::Horizontal, split),
        split_menu_item(ChartSplitDirection::Vertical, split),
        ChartContextMenuItem {
            id: "chart_context_show_hidden_drawings",
            icon: HugeIcon::View,
            label: tr!(chart_menu::SHOW_HIDDEN_DRAWINGS),
            enabled: state.enabled(ChartContextMenuState::HIDDEN_DRAWINGS),
            action: ChartContextAction::ShowHiddenDrawings,
        },
        ChartContextMenuItem {
            id: "chart_context_remove_drawings",
            icon: HugeIcon::Trash,
            label: tr!(chart_menu::REMOVE_DRAWINGS),
            enabled: state.enabled(ChartContextMenuState::DRAWINGS),
            action: ChartContextAction::ClearDrawings,
        },
        ChartContextMenuItem {
            id: "chart_context_remove_indicators",
            icon: HugeIcon::Trash,
            label: tr!(chart_menu::REMOVE_INDICATORS),
            enabled: state.enabled(ChartContextMenuState::INDICATORS),
            action: ChartContextAction::ClearIndicators,
        },
        ChartContextMenuItem {
            id: "chart_context_close_pane",
            icon: HugeIcon::CloseBold,
            label: tr!(chart_menu::CLOSE_CHART),
            enabled: state.pane_count > 1,
            action: ChartContextAction::Close,
        },
    ]
}

pub(super) fn chart_capture_menu_items(state: ChartContextMenuState) -> [ChartContextMenuItem; 2] {
    let enabled = state.enabled(ChartContextMenuState::READY);
    [
        ChartContextMenuItem {
            id: "capture_chart_copy",
            icon: HugeIcon::Copy,
            label: tr!(chart_menu::COPY_IMAGE),
            enabled,
            action: ChartContextAction::CopyCapture,
        },
        ChartContextMenuItem {
            id: "capture_chart_save",
            icon: HugeIcon::Download,
            label: tr!(chart_menu::SAVE_IMAGE),
            enabled,
            action: ChartContextAction::SaveCapture,
        },
    ]
}

fn copy_success_icon(
    generation: u64,
    icon_size: Pixels,
    theme: &AerisTheme,
) -> impl IntoElement + use<> {
    div()
        .size(icon_size)
        .flex()
        .items_center()
        .justify_center()
        .child(
            header_icon(HugeIcon::CopySuccess)
                .with_size(icon_size)
                .color(gpui_color(theme.colors.primary)),
        )
        .with_animation(
            ("chart_copy_success", generation),
            Animation::new(CHART_COPY_SUCCESS_ANIMATION_DURATION).with_easing(ease_out_quint()),
            |icon, delta| icon.opacity(delta).mt(px((1.0 - delta) * 2.0)),
        )
}

fn chart_action_row(
    item: ChartContextMenuItem,
    row_label: &'static str,
    theme: &AerisTheme,
) -> MenuRow {
    if let ChartContextAction::Split(direction) = item.action {
        let description = match direction {
            ChartSplitDirection::Horizontal => tr!(chart_menu::SPLIT_SIDE_BY_SIDE),
            ChartSplitDirection::Vertical => tr!(chart_menu::SPLIT_TOP_AND_BOTTOM),
        };
        MenuRow::chart_split(item.id, row_label, description, theme)
    } else {
        MenuRow::chart_action(item.id, row_label, theme)
    }
}

fn chart_context_menu_item(
    terminal: &Entity<TerminalApp>,
    item: ChartContextMenuItem,
    theme: &AerisTheme,
    menu: ChartContextMenu,
    scale: MenuScale,
) -> impl IntoElement {
    let icon_size = scale.px(14.0);
    let action_terminal = terminal.clone();
    let destructive = item.action.is_destructive();
    let copy_feedback_generation = menu
        .copy_feedback
        .filter(|feedback| feedback.action == item.action)
        .map(|feedback| feedback.generation);
    let action = item.action;
    let enabled = item.enabled;
    let row_label = copy_feedback_generation.map_or(item.label, |_| tr!(chart_menu::COPIED));
    let opens_capture_menu = action == ChartContextAction::CaptureMenu;
    let row = chart_action_row(item, row_label, theme);
    let row = if let Some(generation) = copy_feedback_generation {
        row.leading(copy_success_icon(generation, icon_size, theme))
    } else {
        row.leading_icon(header_icon(item.icon).with_size(icon_size))
    };
    let mut row = row
        .disabled(!enabled)
        .destructive(destructive)
        .highlighted(opens_capture_menu && menu.capture_flyout_open);
    if action == ChartContextAction::CopyPrice
        && let Some(price) = menu.copy_price.clone()
    {
        row = row.trailing(copy_price_label(price, enabled, scale, theme));
    }
    if opens_capture_menu {
        let icon_color = gpui_color(MenuRow::leading_icon_color(theme, destructive, enabled));
        row = row.trailing(
            header_icon(HugeIcon::ArrowRight)
                .with_size(icon_size)
                .color(icon_color),
        );
    }
    if !matches!(
        action,
        ChartContextAction::CopyCapture | ChartContextAction::SaveCapture
    ) {
        let hover_terminal = terminal.clone();
        row = row.on_hover(move |hovered, _, cx| {
            if *hovered {
                hover_terminal.update(cx, |terminal, terminal_cx| {
                    terminal.set_chart_capture_flyout(opens_capture_menu && enabled, terminal_cx);
                });
            }
        });
    }
    let button = row.on_click(move |event, window, cx| {
        if enabled {
            let mut activated_menu = menu.clone();
            if action == ChartContextAction::Settings {
                activated_menu.position = event.position();
            }
            action_terminal.update(cx, |terminal, terminal_cx| {
                terminal.finish_chart_context_menu(activated_menu, action, window, terminal_cx);
            });
        }
    });
    div()
        .flex_none()
        .debug_selector(move || item.id.to_owned())
        .child(button)
}

fn copy_price_label(
    price: SharedString,
    enabled: bool,
    scale: MenuScale,
    theme: &AerisTheme,
) -> impl IntoElement {
    let colors = theme.colors;
    let ink = if enabled {
        colors.text_primary
    } else {
        colors.text_tertiary
    };
    div()
        .flex_none()
        .ml(scale.px(8.0))
        .map(numeric_text)
        .font_weight(platform_font_weight(TypographyRole::Emphasis))
        .text_size(scale.rems(0.75))
        .text_color(gpui_color(ink))
        .child(price)
}

pub(super) fn price_axis_menu_layer(
    terminal: &Entity<TerminalApp>,
    menu: &ChartContextMenu,
    state: PriceAxisMenuState,
    viewport: gpui::Size<Pixels>,
    theme: &AerisTheme,
) -> AnyElement {
    let scale = MenuScale::BASE;
    let origin = clamp_price_axis_menu_origin(menu.position, viewport, state.left);
    let root_bounds = Bounds::new(
        origin,
        size(
            scale.px(CHART_CONTEXT_MENU_WIDTH),
            px(scaled_overlay_height(7.0, scale)),
        ),
    );
    let root_animation_origin = PopupAnimationOrigin::from_trigger(menu.position, root_bounds);
    let mut layer = chart_menu_scrim(
        "price_axis_menu_scrim",
        terminal,
        TerminalApp::close_chart_context_menu,
    )
    .child(
        price_axis_menu_panel(terminal, menu, state, origin, scale, theme)
            .animate_from(root_animation_origin),
    );
    if menu.flyout != PriceAxisMenuFlyout::None {
        let flyout_origin = clamp_price_axis_flyout_origin(origin, viewport, menu.flyout);
        let (rows, row) = menu.flyout.geometry();
        let flyout_bounds = Bounds::new(
            flyout_origin,
            size(
                scale.px(PRICE_AXIS_FLYOUT_WIDTH),
                px(scaled_overlay_height(rows, scale)),
            ),
        );
        let row_height = scale.px(CHART_CONTEXT_MENU_ROW_HEIGHT);
        let parent_y = origin.y + first_row_offset(scale) + row_height * row + row_height / 2.0;
        let parent_x = if flyout_origin.x < origin.x {
            origin.x
        } else {
            origin.x + scale.px(CHART_CONTEXT_MENU_WIDTH)
        };
        let flyout_animation_origin =
            PopupAnimationOrigin::from_trigger(point(parent_x, parent_y), flyout_bounds);
        layer = layer.child(
            price_axis_flyout_panel(terminal, menu, state, flyout_origin, viewport, theme)
                .animate_from(flyout_animation_origin),
        );
    }
    layer.into_any_element()
}

pub(super) fn price_axis_menu_panel(
    terminal: &Entity<TerminalApp>,
    menu: &ChartContextMenu,
    state: PriceAxisMenuState,
    origin: gpui::Point<Pixels>,
    scale: MenuScale,
    theme: &AerisTheme,
) -> MenuPanel {
    let mut panel = MenuPanel::new("price_axis_menu", MenuPlacement::At(origin), theme)
        .scale(scale)
        .width(scale.px(CHART_CONTEXT_MENU_WIDTH));
    for row in price_axis_root_rows(menu.flyout, state) {
        panel = panel.child(price_axis_menu_item(terminal, menu, row, theme, scale));
    }
    panel
}

pub(super) fn price_axis_flyout_panel(
    terminal: &Entity<TerminalApp>,
    menu: &ChartContextMenu,
    state: PriceAxisMenuState,
    origin: gpui::Point<Pixels>,
    viewport: gpui::Size<Pixels>,
    theme: &AerisTheme,
) -> MenuPanel {
    let scale = MenuScale::BASE;
    // Keyed by flyout so switching flyouts replays the entry motion.
    let mut panel = MenuPanel::new(
        ("price_axis_flyout", menu.flyout as usize),
        MenuPlacement::At(origin),
        theme,
    )
    .scale(scale)
    .width(scale.px(PRICE_AXIS_FLYOUT_WIDTH))
    .max_height((viewport.height - px(2.0 * OVERLAY_EDGE_MARGIN)).max(px(0.0)));
    for row in price_axis_flyout_rows(menu.flyout, state) {
        panel = panel.child(price_axis_menu_item(terminal, menu, row, theme, scale));
    }
    panel
}

pub(super) fn price_axis_root_rows(
    flyout: PriceAxisMenuFlyout,
    state: PriceAxisMenuState,
) -> [PriceAxisMenuRow; 7] {
    [
        PriceAxisMenuRow::flyout(tr!(chart_menu::LABELS), PriceAxisMenuFlyout::Labels, flyout),
        PriceAxisMenuRow::flyout(tr!(chart_menu::LINES), PriceAxisMenuFlyout::Lines, flyout),
        PriceAxisMenuRow::toggle(
            tr!(chart_menu::AUTO_SCALE),
            state.enabled(PriceAxisMenuState::AUTO_SCALE),
            PriceAxisMenuAction::ToggleAutoScale,
        ),
        PriceAxisMenuRow::toggle(
            tr!(chart_menu::INVERT_SCALE),
            state.enabled(PriceAxisMenuState::INVERT_SCALE),
            PriceAxisMenuAction::ToggleInvertScale,
        ),
        PriceAxisMenuRow::flyout(
            tr!(chart_menu::SCALE_MODE),
            PriceAxisMenuFlyout::ScaleMode,
            flyout,
        ),
        PriceAxisMenuRow::flyout(tr!(chart_menu::Y_AXIS), PriceAxisMenuFlyout::YAxis, flyout),
        PriceAxisMenuRow::flyout(
            tr!(chart_menu::PRECISION),
            PriceAxisMenuFlyout::Precision,
            flyout,
        ),
    ]
}

pub(super) fn price_axis_flyout_rows(
    flyout: PriceAxisMenuFlyout,
    state: PriceAxisMenuState,
) -> Vec<PriceAxisMenuRow> {
    match flyout {
        PriceAxisMenuFlyout::None => Vec::new(),
        PriceAxisMenuFlyout::Labels => price_axis_label_rows(state),
        PriceAxisMenuFlyout::Lines => vec![
            PriceAxisMenuRow::toggle(
                tr!(chart_menu::PRICE_LINE),
                state.enabled(PriceAxisMenuState::PRICE_LINE),
                PriceAxisMenuAction::TogglePriceLine,
            ),
            PriceAxisMenuRow::unavailable(tr!(chart_menu::PREV_DAY_CLOSE_LINE)),
            PriceAxisMenuRow::unavailable(tr!(chart_menu::PRE_POST_MARKET_LINE)),
            PriceAxisMenuRow::unavailable(tr!(chart_menu::HIGH_LOW_LINES)),
            PriceAxisMenuRow::toggle(
                tr!(chart_menu::BID_ASK_LINES),
                state.enabled(PriceAxisMenuState::BID_ASK),
                PriceAxisMenuAction::ToggleBidAsk,
            ),
            PriceAxisMenuRow::toggle(
                tr!(chart_menu::INDICATOR_PRICE_LINES),
                state.enabled(PriceAxisMenuState::INDICATOR_PRICE_LINES),
                PriceAxisMenuAction::ToggleIndicatorPriceLines,
            ),
        ],
        PriceAxisMenuFlyout::ScaleMode => [
            (0, tr!(chart_menu::SCALE_NORMAL)),
            (1, tr!(chart_menu::SCALE_LOGARITHMIC)),
            (2, tr!(chart_menu::SCALE_PERCENTAGE)),
            (3, tr!(chart_menu::SCALE_INDEXED)),
        ]
        .into_iter()
        .map(|(mode, label)| {
            PriceAxisMenuRow::toggle(
                label,
                state.mode == mode,
                PriceAxisMenuAction::SetMode(mode),
            )
        })
        .collect(),
        PriceAxisMenuFlyout::YAxis => vec![
            PriceAxisMenuRow::toggle(
                tr!(chart_menu::AXIS_RIGHT),
                !state.left,
                PriceAxisMenuAction::SetLeft(false),
            ),
            PriceAxisMenuRow::toggle(
                tr!(chart_menu::AXIS_LEFT),
                state.left,
                PriceAxisMenuAction::SetLeft(true),
            ),
        ],
        PriceAxisMenuFlyout::Precision => std::iter::once(PriceAxisMenuRow::toggle(
            tr!(chart_menu::AUTO),
            state.precision.is_none(),
            PriceAxisMenuAction::SetPrecision(None),
        ))
        .chain([0_u8, 1, 2, 3, 4, 5, 6, 8].into_iter().map(|digits| {
            PriceAxisMenuRow::toggle(
                price_axis_precision_label(digits),
                state.precision == Some(digits),
                PriceAxisMenuAction::SetPrecision(Some(digits)),
            )
        }))
        .collect(),
    }
}

fn price_axis_label_rows(state: PriceAxisMenuState) -> Vec<PriceAxisMenuRow> {
    vec![
        PriceAxisMenuRow::toggle(
            tr!(chart_menu::SYMBOL_NAME_LABEL),
            state.enabled(PriceAxisMenuState::TITLE),
            PriceAxisMenuAction::ToggleTitle,
        ),
        PriceAxisMenuRow::toggle(
            tr!(chart_menu::SYMBOL_LAST_PRICE_LABEL),
            state.enabled(PriceAxisMenuState::LAST_VALUE),
            PriceAxisMenuAction::ToggleLastValue,
        ),
        PriceAxisMenuRow::unavailable(tr!(chart_menu::SYMBOL_PREV_DAY_CLOSE_LABEL)),
        PriceAxisMenuRow::unavailable(tr!(chart_menu::PRE_POST_MARKET_LABEL)),
        PriceAxisMenuRow::unavailable(tr!(chart_menu::HIGH_LOW_LABELS)),
        PriceAxisMenuRow::toggle(
            tr!(chart_menu::BID_ASK_LABELS),
            state.enabled(PriceAxisMenuState::BID_ASK),
            PriceAxisMenuAction::ToggleBidAsk,
        ),
        PriceAxisMenuRow::toggle(
            tr!(chart_menu::INDICATOR_NAME_LABELS),
            state.enabled(PriceAxisMenuState::INDICATOR_NAMES),
            PriceAxisMenuAction::ToggleIndicatorNameLabels,
        ),
        PriceAxisMenuRow::toggle(
            tr!(chart_menu::INDICATOR_VALUE_LABELS),
            state.enabled(PriceAxisMenuState::INDICATOR_VALUES),
            PriceAxisMenuAction::ToggleIndicatorValueLabels,
        ),
        PriceAxisMenuRow::toggle(
            tr!(chart_menu::COUNTDOWN_TO_BAR_CLOSE),
            state.enabled(PriceAxisMenuState::COUNTDOWN),
            PriceAxisMenuAction::ToggleCountdown,
        ),
        PriceAxisMenuRow::toggle(
            tr!(chart_menu::NO_OVERLAPPING_LABELS),
            state.enabled(PriceAxisMenuState::ALIGN_LABELS),
            PriceAxisMenuAction::ToggleAlignLabels,
        ),
    ]
}

pub(super) fn price_axis_precision_label(digits: u8) -> &'static str {
    match digits {
        0 => tr!(chart_menu::DECIMALS_0),
        1 => tr!(chart_menu::DECIMALS_1),
        2 => tr!(chart_menu::DECIMALS_2),
        3 => tr!(chart_menu::DECIMALS_3),
        4 => tr!(chart_menu::DECIMALS_4),
        5 => tr!(chart_menu::DECIMALS_5),
        6 => tr!(chart_menu::DECIMALS_6),
        _ => tr!(chart_menu::DECIMALS_8),
    }
}

#[derive(Clone, Copy)]
pub(super) enum PriceAxisMenuRow {
    Toggle {
        label: &'static str,
        checked: bool,
        action: PriceAxisMenuAction,
    },
    Unavailable {
        label: &'static str,
    },
    Flyout {
        label: &'static str,
        flyout: PriceAxisMenuFlyout,
        open: bool,
    },
}

impl PriceAxisMenuRow {
    const fn toggle(label: &'static str, checked: bool, action: PriceAxisMenuAction) -> Self {
        Self::Toggle {
            label,
            checked,
            action,
        }
    }

    const fn unavailable(label: &'static str) -> Self {
        Self::Unavailable { label }
    }

    fn flyout(label: &'static str, flyout: PriceAxisMenuFlyout, open: PriceAxisMenuFlyout) -> Self {
        Self::Flyout {
            label,
            flyout,
            open: open == flyout,
        }
    }

    pub(super) const fn label(self) -> &'static str {
        match self {
            Self::Toggle { label, .. }
            | Self::Unavailable { label }
            | Self::Flyout { label, .. } => label,
        }
    }

    pub(super) const fn enabled(self) -> bool {
        !matches!(self, Self::Unavailable { .. })
    }
}

pub(super) fn price_axis_menu_item(
    terminal: &Entity<TerminalApp>,
    menu: &ChartContextMenu,
    row: PriceAxisMenuRow,
    theme: &AerisTheme,
    scale: MenuScale,
) -> impl IntoElement {
    let colors = theme.colors;
    let icon_size = scale.px(16.0);
    let action_terminal = terminal.clone();
    let enabled = row.enabled();
    let toggle = match row {
        PriceAxisMenuRow::Toggle { checked, .. } => Some(checked),
        _ => None,
    };
    let open = matches!(row, PriceAxisMenuRow::Flyout { open: true, .. });
    let chevron = matches!(row, PriceAxisMenuRow::Flyout { .. });
    let label = row.label();
    let menu = menu.clone();
    let mut item = MenuRow::compact(label, label, theme)
        .scale(scale)
        .highlighted(open)
        .disabled(!enabled)
        .when_some(toggle, MenuRow::checked)
        .on_click(move |_, _, cx| match row {
            PriceAxisMenuRow::Toggle { action, .. } => {
                action_terminal.update(cx, |terminal, terminal_cx| {
                    terminal.apply_price_axis_menu(&menu, action, terminal_cx);
                });
            }
            PriceAxisMenuRow::Flyout { flyout, .. } => {
                action_terminal.update(cx, |terminal, terminal_cx| {
                    terminal.toggle_price_axis_flyout(flyout, terminal_cx);
                });
            }
            PriceAxisMenuRow::Unavailable { .. } => {}
        });
    if chevron {
        item = item.trailing(
            header_icon(HugeIcon::ArrowRight)
                .with_size(icon_size)
                .color(gpui_color(if enabled {
                    colors.text_secondary
                } else {
                    colors.text_tertiary
                })),
        );
    }
    item
}

/// Where the viewer dragged a floating panel (chart settings, Accounts). `None` keeps it
/// centered; every fresh open starts centered again.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct FloatingPanelPlacement {
    pub(super) origin: Option<gpui::Point<Pixels>>,
    /// Pointer offset from the panel origin captured when a title-bar drag begins.
    grab: gpui::Point<Pixels>,
}

impl FloatingPanelPlacement {
    /// Records where the title bar was grabbed, measured from the panel origin.
    pub(super) fn grab(&mut self, offset: gpui::Point<Pixels>) {
        self.grab = offset;
    }

    /// Moves the panel under the pointer; returns whether it moved.
    pub(super) fn follow(&mut self, pointer: gpui::Point<Pixels>) -> bool {
        let origin = Some(pointer - self.grab);
        let moved = self.origin != origin;
        self.origin = origin;
        moved
    }
}

/// Drag payload for moving the chart settings panel by its title bar.
#[derive(Clone)]
struct ChartSettingsMoveDrag;

impl Render for ChartSettingsMoveDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size(px(1.0)).opacity(0.0)
    }
}

impl TerminalApp {
    fn begin_chart_settings_move(
        &mut self,
        pointer: gpui::Point<Pixels>,
        origin: gpui::Point<Pixels>,
    ) {
        self.chart_menus.grab_settings_panel(pointer - origin);
    }

    fn move_chart_settings(&mut self, pointer: gpui::Point<Pixels>, cx: &mut Context<Self>) {
        if self.chart_menus.move_settings_panel(pointer) {
            cx.notify();
        }
    }
}

pub(super) fn chart_settings_menu_layer(
    terminal: &Entity<TerminalApp>,
    menu: &ChartContextMenu,
    view: ChartSettingsView<'_>,
    placement: Option<gpui::Point<Pixels>>,
    viewport: gpui::Size<Pixels>,
    theme: &AerisTheme,
) -> AnyElement {
    let scale = chart_settings_scale(viewport);
    let panel_size = chart_settings_panel_size(viewport);
    let origin = clamp_floating_panel_origin(
        placement.unwrap_or_else(|| centered_floating_panel_origin(viewport, panel_size)),
        viewport,
        panel_size,
    );
    let bounds = Bounds::new(origin, panel_size);
    let animation_origin = PopupAnimationOrigin::from_trigger(menu.position, bounds);
    let move_terminal = terminal.clone();
    let ui = SettingsUi {
        terminal,
        menu,
        color_picker: view.color_picker,
        open_select: view.open_select,
        theme,
    };
    let content = match view.section {
        ChartSettingsSection::Symbol => chart_symbol_settings(ui, view.snapshot),
        ChartSettingsSection::Canvas => chart_canvas_settings(ui, view.snapshot),
        ChartSettingsSection::Legend => chart_legend_settings(ui, view.snapshot),
        ChartSettingsSection::Trading => chart_trading_settings(ui, view.snapshot),
    };
    chart_menu_scrim(
        "chart_settings_menu_scrim",
        terminal,
        TerminalApp::close_chart_settings_menu,
    )
    .on_drag_move::<ChartSettingsMoveDrag>(move |event, _, cx| {
        move_terminal.update(cx, |terminal, terminal_cx| {
            terminal.move_chart_settings(event.event.position, terminal_cx);
        });
    })
    .child(animate_popup_from_origin(
        chart_settings_panel(ui, bounds, scale, content, view),
        "chart_settings_menu_enter",
        animation_origin,
    ))
    .into_any_element()
}

#[derive(Clone, Copy)]
pub(super) struct ChartSettingsView<'a> {
    pub(super) section: ChartSettingsSection,
    pub(super) snapshot: &'a ChartSettingsSnapshot,
    pub(super) color_picker: Option<&'a ChartColorPickerState>,
    /// The dropdown that is open, by its row id.
    pub(super) open_select: Option<&'static str>,
    pub(super) templates: ChartSettingsTemplateView<'a>,
}

#[derive(Clone, Copy)]
pub(super) struct ChartSettingsTemplateView<'a> {
    pub(super) overlay: ChartSettingsTemplateOverlay,
    pub(super) name_input: Option<&'a Entity<InputState>>,
    pub(super) error: Option<&'a str>,
    pub(super) templates: &'a [WorkspaceChartSettingsTemplateState],
    pub(super) apply_to_all: bool,
}

fn chart_settings_panel(
    ui: SettingsUi<'_>,
    bounds: Bounds<Pixels>,
    scale: MenuScale,
    content: AnyElement,
    view: ChartSettingsView<'_>,
) -> Stateful<Div> {
    let SettingsUi {
        theme,
        terminal,
        menu,
        ..
    } = ui;
    let colors = theme.colors;
    let dismiss_overlays = terminal.clone();
    let radius = px(f32::from(RadiusToken::Xl.logical_pixels()));
    primary_overlay_surface(div().id("chart_settings_menu"), theme, radius)
        .absolute()
        .left(bounds.origin.x)
        .top(bounds.origin.y)
        .w(bounds.size.width)
        .h(bounds.size.height)
        .font_family(aeris_design_system::platform_font_family())
        .font_weight(platform_font_weight(TypographyRole::Normal))
        .text_color(gpui_color(colors.text_primary))
        .occlude()
        .on_any_mouse_down(move |_, _, cx| {
            dismiss_overlays.update(cx, |terminal, terminal_cx| {
                terminal.dismiss_chart_settings_overlays(terminal_cx);
            });
            cx.stop_propagation();
        })
        .on_click(|_, _, cx| cx.stop_propagation())
        .child(rem_scaled(
            scale,
            div()
                .size_full()
                .flex()
                .flex_col()
                .child(chart_settings_title_bar(terminal, bounds, theme))
                .child(div().flex_1().min_h_0().child(chart_settings_panel_body(
                    terminal, menu, content, view, theme,
                ))),
        ))
}

/// Title bar of the settings panel. Dragging it moves the panel anywhere in the window.
fn chart_settings_title_bar(
    terminal: &Entity<TerminalApp>,
    bounds: Bounds<Pixels>,
    theme: &AerisTheme,
) -> impl IntoElement {
    let colors = theme.colors;
    let grab_terminal = terminal.clone();
    let close_terminal = terminal.clone();
    div()
        .id("chart_settings_title_bar")
        .relative()
        .h(design_rems(CHART_SETTINGS_TITLE_BAR_HEIGHT))
        .flex_none()
        .pl_4()
        .pr_2()
        .flex()
        .items_center()
        .justify_between()
        .border_b(px(theme.dimensions.border_width))
        .border_color(gpui_color(colors.border_primary))
        .cursor(FLOATING_PANEL_MOVE_CURSOR)
        .on_mouse_down(MouseButton::Left, move |event, _, cx| {
            grab_terminal.update(cx, |terminal, _| {
                terminal.begin_chart_settings_move(event.position, bounds.origin);
            });
        })
        .on_drag(ChartSettingsMoveDrag, |drag, _, _, cx| {
            cx.new(|_| drag.clone())
        })
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    header_icon(HugeIcon::Settings)
                        .with_size(px(16.0))
                        .color(gpui_color(colors.text_secondary)),
                )
                .child(
                    div()
                        .text_sm()
                        .font_weight(platform_font_weight(TypographyRole::Emphasis))
                        .text_color(gpui_color(colors.text_primary))
                        .child(tr!(chart_menu::CHART_SETTINGS)),
                ),
        )
        .when(
            bounds.size.width >= px(640.0 - 2.0 * OVERLAY_EDGE_MARGIN),
            |bar| bar.child(floating_panel_drag_grip(theme)),
        )
        .child(close_button("chart_settings_close", theme, move |_, cx| {
            close_terminal.update(cx, |terminal, terminal_cx| {
                terminal.close_chart_settings_menu(terminal_cx);
            });
        }))
}

/// The three-dot grip centered in a floating panel's title bar, the sign that it moves.
pub(super) fn floating_panel_drag_grip(theme: &AerisTheme) -> impl IntoElement {
    let colors = theme.colors;
    let mut grip = div()
        .id("floating_panel_grip")
        .debug_selector(|| "floating_panel_grip".into())
        .absolute()
        .left(relative(0.5))
        .top(relative(0.5))
        .ml(design_rems(-20.0))
        .mt(design_rems(-10.0))
        .w(design_rems(40.0))
        .h(design_rems(20.0))
        .flex()
        .items_center()
        .justify_center()
        .gap_1()
        .rounded(px(f32::from(RadiusToken::Full.logical_pixels())))
        .border(platform_border_width(theme))
        .border_color(gpui_color(colors.border_secondary))
        .bg(gpui_color(colors.surface_secondary))
        .cursor(FLOATING_PANEL_MOVE_CURSOR)
        .hover(move |style| {
            style
                .bg(gpui_color(colors.hover_bg_secondary))
                .border_color(gpui_color(colors.border_secondary_hover))
        })
        .active(move |style| {
            style
                .cursor(if cfg!(target_os = "windows") {
                    FLOATING_PANEL_MOVE_CURSOR
                } else {
                    gpui::CursorStyle::ClosedHand
                })
                .bg(gpui_color(colors.active_bg_secondary))
        });
    for _ in 0..3 {
        grip = grip.child(
            div()
                .size(design_rems(4.0))
                .rounded_full()
                .bg(gpui_color(colors.text_dim)),
        );
    }
    grip
}

/// Sidebar, content and template dialog, laid out at the panel's scaled rem.
fn chart_settings_panel_body(
    terminal: &Entity<TerminalApp>,
    menu: &ChartContextMenu,
    content: AnyElement,
    view: ChartSettingsView<'_>,
    theme: &AerisTheme,
) -> Div {
    div()
        .relative()
        .size_full()
        .flex()
        .child(chart_settings_sidebar(
            terminal,
            menu,
            view.section,
            view.templates,
            theme,
        ))
        .child(
            div()
                .id("chart_settings_content_scroll")
                .flex_1()
                .min_w_0()
                .min_h_0()
                .overflow_y_scroll()
                .px_6()
                .py_4()
                .flex()
                .flex_col()
                .gap_4()
                .child(chart_settings_section_header(view.section, theme))
                .child(content),
        )
        .children(match view.templates.overlay {
            ChartSettingsTemplateOverlay::SaveDialog => Some(chart_settings_template_save_dialog(
                terminal,
                menu,
                view.templates.name_input,
                view.templates.error,
                theme,
            )),
            ChartSettingsTemplateOverlay::DeleteDialog(index) => {
                view.templates.templates.get(index).map(|template| {
                    chart_settings_template_delete_dialog(terminal, template, theme)
                })
            }
            ChartSettingsTemplateOverlay::Closed
            | ChartSettingsTemplateOverlay::Menu
            | ChartSettingsTemplateOverlay::TemplatesFlyout => None,
        })
}

fn chart_settings_section_header(section: ChartSettingsSection, theme: &AerisTheme) -> Div {
    let colors = theme.colors;
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .text_base()
                .font_weight(platform_font_weight(TypographyRole::Emphasis))
                .text_color(gpui_color(colors.text_primary))
                .child(section.label()),
        )
        .child(
            div()
                .text_xs()
                .text_color(gpui_color(colors.text_dim))
                .child(section.description()),
        )
}

pub(super) fn centered_floating_panel_origin(
    viewport: gpui::Size<Pixels>,
    panel_size: gpui::Size<Pixels>,
) -> gpui::Point<Pixels> {
    point(
        (viewport.width - panel_size.width) / 2.0,
        (viewport.height - panel_size.height) / 2.0,
    )
}

/// Screen-aware scale of the settings panel: part of the shared menu growth, so it stays
/// compact on large screens.
fn chart_settings_scale(viewport: gpui::Size<Pixels>) -> MenuScale {
    MenuScale::for_viewport(viewport).with_growth_share(CHART_SETTINGS_GROWTH_SHARE)
}

/// Keeps a dragged settings panel fully inside the window, even after the window shrinks.
/// Keeps a dragged floating panel inside the window, inset by the overlay edge margin.
pub(super) fn clamp_floating_panel_origin(
    origin: gpui::Point<Pixels>,
    viewport: gpui::Size<Pixels>,
    panel_size: gpui::Size<Pixels>,
) -> gpui::Point<Pixels> {
    clamp_panel_origin_within(origin, viewport, panel_size, px(OVERLAY_EDGE_MARGIN))
}

/// Keeps a panel inside the window, `margin` from every edge.
pub(super) fn clamp_panel_origin_within(
    origin: gpui::Point<Pixels>,
    viewport: gpui::Size<Pixels>,
    panel_size: gpui::Size<Pixels>,
    margin: Pixels,
) -> gpui::Point<Pixels> {
    let max_x = (viewport.width - panel_size.width - margin).max(margin);
    let max_y = (viewport.height - panel_size.height - margin).max(margin);
    point(
        origin.x.max(margin).min(max_x),
        origin.y.max(margin).min(max_y),
    )
}

/// Grows the 840x600 design with the compact settings scale and insets it inside smaller
/// viewports.
pub(super) fn chart_settings_panel_size(viewport: gpui::Size<Pixels>) -> gpui::Size<Pixels> {
    let scale = chart_settings_scale(viewport);
    let horizontal_margin = OVERLAY_EDGE_MARGIN * 2.0;
    let vertical_margin = OVERLAY_EDGE_MARGIN * 2.0;
    size(
        px(scale
            .len(CHART_SETTINGS_PANEL_WIDTH)
            .min((f32::from(viewport.width) - horizontal_margin).max(0.0))),
        px(scale
            .len(CHART_SETTINGS_PANEL_HEIGHT)
            .min((f32::from(viewport.height) - vertical_margin).max(0.0))),
    )
}

fn chart_settings_sidebar(
    terminal: &Entity<TerminalApp>,
    menu: &ChartContextMenu,
    selected: ChartSettingsSection,
    templates: ChartSettingsTemplateView<'_>,
    theme: &AerisTheme,
) -> impl IntoElement {
    let sections = TabList::sidebar(
        "chart_settings_sections",
        tr!(chart_menu::CHART_SETTINGS_SECTIONS),
    )
    .gap_1()
    .flex_1()
    .min_h_0()
    .children(ChartSettingsSection::ALL.into_iter().map(|section| {
        let terminal = terminal.clone();
        Tab::new(("chart_settings_section", section as usize), theme)
            .sidebar()
            .selected(selected == section)
            .h(design_rems(28.0))
            .px_1p5()
            .gap_1p5()
            .text_xs()
            .when(selected != section, |tab| {
                tab.font_weight(platform_font_weight(TypographyRole::Normal))
            })
            .on_click(move |_, _, cx| {
                terminal.update(cx, |terminal, terminal_cx| {
                    terminal.set_chart_settings_section(section, terminal_cx);
                });
                cx.stop_propagation();
            })
            .child(header_icon(section.icon()).with_size(px(16.0)))
            .child(section.label())
    }));
    div()
        .id("chart_settings_sidebar")
        .w(design_rems(CHART_SETTINGS_SIDEBAR_WIDTH))
        .h_full()
        .flex_none()
        .flex()
        .flex_col()
        .p_2()
        .border_r(px(theme.dimensions.border_width))
        .border_color(gpui_color(theme.colors.border_primary))
        .child(sections)
        .child(
            div()
                .flex_none()
                .pt_2()
                .border_t(px(theme.dimensions.border_width))
                .border_color(gpui_color(theme.colors.border_primary))
                .child(chart_settings_template_control(
                    terminal, menu, templates, theme,
                )),
        )
}

fn chart_settings_template_control(
    terminal: &Entity<TerminalApp>,
    menu: &ChartContextMenu,
    state: ChartSettingsTemplateView<'_>,
    theme: &AerisTheme,
) -> impl IntoElement {
    let toggle = terminal.clone();
    let open = state.overlay.menu_open();
    let button = Button::new("chart_settings_templates", theme)
        .variant(ButtonVariant::Secondary)
        .trigger()
        .full_width()
        .open(open)
        .label(tr!(chart_menu::TEMPLATE))
        .caret(header_icon(HugeIcon::ChevronDown))
        .on_click(move |_, _, cx| {
            toggle.update(cx, |terminal, terminal_cx| {
                terminal.toggle_chart_settings_template_menu(terminal_cx);
            });
        });
    // The flyout hangs off the trigger, beside the menu that opens above it, so its last row
    // lines up with the menu's last row, the one that opens it.
    let trigger = div().relative().w_full().child(button).children(
        (state.overlay == ChartSettingsTemplateOverlay::TemplatesFlyout).then(|| {
            gpui::deferred(
                div()
                    .absolute()
                    .bottom_full()
                    .mb(ANCHOR_GAP)
                    .left(design_rems(
                        CHART_SETTINGS_TEMPLATE_MENU_WIDTH + TIMEFRAME_FLYOUT_GAP,
                    ))
                    .child(chart_settings_templates_flyout(
                        terminal, menu, state, theme,
                    )),
            )
        }),
    );
    let menu = open.then(|| chart_settings_template_menu(terminal, menu, state, theme));
    // The settings panel closes its popovers on any press inside it; presses on this control
    // belong to the trigger and its menus.
    div()
        .w_full()
        .on_any_mouse_down(|_, _, cx| cx.stop_propagation())
        .child(
            MenuAnchor::new("chart_settings_template_anchor", trigger)
                .full_width()
                .menu(menu),
        )
}

fn saved_templates_row(
    terminal: &Entity<TerminalApp>,
    state: ChartSettingsTemplateView<'_>,
    theme: &AerisTheme,
) -> MenuRow {
    let flyout_open = state.overlay == ChartSettingsTemplateOverlay::TemplatesFlyout;
    let hover = terminal.clone();
    let open_flyout = terminal.clone();
    MenuRow::compact("chart_template_saved", tr!(chart_menu::TEMPLATES), theme)
        .highlighted(flyout_open)
        .trailing(
            header_icon(HugeIcon::ArrowRight)
                .with_size(px(16.0))
                .color(gpui_color(theme.colors.text_secondary)),
        )
        .on_hover(move |hovered, _, cx| {
            if *hovered {
                hover.update(cx, |terminal, terminal_cx| {
                    terminal.set_chart_settings_templates_flyout(true, terminal_cx);
                });
            }
        })
        .on_click(move |_, _, cx| {
            open_flyout.update(cx, |terminal, terminal_cx| {
                terminal.set_chart_settings_templates_flyout(true, terminal_cx);
            });
        })
}

fn chart_settings_template_menu(
    terminal: &Entity<TerminalApp>,
    menu: &ChartContextMenu,
    state: ChartSettingsTemplateView<'_>,
    theme: &AerisTheme,
) -> MenuPanel {
    let reset = terminal.clone();
    let reset_menu = menu.clone();
    let save = terminal.clone();
    let apply_all = terminal.clone();
    let apply_all_menu = menu.clone();
    let mut actions = vec![
        MenuRow::compact(
            "chart_template_reset",
            tr!(chart_menu::RESET_TO_DEFAULTS),
            theme,
        )
        .on_click(move |_, _, cx| {
            reset.update(cx, |terminal, terminal_cx| {
                terminal.reset_chart_settings(&reset_menu, terminal_cx);
            });
        }),
        MenuRow::compact(
            "chart_template_save",
            tr!(chart_menu::SAVE_AS_TEMPLATE),
            theme,
        )
        .on_click(move |_, window, cx| {
            save.update(cx, |terminal, terminal_cx| {
                terminal.open_chart_settings_template_save_dialog(window, terminal_cx);
            });
        }),
    ];
    if state.apply_to_all {
        actions.push(
            MenuRow::compact(
                "chart_template_apply_all",
                tr!(chart_menu::APPLY_TO_ALL_CHARTS),
                theme,
            )
            .on_click(move |_, _, cx| {
                apply_all.update(cx, |terminal, terminal_cx| {
                    terminal.apply_chart_settings_to_all(&apply_all_menu, terminal_cx);
                });
            }),
        );
    }
    let actions = actions.into_iter().map(|row| {
        let hover = terminal.clone();
        row.on_hover(move |hovered, _, cx| {
            if *hovered {
                hover.update(cx, |terminal, terminal_cx| {
                    terminal.set_chart_settings_templates_flyout(false, terminal_cx);
                });
            }
        })
    });
    MenuPanel::new(
        "chart_settings_template_menu",
        MenuPlacement::Anchored {
            side: MenuSide::Above,
            align: MenuAlign::Start,
        },
        theme,
    )
    .width(design_rems(CHART_SETTINGS_TEMPLATE_MENU_WIDTH))
    .animate_from(PopupAnimationOrigin::BOTTOM_LEFT)
    .children(actions)
    .separator()
    .child(saved_templates_row(terminal, state, theme))
}

/// Width of the template menu and of its saved-templates flyout.
const CHART_SETTINGS_TEMPLATE_MENU_WIDTH: f32 = 240.0;

/// The saved templates: a row applies its template, its trash button asks to delete it.
fn chart_settings_templates_flyout(
    terminal: &Entity<TerminalApp>,
    menu: &ChartContextMenu,
    state: ChartSettingsTemplateView<'_>,
    theme: &AerisTheme,
) -> MenuPanel {
    let rows = state.templates.iter().enumerate().map(|(index, template)| {
        let apply = terminal.clone();
        let apply_menu = menu.clone();
        let delete = terminal.clone();
        MenuRow::compact(("chart_template", index), template.name.clone(), theme)
            .trailing(
                Button::new(("chart_template_delete", index), theme)
                    .variant(ButtonVariant::Ghost)
                    .button_size(ButtonSize::Sm)
                    .icon(header_icon(HugeIcon::Trash))
                    .aria_label(tr!(chart_menu::DELETE_TEMPLATE, name = template.name))
                    .danger_on_hover()
                    .tab_stop(false)
                    .on_click(move |_, _, cx| {
                        delete.update(cx, |terminal, terminal_cx| {
                            terminal.confirm_chart_settings_template_delete(index, terminal_cx);
                        });
                        cx.stop_propagation();
                    }),
            )
            .on_click(move |_, _, cx| {
                apply.update(cx, |terminal, terminal_cx| {
                    terminal.apply_named_chart_settings_template(&apply_menu, index, terminal_cx);
                });
            })
    });
    let empty = state.templates.is_empty().then(|| {
        MenuRow::compact(
            "chart_template_none",
            tr!(chart_menu::NO_SAVED_TEMPLATES),
            theme,
        )
        .disabled(true)
    });
    MenuPanel::new(
        "chart_settings_templates_flyout",
        MenuPlacement::InFlow,
        theme,
    )
    .width(design_rems(CHART_SETTINGS_TEMPLATE_MENU_WIDTH))
    .max_height(design_rems(360.0))
    .animate_from(PopupAnimationOrigin::new(0.0, 1.0))
    .children(rows)
    .children(empty)
}

fn chart_settings_template_delete_dialog(
    terminal: &Entity<TerminalApp>,
    template: &WorkspaceChartSettingsTemplateState,
    theme: &AerisTheme,
) -> AnyElement {
    let cancel = terminal.clone();
    let confirm = terminal.clone();
    ConfirmationDialog::new(
        "chart_template_delete_dialog",
        tr!(chart_menu::DELETE_CHART_TEMPLATE_TITLE),
        ConfirmationTone::Destructive,
        theme,
        move |_, cx| {
            cancel.update(cx, |terminal, terminal_cx| {
                terminal.cancel_chart_settings_template_delete(terminal_cx);
            });
        },
        move |_, cx| {
            confirm.update(cx, |terminal, terminal_cx| {
                terminal.delete_chart_settings_template(terminal_cx);
            });
        },
    )
    .confirm_label(tr!(chart_menu::DELETE))
    .message(tr!(
        chart_menu::DELETE_TEMPLATE_MESSAGE,
        name = template.name
    ))
    .into_any_element()
}

fn chart_settings_template_save_dialog(
    terminal: &Entity<TerminalApp>,
    menu: &ChartContextMenu,
    input: Option<&Entity<InputState>>,
    error: Option<&str>,
    theme: &AerisTheme,
) -> AnyElement {
    let cancel = terminal.clone();
    let save = terminal.clone();
    let save_menu = menu.clone();
    ConfirmationDialog::new(
        "chart_template_save_dialog",
        tr!(chart_menu::SAVE_CHART_TEMPLATE_TITLE),
        ConfirmationTone::Positive,
        theme,
        move |_, cx| {
            cancel.update(cx, |terminal, terminal_cx| {
                terminal.cancel_chart_settings_template_save(terminal_cx);
            });
        },
        move |_, cx| {
            save.update(cx, |terminal, terminal_cx| {
                terminal.save_chart_settings_template(&save_menu, terminal_cx);
            });
        },
    )
    .confirm_label(tr!(chart_menu::SAVE))
    .children(input.map(|input| Input::new(input).platform(theme)))
    .children(error.map(|error| {
        div()
            .text_xs()
            .text_color(gpui_color(theme.colors.danger))
            .child(error.to_string())
    }))
    .into_any_element()
}

/// Height of one settings row.
const SETTINGS_ROW_HEIGHT: f32 = 36.0;
/// Shared width of the chart's color pills, column captions and select triggers.
const CHART_CONTROL_WIDTH: f32 = 104.0;
/// Width of the trailing switch column of paired rows. Rows without a switch keep it empty so
/// every row's colors line up under their captions.
const SETTINGS_SWITCH_COLUMN_WIDTH: f32 = 44.0;
/// The engine's hidden crosshair mode.
const CROSSHAIR_HIDDEN: u8 = 2;

/// What every settings row needs: the app that applies changes, the chart they target, the
/// open color picker and dropdown, and the theme.
#[derive(Clone, Copy)]
struct SettingsUi<'a> {
    terminal: &'a Entity<TerminalApp>,
    menu: &'a ChartContextMenu,
    color_picker: Option<&'a ChartColorPickerState>,
    open_select: Option<&'static str>,
    theme: &'a AerisTheme,
}

impl SettingsUi<'_> {
    fn apply_on_change(
        self,
        action: ChartSettingsAction,
    ) -> impl Fn(bool, &gpui::ClickEvent, &mut Window, &mut App) + 'static {
        let terminal = self.terminal.clone();
        let menu = self.menu.clone();
        move |_, _, _, cx| {
            terminal.update(cx, |terminal, terminal_cx| {
                terminal.apply_chart_settings_action(&menu, action, terminal_cx);
            });
        }
    }
}

/// The trailing switch of a paired color row.
#[derive(Clone, Copy)]
enum PairSwitch {
    /// The group has no switch column.
    Absent,
    /// The group has a switch column, but this part is always drawn.
    Empty,
    /// Shows or hides the part; its colors lock while it is hidden.
    Toggle(bool, ChartSettingsAction),
}

impl PairSwitch {
    const fn has_column(self) -> bool {
        !matches!(self, Self::Absent)
    }

    const fn part_visible(self) -> bool {
        match self {
            Self::Toggle(visible, _) => visible,
            Self::Absent | Self::Empty => true,
        }
    }
}

/// One color of a settings row: which setting it edits and the color the chart paints.
#[derive(Clone, Copy)]
struct ColorCell<'a> {
    setting: ChartColorSetting,
    value: &'a str,
}

/// A single-choice setting: the options, which is selected, and the action each applies.
type SettingChoice = (&'static str, bool, ChartSettingsAction);
type Choices<'a> = &'a [SettingChoice];

fn setting_choice<T: PartialEq>(
    current: T,
    action: fn(T) -> ChartSettingsAction,
) -> impl Fn(&'static str, T) -> SettingChoice {
    move |label, value| (label, current == value, action(value))
}

/// Identity and text of a single-choice row. `id` keeps rows that share a label (two "Style"
/// rows on one page) distinct.
#[derive(Clone, Copy)]
struct ChoiceRow {
    id: &'static str,
    label: &'static str,
    hint: Option<&'static str>,
    enabled: bool,
}

impl ChoiceRow {
    const fn new(id: &'static str, label: &'static str) -> Self {
        Self {
            id,
            label,
            hint: None,
            enabled: true,
        }
    }

    const fn hint(mut self, hint: &'static str) -> Self {
        self.hint = Some(hint);
        self
    }

    const fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }
}

/// A further checkbox under a [`SwitchWithOption`], locked with it while its switch is off.
#[derive(Clone, Copy)]
struct SwitchOption {
    label: &'static str,
    checked: bool,
    action: ChartSettingsAction,
}

/// A switch and the one option that refines it.
#[derive(Clone, Copy)]
struct SwitchWithOption {
    label: &'static str,
    hint: Option<&'static str>,
    enabled: bool,
    action: ChartSettingsAction,
    option: &'static str,
    option_checked: bool,
    option_action: ChartSettingsAction,
}

fn chart_symbol_settings(ui: SettingsUi<'_>, snapshot: &ChartSettingsSnapshot) -> AnyElement {
    let title = snapshot.chart_type.label();
    let appearance = &snapshot.appearance;
    let defaults = &snapshot.theme_defaults;
    let colors = &snapshot.series_colors;
    let groups = match snapshot.chart_type {
        ChartType::Candles
        | ChartType::HollowCandles
        | ChartType::HollowCandlesBullish
        | ChartType::HollowCandlesBearish
        | ChartType::HeikinAshi => vec![candle_group(ui, title, appearance, defaults)],
        ChartType::Footprint => vec![footprint_group(ui, title, snapshot.order_flow)],
        ChartType::Tpo => vec![tpo_group(ui, title, snapshot.tpo)],
        ChartType::Bars => vec![bar_group(ui, title, appearance, defaults)],
        ChartType::Line | ChartType::LineWithMarkers | ChartType::BrushableArea => {
            vec![line_group(ui, title, appearance, colors)]
        }
        ChartType::Area => vec![
            line_group(ui, tr!(chart_menu::LINE), appearance, colors),
            area_fill_group(ui, colors),
        ],
        ChartType::Baseline => vec![baseline_group(ui, title, appearance, colors)],
    };
    settings_groups(groups, ui.theme)
}

fn candle_group(
    ui: SettingsUi<'_>,
    title: &'static str,
    appearance: &ChartAppearanceSettings,
    defaults: &ChartThemeDefaults,
) -> AnyElement {
    let candle = effective_candle_colors(appearance, defaults);
    let cell = |setting, value| ColorCell { setting, value };
    settings_group(
        title,
        [
            settings_pair_captions(tr!(chart_menu::UP), tr!(chart_menu::DOWN), true, ui.theme),
            settings_color_pair_row(
                ui,
                tr!(chart_menu::BODY),
                [
                    cell(ChartColorSetting::Up, &candle.up),
                    cell(ChartColorSetting::Down, &candle.down),
                ],
                PairSwitch::Empty,
            ),
            settings_color_pair_row(
                ui,
                tr!(chart_menu::BORDERS),
                [
                    cell(ChartColorSetting::BorderUp, &candle.border_up),
                    cell(ChartColorSetting::BorderDown, &candle.border_down),
                ],
                PairSwitch::Toggle(
                    appearance.border_visible,
                    ChartSettingsAction::ToggleBorders,
                ),
            ),
            settings_color_pair_row(
                ui,
                tr!(chart_menu::WICKS),
                [
                    cell(ChartColorSetting::WickUp, &candle.wick_up),
                    cell(ChartColorSetting::WickDown, &candle.wick_down),
                ],
                PairSwitch::Toggle(appearance.wick_visible, ChartSettingsAction::ToggleWicks),
            ),
        ],
        ui.theme,
    )
}

/// The candle colors Aeris Charts paints. Bodies use the engine's own theme resolution; an
/// unpinned wick or border follows its body color (the engine's reference-parity rule), not
/// the theme color, so a custom body shows the same wick and border the chart draws.
#[derive(Debug, PartialEq, Eq)]
struct CandleColors {
    up: String,
    down: String,
    wick_up: String,
    wick_down: String,
    border_up: String,
    border_down: String,
}

fn effective_candle_colors(
    appearance: &ChartAppearanceSettings,
    defaults: &ChartThemeDefaults,
) -> CandleColors {
    let up = effective_appearance_color(&appearance.up_color, &defaults.bullish);
    let down = effective_appearance_color(&appearance.down_color, &defaults.bearish);
    let follow = |part: &ChartAppearanceColor, body: &str| match part {
        ChartAppearanceColor::Custom(color) => color.clone(),
        ChartAppearanceColor::Theme => body.to_string(),
    };
    CandleColors {
        wick_up: follow(&appearance.wick_up_color, &up),
        wick_down: follow(&appearance.wick_down_color, &down),
        border_up: follow(&appearance.border_up_color, &up),
        border_down: follow(&appearance.border_down_color, &down),
        up,
        down,
    }
}

fn footprint_display_row(ui: SettingsUi<'_>, current: FootprintDisplayMode) -> AnyElement {
    let mode = setting_choice(current, ChartSettingsAction::FootprintMode);
    settings_select_row(
        ui,
        ChoiceRow::new("footprint_display", tr!(chart_menu::DISPLAY)),
        &[
            mode(
                tr!(chart_menu::FOOTPRINT_VOLUME_PROFILE),
                FootprintDisplayMode::VolumeProfile,
            ),
            mode(
                tr!(chart_menu::FOOTPRINT_BID_ASK_PROFILE),
                FootprintDisplayMode::BidAskProfile,
            ),
            mode(
                tr!(chart_menu::FOOTPRINT_DELTA_PROFILE),
                FootprintDisplayMode::DeltaProfile,
            ),
            mode(
                tr!(chart_menu::FOOTPRINT_DELTA_VOLUME),
                FootprintDisplayMode::DeltaVolumeSplit,
            ),
            mode(
                tr!(chart_menu::FOOTPRINT_BID_ASK_BOX),
                FootprintDisplayMode::BidAskBox,
            ),
            mode(
                tr!(chart_menu::FOOTPRINT_VOLUME_BOX),
                FootprintDisplayMode::VolumeBox,
            ),
        ],
    )
}

fn footprint_group(
    ui: SettingsUi<'_>,
    title: &'static str,
    settings: OrderFlowSettings,
) -> AnyElement {
    let rows = setting_choice(
        settings.ticks_per_row,
        ChartSettingsAction::FootprintTicksPerRow,
    );
    settings_group(
        title,
        [
            footprint_display_row(ui, settings.display_mode),
            settings_select_row(
                ui,
                ChoiceRow::new("footprint_row_size", tr!(chart_menu::ROW_SIZE))
                    .hint(tr!(chart_menu::ROW_SIZE_HINT)),
                &[
                    rows(tr!(chart_menu::AUTO), 0),
                    rows("1", 1),
                    rows("2", 2),
                    rows("5", 5),
                    rows("10", 10),
                    rows("25", 25),
                    rows("50", 50),
                    rows("100", 100),
                ],
            ),
            settings_switch_row(
                ui,
                tr!(chart_menu::FOOTPRINT_NAKED_POCS),
                None,
                settings.footprint_extensions[FootprintExtension::NakedPocs],
                ChartSettingsAction::ToggleFootprintNakedPocs,
            ),
            settings_switch_row(
                ui,
                tr!(chart_menu::FOOTPRINT_STACKED_ZONES),
                None,
                settings.footprint_extensions[FootprintExtension::StackedImbalanceZones],
                ChartSettingsAction::ToggleFootprintStackedImbalanceZones,
            ),
            settings_switch_row(
                ui,
                tr!(chart_menu::FOOTPRINT_UNFINISHED_AUCTIONS),
                None,
                settings.footprint_extensions[FootprintExtension::UnfinishedAuctions],
                ChartSettingsAction::ToggleFootprintUnfinishedAuctions,
            ),
            settings_switch_row(
                ui,
                tr!(chart_menu::FOOTPRINT_EXTENDED_STATS),
                None,
                settings.show_extended_summary,
                ChartSettingsAction::ToggleFootprintExtendedSummary,
            ),
            settings_switch_row(
                ui,
                tr!(chart_menu::FOOTPRINT_HISTORY),
                Some(tr!(chart_menu::FOOTPRINT_HISTORY_HINT)),
                !settings.live_only,
                ChartSettingsAction::ToggleFootprintHistory,
            ),
        ],
        ui.theme,
    )
}

/// The TPO chart type's settings: how prints draw, the minutes each letter covers, the value
/// area and the initial balance. Every choice is inside the range the chart accepts.
fn tpo_group(ui: SettingsUi<'_>, title: &'static str, settings: TpoSettings) -> AnyElement {
    let cells = setting_choice(settings.cells, ChartSettingsAction::TpoCells);
    let period = setting_choice(settings.period_minutes, ChartSettingsAction::TpoPeriod);
    let value_area = setting_choice(
        settings.value_area_percent,
        ChartSettingsAction::TpoValueArea,
    );
    let initial_balance = setting_choice(
        settings.initial_balance_periods,
        ChartSettingsAction::TpoInitialBalance,
    );
    settings_group(
        title,
        [
            settings_select_row(
                ui,
                ChoiceRow::new("tpo_cells", tr!(chart_menu::TPO_CELLS))
                    .hint(tr!(chart_menu::TPO_CELLS_DESCRIPTION)),
                &[
                    cells(tr!(chart_menu::TPO_LETTERS), TpoCells::Letters),
                    cells(tr!(chart_menu::TPO_BLOCKS), TpoCells::Blocks),
                ],
            ),
            settings_select_row(
                ui,
                ChoiceRow::new("tpo_period", tr!(chart_menu::TPO_PERIOD))
                    .hint(tr!(chart_menu::TPO_PERIOD_DESCRIPTION)),
                &[
                    period("5", 5),
                    period("15", 15),
                    period("30", 30),
                    period("60", 60),
                    period("120", 120),
                    period("240", 240),
                ],
            ),
            settings_select_row(
                ui,
                ChoiceRow::new("tpo_value_area", tr!(chart_menu::VALUE_AREA))
                    .hint(tr!(chart_menu::VALUE_AREA_DESCRIPTION)),
                &[
                    value_area("60%", 60),
                    value_area("65%", 65),
                    value_area("68%", 68),
                    value_area("70%", 70),
                    value_area("75%", 75),
                    value_area("80%", 80),
                ],
            ),
            settings_select_row(
                ui,
                ChoiceRow::new("tpo_initial_balance", tr!(chart_menu::INITIAL_BALANCE))
                    .hint(tr!(chart_menu::INITIAL_BALANCE_DESCRIPTION)),
                &[
                    initial_balance("1", 1),
                    initial_balance("2", 2),
                    initial_balance("3", 3),
                    initial_balance("4", 4),
                ],
            ),
        ],
        ui.theme,
    )
}

fn bar_group(
    ui: SettingsUi<'_>,
    title: &'static str,
    appearance: &ChartAppearanceSettings,
    defaults: &ChartThemeDefaults,
) -> AnyElement {
    let up = effective_appearance_color(&appearance.up_color, &defaults.bullish);
    let down = effective_appearance_color(&appearance.down_color, &defaults.bearish);
    settings_group(
        title,
        [
            settings_pair_captions(tr!(chart_menu::UP), tr!(chart_menu::DOWN), false, ui.theme),
            settings_color_pair_row(
                ui,
                tr!(chart_menu::BARS),
                [
                    ColorCell {
                        setting: ChartColorSetting::Up,
                        value: &up,
                    },
                    ColorCell {
                        setting: ChartColorSetting::Down,
                        value: &down,
                    },
                ],
                PairSwitch::Absent,
            ),
            settings_switch_row(
                ui,
                tr!(chart_menu::OPEN_TICK),
                Some(tr!(chart_menu::OPEN_TICK_HINT)),
                appearance.open_visible,
                ChartSettingsAction::ToggleOpen,
            ),
            settings_switch_row(
                ui,
                tr!(chart_menu::THIN_BARS),
                Some(tr!(chart_menu::THIN_BARS_HINT)),
                appearance.thin_bars,
                ChartSettingsAction::ToggleThinBars,
            ),
        ],
        ui.theme,
    )
}

fn line_group(
    ui: SettingsUi<'_>,
    title: &'static str,
    appearance: &ChartAppearanceSettings,
    colors: &ChartSeriesColors,
) -> AnyElement {
    settings_group(
        title,
        [
            settings_color_row(
                ui,
                tr!(chart_menu::COLOR),
                ColorCell {
                    setting: ChartColorSetting::Line,
                    value: &colors.line,
                },
                true,
            ),
            line_width_row(ui, appearance),
            line_style_row(ui, appearance),
        ],
        ui.theme,
    )
}

/// The area's gradient: top at the series line, bottom at the plot floor. An unpinned stop
/// shows the translucent default Aeris Charts derives from the line color.
fn area_fill_group(ui: SettingsUi<'_>, colors: &ChartSeriesColors) -> AnyElement {
    settings_group(
        tr!(chart_menu::FILL),
        [
            settings_pair_captions(
                tr!(chart_menu::TOP),
                tr!(chart_menu::BOTTOM),
                false,
                ui.theme,
            ),
            settings_color_pair_row(
                ui,
                tr!(chart_menu::COLORS),
                [
                    ColorCell {
                        setting: ChartColorSetting::AreaTop,
                        value: &colors.area_top,
                    },
                    ColorCell {
                        setting: ChartColorSetting::AreaBottom,
                        value: &colors.area_bottom,
                    },
                ],
                PairSwitch::Absent,
            ),
        ],
        ui.theme,
    )
}

fn baseline_group(
    ui: SettingsUi<'_>,
    title: &'static str,
    appearance: &ChartAppearanceSettings,
    colors: &ChartSeriesColors,
) -> AnyElement {
    settings_group(
        title,
        [
            settings_pair_captions(
                tr!(chart_menu::ABOVE),
                tr!(chart_menu::BELOW),
                false,
                ui.theme,
            ),
            settings_color_pair_row(
                ui,
                tr!(chart_menu::COLORS),
                [
                    ColorCell {
                        setting: ChartColorSetting::BaselineTop,
                        value: &colors.baseline_top,
                    },
                    ColorCell {
                        setting: ChartColorSetting::BaselineBottom,
                        value: &colors.baseline_bottom,
                    },
                ],
                PairSwitch::Absent,
            ),
            line_width_row(ui, appearance),
            line_style_row(ui, appearance),
        ],
        ui.theme,
    )
}

fn line_width_row(ui: SettingsUi<'_>, appearance: &ChartAppearanceSettings) -> AnyElement {
    let width = setting_choice(appearance.line_width, ChartSettingsAction::LineWidth);
    settings_select_row(
        ui,
        ChoiceRow::new("line_width", tr!(chart_menu::WIDTH)),
        &[width("1", 1), width("2", 2), width("3", 3), width("4", 4)],
    )
}

fn line_style_row(ui: SettingsUi<'_>, appearance: &ChartAppearanceSettings) -> AnyElement {
    let style = setting_choice(appearance.line_style, ChartSettingsAction::LineStyle);
    settings_select_row(
        ui,
        ChoiceRow::new("line_style", tr!(chart_menu::STYLE)),
        &[
            style(tr!(chart_menu::STYLE_SOLID), 0),
            style(tr!(chart_menu::STYLE_DOTTED), 1),
            style(tr!(chart_menu::STYLE_DASHED), 2),
        ],
    )
}

fn chart_canvas_settings(ui: SettingsUi<'_>, snapshot: &ChartSettingsSnapshot) -> AnyElement {
    settings_groups(
        [
            canvas_surface_group(ui, snapshot),
            canvas_axis_group(ui, snapshot),
            canvas_grid_group(ui, snapshot),
            canvas_crosshair_group(ui, snapshot),
        ],
        ui.theme,
    )
}

fn canvas_surface_group(ui: SettingsUi<'_>, snapshot: &ChartSettingsSnapshot) -> AnyElement {
    let (appearance, defaults) = (&snapshot.appearance, &snapshot.theme_defaults);
    let background = effective_appearance_color(&appearance.background_color, &defaults.background);
    let text = effective_appearance_color(&appearance.text_color, &defaults.text);
    settings_group(
        tr!(chart_menu::CHART),
        [
            settings_color_row(
                ui,
                tr!(chart_menu::BACKGROUND),
                ColorCell {
                    setting: ChartColorSetting::Background,
                    value: &background,
                },
                true,
            ),
            settings_color_row(
                ui,
                tr!(chart_menu::TEXT),
                ColorCell {
                    setting: ChartColorSetting::Text,
                    value: &text,
                },
                true,
            ),
        ],
        ui.theme,
    )
}

/// Axis text follows the chart text color until it is pinned.
fn canvas_axis_group(ui: SettingsUi<'_>, snapshot: &ChartSettingsSnapshot) -> AnyElement {
    let (axis, defaults) = (&snapshot.axis, &snapshot.theme_defaults);
    let border = effective_appearance_color(&axis.border_color, &defaults.axis_border);
    let chart_text = effective_appearance_color(&snapshot.appearance.text_color, &defaults.text);
    let text = effective_appearance_color(&axis.text_color, &chart_text);
    settings_group(
        tr!(chart_menu::AXES),
        [
            settings_switch_row(
                ui,
                tr!(chart_menu::SHOW_AXIS_BORDERS),
                None,
                axis.border_visible,
                ChartSettingsAction::ToggleAxisBorders,
            ),
            settings_color_row(
                ui,
                tr!(chart_menu::BORDER),
                ColorCell {
                    setting: ChartColorSetting::AxisBorder,
                    value: &border,
                },
                true,
            ),
            settings_color_row(
                ui,
                tr!(chart_menu::TEXT),
                ColorCell {
                    setting: ChartColorSetting::AxisText,
                    value: &text,
                },
                true,
            ),
        ],
        ui.theme,
    )
}

fn canvas_grid_group(ui: SettingsUi<'_>, snapshot: &ChartSettingsSnapshot) -> AnyElement {
    let appearance = &snapshot.appearance;
    let visible = appearance.grid_visible;
    let color = effective_appearance_color(&appearance.grid_color, &snapshot.theme_defaults.grid);
    let style = setting_choice(appearance.grid_style, ChartSettingsAction::GridStyle);
    settings_group(
        tr!(chart_menu::GRID_LINES),
        [
            settings_switch_row(
                ui,
                tr!(chart_menu::SHOW_GRID_LINES),
                None,
                visible,
                ChartSettingsAction::ToggleGrid,
            ),
            settings_color_row(
                ui,
                tr!(chart_menu::COLOR),
                ColorCell {
                    setting: ChartColorSetting::Grid,
                    value: &color,
                },
                visible,
            ),
            settings_select_row(
                ui,
                ChoiceRow::new("grid_style", tr!(chart_menu::STYLE)).enabled(visible),
                &[
                    style(tr!(chart_menu::STYLE_SOLID), 0),
                    style(tr!(chart_menu::STYLE_DOTTED), 1),
                    style(tr!(chart_menu::STYLE_DASHED), 2),
                ],
            ),
        ],
        ui.theme,
    )
}

fn crosshair_mode_hint(mode: u8) -> &'static str {
    match mode {
        1 => tr!(chart_menu::CROSSHAIR_HINT_MAGNET),
        CROSSHAIR_HIDDEN => tr!(chart_menu::CROSSHAIR_HINT_HIDDEN),
        3 => tr!(chart_menu::CROSSHAIR_HINT_OHLC),
        _ => tr!(chart_menu::CROSSHAIR_HINT_NORMAL),
    }
}

fn canvas_crosshair_group(ui: SettingsUi<'_>, snapshot: &ChartSettingsSnapshot) -> AnyElement {
    let appearance = &snapshot.appearance;
    let visible = snapshot.crosshair_mode != CROSSHAIR_HIDDEN;
    let color = effective_appearance_color(
        &appearance.crosshair_color,
        &snapshot.theme_defaults.crosshair,
    );
    let mode = setting_choice(snapshot.crosshair_mode, ChartSettingsAction::CrosshairMode);
    let width = setting_choice(
        appearance.crosshair_width,
        ChartSettingsAction::CrosshairWidth,
    );
    let style = setting_choice(
        appearance.crosshair_style,
        ChartSettingsAction::CrosshairStyle,
    );
    settings_group(
        tr!(chart_menu::CROSSHAIR),
        [
            settings_select_row(
                ui,
                ChoiceRow::new("crosshair_mode", tr!(chart_menu::MODE))
                    .hint(crosshair_mode_hint(snapshot.crosshair_mode)),
                &[
                    mode(tr!(chart_menu::CROSSHAIR_NORMAL), 0),
                    mode(tr!(chart_menu::CROSSHAIR_MAGNET), 1),
                    mode(tr!(chart_menu::CROSSHAIR_OHLC), 3),
                    mode(tr!(chart_menu::CROSSHAIR_HIDDEN), CROSSHAIR_HIDDEN),
                ],
            ),
            settings_color_row(
                ui,
                tr!(chart_menu::COLOR),
                ColorCell {
                    setting: ChartColorSetting::Crosshair,
                    value: &color,
                },
                visible,
            ),
            settings_select_row(
                ui,
                ChoiceRow::new("crosshair_width", tr!(chart_menu::WIDTH)).enabled(visible),
                &[width("1", 1), width("2", 2), width("3", 3)],
            ),
            settings_select_row(
                ui,
                ChoiceRow::new("crosshair_style", tr!(chart_menu::STYLE)).enabled(visible),
                &[
                    style(tr!(chart_menu::STYLE_SOLID), 0),
                    style(tr!(chart_menu::STYLE_DOTTED), 1),
                    style(tr!(chart_menu::STYLE_DASHED), 2),
                ],
            ),
        ],
        ui.theme,
    )
}

fn chart_legend_settings(ui: SettingsUi<'_>, snapshot: &ChartSettingsSnapshot) -> AnyElement {
    let legend = snapshot.legend;
    let groups = [
        settings_group(
            tr!(chart_menu::SYMBOL),
            [settings_switch_with_options(
                ui,
                SwitchWithOption {
                    label: tr!(chart_menu::SYMBOL_LEGEND),
                    hint: None,
                    enabled: legend.symbol,
                    action: ChartSettingsAction::ToggleSymbolLegend,
                    option: tr!(chart_menu::OHLC_VALUES),
                    option_checked: legend.symbol_values,
                    option_action: ChartSettingsAction::ToggleSymbolLegendValues,
                },
                [SwitchOption {
                    label: tr!(chart_menu::EXCHANGE_LOGO),
                    checked: legend.symbol_logo,
                    action: ChartSettingsAction::ToggleSymbolLegendLogo,
                }],
            )],
            ui.theme,
        ),
        settings_group(
            tr!(chart_menu::INDICATORS),
            [settings_switch_with_option(
                ui,
                SwitchWithOption {
                    label: tr!(chart_menu::INDICATOR_LEGEND),
                    hint: None,
                    enabled: legend.indicators,
                    action: ChartSettingsAction::ToggleIndicatorLegend,
                    option: tr!(chart_menu::INDICATOR_VALUES),
                    option_checked: legend.indicator_values,
                    option_action: ChartSettingsAction::ToggleIndicatorLegendValues,
                },
            )],
            ui.theme,
        ),
    ];
    settings_groups(groups, ui.theme)
}

fn chart_trading_settings(ui: SettingsUi<'_>, snapshot: &ChartSettingsSnapshot) -> AnyElement {
    let visibility = snapshot.trading_visibility;
    let groups = [
        settings_group(
            tr!(chart_menu::ORDERS_AND_POSITIONS),
            [settings_switch_row(
                ui,
                tr!(chart_menu::ORDER_POSITION_LINES),
                Some(tr!(chart_menu::ORDER_POSITION_LINES_HINT)),
                visibility.show_order_management_lines,
                ChartSettingsAction::ToggleOrderManagementLines,
            )],
            ui.theme,
        ),
        settings_group(
            tr!(chart_menu::EXECUTIONS),
            [
                settings_switch_row(
                    ui,
                    tr!(chart_menu::EXECUTION_MARKS),
                    Some(tr!(chart_menu::EXECUTION_MARKS_HINT)),
                    visibility.show_execution_marks,
                    ChartSettingsAction::ToggleExecutionMarks,
                ),
                settings_switch_row(
                    ui,
                    tr!(chart_menu::FILL_GLOW),
                    Some(tr!(chart_menu::FILL_GLOW_HINT)),
                    snapshot.fill_glow_enabled,
                    ChartSettingsAction::ToggleFillGlow,
                ),
            ],
            ui.theme,
        ),
        settings_group(
            tr!(chart_menu::CHART_BUTTONS),
            [settings_switch_row(
                ui,
                tr!(chart_menu::QUICK_TRADE_BUTTONS),
                Some(tr!(chart_menu::QUICK_TRADE_BUTTONS_HINT)),
                snapshot.chart_trade_buttons_visible,
                ChartSettingsAction::ToggleChartTradeButtons,
            )],
            ui.theme,
        ),
    ];
    settings_groups(groups, ui.theme)
}

/// A row's label, with an optional muted hint below it. A locked row mutes its label too.
fn settings_label(
    label: &'static str,
    hint: Option<&'static str>,
    enabled: bool,
    theme: &AerisTheme,
) -> Div {
    let colors = theme.colors;
    div()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .text_sm()
                .font_weight(platform_font_weight(TypographyRole::Emphasis))
                .text_color(gpui_color(if enabled {
                    colors.text_primary
                } else {
                    colors.text_tertiary
                }))
                .child(label),
        )
        .children(hint.map(|hint| {
            div()
                .text_xs()
                .text_color(gpui_color(colors.text_dim))
                .child(hint)
        }))
}

/// One setting: label and hint on the left, its control on the right.
fn settings_row(
    label: &'static str,
    hint: Option<&'static str>,
    enabled: bool,
    control: impl IntoElement,
    theme: &AerisTheme,
) -> AnyElement {
    div()
        .min_h(design_rems(SETTINGS_ROW_HEIGHT))
        .py_1()
        .flex()
        .flex_wrap()
        .items_center()
        .justify_end()
        .gap_x_3()
        .gap_y_1()
        .child(settings_label(label, hint, enabled, theme).min_w(design_rems(140.0)))
        .child(control)
        .into_any_element()
}

fn settings_switch(
    ui: SettingsUi<'_>,
    label: &'static str,
    enabled: bool,
    action: ChartSettingsAction,
) -> Switch {
    Switch::new(label, label, enabled, ui.theme).on_change(ui.apply_on_change(action))
}

fn settings_switch_row(
    ui: SettingsUi<'_>,
    label: &'static str,
    hint: Option<&'static str>,
    enabled: bool,
    action: ChartSettingsAction,
) -> AnyElement {
    settings_row(
        label,
        hint,
        true,
        settings_switch(ui, label, enabled, action),
        ui.theme,
    )
}

/// A switch with its refining option as a checkbox right below it, in the same row block. The
/// option stays visible but locked while the switch is off, so turning the switch back on
/// restores the earlier choice.
fn settings_switch_with_option(ui: SettingsUi<'_>, row: SwitchWithOption) -> AnyElement {
    settings_switch_with_options(ui, row, [])
}

/// [`settings_switch_with_option`] with further refining options below its first.
fn settings_switch_with_options(
    ui: SettingsUi<'_>,
    row: SwitchWithOption,
    more: impl IntoIterator<Item = SwitchOption>,
) -> AnyElement {
    let more = more.into_iter().map(|option| {
        CheckboxRow::new(option.label, option.label, option.checked, ui.theme)
            .disabled(!row.enabled)
            .on_change(ui.apply_on_change(option.action))
    });
    div()
        .pb_2()
        .child(settings_switch_row(
            ui,
            row.label,
            row.hint,
            row.enabled,
            row.action,
        ))
        .child(
            CheckboxRow::new(row.option, row.option, row.option_checked, ui.theme)
                .disabled(!row.enabled)
                .on_change(ui.apply_on_change(row.option_action)),
        )
        .children(more)
        .into_any_element()
}

/// Effective CSS color of an appearance field whose theme-following value paints `theme_color`.
fn effective_appearance_color(color: &ChartAppearanceColor, theme_color: &str) -> String {
    match color {
        ChartAppearanceColor::Theme => theme_color.to_string(),
        ChartAppearanceColor::Custom(color) => color.clone(),
    }
}

/// A color as a round swatch over the transparency backdrop, so translucent colors read.
pub(super) fn color_swatch_dot(value: &str, theme: &AerisTheme) -> Div {
    let colors = theme.colors;
    div()
        .size(design_rems(16.0))
        .flex_none()
        .rounded_full()
        .border(platform_border_width(theme))
        .border_color(gpui_color(colors.border_secondary))
        .bg(transparency_backdrop(theme))
        .child(
            div()
                .size_full()
                .rounded_full()
                .bg(chart_css_color(value, colors.text_secondary)),
        )
}

/// Standard control width in the other settings dialogs.
pub(super) const SETTINGS_CONTROL_WIDTH: f32 = 120.0;

/// The secondary button that shows a color's swatch and hex code and opens its picker.
pub(super) fn color_swatch_button(
    id: impl Into<gpui::ElementId>,
    label: impl Into<SharedString>,
    value: &str,
    open: bool,
    theme: &AerisTheme,
) -> Button {
    let colors = theme.colors;
    Button::new(id, theme)
        .variant(ButtonVariant::Secondary)
        .w(design_rems(SETTINGS_CONTROL_WIDTH))
        .open(open)
        .aria_label(label)
        .leading(color_swatch_dot(value, theme))
        .child(
            // Sized for `#RRGGBBAA` so translucent colors fit on one line like opaque ones.
            div()
                .w(design_rems(72.0))
                .whitespace_nowrap()
                .text_xs()
                .text_color(gpui_color(colors.text_tertiary))
                .child(value.to_ascii_uppercase()),
        )
}

/// The secondary button that shows a color's swatch beside the color's name, for rows that set
/// a pair of related colors (up and down, bid and ask) side by side.
pub(super) fn named_color_button(
    id: impl Into<gpui::ElementId>,
    label: impl Into<SharedString>,
    value: &str,
    open: bool,
    theme: &AerisTheme,
) -> Button {
    let label = label.into();
    Button::new(id, theme)
        .variant(ButtonVariant::Secondary)
        .open(open)
        .aria_label(label.clone())
        .leading(color_swatch_dot(value, theme))
        .child(
            div()
                .whitespace_nowrap()
                .text_xs()
                .text_color(gpui_color(theme.colors.text_secondary))
                .child(label),
        )
}

/// A square secondary button holding only a color's swatch, named by its tooltip, for rows
/// that set many colors at once (one per study line).
pub(super) fn color_dot_button(
    id: impl Into<gpui::ElementId>,
    label: impl Into<SharedString>,
    value: &str,
    open: bool,
    theme: &AerisTheme,
) -> Button {
    let label = label.into();
    Button::new(id, theme)
        .variant(ButtonVariant::Secondary)
        .w(design_rems(ButtonSize::Default.logical_height()))
        .open(open)
        .aria_label(label.clone())
        .tooltip(TooltipSpec::new(label, theme).show_delay(TOOLTIP_OPEN_DELAY))
        .leading(color_swatch_dot(value, theme))
}

/// A color's swatch button and, while open, its picker. A locked color cannot open.
fn settings_color_control(ui: SettingsUi<'_>, cell: ColorCell<'_>, enabled: bool) -> Div {
    let setting = cell.setting;
    let theme = ui.theme;
    let toggle = ui.terminal.clone();
    let current = cell.value.to_string();
    let open_picker = ui
        .color_picker
        .filter(|picker| enabled && picker.setting == setting);
    let mut control = div()
        .relative()
        .flex()
        .debug_selector(move || format!("chart_color_{setting:?}"))
        .child(
            Button::compact_secondary(("chart_color_picker", setting as usize), theme)
                .w(design_rems(CHART_CONTROL_WIDTH))
                .open(open_picker.is_some())
                .aria_label(setting.label())
                .leading(color_swatch_dot(cell.value, theme).size(design_rems(12.0)))
                .when(cell.value.len() == 9, |button| {
                    button.gap_1().px_1().text_size(design_rems(11.0))
                })
                .child(
                    div()
                        .whitespace_nowrap()
                        .child(cell.value.to_ascii_uppercase()),
                )
                .disabled(!enabled)
                .on_press(move |_, window, cx| {
                    toggle.update(cx, |terminal, terminal_cx| {
                        terminal.toggle_chart_color_picker(setting, &current, window, terminal_cx);
                    });
                }),
        );
    if let Some(picker) = open_picker {
        let apply = ui.terminal.clone();
        let apply_menu = ui.menu.clone();
        let dismiss = ui.terminal.clone();
        control = control.child(gpui::deferred(
            ColorPicker::new(
                ("chart_color_popover", setting as usize),
                cell.value,
                &picker.input,
                theme,
            )
            .error(picker.error.as_deref())
            .on_select(move |value, _, cx| {
                apply.update(cx, |terminal, terminal_cx| {
                    terminal.apply_chart_color(&apply_menu, setting, &value, terminal_cx);
                });
            })
            .on_dismiss(move |_, cx| {
                dismiss.update(cx, TerminalApp::close_chart_color_picker);
            }),
        ));
    }
    control
}

fn settings_color_row(
    ui: SettingsUi<'_>,
    label: &'static str,
    cell: ColorCell<'_>,
    enabled: bool,
) -> AnyElement {
    settings_row(
        label,
        None,
        enabled,
        settings_color_control(ui, cell, enabled),
        ui.theme,
    )
}

/// Column captions above paired color rows, aligned with their color columns.
fn settings_pair_captions(
    first: &'static str,
    second: &'static str,
    switch_column: bool,
    theme: &AerisTheme,
) -> AnyElement {
    let caption = |text: &'static str| {
        div()
            .w(design_rems(CHART_CONTROL_WIDTH))
            .flex_none()
            .text_center()
            .text_xs()
            .text_color(gpui_color(theme.colors.text_dim))
            .child(text)
    };
    div()
        .h(design_rems(28.0))
        .flex()
        .items_center()
        .gap_3()
        .child(div().flex_1())
        .child(caption(first))
        .child(caption(second))
        .when(switch_column, |captions| {
            captions.child(
                div()
                    .w(design_rems(SETTINGS_SWITCH_COLUMN_WIDTH))
                    .flex_none(),
            )
        })
        .into_any_element()
}

/// Two related colors side by side (up and down, above and below), with an optional switch that
/// shows or hides the part they paint.
fn settings_color_pair_row(
    ui: SettingsUi<'_>,
    label: &'static str,
    cells: [ColorCell<'_>; 2],
    switch: PairSwitch,
) -> AnyElement {
    let visible = switch.part_visible();
    let column = |cell| {
        div()
            .w(design_rems(CHART_CONTROL_WIDTH))
            .flex_none()
            .flex()
            .justify_center()
            .child(settings_color_control(ui, cell, visible))
    };
    let [first, second] = cells;
    div()
        .min_h(design_rems(SETTINGS_ROW_HEIGHT))
        .py_1()
        .flex()
        .items_center()
        .gap_3()
        .child(settings_label(label, None, true, ui.theme))
        .child(column(first))
        .child(column(second))
        .when(switch.has_column(), |row| {
            row.child(
                div()
                    .w(design_rems(SETTINGS_SWITCH_COLUMN_WIDTH))
                    .flex_none()
                    .flex()
                    .justify_end()
                    .children(match switch {
                        PairSwitch::Toggle(enabled, action) => {
                            Some(settings_switch(ui, label, enabled, action))
                        }
                        PairSwitch::Absent | PairSwitch::Empty => None,
                    }),
            )
        })
        .into_any_element()
}

/// A width choice previews its stroke, a line style its dash pattern; other choices read as
/// their label alone. The dash pattern follows the choice's style code, never its translated
/// label.
fn settings_choice_glyph(action: ChartSettingsAction, theme: &AerisTheme) -> Option<AnyElement> {
    match action {
        ChartSettingsAction::LineWidth(width) | ChartSettingsAction::CrosshairWidth(width) => {
            Some(width_glyph(f64::from(width), theme).into_any_element())
        }
        ChartSettingsAction::LineStyle(style)
        | ChartSettingsAction::GridStyle(style)
        | ChartSettingsAction::CrosshairStyle(style) => {
            Some(choice_glyph(line_style_glyph_name(style), theme))
        }
        _ => None,
    }
}

/// The `choice_glyph` dash pattern of a line-style choice code (0 solid, 1 dotted, 2 dashed).
fn line_style_glyph_name(style: u8) -> &'static str {
    match style {
        1 => "dotted",
        2 => "dashed",
        _ => "solid",
    }
}

/// A single-choice setting as a dropdown: a secondary trigger showing the current choice and,
/// while open, its menu, sized like the color swatch buttons. Presses inside the control belong to it, not to the panel that closes
/// its popovers on any other press.
fn settings_select(ui: SettingsUi<'_>, row: ChoiceRow, choices: Choices<'_>) -> Div {
    let theme = ui.theme;
    let open = row.enabled && ui.open_select == Some(row.id);
    let current = choices.iter().find(|(_, selected, _)| *selected);
    let shown = div()
        .min_w_0()
        .flex()
        .items_center()
        .gap_1()
        .children(current.and_then(|&(_, _, action)| settings_choice_glyph(action, theme)))
        .child(
            div()
                .truncate()
                .text_xs()
                .child(current.map_or("", |(choice, _, _)| *choice)),
        );
    let toggle = ui.terminal.clone();
    let id = row.id;
    let trigger = Button::compact_secondary(id, theme)
        .trigger()
        .full_width()
        .open(open)
        .disabled(!row.enabled)
        .aria_label(row.label)
        .leading(shown)
        .caret(header_icon(HugeIcon::ChevronDown))
        .on_click(move |_, _, cx| {
            toggle.update(cx, |terminal, terminal_cx| {
                terminal.toggle_chart_settings_select(id, terminal_cx);
            });
        });
    let panel = open.then(|| settings_choice_panel(ui, id, choices));
    div()
        .debug_selector(move || format!("chart_select_{id}"))
        .w(design_rems(CHART_CONTROL_WIDTH))
        .flex_none()
        .on_any_mouse_down(|_, _, cx| cx.stop_propagation())
        .child(
            MenuAnchor::new(SharedString::from(format!("{id}_anchor")), trigger)
                .full_width()
                .menu(panel),
        )
}

fn settings_choice_panel(ui: SettingsUi<'_>, id: &'static str, choices: Choices<'_>) -> MenuPanel {
    let theme = ui.theme;
    MenuPanel::new(
        SharedString::from(format!("{id}_menu")),
        MenuPlacement::Anchored {
            side: MenuSide::Below,
            align: MenuAlign::Stretch,
        },
        theme,
    )
    .animate_from(PopupAnimationOrigin::TOP_LEFT)
    .children(choices.iter().copied().enumerate().map(
        |(index, (choice, selected, action))| {
            let choose = ui.terminal.clone();
            let menu = ui.menu.clone();
            MenuRow::compact((id, index), choice, theme)
                .when_some(settings_choice_glyph(action, theme), MenuRow::leading)
                .checked(selected)
                .on_click(move |_, _, cx| {
                    choose.update(cx, |terminal, terminal_cx| {
                        terminal.choose_chart_settings_option(&menu, action, terminal_cx);
                    });
                })
        },
    ))
}

fn settings_select_row(ui: SettingsUi<'_>, row: ChoiceRow, choices: Choices<'_>) -> AnyElement {
    settings_row(
        row.label,
        row.hint,
        row.enabled,
        settings_select(ui, row, choices),
        ui.theme,
    )
}

pub(super) fn chart_css_color(value: &str, fallback: ThemeColor) -> Hsla {
    parse_hex_hsla(value).unwrap_or_else(|| gpui_color(fallback))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chart_settings_panel_is_centered_at_its_preferred_size() {
        let viewport = size(px(1_400.0), px(1_000.0));
        let panel_size = chart_settings_panel_size(viewport);
        assert_eq!(
            panel_size,
            size(
                px(CHART_SETTINGS_PANEL_WIDTH),
                px(CHART_SETTINGS_PANEL_HEIGHT)
            )
        );
        assert_eq!(
            centered_floating_panel_origin(viewport, panel_size),
            point(px(280.0), px(200.0))
        );
    }

    #[test]
    fn dragged_chart_settings_panel_stays_inside_the_window() {
        let viewport = size(px(1_400.0), px(1_000.0));
        let panel_size = chart_settings_panel_size(viewport);
        assert_eq!(
            clamp_floating_panel_origin(point(px(120.0), px(90.0)), viewport, panel_size),
            point(px(120.0), px(90.0)),
            "a drag inside the window is kept exactly"
        );
        assert_eq!(
            clamp_floating_panel_origin(point(px(-500.0), px(-500.0)), viewport, panel_size),
            point(px(OVERLAY_EDGE_MARGIN), px(OVERLAY_EDGE_MARGIN))
        );
        assert_eq!(
            clamp_floating_panel_origin(point(px(5_000.0), px(5_000.0)), viewport, panel_size),
            point(
                viewport.width - panel_size.width - px(OVERLAY_EDGE_MARGIN),
                viewport.height - panel_size.height - px(OVERLAY_EDGE_MARGIN)
            )
        );
    }

    #[test]
    fn chart_settings_panel_grows_on_large_screens() {
        let viewport = size(px(3_840.0), px(2_160.0));
        let factor = chart_settings_scale(viewport).factor();
        assert!(factor > 1.0);
        assert!(
            factor < MenuScale::for_viewport(viewport).factor(),
            "settings grow less than the full-screen pickers"
        );
        let panel_size = chart_settings_panel_size(viewport);
        assert_eq!(
            panel_size,
            size(
                px(CHART_SETTINGS_PANEL_WIDTH * factor),
                px(CHART_SETTINGS_PANEL_HEIGHT * factor)
            )
        );
        let origin = centered_floating_panel_origin(viewport, panel_size);
        assert!(origin.x >= px(OVERLAY_EDGE_MARGIN) && origin.y >= px(OVERLAY_EDGE_MARGIN));
    }

    #[test]
    fn chart_settings_panel_stays_centered_and_inset_in_small_viewports() {
        let viewport = size(px(480.0), px(320.0));
        let panel_size = chart_settings_panel_size(viewport);
        assert_eq!(panel_size, size(px(464.0), px(304.0)));
        assert_eq!(
            centered_floating_panel_origin(viewport, panel_size),
            point(px(OVERLAY_EDGE_MARGIN), px(OVERLAY_EDGE_MARGIN))
        );
    }

    #[test]
    fn candle_settings_show_the_colors_the_chart_paints() {
        let defaults = ChartThemeDefaults {
            background: "#FFFFFF".into(),
            text: "#000000".into(),
            grid: "#CCCCCC".into(),
            crosshair: "#999999".into(),
            bullish: "#00AA00".into(),
            bearish: "#AA0000".into(),
            axis_border: "#CCCCCC".into(),
        };
        let mut appearance = ChartAppearanceSettings {
            up_color: ChartAppearanceColor::Custom("#123456".into()),
            ..ChartAppearanceSettings::default()
        };
        let colors = effective_candle_colors(&appearance, &defaults);
        assert_eq!(colors.up, "#123456");
        assert_eq!(
            (colors.wick_up.as_str(), colors.border_up.as_str()),
            ("#123456", "#123456"),
            "an unpinned wick and border follow the custom body, as Aeris Charts paints them"
        );
        assert_eq!(
            (colors.down.as_str(), colors.wick_down.as_str()),
            ("#AA0000", "#AA0000"),
            "a theme-following body paints the chart theme's bearish color"
        );
        appearance.wick_up_color = ChartAppearanceColor::Custom("#ABCDEF".into());
        assert_eq!(
            effective_candle_colors(&appearance, &defaults).wick_up,
            "#ABCDEF"
        );
    }

    #[test]
    fn chart_color_trigger_preserves_picker_alpha() {
        let rgba = chart_css_color("#335CFF80", AerisTheme::dark().colors.text_secondary).to_rgb();
        assert!((rgba.r - f32::from(0x33_u8) / 255.0).abs() < 0.001);
        assert!((rgba.g - f32::from(0x5C_u8) / 255.0).abs() < 0.001);
        assert!((rgba.b - 1.0).abs() < 0.001);
        assert!((rgba.a - f32::from(0x80_u8) / 255.0).abs() < 0.001);
    }
}
