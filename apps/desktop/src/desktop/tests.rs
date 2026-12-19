#![cfg(test)]

use super::{
    CHART_CONTEXT_MENU_ROW_HEIGHT, CHART_CONTEXT_MENU_WIDTH, CHROME_MENU_LIST_HEIGHT,
    CHROME_MENU_MAX_HEIGHT, CHROME_MENU_SEARCH_HEIGHT, CHROME_MENU_WIDTH, CaptionPlatform,
    CaptionPointerOwner, ChartFailure, ChartNoticePlacement, ChartNoticeTone, ChartState,
    ChromeOverlayPhase, ConsumerResourceClass, HeaderControls, InputEvent, InstrumentMenuAction,
    InstrumentMenuEntry, InstrumentMenuSelection, MarketSummaryEntry, OVERLAY_EDGE_MARGIN,
    PRICE_AXIS_MENU_GAP, PriceAxisMenuFlyout, PriceAxisMenuRow, ProviderCatalogCommand,
    ProviderCatalogEvent, ProviderConnectionPresentation, ProviderId, SidePanel,
    SidePanelVisibility, SymbolBrowser, SymbolInputAction, SymbolSearchFailure, SymbolSearchScope,
    SymbolSelectionTarget, SymbolSubmitDecision, TIMEFRAME_FLYOUT_GAP, TIMEFRAME_FLYOUT_WIDTH,
    TIMEFRAME_MENU_WIDTH, TimeframeMenuGroup, WatchlistDragState, WindowCommand,
    WindowMoveGestureEvent, WindowMoveGestureTransition, WorkspaceMaximizeTransition,
    bind_desktop_keys, bounded_status_detail, caption_keyboard_activates, caption_pointer_owner,
    catalog_rejection_message, chart_position_id, chart_price_fixed_point,
    chart_quantity_fixed_point, chart_status_detail, chart_surface_notice,
    chart_time_seconds_from_unix_nanos, chrome_menu_extent, chrome_overlay_progress,
    chrome_typeahead_char_from, claim_once, clamp_anchored_menu_left,
    clamp_chart_context_menu_origin, clamp_price_axis_menu_origin, clamped_side_panel_width,
    connection_presentation, connectivity_chart_state, current_instrument_menu_index,
    desktop_key_bindings, durable_workspace_viewport, first_selectable_instrument_index,
    fullscreen_escape_command, gpui_color, instrument_row_highlighted, instrument_selector_label,
    instrument_target_after_close, overlay_height, price_axis_flyout_rows, price_axis_root_rows,
    project_provider_catalog_event, publication_chart_state, reconciled_bridge_state,
    stabilized_connection_state, symbol_input_action, symbol_submit_decision,
    timeframe_flyout_height, timeframe_flyout_offset, timeframe_flyout_row_is_active,
    timeframe_group_intervals, timeframe_interval_group, timeframe_menu_groups,
    timeframe_menu_row_label, timeframe_overlay_extent, timeframe_overlay_left,
    watchlist_arrow_step, watchlist_drag_destination, watchlist_drag_translation, watchlist_step,
    window_move_gesture_transition, workspace_maximize_transition, workspace_split_ratio,
};
#[cfg(feature = "diagnostics")]
use super::{FOREGROUND_INTERACTION_SAMPLE_CAPACITY, ForegroundInteractionDiagnostics};
use aeris_chart_integration::{ChartSplitDirection, PriceAxisMenuState};
use aeris_contracts::{
    InstallProviderInstrument, WorkspaceLayoutState, WorkspacePaneState, WorkspaceSplitAxis,
    WorkspaceState,
};
use aeris_market_runtime::{
    ProviderCatalogRejectionReason, ProviderInstrumentKind, ProviderInstrumentSummary,
};

pub(super) fn test_trading_service() -> aeris_trading_runtime::TradingService {
    aeris_trading_runtime::TradingService::start(aeris_trading_runtime::TradingServiceConfig {
        database_path: std::path::PathBuf::from(":memory:"),
        retention: aeris_trading_runtime::TradingRetention::default(),
        clock: std::sync::Arc::new(aeris_trading_runtime::clock::SystemClock::default()),
        execution: aeris_trading_runtime::ExecutionPolicy::default(),
    })
    .expect("test trading service starts")
}
use aeris_design_system::ThemeColor;
use aeris_desktop::command_registry::ShortcutOverrides;
use aeris_market_data::{ChartInterval, MarketBar};
use aeris_observability::FeedConnectionState;
use gpui::{Bounds, point, px, size};

// The GPUI test macro calls App::quit, which is a no-op on the test platform.
// TestAppContext::quit releases visual contexts and shuts down the windows
// holding each fixture's market and trading services.
pub(super) struct WindowCleanup(pub(super) gpui::TestAppContext);

impl Drop for WindowCleanup {
    fn drop(&mut self) {
        self.0.quit();
    }
}

#[gpui::test]
fn every_desktop_window_opens_maximized_and_restores_to_its_default_size(
    cx: &mut gpui::TestAppContext,
) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    cx.update(|cx| {
        let options = super::desktop_window_options(cx);
        let Some(gpui::WindowBounds::Maximized(restore)) = options.window_bounds else {
            panic!("the workspace window must open maximized");
        };
        assert_eq!(restore.size, size(px(1280.0), px(820.0)));
    });
}

#[test]
fn chart_position_identity_is_shared_by_projection_and_intent_validation() {
    let account = aeris_trading::TradingAccountId::try_new("aeris-sim-1").expect("account");
    assert_eq!(
        chart_position_id(&account, "instrument:test:ES")
            .expect("chart position id")
            .as_str(),
        "position:aeris-sim-1:instrument:test:ES"
    );
}

#[test]
fn chart_prices_convert_at_eight_places_despite_float_representation() {
    // 1224.37 has no exact f64; scaled to eight places it lands a few ulps off a whole unit,
    // which a fixed 1e-6 tolerance rejected and so blocked TP/SL drags on the chart.
    for (price, units) in [
        (1224.37, 122_437_000_000),
        (43.123_4, 4_312_340_000),
        (98_765.43, 9_876_543_000_000),
    ] {
        assert_eq!(
            chart_price_fixed_point(price, 8).map(aeris_trading::FixedPoint::units),
            Some(units),
            "{price}"
        );
    }
    assert_eq!(
        chart_price_fixed_point(1224.37, 2).map(aeris_trading::FixedPoint::units),
        Some(122_437)
    );
    assert_eq!(chart_price_fixed_point(1224.375, 2), None);
    assert_eq!(chart_price_fixed_point(f64::NAN, 8), None);
    assert_eq!(chart_quantity_fixed_point(0.0, 8), None);
}

