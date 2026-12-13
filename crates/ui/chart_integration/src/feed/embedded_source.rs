//! Deterministic embedded replay source behind the replay port.

use super::errors::ReplayValidationError;
use super::provenance::{
    ProvenancedMarketBar, ReplayProvenance, embedded_event_provenance, try_provenanced_market_bar,
};
use super::replay_snapshot::ReplaySnapshot;
use super::stream::{MAX_STREAM_SNAPSHOT_ITEMS, StreamDelta, StreamProtocolError};
use aeris_instruments::{
    AssetClass, InstrumentId, InstrumentLifecycle, InstrumentPrecision, InstrumentRevision,
};
use aeris_market_data::{BarDefinition, MarketBar};

/// Maximum bars accepted by the embedded replay boundary.
pub const MAX_EMBEDDED_REPLAY_BARS: usize = MAX_STREAM_SNAPSHOT_ITEMS;

const EMBEDDED_REPLAY_START_SECONDS: i64 = 1_735_689_600;
const EMBEDDED_REPLAY_INTERVAL_SECONDS: i64 = 60;

/// Request for a bounded deterministic replay snapshot.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LoadEmbeddedReplay {
    pub bar_count: usize,
}

/// Deterministic demo replay for tests and diagnostics builds.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct EmbeddedReplaySource;

impl EmbeddedReplaySource {
    /// Loads a bounded deterministic snapshot.
    ///
    /// # Errors
    /// Returns an error when the requested size or generated replay is invalid.
    pub fn load_snapshot(
        self,
        request: LoadEmbeddedReplay,
    ) -> Result<ReplaySnapshot, ReplayValidationError> {
        if !(1..=MAX_EMBEDDED_REPLAY_BARS).contains(&request.bar_count) {
            return Err(StreamProtocolError::ItemLimitExceeded {
                requested: request.bar_count,
                maximum: MAX_EMBEDDED_REPLAY_BARS,
            }
            .into());
        }

        ReplaySnapshot::try_new(
            embedded_instrument()?,
            ReplayProvenance::EmbeddedFixture,
            embedded_bar_definition(),
            self.into_iter().take(request.bar_count).collect(),
        )
    }

    /// Loads the next deterministic delta, if one remains.
    ///
    /// # Errors
    /// Returns an error when the sequence overflows or the generated delta is invalid.
    pub fn load_delta(
        self,
        previous_sequence: u64,
    ) -> Result<Option<StreamDelta<ProvenancedMarketBar>>, ReplayValidationError> {
        let sequence = previous_sequence
            .checked_add(1)
            .ok_or(StreamProtocolError::SequenceOverflow)?;
        let bar_count = usize::try_from(sequence)
            .map_err(|_| StreamProtocolError::ItemCountOverflow(usize::MAX))?;
        if bar_count > MAX_EMBEDDED_REPLAY_BARS {
            return Ok(None);
        }
        let Some(bar) = self.into_iter().nth(bar_count - 1) else {
            return Ok(None);
        };
        let item = try_provenanced_market_bar(bar, embedded_event_provenance(&bar))?;
        Ok(Some(StreamDelta::try_new(
            previous_sequence,
            sequence,
            item,
        )?))
    }
}

fn embedded_instrument() -> Result<InstrumentRevision, ReplayValidationError> {
    let instrument = InstrumentRevision {
        instrument_id: InstrumentId::try_new("instrument:fixture:axf:xnas")?,
        revision: 1,
        asset_class: AssetClass::Equity,
        symbol: "AXF".to_string(),
        venue_id: "XNAS".to_string(),
        trading_currency: "USD".to_string(),
        precision: InstrumentPrecision::try_new(2, 0)?,
        price_increment: None,
        lifecycle: InstrumentLifecycle::Active,
        contract: None,
    };
    instrument.validate()?;
    Ok(instrument)
}

fn embedded_bar_definition() -> BarDefinition {
    BarDefinition {
        definition_id: "fixture:one_minute:unadjusted:v1".to_string(),
        version: 1,
        interval_seconds: u32::try_from(EMBEDDED_REPLAY_INTERVAL_SECONDS)
            .expect("embedded interval fits u32"),
        trades_per_bar: None,
        calendar_months: None,
    }
}

/// Bounded deterministic bars shared by snapshot and delta generation.
pub struct EmbeddedBars {
    indices: std::ops::Range<usize>,
    previous_close: i64,
    entropy: u64,
}

impl IntoIterator for EmbeddedReplaySource {
    type Item = MarketBar;
    type IntoIter = EmbeddedBars;

    fn into_iter(self) -> EmbeddedBars {
        EmbeddedBars {
            indices: 0..MAX_EMBEDDED_REPLAY_BARS,
            previous_close: 18_400,
            entropy: 0x6a09_e667_f3bc_c909,
        }
    }
}

impl Iterator for EmbeddedBars {
    type Item = MarketBar;

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.indices.size_hint()
    }

    fn next(&mut self) -> Option<MarketBar> {
        let index = self.indices.next()?;
        let previous_close = self.previous_close;
        self.entropy = self
            .entropy
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        let entropy = self.entropy;
        let movement = i64::try_from((entropy >> 32) % 121).expect("movement is bounded") - 60;
        let upper_wick = 20 + i64::try_from((entropy >> 16) % 45).expect("upper wick is bounded");
        let lower_wick = 20 + i64::try_from(entropy % 45).expect("lower wick is bounded");
        let close = (previous_close + movement).max(100);
        let index_i64 = i64::try_from(index).expect("replay bound fits i64");
        let source_sequence = u64::try_from(index).expect("replay bound fits u64") + 1;
        let volume = 10_000 + i64::try_from((entropy >> 8) % 90_000).expect("volume is bounded");

        self.previous_close = close;
        Some(MarketBar {
            source_sequence,
            exchange_timestamp_seconds: EMBEDDED_REPLAY_START_SECONDS
                + index_i64 * EMBEDDED_REPLAY_INTERVAL_SECONDS,
            exchange_timestamp_unix_nanos: (EMBEDDED_REPLAY_START_SECONDS
                + index_i64 * EMBEDDED_REPLAY_INTERVAL_SECONDS)
                * 1_000_000_000,
            open: previous_close,
            high: previous_close.max(close) + upper_wick,
            low: previous_close.min(close) - lower_wick,
            close,
            volume,
        })
    }
}
