//! Built-in strategy models and parameter sweeps evaluated via `aeris_study_sdk::strategy::evaluate_strategy`.

use aeris_study_sdk::sandbox::StudySandboxColumnarBars;
use aeris_study_sdk::strategy::{
    StrategyCommand, StrategyConfig, StrategyDirection, StrategyReport, evaluate_strategy,
};

mod ta {
    #[allow(clippy::cast_precision_loss)] // period is a small window length, exact in f64.
    pub(super) fn sma(src: &[f64], period: usize) -> Vec<f64> {
        let n = src.len();
        let mut out = vec![f64::NAN; n];
        if period == 0 || n < period {
            return out;
        }
        let mut sum = 0.0;
        for i in 0..n {
            sum += src[i];
            if i >= period {
                sum -= src[i - period];
            }
            if i + 1 >= period {
                out[i] = sum / period as f64;
            }
        }
        out
    }

    #[allow(clippy::cast_precision_loss)] // period is a small window length, exact in f64.
    pub(super) fn ema(src: &[f64], period: usize) -> Vec<f64> {
        let n = src.len();
        let mut out = vec![f64::NAN; n];
        if period == 0 || n < period {
            return out;
        }
        let sum: f64 = src[..period].iter().sum();
        let mut prev = sum / period as f64;
        out[period - 1] = prev;
        let alpha = 2.0 / (period as f64 + 1.0);
        for i in period..n {
            prev = alpha * src[i] + (1.0 - alpha) * prev;
            out[i] = prev;
        }
        out
    }

    pub(super) fn atr(high: &[f64], low: &[f64], close: &[f64], period: usize) -> Vec<f64> {
        let n = high.len().min(low.len()).min(close.len());
        let mut tr = vec![0.0; n];
        if n == 0 {
            return tr;
        }
        tr[0] = high[0] - low[0];
        for i in 1..n {
            let hl = high[i] - low[i];
            let hc = (high[i] - close[i - 1]).abs();
            let lc = (low[i] - close[i - 1]).abs();
            tr[i] = hl.max(hc).max(lc);
        }
        super::rma(&tr, period)
    }
}

#[derive(Clone, Debug)]
pub(super) struct StrategyRun {
    pub name: String,
    pub report: StrategyReport,
}

pub(super) struct BarSlices {
    pub open: Vec<f64>,
    pub high: Vec<f64>,
    pub low: Vec<f64>,
    pub close: Vec<f64>,
    pub volume: Vec<f64>,
}

#[allow(clippy::cast_precision_loss)] // bar prices/volumes are small enough to stay exact in f64.
pub(super) fn columnar_to_f64(bars: &StudySandboxColumnarBars) -> BarSlices {
    let p_div = 10_f64.powi(i32::from(bars.price_scale));
    let q_div = 10_f64.powi(i32::from(bars.quantity_scale));
    let n = bars.len();
    let mut open = Vec::with_capacity(n);
    let mut high = Vec::with_capacity(n);
    let mut low = Vec::with_capacity(n);
    let mut close = Vec::with_capacity(n);
    let mut volume = Vec::with_capacity(n);
    for i in 0..n {
        open.push(bars.open[i] as f64 / p_div);
        high.push(bars.high[i] as f64 / p_div);
        low.push(bars.low[i] as f64 / p_div);
        close.push(bars.close[i] as f64 / p_div);
        volume.push(bars.volume[i] as f64 / q_div);
    }
    BarSlices {
        open,
        high,
        low,
        close,
        volume,
    }
}

fn dmi(
    high: &[f64],
    low: &[f64],
    close: &[f64],
    di_len: usize,
    adx_len: usize,
) -> (Vec<f64>, Vec<f64>, Vec<f64>) {
    let n = high.len().min(low.len()).min(close.len());
    let mut tr = vec![0.0; n];
    let mut plus_dm = vec![0.0; n];
    let mut minus_dm = vec![0.0; n];
    for i in 1..n {
        let hl = high[i] - low[i];
        let hc = (high[i] - close[i - 1]).abs();
        let lc = (low[i] - close[i - 1]).abs();
        tr[i] = hl.max(hc).max(lc);
        let up = high[i] - high[i - 1];
        let down = low[i - 1] - low[i];
        if up > down && up > 0.0 {
            plus_dm[i] = up;
        }
        if down > up && down > 0.0 {
            minus_dm[i] = down;
        }
    }
    let tr_s = rma(&tr, di_len);
    let p_s = rma(&plus_dm, di_len);
    let m_s = rma(&minus_dm, di_len);
    let mut pdi = vec![f64::NAN; n];
    let mut mdi = vec![f64::NAN; n];
    let mut dx = vec![f64::NAN; n];
    for i in 0..n {
        if tr_s[i].is_finite() && tr_s[i] > 0.0 {
            pdi[i] = 100.0 * p_s[i] / tr_s[i];
            mdi[i] = 100.0 * m_s[i] / tr_s[i];
            let sum = pdi[i] + mdi[i];
            if sum > 0.0 {
                dx[i] = 100.0 * (pdi[i] - mdi[i]).abs() / sum;
            }
        }
    }
    let adx = rma(&dx, adx_len);
    (adx, pdi, mdi)
}

#[allow(clippy::cast_precision_loss)] // period is a small window length, exact in f64.
fn rma(src: &[f64], period: usize) -> Vec<f64> {
    let n = src.len();
    let mut out = vec![f64::NAN; n];
    if period == 0 || n < period {
        return out;
    }
    let mut sum = 0.0;
    let mut count = 0usize;
    let mut start_idx = None;
    for (i, &val) in src.iter().enumerate() {
        if val.is_finite() {
            sum += val;
            count += 1;
            if count == period {
                out[i] = sum / period as f64;
                start_idx = Some(i);
                break;
            }
        } else {
            sum = 0.0;
            count = 0;
        }
    }
    let Some(first) = start_idx else {
        return out;
    };
    let alpha = 1.0 / period as f64;
    let mut prev = out[first];
    for i in (first + 1)..n {
        if src[i].is_finite() {
            prev = alpha * src[i] + (1.0 - alpha) * prev;
            out[i] = prev;
        }
    }
    out
}

