//! Session worker.

use crate::InstrumentContractMetadata;
use aeris_observability::diagnostic;

use super::{
    AtomicBool, AuthenticationState, CanonicalSessionState, CatalogCommandState,
    CollectionProgress, CollectorError, DecodedCatalogMessage, DecodedControlMessage,
    DecodedMarketMessage, DepthByOrderSnapshotMessage, DirectSessionState, Duration,
    InitialSubscriptionAck, Instant, InstrumentDescriptor, InstrumentReference,
    InstrumentReferenceRequest, MAXIMUM_INITIAL_DBO_SNAPSHOT_MESSAGES,
    MAXIMUM_INITIAL_SUBSCRIPTION_MESSAGES, MAXIMUM_MBO_ORDERS, MarketDataSubscription,
    MarketIdentity, NonZeroUsize, Ordering, PendingCatalogCommand, PendingSubscription,
    ProductCodeCollector, ProviderInvalidationReason, ProviderSessionEvent, Receiver,
    RetryDisposition, RithmicAuthorizedSilenceEvidenceFault, RithmicCatalogEvent,
    RithmicCatalogRejection, RithmicInstrumentSelection, RithmicProviderConfig,
    RithmicProviderInstrument, RithmicSelectionMode, RithmicSessionCommand, RithmicSessionError,
    RithmicSessionMessage, SESSION_COMMAND_BATCH, SESSION_COMMAND_POLL_INTERVAL, SessionEmitter,
    SessionGeneration, SubscriptionAcknowledgement, SubscriptionAction, SubscriptionPhase,
    SymbolSearchCollector, TryRecvError, VecDeque, malformed, session_failure, thread,
    unix_nanos_now, validate_provider_instruments,
};

pub(super) fn emit_connection_failure(
    emitter: &SessionEmitter,
    generation: SessionGeneration,
    error: RithmicSessionError,
) {
    diagnostic!("Aeris Rithmic session could not log in: {error}");
    if error == RithmicSessionError::LoginRejected {
        let _ = emitter.send(ProviderSessionEvent::AuthenticationChanged {
            generation,
            state: AuthenticationState::Rejected,
        });
    }
    let (reason, retry) = session_failure(error);
    emitter.invalid(reason, retry);
}

/// Messages read while the configured subscriptions installed, and the
/// instruments whose order-level subscription the provider refused.
pub(super) struct InstalledSubscriptions {
    messages: VecDeque<RithmicSessionMessage>,
    refused_order_levels: Vec<String>,
}

pub(super) fn install_subscriptions(
    connection: &mut crate::RithmicTickerConnection,
    config: &RithmicProviderConfig,
    stop: &AtomicBool,
) -> Result<InstalledSubscriptions, RithmicSessionError> {
    let mut initial_messages = VecDeque::new();
    let mut refused_order_levels = Vec::new();
    let mut messages_read = 0_usize;
    for instrument in &config.instruments {
        let mut subscribe = |request| {
            connection.update_market_data(request)?;
            if stop.load(Ordering::Acquire) {
                return Err(RithmicSessionError::Cancelled);
            }
            await_initial_subscription_ack(
                connection,
                config.session_limits.response_timeout,
                InitialSubscriptionAck::MarketData,
                &mut messages_read,
                &mut initial_messages,
            )
        };
        let mut accepted = subscribe(instrument.as_request())?;
        let mut order_book_degraded = false;
        if !accepted && let Some(fallback) = instrument.subscription.level_one_fallback() {
            diagnostic!(
                "Aeris Rithmic L2 order-book subscription rejected for {}; degrading gracefully to L1 (trades + BBO)",
                instrument.descriptor.instrument_id
            );
            accepted = subscribe(MarketDataSubscription {
                subscription: fallback,
                ..instrument.as_request()
            })?;
            order_book_degraded = accepted;
        }
        if !accepted {
            return Err(RithmicSessionError::Protocol);
        }
        if order_book_degraded {
            refused_order_levels.push(instrument.descriptor.instrument_id.clone());
            continue;
        }
        if instrument.order_levels {
            connection
                .update_depth_by_order(instrument.depth_request(SubscriptionAction::Subscribe))?;
            // A refused order-level subscription leaves the instrument's other
            // streams installed; only its order levels stay off.
            if !await_initial_subscription_ack(
                connection,
                config.session_limits.response_timeout,
                InitialSubscriptionAck::DepthByOrder,
                &mut messages_read,
                &mut initial_messages,
            )? {
                refused_order_levels.push(instrument.descriptor.instrument_id.clone());
                continue;
            }
            connection.request_depth_by_order_snapshot(instrument.depth_snapshot_request())?;
            await_initial_depth_snapshot(
                connection,
                config.session_limits.response_timeout,
                instrument,
                &mut initial_messages,
            )?;
        }
    }
    Ok(InstalledSubscriptions {
        messages: initial_messages,
        refused_order_levels,
    })
}

fn await_initial_depth_snapshot(
    connection: &mut crate::RithmicTickerConnection,
    response_timeout: Duration,
    instrument: &RithmicProviderInstrument,
    initial_messages: &mut VecDeque<RithmicSessionMessage>,
) -> Result<(), RithmicSessionError> {
    let deadline = Instant::now() + response_timeout;
    let mut messages_read = 0_usize;
    let mut retained_orders = 0_usize;
    loop {
        if messages_read >= MAXIMUM_INITIAL_DBO_SNAPSHOT_MESSAGES {
            return Err(RithmicSessionError::Protocol);
        }
        let mut message = connection.read_next_until(deadline)?;
        messages_read = messages_read.saturating_add(1);
        match &mut message {
            RithmicSessionMessage::Market(DecodedMarketMessage::DepthByOrderSnapshot(
                DepthByOrderSnapshotMessage::Level(level),
            )) => {
                if !instrument.identity_matches(&level.identity) {
                    return Err(RithmicSessionError::Protocol);
                }
                retained_orders = retained_orders
                    .checked_add(level.orders.len())
                    .filter(|orders| *orders <= MAXIMUM_MBO_ORDERS)
                    .ok_or(RithmicSessionError::Protocol)?;
                initial_messages.push_back(message);
            }
            // A refused snapshot completes the install too: the canonical book
            // recovers with a bounded resnapshot instead of ending the session.
            RithmicSessionMessage::Market(DecodedMarketMessage::DepthByOrderSnapshot(
                DepthByOrderSnapshotMessage::Complete { identity, .. },
            )) => {
                if identity.is_none() {
                    *identity = Some(MarketIdentity {
                        symbol: instrument.descriptor.provider_symbol.clone(),
                        exchange: instrument.descriptor.venue_id.clone(),
                    });
                } else if identity
                    .as_ref()
                    .is_some_and(|identity| !instrument.identity_matches(identity))
                {
                    return Err(RithmicSessionError::Protocol);
                }
                initial_messages.push_back(message);
                return Ok(());
            }
            RithmicSessionMessage::Control(DecodedControlMessage::ForcedLogout) => {
                return Err(RithmicSessionError::ForcedLogout);
            }
            RithmicSessionMessage::Control(DecodedControlMessage::Reject) => {
                return Err(RithmicSessionError::RequestRejected);
            }
            _ => initial_messages.push_back(message),
        }
    }
}

