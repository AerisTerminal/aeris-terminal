//! Bounded in-memory and on-disk tick cache for Rithmic historical footprint
//! replays (`RequestTickBarReplay`, 1-tick bars).
//!
//! Caches per `(exchange, symbol)` so timeframe switches, panning, zooming,
//! and restarts reuse previously downloaded ticks instead of burning Rithmic's
//! weekly historical data quota.

use aeris_market_data::AggressorSide;
use aeris_observability::diagnostic;
use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
};

// Version 2 could mark cancelled or truncated downloads as complete. Re-fetch
// those disposable records instead of reusing their unverified coverage.
const CACHE_MAGIC: &[u8; 8] = b"AXRTK003";
const RECORD_BYTES: usize = 8 + 8 + 8 + 1;
const HEADER_BYTES: usize = 8 + 8 + 8 + 4;
/// Maximum ticks retained per `(exchange, symbol)` to stay within
/// `MAXIMUM_RECENT_LADDER_TRADES` and keep disk footprints tiny (~1.5 MB/symbol).
pub const MAXIMUM_CACHED_TICKS_PER_SYMBOL: usize = 60_000;
/// Maximum symbols held in memory on the history worker.
const MAXIMUM_MEMORY_SYMBOLS: usize = 16;
/// Maximum cache files retained on disk.
const MAXIMUM_DISK_FILES: usize = 32;

/// One canonical 1-tick trade stored in the local footprint cache.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CachedTick {
    pub exchange_unix_nanos: i64,
    pub price: i64,
    pub quantity: i64,
    pub aggressor: AggressorSide,
}

/// Cached tick window for one `(exchange, symbol)` instrument.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SymbolTickCache {
    /// Covered Unix-second interval `[covered_start_seconds, covered_end_seconds]`.
    pub covered_start_seconds: i64,
    pub covered_end_seconds: i64,
    pub ticks: Vec<CachedTick>,
}

impl SymbolTickCache {
    #[must_use]
    pub fn covers(&self, start_seconds: i64, end_seconds: i64) -> bool {
        start_seconds <= end_seconds
            && self.covered_start_seconds > 0
            && self.covered_end_seconds >= self.covered_start_seconds
            && self.covered_start_seconds <= start_seconds
            && self.covered_end_seconds >= end_seconds
    }

    /// Returns all cached ticks whose exchange timestamp falls within
    /// `[start_seconds, end_seconds]` (inclusive in seconds).
    #[must_use]
    pub fn ticks_in_range(&self, start_seconds: i64, end_seconds: i64) -> Vec<CachedTick> {
        let start_nanos = start_seconds.saturating_mul(1_000_000_000);
        let end_nanos = end_seconds
            .saturating_add(1)
            .saturating_mul(1_000_000_000)
            .saturating_sub(1);
        self.ticks
            .iter()
            .copied()
            .filter(|tick| {
                tick.exchange_unix_nanos >= start_nanos && tick.exchange_unix_nanos <= end_nanos
            })
            .collect()
    }

