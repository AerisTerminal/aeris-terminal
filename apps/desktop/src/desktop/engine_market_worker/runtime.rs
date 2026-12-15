//! Runtime.

use super::{
    EndpointRecord, EndpointRole, FeedConnectionState, MarketRuntimeEvent, MarketService,
    MarketWorkerCommand, PaneProjectionEvent, WorkerEndpoint, complete_pending_recovery,
    initialize_catalog_endpoint, initialize_endpoint, mpsc, process_command,
};
use aeris_desktop::market_worker::{
    LocalSessionStatus, MarketProjectionSender, MarketWorkerSendError, verified_terms_supersede,
};
use aeris_observability::diagnostic;
use aeris_trading::market::MarketRoute;
use aeris_trading_runtime::clock::Clock;
use std::collections::BTreeMap;
use std::time::Duration;
use web_time::Instant;

#[cfg(not(target_family = "wasm"))]
pub(super) fn run_workers(
    market: &MarketService,
    client_id: u64,
    endpoints: &mut Vec<EndpointRecord>,
    additions: Option<mpsc::Receiver<EndpointRecord>>,
    trading: &aeris_trading_runtime::TradingService,
    clock: &dyn Clock,
) -> Result<(), String> {
    for record in endpoints.iter() {
        match record
            .endpoint
            .messages
            .send(PaneProjectionEvent::SessionStatus {
                generation: record.endpoint.active_generation,
                status: LocalSessionStatus::Connection {
                    state: FeedConnectionState::Discovering,
                    transport_rtt_nanos: None,
                },
            }) {
            Ok(()) | Err(MarketWorkerSendError::Disconnected) => {
                // The UI may have retired the pane before the worker attaches.
            }
            Err(MarketWorkerSendError::Full) => {
                diagnostic!("Aeris market connection status could not enter the pane mailbox");
            }
        }
    }
    market.attach(client_id)?;
    let owns_ticket_interest = additions.is_some();
    let result = run_attached_workers(market, client_id, endpoints, additions, trading, clock);
    if owns_ticket_interest && let Err(error) = trading.set_ticket_interest(Vec::new()) {
        diagnostic!("Aeris ticket quote interest could not be released: {error}");
    }
    for record in endpoints.iter_mut().filter(|record| record.endpoint.active) {
        retire_endpoint(market, client_id, &mut record.endpoint);
    }
    let detach_result = market.detach(client_id);
    result.and(detach_result)
}

#[cfg(target_family = "wasm")]
pub(super) async fn run_workers_web(
    market: &MarketService,
    client_id: u64,
    endpoints: &mut Vec<EndpointRecord>,
    mut additions: Option<mpsc::Receiver<EndpointRecord>>,
    trading: &aeris_trading_runtime::TradingService,
    clock: &dyn Clock,
) -> crate::desktop::DesktopOpResult {
    for record in endpoints.iter() {
        match record
            .endpoint
            .messages
            .send(PaneProjectionEvent::SessionStatus {
                generation: record.endpoint.active_generation,
                status: LocalSessionStatus::Connection {
                    state: FeedConnectionState::Discovering,
                    transport_rtt_nanos: None,
                },
            }) {
            Ok(()) | Err(MarketWorkerSendError::Disconnected) => {}
            Err(MarketWorkerSendError::Full) => {
                diagnostic!("Aeris market connection status could not enter the pane mailbox");
            }
        }
    }
    market.attach(client_id)?;
    let owns_ticket_interest = additions.is_some();
    for record in endpoints.iter_mut() {
        initialize_record(market, client_id, record)?;
    }
    let mut next_session_status_at = Instant::now();
    let mut ticket_routes = Vec::<MarketRoute>::new();
    let mut ticket_interest_dirty = true;
    let mut loop_result = Ok(());
    while additions.is_some() || endpoints.iter().any(|record| record.endpoint.active) {
        ticket_interest_dirty |= attach_additions(market, client_id, endpoints, &mut additions);
        for record in endpoints.iter_mut().filter(|record| record.endpoint.active) {
            let (commands, disconnected) = drain_command_batch(&record.endpoint.commands);
            for command in commands {
                if let Err(error) = process_command(market, client_id, record, command) {
                    report_failure(
                        &record.endpoint.messages,
                        record
                            .role
                            .demands_series()
                            .then_some(record.endpoint.active_generation),
                        error,
                    );
                }
            }
            if disconnected {
                retire_endpoint(market, client_id, &mut record.endpoint);
                ticket_interest_dirty = true;
            }
        }
        endpoints.retain(|record| record.endpoint.active);
        if owns_ticket_interest && ticket_interest_dirty {
            update_ticket_interest(endpoints, &mut ticket_routes, trading);
            ticket_interest_dirty = false;
        }
        let session_tick_due = Instant::now() >= next_session_status_at;
        publish_session_statuses(endpoints, session_tick_due, clock);
        if session_tick_due {
            next_session_status_at = Instant::now() + Duration::from_secs(60);
        }
        match drain_market_events(market, client_id, endpoints, next_session_status_at, clock) {
            Ok(changed) => ticket_interest_dirty |= changed,
            Err(error) => {
                loop_result = Err(error);
                break;
            }
        }
        if owns_ticket_interest && ticket_interest_dirty {
            update_ticket_interest(endpoints, &mut ticket_routes, trading);
            ticket_interest_dirty = false;
        }
        aeris_platform_runtime::sleep_ms(16).await;
    }
    if owns_ticket_interest && let Err(error) = trading.set_ticket_interest(Vec::new()) {
        diagnostic!("Aeris ticket quote interest could not be released: {error}");
    }
    for record in endpoints.iter_mut().filter(|record| record.endpoint.active) {
        retire_endpoint(market, client_id, &mut record.endpoint);
    }
    let detach_result = market.detach(client_id);
    loop_result.and(detach_result)
}

fn attach_additions(
    market: &MarketService,
    client_id: u64,
    endpoints: &mut Vec<EndpointRecord>,
    additions: &mut Option<mpsc::Receiver<EndpointRecord>>,
) -> bool {
    let mut added = false;
    if let Some(receiver) = additions.as_ref() {
        loop {
            match receiver.try_recv() {
                Ok(mut record) => match initialize_record(market, client_id, &mut record) {
                    Ok(()) => {
                        endpoints.push(record);
                        added = true;
                    }
                    Err(error) => {
                        report_failure(
                            &record.endpoint.messages,
                            record
                                .role
                                .demands_series()
                                .then_some(record.endpoint.active_generation),
                            error,
                        );
                        retire_endpoint(market, client_id, &mut record.endpoint);
                    }
                },
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    *additions = None;
                    break;
                }
            }
        }
    }
    added
}

#[cfg(not(target_family = "wasm"))]
fn run_attached_workers(
    market: &MarketService,
    client_id: u64,
    endpoints: &mut Vec<EndpointRecord>,
    additions: Option<mpsc::Receiver<EndpointRecord>>,
    trading: &aeris_trading_runtime::TradingService,
    clock: &dyn Clock,
) -> Result<(), String> {
    for record in endpoints.iter_mut() {
        initialize_record(market, client_id, record)?;
    }

    // The workspace group owns tickets; standalone catalog clients must not
    // replace its interest set with an empty one.
    let owns_ticket_interest = additions.is_some();
    let mut additions = additions;
    let mut next_session_status_at = Instant::now();
    let mut ticket_routes = Vec::<MarketRoute>::new();
    let mut ticket_interest_dirty = true;
    while additions.is_some() || endpoints.iter().any(|record| record.endpoint.active) {
        ticket_interest_dirty |= attach_additions(market, client_id, endpoints, &mut additions);
        for record in endpoints.iter_mut().filter(|record| record.endpoint.active) {
            let (commands, disconnected) = drain_command_batch(&record.endpoint.commands);
            for command in commands {
                if let Err(error) = process_command(market, client_id, record, command) {
                    report_failure(
                        &record.endpoint.messages,
                        record
                            .role
                            .demands_series()
                            .then_some(record.endpoint.active_generation),
                        error,
                    );
                }
            }
            if disconnected {
                retire_endpoint(market, client_id, &mut record.endpoint);
                ticket_interest_dirty = true;
            }
        }
        endpoints.retain(|record| record.endpoint.active);
        if owns_ticket_interest && ticket_interest_dirty {
            update_ticket_interest(endpoints, &mut ticket_routes, trading);
            ticket_interest_dirty = false;
        }
        let session_tick_due = Instant::now() >= next_session_status_at;
        publish_session_statuses(endpoints, session_tick_due, clock);
        if session_tick_due {
            next_session_status_at = Instant::now() + Duration::from_secs(60);
        }
        ticket_interest_dirty |=
            drain_market_events(market, client_id, endpoints, next_session_status_at, clock)?;
        if owns_ticket_interest && ticket_interest_dirty {
            update_ticket_interest(endpoints, &mut ticket_routes, trading);
            ticket_interest_dirty = false;
        }
    }
    Ok(())
}

