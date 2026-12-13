use super::{
    BTreeMap, BarSeriesKey, CONSUMER_SERIES_QUEUE_CAPACITY, CONSUMER_TAPE_UPDATE_CAPACITY,
    ClientId, ConsumerEvents, ConsumerId, Coordinator, DemandWaiter, EngineError, EngineFaultCode,
    FailureStage, GenerationId, HISTORY_UNAVAILABLE_LIVE_DETAIL,
    HISTORY_UNAVAILABLE_WAITING_DETAIL, ProviderGeneration, ProviderOrderBook,
    REALTIME_DRAIN_BUDGET, Reply, SeriesLoadState, SeriesTailOperation, TapeStreamCursor,
    authorize_consumer,
};
use crate::{
    MarketConsumerEvent, MarketDemandError, MarketDemandErrorScope, MarketOrderBookSnapshot,
    MarketRuntimeEvent, MarketSeriesState, MarketStudyOutputsInvalidated, MarketStudyRemoved,
    MarketTradeTapeOperation, MarketTradeTapeUpdate,
};
use aeris_observability::diagnostic;
use std::sync::Arc;

pub(super) fn fail_waiters(
    events: &mut BTreeMap<ConsumerId, ConsumerEvents>,
    waiters: Vec<DemandWaiter>,
    series: &BarSeriesKey,
    stage: FailureStage,
    detail: &str,
) {
    for waiter in waiters {
        if let Some(events) = events.get_mut(&waiter.consumer_id) {
            events.series_state = Some(series_state(
                waiter.consumer_id,
                waiter.generation,
                series.clone(),
                SeriesLoadState::Failed,
                Some(detail.to_string()),
            ));
            events.demand_error = Some(MarketRuntimeEvent::DemandError(MarketDemandError {
                consumer_id: waiter.consumer_id,
                generation: waiter.generation,
                scope: MarketDemandErrorScope::Series,
                code: EngineFaultCode::Retryable,
                stage,
                detail: detail.to_string(),
                series: Some(series.clone()),
                cause: failure_stage_cause(stage).to_string(),
                elapsed_millis: Some(
                    u64::try_from(waiter.started_at.elapsed().as_millis()).unwrap_or(u64::MAX),
                ),
            }));
        }
    }
}

pub(super) const fn failure_stage_cause(stage: FailureStage) -> &'static str {
    match stage {
        FailureStage::ProviderHistory => "provider history did not produce usable canonical bars",
        FailureStage::CanonicalValidation => "market data failed canonical validation",
        FailureStage::MemoryInstall => "validated market data could not enter bounded memory",
        FailureStage::Aggregation => "canonical events could not be aggregated",
        FailureStage::Handoff => "history and realtime state could not be joined safely",
        FailureStage::Publication => "validated market state could not be published",
        FailureStage::ChartInstall => "desktop presentation rejected the engine publication",
        FailureStage::ProviderRealtime => "provider realtime delivery was interrupted",
        FailureStage::Unspecified => "the owning processing stage is unavailable",
    }
}

pub(super) const fn engine_install_failure_stage(error: &EngineError) -> FailureStage {
    match error {
        EngineError::EmptySeries
        | EngineError::DiscontinuousSeries { .. }
        | EngineError::NonIncreasingSeriesTime
        | EngineError::ConflictingSeriesGeneration(_)
        | EngineError::InvalidMarketData(_) => FailureStage::CanonicalValidation,
        _ => FailureStage::MemoryInstall,
    }
}

pub(super) fn publish_ready(
    events: &mut ConsumerEvents,
    publication: &crate::engine::ConsumerPublication,
) {
    publish_state(events, publication, SeriesLoadState::Ready, None);
}

pub(super) fn publish_state(
    events: &mut ConsumerEvents,
    publication: &crate::engine::ConsumerPublication,
    state: SeriesLoadState,
    detail: Option<&str>,
) {
    events.publish_snapshot(snapshot_message(publication));
    events.series_state = Some(series_state_payload(
        publication.consumer_id,
        publication.generation,
        publication.snapshot.series.clone(),
        state,
        detail.map(str::to_string),
    ));
}

pub(super) fn snapshot_message(
    publication: &crate::engine::ConsumerPublication,
) -> MarketRuntimeEvent {
    MarketRuntimeEvent::SeriesSnapshot(publication.clone())
}

pub(super) fn series_update_message(
    publication: &crate::engine::ConsumerSeriesUpdate,
) -> MarketRuntimeEvent {
    MarketRuntimeEvent::SeriesUpdate(publication.clone())
}

pub(super) fn order_book_snapshot(
    consumer_id: ConsumerId,
    generation: GenerationId,
    order_book: &ProviderOrderBook,
    display_depth: Option<&crate::MarketDisplayDepth>,
    order_levels_demanded: bool,
) -> MarketRuntimeEvent {
    let top_of_book_only = order_book.publishes_top_of_book_only();
    let mut publication = if top_of_book_only {
        order_book.book.header_publication()
    } else {
        order_book.book.publication()
    };
    if publication.provider_id.is_empty() {
        publication
            .provider_id
            .clone_from(&order_book.instrument.provider);
        publication
            .instrument_id
            .clone_from(&order_book.instrument.instrument_id);
        publication
            .entitlement_id
            .clone_from(&order_book.instrument.entitlement_id);
        publication.session_generation = order_book.instrument.session_generation;
    }
    if top_of_book_only
        && let Some(quote) = order_book.top_of_book.as_ref()
        && quote.metadata.session_generation > publication.session_generation
    {
        // A retained image keeps the provider session it was captured in. The live
        // quote is fenced to the current session, and an older image watermark
        // cannot order it.
        publication.session_generation = quote.metadata.session_generation;
        publication.source_watermark = 0;
    }
    let provider_generation = publication.session_generation;
    if order_book.trade_session_generation == provider_generation
        && !order_book.is_depth_unsubscribed()
    {
        publication
            .traded_volumes
            .clone_from(&order_book.traded_volumes);
        publication.trade_source_watermark = order_book.last_trade_source_sequence;
    }
    publication.top_of_book_only = top_of_book_only;
    project_best_prices(order_book, &mut publication);
    MarketRuntimeEvent::OrderBookSnapshot(MarketOrderBookSnapshot {
        consumer_id,
        generation,
        publication,
        display_depth: display_depth
            .filter(|display| {
                !top_of_book_only && display.provider_generation == provider_generation
            })
            .cloned(),
        order_levels: order_levels_demanded.then(|| Box::new(order_book.order_level_view())),
    })
}

fn project_best_prices(
    order_book: &ProviderOrderBook,
    publication: &mut aeris_market_data::OrderBookPublication,
) {
    if let Some(quote) = order_book
        .top_of_book
        .as_ref()
        .filter(|quote| quote.metadata.session_generation == publication.session_generation)
    {
        publication.best_bid = quote.bid;
        publication.best_ask = quote.ask;
        publication.bbo_source_watermark = quote.metadata.source_sequence;
    } else {
        // Providers without a separate BBO update retained yet still have an
        // authoritative best price in the complete L2 snapshot. Expose that
        // top level as BBO metadata without fabricating any additional depth.
        // A quote from another provider session cannot override this image.
        publication.best_bid = publication.bids.first().copied().map(Into::into);
        publication.best_ask = publication.asks.first().copied().map(Into::into);
        publication.bbo_source_watermark = publication.source_watermark;
    }
    if publication.top_of_book_only {
        publication.state = if publication.best_bid.is_some() && publication.best_ask.is_some() {
            aeris_market_data::OrderBookState::Ready
        } else {
            aeris_market_data::OrderBookState::Recovering(
                aeris_market_data::OrderBookRecoveryReason::AwaitingSnapshot,
            )
        };
    }
}

