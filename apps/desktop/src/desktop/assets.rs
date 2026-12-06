use aeris_chart_integration::ChartDrawingStamp;
use gpui::{AssetSource, Result, SharedString};
use std::borrow::Cow;

const DRAWING_ASSET_PREFIX: &str = "aeris/icons/drawing/";
const STAMP_ASSET_PREFIX: &str = "aeris/icons/stamp/";
const UI_ASSET_PREFIX: &str = "aeris/icons/ui/";
const SERIES_ASSET_PREFIX: &str = "aeris/icons/series/";
const BRAND_ASSET_PREFIX: &str = "aeris/brand/";
const EXCHANGE_ASSET_PREFIX: &str = "aeris/exchange_logo/";
const PROVIDER_ASSET_PREFIX: &str = "aeris/provider_logo/";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UiIcon {
    Add,
    ArrowLeft,
    ArrowRightDouble,
    ArrowRight,
    Camera,
    Close,
    CloseBold,
    Chart,
    CheckIcon,
    ChevronDown,
    ChevronUp,
    Copy,
    CopySuccess,
    DataPanel,
    Download,
    Trash,
    EraserIcon,
    Failure,
    Lock,
    Minus,
    Moon,
    Redo,
    Refresh,
    RefreshV2,
    Search,
    Settings,
    SidebarLeft,
    SplitSideBySide,
    SplitStacked,
    Sun,
    Undo,
    View,
    ViewOff,
    WindowClose,
    WindowMaximize,
    WindowMinimize,
    WindowRestore,
    Loader,
    Info,
    Keyboard,
    SignOut,
    User,
    Star,
    StarFilled,
    Tick,
    Unlock,
    More,
    Template,
    OrderBook,
    OrderEntry,
    TimeSales,
    Watchlist,
    Flag,
    FlagFilled,
    /// The filled flag drawn flush with the left of its box, for the watchlist row edge;
    /// buttons and menus use the centered `FlagFilled`.
    FlagEdge,
    Scissor,
    Play,
    Pause,
    Next,
    Previous,
    CancelCircle,
    JumpToEnd,
    Notification,
    CodeSquare,
    Assistant,
    ArrowUp,
    StopSquare,
}

impl UiIcon {
    pub const ALL: [Self; 67] = [
        Self::Add,
        Self::ArrowLeft,
        Self::ArrowRightDouble,
        Self::ArrowRight,
        Self::Camera,
        Self::Close,
        Self::CloseBold,
        Self::Chart,
        Self::CheckIcon,
        Self::ChevronDown,
        Self::ChevronUp,
        Self::Copy,
        Self::CopySuccess,
        Self::DataPanel,
        Self::Download,
        Self::Trash,
        Self::EraserIcon,
        Self::Failure,
        Self::Lock,
        Self::Minus,
        Self::Moon,
        Self::Redo,
        Self::Refresh,
        Self::RefreshV2,
        Self::Search,
        Self::Settings,
        Self::SidebarLeft,
        Self::SplitSideBySide,
        Self::SplitStacked,
        Self::Sun,
        Self::Undo,
        Self::View,
        Self::ViewOff,
        Self::WindowClose,
        Self::WindowMaximize,
        Self::WindowMinimize,
        Self::WindowRestore,
        Self::Loader,
        Self::Info,
        Self::Keyboard,
        Self::SignOut,
        Self::User,
        Self::Star,
        Self::StarFilled,
        Self::Tick,
        Self::Unlock,
        Self::More,
        Self::Template,
        Self::OrderBook,
        Self::OrderEntry,
        Self::TimeSales,
        Self::Watchlist,
        Self::Flag,
        Self::FlagFilled,
        Self::FlagEdge,
        Self::Scissor,
        Self::Play,
        Self::Pause,
        Self::Next,
        Self::Previous,
        Self::CancelCircle,
        Self::JumpToEnd,
        Self::Notification,
        Self::CodeSquare,
        Self::Assistant,
        Self::ArrowUp,
        Self::StopSquare,
    ];

