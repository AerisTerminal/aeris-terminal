//! Change-driven, bounded publication of the trading working set (M5.11).
//!
//! `TradingService::subscribe` registers one of at most [`MAXIMUM_SUBSCRIPTIONS`] subscribers.
//! Every revision-changing owner step publishes a [`TradingEvent`] carrying the exact current
//! [`WorkingSet`]; quote-only mark changes are coalesced to at most one publication per
//! [`MARK_PUBLICATION_INTERVAL`], with a trailing flush so the last publication always carries
//! the latest marks. A subscriber that never drains holds at most
//! [`SUBSCRIPTION_QUEUE_CAPACITY`] events; the oldest are dropped and the next receive reports
//! `lagged = true` with a freshly resynchronized working set.

use crate::service::Command;
use crate::{
    BracketView, GroupKind, OrderGroup, PlannedLeg, PositionPnl, PositionProtection,
    ProtectionRole, ProtectionView, RecoveryNotice, RiskLock, RiskMeter, RiskProfile, SessionPlan,
    TradeCopierConfig, TradeCopyDispatch, TradeRoundTrip, TradingInstrument, VenueNotice,
};
use aeris_instruments::InstrumentId;
use aeris_trading::market::{FeedReason, FeedState};
use aeris_trading::{
    AccountPnl, Fill, Order, OrderEvent, OrderId, Position, TradingAccount, TradingAccountId,
};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::Duration;

/// At most this many subscriptions are open at once; a further `subscribe()` is refused.
pub const MAXIMUM_SUBSCRIPTIONS: usize = 8;
/// A lagging subscriber's queue holds at most this many events; the oldest are dropped.
pub const SUBSCRIPTION_QUEUE_CAPACITY: usize = 1_024;
/// Quote-only mark publications are coalesced to at most one per this interval.
pub const MARK_PUBLICATION_INTERVAL: Duration = Duration::from_millis(100);
/// The working set carries at most this many of the newest fills, never deeper history.
pub const WORKING_SET_FILL_LIMIT: usize = 500;
/// The working set carries only the newest order events; older events remain in history.
pub const WORKING_SET_EVENT_LIMIT: usize = 500;
/// Round trips are reconstructed from at most this many recent fills, plus open positions.
pub const WORKING_SET_ROUND_TRIP_FILL_LIMIT: usize = WORKING_SET_FILL_LIMIT;

/// The current trading working set: open orders (including inactive held legs), active
/// groups, open positions and bounded recent event, fill and round-trip windows, plus
/// the account, risk and protection projections a client needs to render. Older order
/// history is served by `TradingService::history`, not by this publication.
#[derive(Clone, Debug, PartialEq)]
pub struct WorkingSet {
    /// The owner revision this working set reflects; equal revisions are identical views.
    pub revision: u64,
    pub accounts: Vec<TradingAccount>,
    /// Registered terms for open orders, positions, the fills window, current ticket
    /// interests, workflows and recent copy dispatches, so a closed position's recent fills
    /// still name their instrument.
    pub instruments: Vec<TradingInstrument>,
    pub orders: Vec<Order>,
    /// The newest events, newest first, as in the snapshot window.
    pub order_events: Vec<OrderEvent>,
    /// Feed readiness for each open order, derived from the owner's verified routes and feed.
    pub order_feed_states: Vec<OrderFeedStatus>,
    pub order_groups: Vec<OrderGroup>,
    pub positions: Vec<Position>,
    /// The newest fills, oldest first within the window.
    pub fills: Vec<Fill>,
    /// Recent executions and open trades, newest activity first.
    pub round_trips: Vec<TradeRoundTrip>,
    pub connected_broker_accounts: BTreeSet<TradingAccountId>,
    pub broker_venue_status: aeris_trading::venue::BrokerVenueStatus,
    pub broker_account_metadata:
        BTreeMap<TradingAccountId, aeris_trading::venue::BrokerAccountMetadata>,
    pub position_pnl: Vec<PositionPnl>,
    pub account_pnl: Vec<AccountPnl>,
    pub risk_profiles: Vec<RiskProfile>,
    pub risk_meters: Vec<RiskMeter>,
    pub risk_locks: Vec<RiskLock>,
    pub session_plans: Vec<SessionPlan>,
    /// Active brackets and their still-pending legs; completed groups are history.
    pub managed_brackets: Vec<BracketView>,
    pub planned_legs: Vec<PlannedLeg>,
    /// Open standalone protective orders; group-owned bracket roles are in `managed_brackets`.
    pub protective_orders: Vec<ProtectionView>,
    pub market_observation_error: Option<String>,
    /// Startup repairs the running process performed, published until they are acknowledged.
    pub recovery_notices: Vec<RecoveryNotice>,
    /// The newest broker venue notices, oldest first.
    pub venue_notices: Vec<VenueNotice>,
    /// Every user-managed order template, by identity; at most
    /// [`crate::MAXIMUM_ORDER_TEMPLATES`].
    pub order_templates: Vec<crate::OrderTemplate>,
    /// Every saved trade copier, one per source account, enabled or not.
    pub trade_copiers: Vec<TradeCopierConfig>,
    /// The newest copy dispatches of this process, oldest first; at most
    /// [`crate::MAXIMUM_COPY_DISPATCHES`].
    pub copy_dispatches: Vec<TradeCopyDispatch>,
}

