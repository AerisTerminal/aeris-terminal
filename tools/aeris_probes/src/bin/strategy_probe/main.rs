//! Multi-symbol, multi-timeframe strategy matrix & parameter sweep probe.

mod strategies;

use std::{
    collections::BTreeMap,
    error::Error,
    path::PathBuf,
    time::{Duration, Instant},
};

use aeris_market_data::{ChartInterval, MarketBar};
use aeris_market_runtime::engine::Viewport;
use aeris_market_runtime::{
    InstrumentDescriptor, InstrumentRef, InstrumentRequest, MarketDemandErrorScope,
    MarketRuntimeEvent, MarketService, SelectionOutcome, SelectionRequest, StreamRequirements,
};
use aeris_platform_runtime::data_root::{DataRootMode, InstanceLock, initialize_data_root};
use aeris_probes::{ProbeError, ProbeResult, market};
use aeris_study_sdk::{
    sandbox::StudySandboxColumnarBars,
    strategy::{StrategyConfig, StrategyReport},
};
use serde_json::json;

const CLIENT: u64 = 91;
const CONSUMER: u64 = 92;

struct Config {
    provider: String,
    symbols: Vec<String>,
    intervals: Vec<ChartInterval>,
    target_bars: usize,
    strategy_mode: String,
    commission_bps: f64,
    capital: f64,
    root: PathBuf,
    out: Option<PathBuf>,
}

impl Config {
    fn parse(args: impl IntoIterator<Item = String>) -> Result<Self, String> {
        let mut provider = "hyperliquid".to_string();
        let mut symbols = vec![
            "BTC".to_string(),
            "ETH".to_string(),
            "SOL".to_string(),
            "HYPE".to_string(),
            "AMD".to_string(),
            "XYZ100".to_string(),
        ];
        let mut intervals = vec![ChartInterval::Minute15, ChartInterval::Hour1];
        let mut target_bars = 1500usize;
        let mut strategy_mode = "all".to_string();
        let mut commission_bps = 4.0;
        let mut capital = 10_000.0;
        let mut root = std::env::temp_dir()
            .join("aeris_validation")
            .join("strategy_probe");
        let mut out = None;

        let mut iter = args.into_iter();
        while let Some(flag) = iter.next() {
            let val = iter
                .next()
                .ok_or_else(|| format!("missing value for {flag}"))?;
            match flag.as_str() {
                "--provider" => provider = val,
                "--symbols" => {
                    symbols = val
                        .split(',')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned)
                        .collect();
                }
                "--intervals" => {
                    intervals = val
                        .split(',')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(parse_interval)
                        .collect::<Result<Vec<_>, _>>()?;
                }
                "--bars" => {
                    target_bars = val
                        .parse::<usize>()
                        .map_err(|_| format!("invalid --bars value: {val}"))?;
                }
                "--strategy" => strategy_mode = val,
                "--commission-bps" => {
                    commission_bps = val
                        .parse::<f64>()
                        .map_err(|_| format!("invalid --commission-bps: {val}"))?;
                }
                "--capital" => {
                    capital = val
                        .parse::<f64>()
                        .map_err(|_| format!("invalid --capital: {val}"))?;
                }
                "--validation-root" => root = PathBuf::from(val),
                "--out" => out = Some(PathBuf::from(val)),
                other => return Err(format!("unknown flag: {other}")),
            }
        }
        if symbols.is_empty() {
            return Err("--symbols must not be empty".to_string());
        }
        if intervals.is_empty() {
            return Err("--intervals must not be empty".to_string());
        }
        Ok(Self {
            provider,
            symbols,
            intervals,
            target_bars,
            strategy_mode,
            commission_bps,
            capital,
            root,
            out,
        })
    }
}

fn parse_interval(s: &str) -> Result<ChartInterval, String> {
    match s.to_ascii_lowercase().as_str() {
        "1m" => Ok(ChartInterval::Minute1),
        "3m" => Ok(ChartInterval::Minute3),
        "5m" => Ok(ChartInterval::Minute5),
        "15m" => Ok(ChartInterval::Minute15),
        "30m" => Ok(ChartInterval::Minute30),
        "1h" => Ok(ChartInterval::Hour1),
        "4h" => Ok(ChartInterval::Hour4),
        "1d" => Ok(ChartInterval::Day1),
        _ => Err(format!(
            "unsupported interval '{s}' (use 1m,3m,5m,15m,30m,1h,4h,1d)"
        )),
    }
}

