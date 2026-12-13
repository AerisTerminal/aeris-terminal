//! One normalized venue classification for calendar and provider collection routing.
use crate::{MarketSessionPhase, MarketSessionSource, MarketSessionStatus};
use aeris_contracts::InstallProviderInstrument;
pub use aeris_instruments::calendar::Venue;
use aeris_instruments::calendar::classify_venue;
use chrono::{DateTime, Datelike, Duration, NaiveDate, TimeZone, Timelike, Utc, Weekday};
use chrono_tz::America::{Chicago, New_York};
use chrono_tz::Tz;

/// Normalize exchange codes published by different catalogs.
pub fn venue(code: &str) -> Option<Venue> {
    classify_venue(code)
}

/// Resolve the exchange identity supplied by a catalog, including the older
/// futures-symbol encoding.
pub fn instrument_venue(instrument: &InstallProviderInstrument) -> Option<Venue> {
    venue(&instrument.venue_id)
        .or_else(|| {
            instrument
                .provider_symbol
                .rsplit_once(':')
                .and_then(|(_, code)| venue(code))
        })
        .or_else(|| {
            instrument
                .contract_metadata
                .as_ref()
                .and_then(|meta| meta.instrument_class)
                .and_then(|class| aeris_contracts::ProviderInstrumentClass::try_from(class).ok())
                .is_some_and(|class| {
                    matches!(
                        class,
                        aeris_contracts::ProviderInstrumentClass::CryptoSpot
                            | aeris_contracts::ProviderInstrumentClass::CryptoPerpetual
                    )
                })
                .then_some(Venue::Continuous)
        })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExchangeRule {
    CmeGlobex,
    Cfe,
    UsEquity,
}

impl ExchangeRule {
    pub fn from_venue(venue: Venue) -> Option<Self> {
        match venue {
            Venue::Cme => Some(Self::CmeGlobex),
            Venue::Cfe => Some(Self::Cfe),
            Venue::UsEquity => Some(Self::UsEquity),
            Venue::Continuous => None,
        }
    }

    pub fn status(self, instrument_id: &str, at_nanos: i64) -> MarketSessionStatus {
        let unknown = || MarketSessionStatus {
            instrument_id: instrument_id.into(),
            phase: MarketSessionPhase::Unknown,
            source: MarketSessionSource::Unavailable,
            session_start_unix_nanos: None,
            session_end_unix_nanos: None,
            next_open_unix_nanos: None,
        };
        let at = DateTime::<Utc>::from_timestamp_nanos(at_nanos);
        let zone = match self {
            Self::CmeGlobex | Self::Cfe => Chicago,
            Self::UsEquity => New_York,
        };
        let local = at.with_timezone(&zone);
        let sessions: Vec<_> = (-2..=9)
            .filter_map(|offset| {
                local
                    .date_naive()
                    .checked_add_signed(Duration::days(offset))
            })
            .filter_map(|day| self.session_bounds(day))
            .collect();
        let active = sessions
            .iter()
            .find(|(start, end)| *start <= at && at < *end);
        let next = sessions.iter().find(|(start, _)| *start > at);
        let (phase, start, end) = if let Some(&(start, end)) = active {
            if self == Self::UsEquity {
                let minute = local.hour() * 60 + local.minute();
                let regular_open = point(zone, local.date_naive(), 9, 30);
                let regular_close = point(zone, local.date_naive(), 16, 0);
                if (9 * 60 + 30..16 * 60).contains(&minute) {
                    (MarketSessionPhase::Regular, regular_open, regular_close)
                } else if minute < 9 * 60 + 30 {
                    (MarketSessionPhase::PreMarket, Some(start), regular_open)
                } else {
                    (MarketSessionPhase::PostMarket, regular_close, Some(end))
                }
            } else {
                (MarketSessionPhase::Regular, Some(start), Some(end))
            }
        } else if let Some(&(start, end)) = next {
            (MarketSessionPhase::Closed, Some(start), Some(end))
        } else {
            return unknown();
        };
        MarketSessionStatus {
            instrument_id: instrument_id.into(),
            phase,
            source: MarketSessionSource::ProviderCalendar,
            session_start_unix_nanos: start.and_then(|time| time.timestamp_nanos_opt()),
            session_end_unix_nanos: end.and_then(|time| time.timestamp_nanos_opt()),
            next_open_unix_nanos: next.and_then(|(start, _)| start.timestamp_nanos_opt()),
        }
    }

    fn session_bounds(self, day: NaiveDate) -> Option<(DateTime<Utc>, DateTime<Utc>)> {
        match self {
            Self::CmeGlobex | Self::Cfe
                if !matches!(day.weekday(), Weekday::Fri | Weekday::Sat) =>
            {
                Some((
                    point(Chicago, day, 17, 0)?,
                    point(Chicago, day.succ_opt()?, 16, 0)?,
                ))
            }
            Self::UsEquity if !matches!(day.weekday(), Weekday::Sat | Weekday::Sun) => {
                Some((point(New_York, day, 4, 0)?, point(New_York, day, 20, 0)?))
            }
            _ => None,
        }
    }
}

fn point(zone: Tz, day: NaiveDate, hour: u32, minute: u32) -> Option<DateTime<Utc>> {
    zone.with_ymd_and_hms(day.year(), day.month(), day.day(), hour, minute, 0)
        .earliest()
        .map(|time| time.to_utc())
}