fn await_initial_subscription_ack(
    connection: &mut crate::RithmicTickerConnection,
    response_timeout: Duration,
    expected: InitialSubscriptionAck,
    messages_read: &mut usize,
    initial_messages: &mut VecDeque<RithmicSessionMessage>,
) -> Result<bool, RithmicSessionError> {
    let deadline = Instant::now() + response_timeout;
    while *messages_read < MAXIMUM_INITIAL_SUBSCRIPTION_MESSAGES {
        let message = connection.read_next_until(deadline)?;
        *messages_read = messages_read.saturating_add(1);
        let matching = match &message {
            RithmicSessionMessage::Control(DecodedControlMessage::MarketDataSubscription {
                accepted,
            }) if expected == InitialSubscriptionAck::MarketData => Some(*accepted),
            RithmicSessionMessage::Control(DecodedControlMessage::DepthByOrderSubscription {
                accepted,
            }) if expected == InitialSubscriptionAck::DepthByOrder => Some(*accepted),
            RithmicSessionMessage::Control(DecodedControlMessage::ForcedLogout) => {
                return Err(RithmicSessionError::ForcedLogout);
            }
            RithmicSessionMessage::Control(DecodedControlMessage::Reject) => {
                return Err(RithmicSessionError::RequestRejected);
            }
            _ => None,
        };
        if let Some(accepted) = matching {
            return Ok(accepted);
        }
        initial_messages.push_back(message);
    }
    Err(RithmicSessionError::Deadline)
}

fn catalog_command_deadline(state: &CatalogCommandState) -> Option<Instant> {
    match state.pending_catalog.as_ref() {
        Some(
            PendingCatalogCommand::Search { deadline, .. }
            | PendingCatalogCommand::Products { deadline, .. }
            | PendingCatalogCommand::Reference { deadline, .. },
        ) => Some(*deadline),
        None => state
            .pending_subscription
            .as_ref()
            .map(|subscription| subscription.deadline),
    }
}

pub(super) fn catalog_command_timed_out(state: &CatalogCommandState, now: Instant) -> bool {
    catalog_command_deadline(state).is_some_and(|deadline| now >= deadline)
}

pub(super) fn heartbeat_due(
    state: &DirectSessionState,
    now: Instant,
    initial_messages_pending: bool,
) -> bool {
    !initial_messages_pending && state.heartbeat_deadline.is_none() && now >= state.next_heartbeat
}

#[derive(Clone, Copy)]
pub(super) struct SessionOutput<'a> {
    pub(super) generation: SessionGeneration,
    pub(super) emitter: &'a SessionEmitter,
    pub(super) stop: &'a AtomicBool,
}

fn read_deadline(
    state: &DirectSessionState,
    config: &RithmicProviderConfig,
    now: Instant,
) -> Instant {
    let mut deadline = state.last_message + config.message_silence_timeout;
    if state.catalog.pending_catalog.is_none() && state.catalog.pending_subscription.is_none() {
        deadline = deadline.min(now + SESSION_COMMAND_POLL_INTERVAL);
    } else if let Some(catalog_deadline) = catalog_command_deadline(&state.catalog) {
        deadline = deadline.min(catalog_deadline);
    }
    deadline.min(state.heartbeat_deadline.unwrap_or(state.next_heartbeat))
}

impl DirectSessionState {
    fn new(response_timeout: Duration) -> Self {
        let started = Instant::now();
        Self {
            last_message: started,
            // Take the first RTT sample as soon as buffered subscription messages
            // are drained. Later heartbeats retain the negotiated provider cadence.
            next_heartbeat: started,
            heartbeat_deadline: None,
            response_timeout,
            source_ordinal: 0,
            catalog: CatalogCommandState::default(),
        }
    }
}

fn check_session_deadlines(
    state: &DirectSessionState,
    config: &RithmicProviderConfig,
    now: Instant,
) -> Result<(), (ProviderInvalidationReason, RetryDisposition)> {
    if catalog_command_timed_out(&state.catalog, now) {
        return Err(session_failure(RithmicSessionError::Deadline));
    }
    if let Some(invalidation) = silence_invalidation(state, config, now) {
        return Err(invalidation);
    }
    Ok(())
}

