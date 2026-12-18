//! Trade aggregation for the coordinator-owned series lifecycle.
#[cfg(test)]
use super::super::InstallProviderInstrument;
use super::super::realtime::enqueue_bar_transition;
use super::super::{
    BarPeriod, BarSeriesKey, FormingBar, LIVE_BUFFER_CAPACITY, LIVE_HANDOFF_HISTORY_BARS,
    MarketBar, MarketTrade, ProviderGeneration, VecDeque, calendar, clock,
};
use std::{sync::Arc, time::Instant};

#[derive(Clone, Copy, PartialEq, Eq)]
enum TradeHistoryMode {
    Covering,
    LiveOnly,
}

enum TradeHistoryBoundary {
    CoveredThrough(i64),
    OpaqueForming(i64),
}

pub(in crate::market_service) struct TradeModel {
    pub(in crate::market_service) clock: Arc<dyn clock::Clock>,
    pub(in crate::market_service) calendar: calendar::MarketCalendarService,
    pub(in crate::market_service) series: BarSeriesKey,
    pub(in crate::market_service) generation: ProviderGeneration,
    cadence: TradeLiveCadence,
    calendar_stamp: calendar::CalendarBarStamp,
    pub(in crate::market_service) price_scale: u8,
    pub(in crate::market_service) quantity_scale: u8,
    pub(in crate::market_service) bars: Vec<MarketBar>,
    pub(in crate::market_service) buffered: VecDeque<MarketTrade>,
    pub(in crate::market_service) pending_publications: VecDeque<MarketBar>,
    pub(in crate::market_service) connected: bool,
    pub(in crate::market_service) dirty: bool,
    /// The sequence of the period the provider caught open, when it caught one.
    ///
    /// Live trades revise an open period in place; they may never touch a period
    /// the provider has closed. Without this the two are indistinguishable, and
    /// the first trade of a freshly seeded chart was dropped rather than folded
    /// into the candle it belongs to.
    pub(in crate::market_service) forming_tail_sequence: Option<u64>,
    pub(in crate::market_service) live_session_generation: Option<u64>,
    pub(in crate::market_service) last_trade_sequence: Option<u64>,
    history_boundary: TradeHistoryBoundary,
    pub(in crate::market_service) repair: Option<super::super::HistoryRange>,
    pub(in crate::market_service) last_publication_at: Instant,
    pub(in crate::market_service) last_trade_at: Option<Instant>,
    /// Stall recoveries since the last trade; the watchdog waits longer after each.
    pub(in crate::market_service) quiet_stall_recoveries: u32,
    /// Covering history exhausted its retry budget, so the trade stream alone
    /// builds bars until a covering snapshot rejoins and clears this flag.
    history_mode: TradeHistoryMode,
}

enum TradeLiveCadence {
    Fixed { seconds: i64 },
    Tick { trades: u32, forming: u32 },
    Calendar { period: calendar::CalendarBarPeriod },
}

impl TradeModel {
    #[cfg(test)]
    pub(in crate::market_service) fn new(
        series: &BarSeriesKey,
        generation: ProviderGeneration,
        venue_id: &str,
    ) -> Option<Self> {
        Self::with_clock(
            series,
            generation,
            venue_id,
            std::sync::Arc::new(super::super::clock::SystemClock),
        )
    }

    #[cfg(test)]
    pub(in crate::market_service) fn with_clock(
        series: &BarSeriesKey,
        generation: ProviderGeneration,
        venue_id: &str,
        clock: std::sync::Arc<dyn super::super::clock::Clock>,
    ) -> Option<Self> {
        let mut calendar = super::super::calendar::MarketCalendarService::default();
        calendar.resolve(&InstallProviderInstrument {
            instrument_id: series.instrument_id.clone(),
            venue_id: venue_id.into(),
            ..Default::default()
        });
        Self::with_calendar(
            series,
            generation,
            clock,
            calendar,
            calendar::CalendarBarStamp::SessionOpen,
        )
    }