fn demands_order_levels(demand: &crate::engine::ConsumerDemand) -> bool {
    demand
        .streams
        .is_some_and(|streams| streams.contains(crate::MarketStream::OrderLevels))
}

fn demands_order_book(demand: &crate::engine::ConsumerDemand) -> bool {
    demand.streams.is_some_and(|streams| {
        streams.contains(crate::MarketStream::Quotes)
            || streams.contains(crate::MarketStream::Depth)
            || streams.contains(crate::MarketStream::OrderLevels)
    })
}

fn trade_suffix_start(
    recent_trades: &std::collections::VecDeque<crate::RetainedMarketTrade>,
    through_ordinal: u64,
) -> usize {
    let (head, tail) = recent_trades.as_slices();
    if head
        .last()
        .is_some_and(|trade| trade.ingestion_ordinal <= through_ordinal)
    {
        head.len() + tail.partition_point(|trade| trade.ingestion_ordinal <= through_ordinal)
    } else {
        head.partition_point(|trade| trade.ingestion_ordinal <= through_ordinal)
    }
}

fn tape_operation(
    recent_trades: &std::collections::VecDeque<crate::RetainedMarketTrade>,
    cursor: Option<TapeStreamCursor>,
    cached_reset: &mut Option<Arc<[crate::RetainedMarketTrade]>>,
) -> Option<MarketTradeTapeOperation> {
    let suffix_start = cursor.map_or(0, |cursor| {
        trade_suffix_start(recent_trades, cursor.through_ordinal)
    });
    if cursor.is_some() && suffix_start == recent_trades.len() {
        return None;
    }
    Some(match cursor {
        Some(cursor)
            if recent_trades
                .get(suffix_start)
                .is_some_and(|trade| trade.ingestion_ordinal == cursor.through_ordinal + 1) =>
        {
            let appended: Arc<[crate::RetainedMarketTrade]> = recent_trades
                .range(suffix_start..)
                .cloned()
                .collect::<Vec<_>>()
                .into();
            MarketTradeTapeOperation::Append {
                from_ordinal: appended[0].ingestion_ordinal,
                trades: appended,
            }
        }
        _ => {
            let full = cached_reset
                .get_or_insert_with(|| recent_trades.iter().cloned().collect::<Vec<_>>().into());
            MarketTradeTapeOperation::Reset {
                trades: Arc::clone(full),
            }
        }
    })
}

/// Queues one incremental tape update for a consumer. The first publication of
/// a selection, a provider-session
/// restart, a retained-prefix rewrite and an eviction gap each start a new
/// stream with a covering `Reset`; a continuing stream appends only the
/// trades newer than the cursor. A full queue is replaced by one covering
/// `Reset`, so a slow consumer never sees a hole in the ordinal sequence.
pub(super) fn queue_trade_tape_update(
    events: &mut ConsumerEvents,
    consumer_id: ConsumerId,
    generation: GenerationId,
    order_book: &mut ProviderOrderBook,
    cached_reset: &mut Option<Arc<[crate::RetainedMarketTrade]>>,
) {
    order_book.ensure_trade_sweeps_current();
    let (Ok(price_scale), Ok(quantity_scale)) = (
        u8::try_from(order_book.instrument.price_scale),
        u8::try_from(order_book.instrument.quantity_scale),
    ) else {
        return;
    };
    let stream = TapeStreamCursor {
        generation,
        provider_generation: order_book.trade_session_generation,
        rewrite_generation: order_book.trade_tape_rewrite_generation,
        through_ordinal: 0,
    };
    let mut cursor = events.tape_cursor.filter(|cursor| {
        cursor.generation == stream.generation
            && cursor.provider_generation == stream.provider_generation
            && cursor.rewrite_generation == stream.rewrite_generation
    });
    if events.tape_updates.len() >= CONSUMER_TAPE_UPDATE_CAPACITY {
        events.tape_updates.clear();
        cursor = None;
    }
    let recent_trades = &order_book.recent_trades;
    let Some(operation) = tape_operation(recent_trades, cursor, cached_reset) else {
        return;
    };
    let through_ordinal = recent_trades
        .back()
        .map_or(0, |trade| trade.ingestion_ordinal);
    events.tape_cursor = Some(TapeStreamCursor {
        through_ordinal,
        ..stream
    });
    events
        .tape_updates
        .push_back(MarketRuntimeEvent::TradeTapeUpdate(MarketTradeTapeUpdate {
            consumer_id,
            generation,
            provider_id: order_book.instrument.provider.clone(),
            instrument_id: order_book.instrument.instrument_id.clone(),
            entitlement_id: order_book.instrument.entitlement_id.clone(),
            provider_generation: order_book.trade_session_generation,
            revision: order_book.trade_tape_revision,
            source_watermark: order_book.last_trade_source_sequence,
            rewrite_generation: order_book.trade_tape_rewrite_generation,
            price_scale,
            quantity_scale,
            sweeps: Arc::clone(&order_book.trade_sweeps),
            operation,
        }));
}

pub(super) fn series_state(
    consumer_id: ConsumerId,
    generation: GenerationId,
    series: BarSeriesKey,
    state: SeriesLoadState,
    detail: Option<String>,
) -> MarketRuntimeEvent {
    series_state_payload(consumer_id, generation, series, state, detail)
}

pub(super) fn series_state_payload(
    consumer_id: ConsumerId,
    generation: GenerationId,
    series: BarSeriesKey,
    state: SeriesLoadState,
    detail: Option<String>,
) -> MarketRuntimeEvent {
    MarketRuntimeEvent::SeriesState(MarketSeriesState {
        consumer_id,
        generation,
        series: Some(series),
        state,
        detail,
        presentation: Some(match state {
            SeriesLoadState::Resolving => crate::SeriesPresentationStatus::Loading,
            SeriesLoadState::Ready => crate::SeriesPresentationStatus::ConnectingLive,
            SeriesLoadState::Live => crate::SeriesPresentationStatus::Live,
            SeriesLoadState::Partial => crate::SeriesPresentationStatus::Recovering,
            SeriesLoadState::Empty | SeriesLoadState::Failed | SeriesLoadState::Superseded => {
                crate::SeriesPresentationStatus::AwaitingData
            }
        }),
    })
}

impl ConsumerEvents {
    pub(super) fn has_pending(&self) -> bool {
        !self.selection_outcomes.is_empty()
            || self.catalog_ready.is_some()
            || self.provider.is_some()
            || !self.series.is_empty()
            || self.study_invalidated.is_some()
            || !self.study_outputs.is_empty()
            || !self.study_style_overlays.is_empty()
            || !self.study_scene_deltas.is_empty()
            || !self.study_alerts.is_empty()
            || self.study_removed.is_some()
            || self.series_state.is_some()
            || self.demand_error.is_some()
            || !self.price_alerts.is_empty()
            || self.order_book.is_some()
            || !self.tape_updates.is_empty()
            || self.startup_catalog_selection.is_some()
            || self.startup_catalog_search.is_some()
            || self.catalog_selection.is_some()
            || !self.catalog_search.is_empty()
            || self.catalog_screen.is_some()
            || self.catalog_scan.is_some()
    }

