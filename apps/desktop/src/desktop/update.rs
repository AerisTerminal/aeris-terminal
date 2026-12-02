//! Desktop presentation bridge for launcher-owned update discovery and restart.
//!
//! The stable launcher remains the only release-trust/network owner. This
//! module runs launcher process work on one bounded background worker and
//! exposes only sanitized presentation state to GPUI.

use std::{
    fs::File,
    io::{BufRead as _, Read as _, Write as _},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender},
    },
    thread,
    time::{Duration, Instant},
};

use aeris_localization::{panels, shell, tr};
use serde::Deserialize;

/// How often a window with an update client polls it for check, preparation and restart
/// progress; the client itself paces its periodic checks.
pub(super) const MAINTENANCE_INTERVAL: Duration = Duration::from_millis(500);
const CHECK_TIMEOUT: Duration = Duration::from_secs(20);
const PREPARE_TIMEOUT: Duration = Duration::from_mins(30);
const PERIODIC_CHECK_INTERVAL: Duration = Duration::from_mins(30);
const CHECK_RETRY_INITIAL: Duration = Duration::from_mins(1);
const CHECK_RETRY_MAXIMUM: Duration = Duration::from_mins(30);
const MAXIMUM_CHECK_OUTPUT_BYTES: usize = 16 * 1024;
const RESTART_CHILD_STABILITY_WINDOW: Duration = Duration::from_millis(150);
const MAXIMUM_RESTART_ACK_BYTES: usize = 128;
const MAXIMUM_LAUNCHER_BYTES: u64 = 64 * 1024 * 1024;
/// After an update the launcher promotes the new release's launcher to the stable path only
/// once this desktop records its startup marker (it waits up to 60 seconds for the marker and
/// 10 seconds for the previous launcher to exit), so the first check of a freshly updated
/// desktop can still find the previous launcher. The check waits this long for the promotion.
const LAUNCHER_PROMOTION_WAIT: Duration = Duration::from_mins(2);
const LAUNCHER_PROMOTION_POLL: Duration = Duration::from_secs(1);
use aeris_release_lifecycle::{
    UPDATE_RESTART_COMMIT, UPDATE_RESTART_READY, UPDATE_RESTART_VERIFICATION_TIMEOUT,
};

