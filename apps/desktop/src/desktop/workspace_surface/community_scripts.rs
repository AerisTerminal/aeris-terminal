//! Cloud / Community script installation, Rust toolchain gating, and safe in-place upgrades.

use super::{CloudToolchainInstallState, CloudToolchainPrompt, PendingCloudScriptAction};
use crate::desktop::{
    Context, Duration, PaneNoticeEvent, StudyInstanceId, WorkspaceSurface, notification_center,
    study_editor_store,
};
use aeris_chart_integration::ChartStudyUpdateBadge;
use aeris_observability::diagnostic;
use aeris_study_sdk::toolchain::StudyDevPackStatus;

struct BuiltScript {
    manifest: aeris_study_sdk::project::StudyProjectManifest,
    study: super::CachedUserWasmStudy,
}

enum ScriptBuildFailure {
    Toolchain(StudyDevPackStatus),
    Message(String),
}

enum ScriptNotice {
    Installed(String),
    Failed(String),
}

enum ScriptTarget {
    Install(Box<aeris_account_runtime::CloudScriptSummary>),
    Upgrade {
        id: StudyInstanceId,
        identifier: String,
        installed: u32,
    },
}

struct ScriptBuild {
    script_id: String,
    version: u32,
    private: bool,
    target: ScriptTarget,
}

impl ScriptBuild {
    fn run(
        &self,
        client: &aeris_account_runtime::CommunityScriptsClient,
        root: &std::path::Path,
    ) -> Result<Box<BuiltScript>, ScriptBuildFailure> {
        use ScriptBuildFailure::Message;
        let status = study_editor_store::probe_study_dev_pack();
        if !matches!(status, StudyDevPackStatus::Ready { .. }) {
            return Err(ScriptBuildFailure::Toolchain(status));
        }
        let bundle = client
            .fetch_version(&self.script_id, self.version, self.private)
            .map_err(|error| Message(error.to_string()))?;
        if bundle.sdk_compatibility_epoch > aeris_study_sdk::STUDY_SDK_COMPATIBILITY_EPOCH {
            return Err(Message(format!(
                "`{}` v{} requires a newer Aeris Terminal release (SDK epoch {}).",
                bundle.name, bundle.version, bundle.sdk_compatibility_epoch
            )));
        }
        let store = study_editor_store::StudyProjectStore::new(root);
        let artifact = study_editor_store::compile_study_source_to_wasm_with_store(
            &bundle.source,
            Some(&store),
        )
        .map_err(|diags| {
            Message(match &self.target {
                ScriptTarget::Upgrade { installed, .. } => format!(
                    "Update v{} failed local compilation ({} diagnostic(s)); kept v{} running.",
                    bundle.version,
                    diags.len(),
                    installed
                ),
                ScriptTarget::Install(_) => format!(
                    "Local compilation failed for `{}` ({} diagnostic(s)).",
                    bundle.name,
                    diags.len()
                ),
            })
        })?;
        let target = match &self.target {
            ScriptTarget::Upgrade { identifier, .. } => Some(identifier.as_str()),
            ScriptTarget::Install(_) => None,
        };
        let project = store
            .save_cloud_bundle(target, &bundle, Some(&artifact))
            .map_err(Message)?;
        Ok(Box::new(BuiltScript {
            manifest: project.manifest,
            study: super::CachedUserWasmStudy {
                spec: study_editor_store::parse_study_source_spec(&bundle.source, &bundle.name),
                compiled: artifact.compiled,
                telemetry_sink: None,
            },
        }))
    }
}

