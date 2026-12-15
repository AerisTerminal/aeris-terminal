//! Browser `WebSocket` transport for `wasm32` targets.
//!
//! Browser `WebSocket` handles and JS closures live in a thread-local registry
//! indexed by monotonic socket ID, keeping [`MarketSocket`] `Send` with zero
//! `unsafe` code while preserving bounded buffering and deterministic cleanup
//! on drop.

use std::{
    cell::RefCell,
    collections::{BTreeMap, VecDeque},
    fmt,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use wasm_bindgen::{JsCast as _, closure::Closure};
use web_sys::{BinaryType, CloseEvent, ErrorEvent, MessageEvent, WebSocket};
use web_time::Instant;

/// Largest single WebSocket message accepted from a provider feed (32 MiB).
pub const MAXIMUM_MARKET_SOCKET_MESSAGE_BYTES: usize = 32 * 1024 * 1024;
const MAXIMUM_BUFFERED_FRAMES: usize = 2_048;

static NEXT_SOCKET_ID: AtomicU64 = AtomicU64::new(1);

/// Redacted socket failure.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MarketSocketError {
    InvalidUrl,
    DeadlineOverflow,
    Cancelled,
    Resolution,
    Connect,
    Setup,
    Tls,
    Handshake,
    Send,
    TimedOut,
    Read(MarketSocketReadFailure),
    Binary,
    Pong,
    Closed,
}

/// Redacted cause of a broken socket read.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MarketSocketReadFailure {
    ResetWithoutClose,
    Protocol,
    Oversized,
    InvalidText,
    Tls,
    Io(std::io::ErrorKind),
    Other,
}

impl fmt::Display for MarketSocketReadFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ResetWithoutClose => formatter.write_str("peer reset without a close frame"),
            Self::Protocol => formatter.write_str("WebSocket protocol violation"),
            Self::Oversized => formatter.write_str("message exceeded the size bound"),
            Self::InvalidText => formatter.write_str("text frame was not UTF-8"),
            Self::Tls => formatter.write_str("TLS failure"),
            Self::Io(kind) => write!(formatter, "I/O error: {kind}"),
            Self::Other => formatter.write_str("unclassified WebSocket failure"),
        }
    }
}

impl MarketSocketError {
    #[must_use]
    pub const fn is_read_timeout(self) -> bool {
        matches!(self, Self::TimedOut)
    }
}

impl fmt::Display for MarketSocketError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::InvalidUrl => "market socket URL is invalid",
            Self::DeadlineOverflow => "market socket deadline overflowed",
            Self::Cancelled => "market socket cancelled",
            Self::Resolution => "market socket resolution failed",
            Self::Connect => "market socket connect failed",
            Self::Setup => "market socket setup failed",
            Self::Tls => "market socket TLS setup failed",
            Self::Handshake => "market socket handshake failed",
            Self::Send => "market socket send failed",
            Self::TimedOut => "market socket read timed out",
            Self::Read(failure) => {
                return write!(formatter, "market socket read failed: {failure}");
            }
            Self::Binary => "market socket sent binary",
            Self::Pong => "market socket pong failed",
            Self::Closed => "market socket closed",
        };
        formatter.write_str(message)
    }
}

impl std::error::Error for MarketSocketError {}

/// One event read from the market feed.
#[derive(Debug, PartialEq, Eq)]
pub enum MarketSocketEvent {
    Text(String),
    Pong,
}

/// Frame delivered by a browser WebSocket (text or binary protobuf).
#[derive(Debug, PartialEq, Eq)]
pub enum WebSocketFrame {
    Text(String),
    Binary(Vec<u8>),
}

/// Outcome of a zero-copy text frame read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MarketSocketPoll {
    Text,
    Pong,
}

/// Handle that closes the browser WebSocket on cancellation.
#[derive(Clone, Debug)]
pub struct MarketSocketShutdown {
    id: u64,
    closed: Arc<AtomicBool>,
}

impl MarketSocketShutdown {
    pub fn shutdown(&self) {
        self.closed.store(true, Ordering::Release);
        close_registered_socket(self.id);
    }
}

struct SharedState {
    inbox: VecDeque<WebSocketFrame>,
    error: Option<MarketSocketError>,
    open: bool,
    closed: bool,
}

struct RegisteredSocket {
    socket: WebSocket,
    state: Rc<RefCell<SharedState>>,
    _on_open: Closure<dyn FnMut()>,
    _on_message: Closure<dyn FnMut(MessageEvent)>,
    _on_error: Closure<dyn FnMut(ErrorEvent)>,
    _on_close: Closure<dyn FnMut(CloseEvent)>,
}