pub(super) fn collect_market(
    connection: &mut crate::RithmicTickerConnection,
    config: &RithmicProviderConfig,
    output: SessionOutput<'_>,
    commands: &Receiver<RithmicSessionCommand>,
    installed: InstalledSubscriptions,
) -> Result<(), (ProviderInvalidationReason, RetryDisposition)> {
    let SessionOutput {
        generation, stop, ..
    } = output;
    let mut initial_messages = installed.messages;
    let mut canonical = CanonicalSessionState::new(config, generation);
    for instrument_id in &installed.refused_order_levels {
        canonical.refuse_order_levels(instrument_id);
    }
    // Keep the WebSocket warm at least every 10 s even when Rithmic advertises
    // a longer heartbeat interval so dead sockets are detected quickly and RTT
    // telemetry stays fresh.
    let heartbeat_interval = connection.heartbeat_interval().min(Duration::from_secs(10));
    let silence_evidence_fault = config.silence_evidence_fault(generation);
    if let Some(fault) = silence_evidence_fault {
        return collect_authorized_silence_evidence(connection, config, stop, fault);
    }
    let mut state = DirectSessionState::new(config.session_limits.response_timeout);
    loop {
        if stop.load(Ordering::Acquire) {
            return Ok(());
        }
        if state.catalog.pending_catalog.is_none() && state.catalog.pending_subscription.is_none() {
            process_session_commands(
                connection,
                commands,
                output,
                &mut state.catalog,
                &mut canonical,
                config.session_limits.response_timeout,
            )?;
        }
        let now = Instant::now();
        check_session_deadlines(&state, config, now)?;
        if heartbeat_due(&state, now, !initial_messages.is_empty()) {
            connection.send_heartbeat().map_err(session_failure)?;
            state.heartbeat_deadline = Some(now + config.session_limits.response_timeout);
            state.next_heartbeat = now + heartbeat_interval;
        }
        let deadline = read_deadline(&state, config, now);
        let message = match initial_messages.pop_front() {
            Some(message) => message,
            None => match connection.read_next_until(deadline) {
                Ok(message) => message,
                Err(RithmicSessionError::Deadline) => continue,
                Err(RithmicSessionError::Cancelled) if stop.load(Ordering::Acquire) => {
                    return Ok(());
                }
                Err(error) => return Err(session_failure(error)),
            },
        };
        state.last_message = Instant::now();
        state.source_ordinal = state.source_ordinal.checked_add(1).ok_or_else(malformed)?;
        let kind = message.kind();
        match handle_session_message(connection, message, output, &mut state, &mut canonical) {
            Ok(true) => {}
            Ok(false) => return Ok(()),
            Err(failure) => {
                diagnostic!(
                    "Aeris Rithmic session ended handling a {kind} message: {:?}",
                    failure.0
                );
                return Err(failure);
            }
        }
    }
}

fn collect_authorized_silence_evidence(
    connection: &mut crate::RithmicTickerConnection,
    config: &RithmicProviderConfig,
    stop: &AtomicBool,
    fault: RithmicAuthorizedSilenceEvidenceFault,
) -> Result<(), (ProviderInvalidationReason, RetryDisposition)> {
    const POLL_INTERVAL: Duration = Duration::from_millis(10);
    let started = Instant::now();
    let mut state = DirectSessionState {
        last_message: started,
        next_heartbeat: started + config.message_silence_timeout,
        heartbeat_deadline: None,
        response_timeout: config.session_limits.response_timeout,
        source_ordinal: 0,
        catalog: CatalogCommandState::default(),
    };
    if fault == RithmicAuthorizedSilenceEvidenceFault::Heartbeat {
        connection.send_heartbeat().map_err(session_failure)?;
        state.heartbeat_deadline = Some(started + config.session_limits.response_timeout);
    }
    loop {
        if stop.load(Ordering::Acquire) {
            return Ok(());
        }
        let now = Instant::now();
        if let Some(invalidation) = silence_invalidation(&state, config, now) {
            return Err(invalidation);
        }
        let deadline = match fault {
            RithmicAuthorizedSilenceEvidenceFault::Heartbeat => state
                .heartbeat_deadline
                .unwrap_or(started + config.session_limits.response_timeout),
            RithmicAuthorizedSilenceEvidenceFault::Message => {
                started + config.message_silence_timeout
            }
        };
        thread::sleep(deadline.saturating_duration_since(now).min(POLL_INTERVAL));
    }
}

pub(super) fn silence_invalidation(
    state: &DirectSessionState,
    config: &RithmicProviderConfig,
    now: Instant,
) -> Option<(ProviderInvalidationReason, RetryDisposition)> {
    if now.duration_since(state.last_message) >= config.message_silence_timeout {
        return Some((
            ProviderInvalidationReason::MessageSilence,
            RetryDisposition::Transient,
        ));
    }
    state
        .heartbeat_deadline
        .filter(|deadline| now >= *deadline)
        .map(|_| {
            (
                ProviderInvalidationReason::HeartbeatSilence,
                RetryDisposition::Transient,
            )
        })
}

pub(super) fn heartbeat_transport_rtt_nanos(
    state: &DirectSessionState,
    received_at: Instant,
) -> Option<u64> {
    let deadline = state.heartbeat_deadline?;
    let sent_at = deadline.checked_sub(state.response_timeout)?;
    let nanos = received_at.saturating_duration_since(sent_at).as_nanos();
    Some(u64::try_from(nanos).unwrap_or(u64::MAX).max(1))
}

fn handle_market_message(
    connection: &mut crate::RithmicTickerConnection,
    message: DecodedMarketMessage,
    output: SessionOutput<'_>,
    state: &mut DirectSessionState,
    canonical: &mut CanonicalSessionState,
) -> Result<bool, (ProviderInvalidationReason, RetryDisposition)> {
    let response_timeout = state.response_timeout;
    let SessionOutput {
        generation,
        emitter,
        stop,
    } = output;
    // Only a completion for the instrument being added advances its
    // subscription; any other completion answers an in-session
    // resnapshot. An unattributed completion is left to the canonical
    // books to attribute. Accepted or refused, the market data is
    // installed and the book recovers or disables order-level depth.
    let completes_pending_snapshot =
        if let DecodedMarketMessage::DepthByOrderSnapshot(DepthByOrderSnapshotMessage::Complete {
            identity,
            ..
        }) = &message
            && let Some(plan) = state.catalog.pending_subscription.as_ref()
            && let SubscriptionPhase::SubscribeDepthSnapshot(index) = plan.phase
        {
            let instrument = plan.added.get(index).ok_or_else(malformed)?;
            identity
                .as_ref()
                .is_none_or(|identity| instrument.identity_matches(identity))
        } else {
            false
        };
    let received_unix_nanos = unix_nanos_now()?;
    if let Some(event) = canonical.convert(message, state.source_ordinal, received_unix_nanos)?
        && !emitter.send(ProviderSessionEvent::Market { generation, event })
    {
        stop.store(true, Ordering::Release);
        return Ok(false);
    }
    for event in canonical.take_extra_events() {
        if !emitter.send(ProviderSessionEvent::Market { generation, event }) {
            stop.store(true, Ordering::Release);
            return Ok(false);
        }
    }
    for instrument in canonical.take_depth_resnapshots() {
        connection
            .request_depth_by_order_snapshot(instrument.depth_snapshot_request())
            .map_err(session_failure)?;
    }
    if completes_pending_snapshot {
        let complete = {
            let Some(plan) = state.catalog.pending_subscription.as_mut() else {
                return Err(malformed());
            };
            let SubscriptionPhase::SubscribeDepthSnapshot(index) = plan.phase else {
                return Err(malformed());
            };
            advance_added_subscription(connection, plan, index, canonical, response_timeout)?
        };
        if complete {
            finish_subscription(&mut state.catalog.pending_subscription, generation, emitter)?;
        }
    }
    Ok(true)
}