    #[must_use]
    pub fn path(self) -> SharedString {
        SharedString::new_static(match self {
            Self::Add => "aeris/icons/ui/add.svg",
            Self::ArrowLeft => "aeris/icons/ui/arrow-left.svg",
            Self::ArrowRightDouble => "aeris/icons/ui/arrow-right-double.svg",
            Self::ArrowRight => "aeris/icons/ui/arrow-right.svg",
            Self::Camera => "aeris/icons/ui/camera.svg",
            Self::Close => "aeris/icons/ui/close.svg",
            Self::CloseBold => "aeris/icons/ui/close-bold.svg",
            Self::Chart => "aeris/icons/ui/chart.svg",
            Self::CheckIcon => "aeris/icons/ui/check.svg",
            Self::ChevronDown => "aeris/icons/ui/chevron-down.svg",
            Self::ChevronUp => "aeris/icons/ui/chevron-up.svg",
            Self::Copy => "aeris/icons/ui/copy.svg",
            Self::CopySuccess => "aeris/icons/ui/copy-success.svg",
            Self::DataPanel => "aeris/icons/ui/data-panel.svg",
            Self::Download => "aeris/icons/ui/download.svg",
            Self::Trash => "aeris/icons/ui/trash.svg",
            Self::EraserIcon => "aeris/icons/ui/eraser.svg",
            Self::Failure => "aeris/icons/ui/failure.svg",
            Self::Lock => "aeris/icons/ui/lock.svg",
            Self::Minus => "aeris/icons/ui/minus.svg",
            Self::Moon => "aeris/icons/ui/moon.svg",
            Self::Redo => "aeris/icons/ui/redo.svg",
            Self::Refresh => "aeris/icons/ui/refresh.svg",
            Self::RefreshV2 => "aeris/icons/ui/refresh-2.svg",
            Self::Search => "aeris/icons/ui/search.svg",
            Self::Settings => "aeris/icons/ui/settings.svg",
            Self::SidebarLeft => "aeris/icons/ui/sidebar-left.svg",
            Self::SplitSideBySide => "aeris/icons/ui/split-side-by-side.svg",
            Self::SplitStacked => "aeris/icons/ui/split-stacked.svg",
            Self::Sun => "aeris/icons/ui/sun.svg",
            Self::Undo => "aeris/icons/ui/undo.svg",
            Self::View => "aeris/icons/ui/view.svg",
            Self::ViewOff => "aeris/icons/ui/view-off.svg",
            Self::WindowClose => "aeris/icons/ui/window-close.svg",
            Self::WindowMaximize => "aeris/icons/ui/window-maximize.svg",
            Self::WindowMinimize => "aeris/icons/ui/window-minimize.svg",
            Self::WindowRestore => "aeris/icons/ui/window-restore.svg",
            Self::Loader => "aeris/icons/ui/loader.svg",
            Self::Info => "aeris/icons/ui/info.svg",
            Self::Keyboard => "aeris/icons/ui/keyboard.svg",
            Self::SignOut => "aeris/icons/ui/signout.svg",
            Self::User => "aeris/icons/ui/user.svg",
            Self::Star => "aeris/icons/ui/star.svg",
            Self::StarFilled => "aeris/icons/ui/star-filled.svg",
            Self::Tick => "aeris/icons/ui/tick.svg",
            Self::Unlock => "aeris/icons/ui/unlock.svg",
            Self::More => "aeris/icons/ui/more.svg",
            Self::Template => "aeris/icons/ui/template.svg",
            Self::OrderBook => "aeris/icons/ui/order-book.svg",
            Self::OrderEntry => "aeris/icons/ui/order-entry.svg",
            Self::TimeSales => "aeris/icons/ui/time-sales.svg",
            Self::Watchlist => "aeris/icons/ui/watchlist.svg",
            Self::Flag => "aeris/icons/ui/flag.svg",
            Self::FlagFilled => "aeris/icons/ui/flag-filled.svg",
            Self::FlagEdge => "aeris/icons/ui/flag-edge.svg",
            Self::Scissor => "aeris/icons/ui/scissor.svg",
            Self::Play => "aeris/icons/ui/play.svg",
            Self::Pause => "aeris/icons/ui/pause.svg",
            Self::Next => "aeris/icons/ui/next.svg",
            Self::Previous => "aeris/icons/ui/previous.svg",
            Self::CancelCircle => "aeris/icons/ui/cancel-circle.svg",
            Self::JumpToEnd => "aeris/icons/ui/jump-to-end.svg",
            Self::Notification => "aeris/icons/ui/notification.svg",
            Self::CodeSquare => "aeris/icons/ui/code-square.svg",
            Self::Assistant => "aeris/icons/ui/assistant.svg",
            Self::ArrowUp => "aeris/icons/ui/arrow-up.svg",
            Self::StopSquare => "aeris/icons/ui/stop-square.svg",
        })
    }
}

/// Declares the drawing-toolbar glyphs once: the enum, its inventory, its asset path, and the
/// embedded bytes all come from the same `Variant => "file.svg"` list.
macro_rules! drawing_icons {
    ($($variant:ident => $file:literal,)+) => {
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        pub enum DrawingIcon {
            $($variant,)+
        }

        impl DrawingIcon {
            pub const ALL: &'static [Self] = &[$(Self::$variant,)+];

            #[must_use]
            pub fn path(self) -> SharedString {
                match self {
                    $(Self::$variant => concat!("aeris/icons/drawing/", $file),)+
                }
                .into()
            }
        }

        fn drawing_asset(path: &str) -> Option<&'static [u8]> {
            Some(match path.strip_prefix(DRAWING_ASSET_PREFIX)? {
                $($file => include_bytes!(concat!("../../assets/icons/drawing/", $file)),)+
                _ => return None,
            })
        }
    };
}

drawing_icons! {
    Cursor => "cursor.svg",
    GroupArrow => "group-arrow.svg",
    TrendLine => "trend-line.svg",
    Ray => "ray.svg",
    InfoLine => "info-line.svg",
    ExtendedLine => "extended-line.svg",
    TrendAngle => "trend-angle.svg",
    HorizontalLine => "horizontal-line.svg",
    HorizontalRay => "horizontal-ray.svg",
    VerticalLine => "vertical-line.svg",
    CrossLine => "cross-line.svg",
    ArrowLine => "arrow-line.svg",
    ParallelChannel => "parallel-channel.svg",
    RegressionTrend => "regression-trend.svg",
    FlatTopChannel => "flat-top-channel.svg",
    FlatBottomChannel => "flat-bottom-channel.svg",
    DisjointChannel => "disjoint-channel.svg",
    AndrewsPitchfork => "andrews-pitchfork.svg",
    SchiffPitchfork => "schiff-pitchfork.svg",
    ModifiedSchiffPitchfork => "modified-schiff-pitchfork.svg",
    InsidePitchfork => "inside-pitchfork.svg",
    Pitchfan => "pitchfan.svg",
    FibonacciRetracement => "fibonacci.svg",
    FibonacciExtension => "fib-extension.svg",
    FibonacciChannel => "fib-channel.svg",
    FibonacciTimeZones => "fib-time-zones.svg",
    FibonacciTrendTime => "fib-trend-time.svg",
    FibonacciSpeedFan => "fib-speed-fan.svg",
    FibonacciSpeedArcs => "fib-speed-arcs.svg",
    FibonacciCircles => "fib-circles.svg",
    FibonacciSpiral => "fib-spiral.svg",
    FibonacciWedge => "fib-wedge.svg",
    GannBox => "gann-box.svg",
    GannSquareFixed => "gann-square-fixed.svg",
    GannSquare => "gann-square.svg",
    GannFan => "gann-fan.svg",
    PatternXabcd => "pattern-xabcd.svg",
    PatternCypher => "pattern-cypher.svg",
    PatternHeadShoulders => "pattern-head-shoulders.svg",
    PatternAbcd => "pattern-abcd.svg",
    PatternTriangle => "pattern-triangle.svg",
    PatternThreeDrives => "pattern-three-drives.svg",
    ElliottImpulse => "elliott-impulse.svg",
    ElliottCorrection => "elliott-correction.svg",
    ElliottTriangle => "elliott-triangle.svg",
    ElliottDoubleCombination => "elliott-double-combo.svg",
    ElliottTripleCombination => "elliott-triple-combo.svg",
    CyclicLines => "cyclic-lines.svg",
    TimeCycles => "time-cycles.svg",
    SineLine => "sine-line.svg",
    LongPosition => "long-position.svg",
    ShortPosition => "short-position.svg",
    Forecast => "forecast.svg",
    BarsPattern => "bars-pattern.svg",
    Projection => "projection.svg",
    AnchoredVwap => "anchored-vwap.svg",
    FixedRangeVolumeProfile => "fixed-range-volume-profile.svg",
    AnchoredVolumeProfile => "anchored-volume-profile.svg",
    PriceRange => "price-range.svg",
    DateRange => "date-range.svg",
    DatePriceRange => "ruler.svg",
    Brush => "brush.svg",
    Highlighter => "highlighter.svg",
    Rectangle => "rectangle.svg",
    RotatedRectangle => "rotated-rectangle.svg",
    Path => "path.svg",
    Circle => "circle.svg",
    Ellipse => "ellipse.svg",
    Polyline => "polyline.svg",
    Triangle => "triangle.svg",
    Arc => "arc.svg",
    Curve => "curve.svg",
    DoubleCurve => "double-curve.svg",
    Text => "text.svg",
    AnchoredText => "anchored-text.svg",
    Note => "note.svg",
    PriceNote => "price-note.svg",
    Callout => "callout.svg",
    Comment => "comment.svg",
    PriceLabel => "price-label.svg",
    Signpost => "signpost.svg",
    FlagMark => "flag-mark.svg",
    ArrowMarkerUp => "arrow-marker-up.svg",
    ArrowMarkerDown => "arrow-marker-down.svg",
    ArrowMarkerLeft => "arrow-marker-left.svg",
    ArrowMarkerRight => "arrow-marker-right.svg",
}

