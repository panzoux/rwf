use crate::job::JobSpec;

/// `tracing::info!`, or `debug!` for a background poll.
macro_rules! job_trace {
    ($poll:expr, $($arg:tt)+) => {
        if $poll {
            tracing::debug!($($arg)+)
        } else {
            tracing::info!($($arg)+)
        }
    };
}
use crate::state::{update_state, AppState, PaneRefresh, StateUpdateResult, Transition};

impl AppState {
    pub(crate) fn handle_job_transition(
        &mut self,
        transition: &Transition,
    ) -> Option<StateUpdateResult> {
        use std::time::SystemTime;

        match transition {
            Transition::EnqueueJob { spec } => {
                self.jobs.enqueue(spec.clone());
                Some(StateUpdateResult::with_ui_change())
            }
            Transition::StartNextJob => {
                if self.jobs.can_start_job() {
                    if let Some(spec) = self.jobs.pop_next_job() {
                        self.jobs.start_job(spec.clone());
                        Some(StateUpdateResult::with_job(spec))
                    } else {
                        Some(StateUpdateResult::none())
                    }
                } else {
                    Some(StateUpdateResult::none())
                }
            }
            Transition::JobStarted { job_id } => {
                if let Some(job) = self.jobs.active.get_mut(job_id) {
                    job.state = crate::job::ExecutionState::Running;
                    job.started_at = Some(SystemTime::now());
                }
                self.note_poll_started(*job_id);

                // A quiet job (a pane read) is marked running but not logged here: it
                // gets a line only once it proves slow (`AnnounceQuietJobs`) or fails.
                let quiet = self
                    .background_jobs
                    .get_job(*job_id)
                    .is_some_and(|j| j.quiet);
                let log_entry = self.background_jobs.get_job(*job_id).map(|bg_job| {
                    let timestamp = chrono::Local::now().format("[%H:%M:%S]");
                    format!(
                        "{} [Job {}] [Tab {}] {}: Started",
                        timestamp,
                        bg_job.id.short_id,
                        self.tab_label(bg_job.tab_id),
                        bg_job.name
                    )
                });

                if let Some(log) = log_entry {
                    self.background_jobs.mark_job_running(*job_id);
                    Some(StateUpdateResult {
                        jobs_to_start: Vec::new(),
                        jobs_to_cancel: Vec::new(),
                        completed_jobs: Vec::new(),
                        failed_jobs: Vec::new(),
                        cancelled_jobs: Vec::new(),
                        started_jobs: vec![*job_id],
                        task_panel_logs: if quiet { Vec::new() } else { vec![log] },
                        task_panel_tracked: Vec::new(),
                        panes_to_refresh: Vec::new(),
                        ui_changed: true,
                        reload_keybindings: false,
                        reclaim_terminal: false,
                    })
                } else {
                    Some(StateUpdateResult::with_ui_change())
                }
            }
            Transition::UpdateJobProgress { job_id, progress } => {
                self.jobs.update_progress(*job_id, *progress);
                Some(StateUpdateResult::with_ui_change())
            }
            Transition::UpdateJobProgressWithDetail {
                job_id,
                progress,
                progress_message,
                operation_detail,
            } => {
                self.jobs.update_progress(*job_id, *progress);
                let needs_running = self
                    .background_jobs
                    .get_job(*job_id)
                    .map(|j| j.status == crate::job::JobStatus::Pending)
                    .unwrap_or(false);

                let job_progress = crate::job::JobProgress {
                    percent: *progress,
                    message: progress_message.clone(),
                    current_operation_detail: operation_detail.clone(),
                };
                self.background_jobs.update_progress(*job_id, job_progress);

                if needs_running {
                    self.background_jobs.mark_job_running(*job_id);
                }
                Some(StateUpdateResult::with_ui_change())
            }
            Transition::CompleteJob { job_id, result } => {
                let job_spec = self.jobs.active.get(job_id).map(|job| job.spec.clone());
                // A poll completes every second per visible pane; its tracing stays at
                // debug so session.log is not buried in it (Phase 7.5 D11).
                let is_poll = job_spec
                    .as_ref()
                    .is_some_and(|spec| spec.origin == crate::job::JobOrigin::Poll);
                job_trace!(
                    is_poll,
                    "[CompleteJob] Received completion event for job={:?}",
                    job_id
                );
                // Per-record failure summary for the task panel log below.
                // execute_delete/execute_rename/etc. (Phase 7.6) always
                // return `OpResult::Success` wrapping per-file
                // `OperationRecord`s, even when some or all of them failed
                // (the failure is recorded per-record instead of failing
                // the whole job) — so the log line can't trust the outer
                // `OpResult` variant alone, or it prints "[OK]" for an
                // operation that failed outright. Captured from `report`
                // before it moves into `self.operation_reports` below.
                let mut record_failure: Option<(usize, usize, Option<String>)> = None;
                if let Some(spec) = &job_spec {
                    if let Some(report) = crate::job::build_operation_report(
                        spec,
                        result,
                        self.next_operation_report_id,
                    ) {
                        let failed = report.records.iter().filter(|r| !r.succeeded).count();
                        if failed > 0 {
                            let first_reason = report
                                .records
                                .iter()
                                .find(|r| !r.succeeded)
                                .and_then(|r| r.failure_reason.clone());
                            record_failure = Some((failed, report.records.len(), first_reason));
                        }

                        self.next_operation_report_id += 1;
                        let report_id = report.id;
                        let undoable = report.undoable_count() > 0;
                        self.operation_reports.push_back(report);
                        let cap = self.config.undo.history_size.max(1);
                        while self.operation_reports.len() > cap {
                            self.operation_reports.pop_front();
                        }

                        // Undo/Redo stack bookkeeping — see `AppState::undo_stack`'s
                        // doc comment for why `operation_reports` alone can't drive
                        // this: Undo/Redo append a new report rather than removing
                        // the one they acted on.
                        match &spec.kind {
                            crate::job::JobKind::ExecuteReversal {
                                resulting_is_undo, ..
                            } => {
                                if *resulting_is_undo {
                                    // This job undid the top of undo_stack;
                                    // its result is available to redo.
                                    self.undo_stack.pop();
                                    if undoable {
                                        self.redo_stack.push(report_id);
                                    }
                                } else {
                                    // This job redid the top of redo_stack;
                                    // its result is available to undo again.
                                    self.redo_stack.pop();
                                    if undoable {
                                        self.undo_stack.push(report_id);
                                    }
                                }

                                // The Operation Report dialog stays open
                                // across Undo/Redo (see
                                // `process_dialog_confirmation`'s
                                // `OperationReportView` arm) so the user can
                                // keep going without reopening Alt+o —
                                // refresh it now to the new live target.
                                // Computed before the mutable borrow below:
                                // it reads `self.undo_stack`/`redo_stack`/
                                // `operation_reports`, which can't overlap
                                // with a live `&mut self.dialogs` borrow.
                                let is_report_dialog_open = matches!(
                                    self.dialogs.current().map(|d| &d.content),
                                    Some(crate::dialog::DialogContent::OperationReportView(_))
                                );
                                if is_report_dialog_open {
                                    let refreshed =
                                        self.operation_report_dialog_for_current_state();
                                    if let Some(dialog) = self.dialogs.current_mut() {
                                        *dialog = refreshed;
                                    }
                                }
                            }
                            _ => {
                                // A genuinely new forward operation — the
                                // standard "a new edit discards the redo
                                // future" rule every undo/redo system
                                // follows.
                                self.redo_stack.clear();
                                if undoable {
                                    self.undo_stack.push(report_id);
                                }
                            }
                        }
                    }
                }
                tracing::debug!(
                    "[CompleteJob] Processing job_id={:?}, has_spec={}, result_type={}",
                    job_id,
                    job_spec.is_some(),
                    match result {
                        crate::job::OpResult::Success(_) => "Success",
                        crate::job::OpResult::Failed(_) => "Failed",
                        crate::job::OpResult::Cancelled => "Cancelled",
                    }
                );

                let log_entry = self
                    .background_jobs
                    .get_job(*job_id)
                    // A quiet job (a pane read) that finished before it was ever
                    // announced stays silent — unless it failed, which always earns a line.
                    .filter(|bg_job| {
                        !bg_job.quiet
                            || bg_job.announced
                            || matches!(result, crate::job::OpResult::Failed(_))
                    })
                    .map(|bg_job| {
                        let timestamp = chrono::Local::now().format("[%H:%M:%S]");
                        match result {
                            crate::job::OpResult::Success(
                                crate::job::SuccessData::SizeCalculated(size),
                            ) if record_failure.is_none() => format!(
                                "{} [Job {}] [Tab {}] {} — {} [OK]",
                                timestamp,
                                bg_job.id.short_id,
                                self.tab_label(bg_job.tab_id),
                                bg_job.name,
                                crate::model::file_entry::format_size(*size)
                            ),
                            crate::job::OpResult::Success(_) => match &record_failure {
                                None => format!(
                                    "{} [Job {}] [Tab {}] {}: [OK]",
                                    timestamp,
                                    bg_job.id.short_id,
                                    self.tab_label(bg_job.tab_id),
                                    bg_job.name
                                ),
                                Some((failed, total, reason)) if failed == total => format!(
                                    "{} [Job {}] [Tab {}] {}: [FAIL]{}",
                                    timestamp,
                                    bg_job.id.short_id,
                                    self.tab_label(bg_job.tab_id),
                                    bg_job.name,
                                    reason
                                        .as_deref()
                                        .map(|r| format!(" — {r}"))
                                        .unwrap_or_default()
                                ),
                                Some((failed, total, reason)) => format!(
                                    "{} [Job {}] [Tab {}] {}: [WARN] {}/{} failed{}",
                                    timestamp,
                                    bg_job.id.short_id,
                                    self.tab_label(bg_job.tab_id),
                                    bg_job.name,
                                    failed,
                                    total,
                                    reason
                                        .as_deref()
                                        .map(|r| format!(" — {r}"))
                                        .unwrap_or_default()
                                ),
                            },
                            crate::job::OpResult::Failed(e) => {
                                let detail = e.trim();
                                if detail.is_empty() {
                                    format!(
                                        "{} [Job {}] [Tab {}] {}: [FAIL]",
                                        timestamp,
                                        bg_job.id.short_id,
                                        self.tab_label(bg_job.tab_id),
                                        bg_job.name
                                    )
                                } else {
                                    format!(
                                        "{} [Job {}] [Tab {}] {}: [FAIL] — {}",
                                        timestamp,
                                        bg_job.id.short_id,
                                        self.tab_label(bg_job.tab_id),
                                        bg_job.name,
                                        detail
                                    )
                                }
                            }
                            crate::job::OpResult::Cancelled => format!(
                                "{} [Job {}] [Tab {}] {}: [WARN] Cancelled",
                                timestamp,
                                bg_job.id.short_id,
                                self.tab_label(bg_job.tab_id),
                                bg_job.name
                            ),
                        }
                    });

                // Filled by the ReadDirectory arm below; pushed once `result_obj` exists.
                let mut fallback_job: Option<crate::job::JobSpec> = None;
                if let crate::job::OpResult::Failed(ref error_message) = result {
                    if let Some(ref spec) = job_spec {
                        // ExecuteCustomFunction failures go to the task panel log only (no
                        // modal). DetectFileType/FileInfoDisplay failures also skip the modal:
                        // the still-open File Information dialog already shows its own
                        // "detection failed" line (Phase 7.3 §7) — a second, stacked Error
                        // dialog for the same failure would be redundant.
                        // CheckAssociationMismatch failures also skip the modal: the completion
                        // arm below fails open and runs the association command anyway, so a
                        // stacked Error dialog would be a spurious false alarm on top of the
                        // (usually successful) association execution.
                        // FallbackOpen failures also skip the modal: the completion arm below
                        // falls back to the text viewer as its own safety net, so a stacked
                        // Error dialog would be a redundant double-report.
                        // ResolveAssociation failures (Phase 7.3b) also skip the modal: the
                        // completion arm below fails open to extension-only resolution (its
                        // own safety net), so a stacked Error dialog would be redundant.
                        // ContextMenuLabel failures (Phase 7.3b, Task 9) also skip the modal:
                        // the completion arm below sets the still-open ContextMenu dialog's
                        // "detection failed" label as its own inline feedback, so a stacked
                        // Error dialog over a context menu would be a redundant double-report.
                        let skip_dialog = matches!(
                            &spec.kind,
                            crate::job::JobKind::ExecuteCustomFunction { .. }
                        ) || matches!(
                            &spec.kind,
                            crate::job::JobKind::DetectFileType {
                                purpose: crate::job::DetectFileTypePurpose::FileInfoDisplay,
                                ..
                            }
                        ) || matches!(
                            &spec.kind,
                            crate::job::JobKind::DetectFileType {
                                purpose:
                                    crate::job::DetectFileTypePurpose::CheckAssociationMismatch { .. },
                                ..
                            }
                        ) || matches!(
                            &spec.kind,
                            crate::job::JobKind::DetectFileType {
                                purpose: crate::job::DetectFileTypePurpose::FallbackOpen { .. },
                                ..
                            }
                        ) || matches!(
                            &spec.kind,
                            crate::job::JobKind::DetectFileType {
                                purpose: crate::job::DetectFileTypePurpose::ResolveAssociation { .. },
                                ..
                            }
                        ) || matches!(
                            &spec.kind,
                            crate::job::JobKind::DetectFileType {
                                purpose: crate::job::DetectFileTypePurpose::ContextMenuLabel,
                                ..
                            }
                        ) || matches!(
                            // A preview count that fails is not worth a modal: the
                            // preview simply shows no counts. The user did not ask for
                            // it — moving the cursor did.
                            &spec.kind,
                            crate::job::JobKind::CountDirectoryEntries { .. }
                        ) || matches!(
                            // A failed drive listing just leaves the dialog with the
                            // entries it opened with; a pipe target that does not resolve
                            // is reported in the task panel by its completion arm below.
                            &spec.kind,
                            crate::job::JobKind::ListDrives
                                | crate::job::JobKind::ResolvePipeTarget { .. }
                        ) || matches!(
                            // Without a mount table polling keys every path as `/`;
                            // not worth interrupting the user for.
                            &spec.kind,
                            crate::job::JobKind::LoadMountTable
                        );
                        let op_name = match &spec.kind {
                            crate::job::JobKind::ReadDirectory { .. } => "Read directory",
                            crate::job::JobKind::Copy { .. } => "Copy",
                            crate::job::JobKind::Move { .. } => "Move",
                            crate::job::JobKind::Delete { .. } => "Delete",
                            crate::job::JobKind::MoveToTrash { .. } => "Move to trash",
                            crate::job::JobKind::RestoreFromTrash { .. } => "Restore from trash",
                            crate::job::JobKind::EmptyTrash { .. } => "Empty trash",
                            crate::job::JobKind::ScanTrash { .. } => "Scan trash",
                            crate::job::JobKind::ListTrash { .. } => "List trash",
                            crate::job::JobKind::Mkdir { .. } => "Create directory",
                            crate::job::JobKind::CreateFile { .. } => "Create file",
                            crate::job::JobKind::ChangeAttributes { .. } => "Change attributes",
                            crate::job::JobKind::ChangeTimestamps { .. } => "Change timestamps",
                            crate::job::JobKind::CreateLink { .. } => "Create link",
                            crate::job::JobKind::Rename { .. } => "Rename",
                            crate::job::JobKind::CalculateSize { .. } => "Calculate size",
                            crate::job::JobKind::ExtractArchive { .. } => "Extract archive",
                            crate::job::JobKind::CreateArchive { .. } => "Create archive",
                            crate::job::JobKind::ExecuteCustomFunction { .. } => {
                                "Execute custom function"
                            }
                            crate::job::JobKind::Search { .. } => "Search",
                            crate::job::JobKind::LoadFileForViewer { .. } => "Load file for viewer",
                            crate::job::JobKind::ViewerSearch { .. } => "Viewer search",
                            crate::job::JobKind::PatternRename { .. } => "Pattern rename",
                            crate::job::JobKind::CompareFiles { .. } => "File comparison",
                            crate::job::JobKind::SplitFile { .. } => "File split",
                            crate::job::JobKind::JoinFiles { .. } => "File join",
                            crate::job::JobKind::CountDown { .. } => "Countdown",
                            crate::job::JobKind::CollectJumpCandidates { .. } => {
                                "Collect jump candidates"
                            }
                            crate::job::JobKind::SpawnProcess { .. } => "Spawn process",
                            crate::job::JobKind::ShellContextMenu { .. } => "Shell context menu",
                            crate::job::JobKind::SuspendAndRun { .. } => "Terminal editor",
                            crate::job::JobKind::CountDirectoryEntries { .. } => {
                                "Count directory entries"
                            }
                            crate::job::JobKind::ResolveFallbackPath { .. } => {
                                "Locate nearest readable directory"
                            }
                            crate::job::JobKind::SetClipboard { .. } => "Copy to clipboard",
                            // Phase 7.3 foundation (Task 1): nothing constructs these yet;
                            // completion routing lands in a later task.
                            crate::job::JobKind::DetectFileType { .. } => "Detect file type",
                            crate::job::JobKind::DetectFileTypesBatch { .. } => "Detect file types",
                            crate::job::JobKind::ExecuteReversal { .. } => "Execute reversal",
                            crate::job::JobKind::ListDrives => "List drives",
                            crate::job::JobKind::LoadMountTable => "Load mount table",
                            crate::job::JobKind::ResolvePipeTarget { .. } => {
                                "Resolve command output"
                            }
                            crate::job::JobKind::PreflightReversal { .. } => "Check undo",
                        };
                        // A pane's ReadDirectory failure does not go straight to a modal.
                        // The path may simply have moved or been deleted between runs, in
                        // which case landing on the nearest surviving directory is the
                        // right answer and a modal is noise. `ResolveFallbackPath` decides
                        // which it is, on a worker thread; its completion either navigates
                        // or raises the dialog this arm would have raised.
                        let deferred_to_fallback =
                            matches!(&spec.kind, crate::job::JobKind::ReadDirectory { .. })
                                && spec.requesting_pane.is_some();
                        // A poll's failure is handled by `complete_poll_read` below (D9).
                        if deferred_to_fallback && spec.origin != crate::job::JobOrigin::Poll {
                            if let crate::job::JobKind::ReadDirectory { location } = &spec.kind {
                                let mut fallback = crate::job::JobSpec::new(
                                    crate::job::JobKind::ResolveFallbackPath {
                                        requested: location.clone(),
                                    },
                                );
                                if let Some((tab_id, side)) = spec.requesting_pane {
                                    fallback = fallback.with_requesting_pane(tab_id, side);
                                }
                                // Carried so the dialog, if it comes to one, can still say
                                // "while restoring your session".
                                fallback = fallback.with_origin(spec.origin);
                                self.pending_read_failures
                                    .insert(fallback.id, error_message.clone());
                                fallback_job = Some(fallback);
                            }
                        }
                        if !skip_dialog && !deferred_to_fallback {
                            // Name the pane that asked. `requesting_pane` holds the tab
                            // *id*; the user counts tab positions, so report the index.
                            let origin = spec.requesting_pane.and_then(|(tab_id, side)| {
                                let position =
                                    self.tabs.tabs.iter().position(|t| t.id == tab_id)?;
                                let side = match side {
                                    crate::model::ActivePane::Left => "left",
                                    crate::model::ActivePane::Right => "right",
                                };
                                Some(format!("Tab {} {} pane", position + 1, side))
                            });
                            let error_dialog = crate::dialog::Dialog::from_job_failure_in(
                                op_name,
                                error_message,
                                origin.as_deref(),
                            );
                            self.dialogs.push(error_dialog);
                        }
                    }
                }

                self.jobs.complete_job(*job_id, result.clone());

                if let Some(ref spec) = job_spec {
                    match &spec.kind {
                        crate::job::JobKind::ReadDirectory { location } => {
                            if let crate::job::OpResult::Success(
                                crate::job::SuccessData::DirectoryRead(entries),
                            ) = result
                            {
                                self.cache.insert(location.clone(), entries.clone());
                            }
                        }
                        crate::job::JobKind::Copy { dest, .. }
                        | crate::job::JobKind::Move { dest, .. }
                        | crate::job::JobKind::ExtractArchive { dest, .. } => {
                            self.cache.invalidate(dest);
                        }
                        // MoveToTrash removes entries from their directory exactly as
                        // Delete does — only the destination differs — so it must
                        // invalidate the same caches. It previously fell through to the
                        // catch-all and invalidated nothing.
                        crate::job::JobKind::Delete { targets }
                        | crate::job::JobKind::MoveToTrash { targets, .. } => {
                            for target in targets {
                                if let Some(parent) = target.parent() {
                                    self.cache.invalidate(&parent);
                                }
                                self.cache.invalidate_prefix(target);
                                self.navigation_cache.invalidate_prefix(target);
                            }
                        }
                        crate::job::JobKind::Rename { from, to } => {
                            if let Some(parent) = from.parent() {
                                self.cache.invalidate(&parent);
                            }
                            self.cache.invalidate_prefix(from);
                            self.cache.invalidate_prefix(to);
                            self.navigation_cache.invalidate_prefix(from);
                            self.navigation_cache.invalidate_prefix(to);
                        }
                        crate::job::JobKind::PatternRename { targets, .. } => {
                            for target in targets {
                                if let Some(parent) = target.parent() {
                                    self.cache.invalidate(&parent);
                                }
                            }
                        }
                        crate::job::JobKind::Mkdir { location }
                        | crate::job::JobKind::CreateFile { location } => {
                            if let Some(parent) = location.parent() {
                                self.cache.invalidate(&parent);
                            }
                        }
                        crate::job::JobKind::CreateLink { link_path, .. } => {
                            if let Some(parent) = link_path.parent() {
                                self.cache.invalidate(&parent);
                            }
                        }
                        _ => {}
                    }
                }

                let mut result_obj = StateUpdateResult::with_ui_change();
                if let Some(job) = fallback_job {
                    result_obj.jobs_to_start.push(job);
                }
                match result {
                    crate::job::OpResult::Success(_) => result_obj.completed_jobs.push(*job_id),
                    crate::job::OpResult::Failed(_) => result_obj.failed_jobs.push(*job_id),
                    crate::job::OpResult::Cancelled => result_obj.cancelled_jobs.push(*job_id),
                }

                // Launch feedback: the row is finished below, once any follow-up
                // job this completion starts is known.
                let launch_log = job_spec.as_ref().and_then(|s| s.launch_log.clone());
                let is_detect = job_spec
                    .as_ref()
                    .is_some_and(|s| matches!(s.kind, crate::job::JobKind::DetectFileType { .. }));

                if let Some(spec) = job_spec {
                    job_trace!(
                        is_poll,
                        "[CompleteJob] Job spec kind={:?}, requesting_pane={:?}",
                        spec.kind,
                        spec.requesting_pane
                    );
                    match &spec.kind {
                        crate::job::JobKind::ReadDirectory { .. } if is_poll => {
                            self.complete_poll_read(*job_id, result, &mut result_obj);
                        }
                        crate::job::JobKind::ResolveFallbackPath { requested } if is_poll => {
                            self.complete_poll_fallback(&spec, requested, result, &mut result_obj);
                        }
                        crate::job::JobKind::ReadDirectory { location } => {
                            tracing::info!("[CompleteJob::ReadDirectory] location={}, requesting_pane={:?}, success={}", location.display_path(), spec.requesting_pane, matches!(result, crate::job::OpResult::Success(_)));
                            if let crate::job::OpResult::Success(
                                crate::job::SuccessData::DirectoryRead(entries),
                            ) = result
                            {
                                if let Some((requesting_tab_id, pane_side)) = spec.requesting_pane {
                                    tracing::info!("[CompleteJob::ReadDirectory] Looking up tab_id={}, current_tabs.len()={}", requesting_tab_id, self.tabs.tabs.len());
                                    for (idx, t) in self.tabs.tabs.iter().enumerate() {
                                        tracing::debug!(
                                            "[CompleteJob::ReadDirectory] Tab[{}].id={}",
                                            idx,
                                            t.id
                                        );
                                    }

                                    if let Some(tab) = self
                                        .tabs
                                        .tabs
                                        .iter_mut()
                                        .find(|t| t.id == requesting_tab_id)
                                    {
                                        let pane = match pane_side {
                                            crate::model::ActivePane::Left => &mut tab.left_pane,
                                            crate::model::ActivePane::Right => &mut tab.right_pane,
                                        };

                                        // Verify job ownership
                                        if pane.active_job_id == Some(*job_id) {
                                            let pane_name = match pane_side {
                                                crate::model::ActivePane::Left => "Left",
                                                crate::model::ActivePane::Right => "Right",
                                            };
                                            tracing::info!("[CompleteJob::ReadDirectory] Found tab! Updating {} pane with {} entries", pane_name, entries.len());
                                            if pane.apply_directory_listing(
                                                location,
                                                entries.clone(),
                                                self.ui.layout.pane_height,
                                                self.config.ui.scroll_offset,
                                            ) {
                                                result_obj.ui_changed = true;
                                            }
                                            pane.active_job_id = None; // Job complete
                                        } else {
                                            tracing::warn!("[CompleteJob::ReadDirectory] Stale job result (id={:?}, expected={:?}). Discarding.", job_id, pane.active_job_id);
                                        }
                                    } else {
                                        tracing::warn!("[CompleteJob::ReadDirectory] Tab not found (likely closed)! tab_id={}, job_id={:?}. Cancelling job.", requesting_tab_id, job_id);
                                        self.background_jobs.cancel_job(*job_id);
                                    }
                                } else {
                                    // Fallback to old behavior
                                    tracing::warn!("[CompleteJob::ReadDirectory] Using fallback path - requesting_pane is None! location={}", location.display_path());
                                    result_obj.ui_changed = false;
                                    for tab in self.tabs.tabs.iter_mut() {
                                        if tab.left_pane.current_location == *location {
                                            tracing::debug!("[CompleteJob::ReadDirectory::Fallback] Updating left pane via fallback");
                                            tab.left_pane.raw_entries = entries.clone();
                                            tab.left_pane.entries = entries.clone();
                                            tab.left_pane.is_loading = false;
                                            tab.left_pane.apply_sort();
                                            tab.left_pane.apply_current_filter();
                                            tab.left_pane.update_scroll(
                                                self.ui.layout.pane_height,
                                                self.config.ui.scroll_offset,
                                            );
                                            result_obj.ui_changed = true;
                                        }
                                        if tab.right_pane.current_location == *location {
                                            tracing::debug!("[CompleteJob::ReadDirectory::Fallback] Updating right pane via fallback");
                                            tab.right_pane.raw_entries = entries.clone();
                                            tab.right_pane.entries = entries.clone();
                                            tab.right_pane.is_loading = false;
                                            tab.right_pane.apply_sort();
                                            tab.right_pane.apply_current_filter();
                                            tab.right_pane.update_scroll(
                                                self.ui.layout.pane_height,
                                                self.config.ui.scroll_offset,
                                            );
                                            result_obj.ui_changed = true;
                                        }
                                    }
                                }
                            } else {
                                // Reset loading state on failure/cancellation
                                if let Some((requesting_tab_id, pane_side)) = spec.requesting_pane {
                                    if let Some(tab) = self
                                        .tabs
                                        .tabs
                                        .iter_mut()
                                        .find(|t| t.id == requesting_tab_id)
                                    {
                                        let pane = match pane_side {
                                            crate::model::ActivePane::Left => &mut tab.left_pane,
                                            crate::model::ActivePane::Right => &mut tab.right_pane,
                                        };
                                        pane.is_loading = false;
                                        // Release the job id too. Clearing only
                                        // `is_loading` leaves the pane in the shape
                                        // `docs/DIAGNOSTIC_BUNDLES.md` describes as
                                        // still-working, and leaves a stale id for the
                                        // ownership check above to compare against.
                                        if pane.active_job_id == Some(*job_id) {
                                            pane.active_job_id = None;
                                        }
                                    }
                                }
                            }
                        }
                        crate::job::JobKind::CountDirectoryEntries { location } => {
                            if let crate::job::OpResult::Success(
                                crate::job::SuccessData::DirectoryCounts { files, dirs },
                            ) = result
                            {
                                if self.dir_preview_counts.len() > 256 {
                                    self.dir_preview_counts.clear();
                                }
                                self.dir_preview_counts
                                    .insert(location.clone(), (*files, *dirs));
                                result_obj.ui_changed = true;
                            }
                        }
                        crate::job::JobKind::ResolveFallbackPath { requested } => {
                            // The original ReadDirectory error, kept aside when this job
                            // was created — reported here if nothing readable was found.
                            let original = self.pending_read_failures.remove(job_id);
                            let ancestor = match result {
                                crate::job::OpResult::Success(
                                    crate::job::SuccessData::FallbackPath(found),
                                ) => found.clone(),
                                _ => None,
                            };
                            match (ancestor, spec.requesting_pane) {
                                (Some(dir), Some((tab_id, side))) => {
                                    // Ordinary case: a deleted worktree, an unmounted
                                    // drive. Land on the nearest surviving directory and
                                    // say so in the task panel — no modal.
                                    result_obj.task_panel_logs.push(format!(
                                        "{} [Session] {} is unreadable — opened {} instead",
                                        chrono::Local::now().format("[%H:%M:%S]"),
                                        requested.display_path(),
                                        dir.display_path()
                                    ));
                                    let refresh = update_state(
                                        self,
                                        Transition::ChangeLocation {
                                            pane: side,
                                            location: dir,
                                        },
                                    );
                                    // Forward the ReadDirectory the navigation asks for,
                                    // or the pane loads forever.
                                    result_obj.jobs_to_start.extend(refresh.jobs_to_start);
                                    let _ = tab_id;
                                    result_obj.ui_changed = true;
                                }
                                _ => {
                                    // Nothing in the chain survives — an unreachable host.
                                    // Now the modal is the right answer, and it names the
                                    // path the user actually asked for.
                                    if let Some(message) = original {
                                        let pane =
                                            spec.requesting_pane.and_then(|(tab_id, side)| {
                                                Some((tab_id, side, self.tab_number(tab_id)?))
                                            });
                                        match pane {
                                            Some((tab_id, side, number)) => {
                                                let side_word = match side {
                                                    crate::model::ActivePane::Left => "left",
                                                    crate::model::ActivePane::Right => "right",
                                                };
                                                self.dialogs
                                                    .push(crate::dialog::Dialog::read_failure(
                                                    crate::dialog::ReadFailureDialog::new(
                                                        tab_id,
                                                        side,
                                                        format!("Tab {number}, {side_word} pane"),
                                                        spec.origin,
                                                        requested.clone(),
                                                        &message,
                                                    ),
                                                ));
                                            }
                                            None => {
                                                // The tab closed while the search ran: there is
                                                // no pane to retry into, so no modal either.
                                                result_obj.task_panel_logs.push(format!(
                                                    "{} [FAIL] Read {}: {}",
                                                    chrono::Local::now().format("[%H:%M:%S]"),
                                                    requested.display_path(),
                                                    message
                                                ));
                                            }
                                        }
                                        result_obj.ui_changed = true;
                                    }
                                }
                            }
                        }
                        crate::job::JobKind::LoadMountTable => {
                            if let crate::job::OpResult::Success(
                                crate::job::SuccessData::MountTable(mounts),
                            ) = result
                            {
                                self.polling.mounts = mounts.clone();
                            }
                        }
                        crate::job::JobKind::ListDrives => {
                            // Append to the dialog that asked, if it is still open. A failed
                            // listing still ends its "listing drives…" row.
                            let drives = match result {
                                crate::job::OpResult::Success(
                                    crate::job::SuccessData::Drives(drives),
                                ) => drives.clone(),
                                _ => Vec::new(),
                            };
                            for dialog in self.dialogs.stack.iter_mut() {
                                if let crate::dialog::DialogContent::DriveSelection(d) =
                                    &mut dialog.content
                                {
                                    if d.loading_job_id == Some(*job_id) {
                                        d.drives.extend(drives.iter().cloned());
                                        d.loading_job_id = None;
                                        result_obj.ui_changed = true;
                                    }
                                }
                            }
                        }
                        crate::job::JobKind::ResolvePipeTarget { .. } => match result {
                            crate::job::OpResult::Success(crate::job::SuccessData::PipeTarget(
                                target,
                            )) => match target.clone() {
                                crate::pipe_to_action::PipeToActionResult::JumpToPath {
                                    location,
                                    cursor_name,
                                } => {
                                    // Navigate the active pane to the target location
                                    let pane = self.ui.active_pane;
                                    let tab = self.current_tab_mut();
                                    let tab_id = tab.id;
                                    let pane_model = match pane {
                                        crate::model::ActivePane::Left => &mut tab.left_pane,
                                        crate::model::ActivePane::Right => &mut tab.right_pane,
                                    };
                                    pane_model.current_location = location.clone();
                                    pane_model.entries.clear();
                                    pane_model.is_loading = true;
                                    pane_model.cursor = 0;
                                    pane_model.scroll_offset = 0;
                                    // Set when the picker returned a file: park the cursor on it
                                    // once the parent directory finishes loading.
                                    pane_model.pending_cursor_name = cursor_name;
                                    let job_spec = crate::job::JobSpec::new(
                                        crate::job::JobKind::ReadDirectory { location },
                                    )
                                    .with_requesting_pane(tab_id, pane);
                                    // ReadDirectory contract: the pane owns its read.
                                    pane_model.active_job_id = Some(job_spec.id);
                                    result_obj.jobs_to_start.push(job_spec);
                                    result_obj.ui_changed = true;
                                }
                                crate::pipe_to_action::PipeToActionResult::ClipText(text) => {
                                    result_obj.jobs_to_start.push(crate::job::JobSpec::new(
                                        crate::job::JobKind::SetClipboard { text },
                                    ));
                                }
                                crate::pipe_to_action::PipeToActionResult::ExecuteFile(path) => {
                                    let job_spec = crate::job::JobSpec::new(
                                        crate::job::JobKind::ExecuteCustomFunction {
                                            command: path.to_string_lossy().to_string(),
                                            working_dir: self
                                                .active_pane()
                                                .current_location
                                                .clone(),
                                            pipe_to_action: None,
                                            shell: None,
                                            suspend: false,
                                        },
                                    );
                                    result_obj.jobs_to_start.push(job_spec);
                                }
                                crate::pipe_to_action::PipeToActionResult::ExecuteFileWithEditor(
                                    path,
                                ) => {
                                    let kind = Self::editor_job(
                                        &self.config,
                                        path.to_string_lossy().to_string(),
                                        false,
                                    );
                                    result_obj.jobs_to_start.push(crate::job::JobSpec::new(kind));
                                }
                            },
                            crate::job::OpResult::Failed(e) => {
                                tracing::warn!("[CompleteJob] PipeToAction failed: {}", e);
                                result_obj
                                    .task_panel_logs
                                    .push(format!("  PipeToAction error: {}", e));
                                result_obj.ui_changed = true;
                            }
                            _ => {}
                        },
                        crate::job::JobKind::PreflightReversal {
                            actions,
                            operation_name,
                            resulting_is_undo,
                        } => {
                            if let crate::job::OpResult::Success(
                                crate::job::SuccessData::ReversalPreflight { ready, blocked },
                            ) = result
                            {
                                let verb = if *resulting_is_undo { "Undo" } else { "Redo" };
                                let title = format!("{verb} {operation_name}");
                                if blocked.is_empty() {
                                    let job = crate::job::JobSpec::new(
                                        crate::job::JobKind::ExecuteReversal {
                                            actions: ready.clone(),
                                            operation_name: operation_name.clone(),
                                            resulting_is_undo: *resulting_is_undo,
                                        },
                                    );
                                    let tab_id = self.current_tab().id;
                                    self.background_jobs.start_job(
                                        title.clone(),
                                        title,
                                        tab_id,
                                        String::new(),
                                        job.clone(),
                                    );
                                    result_obj.jobs_to_start.push(job);
                                } else {
                                    // Some rows are blocked — say which, and let the user
                                    // decide whether to run just the ready ones.
                                    self.dialogs.push(crate::dialog::Dialog::action_confirm(
                                        title,
                                        crate::job::blocked_summary(
                                            ready.len(),
                                            actions.len(),
                                            *resulting_is_undo,
                                            blocked,
                                        ),
                                        None,
                                        crate::dialog::ConfirmableAction::ExecuteReversal {
                                            actions: ready.clone(),
                                            operation_name: operation_name.clone(),
                                            resulting_is_undo: *resulting_is_undo,
                                        },
                                    ));
                                }
                                result_obj.ui_changed = true;
                            }
                        }
                        crate::job::JobKind::LoadFileForViewer { .. } => {
                            // Buffer was already delivered via ViewerReady event.
                            // On final Completed just mark loading as done -- on the
                            // viewer that started this job, which a tab hand-off may
                            // have moved off screen since (see `viewer_for_job`).
                            if let crate::job::OpResult::Success(_) = result {
                                if let Some((viewer, _)) = self.viewer_for_job(*job_id) {
                                    viewer.is_loading = false;
                                }
                                result_obj.ui_changed = true;
                            }
                        }
                        crate::job::JobKind::ViewerSearch { .. } => {
                            // Results delivered via ViewerSearchComplete event; nothing to do.
                        }
                        crate::job::JobKind::CompareFiles { .. } => {
                            if let crate::job::OpResult::Success(
                                crate::job::SuccessData::ComparisonResult(diff),
                            ) = result
                            {
                                let comp_res = update_state(
                                    self,
                                    Transition::ShowComparisonView { diff: diff.clone() },
                                );
                                result_obj.ui_changed = comp_res.ui_changed;
                            }
                        }
                        crate::job::JobKind::Copy { dest, .. }
                        | crate::job::JobKind::ExtractArchive { dest, .. }
                        | crate::job::JobKind::CreateArchive { dest, .. }
                        | crate::job::JobKind::SplitFile { dest_dir: dest, .. } => {
                            for (tab_idx, tab) in self.tabs.tabs.iter().enumerate() {
                                if tab.left_pane.current_location == *dest {
                                    result_obj.panes_to_refresh.push(PaneRefresh {
                                        tab_id: tab_idx,
                                        pane: crate::model::ActivePane::Left,
                                    });
                                }
                                if tab.right_pane.current_location == *dest {
                                    result_obj.panes_to_refresh.push(PaneRefresh {
                                        tab_id: tab_idx,
                                        pane: crate::model::ActivePane::Right,
                                    });
                                }
                            }
                        }
                        // Restore is the inverse of MoveToTrash, but it *adds* entries
                        // back rather than removing them, so the in-memory path used by
                        // Delete/MoveToTrash does not apply — the restored files are not
                        // in any pane's list to begin with. Refresh whichever panes are
                        // showing a destination directory instead.
                        //
                        // Locations come from the outcomes, not the job spec: only
                        // targets that actually succeeded should trigger a re-read.
                        crate::job::JobKind::RestoreFromTrash { .. } => {
                            if let crate::job::OpResult::Success(
                                crate::job::SuccessData::TrashRestored(outcomes),
                            ) = result
                            {
                                let restored_dirs: Vec<_> = outcomes
                                    .iter()
                                    .filter(|o| o.result.is_ok())
                                    .filter_map(|o| o.original.parent())
                                    .collect();

                                for dir in &restored_dirs {
                                    self.cache.invalidate(dir);
                                    self.navigation_cache.invalidate_prefix(dir);
                                }

                                for (tab_idx, tab) in self.tabs.tabs.iter().enumerate() {
                                    if restored_dirs.contains(&tab.left_pane.current_location) {
                                        result_obj.panes_to_refresh.push(PaneRefresh {
                                            tab_id: tab_idx,
                                            pane: crate::model::ActivePane::Left,
                                        });
                                    }
                                    if restored_dirs.contains(&tab.right_pane.current_location) {
                                        result_obj.panes_to_refresh.push(PaneRefresh {
                                            tab_id: tab_idx,
                                            pane: crate::model::ActivePane::Right,
                                        });
                                    }
                                }
                            }
                        }
                        crate::job::JobKind::JoinFiles { dest, .. } => {
                            if let Some(parent) = dest.parent() {
                                for (tab_idx, tab) in self.tabs.tabs.iter().enumerate() {
                                    if tab.left_pane.current_location == parent {
                                        result_obj.panes_to_refresh.push(PaneRefresh {
                                            tab_id: tab_idx,
                                            pane: crate::model::ActivePane::Left,
                                        });
                                    }
                                    if tab.right_pane.current_location == parent {
                                        result_obj.panes_to_refresh.push(PaneRefresh {
                                            tab_id: tab_idx,
                                            pane: crate::model::ActivePane::Right,
                                        });
                                    }
                                }
                            }
                        }
                        crate::job::JobKind::Move { sources, dest } => {
                            for (tab_idx, tab) in self.tabs.tabs.iter().enumerate() {
                                if tab.left_pane.current_location == *dest {
                                    result_obj.panes_to_refresh.push(PaneRefresh {
                                        tab_id: tab_idx,
                                        pane: crate::model::ActivePane::Left,
                                    });
                                }
                                if tab.right_pane.current_location == *dest {
                                    result_obj.panes_to_refresh.push(PaneRefresh {
                                        tab_id: tab_idx,
                                        pane: crate::model::ActivePane::Right,
                                    });
                                }
                            }
                            for source in sources {
                                if let Some(parent) = source.parent() {
                                    for (tab_idx, tab) in self.tabs.tabs.iter().enumerate() {
                                        if tab.left_pane.current_location == parent {
                                            result_obj.panes_to_refresh.push(PaneRefresh {
                                                tab_id: tab_idx,
                                                pane: crate::model::ActivePane::Left,
                                            });
                                        }
                                        if tab.right_pane.current_location == parent {
                                            result_obj.panes_to_refresh.push(PaneRefresh {
                                                tab_id: tab_idx,
                                                pane: crate::model::ActivePane::Right,
                                            });
                                        }
                                    }
                                }
                            }
                            self.unmark_all_panes();
                        }
                        crate::job::JobKind::Rename { from, to } => {
                            // In-memory update: no ReadDirectory needed for a single rename.
                            // Guard on the record's own `succeeded` flag, not the outer
                            // OpResult variant — execute_rename (Phase 7.6) always returns
                            // OpResult::Success now, even when the rename itself failed (the
                            // failure is recorded per-record instead of failing the whole
                            // job), so checking the raw OpResult variant here would patch
                            // the pane even on a failed rename.
                            let renamed_ok = if let crate::job::OpResult::Success(
                                crate::job::SuccessData::OperationRecords(records),
                            ) = result
                            {
                                records.first().is_some_and(|r| r.succeeded)
                            } else {
                                false
                            };
                            if renamed_ok {
                                let new_name = to
                                    .path()
                                    .and_then(|p| p.file_name())
                                    .map(|n| n.to_string_lossy().into_owned())
                                    .unwrap_or_default();
                                if !new_name.is_empty() {
                                    let pane_height = self.ui.layout.pane_height;
                                    let scroll_offset = self.config.ui.scroll_offset;
                                    for tab in self.tabs.tabs.iter_mut() {
                                        for pane in [&mut tab.left_pane, &mut tab.right_pane] {
                                            if let Some(e) = pane
                                                .raw_entries
                                                .iter_mut()
                                                .find(|e| &e.location == from)
                                            {
                                                e.name = new_name.clone();
                                                e.location = to.clone();
                                                if let Some(measured) =
                                                    pane.size_generations.remove(from)
                                                {
                                                    pane.size_generations
                                                        .insert(to.clone(), measured);
                                                }
                                                pane.mark_listing_changed();
                                            }
                                            pane.apply_sort();
                                            pane.apply_current_filter();
                                            pane.update_scroll(pane_height, scroll_offset);
                                        }
                                    }
                                    result_obj.ui_changed = true;
                                }
                            }
                        }
                        // Delete: in-memory removal, but only for targets whose
                        // OperationRecord actually succeeded. execute_delete
                        // (Phase 7.6) always returns OpResult::Success now, even
                        // when some/all deletes failed (the failure is recorded
                        // per-record instead of failing the whole job), so
                        // guarding on the outer OpResult variant — as this arm
                        // used to, and as the MoveToTrash arm below still does —
                        // would retain-filter every target out of the pane,
                        // including ones that failed to delete and are still on
                        // disk. Build the set of Locations that actually got
                        // deleted from the records themselves instead.
                        crate::job::JobKind::Delete { .. } => {
                            if let crate::job::OpResult::Success(
                                crate::job::SuccessData::OperationRecords(records),
                            ) = result
                            {
                                let succeeded: std::collections::HashSet<_> = records
                                    .iter()
                                    .filter(|r| r.succeeded)
                                    .filter_map(|r| r.source.clone())
                                    .collect();
                                let pane_height = self.ui.layout.pane_height;
                                let scroll_offset = self.config.ui.scroll_offset;
                                let mut any_changed = false;
                                for tab in self.tabs.tabs.iter_mut() {
                                    for pane in [&mut tab.left_pane, &mut tab.right_pane] {
                                        let before = pane.raw_entries.len();
                                        pane.raw_entries
                                            .retain(|e| !succeeded.contains(&e.location));
                                        if pane.raw_entries.len() != before {
                                            pane.apply_current_filter();
                                            pane.apply_sort();
                                            if pane.entries.is_empty() {
                                                pane.cursor = 0;
                                            } else {
                                                pane.cursor =
                                                    pane.cursor.min(pane.entries.len() - 1);
                                            }
                                            pane.update_scroll(pane_height, scroll_offset);
                                            pane.mark_listing_changed();
                                            any_changed = true;
                                        }
                                    }
                                }
                                if any_changed {
                                    result_obj.ui_changed = true;
                                }
                            } else {
                                // Cancelled or some other non-record outcome: we
                                // don't know which targets (if any) were actually
                                // deleted before stopping, so force a full refresh
                                // instead of guessing.
                                result_obj.panes_to_refresh.push(PaneRefresh {
                                    tab_id: self.tabs.active_index,
                                    pane: self.ui.active_pane,
                                });
                            }
                            self.unmark_all_panes();
                        }
                        // MoveToTrash: from the pane's point of view it simply
                        // removes the targets from their directory. Without it a
                        // successful trash move left the entries listed and still
                        // marked until something else forced a refresh — the
                        // Layer 1 refresh contract in plan/ROADMAP.md was not
                        // being met.
                        //
                        // Unlike Delete above, execute_move_to_trash's SuccessData
                        // shape (TrashMoved) predates the Phase 7.6 Operation
                        // Report conversion and isn't migrated by this plan (see
                        // Task 5 follow-up notes), so this arm is left on its
                        // original outer-OpResult gate.
                        crate::job::JobKind::MoveToTrash { targets, .. } => {
                            if let crate::job::OpResult::Success(_) = result {
                                // In-memory removal: remove deleted entries from all panes without
                                // triggering a full ReadDirectory (same approach as Rename).
                                let pane_height = self.ui.layout.pane_height;
                                let scroll_offset = self.config.ui.scroll_offset;
                                let mut any_changed = false;
                                for tab in self.tabs.tabs.iter_mut() {
                                    for pane in [&mut tab.left_pane, &mut tab.right_pane] {
                                        let before = pane.raw_entries.len();
                                        pane.raw_entries.retain(|e| !targets.contains(&e.location));
                                        if pane.raw_entries.len() != before {
                                            pane.apply_current_filter();
                                            pane.apply_sort();
                                            if pane.entries.is_empty() {
                                                pane.cursor = 0;
                                            } else {
                                                pane.cursor =
                                                    pane.cursor.min(pane.entries.len() - 1);
                                            }
                                            pane.update_scroll(pane_height, scroll_offset);
                                            pane.mark_listing_changed();
                                            any_changed = true;
                                        }
                                    }
                                }
                                if any_changed {
                                    result_obj.ui_changed = true;
                                }
                            } else {
                                result_obj.panes_to_refresh.push(PaneRefresh {
                                    tab_id: self.tabs.active_index,
                                    pane: self.ui.active_pane,
                                });
                            }
                            self.unmark_all_panes();
                        }
                        // ExecuteReversal (Phase 7.6 Undo/Redo): a batch of
                        // heterogeneous actions (create/delete/move/restore/
                        // attribute-and-timestamp-change), each potentially
                        // touching a different directory. Unlike Delete above,
                        // an in-memory patch isn't attempted here — the
                        // record shapes are too varied (entries need adding,
                        // removing, relocating, or field-patching depending
                        // on which ReversalAction ran) for a targeted retain/
                        // patch to be worth the complexity. Instead, collect
                        // every directory any record's source/destination
                        // lives in and force a full refresh of any pane
                        // currently showing one of them — correctness over
                        // optimism, same reasoning as the Cancelled fallback
                        // in the Delete arm above, just applied unconditionally
                        // here since heterogeneity makes "guess what changed"
                        // unreliable even on success.
                        crate::job::JobKind::ExecuteReversal { .. } => {
                            let mut affected_dirs = std::collections::HashSet::new();
                            if let crate::job::OpResult::Success(
                                crate::job::SuccessData::OperationRecords(records),
                            ) = result
                            {
                                for record in records {
                                    if let Some(loc) = &record.source {
                                        if let Some(parent) = loc.parent() {
                                            affected_dirs.insert(parent);
                                        }
                                    }
                                    if let Some(loc) = &record.destination {
                                        if let Some(parent) = loc.parent() {
                                            affected_dirs.insert(parent);
                                        }
                                    }
                                }
                            }
                            if affected_dirs.is_empty() {
                                // Cancelled, or a result shape with no
                                // records to derive directories from — we
                                // don't know what (if anything) changed, so
                                // fall back to refreshing the active pane
                                // rather than refreshing nothing.
                                result_obj.panes_to_refresh.push(PaneRefresh {
                                    tab_id: self.tabs.active_index,
                                    pane: self.ui.active_pane,
                                });
                            } else {
                                for (tab_idx, tab) in self.tabs.tabs.iter().enumerate() {
                                    if affected_dirs.contains(&tab.left_pane.current_location) {
                                        result_obj.panes_to_refresh.push(PaneRefresh {
                                            tab_id: tab_idx,
                                            pane: crate::model::ActivePane::Left,
                                        });
                                    }
                                    if affected_dirs.contains(&tab.right_pane.current_location) {
                                        result_obj.panes_to_refresh.push(PaneRefresh {
                                            tab_id: tab_idx,
                                            pane: crate::model::ActivePane::Right,
                                        });
                                    }
                                }
                            }
                        }
                        crate::job::JobKind::Mkdir { location } => {
                            // The record, not the job result, says whether it was made.
                            if let crate::job::OpResult::Success(
                                crate::job::SuccessData::OperationRecords(records),
                            ) = result
                            {
                                if records.iter().any(|r| r.succeeded) {
                                    self.put_cursor_on_created(location);
                                }
                            }
                            result_obj.panes_to_refresh.push(PaneRefresh {
                                tab_id: self.tabs.active_index,
                                pane: self.ui.active_pane,
                            });
                        }
                        crate::job::JobKind::PatternRename { .. }
                        | crate::job::JobKind::CreateFile { .. } => {
                            result_obj.panes_to_refresh.push(PaneRefresh {
                                tab_id: self.tabs.active_index,
                                pane: self.ui.active_pane,
                            });
                        }
                        // Unlike Mkdir/CreateFile, the link lands in the
                        // *opposite* pane's directory (design: dest_dir is
                        // always `state.opposite_pane()`), so refreshing
                        // "the active pane" is wrong here — find whichever
                        // pane is actually showing that directory, same
                        // pattern as Copy/Move/JoinFiles above.
                        crate::job::JobKind::CreateLink { link_path, .. } => {
                            if let Some(parent) = link_path.parent() {
                                for (tab_idx, tab) in self.tabs.tabs.iter().enumerate() {
                                    if tab.left_pane.current_location == parent {
                                        result_obj.panes_to_refresh.push(PaneRefresh {
                                            tab_id: tab_idx,
                                            pane: crate::model::ActivePane::Left,
                                        });
                                    }
                                    if tab.right_pane.current_location == parent {
                                        result_obj.panes_to_refresh.push(PaneRefresh {
                                            tab_id: tab_idx,
                                            pane: crate::model::ActivePane::Right,
                                        });
                                    }
                                }
                            }
                        }
                        crate::job::JobKind::CalculateSize { location } => {
                            if let crate::job::OpResult::Success(
                                crate::job::SuccessData::SizeCalculated(size),
                            ) = result
                            {
                                // Written to `raw_entries` too: `entries` is rebuilt from
                                // it on every filter/sort, which used to wipe the size.
                                for tab in self.tabs.tabs.iter_mut() {
                                    tab.left_pane.set_calculated_size(location, *size);
                                    tab.right_pane.set_calculated_size(location, *size);
                                }
                            }
                        }
                        crate::job::JobKind::ExecuteCustomFunction {
                            command,
                            working_dir,
                            pipe_to_action,
                            ..
                        } => {
                            // Only `Suspend: false` runs reach the pool; they shared the
                            // console with rwf, so take it back whatever the outcome.
                            result_obj.reclaim_terminal = true;
                            match result {
                                crate::job::OpResult::Failed(ref e) => {
                                    tracing::info!("[CompleteJob] ExecuteCustomFunction FAILED: cmd={:?} stderr={:?}", command, e.trim());
                                }
                                crate::job::OpResult::Success(
                                    crate::job::SuccessData::CustomFunctionOutput(ref out),
                                ) => {
                                    tracing::info!("[CompleteJob] ExecuteCustomFunction OK: pipe_to_action={:?} stdout={:?}", pipe_to_action, out.trim());
                                }
                                _ => {}
                            }
                            if let crate::job::OpResult::Success(
                                crate::job::SuccessData::CustomFunctionOutput(ref stdout),
                            ) = result
                            {
                                // Handle PipeToAction first — the output drives navigation/execution
                                if let Some(ref action) = pipe_to_action {
                                    // Strip whitespace then surrounding quotes that cmd.exe echo may leave
                                    let output = stdout.trim().trim_matches('"');
                                    tracing::info!(
                                        "[CompleteJob] PipeToAction={:?} output={:?}",
                                        action,
                                        output
                                    );
                                    let cwd = match working_dir {
                                        crate::model::Location::Local(p) => p.clone(),
                                        other => std::path::PathBuf::from(other.display_path()),
                                    };
                                    if matches!(action, crate::pipe_to_action::PipeToAction::ClipText) {
                                        // Text, not a path: nothing to check.
                                        result_obj.jobs_to_start.push(crate::job::JobSpec::new(
                                            crate::job::JobKind::SetClipboard {
                                                text: output.to_string(),
                                            },
                                        ));
                                    } else {
                                        // Deciding what the printed path *is* takes a stat, and
                                        // the path may sit on a dead mount: a worker resolves it
                                        // and the `ResolvePipeTarget` arm below acts on the answer.
                                        // This used to run right here (Phase 7.21-B).
                                        result_obj.jobs_to_start.push(crate::job::JobSpec::new(
                                            crate::job::JobKind::ResolvePipeTarget {
                                                action: action.clone(),
                                                output: output.to_string(),
                                                working_dir: cwd,
                                            },
                                        ));
                                    }
                                } else {
                                    // No pipe_to_action: check for editor-closed reload prompt,
                                    // otherwise refresh the active pane.
                                    let config_manager = crate::config::ConfigManager::new();
                                    let config_path =
                                        config_manager.config_path().to_string_lossy().to_string();
                                    if command.contains(&config_path) {
                                        let dialog = crate::dialog::Dialog::action_confirm(
                                            "Configuration Editor Closed",
                                            "Reload configuration?",
                                            None,
                                            crate::dialog::ConfirmableAction::ReloadConfig,
                                        );
                                        self.dialogs.push(dialog);
                                    } else {
                                        result_obj.panes_to_refresh.push(PaneRefresh {
                                            tab_id: self.tabs.active_index,
                                            pane: self.ui.active_pane,
                                        });
                                    }
                                }
                            }
                        }
                        crate::job::JobKind::SpawnProcess {
                            args, wait: true, ..
                        } => {
                            // GUI editor launched with wait_for_exit=true (config editor): the job
                            // only completes once the editor process exits, so a Success here means
                            // "editor closed" — show the reload prompt if it was the config file.
                            if let crate::job::OpResult::Success(_) = result {
                                let config_manager = crate::config::ConfigManager::new();
                                let config_path =
                                    config_manager.config_path().to_string_lossy().to_string();
                                if args.iter().any(|a| a == &config_path) {
                                    let dialog = crate::dialog::Dialog::action_confirm(
                                        "Configuration Editor Closed",
                                        "Reload configuration?",
                                        None,
                                        crate::dialog::ConfirmableAction::ReloadConfig,
                                    );
                                    self.dialogs.push(dialog);
                                }
                            }
                        }
                        crate::job::JobKind::CollectJumpCandidates { include_files, .. } => {
                            if let crate::job::OpResult::Success(
                                crate::job::SuccessData::JumpCandidates(new_candidates),
                            ) = result
                            {
                                let include_files = *include_files;
                                let job_id_val = *job_id;
                                for dialog in self.dialogs.stack.iter_mut().rev() {
                                    let matched = match &dialog.content {
                                        crate::dialog::DialogContent::JumpToFile(
                                            crate::dialog::JumpToFileDialog {
                                                loading_job_id,
                                                ..
                                            },
                                        ) => *loading_job_id == Some(job_id_val),
                                        crate::dialog::DialogContent::JumpToPath(
                                            crate::dialog::JumpToPathDialog {
                                                loading_job_id,
                                                ..
                                            },
                                        ) => !include_files && *loading_job_id == Some(job_id_val),
                                        _ => false,
                                    };
                                    if matched {
                                        match &mut dialog.content {
                                            crate::dialog::DialogContent::JumpToFile(
                                                crate::dialog::JumpToFileDialog {
                                                    candidates,
                                                    suggestions,
                                                    dir_paths,
                                                    loading_job_id,
                                                    query,
                                                    ..
                                                },
                                            ) => {
                                                let mut seen: std::collections::HashSet<String> =
                                                    candidates.iter().cloned().collect();
                                                for (c, is_dir) in new_candidates {
                                                    if seen.insert(c.clone()) {
                                                        candidates.push(c.clone());
                                                        if *is_dir {
                                                            dir_paths.insert(c.clone());
                                                        }
                                                    }
                                                }
                                                *loading_job_id = None;
                                                *suggestions = crate::dialog::filter_jump_to_file_suggestions(candidates, query);
                                                result_obj.ui_changed = true;
                                            }
                                            crate::dialog::DialogContent::JumpToPath(
                                                crate::dialog::JumpToPathDialog {
                                                    candidates,
                                                    suggestions,
                                                    loading_job_id,
                                                    query,
                                                    ..
                                                },
                                            ) => {
                                                let mut seen: std::collections::HashSet<String> =
                                                    candidates.iter().cloned().collect();
                                                // JumpToPath collects directories only, so the
                                                // flag carries no information here.
                                                for (c, _is_dir) in new_candidates {
                                                    if seen.insert(c.clone()) {
                                                        candidates.push(c.clone());
                                                    }
                                                }
                                                *loading_job_id = None;
                                                *suggestions = crate::dialog::filter_jump_to_path_suggestions(candidates, query);
                                                result_obj.ui_changed = true;
                                            }
                                            _ => {}
                                        }
                                        break;
                                    }
                                }
                            }
                        }
                        crate::job::JobKind::DetectFileType { path, purpose } => {
                            if let crate::job::OpResult::Success(
                                crate::job::SuccessData::FileTypeDetected { kind, header_bytes },
                            ) = result
                            {
                                match purpose {
                                    crate::job::DetectFileTypePurpose::CheckAssociationMismatch {
                                        command,
                                        working_dir,
                                        shell,
                                    } => {
                                        // Unlike CollectJumpCandidates above, this arm doesn't match
                                        // completion against a `loading_job_id` still open on some
                                        // dialog — there's nothing to correlate against. The purpose
                                        // captured command/working_dir/shell at job-creation time, so
                                        // this job carries everything needed to complete the action on
                                        // its own; even a "stale" confirm just re-runs the originally
                                        // captured command, which is harmless. No staleness guard needed.
                                        let ext = path
                                            .extension()
                                            .and_then(|e| e.to_str())
                                            .unwrap_or("");
                                        if self.config.magic_byte_detection_enabled
                                            && crate::magic::is_mismatch(ext, *kind)
                                        {
                                            let filename = path
                                                .file_name()
                                                .map(|n| n.to_string_lossy().to_string())
                                                .unwrap_or_else(|| path.display().to_string());
                                            let ext_note = if ext.is_empty() {
                                                "no extension".to_string()
                                            } else {
                                                format!(".{}", ext)
                                            };
                                            result_obj.task_panel_logs.push(format!(
                                                "[Warning] Type mismatch: {} looks like {} (extension {})",
                                                filename,
                                                kind.label(),
                                                ext_note
                                            ));
                                            let dialog = crate::dialog::Dialog::type_mismatch_warning(
                                                path.clone(),
                                                *kind,
                                                command.clone(),
                                                working_dir.clone(),
                                                shell.clone(),
                                            );
                                            self.dialogs.push(dialog);
                                            result_obj.ui_changed = true;
                                        } else {
                                            result_obj.jobs_to_start.push(
                                                crate::job::JobSpec::execute_association(
                                                    command.clone(),
                                                    working_dir.clone(),
                                                    shell.clone(),
                                                ),
                                            );
                                        }
                                    }
                                    crate::job::DetectFileTypePurpose::FallbackOpen { location } => {
                                        // Neither an ExtensionAssociation nor a FileTypeMapping
                                        // matched this file's extension (Phase 7.3 §6). Route by
                                        // the detected content: a known non-text kind opens via
                                        // the OS default association; Unknown falls through to
                                        // the internal text viewer exactly as before this task.
                                        open_by_detected_kind(self, *kind, location, &mut result_obj);
                                    }
                                    crate::job::DetectFileTypePurpose::ResolveAssociation {
                                        location,
                                    } => {
                                        // Detect-then-resolve (Phase 7.3b): we now have the
                                        // detected kind, so resolve candidates FileType-first with
                                        // extension fallback via the shared `candidates_for` (same
                                        // logic the DetectFileTypesBatch arm below uses).
                                        let ext_lower = path
                                            .extension()
                                            .and_then(|e| e.to_str())
                                            .map(|e| e.to_lowercase())
                                            .unwrap_or_default();
                                        let candidates =
                                            crate::state::file_open::candidates_for(self, *kind, &ext_lower);
                                        match candidates.len() {
                                            0 => {
                                                // No association matched even with content-type
                                                // awareness — same fallback FallbackOpen would have
                                                // used, reusing the kind we already detected instead
                                                // of starting a second detect job.
                                                open_by_detected_kind(
                                                    self, *kind, location, &mut result_obj,
                                                );
                                            }
                                            1 => {
                                                let assoc = &candidates[0];
                                                match crate::state::file_open::expand_association_command(
                                                    self, assoc,
                                                ) {
                                                    Ok((command, working_dir, shell)) => {
                                                        // Mirrors CheckAssociationMismatch's mismatch
                                                        // gate above — we already have `kind` in hand,
                                                        // so no second detect job is started.
                                                        if self.config.magic_byte_detection_enabled
                                                            && crate::magic::is_mismatch(
                                                                &ext_lower, *kind,
                                                            )
                                                        {
                                                            let filename = path
                                                                .file_name()
                                                                .map(|n| {
                                                                    n.to_string_lossy().to_string()
                                                                })
                                                                .unwrap_or_else(|| {
                                                                    path.display().to_string()
                                                                });
                                                            let ext_note = if ext_lower.is_empty() {
                                                                "no extension".to_string()
                                                            } else {
                                                                format!(".{}", ext_lower)
                                                            };
                                                            result_obj.task_panel_logs.push(format!(
                                                                "[Warning] Type mismatch: {} looks like {} (extension {})",
                                                                filename,
                                                                kind.label(),
                                                                ext_note
                                                            ));
                                                            let dialog =
                                                                crate::dialog::Dialog::type_mismatch_warning(
                                                                    path.clone(),
                                                                    *kind,
                                                                    command,
                                                                    working_dir,
                                                                    shell,
                                                                );
                                                            self.dialogs.push(dialog);
                                                            result_obj.ui_changed = true;
                                                        } else {
                                                            result_obj.jobs_to_start.push(
                                                                crate::job::JobSpec::execute_association(
                                                                    command, working_dir, shell,
                                                                ),
                                                            );
                                                        }
                                                    }
                                                    Err(_) => {
                                                        tracing::debug!("ResolveAssociation: association command expansion failed, falling back to viewer");
                                                        let sub_res = update_state(
                                                            self,
                                                            Transition::OpenTextViewer {
                                                                location: location.clone(),
                                                            },
                                                        );
                                                        result_obj.absorb(sub_res);
                                                    }
                                                }
                                            }
                                            _ => {
                                                let dialog = crate::dialog::Dialog::open_with_picker(
                                                    vec![path.clone()],
                                                    candidates,
                                                    Some(*kind),
                                                );
                                                self.dialogs.push(dialog);
                                                result_obj.ui_changed = true;
                                            }
                                        }
                                    }
                                    crate::job::DetectFileTypePurpose::FileInfoDisplay => {
                                        // On-demand detection requested from the still-open File
                                        // Information dialog (Phase 7.3 §7). Mirrors the
                                        // CollectJumpCandidates pattern above: scan the dialog
                                        // stack (not just the top) for the FileInfo dialog whose
                                        // detected_type_job_id matches this completed job, since
                                        // other dialogs may have been pushed on top meanwhile.
                                        let job_id_val = *job_id;
                                        for dialog in self.dialogs.stack.iter_mut().rev() {
                                            if let crate::dialog::DialogContent::FileInfo(
                                                d,
                                            ) = &mut dialog.content
                                            {
                                                if d.detected_type_job_id == Some(job_id_val) {
                                                    let ext = path
                                                        .extension()
                                                        .and_then(|e| e.to_str())
                                                        .unwrap_or("");
                                                    let label = kind.label().to_string();
                                                    let label = if crate::magic::is_mismatch(
                                                        ext, *kind,
                                                    ) {
                                                        if ext.is_empty() {
                                                            format!(
                                                                "{} (mismatch — file has no extension)",
                                                                label
                                                            )
                                                        } else {
                                                            format!(
                                                                "{} (mismatch — extension implies .{})",
                                                                label, ext
                                                            )
                                                        }
                                                    } else {
                                                        label
                                                    };
                                                    result_obj.task_panel_logs.push(format!(
                                                        "[System] Detected type: {} for {}",
                                                        label, d.file_name
                                                    ));
                                                    d.detected_type = Some(label);
                                                    d.detecting = false;
                                                    d.detected_type_job_id = None;
                                                    // Retain only the first 64 bytes for
                                                    // display — the dialog shows at most 4
                                                    // hex rows (16 bytes each), and truncating
                                                    // here (rather than at render time) keeps
                                                    // the dialog struct itself small; nothing
                                                    // downstream needs the full ≤300-byte
                                                    // sniff sample.
                                                    let truncated_header: Vec<u8> =
                                                        header_bytes.iter().take(64).copied().collect();
                                                    // Auto-detect on the same (truncated) bytes
                                                    // that get stored/displayed, so the initial
                                                    // encoding shown always matches what's on
                                                    // screen. This is just the starting point —
                                                    // the user can cycle away from it with `e`
                                                    // (Phase 7.3b, Task 12).
                                                    d.header_encoding = Some(
                                                        crate::model::viewer::TextEncoding::detect(
                                                            &truncated_header,
                                                        ),
                                                    );
                                                    d.header_bytes = Some(truncated_header);
                                                    result_obj.ui_changed = true;
                                                    break;
                                                }
                                            }
                                        }
                                    }
                                    crate::job::DetectFileTypePurpose::ContextMenuLabel => {
                                        // Live detection for the "Open With..." row label
                                        // (Phase 7.3b, Task 9). Same stack-scan pattern as
                                        // FileInfoDisplay above: find the ContextMenu dialog
                                        // whose detected_type_job_id matches this completed job
                                        // (other dialogs may have been pushed on top meanwhile).
                                        let job_id_val = *job_id;
                                        for dialog in self.dialogs.stack.iter_mut().rev() {
                                            if let crate::dialog::DialogContent::ContextMenu(
                                                d,
                                            ) = &mut dialog.content
                                            {
                                                if d.detected_type_job_id == Some(job_id_val) {
                                                    d.detected_type_label =
                                                        Some(kind.label().to_string());
                                                    d.detected_type_job_id = None;
                                                    result_obj.ui_changed = true;
                                                    break;
                                                }
                                            }
                                        }
                                    }
                                }
                            } else if let crate::job::DetectFileTypePurpose::CheckAssociationMismatch {
                                command,
                                working_dir,
                                shell,
                            } = purpose
                            {
                                // Fail-open: detection failed (e.g. a non-Local `display_path()`
                                // like "archive.zip#inner/notes.txt" isn't a real filesystem path
                                // that `std::fs::File::open` can read) or was cancelled. Don't
                                // block the user's explicit association — run the command anyway.
                                // This restores exact pre-7.3 behavior: ExecuteAssociationChecked
                                // used to go straight to ExecuteAssociation -> ExecuteCustomFunction,
                                // which silently no-ops for a non-Local working_dir on its own.
                                result_obj.jobs_to_start.push(
                                    crate::job::JobSpec::execute_association(
                                        command.clone(),
                                        working_dir.clone(),
                                        shell.clone(),
                                    ),
                                );
                            } else if let crate::job::DetectFileTypePurpose::FallbackOpen {
                                location,
                            } = purpose
                            {
                                // Safety net: the detect job failed or was cancelled (e.g. the
                                // file became unreadable between listing and detection, or a
                                // non-Local location slipped through despite the CheckFallbackFileType
                                // guard). Don't silently drop the open — fall back to the text
                                // viewer, matching pre-Task-5 behavior for this fallback path.
                                let sub_res = update_state(
                                    self,
                                    Transition::OpenTextViewer {
                                        location: location.clone(),
                                    },
                                );
                                result_obj.absorb(sub_res);
                            } else if let crate::job::DetectFileTypePurpose::ResolveAssociation {
                                location,
                            } = purpose
                            {
                                // Fail-open (Phase 7.3b): detection failed or was cancelled, so
                                // there's no detected kind to resolve FileType-matching candidates
                                // with. Fall back to extension-only resolution (pure-extension
                                // entries — same rules as the flag-off path) rather than dropping
                                // the open entirely.
                                let ext_lower = path
                                    .extension()
                                    .and_then(|e| e.to_str())
                                    .map(|e| e.to_lowercase())
                                    .unwrap_or_default();
                                let candidates = if ext_lower.is_empty() {
                                    Vec::new()
                                } else {
                                    crate::state::file_open::candidates_for_extension(self, &ext_lower)
                                };
                                match candidates.len() {
                                    0 => {
                                        // No kind available to try OpenWithSystem — pre-7.3
                                        // behavior for "no candidates" was the text viewer, so
                                        // that's the safety net here too.
                                        let sub_res = update_state(
                                            self,
                                            Transition::OpenTextViewer {
                                                location: location.clone(),
                                            },
                                        );
                                        result_obj.absorb(sub_res);
                                    }
                                    1 => {
                                        let assoc = &candidates[0];
                                        if let Ok((command, working_dir, shell)) =
                                            crate::state::file_open::expand_association_command(self, assoc)
                                        {
                                            result_obj.jobs_to_start.push(
                                                crate::job::JobSpec::execute_association(
                                                    command, working_dir, shell,
                                                ),
                                            );
                                        } else {
                                            let sub_res = update_state(
                                                self,
                                                Transition::OpenTextViewer {
                                                    location: location.clone(),
                                                },
                                            );
                                            result_obj.absorb(sub_res);
                                        }
                                    }
                                    _ => {
                                        let dialog = crate::dialog::Dialog::open_with_picker(
                                            vec![path.clone()],
                                            candidates,
                                            None,
                                        );
                                        self.dialogs.push(dialog);
                                        result_obj.ui_changed = true;
                                    }
                                }
                            } else if matches!(
                                purpose,
                                crate::job::DetectFileTypePurpose::FileInfoDisplay
                            ) {
                                // Detection failed or was cancelled — clear `detecting` so the
                                // dialog doesn't show "Detecting..." forever. Scan the stack the
                                // same way as the success path above.
                                let job_id_val = *job_id;
                                for dialog in self.dialogs.stack.iter_mut().rev() {
                                    if let crate::dialog::DialogContent::FileInfo(d) =
                                        &mut dialog.content
                                    {
                                        if d.detected_type_job_id == Some(job_id_val) {
                                            d.detecting = false;
                                            d.detected_type_job_id = None;
                                            d.detected_type = Some("detection failed".to_string());
                                            result_obj.ui_changed = true;
                                            break;
                                        }
                                    }
                                }
                            } else if matches!(
                                purpose,
                                crate::job::DetectFileTypePurpose::ContextMenuLabel
                            ) {
                                // Detection failed or was cancelled — clear the in-flight job id
                                // so the row doesn't show "(detecting...)" forever. Same
                                // stack-scan pattern as FileInfoDisplay's failure arm above.
                                let job_id_val = *job_id;
                                for dialog in self.dialogs.stack.iter_mut().rev() {
                                    if let crate::dialog::DialogContent::ContextMenu(d) =
                                        &mut dialog.content
                                    {
                                        if d.detected_type_job_id == Some(job_id_val) {
                                            d.detected_type_job_id = None;
                                            d.detected_type_label =
                                                Some("detection failed".to_string());
                                            result_obj.ui_changed = true;
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                        // Batch "Open With..." (Phase 7.3 §3, multi-select): 2+ marked files
                        // were detected together for grouping purposes only — each group's
                        // execution still goes through the same per-file ExecuteAssociationChecked
                        // gate as the single-file flow (see `checked_association_job`), so
                        // per-file magic-byte mismatch warnings still fire. No multi-path
                        // command execution (MacroExpander has no such support); this is a
                        // deliberate deviation from the plan's literal "pass all paths as
                        // arguments" wording.
                        crate::job::JobKind::DetectFileTypesBatch { .. } => {
                            if let crate::job::OpResult::Success(
                                crate::job::SuccessData::FileTypesDetected(pairs),
                            ) = result
                            {
                                let groups = group_by_kind_and_ext(pairs.clone());
                                for ((kind, ext), paths) in groups {
                                    // Phase 7.3b: FileType-first resolution using the kind this
                                    // group was detected as, extension fallback via the shared
                                    // `candidates_for` (same logic the single-file
                                    // ResolveAssociation completion arm above uses).
                                    let candidates = crate::state::file_open::candidates_for(self, kind, &ext);
                                    match candidates.len() {
                                        0 => {
                                            result_obj.task_panel_logs.push(format!(
                                                "[Skipped] No association for group .{} ({} files)",
                                                ext,
                                                paths.len()
                                            ));
                                        }
                                        1 => {
                                            let assoc = &candidates[0];
                                            if let Ok((command, working_dir, shell)) =
                                                crate::state::file_open::expand_association_command(
                                                    self, assoc,
                                                )
                                            {
                                                for path in paths {
                                                    result_obj.jobs_to_start.push(
                                                        self.checked_association_job(
                                                            path,
                                                            command.clone(),
                                                            working_dir.clone(),
                                                            shell.clone(),
                                                        ),
                                                    );
                                                }
                                            }
                                            // Expansion failure: Open With is association-only
                                            // (no viewer fallback, matching Action::OpenWith's
                                            // single-file behavior) — skip the group silently.
                                        }
                                        _ => {
                                            let dialog = crate::dialog::Dialog::open_with_picker(
                                                paths,
                                                candidates,
                                                Some(kind),
                                            );
                                            self.dialogs.push(dialog);
                                            result_obj.ui_changed = true;
                                        }
                                    }
                                }
                            }
                        }
                        crate::job::JobKind::ScanTrash { fallback_roots } => {
                            if let crate::job::OpResult::Success(
                                crate::job::SuccessData::TrashScanned { count, total_size },
                            ) = result
                            {
                                if *count == 0 {
                                    result_obj
                                        .task_panel_logs
                                        .push("[Info] Trash is already empty".to_string());
                                } else {
                                    let dialog = crate::dialog::Dialog::action_confirm(
                                        "Empty Trash",
                                        format!(
                                            "Permanently empty {} item{} ({}) from the trash? This cannot be undone.",
                                            count,
                                            if *count == 1 { "" } else { "s" },
                                            crate::model::format_size(*total_size)
                                        ),
                                        Some(crate::dialog::ConfirmStats {
                                            count: *count,
                                            total_size: *total_size,
                                        }),
                                        crate::dialog::ConfirmableAction::EmptyTrash {
                                            fallback_roots: fallback_roots.clone(),
                                        },
                                    );
                                    self.dialogs.push(dialog);
                                }
                                result_obj.ui_changed = true;
                            }
                        }
                        crate::job::JobKind::ListTrash { .. } => {
                            if let crate::job::OpResult::Success(
                                crate::job::SuccessData::TrashListed(records),
                            ) = result
                            {
                                if records.is_empty() {
                                    result_obj
                                        .task_panel_logs
                                        .push("[Info] Trash is already empty".to_string());
                                } else {
                                    self.dialogs
                                        .push(crate::dialog::Dialog::trash_browser(records.clone()));
                                }
                                result_obj.ui_changed = true;
                            }
                        }
                        _ => {}
                    }
                }

                if let Some(log) = log_entry {
                    result_obj.task_panel_logs.push(log);
                }

                if let Some((key, line)) = launch_log {
                    // A detect step that hands off to the real command leaves the
                    // row "launching": the command's own completion finishes it.
                    let successor = if is_detect {
                        result_obj.jobs_to_start.iter_mut().find(|j| {
                            matches!(j.kind, crate::job::JobKind::ExecuteCustomFunction { .. })
                        })
                    } else {
                        None
                    };
                    if let Some(next) = successor {
                        next.launch_log = Some((key, line));
                    } else {
                        let done = match result {
                            crate::job::OpResult::Success(_) if is_detect => {
                                format!("{line} [WARN] waiting for confirmation")
                            }
                            crate::job::OpResult::Success(_) => format!("{line} [OK]"),
                            crate::job::OpResult::Failed(e) => {
                                format!("{line} [FAIL] — {}", e.trim())
                            }
                            crate::job::OpResult::Cancelled => {
                                format!("{line} [WARN] Cancelled")
                            }
                        };
                        result_obj.task_panel_tracked.push((key, done));
                    }
                }

                match result {
                    crate::job::OpResult::Success(_) => {
                        self.background_jobs.mark_job_completed(*job_id)
                    }
                    crate::job::OpResult::Failed(e) => {
                        self.background_jobs.mark_job_failed(*job_id, e.clone())
                    }
                    crate::job::OpResult::Cancelled => {
                        self.background_jobs.mark_job_cancelled(*job_id)
                    }
                }

                Some(result_obj)
            }
            Transition::CancelJob { job_id } => {
                if self.jobs.request_cancel(*job_id) {
                    Some(StateUpdateResult::with_cancel(*job_id))
                } else {
                    Some(StateUpdateResult::none())
                }
            }
            Transition::AcknowledgeCancel { job_id } => {
                self.jobs.acknowledge_cancel(*job_id);
                self.forget_cancelled_poll(*job_id);
                // The background list must hear about it too. Before pane reads were
                // registered there this only left the odd cancelled copy "active"; now
                // every read superseded by navigation would spin its tab forever.
                if self
                    .background_jobs
                    .get_job(*job_id)
                    .is_some_and(|j| j.is_active())
                {
                    self.background_jobs.mark_job_cancelled(*job_id);
                }
                Some(StateUpdateResult::with_ui_change())
            }
            Transition::AnnounceQuietJobs { job_ids } => {
                let mut result = StateUpdateResult::none();
                for job_id in job_ids {
                    let Some(bg_job) = self.background_jobs.get_job(*job_id) else {
                        continue;
                    };
                    if !bg_job.quiet || bg_job.announced || !bg_job.is_active() {
                        continue;
                    }
                    let line = format!(
                        "{} [Job {}] [Tab {}] {}: Started",
                        chrono::Local::now().format("[%H:%M:%S]"),
                        bg_job.id.short_id,
                        self.tab_label(bg_job.tab_id),
                        bg_job.name
                    );
                    self.background_jobs.mark_announced(*job_id);
                    result.task_panel_logs.push(line);
                }
                result.ui_changed = !result.task_panel_logs.is_empty();
                Some(result)
            }
            Transition::RetryPaneRead { tab_id, side } => {
                let Some(tab) = self.tabs.tabs.iter_mut().find(|t| t.id == *tab_id) else {
                    // The tab closed while the dialog was up; nothing to retry into.
                    return Some(StateUpdateResult::none());
                };
                let pane = match side {
                    crate::model::ActivePane::Left => &mut tab.left_pane,
                    crate::model::ActivePane::Right => &mut tab.right_pane,
                };
                let job = JobSpec::new(crate::job::JobKind::ReadDirectory {
                    location: pane.current_location.clone(),
                })
                .with_requesting_pane(*tab_id, *side);
                pane.is_loading = true;
                pane.active_job_id = Some(job.id);
                let mut result = StateUpdateResult::with_job(job);
                result.ui_changed = true;
                Some(result)
            }
            Transition::NavigateToHistoryIndex { pane, index } => {
                let location = {
                    let tab = self.current_tab_mut();
                    tab.history.jump_to_index(*pane, *index)
                };
                if let Some(location) = location {
                    let cached_entries = self.cache.get(&location);
                    let tab_id = self.current_tab().id;
                    let tab = self.current_tab_mut();
                    let pane_model = match pane {
                        crate::model::ActivePane::Left => &mut tab.left_pane,
                        crate::model::ActivePane::Right => &mut tab.right_pane,
                    };
                    pane_model.current_location = location.clone();
                    pane_model.cursor = 0;
                    pane_model.scroll_offset = 0;
                    if let Some(entries) = cached_entries {
                        pane_model.raw_entries = entries.clone();
                        pane_model.entries = entries;
                        pane_model.is_loading = false;
                        pane_model.apply_sort();
                        pane_model.apply_current_filter();
                        Some(StateUpdateResult::with_ui_change())
                    } else {
                        pane_model.entries.clear();
                        pane_model.is_loading = true;
                        let job_spec =
                            JobSpec::new(crate::job::JobKind::ReadDirectory { location })
                                .with_requesting_pane(tab_id, *pane);
                        pane_model.active_job_id = Some(job_spec.id);
                        Some(StateUpdateResult::with_job(job_spec))
                    }
                } else {
                    Some(StateUpdateResult::none())
                }
            }
            _ => None,
        }
    }

    /// Ask the active pane — the one about to be refreshed — to land on `created`,
    /// unless it has since moved off the directory it was created in.
    fn put_cursor_on_created(&mut self, created: &crate::model::Location) {
        let side = self.ui.active_pane;
        let tab = self.current_tab_mut();
        let pane = match side {
            crate::model::ActivePane::Left => &mut tab.left_pane,
            crate::model::ActivePane::Right => &mut tab.right_pane,
        };
        if created.parent().as_ref() == Some(&pane.current_location) {
            pane.pending_cursor_name = created.file_name();
        }
    }
}

/// Route an open by the file's already-detected content type (Phase 7.3 Task 5 /
/// 7.3b): a known non-text kind opens via the OS default association; `Unknown`
/// falls through to the internal text viewer. Shared by `FallbackOpen`'s success
/// arm and `ResolveAssociation`'s "0 candidates after detection" case (Phase
/// 7.3b) so both routes to "no explicit association, decide by content type"
/// can't drift apart — and so `ResolveAssociation` doesn't need to start a
/// second detect job just to reuse this decision.
fn open_by_detected_kind(
    state: &mut AppState,
    kind: crate::magic::DetectedKind,
    location: &crate::model::Location,
    result_obj: &mut StateUpdateResult,
) {
    let follow_up = if kind == crate::magic::DetectedKind::Unknown {
        Transition::OpenTextViewer {
            location: location.clone(),
        }
    } else {
        result_obj.task_panel_logs.push(format!(
            "[System] Detected {}; opening {} via OS default",
            kind.label(),
            location.display_path()
        ));
        Transition::OpenWithSystem {
            path: location.display_path(),
        }
    };
    let sub_res = update_state(state, follow_up);
    result_obj.absorb(sub_res);
}

/// Group `(path, detected_kind)` pairs by the `(DetectedKind, extension)` pair
/// (Phase 7.3 §3, batch "Open With..."). Two-level grouping because
/// `ExtensionAssociation` candidates are keyed on extension, not content type —
/// primary key is the detected kind, secondary key is the extension, so each
/// resulting group has exactly one extension and therefore one candidate set.
///
/// Order is preserved: groups appear in first-occurrence order, and within a
/// group paths appear in input order. `DetectFileTypesBatch`'s executor
/// preserves the input path order (see `execute_detect_file_types_batch`), so
/// this makes grouping deterministic without requiring `Ord` on `DetectedKind`.
pub(crate) fn group_by_kind_and_ext(
    pairs: Vec<(std::path::PathBuf, crate::magic::DetectedKind)>,
) -> Vec<(
    (crate::magic::DetectedKind, String),
    Vec<std::path::PathBuf>,
)> {
    let mut groups: Vec<(
        (crate::magic::DetectedKind, String),
        Vec<std::path::PathBuf>,
    )> = Vec::new();
    for (path, kind) in pairs {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_lowercase();
        let key = (kind, ext);
        if let Some(existing) = groups.iter_mut().find(|(k, _)| *k == key) {
            existing.1.push(path);
        } else {
            groups.push((key, vec![path]));
        }
    }
    groups
}

#[cfg(test)]
mod group_by_kind_and_ext_tests {
    use super::group_by_kind_and_ext;
    use crate::magic::DetectedKind;
    use std::path::PathBuf;

    #[test]
    fn groups_by_kind_and_extension_pair() {
        let pairs = vec![
            (PathBuf::from("/a.png"), DetectedKind::Png),
            (PathBuf::from("/b.png"), DetectedKind::Png),
            (PathBuf::from("/c.pdf"), DetectedKind::Pdf),
        ];
        let groups = group_by_kind_and_ext(pairs);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].0, (DetectedKind::Png, "png".to_string()));
        assert_eq!(
            groups[0].1,
            vec![PathBuf::from("/a.png"), PathBuf::from("/b.png")]
        );
        assert_eq!(groups[1].0, (DetectedKind::Pdf, "pdf".to_string()));
        assert_eq!(groups[1].1, vec![PathBuf::from("/c.pdf")]);
    }

    #[test]
    fn same_extension_different_kind_forms_separate_groups() {
        // A .dat file that's actually a PNG vs. a .dat file that's actually a PDF:
        // same extension, different detected content type -> must not merge, since
        // they'd resolve to the same ExtensionAssociation candidates by extension
        // alone but the grouping key is (kind, ext), not just ext.
        let pairs = vec![
            (PathBuf::from("/a.dat"), DetectedKind::Png),
            (PathBuf::from("/b.dat"), DetectedKind::Pdf),
        ];
        let groups = group_by_kind_and_ext(pairs);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].0, (DetectedKind::Png, "dat".to_string()));
        assert_eq!(groups[1].0, (DetectedKind::Pdf, "dat".to_string()));
    }

    #[test]
    fn extension_is_lowercased_for_grouping() {
        let pairs = vec![
            (PathBuf::from("/a.PNG"), DetectedKind::Png),
            (PathBuf::from("/b.png"), DetectedKind::Png),
        ];
        let groups = group_by_kind_and_ext(pairs);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].1.len(), 2);
    }

    #[test]
    fn no_extension_groups_under_empty_string() {
        let pairs = vec![
            (PathBuf::from("/Makefile"), DetectedKind::Unknown),
            (PathBuf::from("/README"), DetectedKind::Unknown),
        ];
        let groups = group_by_kind_and_ext(pairs);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].0, (DetectedKind::Unknown, String::new()));
        assert_eq!(groups[0].1.len(), 2);
    }

    #[test]
    fn empty_input_produces_no_groups() {
        assert!(group_by_kind_and_ext(Vec::new()).is_empty());
    }

    #[test]
    fn preserves_first_occurrence_order_across_interleaved_input() {
        let pairs = vec![
            (PathBuf::from("/a.png"), DetectedKind::Png),
            (PathBuf::from("/b.pdf"), DetectedKind::Pdf),
            (PathBuf::from("/c.png"), DetectedKind::Png),
        ];
        let groups = group_by_kind_and_ext(pairs);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].0, (DetectedKind::Png, "png".to_string()));
        assert_eq!(
            groups[0].1,
            vec![PathBuf::from("/a.png"), PathBuf::from("/c.png")]
        );
        assert_eq!(groups[1].0, (DetectedKind::Pdf, "pdf".to_string()));
    }
}

