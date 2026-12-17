//! Bounded background uploader that automatically ships redacted crash reports
//! and mid-stream feed-recovery incidents to Aeris's S3-backed diagnostics endpoint.
//!
//! Design invariants:
//! - Never blocks market, trading, or UI threads (`report_incident` is lock-free/try_send).
//! - All payloads pass through `aeris_observability::redact_diagnostic_text` before leaving
//!   the machine and never include credentials, broker logins, or account/trading data.
//! - Strictly bounded upload rate (per-provider cooldown + per-session cap) and payload size.
//! - Uses [`CancellableHttpClient`] so process shutdown aborts any in-flight upload promptly.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, RecvTimeoutError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use aeris_observability::{
    DiagnosticIncident, IncidentSinkGuard, diagnostic, flush_diagnostics, install_incident_sink,
    read_redacted_log_tail, redact_diagnostic_text,
};
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::http_client::CancellableHttpClient;

/// Default HTTPS ingestion endpoint backed by API Gateway + Lambda + S3.
pub const DEFAULT_DIAGNOSTICS_ENDPOINT: &str = "https://diagnostics.aeristerminal.com/v1/reports";

const WORKER_NAME: &str = "aeris-diagnostics-uploader";
const STARTUP_SCAN_DELAY: Duration = Duration::from_secs(3);
const INCIDENT_POLL_INTERVAL: Duration = Duration::from_millis(250);
const INCIDENT_COOLDOWN: Duration = Duration::from_secs(60);
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_CRASH_BYTES: usize = 48 * 1024;
const MAX_LOG_TAIL_BYTES: usize = 48 * 1024;
const MAX_CRASHES_PER_LAUNCH: usize = 5;
const MAX_INCIDENTS_PER_SESSION: usize = 20;
const MAX_TRACKED_SHIPPED_CRASHES: usize = 64;
const SHIPPED_STATE_FILE: &str = "diagnostics_shipped.json";

/// Configuration for the automatic background diagnostics uploader.
#[derive(Clone, Debug)]
pub struct DiagnosticsUploaderConfig {
    pub logs_directory: PathBuf,
    pub log_path: PathBuf,
    pub app_version: String,
    pub release_identity: String,
    pub install_generation: u64,
    pub endpoint: String,
    pub enabled: bool,
    startup_delay: Duration,
    incident_cooldown: Duration,
}

impl DiagnosticsUploaderConfig {
    /// Builds production uploader config honoring `AERIS_DIAGNOSTICS_UPLOAD` and
    /// `AERIS_DIAGNOSTICS_ENDPOINT` environment overrides.
    #[must_use]
    pub fn for_desktop(
        logs_directory: PathBuf,
        log_path: PathBuf,
        app_version: impl Into<String>,
        release_identity: impl Into<String>,
        install_generation: u64,
        readiness_mode: bool,
    ) -> Self {
        let env_enabled = std::env::var("AERIS_DIAGNOSTICS_UPLOAD")
            .ok()
            .is_none_or(|v| {
                let trimmed = v.trim();
                !(trimmed == "0"
                    || trimmed.eq_ignore_ascii_case("false")
                    || trimmed.eq_ignore_ascii_case("off")
                    || trimmed.eq_ignore_ascii_case("no"))
            });
        let endpoint = std::env::var("AERIS_DIAGNOSTICS_ENDPOINT")
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| v.starts_with("https://") || v.starts_with("http://127.0.0.1"))
            .unwrap_or_else(|| DEFAULT_DIAGNOSTICS_ENDPOINT.to_string());
        Self {
            logs_directory,
            log_path,
            app_version: app_version.into(),
            release_identity: release_identity.into(),
            install_generation,
            endpoint,
            enabled: !readiness_mode && env_enabled,
            startup_delay: STARTUP_SCAN_DELAY,
            incident_cooldown: INCIDENT_COOLDOWN,
        }
    }
}

/// Owns the background diagnostics uploader thread and aborts/joins it on drop.
pub struct DiagnosticsUploaderGuard {
    stop: Arc<AtomicBool>,
    incident_guard: Option<IncidentSinkGuard>,
    worker: Option<JoinHandle<()>>,
}

