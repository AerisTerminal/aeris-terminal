//! Bounded in-memory and on-disk cache for completed Rithmic historical OHLCV bars.
//!
//! Closed rows and the half-open intervals verified by completed replays
//! share one atomic file. An interval may contain no trades at all.

use aeris_market_data::MarketBar;
use aeris_observability::diagnostic;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    ops::Range,
    path::{Path, PathBuf},
};

const CACHE_MAGIC: &[u8; 8] = b"AXRBR002";
const HEADER_BYTES: usize = 8 + 4 + 1 + 1 + 2 + 4;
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
    /// Sorted, disjoint half-open ranges of closed buckets in Unix nanoseconds.
    pub verified_spans: Vec<Range<i64>>,
    pub bars: Vec<MarketBar>,
}

impl SeriesBarCache {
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
            && !self.verified_spans.is_empty()
    }

    fn replace(&mut self, range: Range<i64>, incoming: &[MarketBar]) {
        self.bars
            .retain(|bar| !range.contains(&bar.exchange_timestamp_unix_nanos));
        self.bars.extend_from_slice(incoming);
        self.bars
            .sort_unstable_by_key(|bar| bar.exchange_timestamp_unix_nanos);
        let first = self.verified_spans.partition_point(|s| s.end < range.start);
        let end = self
            .verified_spans
            .partition_point(|s| s.start <= range.end);
        let mut merged = range;
        for span in &self.verified_spans[first..end] {
            merged.start = merged.start.min(span.start);
            merged.end = merged.end.max(span.end);
        }
        self.verified_spans.splice(first..end, [merged]);

        // Eviction must also revoke the corresponding proof of coverage.
        let excess = self
            .bars
            .len()
            .saturating_sub(MAXIMUM_CACHED_BARS_PER_SERIES);
        if excess > 0 {
            self.bars.drain(..excess);
            let start = self.bars[0].exchange_timestamp_unix_nanos;
            self.verified_spans.retain(|s| s.end > start);
            if let Some(first) = self.verified_spans.first_mut() {
                first.start = first.start.max(start);
            }
        }
        let excess = self
            .verified_spans
            .len()
            .saturating_sub(MAXIMUM_CACHED_BARS_PER_SERIES);
        if excess > 0 {
            self.verified_spans.drain(..excess);
            self.bars
                .retain(|bar| bar.exchange_timestamp_unix_nanos >= self.verified_spans[0].start);
        }
    }

    fn encode(&self) -> Vec<u8> {
        let count = u32::try_from(self.bars.len()).unwrap_or(u32::MAX);
        let mut out =
            Vec::with_capacity(HEADER_BYTES + (count as usize).saturating_mul(RECORD_BYTES));
        out.extend_from_slice(CACHE_MAGIC);
        out.extend_from_slice(&self.interval_seconds.to_le_bytes());
        out.push(self.price_scale);
        out.push(self.quantity_scale);
        let spans = u16::try_from(self.verified_spans.len()).expect("bounded spans");
        out.extend_from_slice(&spans.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        for span in &self.verified_spans {
            out.extend_from_slice(&span.start.to_le_bytes());
            out.extend_from_slice(&span.end.to_le_bytes());
        }
        for bar in self.bars.iter().take(count as usize) {
            out.extend_from_slice(&bar.exchange_timestamp_seconds.to_le_bytes());
            out.extend_from_slice(&bar.exchange_timestamp_unix_nanos.to_le_bytes());
            out.extend_from_slice(&bar.open.to_le_bytes());
            out.extend_from_slice(&bar.high.to_le_bytes());
            out.extend_from_slice(&bar.low.to_le_bytes());
            out.extend_from_slice(&bar.close.to_le_bytes());
            out.extend_from_slice(&bar.volume.to_le_bytes());
        }
        out.extend_from_slice(&Sha256::digest(&out));
        out
    }

    fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < HEADER_BYTES || &bytes[..8] != CACHE_MAGIC {
            return None;
        }
        let interval_seconds = u32::from_le_bytes(bytes[8..12].try_into().ok()?);
        let price_scale = bytes[12];
        let quantity_scale = bytes[13];
        let spans = usize::from(u16::from_le_bytes(bytes[14..16].try_into().ok()?));
        let count = u32::from_le_bytes(bytes[16..20].try_into().ok()?) as usize;
        if interval_seconds == 0 || spans == 0 || spans.max(count) > MAXIMUM_CACHED_BARS_PER_SERIES
        {
            return None;
        }
        let offset = HEADER_BYTES + spans * 16;
        let len = offset + count * RECORD_BYTES;
        if bytes.len() != len + 32 || Sha256::digest(&bytes[..len])[..] != bytes[len..] {
            return None;
        }
        let mut verified_spans: Vec<Range<i64>> = Vec::with_capacity(spans);
        for pair in bytes[HEADER_BYTES..offset].as_chunks::<16>().0 {
            let start = i64::from_le_bytes(pair[..8].try_into().ok()?);
            let end = i64::from_le_bytes(pair[8..].try_into().ok()?);
            if start >= end || verified_spans.last().is_some_and(|prev| prev.end >= start) {
                return None;
            }
            verified_spans.push(start..end);
        }
        let mut bars = Vec::with_capacity(count);
        for (index, record) in bytes[offset..len]
            .as_chunks::<RECORD_BYTES>()
            .0
            .iter()
            .enumerate()
        {
            let fields = record.as_chunks::<8>().0;
            let bar = MarketBar {
                source_sequence: u64::try_from(index).ok()?.checked_add(1)?,
                exchange_timestamp_seconds: i64::from_le_bytes(fields[0]),
                exchange_timestamp_unix_nanos: i64::from_le_bytes(fields[1]),
                open: i64::from_le_bytes(fields[2]),
                high: i64::from_le_bytes(fields[3]),
                low: i64::from_le_bytes(fields[4]),
                close: i64::from_le_bytes(fields[5]),
                volume: i64::from_le_bytes(fields[6]),
            };
            bar.validate().ok()?;
            let exchange_timestamp_unix_nanos = bar.exchange_timestamp_unix_nanos;
            let span = verified_spans.partition_point(|s| s.end <= exchange_timestamp_unix_nanos);
            if !verified_spans
                .get(span)?
                .contains(&exchange_timestamp_unix_nanos)
                || bars.last().is_some_and(|prev: &MarketBar| {
                    prev.exchange_timestamp_unix_nanos >= exchange_timestamp_unix_nanos
                })
            {
                return None;
            }
            bars.push(bar);
        }
        Some(Self {
            interval_seconds,
            price_scale,
            quantity_scale,
            verified_spans,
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

    /// Replace all closed buckets of a completed replay, including omissions.
    pub(crate) fn store_closed(
        &mut self,
        instrument: (&str, &str),
        interval_seconds: u32,
        scales: (u8, u8),
        closed_bars: &[MarketBar],
        verified: Range<i64>,
    ) {
        let (price_scale, quantity_scale) = scales;
        let (exchange, symbol) = instrument;
        let width = i64::from(interval_seconds) * 1_000_000_000;
        if width == 0
            || verified.is_empty()
            || verified.start.rem_euclid(width) != 0
            || verified.end.rem_euclid(width) != 0
            || closed_bars.windows(2).any(|pair| {
                pair[0].exchange_timestamp_unix_nanos >= pair[1].exchange_timestamp_unix_nanos
            })
            || closed_bars.iter().any(|bar| {
                bar.validate().is_err()
                    || bar.exchange_timestamp_unix_nanos.rem_euclid(width) != 0
                    || !verified.contains(&bar.exchange_timestamp_unix_nanos)
            })
        {
            return;
        }
        let mut entry = self
            .get(exchange, symbol, interval_seconds, scales)
            .cloned()
            .unwrap_or_else(|| SeriesBarCache {
                interval_seconds,
                price_scale,
                quantity_scale,
                ..Default::default()
            });
        entry.replace(verified, closed_bars);
        let key = (exchange.to_string(), symbol.to_string(), interval_seconds);
        if let Some(path) = self.file_path(exchange, symbol, interval_seconds) {
            if !write_cache_file(&path, &entry) {
                return;
            }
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

fn write_cache_file(path: &Path, cache: &SeriesBarCache) -> bool {
    let Some(parent) = path.parent() else {
        return false;
    };
    if let Err(error) = fs::create_dir_all(parent) {
        diagnostic!("Aeris Rithmic bar cache mkdir failed: {error}");
        return false;
    }
    let temp = path.with_extension("rbar.tmp");
    let encoded = cache.encode();
    let write_result = fs::File::create(&temp).and_then(|mut file| file.write_all(&encoded));
    if let Err(error) = write_result {
        diagnostic!("Aeris Rithmic bar cache write failed: {error}");
        if fs::remove_file(&temp).is_err() {
            // Best-effort cleanup of temp file.
        }
        return false;
    }
    if let Err(error) = aeris_platform_runtime::replace_file_atomically(&temp, path) {
        diagnostic!("Aeris Rithmic bar cache commit failed: {error}");
        if fs::remove_file(&temp).is_err() {
            // Best-effort cleanup of temp file.
        }
        return false;
    }
    true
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

    fn prune_with_unverified_rows(mut cache: SeriesBarCache) -> SeriesBarCache {
        cache.bars = (2..=2_001).map(|s| sample_bar(s, 10_000)).collect();
        cache.replace(1_000_000_000..2_000_000_000, &[sample_bar(1, 10_000)]);
        assert_eq!(cache.bars.len(), MAXIMUM_CACHED_BARS_PER_SERIES);
        assert_eq!(cache.bars[0].exchange_timestamp_seconds, 2);
        cache
    }

    #[test]
    fn pruning_removes_all_expired_spans() {
        let cache = prune_with_unverified_rows(SeriesBarCache::default());
        assert_eq!(cache.verified_spans, [] as [Range<i64>; 0]);
    }

    #[test]
    fn pruning_preserves_the_unverified_leading_gap() {
        let later = 3_000_000_000..4_000_000_000;
        let cache = prune_with_unverified_rows(SeriesBarCache {
            verified_spans: vec![later.clone()],
            ..Default::default()
        });
        assert_eq!(cache.verified_spans, [later]);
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
        cache.store_closed(
            ("CME", "NQZ6"),
            60,
            (2, 0),
            &first,
            600_000_000_000..720_000_000_000,
        );

        let mut reloaded = RithmicBarCache::with_directory(Some(dir.clone()));
        let hit = reloaded
            .get("CME", "NQZ6", 60, (2, 0))
            .expect("disk cache hit");
        assert_eq!(hit.bars.len(), 2);
        assert_eq!(
            hit.verified_spans.as_slice(),
            std::slice::from_ref(&(600_000_000_000..720_000_000_000))
        );

        let tail = vec![sample_bar(660, 10_150), sample_bar(720, 10_200)];
        reloaded.store_closed(
            ("CME", "NQZ6"),
            60,
            (2, 0),
            &tail,
            660_000_000_000..780_000_000_000,
        );
        let updated = reloaded
            .get("CME", "NQZ6", 60, (2, 0))
            .expect("updated hit");
        assert_eq!(updated.bars.len(), 3);
        assert_eq!(updated.bars[1].close, 10_150);
        assert_eq!(updated.verified_spans.len(), 1);
        assert_eq!(updated.verified_spans[0], 600_000_000_000..780_000_000_000);

        reloaded.store_closed(
            ("CME", "NQZ6"),
            60,
            (2, 0),
            &[],
            660_000_000_000..720_000_000_000,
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
    fn verified_span_rejects_legacy_timestamp_bounds() {
        let dir = std::env::temp_dir().join(format!("aeris-v1-{}", std::process::id()));
        fs::create_dir_all(&dir).expect("fixture directory");
        let mut bytes = b"AXRBR001".to_vec();
        bytes.extend_from_slice(&60_u32.to_le_bytes());
        bytes.extend_from_slice(&[2, 0, 0, 0]);
        bytes.extend_from_slice(&600_i64.to_le_bytes().repeat(2));
        bytes.extend_from_slice(&1_u32.to_le_bytes());
        for field in [600_i64, 600_000_000_000, 100, 110, 90, 105, 3] {
            bytes.extend_from_slice(&field.to_le_bytes());
        }
        fs::write(dir.join("CME_NQZ6_60s.rbar"), bytes).expect("legacy disk image");
        let mut cache = RithmicBarCache::with_directory(Some(dir.clone()));
        let hit = cache.get("CME", "NQZ6", 60, (2, 0));
        fs::remove_dir_all(dir).expect("clean fixture");
        assert!(hit.is_none(), "legacy bars lack replay evidence");
    }

    #[test]
    fn verified_span_empty_replay_survives_restart() {
        let dir = std::env::temp_dir().join(format!("aeris-empty-{}", std::process::id()));
        let mut cache = RithmicBarCache::with_directory(Some(dir.clone()));
        cache.store_closed(
            ("CME", "NQZ6"),
            60,
            (2, 0),
            &[],
            600_000_000_000..720_000_000_000,
        );
        drop(cache);
        let mut reopened = RithmicBarCache::with_directory(Some(dir.clone()));
        let entry = reopened.get("CME", "NQZ6", 60, (2, 0));
        fs::remove_dir_all(dir).expect("clean fixture");
        let entry = entry.expect("confirmed empty replay");
        assert_eq!(entry.bars.len(), 0);
        assert_eq!(entry.verified_spans[0], 600_000_000_000..720_000_000_000);
    }

    #[test]
    fn bar_cache_rejects_corrupt_bytes() {
        assert!(SeriesBarCache::decode(b"bad").is_none());
        let mut bad_len = CACHE_MAGIC.to_vec();
        bad_len.resize(HEADER_BYTES + 10, 0);
        assert!(SeriesBarCache::decode(&bad_len).is_none());
    }
}