#[cfg(test)]
mod trash_refresh_tests {
    use crate::job::{JobKind, JobSpec, OpResult, SuccessData};
    use crate::model::{Location, TrashOutcome};
    use crate::state::{update_state, Transition};
    use crate::test_utils::{test_state, FileEntryBuilder};
    use std::path::PathBuf;

    fn loc(name: &str) -> Location {
        Location::Local(PathBuf::from(format!("/work/{name}")))
    }

    /// Regression: a successful `MoveToTrash` left the trashed entries listed and
    /// still marked, because the completion handler had no arm for that JobKind and
    /// fell through to the catch-all. Found by a diagnostic bundle on 2026-08-11 —
    /// `CompleteJob { kind: MoveToTrash, result: Success(TrashMoved(..)) }` was the
    /// last transition of the session, with no refresh after it.
    #[test]
    fn move_to_trash_completion_removes_entries_from_panes() {
        let mut state = test_state();
        let doomed = loc("doomed.txt");
        let kept = loc("kept.txt");

        {
            let pane = &mut state.current_tab_mut().left_pane;
            pane.current_location = Location::Local(PathBuf::from("/work"));
            pane.raw_entries = vec![
                FileEntryBuilder::new("doomed.txt")
                    .location(doomed.clone())
                    .build(),
                FileEntryBuilder::new("kept.txt")
                    .location(kept.clone())
                    .build(),
            ];
            pane.entries = pane.raw_entries.clone();
            pane.marking.mark(doomed.clone());
        }

        let spec = JobSpec::new(JobKind::MoveToTrash {
            targets: vec![doomed.clone()],
            force_fallback: false,
        });
        let job_id = spec.id;
        state.jobs.start_job(spec);

        let result = update_state(
            &mut state,
            Transition::CompleteJob {
                job_id,
                result: OpResult::Success(SuccessData::TrashMoved(vec![TrashOutcome {
                    target: doomed.clone(),
                    record: None,
                    result: Ok(()),
                }])),
            },
        );

        let pane = &state.current_tab().left_pane;
        let names: Vec<&str> = pane.entries.iter().map(|e| e.name.as_str()).collect();

        assert_eq!(
            names,
            vec!["kept.txt"],
            "trashed entry must leave the pane listing"
        );
        assert_eq!(
            pane.marking.count(),
            0,
            "trashed entry must not stay marked"
        );
        assert!(result.ui_changed, "removing an entry must signal a redraw");
    }

