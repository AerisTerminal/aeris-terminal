//! Bounded in-memory and on-disk cache for completed Rithmic historical OHLCV bars.
//!
//! Completed candles strictly before the current forming boundary are immutable.
//! Caching them per `(exchange, symbol, interval_seconds)` lets restarts,
//! timeframe switches, and symbol switches fetch only the tiny uncovered tail
//! from `HISTORY_PLANT` instead of re-downloading thousands of bars every time.

use aeris_market_data::MarketBar;
use aeris_observability::diagnostic;
use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
};

const CACHE_MAGIC: &[u8; 8] = b"AXRBR001";
const HEADER_BYTES: usize = 8 + 4 + 1 + 1 + 2 + 8 + 8 + 4;
const RECORD_BYTES: usize = 8 * 7;
/// Maximum closed bars retained per `(exchange, symbol, interval)` series.
pub const MAXIMUM_CACHED_BARS_PER_SERIES: usize = 2_000;
/// Maximum series held in memory on the history worker.
const MAXIMUM_MEMORY_SERIES: usize = 32;
/// Maximum cache files retained on disk.
const MAXIMUM_DISK_FILES: usize = 64;

/// Cached completed bars for one `(exchange, symbol, interval_seconds)` series.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SeriesBarCache {
    pub interval_seconds: u32,
    pub price_scale: u8,
    pub quantity_scale: u8,
    /// Earliest and latest closed bar timestamps (Unix seconds) covered.
    pub covered_start_seconds: i64,
    pub covered_end_seconds: i64,
    pub bars: Vec<MarketBar>,
}

impl SeriesBarCache {
    /// Returns true when this cache has matching scale/interval metadata and at
    /// least one bar.
    #[must_use]
    pub fn matches_scales(
        &self,
        interval_seconds: u32,
        price_scale: u8,
        quantity_scale: u8,
    ) -> bool {
        self.interval_seconds == interval_seconds
            && self.price_scale == price_scale
            && self.quantity_scale == quantity_scale
            && !self.bars.is_empty()
            && self.covered_start_seconds > 0
            && self.covered_end_seconds >= self.covered_start_seconds
    }

    /// Merges newly fetched closed bars, deduplicating by exchange timestamp
    /// (keeping the incoming bar on collisions) and capping to the newest
    /// [`MAXIMUM_CACHED_BARS_PER_SERIES`] bars.
    pub fn merge(&mut self, incoming: &[MarketBar]) {
        let mut by_timestamp = BTreeMap::<i64, MarketBar>::new();
        for bar in &self.bars {
            by_timestamp.insert(bar.exchange_timestamp_unix_nanos, *bar);
        }
        for bar in incoming {
            by_timestamp.insert(bar.exchange_timestamp_unix_nanos, *bar);
        }
        let mut merged: Vec<MarketBar> = by_timestamp.into_values().collect();
        if merged.len() > MAXIMUM_CACHED_BARS_PER_SERIES {
            let excess = merged.len() - MAXIMUM_CACHED_BARS_PER_SERIES;
            merged.drain(..excess);
        }
        if let (Some(first), Some(last)) = (merged.first(), merged.last()) {
            self.covered_start_seconds = first.exchange_timestamp_seconds;
            self.covered_end_seconds = last.exchange_timestamp_seconds;
        }
        self.bars = merged;
    }