fn handle_control_message(
    connection: &mut crate::RithmicTickerConnection,
    message: &DecodedControlMessage,
    output: SessionOutput<'_>,
    state: &mut DirectSessionState,
    canonical: &mut CanonicalSessionState,
) -> Result<bool, (ProviderInvalidationReason, RetryDisposition)> {
    let SessionOutput {
        generation,
        emitter,
        stop,
    } = output;
    match message {
        DecodedControlMessage::MarketDataSubscription { accepted }
            if state.catalog.pending_subscription.is_some() =>
        {
            advance_subscription(
                connection,
                output,
                SubscriptionAcknowledgement::MarketData(*accepted),
                &mut state.catalog.pending_subscription,
                canonical,
                state.response_timeout,
            )?;
        }
        DecodedControlMessage::DepthByOrderSubscription { accepted }
            if state.catalog.pending_subscription.is_some() =>
        {
            advance_subscription(
                connection,
                output,
                SubscriptionAcknowledgement::DepthByOrder(*accepted),
                &mut state.catalog.pending_subscription,
                canonical,
                state.response_timeout,
            )?;
        }
        DecodedControlMessage::Heartbeat { accepted: true, .. } => {
            let received_at = Instant::now();
            let transport_rtt_nanos = heartbeat_transport_rtt_nanos(state, received_at);
            state.heartbeat_deadline = None;
            if !emitter.send(ProviderSessionEvent::Heartbeat {
                generation,
                received_unix_nanos: unix_nanos_now()?,
                transport_rtt_nanos,
            }) {
                stop.store(true, Ordering::Release);
                return Ok(false);
            }
        }
        DecodedControlMessage::ForcedLogout => {
            return Err((
                ProviderInvalidationReason::SessionReplaced,
                RetryDisposition::Terminal,
            ));
        }

        DecodedControlMessage::MarketDataSubscription { .. }
        | DecodedControlMessage::DepthByOrderSubscription { .. }
        | DecodedControlMessage::Heartbeat {
            accepted: false, ..
        }
        | DecodedControlMessage::Reject
        | DecodedControlMessage::Logout { .. } => {
            diagnostic!("Aeris Rithmic ignoring out-of-phase control frame during active session");
        }
        _ => return Err(malformed()),
    }
    Ok(true)
}

fn handle_session_message(
    connection: &mut crate::RithmicTickerConnection,
    message: RithmicSessionMessage,
    output: SessionOutput<'_>,
    state: &mut DirectSessionState,
    canonical: &mut CanonicalSessionState,
) -> Result<bool, (ProviderInvalidationReason, RetryDisposition)> {
    let SessionOutput {
        generation,
        emitter,
        stop,
    } = output;
    match message {
        RithmicSessionMessage::Catalog(message) => {
            handle_catalog_message(
                connection,
                message,
                output,
                &mut state.catalog,
                canonical,
                state.response_timeout,
            )?;
        }
        RithmicSessionMessage::Market(message) => {
            if !handle_market_message(connection, message, output, state, canonical)? {
                return Ok(false);
            }
        }
        RithmicSessionMessage::Control(message) => {
            if !handle_control_message(connection, &message, output, state, canonical)? {
                return Ok(false);
            }
        }
        RithmicSessionMessage::History(_) => return Err(malformed()),
    }
    for event in canonical.take_order_level_resets(state.source_ordinal, unix_nanos_now()?)? {
        if !emitter.send(ProviderSessionEvent::Market { generation, event }) {
            stop.store(true, Ordering::Release);
            return Ok(false);
        }
    }
    Ok(true)
}

fn begin_search(
    connection: &mut crate::RithmicTickerConnection,
    request: &super::RithmicSymbolSearch,
    output: SessionOutput<'_>,
    state: &mut CatalogCommandState,
    response_timeout: Duration,
) -> Result<bool, (ProviderInvalidationReason, RetryDisposition)> {
    let SessionOutput {
        generation: session_generation,
        emitter,
        ..
    } = output;
    let collector =
        SymbolSearchCollector::try_new(request.collection_request()).map_err(|_| malformed())?;
    if let Err(error) = connection.search_symbols(request.protocol_request()) {
        let rejection = search_command_failure(error)?;
        if !send_rejection(
            emitter,
            session_generation,
            request.search_generation,
            rejection,
        ) {
            return Err((
                ProviderInvalidationReason::QueueOverflow,
                RetryDisposition::Transient,
            ));
        }
        return Ok(false);
    }
    state.pending_catalog = Some(PendingCatalogCommand::Search {
        generation: request.search_generation,
        collector,
        deadline: Instant::now() + response_timeout,
    });
    Ok(true)
}

fn begin_product_listing(
    connection: &mut crate::RithmicTickerConnection,
    listing: super::RithmicProductListing,
    output: SessionOutput<'_>,
    state: &mut CatalogCommandState,
    response_timeout: Duration,
) -> Result<bool, (ProviderInvalidationReason, RetryDisposition)> {
    let SessionOutput {
        generation: session_generation,
        emitter,
        ..
    } = output;
    let collector =
        ProductCodeCollector::try_new(listing.maximum_results()).map_err(|_| malformed())?;
    if let Err(error) = connection.list_product_codes() {
        let rejection = search_command_failure(error)?;
        if !send_rejection(emitter, session_generation, listing.generation(), rejection) {
            return Err((
                ProviderInvalidationReason::QueueOverflow,
                RetryDisposition::Transient,
            ));
        }
        return Ok(false);
    }
    state.pending_catalog = Some(PendingCatalogCommand::Products {
        generation: listing.generation(),
        collector,
        deadline: Instant::now() + response_timeout,
    });
    Ok(true)
}