fn drain_market_events(
    market: &MarketService,
    client_id: u64,
    endpoints: &mut [EndpointRecord],
    next_session_status_at: Instant,
    clock: &dyn Clock,
) -> Result<bool, String> {
    let consumer_budgets = endpoints
        .iter()
        .filter(|record| record.endpoint.active)
        .filter_map(|record| {
            let (queued, capacity) = record.endpoint.messages.occupancy();
            let available = capacity.saturating_sub(queued);
            (available > 0).then_some((record.endpoint.consumer_id, available))
        })
        .collect::<Vec<_>>();
    if consumer_budgets.is_empty() {
        #[cfg(not(target_family = "wasm"))]
        let _ready = market.wait_for_events(
            client_id,
            next_session_status_at.saturating_duration_since(Instant::now()),
        );
        #[cfg(target_family = "wasm")]
        drop(next_session_status_at);
        return Ok(false);
    }
    let events = market
        .drain_events(client_id, &consumer_budgets)
        .inspect_err(|error| {
            report_runtime_failure(endpoints, error);
        })?;
    let empty = events.is_empty();
    let mut changed = false;
    for event in events {
        let consumer_id = event.0;
        match apply_received_event(market, client_id, event, endpoints, clock) {
            Ok(selection_changed) => changed |= selection_changed,
            Err(error) if consumer_id == 0 => {
                report_runtime_failure(endpoints, &error);
                return Err(error);
            }
            // One pane's rejected event fails only that pane; the other panes
            // share this worker and keep their healthy series.
            Err(error) => report_consumer_failure(endpoints, consumer_id, error),
        }
    }
    #[cfg(not(target_family = "wasm"))]
    if empty {
        let _ready = market.wait_for_events(
            client_id,
            next_session_status_at.saturating_duration_since(Instant::now()),
        );
    }
    #[cfg(target_family = "wasm")]
    drop((empty, next_session_status_at));
    Ok(changed)
}

fn update_ticket_interest(
    endpoints: &[EndpointRecord],
    published: &mut Vec<MarketRoute>,
    trading: &aeris_trading_runtime::TradingService,
) {
    let mut routes = BTreeMap::new();
    for record in endpoints
        .iter()
        .filter(|record| record.endpoint.active && record.role == EndpointRole::Market)
    {
        if let Ok(terms) =
            aeris_market_runtime::market_service::instrument_terms_from_install(&record.product)
        {
            routes.insert(terms.route.instrument_id.clone(), terms.route);
        }
    }
    // Only 64 tickets can hold quote leases; orders and positions retain their
    // independent owner demand even when more panes are open.
    if routes.len() > 64 {
        diagnostic!(
            "Aeris ticket quote interest omitted {} instruments above the 64-route limit",
            routes.len() - 64
        );
    }
    let desired = routes.into_values().take(64).collect::<Vec<_>>();
    if *published == desired {
        return;
    }
    if let Err(error) = trading.set_ticket_interest(desired.clone()) {
        diagnostic!("Aeris ticket quote interest could not be updated: {error}");
    } else {
        *published = desired;
    }
}

/// Sends each chart its market session status when its product changed since the last
/// send, and on every `tick_due` so phase boundaries are crossed.
fn publish_session_statuses(endpoints: &mut [EndpointRecord], tick_due: bool, clock: &dyn Clock) {
    let mut now = None;
    for record in endpoints
        .iter_mut()
        .filter(|record| record.endpoint.active && record.role.demands_series())
    {
        if !tick_due
            && !session_status_stale(
                record.session_status_sent.as_deref(),
                &record.product.instrument_id,
            )
        {
            continue;
        }
        let now = *now.get_or_insert_with(|| clock.wall_unix_nanos());
        let status = MarketService::market_session_status(&record.product, now);
        match record
            .endpoint
            .messages
            .send(PaneProjectionEvent::SessionStatus {
                generation: record.endpoint.active_generation,
                status: LocalSessionStatus::MarketSession(status),
            }) {
            Ok(()) => {
                record.session_status_sent = Some(record.product.instrument_id.clone());
            }
            Err(error) => {
                // Keep the last acknowledged instrument so a full mailbox retries
                // on the next worker iteration without waiting for the minute tick.
                diagnostic!("Aeris market session status was not delivered: {error}");
            }
        }
    }
}

fn session_status_stale(sent: Option<&str>, instrument_id: &str) -> bool {
    sent != Some(instrument_id)
}

/// Coalesces only adjacent latest-value commands. A click is a barrier, so a
/// viewport or alert update queued after it never overtakes that click.
fn drain_command_batch(
    commands: &mpsc::Receiver<MarketWorkerCommand>,
) -> (Vec<MarketWorkerCommand>, bool) {
    let mut batch = Vec::with_capacity(super::COMMAND_CAPACITY);
    let mut disconnected = false;
    for _ in 0..super::COMMAND_CAPACITY {
        match commands.try_recv() {
            Ok(command) => {
                if let Some(previous) = batch.last_mut()
                    && coalesces(previous, &command)
                {
                    *previous = command;
                    continue;
                }
                batch.push(command);
            }
            Err(mpsc::TryRecvError::Empty) => break,
            Err(mpsc::TryRecvError::Disconnected) => {
                disconnected = true;
                break;
            }
        }
    }
    (batch, disconnected)
}

fn coalesces(previous: &MarketWorkerCommand, next: &MarketWorkerCommand) -> bool {
    match (previous, next) {
        (MarketWorkerCommand::ChartViewport(first), MarketWorkerCommand::ChartViewport(second)) => {
            first.selection_generation == second.selection_generation
        }
        (MarketWorkerCommand::OrderBook(_), MarketWorkerCommand::OrderBook(_))
        | (MarketWorkerCommand::ResourceClass(_), MarketWorkerCommand::ResourceClass(_))
        | (
            MarketWorkerCommand::ReplacePriceAlerts { .. },
            MarketWorkerCommand::ReplacePriceAlerts { .. },
        ) => true,
        _ => false,
    }
}

/// A disconnected in-process runtime is a real terminal failure. Provider
/// reconnects are handled inside the runtime and never arrive through this path.
fn report_runtime_failure(endpoints: &[EndpointRecord], error: &str) {
    for record in endpoints.iter().filter(|record| record.endpoint.active) {
        report_failure(
            &record.endpoint.messages,
            record
                .role
                .demands_series()
                .then_some(record.endpoint.active_generation),
            error.to_string(),
        );
    }
}

fn report_consumer_failure(endpoints: &[EndpointRecord], consumer_id: u64, error: String) {
    diagnostic!("Aeris market pane {consumer_id} event was rejected: {error}");
    if let Some(record) = endpoints
        .iter()
        .find(|record| record.endpoint.active && record.endpoint.consumer_id == consumer_id)
    {
        report_failure(
            &record.endpoint.messages,
            record
                .role
                .demands_series()
                .then_some(record.endpoint.active_generation),
            error,
        );
    }
}

pub(super) fn report_failure(
    messages: &MarketProjectionSender,
    generation: Option<u64>,
    message: String,
) {
    let publication = match generation {
        Some(generation) => PaneProjectionEvent::LocalFailure {
            scope: aeris_desktop::market_worker::LocalFailureScope::Selection(generation),
            message,
        },
        None => PaneProjectionEvent::LocalFailure {
            scope: aeris_desktop::market_worker::LocalFailureScope::Catalog,
            message,
        },
    };
    match messages.send(publication) {
        Ok(()) | Err(MarketWorkerSendError::Disconnected) => {
            // The receiver has gone away during pane retirement.
        }
        Err(MarketWorkerSendError::Full) => {
            // A control publication should fit the reserved mailbox capacity.
            diagnostic!("Aeris market chart state could not enter the pane mailbox");
        }
    }
}

fn initialize_record(
    market: &MarketService,
    client_id: u64,
    record: &mut EndpointRecord,
) -> Result<(), String> {
    match record.role {
        EndpointRole::Market | EndpointRole::Summary => {
            initialize_endpoint(market, client_id, record)
        }
        EndpointRole::Catalog => {
            initialize_catalog_endpoint(market, client_id, record.workspace_id, &record.endpoint)
        }
    }
}

