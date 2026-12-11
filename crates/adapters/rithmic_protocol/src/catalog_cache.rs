//! Bounded persistent disk cache for Rithmic product listings, symbol search
//! results, and resolved instrument reference metadata.
//!
//! Rithmic's `RequestProductCodes` listing takes ~5 seconds per session and
//! `RequestSearchSymbols` + `RequestReferenceData` stalls startup chart restore
//! behind `TICKER_PLANT` login. Caching these metadata records on disk with
//! strict size bounds and TTLs makes opening the symbol menu and restoring saved
//! Rithmic charts effectively instantaneous while refreshing stale data in the
//! background.

use aeris_observability::diagnostic;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

const CACHE_VERSION: u32 = 1;
const MAXIMUM_CACHED_PRODUCTS: usize = 512;
const MAXIMUM_CACHED_SEARCHES: usize = 128;
const MAXIMUM_CACHED_INSTRUMENTS: usize = 128;
/// Product listing stays immediately servable for 24 hours.
pub const LISTING_MAX_AGE_SECS: u64 = 24 * 60 * 60;
/// Background listing refresh runs once the cached listing is older than 6 hours.
pub const LISTING_REFRESH_AGE_SECS: u64 = 6 * 60 * 60;
/// Search results stay immediately servable for 12 hours when their selectable
/// contracts also have cached reference metadata.
pub const SEARCH_MAX_AGE_SECS: u64 = 12 * 60 * 60;
/// Resolved instrument reference metadata stays valid for 24 hours.
pub const INSTRUMENT_MAX_AGE_SECS: u64 = 24 * 60 * 60;

/// One cached Rithmic product code row from `RequestProductCodes`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct CachedProduct {
    pub product_code: String,
    pub exchange: String,
    pub name: Option<String>,
}

/// One cached Rithmic symbol row from `RequestSearchSymbols`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct CachedSymbol {
    pub is_front_month_alias: bool,
    pub symbol: String,
    pub exchange: String,
    pub name: Option<String>,
    pub product_code: Option<String>,
    pub instrument_type: Option<String>,
    pub expiration_date: Option<String>,
}

/// One cached symbol-search answer keyed by `(query_upper, exchange)`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct CachedSearchEntry {
    pub cached_at_unix_secs: u64,
    pub items: Vec<CachedSymbol>,
}

/// Cached reference metadata returned by `RequestReferenceData` for one
/// `(exchange, symbol)` contract.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct CachedResolvedInstrument {
    pub cached_at_unix_secs: u64,
    pub instrument_id: String,
    pub provider_symbol: String,
    pub display_symbol: String,
    pub venue_id: String,
    pub price_scale: u32,
    pub quantity_scale: u32,
    pub entitlement_id: String,
    pub price_increment: Option<i64>,
    pub point_value: Option<(i64, u32)>,
    pub currency: Option<String>,
    pub contract_expiry: Option<String>,
    pub first_notice_date: Option<String>,
    pub last_trade_date: Option<String>,
    pub instrument_class: Option<i32>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct CatalogCacheDocument {
    version: u32,
    listing_updated_at_unix_secs: u64,
    products: Vec<CachedProduct>,
    searches: BTreeMap<String, CachedSearchEntry>,
    instruments: BTreeMap<String, CachedResolvedInstrument>,
}

/// Bounded persistent Rithmic catalog cache owned by the Rithmic provider worker.
#[derive(Debug)]
pub struct RithmicCatalogCache {
    path: Option<PathBuf>,
    document: CatalogCacheDocument,
}

impl RithmicCatalogCache {
    /// Loads the disk-backed catalog cache from the local Aeris cache directory,
    /// starting empty if absent or unreadable.
    #[must_use]
    pub fn default_disk_backed() -> Self {
        Self::with_path(default_catalog_cache_path())
    }