#[test]
fn selected_account_lock_is_derived_from_the_runtime_meter() {
    let account = aeris_trading::TradingAccountId::try_new("aeris-sim-2").expect("account");
    let locks = [aeris_trading_runtime::RiskLock {
        account_id: account,
        kind: aeris_trading_runtime::RiskLockKind::Manual,
        reason: "manual test lock".to_string(),
        locked_at_unix_nanos: 1,
        profile_id: None,
        profile_version: None,
    }];
    let selected = locks[0].account_id.clone();

    assert_eq!(
        super::selected_account_lock_reason(super::PaneLockView {
            selected_account: Some(&selected),
            locks: &locks,
        }),
        Some("manual test lock")
    );
    let other = aeris_trading::TradingAccountId::try_new("aeris-sim-1").expect("other account");
    assert_eq!(
        super::selected_account_lock_reason(super::PaneLockView {
            selected_account: Some(&other),
            locks: &locks,
        }),
        None
    );
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CatalogCommandOrderBookain {
    Search,
    Selection,
}

const fn catalog_rejection_order_bookain(
    command: ProviderCatalogCommand,
) -> CatalogCommandOrderBookain {
    match command {
        ProviderCatalogCommand::Search => CatalogCommandOrderBookain::Search,
        ProviderCatalogCommand::Selection => CatalogCommandOrderBookain::Selection,
    }
}

#[test]
fn instrument_menu_reuses_only_matching_pending_or_listed_queries() {
    let provider = ProviderId("rithmic");
    let mut browser = SymbolBrowser::new(SymbolSearchScope::Provider(provider.id()));
    let startup = browser
        .begin_search("")
        .expect("listing validates")
        .remove(0);
    assert_eq!(browser.reopen("").expect("same listing"), []);

    let result = ProviderInstrumentSummary {
        kind: ProviderInstrumentKind::Instrument,
        symbol: "BTC-USD".to_string(),
        display_symbol: "BTC-USD".to_string(),
        exchange: "rithmic".to_string(),
        name: Some("BTC/USD".to_string()),
        product_code: Some("BTC-USD".to_string()),
        instrument_type: Some("spot".to_string()),
        expiration_date: None,
        asset_class: None,
    };
    assert!(browser.apply_results(provider, startup.request_id, vec![result]));
    assert_eq!(browser.reopen("").expect("same listing"), []);

    let selection = browser
        .select(InstrumentMenuSelection::SearchResult { provider, index: 0 })
        .expect("catalog result is selectable");

    assert!(browser.confirm_selection(selection.generation));
    assert!(browser.consume_completed_search(provider, selection.search_generation));

    let refreshed = browser
        .reopen("")
        .expect("runtime provider catalog permits a fresh empty listing query")
        .remove(0);
    assert_eq!(refreshed.query, "");
    assert!(browser.search_pending());
    assert!(browser.reject_search(provider, refreshed.request_id, SymbolSearchFailure::Failed));

    browser.begin_search("ETH").expect("typed query validates");
    let reopened = browser.reopen("").expect("clear stale query");
    assert_eq!(reopened.len(), 1);
    assert_eq!(reopened[0].query, "");
}

#[test]
fn chrome_overlay_motion_opens_and_closes_in_opposite_directions() {
    let assert_progress = |actual: f32, expected: f32| {
        assert!((actual - expected).abs() < f32::EPSILON);
    };
    assert_progress(
        chrome_overlay_progress(ChromeOverlayPhase::Opening, 0.0),
        0.0,
    );
    assert_progress(
        chrome_overlay_progress(ChromeOverlayPhase::Opening, 1.0),
        1.0,
    );
    assert_progress(
        chrome_overlay_progress(ChromeOverlayPhase::Closing, 0.0),
        1.0,
    );
    assert_progress(
        chrome_overlay_progress(ChromeOverlayPhase::Closing, 1.0),
        0.0,
    );
    assert_progress(
        chrome_overlay_progress(ChromeOverlayPhase::Opening, -1.0),
        0.0,
    );
    assert_progress(
        chrome_overlay_progress(ChromeOverlayPhase::Closing, 2.0),
        0.0,
    );
}

#[test]
fn timeframe_overlay_uses_the_trigger_left_edge() {
    let trigger = Bounds::new(point(px(214.0), px(52.0)), size(px(64.0), px(32.0)));
    assert_eq!(timeframe_overlay_left(Some(trigger)), px(214.0));
    assert_eq!(timeframe_overlay_left(None), px(0.0));
}

#[test]
fn timeframe_menu_groups_every_catalog_interval() {
    use TimeframeMenuGroup::{Days, Hours, Minutes, Months, Seconds, Ticks, Weeks};
    let groups: Vec<TimeframeMenuGroup> = ChartInterval::ALL
        .into_iter()
        .map(timeframe_interval_group)
        .collect();
    let expected: Vec<_> = [
        (Ticks, 1),
        (Seconds, 6),
        (Minutes, 8),
        (Hours, 7),
        (Days, 4),
        (Weeks, 2),
        (Months, 4),
    ]
    .into_iter()
    .flat_map(|(group, count)| std::iter::repeat_n(group, count))
    .collect();
    assert_eq!(groups, expected);
    let rithmic_groups: Vec<TimeframeMenuGroup> = super::provider_intervals(ProviderId("rithmic"))
        .iter()
        .copied()
        .map(timeframe_interval_group)
        .collect();
    assert_eq!(rithmic_groups, &expected[1..]);
}

#[test]
fn seconds_timeframes_are_offered_only_by_second_bar_providers() {
    assert!(
        timeframe_menu_groups(super::provider_intervals(ProviderId("rithmic")))
            .contains(&TimeframeMenuGroup::Seconds)
    );
    assert!(
        !timeframe_menu_groups(super::provider_intervals(ProviderId("hyperliquid")))
            .contains(&TimeframeMenuGroup::Seconds)
    );
    assert_eq!(
        timeframe_group_intervals(TimeframeMenuGroup::Seconds, &ChartInterval::ALL),
        [
            ChartInterval::Second1,
            ChartInterval::Second5,
            ChartInterval::Second10,
            ChartInterval::Second15,
            ChartInterval::Second30,
            ChartInterval::Second45,
        ]
    );
    assert_eq!(timeframe_menu_row_label(ChartInterval::Second1), "1 Second");
    assert_eq!(
        timeframe_menu_row_label(ChartInterval::Second30),
        "30 Seconds"
    );
    assert_eq!(TimeframeMenuGroup::Seconds.label(), "Seconds");
}

#[test]
fn timeframe_menu_uses_dual_group_and_interval_containers() {
    assert_eq!(
        timeframe_menu_groups(&ChartInterval::ALL),
        [
            TimeframeMenuGroup::Ticks,
            TimeframeMenuGroup::Seconds,
            TimeframeMenuGroup::Minutes,
            TimeframeMenuGroup::Hours,
            TimeframeMenuGroup::Days,
            TimeframeMenuGroup::Weeks,
            TimeframeMenuGroup::Months,
        ]
    );
    assert_eq!(
        timeframe_menu_groups(super::provider_intervals(ProviderId("rithmic"))),
        [
            TimeframeMenuGroup::Seconds,
            TimeframeMenuGroup::Minutes,
            TimeframeMenuGroup::Hours,
            TimeframeMenuGroup::Days,
            TimeframeMenuGroup::Weeks,
            TimeframeMenuGroup::Months,
        ]
    );
    assert_eq!(
        timeframe_group_intervals(TimeframeMenuGroup::Minutes, &ChartInterval::ALL),
        [
            ChartInterval::Minute1,
            ChartInterval::Minute2,
            ChartInterval::Minute3,
            ChartInterval::Minute5,
            ChartInterval::Minute10,
            ChartInterval::Minute15,
            ChartInterval::Minute30,
            ChartInterval::Minute45,
        ]
    );
    assert_eq!(timeframe_menu_row_label(ChartInterval::Minute1), "1 Minute");
    assert_eq!(timeframe_menu_row_label(ChartInterval::Hour4), "4 Hours");
    assert_eq!(timeframe_menu_row_label(ChartInterval::Day1), "1 Day");
    assert_eq!(TimeframeMenuGroup::Minutes.label(), "Minutes");
    assert!(
        timeframe_menu_groups(super::provider_intervals(ProviderId("rithmic")))
            .into_iter()
            .all(|group| {
                !timeframe_group_intervals(group, super::provider_intervals(ProviderId("rithmic")))
                    .is_empty()
            }),
        "a hovered group owns its submenu; the root list does not keep a flyout open"
    );
    verify_timeframe_flyout();
}

fn verify_timeframe_flyout() {
    assert!((timeframe_flyout_offset(1) - CHART_CONTEXT_MENU_ROW_HEIGHT).abs() < f32::EPSILON);
    assert!(
        (timeframe_flyout_height(1) - overlay_height(1.0)).abs() < f32::EPSILON,
        "submenu height is its rows inside the shared menu panel chrome"
    );
    assert!(
        (timeframe_overlay_extent(5, None).0 - TIMEFRAME_MENU_WIDTH).abs() < f32::EPSILON,
        "closed menu must not reserve a dead gap beside the root list"
    );
    let hours = timeframe_overlay_extent(5, Some((1, 5)));
    assert!(
        (hours.0 - (TIMEFRAME_MENU_WIDTH + TIMEFRAME_FLYOUT_GAP + TIMEFRAME_FLYOUT_WIDTH)).abs()
            < f32::EPSILON
    );
    assert!(hours.1 >= timeframe_flyout_offset(1) + timeframe_flyout_height(5));
    assert!(
        !timeframe_flyout_row_is_active(ChartInterval::Hour1, ChartInterval::Minute1, None, 0),
        "hovering a group must not mark its first row selected"
    );
    assert!(timeframe_flyout_row_is_active(
        ChartInterval::Minute1,
        ChartInterval::Minute1,
        None,
        0
    ));
    assert!(timeframe_flyout_row_is_active(
        ChartInterval::Hour1,
        ChartInterval::Minute1,
        Some(0),
        0
    ));
}

#[test]
fn chrome_typeahead_opens_digits_as_intervals_and_letters_as_symbols() {
    assert_eq!(chrome_typeahead_char_from("1", Some("1"), false), Some('1'));
    assert_eq!(chrome_typeahead_char_from("m", Some("m"), false), Some('m'));
    assert_eq!(chrome_typeahead_char_from("m", Some("M"), true), Some('M'));
    assert_eq!(chrome_typeahead_char_from("m", None, true), Some('M'));
    assert_eq!(chrome_typeahead_char_from("a", Some("a"), false), Some('a'));
    assert_eq!(chrome_typeahead_char_from("enter", None, false), None);
    assert_eq!(
        super::provider_intervals(ProviderId("rithmic"))
            .iter()
            .copied()
            .filter(|interval| interval.matches_typeahead("1m"))
            .collect::<Vec<_>>(),
        [ChartInterval::Minute1]
    );
    assert_eq!(
        super::provider_intervals(ProviderId("rithmic"))
            .iter()
            .copied()
            .filter(|interval| interval.matches_typeahead("1M"))
            .collect::<Vec<_>>(),
        [ChartInterval::Month1]
    );
    assert!(ChartInterval::Minute1.matches_typeahead("1"));
    assert!(ChartInterval::Hour1.matches_typeahead("1"));
    assert!(!ChartInterval::Minute1.matches_typeahead("1M"));
}

mod timeframe_input {
    use super::super::layouts_view::{ClosePrompt, LayoutNamePurpose};
    use super::super::*;
    use aeris_desktop::market_worker::{
        MarketProjectionSender, MarketWorkerCommand, market_projection_channel,
    };
    use aeris_desktop::test_support::fixture_trade_tape;
    use gpui::{TestAppContext, VisualTestContext};
    use std::num::NonZeroUsize;
    use std::sync::{atomic::AtomicU64, mpsc};

    struct TimeframeHarness(Entity<WorkspaceSurface>);

    impl Render for TimeframeHarness {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let surface = self.0.read(cx);
            let input = surface.timeframe_input.clone();
            let ticket = surface.order_quantity.ticket_input().clone();
            let quick = surface.chrome.overlay() == Some(ChromeOverlay::QuickTimeframe);
            let symbol = surface
                .chrome
                .is_overlay_open(ChromeOverlay::Instrument)
                .then(|| surface.symbol_entry.input().cloned())
                .flatten();
            let practice_name = surface
                .trading_pnl
                .account_creator
                .as_ref()
                .map(|creator| creator.name.clone());
            let volume_dialog = surface.volume_dialog().map(|dialog| {
                div()
                    .size_full()
                    .debug_selector(|| "volume_dialog".into())
                    .child(volume_dialog_layer(&self.0, dialog, &AerisTheme::dark()))
            });
            div()
                .size_full()
                .track_focus(&surface.chrome_focus)
                .on_key_down(cx.listener(|this, event, window, cx| {
                    if this.0.update(cx, |surface, cx| {
                        let workspace_focused = surface.holds_keyboard_focus(window, cx);
                        surface.on_terminal_key_down(event, workspace_focused, window, cx)
                    }) {
                        window.prevent_default();
                        cx.stop_propagation();
                    }
                }))
                .child(Input::new(&ticket))
                .when(quick, |root| root.child(Input::new(&input)))
                .when_some(symbol, |root, input| root.child(Input::new(&input)))
                .when_some(practice_name, |root, input| root.child(Input::new(&input)))
                .children(volume_dialog)
        }
    }

    fn harness(
        cx: &mut TestAppContext,
    ) -> (
        Entity<WorkspaceSurface>,
        mpsc::Receiver<MarketWorkerCommand>,
        MarketProjectionSender,
        &mut VisualTestContext,
    ) {
        let product = local_state::fixture_workspace().watchlist_entries[0]
            .instrument
            .clone()
            .expect("default instrument");
        harness_with(cx, product)
    }

    /// A surface restoring `product`, as a workspace reopened at startup does.
    fn harness_with(
        cx: &mut TestAppContext,
        product: InstallProviderInstrument,
    ) -> (
        Entity<WorkspaceSurface>,
        mpsc::Receiver<MarketWorkerCommand>,
        MarketProjectionSender,
        &mut VisualTestContext,
    ) {
        let (commands, requests) = mpsc::sync_channel(8);
        let (publications, messages) = market_projection_channel(NonZeroUsize::MIN);
        let (_, shutdown) = mpsc::sync_channel(1);
        let worker = MarketDataWorker::from_channels(
            commands,
            messages,
            shutdown,
            None,
            Some(Arc::new(AtomicU64::new(1))),
        );
        let (view, cx) = cx.add_window_view(move |window, cx| {
            gpui_base::init(cx);
            let surface = workspace_surface_entity(
                (
                    MarketWorkerStartup {
                        product,
                        interval: ChartInterval::Minute1,
                        restored_viewport: None,
                    },
                    worker,
                ),
                &DesktopLifecycle::new_for_test(),
                chart_chrome::ChartChromePreferences::default(),
                WorkspaceSurfaceRestore::default(),
                window,
                cx,
            );
            surface.read(cx).chrome_focus.clone().focus(window, cx);
            cx.observe(&surface, |_, _, cx| cx.notify()).detach();
            TimeframeHarness(surface)
        });
        let surface = cx.read(|cx| view.read(cx).0.clone());
        (surface, requests, publications, cx)
    }

    #[gpui::test]
    fn ticket_field_accepts_order_quantities_past_a_thousand(cx: &mut TestAppContext) {
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let (surface, _requests, _publications, cx) = harness(cx);
        let ticket = cx.read(|cx| surface.read(cx).order_quantity.ticket_input().clone());
        let quantity = |text| aeris_desktop::trading::OrderQuantity::parse(text).expect("quantity");

        // Typed one character at a time, as a trader enters a large size for a cheap market.
        for typed in ["5", "50", "500", "5000"] {
            cx.update(|window, cx| {
                ticket.update(cx, |input, cx| input.set_value(typed, window, cx));
                surface.update(cx, WorkspaceSurface::apply_ticket_quantity_text);
            });
        }
        cx.read(|cx| {
            let surface = surface.read(cx);
            assert_eq!(surface.trading_pnl.order_entry.quantity, quantity("5000"));
            assert!(!surface.order_quantity.ticket_invalid());
        });
    }

    #[gpui::test]
    fn ticket_field_and_chart_menu_edit_one_order_quantity(cx: &mut TestAppContext) {
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let (surface, _requests, _publications, cx) = harness(cx);
        let ticket = cx.read(|cx| surface.read(cx).order_quantity.ticket_input().clone());
        let quantity = |text| aeris_desktop::trading::OrderQuantity::parse(text).expect("quantity");
        cx.read(|cx| assert_eq!(ticket.read(cx).value(), "1"));

        cx.update(|window, cx| {
            surface.update(cx, |surface, cx| {
                surface.set_order_quantity(quantity("7"), window, cx);
            });
        });
        cx.read(|cx| {
            assert_eq!(
                surface.read(cx).trading_pnl.order_entry.quantity,
                quantity("7")
            );
            assert_eq!(
                ticket.read(cx).value(),
                "7",
                "the ticket shows a quantity set elsewhere"
            );
        });

        cx.update(|window, cx| {
            ticket.update(cx, |input, cx| input.set_value(" 12 ", window, cx));
            surface.update(cx, WorkspaceSurface::apply_ticket_quantity_text);
        });
        cx.read(|cx| {
            let surface = surface.read(cx);
            assert_eq!(surface.trading_pnl.order_entry.quantity, quantity("12"));
            assert!(!surface.order_quantity.ticket_invalid());
        });

        cx.update(|window, cx| {
            ticket.update(cx, |input, cx| input.set_value("0.00001", window, cx));
            surface.update(cx, WorkspaceSurface::apply_ticket_quantity_text);
        });
        cx.read(|cx| {
            let surface = surface.read(cx);
            assert_eq!(
                surface.trading_pnl.order_entry.quantity,
                quantity("0.00001"),
                "a fractional crypto size is an order quantity"
            );
            assert!(!surface.order_quantity.ticket_invalid());
        });

        for rejected in ["10000000001", "0.000000001"] {
            cx.update(|window, cx| {
                ticket.update(cx, |input, cx| input.set_value(rejected, window, cx));
                surface.update(cx, WorkspaceSurface::apply_ticket_quantity_text);
            });
            cx.read(|cx| {
                let surface = surface.read(cx);
                assert_eq!(
                    surface.trading_pnl.order_entry.quantity,
                    quantity("0.00001"),
                    "rejected text {rejected:?} never becomes the order quantity"
                );
                assert!(surface.order_quantity.ticket_invalid());
            });
        }
        verify_quantity_menu(&surface, cx);
    }

    fn verify_quantity_menu(surface: &Entity<WorkspaceSurface>, cx: &mut VisualTestContext) {
        let (ticket, menu) = cx.read(|cx| {
            let controls = &surface.read(cx).order_quantity;
            (
                controls.ticket_input().clone(),
                controls.menu_input().clone(),
            )
        });
        let quantity = |text| aeris_desktop::trading::OrderQuantity::parse(text).expect("quantity");
        cx.update(|window, cx| {
            surface.update(cx, |surface, cx| {
                surface.toggle_order_quantity_menu(window, cx);
            });
            menu.update(cx, |input, cx| input.set_value("abc", window, cx));
            surface.update(cx, |surface, cx| {
                surface.submit_order_quantity_menu(window, cx);
            });
        });
        cx.read(|cx| {
            let surface = surface.read(cx);
            assert!(surface.order_quantity.menu_open());
            assert!(surface.order_quantity.menu_invalid());
            assert_eq!(
                surface.trading_pnl.order_entry.quantity,
                quantity("0.00001")
            );
        });

        cx.update(|window, cx| {
            menu.update(cx, |input, cx| input.set_value("2.5", window, cx));
            surface.update(cx, |surface, cx| {
                surface.submit_order_quantity_menu(window, cx);
            });
        });
        cx.read(|cx| {
            let surface = surface.read(cx);
            assert!(!surface.order_quantity.menu_open());
            assert_eq!(surface.trading_pnl.order_entry.quantity, quantity("2.5"));
            assert!(!surface.order_quantity.ticket_invalid());
            assert_eq!(ticket.read(cx).value(), "2.5");
        });
        // A late submit from the dismissed menu must not change the ticket.
        cx.update(|window, cx| {
            menu.update(cx, |input, cx| input.set_value("9", window, cx));
            surface.update(cx, |surface, cx| {
                surface.submit_order_quantity_menu(window, cx);
                assert_eq!(surface.trading_pnl.order_entry.quantity, quantity("2.5"));
                assert!(!surface.order_quantity.menu_open());
            });
        });
    }

    #[gpui::test]
    fn unregistered_provider_shows_unsupported_state(cx: &mut TestAppContext) {
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let product = InstallProviderInstrument {
            provider: "retired".to_string(),
            session_generation: 1,
            selection_generation: 1,
            instrument_id: "retired:demo:1001:1".to_string(),
            provider_symbol: "EURUSD".to_string(),
            display_symbol: "EURUSD".to_string(),
            venue_id: "retired".to_string(),
            price_scale: 5,
            quantity_scale: 2,
            entitlement_id: "retired-authorized".to_string(),
            ..Default::default()
        };
        let (surface, _requests, _publications, cx) = harness_with(cx, product);
        cx.read(|cx| {
            let surface = surface.read(cx);
            // Never silently presented as another provider's market.
            assert_eq!(surface.chart_state, ChartState::Error);
            assert_eq!(surface.provider, super::super::ProviderId::unsupported());
            assert!(super::super::provider_presentation(surface.provider).is_none());
            assert_eq!(
                surface.chart_failure,
                Some(ChartFailure::UnsupportedProvider)
            );
            assert!(surface.product.is_none());
        });
    }

    #[gpui::test]
    fn quick_daily_enter_submits_exactly_one_selection(cx: &mut TestAppContext) {
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let (surface, requests, _publications, cx) = harness(cx);
        cx.simulate_keystrokes("1 shift-d");
        cx.read(|cx| assert_eq!(surface.read(cx).timeframe_input.read(cx).value(), "1D"));
        cx.simulate_keystrokes("enter");
        let selections = requests
            .try_iter()
            .filter_map(|command| match command {
                MarketWorkerCommand::EngineSelect(request) => Some(request.interval),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(selections, [ChartInterval::Day1]);
        cx.read(|cx| {
            assert_eq!(
                surface.read(cx).chart_pane_controller.pending_interval(),
                Some(ChartInterval::Day1)
            );
        });
    }

    #[gpui::test]
    fn repeated_quick_switches_keep_the_entered_units(cx: &mut TestAppContext) {
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let (surface, requests, publications, cx) = harness(cx);
        for (keys, interval) in [
            ("1 d", ChartInterval::Day1),
            ("4 h", ChartInterval::Hour4),
            ("1 shift-m", ChartInterval::Month1),
            ("1 m", ChartInterval::Minute1),
            ("5", ChartInterval::Minute5),
        ] {
            cx.simulate_keystrokes(keys);
            cx.simulate_keystrokes("enter enter");
            let selections = requests
                .try_iter()
                .filter_map(|command| match command {
                    MarketWorkerCommand::EngineSelect(request) => Some(request),
                    _ => None,
                })
                .collect::<Vec<_>>();
            assert_eq!(selections.len(), 1, "one request for {keys}");
            assert_eq!(selections[0].interval, interval);
            publications
                .send(PaneProjectionEvent::LocalCommandOutcome(
                    aeris_desktop::market_worker::LocalCommandOutcome::EngineSelection {
                        sequence: selections[0].sequence,
                        succeeded: true,
                    },
                ))
                .expect("switch marker");
            cx.update(|_, cx| {
                surface.update(cx, |surface, cx| {
                    surface.poll_market_worker(cx);
                });
            });
            cx.executor().advance_clock(CHROME_OVERLAY_EXIT_DURATION);
            cx.run_until_parked();
        }
    }

    fn tape_message(update: aeris_market_runtime::MarketTradeTapeUpdate) -> PaneProjectionEvent {
        PaneProjectionEvent::RuntimeProjection(
            aeris_desktop::market_worker::RuntimeProjection::event(
                aeris_desktop::test_support::FixtureMarketEvents::default().trade_tape(update),
            ),
        )
    }

    fn deliver_market_message(
        surface: &Entity<WorkspaceSurface>,
        publications: &MarketProjectionSender,
        message: PaneProjectionEvent,
        cx: &mut VisualTestContext,
    ) {
        publications.send(message).expect("market message");
        cx.update(|_, cx| {
            surface.update(cx, |surface, cx| {
                surface.poll_market_worker(cx);
            });
        });
    }

    fn requested_interval_sequence(
        surface: &Entity<WorkspaceSurface>,
        requests: &mpsc::Receiver<MarketWorkerCommand>,
        interval: ChartInterval,
        cx: &mut VisualTestContext,
    ) -> u64 {
        cx.update(|_, cx| {
            surface.update(cx, |surface, cx| {
                assert!(surface.select_interval(interval, cx));
            });
        });
        requests
            .try_iter()
            .find_map(|command| match command {
                MarketWorkerCommand::EngineSelect(request) => Some(request.sequence),
                _ => None,
            })
            .expect("engine selection")
    }

    /// The tape ordinal a chart applied for `instrument_id` drawn in `minutes` bars.
    fn applied_order_flow_ordinal(
        chart: &Entity<AerisChartView>,
        instrument_id: &str,
        minutes: u64,
        cx: &VisualTestContext,
    ) -> Option<u64> {
        cx.read(|cx| {
            chart.read(cx).order_flow_applied_through(
                instrument_id,
                1,
                aeris_chart_integration::OrderFlowAggregation::TimeMicros(minutes * 60_000_000),
                1.0,
            )
        })
    }

    fn committed_interval(sequence: u64) -> PaneProjectionEvent {
        PaneProjectionEvent::LocalCommandOutcome(
            aeris_desktop::market_worker::LocalCommandOutcome::EngineSelection {
                sequence,
                succeeded: true,
            },
        )
    }

    #[gpui::test]
    fn interval_switch_keeps_order_flow_off_the_superseded_chart(cx: &mut TestAppContext) {
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let product = InstallProviderInstrument {
            price_increment: Some(1),
            ..local_state::fixture_workspace().watchlist_entries[0]
                .instrument
                .clone()
                .expect("default instrument")
        };
        let (surface, requests, publications, cx) = harness_with(cx, product.clone());
        publish_snapshot(&surface, cx);
        let deliver = |message: PaneProjectionEvent, cx: &mut VisualTestContext| {
            deliver_market_message(&surface, &publications, message, cx);
        };
        let applied_ordinal =
            |chart: &Entity<AerisChartView>, minutes: u64, cx: &VisualTestContext| {
                applied_order_flow_ordinal(chart, &product.instrument_id, minutes, cx)
            };

        cx.update(|_, cx| {
            surface.update(cx, |surface, cx| {
                surface.set_chart_type(ChartType::Footprint, cx);
            });
        });
        deliver(tape_message(fixture_trade_tape(&product, 1, 1, 3)), cx);
        let one_minute = cx.read(|cx| surface.read(cx).chart.clone().expect("installed chart"));
        assert_eq!(applied_ordinal(&one_minute, 1, cx), Some(3));

        // The 5m selection is committed while the 1m chart stays on screen until the 5m
        // covering snapshot arrives; the instrument's tape keeps streaming meanwhile.
        let five_minutes =
            requested_interval_sequence(&surface, &requests, ChartInterval::Minute5, cx);
        deliver(committed_interval(five_minutes), cx);
        // A rewritten prefix must not invalidate the old chart's resume cursor.
        // The rewrite belongs to the replacement, which has not been drawn yet.
        let mut rewritten = fixture_trade_tape(&product, five_minutes, 2, 5);
        rewritten.rewrite_generation = 1;
        rewritten.provider_generation = 9;
        deliver(tape_message(rewritten), cx);
        assert_eq!(
            applied_ordinal(&one_minute, 1, cx),
            Some(3),
            "the superseded chart is not fed the committed selection's tape"
        );

        // A second selection before the 5m chart is drawn leaves the 1m chart on screen too.
        let fifteen_minutes =
            requested_interval_sequence(&surface, &requests, ChartInterval::Minute15, cx);
        let mut old_tape = fixture_trade_tape(&product, five_minutes, 3, 6);
        old_tape.provider_generation = 9;
        deliver(tape_message(old_tape), cx);
        assert_eq!(applied_ordinal(&one_minute, 1, cx), Some(3));

        deliver(committed_interval(fifteen_minutes), cx);
        // Even a higher revision from the retired selection cannot replace the
        // new binding's tape while the old chart is still on screen.
        deliver(
            tape_message(fixture_trade_tape(&product, five_minutes, 99, 99)),
            cx,
        );
        // A new selection may move to another provider session whose generation
        // starts lower than the previous one's. The selection fence, not the
        // provider's unrelated epoch, decides whether its tape is current.
        deliver(
            tape_message(fixture_trade_tape(&product, fifteen_minutes, 1, 6)),
            cx,
        );
        publish_snapshot_at_selection(&surface, fifteen_minutes, cx);
        let replacement = cx.read(|cx| surface.read(cx).chart.clone().expect("replacement chart"));
        assert_ne!(one_minute.entity_id(), replacement.entity_id());
        assert_eq!(
            applied_ordinal(&replacement, 15, cx),
            Some(6),
            "the replacement chart rebuilds its order flow from the retained tape"
        );
        deliver(
            tape_message(fixture_trade_tape(&product, fifteen_minutes, 2, 7)),
            cx,
        );
        assert_eq!(applied_ordinal(&replacement, 15, cx), Some(7));
    }

    #[gpui::test]
    fn invalid_quick_timeframe_stays_open_with_error_until_edited(cx: &mut TestAppContext) {
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let (surface, requests, _publications, cx) = harness(cx);
        cx.simulate_keystrokes("9 x");
        cx.simulate_keystrokes("enter");
        cx.read(|cx| {
            let surface = surface.read(cx);
            assert!(
                surface
                    .chrome
                    .is_overlay_open(ChromeOverlay::QuickTimeframe)
            );
            assert!(
                surface
                    .chrome
                    .quick_timeframe_error()
                    .is_some_and(|message| message.contains("9x")),
                "an unmatched timeframe is reported, not silently ignored"
            );
        });
        assert!(
            requests
                .try_iter()
                .all(|command| !matches!(command, MarketWorkerCommand::EngineSelect(_))),
            "an invalid timeframe never reaches the market worker"
        );
        cx.simulate_keystrokes("backspace");
        cx.read(|cx| {
            let surface = surface.read(cx);
            assert_eq!(
                surface.chrome.overlay(),
                Some(ChromeOverlay::QuickTimeframe)
            );
            assert!(
                surface.chrome.quick_timeframe_error().is_none(),
                "editing the text clears the error"
            );
        });
    }

    #[gpui::test]
    fn clicking_the_same_chrome_menu_trigger_twice_closes_it(cx: &mut TestAppContext) {
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let (surface, _requests, _publications, cx) = harness(cx);
        cx.update(|window, cx| {
            surface.update(cx, |surface, surface_cx| {
                surface.open_chrome_overlay(ChromeOverlay::ChartType, window, surface_cx);
                assert_eq!(surface.chrome.overlay(), Some(ChromeOverlay::ChartType));
                surface.open_chrome_overlay(ChromeOverlay::ChartType, window, surface_cx);
                assert_eq!(surface.chrome.overlay_phase(), ChromeOverlayPhase::Closing);
            });
        });
    }

    #[gpui::test]
    fn symbol_search_replaces_selected_text_and_reopens_empty(cx: &mut TestAppContext) {
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let (surface, _requests, _publications, cx) = harness(cx);
        cx.update(|window, cx| {
            surface.update(cx, |surface, cx| {
                surface.open_chrome_overlay(ChromeOverlay::Instrument, window, cx);
            });
        });
        cx.simulate_keystrokes("e t h");
        let input = cx.read(|cx| {
            surface
                .read(cx)
                .symbol_entry
                .input()
                .cloned()
                .expect("symbol input")
        });
        cx.read(|cx| assert_eq!(input.read(cx).value(), "eth"));

        // Select-all is cmd-a on macOS, where ctrl-a moves to the line start.
        let select_all = if cfg!(target_os = "macos") {
            "cmd-a"
        } else {
            "ctrl-a"
        };
        cx.simulate_keystrokes(&format!("{select_all} b t c"));
        cx.read(|cx| assert_eq!(input.read(cx).value(), "btc"));

        cx.update(|window, cx| {
            surface.update(cx, |surface, cx| {
                surface.close_chrome_overlay(window, cx);
            });
        });
        cx.read(|cx| assert!(input.read(cx).value().is_empty()));
        cx.update(|window, cx| {
            surface.update(cx, |surface, cx| {
                surface.open_chrome_overlay(ChromeOverlay::Instrument, window, cx);
            });
        });
        cx.read(|cx| assert!(input.read(cx).value().is_empty()));
        cx.simulate_keystrokes("s o l");
        cx.read(|cx| assert_eq!(input.read(cx).value(), "sol"));
    }

    #[gpui::test]
    fn closing_quick_menu_ignores_delayed_submit_and_change(cx: &mut TestAppContext) {
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let (surface, requests, _publications, cx) = harness(cx);
        cx.simulate_keystrokes("1 d escape");
        cx.update(|_, cx| {
            let input = surface.read(cx).timeframe_input.clone();
            input.update(cx, |_, cx| {
                cx.emit(InputEvent::Change);
                cx.emit(InputEvent::PressEnter {
                    secondary: false,
                    shift: false,
                });
            });
        });
        cx.run_until_parked();
        assert!(
            requests.try_recv().is_err(),
            "dismissal cannot select an interval"
        );
    }

    #[gpui::test]
    fn accounts_panel_opens_on_a_tab_and_drops_forms_when_leaving_it(cx: &mut TestAppContext) {
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let (surface, _requests, _publications, cx) = harness(cx);
        cx.update(|window, cx| {
            surface.update(cx, |surface, surface_cx| {
                surface.open_accounts_panel(
                    accounts_panel::AccountsTab::TradingAccounts,
                    window,
                    surface_cx,
                );
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            let name = cx.new(|input_cx| InputState::new(window, input_cx));
            let equity = cx.new(|input_cx| InputState::new(window, input_cx));
            surface.update(cx, |surface, surface_cx| {
                assert_eq!(surface.chrome.overlay(), Some(ChromeOverlay::Accounts));
                assert_eq!(
                    surface.chrome.accounts_tab(),
                    accounts_panel::AccountsTab::TradingAccounts
                );
                surface.trading_pnl.account_creator =
                    Some(PracticeAccountFormState { name, equity });
                surface.open_accounts_panel(
                    accounts_panel::AccountsTab::Connections,
                    window,
                    surface_cx,
                );
            });
        });
        cx.run_until_parked();
        cx.read(|cx| {
            let surface = surface.read(cx);
            assert_eq!(
                surface.chrome.overlay(),
                Some(ChromeOverlay::Accounts),
                "switching tabs keeps the panel open"
            );
            assert_eq!(
                surface.chrome.accounts_tab(),
                accounts_panel::AccountsTab::Connections
            );
            assert!(
                surface.trading_pnl.account_creator.is_none(),
                "an unfinished form never follows the panel to another tab"
            );
        });
    }

    #[gpui::test]
    fn accounts_panel_opens_centered_follows_a_drag_and_recenters_on_reopen(
        cx: &mut TestAppContext,
    ) {
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let (surface, _requests, _publications, cx) = harness(cx);
        let viewport = size(px(1600.0), px(1000.0));
        let open = |cx: &mut VisualTestContext| {
            cx.update(|window, cx| {
                surface.update(cx, |surface, surface_cx| {
                    surface.open_accounts_panel(
                        accounts_panel::AccountsTab::Connections,
                        window,
                        surface_cx,
                    );
                });
            });
            cx.run_until_parked();
        };
        open(cx);
        let bounds = |cx: &VisualTestContext| {
            cx.read(|cx| accounts_panel::accounts_panel_bounds(surface.read(cx), viewport))
        };
        let centered = bounds(cx);
        assert_eq!(
            centered.origin,
            point(
                (viewport.width - centered.size.width) / 2.0,
                (viewport.height - centered.size.height) / 2.0
            ),
            "a fresh panel opens centered in the window"
        );
        surface.update(cx, |surface, surface_cx| {
            surface
                .chrome
                .accounts_placement_mut()
                .grab(point(px(40.0), px(10.0)));
            surface.move_accounts_panel(point(px(240.0), px(110.0)), surface_cx);
        });
        let moved = bounds(cx);
        assert_eq!(
            moved.origin,
            point(px(200.0), px(100.0)),
            "the panel follows the grab"
        );
        cx.update(|_, cx| {
            surface.update(cx, |surface, surface_cx| {
                surface.move_accounts_panel(point(px(-900.0), px(-900.0)), surface_cx);
            });
        });
        let clamped = bounds(cx);
        assert_eq!(
            clamped.origin,
            point(px(OVERLAY_EDGE_MARGIN), px(OVERLAY_EDGE_MARGIN)),
            "a drag past the edge keeps the panel inside the window"
        );
        cx.update(|window, cx| {
            surface.update(cx, |surface, surface_cx| {
                surface.close_chrome_overlay(window, surface_cx);
            });
        });
        cx.run_until_parked();
        open(cx);
        let reopened = bounds(cx);
        assert_eq!(
            reopened.origin, centered.origin,
            "every fresh open starts centered"
        );
    }

    #[test]
    fn accounts_panel_matches_settings_panel_size_and_shrinks_inside_small_windows() {
        let roomy = accounts_panel::accounts_panel_size(size(px(1_400.0), px(1_000.0)));
        assert_eq!(
            roomy,
            size(
                px(CHART_SETTINGS_PANEL_WIDTH),
                px(CHART_SETTINGS_PANEL_HEIGHT)
            )
        );
        let small = accounts_panel::accounts_panel_size(size(px(500.0), px(400.0)));
        assert_eq!(
            small,
            size(
                px(500.0 - OVERLAY_EDGE_MARGIN * 2.0),
                px(400.0 - OVERLAY_EDGE_MARGIN * 2.0)
            )
        );
    }

    #[gpui::test]
    fn digits_typed_in_the_order_quantity_field_stay_in_the_field(cx: &mut TestAppContext) {
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let (surface, _requests, _publications, cx) = harness(cx);
        let ticket = cx.read(|cx| surface.read(cx).order_quantity.ticket_input().clone());
        cx.update(|window, cx| {
            ticket.update(cx, |input, input_cx| input.focus(window, input_cx));
        });
        cx.run_until_parked();

        cx.simulate_keystrokes("5");

        cx.read(|cx| {
            assert_eq!(surface.read(cx).chrome.overlay(), None);
            assert!(
                ticket.read(cx).value().contains('5'),
                "the digit lands in the quantity field"
            );
        });
    }

    #[gpui::test]
    fn practice_account_name_input_does_not_open_symbol_typeahead(cx: &mut TestAppContext) {
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let (surface, _requests, _publications, cx) = harness(cx);
        cx.update(|window, cx| {
            let name = cx.new(|input_cx| InputState::new(window, input_cx));
            let equity = cx.new(|input_cx| InputState::new(window, input_cx));
            name.update(cx, |input, input_cx| input.focus(window, input_cx));
            surface.update(cx, |surface, surface_cx| {
                surface.trading_pnl.account_creator =
                    Some(PracticeAccountFormState { name, equity });
                surface_cx.notify();
            });
        });
        cx.run_until_parked();

        cx.simulate_keystrokes("a");

        cx.read(|cx| {
            let surface = surface.read(cx);
            assert_eq!(surface.chrome.overlay(), None);
            let creator = surface
                .trading_pnl
                .account_creator
                .as_ref()
                .expect("practice account form remains open");
            assert_eq!(creator.name.read(cx).value().as_ref(), "a");
        });
    }

    #[gpui::test]
    fn normal_timeframe_menu_keeps_keyboard_submission(cx: &mut TestAppContext) {
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let (surface, requests, _publications, cx) = harness(cx);
        cx.update(|window, cx| {
            surface.update(cx, |surface, cx| {
                surface.open_chrome_overlay(ChromeOverlay::Timeframe, window, cx);
            });
        });
        // Minutes -> Hours -> Days, then open the flyout and choose one day.
        cx.simulate_keystrokes("down down right enter");
        let selections = requests
            .try_iter()
            .filter_map(|command| match command {
                MarketWorkerCommand::EngineSelect(request) => Some(request.interval),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(selections, [ChartInterval::Day1]);
    }

    fn publish_snapshot(surface: &Entity<WorkspaceSurface>, cx: &mut VisualTestContext) {
        publish_snapshot_at_selection(surface, 1, cx);
    }

    fn publish_snapshot_at_selection(
        surface: &Entity<WorkspaceSurface>,
        selection_generation: u64,
        cx: &mut VisualTestContext,
    ) {
        let snapshot = aeris_chart_integration::feed::EmbeddedReplaySource
            .load_snapshot(aeris_chart_integration::feed::LoadEmbeddedReplay { bar_count: 8 })
            .expect("embedded replay");
        cx.update(|_, cx| {
            surface.update(cx, |surface, cx| {
                surface.apply_publication(
                    ReplayStreamUpdate::Snapshot(snapshot),
                    selection_generation,
                    None,
                    cx,
                );
            });
        });
        cx.run_until_parked();
    }

    struct TerminalHarness(Entity<TerminalApp>);

    impl Render for TerminalHarness {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(self.0.clone())
        }
    }

    fn terminal_harness(cx: &mut TestAppContext) -> (Entity<TerminalApp>, &mut VisualTestContext) {
        terminal_harness_with(cx, DesktopLifecycle::new_for_test(), None)
    }

    /// A terminal that opens new tabs; their market endpoints wait unstarted in the returned
    /// queue.
    fn tabbed_terminal_harness(
        cx: &mut TestAppContext,
    ) -> (
        Entity<TerminalApp>,
        engine_market_worker::UnstartedWorkspaceAdditions,
        &mut VisualTestContext,
    ) {
        let lifecycle = DesktopLifecycle::new_for_test();
        let (factory, additions) =
            engine_market_worker::WorkspaceMarketFactory::unstarted(lifecycle.market().clone());
        let (terminal, cx) = terminal_harness_with(cx, lifecycle, Some(factory));
        (terminal, additions, cx)
    }

    fn terminal_harness_with(
        cx: &mut TestAppContext,
        lifecycle: DesktopLifecycle,
        factory: Option<engine_market_worker::WorkspaceMarketFactory>,
    ) -> (Entity<TerminalApp>, &mut VisualTestContext) {
        let product = local_state::fixture_workspace().watchlist_entries[0]
            .instrument
            .clone()
            .expect("default instrument");
        terminal_harness_with_product(cx, lifecycle, factory, product)
    }

    fn terminal_harness_with_product(
        cx: &mut TestAppContext,
        lifecycle: DesktopLifecycle,
        factory: Option<engine_market_worker::WorkspaceMarketFactory>,
        product: InstallProviderInstrument,
    ) -> (Entity<TerminalApp>, &mut VisualTestContext) {
        let (_publications, messages) = market_projection_channel(NonZeroUsize::MIN);
        terminal_harness_with_messages(cx, lifecycle, factory, product, messages)
    }

    /// A terminal whose one pane drains `messages`.
    fn terminal_harness_with_messages(
        cx: &mut TestAppContext,
        lifecycle: DesktopLifecycle,
        factory: Option<engine_market_worker::WorkspaceMarketFactory>,
        product: InstallProviderInstrument,
        messages: aeris_desktop::market_worker::MarketProjectionReceiver,
    ) -> (Entity<TerminalApp>, &mut VisualTestContext) {
        let (terminal, _requests, cx) =
            terminal_harness_with_requests(cx, lifecycle, factory, product, messages);
        (terminal, cx)
    }

    /// A terminal whose one pane drains `messages` and whose market commands, such as its
    /// symbol selections, stay readable.
    fn terminal_harness_with_requests(
        cx: &mut TestAppContext,
        lifecycle: DesktopLifecycle,
        factory: Option<engine_market_worker::WorkspaceMarketFactory>,
        product: InstallProviderInstrument,
        messages: aeris_desktop::market_worker::MarketProjectionReceiver,
    ) -> (
        Entity<TerminalApp>,
        mpsc::Receiver<MarketWorkerCommand>,
        &mut VisualTestContext,
    ) {
        let (commands, requests) = mpsc::sync_channel(64);
        let (_, shutdown) = mpsc::sync_channel(1);
        let worker = MarketDataWorker::from_channels(
            commands,
            messages,
            shutdown,
            None,
            Some(Arc::new(AtomicU64::new(1))),
        );
        let (view, cx) = cx.add_window_view(move |window, cx| {
            gpui_base::init(cx);
            bind_desktop_keys(
                &aeris_desktop::command_registry::ShortcutOverrides::default(),
                cx,
            )
            .expect("the registry shortcuts bind");
            let mut state = local_state::default_workspace();
            state.saved_layouts.clear();
            state.workspace_tabs[0].saved_layout_id = 0;
            let terminal = workspace_tabs_root(
                vec![engine_market_worker::WorkspaceMarketPane {
                    workspace_id: 1,
                    pane_id: 1,
                    consumer_id: 1,
                    startup: MarketWorkerStartup {
                        product,
                        interval: ChartInterval::Minute1,
                        restored_viewport: None,
                    },
                    worker,
                }],
                WorkspaceTabsRestore {
                    chart_chrome: chart_chrome::ChartChromePreferences::default(),
                    state: &state,
                    notice: None,
                    restore_outcome: local_state::RestoreOutcome::Restored,
                },
                factory,
                &lifecycle,
                window,
                cx,
            );
            cx.observe(&terminal, |_, _, cx| cx.notify()).detach();
            TerminalHarness(terminal)
        });
        let terminal = cx.read(|cx| view.read(cx).0.clone());
        cx.run_until_parked();
        (terminal, requests, cx)
    }

    #[gpui::test]
    fn workspace_save_keeps_the_displayed_interval_and_viewport_together(cx: &mut TestAppContext) {
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let lifecycle = DesktopLifecycle::new_for_test();
        let product = local_state::fixture_workspace().watchlist_entries[0]
            .instrument
            .clone()
            .expect("saved instrument");
        let (publications, messages) =
            market_projection_channel(NonZeroUsize::new(8).expect("mailbox capacity"));
        let (terminal, requests, cx) =
            terminal_harness_with_requests(cx, lifecycle, None, product, messages);
        let surface = cx.read(|cx| terminal.read(cx).active_surface());
        publish_snapshot(&surface, cx);
        surface.update(cx, |pane, cx| {
            pane.chart
                .as_ref()
                .expect("displayed chart")
                .update(cx, |chart, cx| {
                    assert!(chart.set_visible_time_range_unix_nanos(
                        1_735_689_600_000_000_000,
                        1_735_689_780_000_000_000,
                    ));
                    cx.notify();
                });
        });
        let saved = |cx: &App| {
            workspace_tab_state(terminal.read(cx).tabs.active(), cx)
                .panes
                .remove(0)
        };
        let before = cx.read(saved);
        assert!(before.viewport_start_unix_nanos.is_some());
        surface.update(cx, |pane, cx| {
            assert!(pane.select_interval(ChartInterval::Minute5, cx));
        });
        let sequence = requests
            .try_iter()
            .find_map(|command| match command {
                MarketWorkerCommand::EngineSelect(request) => Some(request.sequence),
                _ => None,
            })
            .expect("selection");
        publications
            .send(PaneProjectionEvent::LocalCommandOutcome(
                aeris_desktop::market_worker::LocalCommandOutcome::EngineSelection {
                    sequence,
                    succeeded: true,
                },
            ))
            .expect("selection accepted");
        surface.update(cx, |pane, cx| assert_eq!(pane.poll_market_worker(cx), 1));
        let during = cx.read(saved);
        assert_eq!(during.interval, before.interval);
        assert_eq!(during.instrument, before.instrument);
        assert_eq!(
            during.viewport_start_unix_nanos,
            before.viewport_start_unix_nanos
        );
        assert_eq!(
            during.viewport_end_unix_nanos,
            before.viewport_end_unix_nanos
        );
        publish_snapshot_at_selection(&surface, sequence, cx);
        let after = cx.read(saved);
        assert_eq!(after.interval, ChartInterval::Minute5.label());
    }

    #[gpui::test]
    fn portfolio_title_and_chevron_reopen_history_with_stable_tabs(cx: &mut TestAppContext) {
        use bottom_panel::BottomPanelTab::{Positions, TradeHistory};

        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let (terminal, cx) = terminal_harness(cx);
        cx.simulate_resize(gpui::size(px(1280.0), px(800.0)));
        cx.run_until_parked();
        let click = |cx: &mut VisualTestContext, id: &'static str| {
            let bounds = cx.debug_bounds(id).expect(id);
            cx.simulate_click(bounds.center(), gpui::Modifiers::none());
            cx.run_until_parked();
        };
        let shown = |cx: &mut VisualTestContext| {
            cx.read(|cx| {
                let panel = &terminal.read(cx).pages.bottom_panel;
                panel.open.then_some(panel.tab)
            })
        };
        assert_eq!(shown(cx), None);
        let panel = |cx: &mut VisualTestContext| cx.debug_bounds("bottom_panel").expect("panel");
        let collapsed = panel(cx);
        assert_eq!(collapsed.size.height, px(32.0));
        click(cx, "portfolio_toggle");
        assert_eq!(shown(cx), Some(TradeHistory));
        let expanded = panel(cx);
        assert_eq!(expanded.size.height, px(280.0));
        assert_eq!(expanded.bottom(), collapsed.bottom());
        let positions = cx.debug_bounds("positions_tab").expect("positions");
        assert_eq!(positions.size.height, px(24.0));
        click(cx, "positions_tab");
        assert_eq!(shown(cx), Some(Positions));
        assert_eq!(cx.debug_bounds("positions_tab"), Some(positions));
        click(cx, "trade_history_expand");
        assert_eq!(shown(cx), None);
        click(cx, "trade_history_expand");
        assert_eq!(shown(cx), Some(TradeHistory));
        assert_eq!(panel(cx), expanded);
        click(cx, "trade_history_tab");
        assert_eq!(shown(cx), Some(TradeHistory));
        click(cx, "portfolio_toggle");
        assert_eq!(shown(cx), None);
    }

    fn editor_control_click(cx: &mut VisualTestContext, selector: &'static str) {
        let panel = cx
            .debug_bounds("study_editor_panel")
            .expect("editor visible");
        let button = cx.debug_bounds(selector).expect(selector);
        assert!(button.size.width >= px(20.0) && button.left() >= panel.left());
        assert!(button.right() <= panel.right());
        cx.simulate_click(button.center(), gpui::Modifiers::none());
        cx.run_until_parked();
    }

    #[gpui::test]
    fn editor_does_not_push_favorites_across_the_header(cx: &mut TestAppContext) {
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let (terminal, cx) = terminal_harness(cx);
        cx.simulate_resize(gpui::size(px(1280.0), px(800.0)));
        update_terminal(&terminal, cx, |app, _, cx| {
            let favorites = &mut app.chrome.preferences_mut().drawing_favorites;
            favorites.toggle_kind(aeris_chart_integration::ChartDrawingKind::TrendLine);
            favorites.toolbar_origin = Some((1100.0, 52.0));
            cx.notify();
        });
        cx.run_until_parked();
        let original = cx
            .debug_bounds("drawing_favorites_toolbar")
            .expect("favorites");
        update_terminal(&terminal, cx, |app, window, cx| {
            let root =
                std::env::temp_dir().join(format!("aeris-editor-favorites-{}", std::process::id()));
            app.study_editor = Some(
                crate::desktop::study_editor_dialog::StudyEditorDialogState::open(
                    &root, &app.theme, window, cx,
                ),
            );
            cx.notify();
        });
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("study_editor_panel")
                .expect("editor")
                .left()
                < original.left()
        );
        assert_eq!(cx.debug_bounds("drawing_favorites_toolbar"), Some(original));
    }

    #[gpui::test]
    fn blank_header_space_dismisses_the_indicator_menu(cx: &mut TestAppContext) {
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let (terminal, cx) = terminal_harness(cx);
        cx.simulate_resize(gpui::size(px(1600.0), px(900.0)));
        let surface = cx.read(|cx| terminal.read(cx).active_surface());
        cx.update(|window, cx| {
            surface.update(cx, |surface, cx| {
                surface.open_chrome_overlay(ChromeOverlay::Indicator, window, cx);
            });
        });
        cx.run_until_parked();
        assert_eq!(
            cx.read(|cx| surface.read(cx).chrome.open_overlay()),
            Some(ChromeOverlay::Indicator)
        );
        let header = cx.debug_bounds("terminal_header").expect("header");
        cx.simulate_click(header.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        assert!(cx.read(|cx| surface.read(cx).chrome.open_overlay().is_none()));
    }

    #[gpui::test]
    fn outside_press_dismisses_navigation_before_release(cx: &mut TestAppContext) {
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let (terminal, cx) = terminal_harness(cx);
        cx.simulate_resize(gpui::size(px(1280.0), px(800.0)));
        update_terminal(&terminal, cx, |app, _, cx| {
            app.toggle_app_navigation_at(gpui::point(px(110.0), px(20.0)), cx);
        });
        cx.run_until_parked();
        assert!(cx.read(|cx| terminal.read(cx).app_navigation_open()));
        let empty = gpui::point(px(900.0), px(500.0));
        cx.simulate_mouse_down(empty, gpui::MouseButton::Left, gpui::Modifiers::none());
        cx.run_until_parked();
        assert!(!cx.read(|cx| terminal.read(cx).app_navigation_open()));
    }

    #[gpui::test]
    fn study_editor_panel_resizes_docks_and_keeps_draft_on_hide(cx: &mut TestAppContext) {
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let (terminal, cx) = terminal_harness(cx);
        cx.simulate_resize(gpui::size(px(1280.0), px(800.0)));
        cx.run_until_parked();
        let body = "editor_workspace_body";
        let original = cx.debug_bounds(body).expect("workspace");
        let source = update_terminal(&terminal, cx, |app, window, cx| {
            let root =
                std::env::temp_dir().join(format!("aeris-editor-test-{}", std::process::id()));
            let editor = crate::desktop::study_editor_dialog::StudyEditorDialogState::open(
                &root, &app.theme, window, cx,
            );
            let source = editor.source_input.entity_id();
            app.study_editor = Some(editor);
            cx.notify();
            source
        });
        cx.run_until_parked();
        let floating = cx.debug_bounds("study_editor_panel").expect("floating");
        assert_eq!(cx.debug_bounds(body), Some(original));
        assert_eq!(floating.top(), original.top());
        assert_eq!(floating.bottom(), original.bottom());
        let hit = cx
            .debug_bounds("study_editor_width_handle")
            .expect("grip")
            .center();
        let end = gpui::point(floating.right() - px(100.0), hit.y);
        let button = gpui::MouseButton::Left;
        let modifiers = gpui::Modifiers::none();
        cx.simulate_mouse_move(hit, None, modifiers);
        cx.simulate_mouse_down(hit, button, modifiers);
        cx.simulate_mouse_move(gpui::point(hit.x + px(8.0), hit.y), Some(button), modifiers);
        cx.simulate_mouse_move(end, Some(button), modifiers);
        cx.simulate_mouse_up(end, button, modifiers);
        cx.run_until_parked();
        let narrow = cx.debug_bounds("study_editor_panel").expect("resized");
        assert_eq!(narrow.size.width, px(380.0));
        editor_control_click(cx, "study_editor_dock_toggle");
        assert_eq!(
            cx.debug_bounds(body).expect("docked workspace").right(),
            narrow.left()
        );
        editor_control_click(cx, "study_editor_expand_toggle");
        assert_eq!(cx.debug_bounds("study_editor_panel"), Some(original));
        editor_control_click(cx, "study_editor_expand_toggle");
        assert_eq!(cx.debug_bounds("study_editor_panel"), Some(narrow));
        editor_control_click(cx, "study_editor_hide_btn");
        assert_eq!(cx.debug_bounds(body), Some(original));
        assert!(cx.debug_bounds("study_editor_panel").is_none());
        update_terminal(&terminal, cx, TerminalApp::toggle_study_editor_panel);
        cx.run_until_parked();
        cx.read(|cx| {
            assert_eq!(
                terminal
                    .read(cx)
                    .visible_study_editor()
                    .expect("restored")
                    .source_input
                    .entity_id(),
                source
            );
        });
        editor_control_click(cx, "study_editor_close_btn");
        cx.read(|cx| assert!(terminal.read(cx).study_editor.is_none()));
    }

    fn frames_idle(terminal: &Entity<TerminalApp>, cx: &VisualTestContext) -> bool {
        cx.read(|cx| terminal.read(cx).frames.is_idle())
    }

    /// Runs frames until the terminal's scheduler has nothing marked and no frame requested,
    /// returning how many ran. Toast motion requests its own frames, which also run here.
    fn run_requested_frames(terminal: &Entity<TerminalApp>, cx: &mut VisualTestContext) -> usize {
        for frames in 0..16 {
            cx.run_until_parked();
            if frames_idle(terminal, cx) {
                return frames;
            }
            cx.update(Window::simulate_next_frame);
        }
        panic!("the terminal kept requesting frames");
    }

    #[gpui::test]
    fn an_idle_terminal_requests_no_frame_after_setup(cx: &mut TestAppContext) {
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let (terminal, cx) = terminal_harness(cx);
        run_requested_frames(&terminal, cx);
        cx.update(|window, cx| {
            terminal.update(cx, |_, cx| cx.notify());
            window.refresh();
        });
        cx.run_until_parked();
        assert!(
            frames_idle(&terminal, cx),
            "rendering an idle terminal marks nothing and requests no frame"
        );
        cx.run_until_parked();
        assert!(frames_idle(&terminal, cx));
    }

    #[gpui::test]
    fn an_over_budget_pane_drains_on_the_next_frame(cx: &mut TestAppContext) {
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let product = local_state::fixture_workspace().watchlist_entries[0]
            .instrument
            .clone()
            .expect("default instrument");
        let (publications, messages) =
            market_projection_channel(NonZeroUsize::new(128).expect("nonzero capacity"));
        let (terminal, cx) = terminal_harness_with_messages(
            cx,
            DesktopLifecycle::new_for_test(),
            None,
            product,
            messages,
        );
        run_requested_frames(&terminal, cx);
        let remainder = 6;
        for _ in 0..MARKET_MESSAGES_PER_FRAME + remainder {
            publications
                .send(PaneProjectionEvent::LocalCommandOutcome(
                    aeris_desktop::market_worker::LocalCommandOutcome::DefaultUnavailable {
                        generation: u64::MAX,
                    },
                ))
                .expect("the pane mailbox has room");
        }
        cx.run_until_parked();
        assert!(
            !frames_idle(&terminal, cx),
            "the pane's mark requests a frame"
        );
        cx.update(Window::simulate_next_frame);
        assert_eq!(
            publications.occupancy().0,
            remainder,
            "one frame drains one budget"
        );
        cx.run_until_parked();
        assert!(
            !frames_idle(&terminal, cx),
            "the remainder marks the pane again"
        );
        cx.update(Window::simulate_next_frame);
        assert_eq!(publications.occupancy().0, 0);
        assert_eq!(
            run_requested_frames(&terminal, cx),
            0,
            "a drained pane requests no further frame"
        );
    }

    /// A terminal showing the fixture instrument, whose watchlist lists it beside `others`
    /// copies of it and shows in the active pane, with the selection requests it sends.
    fn watchlist_terminal(
        cx: &mut TestAppContext,
        rows: impl Fn(&InstallProviderInstrument) -> Vec<WorkspaceWatchlistEntryState>,
    ) -> (
        Entity<TerminalApp>,
        mpsc::Receiver<MarketWorkerCommand>,
        &mut VisualTestContext,
    ) {
        let product = local_state::fixture_workspace().watchlist_entries[0]
            .instrument
            .clone()
            .expect("default instrument");
        let (_publications, messages) = market_projection_channel(NonZeroUsize::MIN);
        let entries = rows(&product);
        let (terminal, requests, cx) = terminal_harness_with_requests(
            cx,
            DesktopLifecycle::new_for_test(),
            None,
            product,
            messages,
        );
        let surface = cx.read(|cx| terminal.read(cx).active_surface());
        publish_snapshot(&surface, cx);
        cx.update(|_, cx| {
            terminal.update(cx, |terminal, cx| {
                terminal.market_watch = MarketWatch::restore(entries, cx.focus_handle());
            });
            surface.update(cx, |surface, cx| {
                surface.set_side_panel_visible(SidePanel::Watchlist, true, cx);
            });
        });
        cx.run_until_parked();
        requests.try_iter().for_each(drop);
        (terminal, requests, cx)
    }

    fn watchlist_copy(
        product: &InstallProviderInstrument,
        symbol: &str,
    ) -> InstallProviderInstrument {
        let mut copy = product.clone();
        copy.instrument_id = format!("{}-{symbol}", product.instrument_id);
        copy.display_symbol = symbol.to_string();
        copy
    }

    fn watchlist_entry(
        instrument: InstallProviderInstrument,
        flag: &str,
    ) -> WorkspaceWatchlistEntryState {
        WorkspaceWatchlistEntryState {
            instrument: Some(instrument),
            flag_color: flag.to_string(),
        }
    }

    /// The instruments the requested chart selections asked for, oldest first.
    fn selected_instruments(requests: &mpsc::Receiver<MarketWorkerCommand>) -> Vec<String> {
        requests
            .try_iter()
            .filter_map(|command| match command {
                MarketWorkerCommand::EngineSelect(request) => Some(request.product.instrument_id),
                _ => None,
            })
            .collect()
    }

    fn focus_watchlist(terminal: &Entity<TerminalApp>, cx: &mut VisualTestContext) {
        cx.update(|window, cx| {
            terminal
                .read(cx)
                .market_watch
                .focus()
                .clone()
                .focus(window, cx);
        });
        cx.run_until_parked();
    }

    #[gpui::test]
    fn watchlist_up_and_down_step_the_chart_through_the_shown_rows(cx: &mut TestAppContext) {
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let flag = "#F23645";
        let (terminal, requests, cx) = watchlist_terminal(cx, |product| {
            vec![
                watchlist_entry(product.clone(), flag),
                watchlist_entry(watchlist_copy(product, "HIDDEN"), ""),
                watchlist_entry(watchlist_copy(product, "SECOND"), flag),
                watchlist_entry(watchlist_copy(product, "LAST"), flag),
            ]
        });
        let (first, second, last) = cx.read(|cx| {
            let entries = terminal.read(cx).market_watch.entries();
            let id = |i: usize| entries[i].instrument.instrument_id.clone();
            (id(0), id(2), id(3))
        });
        cx.update(|_, cx| {
            terminal.update(cx, |terminal, cx| {
                terminal.set_watchlist_flag_filter(Some(flag.to_string()), cx);
            });
        });
        focus_watchlist(&terminal, cx);
        assert!(
            cx.update(|window, cx| terminal.read(cx).workspace_keyboard_focused(window, cx)),
            "the focused list still lets workspace shortcuts act"
        );

        cx.simulate_keystrokes("down");
        assert_eq!(
            selected_instruments(&requests),
            [second.as_str()],
            "Down shows the next shown row, skipping the row the filter hides"
        );
        cx.simulate_event(gpui::KeyDownEvent {
            keystroke: gpui::Keystroke::parse("down").expect("key"),
            is_held: true,
            prefer_character_input: false,
        });
        assert_eq!(
            selected_instruments(&requests),
            Vec::<String>::new(),
            "a held key acts once"
        );
        cx.simulate_keystrokes("down");
        assert_eq!(selected_instruments(&requests), [last.as_str()]);
        cx.simulate_keystrokes("down");
        assert_eq!(
            selected_instruments(&requests),
            Vec::<String>::new(),
            "Down stops at the last row"
        );
        cx.simulate_keystrokes("up up");
        assert_eq!(selected_instruments(&requests), [second, first]);
        cx.simulate_keystrokes("up");
        assert_eq!(
            selected_instruments(&requests),
            Vec::<String>::new(),
            "Up stops at the first row"
        );
        cx.simulate_keystrokes("shift-space");
        assert_eq!(
            selected_instruments(&requests),
            [last],
            "Shift+Space still wraps from the focused list"
        );
    }

    #[gpui::test]
    fn watchlist_arrows_belong_to_the_list_only_while_it_holds_focus(cx: &mut TestAppContext) {
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let (terminal, requests, cx) = watchlist_terminal(cx, |product| {
            vec![
                watchlist_entry(product.clone(), ""),
                watchlist_entry(watchlist_copy(product, "SECOND"), ""),
            ]
        });
        let surface = cx.read(|cx| terminal.read(cx).active_surface());
        cx.update(|window, cx| {
            surface.update(cx, |surface, cx| surface.focus_keyboard(window, cx));
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("down");
        assert_eq!(
            selected_instruments(&requests),
            Vec::<String>::new(),
            "the focused chart keeps its arrow keys"
        );

        focus_watchlist(&terminal, cx);
        cx.simulate_keystrokes("shift-down");
        assert_eq!(
            selected_instruments(&requests),
            Vec::<String>::new(),
            "a modified arrow is not a row step"
        );

        let (provider, id) = cx.read(|cx| {
            let instrument = &terminal.read(cx).market_watch.entries()[1].instrument;
            (
                instrument.provider.clone(),
                instrument.instrument_id.clone(),
            )
        });
        cx.update(|window, cx| {
            terminal.update(cx, |terminal, cx| {
                terminal.toggle_watchlist_flag_picker(&provider, &id, window, cx);
            });
        });
        cx.run_until_parked();
        focus_watchlist(&terminal, cx);
        cx.simulate_keystrokes("down");
        assert_eq!(
            selected_instruments(&requests),
            Vec::<String>::new(),
            "the open flag picker keeps the list from stepping"
        );
        let input = cx.read(|cx| {
            terminal
                .read(cx)
                .market_watch
                .flags_view()
                .picker
                .expect("flag picker")
                .input
        });
        cx.update(|_, cx| terminal.update(cx, TerminalApp::close_watchlist_flag_picker));
        cx.update(|window, cx| input.update(cx, |input, cx| input.focus(window, cx)));
        cx.simulate_keystrokes("down");
        assert_eq!(
            selected_instruments(&requests),
            Vec::<String>::new(),
            "a text field keeps its arrow keys"
        );

        focus_watchlist(&terminal, cx);
        cx.simulate_keystrokes("down");
        assert_eq!(selected_instruments(&requests), [id]);
    }

    #[gpui::test]
    fn a_watchlist_step_scrolls_its_row_into_view(cx: &mut TestAppContext) {
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let (terminal, requests, cx) = watchlist_terminal(cx, |product| {
            (0..local_state::MAXIMUM_WATCHLIST_ENTRIES)
                .map(|row| watchlist_entry(watchlist_copy(product, &format!("ROW{row}")), ""))
                .collect()
        });
        let scroll = cx.read(|cx| terminal.read(cx).market_watch.scroll().clone());
        assert_eq!(f32::from(scroll.offset().y), 0.0);

        focus_watchlist(&terminal, cx);
        cx.simulate_keystrokes("up");
        cx.run_until_parked();
        cx.update(Window::simulate_next_frame);
        assert_eq!(
            selected_instruments(&requests).len(),
            1,
            "a chart symbol the list lacks steps up to the last row"
        );
        assert!(
            f32::from(scroll.offset().y) < 0.0,
            "the last row scrolls into view"
        );
    }

    fn install_flag_rows(
        terminal: &Entity<TerminalApp>,
        cx: &mut VisualTestContext,
    ) -> InstallProviderInstrument {
        let first = local_state::fixture_workspace().watchlist_entries[0]
            .instrument
            .clone()
            .expect("fixture instrument");
        let mut second = first.clone();
        second.instrument_id = format!("{}-second", first.instrument_id);
        second.display_symbol = "SECOND".to_string();
        cx.update(|_, cx| {
            let focus = cx.focus_handle();
            terminal.update(cx, |terminal, _| {
                terminal.market_watch = MarketWatch::restore(
                    vec![
                        WorkspaceWatchlistEntryState {
                            instrument: Some(first.clone()),
                            flag_color: String::new(),
                        },
                        WorkspaceWatchlistEntryState {
                            instrument: Some(second.clone()),
                            flag_color: String::new(),
                        },
                    ],
                    focus,
                );
            });
        });
        first
    }

    #[gpui::test]
    fn watchlist_flags_set_recolor_filter_and_clear(cx: &mut TestAppContext) {
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let (terminal, cx) = terminal_harness(cx);
        let first = install_flag_rows(&terminal, cx);
        let (provider, id) = (first.provider.clone(), first.instrument_id.clone());

        cx.update(|window, cx| {
            terminal.update(cx, |terminal, cx| {
                terminal.press_watchlist_flag(&provider, &id, window, cx);
            });
        });
        cx.read(|cx| {
            let terminal = terminal.read(cx);
            assert_eq!(
                terminal.market_watch.entries()[0].flag.as_deref(),
                Some("#335CFF"),
                "a first press flags the row in the default color"
            );
            assert!(
                terminal.market_watch.picker_is_for(&provider, &id),
                "and opens that row's color picker"
            );
        });

        cx.update(|_, cx| {
            terminal.update(cx, |terminal, cx| {
                terminal.apply_watchlist_flag_color("#f23645", cx);
            });
        });
        cx.update(|_, cx| terminal.update(cx, TerminalApp::close_watchlist_flag_picker));
        cx.read(|cx| {
            let terminal = terminal.read(cx);
            assert!(terminal.market_watch.flags_view().picker.is_none());
            let entries = terminal.watchlist_entries();
            assert_eq!(
                entries[0].flag_color, "#F23645",
                "the picked color persists"
            );
            assert_eq!(entries[1].flag_color, "");
        });

        cx.update(|_, cx| {
            terminal.update(cx, |terminal, cx| {
                terminal.set_watchlist_flag_filter(Some("#F23645".to_string()), cx);
            });
        });
        cx.read(|cx| {
            let rows = terminal.read(cx).watchlist_rows(cx);
            assert_eq!(rows.len(), 1, "the filter shows only rows with its flag");
            assert_eq!(rows[0].instrument.instrument_id, first.instrument_id);
        });

        cx.update(|window, cx| {
            terminal.update(cx, |terminal, cx| {
                terminal.press_watchlist_flag(&provider, &id, window, cx);
            });
        });
        cx.read(|cx| {
            let terminal = terminal.read(cx);
            assert!(
                terminal.market_watch.entries()[0].flag.is_none(),
                "a press on a flag clears it"
            );
            assert!(
                terminal.market_watch.flags_view().filter.is_none(),
                "clearing the last flag of the filtered color ends the filter"
            );
            assert_eq!(terminal.watchlist_rows(cx).len(), 2);
        });
    }

    #[test]
    fn terminal_fixture_keeps_the_subscription_thread_off_the_gpui_scheduler() {
        let mut cx = TestAppContext::single();
        let (terminal, visual) = terminal_harness(&mut cx);
        let store = visual.read(|app| terminal.read(app).services.trading_store().clone());
        assert!(
            cx.update(|app| store.update(app, |store, _| store.stop()))
                .is_none(),
            "the deterministic UI fixture must not start an uncontrolled bridge"
        );
        cx.quit();
    }

    #[gpui::test]
    fn no_default_instrument_shows_choose_prompt(cx: &mut TestAppContext) {
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let (terminal, cx) = terminal_harness_with_product(
            cx,
            DesktopLifecycle::new_for_test(),
            None,
            InstallProviderInstrument::default(),
        );
        let surface = cx.read(|cx| terminal.read(cx).active_surface());
        cx.update(|_, cx| {
            surface.update(cx, |pane, cx| {
                pane.apply_local_command_outcome(
                    aeris_desktop::market_worker::LocalCommandOutcome::DefaultUnavailable {
                        generation: 1,
                    },
                    cx,
                );
            });
        });
        let notice = cx
            .read(|cx| {
                let pane = surface.read(cx);
                chart_surface_notice(
                    pane.chart_state,
                    pane.chart.is_some(),
                    false,
                    &chart_status_detail(
                        pane.chart_state,
                        pane.connection_state
                            .unwrap_or(FeedConnectionState::Disconnected),
                        pane.chart_failure,
                        pane.chart_pane_controller.pending_interval(),
                    ),
                )
            })
            .expect("workspace reached its chart pane");
        assert_eq!(notice.detail.as_deref(), Some("Choose an instrument"));
        assert_eq!(notice.placement, ChartNoticePlacement::Center);
    }

    #[gpui::test]
    fn the_price_alert_dialog_opens_over_a_fullscreen_chart(cx: &mut TestAppContext) {
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let (terminal, cx) = terminal_harness(cx);
        let surface = cx.read(|cx| terminal.read(cx).active_surface());
        publish_snapshot(&surface, cx);
        cx.update(|_, cx| {
            terminal.update(cx, |terminal, cx| {
                terminal.toggle_chart_fullscreen(cx);
            });
        });
        cx.run_until_parked();
        assert!(cx.read(|cx| terminal.read(cx).window.chart_fullscreen()));
        cx.update(|_, cx| {
            surface.update(cx, |surface, cx| {
                surface.open_cursor_price_menu(
                    ChartAlertCreateRequest {
                        sequence: 1,
                        pane_index: 0,
                        price_scale: ChartAlertPriceScale::Right,
                        price: 100.0,
                        condition: ChartAlertCondition::Crossing,
                        frequency: ChartAlertFrequency::OnlyOnce,
                    },
                    gpui::point(px(200.0), px(180.0)),
                    cx,
                );
                cx.notify();
            });
        });
        cx.run_until_parked();
        assert!(cx.read(|cx| surface.read(cx).alerts.dialog().is_some()));
        let menu = cx
            .debug_bounds("cursor_price_panel")
            .expect("cursor price menu");
        cx.simulate_click(
            gpui::point(menu.center().x, menu.bottom() - px(16.0)),
            gpui::Modifiers::none(),
        );
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("price_alert_dialog").is_some(),
            "chart-only fullscreen draws the open alert dialog"
        );
    }

    #[gpui::test]
    fn the_profile_and_page_menus_open_over_a_fullscreen_chart(cx: &mut TestAppContext) {
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let (terminal, cx) = terminal_harness(cx);
        cx.update(|_, cx| {
            terminal.update(cx, |terminal, cx| {
                terminal.toggle_chart_fullscreen(cx);
            });
        });
        cx.run_until_parked();
        assert!(cx.read(|cx| terminal.read(cx).window.chart_fullscreen()));

        cx.update(|_, cx| {
            terminal.update(cx, |terminal, cx| {
                terminal.toggle_platform_menu_at(gpui::point(px(24.0), px(20.0)), cx);
            });
        });
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("platform_menu_overlay").is_some(),
            "chart-only fullscreen keeps the header profile menu reachable"
        );

        cx.update(|_, cx| {
            terminal.update(cx, |terminal, cx| {
                terminal.toggle_app_navigation_at(gpui::point(px(110.0), px(20.0)), cx);
            });
        });
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("app_navigation_overlay").is_some(),
            "chart-only fullscreen keeps the header page menu reachable"
        );
    }

    fn open_buy_limit_menu(surface: &Entity<WorkspaceSurface>, cx: &mut VisualTestContext) {
        publish_snapshot(surface, cx);
        cx.update(|window, cx| {
            surface.update(cx, |surface, cx| {
                surface.set_order_quantity(
                    aeris_desktop::trading::OrderQuantity::whole(1000).expect("valid quantity"),
                    window,
                    cx,
                );
                surface.open_cursor_price_menu(
                    ChartAlertCreateRequest {
                        sequence: 1,
                        pane_index: 0,
                        price_scale: ChartAlertPriceScale::Right,
                        price: 100.0,
                        condition: ChartAlertCondition::Crossing,
                        frequency: ChartAlertFrequency::OnlyOnce,
                    },
                    gpui::point(px(200.0), px(180.0)),
                    cx,
                );
                cx.notify();
            });
        });
        cx.run_until_parked();
    }

    #[gpui::test]
    fn cursor_buy_limit_quantity_selects_the_clicked_price(cx: &mut TestAppContext) {
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let (terminal, cx) = terminal_harness(cx);
        let surface = cx.read(|cx| terminal.read(cx).active_surface());
        open_buy_limit_menu(&surface, cx);
        let menu = cx
            .debug_bounds("cursor_price_panel")
            .expect("price actions");
        for (offset, expected) in [(48.0, Some(aeris_trading::OrderSide::Sell)), (80.0, None)] {
            cx.simulate_mouse_move(
                gpui::point(menu.center().x, menu.top() + px(offset)),
                None,
                gpui::Modifiers::none(),
            );
            cx.run_until_parked();
            assert_eq!(
                cx.read(|cx| surface
                    .read(cx)
                    .alerts
                    .dialog()
                    .expect("cursor dialog open")
                    .cursor_menu
                    .expect("cursor menu open")
                    .1),
                expected
            );
        }
        cx.simulate_mouse_move(
            gpui::point(menu.center().x, menu.top() + px(16.0)),
            None,
            gpui::Modifiers::none(),
        );
        cx.run_until_parked();
        assert!(cx.read(|cx| {
            surface.read(cx).alerts.dialog().is_some_and(|dialog| {
                matches!(
                    dialog.cursor_menu,
                    Some((_, Some(aeris_trading::OrderSide::Buy)))
                )
            })
        }));
        let quantities = cx
            .debug_bounds("cursor_quantity_panel")
            .expect("quantity menu");
        assert!(quantities.left() >= menu.right() || quantities.right() <= menu.left());
        assert_eq!(cx.debug_bounds("cursor_price_panel"), Some(menu));
        cx.simulate_click(
            gpui::point(quantities.center().x, quantities.top() + px(16.0)),
            gpui::Modifiers::none(),
        );
        cx.run_until_parked();
        cx.read(|cx| {
            let pane = surface.read(cx);
            assert!(pane.alerts.dialog().is_none());
            assert_eq!(pane.trading_pnl.order_entry.quantity.to_string(), "1000");
            let order = pane
                .ticket_limit_draft_order()
                .expect("limit prepared for confirmation");
            assert_eq!((order.side, order.price), (ChartOrderSide::Buy, 100.0));
        });
    }

    #[gpui::test]
    fn keyboard_focus_returns_to_the_workspace_when_its_target_leaves_the_screen(
        cx: &mut TestAppContext,
    ) {
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let (terminal, cx) = terminal_harness(cx);
        let surface = cx.read(|cx| terminal.read(cx).active_surface());
        publish_snapshot(&surface, cx);
        let workspace_focused = |cx: &mut VisualTestContext| {
            cx.update(|window, cx| terminal.read(cx).workspace_keyboard_focused(window, cx))
        };
        let chart_focused = |cx: &mut VisualTestContext| {
            cx.update(|window, cx| {
                surface
                    .read(cx)
                    .chart
                    .as_ref()
                    .is_some_and(|chart| chart.read(cx).has_keyboard_focus(window))
            })
        };
        cx.update(|window, cx| {
            terminal
                .read(cx)
                .window
                .chrome_focus()
                .clone()
                .focus(window, cx);
        });
        cx.run_until_parked();
        assert!(workspace_focused(cx), "the shell counts as workspace focus");

        // Any focus target that is not drawn (a tab strip a frameless window hides, a closed
        // pane or dialog) would leave keys with no workspace handler to reach.
        let _off_screen = cx.update(|window, cx| {
            let handle = cx.focus_handle();
            handle.focus(window, cx);
            handle
        });
        cx.run_until_parked();
        assert!(chart_focused(cx), "lost focus returns to the active chart");
        assert!(workspace_focused(cx));

        // A symbol or interval switch swaps in a chart built from the replacement's snapshot.
        let first = cx.read(|cx| surface.read(cx).chart.clone().expect("installed chart"));
        cx.update(|_, cx| {
            surface.update(cx, |surface, cx| {
                surface.chart_pane_controller.request(2);
                surface.commit_pending_selection(2, cx);
            });
        });
        publish_snapshot_at_selection(&surface, 2, cx);
        let second = cx.read(|cx| surface.read(cx).chart.clone().expect("replacement chart"));
        assert_ne!(first.entity_id(), second.entity_id());
        drop(first);
        cx.run_until_parked();
        assert!(
            chart_focused(cx),
            "the replacement chart takes keyboard focus without another click"
        );
        assert!(workspace_focused(cx));

        // Ctrl+Tab lands in the selected workspace, as a browser lands in the selected page.
        cx.update(|window, cx| {
            terminal
                .read(cx)
                .window
                .chrome_focus()
                .clone()
                .focus(window, cx);
        });
        cx.run_until_parked();
        assert!(!chart_focused(cx));
        cx.simulate_keystrokes("ctrl-tab");
        assert!(chart_focused(cx), "Ctrl+Tab focuses the workspace's chart");
    }

    #[gpui::test]
    fn keyboard_shortcuts_dialog_blocks_trading_keys_and_closes_on_escape(cx: &mut TestAppContext) {
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let (terminal, cx) = terminal_harness(cx);
        let surface = cx.read(|cx| terminal.read(cx).active_surface());
        publish_snapshot(&surface, cx);
        let shortcuts_open = |cx: &mut VisualTestContext| {
            cx.read(|cx| {
                terminal
                    .read(cx)
                    .overlays
                    .is_open(OverlayKind::KeyboardShortcuts)
            })
        };
        let confirming = |cx: &mut VisualTestContext| {
            cx.read(|cx| terminal.read(cx).keyboard_trading.confirming())
        };

        cx.update(|window, cx| {
            terminal.update(cx, |terminal, cx| {
                terminal.open_keyboard_shortcuts(window, cx);
            });
        });
        cx.run_until_parked();
        assert!(shortcuts_open(cx));
        cx.simulate_keystrokes("ctrl-shift-x");
        assert!(
            !confirming(cx),
            "trading keys do nothing behind the shortcuts list"
        );
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("x").expect("key"),
        });

        cx.simulate_keystrokes("escape");
        assert!(!shortcuts_open(cx), "Escape closes the shortcuts list");
        cx.simulate_keystrokes("ctrl-shift-x");
        assert!(confirming(cx), "trading keys work again once it closes");
    }

    fn verify_saved_cancel_chord(
        terminal: &Entity<TerminalApp>,
        rebound: aeris_desktop::command_registry::ShortcutChord,
        cx: &mut VisualTestContext,
    ) {
        use aeris_desktop::command_registry::{CommandId, ShortcutOverride};
        cx.read(|cx| {
            let terminal = terminal.read(cx);
            assert_eq!(terminal.shortcut_editor.recording(), None);
            assert!(
                terminal.overlays.is_open(OverlayKind::KeyboardShortcuts),
                "recording ends with the dialog still open"
            );
            assert_eq!(
                terminal
                    .chrome
                    .preferences()
                    .to_workspace_chrome()
                    .shortcut_overrides,
                [aeris_contracts::WorkspaceShortcutOverrideState {
                    command: "cancel_all".to_string(),
                    chord: "ctrl-alt-x".to_string(),
                }],
                "the change is saved with the workspace chrome"
            );
            assert_eq!(
                terminal
                    .active_surface()
                    .read(cx)
                    .chart_chrome
                    .shortcut_overrides
                    .get(CommandId::CancelAll),
                Some(ShortcutOverride::Chord(rebound)),
                "every pane's copy of the chrome carries the change"
            );
        });
    }

    #[gpui::test]
    fn a_rebound_trading_shortcut_runs_from_its_new_chord_and_text_keys_keep_working(
        cx: &mut TestAppContext,
    ) {
        use aeris_desktop::command_registry::{
            CommandId, ShortcutChord, ShortcutOverride, ShortcutOwner, ShortcutRefusal,
        };
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let (terminal, cx) = terminal_harness(cx);
        let surface = cx.read(|cx| terminal.read(cx).active_surface());
        publish_snapshot(&surface, cx);
        let confirming = |cx: &mut VisualTestContext| {
            cx.read(|cx| terminal.read(cx).keyboard_trading.confirming())
        };
        let cancel_override = |cx: &mut VisualTestContext| {
            cx.read(|cx| {
                terminal
                    .read(cx)
                    .chrome
                    .preferences()
                    .shortcut_overrides
                    .get(CommandId::CancelAll)
            })
        };

        cx.update(|window, cx| {
            terminal.update(cx, |terminal, cx| {
                terminal.open_keyboard_shortcuts(window, cx);
                terminal.record_shortcut(CommandId::CancelAll, window, cx);
            });
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("ctrl-b");
        cx.read(|cx| {
            let terminal = terminal.read(cx);
            assert_eq!(
                terminal.shortcut_editor.refusal(CommandId::CancelAll),
                Some(ShortcutRefusal::Taken(ShortcutOwner::Command(
                    CommandId::BuyMarket
                ))),
                "a chord another command holds is refused"
            );
            assert_eq!(
                terminal.shortcut_editor.recording(),
                Some(CommandId::CancelAll),
                "a refused chord keeps recording"
            );
        });
        assert!(!confirming(cx), "a recorded chord runs nothing");
        cx.simulate_keystrokes("ctrl-alt-x");
        let rebound = ShortcutChord::named("x").ctrl().alt();
        assert_eq!(cancel_override(cx), Some(ShortcutOverride::Chord(rebound)));
        assert!(!confirming(cx), "the recorded chord itself runs nothing");
        verify_saved_cancel_chord(&terminal, rebound, cx);

        cx.simulate_keystrokes("escape");
        cx.simulate_keystrokes("ctrl-shift-x");
        assert!(!confirming(cx), "the replaced chord no longer cancels");
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("x").expect("key"),
        });
        cx.simulate_keystrokes("ctrl-alt-x");
        assert!(confirming(cx), "the new chord asks to cancel every order");
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("x").expect("key"),
        });
        cx.simulate_keystrokes("escape");
        assert!(!confirming(cx), "Escape cancels the confirmation");

        assert_palette_opens_and_edits_text(&terminal, cx);
    }

    /// Ctrl+K opens the command palette, whose field types and deletes through the text
    /// input's own key bindings.
    fn assert_palette_opens_and_edits_text(
        terminal: &Entity<TerminalApp>,
        cx: &mut VisualTestContext,
    ) {
        cx.simulate_keystrokes("ctrl-k");
        assert!(
            cx.read(|cx| terminal
                .read(cx)
                .overlays
                .is_open(OverlayKind::CommandPalette)),
            "an unchanged command keeps its shortcut"
        );
        cx.simulate_input("buyx");
        cx.simulate_keystrokes("backspace");
        let text = cx.read(|cx| {
            terminal
                .read(cx)
                .overlays
                .command_palette_input()
                .read(cx)
                .value()
                .to_string()
        });
        assert_eq!(
            text, "buy",
            "the text field's editing keys survive the rebind"
        );
    }

    #[gpui::test]
    fn the_bell_marks_unread_news_until_the_popover_shows_it(cx: &mut TestAppContext) {
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let (terminal, cx) = terminal_harness(cx);
        let surface = cx.read(|cx| terminal.read(cx).active_surface());
        publish_snapshot(&surface, cx);
        update_terminal(&terminal, cx, |terminal, window, cx| {
            terminal.window.chrome_focus().clone().focus(window, cx);
            terminal
                .notices
                .toaster_mut()
                .feed_mut()
                .record(notification_feed::FeedEntry {
                    tone: toaster::ToastTone::Buy,
                    title: "Bought 0.01 EURUSD".into(),
                    detail: None,
                    recorded: Instant::now(),
                });
            cx.notify();
        });
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("notifications_unread_dot").is_some(),
            "the bell marks news it has not shown"
        );

        update_terminal(&terminal, cx, |terminal, _, cx| {
            terminal.toggle_notifications_at(point(px(1180.0), px(700.0)), cx);
        });
        cx.run_until_parked();
        assert!(cx.read(|cx| terminal.read(cx).notifications_open()));
        assert!(cx.debug_bounds("notifications_unread_dot").is_none());
        assert_eq!(
            cx.read(|cx| terminal.read(cx).notices.toaster().feed().unread()),
            0,
            "opening the popover reads the history"
        );

        cx.simulate_keystrokes("escape");
        assert!(
            !cx.read(|cx| terminal.read(cx).notifications_open()),
            "Escape closes the popover"
        );
        assert!(cx.debug_bounds("notifications_unread_dot").is_none());
        assert_eq!(
            cx.read(|cx| terminal.read(cx).notices.toaster().feed().entries().count()),
            1,
            "the history stays after it is read"
        );
    }

    #[gpui::test]
    fn hovering_and_starring_a_timeframe_keeps_the_flyout_open(cx: &mut TestAppContext) {
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let (terminal, cx) = terminal_harness(cx);
        let surface = cx.read(|cx| terminal.read(cx).active_surface());
        publish_snapshot(&surface, cx);
        cx.update(|window, cx| {
            surface.update(cx, |surface, cx| {
                surface.open_chrome_overlay(ChromeOverlay::Timeframe, window, cx);
                surface.open_timeframe_group(TimeframeMenuGroup::Minutes, false, cx);
            });
            window.refresh();
        });
        cx.run_until_parked();
        let star = cx
            .debug_bounds("timeframe_favorite_star")
            .expect("the flyout rows show their stars");

        cx.simulate_mouse_move(
            point(star.origin.x - px(40.0), star.center().y),
            None,
            gpui::Modifiers::none(),
        );
        cx.run_until_parked();
        cx.simulate_mouse_move(star.center(), None, gpui::Modifiers::none());
        cx.run_until_parked();
        cx.executor().advance_clock(Duration::from_millis(500));
        cx.run_until_parked();

        assert_eq!(
            cx.read(|cx| surface.read(cx).chrome.timeframe_flyout()),
            Some(TimeframeMenuGroup::Minutes),
            "the star sits inside its row, so the pointer never left the menu"
        );

        let favorites = |cx: &mut VisualTestContext| {
            cx.read(|cx| surface.read(cx).chart_chrome.timeframe_favorites)
        };
        let before = favorites(cx);
        cx.simulate_click(star.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        assert_ne!(favorites(cx), before, "the press stars the timeframe");
        cx.read(|cx| {
            let chrome = &surface.read(cx).chrome;
            assert_eq!(chrome.overlay(), Some(ChromeOverlay::Timeframe));
            assert_eq!(chrome.timeframe_flyout(), Some(TimeframeMenuGroup::Minutes));
        });
    }

    #[gpui::test]
    fn chart_limit_confirmation_stages_once_and_exit_drag_waits_for_enter(cx: &mut TestAppContext) {
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let (owner, root, account, _, instrument, _, _clock) =
            trading_store::real_owner_fill_fixture_for_with_clock("hyperliquid");
        let subscription = owner.subscribe().expect("subscribe to trading owner");
        let mut product = aeris_desktop::test_support::fixture_public_crypto();
        product.instrument_id = instrument.as_str().to_string();
        product.quantity_scale = 0;
        product.price_scale = 2;
        product.price_increment = Some(1);
        let (terminal, cx) = terminal_harness_with_product(
            cx,
            DesktopLifecycle::new_for_test_with_trading(owner.clone()),
            None,
            product,
        );
        let surface = cx.read(|cx| terminal.read(cx).active_surface());
        publish_snapshot(&surface, cx);
        adopt_trading_until(&terminal, &subscription, |set| set.accounts.len() == 2, cx);
        let request = |cx: &mut VisualTestContext| {
            update_terminal(&terminal, cx, |terminal, window, cx| {
                let limit = surface.update(cx, |pane, cx| {
                    pane.select_trading_account(account.clone(), cx);
                    pane.prepare_cursor_limit(aeris_trading::OrderSide::Buy, 184.0, cx)
                        .expect("valid limit")
                });
                terminal.request_ticket_order(
                    surface.clone(),
                    aeris_trading::OrderSide::Buy,
                    Some(limit),
                    window,
                    cx,
                );
            });
            cx.run_until_parked();
            assert!(cx.read(|cx| terminal.read(cx).keyboard_trading.confirming()));
        };
        request(cx);
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(cx.read(|cx| surface.read(cx).current_chart_limit().is_none()));
        assert_eq!(owner.snapshot().expect("cancelled draft").orders.len(), 0);
        request(cx);
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        let state = owner.snapshot().expect("staged limit");
        assert_eq!(state.orders.len(), 1);
        assert_eq!(state.fills.len(), 0);
        let id = state.orders[0].client_order_id.clone();
        adopt_trading_until(
            &terminal,
            &subscription,
            |set| set.orders.iter().any(|o| o.client_order_id == id),
            cx,
        );
        surface.update(cx, WorkspaceSurface::sync_chart_limit_draft);
        check_exit_confirmation(&terminal, &surface, &owner, id.as_str(), cx);
        owner
            .shutdown(aeris_desktop::test_support::TRADING_OWNER_TEST_SHUTDOWN)
            .expect("stop owner");
        std::fs::remove_dir_all(root).expect("remove fixture");
    }

    fn check_exit_confirmation(
        terminal: &Entity<TerminalApp>,
        surface: &Entity<WorkspaceSurface>,
        owner: &aeris_trading_runtime::TradingService,
        id: &str,
        cx: &mut VisualTestContext,
    ) {
        cx.run_until_parked();
        let chart = cx.read(|cx| surface.read(cx).chart.clone().expect("active chart"));
        let events = std::rc::Rc::new(std::cell::Cell::new(0));
        let seen = std::rc::Rc::clone(&events);
        terminal.update(cx, |_, cx| {
            cx.subscribe(
                surface,
                move |_, _, _: &trading_hotkeys::ChartTradeRequest, _| seen.set(seen.get() + 1),
            )
            .detach();
        });
        for key in ["escape", "enter"] {
            cx.executor().advance_clock(Duration::from_millis(500));
            cx.update(Window::simulate_next_frame);
            cx.run_until_parked();
            let hit = cx
                .read(|cx| chart.read(cx).diagnostic_take_profit_hit_point(id, 184.0))
                .expect("entry TP handle");
            let end = gpui::point(hit.x, hit.y - px(24.0));
            let button = gpui::MouseButton::Left;
            let modifiers = gpui::Modifiers::none();
            cx.simulate_mouse_move(hit, None, modifiers);
            cx.simulate_mouse_down(hit, button, modifiers);
            cx.simulate_mouse_move(end, Some(button), modifiers);
            cx.simulate_mouse_up(end, button, modifiers);
            cx.run_until_parked();
            assert!(
                cx.read(|cx| terminal.read(cx).keyboard_trading.confirming()),
                "exit edit requires confirmation ({key}, pointer {hit:?}, requests {}, owner legs {})",
                events.get(),
                owner.snapshot().expect("owner state").planned_legs.len()
            );
            assert_eq!(
                owner
                    .snapshot()
                    .expect("before confirmation")
                    .planned_legs
                    .len(),
                0
            );
            cx.simulate_keystrokes(key);
            cx.run_until_parked();
        }
        assert_eq!(events.get(), 2, "one confirmation request per drag");
        assert_eq!(
            owner.snapshot().expect("confirmed exit").planned_legs.len(),
            1
        );
    }

    #[gpui::test]
    fn trading_shortcuts_ask_first_and_send_once_per_press(cx: &mut TestAppContext) {
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let (terminal, cx) = terminal_harness(cx);
        let surface = cx.read(|cx| terminal.read(cx).active_surface());
        publish_snapshot(&surface, cx);
        let confirming = |cx: &mut VisualTestContext| {
            cx.read(|cx| terminal.read(cx).keyboard_trading.confirming())
        };
        let release = |cx: &mut VisualTestContext, key: &'static str| {
            cx.simulate_event(gpui::KeyUpEvent {
                keystroke: gpui::Keystroke::parse(key).expect("key"),
            });
        };
        cx.update(|window, cx| {
            terminal
                .read(cx)
                .window
                .chrome_focus()
                .clone()
                .focus(window, cx);
        });
        cx.run_until_parked();

        cx.simulate_keystrokes("ctrl-shift-x");
        assert!(confirming(cx), "a shortcut works at once and asks first");
        cx.simulate_keystrokes("escape");
        assert!(!confirming(cx), "Escape cancels the confirmation");
        cx.simulate_keystrokes("ctrl-shift-x");
        assert!(
            !confirming(cx),
            "a key repeat of the held chord does not ask again"
        );
        release(cx, "x");
        cx.simulate_keystrokes("ctrl-shift-x");
        assert!(confirming(cx), "a new press asks again");
        cx.simulate_keystrokes("enter");
        assert!(!confirming(cx), "Enter confirms");
        release(cx, "enter");

        cx.update(|_, cx| {
            terminal.update(cx, |terminal, _| {
                terminal.chrome.preferences_mut().trading_shortcuts =
                    crate::desktop::chart_chrome::TradingShortcutMode::OneClick;
            });
        });
        cx.simulate_keystrokes("ctrl-shift-x");
        assert!(!confirming(cx), "one-click trading sends without asking");
        release(cx, "x");
    }

    fn order_book_demands(requests: &mpsc::Receiver<MarketWorkerCommand>) -> Vec<OrderBookDetail> {
        requests
            .try_iter()
            .filter_map(|command| match command {
                MarketWorkerCommand::OrderBook(detail) => Some(detail),
                _ => None,
            })
            .collect()
    }

    #[gpui::test]
    fn queue_column_holds_order_levels_only_while_the_docked_book_shows_it(
        cx: &mut TestAppContext,
    ) {
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let (surface, requests, _publications, cx) = harness_with(
            cx,
            aeris_desktop::test_support::fixture_futures_contract("MNQ"),
        );
        order_book_demands(&requests);
        cx.update(|_, cx| {
            surface.update(cx, |surface, cx| {
                surface.set_side_panel_visible(SidePanel::OrderBook, true, cx);
                surface.toggle_order_book_column(OrderBookColumn::Queue, cx);
            });
        });
        cx.run_until_parked();
        assert_eq!(
            order_book_demands(&requests),
            vec![OrderBookDetail::Depth, OrderBookDetail::OrderQueues],
            "the docked book opens depth and its queue column adds order levels"
        );

        cx.update(|_, cx| {
            surface.update(cx, |surface, cx| {
                surface.toggle_order_book_column(OrderBookColumn::Queue, cx);
            });
        });
        cx.run_until_parked();
        assert_eq!(
            order_book_demands(&requests),
            vec![OrderBookDetail::Depth],
            "hiding the queue keeps the book's depth and releases its order levels"
        );

        cx.update(|_, cx| {
            surface.update(cx, |surface, cx| {
                surface.toggle_order_book_column(OrderBookColumn::Queue, cx);
                surface.set_side_panel_visible(SidePanel::OrderBook, false, cx);
            });
        });
        cx.run_until_parked();
        assert_eq!(
            order_book_demands(&requests),
            vec![OrderBookDetail::OrderQueues, OrderBookDetail::Hidden],
            "closing the docked book releases everything it held"
        );
    }

    #[gpui::test]
    fn queue_column_is_not_offered_by_a_price_level_provider(cx: &mut TestAppContext) {
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let (surface, requests, _publications, cx) = harness(cx);
        order_book_demands(&requests);
        cx.update(|_, cx| {
            surface.update(cx, |surface, cx| {
                surface.set_side_panel_visible(SidePanel::OrderBook, true, cx);
                surface.toggle_order_book_column(OrderBookColumn::Queue, cx);
            });
        });
        cx.run_until_parked();
        assert_eq!(
            order_book_demands(&requests),
            vec![OrderBookDetail::Depth],
            "a provider without order levels is never asked for them"
        );
        cx.read(|cx| {
            let columns = surface.read(cx).order_book.read(cx).columns();
            assert!(!columns.is_offered(OrderBookColumn::Queue));
            assert!(!columns.is_visible(OrderBookColumn::Queue));
        });
    }

    fn chart_volume(
        surface: &Entity<WorkspaceSurface>,
        cx: &VisualTestContext,
    ) -> Option<VolumeSettings> {
        cx.read(|cx| {
            surface
                .read(cx)
                .chart
                .as_ref()
                .and_then(|chart| chart.read(cx).volume_settings())
        })
    }

    fn volume_length_input(
        surface: &Entity<WorkspaceSurface>,
        cx: &VisualTestContext,
    ) -> Entity<InputState> {
        cx.read(|cx| {
            surface
                .read(cx)
                .volume_dialog()
                .expect("volume dialog is open")
                .average_length
                .clone()
        })
    }

    fn open_volume_dialog_on_a_volume_chart(
        surface: &Entity<WorkspaceSurface>,
        cx: &mut VisualTestContext,
    ) {
        cx.update(|window, cx| {
            surface.update(cx, |surface, cx| {
                let chart = cx.new(|_| AerisChartView::new());
                chart.update(cx, |chart, _| {
                    chart
                        .add_indicator(ChartIndicator::Volume)
                        .expect("volume is available");
                });
                surface.chart = Some(chart);
                surface.open_volume_dialog(window, cx);
            });
        });
    }

    fn chart_indicator_kinds(
        surface: &Entity<WorkspaceSurface>,
        cx: &VisualTestContext,
    ) -> Vec<ChartIndicator> {
        cx.read(|cx| {
            surface.read(cx).chart.as_ref().map_or_default(|chart| {
                chart
                    .read(cx)
                    .indicator_states()
                    .into_iter()
                    .map(|state| state.indicator)
                    .collect()
            })
        })
    }

    #[gpui::test]
    fn an_indicator_template_replaces_every_indicator_as_one_undo_step(cx: &mut TestAppContext) {
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let (surface, _requests, _publications, cx) = harness(cx);
        let template = cx.update(|_, cx| {
            surface.update(cx, |surface, cx| {
                let chart = cx.new(|_| AerisChartView::new());
                chart.update(cx, |chart, _| {
                    chart.add_indicator(ChartIndicator::Volume).expect("volume");
                    chart
                        .add_indicator(ChartIndicator::VolumeProfile)
                        .expect("volume profile");
                });
                surface.chart = Some(chart);
                surface
                    .indicator_template("Scalping".to_string(), cx)
                    .expect("the chart has data")
            })
        });
        assert_eq!(template.name, "Scalping");
        assert!(template.order_flow.is_some(), "order flow is captured too");
        cx.update(|_, cx| {
            surface.update(cx, |surface, cx| {
                surface.clear_indicators(cx);
                let chart = surface.chart.clone().expect("chart");
                chart.update(cx, |chart, _| {
                    chart
                        .add_indicator(ChartIndicator::VolumeProfile)
                        .expect("volume profile");
                });
                let settings = OrderFlowSettings {
                    display_mode: aeris_chart_integration::FootprintDisplayMode::DeltaProfile,
                    ..surface.chart_order_flow_settings(cx).expect("settings")
                };
                surface.set_chart_order_flow_settings(settings, cx);
                assert!(surface.apply_indicator_template(&template, cx));
            });
        });
        assert_eq!(
            chart_indicator_kinds(&surface, cx),
            [ChartIndicator::Volume, ChartIndicator::VolumeProfile],
            "the template's indicators replace the chart's"
        );
        cx.read(|cx| {
            assert_eq!(
                surface
                    .read(cx)
                    .chart_order_flow_settings(cx)
                    .map(|settings| settings.display_mode),
                Some(aeris_chart_integration::FootprintDisplayMode::DeltaProfile),
                "the chart keeps its footprint presentation"
            );
        });
        cx.update(|_, cx| {
            let chart = surface.read(cx).chart.clone().expect("chart");
            chart.update(cx, |chart, cx| assert!(chart.undo(cx)));
        });
        assert_eq!(
            chart_indicator_kinds(&surface, cx),
            [ChartIndicator::VolumeProfile],
            "one undo brings back the indicators the template replaced"
        );
    }
    fn preview_invalid_volume_length(
        surface: &Entity<WorkspaceSurface>,
        cx: &mut VisualTestContext,
    ) {
        let input = volume_length_input(surface, cx);
        cx.read(|cx| {
            let dialog = surface.read(cx).volume_dialog().expect("dialog");
            assert_eq!(dialog.draft, VolumeSettings::default());
            assert!(!dialog.draft.average.enabled, "the average starts off");
            assert_eq!(input.read(cx).value(), "20");
        });

        cx.update(|window, cx| {
            surface.update(cx, |surface, cx| {
                surface.set_volume_dialog_average_enabled(true, cx);
                surface.toggle_volume_dialog_color_picker(VolumeColorTarget::Up, window, cx);
                surface.set_volume_dialog_color(VolumeColorTarget::Up, "not a color", cx);
                let dialog = surface.volume_dialog().expect("dialog");
                assert!(
                    dialog
                        .color_picker
                        .as_ref()
                        .is_some_and(|picker| picker.error.is_some()),
                    "an invalid color is reported in its picker"
                );
                assert_eq!(dialog.draft.up_color, None);
                surface.set_volume_dialog_color(VolumeColorTarget::Up, "#123456", cx);
                surface.persistence.discard_dirty();
            });
            input.update(cx, |input, cx| input.replace_all("0", window, cx));
            surface.update(cx, WorkspaceSurface::apply_volume_dialog);
        });
    }

    #[gpui::test]
    fn volume_dialog_keeps_the_last_valid_preview_while_a_length_is_invalid(
        cx: &mut TestAppContext,
    ) {
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let (surface, _requests, _publications, cx) = harness(cx);
        cx.update(|window, cx| {
            surface.update(cx, |surface, cx| {
                surface.chart = Some(cx.new(|_| AerisChartView::new()));
                surface.open_volume_dialog(window, cx);
                assert!(surface.volume_dialog().is_none());
            });
        });
        open_volume_dialog_on_a_volume_chart(&surface, cx);
        assert!(cx.debug_bounds("volume_dialog").is_some());
        preview_invalid_volume_length(&surface, cx);
        let previewed = VolumeSettings {
            up_color: Some("#123456".to_string()),
            average: VolumeAverageSettings {
                enabled: true,
                ..VolumeAverageSettings::default()
            },
            ..VolumeSettings::default()
        };
        cx.read(|cx| {
            let surface = surface.read(cx);
            let dialog = surface.volume_dialog().expect("dialog stays open");
            assert!(
                dialog
                    .message
                    .as_deref()
                    .is_some_and(|message| message.contains("1 to 500")),
                "an invalid length keeps the dialog open: {:?}",
                dialog.message
            );
            assert!(
                dialog
                    .color_picker
                    .as_ref()
                    .is_some_and(|picker| picker.error.is_none())
            );
            assert!(!surface.persistence.is_dirty());
        });
        assert!(
            cx.debug_bounds("volume_dialog").is_some(),
            "the enabled average renders its settings and the open picker"
        );
        assert_eq!(
            chart_volume(&surface, cx),
            Some(previewed),
            "the chart keeps the last valid edits while the typed length is unusable"
        );

        cx.update(|_, cx| surface.update(cx, WorkspaceSurface::close_volume_dialog));
        assert_eq!(
            chart_volume(&surface, cx),
            Some(VolumeSettings::default()),
            "Cancel restores the settings the dialog opened with"
        );
    }

    #[gpui::test]
    fn volume_dialog_previews_edits_and_cancel_restores_the_opened_settings(
        cx: &mut TestAppContext,
    ) {
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let (surface, _requests, _publications, cx) = harness(cx);
        open_volume_dialog_on_a_volume_chart(&surface, cx);
        let input = volume_length_input(&surface, cx);
        cx.update(|window, cx| {
            surface.update(cx, |surface, cx| {
                surface.set_volume_dialog_average_enabled(true, cx);
                surface.set_volume_dialog_average_kind(VolumeAverageKind::Exponential, cx);
                surface.set_volume_dialog_placement(VolumePlacement::PricePane, cx);
                surface.set_volume_dialog_color(VolumeColorTarget::Up, "#123456", cx);
                surface.set_volume_dialog_color(VolumeColorTarget::Average, "#ff9800", cx);
                surface.persistence.discard_dirty();
            });
            input.update(cx, |input, cx| input.replace_all(" 50 ", window, cx));
        });
        let applied = VolumeSettings {
            up_color: Some("#123456".to_string()),
            down_color: None,
            average: VolumeAverageSettings {
                enabled: true,
                kind: VolumeAverageKind::Exponential,
                length: 50,
                color: Some("#FF9800".to_string()),
            },
            placement: VolumePlacement::PricePane,
        };
        assert_eq!(
            chart_volume(&surface, cx),
            Some(applied.clone()),
            "every edit, including the typed length, shows before Apply"
        );
        cx.read(|cx| assert!(surface.read(cx).persistence.is_dirty()));
        cx.update(|_, cx| surface.update(cx, WorkspaceSurface::apply_volume_dialog));
        cx.read(|cx| assert!(surface.read(cx).volume_dialog().is_none()));
        assert!(cx.debug_bounds("volume_dialog").is_none());
        assert_eq!(chart_volume(&surface, cx), Some(applied.clone()));

        cx.update(|window, cx| {
            surface.update(cx, |surface, cx| {
                surface.open_volume_dialog(window, cx);
                assert_eq!(
                    surface.volume_dialog().map(|dialog| &dialog.draft),
                    Some(&applied)
                );
                surface.reset_volume_dialog(window, cx);
                assert_eq!(
                    surface.volume_dialog().map(|dialog| &dialog.draft),
                    Some(&VolumeSettings::default())
                );
            });
        });
        let input = volume_length_input(&surface, cx);
        cx.read(|cx| assert_eq!(input.read(cx).value(), "20"));
        assert_eq!(
            chart_volume(&surface, cx),
            Some(VolumeSettings::default()),
            "the reset shows on the chart at once"
        );
        cx.update(|_, cx| surface.update(cx, WorkspaceSurface::close_volume_dialog));
        assert_eq!(
            chart_volume(&surface, cx),
            Some(applied),
            "Cancel restores the settings the dialog opened with"
        );
    }

    fn update_terminal<R>(
        terminal: &Entity<TerminalApp>,
        cx: &mut VisualTestContext,
        update: impl FnOnce(&mut TerminalApp, &mut Window, &mut Context<TerminalApp>) -> R,
    ) -> R {
        cx.update(|window, cx| terminal.update(cx, |terminal, cx| update(terminal, window, cx)))
    }

    /// Turns autosave off for the layout of the tab at `index` and saves a different version
    /// of it, so the tab has unsaved changes. Returns the saved version.
    fn make_layout_unsaved(
        terminal: &Entity<TerminalApp>,
        index: usize,
        cx: &mut VisualTestContext,
    ) -> WorkspaceTabState {
        update_terminal(terminal, cx, |terminal, _, _| {
            let layout_id = terminal.tabs[index].saved_layout_id;
            let library = terminal.saved.layouts_mut();
            library
                .set_autosave(layout_id, false)
                .expect("manual layout");
            let mut saved = library
                .get(layout_id)
                .and_then(|layout| layout.tab.clone())
                .expect("saved arrangement");
            saved.panes[0].interval = "1d".to_string();
            library
                .save(layout_id, &saved, Vec::new(), 1)
                .expect("saved version");
            library
                .get(layout_id)
                .and_then(|layout| layout.tab.clone())
                .expect("saved arrangement")
        })
    }

    fn tab_layouts(
        terminal: &Entity<TerminalApp>,
        cx: &mut VisualTestContext,
    ) -> Vec<(u64, String)> {
        cx.read(|cx| {
            terminal
                .read(cx)
                .tabs
                .iter()
                .map(|workspace| (workspace.saved_layout_id, workspace.label.clone()))
                .collect()
        })
    }

    fn focus_terminal_chrome(terminal: &Entity<TerminalApp>, cx: &mut VisualTestContext) {
        cx.update(|window, cx| {
            terminal
                .read(cx)
                .window
                .chrome_focus()
                .clone()
                .focus(window, cx);
        });
        cx.run_until_parked();
    }

    #[gpui::test]
    fn the_start_page_is_one_transient_tab_that_a_new_layout_replaces(cx: &mut TestAppContext) {
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let (terminal, _additions, cx) = tabbed_terminal_harness(cx);
        let page = |cx: &mut VisualTestContext| {
            cx.read(|cx| {
                let layouts = &terminal.read(cx).pages.layouts;
                (layouts.start_page_open(), layouts.start_page_shown())
            })
        };
        let tab_count = |cx: &mut VisualTestContext| cx.read(|cx| terminal.read(cx).tabs.len());
        focus_terminal_chrome(&terminal, cx);
        cx.simulate_keystrokes("ctrl-t");
        assert_eq!(page(cx), (true, true), "Ctrl+T shows the start page");
        update_terminal(&terminal, cx, TerminalApp::open_start_page);
        assert_eq!(page(cx), (true, true), "there is one placeholder");
        assert_eq!(tab_count(cx), 1, "the placeholder is not a workspace");
        assert!(!cx.update(|window, cx| terminal.read(cx).workspace_keyboard_focused(window, cx)));

        let first = cx.read(|cx| terminal.read(cx).tabs[0].id);
        update_terminal(&terminal, cx, |terminal, window, cx| {
            terminal.select_workspace_id(first, window, cx);
        });
        assert_eq!(
            page(cx),
            (true, false),
            "a workspace tab hides the placeholder"
        );
        update_terminal(&terminal, cx, TerminalApp::open_start_page);
        assert_eq!(page(cx), (true, true), "the placeholder shows again");

        update_terminal(&terminal, cx, TerminalApp::create_layout_from_start_page);
        assert_eq!(
            page(cx),
            (false, false),
            "the new layout replaces the placeholder"
        );
        cx.read(|cx| {
            let terminal = terminal.read(cx);
            assert_eq!(terminal.notices.workspace_error(), None);
            assert_eq!(terminal.tabs.len(), 2);
            assert_eq!(terminal.tabs.active_index(), 1);
            let created = &terminal.tabs[1];
            assert!(
                created
                    .label
                    .starts_with(layout_library::untitled_layout_name())
            );
            assert_eq!(
                terminal
                    .saved
                    .layouts()
                    .get(created.saved_layout_id)
                    .map(|layout| layout.name.as_str()),
                Some(created.label.as_str())
            );
        });

        update_terminal(&terminal, cx, TerminalApp::open_start_page);
        update_terminal(&terminal, cx, TerminalApp::close_start_page);
        assert_eq!(page(cx), (false, false));
        assert_eq!(
            tab_count(cx),
            2,
            "closing the placeholder closes no workspace"
        );
    }

    #[gpui::test]
    fn chart_screener_and_new_tab_share_width_after_resizing(cx: &mut TestAppContext) {
        use super::super::market_screener::AppView;
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let (terminal, _additions, cx) = tabbed_terminal_harness(cx);
        cx.run_until_parked();
        let viewport = cx.debug_bounds("workspace_tab_viewport").expect("strip");
        let only = cx.debug_bounds("workspace_tab_0").expect("only tab");
        assert!(viewport.right() - only.right() >= px(15.0));
        update_terminal(&terminal, cx, TerminalApp::open_start_page);
        update_terminal(&terminal, cx, |terminal, window, cx| {
            terminal.create_page_from_start(AppView::Screener, window, cx);
        });
        update_terminal(&terminal, cx, TerminalApp::open_start_page);
        for width in [1440.0, 800.0, 1440.0] {
            cx.simulate_resize(gpui::size(px(width), px(800.0)));
            cx.run_until_parked();
            let first = cx.debug_bounds("workspace_tab_0").expect("chart tab");
            let second = cx.debug_bounds("workspace_tab_1").expect("screener tab");
            let placeholder = cx.debug_bounds("start_page_tab").expect("new tab");
            let viewport = cx.debug_bounds("workspace_tab_viewport").expect("strip");
            assert!(
                viewport.right() - placeholder.right() >= px(15.0),
                "window {width}, viewport {viewport:?}, new tab {placeholder:?}, first {first:?}"
            );
            assert!(first.right() <= second.left() && second.right() <= placeholder.left());
            assert!(
                first.size.width >= px(super::super::terminal_view::WORKSPACE_TAB_MIN_WIDTH)
                    && first.size.width <= px(super::super::terminal_view::WORKSPACE_TAB_MAX_WIDTH)
            );
            assert!(
                placeholder.size.width < px(160.0),
                "compact new-tab placeholder should fit its label: {placeholder:?}"
            );
        }
    }

    #[gpui::test]
    fn new_tab_screener_preserves_the_previous_workspace(cx: &mut TestAppContext) {
        use super::super::market_screener::AppView;
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let (terminal, _additions, cx) = tabbed_terminal_harness(cx);
        let first = cx.read(|cx| terminal.read(cx).tabs.active().id);
        update_terminal(&terminal, cx, TerminalApp::open_start_page);
        update_terminal(&terminal, cx, |terminal, window, cx| {
            terminal.create_page_from_start(AppView::Screener, window, cx);
        });
        cx.read(|cx| {
            let app = terminal.read(cx);
            assert_eq!(app.tabs.len(), 2);
            assert_eq!(app.tabs[0].id, first);
            assert_eq!(app.pages.view, AppView::Screener);
            assert!(!app.start_page_shown());
        });
    }

    #[gpui::test]
    fn each_workspace_tab_returns_to_the_page_it_was_left_on(cx: &mut TestAppContext) {
        use super::super::market_screener::AppView;
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let (terminal, _additions, cx) = tabbed_terminal_harness(cx);
        update_terminal(&terminal, cx, TerminalApp::open_start_page);
        update_terminal(&terminal, cx, TerminalApp::create_layout_from_start_page);
        let (first, second) = cx.read(|cx| {
            let tabs = &terminal.read(cx).tabs;
            assert_eq!(tabs.len(), 2);
            (tabs[0].id, tabs[1].id)
        });
        let shown = |cx: &mut VisualTestContext| cx.read(|cx| terminal.read(cx).pages.view);
        update_terminal(&terminal, cx, |terminal, window, cx| {
            terminal.show_app_view(AppView::Screener, window, cx);
        });
        assert_eq!(shown(cx), AppView::Screener);

        update_terminal(&terminal, cx, |terminal, window, cx| {
            terminal.select_workspace_id(first, window, cx);
        });
        assert_eq!(
            shown(cx),
            AppView::Terminal,
            "a tab never shown on another page opens the terminal"
        );
        update_terminal(&terminal, cx, |terminal, window, cx| {
            terminal.select_workspace_id(second, window, cx);
        });
        assert_eq!(
            shown(cx),
            AppView::Screener,
            "the tab left on Screener returns to Screener"
        );

        update_terminal(&terminal, cx, TerminalApp::open_start_page);
        update_terminal(&terminal, cx, |terminal, window, cx| {
            terminal.select_workspace_id(second, window, cx);
        });
        assert_eq!(
            shown(cx),
            AppView::Screener,
            "leaving the start page restores the tab's page"
        );
    }

    #[gpui::test]
    fn hiding_drawings_reaches_every_pane_of_every_tab_and_arming_a_tool_shows_them(
        cx: &mut TestAppContext,
    ) {
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let (terminal, _additions, cx) = tabbed_terminal_harness(cx);
        let first = cx.read(|cx| terminal.read(cx).active_surface());
        publish_snapshot(&first, cx);
        let hidden = |surface: &Entity<WorkspaceSurface>, cx: &mut VisualTestContext| {
            cx.read(|cx| !surface.read(cx).chart_drawings_shown(cx))
        };
        let saved_hidden = |cx: &mut VisualTestContext| {
            cx.read(|cx| {
                terminal
                    .read(cx)
                    .chrome
                    .preferences()
                    .to_workspace_chrome()
                    .drawings_hidden
            })
        };
        assert!(!hidden(&first, cx), "drawings start shown");

        update_terminal(&terminal, cx, |terminal, _, cx| {
            terminal.toggle_drawings_hidden(cx);
        });
        assert!(hidden(&first, cx));
        assert!(
            saved_hidden(cx),
            "the choice is saved with the workspace chrome"
        );

        update_terminal(&terminal, cx, |terminal, window, cx| {
            terminal.add_workspace("Second", window, cx)
        })
        .expect("a second tab");
        let second = cx.read(|cx| terminal.read(cx).active_surface());
        let snapshot = aeris_chart_integration::feed::EmbeddedReplaySource
            .load_snapshot(aeris_chart_integration::feed::LoadEmbeddedReplay { bar_count: 8 })
            .expect("embedded replay");
        cx.update(|_, cx| {
            second.update(cx, |surface, cx| {
                surface.install_snapshot_chart(&snapshot, cx);
            });
        });
        assert!(
            hidden(&second, cx),
            "a chart opened in a new tab adopts the hidden drawings"
        );

        update_terminal(&terminal, cx, |terminal, _, cx| {
            terminal.select_drawing_tool_on_active_workspace(
                DrawingToolChoice::Kind(ChartDrawingKind::HorizontalLine),
                cx,
            );
        });
        assert!(
            !hidden(&second, cx),
            "arming a tool shows the drawings it draws among"
        );
        assert!(!hidden(&first, cx), "the other tab shows its drawings too");
        assert!(!saved_hidden(cx));
    }

    struct SplitChartFixture {
        terminal: Entity<TerminalApp>,
        first: Entity<WorkspaceSurface>,
        second: Entity<WorkspaceSurface>,
        _additions: engine_market_worker::UnstartedWorkspaceAdditions,
        _publications: aeris_desktop::market_worker::MarketProjectionSender,
        _requests: mpsc::Receiver<MarketWorkerCommand>,
    }

    fn split_chart_fixture(cx: &mut TestAppContext) -> (SplitChartFixture, &mut VisualTestContext) {
        let lifecycle = DesktopLifecycle::new_for_test();
        let (factory, additions) =
            engine_market_worker::WorkspaceMarketFactory::unstarted(lifecycle.market().clone());
        let product = local_state::fixture_workspace().watchlist_entries[0]
            .instrument
            .clone()
            .expect("default instrument");
        let (publications, messages) = market_projection_channel(NonZeroUsize::MIN);
        let (terminal, requests, cx) =
            terminal_harness_with_requests(cx, lifecycle, Some(factory), product, messages);
        let first = cx.read(|cx| terminal.read(cx).active_surface());
        update_terminal(&terminal, cx, |terminal, window, cx| {
            terminal.split_pane_horizontal(&SplitPaneHorizontal, window, cx);
        });
        let second = cx.read(|cx| terminal.read(cx).active_surface());
        assert_ne!(
            first.entity_id(),
            second.entity_id(),
            "the tab has two charts"
        );
        (
            SplitChartFixture {
                terminal,
                first,
                second,
                _additions: additions,
                _publications: publications,
                _requests: requests,
            },
            cx,
        )
    }

    // Route real pointer events directly to each chart without desktop overlays.
    struct Plot(Entity<AerisChartView>);
    impl Render for Plot {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(self.0.clone())
        }
    }
    fn click_chart(pane: &Entity<WorkspaceSurface>, cx: &mut VisualTestContext) {
        let chart = cx.read(|cx| pane.read(cx).chart.clone().expect("mounted chart"));
        cx.update(|window, cx| window.replace_root(cx, |_, _| Plot(chart)));
        cx.run_until_parked();
        let hit = point(px(250.0), px(210.0));
        cx.simulate_mouse_move(hit, None, gpui::Modifiers::none());
        cx.simulate_click(hit, gpui::Modifiers::none());
        cx.run_until_parked();
    }

    #[gpui::test]
    fn drawing_exit_reaches_every_pane(cx: &mut TestAppContext) {
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let (fixture, cx) = split_chart_fixture(cx);
        let terminal = &fixture.terminal;
        cx.simulate_resize(gpui::size(px(1280.0), px(800.0)));
        publish_snapshot(&fixture.first, cx);
        publish_snapshot(&fixture.second, cx);
        let select = |choice, cx: &mut VisualTestContext| {
            update_terminal(terminal, cx, |app, _, cx| {
                app.select_drawing_tool_on_active_workspace(choice, cx);
            });
            cx.run_until_parked();
        };
        let check = |pane: &Entity<WorkspaceSurface>, count, tool, cx: &mut VisualTestContext| {
            cx.read(|cx| {
                let surface = pane.read(cx);
                let chart = surface.chart.as_ref().expect("mounted chart").read(cx);
                assert_eq!(chart.drawing_count(), count);
                assert_eq!(chart.drawing_tool(), tool);
                assert_eq!(
                    terminal.read(cx).chrome.tool_menu().armed,
                    tool.map_or(DrawingToolChoice::Cursor, DrawingToolChoice::Kind)
                );
            });
        };
        let line = ChartDrawingKind::HorizontalLine;
        select(DrawingToolChoice::Kind(line), cx);
        check(&fixture.second, 0, Some(line), cx);
        click_chart(&fixture.first, cx);
        check(&fixture.first, 1, None, cx);
        click_chart(&fixture.second, cx);
        check(&fixture.second, 0, None, cx);
        for escape in [true, false] {
            select(DrawingToolChoice::Kind(ChartDrawingKind::TrendLine), cx);
            click_chart(&fixture.first, cx);
            check(&fixture.first, 1, Some(ChartDrawingKind::TrendLine), cx);
            if escape {
                cx.simulate_keystrokes("escape");
                cx.run_until_parked();
            } else {
                select(DrawingToolChoice::Cursor, cx);
            }
            check(&fixture.first, 1, None, cx);
            check(&fixture.second, 0, None, cx);
        }
        select(DrawingToolChoice::Kind(line), cx);
        let id = cx.read(|cx| terminal.read(cx).tabs.active().id);
        update_terminal(terminal, cx, |app, window, cx| {
            app.add_workspace("Second", window, cx)
        })
        .expect("second layout");
        let other = cx.read(|cx| terminal.read(cx).active_surface());
        publish_snapshot(&other, cx);
        click_chart(&other, cx);
        check(&other, 0, None, cx);
        check(&fixture.first, 1, None, cx);
        select(DrawingToolChoice::Kind(line), cx);
        update_terminal(terminal, cx, |app, window, cx| {
            app.select_workspace_id(id, window, cx);
        });
        cx.run_until_parked();
        click_chart(&fixture.second, cx);
        check(&fixture.second, 0, None, cx);
        check(&other, 0, None, cx);
    }

    fn chart_range(
        surface: &Entity<WorkspaceSurface>,
        cx: &mut VisualTestContext,
    ) -> Option<(i64, i64)> {
        cx.read(|cx| {
            surface
                .read(cx)
                .chart
                .as_ref()
                .and_then(|chart| chart.read(cx).visible_time_range_unix_nanos())
        })
    }

    #[gpui::test]
    fn the_layout_menu_syncs_each_change_between_the_tabs_charts_on_its_own(
        cx: &mut TestAppContext,
    ) {
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let (fixture, cx) = split_chart_fixture(cx);
        let SplitChartFixture {
            terminal,
            first,
            second,
            ..
        } = fixture;
        let followed = |cx: &mut VisualTestContext| {
            cx.read(|cx| second.read(cx).chart_pane_controller.pending_interval())
        };
        let choose = |interval: ChartInterval, cx: &mut VisualTestContext| {
            cx.update(|_, cx| {
                first.update(cx, |surface, cx| {
                    assert!(surface.select_interval(interval, cx));
                });
            });
            update_terminal(&terminal, cx, |terminal, _, cx| {
                terminal.synchronize_linked_charts(cx);
            });
        };
        let saved_sync = |cx: &mut VisualTestContext| {
            cx.read(|cx| workspace_tab_state(terminal.read(cx).tabs.active(), cx).chart_sync)
        };

        choose(ChartInterval::Minute5, cx);
        assert_eq!(
            followed(cx),
            None,
            "nothing is synced until the user turns it on"
        );

        update_terminal(&terminal, cx, |terminal, _, cx| {
            terminal.toggle_active_chart_sync(chart_sync::ChartSyncKind::Timeframe, cx);
        });
        assert_eq!(
            saved_sync(cx),
            Some(0b0010),
            "the tab saves only the timeframe switch"
        );
        choose(ChartInterval::Minute15, cx);
        assert_eq!(
            followed(cx),
            Some(ChartInterval::Minute15),
            "the other chart follows the timeframe"
        );

        update_terminal(&terminal, cx, |terminal, _, cx| {
            terminal.toggle_active_chart_sync(chart_sync::ChartSyncKind::Timeframe, cx);
        });
        assert_eq!(saved_sync(cx), Some(0));
        choose(ChartInterval::Minute5, cx);
        assert_eq!(
            followed(cx),
            Some(ChartInterval::Minute15),
            "turning timeframe sync off stops following"
        );
    }

    #[gpui::test]
    fn time_sync_relays_a_change_from_every_pane_of_the_tab(cx: &mut TestAppContext) {
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let (fixture, cx) = split_chart_fixture(cx);
        let SplitChartFixture {
            terminal,
            first,
            second,
            ..
        } = fixture;
        let snapshot = aeris_chart_integration::feed::EmbeddedReplaySource
            .load_snapshot(aeris_chart_integration::feed::LoadEmbeddedReplay { bar_count: 64 })
            .expect("embedded replay");
        for surface in [&first, &second] {
            cx.update(|_, cx| {
                surface.update(cx, |surface, cx| {
                    surface.install_snapshot_chart(&snapshot, cx);
                });
            });
        }
        update_terminal(&terminal, cx, |terminal, _, cx| {
            terminal.toggle_active_chart_sync(chart_sync::ChartSyncKind::Time, cx);
            terminal.synchronize_linked_charts(cx);
        });

        let first_bar = chart_range(&first, cx).expect("the chart shows a range").0 / 1_000_000_000;
        let minute = |bar: i64| first_bar + bar * 60;
        let seconds = |at: i64| f64::from(u32::try_from(at).expect("a 2025 time fits"));
        // Every chart engine names itself "local" and counts its own revisions, as a pane's
        // user input publishes them.
        let publish = |surface: &Entity<WorkspaceSurface>,
                       revision: u64,
                       (from, to): (i64, i64),
                       cx: &mut VisualTestContext| {
            cx.update(|_, cx| {
                surface.update(cx, |surface, _| {
                    surface
                        .sync_outbox
                        .events
                        .push_back(aeris_chart_integration::ChartSyncEvent {
                            source: "local".to_string(),
                            revision,
                            kind: aeris_chart_integration::ChartSyncEventKind::VisibleTimeRange {
                                range: aeris_chart_integration::VisibleTimeRangeSync {
                                    from: seconds(from),
                                    to: seconds(to),
                                },
                            },
                        });
                });
            });
            update_terminal(&terminal, cx, |terminal, _, cx| {
                terminal.synchronize_linked_charts(cx);
            });
        };
        let nanos = |(from, to): (i64, i64)| Some((from * 1_000_000_000, to * 1_000_000_000));

        let from_first = (minute(10), minute(30));
        publish(&first, 5, from_first, cx);
        assert_eq!(
            chart_range(&second, cx),
            nanos(from_first),
            "the second chart follows the first"
        );
        let from_second = (minute(4), minute(20));
        publish(&second, 1, from_second, cx);
        assert_eq!(
            chart_range(&first, cx),
            nanos(from_second),
            "the first chart follows the second although its revision is lower"
        );
    }

    #[gpui::test]
    fn time_sync_aligns_the_panes_with_the_active_window_when_bars_load_or_sync_turns_on(
        cx: &mut TestAppContext,
    ) {
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let (fixture, cx) = split_chart_fixture(cx);
        let SplitChartFixture {
            terminal,
            first,
            second: active,
            ..
        } = fixture;
        update_terminal(&terminal, cx, |terminal, _, cx| {
            terminal.toggle_active_chart_sync(chart_sync::ChartSyncKind::Time, cx);
        });
        let snapshot = aeris_chart_integration::feed::EmbeddedReplaySource
            .load_snapshot(aeris_chart_integration::feed::LoadEmbeddedReplay { bar_count: 64 })
            .expect("embedded replay");
        let install = |surface: &Entity<WorkspaceSurface>, cx: &mut VisualTestContext| {
            cx.update(|_, cx| {
                surface.update(cx, |surface, cx| {
                    surface.install_snapshot_chart(&snapshot, cx);
                });
            });
        };
        install(&first, cx);
        let range = chart_range;
        let first_bar = range(&first, cx).expect("the chart shows a range").0 / 1_000_000_000;
        // Moves a chart's window without publishing it, ending past the newest bar so the
        // window carries future whitespace.
        let show = |surface: &Entity<WorkspaceSurface>, range, cx: &mut VisualTestContext| {
            show_chart_range(surface, first_bar, range, cx);
        };
        // The first pass queues the active window; the chart hands it to its pane between
        // passes, and the second relays it.
        let relay = |cx: &mut VisualTestContext| {
            for _ in 0..2 {
                update_terminal(&terminal, cx, |terminal, _, cx| {
                    terminal.synchronize_linked_charts(cx);
                });
            }
        };

        show(&first, (10, 30), cx);
        install(&active, cx);
        relay(cx);
        assert_eq!(
            range(&first, cx),
            range(&active, cx),
            "the panes start on the active window once their bars arrive"
        );

        update_terminal(&terminal, cx, |terminal, _, cx| {
            terminal.toggle_active_chart_sync(chart_sync::ChartSyncKind::Time, cx);
        });
        show(&active, (20, 75), cx);
        relay(cx);
        assert_ne!(
            range(&first, cx),
            range(&active, cx),
            "without time sync the panes keep their own windows"
        );
        update_terminal(&terminal, cx, |terminal, _, cx| {
            terminal.toggle_active_chart_sync(chart_sync::ChartSyncKind::Time, cx);
        });
        relay(cx);
        assert_eq!(
            range(&first, cx),
            range(&active, cx),
            "turning time sync on aligns the panes at once"
        );
    }

    fn show_chart_range(
        surface: &Entity<WorkspaceSurface>,
        first_bar: i64,
        (from, to): (i64, i64),
        cx: &mut VisualTestContext,
    ) {
        let seconds =
            |bar: i64| f64::from(u32::try_from(first_bar + bar * 60).expect("a 2025 time fits"));
        let kind = aeris_chart_integration::ChartSyncEventKind::VisibleTimeRange {
            range: aeris_chart_integration::VisibleTimeRangeSync {
                from: seconds(from),
                to: seconds(to),
            },
        };
        cx.update(|_, cx| {
            surface.update(cx, |surface, cx| {
                assert!(surface.apply_linked_chart_event(&kind, cx));
            });
        });
    }

    #[gpui::test]
    fn starring_a_timeframe_in_one_pane_reaches_every_tab_and_is_saved(cx: &mut TestAppContext) {
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let (terminal, _additions, cx) = tabbed_terminal_harness(cx);
        let first = cx.read(|cx| terminal.read(cx).active_surface());
        let star = |surface: &Entity<WorkspaceSurface>, cx: &mut VisualTestContext| {
            cx.update(|_, cx| {
                surface.update(cx, |_, cx| {
                    cx.emit(TimeframeFavoriteToggledEvent(ChartInterval::Minute5));
                });
            });
        };
        let starred = |surface: &Entity<WorkspaceSurface>, cx: &mut VisualTestContext| {
            cx.read(|cx| {
                surface
                    .read(cx)
                    .chart_chrome
                    .timeframe_favorites
                    .contains(ChartInterval::Minute5)
            })
        };
        let saved = |cx: &mut VisualTestContext| {
            cx.read(|cx| {
                terminal
                    .read(cx)
                    .chrome
                    .preferences()
                    .to_workspace_chrome()
                    .timeframe_favorites
            })
        };
        update_terminal(&terminal, cx, |terminal, window, cx| {
            terminal.add_workspace("Second", window, cx)
        })
        .expect("a second tab");
        let second = cx.read(|cx| terminal.read(cx).active_surface());

        star(&second, cx);
        assert!(starred(&first, cx), "the other tab's pane shows the star");
        assert!(starred(&second, cx));
        assert_eq!(saved(cx), "5m", "the favorite is saved with the chrome");

        star(&first, cx);
        assert!(!starred(&first, cx) && !starred(&second, cx));
        assert_eq!(saved(cx), "");
    }

    #[gpui::test]
    fn an_indicator_template_saved_from_the_header_is_starred_applied_and_deleted(
        cx: &mut TestAppContext,
    ) {
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let (terminal, cx) = terminal_harness(cx);
        let surface = cx.read(|cx| terminal.read(cx).active_surface());
        publish_snapshot(&surface, cx);
        surface.update(cx, |surface, cx| {
            assert!(surface.add_indicator(ChartIndicator::Volume, cx));
        });
        let save = |name: &str, cx: &mut VisualTestContext| {
            update_terminal(&terminal, cx, |terminal, window, cx| {
                terminal.open_indicator_template_save_dialog(window, cx);
                let input = terminal
                    .pages
                    .indicator_templates
                    .save_input()
                    .expect("the save dialog is open")
                    .clone();
                input.update(cx, |input, cx| input.set_value(name, window, cx));
                terminal.save_indicator_template(window, cx);
            });
        };
        let names = |cx: &mut VisualTestContext| {
            cx.read(|cx| {
                indicator_templates_view::indicator_templates_in_menu_order(
                    terminal.read(cx).saved.indicator_templates(),
                )
                .into_iter()
                .map(|(_, template)| template.name.clone())
                .collect::<Vec<_>>()
            })
        };

        save("   ", cx);
        cx.read(|cx| {
            let ui = &terminal.read(cx).pages.indicator_templates;
            assert!(ui.modal_open(), "an empty name keeps the dialog open");
            assert!(ui.save_error().is_some(), "and says why");
        });
        save("Scalping", cx);
        save("Swing", cx);
        assert_eq!(names(cx), ["Scalping", "Swing"]);
        assert!(cx.read(|cx| !terminal.read(cx).pages.indicator_templates.modal_open()));

        update_terminal(&terminal, cx, |terminal, _, cx| {
            terminal.toggle_indicator_template_favorite(1, cx);
        });
        assert_eq!(
            names(cx),
            ["Swing", "Scalping"],
            "starred templates come first"
        );

        cx.update(|_, cx| surface.update(cx, WorkspaceSurface::clear_indicators));
        assert_eq!(chart_indicator_kinds(&surface, cx), []);
        update_terminal(&terminal, cx, |terminal, _, cx| {
            terminal.apply_indicator_template(0, cx);
        });
        assert_eq!(
            chart_indicator_kinds(&surface, cx),
            [ChartIndicator::Volume],
            "applying a template brings its indicators to the active chart"
        );

        update_terminal(&terminal, cx, |terminal, window, cx| {
            terminal.request_indicator_template_delete(0, cx);
            assert!(terminal.pages.indicator_templates.modal_open());
            terminal.delete_indicator_template(window, cx);
        });
        assert_eq!(names(cx), ["Swing"]);
    }

    #[gpui::test]
    fn starring_an_indicator_in_one_pane_reaches_every_tab_and_is_saved(cx: &mut TestAppContext) {
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let (terminal, _additions, cx) = tabbed_terminal_harness(cx);
        let first = cx.read(|cx| terminal.read(cx).active_surface());
        let star = |surface: &Entity<WorkspaceSurface>, cx: &mut VisualTestContext| {
            cx.update(|_, cx| {
                surface.update(cx, |_, cx| {
                    cx.emit(IndicatorFavoriteToggledEvent("sma"));
                });
            });
        };
        let starred = |surface: &Entity<WorkspaceSurface>, cx: &mut VisualTestContext| {
            cx.read(|cx| {
                surface
                    .read(cx)
                    .chart_chrome
                    .indicator_favorites
                    .contains("sma")
            })
        };
        let saved = |cx: &mut VisualTestContext| {
            cx.read(|cx| {
                terminal
                    .read(cx)
                    .chrome
                    .preferences()
                    .to_workspace_chrome()
                    .indicator_favorites
            })
        };
        update_terminal(&terminal, cx, |terminal, window, cx| {
            terminal.add_workspace("Second", window, cx)
        })
        .expect("a second tab");
        let second = cx.read(|cx| terminal.read(cx).active_surface());

        star(&second, cx);
        assert!(starred(&first, cx), "the other tab's pane shows the star");
        assert!(starred(&second, cx));
        assert_eq!(saved(cx), "sma", "the favorite is saved with the chrome");

        star(&first, cx);
        assert!(!starred(&first, cx) && !starred(&second, cx));
        assert_eq!(saved(cx), "");
    }
    fn pane_context_menu(
        terminal: &Entity<TerminalApp>,
        surface: &Entity<WorkspaceSurface>,
        cx: &mut VisualTestContext,
    ) -> ChartContextMenu {
        cx.read(|cx| {
            let workspace = terminal.read(cx).tabs.active();
            let pane = workspace
                .panes
                .iter()
                .find(|pane| pane.surface.entity_id() == surface.entity_id())
                .expect("first pane");
            ChartContextMenu {
                workspace_id: workspace.id,
                pane_id: pane.id,
                position: point(px(20.0), px(20.0)),
                kind: ChartContextKind::Pane,
                flyout: PriceAxisMenuFlyout::None,
                capture_flyout_open: false,
                copy_price: None,
                copy_feedback: None,
            }
        })
    }

    #[gpui::test]
    fn chart_settings_grip_moves_the_panel_and_hides_on_small_screens(cx: &mut TestAppContext) {
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let (terminal, cx) = terminal_harness(cx);
        cx.simulate_resize(gpui::size(px(1280.0), px(800.0)));
        let surface = cx.read(|cx| terminal.read(cx).active_surface());
        publish_snapshot(&surface, cx);
        let menu = pane_context_menu(&terminal, &surface, cx);
        update_terminal(&terminal, cx, |terminal, window, cx| {
            terminal.finish_chart_context_menu(menu, ChartContextAction::Settings, window, cx);
        });
        cx.run_until_parked();
        let grip = cx.debug_bounds("floating_panel_grip").expect("drag grip");
        assert_eq!(grip.size, gpui::size(px(40.0), px(20.0)));
        let hit = grip.center();
        let end = gpui::point(hit.x + px(60.0), hit.y);
        let button = gpui::MouseButton::Left;
        let modifiers = gpui::Modifiers::none();
        cx.simulate_mouse_move(hit, None, modifiers);
        cx.simulate_mouse_down(hit, button, modifiers);
        cx.simulate_mouse_move(gpui::point(hit.x + px(8.0), hit.y), Some(button), modifiers);
        cx.simulate_mouse_move(end, Some(button), modifiers);
        cx.simulate_mouse_up(end, button, modifiers);
        cx.run_until_parked();
        assert_eq!(
            cx.debug_bounds("floating_panel_grip")
                .expect("moved grip")
                .center(),
            end
        );
        cx.simulate_resize(gpui::size(px(600.0), px(800.0)));
        cx.run_until_parked();
        assert!(cx.debug_bounds("floating_panel_grip").is_none());
    }

    #[gpui::test]
    fn chart_settings_align_color_and_choice_pills_and_open_the_picker(cx: &mut TestAppContext) {
        use crate::desktop::{ChartColorSetting, ChartSettingsSection};

        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let (terminal, cx) = terminal_harness(cx);
        cx.simulate_resize(gpui::size(px(1280.0), px(800.0)));
        let surface = cx.read(|cx| terminal.read(cx).active_surface());
        publish_snapshot(&surface, cx);
        let menu = pane_context_menu(&terminal, &surface, cx);
        update_terminal(&terminal, cx, |terminal, window, cx| {
            terminal.finish_chart_context_menu(menu, ChartContextAction::Settings, window, cx);
            terminal.set_chart_settings_section(ChartSettingsSection::Canvas, cx);
        });
        cx.run_until_parked();
        let background = cx
            .debug_bounds("chart_color_Background")
            .expect("background");
        let style = cx
            .debug_bounds("chart_select_grid_style")
            .expect("grid style");
        assert_eq!(background.size, gpui::size(px(104.0), px(28.0)));
        assert_eq!(style.size, background.size);
        assert_eq!(style.origin.x, background.origin.x);
        cx.simulate_click(background.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        assert!(cx.read(|cx| {
            terminal
                .read(cx)
                .chart_menus
                .color_picker_shows(ChartColorSetting::Background)
        }));
    }

    #[gpui::test]
    fn chart_actions_align_the_price_capture_and_paired_splits(cx: &mut TestAppContext) {
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let (terminal, _additions, cx) = tabbed_terminal_harness(cx);
        let surface = cx.read(|cx| terminal.read(cx).active_surface());
        let mut menu = pane_context_menu(&terminal, &surface, cx);
        menu.copy_price = Some("123.45".into());
        menu.capture_flyout_open = true;
        update_terminal(&terminal, cx, |terminal, _, cx| {
            terminal.open_chart_context_menu(menu, cx);
        });
        cx.run_until_parked();
        let reset = cx
            .debug_bounds("chart_context_reset_view")
            .expect("reset view");
        let price = cx
            .debug_bounds("chart_context_copy_price")
            .expect("copy price");
        let capture = cx.debug_bounds("chart_context_capture").expect("capture");
        let left = cx
            .debug_bounds("chart_context_split_horizontal")
            .expect("side by side");
        let right = cx
            .debug_bounds("chart_context_split_vertical")
            .expect("stacked");
        let image = cx.debug_bounds("capture_chart_copy").expect("copy image");
        assert_eq!(price.size.height, px(24.0));
        assert_eq!(price.origin.y - reset.origin.y, px(26.0));
        assert_eq!(capture.origin.y - reset.origin.y, px(52.0));
        assert_eq!(left.size.height, px(28.0));
        assert_eq!(left.origin.y, right.origin.y);
        assert_eq!(right.origin.x - left.right(), px(4.0));
        assert_eq!(image.size.width, px(122.0));
        assert!(cx.debug_bounds("chart_context_close_pane").is_none());
        assert!(cx.debug_bounds("chart_context_remove_drawings").is_none());
    }

    #[gpui::test]
    fn show_hidden_drawings_is_offered_while_a_drawing_is_hidden_on_its_own(
        cx: &mut TestAppContext,
    ) {
        const ONE_HIDDEN: &str = r#"{"schema":"aeris_charts-drawings","schema_version":1,"drawings":[{"id":1,"kind":"horizontal_line","pane_index":0,"points":[{"logical":2.0,"price":100.0}]},{"id":2,"kind":"horizontal_line","pane_index":0,"points":[{"logical":4.0,"price":110.0}],"visible":false}]}"#;
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let (terminal, cx) = terminal_harness(cx);
        let surface = cx.read(|cx| terminal.read(cx).active_surface());
        publish_snapshot(&surface, cx);
        let menu = pane_context_menu(&terminal, &surface, cx);
        let offered = |cx: &mut VisualTestContext| {
            cx.read(|cx| {
                terminal.read(cx).context_menu_chart_object_flags(&menu, cx)
                    & ChartContextMenuState::HIDDEN_DRAWINGS
                    != 0
            })
        };
        let counts = |cx: &mut VisualTestContext| {
            cx.read(|cx| {
                let chart = surface.read(cx).chart.clone().expect("chart");
                let chart = chart.read(cx);
                (chart.drawing_count(), chart.hidden_drawing_count())
            })
        };
        assert!(
            !offered(cx),
            "a chart without drawings offers nothing to show"
        );
        cx.update(|_, cx| {
            surface.update(cx, |surface, cx| {
                let chart = surface.chart.clone().expect("chart");
                chart.update(cx, |chart, _| {
                    chart
                        .import_drawings_json(ONE_HIDDEN)
                        .expect("drawings import");
                });
            });
        });
        assert_eq!(counts(cx), (2, 1));
        assert!(offered(cx));

        update_terminal(&terminal, cx, |terminal, _, cx| {
            terminal.toggle_drawings_hidden(cx);
        });
        assert!(
            offered(cx),
            "a drawing hidden on its own stays offered while every drawing is hidden"
        );

        let action_menu = menu.clone();
        update_terminal(&terminal, cx, |terminal, window, cx| {
            terminal.finish_chart_context_menu(
                action_menu,
                ChartContextAction::ShowHiddenDrawings,
                window,
                cx,
            );
        });
        assert_eq!(
            counts(cx),
            (2, 0),
            "every drawing is shown on its own again"
        );
        assert!(!offered(cx));
        assert!(
            cx.read(|cx| surface.read(cx).chart_drawings_shown(cx)),
            "showing hidden drawings also shows every drawing"
        );
    }

    #[gpui::test]
    fn apply_to_all_charts_carries_the_footprint_settings_to_every_pane(cx: &mut TestAppContext) {
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let (fixture, cx) = split_chart_fixture(cx);
        let SplitChartFixture {
            terminal,
            first,
            second,
            ..
        } = fixture;
        publish_snapshot(&first, cx);
        publish_snapshot(&second, cx);
        let footprint = |surface: &Entity<WorkspaceSurface>, cx: &mut VisualTestContext| {
            cx.read(|cx| {
                surface
                    .read(cx)
                    .chart_order_flow_settings(cx)
                    .expect("the pane has a chart")
            })
        };
        let before = footprint(&second, cx);
        let menu = pane_context_menu(&terminal, &first, cx);
        update_terminal(&terminal, cx, |terminal, _, cx| {
            terminal.apply_chart_settings_action(
                &menu,
                ChartSettingsAction::ToggleFootprintHistory,
                cx,
            );
            terminal.apply_chart_settings_action(
                &menu,
                ChartSettingsAction::ToggleFootprintNakedPocs,
                cx,
            );
        });
        let chosen = footprint(&first, cx);
        assert_ne!(
            chosen.live_only, before.live_only,
            "the history switch flipped"
        );
        assert_eq!(
            footprint(&second, cx),
            before,
            "only the first chart changed"
        );

        update_terminal(&terminal, cx, |terminal, _, cx| {
            terminal.apply_chart_settings_to_all(&menu, cx);
        });
        assert_eq!(
            footprint(&second, cx),
            chosen,
            "every chart takes the footprint settings of the chart the panel was opened on"
        );
    }

    /// Adopts owner publications into the terminal's store until one satisfies `reached`,
    /// as the subscription bridge would.
    fn adopt_trading_until(
        terminal: &Entity<TerminalApp>,
        subscription: &aeris_trading_runtime::TradingSubscription,
        reached: impl Fn(&aeris_trading_runtime::WorkingSet) -> bool,
        cx: &mut VisualTestContext,
    ) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let update = subscription
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .expect("owner publication");
            let done = reached(&update.event.working_set);
            update_terminal(terminal, cx, |terminal, _, cx| {
                terminal.services.trading_store().update(cx, |store, cx| {
                    store.apply_test_publication(update);
                    cx.notify();
                });
            });
            if done {
                return;
            }
        }
    }

    fn open_owner_tab<'a>(
        cx: &'a mut TestAppContext,
        owner: &aeris_trading_runtime::TradingService,
        subscription: &aeris_trading_runtime::TradingSubscription,
        account: &aeris_trading::TradingAccountId,
        tab: accounts_panel::AccountsTab,
    ) -> (
        Entity<TerminalApp>,
        Entity<WorkspaceSurface>,
        &'a mut VisualTestContext,
    ) {
        let (terminal, cx) = terminal_harness_with_product(
            cx,
            DesktopLifecycle::new_for_test_with_trading(owner.clone()),
            None,
            aeris_desktop::test_support::fixture_public_crypto(),
        );
        adopt_trading_until(&terminal, subscription, |set| set.accounts.len() == 2, cx);
        let surface = cx.read(|cx| terminal.read(cx).active_surface());
        update_terminal(&terminal, cx, |_, _, cx| {
            surface.update(cx, |surface, cx| {
                surface.select_trading_account(account.clone(), cx);
            });
        });
        open_accounts_tab(&terminal, &surface, tab, cx);
        (terminal, surface, cx)
    }

    fn save_copier_target(
        terminal: &Entity<TerminalApp>,
        surface: &Entity<WorkspaceSurface>,
        target: &aeris_trading::TradingAccountId,
        cx: &mut VisualTestContext,
    ) {
        update_terminal(terminal, cx, |_, window, cx| {
            surface.update(cx, |surface, cx| {
                surface.add_trade_copier_target(target.clone(), window, cx);
                let multiplier = surface
                    .trading_pnl
                    .trade_copier
                    .as_ref()
                    .and_then(|editor| editor.target_multiplier(target))
                    .cloned()
                    .expect("the added target row");
                multiplier.update(cx, |input, input_cx| input.set_value("2", window, input_cx));
                surface.save_trade_copier(window, cx);
                let editor = surface.trading_pnl.trade_copier.as_ref().expect("editor");
                assert!(
                    editor.is_saving(),
                    "the save holds the editor until its reply"
                );
            });
        });
    }

    #[gpui::test]
    fn the_trade_copier_tab_saves_its_draft_through_the_owner_and_drops_it_when_left(
        cx: &mut TestAppContext,
    ) {
        use aeris_trading_runtime::{TradeCopierConfig, TradeCopierTarget};
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let (owner, root, account, target, _, _) =
            trading_store::real_owner_fill_fixture_for("hyperliquid");
        let subscription = owner.subscribe().expect("owner subscription");
        let (terminal, surface, cx) = open_owner_tab(
            cx,
            &owner,
            &subscription,
            &account,
            accounts_panel::AccountsTab::TradeCopier,
        );
        cx.read(|cx| {
            let surface = surface.read(cx);
            let editor = surface.trading_pnl.trade_copier.as_ref();
            assert_eq!(
                editor.and_then(|editor| editor.source()),
                Some(&account),
                "the section opens on the practice account the pane trades on"
            );
        });

        save_copier_target(&terminal, &surface, &target, cx);
        cx.run_until_parked();
        adopt_trading_until(
            &terminal,
            &subscription,
            |set| !set.trade_copiers.is_empty(),
            cx,
        );
        cx.read(|cx| {
            let set = terminal
                .read(cx)
                .services
                .trading_store()
                .read(cx)
                .current();
            assert_eq!(
                set.map(|set| set.trade_copiers.clone()),
                Some(vec![TradeCopierConfig {
                    source_account_id: account.clone(),
                    revision: 1,
                    enabled: true,
                    targets: vec![TradeCopierTarget {
                        account_id: target.clone(),
                        quantity_multiplier: aeris_trading::FixedPoint::try_new(2, 0)
                            .expect("multiplier"),
                        enabled: true,
                    }],
                }]),
                "the owner holds exactly the copier the editor described"
            );
            let editor = surface.read(cx).trading_pnl.trade_copier.as_ref();
            let editor = editor.expect("the section stays open");
            assert!(!editor.is_saving());
            assert!(!editor.has_problem());
        });

        assert_the_trade_copier_draft_follows_its_tab(&terminal, &surface, &target, cx);
        drop(subscription);
        owner
            .shutdown(aeris_desktop::test_support::TRADING_OWNER_TEST_SHUTDOWN)
            .expect("owner stopped");
        std::fs::remove_dir_all(root).expect("remove test root");
    }

    fn open_accounts_tab(
        terminal: &Entity<TerminalApp>,
        surface: &Entity<WorkspaceSurface>,
        tab: accounts_panel::AccountsTab,
        cx: &mut VisualTestContext,
    ) {
        update_terminal(terminal, cx, |_, window, cx| {
            surface.update(cx, |surface, cx| {
                surface.open_accounts_panel(tab, window, cx);
            });
        });
        cx.run_until_parked();
    }

    /// Leaving the copier section drops its draft, returning reloads the saved copier, and
    /// closing the panel drops the draft too.
    fn assert_the_trade_copier_draft_follows_its_tab(
        terminal: &Entity<TerminalApp>,
        surface: &Entity<WorkspaceSurface>,
        target: &aeris_trading::TradingAccountId,
        cx: &mut VisualTestContext,
    ) {
        open_accounts_tab(
            terminal,
            surface,
            accounts_panel::AccountsTab::TradingAccounts,
            cx,
        );
        assert!(
            cx.read(|cx| surface.read(cx).trading_pnl.trade_copier.is_none()),
            "leaving the section drops its draft"
        );
        open_accounts_tab(
            terminal,
            surface,
            accounts_panel::AccountsTab::TradeCopier,
            cx,
        );
        cx.read(|cx| {
            let multiplier = surface
                .read(cx)
                .trading_pnl
                .trade_copier
                .as_ref()
                .and_then(|editor| editor.target_multiplier(target))
                .map(|input| input.read(cx).value().to_string());
            assert_eq!(
                multiplier.as_deref(),
                Some("2"),
                "returning reloads the saved copier"
            );
        });
        update_terminal(terminal, cx, |_, window, cx| {
            surface.update(cx, |surface, cx| surface.close_chrome_overlay(window, cx));
        });
        cx.run_until_parked();
        assert!(
            cx.read(|cx| surface.read(cx).trading_pnl.trade_copier.is_none()),
            "closing the panel drops the draft"
        );
    }

    fn correct_and_save_risk_rules(
        terminal: &Entity<TerminalApp>,
        surface: &Entity<WorkspaceSurface>,
        cx: &mut VisualTestContext,
    ) {
        update_terminal(terminal, cx, |_, window, cx| {
            surface.update(cx, |surface, cx| {
                let editor = surface.trading_pnl.risk_rules.as_ref().expect("editor");
                let inputs = [
                    (editor.daily_loss_input().clone(), "1000"),
                    (editor.maximum_contracts_input().clone(), "5"),
                    (editor.profit_target_input().clone(), "750"),
                    (editor.maximum_drawdown_input().clone(), "zero"),
                ];
                for (input, value) in &inputs {
                    input.update(cx, |input, input_cx| {
                        input.set_value(*value, window, input_cx);
                    });
                }
                surface.save_risk_rules(window, cx);
                let editor = surface.trading_pnl.risk_rules.as_ref().expect("editor");
                assert!(
                    editor.has_problem() && !editor.is_saving(),
                    "an invalid field is refused before any owner call"
                );
                inputs[3].0.update(cx, |input, input_cx| {
                    input.set_value("2500", window, input_cx);
                });
                surface.save_risk_rules(window, cx);
                let editor = surface.trading_pnl.risk_rules.as_ref().expect("editor");
                assert!(
                    editor.is_saving() && !editor.has_problem(),
                    "the save holds the editor until its reply"
                );
            });
        });
    }

    #[gpui::test]
    fn the_risk_rules_tab_saves_prop_firm_rules_through_the_owner_and_drops_its_draft_when_left(
        cx: &mut TestAppContext,
    ) {
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let (owner, root, account, _, _, _) =
            trading_store::real_owner_fill_fixture_for("hyperliquid");
        let subscription = owner.subscribe().expect("owner subscription");
        let (terminal, surface, cx) = open_owner_tab(
            cx,
            &owner,
            &subscription,
            &account,
            accounts_panel::AccountsTab::RiskRules,
        );
        assert_eq!(
            cx.read(|cx| {
                surface
                    .read(cx)
                    .trading_pnl
                    .risk_rules
                    .as_ref()
                    .and_then(|editor| editor.account().cloned())
            }),
            Some(account.clone()),
            "the section opens on the practice account the pane trades on"
        );

        correct_and_save_risk_rules(&terminal, &surface, cx);
        cx.run_until_parked();
        adopt_trading_until(
            &terminal,
            &subscription,
            |set| !set.risk_profiles.is_empty() && !set.risk_meters.is_empty(),
            cx,
        );
        assert_the_owner_holds_the_saved_risk_rules(&terminal, &surface, &account, cx);
        assert_the_risk_rules_draft_follows_its_tab(&terminal, &surface, cx);
        drop(subscription);
        owner
            .shutdown(aeris_desktop::test_support::TRADING_OWNER_TEST_SHUTDOWN)
            .expect("owner stopped");
        std::fs::remove_dir_all(root).expect("remove test root");
    }

    fn assert_the_owner_holds_the_saved_risk_rules(
        terminal: &Entity<TerminalApp>,
        surface: &Entity<WorkspaceSurface>,
        account: &aeris_trading::TradingAccountId,
        cx: &mut VisualTestContext,
    ) {
        use aeris_trading_runtime::{MaximumDrawdownRule, TrailingDrawdownMode};
        cx.read(|cx| {
            let set = terminal
                .read(cx)
                .services
                .trading_store()
                .read(cx)
                .current()
                .expect("working set");
            let scale = set
                .accounts
                .iter()
                .find(|candidate| &candidate.id == account)
                .expect("account")
                .currency_scale;
            let money = |whole: i64| {
                aeris_trading::FixedPoint::try_new(whole, 0)
                    .and_then(|value| value.exact_rescale(scale))
                    .expect("money")
            };
            let [profile] = set.risk_profiles.as_slice() else {
                panic!("exactly one saved profile: {:?}", set.risk_profiles);
            };
            assert_eq!(&profile.account_id, account);
            assert_eq!(profile.version, 1);
            assert!(profile.enabled);
            assert_eq!(profile.daily_loss_limit, money(1000));
            assert_eq!(
                profile.max_contracts,
                aeris_trading::FixedPoint::try_new(5, 0).expect("contracts")
            );
            assert_eq!(profile.trailing_drawdown, None);
            assert_eq!(profile.daily_profit_target, Some(money(750)));
            assert_eq!(
                profile.maximum_drawdown,
                Some(MaximumDrawdownRule {
                    amount: money(2500),
                    mode: TrailingDrawdownMode::Intraday,
                    floor_stops_at: None,
                }),
                "the owner holds exactly the rules the editor described"
            );
            let meter = set
                .risk_meters
                .iter()
                .find(|meter| &meter.account_id == account)
                .expect("the account's live meter");
            assert!(meter.profit_target_remaining.is_some());
            assert!(meter.maximum_drawdown.is_some());
            let editor = surface.read(cx).trading_pnl.risk_rules.as_ref();
            let editor = editor.expect("the section stays open");
            assert!(!editor.is_saving());
            assert!(!editor.has_problem());
        });
    }

    /// Leaving the risk rules section drops its draft, returning reloads the saved rules, and
    /// closing the panel drops the draft too.
    fn assert_the_risk_rules_draft_follows_its_tab(
        terminal: &Entity<TerminalApp>,
        surface: &Entity<WorkspaceSurface>,
        cx: &mut VisualTestContext,
    ) {
        open_accounts_tab(
            terminal,
            surface,
            accounts_panel::AccountsTab::TradingAccounts,
            cx,
        );
        assert!(
            cx.read(|cx| surface.read(cx).trading_pnl.risk_rules.is_none()),
            "leaving the section drops its draft"
        );
        open_accounts_tab(
            terminal,
            surface,
            accounts_panel::AccountsTab::RiskRules,
            cx,
        );
        cx.read(|cx| {
            let editor = surface.read(cx).trading_pnl.risk_rules.as_ref();
            let editor = editor.expect("the section reopens");
            let profit_target = editor.profit_target_input().read(cx).value().to_string();
            assert!(
                profit_target.starts_with("750"),
                "returning reloads the saved rules: {profit_target}"
            );
        });
        update_terminal(terminal, cx, |_, window, cx| {
            surface.update(cx, |surface, cx| surface.close_chrome_overlay(window, cx));
        });
        cx.run_until_parked();
        assert!(
            cx.read(|cx| surface.read(cx).trading_pnl.risk_rules.is_none()),
            "closing the panel drops the draft"
        );
    }

    #[gpui::test]
    fn saved_layouts_open_from_the_start_page_even_when_a_tab_shows_them(cx: &mut TestAppContext) {
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let (terminal, _additions, cx) = tabbed_terminal_harness(cx);
        let (first_layout, first_name) = tab_layouts(&terminal, cx)[0].clone();
        let copy = update_terminal(&terminal, cx, |terminal, _, cx| {
            terminal.copy_saved_layout(first_layout, cx)
        })
        .expect("a copy");
        for layout_id in [copy, first_layout] {
            update_terminal(&terminal, cx, TerminalApp::open_start_page);
            update_terminal(&terminal, cx, |terminal, window, cx| {
                terminal.open_layout_from_start_page(layout_id, window, cx);
            });
        }
        cx.read(|cx| {
            let terminal = terminal.read(cx);
            assert_eq!(terminal.notices.workspace_error(), None);
            assert!(!terminal.pages.layouts.start_page_open());
            assert_eq!(terminal.tabs.active_index(), 2);
        });
        assert_eq!(
            tab_layouts(&terminal, cx),
            vec![
                (first_layout, first_name.clone()),
                (copy, format!("{first_name} copy")),
                (first_layout, first_name),
            ]
        );
    }

    fn open_duplicate_layout(terminal: &Entity<TerminalApp>, cx: &mut VisualTestContext) -> u64 {
        let first_layout = tab_layouts(terminal, cx)[0].0;
        update_terminal(terminal, cx, |terminal, window, cx| {
            terminal.add_workspace("Second", window, cx)
        })
        .expect("a second tab");
        update_terminal(terminal, cx, |terminal, window, cx| {
            terminal.open_saved_layout(first_layout, window, cx)
        })
        .expect("the first layout in a third tab");
        first_layout
    }

    #[gpui::test]
    fn renaming_a_layout_is_validated_and_relabels_every_tab_showing_it(cx: &mut TestAppContext) {
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let (terminal, _additions, cx) = tabbed_terminal_harness(cx);
        let first_layout = open_duplicate_layout(&terminal, cx);
        let rename = |name: &str, cx: &mut VisualTestContext| {
            update_terminal(&terminal, cx, |terminal, window, cx| {
                terminal.open_layout_name_dialog(
                    LayoutNamePurpose::Rename(first_layout),
                    window,
                    cx,
                );
                let input = terminal
                    .pages
                    .layouts
                    .name_input()
                    .expect("name field")
                    .clone();
                input.update(cx, |input, cx| {
                    input.set_value(name.to_string(), window, cx);
                });
                terminal.confirm_layout_name(window, cx);
                terminal
                    .pages
                    .layouts
                    .name_dialog()
                    .map(|(_, error)| error.unwrap_or_default().to_string())
            })
        };
        let labels = |cx: &mut VisualTestContext| {
            tab_layouts(&terminal, cx)
                .into_iter()
                .map(|(_, label)| label)
                .collect::<Vec<_>>()
        };
        let original = labels(cx);
        for refused in [" second ".to_string(), "   ".to_string(), "x".repeat(65)] {
            let error = rename(&refused, cx).expect("the dialog stays open");
            assert!(!error.is_empty(), "{refused:?} is refused with a reason");
            assert_eq!(labels(cx), original);
        }
        assert_eq!(
            rename("  Scalping  ", cx),
            None,
            "a valid name closes the dialog"
        );
        assert_eq!(labels(cx), ["Scalping", "Second", "Scalping"]);
        assert_eq!(
            rename("SCALPING", cx),
            None,
            "a layout may change its own case"
        );
        assert_eq!(
            cx.read(|cx| {
                terminal
                    .read(cx)
                    .saved
                    .layouts()
                    .get(first_layout)
                    .map(|layout| layout.name.clone())
            }),
            Some("SCALPING".to_string())
        );
    }

    #[gpui::test]
    fn the_layout_name_dialog_checks_names_while_typing_and_answers_enter_and_escape(
        cx: &mut TestAppContext,
    ) {
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let (terminal, cx) = terminal_harness(cx);
        let (layout_id, name) = tab_layouts(&terminal, cx)[0].clone();
        update_terminal(&terminal, cx, |terminal, _, cx| {
            terminal.copy_saved_layout(layout_id, cx)
        })
        .expect("a copy");
        let dialog_open = |cx: &mut VisualTestContext| {
            cx.read(|cx| terminal.read(cx).pages.layouts.name_dialog().is_some())
        };
        let open_rename = |cx: &mut VisualTestContext| {
            update_terminal(&terminal, cx, |terminal, window, cx| {
                terminal.open_layout_name_dialog(LayoutNamePurpose::Rename(layout_id), window, cx);
            });
            cx.run_until_parked();
        };

        open_rename(cx);
        cx.simulate_keystrokes("escape");
        assert!(!dialog_open(cx), "Escape cancels");
        assert_eq!(tab_layouts(&terminal, cx), [(layout_id, name.clone())]);

        open_rename(cx);
        cx.simulate_input(&format!("{name} copy"));
        assert!(
            cx.read(|cx| {
                terminal
                    .read(cx)
                    .pages
                    .layouts
                    .name_dialog()
                    .is_some_and(|(_, error)| error.is_some())
            }),
            "a taken name shows its error while typing"
        );
        update_terminal(&terminal, cx, |terminal, window, cx| {
            let input = terminal
                .pages
                .layouts
                .name_input()
                .expect("name field")
                .clone();
            input.update(cx, |input, cx| input.set_value("Swing", window, cx));
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        assert!(!dialog_open(cx), "Enter confirms");
        assert_eq!(
            tab_layouts(&terminal, cx),
            [(layout_id, "Swing".to_string())]
        );
    }

    #[gpui::test]
    fn an_open_layout_cannot_be_deleted_and_a_closed_one_asks_first(cx: &mut TestAppContext) {
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let (terminal, cx) = terminal_harness(cx);
        let open = tab_layouts(&terminal, cx)[0].0;
        let copy = update_terminal(&terminal, cx, |terminal, _, cx| {
            terminal.copy_saved_layout(open, cx)
        })
        .expect("a copy");
        let state = |cx: &mut VisualTestContext| {
            cx.read(|cx| {
                let terminal = terminal.read(cx);
                (
                    terminal.pages.layouts.delete_confirmation(),
                    terminal.saved.layouts().get(open).is_some(),
                    terminal.saved.layouts().get(copy).is_some(),
                )
            })
        };

        update_terminal(&terminal, cx, |terminal, _, cx| {
            terminal.request_layout_delete(open, cx);
        });
        assert_eq!(
            state(cx),
            (None, true, true),
            "an open layout is not deleted"
        );
        let error = cx.read(|cx| {
            terminal
                .read(cx)
                .notices
                .workspace_error()
                .map(str::to_string)
        });
        assert!(
            error
                .as_deref()
                .is_some_and(|error| error.contains("is open in a tab")),
            "{error:?}"
        );

        update_terminal(&terminal, cx, |terminal, _, cx| {
            terminal.request_layout_delete(copy, cx);
        });
        assert_eq!(state(cx), (Some(copy), true, true), "deleting asks first");
        update_terminal(&terminal, cx, TerminalApp::cancel_layout_modal);
        assert_eq!(state(cx), (None, true, true), "cancel keeps the layout");

        update_terminal(&terminal, cx, |terminal, _, cx| {
            terminal.request_layout_delete(copy, cx);
        });
        update_terminal(&terminal, cx, TerminalApp::confirm_layout_delete);
        assert_eq!(state(cx), (None, true, false), "confirming deletes it");
    }

    #[gpui::test]
    fn a_full_library_refuses_new_layouts_without_evicting_any(cx: &mut TestAppContext) {
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let (terminal, _additions, cx) = tabbed_terminal_harness(cx);
        let open = tab_layouts(&terminal, cx)[0].0;
        update_terminal(&terminal, cx, |terminal, _, cx| {
            while terminal.saved.layouts().states().len() < layout_library::MAXIMUM_SAVED_LAYOUTS {
                terminal
                    .copy_saved_layout(open, cx)
                    .expect("room for another copy");
            }
        });
        let full = layout_library::full_library_message();
        assert_eq!(
            update_terminal(&terminal, cx, |terminal, _, cx| {
                terminal.copy_saved_layout(open, cx)
            }),
            Err(full.clone())
        );

        update_terminal(&terminal, cx, TerminalApp::open_start_page);
        update_terminal(&terminal, cx, TerminalApp::create_layout_from_start_page);
        cx.read(|cx| {
            let terminal = terminal.read(cx);
            assert_eq!(terminal.notices.workspace_error(), Some(full.as_str()));
            assert_eq!(terminal.tabs.len(), 1, "no tab opens");
            assert!(terminal.pages.layouts.start_page_shown());
        });

        update_terminal(&terminal, cx, |terminal, window, cx| {
            terminal.open_layout_name_dialog(LayoutNamePurpose::Create, window, cx);
            terminal.confirm_layout_name(window, cx);
        });
        cx.read(|cx| {
            let terminal = terminal.read(cx);
            assert_eq!(
                terminal.pages.layouts.name_dialog(),
                Some((LayoutNamePurpose::Create, Some(full.as_str())))
            );
            assert_eq!(terminal.tabs.len(), 1);
            assert_eq!(
                terminal.saved.layouts().states().len(),
                layout_library::MAXIMUM_SAVED_LAYOUTS
            );
            assert!(terminal.saved.layouts().get(open).is_some());
        });
    }

    #[gpui::test]
    fn ctrl_s_saves_a_layout_with_unsaved_changes(cx: &mut TestAppContext) {
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let (terminal, cx) = terminal_harness(cx);
        let surface = cx.read(|cx| terminal.read(cx).active_surface());
        publish_snapshot(&surface, cx);
        let unsaved =
            |cx: &mut VisualTestContext| cx.read(|cx| terminal.read(cx).layout_unsaved_flags(cx));
        let confirming = |cx: &mut VisualTestContext| {
            cx.read(|cx| terminal.read(cx).keyboard_trading.confirming())
        };
        assert_eq!(unsaved(cx), [false]);
        make_layout_unsaved(&terminal, 0, cx);
        assert_eq!(
            unsaved(cx),
            [true],
            "a manual layout shows its unsaved changes"
        );

        cx.update(|window, cx| {
            terminal
                .read(cx)
                .window
                .chrome_focus()
                .clone()
                .focus(window, cx);
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("ctrl-s");
        assert_eq!(unsaved(cx), [false], "Ctrl+S saves the layout");
        assert!(!confirming(cx), "saving is not a trade");
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("s").expect("key"),
        });

        make_layout_unsaved(&terminal, 0, cx);
        cx.simulate_keystrokes("ctrl-shift-s");
        assert_eq!(unsaved(cx), [true], "Ctrl+Shift+S does not save");

        make_layout_unsaved(&terminal, 0, cx);
        update_terminal(&terminal, cx, |terminal, _, cx| {
            terminal.set_active_layout_autosave(true, cx)
        })
        .expect("autosave on");
        assert_eq!(
            unsaved(cx),
            [false],
            "a layout with autosave on never has unsaved changes"
        );
    }

    fn saved_tab(
        terminal: &Entity<TerminalApp>,
        layout_id: u64,
        cx: &VisualTestContext,
    ) -> Option<WorkspaceTabState> {
        cx.read(|cx| {
            terminal
                .read(cx)
                .saved
                .layouts()
                .get(layout_id)
                .and_then(|layout| layout.tab.clone())
        })
    }

    #[gpui::test]
    fn closing_a_tab_with_unsaved_changes_asks_to_save_or_discard(cx: &mut TestAppContext) {
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let (terminal, _additions, cx) = tabbed_terminal_harness(cx);
        let prompt = |cx: &mut VisualTestContext| {
            cx.read(|cx| terminal.read(cx).pages.layouts.close_prompt())
        };
        let open_tab = |name: &str, cx: &mut VisualTestContext| {
            update_terminal(&terminal, cx, |terminal, window, cx| {
                terminal.add_workspace(name, window, cx).expect("a new tab");
                let workspace = terminal.tabs.active();
                (workspace.id, workspace.saved_layout_id)
            })
        };
        let close = |tab_id: u64, cx: &mut VisualTestContext| {
            update_terminal(&terminal, cx, |terminal, window, cx| {
                terminal.close_workspace(tab_id, window, cx);
            });
        };

        let (clean, _) = open_tab("Clean", cx);
        close(clean, cx);
        assert_eq!(
            prompt(cx),
            None,
            "a tab without unsaved changes closes at once"
        );
        assert_eq!(tab_layouts(&terminal, cx).len(), 1);

        let (kept, kept_layout) = open_tab("Kept", cx);
        let edited = make_layout_unsaved(&terminal, 1, cx);
        close(kept, cx);
        assert_eq!(prompt(cx), Some(ClosePrompt::Tab(kept)));
        update_terminal(&terminal, cx, TerminalApp::cancel_layout_modal);
        assert_eq!(prompt(cx), None);
        assert_eq!(tab_layouts(&terminal, cx).len(), 2, "cancel keeps the tab");
        let finish = |save, cx: &mut VisualTestContext| {
            update_terminal(&terminal, cx, |terminal, window, cx| {
                terminal.finish_layout_close(save, window, cx);
            });
        };
        close(kept, cx);
        finish(true, cx);
        assert_eq!(tab_layouts(&terminal, cx).len(), 1);
        assert_ne!(
            saved_tab(&terminal, kept_layout, cx),
            Some(edited),
            "save and close saves the tab"
        );

        let (discarded, discarded_layout) = open_tab("Discarded", cx);
        let edited = make_layout_unsaved(&terminal, 1, cx);
        close(discarded, cx);
        assert_eq!(prompt(cx), Some(ClosePrompt::Tab(discarded)));
        finish(false, cx);
        assert_eq!(prompt(cx), None);
        assert_eq!(tab_layouts(&terminal, cx).len(), 1);
        assert_eq!(
            saved_tab(&terminal, discarded_layout, cx),
            Some(edited),
            "discard and close keeps the saved version"
        );
    }

    #[gpui::test]
    fn closing_the_window_asks_once_about_unsaved_layouts(cx: &mut TestAppContext) {
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let (terminal, cx) = terminal_harness(cx);
        let layout_id = tab_layouts(&terminal, cx)[0].0;
        let edited = make_layout_unsaved(&terminal, 0, cx);
        let state = |cx: &mut VisualTestContext| {
            cx.read(|cx| {
                let terminal = terminal.read(cx);
                (
                    terminal.pages.layouts.close_prompt(),
                    terminal.window.is_closing(),
                )
            })
        };
        let should_close = |cx: &mut VisualTestContext| {
            update_terminal(&terminal, cx, TerminalApp::window_should_close)
        };

        assert!(
            !should_close(cx),
            "a window with unsaved layouts stays open to ask"
        );
        assert_eq!(state(cx), (Some(ClosePrompt::Window), false));
        update_terminal(&terminal, cx, TerminalApp::cancel_layout_modal);
        assert_eq!(state(cx), (None, false), "cancel keeps the window open");

        assert!(!should_close(cx));
        update_terminal(&terminal, cx, |terminal, window, cx| {
            terminal.finish_layout_close(false, window, cx);
        });
        assert_eq!(
            state(cx),
            (None, true),
            "discard and close claims the close"
        );
        assert_eq!(
            cx.read(|cx| {
                terminal
                    .read(cx)
                    .saved
                    .layouts()
                    .get(layout_id)
                    .and_then(|layout| layout.tab.clone())
            }),
            Some(edited),
            "the saved version is what the next start opens"
        );
    }

    #[gpui::test]
    fn a_window_without_unsaved_layouts_closes_at_once(cx: &mut TestAppContext) {
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let (terminal, cx) = terminal_harness(cx);
        assert!(update_terminal(
            &terminal,
            cx,
            TerminalApp::window_should_close
        ));
        assert!(cx.read(|cx| terminal.read(cx).window.is_closing()));
        assert_eq!(
            cx.read(|cx| terminal.read(cx).pages.layouts.close_prompt()),
            None
        );
        assert!(
            update_terminal(&terminal, cx, TerminalApp::window_should_close),
            "a claimed close is not claimed again"
        );
    }

    /// The updater's state, whether a restart still awaits durability, whether the window
    /// claimed its close and whether the lifecycle started the process shutdown.
    fn update_restart_outcome(
        terminal: &Entity<TerminalApp>,
        cx: &mut VisualTestContext,
    ) -> (Option<UpdateState>, bool, bool, bool) {
        cx.read(|cx| {
            let terminal = terminal.read(cx);
            (
                terminal
                    .update_presentation()
                    .map(|presentation| presentation.state.clone()),
                terminal.services.update_restart_pending(),
                terminal.window.is_closing(),
                terminal.lifecycle.shutdown_started(),
            )
        })
    }

    fn begin_update_restart(
        terminal: &mut TerminalApp,
        helper_running: bool,
        window: &mut Window,
        cx: &mut Context<TerminalApp>,
    ) {
        terminal
            .services
            .install_updater_for_test(DesktopUpdater::with_prepared_restart_for_test(
                helper_running,
            ));
        terminal.prepare_update_restart_after_workspace_persistence(window, cx);
        assert!(
            terminal.services.update_restart_pending(),
            "the restart waits for durability before it can commit"
        );
        assert!(!terminal.window.is_closing());
        assert!(!terminal.lifecycle.shutdown_started());
    }

    #[gpui::test]
    fn an_update_restart_commits_after_durability_then_closes_before_quitting(
        cx: &mut TestAppContext,
    ) {
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let (terminal, cx) = terminal_harness(cx);
        update_terminal(&terminal, cx, |terminal, window, cx| {
            begin_update_restart(terminal, true, window, cx);
        });
        cx.run_until_parked();

        assert_eq!(
            update_restart_outcome(&terminal, cx),
            (Some(UpdateState::PreparingRestart), false, true, true),
            "a committed restart claims the window close and starts the shutdown"
        );
        assert_eq!(
            cx.read(|cx| {
                terminal
                    .read(cx)
                    .lifecycle
                    .pending_workspace_persistence_waits()
            }),
            0,
            "the close is claimed before the quit, so the shutdown drains its durability wait"
        );
    }

    fn update_ready_notice(
        terminal: &Entity<TerminalApp>,
        cx: &mut VisualTestContext,
    ) -> Option<notification_center::UserNotice> {
        cx.read(|cx| {
            terminal
                .read(cx)
                .notices
                .toaster()
                .notices()
                .iter()
                .find(|notice| notice.key.kind == "update_ready")
                .cloned()
        })
    }

    #[gpui::test]
    fn a_ready_update_is_announced_marked_on_the_avatar_and_offered_in_the_menu(
        cx: &mut TestAppContext,
    ) {
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let (terminal, cx) = terminal_harness(cx);
        let (updater, _requests) = DesktopUpdater::with_ready_update_for_test();
        update_terminal(&terminal, cx, |terminal, window, cx| {
            terminal.services.install_updater_for_test(updater);
            terminal.maintain_updater(window, cx);
        });
        cx.run_until_parked();
        assert_eq!(
            update_ready_notice(&terminal, cx).and_then(|notice| notice.action),
            Some(notification_center::NoticeAction::RestartToUpdate),
            "the ready update posts a notice whose action restarts"
        );
        assert_eq!(
            cx.read(|cx| terminal.read(cx).update_prompt()),
            Some(platform_menu::UpdatePrompt::Restart)
        );
        assert!(
            cx.debug_bounds("account_avatar_update_dot").is_some(),
            "the avatar carries the update dot"
        );

        update_terminal(&terminal, cx, |terminal, _, cx| {
            terminal.restart_to_update(cx);
        });
        cx.run_until_parked();
        assert!(
            update_ready_notice(&terminal, cx).is_none(),
            "starting the restart retires the notice"
        );
        assert_eq!(
            update_restart_outcome(&terminal, cx).0,
            Some(UpdateState::PreparingRestart)
        );
        assert_eq!(cx.read(|cx| terminal.read(cx).update_prompt()), None);
        assert!(cx.debug_bounds("account_avatar_update_dot").is_none());
    }

    #[gpui::test]
    fn a_restart_whose_helper_stopped_is_cancelled_without_closing_or_quitting(
        cx: &mut TestAppContext,
    ) {
        let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
        let (terminal, cx) = terminal_harness(cx);
        update_terminal(&terminal, cx, |terminal, window, cx| {
            begin_update_restart(terminal, false, window, cx);
        });
        cx.run_until_parked();

        assert_eq!(
            update_restart_outcome(&terminal, cx),
            (
                Some(UpdateState::Error(
                    "update restart helper stopped before shutdown".to_string()
                )),
                false,
                false,
                false
            ),
            "only a committed restart may close the window and quit"
        );
    }
}
#[test]
fn chart_execution_time_converts_runtime_nanoseconds_to_utc_seconds_exactly() {
    assert_eq!(
        chart_time_seconds_from_unix_nanos(1_725_000_037_823_456_789),
        1_725_000_037
    );
    assert_eq!(
        chart_time_seconds_from_unix_nanos(1_725_000_037_000_000_000),
        1_725_000_037
    );
}

#[test]
fn workspace_split_ratio_tracks_the_active_axis_and_clamps_safe_bounds() {
    assert_eq!(
        workspace_split_ratio(
            ChartSplitDirection::Horizontal,
            gpui::point(px(350.0), px(0.0)),
            gpui::Bounds::new(
                gpui::point(px(100.0), px(0.0)),
                gpui::size(px(500.0), px(200.0))
            ),
        ),
        Some(0.5)
    );
    assert_eq!(
        workspace_split_ratio(
            ChartSplitDirection::Vertical,
            gpui::point(px(0.0), px(325.0)),
            gpui::Bounds::new(
                gpui::point(px(0.0), px(25.0)),
                gpui::size(px(500.0), px(400.0))
            ),
        ),
        Some(0.75)
    );
    let minimum = workspace_split_ratio(
        ChartSplitDirection::Horizontal,
        gpui::point(px(-100.0), px(0.0)),
        gpui::Bounds::new(
            gpui::point(px(0.0), px(0.0)),
            gpui::size(px(500.0), px(200.0)),
        ),
    )
    .expect("finite horizontal bounds produce a ratio");
    assert!((minimum - 0.05).abs() < f64::from(f32::EPSILON));
    assert_eq!(
        workspace_split_ratio(
            ChartSplitDirection::Vertical,
            gpui::point(px(0.0), px(100.0)),
            gpui::Bounds::new(
                gpui::point(px(0.0), px(0.0)),
                gpui::size(px(500.0), px(0.0))
            ),
        ),
        None
    );
}

#[test]
fn workspace_alt_click_maximizes_and_restores_without_mutating_single_pane_layouts() {
    assert_eq!(
        workspace_maximize_transition(None, 7, 1),
        WorkspaceMaximizeTransition::Ignore
    );
    assert_eq!(
        workspace_maximize_transition(None, 7, 2),
        WorkspaceMaximizeTransition::Set(Some(7))
    );
    assert_eq!(
        workspace_maximize_transition(Some(7), 7, 2),
        WorkspaceMaximizeTransition::Set(None)
    );
    assert_eq!(
        workspace_maximize_transition(Some(7), 9, 2),
        WorkspaceMaximizeTransition::Set(Some(9))
    );
}

#[cfg(feature = "diagnostics")]
#[test]
fn foreground_interaction_samples_are_bounded_per_handler() {
    let mut diagnostics = ForegroundInteractionDiagnostics::default();
    for sample in 0..=FOREGROUND_INTERACTION_SAMPLE_CAPACITY {
        let elapsed = u64::try_from(sample).unwrap_or(u64::MAX);
        diagnostics.record_symbol_input(false, elapsed);
        diagnostics.record_symbol_input(true, elapsed);
        diagnostics.record_instrument_selection(elapsed);
        diagnostics.record_interval_selection(elapsed);
    }
    assert_eq!(
        diagnostics.symbol_input_change.len(),
        FOREGROUND_INTERACTION_SAMPLE_CAPACITY
    );
    assert_eq!(
        diagnostics.symbol_input_submit.len(),
        FOREGROUND_INTERACTION_SAMPLE_CAPACITY
    );
    assert_eq!(
        diagnostics.instrument_selection.len(),
        FOREGROUND_INTERACTION_SAMPLE_CAPACITY
    );
    assert_eq!(
        diagnostics.interval_selection.len(),
        FOREGROUND_INTERACTION_SAMPLE_CAPACITY
    );
}

#[test]
fn escape_exits_fullscreen_without_stealing_regular_escape() {
    assert_eq!(
        fullscreen_escape_command("escape", true),
        Some(WindowCommand::ToggleFullscreen)
    );
    assert_eq!(fullscreen_escape_command("escape", false), None);
    assert_eq!(fullscreen_escape_command("enter", true), None);
}

#[gpui::test]
fn ctrl_s_saves_the_layout_and_ctrl_shift_s_sells_at_market(cx: &mut gpui::TestAppContext) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let bindings = cx
        .update(|cx| desktop_key_bindings(&ShortcutOverrides::default(), cx))
        .expect("the registry shortcuts bind");
    let actions = |chord: &'static str| {
        let typed = [gpui::Keystroke::parse(chord).expect("chord")];
        bindings
            .iter()
            .filter(|binding| binding.match_keystrokes(&typed) == Some(false))
            .map(|binding| binding.action().name())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        actions("ctrl-s"),
        [gpui::Action::name(&super::SaveActiveLayout)]
    );
    assert_eq!(
        actions("ctrl-shift-s"),
        [gpui::Action::name(&super::TradingSellMarket)]
    );
}

