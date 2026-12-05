//! Folds a provider's secondary series (open interest, liquidations) onto the bar opens of the
//! chart series it accompanies.
//!
//! Providers bucket these samples at their own resolution: an exchange that has no weekly or
//! monthly open-interest period answers in day buckets. Every sample is folded into the chart
//! bar that contains it, through the same market calendar that names trade-built bars, so a
//! secondary series carries exactly one point per chart bar and never a timestamp between two.

use std::collections::BTreeMap;

use aeris_instruments::CalendarSourceKind;
use aeris_market_data::BarPeriod;
use aeris_provider_spi::{LiquidationSample, OpenInterestSample};

use super::calendar::{CalendarBarPeriod, CalendarBarStamp, MarketCalendarService};

const NANOS_PER_SECOND: i64 = 1_000_000_000;
const NANOS_PER_MILLI: i64 = 1_000_000;

/// A secondary series sample whose period has no bar opens this instrument can name.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct UnalignablePeriod;

impl std::fmt::Display for UnalignablePeriod {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("this interval's bar opens are unknown for the instrument")
    }
}

/// Why a secondary series cannot be folded onto its chart bars.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum ChartBarAlignmentError {
    /// The instrument names a provider that is not registered.
    UnknownProvider(String),
    /// The period has no bar opens the instrument's calendar can name.
    UnalignablePeriod(UnalignablePeriod),
}

impl std::fmt::Display for ChartBarAlignmentError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownProvider(provider) => write!(formatter, "unknown provider {provider}"),
            Self::UnalignablePeriod(error) => error.fmt(formatter),
        }
    }
}

/// Bar opens of one chart series: its period, the instrument calendar and the stamp its
/// provider gives calendar bars.
pub(crate) struct BarOpens<'a> {
    calendar: &'a MarketCalendarService,
    instrument_id: &'a str,
    period: BarPeriod,
    stamp: CalendarBarStamp,
}

impl<'a> BarOpens<'a> {
    /// # Errors
    /// Returns [`UnalignablePeriod`] for tick bars, multi-week or multi-month bars, an instrument
    /// without a known calendar on a calendar period, and session-stamped bars longer than one
    /// session, whose open the calendar cannot name from a sample time alone.
    pub(crate) fn new(
        calendar: &'a MarketCalendarService,
        instrument_id: &'a str,
        period: BarPeriod,
        stamp: CalendarBarStamp,
    ) -> Result<Self, UnalignablePeriod> {
        let calendar_period = match period {
            BarPeriod::Time { seconds } if seconds > 0 => None,
            BarPeriod::Session { days } if days > 0 => Some(CalendarBarPeriod::Session(days)),
            BarPeriod::Week { weeks: 1 } => Some(CalendarBarPeriod::Week),
            BarPeriod::Month { months: 1 } => Some(CalendarBarPeriod::Month),
            _ => return Err(UnalignablePeriod),
        };
        if let Some(calendar_period) = calendar_period {
            if calendar.source_kind(instrument_id) == CalendarSourceKind::Unknown {
                return Err(UnalignablePeriod);
            }
            if stamp == CalendarBarStamp::SessionOpen
                && calendar_period != CalendarBarPeriod::Session(1)
            {
                return Err(UnalignablePeriod);
            }
        }
        Ok(Self {
            calendar,
            instrument_id,
            period,
            stamp,
        })
    }

    /// Open timestamp (Unix nanoseconds) of the chart bar containing `at_unix_nanos`.
    fn bar_open(&self, at_unix_nanos: i64) -> i64 {
        let calendar_period = match self.period {
            BarPeriod::Time { seconds } => {
                let duration = i64::from(seconds).saturating_mul(NANOS_PER_SECOND);
                return at_unix_nanos.div_euclid(duration).saturating_mul(duration);
            }
            BarPeriod::Session { days } => CalendarBarPeriod::Session(days),
            BarPeriod::Week { .. } => CalendarBarPeriod::Week,
            BarPeriod::Month { .. } => CalendarBarPeriod::Month,
            BarPeriod::Tick { .. } => return at_unix_nanos,
        };
        self.calendar
            .bar_open_stamp(
                self.instrument_id,
                at_unix_nanos.div_euclid(NANOS_PER_MILLI),
                calendar_period,
                self.stamp,
            )
            .saturating_mul(NANOS_PER_MILLI)
    }

