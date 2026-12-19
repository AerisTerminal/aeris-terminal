//! GPUI pane fixture exercising the real bounded market mailbox without a provider session.

use super::*;
use aeris_desktop::market_worker::{
    LocalCommandOutcome, LocalSessionStatus, MarketProjectionSender, MarketWorkerCommand,
    market_projection_channel,
};
use aeris_desktop::test_support::{
    FixtureBar, FixtureMarketEvents, FixtureMarketWorker, FixtureSeries,
};
use aeris_market_runtime::{ProviderInstrumentKind, ProviderInstrumentSummary};
use gpui::{TestAppContext, VisualTestContext};
use std::num::NonZeroUsize;
use std::sync::{atomic::AtomicU64, mpsc};

struct PaneHarness {
    pane: Entity<WorkspaceSurface>,
    window: Entity<PaneWindow>,
    market: FixtureMarketWorker,
    market_events: FixtureMarketEvents,
    publications: MarketProjectionSender,
    commands: Option<mpsc::Receiver<MarketWorkerCommand>>,
}

struct PaneWindow {
    pane: Entity<WorkspaceSurface>,
    toaster: Toaster,
    _trading_store: Entity<trading_store::TradingStore>,
}

impl toaster::ToastHost for PaneWindow {
    fn toaster_mut(&mut self) -> &mut Toaster {
        &mut self.toaster
    }

    fn activate_notice_action(
        &mut self,
        _: notification_center::NoticeAction,
        _: &mut Context<Self>,
    ) {
        panic!("pane notices have no action controls");
    }
}

impl Render for PaneWindow {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = AerisTheme::dark();
        let pane = self.pane.read(cx);
        let replay_toggle = bar_replay::bar_replay_header_control(
            &self.pane,
            pane.bar_replay_phase(cx),
            pane.chart.is_some(),
            &theme,
        );
        let replay_panel = bar_replay::bar_replay_panel(&self.pane, &theme, cx);
        div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .children(pane.chart.clone()),
            )
            .children(replay_panel)
            .children(
                pane.chrome
                    .side_panels()
                    .contains(SidePanel::OrderBook)
                    .then(|| {
                        let book = pane.order_book.read(cx);
                        div()
                            .absolute()
                            .top_0()
                            .right_0()
                            .w(px(360.))
                            .h_full()
                            .child(order_book_panel::order_book_side_panel(
                                &OrderBookPanelState {
                                    app: &self.pane,
                                    order_book: &pane.order_book,
                                    column_menu_open: false,
                                    columns: book.columns(),
                                    highlights: book.highlights(),
                                    refresh_cadence: book.refresh_cadence(),
                                    theme: &theme,
                                },
                            ))
                    }),
            )
            .child(div().absolute().top_0().left_0().child(replay_toggle))
            .children(toaster::toast_stack(&toaster::ToastLayer {
                host: &cx.entity(),
                toaster: &self.toaster,
                stack: toaster::ToastStack::of(&self.pane),
                price_axis_width: 64.0,
                plot_width: None,
                theme: &AerisTheme::dark(),
                now: Instant::now(),
            }))
    }
}

impl PaneHarness {
    #[track_caller]
    fn next_selection_sequence(&self) -> Option<u64> {
        self.commands
            .as_ref()
            .expect("command receiver")
            .try_iter()
            .find_map(|command| match command {
                MarketWorkerCommand::EngineSelect(request) => Some(request.sequence),
                _ => None,
            })
    }

    #[track_caller]
    fn begin_interval_switch(
        &self,
        interval: ChartInterval,
        cx: &mut VisualTestContext,
    ) -> Option<u64> {
        self.pane.update(cx, |pane, cx| {
            assert!(pane.select_interval(interval, cx));
        });
        self.next_selection_sequence()
    }

    fn adopt_owner_publication(
        &self,
        subscription: &aeris_trading_runtime::TradingSubscription,
        cx: &mut VisualTestContext,
    ) {
        let update = subscription
            .recv_timeout(Duration::from_secs(2))
            .expect("owner publication");
        self.pane.update(cx, |pane, cx| {
            let store = pane
                .lifecycle
                .trading_store()
                .expect("injected empty store");
            store.update(cx, |store, cx| {
                store.apply_test_publication(update);
                cx.notify();
            });
            workspace_layout::apply_trading_snapshot(pane, &store, cx);
        });
    }

    fn fixture_snapshot(
        &mut self,
        product: &InstallProviderInstrument,
        interval: ChartInterval,
        generation: u64,
        bar_count: usize,
    ) -> PaneProjectionEvent {
        let series = engine_market_worker::series_key(product, interval).expect("fixture series");
        let route = FixtureSeries {
            series,
            provider_generation: product.session_generation,
            price_scale: u8::try_from(product.price_scale).expect("price scale"),
            quantity_scale: u8::try_from(product.quantity_scale).expect("quantity scale"),
        };
        let event = self
            .market
            .publish_runtime_snapshot(bar_count, &route, generation, &self.market_events)
            .expect("canonical fixture snapshot");
        PaneProjectionEvent::RuntimeProjection(aeris_desktop::market_worker::RuntimeProjection {
            event,
            received_unix_nanos: Some(301_000_000_000),
            recovery_request_id: None,
            selection_generation: None,
        })
    }

    /// A covering snapshot of the fixture bars after the first `skip`, as a provider whose
    /// history starts later serves it.
    fn fixture_snapshot_after(
        &mut self,
        product: &InstallProviderInstrument,
        interval: ChartInterval,
        generation: u64,
        bar_count: usize,
        skip: usize,
    ) -> PaneProjectionEvent {
        let series = engine_market_worker::series_key(product, interval).expect("fixture series");
        let route = FixtureSeries {
            series,
            provider_generation: product.session_generation,
            price_scale: u8::try_from(product.price_scale).expect("price scale"),
            quantity_scale: u8::try_from(product.quantity_scale).expect("quantity scale"),
        };
        let bootstrap = self
            .market
            .publish_snapshot(bar_count)
            .expect("fixture bars");
        let bars: Vec<_> = bootstrap
            .snapshot
            .bars()
            .iter()
            .skip(skip)
            .map(|item| *item.value())
            .collect();
        let event = self.market_events.snapshot(
            &route,
            generation,
            bootstrap.generation.publication_generation(),
            bars,
        );
        PaneProjectionEvent::RuntimeProjection(aeris_desktop::market_worker::RuntimeProjection {
            event,
            received_unix_nanos: Some(301_000_000_000),
            recovery_request_id: None,
            selection_generation: None,
        })
    }

    /// Switches the pane's interval and commits the selection; returns its generation.
    fn commit_interval_switch(
        &mut self,
        interval: ChartInterval,
        cx: &mut VisualTestContext,
    ) -> u64 {
        let sequence = self
            .begin_interval_switch(interval, cx)
            .expect("interval selection");
        self.publications
            .send(PaneProjectionEvent::LocalCommandOutcome(
                LocalCommandOutcome::EngineSelection {
                    sequence,
                    succeeded: true,
                },
            ))
            .expect("selection commit");
        self.pane.update(cx, |pane, cx| {
            assert_eq!(pane.poll_market_worker(cx), 1);
        });
        sequence
    }

    fn deliver(&self, event: PaneProjectionEvent, cx: &mut VisualTestContext) {
        self.publications
            .send(event)
            .expect("mailbox accepts event");
        self.pane.update(cx, |pane, cx| {
            assert_eq!(pane.poll_market_worker(cx), 1);
        });
        cx.run_until_parked();
    }

    fn fixture_readiness(
        &self,
        generation: u64,
        state: aeris_market_runtime::SeriesLoadState,
        detail: &str,
    ) -> PaneProjectionEvent {
        PaneProjectionEvent::RuntimeProjection(
            aeris_desktop::market_worker::RuntimeProjection::event(
                self.market_events.readiness(generation, state, detail),
            ),
        )
    }

    fn fixture_recovering(&self, generation: u64, detail: &str) -> PaneProjectionEvent {
        PaneProjectionEvent::RuntimeProjection(
            aeris_desktop::market_worker::RuntimeProjection::event(
                self.market_events.demand_error(
                    generation,
                    aeris_market_runtime::MarketDemandErrorScope::Series,
                    detail,
                ),
            ),
        )
    }

    fn open(cx: &mut TestAppContext) -> (Self, &mut VisualTestContext) {
        Self::open_with_restore(WorkspaceSurfaceRestore::default(), cx)
    }

    fn open_with_restore(
        restore: WorkspaceSurfaceRestore,
        cx: &mut TestAppContext,
    ) -> (Self, &mut VisualTestContext) {
        Self::open_with_restore_and_full_queue(restore, false, cx)
    }

    fn open_with_restore_and_full_queue(
        restore: WorkspaceSurfaceRestore,
        fill_command_queue: bool,
        cx: &mut TestAppContext,
    ) -> (Self, &mut VisualTestContext) {
        Self::open_with_startup(restore, fill_command_queue, false, cx)
    }

    fn open_with_startup(
        restore: WorkspaceSurfaceRestore,
        fill_command_queue: bool,
        fixture_futures_startup: bool,
        cx: &mut TestAppContext,
    ) -> (Self, &mut VisualTestContext) {
        let product = if fixture_futures_startup {
            aeris_desktop::test_support::fixture_futures_contract("MNQ")
        } else {
            local_state::fixture_workspace().watchlist_entries[0]
                .instrument
                .clone()
                .expect("fixture product")
        };
        Self::open_with_product(
            restore,
            fill_command_queue,
            product,
            ChartInterval::Minute1,
            cx,
        )
    }

    fn open_with_product(
        restore: WorkspaceSurfaceRestore,
        fill_command_queue: bool,
        product: InstallProviderInstrument,
        interval: ChartInterval,
        cx: &mut TestAppContext,
    ) -> (Self, &mut VisualTestContext) {
        Self::open_with_product_and_owner(restore, fill_command_queue, product, interval, None, cx)
    }

    fn open_trading<'a>(
        owner: &aeris_trading_runtime::TradingService,
        subscription: &aeris_trading_runtime::TradingSubscription,
        product: InstallProviderInstrument,
        bars: usize,
        cx: &'a mut TestAppContext,
    ) -> (Self, &'a mut VisualTestContext) {
        let (mut harness, cx) = PaneHarness::open_with_product_and_owner(
            WorkspaceSurfaceRestore::default(),
            false,
            product,
            ChartInterval::Minute1,
            Some(owner.clone()),
            cx,
        );
        harness.publish_snapshot(bars, cx);
        harness.adopt_owner_publication(subscription, cx);
        (harness, cx)
    }

    fn worker_channels(
        fill_command_queue: bool,
    ) -> (
        MarketDataWorker,
        MarketProjectionSender,
        mpsc::Receiver<MarketWorkerCommand>,
        mpsc::SyncSender<()>,
    ) {
        let (commands, requests) = mpsc::sync_channel(8);
        let (publications, messages) =
            market_projection_channel(NonZeroUsize::new(8).expect("nonzero fixture value"));
        let (shutdown_sender, shutdown) = mpsc::sync_channel(1);
        let worker = MarketDataWorker::from_channels(
            commands,
            messages,
            shutdown,
            None,
            Some(Arc::new(AtomicU64::new(1))),
        );
        if fill_command_queue {
            for _ in 0..8 {
                worker
                    .try_set_order_book_detail(OrderBookDetail::Depth)
                    .expect("fill bounded command queue before restore");
            }
        }
        (worker, publications, requests, shutdown_sender)
    }

    fn open_with_product_and_owner(
        restore: WorkspaceSurfaceRestore,
        fill_command_queue: bool,
        product: InstallProviderInstrument,
        interval: ChartInterval,
        owner: Option<aeris_trading_runtime::TradingService>,
        cx: &mut TestAppContext,
    ) -> (Self, &mut VisualTestContext) {
        let (worker, publications, requests, _shutdown_sender) =
            Self::worker_channels(fill_command_queue);
        let (view, cx) = cx.add_window_view(move |window, cx| {
            gpui_base::init(cx);
            let lifecycle = owner.map_or_else(DesktopLifecycle::new_for_test, |owner| {
                DesktopLifecycle::new_for_test_with_trading(owner)
            });
            let store = cx.new(|_| trading_store::TradingStore::default());
            lifecycle.register_trading_store(&store);
            let startup = MarketWorkerStartup {
                product,
                interval,
                restored_viewport: None,
            };
            let pane = workspace_surface_entity(
                (startup, worker),
                &lifecycle,
                chart_chrome::ChartChromePreferences::default(),
                restore,
                window,
                cx,
            );
            // This isolated pane has no terminal shell to host a confirmation dialog.
            pane.update(cx, |pane, _| {
                pane.chart_chrome.trading_shortcuts = chart_chrome::TradingShortcutMode::OneClick;
            });
            cx.observe(&pane, |_, _, cx| cx.notify()).detach();
            cx.subscribe(&pane, |host: &mut PaneWindow, pane, event, cx| {
                host.notice(&pane, event, cx);
            })
            .detach();
            pane.update(cx, |pane, cx| {
                if let Some(descriptor) = pane.descriptor.as_mut()
                    && descriptor.asset_class == aeris_instruments::InstrumentClass::Other
                {
                    descriptor.asset_class = aeris_instruments::InstrumentClass::Future;
                    descriptor.currency = Some("USDC".into());
                }
                pane.emit_initial_price_alert_restore_notice(cx);
                pane.emit_initial_chart_failure_notice(cx);
                pane.apply_initial_chart_settings(cx);
            });
            PaneWindow {
                pane,
                toaster: Toaster::default(),
                _trading_store: store,
            }
        });
        let pane = cx.read(|cx| view.read(cx).pane.clone());
        (
            Self {
                pane,
                window: view,
                market: FixtureMarketWorker::default(),
                market_events: FixtureMarketEvents::default(),
                publications,
                commands: Some(requests),
            },
            cx,
        )
    }

    fn commit_selection(&self, sequence: u64) {
        self.publications
            .send(PaneProjectionEvent::LocalCommandOutcome(
                LocalCommandOutcome::EngineSelection {
                    sequence,
                    succeeded: true,
                },
            ))
            .expect("commit");
    }

    fn recovery_request_id(&self) -> u64 {
        self.commands
            .as_ref()
            .expect("commands")
            .try_iter()
            .find_map(|command| match command {
                MarketWorkerCommand::Recovery { command, .. } => Some(command.request_id),
                _ => None,
            })
            .expect("recovery request")
    }

    fn original_chart(
        &self,
        cx: &mut VisualTestContext,
    ) -> (Entity<AerisChartView>, Option<InstallProviderInstrument>) {
        cx.read(|cx| {
            let pane = self.pane.read(cx);
            (
                pane.chart.clone().expect("original chart"),
                pane.product.clone(),
            )
        })
    }

    fn publish_snapshot(&mut self, bar_count: usize, cx: &mut VisualTestContext) {
        let product = cx.read(|cx| self.pane.read(cx).product.clone().expect("product"));
        let snapshot = self.fixture_snapshot(&product, ChartInterval::Minute1, 1, bar_count);
        self.publications
            .send(snapshot)
            .expect("bounded fixture mailbox accepts publication");
        self.pane.update(cx, |pane, cx| {
            assert_eq!(pane.poll_market_worker(cx), 1);
        });
        self.publications
            .send(PaneProjectionEvent::RuntimeProjection(
                aeris_desktop::market_worker::RuntimeProjection::event(
                    self.market_events.readiness(
                        1,
                        aeris_market_runtime::SeriesLoadState::Live,
                        "disconnected fixture ready",
                    ),
                ),
            ))
            .expect("fixture readiness enters mailbox");
        self.pane.update(cx, |pane, cx| {
            assert_eq!(pane.poll_market_worker(cx), 1);
        });
    }

    fn reinstall_snapshot(&mut self, bar_count: usize, cx: &mut VisualTestContext) {
        let snapshot = self
            .market
            .publish_snapshot(bar_count)
            .expect("fixture snapshot");
        self.pane.update(cx, |pane, cx| {
            pane.install_snapshot_chart(&snapshot.snapshot, cx);
        });
    }
}

impl PaneWindow {
    fn notice(
        &mut self,
        pane: &Entity<WorkspaceSurface>,
        event: &PaneNoticeEvent,
        cx: &mut Context<Self>,
    ) {
        let now = Instant::now();
        match event {
            PaneNoticeEvent::Post(notice) => {
                self.toaster
                    .post_notice(toaster::ToastStack::of(pane), notice.clone(), now);
            }
            PaneNoticeEvent::Clear(key) => self.toaster.clear_notice(key, now),
        }
        cx.notify();
    }
}

fn owner_product(
    instrument: &aeris_instruments::InstrumentId,
    price_scale: u32,
    quantity_scale: u32,
) -> InstallProviderInstrument {
    let mut product = aeris_desktop::test_support::fixture_public_crypto();
    product.instrument_id = instrument.as_str().into();
    product.price_scale = price_scale;
    product.quantity_scale = quantity_scale;
    product.price_increment = Some(1);
    product
}

fn place_scope_resting_order(
    owner: &aeris_trading_runtime::TradingService,
    product: &InstallProviderInstrument,
    account: &aeris_trading::TradingAccountId,
    id: &str,
) -> aeris_trading::Order {
    let mut command = aeris_desktop::trading::prepare_product_order(
        1_000_000_000_000,
        product,
        aeris_desktop::trading::OrderEntry {
            side: aeris_trading::OrderSide::Buy,
            account_key: Some(account.as_str().into()),
            quantity: aeris_desktop::trading::OrderQuantity::ONE,
            order_type: aeris_trading::OrderType::Limit,
            time_in_force: aeris_trading::TimeInForce::Day,
        },
    )
    .expect("valid product-scoped instruction");
    command.client_order_id = aeris_trading::ClientOrderId::try_new(id).expect("client id");
    command.limit_price = Some(aeris_trading::FixedPoint::try_new(9_900, 2).expect("limit"));
    let order = owner
        .place_order(command, false)
        .expect("open-session owner admission");
    assert_eq!(order.status, aeris_trading::OrderStatus::Working);
    order
}

fn assert_owner_rejects_unpriced_modify(
    owner: &aeris_trading_runtime::TradingService,
    order: &aeris_trading::Order,
) {
    use aeris_trading_runtime::{ModifyOrder, OrderCommandError, RevisionedModifyOrder};
    let error = owner
        .modify_order_checked(RevisionedModifyOrder {
            order: ModifyOrder {
                client_order_id: order.client_order_id.clone(),
                time_in_force: order.time_in_force,
                limit_price: Some(aeris_trading::FixedPoint::try_new(9_800, 2).expect("new limit")),
                stop_price: None,
                modified_unix_nanos: 1_000_000_000_000,
                provenance: order.provenance.clone(),
            },
            expected_revision: Some(order.revision),
        })
        .expect_err("owner rejects missing quote for modify");
    assert!(matches!(error, OrderCommandError::Other(message) if message.contains("quote")));
}

#[gpui::test]
fn pane_harness_chart_buy_intent_fills_through_owner_and_projects_position(
    cx: &mut TestAppContext,
) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (owner, root, account, _, instrument, _) =
        trading_store::real_owner_fill_fixture_for("hyperliquid");
    let subscription = owner.subscribe().expect("owner subscription");
    let product = owner_product(&instrument, 2, 0);
    let (harness, cx) = PaneHarness::open_trading(&owner, &subscription, product, 120, cx);
    cx.run_until_parked();
    verify_chart_buy_controls(&harness, &account, cx);
    // The chart prepaint first computes the pane geometry used by the next
    // legend layout, then the host Buy control can receive a real GPUI click.
    click_debug_selector(cx, "chart_trade_buy");
    let update = subscription
        .recv_timeout(Duration::from_secs(2))
        .expect("owner fill publication after chart Buy click");
    assert_eq!(update.event.working_set.fills.len(), 1);
    assert_eq!(update.event.working_set.positions.len(), 1);
    assert_eq!(update.event.working_set.fills[0].account_id, account);
    assert_eq!(update.event.working_set.fills[0].instrument_id, instrument);
    harness.pane.update(cx, |pane, cx| {
        let store = pane.lifecycle.trading_store().expect("pane TradingStore");
        store.update(cx, |store, cx| {
            store.apply_test_publication(update);
            cx.notify();
        });
        workspace_layout::apply_trading_snapshot(pane, &store, cx);
    });
    cx.run_until_parked();
    cx.read(|cx| {
        let pane = harness.pane.read(cx);
        let store = pane.lifecycle.trading_store().expect("pane TradingStore");
        let store = store.read(cx);
        let view = store.pane_view(&account, &instrument);
        assert_eq!(
            store
                .current()
                .expect("owner projection")
                .fills
                .iter()
                .filter(|fill| fill.account_id == account && fill.instrument_id == instrument)
                .count(),
            1,
            "owner fill in the pane's TradingStore"
        );
        assert_eq!(
            view.positions().count(),
            1,
            "owner position in pane projection"
        );
        assert_eq!(
            pane.chart
                .as_ref()
                .expect("chart")
                .read(cx)
                .trading_snapshot()
                .positions
                .len(),
            1,
            "the projected position is painted on the chart"
        );
    });
    owner
        .shutdown(aeris_desktop::test_support::TRADING_OWNER_TEST_SHUTDOWN)
        .expect("owner stopped");
    std::fs::remove_dir_all(root).expect("remove test root");
}

fn verify_chart_buy_controls(
    harness: &PaneHarness,
    account: &aeris_trading::TradingAccountId,
    cx: &mut VisualTestContext,
) {
    cx.read(|cx| {
        let pane = harness.pane.read(cx);
        assert_eq!(
            pane.trading_pnl.order_entry.selected_account_id.as_ref(),
            Some(account),
            "the pane selects the scripted practice account"
        );
        let chart = pane.chart.as_ref().expect("chart").read(cx);
        let (width, height) = chart.rendered_viewport_size();
        assert!(
            width >= 500.0 && height >= 350.0,
            "chart needs a realistic viewport: {width}x{height}"
        );
        assert!(pane.chart_chrome.chart_trade_buttons.shown());
        assert!(chart.legend_options().symbol, "symbol legend enabled");
        assert!(!chart.legend_title().is_empty(), "symbol legend has title");
    });
}

/// Bar replay through the real pane: the header Replay button arms the trim cursor and the
/// docked panel cancels it, a GPUI click on the chart chooses the start bar, the panel drives a
/// step, and the chart's Buy trades the replay's own session, never the account, until replay
/// exits.
#[gpui::test]
fn pane_harness_bar_replay_trims_on_click_and_trades_the_replay_session(cx: &mut TestAppContext) {
    use aeris_chart_integration::ChartReplayPhase;
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());

    let (owner, root, account, _, instrument, _) =
        trading_store::real_owner_fill_fixture_for("hyperliquid");
    let subscription = owner.subscribe().expect("owner subscription");
    let product = owner_product(&instrument, 2, 0);
    let (harness, cx) = PaneHarness::open_trading(&owner, &subscription, product, 120, cx);
    cx.run_until_parked();
    cx.read(|cx| {
        let pane = harness.pane.read(cx);
        assert_eq!(
            pane.trading_pnl.order_entry.selected_account_id.as_ref(),
            Some(&account)
        );
        assert!(!pane.bar_replay_on(cx));
    });

    verify_replay_cursor_cancel(&harness, cx);
    click_debug_selector(cx, "bar_replay_toggle");
    let (width, height) = cx.read(|cx| {
        let pane = harness.pane.read(cx);
        pane.chart
            .as_ref()
            .expect("chart")
            .read(cx)
            .rendered_viewport_size()
    });
    cx.update(|window, _| window.refresh());
    assert!(
        cx.debug_bounds("bar_replay_panel").is_some(),
        "the docked panel shows the selection hint"
    );
    assert!(
        cx.debug_bounds("bar_replay_forward").is_none(),
        "transport controls wait for a start bar"
    );

    cx.simulate_click(
        gpui::point(px(width * 0.5), px(height * 0.4)),
        gpui::Modifiers::none(),
    );
    cx.run_until_parked();
    let (state, clock_label) = bar_replay_chart_state(&harness.pane, cx);
    assert_eq!(
        state.phase,
        ChartReplayPhase::Paused,
        "the click trims the chart"
    );
    assert!(state.can_step_forward, "history after the trim is hidden");
    assert!(clock_label.is_some());
    let start = state.clock_micros.expect("replay clock");

    click_debug_selector(cx, "bar_replay_forward");
    let (state, _) = bar_replay_chart_state(&harness.pane, cx);
    assert!(
        state.clock_micros.expect("replay clock") > start,
        "the panel steps the replay forward"
    );

    assert_replay_buy_trades_the_session_until_exit(&harness, &subscription, cx);
    cx.update(|window, _| window.refresh());
    assert!(cx.debug_bounds("bar_replay_panel").is_none());
    assert!(cx.debug_bounds("bar_replay_toggle").is_some());
    owner
        .shutdown(aeris_desktop::test_support::TRADING_OWNER_TEST_SHUTDOWN)
        .expect("owner stopped");
    std::fs::remove_dir_all(root).expect("remove test root");
}

fn verify_replay_cursor_cancel(harness: &PaneHarness, cx: &mut VisualTestContext) {
    use aeris_chart_integration::ChartReplayPhase;
    click_debug_selector(cx, "bar_replay_toggle");
    let (state, _) = bar_replay_chart_state(&harness.pane, cx);
    assert_eq!(
        state.phase,
        ChartReplayPhase::Selecting,
        "the Replay button arms the trim cursor"
    );
    click_debug_selector(cx, "bar_replay_cancel");
    let (state, _) = bar_replay_chart_state(&harness.pane, cx);
    assert_eq!(
        state.phase,
        ChartReplayPhase::Off,
        "the panel cancels an armed trim cursor"
    );
    cx.update(|window, _| window.refresh());
    assert!(cx.debug_bounds("bar_replay_panel").is_none());
}

/// The chart's Buy on a replaying chart fills in the replay session, not the account, and the
/// chart shows the account again once replay exits.
fn assert_replay_buy_trades_the_session_until_exit(
    harness: &PaneHarness,
    subscription: &aeris_trading_runtime::TradingSubscription,
    cx: &mut VisualTestContext,
) {
    let chart_positions = |pane: &WorkspaceSurface, cx: &App| {
        pane.chart
            .as_ref()
            .expect("chart")
            .read(cx)
            .trading_snapshot()
            .positions
    };
    click_debug_selector(cx, "chart_trade_buy");
    assert!(
        subscription
            .recv_timeout(Duration::from_millis(300))
            .is_none(),
        "a replaying chart places no account order"
    );
    cx.read(|cx| {
        let pane = harness.pane.read(cx);
        let session = pane.bar_replay.trading.as_ref().expect("replay session");
        assert_eq!(
            session.fills().count(),
            1,
            "the Buy filled at the replay close"
        );
        assert_eq!(
            chart_positions(pane, cx).len(),
            1,
            "the replay position is on the chart"
        );
        assert!(pane.bar_replay_balance_label().is_some());
    });
    cx.update(|window, _| window.refresh());
    assert!(cx.debug_bounds("bar_replay_panel").is_some());

    click_debug_selector(cx, "bar_replay_exit");
    let (state, _) = bar_replay_chart_state(&harness.pane, cx);
    assert_eq!(state.phase, aeris_chart_integration::ChartReplayPhase::Off);
    assert_eq!(state.clock_micros, None, "exit shows all data again");
    cx.read(|cx| {
        let pane = harness.pane.read(cx);
        assert!(
            pane.bar_replay.trading.is_none(),
            "the session ends with replay"
        );
        assert_eq!(
            chart_positions(pane, cx),
            [],
            "the account shows again, without the replay trade"
        );
    });
}

/// The order ticket and trading shortcuts on a replaying chart trade the replay session: a
/// resting bracket entry measured from the newest close, a market order, cancel and flatten,
/// with no account order.
#[gpui::test]
fn pane_harness_bar_replay_ticket_orders_trade_the_replay_session(cx: &mut TestAppContext) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (owner, root, _, _, instrument, _) =
        trading_store::real_owner_fill_fixture_for("hyperliquid");
    let subscription = owner.subscribe().expect("owner subscription");
    let product = owner_product(&instrument, 2, 0);
    let (harness, cx) = PaneHarness::open_trading(&owner, &subscription, product, 120, cx);
    cx.run_until_parked();
    start_bar_replay_after(&harness, 20, cx);

    verify_replay_market_entry(&harness, cx);
    let draft_price = drag_replay_limit(&harness, cx);
    drag_replay_protections(&harness, draft_price, cx);
    verify_staged_replay_limit(&harness, cx);
    assert!(
        subscription
            .recv_timeout(Duration::from_millis(300))
            .is_none(),
        "no replay action reaches the account"
    );
    owner
        .shutdown(aeris_desktop::test_support::TRADING_OWNER_TEST_SHUTDOWN)
        .expect("owner stopped");
    std::fs::remove_dir_all(root).expect("remove test root");
}

fn verify_replay_market_entry(harness: &PaneHarness, cx: &mut VisualTestContext) {
    let close = place_replay_ticket_bracket(harness, cx);
    harness.pane.update(cx, |pane, cx| {
        let price = chart_decimal(close, 2).expect("replay close") * 0.999;
        pane.prepare_cursor_limit(aeris_trading::OrderSide::Buy, price, cx)
            .expect("replay limit");
        pane.dispatch_ticket_order_now(aeris_trading::OrderSide::Buy, None, cx);
        assert!(
            pane.ticket_limit_draft_order().is_some(),
            "market entry leaves the chart draft alone"
        );
        let ticket = pane.bar_replay_ticket(cx).expect("replay ticket");
        assert_eq!(
            ticket.working_orders, 1,
            "held exits are not working entries"
        );
        assert_eq!(
            ticket.net_quantity.map(aeris_trading::FixedPoint::units),
            Some(1),
            "the ticket shows the replay position"
        );
        let session = pane.bar_replay.trading.as_ref().expect("replay session");
        assert_eq!(
            session.fills().last().map(|fill| fill.price.units()),
            Some(close)
        );

        pane.cancel_bar_replay_orders(cx);
        let session = pane.bar_replay.trading.as_ref().expect("replay session");
        assert_eq!(session.orders(), [], "cancel takes the entry and its legs");
        assert!(session.position().is_some(), "cancel keeps the position");

        pane.flatten_bar_replay(cx);
        let session = pane.bar_replay.trading.as_ref().expect("replay session");
        assert!(session.position().is_none(), "flatten closes the position");
        assert_eq!(session.fills().count(), 2);
    });
    cx.run_until_parked();
}

