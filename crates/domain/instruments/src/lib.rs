//! Provider-neutral instrument identity and versioned reference data.

pub mod calendar;

use core::fmt;
use std::error::Error;

const MAX_DECIMAL_SCALE: u8 = 18;
/// Most weekly session segments one contract may carry.
pub const MAXIMUM_SESSION_SEGMENTS: usize = 32;

/// Phase of a market session at a UTC instant.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SessionPhase {
    Open,
    Extended,
    PreOpen,
    Break,
    Closed,
    AlwaysOpen,
    Unknown,
}

/// Half-open UTC interval of a session, in milliseconds since the Unix epoch.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SessionWindow {
    pub open_utc_ms: i64,
    pub close_utc_ms: i64,
}

/// Provenance of the calendar used for one instrument.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CalendarSourceKind {
    ProviderCalendar,
    ContractHours,
    ExchangeRule,
    AlwaysOpen,
    Unknown,
}

/// A stable `Aeris` instrument identity.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct InstrumentId(String);

impl InstrumentId {
    /// Creates an instrument identifier from a non-empty platform-issued value.
    ///
    /// # Errors
    ///
    /// Returns [`InstrumentValidationError::EmptyInstrumentId`] for an empty value.
    pub fn try_new(value: impl Into<String>) -> Result<Self, InstrumentValidationError> {
        let value = value.into();
        if value.trim().is_empty() {
            return Err(InstrumentValidationError::EmptyInstrumentId);
        }
        Ok(Self(value))
    }

    /// Returns the serialized identifier value.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Asset classes understood by the provider-neutral instrument model.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AssetClass {
    Equity,
    Option,
    Future,
    ForeignExchange,
    CryptoAsset,
    FixedIncome,
    Fund,
    Index,
}

/// Trading-specific classification, including contracts that share an asset class.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum InstrumentClass {
    Equity,
    Option,
    Future,
    ForeignExchange,
    CryptoSpot,
    CryptoPerpetual,
    #[default]
    Other,
}

impl InstrumentClass {
    /// Stable wire discriminant matching persisted `ProviderInstrumentClass`.
    #[must_use]
    pub const fn to_wire_i32(self) -> i32 {
        match self {
            Self::Other => 0,
            Self::Equity => 1,
            Self::Option => 2,
            Self::Future => 3,
            Self::ForeignExchange => 4,
            Self::CryptoSpot => 5,
            Self::CryptoPerpetual => 6,
        }
    }

    /// Decodes a wire discriminant matching persisted `ProviderInstrumentClass`.
    #[must_use]
    pub const fn from_wire_i32(value: i32) -> Option<Self> {
        match value {
            0 => Some(Self::Other),
            1 => Some(Self::Equity),
            2 => Some(Self::Option),
            3 => Some(Self::Future),
            4 => Some(Self::ForeignExchange),
            5 => Some(Self::CryptoSpot),
            6 => Some(Self::CryptoPerpetual),
            _ => None,
        }
    }
}

/// Provider-sourced admissible price grid. Unknown is not a fixed-tick claim.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PriceGrid {
    Fixed(InstrumentDecimal),
    SignificantFigures { figures: u8, max_decimals: u8 },
    Unknown,
}

impl PriceGrid {
    /// Checks bounds without assuming a grid for an unverified venue.
    ///
    /// # Errors
    /// Returns an error for invalid significant-figure precision.
    pub const fn validate(self) -> Result<(), InstrumentValidationError> {
        match self {
            Self::SignificantFigures {
                figures,
                max_decimals,
            } if figures == 0 || figures > 18 || max_decimals > MAX_DECIMAL_SCALE => {
                Err(InstrumentValidationError::InvalidPriceGrid)
            }
            _ => Ok(()),
        }
    }

