//! Screener page state: one runtime market-screen consumer, the latest listed-market
//! statistics it delivered, and the presentation filters over them. Statistics refresh on a
//! bounded cadence only while the page is shown; leaving the page stops all screen traffic.

use super::market_scan::MarketScan;
use super::*;
use aeris_localization::{panels, tr};
use aeris_market_runtime::{
    ProviderMarketStatistics, ProviderPresentationDescriptor, ScreenProviderMarkets,
};
use gpui::{ScrollStrategy, UniformListScrollHandle};
use std::cmp::Ordering as CmpOrdering;

/// Upper bound on the rows one screen returns: above every market a provider lists today, so
/// the page shows the full listing, and within the runtime's catalog bound.
const SCREENER_MAXIMUM_RESULTS: u32 = 2_048;
const SCREENER_REFRESH_INTERVAL: Duration = Duration::from_secs(5);
/// How often the visible page checks whether a refresh is due.
pub(super) const SCREENER_REFRESH_TICK: Duration = Duration::from_secs(1);
/// An unanswered screen older than this is presumed lost; the next refresh supersedes it.
const SCREENER_RESPONSE_TIMEOUT: Duration = Duration::from_secs(15);
const SCREENER_MESSAGES_PER_POLL: usize = 16;
pub(super) const UNAVAILABLE_VALUE: &str = "—";

/// The application page shown under the title bar.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum AppView {
    #[default]
    Terminal,
    Screener,
}

impl AppView {
    pub(super) const ALL: [Self; 2] = [Self::Terminal, Self::Screener];

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Terminal => tr!(panels::APP_VIEW_TERMINAL),
            Self::Screener => tr!(panels::APP_VIEW_SCREENER),
        }
    }

    pub(super) const fn icon(self) -> HugeIcon {
        match self {
            Self::Terminal => HugeIcon::Chart,
            Self::Screener => HugeIcon::DataPanel,
        }
    }
}

/// The screener's two lists: every listed market, or the markets a scan matches.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum ScreenerTab {
    #[default]
    Markets,
    Scans,
}

impl ScreenerTab {
    pub(super) const ALL: [Self; 2] = [Self::Markets, Self::Scans];

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Markets => tr!(panels::SCREENER_TAB_MARKETS),
            Self::Scans => tr!(panels::SCREENER_TAB_SCANS),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ScreenerMarketKind {
    Perpetual,
    Spot,
}

impl ScreenerMarketKind {
    fn of(statistics: &ProviderMarketStatistics) -> Option<Self> {
        let kind = statistics.instrument.instrument_type.as_deref()?;
        if kind == "spot" {
            Some(Self::Spot)
        } else if kind.contains("perpetual") {
            Some(Self::Perpetual)
        } else {
            None
        }
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Perpetual => tr!(panels::SCREENER_KIND_PERP),
            Self::Spot => tr!(panels::SCREENER_KIND_SPOT),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum ScreenerCategory {
    #[default]
    All,
    Perpetuals,
    Spot,
}

impl ScreenerCategory {
    pub(super) const ALL: [Self; 3] = [Self::All, Self::Perpetuals, Self::Spot];

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::All => tr!(panels::SCREENER_CATEGORY_ALL),
            Self::Perpetuals => tr!(panels::SCREENER_CATEGORY_PERPETUALS),
            Self::Spot => tr!(panels::SCREENER_CATEGORY_SPOT),
        }
    }