fn drag_replay_limit(harness: &PaneHarness, cx: &mut VisualTestContext) -> f64 {
    let (hit, draft_price) = cx.read(|cx| {
        let pane = harness.pane.read(cx);
        let draft = pane.ticket_limit_draft_order().expect("Limit draft");
        let hit = pane
            .chart
            .as_ref()
            .expect("chart")
            .read(cx)
            .diagnostic_trading_order_hit_point(draft.id.as_str(), draft.price)
            .expect("painted draft line");
        (hit, draft.price)
    });
    let button = gpui::MouseButton::Left;
    let modifiers = gpui::Modifiers::none();
    cx.simulate_mouse_down(hit, button, modifiers);
    cx.simulate_mouse_up(hit, button, modifiers);
    cx.run_until_parked();
    cx.read(|cx| {
        let ticket = harness.pane.read(cx).bar_replay_ticket(cx).expect("ticket");
        assert_eq!(ticket.working_orders, 0, "a plain click never submits");
    });
    let lower = gpui::point(hit.x, hit.y + gpui::px(18.0));
    cx.simulate_mouse_down(hit, button, modifiers);
    cx.simulate_mouse_move(lower, Some(button), modifiers);
    cx.simulate_mouse_up(lower, button, modifiers);
    cx.run_until_parked();
    let (working_id, working_price, working_hit) = cx.read(|cx| {
        let pane = harness.pane.read(cx);
        let session = pane.bar_replay.trading.as_ref().expect("replay session");
        let [order] = session.orders() else {
            panic!("dropping the draft should submit one working order");
        };
        assert_eq!(order.side, aeris_trading::OrderSide::Buy);
        let price = chart_price(Some(order.price)).expect("order price");
        assert!(price < draft_price);
        let chart = pane.chart.as_ref().expect("chart").read(cx);
        let projected = chart.trading_snapshot();
        let [line] = projected.orders.as_slice() else {
            panic!("the chart should show the working order");
        };
        let hit = chart
            .diagnostic_trading_order_hit_point(line.id.as_str(), price)
            .expect("painted working order");
        (order.id, order.price, hit)
    });
    let lower = gpui::point(working_hit.x, working_hit.y + gpui::px(18.0));
    cx.simulate_mouse_down(working_hit, button, modifiers);
    cx.simulate_mouse_move(lower, Some(button), modifiers);
    cx.simulate_mouse_up(lower, button, modifiers);
    cx.run_until_parked();
    cx.read(|cx| {
        let pane = harness.pane.read(cx);
        let session = pane.bar_replay.trading.as_ref().expect("replay session");
        let [order] = session.orders() else {
            panic!("amending a limit should keep one working order");
        };
        assert_eq!(order.id, working_id);
        assert!(order.price.units() < working_price.units());
    });
    draft_price
}

fn drag_replay_protections(harness: &PaneHarness, draft_price: f64, cx: &mut VisualTestContext) {
    let button = gpui::MouseButton::Left;
    let modifiers = gpui::Modifiers::none();
    cx.update(|_, cx| {
        harness.pane.update(cx, |pane, cx| {
            pane.cancel_bar_replay_orders(cx);
            pane.prepare_cursor_limit(aeris_trading::OrderSide::Buy, draft_price, cx)
                .expect("draft limit");
        });
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| {
        let pane = harness.pane.read(cx);
        let draft = pane.ticket_limit_draft_order().expect("draft");
        pane.chart
            .as_ref()
            .expect("chart")
            .read(cx)
            .diagnostic_take_profit_hit_point(draft.id.as_str(), draft.price)
            .expect("take-profit handle")
    });
    let higher = gpui::point(handle.x, handle.y - gpui::px(24.0));
    cx.simulate_mouse_down(handle, button, modifiers);
    cx.simulate_mouse_move(higher, Some(button), modifiers);
    cx.simulate_mouse_up(higher, button, modifiers);
    cx.run_until_parked();
    let (stop_hit, initial_stop) = cx.read(|cx| {
        let pane = harness.pane.read(cx);
        let draft = pane
            .ticket_limit_draft_order()
            .expect("entry is still a draft");
        let [stop, target] = pane
            .ticket_limit_draft_protection(&draft, cx)
            .expect("draft bracket");
        assert!(stop.price < draft.price && draft.price < target.price);
        let hit = pane
            .chart
            .as_ref()
            .expect("chart")
            .read(cx)
            .diagnostic_trading_order_hit_point(stop.id.as_str(), stop.price)
            .expect("stop-loss line");
        (hit, stop.price)
    });
    let lower = gpui::point(stop_hit.x, stop_hit.y + gpui::px(18.0));
    cx.simulate_mouse_down(stop_hit, button, modifiers);
    cx.simulate_mouse_move(lower, Some(button), modifiers);
    cx.simulate_mouse_up(lower, button, modifiers);
    cx.run_until_parked();
    cx.read(|cx| {
        let pane = harness.pane.read(cx);
        let draft = pane.ticket_limit_draft_order().expect("draft");
        let [stop, _] = pane
            .ticket_limit_draft_protection(&draft, cx)
            .expect("draft bracket");
        assert!(stop.price < initial_stop, "drag moved the draft stop");
    });
}

fn verify_staged_replay_limit(harness: &PaneHarness, cx: &mut VisualTestContext) {
    cx.update(|_, cx| {
        harness.pane.update(cx, |pane, cx| {
            let touch = pane
                .bar_replay_ticket(cx)
                .and_then(|ticket| ticket.touch)
                .expect("replay touch");
            let limit = touch.close_units + 10 * touch.tick_units.expect("tick size");
            let price = chart_price(Some(
                aeris_trading::FixedPoint::try_new(limit, 2).expect("limit price"),
            ))
            .expect("chart price");
            pane.commit_chart_limit_draft_price(
                order_ticket::TICKET_LIMIT_DRAFT_ORDER_ID,
                price,
                cx,
            );
            let session = pane.bar_replay.trading.as_ref().expect("replay session");
            let [order, stop, target] = session.orders() else {
                panic!("staged limit and its two held protections");
            };
            assert_eq!(order.side, aeris_trading::OrderSide::Buy);
            assert_eq!(
                order.order_type,
                aeris_trading_runtime::ReplayOrderType::StagedLimit
            );
            assert_eq!(order.price.units(), limit);
            assert_eq!(stop.entry_id, Some(order.id));
            assert_eq!(target.entry_id, Some(order.id));
            assert_eq!(session.fills().count(), 2);
        });
    });
}

/// Sends the ticket's two-tick buy limit with a four-tick stop and eight-tick target to the
/// replay and checks where its three orders rest; returns the newest close in price units.
fn place_replay_ticket_bracket(harness: &PaneHarness, cx: &mut VisualTestContext) -> i64 {
    use super::bar_replay_trading::ReplayTicketOrder;

    harness.pane.update(cx, |pane, cx| {
        assert!(
            pane.bar_replay_ticket(cx).is_some(),
            "a replaying chart's ticket trades the replay"
        );
        pane.summarize_ticket_order(aeris_trading::OrderSide::Buy, None, cx)
            .expect("the first market order can be confirmed before a replay trade exists");
        let touch = pane
            .bar_replay_ticket(cx)
            .expect("replay ticket")
            .touch
            .expect("replay touch");
        let tick = touch.tick_units.expect("instrument tick");
        let entry = touch.close_units - 2 * tick;
        let order = ReplayTicketOrder {
            side: aeris_trading::OrderSide::Buy,
            quantity: pane.trading_pnl.order_entry.quantity,
            limit_units: Some(entry),
            bracket: Some(super::order_ticket::TicketBracketDistances {
                unit: aeris_trading_runtime::DistanceUnit::Ticks,
                stop: 4,
                target: 8,
            }),
        };
        pane.place_bar_replay_ticket_order(order, cx);
        let session = pane.bar_replay.trading.as_ref().expect("replay session");
        let prices = session
            .orders()
            .iter()
            .map(|order| order.price.units())
            .collect::<Vec<_>>();
        assert_eq!(prices, [entry, entry - 4 * tick, entry + 8 * tick]);
        assert_eq!(
            pane.chart
                .as_ref()
                .expect("chart")
                .read(cx)
                .trading_snapshot()
                .orders
                .len(),
            3,
            "the bracket is on the chart"
        );
        touch.close_units
    })
}

/// Starts replay at the first fixture bar and steps `bars` forward; returns the replay clock.
fn start_bar_replay_after(harness: &PaneHarness, bars: usize, cx: &mut VisualTestContext) -> i64 {
    use aeris_chart_integration::ChartReplayCommand;

    harness.pane.update(cx, |pane, cx| {
        pane.run_bar_replay(ChartReplayCommand::SelectStart, cx);
        pane.run_bar_replay(ChartReplayCommand::SelectTime { micros: 0 }, cx);
        for _ in 0..bars {
            pane.run_bar_replay(ChartReplayCommand::StepForward, cx);
        }
    });
    cx.run_until_parked();
    let (state, _) = bar_replay_chart_state(&harness.pane, cx);
    assert_eq!(
        state.phase,
        aeris_chart_integration::ChartReplayPhase::Paused
    );
    state.clock_micros.expect("replay clock")
}

#[gpui::test]
fn pane_harness_replay_refuses_injected_ladder_click_and_drop(cx: &mut TestAppContext) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (mut harness, cx) = PaneHarness::open(cx);
    harness.publish_snapshot(120, cx);
    start_bar_replay_after(&harness, 1, cx);
    let (book, feedback) = cx.read(|cx| {
        let pane = harness.pane.read(cx);
        (
            pane.order_book.clone(),
            pane.lifecycle.trading_feedback().clone(),
        )
    });
    for recording in [false, true] {
        let expected = if recording {
            harness.pane.update(cx, |pane, cx| {
                pane.run_bar_replay(aeris_chart_integration::ChartReplayCommand::Exit, cx);
                install_recording_without_prior_instrument(pane);
            });
            tr!(panels::RECORDING_REPLAY_NO_TRADING)
        } else {
            tr!(panels::REPLAY_BOOK_LIVE)
        };
        // Bypass the disabled rows to exercise the desktop dispatch fences themselves.
        for drop_order in [false, true] {
            book.update(cx, |_, cx| {
                let side = OrderBookLevelSide::Bid;
                if drop_order {
                    cx.emit(OrderBookLevelDrop {
                        source_price: 100,
                        target_price: 101,
                        source_side: side,
                        target_side: side,
                    });
                } else {
                    cx.emit(OrderBookLevelClick { price: 100, side });
                }
            });
            cx.run_until_parked();
            let results = feedback.take_request_results();
            assert_eq!(results.len(), 1);
            assert!(results[0].2.is_error);
            assert_eq!(results[0].2.message, expected);
        }
    }
}

/// A timeframe switch carries the replay to the rebuilt chart at the same moment instead of
/// showing all data again.
#[gpui::test]
fn pane_harness_bar_replay_survives_an_interval_switch(cx: &mut TestAppContext) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (mut harness, cx) = PaneHarness::open(cx);
    harness.publish_snapshot(120, cx);
    let clock = start_bar_replay_after(&harness, 20, cx);
    let original = cx.read(|cx| harness.pane.read(cx).chart.as_ref().map(Entity::entity_id));

    let sequence = harness.commit_interval_switch(ChartInterval::Minute5, cx);
    let product = cx.read(|cx| harness.pane.read(cx).product.clone().expect("product"));
    let snapshot = harness.fixture_snapshot(&product, ChartInterval::Minute5, sequence, 120);
    harness.deliver(snapshot, cx);

    let rebuilt = cx.read(|cx| harness.pane.read(cx).chart.as_ref().map(Entity::entity_id));
    assert_ne!(rebuilt, original, "the interval switch rebuilt the chart");
    let (state, _) = bar_replay_chart_state(&harness.pane, cx);
    assert_eq!(
        state.phase,
        aeris_chart_integration::ChartReplayPhase::Paused
    );
    assert_eq!(
        state.clock_micros,
        Some(clock),
        "replay continues at the same moment"
    );
    assert!(state.can_step_forward, "later bars stay hidden");
}

/// A replay carried onto history that starts after its clock asks for older history and, when
/// the provider has none, moves to the earliest bar with one notice.
#[gpui::test]
fn pane_harness_bar_replay_before_the_new_history_moves_to_its_first_bar(cx: &mut TestAppContext) {
    use aeris_localization::{panels, tr};
    use aeris_market_runtime::MarketDemandErrorScope;
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());

    let (mut harness, cx) = PaneHarness::open(cx);
    harness.publish_snapshot(120, cx);
    let clock = start_bar_replay_after(&harness, 20, cx);

    let sequence = harness.commit_interval_switch(ChartInterval::Minute5, cx);
    let product = cx.read(|cx| harness.pane.read(cx).product.clone().expect("product"));
    let snapshot =
        harness.fixture_snapshot_after(&product, ChartInterval::Minute5, sequence, 120, 60);
    harness.deliver(snapshot, cx);

    let viewport = harness.pane.update(cx, |pane, cx| {
        assert!(
            pane.chart
                .as_ref()
                .expect("chart")
                .read(cx)
                .bar_replay_waits_for_history()
        );
        pane.bar_replay_history_viewport(cx)
    });
    let (start, end) = viewport.expect("history before the replay clock is requested");
    assert_eq!(end, clock * 1_000);
    assert!(start < end);

    let error = PaneProjectionEvent::RuntimeProjection(
        aeris_desktop::market_worker::RuntimeProjection::event(harness.market_events.demand_error(
            sequence,
            MarketDemandErrorScope::HistoryStart,
            "no older history",
        )),
    );
    harness.deliver(error, cx);

    let (state, _) = bar_replay_chart_state(&harness.pane, cx);
    assert_eq!(
        state.phase,
        aeris_chart_integration::ChartReplayPhase::Paused
    );
    assert!(
        state.clock_micros.expect("replay clock") > clock,
        "replay moved to the first bar the provider has"
    );
    cx.read(|cx| {
        let pane = harness.pane.read(cx);
        assert!(
            !pane
                .chart
                .as_ref()
                .expect("chart")
                .read(cx)
                .bar_replay_waits_for_history()
        );
        let notices = harness.window.read(cx).toaster.notices();
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].title, tr!(panels::REPLAY_HISTORY_START_TITLE));
    });
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.bar_replay_history_viewport(cx), None);
    });
}

fn bar_replay_chart_state(
    pane: &Entity<WorkspaceSurface>,
    cx: &mut VisualTestContext,
) -> (aeris_chart_integration::ChartReplayState, Option<String>) {
    cx.read(|cx| {
        let chart = pane.read(cx).chart.as_ref().expect("chart").read(cx);
        (chart.bar_replay_state(), chart.bar_replay_clock_label())
    })
}

fn click_debug_selector(cx: &mut VisualTestContext, selector: &'static str) {
    cx.update(|window, _| window.refresh());
    let bounds = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} is painted"));
    cx.simulate_click(bounds.center(), gpui::Modifiers::none());
    cx.run_until_parked();
}

/// A fractional crypto size typed into the ticket reaches the owner as the exact
/// fixed-point quantity at the instrument's scale and fills.
#[gpui::test]
fn pane_harness_fractional_ticket_quantity_fills_exactly_through_owner(cx: &mut TestAppContext) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let lot = trading_store::FixtureLot {
        quantity_scale: 8,
        increment_units: 1_000,
    };
    let (owner, root, account, _, instrument, _, _) =
        trading_store::real_owner_fill_fixture_with_lot("hyperliquid", lot);
    let subscription = owner.subscribe().expect("owner subscription");
    let product = owner_product(&instrument, 2, 8);
    let (harness, cx) = PaneHarness::open_trading(&owner, &subscription, product, 120, cx);
    cx.run_until_parked();
    cx.update(|window, cx| {
        harness.pane.update(cx, |pane, cx| {
            let ticket = pane.order_quantity.ticket_input().clone();
            ticket.update(cx, |input, cx| input.set_value("0.00001", window, cx));
            pane.apply_ticket_quantity_text(cx);
        });
        window.refresh();
    });
    cx.run_until_parked();
    let buy = cx
        .debug_bounds("chart_trade_buy")
        .expect("host Buy control is painted");
    cx.simulate_click(buy.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    let update = subscription
        .recv_timeout(Duration::from_secs(2))
        .expect("owner fill publication after the fractional Buy");
    let fills = &update.event.working_set.fills;
    assert_eq!(fills.len(), 1);
    assert_eq!(fills[0].account_id, account);
    assert_eq!(
        fills[0].quantity,
        aeris_trading::FixedPoint::try_new(1_000, 8).expect("quantity"),
        "0.00001 is sent as 1,000 units at scale 8, neither rounded nor scaled as whole lots"
    );
    owner
        .shutdown(aeris_desktop::test_support::TRADING_OWNER_TEST_SHUTDOWN)
        .expect("owner stopped");
    std::fs::remove_dir_all(root).expect("remove test root");
}

fn place_owner_protective_target(
    owner: &aeris_trading_runtime::TradingService,
    product: &InstallProviderInstrument,
    account: &aeris_trading::TradingAccountId,
) -> aeris_trading::Order {
    use aeris_trading::{
        ClientOrderId, FixedPoint, OrderSide, OrderStatus, OrderType, TimeInForce,
    };
    use aeris_trading_runtime::{PlaceProtection, ProtectionRole};
    let price = |units| FixedPoint::try_new(units, 2).expect("price");
    let mut entry = aeris_desktop::trading::prepare_product_order(
        1_000_000_000_000,
        product,
        aeris_desktop::trading::OrderEntry {
            side: OrderSide::Buy,
            account_key: Some(account.as_str().into()),
            quantity: aeris_desktop::trading::OrderQuantity::ONE,
            order_type: OrderType::Market,
            time_in_force: TimeInForce::Day,
        },
    )
    .expect("entry");
    entry.client_order_id = ClientOrderId::try_new("pane-protected-entry").expect("id");
    let filled_entry = owner.place_order(entry, false).expect("owner entry fill");
    assert_eq!(filled_entry.status, OrderStatus::Filled);
    let mut target = aeris_desktop::trading::prepare_product_order(
        1_000_000_000_000,
        product,
        aeris_desktop::trading::OrderEntry {
            side: OrderSide::Sell,
            account_key: Some(account.as_str().into()),
            quantity: aeris_desktop::trading::OrderQuantity::ONE,
            order_type: OrderType::Limit,
            time_in_force: TimeInForce::Day,
        },
    )
    .expect("protection");
    target.client_order_id = ClientOrderId::try_new("pane-protective-target").expect("id");
    target.limit_price = Some(price(17_700));
    let protected = owner
        .place_protective_order(PlaceProtection {
            order: target,
            working_entry: None,
            role: ProtectionRole::TakeProfit,
        })
        .expect("owner protection");
    assert_eq!(protected.status, OrderStatus::Working);
    protected
}

struct ScriptedInterest;

impl aeris_trading::market::QuoteInterestSink for ScriptedInterest {
    fn set_interest(
        &self,
        _: aeris_trading::market::QuoteInterest,
    ) -> Result<(), aeris_trading::market::MarketFeedError> {
        Ok(())
    }
}

fn fill_owner_protective_target(
    owner: &aeris_trading_runtime::TradingService,
    subscription: &aeris_trading_runtime::TradingSubscription,
    clock: &aeris_trading_runtime::clock::ManualClock,
    instrument: &aeris_instruments::InstrumentId,
    protected: &aeris_trading::Order,
) -> aeris_trading_runtime::SubscriptionUpdate {
    use aeris_trading::market::{MarketFeedEvent, TradingQuote};
    use aeris_trading::{FixedPoint, OrderStatus};
    use aeris_trading_runtime::{ModifyOrder, OrderCommandError, RevisionedModifyOrder};
    let price = |units| FixedPoint::try_new(units, 2).expect("price");
    let feed = owner
        .attach_market_feed(Arc::new(ScriptedInterest))
        .expect("scripted feed");
    clock.advance(Duration::from_millis(1));
    feed.push(MarketFeedEvent::Quote(TradingQuote {
        instrument_id: instrument.clone(),
        bid: price(17_725),
        ask: price(17_750),
        bid_size: None,
        ask_size: None,
        last: None,
        provider_id: "hyperliquid".into(),
        provider_generation: 1,
        source_sequence: Some(2),
        exchange_unix_nanos: None,
        received_unix_nanos: 1_000_001_000_000,
    }))
    .expect("trigger target");
    owner.status().expect("owner adopted trigger quote");
    let filled = (0..4)
        .map(|_| {
            subscription
                .recv_timeout(Duration::from_secs(2))
                .expect("owner publication held outside pane")
        })
        .find(|publication| {
            publication
                .event
                .working_set
                .fills
                .iter()
                .any(|fill| fill.order_id == protected.id)
        })
        .expect("owner filled protective target");
    assert!(
        filled
            .event
            .working_set
            .fills
            .iter()
            .any(|fill| fill.order_id == protected.id)
    );
    let stale = owner
        .modify_order_checked(RevisionedModifyOrder {
            order: ModifyOrder {
                client_order_id: protected.client_order_id.clone(),
                time_in_force: protected.time_in_force,
                limit_price: Some(price(17_800)),
                stop_price: None,
                modified_unix_nanos: 1_000_000_000_001,
                provenance: protected.provenance.clone(),
            },
            expected_revision: Some(protected.revision),
        })
        .expect_err("owner rejects modification of the filled protection");
    assert!(matches!(stale, OrderCommandError::StaleRevision { current }
        if current.id == protected.id && current.status == OrderStatus::Filled));
    filled
}

fn drag_pane_protection(cx: &mut VisualTestContext, hit: gpui::Point<gpui::Pixels>) {
    let moved = gpui::point(hit.x, hit.y - gpui::px(18.0));
    cx.simulate_mouse_move(hit, None, gpui::Modifiers::none());
    cx.simulate_mouse_down(hit, gpui::MouseButton::Left, gpui::Modifiers::none());
    cx.simulate_mouse_move(
        moved,
        Some(gpui::MouseButton::Left),
        gpui::Modifiers::none(),
    );
    cx.simulate_mouse_up(moved, gpui::MouseButton::Left, gpui::Modifiers::none());
    cx.run_until_parked();
}

fn assert_stale_protection_notice(harness: &PaneHarness, cx: &VisualTestContext) {
    cx.read(|cx| {
        let pane = harness.pane.read(cx);
        let chart = pane.chart.as_ref().expect("chart").read(cx);
        assert_eq!(chart.trading_snapshot().orders, [], "filled line removed");
        let notices = harness.window.read(cx).toaster.notices();
        assert_eq!(notices.len(), 1, "one keyed stale revision notice");
        assert_eq!(notices[0].key.kind, "stale_order_edit");
        assert_eq!(
            notices[0].title,
            aeris_desktop::trading::stale_order_notice()
        );
        assert!(!notices[0].detail.contains("StaleRevision"));
    });
}

#[gpui::test]
fn pane_harness_working_limit_accepts_both_exit_drags_before_fill(cx: &mut TestAppContext) {
    use aeris_trading::{FixedPoint, OrderSide, OrderType, TimeInForce};
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (owner, root, account, _, instrument, _, _clock) =
        trading_store::real_owner_fill_fixture_for_with_clock("hyperliquid");
    let subscription = owner.subscribe().expect("owner subscription");
    let product = owner_product(&instrument, 2, 0);
    let (mut harness, cx) =
        PaneHarness::open_trading(&owner, &subscription, product.clone(), 120, cx);
    let mut entry = aeris_desktop::trading::prepare_product_order(
        1_000_000_000_000,
        &product,
        aeris_desktop::trading::OrderEntry {
            side: OrderSide::Buy,
            account_key: Some(account.as_str().into()),
            quantity: aeris_desktop::trading::OrderQuantity::ONE,
            order_type: OrderType::Limit,
            time_in_force: TimeInForce::Day,
        },
    )
    .expect("entry");
    entry.order_type = OrderType::RestingAt;
    entry.limit_price = Some(FixedPoint::try_new(17_700, 2).expect("limit"));
    entry.stop_price = entry.limit_price;
    let parent = owner.place_order(entry, false).expect("staged entry");
    let chart = cx.read(|cx| harness.pane.read(cx).chart.clone().expect("chart"));
    drag_both_exits(&mut harness, &owner, &subscription, &chart, &parent, cx);
    let mut previous = parent;
    for _ in 0..2 {
        let price = chart_price(previous.limit_price).expect("entry price");
        let hit = cx.read(|cx| {
            chart
                .read(cx)
                .diagnostic_trading_order_hit_point(previous.client_order_id.as_str(), price)
                .expect("entry stays draggable with protection")
        });
        drag_pane_protection(cx, hit);
        let state = owner.snapshot().expect("changed order");
        assert_eq!(state.fills.len(), 0);
        let current = state
            .orders
            .iter()
            .find(|order| order.id == previous.id)
            .expect("same entry");
        assert!(current.revision > previous.revision);
        assert_ne!(current.limit_price, previous.limit_price);
        assert_eq!(state.planned_legs.len(), 2);
        previous = current.clone();
        harness.adopt_owner_publication(&subscription, cx);
        cx.run_until_parked();
    }
    owner
        .shutdown(aeris_desktop::test_support::TRADING_OWNER_TEST_SHUTDOWN)
        .expect("stop");
    std::fs::remove_dir_all(root).expect("remove test root");
}

fn drag_both_exits(
    harness: &mut PaneHarness,
    owner: &aeris_trading_runtime::TradingService,
    subscription: &aeris_trading_runtime::TradingSubscription,
    chart: &Entity<AerisChartView>,
    parent: &aeris_trading::Order,
    cx: &mut VisualTestContext,
) {
    for (target, delta) in [(true, -24.0), (false, 24.0)] {
        harness.adopt_owner_publication(subscription, cx);
        cx.run_until_parked();
        let hit = cx.read(|cx| {
            let chart = chart.read(cx);
            let id = parent.client_order_id.as_str();
            if target {
                chart.diagnostic_take_profit_hit_point(id, 177.0)
            } else {
                chart.diagnostic_stop_loss_hit_point(id, 177.0)
            }
            .expect("working entry handle")
        });
        let end = gpui::point(hit.x, hit.y + gpui::px(delta));
        let modifiers = gpui::Modifiers::none();
        let button = gpui::MouseButton::Left;
        cx.simulate_mouse_move(hit, None, modifiers);
        cx.simulate_mouse_down(hit, button, modifiers);
        cx.simulate_mouse_move(end, Some(button), modifiers);
        cx.simulate_mouse_up(end, button, modifiers);
        cx.run_until_parked();
        let state = owner.snapshot().expect("owner state");
        assert_eq!(state.fills.len(), 0);
        assert_eq!(state.planned_legs.len(), if target { 1 } else { 2 });
    }
    harness.adopt_owner_publication(subscription, cx);
    cx.run_until_parked();
    cx.read(|cx| {
        let snapshot = chart.read(cx).trading_snapshot();
        assert_eq!(snapshot.orders.len(), 3);
        let entries: Vec<_> = snapshot
            .orders
            .iter()
            .filter(|o| o.role == ChartOrderRole::Working)
            .collect();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].kind, ChartOrderKind::Limit);
        assert_eq!(entries[0].stop_price, None);
        assert_eq!(entries[0].quantity, 1.0);
        assert!(snapshot.instrument.point_value.is_some());
    });
}

#[gpui::test]
fn pane_harness_protective_drag_owner_stale_revision_posts_one_notice_and_restores_line(
    cx: &mut TestAppContext,
) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (owner, root, account, _, instrument, _, clock) =
        trading_store::real_owner_fill_fixture_for_with_clock("hyperliquid");
    let subscription = owner.subscribe().expect("owner subscription");
    let product = owner_product(&instrument, 2, 0);
    let (harness, cx) = PaneHarness::open_trading(&owner, &subscription, product.clone(), 120, cx);
    let protected = place_owner_protective_target(&owner, &product, &account);
    harness.adopt_owner_publication(&subscription, cx);
    harness.adopt_owner_publication(&subscription, cx);
    cx.run_until_parked();
    let (chart, hit) = protective_target_hit(&harness, &protected, cx);
    // The owner fills the target, but the pane still holds its earlier working publication.
    let filled =
        fill_owner_protective_target(&owner, &subscription, &clock, &instrument, &protected);
    cx.read(|cx| {
        assert_eq!(
            chart.read(cx).trading_snapshot().orders.len(),
            1,
            "pane still shows the stale working target"
        );
    });

    drag_pane_protection(cx, hit);
    assert_stale_protection_notice(&harness, cx);
    // Repaint the same stale publication to prove a second real drag deduplicates the key.
    harness.pane.update(cx, |pane, cx| {
        let store = pane.lifecycle.trading_store().expect("pane TradingStore");
        workspace_layout::apply_trading_snapshot(pane, &store, cx);
    });
    cx.run_until_parked();
    cx.read(|cx| assert_eq!(chart.read(cx).trading_snapshot().orders.len(), 1));
    drag_pane_protection(cx, hit);
    assert_stale_protection_notice(&harness, cx);
    harness.pane.update(cx, |pane, cx| {
        let store = pane.lifecycle.trading_store().expect("pane TradingStore");
        store.update(cx, |store, cx| {
            store.apply_test_publication(filled);
            cx.notify();
        });
        workspace_layout::apply_trading_snapshot(pane, &store, cx);
    });
    cx.run_until_parked();
    cx.read(|cx| {
        let pane = harness.pane.read(cx);
        let chart = pane.chart.as_ref().expect("chart").read(cx);
        assert!(
            chart.trading_snapshot().orders.is_empty(),
            "the adopted owner publication repaints the filled state"
        );
        assert!(chart.rendered_viewport_size().0 >= 500.0);
    });
    owner
        .shutdown(aeris_desktop::test_support::TRADING_OWNER_TEST_SHUTDOWN)
        .expect("owner stopped");
    std::fs::remove_dir_all(root).expect("remove test root");
}

fn protective_target_hit(
    harness: &PaneHarness,
    protected: &aeris_trading::Order,
    cx: &mut VisualTestContext,
) -> (Entity<AerisChartView>, gpui::Point<gpui::Pixels>) {
    cx.read(|cx| {
        let pane = harness.pane.read(cx);
        let line = &pane
            .chart
            .as_ref()
            .expect("chart")
            .read(cx)
            .trading_snapshot()
            .orders[0];
        assert_eq!(line.role, ChartOrderRole::TakeProfit);
        assert_eq!(line.id.as_str(), protected.client_order_id.as_str());
        assert_eq!(line.price, 177.0);
    });
    let chart = cx.read(|cx| harness.pane.read(cx).chart.clone().expect("chart"));
    let hit = cx.read(|cx| {
        chart
            .read(cx)
            .diagnostic_trading_order_hit_point(protected.client_order_id.as_str(), 177.0)
            .expect("painted protective line has an engine drag hit")
    });
    (chart, hit)
}

