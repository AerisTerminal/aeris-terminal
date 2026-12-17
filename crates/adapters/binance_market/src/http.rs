//! Binance public HTTPS client (exchangeInfo, tickers, klines, depth snapshots).

use std::{
    io::Read,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use aeris_crypto_common::{CryptoError, CryptoResult};
use aeris_market_data::BarPeriod;
use aeris_platform_runtime::CancellableHttpClient;
use ureq::http::{StatusCode, header::RETRY_AFTER};

use crate::{
    book::{BinanceDepthSnapshot, decode_depth_snapshot},
    candles::{
        BinanceCandlePage, MAXIMUM_BINANCE_FUTURES_CANDLES, MAXIMUM_BINANCE_SPOT_CANDLES,
        binance_interval_for_period, decode_candle_page,
    },
    endpoints::{BINANCE_FUTURES_REST_URL, BINANCE_SPOT_FALLBACK_REST_URL, BINANCE_SPOT_REST_URL},
    identity::BinanceMarketKind,
    meta::{BinanceCatalog, decode_exchange_info, decode_ticker_volumes},
    trades::decode_rest_agg_trades,
};

/// Bounds for one Binance REST request.
#[derive(Clone, Copy, Debug)]
pub struct BinanceHttpConfig {
    pub timeout: Duration,
    pub maximum_bytes: usize,
}

impl Default for BinanceHttpConfig {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(15),
            maximum_bytes: 16 * 1024 * 1024,
        }
    }
}

/// Reusable cancellable HTTP client owned by one worker thread.
#[derive(Default)]
pub struct BinanceHttpClient {
    http: CancellableHttpClient,
}

/// Bounded time range and clock used to separate forming candles.
pub(crate) struct CandleRequest {
    pub period: BarPeriod,
    pub start_millis: i64,
    pub end_millis: i64,
    pub limit: usize,
    pub now_millis: i64,
}

/// One trade backfill bound to its subscription and sequence cursor.
pub struct TradeBackfill<'a> {
    pub kind: BinanceMarketKind,
    pub wire_symbol: &'a str,
    pub instrument_id: &'a str,
    pub entitlement_id: &'a str,
    pub session_generation: u64,
    pub next_sequence: &'a mut u64,
    pub received_unix_nanos: i64,
    pub max_pages: usize,
}

impl BinanceHttpClient {
    /// Fetches a bounded page of historical candles for a Futures or Spot symbol.
    ///
    /// # Errors
    /// Returns an error for unsupported intervals, cancellation, transport failure, or malformed JSON.
    pub(crate) fn fetch_klines(
        &mut self,
        kind: BinanceMarketKind,
        wire_symbol: &str,
        request: &CandleRequest,
        config: BinanceHttpConfig,
        stop: &Arc<AtomicBool>,
    ) -> CryptoResult<BinanceCandlePage> {
        let CandleRequest {
            period,
            start_millis,
            end_millis,
            limit,
            now_millis,
        } = *request;
        if stop.load(Ordering::Acquire) {
            return Err(CryptoError::History(
                "binance history request was cancelled".to_string(),
            ));
        }
        let interval = binance_interval_for_period(period)?;
        let cap = match kind {
            BinanceMarketKind::UsdmPerp => limit.clamp(1, MAXIMUM_BINANCE_FUTURES_CANDLES),
            BinanceMarketKind::Spot => limit.clamp(1, MAXIMUM_BINANCE_SPOT_CANDLES),
        };
        let query = format!(
            "symbol={wire_symbol}&interval={interval}&startTime={start_millis}&endTime={end_millis}&limit={cap}"
        );
        self.http.set_cancellation(stop);
        let bytes = match kind {
            BinanceMarketKind::UsdmPerp => {
                let url = format!("{BINANCE_FUTURES_REST_URL}/fapi/v1/klines?{query}");
                get_with_agent(self.http.agent(), &url, config)?
            }
            BinanceMarketKind::Spot => spot_bytes(
                self.http.agent(),
                format_args!("/api/v3/klines?{query}"),
                config,
            )?,
        };
        decode_candle_page(&bytes, now_millis)
    }

