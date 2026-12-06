//! Cloud / Community script installation, Rust toolchain gating, and safe in-place upgrades.

use super::{CloudToolchainInstallState, CloudToolchainPrompt, PendingCloudScriptAction};
use crate::desktop::{
    Context, Duration, PaneNoticeEvent, StudyInstanceId, WorkspaceSurface, notification_center,
    study_editor_store,
};
use aeris_observability::diagnostic;

impl WorkspaceSurface {
    /// Fetches public community scripts off the GPUI thread, plus refreshes installed cloud
    /// script update badges. The user's own published scripts are listed by the Study Editor.
    pub(in crate::desktop) fn refresh_community_scripts(&mut self, cx: &mut Context<Self>) {
        if self.community_scripts_loading {
            return;
        }
        let client = self.lifecycle.community_scripts().clone();
        let data_root = aeris_platform_runtime::active_data_root()
            .ok()
            .map(|r| r.path().to_path_buf());
        self.community_scripts_loading = true;
        self.community_scripts_error = None;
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
                app.community_scripts_loading = false;
                match outcome {
                    Ok(public) => {
                        app.cached_community_scripts = public;
                        app.community_scripts_error = None;
                    }
                    Err(error) => {
                        app.community_scripts_error = Some(error.to_string());
                    }
                }
                Self::refresh_user_scripts_cache(app_cx);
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
        let by_id: std::collections::HashMap<String, aeris_study_sdk::CloudStudyOrigin> = self
            .cached_user_scripts
            .iter()
            .filter_map(|manifest| {
                manifest
                    .cloud
                    .clone()
                    .map(|cloud| (manifest.identifier.clone(), cloud))
            })
            .collect();
        let active_studies: Vec<(StudyInstanceId, String)> = self
            .studies
            .active()
            .iter()
            .filter(|active| !active.persisted.identifier.starts_with("builtin."))
            .map(|active| (active.study_id, active.persisted.identifier.clone()))
            .collect();
        if active_studies.is_empty() {
            return;
        }
        let store = aeris_platform_runtime::active_data_root()
            .ok()
            .map(|r| study_editor_store::StudyProjectStore::new(r.path()));
        chart.update(cx, |chart, chart_cx| {
            let mut changed = false;
            for (study_id, identifier) in active_studies {
                let cloud = by_id.get(&identifier).cloned().or_else(|| {
                    store
                        .as_ref()
                        .and_then(|s| s.load_project_manifest(&identifier))
                        .and_then(|m| m.cloud)
                });
                let badge = cloud.and_then(|origin| {
                    let latest = origin.latest_known_version?;
                    if latest > origin.installed_version {
                        let currently_updating = chart
                            .study_update_badge(study_id.get())
                            .is_some_and(|existing| existing.updating);
                        Some(aeris_chart_integration::ChartStudyUpdateBadge {
                            installed_version: origin.installed_version,
                            latest_version: latest,
                            publisher_name: origin.publisher_name,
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
    #[allow(clippy::too_many_lines)]
    pub(in crate::desktop) fn install_cloud_script(
        &mut self,
        summary: aeris_account_runtime::CloudScriptSummary,
        cx: &mut Context<Self>,
    ) {
        if self.installing_cloud_script_id.is_some() {
            return;
        }
        let Ok(root) = aeris_platform_runtime::active_data_root() else {
            return;
        };
        let root_path = root.path().to_path_buf();
        let client = self.lifecycle.community_scripts().clone();
        let script_id = summary.script_id.clone();
        let script_name = summary.name.clone();
        let version = summary.latest_version.max(1);
        let is_private = summary.visibility.eq_ignore_ascii_case("private");
        self.installing_cloud_script_id = Some(script_id.clone());
        self.cloud_toolchain_prompt = None;
        cx.notify();

        cx.spawn(async move |surface, cx| {
            let outcome = cx
                .background_executor()
                .spawn(async move {
                    let toolchain = study_editor_store::probe_study_dev_pack();
                    if !matches!(
                        toolchain,
                        aeris_study_sdk::toolchain::StudyDevPackStatus::Ready { .. }
                    ) {
                        return Ok::<_, String>(Err(toolchain));
                    }
                    let bundle = client
                        .fetch_version(&script_id, version, is_private)
                        .map_err(|error| error.to_string())?;
                    if bundle.sdk_compatibility_epoch > aeris_study_sdk::STUDY_SDK_COMPATIBILITY_EPOCH
                    {
                        return Err(format!(
                            "`{}` v{} requires a newer Aeris Terminal release (SDK epoch {}).",
                            bundle.name, bundle.version, bundle.sdk_compatibility_epoch
                        ));
                    }
                    let store = study_editor_store::StudyProjectStore::new(&root_path);
                    let artifact = study_editor_store::compile_study_source_to_wasm_with_store(
                        &bundle.source,
                        Some(&store),
                    )
                    .map_err(|diags| {
                        format!(
                            "Local compilation failed for `{}` ({} diagnostic(s)).",
                            bundle.name,
                            diags.len()
                        )
                    })?;
                    let project = store.save_cloud_bundle(None, &bundle, Some(&artifact))?;
                    let spec =
                        study_editor_store::parse_study_source_spec(&bundle.source, &bundle.name);
                    Ok(Ok((project, Box::new(spec), artifact.compiled)))
                })
                .await;

            drop(surface.update(cx, |app, app_cx| {
                app.installing_cloud_script_id = None;
                match outcome {
                    Ok(Err(toolchain_status)) => {
                        app.cloud_toolchain_prompt = Some(CloudToolchainPrompt {
                            script_name: script_name.clone(),
                            status: toolchain_status,
                            action: PendingCloudScriptAction::Install(Box::new(summary)),
                            install_state: CloudToolchainInstallState::Ready,
                        });
                        Self::post_indicator_failure(
                            "cloud_script_toolchain",
                            "Rust toolchain required",
                            "Install the local Rust toolchain to compile and run community scripts.",
                            app_cx,
                        );
                    }
                    Ok(Ok((project, spec, compiled))) => {
                        Self::clear_indicator_failure("cloud_script_toolchain", app_cx);
                        let identifier = project.manifest.identifier.clone();
                        let revision = project.manifest.implementation_revision;
                        let name = project.manifest.name.clone();
                        let publisher = project
                            .manifest
                            .cloud
                            .as_ref()
                            .map_or("Community", |c| c.publisher_name.as_str())
                            .to_string();
                        let installed_ver = project
                            .manifest
                            .cloud
                            .as_ref()
                            .map_or(version, |c| c.installed_version);
                        drop(app.attach_compiled_wasm_study_to_chart(
                            &identifier,
                            revision,
                            &spec,
                            compiled,
                            None,
                            app_cx,
                        ));
                        Self::refresh_user_scripts_cache(app_cx);
                        app_cx.emit(PaneNoticeEvent::Post(notification_center::UserNotice {
                            key: notification_center::NoticeKey {
                                scope: app_cx.entity_id().as_u64(),
                                kind: "cloud_script_install",
                            },
                            severity: notification_center::NoticeSeverity::Info,
                            tone: notification_center::NoticeTone::Positive,
                            source: notification_center::NoticeSource::Pane(
                                app_cx.entity_id().as_u64(),
                            ),
                            title: "Community indicator added",
                            detail: format!(
                                "{name} v{installed_ver} (by {publisher}) compiled locally."
                            ),
                            action: None,
                            lifetime: notification_center::NoticeLifetime::Timed(
                                Duration::from_secs(4),
                            ),
                        }));
                    }
                    Err(err) => {
                        app_cx.emit(PaneNoticeEvent::Post(notification_center::UserNotice {
                            key: notification_center::NoticeKey {
                                scope: app_cx.entity_id().as_u64(),
                                kind: "cloud_script_install",
                            },
                            severity: notification_center::NoticeSeverity::Error,
                            tone: notification_center::NoticeTone::Loss,
                            source: notification_center::NoticeSource::Pane(
                                app_cx.entity_id().as_u64(),
                            ),
                            title: "Community script failed",
                            detail: err,
                            action: None,
                            lifetime: notification_center::NoticeLifetime::Timed(
                                Duration::from_secs(6),
                            ),
                        }));
                    }
                }
                app_cx.notify();
            }));
        })
        .detach();
    }

    /// Safely upgrades an active cloud-backed study on this chart when the user clicks the green
    /// update button in the indicator legend. If download or compilation fails, the previous
    /// version stays running untouched on the chart.
    #[allow(clippy::too_many_lines)]
    pub(in crate::desktop) fn upgrade_cloud_study(
        &mut self,
        study_id: StudyInstanceId,
        cx: &mut Context<Self>,
    ) {
        let Some(active) = self.studies.active_study(study_id).cloned() else {
            return;
        };
        let identifier = active.persisted.identifier.clone();
        let Ok(root) = aeris_platform_runtime::active_data_root() else {
            return;
        };
        let root_path = root.path().to_path_buf();
        let manifest = self
            .cached_user_scripts
            .iter()
            .find(|m| m.identifier == identifier)
            .cloned()
            .or_else(|| {
                study_editor_store::StudyProjectStore::new(&root_path)
                    .load_project_manifest(&identifier)
            });
        let Some(cloud) = manifest.as_ref().and_then(|m| m.cloud.clone()) else {
            return;
        };
        let Some(target_version) = cloud
            .latest_known_version
            .filter(|&v| v > cloud.installed_version)
        else {
            return;
        };
        let script_name = manifest
            .as_ref()
            .map_or_else(|| identifier.clone(), |m| m.name.clone());
        let is_private = cloud.visibility == aeris_study_sdk::CloudStudyVisibility::Private;
        let cloud_id = cloud.cloud_id.clone();
        let publisher_name = cloud.publisher_name.clone();
        let installed_version = cloud.installed_version;

        if let Some(chart) = &self.chart {
            chart.update(cx, |chart, chart_cx| {
                chart.set_study_update_badge(
                    study_id.get(),
                    Some(aeris_chart_integration::ChartStudyUpdateBadge {
                        installed_version,
                        latest_version: target_version,
                        publisher_name: publisher_name.clone(),
                        updating: true,
                    }),
                );
                chart_cx.notify();
            });
        }

        let client = self.lifecycle.community_scripts().clone();
        cx.spawn(async move |surface, cx| {
            let outcome = cx
                .background_executor()
                .spawn(async move {
                    let toolchain = study_editor_store::probe_study_dev_pack();
                    if !matches!(
                        toolchain,
                        aeris_study_sdk::toolchain::StudyDevPackStatus::Ready { .. }
                    ) {
                        return Ok::<_, String>(Err(toolchain));
                    }
                    let bundle = client
                        .fetch_version(&cloud_id, target_version, is_private)
                        .map_err(|error| error.to_string())?;
                    if bundle.sdk_compatibility_epoch > aeris_study_sdk::STUDY_SDK_COMPATIBILITY_EPOCH
                    {
                        return Err(format!(
                            "`{}` v{} requires a newer Aeris Terminal release.",
                            bundle.name, bundle.version
                        ));
                    }
                    let store = study_editor_store::StudyProjectStore::new(&root_path);
                    let artifact = study_editor_store::compile_study_source_to_wasm_with_store(
                        &bundle.source,
                        Some(&store),
                    )
                    .map_err(|diags| {
                        format!(
                            "Update v{} failed local compilation ({} diagnostic(s)); kept v{} running.",
                            bundle.version,
                            diags.len(),
                            installed_version
                        )
                    })?;
                    let project =
                        store.save_cloud_bundle(Some(&identifier), &bundle, Some(&artifact))?;
                    let spec =
                        study_editor_store::parse_study_source_spec(&bundle.source, &bundle.name);
                    Ok(Ok((project, Box::new(spec), artifact.compiled)))
                })
                .await;

            drop(surface.update(cx, |app, app_cx| {
                match outcome {
                    Ok(Err(toolchain_status)) => {
                        if let Some(chart) = &app.chart {
                            chart.update(app_cx, |chart, chart_cx| {
                                chart.set_study_update_badge(
                                    study_id.get(),
                                    Some(aeris_chart_integration::ChartStudyUpdateBadge {
                                        installed_version,
                                        latest_version: target_version,
                                        publisher_name: publisher_name.clone(),
                                        updating: false,
                                    }),
                                );
                                chart_cx.notify();
                            });
                        }
                        app.cloud_toolchain_prompt = Some(CloudToolchainPrompt {
                            script_name: script_name.clone(),
                            status: toolchain_status,
                            action: PendingCloudScriptAction::Upgrade(study_id),
                            install_state: CloudToolchainInstallState::Ready,
                        });
                        Self::post_indicator_failure(
                            "cloud_script_toolchain",
                            "Rust toolchain required",
                            "Install the local Rust toolchain to compile this script update.",
                            app_cx,
                        );
                    }
                    Ok(Ok((project, spec, compiled))) => {
                        let id = project.manifest.identifier.clone();
                        let rev = project.manifest.implementation_revision;
                        let name = project.manifest.name.clone();
                        drop(app.attach_compiled_wasm_study_to_chart(
                            &id,
                            rev,
                            &spec,
                            compiled,
                            None,
                            app_cx,
                        ));
                        if let Some(chart) = &app.chart {
                            chart.update(app_cx, |chart, chart_cx| {
                                chart.set_study_update_badge(study_id.get(), None);
                                chart_cx.notify();
                            });
                        }
                        Self::refresh_user_scripts_cache(app_cx);
                        app_cx.emit(PaneNoticeEvent::Post(notification_center::UserNotice {
                            key: notification_center::NoticeKey {
                                scope: app_cx.entity_id().as_u64(),
                                kind: "cloud_script_upgrade",
                            },
                            severity: notification_center::NoticeSeverity::Info,
                            tone: notification_center::NoticeTone::Positive,
                            source: notification_center::NoticeSource::Pane(
                                app_cx.entity_id().as_u64(),
                            ),
                            title: "Indicator updated",
                            detail: format!(
                                "Updated {name} to v{target_version} (by {publisher_name})."
                            ),
                            action: None,
                            lifetime: notification_center::NoticeLifetime::Timed(
                                Duration::from_secs(4),
                            ),
                        }));
                    }
                    Err(err) => {
                        if let Some(chart) = &app.chart {
                            chart.update(app_cx, |chart, chart_cx| {
                                chart.set_study_update_badge(
                                    study_id.get(),
                                    Some(aeris_chart_integration::ChartStudyUpdateBadge {
                                        installed_version,
                                        latest_version: target_version,
                                        publisher_name,
                                        updating: false,
                                    }),
                                );
                                chart_cx.notify();
                            });
                        }
                        app_cx.emit(PaneNoticeEvent::Post(notification_center::UserNotice {
                            key: notification_center::NoticeKey {
                                scope: app_cx.entity_id().as_u64(),
                                kind: "cloud_script_upgrade",
                            },
                            severity: notification_center::NoticeSeverity::Error,
                            tone: notification_center::NoticeTone::Loss,
                            source: notification_center::NoticeSource::Pane(
                                app_cx.entity_id().as_u64(),
                            ),
                            title: "Indicator update failed",
                            detail: err,
                            action: None,
                            lifetime: notification_center::NoticeLifetime::Timed(
                                Duration::from_secs(6),
                            ),
                        }));
                    }
                }
                app_cx.notify();
            }));
        })
        .detach();
    }

    /// Runs the one-click minimal Rust / `wasm32-unknown-unknown` installer from the cloud script
    /// warning banner and automatically resumes the pending install or update when finished.
    pub(in crate::desktop) fn install_rust_toolchain_for_cloud_script(
        &mut self,
        cx: &mut Context<Self>,
    ) {
        let Some(prompt) = self.cloud_toolchain_prompt.as_mut() else {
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
                        app.cloud_toolchain_prompt = None;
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
                        if let Some(prompt) = app.cloud_toolchain_prompt.as_mut() {
                            prompt.status = status;
                            prompt.install_state = CloudToolchainInstallState::Failed(
                                "Rust installed, but `wasm32-unknown-unknown` was not detected yet. Try again."
                                    .to_string(),
                            );
                        }
                    }
                    Err(err) => {
                        if let Some(prompt) = app.cloud_toolchain_prompt.as_mut() {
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
        if self.cloud_toolchain_prompt.take().is_some() {
            cx.notify();
        }
    }
}