impl Drop for RegisteredSocket {
    fn drop(&mut self) {
        self.socket.set_onopen(None);
        self.socket.set_onmessage(None);
        self.socket.set_onerror(None);
        self.socket.set_onclose(None);
        drop(self.socket.close());
    }
}

thread_local! {
    static SOCKET_REGISTRY: RefCell<BTreeMap<u64, RegisteredSocket>> =
        const { RefCell::new(BTreeMap::new()) };
}

fn close_registered_socket(id: u64) {
    SOCKET_REGISTRY.with(|registry| {
        if let Some(entry) = registry.borrow().get(&id) {
            drop(entry.socket.close());
        }
    });
}

/// Safe `Send` handle to a browser `WebSocket` registered on the browser thread.
pub struct MarketSocket {
    id: u64,
    shutdown: MarketSocketShutdown,
}

impl MarketSocket {
    /// Opens a browser `wss://` connection immediately.
    ///
    /// # Errors
    /// Returns [`MarketSocketError`] when the URL is rejected or cancelled.
    pub fn connect(
        url: &str,
        _timeout: Duration,
        stop: &Arc<AtomicBool>,
    ) -> Result<(Self, MarketSocketShutdown), MarketSocketError> {
        if stop.load(Ordering::Acquire) {
            return Err(MarketSocketError::Cancelled);
        }
        if !url.starts_with("wss://") && !url.starts_with("ws://") {
            return Err(MarketSocketError::InvalidUrl);
        }
        let socket = WebSocket::new(url).map_err(|_| MarketSocketError::Connect)?;
        socket.set_binary_type(BinaryType::Arraybuffer);

        let state = Rc::new(RefCell::new(SharedState {
            inbox: VecDeque::new(),
            error: None,
            open: false,
            closed: false,
        }));

        let open_state = Rc::clone(&state);
        let on_open = Closure::wrap(Box::new(move || {
            open_state.borrow_mut().open = true;
        }) as Box<dyn FnMut()>);
        socket.set_onopen(Some(on_open.as_ref().unchecked_ref()));

        let msg_state = Rc::clone(&state);
        let on_message = Closure::wrap(Box::new(move |event: MessageEvent| {
            let data = event.data();
            let mut guard = msg_state.borrow_mut();
            if guard.inbox.len() >= MAXIMUM_BUFFERED_FRAMES {
                guard.error = Some(MarketSocketError::Read(MarketSocketReadFailure::Oversized));
                return;
            }
            if let Some(text) = data.as_string() {
                if text.len() > MAXIMUM_MARKET_SOCKET_MESSAGE_BYTES {
                    guard.error = Some(MarketSocketError::Read(MarketSocketReadFailure::Oversized));
                } else {
                    guard.inbox.push_back(WebSocketFrame::Text(text));
                }
            } else if let Ok(buffer) = data.dyn_into::<js_sys::ArrayBuffer>() {
                let bytes = js_sys::Uint8Array::new(&buffer).to_vec();
                if bytes.len() > MAXIMUM_MARKET_SOCKET_MESSAGE_BYTES {
                    guard.error = Some(MarketSocketError::Read(MarketSocketReadFailure::Oversized));
                } else {
                    guard.inbox.push_back(WebSocketFrame::Binary(bytes));
                }
            }
        }) as Box<dyn FnMut(MessageEvent)>);
        socket.set_onmessage(Some(on_message.as_ref().unchecked_ref()));

        let err_state = Rc::clone(&state);
        let on_error = Closure::wrap(Box::new(move |_event: ErrorEvent| {
            let mut guard = err_state.borrow_mut();
            if guard.error.is_none() {
                guard.error = Some(MarketSocketError::Read(MarketSocketReadFailure::Other));
            }
        }) as Box<dyn FnMut(ErrorEvent)>);
        socket.set_onerror(Some(on_error.as_ref().unchecked_ref()));

        let close_state = Rc::clone(&state);
        let on_close = Closure::wrap(Box::new(move |_event: CloseEvent| {
            close_state.borrow_mut().closed = true;
        }) as Box<dyn FnMut(CloseEvent)>);
        socket.set_onclose(Some(on_close.as_ref().unchecked_ref()));

        let id = NEXT_SOCKET_ID.fetch_add(1, Ordering::Relaxed);
        SOCKET_REGISTRY.with(|registry| {
            registry.borrow_mut().insert(
                id,
                RegisteredSocket {
                    socket,
                    state,
                    _on_open: on_open,
                    _on_message: on_message,
                    _on_error: on_error,
                    _on_close: on_close,
                },
            );
        });

        let shutdown = MarketSocketShutdown {
            id,
            closed: Arc::new(AtomicBool::new(false)),
        };
        Ok((
            Self {
                id,
                shutdown: shutdown.clone(),
            },
            shutdown,
        ))
    }

