use crate::*;
use dbflux_app::{ExternalDriverDiagnostic, ExternalDriverStage};
use dbflux_core::observability::actions::CONNECTION_DISCONNECT;
use dbflux_core::secrecy::SecretString;
use dbflux_core::{DatabaseConnection, DbSchemaInfo, HookPhase, PrepareConnectError, TaskKind};
use dbflux_ui_base::hook_phase_runner::{DetachedHookScope, HookPhaseState, run_hook_phase};
use dbflux_ui_base::toast::PendingToast;
use dbflux_ui_base::user_error::{ErrorKind, UserFacingError, report_error};
use std::sync::Arc;

mod direct;

pub(crate) struct HeldDatabaseConnection {
    pub(crate) database: String,
    pub(crate) connection: DatabaseConnection,
    pub(crate) cached_schema: Option<DbSchemaInfo>,
    pub(crate) previous_active_database: Option<String>,
}

fn format_external_driver_stage_message(
    stage: &ExternalDriverStage,
    driver_id: &str,
    socket_id: &str,
    summary: &str,
) -> String {
    crate::labels::external_driver_unavailable_label(stage, driver_id, socket_id, summary)
}

pub(crate) fn format_connect_prepare_error(
    error: &PrepareConnectError,
    diagnostic: Option<&ExternalDriverDiagnostic>,
) -> String {
    match (error, diagnostic) {
        (
            PrepareConnectError::ExternalDriverUnavailable {
                driver_id,
                socket_id,
            },
            Some(diagnostic),
        ) => {
            let mut message = format_external_driver_stage_message(
                &diagnostic.stage,
                driver_id,
                socket_id,
                &diagnostic.summary,
            );

            if let Some(details) = diagnostic.details.as_deref()
                && !details.trim().is_empty()
            {
                message.push_str("\n\n");
                message.push_str(details);
            }

            message
        }
        _ => error.to_string(),
    }
}

pub(crate) fn connect_prepare_error_toast(
    error: &PrepareConnectError,
    diagnostic: Option<&ExternalDriverDiagnostic>,
) -> PendingToast {
    PendingToast {
        message: format_connect_prepare_error(error, diagnostic),
        is_error: true,
    }
}

pub(crate) fn try_close_held_database_connection(
    held_connection: &mut HeldDatabaseConnection,
) -> Result<(), String> {
    if let Err(error) = held_connection.connection.connection.cancel_active() {
        log::debug!(
            "Could not cancel active query before dropping database {}: {:?}",
            held_connection.database,
            error
        );
    }

    let Some(connection) = Arc::get_mut(&mut held_connection.connection.connection) else {
        return Err(format!(
            "Cannot drop database '{}' while DBFlux still has active references to its connection",
            held_connection.database
        ));
    };

    connection.close().map_err(|error| {
        format!(
            "Failed to release DBFlux connection for database '{}': {}",
            held_connection.database, error
        )
    })
}

pub(crate) fn retain_database_cache_entries<T>(
    entries: &mut HashMap<SchemaCacheKey, Vec<T>>,
    database: &str,
) -> HashMap<SchemaCacheKey, Vec<T>> {
    let existing = std::mem::take(entries);
    let (removed, kept): (Vec<_>, Vec<_>) = existing
        .into_iter()
        .partition(|(key, _)| key.database == database);

    *entries = kept.into_iter().collect();
    removed.into_iter().collect()
}

/// Waits for the connection teardown thread so post-disconnect hooks observe
/// a fully closed connection instead of racing the driver's cancel/close work
/// (e.g. the kill connection MySQL opens over the tunnel).
///
/// The wait is bounded so a wedged teardown cannot stall the disconnect task
/// forever; hitting the deadline returns a warning for the hook-warning toast.
/// Cancellation short-circuits the wait and defers to the hook phase runner's
/// own cancellation handling.
async fn wait_for_connection_teardown(
    teardown: std::thread::JoinHandle<Result<(), dbflux_core::DbError>>,
    cancel_token: &dbflux_core::CancelToken,
    cx: &gpui::AsyncApp,
) -> Option<String> {
    const TEARDOWN_DEADLINE: std::time::Duration = std::time::Duration::from_secs(30);

    let deadline = std::time::Instant::now() + TEARDOWN_DEADLINE;

    while !teardown.is_finished() {
        if cancel_token.is_cancelled() {
            return None;
        }

        if std::time::Instant::now() >= deadline {
            log::warn!(
                "Connection teardown still running after {}s; post-disconnect hooks proceed anyway",
                TEARDOWN_DEADLINE.as_secs()
            );
            return Some(format!(
                "connection teardown was still running after {}s; post-disconnect hooks may have run while the connection was closing",
                TEARDOWN_DEADLINE.as_secs()
            ));
        }

        cx.background_executor()
            .timer(std::time::Duration::from_millis(50))
            .await;
    }

    match teardown.join() {
        Ok(Ok(())) => None,
        Ok(Err(error)) => Some(format!("connection cleanup failed: {error}")),
        Err(_) => Some("connection teardown thread panicked".to_string()),
    }
}

