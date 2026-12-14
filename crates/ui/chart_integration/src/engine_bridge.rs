//! Aeris Charts engine installation and fixed-point conversion helpers.

use crate::bridge::MergedChartData;
use crate::feed::{ProvenancedMarketBar, ReplaySnapshot};
use crate::view::ChartType;
use aeris_charts_engine::{ChartEngine, ChartLanguage, PriceScaleTarget, SeriesKind};
use aeris_localization::{Language, chart_ui, tr};
use num_traits::ToPrimitive;
use std::num::NonZeroUsize;

const DEFAULT_CHART_DATA_QUEUE_CAPACITY: usize = 64;
const TIME_PROJECTION_POINTS: usize = 512;

fn apply_time_projection(engine: &mut ChartEngine, replay: &ReplaySnapshot) {
    let definition = replay.bar_definition();
    let cadence = (definition.interval_seconds > 0
        && definition.trades_per_bar.is_none()
        && definition.calendar_months.is_none())
    .then_some(i64::from(definition.interval_seconds));
    engine.set_past_time_projection(cadence, TIME_PROJECTION_POINTS);
    engine.set_future_time_projection(cadence, TIME_PROJECTION_POINTS);
}

#[derive(Clone, Debug, Default)]
pub(crate) struct ProductPriceBars {
    times: Vec<f64>,
    open: Vec<f64>,
    high: Vec<f64>,
    low: Vec<f64>,
    close: Vec<f64>,
}

impl ProductPriceBars {
    /// Project exchange time onto the current bar series, preserving fractional
    /// placement rather than snapping to a candle on a timeframe change.
    pub(crate) fn logical_at_time(&self, time: f64) -> Option<f64> {
        if !time.is_finite() {
            return None;
        }
        if self.times.len() == 1 && self.times[0].to_bits() == time.to_bits() {
            return Some(0.0);
        }
        if self.times.len() < 2 {
            return None;
        }
        let segment = self
            .times
            .partition_point(|&bar_time| bar_time <= time)
            .saturating_sub(1)
            .min(self.times.len() - 2);
        let start = self.times[segment];
        let span = self.times[segment + 1] - start;
        if !span.is_finite() || span <= 0.0 {
            return None;
        }
        let logical = (time - start) / span + segment.to_f64()?;
        logical.is_finite().then_some(logical)
    }

    fn is_empty(&self) -> bool {
        self.times.is_empty()
    }

    /// Open time (UTC seconds) of the newest price bar.
    pub(crate) fn last_time(&self) -> Option<f64> {
        self.times.last().copied()
    }

    /// Lowest low and highest high of the bars opening in `[start, end)` UTC seconds.
    pub(crate) fn price_range(&self, start: f64, end: f64) -> Option<(f64, f64)> {
        let first = self.times.partition_point(|&time| time < start);
        let last = self.times.partition_point(|&time| time < end);
        self.low[first..last]
            .iter()
            .zip(&self.high[first..last])
            .filter(|(low, high)| low.is_finite() && high.is_finite())
            .fold(None, |range, (&low, &high)| {
                Some(range.map_or((low, high), |(lowest, highest): (f64, f64)| {
                    (lowest.min(low), highest.max(high))
                }))
            })
    }

    fn replace(
        &mut self,
        times: Vec<f64>,
        open: Vec<f64>,
        high: Vec<f64>,
        low: Vec<f64>,
        close: Vec<f64>,
    ) {
        self.times = times;
        self.open = open;
        self.high = high;
        self.low = low;
        self.close = close;
    }

    fn update_bar(&mut self, time: f64, ohlc: [f64; 4]) {
        let time_bits = time.to_bits();
        if let Some(&last) = self.times.last() {
            let last_bits = last.to_bits();
            if last_bits == time_bits {
                let last_index = self.times.len() - 1;
                self.open[last_index] = ohlc[0];
                self.high[last_index] = ohlc[1];
                self.low[last_index] = ohlc[2];
                self.close[last_index] = ohlc[3];
                return;
            }
            if last_bits < time_bits {
                self.times.push(time);
                self.open.push(ohlc[0]);
                self.high.push(ohlc[1]);
                self.low.push(ohlc[2]);
                self.close.push(ohlc[3]);
                return;
            }
        }
        let index = self
            .times
            .partition_point(|&existing| existing.to_bits() < time_bits);
        if index < self.times.len() && self.times[index].to_bits() == time_bits {
            self.open[index] = ohlc[0];
            self.high[index] = ohlc[1];
            self.low[index] = ohlc[2];
            self.close[index] = ohlc[3];
        } else {
            self.times.insert(index, time);
            self.open.insert(index, ohlc[0]);
            self.high.insert(index, ohlc[1]);
            self.low.insert(index, ohlc[2]);
            self.close.insert(index, ohlc[3]);
        }
    }