#[gpui::test]
fn pane_harness_open_session_owner_cancels_resting_orders_and_rejects_missing_quote(
    cx: &mut TestAppContext,
) {
    use aeris_trading::market::{FeedReason, FeedState, MarketFeedEvent};
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (owner, root, account, _, instrument, _) =
        trading_store::real_owner_fill_fixture_for("hyperliquid");
    let subscription = owner.subscribe().expect("owner subscription");
    let product = owner_product(&instrument, 0, 0);
    let (harness, cx) = PaneHarness::open_trading(&owner, &subscription, product.clone(), 12, cx);
    let first = place_scope_resting_order(&owner, &product, &account, "pane-scope-cancel");
    harness.adopt_owner_publication(&subscription, cx);
    cx.run_until_parked();
    cx.read(|cx| {
        let pane = harness.pane.read(cx);
        let chart = pane.chart.as_ref().expect("populated chart").read(cx);
        assert_eq!(
            chart.trading_snapshot().orders.len(),
            1,
            "resting owner order is drawn"
        );
        assert_eq!(chart.trading_snapshot().orders[0].price, 99.0);
    });
    let cancelled = owner
        .cancel_all(Some(account.clone()))
        .expect("scoped cancel");
    assert_eq!(cancelled.len(), 1);
    assert_eq!(cancelled[0].id, first.id);
    assert_eq!(cancelled[0].status, aeris_trading::OrderStatus::Cancelled);
    harness.adopt_owner_publication(&subscription, cx);
    let second = place_scope_resting_order(&owner, &product, &account, "pane-scope-kill");
    harness.adopt_owner_publication(&subscription, cx);
    let feed = owner
        .attach_market_feed(Arc::new(ScriptedInterest))
        .expect("scripted feed");
    feed.push(MarketFeedEvent::Feed {
        instrument_id: instrument,
        provider_generation: 1,
        state: FeedState::Unavailable {
            reason: FeedReason::QuoteMissing,
        },
    })
    .expect("remove owner quote");
    owner.status().expect("quote removal adopted");
    assert_owner_rejects_unpriced_modify(&owner, &second);
    verify_unpriced_kill(&owner, account, second);
    harness.adopt_owner_publication(&subscription, cx);
    cx.read(|cx| {
        let pane = harness.pane.read(cx);
        assert_eq!(
            pane.chart
                .as_ref()
                .expect("chart")
                .read(cx)
                .trading_snapshot()
                .orders,
            []
        );
    });
    owner
        .shutdown(aeris_desktop::test_support::TRADING_OWNER_TEST_SHUTDOWN)
        .expect("owner stopped");
    std::fs::remove_dir_all(root).expect("remove test root");
}

fn verify_unpriced_kill(
    owner: &aeris_trading_runtime::TradingService,
    account: aeris_trading::TradingAccountId,
    second: aeris_trading::Order,
) {
    use aeris_trading::OrderStatus;
    use aeris_trading_runtime::OrderCommandError;
    let killed = owner
        .kill_switch(Some(account), "scope fixture".into(), 1_000_000_000_000)
        .expect("kill cancels resting order without quote");
    assert_eq!(killed.cancelled.len(), 1);
    assert_eq!(killed.cancelled[0].id, second.id);
    let stale = owner
        .cancel_order_checked(aeris_trading_runtime::RevisionedCancelOrder {
            client_order_id: second.client_order_id,
            expected_revision: Some(second.revision),
        })
        .expect_err("the owner rejects the retired revision");
    assert!(matches!(stale, OrderCommandError::StaleRevision { current }
        if current.id == second.id && current.status == OrderStatus::Cancelled));
}

fn open_provisional_default(
    cx: &mut TestAppContext,
) -> (
    PaneHarness,
    InstallProviderInstrument,
    &mut VisualTestContext,
) {
    use aeris_contracts::{ProviderContractMetadata, ProviderInstrumentClass};
    let mut product = aeris_desktop::test_support::fixture_public_crypto();
    product.contract_metadata = Some(Box::new(ProviderContractMetadata {
        instrument_class: Some(ProviderInstrumentClass::CryptoPerpetual as i32),
        currency: Some("USDC".into()),
        ..Default::default()
    }));
    assert!(aeris_market_runtime::market_service::instrument_terms_from_install(&product).is_err());
    let descriptor = aeris_market_runtime::InstrumentDescriptor::from_install(
        &product,
        aeris_market_providers::built_in_provider_presentations()
            .iter()
            .find(|presentation| presentation.id == product.provider)
            .expect("published default provider"),
        true,
    )
    .expect("the provisional default has chart metadata without verified trading terms");

    let (harness, cx) = PaneHarness::open_with_product(
        WorkspaceSurfaceRestore::default(),
        false,
        product.clone(),
        ChartInterval::Minute1,
        cx,
    );
    harness
        .publications
        .send(PaneProjectionEvent::LocalCommandOutcome(
            LocalCommandOutcome::BoundDescriptor {
                generation: 1,
                descriptor: Box::new(descriptor),
                provider_display_name: "Hyperliquid".into(),
            },
        ))
        .expect("default descriptor");
    harness
        .publications
        .send(PaneProjectionEvent::LocalCommandOutcome(
            LocalCommandOutcome::SelectedInstrument {
                generation: 1,
                instrument: product.clone(),
            },
        ))
        .expect("default selection");
    harness
        .pane
        .update(cx, |pane, cx| assert_eq!(pane.poll_market_worker(cx), 2));
    (harness, product, cx)
}

#[gpui::test]
fn fresh_default_partial_terms_cover_chart_and_stay_ready_through_live_updates(
    cx: &mut TestAppContext,
) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (harness, product, cx) = open_provisional_default(cx);

    let series = engine_market_worker::series_key(&product, ChartInterval::Minute1)
        .expect("default minute series");
    let events = FixtureMarketEvents::default();
    let bar = fixture_bar();
    harness
        .publications
        .send(runtime_bar_snapshot_message(
            &product, &series, bar, &events, 1, 1,
        ))
        .expect("initial covering snapshot");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
        assert_ne!(
            pane.chart_state,
            ChartState::Error,
            "the initial snapshot must be accepted"
        );
        assert!(pane.chart.is_some(), "the covering bar installs a chart");
    });
    harness
        .publications
        .send(harness.fixture_readiness(
            1,
            aeris_market_runtime::SeriesLoadState::Live,
            "current coverage is live",
        ))
        .expect("runtime ready");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
        assert_eq!(pane.chart_state, ChartState::Ready);
    });
    for revision in 2..=4 {
        harness
            .publications
            .send(default_live_tail_event(
                &product, &series, bar, &events, revision,
            ))
            .expect("live update");
        harness.pane.update(cx, |pane, cx| {
            assert_eq!(pane.poll_market_worker(cx), 1);
            assert_eq!(
                pane.chart_state,
                ChartState::Ready,
                "live revision {revision}"
            );
            assert!(pane.chart.is_some());
            assert_eq!(pane.chart_failure, None);
        });
    }
}

fn default_live_tail_event(
    product: &InstallProviderInstrument,
    series: &aeris_market_data::BarSeriesKey,
    bar: aeris_market_data::MarketBar,
    events: &FixtureMarketEvents,
    revision: u64,
) -> PaneProjectionEvent {
    let timestamp = 300 + i64::try_from(revision - 1).expect("small revision") * 60;
    let tail = events.update(
        &FixtureSeries {
            series: series.clone(),
            provider_generation: product.session_generation,
            price_scale: u8::try_from(product.price_scale).expect("price scale"),
            quantity_scale: u8::try_from(product.quantity_scale).expect("quantity scale"),
        },
        1,
        revision,
        aeris_market_runtime::SeriesTailOperation::Append,
        FixtureBar::Closed(aeris_market_data::MarketBar {
            source_sequence: revision,
            exchange_timestamp_seconds: timestamp,
            exchange_timestamp_unix_nanos: timestamp * 1_000_000_000,
            ..bar
        }),
    );
    PaneProjectionEvent::RuntimeProjection(aeris_desktop::market_worker::RuntimeProjection::series(
        tail,
        timestamp * 1_000_000_000,
        None,
    ))
}

#[gpui::test]
fn pane_harness_four_restored_panes_apply_one_initial_reply_each(cx: &mut TestAppContext) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let saved_instrument = local_state::fixture_workspace().watchlist_entries[0]
        .instrument
        .clone()
        .expect("fixture product");
    let mut panes = Vec::new();
    let mut dispatches = Vec::new();
    for (index, (symbol, interval)) in [
        ("BTC", ChartInterval::Minute1),
        ("ETH", ChartInterval::Minute5),
        ("SOL", ChartInterval::Hour1),
        ("HYPE", ChartInterval::Day3),
    ]
    .into_iter()
    .enumerate()
    {
        let mut product = saved_instrument.clone();
        product.instrument_id = format!("hyperliquid:perp:{symbol}");
        product.provider_symbol = symbol.into();
        product.display_symbol = format!("{symbol}-USDC");
        product.entitlement_id = format!("saved-entitlement-{index}");
        let consumer_id = index as u64 + 1;
        let request = engine_market_worker::restored_selection_for_pane_harness(
            product.clone(),
            interval,
            consumer_id,
        );
        assert_eq!(request.consumer_id, consumer_id);
        assert_eq!(request.generation, 1);
        assert_eq!(request.interval, interval);
        assert_eq!(
            request.instrument,
            aeris_market_runtime::InstrumentRequest::restored(&product)
        );
        dispatches.push(request);
        let (harness, cx) = PaneHarness::open_with_product(
            WorkspaceSurfaceRestore::default(),
            false,
            product.clone(),
            interval,
            cx,
        );
        cx.read(|cx| {
            let pane = harness.pane.read(cx);
            assert_eq!(pane.product.as_ref(), Some(&product));
            assert_eq!(pane.interval, interval);
            assert!(pane.chart_pane_controller.accept_publication(1));
        });
        panes.push((harness, product, interval));
    }
    assert_eq!(
        dispatches.len(),
        4,
        "four exact restored selection commands"
    );
    assert_eq!(panes.len(), 4);
    for (harness, product, interval) in &mut panes {
        check_restored_reply(harness, product, *interval, cx);
    }
}

fn check_restored_reply(
    harness: &PaneHarness,
    product: &InstallProviderInstrument,
    interval: ChartInterval,
    cx: &mut TestAppContext,
) {
    harness
        .publications
        .send(PaneProjectionEvent::LocalCommandOutcome(
            aeris_desktop::market_worker::LocalCommandOutcome::SelectedInstrument {
                generation: 1,
                instrument: product.clone(),
            },
        ))
        .expect("restored selection reply enters mailbox");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
    });
    let mut duplicate = product.clone();
    duplicate.price_increment = Some(999);
    harness
        .publications
        .send(PaneProjectionEvent::LocalCommandOutcome(
            aeris_desktop::market_worker::LocalCommandOutcome::SelectedInstrument {
                generation: 1,
                instrument: duplicate,
            },
        ))
        .expect("duplicate reply enters mailbox");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
    });
    cx.read(|cx| {
        let pane = harness.pane.read(cx);
        assert_eq!(pane.product.as_ref(), Some(product));
        assert_eq!(pane.interval, interval);
        assert!(pane.chart_pane_controller.accept_publication(1));
    });
    assert!(
        harness
            .commands
            .as_ref()
            .expect("command receiver")
            .try_iter()
            .all(|command| !matches!(command, MarketWorkerCommand::EngineSelect(_))),
        "a restored Selected reply cannot dispatch a follow-up selection"
    );
}

#[gpui::test]
fn pane_harness_one_user_selection_command_and_one_applied_reply(cx: &mut TestAppContext) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (mut harness, cx) = PaneHarness::open(cx);
    harness.publish_snapshot(12, cx);
    let requests = harness.commands.as_ref().expect("command receiver");
    assert!(
        requests
            .try_iter()
            .all(|command| !matches!(command, MarketWorkerCommand::EngineSelect(_))),
        "startup sends no user selection"
    );
    harness.pane.update(cx, |pane, cx| {
        assert!(pane.select_interval(ChartInterval::Minute5, cx));
    });
    let selections: Vec<_> = requests
        .try_iter()
        .filter_map(|command| match command {
            MarketWorkerCommand::EngineSelect(request) => Some(request),
            _ => None,
        })
        .collect();
    let [request] = selections.as_slice() else {
        panic!("exactly one selection command");
    };
    assert_eq!(request.interval, ChartInterval::Minute5);
    let sequence = request.sequence;
    for _ in 0..2 {
        harness
            .publications
            .send(PaneProjectionEvent::LocalCommandOutcome(
                LocalCommandOutcome::EngineSelection {
                    sequence,
                    succeeded: true,
                },
            ))
            .expect("fixture reply enters mailbox");
    }
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 2);
        assert_eq!(pane.interval, ChartInterval::Minute5);
        assert_eq!(pane.chart_pane_controller.pending_selection(), None);
        assert!(pane.chart_pane_controller.accept_publication(sequence));
    });
    assert!(
        requests
            .try_iter()
            .all(|command| !matches!(command, MarketWorkerCommand::EngineSelect(_))),
        "Selected sends no second selection"
    );
}

fn market_session_status(
    product: &InstallProviderInstrument,
    phase: aeris_market_runtime::MarketSessionPhase,
) -> aeris_market_runtime::MarketSessionStatus {
    aeris_market_runtime::MarketSessionStatus {
        instrument_id: product.instrument_id.clone(),
        phase,
        source: aeris_market_runtime::MarketSessionSource::ProviderCalendar,
        session_start_unix_nanos: None,
        session_end_unix_nanos: None,
        next_open_unix_nanos: None,
    }
}

#[gpui::test]
fn pane_harness_session_status_rejects_retired_selection_after_marker(cx: &mut TestAppContext) {
    use aeris_market_runtime::{MarketSessionPhase, MarketSessionStatus};
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());

    let (mut harness, cx) = PaneHarness::open(cx);
    harness.publish_snapshot(12, cx);
    let old_status = cx.read(|cx| {
        market_session_status(
            harness.pane.read(cx).product.as_ref().expect("product"),
            MarketSessionPhase::Closed,
        )
    });
    let sequence = harness
        .begin_interval_switch(ChartInterval::Minute5, cx)
        .expect("selection request");
    harness
        .publications
        .send(PaneProjectionEvent::SessionStatus {
            generation: 1,
            status: LocalSessionStatus::MarketSession(old_status.clone()),
        })
        .expect("old status while pending");
    harness.pane.update(cx, |pane, cx| {
        pane.poll_market_worker(cx);
        assert_eq!(pane.market_session_status.as_ref(), Some(&old_status));
    });
    harness
        .publications
        .send(PaneProjectionEvent::SessionStatus {
            generation: 1,
            status: LocalSessionStatus::MarketSession(MarketSessionStatus {
                instrument_id: "uncommitted instrument".into(),
                ..old_status.clone()
            }),
        })
        .expect("catalog status ahead of selection");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
        assert_eq!(pane.market_session_status.as_ref(), Some(&old_status));
    });
    harness.commit_selection(sequence);
    harness
        .publications
        .send(PaneProjectionEvent::SessionStatus {
            generation: 1,
            status: LocalSessionStatus::MarketSession(old_status.clone()),
        })
        .expect("queued stale status");
    let new_status = MarketSessionStatus {
        phase: MarketSessionPhase::Regular,
        ..old_status.clone()
    };
    harness
        .publications
        .send(PaneProjectionEvent::SessionStatus {
            generation: sequence,
            status: LocalSessionStatus::MarketSession(new_status.clone()),
        })
        .expect("new status");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 3);
        assert_eq!(pane.market_session_status.as_ref(), Some(&new_status));
    });
}

fn order_book_frame(
    product: &InstallProviderInstrument,
    events: &FixtureMarketEvents,
    generation: u64,
    revision: u64,
) -> PaneProjectionEvent {
    use aeris_market_data::{OrderBookPublication, OrderBookState};
    PaneProjectionEvent::RuntimeProjection(aeris_desktop::market_worker::RuntimeProjection::event(
        events.order_book(
            generation,
            OrderBookPublication {
                provider_id: product.provider.clone(),
                instrument_id: product.instrument_id.clone(),
                entitlement_id: product.entitlement_id.clone(),
                session_generation: product.session_generation,
                revision,
                source_watermark: revision,
                bbo_source_watermark: revision,
                state: OrderBookState::Ready,
                bids: vec![],
                asks: vec![],
                best_bid: None,
                best_ask: None,
                traded_volumes: std::collections::BTreeMap::default(),
                trade_source_watermark: revision,
                top_of_book_only: false,
            },
        ),
    ))
}

#[gpui::test]
fn pane_harness_live_pill_fits_in_the_order_book_title_bar(cx: &mut TestAppContext) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (mut harness, cx) = PaneHarness::open(cx);
    harness.publish_snapshot(12, cx);
    let product = cx.read(|cx| {
        harness
            .pane
            .read(cx)
            .product
            .clone()
            .expect("fixture product")
    });
    harness
        .publications
        .send(order_book_frame(
            &product,
            &FixtureMarketEvents::default(),
            1,
            1,
        ))
        .expect("depth");
    harness.pane.update(cx, |pane, cx| {
        pane.chrome
            .set_side_panel_visible(SidePanel::OrderBook, true);
        pane.poll_market_worker(cx);
        cx.notify();
    });
    cx.run_until_parked();
    let badge = cx.debug_bounds("LIVE").expect("live book badge");
    assert!(
        badge.bottom() <= px(side_panel_dock::SIDE_PANEL_HEADER_HEIGHT),
        "{badge:?}"
    );
}

#[gpui::test]
fn pane_harness_order_book_rejects_retired_selection_even_with_higher_revision(
    cx: &mut TestAppContext,
) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (mut harness, cx) = PaneHarness::open(cx);
    harness.publish_snapshot(12, cx);
    let product = cx.read(|cx| {
        harness
            .pane
            .read(cx)
            .product
            .clone()
            .expect("fixture product")
    });
    let events = FixtureMarketEvents::default();
    let frame = |generation, revision| order_book_frame(&product, &events, generation, revision);
    harness
        .publications
        .send(frame(1, 1))
        .expect("initial order book");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
        assert_eq!(
            pane.order_book.read(cx).frame().map(|f| f.revision),
            Some(1)
        );
        assert!(pane.select_interval(ChartInterval::Minute5, cx));
    });
    let sequence = harness.next_selection_sequence().expect("selection");
    harness
        .publications
        .send(frame(sequence, 90))
        .expect("early replacement frame");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
        assert_ne!(
            pane.order_book.read(cx).frame().map(|f| f.revision),
            Some(90)
        );
    });
    harness
        .publications
        .send(PaneProjectionEvent::LocalCommandOutcome(
            LocalCommandOutcome::EngineSelection {
                sequence,
                succeeded: true,
            },
        ))
        .expect("selection marker");
    harness
        .publications
        .send(frame(1, 99))
        .expect("retired higher revision");
    harness
        .publications
        .send(frame(sequence, 2))
        .expect("current frame");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 3);
        let book = pane.order_book.read(cx);
        assert_eq!(book.frame().map(|f| f.selection_generation), Some(sequence));
        assert_eq!(book.frame().map(|f| f.revision), Some(2));
    });
}

#[gpui::test]
fn pane_harness_failed_pending_interval_restores_chart_and_deduplicates_notice(
    cx: &mut TestAppContext,
) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (mut harness, cx) = PaneHarness::open(cx);
    harness.publish_snapshot(12, cx);
    let (old_chart, old_product) = harness.original_chart(cx);
    let old_status = market_session_status(
        old_product.as_ref().expect("initial instrument"),
        aeris_market_runtime::MarketSessionPhase::Regular,
    );
    for _ in 0..2 {
        harness.pane.update(cx, |pane, cx| {
            assert!(pane.select_interval(ChartInterval::Minute5, cx));
        });
        let sequence = harness
            .commands
            .as_ref()
            .expect("command receiver")
            .try_iter()
            .find_map(|command| match command {
                MarketWorkerCommand::EngineSelect(request) => Some(request.sequence),
                _ => None,
            })
            .expect("selection request");
        harness
            .publications
            .send(PaneProjectionEvent::LocalCommandOutcome(
                LocalCommandOutcome::EngineSelection {
                    sequence,
                    succeeded: false,
                },
            ))
            .expect("selection failure enters mailbox");
        harness
            .publications
            .send(PaneProjectionEvent::SessionStatus {
                generation: 1,
                status: LocalSessionStatus::MarketSession(old_status.clone()),
            })
            .expect("previous chart status after rejected selection");
        harness.pane.update(cx, |pane, cx| {
            assert_eq!(pane.poll_market_worker(cx), 2);
        });
        cx.run_until_parked();
        cx.read(|cx| {
            let pane = harness.pane.read(cx);
            assert_eq!(
                pane.chart.as_ref().map(Entity::entity_id),
                Some(old_chart.entity_id())
            );
            assert_eq!(pane.product, old_product);
            assert_eq!(pane.interval, ChartInterval::Minute1);
            assert_eq!(pane.chart_state, ChartState::Ready);
            assert_eq!(pane.market_session_status.as_ref(), Some(&old_status));
            let toaster = &harness.window.read(cx).toaster;
            assert_eq!(toaster.notices().len(), 1);
            assert_eq!(toaster.notices()[0].title, "Timeframe unavailable");
            assert_eq!(
                toaster.live_notice_cards(toaster::ToastStack::of(&harness.pane)),
                1
            );
        });
    }
}

#[gpui::test]
fn pane_harness_retired_recovery_cannot_fail_the_replacement_chart(cx: &mut TestAppContext) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (mut harness, cx) = PaneHarness::open(cx);
    harness.publish_snapshot(12, cx);
    harness
        .publications
        .send(harness.fixture_recovering(1, "fixture stream invalid"))
        .expect("stream invalidation");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
    });
    let request_id = harness
        .commands
        .as_ref()
        .expect("command receiver")
        .try_iter()
        .find_map(|command| match command {
            MarketWorkerCommand::Recovery { command, .. } => Some(command.request_id),
            _ => None,
        })
        .expect("recovery request");
    let sequence = harness
        .begin_interval_switch(ChartInterval::Minute5, cx)
        .expect("replacement selection");
    harness
        .publications
        .send(PaneProjectionEvent::LocalCommandOutcome(
            LocalCommandOutcome::EngineSelection {
                sequence,
                succeeded: true,
            },
        ))
        .expect("replacement marker");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
    });
    let before = cx.read(|cx| harness.pane.read(cx).chart_state);
    harness
        .publications
        .send(PaneProjectionEvent::LocalCommandOutcome(
            aeris_desktop::market_worker::LocalCommandOutcome::Recovery {
                generation: 1,
                request_id,
                failure: aeris_desktop::market_worker::MarketRecoveryFailure::Failed(
                    "retired private recovery failure".into(),
                ),
            },
        ))
        .expect("retired recovery");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
        assert_eq!(pane.chart_state, before);
        assert_eq!(pane.chart_failure, None);
    });
    cx.read(|cx| assert_eq!(harness.window.read(cx).toaster.notices(), []));
}

#[gpui::test]
fn pane_harness_recovery_keeps_fenced_snapshot_until_exact_request_projection(
    cx: &mut TestAppContext,
) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (mut harness, cx) = PaneHarness::open(cx);
    harness.publish_snapshot(12, cx);
    harness
        .publications
        .send(harness.fixture_recovering(1, "fixture stream invalid"))
        .expect("recovery state");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
    });
    let request_id = harness.recovery_request_id();
    let product = cx.read(|cx| harness.pane.read(cx).product.clone().expect("product"));
    let PaneProjectionEvent::RuntimeProjection(aeris_desktop::market_worker::RuntimeProjection {
        event,
        received_unix_nanos: Some(received_unix_nanos),
        ..
    }) = harness.fixture_snapshot(&product, ChartInterval::Minute1, 1, 12)
    else {
        unreachable!("fixture publishes a canonical snapshot");
    };
    let epoch = event.epoch;
    harness
        .publications
        .send(PaneProjectionEvent::RuntimeProjection(
            aeris_desktop::market_worker::RuntimeProjection {
                event,
                received_unix_nanos: Some(received_unix_nanos),
                recovery_request_id: Some(request_id + 1),
                selection_generation: None,
            },
        ))
        .expect("stale request");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
        assert_eq!(pane.chart_state, ChartState::Recovering);
    });
    let PaneProjectionEvent::RuntimeProjection(aeris_desktop::market_worker::RuntimeProjection {
        event,
        received_unix_nanos: Some(received_unix_nanos),
        ..
    }) = harness.fixture_snapshot(&product, ChartInterval::Minute1, 1, 12)
    else {
        unreachable!("fixture publishes a canonical snapshot");
    };
    assert_eq!(event.epoch, epoch);
    harness
        .publications
        .send(PaneProjectionEvent::RuntimeProjection(
            aeris_desktop::market_worker::RuntimeProjection {
                event,
                received_unix_nanos: Some(received_unix_nanos),
                recovery_request_id: Some(request_id),
                selection_generation: None,
            },
        ))
        .expect("current recovery");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
        assert_eq!(pane.chart_state, ChartState::Ready);
        assert_eq!(pane.chart_failure, None);
    });
    cx.read(|cx| assert_eq!(harness.window.read(cx).toaster.notices(), []));
}

#[gpui::test]
fn pane_harness_rapid_switch_rolls_back_to_the_displayed_binding(cx: &mut TestAppContext) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (mut harness, cx) = PaneHarness::open(cx);
    harness.publish_snapshot(12, cx);
    let (old_chart, old_product) = harness.original_chart(cx);
    let product = old_product.expect("original instrument");
    let viewport = old_chart.update(cx, |chart, cx| {
        assert!(chart.set_visible_time_range_unix_nanos(
            1_735_689_600_000_000_000,
            1_735_689_780_000_000_000,
        ));
        assert!(!chart.is_at_latest());
        cx.notify();
        chart
            .visible_time_range_unix_nanos()
            .expect("panned viewport")
    });
    let b = harness.commit_interval_switch(ChartInterval::Minute5, cx);
    let c = harness.commit_interval_switch(ChartInterval::Minute15, cx);
    let stale = harness.fixture_snapshot(&product, ChartInterval::Minute5, b, 12);
    harness.deliver(stale, cx);
    harness.deliver(
        harness.fixture_readiness(c, aeris_market_runtime::SeriesLoadState::Failed, "fixture"),
        cx,
    );
    cx.read(|cx| {
        let pane = harness.pane.read(cx);
        assert_eq!(
            pane.chart.as_ref().map(Entity::entity_id),
            Some(old_chart.entity_id())
        );
        assert_eq!(pane.interval, ChartInterval::Minute1, "B never displayed");
        assert!(!pane.chart_pane_controller.accept_publication(b));
        assert!(!pane.chart_pane_controller.accept_publication(c));
    });
    let request = harness
        .commands
        .as_ref()
        .expect("commands")
        .try_iter()
        .find_map(|command| match command {
            MarketWorkerCommand::EngineSelect(request) => Some(request),
            _ => None,
        })
        .expect("restoring demand");
    assert_eq!(request.interval, ChartInterval::Minute1);
    assert_eq!(request.product, product);
    assert!(request.sequence > c);
    harness.commit_selection(request.sequence);
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
        assert_eq!(pane.persistence.restored_viewport(), Some(viewport));
    });
    let restored = harness.fixture_snapshot(&product, request.interval, request.sequence, 12);
    harness.deliver(restored, cx);
    cx.read(|cx| {
        let pane = harness.pane.read(cx);
        let chart = pane.chart.as_ref().expect("restored chart").read(cx);
        assert_eq!(chart.visible_time_range_unix_nanos(), Some(viewport));
        assert!(!pane.chart_pane_controller.chart_needs_replacement());
    });
}

#[gpui::test]
fn pane_harness_rapid_switch_restores_b_once_b_has_displayed(cx: &mut TestAppContext) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (mut harness, cx) = PaneHarness::open(cx);
    harness.publish_snapshot(12, cx);
    let (_, product) = harness.original_chart(cx);
    let product = product.expect("initial instrument");
    let b = harness.commit_interval_switch(ChartInterval::Minute5, cx);
    let snapshot = harness.fixture_snapshot(&product, ChartInterval::Minute5, b, 12);
    harness.deliver(snapshot, cx);
    let (displayed, _) = harness.original_chart(cx);
    let c = harness.commit_interval_switch(ChartInterval::Minute15, cx);
    harness.deliver(
        harness.fixture_readiness(c, aeris_market_runtime::SeriesLoadState::Failed, "fixture"),
        cx,
    );
    cx.read(|cx| {
        let pane = harness.pane.read(cx);
        assert_eq!(
            pane.chart.as_ref().map(Entity::entity_id),
            Some(displayed.entity_id())
        );
        assert_eq!(pane.interval, ChartInterval::Minute5);
        assert!(pane.chart_pane_controller.accept_publication(b));
        assert!(!pane.chart_pane_controller.accept_publication(c));
    });
}

#[gpui::test]
fn pane_harness_failed_committed_interval_restores_previous_chart_with_one_notice(
    cx: &mut TestAppContext,
) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (mut harness, cx) = PaneHarness::open(cx);
    harness.publish_snapshot(12, cx);
    let prior_descriptor = harness.pane.update(cx, |pane, _| {
        let descriptor = pane.descriptor.as_mut().expect("bound descriptor");
        descriptor.venue = "Fixture Venue".into();
        descriptor.clone()
    });
    let (old_chart, old_product) = harness.original_chart(cx);
    let sequence = harness
        .begin_interval_switch(ChartInterval::Minute5, cx)
        .expect("selection request");
    harness.commit_selection(sequence);
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
    });
    let state_before_retired_failure = cx.read(|cx| harness.pane.read(cx).chart_state);
    harness
        .publications
        .send(harness.fixture_readiness(
            1,
            aeris_market_runtime::SeriesLoadState::Failed,
            "retired provider failure",
        ))
        .expect("retired failure enters mailbox");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
        assert_eq!(pane.chart_state, state_before_retired_failure);
        assert_eq!(pane.chart_failure, None);
    });
    harness
        .publications
        .send(harness.fixture_readiness(
            sequence,
            aeris_market_runtime::SeriesLoadState::Failed,
            "private provider failure",
        ))
        .expect("failure enters mailbox");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
    });
    cx.run_until_parked();
    cx.read(|cx| {
        let pane = harness.pane.read(cx);
        assert_eq!(pane.product, old_product);
        assert_eq!(pane.descriptor.as_ref(), Some(&prior_descriptor));
        assert_eq!(pane.interval, ChartInterval::Minute1);
        assert_eq!(
            pane.chart.as_ref().map(Entity::entity_id),
            Some(old_chart.entity_id())
        );
        assert_eq!(pane.chart_state, ChartState::Ready);
        let notices = harness.window.read(cx).toaster.notices();
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].title, "Timeframe unavailable");
        assert!(!notices[0].detail.contains("private provider failure"));
    });
}