    pub(super) fn pop(&mut self) -> Option<MarketRuntimeEvent> {
        self.selection_outcomes
            .pop_front()
            .or_else(|| self.catalog_ready.take())
            .or_else(|| {
                self.provider
                    .take()
                    .or_else(|| self.series.pop_front())
                    .or_else(|| self.study_invalidated.take())
                    .or_else(|| self.study_outputs.pop_first().map(|(_, event)| event))
                    .or_else(|| {
                        self.study_style_overlays
                            .pop_first()
                            .map(|(_, event)| event)
                    })
                    .or_else(|| self.study_scene_deltas.pop_first().map(|(_, event)| event))
                    .or_else(|| self.study_alerts.pop_front())
                    .or_else(|| self.study_removed.take())
                    .or_else(|| self.series_state.take())
                    .or_else(|| self.demand_error.take())
                    .or_else(|| self.price_alerts.pop_front())
                    .or_else(|| self.order_book.take())
                    .or_else(|| self.tape_updates.pop_front())
                    .or_else(|| self.startup_catalog_selection.take())
                    .or_else(|| self.startup_catalog_search.take())
                    .or_else(|| self.catalog_selection.take())
                    .or_else(|| self.catalog_search.pop_first().map(|(_, event)| event))
                    .or_else(|| self.catalog_screen.take())
                    .or_else(|| self.catalog_scan.take())
            })
    }

    /// Replaces or clears the pending search answer for `provider`. Startup
    /// re-resolution keeps its one slot; interactive searches keep one per provider.
    pub(super) fn set_catalog_search(
        &mut self,
        kind: super::CommandKind,
        provider: &str,
        event: Option<MarketRuntimeEvent>,
    ) {
        if kind == super::CommandKind::StartupResolve {
            self.startup_catalog_search = event;
        } else if let Some(event) = event {
            self.catalog_search.insert(provider.to_owned(), event);
        } else {
            self.catalog_search.remove(provider);
        }
    }

    pub(super) fn catalog_selection_slot(
        &mut self,
        kind: super::CommandKind,
    ) -> &mut Option<MarketRuntimeEvent> {
        if kind == super::CommandKind::StartupResolve {
            &mut self.startup_catalog_selection
        } else {
            &mut self.catalog_selection
        }
    }

    /// The pending answer slot of a market screen or scan.
    pub(super) fn catalog_market_slot(
        &mut self,
        kind: super::CommandKind,
    ) -> &mut Option<MarketRuntimeEvent> {
        if kind == super::CommandKind::Scan {
            &mut self.catalog_scan
        } else {
            &mut self.catalog_screen
        }
    }

    /// Queues one covering snapshot, discarding everything it already covers.
    pub(super) fn publish_snapshot(&mut self, snapshot: MarketRuntimeEvent) {
        self.series.clear();
        self.series_overflowed = false;
        self.series.push_back(snapshot);
        #[cfg(feature = "probe")]
        {
            self.maximum_series_depth = self.maximum_series_depth.max(self.series.len());
        }
    }

    pub(super) fn clear_series(&mut self) {
        self.series.clear();
        self.series_overflowed = false;
    }

    /// Keeps only the newest immutable publication for one study output.
    pub(super) fn publish_study_output(&mut self, event: MarketRuntimeEvent) {
        let MarketRuntimeEvent::StudyOutputSnapshot(snapshot) = &event else {
            return;
        };
        self.study_outputs.insert(snapshot.output_id, event);
    }

    /// Keeps only the newest committed style overlay for one study instance.
    pub(super) fn publish_study_style_overlay(&mut self, event: MarketRuntimeEvent) {
        let MarketRuntimeEvent::StudyStyleOverlay(overlay) = &event else {
            return;
        };
        self.study_style_overlays.insert(overlay.study_id, event);
    }

    /// Merges or replaces pending semantic scene deltas for one study instance, bounded to
    /// `MAXIMUM_STUDY_SCENE_OBJECTS * 2` entries per queued envelope.
    pub(super) fn publish_study_scene_delta(&mut self, event: MarketRuntimeEvent) {
        let MarketRuntimeEvent::StudySceneDelta(mut next) = event else {
            return;
        };
        let cap = crate::study::MAXIMUM_STUDY_SCENE_OBJECTS * 2;
        if let Some(MarketRuntimeEvent::StudySceneDelta(existing)) =
            self.study_scene_deltas.get_mut(&next.study_id)
            && existing.generation == next.generation
        {
            existing.deltas.append(&mut next.deltas);
            if existing.deltas.len() > cap {
                let excess = existing.deltas.len() - cap;
                existing.deltas.drain(..excess);
            }
            return;
        }
        if next.deltas.len() > cap {
            let excess = next.deltas.len() - cap;
            next.deltas.drain(..excess);
        }
        self.study_scene_deltas
            .insert(next.study_id, MarketRuntimeEvent::StudySceneDelta(next));
    }

    /// Queues one committed study alert in a bounded 64-entry FIFO (dropping oldest on overflow).
    pub(super) fn publish_study_alert(&mut self, event: MarketRuntimeEvent) {
        if !matches!(event, MarketRuntimeEvent::StudyAlertTriggered(_)) {
            return;
        }
        if self.study_alerts.len() >= 64 {
            let _ = self.study_alerts.pop_front();
        }
        self.study_alerts.push_back(event);
    }

    /// Removes queued output images for a deleted subtree and merges the
    /// presentation removal notice with any earlier unconsumed removal.
    pub(super) fn publish_study_removed(
        &mut self,
        consumer_id: ConsumerId,
        generation: Option<GenerationId>,
        removed: &[super::StudyInstanceId],
    ) {
        if removed.is_empty() {
            return;
        }
        let removed_set = removed
            .iter()
            .copied()
            .collect::<std::collections::BTreeSet<_>>();
        self.study_outputs
            .retain(|output, _| !removed_set.contains(&output.study_id));
        self.study_style_overlays
            .retain(|study_id, _| !removed_set.contains(study_id));
        self.study_scene_deltas
            .retain(|study_id, _| !removed_set.contains(study_id));

        let mut study_ids = match self.study_removed.take() {
            Some(MarketRuntimeEvent::StudyRemoved(previous))
                if previous.consumer_id == consumer_id && previous.generation == generation =>
            {
                previous.study_ids
            }
            _ => Vec::new(),
        };
        study_ids.extend(removed.iter().copied());
        study_ids.sort_unstable();
        study_ids.dedup();
        self.study_removed = Some(MarketRuntimeEvent::StudyRemoved(MarketStudyRemoved {
            consumer_id,
            generation,
            study_ids,
        }));
    }

    /// Clears queued output images for a reinitialized subtree while preserving
    /// its live runtime definitions and merges consecutive invalidations.
    pub(super) fn publish_study_invalidated(
        &mut self,
        consumer_id: ConsumerId,
        generation: Option<GenerationId>,
        invalidated: &[super::StudyInstanceId],
    ) {
        if invalidated.is_empty() {
            return;
        }
        let invalidated_set = invalidated
            .iter()
            .copied()
            .collect::<std::collections::BTreeSet<_>>();
        self.study_outputs
            .retain(|output, _| !invalidated_set.contains(&output.study_id));
        self.study_style_overlays
            .retain(|study_id, _| !invalidated_set.contains(study_id));
        self.study_scene_deltas
            .retain(|study_id, _| !invalidated_set.contains(study_id));
        let mut study_ids = match self.study_invalidated.take() {
            Some(MarketRuntimeEvent::StudyOutputsInvalidated(previous))
                if previous.consumer_id == consumer_id && previous.generation == generation =>
            {
                previous.study_ids
            }
            _ => Vec::new(),
        };
        study_ids.extend(invalidated.iter().copied());
        study_ids.sort_unstable();
        study_ids.dedup();
        self.study_invalidated = Some(MarketRuntimeEvent::StudyOutputsInvalidated(
            MarketStudyOutputsInvalidated {
                consumer_id,
                generation,
                study_ids,
            },
        ));
    }

