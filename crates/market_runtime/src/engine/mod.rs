//! Headless single-owner market state for the `Aeris` desktop runtime.
//!
//! This crate contains no GPUI, transport serialization, provider sockets,
//! storage, threads, or global mutable state. The desktop runtime owns one `MarketEngine`
//! and passes ordinary typed commands and canonical provider results into it.

mod data_lease;
mod demand;
pub mod fence;
mod provider_manager;
mod publication;
mod series_store;
mod subscription_registry;

pub use demand::{
    ConsumerDemand, ConsumerIdentity, ConsumerResourceClass, MarketStream, StreamRequirements,
};
pub use provider_manager::{
    ProviderCapabilities, ProviderConfig, ProviderHealth, ProviderRequest, ProviderStatus,
};
pub use publication::{ConsumerPublication, ConsumerSeriesUpdate};
pub use series_store::{SeriesSegments, SeriesSnapshot, SeriesTailOperation, SeriesView};
pub use subscription_registry::SubscriptionStatus;

use aeris_instruments::InstrumentId;
use aeris_market_data::{BarSeriesKey, MarketBar, MarketDataValidationError};
use data_lease::DataLeaseRegistry;
use demand::DemandRegistry;
use provider_manager::ProviderManager;
use publication::PublicationManager;
use series_store::SeriesStore;
use std::{
    error::Error,
    fmt,
    num::{NonZeroU64, NonZeroUsize},
};
use subscription_registry::SubscriptionRegistry;

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct ClientId(pub NonZeroU64);

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct WorkspaceId(pub NonZeroU64);

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct ConsumerId(pub NonZeroU64);

/// Runtime-owned identity for one non-presentation market-data lease.
///
/// Data leases participate in the same authoritative shared subscription set as
/// chart consumers without becoming fake UI consumers or receiving publications.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct MarketDataLeaseId(pub NonZeroU64);

/// Instrument demand does not inherit a chart period or create synthetic bars.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct InstrumentStreamKey {
    pub provider: String,
    pub instrument: InstrumentId,
    pub entitlement: Option<String>,
}

impl InstrumentStreamKey {
    /// Checks a bounded route before it enters the shared demand owner.
    ///
    /// # Errors
    /// Returns an error for empty or oversized provider/entitlement identity.
    pub fn validate(&self) -> Result<(), EngineError> {
        if self.provider.trim().is_empty()
            || self.provider.len() > 256
            || self.instrument.as_str().len() > 256
            || self
                .entitlement
                .as_ref()
                .is_some_and(|entitlement| entitlement.trim().is_empty() || entitlement.len() > 256)
        {
            return Err(EngineError::InvalidInstrumentStreamKey);
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum MarketDemandKey {
    Series(BarSeriesKey),
    Instrument(InstrumentStreamKey),
}

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum LeaseOwner {
    Consumer(ConsumerId),
    Trading,
    PriceAlerts,
}

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct GenerationId(pub NonZeroU64);

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct ProviderGeneration(pub NonZeroU64);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Viewport {
    pub start_unix_nanos: i64,
    pub end_unix_nanos: i64,
}

impl Viewport {
    /// Creates a non-empty visible range.
    ///
    /// # Errors
    /// Returns [`EngineError::InvalidViewport`] unless start is before end.
    pub fn try_new(start_unix_nanos: i64, end_unix_nanos: i64) -> Result<Self, EngineError> {
        if start_unix_nanos >= end_unix_nanos {
            return Err(EngineError::InvalidViewport);
        }
        Ok(Self {
            start_unix_nanos,
            end_unix_nanos,
        })
    }
}

/// Decimal scales supplied by the provider, checked when installing series data.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SeriesScales {
    pub price: u8,
    pub quantity: u8,
}

impl SeriesScales {
    #[must_use]
    pub const fn new(price: u8, quantity: u8) -> Self {
        Self { price, quantity }
    }
}

/// Upper bounds on engine resources across all subscriptions.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MarketEngineConfig {
    pub consumers: NonZeroUsize,
    pub series: NonZeroUsize,
    pub bars: NonZeroUsize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MarketEngineMetrics {
    pub active_consumers: usize,
    pub registered_providers: usize,
    pub active_subscriptions: usize,
    pub stored_series: usize,
    pub stored_bars: usize,
    pub approximate_series_bytes: usize,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum EngineError {
    InvalidProviderIdentity,
    InvalidProviderReconnectPolicy,
    DuplicateProvider(String),
    UnknownProvider(String),
    StaleProviderGeneration {
        current: Option<ProviderGeneration>,
        received: ProviderGeneration,
    },
    ProviderSessionUnavailable(String),
    UnsupportedProviderRequest {
        provider: String,
        request: ProviderRequest,
    },
    DuplicateConsumer(ConsumerId),
    UnknownConsumer(ConsumerId),
    ConsumerHasNoSeries(ConsumerId),
    ConsumerLimitExceeded {
        maximum: NonZeroUsize,
    },
    DataLeaseLimitExceeded {
        maximum: NonZeroUsize,
    },
    DataLeaseIdentityExhausted,
    UnknownDataLease(MarketDataLeaseId),
    InvalidInstrumentStreamKey,
    EmptyStreamRequirements,
    StaleConsumerGeneration {
        consumer_id: ConsumerId,
        current: GenerationId,
        received: GenerationId,
    },
    InvalidViewport,
    InvalidSeriesPrecision,
    EmptySeries,
    DiscontinuousSeries {
        expected: u64,
        received: u64,
    },
    NonIncreasingSeriesTime,
    SeriesLimitExceeded {
        maximum: NonZeroUsize,
    },
    BarLimitExceeded {
        maximum: NonZeroUsize,
        requested: usize,
    },
    StaleSeriesGeneration {
        current: ProviderGeneration,
        received: ProviderGeneration,
    },
    ConflictingSeriesGeneration(ProviderGeneration),
    CapacityOverflow,
    InvalidMarketData(MarketDataValidationError),
}

impl From<MarketDataValidationError> for EngineError {
    fn from(error: MarketDataValidationError) -> Self {
        Self::InvalidMarketData(error)
    }
}

fn write_limit(f: &mut fmt::Formatter<'_>, resource: &str, maximum: NonZeroUsize) -> fmt::Result {
    write!(f, "{resource} limit {maximum} exceeded")
}
impl fmt::Display for EngineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::InvalidProviderIdentity => "provider identity is invalid",
            Self::InvalidProviderReconnectPolicy => "provider reconnect policy is invalid",
            Self::DuplicateProvider(provider) => {
                return write!(f, "provider {provider} is already registered");
            }
            Self::UnknownProvider(provider) => {
                return write!(f, "provider {provider} is not registered");
            }
            Self::StaleProviderGeneration { .. } => "provider generation is stale",
            Self::ProviderSessionUnavailable(provider) => {
                return write!(f, "provider {provider} has no active session");
            }
            Self::UnsupportedProviderRequest { provider, request } => {
                return write!(f, "provider {provider} does not support {request:?}");
            }
            Self::DuplicateConsumer(id) => {
                return write!(f, "consumer {} is already registered", id.0);
            }
            Self::UnknownConsumer(id) => {
                return write!(f, "consumer {} is not registered", id.0);
            }
            Self::ConsumerHasNoSeries(id) => {
                return write!(f, "consumer {} has no series demand", id.0);
            }
            Self::ConsumerLimitExceeded { maximum } => return write_limit(f, "consumer", *maximum),
            Self::DataLeaseLimitExceeded { maximum } => {
                return write_limit(f, "market data lease", *maximum);
            }
            Self::DataLeaseIdentityExhausted => "market data lease identity exhausted",
            Self::UnknownDataLease(id) => {
                return write!(f, "market data lease {} is not registered", id.0);
            }
            Self::InvalidInstrumentStreamKey => "instrument stream identity is invalid",
            Self::EmptyStreamRequirements => "consumer demand must request at least one stream",
            Self::StaleConsumerGeneration { .. } => "consumer generation is stale",
            Self::InvalidViewport => "viewport start must precede end",
            Self::InvalidSeriesPrecision => "series decimal precision exceeds 18 places",
            Self::EmptySeries => "series snapshot must contain bars",
            Self::DiscontinuousSeries { expected, received } => {
                return write!(
                    f,
                    "series sequence gap: expected {expected}, received {received}"
                );
            }
            Self::NonIncreasingSeriesTime => "series timestamps must increase",
            Self::SeriesLimitExceeded { maximum } => return write_limit(f, "series", *maximum),
            Self::BarLimitExceeded { maximum, requested } => {
                return write!(
                    f,
                    "bar limit {maximum} exceeded by requested total {requested}"
                );
            }
            Self::StaleSeriesGeneration { .. } => "series provider generation is stale",
            Self::ConflictingSeriesGeneration(_) => {
                "one provider generation produced conflicting series snapshots"
            }
            Self::CapacityOverflow => "market engine capacity arithmetic overflowed",
            Self::InvalidMarketData(error) => {
                return write!(f, "canonical market data is invalid: {error}");
            }
        };
        f.write_str(message)
    }
}

impl Error for EngineError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::InvalidMarketData(error) => Some(error),
            _ => None,
        }
    }
}

pub struct MarketEngine {
    demands: DemandRegistry,
    data_leases: DataLeaseRegistry,
    providers: ProviderManager,
    series: SeriesStore,
    subscriptions: SubscriptionRegistry,
    publications: PublicationManager,
}

impl MarketEngine {
    #[must_use]
    pub fn new(config: MarketEngineConfig) -> Self {
        Self::with_lease_capacity(config, config.series)
    }

    /// Reserves one shared bounded lease capacity for series and instrument
    /// interests without changing the canonical series-store limit.
    #[must_use]
    pub fn with_lease_capacity(config: MarketEngineConfig, maximum_leases: NonZeroUsize) -> Self {
        Self {
            demands: DemandRegistry::new(config.consumers),
            data_leases: DataLeaseRegistry::new(maximum_leases),
            providers: ProviderManager::new(),
            series: SeriesStore::new(config.series, config.bars),
            subscriptions: SubscriptionRegistry::new(),
            publications: PublicationManager::new(),
        }
    }

    /// Registers one provider capability boundary.
    ///
    /// # Errors
    /// Returns an error for invalid or duplicate provider identity.
    pub fn register_provider(
        &mut self,
        provider: String,
        config: ProviderConfig,
    ) -> Result<(), EngineError> {
        self.providers.register(provider, config)
    }

    /// Begins a strictly newer provider session generation.
    ///
    /// # Errors
    /// Returns an error for an unknown provider or stale generation.
    pub fn begin_provider_session(
        &mut self,
        provider: &str,
        generation: ProviderGeneration,
    ) -> Result<(), EngineError> {
        self.providers.begin_session(provider, generation)
    }

    /// Applies health only to the exact active provider generation.
    ///
    /// # Errors
    /// Returns an error for an unknown provider or stale generation.
    pub fn set_provider_health(
        &mut self,
        provider: &str,
        generation: ProviderGeneration,
        health: ProviderHealth,
    ) -> Result<(), EngineError> {
        self.providers.set_health(provider, generation, health)
    }

    /// Ends the exact active provider session without discarding its generation fence.
    ///
    /// # Errors
    /// Returns an error for an unknown provider or stale generation.
    pub fn end_provider_session(
        &mut self,
        provider: &str,
        generation: ProviderGeneration,
    ) -> Result<(), EngineError> {
        self.providers.end_session(provider, generation)
    }

    /// Verifies that the configured provider session can route one request class.
    ///
    /// # Errors
    /// Returns an error for an unknown, inactive, or incapable provider session.
    pub fn verify_provider_request(
        &self,
        provider: &str,
        request: ProviderRequest,
    ) -> Result<(), EngineError> {
        self.providers.verify_request(provider, request)
    }