    /// The same completion must invalidate the caches, or navigating away and back
    /// re-serves the stale listing.
    #[test]
    fn move_to_trash_completion_invalidates_caches() {
        let mut state = test_state();
        let dir = Location::Local(PathBuf::from("/work"));
        let doomed = loc("doomed.txt");

        state.cache.insert(
            dir.clone(),
            vec![FileEntryBuilder::new("doomed.txt")
                .location(doomed.clone())
                .build()],
        );
        assert!(state.cache.get(&dir).is_some(), "precondition: cached");

        let spec = JobSpec::new(JobKind::MoveToTrash {
            targets: vec![doomed.clone()],
            force_fallback: false,
        });
        let job_id = spec.id;
        state.jobs.start_job(spec);

        update_state(
            &mut state,
            Transition::CompleteJob {
                job_id,
                result: OpResult::Success(SuccessData::TrashMoved(vec![TrashOutcome {
                    target: doomed,
                    record: None,
                    result: Ok(()),
                }])),
            },
        );

        assert!(
            state.cache.get(&dir).is_none(),
            "parent directory cache must be invalidated after a trash move"
        );
    }
}

#[cfg(test)]
mod restore_refresh_tests {
    use crate::job::{JobKind, JobSpec, OpResult, SuccessData};
    use crate::model::{Location, RestoreOutcome, TrashRecord};
    use crate::state::{update_state, Transition};
    use crate::test_utils::test_state;
    use std::path::PathBuf;