    /// Queues the newest trigger per alert identity. This preserves every
    /// distinct alert while bounding repeated crossings during a slow UI frame.
    pub(super) fn publish_price_alert(&mut self, event: MarketRuntimeEvent) {
        let MarketRuntimeEvent::PriceAlertTriggered(next) = event else {
            return;
        };
        if let Some(queued) = self.price_alerts.iter_mut().find(|queued| {
            matches!(
                queued,
                MarketRuntimeEvent::PriceAlertTriggered(current)
                    if current.alert_id == next.alert_id
            )
        }) {
            *queued = MarketRuntimeEvent::PriceAlertTriggered(next);
        } else {
            self.price_alerts
                .push_back(MarketRuntimeEvent::PriceAlertTriggered(next));
        }
    }

    /// Queues one incremental bar update.
    ///
    /// Repeated revisions of the same forming bucket fully supersede one
    /// another. Covering snapshots stay immutable and shared; a following tail
    /// is intentionally queued separately rather than copying the whole Arc
    /// snapshot just to fold one bar into it.
    pub(super) fn publish_series_update(&mut self, update: MarketRuntimeEvent) {
        let MarketRuntimeEvent::SeriesUpdate(next) = update else {
            return;
        };
        match self.series.back_mut() {
            Some(MarketRuntimeEvent::SeriesUpdate(queued))
                if queued.consumer_id == next.consumer_id
                    && queued.generation == next.generation
                    && queued.series == next.series
                    && next.operation == SeriesTailOperation::Revise
                    && queued.bar.source_sequence == next.bar.source_sequence =>
            {
                let operation = queued.operation;
                *queued = next;
                queued.operation = operation;
                return;
            }
            _ => {}
        }
        if self.series.len() >= CONSUMER_SERIES_QUEUE_CAPACITY {
            // Everything queued is about to be superseded by a covering
            // snapshot, so the newest update is kept and the rest discarded.
            // Silently dropping the oldest instead leaves a hole in the middle
            // of a strictly sequenced run, which the consumer cannot detect
            // until the following bar fails to continue it.
            self.series.clear();
            self.series_overflowed = true;
        }
        self.series
            .push_back(MarketRuntimeEvent::SeriesUpdate(next));
        #[cfg(feature = "probe")]
        {
            self.maximum_series_depth = self.maximum_series_depth.max(self.series.len());
        }
    }
}