struct WorkingGroupViews {
    groups: Vec<OrderGroup>,
    brackets: Vec<BracketView>,
    planned_legs: Vec<PlannedLeg>,
    protections: Vec<ProtectionView>,
}

impl WorkingSet {
    /// The active group or standalone protection role of a currently visible order.
    #[must_use]
    pub fn protective_role(
        &self,
        client_order_id: &aeris_trading::ClientOrderId,
    ) -> Option<ProtectionRole> {
        crate::core::protective_role(
            &self.managed_brackets,
            &self.protective_orders,
            client_order_id,
        )
    }

    /// The first-triggering stop and target for an open account position.
    #[must_use]
    pub fn position_protection(
        &self,
        account_id: &TradingAccountId,
        instrument_id: &InstrumentId,
    ) -> PositionProtection {
        crate::core::position_protection(
            &self.orders,
            &self.managed_brackets,
            &self.protective_orders,
            account_id,
            instrument_id,
        )
    }
}

/// A per-order feed projection; never an independent feed or route authority.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OrderFeedStatus {
    pub order_id: OrderId,
    pub state: FeedState,
}

impl OrderFeedStatus {
    /// Human-readable diagnostic for a migrated order that cannot yet execute.
    #[must_use]
    pub fn message(&self) -> Option<&'static str> {
        match self.state {
            FeedState::Unavailable {
                reason: FeedReason::RouteUnknown,
            } => Some("feed unavailable (route unknown)"),
            _ => None,
        }
    }
}

/// What changed to produce a publication.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TradingEventCause {
    /// The first event of a subscription: the complete working set at subscribe time.
    Snapshot,
    /// A client command changed the working set.
    Command,
    /// A market observation changed orders, fills or positions durably.
    Market,
    /// Quote-only marks changed unrealized P&L; coalesced to [`MARK_PUBLICATION_INTERVAL`].
    Mark,
    /// The owner timer changed the working set (expiry, rollover, retention).
    Timer,
    /// A lagging subscriber was resynchronized; carries the exact current working set.
    Resync,
}

/// One typed publication. Every event carries the exact full working set at its revision, so
/// applying events in any order converges on the newest revision.
#[derive(Clone, Debug, PartialEq)]
pub struct TradingEvent {
    pub revision: u64,
    pub cause: TradingEventCause,
    pub working_set: Box<WorkingSet>,
}

/// The outcome of receiving from a [`TradingSubscription`].
#[derive(Clone, Debug, PartialEq)]
pub struct SubscriptionUpdate {
    /// True when the queue overflowed since the last receive; `event` is a fresh resync with
    /// the exact current working set.
    pub lagged: bool,
    pub event: TradingEvent,
}

/// The owner-side queue of one subscriber: bounded, drop-oldest, with a lag flag.
#[derive(Debug, Default)]
pub(crate) struct SubscriberQueue {
    events: VecDeque<TradingEvent>,
    overflowed: bool,
}

/// The shared slot the owner pushes to and the subscriber receives from.
#[derive(Debug, Default)]
pub(crate) struct SubscriberSlot {
    queue: Mutex<SubscriberQueue>,
    available: Condvar,
}

impl SubscriberSlot {
    pub(crate) fn push(&self, event: TradingEvent) {
        let mut queue = self.queue.lock().expect("subscriber queue");
        while queue.events.len() >= SUBSCRIPTION_QUEUE_CAPACITY {
            queue.events.pop_front();
            queue.overflowed = true;
        }
        queue.events.push_back(event);
        drop(queue);
        self.available.notify_one();
    }

    /// True once only the owner holds this slot; the subscriber handle was dropped without
    /// its unsubscribe command reaching the owner.
    pub(crate) fn is_orphaned(slot: &Arc<Self>) -> bool {
        Arc::strong_count(slot) == 1
    }
}

