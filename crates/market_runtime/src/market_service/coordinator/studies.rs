use super::{
    BTreeMap, BarSeriesKey, ClientId, ConsumerId, Coordinator, MarketEngine, MarketRuntimeEvent,
    MarketStream, MarketStudyOutputSnapshot, ProviderHealth, ProviderOrderBook, SeriesLifecycles,
    StreamRequirements, StudyChange, StudyExecutionBatch, StudyLiveMarketData, StudyMarketInput,
    StudyMarketLeaseChangeKind, StudyRuntimeError, authorize_consumer,
};
use aeris_observability::diagnostic;

fn study_market_series_live_ready(
    engine: &MarketEngine,
    series_live: &SeriesLifecycles,
    input: &StudyMarketInput,
) -> bool {
    let Some(provider) = engine.provider_status(&input.series.provider_id) else {
        return false;
    };
    if provider.health != ProviderHealth::Online {
        return false;
    }
    let Some(provider_generation) = provider.generation else {
        return false;
    };
    if let Some(live) = series_live.trade_lifecycle(&input.series) {
        live.generation == provider_generation && live.connected && live.history_ready()
    } else {
        series_live.candle(&input.series).is_some_and(|live| {
            live.generation == provider_generation && live.connected && live.history_ready()
        })
    }
}

#[cfg(test)]
pub(super) fn study_live_market_data<'a>(
    engine: &MarketEngine,
    order_books: &'a BTreeMap<(String, String), ProviderOrderBook>,
    series_live: &SeriesLifecycles,
    input: &StudyMarketInput,
) -> Option<StudyLiveMarketData<'a>> {
    study_live_market_data_full(engine, order_books, None, None, None, series_live, input)
}

fn build_instrument_meta(
    inst: &aeris_contracts::InstallProviderInstrument,
) -> crate::study::StudyInstrumentMeta<'_> {
    use num_traits::ToPrimitive;

    let price_scale = u8::try_from(inst.price_scale).unwrap_or(2);
    let quantity_scale = u8::try_from(inst.quantity_scale).unwrap_or(0);
    let tick_size = inst
        .price_increment
        .and_then(|inc| inc.to_f64())
        .map(|inc| inc / 10_f64.powi(i32::from(price_scale)))
        .filter(|v| v.is_finite() && *v > 0.0);
    let contract = inst.contract_metadata.as_deref();
    let lot_size = contract
        .and_then(|c| c.order_quantity_increment)
        .and_then(|inc| inc.to_f64())
        .map(|inc| inc / 10_f64.powi(i32::from(quantity_scale)))
        .filter(|v| v.is_finite() && *v > 0.0);
    let point_value = contract
        .and_then(|c| Some((c.point_value?.to_f64()?, c.point_value_scale?)))
        .map(|(pv, scale)| pv / 10_f64.powi(i32::try_from(scale).unwrap_or(0)))
        .filter(|v| v.is_finite() && *v > 0.0);
    let asset_class = match contract.and_then(|c| c.instrument_class) {
        Some(1) => "equity",
        Some(2) => "option",
        Some(3) => "future",
        Some(4) => "forex",
        Some(5) => "crypto_spot",
        Some(6) => "crypto_perp",
        _ => "other",
    };
    let exchange_timezone = contract
        .and_then(|c| c.session_hours.first())
        .map(|s| s.timezone.as_str())
        .filter(|tz| !tz.is_empty())
        .unwrap_or("UTC");
    crate::study::StudyInstrumentMeta {
        provider_id: inst.provider.as_str(),
        instrument_id: inst.instrument_id.as_str(),
        provider_symbol: inst.provider_symbol.as_str(),
        display_symbol: inst.display_symbol.as_str(),
        venue_id: inst.venue_id.as_str(),
        price_scale,
        quantity_scale,
        tick_size,
        lot_size,
        point_value,
        currency: contract.and_then(|c| c.currency.as_deref()),
        contract_expiry: contract.and_then(|c| c.contract_expiry.as_deref()),
        asset_class,
        exchange_timezone,
    }
}