#[gpui::test]
fn every_registry_shortcut_binds_and_stays_off_the_chart_keys(cx: &mut gpui::TestAppContext) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let bindings = cx
        .update(|cx| desktop_key_bindings(&ShortcutOverrides::default(), cx))
        .expect("the registry shortcuts bind");
    let chord_count = aeris_desktop::command_registry::COMMANDS
        .iter()
        .map(|spec| spec.chords.len())
        .sum::<usize>();
    assert_eq!(
        bindings.len(),
        chord_count,
        "one binding per registry chord"
    );
}

#[test]
fn exactly_the_commands_with_a_key_action_accept_a_shortcut() {
    for id in aeris_desktop::command_registry::CommandId::ALL {
        assert_eq!(
            id.accepts_shortcut(),
            super::command_key_action(id).is_some(),
            "{id:?}"
        );
    }
}

#[gpui::test]
fn rebinding_replaces_only_the_desktop_command_bindings(cx: &mut gpui::TestAppContext) {
    use aeris_desktop::command_registry::{CommandId, ShortcutChord};
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let flatten = ShortcutChord::named("f8");
    cx.update(|cx| {
        gpui_base::init(cx);
        let others = cx.key_bindings().borrow().bindings().len();
        assert!(others > 0, "the text inputs bind their editing keys");
        bind_desktop_keys(&ShortcutOverrides::default(), cx).expect("the defaults bind");
        let overrides = ShortcutOverrides::default()
            .bind(
                CommandId::FlattenAccount,
                flatten,
                &aeris_chart_integration::chart_keystrokes(),
            )
            .expect("F8 is free")
            .unbind(CommandId::KillSwitch);
        bind_desktop_keys(&overrides, cx).expect("the overrides bind");
        let commands = desktop_key_bindings(&overrides, cx)
            .expect("the overrides bind")
            .len();
        let keymap = cx.key_bindings();
        let keymap = keymap.borrow();
        assert_eq!(keymap.bindings().len(), others + commands);
        let actions = |chord: &str| {
            let typed =
                [gpui::Keystroke::parse_with_os(chord, cx.platform_info().os).expect("chord")];
            keymap
                .bindings()
                .filter(|binding| binding.match_keystrokes(&typed) == Some(false))
                .map(|binding| binding.action().name())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            actions("f8"),
            [gpui::Action::name(&super::TradingFlattenAccount)]
        );
        assert_eq!(actions("ctrl-shift-f"), Vec::<&str>::new());
        assert_eq!(actions("ctrl-shift-k"), Vec::<&str>::new());
        assert_eq!(
            actions("ctrl-k"),
            [gpui::Action::name(&super::OpenCommandPalette)]
        );
    });
}

