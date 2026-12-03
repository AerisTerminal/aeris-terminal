use crate::command_registry::ShortcutOverrides;
use crate::language::LanguagePreference;
use aeris_chart_integration::{
    BuiltinIndicator, ChartDrawingKind, ChartDrawingStamp, ChartIndicator, ChartIndicatorChrome,
    ChartType,
};
use aeris_contracts::{WorkspaceChromePoint, WorkspaceChromeState};
use aeris_design_system::{AerisTheme, ThemeMode, ThemePreset};
use aeris_market_data::ChartInterval;
use aeris_market_runtime::InstrumentSearchCategories;
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};

pub const CHART_CHROME_HEIGHT: f32 = 44.0;
pub const CHART_CONTROL_SIZE: f32 = 32.0;
pub const HEADER_CONTROL_CONTENT_SIZE: f32 = 24.0;
pub const HEADER_ICON_SIZE: f32 = HEADER_CONTROL_CONTENT_SIZE * 0.75;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IndicatorKind {
    Sma,
    Ema,
    BollingerBands,
    Vwap,
    Volume,
    Rsi,
    Macd,
    Stochastic,
    Atr,
    VolumeProfile,
    SessionVolumeProfile,
}

impl IndicatorKind {
    #[must_use]
    pub const fn identifier(self) -> &'static str {
        match self {
            Self::Sma => "sma",
            Self::Ema => "ema",
            Self::BollingerBands => "bollinger",
            Self::Vwap => "vwap",
            Self::Volume => "volume",
            Self::Rsi => "rsi",
            Self::Macd => "macd",
            Self::Stochastic => "stochastic",
            Self::Atr => "atr",
            Self::VolumeProfile => "volume_profile",
            Self::SessionVolumeProfile => "session_volume_profile",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IndicatorParameters {
    None,
    Period {
        period: u16,
    },
    BollingerBands {
        period: u16,
        deviation: u16,
    },
    Macd {
        fast_period: u16,
        slow_period: u16,
        signal_period: u16,
    },
    Stochastic {
        k_period: u16,
        d_period: u16,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IndicatorLocation {
    MainChartOverlay,
    VolumePane,
    OscillatorPane,
}

impl IndicatorLocation {
    #[must_use]
    pub const fn description(self) -> &'static str {
        match self {
            Self::MainChartOverlay => "Overlay on the main chart",
            Self::VolumePane => "Volume histogram pane",
            Self::OscillatorPane => "Separate oscillator pane",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct IndicatorSpec {
    pub kind: IndicatorKind,
    pub label: &'static str,
    pub parameters: IndicatorParameters,
    pub parameter_description: &'static str,
    pub location: IndicatorLocation,
}

impl IndicatorSpec {
    #[must_use]
    pub const fn location_description(self) -> &'static str {
        self.location.description()
    }

    fn matches(self, query_key: &str) -> bool {
        [
            self.kind.identifier(),
            self.label,
            self.parameter_description,
            self.location_description(),
        ]
        .into_iter()
        .any(|value| indicator_search_key(value).contains(query_key))
    }
}

pub const INDICATOR_SPECS: [IndicatorSpec; 11] = [
    IndicatorSpec {
        kind: IndicatorKind::Sma,
        label: "Simple Moving Average",
        parameters: IndicatorParameters::Period { period: 20 },
        parameter_description: "Period 20",
        location: IndicatorLocation::MainChartOverlay,
    },
    IndicatorSpec {
        kind: IndicatorKind::Ema,
        label: "Exponential Moving Average",
        parameters: IndicatorParameters::Period { period: 20 },
        parameter_description: "Period 20",
        location: IndicatorLocation::MainChartOverlay,
    },
    IndicatorSpec {
        kind: IndicatorKind::BollingerBands,
        label: "Bollinger Bands",
        parameters: IndicatorParameters::BollingerBands {
            period: 20,
            deviation: 2,
        },
        parameter_description: "Period 20 - Deviation 2",
        location: IndicatorLocation::MainChartOverlay,
    },
    IndicatorSpec {
        kind: IndicatorKind::Vwap,
        label: "Volume Weighted Average Price",
        parameters: IndicatorParameters::None,
        parameter_description: "Session volume weighted price",
        location: IndicatorLocation::MainChartOverlay,
    },
    IndicatorSpec {
        kind: IndicatorKind::VolumeProfile,
        label: "Volume Profile (Visible Range)",
        parameters: IndicatorParameters::None,
        parameter_description: "Rows 48 - Value area 70% - POC",
        location: IndicatorLocation::MainChartOverlay,
    },
    IndicatorSpec {
        kind: IndicatorKind::SessionVolumeProfile,
        label: "Volume Profile (Session)",
        parameters: IndicatorParameters::None,
        parameter_description: "Per session or composite - Rows 48 - Value area 70%",
        location: IndicatorLocation::MainChartOverlay,
    },
    IndicatorSpec {
        kind: IndicatorKind::Volume,
        label: "Volume",
        parameters: IndicatorParameters::None,
        parameter_description: "Bar volume",
        location: IndicatorLocation::VolumePane,
    },
    IndicatorSpec {
        kind: IndicatorKind::Rsi,
        label: "Relative Strength Index",
        parameters: IndicatorParameters::Period { period: 14 },
        parameter_description: "Period 14",
        location: IndicatorLocation::OscillatorPane,
    },
    IndicatorSpec {
        kind: IndicatorKind::Macd,
        label: "MACD",
        parameters: IndicatorParameters::Macd {
            fast_period: 12,
            slow_period: 26,
            signal_period: 9,
        },
        parameter_description: "Fast 12 - Slow 26 - Signal 9",
        location: IndicatorLocation::OscillatorPane,
    },
    IndicatorSpec {
        kind: IndicatorKind::Stochastic,
        label: "Stochastic",
        parameters: IndicatorParameters::Stochastic {
            k_period: 14,
            d_period: 3,
        },
        parameter_description: "%K 14 - %D 3",
        location: IndicatorLocation::OscillatorPane,
    },
    IndicatorSpec {
        kind: IndicatorKind::Atr,
        label: "Average True Range",
        parameters: IndicatorParameters::Period { period: 14 },
        parameter_description: "Period 14",
        location: IndicatorLocation::OscillatorPane,
    },
];

/// The form indicator search compares: lowercase letters and digits only, so case, spacing and
/// punctuation never decide a match ("orderbook" finds "Order book on chart (DOM)").
#[must_use]
pub fn indicator_search_key(text: &str) -> String {
    text.chars()
        .filter(|character| character.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

#[must_use]
pub fn filter_indicator_specs(query: &str) -> Vec<&'static IndicatorSpec> {
    let query_key = indicator_search_key(query);
    INDICATOR_SPECS
        .iter()
        .filter(|spec| spec.matches(&query_key))
        .collect()
}

/// An instrument category the symbol menu can include or exclude from search.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SymbolSearchCategory {
    Futures,
    Equities,
}

impl SymbolSearchCategory {
    pub const ALL: [Self; 2] = [Self::Futures, Self::Equities];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Futures => "Futures",
            Self::Equities => "Stocks",
        }
    }

    #[must_use]
    pub const fn included(self, categories: InstrumentSearchCategories) -> bool {
        match self {
            Self::Futures => categories.futures,
            Self::Equities => categories.equities,
        }
    }
}

/// One provider exchange code, kept inline so the chrome preferences stay `Copy`.
#[derive(Clone, Copy, Eq, PartialEq)]
pub struct ExchangeCode {
    bytes: [u8; Self::MAXIMUM_BYTES],
    len: u8,
}

impl ExchangeCode {
    pub const MAXIMUM_BYTES: usize = 16;

    /// A non-empty code of at most [`Self::MAXIMUM_BYTES`] visible ASCII characters; longer or
    /// other codes are never offered as a search scope.
    #[must_use]
    pub fn new(code: &str) -> Option<Self> {
        let source = code.as_bytes();
        if source.is_empty()
            || source.len() > Self::MAXIMUM_BYTES
            || !source.iter().all(u8::is_ascii_graphic)
        {
            return None;
        }
        let mut bytes = [0; Self::MAXIMUM_BYTES];
        bytes[..source.len()].copy_from_slice(source);
        Some(Self {
            bytes,
            len: u8::try_from(source.len()).ok()?,
        })
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        std::str::from_utf8(&self.bytes[..usize::from(self.len)]).unwrap_or_default()
    }
}

impl std::fmt::Debug for ExchangeCode {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Which markets the symbol menu searches. Providers are named by their registered id.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SymbolSearchScope {
    /// Every available provider, each answering in its own section.
    #[default]
    All,
    Provider(&'static str),
    /// One exchange of one provider, as named by that provider's results.
    Exchange {
        provider: &'static str,
        exchange: ExchangeCode,
    },
}

impl SymbolSearchScope {
    #[must_use]
    pub const fn provider(self) -> Option<&'static str> {
        match self {
            Self::All => None,
            Self::Provider(provider) | Self::Exchange { provider, .. } => Some(provider),
        }
    }

    #[must_use]
    pub const fn exchange(self) -> Option<ExchangeCode> {
        match self {
            Self::Exchange { exchange, .. } => Some(exchange),
            Self::All | Self::Provider(_) => None,
        }
    }

    fn encode(self) -> String {
        match self {
            Self::All => "all".to_string(),
            Self::Provider(provider) => format!("provider:{provider}"),
            Self::Exchange { provider, exchange } => {
                format!("exchange:{provider}:{}", exchange.as_str())
            }
        }
    }

    /// A saved scope naming a provider this build does not register falls back to all.
    fn parse(value: &str) -> Self {
        let registered = |id: &str| {
            aeris_market_providers::built_in_provider_presentations()
                .iter()
                .find(|descriptor| descriptor.id == id)
                .map(|descriptor| descriptor.id)
        };
        let value = value.trim();
        if let Some(provider) = value.strip_prefix("provider:") {
            return registered(provider).map_or(Self::All, Self::Provider);
        }
        if let Some((provider, exchange)) = value
            .strip_prefix("exchange:")
            .and_then(|rest| rest.split_once(':'))
            && let (Some(provider), Some(exchange)) =
                (registered(provider), ExchangeCode::new(exchange))
        {
            return Self::Exchange { provider, exchange };
        }
        Self::All
    }
}

/// Durable shell chrome that follows the user across charts and workspaces.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ChartChromePreferences {
    pub indicator_name_labels_visible: bool,
    pub indicator_value_labels_visible: bool,
    pub indicator_price_lines_visible: bool,
    pub chart_type: ChartType,
    /// Instrument categories the symbol menu searches; at least one is always included.
    pub symbol_search_categories: InstrumentSearchCategories,
    pub symbol_search_scope: SymbolSearchScope,
    pub window_frame: WindowFrame,
    /// The drawing tools sidebar along the left edge of the charts.
    pub drawing_toolbar: ChromeVisibility,
    pub drawing_favorites: DrawingFavorites,
    pub trading_shortcuts: TradingShortcutMode,
    /// The Buy / quantity / Sell bar under each chart's symbol legend.
    pub chart_trade_buttons: ChromeVisibility,
    /// Window-relative logical origin the selected-drawing toolbar was dragged to; `None` is
    /// the default spot.
    pub drawing_context_toolbar_origin: Option<(f32, f32)>,
    /// The window edge glow on a new fill.
    pub fill_glow: ChromeVisibility,
    /// The display-language choice; `System` follows the operating system.
    pub language: LanguagePreference,
    /// Every chart drawing at once, on every pane of every tab. Arming a drawing tool shows
    /// them again.
    pub drawings: ChromeVisibility,
    /// The timeframes starred in the timeframe menu, offered as header buttons.
    pub timeframe_favorites: TimeframeFavorites,
    /// The indicators starred in the indicator menu, listed first there.
    pub indicator_favorites: IndicatorFavorites,
    /// The order template the order ticket attaches to its entries, by its trading owner
    /// number; `None` keeps the ticket's own bracket.
    pub order_template: Option<NonZeroU64>,
    /// The user's changes to the default desktop command shortcuts.
    pub shortcut_overrides: ShortcutOverrides,
    /// The platform theme preset (`Aeris` / `Normal`).
    pub theme_preset: ThemePreset,
    /// The platform color mode (`Light` / `Dark`).
    pub theme_mode: ThemeMode,
}

/// The timeframes the user starred, a bitset over [`ChartInterval::ALL`] so the preferences
/// stay `Copy`. On disk they are the interval labels; unknown labels are skipped so a newer
/// document never fails to load.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TimeframeFavorites(u64);

impl TimeframeFavorites {
    fn bit(interval: ChartInterval) -> u64 {
        ChartInterval::ALL
            .iter()
            .position(|candidate| *candidate == interval)
            .map_or(0, |index| 1_u64 << index)
    }

    #[must_use]
    pub fn contains(self, interval: ChartInterval) -> bool {
        self.0 & Self::bit(interval) != 0
    }

    pub fn toggle(&mut self, interval: ChartInterval) {
        self.0 ^= Self::bit(interval);
    }

    /// The starred timeframes from finest to coarsest.
    pub fn intervals(self) -> impl Iterator<Item = ChartInterval> {
        ChartInterval::ALL
            .into_iter()
            .filter(move |interval| self.contains(*interval))
    }

    fn parse(value: &str) -> Self {
        let mut favorites = Self::default();
        for label in value.split(',').map(str::trim) {
            if let Some(interval) = ChartInterval::ALL
                .into_iter()
                .find(|interval| interval.label() == label)
            {
                favorites.0 |= Self::bit(interval);
            }
        }
        favorites
    }

    fn encode(self) -> String {
        self.intervals()
            .map(ChartInterval::label)
            .collect::<Vec<_>>()
            .join(",")
    }
}

/// Favorite identifiers of the order-flow indicators, in the indicator menu's order. The
/// chart indicators use their durable workspace identifiers.
pub const ORDER_FLOW_FAVORITE_IDENTIFIERS: [&str; 7] = [
    "order_flow.cumulative_delta",
    "order_flow.delta",
    "order_flow.big_trades",
    "order_flow.order_book_depth",
    "order_flow.depth_heatmap",
    "order_flow.open_interest",
    "order_flow.liquidations",
];

const _: () = assert!(
    ORDER_FLOW_FAVORITE_IDENTIFIERS.len() + ChartIndicator::CATALOG_LEN <= u128::BITS as usize,
    "every indicator favorite needs a bit"
);

/// Every indicator the menu can star, in bit order.
fn indicator_favorite_catalog() -> impl Iterator<Item = &'static str> {
    ORDER_FLOW_FAVORITE_IDENTIFIERS
        .into_iter()
        .chain(
            ChartIndicator::ALL
                .into_iter()
                .map(ChartIndicator::identifier),
        )
        .chain(
            BuiltinIndicator::ALL
                .into_iter()
                .map(BuiltinIndicator::identifier),
        )
}

/// The indicators the user starred in the indicator menu, a bitset over the menu's catalog so
/// the preferences stay `Copy`. On disk they are the identifiers; unknown ones are skipped so
/// a newer document never fails to load.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct IndicatorFavorites(u128);

impl IndicatorFavorites {
    fn bit(identifier: &str) -> u128 {
        indicator_favorite_catalog()
            .position(|candidate| candidate == identifier)
            .map_or(0, |index| 1 << index)
    }

    #[must_use]
    pub fn contains(self, identifier: &str) -> bool {
        self.0 & Self::bit(identifier) != 0
    }

    pub fn toggle(&mut self, identifier: &str) {
        self.0 ^= Self::bit(identifier);
    }

    fn parse(value: &str) -> Self {
        Self(
            value
                .split(',')
                .map(str::trim)
                .fold(0, |bits, identifier| bits | Self::bit(identifier)),
        )
    }

    fn encode(self) -> String {
        indicator_favorite_catalog()
            .filter(|identifier| self.contains(identifier))
            .collect::<Vec<_>>()
            .join(",")
    }
}

const STAMP_FAVORITE_PREFIX: &str = "stamp:";

/// The drawing tools the user starred and the floating toolbar that offers them.
///
/// Tools are a fixed bitset (engine wire id for kinds, catalog position for built-in stamps) so
/// the preferences stay `Copy`; on disk they are the engine's stable kind names and stamp keys,
/// and unknown names are skipped so a newer file never fails to load.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DrawingFavorites {
    kinds: [u64; 4],
    stamps: u16,
    pub toolbar_visible: bool,
    /// Window-relative logical origin the toolbar was dragged to; `None` is the default spot.
    pub toolbar_origin: Option<(f32, f32)>,
}

impl Default for DrawingFavorites {
    fn default() -> Self {
        Self {
            kinds: [0; 4],
            stamps: 0,
            toolbar_visible: true,
            toolbar_origin: None,
        }
    }
}

impl DrawingFavorites {
    fn kind_slot(kind: ChartDrawingKind) -> (usize, u64) {
        let id = kind.to_u8();
        (usize::from(id / 64), 1 << (id % 64))
    }

