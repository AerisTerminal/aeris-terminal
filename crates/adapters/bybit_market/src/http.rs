//! Bybit V5 public HTTPS client (instruments-info, tickers, klines).

use std::{
    io::Read,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use aeris_crypto_common::{CryptoError, CryptoResult};
use aeris_market_data::BarPeriod;
use aeris_platform_runtime::CancellableHttpClient;

use crate::{
    candles::{
        BybitCandlePage, MAXIMUM_BYBIT_CANDLES, bybit_interval_for_period, decode_candle_page,
    },
    endpoints::BYBIT_REST_URL,
    identity::BybitMarketKind,
    meta::{BybitCatalog, decode_instruments_page, decode_ticker_volumes},
};

/// Bounds for one Bybit REST request.
#[derive(Clone, Copy, Debug)]
pub struct BybitHttpConfig {
    pub timeout: Duration,
    pub maximum_bytes: usize,
}

impl Default for BybitHttpConfig {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(15),
            maximum_bytes: 16 * 1024 * 1024,
        }
    }
}

/// Parameters for fetching a bounded Bybit V5 klines page.
#[derive(Clone, Copy, Debug)]
pub struct BybitKlinesRequest<'a> {
    pub kind: BybitMarketKind,
    pub wire_symbol: &'a str,
    pub period: BarPeriod,
    pub start_millis: i64,
    pub end_millis: i64,
    pub limit: usize,
    pub now_millis: i64,
    pub config: BybitHttpConfig,
}

/// Reusable cancellable HTTP client owned by one worker thread.
#[derive(Default)]
pub struct BybitHttpClient {
    http: CancellableHttpClient,
}

impl BybitHttpClient {
    /// Fetches a bounded page of historical klines from `/v5/market/kline`.
    ///
    /// # Errors
    /// Returns an error on cancellation, unsupported interval, transport failure, or malformed JSON.
    pub fn fetch_klines(
        &mut self,
        request: BybitKlinesRequest<'_>,
        stop: &Arc<AtomicBool>,
    ) -> CryptoResult<BybitCandlePage> {
        if stop.load(Ordering::Acquire) {
            return Err(CryptoError::History(
                "bybit history request was cancelled".to_string(),
            ));
        }
        let interval = bybit_interval_for_period(request.period)?;
        let cap = request.limit.clamp(1, MAXIMUM_BYBIT_CANDLES);
        let url = format!(
            "{BYBIT_REST_URL}/v5/market/kline?category={}&symbol={}&interval={interval}&start={}&end={}&limit={cap}",
            request.kind.category(),
            request.wire_symbol,
            request.start_millis,
            request.end_millis
        );
        self.http.set_cancellation(stop);
        let bytes = get_with_agent(self.http.agent(), &url, request.config)?;
        decode_candle_page(&bytes, request.period, request.now_millis)
    }
}

/// Fetches the combined Bybit Linear Perpetual + Spot catalog with 24h turnover ranking.
///
/// # Errors
/// Returns an error only when both Linear and Spot catalog fetches fail.
pub fn fetch_catalog(config: BybitHttpConfig) -> CryptoResult<BybitCatalog> {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    let agent = AGENT.get_or_init(|| CancellableHttpClient::default().into_agent());

    let mut instruments = Vec::new();
    let mut errors = Vec::new();

    let (linear_result, spot_result) = std::thread::scope(|scope| {
        let linear_task =
            scope.spawn(|| fetch_segment_catalog(agent, BybitMarketKind::Linear, config));
        let spot_task = scope.spawn(|| fetch_segment_catalog(agent, BybitMarketKind::Spot, config));
        (
            linear_task.join().unwrap_or_else(|_| {
                Err(CryptoError::Transport(
                    "bybit linear catalog worker panicked".to_string(),
                ))
            }),
            spot_task.join().unwrap_or_else(|_| {
                Err(CryptoError::Transport(
                    "bybit spot catalog worker panicked".to_string(),
                ))
            }),
        )
    });

    for result in [linear_result, spot_result] {
        match result {
            Ok(mut items) => instruments.append(&mut items),
            Err(error) => errors.push(error),
        }
    }

    if instruments.is_empty() {
        return Err(errors.into_iter().next().unwrap_or_else(|| {
            CryptoError::Transport("bybit catalog is unavailable".to_string())
        }));
    }
    Ok(BybitCatalog::from_instruments(instruments))
}