fn push_entry(
    cmds: &mut Vec<StrategyCommand>,
    bar_index: usize,
    id: &str,
    is_long: bool,
    qty: f64,
) {
    cmds.push(StrategyCommand::Entry {
        bar_index,
        id: id.to_string(),
        direction: if is_long {
            StrategyDirection::Long
        } else {
            StrategyDirection::Short
        },
        qty,
        limit_price: None,
    });
}

fn push_exit(
    cmds: &mut Vec<StrategyCommand>,
    bar_index: usize,
    from_entry: &str,
    tp: Option<f64>,
    sl: Option<f64>,
) {
    cmds.push(StrategyCommand::Exit {
        bar_index,
        id: format!("Exit{from_entry}"),
        from_entry: from_entry.to_string(),
        profit_price: tp,
        loss_price: sl,
    });
}

fn push_close(cmds: &mut Vec<StrategyCommand>, bar_index: usize, id: &str) {
    cmds.push(StrategyCommand::Close {
        bar_index,
        id: id.to_string(),
    });
}

#[allow(clippy::too_many_lines)] // one dispatch arm per named strategy/sweep mode; splitting would scatter the mode list.
pub(super) fn run_named_strategies(
    mode: &str,
    columnar: &StudySandboxColumnarBars,
    s: &BarSlices,
    config: StrategyConfig,
) -> Vec<StrategyRun> {
    let mut runs = Vec::new();
    let run_one = |name: &str, cmds: Vec<StrategyCommand>| -> StrategyRun {
        StrategyRun {
            name: name.to_string(),
            report: evaluate_strategy(columnar, &cmds, config),
        }
    };

    match mode {
        "ema10_20_65" => {
            runs.push(run_one(
                "EMA_10_20_65_RR1.8_FL0.60%",
                eval_ema_stack(s, 10, 20, 65, 1.8, 0.006, 2, config.initial_capital),
            ));
            runs.push(run_one(
                "EMA_10_20_65_RR2.0_FL0.40%",
                eval_ema_stack(s, 10, 20, 65, 2.0, 0.004, 2, config.initial_capital),
            ));
            runs.push(run_one(
                "EMA_10_20_65_RR2.5_FL0.40%",
                eval_ema_stack(s, 10, 20, 65, 2.5, 0.004, 2, config.initial_capital),
            ));
            runs.push(run_one(
                "Raschke_ADX24_RR2.5",
                eval_raschke_holy_grail(s, 24.0, 2.5, 0.0028, config.initial_capital),
            ));
        }
        "raschke" => {
            runs.push(run_one(
                "Raschke_HolyGrail_RR2.2",
                eval_raschke_holy_grail(s, 20.0, 2.2, 0.0028, config.initial_capital),
            ));
        }
        "qullamaggie" => {
            runs.push(run_one(
                "Qullamaggie_10_20_50",
                eval_qullamaggie(s, 0.95, 1.15, config.initial_capital),
            ));
        }
        "turtle" => {
            runs.push(run_one(
                "Turtle_20_10_Donchian",
                eval_turtle_donchian(s, 20, 10, 2.0, config.initial_capital),
            ));
        }
        "quant_ou" => {
            runs.push(run_one(
                "Quant_OU_Velocity",
                eval_quant_ou(s, 1.8, 0.0014, config.initial_capital),
            ));
        }
        "final" => {
            runs.push(run_one(
                "ST_f2.5_adx22_rr2.0_fl0.5",
                eval_supertrend_pb(s, 2.5, 10, 22.0, 2.0, 0.005, config.initial_capital),
            ));
            runs.push(run_one(
                "ST_f2.5_adx18_rr2.2_fl0.4",
                eval_supertrend_pb(s, 2.5, 10, 18.0, 2.2, 0.004, config.initial_capital),
            ));
        }
        "supertrend_sweep" => {
            for &factor in &[2.0, 2.5, 3.0] {
                for &adx_min in &[16.0, 18.0, 20.0, 22.0] {
                    for &rr in &[2.0, 2.2, 2.5] {
                        for &floor in &[0.003, 0.004, 0.005] {
                            runs.push(run_one(
                                &format!(
                                    "ST_f{factor:.1}_adx{adx_min:.0}_rr{rr:.1}_fl{:.1}",
                                    floor * 100.0
                                ),
                                eval_supertrend_pb(
                                    s,
                                    factor,
                                    10,
                                    adx_min,
                                    rr,
                                    floor,
                                    config.initial_capital,
                                ),
                            ));
                        }
                    }
                }
            }
        }
        "invent" => {
            // Model A: EMA 10/20/65 + ADX Gate + Ribbon Spread
            for &adx_min in &[18.0, 22.0, 25.0] {
                for &rr in &[2.0, 2.5] {
                    runs.push(run_one(
                        &format!("EMA_ADX{adx_min:.0}_Spr_rr{rr:.1}"),
                        eval_ema_adx_spread(s, adx_min, 0.8, rr, 0.004, config.initial_capital),
                    ));
                }
            }
            // Model B: Macro EMA(50/200) + Fast Pullback(10/20) + ADX
            for &rr in &[2.0, 2.5] {
                runs.push(run_one(
                    &format!("HTF_50_200_PB_rr{rr:.1}"),
                    eval_htf_pullback(s, 20.0, rr, 0.004, config.initial_capital),
                ));
            }
            // Model C: Supertrend(2.5, 10) + ADX + EMA14 Pullback
            for &adx_min in &[18.0, 22.0] {
                runs.push(run_one(
                    &format!("Supertrend_ADX{adx_min:.0}_rr2.2"),
                    eval_supertrend_pb(s, 2.5, 10, adx_min, 2.2, 0.004, config.initial_capital),
                ));
            }
            // Model D: Connors-style RSI(3) Pullback in Macro Trend (SMA100)
            for &rr in &[1.5, 2.0] {
                runs.push(run_one(
                    &format!("RSI3_TrendFade_rr{rr:.1}"),
                    eval_rsi3_trend(s, 100, 18.0, rr, 0.004, config.initial_capital),
                ));
            }
            // Model E: Bollinger Squeeze + Momentum Breakout
            runs.push(run_one(
                "BBSqueeze_Breakout_rr2.2",
                eval_bb_squeeze(s, 20, 2.0, 2.2, 0.004, config.initial_capital),
            ));
        }
        "sweep" => {
            for &rr in &[1.8, 2.0, 2.5, 3.0] {
                for &floor in &[0.0025, 0.004, 0.006] {
                    runs.push(run_one(
                        &format!("EMA_10_20_65_rr{rr:.1}_fl{:.2}%", floor * 100.0),
                        eval_ema_stack(s, 10, 20, 65, rr, floor, 2, config.initial_capital),
                    ));
                }
            }
            for &adx_min in &[16.0, 20.0, 24.0] {
                for &rr in &[2.0, 2.5] {
                    runs.push(run_one(
                        &format!("Raschke_adx{adx_min:.0}_rr{rr:.1}"),
                        eval_raschke_holy_grail(s, adx_min, rr, 0.0028, config.initial_capital),
                    ));
                }
            }
            for &(entry_len, exit_len) in &[(20, 10), (30, 15), (15, 7)] {
                runs.push(run_one(
                    &format!("Turtle_{entry_len}_{exit_len}"),
                    eval_turtle_donchian(s, entry_len, exit_len, 2.0, config.initial_capital),
                ));
            }
            runs.push(run_one(
                "Qullamaggie_10_20_50",
                eval_qullamaggie(s, 1.05, 1.05, config.initial_capital),
            ));
        }
        _ => {
            // "all": compare each distinct family cleanly
            runs.push(run_one(
                "EMA_10_20_65_RR2.0",
                eval_ema_stack(s, 10, 20, 65, 2.0, 0.004, 2, config.initial_capital),
            ));
            runs.push(run_one(
                "EMA_10_20_65_RR2.5",
                eval_ema_stack(s, 10, 20, 65, 2.5, 0.004, 2, config.initial_capital),
            ));
            runs.push(run_one(
                "Raschke_HolyGrail_RR2.2",
                eval_raschke_holy_grail(s, 20.0, 2.2, 0.0028, config.initial_capital),
            ));
            runs.push(run_one(
                "Qullamaggie_10_20_50",
                eval_qullamaggie(s, 0.95, 1.15, config.initial_capital),
            ));
            runs.push(run_one(
                "Turtle_20_10_Donchian",
                eval_turtle_donchian(s, 20, 10, 2.0, config.initial_capital),
            ));
            runs.push(run_one(
                "Quant_OU_Velocity",
                eval_quant_ou(s, 1.8, 0.0014, config.initial_capital),
            ));
        }
    }
    runs
}