    /// Open time (UTC seconds) of the oldest price bar.
    pub(crate) fn first_time(&self) -> Option<f64> {
        self.times.first().copied()
    }

    /// Bars opening from `from` through `through` (UTC seconds, both inclusive), each with
    /// the next bar's open as its end; the newest bar has no known end.
    pub(crate) fn bars_between(
        &self,
        from: f64,
        through: f64,
    ) -> impl Iterator<Item = (f64, Option<f64>, [f64; 4])> + '_ {
        let start = self.times.partition_point(|&time| time < from);
        let end = self.times.partition_point(|&time| time <= through);
        (start..end.max(start)).map(|index| {
            (
                self.times[index],
                self.times.get(index + 1).copied(),
                [
                    self.open[index],
                    self.high[index],
                    self.low[index],
                    self.close[index],
                ],
            )
        })
    }
}

pub(crate) fn chart_data_queue_capacity() -> NonZeroUsize {
    NonZeroUsize::new(DEFAULT_CHART_DATA_QUEUE_CAPACITY).unwrap_or(NonZeroUsize::MIN)
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct ReplayDivisors {
    pub(crate) price: f64,
    quantity: f64,
}

impl ReplayDivisors {
    pub(crate) const UNIT: Self = Self {
        price: 1.0,
        quantity: 1.0,
    };

    pub(crate) fn from_snapshot(replay: &ReplaySnapshot) -> Self {
        let precision = &replay.instrument().precision;
        Self {
            price: 10_f64.powi(i32::from(precision.price_scale())),
            quantity: 10_f64.powi(i32::from(precision.quantity_scale())),
        }
    }
}

/// Presentation precision, not a price tick or a change to fixed-point storage.
/// Keep at least two places where the storage scale permits it, and never hide
/// a significant decimal in the displayed OHLC data.
pub(crate) fn price_display_precision(values: impl IntoIterator<Item = i64>, scale: u8) -> u8 {
    values
        .into_iter()
        .fold(scale.min(2), |precision, mut value| {
            let mut places = scale;
            while places > 0 && value % 10 == 0 {
                value /= 10;
                places -= 1;
            }
            precision.max(places)
        })
}

pub(crate) fn replay_display_precision(replay: &ReplaySnapshot) -> u8 {
    if let Some(increment) = replay.instrument().price_increment
        && increment > 0
    {
        return increment_display_precision(increment, replay.instrument().precision.price_scale());
    }
    price_display_precision(
        replay.bars().iter().flat_map(|item| {
            let bar = item.value();
            [bar.open, bar.high, bar.low, bar.close]
        }),
        replay.instrument().precision.price_scale(),
    )
}

fn increment_display_precision(increment: i64, scale: u8) -> u8 {
    let mut value = increment;
    let mut places = scale;
    while places > 0 && value % 10 == 0 {
        value /= 10;
        places -= 1;
    }
    places
}

const fn chart_language(language: Language) -> ChartLanguage {
    match language {
        Language::English => ChartLanguage::English,
        Language::German => ChartLanguage::German,
        Language::Spanish => ChartLanguage::Spanish,
        Language::French => ChartLanguage::French,
        Language::Portuguese => ChartLanguage::Portuguese,
        Language::Russian => ChartLanguage::Russian,
        Language::Hindi => ChartLanguage::Hindi,
        Language::ChineseSimplified => ChartLanguage::ChineseSimplified,
        Language::Japanese => ChartLanguage::Japanese,
        Language::Korean => ChartLanguage::Korean,
    }
}

/// Brings the engine's built-in text to the process display language. The volume series title
/// is host-set, so it is re-titled here; the engine re-titles the series it named itself.
pub(crate) fn sync_chart_language(engine: &mut ChartEngine, volume_series: u32) {
    let language = chart_language(aeris_localization::language());
    if engine.language() == language {
        return;
    }
    engine.set_language(language);
    if let Some(series) = engine
        .series
        .iter_mut()
        .find(|series| series.id == volume_series && !series.removed)
    {
        series.title = tr!(chart_ui::INDICATOR_VOLUME).to_string();
    }
}

/// The never-drawn product series every chart allocates: the volume weights, and the product's
/// OHLC bars, which stay complete while the shown price series is whitespace (a footprint), so
/// the volume columns built from them keep each bar's candle direction.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ProductSeries {
    pub(crate) volume: u32,
    pub(crate) price_bars: u32,
}

