use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

use aeris_market_runtime::{ProviderInstrumentKind, ProviderInstrumentSummary};
use gpui::{App, BorrowAppContext, Global, Task};
use serde::{Deserialize, Serialize};

use super::MAXIMUM_SYMBOL_RESULTS;

const MAX_BYTES: u64 = 512 * 1024;
const MAX_AGE_SECONDS: u64 = 24 * 60 * 60;

fn now_seconds() -> u64 {
    std::time::UNIX_EPOCH
        .elapsed()
        .map_or(0, |elapsed| elapsed.as_secs())
}

fn public_listing(provider: &str) -> bool {
    aeris_market_providers::published_provider_descriptors()
        .iter()
        .any(|descriptor| {
            descriptor.id == provider
                && descriptor.symbol_browser
                && descriptor.connect == aeris_market_runtime::ConnectMethod::Public
        })
}

fn valid_label(label: &str) -> bool {
    !label.is_empty() && label.len() <= 128 && !label.chars().any(char::is_control)
}

#[derive(Clone, Deserialize, Serialize)]
struct Listing {
    observed: u64,
    rows: Vec<String>,
}

impl Listing {
    fn fresh(&self, now: u64) -> bool {
        now.checked_sub(self.observed)
            .is_some_and(|age| age < MAX_AGE_SECONDS)
    }

    fn valid(&self, now: u64) -> bool {
        self.fresh(now)
            && !self.rows.is_empty()
            && self.rows.len() <= MAXIMUM_SYMBOL_RESULTS
            && self.rows.iter().all(|label| valid_label(label))
    }
}

type Snapshot = BTreeMap<String, Listing>;

pub(in crate::desktop) struct BrowseCache {
    path: PathBuf,
    snapshot: Snapshot,
    write: Option<Task<()>>,
}

impl Global for BrowseCache {}

impl BrowseCache {
    pub(in crate::desktop) fn open(root: &Path) -> Self {
        let path = root.join("public-crypto-browse-v1.json");
        let mut snapshot = read_snapshot(&path).unwrap_or_default();
        let now = now_seconds();
        snapshot.retain(|provider, listing| public_listing(provider) && listing.valid(now));
        Self {
            path,
            snapshot,
            write: None,
        }
    }

    pub(super) fn rows(&self, provider: &str) -> &[String] {
        self.snapshot
            .get(provider)
            .filter(|listing| listing.fresh(now_seconds()))
            .map_or(&[], |listing| listing.rows.as_slice())
    }

    pub(in crate::desktop) fn record(
        provider: &str,
        instruments: &[ProviderInstrumentSummary],
        cx: &mut App,
    ) {
        if !cx.has_global::<Self>() {
            return;
        }
        cx.update_global::<Self, _>(|cache, cx| {
            if !cache.remember(provider, instruments) {
                return;
            }
            let snapshot = cache.snapshot.clone();
            let path = cache.path.clone();
            let previous = cache.write.take();
            // Serialize complete snapshots in UI acceptance order; no disk
            // operation or write lock runs on the UI thread.
            cache.write = Some(cx.background_executor().spawn(async move {
                if let Some(previous) = previous {
                    previous.await;
                }
                if let Err(error) = write_snapshot(&path, &snapshot) {
                    aeris_observability::diagnostic!(
                        "Public crypto browse cache write failed: {error}"
                    );
                }
            }));
        });
    }

    fn remember(&mut self, provider: &str, instruments: &[ProviderInstrumentSummary]) -> bool {
        if !public_listing(provider) || instruments.len() > MAXIMUM_SYMBOL_RESULTS {
            return false;
        }
        let rows: Vec<_> = instruments
            .iter()
            .filter(|row| {
                row.kind == ProviderInstrumentKind::Instrument && valid_label(&row.display_symbol)
            })
            .map(|row| row.display_symbol.clone())
            .collect();
        if rows.is_empty() {
            return false;
        }
        self.snapshot.insert(
            provider.to_string(),
            Listing {
                observed: now_seconds(),
                rows,
            },
        );
        true
    }
}

fn read_snapshot(path: &Path) -> Option<Snapshot> {
    let mut bytes = Vec::new();
    File::open(path)
        .ok()?
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()
        .filter(|&size| size as u64 <= MAX_BYTES)?;
    serde_json::from_slice(&bytes).ok()
}

fn write_snapshot(path: &Path, snapshot: &Snapshot) -> io::Result<()> {
    let mut file = aeris_platform_runtime::fs::StagedFile::create(path)?;
    file.write_all(&serde_json::to_vec(snapshot)?)?;
    file.commit()
}

#[cfg(test)]
mod tests {
    use super::*;

    const PUBLIC_CRYPTO: [&str; 6] = [
        "binance",
        "bybit",
        "okx",
        "coinbase",
        "hyperliquid",
        "crypto_agg",
    ];

    #[test]
    fn saved_public_browse_reopens_without_authorizing_a_stale_selection() {
        use std::fs;

        use super::super::{
            InstrumentMenuAction, InstrumentMenuSelection, ProviderId, SymbolBrowser,
        };
        use aeris_desktop::chart_chrome::SymbolSearchScope;

        let nonce = getrandom::u64().expect("test nonce");
        let root = std::env::temp_dir().join(format!("aeris-public-browse-test-{nonce}"));
        fs::create_dir(&root).expect("test profile");
        let instrument = |label: &str| ProviderInstrumentSummary {
            display_symbol: label.to_string(),
            symbol: label.to_string(),
            ..ProviderInstrumentSummary::default()
        };
        let mut cache = BrowseCache::open(&root);
        for provider in PUBLIC_CRYPTO {
            assert!(cache.remember(provider, &[instrument("BTC"), instrument("DELISTED")]));
        }
        assert!(!cache.remember("rithmic", &[instrument("MUST-NOT-PERSIST")]));
        write_snapshot(&cache.path, &cache.snapshot).expect("save listing");
        drop(cache);

        let mut cache = BrowseCache::open(&root);
        let mut browser = SymbolBrowser::new(SymbolSearchScope::All);
        let requests = browser.begin_search("").expect("browse query");
        let rows = browser.menu_entries(Some(&cache));
        assert_eq!(rows.len(), 12, "no provider has replied yet");
        assert!(
            rows.iter()
                .all(|row| row.action == InstrumentMenuAction::Inert)
        );
        let provider = ProviderId("crypto_agg");
        let select = InstrumentMenuSelection::SearchResult { provider, index: 0 };
        assert_eq!(browser.select(select), None);
        let request = requests
            .iter()
            .find(|request| request.provider == provider)
            .expect("aggregate browse request");
        assert!(browser.apply_results(provider, request.request_id, vec![instrument("BTC")]));
        let selected = browser.select(select).expect("live selection");
        assert_eq!(selected.instrument.symbol, "BTC");
        assert!(
            !browser
                .menu_entries(Some(&cache))
                .iter()
                .any(|row| row.provider == provider && row.label == "DELISTED")
        );
        browser.begin_search("DELISTED").expect("exact query");
        assert_eq!(browser.menu_entries(Some(&cache)), Vec::new());
        cache
            .snapshot
            .values_mut()
            .for_each(|listing| listing.observed = 0);
        write_snapshot(&cache.path, &cache.snapshot).expect("save listing");
        let reopen_count = || BrowseCache::open(&root).rows(provider.id()).len();
        assert_eq!(reopen_count(), 0);
        fs::write(&cache.path, b"invalid-json").expect("invalid fixture");
        assert_eq!(reopen_count(), 0);
        fs::remove_dir_all(root).expect("remove test profile");
    }
}