fn process_session_commands(
    connection: &mut crate::RithmicTickerConnection,
    commands: &Receiver<RithmicSessionCommand>,
    output: SessionOutput<'_>,
    state: &mut CatalogCommandState,
    canonical: &mut CanonicalSessionState,
    response_timeout: Duration,
) -> Result<(), (ProviderInvalidationReason, RetryDisposition)> {
    let SessionOutput {
        generation: session_generation,
        emitter,
        ..
    } = output;
    for _ in 0..SESSION_COMMAND_BATCH {
        let command = match commands.try_recv() {
            Ok(command) => command,
            Err(TryRecvError::Empty | TryRecvError::Disconnected) => return Ok(()),
        };
        match command {
            RithmicSessionCommand::Search(request) => {
                if begin_search(connection, &request, output, state, response_timeout)? {
                    return Ok(());
                }
            }
            RithmicSessionCommand::ListProducts(listing) => {
                if begin_product_listing(connection, listing, output, state, response_timeout)? {
                    return Ok(());
                }
            }
            RithmicSessionCommand::Select(selection) => {
                if let Some(reason) = state.selection_rejection(&selection) {
                    if !send_rejection(
                        emitter,
                        session_generation,
                        selection.selection_generation,
                        reason,
                    ) {
                        return Ok(());
                    }
                    continue;
                }
                connection
                    .request_instrument_reference(InstrumentReferenceRequest {
                        symbol: &selection.symbol,
                        exchange: market_data_exchange(&selection.exchange),
                    })
                    .map_err(session_failure)?;
                state.pending_catalog = Some(PendingCatalogCommand::Reference {
                    selection,
                    deadline: Instant::now() + response_timeout,
                });
                return Ok(());
            }
            RithmicSessionCommand::ReplaceSubscriptions(instruments) => {
                state.pending_subscription = start_subscription_replacement(
                    connection,
                    &instruments,
                    None,
                    canonical,
                    output,
                    response_timeout,
                )?;
                return Ok(());
            }
        }
    }
    Ok(())
}

pub(super) fn search_command_failure(
    error: RithmicSessionError,
) -> Result<RithmicCatalogRejection, (ProviderInvalidationReason, RetryDisposition)> {
    if error == RithmicSessionError::RequestInFlight {
        Ok(RithmicCatalogRejection::SearchRejected)
    } else {
        Err(session_failure(error))
    }
}

fn handle_catalog_message(
    connection: &mut crate::RithmicTickerConnection,
    message: DecodedCatalogMessage,
    output: SessionOutput<'_>,
    state: &mut CatalogCommandState,
    canonical: &mut CanonicalSessionState,
    response_timeout: Duration,
) -> Result<(), (ProviderInvalidationReason, RetryDisposition)> {
    let SessionOutput {
        generation: session_generation,
        emitter,
        ..
    } = output;
    let Some(pending) = state.pending_catalog.as_mut() else {
        diagnostic!("Aeris Rithmic ignoring late catalog frame with no pending catalog command");
        return Ok(());
    };
    match pending {
        PendingCatalogCommand::Search {
            generation,
            collector,
            ..
        } => finish_search(collector.accept(message), *generation, output, state),
        PendingCatalogCommand::Products {
            generation,
            collector,
            ..
        } => finish_product_listing(
            collector.accept(message),
            *generation,
            session_generation,
            emitter,
            state,
        ),
        PendingCatalogCommand::Reference { .. } => finish_reference(
            connection,
            message,
            output,
            state,
            canonical,
            response_timeout,
        ),
    }
}

fn finish_search(
    result: Result<
        CollectionProgress<crate::CollectedSymbols, DecodedCatalogMessage>,
        CollectorError,
    >,
    search_generation: NonZeroUsize,
    output: SessionOutput<'_>,
    state: &mut CatalogCommandState,
) -> Result<(), (ProviderInvalidationReason, RetryDisposition)> {
    let SessionOutput {
        generation: session_generation,
        emitter,
        ..
    } = output;
    match result {
        Ok(CollectionProgress::Pending) => Ok(()),
        Ok(CollectionProgress::Complete(symbols)) => {
            state.retain_search(search_generation, &symbols);
            state.pending_catalog = None;
            if !emitter.send_catalog(RithmicCatalogEvent::SearchCompleted {
                session_generation,
                search_generation,
                symbols,
            }) {
                return Err((
                    ProviderInvalidationReason::QueueOverflow,
                    RetryDisposition::Transient,
                ));
            }
            Ok(())
        }
        Err(CollectorError::Rejected) => {
            state.pending_catalog = None;
            send_rejection(
                emitter,
                session_generation,
                search_generation,
                RithmicCatalogRejection::SearchRejected,
            );
            Ok(())
        }
        Ok(CollectionProgress::Unhandled(_)) => Err(malformed()),
        Err(error) => {
            diagnostic!("Aeris Rithmic symbol search response was invalid: {error:?}");
            Err(malformed())
        }
    }
}

fn finish_reference(
    connection: &mut crate::RithmicTickerConnection,
    message: DecodedCatalogMessage,
    output: SessionOutput<'_>,
    state: &mut CatalogCommandState,
    canonical: &mut CanonicalSessionState,
    response_timeout: Duration,
) -> Result<(), (ProviderInvalidationReason, RetryDisposition)> {
    let SessionOutput {
        generation: session_generation,
        emitter,
        ..
    } = output;
    let DecodedCatalogMessage::InstrumentReference(reference) = message else {
        return Err(malformed());
    };
    let Some(PendingCatalogCommand::Reference { selection, .. }) = state.pending_catalog.take()
    else {
        return Err(malformed());
    };
    let Some(reference) = reference else {
        send_rejection(
            emitter,
            session_generation,
            selection.selection_generation,
            RithmicCatalogRejection::InstrumentUnavailable,
        );
        return Ok(());
    };
    let fallback_class = state.retained_instrument_class(&selection);
    let instrument = selected_instrument_with_fallback(&selection, reference, fallback_class)?;
    if selection.mode == RithmicSelectionMode::ReferenceOnly {
        if !emitter.send_catalog(RithmicCatalogEvent::SelectionInstalled {
            session_generation,
            selection_generation: selection.selection_generation,
            instrument: instrument.descriptor,
            entitlement_id: instrument.entitlement_id,
        }) {
            return Err((
                ProviderInvalidationReason::QueueOverflow,
                RetryDisposition::Transient,
            ));
        }
        return Ok(());
    }
    let target = [instrument];
    state.pending_subscription = start_subscription_replacement(
        connection,
        &target,
        Some(selection),
        canonical,
        output,
        response_timeout,
    )?;
    Ok(())
}