#[allow(clippy::too_many_arguments)] // each parameter is a distinct, independently swept strategy input.
#[allow(clippy::many_single_char_names)] // c/o/h/l/a are the conventional OHLC+ATR bar fields used throughout this module.
fn eval_ema_stack(
    s: &BarSlices,
    fast: usize,
    mid: usize,
    slow: usize,
    rr: f64,
    min_stop_pct: f64,
    cooldown: usize,
    capital: f64,
) -> Vec<StrategyCommand> {
    let mut cmds = Vec::new();
    let n = s.close.len();
    if n < slow + 10 {
        return cmds;
    }
    let e_fast = ta::ema(&s.close, fast);
    let e_mid = ta::ema(&s.close, mid);
    let e_slow = ta::ema(&s.close, slow);
    let atr = ta::atr(&s.high, &s.low, &s.close, 14);
    let risk_usd = capital * 0.01;

    let mut pos: i8 = 0;
    let mut sl_px = 0.0;
    let mut tp_px = 0.0;
    let mut last_exit = 0usize;

    for i in (slow + 5)..n {
        let c = s.close[i];
        let o = s.open[i];
        let h = s.high[i];
        let l = s.low[i];
        let ef = e_fast[i];
        let em = e_mid[i];
        let es = e_slow[i];
        let a = atr[i];
        if !c.is_finite()
            || !ef.is_finite()
            || !em.is_finite()
            || !es.is_finite()
            || !a.is_finite()
            || a <= 0.0
        {
            continue;
        }
        if pos == 1 {
            if l <= sl_px || h >= tp_px {
                pos = 0;
                last_exit = i;
            } else {
                continue;
            }
        } else if pos == -1 {
            if h >= sl_px || l <= tp_px {
                pos = 0;
                last_exit = i;
            } else {
                continue;
            }
        }
        if i < last_exit + cooldown {
            continue;
        }
        let stop_dist = (2.0_f64 * a).max(c * min_stop_pct);
        let tp_dist = stop_dist * rr;
        let qty = (risk_usd / stop_dist).min(capital / c).max(0.0001);

        if ef > em && em > es && es > e_slow[i - 3] && l <= em + 0.35 * a && c > o && c > ef {
            sl_px = c - stop_dist;
            tp_px = c + tp_dist;
            pos = 1;
            push_entry(&mut cmds, i, "Long", true, qty);
            push_exit(&mut cmds, i, "Long", Some(tp_px), Some(sl_px));
        } else if ef < em && em < es && es < e_slow[i - 3] && h >= em - 0.35 * a && c < o && c < ef
        {
            sl_px = c + stop_dist;
            tp_px = c - tp_dist;
            pos = -1;
            push_entry(&mut cmds, i, "Short", false, qty);
            push_exit(&mut cmds, i, "Short", Some(tp_px), Some(sl_px));
        }
    }
    cmds
}