    #[must_use]
    pub fn with_path(path: Option<PathBuf>) -> Self {
        let document =
            path.as_deref()
                .and_then(load_document)
                .unwrap_or_else(|| CatalogCacheDocument {
                    version: CACHE_VERSION,
                    ..CatalogCacheDocument::default()
                });
        Self { path, document }
    }

    /// Returns the cached product listing when present and within [`LISTING_MAX_AGE_SECS`].
    #[must_use]
    pub fn fresh_products(&self, now_unix_secs: u64) -> Option<&[CachedProduct]> {
        if self.document.products.is_empty()
            || now_unix_secs.saturating_sub(self.document.listing_updated_at_unix_secs)
                > LISTING_MAX_AGE_SECS
        {
            return None;
        }
        Some(&self.document.products)
    }

    /// Returns the fresh disk product listing if available, or the built-in
    /// core CME/CBOT/NYMEX/COMEX futures seed so even a brand-new cold install
    /// populates the symbol menu in `< 1 ms` while `RequestProductCodes` warms
    /// the full catalog in the background.
    #[must_use]
    pub fn products_or_core_seed(&self, now_unix_secs: u64) -> Vec<CachedProduct> {
        if let Some(products) = self.fresh_products(now_unix_secs) {
            return products.to_vec();
        }
        core_futures_products()
    }

    /// Instant (`< 1 ms`) local product-name / description search (e.g. `"Gold"`,
    /// `"Nasdaq"`, `"Crude"`). Returns ranked products when the query matches
    /// human-readable product descriptions rather than an exact futures contract
    /// symbol so natural-language searches never return 0 matches from Rithmic's
    /// exact-symbol wire search.
    #[must_use]
    pub fn search_products_by_description(
        &self,
        query: &str,
        exchange: Option<&str>,
        maximum_results: usize,
        now_unix_secs: u64,
    ) -> Vec<CachedProduct> {
        let needle = query.trim().to_ascii_uppercase();
        if needle.len() < 3 || maximum_results == 0 {
            return Vec::new();
        }
        let products = self.products_or_core_seed(now_unix_secs);
        // Never intercept an exact product code (e.g. "MNQ", "RTY", "MGC") —
        // those should resolve their live contracts via `fresh_selectable_search`
        // or `RequestSearchSymbols`.
        if products
            .iter()
            .any(|product| product.product_code.eq_ignore_ascii_case(&needle))
        {
            return Vec::new();
        }
        let mut ranked: Vec<(u8, usize, CachedProduct)> = Vec::new();
        for (index, product) in products.into_iter().enumerate() {
            if let Some(ex) = exchange
                && !product.exchange.eq_ignore_ascii_case(ex)
            {
                continue;
            }
            let Some(name_upper) = product.name.as_deref().map(str::to_ascii_uppercase) else {
                continue;
            };
            let tier = if name_upper.starts_with(&needle) {
                0
            } else if name_upper.contains(&needle) {
                1
            } else {
                continue;
            };
            ranked.push((tier, index, product));
        }
        ranked.sort_by_key(|(tier, index, _)| (*tier, *index));
        ranked
            .into_iter()
            .take(maximum_results)
            .map(|(_, _, product)| product)
            .collect()
    }

    /// True when the product listing is missing or older than [`LISTING_REFRESH_AGE_SECS`].
    #[must_use]
    pub fn needs_listing_refresh(&self, now_unix_secs: u64) -> bool {
        self.document.products.is_empty()
            || now_unix_secs.saturating_sub(self.document.listing_updated_at_unix_secs)
                >= LISTING_REFRESH_AGE_SECS
    }

    /// Stores the unfiltered product listing and persists atomically.
    pub fn store_products(&mut self, mut products: Vec<CachedProduct>, now_unix_secs: u64) {
        if products.is_empty() {
            return;
        }
        products.truncate(MAXIMUM_CACHED_PRODUCTS);
        self.document.version = CACHE_VERSION;
        self.document.listing_updated_at_unix_secs = now_unix_secs;
        self.document.products = products;
        self.persist();
    }