fn is_pane_publication(event: &MarketRuntimeEvent) -> bool {
    is_series_status(event)
        || is_bar_publication(event)
        || matches!(event, MarketRuntimeEvent::OrderBookSnapshot(_))
        || matches!(
            event,
            MarketRuntimeEvent::TradeTapeUpdate(_)
                | MarketRuntimeEvent::StudyOutputSnapshot(_)
                | MarketRuntimeEvent::StudyOutputsInvalidated(_)
                | MarketRuntimeEvent::StudyRemoved(_)
                | MarketRuntimeEvent::StudyStyleOverlay(_)
                | MarketRuntimeEvent::StudySceneDelta(_)
                | MarketRuntimeEvent::StudyAlertTriggered(_)
                | MarketRuntimeEvent::PriceAlertTriggered(_)
                | MarketRuntimeEvent::ProviderState(_)
        )
}

/// Applies one event drained directly from the runtime-owned consumer outbox.
fn apply_received_event(
    market: &MarketService,
    client_id: u64,
    (consumer_id, event): (u64, aeris_market_runtime::MarketConsumerEvent),
    endpoints: &mut [EndpointRecord],
    clock: &dyn Clock,
) -> Result<bool, String> {
    if consumer_id == 0 {
        let MarketRuntimeEvent::Fault(fault) = event.value else {
            return Err("engine pushed an unrouted market message".to_string());
        };
        report_runtime_failure(endpoints, &fault.redacted_detail);
        return Ok(false);
    }
    let Some(record) = endpoints
        .iter_mut()
        .find(|record| record.endpoint.active && record.endpoint.consumer_id == consumer_id)
    else {
        return Ok(false);
    };
    if let MarketRuntimeEvent::SelectionOutcome(outcome) = event.value {
        adopt_selection_outcome(market, client_id, record, outcome)?;
        return Ok(true);
    }
    let generation = record
        .role
        .demands_series()
        .then_some(record.endpoint.active_generation);
    if is_catalog_event(&event.value) {
        return Ok(deliver_provider_catalog_event(record, event));
    }
    let endpoint = &mut record.endpoint;
    // A catalog consumer owns no series, so any other event is not addressed to its presentation.
    if record.role == EndpointRole::Catalog {
        return Ok(false);
    }
    if let MarketRuntimeEvent::ProviderState(state) = &event.value
        && (record.selection.is_initial_pending() || state.provider != record.product.provider)
    {
        // A pane still awaiting initial selection has not bound `self.product` yet,
        // and another provider's state belongs to a pending switch. Replay it after binding.
        record.selection.buffer_provider_state(event);
        return Ok(false);
    }
    if complete_pending_recovery(
        &event,
        record.descriptor.as_ref(),
        endpoint,
        clock.wall_unix_nanos(),
    )? {
        return Ok(false);
    }
    if is_pane_publication(&event.value) {
        deliver_fenced_pane_event(
            endpoint,
            &record.product.provider,
            event,
            clock.wall_unix_nanos(),
        )?;
        return Ok(false);
    }
    let failure = match event.value {
        MarketRuntimeEvent::Fault(fault) => fault.redacted_detail,
        _ => "engine returned an unexpected pushed market event".into(),
    };
    report_failure(&endpoint.messages, generation, failure);
    Ok(false)
}

/// Delivers one provider catalog result to its pane and reports whether the
/// worker's selected product changed.
pub(super) fn deliver_provider_catalog_event(
    record: &mut EndpointRecord,
    event: aeris_market_runtime::MarketConsumerEvent,
) -> bool {
    let mut changed = false;
    if let MarketRuntimeEvent::ProviderInstrumentSelection(selection) = &event.value
        && record.role.demands_series()
        && verified_terms_supersede(&record.product, &selection.instrument)
    {
        // Verified Terms supersede the provisional selected descriptor, not
        // a different pane selection. Ticket demand uses the same identity.
        record.product = selection.instrument.clone();
        record.descriptor =
            super::refreshed_descriptor(&selection.instrument, record.descriptor.take());
        // The verified terms may change the calendar without changing the
        // instrument ID. Retry through the single session-status publisher
        // after this catalog reply, including when its mailbox was full.
        record.session_status_sent = None;
        changed = true;
    }
    let endpoint = &record.endpoint;
    match endpoint
        .messages
        .send(PaneProjectionEvent::RuntimeProjection(
            aeris_desktop::market_worker::RuntimeProjection::event(event),
        )) {
        Ok(()) => changed,
        // A released pane cannot receive this catalog result; its command
        // channel closure retires the runtime consumer.
        Err(MarketWorkerSendError::Disconnected) => false,
        Err(MarketWorkerSendError::Full) => {
            // This result is lost and the pane's next search or selection
            // supersedes it; one pane's backlog must not stop the workspace
            // market worker.
            diagnostic!("Aeris market catalog result could not enter the pane mailbox");
            changed
        }
    }
}

fn is_catalog_event(event: &MarketRuntimeEvent) -> bool {
    matches!(
        event,
        MarketRuntimeEvent::CatalogReady { .. }
            | MarketRuntimeEvent::ProviderInstrumentSearchResult(_)
            | MarketRuntimeEvent::ProviderInstrumentSelection(_)
            | MarketRuntimeEvent::ProviderCatalogRejected { .. }
            | MarketRuntimeEvent::ProviderMarketScreen(_)
            | MarketRuntimeEvent::ProviderMarketScreenRejected(_)
            | MarketRuntimeEvent::ProviderMarketScan(_)
            | MarketRuntimeEvent::ProviderMarketScanRejected(_)
    )
}

fn deliver_fenced_pane_event(
    endpoint: &WorkerEndpoint,
    expected_provider: &str,
    event: aeris_market_runtime::MarketConsumerEvent,
    received_unix_nanos: i64,
) -> Result<(), String> {
    match &event.value {
        MarketRuntimeEvent::SeriesState(_) | MarketRuntimeEvent::DemandError(_) => {
            deliver_runtime_series_event(endpoint, event)
        }
        MarketRuntimeEvent::SeriesSnapshot(_) | MarketRuntimeEvent::SeriesUpdate(_) => {
            deliver_runtime_series_publication(endpoint, event, received_unix_nanos)
        }
        MarketRuntimeEvent::OrderBookSnapshot(_) => deliver_runtime_order_book(endpoint, event),
        MarketRuntimeEvent::TradeTapeUpdate(_) => deliver_runtime_trade_tape(endpoint, event),
        MarketRuntimeEvent::StudyOutputSnapshot(_)
        | MarketRuntimeEvent::StudyOutputsInvalidated(_)
        | MarketRuntimeEvent::StudyRemoved(_)
        | MarketRuntimeEvent::StudyStyleOverlay(_)
        | MarketRuntimeEvent::StudySceneDelta(_)
        | MarketRuntimeEvent::StudyAlertTriggered(_) => deliver_runtime_study(endpoint, event),
        MarketRuntimeEvent::PriceAlertTriggered(_) => deliver_runtime_price_alert(endpoint, event),
        MarketRuntimeEvent::ProviderState(_) => {
            deliver_runtime_provider_state(endpoint, expected_provider, event)
        }
        _ => Err("unexpected fenced pane event".into()),
    }
}

pub(super) fn deliver_runtime_provider_state(
    endpoint: &WorkerEndpoint,
    expected_provider: &str,
    event: aeris_market_runtime::MarketConsumerEvent,
) -> Result<(), String> {
    let MarketRuntimeEvent::ProviderState(state) = &event.value else {
        return Err("unexpected runtime provider state".into());
    };
    if state.provider != expected_provider {
        return Err("engine provider state identity mismatched".into());
    }
    endpoint
        .messages
        .send(PaneProjectionEvent::RuntimeProjection(
            aeris_desktop::market_worker::RuntimeProjection::selection(
                event,
                endpoint.active_generation,
            ),
        ))
        .map_err(|error| error.to_string())
}

fn deliver_runtime_price_alert(
    endpoint: &WorkerEndpoint,
    event: aeris_market_runtime::MarketConsumerEvent,
) -> Result<(), String> {
    deliver_runtime_price_alert_with_notification(
        endpoint,
        event,
        super::publications::dispatch_native_price_alert,
    )
}

fn deliver_runtime_price_alert_with_notification(
    endpoint: &WorkerEndpoint,
    event: aeris_market_runtime::MarketConsumerEvent,
    notify: impl FnOnce(&super::MarketPriceAlertTrigger),
) -> Result<(), String> {
    let MarketRuntimeEvent::PriceAlertTriggered(trigger) = &event.value else {
        return Err("unexpected runtime price-alert event".into());
    };
    if trigger.consumer_id.0.get() != endpoint.consumer_id {
        return Err("engine price-alert identity mismatched".into());
    }
    // A price alert is consumer-scoped, not bound to the pane's current chart
    // selection. Keep its runtime envelope and let the pane match its alert ID.
    notify(trigger);
    endpoint
        .messages
        .send(PaneProjectionEvent::RuntimeProjection(
            aeris_desktop::market_worker::RuntimeProjection::event(event),
        ))
        .map_err(|error| error.to_string())
}