impl WorkspaceSurface {
    /// Fetches public community scripts off the GPUI thread, plus refreshes installed cloud
    /// script update badges. The user's own published scripts are listed by the Study Editor.
    pub(in crate::desktop) fn refresh_community_scripts(&mut self, cx: &mut Context<Self>) {
        if self.scripts.loading {
            return;
        }
        let client = self.lifecycle.community_scripts().clone();
        let data_root = aeris_platform_runtime::active_data_root()
            .ok()
            .map(|r| r.path().to_path_buf());
        self.scripts.loading = true;
        self.scripts.error = None;
        cx.notify();

        cx.spawn(async move |surface, cx| {
            let outcome = cx
                .background_executor()
                .spawn(async move {
                    let public_res = client.list_public("", None, 50);
                    if let Some(root_path) = data_root {
                        let store = study_editor_store::StudyProjectStore::new(&root_path);
                        let installed = store.list_installed_cloud_versions();
                        if !installed.is_empty() {
                            let items: Vec<_> =
                                installed.into_iter().map(|(_, item)| item).collect();
                            // The returned pairs refresh chart badges; this pass only
                            // records the newer versions for the catalog it loads.
                            match client.check_updates(&items) {
                                Ok(updates) => {
                                    store.record_available_updates(&updates);
                                }
                                Err(error) => diagnostic!(
                                    "Aeris could not check cloud scripts for updates: {error}"
                                ),
                            }
                        }
                    }
                    public_res
                })
                .await;

            drop(surface.update(cx, |app, app_cx| {
                app.scripts.loading = false;
                match outcome {
                    Ok(public) => {
                        app.scripts.community = public;
                        app.scripts.error = None;
                    }
                    Err(error) => {
                        app.scripts.error = Some(error.to_string());
                    }
                }
                app.refresh_user_scripts_cache(app_cx);
                app_cx.notify();
            }));
        })
        .detach();
    }

    /// Synchronizes the green legend update button on every active cloud-backed study on the chart.
    pub(in crate::desktop) fn sync_cloud_study_update_badges(&mut self, cx: &mut Context<Self>) {
        let Some(chart) = self.chart.clone() else {
            return;
        };
        let by_id: std::collections::HashMap<_, _> = self
            .scripts
            .local
            .iter()
            .filter_map(|manifest| Some((manifest.identifier.as_str(), manifest.cloud.as_ref()?)))
            .collect();
        chart.update(cx, |chart, chart_cx| {
            let mut changed = false;
            for active in self.studies.active() {
                let identifier = active.persisted.identifier.as_str();
                if identifier.starts_with("builtin.") {
                    continue;
                }
                let study_id = active.study_id;
                let badge = by_id.get(identifier).and_then(|origin| {
                    let latest = origin.latest_known_version?;
                    if latest > origin.installed_version {
                        let currently_updating =
                            self.scripts.installing.as_ref() == Some(&origin.cloud_id);
                        Some(ChartStudyUpdateBadge {
                            installed_version: origin.installed_version,
                            latest_version: latest,
                            publisher_name: origin.publisher_name.clone(),
                            updating: currently_updating,
                        })
                    } else {
                        None
                    }
                });
                changed |= chart.set_study_update_badge(study_id.get(), badge);
            }
            if changed {
                chart_cx.notify();
            }
        });
    }

    /// Downloads, verifies, compiles locally, and attaches a cloud/community script.
    /// If the local Rust/`wasm32-unknown-unknown` toolchain is missing, surfaces an actionable
    /// warning with a one-click installer instead of failing silently.
    pub(in crate::desktop) fn install_cloud_script(
        &mut self,
        summary: aeris_account_runtime::CloudScriptSummary,
        cx: &mut Context<Self>,
    ) {
        let build = ScriptBuild {
            script_id: summary.script_id.clone(),
            version: summary.latest_version.max(1),
            private: summary.visibility.eq_ignore_ascii_case("private"),
            target: ScriptTarget::Install(Box::new(summary)),
        };
        self.start_script_build(build, cx);
    }

    /// Safely upgrades an active cloud-backed study on this chart when the user clicks the green
    /// update button in the indicator legend. If download or compilation fails, the previous
    /// version stays running untouched on the chart.
    pub(in crate::desktop) fn upgrade_cloud_study(
        &mut self,
        study_id: StudyInstanceId,
        cx: &mut Context<Self>,
    ) {
        let Some(active) = self.studies.active_study(study_id) else {
            return;
        };
        let identifier = &active.persisted.identifier;
        let Some(cloud) = self
            .scripts
            .local
            .iter()
            .find(|manifest| &manifest.identifier == identifier)
            .and_then(|manifest| manifest.cloud.as_ref())
        else {
            return;
        };
        let Some(version) = cloud
            .latest_known_version
            .filter(|version| *version > cloud.installed_version)
        else {
            return;
        };
        let build = ScriptBuild {
            script_id: cloud.cloud_id.clone(),
            version,
            private: cloud.visibility == aeris_study_sdk::CloudStudyVisibility::Private,
            target: ScriptTarget::Upgrade {
                id: study_id,
                identifier: identifier.clone(),
                installed: cloud.installed_version,
            },
        };
        self.start_script_build(build, cx);
    }

