//! Non-blocking runtime incident channel, log-tail reader, and deterministic
//! redaction helpers for automatic crash and feed-health reporting.

use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::Path,
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
        mpsc::{self, Receiver, SyncSender},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// Maximum queued runtime incidents waiting for the background uploader.
pub const INCIDENT_CHANNEL_CAPACITY: usize = 32;
const MAXIMUM_PROVIDER_BYTES: usize = 64;
const MAXIMUM_DETAIL_BYTES: usize = 256;
const LOCAL_RECOVERY_MARKER: &str = "feed_recovery_succeeded";

/// Coarse category of an automatically reported runtime incident.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DiagnosticIncidentKind {
    FeedRecovering,
    FeedRecovered { duration_ms: u64 },
    FeedDisconnected,
    QueueOverflow,
    ProviderRetryExhausted,
}

impl DiagnosticIncidentKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::FeedRecovering => "feed_recovering",
            Self::FeedRecovered { .. } => "feed_recovered",
            Self::FeedDisconnected => "feed_disconnected",
            Self::QueueOverflow => "queue_overflow",
            Self::ProviderRetryExhausted => "provider_retry_exhausted",
        }
    }
}

/// One redacted runtime incident captured off the hot path.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DiagnosticIncident {
    pub kind: DiagnosticIncidentKind,
    pub provider: String,
    pub generation: u64,
    pub detail: String,
    pub timestamp_unix_ms: u64,
}

struct ActiveIncidentSink {
    id: u64,
    sender: SyncSender<DiagnosticIncident>,
}

static ACTIVE_INCIDENT_SINK: OnceLock<Mutex<Option<ActiveIncidentSink>>> = OnceLock::new();
static NEXT_INCIDENT_SINK_ID: AtomicU64 = AtomicU64::new(1);

fn active_incident_sink() -> &'static Mutex<Option<ActiveIncidentSink>> {
    ACTIVE_INCIDENT_SINK.get_or_init(|| Mutex::new(None))
}

/// Keeps the process-wide incident receiver registered until dropped.
pub struct IncidentSinkGuard {
    id: u64,
}

impl Drop for IncidentSinkGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = active_incident_sink().lock()
            && guard.as_ref().is_some_and(|sink| sink.id == self.id)
        {
            guard.take();
        }
    }
}

/// Installs the single process-wide non-blocking incident sink.
///
/// Any previous sink is replaced cleanly.
#[must_use]
pub fn install_incident_sink() -> (IncidentSinkGuard, Receiver<DiagnosticIncident>) {
    let (sender, receiver) = mpsc::sync_channel(INCIDENT_CHANNEL_CAPACITY);
    let id = NEXT_INCIDENT_SINK_ID.fetch_add(1, Ordering::Relaxed);
    if let Ok(mut guard) = active_incident_sink().lock() {
        *guard = Some(ActiveIncidentSink { id, sender });
    }
    (IncidentSinkGuard { id }, receiver)
}

/// Offers one redacted incident to the background diagnostics uploader without
/// ever blocking the calling thread.
pub fn report_incident(
    kind: DiagnosticIncidentKind,
    provider: &str,
    generation: u64,
    detail: &str,
) {
    let sender = {
        let Ok(guard) = active_incident_sink().lock() else {
            return;
        };
        let Some(sink) = guard.as_ref() else {
            return;
        };
        sink.sender.clone()
    };
    let timestamp_unix_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
    let incident = DiagnosticIncident {
        kind,
        provider: truncate_utf8(provider.trim(), MAXIMUM_PROVIDER_BYTES).to_string(),
        generation,
        detail: redact_diagnostic_text(truncate_utf8(detail.trim(), MAXIMUM_DETAIL_BYTES)),
        timestamp_unix_ms,
    };
    let _ = sender.try_send(incident);
}

/// Limit timing to feeds with a verified completion signal.
#[must_use]
pub fn measures_feed_recovery(provider: &str, has_trade_history: bool) -> bool {
    provider == "binance" || (provider == "rithmic" && has_trade_history)
}

pub fn report_feed_recovery(provider: &str, generation: u64, elapsed: Duration) {
    if provider == "rithmic" {
        crate::diagnostic!(
            "{LOCAL_RECOVERY_MARKER} provider=rithmic duration_ms={}",
            elapsed.as_millis()
        );
    }
    report_incident(
        DiagnosticIncidentKind::FeedRecovered {
            duration_ms: u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX),
        },
        provider,
        generation,
        "",
    );
}

