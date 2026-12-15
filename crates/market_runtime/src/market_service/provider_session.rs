//! Coordinator-owned provider connections and epoch reservation.
//!
//! A provider session translates commands to its bounded worker channels.
//! The registry, not the adapter worker, decides when another connection may
//! be attempted. Adapter-owned transport replacement uses `rebind` when migrated.

use std::{
    collections::BTreeMap,
    sync::mpsc::{SyncSender, TrySendError},
    time::Duration,
};
use web_time::Instant;

use crate::engine::fence::{Epoch, EpochSequence, ProviderTag};

use super::{
    HistoryRequest, ProviderDemand,
    clock::Clock,
    reconnect::{Backoff, ReconnectPolicy, RetryClass, RetryDecision},
};

#[derive(Debug, PartialEq, Eq)]
pub enum ProviderSessionError {
    Unavailable,
    InvalidDemand,
}

pub trait ProviderSession: Send {
    /// Injects a synthetic WebSocket failure for probe tests.
    ///
    /// # Errors
    /// Returns [`ProviderSessionError::Unavailable`] if the provider does not
    /// support probe failure injection or its worker channel is closed.
    #[cfg(feature = "probe")]
    fn probe_fail_websocket(
        &self,
        _subsequent_connect_failures: u8,
    ) -> Result<bool, ProviderSessionError> {
        Err(ProviderSessionError::Unavailable)
    }
    fn adapter_retries_transport(&self) -> bool {
        false
    }
    /// Whether the adapter labels its sessions with its own wire generations,
    /// which the coordinator maps to registry epochs as events arrive. A
    /// reserved epoch number is then not a lifecycle generation.
    fn adapter_labels_sessions(&self) -> bool {
        false
    }
    /// Starts or reconnects the provider transport under `epoch`.
    ///
    /// # Errors
    /// Returns [`ProviderSessionError`] if the worker channel is unavailable.
    fn connect(
        &self,
        epoch: Epoch<ProviderTag>,
        sink: ProviderEventSink,
    ) -> Result<bool, ProviderSessionError>;
    /// Adopt an adapter-owned replacement without opening another transport.
    ///
    /// # Errors
    /// Returns [`ProviderSessionError`] if rebinding is unsupported or the
    /// worker channel is unavailable.
    fn rebind(
        &self,
        _epoch: Epoch<ProviderTag>,
        _sink: ProviderEventSink,
    ) -> Result<bool, ProviderSessionError> {
        Err(ProviderSessionError::Unavailable)
    }
    /// Applies the current provider demand snapshot to the worker.
    ///
    /// # Errors
    /// Returns [`ProviderSessionError`] if the demand is invalid or the worker
    /// channel is unavailable.
    fn apply_demand(&self, demand: &ProviderDemand) -> Result<bool, ProviderSessionError>;
    /// Enqueues a historical bar request for the worker.
    ///
    /// # Errors
    /// Returns [`ProviderSessionError`] if the history channel is unavailable.
    fn request_history(&self, request: HistoryRequest) -> Result<bool, ProviderSessionError>;
    /// Releases the transport when no demand remains.
    ///
    /// # Errors
    /// Returns [`ProviderSessionError`] if the worker channel is unavailable.
    fn release_idle(&self) -> Result<bool, ProviderSessionError>;
    fn shutdown(&self);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ConnectionState {
    Idle,
    Connecting,
    Online,
    RetryAt(Instant),
    Failed,
}

pub(super) struct ProviderConnection {
    pub(super) state: ConnectionState,
    pub(super) epoch: Option<Epoch<ProviderTag>>,
    pub(super) backoff: Backoff,
    pub(super) session: Box<dyn ProviderSession>,
    last_demand: Option<ProviderDemand>,
    online_since: Option<Instant>,
    failure_reason: Option<&'static str>,
    failure_published: bool,
    #[cfg(feature = "probe")]
    successful_connections: u64,
}

const WORKER_DISCONNECTED: &str = "provider control worker disconnected";

impl ProviderConnection {
    fn failed(&mut self, reason: &'static str) {
        self.state = ConnectionState::Failed;
        self.failure_reason = Some(reason);
        self.failure_published = false;
    }