    /// Fetches a REST order-book snapshot (`/depth?limit=1000`).
    ///
    /// # Errors
    /// Returns an error on cancellation, transport failure, or malformed payload.
    pub fn fetch_depth_snapshot(
        &mut self,
        kind: BinanceMarketKind,
        wire_symbol: &str,
        limit: usize,
        config: BinanceHttpConfig,
        stop: &Arc<AtomicBool>,
    ) -> CryptoResult<BinanceDepthSnapshot> {
        if stop.load(Ordering::Acquire) {
            return Err(CryptoError::Transport(
                "binance depth snapshot request was cancelled".to_string(),
            ));
        }
        let cap = limit.clamp(5, 1_000);
        self.http.set_cancellation(stop);
        let bytes = match kind {
            BinanceMarketKind::UsdmPerp => {
                let url = format!(
                    "{BINANCE_FUTURES_REST_URL}/fapi/v1/depth?symbol={wire_symbol}&limit={cap}"
                );
                get_with_agent(self.http.agent(), &url, config)?
            }
            BinanceMarketKind::Spot => spot_bytes(
                self.http.agent(),
                format_args!("/api/v3/depth?symbol={wire_symbol}&limit={cap}"),
                config,
            )?,
        };
        decode_depth_snapshot(&bytes)
    }

    /// Fetches up to `max_pages` (capped at 5) recent 1,000-trade pages from `/aggTrades`
    /// in chronological order to backfill footprints, CVD, and big trades on subscription.
    ///
    /// # Errors
    /// Returns an error on cancellation, transport failure, or malformed payload.
    pub fn fetch_recent_agg_trades(
        &mut self,
        request: TradeBackfill<'_>,
        config: BinanceHttpConfig,
        stop: &Arc<AtomicBool>,
    ) -> CryptoResult<Vec<(u64, aeris_market_data::MarketTrade)>> {
        let TradeBackfill {
            kind,
            wire_symbol,
            instrument_id,
            entitlement_id,
            session_generation,
            next_sequence,
            received_unix_nanos,
            max_pages,
        } = request;
        let pages = max_pages.clamp(1, 5);
        let mut by_id = std::collections::BTreeMap::new();
        let mut next_from_id: Option<u64> = None;

        for _ in 0..pages {
            if stop.load(Ordering::Acquire) {
                return Err(CryptoError::Transport(
                    "binance aggTrades backfill request was cancelled".to_string(),
                ));
            }
            let bytes = self.agg_trade_page(kind, wire_symbol, next_from_id, config, stop)?;
            let decoded = decode_rest_agg_trades(
                &bytes,
                instrument_id,
                entitlement_id,
                session_generation,
                next_sequence,
                received_unix_nanos,
            )?;
            let Some(earliest_id) = decoded.iter().map(|(id, _)| *id).min() else {
                break;
            };
            let page_len = decoded.len();
            for (id, trade) in decoded {
                by_id.insert(id, trade);
            }
            if page_len < 1_000 || earliest_id == 0 {
                break;
            }
            let prev_from = earliest_id.saturating_sub(1_000);
            if next_from_id == Some(prev_from) {
                break;
            }
            next_from_id = Some(prev_from);
        }

        // Re-sequence chronologically so source_sequence is strictly increasing.
        let mut out = Vec::with_capacity(by_id.len());
        for (id, mut trade) in by_id {
            *next_sequence = next_sequence.saturating_add(1).max(1);
            trade.metadata.source_sequence = *next_sequence;
            out.push((id, trade));
        }
        Ok(out)
    }

    fn agg_trade_page(
        &mut self,
        kind: BinanceMarketKind,
        wire_symbol: &str,
        next_from_id: Option<u64>,
        config: BinanceHttpConfig,
        stop: &Arc<AtomicBool>,
    ) -> CryptoResult<Vec<u8>> {
        let query = match next_from_id {
            Some(from_id) => format!("symbol={wire_symbol}&fromId={from_id}&limit=1000"),
            None => format!("symbol={wire_symbol}&limit=1000"),
        };
        self.http.set_cancellation(stop);
        match kind {
            BinanceMarketKind::UsdmPerp => {
                let url = format!("{BINANCE_FUTURES_REST_URL}/fapi/v1/aggTrades?{query}");
                get_with_agent(self.http.agent(), &url, config)
            }
            BinanceMarketKind::Spot => spot_bytes(
                self.http.agent(),
                format_args!("/api/v3/aggTrades?{query}"),
                config,
            ),
        }
    }
}