/// Reads at most `max_bytes` from the tail of `path`, aligns to a full line
/// boundary, strips local recovery measurements, and applies [`redact_diagnostic_text`].
#[must_use]
pub fn read_redacted_log_tail(path: &Path, max_bytes: usize) -> String {
    if max_bytes == 0 {
        return String::new();
    }
    let Ok(mut file) = File::open(path) else {
        return String::new();
    };
    let Ok(metadata) = file.metadata() else {
        return String::new();
    };
    let file_len = metadata.len();
    let max_u64 = u64::try_from(max_bytes).unwrap_or(u64::MAX);
    let truncated_head = file_len > max_u64;
    if truncated_head
        && file
            .seek(SeekFrom::End(-i64::try_from(max_u64).unwrap_or(i64::MAX)))
            .is_err()
    {
        return String::new();
    }
    let mut bytes = Vec::with_capacity(usize::try_from(file_len.min(max_u64)).unwrap_or(max_bytes));
    if file.take(max_u64).read_to_end(&mut bytes).is_err() {
        return String::new();
    }
    let lossy = String::from_utf8_lossy(&bytes);
    let aligned = if truncated_head {
        lossy.split_once('\n').map_or("", |(_, rest)| rest)
    } else {
        lossy.as_ref()
    };
    if !aligned.contains(LOCAL_RECOVERY_MARKER) {
        return redact_diagnostic_text(aligned);
    }
    let uploadable: String = aligned
        .split_inclusive('\n')
        .filter(|line| !line.contains(LOCAL_RECOVERY_MARKER))
        .collect();
    redact_diagnostic_text(&uploadable)
}