    fn encode(&self) -> Vec<u8> {
        let count = u32::try_from(self.bars.len()).unwrap_or(u32::MAX);
        let mut out =
            Vec::with_capacity(HEADER_BYTES + (count as usize).saturating_mul(RECORD_BYTES));
        out.extend_from_slice(CACHE_MAGIC);
        out.extend_from_slice(&self.interval_seconds.to_le_bytes());
        out.push(self.price_scale);
        out.push(self.quantity_scale);
        out.extend_from_slice(&[0_u8; 2]);
        out.extend_from_slice(&self.covered_start_seconds.to_le_bytes());
        out.extend_from_slice(&self.covered_end_seconds.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        for bar in self.bars.iter().take(count as usize) {
            out.extend_from_slice(&bar.exchange_timestamp_seconds.to_le_bytes());
            out.extend_from_slice(&bar.exchange_timestamp_unix_nanos.to_le_bytes());
            out.extend_from_slice(&bar.open.to_le_bytes());
            out.extend_from_slice(&bar.high.to_le_bytes());
            out.extend_from_slice(&bar.low.to_le_bytes());
            out.extend_from_slice(&bar.close.to_le_bytes());
            out.extend_from_slice(&bar.volume.to_le_bytes());
        }
        out
    }

    fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < HEADER_BYTES || &bytes[..8] != CACHE_MAGIC {
            return None;
        }
        let interval_seconds = u32::from_le_bytes(bytes[8..12].try_into().ok()?);
        let price_scale = bytes[12];
        let quantity_scale = bytes[13];
        let covered_start_seconds = i64::from_le_bytes(bytes[16..24].try_into().ok()?);
        let covered_end_seconds = i64::from_le_bytes(bytes[24..32].try_into().ok()?);
        let count = u32::from_le_bytes(bytes[32..36].try_into().ok()?) as usize;
        if interval_seconds == 0 || count > MAXIMUM_CACHED_BARS_PER_SERIES {
            return None;
        }
        let expected_len = HEADER_BYTES.checked_add(count.checked_mul(RECORD_BYTES)?)?;
        if bytes.len() != expected_len {
            return None;
        }
        let mut bars = Vec::with_capacity(count);
        let mut offset = HEADER_BYTES;
        for index in 0..count {
            let exchange_timestamp_seconds =
                i64::from_le_bytes(bytes[offset..offset + 8].try_into().ok()?);
            let exchange_timestamp_unix_nanos =
                i64::from_le_bytes(bytes[offset + 8..offset + 16].try_into().ok()?);
            let open = i64::from_le_bytes(bytes[offset + 16..offset + 24].try_into().ok()?);
            let high = i64::from_le_bytes(bytes[offset + 24..offset + 32].try_into().ok()?);
            let low = i64::from_le_bytes(bytes[offset + 32..offset + 40].try_into().ok()?);
            let close = i64::from_le_bytes(bytes[offset + 40..offset + 48].try_into().ok()?);
            let volume = i64::from_le_bytes(bytes[offset + 48..offset + 56].try_into().ok()?);
            let bar = MarketBar {
                source_sequence: u64::try_from(index).ok()?.checked_add(1)?,
                exchange_timestamp_seconds,
                exchange_timestamp_unix_nanos,
                open,
                high,
                low,
                close,
                volume,
            };
            bar.validate().ok()?;
            bars.push(bar);
            offset += RECORD_BYTES;
        }
        Some(Self {
            interval_seconds,
            price_scale,
            quantity_scale,
            covered_start_seconds,
            covered_end_seconds,
            bars,
        })
    }
}

/// Bounded in-memory + disk OHLCV bar cache owned by `RithmicHistoryClient`.
#[derive(Debug)]
pub struct RithmicBarCache {
    directory: Option<PathBuf>,
    entries: BTreeMap<(String, String, u32), SeriesBarCache>,
}

impl RithmicBarCache {
    /// Creates a disk-backed cache under the local Aeris cache directory,
    /// falling back to memory-only if no cache directory is available.
    #[must_use]
    pub fn default_disk_backed() -> Self {
        Self::with_directory(default_bar_cache_dir())
    }

    #[must_use]
    pub fn with_directory(directory: Option<PathBuf>) -> Self {
        Self {
            directory,
            entries: BTreeMap::new(),
        }
    }