#[allow(clippy::too_many_arguments)]
fn study_live_market_data_full<'a>(
    engine: &MarketEngine,
    order_books: &'a BTreeMap<(String, String), ProviderOrderBook>,
    catalog: Option<&'a BTreeMap<(String, String), aeris_contracts::InstallProviderInstrument>>,
    liquidation_snapshots: Option<
        &'a BTreeMap<BarSeriesKey, Vec<crate::study::StudyVenueLiquidations>>,
    >,
    oi_snapshots: Option<&'a BTreeMap<BarSeriesKey, Vec<crate::study::StudyOpenInterestSample>>>,
    series_live: &SeriesLifecycles,
    input: &StudyMarketInput,
) -> Option<StudyLiveMarketData<'a>> {
    let needs_live_book = input.streams.contains(MarketStream::Quotes)
        || input.streams.contains(MarketStream::Trades)
        || input.streams.contains(MarketStream::Depth);
    let meta = order_books
        .get(&(
            input.series.provider_id.clone(),
            input.series.instrument_id.clone(),
        ))
        .filter(|book| book.instrument.entitlement_id == input.series.entitlement_id)
        .map(|book| build_instrument_meta(&book.instrument))
        .or_else(|| {
            catalog
                .and_then(|cat| {
                    cat.get(&(
                        input.series.provider_id.clone(),
                        input.series.instrument_id.clone(),
                    ))
                })
                .filter(|inst| inst.entitlement_id == input.series.entitlement_id)
                .map(build_instrument_meta)
        });
    let oi = oi_snapshots
        .and_then(|map| map.get(&input.series))
        .map_or(&[][..], Vec::as_slice);
    let liqs = liquidation_snapshots
        .and_then(|map| map.get(&input.series))
        .map_or(&[][..], Vec::as_slice);

    if !study_market_series_live_ready(engine, series_live, input) {
        if needs_live_book {
            return None;
        }
        if meta.is_some() || !oi.is_empty() || !liqs.is_empty() {
            return Some(
                StudyLiveMarketData::default()
                    .with_instrument_meta(meta)
                    .with_open_interest(oi)
                    .with_liquidations(liqs),
            );
        }
        return None;
    }
    let provider = engine.provider_status(&input.series.provider_id)?;
    let provider_generation = provider.generation?;
    let generation = provider_generation.0.get();
    if let Some(live) = order_books
        .values()
        .find_map(|book| book.study_live_market_data(input, generation))
    {
        return Some(
            live.with_instrument_meta(meta)
                .with_open_interest(oi)
                .with_liquidations(liqs),
        );
    }
    if needs_live_book {
        return None;
    }
    if meta.is_some() || !oi.is_empty() || !liqs.is_empty() {
        return Some(
            StudyLiveMarketData::default()
                .with_instrument_meta(meta)
                .with_open_interest(oi)
                .with_liquidations(liqs),
        );
    }
    None
}