    /// Folds open-interest samples into one per chart bar: the newest close and notional, the
    /// highest high and the lowest low of every sample the bar contains.
    pub(crate) fn fold_open_interest(
        &self,
        samples: impl IntoIterator<Item = OpenInterestSample>,
    ) -> Vec<OpenInterestSample> {
        let mut ordered = samples.into_iter().collect::<Vec<_>>();
        ordered.sort_by_key(|sample| sample.timestamp_unix_nanos);
        let mut bars = BTreeMap::<i64, OpenInterestSample>::new();
        for sample in ordered {
            let open = self.bar_open(sample.timestamp_unix_nanos);
            let high = sample.high_contracts.unwrap_or(sample.contracts);
            let low = sample.low_contracts.unwrap_or(sample.contracts);
            bars.entry(open)
                .and_modify(|bar| {
                    bar.contracts = sample.contracts;
                    bar.high_contracts = Some(
                        bar.high_contracts
                            .unwrap_or(bar.contracts)
                            .max(high)
                            .max(sample.contracts),
                    );
                    bar.low_contracts = Some(
                        bar.low_contracts
                            .unwrap_or(bar.contracts)
                            .min(low)
                            .min(sample.contracts),
                    );
                    if sample.notional_usd.is_some() {
                        bar.notional_usd = sample.notional_usd;
                    }
                })
                .or_insert(OpenInterestSample {
                    timestamp_unix_nanos: open,
                    high_contracts: Some(high.max(sample.contracts)),
                    low_contracts: Some(low.min(sample.contracts)),
                    ..sample
                });
        }
        bars.into_values().collect()
    }