    /// Looks up cached closed bars for `(exchange, symbol, interval_seconds)`,
    /// loading from disk on first access if present and matching scales.
    pub fn get(
        &mut self,
        exchange: &str,
        symbol: &str,
        interval_seconds: u32,
        scales: (u8, u8),
    ) -> Option<&SeriesBarCache> {
        let (price_scale, quantity_scale) = scales;
        let key = (exchange.to_string(), symbol.to_string(), interval_seconds);
        if !self.entries.contains_key(&key) {
            let loaded = self
                .file_path(exchange, symbol, interval_seconds)
                .and_then(|path| load_cache_file(&path))
                .filter(|cache| {
                    cache.matches_scales(interval_seconds, price_scale, quantity_scale)
                });
            if let Some(cache) = loaded {
                self.insert_bounded(key.clone(), cache);
            }
        }
        self.entries
            .get(&key)
            .filter(|cache| cache.matches_scales(interval_seconds, price_scale, quantity_scale))
    }

    /// Merges closed bars into the cache and atomically persists to disk.
    pub fn store_closed(
        &mut self,
        instrument: (&str, &str),
        interval_seconds: u32,
        scales: (u8, u8),
        closed_bars: &[MarketBar],
        replace: Option<std::ops::Range<i64>>,
    ) {
        let (price_scale, quantity_scale) = scales;
        let (exchange, symbol) = instrument;
        if replace.is_some() {
            self.get(exchange, symbol, interval_seconds, scales);
        } else if closed_bars.is_empty() {
            return;
        }
        let key = (exchange.to_string(), symbol.to_string(), interval_seconds);
        let mut entry = self
            .entries
            .remove(&key)
            .filter(|cache| cache.matches_scales(interval_seconds, price_scale, quantity_scale))
            .unwrap_or_else(|| SeriesBarCache {
                interval_seconds,
                price_scale,
                quantity_scale,
                covered_start_seconds: 0,
                covered_end_seconds: 0,
                bars: Vec::new(),
            });
        if let Some(range) = replace {
            entry
                .bars
                .retain(|bar| !range.contains(&bar.exchange_timestamp_unix_nanos));
        }
        entry.merge(closed_bars);
        if let Some(path) = self.file_path(exchange, symbol, interval_seconds) {
            write_cache_file(&path, &entry);
            if let Some(dir) = &self.directory {
                prune_old_cache_files(dir, MAXIMUM_DISK_FILES);
            }
        }
        self.insert_bounded(key, entry);
    }

    fn insert_bounded(&mut self, key: (String, String, u32), value: SeriesBarCache) {
        while self.entries.len() >= MAXIMUM_MEMORY_SERIES && !self.entries.contains_key(&key) {
            let Some(oldest_key) = self.entries.keys().next().cloned() else {
                break;
            };
            self.entries.remove(&oldest_key);
        }
        self.entries.insert(key, value);
    }

    fn file_path(&self, exchange: &str, symbol: &str, interval_seconds: u32) -> Option<PathBuf> {
        let dir = self.directory.as_ref()?;
        let safe_exchange = sanitize_filename_component(exchange);
        let safe_symbol = sanitize_filename_component(symbol);
        if safe_exchange.is_empty() || safe_symbol.is_empty() {
            return None;
        }
        Some(dir.join(format!(
            "{safe_exchange}_{safe_symbol}_{interval_seconds}s.rbar"
        )))
    }
}

fn sanitize_filename_component(value: &str) -> String {
    value
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || *ch == '-' || *ch == '_')
        .take(64)
        .collect()
}

fn default_bar_cache_dir() -> Option<PathBuf> {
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
    base.map(|root| root.join("Aeris").join("cache").join("rithmic_bars"))
}

fn load_cache_file(path: &Path) -> Option<SeriesBarCache> {
    let bytes = fs::read(path).ok()?;
    SeriesBarCache::decode(&bytes)
}