    fn control_full(&mut self, now: Instant) {
        // Full jitter can return zero. An elapsed deadline would make the
        // coordinator immediately re-enter the same retry turn.
        let delay = self.backoff.transient_delay();
        self.state = ConnectionState::RetryAt(now + delay.max(Duration::from_millis(1)));
    }
}

pub(super) struct ProviderRegistry {
    sequence: EpochSequence<ProviderTag>,
    connections: BTreeMap<&'static str, ProviderConnection>,
    controls: BTreeMap<&'static str, super::ProviderControlState>,
    #[cfg(feature = "probe")]
    retry_records: std::collections::VecDeque<RetryRecord>,
}

#[cfg(feature = "probe")]
struct RetryRecord {
    provider: String,
    failed_at: Instant,
    attempt: u32,
    delay: std::time::Duration,
    resumed_at: Option<Instant>,
}

#[derive(Clone, Copy)]
pub struct ProviderEventSink {
    pub epoch: Epoch<ProviderTag>,
}

impl ProviderEventSink {
    #[must_use]
    pub fn stamp<T>(self, value: T) -> crate::engine::fence::Fenced<ProviderTag, T> {
        crate::engine::fence::Fenced {
            epoch: self.epoch,
            value,
        }
    }
}

/// Sends a control message on a bounded worker channel without blocking.
///
/// # Errors
/// Returns [`ProviderSessionError::Unavailable`] if the worker channel is disconnected.
pub fn try_control<T>(sender: &SyncSender<T>, control: T) -> Result<bool, ProviderSessionError> {
    match sender.try_send(control) {
        Ok(()) => Ok(true),
        Err(TrySendError::Full(_)) => Ok(false),
        Err(TrySendError::Disconnected(_)) => Err(ProviderSessionError::Unavailable),
    }
}

impl ProviderRegistry {
    #[cfg(feature = "probe")]
    pub(super) fn probe_fail_websocket(
        &self,
        id: &str,
        count: u8,
    ) -> Result<bool, ProviderSessionError> {
        self.connections
            .get(id)
            .ok_or(ProviderSessionError::Unavailable)?
            .session
            .probe_fail_websocket(count)
    }
    pub(super) fn catalog_ready(&self, id: &str) -> bool {
        self.connections.get(id).is_some_and(|connection| {
            connection.epoch.is_some()
                && matches!(
                    connection.state,
                    ConnectionState::Connecting | ConnectionState::Online
                )
        })
    }
    pub(super) fn is_failed(&self, id: &str) -> bool {
        self.connections
            .get(id)
            .is_some_and(|connection| matches!(connection.state, ConnectionState::Failed))
    }
    pub(super) fn new() -> Self {
        Self {
            sequence: EpochSequence::default(),
            connections: BTreeMap::new(),
            controls: BTreeMap::new(),
            #[cfg(feature = "probe")]
            retry_records: std::collections::VecDeque::new(),
        }
    }

    pub(super) fn register_control(&mut self, id: &'static str) {
        self.controls.entry(id).or_default();
    }

    pub(super) fn control(&self, id: &str) -> &super::ProviderControlState {
        self.controls
            .get(id)
            .expect("registered provider has control state")
    }

    pub(super) fn control_mut(&mut self, id: &str) -> &mut super::ProviderControlState {
        self.controls
            .get_mut(id)
            .expect("registered provider has control state")
    }

    pub(super) fn has_control(&self, id: &str) -> bool {
        self.controls.contains_key(id)
    }

    pub(super) fn controls(&self) -> impl Iterator<Item = &super::ProviderControlState> {
        self.controls.values()
    }

    pub(super) fn controls_mut(
        &mut self,
    ) -> impl Iterator<Item = &mut super::ProviderControlState> {
        self.controls.values_mut()
    }

    pub(super) fn register(
        &mut self,
        id: &'static str,
        session: Box<dyn ProviderSession>,
        policy: ReconnectPolicy,
        clock: &dyn Clock,
    ) {
        self.connections.insert(
            id,
            ProviderConnection {
                state: ConnectionState::Idle,
                epoch: None,
                backoff: Backoff::new(policy, clock, 0x5052_4f56),
                session,
                last_demand: None,
                online_since: None,
                failure_reason: None,
                failure_published: false,
                #[cfg(feature = "probe")]
                successful_connections: 0,
            },
        );
    }

    /// The only production call to `EpochSequence<ProviderTag>::next`.
    pub(super) fn reserve(&mut self) -> Epoch<ProviderTag> {
        self.sequence.next()
    }

    pub(super) fn connect(
        &mut self,
        id: &str,
        now: Instant,
    ) -> Result<Option<Epoch<ProviderTag>>, ProviderSessionError> {
        let Some(connection) = self.connections.get(id) else {
            return Err(ProviderSessionError::Unavailable);
        };
        if !matches!(connection.state, ConnectionState::Idle)
            && !matches!(connection.state, ConnectionState::RetryAt(at) if at <= now)
        {
            return Ok(None);
        }
        let epoch = self.reserve();
        let connection = self
            .connections
            .get_mut(id)
            .ok_or(ProviderSessionError::Unavailable)?;
        match connection
            .session
            .connect(epoch, ProviderEventSink { epoch })
        {
            Ok(true) => {
                connection.epoch = Some(epoch);
                connection.state = ConnectionState::Connecting;
                connection.failure_reason = None;
                connection.last_demand = None;
                connection.online_since = None;
                #[cfg(feature = "probe")]
                if let Some(record) = self
                    .retry_records
                    .iter_mut()
                    .rev()
                    .find(|record| record.provider == id && record.resumed_at.is_none())
                {
                    record.resumed_at = Some(now);
                }
                Ok(Some(epoch))
            }
            Ok(false) => {
                // The reserved epoch never left this registry, so the
                // preceding epoch stays current until the retry connects.
                connection.control_full(now);
                Ok(None)
            }
            Err(error) => {
                connection.failed(WORKER_DISCONNECTED);
                if connection.epoch.is_none() {
                    // No worker received this epoch. Use it solely to publish
                    // the terminal failure; it cannot authorize worker events.
                    connection.epoch = Some(epoch);
                }
                Err(error)
            }
        }
    }

    pub(super) fn connected(&mut self, id: &str, epoch: Epoch<ProviderTag>, now: Instant) {
        if let Some(connection) = self.connections.get_mut(id)
            && connection.epoch == Some(epoch)
            && !matches!(connection.state, ConnectionState::Failed)
        {
            #[cfg(feature = "probe")]
            if !matches!(connection.state, ConnectionState::Online) {
                connection.successful_connections =
                    connection.successful_connections.saturating_add(1);
            }
            connection.state = ConnectionState::Online;
            connection.online_since = Some(now);
        }
    }

