//! Coalesced asynchronous workspace layout persistence. The writer thread owns the
//! authoritative workspace document in memory: UI section updates arrive tagged with their
//! layout generation, the writer replaces those sections and saves, and a save never
//! re-reads the file.

use super::*;
use std::sync::atomic::AtomicU64;
use web_time::Instant;

#[derive(Clone)]
struct WorkspaceLayoutRequest {
    layout_generation: u64,
    active_workspace_id: u64,
    workspace_tabs: Vec<WorkspaceTabState>,
    chart_settings_templates: Vec<WorkspaceChartSettingsTemplateState>,
    watchlist_entries: Vec<WorkspaceWatchlistEntryState>,
    drawing_templates: Vec<WorkspaceDrawingTemplateState>,
    drawing_tool_defaults: Vec<WorkspaceDrawingToolDefaultState>,
    saved_layouts: Vec<Arc<WorkspaceSavedLayoutState>>,
    chart_chrome: aeris_contracts::WorkspaceChromeState,
    screener_scans: Vec<aeris_contracts::WorkspaceScreenerScanState>,
    indicator_templates: Vec<aeris_contracts::WorkspaceIndicatorTemplateState>,
    market_recording: Option<aeris_contracts::WorkspaceMarketRecordingState>,
}

/// One save's document content; the persistence owner assigns the layout generation.
pub(super) struct WorkspaceSaveContent {
    pub(super) active_workspace_id: u64,
    pub(super) workspace_tabs: Vec<WorkspaceTabState>,
    pub(super) chart_settings_templates: Vec<WorkspaceChartSettingsTemplateState>,
    pub(super) watchlist_entries: Vec<WorkspaceWatchlistEntryState>,
    pub(super) drawing_templates: Vec<WorkspaceDrawingTemplateState>,
    pub(super) drawing_tool_defaults: Vec<WorkspaceDrawingToolDefaultState>,
    pub(super) saved_layouts: Vec<Arc<WorkspaceSavedLayoutState>>,
    pub(super) chart_chrome: aeris_contracts::WorkspaceChromeState,
    pub(super) screener_scans: Vec<aeris_contracts::WorkspaceScreenerScanState>,
    pub(super) indicator_templates: Vec<aeris_contracts::WorkspaceIndicatorTemplateState>,
    pub(super) market_recording: Option<aeris_contracts::WorkspaceMarketRecordingState>,
}

struct WorkspaceLayoutCompletion {
    request_generation: u64,
    result: Result<WorkspaceState, String>,
}

#[derive(Clone)]
struct WorkspaceLayoutDurability {
    request_generation: u64,
    result: Result<(), String>,
}

/// The receipt slot the writer publishes and shutdown waiters block on: the condvar wakes a
/// waiter the moment a receipt or a newer request lands, instead of polling on a sleep.
type DurabilitySlot = (Mutex<Option<WorkspaceLayoutDurability>>, std::sync::Condvar);

fn publish_durability(slot: &DurabilitySlot, receipt: Option<WorkspaceLayoutDurability>) {
    let (latest, published) = slot;
    *latest
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = receipt;
    published.notify_all();
}

pub(super) struct WorkspaceLayoutShutdownWait {
    state: WorkspaceLayoutShutdownWaitState,
}

enum WorkspaceLayoutShutdownWaitState {
    Settled {
        expected_generation: u64,
        result: Result<(), String>,
    },
    Pending {
        expected_generation: u64,
        durability: Arc<DurabilitySlot>,
        latest_requested_generation: Arc<AtomicU64>,
    },
}

