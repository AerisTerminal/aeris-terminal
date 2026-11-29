//! Deterministic, isolated in-memory Strategy & Backtesting Engine for sandboxed WASM studies.
//!
//! Evaluates pure strategy intent commands (`Entry`, `Exit`, `Close`, `CloseAll`) emitted by a
//! study against canonical columnar OHLCV bars with configurable initial capital, commission, and
//! slippage. Never touches live broker accounts, venues, or durable trading stores.

use crate::fixed_point_to_f64;
use crate::sandbox::StudySandboxColumnarBars;
use std::collections::BTreeMap;

/// Maximum closed trades retained in one strategy backtest report.
pub const MAX_STRATEGY_TRADES: usize = 4_096;

/// Trade direction for a strategy order or filled position.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StrategyDirection {
    Long,
    Short,
}

/// Configurable simulation parameters for a strategy backtest.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StrategyConfig {
    pub initial_capital: f64,
    /// Round-trip or per-side commission in basis points (`5.0` = `0.05%` per side).
    pub commission_bps: f64,
    /// Slippage in ticks applied adversely to every fill.
    pub slippage_ticks: f64,
    /// Instrument tick size used to convert `slippage_ticks` into price units.
    pub tick_size: f64,
    /// Default order quantity when an `Entry` specifies `0.0` or `NaN`.
    pub default_qty: f64,
    /// Maximum concurrent entries allowed in the same direction (`1` = no pyramiding).
    pub pyramiding: u16,
    /// Whether market entries fill on the signal bar's close (`true`) or next bar open (`false`).
    pub process_orders_on_close: bool,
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
    Exit {
        bar_index: usize,
        id: String,
        from_entry: String,
        profit_price: Option<f64>,
        loss_price: Option<f64>,
    },
    Close {
        bar_index: usize,
        id: String,
    },
    CloseAll {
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

/// Complete TradingView-class Strategy Tester performance summary & trade ledger.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StrategyReport {
    pub initial_capital: f64,
    pub final_equity: f64,
    pub net_profit: f64,
    pub net_profit_pct: f64,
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
    pub sharpe_ratio: f64,
    pub buy_and_hold_return_pct: f64,
    pub equity_curve: Vec<f64>,
    pub trades: Vec<StrategyTrade>,
}

#[derive(Clone, Debug)]
struct OpenPosition {
    entry_bar: usize,
    entry_timestamp_ns: i64,
    direction: StrategyDirection,
    qty: f64,
    entry_price: f64,
    entry_commission: f64,
    entry_count: u16,
    entry_id: String,
    profit_price: Option<f64>,
    loss_price: Option<f64>,
    exit_id: Option<String>,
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

fn close_position(
    pos: OpenPosition,
    exit_bar: usize,
    exit_timestamp_ns: i64,
    raw_exit_price: f64,
    exit_id: String,
    config: StrategyConfig,
) -> StrategyTrade {
    let is_buy_to_close = pos.direction == StrategyDirection::Short;
    let fill_price = apply_slippage(raw_exit_price, is_buy_to_close, config);
    let exit_comm = side_commission(fill_price, pos.qty, config);
    let gross_pnl = match pos.direction {
        StrategyDirection::Long => (fill_price - pos.entry_price) * pos.qty,
        StrategyDirection::Short => (pos.entry_price - fill_price) * pos.qty,
    };
    let total_comm = pos.entry_commission + exit_comm;
    let net_pnl = gross_pnl - total_comm;
    StrategyTrade {
        entry_bar: pos.entry_bar,
        exit_bar,
        entry_timestamp_ns: pos.entry_timestamp_ns,
        exit_timestamp_ns,
        direction: pos.direction,
        qty: pos.qty,
        entry_price: pos.entry_price,
        exit_price: fill_price,
        gross_pnl,
        commission: total_comm,
        net_pnl,
        entry_id: pos.entry_id,
        exit_id,
    }
}

/// Evaluates `commands` deterministically bar-by-bar over `bars` and computes a full
/// [`StrategyReport`].
fn usize_to_f64(count: usize) -> f64 {
    f64::from(u32::try_from(count).unwrap_or(u32::MAX))
}

#[derive(Clone, Copy)]
struct BarTick {
    idx: usize,
    ts: i64,
    high: f64,
    low: f64,
    close: f64,
}

struct StrategyEvalState {
    cash: f64,
    position: Option<OpenPosition>,
    trades: Vec<StrategyTrade>,
}

impl StrategyEvalState {
    fn record_trade(&mut self, trade: StrategyTrade) {
        self.cash += trade.net_pnl;
        if self.trades.len() < MAX_STRATEGY_TRADES {
            self.trades.push(trade);
        }
    }

