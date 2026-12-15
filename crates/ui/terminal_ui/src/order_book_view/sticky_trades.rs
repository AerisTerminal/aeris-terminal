use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
    time::Duration,
};
use web_time::Instant;

use aeris_market_data::AggressorTradeVolumes;

use super::BookColumnSide;

/// Departed inside-market levels linger for 4 seconds before fading out automatically.
pub(super) const STICKY_LINGER_TIMEOUT: Duration = Duration::from_secs(4);
/// Subtle resting-size change highlight duration (180 ms).
pub(super) const SIZE_CHANGE_CUE_DURATION: Duration = Duration::from_millis(180);
const MAX_SIZE_TRACKED_LEVELS: usize = 2_048;

#[derive(Clone, Copy, Debug)]
struct StickySideEntry {
    quantity: i64,
    /// `None` while this price is the active inside market; `Some(instant)` once inside moved away.
    departed_at: Option<Instant>,
}

/// Jigsaw/Quantower-style sticky inside-market recent trade accumulator for the `SELL` and `BUY`
/// DOM columns.
///
/// - Accumulates consecutive aggressive sells hitting the bid in `SELL` and consecutive aggressive
///   buys lifting the ask in `BUY`.
/// - Holds values visible while the inside price remains at that level.
/// - Resets a level only when price leaves and later revisits that level (or after
///   [`STICKY_LINGER_TIMEOUT`] away from the inside market), plus supports instant manual reset.
/// - Tracks the exact `last_traded_price` so the ladder clearly highlights the last print.
#[derive(Debug, Default)]
pub(super) struct StickyInsideTrades {
    initialized: bool,
    prev_cumulative: BTreeMap<i64, AggressorTradeVolumes>,
    sells: BTreeMap<i64, StickySideEntry>,
    buys: BTreeMap<i64, StickySideEntry>,
    /// Merged read-ready projection passed into grouped row lookups.
    projected: Arc<BTreeMap<i64, AggressorTradeVolumes>>,
    last_traded_price: Option<i64>,
}

impl StickyInsideTrades {
    pub(super) fn clear(&mut self) {
        self.sells.clear();
        self.buys.clear();
        self.projected = Arc::default();
    }

    pub(super) fn reset_for_instrument(&mut self) {
        self.initialized = false;
        self.prev_cumulative.clear();
        self.sells.clear();
        self.buys.clear();
        self.projected = Arc::default();
        self.last_traded_price = None;
    }

    pub(super) const fn last_traded_price(&self) -> Option<i64> {
        self.last_traded_price
    }

    pub(super) const fn volumes(&self) -> &Arc<BTreeMap<i64, AggressorTradeVolumes>> {
        &self.projected
    }

    /// Updates sticky inside-market accumulators from a new frame's cumulative `traded_volumes`
    /// and current `best_bid` / `best_ask`.
    pub(super) fn update(
        &mut self,
        cumulative: &BTreeMap<i64, AggressorTradeVolumes>,
        best_bid: Option<i64>,
        best_ask: Option<i64>,
        now: Instant,
    ) {
        if !self.initialized {
            self.initialized = true;
            self.prev_cumulative = cumulative.clone();
            // Seed only the active inside market if already traded so initial open is clean
            // without dumping 8 minutes of stale history into the inside columns.
            if let Some(bid) = best_bid
                && let Some(vol) = cumulative.get(&bid)
                && vol.sell > 0
            {
                self.sells.insert(
                    bid,
                    StickySideEntry {
                        quantity: vol.sell,
                        departed_at: None,
                    },
                );
                self.last_traded_price = Some(bid);
            }
            if let Some(ask) = best_ask
                && let Some(vol) = cumulative.get(&ask)
                && vol.buy > 0
            {
                self.buys.insert(
                    ask,
                    StickySideEntry {
                        quantity: vol.buy,
                        departed_at: None,
                    },
                );
                self.last_traded_price = Some(ask);
            }
            self.rebuild_projection();
            return;
        }

        // 1. Mark departure / expire stale entries when inside market moves away.
        update_departure_and_expire(&mut self.sells, best_bid, now);
        update_departure_and_expire(&mut self.buys, best_ask, now);

        // 2. Diff cumulative traded_volumes to isolate newly arrived aggressive prints.
        let mut newest_trade_price: Option<(i64, i64)> = None;
        for (&price, &current) in cumulative {
            let previous = self
                .prev_cumulative
                .get(&price)
                .copied()
                .unwrap_or_default();
            let delta_sell = current.sell.saturating_sub(previous.sell);
            let delta_buy = current.buy.saturating_sub(previous.buy);
            if delta_sell > 0 {
                let is_inside = best_bid == Some(price);
                record_sticky_print(&mut self.sells, price, delta_sell, is_inside, now);
                if newest_trade_price.is_none_or(|(_, qty)| delta_sell >= qty) {
                    newest_trade_price = Some((price, delta_sell));
                }
            }
            if delta_buy > 0 {
                let is_inside = best_ask == Some(price);
                record_sticky_print(&mut self.buys, price, delta_buy, is_inside, now);
                if newest_trade_price.is_none_or(|(_, qty)| delta_buy >= qty) {
                    newest_trade_price = Some((price, delta_buy));
                }
            }
        }
        if let Some((price, _)) = newest_trade_price {
            self.last_traded_price = Some(price);
        }
        self.prev_cumulative = cumulative.clone();
        self.rebuild_projection();
    }