    fn stamp_bit(stamp: ChartDrawingStamp) -> u16 {
        ChartDrawingStamp::ALL
            .iter()
            .position(|candidate| *candidate == stamp)
            .map_or(0, |index| 1 << index)
    }

    #[must_use]
    pub fn contains_kind(&self, kind: ChartDrawingKind) -> bool {
        let (word, bit) = Self::kind_slot(kind);
        self.kinds[word] & bit != 0
    }

    #[must_use]
    pub fn contains_stamp(&self, stamp: ChartDrawingStamp) -> bool {
        self.stamps & Self::stamp_bit(stamp) != 0
    }

    pub fn toggle_kind(&mut self, kind: ChartDrawingKind) {
        let (word, bit) = Self::kind_slot(kind);
        self.kinds[word] ^= bit;
    }

    pub fn toggle_stamp(&mut self, stamp: ChartDrawingStamp) {
        self.stamps ^= Self::stamp_bit(stamp);
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.stamps == 0 && self.kinds.iter().all(|word| *word == 0)
    }

    fn parse_tools(&mut self, value: &str) {
        for name in value.split(',').map(str::trim) {
            if let Some(key) = name.strip_prefix(STAMP_FAVORITE_PREFIX) {
                if let Some(stamp) = ChartDrawingStamp::ALL
                    .into_iter()
                    .find(|stamp| stamp.key() == key)
                    && !self.contains_stamp(stamp)
                {
                    self.toggle_stamp(stamp);
                }
            } else if let Some(kind) = ChartDrawingKind::from_name(name)
                && !self.contains_kind(kind)
            {
                self.toggle_kind(kind);
            }
        }
    }