fn spot_bytes(
    agent: &ureq::Agent,
    path: impl std::fmt::Display,
    config: BinanceHttpConfig,
) -> CryptoResult<Vec<u8>> {
    match request_bytes(agent, &format!("{BINANCE_SPOT_REST_URL}{path}"), config) {
        Err(HttpFailure::Other(_)) => get_with_agent(
            agent,
            &format!("{BINANCE_SPOT_FALLBACK_REST_URL}{path}"),
            config,
        ),
        result => result.map_err(HttpFailure::into_crypto),
    }
}

/// Fetches the combined Binance USDT-M Perpetual + Spot catalog with 24h volume ranking.
///
/// If one segment is temporarily unavailable (e.g., regional restriction on Futures),
/// the remaining healthy segment still loads cleanly.
///
/// # Errors
/// Returns an error only when both Futures and Spot catalog requests fail.
pub fn fetch_catalog(config: BinanceHttpConfig) -> CryptoResult<BinanceCatalog> {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    let agent = AGENT.get_or_init(|| CancellableHttpClient::default().into_agent());

    let mut instruments = Vec::new();
    let mut errors = Vec::new();

    let spot_query =
        "/api/v3/exchangeInfo?permissions=SPOT&symbolStatus=TRADING&showPermissionSets=false";
    let (fut_info, fut_vol, spot_info, spot_vol) = std::thread::scope(|scope| {
        let futures_info_task = scope.spawn(|| {
            get_with_agent(
                agent,
                &format!("{BINANCE_FUTURES_REST_URL}/fapi/v1/exchangeInfo"),
                config,
            )
        });
        let futures_volumes_task = scope.spawn(|| {
            get_with_agent(
                agent,
                &format!("{BINANCE_FUTURES_REST_URL}/fapi/v1/ticker/24hr"),
                config,
            )
            .map_or_default(|bytes| decode_ticker_volumes(&bytes))
        });
        let spot_info_task = scope.spawn(|| spot_bytes(agent, spot_query, config));
        let spot_volumes_task = scope.spawn(|| {
            spot_bytes(agent, "/api/v3/ticker/24hr", config)
                .map_or_default(|bytes| decode_ticker_volumes(&bytes))
        });
        (
            futures_info_task.join().unwrap_or_else(|_| {
                Err(CryptoError::Transport(
                    "binance futures exchangeInfo worker panicked".to_string(),
                ))
            }),
            futures_volumes_task.join().unwrap_or_default(),
            spot_info_task.join().unwrap_or_else(|_| {
                Err(CryptoError::Transport(
                    "binance spot exchangeInfo worker panicked".to_string(),
                ))
            }),
            spot_volumes_task.join().unwrap_or_default(),
        )
    });

    for (result, kind, volumes) in [
        (fut_info, BinanceMarketKind::UsdmPerp, fut_vol),
        (spot_info, BinanceMarketKind::Spot, spot_vol),
    ] {
        match result.and_then(|bytes| decode_exchange_info(&bytes, kind, &volumes)) {
            Ok(mut segment) => instruments.append(&mut segment),
            Err(error) => errors.push(error),
        }
    }

    if instruments.is_empty() {
        return Err(errors.into_iter().next().unwrap_or_else(|| {
            CryptoError::Transport("binance catalog is unavailable".to_string())
        }));
    }
    Ok(BinanceCatalog::from_instruments(instruments))
}

/// Every Binance HTTP caller in this process shares one egress cooldown.
/// Requests already admitted can complete; no new request waits on the socket.
static COOLDOWN: Mutex<Option<RateLimit>> = Mutex::new(None);

#[derive(Clone, Copy)]
struct RateLimit {
    status: StatusCode,
    /// An unrepresentably large server delay must not shorten the cooldown.
    until: Option<Instant>,
}

#[derive(Debug)]
enum HttpFailure {
    RateLimited {
        status: StatusCode,
        remaining: Option<Duration>,
    },
    Other(CryptoError),
}

impl HttpFailure {
    fn into_crypto(self) -> CryptoError {
        match self {
            Self::RateLimited {
                status,
                remaining: Some(remaining),
            } => {
                let secs = remaining.as_secs() + u64::from(remaining.subsec_nanos() != 0);
                CryptoError::Transport(format!(
                    "binance REST cooldown (HTTP {}); retry in {secs}s",
                    status.as_u16(),
                ))
            }
            Self::RateLimited {
                status,
                remaining: None,
            } => CryptoError::Transport(format!(
                "binance REST cooldown (HTTP {}); provider delay exceeds the local clock range",
                status.as_u16(),
            )),
            Self::Other(error) => error,
        }
    }
}