    /// Folds liquidation samples into one per chart bar by summing every sample the bar contains.
    pub(crate) fn fold_liquidations(
        &self,
        samples: impl IntoIterator<Item = LiquidationSample>,
    ) -> Vec<LiquidationSample> {
        let mut bars = BTreeMap::<i64, LiquidationSample>::new();
        for sample in samples {
            let open = self.bar_open(sample.timestamp_unix_nanos);
            let bar = bars.entry(open).or_insert(LiquidationSample {
                timestamp_unix_nanos: open,
                long_usd: 0.0,
                short_usd: 0.0,
                long_contracts: 0.0,
                short_contracts: 0.0,
            });
            bar.long_usd += sample.long_usd;
            bar.short_usd += sample.short_usd;
            bar.long_contracts += sample.long_contracts;
            bar.short_contracts += sample.short_contracts;
        }
        bars.into_values().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::super::calendar::CalendarSource;
    use super::*;

    const DAY: i64 = 86_400 * NANOS_PER_SECOND;
    /// Monday 2026-11-02 00:00 UTC.
    const MONDAY: i64 = 1_793_577_600 * NANOS_PER_SECOND;

    fn continuous_calendar() -> MarketCalendarService {
        let mut calendar = MarketCalendarService::default();
        calendar.insert("crypto".into(), CalendarSource::AlwaysOpen);
        calendar
    }

    fn open_interest(timestamp_unix_nanos: i64, contracts: f64) -> OpenInterestSample {
        OpenInterestSample {
            timestamp_unix_nanos,
            contracts,
            high_contracts: Some(contracts),
            low_contracts: Some(contracts),
            notional_usd: None,
        }
    }

    #[test]
    fn daily_open_interest_folds_into_one_point_per_monday_week_bar() {
        let calendar = continuous_calendar();
        let weeks = BarOpens::new(
            &calendar,
            "crypto",
            BarPeriod::Week { weeks: 1 },
            CalendarBarStamp::TradingDateMidnightUtc,
        )
        .expect("weekly bars of a continuous market have opens");
        // Fourteen daily samples, Monday to the next Sunday twice, as Binance answers a weekly
        // chart: before folding, each one would be its own slot between two weekly candles.
        let daily = (0_u8..14)
            .map(|day| open_interest(MONDAY + i64::from(day) * DAY, 100.0 + f64::from(day)));
        let folded = weeks.fold_open_interest(daily);
        assert_eq!(
            folded
                .iter()
                .map(|bar| bar.timestamp_unix_nanos)
                .collect::<Vec<_>>(),
            vec![MONDAY, MONDAY + 7 * DAY]
        );
        assert_eq!(folded[0].contracts, 106.0);
        assert_eq!(folded[0].high_contracts, Some(106.0));
        assert_eq!(folded[0].low_contracts, Some(100.0));
        assert_eq!(folded[1].contracts, 113.0);
        assert_eq!(folded[1].low_contracts, Some(107.0));
    }

    #[test]
    fn samples_at_a_bar_open_and_just_before_the_next_share_one_bar() {
        let calendar = continuous_calendar();
        let months = BarOpens::new(
            &calendar,
            "crypto",
            BarPeriod::Month { months: 1 },
            CalendarBarStamp::TradingDateMidnightUtc,
        )
        .expect("monthly bars of a continuous market have opens");
        // 2026-11-01 00:00 UTC and 2026-11-30 23:59:59 UTC.
        let november = 1_793_491_200 * NANOS_PER_SECOND;
        let december = november + 30 * DAY;
        let folded = months.fold_open_interest([
            open_interest(november, 1.0),
            open_interest(december - NANOS_PER_SECOND, 2.0),
            open_interest(december, 3.0),
        ]);
        assert_eq!(
            folded
                .iter()
                .map(|bar| (bar.timestamp_unix_nanos, bar.contracts))
                .collect::<Vec<_>>(),
            vec![(november, 2.0), (december, 3.0)]
        );
    }

    #[test]
    fn liquidations_between_bar_opens_sum_into_the_containing_bar() {
        let calendar = continuous_calendar();
        let weeks = BarOpens::new(
            &calendar,
            "crypto",
            BarPeriod::Week { weeks: 1 },
            CalendarBarStamp::TradingDateMidnightUtc,
        )
        .expect("weekly bars");
        let sample = |at: i64, long_usd: f64| LiquidationSample {
            timestamp_unix_nanos: at,
            long_usd,
            short_usd: 1.0,
            long_contracts: 0.5,
            short_contracts: 0.25,
        };
        let folded =
            weeks.fold_liquidations([sample(MONDAY + DAY, 10.0), sample(MONDAY + 3 * DAY, 5.0)]);
        assert_eq!(folded.len(), 1);
        assert_eq!(folded[0].timestamp_unix_nanos, MONDAY);
        assert_eq!(folded[0].long_usd, 15.0);
        assert_eq!(folded[0].short_usd, 2.0);
        assert_eq!(folded[0].long_contracts, 1.0);
    }

    #[test]
    fn fixed_bars_keep_aligned_samples_and_unknown_calendar_periods_are_refused() {
        let calendar = continuous_calendar();
        let hours = BarOpens::new(
            &calendar,
            "crypto",
            BarPeriod::Time { seconds: 3_600 },
            CalendarBarStamp::TradingDateMidnightUtc,
        )
        .expect("fixed bars");
        let folded = hours.fold_open_interest([
            open_interest(MONDAY, 1.0),
            open_interest(MONDAY + 3_600 * NANOS_PER_SECOND, 2.0),
        ]);
        assert_eq!(folded.len(), 2);
        assert!(
            BarOpens::new(
                &calendar,
                "unregistered",
                BarPeriod::Week { weeks: 1 },
                CalendarBarStamp::TradingDateMidnightUtc,
            )
            .is_err()
        );
        assert!(
            BarOpens::new(
                &calendar,
                "crypto",
                BarPeriod::Week { weeks: 1 },
                CalendarBarStamp::SessionOpen,
            )
            .is_err()
        );
    }
}
