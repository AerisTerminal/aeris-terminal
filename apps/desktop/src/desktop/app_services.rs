//! The runtime handles the terminal holds beside its lifecycle: the trading view store, the
//! factory that opens market demand for new panes, and the update client with its restart phase
//! (or, for a build the launcher does not update, the download offer).

use gpui::Entity;

use super::download_offer::DownloadOfferClient;
use super::engine_market_worker::WorkspaceMarketFactory;
use super::trading_store::TradingStore;
use super::update::DesktopUpdater;

/// An update restart waits for the workspace and chart preferences to be durable first.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum UpdateRestart {
    Idle,
    AwaitingDurability,
}

pub(super) struct AppServices {
    trading_store: Entity<TradingStore>,
    /// Absent in a window that cannot open market demand for new panes.
    market_factory: Option<WorkspaceMarketFactory>,
    updater: Option<DesktopUpdater>,
    /// Only a session without an update client offers the website download.
    download_offer: Option<DownloadOfferClient>,
    update_restart: UpdateRestart,
}

impl AppServices {
    pub(super) fn new(
        trading_store: Entity<TradingStore>,
        market_factory: Option<WorkspaceMarketFactory>,
        updater: Option<DesktopUpdater>,
        download_offer: Option<DownloadOfferClient>,
    ) -> Self {
        Self {
            trading_store,
            market_factory,
            updater,
            download_offer,
            update_restart: UpdateRestart::Idle,
        }
    }

    pub(super) const fn trading_store(&self) -> &Entity<TradingStore> {
        &self.trading_store
    }

    pub(super) const fn market_factory(&self) -> Option<&WorkspaceMarketFactory> {
        self.market_factory.as_ref()
    }

    pub(super) const fn updater(&self) -> Option<&DesktopUpdater> {
        self.updater.as_ref()
    }

    pub(super) const fn updater_mut(&mut self) -> Option<&mut DesktopUpdater> {
        self.updater.as_mut()
    }

    pub(super) const fn download_offer(&self) -> Option<&DownloadOfferClient> {
        self.download_offer.as_ref()
    }

    pub(super) const fn download_offer_mut(&mut self) -> Option<&mut DownloadOfferClient> {
        self.download_offer.as_mut()
    }

    #[cfg(test)]
    pub(super) fn install_updater_for_test(&mut self, updater: DesktopUpdater) {
        self.updater = Some(updater);
    }

    pub(super) fn update_restart_pending(&self) -> bool {
        self.update_restart == UpdateRestart::AwaitingDurability
    }

    pub(super) fn await_update_restart_durability(&mut self) {
        self.update_restart = UpdateRestart::AwaitingDurability;
    }

    /// The restart committed or was cancelled.
    pub(super) fn end_update_restart(&mut self) {
        self.update_restart = UpdateRestart::Idle;
    }
}