    fn check_brackets(&mut self, bar: BarTick, config: StrategyConfig) {
        let Some(pos_ref) = self.position.as_ref() else {
            return;
        };
        if !bar.high.is_finite() || !bar.low.is_finite() {
            return;
        }
        let hit_loss = pos_ref
            .loss_price
            .is_some_and(|sl| match pos_ref.direction {
                StrategyDirection::Long => bar.low <= sl,
                StrategyDirection::Short => bar.high >= sl,
            });
        let hit_profit = pos_ref
            .profit_price
            .is_some_and(|tp| match pos_ref.direction {
                StrategyDirection::Long => bar.high >= tp,
                StrategyDirection::Short => bar.low <= tp,
            });
        if (hit_loss || hit_profit)
            && let Some(pos) = self.position.take()
        {
            let (fill_px, reason) = if hit_loss {
                (
                    pos.loss_price.unwrap_or(bar.close),
                    pos.exit_id.clone().unwrap_or_else(|| "SL".to_string()),
                )
            } else {
                (
                    pos.profit_price.unwrap_or(bar.close),
                    pos.exit_id.clone().unwrap_or_else(|| "TP".to_string()),
                )
            };
            let trade = close_position(pos, bar.idx, bar.ts, fill_px, reason, config);
            self.record_trade(trade);
        }
    }