#[test]
fn watchlist_flag_filter_keeps_rows_with_its_color_and_lists_each_color_once() {
    let instrument = |id: &str| InstallProviderInstrument {
        provider: "fixture".to_string(),
        instrument_id: id.to_string(),
        ..InstallProviderInstrument::default()
    };
    let entry = |id: &str, flag: Option<&str>| super::WatchlistEntry {
        instrument: instrument(id),
        flag: flag.map(str::to_string),
    };
    let entries = [
        entry("a", Some("#335CFF")),
        entry("b", None),
        entry("c", Some("#F23645")),
        entry("d", Some("#335CFF")),
    ];

    assert_eq!(
        super::visible_watchlist_indices(&entries, None, None),
        vec![0, 1, 2, 3]
    );
    assert_eq!(
        super::visible_watchlist_indices(&entries, Some("#335CFF"), None),
        vec![0, 3]
    );
    assert_eq!(
        super::watchlist_flag_colors(&entries),
        vec!["#335CFF".to_string(), "#F23645".to_string()]
    );
}

#[test]
fn watchlist_steps_wrap_and_start_from_the_ends() {
    assert_eq!(watchlist_step(Some(0), 3, true), Some(1));
    assert_eq!(watchlist_step(Some(2), 3, true), Some(0));
    assert_eq!(watchlist_step(Some(0), 3, false), Some(2));
    assert_eq!(watchlist_step(None, 3, true), Some(0));
    assert_eq!(watchlist_step(None, 3, false), Some(2));
    assert_eq!(watchlist_step(None, 0, true), None);
}

