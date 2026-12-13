//! The scan's study operands: the chart's built-in moving averages, the prior highest high and
//! lowest low, and relative volume.
//!
//! Each study is one descriptor: its parameters (kind, default, bounds), its output lines and
//! its calculation. The moving averages build the same `aeris_charts_indicators` incremental
//! state the chart builds over the same bars, so the scan's value is the chart's value. The
//! evaluator, the desktop builder and saved-scan persistence all read this table, so adding a
//! study is one entry here. Identifiers are the study names saved scans store; a saved scan
//! naming a study this build no longer offers is dropped on load.
//!
//! Every other indicator is an Aeris Script, not a scan operand.

use aeris_charts_indicators::IncrementalState;

use super::{
    MAXIMUM_SCAN_NUMBER_SCALE, MAXIMUM_SCAN_PERIOD, ScanBars, ScanDefinitionError, ScanNumber,
};

/// Most parameters one study takes: Know Sure Thing reads four rates of change, four
/// smoothings and a signal.
pub const MAXIMUM_SCAN_STUDY_PARAMETERS: usize = 9;

/// Recursive formulas (EMA, RSI, ATR, ...) depend on how much history seeds them. This many
/// periods of warm-up bring their current value within display precision of a chart that
/// loaded longer history.
const RECURSIVE_WARMUP_PERIODS: usize = 10;

/// One study a scan operand can read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ScanStudy {
    Sma,
    Ema,
    /// Highest high of the `period` bars before the current bar.
    HighestHigh,
    /// Lowest low of the `period` bars before the current bar.
    LowestLow,
    /// Current volume divided by the mean volume of the previous `period` bars.
    RelativeVolume,
}

impl ScanStudy {
    #[must_use]
    pub fn descriptor(self) -> &'static ScanStudyDescriptor {
        &SCAN_STUDIES[self as usize]
    }

    /// The study a saved scan names, if this build offers it.
    #[must_use]
    pub fn from_identifier(identifier: &str) -> Option<Self> {
        SCAN_STUDIES
            .iter()
            .find(|descriptor| descriptor.identifier == identifier)
            .map(|descriptor| descriptor.study)
    }
}

/// Every study, in menu order within each family.
#[must_use]
pub fn scan_studies() -> &'static [ScanStudyDescriptor] {
    &SCAN_STUDIES
}

/// The menu group a study is listed under.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ScanStudyFamily {
    MovingAverages,
    BandsAndChannels,
    Volume,
}

impl ScanStudyFamily {
    pub const ALL: [Self; 3] = [Self::MovingAverages, Self::BandsAndChannels, Self::Volume];
}

/// How a parameter's value is entered and checked.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ScanStudyParameterKind {
    /// A whole number of bars.
    Period,
    /// A decimal such as a band width or a multiplier.
    Decimal,
    /// Off (0) or on (1).
    Toggle,
}

/// What a parameter sets; its identifier is the chart's parameter name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ScanStudyParameterName {
    Period,
    Deviation,
    Multiplier,
    Percent,
    Exponential,
    Fast,
    Slow,
    Signal,
    KPeriod,
    DPeriod,
    RsiPeriod,
    StochasticPeriod,
    Offset,
    Sigma,
    Divisor,
    Annualization,
    RocPeriod1,
    RocPeriod2,
    RocPeriod3,
    RocPeriod4,
    Smoothing1,
    Smoothing2,
    Smoothing3,
    Smoothing4,
    Long,
    Short,
    LongPeriod,
    MediumPeriod,
    ShortPeriod,
    Smoothing,
    EmaPeriod,
    SumPeriod,
    BbPeriod,
    BbMult,
    KcPeriod,
    KcMult,
}

impl ScanStudyParameterName {
    #[must_use]
    pub const fn identifier(self) -> &'static str {
        match self {
            Self::Period => "period",
            Self::Deviation => "deviation",
            Self::Multiplier => "multiplier",
            Self::Percent => "percent",
            Self::Exponential => "exponential",
            Self::Fast => "fast",
            Self::Slow => "slow",
            Self::Signal => "signal",
            Self::KPeriod => "k_period",
            Self::DPeriod => "d_period",
            Self::RsiPeriod => "rsi_period",
            Self::StochasticPeriod => "stochastic_period",
            Self::Offset => "offset",
            Self::Sigma => "sigma",
            Self::Divisor => "divisor",
            Self::Annualization => "annualization",
            Self::RocPeriod1 => "roc_1",
            Self::RocPeriod2 => "roc_2",
            Self::RocPeriod3 => "roc_3",
            Self::RocPeriod4 => "roc_4",
            Self::Smoothing1 => "smoothing_1",
            Self::Smoothing2 => "smoothing_2",
            Self::Smoothing3 => "smoothing_3",
            Self::Smoothing4 => "smoothing_4",
            Self::Long => "long",
            Self::Short => "short",
            Self::LongPeriod => "long_period",
            Self::MediumPeriod => "medium_period",
            Self::ShortPeriod => "short_period",
            Self::Smoothing => "smoothing",
            Self::EmaPeriod => "ema_period",
            Self::SumPeriod => "sum_period",
            Self::BbPeriod => "bb_period",
            Self::BbMult => "bb_mult",
            Self::KcPeriod => "kc_period",
            Self::KcMult => "kc_mult",
        }
    }
}