    /// Decimal places a price near `price_units` at `price_scale` carries on this grid, so a
    /// derived price such as an average entry reads like a traded one. `None` for an unknown
    /// grid or a non-positive price; never more than `price_scale`.
    #[must_use]
    pub fn display_decimals(self, price_units: i64, price_scale: u8) -> Option<u8> {
        if price_units <= 0 {
            return None;
        }
        let decimals = match self {
            Self::Unknown => return None,
            Self::Fixed(tick) => {
                let (mut units, mut scale) = (tick.units, tick.scale);
                while scale > 0 && units % 10 == 0 {
                    units /= 10;
                    scale -= 1;
                }
                scale
            }
            Self::SignificantFigures {
                figures,
                max_decimals,
            } => {
                // Figures beyond the integer digits are decimals; a price below one has
                // non-positive integer digits, so its leading fractional zeros count too.
                let digits = i64::from(price_units.ilog10()) + 1 - i64::from(price_scale);
                let decimals = (i64::from(figures) - digits).clamp(0, i64::from(max_decimals));
                u8::try_from(decimals).unwrap_or(max_decimals)
            }
        };
        Some(decimals.min(price_scale))
    }
}

/// The lifecycle state of an instrument revision.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InstrumentLifecycle {
    Active,
    Halted,
    Delisted,
    Expired,
}

/// Decimal precision rules for authoritative price and quantity values.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InstrumentPrecision {
    price_scale: u8,
    quantity_scale: u8,
}

/// One exact fixed-point contract value such as tick size or point value.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InstrumentDecimal {
    units: i64,
    scale: u8,
}

impl InstrumentDecimal {
    /// Creates a positive contract value with an explicit decimal scale.
    ///
    /// # Errors
    /// Returns an error for a non-positive coefficient or scale above 18.
    pub const fn try_new(units: i64, scale: u8) -> Result<Self, InstrumentValidationError> {
        if units <= 0 {
            return Err(InstrumentValidationError::NonPositiveContractValue);
        }
        if scale > MAX_DECIMAL_SCALE {
            return Err(InstrumentValidationError::ScaleOutOfRange {
                field: "contract_value",
                value: scale,
            });
        }
        Ok(Self { units, scale })
    }

    #[must_use]
    pub const fn units(self) -> i64 {
        self.units
    }

    #[must_use]
    pub const fn scale(self) -> u8 {
        self.scale
    }
}

/// Calendar date carried without a local-time or timezone assumption.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ContractDate {
    pub year: u16,
    pub month: u8,
    pub day: u8,
}

impl ContractDate {
    /// Validates the Gregorian date.
    ///
    /// # Errors
    /// Returns an error when the date is not a real calendar day.
    pub const fn validate(self) -> Result<(), InstrumentValidationError> {
        if self.year == 0 || self.month == 0 || self.month > 12 || self.day == 0 {
            return Err(InstrumentValidationError::InvalidContractDate);
        }
        let maximum_day = match self.month {
            2 if is_leap_year(self.year) => 29,
            2 => 28,
            4 | 6 | 9 | 11 => 30,
            _ => 31,
        };
        if self.day > maximum_day {
            return Err(InstrumentValidationError::InvalidContractDate);
        }
        Ok(())
    }
}

/// One weekly exchange-session segment in the named IANA timezone.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SessionHours {
    /// ISO weekday where Monday is 1 and Sunday is 7.
    pub weekday: u8,
    pub open_seconds: u32,
    pub close_seconds: u32,
    pub timezone: String,
}

impl SessionHours {
    /// Validates weekday, wall-clock bounds, and timezone identity.
    ///
    /// # Errors
    /// Returns an error when the segment cannot be interpreted safely.
    pub fn validate(&self) -> Result<(), InstrumentValidationError> {
        if !(1..=7).contains(&self.weekday)
            || self.open_seconds >= 86_400
            || self.close_seconds > 86_400
            || self.open_seconds == self.close_seconds
        {
            return Err(InstrumentValidationError::InvalidSessionHours);
        }
        if self.timezone.trim().is_empty() || self.timezone.len() > 128 {
            return Err(InstrumentValidationError::InvalidSessionHours);
        }
        Ok(())
    }
}

/// Source evidence for one contract-metadata revision.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InstrumentMetadataProvenance {
    pub provider_id: String,
    pub provider_symbol: String,
    pub display_symbol: String,
    pub session_generation: u64,
}