#[test]
fn watchlist_arrow_steps_stop_at_the_ends() {
    assert_eq!(watchlist_arrow_step(Some(0), 3, true), Some(1));
    assert_eq!(watchlist_arrow_step(Some(2), 3, true), None);
    assert_eq!(watchlist_arrow_step(Some(1), 3, false), Some(0));
    assert_eq!(watchlist_arrow_step(Some(0), 3, false), None);
    assert_eq!(watchlist_arrow_step(None, 3, true), Some(0));
    assert_eq!(watchlist_arrow_step(None, 3, false), Some(2));
    assert_eq!(watchlist_arrow_step(None, 0, true), None);
}

#[test]
fn caption_pointer_ownership_is_exclusive_per_platform() {
    assert_eq!(
        caption_pointer_owner(CaptionPlatform::Windows),
        CaptionPointerOwner::Native
    );
    assert_eq!(
        caption_pointer_owner(CaptionPlatform::Linux),
        CaptionPointerOwner::Application
    );
    assert_eq!(
        caption_pointer_owner(CaptionPlatform::MacOs),
        CaptionPointerOwner::System
    );
    assert_eq!(
        caption_pointer_owner(CaptionPlatform::Other),
        CaptionPointerOwner::Application
    );
}

#[test]
fn caption_keyboard_activation_accepts_only_button_activation_keys() {
    assert!(caption_keyboard_activates("enter"));
    assert!(caption_keyboard_activates("space"));
    assert!(!caption_keyboard_activates("escape"));
    assert!(!caption_keyboard_activates("tab"));
}

