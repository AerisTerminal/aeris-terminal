//! Accounts panel: a floating sidebar panel with the market-data connections and the trading
//! accounts. It opens centered in the window and moves by its title bar, like the chart
//! settings panel. Connecting a provider, creating a practice account and confirming a deletion
//! all happen inline in the panel; nothing opens a second dialog over it.
//!
//! Presentation only. The market runtime owns saved provider logins and their credentials;
//! `trading_runtime` owns practice accounts. This panel dispatches their commands and shows the
//! last observed state.

use super::settings_layout::{
    control_strip, described_setting_row, settings_group, settings_groups,
};
use super::*;
use aeris_localization::{common, risk_rules, tr, trade_copier, trading};

const HEADER_HEIGHT: f32 = 44.0;
const SIDEBAR_WIDTH: f32 = 184.0;
/// Login and account fields hold system names and user IDs, wider than a setting value.
pub(super) const ACCOUNTS_FIELD_WIDTH: f32 = 240.0;

/// The Accounts panel sections.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum AccountsTab {
    #[default]
    Connections,
    TradingAccounts,
    TradeCopier,
    RiskRules,
}

impl AccountsTab {
    const ALL: [Self; 4] = [
        Self::Connections,
        Self::TradingAccounts,
        Self::TradeCopier,
        Self::RiskRules,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Connections => tr!(trading::CONNECTIONS_TAB),
            Self::TradingAccounts => tr!(trading::TRADING_ACCOUNTS_TAB),
            Self::TradeCopier => tr!(trade_copier::TAB),
            Self::RiskRules => tr!(risk_rules::TAB),
        }
    }

    const fn icon(self) -> HugeIcon {
        match self {
            Self::Connections => HugeIcon::Chart,
            Self::TradingAccounts => HugeIcon::User,
            Self::TradeCopier => HugeIcon::Copy,
            Self::RiskRules => HugeIcon::Lock,
        }
    }
}

/// What the Connections tab shows and drives: the runtime-mirrored connection state and the
/// window-owned login form.
#[derive(Clone, Copy)]
pub(super) struct ConnectionsView<'a> {
    pub(super) terminal: &'a Entity<TerminalApp>,
    pub(super) market: &'a aeris_market_runtime::MarketService,
    pub(super) data: &'a DataConnections,
    pub(super) provider_login: &'a provider_login::ProviderLoginFlow,
}

/// Drag payload for moving the Accounts panel by its title bar.
#[derive(Clone)]
pub(super) struct AccountsPanelMoveDrag;

impl Render for AccountsPanelMoveDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size(px(1.0)).opacity(0.0)
    }
}

impl WorkspaceSurface {
    /// Opens the Accounts panel on `tab`, or switches an open panel to it.
    #[cfg(test)]
    pub(super) fn open_accounts_panel(
        &mut self,
        tab: AccountsTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.chrome.is_overlay_open(ChromeOverlay::Accounts) {
            self.select_accounts_tab(tab, window, cx);
            return;
        }
        self.chrome.set_accounts_tab(tab);
        self.open_chrome_overlay(ChromeOverlay::Accounts, window, cx);
    }

    /// Switches the panel section. An unfinished form belongs to the section it was opened in,
    /// so leaving the section drops it.
    fn select_accounts_tab(
        &mut self,
        tab: AccountsTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.chrome.set_accounts_tab(tab) {
            return;
        }
        self.trading_pnl.account_creator = None;
        self.trading_pnl.account_delete_confirmation = None;
        window.dispatch_action(Box::new(CancelProviderLogin), cx);
        self.sync_accounts_tab_editors(window, cx);
        self.chrome_focus.focus(window, cx);
        cx.notify();
    }

    /// The trade copier and risk rules drafts exist only while their section is shown, so
    /// leaving the section discards unsaved edits like any other unfinished form.
    pub(super) fn sync_accounts_tab_editors(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tab = self.chrome.accounts_tab();
        if tab == AccountsTab::TradeCopier {
            self.open_trade_copier_editor(window, cx);
        } else {
            self.trading_pnl.trade_copier = None;
        }
        if tab == AccountsTab::RiskRules {
            self.open_risk_rules_editor(window, cx);
        } else {
            self.trading_pnl.risk_rules = None;
        }
    }

    /// Follows a title-bar drag; the layer clamps the stored origin inside the window.
    pub(super) fn move_accounts_panel(
        &mut self,
        pointer: gpui::Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        if self.chrome.accounts_placement_mut().follow(pointer) {
            cx.notify();
        }
    }
}

/// The panel's size: matches the chart settings panel so it grows with large screens and shrinks
/// cleanly inside smaller windows.
pub(super) fn accounts_panel_size(viewport: gpui::Size<Pixels>) -> gpui::Size<Pixels> {
    chart_context_menus::chart_settings_panel_size(viewport)
}

/// Where the panel sits: centered until the viewer drags it, and always inside the window.
pub(super) fn accounts_panel_bounds(
    app_state: &WorkspaceSurface,
    viewport: gpui::Size<Pixels>,
) -> Bounds<Pixels> {
    let panel_size = accounts_panel_size(viewport);
    let origin = chart_context_menus::clamp_floating_panel_origin(
        app_state
            .chrome
            .accounts_placement()
            .origin
            .unwrap_or_else(|| {
                chart_context_menus::centered_floating_panel_origin(viewport, panel_size)
            }),
        viewport,
        panel_size,
    );
    Bounds::new(origin, panel_size)
}