    /// Verifies provider stream capabilities without requiring an active
    /// provider session. Resume code uses this before sending the control that
    /// causes a suspended provider worker to create its next generation.
    ///
    /// # Errors
    /// Returns an error for an unknown provider or unsupported stream set.
    pub fn verify_provider_stream_requirements(
        &self,
        provider: &str,
        streams: StreamRequirements,
    ) -> Result<(), EngineError> {
        self.providers.verify_streams(provider, streams)
    }

    #[must_use]
    pub fn provider_status(&self, provider: &str) -> Option<ProviderStatus> {
        self.providers.status(provider)
    }

    #[must_use]
    pub fn provider_account_id(&self, provider: &str) -> Option<&str> {
        self.providers.account_id(provider)
    }

    #[must_use]
    pub fn provider_reconnect_delay(&self, provider: &str) -> Option<std::time::Duration> {
        self.providers.reconnect_delay(provider)
    }

    /// Registers one independently generated chart or Order Book consumer.
    ///
    /// # Errors
    /// Returns an error for duplicate identity or the configured consumer bound.
    pub fn register_consumer(
        &mut self,
        identity: ConsumerIdentity,
        visible: bool,
    ) -> Result<(), EngineError> {
        self.register_consumer_with_class(
            identity,
            if visible {
                ConsumerResourceClass::Foreground
            } else {
                ConsumerResourceClass::Background
            },
        )
    }

    /// Registers one independently generated consumer with an exact resource class.
    ///
    /// # Errors
    /// Returns an error for duplicate identity or the configured consumer bound.
    pub fn register_consumer_with_class(
        &mut self,
        identity: ConsumerIdentity,
        resource_class: ConsumerResourceClass,
    ) -> Result<(), EngineError> {
        self.demands.register(identity, resource_class)
    }

    /// Makes a newer series generation authoritative immediately.
    ///
    /// A memory hit returns a covering publication without provider work.
    ///
    /// # Errors
    /// Returns an error for invalid series, unknown consumer, or stale generation.
    pub fn set_series_demand(
        &mut self,
        consumer_id: ConsumerId,
        generation: GenerationId,
        series: &BarSeriesKey,
    ) -> Result<Option<ConsumerPublication>, EngineError> {
        self.set_series_demand_with_streams(
            consumer_id,
            generation,
            series,
            StreamRequirements::BARS,
        )
    }

    /// Makes a newer series and its explicit upstream stream requirements authoritative.
    ///
    /// # Errors
    /// Returns an error for invalid series, unsupported streams, unknown consumer, or stale generation.
    pub fn set_series_demand_with_streams(
        &mut self,
        consumer_id: ConsumerId,
        generation: GenerationId,
        series: &BarSeriesKey,
        streams: StreamRequirements,
    ) -> Result<Option<ConsumerPublication>, EngineError> {
        self.providers
            .verify_streams(&series.provider_id, streams)?;
        let previous = self.demands.current(consumer_id).and_then(|demand| {
            demand
                .series
                .as_ref()
                .zip(demand.streams)
                .map(|(series, streams)| (series.clone(), streams))
        });
        let changed = self
            .demands
            .set_series(consumer_id, generation, series.clone(), streams)?;
        if changed {
            let resource_class = self
                .demands
                .current(consumer_id)
                .map(|demand| demand.resource_class)
                .ok_or(EngineError::UnknownConsumer(consumer_id))?;
            if resource_class.retains_subscription() {
                self.subscriptions.replace(
                    consumer_id,
                    previous
                        .as_ref()
                        .map(|(series, streams)| (series, *streams)),
                    series,
                    streams,
                );
            } else if let Some((previous_series, _)) = previous.as_ref() {
                self.subscriptions.remove(consumer_id, previous_series);
            }
            self.publications.remove(consumer_id);
        }
        if !self
            .demands
            .current(consumer_id)
            .is_some_and(|demand| demand.resource_class.publishes_ui())
        {
            return Ok(None);
        }
        self.series.get(series).map_or(Ok(None), |snapshot| {
            self.publications
                .publish(consumer_id, generation, snapshot)
                .map(Some)
        })
    }

    /// Restores a prior consumer selection if the attempted replacement failed
    /// before its outcome was published. The rejected generation must still be
    /// current, so this cannot roll back a newer accepted command.
    ///
    /// # Errors
    /// Rejects a retired or foreign consumer generation without changing state.
    pub fn rollback_series_demand(
        &mut self,
        consumer_id: ConsumerId,
        rejected: GenerationId,
        previous: &ConsumerDemand,
    ) -> Result<(), EngineError> {
        let current = self
            .demands
            .current(consumer_id)
            .cloned()
            .ok_or(EngineError::UnknownConsumer(consumer_id))?;
        self.demands
            .rollback_series(consumer_id, rejected, previous.clone())?;
        if current.resource_class.retains_subscription() {
            if let Some(current_series) = current.series.as_ref() {
                self.subscriptions.remove(consumer_id, current_series);
            }
            if let Some((series, streams)) = previous.series.as_ref().zip(previous.streams) {
                self.subscriptions
                    .replace(consumer_id, None, series, streams);
            }
        }
        self.publications.suspend(consumer_id);
        Ok(())
    }

    /// Updates viewport demand only for the current consumer generation.
    ///
    /// # Errors
    /// Returns an error for unknown consumer or stale generation.
    pub fn set_viewport(
        &mut self,
        consumer_id: ConsumerId,
        generation: GenerationId,
        viewport: Viewport,
    ) -> Result<(), EngineError> {
        self.demands.set_viewport(consumer_id, generation, viewport)
    }

    /// Replaces the exact upstream stream set for the current series without
    /// changing its selection generation or recreating cached series state.
    ///
    /// # Errors
    /// Returns an error for unknown consumers, stale generations, empty stream
    /// sets, or provider capabilities that cannot satisfy the new demand.
    pub fn set_stream_requirements(
        &mut self,
        consumer_id: ConsumerId,
        generation: GenerationId,
        streams: StreamRequirements,
    ) -> Result<bool, EngineError> {
        let previous = self
            .demands
            .current(consumer_id)
            .cloned()
            .ok_or(EngineError::UnknownConsumer(consumer_id))?;
        let series = previous
            .series
            .as_ref()
            .ok_or(EngineError::ConsumerHasNoSeries(consumer_id))?;
        self.providers
            .verify_streams(&series.provider_id, streams)?;
        let previous_streams = previous
            .streams
            .ok_or(EngineError::ConsumerHasNoSeries(consumer_id))?;
        if !self.demands.set_streams(consumer_id, generation, streams)? {
            return Ok(false);
        }
        if previous.resource_class.retains_subscription() {
            self.subscriptions.replace(
                consumer_id,
                Some((series, previous_streams)),
                series,
                streams,
            );
        }
        Ok(true)
    }

    /// Acquires one runtime-owned non-presentation data lease.
    ///
    /// Leases share the exact provider subscription registry used by ordinary
    /// consumers, but they do not allocate a consumer, viewport, publication
    /// queue, or UI generation. This is the internal demand boundary for work
    /// such as studies that can require several canonical series at once.
    ///
    /// A cached canonical snapshot is returned when one already exists. The
    /// caller remains responsible for scheduling provider history when it does
    /// not, because provider I/O is composed by `market_runtime`.
    ///
    /// # Errors
    /// Returns an error for invalid series, empty/unsupported stream sets, or
    /// exhaustion of the engine's bounded lease capacity.
    pub fn acquire_data_lease(
        &mut self,
        series: &BarSeriesKey,
        streams: StreamRequirements,
    ) -> Result<(MarketDataLeaseId, Option<Arc<SeriesSnapshot>>), EngineError> {
        series.validate()?;
        if streams.is_empty() {
            return Err(EngineError::EmptyStreamRequirements);
        }
        self.providers
            .verify_streams(&series.provider_id, streams)?;
        let lease_id = self
            .data_leases
            .acquire(MarketDemandKey::Series(series.clone()), streams)?;
        self.subscriptions
            .replace_lease(lease_id, None, series, streams);
        Ok((lease_id, self.series.get(series)))
    }

    /// Replaces the series and stream requirements for one existing runtime lease.
    ///
    /// # Errors
    /// Returns an error for an unknown lease, invalid series, empty/unsupported
    /// streams, or provider capability mismatch.
    pub fn update_data_lease(
        &mut self,
        lease_id: MarketDataLeaseId,
        series: &BarSeriesKey,
        streams: StreamRequirements,
    ) -> Result<Option<Arc<SeriesSnapshot>>, EngineError> {
        series.validate()?;
        if streams.is_empty() {
            return Err(EngineError::EmptyStreamRequirements);
        }
        self.providers
            .verify_streams(&series.provider_id, streams)?;
        let previous = self
            .data_leases
            .current(lease_id)
            .cloned()
            .ok_or(EngineError::UnknownDataLease(lease_id))?;
        let MarketDemandKey::Series(previous_series) = &previous.key else {
            return Err(EngineError::UnknownDataLease(lease_id));
        };
        if previous.key == MarketDemandKey::Series(series.clone()) && previous.streams == streams {
            return Ok(self.series.get(series));
        }
        self.data_leases
            .replace(lease_id, MarketDemandKey::Series(series.clone()), streams)?;
        self.subscriptions.replace_lease(
            lease_id,
            Some((previous_series, previous.streams)),
            series,
            streams,
        );
        Ok(self.series.get(series))
    }

    /// Releases one runtime-owned data lease and only the provider demand that
    /// no remaining consumer or lease still requires.
    #[must_use]
    pub fn release_data_lease(&mut self, lease_id: MarketDataLeaseId) -> bool {
        let Some(removed) = self.data_leases.remove(lease_id) else {
            return false;
        };
        if let MarketDemandKey::Series(series) = &removed.key {
            self.subscriptions.remove_lease(lease_id, series);
        }
        true
    }

    /// Returns one current runtime-owned data lease.
    #[must_use]
    pub fn data_lease(
        &self,
        lease_id: MarketDataLeaseId,
    ) -> Option<(&BarSeriesKey, StreamRequirements)> {
        self.data_leases
            .current(lease_id)
            .and_then(|lease| match &lease.key {
                MarketDemandKey::Series(series) => Some((series, lease.streams)),
                MarketDemandKey::Instrument(_) => None,
            })
    }

    /// Acquires a standalone instrument interest in the same bounded registry
    /// as chart and study leases. The caller must release the returned ID.
    ///
    /// # Errors
    /// Returns a typed validation, capability or capacity error without mutation.
    pub fn acquire_instrument_lease(
        &mut self,
        key: &InstrumentStreamKey,
        streams: StreamRequirements,
    ) -> Result<MarketDataLeaseId, EngineError> {
        key.validate()?;
        if streams.is_empty() || streams.contains(MarketStream::Bars) {
            return Err(EngineError::EmptyStreamRequirements);
        }
        self.providers.verify_streams(&key.provider, streams)?;
        self.data_leases
            .acquire(MarketDemandKey::Instrument(key.clone()), streams)
    }

    /// Replaces an owner's interest set transactionally; removes demand when
    /// no other owner or lease references the instrument and entitlement.
    ///
    /// # Errors
    /// Returns an error for malformed, unsupported or over-capacity interest.
    pub fn set_instrument_leases(
        &mut self,
        owner: LeaseOwner,
        keys: std::collections::BTreeSet<InstrumentStreamKey>,
        streams: StreamRequirements,
    ) -> Result<(), EngineError> {
        if !keys.is_empty() && (streams.is_empty() || streams.contains(MarketStream::Bars)) {
            return Err(EngineError::EmptyStreamRequirements);
        }
        for key in &keys {
            key.validate()?;
            self.providers.verify_streams(&key.provider, streams)?;
        }
        self.data_leases.set_instruments(owner, keys, streams)
    }