fn write_cache_file(path: &Path, cache: &SeriesBarCache) {
    let Some(parent) = path.parent() else {
        return;
    };
    if let Err(error) = fs::create_dir_all(parent) {
        diagnostic!("Aeris Rithmic bar cache mkdir failed: {error}");
        return;
    }
    let temp = path.with_extension("rbar.tmp");
    let encoded = cache.encode();
    let write_result = fs::File::create(&temp).and_then(|mut file| file.write_all(&encoded));
    if let Err(error) = write_result {
        diagnostic!("Aeris Rithmic bar cache write failed: {error}");
        if fs::remove_file(&temp).is_err() {
            // Best-effort cleanup of temp file.
        }
        return;
    }
    if let Err(error) = aeris_platform_runtime::replace_file_atomically(&temp, path) {
        diagnostic!("Aeris Rithmic bar cache commit failed: {error}");
        if fs::remove_file(&temp).is_err() {
            // Best-effort cleanup of temp file.
        }
    }
}

fn prune_old_cache_files(dir: &Path, limit: usize) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("rbar") {
                return None;
            }
            let modified = entry.metadata().ok()?.modified().ok()?;
            Some((modified, path))
        })
        .collect();
    if files.len() <= limit {
        return;
    }
    files.sort_by_key(|(modified, _)| *modified);
    for (_, path) in files.iter().take(files.len() - limit) {
        if fs::remove_file(path).is_err() {
            // Best-effort pruning of oldest bar cache files.
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_bar(second: i64, close: i64) -> MarketBar {
        MarketBar {
            source_sequence: 1,
            exchange_timestamp_seconds: second,
            exchange_timestamp_unix_nanos: second * 1_000_000_000,
            open: close - 25,
            high: close + 25,
            low: close - 50,
            close,
            volume: 10,
        }
    }

    #[test]
    fn bar_cache_roundtrips_disk_and_merges_tail_without_duplicates() {
        let dir = std::env::temp_dir().join(format!(
            "aeris-rithmic-bar-cache-test-{}",
            std::process::id()
        ));
        if fs::remove_dir_all(&dir).is_err() {
            // Directory may not exist yet.
        }
        let mut cache = RithmicBarCache::with_directory(Some(dir.clone()));
        let first = vec![sample_bar(600, 10_000), sample_bar(660, 10_100)];
        cache.store_closed(("CME", "NQZ6"), 60, (2, 0), &first, None);

        let mut reloaded = RithmicBarCache::with_directory(Some(dir.clone()));
        let hit = reloaded
            .get("CME", "NQZ6", 60, (2, 0))
            .expect("disk cache hit");
        assert_eq!(hit.bars.len(), 2);
        assert_eq!(hit.covered_start_seconds, 600);
        assert_eq!(hit.covered_end_seconds, 660);

        let tail = vec![sample_bar(660, 10_150), sample_bar(720, 10_200)];
        reloaded.store_closed(("CME", "NQZ6"), 60, (2, 0), &tail, None);
        let updated = reloaded
            .get("CME", "NQZ6", 60, (2, 0))
            .expect("updated hit");
        assert_eq!(updated.bars.len(), 3);
        assert_eq!(updated.bars[1].close, 10_150);
        assert_eq!(updated.covered_end_seconds, 720);

        reloaded.store_closed(
            ("CME", "NQZ6"),
            60,
            (2, 0),
            &[],
            Some(660_000_000_000..720_000_000_000),
        );
        let mut repaired = RithmicBarCache::with_directory(Some(dir.clone()));
        let bars = &repaired
            .get("CME", "NQZ6", 60, (2, 0))
            .expect("repaired disk cache")
            .bars;
        assert_eq!(
            bars,
            &[
                first[0],
                MarketBar {
                    source_sequence: 2,
                    ..tail[1]
                }
            ]
        );

        // Mismatched scales are rejected cleanly.
        assert!(reloaded.get("CME", "NQZ6", 60, (4, 0)).is_none());

        if fs::remove_dir_all(&dir).is_err() {
            // Best-effort cleanup.
        }
    }

    #[test]
    fn bar_cache_rejects_corrupt_bytes() {
        assert!(SeriesBarCache::decode(b"bad").is_none());
        let mut bad_len = CACHE_MAGIC.to_vec();
        bad_len.resize(HEADER_BYTES + 10, 0);
        assert!(SeriesBarCache::decode(&bad_len).is_none());
    }
}