/// Toolbar glyph of a built-in chart stamp; the artwork is the one the chart rasterizes.
#[must_use]
pub fn stamp_icon_path(stamp: ChartDrawingStamp) -> SharedString {
    format!("{STAMP_ASSET_PREFIX}{}.svg", stamp.key()).into()
}

fn stamp_asset(path: &str) -> Option<&'static [u8]> {
    let key = path
        .strip_prefix(STAMP_ASSET_PREFIX)?
        .strip_suffix(".svg")?;
    ChartDrawingStamp::ALL
        .into_iter()
        .find(|stamp| stamp.key() == key)
        .map(ChartDrawingStamp::svg)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SeriesIcon {
    Candlestick,
    HollowCandles,
    HollowCandlesBullish,
    HollowCandlesBearish,
    Footprint,
    OhlcBar,
    Line,
    LineWithMarkers,
    Area,
    Baseline,
    HeikinAshi,
    BrushableArea,
    Tpo,
}

impl SeriesIcon {
    pub const ALL: [Self; 13] = [
        Self::Candlestick,
        Self::HollowCandles,
        Self::HollowCandlesBullish,
        Self::HollowCandlesBearish,
        Self::Footprint,
        Self::OhlcBar,
        Self::Line,
        Self::LineWithMarkers,
        Self::Area,
        Self::Baseline,
        Self::HeikinAshi,
        Self::BrushableArea,
        Self::Tpo,
    ];

