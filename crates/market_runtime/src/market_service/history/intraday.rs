//! One bounded base replay per opted-in instrument and resolution family.
//! The coordinator still fences and publishes each original chart ticket.
use super::{HistoryRequest, HistorySnapshot, MAXIMUM_HISTORY_BARS_PER_REQUEST, MarketBar};
use crate::market_service::{FormingBar, ProviderCapabilities, calendar::MarketCalendarService};
use aeris_market_data::BarPeriod;
use std::sync::atomic::Ordering;

const NS: i64 = 1_000_000_000;

fn base_seconds(request: &HistoryRequest) -> Option<u32> {
    if !ProviderCapabilities::intraday(&request.series.provider_id).session_rollups
        || crate::market_service::calendar::source_kind_for(request.instrument.as_ref()?)
            == aeris_instruments::CalendarSourceKind::Unknown
    {
        return None;
    }
    match request.series.period {
        BarPeriod::Time { seconds: 1..60 } => Some(1),
        BarPeriod::Time { seconds: 60..86400 } => Some(60),
        _ => None,
    }
}

pub(super) fn siblings(a: &HistoryRequest, b: &HistoryRequest) -> bool {
    a.range.is_none()
        && b.range.is_none()
        && a.repair.is_some() == b.repair.is_some()
        && a.provider_generation == b.provider_generation
        && a.series.instrument_id == b.series.instrument_id
        && a.series.entitlement_id == b.series.entitlement_id
        && a.instrument
            .as_ref()
            .zip(b.instrument.as_ref())
            .is_some_and(|(left, right)| {
                left.venue_id == right.venue_id
                    && left.provider_symbol == right.provider_symbol
                    && left.price_scale == right.price_scale
                    && left.quantity_scale == right.quantity_scale
                    && left.contract_metadata == right.contract_metadata
            })
        && a.series.definition_version == b.series.definition_version
        && base_seconds(a).is_some_and(|seconds| base_seconds(b) == Some(seconds))
        && !a.stop.load(Ordering::Acquire)
        && !b.stop.load(Ordering::Acquire)
}

pub(super) fn covers(base: &HistoryRequest, next: &HistoryRequest) -> bool {
    match (base.repair, next.repair) {
        (Some(a), Some(b)) => {
            a.start_unix_nanos <= b.start_unix_nanos && a.end_unix_nanos >= b.end_unix_nanos
        }
        (None, None) => base.maximum_bars >= base_request(std::slice::from_ref(next)).maximum_bars,
        _ => false,
    }
}

pub(super) fn base_request(group: &[HistoryRequest]) -> HistoryRequest {
    let mut base = group[0].clone();
    let Some(seconds) = base_seconds(&base) else {
        return base;
    };
    base.series.period = BarPeriod::Time { seconds };
    let width = i64::from(seconds) * NS;
    for request in group {
        let Some(duration) = request.series.period.duration_nanos() else {
            continue;
        };
        let ratio = usize::try_from(duration / width).unwrap_or(1);
        base.maximum_bars = base
            .maximum_bars
            .max(request.maximum_bars.saturating_mul(ratio))
            .min(MAXIMUM_HISTORY_BARS_PER_REQUEST);
        if let (Some(window), Some(other)) = (&mut base.repair, request.repair) {
            window.start_unix_nanos = window.start_unix_nanos.min(other.start_unix_nanos);
            window.end_unix_nanos = window.end_unix_nanos.max(other.end_unix_nanos);
        }
    }
    if let Some(range) = &mut base.range {
        let span = i64::try_from(base.maximum_bars).expect("bounded history") * width;
        range.start_unix_nanos = range
            .start_unix_nanos
            .max(range.end_unix_nanos.saturating_sub(span));
    }
    base
}

fn fold(bars: &mut Vec<MarketBar>, mut bar: MarketBar, start: i64) -> Result<(), &'static str> {
    if let Some(last) = bars
        .last_mut()
        .filter(|b| b.exchange_timestamp_unix_nanos == start)
    {
        last.high = last.high.max(bar.high);
        last.low = last.low.min(bar.low);
        last.close = bar.close;
        last.volume = last
            .volume
            .checked_add(bar.volume)
            .ok_or("Intraday volume overflow")?;
    } else {
        bar.exchange_timestamp_unix_nanos = start;
        bar.exchange_timestamp_seconds = start.div_euclid(NS);
        bars.push(bar);
    }
    Ok(())
}

// Closure padding can begin mid-candle even when a sparse page never hits
// the row cap. Inside the requested span a missing minute can be genuine.
fn page_start(base: &HistoryRequest, snapshot: &HistorySnapshot, forming: bool) -> Option<i64> {
    if let Some(range) = base.range.or(base.repair) {
        return Some(range.start_unix_nanos);
    }
    let first = snapshot.bars.first()?.exchange_timestamp_unix_nanos;
    if snapshot.bars.len() + usize::from(forming) >= base.maximum_bars {
        return Some(first);
    }
    let step = base.series.period.duration_nanos()?;
    let end = snapshot.handoff_boundary_unix_nanos?.saturating_add(1);
    let count = i64::try_from(base.maximum_bars).ok()?;
    Some(
        first.min(
            end.div_euclid(step)
                .saturating_sub(count)
                .saturating_mul(step),
        ),
    )
}

pub(super) fn project(
    request: &HistoryRequest,
    base: &HistoryRequest,
    mut snapshot: HistorySnapshot,
) -> super::HistoryResult {
    if base_seconds(request).is_none() {
        return Ok(snapshot);
    }
    let width = request
        .series
        .period
        .duration_nanos()
        .ok_or("Invalid period")?;
    let id = &request.series.instrument_id;
    let mut calendar = MarketCalendarService::default();
    calendar.resolve(request.instrument.as_ref().ok_or("Missing instrument")?);
    let native = snapshot.forming.take();
    let cutoff = snapshot.handoff_boundary_unix_nanos;
    let opaque = native.is_some_and(|f| cutoff == Some(f.bar.exchange_timestamp_unix_nanos - 1));
    let mut bars: Vec<MarketBar> = Vec::new();
    let mut last_end = 0;
    let edge = page_start(base, &snapshot, native.is_some());
    for bar in snapshot.bars.into_iter().chain(native.map(|f| f.bar)) {
        let at = bar.exchange_timestamp_unix_nanos;
        let (start, end) = calendar.intraday_bucket(id, at, width);
        if edge.is_some_and(|edge| start < edge) {
            continue;
        }
        last_end = end;
        fold(&mut bars, bar, start)?;
    }
    let forming = request.range.is_none()
        && (native.is_some() || cutoff.is_some_and(|at| at.saturating_add(1) < last_end));
    if request.range.is_some()
        && base
            .range
            .is_some_and(|window| last_end > window.end_unix_nanos)
    {
        bars.pop();
    }
    let keep = request.maximum_bars + usize::from(forming);
    bars.drain(..bars.len().saturating_sub(keep));
    for (index, bar) in bars.iter_mut().enumerate() {
        bar.source_sequence = u64::try_from(index + 1).expect("bounded history");
    }
    if forming && let Some(bar) = bars.pop() {
        if opaque {
            snapshot.handoff_boundary_unix_nanos = Some(bar.exchange_timestamp_unix_nanos - 1);
        }
        snapshot.forming = Some(FormingBar { bar, trades: None });
    }
    snapshot.bars = bars;
    Ok(snapshot)
}
