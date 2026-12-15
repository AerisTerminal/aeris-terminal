//! In-memory trading store backend for browser (`wasm32`) targets.
//!
//! Preserves the exact `TradingStore` API used by `TradingCore` without requiring
//! native `rusqlite` / OS VFS.

use crate::core::ledger::{
    CostBasis, FillAccounting, LedgerCheckpoint, PositionCheckpoint, TradeCycle,
};
use crate::core::{GroupStatus, OrderGroup};
use crate::{
    BracketStrategyTemplate, DisciplineState, EconomicEventRiskAction, OrderTemplate, RiskLock,
    RiskProfile, RiskRuleState, RiskSession, RiskSessionBoundary, SessionPlan, TradeCopierConfig,
    TradingInstrument, TradingRetention, UserRecord,
};
use aeris_instruments::InstrumentId;
use aeris_trading::market::MarketRoute;
use aeris_trading::venue::{BracketSide, ServerBracket};
use aeris_trading::{
    EquitySample, FeeSchedule, Fill, FillId, FixedPoint, LedgerEntry, Order, OrderEvent, OrderId,
    Position, TradingAccount, TradingAccountId,
};
use std::{
    cell::Cell,
    collections::{BTreeMap, BTreeSet, VecDeque},
    fmt,
    path::{Path, PathBuf},
};

use crate::StoreOpResult;

/// Current trading store schema version (matches native SQLite schema).
pub const SCHEMA_VERSION: u32 = 35;

pub(crate) type UnresolvedContracts =
    BTreeMap<TradingAccountId, BTreeMap<InstrumentId, Option<i64>>>;

pub(crate) type CheckpointFold<'a> = dyn FnMut(
        &(TradingAccountId, InstrumentId),
        Option<&PositionCheckpoint>,
        &[Fill],
    ) -> StoreOpResult<Option<PositionCheckpoint>>
    + 'a;

/// A failure opening or preparing the trading store.
#[derive(Debug)]
pub enum StoreError {
    Corrupt {
        path: PathBuf,
        newest_backup: Option<PathBuf>,
        detail: String,
    },
    NewerSchema {
        found: u32,
        supported: u32,
    },
    Other(String),
}

impl fmt::Display for StoreError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Corrupt {
                path,
                newest_backup,
                detail,
            } => {
                write!(formatter, "trading database {} is corrupt", path.display())?;
                if let Some(backup) = newest_backup {
                    write!(formatter, "; newest backup: {}", backup.display())?;
                }
                write!(formatter, ": {detail}")
            }
            Self::NewerSchema { found, supported } => write!(
                formatter,
                "trading database uses schema v{found}, newer than supported v{supported}"
            ),
            Self::Other(detail) => formatter.write_str(detail),
        }
    }
}

impl std::error::Error for StoreError {}

impl From<String> for StoreError {
    fn from(detail: String) -> Self {
        Self::Other(detail)
    }
}

/// Disposable readiness copy handle (virtual path on web).
pub struct ReadinessDatabaseCopy {
    path: PathBuf,
}

impl ReadinessDatabaseCopy {
    /// Creates a virtual readiness database path for web targets.
    ///
    /// # Errors
    /// Infallible on web targets.
    pub fn create(database: &Path) -> Result<Self, StoreError> {
        Ok(Self {
            path: database.to_path_buf(),
        })
    }

    #[must_use]
    pub fn database_path(&self) -> &Path {
        &self.path
    }
}

pub(crate) fn preflight_existing_database(_path: &Path) -> Result<(), StoreError> {
    Ok(())
}

