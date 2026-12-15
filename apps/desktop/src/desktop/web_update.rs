//! No-op release update surface on browser (`wasm32`) targets.

use std::time::Duration;

pub(super) const MAINTENANCE_INTERVAL: Duration = Duration::from_millis(500);

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum UpdateState {
    Idle,
    Checking,
    Current,
    Downloading { latest_version: String },
    ReadyToRestart { latest_version: String },
    Error(String),
    PreparingRestart,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UpdatePresentation {
    pub system_version: String,
    pub state: UpdateState,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UpdatePoll {
    Unchanged,
    Changed,
    AnnounceReady,
    RestartPrepared,
}

pub(super) struct PreparedRestart;

pub struct DesktopUpdater {
    presentation: UpdatePresentation,
}

use super::DesktopOpResult;

impl DesktopUpdater {
    pub fn new() -> DesktopOpResult<Self> {
        Err("browser builds update automatically on reload".to_string())
    }

    #[must_use]
    pub fn presentation(&self) -> &UpdatePresentation {
        &self.presentation
    }

    pub fn request_check(&mut self) -> DesktopOpResult {
        Ok(())
    }

    pub fn request_restart(&mut self) -> DesktopOpResult {
        Ok(())
    }

    pub fn poll(&mut self) -> UpdatePoll {
        UpdatePoll::Unchanged
    }

    pub fn commit_restart(&mut self) -> DesktopOpResult {
        Ok(())
    }

    pub(super) fn cancel_prepared_restart(&mut self, _error: String) -> Option<PreparedRestart> {
        None
    }
}

pub(super) fn record_startup_complete(_cx: &gpui::App) {}
