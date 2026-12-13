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

/// One inventory for the variants, paths and embedded files.
macro_rules! icon_set {
    ($icon:ident, $lookup:ident, $dir:literal, $prefix:ident; $($(#[$attr:meta])* $variant:ident => $file:literal,)+) => {
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        pub enum $icon {
            $($(#[$attr])* $variant,)+
        }

        impl $icon {
            pub const ALL: &'static [Self] = &[$(Self::$variant,)+];

            #[must_use]
            pub fn path(self) -> SharedString {
                SharedString::new_static(match self {
                    $(Self::$variant => concat!("aeris/icons/", $dir, "/", $file),)+
                })
            }
        }

        fn $lookup(path: &str) -> Option<&'static [u8]> {
            Some(match path.strip_prefix($prefix)? {
                $($file => include_bytes!(concat!("../../assets/icons/", $dir, "/", $file)),)+
                _ => return None,
            })
        }
    };
}

icon_set! {
    UiIcon, ui_asset, "ui", UI_ASSET_PREFIX;
    Add => "add.svg",
    AlarmClock => "alarm-clock.svg",
    ArrowLeft => "arrow-left.svg",
    ArrowRightDouble => "arrow-right-double.svg",
    ArrowRight => "arrow-right.svg",
    Camera => "camera.svg",
    Close => "close.svg",
    CloseBold => "close-bold.svg",
    Chart => "chart.svg",
    CheckIcon => "check.svg",
    ChevronDown => "chevron-down.svg",
    ChevronUp => "chevron-up.svg",
    Copy => "copy.svg",
    CopySuccess => "copy-success.svg",
    DataPanel => "data-panel.svg",
    Download => "download.svg",
    Trash => "trash.svg",
    EraserIcon => "eraser.svg",
    Failure => "failure.svg",
    Lock => "lock.svg",
    Minus => "minus.svg",
    Moon => "moon.svg",
    Redo => "redo.svg",
    Refresh => "refresh.svg",
    RefreshV2 => "refresh-2.svg",
    Search => "search.svg",
    Settings => "settings.svg",
    SidebarLeft => "sidebar-left.svg",
    SplitSideBySide => "split-side-by-side.svg",
    SplitStacked => "split-stacked.svg",
    Sun => "sun.svg",
    Undo => "undo.svg",
    View => "view.svg",
    ViewOff => "view-off.svg",
    WindowClose => "window-close.svg",
    WindowMaximize => "window-maximize.svg",
    WindowMinimize => "window-minimize.svg",
    WindowRestore => "window-restore.svg",
    Loader => "loader.svg",
    Info => "info.svg",
    Keyboard => "keyboard.svg",
    SignOut => "signout.svg",
    User => "user.svg",
    Star => "star.svg",
    StarFilled => "star-filled.svg",
    Tick => "tick.svg",
    Unlock => "unlock.svg",
    More => "more.svg",
    Template => "template.svg",
    OrderBook => "order-book.svg",
    OrderEntry => "order-entry.svg",
    TimeSales => "time-sales.svg",
    Watchlist => "watchlist.svg",
    Flag => "flag.svg",
    FlagFilled => "flag-filled.svg",
    /// The filled flag drawn flush with the left of its box, for the watchlist row edge;
    /// buttons and menus use the centered `FlagFilled`.
    FlagEdge => "flag-edge.svg",
    Scissor => "scissor.svg",
    Play => "play.svg",
    Pause => "pause.svg",
    Next => "next.svg",
    Previous => "previous.svg",
    CancelCircle => "cancel-circle.svg",
    JumpToEnd => "jump-to-end.svg",
    Notification => "notification.svg",
    CodeSquare => "code-square.svg",
    Assistant => "assistant.svg",
    ArrowUp => "arrow-up.svg",
    StopSquare => "stop-square.svg",
}

icon_set! {
    DrawingIcon, drawing_asset, "drawing", DRAWING_ASSET_PREFIX;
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
            Self::Rithmic => "rithmic.png",
            Self::Hyperliquid => "hyperliquid.svg",
            Self::AllProviders => "all-providers.svg",
        };
        format!("{EXCHANGE_ASSET_PREFIX}{name}").into()
    }

    #[must_use]
    pub const fn is_raster(self) -> bool {
        matches!(self, Self::Rithmic)
    }
}

/// Provider attribution artwork that ships pre-rendered at exact 1x/2x densities.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AttributionMark {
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
    pub const ALL: [Self; 1] = [Self::PoweredByOmne];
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
            (Self::PoweredByOmne, aeris_design_system::ThemeMode::Light) => 134.0,
            (Self::PoweredByOmne, aeris_design_system::ThemeMode::Dark) => 118.0,
        }
    }

    #[must_use]
    pub fn path(self, mode: aeris_design_system::ThemeMode, density: MarkDensity) -> SharedString {
        let name = match self {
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
            .chain(UiIcon::ALL.iter().copied().map(UiIcon::path))
            .chain(SeriesIcon::ALL.into_iter().map(SeriesIcon::path))
            .chain(BrandAsset::ALL.into_iter().map(BrandAsset::path))
            .chain(ExchangeLogo::ALL.into_iter().map(ExchangeLogo::path))
            .chain(AttributionMark::all_paths())
            .filter(|asset| path.is_empty() || asset.starts_with(path))
            .collect())
    }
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
        "rithmic.png" => include_bytes!("../../assets/exchange_assets/exchange_logo/rithmic.png"),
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
            .chain(UiIcon::ALL.iter().copied().map(UiIcon::path));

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
            let bytes = assets
                .load(icon.path().as_ref())
                .expect("load test fixture")
                .expect("UI icon");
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
        for &icon in UiIcon::ALL {
            let path = icon.path();
            assert!(paths.insert(path.clone()), "duplicate asset path: {path}");
            let bytes = assets
                .load(path.as_ref())
                .expect("load test fixture")
                .expect("UI icon");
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
                        .expect("load test fixture")
                        .expect("attribution mark");
                    assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"), "{path}");
                    let dimension = |offset: usize| {
                        f64::from(u32::from_be_bytes(
                            bytes[offset..offset + 4]
                                .try_into()
                                .expect("try_into should succeed"),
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
                .expect("load test fixture")
                .expect("series icon");
            let svg = std::str::from_utf8(&bytes).expect("valid UTF-8");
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
    }

    #[test]
    fn exchange_logos_have_valid_raster_or_vector_content() {
        let assets = AerisAssets;
        for logo in ExchangeLogo::ALL {
            let bytes = assets
                .load(logo.path().as_ref())
                .expect("load test fixture")
                .expect("exchange logo");
            if logo.is_raster() {
                assert!(
                    bytes.len() >= 24 && bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
                    "{}",
                    logo.path()
                );
                let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
                let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
                assert!(width > 0 && height > 0, "{}", logo.path());
            } else {
                let svg = std::str::from_utf8(&bytes).expect("valid UTF-8");
                assert!(svg.contains("<svg"), "{}", logo.path());
                assert!(!svg.contains("<image"), "{}", logo.path());
            }
        }
    }

    #[test]
    fn brand_marks_use_their_native_view_boxes() {
        let assets = AerisAssets;
        for logo in BrandAsset::ALL {
            let bytes = assets
                .load(logo.path().as_ref())
                .expect("load test fixture")
                .expect("brand logo");
            let svg = std::str::from_utf8(&bytes).expect("valid UTF-8");
            assert!(svg.contains("<svg"), "{}", logo.path());
            assert!(!svg.contains("<image"), "{}", logo.path());
        }

        let main_logo = assets
            .load(BrandAsset::MainLogo.path().as_ref())
            .expect("load test fixture")
            .expect("main brand logo");
        assert!(
            std::str::from_utf8(&main_logo)
                .expect("valid UTF-8")
                .contains("viewBox=\"0 0 54 54\"")
        );
        for mark in [BrandAsset::LogomarkDark, BrandAsset::LogomarkWhite] {
            let bytes = assets
                .load(mark.path().as_ref())
                .expect("load test fixture")
                .expect("logomark");
            let svg = std::str::from_utf8(&bytes).expect("valid UTF-8");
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
            let bytes = assets
                .load(path.as_ref())
                .expect("load test fixture")
                .expect("asset bytes");
            let header = std::str::from_utf8(&bytes[..bytes.len().min(768)]).expect("valid UTF-8");
            let svg = header.find("<svg").expect("matching entry");
            let width = header[svg..].find("width=\"").expect("matching entry") + svg + 7;
            let rest = &header[width..];
            let end = rest.find('"').expect("matching entry");
            let intrinsic: f32 = rest[..end].parse().expect("parse should succeed");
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
            if logo.is_raster() {
                let bytes = assets
                    .load(logo.path().as_ref())
                    .expect("load test fixture")
                    .expect("raster exchange logo");
                let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
                let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
                assert!(width > 0 && height > 0, "{}", logo.path());
            } else {
                let image = rasterize(&logo.path(), 20.0, 2.0);
                assert_eq!(image.frame_count(), 1);
                assert!(image.size(0).width.0 > 0);
                assert!(image.size(0).height.0 > 0);
            }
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