    /// Returns cached symbol-search results when fresh AND every selectable
    /// contract in the answer also has fresh cached reference metadata (so a
    /// subsequent selection resolves immediately without hitting `UnretainedSearch`).
    #[must_use]
    pub fn fresh_selectable_search(
        &self,
        query: &str,
        exchange: Option<&str>,
        now_unix_secs: u64,
    ) -> Option<&[CachedSymbol]> {
        let key = search_key(query, exchange);
        let entry = self.document.searches.get(&key)?;
        if entry.items.is_empty()
            || now_unix_secs.saturating_sub(entry.cached_at_unix_secs) > SEARCH_MAX_AGE_SECS
        {
            return None;
        }
        let all_selectable_cached = entry
            .items
            .iter()
            .filter(|item| !item.is_front_month_alias)
            .all(|item| {
                self.fresh_instrument(&item.exchange, &item.symbol, now_unix_secs)
                    .is_some()
            });
        all_selectable_cached.then_some(entry.items.as_slice())
    }

    /// Returns a single-item search result directly from fresh cached reference
    /// metadata when `query` matches an exact cached contract symbol (e.g.
    /// `NQZ6`, `ESZ6`) so cold-start workspace restores bypass `TICKER_PLANT`.
    #[must_use]
    pub fn fresh_exact_instrument_search(
        &self,
        query: &str,
        exchange: Option<&str>,
        now_unix_secs: u64,
    ) -> Option<CachedSymbol> {
        let normalized = query.trim().strip_prefix('/').unwrap_or(query.trim());
        if normalized.is_empty() {
            return None;
        }
        let exchange_filter = exchange.map(str::trim).filter(|value| !value.is_empty());
        let matched = self.document.instruments.values().find(|entry| {
            now_unix_secs.saturating_sub(entry.cached_at_unix_secs) <= INSTRUMENT_MAX_AGE_SECS
                && exchange_filter.is_none_or(|ex| entry.venue_id.eq_ignore_ascii_case(ex))
                && (entry.provider_symbol.eq_ignore_ascii_case(normalized)
                    || entry.display_symbol.eq_ignore_ascii_case(normalized))
        })?;
        Some(CachedSymbol {
            is_front_month_alias: false,
            symbol: matched.provider_symbol.clone(),
            exchange: matched.venue_id.clone(),
            name: None,
            product_code: None,
            instrument_type: None,
            expiration_date: matched.contract_expiry.clone(),
        })
    }

    /// Records a symbol search answer for future fast lookup and persists.
    pub fn store_search(
        &mut self,
        query: &str,
        exchange: Option<&str>,
        items: Vec<CachedSymbol>,
        now_unix_secs: u64,
    ) {
        if query.trim().is_empty() || items.is_empty() {
            return;
        }
        let key = search_key(query, exchange);
        self.document.version = CACHE_VERSION;
        self.document.searches.insert(
            key,
            CachedSearchEntry {
                cached_at_unix_secs: now_unix_secs,
                items,
            },
        );
        prune_oldest_map(
            &mut self.document.searches,
            MAXIMUM_CACHED_SEARCHES,
            |entry| entry.cached_at_unix_secs,
        );
        self.persist();
    }

    /// Returns cached reference metadata for `(exchange, symbol)` when fresh.
    #[must_use]
    pub fn fresh_instrument(
        &self,
        exchange: &str,
        symbol: &str,
        now_unix_secs: u64,
    ) -> Option<&CachedResolvedInstrument> {
        let key = instrument_key(exchange, symbol);
        let entry = self.document.instruments.get(&key)?;
        if now_unix_secs.saturating_sub(entry.cached_at_unix_secs) > INSTRUMENT_MAX_AGE_SECS {
            return None;
        }
        Some(entry)
    }