pub(crate) fn install_product_series(engine: &mut ChartEngine) -> ProductSeries {
    let volume = install_volume_series(engine);
    let price_bars = engine.add_series(SeriesKind::Candlestick);
    if let Some(series) = engine
        .series
        .iter_mut()
        .find(|series| series.id == price_bars && !series.removed)
    {
        series.visible = false;
    } else {
        debug_assert!(false, "new Aeris Charts series identity must resolve");
    }
    engine.set_series_price_scale(price_bars, PriceScaleTarget::Overlay);
    // Profile drawings without an order-flow tape read the product bars and their volume.
    let registered = engine.set_series_volume_source(price_bars, Some(volume));
    debug_assert!(
        registered,
        "the product bars and volume are a valid volume source"
    );
    ProductSeries { volume, price_bars }
}

fn install_volume_series(engine: &mut ChartEngine) -> u32 {
    let id = engine.add_series(SeriesKind::Histogram);
    if let Some(series) = engine
        .series
        .iter_mut()
        .find(|series| series.id == id && !series.removed)
    {
        series.visible = false;
        series.histogram_updown = true;
        series.title = tr!(chart_ui::INDICATOR_VOLUME).to_string();
        series.title_visible = true;
    } else {
        debug_assert!(false, "new Aeris Charts series identity must resolve");
    }
    engine.set_series_price_scale(id, PriceScaleTarget::Overlay);
    engine.set_price_scale_margins_for(0, PriceScaleTarget::Overlay, 0.8, 0.0);
    let applied = engine.series_apply_price_format_json(id, r#"{"type":"volume"}"#);
    debug_assert!(applied);
    id
}

/// How the primary price series (Series 0) presents product OHLC bars: its chart type and
/// whether an active footprint replaces Series 0 with whitespace while keeping OHLC in
/// `ProductSeries::price_bars`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct PrimaryPricePresentation {
    pub(crate) chart_type: ChartType,
    pub(crate) whitespace_primary: bool,
}

pub(crate) fn apply_merged_chart_data(
    engine: &mut ChartEngine,
    product_series: ProductSeries,
    divisors: &mut ReplayDivisors,
    presentation: PrimaryPricePresentation,
    product_bars: &mut ProductPriceBars,
    update: &MergedChartData,
) {
    if let Some(snapshot) = update.snapshot() {
        *divisors = ReplayDivisors::from_snapshot(snapshot);
        install_replay_with_deltas(
            engine,
            product_series,
            snapshot,
            update.accepted_deltas(),
            presentation,
            product_bars,
        );
        return;
    }

    let rows = update
        .accepted_deltas()
        .iter()
        .map(|item| {
            let bar = *item.value();
            let time = item
                .provenance()
                .exchange_timestamp_unix_nanos
                .to_f64()
                .unwrap_or_default()
                / 1_000_000_000.0;
            (
                time,
                [
                    fixed_price(bar.open, divisors.price),
                    fixed_price(bar.high, divisors.price),
                    fixed_price(bar.low, divisors.price),
                    fixed_price(bar.close, divisors.price),
                ],
                volume_row(bar.volume, divisors.quantity, time),
            )
        })
        .collect::<Vec<_>>();
    for (time, ohlc, _) in &rows {
        product_bars.update_bar(*time, *ohlc);
    }
    let accepted = engine.update_series_bars(
        0,
        rows.iter().map(|(time, ohlc, _)| {
            (
                *time,
                if presentation.whitespace_primary {
                    [f64::NAN; 4]
                } else {
                    *ohlc
                },
            )
        }),
    );
    debug_assert_eq!(accepted, update.accepted_deltas().len());
    let accepted_bars = engine.update_series_bars(
        product_series.price_bars,
        rows.iter().map(|(time, ohlc, _)| (*time, *ohlc)),
    );
    debug_assert_eq!(accepted_bars, update.accepted_deltas().len());
    let accepted_volume = engine.update_series_bars(
        product_series.volume,
        rows.into_iter().map(|(_, _, volume)| volume),
    );
    debug_assert_eq!(accepted_volume, update.accepted_deltas().len());
}

pub(crate) fn install_replay(
    engine: &mut ChartEngine,
    product_series: ProductSeries,
    replay: &ReplaySnapshot,
    presentation: PrimaryPricePresentation,
    product_bars: &mut ProductPriceBars,
) {
    install_replay_with_deltas(
        engine,
        product_series,
        replay,
        &[],
        presentation,
        product_bars,
    );
}