    fn start_script_build(&mut self, build: ScriptBuild, cx: &mut Context<Self>) {
        if let Some(current) = &self.scripts.installing {
            if *current != build.script_id {
                Self::script_notice(
                    matches!(build.target, ScriptTarget::Upgrade { .. }),
                    ScriptNotice::Failed("Wait for the current script build to finish.".into()),
                    cx,
                );
            }
            return;
        }
        let Ok(root) = aeris_platform_runtime::active_data_root() else {
            return;
        };
        let client = self.lifecycle.community_scripts().clone();
        self.scripts.installing = Some(build.script_id.clone());
        if matches!(build.target, ScriptTarget::Install(_)) {
            self.scripts.toolchain_prompt = None;
        }
        self.sync_cloud_study_update_badges(cx);
        cx.notify();
        cx.spawn(async move |surface, cx| {
            let (build, result) = cx
                .background_executor()
                .spawn(async move {
                    let result = build.run(&client, root.path());
                    (build, result)
                })
                .await;
            drop(surface.update(cx, |app, cx| {
                app.scripts.installing = None;
                app.finish_script_build(build, result, cx);
                cx.notify();
            }));
        })
        .detach();
    }

    fn finish_script_build(
        &mut self,
        build: ScriptBuild,
        result: Result<Box<BuiltScript>, ScriptBuildFailure>,
        cx: &mut Context<Self>,
    ) {
        if let Ok(output) = &result
            && let Some(existing) = self
                .scripts
                .local
                .iter_mut()
                .find(|m| m.identifier == output.manifest.identifier)
        {
            existing.clone_from(&output.manifest);
        }
        self.sync_cloud_study_update_badges(cx);
        let upgrade = matches!(build.target, ScriptTarget::Upgrade { .. });
        let (script_name, action) = match build.target {
            ScriptTarget::Install(summary) => (
                summary.name.clone(),
                PendingCloudScriptAction::Install(summary),
            ),
            ScriptTarget::Upgrade { id, identifier, .. } => {
                if self
                    .studies
                    .active_study(id)
                    .is_none_or(|active| active.persisted.identifier != identifier)
                {
                    if result.is_ok() {
                        self.refresh_user_scripts_cache(cx);
                    }
                    return;
                }

                let name = self
                    .scripts
                    .local
                    .iter()
                    .find(|m| m.identifier == identifier)
                    .map_or(identifier, |m| m.name.clone());
                (name, PendingCloudScriptAction::Upgrade(id))
            }
        };
        match result {
            Err(ScriptBuildFailure::Toolchain(status)) => {
                self.scripts.toolchain_prompt = Some(CloudToolchainPrompt {
                    script_name,
                    status,
                    action,
                    install_state: CloudToolchainInstallState::Ready,
                });
                Self::post_indicator_failure(
                    "cloud_script_toolchain",
                    "Rust toolchain required",
                    if upgrade {
                        "Install the local Rust toolchain to compile this script update."
                    } else {
                        "Install the local Rust toolchain to compile and run community scripts."
                    },
                    cx,
                );
            }
            Err(ScriptBuildFailure::Message(error)) => {
                Self::script_notice(upgrade, ScriptNotice::Failed(error), cx);
            }
            Ok(output) => self.attach_cloud_script(*output, build.version, upgrade, cx),
        }
    }

    fn attach_cloud_script(
        &mut self,
        built: BuiltScript,
        version: u32,
        upgrade: bool,
        cx: &mut Context<Self>,
    ) {
        let BuiltScript { manifest, study } = built;
        Self::clear_indicator_failure("cloud_script_toolchain", cx);
        let result = self.try_attach_compiled_wasm_study_to_chart(
            &manifest.identifier,
            manifest.implementation_revision,
            study,
            cx,
        );
        self.refresh_user_scripts_cache(cx);
        Self::script_notice(
            upgrade,
            result.map_or_else(ScriptNotice::Failed, |_| {
                let publisher = manifest
                    .cloud
                    .as_ref()
                    .map_or("Community", |c| c.publisher_name.as_str());
                let installed = manifest
                    .cloud
                    .as_ref()
                    .map_or(version, |c| c.installed_version);
                let name = manifest.name;
                ScriptNotice::Installed(if upgrade {
                    format!("Updated {name} to v{installed} (by {publisher}).")
                } else {
                    format!("{name} v{installed} (by {publisher}) compiled locally.")
                })
            }),
            cx,
        );
    }