    /// Merges newly fetched ticks for `[range_start_seconds, range_end_seconds]`,
    /// deduplicating overlapping boundary prints and capping to the newest
    /// [`MAXIMUM_CACHED_TICKS_PER_SYMBOL`] ticks.
    pub fn merge(
        &mut self,
        range_start_seconds: i64,
        range_end_seconds: i64,
        incoming: Vec<CachedTick>,
    ) {
        let disjoint = self.covered_start_seconds == 0
            || self.covered_end_seconds < self.covered_start_seconds
            || range_start_seconds > self.covered_end_seconds.saturating_add(1)
            || range_end_seconds.saturating_add(1) < self.covered_start_seconds;
        if disjoint {
            // Never bridge an unfetched time gap with min/max: track only the
            // contiguous interval of the newest fetched chunk so subsequent
            // backward chunks still fetch the missing gap.
            self.covered_start_seconds = range_start_seconds;
            self.covered_end_seconds = range_end_seconds;
        } else {
            self.covered_start_seconds = self.covered_start_seconds.min(range_start_seconds);
            self.covered_end_seconds = self.covered_end_seconds.max(range_end_seconds);
        }
        // Replace any previously cached ticks inside the freshly fetched
        // `[range_start_seconds, range_end_seconds]` span instead of
        // deduplicating by `(ts, price, qty, side)`: CME Globex sweeps emit
        // multiple genuine equal-size fills in the same microsecond.
        let incoming_start_nanos = range_start_seconds.saturating_mul(1_000_000_000);
        let incoming_end_nanos = range_end_seconds
            .saturating_add(1)
            .saturating_mul(1_000_000_000)
            .saturating_sub(1);
        let mut combined = Vec::with_capacity(self.ticks.len().saturating_add(incoming.len()));
        for tick in self.ticks.iter().copied() {
            if tick.exchange_unix_nanos < incoming_start_nanos
                || tick.exchange_unix_nanos > incoming_end_nanos
            {
                combined.push(tick);
            }
        }
        combined.extend(incoming);
        combined.sort_unstable_by_key(|tick| (tick.exchange_unix_nanos, tick.price, tick.quantity));
        if combined.len() > MAXIMUM_CACHED_TICKS_PER_SYMBOL {
            let excess = combined.len() - MAXIMUM_CACHED_TICKS_PER_SYMBOL;
            let last_removed = combined[excess - 1]
                .exchange_unix_nanos
                .div_euclid(1_000_000_000);
            combined.drain(..excess);
            self.covered_start_seconds = self.covered_start_seconds.max(last_removed + 1);
        }
        self.ticks = combined;
    }

    fn encode(&self) -> Vec<u8> {
        let count = u32::try_from(self.ticks.len()).unwrap_or(u32::MAX);
        let mut out =
            Vec::with_capacity(HEADER_BYTES + (count as usize).saturating_mul(RECORD_BYTES));
        out.extend_from_slice(CACHE_MAGIC);
        out.extend_from_slice(&self.covered_start_seconds.to_le_bytes());
        out.extend_from_slice(&self.covered_end_seconds.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        for tick in self.ticks.iter().take(count as usize) {
            out.extend_from_slice(&tick.exchange_unix_nanos.to_le_bytes());
            out.extend_from_slice(&tick.price.to_le_bytes());
            out.extend_from_slice(&tick.quantity.to_le_bytes());
            out.push(aggressor_to_byte(tick.aggressor));
        }
        out
    }

    fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < HEADER_BYTES || &bytes[..8] != CACHE_MAGIC {
            return None;
        }
        let covered_start_seconds = i64::from_le_bytes(bytes[8..16].try_into().ok()?);
        let covered_end_seconds = i64::from_le_bytes(bytes[16..24].try_into().ok()?);
        let count = u32::from_le_bytes(bytes[24..28].try_into().ok()?) as usize;
        if count > MAXIMUM_CACHED_TICKS_PER_SYMBOL {
            return None;
        }
        let expected_len = HEADER_BYTES.checked_add(count.checked_mul(RECORD_BYTES)?)?;
        if bytes.len() != expected_len {
            return None;
        }
        let mut ticks = Vec::with_capacity(count);
        let mut offset = HEADER_BYTES;
        for _ in 0..count {
            let exchange_unix_nanos =
                i64::from_le_bytes(bytes[offset..offset + 8].try_into().ok()?);
            let price = i64::from_le_bytes(bytes[offset + 8..offset + 16].try_into().ok()?);
            let quantity = i64::from_le_bytes(bytes[offset + 16..offset + 24].try_into().ok()?);
            let aggressor = byte_to_aggressor(bytes[offset + 24]);
            ticks.push(CachedTick {
                exchange_unix_nanos,
                price,
                quantity,
                aggressor,
            });
            offset += RECORD_BYTES;
        }
        Some(Self {
            covered_start_seconds,
            covered_end_seconds,
            ticks,
        })
    }
}

/// Bounded in-memory + optional on-disk tick cache owned by `RithmicHistoryClient`.
#[derive(Debug, Default)]
pub struct RithmicTickCache {
    root: Option<PathBuf>,
    entries: BTreeMap<(String, String), SymbolTickCache>,
}

impl RithmicTickCache {
    #[must_use]
    pub fn default_disk_backed() -> Self {
        Self {
            root: default_cache_dir(),
            entries: BTreeMap::new(),
        }
    }

    #[cfg(test)]
    #[must_use]
    pub fn with_dir(root: PathBuf) -> Self {
        Self {
            root: Some(root),
            entries: BTreeMap::new(),
        }
    }