fn finish_product_listing(
    progress: Result<
        CollectionProgress<crate::CollectedProducts, DecodedCatalogMessage>,
        CollectorError,
    >,
    listing_generation: NonZeroUsize,
    session_generation: SessionGeneration,
    emitter: &SessionEmitter,
    state: &mut CatalogCommandState,
) -> Result<(), (ProviderInvalidationReason, RetryDisposition)> {
    match progress {
        Ok(CollectionProgress::Pending) => Ok(()),
        Ok(CollectionProgress::Complete(products)) => {
            state.pending_catalog = None;
            if !emitter.send_catalog(RithmicCatalogEvent::ProductsListed {
                session_generation,
                listing_generation,
                products,
            }) {
                return Err((
                    ProviderInvalidationReason::QueueOverflow,
                    RetryDisposition::Transient,
                ));
            }
            Ok(())
        }
        Err(CollectorError::Rejected) => {
            state.pending_catalog = None;
            send_rejection(
                emitter,
                session_generation,
                listing_generation,
                RithmicCatalogRejection::SearchRejected,
            );
            Ok(())
        }
        Ok(CollectionProgress::Unhandled(_)) => Err(malformed()),
        Err(error) => {
            diagnostic!("Aeris Rithmic product listing response was invalid: {error:?}");
            Err(malformed())
        }
    }
}

fn start_subscription_replacement(
    connection: &mut crate::RithmicTickerConnection,
    target: &[RithmicProviderInstrument],
    selection: Option<RithmicInstrumentSelection>,
    canonical: &mut CanonicalSessionState,
    output: SessionOutput<'_>,
    response_timeout: Duration,
) -> Result<Option<PendingSubscription>, (ProviderInvalidationReason, RetryDisposition)> {
    let SessionOutput {
        generation: session_generation,
        emitter,
        ..
    } = output;
    validate_provider_instruments(target).map_err(|_| malformed())?;
    let removed = canonical
        .instruments()
        .iter()
        .filter(|current| !target.contains(current))
        .cloned()
        .collect::<Vec<_>>();
    let added = target
        .iter()
        .filter(|requested| !canonical.instruments().contains(requested))
        .cloned()
        .collect::<Vec<_>>();
    if removed.is_empty() && added.is_empty() {
        if let Some(selection) = selection.as_ref() {
            let instrument = target.first().cloned().ok_or_else(malformed)?;
            emit_selection_installed(emitter, session_generation, selection, instrument)?;
        }
        return Ok(None);
    }
    let phase = if let Some(instrument) = removed.first() {
        connection
            .update_market_data(subscription_request(
                instrument,
                SubscriptionAction::Unsubscribe,
            ))
            .map_err(session_failure)?;
        SubscriptionPhase::UnsubscribeMarket(0)
    } else {
        begin_added_subscription(connection, &added, 0, canonical)?;
        SubscriptionPhase::SubscribeMarket(0)
    };
    let selection = selection.zip(target.first().cloned());
    Ok(Some(PendingSubscription {
        selection,
        removed,
        added,
        phase,
        deadline: Instant::now() + response_timeout,
    }))
}

fn advance_subscription(
    connection: &mut crate::RithmicTickerConnection,
    output: SessionOutput<'_>,
    acknowledgement: SubscriptionAcknowledgement,
    pending: &mut Option<PendingSubscription>,
    canonical: &mut CanonicalSessionState,
    response_timeout: Duration,
) -> Result<(), (ProviderInvalidationReason, RetryDisposition)> {
    let SessionOutput {
        generation: session_generation,
        emitter,
        ..
    } = output;
    let complete = {
        let Some(plan) = pending.as_mut() else {
            return Err(malformed());
        };
        // A refused order-level subscription keeps the instrument's other
        // streams; only its order levels stay off.
        let order_levels_refused = matches!(
            (plan.phase, acknowledgement),
            (
                SubscriptionPhase::SubscribeDepth(_),
                SubscriptionAcknowledgement::DepthByOrder(false)
            )
        );
        // On L1-only entitlements, a rejected market-data subscription that
        // requested ORDER_BOOK downgrades cleanly to L1 (LAST_TRADE + BBO)
        // instead of tearing down the entire ticker session.
        if let (
            SubscriptionPhase::SubscribeMarket(index),
            SubscriptionAcknowledgement::MarketData(false),
        ) = (plan.phase, acknowledgement)
            && let Some(instrument) = plan.added.get_mut(index)
            && let Some(fallback) = instrument.subscription.level_one_fallback()
        {
            diagnostic!(
                "Aeris Rithmic dynamic L2 order-book subscription rejected for {}; retrying L1-only without dropping session",
                instrument.descriptor.instrument_id
            );
            instrument.subscription = fallback;
            instrument.order_levels = false;
            canonical.refuse_order_levels(&instrument.descriptor.instrument_id);
            connection
                .update_market_data(instrument.as_request())
                .map_err(session_failure)?;
            plan.deadline = Instant::now() + response_timeout;
            return Ok(());
        }
        if !acknowledgement.accepted() && !order_levels_refused {
            return Err(refuse_subscription(plan, emitter, session_generation));
        }
        apply_subscription_ack(
            connection,
            plan,
            acknowledgement,
            canonical,
            response_timeout,
            order_levels_refused,
        )?
    };
    if complete {
        finish_subscription(pending, session_generation, emitter)?;
    }
    Ok(())
}