    fn dir(p: &str) -> Location {
        Location::Local(PathBuf::from(p))
    }

    fn restore_job() -> JobSpec {
        // The records themselves are not read by the completion handler — the
        // restored locations come from the outcomes — so an empty list is fine.
        JobSpec::new(JobKind::RestoreFromTrash {
            records: Vec::<TrashRecord>::new(),
        })
    }

    /// Regression: restoring from trash put files back on disk but left every pane
    /// showing the old listing, because the completion handler had no arm for
    /// `RestoreFromTrash`. Same class as the `MoveToTrash` bug, opposite direction.
    #[test]
    fn restore_completion_refreshes_panes_showing_the_destination() {
        let mut state = test_state();
        {
            let tab = state.current_tab_mut();
            tab.left_pane.current_location = dir("/work");
            tab.right_pane.current_location = dir("/elsewhere");
        }

        let spec = restore_job();
        let job_id = spec.id;
        state.jobs.start_job(spec);

        let result = update_state(
            &mut state,
            Transition::CompleteJob {
                job_id,
                result: OpResult::Success(SuccessData::TrashRestored(vec![RestoreOutcome {
                    original: dir("/work/back.txt"),
                    result: Ok(()),
                }])),
            },
        );

        assert_eq!(
            result.panes_to_refresh.len(),
            1,
            "only the pane showing the restore destination should refresh, got {:?}",
            result.panes_to_refresh
        );
        assert_eq!(
            result.panes_to_refresh[0].pane,
            crate::model::ActivePane::Left
        );
    }