impl Coordinator<'_> {
    pub(super) fn canonical_series_load_state(
        &self,
        consumer_id: ConsumerId,
        series: &BarSeriesKey,
    ) -> SeriesLoadState {
        if self
            .series
            .trade_lifecycle(series)
            .is_some_and(|live| live.connected && live.history_ready())
            || self
                .series
                .candle(series)
                .is_some_and(|live| live.connected && live.history_ready())
        {
            SeriesLoadState::Live
        } else if self.engine.has_publication(consumer_id) {
            SeriesLoadState::Ready
        } else {
            SeriesLoadState::Resolving
        }
    }

    pub(super) fn publish_current_snapshot(
        &mut self,
        publication: &crate::engine::ConsumerPublication,
    ) {
        let state =
            self.canonical_series_load_state(publication.consumer_id, &publication.snapshot.series);
        let live_only = self
            .series
            .trade(&publication.snapshot.series)
            .is_some_and(super::TradeModel::is_live_only);
        let Some(events) = self.events.get_mut(&publication.consumer_id) else {
            return;
        };
        publish_state(events, publication, state, None);
        if live_only
            && let Some(super::MarketRuntimeEvent::SeriesState(published)) =
                events.series_state.as_mut()
        {
            published.presentation = Some(crate::SeriesPresentationStatus::HistoryUnavailable);
        }
    }

    /// A live-only series reports one provider-neutral state: bars when the
    /// trade stream has produced some, otherwise a waiting notice.
    pub(super) fn broadcast_series_history_unavailable(&mut self, series: &BarSeriesKey) {
        let (state, detail) = if self.engine.series_bar_count(series).is_some() {
            (SeriesLoadState::Live, HISTORY_UNAVAILABLE_LIVE_DETAIL)
        } else {
            (SeriesLoadState::Partial, HISTORY_UNAVAILABLE_WAITING_DETAIL)
        };
        for (consumer_id, events) in &mut self.events {
            let Some(demand) = self.engine.current_demand(*consumer_id) else {
                continue;
            };
            let (Some(generation), Some(demand_series)) =
                (demand.generation, demand.series.as_ref())
            else {
                continue;
            };
            if demand_series != series {
                continue;
            }
            events.series_state = Some(series_state_payload(
                *consumer_id,
                generation,
                series.clone(),
                state,
                Some(detail.to_string()),
            ));
            if let Some(super::MarketRuntimeEvent::SeriesState(published)) =
                events.series_state.as_mut()
            {
                published.presentation = Some(crate::SeriesPresentationStatus::HistoryUnavailable);
            }
        }
    }

    pub(super) fn handle_attach(&mut self, client_id: ClientId, reply: &Reply<()>) {
        let result = self
            .attached
            .insert(client_id)
            .then_some(())
            .ok_or_else(|| "client identity is already attached".to_string());
        if result.is_ok() {
            self.outbox.attach(client_id);
        }
        let _ = reply.send(result);
    }

    pub(super) fn handle_drain_client(
        &mut self,
        client_id: ClientId,
        consumer_budgets: Vec<(ConsumerId, usize)>,
        reply: &Reply<Vec<(u64, MarketConsumerEvent)>>,
    ) {
        if !self.attached.contains(&client_id) {
            let _ = reply.send(Err("market client is not attached".to_string()));
            return;
        }
        if consumer_budgets
            .iter()
            .any(|(consumer_id, _)| self.consumer_clients.get(consumer_id) != Some(&client_id))
        {
            let _ = reply.send(Err("market consumer is not owned by client".to_string()));
            return;
        }
        let batch = self.drain_consumer_events(consumer_budgets);
        self.signal_pending_consumers();
        let _ = reply.send(Ok(batch));
    }

    fn drain_consumer_events(
        &mut self,
        consumer_budgets: Vec<(ConsumerId, usize)>,
    ) -> Vec<(u64, MarketConsumerEvent)> {
        let mut consumer_budgets = consumer_budgets
            .into_iter()
            .filter(|(_, maximum)| *maximum > 0)
            .fold(BTreeMap::new(), |mut budgets, (consumer_id, maximum)| {
                budgets
                    .entry(consumer_id)
                    .and_modify(|current: &mut usize| *current = (*current).max(maximum))
                    .or_insert(maximum.min(REALTIME_DRAIN_BUDGET));
                budgets
            });
        let requested = consumer_budgets
            .values()
            .copied()
            .fold(0_usize, usize::saturating_add)
            .min(REALTIME_DRAIN_BUDGET);
        let mut batch = Vec::with_capacity(requested);
        let mut remaining = requested;
        while remaining > 0 {
            let mut progressed = false;
            for (consumer_id, budget) in &mut consumer_budgets {
                if *budget == 0 {
                    continue;
                }
                let Some(events) = self.events.get_mut(consumer_id) else {
                    continue;
                };
                let Some(event) = events.pop() else {
                    continue;
                };
                progressed = true;
                if event.selection_generation().is_some_and(|generation| {
                    self.engine
                        .current_demand(*consumer_id)
                        .and_then(|demand| demand.generation)
                        != Some(generation)
                }) {
                    continue;
                }
                let Some(epoch) = self.consumer_epochs.get(consumer_id).copied() else {
                    continue;
                };
                batch.push((
                    consumer_id.0.get(),
                    crate::engine::fence::Fenced {
                        epoch,
                        value: event,
                    },
                ));
                *budget -= 1;
                remaining -= 1;
                if remaining == 0 {
                    break;
                }
            }
            if !progressed {
                break;
            }
        }
        batch
    }

    pub(super) fn handle_drain(
        &mut self,
        client_id: ClientId,
        consumer_id: ConsumerId,
        reply: &Reply<Option<MarketConsumerEvent>>,
    ) {
        let result = authorize_consumer(&self.engine, client_id, consumer_id).map(|()| {
            let current = self
                .engine
                .current_demand(consumer_id)
                .and_then(|demand| demand.generation);
            let epoch = self.consumer_epochs.get(&consumer_id).copied()?;
            let events = self.events.get_mut(&consumer_id)?;
            while let Some(event) = events.pop() {
                if event
                    .selection_generation()
                    .is_none_or(|generation| current == Some(generation))
                {
                    return Some(crate::engine::fence::Fenced {
                        epoch,
                        value: event,
                    });
                }
            }
            None
        });
        let _ = reply.send(result);
    }

    pub(super) fn publish_cached_demand(
        &mut self,
        series: &BarSeriesKey,
        provider_generation: ProviderGeneration,
        waiter: &DemandWaiter,
        publication: &crate::engine::ConsumerPublication,
    ) -> Result<(), String> {
        let needs_covering_repair =
            self.prepare_cached_demand(series, provider_generation, &publication.snapshot)?;
        let (repair_state, repair_detail) = self.covering_repair_state(series);
        if let Some(events) = self.events.get_mut(&waiter.consumer_id) {
            if needs_covering_repair {
                publish_state(events, publication, repair_state, Some(repair_detail));
            } else {
                publish_ready(events, publication);
            }
        }
        // A cached snapshot is the consumer's covering baseline. If the shared
        // series is already live, readiness must be announced after that
        // baseline is queued; publishing `Ready` after `Live` overwrites the
        // live transition and leaves a newly split pane stuck at connecting.
        if !needs_covering_repair {
            self.series_live_if_ready(series);
        }
        Ok(())
    }

    pub(super) fn broadcast_older_history_error_for(
        &mut self,
        selected: &BarSeriesKey,
        detail: &str,
    ) {
        let stage = FailureStage::ProviderHistory;
        for (consumer_id, events) in &mut self.events {
            let Some(demand) = self.engine.current_demand(*consumer_id) else {
                continue;
            };
            let (Some(generation), Some(series)) = (demand.generation, demand.series.as_ref())
            else {
                continue;
            };
            if series == selected {
                events.demand_error = Some(MarketRuntimeEvent::DemandError(MarketDemandError {
                    consumer_id: *consumer_id,
                    generation,
                    scope: MarketDemandErrorScope::OlderHistory,
                    code: EngineFaultCode::Retryable,
                    stage,
                    detail: detail.to_string(),
                    series: Some(series.clone()),
                    cause: failure_stage_cause(stage).to_string(),
                    elapsed_millis: None,
                }));
            }
        }
    }

    /// Tells the series' consumers that no history exists before their earliest bar. A
    /// pending series failure keeps its slot, because it outranks this notice.
    pub(super) fn broadcast_history_start_for(&mut self, selected: &BarSeriesKey) {
        let stage = FailureStage::ProviderHistory;
        for (consumer_id, events) in &mut self.events {
            let Some(demand) = self.engine.current_demand(*consumer_id) else {
                continue;
            };
            let (Some(generation), Some(series)) = (demand.generation, demand.series.as_ref())
            else {
                continue;
            };
            let series_failure_pending = matches!(
                &events.demand_error,
                Some(MarketRuntimeEvent::DemandError(error))
                    if error.scope == MarketDemandErrorScope::Series
            );
            if series == selected && !series_failure_pending {
                events.demand_error = Some(MarketRuntimeEvent::DemandError(MarketDemandError {
                    consumer_id: *consumer_id,
                    generation,
                    scope: MarketDemandErrorScope::HistoryStart,
                    code: EngineFaultCode::Permanent,
                    stage,
                    detail: "No older market history is available".to_string(),
                    series: Some(series.clone()),
                    cause: failure_stage_cause(stage).to_string(),
                    elapsed_millis: None,
                }));
            }
        }
    }

    pub(super) fn broadcast_series_resolution_for(
        &mut self,
        selected: &BarSeriesKey,
        state: SeriesLoadState,
        detail: Option<&str>,
    ) {
        for (consumer_id, events) in &mut self.events {
            let Some(demand) = self.engine.current_demand(*consumer_id) else {
                continue;
            };
            let (Some(generation), Some(series)) = (demand.generation, demand.series.as_ref())
            else {
                continue;
            };
            if series == selected {
                events.series_state = Some(series_state_payload(
                    *consumer_id,
                    generation,
                    series.clone(),
                    state,
                    detail.map(str::to_string),
                ));
            }
        }
    }

    pub(super) fn publish_order_book_to_consumer(&mut self, consumer_id: ConsumerId) {
        let Some(demand) = self.engine.current_demand(consumer_id) else {
            return;
        };
        if !demand.resource_class.publishes_ui() || !demands_order_book(demand) {
            return;
        }
        let Some(series) = demand.series.as_ref() else {
            return;
        };
        let Some(generation) = demand.generation else {
            return;
        };
        let order_levels = demands_order_levels(demand);
        let Some(order_book) = self
            .order_books
            .get_mut(&(series.provider_id.clone(), series.instrument_id.clone()))
        else {
            return;
        };
        if order_book.instrument.entitlement_id != series.entitlement_id {
            return;
        }
        order_book.ensure_trade_sweeps_current();
        let display_depth = self
            .display_depth
            .get(&(series.provider_id.clone(), series.instrument_id.clone()));
        let event = order_book_snapshot(
            consumer_id,
            generation,
            order_book,
            display_depth,
            order_levels,
        );
        if let Some(events) = self.events.get_mut(&consumer_id) {
            events.order_book = Some(event);
        }
    }

    pub(super) fn broadcast_order_book(&mut self, provider: &str, instrument_id: &str) {
        if self.order_book_broadcast_mode == super::coordinator::OrderBookBroadcastMode::Deferred {
            self.dirty_order_books
                .insert((provider.to_string(), instrument_id.to_string()));
            return;
        }
        self.broadcast_order_book_now(provider, instrument_id);
    }

    pub(super) fn flush_dirty_order_books(&mut self) {
        if self.dirty_order_books.is_empty() {
            return;
        }
        let dirty = std::mem::take(&mut self.dirty_order_books);
        for (provider, instrument_id) in dirty {
            self.broadcast_order_book_now(&provider, &instrument_id);
        }
    }

    pub(super) fn broadcast_order_book_now(&mut self, provider: &str, instrument_id: &str) {
        let consumers = self
            .events
            .keys()
            .filter_map(|consumer_id| {
                let demand = self.engine.current_demand(*consumer_id)?;
                if !demand.resource_class.publishes_ui() || !demands_order_book(demand) {
                    return None;
                }
                let generation = demand.generation?;
                let series = demand.series.as_ref()?;
                (series.provider_id == provider && series.instrument_id == instrument_id)
                    .then_some((*consumer_id, generation, demands_order_levels(demand)))
            })
            .collect::<Vec<_>>();
        if consumers.is_empty() {
            return;
        }
        let Some(order_book) = self
            .order_books
            .get(&(provider.to_string(), instrument_id.to_string()))
        else {
            return;
        };
        let display_depth = self
            .display_depth
            .get(&(provider.to_string(), instrument_id.to_string()));
        for (consumer_id, generation, order_levels) in consumers {
            let event = order_book_snapshot(
                consumer_id,
                generation,
                order_book,
                display_depth,
                order_levels,
            );
            if let Some(events) = self.events.get_mut(&consumer_id) {
                events.order_book = Some(event);
            }
        }
    }

    pub(super) fn publish_trade_tape_to_consumer(&mut self, consumer_id: ConsumerId) {
        let Some(demand) = self.engine.current_demand(consumer_id) else {
            return;
        };
        if !demand.resource_class.publishes_ui()
            || !demand
                .streams
                .is_some_and(|streams| streams.contains(crate::MarketStream::Trades))
        {
            return;
        }
        let (Some(series), Some(generation)) = (demand.series.as_ref(), demand.generation) else {
            return;
        };
        let Some(order_book) = self
            .order_books
            .get_mut(&(series.provider_id.clone(), series.instrument_id.clone()))
        else {
            return;
        };
        if order_book.instrument.entitlement_id != series.entitlement_id {
            return;
        }
        let mut cached_reset = None;
        if let Some(events) = self.events.get_mut(&consumer_id) {
            queue_trade_tape_update(
                events,
                consumer_id,
                generation,
                order_book,
                &mut cached_reset,
            );
        }
    }

    /// Publishes one coalesced tape image per instrument at most once per
    /// coordinator tick, so a fast tape costs one bounded copy per display frame
    /// rather than one per drain. A deferred image stays dirty and the idle wait
    /// publishes it within the next tick. The image is shared across consumers and
    /// slow consumers keep one latest bounded replacement instead of accumulating
    /// an unbounded event queue.
    pub(super) fn broadcast_dirty_trade_tapes(&mut self) {
        let now = self.clock.monotonic();
        let dirty = self
            .order_books
            .iter()
            .filter(|(_, book)| {
                book.trade_tape_dirty
                    && book.trade_tape_published_at.is_none_or(|published| {
                        now.duration_since(published) >= super::COORDINATOR_TICK
                    })
            })
            .map(|(identity, _)| identity.clone())
            .collect::<Vec<_>>();
        for (provider, instrument_id) in dirty {
            self.broadcast_trade_tape(&provider, &instrument_id);
        }
    }

    fn broadcast_trade_tape(&mut self, provider: &str, instrument_id: &str) {
        let Some(order_book) = self
            .order_books
            .get_mut(&(provider.to_string(), instrument_id.to_string()))
        else {
            return;
        };
        let consumers = self
            .events
            .keys()
            .filter_map(|consumer_id| {
                let demand = self.engine.current_demand(*consumer_id)?;
                let series = demand.series.clone()?;
                let streams = demand.streams?;
                (demand.resource_class.publishes_ui()
                    && streams.contains(crate::MarketStream::Trades)
                    && series.provider_id == provider
                    && series.instrument_id == instrument_id
                    && series.entitlement_id == order_book.instrument.entitlement_id)
                    .then_some((*consumer_id, demand.generation?))
            })
            .collect::<Vec<_>>();
        order_book.trade_tape_dirty = false;
        order_book.trade_tape_published_at = Some(self.clock.monotonic());
        if consumers.is_empty() {
            return;
        }
        let mut cached_reset = None;
        for (consumer_id, generation) in consumers {
            if let Some(events) = self.events.get_mut(&consumer_id) {
                queue_trade_tape_update(
                    events,
                    consumer_id,
                    generation,
                    order_book,
                    &mut cached_reset,
                );
            }
        }
    }

    pub(super) fn recover_overflowed_series_queues(&mut self) {
        let overflowed = self
            .events
            .iter()
            .filter(|(_, events)| events.series_overflowed)
            .map(|(consumer_id, _)| *consumer_id)
            .collect::<Vec<_>>();
        for consumer_id in overflowed {
            let series = self
                .engine
                .current_demand(consumer_id)
                .and_then(|demand| demand.series.clone());
            let Some(series) = series else {
                if let Some(events) = self.events.get_mut(&consumer_id) {
                    events.clear_series();
                }
                continue;
            };
            match self.engine.publish_series_snapshot(&series) {
                Ok(publications) => {
                    for publication in publications
                        .iter()
                        .filter(|publication| publication.consumer_id == consumer_id)
                    {
                        if let Some(events) = self.events.get_mut(&consumer_id) {
                            events.publish_snapshot(snapshot_message(publication));
                        }
                    }
                }
                Err(error) => {
                    diagnostic!("Aeris engine series-queue overflow recovery failed: {error}");
                }
            }
            if let Some(events) = self.events.get_mut(&consumer_id) {
                events.series_overflowed = false;
            }
        }
    }

    pub(super) fn broadcast_provider_for(&mut self, provider: &str, detail: Option<&str>) {
        let Some(mut state) = self.provider_state(provider) else {
            return;
        };
        if let Some(detail) = detail {
            state.detail = Some(detail.to_string());
        }
        let payload = MarketRuntimeEvent::ProviderState(state);
        for (consumer_id, events) in &mut self.events {
            if self
                .engine
                .current_demand(*consumer_id)
                .and_then(|demand| demand.series.as_ref())
                .is_some_and(|series| series.provider_id == provider)
            {
                events.provider = Some(payload.clone());
            }
        }
    }

    pub(super) fn broadcast_series_recovery_for(&mut self, selected: &BarSeriesKey, detail: &str) {
        let state = if self.engine.series_bar_count(selected).is_some() {
            SeriesLoadState::Partial
        } else {
            SeriesLoadState::Resolving
        };
        for (consumer_id, events) in &mut self.events {
            let Some(demand) = self.engine.current_demand(*consumer_id) else {
                continue;
            };
            let (Some(generation), Some(series)) = (demand.generation, demand.series.as_ref())
            else {
                continue;
            };
            if series != selected {
                continue;
            }
            events.series_state = Some(series_state_payload(
                *consumer_id,
                generation,
                series.clone(),
                state,
                Some(detail.to_string()),
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn book_with_depth<const LEVELS: usize>() -> ProviderOrderBook {
        let instrument = aeris_contracts::InstallProviderInstrument {
            provider: "rithmic".to_string(),
            session_generation: 1,
            selection_generation: 1,
            instrument_id: "instrument:rithmic:CME:MNQ".to_string(),
            provider_symbol: "MNQ".to_string(),
            display_symbol: "MNQ".to_string(),
            venue_id: "CME".to_string(),
            price_scale: 2,
            quantity_scale: 0,
            entitlement_id: "rithmic-test:CME:MNQ".to_string(),
            price_increment: Some(25),
            ..Default::default()
        };
        let mut order_book = ProviderOrderBook::new(instrument.clone(), false);
        let snapshot = aeris_market_data::DepthSnapshot {
            metadata: aeris_market_data::EventMetadata {
                provider_id: instrument.provider.clone(),
                instrument_id: instrument.instrument_id.clone(),
                entitlement_id: instrument.entitlement_id,
                source_sequence: 1,
                session_generation: 1,
                timestamps: aeris_market_data::QualifiedTimestamp {
                    exchange_unix_nanos: Some(1),
                    provider_unix_nanos: None,
                    received_unix_nanos: 1,
                },
            },
            bids: (0..LEVELS)
                .map(|index| aeris_market_data::DepthLevel {
                    price: 20_000 - i64::try_from(index).expect("bounded index"),
                    quantity: 1,
                    order_count: Some(1),
                })
                .collect(),
            asks: (0..LEVELS)
                .map(|index| aeris_market_data::DepthLevel {
                    price: 20_001 + i64::try_from(index).expect("bounded index"),
                    quantity: 1,
                    order_count: Some(1),
                })
                .collect(),
        };
        assert!(matches!(
            order_book.book.install_snapshot(&snapshot),
            Ok(aeris_market_data::OrderBookApplyOutcome::Published)
        ));
        order_book
    }

    #[test]
    fn order_book_publication_preserves_canonical_depth_beyond_the_old_ui_cutoff() {
        const LEVELS: usize = 64;
        let order_book = book_with_depth::<LEVELS>();
        let display_depth = crate::MarketDisplayDepth {
            provider_generation: 1,
            display_generation: 3,
            source_sequence: 7,
            bids: vec![aeris_market_data::DepthLevel {
                price: 20_000,
                quantity: 5,
                order_count: Some(2),
            }],
            asks: vec![aeris_market_data::DepthLevel {
                price: 20_050,
                quantity: 6,
                order_count: Some(3),
            }],
        };
        let event = order_book_snapshot(
            ConsumerId(std::num::NonZeroU64::MIN),
            GenerationId(std::num::NonZeroU64::MIN),
            &order_book,
            Some(&display_depth),
            false,
        );
        let MarketRuntimeEvent::OrderBookSnapshot(snapshot) = event else {
            panic!("order-book publication expected");
        };
        assert_eq!(snapshot.publication.bids.len(), LEVELS);
        assert_eq!(snapshot.publication.asks.len(), LEVELS);
        assert_eq!(
            snapshot.publication.bids.last().map(|level| level.price),
            Some(19_937)
        );
        assert_eq!(
            snapshot.publication.asks.last().map(|level| level.price),
            Some(20_064)
        );
        assert_eq!(snapshot.display_depth, Some(display_depth));
    }

    #[test]
    fn level_one_publication_is_ready_on_the_first_current_bbo() {
        let instrument = aeris_contracts::InstallProviderInstrument {
            provider: "fixture".into(),
            session_generation: 4,
            instrument_id: "fixture:equity:SPY".into(),
            entitlement_id: "fixture-authorized".into(),
            ..Default::default()
        };
        let mut order_book = ProviderOrderBook::new(instrument.clone(), true);
        order_book.install_top_of_book(&aeris_market_data::TopOfBookQuote {
            metadata: aeris_market_data::EventMetadata {
                provider_id: instrument.provider.clone(),
                instrument_id: instrument.instrument_id.clone(),
                entitlement_id: instrument.entitlement_id,
                source_sequence: 1,
                session_generation: 4,
                timestamps: aeris_market_data::QualifiedTimestamp {
                    exchange_unix_nanos: Some(1),
                    provider_unix_nanos: None,
                    received_unix_nanos: 1,
                },
            },
            bid: Some(aeris_market_data::QuoteLevel {
                price: 10_000,
                quantity: Some(2),
                order_count: None,
            }),
            ask: Some(aeris_market_data::QuoteLevel {
                price: 10_001,
                quantity: Some(3),
                order_count: None,
            }),
        });
        let MarketRuntimeEvent::OrderBookSnapshot(snapshot) = order_book_snapshot(
            ConsumerId(std::num::NonZeroU64::MIN),
            GenerationId(std::num::NonZeroU64::MIN),
            &order_book,
            None,
            false,
        ) else {
            panic!("order-book publication expected");
        };
        assert!(snapshot.publication.top_of_book_only);
        assert_eq!(
            snapshot.publication.state,
            aeris_market_data::OrderBookState::Ready
        );
        assert_eq!(
            snapshot.publication.bids,
            [] as [aeris_market_data::DepthLevel; 0]
        );
        assert!(snapshot.publication.best_bid.is_some());
    }

    fn hyperliquid_instrument(
        session_generation: u64,
    ) -> aeris_contracts::InstallProviderInstrument {
        aeris_contracts::InstallProviderInstrument {
            provider: "hyperliquid".into(),
            session_generation,
            instrument_id: "hyperliquid:perp:HYPE".into(),
            entitlement_id: "hyperliquid-public".into(),
            price_scale: 8,
            ..Default::default()
        }
    }

    fn metadata(
        instrument: &aeris_contracts::InstallProviderInstrument,
        session_generation: u64,
        source_sequence: u64,
    ) -> aeris_market_data::EventMetadata {
        aeris_market_data::EventMetadata {
            provider_id: instrument.provider.clone(),
            instrument_id: instrument.instrument_id.clone(),
            entitlement_id: instrument.entitlement_id.clone(),
            source_sequence,
            session_generation,
            timestamps: aeris_market_data::QualifiedTimestamp {
                exchange_unix_nanos: Some(1),
                provider_unix_nanos: None,
                received_unix_nanos: 1,
            },
        }
    }

    fn quote(
        instrument: &aeris_contracts::InstallProviderInstrument,
        session_generation: u64,
        source_sequence: u64,
        bid: i64,
    ) -> aeris_market_data::TopOfBookQuote {
        aeris_market_data::TopOfBookQuote {
            metadata: metadata(instrument, session_generation, source_sequence),
            bid: Some(aeris_market_data::QuoteLevel {
                price: bid,
                quantity: Some(2),
                order_count: None,
            }),
            ask: Some(aeris_market_data::QuoteLevel {
                price: bid + 1,
                quantity: Some(3),
                order_count: None,
            }),
        }
    }

    fn publication(order_book: &ProviderOrderBook) -> aeris_market_data::OrderBookPublication {
        let MarketRuntimeEvent::OrderBookSnapshot(snapshot) = order_book_snapshot(
            ConsumerId(std::num::NonZeroU64::MIN),
            GenerationId(std::num::NonZeroU64::MIN),
            order_book,
            None,
            false,
        ) else {
            panic!("order-book publication expected");
        };
        snapshot.publication
    }

    #[test]
    fn depth_capable_book_without_a_depth_subscription_publishes_the_live_quote() {
        let instrument = hyperliquid_instrument(1);
        let mut order_book = ProviderOrderBook::new(instrument.clone(), false);
        order_book.set_depth_subscribed(false);
        assert!(order_book.install_top_of_book(&quote(&instrument, 1, 7, 8_381_500_000)));

        let unsubscribed = publication(&order_book);
        assert!(unsubscribed.top_of_book_only);
        assert_eq!(unsubscribed.state, aeris_market_data::OrderBookState::Ready);
        assert_eq!(
            unsubscribed.best_bid.map(|level| level.price),
            Some(8_381_500_000)
        );
        assert_eq!(unsubscribed.bbo_source_watermark, 7);

        order_book.set_depth_subscribed(true);
        let subscribed = publication(&order_book);
        assert!(!subscribed.top_of_book_only);
        assert_eq!(
            subscribed.state,
            aeris_market_data::OrderBookState::Recovering(
                aeris_market_data::OrderBookRecoveryReason::AwaitingSnapshot
            ),
            "a depth consumer still waits for a complete canonical image"
        );
    }

    #[test]
    fn unsubscribed_depth_never_republishes_a_retained_image_from_an_older_session() {
        let instrument = hyperliquid_instrument(1);
        let mut order_book = ProviderOrderBook::new(instrument.clone(), false);
        let level = |price| aeris_market_data::DepthLevel {
            price,
            quantity: 1,
            order_count: None,
        };
        assert!(matches!(
            order_book
                .book
                .install_snapshot(&aeris_market_data::DepthSnapshot {
                    metadata: metadata(&instrument, 1, 40),
                    bids: vec![level(8_381_000_000)],
                    asks: vec![level(8_381_100_000)],
                }),
            Ok(aeris_market_data::OrderBookApplyOutcome::Published)
        ));
        order_book.set_depth_subscribed(false);
        assert_eq!(
            publication(&order_book).bids,
            [] as [aeris_market_data::DepthLevel; 0]
        );

        order_book.update_instrument(hyperliquid_instrument(2));
        assert!(order_book.install_top_of_book(&quote(&instrument, 2, 3, 8_376_500_000)));

        let reconnected = publication(&order_book);
        assert_eq!(reconnected.state, aeris_market_data::OrderBookState::Ready);
        assert_eq!(reconnected.session_generation, 2);
        assert_eq!(reconnected.source_watermark, 0);
        assert_eq!(reconnected.bbo_source_watermark, 3);
        assert_eq!(
            reconnected.best_bid.map(|level| level.price),
            Some(8_376_500_000)
        );
        assert_eq!(reconnected.asks, [] as [aeris_market_data::DepthLevel; 0]);
    }

    fn tape_trade(
        instrument: &aeris_contracts::InstallProviderInstrument,
        session_generation: u64,
        source_sequence: u64,
        price: i64,
        quantity: i64,
    ) -> aeris_market_data::MarketTrade {
        aeris_market_data::MarketTrade {
            metadata: metadata(instrument, session_generation, source_sequence),
            trade_id: format!("tape-{source_sequence}"),
            price,
            quantity,
            aggressor: aeris_market_data::AggressorSide::Buy,
        }
    }

    fn consumer_events() -> (ConsumerId, GenerationId, ConsumerEvents) {
        (
            ConsumerId(std::num::NonZeroU64::MIN),
            GenerationId(std::num::NonZeroU64::MIN),
            ConsumerEvents::default(),
        )
    }

    fn queued_tape_update(events: &mut ConsumerEvents) -> crate::MarketTradeTapeUpdate {
        let Some(MarketRuntimeEvent::TradeTapeUpdate(update)) = events.tape_updates.pop_front()
        else {
            panic!("queued incremental tape update expected");
        };
        update
    }

    fn accept_buy_run(order_book: &mut ProviderOrderBook, trades: &[(u64, i64)]) {
        for &(sequence, price) in trades {
            let trade = tape_trade(&order_book.instrument, 1, sequence, price, 10);
            assert!(order_book.accept_recent_trade(&trade));
        }
    }

    #[test]
    fn tape_updates_reset_then_append_within_one_stream() {
        let mut order_book = ProviderOrderBook::new(hyperliquid_instrument(1), false);
        // One three-level buy run above the 90th percentile rides the reset.
        accept_buy_run(&mut order_book, &[(1, 100), (2, 101), (3, 102)]);
        let (consumer_id, generation, mut events) = consumer_events();
        let mut cached_reset = None;
        queue_trade_tape_update(
            &mut events,
            consumer_id,
            generation,
            &mut order_book,
            &mut cached_reset,
        );
        assert!(
            cached_reset.is_some(),
            "initial reset materializes the snapshot"
        );

        let reset = queued_tape_update(&mut events);
        verify_initial_sweep(&reset);

        accept_buy_run(&mut order_book, &[(4, 103), (5, 104)]);
        let mut append_cache = None;
        queue_trade_tape_update(
            &mut events,
            consumer_id,
            generation,
            &mut order_book,
            &mut append_cache,
        );
        assert!(
            append_cache.is_none(),
            "continuing append must not clone the full retained deque"
        );
        let append = queued_tape_update(&mut events);
        let MarketTradeTapeOperation::Append {
            from_ordinal,
            trades,
        } = &append.operation
        else {
            panic!("a continuing tape stream appends only the new suffix");
        };
        assert_eq!(*from_ordinal, 4);
        assert_eq!(trades.len(), 2);
        assert_eq!(append.revision, reset.revision + 2);
        assert_eq!(append.sweeps.len(), 1);

        // No new prints means no queued update.
        queue_trade_tape_update(
            &mut events,
            consumer_id,
            generation,
            &mut order_book,
            &mut None,
        );
        assert!(events.tape_updates.is_empty());
    }

    fn verify_initial_sweep(reset: &crate::MarketTradeTapeUpdate) {
        assert_eq!(reset.provider_generation, 1);
        assert_eq!(reset.rewrite_generation, 0);
        let MarketTradeTapeOperation::Reset { trades } = &reset.operation else {
            panic!("a new tape stream starts with a covering reset");
        };
        assert_eq!(trades.len(), 3);
        assert_eq!(reset.sweeps.len(), 1, "ingestion classified the buy run");
        assert_eq!(reset.sweeps[0].first_ingestion_ordinal, 1);
        assert_eq!(reset.sweeps[0].last_ingestion_ordinal, 3);
        assert_eq!(reset.sweeps[0].price_levels, 3);
    }

    #[test]
    fn tape_updates_reset_on_rewrite_and_on_a_new_selection_generation() {
        let instrument = hyperliquid_instrument(1);
        let mut order_book = ProviderOrderBook::new(instrument.clone(), false);
        assert!(order_book.accept_recent_trade(&tape_trade(&instrument, 1, 1, 100, 1)));
        let (consumer_id, generation, mut events) = consumer_events();
        queue_trade_tape_update(
            &mut events,
            consumer_id,
            generation,
            &mut order_book,
            &mut None,
        );
        let _ = queued_tape_update(&mut events);

        // A provider-session restart rewinds ordinals and rewrites the tape.
        order_book.update_instrument(hyperliquid_instrument(2));
        assert!(order_book.accept_recent_trade(&tape_trade(&instrument, 2, 1, 200, 1)));
        queue_trade_tape_update(
            &mut events,
            consumer_id,
            generation,
            &mut order_book,
            &mut None,
        );
        let restarted = queued_tape_update(&mut events);
        assert_eq!(restarted.provider_generation, 2);
        assert!(restarted.rewrite_generation > 0);
        assert!(matches!(
            restarted.operation,
            MarketTradeTapeOperation::Reset { .. }
        ));

        // A new selection generation restarts the stream even mid-session.
        let new_generation = GenerationId(std::num::NonZeroU64::new(2).expect("nonzero"));
        queue_trade_tape_update(
            &mut events,
            consumer_id,
            new_generation,
            &mut order_book,
            &mut None,
        );
        let reselected = queued_tape_update(&mut events);
        assert_eq!(reselected.generation, new_generation);
        assert!(matches!(
            reselected.operation,
            MarketTradeTapeOperation::Reset { .. }
        ));
        // Every incremental update carries its selection generation, so the
        // coordinator's drain fence rejects it under any other demand.
        assert_eq!(
            MarketRuntimeEvent::TradeTapeUpdate(reselected).selection_generation(),
            Some(new_generation)
        );
    }

    #[test]
    fn tape_update_overflow_recovers_with_one_covering_reset() {
        let instrument = hyperliquid_instrument(1);
        let mut order_book = ProviderOrderBook::new(instrument.clone(), false);
        let (consumer_id, generation, mut events) = consumer_events();
        let total = u64::try_from(super::CONSUMER_TAPE_UPDATE_CAPACITY).expect("small") + 10;
        for sequence in 1..=total {
            assert!(order_book.accept_recent_trade(&tape_trade(&instrument, 1, sequence, 100, 1)));
            queue_trade_tape_update(
                &mut events,
                consumer_id,
                generation,
                &mut order_book,
                &mut None,
            );
            assert!(events.tape_updates.len() <= super::CONSUMER_TAPE_UPDATE_CAPACITY);
        }

        // Replaying the queued stream rebuilds the exact tape.
        let mut applied: Vec<u64> = Vec::new();
        while let Some(MarketRuntimeEvent::TradeTapeUpdate(update)) =
            events.tape_updates.pop_front()
        {
            match update.operation {
                MarketTradeTapeOperation::Reset { trades } => {
                    applied = trades.iter().map(|trade| trade.ingestion_ordinal).collect();
                }
                MarketTradeTapeOperation::Append {
                    from_ordinal,
                    trades,
                } => {
                    assert_eq!(from_ordinal, applied.last().copied().unwrap_or(0) + 1);
                    applied.extend(trades.iter().map(|trade| trade.ingestion_ordinal));
                }
            }
        }
        assert_eq!(applied, (1..=total).collect::<Vec<_>>());
    }
}