/// One change-driven view of the trading working set. Drop to unsubscribe.
///
/// Receives are non-blocking or time-bounded; the owner thread never blocks on a subscriber.
pub struct TradingSubscription {
    pub(crate) id: u64,
    pub(crate) slot: Arc<SubscriberSlot>,
    pub(crate) commands: Weak<SyncSender<Command>>,
    pub(crate) stopping: Arc<AtomicBool>,
}

impl TradingSubscription {
    /// Returns the next update without waiting, or `None` when no publication is pending.
    ///
    /// # Panics
    /// Panics when the subscriber queue mutex is poisoned by a panicking publisher.
    #[must_use]
    pub fn try_recv(&self) -> Option<SubscriptionUpdate> {
        let mut queue = self.slot.queue.lock().expect("subscriber queue");
        if queue.events.is_empty() && !queue.overflowed {
            return None;
        }
        if std::mem::take(&mut queue.overflowed) {
            drop(queue);
            return self.resync();
        }
        let event = queue.events.pop_front()?;
        drop(queue);
        Some(SubscriptionUpdate {
            lagged: false,
            event,
        })
    }

    /// Waits up to `timeout` for the next update.
    ///
    /// # Panics
    /// Panics when the subscriber queue mutex is poisoned by a panicking publisher.
    #[must_use]
    pub fn recv_timeout(&self, timeout: Duration) -> Option<SubscriptionUpdate> {
        let mut queue = self.slot.queue.lock().expect("subscriber queue");
        if queue.events.is_empty() && !queue.overflowed {
            let (locked, _) = self
                .slot
                .available
                .wait_timeout(queue, timeout)
                .expect("subscriber queue");
            queue = locked;
        }
        if std::mem::take(&mut queue.overflowed) {
            drop(queue);
            return self.resync();
        }
        let event = queue.events.pop_front()?;
        drop(queue);
        Some(SubscriptionUpdate {
            lagged: false,
            event,
        })
    }

    /// Fetches a fresh working set from the owner after the queue overflowed. When the owner
    /// is gone, the newest queued event stands in so the subscriber still converges.
    fn resync(&self) -> Option<SubscriptionUpdate> {
        if !self.stopping.load(Ordering::Acquire)
            && let Some(commands) = self.commands.upgrade()
        {
            let (reply_tx, reply_rx) = std::sync::mpsc::sync_channel(1);
            match commands.try_send(Command::WorkingSet(reply_tx)) {
                Ok(()) => {
                    if let Ok(Ok(working_set)) = reply_rx.recv_timeout(Duration::from_secs(5)) {
                        let revision = working_set.revision;
                        // Queued events at or below the resync revision are stale working sets;
                        // only a step that landed after the resync is still worth receiving.
                        {
                            let mut queue = self.slot.queue.lock().expect("subscriber queue");
                            queue.events.retain(|event| event.revision > revision);
                            // The resync update itself carries the lag signal.
                            queue.overflowed = false;
                        }
                        return Some(SubscriptionUpdate {
                            lagged: true,
                            event: TradingEvent {
                                revision,
                                cause: TradingEventCause::Resync,
                                working_set: Box::new(working_set),
                            },
                        });
                    }
                }
                Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => {}
            }
        }
        let mut queue = self.slot.queue.lock().expect("subscriber queue");
        let event = queue.events.pop_back()?;
        queue.events.clear();
        drop(queue);
        Some(SubscriptionUpdate {
            lagged: true,
            event,
        })
    }
}

impl Drop for TradingSubscription {
    fn drop(&mut self) {
        if self.stopping.load(Ordering::Acquire) {
            return;
        }
        // Best effort: when the bounded command queue is full the owner prunes this slot as
        // orphaned on its next publication instead.
        if let Some(commands) = self.commands.upgrade() {
            let _ = commands.try_send(Command::Unsubscribe(self.id));
        }
    }
}