#[test]
fn window_move_waits_for_a_pressed_pointer_move_and_cancels_cleanly() {
    assert_eq!(
        window_move_gesture_transition(false, WindowMoveGestureEvent::Press),
        WindowMoveGestureTransition {
            pending: true,
            start_move: false,
        }
    );
    assert_eq!(
        window_move_gesture_transition(true, WindowMoveGestureEvent::Move { left_pressed: true },),
        WindowMoveGestureTransition {
            pending: false,
            start_move: true,
        }
    );
    assert_eq!(
        window_move_gesture_transition(
            true,
            WindowMoveGestureEvent::Move {
                left_pressed: false,
            },
        ),
        WindowMoveGestureTransition {
            pending: false,
            start_move: false,
        }
    );
    assert_eq!(
        window_move_gesture_transition(true, WindowMoveGestureEvent::Cancel),
        WindowMoveGestureTransition {
            pending: false,
            start_move: false,
        }
    );
}

#[test]
fn side_panel_width_clamps_to_renderable_watchlist_bounds() {
    assert!((clamped_side_panel_width(400.0) - 400.0).abs() < f32::EPSILON);
    assert!((clamped_side_panel_width(900.0) - 480.0).abs() < f32::EPSILON);
    assert!((clamped_side_panel_width(100.0) - 360.0).abs() < f32::EPSILON);
}

#[test]
fn update_restart_commits_only_a_current_durable_generation() {
    use super::workspace_tabs::update_restart_commit_claim as decide;

    struct Claim(std::rc::Rc<std::cell::Cell<bool>>);

    impl Drop for Claim {
        fn drop(&mut self) {
            self.0.set(true);
        }
    }

    let released = std::rc::Rc::new(std::cell::Cell::new(false));
    let claim = || Claim(std::rc::Rc::clone(&released));

    let committed = decide(Some(4), claim(), |generation| generation == 4);
    assert!(committed.is_ok(), "a current durable generation commits");
    assert!(
        !released.get(),
        "the commit keeps the account refresh claim"
    );
    drop(committed);
    released.set(false);

    assert!(
        decide(None, claim(), |_| panic!("no writer, no generation check")).is_ok(),
        "a window without a workspace writer commits once the account refresh drained"
    );
    released.set(false);

    let stale = decide(Some(4), claim(), |generation| generation == 5);
    assert!(
        stale.is_err(),
        "a newer workspace generation cancels the restart"
    );
    assert!(!released.get(), "the refused claim returns to the caller");
    drop(stale);
    assert!(
        released.get(),
        "a cancelled restart releases its account refresh claim"
    );
}

#[test]
fn window_close_retirement_is_claimed_exactly_once() {
    let mut closing = false;
    assert!(claim_once(&mut closing));
    assert!(!claim_once(&mut closing));
}

#[test]
fn chart_splitting_is_bounded_only_by_the_pane_capacity() {
    assert_eq!(super::CHART_PANE_CAPACITY, 64);

    let mut workspace = super::AerisChartWorkspace::new(1, super::CHART_PANE_CAPACITY)
        .expect("chart workspace root");
    for pane_id in 2..=8 {
        assert!(
            workspace
                .split(1, ChartSplitDirection::Horizontal, pane_id)
                .is_ok()
        );
    }
    assert_eq!(workspace.layout().leaf_ids().len(), 8);
}

fn saved_workspace_boot_fixture() -> WorkspaceState {
    let mut workspace: WorkspaceState = super::local_state::fixture_workspace();
    workspace.active_workspace_id = 42;
    workspace.workspace_revision = 9;
    workspace.layout_generation = 17;
    let tab = workspace
        .workspace_tabs
        .first_mut()
        .expect("default workspace tab");
    tab.workspace_id = 42;
    tab.label = "Execution".to_string();
    tab.split_axis = WorkspaceSplitAxis::Vertical as i32;
    tab.active_pane_id = 8;
    tab.generation = 6;

    let first = tab.panes.first_mut().expect("default workspace pane");
    first.pane_id = 7;
    first.consumer_id = 17;
    first.size_basis_points = 4_000;
    first.generation = 6;
    first.viewport_start_unix_nanos = Some(100);
    first.viewport_end_unix_nanos = Some(200);
    let first_instrument = first.instrument.as_mut().expect("default instrument");
    first_instrument.instrument_id = "hyperliquid:perp:ETH".to_string();
    first_instrument.provider_symbol = "ETH".to_string();
    first_instrument.display_symbol = "ETH-USDC".to_string();
    first.interval = ChartInterval::Minute5.label().to_string();

    let mut second: WorkspacePaneState = first.clone();
    second.pane_id = 8;
    second.consumer_id = 18;
    second.size_basis_points = 6_000;
    second.viewport_start_unix_nanos = Some(300);
    second.viewport_end_unix_nanos = Some(400);
    let second_instrument = second.instrument.as_mut().expect("second instrument");
    second_instrument.instrument_id = "hyperliquid:perp:SOL".to_string();
    second_instrument.provider_symbol = "SOL".to_string();
    second_instrument.display_symbol = "SOL-USDC".to_string();
    second.interval = ChartInterval::Hour1.label().to_string();
    tab.panes.push(second);
    tab.layout = Some(WorkspaceLayoutState {
        pane_id: 0,
        split_axis: WorkspaceSplitAxis::Vertical as i32,
        ratio_basis_points: 4_000,
        first: Some(Box::new(WorkspaceLayoutState {
            pane_id: 7,
            split_axis: WorkspaceSplitAxis::Horizontal as i32,
            ratio_basis_points: 10_000,
            first: None,
            second: None,
        })),
        second: Some(Box::new(WorkspaceLayoutState {
            pane_id: 8,
            split_axis: WorkspaceSplitAxis::Horizontal as i32,
            ratio_basis_points: 10_000,
            first: None,
            second: None,
        })),
    });
    workspace
}

#[test]
fn fresh_boot_consumes_saved_symbol_timeframe_layout_and_active_pane() {
    let unique = format!(
        "aeris-workspace-boot-consumption-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock is after epoch")
            .as_nanos()
    );
    let directory = std::env::temp_dir().join(unique);
    let path = directory.join("workspace-state.pb");
    let workspace = saved_workspace_boot_fixture();

    super::local_state::save_workspace_fixture(&workspace, &path).expect("workspace fixture saves");
    let restored =
        super::local_state::load_workspace_fixture(&path).expect("workspace fixture loads");
    let shell_plan = super::terminal_view::restored_workspace_shell_plan(&restored);
    let plan = super::engine_market_worker::restored_workspace_boot_plan(&restored)
        .expect("restored workspace builds the production boot plan");

    assert_eq!(shell_plan.active_workspace_id, 42);
    // The revisions stay on the restored document, which seeds the writer directly.
    assert_eq!(restored.workspace_revision, 9);
    assert_eq!(restored.layout_generation, 17);
    assert_eq!(shell_plan.workspace_tabs[0].active_pane_id, 8);
    assert_eq!(
        shell_plan.workspace_tabs[0].layout,
        Some(WorkspaceLayoutState {
            pane_id: 0,
            split_axis: WorkspaceSplitAxis::Vertical as i32,
            ratio_basis_points: 4_000,
            first: Some(Box::new(WorkspaceLayoutState {
                pane_id: 7,
                split_axis: WorkspaceSplitAxis::Horizontal as i32,
                ratio_basis_points: 10_000,
                first: None,
                second: None,
            })),
            second: Some(Box::new(WorkspaceLayoutState {
                pane_id: 8,
                split_axis: WorkspaceSplitAxis::Horizontal as i32,
                ratio_basis_points: 10_000,
                first: None,
                second: None,
            })),
        })
    );
    assert_eq!(plan.panes.len(), 2);

    verify_restored_markets(&plan);
    std::fs::remove_dir_all(&directory).expect("workspace boot fixture cleanup");
}

fn verify_restored_markets(plan: &super::engine_market_worker::RestoredWorkspaceBootPlan) {
    for (pane, id, symbol, interval, viewport) in [
        (&plan.panes[0], 7, "ETH", ChartInterval::Minute5, (100, 200)),
        (&plan.panes[1], 8, "SOL", ChartInterval::Hour1, (300, 400)),
    ] {
        assert_eq!(pane.workspace_id, 42);
        assert_eq!(pane.pane_id, id);
        assert_eq!(pane.consumer_id, id + 10);
        let instrument = pane.instrument.as_ref().expect("saved instrument");
        assert_eq!(
            instrument.instrument_id,
            format!("hyperliquid:perp:{symbol}")
        );
        assert_eq!(instrument.display_symbol, format!("{symbol}-USDC"));
        assert_eq!(pane.interval, interval);
        assert_eq!(pane.restored_viewport, Some(viewport));
        assert_eq!(pane.generation, 6);
    }
}

#[test]
fn workspace_viewport_persistence_ignores_automatic_live_scrolling() {
    let restored = Some((100, 200));
    let current = Some((300, 400));
    assert_eq!(
        durable_workspace_viewport(restored, false, false, current),
        restored
    );
    assert_eq!(
        durable_workspace_viewport(restored, true, true, current),
        None
    );
    assert_eq!(
        durable_workspace_viewport(restored, true, false, current),
        current
    );
}

#[test]
fn watchlist_drag_reflows_continuously_at_row_midpoints() {
    let body_top = 100.0;
    let cursor_offset = super::WATCHLIST_ROW_HEIGHT / 2.0;
    assert_eq!(
        watchlist_drag_destination(body_top + cursor_offset, body_top, 0.0, cursor_offset, 5,),
        Some(0)
    );
    assert_eq!(
        watchlist_drag_destination(
            body_top + cursor_offset + super::WATCHLIST_ROW_HEIGHT / 2.0,
            body_top,
            0.0,
            cursor_offset,
            5,
        ),
        Some(1)
    );
    let drag = WatchlistDragState {
        provider: "hyperliquid".to_string(),
        instrument_id: "hyperliquid:perp:BTC".to_string(),
        cursor_offset_y: cursor_offset,
        pointer_y: Some(body_top + cursor_offset + super::WATCHLIST_ROW_HEIGHT + 7.0),
        body_top,
        scroll_offset_y: 0.0,
    };
    assert_eq!(
        watchlist_drag_translation(Some(&drag), "hyperliquid", "hyperliquid:perp:BTC", 1,),
        Some(7.0)
    );
    assert_eq!(
        watchlist_drag_translation(Some(&drag), "hyperliquid", "hyperliquid:perp:ETH", 1),
        None
    );

    let scroll_offset = -60.0;
    assert_eq!(
        watchlist_drag_destination(
            body_top + scroll_offset + 3.0 * super::WATCHLIST_ROW_HEIGHT + cursor_offset,
            body_top,
            scroll_offset,
            cursor_offset,
            5,
        ),
        Some(3)
    );
}

#[test]
fn publication_is_ready_only_after_bridge_acceptance_without_recovery() {
    assert_eq!(publication_chart_state(true, false), ChartState::Ready);
    assert_eq!(publication_chart_state(false, true), ChartState::Recovering);
    assert_eq!(publication_chart_state(true, true), ChartState::Recovering);
}

#[test]
fn catalog_rejections_preserve_search_and_selection_generation_order_bookains() {
    assert_eq!(
        catalog_rejection_order_bookain(ProviderCatalogCommand::Search),
        CatalogCommandOrderBookain::Search
    );
    assert_eq!(
        catalog_rejection_order_bookain(ProviderCatalogCommand::Selection),
        CatalogCommandOrderBookain::Selection
    );
}

#[test]
fn symbol_input_searches_only_on_change_events() {
    assert_eq!(
        symbol_input_action(&InputEvent::Change),
        SymbolInputAction::Search
    );
    assert_eq!(
        symbol_input_action(&InputEvent::PressEnter {
            secondary: false,
            shift: false,
        }),
        SymbolInputAction::Submit
    );
    assert_eq!(
        symbol_input_action(&InputEvent::Focus),
        SymbolInputAction::Ignore
    );
    assert_eq!(
        symbol_input_action(&InputEvent::Blur),
        SymbolInputAction::Ignore
    );
}

#[test]
fn enter_closes_only_for_an_available_provider_selection() {
    assert_eq!(
        symbol_submit_decision(3, 1),
        SymbolSubmitDecision::Select(1)
    );
    assert_eq!(symbol_submit_decision(0, 0), SymbolSubmitDecision::Search);
    assert_eq!(symbol_submit_decision(1, 2), SymbolSubmitDecision::Search);
    assert_eq!(
        symbol_submit_decision(2, 0),
        SymbolSubmitDecision::Select(0)
    );
}

#[test]
fn instrument_menu_highlights_only_the_live_market_until_keyboard_moves() {
    assert!(instrument_row_highlighted(true, 4, 0, false));
    assert!(
        !instrument_row_highlighted(false, 0, 0, false),
        "opening the menu must not paint catalog index 0 as the live stream"
    );
    assert!(instrument_row_highlighted(false, 0, 0, true));
    assert!(!instrument_row_highlighted(true, 4, 0, true));
    assert!(instrument_row_highlighted(true, 4, 4, true));
}

fn instrument_menu_entry(
    label: &str,
    checked: bool,
    action: InstrumentMenuAction,
) -> InstrumentMenuEntry {
    InstrumentMenuEntry {
        provider: ProviderId("rithmic"),
        label: label.into(),
        description: None,
        detail: None,
        checked,
        action,
    }
}

const fn search_result(index: usize) -> InstrumentMenuSelection {
    InstrumentMenuSelection::SearchResult {
        provider: ProviderId("rithmic"),
        index,
    }
}

#[test]
fn instrument_menu_index_follows_the_checked_live_market() {
    let entries = [
        instrument_menu_entry(
            "BTC/USD",
            false,
            InstrumentMenuAction::Select(search_result(0)),
        ),
        instrument_menu_entry(
            "ETH/USD",
            true,
            InstrumentMenuAction::Select(search_result(1)),
        ),
    ];
    assert_eq!(current_instrument_menu_index(&entries), Some(1));
    assert_eq!(
        current_instrument_menu_index(&[instrument_menu_entry(
            "AAVE/USD",
            false,
            InstrumentMenuAction::Select(search_result(0)),
        )]),
        None
    );
}

#[test]
fn the_first_selectable_instrument_skips_product_rows() {
    let product = crate::desktop::symbol_browser::ProductKey {
        provider: ProviderId("rithmic"),
        code: "NQ".into(),
        exchange: "CME".into(),
    };
    let entries = [
        instrument_menu_entry("NQ", false, InstrumentMenuAction::OpenProduct(product)),
        instrument_menu_entry(
            "NQZ6",
            false,
            InstrumentMenuAction::Select(search_result(0)),
        ),
    ];
    assert_eq!(first_selectable_instrument_index(&entries), Some(1));
    assert_eq!(first_selectable_instrument_index(&entries[..1]), None);
}

#[test]
fn hyperliquid_catalog_rejections_never_name_rithmic() {
    for reason in [
        ProviderCatalogRejectionReason::SearchRejected,
        ProviderCatalogRejectionReason::SupersededSearch,
        ProviderCatalogRejectionReason::InstrumentUnavailable,
        ProviderCatalogRejectionReason::SubscriptionRejected,
        ProviderCatalogRejectionReason::DispatchUnavailable,
        ProviderCatalogRejectionReason::SearchTimedOut,
        ProviderCatalogRejectionReason::SelectionTimedOut,
        ProviderCatalogRejectionReason::Unspecified,
    ] {
        for command in [
            ProviderCatalogCommand::Search,
            ProviderCatalogCommand::Selection,
        ] {
            let message = catalog_rejection_message(reason, command, ProviderId("hyperliquid"));
            assert!(!message.contains("Rithmic"), "{message}");
        }
    }
    assert_eq!(
        catalog_rejection_message(
            ProviderCatalogRejectionReason::SearchTimedOut,
            ProviderCatalogCommand::Search,
            ProviderId("rithmic"),
        ),
        "The Rithmic market search timed out; try again"
    );
    assert_eq!(
        catalog_rejection_message(
            ProviderCatalogRejectionReason::SelectionTimedOut,
            ProviderCatalogCommand::Selection,
            ProviderId("rithmic"),
        ),
        "The Rithmic market selection timed out; try again"
    );
}

#[test]
fn persisted_calendar_intervals_use_stable_chart_interval_labels() {
    assert_eq!(
        aeris_market_runtime::persisted_interval(ChartInterval::Week1.label()),
        Some(ChartInterval::Week1)
    );
    assert_eq!(
        aeris_market_runtime::persisted_interval(ChartInterval::Month1.label()),
        Some(ChartInterval::Month1)
    );
    assert!(super::provider_intervals(ProviderId("rithmic")).contains(&ChartInterval::Month1));
}

#[test]
fn bridge_recovery_replaces_ready_after_deferred_gap_validation() {
    assert_eq!(
        reconciled_bridge_state(ChartState::Ready, true),
        ChartState::Recovering
    );
    assert_eq!(
        reconciled_bridge_state(ChartState::Stale, true),
        ChartState::Stale
    );
}

#[test]
fn disconnected_provider_keeps_retained_chart_visible_and_stale() {
    let presentation =
        ProviderConnectionPresentation::from_connection(FeedConnectionState::Disconnected);
    assert_eq!(presentation, ProviderConnectionPresentation::Offline);
    assert_eq!(presentation.chart_state(true), Some(ChartState::Stale));
    assert_eq!(presentation.chart_state(false), None);
    let mut retained_chart_state = presentation
        .chart_state(true)
        .expect("offline retained chart becomes stale");
    assert_eq!(retained_chart_state, ChartState::Stale);
    retained_chart_state =
        ProviderConnectionPresentation::from_connection(FeedConnectionState::Recovering)
            .chart_state(true)
            .expect("the same retained chart advances to reconnecting");
    assert_eq!(retained_chart_state, ChartState::Recovering);
    assert_eq!(
        ProviderConnectionPresentation::from_connection(FeedConnectionState::Recovering)
            .chart_state(true),
        Some(ChartState::Recovering)
    );
    assert_eq!(
        ProviderConnectionPresentation::from_connection(FeedConnectionState::Streaming),
        ProviderConnectionPresentation::None
    );
}

#[test]
fn terminal_session_stop_is_a_truthful_chart_error_with_or_without_data() {
    let stopped = ProviderConnectionPresentation::from_connection(FeedConnectionState::Stopped);
    assert_eq!(stopped.chart_state(true), Some(ChartState::Error));
    assert_eq!(stopped.chart_state(false), Some(ChartState::Error));
    assert_eq!(
        chart_surface_notice(
            stopped.chart_state(true).expect("stopped chart state"),
            true,
            false,
            "Rithmic market worker stopped",
        )
        .expect("retained chart error notice")
        .placement,
        ChartNoticePlacement::Corner
    );
    assert_eq!(
        chart_surface_notice(
            stopped.chart_state(false).expect("stopped chart state"),
            false,
            false,
            "Rithmic market worker stopped",
        )
        .expect("empty chart error notice")
        .placement,
        ChartNoticePlacement::Center
    );
}

#[test]
fn catalog_rejection_lane_comes_from_the_runtime_not_the_reason() {
    for (selection, expected) in [
        (false, ProviderCatalogCommand::Search),
        (true, ProviderCatalogCommand::Selection),
    ] {
        let event = aeris_market_runtime::MarketRuntimeEvent::ProviderCatalogRejected {
            rejection: aeris_market_runtime::ProviderCatalogRejected {
                consumer_id: 1,
                provider: "rithmic".into(),
                provider_generation: None,
                command_generation: 3,
                reason: ProviderCatalogRejectionReason::DispatchUnavailable,
            },
            selection,
        };
        assert!(matches!(
            project_provider_catalog_event(event),
            Some(ProviderCatalogEvent::CommandRejected {
                command,
                ..
            }) if command == expected
        ));
    }
}

#[test]
fn first_connection_is_not_presented_as_recovery() {
    let discovering = stabilized_connection_state(
        Some(FeedConnectionState::Discovering),
        FeedConnectionState::Discovering,
    );
    assert_eq!(discovering, FeedConnectionState::Discovering);
    let ready = stabilized_connection_state(Some(discovering), FeedConnectionState::Authenticating);
    assert_eq!(ready, FeedConnectionState::Authenticating);
}

#[test]
fn gpui_theme_attachment_preserves_alpha() {
    let attached = gpui_color(ThemeColor::from_rgb8(240, 240, 240).with_alpha(19.0 / 255.0));
    assert!((attached.a - 19.0 / 255.0).abs() < f32::EPSILON);
}

/// A switch leaves the previous chart on screen so the surface never goes
/// blank. That chart is real market data from the market the trader just
/// left, so it has to be covered and named — a corner spinner over live
/// candles reads as the new selection already streaming.
#[test]
fn a_superseded_chart_is_covered_and_named_not_left_looking_current() {
    let switching =
        chart_surface_notice(ChartState::Loading, true, true, "Loading 5m market history")
            .expect("a switch in flight is announced");
    assert_eq!(switching.placement, ChartNoticePlacement::Center);
    assert_eq!(
        switching.detail.as_deref(),
        Some("Loading 5m market history")
    );

    // A repair behind the chart the trader is actually looking at is
    // different: it stays out of the way.
    let repairing = chart_surface_notice(ChartState::Loading, true, false, "repairing coverage")
        .expect("a repair is announced");
    assert_eq!(repairing.placement, ChartNoticePlacement::Corner);
}

#[test]
fn engine_switch_keeps_partial_replacement_covered_until_handoff_is_current() {
    let mut pane = super::chart_pane_controller::ChartPaneController::default();
    pane.chart_installed();
    pane.request(2);
    assert!(!pane.chart_needs_replacement());
    assert!(pane.selection_in_progress());
    assert!(pane.accept(2));
    pane.remember_previous_selection(None, ChartInterval::Minute1);
    assert!(pane.chart_needs_replacement());
    assert!(pane.selection_in_progress());
    pane.chart_installed();
    assert!(!pane.chart_needs_replacement());
    assert!(pane.selection_in_progress());
    pane.finish_replacement();
    assert!(!pane.selection_in_progress());
}

#[test]
fn worker_stop_preserves_a_concrete_startup_error() {
    assert_eq!(
        chart_status_detail(
            ChartState::Error,
            FeedConnectionState::Stopped,
            Some(ChartFailure::UnsupportedProvider),
            None,
        ),
        ChartFailure::UnsupportedProvider.detail()
    );
    assert_eq!(
        chart_status_detail(ChartState::Error, FeedConnectionState::Stopped, None, None),
        "Market worker stopped."
    );
}