#[gpui::test]
fn pane_harness_failed_committed_instrument_keeps_original_chart_and_deduplicates_notice(
    cx: &mut TestAppContext,
) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (mut harness, cx) = PaneHarness::open(cx);
    harness.publish_snapshot(12, cx);
    let (old_chart, old_product) = cx.read(|cx| {
        let pane = harness.pane.read(cx);
        (
            pane.chart.clone().expect("original chart"),
            pane.product.clone().expect("original product"),
        )
    });
    let mut replacement = old_product.clone();
    replacement.instrument_id = "different-instrument".into();
    for _ in 0..2 {
        harness.pane.update(cx, |pane, cx| {
            assert!(pane.select_installed_instrument(&replacement, cx));
        });
        let sequence = harness
            .commands
            .as_ref()
            .expect("command receiver")
            .try_iter()
            .filter_map(|command| match command {
                MarketWorkerCommand::EngineSelect(request) => Some(request.sequence),
                _ => None,
            })
            .last()
            .expect("selection request");
        harness.commit_selection(sequence);
        harness.pane.update(cx, |pane, cx| {
            assert_eq!(pane.poll_market_worker(cx), 1);
        });
        harness
            .publications
            .send(harness.fixture_readiness(
                sequence,
                aeris_market_runtime::SeriesLoadState::Failed,
                "private provider failure",
            ))
            .expect("failure enters mailbox");
        harness.pane.update(cx, |pane, cx| {
            assert_eq!(pane.poll_market_worker(cx), 1);
        });
        cx.run_until_parked();
        cx.read(|cx| {
            let pane = harness.pane.read(cx);
            assert_eq!(pane.product.as_ref(), Some(&old_product));
            assert_eq!(pane.interval, ChartInterval::Minute1);
            assert_eq!(
                pane.chart.as_ref().map(Entity::entity_id),
                Some(old_chart.entity_id())
            );
            assert_eq!(pane.chart_state, ChartState::Ready);
            let notices = harness.window.read(cx).toaster.notices();
            assert_eq!(notices.len(), 1);
            assert_eq!(notices[0].title, "Market selection unavailable");
            assert!(!notices[0].detail.contains("private provider failure"));
        });
    }
}

#[gpui::test]
fn pane_harness_interval_switch_covers_chart_until_replacement(cx: &mut TestAppContext) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (mut harness, cx) = PaneHarness::open(cx);
    harness.publish_snapshot(12, cx);
    let original = cx.read(|cx| {
        harness
            .pane
            .read(cx)
            .chart
            .as_ref()
            .expect("original chart")
            .entity_id()
    });
    let sequence = harness
        .begin_interval_switch(ChartInterval::Minute5, cx)
        .expect("interval selection");
    cx.read(|cx| {
        let pane = harness.pane.read(cx);
        assert!(
            pane.showing_superseded_series(),
            "pending interval-only switch"
        );
        assert_eq!(pane.chart.as_ref().map(Entity::entity_id), Some(original));
    });
    harness
        .publications
        .send(PaneProjectionEvent::LocalCommandOutcome(
            LocalCommandOutcome::EngineSelection {
                sequence,
                succeeded: true,
            },
        ))
        .expect("marker enters mailbox");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
    });
    cx.read(|cx| {
        let pane = harness.pane.read(cx);
        assert!(
            pane.showing_superseded_series(),
            "committed interval-only switch"
        );
        assert_eq!(pane.chart.as_ref().map(Entity::entity_id), Some(original));
        assert_eq!(pane.interval, ChartInterval::Minute5);
    });
}

fn verify_initial_loading_cover(harness: &PaneHarness, cx: &mut VisualTestContext) {
    cx.read(|cx| {
        let pane = harness.pane.read(cx);
        assert!(pane.chart.is_some());
        assert_eq!(pane.chart_state, ChartState::Loading);
        assert!(
            pane.showing_superseded_series(),
            "initial history snapshot must stay covered until live handoff completes"
        );
        let notice = workspace_layout::pane_chart_notice(pane, cx)
            .expect("loading overlay must remain visible while connecting live edge");
        assert_eq!(notice.label, ChartState::Loading.label());
        assert_eq!(notice.placement, ChartNoticePlacement::Center);
    });
}

#[gpui::test]
fn pane_harness_initial_snapshot_stays_covered_with_loading_until_live(cx: &mut TestAppContext) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (mut harness, cx) = PaneHarness::open(cx);
    let product = cx.read(|cx| harness.pane.read(cx).product.clone().expect("product"));
    let snapshot = harness.fixture_snapshot(&product, ChartInterval::Minute1, 1, 12);
    harness
        .publications
        .send(snapshot)
        .expect("initial history snapshot enters mailbox");
    harness
        .publications
        .send(harness.fixture_readiness(
            1,
            aeris_market_runtime::SeriesLoadState::Ready,
            "Market history is loaded; connecting the live edge",
        ))
        .expect("initial ready state enters mailbox");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 2);
    });
    verify_initial_loading_cover(&harness, cx);

    harness
        .publications
        .send(harness.fixture_readiness(
            1,
            aeris_market_runtime::SeriesLoadState::Live,
            "current coverage is live",
        ))
        .expect("runtime ready");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
    });
    cx.read(|cx| {
        let pane = harness.pane.read(cx);
        assert_eq!(pane.chart_state, ChartState::Ready);
        assert!(!pane.showing_superseded_series());
        assert!(workspace_layout::pane_chart_notice(pane, cx).is_none());
    });

    harness
        .publications
        .send(harness.fixture_readiness(
            1,
            aeris_market_runtime::SeriesLoadState::Resolving,
            "repairing coverage",
        ))
        .expect("runtime repairing");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
    });
    cx.read(|cx| {
        let pane = harness.pane.read(cx);
        assert_eq!(pane.chart_state, ChartState::Loading);
        assert!(
            !pane.showing_superseded_series(),
            "background repairs after initial live handoff must not re-cover the chart"
        );
        let notice = workspace_layout::pane_chart_notice(pane, cx)
            .expect("repair notice stays in corner placement");
        assert_eq!(notice.placement, ChartNoticePlacement::Corner);
    });
}

#[gpui::test]
fn pane_harness_bar_publications_reject_retired_selection(cx: &mut TestAppContext) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (mut harness, cx) = PaneHarness::open(cx);
    harness.publish_snapshot(12, cx);
    let original = cx
        .read(|cx| harness.pane.read(cx).chart.as_ref().map(Entity::entity_id))
        .expect("original chart");
    let sequence = harness
        .begin_interval_switch(ChartInterval::Minute5, cx)
        .expect("selection");
    let product = cx.read(|cx| harness.pane.read(cx).product.clone().expect("product"));
    let early = harness.fixture_snapshot(&product, ChartInterval::Minute5, sequence, 13);
    let retired = harness.fixture_snapshot(&product, ChartInterval::Minute1, 1, 13);
    let current = harness.fixture_snapshot(&product, ChartInterval::Minute5, sequence, 13);
    harness
        .publications
        .send(early)
        .expect("early replacement snapshot");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
        assert_eq!(pane.interval, ChartInterval::Minute1);
        assert_eq!(pane.chart.as_ref().map(Entity::entity_id), Some(original));
    });
    harness
        .publications
        .send(PaneProjectionEvent::LocalCommandOutcome(
            LocalCommandOutcome::EngineSelection {
                sequence,
                succeeded: true,
            },
        ))
        .expect("marker");
    harness
        .publications
        .send(retired)
        .expect("retired snapshot");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 2);
        assert_eq!(pane.interval, ChartInterval::Minute5);
        assert_eq!(
            pane.chart.as_ref().map(Entity::entity_id),
            Some(original),
            "retired bars must not install into the new selection"
        );
    });
    harness
        .publications
        .send(current)
        .expect("replacement snapshot");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
        assert_ne!(pane.chart.as_ref().map(Entity::entity_id), Some(original));
    });
    assert_retired_bar_is_ignored(&harness, &product, cx);
}

fn assert_retired_bar_is_ignored(
    harness: &PaneHarness,
    product: &InstallProviderInstrument,
    cx: &mut VisualTestContext,
) {
    let current_chart = cx.read(|cx| {
        harness
            .pane
            .read(cx)
            .chart
            .clone()
            .expect("replacement chart")
    });
    let before = cx.read(|cx| current_chart.read(cx).replay_bridge_metrics());
    let stale_delta = harness.market_events.update(
        &FixtureSeries {
            series: engine_market_worker::series_key(product, ChartInterval::Minute1)
                .expect("retired series"),
            provider_generation: product.session_generation,
            price_scale: u8::try_from(product.price_scale).expect("price scale"),
            quantity_scale: u8::try_from(product.quantity_scale).expect("quantity scale"),
        },
        1,
        100,
        aeris_market_runtime::SeriesTailOperation::Append,
        FixtureBar::Forming(aeris_market_data::MarketBar {
            source_sequence: 14,
            exchange_timestamp_seconds: 840,
            exchange_timestamp_unix_nanos: 840_000_000_000,
            open: 100,
            high: 110,
            low: 90,
            close: 105,
            volume: 7,
        }),
    );
    harness
        .publications
        .send(PaneProjectionEvent::RuntimeProjection(
            aeris_desktop::market_worker::RuntimeProjection {
                event: stale_delta,
                received_unix_nanos: Some(841_000_000_000),
                recovery_request_id: None,
                selection_generation: None,
            },
        ))
        .expect("retired update");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
        assert_eq!(
            pane.chart.as_ref().map(Entity::entity_id),
            Some(current_chart.entity_id())
        );
        assert_eq!(current_chart.read(cx).replay_bridge_metrics(), before);
    });
}

fn check_snapshot_switch_order(order: [u8; 3], cx: &mut TestAppContext) {
    let (mut harness, cx) = PaneHarness::open(cx);
    harness.publish_snapshot(12, cx);
    let original = cx.read(|cx| {
        harness
            .pane
            .read(cx)
            .chart
            .as_ref()
            .expect("original chart")
            .entity_id()
    });
    let sequence = harness
        .begin_interval_switch(ChartInterval::Minute5, cx)
        .expect("interval selection");
    let product = cx.read(|cx| harness.pane.read(cx).product.clone().expect("product"));
    let events = FixtureMarketEvents::default();
    let mut committed = false;
    let mut replacement_installed = false;
    for event in order {
        let message = match event {
            0 => PaneProjectionEvent::LocalCommandOutcome(LocalCommandOutcome::EngineSelection {
                sequence,
                succeeded: true,
            }),
            1 | 2 => {
                let interval = if event == 1 {
                    ChartInterval::Minute1
                } else {
                    ChartInterval::Minute5
                };
                let series =
                    engine_market_worker::series_key(&product, interval).expect("fixture series");
                runtime_bar_snapshot_message(
                    &product,
                    &series,
                    fixture_bar(),
                    &events,
                    if event == 1 { 1 } else { sequence },
                    14,
                )
            }
            _ => panic!("unknown switch event"),
        };
        harness.publications.send(message).expect("fixture message");
        harness.pane.update(cx, |pane, cx| {
            assert_eq!(pane.poll_market_worker(cx), 1, "order {order:?}");
            if event == 0 {
                committed = true;
            } else if event == 2 && committed {
                replacement_installed = true;
            }
            assert_eq!(
                pane.chart.as_ref().map(Entity::entity_id) != Some(original),
                replacement_installed,
                "order {order:?}, event {event}"
            );
            assert_eq!(
                pane.chart_pane_controller.chart_needs_replacement(),
                committed && !replacement_installed,
                "order {order:?}, event {event}"
            );
        });
    }
}

#[gpui::test]
fn pane_harness_snapshot_order_commit_old_new(cx: &mut TestAppContext) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    check_snapshot_switch_order([0, 1, 2], cx);
}

#[gpui::test]
fn pane_harness_snapshot_order_commit_new_old(cx: &mut TestAppContext) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    check_snapshot_switch_order([0, 2, 1], cx);
}

#[gpui::test]
fn pane_harness_snapshot_order_old_commit_new(cx: &mut TestAppContext) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    check_snapshot_switch_order([1, 0, 2], cx);
}

#[gpui::test]
fn pane_harness_snapshot_order_old_new_commit(cx: &mut TestAppContext) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    check_snapshot_switch_order([1, 2, 0], cx);
}

#[gpui::test]
fn pane_harness_snapshot_order_new_commit_old(cx: &mut TestAppContext) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    check_snapshot_switch_order([2, 0, 1], cx);
}

#[gpui::test]
fn pane_harness_snapshot_order_new_old_commit(cx: &mut TestAppContext) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    check_snapshot_switch_order([2, 1, 0], cx);
}

/// Seeded random interleavings of the commit, snapshot, tail update, readiness and trade
/// tape events from the retired and the committed selection generation: the chart is
/// replaced only by the committed generation's snapshot after the commit, retired-generation
/// events never present old data as current, and the displayed chart's order flow shows
/// only tape its own selection accepted.
#[gpui::test]
fn pane_harness_seeded_switch_interleavings_project_only_the_committed_generation(
    cx: &mut TestAppContext,
) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    // Deterministic xorshift64; no new dependency.
    let mut state = 0x9E37_79B9_7F4A_7C15u64;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    for run in 0..12u64 {
        // 1..=8 are the shuffled non-commit events; 0 is the selection commit.
        let mut pool = [1u8, 2, 3, 4, 5, 6, 7, 8];
        for index in (1..pool.len()).rev() {
            let swap = usize::try_from(next() % (index as u64 + 1)).expect("small index");
            pool.swap(index, swap);
        }
        let commit_at = usize::try_from(next() % 9).expect("small index");
        let mut order = Vec::with_capacity(9);
        order.extend_from_slice(&pool[..commit_at]);
        order.push(0);
        order.extend_from_slice(&pool[commit_at..]);
        check_seeded_switch_order(run, &order, cx);
    }
}

struct SeededSwitchFixture {
    product: InstallProviderInstrument,
    series: aeris_market_data::BarSeriesKey,
    route: FixtureSeries,
    events: FixtureMarketEvents,
    sequence: u64,
}

impl SeededSwitchFixture {
    fn tail_update(&self, generation: u64) -> PaneProjectionEvent {
        PaneProjectionEvent::RuntimeProjection(aeris_desktop::market_worker::RuntimeProjection {
            event: self.events.update(
                &self.route,
                generation,
                2,
                aeris_market_runtime::SeriesTailOperation::Append,
                FixtureBar::Forming(aeris_market_data::MarketBar {
                    source_sequence: 2,
                    exchange_timestamp_seconds: 600,
                    exchange_timestamp_unix_nanos: 600_000_000_000,
                    ..fixture_bar()
                }),
            ),
            received_unix_nanos: Some(601_000_000_000),
            recovery_request_id: None,
            selection_generation: None,
        })
    }

    fn message(&self, event: u8, harness: &PaneHarness) -> PaneProjectionEvent {
        match event {
            0 => PaneProjectionEvent::LocalCommandOutcome(LocalCommandOutcome::EngineSelection {
                sequence: self.sequence,
                succeeded: true,
            }),
            1 | 2 => {
                let generation = if event == 1 { 1 } else { self.sequence };
                runtime_bar_snapshot_message(
                    &self.product,
                    &self.series,
                    fixture_bar(),
                    &self.events,
                    generation,
                    14,
                )
            }
            3 | 4 => {
                let (generation, detail) = if event == 3 {
                    (1, "retired")
                } else {
                    (self.sequence, "committed")
                };
                harness.fixture_readiness(
                    generation,
                    aeris_market_runtime::SeriesLoadState::Live,
                    detail,
                )
            }
            5 | 6 => self.tail_update(if event == 5 { 1 } else { self.sequence }),
            7 | 8 => {
                let update = if event == 7 {
                    // A higher revision and ordinal from the retired selection.
                    aeris_desktop::test_support::fixture_trade_tape(&self.product, 1, 50, 4)
                } else {
                    aeris_desktop::test_support::fixture_trade_tape(
                        &self.product,
                        self.sequence,
                        1,
                        6,
                    )
                };
                PaneProjectionEvent::RuntimeProjection(
                    aeris_desktop::market_worker::RuntimeProjection::event(
                        self.events.trade_tape(update),
                    ),
                )
            }
            _ => panic!("unknown seeded event"),
        }
    }
}

/// The tape ordinal `chart` drew for `instrument_id` at `minutes`-minute bars.
fn applied_tape_ordinal(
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

/// A pane with order flow on and a three-print tape drawn on its original chart.
fn open_with_seeded_tape(
    cx: &mut TestAppContext,
) -> (
    PaneHarness,
    &mut VisualTestContext,
    Entity<AerisChartView>,
    String,
) {
    let mut product = local_state::fixture_workspace().watchlist_entries[0]
        .instrument
        .clone()
        .expect("fixture product");
    product.price_increment = Some(1);
    let (mut harness, cx) = PaneHarness::open_with_product(
        WorkspaceSurfaceRestore::default(),
        false,
        product,
        ChartInterval::Minute1,
        cx,
    );
    harness.publish_snapshot(12, cx);
    harness.pane.update(cx, |pane, cx| {
        pane.set_chart_type(ChartType::Footprint, cx);
    });
    let seed_product = cx.read(|cx| harness.pane.read(cx).product.clone().expect("product"));
    harness
        .publications
        .send(PaneProjectionEvent::RuntimeProjection(
            aeris_desktop::market_worker::RuntimeProjection::event(
                FixtureMarketEvents::default().trade_tape(
                    aeris_desktop::test_support::fixture_trade_tape(&seed_product, 1, 1, 3),
                ),
            ),
        ))
        .expect("seed tape");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
    });
    let original = cx.read(|cx| harness.pane.read(cx).chart.clone().expect("original chart"));
    let instrument_id = seed_product.instrument_id;
    assert_eq!(
        applied_tape_ordinal(&original, &instrument_id, 1, cx),
        Some(3),
        "the seeded tape is drawn on the original chart"
    );
    (harness, cx, original, instrument_id)
}

fn check_seeded_switch_order(run: u64, order: &[u8], cx: &mut TestAppContext) {
    let (harness, cx, original, instrument_id) = open_with_seeded_tape(cx);
    let sequence = harness
        .begin_interval_switch(ChartInterval::Minute5, cx)
        .expect("interval selection");
    let product = cx.read(|cx| harness.pane.read(cx).product.clone().expect("product"));
    let series = engine_market_worker::series_key(&product, ChartInterval::Minute5)
        .expect("replacement series");
    let fixture = SeededSwitchFixture {
        route: FixtureSeries {
            series: series.clone(),
            provider_generation: product.session_generation,
            price_scale: u8::try_from(product.price_scale).expect("price scale"),
            quantity_scale: u8::try_from(product.quantity_scale).expect("quantity scale"),
        },
        product,
        series,
        events: FixtureMarketEvents::default(),
        sequence,
    };
    let mut committed = false;
    let mut installed = false;
    // Tape the original selection still accepts, and the committed selection's tape.
    let mut original_ordinal = 3;
    let mut committed_tape = false;
    for &event in order {
        let message = fixture.message(event, &harness);
        harness.publications.send(message).expect("fixture message");
        match event {
            0 => committed = true,
            2 if committed => installed = true,
            7 if !committed => original_ordinal = 4,
            8 if committed => committed_tape = true,
            _ => {}
        }
        harness.pane.update(cx, |pane, cx| {
            assert_eq!(pane.poll_market_worker(cx), 1, "run {run} event {event}");
            assert_eq!(
                pane.chart.as_ref().map(Entity::entity_id) != Some(original.entity_id()),
                installed,
                "run {run} event {event}: only the committed generation's snapshot replaces the chart"
            );
            assert_eq!(
                pane.chart_pane_controller.chart_needs_replacement(),
                committed && !installed,
                "run {run} event {event}: retired events never settle the replacement"
            );
        });
        assert_eq!(
            applied_tape_ordinal(&original, &instrument_id, 1, cx),
            Some(original_ordinal),
            "run {run} event {event}: the original chart draws only its own selection's tape"
        );
        if installed {
            let replacement = cx.read(|cx| harness.pane.read(cx).chart.clone().expect("chart"));
            let expected = if committed_tape { 6 } else { original_ordinal };
            assert_eq!(
                applied_tape_ordinal(&replacement, &instrument_id, 5, cx),
                Some(expected),
                "run {run} event {event}: the replacement draws the retained tape, never a retired revision"
            );
        }
    }
}

fn issue_interval_storm(harness: &PaneHarness, cx: &mut VisualTestContext) -> Vec<u64> {
    let requests = harness.commands.as_ref().expect("command receiver");
    // Start on a different interval so the first 1m action is a real request.
    harness.pane.update(cx, |pane, cx| {
        assert!(pane.select_interval(ChartInterval::Hour4, cx));
    });
    let initial = requests
        .try_iter()
        .find_map(|command| match command {
            MarketWorkerCommand::EngineSelect(request) => Some(request.sequence),
            _ => None,
        })
        .expect("initial interval request");
    harness.commit_selection(initial);
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
    });

    let mut sequences = Vec::new();
    for interval in [
        ChartInterval::Minute1,
        ChartInterval::Hour1,
        ChartInterval::Day1,
        ChartInterval::Day3,
        ChartInterval::Minute5,
        ChartInterval::Day3,
    ] {
        harness.pane.update(cx, |pane, cx| {
            assert!(pane.select_interval(interval, cx), "{interval:?}");
        });
        let sequence = requests
            .try_iter()
            .find_map(|command| match command {
                MarketWorkerCommand::EngineSelect(request) => {
                    assert_eq!(request.interval, interval);
                    Some(request.sequence)
                }
                _ => None,
            })
            .expect("one request per distinct pending interval");
        sequences.push(sequence);
        cx.read(|cx| {
            let pane = harness.pane.read(cx);
            assert_eq!(
                pane.chart_pane_controller.pending_selection(),
                Some(sequence)
            );
            assert_eq!(
                pane.chart_pane_controller.pending_interval(),
                Some(interval)
            );
            assert_eq!(pane.interval, ChartInterval::Hour4);
        });
    }
    sequences
}

#[gpui::test]
fn pane_harness_rapid_interval_storm_keeps_final_day3_binding(cx: &mut TestAppContext) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (mut harness, cx) = PaneHarness::open(cx);
    harness.publish_snapshot(12, cx);
    let sequences = issue_interval_storm(&harness, cx);
    let product = cx.read(|cx| harness.pane.read(cx).product.clone().expect("product"));
    let events = FixtureMarketEvents::default();
    let publication = |generation| {
        let interval = if generation == *sequences.last().expect("final request") {
            ChartInterval::Day3
        } else {
            ChartInterval::Hour4
        };
        let series = engine_market_worker::series_key(&product, interval).expect("fixture series");
        runtime_bar_snapshot_message(&product, &series, fixture_bar(), &events, generation, 14)
    };
    let final_generation = *sequences.last().expect("final request");
    deliver_retired_interval_outcomes(&mut harness, cx, &sequences, publication);
    harness
        .publications
        .send(publication(final_generation))
        .expect("early final publication");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
        assert_eq!(pane.interval, ChartInterval::Hour4);
    });
    harness.commit_selection(final_generation);
    harness
        .publications
        .send(publication(final_generation))
        .expect("final publication");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 2);
        assert_eq!(pane.chart_pane_controller.pending_selection(), None);
        assert_eq!(pane.interval, ChartInterval::Day3);
        assert_eq!(pane.interval.label(), "3D");
        assert!(!pane.chart_pane_controller.chart_needs_replacement());
    });
}

fn deliver_retired_interval_outcomes(
    harness: &mut PaneHarness,
    cx: &mut VisualTestContext,
    sequences: &[u64],
    publication: impl Fn(u64) -> PaneProjectionEvent,
) {
    let final_generation = *sequences.last().expect("final request");
    for &generation in sequences[..sequences.len() - 1].iter().rev() {
        harness
            .publications
            .send(PaneProjectionEvent::LocalCommandOutcome(
                LocalCommandOutcome::EngineSelection {
                    sequence: generation,
                    succeeded: true,
                },
            ))
            .expect("retired reply");
        harness
            .publications
            .send(publication(generation))
            .expect("retired publication");
        harness.pane.update(cx, |pane, cx| {
            assert_eq!(pane.poll_market_worker(cx), 2);
            assert_eq!(pane.interval, ChartInterval::Hour4);
            assert_eq!(
                pane.chart_pane_controller.pending_selection(),
                Some(final_generation)
            );
        });
    }
}

fn fixture_bar() -> aeris_market_data::MarketBar {
    aeris_market_data::MarketBar {
        source_sequence: 1,
        exchange_timestamp_seconds: 300,
        exchange_timestamp_unix_nanos: 300_000_000_000,
        open: 100,
        high: 110,
        low: 90,
        close: 105,
        volume: 7,
    }
}

fn runtime_bar_snapshot_message(
    product: &InstallProviderInstrument,
    series: &aeris_market_data::BarSeriesKey,
    bar: aeris_market_data::MarketBar,
    events: &FixtureMarketEvents,
    generation: u64,
    publication_generation: u64,
) -> PaneProjectionEvent {
    PaneProjectionEvent::RuntimeProjection(aeris_desktop::market_worker::RuntimeProjection {
        event: events.snapshot(
            &FixtureSeries {
                series: series.clone(),
                provider_generation: product.session_generation,
                price_scale: u8::try_from(product.price_scale).expect("price scale"),
                quantity_scale: u8::try_from(product.quantity_scale).expect("quantity scale"),
            },
            generation,
            publication_generation,
            [bar].as_slice(),
        ),
        received_unix_nanos: Some(301_000_000_000),
        recovery_request_id: None,
        selection_generation: None,
    })
}

fn publish_runtime_bar_tail(
    harness: &mut PaneHarness,
    cx: &mut VisualTestContext,
    series: aeris_market_data::BarSeriesKey,
    provider_generation: aeris_market_runtime::MarketProviderGeneration,
    events: &FixtureMarketEvents,
    sequence: u64,
) {
    let product = cx.read(|cx| harness.pane.read(cx).product.clone().expect("product"));
    harness
        .publications
        .send(PaneProjectionEvent::RuntimeProjection(
            aeris_desktop::market_worker::RuntimeProjection {
                event: events.update(
                    &FixtureSeries {
                        series,
                        provider_generation: provider_generation.0.get(),
                        price_scale: u8::try_from(product.price_scale).expect("price scale"),
                        quantity_scale: u8::try_from(product.quantity_scale)
                            .expect("quantity scale"),
                    },
                    sequence,
                    2,
                    aeris_market_runtime::SeriesTailOperation::Append,
                    FixtureBar::Forming(aeris_market_data::MarketBar {
                        source_sequence: 2,
                        exchange_timestamp_seconds: 600,
                        exchange_timestamp_unix_nanos: 600_000_000_000,
                        ..fixture_bar()
                    }),
                ),
                received_unix_nanos: Some(601_000_000_000),
                recovery_request_id: None,
                selection_generation: None,
            },
        ))
        .expect("tail update");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
        assert_eq!(pane.interval, ChartInterval::Minute5);
        assert!(!pane.chart_pane_controller.chart_needs_replacement());
    });
}

#[gpui::test]
fn pane_harness_fenced_runtime_bars_project_only_after_selection_commit(cx: &mut TestAppContext) {
    use aeris_market_runtime::MarketProviderGeneration;
    use std::num::NonZeroU64;
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());

    let (mut harness, cx) = PaneHarness::open(cx);
    harness.publish_snapshot(12, cx);
    let product = cx.read(|cx| harness.pane.read(cx).product.clone().expect("product"));
    let series = engine_market_worker::series_key(&product, ChartInterval::Minute5)
        .expect("replacement series");
    let bar = fixture_bar();
    let provider_generation =
        MarketProviderGeneration(NonZeroU64::new(product.session_generation).expect("provider"));
    let events = FixtureMarketEvents::default();
    let snapshot = |generation, publication_generation| {
        runtime_bar_snapshot_message(
            &product,
            &series,
            bar,
            &events,
            generation,
            publication_generation,
        )
    };
    let sequence = harness
        .begin_interval_switch(ChartInterval::Minute5, cx)
        .expect("selection");
    harness
        .publications
        .send(snapshot(sequence, 1))
        .expect("early snapshot");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
        assert_eq!(pane.interval, ChartInterval::Minute1);
        assert!(!pane.chart_pane_controller.chart_needs_replacement());
    });
    harness.commit_selection(sequence);
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
        assert!(pane.chart_pane_controller.chart_needs_replacement());
    });
    harness
        .publications
        .send(snapshot(1, 99))
        .expect("retired higher revision");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
        assert!(pane.chart_pane_controller.chart_needs_replacement());
    });
    harness
        .publications
        .send(snapshot(sequence, 1))
        .expect("covering snapshot");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
        assert!(!pane.chart_pane_controller.chart_needs_replacement());
        assert_eq!(pane.interval, ChartInterval::Minute5);
    });
    publish_runtime_bar_tail(
        &mut harness,
        cx,
        series,
        provider_generation,
        &events,
        sequence,
    );
}

#[gpui::test]
fn pane_harness_fenced_runtime_readiness_projects_only_committed_selection(
    cx: &mut TestAppContext,
) {
    use aeris_market_runtime::SeriesLoadState;
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (mut harness, cx) = PaneHarness::open(cx);
    harness.publish_snapshot(12, cx);
    let sequence = harness
        .begin_interval_switch(ChartInterval::Minute5, cx)
        .expect("selection");
    harness
        .publications
        .send(harness.fixture_readiness(sequence, SeriesLoadState::Live, "early live"))
        .expect("early runtime state");
    let before = cx.read(|cx| harness.pane.read(cx).chart_state);
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
        assert_eq!(pane.chart_state, before);
    });
    harness.commit_selection(sequence);
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
    });
    harness
        .publications
        .send(harness.fixture_readiness(1, SeriesLoadState::Live, "retired live"))
        .expect("retired runtime state");
    harness.pane.update(cx, |pane, cx| {
        let before = pane.chart_state;
        assert_eq!(pane.poll_market_worker(cx), 1);
        assert_eq!(pane.chart_state, before);
    });
    harness
        .publications
        .send(harness.fixture_readiness(sequence, SeriesLoadState::Empty, "waiting for trades"))
        .expect("current runtime state");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
        assert_eq!(pane.chart_state, ChartState::AwaitingData);
    });
    harness
        .publications
        .send(harness.fixture_readiness(sequence, SeriesLoadState::Live, "live handoff"))
        .expect("live runtime state");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
        assert_eq!(pane.chart_state, ChartState::Ready);
    });
    harness
        .publications
        .send(harness.fixture_readiness(
            sequence,
            SeriesLoadState::Partial,
            "background history repair",
        ))
        .expect("live backfill state");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
        assert_eq!(
            pane.chart_state,
            ChartState::Ready,
            "a backfill after live handoff must not return the pane to loading"
        );
    });
}