    /// A restore that failed must not trigger a re-read: nothing changed on disk,
    /// and a spurious ReadDirectory would mask the failure with a normal-looking
    /// refresh.
    #[test]
    fn failed_restore_does_not_refresh() {
        let mut state = test_state();
        state.current_tab_mut().left_pane.current_location = dir("/work");

        let spec = restore_job();
        let job_id = spec.id;
        state.jobs.start_job(spec);

        let result = update_state(
            &mut state,
            Transition::CompleteJob {
                job_id,
                result: OpResult::Success(SuccessData::TrashRestored(vec![RestoreOutcome {
                    original: dir("/work/back.txt"),
                    result: Err("permission denied".to_string()),
                }])),
            },
        );

        assert!(
            result.panes_to_refresh.is_empty(),
            "a failed restore must not refresh"
        );
    }
}

#[cfg(test)]
mod operation_report_history_tests {
    use crate::job::{JobKind, JobSpec, OpResult, SuccessData};
    use crate::model::{Location, OperationRecord, UndoAvailability};
    use crate::state::{update_state, Transition};
    use crate::test_utils::test_state;

    #[test]
    fn complete_job_pushes_a_bounded_operation_report_history() {
        let mut state = test_state();
        state.config.undo.history_size = 2;

        for i in 0..3u32 {
            let spec = JobSpec::new(JobKind::Mkdir {
                location: Location::Local(format!("dir{i}").into()),
            });
            let job_id = spec.id;
            state.jobs.start_job(spec);
            let record = OperationRecord {
                source: None,
                destination: Some(Location::Local(format!("dir{i}").into())),
                succeeded: true,
                failure_reason: None,
                undo: UndoAvailability::NotApplicable,
            };
            let result = OpResult::Success(SuccessData::OperationRecords(vec![record]));
            update_state(&mut state, Transition::CompleteJob { job_id, result });
        }

        assert_eq!(state.operation_reports.len(), 2);
        // Oldest (dir0) was evicted; dir1 and dir2 remain, newest last.
        assert_eq!(
            state.operation_reports[0].operation_name,
            "Create Directory"
        );
        assert_eq!(state.next_operation_report_id, 3);
    }
}