    fn includes(self, kind: Option<ScreenerMarketKind>) -> bool {
        match self {
            Self::All => true,
            Self::Perpetuals => kind == Some(ScreenerMarketKind::Perpetual),
            Self::Spot => kind == Some(ScreenerMarketKind::Spot),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ScreenerColumn {
    Market,
    Price,
    Change,
    Volume,
    OpenInterest,
    Funding,
}

impl ScreenerColumn {
    const fn default_descending(self) -> bool {
        !matches!(self, Self::Market)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct ScreenerSort {
    pub(super) column: ScreenerColumn,
    pub(super) descending: bool,
}

impl Default for ScreenerSort {
    fn default() -> Self {
        Self {
            column: ScreenerColumn::Volume,
            descending: true,
        }
    }
}

impl ScreenerSort {
    /// Clicking the sorted column flips its direction; another column starts in its natural one.
    pub(super) fn toggled(self, column: ScreenerColumn) -> Self {
        if self.column == column {
            Self {
                column,
                descending: !self.descending,
            }
        } else {
            Self {
                column,
                descending: column.default_descending(),
            }
        }
    }
}

/// One presented screener row; every value is formatted once when the rows are rebuilt.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct ScreenerRow {
    pub(super) symbol: String,
    pub(super) exchange: String,
    pub(super) display_symbol: String,
    pub(super) kind: Option<ScreenerMarketKind>,
    pub(super) price: String,
    pub(super) change: String,
    pub(super) change_direction: Option<CmpOrdering>,
    pub(super) volume: String,
    pub(super) open_interest: String,
    pub(super) funding: String,
    pub(super) funding_direction: Option<CmpOrdering>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct ScreenerCategoryCounts {
    pub(super) all: usize,
    pub(super) perpetuals: usize,
    pub(super) spot: usize,
}

impl ScreenerCategoryCounts {
    pub(super) const fn get(self, category: ScreenerCategory) -> usize {
        match category {
            ScreenerCategory::All => self.all,
            ScreenerCategory::Perpetuals => self.perpetuals,
            ScreenerCategory::Spot => self.spot,
        }
    }
}

/// Sort keys derived once per statistics row, in display units.
struct ScreenerEntry<'a> {
    statistics: &'a ProviderMarketStatistics,
    kind: Option<ScreenerMarketKind>,
    price: Option<f64>,
    change_ratio: Option<f64>,
    volume: Option<f64>,
    open_interest: Option<f64>,
    hourly_funding: Option<f64>,
}

impl<'a> ScreenerEntry<'a> {
    fn new(statistics: &'a ProviderMarketStatistics) -> Self {
        Self {
            statistics,
            kind: ScreenerMarketKind::of(statistics),
            price: statistics
                .mark_price
                .map(|value| fixed_to_f64(value, statistics.price_scale)),
            change_ratio: change_ratio(statistics),
            volume: statistics
                .day_notional_volume
                .map(|value| fixed_to_f64(value, statistics.notional_scale)),
            open_interest: statistics
                .open_interest_notional
                .map(|value| fixed_to_f64(value, statistics.notional_scale)),
            hourly_funding: hourly_funding(statistics),
        }
    }

    fn key(&self, column: ScreenerColumn) -> Option<f64> {
        match column {
            ScreenerColumn::Market => None,
            ScreenerColumn::Price => self.price,
            ScreenerColumn::Change => self.change_ratio,
            ScreenerColumn::Volume => self.volume,
            ScreenerColumn::OpenInterest => self.open_interest,
            ScreenerColumn::Funding => self.hourly_funding,
        }
    }

    fn display_symbol(&self) -> &str {
        &self.statistics.instrument.display_symbol
    }

    fn matches(&self, query: &str) -> bool {
        query.is_empty()
            || [
                self.statistics.instrument.display_symbol.as_str(),
                self.statistics.instrument.symbol.as_str(),
            ]
            .into_iter()
            .any(|value| value.to_lowercase().contains(query))
    }
}

pub(super) fn fixed_to_f64(value: i64, scale: u32) -> f64 {
    let exponent = i32::try_from(scale.min(18)).unwrap_or(18);
    value.to_f64().unwrap_or(0.0) / 10_f64.powi(exponent)
}

fn change_ratio(statistics: &ProviderMarketStatistics) -> Option<f64> {
    let (mark, previous) = statistics.mark_price.zip(statistics.previous_day_price)?;
    (previous != 0)
        .then(|| (mark - previous).to_f64().unwrap_or(0.0) / previous.to_f64().unwrap_or(1.0))
}

/// Funding normalized to one hour, so rows reported on different intervals compare directly.
fn hourly_funding(statistics: &ProviderMarketStatistics) -> Option<f64> {
    let rate = statistics.funding_rate?;
    let interval = statistics
        .funding_interval_seconds
        .filter(|seconds| *seconds > 0)?;
    Some(fixed_to_f64(rate, statistics.funding_rate_scale) * 3_600.0 / f64::from(interval))
}

/// Present values in the requested direction; unreported values always sort last.
pub(super) fn compare_keys(left: Option<f64>, right: Option<f64>, descending: bool) -> CmpOrdering {
    match (left, right) {
        (Some(left), Some(right)) => {
            let ordering = left.total_cmp(&right);
            if descending {
                ordering.reverse()
            } else {
                ordering
            }
        }
        (Some(_), None) => CmpOrdering::Less,
        (None, Some(_)) => CmpOrdering::Greater,
        (None, None) => CmpOrdering::Equal,
    }
}

fn compare_entries(
    left: &ScreenerEntry<'_>,
    right: &ScreenerEntry<'_>,
    sort: ScreenerSort,
) -> CmpOrdering {
    let primary = if sort.column == ScreenerColumn::Market {
        let ordering = left
            .display_symbol()
            .to_lowercase()
            .cmp(&right.display_symbol().to_lowercase());
        if sort.descending {
            ordering.reverse()
        } else {
            ordering
        }
    } else {
        compare_keys(
            left.key(sort.column),
            right.key(sort.column),
            sort.descending,
        )
    };
    primary
        .then_with(|| compare_keys(left.volume, right.volume, true))
        .then_with(|| left.display_symbol().cmp(right.display_symbol()))
}

/// Filters, orders and formats the latest statistics for presentation.
pub(super) fn screener_rows(
    markets: &[ProviderMarketStatistics],
    category: ScreenerCategory,
    query: &str,
    sort: ScreenerSort,
) -> Vec<ScreenerRow> {
    let query = query.trim().to_lowercase();
    let mut entries = markets
        .iter()
        .map(ScreenerEntry::new)
        .filter(|entry| category.includes(entry.kind) && entry.matches(&query))
        .collect::<Vec<_>>();
    entries.sort_by(|left, right| compare_entries(left, right, sort));
    entries.iter().map(screener_row).collect()
}

pub(super) fn screener_category_counts(
    markets: &[ProviderMarketStatistics],
) -> ScreenerCategoryCounts {
    markets.iter().fold(
        ScreenerCategoryCounts::default(),
        |mut counts, statistics| {
            counts.all += 1;
            match ScreenerMarketKind::of(statistics) {
                Some(ScreenerMarketKind::Perpetual) => counts.perpetuals += 1,
                Some(ScreenerMarketKind::Spot) => counts.spot += 1,
                None => {}
            }
            counts
        },
    )
}

fn screener_row(entry: &ScreenerEntry<'_>) -> ScreenerRow {
    let statistics = entry.statistics;
    let instrument = &statistics.instrument;
    ScreenerRow {
        symbol: instrument.symbol.clone(),
        exchange: instrument.exchange.clone(),
        display_symbol: instrument.display_symbol.clone(),
        kind: entry.kind,
        price: statistics.mark_price.map_or_else(
            || UNAVAILABLE_VALUE.to_string(),
            |value| grouped_decimal(&market_price_text(value, statistics.price_scale)),
        ),
        change: entry.change_ratio.map_or_else(
            || UNAVAILABLE_VALUE.to_string(),
            |ratio| format!("{:+.2}%", ratio * 100.0),
        ),
        change_direction: statistics
            .mark_price
            .zip(statistics.previous_day_price)
            .map(|(mark, previous)| mark.cmp(&previous)),
        volume: compact_notional(statistics.day_notional_volume, statistics.notional_scale),
        open_interest: compact_notional(
            statistics.open_interest_notional,
            statistics.notional_scale,
        ),
        funding: entry.hourly_funding.map_or_else(
            || UNAVAILABLE_VALUE.to_string(),
            |rate| format!("{:+.4}%", rate * 100.0),
        ),
        funding_direction: statistics.funding_rate.map(|rate| rate.cmp(&0)),
    }
}

/// Inserts thousands separators into the whole part of a plain decimal string.
pub(super) fn grouped_decimal(text: &str) -> String {
    let (sign, unsigned) = text
        .strip_prefix('-')
        .map_or(("", text), |unsigned| ("-", unsigned));
    let (whole, fraction) = unsigned
        .split_once('.')
        .map_or((unsigned, None), |(whole, fraction)| {
            (whole, Some(fraction))
        });
    let mut grouped = String::with_capacity(text.len() + whole.len() / 3);
    for (index, digit) in whole.chars().enumerate() {
        if index > 0 && (whole.len() - index).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    match fraction {
        Some(fraction) => format!("{sign}{grouped}.{fraction}"),
        None => format!("{sign}{grouped}"),
    }
}

pub(super) fn compact_notional(value: Option<i64>, scale: u32) -> String {
    let Some(value) = value else {
        return UNAVAILABLE_VALUE.to_string();
    };
    let amount = fixed_to_f64(value, scale);
    let sign = if amount < 0.0 { "-" } else { "" };
    let magnitude = amount.abs();
    for (threshold, suffix) in [
        (1_000_000_000_000.0, "T"),
        (1_000_000_000.0, "B"),
        (1_000_000.0, "M"),
        (1_000.0, "K"),
    ] {
        if magnitude >= threshold {
            return format!("{sign}${:.2}{suffix}", magnitude / threshold);
        }
    }
    format!("{sign}${magnitude:.2}")
}

/// Wall-clock capture time as `HH:MM:SS UTC`.
pub(super) fn capture_time_label(captured_at_unix_millis: i64) -> String {
    let seconds = captured_at_unix_millis.div_euclid(1_000).rem_euclid(86_400);
    format!(
        "{:02}:{:02}:{:02} UTC",
        seconds / 3_600,
        seconds / 60 % 60,
        seconds % 60
    )
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ScreenerStatus {
    /// No screen has been answered yet.
    Loading,
    /// Rows reflect the latest answered screen.
    Ready,
}

/// What the terminal does with a row's market once it resolves.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SelectionPurpose {
    /// Opens it on the active chart, on `interval` when one is given.
    Open { interval: Option<ChartInterval> },
    /// Lists it in the watchlist without leaving the page.
    Watchlist,
}

struct PendingScreenerSelection {
    generation: u64,
    display_symbol: String,
    purpose: SelectionPurpose,
}

/// A row's market, resolved for the terminal.
pub(super) enum ResolvedMarket {
    Open {
        instrument: InstallProviderInstrument,
        /// The timeframe the chart opens on; `None` keeps the chart's own.
        interval: Option<ChartInterval>,
    },
    Watchlist {
        instrument: InstallProviderInstrument,
        display_symbol: String,
    },
}

/// The market a right-clicked row names, kept while its menu is open.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct ScreenerRowMenu {
    /// Window position of the right click, where the menu opens.
    pub(super) anchor: gpui::Point<Pixels>,
    pub(super) symbol: String,
    pub(super) exchange: String,
    pub(super) display_symbol: String,
}

/// How adding a row's market to the watchlist ended.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum WatchlistAddOutcome {
    Added,
    AlreadyListed,
    Full,
}

/// What one poll of the screen consumer changed.
#[derive(Default)]
pub(super) struct ScreenerPoll {
    pub(super) changed: bool,
    /// A row's market resolved to an installed instrument for the terminal to act on.
    pub(super) resolved: Option<ResolvedMarket>,
}

/// Discriminated union for the screener's market-refresh cadence and in-flight request.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum ScreenRefreshState {
    #[default]
    DueNow,
    Scheduled {
        due_at: Instant,
    },
    InFlight {
        generation: u64,
        sent_at: Instant,
        next_due_at: Option<Instant>,
    },
}

impl ScreenRefreshState {
    fn is_blocked(&self, now: Instant) -> bool {
        match *self {
            Self::DueNow => false,
            Self::Scheduled { due_at } => now < due_at,
            Self::InFlight {
                sent_at,
                next_due_at,
                ..
            } => {
                now.saturating_duration_since(sent_at) < SCREENER_RESPONSE_TIMEOUT
                    || next_due_at.is_some_and(|due| now < due)
            }
        }
    }

    fn request_immediate(&mut self) {
        match self {
            Self::DueNow | Self::Scheduled { .. } => *self = Self::DueNow,
            Self::InFlight { next_due_at, .. } => *next_due_at = None,
        }
    }

    fn matches_generation(&self, generation: u64) -> bool {
        matches!(self, Self::InFlight { generation: active, .. } if *active == generation)
    }

    fn finish_in_flight(&mut self) {
        if let Self::InFlight { next_due_at, .. } = *self {
            *self = match next_due_at {
                Some(due_at) => Self::Scheduled { due_at },
                None => Self::DueNow,
            };
        }
    }
}

pub(super) struct MarketScreener {
    provider: Option<&'static ProviderPresentationDescriptor>,
    worker: Option<MarketDataWorker>,
    markets: Vec<ProviderMarketStatistics>,
    captured_at_unix_millis: Option<i64>,
    displayed_generation: u64,
    next_generation: u64,
    refresh: ScreenRefreshState,
    pending_selection: Option<PendingScreenerSelection>,
    message: Option<String>,
    /// The latest row added to the watchlist from this page, until another row is acted on.
    watchlist_outcome: Option<(String, WatchlistAddOutcome)>,
    row_menu: Option<ScreenerRowMenu>,
    sort: ScreenerSort,
    category: ScreenerCategory,
    query: String,
    rows: Rc<Vec<ScreenerRow>>,
    counts: ScreenerCategoryCounts,
    search_input: Option<Entity<InputState>>,
    pub(super) scroll: UniformListScrollHandle,
    tab: ScreenerTab,
    /// Scans run through this page's market consumer, so they share its lifetime.
    pub(super) scans: MarketScan,
    /// Refresh cadence task; held only while the page is shown, and dropping it cancels it.
    refresh_task: Option<Task<()>>,
}

impl Default for MarketScreener {
    fn default() -> Self {
        Self {
            provider: aeris_market_providers::built_in_provider_presentations()
                .iter()
                .find(|descriptor| descriptor.market_screen_available),
            worker: None,
            markets: Vec::new(),
            captured_at_unix_millis: None,
            displayed_generation: 0,
            next_generation: 1,
            refresh: ScreenRefreshState::DueNow,
            pending_selection: None,
            message: None,
            watchlist_outcome: None,
            row_menu: None,
            sort: ScreenerSort::default(),
            category: ScreenerCategory::default(),
            query: String::new(),
            rows: Rc::new(Vec::new()),
            counts: ScreenerCategoryCounts::default(),
            search_input: None,
            scroll: UniformListScrollHandle::new(),
            tab: ScreenerTab::default(),
            scans: MarketScan::default(),
            refresh_task: None,
        }
    }
}

impl MarketScreener {
    pub(super) fn provider_name(&self) -> Option<&'static str> {
        self.provider.map(|descriptor| descriptor.display_name)
    }

    /// Every screened market is listed by the screening provider, so its logo marks each row.
    pub(super) fn exchange_logo(&self) -> Option<assets::ExchangeLogo> {
        self.provider
            .and_then(|descriptor| assets::ExchangeLogo::for_logo_key(descriptor.logo_key))
    }

    pub(super) fn rows(&self) -> Rc<Vec<ScreenerRow>> {
        Rc::clone(&self.rows)
    }

    pub(super) const fn counts(&self) -> ScreenerCategoryCounts {
        self.counts
    }

    pub(super) const fn sort(&self) -> ScreenerSort {
        self.sort
    }

    pub(super) const fn category(&self) -> ScreenerCategory {
        self.category
    }

    pub(super) fn status(&self) -> ScreenerStatus {
        if self.captured_at_unix_millis.is_some() {
            ScreenerStatus::Ready
        } else {
            ScreenerStatus::Loading
        }
    }

    pub(super) const fn captured_at_unix_millis(&self) -> Option<i64> {
        self.captured_at_unix_millis
    }

    pub(super) fn message(&self) -> Option<&str> {
        self.message.as_deref()
    }

    /// The footer line for a row selection still waiting on its market.
    pub(super) fn pending_selection_status(&self) -> Option<String> {
        let selection = self.pending_selection.as_ref()?;
        let symbol = selection.display_symbol.as_str();
        Some(match selection.purpose {
            SelectionPurpose::Open { .. } => tr!(panels::SCREENER_OPENING, symbol = symbol),
            SelectionPurpose::Watchlist => {
                tr!(panels::SCREENER_ADDING_TO_WATCHLIST, symbol = symbol)
            }
        })
    }

    /// The footer line for the latest row added to the watchlist, with whether it calls
    /// for attention.
    pub(super) fn watchlist_status(&self) -> Option<(String, bool)> {
        let (symbol, outcome) = self.watchlist_outcome.as_ref()?;
        let symbol = symbol.as_str();
        Some(match outcome {
            WatchlistAddOutcome::Added => (
                tr!(panels::SCREENER_ADDED_TO_WATCHLIST, symbol = symbol),
                false,
            ),
            WatchlistAddOutcome::AlreadyListed => (
                tr!(panels::SCREENER_ALREADY_IN_WATCHLIST, symbol = symbol),
                false,
            ),
            WatchlistAddOutcome::Full => {
                (tr!(panels::SCREENER_WATCHLIST_FULL, symbol = symbol), true)
            }
        })
    }

    pub(super) const fn row_menu(&self) -> Option<&ScreenerRowMenu> {
        self.row_menu.as_ref()
    }

    pub(super) fn open_row_menu(&mut self, menu: ScreenerRowMenu) {
        self.row_menu = Some(menu);
    }

    /// Closes the row menu, reporting whether it was open.
    pub(super) fn close_row_menu(&mut self) -> bool {
        self.row_menu.take().is_some()
    }

    pub(super) fn record_watchlist_outcome(
        &mut self,
        display_symbol: String,
        outcome: WatchlistAddOutcome,
    ) {
        self.watchlist_outcome = Some((display_symbol, outcome));
    }

    pub(super) const fn tab(&self) -> ScreenerTab {
        self.tab
    }

    /// Shows one list; only the shown list refreshes, so a scan does not compete with the
    /// market statistics for the provider's request budget.
    pub(super) fn set_tab(&mut self, tab: ScreenerTab) {
        if self.tab != tab {
            self.tab = tab;
            self.scans.close_menu();
            self.row_menu = None;
            self.refresh.request_immediate();
        }
    }

    pub(super) fn search_input(&self) -> Option<&Entity<InputState>> {
        self.search_input.as_ref()
    }

    pub(super) fn set_search_input(&mut self, input: Entity<InputState>) {
        self.search_input = Some(input);
    }

    /// Starts the screen consumer the first time the page opens. It holds no series demand,
    /// so it is retained while the page is hidden instead of being re-registered each visit.
    pub(super) fn ensure_worker(
        &mut self,
        factory: Option<&engine_market_worker::WorkspaceMarketFactory>,
        workspace_id: u64,
        dirty: &Arc<DirtySet>,
    ) {
        if self.worker.is_some() {
            return;
        }
        if self.provider.is_none() {
            self.message = Some(tr!(panels::SCREENER_NO_PROVIDER).to_string());
            return;
        }
        let Some(factory) = factory else {
            self.message = Some(tr!(panels::SCREENER_NO_MARKET_DATA).to_string());
            return;
        };
        match factory.create_catalog_worker(workspace_id) {
            Ok(worker) => {
                worker.set_message_wake(dirty.source_wake(AppSource::Screener));
                self.worker = Some(worker);
                self.message = None;
            }
            Err(error) => {
                diagnostic!("Aeris market screener could not start: {error}");
                self.message = Some(tr!(panels::SCREENER_UNAVAILABLE, error = error));
            }
        }
    }

    /// Makes the next refresh check send a screen immediately.
    pub(super) fn refresh_now(&mut self) {
        self.refresh.request_immediate();
    }

    pub(super) fn keep_refreshing(&mut self, task: Task<()>) {
        self.refresh_task = Some(task);
    }

    pub(super) fn stop_refreshing(&mut self) {
        self.refresh_task = None;
        self.row_menu = None;
    }

    /// Refreshes the shown list when its cadence allows it. Returns whether the presentation
    /// changed.
    pub(super) fn refresh_if_due(&mut self, now: Instant) -> bool {
        match self.tab {
            ScreenerTab::Markets => self.refresh_markets_if_due(now),
            ScreenerTab::Scans => self.scans.refresh_if_due(now, self.worker.as_ref()),
        }
    }

    /// Sends one screen when the cadence allows it and no recent request is unanswered.
    fn refresh_markets_if_due(&mut self, now: Instant) -> bool {
        let (Some(worker), Some(provider)) = (&self.worker, self.provider) else {
            return false;
        };
        if self.refresh.is_blocked(now) {
            return false;
        }
        let generation = self.next_generation;
        self.next_generation = generation.checked_add(1).unwrap_or(1);
        let due_at = now + SCREENER_REFRESH_INTERVAL;
        let request = ScreenProviderMarkets {
            consumer_id: 0,
            screen_generation: generation,
            provider: provider.id.to_string(),
            maximum_results: SCREENER_MAXIMUM_RESULTS,
        };
        if worker.try_screen_provider(request).is_ok() {
            self.refresh = ScreenRefreshState::InFlight {
                generation,
                sent_at: now,
                next_due_at: Some(due_at),
            };
            false
        } else {
            self.refresh = ScreenRefreshState::Scheduled { due_at };
            self.message = Some(tr!(panels::SCREENER_BUSY).to_string());
            true
        }
    }

    /// Requests the instrument behind a presented row; the terminal opens it once resolved,
    /// on `interval` when one is given.
    pub(super) fn open_market(
        &mut self,
        symbol: &str,
        exchange: &str,
        display_symbol: &str,
        interval: Option<ChartInterval>,
    ) {
        self.request_selection(
            symbol,
            exchange,
            display_symbol,
            SelectionPurpose::Open { interval },
        );
    }

    /// Requests the instrument behind a presented row; the terminal lists it in the
    /// watchlist once resolved, and the page stays shown.
    pub(super) fn add_to_watchlist(&mut self, symbol: &str, exchange: &str, display_symbol: &str) {
        self.request_selection(
            symbol,
            exchange,
            display_symbol,
            SelectionPurpose::Watchlist,
        );
    }

    fn request_selection(
        &mut self,
        symbol: &str,
        exchange: &str,
        display_symbol: &str,
        purpose: SelectionPurpose,
    ) {
        self.row_menu = None;
        self.watchlist_outcome = None;
        let (Some(worker), Some(provider)) = (&self.worker, self.provider) else {
            return;
        };
        let generation = self.next_generation;
        self.next_generation = generation.checked_add(1).unwrap_or(1);
        let request = SelectProviderInstrument {
            startup_resolve: false,
            consumer_id: 0,
            selection_generation: generation,
            search_generation: self.displayed_generation.max(1),
            provider: provider.id.to_string(),
            symbol: symbol.to_string(),
            exchange: exchange.to_string(),
            entitlement_id: provider.selection_entitlement_id.to_string(),
        };
        if worker.try_select_provider(request).is_err() {
            self.message = Some(match purpose {
                SelectionPurpose::Open { .. } => {
                    tr!(panels::SCREENER_OPEN_FAILED, symbol = display_symbol)
                }
                SelectionPurpose::Watchlist => {
                    tr!(
                        panels::SCREENER_WATCHLIST_ADD_FAILED,
                        symbol = display_symbol
                    )
                }
            });
            return;
        }
        self.pending_selection = Some(PendingScreenerSelection {
            generation,
            display_symbol: display_symbol.to_string(),
            purpose,
        });
        self.message = None;
    }

    pub(super) fn scroll_to_top(&self) {
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
    }

    /// Hands the screen consumer to shutdown; the page restarts it if opened again.
    pub(super) fn begin_retirement(&mut self) -> Option<MarketWorkerRetirement> {
        self.refresh_task = None;
        self.refresh.finish_in_flight();
        self.pending_selection = None;
        self.row_menu = None;
        self.scans.lose_pending();
        self.worker.take()?.begin_retirement()
    }

    pub(super) fn set_sort_column(&mut self, column: ScreenerColumn) {
        self.sort = self.sort.toggled(column);
        self.rebuild_rows();
    }

    pub(super) fn set_category(&mut self, category: ScreenerCategory) {
        if self.category != category {
            self.category = category;
            self.rebuild_rows();
        }
    }

    pub(super) fn set_query(&mut self, query: &str) {
        if self.query != query {
            query.clone_into(&mut self.query);
            self.rebuild_rows();
        }
    }

    fn rebuild_rows(&mut self) {
        self.rows = Rc::new(screener_rows(
            &self.markets,
            self.category,
            &self.query,
            self.sort,
        ));
    }

    pub(super) fn poll(&mut self) -> ScreenerPoll {
        let mut outcome = ScreenerPoll::default();
        let Some(worker) = &mut self.worker else {
            return outcome;
        };
        let (messages, disconnected) = worker.drain_messages_up_to(SCREENER_MESSAGES_PER_POLL);
        for message in messages {
            match message {
                PaneProjectionEvent::RuntimeProjection(
                    aeris_desktop::market_worker::RuntimeProjection { event, .. },
                ) => {
                    if let Some(event) = project_provider_catalog_event(event.value) {
                        outcome.changed |= self.apply_catalog_event(event, &mut outcome.resolved);
                    }
                }
                PaneProjectionEvent::LocalFailure {
                    scope: aeris_desktop::market_worker::LocalFailureScope::Catalog,
                    message,
                } => {
                    self.refresh.finish_in_flight();
                    self.pending_selection = None;
                    self.scans.lose_pending();
                    self.message = Some(message);
                    outcome.changed = true;
                }
                _ => {}
            }
        }
        if disconnected {
            self.worker = None;
            self.refresh.finish_in_flight();
            self.pending_selection = None;
            self.scans.lose_pending();
            self.message = Some(tr!(panels::SCREENER_STATS_UNAVAILABLE).to_string());
            outcome.changed = true;
        }
        outcome
    }

    fn apply_catalog_event(
        &mut self,
        event: ProviderCatalogEvent,
        resolved: &mut Option<ResolvedMarket>,
    ) -> bool {
        match event {
            ProviderCatalogEvent::ScreenCompleted(screen)
                if self.refresh.matches_generation(screen.screen_generation) =>
            {
                self.refresh.finish_in_flight();
                self.displayed_generation = screen.screen_generation;
                self.captured_at_unix_millis = Some(screen.captured_at_unix_millis);
                self.counts = screener_category_counts(&screen.markets);
                self.markets = screen.markets;
                if self.pending_selection.is_none() {
                    self.message = None;
                }
                self.rebuild_rows();
                true
            }
            ProviderCatalogEvent::ScreenRejected(rejection)
                if self
                    .refresh
                    .matches_generation(rejection.command_generation) =>
            {
                self.refresh.finish_in_flight();
                self.message = Some(tr!(panels::SCREENER_STATS_RETRYING).to_string());
                true
            }
            ProviderCatalogEvent::SelectionInstalled {
                command_generation,
                instrument,
            } if self
                .pending_selection
                .as_ref()
                .is_some_and(|selection| selection.generation == command_generation) =>
            {
                if let Some(selection) = self.pending_selection.take() {
                    *resolved = Some(match selection.purpose {
                        SelectionPurpose::Open { interval } => ResolvedMarket::Open {
                            instrument,
                            interval,
                        },
                        SelectionPurpose::Watchlist => ResolvedMarket::Watchlist {
                            instrument,
                            display_symbol: selection.display_symbol,
                        },
                    });
                }
                true
            }
            ProviderCatalogEvent::CommandRejected { rejection, .. }
                if self.pending_selection.as_ref().is_some_and(|selection| {
                    selection.generation == rejection.command_generation
                }) =>
            {
                let selection = self.pending_selection.take();
                self.message = selection.map(|selection| match selection.purpose {
                    SelectionPurpose::Open { .. } => tr!(
                        panels::SCREENER_SELECTION_UNAVAILABLE,
                        symbol = selection.display_symbol
                    ),
                    SelectionPurpose::Watchlist => tr!(
                        panels::SCREENER_WATCHLIST_ADD_FAILED,
                        symbol = selection.display_symbol
                    ),
                });
                true
            }
            ProviderCatalogEvent::ScanUpdated(scan) => {
                self.scans.apply_update(scan, Instant::now())
            }
            ProviderCatalogEvent::ScanRejected(rejection) => {
                self.scans.apply_rejection(&rejection, Instant::now())
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aeris_market_runtime::ProviderInstrumentSummary;

    fn market(
        symbol: &str,
        kind: &str,
        mark: Option<i64>,
        previous: Option<i64>,
        volume: Option<i64>,
        funding: Option<i64>,
    ) -> ProviderMarketStatistics {
        ProviderMarketStatistics {
            instrument: ProviderInstrumentSummary {
                symbol: symbol.to_string(),
                display_symbol: format!("{symbol}-USDC"),
                exchange: "Hyperliquid".to_string(),
                instrument_type: Some(kind.to_string()),
                ..Default::default()
            },
            price_scale: 2,
            mark_price: mark,
            previous_day_price: previous,
            notional_scale: 2,
            day_notional_volume: volume,
            open_interest_notional: None,
            funding_rate_scale: 8,
            funding_rate: funding,
            funding_interval_seconds: funding.map(|_| 3_600),
        }
    }

    fn markets() -> Vec<ProviderMarketStatistics> {
        vec![
            market(
                "BTC",
                "perpetual",
                Some(10_000_000),
                Some(9_500_000),
                Some(500),
                Some(1_300),
            ),
            market(
                "ETH",
                "perpetual",
                Some(300_000),
                Some(310_000),
                Some(900),
                Some(-500),
            ),
            market("PURR", "spot", Some(20), Some(20), None, None),
        ]
    }

    fn symbols(rows: &[ScreenerRow]) -> Vec<&str> {
        rows.iter().map(|row| row.symbol.as_str()).collect()
    }

    #[test]
    fn default_order_is_most_traded_first_with_unreported_volume_last() {
        let rows = screener_rows(
            &markets(),
            ScreenerCategory::All,
            "",
            ScreenerSort::default(),
        );
        assert_eq!(symbols(&rows), ["ETH", "BTC", "PURR"]);

        let ascending = ScreenerSort::default().toggled(ScreenerColumn::Volume);
        assert!(!ascending.descending);
        let rows = screener_rows(&markets(), ScreenerCategory::All, "", ascending);
        assert_eq!(
            symbols(&rows),
            ["BTC", "ETH", "PURR"],
            "missing values stay last"
        );
    }

    #[test]
    fn change_sort_uses_the_day_change_ratio() {
        let sort = ScreenerSort::default().toggled(ScreenerColumn::Change);
        assert!(sort.descending);
        let rows = screener_rows(&markets(), ScreenerCategory::All, "", sort);
        assert_eq!(symbols(&rows), ["BTC", "PURR", "ETH"]);
        assert_eq!(rows[0].change, "+5.26%");
        assert_eq!(rows[0].change_direction, Some(CmpOrdering::Greater));
        assert_eq!(rows[2].change, "-3.23%");
    }

    #[test]
    fn market_column_starts_ascending_and_flips_on_repeat() {
        let sort = ScreenerSort::default().toggled(ScreenerColumn::Market);
        assert!(!sort.descending);
        assert_eq!(
            symbols(&screener_rows(&markets(), ScreenerCategory::All, "", sort)),
            ["BTC", "ETH", "PURR"]
        );
        let sort = sort.toggled(ScreenerColumn::Market);
        assert_eq!(
            symbols(&screener_rows(&markets(), ScreenerCategory::All, "", sort)),
            ["PURR", "ETH", "BTC"]
        );
    }

    #[test]
    fn category_and_query_filter_rows() {
        let markets = markets();
        let sort = ScreenerSort::default();
        assert_eq!(
            symbols(&screener_rows(&markets, ScreenerCategory::Spot, "", sort)),
            ["PURR"]
        );
        assert_eq!(
            symbols(&screener_rows(
                &markets,
                ScreenerCategory::Perpetuals,
                "",
                sort
            )),
            ["ETH", "BTC"]
        );
        assert_eq!(
            symbols(&screener_rows(
                &markets,
                ScreenerCategory::All,
                " btc ",
                sort
            )),
            ["BTC"]
        );
        assert_eq!(
            screener_category_counts(&markets),
            ScreenerCategoryCounts {
                all: 3,
                perpetuals: 2,
                spot: 1,
            }
        );
    }

    #[test]
    fn values_format_with_explicit_scales() {
        let rows = screener_rows(
            &markets(),
            ScreenerCategory::All,
            "BTC",
            ScreenerSort::default(),
        );
        let btc = &rows[0];
        assert_eq!(btc.price, "100,000.00");
        assert_eq!(btc.volume, "$5.00");
        assert_eq!(btc.funding, "+0.0013%");
        assert_eq!(btc.funding_direction, Some(CmpOrdering::Greater));
        assert_eq!(btc.open_interest, UNAVAILABLE_VALUE);
        assert_eq!(compact_notional(Some(12_345_678_900), 2), "$123.46M");
        assert_eq!(compact_notional(Some(-250_000), 2), "-$2.50K");
        assert_eq!(grouped_decimal("-1234567.5"), "-1,234,567.5");
        assert_eq!(grouped_decimal("999"), "999");
    }

    #[test]
    fn capture_time_is_wall_clock_utc() {
        assert_eq!(capture_time_label(1_700_000_000_000), "22:13:20 UTC");
    }

    #[test]
    fn a_row_added_to_the_watchlist_resolves_without_opening_and_reports_its_outcome() {
        let mut screener = MarketScreener::default();
        screener.open_row_menu(ScreenerRowMenu {
            anchor: gpui::point(px(10.0), px(20.0)),
            symbol: "BTC".to_string(),
            exchange: "PERP".to_string(),
            display_symbol: "BTC-PERP".to_string(),
        });
        screener.record_watchlist_outcome("ETH-PERP".to_string(), WatchlistAddOutcome::Added);
        // Without a screen consumer nothing is requested, but acting on the row still closes
        // its menu and retires the previous row's outcome.
        screener.add_to_watchlist("BTC", "PERP", "BTC-PERP");
        assert_eq!(screener.row_menu(), None);
        assert_eq!(screener.watchlist_status(), None);
        assert_eq!(screener.pending_selection_status(), None);

        screener.pending_selection = Some(PendingScreenerSelection {
            generation: 7,
            display_symbol: "BTC-PERP".to_string(),
            purpose: SelectionPurpose::Watchlist,
        });
        assert_eq!(
            screener.pending_selection_status(),
            Some(tr!(
                panels::SCREENER_ADDING_TO_WATCHLIST,
                symbol = "BTC-PERP"
            ))
        );
        let instrument = InstallProviderInstrument {
            instrument_id: "btc".to_string(),
            ..InstallProviderInstrument::default()
        };
        let mut resolved = None;
        assert!(!screener.apply_catalog_event(
            ProviderCatalogEvent::SelectionInstalled {
                command_generation: 6,
                instrument: instrument.clone(),
            },
            &mut resolved,
        ));
        assert!(resolved.is_none(), "a stale selection resolves nothing");
        assert!(screener.apply_catalog_event(
            ProviderCatalogEvent::SelectionInstalled {
                command_generation: 7,
                instrument: instrument.clone(),
            },
            &mut resolved,
        ));
        let Some(ResolvedMarket::Watchlist {
            instrument: listed,
            display_symbol,
        }) = resolved
        else {
            panic!("a watchlist selection resolves for the watchlist, not the chart");
        };
        assert_eq!(listed, instrument);
        assert_eq!(display_symbol, "BTC-PERP");
        assert_eq!(screener.pending_selection_status(), None);

        screener.record_watchlist_outcome(display_symbol, WatchlistAddOutcome::Full);
        assert_eq!(
            screener.watchlist_status(),
            Some((
                tr!(panels::SCREENER_WATCHLIST_FULL, symbol = "BTC-PERP"),
                true
            ))
        );
    }
}