    /// Shared upstream quote demand including independently leased interests.
    pub fn instrument_subscriptions(
        &self,
    ) -> impl Iterator<Item = (InstrumentStreamKey, StreamRequirements)> {
        self.data_leases.instrument_subscriptions().into_iter()
    }

    /// Returns the number of live runtime-owned market-data leases.
    #[must_use]
    pub fn data_lease_count(&self) -> usize {
        self.data_leases.len()
    }

    /// Returns the fixed runtime-owned lease capacity.
    #[must_use]
    pub const fn maximum_data_leases(&self) -> NonZeroUsize {
        self.data_leases.maximum()
    }

    /// Verifies that `additional` new runtime leases can be allocated without
    /// mutating engine state.
    ///
    /// # Errors
    /// Returns an error when the bounded lease capacity or monotonic lease-ID
    /// space cannot satisfy the requested acquisitions.
    pub fn preflight_data_lease_acquisitions(&self, additional: usize) -> Result<(), EngineError> {
        self.data_leases.preflight_acquisitions(additional)
    }

    /// Returns the bounded retained viewport intents for one canonical series.
    ///
    /// Foreground and background consumers retain provider demand; warm and
    /// detached consumers do not drive provider backfill until they reattach.
    #[must_use]
    pub fn retained_viewports(
        &self,
        series: &BarSeriesKey,
    ) -> Vec<(ConsumerId, GenerationId, Viewport)> {
        self.demands.retained_viewports(series)
    }

    /// Returns the deterministic foreground viewport that owns bounded history
    /// backfill when several visible consumers share one canonical series.
    ///
    /// `DemandRegistry` is keyed by `ConsumerId`, so the lowest current consumer
    /// id wins. Other foreground consumers still consume the same immutable
    /// canonical window but cannot force it to ping-pong between disjoint ranges.
    #[must_use]
    pub fn primary_retained_viewport(
        &self,
        series: &BarSeriesKey,
    ) -> Option<(ConsumerId, GenerationId, Viewport)> {
        self.demands.primary_retained_viewport(series)
    }

    /// Returns the complete bounded shared upstream subscription set.
    ///
    /// This is the authoritative provider-work view derived from consumer
    /// demand. Presentation/event sinks must not be used as a proxy for it.
    #[must_use]
    pub fn subscriptions(&self) -> Vec<(BarSeriesKey, SubscriptionStatus)> {
        self.subscriptions.all()
    }

    /// Updates resource priority without recreating market state.
    ///
    /// # Errors
    /// Returns an error for an unknown consumer.
    pub fn set_visibility(
        &mut self,
        consumer_id: ConsumerId,
        visible: bool,
    ) -> Result<(), EngineError> {
        self.set_resource_class(
            consumer_id,
            if visible {
                ConsumerResourceClass::Foreground
            } else {
                ConsumerResourceClass::Background
            },
        )
        .map(|_| ())
    }

    /// Applies a resource-class transition without recreating provider state.
    ///
    /// Background and detached consumers release upstream demand while retaining
    /// their cached series reference. Re-entering foreground publishes a cached
    /// covering snapshot immediately.
    ///
    /// # Errors
    /// Returns an error for an unknown consumer or publication generation overflow.
    pub fn set_resource_class(
        &mut self,
        consumer_id: ConsumerId,
        resource_class: ConsumerResourceClass,
    ) -> Result<Option<ConsumerPublication>, EngineError> {
        let previous = self
            .demands
            .current(consumer_id)
            .cloned()
            .ok_or(EngineError::UnknownConsumer(consumer_id))?;
        if !self
            .demands
            .set_resource_class(consumer_id, resource_class)?
        {
            return Ok(None);
        }
        let Some(series) = previous.series.as_ref() else {
            return Ok(None);
        };
        let streams = previous.streams.unwrap_or(StreamRequirements::NONE);
        if previous.resource_class.retains_subscription() && !resource_class.retains_subscription()
        {
            self.subscriptions.remove(consumer_id, series);
        } else if !previous.resource_class.retains_subscription()
            && resource_class.retains_subscription()
            && !streams.is_empty()
        {
            self.subscriptions
                .replace(consumer_id, None, series, streams);
        }
        if !resource_class.publishes_ui() {
            self.publications.suspend(consumer_id);
            return Ok(None);
        }
        let Some(generation) = previous.generation else {
            return Ok(None);
        };
        self.series.get(series).map_or(Ok(None), |snapshot| {
            self.publications
                .publish(consumer_id, generation, snapshot)
                .map(Some)
        })
    }

    /// Installs one canonical covering snapshot and publishes it to every current matching demand.
    ///
    /// Valid results remain useful even if the requesting consumer has since moved on.
    ///
    /// # Errors
    /// Returns an error for provider-generation, canonical-data, sequence, or capacity failure.
    pub fn install_history(
        &mut self,
        provider_generation: ProviderGeneration,
        series: &BarSeriesKey,
        price_scale: u8,
        quantity_scale: u8,
        bars: impl AsRef<[MarketBar]>,
    ) -> Result<Vec<ConsumerPublication>, EngineError> {
        self.providers
            .verify_generation(&series.provider_id, provider_generation)?;
        self.providers
            .verify_request(&series.provider_id, ProviderRequest::HistoricalBars)?;
        let snapshot = self.series.install(
            series.clone(),
            provider_generation,
            price_scale,
            quantity_scale,
            bars.as_ref(),
        )?;
        self.publish_snapshot(series, &snapshot)
    }

    /// Replaces a canonical series with one validated covering image.
    ///
    /// Unlike ordinary history installation this permits an interior timestamp
    /// repair and keeps consumer publication generations monotonic. With
    /// `publish` set to false the image installs silently, so a background
    /// working-window fill reaches consumers through one later
    /// [`MarketEngine::publish_series_snapshot`] step instead of per page.
    ///
    /// # Errors
    /// Returns an error for stale provider generation, precision, canonical
    /// data, or configured capacity.
    pub fn replace_covering_history(
        &mut self,
        provider_generation: ProviderGeneration,
        series: &BarSeriesKey,
        scales: SeriesScales,
        bars: impl AsRef<[MarketBar]>,
        publish: bool,
    ) -> Result<Vec<ConsumerPublication>, EngineError> {
        self.providers
            .verify_generation(&series.provider_id, provider_generation)?;
        self.providers
            .verify_request(&series.provider_id, ProviderRequest::HistoricalBars)?;
        let snapshot = self.series.replace_covering(
            series,
            provider_generation,
            scales.price,
            scales.quantity,
            bars.as_ref(),
        )?;
        if publish {
            self.publish_snapshot(series, &snapshot)
        } else {
            Ok(Vec::new())
        }
    }

    /// Replaces one canonical series with a bounded historical working window.
    ///
    /// Unlike [`MarketEngine::replace_covering_history`], this deliberately does
    /// not retain an existing forming tail. Runtime uses it only after declaring
    /// the canonical window detached from live while the provider-owned live
    /// handoff continues independently.
    ///
    /// # Errors
    /// Returns an error for stale provider generation, precision, invalid bars,
    /// publication capacity, or the configured global bar ceiling.
    pub fn replace_history_window(
        &mut self,
        provider_generation: ProviderGeneration,
        series: &BarSeriesKey,
        scales: SeriesScales,
        bars: impl AsRef<[MarketBar]>,
        publish: bool,
    ) -> Result<Vec<ConsumerPublication>, EngineError> {
        let snapshot =
            self.replace_chart_window(provider_generation, series, scales, bars.as_ref(), false)?;
        if publish {
            self.publish_snapshot(series, &snapshot)
        } else {
            Ok(Vec::new())
        }
    }

    pub(crate) fn replace_chart_window(
        &mut self,
        provider_generation: ProviderGeneration,
        series: &BarSeriesKey,
        scales: SeriesScales,
        bars: &[MarketBar],
        forming: bool,
    ) -> Result<Arc<SeriesSnapshot>, EngineError> {
        self.providers
            .verify_generation(&series.provider_id, provider_generation)?;
        self.providers
            .verify_request(&series.provider_id, ProviderRequest::HistoricalBars)?;
        self.series
            .replace_window(series, provider_generation, scales, bars, forming)
    }

    /// Publishes the current covering snapshot of one installed series to every
    /// matching consumer; a series without installed history publishes nothing.
    ///
    /// # Errors
    /// Returns an error for publication-manager capacity failure.
    pub fn publish_series_snapshot(
        &mut self,
        series: &BarSeriesKey,
    ) -> Result<Vec<ConsumerPublication>, EngineError> {
        match self.series.get(series) {
            Some(snapshot) => self.publish_snapshot(series, &snapshot),
            None => Ok(Vec::new()),
        }
    }

    /// Installs one bounded live covering image and publishes it to matching demand.
    ///
    /// The newest forming bar may be revised within the same provider generation;
    /// completed overlap remains immutable.
    ///
    /// # Errors
    /// Returns an error for stale generation, invalid continuity, precision, or capacity.
    pub fn install_realtime(
        &mut self,
        provider_generation: ProviderGeneration,
        series: &BarSeriesKey,
        scales: SeriesScales,
        bars: impl AsRef<[MarketBar]>,
        forming: bool,
    ) -> Result<Vec<ConsumerPublication>, EngineError> {
        self.providers
            .verify_generation(&series.provider_id, provider_generation)?;
        self.providers
            .verify_request(&series.provider_id, ProviderRequest::RealtimeBars)?;
        let snapshot = self.series.install_realtime(
            series.clone(),
            provider_generation,
            scales,
            bars.as_ref(),
            forming,
        )?;
        self.publish_snapshot(series, &snapshot)
    }

    fn publish_snapshot(
        &mut self,
        series: &BarSeriesKey,
        snapshot: &Arc<SeriesSnapshot>,
    ) -> Result<Vec<ConsumerPublication>, EngineError> {
        self.demands
            .matching(series)
            .into_iter()
            .map(|(consumer_id, generation)| {
                self.publications
                    .publish(consumer_id, generation, Arc::clone(snapshot))
            })
            .collect()
    }

    /// Installs only the changed live tail and publishes one incremental update.
    ///
    /// Completed history remains shared and immutable while revisions to the forming
    /// bar replace the prior tail without rebuilding the covering series.
    ///
    /// # Errors
    /// Returns an error for stale generation, invalid continuity, precision, or capacity.
    pub fn install_realtime_tail(
        &mut self,
        provider_generation: ProviderGeneration,
        series: &BarSeriesKey,
        scales: SeriesScales,
        bar: MarketBar,
        forming: bool,
    ) -> Result<Vec<ConsumerSeriesUpdate>, EngineError> {
        self.providers
            .verify_generation(&series.provider_id, provider_generation)?;
        self.providers
            .verify_request(&series.provider_id, ProviderRequest::RealtimeBars)?;
        let tail =
            self.series
                .install_realtime_tail(series, provider_generation, scales, bar, forming)?;
        self.demands
            .matching(series)
            .into_iter()
            .map(|(consumer_id, generation)| {
                self.publications
                    .publish_update(consumer_id, generation, series, tail)
            })
            .collect()
    }

    /// Replaces one completed live bar with an authoritative provider value.
    ///
    /// The bar must identify an existing completed bucket exactly. The forming
    /// tail remains intact and the replacement is published as a new canonical
    /// snapshot to each matching consumer.
    ///
    /// # Errors
    /// Returns an error for stale generation, precision mismatch, a missing or
    /// forming bucket, invalid market data, or publication capacity failure.
    pub fn replace_realtime_completed_bar(
        &mut self,
        provider_generation: ProviderGeneration,
        series: &BarSeriesKey,
        price_scale: u8,
        quantity_scale: u8,
        bar: MarketBar,
    ) -> Result<Vec<ConsumerPublication>, EngineError> {
        self.providers
            .verify_generation(&series.provider_id, provider_generation)?;
        self.providers
            .verify_request(&series.provider_id, ProviderRequest::RealtimeBars)?;
        let snapshot = self.series.replace_realtime_completed_bar(
            series,
            provider_generation,
            price_scale,
            quantity_scale,
            bar,
        )?;
        self.publish_snapshot(series, &snapshot)
    }