    /// Records resolved reference metadata for `(exchange, symbol)` and persists.
    pub fn store_instrument(&mut self, instrument: CachedResolvedInstrument) {
        let key = instrument_key(&instrument.venue_id, &instrument.provider_symbol);
        self.document.version = CACHE_VERSION;
        self.document.instruments.insert(key, instrument);
        prune_oldest_map(
            &mut self.document.instruments,
            MAXIMUM_CACHED_INSTRUMENTS,
            |entry| entry.cached_at_unix_secs,
        );
        self.persist();
    }

    fn persist(&self) {
        let Some(path) = self.path.as_deref() else {
            return;
        };
        write_document(path, &self.document);
    }
}

/// Built-in core CME Group futures roots (CME, CBOT, NYMEX, COMEX) used as an
/// instant `< 1 ms` cold-start seed before `RequestProductCodes` completes.
#[must_use]
pub fn core_futures_products() -> Vec<CachedProduct> {
    const CORE: &[(&str, &str, &str)] = &[
        ("NQ", "CME", "E-Mini Nasdaq-100 Futures"),
        ("MNQ", "CME", "Micro E-Mini Nasdaq-100 Futures"),
        ("ES", "CME", "E-Mini S&P 500 Futures"),
        ("MES", "CME", "Micro E-Mini S&P 500 Futures"),
        ("YM", "CBOT", "Mini-Sized Dow Futures"),
        ("MYM", "CBOT", "Micro E-Mini Dow Futures"),
        ("RTY", "CME", "E-Mini Russell 2000 Futures"),
        ("M2K", "CME", "Micro E-Mini Russell 2000 Futures"),
        ("GC", "COMEX", "Gold Futures"),
        ("MGC", "COMEX", "Micro Gold Futures"),
        ("SI", "COMEX", "Silver Futures"),
        ("SIL", "COMEX", "Micro Silver Futures"),
        ("HG", "COMEX", "Copper Futures"),
        ("CL", "NYMEX", "Crude Oil Futures"),
        ("MCL", "NYMEX", "Micro WTI Crude Oil Futures"),
        ("NG", "NYMEX", "Natural Gas Futures"),
        ("ZB", "CBOT", "30-Year U.S. Treasury Bond Futures"),
        ("ZN", "CBOT", "10-Year U.S. Treasury Note Futures"),
        ("ZF", "CBOT", "5-Year U.S. Treasury Note Futures"),
        ("ZT", "CBOT", "2-Year U.S. Treasury Note Futures"),
        ("6E", "CME", "Euro FX Futures"),
        ("6J", "CME", "Japanese Yen Futures"),
        ("6B", "CME", "British Pound Futures"),
        ("6A", "CME", "Australian Dollar Futures"),
        ("6C", "CME", "Canadian Dollar Futures"),
        ("ZC", "CBOT", "Corn Futures"),
        ("ZS", "CBOT", "Soybean Futures"),
        ("ZW", "CBOT", "Chicago SRW Wheat Futures"),
        ("LE", "CME", "Live Cattle Futures"),
        ("HE", "CME", "Lean Hog Futures"),
    ];
    CORE.iter()
        .map(|(code, exchange, name)| CachedProduct {
            product_code: (*code).to_string(),
            exchange: (*exchange).to_string(),
            name: Some((*name).to_string()),
        })
        .collect()
}

#[must_use]
pub fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs())
}

fn search_key(query: &str, exchange: Option<&str>) -> String {
    let q = query.trim().to_ascii_uppercase();
    let ex = exchange.unwrap_or("").trim().to_ascii_uppercase();
    format!("{q}|{ex}")
}

fn instrument_key(exchange: &str, symbol: &str) -> String {
    format!(
        "{}:{}",
        exchange.trim().to_ascii_uppercase(),
        symbol.trim().to_ascii_uppercase()
    )
}