    #[cfg(feature = "probe")]
    pub(super) fn successful_connections(&self, id: &str) -> u64 {
        self.connections
            .get(id)
            .map_or(0, |connection| connection.successful_connections)
    }

    pub(super) fn rebind(
        &mut self,
        id: &str,
    ) -> Result<Option<Epoch<ProviderTag>>, ProviderSessionError> {
        if !self.connections.contains_key(id) {
            return Err(ProviderSessionError::Unavailable);
        }
        let epoch = self.reserve();
        let connection = self
            .connections
            .get_mut(id)
            .ok_or(ProviderSessionError::Unavailable)?;
        if matches!(connection.state, ConnectionState::Failed) {
            return Err(ProviderSessionError::Unavailable);
        }
        match connection
            .session
            .rebind(epoch, ProviderEventSink { epoch })
        {
            Ok(true) => {
                connection.epoch = Some(epoch);
                connection.state = ConnectionState::Connecting;
                connection.last_demand = None;
                Ok(Some(epoch))
            }
            Ok(false) => {
                connection.failed("provider transport rebind was not accepted");
                Ok(None)
            }
            Err(error) => {
                connection.failed(WORKER_DISCONNECTED);
                Err(error)
            }
        }
    }

    pub(super) fn disconnected(&mut self, id: &str, epoch: Epoch<ProviderTag>, now: Instant) {
        self.disconnected_with_class(id, epoch, now, RetryClass::Transient);
    }

    pub(super) fn disconnected_with_class(
        &mut self,
        id: &str,
        epoch: Epoch<ProviderTag>,
        now: Instant,
        class: RetryClass,
    ) {
        if let Some(connection) = self.connections.get_mut(id)
            && connection.epoch == Some(epoch)
            && !matches!(connection.state, ConnectionState::Failed)
        {
            if connection.online_since.take().is_some_and(|since| {
                now.saturating_duration_since(since)
                    >= connection.backoff.policy().healthy_reset_after()
            }) {
                connection.backoff.reset();
            }
            connection.state = match connection.backoff.failure(class) {
                RetryDecision::Wait(delay) => {
                    ConnectionState::RetryAt(now + delay.max(Duration::from_millis(1)))
                }
                RetryDecision::Fatal => ConnectionState::Failed,
            };
            #[cfg(feature = "probe")]
            if let ConnectionState::RetryAt(at) = connection.state {
                if self.retry_records.len() == 16 {
                    self.retry_records.pop_front();
                }
                self.retry_records.push_back(RetryRecord {
                    provider: id.to_owned(),
                    failed_at: now,
                    attempt: connection.backoff.attempts(),
                    delay: at.saturating_duration_since(now),
                    resumed_at: None,
                });
            }
        }
    }

    #[cfg(feature = "probe")]
    pub(super) fn probe_retries(&self, provider: &str, now: Instant) -> Vec<super::ProbeRetry> {
        self.retry_records
            .iter()
            .filter(|record| record.provider == provider)
            .map(|record| super::ProbeRetry {
                attempt: record.attempt,
                delay_ms: record.delay.as_millis().try_into().unwrap_or(u64::MAX),
                failed_age_ms: now
                    .saturating_duration_since(record.failed_at)
                    .as_millis()
                    .try_into()
                    .unwrap_or(u64::MAX),
                resumed_age_ms: record.resumed_at.map(|at| {
                    now.saturating_duration_since(at)
                        .as_millis()
                        .try_into()
                        .unwrap_or(u64::MAX)
                }),
            })
            .collect()
    }

    pub(super) fn next_retry(&self) -> Option<Instant> {
        self.connections
            .values()
            .filter_map(|connection| match connection.state {
                ConnectionState::RetryAt(at) => Some(at),
                _ => None,
            })
            .min()
    }

    pub(super) fn retry_due(&mut self, now: Instant) -> Vec<(&'static str, Epoch<ProviderTag>)> {
        let due = self.due_ids(now);
        due.into_iter()
            .filter_map(|id| {
                self.connect(id, now)
                    .ok()
                    .flatten()
                    .map(|epoch| (id, epoch))
            })
            .collect()
    }

    pub(super) fn take_failures(
        &mut self,
    ) -> Vec<(&'static str, Epoch<ProviderTag>, &'static str)> {
        self.connections
            .iter_mut()
            .filter_map(|(id, connection)| {
                if connection.failure_published {
                    return None;
                }
                let (Some(epoch), Some(reason)) = (connection.epoch, connection.failure_reason)
                else {
                    return None;
                };
                connection.failure_published = true;
                Some((*id, epoch, reason))
            })
            .collect()
    }

    pub(super) fn due_ids(&self, now: Instant) -> Vec<&'static str> {
        self.connections
            .iter()
            .filter_map(|(id, connection)| {
                matches!(connection.state, ConnectionState::RetryAt(at) if at <= now).then_some(*id)
            })
            .collect()
    }

    pub(super) fn apply_demand(
        &mut self,
        id: &str,
        demand: &ProviderDemand,
    ) -> Result<bool, ProviderSessionError> {
        let connection = self
            .connections
            .get_mut(id)
            .ok_or(ProviderSessionError::Unavailable)?;
        if matches!(connection.state, ConnectionState::Failed) {
            return Err(ProviderSessionError::Unavailable);
        }
        if connection.last_demand.as_ref() == Some(demand) {
            return Ok(true);
        }
        match connection.session.apply_demand(demand) {
            Ok(true) => {
                connection.last_demand = Some(demand.clone());
                Ok(true)
            }
            Ok(false) => Ok(false),
            Err(error) => {
                connection.failed(match error {
                    ProviderSessionError::Unavailable => WORKER_DISCONNECTED,
                    ProviderSessionError::InvalidDemand => "provider demand cannot be encoded",
                });
                Err(error)
            }
        }
    }