    fn rebuild_projection(&mut self) {
        // A still-visible list owns the preceding projection. Rebuild into an
        // empty map instead of copying its nodes just to clear them.
        let mut map = BTreeMap::<i64, AggressorTradeVolumes>::new();
        for (&price, entry) in &self.sells {
            if entry.quantity > 0 {
                map.entry(price).or_default().sell = entry.quantity;
            }
        }
        for (&price, entry) in &self.buys {
            if entry.quantity > 0 {
                map.entry(price).or_default().buy = entry.quantity;
            }
        }
        if let Some(projection) = Arc::get_mut(&mut self.projected) {
            *projection = map;
        } else {
            self.projected = Arc::new(map);
        }
    }
}

fn update_departure_and_expire(
    entries: &mut BTreeMap<i64, StickySideEntry>,
    active_inside: Option<i64>,
    now: Instant,
) {
    entries.retain(|&price, entry| {
        if active_inside == Some(price) {
            // Still at this level; if it previously departed, keep `departed_at` set until a new
            // revisit trade arrives and resets it cleanly.
            true
        } else {
            let departed = *entry.departed_at.get_or_insert(now);
            now.saturating_duration_since(departed) < STICKY_LINGER_TIMEOUT
        }
    });
}

fn record_sticky_print(
    entries: &mut BTreeMap<i64, StickySideEntry>,
    price: i64,
    delta: i64,
    is_inside: bool,
    now: Instant,
) {
    match entries.get_mut(&price) {
        Some(existing) if existing.departed_at.is_none() => {
            existing.quantity = existing.quantity.saturating_add(delta);
        }
        Some(existing) => {
            // Price departed earlier and has now been revisited: reset cleanly to the new wave!
            existing.quantity = delta;
            existing.departed_at = (!is_inside).then_some(now);
        }
        None => {
            entries.insert(
                price,
                StickySideEntry {
                    quantity: delta,
                    departed_at: (!is_inside).then_some(now),
                },
            );
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum SizeChangeDirection {
    Increased,
    Decreased,
}

#[derive(Clone, Copy, Debug)]
struct TrackedLevelSize {
    quantity: i64,
    cue: Option<(SizeChangeDirection, Instant)>,
}

/// Tracks subtle 180ms size-change highlight cues per `(side, price)` without blinking.
#[derive(Debug, Default)]
pub(super) struct SizeChangeCueTracker {
    levels: HashMap<(BookColumnSide, i64), TrackedLevelSize>,
}

impl SizeChangeCueTracker {
    pub(super) fn clear(&mut self) {
        self.levels.clear();
    }

    pub(super) fn observe_levels(
        &mut self,
        bids: impl Iterator<Item = (i64, i64)>,
        asks: impl Iterator<Item = (i64, i64)>,
        now: Instant,
    ) {
        if self.levels.len() > MAX_SIZE_TRACKED_LEVELS {
            self.levels.retain(|_, entry| {
                entry.cue.is_some_and(|(_, at)| {
                    now.saturating_duration_since(at) < SIZE_CHANGE_CUE_DURATION
                })
            });
        }
        for (side, price, qty) in bids
            .map(|(p, q)| (BookColumnSide::Bid, p, q))
            .chain(asks.map(|(p, q)| (BookColumnSide::Ask, p, q)))
        {
            match self.levels.get_mut(&(side, price)) {
                Some(entry) => {
                    if qty > entry.quantity {
                        entry.cue = Some((SizeChangeDirection::Increased, now));
                    } else if qty < entry.quantity {
                        entry.cue = Some((SizeChangeDirection::Decreased, now));
                    }
                    entry.quantity = qty;
                }
                None => {
                    self.levels.insert(
                        (side, price),
                        TrackedLevelSize {
                            quantity: qty,
                            cue: None,
                        },
                    );
                }
            }
        }
    }

    /// Returns `(direction, remaining_intensity_0_to_1)` if the level changed within 180 ms.
    pub(super) fn active_cue(
        &self,
        side: BookColumnSide,
        price: i64,
        now: Instant,
    ) -> Option<(SizeChangeDirection, f32)> {
        let (direction, changed_at) = self.levels.get(&(side, price))?.cue?;
        let elapsed = now.saturating_duration_since(changed_at);
        if elapsed >= SIZE_CHANGE_CUE_DURATION {
            return None;
        }
        let ratio = 1.0 - (elapsed.as_secs_f32() / SIZE_CHANGE_CUE_DURATION.as_secs_f32());
        Some((direction, ratio.clamp(0.0, 1.0)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rendered_rows_keep_their_snapshot_across_updates_and_reset() {
        let mut sticky = StickyInsideTrades::default();
        let mut cumulative = BTreeMap::from([(100, AggressorTradeVolumes { sell: 5, buy: 0 })]);
        let now = Instant::now();
        sticky.update(&cumulative, Some(100), None, now);
        let first = Arc::clone(sticky.volumes());
        assert!(Arc::ptr_eq(&first, sticky.volumes()));
        cumulative.get_mut(&100).expect("inside bid").sell = 9;
        sticky.update(&cumulative, Some(100), None, now);
        assert_eq!(first[&100].sell, 5);
        assert_eq!(sticky.volumes()[&100].sell, 9);
        sticky.clear();
        assert!(sticky.volumes().is_empty());
        assert_eq!(first[&100].sell, 5);
    }

    #[test]
    fn sticky_inside_trades_accumulate_at_touch_and_reset_on_revisit_or_linger() {
        let mut sticky = StickyInsideTrades::default();
        let t0 = Instant::now();
        let mut cum = BTreeMap::new();
        sticky.update(&cum, Some(100), Some(101), t0);

        // Consecutive aggressive sells at bid 100 accumulate: 5 + 7 = 12
        cum.insert(100, AggressorTradeVolumes { buy: 0, sell: 5 });
        sticky.update(&cum, Some(100), Some(101), t0 + Duration::from_millis(100));
        assert_eq!(sticky.volumes().get(&100).map(|v| v.sell), Some(5));
        assert_eq!(sticky.last_traded_price(), Some(100));

        cum.insert(100, AggressorTradeVolumes { buy: 0, sell: 12 });
        sticky.update(&cum, Some(100), Some(101), t0 + Duration::from_millis(200));
        assert_eq!(sticky.volumes().get(&100).map(|v| v.sell), Some(12));

        // Inside moves away to 99; 100 still lingers for < 4s
        sticky.update(&cum, Some(99), Some(100), t0 + Duration::from_secs(1));
        assert_eq!(sticky.volumes().get(&100).map(|v| v.sell), Some(12));

        // Inside revisits 100 and a new 3-lot sell prints -> resets to 3!
        cum.insert(100, AggressorTradeVolumes { buy: 0, sell: 15 });
        sticky.update(&cum, Some(100), Some(101), t0 + Duration::from_secs(2));
        assert_eq!(sticky.volumes().get(&100).map(|v| v.sell), Some(3));

        // Inside leaves again and lingers past 4s -> expires cleanly
        sticky.update(&cum, Some(98), Some(99), t0 + Duration::from_secs(3));
        sticky.update(&cum, Some(98), Some(99), t0 + Duration::from_secs(8));
        assert_eq!(sticky.volumes().get(&100), None);
    }

    #[test]
    fn sticky_inside_trades_manual_clear_wipes_columns_immediately() {
        let mut sticky = StickyInsideTrades::default();
        let t0 = Instant::now();
        let mut cum = BTreeMap::new();
        sticky.update(&cum, Some(100), Some(101), t0);
        cum.insert(101, AggressorTradeVolumes { buy: 25, sell: 0 });
        sticky.update(&cum, Some(100), Some(101), t0 + Duration::from_millis(50));
        assert_eq!(sticky.volumes().get(&101).map(|v| v.buy), Some(25));
        sticky.clear();
        assert!(sticky.volumes().is_empty());
    }
}
