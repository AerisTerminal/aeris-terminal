pub mod session;

use aeris_trading::{FixedPoint, TradingAccountId, TradingValidationError};

/// Whether a trailing drawdown is evaluated continuously or only at the session close.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TrailingDrawdownMode {
    Intraday,
    EndOfDay,
}

/// Rule action applied by the trading owner before an official economic event.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EconomicEventRiskAction {
    Lock,
    Flatten,
}

impl EconomicEventRiskAction {
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::Lock => "lock",
            Self::Flatten => "flatten",
        }
    }

    pub(super) fn parse(value: &str) -> Result<Self, String> {
        match value {
            "lock" => Ok(Self::Lock),
            "flatten" => Ok(Self::Flatten),
            _ => Err("economic event risk action is invalid".to_string()),
        }
    }
}

/// Minimum released-event importance understood by the provider-neutral trading owner.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum EconomicEventRiskImportance {
    Low,
    Medium,
    High,
}

impl EconomicEventRiskImportance {
    pub(super) const fn as_i64(self) -> i64 {
        match self {
            Self::Low => 0,
            Self::Medium => 1,
            Self::High => 2,
        }
    }

    pub(super) fn from_i64(value: i64) -> Result<Self, String> {
        match value {
            0 => Ok(Self::Low),
            1 => Ok(Self::Medium),
            2 => Ok(Self::High),
            _ => Err("economic event importance is invalid".to_string()),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EconomicEventRiskRule {
    pub action: EconomicEventRiskAction,
    pub minimum_importance: EconomicEventRiskImportance,
    pub lead_seconds: u32,
}

impl EconomicEventRiskRule {
    fn validate(self) -> Result<(), String> {
        if !(30..=86_400).contains(&self.lead_seconds) {
            return Err("economic event risk lead time must be 30..=86400 seconds".to_string());
        }
        Ok(())
    }
}

/// Released context event presented to the trading owner for deterministic rule evaluation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EconomicEventRiskTrigger {
    pub event_id: String,
    pub title: String,
    pub source: String,
    pub importance: EconomicEventRiskImportance,
    pub scheduled_unix_nanos: i64,
    pub source_release_unix_nanos: i64,
    pub observed_unix_nanos: i64,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct EconomicEventRiskOutcome {
    pub locked_accounts: usize,
    pub flattened_accounts: usize,
    pub fills: Vec<aeris_trading::Fill>,
    /// Positions a flatten rule kept because no current verified quote could price them.
    pub unpriced: Vec<crate::core::UnpricedPosition>,
}

impl EconomicEventRiskTrigger {
    pub(super) fn validate(&self) -> Result<(), String> {
        if self.event_id.trim().is_empty()
            || self.event_id.len() > 256
            || self.title.trim().is_empty()
            || self.title.len() > 256
            || self.source.trim().is_empty()
            || self.source.len() > 64
            || self.scheduled_unix_nanos <= 0
            || self.source_release_unix_nanos <= 0
            || self.source_release_unix_nanos > self.observed_unix_nanos
            || self.observed_unix_nanos <= 0
        {
            return Err("economic event risk trigger is invalid".to_string());
        }
        Ok(())
    }
}

impl TrailingDrawdownMode {
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::Intraday => "intraday",
            Self::EndOfDay => "end_of_day",
        }
    }

    pub(super) fn parse(value: &str) -> Result<Self, String> {
        match value {
            "intraday" => Ok(Self::Intraday),
            "end_of_day" => Ok(Self::EndOfDay),
            _ => Err("risk profile trailing mode is invalid".to_string()),
        }
    }
}

/// A prop-firm style maximum drawdown measured from the account's durable equity
/// high-water mark. Unlike the session trailing drawdown it never resets at a session
/// boundary: the peak survives rollovers and restarts while the profile keeps the rule, and
/// a breach locks the account until an explicit unlock. Practice accounts only.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MaximumDrawdownRule {
    /// How far account equity may fall below its peak before the account locks.
    pub amount: FixedPoint,
    /// `Intraday` raises the peak from live equity; `EndOfDay` raises it only at the session
    /// rollover, from the boundary equity.
    pub mode: TrailingDrawdownMode,
    /// The equity at which the floor stops rising, typically the starting balance: once
    /// `peak - amount` reaches it the floor stays there. `None` trails without a limit.
    pub floor_stops_at: Option<FixedPoint>,
}

impl MaximumDrawdownRule {
    /// The equity at or below which the account locks for a given peak.
    pub(crate) fn floor(self, peak: FixedPoint) -> Result<FixedPoint, TradingValidationError> {
        let trailing = crate::core::checked_difference(peak, self.amount)?;
        Ok(match self.floor_stops_at {
            Some(limit) if trailing.units() > limit.units() => limit,
            _ => trailing,
        })
    }
}