impl Sidebar {
    pub fn connect_to_profile(&mut self, profile_id: Uuid, cx: &mut Context<Self>) {
        let (prompt, remembered_password) = {
            let state = self.app_state.read(cx);
            let idle = !state.connections().contains_key(&profile_id)
                && !state.is_task_target_claimed(&dbflux_core::TaskTarget::connection(profile_id));

            match state.remembered_connection_password(profile_id) {
                Some(password) => (None, Some(password)),
                None => (
                    idle.then(|| state.connection_password_prompt(profile_id))
                        .flatten(),
                    None,
                ),
            }
        };

        if let Some(prompt) = prompt {
            cx.emit(SidebarEvent::RequestConnectionPassword { prompt });
            return;
        }

        self.connect_to_profile_inner(profile_id, None, false, remembered_password, cx);
    }

    /// Connects every profile marked "Connect on startup" that is not
    /// connected and not already connecting.
    ///
    /// Each one goes through [`Self::connect_to_profile`], so tunnels, hooks,
    /// keyring secrets and connect errors behave as they do for a click.
    pub fn connect_profiles_on_startup(&mut self, cx: &mut Context<Self>) {
        let profile_ids: Vec<Uuid> = {
            let state = self.app_state.read(cx);
            state
                .profiles()
                .iter()
                .filter(|profile| profile.connect_on_startup)
                .map(|profile| profile.id)
                .filter(|profile_id| {
                    !state.connections().contains_key(profile_id)
                        && !state.is_task_target_claimed(&dbflux_core::TaskTarget::connection(
                            *profile_id,
                        ))
                })
                .collect()
        };

        let mut unsaved_password_names = Vec::new();
        for profile_id in profile_ids {
            if let Some(name) = self.connect_on_startup(profile_id, cx) {
                unsaved_password_names.push(name);
            }
        }

        if !unsaved_password_names.is_empty() {
            self.push_startup_toast(crate::labels::startup_needs_password_toast_label(
                &unsaved_password_names,
            ));
            self.refresh_tree(cx);
            cx.notify();
        }
    }

    /// Starts one startup connect, or returns the profile name when its
    /// password is not saved.
    ///
    /// The password prompt shows one profile at a time, so prompting for
    /// several at startup would drop all but the last without a trace. A
    /// recorded failure marks each one instead, and its Retry prompts.
    fn connect_on_startup(&mut self, profile_id: Uuid, cx: &mut Context<Self>) -> Option<String> {
        let prompt = self
            .app_state
            .read(cx)
            .connection_password_prompt(profile_id);

        if let Some(prompt) = prompt {
            let message = crate::labels::startup_needs_password_label(&prompt.profile_name);

            self.app_state.update(cx, |state, cx| {
                state.record_connect_failure(profile_id, message);
                cx.emit(AppStateChanged);
            });
            return Some(prompt.profile_name);
        }

        self.startup_connects.insert(profile_id);
        self.connect_to_profile(profile_id, cx);
        // The connect consumes the mark synchronously; drop it when it
        // returned before reaching that point.
        self.startup_connects.remove(&profile_id);
        None
    }