    fn script_notice(upgrade: bool, result: ScriptNotice, cx: &mut Context<Self>) {
        use notification_center::{NoticeSeverity, NoticeTone};
        let (severity, tone, title, detail, seconds) = match result {
            ScriptNotice::Installed(detail) => (
                NoticeSeverity::Info,
                NoticeTone::Positive,
                if upgrade {
                    "Indicator updated"
                } else {
                    "Community indicator added"
                },
                detail,
                4,
            ),
            ScriptNotice::Failed(detail) => (
                NoticeSeverity::Error,
                NoticeTone::Loss,
                if upgrade {
                    "Indicator update failed"
                } else {
                    "Community script failed"
                },
                detail,
                6,
            ),
        };
        let scope = cx.entity_id().as_u64();
        cx.emit(PaneNoticeEvent::Post(notification_center::UserNotice {
            key: notification_center::NoticeKey {
                scope,
                kind: if upgrade {
                    "cloud_script_upgrade"
                } else {
                    "cloud_script_install"
                },
            },
            severity,
            tone,
            title,
            detail,
            source: notification_center::NoticeSource::Pane(scope),
            action: None,
            lifetime: notification_center::NoticeLifetime::Timed(Duration::from_secs(seconds)),
        }));
    }

    /// Runs the one-click minimal Rust / `wasm32-unknown-unknown` installer from the cloud script
    /// warning banner and automatically resumes the pending install or update when finished.
    pub(in crate::desktop) fn install_rust_toolchain_for_cloud_script(
        &mut self,
        cx: &mut Context<Self>,
    ) {
        let Some(prompt) = self.scripts.toolchain_prompt.as_mut() else {
            return;
        };
        if matches!(prompt.install_state, CloudToolchainInstallState::Installing) {
            return;
        }
        let is_full_install = matches!(
            prompt.status,
            aeris_study_sdk::toolchain::StudyDevPackStatus::Unavailable
        );
        let action = prompt.action.clone();
        prompt.install_state = CloudToolchainInstallState::Installing;
        cx.notify();

        cx.spawn(async move |surface, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    if is_full_install {
                        study_editor_store::install_rust_dev_pack()
                    } else {
                        study_editor_store::install_wasm_sandbox_target()
                    }
                })
                .await;

            drop(surface.update(cx, |app, app_cx| {
                match result {
                    Ok(aeris_study_sdk::toolchain::StudyDevPackStatus::Ready { .. }) => {
                        app.scripts.toolchain_prompt = None;
                        Self::clear_indicator_failure("cloud_script_toolchain", app_cx);
                        match action {
                            PendingCloudScriptAction::Install(summary) => {
                                app.install_cloud_script(*summary, app_cx);
                            }
                            PendingCloudScriptAction::Upgrade(study_id) => {
                                app.upgrade_cloud_study(study_id, app_cx);
                            }
                        }
                    }
                    Ok(status) => {
                        if let Some(prompt) = app.scripts.toolchain_prompt.as_mut() {
                            prompt.status = status;
                            prompt.install_state = CloudToolchainInstallState::Failed(
                                "Rust installed, but `wasm32-unknown-unknown` was not detected yet. Try again."
                                    .to_string(),
                            );
                        }
                    }
                    Err(err) => {
                        if let Some(prompt) = app.scripts.toolchain_prompt.as_mut() {
                            prompt.install_state = CloudToolchainInstallState::Failed(err);
                        }
                    }
                }
                app_cx.notify();
            }));
        })
        .detach();
    }

    pub(in crate::desktop) fn dismiss_cloud_toolchain_prompt(&mut self, cx: &mut Context<Self>) {
        if self.scripts.toolchain_prompt.take().is_some() {
            cx.notify();
        }
    }
}