    fn encode_tools(&self) -> String {
        let kinds = (0..=u8::MAX)
            .filter_map(ChartDrawingKind::from_u8)
            .filter(|kind| self.contains_kind(*kind))
            .map(|kind| kind.name().to_string());
        let stamps = ChartDrawingStamp::ALL
            .into_iter()
            .filter(|stamp| self.contains_stamp(*stamp))
            .map(|stamp| format!("{STAMP_FAVORITE_PREFIX}{}", stamp.key()));
        kinds.chain(stamps).collect::<Vec<_>>().join(",")
    }
}

fn parse_toolbar_origin(value: &str) -> Option<(f32, f32)> {
    let (x, y) = value.split_once(',')?;
    let x = x.trim().parse::<f32>().ok()?;
    let y = y.trim().parse::<f32>().ok()?;
    (x.is_finite() && y.is_finite()).then_some((x, y))
}

/// How the workspace title bar frames the window.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum WindowFrame {
    /// The title bar keeps its row above the workspace.
    #[default]
    Framed,
    /// The title bar leaves the layout and reveals on hover at the top edge.
    Frameless,
}

impl WindowFrame {
    #[must_use]
    pub const fn identifier(self) -> &'static str {
        match self {
            Self::Framed => "framed",
            Self::Frameless => "frameless",
        }
    }

    #[must_use]
    pub fn from_identifier(value: &str) -> Option<Self> {
        match value.trim() {
            "framed" => Some(Self::Framed),
            "frameless" => Some(Self::Frameless),
            _ => None,
        }
    }

    #[must_use]
    pub const fn frameless(self) -> bool {
        matches!(self, Self::Frameless)
    }
}

/// Whether an optional piece of shell chrome is shown.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ChromeVisibility {
    #[default]
    Shown,
    Hidden,
}

impl ChromeVisibility {
    #[must_use]
    pub const fn from_shown(shown: bool) -> Self {
        if shown { Self::Shown } else { Self::Hidden }
    }

    #[must_use]
    pub const fn shown(self) -> bool {
        matches!(self, Self::Shown)
    }
}

/// Whether trading shortcuts ask before they send.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TradingShortcutMode {
    /// Each shortcut opens a confirmation first.
    #[default]
    Confirm,
    /// One-click trading: shortcuts send at once.
    OneClick,
}

impl TradingShortcutMode {
    #[must_use]
    pub const fn identifier(self) -> &'static str {
        match self {
            Self::Confirm => "confirm",
            Self::OneClick => "one_click",
        }
    }

    /// Only the exact one-click identifier skips confirmation; anything else keeps it.
    #[must_use]
    pub fn from_identifier(value: &str) -> Self {
        match value.trim() {
            "one_click" => Self::OneClick,
            _ => Self::Confirm,
        }
    }

    #[must_use]
    pub const fn one_click(self) -> bool {
        matches!(self, Self::OneClick)
    }
}