pub(super) fn accounts_panel_content(
    app_state: &WorkspaceSurface,
    app: &Entity<WorkspaceSurface>,
    connections: ConnectionsView<'_>,
    working_set: Option<&aeris_trading_runtime::WorkingSet>,
    panel_size: gpui::Size<Pixels>,
    theme: &AerisTheme,
    cx: &App,
) -> impl IntoElement {
    let tab = app_state.chrome.accounts_tab();
    let groups = match tab {
        AccountsTab::Connections => connections_groups(connections, working_set, theme),
        AccountsTab::TradingAccounts => {
            trading_account_groups(app_state, app, connections, working_set, theme)
        }
        AccountsTab::TradeCopier => {
            super::trade_copier_view::trade_copier_groups(app_state, app, working_set, theme, cx)
        }
        AccountsTab::RiskRules => {
            super::risk_rules_view::risk_rules_groups(app_state, app, working_set, theme, cx)
        }
    };
    div()
        .id("accounts_panel")
        .w(panel_size.width)
        .h(panel_size.height)
        .flex()
        .flex_col()
        .child(panel_title_bar(app, theme))
        .child(
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .child(panel_sidebar(app_state, app, tab, working_set, theme))
                .child(
                    div()
                        .id("accounts_panel_content")
                        .flex_1()
                        .min_w_0()
                        .min_h_0()
                        .overflow_y_scroll()
                        .px_6()
                        .py_4()
                        .child(settings_groups(groups, theme)),
                ),
        )
}

/// Title bar of the panel. Dragging it moves the panel anywhere in the window.
fn panel_title_bar(app: &Entity<WorkspaceSurface>, theme: &AerisTheme) -> impl IntoElement {
    let colors = theme.colors;
    let grab = app.clone();
    div()
        .id("accounts_panel_title_bar")
        .relative()
        .h(px(HEADER_HEIGHT))
        .flex_none()
        .flex()
        .items_center()
        .justify_between()
        .pl_4()
        .pr_2()
        .border_b(platform_border_width(theme))
        .border_color(gpui_color(colors.border_primary))
        .cursor(FLOATING_PANEL_MOVE_CURSOR)
        .on_drag(AccountsPanelMoveDrag, move |drag, offset, _, cx| {
            grab.update(cx, |surface, _| {
                surface.chrome.accounts_placement_mut().grab(offset);
            });
            cx.new(|_| drag.clone())
        })
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    header_icon(HugeIcon::User)
                        .with_size(px(16.0))
                        .color(gpui_color(colors.text_secondary)),
                )
                .child(
                    div()
                        .text_sm()
                        .font_weight(platform_font_weight(TypographyRole::Strong))
                        .text_color(gpui_color(colors.text_default))
                        .child(tr!(trading::ACCOUNTS_AND_CONNECTIONS)),
                ),
        )
        .child(chart_context_menus::floating_panel_drag_grip(theme))
        .child(super::chrome_menu::chrome_menu_close_button(app, theme))
}

/// Section tabs, with the account this workspace trades on pinned under them.
fn panel_sidebar(
    app_state: &WorkspaceSurface,
    app: &Entity<WorkspaceSurface>,
    selected: AccountsTab,
    working_set: Option<&aeris_trading_runtime::WorkingSet>,
    theme: &AerisTheme,
) -> impl IntoElement {
    let colors = theme.colors;
    let tabs = TabList::sidebar("accounts_panel_tabs", tr!(trading::ACCOUNTS_SECTIONS))
        .flex_1()
        .min_h_0()
        .children(AccountsTab::ALL.into_iter().map(|tab| {
            let select = app.clone();
            Tab::new(("accounts_panel_tab", tab as usize), theme)
                .sidebar()
                .selected(selected == tab)
                .gap_2()
                .on_click(move |_, window, cx| {
                    select.update(cx, |surface, surface_cx| {
                        surface.select_accounts_tab(tab, window, surface_cx);
                    });
                    cx.stop_propagation();
                })
                .child(header_icon(tab.icon()).with_size(px(16.0)))
                .child(tab.label())
        }));
    let trading = &app_state.trading_pnl;
    let active = trading
        .order_entry
        .selected_account_id
        .as_ref()
        .and_then(|id| {
            working_set?
                .accounts
                .iter()
                .find(|account| &account.id == id)
        });
    div()
        .w(px(SIDEBAR_WIDTH))
        .h_full()
        .flex_none()
        .flex()
        .flex_col()
        .p_2()
        .border_r(platform_border_width(theme))
        .border_color(gpui_color(colors.border_primary))
        .child(tabs)
        .child(
            div()
                .flex_none()
                .flex()
                .flex_col()
                .gap_1()
                .px_2()
                .pt_3()
                .pb_1()
                .border_t(platform_border_width(theme))
                .border_color(gpui_color(colors.border_primary))
                .child(
                    div()
                        .text_xs()
                        .text_color(gpui_color(colors.text_tertiary))
                        .child(tr!(trading::TRADING_ON)),
                )
                .child(
                    div()
                        .text_sm()
                        .truncate()
                        .text_color(gpui_color(if active.is_some() {
                            colors.text_default
                        } else {
                            colors.text_tertiary
                        }))
                        .child(active.map_or_else(
                            || tr!(trading::NO_ACCOUNT_CHOSEN).to_string(),
                            |account| account.display_name.clone(),
                        )),
                ),
        )
}