#[allow(clippy::many_single_char_names)] // c/o/h/l/a are the conventional OHLC+ATR bar fields used throughout this module.
#[allow(clippy::similar_names)] // em20/em50 are the per-bar values of e20/e50, named to mirror their source series.
fn eval_raschke_holy_grail(
    s: &BarSlices,
    adx_min: f64,
    rr: f64,
    min_stop_pct: f64,
    capital: f64,
) -> Vec<StrategyCommand> {
    let mut cmds = Vec::new();
    let n = s.close.len();
    if n < 60 {
        return cmds;
    }
    let e20 = ta::ema(&s.close, 20);
    let e50 = ta::ema(&s.close, 50);
    let atr = ta::atr(&s.high, &s.low, &s.close, 14);
    let (adx, pdi, mdi) = dmi(&s.high, &s.low, &s.close, 14, 14);
    let risk_usd = capital * 0.01;

    let mut pos: i8 = 0;
    let mut sl_px = 0.0;
    let mut tp_px = 0.0;

    for i in 52..n {
        let c = s.close[i];
        let o = s.open[i];
        let h = s.high[i];
        let l = s.low[i];
        let em20 = e20[i];
        let em50 = e50[i];
        let a = atr[i];
        let adx_v = adx[i];
        let p_v = pdi[i];
        let m_v = mdi[i];
        if !c.is_finite()
            || !em20.is_finite()
            || !em50.is_finite()
            || !a.is_finite()
            || a <= 0.0
            || !adx_v.is_finite()
            || !p_v.is_finite()
            || !m_v.is_finite()
        {
            continue;
        }
        if pos == 1 {
            if l <= sl_px || h >= tp_px {
                pos = 0;
            } else {
                continue;
            }
        } else if pos == -1 {
            if h >= sl_px || l <= tp_px {
                pos = 0;
            } else {
                continue;
            }
        }
        if adx_v < adx_min {
            continue;
        }
        let bull_pb = l <= em20 + 0.15 * a || s.low[i - 1] <= e20[i - 1] + 0.15 * a;
        let bull_trig = p_v > m_v && em20 > em50 && c > o && c > em20 && c > s.high[i - 1];
        let bear_pb = h >= em20 - 0.15 * a || s.high[i - 1] >= e20[i - 1] - 0.15 * a;
        let bear_trig = m_v > p_v && em20 < em50 && c < o && c < em20 && c < s.low[i - 1];

        if bull_pb && bull_trig {
            let stop_dist = (c - l.min(s.low[i - 1]) + 0.4 * a).max(c * min_stop_pct);
            let qty = (risk_usd / stop_dist).min(capital / c).max(0.0001);
            sl_px = c - stop_dist;
            tp_px = c + stop_dist * rr;
            pos = 1;
            push_entry(&mut cmds, i, "Long", true, qty);
            push_exit(&mut cmds, i, "Long", Some(tp_px), Some(sl_px));
        } else if bear_pb && bear_trig {
            let stop_dist = (h.max(s.high[i - 1]) - c + 0.4 * a).max(c * min_stop_pct);
            let qty = (risk_usd / stop_dist).min(capital / c).max(0.0001);
            sl_px = c + stop_dist;
            tp_px = c - stop_dist * rr;
            pos = -1;
            push_entry(&mut cmds, i, "Short", false, qty);
            push_exit(&mut cmds, i, "Short", Some(tp_px), Some(sl_px));
        }
    }
    cmds
}