    pub(super) fn request_history(
        &mut self,
        id: &str,
        request: HistoryRequest,
    ) -> Result<bool, ProviderSessionError> {
        let connection = self
            .connections
            .get_mut(id)
            .ok_or(ProviderSessionError::Unavailable)?;
        if matches!(connection.state, ConnectionState::Failed) {
            return Err(ProviderSessionError::Unavailable);
        }
        match connection.session.request_history(request) {
            Err(error) => {
                connection.failed(WORKER_DISCONNECTED);
                Err(error)
            }
            result => result,
        }
    }

    pub(super) fn release_idle(&mut self, id: &str) -> Result<bool, ProviderSessionError> {
        let connection = self
            .connections
            .get_mut(id)
            .ok_or(ProviderSessionError::Unavailable)?;
        if matches!(connection.state, ConnectionState::Failed) {
            return Err(ProviderSessionError::Unavailable);
        }
        if matches!(connection.state, ConnectionState::Idle) {
            return Ok(true);
        }
        let released = match connection.session.release_idle() {
            Ok(released) => released,
            Err(error) => {
                connection.failed(WORKER_DISCONNECTED);
                return Err(error);
            }
        };
        if released {
            connection.state = ConnectionState::Idle;
            connection.epoch = None;
            connection.backoff.reset();
            connection.last_demand = None;
            connection.online_since = None;
            connection.failure_reason = None;
            connection.failure_published = false;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    pub(super) fn epoch(&self, id: &str) -> Option<Epoch<ProviderTag>> {
        self.connections
            .get(id)
            .and_then(|connection| connection.epoch)
    }

    pub(super) fn contains(&self, id: &str) -> bool {
        self.connections.contains_key(id)
    }

    pub(super) fn adapter_retries_transport(&self, id: &str) -> bool {
        self.connections
            .get(id)
            .is_some_and(|connection| connection.session.adapter_retries_transport())
    }

    pub(super) fn adapter_labels_sessions(&self, id: &str) -> bool {
        self.connections
            .get(id)
            .is_some_and(|connection| connection.session.adapter_labels_sessions())
    }
}

impl Drop for ProviderRegistry {
    fn drop(&mut self) {
        for connection in self.connections.values() {
            connection.session.shutdown();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hyperliquid_display_depth::HyperliquidDisplayDepthControl;
    use crate::hyperliquid_realtime::HyperliquidRealtimeControl;
    use crate::market_service::{
        BarPeriod, BarSeriesKey, InstallProviderInstrument, MarketStream, ProviderInstrumentDemand,
        StreamRequirements,
        clock::ScriptedClock,
        providers::{
            hyperliquid::HyperliquidSession,
            rithmic::{RithmicBinding, RithmicSession},
        },
    };
    use std::sync::{Arc, Mutex, mpsc::Receiver};
    use std::time::Duration;

    type SessionLog = (usize, Vec<ProviderDemand>, usize);
    struct ScriptedSession(Arc<Mutex<SessionLog>>);

    impl ProviderSession for ScriptedSession {
        fn connect(
            &self,
            _: Epoch<ProviderTag>,
            _: ProviderEventSink,
        ) -> Result<bool, ProviderSessionError> {
            self.0.lock().expect("unpoisoned test lock").0 += 1;
            Ok(true)
        }

        fn apply_demand(&self, demand: &ProviderDemand) -> Result<bool, ProviderSessionError> {
            self.0
                .lock()
                .expect("unpoisoned test lock")
                .1
                .push(demand.clone());
            Ok(true)
        }

        fn request_history(&self, _: HistoryRequest) -> Result<bool, ProviderSessionError> {
            Ok(true)
        }

        fn release_idle(&self) -> Result<bool, ProviderSessionError> {
            self.0.lock().expect("unpoisoned test lock").2 += 1;
            Ok(true)
        }

        fn shutdown(&self) {}
    }

    fn scripted_instrument(provider: &str, symbol: &str) -> InstallProviderInstrument {
        InstallProviderInstrument {
            provider: provider.into(),
            instrument_id: symbol.into(),
            provider_symbol: symbol.into(),
            ..Default::default()
        }
    }

    fn scripted_provider_b_series(symbol: &str, seconds: u32) -> BarSeriesKey {
        BarSeriesKey {
            provider_id: "provider_b".into(),
            instrument_id: symbol.into(),
            entitlement_id: String::new(),
            period: BarPeriod::time(seconds).expect("valid bar period"),
            definition_version: 1,
        }
    }

    fn provider_b_demand_changes() -> (
        ProviderInstrumentDemand,
        ProviderDemand,
        Vec<(&'static str, ProviderDemand)>,
    ) {
        let book = ProviderInstrumentDemand {
            instrument: scripted_instrument("provider_b", "book"),
            streams: StreamRequirements::NONE.with(MarketStream::Depth),
            display_depth: true,
            order_levels: false,
        };
        let mut demand = ProviderDemand {
            instruments: vec![book.clone()],
            candle_series: vec![(
                scripted_provider_b_series("chart", 60),
                StreamRequirements::BARS,
                scripted_instrument("provider_b", "chart"),
            )],
            ..Default::default()
        };
        let initial = demand.clone();
        let mut changes = Vec::new();
        // Interval changes the live candle subscription's cadence.
        demand.candle_series[0].0 = scripted_provider_b_series("chart", 300);
        changes.push(("interval", demand.clone()));
        // A viewport-driven visible quote interest adds another instrument.
        demand.instruments.push(ProviderInstrumentDemand {
            instrument: scripted_instrument("provider_b", "visible-quote"),
            streams: StreamRequirements::NONE.with(MarketStream::Quotes),
            display_depth: false,
            order_levels: false,
        });
        changes.push(("viewport", demand.clone()));
        // Switching tabs changes the selected live chart.
        demand.candle_series[0] = (
            scripted_provider_b_series("other-chart", 300),
            StreamRequirements::BARS,
            scripted_instrument("provider_b", "other-chart"),
        );
        changes.push(("tab", demand.clone()));
        // Adding a layout pane adds a second live series.
        demand.candle_series.push((
            scripted_provider_b_series("second-pane", 60),
            StreamRequirements::BARS,
            scripted_instrument("provider_b", "second-pane"),
        ));
        changes.push(("layout", demand));
        (book, initial, changes)
    }

    #[test]
    fn scripted_registry_changes_demand_without_connecting_again() {
        let clock = ScriptedClock::new(12);
        let calls = Arc::new(Mutex::new((0, Vec::new(), 0)));
        let mut registry = ProviderRegistry::new();
        registry.register(
            "hyperliquid",
            Box::new(ScriptedSession(Arc::clone(&calls))),
            ReconnectPolicy::hyperliquid(),
            &clock,
        );
        let first = registry
            .connect("hyperliquid", clock.monotonic())
            .expect("test connection")
            .expect("registry should be present");
        registry.connected("hyperliquid", first, clock.monotonic());
        for revision in 0..5 {
            let mut demand = ProviderDemand::default();
            demand
                .explicit_trade_ids
                .insert(format!("symbol-{revision}"));
            registry
                .apply_demand("hyperliquid", &demand)
                .expect("apply market demand");
            registry
                .apply_demand("hyperliquid", &demand)
                .expect("apply market demand");
            assert_eq!(
                registry
                    .connect("hyperliquid", clock.monotonic())
                    .expect("test connection"),
                None
            );
        }
        assert_eq!(calls.lock().expect("unpoisoned test lock").0, 1);
        assert_eq!(calls.lock().expect("unpoisoned test lock").1.len(), 5);
    }

    #[test]
    fn scripted_registry_keeps_each_provider_connected_across_five_demand_changes() {
        let clock = ScriptedClock::new(48);
        let mut registry = ProviderRegistry::new();
        let providers = [
            ("hyperliquid", ReconnectPolicy::hyperliquid()),
            ("rithmic", ReconnectPolicy::rithmic_recovery()),
        ];
        let records = providers
            .into_iter()
            .map(|(id, policy)| {
                let calls = Arc::new(Mutex::new((0, Vec::new(), 0)));
                registry.register(
                    id,
                    Box::new(ScriptedSession(Arc::clone(&calls))),
                    policy,
                    &clock,
                );
                let epoch = registry
                    .connect(id, clock.monotonic())
                    .expect("test connection")
                    .expect("registry.connect should be present");
                registry.connected(id, epoch, clock.monotonic());
                (id, epoch, calls)
            })
            .collect::<Vec<_>>();
        for change in ["symbol", "interval", "viewport", "tab", "layout"] {
            for (id, epoch, _) in &records {
                let mut demand = ProviderDemand::default();
                demand.explicit_trade_ids.insert(change.to_string());
                assert!(
                    registry
                        .apply_demand(id, &demand)
                        .expect("apply market demand")
                );
                assert_eq!(
                    registry
                        .connect(id, clock.monotonic())
                        .expect("test connection"),
                    None
                );
                assert_eq!(registry.epoch(id), Some(*epoch));
            }
        }
        for (id, _, calls) in records {
            let calls = calls.lock().expect("unpoisoned test lock");
            assert_eq!(calls.0, 1, "{id} connected more than once");
            assert_eq!(calls.1.len(), 5, "{id} missed a demand change");
        }
    }

    fn assert_demand_diffs(
        registry: &mut ProviderRegistry,
        clock: &ScriptedClock,
        b_epoch: Epoch<ProviderTag>,
        b_calls: &Mutex<SessionLog>,
        book: &ProviderInstrumentDemand,
        changes: Vec<(&'static str, ProviderDemand)>,
    ) {
        for (index, (change, demand)) in changes.into_iter().enumerate() {
            assert!(
                demand.instruments.contains(book),
                "{change} lost order book"
            );
            assert!(
                registry
                    .apply_demand("provider_b", &demand)
                    .expect("apply market demand")
            );
            assert!(
                registry
                    .apply_demand("provider_b", &demand)
                    .expect("apply market demand")
            );
            assert_eq!(
                registry
                    .connect("provider_b", clock.monotonic())
                    .expect("test connection"),
                None
            );
            assert_eq!(registry.epoch("provider_b"), Some(b_epoch));
            let calls = b_calls.lock().expect("unpoisoned test lock");
            assert_eq!(calls.0, 1, "{change} reconnected provider B");
            assert_eq!(calls.1.len(), index + 2, "{change} missed a demand diff");
            assert_eq!(calls.1.last(), Some(&demand), "{change} payload was lost");
            assert_eq!(calls.2, 0, "{change} released active provider B");
        }
    }

    fn assert_only_idle_provider_released(
        registry: &mut ProviderRegistry,
        b_epoch: Epoch<ProviderTag>,
        a_calls: &Mutex<SessionLog>,
        b_calls: &Mutex<SessionLog>,
    ) {
        assert!(
            registry
                .apply_demand("provider_a", &ProviderDemand::default())
                .expect("apply market demand")
        );
        assert!(
            registry
                .release_idle("provider_a")
                .expect("release_idle should succeed")
        );
        assert_eq!(registry.epoch("provider_a"), None);
        assert_eq!(
            registry.connections["provider_a"].state,
            ConnectionState::Idle
        );
        assert_eq!(registry.epoch("provider_b"), Some(b_epoch));
        assert_eq!(
            registry.connections["provider_b"].state,
            ConnectionState::Online
        );
        assert_eq!(a_calls.lock().expect("unpoisoned test lock").2, 1);
        assert_eq!(b_calls.lock().expect("unpoisoned test lock").2, 0);
    }

    #[test]
    fn scripted_registry_releases_only_idle_provider_and_diffs_concrete_demands() {
        let clock = ScriptedClock::new(54);
        let a_calls = Arc::new(Mutex::new((0, Vec::new(), 0)));
        let b_calls = Arc::new(Mutex::new((0, Vec::new(), 0)));
        let mut registry = ProviderRegistry::new();
        for (id, calls) in [("provider_a", &a_calls), ("provider_b", &b_calls)] {
            registry.register(
                id,
                Box::new(ScriptedSession(Arc::clone(calls))),
                ReconnectPolicy::hyperliquid(),
                &clock,
            );
            let epoch = registry
                .connect(id, clock.monotonic())
                .expect("test connection")
                .expect("registry.connect should be present");
            registry.connected(id, epoch, clock.monotonic());
        }
        let b_epoch = registry
            .epoch("provider_b")
            .expect("epoch should be present");
        let a_demand = ProviderDemand {
            instruments: vec![ProviderInstrumentDemand {
                instrument: scripted_instrument("provider_a", "quote"),
                streams: StreamRequirements::NONE.with(MarketStream::Quotes),
                display_depth: false,
                order_levels: false,
            }],
            ..Default::default()
        };
        let (book, b_demand, changes) = provider_b_demand_changes();
        assert!(
            registry
                .apply_demand("provider_a", &a_demand)
                .expect("apply market demand")
        );
        assert!(
            registry
                .apply_demand("provider_b", &b_demand)
                .expect("apply market demand")
        );
        assert_only_idle_provider_released(&mut registry, b_epoch, &a_calls, &b_calls);

        assert_demand_diffs(&mut registry, &clock, b_epoch, &b_calls, &book, changes);
        let calls = a_calls.lock().expect("unpoisoned test lock");
        assert_eq!(calls.0, 1);
        assert_eq!(calls.1, vec![a_demand, ProviderDemand::default()]);
        assert_eq!(calls.2, 1);
    }

    #[test]
    fn scripted_registry_reserves_next_epoch_only_when_retry_is_due() {
        let clock = ScriptedClock::new(34);
        let calls = Arc::new(Mutex::new((0, Vec::new(), 0)));
        let mut registry = ProviderRegistry::new();
        registry.register(
            "hyperliquid",
            Box::new(ScriptedSession(Arc::clone(&calls))),
            ReconnectPolicy::hyperliquid(),
            &clock,
        );
        let first = registry
            .connect("hyperliquid", clock.monotonic())
            .expect("test connection")
            .expect("registry should be present");
        registry.connected("hyperliquid", first, clock.monotonic());
        registry.disconnected("hyperliquid", first, clock.monotonic());
        let at = registry
            .next_retry()
            .expect("transient disconnect schedules retry");
        assert_eq!(registry.retry_due(clock.monotonic()).len(), 0);
        let retry = registry.retry_due(at);
        assert_eq!(retry.len(), 1);
        let second = retry[0].1;
        assert_ne!(second, first);
        assert_eq!(registry.epoch("hyperliquid"), Some(second));
        assert_eq!(calls.lock().expect("unpoisoned test lock").0, 2);
    }

    struct HyperliquidChannels {
        session: Box<HyperliquidSession>,
        controls: Receiver<HyperliquidRealtimeControl>,
        _display: Receiver<HyperliquidDisplayDepthControl>,
        _history: Receiver<HistoryRequest>,
    }

    fn hyperliquid_channels(capacity: usize) -> HyperliquidChannels {
        let (controls, queued) = std::sync::mpsc::sync_channel(capacity);
        let (display_controls, display) = std::sync::mpsc::sync_channel(4);
        let (history, history_rx) = std::sync::mpsc::sync_channel(1);
        HyperliquidChannels {
            session: Box::new(HyperliquidSession {
                controls,
                display_controls,
                history,
            }),
            controls: queued,
            _display: display,
            _history: history_rx,
        }
    }

    #[test]
    fn full_retry_control_channel_schedules_future_bounded_attempt_without_spinning() {
        let clock = ScriptedClock::new(49);
        let channels = hyperliquid_channels(1);
        let mut registry = ProviderRegistry::new();
        registry.register(
            "hyperliquid",
            channels.session,
            ReconnectPolicy::rithmic_recovery(),
            &clock,
        );
        let first = registry
            .connect("hyperliquid", clock.monotonic())
            .expect("test connection")
            .expect("registry should be present");
        registry.disconnected("hyperliquid", first, clock.monotonic());
        let due = registry.next_retry().expect("next_retry should be present");
        clock.advance(due.duration_since(clock.monotonic()));
        // The original Connect remains queued, so the bounded control channel is full.
        assert_eq!(registry.retry_due(clock.monotonic()).len(), 0);
        let next = registry
            .next_retry()
            .expect("full channel must retain a retry");
        assert!(next > clock.monotonic(), "no elapsed deadline may remain");
        assert!(next.duration_since(clock.monotonic()) <= Duration::from_secs(6));
        assert_eq!(registry.epoch("hyperliquid"), Some(first));
        assert_eq!(registry.connections["hyperliquid"].backoff.attempts(), 2);

        let mut turns = 0;
        let interval_end = clock.monotonic() + Duration::from_secs(30);
        while clock.monotonic() < interval_end {
            turns += 1;
            assert!(turns <= 20, "coordinator must not spin on an elapsed retry");
            let at = registry
                .next_retry()
                .expect("a full channel keeps a scheduled retry");
            assert!(at > clock.monotonic());
            clock.advance(at.min(interval_end).duration_since(clock.monotonic()));
            if at <= clock.monotonic() {
                registry.retry_due(clock.monotonic());
            }
        }
        assert!(matches!(
            registry.connections["hyperliquid"].state,
            ConnectionState::RetryAt(_)
        ));
        assert_eq!(registry.epoch("hyperliquid"), Some(first));
        drop(channels.controls);
    }

    #[test]
    fn disconnected_retry_worker_fails_with_cause_and_no_deadline() {
        let clock = ScriptedClock::new(50);
        let channels = hyperliquid_channels(1);
        let mut registry = ProviderRegistry::new();
        registry.register(
            "hyperliquid",
            channels.session,
            ReconnectPolicy::hyperliquid(),
            &clock,
        );
        let first = registry
            .connect("hyperliquid", clock.monotonic())
            .expect("test connection")
            .expect("registry should be present");
        registry.disconnected("hyperliquid", first, clock.monotonic());
        drop(channels.controls);
        let due = registry.next_retry().expect("next_retry should be present");
        clock.advance(due.duration_since(clock.monotonic()));
        assert_eq!(registry.retry_due(clock.monotonic()).len(), 0);
        assert_eq!(
            registry.connections["hyperliquid"].state,
            ConnectionState::Failed
        );
        assert_eq!(
            registry.connections["hyperliquid"].failure_reason,
            Some(WORKER_DISCONNECTED)
        );
        assert_eq!(
            registry.take_failures(),
            vec![("hyperliquid", first, WORKER_DISCONNECTED)]
        );
        assert!(
            registry.take_failures().is_empty(),
            "failure publishes once"
        );
        assert_eq!(registry.next_retry(), None);
        assert_eq!(registry.epoch("hyperliquid"), Some(first));
        assert_eq!(registry.retry_due(clock.monotonic()).len(), 0);
    }

    #[test]
    fn full_demand_and_idle_controls_retain_work_until_channel_drains() {
        let clock = ScriptedClock::new(52);
        let channels = hyperliquid_channels(1);
        let mut registry = ProviderRegistry::new();
        registry.register(
            "hyperliquid",
            channels.session,
            ReconnectPolicy::hyperliquid(),
            &clock,
        );
        let epoch = registry
            .connect("hyperliquid", clock.monotonic())
            .expect("test connection")
            .expect("registry should be present");
        let mut demand = ProviderDemand::default();
        demand.explicit_trade_ids.insert("BTC".into());
        assert!(
            !registry
                .apply_demand("hyperliquid", &demand)
                .expect("apply market demand")
        );
        assert!(
            !registry
                .release_idle("hyperliquid")
                .expect("release_idle should succeed")
        );
        assert_eq!(registry.epoch("hyperliquid"), Some(epoch));
        channels.controls.try_recv().expect("queued message");
        assert!(
            registry
                .apply_demand("hyperliquid", &demand)
                .expect("apply market demand")
        );
        assert_eq!(
            registry.connections["hyperliquid"].last_demand.as_ref(),
            Some(&demand)
        );
        channels.controls.try_recv().expect("queued message");
        assert!(
            registry
                .release_idle("hyperliquid")
                .expect("release_idle should succeed")
        );
        assert_eq!(registry.epoch("hyperliquid"), None);
    }

    #[test]
    fn disconnected_demand_control_is_terminal_not_silently_retried() {
        let clock = ScriptedClock::new(53);
        let channels = hyperliquid_channels(1);
        let mut registry = ProviderRegistry::new();
        registry.register(
            "hyperliquid",
            channels.session,
            ReconnectPolicy::hyperliquid(),
            &clock,
        );
        let epoch = registry
            .connect("hyperliquid", clock.monotonic())
            .expect("test connection")
            .expect("registry should be present");
        drop(channels.controls);
        assert_eq!(
            registry.apply_demand("hyperliquid", &ProviderDemand::default()),
            Err(ProviderSessionError::Unavailable)
        );
        assert_eq!(
            registry.connections["hyperliquid"].state,
            ConnectionState::Failed
        );
        assert_eq!(
            registry.take_failures(),
            vec![("hyperliquid", epoch, WORKER_DISCONNECTED)]
        );
        assert_eq!(registry.next_retry(), None);
    }

    #[test]
    fn registry_owns_rate_limit_deadline_and_retires_old_epoch() {
        let clock = ScriptedClock::new(46);
        let channels = hyperliquid_channels(4);
        let mut registry = ProviderRegistry::new();
        registry.register(
            "hyperliquid",
            channels.session,
            ReconnectPolicy::hyperliquid(),
            &clock,
        );
        let first = registry
            .connect("hyperliquid", clock.monotonic())
            .expect("test connection")
            .expect("registry should be present");
        let HyperliquidRealtimeControl::Connect(first_sink) =
            channels.controls.try_recv().expect("queued message")
        else {
            panic!("first connect");
        };
        let now = clock.monotonic();
        registry.disconnected_with_class(
            "hyperliquid",
            first,
            now,
            RetryClass::RateLimited {
                retry_after: std::time::Duration::from_secs(17),
            },
        );
        assert_eq!(
            registry.next_retry(),
            Some(now + std::time::Duration::from_secs(17))
        );
        assert_eq!(
            registry
                .retry_due(now + std::time::Duration::from_secs(16))
                .len(),
            0
        );
        let second = registry.retry_due(now + std::time::Duration::from_secs(17))[0].1;
        assert_ne!(second, first);
        assert_eq!(first_sink.stamp(()).epoch, first);
        assert!(matches!(
            channels.controls.try_recv().expect("queued message"),
            HyperliquidRealtimeControl::Connect(sink) if sink.epoch == second
        ));
        registry.disconnected("hyperliquid", first, now);
        assert_eq!(registry.epoch("hyperliquid"), Some(second));
        assert_eq!(registry.next_retry(), None);
    }

    fn assert_subscriptions_reuse_connection(
        registry: &mut ProviderRegistry,
        clock: &ScriptedClock,
        queued: &std::sync::mpsc::Receiver<crate::rithmic_realtime::RithmicRealtimeControl>,
    ) {
        for revision in 0..5 {
            let mut demand = ProviderDemand::default();
            demand
                .explicit_trade_ids
                .insert(format!("selection-{revision}"));
            assert!(
                registry
                    .apply_demand("rithmic", &demand)
                    .expect("apply market demand")
            );
            assert!(matches!(
                queued.try_recv().expect("queued message"),
                crate::rithmic_realtime::RithmicRealtimeControl::Subscribe(_)
            ));
            assert!(
                registry
                    .connect("rithmic", clock.monotonic())
                    .expect("test connection")
                    .is_none()
            );
        }
    }
    fn assert_rebound_wire(
        binding: &Mutex<RithmicBinding>,
        events_tx: &std::sync::mpsc::SyncSender<crate::rithmic_realtime::RithmicRealtimeEvent>,
        events: &std::sync::mpsc::Receiver<crate::rithmic_realtime::RithmicRealtimeEvent>,
        second: Epoch<ProviderTag>,
    ) {
        let connecting = binding
            .lock()
            .expect("unpoisoned test lock")
            .take(events)
            .expect("take should be present");
        assert_eq!(connecting.generation, second);
        assert_eq!(connecting.wire_generation, 8);
        assert!(matches!(
            connecting.kind,
            super::super::ProviderEventKind::Connecting
        ));
        events_tx
            .send(crate::rithmic_realtime::RithmicRealtimeEvent::Heartbeat(
                7, None,
            ))
            .expect("send test message");
        assert!(
            binding
                .lock()
                .expect("unpoisoned test lock")
                .take(events)
                .is_none(),
            "old wire event is retired"
        );
    }

    #[test]
    fn rithmic_rebind_retires_wire_epoch_without_connecting_again() {
        use crate::rithmic_realtime::RithmicRealtimeEvent as Wire;
        let clock = ScriptedClock::new(47);
        let (controls, queued) = std::sync::mpsc::sync_channel(8);
        let (history, _) = std::sync::mpsc::sync_channel(1);
        let (events_tx, events) = std::sync::mpsc::sync_channel(4);
        let binding = Arc::new(Mutex::new(RithmicBinding::default()));
        let mut registry = ProviderRegistry::new();
        registry.register(
            "rithmic",
            Box::new(RithmicSession {
                controls,
                history,
                binding: Arc::clone(&binding),
            }),
            ReconnectPolicy::rithmic_recovery(),
            &clock,
        );
        let first = registry
            .connect("rithmic", clock.monotonic())
            .expect("test connection")
            .expect("registry should be present");
        assert!(queued.try_recv().is_err(), "binding never opens a socket");
        events_tx
            .send(Wire::Connected(7))
            .expect("send test message");
        let initial = binding
            .lock()
            .expect("unpoisoned test lock")
            .take(&events)
            .expect("take should be present");
        assert_eq!(initial.generation, first);
        assert!(matches!(
            initial.kind,
            super::super::ProviderEventKind::Connected
        ));
        assert_subscriptions_reuse_connection(&mut registry, &clock, &queued);
        events_tx
            .send(Wire::Connecting(8))
            .expect("send test message");
        let replaced = binding
            .lock()
            .expect("unpoisoned test lock")
            .take(&events)
            .expect("take should be present");
        assert_eq!(replaced.generation, first);
        assert!(matches!(
            replaced.kind,
            super::super::ProviderEventKind::TransportReplaced
        ));
        let second = registry
            .rebind("rithmic")
            .expect("rebind should succeed")
            .expect("registry.rebind should be present");
        assert_ne!(first, second);
        assert!(queued.try_recv().is_err(), "rebind never opens a socket");
        assert_rebound_wire(&binding, &events_tx, &events, second);
    }
}