fn fetch_segment_catalog(
    agent: &ureq::Agent,
    kind: BybitMarketKind,
    config: BybitHttpConfig,
) -> CryptoResult<Vec<crate::BybitInstrument>> {
    let (volumes, pages) = std::thread::scope(|scope| {
        let tickers_task = scope.spawn(|| {
            get_with_agent(
                agent,
                &format!(
                    "{BYBIT_REST_URL}/v5/market/tickers?category={}",
                    kind.category()
                ),
                config,
            )
            .map_or_default(|bytes| decode_ticker_volumes(&bytes))
        });
        let info_task = scope.spawn(|| {
            let mut raw_pages = Vec::new();
            let mut cursor: Option<String> = None;
            for _ in 0..8 {
                let url = match &cursor {
                    Some(c) => format!(
                        "{BYBIT_REST_URL}/v5/market/instruments-info?category={}&limit=1000&cursor={c}",
                        kind.category()
                    ),
                    None => format!(
                        "{BYBIT_REST_URL}/v5/market/instruments-info?category={}&limit=1000",
                        kind.category()
                    ),
                };
                let bytes = get_with_agent(agent, &url, config)?;
                let next = extract_next_cursor(&bytes);
                raw_pages.push(bytes);
                cursor = next;
                if cursor.is_none() {
                    break;
                }
            }
            Ok::<Vec<Vec<u8>>, CryptoError>(raw_pages)
        });
        (
            tickers_task.join().unwrap_or_default(),
            info_task.join().unwrap_or_else(|_| {
                Err(CryptoError::Transport(
                    "bybit instruments worker panicked".to_string(),
                ))
            }),
        )
    });
    let mut out = Vec::new();
    for bytes in pages? {
        let (mut page, _) = decode_instruments_page(&bytes, kind, &volumes)?;
        out.append(&mut page);
    }
    Ok(out)
}

fn extract_next_cursor(bytes: &[u8]) -> Option<String> {
    #[derive(serde::Deserialize)]
    struct Envelope {
        result: Option<ResultBody>,
    }
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct ResultBody {
        next_page_cursor: Option<String>,
    }
    serde_json::from_slice::<Envelope>(bytes)
        .ok()
        .and_then(|e| e.result)
        .and_then(|r| r.next_page_cursor)
        .filter(|c| !c.trim().is_empty())
}

pub(crate) fn get_with_agent(
    agent: &ureq::Agent,
    url: &str,
    config: BybitHttpConfig,
) -> CryptoResult<Vec<u8>> {
    let mut response = agent
        .get(url)
        .config()
        .timeout_global(Some(config.timeout))
        .build()
        .call()
        .map_err(|error| {
            CryptoError::Transport(match error {
                ureq::Error::StatusCode(code) => format!("bybit HTTP request failed (HTTP {code})"),
                ureq::Error::Timeout(_) => "bybit HTTP request timed out".to_string(),
                _ => "bybit HTTP request failed".to_string(),
            })
        })?;
    let mut bytes = Vec::new();
    response
        .body_mut()
        .as_reader()
        .take(config.maximum_bytes as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| CryptoError::Transport("bybit HTTP response is unreadable".to_string()))?;
    if bytes.len() > config.maximum_bytes {
        return Err(CryptoError::Transport(
            "bybit HTTP response exceeds the bound".to_string(),
        ));
    }
    Ok(bytes)
}