#[allow(clippy::too_many_lines)] // the long/short position management and entry logic mirror each other and don't factor cleanly.
#[allow(clippy::many_single_char_names)] // c/o/h/l are the conventional OHLC bar fields used throughout this module.
fn eval_qullamaggie(
    s: &BarSlices,
    coil_ratio: f64,
    vol_mult: f64,
    capital: f64,
) -> Vec<StrategyCommand> {
    let mut cmds = Vec::new();
    let n = s.close.len();
    if n < 60 {
        return cmds;
    }
    let s10 = ta::sma(&s.close, 10);
    let s20 = ta::sma(&s.close, 20);
    let s50 = ta::sma(&s.close, 50);
    let atr_f = ta::atr(&s.high, &s.low, &s.close, 5);
    let atr_s = ta::atr(&s.high, &s.low, &s.close, 20);
    let vol_ma = ta::sma(&s.volume, 20);
    let risk_usd = capital * 0.01;

    let mut pos: i8 = 0;
    let mut entry_px = 0.0;
    let mut risk_dist = 0.0;
    let mut sl_px = 0.0;
    let mut be_locked = false;

    for i in 55..n {
        let c = s.close[i];
        let o = s.open[i];
        let h = s.high[i];
        let l = s.low[i];
        if !c.is_finite()
            || !s10[i].is_finite()
            || !s20[i].is_finite()
            || !s50[i].is_finite()
            || !atr_f[i].is_finite()
            || !atr_s[i].is_finite()
            || atr_s[i] <= 0.0
            || !vol_ma[i].is_finite()
        {
            continue;
        }
        if pos == 1 {
            if l <= sl_px {
                pos = 0;
                continue;
            }
            if !be_locked && h >= entry_px + 2.0 * risk_dist {
                sl_px = entry_px + entry_px * 0.0012;
                be_locked = true;
                push_exit(&mut cmds, i, "Long", None, Some(sl_px));
            }
            if c < s10[i] && c > entry_px {
                push_close(&mut cmds, i, "Long");
                pos = 0;
            }
            continue;
        } else if pos == -1 {
            if h >= sl_px {
                pos = 0;
                continue;
            }
            if !be_locked && l <= entry_px - 2.0 * risk_dist {
                sl_px = entry_px - entry_px * 0.0012;
                be_locked = true;
                push_exit(&mut cmds, i, "Short", None, Some(sl_px));
            }
            if c > s10[i] && c < entry_px {
                push_close(&mut cmds, i, "Short");
                pos = 0;
            }
            continue;
        }

        let mut box_h = f64::NEG_INFINITY;
        let mut box_l = f64::INFINITY;
        for k in (i - 8)..i {
            box_h = box_h.max(s.high[k]);
            box_l = box_l.min(s.low[k]);
        }
        let tight = atr_f[i] <= atr_s[i] * coil_ratio;
        let vol_ok = s.volume[i] > vol_ma[i] * vol_mult;

        if s10[i] > s20[i]
            && s20[i] > s50[i]
            && s20[i] > s20[i - 3]
            && c > o
            && c > box_h
            && tight
            && vol_ok
        {
            let stop_dist = (c - l).max(c * 0.0025);
            if stop_dist <= 1.2 * atr_s[i] {
                let qty = (risk_usd / stop_dist).min(capital / c).max(0.0001);
                entry_px = c;
                risk_dist = stop_dist;
                sl_px = c - stop_dist;
                be_locked = false;
                pos = 1;
                push_entry(&mut cmds, i, "Long", true, qty);
                push_exit(&mut cmds, i, "Long", None, Some(sl_px));
            }
        } else if s10[i] < s20[i]
            && s20[i] < s50[i]
            && s20[i] < s20[i - 3]
            && c < o
            && c < box_l
            && tight
            && vol_ok
        {
            let stop_dist = (h - c).max(c * 0.0025);
            if stop_dist <= 1.2 * atr_s[i] {
                let qty = (risk_usd / stop_dist).min(capital / c).max(0.0001);
                entry_px = c;
                risk_dist = stop_dist;
                sl_px = c + stop_dist;
                be_locked = false;
                pos = -1;
                push_entry(&mut cmds, i, "Short", false, qty);
                push_exit(&mut cmds, i, "Short", None, Some(sl_px));
            }
        }
    }
    cmds
}

#[allow(clippy::many_single_char_names)] // c/h/l/a are the conventional OHLC+ATR bar fields used throughout this module.
fn eval_turtle_donchian(
    s: &BarSlices,
    entry_len: usize,
    exit_len: usize,
    atr_stop_mult: f64,
    capital: f64,
) -> Vec<StrategyCommand> {
    let mut cmds = Vec::new();
    let n = s.close.len();
    if n < entry_len + 20 {
        return cmds;
    }
    let atr = ta::atr(&s.high, &s.low, &s.close, 20);
    let risk_usd = capital * 0.01;

    let mut pos: i8 = 0;
    let mut sl_px = 0.0;

    for i in (entry_len + 2)..n {
        let c = s.close[i];
        let h = s.high[i];
        let l = s.low[i];
        let a = atr[i];
        if !c.is_finite() || !a.is_finite() || a <= 0.0 {
            continue;
        }
        let mut exit_low = f64::INFINITY;
        let mut exit_high = f64::NEG_INFINITY;
        for k in (i - exit_len)..i {
            exit_low = exit_low.min(s.low[k]);
            exit_high = exit_high.max(s.high[k]);
        }
        if pos == 1 {
            if l <= sl_px {
                pos = 0;
            } else if c < exit_low {
                push_close(&mut cmds, i, "Long");
                pos = 0;
            }
            continue;
        } else if pos == -1 {
            if h >= sl_px {
                pos = 0;
            } else if c > exit_high {
                push_close(&mut cmds, i, "Short");
                pos = 0;
            }
            continue;
        }

        let mut ch_high = f64::NEG_INFINITY;
        let mut ch_low = f64::INFINITY;
        for k in (i - entry_len)..i {
            ch_high = ch_high.max(s.high[k]);
            ch_low = ch_low.min(s.low[k]);
        }
        let stop_dist = (atr_stop_mult * a).max(c * 0.003);
        let qty = (risk_usd / stop_dist).min(capital / c).max(0.0001);

        if c > ch_high {
            sl_px = c - stop_dist;
            pos = 1;
            push_entry(&mut cmds, i, "Long", true, qty);
            push_exit(&mut cmds, i, "Long", None, Some(sl_px));
        } else if c < ch_low {
            sl_px = c + stop_dist;
            pos = -1;
            push_entry(&mut cmds, i, "Short", false, qty);
            push_exit(&mut cmds, i, "Short", None, Some(sl_px));
        }
    }
    cmds
}

