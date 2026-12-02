//! Deterministic, isolated in-memory Strategy & Backtesting Engine for sandboxed WASM studies.
//!
//! Evaluates pure strategy intent commands (`Entry`, `EntryOrder`, `Exit`, `ExitTrailing`, `Close`,
//! `CloseAll`, `Cancel`, `CancelAll`) emitted by a study against canonical columnar OHLCV bars
//! with configurable initial capital, commission, slippage, sizing, margin, and execution timing.
//! Never touches live broker accounts, venues, or durable trading stores.

use crate::fixed_point_to_f64;
use crate::sandbox::StudySandboxColumnarBars;
use std::collections::BTreeMap;

/// Maximum closed trades retained in one strategy backtest report.
pub const MAX_STRATEGY_TRADES: usize = 4_096;
/// Maximum resting pending orders tracked simultaneously during a backtest.
const MAX_PENDING_ORDERS: usize = 128;

/// Trade direction for a strategy order or filled position.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StrategyDirection {
    Long,
    Short,
}

/// Position sizing mode for strategy entries.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum StrategyQtyType {
    /// Order quantity is in fixed contracts / shares / units (default).
    #[default]
    Fixed,
    /// Order quantity is a percentage (`0.0..=100.0`) of current account equity divided by fill price.
    PercentOfEquity,
}

/// Configurable simulation parameters for a strategy backtest.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StrategyConfig {
    pub initial_capital: f64,
    /// Per-side commission in basis points (`5.0` = `0.05%` per side).
    pub commission_bps: f64,
    /// Slippage in ticks applied adversely to every fill.
    pub slippage_ticks: f64,
    /// Instrument tick size used to convert `slippage_ticks` into price units.
    pub tick_size: f64,
    /// Default order quantity (units or equity % depending on `qty_type`) when an `Entry` specifies
    /// `0.0` or `NaN`.
    pub default_qty: f64,
    /// Maximum concurrent entries allowed in the same direction (`1` = no pyramiding).
    pub pyramiding: u16,
    /// Whether market orders fill on the signal bar's close (`true`) or the next bar's open (`false`).
    pub process_orders_on_close: bool,
    /// How `qty` and `default_qty` are interpreted.
    pub qty_type: StrategyQtyType,
    /// Optional margin requirement ratio (`Some(1.0)` = 100% cash / no leverage, `Some(0.1)` = 10x
    /// leverage, `None` = unconstrained). When set, entries exceeding available equity are skipped.
    pub margin_ratio: Option<f64>,
}

impl Default for StrategyConfig {
    fn default() -> Self {
        Self {
            initial_capital: 100_000.0,
            commission_bps: 0.0,
            slippage_ticks: 0.0,
            tick_size: 0.01,
            default_qty: 1.0,
            pyramiding: 1,
            process_orders_on_close: true,
            qty_type: StrategyQtyType::Fixed,
            margin_ratio: None,
        }
    }
}

/// Pure strategy intent emitted by a WASM study during execution.
#[derive(Clone, Debug, PartialEq)]
pub enum StrategyCommand {
    Entry {
        bar_index: usize,
        id: String,
        direction: StrategyDirection,
        qty: f64,
        limit_price: Option<f64>,
    },
    /// Extended entry supporting stop, stop-limit, resting orders across bars, and OCA groups.
    EntryOrder {
        bar_index: usize,
        id: String,
        direction: StrategyDirection,
        qty: f64,
        limit_price: Option<f64>,
        stop_price: Option<f64>,
        oca_group: Option<String>,
    },
    Exit {
        bar_index: usize,
        id: String,
        from_entry: String,
        profit_price: Option<f64>,
        loss_price: Option<f64>,
    },
    /// Extended exit supporting trailing stops with optional activation price.
    ExitTrailing {
        bar_index: usize,
        id: String,
        from_entry: String,
        profit_price: Option<f64>,
        loss_price: Option<f64>,
        trail_price: Option<f64>,
        trail_offset: Option<f64>,
    },
    Close {
        bar_index: usize,
        id: String,
    },
    CloseAll {
        bar_index: usize,
    },
    Cancel {
        bar_index: usize,
        id: String,
    },
    CancelAll {
        bar_index: usize,
    },
}

/// One completed round-trip trade produced by [`evaluate_strategy`].
#[derive(Clone, Debug, PartialEq)]
pub struct StrategyTrade {
    pub entry_bar: usize,
    pub exit_bar: usize,
    pub entry_timestamp_ns: i64,
    pub exit_timestamp_ns: i64,
    pub direction: StrategyDirection,
    pub qty: f64,
    pub entry_price: f64,
    pub exit_price: f64,
    pub gross_pnl: f64,
    pub commission: f64,
    pub net_pnl: f64,
    pub entry_id: String,
    pub exit_id: String,
}

/// Complete Strategy Tester performance summary & trade ledger.
///
/// Accounting invariant:
/// - `net_profit` is realized closed-trade P&L only (excluding open unrealized P&L, matching Pine's
///   `strategy.netprofit`).
/// - `open_profit` is unrealized P&L on any still-open lots at the final bar (net of entry
///   commissions).
/// - `final_equity == initial_capital + net_profit + open_profit`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StrategyReport {
    pub initial_capital: f64,
    pub final_equity: f64,
    /// Realized net profit across all closed trades (excludes open unrealized P&L).
    pub net_profit: f64,
    /// Realized net profit as a percentage of `initial_capital`.
    pub net_profit_pct: f64,
    /// Unrealized P&L of positions still open at the final bar (net of entry commission).
    pub open_profit: f64,
    pub gross_profit: f64,
    pub gross_loss: f64,
    pub profit_factor: f64,
    pub max_drawdown: f64,
    pub max_drawdown_pct: f64,
    pub total_trades: usize,
    pub winning_trades: usize,
    pub losing_trades: usize,
    pub win_rate_pct: f64,
    pub avg_win: f64,
    pub avg_loss: f64,
    pub expectancy: f64,
    /// Timeframe-annualized Sharpe ratio computed from per-bar equity returns.
    pub sharpe_ratio: f64,
    /// Timeframe-annualized Sortino ratio computed from downside per-bar equity returns.
    pub sortino_ratio: f64,
    pub buy_and_hold_return_pct: f64,
    /// `true` when more than [`MAX_STRATEGY_TRADES`] closed trades occurred and the `trades` list
    /// was truncated (summary metrics still reflect all trades).
    pub trades_truncated: bool,
    /// Number of closed trades omitted from `trades` due to [`MAX_STRATEGY_TRADES`].
    pub dropped_trades: usize,
    /// `true` when guest strategy commands exceeded the runtime decoder cap.
    pub commands_truncated: bool,
    pub equity_curve: Vec<f64>,
    pub trades: Vec<StrategyTrade>,
}