/// One parameter of a study, with its default and inclusive bounds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ScanStudyParameter {
    pub name: ScanStudyParameterName,
    pub kind: ScanStudyParameterKind,
    pub default: ScanNumber,
    pub minimum: ScanNumber,
    pub maximum: ScanNumber,
}

impl ScanStudyParameter {
    /// Whether `value` is a value of this parameter.
    #[must_use]
    pub fn admits(&self, value: ScanNumber) -> bool {
        if value.scale > MAXIMUM_SCAN_NUMBER_SCALE
            || (self.kind != ScanStudyParameterKind::Decimal && value.whole().is_none())
        {
            return false;
        }
        let value = value.value();
        self.minimum.value() <= value && value <= self.maximum.value()
    }
}

/// What one output line of a study is; its identifier is what saved scans store.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ScanStudyOutputName {
    /// The only line of a single-line study.
    Value,
    Upper,
    Basis,
    Lower,
    Curve,
    Macd,
    Signal,
    Histogram,
    PercentK,
    PercentD,
    AroonUp,
    AroonDown,
    Trix,
    Kst,
    Tsi,
    Fisher,
    Trigger,
    PlusDi,
    MinusDi,
    Adx,
    Conversion,
    Base,
    LeadingA,
    LeadingB,
    PlusVi,
    MinusVi,
    PercentB,
    BandWidth,
    Klinger,
    Pvo,
}

impl ScanStudyOutputName {
    #[must_use]
    pub const fn identifier(self) -> &'static str {
        match self {
            Self::Value => "value",
            Self::Upper => "upper",
            Self::Basis => "basis",
            Self::Lower => "lower",
            Self::Curve => "curve",
            Self::Macd => "macd",
            Self::Signal => "signal",
            Self::Histogram => "histogram",
            Self::PercentK => "percent_k",
            Self::PercentD => "percent_d",
            Self::AroonUp => "aroon_up",
            Self::AroonDown => "aroon_down",
            Self::Trix => "trix",
            Self::Kst => "kst",
            Self::Tsi => "tsi",
            Self::Fisher => "fisher",
            Self::Trigger => "trigger",
            Self::PlusDi => "plus_di",
            Self::MinusDi => "minus_di",
            Self::Adx => "adx",
            Self::Conversion => "conversion",
            Self::Base => "base",
            Self::LeadingA => "leading_a",
            Self::LeadingB => "leading_b",
            Self::PlusVi => "plus_vi",
            Self::MinusVi => "minus_vi",
            Self::PercentB => "percent_b",
            Self::BandWidth => "bandwidth",
            Self::Klinger => "klinger",
            Self::Pvo => "pvo",
        }
    }
}

/// The units an output's values are in, which decide how they are shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ScanValueUnit {
    /// The instrument's price units, such as a moving average or a band.
    Price,
    /// A unitless level, such as an oscillator reading or a percentage.
    Number,
    /// A multiple of a reference, such as volume relative to its average.
    Multiple,
    /// Volume-weighted quantities, which reach millions.
    Quantity,
}

/// One output line of a study.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ScanStudyOutput {
    pub name: ScanStudyOutputName,
    pub unit: ScanValueUnit,
}

