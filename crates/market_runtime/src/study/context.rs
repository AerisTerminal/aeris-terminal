//! Deterministic execution metadata, read-only chart viewport context, and
//! non-repainting multi-timeframe / lower-timeframe request alignment helpers.

use super::{StudyColor, StudyMarketSeries};
use aeris_market_data::BarPeriod;
use std::ops::Range;

/// Cause of a native/WASM study recalculation wave, surfaced to `Ctx::update_reason()`.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum StudyUpdateReason {
    /// Initial load, symbol/timeframe change, recompile, or historical backfill.
    #[default]
    Full = 0,
    /// User modified an `@input` setting without changing code or symbol/timeframe.
    Input = 1,
    /// New bar opened or previous forming bar finalized.
    BarClose = 2,
    /// Live price/tape tick update on the active bar.
    Tick = 3,
    /// Viewport pan/zoom/resize or terminal theme change (historical bar data unchanged).
    Viewport = 4,
}

/// Active chart theme palette forwarded to theme-aware studies (`super::theme`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StudyThemePalette {
    pub is_dark: bool,
    pub bg: StudyColor,
    pub surface: StudyColor,
    pub fg: StudyColor,
    pub muted_fg: StudyColor,
    pub grid: StudyColor,
    pub bull: StudyColor,
    pub bear: StudyColor,
    pub accent: StudyColor,
}

impl Default for StudyThemePalette {
    fn default() -> Self {
        Self {
            is_dark: true,
            bg: StudyColor::rgb(0x13, 0x17, 0x22),
            surface: StudyColor::rgb(0x1e, 0x22, 0x2d),
            fg: StudyColor::rgb(0xd1, 0xd4, 0xdc),
            muted_fg: StudyColor::rgb(0x78, 0x7b, 0x86),
            grid: StudyColor::rgb(0x2a, 0x2e, 0x39),
            bull: StudyColor::rgb(0x08, 0x99, 0x81),
            bear: StudyColor::rgb(0xf2, 0x36, 0x45),
            accent: StudyColor::rgb(0x29, 0x62, 0xff),
        }
    }
}

/// Active pane pixel dimensions and Y-axis transform parameters (`super::viewport`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StudyViewportGeometry {
    pub pane_width_px: f64,
    pub pane_height_px: f64,
    pub dpr: f64,
    /// Visible price at bottom edge (`y = pane_height_px - 1.0`, or margin bottom fallback).
    pub price_min: f64,
    /// Visible price at top edge (`y = 0.0`, or margin top fallback).
    pub price_max: f64,
    pub is_log_scale: bool,
    pub bar_spacing_px: f64,
    pub log_logical_offset: i32,
    pub log_coord_offset: f64,
    pub x_bar0_px: f64,
}

impl Default for StudyViewportGeometry {
    fn default() -> Self {
        Self {
            pane_width_px: 0.0,
            pane_height_px: 0.0,
            dpr: 1.0,
            price_min: 0.0,
            price_max: 0.0,
            is_log_scale: false,
            bar_spacing_px: 0.0,
            log_logical_offset: 4,
            log_coord_offset: 0.0001,
            x_bar0_px: 0.0,
        }
    }
}

/// State of the primary bar and its timeline at execution time.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct StudyBarMeta {
    /// `true` when the primary series appended at least one new bar in this wave.
    pub is_new_bar: bool,
    /// `true` when the latest primary bar is confirmed (closed / not currently forming).
    pub is_confirmed_bar: bool,
    /// Total row count on the primary output timeline.
    pub bar_count: usize,
    /// Primary market bar period when dependency 0 is a market series.
    pub bar_period: Option<BarPeriod>,
}

/// Deterministic runtime-supplied execution metadata for one study invocation.
///
/// Studies must read bar/session timing from this contract rather than calling
/// ambient wall clocks so historical replay, live updates, and tests stay reproducible.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct StudyExecutionMeta {
    /// `true` during initial or covering historical execution; `false` on live incremental waves.
    pub is_historical: bool,
    /// Primary bar state, also accessible directly on execution metadata.
    pub bar: StudyBarMeta,
    /// Deterministic evaluation timestamp in Unix nanoseconds.
    pub evaluation_time_unix_nanos: i64,
    /// Semantic reason for this execution wave.
    pub update_reason: StudyUpdateReason,
    /// First bar index whose OHLCV/orderflow data changed (`0` on `Full`).
    pub dirty_from: usize,
}

impl std::ops::Deref for StudyExecutionMeta {
    type Target = StudyBarMeta;
    fn deref(&self) -> &Self::Target {
        &self.bar
    }
}