impl Default for ChartChromePreferences {
    fn default() -> Self {
        let indicator_chrome = ChartIndicatorChrome::default();
        let initial_theme = AerisTheme::initial();
        Self {
            indicator_name_labels_visible: indicator_chrome.name_labels_visible,
            indicator_value_labels_visible: indicator_chrome.value_labels_visible,
            indicator_price_lines_visible: indicator_chrome.price_lines_visible,
            chart_type: ChartType::Candles,
            symbol_search_categories: InstrumentSearchCategories::ALL,
            symbol_search_scope: SymbolSearchScope::All,
            window_frame: WindowFrame::Framed,
            drawing_toolbar: ChromeVisibility::Shown,
            drawing_favorites: DrawingFavorites::default(),
            trading_shortcuts: TradingShortcutMode::Confirm,
            chart_trade_buttons: ChromeVisibility::Shown,
            drawing_context_toolbar_origin: None,
            fill_glow: ChromeVisibility::Shown,
            language: LanguagePreference::System,
            drawings: ChromeVisibility::Shown,
            timeframe_favorites: TimeframeFavorites::default(),
            indicator_favorites: IndicatorFavorites::default(),
            order_template: None,
            shortcut_overrides: ShortcutOverrides::default(),
            theme_preset: initial_theme.preset,
            theme_mode: initial_theme.mode,
        }
    }
}

fn workspace_chrome_point(origin: Option<(f32, f32)>) -> Option<WorkspaceChromePoint> {
    origin.map(|(x, y)| WorkspaceChromePoint { x, y })
}

fn chrome_point_origin(point: Option<&WorkspaceChromePoint>) -> Option<(f32, f32)> {
    let point = point?;
    (point.x.is_finite() && point.y.is_finite()).then_some((point.x, point.y))
}

impl ChartChromePreferences {
    /// Resolves the saved platform theme (preset and color mode).
    #[must_use]
    pub fn theme(&self) -> AerisTheme {
        AerisTheme::resolve(self.theme_preset, self.theme_mode)
    }

    /// The durable workspace-document form of the preferences.
    #[must_use]
    pub fn to_workspace_chrome(&self) -> WorkspaceChromeState {
        WorkspaceChromeState {
            indicator_name_labels_visible: self.indicator_name_labels_visible,
            indicator_value_labels_visible: self.indicator_value_labels_visible,
            indicator_price_lines_visible: self.indicator_price_lines_visible,
            chart_type: self.chart_type.identifier().to_string(),
            symbol_search_futures: self.symbol_search_categories.futures,
            symbol_search_equities: self.symbol_search_categories.equities,
            symbol_search_scope: self.symbol_search_scope.encode(),
            window_frame: self.window_frame.identifier().to_string(),
            drawing_toolbar_visible: self.drawing_toolbar.shown(),
            drawing_favorites: self.drawing_favorites.encode_tools(),
            drawing_favorites_toolbar_visible: self.drawing_favorites.toolbar_visible,
            drawing_favorites_origin: workspace_chrome_point(self.drawing_favorites.toolbar_origin),
            trading_shortcuts: self.trading_shortcuts.identifier().to_string(),
            chart_trade_buttons_visible: self.chart_trade_buttons.shown(),
            drawing_context_toolbar_origin: workspace_chrome_point(
                self.drawing_context_toolbar_origin,
            ),
            fill_glow_off: !self.fill_glow.shown(),
            language: self.language.identifier().to_string(),
            drawings_hidden: !self.drawings.shown(),
            timeframe_favorites: self.timeframe_favorites.encode(),
            indicator_favorites: self.indicator_favorites.encode(),
            order_template: self
                .order_template
                .map_or_default(aeris_trading_runtime::order_template_id),
            shortcut_overrides: self.shortcut_overrides.to_workspace(),
            theme_preset: self.theme_preset.id().to_string(),
            theme_mode: self.theme_mode.label().to_string(),
        }
    }

    /// Restores the preferences from their document form; missing or unrecognized values
    /// fall back to the defaults, exactly like the legacy key=value parser.
    #[must_use]
    pub fn from_workspace_chrome(state: Option<&WorkspaceChromeState>) -> Self {
        let mut preferences = Self::default();
        let Some(state) = state else {
            return preferences;
        };
        preferences.indicator_name_labels_visible = state.indicator_name_labels_visible;
        preferences.indicator_value_labels_visible = state.indicator_value_labels_visible;
        preferences.indicator_price_lines_visible = state.indicator_price_lines_visible;
        if let Some(chart_type) = ChartType::from_identifier(&state.chart_type) {
            preferences.chart_type = chart_type;
        }
        preferences.symbol_search_categories = InstrumentSearchCategories {
            futures: state.symbol_search_futures,
            equities: state.symbol_search_equities,
        };
        // A search that excludes every category would never return anything.
        if !preferences.symbol_search_categories.futures
            && !preferences.symbol_search_categories.equities
        {
            preferences.symbol_search_categories = InstrumentSearchCategories::ALL;
        }
        preferences.symbol_search_scope = SymbolSearchScope::parse(&state.symbol_search_scope);
        if let Some(window_frame) = WindowFrame::from_identifier(&state.window_frame) {
            preferences.window_frame = window_frame;
        }
        preferences.drawing_toolbar = ChromeVisibility::from_shown(state.drawing_toolbar_visible);
        let mut favorites = DrawingFavorites {
            toolbar_visible: state.drawing_favorites_toolbar_visible,
            toolbar_origin: chrome_point_origin(state.drawing_favorites_origin.as_ref()),
            ..DrawingFavorites::default()
        };
        favorites.parse_tools(&state.drawing_favorites);
        preferences.drawing_favorites = favorites;
        preferences.trading_shortcuts =
            TradingShortcutMode::from_identifier(&state.trading_shortcuts);
        preferences.chart_trade_buttons =
            ChromeVisibility::from_shown(state.chart_trade_buttons_visible);
        preferences.drawing_context_toolbar_origin =
            chrome_point_origin(state.drawing_context_toolbar_origin.as_ref());
        preferences.fill_glow = ChromeVisibility::from_shown(!state.fill_glow_off);
        preferences.language = LanguagePreference::from_identifier(&state.language);
        preferences.drawings = ChromeVisibility::from_shown(!state.drawings_hidden);
        preferences.timeframe_favorites = TimeframeFavorites::parse(&state.timeframe_favorites);
        preferences.indicator_favorites = IndicatorFavorites::parse(&state.indicator_favorites);
        preferences.order_template =
            aeris_trading_runtime::order_template_key(&state.order_template);
        preferences.shortcut_overrides = ShortcutOverrides::from_workspace(
            &state.shortcut_overrides,
            &aeris_chart_integration::chart_keystrokes(),
        );
        if let Some(preset) = ThemePreset::from_id(state.theme_preset.trim()) {
            preferences.theme_preset = preset;
        }
        if let Some(mode) = ThemeMode::from_label(&state.theme_mode) {
            preferences.theme_mode = mode;
        }
        preferences
    }
}

