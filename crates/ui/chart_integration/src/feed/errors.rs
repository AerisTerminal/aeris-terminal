//! Validation failures at the replay application boundary.

use super::stream::StreamProtocolError;
use aeris_instruments::InstrumentValidationError;
use aeris_market_data::MarketDataValidationError;
use core::fmt;
use std::error::Error;

/// Validation failures at the replay application boundary.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ReplayValidationError {
    Instrument(InstrumentValidationError),
    MarketData(MarketDataValidationError),
    Stream(StreamProtocolError),
    NonIncreasingTimestamp {
        source_sequence: u64,
    },
    TailTimestampChanged {
        source_sequence: u64,
    },
    TailOperationMismatch {
        source_sequence: u64,
    },
    ProvenanceSequenceMismatch {
        bar: u64,
        provenance: u64,
    },
    ExchangeTimestampOverflow {
        source_sequence: u64,
    },
    ProvenanceExchangeTimestampMismatch {
        source_sequence: u64,
        bar_seconds: i64,
        provenance_nanos: i64,
    },
    MissingProvenance(&'static str),
    InvalidProvenanceRevision,
    InvalidSnapshotEvidence(&'static str),
    SnapshotEvidenceMismatch(&'static str),
    SnapshotChecksumMismatch,
    SnapshotSessionGenerationRegression {
        current_generation: u64,
        actual_generation: u64,
    },
    StaleSnapshot {
        current_generation: u64,
        current_last_sequence: u64,
        actual_generation: u64,
        actual_last_sequence: u64,
    },
    UncorrelatedRecoverySnapshot {
        request_id: u64,
    },
}

impl From<InstrumentValidationError> for ReplayValidationError {
    fn from(error: InstrumentValidationError) -> Self {
        Self::Instrument(error)
    }
}

impl From<MarketDataValidationError> for ReplayValidationError {
    fn from(error: MarketDataValidationError) -> Self {
        Self::MarketData(error)
    }
}

impl From<StreamProtocolError> for ReplayValidationError {
    fn from(error: StreamProtocolError) -> Self {
        Self::Stream(error)
    }
}

const INVALID_PROVENANCE_REVISION: &str =
    "market provenance session generation and schema version must be non-zero";
const SNAPSHOT_CHECKSUM_MISMATCH: &str =
    "snapshot checksum does not match its canonical market values";

impl fmt::Display for ReplayValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut sequence =
            |message: &str, number: &u64| write!(f, "{message} source sequence {number}");
        match self {
            Self::Instrument(error) => write!(f, "invalid replay instrument: {error}"),
            Self::MarketData(error) => write!(f, "invalid replay market data: {error}"),
            Self::Stream(error) => write!(f, "invalid replay stream: {error}"),
            Self::NonIncreasingTimestamp { source_sequence } => {
                sequence("replay timestamp did not increase at", source_sequence)
            }
            Self::TailTimestampChanged { source_sequence } => {
                sequence("forming replay timestamp changed at", source_sequence)
            }
            Self::TailOperationMismatch { source_sequence } => {
                sequence("engine tail operation does not match", source_sequence)
            }
            Self::ProvenanceSequenceMismatch { bar, provenance } => write!(
                f,
                "bar sequence {bar} does not match provenance sequence {provenance}"
            ),
            Self::ExchangeTimestampOverflow { source_sequence } => sequence(
                "bar exchange timestamp overflows nanoseconds at",
                source_sequence,
            ),
            Self::ProvenanceExchangeTimestampMismatch {
                source_sequence,
                bar_seconds,
                provenance_nanos,
            } => write!(
                f,
                "bar exchange timestamp {bar_seconds}s does not match provenance timestamp {provenance_nanos}ns at source sequence {source_sequence}"
            ),
            Self::MissingProvenance(field) => {
                write!(f, "market provenance field {field} must not be empty")
            }
            Self::InvalidProvenanceRevision => f.write_str(INVALID_PROVENANCE_REVISION),
            Self::InvalidSnapshotEvidence(field) => {
                write!(f, "snapshot evidence field {field} must be non-zero")
            }
            Self::SnapshotEvidenceMismatch(field) => write!(
                f,
                "snapshot evidence field {field} does not match its market values"
            ),
            Self::SnapshotChecksumMismatch => f.write_str(SNAPSHOT_CHECKSUM_MISMATCH),
            Self::SnapshotSessionGenerationRegression {
                current_generation,
                actual_generation,
            } => write!(
                f,
                "snapshot session generation {actual_generation} regresses current generation {current_generation}"
            ),
            Self::StaleSnapshot {
                current_generation,
                current_last_sequence,
                actual_generation,
                actual_last_sequence,
            } => write!(
                f,
                "snapshot generation {actual_generation} sequence {actual_last_sequence} does not advance current generation {current_generation} sequence {current_last_sequence}"
            ),
            Self::UncorrelatedRecoverySnapshot { request_id } => write!(
                f,
                "snapshot cannot bypass active recovery request {request_id}"
            ),
        }
    }
}

impl Error for ReplayValidationError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Instrument(error) => Some(error),
            Self::MarketData(error) => Some(error),
            Self::Stream(error) => Some(error),
            Self::NonIncreasingTimestamp { .. }
            | Self::TailTimestampChanged { .. }
            | Self::TailOperationMismatch { .. }
            | Self::ProvenanceSequenceMismatch { .. }
            | Self::ExchangeTimestampOverflow { .. }
            | Self::ProvenanceExchangeTimestampMismatch { .. }
            | Self::MissingProvenance(_)
            | Self::InvalidProvenanceRevision
            | Self::InvalidSnapshotEvidence(_)
            | Self::SnapshotEvidenceMismatch(_)
            | Self::SnapshotChecksumMismatch
            | Self::SnapshotSessionGenerationRegression { .. }
            | Self::StaleSnapshot { .. }
            | Self::UncorrelatedRecoverySnapshot { .. } => None,
        }
    }
}