fn interval_seconds(interval: ChartInterval) -> i64 {
    match interval {
        ChartInterval::Minute1 => 60,
        ChartInterval::Minute3 => 180,
        ChartInterval::Minute5 => 300,
        ChartInterval::Minute30 => 1_800,
        ChartInterval::Hour1 => 3_600,
        ChartInterval::Hour4 => 14_400,
        ChartInterval::Day1 => 86_400,
        _ => 900,
    }
}

struct SeriesCapture {
    generation: u64,
    descriptor: Option<InstrumentDescriptor>,
    bars: Vec<MarketBar>,
    history_started: bool,
    live: bool,
}

impl SeriesCapture {
    fn new(generation: u64) -> Self {
        Self {
            generation,
            descriptor: None,
            bars: Vec::new(),
            history_started: false,
            live: false,
        }
    }

    fn observe(&mut self, event: MarketRuntimeEvent) -> ProbeResult<()> {
        match event {
            MarketRuntimeEvent::SelectionOutcome(SelectionOutcome::Selected {
                generation,
                descriptor,
                ..
            }) if generation.0.get() == self.generation => {
                self.descriptor = Some(*descriptor);
            }
            MarketRuntimeEvent::SelectionOutcome(SelectionOutcome::Failed {
                generation,
                error,
            }) if generation.0.get() == self.generation => {
                return Err(ProbeError::Runtime(format!("selection failed: {error:?}")));
            }
            MarketRuntimeEvent::SeriesState(state)
                if state.generation.0.get() == self.generation =>
            {
                self.live = matches!(
                    state.presentation,
                    Some(aeris_market_runtime::SeriesPresentationStatus::Live)
                );
            }
            MarketRuntimeEvent::SeriesSnapshot(pub_)
                if pub_.generation.0.get() == self.generation =>
            {
                self.bars = pub_.snapshot.bars.to_vec();
            }
            MarketRuntimeEvent::DemandError(err)
                if err.generation.0.get() == self.generation
                    && err.scope == MarketDemandErrorScope::HistoryStart =>
            {
                self.history_started = true;
            }
            _ => {}
        }
        Ok(())
    }
}

fn fetch_history(
    service: &MarketService,
    generation: u64,
    provider: &str,
    symbol: &str,
    interval: ChartInterval,
    target_bars: usize,
) -> ProbeResult<(InstrumentDescriptor, Vec<MarketBar>)> {
    let mut cap = SeriesCapture::new(generation);
    let instrument_id = if symbol.contains(':') {
        format!("{provider}:builder:{symbol}")
    } else {
        format!("{provider}:perp:{symbol}")
    };
    market(service.select_and_demand(
        CLIENT,
        SelectionRequest {
            consumer_id: CONSUMER,
            generation,
            instrument: InstrumentRequest::Ref(InstrumentRef {
                provider_id: provider.into(),
                instrument_id,
                entitlement_id: format!("{provider}-public"),
                query: Some(symbol.into()),
            }),
            interval,
            streams: StreamRequirements::BARS,
            viewport: None,
        },
    ))?;

    let deadline = Instant::now() + Duration::from_secs(25);
    while Instant::now() < deadline {
        let _ = service.wait_for_events(CLIENT, Duration::from_millis(30));
        for (_, ev) in market(service.drain_events(CLIENT, &[(CONSUMER, 256)]))? {
            cap.observe(ev.value)?;
        }
        if cap.descriptor.is_some() && !cap.bars.is_empty() && cap.live {
            break;
        }
    }

    let descriptor = cap
        .descriptor
        .clone()
        .ok_or_else(|| ProbeError::Runtime(format!("timed out selecting {symbol}")))?;

    // Page deeper history backward until target_bars or HistoryStart
    let step_ns = interval_seconds(interval) * 1_000_000_000 * 500;
    let mut page_attempts = 0usize;
    while cap.bars.len() < target_bars && !cap.history_started && page_attempts < 20 {
        page_attempts += 1;
        let Some(first_ns) = cap.bars.first().map(|b| b.exchange_timestamp_unix_nanos) else {
            break;
        };
        let Some(last_ns) = cap.bars.last().map(|b| b.exchange_timestamp_unix_nanos) else {
            break;
        };
        let prev_len = cap.bars.len();
        let vp = Viewport::try_new(first_ns - step_ns, last_ns)
            .map_err(|e| ProbeError::Runtime(e.to_string()))?;
        market(service.set_viewport(
            CLIENT,
            CONSUMER,
            generation,
            vp.start_unix_nanos,
            vp.end_unix_nanos,
        ))?;

        let page_deadline = Instant::now() + Duration::from_secs(12);
        while Instant::now() < page_deadline {
            let _ = service.wait_for_events(CLIENT, Duration::from_millis(30));
            for (_, ev) in market(service.drain_events(CLIENT, &[(CONSUMER, 256)]))? {
                cap.observe(ev.value)?;
            }
            if cap.bars.len() > prev_len || cap.history_started {
                break;
            }
        }
        if cap.bars.len() == prev_len && !cap.history_started {
            break;
        }
    }

    Ok((descriptor, cap.bars))
}