/// Per-desktop durable state paths. Chart chrome preferences persist inside the workspace
/// document through the one workspace writer; the legacy chart-chrome file is read once by
/// the schema 4 migration fold and never written again.
#[derive(Clone)]
pub struct DesktopPersistence {
    root: PathBuf,
    reports: PathBuf,
}

impl DesktopPersistence {
    /// Paths under one data root; trading reports stay in its `reports` folder until
    /// [`Self::with_reports_directory`] names a folder the user browses.
    #[must_use]
    pub fn new(root: PathBuf) -> Self {
        let reports = root.join("reports");
        Self { root, reports }
    }

    /// Saves trading reports in `reports` instead of the data root.
    #[must_use]
    pub fn with_reports_directory(mut self, reports: PathBuf) -> Self {
        self.reports = reports;
        self
    }

    /// The instance's data root, which holds every durable file of this desktop.
    #[must_use]
    pub fn data_root(&self) -> &Path {
        &self.root
    }

    #[must_use]
    pub fn workspace_path(&self) -> PathBuf {
        self.root.join("workspace-state.pb")
    }

    /// Folder of the trading reports this instance generates.
    #[must_use]
    pub fn reports_directory(&self) -> PathBuf {
        self.reports.clone()
    }
}

/// The legacy chart-chrome key=value file under one desktop data root.
#[must_use]
pub fn chart_chrome_path(root: &Path) -> PathBuf {
    root.join("desktop").join("chart-chrome")
}

fn parse_chrome_flag(value: &str) -> bool {
    value.trim() != "0"
}

#[must_use]
pub fn parse_chart_chrome_preferences(contents: &str) -> ChartChromePreferences {
    let mut preferences = ChartChromePreferences::default();
    let mut names_from_split_key = false;
    let mut values_from_split_key = false;
    for line in contents.lines() {
        if let Some(value) = line.strip_prefix("indicator_name_labels=") {
            preferences.indicator_name_labels_visible = parse_chrome_flag(value);
            names_from_split_key = true;
        } else if let Some(value) = line.strip_prefix("indicator_value_labels=") {
            preferences.indicator_value_labels_visible = parse_chrome_flag(value);
            values_from_split_key = true;
        } else if let Some(value) = line.strip_prefix("indicator_labels=") {
            let visible = parse_chrome_flag(value);
            if !names_from_split_key {
                preferences.indicator_name_labels_visible = visible;
            }
            if !values_from_split_key {
                preferences.indicator_value_labels_visible = visible;
            }
        } else if let Some(value) = line.strip_prefix("indicator_price_lines=") {
            preferences.indicator_price_lines_visible = parse_chrome_flag(value);
        } else if let Some(value) = line.strip_prefix("chart_type=")
            && let Some(chart_type) = ChartType::from_identifier(value)
        {
            preferences.chart_type = chart_type;
        } else if let Some(value) = line.strip_prefix("symbol_search_futures=") {
            preferences.symbol_search_categories.futures = parse_chrome_flag(value);
        } else if let Some(value) = line.strip_prefix("symbol_search_equities=") {
            preferences.symbol_search_categories.equities = parse_chrome_flag(value);
        } else if let Some(value) = line.strip_prefix("symbol_search_scope=") {
            preferences.symbol_search_scope = SymbolSearchScope::parse(value);
        } else if let Some(value) = line.strip_prefix("window_frame=")
            && let Some(window_frame) = WindowFrame::from_identifier(value)
        {
            preferences.window_frame = window_frame;
        } else if let Some(value) = line.strip_prefix("drawing_toolbar=") {
            preferences.drawing_toolbar = ChromeVisibility::from_shown(parse_chrome_flag(value));
        } else if let Some(value) = line.strip_prefix("drawing_favorites=") {
            preferences.drawing_favorites.parse_tools(value);
        } else if let Some(value) = line.strip_prefix("drawing_favorites_toolbar=") {
            preferences.drawing_favorites.toolbar_visible = parse_chrome_flag(value);
        } else if let Some(value) = line.strip_prefix("drawing_favorites_origin=") {
            preferences.drawing_favorites.toolbar_origin = parse_toolbar_origin(value);
        } else if let Some(value) = line.strip_prefix("trading_shortcuts=") {
            preferences.trading_shortcuts = TradingShortcutMode::from_identifier(value);
        } else if let Some(value) = line.strip_prefix("chart_trade_buttons=") {
            preferences.chart_trade_buttons =
                ChromeVisibility::from_shown(parse_chrome_flag(value));
        } else if let Some(value) = line.strip_prefix("drawing_context_toolbar_origin=") {
            preferences.drawing_context_toolbar_origin = parse_toolbar_origin(value);
        }
    }
    // A search that excludes every category would never return anything.
    if !preferences.symbol_search_categories.futures
        && !preferences.symbol_search_categories.equities
    {
        preferences.symbol_search_categories = InstrumentSearchCategories::ALL;
    }
    preferences
}

#[cfg(test)]
mod tests {
    use super::{
        ChartChromePreferences, ChromeVisibility, DesktopPersistence, DrawingFavorites,
        ExchangeCode, INDICATOR_SPECS, IndicatorFavorites, IndicatorKind, IndicatorLocation,
        IndicatorParameters, InstrumentSearchCategories, SymbolSearchScope, TimeframeFavorites,
        TradingShortcutMode, WindowFrame, chart_chrome_path, filter_indicator_specs,
        indicator_search_key, parse_chart_chrome_preferences,
    };
    use crate::command_registry::ShortcutOverrides;
    use aeris_chart_integration::{ChartDrawingKind, ChartDrawingStamp, ChartType};
    use aeris_contracts::{WorkspaceChromePoint, WorkspaceChromeState};
    use aeris_design_system::{AerisTheme, ThemeMode, ThemePreset};
    use aeris_market_data::ChartInterval;
    use std::num::NonZeroU64;
    use std::path::PathBuf;

    #[test]
    fn persistence_paths_stay_under_the_instance_data_root() {
        let root = PathBuf::from("aeris-root");
        let persistence = DesktopPersistence::new(root.clone());
        assert_eq!(
            persistence.workspace_path(),
            root.join("workspace-state.pb")
        );
        assert_eq!(persistence.reports_directory(), root.join("reports"));
        let downloads = PathBuf::from("Downloads").join("Aeris Reports");
        let browsed = persistence
            .clone()
            .with_reports_directory(downloads.clone());
        assert_eq!(browsed.reports_directory(), downloads);
        assert_eq!(
            browsed.workspace_path(),
            root.join("workspace-state.pb"),
            "the workspace stays in the data root"
        );
        assert_eq!(
            chart_chrome_path(&root),
            root.join("desktop").join("chart-chrome"),
            "the migration fold reads the legacy chrome file from its released location"
        );
    }

    fn starred_trend_line_and_star() -> DrawingFavorites {
        let mut favorites = DrawingFavorites::default();
        favorites.toggle_kind(ChartDrawingKind::TrendLine);
        favorites.toggle_stamp(ChartDrawingStamp::Star);
        favorites
    }