#[allow(clippy::many_single_char_names)] // c/o/h/l are the conventional OHLC bar fields used throughout this module.
#[allow(clippy::similar_names)] // ema_pv/ema_v are the volume-weighted price*volume and volume EMAs, named to pair visibly.
#[allow(clippy::cast_precision_loss)] // win is a small fixed window length, exact in f64.
fn eval_quant_ou(s: &BarSlices, rr: f64, min_stop_pct: f64, capital: f64) -> Vec<StrategyCommand> {
    let mut cmds = Vec::new();
    let n = s.close.len();
    if n < 30 {
        return cmds;
    }
    let win = 14usize;
    let alpha = 2.0 / 13.0;
    let risk_usd = capital * 0.01;
    let mut vw_mu = vec![0.0; n];
    let mut ret = vec![0.0; n];
    let mut ema_pv = s.close[0] * s.volume[0].max(1.0);
    let mut ema_v = s.volume[0].max(1.0);
    vw_mu[0] = s.close[0];
    for i in 1..n {
        if s.close[i] > 0.0 && s.close[i - 1] > 0.0 {
            ret[i] = (s.close[i] / s.close[i - 1]).ln();
        }
        let v = s.volume[i].max(1.0);
        ema_pv = alpha * (s.close[i] * v) + (1.0 - alpha) * ema_pv;
        ema_v = alpha * v + (1.0 - alpha) * ema_v;
        vw_mu[i] = if ema_v > 0.0 {
            ema_pv / ema_v
        } else {
            s.close[i]
        };
    }

    let mut pos: i8 = 0;
    let mut sl_px = 0.0;
    let mut tp_px = 0.0;

    for i in 18..n {
        let c = s.close[i];
        let o = s.open[i];
        let h = s.high[i];
        let l = s.low[i];
        let mu = vw_mu[i];
        let mean_r = ret[(i - win + 1)..=i].iter().sum::<f64>() / win as f64;
        let var_r = ret[(i - win + 1)..=i]
            .iter()
            .map(|r| {
                let d = r - mean_r;
                d * d
            })
            .sum::<f64>()
            / (win - 1) as f64;
        let px_sigma = (var_r.sqrt().max(1e-6) * c).max(c * 0.0005);

        if pos == 1 {
            if l <= sl_px || h >= tp_px {
                pos = 0;
            } else {
                continue;
            }
        } else if pos == -1 {
            if h >= sl_px || l <= tp_px {
                pos = 0;
            } else {
                continue;
            }
        }

        let z = (c - mu) / px_sigma;
        let vel = vw_mu[i] - vw_mu[i - 1];
        let stop_dist = (1.6 * px_sigma).max(c * min_stop_pct);
        let qty = (risk_usd / stop_dist).min(capital / c).max(0.0001);

        if (vel > 0.0 && c > o && (0.4..=2.0).contains(&z)) || (z <= -1.25 && c > o) {
            sl_px = c - stop_dist;
            tp_px = c + stop_dist * rr;
            pos = 1;
            push_entry(&mut cmds, i, "Long", true, qty);
            push_exit(&mut cmds, i, "Long", Some(tp_px), Some(sl_px));
        } else if (vel < 0.0 && c < o && (-2.0..=-0.4).contains(&z)) || (z >= 1.25 && c < o) {
            sl_px = c + stop_dist;
            tp_px = c - stop_dist * rr;
            pos = -1;
            push_entry(&mut cmds, i, "Short", false, qty);
            push_exit(&mut cmds, i, "Short", Some(tp_px), Some(sl_px));
        }
    }
    cmds
}

#[allow(clippy::many_single_char_names)] // c/o/h/l/a are the conventional OHLC+ATR bar fields used throughout this module.
fn eval_ema_adx_spread(
    s: &BarSlices,
    adx_min: f64,
    spread_atr: f64,
    rr: f64,
    min_stop_pct: f64,
    capital: f64,
) -> Vec<StrategyCommand> {
    let mut cmds = Vec::new();
    let n = s.close.len();
    if n < 75 {
        return cmds;
    }
    let e10 = ta::ema(&s.close, 10);
    let e20 = ta::ema(&s.close, 20);
    let e65 = ta::ema(&s.close, 65);
    let atr = ta::atr(&s.high, &s.low, &s.close, 14);
    let (adx, pdi, mdi) = dmi(&s.high, &s.low, &s.close, 14, 14);
    let risk_usd = capital * 0.01;

    let mut pos: i8 = 0;
    let mut sl_px = 0.0;
    let mut tp_px = 0.0;
    let mut last_exit = 0usize;

    for i in 70..n {
        let c = s.close[i];
        let o = s.open[i];
        let h = s.high[i];
        let l = s.low[i];
        let a = atr[i];
        if !c.is_finite()
            || !e10[i].is_finite()
            || !e20[i].is_finite()
            || !e65[i].is_finite()
            || !a.is_finite()
            || a <= 0.0
            || !adx[i].is_finite()
        {
            continue;
        }
        if pos == 1 {
            if l <= sl_px || h >= tp_px {
                pos = 0;
                last_exit = i;
            } else {
                continue;
            }
        } else if pos == -1 {
            if h >= sl_px || l <= tp_px {
                pos = 0;
                last_exit = i;
            } else {
                continue;
            }
        }
        if i < last_exit + 2 || adx[i] < adx_min {
            continue;
        }
        let spread = (e10[i] - e65[i]).abs();
        if spread < spread_atr * a {
            continue;
        }
        let stop_dist = (2.0_f64 * a).max(c * min_stop_pct);
        let qty = (risk_usd / stop_dist).min(capital / c).max(0.0001);

        if e10[i] > e20[i]
            && e20[i] > e65[i]
            && pdi[i] > mdi[i]
            && l <= e20[i] + 0.35 * a
            && c > o
            && c > e10[i]
        {
            sl_px = c - stop_dist;
            tp_px = c + stop_dist * rr;
            pos = 1;
            push_entry(&mut cmds, i, "Long", true, qty);
            push_exit(&mut cmds, i, "Long", Some(tp_px), Some(sl_px));
        } else if e10[i] < e20[i]
            && e20[i] < e65[i]
            && mdi[i] > pdi[i]
            && h >= e20[i] - 0.35 * a
            && c < o
            && c < e10[i]
        {
            sl_px = c + stop_dist;
            tp_px = c - stop_dist * rr;
            pos = -1;
            push_entry(&mut cmds, i, "Short", false, qty);
            push_exit(&mut cmds, i, "Short", Some(tp_px), Some(sl_px));
        }
    }
    cmds
}