    #[must_use]
    pub fn current_demand(&self, consumer_id: ConsumerId) -> Option<&ConsumerDemand> {
        self.demands.current(consumer_id)
    }

    /// Returns every series still referenced by a registered consumer, even if
    /// that consumer has temporarily released its upstream subscription.
    #[must_use]
    pub fn demanded_series(&self) -> Vec<BarSeriesKey> {
        self.demands
            .referenced_series()
            .into_iter()
            .chain(self.data_leases.referenced_series().cloned())
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    #[must_use]
    pub fn has_publication(&self, consumer_id: ConsumerId) -> bool {
        self.publications.contains(consumer_id)
    }

    /// Returns one immutable cached series for compatible in-memory derivation.
    #[must_use]
    pub fn series_snapshot(&self, series: &BarSeriesKey) -> Option<Arc<SeriesSnapshot>> {
        self.series.get(series)
    }
    /// Reads only the requested canonical tail, including the forming bar.
    #[must_use]
    pub fn series_tail(&self, series: &BarSeriesKey, n: usize) -> Option<Vec<MarketBar>> {
        self.series.tail(series, n)
    }
    /// Borrows all canonical segments for indexed study reads without a full-series copy.
    #[must_use]
    pub fn series_segments(&self, series: &BarSeriesKey) -> Option<SeriesSegments<'_>> {
        self.series.segments(series)
    }
    /// Shares covering history and sealed chunks, copying at most the open chunk.
    #[must_use]
    pub fn series_view(&self, series: &BarSeriesKey) -> Option<SeriesView> {
        self.series.view(series)
    }
    #[must_use]
    pub fn series_contains_time(&self, series: &BarSeriesKey, timestamp: i64) -> bool {
        self.series.contains_time(series, timestamp)
    }

    #[must_use]
    pub fn series_bar_count(&self, series: &BarSeriesKey) -> Option<usize> {
        self.series.bar_count(series)
    }

    /// Returns the closest compatible finer fixed-time source for derivation.
    #[must_use]
    pub fn compatible_series_snapshot(
        &self,
        series: &BarSeriesKey,
        provider_generation: ProviderGeneration,
    ) -> Option<Arc<SeriesSnapshot>> {
        self.series.compatible_source(series, provider_generation)
    }

    /// Returns an immutable in-memory range from one canonical series.
    #[must_use]
    pub fn series_range(
        &self,
        series: &BarSeriesKey,
        viewport: Viewport,
    ) -> Option<Arc<SeriesSnapshot>> {
        self.series.range(series, viewport)
    }

    #[must_use]
    pub fn subscription_status(&self, series: &BarSeriesKey) -> Option<SubscriptionStatus> {
        self.subscriptions.status(series)
    }

    #[must_use]
    pub fn has_subscription(&self, series: &BarSeriesKey) -> bool {
        self.subscriptions.contains(series)
    }

    pub fn remove_consumer(&mut self, consumer_id: ConsumerId) -> bool {
        self.publications.remove(consumer_id);
        let Some(removed) = self.demands.remove(consumer_id) else {
            return false;
        };
        if let Some(series) = removed.series.as_ref() {
            self.subscriptions.remove(consumer_id, series);
        }
        self.data_leases
            .release_owner(LeaseOwner::Consumer(consumer_id));
        true
    }

    pub fn detach_client(&mut self, client_id: ClientId) -> Vec<ConsumerId> {
        let removed = self.demands.remove_client(client_id);
        let mut consumer_ids = Vec::with_capacity(removed.len());
        for demand in removed {
            let consumer_id = demand.identity.consumer_id;
            if let Some(series) = demand.series.as_ref() {
                self.subscriptions.remove(consumer_id, series);
            }
            self.publications.remove(consumer_id);
            self.data_leases
                .release_owner(LeaseOwner::Consumer(consumer_id));
            consumer_ids.push(consumer_id);
        }
        consumer_ids
    }

    pub fn invalidate_series(&mut self, series: &BarSeriesKey) -> bool {
        self.publications.invalidate_series(series);
        self.series.invalidate(series)
    }

    /// Evicts only unsubscribed cached series until both policy bounds are met.
    ///
    /// Active subscriptions are never removed to satisfy a resource preference.
    pub fn evict_unsubscribed_series(
        &mut self,
        maximum_cached_series: usize,
        maximum_decoded_bars: usize,
        protected: &[BarSeriesKey],
    ) -> Vec<BarSeriesKey> {
        let mut cached = self
            .series
            .retained()
            .into_iter()
            .filter(|(series, _)| {
                !self.subscriptions.contains(series) && !protected.contains(series)
            })
            .collect::<Vec<_>>();
        let mut removed = Vec::new();
        while self.series.len() > maximum_cached_series
            || self.series.total_bars() > maximum_decoded_bars
        {
            let Some((series, _)) = cached.first().cloned() else {
                break;
            };
            cached.remove(0);
            if self.series.invalidate(&series) {
                self.publications.invalidate_series(&series);
                removed.push(series);
            }
        }
        removed
    }

    #[must_use]
    pub fn metrics(&self) -> MarketEngineMetrics {
        MarketEngineMetrics {
            active_consumers: self.demands.len(),
            registered_providers: self.providers.len(),
            active_subscriptions: self.subscriptions.len(),
            stored_series: self.series.len(),
            stored_bars: self.series.total_bars(),
            approximate_series_bytes: self.series.approximate_bytes(),
        }
    }

    #[must_use]
    pub fn visible_consumer_count(&self) -> usize {
        self.demands.foreground_len()
    }
}

use std::sync::Arc;

#[cfg(test)]
mod tests {
    use super::*;
    use aeris_market_data::BarPeriod;

    fn nonzero(value: u64) -> NonZeroU64 {
        NonZeroU64::new(value).expect("test identity is non-zero")
    }

    fn id(value: u64) -> ConsumerId {
        ConsumerId(nonzero(value))
    }

    fn generation(value: u64) -> GenerationId {
        GenerationId(nonzero(value))
    }

    fn provider_generation(value: u64) -> ProviderGeneration {
        ProviderGeneration(nonzero(value))
    }

    fn series(instrument: &str) -> BarSeriesKey {
        provider_series("rithmic", instrument, "public")
    }

    fn provider_series(provider: &str, instrument: &str, entitlement: &str) -> BarSeriesKey {
        BarSeriesKey {
            provider_id: provider.to_string(),
            instrument_id: instrument.to_string(),
            entitlement_id: entitlement.to_string(),
            period: BarPeriod::time(60).expect("test period validates"),
            definition_version: 1,
        }
    }

    fn bars(count: usize) -> Vec<MarketBar> {
        (0..count)
            .map(|index| MarketBar {
                source_sequence: u64::try_from(index + 1).expect("test sequence fits"),
                exchange_timestamp_seconds: 1_700_000_000
                    + i64::try_from(index).expect("test time fits") * 60,
                exchange_timestamp_unix_nanos: (1_700_000_000
                    + i64::try_from(index).expect("test time fits") * 60)
                    * 1_000_000_000,
                open: 100,
                high: 110,
                low: 90,
                close: 105,
                volume: 7,
            })
            .collect()
    }

    fn engine(
        maximum_consumers: usize,
        maximum_series: usize,
        maximum_bars: usize,
    ) -> MarketEngine {
        let mut engine = MarketEngine::new(MarketEngineConfig {
            consumers: NonZeroUsize::new(maximum_consumers).expect("consumer bound"),
            series: NonZeroUsize::new(maximum_series).expect("series bound"),
            bars: NonZeroUsize::new(maximum_bars).expect("bar bound"),
        });
        engine
            .register_provider(
                "rithmic".to_string(),
                ProviderConfig {
                    account_id: "rithmic:public".to_string(),
                    capabilities: ProviderCapabilities {
                        historical_bars: true,
                        realtime_bars: true,
                        streams: StreamRequirements::BARS
                            .with(MarketStream::Trades)
                            .with(MarketStream::Depth),
                    },
                    reconnect_delay: std::time::Duration::from_millis(250),
                },
            )
            .expect("provider registers");
        engine
            .begin_provider_session("rithmic", provider_generation(1))
            .expect("provider session begins");
        engine
    }

    fn register(engine: &mut MarketEngine, consumer: u64, client: u64) {
        register_workspace(engine, consumer, client, 1);
    }

    fn register_workspace(engine: &mut MarketEngine, consumer: u64, client: u64, workspace: u64) {
        engine
            .register_consumer(
                ConsumerIdentity {
                    client_id: ClientId(nonzero(client)),
                    workspace_id: WorkspaceId(nonzero(workspace)),
                    consumer_id: id(consumer),
                },
                true,
            )
            .expect("consumer registers");
    }

    #[test]
    fn stale_history_never_overwrites_a_new_consumer_generation() {
        let mut engine = engine(2, 2, 10);
        register(&mut engine, 1, 1);
        let btc = series("rithmic:spot:BTC-USD");
        let eth = series("rithmic:spot:ETH-USD");
        assert_eq!(
            engine
                .set_series_demand(id(1), generation(1), &btc)
                .expect("first demand installs"),
            None
        );
        assert_eq!(
            engine
                .set_series_demand(id(1), generation(2), &eth)
                .expect("replacement demand installs"),
            None
        );
        assert_eq!(
            engine
                .install_history(provider_generation(1), &btc, 2, 8, bars(2))
                .expect("late BTC remains cacheable"),
            [] as [publication::ConsumerPublication; 0]
        );
        assert!(!engine.has_publication(id(1)));
        let publication = engine
            .install_history(provider_generation(1), &eth, 2, 8, bars(2))
            .expect("current ETH publishes")
            .pop()
            .expect("one current consumer");
        assert_eq!(publication.generation, generation(2));
    }

    #[test]
    fn twenty_consumers_share_one_immutable_series_snapshot() {
        let mut engine = engine(20, 1, 10);
        let btc = series("rithmic:spot:BTC-USD");
        for consumer in 1..=20 {
            register_workspace(&mut engine, consumer, consumer, ((consumer - 1) / 4) + 1);
            assert!(
                engine
                    .set_series_demand(id(consumer), generation(1), &btc)
                    .expect("demand installs")
                    .is_none()
            );
        }
        let publications = engine
            .install_history(provider_generation(1), &btc, 2, 8, bars(3))
            .expect("history installs once");
        assert_eq!(publications.len(), 20);
        for publication in &publications[1..] {
            assert!(Arc::ptr_eq(
                &publications[0].snapshot,
                &publication.snapshot
            ));
        }
        assert_eq!(engine.metrics().stored_series, 1);
        assert_eq!(engine.metrics().stored_bars, 3);
        assert_eq!(
            (1..=20)
                .filter_map(|consumer| engine.current_demand(id(consumer)))
                .map(|demand| demand.identity.workspace_id)
                .collect::<std::collections::BTreeSet<_>>()
                .len(),
            5
        );
    }

    #[test]
    fn trade_count_bars_may_order_within_one_exchange_second() {
        let mut engine = engine(1, 1, 4);
        let mut tick_series = series("rithmic:spot:BTC-USD");
        tick_series.period = BarPeriod::tick(100).expect("tick period validates");
        let mut tick_bars = bars(2);
        tick_bars[1].exchange_timestamp_seconds = tick_bars[0].exchange_timestamp_seconds;
        tick_bars[1].exchange_timestamp_unix_nanos = tick_bars[0].exchange_timestamp_unix_nanos + 1;
        engine
            .install_history(provider_generation(1), &tick_series, 2, 0, tick_bars)
            .expect("exact timestamps order same-second bars");
    }