    fn load_entry(&mut self, exchange: &str, symbol: &str) -> &mut SymbolTickCache {
        let key = (exchange.to_string(), symbol.to_string());
        if self.entries.len() >= MAXIMUM_MEMORY_SYMBOLS && !self.entries.contains_key(&key) {
            self.entries.pop_first();
        }
        let root = self.root.as_deref();
        self.entries.entry(key).or_insert_with(|| {
            root.and_then(|dir| read_cache(&file_path(dir, exchange, symbol)))
                .unwrap_or_default()
        })
    }

    /// Loads or returns the cached tick table for `(exchange, symbol)`.
    pub fn get_or_load(&mut self, exchange: &str, symbol: &str) -> &SymbolTickCache {
        self.load_entry(exchange, symbol)
    }

    /// Merges newly downloaded ticks for `(exchange, symbol)` and persists to disk.
    pub fn merge_and_persist(
        &mut self,
        exchange: &str,
        symbol: &str,
        range_start_seconds: i64,
        range_end_seconds: i64,
        incoming: Vec<CachedTick>,
    ) -> &SymbolTickCache {
        let root = self.root.clone();
        let entry = self.load_entry(exchange, symbol);
        entry.merge(range_start_seconds, range_end_seconds, incoming);
        if let Some(root) = root {
            persist_atomic(&file_path(&root, exchange, symbol), &entry.encode());
            prune_disk_cache(&root);
        }
        entry
    }
}

fn file_path(root: &Path, exchange: &str, symbol: &str) -> PathBuf {
    root.join(format!(
        "{}_{}.bin",
        sanitize_name(exchange),
        sanitize_name(symbol)
    ))
}

fn read_cache(path: &Path) -> Option<SymbolTickCache> {
    const MAX_BYTES: usize = HEADER_BYTES + MAXIMUM_CACHED_TICKS_PER_SYMBOL * RECORD_BYTES;
    let mut bytes = Vec::new();
    fs::File::open(path)
        .ok()?
        .take((MAX_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .ok()?;
    SymbolTickCache::decode(&bytes)
}

const fn aggressor_to_byte(aggressor: AggressorSide) -> u8 {
    match aggressor {
        AggressorSide::Buy => 1,
        AggressorSide::Sell => 2,
        AggressorSide::Unknown => 0,
    }
}

const fn byte_to_aggressor(byte: u8) -> AggressorSide {
    match byte {
        1 => AggressorSide::Buy,
        2 => AggressorSide::Sell,
        _ => AggressorSide::Unknown,
    }
}

fn sanitize_name(raw: &str) -> String {
    raw.chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                ch
            } else {
                '_'
            }
        })
        .collect()
}

fn default_cache_dir() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from)?;
    #[cfg(target_os = "macos")]
    let base = std::env::var_os("HOME")
        .map(PathBuf::from)
        .map(|home| home.join("Library").join("Caches"))?;
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .map(|home| home.join(".cache"))
        })?;
    Some(base.join("Aeris").join("cache").join("rithmic_ticks"))
}

fn persist_atomic(path: &Path, bytes: &[u8]) {
    if let Some(parent) = path.parent()
        && let Err(error) = fs::create_dir_all(parent)
    {
        diagnostic!("Aeris Rithmic tick cache dir creation skipped: {error}");
        return;
    }
    let tmp = path.with_extension("tmp");
    let write_result = fs::File::create(&tmp).and_then(|mut file| {
        file.write_all(bytes)?;
        file.flush()
    });
    if let Err(error) = write_result {
        diagnostic!("Aeris Rithmic tick cache write skipped: {error}");
        if let Err(remove_error) = fs::remove_file(&tmp) {
            diagnostic!("Aeris Rithmic tick cache temp cleanup skipped: {remove_error}");
        }
        return;
    }
    if let Err(error) = aeris_platform_runtime::replace_file_atomically(&tmp, path) {
        diagnostic!("Aeris Rithmic tick cache persist failed: {error}");
        if let Err(remove_error) = fs::remove_file(&tmp) {
            diagnostic!("Aeris Rithmic tick cache temp cleanup skipped: {remove_error}");
        }
    }
}