    #[must_use]
    pub fn path(self) -> SharedString {
        let name = match self {
            Self::Candlestick => "candlestick-chart.svg",
            Self::HollowCandles => "hollow-candles-chart.svg",
            Self::HollowCandlesBullish => "hollow-candles-bullish-chart.svg",
            Self::HollowCandlesBearish => "hollow-candles-bearish-chart.svg",
            Self::Footprint => "footprint-chart.svg",
            Self::OhlcBar => "ohlc-bar-chart.svg",
            Self::Line => "line-chart-type.svg",
            Self::LineWithMarkers => "line-with-markers-chart.svg",
            Self::Area => "area-chart-type.svg",
            Self::Baseline => "baseline-chart.svg",
            Self::HeikinAshi => "heikin-ashi-chart.svg",
            Self::BrushableArea => "brushable-area-chart.svg",
            Self::Tpo => "tpo-chart.svg",
        };
        format!("{SERIES_ASSET_PREFIX}{name}").into()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BrandAsset {
    MainLogo,
    LogomarkDark,
    LogomarkWhite,
}

impl BrandAsset {
    pub const ALL: [Self; 3] = [Self::MainLogo, Self::LogomarkDark, Self::LogomarkWhite];

    #[must_use]
    pub fn path(self) -> SharedString {
        format!("{BRAND_ASSET_PREFIX}{}", self.file_name()).into()
    }

    /// The bundled SVG, for documents that carry the artwork outside the GPUI asset source.
    #[must_use]
    pub const fn bytes(self) -> &'static [u8] {
        match self {
            Self::MainLogo => include_bytes!("../../assets/aeris_assets/logo.svg"),
            Self::LogomarkDark => include_bytes!("../../assets/aeris_assets/logomark-dark.svg"),
            Self::LogomarkWhite => include_bytes!("../../assets/aeris_assets/logomark-white.svg"),
        }
    }

    const fn file_name(self) -> &'static str {
        match self {
            Self::MainLogo => "logo.svg",
            Self::LogomarkDark => "logomark-dark.svg",
            Self::LogomarkWhite => "logomark-white.svg",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ExchangeLogo {
    Binance,
    Bybit,
    Okx,
    Coinbase,
    #[default]
    Rithmic,
    Hyperliquid,
    /// The Aeris mark for a search across every provider and for a provider without its own logo.
    AllProviders,
}

impl ExchangeLogo {
    pub const ALL: [Self; 7] = [
        Self::Rithmic,
        Self::Hyperliquid,
        Self::Binance,
        Self::Bybit,
        Self::Okx,
        Self::Coinbase,
        Self::AllProviders,
    ];

    /// The logo a provider presentation descriptor names through its `logo_key`.
    #[must_use]
    pub fn for_logo_key(logo_key: &str) -> Option<Self> {
        match logo_key {
            "rithmic" => Some(Self::Rithmic),
            "hyperliquid" => Some(Self::Hyperliquid),
            "binance" => Some(Self::Binance),
            "bybit" => Some(Self::Bybit),
            "okx" => Some(Self::Okx),
            "coinbase" => Some(Self::Coinbase),
            "all-providers" => Some(Self::AllProviders),
            _ => None,
        }
    }

    #[must_use]
    pub fn path(self) -> SharedString {
        let name = match self {
            Self::Binance => "binance.svg",
            Self::Bybit => "bybit.svg",
            Self::Okx => "okx.svg",
            Self::Coinbase => "coinbase.svg",
            Self::Rithmic => "rithmic.svg",
            Self::Hyperliquid => "hyperliquid.svg",
            Self::AllProviders => "all-providers.svg",
        };
        format!("{EXCHANGE_ASSET_PREFIX}{name}").into()
    }
}

/// Rithmic's required attribution artwork. Each mark ships pre-rendered at the exact
/// device pixels of both densities: GPUI samples images without mipmaps, so shrinking
/// the large original aliases the marks' fine lettering into noise.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AttributionMark {
    MarketDataByRithmic,
    PoweredByOmne,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MarkDensity {
    Standard,
    High,
}

impl MarkDensity {
    pub const ALL: [Self; 2] = [Self::Standard, Self::High];

    #[must_use]
    pub fn for_scale(window_scale: f32) -> Self {
        if window_scale <= 1.0 {
            Self::Standard
        } else {
            Self::High
        }
    }

    const fn suffix(self) -> &'static str {
        match self {
            Self::Standard => "1x",
            Self::High => "2x",
        }
    }
}

impl AttributionMark {
    pub const ALL: [Self; 2] = [Self::MarketDataByRithmic, Self::PoweredByOmne];
    /// Existing connection artwork, resolved at the asset boundary by the published logo key.
    #[must_use]
    pub fn for_provider_logo_key(logo_key: &str) -> &'static [Self] {
        if ExchangeLogo::for_logo_key(logo_key) == Some(ExchangeLogo::Rithmic) {
            &Self::ALL
        } else {
            &[]
        }
    }
    #[must_use]
    pub fn for_key(key: &str) -> Option<Self> {
        match key {
            "market_data_by_rithmic" => Some(Self::MarketDataByRithmic),
            "powered_by_omne" => Some(Self::PoweredByOmne),
            _ => None,
        }
    }
    /// Logical height; the standard asset is exactly this many pixels tall.
    pub const HEIGHT: f32 = 18.0;

    /// Logical width, equal to the standard asset's pixel width so neither
    /// density is resampled at draw time.
    #[must_use]
    pub const fn width(self, mode: aeris_design_system::ThemeMode) -> f32 {
        match (self, mode) {
            (Self::MarketDataByRithmic, _) => 140.0,
            (Self::PoweredByOmne, aeris_design_system::ThemeMode::Light) => 134.0,
            (Self::PoweredByOmne, aeris_design_system::ThemeMode::Dark) => 118.0,
        }
    }

    #[must_use]
    pub fn path(self, mode: aeris_design_system::ThemeMode, density: MarkDensity) -> SharedString {
        let name = match self {
            Self::MarketDataByRithmic => "market_data_by_rithmic",
            Self::PoweredByOmne => "powered_by_omne",
        };
        // Light themes take the dark-ink artwork and dark themes the light-ink artwork.
        let ink = match mode {
            aeris_design_system::ThemeMode::Light => "dark",
            aeris_design_system::ThemeMode::Dark => "light",
        };
        format!(
            "{PROVIDER_ASSET_PREFIX}{name}_{ink}_{}.png",
            density.suffix()
        )
        .into()
    }

    fn all_paths() -> impl Iterator<Item = SharedString> {
        Self::ALL.into_iter().flat_map(|mark| {
            [
                aeris_design_system::ThemeMode::Light,
                aeris_design_system::ThemeMode::Dark,
            ]
            .into_iter()
            .flat_map(move |mode| {
                MarkDensity::ALL
                    .into_iter()
                    .map(move |density| mark.path(mode, density))
            })
        })
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct AerisAssets;

impl AssetSource for AerisAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        Ok(drawing_asset(path)
            .or_else(|| stamp_asset(path))
            .or_else(|| ui_asset(path))
            .or_else(|| series_asset(path))
            .or_else(|| brand_asset(path))
            .or_else(|| exchange_asset(path))
            .or_else(|| provider_asset(path))
            .map(Cow::Borrowed))
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        Ok(DrawingIcon::ALL
            .iter()
            .copied()
            .map(DrawingIcon::path)
            .chain(ChartDrawingStamp::ALL.into_iter().map(stamp_icon_path))
            .chain(UiIcon::ALL.into_iter().map(UiIcon::path))
            .chain(SeriesIcon::ALL.into_iter().map(SeriesIcon::path))
            .chain(BrandAsset::ALL.into_iter().map(BrandAsset::path))
            .chain(ExchangeLogo::ALL.into_iter().map(ExchangeLogo::path))
            .chain(AttributionMark::all_paths())
            .filter(|asset| path.is_empty() || asset.starts_with(path))
            .collect())
    }
}

fn ui_asset(path: &str) -> Option<&'static [u8]> {
    Some(match path.strip_prefix(UI_ASSET_PREFIX)? {
        "add.svg" => include_bytes!("../../assets/icons/ui/add.svg"),
        "arrow-left.svg" => include_bytes!("../../assets/icons/ui/arrow-left.svg"),
        "arrow-right-double.svg" => {
            include_bytes!("../../assets/icons/ui/arrow-right-double.svg")
        }
        "arrow-right.svg" => include_bytes!("../../assets/icons/ui/arrow-right.svg"),
        "camera.svg" => include_bytes!("../../assets/icons/ui/camera.svg"),
        "close.svg" => include_bytes!("../../assets/icons/ui/close.svg"),
        "close-bold.svg" => include_bytes!("../../assets/icons/ui/close-bold.svg"),
        "chart.svg" => include_bytes!("../../assets/icons/ui/chart.svg"),
        "check.svg" => include_bytes!("../../assets/icons/ui/check.svg"),
        "chevron-down.svg" => include_bytes!("../../assets/icons/ui/chevron-down.svg"),
        "chevron-up.svg" => include_bytes!("../../assets/icons/ui/chevron-up.svg"),
        "copy.svg" => include_bytes!("../../assets/icons/ui/copy.svg"),
        "download.svg" => include_bytes!("../../assets/icons/ui/download.svg"),
        "copy-success.svg" => include_bytes!("../../assets/icons/ui/copy-success.svg"),
        "data-panel.svg" => include_bytes!("../../assets/icons/ui/data-panel.svg"),
        "order-book.svg" => include_bytes!("../../assets/icons/ui/order-book.svg"),
        "order-entry.svg" => include_bytes!("../../assets/icons/ui/order-entry.svg"),
        "time-sales.svg" => include_bytes!("../../assets/icons/ui/time-sales.svg"),
        "watchlist.svg" => include_bytes!("../../assets/icons/ui/watchlist.svg"),
        "flag.svg" => include_bytes!("../../assets/icons/ui/flag.svg"),
        "flag-filled.svg" => include_bytes!("../../assets/icons/ui/flag-filled.svg"),
        "flag-edge.svg" => include_bytes!("../../assets/icons/ui/flag-edge.svg"),
        "trash.svg" => include_bytes!("../../assets/icons/ui/trash.svg"),
        "eraser.svg" => include_bytes!("../../assets/icons/ui/eraser.svg"),
        "failure.svg" => include_bytes!("../../assets/icons/ui/failure.svg"),
        "lock.svg" => include_bytes!("../../assets/icons/ui/lock.svg"),
        "minus.svg" => include_bytes!("../../assets/icons/ui/minus.svg"),
        "moon.svg" => include_bytes!("../../assets/icons/ui/moon.svg"),
        "redo.svg" => include_bytes!("../../assets/icons/ui/redo.svg"),
        "refresh.svg" => include_bytes!("../../assets/icons/ui/refresh.svg"),
        "refresh-2.svg" => include_bytes!("../../assets/icons/ui/refresh-2.svg"),
        "search.svg" => include_bytes!("../../assets/icons/ui/search.svg"),
        "settings.svg" => include_bytes!("../../assets/icons/ui/settings.svg"),
        "sidebar-left.svg" => include_bytes!("../../assets/icons/ui/sidebar-left.svg"),
        "split-side-by-side.svg" => include_bytes!("../../assets/icons/ui/split-side-by-side.svg"),
        "split-stacked.svg" => include_bytes!("../../assets/icons/ui/split-stacked.svg"),
        "sun.svg" => include_bytes!("../../assets/icons/ui/sun.svg"),
        "undo.svg" => include_bytes!("../../assets/icons/ui/undo.svg"),
        "view.svg" => include_bytes!("../../assets/icons/ui/view.svg"),
        "view-off.svg" => include_bytes!("../../assets/icons/ui/view-off.svg"),
        "window-close.svg" => include_bytes!("../../assets/icons/ui/window-close.svg"),
        "window-maximize.svg" => include_bytes!("../../assets/icons/ui/window-maximize.svg"),
        "window-minimize.svg" => include_bytes!("../../assets/icons/ui/window-minimize.svg"),
        "window-restore.svg" => include_bytes!("../../assets/icons/ui/window-restore.svg"),
        "loader.svg" => include_bytes!("../../assets/icons/ui/loader.svg"),
        "info.svg" => include_bytes!("../../assets/icons/ui/info.svg"),
        "keyboard.svg" => include_bytes!("../../assets/icons/ui/keyboard.svg"),
        "signout.svg" => include_bytes!("../../assets/icons/ui/signout.svg"),
        "user.svg" => include_bytes!("../../assets/icons/ui/user.svg"),
        "star.svg" => include_bytes!("../../assets/icons/ui/star.svg"),
        "star-filled.svg" => include_bytes!("../../assets/icons/ui/star-filled.svg"),
        "tick.svg" => include_bytes!("../../assets/icons/ui/tick.svg"),
        "unlock.svg" => include_bytes!("../../assets/icons/ui/unlock.svg"),
        "more.svg" => include_bytes!("../../assets/icons/ui/more.svg"),
        "template.svg" => include_bytes!("../../assets/icons/ui/template.svg"),
        "scissor.svg" => include_bytes!("../../assets/icons/ui/scissor.svg"),
        "play.svg" => include_bytes!("../../assets/icons/ui/play.svg"),
        "pause.svg" => include_bytes!("../../assets/icons/ui/pause.svg"),
        "next.svg" => include_bytes!("../../assets/icons/ui/next.svg"),
        "previous.svg" => include_bytes!("../../assets/icons/ui/previous.svg"),
        "cancel-circle.svg" => include_bytes!("../../assets/icons/ui/cancel-circle.svg"),
        "jump-to-end.svg" => include_bytes!("../../assets/icons/ui/jump-to-end.svg"),
        "notification.svg" => include_bytes!("../../assets/icons/ui/notification.svg"),
        "code-square.svg" => include_bytes!("../../assets/icons/ui/code-square.svg"),
        "assistant.svg" => include_bytes!("../../assets/icons/ui/assistant.svg"),
        "arrow-up.svg" => include_bytes!("../../assets/icons/ui/arrow-up.svg"),
        "stop-square.svg" => include_bytes!("../../assets/icons/ui/stop-square.svg"),
        _ => return None,
    })
}