impl std::ops::DerefMut for StudyExecutionMeta {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.bar
    }
}

impl StudyExecutionMeta {
    /// Returns `true` when executing an incremental live update rather than a covering history pass.
    #[must_use]
    pub const fn is_realtime(self) -> bool {
        !self.is_historical
    }
}

/// Read-only visible chart window context supplied by the host for viewport-aware studies.
///
/// Ordinary studies ignore this context; studies that opt in via
/// [`super::NativeStudyProgram::with_chart_context`] receive deterministic recalculation
/// notifications when the visible window, viewport geometry, or theme changes without gaining chart ownership.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct StudyChartContext {
    pub visible_start_unix_nanos: Option<i64>,
    pub visible_end_unix_nanos: Option<i64>,
    pub visible_bar_count: Option<usize>,
    pub viewport: Option<StudyViewportGeometry>,
    pub theme: Option<StudyThemePalette>,
}

impl StudyChartContext {
    /// Returns whether `timestamp_unix_nanos` falls inside the reported visible time window.
    #[must_use]
    pub fn contains_timestamp(self, timestamp_unix_nanos: i64) -> bool {
        match (self.visible_start_unix_nanos, self.visible_end_unix_nanos) {
            (Some(start), Some(end)) => {
                timestamp_unix_nanos >= start && timestamp_unix_nanos <= end
            }
            (Some(start), None) => timestamp_unix_nanos >= start,
            (None, Some(end)) => timestamp_unix_nanos <= end,
            (None, None) => false,
        }
    }
}

/// Confirmation semantics for higher-timeframe (HTF) requests.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum StudyMtfConfirmation {
    /// Only expose confirmed HTF bars (no lookahead/repainting on forming HTF bars).
    #[default]
    ConfirmedOnly,
    /// Expose the latest HTF bar whose open timestamp is `<= primary_ts`, including a forming tail.
    LatestIncludingForming,
}

/// Gap semantics for higher-timeframe (HTF) requests (Pine `barmerge.gaps_off` vs `gaps_on`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum StudyMtfGapPolicy {
    /// Carry the resolved HTF bar forward across every intervening primary bar.
    #[default]
    CarryForward,
    /// Emit `Some(index)` only on the first primary bar that observes a newly available HTF bar.
    Gaps,
}

/// Reproducible higher-timeframe alignment policy for `align_higher_timeframe_bar`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct StudyRequestContext {
    pub confirmation: StudyMtfConfirmation,
    pub gaps: StudyMtfGapPolicy,
}

const NANOS_PER_SECOND: i64 = 1_000_000_000;
const SECONDS_PER_DAY: i64 = 86_400;
const NANOS_PER_DAY: i64 = SECONDS_PER_DAY * NANOS_PER_SECOND;

/// Converts days since Unix epoch (1970-01-01) to Gregorian `(year, month 1..=12, day 1..=31)`
/// using Howard Hinnant's civil-from-days algorithm.
#[allow(
    clippy::cast_possible_truncation,
    reason = "`m` is in `1..=12` and `d` is in `1..=31` by construction."
)]
const fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097).cast_unsigned(); // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365; // [0, 399]
    let y = yoe.cast_signed() + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 }; // [1, 12]
    let year = if m <= 2 { y + 1 } else { y };
    (year, m as u32, d as u32)
}

/// Converts Gregorian `(year, month 1..=12, day 1..=31)` to days since Unix epoch (1970-01-01).
const fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400).cast_unsigned(); // [0, 399]
    let m = month as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + day as u64 - 1; // [0, 365]
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy; // [0, 146096]
    era * 146_097 + doe.cast_signed() - 719_468
}

const fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        2 => {
            let is_leap = (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0);
            if is_leap { 29 } else { 28 }
        }
        _ => 30,
    }
}

/// Advances a UTC Unix-nanosecond timestamp by `months` calendar months, clamping the day of month
/// to the target month's length and preserving time-of-day nanoseconds.
fn add_utc_months_nanos(open_ns: i64, months: u32) -> Option<i64> {
    let days = open_ns.div_euclid(NANOS_PER_DAY);
    let time_of_day = open_ns.rem_euclid(NANOS_PER_DAY);
    let (year, month, day) = civil_from_days(days);
    let zero_based_month = i64::from(month - 1).checked_add(i64::from(months))?;
    let next_year = year.checked_add(zero_based_month.div_euclid(12))?;
    let next_month = u32::try_from(zero_based_month.rem_euclid(12) + 1).ok()?;
    let next_day = day.min(days_in_month(next_year, next_month));
    let next_days = days_from_civil(next_year, next_month, next_day);
    next_days
        .checked_mul(NANOS_PER_DAY)?
        .checked_add(time_of_day)
}