impl WorkspaceLayoutShutdownWait {
    pub(super) fn wait(self, timeout: Duration) -> Result<u64, String> {
        let (expected_generation, durability, latest_requested_generation) = match self.state {
            WorkspaceLayoutShutdownWaitState::Settled {
                expected_generation,
                result,
            } => return result.map(|()| expected_generation),
            WorkspaceLayoutShutdownWaitState::Pending {
                expected_generation,
                durability,
                latest_requested_generation,
            } => (expected_generation, durability, latest_requested_generation),
        };
        let (latest, published) = &*durability;
        let mut receipt = latest
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let deadline = Instant::now() + timeout;
        loop {
            if latest_requested_generation.load(std::sync::atomic::Ordering::Acquire)
                != expected_generation
            {
                return Err(
                    "workspace layout changed after shutdown persistence was claimed".to_string(),
                );
            }
            if let Some(completion) = receipt.as_ref().cloned() {
                if completion.request_generation > expected_generation {
                    return Err(
                        "workspace layout changed after shutdown persistence was claimed"
                            .to_string(),
                    );
                }
                if completion.request_generation == expected_generation {
                    return completion.result.map(|()| expected_generation);
                }
            }
            let now = Instant::now();
            if now >= deadline {
                return Err("workspace layout save timed out during shutdown".to_string());
            }
            let (guard, _timed_out) = published
                .wait_timeout(receipt, deadline - now)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            receipt = guard;
        }
    }
}

#[derive(Clone)]
pub(super) struct WorkspaceLayoutPersistence {
    data_root: std::path::PathBuf,
    latest: Arc<Mutex<Option<WorkspaceLayoutRequest>>>,
    wake: SyncSender<()>,
    result: Arc<Mutex<Option<WorkspaceLayoutCompletion>>>,
    durability: Arc<DurabilitySlot>,
    latest_requested_generation: Arc<AtomicU64>,
    workspace_revision: Rc<Cell<u64>>,
    layout_generation: Rc<Cell<u64>>,
    pending: Rc<Cell<bool>>,
    error: Rc<RefCell<Option<String>>>,
}