    #[test]
    fn drawing_favorites_toggle_and_survive_unknown_or_duplicate_names() {
        let mut favorites = DrawingFavorites::default();
        assert!(favorites.is_empty());
        assert!(favorites.toolbar_visible, "a first star shows the toolbar");
        for kind in (0..=u8::MAX).filter_map(ChartDrawingKind::from_u8) {
            favorites.toggle_kind(kind);
            assert!(favorites.contains_kind(kind), "{}", kind.name());
            favorites.toggle_kind(kind);
            assert!(!favorites.contains_kind(kind), "{}", kind.name());
        }
        for stamp in ChartDrawingStamp::ALL {
            favorites.toggle_stamp(stamp);
            assert!(favorites.contains_stamp(stamp));
        }
        assert!(!favorites.is_empty());

        let parsed = parse_chart_chrome_preferences(
            "drawing_favorites=stamp:star, trend_line,future_tool,trend_line,stamp:unknown\n\
             drawing_favorites_origin=NaN,4\n",
        )
        .drawing_favorites;
        assert_eq!(parsed, starred_trend_line_and_star());
        assert_eq!(
            parse_chart_chrome_preferences("drawing_favorites_origin=-12.5, 300\n")
                .drawing_favorites
                .toolbar_origin,
            Some((-12.5, 300.0))
        );
    }

    #[test]
    fn catalog_order_matches_the_platform_menu() {
        assert_eq!(
            INDICATOR_SPECS.map(|spec| spec.kind),
            [
                IndicatorKind::Sma,
                IndicatorKind::Ema,
                IndicatorKind::BollingerBands,
                IndicatorKind::Vwap,
                IndicatorKind::VolumeProfile,
                IndicatorKind::SessionVolumeProfile,
                IndicatorKind::Volume,
                IndicatorKind::Rsi,
                IndicatorKind::Macd,
                IndicatorKind::Stochastic,
                IndicatorKind::Atr,
            ]
        );
    }

    #[test]
    fn catalog_preserves_supported_defaults_and_locations() {
        assert_eq!(
            INDICATOR_SPECS.map(|spec| spec.parameters),
            [
                IndicatorParameters::Period { period: 20 },
                IndicatorParameters::Period { period: 20 },
                IndicatorParameters::BollingerBands {
                    period: 20,
                    deviation: 2,
                },
                IndicatorParameters::None,
                IndicatorParameters::None,
                IndicatorParameters::None,
                IndicatorParameters::None,
                IndicatorParameters::Period { period: 14 },
                IndicatorParameters::Macd {
                    fast_period: 12,
                    slow_period: 26,
                    signal_period: 9,
                },
                IndicatorParameters::Stochastic {
                    k_period: 14,
                    d_period: 3,
                },
                IndicatorParameters::Period { period: 14 },
            ]
        );
        assert!(
            INDICATOR_SPECS[..6]
                .iter()
                .all(|spec| spec.location == IndicatorLocation::MainChartOverlay)
        );
        assert!(
            INDICATOR_SPECS[7..]
                .iter()
                .all(|spec| spec.location == IndicatorLocation::OscillatorPane)
        );
    }

    #[test]
    fn filtering_is_trimmed_case_insensitive_and_ordered() {
        assert_eq!(
            filter_indicator_specs("  mAcD  ")
                .into_iter()
                .map(|spec| spec.kind)
                .collect::<Vec<_>>(),
            vec![IndicatorKind::Macd]
        );
        assert_eq!(
            filter_indicator_specs("oscillator")
                .into_iter()
                .map(|spec| spec.kind)
                .collect::<Vec<_>>(),
            vec![
                IndicatorKind::Rsi,
                IndicatorKind::Macd,
                IndicatorKind::Stochastic,
                IndicatorKind::Atr,
            ]
        );
        assert_eq!(filter_indicator_specs("").len(), INDICATOR_SPECS.len());
        assert_eq!(
            filter_indicator_specs("moving-average")
                .into_iter()
                .map(|spec| spec.kind)
                .collect::<Vec<_>>(),
            vec![IndicatorKind::Sma, IndicatorKind::Ema]
        );
    }

    #[test]
    fn indicator_search_ignores_case_spacing_and_punctuation() {
        let label = indicator_search_key("Order book on chart (DOM)");
        for query in [
            "Orderbook",
            "order book",
            "ORDER-BOOK",
            "book on chart",
            "(dom)",
        ] {
            assert!(
                label.contains(&indicator_search_key(query)),
                "{query:?} finds the order book"
            );
        }
        assert!(!label.contains(&indicator_search_key("heatmap")));
    }

    #[test]
    fn symbol_search_scope_parses_only_registered_providers_and_valid_exchanges() {
        let defaults = parse_chart_chrome_preferences("");
        assert_eq!(defaults.symbol_search_scope, SymbolSearchScope::All);
        for (saved, scope) in [
            (
                "symbol_search_scope=provider:hyperliquid\n",
                SymbolSearchScope::Provider("hyperliquid"),
            ),
            (
                "symbol_search_scope=provider:unknown\n",
                SymbolSearchScope::All,
            ),
            (
                "symbol_search_scope=exchange:rithmic:\n",
                SymbolSearchScope::All,
            ),
            (
                "symbol_search_scope=exchange:rithmic:CME GLOBEX\n",
                SymbolSearchScope::All,
            ),
            ("symbol_search_scope=garbage\n", SymbolSearchScope::All),
        ] {
            assert_eq!(
                parse_chart_chrome_preferences(saved).symbol_search_scope,
                scope,
                "{saved}"
            );
        }
        assert!(ExchangeCode::new(&"X".repeat(ExchangeCode::MAXIMUM_BYTES + 1)).is_none());
    }

    fn hidden_chrome_preferences() -> ChartChromePreferences {
        ChartChromePreferences {
            indicator_name_labels_visible: false,
            indicator_value_labels_visible: true,
            indicator_price_lines_visible: false,
            chart_type: ChartType::Bars,
            symbol_search_categories: InstrumentSearchCategories {
                futures: true,
                equities: false,
            },
            symbol_search_scope: SymbolSearchScope::Exchange {
                provider: "rithmic",
                exchange: ExchangeCode::new("CBOT").expect("exchange code"),
            },
            window_frame: WindowFrame::Frameless,
            drawing_toolbar: ChromeVisibility::Hidden,
            drawing_favorites: DrawingFavorites {
                toolbar_visible: false,
                toolbar_origin: Some((120.5, 80.0)),
                ..starred_trend_line_and_star()
            },
            trading_shortcuts: TradingShortcutMode::OneClick,
            chart_trade_buttons: ChromeVisibility::Hidden,
            drawing_context_toolbar_origin: Some((640.0, 96.5)),
            fill_glow: ChromeVisibility::Shown,
            language: crate::language::LanguagePreference::System,
            drawings: ChromeVisibility::Shown,
            timeframe_favorites: TimeframeFavorites::default(),
            indicator_favorites: IndicatorFavorites::default(),
            order_template: NonZeroU64::new(0x2a),
            shortcut_overrides: ShortcutOverrides::default(),
            theme_preset: ThemePreset::Normal,
            theme_mode: ThemeMode::Light,
        }
    }