/// How a study's values are computed.
#[derive(Clone, Copy, Debug)]
enum Calculation {
    /// The chart's own incremental formula state.
    Chart(fn(Values<'_>) -> IncrementalState),
    /// The extreme of the bars before the current one, which no chart study draws.
    PriorHighest,
    PriorLowest,
    /// The bar's volume over the mean volume of the `period` bars before it.
    RelativeVolume,
}

/// One study of the table.
#[derive(Clone, Copy, Debug)]
pub struct ScanStudyDescriptor {
    pub study: ScanStudy,
    /// The Aeris Charts schema name, stored by saved scans.
    pub identifier: &'static str,
    pub family: ScanStudyFamily,
    /// Parameters in the order a study operand holds their values.
    pub parameters: &'static [ScanStudyParameter],
    /// Output lines in the order a study operand indexes them.
    pub outputs: &'static [ScanStudyOutput],
    calculation: Calculation,
    /// Bars one instrument needs so the current value is settled.
    history: fn(Values<'_>) -> usize,
}

impl ScanStudyDescriptor {
    #[must_use]
    pub fn parameter_index(&self, name: ScanStudyParameterName) -> Option<usize> {
        self.parameters
            .iter()
            .position(|parameter| parameter.name == name)
    }

    #[must_use]
    pub fn output_index(&self, name: ScanStudyOutputName) -> Option<usize> {
        self.outputs.iter().position(|output| output.name == name)
    }
}

/// A study as one side of a condition: which study, its parameter values and the line read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ScanStudyOperand {
    pub study: ScanStudy,
    /// Values in the descriptor's parameter order; the slots past its parameters are zero.
    pub parameters: [ScanNumber; MAXIMUM_SCAN_STUDY_PARAMETERS],
    /// Index into the descriptor's outputs.
    pub output: usize,
}

impl ScanStudyOperand {
    /// The study's first line with every parameter at its default.
    #[must_use]
    pub fn new(study: ScanStudy) -> Self {
        let mut parameters = [ScanNumber::default(); MAXIMUM_SCAN_STUDY_PARAMETERS];
        for (slot, parameter) in parameters.iter_mut().zip(study.descriptor().parameters) {
            *slot = parameter.default;
        }
        Self {
            study,
            parameters,
            output: 0,
        }
    }

    #[must_use]
    pub fn output_descriptor(&self) -> Option<&'static ScanStudyOutput> {
        self.study.descriptor().outputs.get(self.output)
    }

    pub(super) fn validate(&self) -> Result<(), ScanDefinitionError> {
        let descriptor = self.study.descriptor();
        if self.output >= descriptor.outputs.len() {
            return Err(ScanDefinitionError::OutputOutOfRange);
        }
        for (index, value) in self.parameters.iter().enumerate() {
            let admitted = descriptor.parameters.get(index).map_or_else(
                || *value == ScanNumber::default(),
                |parameter| parameter.admits(*value),
            );
            if !admitted {
                return Err(ScanDefinitionError::ParameterOutOfRange);
            }
        }
        Ok(())
    }

    pub(super) fn history_bars(&self) -> usize {
        (self.study.descriptor().history)(Values(&self.parameters))
    }

    /// Every output line of the study over `bars`, row-aligned; `None` before warm-up.
    pub(super) fn series(&self, bars: &ScanBars) -> Vec<Vec<Option<f64>>> {
        let descriptor = self.study.descriptor();
        let values = Values(&self.parameters);
        match descriptor.calculation {
            Calculation::Chart(build) => {
                let mut state = build(values);
                state.rebuild_from(bars.input(), 0);
                (0..descriptor.outputs.len())
                    .map(|output| {
                        let computed = state.output(output);
                        let from = state.output_from(output);
                        (0..bars.len())
                            .map(|row| {
                                row.checked_sub(from)
                                    .and_then(|offset| computed.get(offset))
                                    .copied()
                                    .filter(|value| value.is_finite())
                            })
                            .collect()
                    })
                    .collect()
            }
            Calculation::PriorHighest => {
                vec![prior_extreme(&bars.high, values.whole(0), f64::max)]
            }
            Calculation::PriorLowest => vec![prior_extreme(&bars.low, values.whole(0), f64::min)],
            Calculation::RelativeVolume => vec![relative_volume(&bars.volume, values.whole(0))],
        }
    }
}

/// Each row's volume divided by the mean of the `period` rows before it; absent until
/// `period` rows precede it or while that mean is not positive.
fn relative_volume(volumes: &[f64], period: usize) -> Vec<Option<f64>> {
    (0..volumes.len())
        .map(|row| {
            if period == 0 || row < period {
                return None;
            }
            let mean = volumes[row - period..row].iter().sum::<f64>()
                / f64::from(u32::try_from(period).unwrap_or(u32::MAX));
            (mean > 0.0)
                .then(|| volumes[row] / mean)
                .filter(|value| value.is_finite())
        })
        .collect()
}

/// The extreme of the `period` values before each row; absent until `period` rows precede it.
fn prior_extreme(values: &[f64], period: usize, pick: fn(f64, f64) -> f64) -> Vec<Option<f64>> {
    (0..values.len())
        .map(|row| {
            (period > 0 && row >= period)
                .then(|| values[row - period..row].iter().copied().reduce(pick))
                .flatten()
        })
        .collect()
}

/// A validated operand's parameter values, read by position.
#[derive(Clone, Copy, Debug)]
struct Values<'a>(&'a [ScanNumber; MAXIMUM_SCAN_STUDY_PARAMETERS]);