fn series_asset(path: &str) -> Option<&'static [u8]> {
    Some(match path.strip_prefix(SERIES_ASSET_PREFIX)? {
        "candlestick-chart.svg" => {
            include_bytes!("../../assets/icons/series/candlestick-chart.svg")
        }
        "hollow-candles-chart.svg" => {
            include_bytes!("../../assets/icons/series/hollow-candles-chart.svg")
        }
        "hollow-candles-bullish-chart.svg" => {
            include_bytes!("../../assets/icons/series/hollow-candles-bullish-chart.svg")
        }
        "hollow-candles-bearish-chart.svg" => {
            include_bytes!("../../assets/icons/series/hollow-candles-bearish-chart.svg")
        }
        "footprint-chart.svg" => include_bytes!("../../assets/icons/series/footprint-chart.svg"),
        "baseline-chart.svg" => include_bytes!("../../assets/icons/series/baseline-chart.svg"),
        "ohlc-bar-chart.svg" => include_bytes!("../../assets/icons/series/ohlc-bar-chart.svg"),
        "line-chart-type.svg" => include_bytes!("../../assets/icons/series/line-chart-type.svg"),
        "line-with-markers-chart.svg" => {
            include_bytes!("../../assets/icons/series/line-with-markers-chart.svg")
        }
        "area-chart-type.svg" => include_bytes!("../../assets/icons/series/area-chart-type.svg"),
        "heikin-ashi-chart.svg" => {
            include_bytes!("../../assets/icons/series/heikin-ashi-chart.svg")
        }
        "brushable-area-chart.svg" => {
            include_bytes!("../../assets/icons/series/brushable-area-chart.svg")
        }
        "tpo-chart.svg" => include_bytes!("../../assets/icons/series/tpo-chart.svg"),
        _ => return None,
    })
}