fn prune_disk_cache(root: &Path) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("bin") {
                return None;
            }
            let modified = entry.metadata().ok()?.modified().ok()?;
            Some((modified, path))
        })
        .collect();
    if files.len() <= MAXIMUM_DISK_FILES {
        return;
    }
    files.sort_by_key(|(modified, _)| *modified);
    let excess = files.len() - MAXIMUM_DISK_FILES;
    for (_, path) in files.into_iter().take(excess) {
        if let Err(error) = fs::remove_file(path) {
            diagnostic!("Aeris Rithmic tick cache prune skipped: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tick_cache_round_trips_merges_deduplicates_and_persists() {
        let dir = std::env::temp_dir().join(format!(
            "aeris-rithmic-tick-cache-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let mut cache = RithmicTickCache::with_dir(dir.clone());
        let first_batch = vec![
            CachedTick {
                exchange_unix_nanos: 1_700_000_010_000_000_000,
                price: 500_025,
                quantity: 3,
                aggressor: AggressorSide::Buy,
            },
            CachedTick {
                exchange_unix_nanos: 1_700_000_020_000_000_000,
                price: 500_000,
                quantity: 2,
                aggressor: AggressorSide::Sell,
            },
        ];
        cache.merge_and_persist("CME", "ESZ6", 1_700_000_000, 1_700_000_060, first_batch);

        // Reload from disk in a fresh cache instance and merge overlapping tick.
        let mut reloaded = RithmicTickCache::with_dir(dir.clone());
        let loaded = reloaded.get_or_load("CME", "ESZ6");
        assert!(loaded.covers(1_700_000_000, 1_700_000_060));
        assert_eq!(loaded.ticks.len(), 2);

        let second_batch = vec![
            CachedTick {
                exchange_unix_nanos: 1_700_000_090_000_000_000,
                price: 500_050,
                quantity: 5,
                aggressor: AggressorSide::Buy,
            },
            CachedTick {
                exchange_unix_nanos: 1_700_000_090_000_000_000,
                price: 500_050,
                quantity: 5,
                aggressor: AggressorSide::Buy,
            },
        ];
        let merged =
            reloaded.merge_and_persist("CME", "ESZ6", 1_700_000_060, 1_700_000_120, second_batch);
        assert!(merged.covers(1_700_000_000, 1_700_000_120));
        // Preserves both same-microsecond fills in the second window alongside the first two.
        assert_eq!(merged.ticks.len(), 4);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_tick_cache_cannot_claim_verified_coverage() {
        let mut bytes = SymbolTickCache::default().encode();
        bytes[..8].copy_from_slice(b"AXRTK002");
        assert!(SymbolTickCache::decode(&bytes).is_none());
    }

    #[test]
    fn evicting_a_partial_second_preserves_only_complete_coverage() {
        let tick = CachedTick {
            exchange_unix_nanos: 1_000_000_000,
            price: 123,
            quantity: 1,
            aggressor: AggressorSide::Buy,
        };
        let mut cache = SymbolTickCache::default();
        cache.merge(1, 2, vec![tick; MAXIMUM_CACHED_TICKS_PER_SYMBOL + 1]);
        assert_eq!(cache.ticks.len(), MAXIMUM_CACHED_TICKS_PER_SYMBOL);
        assert!(!cache.covers(1, 2));
        assert!(cache.covers(2, 2));
        assert!(!cache.covers(2, 1));
    }

    #[test]
    fn disjoint_newer_merge_does_not_falsely_mark_gap_as_covered() {
        let mut cache = SymbolTickCache::default();
        // Prior session cached [1000, 2000].
        cache.merge(1_000, 2_000, vec![]);
        assert!(cache.covers(1_000, 2_000));

        // Reopened later: chunk 1 fetches newest [3000, 3900], leaving [2000, 3000] unfetched.
        cache.merge(3_000, 3_900, vec![]);
        assert!(cache.covers(3_000, 3_900));
        assert!(
            !cache.covers(2_000, 3_000),
            "unfetched gap between prior cache and new chunk must NOT be marked covered"
        );

        // Chunk 2 fetches the missing gap [2000, 3000], which is contiguous with [3000, 3900].
        cache.merge(2_000, 3_000, vec![]);
        assert!(cache.covers(2_000, 3_900));
    }
}