impl std::fmt::Debug for TradingSubscription {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("TradingSubscription")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

/// Owner-side publication bookkeeping.
#[derive(Debug, Default)]
pub(crate) struct PublicationState {
    /// The revision the last publication carried; the owner publishes when state moves past it.
    published_revision: u64,
    /// The mark stamp the last publication carried.
    published_mark_revision: u64,
    /// True when an in-memory working-set field (such as broker venue status or live day P&L)
    /// changed without a SQLite revision write and must be published immediately.
    dirty_working_set: bool,
    last_mark_publish: Option<Duration>,
    pending_marks: bool,
    mark_flush_at: Option<Duration>,
}

impl crate::TradingCore {
    /// Registers one subscriber, refusing beyond [`MAXIMUM_SUBSCRIPTIONS`]. The first queued
    /// event is the complete working set at subscribe time.
    pub(crate) fn subscribe(&mut self) -> Result<(u64, Arc<SubscriberSlot>), String> {
        self.prune_orphaned_subscribers();
        if self.subscribers.len() >= MAXIMUM_SUBSCRIPTIONS {
            return Err(format!(
                "trading subscription limit of {MAXIMUM_SUBSCRIPTIONS} reached"
            ));
        }
        let id = self.next_subscriber_id;
        self.next_subscriber_id += 1;
        let slot = Arc::new(SubscriberSlot::default());
        slot.push(self.event(TradingEventCause::Snapshot)?);
        self.subscribers.insert(id, Arc::clone(&slot));
        // The join is current: later changes compare against the published stamps.
        self.publication.published_revision = self.state.revision;
        self.publication.published_mark_revision = self.mark_revision;
        self.publication.dirty_working_set = false;
        Ok((id, slot))
    }

    pub(crate) const fn mark_working_set_dirty(&mut self) {
        self.publication.dirty_working_set = true;
    }

    pub(crate) fn unsubscribe(&mut self, id: u64) {
        self.subscribers.remove(&id);
    }

    /// Publishes after one owner step when it changed the working set. Revision-changing steps
    /// publish immediately; quote-only mark changes coalesce to [`MARK_PUBLICATION_INTERVAL`]
    /// with a trailing flush, so an idle runtime publishes nothing.
    pub(crate) fn publish_changes(&mut self, cause: TradingEventCause) {
        self.prune_orphaned_subscribers();
        if self.subscribers.is_empty() {
            return;
        }
        let now = self.clock.monotonic();
        if self.state.revision != self.publication.published_revision
            || self.publication.dirty_working_set
        {
            self.publish(cause);
            return;
        }
        if self.publication.pending_marks
            && self
                .publication
                .mark_flush_at
                .is_some_and(|deadline| now >= deadline)
        {
            self.publish(TradingEventCause::Mark);
            return;
        }
        if self.mark_revision == self.publication.published_mark_revision {
            return;
        }
        match self.publication.last_mark_publish {
            Some(last) if now < last + MARK_PUBLICATION_INTERVAL => {
                self.publication.pending_marks = true;
                self.publication.mark_flush_at = Some(last + MARK_PUBLICATION_INTERVAL);
            }
            _ => self.publish(TradingEventCause::Mark),
        }
    }

    /// The monotonic deadline at which coalesced marks must flush, when one is pending. The
    /// owner wait includes it so the trailing publication is not delayed by an idle queue.
    pub(crate) fn next_publication_flush(&self) -> Option<Duration> {
        if self.publication.pending_marks {
            self.publication.mark_flush_at
        } else {
            None
        }
    }

    /// The exact current working set for a lagged subscriber's resync.
    pub(crate) fn current_working_set(&self) -> Result<WorkingSet, String> {
        self.working_set()
    }

    fn publish(&mut self, cause: TradingEventCause) {
        let event = match self.event(cause) {
            Ok(event) => event,
            Err(error) => {
                aeris_observability::diagnostic!("trading publication failed: {error}");
                return;
            }
        };
        for slot in self.subscribers.values() {
            slot.push(event.clone());
        }
        let now = self.clock.monotonic();
        self.publication.published_revision = self.state.revision;
        self.publication.published_mark_revision = self.mark_revision;
        self.publication.dirty_working_set = false;
        // Every publication carries the latest marks, so any of them restarts the window.
        self.publication.last_mark_publish = Some(now);
        self.publication.pending_marks = false;
        self.publication.mark_flush_at = None;
    }

    fn event(&self, cause: TradingEventCause) -> Result<TradingEvent, String> {
        Ok(TradingEvent {
            revision: self.state.revision,
            cause,
            working_set: Box::new(self.working_set()?),
        })
    }

