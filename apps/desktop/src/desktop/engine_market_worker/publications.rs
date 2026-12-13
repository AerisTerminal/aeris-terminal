//! Publications.

use super::{
    EndpointRecord, LocalCommandOutcome, MarketDemandErrorScope, MarketRecoveryFailure,
    MarketRuntimeEvent, MarketService, PaneProjectionEvent, ReplayRecoveryCommand, WorkerEndpoint,
    chart_demand_streams, demand_error, replay_runtime_snapshot, series_key,
};
use aeris_localization::{tr, workspace};
use aeris_observability::diagnostic;

pub(super) fn dispatch_native_price_alert(trigger: &super::MarketPriceAlertTrigger) {
    let (title, description) = crate::desktop::price_alert_trigger_text(trigger);
    let notification = aeris_platform_runtime::NativeUserNotification::try_new(
        tr!(workspace::PRICE_ALERT_TITLE),
        tr!(
            workspace::PRICE_ALERT_BODY,
            title = title,
            description = description
        ),
    );
    match notification.and_then(aeris_platform_runtime::try_send_user_notification) {
        Ok(()) => {}
        Err(error) => diagnostic!("Aeris price alert notification was not delivered: {error}"),
    }
}

pub(super) fn send_recovery(
    market: &MarketService,
    client_id: u64,
    record: &mut EndpointRecord,
    selection_generation: Option<u64>,
    command: ReplayRecoveryCommand,
) -> Result<(), String> {
    let endpoint = &mut record.endpoint;
    let Some(command) =
        super::selection_commands::fence_recovery_command(endpoint, selection_generation, command)?
    else {
        return Ok(());
    };
    let product = &record.product;
    let series = series_key(product, record.interval)?;
    if let Some(previous) = endpoint.pending_recovery {
        endpoint
            .messages
            .send(PaneProjectionEvent::LocalCommandOutcome(
                LocalCommandOutcome::Recovery {
                    generation: endpoint.active_generation,
                    request_id: previous.request_id,
                    failure: MarketRecoveryFailure::Superseded,
                },
            ))
            .map_err(|error| error.to_string())?;
    }
    endpoint.pending_recovery = Some(command);
    let demand =
        chart_demand_streams(market, &product.provider, endpoint.order_book).and_then(|streams| {
            market.set_demand(
                client_id,
                endpoint.consumer_id,
                endpoint.active_generation,
                &series,
                streams,
            )
        });
    if let Err(error) = demand {
        endpoint
            .messages
            .send(PaneProjectionEvent::LocalCommandOutcome(
                LocalCommandOutcome::Recovery {
                    generation: endpoint.active_generation,
                    request_id: command.request_id,
                    failure: MarketRecoveryFailure::Failed(error),
                },
            ))
            .map_err(|error| error.to_string())?;
        endpoint.pending_recovery = None;
    }
    Ok(())
}

/// Retires the pending recovery because a new market selection replaces the chart it served.
pub(super) fn cancel_pending_recovery(endpoint: &mut WorkerEndpoint) -> Result<(), String> {
    let Some(pending) = endpoint.pending_recovery else {
        return Ok(());
    };
    endpoint
        .messages
        .send(PaneProjectionEvent::LocalCommandOutcome(
            LocalCommandOutcome::Recovery {
                generation: endpoint.active_generation,
                request_id: pending.request_id,
                failure: MarketRecoveryFailure::Superseded,
            },
        ))
        .map_err(|error| error.to_string())?;
    endpoint.pending_recovery = None;
    Ok(())
}

pub(super) fn complete_pending_recovery(
    event: &aeris_market_runtime::MarketConsumerEvent,
    descriptor: Option<&aeris_market_runtime::InstrumentDescriptor>,
    endpoint: &mut WorkerEndpoint,
    received_unix_nanos: i64,
) -> Result<bool, String> {
    let Some(command) = endpoint.pending_recovery else {
        return Ok(false);
    };
    match &event.value {
        MarketRuntimeEvent::SeriesSnapshot(snapshot)
            if snapshot.consumer_id.0.get() == endpoint.consumer_id
                && snapshot.generation.0.get() == endpoint.active_generation
                && descriptor.is_some_and(|descriptor| {
                    snapshot.snapshot.provider_generation.0.get()
                        >= descriptor.instrument.session_generation
                }) =>
        {
            let replay = replay_runtime_snapshot(
                snapshot,
                descriptor.ok_or("runtime selection has no descriptor")?,
                received_unix_nanos,
            )?;
            // Recovery needs a covering bar. Previously the duplicate
            // MarketGeneration constructor rejected this empty case.
            if replay.bars().is_empty() {
                return Err("runtime snapshot is empty".to_string());
            }
            endpoint
                .messages
                .send(PaneProjectionEvent::RuntimeProjection(
                    aeris_desktop::market_worker::RuntimeProjection::series(
                        event.clone(),
                        received_unix_nanos,
                        Some(command.request_id),
                    ),
                ))
                .map_err(|error| error.to_string())?;
            endpoint.pending_recovery = None;
            Ok(true)
        }
        MarketRuntimeEvent::DemandError(error)
            if error.scope == MarketDemandErrorScope::Series
                && error.consumer_id.0.get() == endpoint.consumer_id
                && error.generation.0.get() == endpoint.active_generation =>
        {
            endpoint
                .messages
                .send(PaneProjectionEvent::LocalCommandOutcome(
                    LocalCommandOutcome::Recovery {
                        generation: endpoint.active_generation,
                        request_id: command.request_id,
                        failure: MarketRecoveryFailure::Failed(demand_error(error)),
                    },
                ))
                .map_err(|error| error.to_string())?;
            endpoint.pending_recovery = None;
            Ok(true)
        }
        _ => Ok(false),
    }
}