    #[must_use]
    pub fn is_open(&self) -> bool {
        SOCKET_REGISTRY.with(|registry| {
            registry
                .borrow()
                .get(&self.id)
                .is_some_and(|entry| entry.state.borrow().open)
        })
    }

    #[must_use]
    pub fn shutdown_handle(&self) -> MarketSocketShutdown {
        self.shutdown.clone()
    }

    /// Initiates a clean browser WebSocket close.
    pub fn close(&mut self) {
        self.shutdown.shutdown();
    }

    /// Sends one UTF-8 text message.
    ///
    /// # Errors
    /// Returns [`MarketSocketError::Send`] if the browser socket rejects the write.
    pub fn send_text(&mut self, text: &str) -> Result<(), MarketSocketError> {
        if self.shutdown.closed.load(Ordering::Acquire) {
            return Err(MarketSocketError::Cancelled);
        }
        SOCKET_REGISTRY.with(|registry| {
            let borrowed = registry.borrow();
            let entry = borrowed.get(&self.id).ok_or(MarketSocketError::Closed)?;
            entry
                .socket
                .send_with_str(text)
                .map_err(|_| MarketSocketError::Send)
        })
    }

    /// Sends one binary frame (used by protobuf protocols such as Rithmic).
    ///
    /// # Errors
    /// Returns [`MarketSocketError::Send`] if the browser socket rejects the write.
    pub fn send_binary(&mut self, bytes: &[u8]) -> Result<(), MarketSocketError> {
        if self.shutdown.closed.load(Ordering::Acquire) {
            return Err(MarketSocketError::Cancelled);
        }
        SOCKET_REGISTRY.with(|registry| {
            let borrowed = registry.borrow();
            let entry = borrowed.get(&self.id).ok_or(MarketSocketError::Closed)?;
            entry
                .socket
                .send_with_u8_array(bytes)
                .map_err(|_| MarketSocketError::Send)
        })
    }

    /// Browser WebSockets manage protocol pings automatically.
    ///
    /// # Errors
    /// Returns [`MarketSocketError::Cancelled`] if shut down.
    pub fn send_ping(&mut self) -> Result<(), MarketSocketError> {
        if self.shutdown.closed.load(Ordering::Acquire) {
            return Err(MarketSocketError::Cancelled);
        }
        Ok(())
    }

    /// Non-blocking poll for the next frame (text or binary).
    ///
    /// # Errors
    /// Returns [`MarketSocketError::TimedOut`] when no frame is buffered yet,
    /// or a terminal socket error.
    pub fn try_read_frame(&mut self) -> Result<WebSocketFrame, MarketSocketError> {
        if self.shutdown.closed.load(Ordering::Acquire) {
            return Err(MarketSocketError::Cancelled);
        }
        SOCKET_REGISTRY.with(|registry| {
            let borrowed = registry.borrow();
            let entry = borrowed.get(&self.id).ok_or(MarketSocketError::Closed)?;
            let mut guard = entry.state.borrow_mut();
            if let Some(frame) = guard.inbox.pop_front() {
                return Ok(frame);
            }
            if let Some(error) = guard.error {
                return Err(error);
            }
            if guard.closed {
                return Err(MarketSocketError::Closed);
            }
            Err(MarketSocketError::TimedOut)
        })
    }

    /// Non-blocking text poll matching the native `MarketSocket` API.
    ///
    /// # Errors
    /// Returns [`MarketSocketError::TimedOut`] when quiet, or a socket error.
    pub fn read_event(
        &mut self,
        _deadline: Instant,
    ) -> Result<MarketSocketEvent, MarketSocketError> {
        match self.try_read_frame()? {
            WebSocketFrame::Text(text) => Ok(MarketSocketEvent::Text(text)),
            WebSocketFrame::Binary(_) => Err(MarketSocketError::Binary),
        }
    }

    /// Non-blocking zero-copy text callback matching the native `MarketSocket` API.
    ///
    /// # Errors
    /// Returns [`MarketSocketError::TimedOut`] when quiet, or a socket error.
    pub fn read_event_with(
        &mut self,
        deadline: Instant,
        mut on_text: impl FnMut(&str),
    ) -> Result<MarketSocketPoll, MarketSocketError> {
        match self.read_event(deadline)? {
            MarketSocketEvent::Text(text) => {
                on_text(&text);
                Ok(MarketSocketPoll::Text)
            }
            MarketSocketEvent::Pong => Ok(MarketSocketPoll::Pong),
        }
    }
}

impl Drop for MarketSocket {
    fn drop(&mut self) {
        self.shutdown.closed.store(true, Ordering::Release);
        SOCKET_REGISTRY.with(|registry| {
            registry.borrow_mut().remove(&self.id);
        });
    }
}