#[gpui::test]
fn pane_harness_fenced_runtime_failure_restores_previous_binding(cx: &mut TestAppContext) {
    use aeris_market_runtime::SeriesLoadState;
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (mut harness, cx) = PaneHarness::open(cx);
    harness.publish_snapshot(12, cx);
    let events = FixtureMarketEvents::default();
    let failed = |generation| {
        PaneProjectionEvent::RuntimeProjection(
            aeris_desktop::market_worker::RuntimeProjection::event(events.readiness(
                generation,
                SeriesLoadState::Failed,
                "market unavailable",
            )),
        )
    };
    let sequence = harness
        .begin_interval_switch(ChartInterval::Minute5, cx)
        .expect("selection");
    harness.publications.send(failed(sequence)).expect("early");
    harness.pane.update(cx, |pane, cx| {
        let previous = pane.chart_state;
        assert_eq!(pane.poll_market_worker(cx), 1);
        assert_eq!(pane.chart_state, previous);
    });
    harness
        .publications
        .send(PaneProjectionEvent::LocalCommandOutcome(
            LocalCommandOutcome::EngineSelection {
                sequence,
                succeeded: true,
            },
        ))
        .expect("commit");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
    });
    harness.publications.send(failed(1)).expect("retired");
    harness.pane.update(cx, |pane, cx| {
        let previous = pane.chart_state;
        assert_eq!(pane.poll_market_worker(cx), 1);
        assert_eq!(pane.chart_state, previous);
    });
    harness
        .publications
        .send(failed(sequence))
        .expect("current");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
        // The replacement failed before its covering snapshot: the pane
        // restores the previous chart rather than failing that displayed chart.
        assert_eq!(pane.chart_state, ChartState::Ready);
        assert!(!pane.chart_pane_controller.accept_series_state(sequence));
    });
}

#[gpui::test]
fn pane_harness_runtime_demand_error_projects_only_current_series(cx: &mut TestAppContext) {
    use aeris_market_runtime::MarketDemandErrorScope;
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());

    let (mut harness, cx) = PaneHarness::open(cx);
    harness.publish_snapshot(12, cx);
    let events = FixtureMarketEvents::default();
    let error = |generation, scope| {
        PaneProjectionEvent::RuntimeProjection(
            aeris_desktop::market_worker::RuntimeProjection::event(events.demand_error(
                generation,
                scope,
                "coverage unavailable",
            )),
        )
    };
    harness
        .publications
        .send(error(2, MarketDemandErrorScope::Series))
        .expect("future failure");
    harness
        .publications
        .send(error(1, MarketDemandErrorScope::OlderHistory))
        .expect("older history failure");
    harness.pane.update(cx, |pane, cx| {
        let previous = pane.chart_state;
        assert_eq!(pane.poll_market_worker(cx), 2);
        assert_eq!(pane.chart_state, previous);
    });
    harness
        .publications
        .send(error(1, MarketDemandErrorScope::Series))
        .expect("current failure");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
        assert_eq!(pane.chart_state, ChartState::Recovering);
    });
}

#[gpui::test]
fn pane_harness_series_state_rejects_early_and_retired_selection(cx: &mut TestAppContext) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (mut harness, cx) = PaneHarness::open(cx);
    harness.publish_snapshot(12, cx);
    let sequence = harness
        .begin_interval_switch(ChartInterval::Minute5, cx)
        .expect("selection");
    let state = |generation, load_state| {
        harness.fixture_readiness(generation, load_state, "fixture series state")
    };
    let pending_state = cx.read(|cx| harness.pane.read(cx).chart_state);
    harness
        .publications
        .send(state(sequence, aeris_market_runtime::SeriesLoadState::Live))
        .expect("early state");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
        assert_eq!(pane.chart_state, pending_state);
        assert_eq!(pane.interval, ChartInterval::Minute1);
    });
    harness
        .publications
        .send(PaneProjectionEvent::LocalCommandOutcome(
            LocalCommandOutcome::EngineSelection {
                sequence,
                succeeded: true,
            },
        ))
        .expect("marker");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
    });
    let committed_state = cx.read(|cx| harness.pane.read(cx).chart_state);
    harness
        .publications
        .send(state(1, aeris_market_runtime::SeriesLoadState::Failed))
        .expect("retired state");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
        assert_eq!(pane.chart_state, committed_state);
    });
    harness
        .publications
        .send(harness.fixture_recovering(sequence, "fixture series recovering"))
        .expect("current state");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
        assert_eq!(pane.chart_state, ChartState::Recovering);
    });
}

#[gpui::test]
fn pane_harness_history_unavailable_holds_until_the_runtime_clears_it(cx: &mut TestAppContext) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (mut harness, cx) = PaneHarness::open(cx);
    harness.publish_snapshot(12, cx);
    harness.pane.update(cx, |pane, _| {
        assert_eq!(pane.chart_state, ChartState::Ready);
    });
    harness
        .publications
        .send(PaneProjectionEvent::RuntimeProjection(
            aeris_desktop::market_worker::RuntimeProjection::event(
                harness.market_events.readiness_with_presentation(
                    1,
                    aeris_market_runtime::SeriesLoadState::Live,
                    "History unavailable; showing live bars",
                    aeris_market_runtime::SeriesPresentationStatus::HistoryUnavailable,
                ),
            ),
        ))
        .expect("live-only status");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
        assert_eq!(pane.chart_state, ChartState::HistoryUnavailable);
    });
    let product = cx.read(|cx| harness.pane.read(cx).product.clone().expect("product"));
    let bars_only = harness.fixture_snapshot(&product, ChartInterval::Minute1, 1, 13);
    harness
        .publications
        .send(bars_only)
        .expect("bar publication enters mailbox");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
        assert_eq!(
            pane.chart_state,
            ChartState::HistoryUnavailable,
            "a bar publication alone must not clear the unavailable phase"
        );
    });
    harness
        .publications
        .send(harness.fixture_readiness(
            1,
            aeris_market_runtime::SeriesLoadState::Live,
            "Market history/live handoff is current",
        ))
        .expect("recovered live status");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
        assert_eq!(pane.chart_state, ChartState::Ready);
    });
}

#[gpui::test]
fn pane_harness_old_recovery_failure_during_pending_switch_keeps_request(cx: &mut TestAppContext) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (mut harness, cx) = PaneHarness::open(cx);
    harness.publish_snapshot(12, cx);
    harness
        .publications
        .send(harness.fixture_recovering(1, "fixture stream invalid"))
        .expect("stream invalidation");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
    });
    let request_id = harness
        .commands
        .as_ref()
        .expect("commands")
        .try_iter()
        .find_map(|command| match command {
            MarketWorkerCommand::Recovery { command, .. } => Some(command.request_id),
            _ => None,
        })
        .expect("recovery request");
    let sequence = harness
        .begin_interval_switch(ChartInterval::Minute5, cx)
        .expect("replacement selection");
    harness
        .publications
        .send(PaneProjectionEvent::LocalCommandOutcome(
            aeris_desktop::market_worker::LocalCommandOutcome::Recovery {
                generation: 1,
                request_id,
                failure: aeris_desktop::market_worker::MarketRecoveryFailure::Failed(
                    "private old recovery failure".into(),
                ),
            },
        ))
        .expect("old recovery");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
        assert_eq!(
            pane.chart_pane_controller.pending_selection(),
            Some(sequence)
        );
        assert_eq!(pane.chart_failure, None);
    });
    harness
        .publications
        .send(PaneProjectionEvent::LocalCommandOutcome(
            LocalCommandOutcome::EngineSelection {
                sequence,
                succeeded: true,
            },
        ))
        .expect("replacement marker");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
        assert_eq!(pane.interval, ChartInterval::Minute5);
        assert_eq!(pane.chart_failure, None);
    });
    cx.read(|cx| assert_eq!(harness.window.read(cx).toaster.notices(), []));
}

#[gpui::test]
fn pane_harness_old_series_error_during_pending_switch_does_not_cancel_selection(
    cx: &mut TestAppContext,
) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (mut harness, cx) = PaneHarness::open(cx);
    harness.publish_snapshot(12, cx);
    let sequence = harness
        .begin_interval_switch(ChartInterval::Minute5, cx)
        .expect("selection");
    harness
        .publications
        .send(harness.fixture_readiness(
            1,
            aeris_market_runtime::SeriesLoadState::Failed,
            "retired private series failure",
        ))
        .expect("old series error");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
        assert_eq!(
            pane.chart_pane_controller.pending_selection(),
            Some(sequence)
        );
        assert_eq!(pane.chart_state, ChartState::Loading);
    });
    for state in [
        aeris_market_runtime::SeriesLoadState::Live,
        aeris_market_runtime::SeriesLoadState::Empty,
    ] {
        harness
            .publications
            .send(harness.fixture_readiness(1, state, "retired series settled"))
            .expect("old series lifecycle");
        harness.pane.update(cx, |pane, cx| {
            assert_eq!(pane.poll_market_worker(cx), 1);
            assert_eq!(
                pane.chart_pane_controller.pending_selection(),
                Some(sequence)
            );
            assert_eq!(pane.chart_state, ChartState::Loading);
        });
    }
    harness
        .publications
        .send(PaneProjectionEvent::LocalCommandOutcome(
            LocalCommandOutcome::EngineSelection {
                sequence,
                succeeded: true,
            },
        ))
        .expect("marker");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
        assert_eq!(pane.interval, ChartInterval::Minute5);
        assert_eq!(pane.chart_failure, None);
    });
}

#[gpui::test]
fn pane_harness_catalog_request_fences_old_series_before_catalog_reply(cx: &mut TestAppContext) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (mut harness, cx) = PaneHarness::open(cx);
    harness.publish_snapshot(12, cx);
    select_catalog_eth(&harness, cx);
    let request = harness
        .commands
        .as_ref()
        .expect("commands")
        .try_iter()
        .find_map(|command| match command {
            MarketWorkerCommand::SelectCatalog(request) => Some(request),
            _ => None,
        })
        .expect("catalog request");
    harness.pane.update(cx, |pane, _| {
        assert_eq!(
            pane.chart_pane_controller.pending_selection(),
            Some(request.sequence),
            "the request must fence lifecycle before its catalog reply"
        );
    });
    harness
        .publications
        .send(harness.fixture_readiness(
            1,
            aeris_market_runtime::SeriesLoadState::Failed,
            "retired private error",
        ))
        .expect("old series error");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
        assert_eq!(pane.chart_state, ChartState::Ready);
        assert_eq!(
            pane.chart_pane_controller.pending_selection(),
            Some(request.sequence)
        );
    });
    let failure = LocalCommandOutcome::CatalogSwitch {
        sequence: request.sequence,
        browser_generation: request.browser_generation,
        result: Err(aeris_market_runtime::SelectionError::InstrumentUnavailable),
    };
    harness
        .publications
        .send(PaneProjectionEvent::LocalCommandOutcome(failure))
        .expect("catalog failure");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
        assert_eq!(pane.chart_pane_controller.pending_selection(), None);
        assert!(pane.chart_pane_controller.accept_series_state(1));
        assert_eq!(pane.chart_state, ChartState::Ready);
    });
}

fn select_catalog_eth(harness: &PaneHarness, cx: &mut VisualTestContext) {
    let provider = harness.pane.update(cx, |pane, _| {
        let search = chart_provider_search(pane, "ETH");
        assert!(pane.symbol_entry.browser_mut().apply_results(
            search.provider,
            search.request_id,
            vec![ProviderInstrumentSummary {
                symbol: "ETH".into(),
                display_symbol: "ETH".into(),
                exchange: "TEST".into(),
                ..ProviderInstrumentSummary::default()
            }]
        ));
        search.provider
    });
    harness.pane.update(cx, |pane, cx| {
        assert!(pane.select_instrument(
            InstrumentMenuSelection::SearchResult { provider, index: 0 },
            SymbolSelectionTarget::Chart,
            cx,
        ));
    });
}

fn activate_sma(
    pane: &mut WorkspaceSurface,
    study_id: StudyInstanceId,
    original: &WorkspaceChartStudyState,
) -> aeris_market_data::BarSeriesKey {
    let product = pane.product.as_ref().expect("selected instrument");
    let series =
        engine_market_worker::series_key(product, ChartInterval::Minute1).expect("selected series");
    pane.studies.activate(RuntimeStudyState {
        study_id,
        persisted: original.clone(),
        resolved_chart_series: Some(series.clone()),
    });
    series
}

#[gpui::test]
fn pane_harness_study_reinitialization_outcome_preserves_failure_and_success(
    cx: &mut TestAppContext,
) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (mut harness, cx) = PaneHarness::open(cx);
    harness.publish_snapshot(12, cx);
    let study_id = StudyInstanceId::try_from_u64(3).expect("study identity");
    let original = workspace_surface::default_runtime_study(3, ChartIndicator::Sma, true)
        .expect("study fixture");
    let mut replacement = original.clone();
    replacement.settings = vec![WorkspaceStudySettingState {
        identifier: "length".to_string(),
        value: Some(workspace_study_setting_state::Value::Integer(42)),
    }];
    harness.pane.update(cx, |pane, _| {
        let series = activate_sma(pane, study_id, &original);
        pane.studies.begin_reinitialization(
            study_id,
            PendingStudyReinitialization {
                series,
                replacement_settings: Some(replacement.settings.clone()),
            },
        );
    });
    harness
        .publications
        .send(PaneProjectionEvent::LocalCommandOutcome(
            LocalCommandOutcome::StudyReinitialization {
                study_id,
                result: Err("private-provider-rejection".into()),
            },
        ))
        .expect("reinitialization failure");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
        assert_eq!(pane.studies.active()[0].persisted, original);
        assert!(!pane.studies.is_reinitializing(study_id));
        assert!(!pane.studies.suppresses_output(study_id));
    });
    harness.pane.update(cx, |pane, _| {
        let product = pane.product.as_ref().expect("selected instrument");
        let series = engine_market_worker::series_key(product, ChartInterval::Minute1)
            .expect("selected series");
        pane.studies.begin_reinitialization(
            study_id,
            PendingStudyReinitialization {
                series,
                replacement_settings: Some(replacement.settings.clone()),
            },
        );
    });
    harness
        .publications
        .send(PaneProjectionEvent::LocalCommandOutcome(
            LocalCommandOutcome::StudyReinitialization {
                study_id,
                result: Ok(()),
            },
        ))
        .expect("reinitialization success");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
        assert_eq!(pane.studies.active()[0].persisted, replacement);
        assert!(!pane.studies.is_reinitializing(study_id));
        assert!(pane.persistence.is_dirty());
    });
}

/// The SMA periods of the study reinitializations sent since the last call.
fn reinitialized_sma_periods(harness: &PaneHarness) -> Vec<i64> {
    harness
        .commands
        .as_ref()
        .expect("command receiver")
        .try_iter()
        .filter_map(|command| match command {
            MarketWorkerCommand::ReinitializeStudy(request) => match request
                .registration
                .settings
                .get(aeris_study_sdk::BUILTIN_SMA_PERIOD_SETTING)
            {
                Some(StudySettingValue::Integer(period)) => Some(*period),
                _ => None,
            },
            _ => None,
        })
        .collect()
}

fn persisted_sma_period(pane: &WorkspaceSurface) -> Option<i64> {
    pane.studies.active()[0]
        .persisted
        .settings
        .iter()
        .find(|setting| setting.identifier == aeris_study_sdk::BUILTIN_SMA_PERIOD_SETTING)
        .and_then(|setting| match setting.value {
            Some(workspace_study_setting_state::Value::Integer(period)) => Some(period),
            _ => None,
        })
}

fn complete_study_reinitialization(
    harness: &PaneHarness,
    study_id: StudyInstanceId,
    cx: &mut VisualTestContext,
) {
    harness
        .publications
        .send(PaneProjectionEvent::LocalCommandOutcome(
            LocalCommandOutcome::StudyReinitialization {
                study_id,
                result: Ok(()),
            },
        ))
        .expect("reinitialization success");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
    });
}

fn open_sma_fixture(
    harness: &PaneHarness,
    cx: &mut VisualTestContext,
) -> (StudyInstanceId, WorkspaceChartStudyState) {
    let study_id = StudyInstanceId::try_from_u64(3).expect("study identity");
    let original = workspace_surface::default_runtime_study(3, ChartIndicator::Sma, true)
        .expect("study fixture");
    harness.pane.update(cx, |pane, _| {
        activate_sma(pane, study_id, &original);
    });
    reinitialized_sma_periods(harness);
    (study_id, original)
}

#[gpui::test]
fn pane_harness_study_dialog_previews_edits_one_request_at_a_time_and_cancel_restores(
    cx: &mut TestAppContext,
) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (mut harness, cx) = PaneHarness::open(cx);
    harness.publish_snapshot(12, cx);
    let (study_id, original) = open_sma_fixture(&harness, cx);

    let period = cx.update(|window, cx| {
        harness.pane.update(cx, |pane, cx| {
            pane.open_study_settings_dialog(study_id, window, cx);
            pane.study_settings_dialog()
                .expect("study dialog")
                .inputs
                .get(aeris_study_sdk::BUILTIN_SMA_PERIOD_SETTING)
                .cloned()
                .expect("period input")
        })
    });
    let original_period = cx.read(|cx| {
        period
            .read(cx)
            .value()
            .parse::<i64>()
            .expect("the dialog shows the period it opened with")
    });
    cx.update(|_, cx| {
        harness.pane.update(cx, |pane, cx| {
            pane.set_study_settings_line_width(4, cx);
            assert_eq!(
                pane.studies.active()[0].persisted.line_width,
                4,
                "a style edit applies at once"
            );
        });
    });
    assert!(
        reinitialized_sma_periods(&harness).is_empty(),
        "a style edit never reinitializes the study"
    );

    cx.update(|window, cx| {
        period.update(cx, |input, cx| input.replace_all("30", window, cx));
    });
    assert_eq!(reinitialized_sma_periods(&harness), vec![30]);
    cx.update(|window, cx| {
        period.update(cx, |input, cx| input.replace_all("3", window, cx));
        period.update(cx, |input, cx| input.replace_all("40", window, cx));
    });
    assert!(
        reinitialized_sma_periods(&harness).is_empty(),
        "edits made while a reinitialization is in flight wait for it"
    );
    complete_study_reinitialization(&harness, study_id, cx);
    assert_eq!(
        reinitialized_sma_periods(&harness),
        vec![40],
        "only the newest waiting edit is sent"
    );
    cx.read(|cx| {
        let pane = harness.pane.read(cx);
        assert_eq!(persisted_sma_period(pane), Some(30));
        assert!(
            pane.study_settings_dialog().is_some(),
            "a preview keeps the dialog open"
        );
    });

    verify_study_cancel(&harness, study_id, &original, original_period, cx);
}

fn verify_study_cancel(
    harness: &PaneHarness,
    study_id: StudyInstanceId,
    original: &WorkspaceChartStudyState,
    original_period: i64,
    cx: &mut VisualTestContext,
) {
    cx.update(|_, cx| {
        harness
            .pane
            .update(cx, WorkspaceSurface::close_study_settings_dialog);
    });
    cx.read(|cx| {
        let pane = harness.pane.read(cx);
        assert!(pane.study_settings_dialog().is_none());
        assert_eq!(
            pane.studies.active()[0].persisted.line_width,
            original.line_width
        );
    });
    complete_study_reinitialization(harness, study_id, cx);
    assert_eq!(
        reinitialized_sma_periods(harness),
        vec![original_period],
        "Cancel restores the settings the dialog opened with"
    );
    complete_study_reinitialization(harness, study_id, cx);
    cx.read(|cx| {
        let pane = harness.pane.read(cx);
        assert_eq!(pane.studies.active()[0].persisted, *original);
        assert!(!pane.studies.has_reinitializations());
    });
}

#[gpui::test]
fn pane_harness_local_study_removal_failure_renders_one_notice(cx: &mut TestAppContext) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (harness, cx) = PaneHarness::open(cx);
    let study_id = StudyInstanceId::try_from_u64(3).expect("study identity");
    for _ in 0..2 {
        harness
            .publications
            .send(PaneProjectionEvent::LocalCommandOutcome(
                LocalCommandOutcome::StudyRemovalFailed { study_id },
            ))
            .expect("study removal failure enters mailbox");
        harness.pane.update(cx, |pane, cx| {
            assert_eq!(pane.poll_market_worker(cx), 1);
        });
    }
    cx.run_until_parked();
    cx.read(|cx| {
        let notices = harness.window.read(cx).toaster.notices();
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].title, "Study unavailable");
    });
}

#[gpui::test]
fn pane_harness_retired_study_removal_cannot_delete_current_study(cx: &mut TestAppContext) {
    use aeris_market_runtime::{MarketConsumerId, MarketGenerationId, MarketStudyRemoved};
    use std::num::NonZeroU64;
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());

    let (mut harness, cx) = PaneHarness::open(cx);
    harness.publish_snapshot(12, cx);
    let sequence = harness
        .begin_interval_switch(ChartInterval::Minute5, cx)
        .expect("selection");
    harness.commit_selection(sequence);
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
    });
    let study_id = StudyInstanceId::try_from_u64(3).expect("study identity");
    harness.pane.update(cx, |pane, _| {
        pane.studies.activate(RuntimeStudyState {
            study_id,
            persisted: workspace_surface::default_runtime_study(3, ChartIndicator::Sma, true)
                .expect("study fixture"),
            resolved_chart_series: None,
        });
    });
    let events = FixtureMarketEvents::default();
    let removed = |generation| {
        PaneProjectionEvent::RuntimeProjection(
            aeris_desktop::market_worker::RuntimeProjection::event(events.study_removed(
                MarketStudyRemoved {
                    consumer_id: MarketConsumerId(NonZeroU64::MIN),
                    generation: Some(MarketGenerationId(
                        NonZeroU64::new(generation).expect("generation"),
                    )),
                    study_ids: vec![study_id],
                },
            )),
        )
    };
    harness
        .publications
        .send(removed(1))
        .expect("retired removal");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
        assert_eq!(
            pane.studies.active().len(),
            1,
            "retired removal cannot mutate pane"
        );
    });
    harness
        .publications
        .send(removed(sequence))
        .expect("committed removal");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
        assert!(
            pane.studies.active().is_empty(),
            "current removal is applied"
        );
    });
}

#[gpui::test]
fn pane_harness_instrument_switch_covers_original_through_marker(cx: &mut TestAppContext) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (mut harness, cx) = PaneHarness::open(cx);
    harness.publish_snapshot(12, cx);
    let (original, mut replacement) = cx.read(|cx| {
        let pane = harness.pane.read(cx);
        (
            pane.chart.as_ref().expect("original chart").entity_id(),
            pane.product.clone().expect("original instrument"),
        )
    });
    replacement.instrument_id = "different-instrument".into();
    harness.pane.update(cx, |pane, cx| {
        assert!(pane.select_installed_instrument(&replacement, cx));
    });
    let sequence = harness
        .next_selection_sequence()
        .expect("instrument selection");
    cx.read(|cx| {
        let pane = harness.pane.read(cx);
        assert!(
            pane.showing_superseded_series(),
            "pending instrument switch"
        );
        assert_eq!(pane.chart.as_ref().map(Entity::entity_id), Some(original));
    });
    harness
        .publications
        .send(PaneProjectionEvent::LocalCommandOutcome(
            LocalCommandOutcome::EngineSelection {
                sequence,
                succeeded: true,
            },
        ))
        .expect("marker enters mailbox");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
    });
    cx.read(|cx| {
        let pane = harness.pane.read(cx);
        assert!(
            pane.showing_superseded_series(),
            "committed instrument switch"
        );
        assert_eq!(pane.chart.as_ref().map(Entity::entity_id), Some(original));
        assert_eq!(pane.product.as_ref(), Some(&replacement));
    });
}

#[gpui::test]
fn pane_harness_opens_the_shown_instrument_on_a_requested_timeframe(cx: &mut TestAppContext) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (mut harness, cx) = PaneHarness::open(cx);
    harness.publish_snapshot(12, cx);
    let (shown, starting) = cx.read(|cx| {
        let pane = harness.pane.read(cx);
        (
            pane.product.clone().expect("shown instrument"),
            pane.interval,
        )
    });
    assert_ne!(starting, ChartInterval::Hour4);
    harness.pane.update(cx, |pane, cx| {
        assert!(pane.select_installed_instrument_on(&shown, starting, cx));
        assert_eq!(
            pane.chart_pane_controller.pending_interval(),
            None,
            "the shown instrument on its own timeframe selects nothing"
        );
        assert!(pane.select_installed_instrument_on(&shown, ChartInterval::Hour4, cx));
        assert_eq!(
            pane.chart_pane_controller.pending_interval(),
            Some(ChartInterval::Hour4)
        );
        assert_eq!(
            pane.chart_pane_controller.pending_product(),
            None,
            "the shown instrument only changes timeframe"
        );
    });
}

#[gpui::test]
fn pane_harness_opens_another_instrument_on_a_requested_timeframe(cx: &mut TestAppContext) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (mut harness, cx) = PaneHarness::open(cx);
    harness.publish_snapshot(12, cx);
    let mut replacement = cx.read(|cx| {
        harness
            .pane
            .read(cx)
            .product
            .clone()
            .expect("shown instrument")
    });
    replacement.instrument_id = "hyperliquid:perp:ETH".into();
    replacement.provider_symbol = "ETH".into();
    replacement.display_symbol = "ETH-USDC".into();
    harness.pane.update(cx, |pane, cx| {
        assert!(pane.select_installed_instrument_on(&replacement, ChartInterval::Day1, cx));
        assert_eq!(
            pane.chart_pane_controller.pending_interval(),
            Some(ChartInterval::Day1)
        );
        assert_eq!(
            pane.chart_pane_controller.pending_product(),
            Some(&replacement)
        );
    });
}

fn replacement_descriptor(
    harness: &PaneHarness,
    replacement: &InstallProviderInstrument,
    sequence: u64,
    cx: &mut VisualTestContext,
) -> PaneProjectionEvent {
    let mut descriptor = cx.read(|cx| {
        harness
            .pane
            .read(cx)
            .descriptor
            .clone()
            .expect("fixture descriptor")
    });
    descriptor.instrument = replacement.clone();
    descriptor.display_symbol = replacement.display_symbol.clone();
    PaneProjectionEvent::LocalCommandOutcome(LocalCommandOutcome::BoundDescriptor {
        generation: sequence,
        descriptor: Box::new(descriptor),
        provider_display_name: "Hyperliquid".into(),
    })
}

fn eth_replacement(harness: &PaneHarness, cx: &mut VisualTestContext) -> InstallProviderInstrument {
    let mut replacement = cx.read(|cx| {
        harness
            .pane
            .read(cx)
            .product
            .clone()
            .expect("original instrument")
    });
    replacement.instrument_id = "hyperliquid:perp:ETH".into();
    replacement.provider_symbol = "ETH".into();
    replacement.display_symbol = "ETH-USDC".into();
    replacement
}

fn check_switch_cover_through_ready(
    interval_only: bool,
    snapshot_first: bool,
    cx: &mut TestAppContext,
) {
    let (mut harness, cx) = PaneHarness::open(cx);
    harness.publish_snapshot(12, cx);
    let (replacement, replacement_interval) = if interval_only {
        (
            cx.read(|cx| {
                harness
                    .pane
                    .read(cx)
                    .product
                    .clone()
                    .expect("original instrument")
            }),
            ChartInterval::Minute5,
        )
    } else {
        (eth_replacement(&harness, cx), ChartInterval::Minute1)
    };
    harness.pane.update(cx, |pane, cx| {
        if interval_only {
            assert!(pane.select_interval(replacement_interval, cx));
        } else {
            assert!(pane.select_installed_instrument(&replacement, cx));
        }
    });
    let sequence = harness
        .next_selection_sequence()
        .expect("replacement selection");
    harness
        .publications
        .send(replacement_descriptor(&harness, &replacement, sequence, cx))
        .expect("replacement descriptor");
    harness.commit_selection(sequence);
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 2);
        assert!(pane.showing_superseded_series());
    });

    let covering = harness.fixture_snapshot(&replacement, replacement_interval, sequence, 13);
    let ready = harness.fixture_readiness(
        sequence,
        aeris_market_runtime::SeriesLoadState::Live,
        "replacement series ready",
    );
    let events = if snapshot_first {
        [covering, ready]
    } else {
        [ready, covering]
    };
    for (step, event) in events.into_iter().enumerate() {
        harness.publications.send(event).expect("replacement event");
        harness.pane.update(cx, |pane, cx| {
            assert_eq!(pane.poll_market_worker(cx), 1);
            assert_eq!(
                pane.showing_superseded_series(),
                step == 0,
                "cover requires both readiness and covering bars; interval_only={interval_only}, snapshot_first={snapshot_first}, step={step}"
            );
            if step == 1 {
                assert_eq!(pane.chart_state, ChartState::Ready);
            }
        });
    }
}

#[gpui::test]
fn pane_harness_instrument_cover_waits_for_snapshot_after_ready(cx: &mut TestAppContext) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    check_switch_cover_through_ready(false, false, cx);
}

#[gpui::test]
fn pane_harness_instrument_cover_waits_for_ready_after_snapshot(cx: &mut TestAppContext) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    check_switch_cover_through_ready(false, true, cx);
}

#[gpui::test]
fn pane_harness_interval_cover_waits_for_snapshot_after_ready(cx: &mut TestAppContext) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    check_switch_cover_through_ready(true, false, cx);
}

#[gpui::test]
fn pane_harness_interval_cover_waits_for_ready_after_snapshot(cx: &mut TestAppContext) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    check_switch_cover_through_ready(true, true, cx);
}

/// A watchlist entry keeps the terms it was saved with, and a provider whose price increment
/// follows the price level has moved on since. The switch adopts the runtime's bound terms, so
/// the footprint is keyed by the increment the market trades at now.
#[gpui::test]
fn pane_harness_watchlist_switch_adopts_the_runtime_bound_price_increment(cx: &mut TestAppContext) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (mut harness, cx, _original, _) = open_with_seeded_tape(cx);
    let mut saved = cx.read(|cx| harness.pane.read(cx).product.clone().expect("product"));
    saved.instrument_id = "hyperliquid:perp:ETH".into();
    saved.provider_symbol = "ETH".into();
    saved.display_symbol = "ETH-USDC".into();
    // The fixture tape trades at 100, which is off a grid of 3.
    saved.price_increment = Some(3);
    let mut current = saved.clone();
    current.price_increment = Some(1);
    harness.pane.update(cx, |pane, cx| {
        assert!(pane.select_installed_instrument(&saved, cx));
    });
    let sequence = harness
        .next_selection_sequence()
        .expect("watchlist selection");
    let descriptor = replacement_descriptor(&harness, &current, sequence, cx);
    let covering = harness.fixture_snapshot(&current, ChartInterval::Minute1, sequence, 13);
    let ready = harness.fixture_readiness(
        sequence,
        aeris_market_runtime::SeriesLoadState::Live,
        "watchlist series ready",
    );
    for event in [
        descriptor,
        PaneProjectionEvent::LocalCommandOutcome(LocalCommandOutcome::EngineSelection {
            sequence,
            succeeded: true,
        }),
        covering,
        ready,
        PaneProjectionEvent::RuntimeProjection(
            aeris_desktop::market_worker::RuntimeProjection::event(
                FixtureMarketEvents::default().trade_tape(
                    aeris_desktop::test_support::fixture_trade_tape(&current, sequence, 1, 3),
                ),
            ),
        ),
    ] {
        harness
            .publications
            .send(event)
            .expect("watchlist switch event");
    }
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 5);
        assert_eq!(pane.product.as_ref(), Some(&current));
    });
    cx.run_until_parked();
    let chart = cx.read(|cx| harness.pane.read(cx).chart.clone().expect("chart"));
    assert_eq!(
        applied_tape_ordinal(&chart, &current.instrument_id, 1, cx),
        Some(3),
        "the tape is drawn under the bound increment"
    );
    assert_eq!(order_flow_notices(&harness, cx), 0);
}

