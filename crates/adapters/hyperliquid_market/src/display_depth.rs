use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, SyncSender, TrySendError},
    },
    time::Duration,
};
use web_time::{Instant, SystemTime, UNIX_EPOCH};

use aeris_market_data::DepthSnapshot;
use aeris_platform_runtime::{MarketSocket, MarketSocketEvent};

use crate::{
    HYPERLIQUID_WS_URL, WsClientEvent, build_aggregated_l2_subscription, build_ping,
    build_unsubscribe, decode_book_snapshot, parse_ws_frame,
};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
pub const WORKER_NAME: &str = "aeris-hyperliquid-display-depth";
const READ_TIMEOUT: Duration = Duration::from_millis(20);
const PING_INTERVAL: Duration = Duration::from_secs(20);
const MESSAGE_SILENCE_TIMEOUT: Duration = Duration::from_secs(45);
const IDLE_POLL_INTERVAL: Duration = Duration::from_secs(1);
const MAXIMUM_DECODE_FAILURES_PER_CONNECTION: u32 = 100;
const INITIAL_RECONNECT_DELAY: Duration = Duration::from_millis(250);
const MAXIMUM_RECONNECT_DELAY: Duration = Duration::from_secs(30);
const HEALTHY_RESET_DURATION: Duration = Duration::from_secs(30);

/// `FlowSurface`'s 50x BTC-style ladder uses four significant figures upstream
/// for markets whose prices have at most five integer digits, then performs
/// the final side-aware 50x grouping in the ladder itself.
const DISPLAY_N_SIG_FIGS: u8 = 4;