#[derive(Clone)]
pub(crate) struct StoredState {
    pub revision: u64,
    pub next_sequence: u64,
    pub accounts: BTreeMap<TradingAccountId, TradingAccount>,
    pub instruments: BTreeMap<InstrumentId, TradingInstrument>,
    pub market_routes: BTreeMap<InstrumentId, MarketRoute>,
    pub orders: crate::book::OrderBook,
    pub order_events: VecDeque<OrderEvent>,
    pub fills: VecDeque<Fill>,
    pub fill_accounting: BTreeMap<FillId, FillAccounting>,
    pub trade_cycles: BTreeMap<(TradingAccountId, InstrumentId), TradeCycle>,
    pub positions: BTreeMap<(TradingAccountId, InstrumentId), Position>,
    pub cost_basis: BTreeMap<(TradingAccountId, InstrumentId), CostBasis>,
    pub ledger_entries: Vec<LedgerEntry>,
    pub fee_schedules: BTreeMap<TradingAccountId, FeeSchedule>,
    pub position_checkpoints: BTreeMap<(TradingAccountId, InstrumentId), PositionCheckpoint>,
    pub ledger_checkpoints: BTreeMap<TradingAccountId, LedgerCheckpoint>,
    pub equity_rings: BTreeMap<TradingAccountId, VecDeque<EquitySample>>,
    pub broker_brackets: BTreeMap<OrderId, ServerBracket>,
    pub venue_generation: u64,
    pub broker_balances: BTreeMap<TradingAccountId, FixedPoint>,
    pub unresolved_contracts: UnresolvedContracts,
    pub risk_profiles: BTreeMap<TradingAccountId, RiskProfile>,
    pub risk_locks: BTreeMap<TradingAccountId, RiskLock>,
    pub risk_rule_states: BTreeMap<TradingAccountId, RiskRuleState>,
    pub risk_sessions: BTreeMap<TradingAccountId, RiskSession>,
    pub session_plans: BTreeMap<TradingAccountId, SessionPlan>,
    pub discipline_states: BTreeMap<TradingAccountId, DisciplineState>,
    pub trade_copiers: BTreeMap<TradingAccountId, TradeCopierConfig>,
    pub strategy_templates: BTreeMap<String, BracketStrategyTemplate>,
    pub order_templates: BTreeMap<String, OrderTemplate>,
    pub order_groups: BTreeMap<String, OrderGroup>,
    pub active_group_ids: BTreeSet<String>,
}

impl StoredState {
    pub(crate) fn put_group(&mut self, group: OrderGroup) {
        if matches!(group.status, GroupStatus::Pending | GroupStatus::Active) {
            self.active_group_ids.insert(group.group_id.clone());
        } else {
            self.active_group_ids.remove(&group.group_id);
        }
        self.order_groups.insert(group.group_id.clone(), group);
    }

    pub(crate) fn remove_group(&mut self, id: &str) {
        self.active_group_ids.remove(id);
        self.order_groups.remove(id);
    }
}

pub(crate) struct OrderStep {
    pub inserted: Vec<(Order, OrderEvent)>,
    pub updated: Vec<(Order, OrderEvent)>,
    pub groups: Vec<OrderGroup>,
    pub deleted_groups: Vec<String>,
    pub next_sequence: u64,
}

impl OrderStep {
    pub(crate) fn new(next_sequence: u64) -> Self {
        Self {
            inserted: Vec::new(),
            updated: Vec::new(),
            groups: Vec::new(),
            deleted_groups: Vec::new(),
            next_sequence,
        }
    }
}

pub(crate) struct BrokerFillRecord<'a> {
    pub fill: &'a Fill,
    pub order: &'a Order,
    pub event: &'a OrderEvent,
    pub mirror: Option<(&'a Order, &'a str)>,
    pub claimed: Option<&'a str>,
    pub broker_deal_id: &'a str,
    pub position: &'a Position,
    pub cost_basis: Option<CostBasis>,
    pub accounting: FillAccounting,
    pub trade_cycle: &'a TradeCycle,
    pub rule_state: Option<&'a RiskRuleState>,
    pub discipline_state: &'a DisciplineState,
    pub released_brackets: &'a [OrderId],
}

pub(crate) struct TradingStore {
    revision: Cell<u64>,
    interest_revision: Cell<u64>,
    venue_generation: Cell<u64>,
    broker_deals: BTreeSet<String>,
    economic_event_actions: BTreeSet<(TradingAccountId, String, u32)>,
    pending_reverses: std::cell::RefCell<BTreeMap<(TradingAccountId, InstrumentId), i64>>,
    _retention: TradingRetention,
}

impl TradingStore {
    pub(crate) fn open(_path: &Path, retention: TradingRetention) -> Result<Self, StoreError> {
        Ok(Self {
            revision: Cell::new(1),
            interest_revision: Cell::new(0),
            venue_generation: Cell::new(0),
            broker_deals: BTreeSet::new(),
            economic_event_actions: BTreeSet::new(),
            pending_reverses: std::cell::RefCell::new(BTreeMap::new()),
            _retention: retention,
        })
    }