fn order_flow_notices(harness: &PaneHarness, cx: &VisualTestContext) -> usize {
    cx.read(|cx| {
        harness
            .window
            .read(cx)
            .toaster
            .notices()
            .iter()
            .filter(|notice| notice.key.kind == "order_flow")
            .count()
    })
}

fn publish_provisional_tape(
    harness: &PaneHarness,
    provisional: &InstallProviderInstrument,
    cx: &mut VisualTestContext,
) {
    harness
        .publications
        .send(PaneProjectionEvent::RuntimeProjection(
            aeris_desktop::market_worker::RuntimeProjection::event(
                FixtureMarketEvents::default().trade_tape(
                    aeris_desktop::test_support::fixture_trade_tape(provisional, 1, 1, 3),
                ),
            ),
        ))
        .expect("provisional tape");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
    });
    cx.run_until_parked();
}

fn assert_chart_presentation(
    pane: &WorkspaceSurface,
    expected: &ChartAppearanceSettings,
    cx: &App,
) {
    let chart = pane.chart.as_ref().expect("chart").read(cx);
    assert_eq!(chart.chart_type(), ChartType::HollowCandles);
    assert_eq!(&chart.appearance_settings(), expected);
    assert_eq!(
        chart
            .price_axis_menu_state(0, false)
            .expect("price axis")
            .mode,
        1
    );
}

#[gpui::test]
fn pane_harness_interval_switch_keeps_the_chosen_separate_pane_height(cx: &mut TestAppContext) {
    use aeris_chart_integration::{ChartPaneContent, ChartPaneHeight};
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());

    let (mut harness, cx) = PaneHarness::open(cx);
    harness.publish_snapshot(12, cx);
    let chosen = vec![ChartPaneHeight {
        content: ChartPaneContent::Volume,
        share: 0.08,
    }];
    let original = harness.pane.update(cx, |pane, cx| {
        assert!(pane.add_indicator(ChartIndicator::Volume, cx));
        let chart = pane.chart.as_ref().expect("original chart").clone();
        chart.update(cx, |chart, _| {
            chart.restore_pane_heights(&chosen);
        });
        assert!(pane.select_interval(ChartInterval::Minute5, cx));
        chart.entity_id()
    });
    let sequence = harness
        .next_selection_sequence()
        .expect("interval selection");
    harness
        .publications
        .send(PaneProjectionEvent::LocalCommandOutcome(
            LocalCommandOutcome::EngineSelection {
                sequence,
                succeeded: true,
            },
        ))
        .expect("selection commit");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
    });
    let product = cx.read(|cx| harness.pane.read(cx).product.clone().expect("product"));
    let snapshot = harness.fixture_snapshot(&product, ChartInterval::Minute5, sequence, 13);
    harness
        .publications
        .send(snapshot)
        .expect("covering snapshot");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
    });
    cx.read(|cx| {
        let pane = harness.pane.read(cx);
        let chart = pane.chart.as_ref().expect("replacement chart");
        assert_ne!(
            chart.entity_id(),
            original,
            "the interval switch rebuilt the chart"
        );
        assert_eq!(chart.read(cx).pane_heights(), chosen);
        let saved = pane.workspace_chart_state(cx).expect("saved presentation");
        assert_eq!(saved.pane_heights.len(), 1);
        assert_eq!(saved.pane_heights[0].content, "volume");
        assert_eq!(saved.pane_heights[0].share_basis_points, 800);
    });
}

#[gpui::test]
fn pane_harness_symbol_switch_retains_style_colors_and_scale_mode(cx: &mut TestAppContext) {
    use prost::Message as _;
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());

    let (mut harness, cx) = PaneHarness::open(cx);
    harness.publish_snapshot(12, cx);
    let replacement = eth_replacement(&harness, cx);
    let appearance = harness.pane.update(cx, |pane, cx| {
        pane.set_chart_type(ChartType::HollowCandles, cx);
        let chart = pane.chart.as_ref().expect("original chart").clone();
        let mut appearance = chart.read(cx).appearance_settings();
        appearance.grid_visible = !appearance.grid_visible;
        std::mem::swap(&mut appearance.up_color, &mut appearance.down_color);
        pane.set_chart_appearance(&appearance, cx);
        chart.update(cx, |chart, _| {
            assert!(chart.apply_price_axis_menu_action(0, false, PriceAxisMenuAction::SetMode(1),));
        });
        assert!(pane.select_installed_instrument(&replacement, cx));
        appearance
    });
    let sequence = harness
        .next_selection_sequence()
        .expect("instrument selection");
    harness.commit_selection(sequence);
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
    });
    let snapshot = harness.fixture_snapshot(&replacement, ChartInterval::Minute1, sequence, 13);
    harness
        .publications
        .send(snapshot)
        .expect("covering snapshot");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
    });
    cx.read(|cx| {
        assert_chart_presentation(harness.pane.read(cx), &appearance, cx);
    });
    let saved = cx.read(|cx| {
        harness
            .pane
            .read(cx)
            .workspace_chart_state(cx)
            .expect("saved presentation")
    });
    let decoded = WorkspaceChartState::decode(saved.encode_to_vec().as_slice())
        .expect("pane persistence decodes");
    assert_eq!(decoded, saved, "pane persistence preserves all fields");
    let (mut reopened, cx) = PaneHarness::open_with_restore(
        WorkspaceSurfaceRestore {
            chart: Some(decoded),
            ..WorkspaceSurfaceRestore::default()
        },
        cx,
    );
    reopened.publish_snapshot(12, cx);
    cx.read(|cx| {
        assert_chart_presentation(reopened.pane.read(cx), &appearance, cx);
    });
}

#[gpui::test]
fn pane_harness_retired_initial_descriptor_does_not_rewrite_selected_terms(
    cx: &mut TestAppContext,
) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (mut harness, cx) = PaneHarness::open(cx);
    harness.publish_snapshot(12, cx);
    let mut stale = cx.read(|cx| {
        harness
            .pane
            .read(cx)
            .product
            .clone()
            .expect("initial instrument")
    });
    let sequence = harness
        .begin_interval_switch(ChartInterval::Minute5, cx)
        .expect("interval selection");
    stale.price_increment = Some(999);
    for marker_first in [false, true] {
        if marker_first {
            harness
                .publications
                .send(PaneProjectionEvent::LocalCommandOutcome(
                    LocalCommandOutcome::EngineSelection {
                        sequence,
                        succeeded: true,
                    },
                ))
                .expect("marker enters mailbox");
        }
        harness
            .publications
            .send(PaneProjectionEvent::LocalCommandOutcome(
                aeris_desktop::market_worker::LocalCommandOutcome::SelectedInstrument {
                    generation: sequence.saturating_sub(1),
                    instrument: stale.clone(),
                },
            ))
            .expect("retired descriptor enters mailbox");
        harness.pane.update(cx, |pane, cx| {
            assert_eq!(
                pane.poll_market_worker(cx),
                if marker_first { 2 } else { 1 }
            );
            assert_ne!(
                pane.product.as_ref().and_then(|p| p.price_increment),
                Some(999)
            );
        });
    }
}

#[gpui::test]
fn pane_harness_retired_selection_failure_cannot_cancel_new_request(cx: &mut TestAppContext) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (mut harness, cx) = PaneHarness::open(cx);
    harness.publish_snapshot(12, cx);
    let requests = harness.commands.as_ref().expect("command receiver");
    harness.pane.update(cx, |pane, cx| {
        assert!(pane.select_interval(ChartInterval::Minute5, cx));
    });
    let first = requests
        .try_iter()
        .find_map(|command| match command {
            MarketWorkerCommand::EngineSelect(request) => Some(request.sequence),
            _ => None,
        })
        .expect("first selection");
    harness.pane.update(cx, |pane, cx| {
        assert!(pane.select_interval(ChartInterval::Minute15, cx));
    });
    let second = requests
        .try_iter()
        .find_map(|command| match command {
            MarketWorkerCommand::EngineSelect(request) => Some(request.sequence),
            _ => None,
        })
        .expect("replacement selection");
    assert_ne!(first, second);
    harness
        .publications
        .send(PaneProjectionEvent::LocalCommandOutcome(
            LocalCommandOutcome::EngineSelection {
                sequence: first,
                succeeded: false,
            },
        ))
        .expect("retired failure enters mailbox");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
    });
    cx.run_until_parked();
    cx.read(|cx| {
        let pane = harness.pane.read(cx);
        assert_eq!(pane.chart_pane_controller.pending_selection(), Some(second));
        assert_eq!(
            pane.chart_pane_controller.pending_interval(),
            Some(ChartInterval::Minute15)
        );
        assert_eq!(pane.chart_state, ChartState::Loading);
        assert_eq!(harness.window.read(cx).toaster.notices(), []);
    });
}

#[gpui::test]
fn pane_harness_selection_outcome_uses_exact_pending_controller_generation(
    cx: &mut TestAppContext,
) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (mut harness, cx) = PaneHarness::open(cx);
    harness.publish_snapshot(12, cx);
    let requests = harness.commands.as_ref().expect("command receiver");
    harness.pane.update(cx, |pane, cx| {
        assert!(pane.select_interval(ChartInterval::Minute5, cx));
    });
    let sequence = requests
        .try_iter()
        .find_map(|command| match command {
            MarketWorkerCommand::EngineSelect(request) => Some(request.sequence),
            _ => None,
        })
        .expect("pending selection");
    harness
        .publications
        .send(PaneProjectionEvent::LocalCommandOutcome(
            LocalCommandOutcome::EngineSelection {
                sequence,
                succeeded: true,
            },
        ))
        .expect("selection outcome enters mailbox");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
    });
    cx.read(|cx| {
        let pane = harness.pane.read(cx);
        assert_eq!(pane.chart_pane_controller.pending_selection(), None);
        assert_eq!(pane.interval, ChartInterval::Minute5);
    });
}

#[gpui::test]
fn pane_harness_failed_pending_instrument_keeps_previous_identity(cx: &mut TestAppContext) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (mut harness, cx) = PaneHarness::open(cx);
    harness.publish_snapshot(12, cx);
    let (old_chart, product) = cx.read(|cx| {
        let pane = harness.pane.read(cx);
        (
            pane.chart.clone().expect("original chart"),
            pane.product.clone().expect("instrument"),
        )
    });
    let mut replacement = product.clone();
    replacement.instrument_id = "different-instrument".into();
    harness.pane.update(cx, |pane, cx| {
        assert!(pane.select_installed_instrument(&replacement, cx));
    });
    let sequence = harness
        .next_selection_sequence()
        .expect("instrument selection");
    harness
        .publications
        .send(PaneProjectionEvent::LocalCommandOutcome(
            LocalCommandOutcome::EngineSelection {
                sequence,
                succeeded: false,
            },
        ))
        .expect("failure enters mailbox");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
    });
    cx.run_until_parked();
    cx.read(|cx| {
        let pane = harness.pane.read(cx);
        assert_eq!(pane.product.as_ref(), Some(&product));
        assert_eq!(
            pane.chart.as_ref().map(Entity::entity_id),
            Some(old_chart.entity_id())
        );
        assert_eq!(pane.interval, ChartInterval::Minute1);
        let notices = harness.window.read(cx).toaster.notices();
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].title, "Market selection unavailable");
    });
}

#[gpui::test]
fn pane_harness_invalid_restored_chart_zone_renders_one_notice_on_repeat(cx: &mut TestAppContext) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let restore = WorkspaceSurfaceRestore {
        chart: Some(WorkspaceChartState {
            time_zone: "Invalid/Restored_Zone".into(),
            ..WorkspaceChartState::default()
        }),
        ..WorkspaceSurfaceRestore::default()
    };
    let (mut harness, cx) = PaneHarness::open_with_restore(restore, cx);
    harness.publish_snapshot(12, cx);
    // A replacement covering snapshot recreates the chart and re-applies the surface zone.
    harness.reinstall_snapshot(12, cx);
    cx.run_until_parked();
    cx.read(|cx| {
        let toaster = &harness.window.read(cx).toaster;
        assert_eq!(toaster.notices().len(), 1);
        assert_eq!(
            toaster.notices()[0].title,
            "Chart settings could not be restored"
        );
        assert_eq!(
            toaster.notices()[0].key.scope,
            harness.pane.entity_id().as_u64()
        );
        assert_eq!(
            toaster.notices()[0].source,
            notification_center::NoticeSource::Pane(harness.pane.entity_id().as_u64())
        );
        assert_eq!(
            toaster.notices()[0].severity,
            notification_center::NoticeSeverity::Error
        );
        assert!(
            !toaster.notices()[0]
                .detail
                .contains("Invalid/Restored_Zone")
        );
        assert_eq!(
            toaster.live_notice_cards(toaster::ToastStack::of(&harness.pane)),
            1
        );
    });
    assert!(
        cx.debug_bounds("toast").is_some(),
        "restore failure rendered a card"
    );
}

fn verify_saved_setting_failure(
    harness: &PaneHarness,
    private_zone: &str,
    cx: &mut VisualTestContext,
) {
    cx.read(|cx| {
        let notices = harness.window.read(cx).toaster.notices();
        assert_eq!(
            notices.len(),
            1,
            "all rejected saved fields share one notice"
        );
        assert_eq!(notices[0].title, "Chart settings could not be restored");
        assert!(!notices[0].detail.contains(private_zone));
        assert_eq!(
            notices[0].source,
            notification_center::NoticeSource::Pane(harness.pane.entity_id().as_u64())
        );
    });
}

fn invalid_presentation(private_zone: &str) -> WorkspaceSurfaceRestore {
    WorkspaceSurfaceRestore {
        chart: Some(WorkspaceChartState {
            time_zone: private_zone.into(),
            appearance: Some(WorkspaceChartAppearanceState {
                grid_style: u32::MAX,
                ..WorkspaceChartAppearanceState::default()
            }),
            order_flow: Some(WorkspaceOrderFlowSettingsState {
                display_mode: u32::MAX,
                ..WorkspaceOrderFlowSettingsState::default()
            }),
            ..WorkspaceChartState::default()
        }),
        ..WorkspaceSurfaceRestore::default()
    }
}
#[gpui::test]
fn pane_harness_invalid_saved_presentation_reports_one_notice_for_multiple_fields(
    cx: &mut TestAppContext,
) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let private_zone = "private-credential-sentinel/Zone";
    let restore = invalid_presentation(private_zone);
    let (mut harness, cx) = PaneHarness::open_with_restore(restore, cx);
    harness.publish_snapshot(12, cx);
    harness.reinstall_snapshot(12, cx);
    cx.run_until_parked();
    verify_saved_setting_failure(&harness, private_zone, cx);
    harness.pane.update(cx, |pane, cx| {
        let mut appearance = pane
            .chart
            .as_ref()
            .expect("snapshot chart")
            .read(cx)
            .appearance_settings();
        appearance.grid_visible = !appearance.grid_visible;
        pane.set_chart_appearance(&appearance, cx);
    });
    harness.reinstall_snapshot(12, cx);
    cx.run_until_parked();
    cx.read(|cx| {
        assert_eq!(
            harness.window.read(cx).toaster.notices().len(),
            1,
            "the untouched order-flow rejection keeps the notice"
        );
    });
    harness.pane.update(cx, |pane, cx| {
        pane.set_chart_order_flow_settings(
            OrderFlowSettings {
                show_extended_summary: true,
                ..OrderFlowSettings::default()
            },
            cx,
        );
    });
    harness.reinstall_snapshot(12, cx);
    cx.run_until_parked();
    cx.read(|cx| {
        assert_eq!(
            harness.window.read(cx).toaster.notices().len(),
            1,
            "the invalid zone still keeps the notice"
        );
    });
    harness.pane.update(cx, |pane, cx| {
        assert!(pane.set_chart_time_zone("Etc/UTC", cx));
    });
    harness.reinstall_snapshot(12, cx);
    cx.run_until_parked();
    cx.read(|cx| assert_eq!(harness.window.read(cx).toaster.notices(), []));
}

#[gpui::test]
fn pane_harness_startup_chart_setter_failure_dedupes_and_snapshot_recovery_clears(
    cx: &mut TestAppContext,
) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let private_zone = "private-credential-sentinel/Zone";
    let restore = WorkspaceSurfaceRestore {
        chart: Some(WorkspaceChartState {
            time_zone: private_zone.into(),
            ..WorkspaceChartState::default()
        }),
        ..WorkspaceSurfaceRestore::default()
    };
    let (mut harness, cx) = PaneHarness::open_with_startup(restore, false, true, cx);
    cx.read(|cx| {
        assert_eq!(harness.pane.read(cx).chart_state, ChartState::Loading);
        assert!(harness.pane.read(cx).chart.is_none());
    });
    harness.publish_snapshot(12, cx);
    cx.run_until_parked();
    cx.read(|cx| {
        assert_eq!(harness.window.read(cx).toaster.notices().len(), 1);
    });
    harness.pane.update(cx, |pane, cx| {
        pane.apply_initial_chart_settings(cx);
    });
    harness.reinstall_snapshot(12, cx);
    cx.run_until_parked();
    cx.read(|cx| {
        let toaster = &harness.window.read(cx).toaster;
        assert_eq!(toaster.notices().len(), 1);
        assert_eq!(
            toaster.notices()[0].title,
            "Chart settings could not be restored"
        );
        assert!(!toaster.notices()[0].detail.contains(private_zone));
        assert_eq!(
            toaster.live_notice_cards(toaster::ToastStack::of(&harness.pane)),
            1
        );
    });
    assert!(
        cx.debug_bounds("toast").is_some(),
        "startup failure rendered"
    );
    harness.pane.update(cx, |pane, cx| {
        assert!(pane.set_chart_time_zone("Etc/UTC", cx));
    });
    harness.reinstall_snapshot(12, cx);
    cx.run_until_parked();
    cx.read(|cx| assert_eq!(harness.window.read(cx).toaster.notices(), []));
}

#[gpui::test]
fn pane_harness_secret_bearing_restore_failure_redacts_notice_and_diagnostic(
    cx: &mut TestAppContext,
) {
    const CHILD_FLAG: &str = "AERIS_NOTICE_DIAGNOSTIC_CHILD";
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    if std::env::var_os(CHILD_FLAG).is_none() {
        // The production sink is process-wide. Isolate this one GPUI test so
        // concurrent notice tests cannot contribute an identical title line.
        let output = std::process::Command::new(std::env::current_exe().expect("test executable"))
            .args([
                "--exact",
                "desktop::pane_harness::pane_harness_secret_bearing_restore_failure_redacts_notice_and_diagnostic",
                "--nocapture",
            ])
            .env(CHILD_FLAG, "1")
            .output()
            .expect("isolated diagnostic test starts");
        assert!(output.status.success(), "isolated diagnostic test failed");
        return;
    }
    let root = std::env::temp_dir().join(format!(
        "aeris-notice-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("test clock")
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).expect("test log directory");
    let log_path = root.join("aeris.log");
    let guard = aeris_observability::install_log_sink(&log_path).expect("test diagnostic sink");
    let secret = format!("private-credential-sentinel-{}", std::process::id());
    let restore = WorkspaceSurfaceRestore {
        chart: Some(WorkspaceChartState {
            time_zone: format!("{secret}/Zone"),
            ..WorkspaceChartState::default()
        }),
        ..WorkspaceSurfaceRestore::default()
    };
    let (mut harness, cx) = PaneHarness::open_with_startup(restore, false, true, cx);
    harness.publish_snapshot(12, cx);
    cx.run_until_parked();
    cx.read(|cx| {
        let notices = harness.window.read(cx).toaster.notices();
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].title, "Chart settings could not be restored");
        assert!(!notices[0].detail.contains(&secret));
        assert_eq!(
            notices[0].source,
            notification_center::NoticeSource::Pane(harness.pane.entity_id().as_u64())
        );
    });
    drop(guard); // Drains the real bounded diagnostics sink before inspecting its output.
    let log = std::fs::read_to_string(&log_path).expect("captured diagnostic");
    let notice_lines = log
        .lines()
        .filter(|line| line.contains("desktop notice: Chart settings could not be restored"))
        .collect::<Vec<_>>();
    assert_eq!(notice_lines.len(), 1);
    assert!(notice_lines[0].contains("Chart settings could not be restored"));
    assert!(!notice_lines[0].contains(&secret));
    assert!(!log.contains(&secret));
    std::fs::remove_dir_all(root).expect("test log cleanup");
}

fn reject_search_on_full_queue(harness: &PaneHarness, cx: &mut VisualTestContext) {
    harness.pane.update(cx, |pane, _| {
        for _ in 0..8 {
            pane.market_worker
                .try_set_order_book_detail(OrderBookDetail::Depth)
                .expect("fill bounded command queue");
        }
    });
    let credential = "private-credential-sentinel";
    cx.update(|window, cx| {
        let input = harness
            .pane
            .read(cx)
            .symbol_entry
            .input()
            .cloned()
            .expect("symbol input");
        input.update(cx, |input, cx| input.set_value(credential, window, cx));
        harness.pane.update(cx, |pane, cx| {
            assert!(!pane.search_symbol_input(cx));
            assert!(!pane.search_symbol_input(cx));
        });
    });
    cx.run_until_parked();
    cx.read(|cx| {
        let toaster = &harness.window.read(cx).toaster;
        assert_eq!(
            harness.pane.read(cx).symbol_selector_status(cx),
            "No markets found",
            "a full command queue fails the search instead of queueing it; only the notice reports it"
        );
        assert_eq!(toaster.notices().len(), 1);
        assert_eq!(toaster.notices()[0].title, "Symbol search unavailable");
        assert_eq!(
            toaster.notices()[0].source,
            notification_center::NoticeSource::Pane(harness.pane.entity_id().as_u64())
        );
        assert_eq!(
            toaster.notices()[0].severity,
            notification_center::NoticeSeverity::Error
        );
        assert!(!toaster.notices()[0].detail.contains(credential));
        assert_eq!(
            toaster.live_notice_cards(toaster::ToastStack::of(&harness.pane)),
            1
        );
    });
    assert!(
        cx.debug_bounds("toast").is_some(),
        "search failure rendered a card"
    );
}

#[gpui::test]
fn pane_harness_full_symbol_search_queue_reports_once_and_a_retry_clears(cx: &mut TestAppContext) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (harness, cx) = PaneHarness::open(cx);
    let commands = harness.commands.as_ref().expect("command receiver");
    while commands.try_recv().is_ok() {}
    reject_search_on_full_queue(&harness, cx);

    while commands.try_recv().is_ok() {}
    harness.pane.update(cx, |pane, cx| {
        pane.poll_market_worker(cx);
        assert!(
            commands.try_recv().is_err(),
            "a failed search is not resent behind the trader's back"
        );
        pane.symbol_entry
            .browser_mut()
            .set_scope(SymbolSearchScope::Provider(pane.provider.id()));
        assert!(pane.search_symbol_input(cx), "retrying sends the search");
    });
    let MarketWorkerCommand::ProviderSearch(request) =
        commands.try_recv().expect("retried search dispatched")
    else {
        panic!("expected provider search");
    };
    harness
        .publications
        .send(PaneProjectionEvent::RuntimeProjection(
            aeris_desktop::market_worker::RuntimeProjection::event(harness.market_events.catalog(
                aeris_market_runtime::MarketRuntimeEvent::ProviderInstrumentSearchResult(
                    ProviderInstrumentSearchResult {
                        provider: request.provider,
                        search_generation: request.search_generation,
                        ..ProviderInstrumentSearchResult::default()
                    },
                ),
            )),
        ))
        .expect("fixture search completion enters mailbox");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
    });
    cx.run_until_parked();
    cx.read(|cx| {
        let toaster = &harness.window.read(cx).toaster;
        assert_eq!(
            harness.pane.read(cx).symbol_selector_status(cx),
            "No markets found"
        );
        assert_eq!(toaster.notices(), []);
        assert_eq!(
            toaster.live_notice_cards(toaster::ToastStack::of(&harness.pane)),
            0
        );
    });
}

/// A provider whose catalog becomes ready starts the first listing exactly once: a repeat
/// while the listing is in flight or after it answered sends nothing, because the pane
/// does not own reconnects or re-listing.
#[gpui::test]
fn pane_harness_catalog_ready_starts_one_first_listing_and_stops(cx: &mut TestAppContext) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (harness, cx) = PaneHarness::open(cx);
    let commands = harness.commands.as_ref().expect("command receiver");
    while commands.try_recv().is_ok() {}
    harness.pane.update(cx, |pane, _| {
        pane.symbol_entry
            .browser_mut()
            .set_scope(SymbolSearchScope::Provider("hyperliquid"));
    });
    let ready = || {
        PaneProjectionEvent::RuntimeProjection(
            aeris_desktop::market_worker::RuntimeProjection::event(harness.market_events.catalog(
                aeris_market_runtime::MarketRuntimeEvent::CatalogReady {
                    provider: "hyperliquid".into(),
                },
            )),
        )
    };
    harness
        .publications
        .send(ready())
        .expect("catalog ready enters mailbox");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
    });
    let first = provider_searches(commands);
    assert_eq!(
        first.len(),
        1,
        "a ready catalog starts the first listing once"
    );

    harness.publications.send(ready()).expect("repeat ready");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
    });
    assert!(
        commands.try_recv().is_err(),
        "an in-flight listing is not duplicated"
    );

    complete_fixture_search(
        &harness,
        &first[0],
        ProviderInstrumentSummary {
            symbol: "BTC".into(),
            display_symbol: "BTC-USDC".into(),
            exchange: "Hyperliquid".into(),
            ..ProviderInstrumentSummary::default()
        },
    );
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
    });
    harness
        .publications
        .send(ready())
        .expect("post-answer ready");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
    });
    assert!(
        commands.try_recv().is_err(),
        "an answered listing is not repeated"
    );
}
fn provider_searches(
    commands: &mpsc::Receiver<MarketWorkerCommand>,
) -> Vec<SearchProviderInstruments> {
    std::iter::from_fn(|| commands.try_recv().ok())
        .filter_map(|command| match command {
            MarketWorkerCommand::ProviderSearch(request) => Some(request),
            _ => None,
        })
        .collect::<Vec<_>>()
}

fn choose_front_month(
    harness: &PaneHarness,
    listing: &SearchProviderInstruments,
    cx: &mut VisualTestContext,
) {
    complete_fixture_search(
        harness,
        listing,
        ProviderInstrumentSummary {
            kind: ProviderInstrumentKind::Product,
            symbol: "NQ".into(),
            display_symbol: "NQ".into(),
            exchange: "CME".into(),
            name: Some("E-mini Nasdaq-100".into()),
            product_code: Some("NQ".into()),
            asset_class: Some("futures".into()),
            ..ProviderInstrumentSummary::default()
        },
    );
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
        let entries = pane.instrument_entries(cx);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].label, "NQ");
        assert_eq!(
            pane.symbol_selector_status(cx),
            "1 product · choose one for its front month"
        );
        pane.chrome.set_selection(0);
        assert!(
            pane.submit_symbol_input(cx),
            "Enter on a product opens its front month"
        );
    });
}

fn symbol_query(harness: &PaneHarness, cx: &mut VisualTestContext) -> Option<String> {
    cx.read(|cx| {
        harness
            .pane
            .read(cx)
            .symbol_entry
            .input()
            .map(|input| input.read(cx).value().to_string())
    })
}

#[gpui::test]
fn pane_harness_rithmic_product_opens_its_front_month_from_the_empty_query_listing(
    cx: &mut TestAppContext,
) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (mut harness, cx) = PaneHarness::open(cx);
    harness.publish_snapshot(12, cx);
    let previous_chart = cx.read(|cx| {
        harness
            .pane
            .read(cx)
            .chart
            .as_ref()
            .expect("original chart")
            .entity_id()
    });
    let selected = select_listed_front_month(&harness, cx);
    cx.read(|cx| assert_eq!(harness.window.read(cx).toaster.notices(), []));
    harness.deliver(
        PaneProjectionEvent::LocalCommandOutcome(LocalCommandOutcome::CatalogSwitch {
            sequence: selected.sequence,
            browser_generation: selected.browser_generation,
            result: Err(aeris_market_runtime::SelectionError::CatalogRejected(
                ProviderCatalogRejectionReason::SubscriptionRejected,
            )),
        }),
        cx,
    );
    cx.read(|cx| {
        let pane = harness.pane.read(cx);
        assert_eq!(
            pane.chart.as_ref().map(Entity::entity_id),
            Some(previous_chart)
        );
        let notices = harness.window.read(cx).toaster.notices();
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].title, "Market selection unavailable");
        assert_eq!(
            notices[0].detail,
            catalog_rejection_message(
                ProviderCatalogRejectionReason::SubscriptionRejected,
                ProviderCatalogCommand::Selection,
                ProviderId::find("rithmic").expect("Rithmic provider"),
            )
        );
    });
}