#[cfg(test)]
mod panel_status_tests {
    use crate::job::{JobKind, JobSpec, OpResult, SuccessData};
    use crate::model::{Location, OperationRecord, UndoAvailability};
    use crate::state::{update_state, Transition};
    use crate::test_utils::test_state;

    fn start_delete_job(
        state: &mut crate::state::AppState,
        targets: Vec<Location>,
    ) -> crate::job::JobId {
        let spec = JobSpec::new(JobKind::Delete { targets });
        let job_id = spec.id;
        state.background_jobs.start_job(
            "Delete".to_string(),
            "desc".to_string(),
            0,
            "tab".to_string(),
            spec.clone(),
        );
        state.jobs.start_job(spec);
        job_id
    }

    /// Regression: `execute_delete` (Phase 7.6) always returns
    /// `OpResult::Success` wrapping per-file `OperationRecord`s, even when
    /// every record failed — the per-file outcome is recorded instead of
    /// failing the whole job (see job_executor.rs / report_builder.rs). The
    /// task panel log line matched only the outer `OpResult` variant, so a
    /// Delete where every target failed still logged `[OK]`. Found via a
    /// diagnostics bundle (2026-08-20): "delete folder fails. task panes
    /// says [OK]".
    #[test]
    fn complete_job_logs_fail_when_every_operation_record_failed() {
        let mut state = test_state();
        let target = Location::Local("C:/doomed.md".into());
        let job_id = start_delete_job(&mut state, vec![target.clone()]);

        let record = OperationRecord {
            source: Some(target),
            destination: None,
            succeeded: false,
            failure_reason: Some("file not found".to_string()),
            undo: UndoAvailability::NotApplicable,
        };
        let result = update_state(
            &mut state,
            Transition::CompleteJob {
                job_id,
                result: OpResult::Success(SuccessData::OperationRecords(vec![record])),
            },
        );

        assert!(
            result.task_panel_logs.iter().any(|l| l.contains("[FAIL]")),
            "a delete where every target failed must not log [OK]; got {:?}",
            result.task_panel_logs
        );
        assert!(
            result
                .task_panel_logs
                .iter()
                .any(|l| l.contains("file not found")),
            "the panel log should surface why the delete failed; got {:?}",
            result.task_panel_logs
        );
    }