    /// Turns a connect refused for an unknown SSH host key into a request to
    /// confirm the key. Returns `false` (the caller shows the error) for any
    /// other error, and for a connect on startup: nobody is watching that
    /// one, so it keeps the refusal, whose text says how to connect once by
    /// hand to review the key.
    pub(crate) fn offer_host_key_trust(
        &mut self,
        profile_id: Uuid,
        error: &str,
        from_startup: bool,
        password: Option<SecretString>,
        cx: &mut Context<Self>,
    ) -> bool {
        if from_startup {
            return false;
        }
        let Some(key) = dbflux_ssh::unknown_host_key_in_error(error) else {
            return false;
        };
        let prompt = crate::HostKeyPrompt {
            profile_id,
            key,
            password,
        };
        let prompts = &mut self.host_key_prompts;
        match &mut prompts.current {
            // The same refusal again: only the password of the latest attempt
            // changes. A different key for that profile waits like any other,
            // so the shown prompt and its key never come apart.
            Some(current) if current.profile_id == profile_id && current.key == prompt.key => {
                current.password = prompt.password;
            }
            Some(_) => {
                // One prompt at a time: this one waits its turn instead of
                // being dropped, and keeps its own password for the retry.
                prompts
                    .queued
                    .retain(|queued| queued.profile_id != profile_id);
                prompts.queued.push_back(prompt);
            }
            None => self.show_host_key_prompt(prompt, cx),
        }
        true
    }

    fn show_host_key_prompt(&mut self, prompt: crate::HostKeyPrompt, cx: &mut Context<Self>) {
        cx.emit(SidebarEvent::RequestHostKeyTrust {
            profile_id: prompt.profile_id,
            key: prompt.key.clone(),
        });
        self.host_key_prompts.current = Some(prompt);
    }

    /// The host answered the shown prompt: `trusted` after its key was
    /// pinned. A trusted profile connects again with the password of its
    /// refused attempt. Queued refusals for the same host and key follow
    /// that answer; the next other one is shown.
    pub fn resolve_host_key_prompt(&mut self, trusted: bool, cx: &mut Context<Self>) {
        let Some(answered) = self.host_key_prompts.current.take() else {
            return;
        };
        let mut retries = Vec::new();
        if trusted {
            retries.push((answered.profile_id, answered.password));
        }
        while let Some(next) = self.host_key_prompts.queued.pop_front() {
            if !self.waits_for_host_key(next.profile_id, cx) {
                continue;
            }
            if next.key == answered.key {
                // Declined: the profile keeps its recorded connect failure.
                if trusted {
                    retries.push((next.profile_id, next.password));
                }
                continue;
            }
            if !next.key.is_pending() {
                // Settled elsewhere (trusted from the connection manager, or
                // dismissed): connecting again either connects or asks anew.
                retries.push((next.profile_id, next.password));
                continue;
            }
            self.show_host_key_prompt(next, cx);
            break;
        }
        let mut retried = std::collections::HashSet::new();
        for (profile_id, password) in retries {
            if retried.insert(profile_id) {
                self.connect_to_profile_inner(profile_id, None, false, password, cx);
            }
        }
    }

    /// A queued refusal is moot once its profile was deleted or is connected
    /// or connecting again.
    fn waits_for_host_key(&self, profile_id: Uuid, cx: &Context<Self>) -> bool {
        let state = self.app_state.read(cx);
        state
            .profiles()
            .iter()
            .any(|profile| profile.id == profile_id)
            && !state.connections().contains_key(&profile_id)
            && !state.is_task_target_claimed(&dbflux_core::TaskTarget::connection(profile_id))
    }

    /// Shows a startup notice without replacing one that has not been shown
    /// yet, so several profiles failing in the same frame are all named.
    pub(crate) fn push_startup_toast(&mut self, message: String) {
        match &mut self.pending_toast {
            Some(pending) if pending.is_error => {
                pending.message.push('\n');
                pending.message.push_str(&message);
            }
            _ => {
                self.pending_toast = Some(PendingToast {
                    message,
                    is_error: true,
                });
            }
        }
    }