    fn bump_revision(&self) {
        self.revision.set(self.revision.get().saturating_add(1));
    }

    pub(crate) fn checkpoint_for_shutdown(&self) -> StoreOpResult {
        Ok(())
    }

    pub(crate) fn load_state(&mut self) -> Result<StoredState, StoreError> {
        Ok(StoredState {
            revision: self.revision.get(),
            next_sequence: 1,
            accounts: BTreeMap::new(),
            instruments: BTreeMap::new(),
            market_routes: BTreeMap::new(),
            orders: crate::book::OrderBook::default(),
            order_events: VecDeque::new(),
            fills: VecDeque::new(),
            fill_accounting: BTreeMap::new(),
            trade_cycles: BTreeMap::new(),
            positions: BTreeMap::new(),
            cost_basis: BTreeMap::new(),
            ledger_entries: Vec::new(),
            fee_schedules: BTreeMap::new(),
            position_checkpoints: BTreeMap::new(),
            ledger_checkpoints: BTreeMap::new(),
            equity_rings: BTreeMap::new(),
            broker_brackets: BTreeMap::new(),
            venue_generation: self.venue_generation.get(),
            broker_balances: BTreeMap::new(),
            unresolved_contracts: BTreeMap::new(),
            risk_profiles: BTreeMap::new(),
            risk_locks: BTreeMap::new(),
            risk_rule_states: BTreeMap::new(),
            risk_sessions: BTreeMap::new(),
            session_plans: BTreeMap::new(),
            discipline_states: BTreeMap::new(),
            trade_copiers: BTreeMap::new(),
            strategy_templates: BTreeMap::new(),
            order_templates: BTreeMap::new(),
            order_groups: BTreeMap::new(),
            active_group_ids: BTreeSet::new(),
        })
    }

    pub(crate) fn revision(&self) -> StoreOpResult<u64> {
        Ok(self.revision.get())
    }

    pub(crate) fn interest_revision(&self) -> StoreOpResult<u64> {
        Ok(self.interest_revision.get())
    }

    pub(crate) fn set_interest_revision(&self, revision: u64) -> StoreOpResult {
        self.interest_revision.set(revision);
        Ok(())
    }

    pub(crate) fn export(&self, _directory: &Path) -> StoreOpResult {
        Ok(())
    }

    pub(crate) fn broker_deal_recorded(&self, broker_deal_id: &str) -> StoreOpResult<bool> {
        Ok(self.broker_deals.contains(broker_deal_id))
    }

    pub(crate) fn insert_broker_fill(
        &mut self,
        record: &BrokerFillRecord<'_>,
        _next_sequence: u64,
    ) -> StoreOpResult {
        self.broker_deals.insert(record.broker_deal_id.to_string());
        self.bump_revision();
        Ok(())
    }

    pub(crate) fn rebase_position(
        &mut self,
        _position: &Position,
        _basis: Option<CostBasis>,
        _cycle: &TradeCycle,
        _released: &[OrderId],
    ) -> StoreOpResult {
        self.bump_revision();
        Ok(())
    }

    pub(crate) fn put_strategy_template(
        &self,
        template: &BracketStrategyTemplate,
    ) -> StoreOpResult {
        template.validate()?;
        self.bump_revision();
        Ok(())
    }

    pub(crate) fn put_order_group_projection(&self, _group: &OrderGroup) -> StoreOpResult {
        self.bump_revision();
        Ok(())
    }

    pub(crate) fn legacy_protection_tables_present(&self) -> StoreOpResult<bool> {
        Ok(false)
    }

    pub(crate) fn delete_legacy_brackets(&self, _bracket_ids: &[String]) -> StoreOpResult {
        Ok(())
    }

    pub(crate) fn load_legacy_awaiting_brackets(&self) -> StoreOpResult<Vec<crate::BracketView>> {
        Ok(Vec::new())
    }

    pub(crate) fn complete_post_group_migrations(&mut self) -> StoreOpResult {
        Ok(())
    }

    pub(crate) fn put_account(&self, account: &TradingAccount) -> StoreOpResult {
        account.validate().map_err(|error| error.to_string())?;
        self.bump_revision();
        Ok(())
    }