#[derive(Clone, Debug)]
struct OpenLot {
    entry_bar: usize,
    entry_timestamp_ns: i64,
    direction: StrategyDirection,
    qty: f64,
    entry_price: f64,
    entry_commission: f64,
    entry_id: String,
    profit_price: Option<f64>,
    loss_price: Option<f64>,
    trail_activation_price: Option<f64>,
    trail_offset: Option<f64>,
    trail_extreme: Option<f64>,
    exit_id: Option<String>,
}

#[derive(Clone, Debug)]
struct PendingEntryOrder {
    id: String,
    direction: StrategyDirection,
    raw_qty: f64,
    limit_price: Option<f64>,
    stop_price: Option<f64>,
    stop_triggered: bool,
    oca_group: Option<String>,
}

#[derive(Clone, Debug)]
enum DeferredOpenAction {
    MarketEntry {
        id: String,
        direction: StrategyDirection,
        raw_qty: f64,
        oca_group: Option<String>,
    },
    Close {
        id: String,
    },
    CloseAll,
}

fn apply_slippage(price: f64, is_buy: bool, config: StrategyConfig) -> f64 {
    let slip = config.slippage_ticks.max(0.0) * config.tick_size.max(0.0);
    if is_buy {
        price + slip
    } else {
        (price - slip).max(0.0)
    }
}

fn side_commission(price: f64, qty: f64, config: StrategyConfig) -> f64 {
    (price.abs() * qty.abs()) * (config.commission_bps.max(0.0) / 10_000.0)
}

fn close_lot(
    lot: OpenLot,
    exit_bar: usize,
    exit_timestamp_ns: i64,
    raw_exit_price: f64,
    exit_id: String,
    config: StrategyConfig,
) -> StrategyTrade {
    let is_buy_to_close = lot.direction == StrategyDirection::Short;
    let fill_price = apply_slippage(raw_exit_price, is_buy_to_close, config);
    let exit_comm = side_commission(fill_price, lot.qty, config);
    let gross_pnl = match lot.direction {
        StrategyDirection::Long => (fill_price - lot.entry_price) * lot.qty,
        StrategyDirection::Short => (lot.entry_price - fill_price) * lot.qty,
    };
    let total_comm = lot.entry_commission + exit_comm;
    let net_pnl = gross_pnl - total_comm;
    StrategyTrade {
        entry_bar: lot.entry_bar,
        exit_bar,
        entry_timestamp_ns: lot.entry_timestamp_ns,
        exit_timestamp_ns,
        direction: lot.direction,
        qty: lot.qty,
        entry_price: lot.entry_price,
        exit_price: fill_price,
        gross_pnl,
        commission: total_comm,
        net_pnl,
        entry_id: lot.entry_id,
        exit_id,
    }
}

fn usize_to_f64(count: usize) -> f64 {
    f64::from(u32::try_from(count).unwrap_or(u32::MAX))
}

#[derive(Clone, Copy)]
struct BarTick {
    idx: usize,
    ts: i64,
    open: f64,
    high: f64,
    low: f64,
    close: f64,
}

struct StrategyEvalState {
    cash: f64,
    realized_net_pnl: f64,
    gross_profit: f64,
    gross_loss: f64,
    total_trades: usize,
    winning_trades: usize,
    losing_trades: usize,
    dropped_trades: usize,
    open_lots: Vec<OpenLot>,
    pending_orders: Vec<PendingEntryOrder>,
    pending_next_open: Vec<DeferredOpenAction>,
    trades: Vec<StrategyTrade>,
}

impl StrategyEvalState {
    fn new(initial_capital: f64) -> Self {
        Self {
            cash: initial_capital,
            realized_net_pnl: 0.0,
            gross_profit: 0.0,
            gross_loss: 0.0,
            total_trades: 0,
            winning_trades: 0,
            losing_trades: 0,
            dropped_trades: 0,
            open_lots: Vec::new(),
            pending_orders: Vec::new(),
            pending_next_open: Vec::new(),
            trades: Vec::new(),
        }
    }

    fn record_trade(&mut self, trade: StrategyTrade) {
        self.cash += trade.net_pnl;
        self.realized_net_pnl += trade.net_pnl;
        self.total_trades += 1;
        if trade.net_pnl >= 0.0 {
            self.gross_profit += trade.net_pnl;
            self.winning_trades += 1;
        } else {
            self.gross_loss += -trade.net_pnl;
            self.losing_trades += 1;
        }
        if self.trades.len() < MAX_STRATEGY_TRADES {
            self.trades.push(trade);
        } else {
            self.dropped_trades += 1;
        }
    }

    fn open_profit_at(&self, mark_price: f64) -> f64 {
        if !mark_price.is_finite() {
            return 0.0;
        }
        self.open_lots
            .iter()
            .map(|lot| {
                let raw = match lot.direction {
                    StrategyDirection::Long => (mark_price - lot.entry_price) * lot.qty,
                    StrategyDirection::Short => (lot.entry_price - mark_price) * lot.qty,
                };
                raw - lot.entry_commission
            })
            .sum()
    }

    fn current_equity_at(&self, mark_price: f64) -> f64 {
        self.cash + self.open_profit_at(mark_price)
    }

    fn used_margin(&self, ratio: f64) -> f64 {
        self.open_lots
            .iter()
            .map(|lot| lot.entry_price.abs() * lot.qty.abs() * ratio)
            .sum()
    }