impl RateLimit {
    fn active(self, now: Instant) -> Option<HttpFailure> {
        let remaining = self.until.map(|until| until.saturating_duration_since(now));
        if remaining.is_some_and(|remaining| remaining.is_zero()) {
            return None;
        }
        Some(HttpFailure::RateLimited {
            status: self.status,
            remaining,
        })
    }
}

fn note_rate_limit(status: StatusCode, retry_after: Option<&str>) -> HttpFailure {
    let seconds = retry_after
        .and_then(|value| value.trim().parse::<u64>().ok())
        .filter(|seconds| *seconds > 0)
        .unwrap_or_else(|| {
            if status == StatusCode::IM_A_TEAPOT {
                // The published maximum Spot IP ban when its retry hint is unavailable.
                3 * 24 * 60 * 60
            } else {
                60
            }
        });
    let mut cooldown = COOLDOWN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let now = Instant::now();
    let longer = RateLimit {
        status,
        until: now.checked_add(Duration::from_secs(seconds)),
    };
    let current = cooldown.get_or_insert(longer);
    // A response from a request already in flight must never shorten the hold.
    if current.until.is_some() && (longer.until.is_none() || longer.until > current.until) {
        *current = longer;
    }
    current.active(now).expect("a positive delay was installed")
}

pub(crate) fn get_with_agent(
    agent: &ureq::Agent,
    url: &str,
    config: BinanceHttpConfig,
) -> CryptoResult<Vec<u8>> {
    request_bytes(agent, url, config).map_err(HttpFailure::into_crypto)
}

fn request_bytes(
    agent: &ureq::Agent,
    url: &str,
    config: BinanceHttpConfig,
) -> Result<Vec<u8>, HttpFailure> {
    let cooling = COOLDOWN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .and_then(|limit| limit.active(Instant::now()));
    if let Some(error) = cooling {
        return Err(error);
    }
    let transport = |message| HttpFailure::Other(CryptoError::Transport(message));
    let mut response = agent
        .get(url)
        .config()
        .timeout_global(Some(config.timeout))
        .http_status_as_error(false)
        .build()
        .call()
        .map_err(|error| transport(http_error_summary(&error)))?;
    let status = response.status();
    if matches!(
        status,
        StatusCode::TOO_MANY_REQUESTS | StatusCode::IM_A_TEAPOT
    ) {
        return Err(note_rate_limit(
            status,
            response
                .headers()
                .get(RETRY_AFTER)
                .and_then(|value| value.to_str().ok()),
        ));
    }
    if !status.is_success() {
        return Err(transport(http_error_summary(&ureq::Error::StatusCode(
            status.as_u16(),
        ))));
    }
    let mut bytes = Vec::new();
    response
        .body_mut()
        .as_reader()
        .take(config.maximum_bytes as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| transport("binance HTTP response is unreadable".to_string()))?;
    if bytes.len() > config.maximum_bytes {
        return Err(transport(
            "binance HTTP response exceeds the bound".to_string(),
        ));
    }
    Ok(bytes)
}