    #[test]
    fn memory_and_consumer_bounds_fail_without_mutating_current_state() {
        let mut engine = engine(1, 1, 2);
        register(&mut engine, 1, 1);
        assert!(matches!(
            engine.register_consumer(
                ConsumerIdentity {
                    client_id: ClientId(nonzero(1)),
                    workspace_id: WorkspaceId(nonzero(1)),
                    consumer_id: id(2),
                },
                true,
            ),
            Err(EngineError::ConsumerLimitExceeded { .. })
        ));
        let btc = series("rithmic:spot:BTC-USD");
        engine
            .install_history(provider_generation(1), &btc, 2, 8, bars(2))
            .expect("bounded series installs");
        assert!(matches!(
            engine.install_history(
                provider_generation(1),
                &series("rithmic:spot:ETH-USD"),
                2,
                8,
                bars(1)
            ),
            Err(EngineError::SeriesLimitExceeded { .. })
        ));
        assert_eq!(engine.metrics().stored_series, 1);
        assert_eq!(engine.metrics().stored_bars, 2);
        assert!(engine.invalidate_series(&btc));
        assert_eq!(engine.metrics().stored_bars, 0);
    }

    #[test]
    fn unbounded_bar_ceiling_is_logical_and_accounts_only_real_bars() {
        let mut engine = engine(1, 1, usize::MAX);
        let btc = series("rithmic:spot:BTC-USD");
        engine
            .install_history(provider_generation(1), &btc, 2, 8, bars(3))
            .expect("small history installs under logical unbounded ceiling");

        let metrics = engine.metrics();
        assert_eq!(metrics.stored_series, 1);
        assert_eq!(metrics.stored_bars, 3);
        assert_eq!(
            metrics.approximate_series_bytes,
            3 * std::mem::size_of::<MarketBar>()
        );
    }

    /// A covering repair invalidates the series it is about to replace. The
    /// consumer's publication generation is its ordering contract with the
    /// client, so it has to survive that: rewinding it made the repaired snapshot
    /// read as stale, and the chart stopped on the snapshot that fixed it.
    #[test]
    fn a_series_invalidation_does_not_rewind_the_publication_generation() {
        let mut engine = engine(1, 3, 8);
        register(&mut engine, 1, 1);
        let btc = series("rithmic:spot:BTC-USD");
        engine
            .install_history(provider_generation(1), &btc, 2, 8, bars(2))
            .expect("history installs");
        let first = engine
            .set_series_demand(id(1), generation(1), &btc)
            .expect("demand resolves")
            .expect("the cached series publishes");

        assert!(engine.invalidate_series(&btc));
        let repaired = engine
            .install_history(provider_generation(1), &btc, 2, 8, bars(3))
            .expect("repaired history installs");

        let repaired = repaired
            .into_iter()
            .find(|publication| publication.consumer_id == id(1))
            .expect("the subscribed consumer is published to");
        assert!(
            repaired.publication_generation > first.publication_generation,
            "the repair must advance the client past {}, not restart at {}",
            first.publication_generation,
            repaired.publication_generation
        );
    }

    #[test]
    fn resource_eviction_preserves_active_and_explicitly_retained_series() {
        let mut engine = engine(1, 3, 6);
        let active = series("rithmic:spot:BTC-USD");
        let retained = series("rithmic:spot:ETH-USD");
        let cold = series("rithmic:spot:SOL-USD");
        for current in [&active, &retained, &cold] {
            engine
                .install_history(provider_generation(1), current, 2, 8, bars(2))
                .expect("series history installs");
        }
        register(&mut engine, 1, 1);
        assert!(
            engine
                .set_series_demand(id(1), generation(1), &active)
                .expect("active demand resolves")
                .is_some()
        );

        let removed = engine.evict_unsubscribed_series(0, 0, std::slice::from_ref(&retained));

        assert_eq!(removed, vec![cold.clone()]);
        assert_eq!(engine.metrics().stored_series, 2);
        assert_eq!(engine.metrics().stored_bars, 4);
        assert!(engine.invalidate_series(&retained));
        assert!(engine.invalidate_series(&active));
    }

    #[test]
    fn demand_references_protect_background_history_but_not_replaced_symbols() {
        let mut engine = engine(1, 2, 4);
        let first = series("rithmic:spot:BTC-USD");
        let second = series("rithmic:spot:ETH-USD");
        engine
            .install_history(provider_generation(1), &first, 2, 8, bars(2))
            .expect("history installs");
        register(&mut engine, 1, 1);
        engine
            .set_series_demand(id(1), generation(1), &first)
            .expect("first demand installs");
        engine
            .set_resource_class(id(1), ConsumerResourceClass::Background)
            .expect("consumer backgrounds");
        assert!(!engine.has_subscription(&first));

        let protected = engine.demanded_series();
        assert_eq!(protected, vec![first.clone()]);
        assert_eq!(
            engine.evict_unsubscribed_series(0, 0, &protected),
            [] as [aeris_market_data::BarSeriesKey; 0]
        );
        assert!(engine.series_snapshot(&first).is_some());

        engine
            .set_series_demand(id(1), generation(2), &second)
            .expect("replacement demand installs");
        let protected = engine.demanded_series();
        assert_eq!(protected, vec![second]);
        assert_eq!(
            engine.evict_unsubscribed_series(0, 0, &protected),
            vec![first.clone()]
        );
        assert!(engine.series_snapshot(&first).is_none());
    }

    #[test]
    fn provider_and_viewport_generations_are_exactly_fenced() {
        let mut engine = engine(1, 1, 2);
        register(&mut engine, 1, 1);
        let btc = series("rithmic:spot:BTC-USD");
        engine
            .set_series_demand(id(1), generation(2), &btc)
            .expect("demand installs");
        assert!(matches!(
            engine.set_viewport(
                id(1),
                generation(1),
                Viewport::try_new(1, 2).expect("viewport validates")
            ),
            Err(EngineError::StaleConsumerGeneration { .. })
        ));
        assert!(matches!(
            engine.install_history(provider_generation(2), &btc, 2, 8, bars(1)),
            Err(EngineError::StaleProviderGeneration { .. })
        ));
        assert!(matches!(
            engine.begin_provider_session("rithmic", provider_generation(1)),
            Err(EngineError::StaleProviderGeneration { .. })
        ));
    }

    #[test]
    fn disconnect_removes_only_the_owning_clients_consumers() {
        let mut engine = engine(3, 1, 2);
        register(&mut engine, 1, 1);
        register(&mut engine, 2, 1);
        register(&mut engine, 3, 2);
        assert_eq!(engine.detach_client(ClientId(nonzero(1))).len(), 2);
        assert!(engine.current_demand(id(1)).is_none());
        assert!(engine.current_demand(id(2)).is_none());
        assert!(engine.current_demand(id(3)).is_some());
        assert_eq!(engine.metrics().active_consumers, 1);
    }

    #[test]
    fn visibility_changes_only_the_selected_workspace_consumer() {
        let mut engine = engine(2, 1, 2);
        register(&mut engine, 1, 1);
        engine
            .register_consumer(
                ConsumerIdentity {
                    client_id: ClientId(nonzero(1)),
                    workspace_id: WorkspaceId(nonzero(2)),
                    consumer_id: id(2),
                },
                true,
            )
            .expect("second workspace consumer registers");
        engine
            .set_visibility(id(1), false)
            .expect("first consumer becomes hidden");
        assert_eq!(
            engine
                .current_demand(id(1))
                .map(|demand| demand.resource_class),
            Some(ConsumerResourceClass::Background)
        );
        assert_eq!(
            engine
                .current_demand(id(2))
                .map(|demand| demand.resource_class),
            Some(ConsumerResourceClass::Foreground)
        );
        assert_eq!(
            engine
                .current_demand(id(2))
                .map(|demand| demand.identity.workspace_id),
            Some(WorkspaceId(nonzero(2)))
        );
    }

    #[test]
    fn decimal_precision_is_part_of_one_provider_generation() {
        let mut engine = engine(1, 1, 2);
        let btc = series("rithmic:spot:BTC-USD");
        engine
            .install_history(provider_generation(1), &btc, 2, 8, bars(1))
            .expect("first precision installs");
        assert!(matches!(
            engine.install_history(provider_generation(1), &btc, 3, 8, bars(1)),
            Err(EngineError::ConflictingSeriesGeneration(_))
        ));
        register(&mut engine, 1, 1);
        let snapshot = engine
            .set_series_demand(id(1), generation(1), &btc)
            .expect("cached demand resolves")
            .expect("snapshot is cached");
        assert_eq!(snapshot.snapshot.price_scale, 2);
        assert_eq!(snapshot.snapshot.quantity_scale, 8);
    }

    #[test]
    fn realtime_may_revise_only_the_forming_tail() {
        let mut engine = engine(1, 1, 8);
        let btc = series("rithmic:spot:BTC-USD");
        engine
            .install_history(provider_generation(1), &btc, 2, 8, bars(2))
            .expect("history installs");
        engine
            .install_realtime(
                provider_generation(1),
                &btc,
                SeriesScales::new(2, 8),
                bars(3),
                true,
            )
            .expect("forming bar appends");
        let mut revised = bars(3);
        revised[2].close = 106;
        let publication = engine
            .install_realtime(
                provider_generation(1),
                &btc,
                SeriesScales::new(2, 8),
                revised,
                true,
            )
            .expect("forming bar revises");
        assert_eq!(publication, [] as [publication::ConsumerPublication; 0]);
        let mut corrupted = bars(4);
        corrupted[0].close = 106;
        assert!(matches!(
            engine.install_realtime(
                provider_generation(1),
                &btc,
                SeriesScales::new(2, 8),
                corrupted,
                true
            ),
            Err(EngineError::ConflictingSeriesGeneration(_))
        ));
    }

    #[test]
    fn covering_realtime_install_keeps_the_forming_bar_as_an_incremental_tail() {
        let mut engine = engine(1, 1, 8);
        let btc = series("rithmic:spot:BTC-USD");
        engine
            .install_history(provider_generation(1), &btc, 2, 8, bars(2))
            .expect("history installs");
        engine
            .install_realtime(
                provider_generation(1),
                &btc,
                SeriesScales::new(2, 8),
                bars(3),
                true,
            )
            .expect("covering realtime state installs");
        let mut revised = bars(3).pop().expect("forming bar exists");
        revised.close = 106;
        engine
            .install_realtime_tail(
                provider_generation(1),
                &btc,
                SeriesScales::new(2, 8),
                revised,
                true,
            )
            .expect("forming tail remains incrementally revisable");
        let snapshot = engine
            .series_snapshot(&btc)
            .expect("revised series remains materializable");
        assert_eq!(snapshot.bars.len(), 3);
        assert_eq!(snapshot.bars[2].close, 106);
    }