#[test]
fn connection_indicator_is_transport_only() {
    let theme = super::AerisTheme::dark();
    let colors = theme.colors;
    let live = connection_presentation(ProviderId("rithmic"), FeedConnectionState::Streaming, None);
    assert_eq!(live.provider, "Rithmic");
    assert_eq!(live.status, "Live");
    assert_eq!(live.latency, "Measuring…");
    assert_eq!((live.color)(&theme), colors.positive);

    let recovering = connection_presentation(
        ProviderId("rithmic"),
        FeedConnectionState::Recovering,
        Some(18_000_000),
    );
    assert_eq!(recovering.status, "Reconnecting");
    assert_eq!(recovering.latency, "Measuring…");
    assert_eq!((recovering.color)(&theme), colors.warning);

    let offline = connection_presentation(
        ProviderId("rithmic"),
        FeedConnectionState::Disconnected,
        Some(18_000_000),
    );
    assert_eq!(offline.status, "Offline");
    assert_eq!(offline.latency, "Measuring…");
    assert_eq!((offline.color)(&theme), colors.danger);

    for state in [
        FeedConnectionState::Discovering,
        FeedConnectionState::Authenticating,
    ] {
        let connecting = connection_presentation(ProviderId("rithmic"), state, None);
        assert_eq!((connecting.color)(&theme), colors.warning);
    }
    let stopped =
        connection_presentation(ProviderId("rithmic"), FeedConnectionState::Stopped, None);
    assert_eq!((stopped.color)(&theme), colors.danger);
}

#[test]
fn header_market_dot_shows_session_only_while_the_feed_is_live() {
    use aeris_market_runtime::{MarketSessionPhase, MarketSessionSource, MarketSessionStatus};
    const MINUTE: i64 = 60_000_000_000;
    let theme = super::AerisTheme::dark();
    let colors = theme.colors;
    let mut status = MarketSessionStatus {
        instrument_id: "rithmic:Future:ESZ6:CME".into(),
        phase: MarketSessionPhase::Regular,
        source: MarketSessionSource::ProviderCalendar,
        session_start_unix_nanos: Some(0),
        session_end_unix_nanos: Some(134 * MINUTE),
        next_open_unix_nanos: Some(1_440 * MINUTE),
    };
    let present = |state, status: &MarketSessionStatus| {
        connection_presentation(ProviderId("rithmic"), state, None).with_market(
            state == FeedConnectionState::Streaming,
            Some(status),
            aeris_chart_integration::DEFAULT_TIME_ZONE,
            0,
        )
    };

    let open = present(FeedConnectionState::Streaming, &status);
    assert_eq!((open.color)(&theme), colors.positive);
    assert_eq!(
        open.market_rows,
        vec![
            ("Market", "Open".to_string()),
            ("Session", "00:00–02:14 Etc/UTC".to_string()),
            ("Closes in", "2h 14m".to_string()),
        ]
    );
    // Feed health outranks the market phase.
    let reconnecting = present(FeedConnectionState::Recovering, &status);
    assert_eq!((reconnecting.color)(&theme), colors.warning);
    assert_eq!(
        (present(FeedConnectionState::Stopped, &status).color)(&theme),
        colors.danger
    );

    status.phase = MarketSessionPhase::PreMarket;
    assert_eq!(
        (present(FeedConnectionState::Streaming, &status).color)(&theme),
        colors.warning
    );
    status.phase = MarketSessionPhase::Closed;
    let closed = present(FeedConnectionState::Streaming, &status);
    assert_eq!((closed.color)(&theme), colors.text_tertiary);
    assert_eq!(
        closed.market_rows.last(),
        Some(&("Opens in", "24h 0m".to_string()))
    );
    status.phase = MarketSessionPhase::AlwaysOpen;
    let always = present(FeedConnectionState::Streaming, &status);
    assert_eq!((always.color)(&theme), colors.positive);
    assert_eq!(always.market_rows[0], ("Market", "Open 24/7".to_string()));
}

#[test]
fn reconnect_retry_states_do_not_flicker_back_to_offline() {
    assert_eq!(
        stabilized_connection_state(
            Some(FeedConnectionState::Streaming),
            FeedConnectionState::Disconnected,
        ),
        FeedConnectionState::Disconnected
    );
    assert_eq!(
        stabilized_connection_state(
            Some(FeedConnectionState::Disconnected),
            FeedConnectionState::Discovering,
        ),
        FeedConnectionState::Recovering
    );
    assert_eq!(
        stabilized_connection_state(
            Some(FeedConnectionState::Recovering),
            FeedConnectionState::Disconnected,
        ),
        FeedConnectionState::Recovering
    );
    assert_eq!(
        stabilized_connection_state(
            Some(FeedConnectionState::Recovering),
            FeedConnectionState::Streaming,
        ),
        FeedConnectionState::Streaming
    );
    assert_eq!(
        connectivity_chart_state(ChartState::Ready, FeedConnectionState::Recovering, true,),
        ChartState::Recovering
    );
    assert_eq!(
        connectivity_chart_state(ChartState::Error, FeedConnectionState::Disconnected, true,),
        ChartState::Stale
    );
}

#[test]
fn header_lifecycle_values_are_truthfully_labeled() {
    let rithmic = connection_presentation(
        ProviderId("rithmic"),
        FeedConnectionState::Streaming,
        Some(18_400_000),
    );
    assert_eq!(rithmic.provider, "Rithmic");
    assert_eq!(rithmic.status, "Live");
    assert_eq!(rithmic.latency, "18.4 ms RTT");

    let hyperliquid = connection_presentation(
        ProviderId("hyperliquid"),
        FeedConnectionState::Streaming,
        Some(900_000),
    );
    assert_eq!(hyperliquid.provider, "Hyperliquid");
    assert_eq!(hyperliquid.status, "Live");
    assert_eq!(hyperliquid.latency, "0.9 ms RTT");
    let controls = HeaderControls::from_state(true, true).with_chart_controls(true);
    assert!(controls.enabled(HeaderControls::INSTRUMENT));
    assert!(controls.enabled(HeaderControls::SERIES));
    assert!(controls.enabled(HeaderControls::INDICATOR));
    assert!(controls.enabled(HeaderControls::CHART_TYPE));
}

#[test]
fn chart_controls_follow_retained_data_instead_of_transient_chart_state() {
    let retained_chart_controls = HeaderControls::from_state(true, false).with_chart_controls(true);
    assert!(retained_chart_controls.enabled(HeaderControls::INDICATOR));
    assert!(retained_chart_controls.enabled(HeaderControls::CHART_TYPE));

    let empty_chart_controls = HeaderControls::from_state(true, false).with_chart_controls(false);
    assert!(!empty_chart_controls.enabled(HeaderControls::INDICATOR));
    assert!(!empty_chart_controls.enabled(HeaderControls::CHART_TYPE));
}

#[test]
fn chart_context_menu_stays_inside_the_window() {
    let viewport = size(px(800.0), px(600.0));
    let width = px(super::CHART_ACTION_MENU_MIN_WIDTH);
    let extent = size(
        width,
        px(super::chart_context_menus::chart_action_height(true, 4)),
    );
    assert_eq!(extent, size(px(188.0), px(254.0)));
    assert_eq!(
        px(super::chart_context_menus::chart_action_height(false, 0)),
        px(112.0)
    );
    let overflow = clamp_chart_context_menu_origin(point(px(2000.0), px(2000.0)), viewport, extent);
    assert!(overflow.x + width <= px(800.0) - px(OVERLAY_EDGE_MARGIN));
    assert_eq!(
        overflow.y,
        px(600.0 - OVERLAY_EDGE_MARGIN - 254.0),
        "the full menu includes paired splits, a separator and four optional actions"
    );
    assert_eq!(
        clamp_chart_context_menu_origin(
            point(px(-20.0), px(-20.0)),
            size(px(800.0), px(600.0)),
            extent
        ),
        point(px(OVERLAY_EDGE_MARGIN), px(OVERLAY_EDGE_MARGIN))
    );

    // Context menus keep their 1x design size on large screens.
    let large = size(px(3840.0), px(2160.0));
    let overflow = clamp_chart_context_menu_origin(point(px(9000.0), px(9000.0)), large, extent);
    assert_eq!(
        overflow.x,
        px(3840.0) - width - px(OVERLAY_EDGE_MARGIN),
        "a large viewport does not widen the menu"
    );
}

#[test]
fn capture_chart_submenu_opens_beside_its_row_inside_the_window() {
    let viewport = size(px(1200.0), px(800.0));
    let root = point(px(100.0), px(100.0));
    let right = super::clamp_chart_capture_flyout_origin(
        root,
        px(super::CHART_ACTION_MENU_MIN_WIDTH),
        viewport,
    );
    assert_eq!(
        right.x,
        root.x + px(super::CHART_ACTION_MENU_MIN_WIDTH) + px(super::CHART_CAPTURE_FLYOUT_GAP)
    );
    assert_eq!(
        right.y,
        root.y + px(52.0),
        "the menu has no dividers above the capture row"
    );

    let near_right_edge = point(
        px(1200.0 - super::CHART_ACTION_MENU_MIN_WIDTH - 8.0),
        px(100.0),
    );
    let left = super::clamp_chart_capture_flyout_origin(
        near_right_edge,
        px(super::CHART_ACTION_MENU_MIN_WIDTH),
        viewport,
    );
    assert_eq!(
        left.x,
        near_right_edge.x
            - px(super::CHART_CAPTURE_FLYOUT_WIDTH)
            - px(super::CHART_CAPTURE_FLYOUT_GAP)
    );

    let bottom = point(px(100.0), px(790.0));
    let clamped = super::clamp_chart_capture_flyout_origin(
        bottom,
        px(super::CHART_ACTION_MENU_MIN_WIDTH),
        viewport,
    );
    assert!(
        clamped.y + px(super::chart_context_menus::CAPTURE_HEIGHT)
            <= px(800.0 - OVERLAY_EDGE_MARGIN)
    );
}

#[test]
fn chart_context_remove_actions_use_destructive_color() {
    use super::ChartContextAction as Action;
    for action in [
        Action::ClearDrawings,
        Action::ClearIndicators,
        Action::Close,
    ] {
        assert!(action.is_destructive());
    }
    for action in [Action::CopyPrice, Action::Reset, Action::Settings] {
        assert!(!action.is_destructive());
    }
    let items = super::chart_context_menu_items(super::ChartContextMenuState {
        pane_count: 1,
        flags: 0,
    });
    assert_eq!(
        (items[0].action, items[0].icon),
        (Action::Reset, super::HugeIcon::RefreshV2)
    );
    assert_eq!(items[1].icon, super::HugeIcon::Copy);
    assert_eq!(items[1].label, "Copy price");
    assert!(!items[1].enabled);
    assert_eq!(items[1].action, Action::CopyPrice);
    let copy_ready = super::chart_context_menu_items(super::ChartContextMenuState {
        pane_count: 1,
        flags: super::ChartContextMenuState::COPY_PRICE,
    });
    assert!(copy_ready[1].enabled);
    assert_eq!(items[2].action, super::ChartContextAction::CaptureMenu);
    assert_eq!(items[2].label, "Capture chart");
    assert!(!items[2].enabled);
    verify_capture_actions();
    let trash = items
        .into_iter()
        .filter(|item| item.action.is_destructive())
        .map(|item| item.icon)
        .collect::<Vec<_>>();
    assert_eq!(
        trash,
        [
            super::HugeIcon::Trash,
            super::HugeIcon::Trash,
            super::HugeIcon::CloseBold
        ]
    );
}

fn verify_capture_actions() {
    let ready = super::ChartContextMenuState {
        pane_count: 1,
        flags: super::ChartContextMenuState::READY,
    };
    assert!(super::chart_context_menu_items(ready)[2].enabled);
    let capture_menu = super::chart_capture_menu_items(ready);
    assert_eq!(
        capture_menu.map(|item| item.action),
        [
            super::ChartContextAction::CopyCapture,
            super::ChartContextAction::SaveCapture
        ]
    );
    assert!(capture_menu.iter().all(|item| item.enabled));
}

#[test]
fn chrome_menus_shrink_to_fit_a_small_viewport() {
    let chrome_height = 44.0;
    let roomy = chrome_menu_extent(size(px(1440.0), px(900.0)), chrome_height);
    assert!((roomy.width - CHROME_MENU_WIDTH).abs() < f32::EPSILON);
    assert!((roomy.list_height - CHROME_MENU_LIST_HEIGHT).abs() < f32::EPSILON);

    let cramped = chrome_menu_extent(size(px(800.0), px(600.0)), chrome_height);
    assert!(cramped.width < CHROME_MENU_WIDTH);
    assert!(cramped.width + OVERLAY_EDGE_MARGIN * 2.0 <= 800.0);
    assert!(cramped.list_height < CHROME_MENU_LIST_HEIGHT);
    let drawn = CHROME_MENU_SEARCH_HEIGHT + cramped.list_height;
    assert!(drawn + chrome_height + OVERLAY_EDGE_MARGIN * 2.0 <= 600.0);
    assert!(drawn <= CHROME_MENU_MAX_HEIGHT);
}

#[test]
fn chrome_menus_keep_their_design_size_on_a_large_viewport() {
    let large = chrome_menu_extent(size(px(3840.0), px(2160.0)), 44.0);
    assert!((large.width - CHROME_MENU_WIDTH).abs() < f32::EPSILON);
    assert!((large.list_height - CHROME_MENU_LIST_HEIGHT).abs() < f32::EPSILON);
}

#[test]
fn chrome_menus_never_exceed_a_tiny_viewport() {
    let tiny = chrome_menu_extent(size(px(240.0), px(180.0)), 44.0);
    assert!(tiny.width <= 240.0);
    assert!(tiny.list_height >= 0.0);
    assert!(CHROME_MENU_SEARCH_HEIGHT + tiny.list_height <= 180.0 - 44.0);
}

#[test]
fn header_history_controls_gate_on_their_own_half_of_the_stack() {
    use super::{ChartHistoryControl, ChartHistoryState};

    let empty = ChartHistoryState::default();
    assert!(!ChartHistoryControl::Undo.enabled(empty));
    assert!(!ChartHistoryControl::Redo.enabled(empty));

    let undo_only = ChartHistoryState {
        can_undo: true,
        can_redo: false,
    };
    assert!(ChartHistoryControl::Undo.enabled(undo_only));
    assert!(
        !ChartHistoryControl::Redo.enabled(undo_only),
        "redo must stay disabled while nothing has been reversed"
    );

    assert_ne!(
        ChartHistoryControl::Undo.id(),
        ChartHistoryControl::Redo.id()
    );
    assert_eq!(ChartHistoryControl::Undo.icon(), super::HugeIcon::Undo);
    assert_eq!(ChartHistoryControl::Redo.icon(), super::HugeIcon::Redo);
}

#[test]
fn anchored_menus_slide_back_inside_the_window() {
    let viewport = size(px(800.0), px(600.0));
    let flush_right = clamp_anchored_menu_left(px(760.0), viewport, TIMEFRAME_MENU_WIDTH);
    assert!(
        flush_right + px(TIMEFRAME_MENU_WIDTH) <= px(800.0) - px(OVERLAY_EDGE_MARGIN),
        "a trigger near the right edge must not push the panel off-screen"
    );
    assert_eq!(
        clamp_anchored_menu_left(px(120.0), viewport, TIMEFRAME_MENU_WIDTH),
        px(120.0),
        "a panel that already fits keeps its anchored position"
    );
    assert_eq!(
        clamp_anchored_menu_left(px(40.0), size(px(100.0), px(600.0)), TIMEFRAME_MENU_WIDTH),
        px(0.0),
        "a panel wider than the window pins to the left edge rather than going negative"
    );
}

#[test]
fn price_axis_menu_stays_inside_the_window() {
    let overflow = clamp_price_axis_menu_origin(
        point(px(2000.0), px(2000.0)),
        size(px(800.0), px(600.0)),
        false,
    );
    let width = px(CHART_CONTEXT_MENU_WIDTH);
    assert!(overflow.x >= px(OVERLAY_EDGE_MARGIN));
    assert!(overflow.y >= px(OVERLAY_EDGE_MARGIN));
    assert!(overflow.x + width <= px(800.0) - px(OVERLAY_EDGE_MARGIN));
    assert!(overflow.y <= px(600.0) - px(OVERLAY_EDGE_MARGIN));
}

#[test]
fn price_axis_menu_opens_into_the_chart() {
    let width = px(CHART_CONTEXT_MENU_WIDTH);
    let right_axis = clamp_price_axis_menu_origin(
        point(px(780.0), px(200.0)),
        size(px(800.0), px(600.0)),
        false,
    );
    assert!(right_axis.x + width + px(PRICE_AXIS_MENU_GAP) <= px(780.0));
    assert!(right_axis.x >= px(OVERLAY_EDGE_MARGIN));

    let left_axis =
        clamp_price_axis_menu_origin(point(px(24.0), px(200.0)), size(px(800.0), px(600.0)), true);
    assert!(left_axis.x >= px(24.0) + px(PRICE_AXIS_MENU_GAP));
    assert!(left_axis.x + width <= px(800.0) - px(OVERLAY_EDGE_MARGIN));
}

#[test]
fn price_axis_menu_compacts_labels_and_lines_into_flyouts() {
    let state = PriceAxisMenuState {
        flags: PriceAxisMenuState::PRICE_LINE
            | PriceAxisMenuState::LAST_VALUE
            | PriceAxisMenuState::TITLE
            | PriceAxisMenuState::COUNTDOWN
            | PriceAxisMenuState::INDICATOR_NAMES
            | PriceAxisMenuState::INDICATOR_VALUES
            | PriceAxisMenuState::INDICATOR_PRICE_LINES
            | PriceAxisMenuState::AUTO_SCALE
            | PriceAxisMenuState::ALIGN_LABELS,
        mode: 0,
        left: false,
        precision: None,
    };
    assert_eq!(
        price_axis_root_rows(PriceAxisMenuFlyout::None, state).map(PriceAxisMenuRow::label),
        [
            "Labels",
            "Lines",
            "Auto scale",
            "Invert scale",
            "Scale mode",
            "Y-axis",
            "Precision",
        ]
    );
    verify_axis_labels(state);
    verify_axis_lines(state);
}

fn verify_axis_labels(state: PriceAxisMenuState) {
    let labels = price_axis_flyout_rows(PriceAxisMenuFlyout::Labels, state);
    assert_eq!(
        labels
            .iter()
            .copied()
            .map(PriceAxisMenuRow::label)
            .collect::<Vec<_>>(),
        [
            "Symbol name label",
            "Symbol last price label",
            "Symbol previous day close price label",
            "Pre/post/night market price label",
            "High and low price labels",
            "Bid and ask labels",
            "Indicators and financials name labels",
            "Indicators and financials value labels",
            "Countdown to bar close",
            "No overlapping labels",
        ]
    );
    assert!(labels.iter().all(|row| {
        ![
            "Symbol previous day close price label",
            "Pre/post/night market price label",
            "High and low price labels",
        ]
        .contains(&row.label())
            || !row.enabled()
    }));
}

fn verify_axis_lines(state: PriceAxisMenuState) {
    let lines = price_axis_flyout_rows(PriceAxisMenuFlyout::Lines, state);
    assert_eq!(
        lines
            .iter()
            .copied()
            .map(PriceAxisMenuRow::label)
            .collect::<Vec<_>>(),
        [
            "Price line",
            "Previous day close price line",
            "Pre/post/night market price line",
            "High and low price lines",
            "Bid and ask lines",
            "Indicators and financials price lines",
        ]
    );
    assert!(lines.iter().all(|row| {
        ![
            "Previous day close price line",
            "Pre/post/night market price line",
            "High and low price lines",
        ]
        .contains(&row.label())
            || !row.enabled()
    }));
}

#[test]
fn side_panel_controls_keep_stable_labels_and_explicit_destinations() {
    assert_eq!(SidePanel::OrderBook.title(), "Order Book");
    assert_eq!(
        aeris_desktop::command_registry::command(
            aeris_desktop::command_registry::CommandId::ToggleOrderBook
        )
        .title
        .get(),
        "Order book"
    );
    assert_eq!(SidePanel::Watchlist.title(), "Watchlist");
    assert_eq!(
        aeris_desktop::command_registry::command(
            aeris_desktop::command_registry::CommandId::ToggleWatchlist
        )
        .title
        .get(),
        "Watchlist"
    );
}

#[test]
fn time_sales_is_an_independent_market_panel_with_a_stable_persisted_bit() {
    assert_eq!(SidePanel::TimeSales.title(), "Time & Sales");
    assert_eq!(
        aeris_desktop::command_registry::command(
            aeris_desktop::command_registry::CommandId::ToggleTimeSales
        )
        .title
        .get(),
        "Time & Sales"
    );
    assert!(SidePanel::TimeSales.requires_market());
    assert!(!SidePanel::Watchlist.requires_market());

    let mut panels = SidePanelVisibility::default();
    panels.set(SidePanel::TimeSales, true);
    assert!(panels.any(), "Time & Sales docks without the order book");
    assert!(!panels.contains(SidePanel::OrderBook));
    // Layouts saved while Time & Sales lived inside the order book used bit 4.
    assert_eq!(SidePanelVisibility::from_persisted(4), panels);
    assert_eq!(
        SidePanelVisibility::from_persisted(u32::MAX),
        SidePanelVisibility(0b1111)
    );
}

#[test]
fn order_entry_is_its_own_market_panel_that_keeps_the_book_demanded() {
    assert_eq!(SidePanel::OrderEntry.title(), "Order Entry");
    assert_eq!(
        aeris_desktop::command_registry::command(
            aeris_desktop::command_registry::CommandId::ToggleOrderEntry
        )
        .title
        .get(),
        "Order entry"
    );
    assert!(SidePanel::OrderEntry.requires_market());

    let mut panels = SidePanelVisibility::default();
    panels.set(SidePanel::OrderEntry, true);
    assert!(!panels.contains(SidePanel::OrderBook));
    assert_eq!(SidePanelVisibility::from_persisted(8), panels);
    // The ticket trades on the live book frame, so it holds depth demand without the ladder.
    assert!(panels.needs_order_book());

    let mut tape_and_watchlist = SidePanelVisibility::default();
    tape_and_watchlist.set(SidePanel::TimeSales, true);
    tape_and_watchlist.set(SidePanel::Watchlist, true);
    assert!(!tape_and_watchlist.needs_order_book());
}

#[test]
fn closing_the_symbol_menu_preserves_a_pending_watchlist_selection() {
    assert_eq!(
        instrument_target_after_close(SymbolSelectionTarget::Watchlist, true),
        SymbolSelectionTarget::Watchlist
    );
    assert_eq!(
        instrument_target_after_close(SymbolSelectionTarget::Watchlist, false),
        SymbolSelectionTarget::Chart
    );
}

#[test]
fn market_price_presentation_trims_storage_padding_without_losing_precision() {
    assert_eq!(super::market_price_text(13_100_000_000, 8), "131.00");
    assert_eq!(super::market_price_text(7_654_500_000_000, 8), "76545.00");
    assert_eq!(super::market_price_text(9_881_800_000, 8), "98.818");
    assert_eq!(super::market_price_text(-16_500_000, 8), "-0.165");
    assert_eq!(super::market_price_text(123, 0), "123");
}

#[test]
fn average_prices_show_at_the_instrument_grid_precision() {
    let price = |units, scale| aeris_trading::FixedPoint::try_new(units, scale).expect("price");
    let crypto = Some(aeris_instruments::PriceGrid::SignificantFigures {
        figures: 5,
        max_decimals: 6,
    });
    assert_eq!(
        super::grid_price_text(price(9_552_046_429, 8), crypto),
        "95.520"
    );
    assert_eq!(
        super::grid_price_text(price(9_558_500_000, 8), crypto),
        "95.585",
        "a traded price on the grid is unchanged"
    );
    assert_eq!(
        super::grid_price_text(price(7_654_550_000_000, 8), crypto),
        "76546"
    );
    let quarter = Some(aeris_instruments::PriceGrid::Fixed(
        aeris_instruments::InstrumentDecimal::try_new(25, 2).expect("tick"),
    ));
    assert_eq!(
        super::grid_price_text(price(689_612_500, 5), quarter),
        "6896.13",
        "an average between ticks rounds half away from zero"
    );
    assert_eq!(
        super::grid_price_text(
            price(9_552_046_429, 8),
            Some(aeris_instruments::PriceGrid::Unknown)
        ),
        "95.52046429",
        "an unknown grid keeps the exact value"
    );
    assert_eq!(
        super::grid_price_text(price(9_552_046_429, 8), None),
        "95.52046429"
    );
}

fn tick_grid_instrument(price_increment: i64) -> InstallProviderInstrument {
    let mut instrument = super::local_state::fixture_workspace().watchlist_entries[0]
        .instrument
        .clone()
        .expect("default watchlist instrument");
    instrument.price_increment = Some(price_increment);
    instrument
}

#[test]
fn watchlist_prices_keep_the_tick_grid_precision() {
    let equity = tick_grid_instrument(1_000_000);
    assert_eq!(
        super::market_summary_price(21_550_390_000, &equity),
        "215.50"
    );
    assert_eq!(
        super::market_summary_price(36_089_500_000, &equity),
        "360.90"
    );
    assert_eq!(
        super::market_summary_price(19_060_000_000, &equity),
        "190.60"
    );
    assert_eq!(super::market_summary_change(72_130_000, &equity), "+0.72");
    assert_eq!(super::market_summary_change(-36_770_000, &equity), "-0.37");
    assert_eq!(super::market_summary_change(400_000, &equity), "0.00");

    let future = tick_grid_instrument(25_000_000);
    assert_eq!(
        super::market_summary_price(773_800_000_000, &future),
        "7738.00"
    );
    assert_eq!(
        super::market_summary_change(3_375_000_000, &future),
        "+33.75"
    );

    let ungridded = super::local_state::fixture_workspace().watchlist_entries[0]
        .instrument
        .clone()
        .expect("default watchlist instrument");
    assert_eq!(
        super::market_summary_change(13_100_000_000, &ungridded),
        "+131.00"
    );
}

#[test]
fn watchlist_tick_colors_only_the_changed_presented_digits() {
    let equity = tick_grid_instrument(1_000_000);
    let tick = |last, reference| {
        let text = super::market_summary_price(last, &equity);
        super::market_summary_tick(&text, last, reference, &equity)
    };
    let up = tick(24_102_000_000, 24_101_000_000).expect("up tick");
    assert_eq!(up.direction, std::cmp::Ordering::Greater);
    assert_eq!(up.changed_from, 5);
    let down = tick(9_338_000_000, 9_340_000_000).expect("down tick");
    assert_eq!(down.direction, std::cmp::Ordering::Less);
    assert_eq!(down.changed_from, 3);
    let widened = tick(10_000_000_000, 9_999_000_000).expect("new digit");
    assert_eq!(widened.changed_from, 0);
    assert_eq!(tick(21_550_390_000, 21_550_000_000), None);
}

#[test]
fn watchlist_tick_reference_ignores_sub_grid_prints() {
    let mut entry = MarketSummaryEntry::new(
        tick_grid_instrument(1_000_000),
        None,
        None,
        ConsumerResourceClass::Background,
    );
    let bar = |close| MarketBar {
        source_sequence: 1,
        exchange_timestamp_seconds: 100,
        exchange_timestamp_unix_nanos: 100_000_000_000,
        open: close,
        high: close,
        low: close,
        close,
        volume: 10,
    };
    entry.apply_bar(bar(21_550_000_000));
    assert_eq!(entry.tick_reference, None);
    entry.apply_bar(bar(21_550_390_000));
    assert_eq!(entry.tick_reference, None);
    entry.apply_bar(bar(21_545_000_000));
    assert_eq!(entry.tick_reference, Some(21_550_390_000));
}

#[test]
fn watchlist_tracks_current_and_previous_daily_closes_in_timestamp_order() {
    let instrument = super::local_state::fixture_workspace().watchlist_entries[0]
        .instrument
        .clone()
        .expect("default watchlist instrument");
    let mut entry =
        MarketSummaryEntry::new(instrument, None, None, ConsumerResourceClass::Background);
    assert_eq!(entry.resource_class, ConsumerResourceClass::Background);
    entry.set_resource_class(ConsumerResourceClass::Foreground);
    assert_eq!(entry.resource_class, ConsumerResourceClass::Foreground);
    let bar = |sequence, timestamp, close| MarketBar {
        source_sequence: sequence,
        exchange_timestamp_seconds: timestamp,
        exchange_timestamp_unix_nanos: timestamp * 1_000_000_000,
        open: close,
        high: close,
        low: close,
        close,
        volume: 10,
    };

    entry.apply_bar(bar(1, 100, 10_000));
    entry.apply_bar(bar(2, 200, 10_500));
    entry.apply_bar(bar(3, 200, 10_600));
    entry.apply_bar(bar(4, 150, 9_000));

    assert_eq!(entry.previous_close, Some(10_000));
    assert_eq!(entry.last.expect("current bar").close, 10_600);
    let values = entry.values();
    assert_eq!(values.last, Some(10_600));
    assert_eq!(values.change, Some(600));
    assert_eq!(values.change_percent, Some(6.0));

    entry.apply_bar(bar(5, 300, 11_000));
    assert_eq!(entry.previous_close, Some(10_600));
    assert_eq!(entry.last.expect("next daily bar").close, 11_000);
    let values = entry.values();
    assert_eq!(values.change, Some(400));
    assert!((values.change_percent.expect("daily change") - 3.773_584_905_660_377_4).abs() < 1e-12);

    assert_eq!(
        super::market_summary_values(entry.last, Some(0)).change_percent,
        None
    );
}

#[test]
fn market_summary_accepts_only_current_fenced_canonical_bars() {
    use aeris_desktop::test_support::{FixtureMarketEvents, FixtureSeries};
    use aeris_market_runtime::SeriesTailOperation;

    let instrument = super::local_state::fixture_workspace().watchlist_entries[0]
        .instrument
        .clone()
        .expect("default watchlist instrument");
    let route = FixtureSeries {
        series: super::engine_market_worker::series_key(
            &instrument,
            aeris_market_data::ChartInterval::Day1,
        )
        .expect("valid summary series"),
        provider_generation: instrument.session_generation.max(1),
        price_scale: u8::try_from(instrument.price_scale).expect("price scale"),
        quantity_scale: u8::try_from(instrument.quantity_scale).expect("quantity scale"),
    };
    let mut entry =
        MarketSummaryEntry::new(instrument, None, None, ConsumerResourceClass::Background);
    let descriptor = entry.descriptor.as_mut().expect("fixture descriptor");
    descriptor.asset_class = aeris_instruments::InstrumentClass::Future;
    descriptor.currency = Some("USDC".into());
    let events = FixtureMarketEvents::default();
    let bar = |sequence, close| MarketBar {
        source_sequence: sequence,
        exchange_timestamp_seconds: i64::try_from(sequence).expect("sequence") * 86_400,
        exchange_timestamp_unix_nanos: i64::try_from(sequence).expect("sequence")
            * 86_400_000_000_000,
        open: close,
        high: close,
        low: close,
        close,
        volume: 10,
    };

    entry.apply_runtime_publication(events.snapshot(&route, 1, 1, [bar(1, 10_000)]), 1);
    assert_eq!(entry.last.expect("snapshot").close, 10_000);
    entry.apply_runtime_publication(
        events.update(
            &route,
            2,
            2,
            SeriesTailOperation::Append,
            aeris_desktop::test_support::FixtureBar::Closed(bar(2, 99_000)),
        ),
        2,
    );
    assert_eq!(entry.last.expect("retired selection ignored").close, 10_000);
    entry.apply_runtime_publication(
        events.update(
            &route,
            1,
            2,
            SeriesTailOperation::Append,
            aeris_desktop::test_support::FixtureBar::Closed(bar(2, 10_500)),
        ),
        3,
    );
    assert_eq!(entry.last.expect("current tail").close, 10_500);
    assert_eq!(entry.previous_close, Some(10_000));
}

#[test]
fn tab_and_watchlist_share_one_daily_summary_requirement() {
    let instrument = super::local_state::fixture_workspace().watchlist_entries[0]
        .instrument
        .clone()
        .expect("default watchlist instrument");

    let shared = super::workspace_tabs::market_summary_requirements(
        [instrument.clone(), instrument.clone()],
        std::slice::from_ref(&instrument),
        false,
    );
    assert_eq!(
        shared.len(),
        1,
        "duplicate tab/watchlist references must share one daily summary owner"
    );
    assert!(
        shared.values().next().expect("shared summary").1,
        "a visible tab keeps the shared daily summary foreground when the watchlist is hidden"
    );

    let hidden_watchlist_only = super::workspace_tabs::market_summary_requirements(
        std::iter::empty(),
        std::slice::from_ref(&instrument),
        false,
    );
    assert_eq!(hidden_watchlist_only.len(), 1);
    assert!(
        !hidden_watchlist_only
            .values()
            .next()
            .expect("watchlist summary")
            .1,
        "a hidden watchlist alone may release live daily-summary demand"
    );

    let tab_only = super::workspace_tabs::market_summary_requirements([instrument], &[], false);
    assert_eq!(tab_only.len(), 1);
    assert!(
        tab_only.values().next().expect("tab summary").1,
        "a workspace tab requires its daily summary even when the watchlist has no matching row"
    );
}

#[test]
fn pending_market_switch_keeps_the_committed_summary_until_the_marker_arrives() {
    let current = super::local_state::fixture_workspace().watchlist_entries[0]
        .instrument
        .clone()
        .expect("default watchlist instrument");
    let mut previous = current.clone();
    previous.instrument_id = format!("{}:previous", previous.instrument_id);

    assert_eq!(
        super::workspace_tabs::market_summary_instrument_for_switch(Some(&current), None, true),
        Some(current.clone()),
        "pending-before-marker must not retire the still-authoritative current summary"
    );
    assert_eq!(
        super::workspace_tabs::market_summary_instrument_for_switch(
            Some(&current),
            Some(&previous),
            true,
        ),
        Some(previous),
        "after the marker, retained pixels and summary demand both belong to the prior selection"
    );
    assert_eq!(
        super::workspace_tabs::market_summary_instrument_for_switch(Some(&current), None, false),
        Some(current),
    );
}

#[test]
fn watchlist_reordering_moves_both_directions_and_clamps_the_destination() {
    let mut symbols = vec!["BTC", "ETH", "SOL", "DOGE"];
    assert!(super::workspace_tabs::move_item(&mut symbols, 0, 2));
    assert_eq!(symbols, vec!["ETH", "SOL", "BTC", "DOGE"]);
    assert!(super::workspace_tabs::move_item(&mut symbols, 3, 0));
    assert_eq!(symbols, vec!["DOGE", "ETH", "SOL", "BTC"]);
    assert!(super::workspace_tabs::move_item(
        &mut symbols,
        1,
        usize::MAX
    ));
    assert_eq!(symbols, vec!["DOGE", "SOL", "BTC", "ETH"]);
    assert!(!super::workspace_tabs::move_item(&mut symbols, 3, 3));
}

#[test]
fn chart_notice_distinguishes_empty_loading_from_retained_recovery() {
    let loading = chart_surface_notice(
        ChartState::Loading,
        false,
        false,
        "discovering Rithmic Test systems",
    )
    .expect("loading notice");
    assert_eq!(loading.label, "Loading chart");
    assert_eq!(
        loading.detail.as_deref(),
        Some("discovering Rithmic Test systems")
    );
    assert_eq!(loading.placement, ChartNoticePlacement::Center);
    assert_eq!(loading.tone, ChartNoticeTone::Muted);

    let recovery = chart_surface_notice(
        ChartState::Recovering,
        true,
        false,
        "Rithmic Test session will retry",
    )
    .expect("recovery notice");
    assert_eq!(recovery.label, "Reconnecting chart");
    assert_eq!(recovery.placement, ChartNoticePlacement::Corner);
    assert_eq!(recovery.tone, ChartNoticeTone::Warning);
    assert!(chart_surface_notice(ChartState::Ready, true, false, "current").is_none());
}

#[test]
fn chart_error_and_stale_notices_use_truthful_severity() {
    let stale = chart_surface_notice(ChartState::Stale, true, false, "trade stream is silent")
        .expect("stale notice");
    assert_eq!(stale.label, "Chart stale");
    assert_eq!(stale.tone, ChartNoticeTone::Warning);

    let error = chart_surface_notice(
        ChartState::Error,
        false,
        false,
        "Rithmic Test authentication was rejected",
    )
    .expect("error notice");
    assert_eq!(error.label, "Chart unavailable");
    assert_eq!(
        error.detail.as_deref(),
        Some("Rithmic Test authentication was rejected")
    );
    assert_eq!(error.placement, ChartNoticePlacement::Center);
    assert_eq!(error.tone, ChartNoticeTone::Loss);
}

#[test]
fn history_unavailable_notice_distinguishes_live_bars_from_waiting() {
    let waiting = chart_surface_notice(
        ChartState::HistoryUnavailable,
        false,
        false,
        "Waiting for live trades; history will backfill when the provider answers.",
    )
    .expect("waiting notice");
    assert_eq!(waiting.label, "History unavailable");
    assert_eq!(
        waiting.detail.as_deref(),
        Some("Waiting for live trades; history will backfill when the provider answers.")
    );
    assert_eq!(waiting.placement, ChartNoticePlacement::Center);
    assert_eq!(waiting.tone, ChartNoticeTone::Warning);

    let live = chart_surface_notice(ChartState::HistoryUnavailable, true, false, "ignored")
        .expect("live-bars notice");
    assert_eq!(live.label, "History unavailable");
    assert_eq!(
        live.detail.as_deref(),
        Some("Showing live bars; history will backfill when the provider answers.")
    );
    assert_eq!(live.placement, ChartNoticePlacement::Corner);
    assert_eq!(live.tone, ChartNoticeTone::Warning);

    assert_eq!(
        chart_status_detail(
            ChartState::HistoryUnavailable,
            FeedConnectionState::Streaming,
            None,
            None,
        ),
        "Waiting for live trades; history will backfill when the provider answers."
    );
    assert!(
        ChartState::HistoryUnavailable.awaits_engine_readiness(),
        "a live-only bar publication alone must not clear the notice"
    );
}