static UPDATE_RESTART_IN_FLIGHT: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum UpdateState {
    Idle,
    Checking,
    Current,
    Downloading { latest_version: String },
    ReadyToRestart { latest_version: String },
    Error(String),
    PreparingRestart,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UpdatePresentation {
    pub system_version: String,
    pub state: UpdateState,
}

#[derive(Clone, Copy, Debug)]
enum UpdateRequest {
    Check,
    Restart,
}

#[derive(Debug)]
enum UpdateResult {
    Checked {
        system_version: String,
        result: Result<LauncherUpdateCheck, String>,
    },
    Prepared(Result<LauncherUpdateCheck, String>),
    RestartPrepared(Result<PreparedRestart, String>),
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
struct LauncherUpdateCheck {
    schema_version: u32,
    current_generation: u64,
    latest_generation: u64,
    current_version: String,
    latest_version: String,
    update_available: bool,
}

#[cfg(target_os = "windows")]
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
struct LauncherIdentityReport {
    schema_version: u32,
    release_identity: String,
    install_generation: u64,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct UpdatePoll {
    pub changed: bool,
    pub restart_prepared: bool,
    /// The update just became ready to restart, for a version not announced before.
    pub announce_ready: bool,
}

pub struct DesktopUpdater {
    requests: SyncSender<UpdateRequest>,
    results: Receiver<UpdateResult>,
    presentation: UpdatePresentation,
    request_pending: bool,
    prepared_restart: Option<PreparedRestart>,
    next_check_at: Instant,
    check_retry_delay: Duration,
    announced_version: Option<String>,
}

impl DesktopUpdater {
    pub fn new() -> Result<Self, String> {
        if aeris_release_lifecycle::release_config().is_none() {
            return Err(tr!(panels::UPDATE_NEEDS_RELEASE_BUILD).to_string());
        }
        let (request_tx, request_rx) = mpsc::sync_channel(1);
        let (result_tx, result_rx) = mpsc::sync_channel(1);
        thread::Builder::new()
            .name("aeris-update-client".to_string())
            .spawn(move || run_update_worker(&request_rx, &result_tx))
            .map_err(|_| tr!(panels::UPDATE_CLIENT_START_FAILED).to_string())?;
        let mut updater = Self {
            requests: request_tx,
            results: result_rx,
            presentation: UpdatePresentation {
                system_version: tr!(panels::UPDATE_DETECTING_SYSTEM).to_string(),
                state: UpdateState::Idle,
            },
            request_pending: false,
            prepared_restart: None,
            next_check_at: Instant::now() + PERIODIC_CHECK_INTERVAL,
            check_retry_delay: CHECK_RETRY_INITIAL,
            announced_version: None,
        };
        updater.request_check()?;
        Ok(updater)
    }

    #[must_use]
    pub fn presentation(&self) -> &UpdatePresentation {
        &self.presentation
    }

    pub fn request_check(&mut self) -> Result<(), String> {
        if self.request_pending {
            return Ok(());
        }
        self.requests
            .try_send(UpdateRequest::Check)
            .map_err(|error| match error {
                mpsc::TrySendError::Full(_) => tr!(panels::UPDATE_CHECK_PENDING).to_string(),
                mpsc::TrySendError::Disconnected(_) => {
                    tr!(shell::UPDATE_CLIENT_UNAVAILABLE).to_string()
                }
            })?;
        self.request_pending = true;
        self.presentation.state = UpdateState::Checking;
        self.next_check_at = Instant::now() + PERIODIC_CHECK_INTERVAL;
        Ok(())
    }

    pub fn request_restart(&mut self) -> Result<(), String> {
        if self.request_pending {
            return Err(tr!(panels::UPDATE_REQUEST_PENDING).to_string());
        }
        if !matches!(self.presentation.state, UpdateState::ReadyToRestart { .. }) {
            return Err(tr!(panels::UPDATE_NONE_PREPARED).to_string());
        }
        self.requests
            .try_send(UpdateRequest::Restart)
            .map_err(|error| match error {
                mpsc::TrySendError::Full(_) => tr!(panels::UPDATE_RESTART_PENDING).to_string(),
                mpsc::TrySendError::Disconnected(_) => {
                    tr!(shell::UPDATE_CLIENT_UNAVAILABLE).to_string()
                }
            })?;
        self.request_pending = true;
        self.presentation.state = UpdateState::PreparingRestart;
        Ok(())
    }

    pub fn poll(&mut self) -> UpdatePoll {
        let now = Instant::now();
        let scheduled = self.request_periodic_check_if_due(now);
        let changed = UpdatePoll {
            changed: true,
            ..UpdatePoll::default()
        };
        let result = match self.results.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => {
                return UpdatePoll {
                    changed: scheduled,
                    ..UpdatePoll::default()
                };
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                if self.request_pending {
                    self.request_pending = false;
                    self.presentation.state =
                        UpdateState::Error(tr!(panels::UPDATE_CLIENT_STOPPED).to_string());
                    return changed;
                }
                return UpdatePoll::default();
            }
        };
        match result {
            UpdateResult::Checked {
                system_version,
                result,
            } => {
                self.presentation.system_version = system_version;
                self.presentation.state = match result {
                    Ok(report) if report.update_available => {
                        self.request_pending = true;
                        UpdateState::Downloading {
                            latest_version: report.latest_version,
                        }
                    }
                    Ok(_) => {
                        self.request_pending = false;
                        self.record_check_success(now);
                        UpdateState::Current
                    }
                    Err(error) => {
                        self.request_pending = false;
                        self.record_check_failure(now);
                        UpdateState::Error(error)
                    }
                };
                changed
            }
            UpdateResult::Prepared(result) => {
                self.request_pending = false;
                let mut announce_ready = false;
                self.presentation.state = match result {
                    Ok(report) if report.update_available => {
                        announce_ready =
                            self.announced_version.as_ref() != Some(&report.latest_version);
                        self.announced_version = Some(report.latest_version.clone());
                        UpdateState::ReadyToRestart {
                            latest_version: report.latest_version,
                        }
                    }
                    Ok(_) => {
                        self.record_check_success(now);
                        UpdateState::Current
                    }
                    Err(error) => {
                        self.record_check_failure(now);
                        UpdateState::Error(error)
                    }
                };
                UpdatePoll {
                    announce_ready,
                    ..changed
                }
            }
            UpdateResult::RestartPrepared(Ok(prepared)) => {
                self.request_pending = false;
                self.prepared_restart = Some(prepared);
                UpdatePoll {
                    restart_prepared: true,
                    ..changed
                }
            }
            UpdateResult::RestartPrepared(Err(error)) => {
                self.request_pending = false;
                self.presentation.state = UpdateState::Error(error);
                changed
            }
        }
    }
    /// Sends the launcher's explicit post-durability commit immediately before
    /// global shutdown. A helper that has already exited or whose commit pipe
    /// cannot be written is rejected and the desktop remains open.
    pub fn commit_restart(&mut self) -> Result<(), String> {
        let mut prepared = self
            .prepared_restart
            .take()
            .ok_or_else(|| tr!(panels::UPDATE_RESTART_NOT_PREPARED).to_string())?;
        if let Err(error) = prepared.require_running() {
            self.presentation.state = UpdateState::Error(error.clone());
            self.prepared_restart = Some(prepared);
            return Err(error);
        }
        if let Err(error) = prepared.commit() {
            self.presentation.state = UpdateState::Error(error.clone());
            self.prepared_restart = Some(prepared);
            return Err(error);
        }
        Ok(())
    }

    pub(super) fn cancel_prepared_restart(&mut self, error: String) -> Option<PreparedRestart> {
        self.request_pending = false;
        self.presentation.state = UpdateState::Error(error);
        self.prepared_restart.take()
    }

    /// An updater holding a prepared restart whose helper either still waits for the
    /// commit line or has already exited.
    #[cfg(test)]
    pub(super) fn with_prepared_restart_for_test(helper_running: bool) -> Self {
        let mut helper = tests::commit_receiver_child();
        if !helper_running {
            drop(helper.stdin.take());
            helper.wait().expect("restart helper fixture exits");
        }
        let (requests, _request_rx) = mpsc::sync_channel(1);
        let (_result_tx, results) = mpsc::sync_channel(1);
        Self {
            requests,
            results,
            presentation: UpdatePresentation {
                system_version: "Windows".to_string(),
                state: UpdateState::PreparingRestart,
            },
            request_pending: false,
            prepared_restart: Some(PreparedRestart {
                child: Some(helper),
                slot: None,
                committed: false,
            }),
            next_check_at: Instant::now() + PERIODIC_CHECK_INTERVAL,
            check_retry_delay: CHECK_RETRY_INITIAL,
            announced_version: None,
        }
    }

    /// An updater whose prepared update arrives on its next poll. The returned guard keeps
    /// the request channel open, so a restart request is accepted.
    #[cfg(test)]
    pub(super) fn with_ready_update_for_test() -> (Self, Box<dyn std::any::Any>) {
        let (requests, request_rx) = mpsc::sync_channel(1);
        let (result_tx, results) = mpsc::sync_channel(1);
        result_tx
            .send(UpdateResult::Prepared(Ok(tests::update_report(true))))
            .expect("prepared result queues");
        (
            Self {
                requests,
                results,
                presentation: UpdatePresentation {
                    system_version: "Windows".to_string(),
                    state: UpdateState::Downloading {
                        latest_version: tests::update_report(true).latest_version,
                    },
                },
                request_pending: true,
                prepared_restart: None,
                next_check_at: Instant::now() + PERIODIC_CHECK_INTERVAL,
                check_retry_delay: CHECK_RETRY_INITIAL,
                announced_version: None,
            },
            Box::new((request_rx, result_tx)),
        )
    }

    fn request_periodic_check_if_due(&mut self, now: Instant) -> bool {
        if self.request_pending
            || self.prepared_restart.is_some()
            || now < self.next_check_at
            || matches!(
                self.presentation.state,
                UpdateState::Downloading { .. }
                    | UpdateState::ReadyToRestart { .. }
                    | UpdateState::PreparingRestart
            )
        {
            return false;
        }
        match self.requests.try_send(UpdateRequest::Check) {
            Ok(()) => {
                self.request_pending = true;
                self.presentation.state = UpdateState::Checking;
                self.next_check_at = now + PERIODIC_CHECK_INTERVAL;
                true
            }
            Err(mpsc::TrySendError::Full(_)) => false,
            Err(mpsc::TrySendError::Disconnected(_)) => {
                self.presentation.state =
                    UpdateState::Error(tr!(shell::UPDATE_CLIENT_UNAVAILABLE).to_string());
                self.record_check_failure(now);
                true
            }
        }
    }

    fn record_check_success(&mut self, now: Instant) {
        self.check_retry_delay = CHECK_RETRY_INITIAL;
        self.next_check_at = now + PERIODIC_CHECK_INTERVAL;
    }

    fn record_check_failure(&mut self, now: Instant) {
        self.next_check_at = now + self.check_retry_delay;
        self.check_retry_delay = self
            .check_retry_delay
            .saturating_mul(2)
            .min(CHECK_RETRY_MAXIMUM);
    }
}

fn run_update_worker(requests: &Receiver<UpdateRequest>, results: &SyncSender<UpdateResult>) {
    while let Ok(request) = requests.recv() {
        match request {
            UpdateRequest::Check => {
                let result = run_launcher_check();
                let prepare = result.as_ref().is_ok_and(|report| report.update_available);
                if results
                    .send(UpdateResult::Checked {
                        system_version: system_version(),
                        result,
                    })
                    .is_err()
                {
                    return;
                }
                if prepare
                    && results
                        .send(UpdateResult::Prepared(run_launcher_prepare()))
                        .is_err()
                {
                    return;
                }
            }
            UpdateRequest::Restart => {
                if results
                    .send(UpdateResult::RestartPrepared(spawn_update_restart()))
                    .is_err()
                {
                    return;
                }
            }
        }
    }
}

fn stable_launcher() -> Result<PathBuf, String> {
    let install_root =
        aeris_release_lifecycle::native_install_root().map_err(|error| error.to_string())?;
    let launcher = install_root.join(format!("aeris_launcher{}", std::env::consts::EXE_SUFFIX));
    let metadata = std::fs::symlink_metadata(&launcher)
        .map_err(|_| tr!(panels::UPDATE_LAUNCHER_UNAVAILABLE).to_string())?;
    if !metadata.is_file()
        || metadata.file_type().is_symlink()
        || metadata.len() == 0
        || metadata.len() > MAXIMUM_LAUNCHER_BYTES
    {
        return Err(tr!(panels::UPDATE_LAUNCHER_INVALID).to_string());
    }
    let release = aeris_release_lifecycle::current_release_identity();
    if release.install_generation == 0
        || release.release_identity.is_empty()
        || release.release_identity.len() > 128
        || !release
            .release_identity
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    {
        return Err(tr!(panels::UPDATE_RELEASE_IDENTITY_INVALID).to_string());
    }
    let signed_launcher = install_root
        .join("versions")
        .join(format!(
            "{:020}-{}",
            release.install_generation, release.release_identity
        ))
        .join(format!("aeris_launcher{}", std::env::consts::EXE_SUFFIX));
    if !await_launcher_promotion(LAUNCHER_PROMOTION_WAIT, LAUNCHER_PROMOTION_POLL, || {
        launcher_is_trusted(&launcher, &signed_launcher)
    })? {
        return Err(tr!(panels::UPDATE_LAUNCHER_NOT_ACTIVE).to_string());
    }
    Ok(launcher)
}

/// Polls `trusted` until it holds or `wait` has passed; an error ends the wait at once.
fn await_launcher_promotion<E>(
    wait: Duration,
    poll: Duration,
    mut trusted: impl FnMut() -> Result<bool, E>,
) -> Result<bool, E> {
    let deadline = Instant::now() + wait;
    loop {
        if trusted()? {
            return Ok(true);
        }
        if Instant::now() >= deadline {
            return Ok(false);
        }
        thread::sleep(poll);
    }
}

fn launcher_is_trusted(launcher: &Path, active_signed_launcher: &Path) -> Result<bool, String> {
    #[cfg(target_os = "windows")]
    let active = aeris_release_lifecycle::current_release_identity();
    #[cfg(target_os = "windows")]
    {
        launcher_is_trusted_with(launcher, active_signed_launcher, |path| {
            if aeris_release_lifecycle::verify_windows_publisher_signature(path).is_err() {
                return false;
            }
            launcher_identity(path).is_ok_and(|launcher| {
                launcher.schema_version == 1
                    && launcher.install_generation > active.install_generation
                    && launcher.install_generation > 0
                    && !launcher.release_identity.is_empty()
                    && launcher.release_identity.len() <= 128
                    && launcher
                        .release_identity
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
            })
        })
    }
    #[cfg(not(target_os = "windows"))]
    {
        launcher_is_trusted_with(launcher, active_signed_launcher, |_| false)
    }
}

fn launcher_is_trusted_with<F>(
    launcher: &Path,
    active_signed_launcher: &Path,
    verify_publisher: F,
) -> Result<bool, String>
where
    F: FnOnce(&Path) -> bool,
{
    if launcher_files_match(launcher, active_signed_launcher)? {
        return Ok(true);
    }
    Ok(verify_publisher(launcher))
}

#[cfg(target_os = "windows")]
fn launcher_identity(launcher: &Path) -> Result<LauncherIdentityReport, String> {
    let mut child = launcher_command(launcher)
        .arg("--launcher-identity")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| tr!(panels::UPDATE_LAUNCHER_IDENTITY_QUERY).to_string())?;
    let deadline = Instant::now() + CHECK_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(20)),
            Ok(None) => {
                cleanup_after_failure(&mut child);
                return Err(tr!(panels::UPDATE_LAUNCHER_IDENTITY_TIMEOUT).to_string());
            }
            Err(_) => {
                cleanup_after_failure(&mut child);
                return Err(tr!(panels::UPDATE_LAUNCHER_IDENTITY_FAILED).to_string());
            }
        }
    };
    if !status.success() {
        return Err(tr!(panels::UPDATE_LAUNCHER_IDENTITY_REJECTED).to_string());
    }
    let mut output = Vec::new();
    if let Some(stdout) = child.stdout.take() {
        stdout
            .take(1025)
            .read_to_end(&mut output)
            .map_err(|_| tr!(panels::UPDATE_LAUNCHER_IDENTITY_READ).to_string())?;
    }
    if output.len() > 1024 {
        return Err(tr!(panels::UPDATE_LAUNCHER_IDENTITY_BOUND).to_string());
    }
    serde_json::from_slice(&output)
        .map_err(|_| tr!(panels::UPDATE_LAUNCHER_IDENTITY_INVALID).to_string())
}