    #[test]
    fn authoritative_live_correction_replaces_only_an_exact_completed_bucket() {
        let mut engine = engine(1, 1, 8);
        let btc = series("rithmic:spot:BTC-USD");
        register(&mut engine, 1, 1);
        engine
            .set_series_demand(id(1), generation(1), &btc)
            .expect("demand installs");
        engine
            .install_history(provider_generation(1), &btc, 2, 8, bars(2))
            .expect("history installs");
        engine
            .install_realtime_tail(
                provider_generation(1),
                &btc,
                SeriesScales::new(2, 8),
                bars(3).pop().expect("third bar"),
                true,
            )
            .expect("first live tail");
        engine
            .install_realtime_tail(
                provider_generation(1),
                &btc,
                SeriesScales::new(2, 8),
                bars(4).pop().expect("fourth bar"),
                true,
            )
            .expect("rollover");
        let before = engine.series_snapshot(&btc).expect("live snapshot");
        let mut corrected = before.bars[2];
        corrected.high = corrected.high.saturating_add(5);
        corrected.close = corrected.close.saturating_add(4);
        let publications = engine
            .replace_realtime_completed_bar(provider_generation(1), &btc, 2, 8, corrected)
            .expect("completed correction installs");
        assert_eq!(publications.len(), 1);
        let after = engine.series_snapshot(&btc).expect("corrected snapshot");
        assert!(after.forming);
        assert_eq!(after.bars[2], corrected);
        assert_eq!(after.bars[3], before.bars[3]);
        assert!(after.publication_generation > before.publication_generation);
        assert!(matches!(
            engine.replace_realtime_completed_bar(
                provider_generation(1),
                &btc,
                2,
                8,
                after.bars[3],
            ),
            Err(EngineError::ConflictingSeriesGeneration(_))
        ));
    }

    #[test]
    fn covering_history_repair_preserves_the_current_forming_tail() {
        let mut engine = engine(1, 1, 8);
        let btc = series("rithmic:spot:BTC-USD");
        engine
            .install_history(provider_generation(1), &btc, 2, 8, bars(2))
            .expect("history installs");
        engine
            .install_realtime(
                provider_generation(1),
                &btc,
                SeriesScales::new(2, 8),
                bars(3),
                true,
            )
            .expect("forming bar appends");
        let mut repaired = bars(3);
        repaired[2].close = 107;
        engine
            .replace_covering_history(
                provider_generation(1),
                &btc,
                SeriesScales::new(2, 8),
                repaired,
                true,
            )
            .expect("covering repair installs");

        let snapshot = engine
            .series_snapshot(&btc)
            .expect("series remains materialized");
        assert!(snapshot.forming);
        assert_eq!(snapshot.bars[2].close, 105);
        assert_eq!(snapshot.publication_generation, 3);
    }

    #[test]
    fn backwards_repair_rebases_the_retained_forming_tail_sequence() {
        let mut engine = engine(1, 1, usize::MAX);
        let btc = series("rithmic:spot:BTC-USD");
        engine
            .install_history(provider_generation(1), &btc, 2, 8, bars(2))
            .expect("history installs");
        engine
            .install_realtime(
                provider_generation(1),
                &btc,
                SeriesScales::new(2, 8),
                bars(3),
                true,
            )
            .expect("forming tail appends");

        let mut repaired = bars(3);
        for bar in &mut repaired {
            bar.exchange_timestamp_seconds -= 60;
            bar.exchange_timestamp_unix_nanos -= 60_000_000_000;
        }
        engine
            .replace_covering_history(
                provider_generation(1),
                &btc,
                SeriesScales::new(2, 8),
                repaired,
                true,
            )
            .expect("older covering repair installs");

        let snapshot = engine.series_snapshot(&btc).expect("series materializes");
        assert!(snapshot.forming);
        assert_eq!(snapshot.bars.len(), 4);
        assert_eq!(
            snapshot
                .bars
                .iter()
                .map(|bar| bar.source_sequence)
                .collect::<Vec<_>>(),
            vec![1, 2, 3, 4]
        );
        assert!(snapshot.bars.windows(2).all(|pair| {
            pair[0].source_sequence.checked_add(1) == Some(pair[1].source_sequence)
                && pair[0].exchange_timestamp_unix_nanos < pair[1].exchange_timestamp_unix_nanos
        }));
    }

    #[test]
    fn historical_window_replacement_drops_live_tail_and_keeps_generation_monotonic() {
        let mut engine = engine(1, 1, 8);
        let btc = series("rithmic:spot:BTC-USD");
        engine
            .install_history(provider_generation(1), &btc, 2, 8, bars(2))
            .expect("history installs");
        engine
            .install_realtime(
                provider_generation(1),
                &btc,
                SeriesScales::new(2, 8),
                bars(3),
                true,
            )
            .expect("forming tail appends");
        let before = engine.series_snapshot(&btc).expect("live snapshot");
        assert!(before.forming);

        let mut historical = bars(2);
        for bar in &mut historical {
            bar.exchange_timestamp_seconds -= 3_600;
            bar.exchange_timestamp_unix_nanos -= 3_600_000_000_000;
        }
        engine
            .replace_history_window(
                provider_generation(1),
                &btc,
                SeriesScales::new(2, 8),
                historical,
                true,
            )
            .expect("detached historical window replaces canonical state");

        let after = engine.series_snapshot(&btc).expect("historical window");
        assert!(!after.forming);
        assert_eq!(after.bars.len(), 2);
        assert!(after.publication_generation > before.publication_generation);
        assert!(
            after
                .bars
                .last()
                .expect("window tail")
                .exchange_timestamp_unix_nanos
                < before
                    .bars
                    .first()
                    .expect("live head")
                    .exchange_timestamp_unix_nanos
        );
    }

    #[test]
    fn historical_window_replacement_is_provider_generation_fenced() {
        let mut engine = engine(1, 1, 8);
        let btc = series("rithmic:spot:BTC-USD");
        engine
            .install_history(provider_generation(1), &btc, 2, 8, bars(2))
            .expect("history installs");
        let before = engine.series_snapshot(&btc).expect("current snapshot");
        engine
            .end_provider_session("rithmic", provider_generation(1))
            .expect("first session ends");
        engine
            .begin_provider_session("rithmic", provider_generation(2))
            .expect("new session begins");

        assert!(matches!(
            engine.replace_history_window(
                provider_generation(1),
                &btc,
                SeriesScales::new(2, 8),
                bars(1),
                true,
            ),
            Err(EngineError::StaleProviderGeneration { .. })
        ));
        let after = engine
            .series_snapshot(&btc)
            .expect("stale write is rejected");
        assert_eq!(after.bars, before.bars);
        assert_eq!(after.publication_generation, before.publication_generation);
    }

    #[test]
    fn global_bar_ceiling_rejects_window_growth_without_mutation() {
        let mut engine = engine(1, 2, 5);
        let btc = series("rithmic:spot:BTC-USD");
        let eth = series("rithmic:spot:ETH-USD");
        engine
            .install_history(provider_generation(1), &btc, 2, 8, bars(3))
            .expect("first series installs");
        engine
            .install_history(provider_generation(1), &eth, 2, 8, bars(2))
            .expect("second series fills global budget");
        let before = engine.series_snapshot(&eth).expect("second snapshot");

        assert!(matches!(
            engine.replace_history_window(
                provider_generation(1),
                &eth,
                SeriesScales::new(2, 8),
                bars(3),
                true,
            ),
            Err(EngineError::BarLimitExceeded { requested: 6, .. })
        ));
        assert_eq!(engine.metrics().stored_bars, 5);
        assert_eq!(
            engine.series_snapshot(&eth).expect("state survives").bars,
            before.bars
        );
    }

    #[test]
    fn covering_history_repair_keeps_closed_tail_before_forming_tail() {
        let mut engine = engine(1, 1, 8);
        let btc = series("rithmic:spot:BTC-USD");
        engine
            .install_history(provider_generation(1), &btc, 2, 8, bars(3))
            .expect("history installs");
        engine
            .install_realtime(
                provider_generation(1),
                &btc,
                SeriesScales::new(2, 8),
                bars(4),
                true,
            )
            .expect("forming bar appends");

        let mut repaired = bars(3);
        repaired[0].close = 101;
        engine
            .replace_covering_history(
                provider_generation(1),
                &btc,
                SeriesScales::new(2, 8),
                repaired,
                true,
            )
            .expect("repair ending before forming tail installs");

        let snapshot = engine
            .series_snapshot(&btc)
            .expect("repaired series materializes");
        assert!(snapshot.forming);
        assert_eq!(snapshot.bars.len(), 4);
        assert_eq!(snapshot.bars[0].close, 101);
        assert_eq!(snapshot.bars[2].source_sequence, 3);
        assert_eq!(snapshot.bars[3].source_sequence, 4);
    }

    fn subscribed_tail_engine(btc: &BarSeriesKey) -> MarketEngine {
        let mut engine = engine(2, 1, 8);
        register(&mut engine, 1, 1);
        register(&mut engine, 2, 1);
        for consumer in 1..=2 {
            engine
                .set_series_demand(id(consumer), generation(1), btc)
                .expect("demand installs");
        }
        engine
    }

    fn assert_rolled_tail_repairs(
        engine: &mut MarketEngine,
        btc: &BarSeriesKey,
        mut repaired: Vec<MarketBar>,
    ) {
        repaired[2].close = 107;
        engine
            .replace_covering_history(
                provider_generation(1),
                btc,
                SeriesScales::new(2, 8),
                repaired,
                true,
            )
            .expect("closed tail repairs after a live bucket roll");
        assert_eq!(engine.metrics().stored_bars, 4);
        assert_eq!(
            engine
                .series_snapshot(btc)
                .expect("repaired series materializes")
                .bars[2]
                .close,
            107
        );
    }
    fn append_shared_tail(
        engine: &mut MarketEngine,
        btc: &BarSeriesKey,
        completed: &Arc<[MarketBar]>,
    ) -> MarketBar {
        let tail = bars(3).pop().expect("tail exists");
        let first = engine
            .install_realtime_tail(
                provider_generation(1),
                btc,
                SeriesScales::new(2, 8),
                tail,
                true,
            )
            .expect("tail appends");
        assert_eq!(first.len(), 2);
        assert_eq!(engine.metrics().stored_bars, 3);
        assert!(Arc::ptr_eq(
            completed,
            &engine
                .series
                .completed_bars(btc)
                .expect("completed history remains shared")
        ));
        tail
    }

    #[test]
    fn realtime_tail_revisions_share_completed_history_until_bucket_roll() {
        let btc = series("rithmic:spot:BTC-USD");
        let mut engine = subscribed_tail_engine(&btc);
        engine
            .install_history(provider_generation(1), &btc, 2, 8, bars(2))
            .expect("history installs");
        let completed = engine
            .series
            .completed_bars(&btc)
            .expect("completed history is retained");

        let mut tail = append_shared_tail(&mut engine, &btc, &completed);

        tail.close = 106;
        let revised = engine
            .install_realtime_tail(
                provider_generation(1),
                &btc,
                SeriesScales::new(2, 8),
                tail,
                true,
            )
            .expect("forming tail revises");
        assert_eq!(revised.len(), 2);
        assert!(revised.iter().all(|update| update.bar.close == 106));
        assert!(Arc::ptr_eq(
            &completed,
            &engine
                .series
                .completed_bars(&btc)
                .expect("tail revision does not rebuild history")
        ));

        let next = bars(4).pop().expect("next tail exists");
        engine
            .install_realtime_tail(
                provider_generation(1),
                &btc,
                SeriesScales::new(2, 8),
                next,
                true,
            )
            .expect("next bucket appends");
        assert_eq!(engine.metrics().stored_bars, 4);
        assert!(!Arc::ptr_eq(
            &completed,
            &engine
                .series
                .completed_bars(&btc)
                .expect("completed tail rolls into history once")
        ));
        let snapshot = engine
            .series_snapshot(&btc)
            .expect("covering state materializes");
        assert_eq!(snapshot.bars.len(), 4);
        assert_eq!(snapshot.bars[2].close, 106);

        assert_rolled_tail_repairs(&mut engine, &btc, snapshot.bars.to_vec());
    }