    fn working_instruments(
        &self,
        orders: &[Order],
        positions: &[Position],
        fills: &[Fill],
    ) -> Vec<TradingInstrument> {
        let instrument_ids = orders
            .iter()
            .map(|order| &order.instrument_id)
            .chain(positions.iter().map(|position| &position.instrument_id))
            .chain(fills.iter().map(|fill| &fill.instrument_id))
            .chain(self.ticket_interest.keys())
            .chain(
                self.copy_dispatches
                    .iter()
                    .map(|dispatch| &dispatch.instrument_id),
            )
            .collect::<BTreeSet<&InstrumentId>>();
        instrument_ids
            .into_iter()
            .filter_map(|id| self.state.instruments.get(id).cloned())
            .collect()
    }
    fn order_feed_states(&self, orders: &[Order]) -> Vec<OrderFeedStatus> {
        orders
            .iter()
            .map(|order| OrderFeedStatus {
                order_id: order.id.clone(),
                state: self
                    .quote_book
                    .feed_state(&order.instrument_id, &self.state.market_routes),
            })
            .collect()
    }
    fn recent_fills(&self) -> Vec<Fill> {
        let start = self
            .state
            .fills
            .len()
            .saturating_sub(WORKING_SET_FILL_LIMIT);
        self.state.fills.range(start..).cloned().collect()
    }
    /// Builds the working set from the open-order index, active groups, open positions and the
    /// newest fills window only; its cost is independent of the durable history depth.
    fn working_set(&self) -> Result<WorkingSet, String> {
        let fills = self.recent_fills();
        let orders = self.state.orders.open_orders().cloned().collect::<Vec<_>>();
        let positions = self
            .state
            .positions
            .values()
            .filter(|position| position.net_quantity.units() != 0)
            .cloned()
            .collect::<Vec<_>>();
        let WorkingGroupViews {
            groups: order_groups,
            brackets: managed_brackets,
            planned_legs,
            protections: protective_orders,
        } = self.working_set_group_views()?;
        Ok(WorkingSet {
            revision: self.state.revision,
            accounts: self.state.accounts.values().cloned().collect(),
            instruments: self.working_instruments(&orders, &positions, &fills),
            order_feed_states: self.order_feed_states(&orders),
            orders,
            order_events: self
                .state
                .order_events
                .iter()
                .rev()
                .take(WORKING_SET_EVENT_LIMIT)
                .cloned()
                .collect(),
            order_groups,
            positions,
            fills,
            round_trips: crate::round_trip::project_round_trips(
                self.state
                    .fills
                    .iter()
                    .rev()
                    .take(WORKING_SET_ROUND_TRIP_FILL_LIMIT),
                &self.state.positions,
                &self.state.fill_accounting,
                &self.state.trade_cycles,
            )?,
            connected_broker_accounts: self.connected_broker_accounts.clone(),
            broker_venue_status: self.broker_venue_status.clone(),
            broker_account_metadata: self.broker_account_metadata.clone(),
            position_pnl: self.position_pnl()?,
            account_pnl: self.account_pnl()?,
            risk_profiles: self.state.risk_profiles.values().cloned().collect(),
            risk_meters: self.risk_meters()?,
            risk_locks: self.projected_risk_locks(),
            session_plans: self.state.session_plans.values().cloned().collect(),
            managed_brackets,
            planned_legs,
            protective_orders,
            market_observation_error: self.market_observation_error.clone(),
            recovery_notices: self.recovery_notices.clone(),
            venue_notices: self.broker_sync.notices(),
            order_templates: self.state.order_templates.values().cloned().collect(),
            trade_copiers: self.state.trade_copiers.values().cloned().collect(),
            copy_dispatches: self.copy_dispatches.iter().cloned().collect(),
        })
    }

    fn working_set_group_views(&self) -> Result<WorkingGroupViews, String> {
        let active_groups = self
            .state
            .active_group_ids
            .iter()
            .filter_map(|id| self.state.order_groups.get(id))
            .collect::<Vec<_>>();
        let managed_brackets = active_groups
            .iter()
            .filter(|group| group.kind == GroupKind::Bracket && !group.legs.is_empty())
            .map(|group| self.managed_bracket_view(group))
            .collect::<Result<Vec<_>, _>>()?;
        let mut protective_orders = active_groups
            .iter()
            .filter(|group| group.kind == GroupKind::Protection)
            .flat_map(|group| &group.legs)
            .filter_map(|leg| {
                self.state
                    .orders
                    .get(&leg.order_id)
                    .filter(|order| order.status.is_open())
                    .map(|order| ProtectionView {
                        client_order_id: order.client_order_id.clone(),
                        role: match leg.role {
                            crate::LegRole::StopLoss => ProtectionRole::StopLoss,
                            crate::LegRole::TakeProfit { .. } => ProtectionRole::TakeProfit,
                        },
                    })
            })
            .collect::<Vec<_>>();
        protective_orders.sort_by(|left, right| left.client_order_id.cmp(&right.client_order_id));
        Ok(WorkingGroupViews {
            groups: active_groups.into_iter().cloned().collect(),
            brackets: managed_brackets,
            planned_legs: self.owned_planned_legs(),
            protections: protective_orders,
        })
    }

    fn prune_orphaned_subscribers(&mut self) {
        self.subscribers
            .retain(|_, slot| !SubscriberSlot::is_orphaned(slot));
    }
}