    pub(in crate::market_service) fn with_calendar(
        series: &BarSeriesKey,
        generation: ProviderGeneration,
        clock: std::sync::Arc<dyn super::super::clock::Clock>,
        calendar: super::super::calendar::MarketCalendarService,
        calendar_stamp: calendar::CalendarBarStamp,
    ) -> Option<Self> {
        use super::super::calendar::CalendarBarPeriod;
        let cadence = match series.period {
            BarPeriod::Tick { trades } => TradeLiveCadence::Tick {
                trades,
                forming: trades,
            },
            BarPeriod::Time { seconds } => TradeLiveCadence::Fixed {
                seconds: i64::from(seconds),
            },
            BarPeriod::Session { days } => TradeLiveCadence::Calendar {
                period: CalendarBarPeriod::Session(days),
            },
            BarPeriod::Week { weeks: 1 } => TradeLiveCadence::Calendar {
                period: CalendarBarPeriod::Week,
            },
            BarPeriod::Month { months: 1 } => TradeLiveCadence::Calendar {
                period: CalendarBarPeriod::Month,
            },
            BarPeriod::Week { .. } | BarPeriod::Month { .. } => return None,
        };
        if matches!(cadence, TradeLiveCadence::Calendar { .. })
            && calendar.source_kind(&series.instrument_id)
                == aeris_instruments::CalendarSourceKind::Unknown
        {
            return None;
        }
        Some(Self {
            last_publication_at: clock.monotonic(),
            clock,
            calendar,
            series: series.clone(),
            generation,
            cadence,
            calendar_stamp,
            price_scale: 0,
            quantity_scale: 0,
            bars: Vec::new(),
            buffered: VecDeque::with_capacity(LIVE_BUFFER_CAPACITY),
            pending_publications: VecDeque::with_capacity(LIVE_BUFFER_CAPACITY),
            connected: false,
            dirty: false,
            forming_tail_sequence: None,
            live_session_generation: None,
            last_trade_sequence: None,
            repair: None,
            history_boundary: TradeHistoryBoundary::CoveredThrough(i64::MIN),
            last_trade_at: None,
            quiet_stall_recoveries: 0,
            history_mode: TradeHistoryMode::Covering,
        })
    }

    pub(in crate::market_service) fn reset(&mut self, generation: ProviderGeneration) {
        self.repair = None;
        self.generation = generation;
        self.bars.clear();
        self.buffered.clear();
        self.pending_publications.clear();
        self.connected = false;
        self.dirty = false;
        self.forming_tail_sequence = None;
        self.live_session_generation = None;
        self.last_trade_sequence = None;
        self.history_boundary = TradeHistoryBoundary::CoveredThrough(i64::MIN);
        self.last_publication_at = self.clock.monotonic();
        self.last_trade_at = None;
        self.quiet_stall_recoveries = 0;
        self.mark_history_rejoined();
        if let TradeLiveCadence::Tick { trades, forming } = &mut self.cadence {
            *forming = *trades;
        }
    }

    pub(in crate::market_service) fn coverage(&self) -> Option<(i64, i64)> {
        Some((
            self.bars.first()?.exchange_timestamp_unix_nanos,
            self.bars.last()?.exchange_timestamp_unix_nanos,
        ))
    }

    pub(in crate::market_service) fn begin_history_reseed(&mut self) {
        self.pending_publications.clear();
        self.dirty = false;
    }

    pub(in crate::market_service) fn cancel_history_reseed(&mut self) -> Result<(), String> {
        self.replay_buffered()
    }

    pub(in crate::market_service) fn replay_buffered(&mut self) -> Result<(), String> {
        let mut buffered = std::mem::take(&mut self.buffered);
        while let Some(trade) = buffered.pop_front() {
            match self.apply_trade(&trade, false) {
                Ok(changed) => self.dirty |= changed,
                Err(error) => {
                    if self.has_opaque_forming() {
                        self.buffered.append(&mut buffered);
                    }
                    return Err(error);
                }
            }
        }
        Ok(())
    }