impl Coordinator<'_> {
    pub(super) fn handle_study_command(&mut self, command: super::Command) {
        match command {
            super::Command::RegisterStudy(client_id, consumer_id, registration, reply) => {
                let _ =
                    reply.send(self.handle_register_study(client_id, consumer_id, registration));
            }
            super::Command::ReinitializeStudy(client_id, study_id, registration, reply) => {
                let _ =
                    reply.send(self.handle_reinitialize_study(client_id, study_id, registration));
            }
            super::Command::RemoveStudy(client_id, study_id, reply) => {
                let _ = reply.send(self.handle_remove_study(client_id, study_id));
            }
            super::Command::SetStudyChartContext(client_id, consumer_id, context, reply) => {
                let _ = reply.send(self.handle_set_study_chart_context(
                    client_id,
                    consumer_id,
                    context,
                ));
            }
            _ => {}
        }
    }

    pub(super) fn handle_register_study(
        &mut self,
        client_id: ClientId,
        consumer_id: ConsumerId,
        registration: super::super::NativeStudyRegistration,
    ) -> Result<super::super::StudyInstanceId, String> {
        authorize_consumer(&self.engine, client_id, consumer_id)?;
        let study_id = self
            .studies
            .register_native_for_consumer(consumer_id, registration)
            .map_err(|error| error.to_string())?;
        let prepared = self.reconcile_study_market_data().and_then(|()| {
            self.execute_study_change(StudyChange::Ready(study_id))
                .map(|batch| !batch.executed.is_empty())
                .map_err(|error| error.to_string())
        });
        match prepared {
            Ok(executed) => {
                if executed {
                    self.publish_study_outputs(&[study_id]);
                }
            }
            Err(error) => {
                let _ = self.studies.remove_subtree(study_id);
                let _ = self.reconcile_study_market_data();
                return Err(error);
            }
        }
        Ok(study_id)
    }

    pub(super) fn handle_remove_study(
        &mut self,
        client_id: ClientId,
        study_id: super::super::StudyInstanceId,
    ) -> Result<Vec<super::super::StudyInstanceId>, String> {
        let owner = self
            .studies
            .owner(study_id)
            .ok_or_else(|| "study instance is unavailable".to_string())?;
        authorize_consumer(&self.engine, client_id, owner)?;
        let removed = self
            .studies
            .remove_subtree(study_id)
            .map_err(|error| error.to_string())?;
        if let Some(events) = self.events.get_mut(&owner) {
            events.publish_study_removed(
                owner,
                self.engine
                    .current_demand(owner)
                    .and_then(|demand| demand.generation),
                &removed,
            );
        }
        self.reconcile_study_market_data()?;
        Ok(removed)
    }

    pub(super) fn handle_set_study_chart_context(
        &mut self,
        client_id: ClientId,
        consumer_id: ConsumerId,
        context: crate::study::StudyChartContext,
    ) -> Result<Vec<super::super::StudyInstanceId>, String> {
        authorize_consumer(&self.engine, client_id, consumer_id)?;
        let notified = self.studies.set_chart_context(consumer_id, context);
        let mut executed = Vec::new();
        for study_id in notified {
            if let Ok(batch) = self.execute_study_change(StudyChange::ViewportSubtree(study_id)) {
                executed.extend(batch.executed);
            }
        }
        if !executed.is_empty() {
            executed.sort_unstable();
            executed.dedup();
            self.publish_study_outputs(&executed);
        }
        Ok(executed)
    }

    pub(super) fn handle_reinitialize_study(
        &mut self,
        client_id: ClientId,
        study_id: super::super::StudyInstanceId,
        registration: super::super::NativeStudyRegistration,
    ) -> Result<Vec<super::super::StudyInstanceId>, String> {
        let owner = self
            .studies
            .owner(study_id)
            .ok_or_else(|| "study instance is unavailable".to_string())?;
        authorize_consumer(&self.engine, client_id, owner)?;
        let checkpoint = self
            .studies
            .checkpoint_subtree(study_id)
            .map_err(|error| error.to_string())?;
        let affected = self
            .studies
            .reinitialize_native_for_consumer(owner, study_id, registration)
            .map_err(|error| error.to_string())?;

        let prepared = self.reconcile_study_market_data().and_then(|()| {
            self.execute_study_change(StudyChange::ReadySubtree(study_id))
                .map(|batch| batch.executed)
                .map_err(|error| error.to_string())
        });
        match prepared {
            Ok(executed) => {
                if let Some(events) = self.events.get_mut(&owner) {
                    events.publish_study_invalidated(
                        owner,
                        self.engine
                            .current_demand(owner)
                            .and_then(|demand| demand.generation),
                        &affected,
                    );
                }
                self.publish_study_outputs(&executed);
                Ok(affected)
            }
            Err(error) => {
                self.studies.restore_subtree_checkpoint(checkpoint);
                if let Err(rollback_error) = self.reconcile_study_market_data() {
                    diagnostic!("Aeris study reinitialization rollback failed: {rollback_error}");
                }
                Err(error)
            }
        }
    }

    pub(in super::super) fn publish_study_outputs(
        &mut self,
        study_ids: &[super::super::StudyInstanceId],
    ) {
        for &study_id in study_ids {
            let Some(owner) = self.studies.owner(study_id) else {
                continue;
            };
            if !self
                .engine
                .current_demand(owner)
                .is_some_and(|demand| demand.resource_class.publishes_ui())
            {
                continue;
            }
            let Some(definition) = self.studies.definition(study_id) else {
                continue;
            };
            let study_identifier = definition.identifier.clone();
            let outputs = definition.outputs.clone();
            for (output_index, output) in outputs.into_iter().enumerate() {
                let output_id = super::super::StudyOutputId {
                    study_id,
                    output_index,
                };
                let Some(series) = self.studies.output_series(output_id).cloned() else {
                    continue;
                };
                if let Some(events) = self.events.get_mut(&owner) {
                    events.publish_study_output(MarketRuntimeEvent::StudyOutputSnapshot(
                        MarketStudyOutputSnapshot {
                            consumer_id: owner,
                            generation: self
                                .engine
                                .current_demand(owner)
                                .and_then(|demand| demand.generation),
                            study_id,
                            output_id,
                            study_identifier: study_identifier.clone(),
                            output,
                            stream_requirements: self
                                .studies
                                .input_stream_requirements(study_id)
                                .unwrap_or(StreamRequirements::NONE),
                            series,
                        },
                    ));
                }
            }
            let generation = self
                .engine
                .current_demand(owner)
                .and_then(|demand| demand.generation);
            let style_overlay = self.studies.resolved_style_overlay(study_id);
            let deltas = self.studies.take_scene_deltas(study_id);
            let alerts = self.studies.take_triggered_alerts(study_id);
            if let Some(events) = self.events.get_mut(&owner) {
                if let Some(overlay) = style_overlay {
                    events.publish_study_style_overlay(MarketRuntimeEvent::StudyStyleOverlay(
                        crate::MarketStudyStyleOverlay {
                            consumer_id: owner,
                            generation,
                            study_id,
                            study_identifier: study_identifier.clone(),
                            bar_colors: overlay.bar_colors,
                            background_colors: overlay.background_colors,
                            levels: overlay.levels,
                            fills: overlay.fills,
                            fill_bottom_colors: overlay.fill_bottom_colors,
                            fill_bar_colors: overlay.fill_bar_colors,
                            output_presentations: overlay.output_presentations,
                            candles: overlay.candles,
                            candles_as_bars: overlay.candles_as_bars,
                        },
                    ));
                }
                if !deltas.is_empty() {
                    events.publish_study_scene_delta(MarketRuntimeEvent::StudySceneDelta(
                        crate::MarketStudySceneDelta {
                            consumer_id: owner,
                            generation,
                            study_id,
                            study_identifier: study_identifier.clone(),
                            deltas,
                        },
                    ));
                }
                for alert in alerts {
                    events.publish_study_alert(MarketRuntimeEvent::StudyAlertTriggered(
                        crate::MarketStudyAlertTriggered {
                            consumer_id: owner,
                            generation,
                            study_id,
                            study_identifier: study_identifier.clone(),
                            event: alert,
                        },
                    ));
                }
            }
        }
    }

    #[allow(clippy::too_many_lines)]
    pub(in super::super) fn execute_study_change(
        &mut self,
        change: StudyChange<'_>,
    ) -> Result<StudyExecutionBatch, StudyRuntimeError> {
        if self.studies.is_empty() {
            return Ok(StudyExecutionBatch {
                executed: Vec::new(),
                errors: Vec::new(),
            });
        }
        if let StudyChange::NonBar(non_bar) = change
            && !self.studies.has_non_bar_dependents(non_bar)
        {
            return Ok(StudyExecutionBatch {
                executed: Vec::new(),
                errors: Vec::new(),
            });
        }
        let mut liquidation_snapshots =
            BTreeMap::<BarSeriesKey, Vec<crate::study::StudyVenueLiquidations>>::new();
        if !self.liquidation_breakdowns.is_empty() {
            for series in self.studies.market_leases_requiring_trades() {
                if let Some(reader) = self.liquidation_breakdowns.get(series.provider_id.as_str())
                    && let Some(provider_symbol) = self
                        .order_books
                        .get(&(series.provider_id.clone(), series.instrument_id.clone()))
                        .map(|book| book.instrument.provider_symbol.as_str())
                        .or_else(|| {
                            self.catalog
                                .get(&(series.provider_id.clone(), series.instrument_id.clone()))
                                .map(|inst| inst.provider_symbol.as_str())
                        })
                {
                    let raw_venues = reader(
                        provider_symbol,
                        series.period,
                        aeris_provider_spi::MAXIMUM_LIQUIDATION_POINTS,
                    );
                    if !raw_venues.is_empty() {
                        let converted = raw_venues
                            .into_iter()
                            .take(aeris_provider_spi::MAXIMUM_LIQUIDATION_VENUES)
                            .map(|v| crate::study::StudyVenueLiquidations {
                                venue_id: v.venue_id,
                                samples: v
                                    .samples
                                    .into_iter()
                                    .map(|s| crate::study::StudyLiquidationSample {
                                        timestamp_unix_nanos: s.timestamp_unix_nanos,
                                        long_usd: s.long_usd,
                                        short_usd: s.short_usd,
                                        long_contracts: s.long_contracts,
                                        short_contracts: s.short_contracts,
                                    })
                                    .collect(),
                            })
                            .collect();
                        liquidation_snapshots.insert(series.clone(), converted);
                    }
                }
            }
        }
        let mut oi_snapshots =
            BTreeMap::<BarSeriesKey, Vec<crate::study::StudyOpenInterestSample>>::new();
        {
            let oi_guard = self
                .open_interest_cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for series in self.studies.active_market_series() {
                let key = super::super::OpenInterestCacheKey {
                    provider: series.provider_id.clone(),
                    instrument_id: series.instrument_id.clone(),
                    period: series.period,
                };
                if let Some(samples) = oi_guard.get_any(&key)
                    && !samples.is_empty()
                {
                    oi_snapshots.insert(
                        series.clone(),
                        samples
                            .iter()
                            .map(|s| {
                                let close = s.contracts;
                                let high = s.high_contracts.unwrap_or(close).max(close);
                                let low = s.low_contracts.unwrap_or(close).min(close);
                                crate::study::StudyOpenInterestSample {
                                    timestamp_unix_nanos: s.timestamp_unix_nanos,
                                    open: close,
                                    high,
                                    low,
                                    close,
                                }
                            })
                            .collect(),
                    );
                }
            }
        }
        let engine = &self.engine;
        let order_books = &self.order_books;
        let catalog = &self.catalog;
        let series_live = &self.series;
        let studies = &mut self.studies;
        let snapshots_ref = (!liquidation_snapshots.is_empty()).then_some(&liquidation_snapshots);
        let oi_ref = (!oi_snapshots.is_empty()).then_some(&oi_snapshots);
        let mut live_market = |input: &StudyMarketInput| {
            study_live_market_data_full(
                engine,
                order_books,
                Some(catalog),
                snapshots_ref,
                oi_ref,
                series_live,
                input,
            )
        };
        match change {
            StudyChange::Ready(study_id) => {
                let executed =
                    studies.execute_ready_with_live(engine, study_id, &mut live_market)?;
                Ok(StudyExecutionBatch {
                    executed: if executed { vec![study_id] } else { Vec::new() },
                    errors: Vec::new(),
                })
            }
            StudyChange::ReadySubtree(study_id) => Ok(StudyExecutionBatch {
                executed: studies.execute_ready_subtree_with_live(
                    engine,
                    study_id,
                    &mut live_market,
                )?,
                errors: Vec::new(),
            }),
            StudyChange::ViewportSubtree(study_id) => Ok(StudyExecutionBatch {
                executed: studies.execute_viewport_change_subtree_with_live(
                    engine,
                    study_id,
                    &mut live_market,
                )?,
                errors: Vec::new(),
            }),
            StudyChange::Market(series) => {
                studies.execute_ready_for_market_with_live(engine, series, &mut live_market)
            }
            StudyChange::Bar(series, timestamp) => studies.execute_live_market_change_with_live(
                engine,
                series,
                timestamp,
                &mut live_market,
            ),
            StudyChange::History(series, first, last) => studies
                .execute_history_range_change_with_live(
                    engine,
                    series,
                    first,
                    last,
                    &mut live_market,
                ),
            StudyChange::NonBar(change) => {
                let mut market_ready = |input: &StudyMarketInput| {
                    study_market_series_live_ready(engine, series_live, input)
                };
                studies.execute_live_non_bar_change_with_live(
                    engine,
                    change,
                    &mut live_market,
                    &mut market_ready,
                )
            }
            StudyChange::FlushThrottled(now) => {
                let mut market_ready = |input: &StudyMarketInput| {
                    study_market_series_live_ready(engine, series_live, input)
                };
                studies.flush_due_throttled_studies_with_live(
                    engine,
                    now,
                    &mut live_market,
                    Some(&mut market_ready),
                )
            }
        }
    }

    pub(in super::super) fn flush_throttled_studies(&mut self) {
        let now = std::time::Instant::now();
        match self.execute_study_change(StudyChange::FlushThrottled(now)) {
            Ok(batch) => {
                if !batch.executed.is_empty() {
                    self.publish_study_outputs(&batch.executed);
                }
            }
            Err(error) => {
                diagnostic!("Aeris throttled study flush failed: {error}");
            }
        }
    }

    pub(super) fn reconcile_study_market_data(&mut self) -> Result<(), String> {
        let changes = self
            .studies
            .reconcile_market_leases(&mut self.engine)
            .map_err(|error| error.to_string())?;
        self.reconcile_order_books();

        for change in &changes {
            match change.kind {
                StudyMarketLeaseChangeKind::Acquired => {
                    self.prepare_study_market_series(&change.series, change.streams)?;
                }
                StudyMarketLeaseChangeKind::Updated => {
                    self.ensure_realtime(&change.series)?;
                }
                StudyMarketLeaseChangeKind::Released => {}
            }
        }
        self.release_unused_live_market_data();
        Ok(())
    }

    fn prepare_study_market_series(
        &mut self,
        series: &BarSeriesKey,
        streams: StreamRequirements,
    ) -> Result<(), String> {
        if !self.ensure_provider_connection(&series.provider_id) {
            return Err("provider connection is not ready".into());
        }
        let provider_generation = self.provider_generation_for_series(series)?;
        self.ensure_realtime(series)?;
        if !streams.contains(MarketStream::Bars) {
            return Ok(());
        }
        if let Some(snapshot) = self.engine.series_snapshot(series) {
            self.prepare_cached_demand(series, provider_generation, &snapshot)?;
            return Ok(());
        }
        self.enqueue_history_recovery(series, provider_generation)
            .map_err(str::to_string)
    }
}