fn connections_groups(
    connections: ConnectionsView<'_>,
    working_set: Option<&aeris_trading_runtime::WorkingSet>,
    theme: &AerisTheme,
) -> Vec<AnyElement> {
    let mut groups = Vec::new();
    let mut public_providers = Vec::new();
    for (index, provider) in
        connection_provider_ids(aeris_market_providers::published_provider_descriptors())
            .into_iter()
            .enumerate()
    {
        let descriptor = provider.descriptor().expect("published provider");
        match descriptor.connect {
            aeris_market_runtime::ConnectMethod::VaultCredentials { .. } => {
                groups.push(credential_group(
                    connections,
                    working_set,
                    provider,
                    index,
                    theme,
                ));
            }
            aeris_market_runtime::ConnectMethod::Public => {
                public_providers.push(provider);
            }
            aeris_market_runtime::ConnectMethod::Local => {}
        }
    }
    if let Some(group) = public_feeds_group(&public_providers, theme) {
        groups.push(group);
    }
    groups
}

/// Joins public market-data feeds into one summary line so they appear in a single row instead of
/// repeating identical no-API-key cards for each exchange.
fn public_feeds_summary(providers: &[ProviderId]) -> Option<String> {
    let names: Vec<&str> = providers
        .iter()
        .filter_map(|provider| {
            provider
                .descriptor()
                .map(|descriptor| descriptor.display_name)
        })
        .collect();
    (!names.is_empty()).then(|| names.join(" · "))
}

fn public_feeds_group(providers: &[ProviderId], theme: &AerisTheme) -> Option<AnyElement> {
    let summary = public_feeds_summary(providers)?;
    let mut feed_levels: Vec<&'static str> = Vec::new();
    for &provider in providers {
        if let Some(label) = provider_presentation(provider).and_then(|p| p.feed_level.label())
            && !feed_levels.contains(&label)
        {
            feed_levels.push(label);
        }
    }
    let pills = feed_levels
        .into_iter()
        .map(|label| {
            pill(
                label,
                theme.colors.surface_secondary,
                theme.colors.text_secondary,
                Some(theme.colors.border_divider),
                theme,
            )
        })
        .chain(std::iter::once(pill(
            tr!(trading::NO_API_KEY_REQUIRED),
            theme.colors.surface_secondary,
            theme.colors.text_secondary,
            Some(theme.colors.border_divider),
            theme,
        )));
    Some(settings_group(
        tr!(trading::PUBLIC_MARKET_DATA),
        [described_setting_row(
            tr!(trading::CRYPTO_FEEDS),
            [SharedString::from(summary)],
            control_strip(pills),
            theme,
        )],
        theme,
    ))
}

fn connection_provider_ids(
    descriptors: &[aeris_market_runtime::ProviderDescriptor],
) -> Vec<ProviderId> {
    descriptors
        .iter()
        .filter(|descriptor| descriptor.connect != aeris_market_runtime::ConnectMethod::Local)
        .map(|descriptor| ProviderId(descriptor.id))
        .collect()
}

/// Runtime-detected market-data depth badge for a connected credentialed provider.
/// Never hardcodes L3 before the active account's real exchange permissions or feed depth
/// are observed.
fn credential_feed_level_pill(
    connected: bool,
    detected: Option<aeris_market_runtime::ProviderFeedLevel>,
    theme: &AerisTheme,
) -> Option<AnyElement> {
    if !connected {
        return None;
    }
    let label = detected
        .and_then(aeris_market_runtime::ProviderFeedLevel::label)
        .unwrap_or_else(|| tr!(trading::DETECTING_FEED_LEVEL));
    Some(pill(
        label,
        theme.colors.surface_secondary,
        theme.colors.text_secondary,
        Some(theme.colors.border_divider),
        theme,
    ))
}