#[allow(clippy::many_single_char_names)] // c/o/h/l/a are the conventional OHLC+ATR bar fields used throughout this module.
fn eval_htf_pullback(
    s: &BarSlices,
    adx_min: f64,
    rr: f64,
    min_stop_pct: f64,
    capital: f64,
) -> Vec<StrategyCommand> {
    let mut cmds = Vec::new();
    let n = s.close.len();
    if n < 210 {
        return cmds;
    }
    let e10 = ta::ema(&s.close, 10);
    let e20 = ta::ema(&s.close, 20);
    let e50 = ta::ema(&s.close, 50);
    let e200 = ta::ema(&s.close, 200);
    let atr = ta::atr(&s.high, &s.low, &s.close, 14);
    let (adx, pdi, mdi) = dmi(&s.high, &s.low, &s.close, 14, 14);
    let risk_usd = capital * 0.01;

    let mut pos: i8 = 0;
    let mut sl_px = 0.0;
    let mut tp_px = 0.0;

    for i in 205..n {
        let c = s.close[i];
        let o = s.open[i];
        let h = s.high[i];
        let l = s.low[i];
        let a = atr[i];
        if !c.is_finite()
            || !e10[i].is_finite()
            || !e20[i].is_finite()
            || !e50[i].is_finite()
            || !e200[i].is_finite()
            || !a.is_finite()
            || a <= 0.0
            || !adx[i].is_finite()
        {
            continue;
        }
        if pos == 1 {
            if l <= sl_px || h >= tp_px {
                pos = 0;
            } else {
                continue;
            }
        } else if pos == -1 {
            if h >= sl_px || l <= tp_px {
                pos = 0;
            } else {
                continue;
            }
        }
        if adx[i] < adx_min {
            continue;
        }
        let stop_dist = (2.0_f64 * a).max(c * min_stop_pct);
        let qty = (risk_usd / stop_dist).min(capital / c).max(0.0001);

        if e50[i] > e200[i]
            && e10[i] > e20[i]
            && pdi[i] > mdi[i]
            && l <= e20[i] + 0.3 * a
            && c > o
            && c > e10[i]
        {
            sl_px = c - stop_dist;
            tp_px = c + stop_dist * rr;
            pos = 1;
            push_entry(&mut cmds, i, "Long", true, qty);
            push_exit(&mut cmds, i, "Long", Some(tp_px), Some(sl_px));
        } else if e50[i] < e200[i]
            && e10[i] < e20[i]
            && mdi[i] > pdi[i]
            && h >= e20[i] - 0.3 * a
            && c < o
            && c < e10[i]
        {
            sl_px = c + stop_dist;
            tp_px = c - stop_dist * rr;
            pos = -1;
            push_entry(&mut cmds, i, "Short", false, qty);
            push_exit(&mut cmds, i, "Short", Some(tp_px), Some(sl_px));
        }
    }
    cmds
}

#[allow(clippy::too_many_arguments)] // each parameter is a distinct, independently swept strategy input.
#[allow(clippy::many_single_char_names)] // c/o/h/l are the conventional OHLC bar fields used throughout this module.
fn eval_supertrend_pb(
    s: &BarSlices,
    factor: f64,
    atr_period: usize,
    adx_min: f64,
    rr: f64,
    min_stop_pct: f64,
    capital: f64,
) -> Vec<StrategyCommand> {
    let mut cmds = Vec::new();
    let n = s.close.len();
    if n < 40 {
        return cmds;
    }
    let a = ta::atr(&s.high, &s.low, &s.close, atr_period);
    let e14 = ta::ema(&s.close, 14);
    let (adx, _, _) = dmi(&s.high, &s.low, &s.close, 14, 14);
    let mut dir = vec![1.0_f64; n];
    let mut upper = f64::NAN;
    let mut lower = f64::NAN;
    for i in 0..n {
        if !a[i].is_finite() {
            continue;
        }
        let hl2 = f64::midpoint(s.high[i], s.low[i]);
        let bu = hl2 + factor * a[i];
        let bl = hl2 - factor * a[i];
        if !upper.is_finite() {
            upper = bu;
            lower = bl;
            continue;
        }
        upper = if bu < upper || s.close[i - 1] > upper {
            bu
        } else {
            upper
        };
        lower = if bl > lower || s.close[i - 1] < lower {
            bl
        } else {
            lower
        };
        let prev_d = dir[i - 1];
        dir[i] = if prev_d > 0.0 {
            if s.close[i] < lower { -1.0 } else { 1.0 }
        } else if s.close[i] > upper {
            1.0
        } else {
            -1.0
        };
    }

    let risk_usd = capital * 0.01;
    let mut pos: i8 = 0;
    let mut sl_px = 0.0;
    let mut tp_px = 0.0;

    for i in 30..n {
        let c = s.close[i];
        let o = s.open[i];
        let h = s.high[i];
        let l = s.low[i];
        if !c.is_finite()
            || !e14[i].is_finite()
            || !a[i].is_finite()
            || a[i] <= 0.0
            || !adx[i].is_finite()
        {
            continue;
        }
        if pos == 1 {
            if l <= sl_px || h >= tp_px {
                pos = 0;
            } else {
                continue;
            }
        } else if pos == -1 {
            if h >= sl_px || l <= tp_px {
                pos = 0;
            } else {
                continue;
            }
        }
        if adx[i] < adx_min {
            continue;
        }
        let stop_dist = (2.0_f64 * a[i]).max(c * min_stop_pct);
        let qty = (risk_usd / stop_dist).min(capital / c).max(0.0001);

        if dir[i] > 0.0 && l <= e14[i] + 0.25 * a[i] && c > o && c > e14[i] {
            sl_px = c - stop_dist;
            tp_px = c + stop_dist * rr;
            pos = 1;
            push_entry(&mut cmds, i, "Long", true, qty);
            push_exit(&mut cmds, i, "Long", Some(tp_px), Some(sl_px));
        } else if dir[i] < 0.0 && h >= e14[i] - 0.25 * a[i] && c < o && c < e14[i] {
            sl_px = c + stop_dist;
            tp_px = c - stop_dist * rr;
            pos = -1;
            push_entry(&mut cmds, i, "Short", false, qty);
            push_exit(&mut cmds, i, "Short", Some(tp_px), Some(sl_px));
        }
    }
    cmds
}