/// Versioned deterministic account rules evaluated by the trading owner.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RiskProfile {
    pub account_id: TradingAccountId,
    pub profile_id: String,
    pub version: u32,
    pub session_start_unix_nanos: i64,
    /// Realized P/L at the session boundary, retained independently of fill-history retention.
    pub session_start_realized_pnl: FixedPoint,
    pub daily_loss_limit: FixedPoint,
    pub trailing_drawdown: Option<FixedPoint>,
    pub trailing_mode: TrailingDrawdownMode,
    pub max_contracts: FixedPoint,
    pub consistency_max_single_trade_percent: Option<u8>,
    pub restricted_until_unix_nanos: Option<i64>,
    pub economic_event_rule: Option<EconomicEventRiskRule>,
    /// Session P&L at which the account locks for the rest of the session.
    pub daily_profit_target: Option<FixedPoint>,
    pub maximum_drawdown: Option<MaximumDrawdownRule>,
    pub enabled: bool,
}

impl RiskProfile {
    /// Validates all versioned limits and optional restrictions.
    ///
    /// # Errors
    /// Returns an error when an identity, scale, limit, or timestamp is invalid.
    pub fn validate(&self) -> Result<(), String> {
        if self.profile_id.trim().is_empty() || self.profile_id.len() > 256 {
            return Err("risk profile identity is invalid".to_string());
        }
        if self.version == 0 {
            return Err("risk profile version must be positive".to_string());
        }
        if self.session_start_unix_nanos <= 0 {
            return Err("risk profile session start must be positive".to_string());
        }
        validate_positive(self.daily_loss_limit, "daily loss limit")?;
        if self.session_start_realized_pnl.scale() != self.daily_loss_limit.scale() {
            return Err(
                "risk profile session baseline scale does not match daily loss scale".to_string(),
            );
        }
        if let Some(drawdown) = self.trailing_drawdown {
            validate_positive(drawdown, "trailing drawdown")?;
            if drawdown.scale() != self.daily_loss_limit.scale() {
                return Err("risk profile currency scales do not match".to_string());
            }
        }
        validate_positive(self.max_contracts, "maximum contracts")?;
        if let Some(percent) = self.consistency_max_single_trade_percent
            && !(1..=100).contains(&percent)
        {
            return Err("risk profile consistency percentage must be 1..=100".to_string());
        }
        if self
            .restricted_until_unix_nanos
            .is_some_and(|timestamp| timestamp <= 0)
        {
            return Err("risk profile restriction timestamp must be positive".to_string());
        }
        if let Some(rule) = self.economic_event_rule {
            rule.validate()?;
        }
        if let Some(target) = self.daily_profit_target {
            validate_positive(target, "daily profit target")?;
            if target.scale() != self.daily_loss_limit.scale() {
                return Err("risk profile currency scales do not match".to_string());
            }
        }
        if let Some(rule) = self.maximum_drawdown {
            validate_positive(rule.amount, "maximum drawdown")?;
            if let Some(limit) = rule.floor_stops_at {
                validate_positive(limit, "maximum drawdown floor limit")?;
            }
            if [Some(rule.amount), rule.floor_stops_at]
                .into_iter()
                .flatten()
                .any(|value| value.scale() != self.daily_loss_limit.scale())
            {
                return Err("risk profile currency scales do not match".to_string());
            }
        }
        Ok(())
    }
}

/// The rule or action that created a durable risk lock. Locks created by the daily session
/// meters reset at the account's session boundary; every other lock survives rollover.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum RiskLockKind {
    /// An explicit user or API lock; released only by unlock.
    #[default]
    Manual,
    /// The daily-loss-limit rule; resets at the session boundary.
    DailyLossLimit,
    /// The trailing-drawdown rule; resets at the session boundary.
    TrailingDrawdown,
    /// The session-plan maximum-loss rule; released only by unlock.
    SessionPlan,
    /// A news/session restriction window; released only by unlock.
    NewsRestriction,
    /// The kill switch or an economic-event lock; released only by unlock.
    KillSwitch,
    /// The daily profit target; resets at the session boundary.
    ProfitTarget,
    /// The maximum drawdown from the equity high-water mark; released only by unlock.
    MaximumDrawdown,
}