/// A credential connection. Connect opens the login form in place; the connection row keeps
/// its status while the form is open.
fn credential_group(
    connections: ConnectionsView<'_>,
    working_set: Option<&aeris_trading_runtime::WorkingSet>,
    provider: ProviderId,
    index: usize,
    theme: &AerisTheme,
) -> AnyElement {
    let colors = theme.colors;
    let descriptor = provider.descriptor().expect("published provider");
    let view = connections.data.view(provider).cloned().unwrap_or_default();
    let connected = view.connected();
    let busy = view.busy();
    let form_open = provider_login::provider_login_form_open(connections.provider_login, provider);
    let presentation = provider_presentation(provider);
    let detected_feed_level = connected
        .then(|| connections.market.provider_detected_feed_level(provider.id()))
        .flatten();
    let broker_status = presentation
        .and_then(|presentation| presentation.broker_venue_id)
        .and_then(|_| working_set.map(|set| &set.broker_venue_status));
    // A different login is a disconnect followed by a new connection, so a connected row
    // offers only Disconnect.
    let agreements_action = (!form_open && connected).then(|| {
        let terminal = connections.terminal.clone();
        Button::new(("accounts_provider_agreements", index), theme)
            .variant(ButtonVariant::Secondary)
            .label(tr!(trading::AGREEMENTS_BUTTON))
            .disabled(busy)
            .on_click(move |_, window, cx| {
                terminal.update(cx, |terminal, terminal_cx| {
                    terminal.check_provider_agreements(provider, window, terminal_cx);
                });
            })
            .into_any_element()
    });
    let action = (!form_open).then(|| {
        if connected {
            Button::new(("accounts_provider_disconnect", index), theme)
                .variant(ButtonVariant::Secondary)
                .label(tr!(trading::DISCONNECT))
                .on_click(move |_, window, cx| {
                    window.dispatch_action(Box::new(DisconnectProvider(provider)), cx);
                })
        } else {
            Button::new(("accounts_provider_connect", index), theme)
                .variant(ButtonVariant::Inverse)
                .label(tr!(trading::CONNECT))
                .on_click(move |_, window, cx| {
                    window.dispatch_action(Box::new(ConnectProvider(provider)), cx);
                })
        }
        .loading(busy)
        .disabled(busy)
        .into_any_element()
    });
    let status = if connected {
        pill(
            tr!(trading::CONNECTED),
            colors.positive_subtle,
            colors.text_positive,
            None,
            theme,
        )
    } else {
        pill(
            tr!(trading::NOT_CONNECTED),
            colors.surface_secondary,
            colors.text_secondary,
            Some(colors.border_divider),
            theme,
        )
    };
    let broker_plant_pill = connected.then_some(broker_status).flatten().and_then(|s| match s {
        aeris_trading::venue::BrokerVenueStatus::Offline { .. } => Some(pill(
            tr!(trading::ORDER_PLANT_OFFLINE_BADGE),
            colors.warning_subtle,
            colors.text_warning,
            None,
            theme,
        )),
        _ => None,
    });
    let mut rows = vec![described_setting_row(
        descriptor.display_name,
        [SharedString::from(view.detail())],
        control_strip(
            credential_feed_level_pill(connected, detected_feed_level, theme)
                .into_iter()
                .chain(std::iter::once(status))
                .chain(broker_plant_pill)
                .chain(agreements_action)
                .chain(action),
        ),
        theme,
    )];
    rows.extend(view.message.as_ref().map(|message| {
        div()
            .pb_2()
            .text_xs()
            .text_color(gpui_color(if view.failed {
                colors.danger
            } else {
                colors.text_secondary
            }))
            .child(message.clone())
            .into_any_element()
    }));
    if connected
        && !view.failed
        && let Some(aeris_trading::venue::BrokerVenueStatus::Offline { reason }) = broker_status
    {
        rows.push(
            div()
                .pb_2()
                .text_xs()
                .text_color(gpui_color(colors.text_warning))
                .child(reason.clone())
                .into_any_element(),
        );
    }
    if connected
        && let aeris_market_runtime::ConnectMethod::VaultCredentials { schema } =
            descriptor.connect
        && let Some(notice) = schema.order_routing_notice
    {
        rows.push(
            div()
                .mb_2()
                .px_3()
                .py_2()
                .rounded(px(f32::from(RadiusToken::Df.logical_pixels())))
                .border(platform_border_width(theme))
                .border_color(gpui_color(colors.text_warning))
                .bg(gpui_color(colors.warning_subtle))
                .text_xs()
                .line_height(px(16.0))
                .text_color(gpui_color(colors.text_warning))
                .child(notice)
                .into_any_element(),
        );
    }
    rows.extend(provider_login::provider_login_form(
        connections.terminal,
        connections.provider_login,
        provider,
        &view,
        theme,
    ));
    let attribution = presentation.and_then(|presentation| presentation.attribution);
    let marks = assets::AttributionMark::for_provider_logo_key(descriptor.logo_key);
    if attribution.is_some() || !marks.is_empty() {
        rows.push(
            div()
                .pt_2()
                .flex()
                .items_center()
                .gap_3()
                .children(
                    attribution.map(|attribution| {
                        terminal_chrome::provider_attribution(attribution, theme)
                    }),
                )
                .children(
                    marks
                        .iter()
                        .copied()
                        .map(|mark| terminal_chrome::AttributionMarkImage {
                            mark,
                            mode: theme.mode,
                        }),
                )
                .into_any_element(),
        );
    }
    settings_group(descriptor.display_name, rows, theme)
}

fn trading_account_groups(
    app_state: &WorkspaceSurface,
    app: &Entity<WorkspaceSurface>,
    connections: ConnectionsView<'_>,
    working_set: Option<&aeris_trading_runtime::WorkingSet>,
    theme: &AerisTheme,
) -> Vec<AnyElement> {
    let mut groups = vec![practice_accounts(app_state, app, working_set, theme)];
    groups.extend(broker_accounts(
        app_state,
        app,
        connections,
        working_set,
        theme,
    ));
    groups
}