/// Deterministically redacts user home directories, bearer tokens, sensitive
/// query parameters, and email addresses from diagnostic text before upload.
#[must_use]
pub fn redact_diagnostic_text(raw: &str) -> String {
    let step1 = redact_home_paths(raw);
    let step2 = redact_bearer_tokens(&step1);
    let step3 = redact_sensitive_query_params(&step2);
    redact_emails(&step3)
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

fn redact_home_paths(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut idx = 0;
    while idx < bytes.len() {
        // Match Windows `<drive>:\Users\<name>` or `<drive>:/Users/<name>`
        if idx + 9 <= bytes.len()
            && bytes[idx].is_ascii_alphabetic()
            && bytes[idx + 1] == b':'
            && matches!(bytes[idx + 2], b'\\' | b'/')
            && bytes[idx + 3..idx + 8].eq_ignore_ascii_case(b"users")
            && matches!(bytes[idx + 8], b'\\' | b'/')
        {
            out.push_str("<USER_HOME>");
            idx += 9;
            while idx < bytes.len() && !is_path_delimiter(bytes[idx]) {
                idx += 1;
            }
            continue;
        }
        // Match macOS `/Users/<name>` or Linux `/home/<name>`
        if idx + 7 <= bytes.len()
            && bytes[idx] == b'/'
            && (bytes[idx + 1..idx + 6].eq_ignore_ascii_case(b"users") && bytes[idx + 6] == b'/')
        {
            out.push_str("<USER_HOME>");
            idx += 7;
            while idx < bytes.len() && !is_path_delimiter(bytes[idx]) {
                idx += 1;
            }
            continue;
        }
        if idx + 6 <= bytes.len()
            && bytes[idx] == b'/'
            && bytes[idx + 1..idx + 5].eq_ignore_ascii_case(b"home")
            && bytes[idx + 5] == b'/'
        {
            out.push_str("<USER_HOME>");
            idx += 6;
            while idx < bytes.len() && !is_path_delimiter(bytes[idx]) {
                idx += 1;
            }
            continue;
        }
        let ch = input[idx..].chars().next().unwrap_or('\0');
        out.push(ch);
        idx += ch.len_utf8();
    }
    out
}

const fn is_path_delimiter(byte: u8) -> bool {
    matches!(
        byte,
        b'\\' | b'/' | b' ' | b'\t' | b'\r' | b'\n' | b'"' | b'\'' | b',' | b')' | b']' | b'>'
    )
}

fn redact_bearer_tokens(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut idx = 0;
    while idx < bytes.len() {
        if idx + 7 <= bytes.len() && bytes[idx..idx + 7].eq_ignore_ascii_case(b"bearer ") {
            out.push_str("Bearer <REDACTED>");
            idx += 7;
            while idx < bytes.len()
                && !matches!(
                    bytes[idx],
                    b' ' | b'\t' | b'\r' | b'\n' | b'"' | b'\'' | b',' | b';' | b')' | b']'
                )
            {
                idx += 1;
            }
            continue;
        }
        let ch = input[idx..].chars().next().unwrap_or('\0');
        out.push(ch);
        idx += ch.len_utf8();
    }
    out
}

fn redact_sensitive_query_params(input: &str) -> String {
    const KEYS: [&[u8]; 7] = [
        b"token=",
        b"access_token=",
        b"refresh_token=",
        b"api_key=",
        b"apikey=",
        b"secret=",
        b"signature=",
    ];
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut idx = 0;
    while idx < bytes.len() {
        let mut matched_len = None;
        for key in KEYS {
            if idx + key.len() <= bytes.len()
                && bytes[idx..idx + key.len()].eq_ignore_ascii_case(key)
            {
                let boundary_ok =
                    idx == 0 || matches!(bytes[idx - 1], b'?' | b'&' | b' ' | b'\t' | b';' | b',');
                if boundary_ok {
                    matched_len = Some(key.len());
                    break;
                }
            }
        }
        if let Some(key_len) = matched_len {
            out.push_str(&input[idx..idx + key_len]);
            out.push_str("<REDACTED>");
            idx += key_len;
            while idx < bytes.len()
                && !matches!(
                    bytes[idx],
                    b'&' | b' ' | b'\t' | b'\r' | b'\n' | b'"' | b'\'' | b')' | b']'
                )
            {
                idx += 1;
            }
            continue;
        }
        let ch = input[idx..].chars().next().unwrap_or('\0');
        out.push(ch);
        idx += ch.len_utf8();
    }
    out
}

fn redact_emails(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for (line_idx, line) in input.split('\n').enumerate() {
        if line_idx > 0 {
            out.push('\n');
        }
        for (word_idx, token) in line.split(' ').enumerate() {
            if word_idx > 0 {
                out.push(' ');
            }
            if looks_like_email(token) {
                out.push_str("<EMAIL>");
            } else {
                out.push_str(token);
            }
        }
    }
    out
}

fn looks_like_email(token: &str) -> bool {
    let trimmed = token
        .trim_matches(|c: char| matches!(c, '<' | '>' | '"' | '\'' | '(' | ')' | ',' | ';' | '.'));
    let Some((local, domain)) = trimmed.split_once('@') else {
        return false;
    };
    !local.is_empty()
        && !domain.is_empty()
        && !domain.contains('@')
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
        && local
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'%' | b'+' | b'-'))
        && domain
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_user_homes_tokens_query_secrets_and_emails_while_keeping_diagnostics() {
        let raw = "2026-12-06T16:00:00Z [aeris-agg] error reading C:\\Users\\devraj\\AppData\\aeris.log \
                   and /Users/alice/Library/aeris.log and /home/bob/.local/aeris.log \
                   Authorization: Bearer eyJhbGciOi.secret.sig \
                   url=https://example.test/ws?token=abc123&pair=BTCUSDT&api_key=xyz999 \
                   user trader@example.com disconnected (peer reset)";
        let clean = redact_diagnostic_text(raw);
        assert!(!clean.contains("devraj"));
        assert!(!clean.contains("alice"));
        assert!(!clean.contains("bob"));
        assert!(!clean.contains("eyJhbGciOi"));
        assert!(!clean.contains("abc123"));
        assert!(!clean.contains("xyz999"));
        assert!(!clean.contains("trader@example.com"));
        assert!(clean.contains("<USER_HOME>\\AppData\\aeris.log"));
        assert!(clean.contains("<USER_HOME>/Library/aeris.log"));
        assert!(clean.contains("<USER_HOME>/.local/aeris.log"));
        assert!(clean.contains("Bearer <REDACTED>"));
        assert!(clean.contains("token=<REDACTED>&pair=BTCUSDT&api_key=<REDACTED>"));
        assert!(clean.contains("<EMAIL>"));
        assert!(clean.contains("disconnected (peer reset)"));
    }

    #[test]
    fn read_redacted_log_tail_returns_clean_line_aligned_tail() {
        let dir = std::env::temp_dir().join(format!(
            "aeris-obs-tail-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("aeris.log");
        let content = "line-1-old-xxxxxxxxxxxxxxxxxxxxxxxx\n\
                       line-2-path C:\\Users\\secretuser\\aeris.log\n\
                       line-3-final-diagnostic\n";
        std::fs::write(&path, content).expect("write log");
        let tail = read_redacted_log_tail(&path, 68);
        assert!(!tail.contains("line-1-old"));
        assert!(!tail.contains("secretuser"));
        assert!(tail.contains("line-3-final-diagnostic"));
        let local_recovery = "feed_recovery_succeeded provider=rithmic duration_ms=3820";
        let mixed = format!("{content}{local_recovery}\n");
        std::fs::write(&path, &mixed).expect("mixed local log");
        let upload_tail = read_redacted_log_tail(&path, mixed.len());
        assert!(upload_tail.contains("line-3-final-diagnostic"));
        assert!(
            !upload_tail.contains("3820"),
            "local timing must not be uploaded"
        );
        std::fs::write(&path, local_recovery).expect("in-progress local log line");
        assert!(
            read_redacted_log_tail(&path, 16).is_empty(),
            "the clipped marker must not leak its suffix"
        );
        std::fs::remove_dir_all(dir).expect("cleanup");
    }

    #[test]
    fn incident_sink_receives_redacted_incidents_and_clears_on_drop() {
        let (guard, rx) = install_incident_sink();
        report_incident(
            DiagnosticIncidentKind::FeedRecovering,
            "crypto_agg",
            4,
            "failed at C:\\Users\\devraj\\file with Bearer secret123",
        );
        let received = rx.try_recv().expect("incident");
        assert_eq!(received.kind, DiagnosticIncidentKind::FeedRecovering);
        assert_eq!(received.provider, "crypto_agg");
        assert_eq!(received.generation, 4);
        assert!(!received.detail.contains("devraj"));
        assert!(!received.detail.contains("secret123"));
        drop(guard);
        // After dropping the guard, reporting is a safe no-op.
        report_incident(
            DiagnosticIncidentKind::QueueOverflow,
            "binance",
            5,
            "overflow",
        );
        assert!(rx.try_recv().is_err());
    }
}