    pub(crate) fn put_account_with_deposit(
        &self,
        account: &TradingAccount,
        deposit: Option<&LedgerEntry>,
    ) -> StoreOpResult<bool> {
        account.validate().map_err(|error| error.to_string())?;
        self.bump_revision();
        Ok(deposit.is_some())
    }

    pub(crate) fn put_instrument(&self, _instrument: &TradingInstrument) -> StoreOpResult {
        self.bump_revision();
        Ok(())
    }

    pub(crate) fn put_verified_instrument(
        &mut self,
        _instrument: &TradingInstrument,
        route: &MarketRoute,
    ) -> StoreOpResult {
        route.validate().map_err(|error| error.to_string())?;
        self.bump_revision();
        Ok(())
    }

    pub(crate) fn set_broker_balance(
        &self,
        _account_id: &TradingAccountId,
        _balance: FixedPoint,
        _session_generation: u64,
    ) -> StoreOpResult {
        self.bump_revision();
        Ok(())
    }

    pub(crate) fn update_position(
        &mut self,
        _position: &Position,
        _basis: Option<CostBasis>,
    ) -> StoreOpResult {
        self.bump_revision();
        Ok(())
    }

    pub(crate) fn put_fee_schedule(
        &mut self,
        _account_id: &TradingAccountId,
        _schedule: &FeeSchedule,
    ) -> StoreOpResult {
        self.bump_revision();
        Ok(())
    }

    pub(crate) fn put_equity_sample(&self, _sample: &EquitySample) -> StoreOpResult {
        Ok(())
    }

    pub(crate) fn backfill_day_deadlines(
        &mut self,
        _deadlines: &[(OrderId, i64)],
    ) -> StoreOpResult {
        Ok(())
    }

    pub(crate) fn commit_order_step(&mut self, changes: &OrderStep) -> StoreOpResult {
        let count = u64::try_from(changes.updated.len().max(1)).unwrap_or(1);
        self.revision.set(self.revision.get().saturating_add(count));
        Ok(())
    }

    pub(crate) fn insert_broker_order(
        &mut self,
        _order: &Order,
        _event: &OrderEvent,
        _binding: Option<&str>,
        _bracket: Option<&ServerBracket>,
        _next_sequence: u64,
    ) -> StoreOpResult {
        self.bump_revision();
        Ok(())
    }

    pub(crate) fn move_broker_bracket_level(
        &mut self,
        _order_id: &OrderId,
        _side: BracketSide,
        _from_ticks: i32,
        _to_ticks: i32,
    ) -> StoreOpResult {
        self.bump_revision();
        Ok(())
    }

    pub(crate) fn set_venue_generation(&self, generation: u64) -> StoreOpResult {
        self.venue_generation.set(generation);
        self.bump_revision();
        Ok(())
    }

    pub(crate) fn transition_broker_order(
        &mut self,
        _order: &Order,
        _event: &OrderEvent,
        _next_sequence: u64,
        _binding: Option<&str>,
        _released: &[OrderId],
    ) -> StoreOpResult {
        self.bump_revision();
        Ok(())
    }

    pub(crate) fn modify_order(
        &mut self,
        _order: &Order,
        _event: &OrderEvent,
        _next_sequence: u64,
    ) -> StoreOpResult {
        self.bump_revision();
        Ok(())
    }

    pub(crate) fn put_order_template(
        &self,
        _template: &OrderTemplate,
    ) -> Result<(), crate::OrderTemplateError> {
        self.bump_revision();
        Ok(())
    }

    pub(crate) fn delete_order_template(
        &self,
        _template_id: &str,
    ) -> Result<(), crate::OrderTemplateError> {
        self.bump_revision();
        Ok(())
    }

    pub(crate) fn commit_quote_step(
        &mut self,
        _before: &StoredState,
        after: &StoredState,
        _equity_samples: &[EquitySample],
    ) -> StoreOpResult {
        self.revision.set(after.revision);
        Ok(())
    }

    pub(crate) fn delete_practice_account(
        &mut self,
        _account_id: &TradingAccountId,
    ) -> StoreOpResult {
        self.bump_revision();
        Ok(())
    }

