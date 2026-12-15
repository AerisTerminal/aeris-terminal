//! No-op download-offer surface on browser (`wasm32`) targets.

use web_time::Instant;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum DownloadOfferState {
    Checking,
    Current,
    Available { latest_version: String },
    Unavailable,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) struct DownloadOfferPoll {
    pub changed: bool,
    pub announce: Option<String>,
}

pub(super) struct DownloadOfferClient {
    state: DownloadOfferState,
}

impl DownloadOfferClient {
    pub(super) fn start() -> std::io::Result<Self> {
        Ok(Self {
            state: DownloadOfferState::Current,
        })
    }

    pub(super) const fn state(&self) -> &DownloadOfferState {
        &self.state
    }

    pub(super) fn poll(&mut self, _now: Instant) -> DownloadOfferPoll {
        DownloadOfferPoll::default()
    }
}