/// A `radius-large` pill: a neutral badge passes its `border-subtle` edge, a tinted badge
/// pairs a `-subtle` fill with its text color and has none.
pub(super) fn pill(
    label: &'static str,
    background: ThemeColor,
    text: ThemeColor,
    edge: Option<ThemeColor>,
    theme: &AerisTheme,
) -> AnyElement {
    div()
        .flex_none()
        .when_some(edge, |badge, edge| {
            badge
                .border(platform_border_width(theme))
                .border_color(gpui_color(edge))
        })
        .h(px(20.0))
        .px(px(8.0))
        .flex()
        .items_center()
        .rounded(px(f32::from(RadiusToken::Df.logical_pixels())))
        .bg(gpui_color(background))
        .text_xs()
        .text_color(gpui_color(text))
        .child(label)
        .into_any_element()
}

/// Every trading account carries its environment, so simulated, demo and live accounts
/// are never confused where an order is placed.
pub(super) fn environment_badge(
    environment: aeris_trading::AccountEnvironment,
    theme: &AerisTheme,
) -> AnyElement {
    let colors = theme.colors;
    match environment {
        aeris_trading::AccountEnvironment::Simulated => pill(
            tr!(trading::ENV_SIMULATED),
            colors.surface_secondary,
            colors.text_secondary,
            Some(colors.border_divider),
            theme,
        ),
        aeris_trading::AccountEnvironment::Demo => pill(
            tr!(trading::ENV_DEMO),
            colors.indigo_subtle,
            colors.indigo,
            None,
            theme,
        ),
        aeris_trading::AccountEnvironment::Live => pill(
            tr!(trading::ENV_LIVE),
            colors.warning_subtle,
            colors.text_warning,
            None,
            theme,
        ),
    }
}

fn practice_accounts(
    app_state: &WorkspaceSurface,
    app: &Entity<WorkspaceSurface>,
    working_set: Option<&aeris_trading_runtime::WorkingSet>,
    theme: &AerisTheme,
) -> AnyElement {
    let trading = &app_state.trading_pnl;
    let selected = trading.order_entry.selected_account_id.as_ref();
    let practice = working_set
        .map_or(&[][..], |set| set.accounts.as_slice())
        .iter()
        .enumerate()
        .filter(|(_, account)| account.environment == aeris_trading::AccountEnvironment::Simulated)
        .collect::<Vec<_>>();
    let mut rows = Vec::new();
    if practice.is_empty() && trading.account_creator.is_none() {
        rows.push(
            div()
                .py_2()
                .text_sm()
                .text_color(gpui_color(theme.colors.text_secondary))
                .child(tr!(trading::NO_PRACTICE_ACCOUNTS))
                .into_any_element(),
        );
    }
    for (index, account) in practice {
        if trading.account_delete_confirmation.as_ref() == Some(&account.id) {
            rows.push(delete_confirmation(app, account, theme));
            continue;
        }
        let detail = account.starting_equity.map_or_else(
            || tr!(trading::SIMULATED_FUNDS).to_string(),
            |equity| {
                tr!(
                    trading::STARTED_WITH,
                    equity = super::order_ticket::format_money(&account.currency, equity)
                )
            },
        );
        rows.push(account_row(
            app,
            AccountRow {
                index,
                account,
                detail,
                selected: selected == Some(&account.id),
            },
            theme,
        ));
    }
    if let Some(creator) = trading.account_creator.as_ref() {
        rows.extend(practice_account_form(app, creator, theme));
    } else {
        let open = app.clone();
        rows.push(described_setting_row(
            tr!(trading::NEW_PRACTICE_ACCOUNT),
            [SharedString::from(tr!(
                trading::NEW_PRACTICE_ACCOUNT_DESCRIPTION
            ))],
            Button::new("accounts_new_practice_account", theme)
                .variant(ButtonVariant::Inverse)
                .icon(header_icon(HugeIcon::Add))
                .label(tr!(trading::NEW_ACCOUNT))
                .on_click(move |_, window, cx| {
                    open.update(cx, |surface, surface_cx| {
                        open_practice_account_form(surface, window, surface_cx);
                    });
                })
                .into_any_element(),
            theme,
        ));
    }
    settings_group(tr!(trading::PRACTICE_ACCOUNTS), rows, theme)
}