    /// Opens the live edge without covering history. The first trade anchors
    /// the first bar; a later covering snapshot reseeds and clears the flag.
    pub(in crate::market_service) fn seed_live_only(
        &mut self,
        price_scale: u8,
        quantity_scale: u8,
    ) -> Result<(), String> {
        self.pending_publications.clear();
        self.price_scale = price_scale;
        self.quantity_scale = quantity_scale;
        self.forming_tail_sequence = None;
        self.bars.clear();
        self.history_boundary = TradeHistoryBoundary::CoveredThrough(i64::MIN);
        self.live_session_generation = None;
        self.last_trade_sequence = None;
        self.last_publication_at = self.clock.monotonic();
        self.last_trade_at = None;
        self.repair = None;
        self.history_mode = TradeHistoryMode::LiveOnly;
        self.replay_buffered()
    }

    pub(super) fn forming_tick_trades(&self, sequence: u64) -> Option<u32> {
        let TradeLiveCadence::Tick { forming, .. } = self.cadence else {
            return None;
        };
        (self.forming_tail_sequence == Some(sequence)).then_some(forming)
    }

    /// Closes the history/live seam.
    ///
    /// `bars` are the periods the provider has closed and the engine has
    /// installed as canonical history. `forming` is the period it caught open,
    /// which is held here rather than in history and published as a tail. Every
    /// trade at or before `handoff_boundary_unix_nanos` is already inside what
    /// the provider returned, so replaying it would count it twice.
    pub(in crate::market_service) fn seed(
        &mut self,
        price_scale: u8,
        quantity_scale: u8,
        bars: &[MarketBar],
        forming: Option<FormingBar>,
        handoff_boundary_unix_nanos: Option<i64>,
    ) -> Result<(), String> {
        self.pending_publications.clear();
        // A tick bundle whose trade count is unknown cannot be resumed: the
        // cadence would not know when it closes, so it is treated as complete.
        let forming = forming.filter(|forming| {
            let countable =
                forming.trades.is_some() || !matches!(self.cadence, TradeLiveCadence::Tick { .. });
            countable
                && bars
                    .last()
                    .is_none_or(|last| last.source_sequence < forming.bar.source_sequence)
        });
        let start = bars.len().saturating_sub(LIVE_HANDOFF_HISTORY_BARS);
        let mut working = bars[start..].to_vec();
        if let Some(forming) = &forming {
            working.push(forming.bar);
        }
        let last_bar_boundary = working
            .last()
            .ok_or_else(|| "Trade-built live handoff requires history".to_string())?
            .exchange_timestamp_unix_nanos;
        self.price_scale = price_scale;
        self.quantity_scale = quantity_scale;
        self.forming_tail_sequence = forming.as_ref().map(|forming| forming.bar.source_sequence);
        self.bars = working;
        // The exact before-open cutoff declares a display-only forming sample.
        let boundary = handoff_boundary_unix_nanos.unwrap_or(last_bar_boundary);
        self.history_boundary = if matches!(self.cadence, TradeLiveCadence::Fixed { .. })
            && forming.is_some()
            && handoff_boundary_unix_nanos == Some(last_bar_boundary.saturating_sub(1))
        {
            TradeHistoryBoundary::OpaqueForming(boundary)
        } else {
            TradeHistoryBoundary::CoveredThrough(boundary.max(last_bar_boundary))
        };
        self.live_session_generation = None;
        self.last_trade_sequence = None;
        self.last_publication_at = self.clock.monotonic();
        self.last_trade_at = None;
        if let TradeLiveCadence::Tick {
            trades,
            forming: open,
        } = &mut self.cadence
        {
            *open = forming
                .as_ref()
                .and_then(|forming| forming.trades)
                .unwrap_or(*trades);
        }
        // The open period has to reach the consumer even if no trade arrives
        // next: it is the candle the chart opens on.
        if let Some(forming) = forming.as_ref() {
            enqueue_bar_transition(
                &mut self.pending_publications,
                forming.bar,
                "Trade-built live publication buffer overflowed",
            )?;
        }
        self.dirty = !self.pending_publications.is_empty();
        self.replay_buffered()
    }

