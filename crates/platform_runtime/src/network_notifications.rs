//! Native network-availability notification boundary.

use crate::CapabilityAvailability;
pub use aeris_platform_sys::network::NetworkEvent;
use std::{
    error::Error,
    fmt,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

#[cfg(any(target_os = "macos", target_os = "windows"))]
use aeris_platform_sys::network::{
    InterfaceChange, InterfaceChangeRegistration, RegistrationError,
};
#[cfg(any(target_os = "macos", target_os = "windows"))]
use std::{
    sync::{
        atomic::AtomicU8,
        mpsc::{Receiver, RecvTimeoutError, SyncSender, TrySendError, sync_channel},
    },
    time::Duration,
};

#[cfg(target_os = "linux")]
use std::{future::poll_fn, num::NonZeroUsize, pin::Pin};
#[cfg(target_os = "linux")]
use zbus::{
    Connection, MatchRule, Message, MessageStream, Proxy, block_on, connection,
    message::Type as MessageType,
};

#[cfg(target_os = "linux")]
const NETWORK_MANAGER_DESTINATION: &str = "org.freedesktop.NetworkManager";
#[cfg(target_os = "linux")]
const NETWORK_MANAGER_PATH: &str = "/org/freedesktop/NetworkManager";
#[cfg(target_os = "linux")]
const NETWORK_MANAGER_INTERFACE: &str = "org.freedesktop.NetworkManager";
#[cfg(target_os = "linux")]
const STATE_CHANGED_SIGNAL: &str = "StateChanged";
#[cfg(target_os = "linux")]
const STATE_PROPERTY: &str = "State";
#[cfg(target_os = "linux")]
const MAX_QUEUED_NETWORK_EVENTS: NonZeroUsize = NonZeroUsize::MIN.saturating_add(15);
#[cfg(target_os = "linux")]
const MAX_OWNER_RECONCILIATION_ATTEMPTS: usize = 3;
#[cfg(target_os = "linux")]
const DBUS_DESTINATION: &str = "org.freedesktop.DBus";
#[cfg(target_os = "linux")]
const DBUS_PATH: &str = "/org/freedesktop/DBus";
#[cfg(target_os = "linux")]
const DBUS_INTERFACE: &str = "org.freedesktop.DBus";
#[cfg(target_os = "linux")]
const NAME_OWNER_CHANGED_SIGNAL: &str = "NameOwnerChanged";

#[cfg(any(target_os = "macos", target_os = "windows"))]
const INITIAL_NOTIFICATION_TIMEOUT: Duration = Duration::from_secs(5);

#[cfg(any(target_os = "macos", target_os = "windows"))]
struct NetworkEventPublisher {
    latest: Arc<AtomicU8>,
    closed: Arc<AtomicBool>,
    wake: SyncSender<()>,
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
impl NetworkEventPublisher {
    fn deliver(&self, change: InterfaceChange) {
        match change {
            InterfaceChange::Availability(event) => self
                .latest
                .store(encode_network_event(event), Ordering::Release),
            InterfaceChange::Stopped => self.closed.store(true, Ordering::Release),
        }
        match self.wake.try_send(()) {
            Ok(()) | Err(TrySendError::Full(()) | TrySendError::Disconnected(())) => {}
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
struct NetworkEventInbox {
    latest: Arc<AtomicU8>,
    cancelled: Arc<AtomicBool>,
    closed: Arc<AtomicBool>,
    wake: Receiver<()>,
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
impl NetworkEventInbox {
    fn channel() -> (
        NetworkEventPublisher,
        Self,
        NativeNetworkMonitorCancellation,
    ) {
        let latest = Arc::new(AtomicU8::new(0));
        let cancelled = Arc::new(AtomicBool::new(false));
        let closed = Arc::new(AtomicBool::new(false));
        let (wake, receiver) = sync_channel(1);
        (
            NetworkEventPublisher {
                latest: Arc::clone(&latest),
                closed: Arc::clone(&closed),
                wake: wake.clone(),
            },
            Self {
                latest,
                cancelled: Arc::clone(&cancelled),
                closed,
                wake: receiver,
            },
            NativeNetworkMonitorCancellation { cancelled, wake },
        )
    }

    fn recv(&self) -> Result<NetworkEvent, NetworkNotificationError> {
        loop {
            if self.cancelled.load(Ordering::Acquire) {
                return Err(NetworkNotificationError::Cancelled);
            }
            if let Some(event) = self.take_latest() {
                return Ok(event);
            }
            if self.closed.load(Ordering::Acquire) {
                return Err(NetworkNotificationError::StreamClosed);
            }
            self.wake
                .recv()
                .map_err(|_| NetworkNotificationError::StreamClosed)?;
        }
    }

    fn recv_initial(&self, timeout: Duration) -> Result<NetworkEvent, NetworkNotificationError> {
        if let Some(event) = self.take_latest() {
            return Ok(event);
        }
        match self.wake.recv_timeout(timeout) {
            Ok(()) => self.take_latest().ok_or_else(|| {
                if self.closed.load(Ordering::Acquire) {
                    NetworkNotificationError::StreamClosed
                } else {
                    NetworkNotificationError::InitialNotificationTimedOut
                }
            }),
            Err(RecvTimeoutError::Timeout) => {
                Err(NetworkNotificationError::InitialNotificationTimedOut)
            }
            Err(RecvTimeoutError::Disconnected) => Err(NetworkNotificationError::StreamClosed),
        }
    }

    fn take_latest(&self) -> Option<NetworkEvent> {
        decode_network_event(self.latest.swap(0, Ordering::AcqRel))
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
const fn encode_network_event(event: NetworkEvent) -> u8 {
    match event {
        NetworkEvent::Unavailable => 1,
        NetworkEvent::Available => 2,
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
const fn decode_network_event(value: u8) -> Option<NetworkEvent> {
    match value {
        1 => Some(NetworkEvent::Unavailable),
        2 => Some(NetworkEvent::Available),
        _ => None,
    }
}

#[cfg(any(target_os = "linux", test))]
const NETWORK_MANAGER_STATE_CONNECTED_GLOBAL: u32 = 70;

#[cfg(any(target_os = "linux", test))]
const fn network_event_from_network_manager_state(state: u32) -> NetworkEvent {
    if state == NETWORK_MANAGER_STATE_CONNECTED_GLOBAL {
        NetworkEvent::Available
    } else {
        NetworkEvent::Unavailable
    }
}

#[cfg(target_os = "linux")]
fn network_manager_state_rule() -> Result<MatchRule<'static>, zbus::Error> {
    MatchRule::builder()
        .msg_type(MessageType::Signal)
        .sender(NETWORK_MANAGER_DESTINATION)
        .path(NETWORK_MANAGER_PATH)
        .interface(NETWORK_MANAGER_INTERFACE)
        .member(STATE_CHANGED_SIGNAL)
        .build()
}

#[cfg(target_os = "linux")]
fn network_manager_owner_rule() -> Result<MatchRule<'static>, zbus::Error> {
    MatchRule::builder()
        .msg_type(MessageType::Signal)
        .sender(DBUS_DESTINATION)
        .path(DBUS_PATH)
        .interface(DBUS_INTERFACE)
        .member(NAME_OWNER_CHANGED_SIGNAL)
        .add_arg(NETWORK_MANAGER_DESTINATION)
        .build()
}

struct NetworkTransitionFilter {
    current: NetworkEvent,
}

impl NetworkTransitionFilter {
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows", test))]
    const fn new(current: NetworkEvent) -> Self {
        Self { current }
    }

    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows", test))]
    fn accept(&mut self, event: NetworkEvent) -> Option<NetworkEvent> {
        if event == self.current {
            return None;
        }
        self.current = event;
        Some(event)
    }
}

/// Blocking native network-event listener.
///
/// On Linux this subscribes to `NetworkManager`'s `StateChanged` signal on the
/// system bus. On macOS and Windows it consumes the `platform_sys`
/// network-availability callback. Callback backends atomically coalesce bursts
/// to the latest availability.
/// Callers must run [`Self::next_event`] outside async executors and UI threads
/// because it blocks until availability changes.
pub struct NativeNetworkMonitor {
    transitions: NetworkTransitionFilter,
    cancellation: NativeNetworkMonitorCancellation,
    #[cfg(target_os = "linux")]
    messages: MessageStream,
    #[cfg(target_os = "linux")]
    query_connection: Connection,
    #[cfg(target_os = "linux")]
    state_rule: MatchRule<'static>,
    #[cfg(target_os = "linux")]
    owner_rule: MatchRule<'static>,
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    events: NetworkEventInbox,
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    _registration: InterfaceChangeRegistration,
}

/// Handle that unblocks a [`NativeNetworkMonitor`] waiting for its next event.
#[derive(Clone)]
pub struct NativeNetworkMonitorCancellation {
    cancelled: Arc<AtomicBool>,
    #[cfg(target_os = "linux")]
    messages: Connection,
    #[cfg(target_os = "linux")]
    query_connection: Connection,
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    wake: SyncSender<()>,
}

impl NativeNetworkMonitorCancellation {
    /// Cancels the matching monitor's blocking wait.
    pub fn cancel(self) {
        self.cancelled.store(true, Ordering::Release);
        #[cfg(target_os = "linux")]
        {
            let _ = block_on(self.messages.close());
            let _ = block_on(self.query_connection.close());
        }
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        match self.wake.try_send(()) {
            Ok(()) | Err(TrySendError::Full(()) | TrySendError::Disconnected(())) => {}
        }
    }
}

#[cfg(target_os = "linux")]
async fn dbus_proxy(connection: &Connection) -> Result<Proxy<'_>, zbus::Error> {
    Proxy::new(connection, DBUS_DESTINATION, DBUS_PATH, DBUS_INTERFACE).await
}

#[cfg(target_os = "linux")]
async fn install_match(connection: &Connection, rule: &MatchRule<'_>) -> Result<(), zbus::Error> {
    dbus_proxy(connection)
        .await?
        .call("AddMatch", &(rule.to_string(),))
        .await
}

#[cfg(target_os = "linux")]
async fn network_manager_has_owner(connection: &Connection) -> Result<bool, zbus::Error> {
    dbus_proxy(connection)
        .await?
        .call("NameHasOwner", &(NETWORK_MANAGER_DESTINATION,))
        .await
}

#[cfg(target_os = "linux")]
async fn network_manager_owner(
    connection: &Connection,
) -> Result<Option<String>, NetworkNotificationError> {
    for _ in 0..MAX_OWNER_RECONCILIATION_ATTEMPTS {
        if !network_manager_has_owner(connection)
            .await
            .map_err(NetworkNotificationError::Platform)?
        {
            return Ok(None);
        }
        match dbus_proxy(connection)
            .await
            .map_err(NetworkNotificationError::Platform)?
            .call("GetNameOwner", &(NETWORK_MANAGER_DESTINATION,))
            .await
        {
            Ok(owner) => return Ok(Some(owner)),
            Err(_) => {
                if !network_manager_has_owner(connection)
                    .await
                    .map_err(NetworkNotificationError::Platform)?
                {
                    return Ok(None);
                }
            }
        }
    }
    Err(NetworkNotificationError::OwnerChangedRepeatedly)
}

#[cfg(target_os = "linux")]
async fn read_network_event(
    connection: &Connection,
) -> Result<NetworkEvent, NetworkNotificationError> {
    for _ in 0..MAX_OWNER_RECONCILIATION_ATTEMPTS {
        let Some(owner_before) = network_manager_owner(connection).await? else {
            return Ok(NetworkEvent::Unavailable);
        };
        let proxy = Proxy::new(
            connection,
            NETWORK_MANAGER_DESTINATION,
            NETWORK_MANAGER_PATH,
            NETWORK_MANAGER_INTERFACE,
        )
        .await
        .map_err(NetworkNotificationError::Platform)?;
        let state = proxy.get_property::<u32>(STATE_PROPERTY).await;
        let owner_after = network_manager_owner(connection).await?;
        if owner_after.as_ref() != Some(&owner_before) {
            continue;
        }
        return state
            .map(network_event_from_network_manager_state)
            .map_err(NetworkNotificationError::Platform);
    }
    Err(NetworkNotificationError::OwnerChangedRepeatedly)
}

#[cfg(target_os = "linux")]
fn next_message(messages: &mut MessageStream) -> Option<Result<Message, zbus::Error>> {
    block_on(poll_fn(|cx| {
        futures_core::Stream::poll_next(Pin::new(&mut *messages), cx)
    }))
}

impl NativeNetworkMonitor {
    /// Reports whether this crate implements a native network-event source.
    #[must_use]
    pub const fn availability() -> CapabilityAvailability {
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
        return CapabilityAvailability::Available;

        #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
        CapabilityAvailability::Unavailable
    }

    /// Connects to the native source and reads its current availability.
    ///
    /// Native notifications are registered before the initial state read so a
    /// transition cannot be silently lost during construction.
    ///
    /// # Errors
    ///
    /// Returns an error when the target is unsupported or a native subscription
    /// or state read fails. An absent Linux `NetworkManager` owner is represented
    /// as [`NetworkEvent::Unavailable`].
    pub fn connect() -> Result<Self, NetworkNotificationError> {
        #[cfg(target_os = "linux")]
        {
            block_on(async {
                let connection = connection::Builder::system()
                    .max_queued(MAX_QUEUED_NETWORK_EVENTS)
                    .build()
                    .await
                    .map_err(NetworkNotificationError::Platform)?;
                let messages = MessageStream::from(&connection);
                let state_rule =
                    network_manager_state_rule().map_err(NetworkNotificationError::Platform)?;
                let owner_rule =
                    network_manager_owner_rule().map_err(NetworkNotificationError::Platform)?;
                install_match(&connection, &state_rule)
                    .await
                    .map_err(NetworkNotificationError::Platform)?;
                install_match(&connection, &owner_rule)
                    .await
                    .map_err(NetworkNotificationError::Platform)?;
                let query_connection = Connection::system()
                    .await
                    .map_err(NetworkNotificationError::Platform)?;
                let current = read_network_event(&query_connection).await?;
                let cancelled = Arc::new(AtomicBool::new(false));
                Ok(Self {
                    transitions: NetworkTransitionFilter::new(current),
                    cancellation: NativeNetworkMonitorCancellation {
                        cancelled,
                        messages: Connection::from(&messages),
                        query_connection: query_connection.clone(),
                    },
                    messages,
                    query_connection,
                    state_rule,
                    owner_rule,
                })
            })
        }

        #[cfg(any(target_os = "macos", target_os = "windows"))]
        {
            let (publisher, events, cancellation) = NetworkEventInbox::channel();
            let registration =
                InterfaceChangeRegistration::register(move |change| publisher.deliver(change))
                    .map_err(NetworkNotificationError::Registration)?;
            let current = events.recv_initial(INITIAL_NOTIFICATION_TIMEOUT)?;
            Ok(Self {
                transitions: NetworkTransitionFilter::new(current),
                cancellation,
                events,
                _registration: registration,
            })
        }

        #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
        Err(NetworkNotificationError::UnsupportedPlatform)
    }

    /// Returns the availability observed during construction or the last event.
    #[must_use]
    pub const fn current(&self) -> NetworkEvent {
        self.transitions.current
    }

    /// Returns a handle that can unblock [`Self::next_event`] from another thread.
    #[must_use]
    pub fn cancellation(&self) -> NativeNetworkMonitorCancellation {
        self.cancellation.clone()
    }

    /// Blocks until provider-relevant availability changes.
    ///
    /// On Linux each matching signal triggers a fresh owner/property read. All
    /// native backends suppress duplicate provider-availability states.
    ///
    /// # Errors
    ///
    /// Returns an error when the native stream closes or a native state operation
    /// fails.
    pub fn next_event(&mut self) -> Result<NetworkEvent, NetworkNotificationError> {
        #[cfg(target_os = "linux")]
        loop {
            if self.cancellation.cancelled.load(Ordering::Acquire) {
                return Err(NetworkNotificationError::Cancelled);
            }
            let message = next_message(&mut self.messages);
            if self.cancellation.cancelled.load(Ordering::Acquire) {
                return Err(NetworkNotificationError::Cancelled);
            }
            let message = message
                .ok_or(NetworkNotificationError::StreamClosed)?
                .map_err(NetworkNotificationError::Platform)?;
            if !self
                .state_rule
                .matches(&message)
                .map_err(NetworkNotificationError::Platform)?
                && !self
                    .owner_rule
                    .matches(&message)
                    .map_err(NetworkNotificationError::Platform)?
            {
                continue;
            }
            let current = block_on(read_network_event(&self.query_connection))?;
            if self.cancellation.cancelled.load(Ordering::Acquire) {
                return Err(NetworkNotificationError::Cancelled);
            }
            if let Some(event) = self.transitions.accept(current) {
                return Ok(event);
            }
        }

        #[cfg(any(target_os = "macos", target_os = "windows"))]
        loop {
            let current = self.events.recv()?;
            if let Some(event) = self.transitions.accept(current) {
                return Ok(event);
            }
        }

        #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
        Err(NetworkNotificationError::UnsupportedPlatform)
    }
}

impl fmt::Debug for NativeNetworkMonitor {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("NativeNetworkMonitor")
            .field("availability", &Self::availability())
            .field("current", &self.transitions.current)
            .finish_non_exhaustive()
    }
}

/// Errors returned by native network notification monitoring.
#[derive(Debug)]
pub enum NetworkNotificationError {
    #[cfg(target_os = "linux")]
    Platform(zbus::Error),
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    Registration(RegistrationError),
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    InitialNotificationTimedOut,
    OwnerChangedRepeatedly,
    Cancelled,
    StreamClosed,
    UnsupportedPlatform,
}

impl fmt::Display for NetworkNotificationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            #[cfg(target_os = "linux")]
            Self::Platform(error) => {
                write!(formatter, "native network notification failed: {error}")
            }
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            Self::Registration(error) => error.fmt(formatter),
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            Self::InitialNotificationTimedOut => formatter
                .write_str("native network notification did not deliver its initial state in time"),
            Self::OwnerChangedRepeatedly => formatter
                .write_str("native network notification owner changed repeatedly during sampling"),
            Self::Cancelled => formatter.write_str("native network notification wait cancelled"),
            Self::StreamClosed => formatter.write_str("native network notification stream closed"),
            Self::UnsupportedPlatform => {
                formatter.write_str("native network notifications are unavailable on this platform")
            }
        }
    }
}

impl Error for NetworkNotificationError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            #[cfg(target_os = "linux")]
            Self::Platform(error) => Some(error),
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            Self::Registration(error) => Some(error),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    use super::NetworkEventInbox;
    use super::{
        NativeNetworkMonitor, NetworkEvent, NetworkTransitionFilter,
        network_event_from_network_manager_state,
    };
    use crate::CapabilityAvailability;

    #[test]
    fn only_global_network_manager_state_is_provider_available() {
        for state in [0, 10, 20, 30, 40, 50, 60, 80, u32::MAX] {
            assert_eq!(
                network_event_from_network_manager_state(state),
                NetworkEvent::Unavailable
            );
        }
        assert_eq!(
            network_event_from_network_manager_state(70),
            NetworkEvent::Available
        );
    }

    #[test]
    fn repeated_and_intermediate_states_emit_only_availability_changes() {
        let mut transitions = NetworkTransitionFilter::new(NetworkEvent::Unavailable);
        for state in [0, 40, 50, 60] {
            assert_eq!(
                transitions.accept(network_event_from_network_manager_state(state)),
                None
            );
        }
        assert_eq!(
            transitions.accept(network_event_from_network_manager_state(70)),
            Some(NetworkEvent::Available)
        );
        assert_eq!(
            transitions.accept(network_event_from_network_manager_state(70)),
            None
        );
        assert_eq!(
            transitions.accept(network_event_from_network_manager_state(60)),
            Some(NetworkEvent::Unavailable)
        );
        assert_eq!(
            transitions.accept(network_event_from_network_manager_state(20)),
            None
        );
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    #[test]
    fn mailbox_retains_the_latest_state_under_callback_bursts() {
        use aeris_platform_sys::network::InterfaceChange;

        let (publisher, events, _cancellation) = NetworkEventInbox::channel();
        for _ in 0..64 {
            publisher.deliver(InterfaceChange::Availability(NetworkEvent::Available));
            publisher.deliver(InterfaceChange::Availability(NetworkEvent::Unavailable));
        }
        publisher.deliver(InterfaceChange::Availability(NetworkEvent::Available));
        assert_eq!(
            events.recv().expect("latest network state is retained"),
            NetworkEvent::Available
        );
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    #[test]
    fn a_stopped_source_closes_the_stream_after_its_last_state() {
        use aeris_platform_sys::network::InterfaceChange;

        let (publisher, events, _cancellation) = NetworkEventInbox::channel();
        publisher.deliver(InterfaceChange::Availability(NetworkEvent::Available));
        publisher.deliver(InterfaceChange::Stopped);
        assert_eq!(
            events.recv().expect("the last state is delivered"),
            NetworkEvent::Available
        );
        assert!(matches!(
            events.recv(),
            Err(super::NetworkNotificationError::StreamClosed)
        ));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_match_rule_is_specific_to_network_manager_state_changes() {
        let state_rule = super::network_manager_state_rule().expect("static match rule is valid");
        assert_eq!(
            state_rule.to_string(),
            "type='signal',sender='org.freedesktop.NetworkManager',interface='org.freedesktop.NetworkManager',member='StateChanged',path='/org/freedesktop/NetworkManager'"
        );
        let owner_rule = super::network_manager_owner_rule().expect("static match rule is valid");
        assert_eq!(
            owner_rule.to_string(),
            "type='signal',sender='org.freedesktop.DBus',interface='org.freedesktop.DBus',member='NameOwnerChanged',path='/org/freedesktop/DBus',arg0='org.freedesktop.NetworkManager'"
        );
    }

    #[test]
    fn availability_matches_the_implemented_native_backend() {
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
        assert_eq!(
            NativeNetworkMonitor::availability(),
            CapabilityAvailability::Available
        );
        #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
        assert_eq!(
            NativeNetworkMonitor::availability(),
            CapabilityAvailability::Unavailable
        );
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    #[test]
    fn network_monitor_receives_bounded_initial_state() {
        let monitor =
            NativeNetworkMonitor::connect().expect("native network callback provides its state");
        assert!(matches!(
            monitor.current(),
            NetworkEvent::Available | NetworkEvent::Unavailable
        ));
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    #[test]
    fn network_monitor_cancellation_unblocks_a_waiter() {
        let mut monitor =
            NativeNetworkMonitor::connect().expect("native network callback provides its state");
        let cancellation = monitor.cancellation();
        let waiter = std::thread::spawn(move || monitor.next_event());
        cancellation.cancel();
        assert!(matches!(
            waiter.join().expect("join network monitor waiter"),
            Err(super::NetworkNotificationError::Cancelled)
        ));
    }
}