    #[test]
    fn complete_job_logs_partial_failure_for_mixed_operation_records() {
        let mut state = test_state();
        let ok_target = Location::Local("C:/kept.md".into());
        let bad_target = Location::Local("C:/doomed.md".into());
        let job_id = start_delete_job(&mut state, vec![ok_target.clone(), bad_target.clone()]);

        let records = vec![
            OperationRecord {
                source: Some(ok_target),
                destination: None,
                succeeded: true,
                failure_reason: None,
                undo: UndoAvailability::NotApplicable,
            },
            OperationRecord {
                source: Some(bad_target),
                destination: None,
                succeeded: false,
                failure_reason: Some("access denied".to_string()),
                undo: UndoAvailability::NotApplicable,
            },
        ];
        let result = update_state(
            &mut state,
            Transition::CompleteJob {
                job_id,
                result: OpResult::Success(SuccessData::OperationRecords(records)),
            },
        );

        assert!(
            result
                .task_panel_logs
                .iter()
                .any(|l| !l.contains("[OK]") && l.contains("1/2")),
            "a partially-failed delete must not log a plain [OK], and should show the failure count; got {:?}",
            result.task_panel_logs
        );
        assert!(
            result
                .task_panel_logs
                .iter()
                .any(|l| l.contains("access denied")),
            "the panel log should surface why the delete partially failed; got {:?}",
            result.task_panel_logs
        );
    }

