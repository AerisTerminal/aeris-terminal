//! Browser `WebSocket` transport for Rithmic R|Protocol on `wasm32`.
//!
//! Uses `aeris_platform_runtime::MarketSocket` configured with
//! `BinaryType::Arraybuffer` to exchange length-prefixed protobuf frames directly
//! with Rithmic `wss://:443` gateways from the browser.

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

use aeris_platform_runtime::{
    MarketSocket, MarketSocketError, MarketSocketShutdown, WebSocketFrame,
};
use web_time::Instant;

use crate::{RithmicSessionError, RithmicSessionLimits, endpoint::RithmicEndpoint};

/// Browser TLS is managed by the browser's native TLS stack.
#[derive(Clone, Debug, Default)]
pub(crate) struct ClientConfig;

#[derive(Debug, Default)]
pub(crate) struct ConnectionAbort {
    aborted: AtomicBool,
    shutdown: Mutex<Option<MarketSocketShutdown>>,
}

impl ConnectionAbort {
    pub(crate) fn abort(&self) {
        self.aborted.store(true, Ordering::Release);
        if let Some(shutdown) = self
            .shutdown
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            shutdown.shutdown();
        }
    }
}

pub(crate) struct RithmicWebSocket {
    socket: MarketSocket,
    stop: Option<Arc<AtomicBool>>,
    deadline: Instant,
}

impl RithmicWebSocket {
    pub(crate) fn send_binary(&mut self, frame: &[u8]) -> Result<(), RithmicSessionError> {
        self.socket
            .send_binary(frame)
            .map_err(map_market_socket_error)
    }

    pub(crate) fn read_binary(&mut self) -> Result<Vec<u8>, RithmicSessionError> {
        if self
            .stop
            .as_ref()
            .is_some_and(|s| s.load(Ordering::Acquire))
        {
            return Err(RithmicSessionError::Cancelled);
        }
        if Instant::now() >= self.deadline {
            return Err(RithmicSessionError::Deadline);
        }
        match self.socket.try_read_frame() {
            Ok(WebSocketFrame::Binary(bytes)) => Ok(bytes),
            Ok(WebSocketFrame::Text(_)) => Err(RithmicSessionError::UnexpectedMessage),
            Err(error) => Err(map_market_socket_error(error)),
        }
    }

    pub(crate) fn close_now(&mut self) {
        self.socket.close();
    }

    pub(crate) fn close(&mut self, _frame: Option<()>) -> Result<(), RithmicSessionError> {
        self.socket.close();
        Ok(())
    }
}

pub(crate) fn default_tls_config() -> Result<ClientConfig, RithmicSessionError> {
    Ok(ClientConfig)
}

pub(crate) fn connect_websocket(
    endpoint: RithmicEndpoint,
    limits: RithmicSessionLimits,
    stop: Option<Arc<AtomicBool>>,
    abort: Option<&ConnectionAbort>,
    _tls_config: ClientConfig,
) -> Result<RithmicWebSocket, RithmicSessionError> {
    if abort.is_some_and(|a| a.aborted.load(Ordering::Acquire)) {
        return Err(RithmicSessionError::Cancelled);
    }
    let stop_flag = stop
        .clone()
        .unwrap_or_else(|| Arc::new(AtomicBool::new(false)));
    let (socket, shutdown) =
        MarketSocket::connect(endpoint.url, limits.connect_timeout, &stop_flag)
            .map_err(map_market_socket_error)?;
    if let Some(abort) = abort {
        *abort
            .shutdown
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(shutdown);
    }
    Ok(RithmicWebSocket {
        socket,
        stop,
        deadline: Instant::now() + limits.handshake_timeout,
    })
}

pub(crate) fn set_deadline(socket: &mut RithmicWebSocket, deadline: Instant) {
    socket.deadline = deadline;
}

pub(crate) fn set_stop(socket: &mut RithmicWebSocket, stop: Option<Arc<AtomicBool>>) {
    socket.stop = stop;
}

pub(crate) fn stop_requested(socket: &RithmicWebSocket) -> bool {
    socket
        .stop
        .as_ref()
        .is_some_and(|stop| stop.load(Ordering::Acquire))
}

pub(crate) fn begin_shutdown(socket: &mut RithmicWebSocket, deadline: Instant) {
    socket.deadline = deadline;
    socket.close_now();
}

fn map_market_socket_error(error: MarketSocketError) -> RithmicSessionError {
    match error {
        MarketSocketError::Cancelled => RithmicSessionError::Cancelled,
        MarketSocketError::TimedOut => RithmicSessionError::Deadline,
        MarketSocketError::InvalidUrl => RithmicSessionError::InvalidEndpoint,
        MarketSocketError::Handshake => RithmicSessionError::Handshake,
        MarketSocketError::Tls => RithmicSessionError::Tls,
        _ => RithmicSessionError::Transport,
    }
}