    #[test]
    fn chart_chrome_preferences_parse_from_the_legacy_file() {
        let defaults = parse_chart_chrome_preferences("");
        assert!(defaults.indicator_name_labels_visible);
        assert!(defaults.indicator_value_labels_visible);
        assert!(
            !defaults.indicator_price_lines_visible,
            "indicator price lines follow the Aeris Charts default and start hidden"
        );
        assert_eq!(defaults.chart_type, ChartType::Candles);
        let legacy = parse_chart_chrome_preferences("indicator_labels=0\n");
        assert!(!legacy.indicator_name_labels_visible);
        assert!(!legacy.indicator_value_labels_visible);
        assert!(!legacy.indicator_price_lines_visible);
        assert_eq!(legacy.chart_type, ChartType::Candles);
        let mixed = parse_chart_chrome_preferences(
            "indicator_labels=0\nindicator_name_labels=1\nindicator_value_labels=0\nindicator_price_lines=0\nchart_type=line\n",
        );
        assert!(mixed.indicator_name_labels_visible);
        assert!(!mixed.indicator_value_labels_visible);
        assert!(!mixed.indicator_price_lines_visible);
        assert_eq!(mixed.chart_type, ChartType::Line);
        // The legacy file predates order templates and saved theme preferences.
        let initial_theme = AerisTheme::initial();
        let hidden = ChartChromePreferences {
            order_template: None,
            theme_preset: initial_theme.preset,
            theme_mode: initial_theme.mode,
            ..hidden_chrome_preferences()
        };
        assert_eq!(
            parse_chart_chrome_preferences(
                "indicator_name_labels=0\nindicator_value_labels=1\nindicator_price_lines=0\nchart_type=bars\nsymbol_search_futures=1\nsymbol_search_equities=0\nsymbol_search_scope=exchange:rithmic:CBOT\nwindow_frame=frameless\ndrawing_toolbar=0\ndrawing_favorites=trend_line,stamp:star\ndrawing_favorites_toolbar=0\ntrading_shortcuts=one_click\nchart_trade_buttons=0\ndrawing_favorites_origin=120.5,80\ndrawing_context_toolbar_origin=640,96.5\n"
            ),
            hidden,
            "the legacy key=value file parses to the same preferences"
        );
        assert_eq!(defaults.drawing_context_toolbar_origin, None);
        assert_eq!(
            defaults.trading_shortcuts,
            TradingShortcutMode::Confirm,
            "trading shortcuts ask first by default"
        );
        assert_eq!(
            parse_chart_chrome_preferences("trading_shortcuts=1\n").trading_shortcuts,
            TradingShortcutMode::Confirm,
            "only the exact one-click identifier skips confirmation"
        );
        assert_eq!(defaults.window_frame, WindowFrame::Framed);
        assert!(
            defaults.drawing_toolbar.shown() && defaults.chart_trade_buttons.shown(),
            "a file without the keys keeps the drawing toolbar and trade buttons shown"
        );
        assert_eq!(
            parse_chart_chrome_preferences("window_frame=unknown\n").window_frame,
            WindowFrame::Framed,
            "an unrecognized frame keeps the framed default"
        );
        assert_eq!(
            defaults.symbol_search_categories,
            InstrumentSearchCategories::ALL
        );
        assert_eq!(
            parse_chart_chrome_preferences("symbol_search_futures=0\nsymbol_search_equities=0\n")
                .symbol_search_categories,
            InstrumentSearchCategories::ALL,
            "excluding every category falls back to all"
        );
    }

    #[test]
    fn the_fill_glow_stays_on_for_documents_written_before_it_existed() {
        let restored =
            ChartChromePreferences::from_workspace_chrome(Some(&WorkspaceChromeState::default()));
        assert!(restored.fill_glow.shown());
        let off = ChartChromePreferences {
            fill_glow: ChromeVisibility::Hidden,
            ..ChartChromePreferences::default()
        };
        let state = off.to_workspace_chrome();
        assert!(state.fill_glow_off);
        assert_eq!(
            ChartChromePreferences::from_workspace_chrome(Some(&state)).fill_glow,
            ChromeVisibility::Hidden
        );
    }

    #[test]
    fn drawings_stay_shown_for_documents_written_before_they_could_be_hidden() {
        let restored =
            ChartChromePreferences::from_workspace_chrome(Some(&WorkspaceChromeState::default()));
        assert!(restored.drawings.shown());
        assert!(ChartChromePreferences::default().drawings.shown());
        let hidden = ChartChromePreferences {
            drawings: ChromeVisibility::Hidden,
            ..ChartChromePreferences::default()
        };
        let state = hidden.to_workspace_chrome();
        assert!(state.drawings_hidden);
        assert_eq!(
            ChartChromePreferences::from_workspace_chrome(Some(&state)).drawings,
            ChromeVisibility::Hidden
        );
    }

    #[test]
    fn indicator_favorites_round_trip_by_identifier_and_skip_unknown_ones() {
        let mut favorites = IndicatorFavorites::default();
        favorites.toggle("mfi");
        favorites.toggle("sma");
        favorites.toggle("order_flow.big_trades");
        let state = ChartChromePreferences {
            indicator_favorites: favorites,
            ..ChartChromePreferences::default()
        }
        .to_workspace_chrome();
        assert_eq!(
            state.indicator_favorites, "order_flow.big_trades,sma,mfi",
            "the menu's order: order flow, the chart indicators, then the built-ins"
        );
        assert_eq!(
            ChartChromePreferences::from_workspace_chrome(Some(&state)).indicator_favorites,
            favorites
        );
        let restored = IndicatorFavorites::parse(" rsi , retired,rsi");
        assert!(restored.contains("rsi"));
        assert!(!restored.contains("retired"));
        assert_eq!(restored.encode(), "rsi");
        favorites.toggle("sma");
        assert!(!favorites.contains("sma"));
        assert!(favorites.contains("mfi"));
    }

    #[test]
    fn timeframe_favorites_round_trip_by_label_and_skip_unknown_ones() {
        let mut favorites = TimeframeFavorites::default();
        favorites.toggle(ChartInterval::Hour1);
        favorites.toggle(ChartInterval::Minute5);
        favorites.toggle(ChartInterval::Month1);
        let state = ChartChromePreferences {
            timeframe_favorites: favorites,
            ..ChartChromePreferences::default()
        }
        .to_workspace_chrome();
        assert_eq!(state.timeframe_favorites, "5m,1h,1M");
        assert_eq!(
            ChartChromePreferences::from_workspace_chrome(Some(&state)).timeframe_favorites,
            favorites
        );
        let restored = TimeframeFavorites::parse(" 1m , 7m,1m,1M");
        assert_eq!(
            restored.intervals().collect::<Vec<_>>(),
            [ChartInterval::Minute1, ChartInterval::Month1],
            "minutes and months stay apart and unknown labels are skipped"
        );
        favorites.toggle(ChartInterval::Hour1);
        assert!(!favorites.contains(ChartInterval::Hour1));
        assert!(
            ChartChromePreferences::from_workspace_chrome(Some(&WorkspaceChromeState::default()))
                .timeframe_favorites
                .intervals()
                .next()
                .is_none()
        );
    }