    /// Disconnect a live session and reconnect once the connection has fully
    /// cleared. Used by the "Reconnect now" prompt that fires after the user
    /// edits a profile that is currently connected — the new settings only take
    /// effect on a fresh connect, but the target claim blocks a
    /// back-to-back call, so we wait for the disconnect to drain first.
    pub fn reconnect_profile_after_edit(&mut self, profile_id: Uuid, cx: &mut Context<Self>) {
        if !self
            .app_state
            .read(cx)
            .connections()
            .contains_key(&profile_id)
        {
            // Not connected — just connect.
            self.connect_to_profile(profile_id, cx);
            return;
        }

        self.disconnect_profile(profile_id, cx);

        let app_state = self.app_state.clone();
        let sidebar = cx.entity().clone();

        cx.spawn(async move |_this, cx| {
            // Poll until the connection has been removed from the live map
            // (capped at ~5s to avoid hanging if the disconnect stalls).
            for _ in 0..50 {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(100))
                    .await;

                let cleared = cx.update(|cx| {
                    let still_connected =
                        app_state.read(cx).connections().contains_key(&profile_id);
                    let still_pending = app_state
                        .read(cx)
                        .is_task_target_claimed(&dbflux_core::TaskTarget::connection(profile_id));
                    !still_connected && !still_pending
                });

                if cleared {
                    break;
                }
            }

            cx.update(|cx| {
                sidebar.update(cx, |sidebar, cx| {
                    sidebar.connect_to_profile(profile_id, cx);
                });
            });
        })
        .detach();
    }

    /// Connect with the password the user typed into the connect prompt.
    ///
    /// The password serves this connection's whole live session. With
    /// `remember`, it is also kept in memory until DBFlux exits, so later
    /// connects skip the prompt; it is never written to the keyring.
    pub fn connect_to_profile_with_password(
        &mut self,
        profile_id: Uuid,
        password: SecretString,
        remember: bool,
        cx: &mut Context<Self>,
    ) {
        if remember {
            self.app_state.update(cx, |state, _cx| {
                state.remember_connection_password(profile_id, password.clone());
            });
        }

        self.connect_to_profile_inner(profile_id, None, false, Some(password), cx);
    }

    /// Retry a connection with an explicit SSH passphrase supplied by the user via the modal.
    ///
    /// If this attempt also fails with a passphrase error, the modal will reopen showing
    /// an "Incorrect passphrase" banner (`last_attempt_failed = true`).
    pub fn connect_to_profile_with_passphrase(
        &mut self,
        profile_id: Uuid,
        passphrase: String,
        cx: &mut Context<Self>,
    ) {
        self.pending_tunnel_auth_profile_id = None;
        let password = self.pending_tunnel_auth_password.take();
        // Pass last_attempt_failed=true so that if this attempt also fails with a passphrase
        // error, the re-opened modal shows the "Incorrect passphrase" error banner.
        self.connect_to_profile_inner(profile_id, Some(passphrase), true, password, cx);
    }

    fn connect_to_profile_inner(
        &mut self,
        profile_id: Uuid,
        override_passphrase: Option<String>,
        last_attempt_failed: bool,
        password: Option<SecretString>,
        cx: &mut Context<Self>,
    ) {
        let from_startup = self.startup_connects.remove(&profile_id);

        let uses_pipeline = {
            let app_state = self.app_state.read(cx);

            app_state
                .profiles()
                .iter()
                .find(|p| p.id == profile_id)
                .is_some_and(|p| app_state.profile_uses_connect_pipeline(p))
        };

        if uses_pipeline {
            self.connect_via_pipeline(profile_id, password, from_startup, cx);
            return;
        }

        self.connect_directly(
            profile_id,
            override_passphrase,
            last_attempt_failed,
            from_startup,
            password,
            cx,
        );
    }

    /// Measures one `ping` round trip for every connected profile that has
    /// no measurement yet, and forgets the profiles that are no longer
    /// connected. Driver-agnostic: it only uses [`Connection::ping`].
    ///
    /// [`Connection::ping`]: dbflux_core::Connection::ping
    pub(crate) fn sync_connection_latencies(&mut self, cx: &mut Context<Self>) {
        let connected: Vec<(Uuid, Arc<dyn dbflux_core::Connection>)> = self
            .app_state
            .read(cx)
            .connections()
            .iter()
            .map(|(profile_id, connected)| (*profile_id, connected.connection.clone()))
            .collect();

        let connected_ids: HashSet<Uuid> = connected.iter().map(|(id, _)| *id).collect();

        self.connection_latencies
            .retain(|profile_id, _| connected_ids.contains(profile_id));
        self.pending_latency_probes
            .retain(|profile_id, _| connected_ids.contains(profile_id));

        for (profile_id, connection) in connected {
            let already_measured = self.connection_latencies.contains_key(&profile_id)
                || self.pending_latency_probes.contains_key(&profile_id);

            if already_measured {
                continue;
            }

            let probe = cx.background_executor().spawn(async move {
                let started = std::time::Instant::now();
                connection.ping().map(|()| started.elapsed())
            });

            let task = cx.spawn(async move |this, cx| {
                let result = probe.await;

                let update = this.update(cx, |sidebar, cx| {
                    sidebar.pending_latency_probes.remove(&profile_id);

                    let latency = match result {
                        Ok(latency) => Some(latency),
                        Err(error) => {
                            log::debug!("Latency probe for profile {profile_id} failed: {error}");
                            None
                        }
                    };

                    sidebar.connection_latencies.insert(profile_id, latency);
                    cx.notify();
                });

                if let Err(error) = update {
                    log::debug!("Sidebar dropped before the latency probe finished: {error}");
                }
            });

            self.pending_latency_probes.insert(profile_id, task);
        }
    }

    /// User-initiated disconnect. When a query is still running on the
    /// connection, emits [`SidebarEvent::RequestActiveQueryDisconnect`] so the
    /// host can ask what to do with it; otherwise disconnects right away.
    pub fn request_disconnect(&mut self, profile_id: Uuid, cx: &mut Context<Self>) {
        let has_running_query = !self
            .app_state
            .read(cx)
            .running_query_tasks(Some(profile_id))
            .is_empty();

        if has_running_query {
            cx.emit(SidebarEvent::RequestActiveQueryDisconnect { profile_id });
            return;
        }

        self.disconnect_profile(profile_id, cx);
    }

    pub fn disconnect_profile(&mut self, profile_id: Uuid, cx: &mut Context<Self>) {
        let Some(profile) = self
            .app_state
            .read(cx)
            .connections()
            .get(&profile_id)
            .map(|conn| conn.profile.clone())
        else {
            return;
        };

        let profile_name = profile.name.clone();
        let hook_context = self.app_state.read(cx).build_hook_context(&profile);
        let hooks = self.app_state.read(cx).resolve_profile_hooks(&profile);

        let (task_id, cancel_token) = self.app_state.update(cx, |state, cx| {
            let task = state.start_task_for_profile(
                TaskKind::Disconnect,
                crate::labels::disconnecting_task_label(&profile_name),
                Some(profile_id),
            );
            cx.emit(AppStateChanged);
            task
        });

        let app_state = self.app_state.clone();
        let sidebar = cx.entity().clone();

        let detached_hook_scope = DetachedHookScope::default();
        let admission = dbflux_ui_base::work_queue::admit_connection_task(
            &self.app_state,
            task_id,
            &cancel_token,
            cx,
        );

        cx.spawn(async move |_this, cx| {
            // Past the connection-task limit the disconnect waits here
            // instead of being refused; its hooks run inside its slot.
            if !admission.await {
                cx.update(|cx| sidebar.update(cx, |sidebar, cx| sidebar.refresh_tree(cx)));
                return;
            }

            let mut hook_warnings = Vec::new();

            match run_hook_phase(
                app_state.clone(),
                profile_id,
                profile_name.clone(),
                HookPhase::PreDisconnect,
                hooks.pre_disconnect,
                hook_context.clone(),
                Some(cancel_token.clone()),
                &detached_hook_scope,
                cx,
            )
            .await
            {
                HookPhaseState::Continue { warnings } => {
                    hook_warnings.extend(warnings);
                }
                HookPhaseState::Aborted { error } => {
                    cx.update(|cx| {
                        app_state.update(cx, |state, cx| {
                            state.fail_task(task_id, error.clone());
                            cx.emit(AppStateChanged);
                        });

                        sidebar.update(cx, |sidebar, cx| {
                            sidebar.pending_toast = Some(PendingToast {
                                message: error,
                                is_error: true,
                            });
                            sidebar.refresh_tree(cx);
                        });
                    });
                    return;
                }
                HookPhaseState::Cancelled => {
                    cx.update(|cx| {
                        if !cancel_token.is_cancelled() {
                            app_state.update(cx, |state, cx| {
                                state.fail_task(
                                    task_id,
                                    crate::labels::disconnect_hook_cancelled_task_label(),
                                );
                                cx.emit(AppStateChanged);
                            });

                            sidebar.update(cx, |sidebar, cx| {
                                sidebar.pending_toast = Some(PendingToast {
                                    message:
                                        crate::labels::disconnect_cancelled_by_hook_toast_label(),
                                    is_error: true,
                                });
                                sidebar.refresh_tree(cx);
                            });

                            return;
                        }

                        sidebar.update(cx, |sidebar, cx| {
                            sidebar.refresh_tree(cx);
                        });
                    });
                    return;
                }
            }

            // Emit disconnect audit event before actual disconnect.
            let disconnect_driver_id = profile.driver_id.clone();
            let disconnect_now_ms = dbflux_core::chrono::Utc::now().timestamp_millis();
            cx.update(|cx| {
                let audit_service = app_state.read(cx).audit_service().clone();
                let mut event = dbflux_core::observability::EventRecord::new(
                    disconnect_now_ms,
                    dbflux_core::observability::EventSeverity::Info,
                    dbflux_core::observability::EventCategory::Connection,
                    dbflux_core::observability::EventOutcome::Success,
                );
                event.action = CONNECTION_DISCONNECT.as_str().to_string();
                event.actor_type = dbflux_core::observability::EventActorType::User;
                event.source_id = dbflux_core::observability::EventSourceId::Local;
                event.connection_id = Some(profile_id.to_string());
                event.driver_id = disconnect_driver_id.clone();
                event.summary = format!("Disconnected from '{}'", profile_name);
                if let Err(e) = audit_service.record(event) {
                    log::warn!("Failed to record disconnect audit event: {}", e);
                }
            });

            let teardown = cx.update(|cx| {
                let teardown = app_state.update(cx, |state, cx| {
                    let teardown = state.disconnect(profile_id);
                    cx.emit(AppStateChanged);
                    cx.notify();
                    teardown
                });
                // Cancel in-flight metric catalog fetches for this profile so
                // that stale data from a previous account cannot land in the
                // cache after invalidation (e.g. if the user reconnects the
                // same profile_id to a different AWS account). Dropping the
                // Task handle abandons the foreground awaiter, which is where
                // the cache write now lives (see spawn_fetch_* refactor).
                // Also evict the cached catalog entries so the next folder
                // expand re-runs privilege probes against the new session.
                sidebar.update(cx, |sidebar, _cx| {
                    sidebar.drop_pending_metric_fetches(profile_id);
                    sidebar.clear_instance_catalog_cache(profile_id);
                });
                teardown
            });

            // Teardown ordering: disconnect() only spawns the teardown thread
            // and returns, so both follow-up steps must wait for it. Detached
            // hook processes may own the tunnel the driver's kill connection
            // travels through, and post-disconnect hooks must observe a fully
            // closed connection instead of racing the cancel/close work.
            if let Some(teardown) = teardown
                && let Some(warning) =
                    wait_for_connection_teardown(teardown, &cancel_token, cx).await
            {
                hook_warnings.push(warning);
            }

            cx.update(|cx| {
                app_state.update(cx, |state, cx| {
                    state.cancel_detached_hook_tasks(profile_id);
                    cx.emit(AppStateChanged);
                });
            });

            match run_hook_phase(
                app_state.clone(),
                profile_id,
                profile_name.clone(),
                HookPhase::PostDisconnect,
                hooks.post_disconnect,
                hook_context,
                Some(cancel_token.clone()),
                &detached_hook_scope,
                cx,
            )
            .await
            {
                HookPhaseState::Continue { warnings } => {
                    hook_warnings.extend(warnings);
                }
                HookPhaseState::Aborted { error } => {
                    cx.update(|cx| {
                        app_state.update(cx, |state, cx| {
                            state.fail_task(task_id, error.clone());
                            cx.emit(AppStateChanged);
                        });

                        sidebar.update(cx, |sidebar, cx| {
                            sidebar.pending_toast = Some(PendingToast {
                                message: crate::labels::disconnected_hook_error_toast_label(
                                    &profile_name,
                                    &error.to_lowercase(),
                                ),
                                is_error: true,
                            });
                            sidebar.refresh_tree(cx);
                        });
                    });
                    return;
                }
                HookPhaseState::Cancelled => {
                    cx.update(|cx| {
                        if !cancel_token.is_cancelled() {
                            app_state.update(cx, |state, cx| {
                                state.fail_task(
                                    task_id,
                                    crate::labels::post_disconnect_hook_cancelled_task_label(),
                                );
                                cx.emit(AppStateChanged);
                            });

                            sidebar.update(cx, |sidebar, cx| {
                                sidebar.pending_toast = Some(PendingToast {
                                    message: crate::labels::disconnected_hook_cancelled_toast_label(
                                    ),
                                    is_error: true,
                                });
                                sidebar.refresh_tree(cx);
                            });

                            return;
                        }

                        sidebar.update(cx, |sidebar, cx| {
                            sidebar.refresh_tree(cx);
                        });
                    });
                    return;
                }
            }

            cx.update(|cx| {
                for warning in &hook_warnings {
                    log::warn!("{}", warning);
                }

                app_state.update(cx, |state, cx| {
                    state.complete_task(task_id);
                    cx.emit(AppStateChanged);
                });

                let message =
                    crate::labels::disconnected_toast_label(&profile_name, hook_warnings.len());

                sidebar.update(cx, |sidebar, cx| {
                    sidebar.pending_toast = Some(PendingToast {
                        message,
                        is_error: false,
                    });
                    sidebar.refresh_tree(cx);
                });
            });
        })
        .detach();

        self.refresh_tree(cx);
    }

    pub(crate) fn refresh_connection(&mut self, profile_id: Uuid, cx: &mut Context<Self>) {
        // Cancel pending metric catalog fetches and evict the stale cache
        // before disconnect invalidates the connection. Mirrors what
        // disconnect_profile does so reconnect always re-fetches fresh data.
        self.drop_pending_metric_fetches(profile_id);
        self.clear_instance_catalog_cache(profile_id);
        self.app_state.update(cx, |state, cx| {
            state.cancel_detached_hook_tasks(profile_id);
            // Refresh does not run disconnect hooks, so nothing is ordered
            // after the teardown; it stays detached.
            let _teardown = state.disconnect(profile_id);
            log::info!("Refreshing connection for profile {}", profile_id);
            cx.notify();
        });
        self.refresh_tree(cx);
        self.connect_to_profile(profile_id, cx);
    }

    pub(crate) fn delete_profile(&mut self, profile_id: Uuid, cx: &mut Context<Self>) {
        // Defensive eviction: even though delete_profile does not call
        // disconnect directly, removing the profile orphans any in-flight
        // metric fetches. Drop their foreground tasks so the cache-write
        // closures never run.
        self.drop_pending_metric_fetches(profile_id);
        self.app_state.update(cx, |state, cx| {
            if let Some(idx) = state.profiles().iter().position(|p| p.id == profile_id)
                && let Some(removed) = state.remove_profile(idx)
            {
                log::info!("Deleted profile: {}", removed.name);
            }
            cx.emit(dbflux_ui_base::AppStateChanged);
        });
    }

    /// Drop foreground tasks for every in-flight metric catalog fetch
    /// targeting `profile_id`.
    ///
    /// Dropping the `Task` handle abandons the `cx.spawn` awaiter where the
    /// cache-write closure now lives (see `spawn_fetch_metric_namespaces` /
    /// `spawn_fetch_metrics`). This guarantees that any data fetched in the
    /// background before the teardown can no longer be written to the
    /// session-scoped `MetricCatalogCache`.
    ///
    /// Called from every code path that invalidates the cache or removes a
    /// profile: `disconnect_profile`, `refresh_connection`, `delete_profile`.
    fn drop_pending_metric_fetches(&mut self, profile_id: Uuid) {
        self.pending_metric_namespace_fetches.remove(&profile_id);
        self.pending_metric_fetches
            .retain(|(pid, _ns), _task| *pid != profile_id);
    }

    pub(crate) fn edit_profile(&mut self, profile_id: Uuid, cx: &mut Context<Self>) {
        let profile_exists = self
            .app_state
            .read(cx)
            .profiles()
            .iter()
            .any(|p| p.id == profile_id);

        if !profile_exists {
            report_error(
                UserFacingError::new(ErrorKind::User, crate::labels::profile_not_found_label())
                    .with_cause(format!("profile id {profile_id}")),
                cx,
            );
            return;
        }

        cx.emit(SidebarEvent::RequestEditConnection { profile_id });
    }
}

#[cfg(test)]
mod tests;
