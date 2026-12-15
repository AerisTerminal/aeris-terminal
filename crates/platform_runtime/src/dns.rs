//! One bounded process-wide resolver. OS DNS may block, but callers never do
//! past their deadline and timed-out calls never create replacement threads.
#[cfg(not(target_family = "wasm"))]
use std::sync::atomic::Ordering;
use std::{io, net::SocketAddr, sync::atomic::AtomicBool};
#[cfg(not(target_family = "wasm"))]
use std::{
    net::ToSocketAddrs,
    sync::{OnceLock, mpsc},
    thread,
    time::Duration,
};
use web_time::Instant;

#[cfg(not(target_family = "wasm"))]
const POLL: Duration = Duration::from_millis(20);
type Resolution = io::Result<Vec<SocketAddr>>;
#[cfg(not(target_family = "wasm"))]
struct Request {
    host: String,
    port: u16,
    deadline: Instant,
    reply: mpsc::SyncSender<Resolution>,
}
#[cfg(not(target_family = "wasm"))]
static RESOLVER: OnceLock<io::Result<mpsc::SyncSender<Request>>> = OnceLock::new();

/// Resolves at most sixteen addresses using a single worker and one queued request.
///
/// # Errors
/// Returns timeout, cancellation, queue-capacity, or OS resolution errors.
#[cfg(target_family = "wasm")]
pub fn resolve_addresses(
    _host: &str,
    _port: u16,
    _deadline: Instant,
    _stop: Option<&AtomicBool>,
) -> Resolution {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "raw DNS resolution is unavailable in browser builds",
    ))
}

/// Resolves at most sixteen addresses using a single worker and one queued request.
///
/// # Errors
/// Returns timeout, cancellation, queue-capacity, or OS resolution errors.
#[cfg(not(target_family = "wasm"))]
pub fn resolve_addresses(
    host: &str,
    port: u16,
    deadline: Instant,
    stop: Option<&AtomicBool>,
) -> Resolution {
    let resolver = RESOLVER
        .get_or_init(|| {
            let (sender, receiver) = mpsc::sync_channel::<Request>(1);
            thread::Builder::new()
                .name("aeris-dns".into())
                .spawn(move || {
                    while let Ok(request) = receiver.recv() {
                        if Instant::now() >= request.deadline {
                            continue;
                        }
                        let result = (request.host.as_str(), request.port)
                            .to_socket_addrs()
                            .map(|addresses| addresses.take(16).collect());
                        let _ = request.reply.try_send(result);
                    }
                })?;
            Ok(sender)
        })
        .as_ref()
        .map_err(|error| io::Error::new(error.kind(), "DNS worker unavailable"))?;
    resolve_with(resolver, host, port, deadline, stop)
}

#[cfg(not(target_family = "wasm"))]
fn resolve_with(
    resolver: &mpsc::SyncSender<Request>,
    host: &str,
    port: u16,
    deadline: Instant,
    stop: Option<&AtomicBool>,
) -> Resolution {
    check_dns_deadline(deadline, stop)?;
    let host = host
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(host);
    if host.is_empty() || host.len() > 253 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid DNS hostname",
        ));
    }
    if let Ok(address) = host.parse::<std::net::IpAddr>() {
        return Ok(vec![SocketAddr::new(address, port)]);
    }
    let (reply, receiver) = mpsc::sync_channel(1);
    let request = Request {
        host: host.into(),
        port,
        deadline,
        reply,
    };
    enqueue_dns_request(resolver, request, deadline, stop)?;
    wait_dns_reply(&receiver, deadline, stop)
}

#[cfg(not(target_family = "wasm"))]
fn check_dns_deadline(deadline: Instant, stop: Option<&AtomicBool>) -> io::Result<()> {
    if stop.is_some_and(|stop| stop.load(Ordering::Acquire)) {
        Err(io::Error::new(io::ErrorKind::Interrupted, "DNS cancelled"))
    } else if Instant::now() >= deadline {
        Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "DNS deadline expired",
        ))
    } else {
        Ok(())
    }
}

#[cfg(not(target_family = "wasm"))]
fn enqueue_dns_request(
    resolver: &mpsc::SyncSender<Request>,
    mut request: Request,
    deadline: Instant,
    stop: Option<&AtomicBool>,
) -> io::Result<()> {
    loop {
        check_dns_deadline(deadline, stop)?;
        match resolver.try_send(request) {
            Ok(()) => return Ok(()),
            Err(mpsc::TrySendError::Full(returned)) => {
                request = returned;
                thread::sleep(
                    Duration::from_millis(1)
                        .min(deadline.saturating_duration_since(Instant::now())),
                );
            }
            Err(mpsc::TrySendError::Disconnected(_)) => {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "DNS worker stopped",
                ));
            }
        }
    }
}

#[cfg(not(target_family = "wasm"))]
fn wait_dns_reply(
    receiver: &mpsc::Receiver<Resolution>,
    deadline: Instant,
    stop: Option<&AtomicBool>,
) -> Resolution {
    loop {
        check_dns_deadline(deadline, stop)?;
        match receiver.recv_timeout(POLL.min(deadline.saturating_duration_since(Instant::now()))) {
            Ok(result) => {
                check_dns_deadline(deadline, stop)?;
                return result;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "DNS worker stopped",
                ));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stalled_resolution_bounds_wait_and_queue_without_spawning_workers() {
        let (sender, _receiver) = mpsc::sync_channel(1);
        let result = resolve_with(
            &sender,
            "example.invalid",
            443,
            Instant::now() + Duration::from_millis(10),
            None,
        );
        assert_eq!(
            result.expect_err("stalled resolution times out").kind(),
            io::ErrorKind::TimedOut
        );
        let result = resolve_with(
            &sender,
            "example.invalid",
            443,
            Instant::now() + Duration::from_millis(10),
            None,
        );
        assert_eq!(
            result
                .expect_err("subsequent stalled resolution times out")
                .kind(),
            io::ErrorKind::TimedOut
        );
        let stop = AtomicBool::new(true);
        let result = resolve_with(
            &sender,
            "example.invalid",
            443,
            Instant::now() + Duration::from_secs(1),
            Some(&stop),
        );
        assert_eq!(
            result
                .expect_err("cancelled resolution is interrupted")
                .kind(),
            io::ErrorKind::Interrupted
        );
    }
}