fn select_listed_front_month(
    harness: &PaneHarness,
    cx: &mut VisualTestContext,
) -> aeris_desktop::market_worker::CatalogSelectionRequest {
    let commands = harness.commands.as_ref().expect("command receiver");
    let searches = || {
        std::iter::from_fn(|| commands.try_recv().ok())
            .filter_map(|command| match command {
                MarketWorkerCommand::ProviderSearch(request) => Some(Ok(request)),
                MarketWorkerCommand::SelectCatalog(request) => Some(Err(request)),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let query = |cx: &mut VisualTestContext| symbol_query(harness, cx);
    cx.update(|window, cx| {
        harness.pane.update(cx, |pane, cx| {
            pane.choose_symbol_scope(SymbolSearchScope::Provider("rithmic"), window, cx);
        });
    });
    let listing = searches();
    assert_eq!(listing.len(), 1, "provider switch sends one listing search");
    let listing = listing[0].as_ref().expect("a listing search");
    assert_eq!(listing.provider, "rithmic");
    assert_eq!(listing.query, "", "an empty query lists products");
    assert_eq!(query(cx).as_deref(), Some(""));
    choose_front_month(harness, listing, cx);
    let contracts = searches();
    assert_eq!(
        contracts.len(),
        1,
        "opening searches the product's contracts before selecting"
    );
    let contracts = contracts[0].as_ref().expect("a contract search");
    assert_eq!(contracts.query, "NQ");
    assert_eq!(
        query(cx).as_deref(),
        Some(""),
        "opening leaves the query empty"
    );
    complete_fixture_search_with(
        harness,
        contracts,
        vec![
            nq_contract("NQH7", "CME", "20270319"),
            nq_contract("NQZ6", "CME", "20261218"),
            nq_contract("NQZ6", "CME-Delayed", "20261218"),
        ],
    );
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
    });
    let mut selected = searches().into_iter();
    let (Some(Err(selected)), None) = (selected.next(), selected.next()) else {
        panic!("expected exactly one front-month selection");
    };
    assert_eq!(
        (selected.symbol.as_str(), selected.exchange.as_str()),
        ("NQZ6", "CME")
    );
    *selected
}

fn nq_contract(symbol: &str, exchange: &str, expiration: &str) -> ProviderInstrumentSummary {
    ProviderInstrumentSummary {
        kind: ProviderInstrumentKind::Instrument,
        symbol: symbol.into(),
        display_symbol: symbol.into(),
        exchange: exchange.into(),
        product_code: Some("NQ".into()),
        expiration_date: Some(expiration.into()),
        ..ProviderInstrumentSummary::default()
    }
}

/// Scopes the pane's symbol search to its chart provider and starts one search there.
fn chart_provider_search(pane: &mut WorkspaceSurface, query: &str) -> SymbolSearchRequest {
    pane.symbol_entry
        .browser_mut()
        .set_scope(SymbolSearchScope::Provider(pane.provider.id()));
    let mut requests = pane
        .symbol_entry
        .browser_mut()
        .begin_search(query)
        .expect("valid query");
    assert_eq!(requests.len(), 1, "a provider scope searches one provider");
    requests.remove(0)
}

#[gpui::test]
fn reopening_all_providers_supersedes_a_slow_previous_query(cx: &mut TestAppContext) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (harness, cx) = PaneHarness::open(cx);
    let commands = harness.commands.as_ref().expect("commands");
    cx.update(|window, cx| {
        harness.pane.update(cx, |pane, cx| {
            pane.symbol_entry.set_scope(SymbolSearchScope::All);
            pane.open_chrome_overlay(ChromeOverlay::Instrument, window, cx);
            provider_searches(commands);
            pane.search_symbol_query("NQH7", cx);
            pane.close_chrome_overlay(window, cx);
        });
    });
    let old = provider_searches(commands);
    let slow = old.iter().find(|q| q.provider == "okx").expect("OKX query");
    cx.update(|window, cx| {
        harness.pane.update(cx, |pane, cx| {
            pane.open_chrome_overlay(ChromeOverlay::Instrument, window, cx);
        });
    });
    let fresh = provider_searches(commands);
    let listing = fresh
        .iter()
        .find(|q| q.provider == "rithmic" && q.query.is_empty())
        .expect("reopening an empty field must request the Rithmic listing");
    complete_fixture_search(&harness, listing, nq_contract("NQH7", "CME", "20270319"));
    complete_fixture_search(&harness, slow, nq_contract("STALE", "OKX", "20270319"));
    harness.pane.update(cx, |pane, cx| {
        pane.poll_market_worker(cx);
        let entries = pane.instrument_entries(cx);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].label, "NQH7");
    });
}

#[gpui::test]
fn pane_harness_all_providers_search_shows_each_answer_as_it_arrives(cx: &mut TestAppContext) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (harness, cx) = PaneHarness::open(cx);
    let commands = harness.commands.as_ref().expect("command receiver");
    while commands.try_recv().is_ok() {}
    let searches = || provider_searches(commands);
    cx.update(|window, cx| {
        harness.pane.update(cx, |pane, cx| {
            pane.choose_symbol_scope(SymbolSearchScope::All, window, cx);
        });
    });
    while commands.try_recv().is_ok() {}
    cx.update(|_window, cx| {
        harness.pane.update(cx, |pane, cx| {
            pane.search_symbol_query("BT", cx);
        });
    });
    let sent = searches();
    let latest: Vec<_> = sent.iter().filter(|search| search.query == "BT").collect();
    let expected_providers: Vec<&str> = aeris_market_providers::published_provider_descriptors()
        .iter()
        .filter(|descriptor| descriptor.symbol_browser)
        .map(|descriptor| descriptor.id)
        .collect();
    assert_eq!(
        latest
            .iter()
            .map(|search| search.provider.as_str())
            .collect::<Vec<_>>(),
        expected_providers,
        "one query reaches every provider at once"
    );
    assert!(latest.iter().all(|search| search.exchange.is_none()));
    let hl_search = latest
        .iter()
        .find(|search| search.provider == "hyperliquid")
        .expect("hyperliquid search");
    complete_fixture_search(
        &harness,
        hl_search,
        ProviderInstrumentSummary {
            symbol: "BTC".into(),
            display_symbol: "BTC-USDC".into(),
            exchange: "Hyperliquid".into(),
            ..ProviderInstrumentSummary::default()
        },
    );
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
        let entries = pane.instrument_entries(cx);
        assert_eq!(
            entries.len(),
            1,
            "no provider headers, only the answer so far"
        );
        assert_eq!(entries[0].label, "BTC-USDC");
        assert_eq!(
            pane.symbol_selector_status(cx),
            "Searching provider markets"
        );
    });

    verify_exchange_scope(&harness, commands, cx);
}

fn verify_exchange_scope(
    harness: &PaneHarness,
    commands: &mpsc::Receiver<MarketWorkerCommand>,
    cx: &mut VisualTestContext,
) {
    let exchange = ExchangeCode::new("Hyperliquid").expect("exchange code");
    cx.update(|window, cx| {
        harness.pane.update(cx, |pane, cx| {
            assert_eq!(
                pane.symbol_entry
                    .browser()
                    .exchanges(ProviderId("hyperliquid")),
                [exchange],
                "the exchange is learned from the provider's results"
            );
            pane.choose_symbol_scope(
                SymbolSearchScope::Exchange {
                    provider: "hyperliquid",
                    exchange,
                },
                window,
                cx,
            );
            assert_eq!(
                pane.chart_chrome.symbol_search_scope,
                pane.symbol_entry.browser().scope()
            );
        });
    });
    let scoped = provider_searches(commands);
    assert_eq!(
        scoped.len(),
        1,
        "an exchange scope searches its provider only"
    );
    assert_eq!(scoped[0].provider, "hyperliquid");
    assert_eq!(scoped[0].exchange.as_deref(), Some("Hyperliquid"));
}

fn complete_fixture_search(
    harness: &PaneHarness,
    request: &SearchProviderInstruments,
    instrument: ProviderInstrumentSummary,
) {
    complete_fixture_search_with(harness, request, vec![instrument]);
}

fn complete_fixture_search_with(
    harness: &PaneHarness,
    request: &SearchProviderInstruments,
    instruments: Vec<ProviderInstrumentSummary>,
) {
    harness
        .publications
        .send(PaneProjectionEvent::RuntimeProjection(
            aeris_desktop::market_worker::RuntimeProjection::event(harness.market_events.catalog(
                aeris_market_runtime::MarketRuntimeEvent::ProviderInstrumentSearchResult(
                    ProviderInstrumentSearchResult {
                        provider: request.provider.clone(),
                        search_generation: request.search_generation,
                        instruments,
                        ..ProviderInstrumentSearchResult::default()
                    },
                ),
            )),
        ))
        .expect("fixture search completion enters mailbox");
}

#[gpui::test]
fn pane_harness_verified_terms_replace_the_provisional_chart_descriptor(cx: &mut TestAppContext) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (mut harness, cx) = PaneHarness::open(cx);
    harness.publish_snapshot(12, cx);
    let charted = cx.read(|cx| {
        harness
            .pane
            .read(cx)
            .product
            .clone()
            .expect("initial instrument")
    });
    let mut other = charted.clone();
    other.instrument_id.push_str(":other");
    other.price_increment = Some(7);
    let mut verified = charted;
    verified.price_increment = Some(25);
    for instrument in [other, verified.clone()] {
        harness
            .publications
            .send(PaneProjectionEvent::RuntimeProjection(
                aeris_desktop::market_worker::RuntimeProjection::event(
                    harness.market_events.catalog(
                        aeris_market_runtime::MarketRuntimeEvent::ProviderInstrumentSelection(
                            aeris_market_runtime::MarketProviderInstrumentSelection {
                                consumer_id: aeris_market_runtime::MarketConsumerId(
                                    std::num::NonZeroU64::MIN,
                                ),
                                command_generation: 1,
                                instrument,
                            },
                        ),
                    ),
                ),
            ))
            .expect("verified terms enter mailbox");
    }
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 2);
        assert_eq!(
            pane.product.as_ref(),
            Some(&verified),
            "only the charted instrument's terms replace its descriptor"
        );
        let descriptor = pane.descriptor.as_ref().expect("updated descriptor");
        assert_eq!(descriptor.instrument, verified);
        assert_eq!(
            descriptor.asset_class,
            aeris_instruments::InstrumentClass::Future
        );
        assert_eq!(descriptor.currency.as_deref(), Some("USDC"));
    });
}

#[gpui::test]
fn pane_harness_verified_terms_draw_the_tape_the_provisional_descriptor_could_not(
    cx: &mut TestAppContext,
) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (mut harness, cx) = PaneHarness::open(cx);
    harness.publish_snapshot(12, cx);
    let provisional = cx.read(|cx| {
        harness
            .pane
            .read(cx)
            .product
            .clone()
            .expect("initial instrument")
    });
    assert_eq!(provisional.price_increment, None);
    let instrument_id = provisional.instrument_id.clone();
    harness.pane.update(cx, |pane, cx| {
        pane.set_chart_type(ChartType::Footprint, cx);
    });
    publish_provisional_tape(&harness, &provisional, cx);
    let chart = cx.read(|cx| harness.pane.read(cx).chart.clone().expect("chart"));
    assert_eq!(applied_tape_ordinal(&chart, &instrument_id, 1, cx), None);
    assert_eq!(order_flow_notices(&harness, cx), 1);

    let mut verified = provisional;
    verified.price_increment = Some(1);
    harness
        .publications
        .send(PaneProjectionEvent::RuntimeProjection(
            aeris_desktop::market_worker::RuntimeProjection::event(harness.market_events.catalog(
                aeris_market_runtime::MarketRuntimeEvent::ProviderInstrumentSelection(
                    aeris_market_runtime::MarketProviderInstrumentSelection {
                        consumer_id: aeris_market_runtime::MarketConsumerId(
                            std::num::NonZeroU64::MIN,
                        ),
                        command_generation: 1,
                        instrument: verified,
                    },
                ),
            )),
        ))
        .expect("verified terms enter mailbox");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
    });
    cx.run_until_parked();
    assert_eq!(
        applied_tape_ordinal(&chart, &instrument_id, 1, cx),
        Some(3),
        "the retained tape is drawn under the verified increment without a new reset"
    );
    assert_eq!(order_flow_notices(&harness, cx), 0);
}

#[gpui::test]
fn pane_harness_a_candle_chart_without_a_price_increment_posts_no_order_flow_notice(
    cx: &mut TestAppContext,
) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (mut harness, cx) = PaneHarness::open(cx);
    harness.publish_snapshot(12, cx);
    let provisional = cx.read(|cx| {
        harness
            .pane
            .read(cx)
            .product
            .clone()
            .expect("initial instrument")
    });
    assert_eq!(provisional.price_increment, None);
    publish_provisional_tape(&harness, &provisional, cx);
    assert_eq!(
        order_flow_notices(&harness, cx),
        0,
        "a chart drawing nothing from the tape has nothing to warn about"
    );

    harness.pane.update(cx, |pane, cx| {
        pane.set_chart_type(ChartType::Footprint, cx);
    });
    cx.run_until_parked();
    assert_eq!(
        order_flow_notices(&harness, cx),
        1,
        "turning on a tape study without an increment explains why it stays empty"
    );
}

fn rejected_catalog_requests(
    harness: &PaneHarness,
    commands: &mpsc::Receiver<MarketWorkerCommand>,
    cx: &mut VisualTestContext,
) -> ProviderId {
    let provider = harness.pane.update(cx, |pane, cx| {
        let request = chart_provider_search(pane, "BTC");
        assert!(pane.symbol_entry.browser_mut().apply_results(
            request.provider,
            request.request_id,
            vec![ProviderInstrumentSummary {
                symbol: "BTC".into(),
                display_symbol: "BTC".into(),
                exchange: "TEST".into(),
                ..ProviderInstrumentSummary::default()
            }],
        ));
        assert_eq!(
            pane.symbol_selector_status(cx),
            "1 matching markets · search to find more"
        );
        request.provider
    });
    for _ in 0..2 {
        harness.pane.update(cx, |pane, cx| {
            assert!(pane.select_instrument(
                InstrumentMenuSelection::SearchResult { provider, index: 0 },
                SymbolSelectionTarget::Chart,
                cx,
            ));
            assert_eq!(pane.symbol_selector_status(cx), "Selecting market");
        });
        let MarketWorkerCommand::SelectCatalog(request) =
            commands.try_recv().expect("selection dispatched")
        else {
            panic!("expected catalog selection");
        };
        let failure = LocalCommandOutcome::CatalogSwitch {
            sequence: request.sequence,
            browser_generation: request.browser_generation,
            result: Err(aeris_market_runtime::SelectionError::DemandRejected(
                "private-credential-sentinel".into(),
            )),
        };
        harness
            .publications
            .send(PaneProjectionEvent::LocalCommandOutcome(failure))
            .expect("fixture failure enters mailbox");
        harness.pane.update(cx, |pane, cx| {
            assert_eq!(pane.poll_market_worker(cx), 1);
        });
    }
    provider
}

fn verify_redacted_failure(harness: &PaneHarness, title: &str, cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.read(|cx| {
        let toaster = &harness.window.read(cx).toaster;
        assert_eq!(toaster.notices().len(), 1);
        assert_eq!(toaster.notices()[0].title, title);
        assert!(
            !toaster.notices()[0]
                .detail
                .contains("private-credential-sentinel")
        );
        assert_eq!(
            toaster.live_notice_cards(toaster::ToastStack::of(&harness.pane)),
            1
        );
    });
    assert!(
        cx.debug_bounds("toast").is_some(),
        "selection failure rendered"
    );
}

#[gpui::test]
fn pane_harness_rejected_symbol_selection_redacts_detail_and_commit_clears(
    cx: &mut TestAppContext,
) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (harness, cx) = PaneHarness::open(cx);
    let commands = harness.commands.as_ref().expect("command receiver");
    while commands.try_recv().is_ok() {}
    let instrument = local_state::fixture_workspace().watchlist_entries[0]
        .instrument
        .clone()
        .expect("fixture product");
    let provider = rejected_catalog_requests(&harness, commands, cx);
    verify_redacted_failure(&harness, "Market selection unavailable", cx);
    harness.pane.update(cx, |pane, cx| {
        assert!(pane.select_instrument(
            InstrumentMenuSelection::SearchResult { provider, index: 0 },
            SymbolSelectionTarget::Chart,
            cx,
        ));
    });
    let MarketWorkerCommand::SelectCatalog(request) = commands
        .try_recv()
        .expect("replacement selection dispatched")
    else {
        panic!("expected catalog selection");
    };
    let success = LocalCommandOutcome::CatalogSwitch {
        sequence: request.sequence,
        browser_generation: request.browser_generation,
        result: Ok((instrument, ChartInterval::Minute1)),
    };
    harness
        .publications
        .send(PaneProjectionEvent::LocalCommandOutcome(success))
        .expect("fixture commit enters mailbox");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
    });
    cx.run_until_parked();
    cx.read(|cx| assert_eq!(harness.window.read(cx).toaster.notices(), []));
}

#[gpui::test]
fn pane_harness_disconnected_order_book_request_renders_one_notice(cx: &mut TestAppContext) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (mut harness, cx) = PaneHarness::open(cx);
    harness.publish_snapshot(12, cx);
    drop(harness.commands.take());
    harness.pane.update(cx, |pane, cx| {
        pane.set_side_panel_visible(SidePanel::OrderBook, true, cx);
        pane.set_side_panel_visible(SidePanel::OrderBook, false, cx);
    });
    cx.run_until_parked();
    cx.read(|cx| {
        let window = harness.window.read(cx);
        let notices = window.toaster.notices();
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].title, "Order book unavailable");
        assert_eq!(notices[0].key.scope, harness.pane.entity_id().as_u64());
        assert_eq!(
            notices[0].source,
            notification_center::NoticeSource::Pane(harness.pane.entity_id().as_u64())
        );
        assert_eq!(
            notices[0].severity,
            notification_center::NoticeSeverity::Error
        );
    });
    assert!(
        cx.debug_bounds("toast").is_some(),
        "failure rendered as a toast card"
    );
}

#[gpui::test]
fn pane_harness_resource_class_failure_deduplicates_and_retry_clears(cx: &mut TestAppContext) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (mut harness, cx) =
        PaneHarness::open_with_restore_and_full_queue(WorkspaceSurfaceRestore::default(), true, cx);
    for _ in 0..2 {
        harness.pane.update(cx, |pane, cx| {
            pane.set_market_resource_class(ConsumerResourceClass::Background, cx);
        });
    }
    cx.run_until_parked();
    cx.read(|cx| {
        let notices = harness.window.read(cx).toaster.notices();
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].key.kind, "market_resource_class");
        assert_eq!(
            notices[0].source,
            notification_center::NoticeSource::Pane(harness.pane.entity_id().as_u64())
        );
        assert_eq!(
            harness
                .window
                .read(cx)
                .toaster
                .live_notice_cards(toaster::ToastStack::of(&harness.pane)),
            1
        );
    });
    while harness
        .commands
        .as_ref()
        .expect("as_ref should be present")
        .try_recv()
        .is_ok()
    {}
    harness.pane.update(cx, |pane, cx| {
        pane.set_market_resource_class(ConsumerResourceClass::Foreground, cx);
    });
    cx.run_until_parked();
    cx.read(|cx| assert_eq!(harness.window.read(cx).toaster.notices(), []));
    drop(harness.commands.take());
    harness.pane.update(cx, |pane, cx| {
        pane.set_market_resource_class(ConsumerResourceClass::Detached, cx);
    });
    cx.run_until_parked();
    cx.read(|cx| assert_eq!(harness.window.read(cx).toaster.notices(), []));
}

#[gpui::test]
fn pane_harness_price_alert_processing_failure_renders_once_and_success_clears(
    cx: &mut TestAppContext,
) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (mut harness, cx) = PaneHarness::open(cx);
    harness.publish_snapshot(12, cx);
    for _ in 0..2 {
        harness
            .publications
            .send(PaneProjectionEvent::LocalCommandOutcome(
                LocalCommandOutcome::PriceAlertSync {
                    sequence: 0,
                    succeeded: false,
                },
            ))
            .expect("fixture alert failure enters mailbox");
        harness.pane.update(cx, |pane, cx| {
            assert_eq!(pane.poll_market_worker(cx), 1);
        });
    }
    cx.run_until_parked();
    cx.read(|cx| {
        let toaster = &harness.window.read(cx).toaster;
        assert_eq!(toaster.notices().len(), 1);
        assert_eq!(toaster.notices()[0].title, "Price alerts unavailable");
        assert_eq!(
            toaster.notices()[0].key.scope,
            harness.pane.entity_id().as_u64()
        );
        assert_eq!(
            toaster.notices()[0].source,
            notification_center::NoticeSource::Pane(harness.pane.entity_id().as_u64())
        );
        assert_eq!(
            toaster.notices()[0].severity,
            notification_center::NoticeSeverity::Error
        );
        assert_eq!(
            toaster.live_notice_cards(toaster::ToastStack::of(&harness.pane)),
            1
        );
    });
    assert!(
        cx.debug_bounds("toast").is_some(),
        "alert failure rendered a card"
    );

    harness
        .publications
        .send(PaneProjectionEvent::LocalCommandOutcome(
            LocalCommandOutcome::PriceAlertSync {
                sequence: 0,
                succeeded: true,
            },
        ))
        .expect("fixture alert success enters mailbox");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
    });
    cx.run_until_parked();
    cx.read(|cx| {
        let toaster = &harness.window.read(cx).toaster;
        assert_eq!(toaster.notices(), []);
        assert_eq!(
            toaster.live_notice_cards(toaster::ToastStack::of(&harness.pane)),
            0
        );
    });
}

#[gpui::test]
fn pane_harness_alert_restore_failure_renders_and_processing_success_clears(
    cx: &mut TestAppContext,
) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let restore = WorkspaceSurfaceRestore {
        chart: Some(WorkspaceChartState {
            price_alerts: vec![WorkspacePriceAlertState {
                id: "restored-alert".into(),
                ..WorkspacePriceAlertState::default()
            }],
            ..WorkspaceChartState::default()
        }),
        ..WorkspaceSurfaceRestore::default()
    };
    let (harness, cx) = PaneHarness::open_with_restore_and_full_queue(restore, true, cx);
    cx.run_until_parked();
    cx.read(|cx| {
        let toaster = &harness.window.read(cx).toaster;
        assert_eq!(toaster.notices().len(), 1);
        assert_eq!(toaster.notices()[0].title, "Price alerts unavailable");
        assert_eq!(
            toaster.live_notice_cards(toaster::ToastStack::of(&harness.pane)),
            1
        );
    });
    assert!(
        cx.debug_bounds("toast").is_some(),
        "restore failure rendered"
    );
    harness
        .publications
        .send(PaneProjectionEvent::LocalCommandOutcome(
            LocalCommandOutcome::PriceAlertSync {
                sequence: 0,
                succeeded: true,
            },
        ))
        .expect("fixture success enters mailbox");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
    });
    cx.run_until_parked();
    cx.read(|cx| assert_eq!(harness.window.read(cx).toaster.notices(), []));
}

#[gpui::test]
fn pane_harness_alert_delete_queue_failure_renders_once_then_success_clears(
    cx: &mut TestAppContext,
) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let restore = WorkspaceSurfaceRestore {
        chart: Some(WorkspaceChartState {
            price_alerts: vec![WorkspacePriceAlertState {
                id: "restored-alert".into(),
                ..WorkspacePriceAlertState::default()
            }],
            ..WorkspaceChartState::default()
        }),
        ..WorkspaceSurfaceRestore::default()
    };
    let (harness, cx) = PaneHarness::open_with_restore(restore, cx);
    let commands = harness.commands.as_ref().expect("command receiver");
    harness.pane.update(cx, |pane, _| {
        for _ in 0..7 {
            pane.market_worker
                .try_set_order_book_detail(OrderBookDetail::Depth)
                .expect("fill remaining command slots");
        }
    });
    for _ in 0..2 {
        harness.pane.update(cx, |pane, cx| {
            pane.delete_price_alert("restored-alert", cx);
            assert_eq!(pane.alerts.alerts().len(), 1);
        });
    }
    cx.run_until_parked();
    cx.read(|cx| {
        let toaster = &harness.window.read(cx).toaster;
        assert_eq!(toaster.notices().len(), 1);
        assert_eq!(
            toaster.notices()[0].title,
            "Price alert could not be changed"
        );
        assert_eq!(
            toaster.live_notice_cards(toaster::ToastStack::of(&harness.pane)),
            1
        );
    });
    assert!(
        cx.debug_bounds("toast").is_some(),
        "delete failure rendered"
    );
    while commands.try_recv().is_ok() {}
    harness.pane.update(cx, |pane, cx| {
        pane.delete_price_alert("restored-alert", cx);
        assert_eq!(pane.alerts.alerts().len(), 0);
    });
    cx.run_until_parked();
    cx.read(|cx| assert_eq!(harness.window.read(cx).toaster.notices(), []));
}

#[gpui::test]
fn pane_harness_price_alert_sync_ignores_retired_command_outcomes(cx: &mut TestAppContext) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (harness, cx) = PaneHarness::open(cx);
    harness.pane.update(cx, |pane, _| {
        pane.market_worker
            .try_replace_price_alerts(Vec::new())
            .expect("first replacement is queued");
        pane.market_worker
            .try_replace_price_alerts(Vec::new())
            .expect("second replacement is queued");
        assert_eq!(pane.market_worker.latest_price_alert_sequence(), 2);
    });
    for (sequence, succeeded, expected_notices) in [(1, false, 0), (2, false, 1), (1, true, 1)] {
        harness
            .publications
            .send(PaneProjectionEvent::LocalCommandOutcome(
                LocalCommandOutcome::PriceAlertSync {
                    sequence,
                    succeeded,
                },
            ))
            .expect("fixture result enters mailbox");
        harness.pane.update(cx, |pane, cx| {
            assert_eq!(pane.poll_market_worker(cx), 1);
        });
        cx.run_until_parked();
        cx.read(|cx| {
            let notices = harness.window.read(cx).toaster.notices();
            assert_eq!(notices.len(), expected_notices);
            if expected_notices == 1 {
                assert_eq!(notices[0].title, "Price alerts unavailable");
            }
        });
    }
    harness.pane.update(cx, |pane, _| {
        pane.market_worker
            .try_replace_price_alerts(Vec::new())
            .expect("third replacement is queued");
        assert_eq!(pane.market_worker.latest_price_alert_sequence(), 3);
    });
    for sequence in [2, 3] {
        harness
            .publications
            .send(PaneProjectionEvent::LocalCommandOutcome(
                LocalCommandOutcome::PriceAlertSync {
                    sequence,
                    succeeded: true,
                },
            ))
            .expect("fixture success enters mailbox");
        harness.pane.update(cx, |pane, cx| {
            assert_eq!(pane.poll_market_worker(cx), 1);
        });
        cx.run_until_parked();
        cx.read(|cx| {
            assert_eq!(
                harness.window.read(cx).toaster.notices().len(),
                usize::from(sequence == 2),
            );
        });
    }
}

#[gpui::test]
fn pane_harness_unsupported_zone_renders_one_sanitized_notice_and_valid_zone_clears(
    cx: &mut TestAppContext,
) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (harness, cx) = PaneHarness::open(cx);
    let private_zone = "private-credential-sentinel/Zone";
    for _ in 0..2 {
        harness.pane.update(cx, |pane, cx| {
            assert!(!pane.set_chart_time_zone(private_zone, cx));
        });
    }
    cx.run_until_parked();
    cx.read(|cx| {
        let toaster = &harness.window.read(cx).toaster;
        assert_eq!(toaster.notices().len(), 1);
        assert_eq!(toaster.notices()[0].title, "Chart settings unavailable");
        assert!(!toaster.notices()[0].detail.contains(private_zone));
        assert_eq!(
            toaster.live_notice_cards(toaster::ToastStack::of(&harness.pane)),
            1
        );
    });
    assert!(cx.debug_bounds("toast").is_some(), "zone failure rendered");
    harness.pane.update(cx, |pane, cx| {
        assert!(pane.set_chart_time_zone("Etc/UTC", cx));
    });
    cx.run_until_parked();
    cx.read(|cx| assert_eq!(harness.window.read(cx).toaster.notices(), []));
}

fn queue_fixture_sma(harness: &PaneHarness, sequence: u64, cx: &mut VisualTestContext) {
    harness.pane.update(cx, |pane, _| {
        pane.studies.insert_pending(
            sequence,
            PendingRuntimeStudyState::edited(
                workspace_surface::default_runtime_study(sequence, ChartIndicator::Sma, true)
                    .expect("fixture study"),
            ),
        );
    });
}

#[gpui::test]
fn pane_harness_study_registration_failures_redact_and_success_clears(cx: &mut TestAppContext) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (harness, cx) = PaneHarness::open(cx);
    for sequence in 1..=2 {
        queue_fixture_sma(&harness, sequence, cx);
        harness
            .publications
            .send(PaneProjectionEvent::LocalCommandOutcome(
                LocalCommandOutcome::StudyRegistration {
                    request_sequence: sequence,
                    result: Err("private-credential-sentinel".into()),
                },
            ))
            .expect("fixture study failure enters mailbox");
        harness.pane.update(cx, |pane, cx| {
            assert_eq!(pane.poll_market_worker(cx), 1);
        });
    }
    verify_redacted_failure(&harness, "Study unavailable", cx);
    queue_fixture_sma(&harness, 3, cx);
    for result in [
        Ok(StudyInstanceId::try_from_u64(1).expect("fixture identity")),
        Err("retired-registration-error".to_string()),
    ] {
        harness
            .publications
            .send(PaneProjectionEvent::LocalCommandOutcome(
                LocalCommandOutcome::StudyRegistration {
                    request_sequence: 1,
                    result,
                },
            ))
            .expect("retired study outcome enters mailbox");
        harness.pane.update(cx, |pane, cx| {
            assert_eq!(pane.poll_market_worker(cx), 1);
            assert!(pane.studies.pending().contains_key(&3));
            assert_eq!(pane.studies.active().len(), 0);
        });
    }
    harness
        .publications
        .send(PaneProjectionEvent::LocalCommandOutcome(
            LocalCommandOutcome::StudyRegistration {
                request_sequence: 3,
                result: Ok(StudyInstanceId::try_from_u64(3).expect("fixture identity")),
            },
        ))
        .expect("fixture registration enters mailbox");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
    });
    cx.run_until_parked();
    cx.read(|cx| assert_eq!(harness.window.read(cx).toaster.notices(), []));
}

fn deferred_sma_study() -> PendingRuntimeStudyState {
    PendingRuntimeStudyState::restored(
        workspace_surface::default_runtime_study(1, ChartIndicator::Sma, true)
            .expect("fixture study"),
    )
}

#[gpui::test]
fn pane_harness_deferred_study_registers_on_a_selected_rithmic_market(cx: &mut TestAppContext) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let entitlement = aeris_market_providers::built_in_provider_presentations()
        .iter()
        .find(|descriptor| descriptor.id == "rithmic")
        .expect("Rithmic presentation")
        .selection_entitlement_id;
    let product = InstallProviderInstrument {
        provider: "rithmic".into(),
        session_generation: 1,
        selection_generation: 1,
        instrument_id: "instrument:rithmic:CME:MNQZ6".into(),
        provider_symbol: "MNQZ6".into(),
        display_symbol: "MNQZ6".into(),
        venue_id: "CME".into(),
        price_scale: 2,
        quantity_scale: 0,
        entitlement_id: entitlement.into(),
        ..InstallProviderInstrument::default()
    };
    let (mut harness, cx) = PaneHarness::open_with_product(
        WorkspaceSurfaceRestore::default(),
        false,
        product,
        ChartInterval::Minute1,
        cx,
    );
    harness.publish_snapshot(12, cx);
    let requests = harness.commands.take().expect("command receiver");
    requests.try_iter().for_each(drop);
    harness.pane.update(cx, |pane, cx| {
        pane.studies.push_deferred(deferred_sma_study());
        pane.poll_market_worker(cx);
        assert_eq!(pane.studies.deferred(), [] as [PendingRuntimeStudyState; 0]);
        assert_eq!(pane.studies.pending().len(), 1);
    });
    assert!(
        requests
            .try_iter()
            .any(|command| matches!(command, MarketWorkerCommand::RegisterStudy(_)))
    );
}