pub(crate) fn install_product_price_series(
    engine: &mut ChartEngine,
    presentation: PrimaryPricePresentation,
    product_bars: &ProductPriceBars,
) {
    apply_product_series_kind(engine, presentation.chart_type);
    if product_bars.is_empty() {
        return;
    }
    if presentation.whitespace_primary {
        let whitespace = vec![f64::NAN; product_bars.times.len()];
        let _ = engine.set_series_data(
            0,
            &product_bars.times,
            &whitespace,
            &whitespace,
            &whitespace,
            &whitespace,
        );
        return;
    }
    let _ = engine.set_series_data(
        0,
        &product_bars.times,
        &product_bars.open,
        &product_bars.high,
        &product_bars.low,
        &product_bars.close,
    );
}

pub(crate) fn apply_product_series_kind(engine: &mut ChartEngine, chart_type: ChartType) {
    engine.convert_series_kind(0, chart_type.series_kind());
    engine.set_candle_body(0, chart_type.candle_body());
    apply_product_series_style(engine, chart_type);
}

/// The per-series presentation flags a chart type selects on the price series: point markers
/// and the engine's Heikin Ashi projection. A style reset clears both, so it reapplies them.
pub(crate) fn apply_product_series_style(engine: &mut ChartEngine, chart_type: ChartType) {
    let primary = engine
        .series
        .iter_mut()
        .find(|series| series.id == 0 && !series.removed);
    match primary {
        Some(series) => {
            series.point_markers = chart_type == ChartType::LineWithMarkers;
            series.heikin_ashi = chart_type.heikin_ashi();
        }
        None => panic!("the product price series must exist when applying its chart type"),
    }
}

pub(crate) fn install_replay_with_deltas(
    engine: &mut ChartEngine,
    product_series: ProductSeries,
    replay: &ReplaySnapshot,
    deltas: &[ProvenancedMarketBar],
    presentation: PrimaryPricePresentation,
    product_bars: &mut ProductPriceBars,
) {
    let item_count = replay.bars().len().saturating_add(deltas.len());
    let mut times = Vec::with_capacity(item_count);
    let mut open = Vec::with_capacity(item_count);
    let mut high = Vec::with_capacity(item_count);
    let mut low = Vec::with_capacity(item_count);
    let mut close = Vec::with_capacity(item_count);
    let mut volume = Vec::with_capacity(item_count);
    let ReplayDivisors {
        price: price_divisor,
        quantity: quantity_divisor,
    } = ReplayDivisors::from_snapshot(replay);

    for item in replay.bars().iter().chain(deltas) {
        let bar = *item.value();
        times.push(
            item.provenance()
                .exchange_timestamp_unix_nanos
                .to_f64()
                .unwrap_or_default()
                / 1_000_000_000.0,
        );
        open.push(fixed_price(bar.open, price_divisor));
        high.push(fixed_price(bar.high, price_divisor));
        low.push(fixed_price(bar.low, price_divisor));
        close.push(fixed_price(bar.close, price_divisor));
        volume.push(fixed_value(bar.volume, quantity_divisor));
    }

    product_bars.replace(times, open, high, low, close);
    apply_time_projection(engine, replay);
    install_product_price_series(engine, presentation, product_bars);
    apply_price_series_chrome(engine, replay.instrument().symbol.as_str());
    let installed_bars = engine.set_series_data(
        product_series.price_bars,
        &product_bars.times,
        &product_bars.open,
        &product_bars.high,
        &product_bars.low,
        &product_bars.close,
    );
    debug_assert!(installed_bars.is_ok());
    let _ = engine.set_series_data(
        product_series.volume,
        &product_bars.times,
        &volume,
        &volume,
        &volume,
        &volume,
    );
}

fn apply_price_series_chrome(engine: &mut ChartEngine, title: &str) {
    let Some(series) = engine
        .series
        .iter_mut()
        .find(|series| series.id == 0 && !series.removed)
    else {
        debug_assert!(false, "product-owned price series identity must resolve");
        return;
    };
    if series.title != title {
        series.title = title.to_string();
    }
}

pub(crate) fn replay_legend_title(replay: &ReplaySnapshot, provider_name: Option<&str>) -> String {
    let instrument = replay.instrument();
    format!(
        "{} · {} · {}",
        instrument.symbol,
        replay_timeframe_label(replay),
        provider_name.unwrap_or(&instrument.venue_id)
    )
}