fn apply_subscription_ack(
    connection: &mut crate::RithmicTickerConnection,
    plan: &mut PendingSubscription,
    acknowledgement: SubscriptionAcknowledgement,
    canonical: &mut CanonicalSessionState,
    response_timeout: Duration,
    order_levels_refused: bool,
) -> Result<bool, (ProviderInvalidationReason, RetryDisposition)> {
    Ok(match (plan.phase, acknowledgement) {
        (
            SubscriptionPhase::UnsubscribeMarket(index),
            SubscriptionAcknowledgement::MarketData(_),
        ) => {
            let instrument = plan.removed.get(index).ok_or_else(malformed)?;
            if instrument.order_levels {
                connection
                    .update_depth_by_order(
                        instrument.depth_request(SubscriptionAction::Unsubscribe),
                    )
                    .map_err(session_failure)?;
                plan.phase = SubscriptionPhase::UnsubscribeDepth(index);
                plan.deadline = Instant::now() + response_timeout;
                false
            } else {
                advance_removed_unsubscribe(connection, plan, index, canonical, response_timeout)?
            }
        }
        (
            SubscriptionPhase::UnsubscribeDepth(index),
            SubscriptionAcknowledgement::DepthByOrder(_),
        ) => advance_removed_unsubscribe(connection, plan, index, canonical, response_timeout)?,
        (SubscriptionPhase::SubscribeMarket(index), SubscriptionAcknowledgement::MarketData(_)) => {
            let instrument = plan.added.get(index).ok_or_else(malformed)?;
            if instrument.order_levels {
                connection
                    .update_depth_by_order(instrument.depth_request(SubscriptionAction::Subscribe))
                    .map_err(session_failure)?;
                plan.phase = SubscriptionPhase::SubscribeDepth(index);
                plan.deadline = Instant::now() + response_timeout;
                false
            } else {
                advance_added_subscription(connection, plan, index, canonical, response_timeout)?
            }
        }
        (SubscriptionPhase::SubscribeDepth(index), _) if order_levels_refused => {
            let instrument = plan.added.get(index).ok_or_else(malformed)?;
            canonical.refuse_order_levels(&instrument.descriptor.instrument_id);
            advance_added_subscription(connection, plan, index, canonical, response_timeout)?
        }
        (
            SubscriptionPhase::SubscribeDepth(index),
            SubscriptionAcknowledgement::DepthByOrder(_),
        ) => {
            let instrument = plan.added.get(index).ok_or_else(malformed)?;
            connection
                .request_depth_by_order_snapshot(instrument.depth_snapshot_request())
                .map_err(session_failure)?;
            canonical.mark_depth_snapshot_requested(&instrument.descriptor.instrument_id);
            plan.phase = SubscriptionPhase::SubscribeDepthSnapshot(index);
            plan.deadline = Instant::now() + response_timeout;
            false
        }
        _ => return Err(malformed()),
    })
}

/// A refused market-data subscription replaces the session; the pending
/// selection, if any, learns it was rejected.
fn refuse_subscription(
    plan: &PendingSubscription,
    emitter: &SessionEmitter,
    session_generation: SessionGeneration,
) -> (ProviderInvalidationReason, RetryDisposition) {
    if let Some((selection, _)) = plan.selection.as_ref() {
        send_rejection(
            emitter,
            session_generation,
            selection.selection_generation,
            RithmicCatalogRejection::SubscriptionRejected,
        );
    }
    (
        ProviderInvalidationReason::Transport,
        RetryDisposition::Transient,
    )
}

fn begin_added_subscription(
    connection: &mut crate::RithmicTickerConnection,
    added: &[RithmicProviderInstrument],
    index: usize,
    canonical: &mut CanonicalSessionState,
) -> Result<(), (ProviderInvalidationReason, RetryDisposition)> {
    let instrument = added.get(index).ok_or_else(malformed)?;
    canonical.add_instrument_before_depth_snapshot(instrument.clone())?;
    connection
        .update_market_data(subscription_request(
            instrument,
            SubscriptionAction::Subscribe,
        ))
        .map_err(session_failure)
}

fn advance_removed_unsubscribe(
    connection: &mut crate::RithmicTickerConnection,
    plan: &mut PendingSubscription,
    index: usize,
    canonical: &mut CanonicalSessionState,
    response_timeout: Duration,
) -> Result<bool, (ProviderInvalidationReason, RetryDisposition)> {
    let removed = plan.removed.get(index).ok_or_else(malformed)?;
    canonical.remove_instrument(&removed.descriptor.instrument_id);
    let next = index + 1;
    if let Some(instrument) = plan.removed.get(next) {
        connection
            .update_market_data(subscription_request(
                instrument,
                SubscriptionAction::Unsubscribe,
            ))
            .map_err(session_failure)?;
        plan.phase = SubscriptionPhase::UnsubscribeMarket(next);
        plan.deadline = Instant::now() + response_timeout;
        return Ok(false);
    }
    if !plan.added.is_empty() {
        begin_added_subscription(connection, &plan.added, 0, canonical)?;
        plan.phase = SubscriptionPhase::SubscribeMarket(0);
        plan.deadline = Instant::now() + response_timeout;
        return Ok(false);
    }
    Ok(true)
}

fn advance_added_subscription(
    connection: &mut crate::RithmicTickerConnection,
    plan: &mut PendingSubscription,
    index: usize,
    canonical: &mut CanonicalSessionState,
    response_timeout: Duration,
) -> Result<bool, (ProviderInvalidationReason, RetryDisposition)> {
    let next = index + 1;
    if plan.added.get(next).is_some() {
        begin_added_subscription(connection, &plan.added, next, canonical)?;
        plan.phase = SubscriptionPhase::SubscribeMarket(next);
        plan.deadline = Instant::now() + response_timeout;
        Ok(false)
    } else {
        Ok(true)
    }
}

fn finish_subscription(
    pending: &mut Option<PendingSubscription>,
    session_generation: SessionGeneration,
    emitter: &SessionEmitter,
) -> Result<(), (ProviderInvalidationReason, RetryDisposition)> {
    let plan = pending.take().ok_or_else(malformed)?;
    if let Some((selection, instrument)) = plan.selection {
        emit_selection_installed(emitter, session_generation, &selection, instrument)?;
    }
    Ok(())
}