fn to_columnar(descriptor: &InstrumentDescriptor, bars: &[MarketBar]) -> StudySandboxColumnarBars {
    let mut ts = Vec::with_capacity(bars.len());
    let mut open = Vec::with_capacity(bars.len());
    let mut high = Vec::with_capacity(bars.len());
    let mut low = Vec::with_capacity(bars.len());
    let mut close = Vec::with_capacity(bars.len());
    let mut volume = Vec::with_capacity(bars.len());
    for b in bars {
        ts.push(b.exchange_timestamp_unix_nanos);
        open.push(b.open);
        high.push(b.high);
        low.push(b.low);
        close.push(b.close);
        volume.push(b.volume);
    }
    StudySandboxColumnarBars {
        price_scale: descriptor.price_scale,
        quantity_scale: u8::try_from(descriptor.instrument.quantity_scale).unwrap_or(8),
        timestamps_unix_nanos: ts,
        open,
        high,
        low,
        close,
        volume,
    }
}

struct MatrixRow {
    symbol: String,
    interval: String,
    bars: usize,
    strategy: String,
    report: StrategyReport,
}

struct StrategySummaryRow {
    name: String,
    profitable: usize,
    total_runs: usize,
    avg_net_pct: f64,
    avg_profit_factor: f64,
    avg_win_rate_pct: f64,
    worst_drawdown_pct: f64,
    total_trades: usize,
}