    #[test]
    fn chart_chrome_preferences_convert_to_and_from_the_workspace_document() {
        let hidden = hidden_chrome_preferences();
        let state = hidden.to_workspace_chrome();
        assert_eq!(
            state,
            WorkspaceChromeState {
                indicator_name_labels_visible: false,
                indicator_value_labels_visible: true,
                indicator_price_lines_visible: false,
                chart_type: "bars".to_string(),
                symbol_search_futures: true,
                symbol_search_equities: false,
                symbol_search_scope: "exchange:rithmic:CBOT".to_string(),
                window_frame: "frameless".to_string(),
                drawing_toolbar_visible: false,
                drawing_favorites: "trend_line,stamp:star".to_string(),
                drawing_favorites_toolbar_visible: false,
                drawing_favorites_origin: Some(WorkspaceChromePoint { x: 120.5, y: 80.0 }),
                trading_shortcuts: "one_click".to_string(),
                chart_trade_buttons_visible: false,
                drawing_context_toolbar_origin: Some(WorkspaceChromePoint { x: 640.0, y: 96.5 }),
                fill_glow_off: false,
                language: "system".to_string(),
                drawings_hidden: false,
                timeframe_favorites: String::new(),
                indicator_favorites: String::new(),
                order_template: "user-2a".to_string(),
                shortcut_overrides: Vec::new(),
                theme_preset: "normal".to_string(),
                theme_mode: "light".to_string(),
            },
            "the document form keeps the legacy identifiers"
        );
        assert_eq!(
            ChartChromePreferences::from_workspace_chrome(Some(&state)),
            hidden
        );
        assert_eq!(
            ChartChromePreferences::from_workspace_chrome(None),
            ChartChromePreferences::default()
        );
        let marked_line = ChartChromePreferences {
            chart_type: ChartType::LineWithMarkers,
            ..hidden
        };
        assert_eq!(
            ChartChromePreferences::from_workspace_chrome(Some(&marked_line.to_workspace_chrome())),
            marked_line
        );
    }

    #[test]
    fn language_preference_round_trips_and_unknown_identifiers_follow_the_system() {
        use crate::language::LanguagePreference;
        for preference in LanguagePreference::ALL {
            let preferences = ChartChromePreferences {
                language: preference,
                ..ChartChromePreferences::default()
            };
            assert_eq!(
                ChartChromePreferences::from_workspace_chrome(Some(
                    &preferences.to_workspace_chrome()
                ))
                .language,
                preference
            );
        }
        for unknown in ["", "klingon"] {
            let mut state = ChartChromePreferences::default().to_workspace_chrome();
            state.language = unknown.to_string();
            assert_eq!(
                ChartChromePreferences::from_workspace_chrome(Some(&state)).language,
                LanguagePreference::System
            );
        }
    }

    #[test]
    fn theme_preference_round_trips_and_unknown_identifiers_fall_back_to_initial() {
        for preset in ThemePreset::ALL {
            for mode in [ThemeMode::Light, ThemeMode::Dark] {
                let preferences = ChartChromePreferences {
                    theme_preset: preset,
                    theme_mode: mode,
                    ..ChartChromePreferences::default()
                };
                let restored = ChartChromePreferences::from_workspace_chrome(Some(
                    &preferences.to_workspace_chrome(),
                ));
                assert_eq!(restored.theme_preset, preset);
                assert_eq!(restored.theme_mode, mode);
                assert_eq!(restored.theme(), AerisTheme::resolve(preset, mode));
            }
        }
        let initial = AerisTheme::initial();
        for (preset, mode) in [("", ""), ("unknown", "sepia")] {
            let mut state = ChartChromePreferences::default().to_workspace_chrome();
            state.theme_preset = preset.to_string();
            state.theme_mode = mode.to_string();
            let restored = ChartChromePreferences::from_workspace_chrome(Some(&state));
            assert_eq!(restored.theme(), initial);
        }
    }

    #[test]
    fn the_selected_order_template_round_trips_and_anything_else_selects_none() {
        let restored =
            ChartChromePreferences::from_workspace_chrome(Some(&WorkspaceChromeState::default()));
        assert_eq!(restored.order_template, None);
        let selected = ChartChromePreferences {
            order_template: NonZeroU64::new(0x2a),
            ..ChartChromePreferences::default()
        };
        assert_eq!(
            ChartChromePreferences::from_workspace_chrome(Some(&selected.to_workspace_chrome()))
                .order_template,
            NonZeroU64::new(0x2a)
        );
        for foreign in ["managed-bracket", "user-", "user-0", "user-2A"] {
            let mut state = ChartChromePreferences::default().to_workspace_chrome();
            state.order_template = foreign.to_string();
            assert_eq!(
                ChartChromePreferences::from_workspace_chrome(Some(&state)).order_template,
                None,
                "{foreign}"
            );
        }
    }

    #[test]
    fn shortcut_overrides_round_trip_through_the_workspace_document() {
        use crate::command_registry::{CommandId, ShortcutChord, ShortcutOverride};
        use aeris_contracts::WorkspaceShortcutOverrideState;
        let chart_keys = aeris_chart_integration::chart_keystrokes();
        let defaults = ChartChromePreferences::default();
        assert_eq!(
            defaults.to_workspace_chrome().shortcut_overrides,
            Vec::<WorkspaceShortcutOverrideState>::new()
        );
        let buy = ShortcutChord::named("f2").shift();
        let overrides = defaults
            .shortcut_overrides
            .bind(CommandId::BuyMarket, buy, &chart_keys)
            .expect("Shift+F2 is free")
            .unbind(CommandId::KillSwitch);
        let changed = ChartChromePreferences {
            shortcut_overrides: overrides,
            ..defaults
        };
        let state = changed.to_workspace_chrome();
        assert_eq!(
            state.shortcut_overrides,
            [
                WorkspaceShortcutOverrideState {
                    command: "buy_market".to_string(),
                    chord: "shift-f2".to_string(),
                },
                WorkspaceShortcutOverrideState {
                    command: "kill_switch".to_string(),
                    chord: String::new(),
                },
            ]
        );
        let decoded = <WorkspaceChromeState as prost::Message>::decode(
            prost::Message::encode_to_vec(&state).as_slice(),
        )
        .expect("the chrome section decodes");
        assert_eq!(decoded, state, "the overrides survive the saved document");
        let restored = ChartChromePreferences::from_workspace_chrome(Some(&decoded));
        assert_eq!(restored, changed);
        assert_eq!(
            restored.shortcut_overrides.get(CommandId::BuyMarket),
            Some(ShortcutOverride::Chord(buy))
        );
        assert_eq!(
            restored.shortcut_overrides.chords(CommandId::KillSwitch),
            Vec::<ShortcutChord>::new()
        );
        assert_eq!(
            ChartChromePreferences::from_workspace_chrome(Some(&WorkspaceChromeState::default()))
                .shortcut_overrides,
            defaults.shortcut_overrides,
            "a document written before shortcut overrides keeps the default keys"
        );
    }
}