fn prune_oldest_map<V>(map: &mut BTreeMap<String, V>, limit: usize, timestamp: impl Fn(&V) -> u64) {
    while map.len() > limit {
        let oldest = map
            .iter()
            .min_by_key(|(_, value)| timestamp(value))
            .map(|(key, _)| key.clone());
        let Some(key) = oldest else {
            break;
        };
        map.remove(&key);
    }
}

fn default_catalog_cache_path() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("USERPROFILE").map(|home| PathBuf::from(home).join(".aeris")));
    #[cfg(target_os = "macos")]
    let base = std::env::var_os("HOME").map(|home| PathBuf::from(home).join("Library/Caches"));
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache")));
    base.map(|root| {
        root.join("Aeris")
            .join("cache")
            .join("rithmic_catalog")
            .join("catalog_v1.json")
    })
}

fn load_document(path: &Path) -> Option<CatalogCacheDocument> {
    let bytes = fs::read(path).ok()?;
    let document: CatalogCacheDocument = serde_json::from_slice(&bytes).ok()?;
    if document.version != CACHE_VERSION {
        return None;
    }
    Some(document)
}

fn write_document(path: &Path, document: &CatalogCacheDocument) {
    let Some(parent) = path.parent() else {
        return;
    };
    if let Err(error) = fs::create_dir_all(parent) {
        diagnostic!("Aeris Rithmic catalog cache mkdir failed: {error}");
        return;
    }
    let Ok(bytes) = serde_json::to_vec(document) else {
        return;
    };
    let temp = path.with_extension("json.tmp");
    let write_result = fs::File::create(&temp).and_then(|mut file| file.write_all(&bytes));
    if let Err(error) = write_result {
        diagnostic!("Aeris Rithmic catalog cache write failed: {error}");
        if fs::remove_file(&temp).is_err() {
            // Best-effort cleanup of temporary file.
        }
        return;
    }
    if let Err(error) = aeris_platform_runtime::replace_file_atomically(&temp, path) {
        diagnostic!("Aeris Rithmic catalog cache commit failed: {error}");
        if fs::remove_file(&temp).is_err() {
            // Best-effort cleanup of temporary file.
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_instrument(now: u64) -> CachedResolvedInstrument {
        CachedResolvedInstrument {
            cached_at_unix_secs: now,
            instrument_id: "instrument:rithmic:CME:NQZ6".to_string(),
            provider_symbol: "NQZ6".to_string(),
            display_symbol: "NQZ6".to_string(),
            venue_id: "CME".to_string(),
            price_scale: 2,
            quantity_scale: 0,
            entitlement_id: "rithmic_test_market_data".to_string(),
            price_increment: Some(25),
            point_value: Some((20, 0)),
            currency: Some("USD".to_string()),
            contract_expiry: Some("20261218".to_string()),
            first_notice_date: None,
            last_trade_date: Some("20261218".to_string()),
            instrument_class: None,
        }
    }

    #[test]
    fn catalog_cache_roundtrips_products_searches_and_instruments_with_ttl() {
        let dir = std::env::temp_dir().join(format!(
            "aeris-rithmic-catalog-cache-test-{}",
            std::process::id()
        ));
        let path = dir.join("catalog_v1.json");
        if fs::remove_dir_all(&dir).is_err() {
            // Directory may not exist yet.
        }
        let now = 1_800_000_000;
        let mut cache = RithmicCatalogCache::with_path(Some(path.clone()));
        assert!(cache.needs_listing_refresh(now));

        cache.store_products(
            vec![CachedProduct {
                product_code: "NQ".to_string(),
                exchange: "CME".to_string(),
                name: Some("E-mini NASDAQ-100".to_string()),
            }],
            now,
        );
        cache.store_search(
            "nqz6",
            None,
            vec![
                CachedSymbol {
                    is_front_month_alias: true,
                    symbol: "NQ".to_string(),
                    exchange: "CME".to_string(),
                    name: Some("Front Month".to_string()),
                    product_code: Some("NQ".to_string()),
                    instrument_type: Some("Future".to_string()),
                    expiration_date: None,
                },
                CachedSymbol {
                    is_front_month_alias: false,
                    symbol: "NQZ6".to_string(),
                    exchange: "CME".to_string(),
                    name: Some("E-mini NASDAQ-100 Dec 2026".to_string()),
                    product_code: Some("NQ".to_string()),
                    instrument_type: Some("Future".to_string()),
                    expiration_date: Some("20261218".to_string()),
                },
            ],
            now,
        );
        // Before resolved metadata is stored, search is NOT served as selectable.
        assert!(cache.fresh_selectable_search("NQZ6", None, now).is_none());

        cache.store_instrument(sample_instrument(now));

        let reloaded = RithmicCatalogCache::with_path(Some(path));
        assert_eq!(reloaded.fresh_products(now).map(<[_]>::len), Some(1));
        assert!(!reloaded.needs_listing_refresh(now + 60));
        assert!(reloaded.needs_listing_refresh(now + LISTING_REFRESH_AGE_SECS));
        assert!(
            reloaded
                .fresh_products(now + LISTING_MAX_AGE_SECS + 1)
                .is_none()
        );
        assert_eq!(
            reloaded
                .fresh_selectable_search("NQZ6", None, now + 60)
                .map(<[_]>::len),
            Some(2)
        );
        assert!(reloaded.fresh_instrument("CME", "NQZ6", now + 60).is_some());
        assert!(
            reloaded
                .fresh_instrument("CME", "NQZ6", now + INSTRUMENT_MAX_AGE_SECS + 1)
                .is_none()
        );

        if fs::remove_dir_all(&dir).is_err() {
            // Best-effort cleanup.
        }
    }

    #[test]
    fn core_seed_and_description_search_rank_gold_and_never_intercept_exact_codes() {
        let cache = RithmicCatalogCache::with_path(None);
        let now = 1_796_600_000;
        let seeded = cache.products_or_core_seed(now);
        assert!(
            seeded
                .iter()
                .any(|p| p.product_code == "NQ" && p.exchange == "CME")
        );
        assert!(
            seeded
                .iter()
                .any(|p| p.product_code == "GC" && p.exchange == "COMEX")
        );

        let gold = cache.search_products_by_description("Gold", None, 10, now);
        assert!(gold.len() >= 2);
        assert_eq!(gold[0].product_code, "GC");
        assert_eq!(gold[1].product_code, "MGC");

        // Exact product codes must not be intercepted by description search.
        assert!(
            cache
                .search_products_by_description("MNQ", None, 10, now)
                .is_empty()
        );
        assert!(
            cache
                .search_products_by_description("MGC", None, 10, now)
                .is_empty()
        );
    }

    #[test]
    fn exact_instrument_search_resolves_cached_contract_without_search_entry() {
        let mut cache = RithmicCatalogCache::with_path(None);
        let now = 1_796_600_000;
        cache.store_instrument(sample_instrument(now));

        let hit = cache
            .fresh_exact_instrument_search("NQZ6", None, now + 60)
            .expect("exact cached contract resolves without search entry");
        assert_eq!(hit.symbol, "NQZ6");
        assert_eq!(hit.exchange, "CME");
        assert!(!hit.is_front_month_alias);

        let slash_hit = cache
            .fresh_exact_instrument_search("/nqz6", Some("CME"), now + 60)
            .expect("case-insensitive slash-prefixed query resolves");
        assert_eq!(slash_hit.symbol, "NQZ6");

        assert!(
            cache
                .fresh_exact_instrument_search("NQZ6", Some("COMEX"), now + 60)
                .is_none()
        );
        assert!(
            cache
                .fresh_exact_instrument_search("NQZ6", None, now + INSTRUMENT_MAX_AGE_SECS + 1)
                .is_none()
        );
    }
}