#[allow(clippy::too_many_lines)] // one linear probe pipeline: fetch, run strategies, print the matrix and summary, optionally write JSON.
fn run(cfg: &Config) -> ProbeResult<()> {
    let root = initialize_data_root(DataRootMode::Validation {
        root: cfg.root.clone(),
    })
    .map_err(|e| ProbeError::Runtime(e.to_string()))?;
    let _lock = InstanceLock::acquire(root).map_err(|e| ProbeError::Runtime(e.to_string()))?;
    let service = market(aeris_market_providers::start_market_service())?;
    market(service.attach(CLIENT))?;
    market(service.register_consumer(CLIENT, 1, CONSUMER))?;

    let mut generation = 0u64;
    let mut all_rows: Vec<MatrixRow> = Vec::new();

    for symbol in &cfg.symbols {
        for &interval in &cfg.intervals {
            generation += 1;
            eprintln!(
                "Fetching {}:{} {} (target {} bars)...",
                cfg.provider,
                symbol,
                interval.label(),
                cfg.target_bars
            );
            let (descriptor, bars) = match fetch_history(
                &service,
                generation,
                &cfg.provider,
                symbol,
                interval,
                cfg.target_bars,
            ) {
                Ok(data) if !data.1.is_empty() => data,
                Ok(_) => {
                    eprintln!("  [SKIP] {symbol} {}: 0 bars returned", interval.label());
                    continue;
                }
                Err(err) => {
                    eprintln!("  [SKIP] {symbol} {}: {err}", interval.label());
                    continue;
                }
            };
            std::thread::sleep(Duration::from_millis(700));

            let columnar = to_columnar(&descriptor, &bars);
            let slices = strategies::columnar_to_f64(&columnar);
            let strat_cfg = StrategyConfig {
                initial_capital: cfg.capital,
                commission_bps: cfg.commission_bps,
                slippage_ticks: 0.0,
                tick_size: 10_f64.powi(-i32::from(descriptor.price_scale)),
                ..StrategyConfig::default()
            };
            let runs =
                strategies::run_named_strategies(&cfg.strategy_mode, &columnar, &slices, strat_cfg);
            for r in runs {
                all_rows.push(MatrixRow {
                    symbol: symbol.clone(),
                    interval: interval.label().to_string(),
                    bars: bars.len(),
                    strategy: r.name,
                    report: r.report,
                });
            }
        }
    }

    let _ = service.detach(CLIENT);
    let _ = service.shutdown(Duration::from_secs(2));

    // Print detailed matrix
    println!(
        "\n{:<10} {:<4} {:>5} {:<28} {:>6} {:>6} {:>6} {:>8} {:>7} {:>8} {:>7}",
        "Symbol",
        "TF",
        "Bars",
        "Strategy",
        "Trades",
        "Win%",
        "PF",
        "Net%",
        "MaxDD%",
        "Exp($)",
        "B&H%"
    );
    println!("{}", "-".repeat(108));

    let mut by_strategy: BTreeMap<String, Vec<&MatrixRow>> = BTreeMap::new();
    for row in &all_rows {
        by_strategy
            .entry(row.strategy.clone())
            .or_default()
            .push(row);
        let r = &row.report;
        println!(
            "{:<10} {:<4} {:>5} {:<28} {:>6} {:>5.1}% {:>6.2} {:>+7.2}% {:>6.2}% {:>+8.2} {:>+6.2}%",
            row.symbol,
            row.interval,
            row.bars,
            row.strategy,
            r.total_trades,
            r.win_rate_pct,
            r.profit_factor,
            r.net_profit_pct,
            r.max_drawdown_pct,
            r.expectancy,
            r.buy_and_hold_return_pct,
        );
    }

    // Print aggregated summary ranked by average Net Profit %
    let mut summary: Vec<StrategySummaryRow> = Vec::new();
    for (name, rows) in &by_strategy {
        let count = rows.len().max(1);
        let profitable = rows
            .iter()
            .filter(|r| r.report.net_profit_pct > 0.0)
            .count();
        let total_trades: usize = rows.iter().map(|r| r.report.total_trades).sum();
        // count is a strategy-run tally, far below f64's exact integer range.
        #[allow(clippy::cast_precision_loss)]
        let count_f64 = count as f64;
        let avg_net = rows.iter().map(|r| r.report.net_profit_pct).sum::<f64>() / count_f64;
        let avg_pf = rows.iter().map(|r| r.report.profit_factor).sum::<f64>() / count_f64;
        let avg_wr = rows.iter().map(|r| r.report.win_rate_pct).sum::<f64>() / count_f64;
        let worst_dd = rows
            .iter()
            .map(|r| r.report.max_drawdown_pct)
            .fold(0.0_f64, f64::max);
        summary.push(StrategySummaryRow {
            name: name.clone(),
            profitable,
            total_runs: rows.len(),
            avg_net_pct: avg_net,
            avg_profit_factor: avg_pf,
            avg_win_rate_pct: avg_wr,
            worst_drawdown_pct: worst_dd,
            total_trades,
        });
    }
    summary.sort_by(|a, b| {
        b.avg_net_pct
            .partial_cmp(&a.avg_net_pct)
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    println!("\n=== STRATEGY RANKING ACROSS MATRIX ===");
    println!(
        "{:<28} {:>8} {:>8} {:>8} {:>7} {:>8} {:>8}",
        "Strategy", "Pos/Tot", "Trades", "AvgNet%", "AvgPF", "AvgWin%", "WorstDD%"
    );
    println!("{}", "-".repeat(82));
    for row in &summary {
        println!(
            "{:<28} {:>3}/{:<4} {:>8} {:>+7.2}% {:>7.2} {:>6.1}% {:>7.2}%",
            row.name,
            row.profitable,
            row.total_runs,
            row.total_trades,
            row.avg_net_pct,
            row.avg_profit_factor,
            row.avg_win_rate_pct,
            row.worst_drawdown_pct
        );
    }

    if let Some(out_path) = &cfg.out {
        let payload = json!({
            "provider": cfg.provider,
            "commission_bps": cfg.commission_bps,
            "rows": all_rows.iter().map(|r| json!({
                "symbol": r.symbol,
                "interval": r.interval,
                "bars": r.bars,
                "strategy": r.strategy,
                "trades": r.report.total_trades,
                "win_rate_pct": r.report.win_rate_pct,
                "profit_factor": r.report.profit_factor,
                "net_profit_pct": r.report.net_profit_pct,
                "max_drawdown_pct": r.report.max_drawdown_pct,
                "expectancy": r.report.expectancy,
                "buy_and_hold_pct": r.report.buy_and_hold_return_pct,
            })).collect::<Vec<_>>(),
        });
        if let Some(parent) = out_path.parent() {
            std::fs::create_dir_all(parent).map_err(ProbeError::Io)?;
        }
        std::fs::write(
            out_path,
            serde_json::to_string_pretty(&payload)
                .map_err(|e| ProbeError::Runtime(e.to_string()))?,
        )
        .map_err(ProbeError::Io)?;
        println!("\nWrote JSON report: {}", out_path.display());
    }

    Ok(())
}

fn main() -> Result<(), Box<dyn Error>> {
    let cfg = Config::parse(std::env::args().skip(1)).map_err(ProbeError::Runtime)?;
    run(&cfg)?;
    Ok(())
}