    fn resolve_qty(&self, raw_qty: f64, fill_price: f64, config: StrategyConfig) -> Option<f64> {
        let param = if raw_qty.is_finite() && raw_qty > 0.0 {
            raw_qty
        } else if config.default_qty.is_finite() && config.default_qty > 0.0 {
            config.default_qty
        } else {
            return None;
        };
        match config.qty_type {
            StrategyQtyType::Fixed => Some(param),
            StrategyQtyType::PercentOfEquity => {
                if !fill_price.is_finite() || fill_price <= 0.0 {
                    return None;
                }
                let equity = self.current_equity_at(fill_price);
                if !equity.is_finite() || equity <= 0.0 {
                    return None;
                }
                let pct = param.clamp(0.0, 100.0) / 100.0;
                let qty = (equity * pct) / fill_price;
                (qty.is_finite() && qty > 0.0).then_some(qty)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn execute_entry_fill(
        &mut self,
        id: &str,
        direction: StrategyDirection,
        raw_qty: f64,
        fill_raw: f64,
        oca_group: Option<&str>,
        bar: BarTick,
        config: StrategyConfig,
    ) -> bool {
        if !fill_raw.is_finite() || fill_raw <= 0.0 {
            return false;
        }
        let max_pyramiding = usize::from(config.pyramiding.max(1));
        let same_dir_count = self
            .open_lots
            .iter()
            .filter(|lot| lot.direction == direction)
            .count();
        let has_opposite = self.open_lots.iter().any(|lot| lot.direction != direction);

        if !has_opposite && same_dir_count >= max_pyramiding {
            return false;
        }

        // Reverse opposite-direction lots before opening the new lot.
        if has_opposite {
            let opposite: Vec<OpenLot> = self
                .open_lots
                .extract_if(.., |lot| lot.direction != direction)
                .collect();
            for old in opposite {
                let trade = close_lot(
                    old,
                    bar.idx,
                    bar.ts,
                    fill_raw,
                    format!("Reverse:{id}"),
                    config,
                );
                self.record_trade(trade);
            }
        }

        let is_buy = direction == StrategyDirection::Long;
        let leg_price = apply_slippage(fill_raw, is_buy, config);
        let Some(qty) = self.resolve_qty(raw_qty, leg_price, config) else {
            return false;
        };
        let leg_commission = side_commission(leg_price, qty, config);

        if let Some(ratio) = config.margin_ratio
            && ratio.is_finite()
            && ratio > 0.0
        {
            let equity = self.current_equity_at(fill_raw);
            let required =
                self.used_margin(ratio) + leg_price.abs() * qty.abs() * ratio + leg_commission;
            if !equity.is_finite() || required > equity {
                return false;
            }
        }

        self.open_lots.push(OpenLot {
            entry_bar: bar.idx,
            entry_timestamp_ns: bar.ts,
            direction,
            qty,
            entry_price: leg_price,
            entry_commission: leg_commission,
            entry_id: id.to_string(),
            profit_price: None,
            loss_price: None,
            trail_activation_price: None,
            trail_offset: None,
            trail_extreme: None,
            exit_id: None,
        });

        if let Some(group) = oca_group
            && !group.is_empty()
        {
            self.pending_orders
                .retain(|ord| ord.oca_group.as_deref() != Some(group));
        }
        true
    }

    fn process_deferred_open_actions(&mut self, bar: BarTick, config: StrategyConfig) {
        if self.pending_next_open.is_empty() {
            return;
        }
        let open_px = if bar.open.is_finite() && bar.open > 0.0 {
            bar.open
        } else if bar.close.is_finite() && bar.close > 0.0 {
            bar.close
        } else {
            return;
        };
        let actions = std::mem::take(&mut self.pending_next_open);
        for action in actions {
            match action {
                DeferredOpenAction::MarketEntry {
                    id,
                    direction,
                    raw_qty,
                    oca_group,
                } => {
                    self.execute_entry_fill(
                        &id,
                        direction,
                        raw_qty,
                        open_px,
                        oca_group.as_deref(),
                        bar,
                        config,
                    );
                }
                DeferredOpenAction::Close { id } => {
                    self.close_matching_lots(&id, open_px, bar, config);
                }
                DeferredOpenAction::CloseAll => {
                    self.close_all_lots(open_px, bar, config);
                }
            }
        }
    }

    fn try_fill_pending_order(order: &mut PendingEntryOrder, bar: BarTick) -> Option<f64> {
        if !bar.high.is_finite() || !bar.low.is_finite() {
            return None;
        }
        match (order.stop_price, order.limit_price) {
            (Some(sp), Some(lp)) => {
                // Stop-limit: stop must trigger first, then limit must touch.
                if !order.stop_triggered {
                    let triggered = match order.direction {
                        StrategyDirection::Long => bar.high >= sp,
                        StrategyDirection::Short => bar.low <= sp,
                    };
                    if !triggered {
                        return None;
                    }
                    order.stop_triggered = true;
                }
                let limit_hit = match order.direction {
                    StrategyDirection::Long => bar.low <= lp,
                    StrategyDirection::Short => bar.high >= lp,
                };
                limit_hit.then_some(lp)
            }
            (Some(sp), None) => {
                // Pure stop entry (respecting gap-through open).
                match order.direction {
                    StrategyDirection::Long if bar.high >= sp => {
                        let px = if bar.open.is_finite() && bar.open > sp {
                            bar.open
                        } else {
                            sp
                        };
                        Some(px)
                    }
                    StrategyDirection::Short if bar.low <= sp => {
                        let px = if bar.open.is_finite() && bar.open < sp {
                            bar.open
                        } else {
                            sp
                        };
                        Some(px)
                    }
                    _ => None,
                }
            }
            (None, Some(lp)) => {
                // Pure limit entry (respecting favorable gap open).
                match order.direction {
                    StrategyDirection::Long if bar.low <= lp => {
                        let px = if bar.open.is_finite() && bar.open < lp {
                            bar.open
                        } else {
                            lp
                        };
                        Some(px)
                    }
                    StrategyDirection::Short if bar.high >= lp => {
                        let px = if bar.open.is_finite() && bar.open > lp {
                            bar.open
                        } else {
                            lp
                        };
                        Some(px)
                    }
                    _ => None,
                }
            }
            (None, None) => None,
        }
    }

    fn check_pending_orders(&mut self, bar: BarTick, config: StrategyConfig) {
        if self.pending_orders.is_empty() {
            return;
        }
        let mut idx = 0;
        while idx < self.pending_orders.len() {
            let fill = Self::try_fill_pending_order(&mut self.pending_orders[idx], bar);
            if let Some(fill_px) = fill {
                let order = self.pending_orders.remove(idx);
                let _ = self.execute_entry_fill(
                    &order.id,
                    order.direction,
                    order.raw_qty,
                    fill_px,
                    order.oca_group.as_deref(),
                    bar,
                    config,
                );
                // Re-scan from 0 because an OCA cancellation may have removed earlier entries.
                idx = idx.min(self.pending_orders.len());
            } else {
                idx += 1;
            }
        }
    }

    fn check_brackets(&mut self, bar: BarTick, config: StrategyConfig) {
        if self.open_lots.is_empty() || !bar.high.is_finite() || !bar.low.is_finite() {
            return;
        }
        let mut remaining = Vec::with_capacity(self.open_lots.len());
        let lots = std::mem::take(&mut self.open_lots);
        for mut lot in lots {
            // Compute the pre-bar stop level (before this bar's high/low advances any trailing stop)
            // so gap-through open fills only trigger when the open actually gapped past the resting stop.
            let pre_bar_sl = match (lot.loss_price, lot.trail_offset, lot.trail_extreme) {
                (fixed, Some(offset), Some(ext)) if offset.is_finite() && offset > 0.0 => {
                    let prev_trail = match lot.direction {
                        StrategyDirection::Long => ext - offset,
                        StrategyDirection::Short => ext + offset,
                    };
                    Some(match fixed {
                        Some(f) => match lot.direction {
                            StrategyDirection::Long => f.max(prev_trail),
                            StrategyDirection::Short => f.min(prev_trail),
                        },
                        None => prev_trail,
                    })
                }
                (fixed, _, _) => fixed,
            };

            // Update trailing stop state if configured.
            let mut effective_sl = lot.loss_price;
            if let Some(offset) = lot.trail_offset
                && offset.is_finite()
                && offset > 0.0
            {
                let activated = match lot.trail_activation_price {
                    None => true,
                    Some(act) => match lot.direction {
                        StrategyDirection::Long => bar.high >= act,
                        StrategyDirection::Short => bar.low <= act,
                    },
                };
                if activated {
                    lot.trail_activation_price = None;
                    let new_extreme = match (lot.direction, lot.trail_extreme) {
                        (StrategyDirection::Long, Some(prev)) => prev.max(bar.high),
                        (StrategyDirection::Long, None) => bar.high,
                        (StrategyDirection::Short, Some(prev)) => prev.min(bar.low),
                        (StrategyDirection::Short, None) => bar.low,
                    };
                    lot.trail_extreme = Some(new_extreme);
                    let trail_sl = match lot.direction {
                        StrategyDirection::Long => new_extreme - offset,
                        StrategyDirection::Short => new_extreme + offset,
                    };
                    effective_sl = Some(match effective_sl {
                        Some(fixed_sl) => match lot.direction {
                            StrategyDirection::Long => fixed_sl.max(trail_sl),
                            StrategyDirection::Short => fixed_sl.min(trail_sl),
                        },
                        None => trail_sl,
                    });
                }
            }

            let hit_loss = effective_sl.is_some_and(|sl| match lot.direction {
                StrategyDirection::Long => bar.low <= sl,
                StrategyDirection::Short => bar.high >= sl,
            });
            let hit_profit = lot.profit_price.is_some_and(|tp| match lot.direction {
                StrategyDirection::Long => bar.high >= tp,
                StrategyDirection::Short => bar.low <= tp,
            });
            if hit_loss || hit_profit {
                let (fill_px, reason) = if hit_loss {
                    let sl = effective_sl.unwrap_or(bar.close);
                    let gapped = pre_bar_sl.is_some_and(|prior_sl| match lot.direction {
                        StrategyDirection::Long => bar.open.is_finite() && bar.open < prior_sl,
                        StrategyDirection::Short => bar.open.is_finite() && bar.open > prior_sl,
                    });
                    let px = if gapped { bar.open } else { sl };
                    (px, lot.exit_id.clone().unwrap_or_else(|| "SL".to_string()))
                } else {
                    let tp = lot.profit_price.unwrap_or(bar.close);
                    (tp, lot.exit_id.clone().unwrap_or_else(|| "TP".to_string()))
                };
                let trade = close_lot(lot, bar.idx, bar.ts, fill_px, reason, config);
                self.record_trade(trade);
            } else {
                remaining.push(lot);
            }
        }
        self.open_lots = remaining;
    }

    fn close_matching_lots(&mut self, id: &str, raw_px: f64, bar: BarTick, config: StrategyConfig) {
        let matched: Vec<OpenLot> = self
            .open_lots
            .extract_if(.., |lot| id.is_empty() || lot.entry_id == id)
            .collect();
        for lot in matched {
            let trade = close_lot(lot, bar.idx, bar.ts, raw_px, format!("Close:{id}"), config);
            self.record_trade(trade);
        }
    }

    fn close_all_lots(&mut self, raw_px: f64, bar: BarTick, config: StrategyConfig) {
        let lots = std::mem::take(&mut self.open_lots);
        for lot in lots {
            let trade = close_lot(lot, bar.idx, bar.ts, raw_px, "CloseAll".to_string(), config);
            self.record_trade(trade);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn submit_entry_command(
        &mut self,
        id: &str,
        direction: StrategyDirection,
        raw_qty: f64,
        limit_price: Option<f64>,
        stop_price: Option<f64>,
        oca_group: Option<&str>,
        bar: BarTick,
        config: StrategyConfig,
    ) {
        let valid_limit = limit_price.filter(|p| p.is_finite() && *p > 0.0);
        let valid_stop = stop_price.filter(|p| p.is_finite() && *p > 0.0);

        if valid_limit.is_none() && valid_stop.is_none() {
            // Market order.
            if config.process_orders_on_close {
                let _ = self
                    .execute_entry_fill(id, direction, raw_qty, bar.close, oca_group, bar, config);
            } else {
                self.pending_next_open
                    .push(DeferredOpenAction::MarketEntry {
                        id: id.to_string(),
                        direction,
                        raw_qty,
                        oca_group: oca_group.map(ToString::to_string),
                    });
            }
            return;
        }

        // Limit / stop / stop-limit order: replace any existing resting order with the same id.
        self.pending_orders.retain(|ord| ord.id != id);
        let mut order = PendingEntryOrder {
            id: id.to_string(),
            direction,
            raw_qty,
            limit_price: valid_limit,
            stop_price: valid_stop,
            stop_triggered: false,
            oca_group: oca_group.map(ToString::to_string),
        };
        if config.process_orders_on_close
            && let Some(fill_px) = Self::try_fill_pending_order(&mut order, bar)
        {
            let _ = self.execute_entry_fill(
                &order.id,
                order.direction,
                order.raw_qty,
                fill_px,
                order.oca_group.as_deref(),
                bar,
                config,
            );
            return;
        }
        if self.pending_orders.len() < MAX_PENDING_ORDERS {
            self.pending_orders.push(order);
        }
    }

    fn process_commands(
        &mut self,
        cmds: &[&StrategyCommand],
        bar: BarTick,
        config: StrategyConfig,
    ) {
        if !bar.close.is_finite() {
            return;
        }
        for cmd in cmds {
            match cmd {
                StrategyCommand::Entry {
                    id,
                    direction,
                    qty,
                    limit_price,
                    ..
                } => self.submit_entry_command(
                    id,
                    *direction,
                    *qty,
                    *limit_price,
                    None,
                    None,
                    bar,
                    config,
                ),
                StrategyCommand::EntryOrder {
                    id,
                    direction,
                    qty,
                    limit_price,
                    stop_price,
                    oca_group,
                    ..
                } => self.submit_entry_command(
                    id,
                    *direction,
                    *qty,
                    *limit_price,
                    *stop_price,
                    oca_group.as_deref(),
                    bar,
                    config,
                ),
                StrategyCommand::Exit {
                    id,
                    from_entry,
                    profit_price,
                    loss_price,
                    ..
                } => {
                    for lot in &mut self.open_lots {
                        if from_entry.is_empty() || lot.entry_id == *from_entry {
                            lot.profit_price = *profit_price;
                            lot.loss_price = *loss_price;
                            lot.exit_id = Some(id.clone());
                        }
                    }
                }
                StrategyCommand::ExitTrailing {
                    id,
                    from_entry,
                    profit_price,
                    loss_price,
                    trail_price,
                    trail_offset,
                    ..
                } => {
                    for lot in &mut self.open_lots {
                        if from_entry.is_empty() || lot.entry_id == *from_entry {
                            lot.profit_price = *profit_price;
                            lot.loss_price = *loss_price;
                            lot.trail_activation_price = *trail_price;
                            lot.trail_offset = *trail_offset;
                            lot.exit_id = Some(id.clone());
                        }
                    }
                }
                StrategyCommand::Close { id, .. } => {
                    if config.process_orders_on_close {
                        self.close_matching_lots(id, bar.close, bar, config);
                    } else {
                        self.pending_next_open
                            .push(DeferredOpenAction::Close { id: id.clone() });
                    }
                }
                StrategyCommand::CloseAll { .. } => {
                    if config.process_orders_on_close {
                        self.close_all_lots(bar.close, bar, config);
                    } else {
                        self.pending_next_open.push(DeferredOpenAction::CloseAll);
                    }
                }
                StrategyCommand::Cancel { id, .. } => {
                    self.pending_orders.retain(|ord| ord.id != *id);
                }
                StrategyCommand::CancelAll { .. } => {
                    self.pending_orders.clear();
                }
            }
        }
    }
}

fn estimate_bars_per_year(timestamps_unix_nanos: &[i64]) -> f64 {
    if timestamps_unix_nanos.len() < 2 {
        return 252.0;
    }
    let mut diffs: Vec<i64> = timestamps_unix_nanos
        .windows(2)
        .filter_map(|w| {
            let d = w[1].saturating_sub(w[0]);
            (d > 0).then_some(d)
        })
        .take(256)
        .collect();
    if diffs.is_empty() {
        return 252.0;
    }
    diffs.sort_unstable();
    let median_ns = diffs[diffs.len() / 2];
    // Bar spacing fits comfortably within f64's 52-bit mantissa (sub-millisecond precision is not
    // needed to classify a timeframe for annualization).
    #[allow(clippy::cast_precision_loss)]
    let median_secs = (median_ns as f64) / 1_000_000_000.0;
    if !median_secs.is_finite() || median_secs <= 0.0 {
        return 252.0;
    }
    // Daily bars (~18h to 48h): use standard 252 trading days/year.
    if (64_800.0..=172_800.0).contains(&median_secs) {
        return 252.0;
    }
    // Calendar annualization for intraday / multi-day timeframes, bounded to [1, 525_600].
    (365.25 * 86_400.0 / median_secs).clamp(1.0, 525_600.0)
}

fn compute_sharpe_and_sortino(equity: &[f64], bars_per_year: f64) -> (f64, f64) {
    if equity.len() < 3 {
        return (0.0, 0.0);
    }
    let mut returns = Vec::with_capacity(equity.len() - 1);
    for pair in equity.windows(2) {
        if pair[0] > 0.0 && pair[1].is_finite() {
            returns.push((pair[1] - pair[0]) / pair[0]);
        }
    }
    if returns.len() < 2 {
        return (0.0, 0.0);
    }
    let count = usize_to_f64(returns.len());
    let mean = returns.iter().sum::<f64>() / count;
    let var = returns
        .iter()
        .map(|r| {
            let d = r - mean;
            d * d
        })
        .sum::<f64>()
        / count;
    let std = var.sqrt();
    let ann = bars_per_year.max(1.0).sqrt();
    let sharpe = if std > 1e-12 { (mean / std) * ann } else { 0.0 };
    let downside_var = returns
        .iter()
        .map(|&r| if r < 0.0 { r * r } else { 0.0 })
        .sum::<f64>()
        / count;
    let downside_std = downside_var.sqrt();
    let sortino = if downside_std > 1e-12 {
        (mean / downside_std) * ann
    } else {
        0.0
    };
    (sharpe, sortino)
}

#[allow(clippy::too_many_arguments)]
fn finalize_strategy_report(
    initial_capital: f64,
    buy_and_hold_return_pct: f64,
    max_drawdown: f64,
    max_drawdown_pct: f64,
    open_profit: f64,
    bars_per_year: f64,
    equity_curve: Vec<f64>,
    state: StrategyEvalState,
) -> StrategyReport {
    let net_profit = state.realized_net_pnl;
    let net_profit_pct = (net_profit / initial_capital) * 100.0;
    let final_equity = equity_curve
        .last()
        .copied()
        .unwrap_or(initial_capital + net_profit + open_profit);

    let total_trades = state.total_trades;
    let winning_trades = state.winning_trades;
    let losing_trades = state.losing_trades;
    let gross_profit = state.gross_profit;
    let gross_loss = state.gross_loss;

    let profit_factor = if gross_loss > 0.0 {
        gross_profit / gross_loss
    } else if gross_profit > 0.0 {
        f64::INFINITY
    } else {
        0.0
    };
    let win_rate_pct = if total_trades > 0 {
        (usize_to_f64(winning_trades) / usize_to_f64(total_trades)) * 100.0
    } else {
        0.0
    };
    let avg_win = if winning_trades > 0 {
        gross_profit / usize_to_f64(winning_trades)
    } else {
        0.0
    };
    let avg_loss = if losing_trades > 0 {
        gross_loss / usize_to_f64(losing_trades)
    } else {
        0.0
    };
    let expectancy = if total_trades > 0 {
        (gross_profit - gross_loss) / usize_to_f64(total_trades)
    } else {
        0.0
    };

    let (sharpe_ratio, sortino_ratio) = compute_sharpe_and_sortino(&equity_curve, bars_per_year);

    StrategyReport {
        initial_capital,
        final_equity,
        net_profit,
        net_profit_pct,
        open_profit,
        gross_profit,
        gross_loss,
        profit_factor,
        max_drawdown,
        max_drawdown_pct,
        total_trades,
        winning_trades,
        losing_trades,
        win_rate_pct,
        avg_win,
        avg_loss,
        expectancy,
        sharpe_ratio,
        sortino_ratio,
        buy_and_hold_return_pct,
        trades_truncated: state.dropped_trades > 0,
        dropped_trades: state.dropped_trades,
        commands_truncated: false,
        equity_curve,
        trades: state.trades,
    }
}

/// Evaluates `commands` deterministically bar-by-bar over `bars` and computes a full
/// [`StrategyReport`].
#[must_use]
pub fn evaluate_strategy(
    bars: &StudySandboxColumnarBars,
    commands: &[StrategyCommand],
    config: StrategyConfig,
) -> StrategyReport {
    let n = bars.len();
    let initial_capital = if config.initial_capital.is_finite() && config.initial_capital > 0.0 {
        config.initial_capital
    } else {
        100_000.0
    };
    if n == 0 || commands.is_empty() {
        return StrategyReport {
            initial_capital,
            final_equity: initial_capital,
            ..StrategyReport::default()
        };
    }

    let mut by_bar: BTreeMap<usize, Vec<&StrategyCommand>> = BTreeMap::new();
    for cmd in commands {
        let bar_idx = match cmd {
            StrategyCommand::Entry { bar_index, .. }
            | StrategyCommand::EntryOrder { bar_index, .. }
            | StrategyCommand::Exit { bar_index, .. }
            | StrategyCommand::ExitTrailing { bar_index, .. }
            | StrategyCommand::Close { bar_index, .. }
            | StrategyCommand::CloseAll { bar_index }
            | StrategyCommand::Cancel { bar_index, .. }
            | StrategyCommand::CancelAll { bar_index } => *bar_index,
        };
        if bar_idx < n {
            by_bar.entry(bar_idx).or_default().push(cmd);
        }
    }

    let mut state = StrategyEvalState::new(initial_capital);
    let mut equity_curve: Vec<f64> = Vec::with_capacity(n);
    let mut peak_equity = initial_capital;
    let mut max_dd = 0.0_f64;
    let mut max_dd_pct = 0.0_f64;

    let first_close = fixed_point_to_f64(bars.close[0], bars.price_scale).unwrap_or(0.0);
    let last_close = fixed_point_to_f64(bars.close[n - 1], bars.price_scale).unwrap_or(0.0);
    let buy_and_hold_return_pct = if first_close > 0.0 && last_close > 0.0 {
        ((last_close - first_close) / first_close) * 100.0
    } else {
        0.0
    };

    for i in 0..n {
        let open = fixed_point_to_f64(bars.open[i], bars.price_scale).unwrap_or(f64::NAN);
        let high = fixed_point_to_f64(bars.high[i], bars.price_scale).unwrap_or(f64::NAN);
        let low = fixed_point_to_f64(bars.low[i], bars.price_scale).unwrap_or(f64::NAN);
        let close = fixed_point_to_f64(bars.close[i], bars.price_scale).unwrap_or(f64::NAN);
        let ts = bars.timestamps_unix_nanos[i];

        let bar = BarTick {
            idx: i,
            ts,
            open,
            high,
            low,
            close,
        };
        // 1. Fill deferred market orders from prior bar at this bar's open (`process_orders_on_close = false`).
        state.process_deferred_open_actions(bar, config);
        // 2. Check resting limit / stop / stop-limit entries against this bar's range.
        state.check_pending_orders(bar, config);
        // 3. Check protective brackets and trailing stops on open lots.
        state.check_brackets(bar, config);
        // 4. Process commands emitted on this bar.
        if let Some(cmds) = by_bar.get(&i) {
            state.process_commands(cmds, bar, config);
        }

        let equity = state.current_equity_at(close);
        equity_curve.push(equity);
        if equity > peak_equity {
            peak_equity = equity;
        }
        let dd = (peak_equity - equity).max(0.0);
        if dd > max_dd {
            max_dd = dd;
        }
        if peak_equity > 0.0 {
            let dd_pct = (dd / peak_equity) * 100.0;
            if dd_pct > max_dd_pct {
                max_dd_pct = dd_pct;
            }
        }
    }

    let open_profit = state.open_profit_at(last_close);
    let bars_per_year = estimate_bars_per_year(&bars.timestamps_unix_nanos);

    finalize_strategy_report(
        initial_capital,
        buy_and_hold_return_pct,
        max_dd,
        max_dd_pct,
        open_profit,
        bars_per_year,
        equity_curve,
        state,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_bars() -> StudySandboxColumnarBars {
        StudySandboxColumnarBars {
            price_scale: 2,
            quantity_scale: 0,
            timestamps_unix_nanos: vec![
                1_700_000_000_000_000_000,
                1_700_086_400_000_000_000,
                1_700_172_800_000_000_000,
                1_700_259_200_000_000_000,
                1_700_345_600_000_000_000,
            ],
            open: vec![10000, 10500, 11000, 10200, 10800],
            high: vec![10200, 10700, 11200, 10400, 11000],
            low: vec![9900, 10400, 10800, 9800, 10600],
            close: vec![10000, 10600, 11000, 10000, 10800],
            volume: vec![100; 5],
        }
    }

    #[test]
    fn golden_strategy_backtest_computes_exact_pnl_commission_slippage_and_drawdown() {
        let bars = sample_bars();
        let commands = vec![
            StrategyCommand::Entry {
                bar_index: 0,
                id: "L1".to_string(),
                direction: StrategyDirection::Long,
                qty: 10.0,
                limit_price: None,
            },
            StrategyCommand::Close {
                bar_index: 2,
                id: "L1".to_string(),
            },
            StrategyCommand::Entry {
                bar_index: 2,
                id: "S1".to_string(),
                direction: StrategyDirection::Short,
                qty: 10.0,
                limit_price: None,
            },
            StrategyCommand::Exit {
                bar_index: 2,
                id: "TP_S1".to_string(),
                from_entry: "S1".to_string(),
                profit_price: Some(100.0),
                loss_price: Some(115.0),
            },
        ];
        let config = StrategyConfig {
            initial_capital: 10_000.0,
            commission_bps: 10.0, // 0.10% per side
            slippage_ticks: 0.0,
            tick_size: 0.01,
            ..StrategyConfig::default()
        };

        let report = evaluate_strategy(&bars, &commands, config);
        assert_eq!(report.total_trades, 2);
        assert_eq!(report.winning_trades, 2);
        assert_eq!(report.losing_trades, 0);
        assert!((report.win_rate_pct - 100.0).abs() < 1e-9);
        // Trade 1: Long 10 @ 100 -> 110 = +100 gross, comm = (1000 + 1100) * 0.001 = 2.10 -> 97.90
        assert!((report.trades[0].gross_pnl - 100.0).abs() < 1e-6);
        assert!((report.trades[0].commission - 2.10).abs() < 1e-6);
        assert!((report.trades[0].net_pnl - 97.90).abs() < 1e-6);
        // Trade 2: Short 10 @ 110 -> TP hit at bar 3 (low=98 <= 100) @ 100 = +100 gross, comm = 2.10 -> 97.90
        assert_eq!(report.trades[1].exit_bar, 3);
        assert!((report.trades[1].net_pnl - 97.90).abs() < 1e-6);
        assert!((report.net_profit - 195.80).abs() < 1e-6);
        assert!((report.open_profit - 0.0).abs() < 1e-9);
        assert!((report.final_equity - (10_000.0 + 195.80)).abs() < 1e-6);
        assert!((report.buy_and_hold_return_pct - 8.0).abs() < 1e-6);
    }

    #[test]
    fn process_orders_on_close_false_fills_at_next_bar_open() {
        let bars = sample_bars();
        // Signal on bar 0 -> fills at bar 1 open (105.00).
        // Close on bar 2 -> fills at bar 3 open (102.00).
        let commands = vec![
            StrategyCommand::Entry {
                bar_index: 0,
                id: "L1".to_string(),
                direction: StrategyDirection::Long,
                qty: 10.0,
                limit_price: None,
            },
            StrategyCommand::Close {
                bar_index: 2,
                id: "L1".to_string(),
            },
        ];
        let config = StrategyConfig {
            initial_capital: 10_000.0,
            process_orders_on_close: false,
            ..StrategyConfig::default()
        };
        let report = evaluate_strategy(&bars, &commands, config);
        assert_eq!(report.total_trades, 1);
        assert_eq!(report.trades[0].entry_bar, 1);
        assert!((report.trades[0].entry_price - 105.0).abs() < 1e-6);
        assert_eq!(report.trades[0].exit_bar, 3);
        assert!((report.trades[0].exit_price - 102.0).abs() < 1e-6);
        assert!((report.net_profit - (-30.0)).abs() < 1e-6);
    }

    #[test]
    fn net_profit_excludes_open_unrealized_pnl_while_final_equity_includes_it() {
        let bars = sample_bars();
        // Open Long 10 @ bar 0 close (100.00), never close. Final bar 4 close is 108.00 (+80 unrealized).
        let commands = vec![StrategyCommand::Entry {
            bar_index: 0,
            id: "OpenLong".to_string(),
            direction: StrategyDirection::Long,
            qty: 10.0,
            limit_price: None,
        }];
        let config = StrategyConfig {
            initial_capital: 10_000.0,
            ..StrategyConfig::default()
        };
        let report = evaluate_strategy(&bars, &commands, config);
        assert_eq!(report.total_trades, 0);
        assert!((report.net_profit - 0.0).abs() < 1e-9);
        assert!((report.net_profit_pct - 0.0).abs() < 1e-9);
        assert!((report.open_profit - 80.0).abs() < 1e-6);
        assert!((report.final_equity - 10_080.0).abs() < 1e-6);
    }

    #[test]
    fn pyramiding_tracks_per_entry_lots_and_emits_individual_trades() {
        let bars = sample_bars();
        let commands = vec![
            StrategyCommand::Entry {
                bar_index: 0,
                id: "L1".to_string(),
                direction: StrategyDirection::Long,
                qty: 2.0,
                limit_price: None,
            },
            StrategyCommand::Entry {
                bar_index: 1,
                id: "L2".to_string(),
                direction: StrategyDirection::Long,
                qty: 3.0,
                limit_price: None,
            },
            StrategyCommand::CloseAll { bar_index: 2 },
        ];
        let config = StrategyConfig {
            initial_capital: 10_000.0,
            pyramiding: 2,
            ..StrategyConfig::default()
        };
        let report = evaluate_strategy(&bars, &commands, config);
        assert_eq!(report.total_trades, 2);
        assert_eq!(report.trades[0].entry_id, "L1");
        assert!((report.trades[0].entry_price - 100.0).abs() < 1e-6);
        assert!((report.trades[0].net_pnl - 20.0).abs() < 1e-6);
        assert_eq!(report.trades[1].entry_id, "L2");
        assert!((report.trades[1].entry_price - 106.0).abs() < 1e-6);
        assert!((report.trades[1].net_pnl - 12.0).abs() < 1e-6);
        assert!((report.net_profit - 32.0).abs() < 1e-6);
    }

    #[test]
    fn resting_stop_limit_oca_and_trailing_stop_execute_deterministically() {
        let bars = StudySandboxColumnarBars {
            price_scale: 2,
            quantity_scale: 0,
            timestamps_unix_nanos: (0..5).map(|i| (i + 1) * 86_400_000_000_000).collect(),
            open: vec![10000, 10100, 10500, 11000, 10600],
            high: vec![10200, 10600, 11200, 11100, 10700],
            low: vec![9900, 10000, 10400, 10600, 10300],
            close: vec![10100, 10500, 11000, 10700, 10400],
            volume: vec![100; 5],
        };
        // Place two OCA resting breakout orders on bar 0:
        // - Long stop @ 105.00 (fills on bar 1 when high=106 >= 105)
        // - Short stop @ 98.00 (cancelled by OCA when Long fills)
        // Attach a trailing stop with offset 3.00 on bar 1.
        // Bar 2 high=112 -> trail SL = 109.00, bar 2 low=104 <= 109 -> exits at 109.00!
        let commands = vec![
            StrategyCommand::EntryOrder {
                bar_index: 0,
                id: "BreakLong".to_string(),
                direction: StrategyDirection::Long,
                qty: 5.0,
                limit_price: None,
                stop_price: Some(105.0),
                oca_group: Some("BRK".to_string()),
            },
            StrategyCommand::EntryOrder {
                bar_index: 0,
                id: "BreakShort".to_string(),
                direction: StrategyDirection::Short,
                qty: 5.0,
                limit_price: None,
                stop_price: Some(98.0),
                oca_group: Some("BRK".to_string()),
            },
            StrategyCommand::ExitTrailing {
                bar_index: 1,
                id: "Trail".to_string(),
                from_entry: "BreakLong".to_string(),
                profit_price: None,
                loss_price: None,
                trail_price: None,
                trail_offset: Some(3.0),
            },
        ];
        let report = evaluate_strategy(&bars, &commands, StrategyConfig::default());
        assert_eq!(report.total_trades, 1);
        assert_eq!(report.trades[0].entry_id, "BreakLong");
        assert_eq!(report.trades[0].entry_bar, 1);
        assert!((report.trades[0].entry_price - 105.0).abs() < 1e-6);
        assert_eq!(report.trades[0].exit_bar, 2);
        assert!((report.trades[0].exit_price - 109.0).abs() < 1e-6);
        assert!((report.net_profit - 20.0).abs() < 1e-6);
    }

    #[test]
    fn percent_of_equity_sizing_and_margin_guard_prevent_overleverage() {
        let bars = sample_bars();
        // 50% of 10,000 equity at price 100 = qty 50.
        // Second entry requesting 80% of equity with 100% cash margin_ratio=Some(1.0) must be rejected.
        let commands = vec![
            StrategyCommand::Entry {
                bar_index: 0,
                id: "L1".to_string(),
                direction: StrategyDirection::Long,
                qty: 50.0,
                limit_price: None,
            },
            StrategyCommand::Entry {
                bar_index: 1,
                id: "L2".to_string(),
                direction: StrategyDirection::Long,
                qty: 80.0,
                limit_price: None,
            },
            StrategyCommand::CloseAll { bar_index: 2 },
        ];
        let config = StrategyConfig {
            initial_capital: 10_000.0,
            pyramiding: 2,
            qty_type: StrategyQtyType::PercentOfEquity,
            margin_ratio: Some(1.0),
            ..StrategyConfig::default()
        };
        let report = evaluate_strategy(&bars, &commands, config);
        assert_eq!(report.total_trades, 1);
        assert!((report.trades[0].qty - 50.0).abs() < 1e-6);
        assert!((report.net_profit - 500.0).abs() < 1e-6);
    }

    #[test]
    fn sharpe_and_sortino_annualize_by_actual_bar_timeframe() {
        let daily_bars = sample_bars();
        let mut hourly_bars = sample_bars();
        hourly_bars.timestamps_unix_nanos = (0..5)
            .map(|i| 1_700_000_000_000_000_000 + i * 3_600_000_000_000)
            .collect();
        let cmds = vec![
            StrategyCommand::Entry {
                bar_index: 0,
                id: "L1".to_string(),
                direction: StrategyDirection::Long,
                qty: 10.0,
                limit_price: None,
            },
            StrategyCommand::Close {
                bar_index: 4,
                id: "L1".to_string(),
            },
        ];
        let daily = evaluate_strategy(&daily_bars, &cmds, StrategyConfig::default());
        let hourly = evaluate_strategy(&hourly_bars, &cmds, StrategyConfig::default());
        assert!(hourly.sharpe_ratio > daily.sharpe_ratio * 3.0);
        assert!(hourly.sortino_ratio > daily.sortino_ratio * 3.0);
    }
}