fn is_series_status(event: &MarketRuntimeEvent) -> bool {
    matches!(
        event,
        MarketRuntimeEvent::SeriesState(_) | MarketRuntimeEvent::DemandError(_)
    )
}

fn is_bar_publication(event: &MarketRuntimeEvent) -> bool {
    matches!(
        event,
        MarketRuntimeEvent::SeriesSnapshot(_) | MarketRuntimeEvent::SeriesUpdate(_)
    )
}

pub(super) fn deliver_runtime_series_publication(
    endpoint: &WorkerEndpoint,
    event: aeris_market_runtime::MarketConsumerEvent,
    received_unix_nanos: i64,
) -> Result<(), String> {
    let (consumer_id, generation) = match &event.value {
        MarketRuntimeEvent::SeriesSnapshot(snapshot) => (snapshot.consumer_id, snapshot.generation),
        MarketRuntimeEvent::SeriesUpdate(update) => (update.consumer_id, update.generation),
        _ => return Err("unexpected runtime bar event".into()),
    };
    if consumer_id.0.get() != endpoint.consumer_id {
        return Err("engine realtime bar consumer mismatched".into());
    }
    if generation.0.get() < endpoint.active_generation {
        return Ok(());
    }
    if generation.0.get() > endpoint.active_generation {
        return Err("engine realtime bar generation advanced unexpectedly".into());
    }
    endpoint
        .messages
        .send(PaneProjectionEvent::RuntimeProjection(
            aeris_desktop::market_worker::RuntimeProjection::series(
                event,
                received_unix_nanos,
                None,
            ),
        ))
        .map_err(|error| error.to_string())
}

pub(super) fn deliver_runtime_order_book(
    endpoint: &WorkerEndpoint,
    event: aeris_market_runtime::MarketConsumerEvent,
) -> Result<(), String> {
    let MarketRuntimeEvent::OrderBookSnapshot(snapshot) = &event.value else {
        return Err("unexpected runtime order-book event".into());
    };
    if snapshot.consumer_id.0.get() != endpoint.consumer_id {
        return Err("engine order-book consumer mismatched".into());
    }
    if snapshot.generation.0.get() < endpoint.active_generation {
        return Ok(());
    }
    if snapshot.generation.0.get() > endpoint.active_generation {
        return Err("engine order-book generation advanced unexpectedly".into());
    }
    endpoint
        .messages
        .send(PaneProjectionEvent::RuntimeProjection(
            aeris_desktop::market_worker::RuntimeProjection::event(event),
        ))
        .map_err(|error| error.to_string())
}

pub(super) fn deliver_runtime_trade_tape(
    endpoint: &WorkerEndpoint,
    event: aeris_market_runtime::MarketConsumerEvent,
) -> Result<(), String> {
    let MarketRuntimeEvent::TradeTapeUpdate(update) = &event.value else {
        return Err("unexpected runtime trade-tape event".into());
    };
    if update.consumer_id.0.get() != endpoint.consumer_id {
        return Err("engine trade-tape consumer mismatched".into());
    }
    if update.generation.0.get() < endpoint.active_generation {
        return Ok(());
    }
    if update.generation.0.get() > endpoint.active_generation {
        return Err("engine trade-tape generation advanced unexpectedly".into());
    }
    endpoint
        .messages
        .send(PaneProjectionEvent::RuntimeProjection(
            aeris_desktop::market_worker::RuntimeProjection::event(event),
        ))
        .map_err(|error| error.to_string())
}

pub(super) fn deliver_runtime_study(
    endpoint: &WorkerEndpoint,
    event: aeris_market_runtime::MarketConsumerEvent,
) -> Result<(), String> {
    let (consumer_id, generation) = match &event.value {
        MarketRuntimeEvent::StudyOutputSnapshot(snapshot) => {
            (snapshot.consumer_id, snapshot.generation)
        }
        MarketRuntimeEvent::StudyOutputsInvalidated(invalidated) => {
            (invalidated.consumer_id, invalidated.generation)
        }
        MarketRuntimeEvent::StudyRemoved(removed) => (removed.consumer_id, removed.generation),
        MarketRuntimeEvent::StudyStyleOverlay(overlay) => (overlay.consumer_id, overlay.generation),
        MarketRuntimeEvent::StudySceneDelta(delta) => (delta.consumer_id, delta.generation),
        MarketRuntimeEvent::StudyAlertTriggered(alert) => (alert.consumer_id, alert.generation),
        _ => return Err("unexpected runtime study event".into()),
    };
    if consumer_id.0.get() != endpoint.consumer_id {
        return Err("engine study consumer mismatched".into());
    }
    if let Some(generation) = generation {
        if generation.0.get() < endpoint.active_generation {
            return Ok(());
        }
        if generation.0.get() > endpoint.active_generation {
            return Err("engine study generation advanced unexpectedly".into());
        }
    }
    endpoint
        .messages
        .send(PaneProjectionEvent::RuntimeProjection(
            aeris_desktop::market_worker::RuntimeProjection::event(event),
        ))
        .map_err(|error| error.to_string())
}

pub(super) fn deliver_runtime_series_event(
    endpoint: &WorkerEndpoint,
    event: aeris_market_runtime::MarketConsumerEvent,
) -> Result<(), String> {
    match &event.value {
        MarketRuntimeEvent::SeriesState(_) => deliver_runtime_series_state(endpoint, event),
        MarketRuntimeEvent::DemandError(_) => deliver_runtime_demand_error(endpoint, event),
        _ => Err("unexpected runtime series event".into()),
    }
}