#[test]
fn contextual_labels_keep_contract_and_pending_series_truthful() {
    assert_eq!(instrument_selector_label(None), "Contract");
    assert_eq!(
        instrument_selector_label(Some(("MNQU6", "CME"))),
        "MNQU6 / CME"
    );
}

#[test]
fn provider_catalog_keeps_display_symbol_separate_from_wire_symbol() {
    let instrument = ProviderInstrumentSummary {
        kind: ProviderInstrumentKind::Instrument,
        symbol: "BTC".to_string(),
        display_symbol: "BTC-USDC".to_string(),
        exchange: "Hyperliquid".to_string(),
        name: None,
        product_code: None,
        instrument_type: Some("perpetual".to_string()),
        expiration_date: None,
        asset_class: None,
    };
    assert_eq!(instrument.display_symbol, "BTC-USDC");
    assert_eq!(instrument.symbol, "BTC");
}

#[test]
fn chart_detail_prefers_connection_context_until_streaming() {
    assert_eq!(
        chart_status_detail(
            ChartState::Loading,
            FeedConnectionState::Authenticating,
            None,
            None,
        ),
        "Authenticating market data."
    );
    assert_eq!(
        chart_status_detail(
            ChartState::Recovering,
            FeedConnectionState::Streaming,
            None,
            None,
        ),
        "Waiting for a covering market snapshot."
    );
    assert_eq!(
        chart_status_detail(
            ChartState::Error,
            FeedConnectionState::Discovering,
            Some(ChartFailure::Market),
            None,
        ),
        ChartFailure::Market.detail(),
        "a chart error is not hidden behind connection progress"
    );
    assert_eq!(
        chart_status_detail(ChartState::Error, FeedConnectionState::Stopped, None, None,),
        "Market worker stopped."
    );
    assert_eq!(
        chart_status_detail(
            ChartState::Loading,
            FeedConnectionState::Streaming,
            None,
            Some(ChartInterval::Minute5)
        ),
        "Loading 5m history."
    );
}

#[test]
fn chart_detail_is_bounded_and_suppresses_generic_duplicates() {
    assert_eq!(
        bounded_status_detail(" Chart unavailable ", "Chart unavailable"),
        None
    );
    let detail = bounded_status_detail(&"x".repeat(200), "Chart unavailable")
        .expect("long detail remains visible");
    assert_eq!(detail.chars().count(), 161);
    assert!(detail.ends_with('…'));
}

/// Runs the workspace migration chain on a schema 2 document whose single chart carries
/// `appearance`, returning the migrated appearance.
fn migrated_chart_appearance(
    appearance: aeris_contracts::WorkspaceChartAppearanceState,
) -> aeris_contracts::WorkspaceChartAppearanceState {
    let mut workspace = super::local_state::default_workspace();
    workspace.schema_revision = 2;
    workspace.workspace_tabs[0].panes[0]
        .chart
        .get_or_insert_with(Default::default)
        .appearance = Some(appearance);
    super::workspace_migrations::migrate_workspace(workspace, 2, None).workspace_tabs[0].panes[0]
        .chart
        .as_ref()
        .and_then(|chart| chart.appearance.clone())
        .expect("migrated appearance")
}

#[test]
fn chart_appearance_persists_theme_provenance_and_migrates_flattened_defaults() {
    use super::workspace_surface::{
        persisted_chart_appearance, restored_chart_appearance, restored_chart_axis,
    };
    use aeris_chart_integration::{
        ChartAppearanceColor, ChartAppearanceSettings, ChartAxisAppearance,
    };

    let appearance = ChartAppearanceSettings {
        up_color: ChartAppearanceColor::Custom("#abcdef".to_string()),
        background_color: ChartAppearanceColor::Custom("#0b1220".to_string()),
        ..ChartAppearanceSettings::default()
    };
    let axis = ChartAxisAppearance {
        border_color: ChartAppearanceColor::Custom("#475569".to_string()),
        text_color: ChartAppearanceColor::Theme,
        border_visible: true,
    };
    let persisted = persisted_chart_appearance(&appearance, &axis);
    assert_eq!(persisted.axis_borders_visible, Some(true));
    assert_eq!(
        (
            persisted.axis_border_color.as_str(),
            persisted.axis_text_color.as_str()
        ),
        ("#475569", "theme")
    );
    assert_eq!(restored_chart_axis(&persisted), axis);
    assert_eq!(persisted.grid_color, "theme");
    assert_eq!(persisted.text_color, "theme");
    assert_eq!(persisted.up_color, "#abcdef");
    assert_eq!(persisted.background_color, "#0b1220");
    assert_eq!(
        restored_chart_appearance(&persisted).expect("restored appearance"),
        appearance
    );

    // A schema 2 layout flattened theme-following colors into theme defaults; the migration
    // chain restores their provenance before restore reads them plainly.
    verify_legacy_appearance(persisted);
}

fn verify_legacy_appearance(persisted: aeris_contracts::WorkspaceChartAppearanceState) {
    use super::workspace_surface::{restored_chart_appearance, restored_chart_axis};
    use aeris_chart_integration::{
        AerisChartTheme, ChartAppearanceColor, ChartAxisAppearance, ChartThemeColors,
    };
    let mut legacy = persisted;
    legacy.down_color = ChartThemeColors::for_theme(AerisChartTheme::Light)
        .bearish
        .to_string();
    legacy.grid_color = ChartThemeColors::for_theme(AerisChartTheme::Dark)
        .grid
        .to_string();
    legacy.background_color.clear();
    legacy.text_color.clear();
    let migrated = migrated_chart_appearance(legacy);
    assert_eq!(migrated.down_color, "theme");
    assert_eq!(migrated.grid_color, "theme");
    let restored = restored_chart_appearance(&migrated).expect("migrated appearance");
    assert_eq!(restored.down_color, ChartAppearanceColor::Theme);
    assert_eq!(restored.grid_color, ChartAppearanceColor::Theme);
    assert_eq!(restored.background_color, ChartAppearanceColor::Theme);
    assert_eq!(restored.text_color, ChartAppearanceColor::Theme);
    assert_eq!(
        restored.up_color,
        ChartAppearanceColor::Custom("#abcdef".to_string())
    );

    // Axis colors were never flattened; an empty stored axis color follows the theme, and an
    // unset border choice follows the current default (hidden).
    let mut cleared_axis = migrated;
    cleared_axis.axis_border_color.clear();
    cleared_axis.axis_text_color.clear();
    cleared_axis.axis_borders_visible = None;
    assert_eq!(
        restored_chart_axis(&cleared_axis),
        ChartAxisAppearance::default()
    );
}

#[test]
fn saved_crosshair_style_follows_the_chart_default_unless_the_user_chose_one() {
    use super::workspace_surface::{persisted_chart_appearance, restored_chart_appearance};
    use aeris_chart_integration::{ChartAppearanceSettings, ChartAxisAppearance};

    let default_style = ChartAppearanceSettings::default().crosshair_style;
    let persisted = persisted_chart_appearance(
        &ChartAppearanceSettings::default(),
        &ChartAxisAppearance::default(),
    );
    assert_eq!(persisted.crosshair_style_custom, Some(false));

    // A layout saved before style provenance stored the former dashed default.
    let mut legacy = persisted;
    legacy.crosshair_style = 2;
    legacy.crosshair_style_custom = None;
    let restored = restored_chart_appearance(&legacy).expect("legacy appearance");
    assert_eq!(restored.crosshair_style, default_style);

    // Any other legacy style was the user's pick.
    legacy.crosshair_style = 3;
    let restored = restored_chart_appearance(&legacy).expect("legacy pick");
    assert_eq!(restored.crosshair_style, 3);

    // With provenance, an explicit pick other than the default survives.
    let picked_style = (default_style + 1) % 5;
    let picked = ChartAppearanceSettings {
        crosshair_style: picked_style,
        ..ChartAppearanceSettings::default()
    };
    let persisted = persisted_chart_appearance(&picked, &ChartAxisAppearance::default());
    assert_eq!(persisted.crosshair_style_custom, Some(true));
    assert_eq!(
        restored_chart_appearance(&persisted)
            .expect("picked appearance")
            .crosshair_style,
        picked_style
    );
}

#[test]
fn indicator_menu_keyboard_rows_skip_group_headings_across_groups() {
    use super::workspace_surface::{IndicatorMenuEntry, indicator_menu_scroll_item};

    let sma = &super::chart_chrome::INDICATOR_SPECS[0];
    let ema = &super::chart_chrome::INDICATOR_SPECS[1];
    let none = super::chart_chrome::IndicatorFavorites::default();

    let natives_only = [
        IndicatorMenuEntry::Indicator(sma),
        IndicatorMenuEntry::Indicator(ema),
    ];
    // Children: "Indicators", SMA, EMA.
    assert_eq!(indicator_menu_scroll_item(&natives_only, none, 0), Some(1));
    assert_eq!(indicator_menu_scroll_item(&natives_only, none, 1), Some(2));
    assert_eq!(indicator_menu_scroll_item(&natives_only, none, 2), None);

    let with_script = [
        IndicatorMenuEntry::UserScript {
            identifier: "script".to_string(),
            name: "Script".to_string(),
            favorite: false,
        },
        IndicatorMenuEntry::Indicator(sma),
        IndicatorMenuEntry::Indicator(ema),
    ];
    // Children: "User scripts", Script, "Indicators", SMA, EMA.
    assert_eq!(indicator_menu_scroll_item(&with_script, none, 0), Some(1));
    assert_eq!(indicator_menu_scroll_item(&with_script, none, 1), Some(3));
    assert_eq!(indicator_menu_scroll_item(&with_script, none, 2), Some(4));

    let mut starred = none;
    starred.toggle(
        IndicatorMenuEntry::Indicator(ema)
            .static_favorite_identifier()
            .expect("static indicator"),
    );
    let with_favorite = [
        IndicatorMenuEntry::Indicator(ema),
        IndicatorMenuEntry::Indicator(sma),
    ];
    // Children: "Favorites", EMA, "Indicators", SMA.
    assert_eq!(
        indicator_menu_scroll_item(&with_favorite, starred, 0),
        Some(1)
    );
    assert_eq!(
        indicator_menu_scroll_item(&with_favorite, starred, 1),
        Some(3)
    );
}

#[test]
fn study_line_colors_persist_only_user_picks_by_output_index() {
    use super::StudyOutputColorDraft;
    use super::workspace_surface::{persisted_output_colors, persisted_study_output_colors};
    use aeris_contracts::WorkspaceChartStudyState;

    let draft = |output_index: usize, color: Option<&str>| StudyOutputColorDraft {
        output_index,
        label: format!("EMA {output_index}"),
        color: color.map(str::to_string),
        default_color: "#2962ff".to_string(),
    };

    // Every line on the chart default stores nothing, so later engine defaults apply.
    let defaults = [draft(0, None), draft(2, None)];
    assert_eq!(persisted_output_colors(5, &defaults), Vec::<String>::new());

    let picked = [
        draft(0, None),
        draft(2, Some("#ff6d00")),
        draft(4, Some("#00bcd4")),
    ];
    let stored = persisted_output_colors(5, &picked);
    assert_eq!(stored, ["", "", "#ff6d00", "", "#00bcd4"]);

    let persisted = WorkspaceChartStudyState {
        output_colors: stored,
        ..WorkspaceChartStudyState::default()
    };
    assert_eq!(
        persisted_study_output_colors(&persisted),
        [
            None,
            None,
            Some("#ff6d00".to_string()),
            None,
            Some("#00bcd4".to_string())
        ]
    );
}

#[test]
fn saved_area_fill_follows_the_translucent_default_instead_of_a_pinned_fallback() {
    use super::workspace_surface::{persisted_chart_appearance, restored_chart_appearance};
    use aeris_chart_integration::{
        ChartAppearanceColor, ChartAppearanceSettings, ChartAxisAppearance,
    };

    let persisted = persisted_chart_appearance(
        &ChartAppearanceSettings::default(),
        &ChartAxisAppearance::default(),
    );
    for color in [
        &persisted.line_color,
        &persisted.area_top_color,
        &persisted.area_bottom_color,
        &persisted.baseline_top_color,
        &persisted.baseline_bottom_color,
    ] {
        assert_eq!(color, "theme");
    }

    // A layout saved before these colors carried provenance pinned the engine's opaque
    // fallbacks and has no bottom fill; the migration chain recognizes exactly that shape.
    let mut legacy = persisted.clone();
    legacy.line_color = "#089981".to_string();
    legacy.area_top_color = "#089981".to_string();
    legacy.area_bottom_color.clear();
    legacy.baseline_top_color = "#089981".to_string();
    legacy.baseline_bottom_color = "#F7525F".to_string();
    let restored =
        restored_chart_appearance(&migrated_chart_appearance(legacy)).expect("migrated appearance");
    assert_eq!(restored, ChartAppearanceSettings::default());

    // A user's own pick survives, including one equal to a former fallback once saved with
    // provenance.
    let mut picked = persisted;
    picked.area_top_color = "#089981".to_string();
    picked.area_bottom_color = "#2962FF00".to_string();
    let restored = restored_chart_appearance(&picked).expect("picked appearance");
    assert_eq!(
        restored.area_top_color,
        ChartAppearanceColor::Custom("#089981".to_string())
    );
    assert_eq!(
        restored.area_bottom_color,
        ChartAppearanceColor::Custom("#2962FF00".to_string())
    );
}

#[test]
fn ladder_clicks_rest_limits_passively_and_place_stops_on_breakout() {
    use super::ladder_click_order;
    use aeris_terminal_ui::OrderBookLevelSide;
    use aeris_trading::{OrderSide, OrderType};
    assert_eq!(
        ladder_click_order(OrderBookLevelSide::Bid, OrderType::Limit),
        (OrderSide::Buy, OrderType::Limit)
    );
    assert_eq!(
        ladder_click_order(OrderBookLevelSide::Ask, OrderType::Market),
        (OrderSide::Sell, OrderType::Limit)
    );
    assert_eq!(
        ladder_click_order(OrderBookLevelSide::Ask, OrderType::Stop),
        (OrderSide::Buy, OrderType::Stop)
    );
    assert_eq!(
        ladder_click_order(OrderBookLevelSide::Bid, OrderType::StopLimit),
        (OrderSide::Sell, OrderType::StopLimit)
    );
}

#[test]
fn working_orders_are_drawn_on_the_row_side_their_click_created() {
    use super::{ladder_click_order, order_book_row_price};
    use aeris_terminal_ui::OrderBookLevelSide;
    use aeris_trading::{
        ClientOrderId, FixedPoint, Order, OrderId, OrderStatus, OrderType, TimeInForce,
        TradingAccountId, TradingProvenance,
    };
    let price = FixedPoint::try_new(10_000, 2).expect("price");
    for row_side in [OrderBookLevelSide::Bid, OrderBookLevelSide::Ask] {
        for selected in [OrderType::Limit, OrderType::Stop, OrderType::StopLimit] {
            let (side, order_type) = ladder_click_order(row_side, selected);
            let (limit_price, stop_price) = match order_type {
                OrderType::Market => (None, None),
                OrderType::Limit | OrderType::RestingAt => (Some(price), None),
                OrderType::Stop => (None, Some(price)),
                OrderType::StopLimit => (Some(price), Some(price)),
            };
            let order = Order {
                id: OrderId::try_new("sim-order-1").expect("order id"),
                client_order_id: ClientOrderId::try_new("ui-1").expect("client id"),
                account_id: TradingAccountId::try_new("aeris-sim-1").expect("account"),
                instrument_id: aeris_instruments::InstrumentId::try_new("instrument:fixture:X")
                    .expect("instrument"),
                side,
                order_type,
                time_in_force: TimeInForce::Day,
                quantity: FixedPoint::try_new(1, 0).expect("quantity"),
                filled_quantity: FixedPoint::try_new(0, 0).expect("filled"),
                limit_price,
                stop_price,
                status: OrderStatus::Working,
                submitted_unix_nanos: 1,
                revision: 1,
                accepted_unix_nanos: 1,
                updated_unix_nanos: 1,
                eligible_after_unix_nanos: 1,
                triggered_unix_nanos: None,
                expires_at_unix_nanos: None,
                terminal_unix_nanos: None,
                provenance: TradingProvenance {
                    venue_id: "aeris-sim".to_string(),
                    provider_id: "fixture".to_string(),
                    session_generation: 1,
                    source_sequence: 1,
                    observed_unix_nanos: 1,
                },
            };
            assert_eq!(order_book_row_price(&order), Some((row_side, price)));
        }
    }
}

fn simulated_chart_fixture(
    account: aeris_trading::TradingAccountId,
) -> aeris_trading::TradingAccount {
    aeris_trading::TradingAccount {
        id: account,
        display_name: "SIM • Chart fixture".to_string(),
        environment: aeris_trading::AccountEnvironment::Simulated,
        venue_id: "aeris-sim".to_string(),
        broker_ref: None,
        currency: "USD".to_string(),
        currency_scale: 2,
        starting_equity: Some(aeris_trading::FixedPoint::try_new(5_000_000, 2).expect("equity")),
    }
}

/// A practice service with one account and one instrument on a 0.01 tick, for chart order
/// projection tests.
struct ChartOrderFixture {
    service: aeris_trading_runtime::TradingService,
    account: aeris_trading::TradingAccountId,
    instrument_id: aeris_instruments::InstrumentId,
    directory: std::path::PathBuf,
}

struct ChartFeedSink;

impl aeris_trading::market::QuoteInterestSink for ChartFeedSink {
    fn set_interest(
        &self,
        _interest: aeris_trading::market::QuoteInterest,
    ) -> Result<(), aeris_trading::market::MarketFeedError> {
        Ok(())
    }
}

fn chart_test_route(
    instrument_id: &aeris_instruments::InstrumentId,
) -> aeris_trading::market::MarketRoute {
    aeris_trading::market::MarketRoute {
        provider_id: "fixture".into(),
        instrument_id: instrument_id.clone(),
        provider_symbol: "BTC".into(),
        display_symbol: "BTC".into(),
        venue_id: "fixture".into(),
        entitlement_id: None,
        price_scale: 2,
        quantity_scale: 0,
    }
}

fn attach_chart_test_feed(
    service: &aeris_trading_runtime::TradingService,
    instrument_id: &aeris_instruments::InstrumentId,
) {
    use aeris_trading::market::{
        FeedState, InstrumentSession, InstrumentTerms, MarketFeedEvent, TradingQuote,
    };
    let route = chart_test_route(instrument_id);
    let feed = service
        .attach_market_feed(std::sync::Arc::new(ChartFeedSink))
        .expect("fixture market feed");
    feed.push(MarketFeedEvent::Terms(InstrumentTerms {
        route,
        instrument_class: aeris_instruments::InstrumentClass::CryptoSpot,
        price_grid: aeris_instruments::PriceGrid::Fixed(
            aeris_instruments::InstrumentDecimal::try_new(1, 2).expect("tick"),
        ),
        point_value: Some(
            aeris_instruments::InstrumentDecimal::try_new(1, 0).expect("point value"),
        ),
        quantity_increment: None,
        currency: "USD".into(),
        expiry: None,
        first_notice: None,
        last_trade: None,
        session_hours: Vec::new(),
        session_generation: 1,
    }))
    .expect("terms");
    feed.push(MarketFeedEvent::Session(InstrumentSession {
        instrument_id: instrument_id.clone(),
        provider_generation: 1,
        phase: aeris_instruments::SessionPhase::AlwaysOpen,
        source: aeris_instruments::CalendarSourceKind::AlwaysOpen,
        session_end_unix_nanos: None,
        next_open_unix_nanos: None,
    }))
    .expect("session");
    feed.push(MarketFeedEvent::Feed {
        instrument_id: instrument_id.clone(),
        state: FeedState::Live,
        provider_generation: 1,
    })
    .expect("feed");
    let now = i64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos(),
    )
    .expect("timestamp");
    feed.push(MarketFeedEvent::Quote(TradingQuote {
        instrument_id: instrument_id.clone(),
        bid: aeris_trading::FixedPoint::try_new(10_000, 2).expect("bid"),
        ask: aeris_trading::FixedPoint::try_new(10_025, 2).expect("ask"),
        bid_size: None,
        ask_size: None,
        last: None,
        provider_id: "fixture".into(),
        provider_generation: 1,
        source_sequence: Some(1),
        exchange_unix_nanos: None,
        received_unix_nanos: now,
    }))
    .expect("quote");
    service.status().expect("fixture facts applied");
}

impl ChartOrderFixture {
    fn start(name: &str) -> Self {
        use aeris_instruments::{
            ContractMetadata, InstrumentDecimal, InstrumentId, InstrumentMetadataProvenance,
        };
        use aeris_trading_runtime::{
            TradingInstrument, TradingRetention, TradingService, TradingServiceConfig,
        };
        let directory = std::env::temp_dir().join(format!(
            "aeris-chart-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        let service = TradingService::start(TradingServiceConfig {
            database_path: directory.join("trading.sqlite3"),
            retention: TradingRetention::default(),
            clock: std::sync::Arc::new(aeris_trading_runtime::clock::SystemClock::default()),
            execution: aeris_trading_runtime::ExecutionPolicy::default(),
        })
        .expect("trading service");
        let instrument_id = InstrumentId::try_new("instrument:fixture:BTC").expect("instrument");
        service
            .register_instrument(TradingInstrument {
                instrument_id: instrument_id.clone(),
                price_scale: 2,
                quantity_scale: 0,
                contract: ContractMetadata {
                    tick_size: Some(InstrumentDecimal::try_new(1, 2).expect("tick")),
                    price_grid: aeris_instruments::PriceGrid::Fixed(
                        InstrumentDecimal::try_new(1, 2).expect("tick"),
                    ),
                    instrument_class: aeris_instruments::InstrumentClass::CryptoSpot,
                    point_value: Some(InstrumentDecimal::try_new(1, 0).expect("point value")),
                    order_quantity_increment: None,
                    currency: "USD".to_string(),
                    expiry: None,
                    first_notice: None,
                    last_trade: None,
                    session_hours: Vec::new(),
                    provenance: InstrumentMetadataProvenance {
                        provider_id: "fixture".to_string(),
                        provider_symbol: "BTC".to_string(),
                        display_symbol: "BTC".to_string(),
                        session_generation: 1,
                    },
                },
            })
            .expect("register instrument");
        attach_chart_test_feed(&service, &instrument_id);
        let account = aeris_trading::TradingAccountId::try_new("aeris-sim-1").expect("account");
        service
            .register_account(simulated_chart_fixture(account.clone()))
            .expect("register account");
        Self {
            service,
            account,
            instrument_id,
            directory,
        }
    }

    /// A one-lot buy limit at 100.00.
    fn limit(&self, id: &str) -> aeris_trading_runtime::PlaceOrder {
        use aeris_trading::{
            ClientOrderId, FixedPoint, OrderSide, OrderType, TimeInForce, TradingProvenance,
        };
        aeris_trading_runtime::PlaceOrder {
            client_order_id: ClientOrderId::try_new(id).expect("client id"),
            account_id: self.account.clone(),
            instrument_id: self.instrument_id.clone(),
            side: OrderSide::Buy,
            order_type: OrderType::Limit,
            time_in_force: TimeInForce::GoodTillCancelled,
            quantity: FixedPoint::try_new(1, 0).expect("quantity"),
            limit_price: Some(FixedPoint::try_new(10_000, 2).expect("price")),
            stop_price: None,
            submitted_unix_nanos: 1,
            provenance: TradingProvenance {
                venue_id: "aeris-sim".to_string(),
                provider_id: "fixture".to_string(),
                session_generation: 1,
                source_sequence: 1,
                observed_unix_nanos: 1,
            },
        }
    }

    fn chart_orders(&self) -> Vec<super::ChartWorkingOrder> {
        let snapshot = self.service.snapshot().expect("snapshot");
        super::chart_working_orders(&snapshot, &self.account, self.instrument_id.as_str(), None)
    }

    fn finish(self) {
        self.service
            .shutdown(aeris_desktop::test_support::TRADING_OWNER_TEST_SHUTDOWN)
            .expect("shutdown");
        if let Err(error) = std::fs::remove_dir_all(&self.directory) {
            eprintln!("Could not remove chart order fixture directory: {error}");
        }
    }
}

#[test]
fn chart_receives_only_open_orders_so_cancelled_lines_leave_the_chart() {
    let fixture = ChartOrderFixture::start("open-orders");
    fixture
        .service
        .place_order(fixture.limit("working"), false)
        .expect("working order");
    fixture
        .service
        .place_order(fixture.limit("cancelled"), false)
        .expect("second order");
    fixture
        .service
        .cancel_order(aeris_trading::ClientOrderId::try_new("cancelled").expect("client id"))
        .expect("cancel");
    let orders = fixture.chart_orders();
    assert_eq!(
        orders
            .iter()
            .map(|order| order.id.as_str())
            .collect::<Vec<_>>(),
        ["working"]
    );
    assert!(orders.iter().all(|order| order.annotations.is_empty()));
    fixture.finish();
}

#[test]
fn a_pending_bracket_entry_carries_its_stop_and_target_on_the_chart() {
    use super::{ChartOrderId, ChartOrderRole, ChartOrderSide, ChartOrderStatus};
    let fixture = ChartOrderFixture::start("pending-bracket");
    fixture
        .service
        .place_inline_bracket(aeris_trading_runtime::PlaceInlineBracket {
            entry: fixture.limit("bracket-entry"),
            template: aeris_trading_runtime::BracketStrategyTemplate {
                template_id: "chart-bracket-entry".to_string(),
                revision: 1,
                name: "Chart bracket".to_string(),
                stop_offset_ticks: 50,
                targets: vec![aeris_trading_runtime::BracketTarget {
                    offset_ticks: 100,
                    quantity_percent: 100,
                }],
                trailing_stop: None,
                break_even: None,
                enabled: true,
            },
        })
        .expect("bracket");
    let legs = fixture
        .chart_orders()
        .iter()
        .filter(|order| {
            order.parent_order_id.as_ref().map(ChartOrderId::as_str) == Some("bracket-entry")
        })
        .map(|order| (order.role, order.side, order.status, order.price))
        .collect::<Vec<_>>();
    assert_eq!(
        legs,
        [
            (
                ChartOrderRole::StopLoss,
                ChartOrderSide::Sell,
                ChartOrderStatus::Working,
                99.5
            ),
            (
                ChartOrderRole::TakeProfit,
                ChartOrderSide::Sell,
                ChartOrderStatus::Working,
                101.0
            ),
        ],
        "a pending bracket entry carries its stop and target so the chart offers no TP/SL to add"
    );
    fixture.finish();
}

fn place_projection_orders(fixture: &ChartOrderFixture) {
    fixture
        .service
        .place_order(fixture.limit("resting-entry"), false)
        .expect("resting order");
    fixture
        .service
        .place_inline_bracket(aeris_trading_runtime::PlaceInlineBracket {
            entry: fixture.limit("bracket-entry"),
            template: aeris_trading_runtime::BracketStrategyTemplate {
                template_id: "projection-bracket".to_string(),
                revision: 1,
                name: "Projection bracket".to_string(),
                stop_offset_ticks: 50,
                targets: vec![aeris_trading_runtime::BracketTarget {
                    offset_ticks: 100,
                    quantity_percent: 100,
                }],
                trailing_stop: None,
                break_even: None,
                enabled: true,
            },
        })
        .expect("pending bracket");
}

#[test]
fn trading_projection_baseline_chart_account_and_risk_lock() {
    use super::{ChartOrderRole, ChartOrderStatus};
    let fixture = ChartOrderFixture::start("projection-baseline");
    place_projection_orders(&fixture);
    let snapshot = fixture.service.snapshot().expect("owner snapshot");
    let lines = super::chart_working_orders(
        &snapshot,
        &fixture.account,
        fixture.instrument_id.as_str(),
        None,
    );
    assert_eq!(
        lines
            .iter()
            .map(|line| (line.role, line.status, line.price))
            .collect::<Vec<_>>(),
        [
            (ChartOrderRole::Working, ChartOrderStatus::Working, 100.0),
            (ChartOrderRole::Working, ChartOrderStatus::Working, 100.0),
            (ChartOrderRole::StopLoss, ChartOrderStatus::Working, 99.5),
            (ChartOrderRole::TakeProfit, ChartOrderStatus::Working, 101.0),
        ]
    );
    assert_eq!(lines[0].id.as_str(), "resting-entry");
    assert_eq!(lines[1].id.as_str(), "bracket-entry");
    assert!(lines[2].id.as_str().starts_with("bracket-stop-"));
    assert!(lines[3].id.as_str().starts_with("bracket-target-"));
    assert!(lines[2..].iter().all(|line| {
        line.parent_order_id
            .as_ref()
            .map(super::ChartOrderId::as_str)
            == Some("bracket-entry")
    }));
    let account = snapshot
        .accounts
        .iter()
        .find(|account| account.id == fixture.account)
        .expect("selected account");
    assert_eq!(account.display_name, "SIM • Chart fixture");
    assert_eq!(account.currency, "USD");
    assert_eq!(
        super::instruments_with_activity(
            &snapshot.orders,
            &snapshot.position_pnl,
            Some(&fixture.account),
        ),
        std::collections::HashSet::from([fixture.instrument_id.as_str()])
    );
    let locks = [aeris_trading_runtime::RiskLock {
        account_id: fixture.account.clone(),
        kind: aeris_trading_runtime::RiskLockKind::Manual,
        reason: "manual test lock".to_string(),
        locked_at_unix_nanos: 1,
        profile_id: None,
        profile_version: None,
    }];
    assert_eq!(
        super::selected_account_lock_reason(super::PaneLockView {
            selected_account: Some(&fixture.account),
            locks: &locks,
        }),
        Some("manual test lock")
    );
    fixture.finish();
}

fn watchlist_order(
    id: &str,
    account: &aeris_trading::TradingAccountId,
    instrument_id: &str,
    status: aeris_trading::OrderStatus,
) -> aeris_trading::Order {
    use aeris_trading::{
        ClientOrderId, FixedPoint, Order, OrderId, OrderSide, OrderType, TimeInForce,
        TradingProvenance,
    };
    let point = |units, scale| FixedPoint::try_new(units, scale).expect("point");
    let instrument = |id: &str| aeris_instruments::InstrumentId::try_new(id).expect("id");
    Order {
        id: OrderId::try_new(id).expect("order id"),
        client_order_id: ClientOrderId::try_new(id).expect("client id"),
        account_id: account.clone(),
        instrument_id: instrument(instrument_id),
        side: OrderSide::Buy,
        order_type: OrderType::Limit,
        time_in_force: TimeInForce::Day,
        quantity: point(1, 0),
        filled_quantity: point(0, 0),
        limit_price: Some(point(10_000, 2)),
        stop_price: None,
        status,
        submitted_unix_nanos: 1,
        revision: 1,
        accepted_unix_nanos: 1,
        updated_unix_nanos: 1,
        eligible_after_unix_nanos: 1,
        triggered_unix_nanos: None,
        expires_at_unix_nanos: None,
        terminal_unix_nanos: None,
        provenance: TradingProvenance {
            venue_id: "aeris-sim".to_string(),
            provider_id: "fixture".to_string(),
            session_generation: 1,
            source_sequence: 1,
            observed_unix_nanos: 1,
        },
    }
}

#[test]
fn watchlist_activity_covers_open_orders_and_positions_of_the_selected_account_only() {
    use aeris_trading::{FixedPoint, OrderStatus, TradingAccountId};
    let account = TradingAccountId::try_new("aeris-sim-1").expect("account");
    let other = TradingAccountId::try_new("aeris-sim-2").expect("account");
    let point = |units, scale| FixedPoint::try_new(units, scale).expect("point");
    let instrument = |id: &str| aeris_instruments::InstrumentId::try_new(id).expect("id");
    let order = watchlist_order;
    let orders = vec![
        order(
            "working",
            &account,
            "instrument:fixture:A",
            OrderStatus::Working,
        ),
        order(
            "cancelled",
            &account,
            "instrument:fixture:B",
            OrderStatus::Cancelled,
        ),
        order(
            "elsewhere",
            &other,
            "instrument:fixture:C",
            OrderStatus::Working,
        ),
    ];
    let positions = [("instrument:fixture:D", -2), ("instrument:fixture:E", 0)]
        .into_iter()
        .map(|(instrument_id, net)| aeris_trading_runtime::PositionPnl {
            position: aeris_trading::Position {
                account_id: account.clone(),
                instrument_id: instrument(instrument_id),
                net_quantity: point(net, 0),
                average_entry_price: Some(point(689_625, 2)),
                realized_pnl: point(0, 2),
                unrealized_pnl: point(0, 2),
                last_fill_unix_nanos: 1,
            },
            realized_ticks: None,
            unrealized_ticks: None,
            point_value: None,
            currency_scale: 2,
        })
        .collect::<Vec<_>>();
    assert!(super::instruments_with_activity(&orders, &positions, None).is_empty());

    let mut active = super::instruments_with_activity(&orders, &positions, Some(&account))
        .into_iter()
        .collect::<Vec<_>>();
    active.sort_unstable();
    assert_eq!(active, ["instrument:fixture:A", "instrument:fixture:D"]);
}

#[test]
fn desktop_provider_labels_come_from_runtime_descriptors() {
    for (id, label) in [
        ("rithmic", "Rithmic"),
        ("hyperliquid", "Hyperliquid"),
        ("binance", "Binance"),
        ("bybit", "Bybit"),
        ("okx", "OKX"),
        ("coinbase", "Coinbase"),
        ("crypto_agg", "Aggregated"),
    ] {
        let provider = super::ProviderId(id);
        assert_eq!(provider.display(), label);
        assert!(super::provider_chart_types(provider).contains(&super::ChartType::Footprint));
    }
    // Every provider id round-trips; an id the build does not expose maps to none.
    for descriptor in aeris_market_providers::published_provider_descriptors() {
        let provider = super::ProviderId(descriptor.id);
        assert_eq!(super::ProviderId::find(provider.id()), Some(provider));
    }
    assert_eq!(super::ProviderId::find("unregistered_provider"), None);
    assert!(
        !super::provider_intervals(super::ProviderId("rithmic")).contains(&ChartInterval::Tick100)
    );
    assert!(
        super::provider_intervals(super::ProviderId("hyperliquid")).contains(&ChartInterval::Day3)
    );
    let product = InstallProviderInstrument {
        provider_symbol: "MNQ".to_string(),
        display_symbol: "MNQZ6".to_string(),
        ..Default::default()
    };
    assert_eq!(
        super::provider_ready_message(super::ProviderId("rithmic"), &product),
        "MNQ · Rithmic"
    );
    assert_eq!(
        super::provider_ready_message(super::ProviderId("hyperliquid"), &product),
        "MNQ · Hyperliquid"
    );
}

#[test]
fn provider_presentation_controls_chart_types_intervals_queues_and_trades() {
    let mut fixture = aeris_market_providers::built_in_provider_presentations()[0];
    fixture.id = "fixture-third";
    fixture.chart_interval_labels = &["3D"];
    fixture.feed_level = aeris_market_runtime::ProviderFeedLevel::PriceLevels;
    fixture.trades_available = false;
    assert_eq!(
        super::intervals_from_labels(fixture.chart_interval_labels),
        [ChartInterval::Day3]
    );
    assert!(!super::presentation_order_queues_available(&fixture));
    assert!(!fixture.trades_available);
    assert!(
        !super::chart_types_for_trades(fixture.trades_available)
            .contains(&super::ChartType::Footprint)
    );

    fixture.chart_interval_labels = &["1m", "1h"];
    fixture.feed_level = aeris_market_runtime::ProviderFeedLevel::OrderLevels;
    fixture.trades_available = true;
    assert_eq!(
        super::intervals_from_labels(fixture.chart_interval_labels),
        [ChartInterval::Minute1, ChartInterval::Hour1]
    );
    assert!(super::presentation_order_queues_available(&fixture));
    assert!(
        super::chart_types_for_trades(fixture.trades_available)
            .contains(&super::ChartType::Footprint)
    );
}

#[test]
fn switching_a_seconds_chart_to_a_minute_bar_provider_opens_it_at_one_minute() {
    let instrument = |provider: super::ProviderId| InstallProviderInstrument {
        provider: provider.id().to_string(),
        ..Default::default()
    };
    let hyperliquid = instrument(super::ProviderId("hyperliquid"));
    let rithmic = instrument(super::ProviderId("rithmic"));
    assert_eq!(
        super::instrument_interval(&hyperliquid, ChartInterval::Second30),
        ChartInterval::Minute1
    );
    assert_eq!(
        super::instrument_interval(&hyperliquid, ChartInterval::Second15),
        ChartInterval::Minute1
    );
    assert_eq!(
        super::instrument_interval(&hyperliquid, ChartInterval::Hour4),
        ChartInterval::Hour4,
        "an offered interval is kept"
    );
    assert_eq!(
        super::instrument_interval(&rithmic, ChartInterval::Second30),
        ChartInterval::Second30,
        "a provider with second bars keeps the seconds chart"
    );
}