    pub(in crate::market_service) fn take_publication(&mut self) -> Option<Vec<MarketBar>> {
        if !self.connected {
            return None;
        }
        self.drain_publication()
    }

    pub(in crate::market_service) fn drain_publication(&mut self) -> Option<Vec<MarketBar>> {
        if !self.dirty {
            return None;
        }
        self.dirty = false;
        let tails = self.pending_publications.drain(..).collect::<Vec<_>>();
        (!tails.is_empty()).then_some(tails)
    }

    pub(in crate::market_service) fn accept_trade(
        &mut self,
        trade: &MarketTrade,
    ) -> Result<(), String> {
        self.last_trade_at = Some(self.clock.monotonic());
        self.quiet_stall_recoveries = 0;
        if self.apply_trade(trade, true)? {
            self.dirty = true;
        }
        Ok(())
    }

    pub(in crate::market_service) fn buffer_trade(
        &mut self,
        trade: &MarketTrade,
    ) -> Result<(), &'static str> {
        if self.buffered.len() == LIVE_BUFFER_CAPACITY {
            self.buffered.clear();
            self.buffered.push_back(trade.clone());
            return Err("Trade-built history/live buffer overflowed");
        }
        self.quiet_stall_recoveries = 0;
        self.buffered.push_back(trade.clone());
        Ok(())
    }

    fn stamped_bar_bucket(
        &self,
        open_nanos: i64,
        period: calendar::CalendarBarPeriod,
    ) -> Option<i64> {
        self.calendar.stamped_bar_bucket(
            &self.series.instrument_id,
            open_nanos.div_euclid(1_000_000),
            period,
            self.calendar_stamp,
        )
    }

    fn calendar_bar_open(&self, exchange_nanos: i64, period: calendar::CalendarBarPeriod) -> i64 {
        self.calendar
            .bar_open_stamp(
                &self.series.instrument_id,
                exchange_nanos.div_euclid(1_000_000),
                period,
                self.calendar_stamp,
            )
            .saturating_mul(1_000_000)
    }

    pub(in crate::market_service) fn has_opaque_forming(&self) -> bool {
        matches!(
            self.history_boundary,
            TradeHistoryBoundary::OpaqueForming(_)
        )
    }

    pub(in crate::market_service) fn is_live_only(&self) -> bool {
        self.history_mode == TradeHistoryMode::LiveOnly
    }

    pub(in crate::market_service) fn mark_history_rejoined(&mut self) {
        self.history_mode = TradeHistoryMode::Covering;
    }

    // The inclusive history fence also covers empty buckets. Never infer it
    // from the newest live bar, which may be separated by a trading break.
    fn reconciled_through_bucket(&self) -> i64 {
        let (TradeHistoryBoundary::CoveredThrough(at) | TradeHistoryBoundary::OpaqueForming(at)) =
            self.history_boundary;
        at
    }

    fn skipped_open_bucket(&self, at: i64, last: MarketBar, seconds: i64, live: bool) -> bool {
        use aeris_instruments::SessionPhase;
        if !live || self.series.provider_id != "rithmic" || self.is_live_only() {
            return false;
        }
        let width = seconds * 1_000_000_000;
        let mut missing = self
            .calendar
            .intraday_bucket(
                &self.series.instrument_id,
                last.exchange_timestamp_unix_nanos,
                width,
            )
            .1
            .max(self.reconciled_through_bucket().saturating_add(1));
        while missing < at {
            let ms = missing.div_euclid(1_000_000);
            if matches!(
                self.calendar.phase(&self.series.instrument_id, ms),
                SessionPhase::Open | SessionPhase::AlwaysOpen | SessionPhase::Extended
            ) {
                return true;
            }
            let Some((next, _)) = self
                .calendar
                .next_transition(&self.series.instrument_id, ms)
            else {
                break;
            };
            if next <= ms {
                break;
            }
            missing = next.saturating_mul(1_000_000);
        }
        false
    }

    pub(in crate::market_service) fn supports_repair(&self) -> bool {
        self.series.provider_id == "rithmic"
            && matches!(self.cadence, TradeLiveCadence::Fixed { .. })
            && !self.is_live_only()
    }

    pub(super) fn plan_repair(&mut self) {
        if !self.supports_repair() {
            return;
        }
        let Some(last) = self.bars.last() else { return };
        let start = last.exchange_timestamp_unix_nanos;
        let latest = self
            .buffered
            .back()
            .and_then(|t| t.metadata.timestamps.history_clock_unix_nanos())
            .or_else(|| self.clock.wall_nanos())
            .unwrap_or(start);
        let end = if self.repair.is_some() {
            latest.max(self.clock.wall_nanos().unwrap_or(latest))
        } else {
            latest
        };
        if end > start {
            self.repair = Some(super::super::HistoryRange {
                start_unix_nanos: start,
                end_unix_nanos: end,
            });
        }
    }

    fn fixed_trade_bar(
        &mut self,
        last: MarketBar,
        trade: &MarketTrade,
        exchange_nanos: i64,
        seconds: i64,
        live: bool,
    ) -> Result<Option<MarketBar>, &'static str> {
        let width = seconds * 1_000_000_000;
        if exchange_nanos < last.exchange_timestamp_unix_nanos {
            return Ok(None);
        }
        let start = if self.series.provider_id == "rithmic"
            && seconds < 86_400
            && self.calendar.source_kind(&self.series.instrument_id)
                != aeris_instruments::CalendarSourceKind::Unknown
        {
            self.calendar
                .intraday_bucket(&self.series.instrument_id, exchange_nanos, width)
                .0
        } else {
            exchange_nanos - (exchange_nanos - last.exchange_timestamp_unix_nanos).rem_euclid(width)
        };
        if start < last.exchange_timestamp_unix_nanos {
            return Ok(None);
        }
        if start == last.exchange_timestamp_unix_nanos {
            // A period the provider closed is never revised by a live
            // trade; the period it caught open always is.
            if self.last_trade_sequence.is_none()
                && self.forming_tail_sequence != Some(last.source_sequence)
            {
                return Ok(None);
            }
            updated_trade_bar(last, trade).map(Some)
        } else {
            if self.skipped_open_bucket(start, last, seconds, live) {
                self.buffer_trade(trade)?;
                return Err("Trade skipped an active session bucket");
            }
            started_trade_bar(last, trade, start).map(Some)
        }
    }

    fn calendar_trade_bar(
        &self,
        last: MarketBar,
        trade: &MarketTrade,
        exchange_nanos: i64,
        period: calendar::CalendarBarPeriod,
    ) -> Result<Option<MarketBar>, &'static str> {
        let last_bucket = self.stamped_bar_bucket(last.exchange_timestamp_unix_nanos, period);
        let trade_bucket = self.calendar.bar_bucket(
            &self.series.instrument_id,
            exchange_nanos.div_euclid(1_000_000),
            period,
        );
        let Some(trade_bucket) = trade_bucket else {
            return Ok(None);
        };
        if let Some(last_bucket) = last_bucket
            && trade_bucket < last_bucket
        {
            return Ok(None);
        }
        if last_bucket == Some(trade_bucket) {
            updated_trade_bar(last, trade).map(Some)
        } else {
            let next_open = self.calendar_bar_open(exchange_nanos, period);
            if next_open <= last.exchange_timestamp_unix_nanos {
                return Ok(None);
            }
            started_trade_bar(last, trade, next_open).map(Some)
        }
    }
    fn apply_trade(&mut self, trade: &MarketTrade, live: bool) -> Result<bool, String> {
        trade.validate().map_err(|error| error.to_string())?;
        let Some(exchange_nanos) = self.eligible_trade_timestamp(trade)? else {
            return Ok(false);
        };
        let Some(last) = self.bars.last().copied() else {
            return self.start_live_only_bar(trade, exchange_nanos);
        };
        if self.has_opaque_forming() {
            // Keep displaying the native sample, but don't add any uncertain
            // prints to its possibly overlapping volume. Once it closes,
            // covering history settles it and the buffered next bucket.
            if exchange_nanos < last.exchange_timestamp_unix_nanos {
                return Ok(false);
            }
            self.buffer_trade(trade)?;
            if self.series.period.duration_nanos().is_some_and(|width| {
                exchange_nanos >= last.exchange_timestamp_unix_nanos.saturating_add(width)
            }) {
                return Err("Native forming sample needs a covering close".into());
            }
            return Ok(false);
        }
        let next = match self.cadence {
            TradeLiveCadence::Fixed { seconds } => {
                let Some(bar) = self.fixed_trade_bar(last, trade, exchange_nanos, seconds, live)?
                else {
                    return Ok(false);
                };
                bar
            }
            TradeLiveCadence::Tick {
                trades,
                ref mut forming,
            } => {
                if *forming >= trades {
                    *forming = 1;
                    started_trade_bar(last, trade, exchange_nanos)?
                } else {
                    *forming = forming.saturating_add(1);
                    updated_trade_bar(last, trade)?
                }
            }
            TradeLiveCadence::Calendar { period } => {
                let Some(bar) = self.calendar_trade_bar(last, trade, exchange_nanos, period)?
                else {
                    return Ok(false);
                };
                bar
            }
        };
        self.commit_trade_bar(last, next, trade)?;
        Ok(true)
    }

    fn eligible_trade_timestamp(&self, trade: &MarketTrade) -> Result<Option<i64>, &'static str> {
        if trade.metadata.provider_id != self.series.provider_id
            || trade.metadata.instrument_id != self.series.instrument_id
            || trade.metadata.entitlement_id != self.series.entitlement_id
        {
            return Ok(None);
        }
        if let Some(session_generation) = self.live_session_generation
            && session_generation != trade.metadata.session_generation
        {
            return Err("Trade-built live session generation changed");
        }
        if self
            .last_trade_sequence
            .is_some_and(|sequence| trade.metadata.source_sequence <= sequence)
        {
            return Ok(None);
        }
        // Bars are stamped on the history clock, so live trades bucket on it too.
        let exchange_nanos = trade
            .metadata
            .timestamps
            .history_clock_unix_nanos()
            .ok_or("Trade-built live trade has no history-clock timestamp")?;
        // An ingestion ordinal can advance while exchange-clock order moves
        // backward. Keep the history fence after the first live print for
        // fixed periods, where the seed accounts for whole clock ranges.
        let time_fence = matches!(self.cadence, TradeLiveCadence::Fixed { .. });
        let boundary = match self.history_boundary {
            TradeHistoryBoundary::CoveredThrough(boundary)
            | TradeHistoryBoundary::OpaqueForming(boundary) => boundary,
        };
        if (time_fence || self.last_trade_sequence.is_none()) && exchange_nanos <= boundary {
            return Ok(None);
        }
        Ok(Some(exchange_nanos))
    }

    /// Anchors the first bar of a live-only series; every later bar follows
    /// the normal cadence transition from it.
    fn start_live_only_bar(
        &mut self,
        trade: &MarketTrade,
        exchange_nanos: i64,
    ) -> Result<bool, String> {
        if !self.is_live_only() {
            return Err("Trade-built live handoff has no history".to_string());
        }
        let open_nanos = match self.cadence {
            TradeLiveCadence::Fixed { seconds } => {
                let width = seconds * 1_000_000_000;
                if self.series.provider_id == "rithmic" && seconds < 86_400 {
                    self.calendar
                        .intraday_bucket(&self.series.instrument_id, exchange_nanos, width)
                        .0
                } else {
                    exchange_nanos
                        .div_euclid(width)
                        .checked_mul(width)
                        .ok_or("Trade-built live timestamp overflowed")?
                }
            }
            TradeLiveCadence::Tick {
                ref mut forming, ..
            } => {
                *forming = 1;
                exchange_nanos
            }
            TradeLiveCadence::Calendar { period } => {
                if self
                    .calendar
                    .bar_bucket(
                        &self.series.instrument_id,
                        exchange_nanos.div_euclid(1_000_000),
                        period,
                    )
                    .is_none()
                {
                    return Ok(false);
                }
                self.calendar_bar_open(exchange_nanos, period)
            }
        };
        let bar = MarketBar {
            source_sequence: 1,
            exchange_timestamp_seconds: open_nanos.div_euclid(1_000_000_000),
            exchange_timestamp_unix_nanos: open_nanos,
            open: trade.price,
            high: trade.price,
            low: trade.price,
            close: trade.price,
            volume: trade.quantity,
        };
        bar.validate().map_err(|error| error.to_string())?;
        self.bars.push(bar);
        self.forming_tail_sequence = Some(bar.source_sequence);
        self.live_session_generation = Some(trade.metadata.session_generation);
        self.last_trade_sequence = Some(trade.metadata.source_sequence);
        enqueue_bar_transition(
            &mut self.pending_publications,
            bar,
            "Trade-built live publication buffer overflowed",
        )?;
        self.dirty = true;
        Ok(true)
    }

    fn commit_trade_bar(
        &mut self,
        last: MarketBar,
        next: MarketBar,
        trade: &MarketTrade,
    ) -> Result<(), String> {
        if next.source_sequence == last.source_sequence {
            if let Some(forming) = self.bars.last_mut() {
                *forming = next;
            }
        } else {
            self.bars.push(next);
            if self.bars.len() > LIVE_HANDOFF_HISTORY_BARS {
                let excess = self.bars.len() - LIVE_HANDOFF_HISTORY_BARS;
                self.bars.drain(..excess);
            }
        }
        self.forming_tail_sequence = Some(next.source_sequence);
        self.live_session_generation = Some(trade.metadata.session_generation);
        self.last_trade_sequence = Some(trade.metadata.source_sequence);
        enqueue_bar_transition(
            &mut self.pending_publications,
            next,
            "Trade-built live publication buffer overflowed",
        )?;
        self.dirty = true;
        Ok(())
    }
}

fn updated_trade_bar(mut bar: MarketBar, trade: &MarketTrade) -> Result<MarketBar, &'static str> {
    bar.high = bar.high.max(trade.price);
    bar.low = bar.low.min(trade.price);
    bar.close = trade.price;
    bar.volume = bar
        .volume
        .checked_add(trade.quantity)
        .ok_or("Trade-built live volume overflowed")?;
    Ok(bar)
}

fn started_trade_bar(
    completed: MarketBar,
    trade: &MarketTrade,
    exchange_timestamp_unix_nanos: i64,
) -> Result<MarketBar, &'static str> {
    Ok(MarketBar {
        source_sequence: completed
            .source_sequence
            .checked_add(1)
            .ok_or("Trade-built live sequence overflowed")?,
        exchange_timestamp_seconds: exchange_timestamp_unix_nanos.div_euclid(1_000_000_000),
        exchange_timestamp_unix_nanos,
        open: trade.price,
        high: trade.price,
        low: trade.price,
        close: trade.price,
        volume: trade.quantity,
    })
}