fn deliver_runtime_series_state(
    endpoint: &WorkerEndpoint,
    event: aeris_market_runtime::MarketConsumerEvent,
) -> Result<(), String> {
    let MarketRuntimeEvent::SeriesState(state) = &event.value else {
        return Err("unexpected runtime readiness event".into());
    };
    let error = if state.consumer_id.0.get() != endpoint.consumer_id {
        Some("engine realtime state identity mismatched")
    } else if state.generation.0.get() > endpoint.active_generation {
        Some("engine realtime state generation advanced unexpectedly")
    } else {
        None
    };
    if let Some(error) = error {
        report_failure(
            &endpoint.messages,
            Some(endpoint.active_generation),
            error.into(),
        );
    } else if state.generation.0.get() == endpoint.active_generation {
        endpoint
            .messages
            .send(PaneProjectionEvent::RuntimeProjection(
                aeris_desktop::market_worker::RuntimeProjection::event(event),
            ))
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

fn deliver_runtime_demand_error(
    endpoint: &WorkerEndpoint,
    event: aeris_market_runtime::MarketConsumerEvent,
) -> Result<(), String> {
    let MarketRuntimeEvent::DemandError(error) = &event.value else {
        return Err("unexpected runtime demand error".into());
    };
    if error.consumer_id.0.get() != endpoint.consumer_id {
        return Err("engine demand-error consumer mismatched".into());
    }
    if error.generation.0.get() < endpoint.active_generation {
        return Ok(());
    }
    if error.generation.0.get() > endpoint.active_generation {
        return Err("engine demand-error generation advanced unexpectedly".into());
    }
    endpoint
        .messages
        .send(PaneProjectionEvent::RuntimeProjection(
            aeris_desktop::market_worker::RuntimeProjection::event(event),
        ))
        .map_err(|error| error.to_string())
}

/// Applies a selection reply, then gives an adopted selection the order-book detail the
/// pane requested while it was still resolving.
fn adopt_selection_outcome(
    market: &MarketService,
    client_id: u64,
    record: &mut EndpointRecord,
    outcome: aeris_market_runtime::SelectionOutcome,
) -> Result<(), String> {
    let (adopted, buffered_provider_state) = apply_selection_outcome(record, outcome)?;
    if let Some(event) = buffered_provider_state
        && matches!(&event.value, MarketRuntimeEvent::ProviderState(state) if state.provider == record.product.provider)
    {
        deliver_runtime_provider_state(&record.endpoint, &record.product.provider, event)?;
    }
    if adopted
        && let Err(error) =
            super::selection_commands::apply_order_book_detail(market, client_id, record)
    {
        report_failure(
            &record.endpoint.messages,
            Some(record.endpoint.active_generation),
            error,
        );
    }
    Ok(())
}

fn selection_matches_request(record: &EndpointRecord, generation: u64) -> bool {
    match &record.selection {
        super::SelectionState::Settled => false,
        super::SelectionState::AwaitingInitial { .. } => {
            record.endpoint.active_generation == generation
        }
        super::SelectionState::Replacing { sequence, .. } => *sequence == generation,
    }
}

fn selection_terms_match(
    record: &EndpointRecord,
    descriptor: &aeris_market_runtime::InstrumentDescriptor,
    series: &aeris_market_runtime::ResolvedSeries,
) -> bool {
    let selected = &descriptor.instrument;
    let requested_interval = record.selection.requested_interval(record.interval);
    descriptor.entitlement_id == selected.entitlement_id
        && series.key.provider_id == selected.provider
        && series.key.instrument_id == selected.instrument_id
        && series.key.entitlement_id == selected.entitlement_id
        && series.interval == requested_interval
        && series.key.period == series.cadence
}

fn report_startup_failure(
    record: &EndpointRecord,
    generation: u64,
    error: &aeris_market_runtime::SelectionError,
) {
    diagnostic!(
        "Aeris pane_startup pane_id={} consumer_id={} generation={} stage=selection_failed error={error:?}",
        record.workspace_id,
        record.endpoint.consumer_id,
        generation
    );
    report_failure(
        &record.endpoint.messages,
        Some(generation),
        "Market history could not start. Try again.".to_string(),
    );
}

pub(super) fn apply_selection_outcome(
    record: &mut EndpointRecord,
    outcome: aeris_market_runtime::SelectionOutcome,
) -> Result<(bool, Option<aeris_market_runtime::MarketConsumerEvent>), String> {
    use aeris_desktop::market_worker::LocalCommandOutcome;
    match outcome {
        aeris_market_runtime::SelectionOutcome::Selected {
            generation,
            descriptor,
            series,
        } => apply_selected_descriptor(record, generation.0.get(), *descriptor, &series),
        aeris_market_runtime::SelectionOutcome::Failed { generation, error } => {
            if !selection_matches_request(record, generation.0.get()) {
                return Ok((false, None));
            }
            let reply = match record.selection.finish_failed() {
                None if matches!(
                    record.initial_instrument,
                    aeris_market_runtime::InstrumentRequest::Default
                ) && matches!(
                    error,
                    aeris_market_runtime::SelectionError::InstrumentUnavailable
                ) =>
                {
                    LocalCommandOutcome::DefaultUnavailable {
                        generation: generation.0.get(),
                    }
                }
                None => {
                    report_startup_failure(record, generation.0.get(), &error);
                    return Ok((false, None));
                }
                Some((sequence, super::ReplacementOrigin::Catalog { browser_generation })) => {
                    LocalCommandOutcome::CatalogSwitch {
                        sequence,
                        browser_generation,
                        result: Err(format!("{error:?}")),
                    }
                }
                Some((sequence, super::ReplacementOrigin::Direct)) => {
                    LocalCommandOutcome::EngineSelection {
                        sequence,
                        succeeded: false,
                    }
                }
                Some((sequence, super::ReplacementOrigin::Default)) => {
                    LocalCommandOutcome::DefaultSwitch {
                        sequence,
                        result: Err(format!("{error:?}")),
                    }
                }
            };
            record
                .endpoint
                .messages
                .send(PaneProjectionEvent::LocalCommandOutcome(reply))
                .map_err(|send| send.to_string())?;
            Ok((false, None))
        }
    }
}

fn apply_selected_descriptor(
    record: &mut EndpointRecord,
    generation: u64,
    descriptor: aeris_market_runtime::InstrumentDescriptor,
    series: &aeris_market_runtime::ResolvedSeries,
) -> Result<(bool, Option<aeris_market_runtime::MarketConsumerEvent>), String> {
    if !selection_matches_request(record, generation) {
        return Ok((false, None));
    }
    if !selection_terms_match(record, &descriptor, series) {
        return Err("runtime selection returned inconsistent catalog terms".into());
    }
    let selected = descriptor.instrument.clone();
    diagnostic!(
        "Aeris pane_startup pane_id={} consumer_id={} symbol={} timeframe={} generation={} stage=selection_adopted",
        record.workspace_id,
        record.endpoint.consumer_id,
        selected.instrument_id,
        series.interval.label(),
        generation
    );
    record
        .endpoint
        .messages
        .send(PaneProjectionEvent::LocalCommandOutcome(
            aeris_desktop::market_worker::LocalCommandOutcome::BoundDescriptor {
                generation,
                provider_display_name: super::provider_display_name(&selected.provider).to_string(),
                descriptor: Box::new(descriptor.clone()),
            },
        ))
        .map_err(|error| error.to_string())?;
    record.descriptor = Some(descriptor);
    record.product = selected.clone();
    let (replacement, buffered_provider_state) = record.selection.finish_selected();
    let selected_outcome = match replacement {
        Some((sequence, interval, super::ReplacementOrigin::Catalog { browser_generation })) => {
            record.interval = interval;
            aeris_desktop::market_worker::LocalCommandOutcome::CatalogSwitch {
                sequence,
                browser_generation,
                result: Ok((selected, interval)),
            }
        }
        Some((sequence, interval, super::ReplacementOrigin::Direct)) => {
            record.interval = interval;
            aeris_desktop::market_worker::LocalCommandOutcome::EngineSelection {
                sequence,
                succeeded: true,
            }
        }
        Some((sequence, interval, super::ReplacementOrigin::Default)) => {
            record.interval = interval;
            aeris_desktop::market_worker::LocalCommandOutcome::DefaultSwitch {
                sequence,
                result: Ok((selected, interval)),
            }
        }
        None => aeris_desktop::market_worker::LocalCommandOutcome::SelectedInstrument {
            generation,
            instrument: selected,
        },
    };
    record
        .endpoint
        .messages
        .send(PaneProjectionEvent::LocalCommandOutcome(selected_outcome))
        .map_err(|error| error.to_string())?;
    record.endpoint.active_generation = generation;
    record.session_status_sent = None;
    Ok((true, buffered_provider_state))
}

pub(super) fn retire_endpoint(
    market: &MarketService,
    client_id: u64,
    endpoint: &mut WorkerEndpoint,
) {
    // A shutdown command and the sender's disconnect can arrive in one batch.
    if !endpoint.active {
        return;
    }
    if let Err(error) = market.remove_consumer(client_id, endpoint.consumer_id) {
        diagnostic!("Aeris market consumer could not be removed during retirement: {error}");
    }
    endpoint.active = false;
    match endpoint.shutdown.try_send(()) {
        Ok(()) | Err(mpsc::TrySendError::Disconnected(())) => {
            // The UI either receives the acknowledgement or has released its waiter.
        }
        Err(mpsc::TrySendError::Full(())) => {
            diagnostic!("Aeris market retirement acknowledgement was already pending");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aeris_desktop::market_worker::OrderBookDetail;
    use aeris_market_runtime::{
        MarketConsumerId, MarketGenerationId, MarketSeriesState,
        fence::{ConsumerTag, EpochSequence, Fenced},
    };
    use aeris_trading_runtime::clock::ManualClock;
    use std::num::{NonZeroU64, NonZeroUsize};

    #[test]
    fn an_endpoint_retires_and_acknowledges_once() {
        let market = aeris_market_providers::start_market_service().expect("market runtime");
        market.attach(1).expect("client attaches");
        market
            .register_consumer(1, 1, 7)
            .expect("consumer registers");
        let (messages, _receiver) =
            aeris_desktop::market_worker::market_projection_channel(NonZeroUsize::MIN);
        let (_command_sender, commands) = mpsc::sync_channel(1);
        let (shutdown, acknowledgements) = mpsc::sync_channel(1);
        let mut endpoint = WorkerEndpoint {
            consumer_id: 7,
            messages,
            commands,
            shutdown,
            pending_recovery: None,
            active_generation: 1,
            resource_class: super::super::ConsumerResourceClass::Foreground,
            order_book: OrderBookDetail::Hidden,
            active: true,
        };
        retire_endpoint(&market, 1, &mut endpoint);
        assert_eq!(acknowledgements.try_recv(), Ok(()));
        retire_endpoint(&market, 1, &mut endpoint);
        assert!(
            acknowledgements.try_recv().is_err(),
            "a shutdown followed by a disconnect retires the consumer once"
        );
        market.detach(1).expect("client detaches");
    }

    #[test]
    fn alert_publication_keeps_consumer_fence_and_rejects_wrong_identity() {
        let (mut pane, record) = super::super::worker_endpoint(
            (1, 2),
            super::super::fixture_public_crypto(),
            41,
            aeris_market_data::ChartInterval::Minute1,
            None,
            7,
        );
        let mut epochs = EpochSequence::<ConsumerTag>::default();
        let epoch = epochs.next();
        let alert = |consumer_id| Fenced {
            epoch,
            value: MarketRuntimeEvent::PriceAlertTriggered(
                aeris_market_runtime::MarketPriceAlertTrigger {
                    consumer_id: MarketConsumerId(NonZeroU64::new(consumer_id).expect("consumer")),
                    alert_id: "fixture-alert".into(),
                    instrument: record.product.clone(),
                    threshold_price: 100,
                    observed_price: 101,
                    condition: aeris_contracts::PriceAlertCondition::CrossingUp,
                    frequency: aeris_contracts::PriceAlertFrequency::OnlyOnce,
                    observed_unix_nanos: 1,
                    remains_active: false,
                },
            ),
        };
        let mut notifications = 0;
        assert!(
            deliver_runtime_price_alert_with_notification(&record.endpoint, alert(42), |_| {
                notifications += 1;
            },)
            .is_err()
        );
        assert_eq!(notifications, 0);
        assert!(pane.worker.drain_messages().0.is_empty());

        deliver_runtime_price_alert_with_notification(&record.endpoint, alert(41), |_| {
            notifications += 1;
        })
        .expect("alert reaches its consumer");
        assert_eq!(notifications, 1);
        let (messages, _) = pane.worker.drain_messages();
        assert!(matches!(
            messages.as_slice(),
            [PaneProjectionEvent::RuntimeProjection(aeris_desktop::market_worker::RuntimeProjection { event: Fenced {
                epoch: delivered_epoch,
                value: MarketRuntimeEvent::PriceAlertTriggered(trigger),
            }, .. })] if *delivered_epoch == epoch
                && trigger.consumer_id.0.get() == 41
                && trigger.alert_id == "fixture-alert"
        ));
    }

    #[test]
    fn failed_runtime_series_keeps_its_consumer_fence_in_the_pane_mailbox() {
        let (mut pane, record) = super::super::worker_endpoint(
            (1, 2),
            super::super::fixture_public_crypto(),
            41,
            aeris_market_data::ChartInterval::Minute1,
            None,
            7,
        );
        let mut epochs = EpochSequence::<ConsumerTag>::default();
        let epoch = epochs.next();
        let failed = |generation| Fenced {
            epoch,
            value: MarketRuntimeEvent::SeriesState(MarketSeriesState {
                consumer_id: MarketConsumerId(NonZeroU64::new(41).expect("consumer")),
                generation: MarketGenerationId(NonZeroU64::new(generation).expect("generation")),
                series: None,
                state: super::super::SeriesLoadState::Failed,
                detail: Some("market unavailable".into()),
                presentation: None,
            }),
        };
        deliver_runtime_series_state(&record.endpoint, failed(6)).expect("retired failure");
        deliver_runtime_series_state(&record.endpoint, failed(7)).expect("current failure");
        let (queued, disconnected) = pane.worker.drain_messages();
        assert!(!disconnected);
        assert!(matches!(
            queued.as_slice(),
            [PaneProjectionEvent::RuntimeProjection(aeris_desktop::market_worker::RuntimeProjection { event: Fenced {
                epoch: received_epoch,
                value: MarketRuntimeEvent::SeriesState(MarketSeriesState {
                    state: super::super::SeriesLoadState::Failed,
                    detail: Some(detail),
                    ..
                }),
            }, .. })] if *received_epoch == epoch && detail == "market unavailable"
        ));
    }

    #[test]
    fn demand_error_keeps_its_consumer_fence_and_drops_retired_generations() {
        let (mut pane, record) = super::super::worker_endpoint(
            (1, 2),
            super::super::fixture_public_crypto(),
            41,
            aeris_market_data::ChartInterval::Minute1,
            None,
            7,
        );
        let mut epochs = EpochSequence::<ConsumerTag>::default();
        let epoch = epochs.next();
        let failure = |generation| Fenced {
            epoch,
            value: MarketRuntimeEvent::DemandError(super::super::MarketDemandError {
                consumer_id: MarketConsumerId(NonZeroU64::new(41).expect("consumer")),
                generation: MarketGenerationId(NonZeroU64::new(generation).expect("generation")),
                scope: super::super::MarketDemandErrorScope::Series,
                code: super::super::EngineFaultCode::Retryable,
                stage: super::super::FailureStage::ProviderHistory,
                detail: "coverage unavailable".into(),
                series: None,
                cause: "fixture".into(),
                elapsed_millis: None,
            }),
        };
        deliver_runtime_demand_error(&record.endpoint, failure(6)).expect("retired");
        deliver_runtime_demand_error(&record.endpoint, failure(7)).expect("current");
        assert!(deliver_runtime_demand_error(&record.endpoint, failure(8)).is_err());
        let (queued, disconnected) = pane.worker.drain_messages();
        assert!(!disconnected);
        assert!(matches!(
            queued.as_slice(),
            [PaneProjectionEvent::RuntimeProjection(aeris_desktop::market_worker::RuntimeProjection { event: Fenced {
                epoch: received_epoch,
                value: MarketRuntimeEvent::DemandError(_),
            }, .. })] if *received_epoch == epoch
        ));
    }

    fn initial_endpoint(
        product: aeris_contracts::InstallProviderInstrument,
    ) -> (super::super::WorkspaceMarketPane, EndpointRecord) {
        super::super::worker_endpoint(
            (1, 2),
            product,
            41,
            aeris_market_data::ChartInterval::Minute1,
            None,
            7,
        )
    }
    #[test]
    fn initial_and_replacement_selections_accept_one_exact_reply_each() {
        let product = super::super::fixture_public_crypto();
        let (_pane, mut record) = initial_endpoint(product);
        assert!(selection_matches_request(&record, 7));
        record.selection = super::super::SelectionState::Settled;
        assert!(!selection_matches_request(&record, 7));
        record.selection.start_replacement(
            8,
            aeris_market_data::ChartInterval::Hour1,
            super::super::ReplacementOrigin::Direct,
        );
        assert!(!selection_matches_request(&record, 7));
        assert!(selection_matches_request(&record, 8));
        record.selection = super::super::SelectionState::Settled;
        assert!(!selection_matches_request(&record, 8));
        assert!(!selection_matches_request(&record, 9));
    }

    fn selected_outcome(
        product: &aeris_contracts::InstallProviderInstrument,
        generation: u64,
        interval: aeris_market_data::ChartInterval,
    ) -> aeris_market_runtime::SelectionOutcome {
        use aeris_market_runtime::{
            InstrumentDescriptor, MarketGenerationId, ResolvedSeries, SelectionOutcome,
        };
        use std::num::NonZeroU64;
        let presentation =
            super::super::provider_presentation(&product.provider).expect("fixture provider");
        SelectionOutcome::Selected {
            generation: MarketGenerationId(NonZeroU64::new(generation).expect("generation")),
            descriptor: Box::new(
                InstrumentDescriptor::from_install(product, presentation, true)
                    .expect("fixture descriptor"),
            ),
            series: ResolvedSeries::resolve(product, interval, presentation)
                .expect("fixture series"),
        }
    }
    #[test]
    fn selection_outcomes_publish_one_initial_and_one_replacement_reply() {
        use aeris_market_data::ChartInterval;
        let product = super::super::fixture_public_crypto();
        let (mut pane, mut record) = initial_endpoint(product.clone());
        for _ in 0..2 {
            apply_selection_outcome(
                &mut record,
                selected_outcome(&product, 7, ChartInterval::Minute1),
            )
            .expect("initial outcome");
        }
        assert!(matches!(
            pane.worker.drain_messages().0.as_slice(),
            [
                PaneProjectionEvent::LocalCommandOutcome(
                    aeris_desktop::market_worker::LocalCommandOutcome::BoundDescriptor {
                        generation: 7,
                        ..
                    }
                ),
                PaneProjectionEvent::LocalCommandOutcome(
                    aeris_desktop::market_worker::LocalCommandOutcome::SelectedInstrument {
                        generation: 7,
                        ..
                    }
                )
            ]
        ));

        record.selection.start_replacement(
            8,
            aeris_market_data::ChartInterval::Hour1,
            super::super::ReplacementOrigin::Direct,
        );
        for _ in 0..2 {
            apply_selection_outcome(
                &mut record,
                selected_outcome(&product, 8, ChartInterval::Hour1),
            )
            .expect("replacement outcome");
        }
        assert!(matches!(
            pane.worker.drain_messages().0.as_slice(),
            [
                PaneProjectionEvent::LocalCommandOutcome(
                    aeris_desktop::market_worker::LocalCommandOutcome::BoundDescriptor {
                        generation: 8,
                        ..
                    }
                ),
                PaneProjectionEvent::LocalCommandOutcome(
                    aeris_desktop::market_worker::LocalCommandOutcome::EngineSelection {
                        sequence: 8,
                        succeeded: true
                    }
                )
            ]
        ));
        assert_eq!(record.interval, aeris_market_data::ChartInterval::Hour1);
    }

    #[test]
    fn selection_outcome_rejects_inconsistent_descriptor_before_adoption() {
        use aeris_market_runtime::{
            InstrumentDescriptor, MarketGenerationId, ResolvedSeries, SelectionOutcome,
        };

        let product = super::super::fixture_public_crypto();
        let presentation =
            super::super::provider_presentation(&product.provider).expect("fixture provider");
        let (mut pane, mut record) = super::super::worker_endpoint(
            (1, 2),
            product.clone(),
            41,
            aeris_market_data::ChartInterval::Minute1,
            None,
            7,
        );
        record.selection = super::super::SelectionState::Settled;
        record.selection.start_replacement(
            8,
            aeris_market_data::ChartInterval::Hour1,
            super::super::ReplacementOrigin::Direct,
        );
        let descriptor =
            InstrumentDescriptor::from_install(&product, presentation, true).expect("descriptor");
        let series = ResolvedSeries::resolve(
            &product,
            aeris_market_data::ChartInterval::Hour1,
            presentation,
        )
        .expect("series");
        let alternate_period = ResolvedSeries::resolve(
            &product,
            aeris_market_data::ChartInterval::Minute1,
            presentation,
        )
        .expect("alternate series")
        .cadence;
        for mismatch in 0..6 {
            let mut descriptor = descriptor.clone();
            let mut series = series.clone();
            match mismatch {
                0 => descriptor.entitlement_id.push_str("-other"),
                1 => series.key.provider_id.push_str("-other"),
                2 => series.key.instrument_id.push_str("-other"),
                3 => series.key.entitlement_id.push_str("-other"),
                4 => series.interval = aeris_market_data::ChartInterval::Minute1,
                _ => series.key.period = alternate_period,
            }
            assert!(
                apply_selection_outcome(
                    &mut record,
                    SelectionOutcome::Selected {
                        generation: MarketGenerationId(NonZeroU64::new(8).expect("generation")),
                        descriptor: Box::new(descriptor),
                        series,
                    },
                )
                .is_err()
            );
            assert_eq!(record.product, product);
            assert!(matches!(
                record.selection,
                super::super::SelectionState::Replacing { sequence: 8, .. }
            ));
            assert_eq!(record.endpoint.active_generation, 7);
            assert!(pane.worker.drain_messages().0.is_empty());
        }
    }

    #[test]
    fn unresolved_default_reports_typed_empty_selection_without_aborting_workspace() {
        use aeris_market_runtime::{
            InstrumentRequest, MarketGenerationId, SelectionError, SelectionOutcome,
        };
        let (mut pane, mut record) = super::super::worker_endpoint(
            (1, 1),
            aeris_contracts::InstallProviderInstrument::default(),
            1,
            aeris_market_data::ChartInterval::Minute1,
            None,
            1,
        );
        record.initial_instrument = InstrumentRequest::Default;
        apply_selection_outcome(
            &mut record,
            SelectionOutcome::Failed {
                generation: MarketGenerationId(NonZeroU64::new(1).expect("generation")),
                error: SelectionError::InstrumentUnavailable,
            },
        )
        .expect("no default does not abort workspace");
        assert!(!record.selection.is_initial_pending());
        assert!(matches!(
            pane.worker.drain_messages().0.as_slice(),
            [PaneProjectionEvent::LocalCommandOutcome(
                aeris_desktop::market_worker::LocalCommandOutcome::DefaultUnavailable {
                    generation: 1
                }
            )]
        ));
    }

    #[test]
    fn runtime_failure_uses_bounded_pane_mailbox_and_tolerates_retirement() {
        let (messages, receiver) = super::super::market_projection_channel(NonZeroUsize::MIN);
        report_failure(&messages, Some(7), "market unavailable".into());
        let (queued, disconnected) = receiver.drain();
        assert!(!disconnected);
        assert!(matches!(
            queued.as_slice(),
            [PaneProjectionEvent::LocalFailure {
                scope: aeris_desktop::market_worker::LocalFailureScope::Selection(7),
                message,
            }] if message == "market unavailable"
        ));
        for _ in 0..9 {
            report_failure(&messages, Some(7), "market unavailable".into());
        }
        report_failure(&messages, Some(7), "saturated pane".into());
        assert_eq!(messages.occupancy().0, 9, "control reserve remains bounded");
        drop(receiver);
        report_failure(&messages, Some(7), "retired pane".into());
    }

    #[test]
    fn non_series_endpoint_failure_remains_app_scoped() {
        let (messages, receiver) = super::super::market_projection_channel(NonZeroUsize::MIN);
        report_failure(&messages, None, "catalog unavailable".into());
        let (queued, disconnected) = receiver.drain();
        assert!(!disconnected);
        assert!(matches!(
            queued.as_slice(),
            [PaneProjectionEvent::LocalFailure {
                scope: aeris_desktop::market_worker::LocalFailureScope::Catalog,
                message,
            }]
                if message == "catalog unavailable"
        ));
    }

    #[test]
    fn market_session_publications_follow_each_desktop_clock() {
        let product = super::super::fixture_futures_contract("ES");
        let first_time = 1_781_568_000_000_000_000;
        let second_time = first_time + 5 * 24 * 60 * 60 * 1_000_000_000;
        let clock = ManualClock::new(first_time);
        let (mut pane, record) = super::super::worker_endpoint(
            (1, 2),
            product.clone(),
            3,
            super::super::ChartInterval::Minute1,
            None,
            1,
        );
        let mut records = vec![record];
        publish_session_statuses(&mut records, true, &clock);
        let (messages, disconnected) = pane.worker.drain_messages();
        assert!(!disconnected);
        let first = messages.into_iter().next().expect("first session status");
        let PaneProjectionEvent::SessionStatus {
            generation: first_generation,
            status: LocalSessionStatus::MarketSession(first),
        } = first
        else {
            panic!("expected first session status");
        };
        assert_eq!(first_generation, 1);
        assert_eq!(
            first,
            MarketService::market_session_status(&product, first_time)
        );

        clock.set_wall_unix_nanos(second_time);
        publish_session_statuses(&mut records, true, &clock);
        let (messages, disconnected) = pane.worker.drain_messages();
        assert!(!disconnected);
        let second = messages.into_iter().next().expect("second session status");
        let PaneProjectionEvent::SessionStatus {
            generation: second_generation,
            status: LocalSessionStatus::MarketSession(second),
        } = second
        else {
            panic!("expected second session status");
        };
        assert_eq!(second_generation, 1);
        assert_eq!(
            second,
            MarketService::market_session_status(&product, second_time)
        );
        assert_ne!(
            first, second,
            "different sessions must follow the injected clock"
        );
    }

    #[test]
    fn market_session_status_retries_after_mailbox_backpressure() {
        let clock = ManualClock::new(1_781_568_000_000_000_000);
        let (_pane, mut record) = super::super::worker_endpoint(
            (1, 2),
            super::super::fixture_futures_contract("ES"),
            3,
            super::super::ChartInterval::Minute1,
            None,
            1,
        );
        let (messages, receiver) = super::super::market_projection_channel(NonZeroUsize::MIN);
        record.endpoint.messages = messages;
        let mut records = vec![record];
        for _ in 0..9 {
            records[0]
                .endpoint
                .messages
                .send(PaneProjectionEvent::LocalFailure {
                    scope: aeris_desktop::market_worker::LocalFailureScope::Selection(1),
                    message: String::new(),
                })
                .expect("fill bounded control reserve");
        }
        publish_session_statuses(&mut records, false, &clock);
        assert_eq!(records[0].session_status_sent, None);
        assert_eq!(receiver.drain().0.len(), 9);

        publish_session_statuses(&mut records, false, &clock);
        assert!(matches!(
            receiver.drain().0.as_slice(),
            [PaneProjectionEvent::SessionStatus {
                generation: 1,
                status: LocalSessionStatus::MarketSession(_),
            }]
        ));
        assert!(records[0].session_status_sent.is_some());
        publish_session_statuses(&mut records, false, &clock);
        assert!(
            receiver.drain().0.is_empty(),
            "do not repeat an acknowledged status"
        );
    }

    fn fill_selection_reserve(record: &EndpointRecord) {
        for _ in 0..8 {
            record
                .endpoint
                .messages
                .send(PaneProjectionEvent::LocalFailure {
                    scope: aeris_desktop::market_worker::LocalFailureScope::Selection(1),
                    message: String::new(),
                })
                .expect("fill bounded control reserve");
        }
    }

    fn catalog_selection(
        terms: aeris_contracts::InstallProviderInstrument,
    ) -> aeris_market_runtime::MarketConsumerEvent {
        Fenced {
            epoch: EpochSequence::<ConsumerTag>::default().next(),
            value: MarketRuntimeEvent::ProviderInstrumentSelection(
                aeris_market_runtime::MarketProviderInstrumentSelection {
                    consumer_id: MarketConsumerId(NonZeroU64::MIN),
                    command_generation: 2,
                    instrument: terms,
                },
            ),
        }
    }
    #[test]
    fn catalog_terms_status_uses_the_retrying_session_route_after_the_catalog_reply() {
        let clock = ManualClock::new(1_781_568_000_000_000_000);
        let (_pane, mut record) = super::super::worker_endpoint(
            (1, 2),
            super::super::fixture_futures_contract("ES"),
            3,
            super::super::ChartInterval::Minute1,
            None,
            1,
        );
        let (messages, receiver) = super::super::market_projection_channel(NonZeroUsize::MIN);
        record.endpoint.messages = messages;
        let mut records = vec![record];
        publish_session_statuses(&mut records, false, &clock);
        assert_eq!(receiver.drain().0.len(), 1);
        fill_selection_reserve(&records[0]);
        let mut terms = super::super::fixture_futures_contract("ES");
        terms.session_generation = 2;
        assert!(deliver_provider_catalog_event(
            &mut records[0],
            catalog_selection(terms.clone())
        ));
        assert_eq!(records[0].session_status_sent, None);
        assert_eq!(
            records[0]
                .descriptor
                .as_ref()
                .map(|descriptor| &descriptor.instrument),
            Some(&terms),
            "verified terms update the worker's bound descriptor"
        );
        publish_session_statuses(&mut records, false, &clock);
        assert_eq!(
            records[0].session_status_sent, None,
            "backpressure must not acknowledge the new terms"
        );
        let (queued, _) = receiver.drain();
        assert_eq!(queued.len(), 9);
        assert!(matches!(
            queued.last(),
            Some(PaneProjectionEvent::RuntimeProjection(
                aeris_desktop::market_worker::RuntimeProjection {
                    event: Fenced {
                        value: MarketRuntimeEvent::ProviderInstrumentSelection(_),
                        ..
                    },
                    ..
                }
            ))
        ));
        publish_session_statuses(&mut records, false, &clock);
        let (messages, _) = receiver.drain();
        assert!(matches!(
            messages.as_slice(),
            [PaneProjectionEvent::SessionStatus {
                generation: 1,
                status: LocalSessionStatus::MarketSession(status),
            }]
                if status.instrument_id == terms.instrument_id
        ));
        assert_eq!(records[0].session_status_sent, Some(terms.instrument_id));
    }

    #[test]
    fn a_full_or_closed_pane_mailbox_does_not_stop_the_market_worker() {
        let market = aeris_market_providers::start_market_service().expect("market runtime");
        let clock = ManualClock::new(1_781_568_000_000_000_000);
        let product = super::super::fixture_futures_contract("ES");
        let (_pane, mut record) = super::super::worker_endpoint(
            (1, 2),
            product.clone(),
            3,
            super::super::ChartInterval::Minute1,
            None,
            1,
        );
        let (messages, receiver) = super::super::market_projection_channel(NonZeroUsize::MIN);
        record.endpoint.messages = messages;
        let mut records = vec![record];
        for _ in 0..9 {
            records[0]
                .endpoint
                .messages
                .send(PaneProjectionEvent::LocalFailure {
                    scope: aeris_desktop::market_worker::LocalFailureScope::Selection(1),
                    message: String::new(),
                })
                .expect("fill bounded control reserve");
        }
        let mut epochs = EpochSequence::<ConsumerTag>::default();
        let epoch = epochs.next();
        let selection = || {
            (
                3,
                Fenced {
                    epoch,
                    value: MarketRuntimeEvent::ProviderInstrumentSelection(
                        aeris_market_runtime::MarketProviderInstrumentSelection {
                            consumer_id: MarketConsumerId(NonZeroU64::new(3).expect("consumer")),
                            instrument: product.clone(),
                            command_generation: 1,
                        },
                    ),
                },
            )
        };
        apply_received_event(&market, 1, selection(), &mut records, &clock)
            .expect("a full pane mailbox is not fatal");
        assert_eq!(receiver.drain().0.len(), 9);
        drop(receiver);
        apply_received_event(&market, 1, selection(), &mut records, &clock)
            .expect("a closed pane mailbox is not fatal");
    }

    #[test]
    fn a_pending_selections_provider_state_waits_for_its_adoption() {
        use aeris_market_data::ChartInterval;
        let market = aeris_market_providers::start_market_service().expect("market runtime");
        let clock = ManualClock::new(1_781_568_000_000_000_000);
        let (mut pane, mut record) = initial_endpoint(super::super::fixture_public_crypto());
        record.selection = super::super::SelectionState::Settled;
        let selected = super::super::fixture_futures_contract("MNQ");
        record.selection.start_replacement(
            8,
            aeris_market_data::ChartInterval::Minute1,
            super::super::ReplacementOrigin::Direct,
        );
        let mut records = vec![record];
        let mut epochs = EpochSequence::<ConsumerTag>::default();
        let epoch = epochs.next();
        let event = |value| (41, Fenced { epoch, value });
        let provider_state = event(MarketRuntimeEvent::ProviderState(
            super::super::ProviderState {
                provider: selected.provider.clone(),
                state: super::super::ProviderConnectionState::Online,
                generation: 1,
                detail: None,
                transport_rtt_nanos: None,
            },
        ));
        apply_received_event(&market, 1, provider_state, &mut records, &clock)
            .expect("another provider's state does not stop the worker");
        assert!(pane.worker.drain_messages().0.is_empty());

        let outcome = event(MarketRuntimeEvent::SelectionOutcome(selected_outcome(
            &selected,
            8,
            ChartInterval::Minute1,
        )));
        apply_received_event(&market, 1, outcome, &mut records, &clock).expect("adopted");
        let (messages, _) = pane.worker.drain_messages();
        assert!(messages.iter().any(|message| matches!(
            message,
            PaneProjectionEvent::LocalCommandOutcome(
                aeris_desktop::market_worker::LocalCommandOutcome::EngineSelection {
                    sequence: 8,
                    succeeded: true
                }
            )
        )));
        assert!(messages.iter().any(|message| matches!(
            message,
            PaneProjectionEvent::RuntimeProjection(
                aeris_desktop::market_worker::RuntimeProjection {
                    selection_generation: Some(8),
                    event: Fenced {
                        value: MarketRuntimeEvent::ProviderState(super::super::ProviderState {
                            state: super::super::ProviderConnectionState::Online,
                            ..
                        }),
                        ..
                    },
                    ..
                }
            )
        )));
        assert!(matches!(
            records[0].selection,
            super::super::SelectionState::Settled
        ));
    }

    #[test]
    fn a_rejected_pane_event_fails_only_that_pane() {
        let product = super::super::fixture_futures_contract("ES");
        let (mut first, first_record) = super::super::worker_endpoint(
            (1, 2),
            product.clone(),
            3,
            super::super::ChartInterval::Minute1,
            None,
            1,
        );
        let (mut second, second_record) = super::super::worker_endpoint(
            (1, 4),
            product,
            5,
            super::super::ChartInterval::Minute1,
            None,
            1,
        );
        let records = vec![first_record, second_record];
        report_consumer_failure(&records, 5, "rejected".into());
        assert!(first.worker.drain_messages().0.is_empty());
        assert!(matches!(
            second.worker.drain_messages().0.as_slice(),
            [PaneProjectionEvent::LocalFailure {
                scope: aeris_desktop::market_worker::LocalFailureScope::Selection(1),
                message,
            }]
                if message == "rejected"
        ));
    }

    #[test]
    fn ordered_command_batch_coalesces_only_adjoining_latest_values() {
        let (sender, receiver) = mpsc::sync_channel(8);
        sender
            .send(MarketWorkerCommand::OrderBook(OrderBookDetail::Depth))
            .expect("queued");
        sender
            .send(MarketWorkerCommand::OrderBook(OrderBookDetail::OrderQueues))
            .expect("queued");
        sender
            .send(MarketWorkerCommand::ProviderSelect(
                aeris_market_runtime::SelectProviderInstrument {
                    symbol: "ETH".into(),
                    ..Default::default()
                },
            ))
            .expect("click queued");
        sender
            .send(MarketWorkerCommand::OrderBook(OrderBookDetail::Hidden))
            .expect("queued after click");
        let (batch, disconnected) = drain_command_batch(&receiver);
        assert!(!disconnected);
        assert!(matches!(
            batch.as_slice(),
            [
                MarketWorkerCommand::OrderBook(OrderBookDetail::OrderQueues),
                MarketWorkerCommand::ProviderSelect(_),
                MarketWorkerCommand::OrderBook(OrderBookDetail::Hidden)
            ]
        ));
    }

    #[test]
    fn session_status_is_resent_when_the_product_changes() {
        let sent = Some("rithmic:Future:GCZ6:COMEX");
        assert!(session_status_stale(None, "rithmic:Future:GCZ6:COMEX"));
        assert!(!session_status_stale(sent, "rithmic:Future:GCZ6:COMEX"));
        assert!(
            session_status_stale(sent, "rithmic:Future:ESZ6:CME"),
            "a chart that switched instrument needs its own status"
        );
    }
}