fn launcher_files_match(left: &Path, right: &Path) -> Result<bool, String> {
    let left_metadata = std::fs::symlink_metadata(left)
        .map_err(|_| tr!(panels::UPDATE_LAUNCHER_UNAVAILABLE).to_string())?;
    let right_metadata = std::fs::symlink_metadata(right)
        .map_err(|_| tr!(panels::UPDATE_ACTIVE_LAUNCHER_UNAVAILABLE).to_string())?;
    if !left_metadata.is_file()
        || left_metadata.file_type().is_symlink()
        || !right_metadata.is_file()
        || right_metadata.file_type().is_symlink()
        || left_metadata.len() == 0
        || left_metadata.len() != right_metadata.len()
        || left_metadata.len() > MAXIMUM_LAUNCHER_BYTES
    {
        return Ok(false);
    }
    let mut left = File::open(left)
        .map_err(|_| "installed Aeris launcher could not be verified".to_string())?;
    let mut right = File::open(right)
        .map_err(|_| "active signed Aeris launcher could not be verified".to_string())?;
    let mut left_buffer = vec![0_u8; 64 * 1024].into_boxed_slice();
    let mut right_buffer = vec![0_u8; 64 * 1024].into_boxed_slice();
    loop {
        let left_count = left
            .read(&mut left_buffer)
            .map_err(|_| tr!(panels::UPDATE_LAUNCHER_VERIFY).to_string())?;
        let right_count = right
            .read(&mut right_buffer)
            .map_err(|_| tr!(panels::UPDATE_ACTIVE_LAUNCHER_VERIFY).to_string())?;
        if left_count != right_count || left_buffer[..left_count] != right_buffer[..right_count] {
            return Ok(false);
        }
        if left_count == 0 {
            return Ok(true);
        }
    }
}

#[cfg(target_os = "windows")]
fn launcher_command(launcher: &std::path::Path) -> Command {
    use std::os::windows::process::CommandExt as _;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut command = Command::new(launcher);
    command.creation_flags(CREATE_NO_WINDOW);
    command
}

#[cfg(not(target_os = "windows"))]
fn launcher_command(launcher: &std::path::Path) -> Command {
    Command::new(launcher)
}

fn run_launcher_check() -> Result<LauncherUpdateCheck, String> {
    run_launcher_report(
        "--check-update",
        CHECK_TIMEOUT,
        tr!(panels::UPDATE_CHECK_START_FAILED),
        tr!(panels::UPDATE_CHECK_TIMEOUT),
        tr!(panels::UPDATE_CHECK_UNAVAILABLE),
    )
}