fn http_error_summary(error: &ureq::Error) -> String {
    match error {
        ureq::Error::StatusCode(451) => {
            "binance endpoint is restricted in this region (HTTP 451)".to_string()
        }
        ureq::Error::StatusCode(code) => format!("binance HTTP request failed (HTTP {code})"),
        ureq::Error::Timeout(_) => "binance HTTP request timed out".to_string(),
        _ => "binance HTTP request failed".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use ureq::unversioned::{
        resolver::{ResolvedSocketAddrs, Resolver},
        transport::{Buffers, ConnectionDetails, Connector, LazyBuffers, NextTimeout, Transport},
    };

    type BlockedReply = (mpsc::Sender<()>, Mutex<mpsc::Receiver<()>>);

    #[derive(Debug)]
    struct Fixture {
        calls: Arc<Mutex<Vec<String>>>,
        ban_reply: Option<BlockedReply>,
    }

    impl Resolver for Fixture {
        fn resolve(
            &self,
            _: &ureq::http::Uri,
            _: &ureq::config::Config,
            _: NextTimeout,
        ) -> Result<ResolvedSocketAddrs, ureq::Error> {
            let mut addresses = self.empty();
            addresses.push("127.0.0.1:1".parse().expect("unused fixture address"));
            Ok(addresses)
        }
    }

    impl Connector for Fixture {
        type Out = Reply;

        fn connect(
            &self,
            details: &ConnectionDetails<'_>,
            _: Option<()>,
        ) -> Result<Option<Reply>, ureq::Error> {
            let host = details.uri.host().expect("fixture host");
            self.calls.lock().expect("request log").push(host.into());
            let response: &'static [u8] = if details.uri.path() == "/limit"
                && Some(host) == BINANCE_SPOT_REST_URL.strip_prefix("https://")
            {
                b"HTTP/1.1 429 Too Many Requests\r\nRetry-After: 600\r\nContent-Length: 0\r\n\r\n"
            } else if let Some((sent, release)) = &self.ban_reply {
                sent.send(()).expect("request admitted");
                release
                    .lock()
                    .expect("ban reply")
                    .recv_timeout(Duration::from_secs(3))
                    .expect("release in-flight HTTP 418");
                b"HTTP/1.1 418 I'm a Teapot\r\nRetry-After: 900\r\nContent-Length: 0\r\n\r\n"
            } else {
                b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n[]"
            };
            Ok(Some(Reply {
                response,
                buffers: LazyBuffers::new(1024, 1024),
            }))
        }
    }

    #[derive(Debug)]
    struct Reply {
        response: &'static [u8],
        buffers: LazyBuffers,
    }

    impl Transport for Reply {
        fn buffers(&mut self) -> &mut dyn Buffers {
            &mut self.buffers
        }
        fn transmit_output(&mut self, _: usize, _: NextTimeout) -> Result<(), ureq::Error> {
            Ok(())
        }
        fn await_input(&mut self, _: NextTimeout) -> Result<bool, ureq::Error> {
            let amount = self.response.len();
            self.buffers.input_append_buf()[..amount].copy_from_slice(self.response);
            self.buffers.input_appended(amount);
            self.response = &[];
            Ok(amount != 0)
        }
        fn is_open(&mut self) -> bool {
            false
        }
        fn is_tls(&self) -> bool {
            true
        }
    }

    #[test]
    fn binance_cooldown_blocks_spot_fallback_and_other_agents() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let agent = |ban_reply| {
            ureq::Agent::with_parts(
                ureq::Agent::config_builder().proxy(None).build(),
                Fixture {
                    calls: Arc::clone(&calls),
                    ban_reply,
                },
                Fixture {
                    calls: Arc::clone(&calls),
                    ban_reply: None,
                },
            )
        };
        let config = BinanceHttpConfig::default();
        let spot = agent(None);
        let futures = agent(None);
        let (sent, pending) = mpsc::channel();
        let (reply, release) = mpsc::channel();
        let in_flight = agent(Some((sent, Mutex::new(release))));
        std::thread::scope(|scope| {
            let ban = scope.spawn(|| request_bytes(&in_flight, BINANCE_FUTURES_REST_URL, config));
            pending
                .recv_timeout(Duration::from_secs(3))
                .expect("second request already admitted");

            assert!(
                spot_bytes(&spot, "/limit", config).is_err(),
                "a 429 cannot fall back"
            );
            assert!(matches!(
                request_bytes(&futures, BINANCE_FUTURES_REST_URL, config),
                Err(HttpFailure::RateLimited { status: StatusCode::TOO_MANY_REQUESTS, remaining: Some(wait) })
                    if wait > Duration::from_secs(590)
            ));
            reply.send(()).expect("release the in-flight ban");
            assert!(matches!(
                ban.join().expect("in-flight request"),
                Err(HttpFailure::RateLimited { status: StatusCode::IM_A_TEAPOT, remaining: Some(wait) })
                    if wait > Duration::from_secs(890)
            ));

            // Another independent client sees the longer ban; there were only two actual sends.
            assert!(matches!(
                request_bytes(&futures, BINANCE_FUTURES_REST_URL, config),
                Err(HttpFailure::RateLimited { status: StatusCode::IM_A_TEAPOT, remaining: Some(wait) })
                    if wait > Duration::from_secs(890)
            ));
            assert_eq!(calls.lock().expect("request log").len(), 2);
        });
    }
}
