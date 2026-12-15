//! Cancellable HTTPS client shared by provider adapters.
//!
//! Cancellation reaches DNS, TCP, TLS and response reads. One exclusive client
//! owns the request token and its keep-alive pool; transports never outlive it.
use std::{
    io::{self, Read, Write},
    net::TcpStream,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use ureq::unversioned::{
    resolver::{ResolvedSocketAddrs, Resolver},
    transport::{
        Buffers, ConnectProxyConnector, ConnectionDetails, Connector, Either, LazyBuffers,
        NextTimeout, RustlsConnector, Transport,
    },
};
use web_time::Instant;

const POLL: Duration = Duration::from_millis(50);
#[derive(Clone, Debug)]
struct Cancellation(Arc<Mutex<Arc<AtomicBool>>>);
impl Cancellation {
    fn token(&self) -> Arc<AtomicBool> {
        Arc::clone(
            &self
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }
    fn check(&self) -> Result<(), ureq::Error> {
        if self.token().load(Ordering::Acquire) {
            Err(io::Error::new(io::ErrorKind::ConnectionAborted, "HTTP request cancelled").into())
        } else {
            Ok(())
        }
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
    Io(io::ErrorKind),
    ResponseTooLarge,
    Unreadable,
    Transport,
}

/// Reusable, target-neutral HTTP client handle backed by `ureq` on native.
pub struct HttpAgent(ureq::Agent);

impl HttpAgent {
    /// Issues a bounded HTTP `GET` request and returns the raw response bytes.
    ///
    /// # Errors
    /// Returns [`HttpClientError`] on status error, timeout, read error, or byte-limit overflow.
    pub fn get_bytes(
        &self,
        url: &str,
        timeout: Duration,
        maximum_bytes: usize,
    ) -> Result<Vec<u8>, HttpClientError> {
        let mut response = self
            .0
            .get(url)
            .config()
            .timeout_global(Some(timeout))
            .build()
            .call()
            .map_err(map_ureq_error)?;
        read_bounded_ureq_body(&mut response, maximum_bytes)
    }

    /// Issues a bounded HTTP `POST` request with a JSON body and returns the raw response bytes.
    ///
    /// # Errors
    /// Returns [`HttpClientError`] on status error, timeout, read error, or byte-limit overflow.
    pub fn post_json_bytes(
        &self,
        url: &str,
        body: &str,
        timeout: Duration,
        maximum_bytes: usize,
    ) -> Result<Vec<u8>, HttpClientError> {
        let mut response = self
            .0
            .post(url)
            .config()
            .timeout_global(Some(timeout))
            .build()
            .header("Content-Type", "application/json")
            .send(body)
            .map_err(map_ureq_error)?;
        read_bounded_ureq_body(&mut response, maximum_bytes)
    }
}

fn map_ureq_error(error: ureq::Error) -> HttpClientError {
    match error {
        ureq::Error::StatusCode(code) => HttpClientError::StatusCode(code),
        ureq::Error::Timeout(_) => HttpClientError::Timeout,
        ureq::Error::HostNotFound => HttpClientError::HostNotFound,
        ureq::Error::ConnectionFailed => HttpClientError::ConnectionFailed,
        ureq::Error::Tls(_) | ureq::Error::Rustls(_) => HttpClientError::Tls,
        ureq::Error::Io(io_err) => HttpClientError::Io(io_err.kind()),
        _ => HttpClientError::Transport,
    }
}

fn read_bounded_ureq_body(
    response: &mut ureq::http::Response<ureq::Body>,
    maximum_bytes: usize,
) -> Result<Vec<u8>, HttpClientError> {
    let mut bytes = Vec::new();
    response
        .body_mut()
        .as_reader()
        .take(maximum_bytes as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| HttpClientError::Unreadable)?;
    if bytes.len() > maximum_bytes {
        return Err(HttpClientError::ResponseTooLarge);
    }
    Ok(bytes)
}

/// Exclusive reusable HTTP client for one provider-owned worker.
pub struct CancellableHttpClient {
    agent: HttpAgent,
    cancellation: Cancellation,
}
impl Default for CancellableHttpClient {
    fn default() -> Self {
        let cancellation = Cancellation(Arc::new(Mutex::new(Arc::new(AtomicBool::new(false)))));
        let connector =
            ().chain(ConnectProxyConnector::default())
                .chain(CancellableConnector(cancellation.clone()))
                .chain(RustlsConnector::default());
        let config = ureq::Agent::config_builder()
            .max_idle_connections(1)
            .max_idle_connections_per_host(1)
            .build();
        Self {
            agent: HttpAgent(ureq::Agent::with_parts(
                config,
                connector,
                CancellableResolver(cancellation.clone()),
            )),
            cancellation,
        }
    }
}
impl CancellableHttpClient {
    /// Binds every subsequent request to `stop`; setting it aborts DNS, TCP,
    /// TLS, and response reads of an in-flight request.
    pub fn set_cancellation(&mut self, stop: &Arc<AtomicBool>) {
        *self
            .cancellation
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Arc::clone(stop);
    }

    /// The target-neutral cancellable agent that issues requests for this client.
    #[must_use]
    pub const fn http_agent(&self) -> &HttpAgent {
        &self.agent
    }

    /// Releases the target-neutral agent for a process-wide client that is never cancelled.
    #[must_use]
    pub fn into_http_agent(self) -> HttpAgent {
        self.agent
    }

    /// The raw native `ureq::Agent` for crate-internal diagnostics upload.
    #[must_use]
    pub(crate) const fn agent(&self) -> &ureq::Agent {
        &self.agent.0
    }
}

fn deadline(timeout: NextTimeout) -> Instant {
    Instant::now()
        + timeout
            .not_zero()
            .map_or(Duration::from_secs(15), |value| *value)
}
fn remaining(end: Instant, timeout: NextTimeout) -> Result<Duration, ureq::Error> {
    let left = end.saturating_duration_since(Instant::now());
    if left.is_zero() {
        Err(ureq::Error::Timeout(timeout.reason))
    } else {
        Ok(left)
    }
}
fn would_wait(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
    )
}

#[derive(Debug)]
struct CancellableResolver(Cancellation);
impl Resolver for CancellableResolver {
    fn resolve(
        &self,
        uri: &ureq::http::Uri,
        _: &ureq::config::Config,
        timeout: NextTimeout,
    ) -> Result<ResolvedSocketAddrs, ureq::Error> {
        self.0.check()?;
        let host = uri.host().ok_or(ureq::Error::HostNotFound)?;
        let port = uri
            .port_u16()
            .unwrap_or(if uri.scheme_str() == Some("http") {
                80
            } else {
                443
            });
        let addresses =
            crate::resolve_addresses(host, port, deadline(timeout), Some(&self.0.token()))?;
        if addresses.is_empty() {
            return Err(ureq::Error::HostNotFound);
        }
        let mut result = self.empty();
        for address in addresses {
            result.push(address);
        }
        Ok(result)
    }
}

#[derive(Debug)]
struct CancellableConnector(Cancellation);
impl<In: Transport> Connector<In> for CancellableConnector {
    type Out = Either<In, CancellableTransport>;
    fn connect(
        &self,
        details: &ConnectionDetails<'_>,
        chained: Option<In>,
    ) -> Result<Option<Self::Out>, ureq::Error> {
        if let Some(transport) = chained {
            return Ok(Some(Either::A(transport)));
        }
        let end = deadline(details.timeout);
        for address in &details.addrs {
            let mut slice = Duration::from_millis(500);
            loop {
                self.0.check()?;
                let left = remaining(end, details.timeout)?;
                match TcpStream::connect_timeout(address, left.min(slice)) {
                    Ok(stream) => {
                        stream.set_nodelay(true)?;
                        return Ok(Some(Either::B(CancellableTransport {
                            stream,
                            cancellation: self.0.clone(),
                            buffers: LazyBuffers::new(
                                details.config.input_buffer_size(),
                                details.config.output_buffer_size(),
                            ),
                        })));
                    }
                    Err(error) if would_wait(&error) && left > slice => {
                        slice = slice.saturating_mul(2).min(Duration::from_secs(5));
                    }
                    Err(_) => break,
                }
            }
        }
        self.0.check()?;
        Err(ureq::Error::ConnectionFailed)
    }
}

#[derive(Debug)]
struct CancellableTransport {
    stream: TcpStream,
    cancellation: Cancellation,
    buffers: LazyBuffers,
}
impl Transport for CancellableTransport {
    fn buffers(&mut self) -> &mut dyn Buffers {
        &mut self.buffers
    }
    fn transmit_output(&mut self, amount: usize, timeout: NextTimeout) -> Result<(), ureq::Error> {
        let end = deadline(timeout);
        let mut sent = 0;
        while sent < amount {
            self.cancellation.check()?;
            self.stream
                .set_write_timeout(Some(POLL.min(remaining(end, timeout)?)))?;
            match self.stream.write(&self.buffers.output()[sent..amount]) {
                Ok(0) => {
                    return Err(
                        io::Error::new(io::ErrorKind::WriteZero, "HTTP write stopped").into(),
                    );
                }
                Ok(count) => sent += count,
                Err(error) if would_wait(&error) => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }
    fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, ureq::Error> {
        let end = deadline(timeout);
        loop {
            self.cancellation.check()?;
            self.stream
                .set_read_timeout(Some(POLL.min(remaining(end, timeout)?)))?;
            match self.stream.read(self.buffers.input_append_buf()) {
                Ok(count) => {
                    self.buffers.input_appended(count);
                    return Ok(count > 0);
                }
                Err(error) if would_wait(&error) => {}
                Err(error) => return Err(error.into()),
            }
        }
    }
    fn is_open(&mut self) -> bool {
        if self.stream.set_nonblocking(true).is_err() {
            return false;
        }
        let open = self
            .stream
            .peek(&mut [0])
            .is_err_and(|error| error.kind() == io::ErrorKind::WouldBlock);
        self.stream.set_nonblocking(false).is_ok() && open
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{net::TcpListener, sync::mpsc, thread};

    fn cancellation_interrupts_stalled_http(body: bool) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind test listener");
        let address = listener.local_addr().expect("listener local addr");
        let (accepted, ready) = mpsc::sync_channel(1);
        let (release, wait) = mpsc::sync_channel(1);
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept test stream");
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .expect("set server read timeout");
            let mut request = [0; 4096];
            assert!(
                stream.read(&mut request).expect("read http request") > 0,
                "request bytes received"
            );
            if body {
                stream
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\nx")
                    .expect("write partial http body");
            }
            accepted.send(()).expect("signal accepted request");
            let _ = wait.recv_timeout(Duration::from_secs(3));
        });
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = Arc::clone(&stop);
        let (result, received) = mpsc::sync_channel(1);
        let worker = thread::spawn(move || {
            let mut client = CancellableHttpClient::default();
            client.set_cancellation(&worker_stop);
            let response = client
                .agent()
                .post(format!("http://{address}"))
                .config()
                .timeout_global(Some(Duration::from_secs(15)))
                .build()
                .send("test");
            let outcome = response.map_err(|_| ()).and_then(|mut response| {
                response
                    .body_mut()
                    .as_reader()
                    .read_to_end(&mut Vec::new())
                    .map(|_| ())
                    .map_err(|_| ())
            });
            result.send(outcome).expect("send worker outcome");
        });
        ready
            .recv_timeout(Duration::from_secs(2))
            .expect("server accepts request");
        stop.store(true, Ordering::Release);
        assert!(
            received
                .recv_timeout(Duration::from_secs(2))
                .expect("worker returns cancelled outcome")
                .is_err()
        );
        release.send(()).expect("release server thread");
        worker.join().expect("join http worker");
        server.join().expect("join test server");
    }

    #[test]
    fn cancellation_interrupts_response_headers() {
        cancellation_interrupts_stalled_http(false);
    }
    #[test]
    fn cancellation_interrupts_response_body() {
        cancellation_interrupts_stalled_http(true);
    }
}