fn emit_selection_installed(
    emitter: &SessionEmitter,
    session_generation: SessionGeneration,
    selection: &RithmicInstrumentSelection,
    instrument: RithmicProviderInstrument,
) -> Result<(), (ProviderInvalidationReason, RetryDisposition)> {
    if emitter.send_catalog(RithmicCatalogEvent::SelectionInstalled {
        session_generation,
        selection_generation: selection.selection_generation,
        instrument: instrument.descriptor,
        entitlement_id: instrument.entitlement_id,
    }) {
        Ok(())
    } else {
        Err((
            ProviderInvalidationReason::QueueOverflow,
            RetryDisposition::Transient,
        ))
    }
}

#[cfg(test)]
pub(super) fn selected_instrument(
    selection: &RithmicInstrumentSelection,
    reference: InstrumentReference,
) -> Result<RithmicProviderInstrument, (ProviderInvalidationReason, RetryDisposition)> {
    selected_instrument_with_fallback(selection, reference, None)
}

fn selected_instrument_with_fallback(
    selection: &RithmicInstrumentSelection,
    reference: InstrumentReference,
    fallback_instrument_class: Option<aeris_instruments::InstrumentClass>,
) -> Result<RithmicProviderInstrument, (ProviderInvalidationReason, RetryDisposition)> {
    if reference.symbol != selection.symbol
        || reference.exchange != market_data_exchange(&selection.exchange)
    {
        return Err(malformed());
    }
    let instrument_id = crate::rithmic_instrument_id(&reference.exchange, &reference.symbol);
    let price_scale = reference.price_precision.unwrap_or(0);
    let price_increment = reference
        .minimum_price_change
        .filter(|value| *value > 0.0)
        .and_then(|value| fixed_reference_increment(value, price_scale));
    let point_value = reference
        .single_point_value
        .filter(|value| *value > 0.0)
        .and_then(fixed_reference_value);
    let expiration_date = reference
        .expiration_date
        .as_deref()
        .and_then(normalize_reference_date);
    let instrument_class = reference
        .instrument_type
        .as_deref()
        .and_then(crate::session_contract::parse_instrument_class)
        .or(fallback_instrument_class);
    let contract = (point_value.is_some()
        || reference.currency.is_some()
        || expiration_date.is_some()
        || instrument_class.is_some())
    .then(|| {
        Box::new(InstrumentContractMetadata {
            point_value,
            currency: reference.currency,
            expiration_date,
            first_notice_date: None,
            last_trade_date: None,
            instrument_class,
        })
    });
    let descriptor = InstrumentDescriptor {
        instrument_id,
        // A contract is labelled by its symbol alone; the reference data's long name
        // ("Front Month for ES - ESZ6.CME") is description, not a label.
        provider_symbol: reference.symbol.clone(),
        display_symbol: reference.symbol,
        venue_id: reference.exchange,
        price_scale,
        quantity_scale: 0,
        price_increment,
        contract,
    };
    if descriptor.validate().is_err() {
        return Err(malformed());
    }
    Ok(RithmicProviderInstrument {
        descriptor,
        entitlement_id: selection.entitlement_id.clone(),
        subscription: selection.subscription,
        // A selection installs no order-level demand; realtime demand adds it.
        order_levels: false,
    })
}

/// Preserves the provider's finite decimal value using the shortest decimal
/// representation that round-trips to the received IEEE-754 value.
fn fixed_reference_value(value: f64) -> Option<(i64, u8)> {
    if !value.is_finite() || value <= 0.0 {
        return None;
    }
    let rendered = value.to_string();
    if rendered.contains(['e', 'E']) {
        return None;
    }
    let (whole, fraction) = rendered.split_once('.').unwrap_or((&rendered, ""));
    let scale = u8::try_from(fraction.len()).ok()?;
    if scale > 18 || whole.starts_with('-') {
        return None;
    }
    let digits = format!("{whole}{fraction}");
    let units = digits.parse::<i64>().ok()?;
    (units > 0).then_some((units, scale))
}

/// Rithmic reference data may carry month-only expiry labels. Trading contract dates require
/// an exact day, so only day-precise provider values cross the canonical boundary.
fn normalize_reference_date(value: &str) -> Option<String> {
    let digits = value
        .chars()
        .filter(char::is_ascii_digit)
        .collect::<String>();
    if digits.len() != 8 {
        return None;
    }
    let year = digits.get(0..4)?.parse::<u16>().ok()?;
    let month = digits.get(4..6)?.parse::<u8>().ok()?;
    let day = digits.get(6..8)?.parse::<u8>().ok()?;
    if year == 0 || !(1..=12).contains(&month) || day == 0 || day > 31 {
        return None;
    }
    Some(format!("{year:04}-{month:02}-{day:02}"))
}

/// Converts provider reference-data increments to the exact fixed-point price
/// units used by canonical depth. If the provider value cannot round-trip at
/// its declared precision, omit the presentation grid rather than guessing.
fn fixed_reference_increment(value: f64, scale: u8) -> Option<i64> {
    if !value.is_finite() || value <= 0.0 || scale > 18 {
        return None;
    }
    let rendered = format!("{value:.precision$}", precision = usize::from(scale));
    let round_trip = rendered.parse::<f64>().ok()?;
    let tolerance = f64::EPSILON * value.abs().max(1.0) * 4.0;
    if (round_trip - value).abs() > tolerance {
        return None;
    }
    let increment = rendered.replace('.', "").parse::<i64>().ok()?;
    (increment > 0).then_some(increment)
}

pub(super) fn market_data_exchange(catalog_exchange: &str) -> &str {
    catalog_exchange
        .strip_suffix("-Delayed")
        .unwrap_or(catalog_exchange)
}

fn subscription_request(
    instrument: &RithmicProviderInstrument,
    action: SubscriptionAction,
) -> MarketDataSubscription<'_> {
    MarketDataSubscription {
        action,
        ..instrument.as_request()
    }
}

fn send_rejection(
    emitter: &SessionEmitter,
    session_generation: SessionGeneration,
    command_generation: NonZeroUsize,
    reason: RithmicCatalogRejection,
) -> bool {
    emitter.send_catalog(RithmicCatalogEvent::CommandRejected {
        session_generation: Some(session_generation),
        command_generation,
        reason,
    })
}