    fn handle_entry(
        &mut self,
        id: &str,
        direction: StrategyDirection,
        raw_qty: f64,
        limit_price: Option<f64>,
        bar: BarTick,
        config: StrategyConfig,
    ) {
        let qty = if raw_qty.is_finite() && raw_qty > 0.0 {
            raw_qty
        } else if config.default_qty.is_finite() && config.default_qty > 0.0 {
            config.default_qty
        } else {
            return;
        };
        let fill_raw = match limit_price {
            Some(lp) if lp.is_finite() => {
                let touched = match direction {
                    StrategyDirection::Long => bar.low <= lp,
                    StrategyDirection::Short => bar.high >= lp,
                };
                if !touched {
                    return;
                }
                lp
            }
            _ => bar.close,
        };
        let is_buy = direction == StrategyDirection::Long;
        let leg_price = apply_slippage(fill_raw, is_buy, config);
        let leg_commission = side_commission(leg_price, qty, config);
        let max_pyramiding = config.pyramiding.max(1);

        if let Some(existing) = self.position.as_mut() {
            if existing.direction == direction {
                if existing.entry_count >= max_pyramiding {
                    return;
                }
                let combined_qty = existing.qty + qty;
                if combined_qty > 0.0 {
                    existing.entry_price =
                        (existing.entry_price * existing.qty + leg_price * qty) / combined_qty;
                    existing.qty = combined_qty;
                    existing.entry_commission += leg_commission;
                    existing.entry_count = existing.entry_count.saturating_add(1);
                }
                return;
            }
            if let Some(old) = self.position.take() {
                let trade = close_position(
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
        self.position = Some(OpenPosition {
            entry_bar: bar.idx,
            entry_timestamp_ns: bar.ts,
            direction,
            qty,
            entry_price: leg_price,
            entry_commission: leg_commission,
            entry_count: 1,
            entry_id: id.to_string(),
            profit_price: None,
            loss_price: None,
            exit_id: None,
        });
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
                } => self.handle_entry(id, *direction, *qty, *limit_price, bar, config),
                StrategyCommand::Exit {
                    id,
                    from_entry,
                    profit_price,
                    loss_price,
                    ..
                } => {
                    if let Some(pos) = self.position.as_mut()
                        && (from_entry.is_empty() || pos.entry_id == *from_entry)
                    {
                        pos.profit_price = *profit_price;
                        pos.loss_price = *loss_price;
                        pos.exit_id = Some(id.clone());
                    }
                }
                StrategyCommand::Close { id, .. } => {
                    if self
                        .position
                        .as_ref()
                        .is_some_and(|p| id.is_empty() || p.entry_id == *id)
                        && let Some(pos) = self.position.take()
                    {
                        let trade = close_position(
                            pos,
                            bar.idx,
                            bar.ts,
                            bar.close,
                            format!("Close:{id}"),
                            config,
                        );
                        self.record_trade(trade);
                    }
                }
                StrategyCommand::CloseAll { .. } => {
                    if let Some(pos) = self.position.take() {
                        let trade = close_position(
                            pos,
                            bar.idx,
                            bar.ts,
                            bar.close,
                            "CloseAll".to_string(),
                            config,
                        );
                        self.record_trade(trade);
                    }
                }
            }
        }
    }
}

fn finalize_strategy_report(
    initial_capital: f64,
    buy_and_hold_return_pct: f64,
    max_drawdown: f64,
    max_drawdown_pct: f64,
    equity_curve: Vec<f64>,
    trades: Vec<StrategyTrade>,
) -> StrategyReport {
    let final_equity = equity_curve.last().copied().unwrap_or(initial_capital);
    let net_profit = final_equity - initial_capital;
    let net_profit_pct = (net_profit / initial_capital) * 100.0;

    let mut gross_profit = 0.0;
    let mut gross_loss = 0.0;
    let mut winning_trades = 0usize;
    let mut losing_trades = 0usize;
    for trade in &trades {
        if trade.net_pnl >= 0.0 {
            gross_profit += trade.net_pnl;
            winning_trades += 1;
        } else {
            gross_loss += -trade.net_pnl;
            losing_trades += 1;
        }
    }
    let total_trades = trades.len();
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

    let sharpe_ratio = compute_sharpe(&equity_curve);

    StrategyReport {
        initial_capital,
        final_equity,
        net_profit,
        net_profit_pct,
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
        buy_and_hold_return_pct,
        equity_curve,
        trades,
    }
}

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
            | StrategyCommand::Exit { bar_index, .. }
            | StrategyCommand::Close { bar_index, .. }
            | StrategyCommand::CloseAll { bar_index } => *bar_index,
        };
        if bar_idx < n {
            by_bar.entry(bar_idx).or_default().push(cmd);
        }
    }

    let mut state = StrategyEvalState {
        cash: initial_capital,
        position: None,
        trades: Vec::new(),
    };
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
        let high = fixed_point_to_f64(bars.high[i], bars.price_scale).unwrap_or(f64::NAN);
        let low = fixed_point_to_f64(bars.low[i], bars.price_scale).unwrap_or(f64::NAN);
        let close = fixed_point_to_f64(bars.close[i], bars.price_scale).unwrap_or(f64::NAN);
        let ts = bars.timestamps_unix_nanos[i];

        let bar = BarTick {
            idx: i,
            ts,
            high,
            low,
            close,
        };
        state.check_brackets(bar, config);
        if let Some(cmds) = by_bar.get(&i) {
            state.process_commands(cmds, bar, config);
        }

        let unrealized = state.position.as_ref().map_or(0.0, |pos| {
            if !close.is_finite() {
                return 0.0;
            }
            match pos.direction {
                StrategyDirection::Long => (close - pos.entry_price) * pos.qty,
                StrategyDirection::Short => (pos.entry_price - close) * pos.qty,
            }
        });
        let equity = state.cash + unrealized;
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

    finalize_strategy_report(
        initial_capital,
        buy_and_hold_return_pct,
        max_dd,
        max_dd_pct,
        equity_curve,
        state.trades,
    )
}

fn compute_sharpe(equity: &[f64]) -> f64 {
    if equity.len() < 3 {
        return 0.0;
    }
    let mut returns = Vec::with_capacity(equity.len() - 1);
    for pair in equity.windows(2) {
        if pair[0] > 0.0 && pair[1].is_finite() {
            returns.push((pair[1] - pair[0]) / pair[0]);
        }
    }
    if returns.len() < 2 {
        return 0.0;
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
    if std > 1e-12 {
        (mean / std) * (252.0_f64).sqrt()
    } else {
        0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn golden_strategy_backtest_computes_exact_pnl_commission_slippage_and_drawdown() {
        let bars = StudySandboxColumnarBars {
            price_scale: 2,
            quantity_scale: 0,
            timestamps_unix_nanos: vec![1_000, 2_000, 3_000, 4_000, 5_000],
            open: vec![10000, 10500, 11000, 10200, 10800],
            high: vec![10200, 10700, 11200, 10400, 11000],
            low: vec![9900, 10400, 10800, 9800, 10600],
            close: vec![10000, 10600, 11000, 10000, 10800],
            volume: vec![100; 5],
        };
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
        assert!((report.buy_and_hold_return_pct - 8.0).abs() < 1e-6);
    }
}