#[gpui::test]
fn pane_harness_unqueueable_deferred_study_reports_once_instead_of_every_poll(
    cx: &mut TestAppContext,
) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (mut harness, cx) = PaneHarness::open(cx);
    harness.publish_snapshot(12, cx);
    let requests = harness.commands.take().expect("command receiver");
    requests.try_iter().for_each(drop);
    let study_posts = std::rc::Rc::new(std::cell::Cell::new(0_usize));
    cx.update(|_, cx| {
        let study_posts = Rc::clone(&study_posts);
        cx.subscribe(&harness.pane, move |_, event: &PaneNoticeEvent, _| {
            if let PaneNoticeEvent::Post(notice) = event
                && notice.key.kind == "study"
            {
                study_posts.set(study_posts.get() + 1);
            }
        })
        .detach();
    });
    harness.pane.update(cx, |pane, cx| {
        pane.product
            .as_mut()
            .expect("product")
            .entitlement_id
            .clear();
        pane.studies.push_deferred(deferred_sma_study());
        for _ in 0..3 {
            pane.poll_market_worker(cx);
        }
        assert_eq!(pane.studies.deferred().len(), 1);
        assert!(pane.studies.pending().is_empty());
    });
    cx.run_until_parked();
    assert_eq!(study_posts.get(), 1);
    assert!(
        requests
            .try_iter()
            .all(|command| !matches!(command, MarketWorkerCommand::RegisterStudy(_)))
    );
}

#[gpui::test]
fn pane_harness_removed_volume_settings_renders_once_and_readd_clears(cx: &mut TestAppContext) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (mut harness, cx) = PaneHarness::open(cx);
    harness.publish_snapshot(12, cx);
    for _ in 0..2 {
        cx.update(|window, cx| {
            harness.pane.update(cx, |pane, cx| {
                pane.open_volume_dialog(window, cx);
                assert!(pane.volume_dialog().is_none());
            });
        });
    }
    cx.run_until_parked();
    cx.read(|cx| {
        let toaster = &harness.window.read(cx).toaster;
        assert_eq!(toaster.notices().len(), 1);
        assert_eq!(toaster.notices()[0].title, "Study unavailable");
        assert_eq!(
            toaster.live_notice_cards(toaster::ToastStack::of(&harness.pane)),
            1
        );
    });
    assert!(
        cx.debug_bounds("toast").is_some(),
        "settings failure rendered"
    );
    harness.pane.update(cx, |pane, cx| {
        assert!(pane.add_indicator(ChartIndicator::Volume, cx));
    });
    cx.update(|window, cx| {
        harness.pane.update(cx, |pane, cx| {
            pane.open_volume_dialog(window, cx);
            assert!(pane.volume_dialog().is_some());
        });
    });
    cx.run_until_parked();
    cx.read(|cx| assert_eq!(harness.window.read(cx).toaster.notices(), []));
}

fn connection_event(
    provider: String,
    generation: Option<u64>,
    state: aeris_market_runtime::ProviderConnectionState,
    epochs: &mut aeris_market_runtime::fence::EpochSequence<
        aeris_market_runtime::fence::ConsumerTag,
    >,
) -> PaneProjectionEvent {
    use aeris_market_runtime::fence::Fenced;
    PaneProjectionEvent::RuntimeProjection(aeris_desktop::market_worker::RuntimeProjection {
        event: Fenced {
            epoch: epochs.next(),
            value: aeris_market_runtime::MarketRuntimeEvent::ProviderState(
                aeris_market_runtime::ProviderState {
                    provider,
                    state,
                    generation: 1,
                    detail: Some("private-credential-sentinel".into()),
                    transport_rtt_nanos: generation.map(|_| 12_500_000),
                },
            ),
        },
        selection_generation: generation,
        received_unix_nanos: None,
        recovery_request_id: None,
    })
}

#[gpui::test]
fn pane_harness_fenced_provider_state_rejects_wrong_provider_and_retired_selection(
    cx: &mut TestAppContext,
) {
    use aeris_market_runtime::fence::{ConsumerTag, EpochSequence};
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (mut harness, cx) = PaneHarness::open(cx);
    harness.publish_snapshot(12, cx);
    let provider = cx.read(|cx| {
        let pane = harness.pane.read(cx);
        pane.product.as_ref().expect("product").provider.clone()
    });
    let mut epochs = EpochSequence::<ConsumerTag>::default();
    harness
        .publications
        .send(connection_event(
            "wrong-provider".into(),
            Some(1),
            aeris_market_runtime::ProviderConnectionState::Failed,
            &mut epochs,
        ))
        .expect("wrong provider");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
        assert_ne!(pane.chart_failure, Some(ChartFailure::WorkerStopped));
    });
    harness
        .publications
        .send(connection_event(
            provider.clone(),
            None,
            aeris_market_runtime::ProviderConnectionState::Failed,
            &mut epochs,
        ))
        .expect("missing selection metadata");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
        assert_ne!(pane.chart_failure, Some(ChartFailure::WorkerStopped));
    });
    harness
        .publications
        .send(connection_event(
            provider.clone(),
            Some(0),
            aeris_market_runtime::ProviderConnectionState::Failed,
            &mut epochs,
        ))
        .expect("retired provider state");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
        assert_ne!(pane.chart_failure, Some(ChartFailure::WorkerStopped));
    });
    harness
        .publications
        .send(connection_event(
            provider,
            Some(1),
            aeris_market_runtime::ProviderConnectionState::Online,
            &mut epochs,
        ))
        .expect("current provider state");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
        assert_eq!(pane.connection_state, Some(FeedConnectionState::Streaming));
        assert_eq!(pane.provider_transport_rtt_nanos, Some(12_500_000));
    });
}

#[gpui::test]
fn pane_harness_connection_rejects_pending_and_retired_selection(cx: &mut TestAppContext) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (mut harness, cx) = PaneHarness::open(cx);
    harness.publish_snapshot(12, cx);
    let sequence = harness
        .begin_interval_switch(ChartInterval::Minute5, cx)
        .expect("selection");
    let connection = |generation, state, rtt| PaneProjectionEvent::SessionStatus {
        generation,
        status: LocalSessionStatus::Connection {
            state,
            transport_rtt_nanos: rtt,
        },
    };
    let previous = cx.read(|cx| {
        let pane = harness.pane.read(cx);
        (pane.connection_state, pane.provider_transport_rtt_nanos)
    });
    harness
        .publications
        .send(connection(sequence, FeedConnectionState::Stopped, None))
        .expect("pending connection");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
        assert_eq!(
            (pane.connection_state, pane.provider_transport_rtt_nanos),
            previous
        );
        assert_ne!(pane.chart_failure, Some(ChartFailure::WorkerStopped));
    });
    harness
        .publications
        .send(PaneProjectionEvent::LocalCommandOutcome(
            LocalCommandOutcome::EngineSelection {
                sequence,
                succeeded: true,
            },
        ))
        .expect("marker");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
    });
    harness
        .publications
        .send(connection(1, FeedConnectionState::Stopped, None))
        .expect("retired connection");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
        assert_ne!(pane.chart_failure, Some(ChartFailure::WorkerStopped));
    });
    harness
        .publications
        .send(connection(
            sequence,
            FeedConnectionState::Streaming,
            Some(12_500_000),
        ))
        .expect("current connection");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
        assert_eq!(pane.connection_state, Some(FeedConnectionState::Streaming));
        assert_eq!(pane.provider_transport_rtt_nanos, Some(12_500_000));
    });
}

#[gpui::test]
fn pane_harness_repeated_connection_stop_has_one_redacted_notice_and_streaming_clears(
    cx: &mut TestAppContext,
) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (harness, cx) = PaneHarness::open(cx);
    for _ in 0..2 {
        harness
            .publications
            .send(PaneProjectionEvent::SessionStatus {
                generation: 1,
                status: LocalSessionStatus::Connection {
                    state: FeedConnectionState::Stopped,
                    transport_rtt_nanos: None,
                },
            })
            .expect("bounded mailbox accepts connection failure");
        harness.pane.update(cx, |pane, cx| {
            assert_eq!(pane.poll_market_worker(cx), 1);
        });
    }
    cx.run_until_parked();
    cx.read(|cx| {
        let pane = harness.pane.read(cx);
        assert_eq!(pane.chart_failure, Some(ChartFailure::WorkerStopped));
        let toaster = &harness.window.read(cx).toaster;
        assert_eq!(toaster.notices().len(), 1);
        assert_eq!(toaster.notices()[0].key.kind, "chart_state");
        assert!(
            !toaster.notices()[0]
                .detail
                .contains("private-credential-sentinel")
        );
        assert_eq!(
            toaster.live_notice_cards(toaster::ToastStack::of(&harness.pane)),
            1
        );
    });
    harness
        .publications
        .send(PaneProjectionEvent::SessionStatus {
            generation: 1,
            status: LocalSessionStatus::Connection {
                state: FeedConnectionState::Streaming,
                transport_rtt_nanos: None,
            },
        })
        .expect("bounded mailbox accepts connection recovery");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
        assert_eq!(pane.chart_failure, None);
        assert_eq!(pane.chart_state, ChartState::Loading);
    });
    cx.run_until_parked();
    cx.read(|cx| assert_eq!(harness.window.read(cx).toaster.notices(), []));
}

#[gpui::test]
fn pane_harness_repeated_series_dispatch_failure_has_one_notice_and_retry_clears(
    cx: &mut TestAppContext,
) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (harness, cx) = PaneHarness::open(cx);
    harness.pane.update(cx, |pane, _| {
        pane.product
            .as_mut()
            .expect("fixture product")
            .display_symbol = "private-credential-sentinel".into();
        for _ in 0..8 {
            pane.market_worker
                .try_set_order_book_detail(OrderBookDetail::Depth)
                .expect("fill bounded command queue");
        }
    });
    for _ in 0..2 {
        harness.pane.update(cx, |pane, cx| {
            assert!(!pane.select_interval(ChartInterval::Minute5, cx));
        });
    }
    cx.run_until_parked();
    cx.read(|cx| {
        let toaster = &harness.window.read(cx).toaster;
        assert_eq!(toaster.notices().len(), 1);
        assert_eq!(toaster.notices()[0].key.kind, "series_selection");
        assert_eq!(toaster.notices()[0].title, "Timeframe unavailable");
        assert!(
            !toaster.notices()[0]
                .detail
                .contains("private-credential-sentinel")
        );
        assert_eq!(
            toaster.live_notice_cards(toaster::ToastStack::of(&harness.pane)),
            1
        );
    });
    while harness
        .commands
        .as_ref()
        .expect("as_ref should be present")
        .try_recv()
        .is_ok()
    {}
    harness.pane.update(cx, |pane, cx| {
        assert!(pane.select_interval(ChartInterval::Minute5, cx));
    });
    cx.run_until_parked();
    cx.read(|cx| assert_eq!(harness.window.read(cx).toaster.notices(), []));
}

#[gpui::test]
fn pane_harness_trading_projection_failure_is_keyed_and_recovery_clears(cx: &mut TestAppContext) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (mut harness, cx) = PaneHarness::open(cx);
    harness.publish_snapshot(12, cx);
    for _ in 0..2 {
        harness.pane.update(cx, |pane, cx| {
            let chart = pane.chart.clone().expect("fixture chart");
            workspace_layout::refresh_chart_trading_projection(
                &chart,
                None,
                ChartHostOverlaySnapshot::default(),
                vec![(f64::NAN, "private-credential-sentinel".into())],
                cx,
            );
        });
    }
    cx.run_until_parked();
    cx.read(|cx| {
        let toaster = &harness.window.read(cx).toaster;
        assert_eq!(toaster.notices().len(), 1);
        assert_eq!(toaster.notices()[0].key.kind, "trading_projection");
        assert!(
            !toaster.notices()[0]
                .detail
                .contains("private-credential-sentinel")
        );
        assert_eq!(
            toaster.live_notice_cards(toaster::ToastStack::of(&harness.pane)),
            1
        );
    });
    harness.pane.update(cx, |pane, cx| {
        let chart = pane.chart.clone().expect("fixture chart");
        workspace_layout::refresh_chart_trading_projection(
            &chart,
            None,
            ChartHostOverlaySnapshot::default(),
            vec![],
            cx,
        );
    });
    cx.run_until_parked();
    cx.read(|cx| assert_eq!(harness.window.read(cx).toaster.notices(), []));
}

#[gpui::test]
fn pane_harness_catalog_failure_before_selection_does_not_fail_chart(cx: &mut TestAppContext) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (harness, cx) =
        PaneHarness::open_with_startup(WorkspaceSurfaceRestore::default(), false, true, cx);
    let initial_state = cx.read(|cx| harness.pane.read(cx).chart_state);
    for _ in 0..2 {
        harness
            .publications
            .send(PaneProjectionEvent::LocalFailure {
                scope: aeris_desktop::market_worker::LocalFailureScope::Catalog,
                message: "private-catalog-detail".into(),
            })
            .expect("catalog failure enters mailbox");
        harness.pane.update(cx, |pane, cx| {
            assert_eq!(pane.poll_market_worker(cx), 1);
        });
    }
    cx.run_until_parked();
    cx.read(|cx| {
        let pane = harness.pane.read(cx);
        assert_eq!(pane.chart_state, initial_state);
        assert_eq!(pane.chart_failure, None);
        let notices = harness.window.read(cx).toaster.notices();
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].title, "Symbol search unavailable");
        assert!(!notices[0].detail.contains("private-catalog-detail"));
    });
}

#[gpui::test]
fn pane_harness_fixture_futures_startup_waits_for_runtime_snapshot(cx: &mut TestAppContext) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (mut harness, cx) =
        PaneHarness::open_with_startup(WorkspaceSurfaceRestore::default(), false, true, cx);
    cx.read(|cx| {
        let pane = harness.pane.read(cx);
        assert_eq!(pane.chart_state, ChartState::Loading);
        assert!(pane.chart.is_none(), "no chart before the runtime replies");
        assert_eq!(
            pane.product.as_ref().expect("selected fixture").provider,
            "rithmic"
        );
    });
    harness.publish_snapshot(12, cx);
    cx.read(|cx| {
        let pane = harness.pane.read(cx);
        assert!(pane.chart.is_some(), "runtime snapshot installs the chart");
    });
}

#[gpui::test]
fn pane_harness_late_catalog_failure_cannot_fail_selected_chart(cx: &mut TestAppContext) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (mut harness, cx) = PaneHarness::open(cx);
    harness.publish_snapshot(12, cx);
    let chart = cx.read(|cx| harness.pane.read(cx).chart.clone().expect("ready chart"));
    harness
        .publications
        .send(PaneProjectionEvent::LocalFailure {
            scope: aeris_desktop::market_worker::LocalFailureScope::Catalog,
            message: "retired catalog failure".into(),
        })
        .expect("catalog failure enters mailbox");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
    });
    cx.run_until_parked();
    cx.read(|cx| {
        let pane = harness.pane.read(cx);
        assert_eq!(pane.chart_state, ChartState::Ready);
        assert_eq!(pane.chart_failure, None);
        assert_eq!(
            pane.chart.as_ref().map(Entity::entity_id),
            Some(chart.entity_id())
        );
        assert_eq!(harness.window.read(cx).toaster.notices().len(), 1);
    });
}

#[gpui::test]
fn pane_harness_endpoint_failure_is_selection_fenced(cx: &mut TestAppContext) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (mut harness, cx) = PaneHarness::open(cx);
    harness.publish_snapshot(12, cx);
    harness
        .publications
        .send(PaneProjectionEvent::LocalFailure {
            scope: aeris_desktop::market_worker::LocalFailureScope::Selection(2),
            message: "retired endpoint failed".into(),
        })
        .expect("retired failure");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
        assert_eq!(pane.chart_state, ChartState::Ready);
        assert_eq!(pane.chart_failure, None);
    });
    harness
        .publications
        .send(PaneProjectionEvent::LocalFailure {
            scope: aeris_desktop::market_worker::LocalFailureScope::Selection(1),
            message: "current endpoint failed".into(),
        })
        .expect("current failure");
    harness.pane.update(cx, |pane, cx| {
        assert_eq!(pane.poll_market_worker(cx), 1);
        assert_eq!(pane.chart_state, ChartState::Error);
        assert_eq!(pane.chart_failure, Some(ChartFailure::Market));
    });
}

#[gpui::test]
fn pane_harness_chart_failure_renders_one_redacted_notice_then_snapshot_clears(
    cx: &mut TestAppContext,
) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (mut harness, cx) = PaneHarness::open(cx);
    for _ in 0..2 {
        harness
            .publications
            .send(harness.fixture_readiness(
                1,
                aeris_market_runtime::SeriesLoadState::Failed,
                "private-credential-sentinel",
            ))
            .expect("bounded fixture mailbox accepts failure");
        harness.pane.update(cx, |pane, cx| {
            assert_eq!(pane.poll_market_worker(cx), 1);
        });
    }
    cx.run_until_parked();
    cx.read(|cx| {
        let pane = harness.pane.read(cx);
        assert_eq!(pane.chart_failure, Some(ChartFailure::Market));
        let notice = workspace_layout::pane_chart_notice(pane, cx).expect("error status");
        assert_eq!(
            notice.detail.as_deref(),
            Some(ChartFailure::Market.detail())
        );
        let toaster = &harness.window.read(cx).toaster;
        assert_eq!(toaster.notices().len(), 1);
        assert_eq!(toaster.notices()[0].title, "Chart unavailable");
        assert!(
            !toaster.notices()[0]
                .detail
                .contains("private-credential-sentinel")
        );
        assert_eq!(
            toaster.live_notice_cards(toaster::ToastStack::of(&harness.pane)),
            1
        );
    });
    assert!(cx.debug_bounds("toast").is_some(), "chart failure rendered");
    harness.publish_snapshot(12, cx);
    cx.run_until_parked();
    cx.read(|cx| {
        assert_eq!(harness.pane.read(cx).chart_failure, None);
        assert_eq!(harness.window.read(cx).toaster.notices(), []);
    });
}

#[gpui::test]
fn pane_harness_smoke_disconnected_fixture_renders_pane(cx: &mut TestAppContext) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (mut harness, cx) = PaneHarness::open(cx);
    cx.read(|cx| assert!(harness.pane.read(cx).chart.is_none()));
    harness.publish_snapshot(12, cx);
    cx.run_until_parked();
    cx.read(|cx| {
        let pane = harness.pane.read(cx);
        assert!(
            pane.chart.is_some(),
            "fixture snapshot creates the real chart"
        );
        assert_eq!(pane.chart_state, ChartState::Ready);
        assert_eq!(pane.provider_display_name.as_deref(), Some("Hyperliquid"));
    });
}

#[gpui::test]
fn pane_harness_off_viewport_working_order_line_paints_without_overflow(cx: &mut TestAppContext) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (mut harness, cx) = PaneHarness::open(cx);
    harness.publish_snapshot(12, cx);
    cx.run_until_parked();
    let chart = cx.read(|cx| {
        harness
            .pane
            .read(cx)
            .chart
            .clone()
            .expect("populated chart")
    });
    chart.update(cx, |chart, cx| {
        chart
            .set_trading_snapshot(ChartTradingSnapshot {
                orders: vec![ChartWorkingOrder {
                    id: ChartOrderId::new("distant-working-order").expect("order id"),
                    account_id: None,
                    pane_index: 0,
                    price_scale: ChartTradingPriceScale::Right,
                    side: ChartOrderSide::Sell,
                    kind: ChartOrderKind::Limit,
                    role: ChartOrderRole::Working,
                    status: ChartOrderStatus::Working,
                    price: 1.0e16,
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
                ..Default::default()
            })
            .expect("valid working order");
        cx.notify();
    });
    cx.run_until_parked();
    cx.read(|cx| {
        let chart = chart.read(cx);
        assert_eq!(chart.trading_snapshot().orders[0].price, 1.0e16);
        assert!(
            chart.rendered_viewport_size().0 > 0.0,
            "the real GPUI pane must paint the order"
        );
    });
}

#[gpui::test]
fn replacement_chart_requests_the_current_trading_projection(cx: &mut TestAppContext) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (mut harness, cx) = PaneHarness::open(cx);
    harness.publish_snapshot(12, cx);
    let previous = harness.pane.update(cx, |pane, _| {
        pane.trading_pnl.applied_selection = Some(workspace_layout::pane_trading_selection(pane));
        assert!(workspace_layout::trading_projection_current(pane));
        pane.chart.clone().expect("installed chart")
    });
    harness.reinstall_snapshot(12, cx);
    cx.read(|cx| {
        let pane = harness.pane.read(cx);
        let chart = pane.chart.as_ref().expect("replacement chart");
        assert_ne!(chart.entity_id(), previous.entity_id());
        assert!(
            !workspace_layout::trading_projection_current(pane),
            "an interval switch's replacement chart must receive the trading lines again"
        );
    });
}

fn bind_opaque_product(
    harness: &PaneHarness,
    descriptor: &aeris_market_runtime::InstrumentDescriptor,
    product: &InstallProviderInstrument,
    cx: &mut VisualTestContext,
) {
    harness
        .pane
        .update(cx, |pane, _| pane.product = Some(product.clone()));
    harness
        .publications
        .send(PaneProjectionEvent::LocalCommandOutcome(
            LocalCommandOutcome::BoundDescriptor {
                generation: 1,
                descriptor: Box::new(descriptor.clone()),
                provider_display_name: "Fixture Venue".into(),
            },
        ))
        .expect("bound descriptor");
    harness
        .publications
        .send(PaneProjectionEvent::LocalCommandOutcome(
            LocalCommandOutcome::SelectedInstrument {
                generation: 1,
                instrument: product.clone(),
            },
        ))
        .expect("selection");
    harness
        .pane
        .update(cx, |pane, cx| assert_eq!(pane.poll_market_worker(cx), 2));
}

#[gpui::test]
fn descriptor_labels_render_without_desktop_mapping(cx: &mut TestAppContext) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (mut harness, cx) = PaneHarness::open(cx);
    let descriptor = opaque_descriptor(&harness, cx);
    let product = descriptor.instrument.clone();
    bind_opaque_product(&harness, &descriptor, &product, cx);
    let route = FixtureSeries {
        series: aeris_market_data::BarSeriesKey {
            provider_id: product.provider.clone(),
            instrument_id: product.instrument_id.clone(),
            entitlement_id: product.entitlement_id.clone(),
            period: aeris_market_data::BarPeriod::time(60).expect("minute"),
            definition_version: 1,
        },
        provider_generation: product.session_generation,
        price_scale: descriptor.price_scale,
        quantity_scale: u8::try_from(product.quantity_scale).expect("quantity scale"),
    };
    let snapshot = harness
        .market
        .publish_runtime_snapshot(12, &route, 1, &harness.market_events)
        .expect("opaque snapshot");
    harness
        .publications
        .send(PaneProjectionEvent::RuntimeProjection(
            aeris_desktop::market_worker::RuntimeProjection {
                event: snapshot,
                received_unix_nanos: Some(301_000_000_000),
                recovery_request_id: None,
                selection_generation: None,
            },
        ))
        .expect("fixture publication");
    harness
        .pane
        .update(cx, |pane, cx| assert_eq!(pane.poll_market_worker(cx), 1));
    cx.run_until_parked();
    cx.read(|cx| {
        let pane = harness.pane.read(cx);
        assert_eq!(terminal_instrument_label(pane), "Fixture Symbol");
        assert_eq!(pane.provider_display_name.as_deref(), Some("Fixture Venue"));
        assert_eq!(
            pane.chart.as_ref().expect("chart").read(cx).legend_title(),
            "Fixture Symbol · 1m · Fixture Venue"
        );
    });
}

fn opaque_descriptor(
    harness: &PaneHarness,
    cx: &mut VisualTestContext,
) -> aeris_market_runtime::InstrumentDescriptor {
    let mut descriptor = cx.read(|cx| {
        harness
            .pane
            .read(cx)
            .descriptor
            .clone()
            .expect("fixture descriptor")
    });
    descriptor.instrument.provider = "fixture-provider".into();
    descriptor.instrument.instrument_id = "opaque-7a1f".into();
    descriptor.instrument.entitlement_id = "fixture-access".into();
    descriptor.entitlement_id = "fixture-access".into();
    descriptor.instrument.display_symbol = "outdated installed symbol".into();
    descriptor.display_symbol = "Fixture Symbol".into();
    descriptor.venue = "Fixture Exchange".into();
    descriptor.asset_class = aeris_instruments::InstrumentClass::Equity;
    descriptor.currency = Some("EUR".into());
    descriptor
}

#[gpui::test]
fn pane_harness_order_book_columns_and_highlights_survive_save_and_restore(
    cx: &mut TestAppContext,
) {
    use prost::Message as _;
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());

    let (harness, cx) = PaneHarness::open(cx);
    cx.read(|cx| {
        assert_eq!(
            harness.pane.read(cx).workspace_order_book_state(cx),
            None,
            "a pane that never changed its book persists nothing new"
        );
    });
    harness.pane.update(cx, |pane, cx| {
        pane.persistence.discard_dirty();
        pane.toggle_order_book_column(OrderBookColumn::Delta, cx);
        assert!(pane.persistence.is_dirty(), "a column choice is saved");
        pane.persistence.discard_dirty();
        pane.toggle_order_book_column(OrderBookColumn::Volume, cx);
        pane.cycle_order_book_imbalance_ratio(cx);
        pane.cycle_order_book_large_lots(cx);
        assert!(pane.persistence.is_dirty(), "a highlight choice is saved");
    });
    let saved = cx
        .read(|cx| harness.pane.read(cx).workspace_order_book_state(cx))
        .expect("changed choices persist");
    assert_eq!(
        saved,
        WorkspaceOrderBookState {
            chosen_columns: 0b11_1110,
            imbalance_ratio: 2,
            large_lot_quantity: 1,
        }
    );
    let decoded = WorkspaceOrderBookState::decode(saved.encode_to_vec().as_slice())
        .expect("order-book persistence decodes");
    let (reopened, cx) = PaneHarness::open_with_restore(
        WorkspaceSurfaceRestore {
            order_book: Some(decoded),
            ..WorkspaceSurfaceRestore::default()
        },
        cx,
    );
    cx.read(|cx| {
        let pane = reopened.pane.read(cx);
        let order_book = pane.order_book.read(cx);
        assert!(!order_book.columns().is_visible(OrderBookColumn::Delta));
        assert!(!order_book.columns().is_visible(OrderBookColumn::Volume));
        assert_eq!(order_book.highlights().imbalance_ratio(), Some(2));
        assert_eq!(order_book.highlights().large_lot_quantity(), Some(1));
        assert_eq!(pane.workspace_order_book_state(cx), Some(saved));
        assert!(
            !pane.persistence.is_dirty(),
            "applying the saved choices is not a change"
        );
    });
}

/// A pane showing a recording replay refuses chart orders before they reach an account,
/// and the workspace saves the instrument it showed before the replay, never the replay.
#[gpui::test]
fn pane_harness_recording_replay_refuses_orders_and_is_never_saved(cx: &mut TestAppContext) {
    let _cleanup = crate::desktop::tests::WindowCleanup(cx.clone());
    let (owner, root, _, _, instrument, _) =
        trading_store::real_owner_fill_fixture_for("hyperliquid");
    let subscription = owner.subscribe().expect("owner subscription");
    let mut product = aeris_desktop::test_support::fixture_public_crypto();
    product.instrument_id = instrument.as_str().into();
    let (harness, cx) = PaneHarness::open_trading(&owner, &subscription, product, 120, cx);
    cx.run_until_parked();
    harness.pane.update(cx, |pane, cx| {
        install_recording_without_prior_instrument(pane);

        let chart = pane.chart.clone().expect("chart");
        let intent = ChartTradingIntent {
            sequence: 7,
            action: ChartTradingIntentAction::ClosePosition,
            account_id: None,
            drawing_id: None,
            order_id: None,
            position_id: Some(
                aeris_chart_integration::ChartPositionId::new("position:replay")
                    .expect("position id"),
            ),
            pane_index: None,
            price_scale: None,
            side: None,
            kind: None,
            role: None,
            price: None,
            price_tick_index: None,
            stop_price: None,
            take_profit_price: None,
            stop_loss_price: None,
            quantity: None,
            bracket_id: None,
            oco_group_id: None,
            base_revision: 0,
        };
        dispatch_chart_trading_intent(chart, &intent, pane, cx);
        pane.refuse_recording_replay_order();
        let refusals = pane
            .lifecycle
            .trading_feedback()
            .take_request_results()
            .into_iter()
            .map(|(_, _, feedback)| (feedback.message, feedback.is_error))
            .collect::<Vec<_>>();
        let refused = (
            aeris_localization::tr!(aeris_localization::panels::RECORDING_REPLAY_NO_TRADING)
                .to_string(),
            true,
        );
        assert_eq!(refusals, [refused.clone(), refused]);
    });
    assert!(
        subscription
            .recv_timeout(Duration::from_millis(300))
            .is_none(),
        "no replay order reaches the trading owner"
    );
    owner
        .shutdown(aeris_desktop::test_support::TRADING_OWNER_TEST_SHUTDOWN)
        .expect("owner stopped");
    std::fs::remove_dir_all(root).expect("remove test root");
}

fn install_recording_without_prior_instrument(pane: &mut WorkspaceSurface) {
    let replay_provider = aeris_market_providers::published_provider_descriptors()
        .iter()
        .map(|descriptor| descriptor.id)
        .find(|id| aeris_market_runtime::is_recording_replay_provider(id))
        .expect("the replay source is registered");
    assert!(!pane.recording_replay_on());
    assert_eq!(pane.persisted_product().as_ref(), pane.product.as_ref());
    let mut replay = pane.product.clone().expect("live instrument");
    replay.provider = replay_provider.into();
    replay.instrument_id = "replay-fixture".into();
    pane.product = Some(replay);
    assert!(pane.recording_replay_on());
    assert_eq!(
        pane.persisted_product(),
        None,
        "a replay opened without an earlier instrument saves no instrument"
    );
}