impl Values<'_> {
    fn whole(self, index: usize) -> usize {
        self.0[index]
            .whole()
            .and_then(|whole| usize::try_from(whole).ok())
            .unwrap_or(0)
    }
}

const fn recursive(period: usize) -> usize {
    period.saturating_mul(RECURSIVE_WARMUP_PERIODS)
}

const fn whole(units: i64) -> ScanNumber {
    ScanNumber { units, scale: 0 }
}

const fn period_named(name: ScanStudyParameterName, default: i64) -> ScanStudyParameter {
    ScanStudyParameter {
        name,
        kind: ScanStudyParameterKind::Period,
        default: whole(default),
        minimum: whole(1),
        maximum: whole(MAXIMUM_SCAN_PERIOD as i64),
    }
}

const fn period(default: i64) -> ScanStudyParameter {
    period_named(ScanStudyParameterName::Period, default)
}

const fn line(name: ScanStudyOutputName, unit: ScanValueUnit) -> ScanStudyOutput {
    ScanStudyOutput { name, unit }
}

use ScanStudyFamily as Family;
use ScanStudyOutputName as Output;
use ScanValueUnit as Unit;

const PRICE: &[ScanStudyOutput] = &[line(Output::Value, Unit::Price)];

/// Indexed by [`ScanStudy`]; `the_table_is_indexed_by_study` checks the order.
static SCAN_STUDIES: [ScanStudyDescriptor; 5] = [
    ScanStudyDescriptor {
        study: ScanStudy::Sma,
        identifier: "sma",
        family: Family::MovingAverages,
        parameters: &[period(20)],
        outputs: PRICE,
        calculation: Calculation::Chart(|values| IncrementalState::sma(values.whole(0))),
        history: |values| values.whole(0),
    },
    ScanStudyDescriptor {
        study: ScanStudy::Ema,
        identifier: "ema",
        family: Family::MovingAverages,
        parameters: &[period(20)],
        outputs: PRICE,
        calculation: Calculation::Chart(|values| IncrementalState::ema(values.whole(0))),
        history: |values| recursive(values.whole(0)),
    },
    ScanStudyDescriptor {
        study: ScanStudy::HighestHigh,
        identifier: "highest_high",
        family: Family::BandsAndChannels,
        parameters: &[period(20)],
        outputs: PRICE,
        calculation: Calculation::PriorHighest,
        history: |values| values.whole(0) + 1,
    },
    ScanStudyDescriptor {
        study: ScanStudy::LowestLow,
        identifier: "lowest_low",
        family: Family::BandsAndChannels,
        parameters: &[period(20)],
        outputs: PRICE,
        calculation: Calculation::PriorLowest,
        history: |values| values.whole(0) + 1,
    },
    ScanStudyDescriptor {
        study: ScanStudy::RelativeVolume,
        identifier: "relative_volume",
        family: Family::Volume,
        parameters: &[period(20)],
        outputs: &[line(Output::Value, Unit::Multiple)],
        calculation: Calculation::RelativeVolume,
        history: |values| values.whole(0) + 1,
    },
];

#[cfg(test)]
mod tests {
    use super::*;