fn run_launcher_prepare() -> Result<LauncherUpdateCheck, String> {
    run_launcher_report(
        "--prepare-update",
        PREPARE_TIMEOUT,
        tr!(panels::UPDATE_DOWNLOAD_START_FAILED),
        tr!(panels::UPDATE_DOWNLOAD_TIMEOUT),
        tr!(panels::UPDATE_DOWNLOAD_UNAVAILABLE),
    )
}

fn run_launcher_report(
    argument: &str,
    timeout: Duration,
    start_error: &str,
    timeout_error: &str,
    status_error: &str,
) -> Result<LauncherUpdateCheck, String> {
    let launcher = stable_launcher()?;
    let mut child = launcher_command(&launcher)
        .arg(argument)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| start_error.to_string())?;
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(20)),
            Ok(None) => {
                cleanup_after_failure(&mut child);
                return Err(timeout_error.to_string());
            }
            Err(_) => {
                cleanup_after_failure(&mut child);
                return Err(tr!(panels::UPDATE_LAUNCHER_PROCESS_FAILED).to_string());
            }
        }
    };
    if !status.success() {
        return Err(status_error.to_string());
    }
    let mut output = Vec::new();
    if let Some(stdout) = child.stdout.take() {
        stdout
            .take((MAXIMUM_CHECK_OUTPUT_BYTES + 1) as u64)
            .read_to_end(&mut output)
            .map_err(|_| tr!(panels::UPDATE_STATUS_READ).to_string())?;
    }
    if output.len() > MAXIMUM_CHECK_OUTPUT_BYTES {
        return Err(tr!(panels::UPDATE_STATUS_BOUND).to_string());
    }
    let report: LauncherUpdateCheck = serde_json::from_slice(&output)
        .map_err(|_| tr!(panels::UPDATE_STATUS_INVALID).to_string())?;
    validate_launcher_report(report)
}

fn validate_launcher_report(report: LauncherUpdateCheck) -> Result<LauncherUpdateCheck, String> {
    let current = aeris_release_lifecycle::current_release_identity().install_generation;
    if report.schema_version != 2
        || report.current_generation != current
        || report.latest_generation < report.current_generation
        || report.current_version.is_empty()
        || report.current_version.len() > 64
        || report.latest_version.is_empty()
        || report.latest_version.len() > 64
        || report.update_available != (report.latest_generation > report.current_generation)
    {
        return Err(tr!(panels::UPDATE_STATUS_INVALID).to_string());
    }
    Ok(report)
}

#[derive(Debug)]
struct RestartSlot {
    in_flight: &'static AtomicBool,
    release_on_drop: bool,
}

impl RestartSlot {
    fn claim(in_flight: &'static AtomicBool) -> Result<Self, String> {
        claim_restart_slot(in_flight)?;
        Ok(Self {
            in_flight,
            release_on_drop: true,
        })
    }

    fn commit(&mut self) {
        self.release_on_drop = false;
    }
}

impl Drop for RestartSlot {
    fn drop(&mut self) {
        if self.release_on_drop {
            release_restart_slot(self.in_flight);
        }
    }
}

#[derive(Debug)]
pub(super) struct PreparedRestart {
    child: Option<Child>,
    slot: Option<RestartSlot>,
    committed: bool,
}

impl PreparedRestart {
    fn require_running(&mut self) -> Result<(), String> {
        let Some(child) = self.child.as_mut() else {
            return Err(tr!(panels::UPDATE_HELPER_UNAVAILABLE).to_string());
        };
        match child.try_wait() {
            Ok(None) => Ok(()),
            Ok(Some(_)) | Err(_) => Err(tr!(panels::UPDATE_HELPER_STOPPED).to_string()),
        }
    }

    fn commit(&mut self) -> Result<(), String> {
        let child = self
            .child
            .as_mut()
            .ok_or_else(|| tr!(panels::UPDATE_HELPER_UNAVAILABLE).to_string())?;
        send_restart_commit(child)?;
        self.committed = true;
        if let Some(slot) = self.slot.as_mut() {
            slot.commit();
        }
        Ok(())
    }
}

impl Drop for PreparedRestart {
    fn drop(&mut self) {
        if self.committed {
            return;
        }
        let slot = self.slot.take();
        if let Some(child) = self.child.take() {
            // Entity teardown may drop the updater on GPUI. Reaping an
            // uncommitted helper belongs to a detached process-cleanup worker;
            // closing this value on GPUI must never wait for process exit. Keep
            // the single-flight slot until that old helper has actually gone.
            let cleanup = Arc::new(Mutex::new(Some((child, slot))));
            let worker_cleanup = Arc::clone(&cleanup);
            if thread::Builder::new()
                .name("aeris-update-restart-cleanup".to_string())
                .spawn(move || {
                    if let Some((mut child, slot)) = worker_cleanup
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .take()
                    {
                        match terminate_and_reap(&mut child) {
                            Ok(_) => drop(slot),
                            Err(reason) => {
                                aeris_observability::diagnostic!("{}", reason);
                                // Still-running ownership is uncertain; do not
                                // release the single-flight reservation.
                                std::mem::forget(slot);
                            }
                        }
                    }
                })
                .is_err()
            {
                aeris_observability::diagnostic!("update restart cleanup worker could not start");
                // No process operation may run on GPUI. Retain the helper and
                // its single-flight slot rather than allow another restart
                // while the old helper may still be running.
                std::mem::forget(cleanup);
            }
        }
    }
}

#[derive(Debug, Eq, PartialEq)]
enum ChildCleanup {
    AlreadyExited,
    Terminated,
}

// Only called on update/cleanup workers, never on the GPUI thread.
fn terminate_and_reap(child: &mut Child) -> Result<ChildCleanup, &'static str> {
    match child.try_wait() {
        Ok(Some(_)) => return Ok(ChildCleanup::AlreadyExited),
        Ok(None) => {}
        Err(_) => {
            // A failed status probe is not evidence of exit. Still attempt
            // termination so a surviving helper is not abandoned.
            aeris_observability::diagnostic!(
                "update helper status could not be checked during cleanup"
            );
        }
    }
    match child.kill() {
        Ok(()) => {
            let reaped = child.wait();
            reaped
                .map(|_| ChildCleanup::Terminated)
                .map_err(|_| tr!(panels::UPDATE_HELPER_CLEANUP_REAP))
        }
        Err(_) => match child.try_wait() {
            Ok(Some(_)) => Ok(ChildCleanup::AlreadyExited),
            _ => Err(tr!(panels::UPDATE_HELPER_CLEANUP_TERMINATE)),
        },
    }
}

fn cleanup_after_failure(child: &mut Child) {
    if let Err(reason) = terminate_and_reap(child) {
        aeris_observability::diagnostic!("{}", reason);
    }
}

fn spawn_update_restart() -> Result<PreparedRestart, String> {
    let slot = RestartSlot::claim(&UPDATE_RESTART_IN_FLIGHT)?;
    let result = (|| {
        let child = launcher_command(&stable_launcher()?)
            .arg("--update-and-restart")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| tr!(panels::UPDATE_RESTART_START_FAILED).to_string())?;
        wait_for_restart_ready(child)
    })();
    result.map(|child| PreparedRestart {
        child: Some(child),
        slot: Some(slot),
        committed: false,
    })
}