    #[test]
    fn completed_history_preserves_forming_tail_until_it_can_finalize_it() {
        let mut engine = engine(1, 1, 8);
        let btc = series("rithmic:spot:BTC-USD");
        engine
            .install_history(provider_generation(1), &btc, 2, 8, bars(2))
            .expect("history installs");
        engine
            .install_realtime(
                provider_generation(1),
                &btc,
                SeriesScales::new(2, 8),
                bars(3),
                true,
            )
            .expect("forming tail appends");
        let completed = engine
            .install_history(provider_generation(1), &btc, 2, 8, bars(2))
            .expect("completed history preserves the live forming tail");
        assert_eq!(completed, [] as [publication::ConsumerPublication; 0]);
        let snapshot = engine
            .series_snapshot(&btc)
            .expect("history remains cached");
        assert!(snapshot.forming);
        assert_eq!(snapshot.bars.len(), 3);

        engine
            .install_realtime(
                provider_generation(1),
                &btc,
                SeriesScales::new(2, 8),
                bars(3),
                true,
            )
            .expect("forming tail resumes");
        let mut finalized = bars(3);
        finalized[2].close = 106;
        engine
            .install_history(provider_generation(1), &btc, 2, 8, finalized)
            .expect("covering history may finalize the forming tail");
        let mut corrupted = bars(4);
        corrupted[0].close = 106;
        assert!(matches!(
            engine.install_history(provider_generation(1), &btc, 2, 8, corrupted),
            Err(EngineError::ConflictingSeriesGeneration(_))
        ));
        assert_eq!(
            engine
                .series_snapshot(&btc)
                .expect("rejected repair preserves current history")
                .bars[0]
                .close,
            105
        );
    }

    #[test]
    fn shared_subscriptions_ref_count_streams_and_release_only_the_last_consumer() {
        let mut engine = engine(3, 2, 8);
        let btc = series("rithmic:spot:BTC-USD");
        let eth = series("rithmic:spot:ETH-USD");
        for consumer in 1..=3 {
            register(&mut engine, consumer, if consumer < 3 { 1 } else { 2 });
        }
        engine
            .set_series_demand_with_streams(id(1), generation(1), &btc, StreamRequirements::BARS)
            .expect("first demand installs");
        engine
            .set_series_demand_with_streams(
                id(2),
                generation(1),
                &btc,
                StreamRequirements::BARS.with(MarketStream::Trades),
            )
            .expect("duplicate demand coalesces");
        assert_eq!(
            engine.subscription_status(&btc),
            Some(SubscriptionStatus {
                consumer_count: 2,
                streams: StreamRequirements::BARS.with(MarketStream::Trades),
            })
        );

        engine
            .set_series_demand_with_streams(id(1), generation(2), &eth, StreamRequirements::BARS)
            .expect("one chart switches atomically");
        assert_eq!(
            engine
                .subscription_status(&btc)
                .map(|status| status.consumer_count),
            Some(1)
        );
        assert_eq!(
            engine
                .subscription_status(&eth)
                .map(|status| status.consumer_count),
            Some(1)
        );

        assert!(engine.remove_consumer(id(2)));
        assert!(!engine.has_subscription(&btc));
        assert!(engine.has_subscription(&eth));
        assert_eq!(engine.detach_client(ClientId(nonzero(1))), vec![id(1)]);
        assert!(!engine.has_subscription(&eth));
        assert!(engine.current_demand(id(3)).is_some());
    }

    #[test]
    fn data_leases_share_authoritative_subscriptions_without_becoming_consumers() {
        let mut engine = engine(2, 2, 8);
        let btc = series("rithmic:spot:BTC-USD");
        register(&mut engine, 1, 1);
        engine
            .set_series_demand_with_streams(id(1), generation(1), &btc, StreamRequirements::BARS)
            .expect("chart demand installs");

        let study_streams = StreamRequirements::BARS.with(MarketStream::Trades);
        let (study_lease, cached) = engine
            .acquire_data_lease(&btc, study_streams)
            .expect("study lease installs");
        assert!(cached.is_none());
        assert_eq!(
            engine.subscription_status(&btc),
            Some(SubscriptionStatus {
                consumer_count: 1,
                streams: study_streams,
            })
        );
        assert_eq!(engine.metrics().active_consumers, 1);
        assert_eq!(engine.data_lease(study_lease), Some((&btc, study_streams)));

        assert!(engine.release_data_lease(study_lease));
        assert_eq!(
            engine.subscription_status(&btc),
            Some(SubscriptionStatus {
                consumer_count: 1,
                streams: StreamRequirements::BARS,
            })
        );
        assert!(!engine.release_data_lease(study_lease));
    }

    #[test]
    fn instrument_leases_share_across_owners_and_release_only_after_last_interest() {
        let mut engine = engine(1, 3, 8);
        register_quotes_provider(&mut engine);
        let key = InstrumentStreamKey {
            provider: "quotes".into(),
            instrument: InstrumentId::try_new("BTC").expect("valid instrument id"),
            entitlement: Some("public".into()),
        };
        let quotes = StreamRequirements::NONE.with(MarketStream::Quotes);
        let keys = std::collections::BTreeSet::from([key.clone()]);
        engine
            .set_instrument_leases(LeaseOwner::Trading, keys.clone(), quotes)
            .expect("set instrument leases");
        engine
            .set_instrument_leases(LeaseOwner::PriceAlerts, keys, quotes)
            .expect("set instrument leases");
        let standalone = engine
            .acquire_instrument_lease(&key, quotes)
            .expect("acquire instrument lease");
        assert_eq!(
            engine.instrument_subscriptions().collect::<Vec<_>>(),
            vec![(key.clone(), quotes)]
        );
        assert_eq!(engine.data_lease_count(), 3);
        engine
            .set_instrument_leases(
                LeaseOwner::Trading,
                std::collections::BTreeSet::default(),
                quotes,
            )
            .expect("set instrument leases");
        assert_eq!(engine.instrument_subscriptions().count(), 1);
        assert!(engine.release_data_lease(standalone));
        assert_eq!(engine.instrument_subscriptions().count(), 1);
        engine
            .set_instrument_leases(
                LeaseOwner::PriceAlerts,
                std::collections::BTreeSet::default(),
                quotes,
            )
            .expect("set instrument leases");
        assert_eq!(engine.instrument_subscriptions().count(), 0);
        assert_eq!(engine.data_lease_count(), 0);
    }

    #[test]
    fn instrument_lease_overflow_preserves_previous_owner_set() {
        let mut engine = engine(1, 2, 8);
        register_quotes_provider(&mut engine);
        let key = |instrument| InstrumentStreamKey {
            provider: "quotes".into(),
            instrument: InstrumentId::try_new(instrument).expect("valid instrument id"),
            entitlement: None,
        };
        let quotes = StreamRequirements::NONE.with(MarketStream::Quotes);
        let original = key("BTC");
        engine
            .set_instrument_leases(LeaseOwner::Trading, [original.clone()].into(), quotes)
            .expect("set instrument leases");
        let study = series("rithmic:spot:ETH-USD");
        let (study_lease, _) = engine
            .acquire_data_lease(&study, StreamRequirements::BARS)
            .expect("acquire data lease");
        assert!(matches!(
            engine.set_instrument_leases(
                LeaseOwner::Trading,
                [original.clone(), key("ETH")].into(),
                quotes
            ),
            Err(EngineError::DataLeaseLimitExceeded { .. })
        ));
        assert_eq!(
            engine.instrument_subscriptions().collect::<Vec<_>>(),
            vec![(original, quotes)]
        );
        assert!(engine.release_data_lease(study_lease));
        engine
            .set_instrument_leases(LeaseOwner::Trading, [key("ETH")].into(), quotes)
            .expect("set instrument leases");
        assert_eq!(engine.data_lease_count(), 1);
    }

    fn register_quotes_provider(engine: &mut MarketEngine) {
        engine
            .register_provider(
                "quotes".into(),
                ProviderConfig {
                    account_id: "quotes:public".into(),
                    capabilities: ProviderCapabilities {
                        historical_bars: false,
                        realtime_bars: false,
                        streams: StreamRequirements::NONE.with(MarketStream::Quotes),
                    },
                    reconnect_delay: std::time::Duration::from_millis(250),
                },
            )
            .expect("register provider");
    }

    #[test]
    fn data_lease_returns_and_protects_canonical_cache_without_publication_state() {
        let mut engine = engine(1, 2, 8);
        let btc = series("rithmic:spot:BTC-USD");
        engine
            .install_history(provider_generation(1), &btc, 2, 8, bars(2))
            .expect("history installs");

        let (study_lease, cached) = engine
            .acquire_data_lease(&btc, StreamRequirements::BARS)
            .expect("lease installs");
        let cached = cached.expect("canonical snapshot is returned");
        assert_eq!(cached.bars.len(), 2);
        assert_eq!(engine.metrics().active_consumers, 0);
        assert_eq!(engine.demanded_series(), vec![btc.clone()]);
        assert_eq!(
            engine.evict_unsubscribed_series(0, 0, &engine.demanded_series()),
            [] as [aeris_market_data::BarSeriesKey; 0]
        );

        assert!(engine.release_data_lease(study_lease));
        assert_eq!(
            engine.evict_unsubscribed_series(0, 0, &engine.demanded_series()),
            vec![btc]
        );
    }

    #[test]
    fn data_lease_capacity_is_bounded_by_canonical_series_capacity() {
        let mut engine = engine(1, 1, 8);
        let btc = series("rithmic:spot:BTC-USD");
        let eth = series("rithmic:spot:ETH-USD");
        let (study_lease, _) = engine
            .acquire_data_lease(&btc, StreamRequirements::BARS)
            .expect("first lease installs");
        assert!(matches!(
            engine.acquire_data_lease(&eth, StreamRequirements::BARS),
            Err(EngineError::DataLeaseLimitExceeded { .. })
        ));
        assert_eq!(engine.data_lease_count(), 1);
        assert_eq!(
            engine.data_lease(study_lease).map(|(series, _)| series),
            Some(&btc)
        );
        assert!(engine.has_subscription(&btc));
        assert!(!engine.has_subscription(&eth));
    }

    #[test]
    fn stream_requirements_change_in_place_without_changing_series_generation() {
        let mut engine = engine(1, 1, 8);
        let btc = series("rithmic:spot:BTC-USD");
        register(&mut engine, 1, 1);
        engine
            .set_series_demand_with_streams(id(1), generation(7), &btc, StreamRequirements::BARS)
            .expect("bars-only chart demand installs");
        assert_eq!(
            engine
                .subscription_status(&btc)
                .map(|status| status.streams),
            Some(StreamRequirements::BARS)
        );

        let with_depth = StreamRequirements::BARS.with(MarketStream::Depth);
        assert!(
            engine
                .set_stream_requirements(id(1), generation(7), with_depth)
                .expect("opening order book extends current demand")
        );
        assert_eq!(
            engine
                .subscription_status(&btc)
                .map(|status| status.streams),
            Some(with_depth)
        );
        assert!(
            !engine
                .set_stream_requirements(id(1), generation(7), with_depth)
                .expect("repeating the same visibility is idempotent")
        );
        assert!(matches!(
            engine.set_stream_requirements(id(1), generation(8), StreamRequirements::BARS),
            Err(EngineError::StaleConsumerGeneration { .. })
        ));
        assert!(
            engine
                .set_stream_requirements(id(1), generation(7), StreamRequirements::BARS)
                .expect("closing order book removes only depth")
        );
        assert_eq!(
            engine
                .subscription_status(&btc)
                .map(|status| status.streams),
            Some(StreamRequirements::BARS)
        );
        assert_eq!(
            engine
                .current_demand(id(1))
                .and_then(|demand| demand.generation),
            Some(generation(7))
        );
    }

