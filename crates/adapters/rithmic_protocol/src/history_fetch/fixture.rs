//! Deterministic History Plant transport entry point for cross-crate replay tests.
use super::{
    Arc, BarPeriod, HistoryFetchWindow, HistoryInstrument, PreparedHistoryPlan,
    ProviderHistorySnapshot, RithmicBarCache, RithmicHistoryClient, RithmicHistoryTransport,
    RithmicLoginRevision, SystemTime, chart_interval, collect_replay, explicit_replay_envelope,
    provider_instrument, replay_envelope,
};

/// Run one minute-series request with a fresh disk reader and a scripted exchange clock.
///
/// # Errors
/// Returns the same planning and transport failures as the live history client.
pub fn replay(
    transport: &mut impl RithmicHistoryTransport,
    directory: std::path::PathBuf,
    installed: &HistoryInstrument,
    window: HistoryFetchWindow,
    current: bool,
    now: SystemTime,
) -> Result<ProviderHistorySnapshot, super::HistoryPlanError> {
    let interval = chart_interval(BarPeriod::time(60).map_err(|e| e.to_string())?)?;
    let plan = PreparedHistoryPlan {
        instrument: provider_instrument(installed)?,
        interval,
        replay: match window.range {
            Some(range) => explicit_replay_envelope(window.maximum_bars, range)?,
            None => replay_envelope(interval, window.maximum_bars, now)?,
        },
        cache_repairs: Vec::new(),
        maximum_visible_bars: window.maximum_bars,
    };
    let mut client = RithmicHistoryClient::new(RithmicLoginRevision::default());
    client.bar_cache = Some(RithmicBarCache::with_directory(Some(directory)));
    let stop = Arc::default();
    client.execute_plan(plan, current, window.range, &stop, |_, plan, cached| {
        collect_replay(transport, plan, cached, &stop)
    })
}