impl RiskLockKind {
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::DailyLossLimit => "daily_loss_limit",
            Self::TrailingDrawdown => "trailing_drawdown",
            Self::SessionPlan => "session_plan",
            Self::NewsRestriction => "news_restriction",
            Self::KillSwitch => "kill_switch",
            Self::ProfitTarget => "profit_target",
            Self::MaximumDrawdown => "max_drawdown",
        }
    }

    pub(super) fn parse(value: &str) -> Result<Self, String> {
        match value {
            "manual" => Ok(Self::Manual),
            "daily_loss_limit" => Ok(Self::DailyLossLimit),
            "trailing_drawdown" => Ok(Self::TrailingDrawdown),
            "session_plan" => Ok(Self::SessionPlan),
            "news_restriction" => Ok(Self::NewsRestriction),
            "kill_switch" => Ok(Self::KillSwitch),
            "profit_target" => Ok(Self::ProfitTarget),
            "max_drawdown" => Ok(Self::MaximumDrawdown),
            _ => Err("risk lock kind is invalid".to_string()),
        }
    }

    /// Whether the session rollover releases this lock with the daily meters it measured.
    pub(crate) const fn resets_at_session_boundary(self) -> bool {
        matches!(
            self,
            Self::DailyLossLimit | Self::TrailingDrawdown | Self::ProfitTarget
        )
    }
}

/// A durable hard lock which rejects every new order for an account.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RiskLock {
    pub account_id: TradingAccountId,
    pub kind: RiskLockKind,
    pub reason: String,
    pub locked_at_unix_nanos: i64,
    pub profile_id: Option<String>,
    pub profile_version: Option<u32>,
}

impl RiskLock {
    /// Validates the durable lock reason and provenance.
    ///
    /// # Errors
    /// Returns an error when the reason, profile identity, or timestamp is invalid.
    pub fn validate(&self) -> Result<(), String> {
        if self.reason.trim().is_empty() || self.reason.len() > 256 {
            return Err("risk lock reason is invalid".to_string());
        }
        if self.locked_at_unix_nanos <= 0 {
            return Err("risk lock timestamp must be positive".to_string());
        }
        if self
            .profile_id
            .as_ref()
            .is_some_and(|value| value.len() > 256)
        {
            return Err("risk lock profile identity is invalid".to_string());
        }
        Ok(())
    }
}

/// Result of evaluating one order against the account's current rules.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RiskEvaluation {
    pub warnings: Vec<aeris_trading::RiskWarning>,
    pub projected_contracts: FixedPoint,
    pub current_realized_pnl: FixedPoint,
}

/// Live consistency-rule standing when the account carries a consistency rule.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ConsistencyMeter {
    pub max_single_trade_percent: u8,
    pub current_percent: u8,
    pub additional_profit_required: FixedPoint,
}

/// Live maximum-drawdown standing when the account carries a maximum-drawdown rule.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MaximumDrawdownMeter {
    /// The durable equity high-water mark the maximum drawdown trails.
    pub peak: FixedPoint,
    /// The equity at or below which the maximum drawdown locks the account.
    pub floor: FixedPoint,
    /// Equity above the maximum drawdown floor, never negative.
    pub remaining: FixedPoint,
}

/// Bounded live rule-distance projection for one configured account.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RiskMeter {
    pub account_id: TradingAccountId,
    pub profile_id: String,
    pub profile_version: u32,
    pub enabled: bool,
    pub current_realized_pnl: FixedPoint,
    pub daily_loss_remaining: FixedPoint,
    pub trailing_drawdown_remaining: Option<FixedPoint>,
    pub contracts_remaining: FixedPoint,
    /// Live consistency standing when a consistency limit is configured.
    pub consistency: Option<ConsistencyMeter>,
    pub restricted_until_unix_nanos: Option<i64>,
    /// Session profit still needed to reach the daily profit target, never negative.
    pub profit_target_remaining: Option<FixedPoint>,
    /// Live maximum-drawdown peak, floor, and remaining buffer when configured.
    pub maximum_drawdown: Option<MaximumDrawdownMeter>,
    pub lock_reason: Option<String>,
}

/// Durable path-dependent state used by trailing drawdown evaluation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RiskRuleState {
    pub account_id: TradingAccountId,
    pub profile_id: String,
    pub profile_version: u32,
    pub peak_session_pnl: FixedPoint,
    pub total_winning_pnl: FixedPoint,
    pub largest_winning_trade_pnl: FixedPoint,
    /// The maximum drawdown's equity high-water mark, at the account currency scale; present
    /// exactly while the profile carries a maximum drawdown rule.
    pub equity_peak: Option<FixedPoint>,
}

fn validate_positive(value: FixedPoint, label: &str) -> Result<(), String> {
    if value.units() <= 0 {
        return Err(format!("{label} must be positive"));
    }
    if value.scale() > 18 {
        return Err(TradingValidationError::ScaleOutOfRange(value.scale()).to_string());
    }
    Ok(())
}