fn brand_asset(path: &str) -> Option<&'static [u8]> {
    let name = path.strip_prefix(BRAND_ASSET_PREFIX)?;
    BrandAsset::ALL
        .into_iter()
        .find(|asset| asset.file_name() == name)
        .map(BrandAsset::bytes)
}

fn exchange_asset(path: &str) -> Option<&'static [u8]> {
    Some(match path.strip_prefix(EXCHANGE_ASSET_PREFIX)? {
        "binance.svg" => include_bytes!("../../assets/exchange_assets/exchange_logo/binance.svg"),
        "bybit.svg" => include_bytes!("../../assets/exchange_assets/exchange_logo/bybit.svg"),
        "okx.svg" => include_bytes!("../../assets/exchange_assets/exchange_logo/okx.svg"),
        "coinbase.svg" => {
            include_bytes!("../../assets/exchange_assets/exchange_logo/coinbase.svg")
        }
        "rithmic.svg" => include_bytes!("../../assets/exchange_assets/exchange_logo/rithmic.svg"),
        "hyperliquid.svg" => {
            include_bytes!("../../assets/exchange_assets/exchange_logo/hyperliquid.svg")
        }
        "all-providers.svg" => {
            include_bytes!("../../assets/exchange_assets/exchange_logo/all-providers.svg")
        }
        _ => return None,
    })
}