/// Returns the deterministic close boundary (in Unix nanoseconds) for an HTF bar starting at
/// `open_ns` with the given `period`.
///
/// For calendar periods (`Session`, `Week`, `Month`), uses the nominal calendar span clamped to
/// `next_open_ns` when the subsequent bar is present, so a mid-period bar is never exposed before
/// it closes even when `next_open_ns` is absent or `!htf.forming()`.
fn estimated_bar_close_nanos(
    open_ns: i64,
    period: BarPeriod,
    next_open_ns: Option<i64>,
) -> Option<i64> {
    let nominal = match period {
        BarPeriod::Time { seconds } => {
            let dur = i64::from(seconds).checked_mul(NANOS_PER_SECOND)?;
            open_ns.checked_add(dur)?
        }
        BarPeriod::Session { days } => {
            let dur = i64::from(days.max(1)).checked_mul(NANOS_PER_DAY)?;
            open_ns.checked_add(dur)?
        }
        BarPeriod::Week { weeks } => {
            let dur = i64::from(weeks.max(1))
                .checked_mul(7)?
                .checked_mul(NANOS_PER_DAY)?;
            open_ns.checked_add(dur)?
        }
        BarPeriod::Month { months } => add_utc_months_nanos(open_ns, months.max(1))?,
        BarPeriod::Tick { .. } => return next_open_ns,
    };
    Some(match next_open_ns {
        Some(next) if next > open_ns => nominal.min(next),
        _ => nominal,
    })
}

fn resolve_htf_index_at(
    primary_timestamp_unix_nanos: i64,
    htf: &StudyMarketSeries,
    confirmation: StudyMtfConfirmation,
) -> Option<usize> {
    let bars = htf.bars();
    if bars.is_empty() {
        return None;
    }
    let count = bars
        .partition_point(|bar| bar.exchange_timestamp_unix_nanos <= primary_timestamp_unix_nanos);
    let mut candidate = count.checked_sub(1)?;

    if confirmation == StudyMtfConfirmation::ConfirmedOnly {
        let is_forming_tail = candidate + 1 == bars.len() && htf.forming();
        let bar = bars.get(candidate)?;
        let next_open_ns = bars
            .get(candidate + 1)
            .map(|next| next.exchange_timestamp_unix_nanos);
        let still_open_by_clock = estimated_bar_close_nanos(
            bar.exchange_timestamp_unix_nanos,
            htf.series().period,
            next_open_ns,
        )
        .is_some_and(|close_ns| close_ns > primary_timestamp_unix_nanos);
        if is_forming_tail || still_open_by_clock {
            candidate = candidate.checked_sub(1)?;
        }
    }
    Some(candidate)
}

/// Aligns one primary-series timestamp to a higher-timeframe `StudyMarketSeries` bar index
/// with explicit confirmation and gap semantics.
///
/// With `StudyMtfConfirmation::ConfirmedOnly` (the default), a higher-timeframe bar is never
/// exposed before it closes, preventing accidental lookahead and historical repainting.
#[must_use]
pub fn align_higher_timeframe_bar(
    primary_timestamp_unix_nanos: i64,
    previous_primary_timestamp_unix_nanos: Option<i64>,
    htf: &StudyMarketSeries,
    request: StudyRequestContext,
) -> Option<usize> {
    let current = resolve_htf_index_at(primary_timestamp_unix_nanos, htf, request.confirmation)?;
    if request.gaps == StudyMtfGapPolicy::Gaps
        && let Some(prev_ts) = previous_primary_timestamp_unix_nanos
        && resolve_htf_index_at(prev_ts, htf, request.confirmation) == Some(current)
    {
        return None;
    }
    Some(current)
}

/// Returns the half-open index range `[start, end)` of lower-timeframe (intrabar) bars
/// whose exchange timestamps lie inside `[bar_start_unix_nanos, bar_end_exclusive_unix_nanos)`.
///
/// Runs in `O(log N)` without allocating.
#[must_use]
pub fn intrabar_range(
    bar_start_unix_nanos: i64,
    bar_end_exclusive_unix_nanos: i64,
    ltf: &StudyMarketSeries,
) -> Range<usize> {
    if bar_start_unix_nanos >= bar_end_exclusive_unix_nanos {
        return 0..0;
    }
    let bars = ltf.bars();
    let start =
        bars.partition_point(|bar| bar.exchange_timestamp_unix_nanos < bar_start_unix_nanos);
    let end = bars
        .partition_point(|bar| bar.exchange_timestamp_unix_nanos < bar_end_exclusive_unix_nanos);
    start..end
}