/// Broker accounts registered by the trading owner, demo and live alike.
/// Only accounts reachable on the currently active broker connection are listed
/// for trading so historical accounts from previous logins never appear as active
/// ghost rows; if a credentialed broker login is saved while the order plant is
/// connecting or offline, that real plant status is shown instead.
fn broker_accounts(
    app_state: &WorkspaceSurface,
    app: &Entity<WorkspaceSurface>,
    connections: ConnectionsView<'_>,
    working_set: Option<&aeris_trading_runtime::WorkingSet>,
    theme: &AerisTheme,
) -> Option<AnyElement> {
    let trading = &app_state.trading_pnl;
    let selected = trading.order_entry.selected_account_id.as_ref();
    let mut rows = working_set
        .map_or(&[][..], |set| set.accounts.as_slice())
        .iter()
        .enumerate()
        .filter(|(_, account)| {
            broker_account_visible(account)
                && working_set
                    .is_some_and(|set| set.connected_broker_accounts.contains(&account.id))
        })
        .map(|(index, account)| {
            let metadata = working_set.and_then(|set| set.broker_account_metadata.get(&account.id));
            let detail = broker_account_detail_with_metadata(account, true, metadata);
            account_row(
                app,
                AccountRow {
                    index,
                    account,
                    detail,
                    selected: selected == Some(&account.id),
                },
                theme,
            )
        })
        .collect::<Vec<_>>();
    if rows.is_empty()
        && let Some(set) = working_set
    {
        let has_saved_broker_login =
            aeris_market_providers::published_provider_descriptors()
                .iter()
                .any(|descriptor| {
                    provider_presentation(ProviderId(descriptor.id))
                        .is_some_and(|presentation| presentation.broker_venue_id.is_some())
                        && connections
                            .data
                            .view(ProviderId(descriptor.id))
                            .is_some_and(provider_login::ProviderLoginView::connected)
                });
        if has_saved_broker_login {
            match &set.broker_venue_status {
                aeris_trading::venue::BrokerVenueStatus::Offline { reason } => {
                    rows.push(described_setting_row(
                        tr!(trading::ORDER_PLANT_OFFLINE),
                        [SharedString::from(reason.clone())],
                        pill(
                            tr!(trading::ORDER_PLANT_OFFLINE_BADGE),
                            theme.colors.warning_subtle,
                            theme.colors.text_warning,
                            None,
                            theme,
                        ),
                        theme,
                    ));
                }
                aeris_trading::venue::BrokerVenueStatus::Connecting => {
                    rows.push(described_setting_row(
                        tr!(trading::ORDER_PLANT_CONNECTING),
                        [SharedString::from("")],
                        pill(
                            tr!(trading::CONNECTING_STATUS),
                            theme.colors.surface_secondary,
                            theme.colors.text_secondary,
                            Some(theme.colors.border_divider),
                            theme,
                        ),
                        theme,
                    ));
                }
                _ => {}
            }
        }
    }
    (!rows.is_empty()).then(|| settings_group(tr!(trading::BROKER_ACCOUNTS), rows, theme))
}

fn broker_account_visible(account: &aeris_trading::TradingAccount) -> bool {
    account.environment != aeris_trading::AccountEnvironment::Simulated
        && account.venue_id == aeris_trading::venue::BROKER_VENUE_ID
}

fn broker_account_detail(account: &aeris_trading::TradingAccount, connected: bool) -> String {
    let live = account.environment == aeris_trading::AccountEnvironment::Live;
    match (live, connected) {
        (true, true) => tr!(trading::BROKER_LIVE_CONNECTED, currency = account.currency),
        (true, false) => tr!(trading::BROKER_LIVE_DISCONNECTED).to_string(),
        (false, true) => tr!(trading::BROKER_DEMO_CONNECTED, currency = account.currency),
        (false, false) => tr!(trading::BROKER_DEMO_DISCONNECTED).to_string(),
    }
}

fn broker_account_detail_with_metadata(
    account: &aeris_trading::TradingAccount,
    connected: bool,
    metadata: Option<&aeris_trading::venue::BrokerAccountMetadata>,
) -> String {
    let Some(metadata) = metadata else {
        return broker_account_detail(account, connected);
    };
    let mut parts: Vec<String> = Vec::new();
    if let Some(name) = metadata
        .account_name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty() && !name.eq_ignore_ascii_case(&account.display_name))
    {
        parts.push(name.to_string());
    }
    if let Some(system) = metadata
        .system_name
        .as_deref()
        .map(str::trim)
        .filter(|system| !system.is_empty())
    {
        parts.push(system.to_string());
    } else if let Some(fcm) = metadata
        .fcm_id
        .as_deref()
        .map(str::trim)
        .filter(|fcm| !fcm.is_empty())
    {
        parts.push(fcm.to_string());
    }
    if connected {
        parts.push(tr!(trading::ORDER_PLANT_CONNECTED).to_string());
        parts.push(account.currency.clone());
    } else {
        parts.push(tr!(trading::ORDER_PLANT_OFFLINE).to_string());
    }
    if parts.is_empty() {
        broker_account_detail(account, connected)
    } else {
        parts.join(" · ")
    }
}

struct AccountRow<'a> {
    index: usize,
    account: &'a aeris_trading::TradingAccount,
    detail: String,
    selected: bool,
}