fn provider_asset(path: &str) -> Option<&'static [u8]> {
    Some(match path.strip_prefix(PROVIDER_ASSET_PREFIX)? {
        "market_data_by_rithmic_light_1x.png" => {
            include_bytes!(
                "../../assets/exchange_assets/provider_logo/market_data_by_rithmic_light_1x.png"
            )
        }
        "market_data_by_rithmic_light_2x.png" => {
            include_bytes!(
                "../../assets/exchange_assets/provider_logo/market_data_by_rithmic_light_2x.png"
            )
        }
        "market_data_by_rithmic_dark_1x.png" => {
            include_bytes!(
                "../../assets/exchange_assets/provider_logo/market_data_by_rithmic_dark_1x.png"
            )
        }
        "market_data_by_rithmic_dark_2x.png" => {
            include_bytes!(
                "../../assets/exchange_assets/provider_logo/market_data_by_rithmic_dark_2x.png"
            )
        }
        "powered_by_omne_light_1x.png" => {
            include_bytes!(
                "../../assets/exchange_assets/provider_logo/powered_by_omne_light_1x.png"
            )
        }
        "powered_by_omne_light_2x.png" => {
            include_bytes!(
                "../../assets/exchange_assets/provider_logo/powered_by_omne_light_2x.png"
            )
        }
        "powered_by_omne_dark_1x.png" => {
            include_bytes!("../../assets/exchange_assets/provider_logo/powered_by_omne_dark_1x.png")
        }
        "powered_by_omne_dark_2x.png" => {
            include_bytes!("../../assets/exchange_assets/provider_logo/powered_by_omne_dark_2x.png")
        }
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn every_drawing_icon_has_a_unique_embedded_asset() {
        let assets = AerisAssets;
        let mut paths = HashSet::new();

        let stamps = ChartDrawingStamp::ALL.into_iter().map(stamp_icon_path);
        for path in DrawingIcon::ALL
            .iter()
            .map(|icon| icon.path())
            .chain(stamps)
        {
            assert!(paths.insert(path.clone()), "duplicate asset path: {path}");
            let bytes = assets
                .load(path.as_ref())
                .expect("asset lookup")
                .expect("embedded drawing icon");
            assert!(!bytes.is_empty(), "empty asset: {path}");
        }
    }

    #[test]
    fn drawing_tool_icons_share_one_theme_neutral_canvas() {
        let assets = AerisAssets;
        // The cursor and text glyphs are drawn on their own canvases and the flyout arrow is a
        // 12 px mark; every other tool glyph shares the 28 px line-art canvas.
        let own_canvas = [
            DrawingIcon::Cursor,
            DrawingIcon::Text,
            DrawingIcon::GroupArrow,
        ];

        for icon in DrawingIcon::ALL
            .iter()
            .filter(|icon| !own_canvas.contains(icon))
        {
            let path = icon.path();
            let bytes = assets
                .load(path.as_ref())
                .expect("asset lookup")
                .expect("embedded drawing icon");
            let svg = std::str::from_utf8(&bytes).expect("UTF-8 SVG");
            let normalized = svg.to_ascii_lowercase();

            assert!(
                svg.contains("viewBox=\"0 0 28 28\""),
                "invalid viewBox: {path}"
            );
            assert!(svg.contains("currentColor"), "missing currentColor: {path}");
            assert!(!normalized.contains('#'), "hard-coded hex color: {path}");
            assert!(!normalized.contains("rgb("), "hard-coded RGB color: {path}");
        }
    }

    // `Icon` paints only the SVG alpha mask in one tint, so any paint other than
    // `currentColor` collapses into a solid silhouette instead of showing its color.
    #[test]
    fn monochrome_icons_paint_only_current_color() {
        let assets = AerisAssets;
        let paths = DrawingIcon::ALL
            .iter()
            .map(|icon| icon.path())
            .chain(ChartDrawingStamp::ALL.into_iter().map(stamp_icon_path))
            .chain(UiIcon::ALL.into_iter().map(UiIcon::path));

        for path in paths {
            let bytes = assets
                .load(path.as_ref())
                .expect("asset lookup")
                .expect("embedded monochrome icon");
            let svg = std::str::from_utf8(&bytes)
                .expect("UTF-8 SVG")
                .to_ascii_lowercase();
            for paint in ["#", "rgb(", "white", "black"] {
                assert!(!svg.contains(paint), "{path} paints with {paint}");
            }
        }
    }

    #[test]
    fn horizontal_line_uses_the_horizontal_line_glyph_not_the_diagonal_ray() {
        assert_eq!(
            DrawingIcon::HorizontalLine.path().as_ref(),
            "aeris/icons/drawing/horizontal-line.svg"
        );
        assert_eq!(
            DrawingIcon::HorizontalRay.path().as_ref(),
            "aeris/icons/drawing/horizontal-ray.svg"
        );
        assert_eq!(
            DrawingIcon::Ray.path().as_ref(),
            "aeris/icons/drawing/ray.svg"
        );
    }

    #[test]
    fn stamp_icons_serve_the_artwork_the_chart_rasterizes() {
        for stamp in ChartDrawingStamp::ALL {
            let bytes = AerisAssets
                .load(stamp_icon_path(stamp).as_ref())
                .expect("asset lookup")
                .expect("embedded stamp icon");
            assert_eq!(bytes.as_ref(), stamp.svg());
        }
    }

    #[test]
    fn stacked_split_icon_is_the_side_by_side_geometry_rotated_one_quarter_turn() {
        fn path_data(svg: &str) -> &str {
            svg.split_once("<path d=\"")
                .and_then(|(_, path)| path.split_once('\"'))
                .map(|(path, _)| path)
                .expect("SVG path data")
        }

        let side_by_side_bytes = AerisAssets
            .load(UiIcon::SplitSideBySide.path().as_ref())
            .expect("asset lookup")
            .expect("embedded side-by-side split icon");
        let stacked_bytes = AerisAssets
            .load(UiIcon::SplitStacked.path().as_ref())
            .expect("asset lookup")
            .expect("embedded stacked split icon");
        let side_by_side = std::str::from_utf8(&side_by_side_bytes).expect("UTF-8 SVG");
        let stacked = std::str::from_utf8(&stacked_bytes).expect("UTF-8 SVG");

        assert_eq!(path_data(stacked), path_data(side_by_side));
        assert!(stacked.contains("transform=\"rotate(90 12 12)\""));
    }

    #[test]
    fn list_filters_the_asset_namespace() {
        let assets = AerisAssets;
        assert_eq!(
            assets.list("").expect("all assets").len(),
            DrawingIcon::ALL.len()
                + ChartDrawingStamp::ALL.len()
                + UiIcon::ALL.len()
                + SeriesIcon::ALL.len()
                + BrandAsset::ALL.len()
                + ExchangeLogo::ALL.len()
                + AttributionMark::all_paths().count()
        );
        assert_eq!(
            assets
                .list("aeris/icons/drawing/trend")
                .expect("filtered assets"),
            vec![
                DrawingIcon::TrendLine.path(),
                DrawingIcon::TrendAngle.path()
            ]
        );
        assert_eq!(
            assets.list("hugeicons/").expect("removed namespace"),
            [] as [SharedString; 0]
        );
        assert!(
            assets
                .load("unknown.svg")
                .expect("unknown lookup")
                .is_none()
        );
    }

    /// The x coordinates of an absolute `M`/`L`/`H`/`Z` path, the only commands the flags use.
    fn path_xs(svg: &str) -> Vec<f32> {
        let data = svg.split(" d=\"").nth(1).expect("path data");
        let data = &data[..data.find('"').expect("closed path data")];
        let spaced: String = data
            .chars()
            .flat_map(|c| {
                if c.is_ascii_alphabetic() {
                    vec![' ', c, ' ']
                } else {
                    vec![c]
                }
            })
            .collect();
        let mut xs = Vec::new();
        let mut command = "";
        let mut index_in_command = 0;
        for token in spaced.split_whitespace() {
            if token.chars().all(|c| c.is_ascii_alphabetic()) {
                assert!(
                    ["M", "L", "H", "Z"].contains(&token),
                    "unexpected command {token}"
                );
                command = token;
                index_in_command = 0;
                continue;
            }
            let value: f32 = token.parse().expect("number");
            if command == "H" || index_in_command % 2 == 0 {
                xs.push(value);
            }
            index_in_command += 1;
        }
        xs
    }

    #[test]
    fn button_flags_are_centered_and_the_row_flag_sits_on_the_edge() {
        let assets = AerisAssets;
        let extent = |icon: UiIcon| {
            let bytes = assets.load(icon.path().as_ref()).unwrap().expect("UI icon");
            let xs = path_xs(std::str::from_utf8(&bytes).expect("UTF-8 SVG"));
            let min = xs.iter().copied().fold(f32::INFINITY, f32::min);
            let max = xs.iter().copied().fold(f32::NEG_INFINITY, f32::max);
            (min, max)
        };
        for icon in [UiIcon::Flag, UiIcon::FlagFilled] {
            let (min, max) = extent(icon);
            assert!(
                (f32::midpoint(min, max) - 12.0).abs() <= 0.5,
                "{icon:?} spans {min}..{max}"
            );
        }
        assert_eq!(extent(UiIcon::FlagEdge).0, 0.0);
    }

    #[test]
    fn ui_icon_inventory_is_embedded_and_theme_neutral() {
        let assets = AerisAssets;
        let mut paths = HashSet::new();
        for icon in UiIcon::ALL {
            let path = icon.path();
            assert!(paths.insert(path.clone()), "duplicate asset path: {path}");
            let bytes = assets.load(path.as_ref()).unwrap().expect("UI icon");
            let svg = std::str::from_utf8(&bytes).expect("UTF-8 SVG");
            // Glyphs keep the grid they were drawn on (24, or 18 for marks shown at 18px)
            // so their edges stay on whole pixels at that display size.
            assert!(
                svg.contains("viewBox=\"0 0 24 24\"") || svg.contains("viewBox=\"0 0 18 18\""),
                "{path}"
            );
            assert!(svg.contains("currentColor"));
            assert!(!svg.contains('#'));
        }
    }

    #[test]
    fn attribution_marks_match_their_drawn_device_pixels_exactly() {
        let assets = AerisAssets;
        for mark in AttributionMark::ALL {
            for mode in [
                aeris_design_system::ThemeMode::Light,
                aeris_design_system::ThemeMode::Dark,
            ] {
                for (density, scale) in [(MarkDensity::Standard, 1.0), (MarkDensity::High, 2.0)] {
                    let path = mark.path(mode, density);
                    let bytes = assets
                        .load(path.as_ref())
                        .unwrap()
                        .expect("attribution mark");
                    assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"), "{path}");
                    let dimension = |offset: usize| {
                        f64::from(u32::from_be_bytes(
                            bytes[offset..offset + 4].try_into().unwrap(),
                        ))
                    };
                    let logical_width = f64::from(mark.width(mode));
                    let logical_height = f64::from(AttributionMark::HEIGHT);
                    // The high-density artwork may round its width by a pixel.
                    assert!(
                        (dimension(16) - logical_width * scale).abs() <= 1.0,
                        "{path} width"
                    );
                    assert!(
                        (dimension(20) - logical_height * scale).abs() < f64::EPSILON,
                        "{path} height"
                    );
                }
            }
        }
        assert_eq!(MarkDensity::for_scale(1.0), MarkDensity::Standard);
        assert_eq!(MarkDensity::for_scale(1.25), MarkDensity::High);
    }

    #[test]
    fn colored_marks_use_square_vector_masks() {
        let assets = AerisAssets;
        for icon in SeriesIcon::ALL {
            let bytes = assets
                .load(icon.path().as_ref())
                .unwrap()
                .expect("series icon");
            let svg = std::str::from_utf8(&bytes).unwrap();
            // Series marks are drawn on the 18px grid they are displayed at, so every
            // body, wick and tick edge lands on a whole pixel.
            assert!(
                svg.contains("width=\"18\" height=\"18\" viewBox=\"0 0 18 18\""),
                "{}",
                icon.path()
            );
            assert!(!svg.contains("<image"));
            assert!(!svg.contains("<filter"));
        }
        for logo in ExchangeLogo::ALL {
            let bytes = assets
                .load(logo.path().as_ref())
                .unwrap()
                .expect("exchange logo");
            let svg = std::str::from_utf8(&bytes).unwrap();
            assert!(svg.contains("<svg"), "{}", logo.path());
            assert!(!svg.contains("<image"), "{}", logo.path());
        }

        for logo in BrandAsset::ALL {
            let bytes = assets
                .load(logo.path().as_ref())
                .unwrap()
                .expect("brand logo");
            let svg = std::str::from_utf8(&bytes).unwrap();
            assert!(svg.contains("<svg"), "{}", logo.path());
            assert!(!svg.contains("<image"), "{}", logo.path());
        }

        let main_logo = assets
            .load(BrandAsset::MainLogo.path().as_ref())
            .unwrap()
            .expect("main brand logo");
        assert!(
            std::str::from_utf8(&main_logo)
                .unwrap()
                .contains("viewBox=\"0 0 54 54\"")
        );
        for mark in [BrandAsset::LogomarkDark, BrandAsset::LogomarkWhite] {
            let bytes = assets
                .load(mark.path().as_ref())
                .unwrap()
                .expect("logomark");
            let svg = std::str::from_utf8(&bytes).unwrap();
            assert!(svg.contains("viewBox=\"0 0 40 48\""), "{}", mark.path());
        }
    }

    #[test]
    fn colored_marks_rasterize_at_display_size() {
        use gpui::SvgRenderer;
        use std::sync::Arc;

        let assets = AerisAssets;
        let renderer = SvgRenderer::new(Arc::new(AerisAssets));
        let rasterize = |path: &SharedString, logical_size: f32, window_scale: f32| {
            let bytes = assets.load(path.as_ref()).unwrap().expect("asset bytes");
            let header = std::str::from_utf8(&bytes[..bytes.len().min(768)]).unwrap();
            let svg = header.find("<svg").unwrap();
            let width = header[svg..].find("width=\"").unwrap() + svg + 7;
            let rest = &header[width..];
            let end = rest.find('"').unwrap();
            let intrinsic: f32 = rest[..end].parse().unwrap();
            let scale_factor = (logical_size * window_scale / intrinsic).max(1.0 / intrinsic);
            renderer
                .render_single_frame(&bytes, scale_factor)
                .expect("rasterize colored mark")
        };

        for icon in SeriesIcon::ALL {
            let image = rasterize(&icon.path(), 18.0, 2.0);
            assert_eq!(image.frame_count(), 1);
            assert!(image.size(0).width.0 > 0);
            assert!(image.size(0).height.0 > 0);
        }
        for logo in ExchangeLogo::ALL {
            let image = rasterize(&logo.path(), 20.0, 2.0);
            assert_eq!(image.frame_count(), 1);
            assert!(image.size(0).width.0 > 0);
            assert!(image.size(0).height.0 > 0);
        }
    }

    #[test]
    fn provider_logo_keys_resolve_to_exchange_logos() {
        let logo_for = |provider: &str| {
            aeris_market_providers::built_in_provider_presentations()
                .iter()
                .find(|descriptor| descriptor.id == provider)
                .and_then(|descriptor| ExchangeLogo::for_logo_key(descriptor.logo_key))
        };
        assert_eq!(logo_for("hyperliquid"), Some(ExchangeLogo::Hyperliquid));
        assert_eq!(logo_for("rithmic"), Some(ExchangeLogo::Rithmic));
        assert_eq!(logo_for("binance"), Some(ExchangeLogo::Binance));
        assert_eq!(logo_for("bybit"), Some(ExchangeLogo::Bybit));
        assert_eq!(logo_for("okx"), Some(ExchangeLogo::Okx));
        assert_eq!(logo_for("coinbase"), Some(ExchangeLogo::Coinbase));
        assert_eq!(logo_for("crypto_agg"), Some(ExchangeLogo::AllProviders));
        assert_eq!(ExchangeLogo::for_logo_key("unknown"), None);
    }
}