    #[test]
    fn retained_viewports_follow_visible_subscription_ownership() {
        let mut engine = engine(3, 1, 8);
        let btc = series("rithmic:spot:BTC-USD");
        for consumer in 1..=3 {
            register(&mut engine, consumer, 1);
            engine
                .set_series_demand(id(consumer), generation(1), &btc)
                .expect("shared demand installs");
        }
        engine
            .set_resource_class(id(2), ConsumerResourceClass::Background)
            .expect("second consumer parks in background");
        engine
            .set_resource_class(id(3), ConsumerResourceClass::Detached)
            .expect("third consumer detaches");
        for (consumer, start) in [(1, 0), (2, 100), (3, 200)] {
            engine
                .set_viewport(
                    id(consumer),
                    generation(1),
                    Viewport::try_new(start, start + 50).expect("viewport"),
                )
                .expect("viewport installs");
        }

        let retained = engine.retained_viewports(&btc);
        assert_eq!(
            retained
                .iter()
                .map(|(consumer, _, viewport)| (consumer.0.get(), viewport.start_unix_nanos))
                .collect::<Vec<_>>(),
            vec![(1, 0)]
        );
        assert_eq!(engine.subscriptions().len(), 1);
        assert_eq!(engine.subscriptions()[0].1.consumer_count, 1);
    }

    #[test]
    fn primary_retained_viewport_is_the_lowest_foreground_consumer_id() {
        let mut engine = engine(3, 1, 8);
        let btc = series("rithmic:spot:BTC-USD");
        for consumer in [3, 1, 2] {
            register(&mut engine, consumer, 1);
            engine
                .set_series_demand(id(consumer), generation(1), &btc)
                .expect("shared demand installs");
            let start = i64::try_from(consumer * 100).expect("small test viewport fits");
            engine
                .set_viewport(
                    id(consumer),
                    generation(1),
                    Viewport::try_new(start, start + 50).expect("viewport"),
                )
                .expect("viewport installs");
        }

        assert_eq!(
            engine.primary_retained_viewport(&btc),
            Some((
                id(1),
                generation(1),
                Viewport::try_new(100, 150).expect("expected viewport"),
            ))
        );
        engine
            .set_resource_class(id(1), ConsumerResourceClass::Background)
            .expect("primary backgrounds");
        assert_eq!(
            engine
                .primary_retained_viewport(&btc)
                .map(|(consumer, _, _)| consumer),
            Some(id(2))
        );
    }

    #[test]
    fn parked_and_detached_consumers_release_upstream_and_reattach_from_cache() {
        let mut engine = engine(2, 1, 8);
        let btc = series("rithmic:spot:BTC-USD");
        register(&mut engine, 1, 1);
        engine
            .set_series_demand_with_streams(
                id(1),
                generation(1),
                &btc,
                StreamRequirements::BARS.with(MarketStream::Trades),
            )
            .expect("demand installs");
        engine
            .install_history(provider_generation(1), &btc, 2, 8, bars(2))
            .expect("history publishes");
        assert!(engine.has_subscription(&btc));
        assert!(engine.has_publication(id(1)));

        assert_eq!(
            engine
                .set_resource_class(id(1), ConsumerResourceClass::Background)
                .expect("consumer parks"),
            None
        );
        assert!(!engine.has_subscription(&btc));
        assert!(!engine.has_publication(id(1)));
        assert_eq!(
            engine
                .install_realtime(
                    provider_generation(1),
                    &btc,
                    SeriesScales::new(2, 8),
                    bars(3),
                    true
                )
                .expect("parked state remains cacheable"),
            [] as [publication::ConsumerPublication; 0]
        );

        let publication = engine
            .set_resource_class(id(1), ConsumerResourceClass::Foreground)
            .expect("foreground consumer reattaches presentation")
            .expect("cached covering state publishes immediately");
        assert_eq!(publication.snapshot.bars.len(), 3);
        assert_eq!(publication.publication_generation, 2);
        assert!(engine.has_subscription(&btc));

        engine
            .set_resource_class(id(1), ConsumerResourceClass::Detached)
            .expect("consumer detaches");
        assert!(!engine.has_subscription(&btc));
        assert!(!engine.has_publication(id(1)));
    }

    #[test]
    fn provider_configuration_routes_only_supported_generation_fenced_requests() {
        let mut engine = engine(1, 1, 2);
        assert_eq!(
            engine.provider_account_id("rithmic"),
            Some("rithmic:public")
        );
        assert_eq!(
            engine.provider_reconnect_delay("rithmic"),
            Some(std::time::Duration::from_millis(250))
        );
        engine
            .verify_provider_request("rithmic", ProviderRequest::Trades)
            .expect("trade requests route");
        assert!(matches!(
            engine.verify_provider_request("rithmic", ProviderRequest::Quotes),
            Err(EngineError::UnsupportedProviderRequest { .. })
        ));
        engine
            .end_provider_session("rithmic", provider_generation(1))
            .expect("active session disconnects");
        assert_eq!(
            engine
                .provider_status("rithmic")
                .map(|status| status.health),
            Some(ProviderHealth::Disconnected)
        );
        assert!(matches!(
            engine.verify_provider_request("rithmic", ProviderRequest::Trades),
            Err(EngineError::ProviderSessionUnavailable(_))
        ));
        engine
            .verify_provider_stream_requirements(
                "rithmic",
                StreamRequirements::BARS.with(MarketStream::Trades),
            )
            .expect("capability preflight remains available while the session is inactive");
        assert!(matches!(
            engine.set_provider_health("rithmic", provider_generation(1), ProviderHealth::Online),
            Err(EngineError::ProviderSessionUnavailable(_))
        ));
        assert!(matches!(
            engine.begin_provider_session("rithmic", provider_generation(1)),
            Err(EngineError::StaleProviderGeneration { .. })
        ));
        engine
            .begin_provider_session("rithmic", provider_generation(2))
            .expect("reconnect advances the provider generation");
    }

    #[test]
    fn segmented_tail_and_timestamp_lookup_match_canonical_snapshot() {
        let mut engine = engine(1, 1, 16);
        let key = series("rithmic:spot:BTC-USD");
        engine
            .install_history(provider_generation(1), &key, 2, 0, bars(4))
            .expect("history");
        for index in 4..7 {
            engine
                .install_realtime_tail(
                    provider_generation(1),
                    &key,
                    SeriesScales::new(2, 0),
                    bars(7)[index],
                    index == 6,
                )
                .expect("tail");
        }
        let canonical = engine.series_snapshot(&key).expect("canonical");
        let segments = engine.series_segments(&key).expect("segments");
        assert_eq!(segments.len(), canonical.bars.len());
        for (index, bar) in canonical.bars.iter().enumerate() {
            assert_eq!(segments.get(index), Some(*bar));
            assert!(engine.series_contains_time(&key, bar.exchange_timestamp_unix_nanos));
        }
        assert!(
            !engine.series_contains_time(&key, canonical.bars[0].exchange_timestamp_unix_nanos + 1)
        );
        assert_eq!(
            engine.series_tail(&key, 2),
            Some(canonical.bars[5..].to_vec())
        );
        assert_eq!(engine.series_tail(&key, 0), Some(Vec::new()));
        assert_eq!(engine.series_tail(&key, 100), Some(canonical.bars.to_vec()));
    }
    #[test]
    fn sealed_study_chunks_preserve_old_views_and_exact_corrections() {
        let mut engine = engine(1, 1, 180);
        let key = series("rithmic:spot:BTC-USD");
        let input = bars(140);
        engine
            .install_history(provider_generation(1), &key, 2, 0, &input[..4])
            .expect("history");
        for bar in &input[4..] {
            engine
                .install_realtime_tail(
                    provider_generation(1),
                    &key,
                    SeriesScales::new(2, 0),
                    *bar,
                    true,
                )
                .expect("live append");
        }
        let old = engine.series_view(&key).expect("view");
        let mut corrected = input[10];
        corrected.close += 1;
        engine
            .replace_realtime_completed_bar(provider_generation(1), &key, 2, 0, corrected)
            .expect("sealed chunk correction");
        let new = engine.series_view(&key).expect("new view");
        let canonical = engine.series_snapshot(&key).expect("snapshot");
        assert_eq!(old.get(10), Some(&input[10]));
        assert_eq!(new.get(10), Some(&corrected));
        for (index, bar) in canonical.bars.iter().enumerate() {
            assert_eq!(new.get(index), Some(bar));
            assert_eq!(
                engine
                    .series_segments(&key)
                    .and_then(|segments| segments.get(index)),
                Some(*bar)
            );
            assert_eq!(
                new.partition_point(|candidate| candidate.exchange_timestamp_unix_nanos
                    <= bar.exchange_timestamp_unix_nanos),
                canonical
                    .bars
                    .partition_point(|candidate| candidate.exchange_timestamp_unix_nanos
                        <= bar.exchange_timestamp_unix_nanos)
            );
        }
    }

    #[test]
    fn series_store_answers_ranges_and_selects_the_closest_compatible_interval() {
        let mut engine = engine(1, 3, 16);
        let minute = series("rithmic:spot:BTC-USD");
        let mut five_minute = minute.clone();
        five_minute.period = BarPeriod::time(300).expect("five-minute period");
        let mut fifteen_minute = minute.clone();
        fifteen_minute.period = BarPeriod::time(900).expect("fifteen-minute period");
        engine
            .install_history(provider_generation(1), &minute, 2, 8, bars(4))
            .expect("minute history installs");
        engine
            .install_history(provider_generation(1), &five_minute, 2, 8, bars(3))
            .expect("five-minute history installs");

        let source = engine
            .compatible_series_snapshot(&fifteen_minute, provider_generation(1))
            .expect("closest finer interval is found");
        assert_eq!(source.series.period, five_minute.period);
        let range = engine
            .series_range(
                &minute,
                Viewport::try_new(1_700_000_060_000_000_000, 1_700_000_180_000_000_000)
                    .expect("range validates"),
            )
            .expect("range intersects history");
        assert_eq!(range.bars.len(), 2);
        assert_eq!(range.bars[0].source_sequence, 2);
        assert_eq!(range.bars[1].source_sequence, 3);
    }

    #[test]
    fn repeated_current_demand_recovers_with_a_new_covering_publication() {
        let mut engine = engine(1, 1, 4);
        let btc = series("rithmic:spot:BTC-USD");
        register(&mut engine, 1, 1);
        engine
            .set_series_demand(id(1), generation(1), &btc)
            .expect("demand installs");
        let first = engine
            .install_history(provider_generation(1), &btc, 2, 8, bars(2))
            .expect("history publishes")
            .pop()
            .expect("covering publication exists");
        let recovery = engine
            .set_series_demand(id(1), generation(1), &btc)
            .expect("current demand reasserts")
            .expect("covering recovery publishes");
        assert_eq!(recovery.publication_generation, 2);
        assert!(Arc::ptr_eq(&first.snapshot, &recovery.snapshot));
    }

    #[test]
    fn failed_selection_rollback_keeps_previous_subscription_and_viewport() {
        let mut engine = engine(1, 2, 4);
        let old = series("rithmic:spot:BTC-USD");
        let next = series("rithmic:spot:ETH-USD");
        register(&mut engine, 1, 1);
        engine
            .set_series_demand(id(1), generation(1), &old)
            .expect("old selection");
        let viewport = Viewport::try_new(1, 2).expect("viewport");
        engine
            .set_viewport(id(1), generation(1), viewport)
            .expect("old viewport");
        let previous = engine.current_demand(id(1)).expect("previous").clone();
        engine
            .set_series_demand(id(1), generation(2), &next)
            .expect("provisional selection");
        engine
            .rollback_series_demand(id(1), generation(2), &previous)
            .expect("provisional selection rolls back");
        assert_eq!(engine.current_demand(id(1)), Some(&previous));
        assert!(engine.has_subscription(&old));
        assert!(!engine.has_subscription(&next));
        assert!(
            engine
                .rollback_series_demand(id(1), generation(2), &previous)
                .is_err()
        );
    }
}