/// One account: its name and detail on the left; its environment, the Use control and, for
/// a practice account, Delete on the right.
fn account_row(
    app: &Entity<WorkspaceSurface>,
    row: AccountRow<'_>,
    theme: &AerisTheme,
) -> AnyElement {
    let AccountRow {
        index,
        account,
        detail,
        selected,
    } = row;
    let simulated = account.environment == aeris_trading::AccountEnvironment::Simulated;
    let select = app.clone();
    let account_id = account.id.clone();
    let use_button = Button::new(("accounts_trading_use", index), theme)
        .variant(ButtonVariant::Secondary)
        .selected(selected)
        .icon(header_icon(if selected {
            HugeIcon::CheckIcon
        } else {
            HugeIcon::User
        }))
        .label(if selected {
            tr!(trading::TRADING_USE_SELECTED)
        } else {
            tr!(trading::TRADING_USE)
        })
        .aria_label(tr!(
            trading::TRADE_ON_ACCOUNT,
            account = account.display_name
        ))
        .on_click(move |_, _, cx| {
            select.update(cx, |surface, surface_cx| {
                surface.select_trading_account(account_id.clone(), surface_cx);
            });
        })
        .into_any_element();
    // Only practice accounts can be deleted; broker accounts belong to the broker.
    let delete = simulated.then(|| delete_account_button(app, index, account, theme));
    described_setting_row(
        account.display_name.clone(),
        [SharedString::from(detail)],
        control_strip(
            [environment_badge(account.environment, theme), use_button]
                .into_iter()
                .chain(delete),
        ),
        theme,
    )
}

fn delete_account_button(
    app: &Entity<WorkspaceSurface>,
    index: usize,
    account: &aeris_trading::TradingAccount,
    theme: &AerisTheme,
) -> AnyElement {
    let delete = app.clone();
    let account_id = account.id.clone();
    Button::new(("accounts_practice_delete", index), theme)
        .variant(ButtonVariant::Ghost)
        .icon(header_icon(HugeIcon::Trash))
        .aria_label(tr!(trading::DELETE_ACCOUNT, account = account.display_name))
        .danger_on_hover()
        .on_click(move |_, _, cx| {
            delete.update(cx, |surface, surface_cx| {
                surface.trading_pnl.account_creator = None;
                surface.trading_pnl.account_delete_confirmation = Some(account_id.clone());
                surface_cx.notify();
            });
            cx.stop_propagation();
        })
        .into_any_element()
}

/// The account row turned into its delete confirmation, in place.
fn delete_confirmation(
    app: &Entity<WorkspaceSurface>,
    account: &aeris_trading::TradingAccount,
    theme: &AerisTheme,
) -> AnyElement {
    let cancel = app.clone();
    let confirm = app.clone();
    let account_key = account.id.as_str().to_string();
    described_setting_row(
        tr!(
            trading::DELETE_ACCOUNT_CONFIRM,
            account = account.display_name
        ),
        [SharedString::from(tr!(trading::DELETE_ACCOUNT_WARNING))],
        control_strip([
            Button::new("accounts_delete_cancel", theme)
                .variant(ButtonVariant::Secondary)
                .label(tr!(common::CANCEL))
                .on_click(move |_, _, cx| {
                    cancel.update(cx, |surface, surface_cx| {
                        surface.trading_pnl.account_delete_confirmation = None;
                        surface_cx.notify();
                    });
                })
                .into_any_element(),
            Button::new("accounts_delete_confirm", theme)
                .variant(ButtonVariant::Danger)
                .label(tr!(trading::DELETE_BUTTON))
                .on_click(move |_, _, cx| {
                    let service = confirm.read(cx).lifecycle.trading().clone();
                    let feedback = confirm.read(cx).lifecycle.trading_feedback().clone();
                    confirm.update(cx, |surface, surface_cx| {
                        surface.trading_pnl.account_delete_confirmation = None;
                        surface_cx.notify();
                    });
                    aeris_desktop::trading::delete_practice_account(
                        &service,
                        &feedback,
                        account_key.clone(),
                        cx,
                    );
                })
                .into_any_element(),
        ]),
        theme,
    )
}

fn open_practice_account_form(
    surface: &mut WorkspaceSurface,
    window: &mut Window,
    cx: &mut Context<WorkspaceSurface>,
) {
    if surface.trading_pnl.account_creator.is_some() {
        return;
    }
    surface.trading_pnl.account_delete_confirmation = None;
    let name = cx
        .new(|input_cx| InputState::new(window, input_cx).placeholder(tr!(trading::ACCOUNT_NAME)));
    let equity = cx.new(|input_cx| {
        InputState::new(window, input_cx).placeholder(tr!(trading::STARTING_EQUITY_PLACEHOLDER))
    });
    name.update(cx, |input, input_cx| {
        input.focus(window, input_cx);
    });
    equity.update(cx, |input, input_cx| {
        input.set_value("50000", window, input_cx);
    });
    surface.trading_pnl.account_creator = Some(PracticeAccountFormState { name, equity });
    cx.notify();
}

/// A text field in an Accounts row's control slot.
pub(super) fn accounts_field(input: &Entity<InputState>, theme: &AerisTheme) -> AnyElement {
    div()
        .w(px(ACCOUNTS_FIELD_WIDTH))
        .h(px(32.0))
        .flex()
        .child(Input::new(input).platform(theme).flex_1())
        .into_any_element()
}