#[allow(clippy::many_single_char_names)] // c/o/h/l/a are the conventional OHLC+ATR bar fields used throughout this module.
fn eval_rsi3_trend(
    s: &BarSlices,
    sma_len: usize,
    rsi_thresh: f64,
    rr: f64,
    min_stop_pct: f64,
    capital: f64,
) -> Vec<StrategyCommand> {
    let mut cmds = Vec::new();
    let n = s.close.len();
    if n < sma_len + 10 {
        return cmds;
    }
    let sma_m = ta::sma(&s.close, sma_len);
    let atr = ta::atr(&s.high, &s.low, &s.close, 14);
    // RSI(3)
    let mut gains = vec![0.0; n];
    let mut losses = vec![0.0; n];
    for i in 1..n {
        let diff = s.close[i] - s.close[i - 1];
        if diff > 0.0 {
            gains[i] = diff;
        } else {
            losses[i] = -diff;
        }
    }
    let avg_g = rma(&gains, 3);
    let avg_l = rma(&losses, 3);
    let risk_usd = capital * 0.01;

    let mut pos: i8 = 0;
    let mut sl_px = 0.0;
    let mut tp_px = 0.0;

    for i in (sma_len + 5)..n {
        let c = s.close[i];
        let o = s.open[i];
        let h = s.high[i];
        let l = s.low[i];
        let a = atr[i];
        if !c.is_finite()
            || !sma_m[i].is_finite()
            || !a.is_finite()
            || a <= 0.0
            || !avg_g[i].is_finite()
            || !avg_l[i].is_finite()
        {
            continue;
        }
        let rsi3 = if avg_l[i] <= 1e-12 {
            100.0
        } else {
            100.0 - (100.0 / (1.0 + avg_g[i] / avg_l[i]))
        };
        if pos == 1 {
            if l <= sl_px || h >= tp_px {
                pos = 0;
            } else {
                continue;
            }
        } else if pos == -1 {
            if h >= sl_px || l <= tp_px {
                pos = 0;
            } else {
                continue;
            }
        }
        let stop_dist = (2.0_f64 * a).max(c * min_stop_pct);
        let qty = (risk_usd / stop_dist).min(capital / c).max(0.0001);

        if c > sma_m[i] && rsi3 <= rsi_thresh && c > o {
            sl_px = c - stop_dist;
            tp_px = c + stop_dist * rr;
            pos = 1;
            push_entry(&mut cmds, i, "Long", true, qty);
            push_exit(&mut cmds, i, "Long", Some(tp_px), Some(sl_px));
        } else if c < sma_m[i] && rsi3 >= (100.0 - rsi_thresh) && c < o {
            sl_px = c + stop_dist;
            tp_px = c - stop_dist * rr;
            pos = -1;
            push_entry(&mut cmds, i, "Short", false, qty);
            push_exit(&mut cmds, i, "Short", Some(tp_px), Some(sl_px));
        }
    }
    cmds
}

#[allow(clippy::many_single_char_names)] // c/h/l/a are the conventional OHLC+ATR bar fields used throughout this module.
#[allow(clippy::cast_precision_loss)] // len is a small window length, exact in f64.
fn eval_bb_squeeze(
    s: &BarSlices,
    len: usize,
    mult: f64,
    rr: f64,
    min_stop_pct: f64,
    capital: f64,
) -> Vec<StrategyCommand> {
    let mut cmds = Vec::new();
    let n = s.close.len();
    if n < len + 30 {
        return cmds;
    }
    let mid = ta::sma(&s.close, len);
    let atr = ta::atr(&s.high, &s.low, &s.close, len);
    let risk_usd = capital * 0.01;
    let mut pos: i8 = 0;
    let mut sl_px = 0.0;
    let mut tp_px = 0.0;

    for i in (len + 5)..n {
        let c = s.close[i];
        let h = s.high[i];
        let l = s.low[i];
        let a = atr[i];
        if !c.is_finite() || !mid[i].is_finite() || !a.is_finite() || a <= 0.0 {
            continue;
        }
        let var: f64 = s.close[(i - len + 1)..=i]
            .iter()
            .map(|x| {
                let d = *x - mid[i];
                d * d
            })
            .sum::<f64>()
            / len as f64;
        let sd = var.sqrt();
        let bb_up = mid[i] + mult * sd;
        let bb_dn = mid[i] - mult * sd;
        let kc_up = mid[i] + 1.5 * a;
        let kc_dn = mid[i] - 1.5 * a;

        if pos == 1 {
            if l <= sl_px || h >= tp_px {
                pos = 0;
            } else {
                continue;
            }
        } else if pos == -1 {
            if h >= sl_px || l <= tp_px {
                pos = 0;
            } else {
                continue;
            }
        }
        let was_squeezed = bb_up < kc_up && bb_dn > kc_dn;
        if was_squeezed {
            continue;
        }
        let stop_dist = (2.0_f64 * a).max(c * min_stop_pct);
        let qty = (risk_usd / stop_dist).min(capital / c).max(0.0001);
        if c > bb_up && s.close[i - 1] <= bb_up {
            sl_px = c - stop_dist;
            tp_px = c + stop_dist * rr;
            pos = 1;
            push_entry(&mut cmds, i, "Long", true, qty);
            push_exit(&mut cmds, i, "Long", Some(tp_px), Some(sl_px));
        } else if c < bb_dn && s.close[i - 1] >= bb_dn {
            sl_px = c + stop_dist;
            tp_px = c - stop_dist * rr;
            pos = -1;
            push_entry(&mut cmds, i, "Short", false, qty);
            push_exit(&mut cmds, i, "Short", Some(tp_px), Some(sl_px));
        }
    }
    cmds
}