fn claim_restart_slot(in_flight: &AtomicBool) -> Result<(), String> {
    in_flight
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .map(|_| ())
        .map_err(|_| tr!(panels::UPDATE_RESTART_PENDING).to_string())
}

fn release_restart_slot(in_flight: &AtomicBool) {
    in_flight.store(false, Ordering::Release);
}

fn validate_restart_acknowledgement(line: &str) -> Result<(), String> {
    if line == UPDATE_RESTART_READY {
        Ok(())
    } else {
        Err(tr!(panels::UPDATE_RESTART_NOT_ACCEPTED).to_string())
    }
}

fn send_restart_commit(child: &mut Child) -> Result<(), String> {
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| tr!(panels::UPDATE_RESTART_COMMIT_CHANNEL).to_string())?;
    stdin
        .write_all(UPDATE_RESTART_COMMIT.as_bytes())
        .map_err(|_| tr!(panels::UPDATE_RESTART_COMMIT_FAILED).to_string())
}

fn wait_for_restart_ready(mut child: Child) -> Result<Child, String> {
    let Some(stdout) = child.stdout.take() else {
        cleanup_after_failure(&mut child);
        return Err(tr!(panels::UPDATE_RESTART_ACK_UNAVAILABLE).to_string());
    };
    let (ready_tx, ready_rx) = mpsc::sync_channel(1);
    let reader = thread::Builder::new()
        .name("aeris-update-restart-ack".to_string())
        .spawn(move || {
            let mut line = String::new();
            let mut reader =
                std::io::BufReader::new(stdout).take((MAXIMUM_RESTART_ACK_BYTES + 1) as u64);
            let result = reader
                .read_line(&mut line)
                .map_err(|_| tr!(panels::UPDATE_RESTART_ACK_READ).to_string())
                .and_then(|count| {
                    if count == 0 || line.len() > MAXIMUM_RESTART_ACK_BYTES {
                        return Err(tr!(panels::UPDATE_RESTART_NOT_ACCEPTED).to_string());
                    }
                    validate_restart_acknowledgement(&line)
                });
            // A timeout may retire the receiver before this bounded reader finishes.
            if ready_tx.send(result).is_err() {
                aeris_observability::diagnostic!(
                    "update restart acknowledgement reader finished after its receiver retired"
                );
            }
        });
    if reader.is_err() {
        cleanup_after_failure(&mut child);
        return Err(tr!(panels::UPDATE_RESTART_ACK_MONITOR).to_string());
    }

    match ready_rx.recv_timeout(UPDATE_RESTART_VERIFICATION_TIMEOUT) {
        Ok(Ok(())) => {
            let deadline = Instant::now() + RESTART_CHILD_STABILITY_WINDOW;
            loop {
                match child.try_wait() {
                    Ok(None) if Instant::now() < deadline => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Ok(None) => return Ok(child),
                    Ok(Some(_)) => {
                        return Err(tr!(panels::UPDATE_HELPER_STOPPED).to_string());
                    }
                    Err(_) => {
                        cleanup_after_failure(&mut child);
                        return Err(tr!(panels::UPDATE_HELPER_STOPPED).to_string());
                    }
                }
            }
        }
        Ok(Err(error)) => {
            cleanup_after_failure(&mut child);
            Err(error)
        }
        Err(mpsc::RecvTimeoutError::Timeout) => {
            cleanup_after_failure(&mut child);
            Err(tr!(panels::UPDATE_RESTART_ACK_TIMEOUT).to_string())
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            cleanup_after_failure(&mut child);
            Err(tr!(panels::UPDATE_RESTART_ACK_FAILED).to_string())
        }
    }
}

/// Records that this installed desktop finished starting, which ends a new
/// release's launcher probation. The write runs on the background executor;
/// development builds (generation 0) and validation roots record nothing.
pub(super) fn record_startup_complete(cx: &gpui::App) {
    let Some(marker) = aeris_release_lifecycle::StartupComplete::for_current_release() else {
        return;
    };
    if !aeris_platform_runtime::active_data_root().is_ok_and(|root| {
        root.allows_installed_app_side_effect(
            aeris_platform_runtime::InstalledAppSideEffect::StartupCompleteMarker,
        )
    }) {
        return;
    }
    cx.background_executor()
        .spawn(async move {
            let recorded = aeris_release_lifecycle::native_install_root()
                .map_err(|error| error.to_string())
                .and_then(|root| aeris_release_lifecycle::record_startup_complete(&root, &marker));
            if let Err(error) = recorded {
                aeris_observability::diagnostic!(
                    "Aeris startup-complete marker could not be recorded: {error}"
                );
            }
        })
        .detach();
}

/// Only a plain start of an installed release (generation above 0) has a
/// signed versioned launcher to promote; development and directly packaged
/// builds have none.
pub(super) fn launcher_promotion_applies(
    command_arguments: &[std::ffi::OsString],
    install_generation: u64,
) -> bool {
    command_arguments.is_empty() && install_generation > 0
}

pub(super) fn schedule_versioned_launcher_promotion() -> Result<(), String> {
    let executable = std::env::current_exe()
        .map_err(|_| tr!(panels::UPDATE_DESKTOP_PATH_UNAVAILABLE).to_string())?;
    let release_root = executable
        .parent()
        .ok_or_else(|| tr!(panels::UPDATE_DESKTOP_DIR_UNAVAILABLE).to_string())?;
    let launcher = release_root.join(format!("aeris_launcher{}", std::env::consts::EXE_SUFFIX));
    let metadata = match std::fs::symlink_metadata(&launcher) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(_) => return Err(tr!(panels::UPDATE_LAUNCHER_METADATA).to_string()),
    };
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(tr!(panels::UPDATE_VERSIONED_LAUNCHER_INVALID).to_string());
    }
    let mut promotion = Command::new(launcher)
        .arg("--promote-stable-launcher")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| tr!(panels::UPDATE_LAUNCHER_PROMOTION_SCHEDULE).to_string())?;
    thread::Builder::new()
        .name("aeris-launcher-promotion".to_string())
        .spawn(move || match promotion.wait() {
            Ok(status) if status.success() => {}
            Ok(status) => {
                aeris_observability::diagnostic!(
                    "Aeris launcher promotion did not complete: {status}"
                );
            }
            Err(error) => {
                aeris_observability::diagnostic!(
                    "Aeris launcher promotion could not be reaped: {error}"
                );
            }
        })
        .map(|_| ())
        .map_err(|_| tr!(panels::UPDATE_LAUNCHER_PROMOTION_OBSERVE).to_string())
}

fn system_version() -> String {
    sysinfo::System::long_os_version()
        .ok()
        .or_else(|| sysinfo::System::name().ok())
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| std::env::consts::OS.to_string())
}

#[cfg(test)]
mod tests {
    #[cfg(target_os = "windows")]
    use std::io::{BufRead as _, Write as _};
    use std::{
        fs,
        process::{Child, Command, Stdio},
        sync::{
            atomic::{AtomicBool, Ordering},
            mpsc,
        },
        time::{Duration, Instant, SystemTime, UNIX_EPOCH},
    };