    pub(crate) fn enforce_retention(
        &mut self,
        _now: i64,
        _fold: &mut CheckpointFold<'_>,
    ) -> StoreOpResult {
        Ok(())
    }

    pub(crate) fn put_risk_profile_and_state(
        &mut self,
        profile: &RiskProfile,
        _state: &RiskRuleState,
    ) -> StoreOpResult {
        profile.validate()?;
        self.bump_revision();
        Ok(())
    }

    pub(crate) fn roll_risk_session(
        &mut self,
        session: &RiskSession,
        _rule_state: Option<&RiskRuleState>,
        _released_locks: &[TradingAccountId],
        _equity_sample: Option<&EquitySample>,
    ) -> StoreOpResult {
        session.validate()?;
        self.bump_revision();
        Ok(())
    }

    pub(crate) fn put_risk_session_boundary(
        &self,
        _account_id: &TradingAccountId,
        _boundary: RiskSessionBoundary,
    ) -> StoreOpResult {
        self.bump_revision();
        Ok(())
    }

    pub(crate) fn put_session_plan(&self, _plan: &SessionPlan) -> StoreOpResult {
        self.bump_revision();
        Ok(())
    }

    pub(crate) fn put_risk_lock(&self, _lock: &RiskLock) -> StoreOpResult {
        self.bump_revision();
        Ok(())
    }

    pub(crate) fn economic_event_action_exists(
        &self,
        account_id: &TradingAccountId,
        event_id: &str,
        profile_version: u32,
    ) -> StoreOpResult<bool> {
        Ok(self.economic_event_actions.contains(&(
            account_id.clone(),
            event_id.to_string(),
            profile_version,
        )))
    }

    pub(crate) fn put_economic_event_action(
        &mut self,
        account_id: &TradingAccountId,
        event_id: &str,
        profile_version: u32,
        _action: EconomicEventRiskAction,
        _applied_unix_nanos: i64,
    ) -> StoreOpResult {
        self.economic_event_actions.insert((
            account_id.clone(),
            event_id.to_string(),
            profile_version,
        ));
        self.bump_revision();
        Ok(())
    }

    pub(crate) fn delete_risk_lock(&self, _account_id: &TradingAccountId) -> StoreOpResult {
        self.bump_revision();
        Ok(())
    }

    pub(crate) fn put_risk_rule_state(&self, _state: &RiskRuleState) -> StoreOpResult {
        self.bump_revision();
        Ok(())
    }

    pub(crate) fn put_trade_copier(&mut self, _config: &TradeCopierConfig) -> StoreOpResult {
        self.bump_revision();
        Ok(())
    }

    pub(crate) fn put_user_record(&self, _record: &UserRecord) -> StoreOpResult {
        self.bump_revision();
        Ok(())
    }

    pub(crate) fn put_unresolved_contract(
        &self,
        _account_id: &TradingAccountId,
        _instrument_id: &InstrumentId,
        _first_deal_unix_nanos: Option<i64>,
    ) -> StoreOpResult {
        self.bump_revision();
        Ok(())
    }

    pub(crate) fn delete_unresolved_contracts(
        &self,
        _account_id: &TradingAccountId,
        _instruments: &[InstrumentId],
    ) -> StoreOpResult {
        self.bump_revision();
        Ok(())
    }

    pub(crate) fn put_pending_reverse(
        &self,
        account_id: &TradingAccountId,
        instrument_id: &InstrumentId,
        requested_unix_nanos: i64,
    ) -> StoreOpResult {
        self.pending_reverses.borrow_mut().insert(
            (account_id.clone(), instrument_id.clone()),
            requested_unix_nanos,
        );
        self.bump_revision();
        Ok(())
    }

    pub(crate) fn delete_pending_reverse(
        &self,
        account_id: &TradingAccountId,
        instrument_id: &InstrumentId,
    ) -> StoreOpResult {
        self.pending_reverses
            .borrow_mut()
            .remove(&(account_id.clone(), instrument_id.clone()));
        self.bump_revision();
        Ok(())
    }

    pub(crate) fn take_pending_reverses(
        &self,
    ) -> StoreOpResult<Vec<(TradingAccountId, InstrumentId)>> {
        let mut map = self.pending_reverses.borrow_mut();
        let taken = map.keys().cloned().collect();
        map.clear();
        Ok(taken)
    }
}