/// Provider-sourced futures contract terms used by trading and risk.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContractMetadata {
    pub tick_size: Option<InstrumentDecimal>,
    pub price_grid: PriceGrid,
    pub instrument_class: InstrumentClass,
    pub point_value: Option<InstrumentDecimal>,
    /// Minimum accepted order quantity. Absent means no provider quantity rule is known.
    pub order_quantity_increment: Option<InstrumentDecimal>,
    pub currency: String,
    pub expiry: Option<ContractDate>,
    pub first_notice: Option<ContractDate>,
    pub last_trade: Option<ContractDate>,
    pub session_hours: Vec<SessionHours>,
    pub provenance: InstrumentMetadataProvenance,
}

impl ContractMetadata {
    /// Validates all available contract terms without inventing missing provider values.
    ///
    /// # Errors
    /// Returns an error for malformed currency, date, hours, or source evidence.
    pub fn validate(&self) -> Result<(), InstrumentValidationError> {
        self.price_grid.validate()?;
        if self.currency.trim().is_empty() || self.currency.len() > 16 {
            return Err(InstrumentValidationError::EmptyField("contract.currency"));
        }
        for date in [self.expiry, self.first_notice, self.last_trade]
            .into_iter()
            .flatten()
        {
            date.validate()?;
        }
        if self.session_hours.len() > MAXIMUM_SESSION_SEGMENTS {
            return Err(InstrumentValidationError::TooManySessionSegments);
        }
        for segment in &self.session_hours {
            segment.validate()?;
        }
        if self.provenance.provider_id.trim().is_empty()
            || self.provenance.provider_symbol.trim().is_empty()
            || self.provenance.display_symbol.trim().is_empty()
            || self.provenance.session_generation == 0
        {
            return Err(InstrumentValidationError::InvalidMetadataProvenance);
        }
        Ok(())
    }
}

impl InstrumentPrecision {
    /// Creates bounded decimal scale rules.
    ///
    /// # Errors
    ///
    /// Returns [`InstrumentValidationError::ScaleOutOfRange`] when either scale
    /// exceeds the platform's maximum authoritative decimal scale.
    pub fn try_new(price_scale: u8, quantity_scale: u8) -> Result<Self, InstrumentValidationError> {
        if price_scale > MAX_DECIMAL_SCALE {
            return Err(InstrumentValidationError::ScaleOutOfRange {
                field: "price_scale",
                value: price_scale,
            });
        }
        if quantity_scale > MAX_DECIMAL_SCALE {
            return Err(InstrumentValidationError::ScaleOutOfRange {
                field: "quantity_scale",
                value: quantity_scale,
            });
        }
        Ok(Self {
            price_scale,
            quantity_scale,
        })
    }

    #[must_use]
    pub fn price_scale(self) -> u8 {
        self.price_scale
    }

    #[must_use]
    pub fn quantity_scale(self) -> u8 {
        self.quantity_scale
    }
}

/// An immutable, versioned view of provider-neutral instrument reference data.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InstrumentRevision {
    pub instrument_id: InstrumentId,
    pub revision: u64,
    pub asset_class: AssetClass,
    pub symbol: String,
    pub venue_id: String,
    pub trading_currency: String,
    pub precision: InstrumentPrecision,
    /// Authoritative display and validation increment in `precision.price_scale()` units.
    pub price_increment: Option<i64>,
    pub lifecycle: InstrumentLifecycle,
    pub contract: Option<ContractMetadata>,
}

impl InstrumentRevision {
    /// Validates fields whose correctness is independent of a provider adapter.
    ///
    /// # Errors
    ///
    /// Returns an instrument validation error for a zero revision or an empty
    /// symbol, venue identifier, or trading currency.
    pub fn validate(&self) -> Result<(), InstrumentValidationError> {
        if self.revision == 0 {
            return Err(InstrumentValidationError::ZeroRevision);
        }
        if self.symbol.trim().is_empty() {
            return Err(InstrumentValidationError::EmptyField("symbol"));
        }
        if self.venue_id.trim().is_empty() {
            return Err(InstrumentValidationError::EmptyField("venue_id"));
        }
        if self.trading_currency.trim().is_empty() {
            return Err(InstrumentValidationError::EmptyField("trading_currency"));
        }
        if let Some(contract) = &self.contract {
            contract.validate()?;
            if contract.currency != self.trading_currency {
                return Err(InstrumentValidationError::CurrencyMismatch);
            }
        }
        Ok(())
    }
}