    use super::{
        CHECK_RETRY_INITIAL, CHECK_RETRY_MAXIMUM, ChildCleanup, DesktopUpdater,
        LauncherUpdateCheck, PERIODIC_CHECK_INTERVAL, PreparedRestart, RestartSlot,
        UpdatePresentation, UpdateRequest, UpdateResult, UpdateState, await_launcher_promotion,
        claim_restart_slot, launcher_files_match, launcher_is_trusted_with,
        launcher_promotion_applies, release_restart_slot, send_restart_commit, terminate_and_reap,
        validate_launcher_report, validate_restart_acknowledgement, wait_for_restart_ready,
    };

    #[test]
    fn launcher_promotion_runs_only_for_a_plain_start_of_an_installed_release() {
        assert!(launcher_promotion_applies(&[], 1));
        assert!(!launcher_promotion_applies(&[], 0));
        assert!(!launcher_promotion_applies(
            &[std::ffi::OsString::from("--workspace-tabs")],
            1
        ));
    }

    /// A restart helper that spends `verification` before it acknowledges.
    #[cfg(target_os = "windows")]
    fn acknowledgement_child(exit_after_ack: bool, verification: Duration) -> Child {
        let tail = if exit_after_ack {
            ""
        } else {
            "; Start-Sleep -Seconds 2"
        };
        let verification = verification.as_millis();
        let mut child = Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                &format!(
                    "[Console]::Error.WriteLine('READY'); $null=[Console]::In.ReadLine(); Start-Sleep -Milliseconds {verification}; [Console]::Out.Write(\"AERIS_UPDATE_RESTART_READY_V1`n\"){tail}"
                ),
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("ack fixture starts");
        // PowerShell's cold startup under a loaded Windows runner can exceed
        // the production handshake deadline. Start that deadline only after
        // the fixture has signalled that it is ready to write the ack.
        let mut ready = String::new();
        std::io::BufReader::new(child.stderr.take().expect("fixture stderr"))
            .read_line(&mut ready)
            .expect("fixture startup signal");
        assert_eq!(ready.trim(), "READY");
        child
            .stdin
            .as_mut()
            .expect("fixture stdin")
            .write_all(b"send ack\n")
            .expect("trigger ack");
        child
    }