    #[test]
    fn complete_job_still_logs_ok_when_every_operation_record_succeeded() {
        let mut state = test_state();
        let target = Location::Local("C:/renamed.md".into());
        let job_id = start_delete_job(&mut state, vec![target.clone()]);

        let record = OperationRecord {
            source: Some(target),
            destination: None,
            succeeded: true,
            failure_reason: None,
            undo: UndoAvailability::NotApplicable,
        };
        let result = update_state(
            &mut state,
            Transition::CompleteJob {
                job_id,
                result: OpResult::Success(SuccessData::OperationRecords(vec![record])),
            },
        );

        assert!(
            result.task_panel_logs.iter().any(|l| l.contains("[OK]")),
            "an all-succeeded delete should still log [OK]; got {:?}",
            result.task_panel_logs
        );
    }

    /// Regression, pinned from a real diagnostics bundle (2026-08-19):
    /// renaming `20260818-193454` failed with "Access is denied" (Windows
    /// os error 5) — a locked/in-use directory, most likely a transient
    /// scan of the just-written diagnostics files — yet the task panel
    /// logged `[OK]`, matching the report "rename didnt work ... (other
    /// pane's folder rename worked)". `execute_rename` shares the same
    /// `SuccessData::OperationRecords` shape as `execute_delete`, so this
    /// exercises the same `record_failure` mechanism proven above, just
    /// pinned to the exact JobKind that produced the original report.
    #[test]
    fn complete_job_logs_fail_for_a_failed_rename_record() {
        let mut state = test_state();
        let from = Location::Local("C:/diagnostics/20260818-193454".into());
        let to = Location::Local("C:/diagnostics/20260818-193454_".into());
        let spec = JobSpec::new(JobKind::Rename {
            from: from.clone(),
            to: to.clone(),
        });
        let job_id = spec.id;
        state.background_jobs.start_job(
            "Rename".to_string(),
            "desc".to_string(),
            0,
            "tab".to_string(),
            spec.clone(),
        );
        state.jobs.start_job(spec);

        let record = OperationRecord {
            source: Some(from),
            destination: Some(to),
            succeeded: false,
            failure_reason: Some(
                "Failed to rename file: Access is denied. (os error 5)".to_string(),
            ),
            undo: UndoAvailability::NotApplicable,
        };
        let result = update_state(
            &mut state,
            Transition::CompleteJob {
                job_id,
                result: OpResult::Success(SuccessData::OperationRecords(vec![record])),
            },
        );

        assert!(
            result.task_panel_logs.iter().any(|l| l.contains("[FAIL]")),
            "a rename that failed must not log [OK]; got {:?}",
            result.task_panel_logs
        );
        assert!(
            result
                .task_panel_logs
                .iter()
                .any(|l| l.contains("Access is denied")),
            "the panel log should surface why the rename failed; got {:?}",
            result.task_panel_logs
        );
    }
}
