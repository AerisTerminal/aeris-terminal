//! Browser `fetch`-backed HTTP client for `wasm32` targets.

use std::{
    fmt,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use wasm_bindgen::JsCast as _;
use wasm_bindgen_futures::JsFuture;
use web_sys::{AbortController, Headers, Request, RequestInit, RequestMode, Response};

/// Redacted browser HTTP error.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WebHttpError {
    Cancelled,
    Unavailable,
    Request(String),
    Status(u16),
    Decode,
}

impl fmt::Display for WebHttpError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled => formatter.write_str("HTTP request cancelled"),
            Self::Unavailable => formatter.write_str("browser fetch API is unavailable"),
            Self::Request(detail) => write!(formatter, "HTTP request failed: {detail}"),
            Self::Status(code) => write!(formatter, "HTTP status {code}"),
            Self::Decode => formatter.write_str("HTTP response body could not be decoded"),
        }
    }
}

impl std::error::Error for WebHttpError {}

/// Response returned by [`CancellableHttpClient`] on browser targets.
#[derive(Clone, Debug)]
pub struct WebHttpResponse {
    pub status: u16,
    pub body: Vec<u8>,
}

impl WebHttpResponse {
    /// Decodes the response bytes as UTF-8 text.
    ///
    /// # Errors
    /// Returns [`WebHttpError::Decode`] when the body is not valid UTF-8.
    pub fn into_text(self) -> Result<String, WebHttpError> {
        String::from_utf8(self.body).map_err(|_| WebHttpError::Decode)
    }
}

/// Redacted HTTP error returned by [`HttpAgent`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HttpClientError {
    StatusCode(u16),
    Timeout,
    HostNotFound,
    ConnectionFailed,
    Tls,
    Io(std::io::ErrorKind),
    ResponseTooLarge,
    Unreadable,
    Transport,
}

/// Target-neutral HTTP client handle on `wasm32`.
///
/// Async browser callers use [`fetch_bytes`]; synchronous calls return
/// [`HttpClientError::Transport`] so the browser main thread never blocks.
#[derive(Default)]
pub struct HttpAgent;

impl HttpAgent {
    /// Synchronous HTTP `GET` is not performed on the browser main thread; use [`fetch_bytes`].
    ///
    /// # Errors
    /// Always returns [`HttpClientError::Transport`] on single-threaded `wasm32`.
    pub fn get_bytes(
        &self,
        _url: &str,
        _timeout: std::time::Duration,
        _maximum_bytes: usize,
    ) -> Result<Vec<u8>, HttpClientError> {
        Err(HttpClientError::Transport)
    }

    /// Synchronous HTTP `POST` is not performed on the browser main thread; use [`fetch_bytes`].
    ///
    /// # Errors
    /// Always returns [`HttpClientError::Transport`] on single-threaded `wasm32`.
    pub fn post_json_bytes(
        &self,
        _url: &str,
        _body: &str,
        _timeout: std::time::Duration,
        _maximum_bytes: usize,
    ) -> Result<Vec<u8>, HttpClientError> {
        Err(HttpClientError::Transport)
    }
}

/// Exclusive reusable HTTP client for one provider-owned worker on `wasm32`.
pub struct CancellableHttpClient {
    agent: HttpAgent,
    stop: Mutex<Arc<AtomicBool>>,
}

impl Default for CancellableHttpClient {
    fn default() -> Self {
        Self {
            agent: HttpAgent,
            stop: Mutex::new(Arc::new(AtomicBool::new(false))),
        }
    }
}

impl CancellableHttpClient {
    /// Binds subsequent requests to `stop`.
    pub fn set_cancellation(&mut self, stop: &Arc<AtomicBool>) {
        *self
            .stop
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Arc::clone(stop);
    }

    #[must_use]
    pub const fn http_agent(&self) -> &HttpAgent {
        &self.agent
    }

    #[must_use]
    pub fn into_http_agent(self) -> HttpAgent {
        self.agent
    }

    fn is_cancelled(&self) -> bool {
        self.stop
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .load(Ordering::Acquire)
    }

    /// Executes an asynchronous browser `fetch` request.
    ///
    /// # Errors
    /// Returns [`WebHttpError`] when cancelled, the browser rejects the request,
    /// or the response bytes cannot be read.
    pub async fn send(
        &self,
        method: &str,
        url: &str,
        headers: &[(&str, &str)],
        body: Option<&[u8]>,
    ) -> Result<WebHttpResponse, WebHttpError> {
        if self.is_cancelled() {
            return Err(WebHttpError::Cancelled);
        }
        fetch_bytes(method, url, headers, body).await
    }
}

/// Performs a single CORS-mode browser `fetch` request returning status + raw bytes.
///
/// # Errors
/// Returns [`WebHttpError`] on network failure or decode error.
pub async fn fetch_bytes(
    method: &str,
    url: &str,
    headers: &[(&str, &str)],
    body: Option<&[u8]>,
) -> Result<WebHttpResponse, WebHttpError> {
    let window = web_sys::window().ok_or(WebHttpError::Unavailable)?;
    let init = RequestInit::new();
    init.set_method(method);
    init.set_mode(RequestMode::Cors);

    let controller = AbortController::new().ok();
    if let Some(ref ctrl) = controller {
        init.set_signal(Some(&ctrl.signal()));
    }
    if !headers.is_empty() {
        let js_headers = Headers::new().map_err(|_| WebHttpError::Unavailable)?;
        for (name, value) in headers {
            js_headers
                .append(name, value)
                .map_err(|_| WebHttpError::Request("invalid request header".to_string()))?;
        }
        init.set_headers(&js_headers);
    }
    if let Some(bytes) = body {
        let array = js_sys::Uint8Array::from(bytes);
        init.set_body(&array.into());
    }

    let request = Request::new_with_str_and_init(url, &init)
        .map_err(|_| WebHttpError::Request("invalid request URL or init".to_string()))?;
    let response_value = JsFuture::from(window.fetch_with_request(&request))
        .await
        .map_err(|_| WebHttpError::Request("network or CORS rejection".to_string()))?;
    let response: Response = response_value
        .dyn_into()
        .map_err(|_| WebHttpError::Decode)?;
    let status = response.status();
    let buffer_promise = response.array_buffer().map_err(|_| WebHttpError::Decode)?;
    let buffer = JsFuture::from(buffer_promise)
        .await
        .map_err(|_| WebHttpError::Decode)?;
    let bytes = js_sys::Uint8Array::new(&buffer).to_vec();
    Ok(WebHttpResponse {
        status,
        body: bytes,
    })
}