fn practice_account_form(
    app: &Entity<WorkspaceSurface>,
    creator: &PracticeAccountFormState,
    theme: &AerisTheme,
) -> [AnyElement; 3] {
    let cancel = app.clone();
    let create = app.clone();
    let name = creator.name.clone();
    let equity = creator.equity.clone();
    [
        described_setting_row(
            tr!(trading::ACCOUNT_NAME),
            [SharedString::from(tr!(trading::ACCOUNT_NAME_DESCRIPTION))],
            accounts_field(&creator.name, theme),
            theme,
        ),
        described_setting_row(
            tr!(trading::STARTING_BALANCE),
            [SharedString::from(tr!(trading::SIMULATED_US_DOLLARS))],
            accounts_field(&creator.equity, theme),
            theme,
        ),
        div()
            .pt_1()
            .pb_2()
            .flex()
            .justify_end()
            .gap_2()
            .child(
                Button::new("accounts_create_cancel", theme)
                    .variant(ButtonVariant::Secondary)
                    .label(tr!(common::CANCEL))
                    .on_click(move |_, _, cx| {
                        cancel.update(cx, |surface, surface_cx| {
                            surface.trading_pnl.account_creator = None;
                            surface_cx.notify();
                        });
                    }),
            )
            .child(
                Button::new("accounts_create_confirm", theme)
                    .variant(ButtonVariant::Accent)
                    .label(tr!(trading::CREATE_ACCOUNT))
                    .on_click(move |_, _, cx| {
                        let name = name.read(cx).value().to_string();
                        let equity = equity.read(cx).value().to_string();
                        let service = create.read(cx).lifecycle.trading().clone();
                        let feedback = create.read(cx).lifecycle.trading_feedback().clone();
                        create.update(cx, |surface, surface_cx| {
                            surface.trading_pnl.account_creator = None;
                            surface_cx.notify();
                        });
                        aeris_desktop::trading::create_practice_account(
                            &service, &feedback, name, &equity, cx,
                        );
                    }),
            )
            .into_any_element(),
    ]
}

#[cfg(test)]
mod provider_descriptor_tests {
    use super::*;

    #[test]
    fn connection_list_includes_each_published_provider_in_order() {
        let published = aeris_market_providers::published_provider_descriptors();
        assert_eq!(
            connection_provider_ids(published)
                .iter()
                .map(|provider| provider.id())
                .collect::<Vec<_>>(),
            published
                .iter()
                .filter(
                    |descriptor| descriptor.connect != aeris_market_runtime::ConnectMethod::Local
                )
                .map(|descriptor| descriptor.id)
                .collect::<Vec<_>>()
        );
        assert!(
            published
                .iter()
                .any(|descriptor| descriptor.connect == aeris_market_runtime::ConnectMethod::Local)
        );
        let mut descriptors = published.to_vec();
        let mut fixture = descriptors[0].clone();
        fixture.id = "fixture-third";
        fixture.symbol_browser = false;
        fixture.connect = aeris_market_runtime::ConnectMethod::Public;
        descriptors.push(fixture);
        let providers = connection_provider_ids(&descriptors);
        assert_eq!(
            providers.len(),
            descriptors.len() - 1,
            "the local replay source has no connection row"
        );
        assert_eq!(
            providers.last().map(|provider| provider.id()),
            Some("fixture-third")
        );
    }

    #[test]
    fn public_feeds_summary_joins_all_public_providers_into_one_row() {
        let published = aeris_market_providers::published_provider_descriptors();
        let public_providers: Vec<ProviderId> = published
            .iter()
            .filter(|descriptor| descriptor.connect == aeris_market_runtime::ConnectMethod::Public)
            .map(|descriptor| ProviderId(descriptor.id))
            .collect();
        let expected = published
            .iter()
            .filter(|descriptor| descriptor.connect == aeris_market_runtime::ConnectMethod::Public)
            .map(|descriptor| descriptor.display_name)
            .collect::<Vec<_>>()
            .join(" · ");
        assert_eq!(public_feeds_summary(&public_providers), Some(expected));
        assert_eq!(public_feeds_summary(&[]), None);
    }

    #[test]
    fn accounts_panel_preserves_broker_visibility_and_connection_labels() {
        let mut account = aeris_trading::TradingAccount {
            id: aeris_trading::TradingAccountId::try_new("fixture-broker").expect("account"),
            display_name: "Fixture broker".to_string(),
            environment: aeris_trading::AccountEnvironment::Demo,
            venue_id: aeris_trading::venue::BROKER_VENUE_ID.to_string(),
            broker_ref: None,
            currency: "USD".to_string(),
            currency_scale: 2,
            starting_equity: None,
        };
        assert!(broker_account_visible(&account));
        assert_eq!(
            broker_account_detail(&account, false),
            "Broker demo server · not connected"
        );
        assert_eq!(
            broker_account_detail(&account, true),
            "Broker demo server · USD"
        );
        account.environment = aeris_trading::AccountEnvironment::Live;
        assert!(broker_account_visible(&account));
        assert_eq!(
            broker_account_detail(&account, false),
            "Live account · not connected"
        );
        assert_eq!(broker_account_detail(&account, true), "Live account · USD");
        account.venue_id = "retired-venue".to_string();
        assert!(!broker_account_visible(&account));
        account.environment = aeris_trading::AccountEnvironment::Simulated;
        account.venue_id = aeris_trading::venue::BROKER_VENUE_ID.to_string();
        assert!(!broker_account_visible(&account));
    }
}