impl WorkspaceLayoutPersistence {
    /// Starts the writer thread with the restored document it owns from then on; a save
    /// applies section requests to that in-memory copy and never re-reads the file.
    pub(super) fn new(
        workspace: WorkspaceState,
        persistence: &aeris_desktop::chart_chrome::DesktopPersistence,
        completion_wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<Self, String> {
        let workspace_revision = workspace.workspace_revision;
        let layout_generation = workspace.layout_generation;
        let latest = Arc::new(Mutex::new(None));
        let (wake_tx, wake_rx) = mpsc::sync_channel(1);
        let result = Arc::new(Mutex::new(None));
        let durability: Arc<DurabilitySlot> =
            Arc::new((Mutex::new(None), std::sync::Condvar::new()));
        let latest_requested_generation = Arc::new(AtomicU64::new(layout_generation));
        let worker_latest = Arc::clone(&latest);
        let completion = WorkspaceSavePublisher {
            result: Arc::clone(&result),
            durability: Arc::clone(&durability),
            wake: completion_wake,
        };
        let path = persistence.workspace_path();
        let data_root = path.parent().map_or_default(std::path::Path::to_path_buf);
        #[cfg(not(target_family = "wasm"))]
        std::thread::Builder::new()
            .name("aeris-workspace-layout-client".to_string())
            .spawn(move || {
                run_workspace_layout_persistence(
                    workspace,
                    &worker_latest,
                    &wake_rx,
                    &path,
                    &completion,
                );
            })
            .map_err(|_| "workspace layout client could not start".to_string())?;
        #[cfg(target_family = "wasm")]
        wasm_bindgen_futures::spawn_local(async move {
            run_web_workspace_layout_persistence(
                workspace,
                worker_latest,
                wake_rx,
                path,
                completion,
            )
            .await;
        });
        Ok(Self {
            data_root,
            latest,
            wake: wake_tx,
            result,
            durability,
            latest_requested_generation,
            workspace_revision: Rc::new(Cell::new(workspace_revision)),
            layout_generation: Rc::new(Cell::new(layout_generation)),
            pending: Rc::new(Cell::new(false)),
            error: Rc::new(RefCell::new(None)),
        })
    }

    pub(super) fn data_root(&self) -> &std::path::Path {
        &self.data_root
    }

    pub(super) fn request_with_chart_settings(
        &self,
        content: WorkspaceSaveContent,
    ) -> Result<(), String> {
        let Some(generation) = self.layout_generation.get().checked_add(1) else {
            let error = "workspace layout generation is exhausted".to_string();
            *self.error.borrow_mut() = Some(error.clone());
            return Err(error);
        };
        *self
            .latest
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(WorkspaceLayoutRequest {
            layout_generation: generation,
            active_workspace_id: content.active_workspace_id,
            workspace_tabs: content.workspace_tabs,
            chart_settings_templates: content.chart_settings_templates,
            watchlist_entries: content.watchlist_entries,
            drawing_templates: content.drawing_templates,
            drawing_tool_defaults: content.drawing_tool_defaults,
            saved_layouts: content.saved_layouts,
            chart_chrome: content.chart_chrome,
            screener_scans: content.screener_scans,
            indicator_templates: content.indicator_templates,
            market_recording: content.market_recording,
        });
        match self.wake.try_send(()) {
            Ok(()) | Err(mpsc::TrySendError::Full(())) => {
                self.layout_generation.set(generation);
                self.latest_requested_generation
                    .store(generation, std::sync::atomic::Ordering::Release);
                // A pending shutdown wait observes the newer generation at once instead of
                // waiting out its deadline.
                self.durability.1.notify_all();
                self.pending.set(true);
                self.error.borrow_mut().take();
                Ok(())
            }
            Err(mpsc::TrySendError::Disconnected(())) => {
                let error = "workspace layout client is unavailable".to_string();
                self.latest
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .take();
                self.pending.set(false);
                *self.error.borrow_mut() = Some(error.clone());
                Err(error)
            }
        }
    }

    #[cfg(test)]
    fn request(
        &self,
        active_workspace_id: u64,
        workspace_tabs: Vec<WorkspaceTabState>,
    ) -> Result<(), String> {
        self.request_with_chart_settings(WorkspaceSaveContent {
            active_workspace_id,
            workspace_tabs,
            chart_settings_templates: Vec::new(),
            watchlist_entries: Vec::new(),
            drawing_templates: Vec::new(),
            drawing_tool_defaults: Vec::new(),
            saved_layouts: Vec::new(),
            chart_chrome: aeris_contracts::WorkspaceChromeState::default(),
            screener_scans: Vec::new(),
            indicator_templates: Vec::new(),
            market_recording: None,
        })
    }

    pub(super) fn poll(&self) -> bool {
        let Some(result) = self
            .result
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        else {
            return false;
        };
        // A save may complete while a newer layout is waiting in the coalesced slot.
        // Its success or error must not retire the current request's presentation.
        if result.request_generation != self.layout_generation.get() {
            return false;
        }
        match result.result {
            Ok(workspace) => {
                self.workspace_revision.set(workspace.workspace_revision);
                self.layout_generation.set(workspace.layout_generation);
                self.error.borrow_mut().take();
            }
            Err(error) => {
                *self.error.borrow_mut() = Some(error);
            }
        }
        self.pending.set(false);
        true
    }

    pub(super) fn error(&self) -> Option<String> {
        self.error.borrow().clone()
    }

    /// Captures a sendable receipt for the latest coalesced layout request.
    /// The receipt is waited off the GPUI thread during shutdown.
    pub(super) fn shutdown_wait(&self) -> WorkspaceLayoutShutdownWait {
        if !self.pending.get() {
            return WorkspaceLayoutShutdownWait {
                state: WorkspaceLayoutShutdownWaitState::Settled {
                    expected_generation: self
                        .latest_requested_generation
                        .load(std::sync::atomic::Ordering::Acquire),
                    result: self.error().map_or(Ok(()), Err),
                },
            };
        }
        WorkspaceLayoutShutdownWait {
            state: WorkspaceLayoutShutdownWaitState::Pending {
                expected_generation: self
                    .latest_requested_generation
                    .load(std::sync::atomic::Ordering::Acquire),
                durability: Arc::clone(&self.durability),
                latest_requested_generation: Arc::clone(&self.latest_requested_generation),
            },
        }
    }

    pub(super) fn shutdown_generation_is_current(&self, generation: u64) -> bool {
        self.error.borrow().is_none()
            && self
                .latest_requested_generation
                .load(std::sync::atomic::Ordering::Acquire)
                == generation
    }
}

/// Replaces the document's UI-owned sections with the request's content, tagged by its
/// layout generation. The writer owns every other section; a save never re-reads the file.
fn apply_workspace_save(document: &mut WorkspaceState, request: WorkspaceLayoutRequest) {
    document.workspace_revision = document.workspace_revision.saturating_add(1);
    document.layout_generation = request
        .layout_generation
        .max(document.layout_generation.saturating_add(1));
    document.active_workspace_id = request.active_workspace_id;
    document.workspace_tabs = request.workspace_tabs;
    document.chart_settings_templates = request.chart_settings_templates;
    document.default_chart_settings = None;
    document.watchlist = request
        .watchlist_entries
        .iter()
        .filter_map(|entry| {
            entry
                .instrument
                .as_ref()
                .map(|instrument| instrument.display_symbol.clone())
        })
        .collect();
    document.watchlist_entries = request.watchlist_entries;
    document.drawing_templates = request.drawing_templates;
    document.drawing_tool_defaults = request.drawing_tool_defaults;
    document.saved_layouts = request
        .saved_layouts
        .iter()
        .map(|layout| WorkspaceSavedLayoutState::clone(layout))
        .collect();
    document.chart_chrome = Some(request.chart_chrome);
    document.screener_scans = request.screener_scans;
    document.indicator_templates = request.indicator_templates;
    document.market_recording = request.market_recording;
}

struct WorkspaceSavePublisher {
    result: Arc<Mutex<Option<WorkspaceLayoutCompletion>>>,
    durability: Arc<DurabilitySlot>,
    wake: Arc<dyn Fn() + Send + Sync>,
}

impl WorkspaceSavePublisher {
    fn publish(&self, completed: WorkspaceLayoutCompletion) {
        publish_durability(
            &self.durability,
            Some(WorkspaceLayoutDurability {
                request_generation: completed.request_generation,
                result: completed.result.as_ref().map(|_| ()).map_err(Clone::clone),
            }),
        );
        *self
            .result
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(completed);
        (self.wake)();
    }
}

#[cfg(not(target_family = "wasm"))]
fn run_workspace_layout_persistence(
    mut document: WorkspaceState,
    latest: &Mutex<Option<WorkspaceLayoutRequest>>,
    wake: &Receiver<()>,
    path: &std::path::Path,
    completion: &WorkspaceSavePublisher,
) {
    while wake.recv().is_ok() {
        while wake.recv_timeout(Duration::from_millis(100)).is_ok() {}
        let Some(request) = latest
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        else {
            continue;
        };
        let request_generation = request.layout_generation;
        apply_workspace_save(&mut document, request);
        completion.publish(WorkspaceLayoutCompletion {
            request_generation,
            result: local_state::save_workspace(&document, path).map(|()| document.clone()),
        });
    }
}

#[cfg(target_family = "wasm")]
async fn run_web_workspace_layout_persistence(
    mut document: WorkspaceState,
    latest: Arc<Mutex<Option<WorkspaceLayoutRequest>>>,
    wake: Receiver<()>,
    path: std::path::PathBuf,
    completion: WorkspaceSavePublisher,
) {
    loop {
        let mut woke = false;
        loop {
            match wake.try_recv() {
                Ok(()) => woke = true,
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => return,
            }
        }
        if woke {
            aeris_platform_runtime::sleep_ms(100).await;
            while wake.try_recv().is_ok() {}
            if let Some(request) = latest
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take()
            {
                let request_generation = request.layout_generation;
                apply_workspace_save(&mut document, request);
                completion.publish(WorkspaceLayoutCompletion {
                    request_generation,
                    result: local_state::save_workspace(&document, &path)
                        .map(|()| document.clone()),
                });
            }
        } else {
            aeris_platform_runtime::sleep_ms(50).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn persistence() -> (WorkspaceLayoutPersistence, Receiver<()>) {
        let (wake, receiver) = mpsc::sync_channel(1);
        (
            WorkspaceLayoutPersistence {
                data_root: std::path::PathBuf::new(),
                latest: Arc::new(Mutex::new(None)),
                wake,
                result: Arc::new(Mutex::new(None)),
                durability: Arc::new((Mutex::new(None), std::sync::Condvar::new())),
                latest_requested_generation: Arc::new(AtomicU64::new(1)),
                workspace_revision: Rc::new(Cell::new(1)),
                layout_generation: Rc::new(Cell::new(1)),
                pending: Rc::new(Cell::new(false)),
                error: Rc::new(RefCell::new(None)),
            },
            receiver,
        )
    }

    #[test]
    fn superseded_save_results_cannot_clear_pending_or_publish_an_error() {
        for result in [
            Ok(WorkspaceState {
                workspace_revision: 2,
                layout_generation: 2,
                ..WorkspaceState::default()
            }),
            Err("old save failed".to_string()),
        ] {
            let (state, _receiver) = persistence();
            state.request(1, vec![]).expect("first request");
            state.request(2, vec![]).expect("coalesced replacement");
            *state.result.lock().expect("result") = Some(WorkspaceLayoutCompletion {
                request_generation: 2,
                result,
            });
            assert!(!state.poll());
            assert!(state.pending.get());
            assert_eq!(state.layout_generation.get(), 3);
            assert_eq!(state.workspace_revision.get(), 1);
            assert_eq!(state.error(), None);
            assert_eq!(
                state
                    .latest
                    .lock()
                    .expect("latest")
                    .as_ref()
                    .expect("request")
                    .active_workspace_id,
                2
            );
        }
    }

    #[test]
    fn current_save_result_finishes_pending_and_preserves_concrete_error() {
        let (state, _receiver) = persistence();
        state.request(1, vec![]).expect("request");
        *state.result.lock().expect("result") = Some(WorkspaceLayoutCompletion {
            request_generation: 2,
            result: Err("layout storage is unavailable".to_string()),
        });
        assert!(state.poll());
        assert!(!state.pending.get());
        assert_eq!(
            state.error().as_deref(),
            Some("layout storage is unavailable")
        );
        state.request(1, vec![]).expect("retry");
        assert_eq!(state.error(), None);
    }

    #[test]
    fn coalesced_request_keeps_chart_settings_templates_with_the_layout() {
        let (state, _receiver) = persistence();
        let template = WorkspaceChartSettingsTemplateState {
            name: "Scalping".to_string(),
            appearance: None,
            crosshair_mode: 1,
            time_zone: "Etc/UTC".to_string(),
            show_order_management_lines: Some(true),
            show_execution_marks: Some(false),
            legend: None,
        };

        let watchlist_entry = WorkspaceWatchlistEntryState {
            instrument: local_state::fixture_workspace().watchlist_entries[0]
                .instrument
                .clone(),
            flag_color: "#335CFF".to_string(),
        };
        let drawing_template = WorkspaceDrawingTemplateState {
            kind: "trend_line".to_string(),
            name: "Orange".to_string(),
            template_json: r#"{"name":"Orange","kind":"trend_line","options":{}}"#.to_string(),
        };
        state
            .request_with_chart_settings(WorkspaceSaveContent {
                active_workspace_id: 7,
                workspace_tabs: vec![],
                chart_settings_templates: vec![template.clone()],
                watchlist_entries: vec![watchlist_entry.clone()],
                drawing_templates: vec![drawing_template.clone()],
                drawing_tool_defaults: Vec::new(),
                saved_layouts: local_state::default_workspace()
                    .saved_layouts
                    .into_iter()
                    .map(Arc::new)
                    .collect(),
                chart_chrome: aeris_contracts::WorkspaceChromeState::default(),
                screener_scans: Vec::new(),
                indicator_templates: Vec::new(),
                market_recording: None,
            })
            .expect("request");

        let latest = state.latest.lock().expect("latest");
        let request = latest.as_ref().expect("request remains coalesced");
        assert_eq!(request.chart_settings_templates, vec![template]);
        assert_eq!(request.watchlist_entries, vec![watchlist_entry]);
        assert_eq!(request.drawing_templates, vec![drawing_template]);
        assert_eq!(request.saved_layouts.len(), 1);
    }

    #[test]
    fn shutdown_wait_observes_latest_active_workspace_durability_without_stealing_ui_result() {
        let (state, _receiver) = persistence();
        state.request(42, vec![]).expect("request");
        *state.durability.0.lock().expect("durability") = Some(WorkspaceLayoutDurability {
            request_generation: 2,
            result: Ok(()),
        });
        *state.result.lock().expect("result") = Some(WorkspaceLayoutCompletion {
            request_generation: 2,
            result: Ok(WorkspaceState {
                workspace_revision: 2,
                layout_generation: 2,
                active_workspace_id: 42,
                ..WorkspaceState::default()
            }),
        });

        assert_eq!(
            state
                .shutdown_wait()
                .wait(Duration::from_millis(20))
                .expect("latest layout reaches durability"),
            2
        );
        assert!(
            state.result.lock().expect("result").is_some(),
            "shutdown durability observation must not consume the UI completion"
        );
    }

    #[test]
    fn shutdown_wait_surfaces_current_persistence_failure() {
        let (state, _receiver) = persistence();
        state.request(7, vec![]).expect("request");
        *state.durability.0.lock().expect("durability") = Some(WorkspaceLayoutDurability {
            request_generation: 2,
            result: Err("disk write failed".to_string()),
        });

        assert_eq!(
            state.shutdown_wait().wait(Duration::from_millis(20)),
            Err("disk write failed".to_string())
        );
    }

    #[test]
    fn shutdown_wait_is_captured_without_waiting_on_the_ui_owner() {
        let (state, _receiver) = persistence();
        state.request(7, vec![]).expect("request");

        assert!(matches!(
            state.shutdown_wait().state,
            WorkspaceLayoutShutdownWaitState::Pending {
                expected_generation: 2,
                ..
            }
        ));
        assert!(state.pending.get());
    }

    #[test]
    fn shutdown_wait_rejects_a_newer_layout_request_before_commit() {
        let (state, _receiver) = persistence();
        state.request(7, vec![]).expect("first request");
        let wait = state.shutdown_wait();
        state.request(8, vec![]).expect("newer request");
        *state.durability.0.lock().expect("durability") = Some(WorkspaceLayoutDurability {
            request_generation: 2,
            result: Ok(()),
        });

        assert_eq!(
            wait.wait(Duration::from_millis(20)),
            Err("workspace layout changed after shutdown persistence was claimed".to_string())
        );
    }

    #[test]
    fn settled_shutdown_wait_returns_generation_for_post_wait_revalidation() {
        let (state, _receiver) = persistence();
        let generation = state
            .shutdown_wait()
            .wait(Duration::ZERO)
            .expect("settled persistence is immediately durable");
        assert_eq!(generation, 1);
        assert!(state.shutdown_generation_is_current(generation));

        state.request(8, vec![]).expect("newer request");
        assert!(!state.shutdown_generation_is_current(generation));
    }

    #[test]
    fn a_request_while_the_writer_wake_is_full_is_coalesced_not_refused() {
        let (state, receiver) = persistence();
        state.request(1, vec![]).expect("first request");
        state
            .request(2, vec![])
            .expect("a full wake slot coalesces the newer layout");
        assert!(receiver.try_recv().is_ok());
        assert!(
            receiver.try_recv().is_err(),
            "one wake hands the writer the newest layout"
        );
        assert_eq!(
            state
                .latest
                .lock()
                .expect("latest")
                .as_ref()
                .map(|request| request.active_workspace_id),
            Some(2)
        );
        assert!(state.pending.get());
        assert_eq!(state.error(), None);
    }

    #[test]
    fn disconnected_persistence_worker_cannot_leave_a_false_pending_success() {
        let (state, receiver) = persistence();
        drop(receiver);

        assert!(state.request(7, vec![]).is_err());
        assert!(!state.pending.get());
        assert!(state.latest.lock().expect("latest").is_none());
        assert!(state.shutdown_wait().wait(Duration::ZERO).is_err());
    }

    #[test]
    fn exhausted_generation_does_not_enqueue_or_overwrite_pending_layout() {
        let (state, receiver) = persistence();
        state.layout_generation.set(u64::MAX);
        assert!(state.request(1, vec![]).is_err());
        assert!(state.latest.lock().expect("latest").is_none());
        assert!(receiver.try_recv().is_err());
        assert_eq!(
            state.error().as_deref(),
            Some("workspace layout generation is exhausted")
        );
        assert!(!state.shutdown_generation_is_current(1));
    }

    fn temporary_workspace_root(label: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "aeris-workspace-persistence-{label}-{}-{}",
            std::process::id(),
            web_time::SystemTime::now()
                .duration_since(web_time::UNIX_EPOCH)
                .map_or(0, |duration| duration.as_nanos())
        ))
    }

    fn oversold_scan() -> aeris_contracts::WorkspaceScreenerScanState {
        aeris_contracts::WorkspaceScreenerScanState {
            name: "Oversold".to_string(),
            interval: "4h".to_string(),
            match_mode: aeris_contracts::WorkspaceScanMatchMode::All as i32,
            universe_limit: 200,
            conditions: vec![aeris_contracts::WorkspaceScanConditionState {
                left: Some(aeris_contracts::WorkspaceScanOperandState {
                    kind: aeris_contracts::WorkspaceScanOperandKind::Study as i32,
                    study: "ema".to_string(),
                    study_parameters: vec![aeris_contracts::WorkspaceScanStudyParameterState {
                        name: "period".to_string(),
                        units: 14,
                        scale: 0,
                    }],
                    study_output: "value".to_string(),
                    ..aeris_contracts::WorkspaceScanOperandState::default()
                }),
                comparison: aeris_contracts::WorkspaceScanComparison::Below as i32,
                right: Some(aeris_contracts::WorkspaceScanOperandState {
                    kind: aeris_contracts::WorkspaceScanOperandKind::Number as i32,
                    number_units: 30,
                    ..aeris_contracts::WorkspaceScanOperandState::default()
                }),
                upper: None,
            }],
        }
    }

    fn volume_template() -> aeris_contracts::WorkspaceIndicatorTemplateState {
        aeris_contracts::WorkspaceIndicatorTemplateState {
            name: "Scalping".to_string(),
            indicators: vec![WorkspaceChartIndicatorState {
                kind: "volume".to_string(),
                visible: true,
                volume: None,
                session_profile: None,
            }],
            favorite: true,
            ..aeris_contracts::WorkspaceIndicatorTemplateState::default()
        }
    }

    #[test]
    fn chrome_and_saved_scans_save_through_the_one_workspace_writer() {
        let root = temporary_workspace_root("chrome-writer");
        let owner = aeris_desktop::chart_chrome::DesktopPersistence::new(root.clone());
        let writer = WorkspaceLayoutPersistence::new(
            local_state::default_workspace(),
            &owner,
            Arc::new(|| {}),
        )
        .expect("workspace writer starts");
        let chrome = aeris_desktop::chart_chrome::ChartChromePreferences {
            chart_type: aeris_chart_integration::ChartType::Line,
            ..aeris_desktop::chart_chrome::ChartChromePreferences::default()
        }
        .to_workspace_chrome();
        let scan = oversold_scan();

        let indicator_template = volume_template();
        let market_recording = aeris_contracts::WorkspaceMarketRecordingState {
            instruments: vec![aeris_contracts::WorkspaceRecordedInstrumentState {
                provider: "provider-a".to_string(),
                instrument_id: "instrument-1".to_string(),
                display_symbol: "ABC".to_string(),
            }],
            capacity_bytes: aeris_market_runtime::DEFAULT_RECORDING_CAPACITY_BYTES,
        };
        let drawing_tool_default = WorkspaceDrawingToolDefaultState {
            kind: "trend_line".to_string(),
            options_json: r#"{"width":1.0}"#.to_string(),
        };
        writer
            .request_with_chart_settings(WorkspaceSaveContent {
                active_workspace_id: 1,
                workspace_tabs: local_state::default_workspace().workspace_tabs,
                chart_settings_templates: Vec::new(),
                watchlist_entries: Vec::new(),
                drawing_templates: Vec::new(),
                drawing_tool_defaults: vec![drawing_tool_default.clone()],
                saved_layouts: Vec::new(),
                chart_chrome: chrome.clone(),
                screener_scans: vec![scan.clone()],
                indicator_templates: vec![indicator_template.clone()],
                market_recording: Some(market_recording.clone()),
            })
            .expect("a chrome change requests a workspace save");
        let generation = writer
            .shutdown_wait()
            .wait(Duration::from_secs(10))
            .expect("the one writer drains the save before shutdown");
        assert!(writer.shutdown_generation_is_current(generation));

        let saved = local_state::load_workspace(&owner.workspace_path());
        assert_eq!(local_state::load_workspace(&owner.workspace_path()), saved);
        assert_eq!(
            saved.chart_chrome,
            Some(chrome),
            "chrome preferences persist inside the workspace document"
        );
        assert_eq!(saved.screener_scans, vec![scan]);
        assert_eq!(saved.indicator_templates, vec![indicator_template]);
        assert_eq!(saved.market_recording, Some(market_recording));
        assert_eq!(saved.drawing_tool_defaults, vec![drawing_tool_default]);
        std::fs::remove_dir_all(&root).expect("fixture root removed");
    }

    #[test]
    fn a_save_never_reads_the_document_back_from_the_file() {
        let root = temporary_workspace_root("writer-owned-document");
        let owner = aeris_desktop::chart_chrome::DesktopPersistence::new(root.clone());
        let mut seed = local_state::default_workspace();
        // Legacy sections no request carries stay under the writer's ownership.
        seed.provider = "seeded-provider".to_string();
        seed.market = "SEEDED".to_string();
        let seed_revision = seed.workspace_revision;
        let writer = WorkspaceLayoutPersistence::new(seed, &owner, Arc::new(|| {}))
            .expect("workspace writer starts");

        writer
            .request(1, local_state::default_workspace().workspace_tabs)
            .expect("first save requests");
        writer
            .shutdown_wait()
            .wait(Duration::from_secs(10))
            .expect("first save drains");

        // The file changing underneath the writer (here: unusable bytes) must not feed the
        // next save; the writer's in-memory document is authoritative.
        std::fs::write(owner.workspace_path(), b"no-longer-a-workspace")
            .expect("on-disk replacement writes");
        writer
            .request(1, local_state::default_workspace().workspace_tabs)
            .expect("second save requests");
        writer
            .shutdown_wait()
            .wait(Duration::from_secs(10))
            .expect("second save drains from the owned document");

        let saved = local_state::load_workspace(&owner.workspace_path());
        assert_eq!(saved.provider, "seeded-provider");
        assert_eq!(saved.market, "SEEDED");
        assert_eq!(
            saved.workspace_revision,
            seed_revision + 2,
            "revisions advance on the owned document, not on a re-read file"
        );
        std::fs::remove_dir_all(&root).expect("fixture root removed");
    }

    #[test]
    fn a_newer_request_wakes_a_pending_shutdown_wait_through_the_condvar() {
        let (state, _receiver) = persistence();
        state.request(7, vec![]).expect("first request");
        let wait = state.shutdown_wait();
        let latest_requested = Arc::clone(&state.latest_requested_generation);
        let durability = Arc::clone(&state.durability);
        let waker = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            latest_requested.store(3, std::sync::atomic::Ordering::Release);
            let (_, published) = &*durability;
            published.notify_all();
        });

        let started = Instant::now();
        assert_eq!(
            wait.wait(Duration::from_secs(30)),
            Err("workspace layout changed after shutdown persistence was claimed".to_string())
        );
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "the condvar wakes the wait instead of letting it time out"
        );
        waker.join().expect("waker completes");
    }
}