/// One demanded instrument with the mapping the Hyperliquid workers need to decode it.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct HyperliquidInstrumentDemand {
    /// Exact wire `coin` for info/WebSocket calls.
    pub wire_coin: String,
    /// Stable engine instrument identity.
    pub instrument_id: String,
    /// Catalog entitlement revision.
    pub entitlement_id: String,
    /// Fixed-point scales from the install.
    pub price_scale: u8,
    /// Fixed-point scales from the install.
    pub quantity_scale: u8,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct HyperliquidDisplayBookDemand {
    pub instrument: HyperliquidInstrumentDemand,
    pub provider_generation: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HyperliquidDisplayDepthDemand {
    pub books: Vec<HyperliquidDisplayBookDemand>,
}

pub enum HyperliquidDisplayDepthControl {
    Subscribe(HyperliquidDisplayDepthDemand),
    Stop,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HyperliquidDisplayBookSnapshot {
    pub provider_generation: u64,
    pub display_generation: u64,
    pub snapshot: DepthSnapshot,
}

pub enum HyperliquidDisplayDepthEvent {
    Reset { display_generation: u64 },
    Snapshot(HyperliquidDisplayBookSnapshot),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SessionExit {
    Reconnect,
    Parked,
    Closed,
}

struct ReconnectBackoff {
    attempt: u32,
    rng: u64,
}

impl ReconnectBackoff {
    const fn new(seed: u64) -> Self {
        Self {
            attempt: 0,
            rng: if seed == 0 { 0x4445_5054 } else { seed },
        }
    }

    const fn reset(&mut self) {
        self.attempt = 0;
    }

    fn healthy_for(&mut self, started: Instant) {
        if started.elapsed() >= HEALTHY_RESET_DURATION {
            self.reset();
        }
    }

    fn next_delay(&mut self) -> Duration {
        let shift = self.attempt.min(10);
        let base_ms = u64::try_from(INITIAL_RECONNECT_DELAY.as_millis())
            .unwrap_or(250)
            .saturating_mul(1u64 << shift);
        let max_ms = u64::try_from(MAXIMUM_RECONNECT_DELAY.as_millis()).unwrap_or(30_000);
        let capped_ms = base_ms.min(max_ms);
        self.attempt = self.attempt.saturating_add(1);
        let jitter_range = (capped_ms / 4).max(1);
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        let jitter = self.rng % jitter_range;
        Duration::from_millis(capped_ms.saturating_add(jitter).min(max_ms))
    }
}

struct SessionState {
    pending: BTreeMap<String, HyperliquidDisplayBookSnapshot>,
    last_published: Option<String>,
    pending_ping: Option<Instant>,
    active: BTreeMap<String, String>,
    instruments: BTreeMap<String, HyperliquidDisplayBookDemand>,
    /// One counter for every coin, so a coin unsubscribed and subscribed again within a
    /// session keeps rising past the book the coordinator already holds for it.
    next_sequence: u64,
    decode_failures: u32,
    last_inbound: Instant,
    last_ping: Instant,
}

pub fn run(
    controls: &Receiver<HyperliquidDisplayDepthControl>,
    events: &SyncSender<HyperliquidDisplayDepthEvent>,
    stop: &Arc<AtomicBool>,
    wake: &(dyn Fn() + Send + Sync),
    _reconnect_delay: Duration,
) {
    let mut backoff = ReconnectBackoff::new(0x4445_5054);
    let mut demand = HyperliquidDisplayDepthDemand::default();
    let mut display_generation = 0u64;
    loop {
        if stop.load(Ordering::Acquire) {
            return;
        }
        drain_idle_controls(controls, &mut demand);
        if demand.books.is_empty() {
            match controls.recv_timeout(IDLE_POLL_INTERVAL) {
                Ok(HyperliquidDisplayDepthControl::Subscribe(next)) => demand = next,
                // An idle stop parks the worker; the thread stays alive so a
                // later demand still finds it. Only runtime shutdown or a
                // coordinator-less control channel may end the worker.
                Ok(HyperliquidDisplayDepthControl::Stop)
                | Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return,
            }
            continue;
        }

        // Book sequences restart with every socket session, parked or reconnected, so each
        // session publishes under a newer generation and the coordinator replaces any book
        // an earlier session left behind instead of rejecting the restarted sequences as old.
        display_generation = display_generation.saturating_add(1);
        if emit(
            events,
            HyperliquidDisplayDepthEvent::Reset { display_generation },
            stop,
            wake,
        ) {
            return;
        }
        let started = Instant::now();
        if let Ok((mut socket, _shutdown)) =
            MarketSocket::connect(HYPERLIQUID_WS_URL, CONNECT_TIMEOUT, stop)
        {
            match run_session(
                &mut socket,
                display_generation,
                &mut demand,
                controls,
                stop,
                &DisplayOutput { events, wake },
            ) {
                SessionExit::Closed => return,
                SessionExit::Parked => {
                    backoff.reset();
                    continue;
                }
                SessionExit::Reconnect => {
                    backoff.healthy_for(started);
                }
            }
        }
        if stop.load(Ordering::Acquire) {
            return;
        }
        let delay = backoff.next_delay();
        sleep_cancellable(delay, stop);
    }
}

fn drain_idle_controls(
    controls: &Receiver<HyperliquidDisplayDepthControl>,
    demand: &mut HyperliquidDisplayDepthDemand,
) {
    while let Ok(control) = controls.try_recv() {
        match control {
            HyperliquidDisplayDepthControl::Subscribe(next) => *demand = next,
            HyperliquidDisplayDepthControl::Stop => demand.books.clear(),
        }
    }
}

struct DisplayOutput<'a> {
    events: &'a SyncSender<HyperliquidDisplayDepthEvent>,
    wake: &'a (dyn Fn() + Send + Sync),
}

impl SessionState {
    fn new() -> Self {
        let started = Instant::now();
        Self {
            pending: BTreeMap::new(),
            last_published: None,
            pending_ping: None,
            active: BTreeMap::new(),
            instruments: BTreeMap::new(),
            next_sequence: 1,
            decode_failures: 0,
            last_inbound: started,
            last_ping: started.checked_sub(PING_INTERVAL).unwrap_or(started),
        }
    }
}

fn run_session(
    socket: &mut MarketSocket,
    display_generation: u64,
    demand: &mut HyperliquidDisplayDepthDemand,
    controls: &Receiver<HyperliquidDisplayDepthControl>,
    stop: &Arc<AtomicBool>,
    output: &DisplayOutput<'_>,
) -> SessionExit {
    let mut state = SessionState::new();
    if reconcile_subscriptions(socket, demand, &mut state).is_err() {
        return SessionExit::Reconnect;
    }
    loop {
        if stop.load(Ordering::Acquire) {
            socket.close();
            return SessionExit::Closed;
        }
        let (changed, stopped) = drain_session_controls(controls, demand);
        if stopped || demand.books.is_empty() {
            socket.close();
            return SessionExit::Parked;
        }
        if changed && reconcile_subscriptions(socket, demand, &mut state).is_err() {
            return SessionExit::Reconnect;
        }
        if flush_pending(
            &mut state.pending,
            &mut state.last_published,
            output.events,
            output.wake,
        )
        .is_err()
        {
            return SessionExit::Closed;
        }
        let now = Instant::now();
        if now.saturating_duration_since(state.last_inbound) >= MESSAGE_SILENCE_TIMEOUT
            || state
                .pending_ping
                .is_some_and(|sent| now.saturating_duration_since(sent) >= PING_INTERVAL)
        {
            return SessionExit::Reconnect;
        }
        if now.saturating_duration_since(state.last_ping) >= PING_INTERVAL {
            if socket.send_text(&build_ping()).is_err() {
                return SessionExit::Reconnect;
            }
            state.last_ping = now;
            state.pending_ping = Some(now);
        }
        match socket.read_event(now + READ_TIMEOUT) {
            Ok(MarketSocketEvent::Text(text)) => {
                state.last_inbound = Instant::now();
                if handle_frame(&text, display_generation, &mut state).is_err() {
                    state.decode_failures = state.decode_failures.saturating_add(1);
                    if state.decode_failures >= MAXIMUM_DECODE_FAILURES_PER_CONNECTION {
                        return SessionExit::Reconnect;
                    }
                }
            }
            Ok(MarketSocketEvent::Pong) => state.last_inbound = Instant::now(),
            Err(error) if error.is_read_timeout() => {}
            Err(_) => return SessionExit::Reconnect,
        }
    }
}

fn drain_session_controls(
    controls: &Receiver<HyperliquidDisplayDepthControl>,
    demand: &mut HyperliquidDisplayDepthDemand,
) -> (bool, bool) {
    let mut changed = false;
    let mut stopped = false;
    while let Ok(control) = controls.try_recv() {
        match control {
            HyperliquidDisplayDepthControl::Subscribe(next) => {
                changed |= *demand != next;
                *demand = next;
            }
            HyperliquidDisplayDepthControl::Stop => stopped = true,
        }
    }
    (changed, stopped)
}

fn reconcile_subscriptions(
    socket: &mut MarketSocket,
    demand: &HyperliquidDisplayDepthDemand,
    state: &mut SessionState,
) -> Result<(), ()> {
    let mut desired = BTreeMap::new();
    let mut instruments = BTreeMap::new();
    for book in &demand.books {
        let coin = book.instrument.wire_coin.clone();
        if let Some(existing) = instruments.get(&coin)
            && existing != book
        {
            return Err(());
        }
        instruments.insert(coin.clone(), book.clone());
        desired.insert(
            coin.clone(),
            build_aggregated_l2_subscription(&coin, DISPLAY_N_SIG_FIGS, None).map_err(|_| ())?,
        );
    }
    let removed = state
        .active
        .keys()
        .filter(|coin| !desired.contains_key(*coin))
        .cloned()
        .collect::<Vec<_>>();
    for coin in removed {
        if let Some(frame) = state.active.remove(&coin)
            && let Ok(raw) = serde_json::from_str::<serde_json::Value>(&frame)
            && let Some(subscription) = raw.get("subscription")
        {
            socket
                .send_text(&build_unsubscribe(subscription))
                .map_err(|_| ())?;
        }
    }
    for (coin, frame) in &desired {
        if !state.active.contains_key(coin) {
            socket.send_text(frame).map_err(|_| ())?;
            state.active.insert(coin.clone(), frame.clone());
        }
    }
    state
        .pending
        .retain(|coin, _| instruments.contains_key(coin));
    state.instruments = instruments;
    Ok(())
}

fn handle_frame(text: &str, display_generation: u64, state: &mut SessionState) -> Result<(), ()> {
    match parse_ws_frame(text).map_err(|_| ())? {
        WsClientEvent::Book { coin, book } => {
            let mapping = state.instruments.get(&coin).ok_or(())?;
            let sequence = state.next_sequence;
            let decoded = decode_book_snapshot(
                &book,
                &coin,
                crate::MarketIdentity {
                    instrument_id: &mapping.instrument.instrument_id,
                    entitlement_id: &mapping.instrument.entitlement_id,
                },
                mapping.provider_generation,
                sequence,
                unix_nanos_now(),
            )
            .map_err(|_| ())?;
            state.next_sequence = sequence.checked_add(1).ok_or(())?;
            state.pending.insert(
                coin,
                HyperliquidDisplayBookSnapshot {
                    provider_generation: mapping.provider_generation,
                    display_generation,
                    snapshot: decoded.snapshot,
                },
            );
            Ok(())
        }
        WsClientEvent::Pong => {
            state.pending_ping = None;
            Ok(())
        }
        _ => Ok(()),
    }
}

fn flush_pending(
    pending: &mut BTreeMap<String, HyperliquidDisplayBookSnapshot>,
    last_published: &mut Option<String>,
    events: &SyncSender<HyperliquidDisplayDepthEvent>,
    wake: &(dyn Fn() + Send + Sync),
) -> Result<(), ()> {
    while let Some(coin) = next_pending_coin(pending, last_published.as_deref()) {
        let Some(snapshot) = pending.remove(&coin) else {
            break;
        };
        match events.try_send(HyperliquidDisplayDepthEvent::Snapshot(snapshot)) {
            Ok(()) => {
                *last_published = Some(coin);
                wake();
            }
            Err(TrySendError::Full(HyperliquidDisplayDepthEvent::Snapshot(snapshot))) => {
                pending.insert(coin, snapshot);
                break;
            }
            Err(_) => return Err(()),
        }
    }
    Ok(())
}

fn emit(
    events: &SyncSender<HyperliquidDisplayDepthEvent>,
    event: HyperliquidDisplayDepthEvent,
    stop: &AtomicBool,
    wake: &(dyn Fn() + Send + Sync),
) -> bool {
    if stop.load(Ordering::Acquire) {
        return true;
    }
    match events.try_send(event) {
        Ok(()) => {
            wake();
            false
        }
        Err(TrySendError::Disconnected(_)) => true,
        // A snapshot carries the reset generation when this control is coalesced.
        Err(TrySendError::Full(_)) => false,
    }
}

fn sleep_cancellable(delay: Duration, stop: &AtomicBool) {
    let deadline = Instant::now() + delay;
    while Instant::now() < deadline && !stop.load(Ordering::Acquire) {
        std::thread::sleep(
            Duration::from_millis(50).min(deadline.saturating_duration_since(Instant::now())),
        );
    }
}

fn unix_nanos_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| i64::try_from(duration.as_nanos()).ok())
        .unwrap_or(i64::MAX)
}