impl Drop for DiagnosticsUploaderGuard {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.incident_guard.take();
        if let Some(worker) = self.worker.take()
            && worker.join().is_err()
        {
            diagnostic!("Aeris diagnostics uploader stopped after a worker panic");
        }
    }
}

/// Starts the background crash + incident diagnostics uploader when enabled.
///
/// Always succeeds gracefully: if disabled or the OS cannot spawn the thread,
/// returns a no-op guard so desktop startup is never blocked.
#[must_use]
pub fn start_diagnostics_uploader(config: DiagnosticsUploaderConfig) -> DiagnosticsUploaderGuard {
    let stop = Arc::new(AtomicBool::new(false));
    if !config.enabled {
        return DiagnosticsUploaderGuard {
            stop,
            incident_guard: None,
            worker: None,
        };
    }
    let (incident_guard, incident_rx) = install_incident_sink();
    let worker_stop = Arc::clone(&stop);
    match thread::Builder::new()
        .name(WORKER_NAME.to_string())
        .spawn(move || run_uploader(&config, &incident_rx, &worker_stop))
    {
        Ok(worker) => DiagnosticsUploaderGuard {
            stop,
            incident_guard: Some(incident_guard),
            worker: Some(worker),
        },
        Err(_) => DiagnosticsUploaderGuard {
            stop,
            incident_guard: None,
            worker: None,
        },
    }
}

#[derive(Serialize)]
struct DiagnosticUploadPayload {
    schema_version: u32,
    kind: &'static str,
    report_id: String,
    timestamp_unix_ms: u64,
    app_version: String,
    release_identity: String,
    install_generation: u64,
    os: &'static str,
    arch: &'static str,
    session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    incident_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    duration_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    generation: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    crash_report: Option<String>,
    log_tail: String,
}