    /// A deterministic random walk with ranges and volumes, `length` bars long.
    fn fixture(length: usize) -> ScanBars {
        let mut seed = 0x2545_f491_4f6c_dd1d_u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            f64::from(u32::try_from(seed >> 32).expect("high half fits")) / f64::from(u32::MAX)
        };
        let mut bars = ScanBars::default();
        let mut close = 100.0;
        for day in 0..length {
            let open = close;
            close = open * (1.0 + (next() - 0.5) * 0.04);
            let high = open.max(close) * (1.0 + next() * 0.01);
            let low = open.min(close) * (1.0 - next() * 0.01);
            bars.times
                .push(i64::try_from(day).expect("fixture fits i64") * 86_400);
            bars.open.push(open);
            bars.high.push(high);
            bars.low.push(low);
            bars.close.push(close);
            bars.volume.push(1_000.0 + next() * 4_000.0);
        }
        bars
    }

    /// The library's batch formula for `study` at the table's defaults, written out by hand
    /// so a wrong parameter, default or line index in the table fails.
    fn reference(study: ScanStudy, bars: &ScanBars) -> Vec<Option<f64>> {
        let prior = |values: &[f64], pick: fn(f64, f64) -> f64| {
            (0..values.len())
                .map(|row| {
                    (row >= 20).then(|| values[row - 20..row].iter().copied().reduce(pick))?
                })
                .collect()
        };
        match study {
            ScanStudy::Sma => aeris_charts_indicators::sma(&bars.close, 20),
            ScanStudy::Ema => aeris_charts_indicators::ema(&bars.close, 20),
            ScanStudy::HighestHigh => prior(&bars.high, f64::max),
            ScanStudy::LowestLow => prior(&bars.low, f64::min),
            ScanStudy::RelativeVolume => (0..bars.len())
                .map(|row| {
                    (row >= 20).then(|| {
                        let mean = bars.volume[row - 20..row].iter().sum::<f64>() / 20.0;
                        bars.volume[row] / mean
                    })
                })
                .collect(),
        }
    }

    fn close_to(left: f64, right: f64, relative: f64) -> bool {
        (left - right).abs() <= relative * left.abs().max(right.abs()).max(1.0)
    }

    #[test]
    fn the_table_is_indexed_by_study() {
        let mut identifiers = std::collections::HashSet::new();
        for (index, descriptor) in scan_studies().iter().enumerate() {
            assert_eq!(
                descriptor.study as usize, index,
                "{}",
                descriptor.identifier
            );
            assert_eq!(
                descriptor.study.descriptor().identifier,
                descriptor.identifier
            );
            assert!(identifiers.insert(descriptor.identifier));
            assert_eq!(
                ScanStudy::from_identifier(descriptor.identifier),
                Some(descriptor.study)
            );
            verify_study_operands(descriptor);
        }
        assert_eq!(ScanStudy::from_identifier("rsi"), None);
        for family in ScanStudyFamily::ALL {
            assert!(scan_studies().iter().any(|study| study.family == family));
        }
    }

    fn verify_study_operands(descriptor: &super::ScanStudyDescriptor) {
        assert!(descriptor.parameters.len() <= MAXIMUM_SCAN_STUDY_PARAMETERS);
        assert_ne!(descriptor.outputs.len(), 0);
        for parameter in descriptor.parameters {
            assert!(parameter.admits(parameter.default));
            assert!(parameter.admits(parameter.minimum));
            assert!(parameter.admits(parameter.maximum));
        }
        for output in 0..descriptor.outputs.len() {
            let operand = ScanStudyOperand {
                output,
                ..ScanStudyOperand::new(descriptor.study)
            };
            assert_eq!(operand.validate(), Ok(()), "{}", descriptor.identifier);
        }
    }

    #[test]
    fn every_study_equals_the_library_formula_on_the_same_bars() {
        let bars = fixture(400);
        for descriptor in scan_studies() {
            let operand = ScanStudyOperand::new(descriptor.study);
            let scanned = operand.series(&bars).swap_remove(0);
            let expected = reference(descriptor.study, &bars);
            assert_eq!(scanned.len(), expected.len());
            for (row, (scanned, expected)) in scanned.iter().zip(&expected).enumerate() {
                match (scanned, expected) {
                    (Some(scanned), Some(expected)) => assert!(
                        close_to(*scanned, *expected, 1e-9),
                        "{} row {row}: {scanned} against {expected}",
                        descriptor.identifier
                    ),
                    (None, None) => {}
                    _ => panic!(
                        "{} row {row}: {scanned:?} against {expected:?}",
                        descriptor.identifier
                    ),
                }
            }
        }
    }

    #[test]
    fn the_history_each_study_requests_settles_its_current_value() {
        let long = fixture(3_000);
        for descriptor in scan_studies() {
            let operand = ScanStudyOperand::new(descriptor.study);
            let history = operand.history_bars() + 1;
            let start = long.len() - history;
            let recent = ScanBars {
                times: long.times[start..].to_vec(),
                open: long.open[start..].to_vec(),
                high: long.high[start..].to_vec(),
                low: long.low[start..].to_vec(),
                close: long.close[start..].to_vec(),
                volume: long.volume[start..].to_vec(),
            };
            let full = operand.series(&long)[0].last().copied().flatten();
            let short = operand.series(&recent)[0].last().copied().flatten();
            let (full, short) = (
                full.expect("long history value"),
                short.expect("short value"),
            );
            assert!(
                close_to(full, short, 1e-4),
                "{}: {short} from {history} bars against {full}",
                descriptor.identifier
            );
        }
    }
}