// Resume after the last successful publication so a busy alphabetically first
// instrument cannot starve another instrument when the queue has one free slot.
fn next_pending_coin<T>(pending: &BTreeMap<String, T>, last: Option<&str>) -> Option<String> {
    last.and_then(|last| pending.keys().find(|coin| coin.as_str() > last))
        .or_else(|| pending.keys().next())
        .cloned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::sync_channel;

    #[test]
    fn idle_stop_parks_the_worker_instead_of_ending_it() {
        let stop = Arc::new(AtomicBool::new(false));
        let (events, _events_received) = sync_channel(8);
        // A zero-capacity channel acknowledges each control when the worker
        // receives it, instead of guessing from a sleep under parallel load.
        let (controls, control_receiver) = sync_channel(0);
        let worker_stop = Arc::clone(&stop);
        let worker = std::thread::Builder::new()
            .name("display-depth-idle-test".to_string())
            .spawn(move || {
                run(
                    &control_receiver,
                    &events,
                    &worker_stop,
                    &|| {},
                    Duration::ZERO,
                );
            })
            .expect("worker spawns");
        // Even when the first control is drained on startup, a later one
        // reaches the parked receive. Both must leave that receive alive.
        for _ in 0..3 {
            controls
                .send(HyperliquidDisplayDepthControl::Stop)
                .expect("worker stays alive across idle stops");
        }
        stop.store(true, Ordering::Release);
        worker.join().expect("worker exits cleanly");
    }

    #[test]
    fn pending_books_rotate_past_continuously_updated_first_instrument() {
        let pending = BTreeMap::from([("BTC".into(), 1u8), ("ETH".into(), 2u8)]);
        assert_eq!(next_pending_coin(&pending, None).as_deref(), Some("BTC"));
        assert_eq!(
            next_pending_coin(&pending, Some("BTC")).as_deref(),
            Some("ETH")
        );
        assert_eq!(
            next_pending_coin(&pending, Some("ETH")).as_deref(),
            Some("BTC")
        );
    }
}