fn replay_timeframe_label(replay: &ReplaySnapshot) -> String {
    let definition = replay.bar_definition();
    if let Some(trades) = definition.trades_per_bar {
        return format!("{trades}t");
    }
    if let Some(months) = definition.calendar_months {
        return format!("{months}M");
    }
    let seconds = definition.interval_seconds;
    if seconds.is_multiple_of(86_400) {
        format!("{}D", seconds / 86_400)
    } else if seconds.is_multiple_of(3_600) {
        format!("{}h", seconds / 3_600)
    } else if seconds.is_multiple_of(60) {
        format!("{}m", seconds / 60)
    } else {
        format!("{seconds}s")
    }
}

fn volume_row(volume: i64, divisor: f64, time: f64) -> (f64, [f64; 4]) {
    let volume = fixed_value(volume, divisor);
    (time, [volume; 4])
}

pub(crate) fn fixed_price(value: i64, divisor: f64) -> f64 {
    fixed_value(value, divisor)
}

fn fixed_value(value: i64, divisor: f64) -> f64 {
    value.to_f64().unwrap_or_default() / divisor
}

#[cfg(test)]
mod tests {
    use super::{
        ProductPriceBars, chart_language, fixed_value, increment_display_precision,
        price_display_precision,
    };

    #[test]
    fn every_display_language_reaches_the_chart_as_itself() {
        for language in aeris_localization::Language::ALL {
            assert_eq!(chart_language(language).code(), language.code());
        }
    }

    #[test]
    fn exchange_time_projects_onto_any_bar_interval() {
        let minute = ProductPriceBars {
            times: vec![0.0, 60.0, 120.0, 180.0, 240.0, 300.0],
            ..ProductPriceBars::default()
        };
        let five_minute = ProductPriceBars {
            times: vec![0.0, 300.0, 600.0],
            ..ProductPriceBars::default()
        };
        assert_eq!(five_minute.logical_at_time(150.0), Some(0.5));
        assert_eq!(minute.logical_at_time(150.0), Some(2.5));
        assert_eq!(five_minute.logical_at_time(900.0), Some(3.0));
    }

    #[test]
    fn display_precision_removes_padding_without_hiding_significant_digits() {
        assert_eq!(price_display_precision([7_978_500_000_000], 8), 2);
        assert_eq!(price_display_precision([12_345, 0], 8), 8);
        assert_eq!(price_display_precision([12_340_000], 8), 4);
        assert_eq!(price_display_precision([-12_340_000], 8), 4);
        assert_eq!(price_display_precision([123], 0), 0);
        assert_eq!(price_display_precision([123], 2), 2);
        assert_eq!(
            price_display_precision([7_978_500_000_000, 7_978_500_000_001], 8),
            8
        );
    }

    #[test]
    fn increment_precision_overrides_subpenny_bar_values() {
        assert_eq!(increment_display_precision(1_000_000, 8), 2);
        assert_eq!(increment_display_precision(25_000_000, 8), 2);
        assert_eq!(increment_display_precision(1, 8), 8);
        assert_eq!(price_display_precision([33_105_250_000], 8), 4);
    }

    #[test]
    fn fixed_point_volume_uses_quantity_precision() {
        assert!((fixed_value(125_000_000, 100_000_000.0) - 1.25).abs() < f64::EPSILON);
    }

    #[test]
    fn update_bar_handles_tail_replace_append_and_out_of_order_insert() {
        let mut bars = ProductPriceBars::default();
        bars.update_bar(120.0, [10.0, 12.0, 9.0, 11.0]);
        bars.update_bar(180.0, [11.0, 14.0, 10.0, 13.0]);
        // O(1) tail replace
        bars.update_bar(180.0, [11.0, 15.0, 10.0, 14.5]);
        // O(1) tail append
        bars.update_bar(240.0, [14.5, 16.0, 14.0, 15.5]);
        // Binary search insert at head and middle, plus middle replace
        bars.update_bar(60.0, [8.0, 10.0, 7.5, 9.5]);
        bars.update_bar(150.0, [10.5, 11.5, 10.0, 11.0]);
        bars.update_bar(150.0, [10.5, 12.5, 10.0, 12.0]);

        assert_eq!(bars.times, vec![60.0, 120.0, 150.0, 180.0, 240.0]);
        assert_eq!(bars.close, vec![9.5, 11.0, 12.0, 14.5, 15.5]);
        assert_eq!(bars.high, vec![10.0, 12.0, 12.5, 15.0, 16.0]);
    }
}
