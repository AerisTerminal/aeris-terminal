//! Header page navigation: the dropdown beside the profile avatar that switches the window
//! between the trading terminal and the market screener.

use super::market_screener::{AppView, MarketScreener};
use super::*;
use aeris_localization::{panels, tr};

const APP_NAVIGATION_MENU_WIDTH: f32 = 200.0;
const APP_NAVIGATION_MENU_GAP: f32 = 4.0;
const APP_NAVIGATION_ICON_SIZE: f32 = 16.0;

/// The page shown under the title bar, the pages besides the terminal, the terminal page's
/// bottom panel, the start page with its layout menu and dialogs, the header's indicator
/// template menu and dialogs, and the order template dialogs.
#[derive(Default)]
pub(super) struct AppPages {
    pub(super) view: AppView,
    pub(super) screener: MarketScreener,
    pub(super) bottom_panel: bottom_panel::BottomPanelState,
    pub(super) layouts: layouts_view::LayoutsUi,
    pub(super) indicator_templates: indicator_templates_view::IndicatorTemplatesUi,
    pub(super) order_templates: order_templates_view::OrderTemplatesUi,
}

pub(super) fn app_navigation_button(
    terminal: &Entity<TerminalApp>,
    current: AppView,
    theme: &AerisTheme,
) -> impl IntoElement {
    let toggle_terminal = terminal.clone();
    chrome_tooltip(
        "app_navigation",
        tr!(panels::APP_NAVIGATION_SWITCH),
        Button::new("app_navigation", theme)
            .variant(ButtonVariant::Ghost)
            .on_secondary_surface()
            .button_size(ButtonSize::Lg)
            .aria_label(tr!(panels::APP_NAVIGATION_PAGE, label = current.label()))
            .icon(header_icon(current.icon()))
            .label(current.label())
            .caret(header_icon(HugeIcon::ChevronDown))
            .on_click(move |event, _, cx| {
                let anchor = event.position();
                toggle_terminal.update(cx, |terminal, terminal_cx| {
                    terminal.toggle_app_navigation_at(anchor, terminal_cx);
                });
            }),
        theme,
    )
}

fn navigation_bounds(
    anchor: gpui::Point<Pixels>,
    viewport: gpui::Size<Pixels>,
    theme: &AerisTheme,
) -> Bounds<Pixels> {
    let panel_size = size(
        px(APP_NAVIGATION_MENU_WIDTH),
        menu_panel_height(
            AppView::ALL.len(),
            0,
            theme,
            MenuScale::BASE,
            px(ROOT_REM_PX),
        ),
    );
    let header_bottom = WORKSPACE_TITLE_BAR_HEIGHT + APP_NAVIGATION_MENU_GAP;
    let margin = px(OVERLAY_EDGE_MARGIN);
    let origin = point(
        anchor
            .x
            .max(margin)
            .min((viewport.width - panel_size.width - margin).max(margin)),
        anchor.y.max(px(header_bottom)) + px(APP_NAVIGATION_MENU_GAP),
    );
    Bounds::new(origin, panel_size)
}

/// The page menu anchored under the navigation button's click point.
pub(super) fn app_navigation_layer(
    terminal: &Entity<TerminalApp>,
    current: AppView,
    anchor: gpui::Point<Pixels>,
    viewport: gpui::Size<Pixels>,
    theme: &AerisTheme,
) -> AnyElement {
    let colors = theme.colors;
    let bounds = navigation_bounds(anchor, viewport, theme);
    let origin = bounds.origin;
    let animation_origin = PopupAnimationOrigin::from_trigger(anchor, bounds);
    let rows = AppView::ALL.into_iter().map(|view| {
        let select_terminal = terminal.clone();
        MenuRow::compact(
            SharedString::from(format!("app_navigation_{}", view.label())),
            view.label(),
            theme,
        )
        .checked(view == current)
        .leading(
            header_icon(view.icon())
                .with_size(px(APP_NAVIGATION_ICON_SIZE))
                .color(gpui_color(colors.text_secondary)),
        )
        .on_click(move |_, window, cx| {
            select_terminal.update(cx, |terminal, terminal_cx| {
                terminal.show_app_view(view, window, terminal_cx);
            });
        })
    });
    let dismiss = terminal.clone();
    let dismiss_right = terminal.clone();
    let panel = MenuPanel::new("app_navigation_menu", MenuPlacement::At(origin), theme)
        .width(px(APP_NAVIGATION_MENU_WIDTH))
        .animate_from(animation_origin)
        .children(rows);
    div()
        .id("app_navigation_scrim")
        .absolute()
        .top_0()
        .left_0()
        .right_0()
        .bottom_0()
        .occlude()
        .on_click(move |_, window, cx| {
            dismiss.update(cx, |terminal, terminal_cx| {
                terminal.close_app_navigation(window, terminal_cx);
            });
            cx.stop_propagation();
        })
        .on_mouse_down(MouseButton::Right, move |_, window, cx| {
            dismiss_right.update(cx, |terminal, terminal_cx| {
                terminal.close_app_navigation(window, terminal_cx);
            });
            cx.stop_propagation();
        })
        .child(panel)
        .into_any_element()
}

impl TerminalApp {
    /// Opens the page menu under the navigation button's click point, or closes it when open.
    pub(super) fn toggle_app_navigation_at(
        &mut self,
        anchor: gpui::Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        self.overlays.toggle_app_navigation(anchor);
        cx.notify();
    }

    pub(super) fn close_app_navigation(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.overlays.close(OverlayKind::AppNavigation) {
            self.release_frameless_title_bar(window, cx);
            cx.notify();
        }
    }

    pub(super) fn app_navigation_open(&self) -> bool {
        self.overlays.is_open(OverlayKind::AppNavigation)
    }

    /// Switches the page under the title bar. Workspaces, charts and their market demand stay
    /// mounted while the screener is shown, so returning to the terminal is immediate.
    pub(super) fn show_app_view(
        &mut self,
        view: AppView,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_app_navigation(window, cx);
        if self.pages.view == view {
            return;
        }
        self.switch_page(view, window, cx);
        if view != AppView::Screener {
            self.window.chrome_focus().focus(window, cx);
        }
    }

    /// Shows `view` without moving focus; showing the page already shown does nothing.
    pub(super) fn switch_page(
        &mut self,
        view: AppView,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.pages.view == view {
            return;
        }
        match view {
            AppView::Screener => {
                self.pages.view = view;
                self.close_chart_context_menu(cx);
                self.close_chart_settings_menu(cx);
                self.close_drawing_tool_menu(cx);
                self.activate_market_screener(window, cx);
                cx.notify();
            }
            AppView::Terminal => self.show_terminal_view(cx),
        }
    }

    /// Leaves the active tab on the page it shows, so selecting the tab again returns there.
    pub(super) fn remember_active_tab_page(&mut self) {
        let page = self.pages.view;
        self.tabs.active_mut().page = page;
    }

    /// Returns to the terminal page without moving focus, for workspace actions that focus
    /// their own target.
    pub(super) fn show_terminal_view(&mut self, cx: &mut Context<Self>) {
        if self.pages.view != AppView::Terminal {
            self.pages.view = AppView::Terminal;
            self.pages.screener.stop_refreshing();
            cx.notify();
        }
    }

    pub(super) fn app_navigation_overlay(
        &self,
        terminal: &Entity<Self>,
        viewport: gpui::Size<Pixels>,
    ) -> Option<AnyElement> {
        let anchor = self.overlays.app_navigation_anchor()?;
        Some(app_navigation_layer(
            terminal,
            self.pages.view,
            anchor,
            viewport,
            &self.theme,
        ))
    }
}