/// Validation failures for instrument reference data.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum InstrumentValidationError {
    EmptyInstrumentId,
    EmptyField(&'static str),
    ScaleOutOfRange { field: &'static str, value: u8 },
    CurrencyMismatch,
    InvalidContractDate,
    InvalidMetadataProvenance,
    InvalidSessionHours,
    NonPositiveContractValue,
    InvalidPriceGrid,
    TooManySessionSegments,
    ZeroRevision,
}

impl fmt::Display for InstrumentValidationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyInstrumentId => formatter.write_str("instrument_id must not be empty"),
            Self::EmptyField(field) => write!(formatter, "{field} must not be empty"),
            Self::ScaleOutOfRange { field, value } => {
                write!(
                    formatter,
                    "{field} scale {value} exceeds {MAX_DECIMAL_SCALE}"
                )
            }
            Self::ZeroRevision => formatter.write_str("instrument revision must be non-zero"),
            Self::CurrencyMismatch => {
                formatter.write_str("contract currency differs from instrument currency")
            }
            Self::InvalidContractDate => formatter.write_str("contract date is invalid"),
            Self::InvalidMetadataProvenance => {
                formatter.write_str("contract metadata provenance is invalid")
            }
            Self::InvalidSessionHours => formatter.write_str("session hours are invalid"),
            Self::NonPositiveContractValue => {
                formatter.write_str("contract value must be positive")
            }
            Self::InvalidPriceGrid => formatter.write_str("price grid precision is invalid"),
            Self::TooManySessionSegments => {
                formatter.write_str("contract has too many session segments")
            }
        }
    }
}

impl Error for InstrumentValidationError {}

const fn is_leap_year(year: u16) -> bool {
    year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fixed_grid_shows_its_tick_decimals_at_every_price() {
        let quarter = PriceGrid::Fixed(InstrumentDecimal::try_new(25, 2).expect("tick"));
        assert_eq!(quarter.display_decimals(689_625, 2), Some(2));
        assert_eq!(quarter.display_decimals(689_612_500, 5), Some(2));
        let whole = PriceGrid::Fixed(InstrumentDecimal::try_new(500, 2).expect("tick"));
        assert_eq!(whole.display_decimals(510_000, 2), Some(0));
        let fine = PriceGrid::Fixed(InstrumentDecimal::try_new(1, 6).expect("tick"));
        assert_eq!(
            fine.display_decimals(1_234, 4),
            Some(4),
            "never more decimals than the price carries"
        );
    }

    #[test]
    fn significant_figures_give_the_decimals_left_after_the_integer_digits() {
        let grid = PriceGrid::SignificantFigures {
            figures: 5,
            max_decimals: 6,
        };
        assert_eq!(grid.display_decimals(9_552_046_429, 8), Some(3));
        assert_eq!(grid.display_decimals(7_654_512_345_678, 8), Some(0));
        assert_eq!(
            grid.display_decimals(12_345_678_901, 8),
            Some(2),
            "123.45678901 keeps five figures"
        );
        assert_eq!(
            grid.display_decimals(1_234_567, 8),
            Some(6),
            "0.01234567 counts its leading fractional zero, capped at six decimals"
        );
        let capped = PriceGrid::SignificantFigures {
            figures: 5,
            max_decimals: 1,
        };
        assert_eq!(capped.display_decimals(9_552_046_429, 8), Some(1));
    }

    #[test]
    fn an_unknown_grid_or_non_positive_price_has_no_display_precision() {
        assert_eq!(PriceGrid::Unknown.display_decimals(9_552_046_429, 8), None);
        let grid = PriceGrid::SignificantFigures {
            figures: 5,
            max_decimals: 6,
        };
        assert_eq!(grid.display_decimals(0, 8), None);
        assert_eq!(grid.display_decimals(-1, 8), None);
    }
}