    #[cfg(not(target_os = "windows"))]
    fn acknowledgement_child(exit_after_ack: bool, verification: Duration) -> Child {
        let tail = if exit_after_ack { "" } else { "; sleep 2" };
        let verification = verification.as_secs_f64();
        Command::new("sh")
            .args([
                "-c",
                &format!("sleep {verification}; printf 'AERIS_UPDATE_RESTART_READY_V1\\n'{tail}"),
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("ack fixture starts")
    }

    #[cfg(target_os = "windows")]
    pub(super) fn commit_receiver_child() -> Child {
        Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-Command",
                "$line=[Console]::In.ReadLine(); if ($line -ceq 'AERIS_UPDATE_RESTART_COMMIT_V1') { exit 0 } else { exit 7 }",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("commit receiver starts")
    }

    #[cfg(not(target_os = "windows"))]
    pub(super) fn commit_receiver_child() -> Child {
        Command::new("sh")
            .args([
                "-c",
                "IFS= read -r line; [ \"$line\" = 'AERIS_UPDATE_RESTART_COMMIT_V1' ]",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("commit receiver starts")
    }

    fn temporary_base(name: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        let path = std::env::temp_dir().join(format!("aeris-update-{name}-{nanos}"));
        fs::create_dir_all(&path).expect("temporary base");
        path
    }

    pub(super) fn update_report(update_available: bool) -> LauncherUpdateCheck {
        let current = aeris_release_lifecycle::current_release_identity().install_generation;
        LauncherUpdateCheck {
            schema_version: 2,
            current_generation: current,
            latest_generation: if update_available {
                current.saturating_add(1)
            } else {
                current
            },
            current_version: env!("CARGO_PKG_VERSION").to_string(),
            latest_version: if update_available {
                "0.3.0".to_string()
            } else {
                env!("CARGO_PKG_VERSION").to_string()
            },
            update_available,
        }
    }

    #[test]
    fn checked_update_downloads_before_restart_becomes_available() {
        let (request_tx, request_rx) = mpsc::sync_channel(1);
        let (result_tx, result_rx) = mpsc::sync_channel(1);
        let mut updater = DesktopUpdater {
            requests: request_tx,
            results: result_rx,
            presentation: UpdatePresentation {
                system_version: "Detecting system…".to_string(),
                state: UpdateState::Checking,
            },
            request_pending: true,
            prepared_restart: None,
            next_check_at: Instant::now() + PERIODIC_CHECK_INTERVAL,
            check_retry_delay: CHECK_RETRY_INITIAL,
            announced_version: None,
        };
        let report = update_report(true);

        result_tx
            .send(UpdateResult::Checked {
                system_version: "Windows".to_string(),
                result: Ok(report.clone()),
            })
            .expect("checked result queues");
        assert!(updater.poll().changed);
        assert_eq!(
            updater.presentation.state,
            UpdateState::Downloading {
                latest_version: report.latest_version.clone()
            }
        );
        assert!(updater.request_pending);
        assert!(updater.request_restart().is_err());

        result_tx
            .send(UpdateResult::Prepared(Ok(report.clone())))
            .expect("prepared result queues");
        let prepared = updater.poll();
        assert!(prepared.changed);
        assert!(
            prepared.announce_ready,
            "a newly ready version is announced"
        );
        assert_eq!(
            updater.presentation.state,
            UpdateState::ReadyToRestart {
                latest_version: report.latest_version.clone()
            }
        );
        assert!(!updater.request_pending);
        updater
            .request_restart()
            .expect("prepared update can request restart");
        assert!(matches!(
            request_rx.try_recv().expect("restart request queues"),
            UpdateRequest::Restart
        ));
        assert_eq!(updater.presentation.state, UpdateState::PreparingRestart);

        result_tx
            .send(UpdateResult::RestartPrepared(Err(
                "restart helper failed".to_string()
            )))
            .expect("failed restart queues");
        assert!(updater.poll().changed);
        result_tx
            .send(UpdateResult::Prepared(Ok(report)))
            .expect("prepared again queues");
        let prepared_again = updater.poll();
        assert!(prepared_again.changed);
        assert!(
            !prepared_again.announce_ready,
            "a version already announced this session is not announced again"
        );
    }

    #[test]
    fn prepared_refresh_can_resolve_to_current_without_restart() {
        let (request_tx, _request_rx) = mpsc::sync_channel(1);
        let (result_tx, result_rx) = mpsc::sync_channel(1);
        let mut updater = DesktopUpdater {
            requests: request_tx,
            results: result_rx,
            presentation: UpdatePresentation {
                system_version: "Windows".to_string(),
                state: UpdateState::Downloading {
                    latest_version: "0.3.0".to_string(),
                },
            },
            request_pending: true,
            prepared_restart: None,
            next_check_at: Instant::now() + PERIODIC_CHECK_INTERVAL,
            check_retry_delay: CHECK_RETRY_INITIAL,
            announced_version: None,
        };
        result_tx
            .send(UpdateResult::Prepared(Ok(update_report(false))))
            .expect("prepared current result queues");

        assert!(updater.poll().changed);
        assert_eq!(updater.presentation.state, UpdateState::Current);
        assert!(!updater.request_pending);
        assert!(updater.request_restart().is_err());
    }

    #[test]
    fn periodic_check_uses_existing_worker_and_failure_backoff_is_bounded() {
        let (request_tx, request_rx) = mpsc::sync_channel(1);
        let (result_tx, result_rx) = mpsc::sync_channel(1);
        let mut updater = DesktopUpdater {
            requests: request_tx,
            results: result_rx,
            presentation: UpdatePresentation {
                system_version: "Windows".to_string(),
                state: UpdateState::Current,
            },
            request_pending: false,
            prepared_restart: None,
            next_check_at: Instant::now()
                .checked_sub(std::time::Duration::from_secs(1))
                .expect("one second is representable"),
            check_retry_delay: CHECK_RETRY_INITIAL,
            announced_version: None,
        };

        let scheduled = updater.poll();
        assert!(scheduled.changed);
        assert!(updater.request_pending);
        assert_eq!(updater.presentation.state, UpdateState::Checking);
        assert!(matches!(
            request_rx.try_recv().expect("periodic check queues"),
            UpdateRequest::Check
        ));

        result_tx
            .send(UpdateResult::Checked {
                system_version: "Windows".to_string(),
                result: Err("temporary channel failure".to_string()),
            })
            .expect("failed check result queues");
        assert!(updater.poll().changed);
        assert!(!updater.request_pending);
        assert_eq!(updater.check_retry_delay, CHECK_RETRY_INITIAL * 2);
        assert!(updater.check_retry_delay <= CHECK_RETRY_MAXIMUM);
        assert!(updater.next_check_at > Instant::now());
    }

    #[test]
    fn launcher_report_requires_generation_consistency() {
        let current = aeris_release_lifecycle::current_release_identity().install_generation;
        let valid = LauncherUpdateCheck {
            schema_version: 2,
            current_generation: current,
            latest_generation: current.saturating_add(1),
            current_version: env!("CARGO_PKG_VERSION").to_string(),
            latest_version: "0.3.0".to_string(),
            update_available: true,
        };
        assert!(validate_launcher_report(valid.clone()).is_ok());
        assert!(
            validate_launcher_report(LauncherUpdateCheck {
                current_version: "9.9.9".to_string(),
                ..valid.clone()
            })
            .is_ok(),
            "a publisher-trusted newer stable launcher must remain usable after rollback across an app semver bump"
        );
        assert!(
            validate_launcher_report(LauncherUpdateCheck {
                update_available: false,
                ..valid
            })
            .is_err()
        );

        assert!(
            validate_launcher_report(LauncherUpdateCheck {
                schema_version: 2,
                current_generation: current,
                latest_generation: current,
                current_version: env!("CARGO_PKG_VERSION").to_string(),
                latest_version: env!("CARGO_PKG_VERSION").to_string(),
                update_available: false,
            })
            .is_ok()
        );

        if current > 0 {
            assert!(
                validate_launcher_report(LauncherUpdateCheck {
                    schema_version: 2,
                    current_generation: current,
                    latest_generation: current - 1,
                    current_version: env!("CARGO_PKG_VERSION").to_string(),
                    latest_version: env!("CARGO_PKG_VERSION").to_string(),
                    update_available: false,
                })
                .is_err()
            );
        }
    }

    #[test]
    fn restart_single_flight_allows_exactly_one_owner() {
        let in_flight = AtomicBool::new(false);
        assert!(claim_restart_slot(&in_flight).is_ok());
        assert!(claim_restart_slot(&in_flight).is_err());
        release_restart_slot(&in_flight);
        assert!(claim_restart_slot(&in_flight).is_ok());
    }

    #[test]
    fn restart_acknowledgement_is_exact_and_bounded_by_the_reader() {
        assert!(validate_restart_acknowledgement(super::UPDATE_RESTART_READY).is_ok());
        for invalid in [
            "",
            "AERIS_UPDATE_RESTART_READY_V1",
            "AERIS_UPDATE_RESTART_READY_V1\r\n",
            "AERIS_UPDATE_RESTART_READY_V2\n",
            "AERIS_UPDATE_RESTART_READY_V1\nextra",
        ] {
            assert!(validate_restart_acknowledgement(invalid).is_err());
        }
    }

    #[test]
    fn restart_commit_sends_the_exact_post_durability_token() {
        let mut child = commit_receiver_child();
        send_restart_commit(&mut child).expect("commit token writes");
        assert!(child.wait().expect("commit receiver exits").success());
    }

    #[test]
    fn restart_ack_is_rejected_when_helper_exits_immediately_after_it() {
        let mut child = acknowledgement_child(true, Duration::ZERO);
        // Process teardown can outlast the 150 ms stability window on a loaded
        // runner; the acknowledgement stays readable in the pipe after exit.
        child.wait().expect("ack fixture exits");
        assert_eq!(
            wait_for_restart_ready(child).err().as_deref(),
            Some("update restart helper stopped before shutdown")
        );
    }

    #[test]
    fn restart_ack_requires_a_living_handoff_owner() {
        let child = acknowledgement_child(false, Duration::ZERO);
        let mut child = wait_for_restart_ready(child).expect("living helper is accepted");
        assert!(child.try_wait().expect("helper state reads").is_none());
        assert_eq!(terminate_and_reap(&mut child), Ok(ChildCleanup::Terminated));
    }

    #[test]
    fn restart_waits_for_a_launcher_verification_slower_than_the_channel_bound() {
        // A channel fetch that runs to its 15 s bound followed by a slow-disk audit.
        let verification = Duration::from_secs(25);
        let started = Instant::now();
        let child = acknowledgement_child(false, verification);
        let mut child = wait_for_restart_ready(child).expect("slow verification is awaited");
        assert!(started.elapsed() >= verification);
        assert_eq!(terminate_and_reap(&mut child), Ok(ChildCleanup::Terminated));
    }

    #[test]
    fn update_helper_cleanup_distinguishes_exited_from_running() {
        let mut exited = commit_receiver_child();
        drop(exited.stdin.take());
        exited.wait().expect("receiver exits when stdin closes");
        assert_eq!(
            terminate_and_reap(&mut exited),
            Ok(ChildCleanup::AlreadyExited)
        );

        let mut running = commit_receiver_child();
        assert_eq!(
            terminate_and_reap(&mut running),
            Ok(ChildCleanup::Terminated)
        );
    }

    #[test]
    fn dropping_uncommitted_restart_releases_process_slot() {
        static SLOT: AtomicBool = AtomicBool::new(false);
        SLOT.store(false, Ordering::Release);
        {
            let prepared = PreparedRestart {
                child: None,
                slot: Some(RestartSlot::claim(&SLOT).expect("slot claims")),
                committed: false,
            };
            assert!(SLOT.load(Ordering::Acquire));
            drop(prepared);
        }
        assert!(!SLOT.load(Ordering::Acquire));
        assert!(RestartSlot::claim(&SLOT).is_ok());
        SLOT.store(false, Ordering::Release);
    }

    #[test]
    fn dropping_a_running_uncommitted_restart_reaps_the_helper_before_releasing_its_slot() {
        static SLOT: AtomicBool = AtomicBool::new(false);
        SLOT.store(false, Ordering::Release);
        let prepared = PreparedRestart {
            child: Some(commit_receiver_child()),
            slot: Some(RestartSlot::claim(&SLOT).expect("slot claims")),
            committed: false,
        };

        // The drop hands termination and reaping to the cleanup worker; the slot is
        // released only once that worker has reaped the still-running helper.
        drop(prepared);
        let deadline = Instant::now() + Duration::from_secs(30);
        while SLOT.load(Ordering::Acquire) {
            assert!(
                Instant::now() < deadline,
                "the cleanup worker must terminate and reap the helper"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(RestartSlot::claim(&SLOT).is_ok());
        SLOT.store(false, Ordering::Release);
    }

    #[test]
    fn a_committed_restart_leaves_its_helper_running_and_keeps_its_slot() {
        static SLOT: AtomicBool = AtomicBool::new(false);
        SLOT.store(false, Ordering::Release);
        let mut prepared = PreparedRestart {
            child: Some(commit_receiver_child()),
            slot: Some(RestartSlot::claim(&SLOT).expect("slot claims")),
            committed: false,
        };
        prepared
            .commit()
            .expect("running helper accepts the commit");
        let mut helper = prepared.child.take().expect("helper handle");
        drop(prepared);

        assert!(
            helper
                .wait()
                .expect("helper exits after the commit")
                .success(),
            "the helper received the exact commit line and was not killed"
        );
        assert!(
            SLOT.load(Ordering::Acquire),
            "a committed restart keeps the single-flight slot until process exit"
        );
        SLOT.store(false, Ordering::Release);
    }

    #[test]
    fn failed_restart_commit_preserves_cleanup_ownership() {
        static SLOT: AtomicBool = AtomicBool::new(false);
        SLOT.store(false, Ordering::Release);
        let (requests, _request_rx) = mpsc::sync_channel(1);
        let (result_tx, results) = mpsc::sync_channel(1);
        let mut updater = DesktopUpdater {
            requests,
            results,
            presentation: UpdatePresentation {
                system_version: "Windows".to_string(),
                state: UpdateState::PreparingRestart,
            },
            request_pending: true,
            prepared_restart: None,
            next_check_at: Instant::now() + PERIODIC_CHECK_INTERVAL,
            check_retry_delay: CHECK_RETRY_INITIAL,
            announced_version: None,
        };
        result_tx
            .send(UpdateResult::RestartPrepared(Ok(PreparedRestart {
                child: None,
                slot: Some(RestartSlot::claim(&SLOT).expect("slot claims")),
                committed: false,
            })))
            .expect("prepared restart result queues");

        let poll = updater.poll();
        assert!(poll.restart_prepared);
        assert!(SLOT.load(Ordering::Acquire));
        let error = updater
            .commit_restart()
            .expect_err("missing helper cannot commit restart");
        assert!(
            SLOT.load(Ordering::Acquire),
            "commit failure must retain cleanup ownership instead of dropping it on GPUI"
        );
        let cleanup = updater
            .cancel_prepared_restart(error)
            .expect("failed commit retains cleanup ownership");
        assert!(SLOT.load(Ordering::Acquire));
        drop(cleanup);
        assert!(!SLOT.load(Ordering::Acquire));
    }

    #[test]
    fn cancelling_prepared_restart_returns_cleanup_ownership() {
        static SLOT: AtomicBool = AtomicBool::new(false);
        SLOT.store(false, Ordering::Release);
        let (requests, _request_rx) = mpsc::sync_channel(1);
        let (_result_tx, results) = mpsc::sync_channel(1);
        let mut updater = DesktopUpdater {
            requests,
            results,
            presentation: UpdatePresentation {
                system_version: "Windows".to_string(),
                state: UpdateState::PreparingRestart,
            },
            request_pending: false,
            prepared_restart: Some(PreparedRestart {
                child: None,
                slot: Some(RestartSlot::claim(&SLOT).expect("slot claims")),
                committed: false,
            }),
            next_check_at: Instant::now() + PERIODIC_CHECK_INTERVAL,
            check_retry_delay: CHECK_RETRY_INITIAL,
            announced_version: None,
        };

        let cleanup = updater
            .cancel_prepared_restart("workspace durability failed".to_string())
            .expect("prepared restart returns cleanup ownership");
        assert_eq!(
            updater.presentation.state,
            UpdateState::Error("workspace durability failed".to_string())
        );
        assert!(SLOT.load(Ordering::Acquire));
        drop(cleanup);
        assert!(!SLOT.load(Ordering::Acquire));
    }

    #[test]
    fn stable_launcher_bytes_must_match_the_active_versioned_copy() {
        let base = temporary_base("launcher-match");
        let stable = base.join("stable.exe");
        let active = base.join("active.exe");
        fs::write(&stable, b"signed-launcher").expect("stable fixture writes");
        fs::write(&active, b"signed-launcher").expect("active fixture writes");
        assert!(launcher_files_match(&stable, &active).expect("matching launchers compare"));
        fs::write(&stable, b"changed-launcher").expect("stable fixture mutates");
        assert!(!launcher_files_match(&stable, &active).expect("mismatch compares"));
        fs::remove_dir_all(base).expect("temporary base removes");
    }

    #[test]
    fn the_update_check_waits_for_the_launcher_promotion() {
        let mut checks = 0;
        let promoted = await_launcher_promotion(
            Duration::from_secs(5),
            Duration::from_millis(1),
            || -> Result<bool, ()> {
                checks += 1;
                Ok(checks == 3)
            },
        );
        assert_eq!(promoted, Ok(true));
        assert_eq!(checks, 3);
    }

    #[test]
    fn the_launcher_promotion_wait_is_bounded() {
        let started = Instant::now();
        let promoted = await_launcher_promotion(
            Duration::from_millis(30),
            Duration::from_millis(1),
            || -> Result<bool, ()> { Ok(false) },
        );
        assert_eq!(promoted, Ok(false));
        assert!(started.elapsed() >= Duration::from_millis(30));
    }

    #[test]
    fn a_launcher_verification_error_ends_the_promotion_wait() {
        let mut checks = 0;
        let promoted = await_launcher_promotion(
            Duration::from_secs(5),
            Duration::from_millis(1),
            || -> Result<bool, &str> {
                checks += 1;
                Err("unverifiable")
            },
        );
        assert_eq!(promoted, Err("unverifiable"));
        assert_eq!(checks, 1);
    }

    #[test]
    fn rollback_accepts_a_newer_publisher_signed_stable_launcher() {
        let base = temporary_base("launcher-rollback-trust");
        let stable = base.join("stable.exe");
        let rolled_back = base.join("rolled-back.exe");
        fs::write(&stable, b"newer-stable-launcher").expect("stable fixture writes");
        fs::write(&rolled_back, b"older-versioned-launcher").expect("active fixture writes");
        assert!(
            launcher_is_trusted_with(&stable, &rolled_back, |_| true)
                .expect("publisher trust fallback evaluates")
        );
        assert!(
            !launcher_is_trusted_with(&stable, &rolled_back, |_| false)
                .expect("publisher trust rejection evaluates")
        );
        fs::remove_dir_all(base).expect("temporary base removes");
    }
}