fn run_uploader(
    config: &DiagnosticsUploaderConfig,
    incident_rx: &Receiver<DiagnosticIncident>,
    stop: &Arc<AtomicBool>,
) {
    let session_id = build_session_id(&config.release_identity);
    let mut http = CancellableHttpClient::default();
    http.set_cancellation(stop);

    // Wait briefly so app launch / market connects get priority, while staying interruptible.
    if !wait_for_startup_delay(config.startup_delay, stop) {
        return;
    }

    ship_pending_crashes(config, &session_id, &http, stop);

    let mut throttle = IncidentThrottle::default();
    loop {
        if stop.load(Ordering::Acquire) {
            return;
        }
        match incident_rx.recv_timeout(INCIDENT_POLL_INTERVAL) {
            Ok(incident) => {
                throttle.try_ship(config, &session_id, &http, incident);
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

fn wait_for_startup_delay(delay: Duration, stop: &AtomicBool) -> bool {
    let delay_deadline = Instant::now() + delay;
    while Instant::now() < delay_deadline {
        if stop.load(Ordering::Acquire) {
            return false;
        }
        let wait = delay_deadline
            .saturating_duration_since(Instant::now())
            .min(INCIDENT_POLL_INTERVAL);
        thread::sleep(wait);
    }
    true
}

#[derive(Default)]
struct IncidentThrottle {
    last_sent: BTreeMap<(String, &'static str), Instant>,
    incidents_sent: usize,
}

impl IncidentThrottle {
    fn try_ship(
        &mut self,
        config: &DiagnosticsUploaderConfig,
        session_id: &str,
        http: &CancellableHttpClient,
        incident: DiagnosticIncident,
    ) {
        if self.incidents_sent >= MAX_INCIDENTS_PER_SESSION {
            return;
        }
        let key = (incident.provider.clone(), incident.kind.as_str());
        let now = Instant::now();
        if self
            .last_sent
            .get(&key)
            .is_some_and(|at| now.saturating_duration_since(*at) < config.incident_cooldown)
        {
            return;
        }
        let (duration_ms, log_tail) =
            if let aeris_observability::DiagnosticIncidentKind::FeedRecovered { duration_ms } =
                incident.kind
            {
                (Some(duration_ms), String::new())
            } else {
                if !flush_diagnostics() {
                    diagnostic!("Aeris diagnostics log could not flush before incident capture");
                }
                (
                    None,
                    read_redacted_log_tail(&config.log_path, MAX_LOG_TAIL_BYTES),
                )
            };
        let report_id = hash_id(&format!(
            "incident:{session_id}:{}:{}:{}",
            incident.provider,
            incident.kind.as_str(),
            incident.timestamp_unix_ms
        ));
        let payload = DiagnosticUploadPayload {
            schema_version: 1,
            kind: "feed_incident",
            report_id,
            timestamp_unix_ms: incident.timestamp_unix_ms,
            app_version: config.app_version.clone(),
            release_identity: config.release_identity.clone(),
            install_generation: config.install_generation,
            os: std::env::consts::OS,
            arch: std::env::consts::ARCH,
            session_id: session_id.to_string(),
            provider: Some(incident.provider),
            incident_type: Some(incident.kind.as_str().to_string()),
            duration_ms,
            generation: Some(incident.generation),
            detail: Some(incident.detail),
            crash_report: None,
            log_tail,
        };
        if post_report(http, config, &payload) {
            self.last_sent.insert(key, now);
            self.incidents_sent += 1;
        }
    }
}

fn ship_pending_crashes(
    config: &DiagnosticsUploaderConfig,
    session_id: &str,
    http: &CancellableHttpClient,
    stop: &Arc<AtomicBool>,
) {
    let state_path = config.logs_directory.join(SHIPPED_STATE_FILE);
    let mut shipped = load_shipped_crashes(&state_path);
    let mut candidates = list_crash_files(&config.logs_directory);
    candidates.sort();

    let mut uploaded = 0usize;
    let mut dirty = false;
    for filename in candidates {
        if stop.load(Ordering::Acquire) || uploaded >= MAX_CRASHES_PER_LAUNCH {
            break;
        }
        if shipped.contains(&filename) {
            continue;
        }
        let path = config.logs_directory.join(&filename);
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        let bounded = truncate_utf8(&raw, MAX_CRASH_BYTES);
        let crash_report = redact_diagnostic_text(bounded);
        let log_tail = read_redacted_log_tail(&config.log_path, MAX_LOG_TAIL_BYTES);
        let timestamp_unix_ms = parse_crash_timestamp_ms(&filename).unwrap_or_else(now_unix_ms);
        let payload = DiagnosticUploadPayload {
            schema_version: 1,
            kind: "crash",
            report_id: hash_id(&format!("crash:{filename}:{}", config.release_identity)),
            timestamp_unix_ms,
            app_version: config.app_version.clone(),
            release_identity: config.release_identity.clone(),
            install_generation: config.install_generation,
            os: std::env::consts::OS,
            arch: std::env::consts::ARCH,
            session_id: session_id.to_string(),
            provider: None,
            incident_type: None,
            duration_ms: None,
            generation: None,
            detail: None,
            crash_report: Some(crash_report),
            log_tail,
        };
        if post_report(http, config, &payload) {
            shipped.insert(filename);
            uploaded += 1;
            dirty = true;
        } else {
            // Stop retrying remaining crashes this launch when the network is unavailable.
            break;
        }
    }

    if dirty {
        save_shipped_crashes(&state_path, &shipped);
    }
}

fn post_report(
    http: &CancellableHttpClient,
    config: &DiagnosticsUploaderConfig,
    payload: &DiagnosticUploadPayload,
) -> bool {
    let Ok(body) = serde_json::to_vec(payload) else {
        return false;
    };
    let user_agent = format!("aeris-desktop/{}", config.app_version);
    http.agent()
        .post(&config.endpoint)
        .config()
        .timeout_global(Some(UPLOAD_TIMEOUT))
        .build()
        .header("Content-Type", "application/json")
        .header("User-Agent", &user_agent)
        .send(&body)
        .is_ok_and(|response| response.status().is_success())
}

fn list_crash_files(directory: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(directory) else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            (name.starts_with("crash-")
                && Path::new(&name)
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("log")))
            .then_some(name)
        })
        .collect()
}

fn load_shipped_crashes(path: &Path) -> BTreeSet<String> {
    let Ok(bytes) = fs::read(path) else {
        return BTreeSet::new();
    };
    serde_json::from_slice::<Vec<String>>(&bytes)
        .map_or_default(|items| items.into_iter().collect())
}

fn save_shipped_crashes(path: &Path, shipped: &BTreeSet<String>) {
    let mut items: Vec<&str> = shipped.iter().map(String::as_str).collect();
    if items.len() > MAX_TRACKED_SHIPPED_CRASHES {
        let drop_count = items.len() - MAX_TRACKED_SHIPPED_CRASHES;
        items.drain(..drop_count);
    }
    match serde_json::to_vec(&items) {
        Ok(encoded) => {
            if let Err(error) = aeris_platform_sys::fs::write_file_durably(path, &encoded) {
                diagnostic!("Aeris crash upload history could not be saved: {error}");
            }
        }
        Err(error) => diagnostic!("Aeris crash upload history could not be encoded: {error}"),
    }
}

fn parse_crash_timestamp_ms(filename: &str) -> Option<u64> {
    filename
        .strip_prefix("crash-")?
        .strip_suffix(".log")?
        .parse::<u64>()
        .ok()
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn build_session_id(release_identity: &str) -> String {
    let seed = format!(
        "{}:{}:{}",
        now_unix_ms(),
        std::process::id(),
        release_identity
    );
    hash_id(&seed)
}

fn hash_id(seed: &str) -> String {
    let digest = Sha256::digest(seed.as_bytes());
    let mut out = String::with_capacity(24);
    for byte in &digest[..12] {
        use std::fmt::Write as _;
        write!(&mut out, "{byte:02x}").expect("formatting a byte into a String is infallible");
    }
    out
}

fn truncate_utf8(input: &str, max_bytes: usize) -> &str {
    if input.len() <= max_bytes {
        return input;
    }
    let mut end = max_bytes;
    while end > 0 && !input.is_char_boundary(end) {
        end -= 1;
    }
    &input[..end]
}

#[cfg(test)]
mod tests {
    use super::*;
    use aeris_observability::DiagnosticIncidentKind;
    use std::{
        io::{Read, Write},
        net::TcpListener,
        sync::Mutex,
    };

    type MockServer = (String, Arc<Mutex<Vec<String>>>, JoinHandle<()>);

    fn spawn_mock_server(expected_requests: usize) -> MockServer {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock server");
        let addr = listener.local_addr().expect("local addr");
        let received = Arc::new(Mutex::new(Vec::new()));
        let received_clone = Arc::clone(&received);
        let handle = thread::spawn(move || {
            let _ = listener.set_nonblocking(false);
            for _ in 0..expected_requests {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let mut content_length = None;
                let mut header_end = None;
                while let Ok(n) = stream.read(&mut tmp) {
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if header_end.is_none()
                        && let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                    {
                        header_end = Some(pos + 4);
                        let headers = String::from_utf8_lossy(&buf[..pos]);
                        for line in headers.lines() {
                            if let Some((k, v)) = line.split_once(':')
                                && k.trim().eq_ignore_ascii_case("content-length")
                            {
                                content_length = v.trim().parse::<usize>().ok();
                            }
                        }
                    }
                    if let (Some(h_end), Some(len)) = (header_end, content_length)
                        && buf.len() >= h_end + len
                    {
                        let body = String::from_utf8_lossy(&buf[h_end..h_end + len]).into_owned();
                        received_clone
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .push(body);
                        break;
                    }
                }
                let _ = stream.write_all(
                    b"HTTP/1.1 202 Accepted\r\nContent-Type: application/json\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"ok\":true}",
                );
            }
        });
        (format!("http://{addr}/v1/reports"), received, handle)
    }

    fn wait_for_payloads(received: &Mutex<Vec<String>>, min_count: usize) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if received
                .lock()
                .expect("received payloads mutex locks")
                .len()
                >= min_count
            {
                return;
            }
            thread::sleep(Duration::from_millis(20));
        }
    }

    fn setup_uploader_fixture() -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "aeris-diag-upload-{}-{}",
            std::process::id(),
            now_unix_ms()
        ));
        fs::create_dir_all(&dir).expect("temp dir");
        let log_path = dir.join("aeris.log");
        fs::write(
            &log_path,
            "2026-12-06T16:00:00Z [aeris-agg] path C:\\Users\\devraj\\AppData\\aeris.log\n\
             2026-12-06T16:00:01Z [aeris-agg] feed_recovery_succeeded provider=rithmic duration_ms=3820\n",
        )
        .expect("write log");
        fs::write(
            dir.join("crash-1700000000123.log"),
            "timestamp_unix_ms=1700000000123\nmessage=panic at C:\\Users\\devraj\\src\\lib.rs\n",
        )
        .expect("write crash");
        (dir, log_path)
    }

    fn assert_uploaded_reports(payloads: &[String]) {
        assert_eq!(payloads.len(), 3);
        let recovery: serde_json::Value =
            serde_json::from_str(&payloads[2]).expect("recovery json");
        assert_eq!(recovery["incident_type"], "feed_recovered");
        assert_eq!(recovery["duration_ms"], 1420);
        assert_eq!(recovery["log_tail"], "");
        assert_eq!(recovery["provider"], "binance");
        assert_eq!(recovery["generation"], 4);
        let crash_json: serde_json::Value = serde_json::from_str(&payloads[0]).expect("crash json");
        assert_eq!(crash_json["kind"], "crash");
        assert_eq!(crash_json["timestamp_unix_ms"], 1_700_000_000_123_u64);
        assert!(!payloads[0].contains("devraj"));
        assert!(payloads[0].contains("<USER_HOME>"));

        let incident_json: serde_json::Value =
            serde_json::from_str(&payloads[1]).expect("incident json");
        assert_eq!(incident_json["kind"], "feed_incident");
        assert_eq!(incident_json["provider"], "crypto_agg");
        assert_eq!(incident_json["incident_type"], "feed_recovering");
        assert_eq!(incident_json["generation"], 3);
    }

    #[test]
    fn uploader_ships_pending_crashes_once_and_debounces_runtime_incidents() {
        let (dir, log_path) = setup_uploader_fixture();

        let (endpoint, received, server) = spawn_mock_server(3);
        let config = DiagnosticsUploaderConfig {
            logs_directory: dir.clone(),
            log_path,
            app_version: "1.16.0".to_string(),
            release_identity: "rel-test".to_string(),
            install_generation: 1,
            endpoint,
            enabled: true,
            startup_delay: Duration::from_millis(10),
            incident_cooldown: Duration::from_secs(60),
        };
        let guard = start_diagnostics_uploader(config);

        // Wait for crash upload to land, then fire two duplicate feed incidents (only 1 should ship).
        wait_for_payloads(&received, 1);
        assert_eq!(
            received
                .lock()
                .expect("received payloads mutex locks")
                .len(),
            1
        );

        aeris_observability::report_incident(
            DiagnosticIncidentKind::FeedRecovering,
            "crypto_agg",
            3,
            "All venues disconnected for 2s",
        );
        aeris_observability::report_incident(
            DiagnosticIncidentKind::FeedRecovering,
            "crypto_agg",
            3,
            "Duplicate within cooldown must be suppressed",
        );

        aeris_observability::report_incident(
            DiagnosticIncidentKind::FeedRecovered { duration_ms: 1420 },
            "binance",
            4,
            "",
        );
        wait_for_payloads(&received, 3);
        drop(guard);
        let _ = server.join();

        let payloads = received.lock().expect("received payloads mutex locks");
        assert_uploaded_reports(&payloads);
        for payload in payloads.iter() {
            assert!(!payload.contains("feed_recovery_succeeded"));
            assert!(!payload.contains("3820"));
        }

        // Verify crash filename was recorded as shipped so a restart won't re-upload it.
        let shipped = load_shipped_crashes(&dir.join(SHIPPED_STATE_FILE));
        assert!(shipped.contains("crash-1700000000123.log"));
        let _ = fs::remove_dir_all(&dir);
    }
}
