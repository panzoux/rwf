//! Job executor for processing JobSpecs
//!
//! This module implements the JobExecutor that dispatches jobs to the
//! appropriate backend methods and sends JobEvent updates.

use crate::backend::{ArchiveHandler, FilesystemBackend};
use crate::job::JobEvent;
use crate::job::{JobId, JobKind, JobSpec, OpResult, SuccessData};
use crate::model::viewer::{FileBytes, LineIndex, SeekableFile, TextEncoding, ViewerBuffer};
use crate::model::Location;
use crate::pipe_to_action::PipeToAction;
use std::sync::Arc;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tracing::debug;

/// How long the search for a failed read's nearest readable ancestor may take.
const FALLBACK_SEARCH_LIMIT: std::time::Duration = std::time::Duration::from_secs(10);

/// Builds a failed `OperationRecord` for `execute_reversal`'s per-action
/// match arms — every `Err` branch there is `NotApplicable` (a reversal
/// action that failed didn't change anything, so there's nothing further to
/// undo/redo about it).
fn failed_record(
    source: Option<Location>,
    destination: Option<Location>,
    reason: String,
) -> crate::model::OperationRecord {
    crate::model::OperationRecord {
        source,
        destination,
        succeeded: false,
        failure_reason: Some(reason),
        undo: crate::model::UndoAvailability::NotApplicable,
    }
}

/// Executor for processing job specifications
/// Quote one argument for a `cmd.exe` command line (used with `raw_arg`).
///
/// Unlike Rust's default Windows quoting (ASCII space/tab only), this also wraps args with
/// any Unicode whitespace (e.g. full-width U+3000) or cmd metacharacters, and empty args.
/// Args already wrapped in quotes, or containing `"`, are passed through unchanged.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn cmd_quote_arg(arg: &str) -> String {
    if arg.contains('"') {
        return arg.to_string();
    }
    let needs_quotes = arg.is_empty()
        || arg
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, '&' | '^' | '|' | '<' | '>' | '(' | ')'));
    if needs_quotes {
        format!("\"{arg}\"")
    } else {
        arg.to_string()
    }
}

pub struct JobExecutor<B: FilesystemBackend, A: ArchiveHandler> {
    backend: Arc<B>,
    archive_handler: Arc<A>,
    event_sender: mpsc::UnboundedSender<JobEvent>,
}

impl<B: FilesystemBackend, A: ArchiveHandler + 'static> JobExecutor<B, A> {
    /// Create a new JobExecutor
    ///
    /// # Arguments
    ///
    /// * `backend` - The filesystem backend to use for operations
    /// * `archive_handler` - The archive handler for archive operations
    /// * `event_sender` - Channel for sending job events to the UI thread
    pub fn new(
        backend: Arc<B>,
        archive_handler: Arc<A>,
        event_sender: mpsc::UnboundedSender<JobEvent>,
    ) -> Self {
        Self {
            backend,
            archive_handler,
            event_sender,
        }
    }

    /// Execute a job specification
    ///
    /// Dispatches to the appropriate backend method based on JobKind
    /// and sends JobEvent updates via the event channel.
    pub async fn execute(&self, spec: JobSpec) {
        let job_id = spec.id;

        // Always send Started event first
        if let Err(e) = self.event_sender.send(JobEvent::Started(job_id)) {
            tracing::error!("Failed to send job started event for {:?}: {}", job_id, e);
        }
        let started = std::time::Instant::now();

        let result = match &spec.kind {
            JobKind::ReadDirectory { location } => {
                self.execute_read_directory(location, &spec.cancel_token)
                    .await
            }
            JobKind::Copy { sources, dest } => self.execute_copy(sources, dest, &spec).await,
            JobKind::Move { sources, dest } => self.execute_move(sources, dest, &spec).await,
            JobKind::Delete { targets } => self.execute_delete(targets, &spec).await,
            JobKind::MoveToTrash {
                targets,
                force_fallback,
            } => {
                self.execute_move_to_trash(targets, *force_fallback, &spec)
                    .await
            }
            JobKind::RestoreFromTrash { records } => {
                self.execute_restore_from_trash(records, &spec).await
            }
            JobKind::EmptyTrash {
                scope,
                older_than_days,
                fallback_roots,
            } => {
                self.execute_empty_trash(
                    *scope,
                    *older_than_days,
                    fallback_roots,
                    &spec.cancel_token,
                )
                .await
            }
            JobKind::ScanTrash { fallback_roots } => {
                self.execute_scan_trash(fallback_roots, &spec.cancel_token)
                    .await
            }
            JobKind::ListTrash { fallback_roots } => self.execute_list_trash(fallback_roots).await,
            JobKind::Mkdir { location } => self.execute_mkdir(location, &spec.cancel_token).await,
            JobKind::CreateFile { location } => {
                self.execute_create_file(location, &spec.cancel_token).await
            }
            JobKind::ChangeAttributes { targets, attrs } => {
                self.execute_change_attributes(targets, attrs, &spec.cancel_token)
                    .await
            }
            JobKind::ChangeTimestamps { targets, times } => {
                self.execute_change_timestamps(targets, times, &spec.cancel_token)
                    .await
            }
            JobKind::CreateLink {
                target,
                link_path,
                kind,
            } => {
                self.execute_create_link(target, link_path, *kind, &spec.cancel_token)
                    .await
            }
            JobKind::Rename { from, to } => self.execute_rename(from, to, &spec.cancel_token).await,
            JobKind::CalculateSize { location } => {
                self.execute_calculate_size(location, &spec).await
            }
            JobKind::ExtractArchive { archive, dest } => {
                self.execute_extract_archive(archive, dest, &spec).await
            }
            JobKind::CreateArchive {
                sources,
                dest,
                original_size: _,
            } => self.execute_create_archive(sources, dest, &spec).await,
            JobKind::ExecuteCustomFunction {
                command,
                working_dir,
                pipe_to_action,
                shell,
                // `suspend: true` jobs are intercepted on the main thread in the app
                // layer and never reach the pool, so there is nothing to honour here.
                suspend: _,
            } => {
                self.execute_custom_function(
                    command,
                    working_dir,
                    pipe_to_action,
                    &spec,
                    shell.as_deref(),
                )
                .await
            }
            JobKind::SpawnProcess {
                program,
                args,
                wait,
            } => {
                self.execute_spawn_process(program, args, *wait, &spec)
                    .await
            }
            JobKind::ShellContextMenu { paths, anchor } => {
                let paths = paths.clone();
                let anchor = *anchor;
                match tokio::task::spawn_blocking(move || {
                    rwf_winmenu::show_for_paths_at(&paths, anchor)
                })
                .await
                {
                    Ok(Ok(())) => OpResult::Success(SuccessData::None),
                    Ok(Err(e)) => OpResult::Failed(e),
                    Err(e) => OpResult::Failed(format!("context menu task failed: {e}")),
                }
            }
            JobKind::Search {
                location,
                pattern,
                recursive,
            } => {
                self.execute_search(location, pattern, *recursive, &spec)
                    .await
            }
            JobKind::LoadFileForViewer {
                location,
                index_lines,
                large_file_threshold,
            } => {
                self.execute_load_file_for_viewer(
                    job_id,
                    location,
                    *index_lines,
                    *large_file_threshold,
                    &spec.cancel_token,
                )
                .await
            }
            JobKind::LoadImagePreview {
                location,
                cache_dir,
                hw_accel,
            } => {
                self.execute_load_image_preview(
                    location,
                    cache_dir.clone(),
                    hw_accel.clone(),
                    &spec.cancel_token,
                )
                .await
            }
            JobKind::SweepPreviewCache { cache_dir } => {
                Self::execute_sweep_preview_cache(cache_dir.clone()).await
            }
            JobKind::ViewerSearch {
                location,
                migemo_pattern,
                query,
                is_hex_mode,
                encoding,
                case_sensitive,
                large_file_threshold,
            } => {
                self.execute_viewer_search(
                    job_id,
                    location,
                    migemo_pattern.as_deref(),
                    query,
                    *is_hex_mode,
                    *encoding,
                    *case_sensitive,
                    *large_file_threshold,
                    &spec.cancel_token,
                )
                .await
            }
            JobKind::PatternRename {
                targets,
                find,
                replace,
                use_regex,
                case_sensitive,
            } => {
                self.execute_pattern_rename(
                    targets,
                    find,
                    replace,
                    *use_regex,
                    *case_sensitive,
                    &spec,
                )
                .await
            }
            JobKind::CompareFiles { left, right } => {
                self.execute_compare_files(left, right, &spec).await
            }
            JobKind::SplitFile {
                source,
                dest_dir,
                chunk_size,
            } => {
                self.execute_split_file(source, dest_dir, *chunk_size, &spec)
                    .await
            }
            JobKind::JoinFiles { parts, dest } => self.execute_join_files(parts, dest, &spec).await,
            JobKind::CountDown {
                duration_secs,
                start_value,
            } => {
                self.execute_countdown(*duration_secs, *start_value, &spec)
                    .await
            }
            JobKind::CollectJumpCandidates {
                root,
                include_files,
                max_results,
                max_depth,
            } => {
                self.execute_collect_jump_candidates(
                    root,
                    *include_files,
                    *max_results,
                    *max_depth,
                    &spec.cancel_token,
                )
                .await
            }
            JobKind::SuspendAndRun { .. } => {
                // Intercepted in app layer before pool submission — should never arrive here.
                crate::job::OpResult::Failed(
                    "SuspendAndRun reached worker pool unexpectedly".to_string(),
                )
            }
            JobKind::CountDirectoryEntries { location } => match location.path() {
                Some(path) => {
                    self.execute_count_entries(path.to_path_buf(), &spec.cancel_token)
                        .await
                }
                None => crate::job::OpResult::Failed("not a local directory".to_string()),
            },
            JobKind::ResolveFallbackPath { requested } => {
                // Blocking `exists()` walk — belongs here, on a worker, precisely
                // because an unreachable host makes each step cost a full timeout.
                // Cut off: on a host that stopped answering, the failed read should
                // reach its dialog rather than hold this worker indefinitely.
                let requested = requested.clone();
                let search = tokio::task::spawn_blocking(move || {
                    crate::session::nearest_existing_ancestor(&requested)
                });
                let found = match crate::backend::local_read_limit::bounded(
                    Some(FALLBACK_SEARCH_LIMIT),
                    &spec.cancel_token,
                    search,
                )
                .await
                {
                    Ok(Ok(found)) => found,
                    // No answer is as good as nothing found.
                    _ => None,
                };
                crate::job::OpResult::Success(crate::job::SuccessData::FallbackPath(found))
            }
            JobKind::SetClipboard { .. } => {
                // Also intercepted in the app layer: the OSC 52 fallback needs the
                // terminal handle, which the pool does not own.
                crate::job::OpResult::Failed(
                    "SetClipboard reached worker pool unexpectedly".to_string(),
                )
            }
            JobKind::DetectFileType { path, purpose: _ } => {
                self.execute_detect_file_type(path, &spec.cancel_token)
                    .await
            }
            JobKind::DetectFileTypesBatch { paths } => {
                self.execute_detect_file_types_batch(paths, &spec).await
            }
            JobKind::ExecuteReversal { actions, .. } => self.execute_reversal(actions, &spec).await,
            JobKind::LoadMountTable => crate::job::OpResult::Success(
                crate::job::SuccessData::MountTable(load_mount_table().await),
            ),
            JobKind::ListDrives => {
                // Asks every drive for its label and free space; a disconnected
                // network drive answers each only after a timeout.
                match tokio::task::spawn_blocking(crate::volume_info::get_all_drives).await {
                    Ok(drives) => {
                        crate::job::OpResult::Success(crate::job::SuccessData::Drives(drives))
                    }
                    Err(e) => crate::job::OpResult::Failed(format!("drive listing failed: {e}")),
                }
            }
            JobKind::ResolvePipeTarget {
                action,
                output,
                working_dir,
            } => {
                let (action, output, working_dir) =
                    (action.clone(), output.clone(), working_dir.clone());
                match tokio::task::spawn_blocking(move || {
                    crate::pipe_to_action::process_pipe_to_action(&action, &output, &working_dir)
                })
                .await
                {
                    Ok(Ok(target)) => {
                        crate::job::OpResult::Success(crate::job::SuccessData::PipeTarget(target))
                    }
                    Ok(Err(e)) => crate::job::OpResult::Failed(e),
                    Err(e) => crate::job::OpResult::Failed(format!(
                        "resolving command output failed: {e}"
                    )),
                }
            }
            JobKind::PreflightReversal { actions, .. } => {
                let actions = actions.clone();
                match tokio::task::spawn_blocking(move || crate::job::preflight_check(&actions))
                    .await
                {
                    Ok((ready, blocked)) => {
                        crate::job::OpResult::Success(crate::job::SuccessData::ReversalPreflight {
                            ready,
                            blocked,
                        })
                    }
                    Err(e) => crate::job::OpResult::Failed(format!("undo pre-flight failed: {e}")),
                }
            }
        };

        // Phase 7.5: a poll's listing time, measured where it happened.
        if spec.origin == crate::job::JobOrigin::Poll {
            let _ = self
                .event_sender
                .send(JobEvent::Elapsed(job_id, started.elapsed()));
        }

        // Send completion event based on result
        let event = match result {
            OpResult::Success(data) => JobEvent::Completed(job_id, data),
            OpResult::Failed(error) => JobEvent::Failed(job_id, error),
            OpResult::Cancelled => JobEvent::Cancelled(job_id),
        };

        if let Err(e) = self.event_sender.send(event) {
            tracing::trace!(
                "Failed to send job completion event (receiver likely closed): {}",
                e
            );
        }
    }

    /// Execute a read directory operation
    async fn execute_read_directory(
        &self,
        location: &Location,
        cancel_token: &CancellationToken,
    ) -> OpResult {
        if cancel_token.is_cancelled() {
            return OpResult::Cancelled;
        }

        // Check if this is an archive location
        match location {
            Location::Archive { archive_path, .. } => {
                self.execute_list_archive(location, archive_path, cancel_token)
                    .await
            }
            _ => {
                // Use regular backend for other locations
                match self.backend.read_directory(location, cancel_token).await {
                    Ok(entries) => OpResult::Success(SuccessData::DirectoryRead(entries)),
                    // The user stopped it: not a failure to explain or recover from.
                    Err(_) if cancel_token.is_cancelled() => OpResult::Cancelled,
                    Err(e) => OpResult::Failed(format!("{e:#}")),
                }
            }
        }
    }

    /// List a directory inside an archive, off the async threads: the handlers use
    /// blocking file calls.
    ///
    /// Only the first byte of the archive is under the read limit, which is enough to
    /// tell a drive that stopped answering. The listing itself is not: it reports
    /// nothing until it is complete, and a big archive on a slow share takes a while.
    async fn execute_list_archive(
        &self,
        location: &Location,
        archive_path: &Location,
        cancel_token: &CancellationToken,
    ) -> OpResult {
        use crate::backend::local_read_limit::{bounded, Unanswered};
        use tokio::io::AsyncReadExt;

        if let Some(file) = archive_path.path() {
            let first_byte = async { tokio::fs::File::open(file).await?.read(&mut [0u8]).await };
            match bounded(self.backend.read_timeout(), cancel_token, first_byte).await {
                // An error is the handler's to report: it knows what it was opening.
                Ok(_) => {}
                Err(Unanswered::Cancelled) => return OpResult::Cancelled,
                Err(timed_out) => {
                    let shown = file.display();
                    return OpResult::Failed(format!(
                        "Failed to read archive {shown}: {timed_out}"
                    ));
                }
            }
        }

        let handler = Arc::clone(&self.archive_handler);
        let runtime = tokio::runtime::Handle::current();
        let (location, token) = (location.clone(), cancel_token.clone());
        let listing = tokio::task::spawn_blocking(move || {
            runtime.block_on(handler.list_entries(&location, &token))
        });
        match bounded(None, cancel_token, listing).await {
            Err(_) => OpResult::Cancelled,
            Ok(Err(e)) => OpResult::Failed(format!("Failed to list the archive: {e}")),
            Ok(Ok(Ok(entries))) => OpResult::Success(SuccessData::DirectoryRead(entries)),
            Ok(Ok(Err(e))) => OpResult::Failed(format!("{e:#}")),
        }
    }

    /// Count a directory's files and subdirectories; an unreadable one counts as empty.
    async fn execute_count_entries(
        &self,
        path: std::path::PathBuf,
        cancel_token: &CancellationToken,
    ) -> OpResult {
        use crate::backend::local_read_limit::{bounded, Unanswered};

        let counting = tokio::task::spawn_blocking(move || {
            let (mut files, mut dirs) = (0usize, 0usize);
            for entry in std::fs::read_dir(path).into_iter().flatten().flatten() {
                match entry.file_type() {
                    Ok(ft) if ft.is_dir() => dirs += 1,
                    Ok(_) => files += 1,
                    Err(_) => {}
                }
            }
            SuccessData::DirectoryCounts { files, dirs }
        });
        match bounded(self.backend.read_timeout(), cancel_token, counting).await {
            Ok(Ok(counts)) => OpResult::Success(counts),
            Ok(Err(e)) => OpResult::Failed(e.to_string()),
            Err(Unanswered::Cancelled) => OpResult::Cancelled,
            Err(timed_out) => OpResult::Failed(timed_out.to_string()),
        }
    }

    /// Execute a copy operation
    async fn execute_copy(
        &self,
        sources: &[Location],
        dest: &Location,
        spec: &JobSpec,
    ) -> OpResult {
        let total_files = sources.len();
        let decisions = spec.conflict_decisions.as_ref();
        let mut records = Vec::with_capacity(total_files);

        for (i, source) in sources.iter().enumerate() {
            // Check cancellation before each file
            if spec.cancel_token.is_cancelled() {
                return OpResult::Cancelled;
            }

            // Check if there's a conflict decision for this file
            let decision = decisions.and_then(|d| d.iter().find(|d| d.source == *source));

            // Handle decision
            if let Some(dec) = decision {
                match &dec.action {
                    crate::job::ConflictAction::Skip => {
                        debug!("Skipping file due to conflict decision: {:?}", source);
                        continue;
                    }
                    crate::job::ConflictAction::OverwriteIfNewer => {
                        // Check if source is newer
                        let dest_location = if let Some(filename) = self.get_filename(source) {
                            self.join_location(dest, &filename)
                        } else {
                            dest.clone()
                        };

                        if let (Ok(src_meta), Ok(dst_meta)) = (
                            self.backend.get_entry(source).await,
                            self.backend.get_entry(&dest_location).await,
                        ) {
                            if src_meta.modified <= dst_meta.modified {
                                debug!("Skipping file (not newer): {:?}", source);
                                continue;
                            }
                        }
                    }
                    crate::job::ConflictAction::Rename { new_name } => {
                        // Copy with new name
                        if let Some(dest_path) = dest.path() {
                            let new_dest = Location::Local(dest_path.join(new_name));
                            let record = self.copy_one(source, &new_dest, &spec.cancel_token).await;
                            records.push(record);

                            let progress = if total_files > 0 {
                                (i + 1) as f64 / total_files as f64
                            } else {
                                1.0
                            };
                            if let Err(e) = self
                                .event_sender
                                .send(JobEvent::Progress(spec.id, progress))
                            {
                                tracing::error!(
                                    "Failed to send job progress event for {:?}: {}",
                                    spec.id,
                                    e
                                );
                            }
                            continue;
                        }
                    }
                    crate::job::ConflictAction::Force => {
                        // Proceed with normal copy (overwrite)
                    }
                }
            }

            // Calculate progress
            let progress = if total_files > 0 {
                (i as f64) / (total_files as f64)
            } else {
                0.0
            };

            // Send progress update
            if let Err(e) = self
                .event_sender
                .send(JobEvent::Progress(spec.id, progress))
            {
                tracing::error!("Failed to send job progress event for {:?}: {}", spec.id, e);
            }

            // Determine destination path
            let dest_location = if let Some(filename) = self.get_filename(source) {
                self.join_location(dest, &filename)
            } else {
                dest.clone()
            };

            let record = self
                .copy_one(source, &dest_location, &spec.cancel_token)
                .await;
            records.push(record);
        }

        // Send final progress
        if let Err(e) = self.event_sender.send(JobEvent::Progress(spec.id, 1.0)) {
            tracing::error!(
                "Failed to send job progress event (1.0) for {:?}: {}",
                spec.id,
                e
            );
        }

        OpResult::Success(SuccessData::OperationRecords(records))
    }

    /// Copy one file and build its `OperationRecord`, including the
    /// `ReversalAction` a future Undo would run (`Delete` of the copy, with
    /// `recreate` set to this same `Copy` so a subsequent Redo can recreate
    /// it — see `ReversalAction::Delete` docs).
    async fn copy_one(
        &self,
        source: &Location,
        dest: &Location,
        cancel_token: &CancellationToken,
    ) -> crate::model::OperationRecord {
        use crate::model::{OperationRecord, ReversalAction, UndoAvailability};

        match self.copy_location(source, dest, cancel_token).await {
            Ok(()) => OperationRecord {
                source: Some(source.clone()),
                destination: Some(dest.clone()),
                succeeded: true,
                failure_reason: None,
                undo: UndoAvailability::Available(ReversalAction::Delete {
                    target: dest.clone(),
                    recreate: Some(Box::new(ReversalAction::Copy {
                        from: source.clone(),
                        to: dest.clone(),
                    })),
                }),
            },
            Err(e) => OperationRecord {
                source: Some(source.clone()),
                destination: Some(dest.clone()),
                succeeded: false,
                failure_reason: Some(format!("{e:#}")),
                undo: UndoAvailability::NotApplicable,
            },
        }
    }

    /// Copy `source` to `dest`. A source inside an archive (a pane browsing an
    /// archive as a virtual folder) is extracted through the archive handler: a file
    /// with `extract_file`, a directory as its whole subtree into `dest`.
    async fn copy_location(
        &self,
        source: &Location,
        dest: &Location,
        cancel_token: &CancellationToken,
    ) -> anyhow::Result<()> {
        let Location::Archive {
            archive_path,
            inner_path,
        } = source
        else {
            return self.backend.copy_file(source, dest, cancel_token).await;
        };
        let name = inner_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .ok_or_else(|| anyhow::anyhow!("Cannot copy the root of an archive"))?;
        let parent = Location::Archive {
            archive_path: archive_path.clone(),
            inner_path: inner_path
                .parent()
                .map(std::path::Path::to_path_buf)
                .unwrap_or_default(),
        };
        let siblings = self
            .archive_handler
            .list_entries(&parent, cancel_token)
            .await?;
        let is_dir = siblings
            .iter()
            .find(|e| e.name == name)
            .map(|e| e.is_dir)
            .ok_or_else(|| anyhow::anyhow!("{name} not found in the archive"))?;
        if is_dir {
            self.archive_handler
                .extract_all(source, dest, cancel_token)
                .await
        } else {
            self.archive_handler
                .extract_file(source, dest, cancel_token)
                .await
        }
    }

    /// Execute a move operation
    async fn execute_move(
        &self,
        sources: &[Location],
        dest: &Location,
        spec: &JobSpec,
    ) -> OpResult {
        let total_files = sources.len();
        let decisions = spec.conflict_decisions.as_ref();
        let mut records = Vec::with_capacity(total_files);

        for (i, source) in sources.iter().enumerate() {
            // Check cancellation before each file
            if spec.cancel_token.is_cancelled() {
                return OpResult::Cancelled;
            }

            // Check if there's a conflict decision for this file
            let decision = decisions.and_then(|d| d.iter().find(|d| d.source == *source));

            // Handle decision
            if let Some(dec) = decision {
                match &dec.action {
                    crate::job::ConflictAction::Skip => {
                        debug!("Skipping file due to conflict decision: {:?}", source);
                        continue;
                    }
                    crate::job::ConflictAction::OverwriteIfNewer => {
                        // Check if source is newer
                        let dest_location = if let Some(filename) = self.get_filename(source) {
                            self.join_location(dest, &filename)
                        } else {
                            dest.clone()
                        };

                        if let (Ok(src_meta), Ok(dst_meta)) = (
                            self.backend.get_entry(source).await,
                            self.backend.get_entry(&dest_location).await,
                        ) {
                            if src_meta.modified <= dst_meta.modified {
                                debug!("Skipping file (not newer): {:?}", source);
                                continue;
                            }
                        }
                    }
                    crate::job::ConflictAction::Rename { new_name } => {
                        // Move with new name
                        if let Some(dest_path) = dest.path() {
                            let new_dest = Location::Local(dest_path.join(new_name));
                            let record = self.move_one(source, &new_dest, &spec.cancel_token).await;
                            records.push(record);

                            // Progress update
                            let progress = if total_files > 0 {
                                (i + 1) as f64 / total_files as f64
                            } else {
                                1.0
                            };
                            if let Err(e) = self
                                .event_sender
                                .send(JobEvent::Progress(spec.id, progress))
                            {
                                tracing::error!(
                                    "Failed to send job progress event for {:?}: {}",
                                    spec.id,
                                    e
                                );
                            }
                            continue;
                        }
                    }
                    crate::job::ConflictAction::Force => {
                        // Proceed with normal move (overwrite)
                    }
                }
            }

            // Calculate progress
            let progress = if total_files > 0 {
                (i as f64) / (total_files as f64)
            } else {
                0.0
            };

            // Send progress update
            if let Err(e) = self
                .event_sender
                .send(JobEvent::Progress(spec.id, progress))
            {
                tracing::error!("Failed to send job progress event for {:?}: {}", spec.id, e);
            }

            // Determine destination path
            let dest_location = if let Some(filename) = self.get_filename(source) {
                self.join_location(dest, &filename)
            } else {
                dest.clone()
            };

            let record = self
                .move_one(source, &dest_location, &spec.cancel_token)
                .await;
            records.push(record);
        }

        // Send final progress
        if let Err(e) = self.event_sender.send(JobEvent::Progress(spec.id, 1.0)) {
            tracing::error!(
                "Failed to send job progress event (1.0) for {:?}: {}",
                spec.id,
                e
            );
        }

        OpResult::Success(SuccessData::OperationRecords(records))
    }

    /// Move one file and build its `OperationRecord`. Move's undo is a
    /// mechanical self-flip (`Move{to,from}`) — no data is destroyed, so
    /// unlike Copy's `Delete`, no `recreate` bookkeeping is needed: Undo and
    /// Redo can alternate indefinitely just by swapping `from`/`to` each time
    /// (see Task 16's `execute_reversal`, which does exactly that after
    /// running this same kind of action).
    async fn move_one(
        &self,
        source: &Location,
        dest: &Location,
        cancel_token: &CancellationToken,
    ) -> crate::model::OperationRecord {
        use crate::model::{OperationRecord, ReversalAction, UndoAvailability};

        match self.backend.move_file(source, dest, cancel_token).await {
            Ok(()) => OperationRecord {
                source: Some(source.clone()),
                destination: Some(dest.clone()),
                succeeded: true,
                failure_reason: None,
                undo: UndoAvailability::Available(ReversalAction::Move {
                    from: dest.clone(),
                    to: source.clone(),
                }),
            },
            Err(e) => {
                debug!(
                    "Failed to move {} -> {}: {}",
                    self.location_display(source),
                    self.location_display(dest),
                    e
                );
                OperationRecord {
                    source: Some(source.clone()),
                    destination: Some(dest.clone()),
                    succeeded: false,
                    failure_reason: Some(format!("{e:#}")),
                    undo: UndoAvailability::NotApplicable,
                }
            }
        }
    }

    /// Execute a delete operation
    async fn execute_delete(&self, targets: &[Location], spec: &JobSpec) -> OpResult {
        use crate::model::{OperationRecord, UndoAvailability};

        let total_files = targets.len();
        let mut records = Vec::with_capacity(total_files);

        for (i, target) in targets.iter().enumerate() {
            if spec.cancel_token.is_cancelled() {
                return OpResult::Cancelled;
            }

            let progress = if total_files > 0 {
                (i as f64) / (total_files as f64)
            } else {
                0.0
            };
            if let Err(e) = self
                .event_sender
                .send(JobEvent::Progress(spec.id, progress))
            {
                tracing::error!("Failed to send job progress event for {:?}: {}", spec.id, e);
            }

            let record = match self.backend.delete_file(target, &spec.cancel_token).await {
                Ok(()) => OperationRecord {
                    source: Some(target.clone()),
                    destination: None,
                    succeeded: true,
                    failure_reason: None,
                    undo: UndoAvailability::NotApplicable,
                },
                Err(e) => OperationRecord {
                    source: Some(target.clone()),
                    destination: None,
                    succeeded: false,
                    // `{:#}` renders anyhow's whole source chain; `to_string()` shows
                    // only the outermost context and drops the underlying io::Error.
                    failure_reason: Some(format!("{e:#}")),
                    undo: UndoAvailability::NotApplicable,
                },
            };
            records.push(record);
        }

        if let Err(e) = self.event_sender.send(JobEvent::Progress(spec.id, 1.0)) {
            tracing::error!(
                "Failed to send job progress event (1.0) for {:?}: {}",
                spec.id,
                e
            );
        }

        OpResult::Success(SuccessData::OperationRecords(records))
    }

    /// Execute a move-to-trash operation. Loops per-target (not fail-fast)
    /// so every target is represented in the result, matching the
    /// convention established by `execute_change_attributes` (see
    /// `plan/7.6.transactional_rollback.md` §8).
    async fn execute_move_to_trash(
        &self,
        targets: &[Location],
        force_fallback: bool,
        spec: &JobSpec,
    ) -> OpResult {
        if spec.cancel_token.is_cancelled() {
            return OpResult::Cancelled;
        }

        let mut outcomes = Vec::with_capacity(targets.len());
        for target in targets {
            if spec.cancel_token.is_cancelled() {
                return OpResult::Cancelled;
            }

            let outcome = match self
                .backend
                .move_to_trash(target, force_fallback, &spec.cancel_token)
                .await
            {
                Ok(record) => crate::model::TrashOutcome {
                    target: target.clone(),
                    record: Some(record),
                    result: Ok(()),
                },
                Err(e) => crate::model::TrashOutcome {
                    target: target.clone(),
                    record: None,
                    result: Err(e.to_string()),
                },
            };
            outcomes.push(outcome);
        }

        OpResult::Success(SuccessData::TrashMoved(outcomes))
    }

    /// Execute a restore-from-trash operation. Per-target loop, same
    /// rationale as `execute_move_to_trash`.
    async fn execute_restore_from_trash(
        &self,
        records: &[crate::model::TrashRecord],
        spec: &JobSpec,
    ) -> OpResult {
        if spec.cancel_token.is_cancelled() {
            return OpResult::Cancelled;
        }

        let mut outcomes = Vec::with_capacity(records.len());
        for record in records {
            if spec.cancel_token.is_cancelled() {
                return OpResult::Cancelled;
            }
            let result = match self
                .backend
                .restore_from_trash(record, &spec.cancel_token)
                .await
            {
                Ok(()) => Ok(()),
                Err(e) => Err(e.to_string()),
            };
            outcomes.push(crate::model::RestoreOutcome {
                original: record.original.clone(),
                result,
            });
        }

        OpResult::Success(SuccessData::TrashRestored(outcomes))
    }

    /// Execute an empty-trash operation (permanent purge).
    async fn execute_empty_trash(
        &self,
        scope: crate::model::EmptyTrashScope,
        older_than_days: Option<u32>,
        fallback_roots: &[std::path::PathBuf],
        cancel_token: &CancellationToken,
    ) -> OpResult {
        if cancel_token.is_cancelled() {
            return OpResult::Cancelled;
        }
        match self
            .backend
            .empty_trash(scope, older_than_days, fallback_roots)
            .await
        {
            Ok(purged) => OpResult::Success(SuccessData::TrashEmptied { purged }),
            Err(e) => OpResult::Failed(format!("{e:#}")),
        }
    }

    /// Execute a non-destructive trash count/size scan.
    async fn execute_scan_trash(
        &self,
        fallback_roots: &[std::path::PathBuf],
        cancel_token: &CancellationToken,
    ) -> OpResult {
        if cancel_token.is_cancelled() {
            return OpResult::Cancelled;
        }
        match self.backend.scan_trash(fallback_roots, cancel_token).await {
            Ok((count, total_size)) => {
                OpResult::Success(SuccessData::TrashScanned { count, total_size })
            }
            Err(e) => OpResult::Failed(format!("{e:#}")),
        }
    }

    /// Execute a non-destructive trash listing (for the trash-browser dialog).
    async fn execute_list_trash(&self, fallback_roots: &[std::path::PathBuf]) -> OpResult {
        match self.backend.list_trash(fallback_roots).await {
            Ok(records) => OpResult::Success(SuccessData::TrashListed(records)),
            Err(e) => OpResult::Failed(format!("{e:#}")),
        }
    }

    /// Execute a mkdir operation
    async fn execute_mkdir(
        &self,
        location: &Location,
        cancel_token: &CancellationToken,
    ) -> OpResult {
        use crate::model::{OperationRecord, ReversalAction, UndoAvailability};

        if cancel_token.is_cancelled() {
            return OpResult::Cancelled;
        }

        let record = match self.backend.create_directory(location, cancel_token).await {
            Ok(()) => OperationRecord {
                source: None,
                destination: Some(location.clone()),
                succeeded: true,
                failure_reason: None,
                undo: UndoAvailability::Available(ReversalAction::Delete {
                    target: location.clone(),
                    recreate: Some(Box::new(ReversalAction::Mkdir {
                        location: location.clone(),
                    })),
                }),
            },
            Err(e) => OperationRecord {
                source: None,
                destination: Some(location.clone()),
                succeeded: false,
                // `{:#}` renders anyhow's whole source chain; `to_string()` shows
                // only the outermost context and drops the underlying io::Error.
                failure_reason: Some(format!("{e:#}")),
                undo: UndoAvailability::NotApplicable,
            },
        };

        OpResult::Success(SuccessData::OperationRecords(vec![record]))
    }

    /// Execute a create-file operation
    async fn execute_create_file(
        &self,
        location: &Location,
        cancel_token: &CancellationToken,
    ) -> OpResult {
        use crate::model::{OperationRecord, ReversalAction, UndoAvailability};

        if cancel_token.is_cancelled() {
            return OpResult::Cancelled;
        }

        let record = match self.backend.create_file(location, cancel_token).await {
            Ok(()) => OperationRecord {
                source: None,
                destination: Some(location.clone()),
                succeeded: true,
                failure_reason: None,
                undo: UndoAvailability::Available(ReversalAction::Delete {
                    target: location.clone(),
                    recreate: Some(Box::new(ReversalAction::CreateFile {
                        location: location.clone(),
                    })),
                }),
            },
            Err(e) => OperationRecord {
                source: None,
                destination: Some(location.clone()),
                succeeded: false,
                // `{:#}` renders anyhow's whole source chain; `to_string()` shows
                // only the outermost context and drops the underlying io::Error.
                failure_reason: Some(format!("{e:#}")),
                undo: UndoAvailability::NotApplicable,
            },
        };

        OpResult::Success(SuccessData::OperationRecords(vec![record]))
    }

    /// Execute a create-link operation (symlink/hardlink/junction).
    async fn execute_create_link(
        &self,
        target: &Location,
        link_path: &Location,
        kind: crate::model::LinkCreateKind,
        cancel_token: &CancellationToken,
    ) -> OpResult {
        use crate::model::{OperationRecord, ReversalAction, UndoAvailability};

        if cancel_token.is_cancelled() {
            return OpResult::Cancelled;
        }

        let record = match self
            .backend
            .create_link(target, link_path, kind, cancel_token)
            .await
        {
            Ok(()) => OperationRecord {
                source: Some(target.clone()),
                destination: Some(link_path.clone()),
                succeeded: true,
                failure_reason: None,
                // Undo deletes the LINK, never the target it points to.
                undo: UndoAvailability::Available(ReversalAction::Delete {
                    target: link_path.clone(),
                    recreate: Some(Box::new(ReversalAction::CreateLink {
                        target: target.clone(),
                        link_path: link_path.clone(),
                        kind,
                    })),
                }),
            },
            Err(e) => OperationRecord {
                source: Some(target.clone()),
                destination: Some(link_path.clone()),
                succeeded: false,
                // `{:#}` renders anyhow's whole source chain; `to_string()` shows
                // only the outermost context and drops the underlying io::Error.
                failure_reason: Some(format!("{e:#}")),
                undo: UndoAvailability::NotApplicable,
            },
        };

        OpResult::Success(SuccessData::OperationRecords(vec![record]))
    }

    /// Execute an attribute-change operation across one or more targets.
    ///
    /// Loops per-file rather than failing fast so that a Vec<FileOpOutcome>
    /// covering every target is always returned (see plan/7.6.transactional_rollback.md §8).
    async fn execute_change_attributes(
        &self,
        targets: &[Location],
        attrs: &crate::model::AttributeChange,
        cancel_token: &CancellationToken,
    ) -> OpResult {
        if cancel_token.is_cancelled() {
            return OpResult::Cancelled;
        }

        let mut outcomes = Vec::with_capacity(targets.len());
        for target in targets {
            let outcome = match self
                .backend
                .set_attributes(target, attrs, cancel_token)
                .await
            {
                Ok(old) => crate::model::FileOpOutcome {
                    target: target.clone(),
                    old: Some(old),
                    new: attrs.clone(),
                    result: Ok(()),
                },
                Err(e) => crate::model::FileOpOutcome {
                    target: target.clone(),
                    old: None,
                    new: attrs.clone(),
                    result: Err(e.to_string()),
                },
            };
            outcomes.push(outcome);
        }

        OpResult::Success(SuccessData::AttributesChanged(outcomes))
    }

    /// Execute a timestamp-change operation across one or more targets.
    async fn execute_change_timestamps(
        &self,
        targets: &[Location],
        times: &crate::model::TimestampChange,
        cancel_token: &CancellationToken,
    ) -> OpResult {
        if cancel_token.is_cancelled() {
            return OpResult::Cancelled;
        }

        let mut outcomes = Vec::with_capacity(targets.len());
        for target in targets {
            let outcome = match self
                .backend
                .set_timestamps(target, times, cancel_token)
                .await
            {
                Ok(old) => crate::model::FileOpOutcome {
                    target: target.clone(),
                    old: Some(old),
                    new: times.clone(),
                    result: Ok(()),
                },
                Err(e) => crate::model::FileOpOutcome {
                    target: target.clone(),
                    old: None,
                    new: times.clone(),
                    result: Err(e.to_string()),
                },
            };
            outcomes.push(outcome);
        }

        OpResult::Success(SuccessData::TimestampsChanged(outcomes))
    }

    /// Execute a rename operation
    async fn execute_rename(
        &self,
        from: &Location,
        to: &Location,
        cancel_token: &CancellationToken,
    ) -> OpResult {
        use crate::model::{OperationRecord, ReversalAction, UndoAvailability};

        if cancel_token.is_cancelled() {
            return OpResult::Cancelled;
        }

        let record = match self.backend.rename_file(from, to, cancel_token).await {
            Ok(()) => OperationRecord {
                source: Some(from.clone()),
                destination: Some(to.clone()),
                succeeded: true,
                failure_reason: None,
                undo: UndoAvailability::Available(ReversalAction::Rename {
                    from: to.clone(),
                    to: from.clone(),
                }),
            },
            Err(e) => OperationRecord {
                source: Some(from.clone()),
                destination: Some(to.clone()),
                succeeded: false,
                // `{:#}` renders anyhow's whole source chain; `to_string()` shows
                // only the outermost context and drops the underlying io::Error.
                // Merged from main, where the same change was made across the
                // OpResult::Failed sites — it matters more here, because this
                // record is now the *only* place the reason survives.
                failure_reason: Some(format!("{e:#}")),
                undo: UndoAvailability::NotApplicable,
            },
        };

        OpResult::Success(SuccessData::OperationRecords(vec![record]))
    }

    /// Execute a calculate size operation
    async fn execute_calculate_size(&self, location: &Location, spec: &JobSpec) -> OpResult {
        // Use the progress callback version to send updates
        let event_sender = self.event_sender.clone();
        let job_id = spec.id;

        // Track progress updates
        let last_update = std::sync::Arc::new(std::sync::Mutex::new(std::time::Instant::now()));

        let result = self
            .backend
            .calculate_directory_size_with_progress(
                location,
                &spec.cancel_token,
                Box::new(move |items_processed, _current_size| {
                    // Send progress updates every 100ms to avoid flooding
                    let mut last = last_update
                        .lock()
                        .expect("last_update mutex should not be poisoned");
                    if last.elapsed() > std::time::Duration::from_millis(100) {
                        // We don't know the total, so we can't calculate a percentage
                        // Send a progress value that indicates activity (oscillating between 0.3 and 0.7)
                        let progress = 0.5 + 0.2 * ((items_processed % 10) as f64 / 10.0 - 0.5);
                        if let Err(e) = event_sender.send(JobEvent::Progress(job_id, progress)) {
                            tracing::error!(
                                "Failed to send job progress event for {:?}: {}",
                                job_id,
                                e
                            );
                        }
                        *last = std::time::Instant::now();
                    }
                }),
            )
            .await;

        match result {
            Ok(size) => OpResult::Success(SuccessData::SizeCalculated(size)),
            Err(e) => {
                if spec.cancel_token.is_cancelled() {
                    OpResult::Cancelled
                } else {
                    OpResult::Failed(format!("{e:#}"))
                }
            }
        }
    }

    /// Execute an extract archive operation
    async fn execute_extract_archive(
        &self,
        archive: &Location,
        dest: &Location,
        spec: &JobSpec,
    ) -> OpResult {
        if spec.cancel_token.is_cancelled() {
            return OpResult::Cancelled;
        }

        match self
            .archive_handler
            .extract_all(archive, dest, &spec.cancel_token)
            .await
        {
            Ok(()) => OpResult::Success(SuccessData::None),
            Err(e) => {
                if spec.cancel_token.is_cancelled() {
                    OpResult::Cancelled
                } else {
                    OpResult::Failed(format!("{e:#}"))
                }
            }
        }
    }

    /// Execute a create archive operation
    async fn execute_create_archive(
        &self,
        sources: &[Location],
        dest: &Location,
        spec: &JobSpec,
    ) -> OpResult {
        use crate::model::{OperationRecord, ReversalAction, UndoAvailability};

        if spec.cancel_token.is_cancelled() {
            return OpResult::Cancelled;
        }

        let record = match self
            .archive_handler
            .create_archive(sources, dest, &spec.cancel_token)
            .await
        {
            Ok(()) => OperationRecord {
                source: None,
                destination: Some(dest.clone()),
                succeeded: true,
                failure_reason: None,
                undo: UndoAvailability::Available(ReversalAction::Delete {
                    target: dest.clone(),
                    recreate: Some(Box::new(ReversalAction::CreateArchive {
                        sources: sources.to_vec(),
                        dest: dest.clone(),
                    })),
                }),
            },
            Err(e) => {
                if spec.cancel_token.is_cancelled() {
                    return OpResult::Cancelled;
                }
                OperationRecord {
                    source: None,
                    destination: Some(dest.clone()),
                    succeeded: false,
                    // `{:#}` renders anyhow's whole source chain; `to_string()` shows
                    // only the outermost context and drops the underlying io::Error.
                    failure_reason: Some(format!("{e:#}")),
                    undo: UndoAvailability::NotApplicable,
                }
            }
        };

        OpResult::Success(SuccessData::OperationRecords(vec![record]))
    }

    /// Execute a batch of `ReversalAction`s (Undo or Redo — see
    /// `JobKind::ExecuteReversal` docs). Each action reuses the same backend
    /// call its forward-executor counterpart uses, so `next_action` for the
    /// resulting record is derived the identical way — Move/Rename/
    /// RestoreAttributes/RestoreTimestamps/RestoreFromTrash/MoveToTrash all
    /// mechanically self-flip (no data destroyed); Copy/Mkdir/CreateFile/
    /// CreateLink/CreateArchive undo to `Delete{recreate: Some(self)}`
    /// exactly like their forward executors do; and `Delete` replays its
    /// carried `recreate` (the one case nothing else can derive).
    async fn execute_reversal(
        &self,
        actions: &[crate::model::ReversalAction],
        spec: &JobSpec,
    ) -> OpResult {
        use crate::model::{OperationRecord, ReversalAction, UndoAvailability};

        let total = actions.len();
        let mut records = Vec::with_capacity(total);

        for (i, action) in actions.iter().enumerate() {
            if spec.cancel_token.is_cancelled() {
                return OpResult::Cancelled;
            }

            let progress = if total > 0 {
                (i as f64) / (total as f64)
            } else {
                0.0
            };
            if let Err(e) = self
                .event_sender
                .send(JobEvent::Progress(spec.id, progress))
            {
                tracing::error!("Failed to send job progress event for {:?}: {}", spec.id, e);
            }

            let record = match action.clone() {
                ReversalAction::Copy { from, to } => {
                    match self.copy_location(&from, &to, &spec.cancel_token).await {
                        Ok(()) => OperationRecord {
                            source: Some(from.clone()),
                            destination: Some(to.clone()),
                            succeeded: true,
                            failure_reason: None,
                            undo: UndoAvailability::Available(ReversalAction::Delete {
                                target: to.clone(),
                                recreate: Some(Box::new(ReversalAction::Copy { from, to })),
                            }),
                        },
                        Err(e) => failed_record(Some(from), Some(to), format!("{e:#}")),
                    }
                }
                ReversalAction::Move { from, to } => {
                    match self.backend.move_file(&from, &to, &spec.cancel_token).await {
                        Ok(()) => OperationRecord {
                            source: Some(from.clone()),
                            destination: Some(to.clone()),
                            succeeded: true,
                            failure_reason: None,
                            undo: UndoAvailability::Available(ReversalAction::Move {
                                from: to,
                                to: from,
                            }),
                        },
                        Err(e) => failed_record(Some(from), Some(to), format!("{e:#}")),
                    }
                }
                ReversalAction::Rename { from, to } => match self
                    .backend
                    .rename_file(&from, &to, &spec.cancel_token)
                    .await
                {
                    Ok(()) => OperationRecord {
                        source: Some(from.clone()),
                        destination: Some(to.clone()),
                        succeeded: true,
                        failure_reason: None,
                        undo: UndoAvailability::Available(ReversalAction::Rename {
                            from: to,
                            to: from,
                        }),
                    },
                    Err(e) => failed_record(Some(from), Some(to), format!("{e:#}")),
                },
                ReversalAction::Delete { target, recreate } => {
                    match self.backend.delete_file(&target, &spec.cancel_token).await {
                        Ok(()) => OperationRecord {
                            source: Some(target.clone()),
                            destination: None,
                            succeeded: true,
                            failure_reason: None,
                            undo: match recreate {
                                Some(action) => UndoAvailability::Available(*action),
                                None => UndoAvailability::NotApplicable,
                            },
                        },
                        Err(e) => failed_record(Some(target), None, format!("{e:#}")),
                    }
                }
                ReversalAction::Mkdir { location } => match self
                    .backend
                    .create_directory(&location, &spec.cancel_token)
                    .await
                {
                    Ok(()) => OperationRecord {
                        source: None,
                        destination: Some(location.clone()),
                        succeeded: true,
                        failure_reason: None,
                        undo: UndoAvailability::Available(ReversalAction::Delete {
                            target: location.clone(),
                            recreate: Some(Box::new(ReversalAction::Mkdir { location })),
                        }),
                    },
                    Err(e) => failed_record(None, Some(location), format!("{e:#}")),
                },
                ReversalAction::CreateFile { location } => match self
                    .backend
                    .create_file(&location, &spec.cancel_token)
                    .await
                {
                    Ok(()) => OperationRecord {
                        source: None,
                        destination: Some(location.clone()),
                        succeeded: true,
                        failure_reason: None,
                        undo: UndoAvailability::Available(ReversalAction::Delete {
                            target: location.clone(),
                            recreate: Some(Box::new(ReversalAction::CreateFile { location })),
                        }),
                    },
                    Err(e) => failed_record(None, Some(location), format!("{e:#}")),
                },
                ReversalAction::CreateLink {
                    target,
                    link_path,
                    kind,
                } => match self
                    .backend
                    .create_link(&target, &link_path, kind, &spec.cancel_token)
                    .await
                {
                    Ok(()) => OperationRecord {
                        source: Some(target.clone()),
                        destination: Some(link_path.clone()),
                        succeeded: true,
                        failure_reason: None,
                        undo: UndoAvailability::Available(ReversalAction::Delete {
                            target: link_path.clone(),
                            recreate: Some(Box::new(ReversalAction::CreateLink {
                                target,
                                link_path,
                                kind,
                            })),
                        }),
                    },
                    Err(e) => failed_record(Some(target), Some(link_path), format!("{e:#}")),
                },
                ReversalAction::RestoreAttributes { target, attrs } => match self
                    .backend
                    .set_attributes(&target, &attrs, &spec.cancel_token)
                    .await
                {
                    Ok(previous) => OperationRecord {
                        source: None,
                        destination: Some(target.clone()),
                        succeeded: true,
                        failure_reason: None,
                        undo: UndoAvailability::Available(ReversalAction::RestoreAttributes {
                            target,
                            attrs: previous,
                        }),
                    },
                    Err(e) => failed_record(None, Some(target), e.to_string()),
                },
                ReversalAction::RestoreTimestamps { target, times } => match self
                    .backend
                    .set_timestamps(&target, &times, &spec.cancel_token)
                    .await
                {
                    Ok(previous) => OperationRecord {
                        source: None,
                        destination: Some(target.clone()),
                        succeeded: true,
                        failure_reason: None,
                        undo: UndoAvailability::Available(ReversalAction::RestoreTimestamps {
                            target,
                            times: previous,
                        }),
                    },
                    Err(e) => failed_record(None, Some(target), e.to_string()),
                },
                ReversalAction::MoveToTrash { target } => match self
                    .backend
                    .move_to_trash(&target, false, &spec.cancel_token)
                    .await
                {
                    Ok(new_record) => OperationRecord {
                        source: Some(target.clone()),
                        destination: None,
                        succeeded: true,
                        failure_reason: None,
                        undo: UndoAvailability::Available(ReversalAction::RestoreFromTrash {
                            record: new_record,
                        }),
                    },
                    Err(e) => failed_record(Some(target), None, e.to_string()),
                },
                ReversalAction::RestoreFromTrash { record } => {
                    let original = record.original.clone();
                    match self
                        .backend
                        .restore_from_trash(&record, &spec.cancel_token)
                        .await
                    {
                        Ok(()) => OperationRecord {
                            source: None,
                            destination: Some(original.clone()),
                            succeeded: true,
                            failure_reason: None,
                            undo: UndoAvailability::Available(ReversalAction::MoveToTrash {
                                target: original,
                            }),
                        },
                        Err(e) => failed_record(None, Some(original), e.to_string()),
                    }
                }
                ReversalAction::CreateArchive { sources, dest } => match self
                    .archive_handler
                    .create_archive(&sources, &dest, &spec.cancel_token)
                    .await
                {
                    Ok(()) => OperationRecord {
                        source: None,
                        destination: Some(dest.clone()),
                        succeeded: true,
                        failure_reason: None,
                        undo: UndoAvailability::Available(ReversalAction::Delete {
                            target: dest.clone(),
                            recreate: Some(Box::new(ReversalAction::CreateArchive {
                                sources,
                                dest,
                            })),
                        }),
                    },
                    Err(e) => failed_record(None, Some(dest), format!("{e:#}")),
                },
            };
            records.push(record);
        }

        if let Err(e) = self.event_sender.send(JobEvent::Progress(spec.id, 1.0)) {
            tracing::error!(
                "Failed to send job progress event (1.0) for {:?}: {}",
                spec.id,
                e
            );
        }

        OpResult::Success(SuccessData::OperationRecords(records))
    }

    /// Execute a custom function
    async fn execute_custom_function(
        &self,
        command: &str,
        working_dir: &Location,
        pipe_to_action: &Option<PipeToAction>,
        spec: &JobSpec,
        shell: Option<&str>,
    ) -> OpResult {
        // Extract local path from working directory
        let working_path = match working_dir {
            Location::Local(path) => path.clone(),
            _ => return OpResult::Failed("Custom functions only support local paths".to_string()),
        };

        // Check cancellation before starting
        if spec.cancel_token.is_cancelled() {
            return OpResult::Cancelled;
        }

        // Determine shell to use.
        // On Windows, cmd.exe gets /D before /C to disable AutoRun registry entries
        // (Clink and similar tools hook there; without /D they try to inject into the
        // non-interactive session and may return a non-zero exit code).
        #[derive(PartialEq)]
        enum ShellKind {
            Cmd,
            Other,
        }
        let (shell_cmd, shell_arg, shell_kind) = if let Some(shell_name) = shell {
            match shell_name {
                "bash" => ("bash", "-c", ShellKind::Other),
                "zsh" => ("zsh", "-c", ShellKind::Other),
                "powershell" | "powershell.exe" => ("powershell", "-Command", ShellKind::Other),
                "cmd" | "cmd.exe" => ("cmd", "/C", ShellKind::Cmd),
                _ => {
                    #[cfg(target_os = "windows")]
                    {
                        ("cmd", "/C", ShellKind::Cmd)
                    }
                    #[cfg(not(target_os = "windows"))]
                    {
                        ("sh", "-c", ShellKind::Other)
                    }
                }
            }
        } else {
            #[cfg(target_os = "windows")]
            {
                ("cmd", "/C", ShellKind::Cmd)
            }
            #[cfg(not(target_os = "windows"))]
            {
                ("sh", "-c", ShellKind::Other)
            }
        };

        // Execute the command.
        // For cmd.exe on Windows we use raw_arg instead of arg so that Rust does NOT
        // apply its own \"-escaping.  cmd.exe has its own quoting rules and treats
        // backslash-quote as two literal characters, corrupting paths that contain
        // double-quoted strings.  raw_arg passes the token exactly as given.
        let mut cmd = tokio::process::Command::new(shell_cmd);
        #[cfg(target_os = "windows")]
        {
            if shell_kind == ShellKind::Cmd {
                cmd.raw_arg("/D").raw_arg("/C").raw_arg(command);
            } else {
                cmd.arg(shell_arg).arg(command);
            }
        }
        #[cfg(not(target_os = "windows"))]
        {
            // ShellKind only selects between cmd.exe's raw_arg path and the normal
            // one above; off Windows there is no cmd.exe and nothing reads it.
            let _ = shell_kind;
            cmd.arg(shell_arg).arg(command);
        }
        cmd.current_dir(working_path);
        let output = cmd.output().await;

        match output {
            Ok(output) => {
                if output.status.success() {
                    let stdout = String::from_utf8_lossy(&output.stdout).to_string();

                    // Handle PipeToAction if specified
                    if let Some(_action) = pipe_to_action {
                        // PipeToAction handling will be done by the caller
                        // We just return the output
                        OpResult::Success(SuccessData::CustomFunctionOutput(stdout))
                    } else {
                        OpResult::Success(SuccessData::CustomFunctionOutput(stdout))
                    }
                } else {
                    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
                    OpResult::Failed(stderr)
                }
            }
            Err(e) => OpResult::Failed(format!("{e:#}")),
        }
    }

    /// Spawn a program directly without a shell, avoiding cmd.exe quote-mangling on Windows.
    ///
    /// Stdio is never inherited from RWF's own console: callers of this job (`editor_job`,
    /// `system_open_job`) launch via `cmd /c <program> ...` on Windows, and cmd.exe honors
    /// the user's `HKCU\Software\Microsoft\Command Processor\AutoRun` hook (e.g. Clink) for
    /// *every* new cmd.exe instance, including this transient one. If that hook fails or
    /// prints anything, it writes straight to whatever console it inherited — which, without
    /// this redirection, is RWF's own alternate-screen TUI, corrupting the display. Piping
    /// all three streams to null makes the child fully detached from our console regardless
    /// of what it (or a shell hook wrapping it) tries to print.
    async fn execute_spawn_process(
        &self,
        program: &str,
        args: &[String],
        wait: bool,
        spec: &JobSpec,
    ) -> crate::job::OpResult {
        if spec.cancel_token.is_cancelled() {
            return crate::job::OpResult::Cancelled;
        }
        // The exact command line differs per OS (cmd start / open / xdg-open /
        // editor), so record it where the process is built.
        tracing::debug!(
            "[SpawnProcess] program={:?} args={:?} wait={}",
            program,
            args,
            wait
        );
        let mut cmd = tokio::process::Command::new(program);
        #[cfg(target_os = "windows")]
        if program.eq_ignore_ascii_case("cmd") || program.eq_ignore_ascii_case("cmd.exe") {
            // Rust only quotes args containing ASCII space/tab, so a path with a
            // full-width space (U+3000) reaches cmd.exe unquoted and is split.
            // Quote for cmd.exe ourselves and bypass Rust's escaping.
            for a in args {
                cmd.raw_arg(cmd_quote_arg(a));
            }
        } else {
            cmd.args(args);
        }
        #[cfg(not(target_os = "windows"))]
        cmd.args(args);
        cmd.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        if wait {
            // Block this job (not the UI thread) until the child exits, so callers
            // can react to "editor closed" via the normal job-completion event.
            match cmd.status().await {
                Ok(_) => crate::job::OpResult::Success(crate::job::SuccessData::None),
                Err(e) => {
                    crate::job::OpResult::Failed(format!("cannot start '{}': {}", program, e))
                }
            }
        } else {
            match cmd.spawn() {
                Ok(_) => crate::job::OpResult::Success(crate::job::SuccessData::None),
                Err(e) => {
                    crate::job::OpResult::Failed(format!("cannot start '{}': {}", program, e))
                }
            }
        }
    }

    /// Execute a search operation
    async fn execute_search(
        &self,
        _location: &Location,
        _pattern: &str,
        _recursive: bool,
        _spec: &JobSpec,
    ) -> OpResult {
        // Search operations are not yet implemented
        // This is a placeholder for future implementation
        OpResult::Failed("Search not yet implemented".to_string())
    }

    /// Read the entire file into memory on the blocking pool and send ViewerReady.
    /// Using InMemory for all files means the UI thread (Tokio async worker) never
    /// touches OS file handles or mmap pages — eliminating page-fault stalls that
    /// occur when another process is concurrently writing to the file.
    async fn execute_load_image_preview(
        &self,
        location: &Location,
        cache_dir: Option<std::path::PathBuf>,
        hw_accel: Option<String>,
        cancel_token: &CancellationToken,
    ) -> OpResult {
        use crate::media_preview::{load_preview, PreviewFailure, FFMPEG_PROGRAM};
        let path = match location {
            Location::Local(p) => p.clone(),
            _ => {
                return OpResult::Success(SuccessData::ImagePreview(Err(PreviewFailure::rejected(
                    "preview is only available for local files",
                ))))
            }
        };
        let cancel = cancel_token.clone();
        let result = tokio::task::spawn_blocking(move || {
            load_preview(
                &path,
                cache_dir.as_deref(),
                std::ffi::OsStr::new(FFMPEG_PROGRAM),
                hw_accel.as_deref(),
                &|| cancel.is_cancelled(),
            )
        })
        .await
        .unwrap_or_else(|e| {
            Err(PreviewFailure::unavailable(format!(
                "preview task failed: {e}"
            )))
        });
        if cancel_token.is_cancelled() {
            return OpResult::Cancelled;
        }
        OpResult::Success(SuccessData::ImagePreview(result))
    }

    async fn execute_sweep_preview_cache(cache_dir: std::path::PathBuf) -> OpResult {
        let outcome = tokio::task::spawn_blocking(move || {
            crate::media_preview::sweep(
                &cache_dir,
                crate::media_preview::SweepLimits::default(),
                std::time::SystemTime::now(),
            )
        })
        .await;
        match outcome {
            Ok(Ok(r)) => tracing::debug!(
                removed = r.removed,
                kept_bytes = r.kept_bytes,
                "preview cache swept"
            ),
            Ok(Err(e)) => tracing::warn!("preview cache sweep failed: {e}"),
            Err(e) => tracing::warn!("preview cache sweep task failed: {e}"),
        }
        // Housekeeping never surfaces as a failed job.
        OpResult::Success(SuccessData::None)
    }

    async fn execute_load_file_for_viewer(
        &self,
        job_id: JobId,
        location: &Location,
        index_lines: bool,
        large_file_threshold: usize,
        cancel_token: &CancellationToken,
    ) -> OpResult {
        if cancel_token.is_cancelled() {
            return OpResult::Cancelled;
        }

        let path = match location {
            Location::Local(p) => p.clone(),
            Location::Archive { .. } => {
                return OpResult::Failed("Archive file viewing not yet implemented".to_string())
            }
            _ => return OpResult::Failed("Unsupported location type for file viewing".to_string()),
        };

        // All file I/O runs on the blocking thread pool so the Tokio async thread
        // (which drives the UI event loop) is never stalled.
        //
        // Files ≤ inmem_threshold are read entirely into RAM. This avoids page-fault
        // delays from concurrent writes. The complete line index is also built inline
        // so ViewerReady arrives with a fully indexed, stable snapshot.
        //
        // Files > inmem_threshold use SeekableFile (File + Seek + Read, no mmap).
        let inmem_threshold = large_file_threshold;

        let path_for_open = path.clone();
        let index_lines_flag = index_lines;

        // Returns (FileBytes, encoding, Option<complete LineIndex>).
        // The Option is Some for the InMemory path (index built inline).
        let open_result: std::io::Result<(FileBytes, TextEncoding, Option<LineIndex>)> =
            tokio::task::spawn_blocking(move || {
                let meta = std::fs::metadata(&path_for_open)?;
                let file_size = meta.len() as usize;

                if file_size <= inmem_threshold {
                    let bytes = std::fs::read(&path_for_open)?;
                    let sample_len = bytes.len().min(16384);
                    let encoding = TextEncoding::detect(&bytes[..sample_len]);

                    let complete_index = if index_lines_flag {
                        let total = bytes.len();
                        let mut offsets: Vec<u64> = vec![0];
                        for (i, &b) in bytes.iter().enumerate() {
                            if b == b'\n' && i + 1 < total {
                                offsets.push((i + 1) as u64);
                            }
                        }
                        Some(LineIndex {
                            offsets,
                            is_complete: true,
                        })
                    } else {
                        None
                    };

                    Ok((FileBytes::InMemory(bytes), encoding, complete_index))
                } else {
                    // Large file: Seekable (File + Seek + Read, no mmap).
                    // On Windows, File::open uses FILE_SHARE_READ|FILE_SHARE_WRITE by
                    // default — concurrent writes (e.g. active log files) are safe.
                    let file = std::fs::File::open(&path_for_open)?;
                    let size = meta.len();
                    let seekable = SeekableFile::new(file, size);
                    let sample = seekable.read_bytes(0, 16384.min(size as usize))?;
                    let encoding = TextEncoding::detect(&sample);
                    Ok((FileBytes::Seekable(seekable), encoding, None))
                }
            })
            .await
            .unwrap_or_else(|e| Err(std::io::Error::other(e.to_string())));

        let (file_bytes, encoding, complete_index) = match open_result {
            Ok(triple) => triple,
            Err(e) => return OpResult::Failed(format!("Failed to open file: {}", e)),
        };

        // Small text-mode files arrive with a complete index, and hex mode needs none.
        // In both cases we can send ViewerReady immediately and return.
        if !index_lines || complete_index.is_some() {
            let idx = complete_index.unwrap_or_else(|| {
                let mut i = LineIndex::new();
                i.is_complete = true;
                i
            });
            let buffer = ViewerBuffer::new(file_bytes, idx);
            let _ = self
                .event_sender
                .send(JobEvent::ViewerReady(job_id, buffer, encoding));
            return OpResult::Success(SuccessData::None);
        }

        // Large text-mode file: send the buffer first so the visible viewport renders
        // before the full index is ready, then build the index on a separate blocking
        // thread using a dedicated file handle (never contends with SeekableFile render handle).
        let buffer = ViewerBuffer::new(file_bytes, LineIndex::new());
        let _ = self
            .event_sender
            .send(JobEvent::ViewerReady(job_id, buffer.clone(), encoding));

        let total = buffer.total_bytes();
        if total == 0 {
            buffer
                .line_index
                .lock()
                .expect("line_index mutex should not be poisoned")
                .is_complete = true;
            return OpResult::Success(SuccessData::None);
        }

        let buffer_for_scan = buffer.clone();
        let cancel = cancel_token.clone();
        let event_tx = self.event_sender.clone();
        let path_for_index = path.clone();
        tokio::task::spawn_blocking(move || {
            use std::io::Read;
            const CHUNK: usize = 4 * 1024 * 1024;

            // Open a dedicated handle for sequential scanning — never contends
            // with the SeekableFile render handle (or InMemory's in-memory vec).
            let mut index_file = match std::fs::File::open(&path_for_index) {
                Ok(f) => f,
                Err(_) => {
                    buffer_for_scan
                        .line_index
                        .lock()
                        .expect("line_index mutex should not be poisoned")
                        .is_complete = true;
                    return;
                }
            };

            let mut read_buf = vec![0u8; CHUNK];
            let mut abs_offset = 0u64;

            loop {
                if cancel.is_cancelled() {
                    return;
                }

                let n = match index_file.read(&mut read_buf) {
                    Ok(0) => break,
                    Ok(n) => n,
                    Err(_) => break,
                };

                let mut local: Vec<u64> = Vec::new();
                for (i, &byte) in read_buf.iter().enumerate().take(n) {
                    let abs = abs_offset + i as u64;
                    if byte == b'\n' && abs + 1 < total as u64 {
                        local.push(abs + 1);
                    }
                }
                if !local.is_empty() {
                    buffer_for_scan
                        .line_index
                        .lock()
                        .expect("line_index mutex should not be poisoned")
                        .offsets
                        .extend_from_slice(&local);
                }
                abs_offset += n as u64;
                let _ = event_tx.send(JobEvent::Progress(job_id, abs_offset as f64 / total as f64));
            }

            buffer_for_scan
                .line_index
                .lock()
                .expect("line_index mutex should not be poisoned")
                .is_complete = true;
        })
        .await
        .ok();

        OpResult::Success(SuccessData::None)
    }

    /// Detect a single file's content type from its leading bytes (magic-byte
    /// detection, Phase 7.3). Reads at most the first 300 bytes on the blocking
    /// thread pool via `SeekableFile`, mirroring `execute_load_file_for_viewer`'s
    /// large-file read path so the async worker thread never touches file I/O.
    async fn execute_detect_file_type(
        &self,
        path: &std::path::Path,
        cancel_token: &CancellationToken,
    ) -> OpResult {
        if cancel_token.is_cancelled() {
            return OpResult::Cancelled;
        }

        match detect_file_type_blocking(path.to_path_buf()).await {
            Ok((kind, header_bytes)) => {
                OpResult::Success(SuccessData::FileTypeDetected { kind, header_bytes })
            }
            Err(e) => OpResult::Failed(format!(
                "Failed to detect file type for {}: {}",
                path.display(),
                e
            )),
        }
    }

    /// Detect content types for multiple files in one job (used to group marked
    /// files for the "Open With..." picker). A per-file read error is mapped to
    /// `DetectedKind::Unknown` for that entry rather than failing the whole batch —
    /// one unreadable file (permissions, mid-flight deletion) shouldn't block
    /// detection for the rest of the marked set. Checks `spec.cancel_token` once
    /// per item, same pattern as `execute_delete`/`execute_copy`/`execute_move` —
    /// marked-file sets are exactly the potentially-large case this job exists for.
    async fn execute_detect_file_types_batch(
        &self,
        paths: &[std::path::PathBuf],
        spec: &JobSpec,
    ) -> OpResult {
        let mut results = Vec::with_capacity(paths.len());
        for path in paths {
            if spec.cancel_token.is_cancelled() {
                return OpResult::Cancelled;
            }
            let kind = detect_file_type_blocking(path.clone())
                .await
                .map(|(kind, _header_bytes)| kind)
                .unwrap_or(crate::magic::DetectedKind::Unknown);
            results.push((path.clone(), kind));
        }
        OpResult::Success(SuccessData::FileTypesDetected(results))
    }

    /// Execute a background viewer search (hex or text mode).
    /// Sends ViewerSearchComplete when done; the standard Completed event follows.
    #[allow(clippy::too_many_arguments)]
    async fn execute_viewer_search(
        &self,
        job_id: JobId,
        location: &Location,
        migemo_pattern: Option<&str>,
        query: &str,
        is_hex_mode: bool,
        encoding: TextEncoding,
        case_sensitive: bool,
        large_file_threshold: usize,
        cancel_token: &CancellationToken,
    ) -> OpResult {
        let path = match location {
            Location::Local(p) => p.clone(),
            _ => {
                return OpResult::Failed("Viewer search only supported for local files".to_string())
            }
        };
        let query = query.to_string();
        let migemo = migemo_pattern.map(|s| s.to_string());
        let event_tx = self.event_sender.clone();
        let cancel = cancel_token.clone();

        let matches: Vec<(usize, usize, usize)> = tokio::task::spawn_blocking(move || {
            use crate::model::viewer::hex_query_has_pattern;
            use std::io::{Read, Seek, SeekFrom};

            let meta = match std::fs::metadata(&path) {
                Ok(m) => m,
                Err(_) => return vec![],
            };
            let file_size = meta.len() as usize;

            if is_hex_mode {
                // ── Hex search ────────────────────────────────────────────────────────
                if !hex_query_has_pattern(&query) {
                    return vec![];
                }

                let trimmed = query.trim();
                // Determine the byte needle from the query
                let needle_opt: Option<Vec<u8>> = if let Some(rest) = trimmed
                    .strip_prefix("0x")
                    .or_else(|| trimmed.strip_prefix("0X"))
                {
                    if rest.len() >= 2
                        && rest.len() % 2 == 0
                        && rest.chars().all(|c| c.is_ascii_hexdigit())
                    {
                        (0..rest.len())
                            .step_by(2)
                            .map(|i| u8::from_str_radix(&rest[i..i + 2], 16).ok())
                            .collect()
                    } else {
                        None
                    }
                } else if trimmed.chars().all(|c| c.is_ascii_hexdigit())
                    && trimmed.len().is_multiple_of(2)
                {
                    (0..trimmed.len())
                        .step_by(2)
                        .map(|i| u8::from_str_radix(&trimmed[i..i + 2], 16).ok())
                        .collect()
                } else if trimmed.contains(' ')
                    && trimmed.chars().all(|c| c.is_ascii_hexdigit() || c == ' ')
                {
                    let no_space: String = trimmed.chars().filter(|&c| c != ' ').collect();
                    if no_space.len() >= 2 && no_space.len().is_multiple_of(2) {
                        (0..no_space.len())
                            .step_by(2)
                            .map(|i| u8::from_str_radix(&no_space[i..i + 2], 16).ok())
                            .collect()
                    } else {
                        None
                    }
                } else {
                    Some(trimmed.as_bytes().to_vec())
                };

                let needle = match needle_opt {
                    Some(n) if !n.is_empty() => n,
                    _ => return vec![],
                };
                let ci = !case_sensitive && needle.iter().any(|&b| b.is_ascii_alphabetic());
                let lower_needle: Vec<u8> = if ci {
                    needle.iter().map(|b| b.to_ascii_lowercase()).collect()
                } else {
                    vec![]
                };

                const CHUNK: usize = 4 * 1024 * 1024;
                let overlap = needle.len().saturating_sub(1);
                let mut result = Vec::new();
                let mut file = match std::fs::File::open(&path) {
                    Ok(f) => f,
                    Err(_) => return vec![],
                };
                let mut chunk_start = 0usize;
                while chunk_start < file_size {
                    if cancel.is_cancelled() {
                        return result;
                    }
                    let read_start = chunk_start.saturating_sub(overlap);
                    let read_end = (chunk_start + CHUNK).min(file_size);
                    if file.seek(SeekFrom::Start(read_start as u64)).is_err() {
                        break;
                    }
                    let mut buf = vec![0u8; read_end - read_start];
                    let mut pos = 0;
                    while pos < buf.len() {
                        match file.read(&mut buf[pos..]) {
                            Ok(0) | Err(_) => break,
                            Ok(n) => pos += n,
                        }
                    }
                    buf.truncate(pos);
                    let n = needle.len();
                    if buf.len() >= n {
                        for i in 0..=buf.len() - n {
                            let matched = if ci {
                                lower_needle
                                    .iter()
                                    .zip(&buf[i..i + n])
                                    .all(|(&a, &b)| a == b.to_ascii_lowercase())
                            } else {
                                &buf[i..i + n] == needle.as_slice()
                            };
                            if matched {
                                let abs_s = read_start + i;
                                let abs_e = abs_s + n;
                                if abs_e > chunk_start {
                                    result.push((abs_s / 16, abs_s, abs_e));
                                }
                            }
                        }
                    }
                    chunk_start = read_end;
                }
                result
            } else {
                // ── Text search ───────────────────────────────────────────────────────
                let pattern = if let Some(mp) = migemo.as_deref() {
                    mp.to_string()
                } else if case_sensitive {
                    regex::escape(&query)
                } else {
                    format!("(?i){}", regex::escape(&query))
                };
                let re = match regex::Regex::new(&pattern) {
                    Ok(r) => r,
                    Err(_) => return vec![],
                };

                let mut matches: Vec<(usize, usize, usize)> = Vec::new();

                if file_size <= large_file_threshold {
                    // Small file: read all at once
                    let bytes = match std::fs::read(&path) {
                        Ok(b) => b,
                        Err(_) => return vec![],
                    };
                    let mut line_idx = 0usize;
                    let mut line_start = 0usize;
                    while line_start <= bytes.len() {
                        if cancel.is_cancelled() {
                            return matches;
                        }
                        let line_end = bytes[line_start..]
                            .iter()
                            .position(|&b| b == b'\n')
                            .map(|p| line_start + p + 1)
                            .unwrap_or(bytes.len());
                        let raw = &bytes[line_start..line_end.min(bytes.len())];
                        let raw = if raw.last() == Some(&b'\n') {
                            &raw[..raw.len() - 1]
                        } else {
                            raw
                        };
                        let raw = if raw.last() == Some(&b'\r') {
                            &raw[..raw.len() - 1]
                        } else {
                            raw
                        };
                        let decoded = encoding.decode(raw);
                        for m in re.find_iter(&decoded) {
                            matches.push((line_idx, m.start(), m.end()));
                        }
                        if line_end >= bytes.len() {
                            break;
                        }
                        line_start = line_end;
                        line_idx += 1;
                    }
                } else {
                    // Large file: two-pass (build line index, then search)
                    let mut file = match std::fs::File::open(&path) {
                        Ok(f) => f,
                        Err(_) => return vec![],
                    };
                    const CHUNK: usize = 4 * 1024 * 1024;
                    let mut line_offsets: Vec<u64> = vec![0];
                    let mut buf = vec![0u8; CHUNK];
                    let mut abs = 0u64;
                    loop {
                        if cancel.is_cancelled() {
                            return matches;
                        }
                        let n = match file.read(&mut buf) {
                            Ok(0) | Err(_) => break,
                            Ok(n) => n,
                        };
                        for (i, &byte) in buf.iter().enumerate().take(n) {
                            if byte == b'\n' {
                                line_offsets.push(abs + i as u64 + 1);
                            }
                        }
                        abs += n as u64;
                    }
                    let mut file2 = match std::fs::File::open(&path) {
                        Ok(f) => f,
                        Err(_) => return matches,
                    };
                    for (line_idx, &start) in line_offsets.iter().enumerate() {
                        if cancel.is_cancelled() {
                            return matches;
                        }
                        let end = line_offsets
                            .get(line_idx + 1)
                            .copied()
                            .unwrap_or(file_size as u64);
                        let len = (end - start) as usize;
                        if len == 0 {
                            continue;
                        }
                        if file2.seek(SeekFrom::Start(start)).is_err() {
                            break;
                        }
                        let mut raw = vec![0u8; len.min(65536)];
                        let mut pos = 0;
                        while pos < raw.len() {
                            match file2.read(&mut raw[pos..]) {
                                Ok(0) | Err(_) => break,
                                Ok(n) => pos += n,
                            }
                        }
                        raw.truncate(pos);
                        while matches!(raw.last(), Some(&b'\n') | Some(&b'\r')) {
                            raw.pop();
                        }
                        let decoded = encoding.decode(&raw);
                        for m in re.find_iter(&decoded) {
                            matches.push((line_idx, m.start(), m.end()));
                        }
                    }
                }
                matches
            }
        })
        .await
        .unwrap_or_default();

        let _ = event_tx.send(JobEvent::ViewerSearchComplete(job_id, matches));
        OpResult::Success(SuccessData::None)
    }

    /// Execute a pattern rename operation
    async fn execute_pattern_rename(
        &self,
        targets: &[Location],
        find: &str,
        replace: &str,
        use_regex: bool,
        case_sensitive: bool,
        spec: &JobSpec,
    ) -> OpResult {
        let total = targets.len();

        for (index, location) in targets.iter().enumerate() {
            // Check for cancellation
            if spec.cancel_token.is_cancelled() {
                return OpResult::Cancelled;
            }

            // Get the current filename
            let current_name = match self.get_filename(location) {
                Some(name) => name,
                None => {
                    return OpResult::Failed(format!(
                        "Could not extract filename from location: {}",
                        self.location_display(location)
                    ));
                }
            };

            // Apply the pattern to get the new name
            let new_name = crate::pattern_rename::apply_rename_pattern(
                &current_name,
                find,
                replace,
                use_regex,
                case_sensitive,
            );

            // Skip if the name hasn't changed
            if new_name == current_name {
                continue;
            }

            // Get the parent location and create the new location
            let new_location = match location.parent() {
                Some(parent) => parent.join(&new_name),
                None => {
                    return OpResult::Failed(format!(
                        "Could not determine parent directory for: {}",
                        self.location_display(location)
                    ));
                }
            };

            // Perform the rename
            match self
                .backend
                .rename_file(location, &new_location, &spec.cancel_token)
                .await
            {
                Ok(_) => {
                    // Report progress
                    let progress = (index + 1) as f64 / total as f64;
                    if let Err(e) = self
                        .event_sender
                        .send(JobEvent::Progress(spec.id, progress))
                    {
                        tracing::error!(
                            "Failed to send job progress event for {:?}: {}",
                            spec.id,
                            e
                        );
                    }
                }
                Err(e) => {
                    return OpResult::Failed(format!(
                        "Failed to rename {} to {}: {}",
                        current_name, new_name, e
                    ));
                }
            }
        }

        OpResult::Success(SuccessData::None)
    }

    async fn execute_compare_files(
        &self,
        left: &Location,
        right: &Location,
        spec: &JobSpec,
    ) -> OpResult {
        // Check for cancellation
        if spec.cancel_token.is_cancelled() {
            return OpResult::Cancelled;
        }

        // Read both files
        let left_contents = match self.read_file_as_string(left).await {
            Ok(contents) => contents,
            Err(e) => return OpResult::Failed(format!("Failed to read left file: {}", e)),
        };

        let right_contents = match self.read_file_as_string(right).await {
            Ok(contents) => contents,
            Err(e) => return OpResult::Failed(format!("Failed to read right file: {}", e)),
        };

        // Check for cancellation after reading files
        if spec.cancel_token.is_cancelled() {
            return OpResult::Cancelled;
        }

        // Split into lines
        let left_lines: Vec<String> = left_contents.lines().map(|s| s.to_string()).collect();
        let right_lines: Vec<String> = right_contents.lines().map(|s| s.to_string()).collect();

        // Perform simple line-by-line comparison
        let differences = self.compute_diff(&left_lines, &right_lines);

        let diff = crate::job::FileDiff {
            left_path: self.location_display(left),
            right_path: self.location_display(right),
            differences,
        };

        OpResult::Success(SuccessData::ComparisonResult(diff))
    }

    async fn execute_split_file(
        &self,
        source: &Location,
        dest_dir: &Location,
        chunk_size: u64,
        spec: &JobSpec,
    ) -> OpResult {
        // Check for cancellation
        if spec.cancel_token.is_cancelled() {
            return OpResult::Cancelled;
        }

        // Only support local files for now
        let (source_path, dest_path) = match (source, dest_dir) {
            (Location::Local(src), Location::Local(dst)) => (src, dst),
            _ => return OpResult::Failed("Split only supports local files".to_string()),
        };

        // Open source file
        let mut file = match tokio::fs::File::open(source_path).await {
            Ok(f) => f,
            Err(e) => return OpResult::Failed(format!("Failed to open source file: {}", e)),
        };

        // Get file size
        let metadata = match file.metadata().await {
            Ok(m) => m,
            Err(e) => return OpResult::Failed(format!("Failed to get file metadata: {}", e)),
        };
        let total_size = metadata.len();

        // Calculate number of chunks (for potential future use)
        let _num_chunks = total_size.div_ceil(chunk_size);

        // Get base filename
        let base_name = source_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("file");

        // Split the file
        use tokio::io::AsyncReadExt;
        let mut buffer = vec![0u8; chunk_size as usize];
        let mut chunk_index = 0;
        let mut bytes_read_total = 0u64;

        loop {
            // Check for cancellation
            if spec.cancel_token.is_cancelled() {
                return OpResult::Cancelled;
            }

            // Read chunk
            let bytes_read = match file.read(&mut buffer).await {
                Ok(0) => break, // EOF
                Ok(n) => n,
                Err(e) => return OpResult::Failed(format!("Failed to read from source: {}", e)),
            };

            // Write chunk to file
            let chunk_name = format!("{}.part{:03}", base_name, chunk_index);
            let chunk_path = dest_path.join(&chunk_name);

            match tokio::fs::write(&chunk_path, &buffer[..bytes_read]).await {
                Ok(_) => {}
                Err(e) => {
                    return OpResult::Failed(format!(
                        "Failed to write chunk {}: {}",
                        chunk_index, e
                    ))
                }
            }

            chunk_index += 1;
            bytes_read_total += bytes_read as u64;

            // Report progress
            let progress = bytes_read_total as f64 / total_size as f64;
            if let Err(e) = self
                .event_sender
                .send(JobEvent::Progress(spec.id, progress))
            {
                tracing::error!("Failed to send job progress event for {:?}: {}", spec.id, e);
            }
        }

        OpResult::Success(SuccessData::None)
    }

    async fn execute_join_files(
        &self,
        parts: &[Location],
        dest: &Location,
        spec: &JobSpec,
    ) -> OpResult {
        // Check for cancellation
        if spec.cancel_token.is_cancelled() {
            return OpResult::Cancelled;
        }

        // Only support local files for now
        let dest_path = match dest {
            Location::Local(path) => path,
            _ => return OpResult::Failed("Join only supports local files".to_string()),
        };

        // Create destination file
        let mut dest_file = match tokio::fs::File::create(dest_path).await {
            Ok(f) => f,
            Err(e) => return OpResult::Failed(format!("Failed to create destination file: {}", e)),
        };

        // Join all parts
        use tokio::io::AsyncWriteExt;
        let total_parts = parts.len();

        for (index, part) in parts.iter().enumerate() {
            // Check for cancellation
            if spec.cancel_token.is_cancelled() {
                return OpResult::Cancelled;
            }

            let part_path = match part {
                Location::Local(path) => path,
                _ => return OpResult::Failed("All parts must be local files".to_string()),
            };

            // Read part
            let contents = match tokio::fs::read(part_path).await {
                Ok(data) => data,
                Err(e) => return OpResult::Failed(format!("Failed to read part {}: {}", index, e)),
            };

            // Write to destination
            match dest_file.write_all(&contents).await {
                Ok(_) => {}
                Err(e) => {
                    return OpResult::Failed(format!("Failed to write part {}: {}", index, e))
                }
            }

            // Report progress
            let progress = (index + 1) as f64 / total_parts as f64;
            if let Err(e) = self
                .event_sender
                .send(JobEvent::Progress(spec.id, progress))
            {
                tracing::error!("Failed to send job progress event for {:?}: {}", spec.id, e);
            }
        }

        OpResult::Success(SuccessData::None)
    }

    // Helper methods for file comparison

    async fn read_file_as_string(&self, location: &Location) -> Result<String, String> {
        match location {
            Location::Local(path) => tokio::fs::read_to_string(path)
                .await
                .map_err(|e| e.to_string()),
            _ => Err("Only local files supported for comparison".to_string()),
        }
    }

    fn compute_diff(
        &self,
        left_lines: &[String],
        right_lines: &[String],
    ) -> Vec<crate::job::DiffChunk> {
        use crate::job::{DiffChunk, DiffType};

        let mut chunks = Vec::new();
        let mut left_idx = 0;
        let mut right_idx = 0;

        while left_idx < left_lines.len() || right_idx < right_lines.len() {
            // Find matching lines
            let mut equal_lines = Vec::new();
            while left_idx < left_lines.len()
                && right_idx < right_lines.len()
                && left_lines[left_idx] == right_lines[right_idx]
            {
                equal_lines.push(left_lines[left_idx].clone());
                left_idx += 1;
                right_idx += 1;
            }

            if !equal_lines.is_empty() {
                chunks.push(DiffChunk {
                    left_start: left_idx - equal_lines.len(),
                    left_lines: equal_lines.clone(),
                    right_start: right_idx - equal_lines.len(),
                    right_lines: equal_lines,
                    chunk_type: DiffType::Equal,
                });
            }

            // Find differences
            if left_idx < left_lines.len() && right_idx < right_lines.len() {
                // Both have lines - this is a modification
                let left_diff = vec![left_lines[left_idx].clone()];
                let right_diff = vec![right_lines[right_idx].clone()];
                left_idx += 1;
                right_idx += 1;

                chunks.push(DiffChunk {
                    left_start: left_idx - 1,
                    left_lines: left_diff,
                    right_start: right_idx - 1,
                    right_lines: right_diff,
                    chunk_type: DiffType::Modified,
                });
            } else if left_idx < left_lines.len() {
                // Only left has lines - deletion
                let deleted = vec![left_lines[left_idx].clone()];
                left_idx += 1;

                chunks.push(DiffChunk {
                    left_start: left_idx - 1,
                    left_lines: deleted,
                    right_start: right_idx,
                    right_lines: Vec::new(),
                    chunk_type: DiffType::Deleted,
                });
            } else if right_idx < right_lines.len() {
                // Only right has lines - addition
                let added = vec![right_lines[right_idx].clone()];
                right_idx += 1;

                chunks.push(DiffChunk {
                    left_start: left_idx,
                    left_lines: Vec::new(),
                    right_start: right_idx - 1,
                    right_lines: added,
                    chunk_type: DiffType::Added,
                });
            }
        }

        chunks
    }

    // Helper methods

    /// Get the filename from a location
    fn get_filename(&self, location: &Location) -> Option<String> {
        match location {
            Location::Local(path) => path
                .file_name()
                .and_then(|name| name.to_str())
                .map(|s| s.to_string()),
            Location::Ssh { path, .. } => path
                .file_name()
                .and_then(|name| name.to_str())
                .map(|s| s.to_string()),
            Location::Cloud { path, .. } => path
                .file_name()
                .and_then(|name| name.to_str())
                .map(|s| s.to_string()),
            Location::Archive { inner_path, .. } => inner_path
                .file_name()
                .and_then(|name| name.to_str())
                .map(|s| s.to_string()),
        }
    }

    /// Join a filename to a location
    fn join_location(&self, location: &Location, filename: &str) -> Location {
        match location {
            Location::Local(path) => Location::Local(path.join(filename)),
            Location::Ssh { host, port, path } => Location::Ssh {
                host: host.clone(),
                port: *port,
                path: path.join(filename),
            },
            Location::Cloud {
                provider,
                bucket,
                path,
            } => Location::Cloud {
                provider: provider.clone(),
                bucket: bucket.clone(),
                path: path.join(filename),
            },
            Location::Archive {
                archive_path,
                inner_path,
            } => Location::Archive {
                archive_path: archive_path.clone(),
                inner_path: inner_path.join(filename),
            },
        }
    }

    /// Get a display string for a location
    fn location_display(&self, location: &Location) -> String {
        match location {
            Location::Local(path) => path.display().to_string(),
            Location::Ssh { host, port, path } => {
                format!("ssh://{}:{}{}", host, port, path.display())
            }
            Location::Cloud {
                provider,
                bucket,
                path,
            } => {
                format!("{}://{}/{}", provider, bucket, path.display())
            }
            Location::Archive {
                archive_path,
                inner_path,
            } => {
                format!(
                    "{}#{}",
                    self.location_display(archive_path),
                    inner_path.display()
                )
            }
        }
    }

    /// Execute a countdown test job
    ///
    /// Counts down from start_value to 0, sleeping 1 second between each count.
    /// Sends progress updates every second.
    /// Supports cancellation via cancel_token.
    /// NOTE: JobEvent::Started is sent by execute() wrapper, not here
    async fn execute_countdown(
        &self,
        _duration_secs: u32,
        start_value: u32,
        spec: &JobSpec,
    ) -> OpResult {
        let job_id = spec.id;
        let total = start_value;

        tracing::debug!(
            "CountDownJob: Starting job_id={:?} start_value={}",
            job_id,
            start_value
        );

        // Countdown loop
        for remaining in (0..=start_value).rev() {
            // Check for cancellation
            if spec.cancel_token.is_cancelled() {
                tracing::debug!(
                    "CountDownJob: Cancelled at remaining={} job_id={:?}",
                    remaining,
                    job_id
                );
                return OpResult::Cancelled;
            }

            // Calculate progress (0.0 to 1.0)
            let progress = if total > 0 {
                (total - remaining) as f64 / total as f64
            } else {
                1.0
            };

            // Send progress update with message
            let progress_msg = format!("Countdown: {}/{} seconds", remaining, total);
            let detail_msg = format!("Countdown test job - {} of {} seconds", remaining, total);

            let _ = self.event_sender.send(JobEvent::ProgressWithDetail(
                job_id,
                progress,
                progress_msg,
                detail_msg,
            ));

            // Sleep for 1 second (unless cancelled)
            tokio::select! {
                _ = tokio::time::sleep(tokio::time::Duration::from_secs(1)) => {
                    // Continue to next iteration
                }
                _ = async {
                    // Check cancellation during sleep
                    loop {
                        tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;
                        if spec.cancel_token.is_cancelled() {
                            break;
                        }
                    }
                } => {
                    return OpResult::Cancelled;
                }
            }
        }

        OpResult::Success(SuccessData::None)
    }

    /// Collect jump-navigation candidates below `root` (see [`walk_jump_candidates`]).
    /// When the drive stops answering, what was found until then is the result.
    async fn execute_collect_jump_candidates(
        &self,
        root: &str,
        include_files: bool,
        max_results: usize,
        max_depth: usize,
        cancel: &CancellationToken,
    ) -> OpResult {
        let (found_tx, found_rx) = mpsc::unbounded_channel();
        let root = std::path::PathBuf::from(root);
        let shown = root.display().to_string();
        tokio::task::spawn_blocking(move || {
            walk_jump_candidates(root, include_files, max_results, max_depth, &found_tx)
        });
        match gather_jump_candidates(found_rx, self.backend.read_timeout(), cancel).await {
            Some((candidates, None)) => OpResult::Success(SuccessData::JumpCandidates(candidates)),
            Some((candidates, Some(timed_out))) => {
                tracing::warn!(
                    "Jump candidates below {shown} are incomplete ({} found): {timed_out}",
                    candidates.len()
                );
                OpResult::Success(SuccessData::JumpCandidates(candidates))
            }
            None => OpResult::Cancelled,
        }
    }
}

/// A path and whether it is a directory.
type JumpCandidate = (String, bool);

/// Receive a walk's candidates until it ends. `None`: cancelled. A walk that sends
/// nothing for `limit` is abandoned, and the reason comes with what it had found.
async fn gather_jump_candidates(
    mut found: mpsc::UnboundedReceiver<Option<JumpCandidate>>,
    limit: Option<std::time::Duration>,
    cancel: &CancellationToken,
) -> Option<(
    Vec<JumpCandidate>,
    Option<crate::backend::local_read_limit::Unanswered>,
)> {
    use crate::backend::local_read_limit::{bounded, Unanswered};

    let mut candidates = Vec::new();
    loop {
        match bounded(limit, cancel, found.recv()).await {
            Ok(Some(candidate)) => candidates.extend(candidate),
            Ok(None) => return Some((candidates, None)),
            Err(Unanswered::Cancelled) => return None,
            Err(timed_out) => return Some((candidates, Some(timed_out))),
        }
    }
}

/// Walk the filesystem for jump-navigation candidates, level by level, so that the
/// result cap never drops a shallow entry in favour of a deep one.
///
/// Blocking; runs on its own thread. Sends each candidate as it is found, and `None`
/// for progress without one. Stops when nobody receives any more.
fn walk_jump_candidates(
    root: std::path::PathBuf,
    include_files: bool,
    max_results: usize,
    max_depth: usize,
    found: &mpsc::UnboundedSender<Option<JumpCandidate>>,
) {
    const IGNORE: &[&str] = &[
        ".git",
        ".svn",
        ".hg",
        "node_modules",
        "target",
        "__pycache__",
        ".cache",
        ".tox",
        "venv",
        ".venv",
    ];

    let mut count = 0;
    let mut queue = std::collections::VecDeque::from([(root, 0)]);
    while let Some((dir, depth)) = queue.pop_front() {
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            if count >= max_results {
                return;
            }
            let path = entry.path();
            let ignored = IGNORE.iter().any(|ign| entry.file_name() == *ign);
            let is_dir = !ignored && path.is_dir();
            let candidate = (is_dir || (include_files && !ignored))
                .then(|| (path.to_string_lossy().into_owned(), is_dir));
            count += usize::from(candidate.is_some());
            if found.send(candidate).is_err() {
                return;
            }
            if is_dir && depth < max_depth {
                queue.push_back((path, depth + 1));
            }
        }
        if found.send(None).is_err() {
            return;
        }
    }
}

/// Read the leading bytes of a file and run magic-byte detection on them.
/// Runs entirely on the blocking thread pool (open + `SeekableFile::read_bytes`)
/// so the async worker thread never blocks on file I/O — same pattern as the
/// large-file read path in `execute_load_file_for_viewer`.
async fn detect_file_type_blocking(
    path: std::path::PathBuf,
) -> std::io::Result<(crate::magic::DetectedKind, Vec<u8>)> {
    const SNIFF_LEN: usize = 300;

    tokio::task::spawn_blocking(move || {
        let file = std::fs::File::open(&path)?;
        let size = file.metadata()?.len();
        let seekable = SeekableFile::new(file, size);
        let sample = seekable.read_bytes(0, SNIFF_LEN.min(size as usize))?;
        let kind = crate::magic::detect_kind(&sample);
        Ok((kind, sample))
    })
    .await
    .unwrap_or_else(|e| Err(std::io::Error::other(e.to_string())))
}

// ============================================================================
// Conflict Detection Helper Function
// ============================================================================

/// Detect file conflicts between source files and destination
///
/// Returns a list of file conflicts (directories are logged and skipped)
pub async fn detect_conflicts(
    sources: &[Location],
    dest: &Location,
    backend: &dyn FilesystemBackend,
    job_id: crate::job::JobId,
    tab_id: usize,
) -> Result<Vec<crate::model::conflict::ConflictPair>, String> {
    use chrono::Local;

    debug!(
        "detect_conflicts: Checking {} sources against dest {:?}",
        sources.len(),
        dest
    );
    let mut conflicts = Vec::new();

    for source in sources {
        // Calculate destination path
        let dest_location = calculate_destination_path(source, dest);
        debug!(
            "detect_conflicts: Source {:?} -> Dest {:?}",
            source, dest_location
        );

        // Check if destination exists
        match backend.get_entry(&dest_location).await {
            Ok(dest_entry) => {
                debug!("detect_conflicts: Destination exists: {:?}", dest_location);
                // Source entry for comparison
                let source_entry = match backend.get_entry(source).await {
                    Ok(entry) => entry,
                    Err(e) => {
                        debug!(
                            "detect_conflicts: Failed to read source {:?}: {}",
                            source, e
                        );
                        continue; // Skip if can't read source
                    }
                };

                let conflict = crate::model::conflict::ConflictPair {
                    source: source_entry.clone(),
                    dest: dest_entry,
                    source_path: source.clone(),
                    dest_path: dest_location.clone(),
                    is_directory: source_entry.is_dir,
                };

                if conflict.is_directory {
                    // Log directory conflict to task pane and skip
                    let timestamp = Local::now().format("[%H:%M:%S]");
                    let _log_msg = format!(
                        "{} [Job {}] [Tab {}] Copy: \"{}\" conflicts. Skipping",
                        timestamp,
                        &job_id.0.to_string()[..8],
                        tab_id + 1,
                        dest_location.display_path()
                    );
                    // Note: This log needs to be passed back via StateUpdateResult
                    // For now, we just skip directories
                } else {
                    debug!(
                        "detect_conflicts: Adding file conflict for {:?}",
                        dest_location
                    );
                    conflicts.push(conflict);
                }
            }
            Err(e) => {
                debug!(
                    "detect_conflicts: Destination does not exist: {:?} ({})",
                    dest_location, e
                );
                // No conflict - destination doesn't exist
            }
        }
    }

    debug!("detect_conflicts: Found {} conflicts", conflicts.len());
    Ok(conflicts)
}

/// Helper function to calculate destination path for a source file
fn calculate_destination_path(source: &Location, dest: &Location) -> Location {
    match (source, dest) {
        (Location::Local(src_path), Location::Local(dest_path)) => {
            if dest_path.is_dir() {
                // Destination is a directory, append source filename
                if let Some(filename) = src_path.file_name() {
                    Location::Local(dest_path.join(filename))
                } else {
                    dest.clone()
                }
            } else {
                // Destination is a file, use as-is
                dest.clone()
            }
        }
        _ => dest.clone(), // For non-local locations, use dest as-is
    }
}

/// Mount points for keying polled paths by drive (Phase 7.5 D10a). Empty where there is
/// no mount table to read (Windows keys paths by letter or share instead), which keys
/// everything as `/`.
async fn load_mount_table() -> Vec<std::path::PathBuf> {
    #[cfg(target_os = "linux")]
    {
        match tokio::fs::read_to_string("/proc/self/mounts").await {
            Ok(text) => crate::model::polling::parse_proc_mounts(&text),
            Err(e) => {
                tracing::warn!("[Poll] cannot read /proc/self/mounts: {e}");
                Vec::new()
            }
        }
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        match tokio::process::Command::new("mount").output().await {
            Ok(output) => {
                crate::model::polling::parse_mount_output(&String::from_utf8_lossy(&output.stdout))
            }
            Err(e) => {
                tracing::warn!("[Poll] cannot run mount: {e}");
                Vec::new()
            }
        }
    }
    #[cfg(not(unix))]
    {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cmd_quote_arg_wraps_fullwidth_space_and_metachars() {
        assert_eq!(
            cmd_quote_arg("C:\\d\\a\u{3000}b.txt"),
            "\"C:\\d\\a\u{3000}b.txt\""
        );
        assert_eq!(cmd_quote_arg("a b.txt"), "\"a b.txt\"");
        assert_eq!(cmd_quote_arg("a&b.txt"), "\"a&b.txt\"");
        assert_eq!(cmd_quote_arg(""), "\"\"");
        assert_eq!(cmd_quote_arg("/D"), "/D");
        assert_eq!(cmd_quote_arg("plain.txt"), "plain.txt");
        assert_eq!(cmd_quote_arg("\"already\""), "\"already\"");
    }

    use crate::backend::LocalFilesystemBackend;
    use crate::backend::MockArchiveHandler;
    use crate::job::{JobKind, JobSpec};
    use tempfile::TempDir;

    /// A cap too small for the whole tree must be spent level by level: depth first
    /// would fill it from one branch and lose the other branch's shallow entries.
    #[tokio::test]
    async fn jump_candidates_are_collected_breadth_first() {
        let temp_dir = TempDir::new().unwrap();
        let root = temp_dir.path();
        for branch in ["a", "b"] {
            for leaf in ["1", "2", "3"] {
                std::fs::create_dir_all(root.join(branch).join("child").join(leaf)).unwrap();
            }
        }
        let (event_tx, _event_rx) = mpsc::unbounded_channel();
        let executor = JobExecutor::new(
            Arc::new(LocalFilesystemBackend::new()),
            Arc::new(MockArchiveHandler),
            event_tx,
        );

        let result = executor
            .execute_collect_jump_candidates(
                &root.to_string_lossy(),
                false,
                4,
                3,
                &CancellationToken::new(),
            )
            .await;

        let OpResult::Success(SuccessData::JumpCandidates(found)) = result else {
            panic!("expected candidates, got {result:?}");
        };
        let found: std::collections::HashSet<String> = found.into_iter().map(|(p, _)| p).collect();
        let expected: std::collections::HashSet<String> = [
            root.join("a"),
            root.join("b"),
            root.join("a").join("child"),
            root.join("b").join("child"),
        ]
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
        assert_eq!(found, expected);
    }

    #[tokio::test]
    async fn a_silent_walk_gives_what_it_found_so_far() {
        let (tx, rx) = mpsc::unbounded_channel();
        tx.send(Some(("/a".to_string(), true))).unwrap();
        tx.send(None).unwrap();

        // `tx` stays open: the drive never answers again.
        let limit = Some(std::time::Duration::from_millis(50));
        let (found, stopped) = gather_jump_candidates(rx, limit, &CancellationToken::new())
            .await
            .expect("not cancelled");

        assert_eq!(found, [("/a".to_string(), true)]);
        assert!(stopped.expect("timed out").to_string().contains("50 ms"));
        assert!(tx.send(None).is_err(), "the walk is told to stop");
    }

    #[tokio::test]
    async fn cancelling_releases_a_silent_walk() {
        let (_tx, rx) = mpsc::unbounded_channel();
        let cancel = CancellationToken::new();
        cancel.cancel();
        assert!(gather_jump_candidates(rx, None, &cancel).await.is_none());
    }

    #[tokio::test]
    async fn test_execute_read_directory() {
        let temp_dir = TempDir::new().unwrap();
        let backend = Arc::new(LocalFilesystemBackend::new());
        let archive_handler = Arc::new(MockArchiveHandler);
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();

        let executor = JobExecutor::new(backend, archive_handler, event_tx);

        let spec = JobSpec::new(JobKind::ReadDirectory {
            location: Location::Local(temp_dir.path().to_path_buf()),
        });

        executor.execute(spec).await;

        // Should receive a started event first
        let event = event_rx.recv().await;
        assert!(matches!(event, Some(JobEvent::Started(_))));

        // Then a completed event
        let event = event_rx.recv().await;
        assert!(matches!(
            event,
            Some(JobEvent::Completed(_, SuccessData::DirectoryRead(_)))
        ));
    }

    /// Phase 7.5 D10a: the mount table keys polled paths by drive on Linux.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn load_mount_table_lists_the_root_mount_on_linux() {
        let backend = Arc::new(LocalFilesystemBackend::new());
        let archive_handler = Arc::new(MockArchiveHandler);
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();
        let executor = JobExecutor::new(backend, archive_handler, event_tx);

        executor
            .execute(JobSpec::new(JobKind::LoadMountTable))
            .await;

        let _started = event_rx.recv().await;
        match event_rx.recv().await {
            Some(JobEvent::Completed(_, SuccessData::MountTable(mounts))) => {
                assert!(
                    mounts.contains(&std::path::PathBuf::from("/")),
                    "{mounts:?}"
                );
            }
            other => panic!("expected a mount table, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn load_image_preview_of_an_archive_entry_is_a_rejected_preview_not_a_failed_job() {
        let backend = Arc::new(LocalFilesystemBackend::new());
        let archive_handler = Arc::new(MockArchiveHandler);
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();
        let executor = JobExecutor::new(backend, archive_handler, event_tx);
        let location = Location::Archive {
            archive_path: Box::new(Location::Local(std::path::PathBuf::from("/t/a.zip"))),
            inner_path: std::path::PathBuf::from("pic.png"),
        };

        executor
            .execute(JobSpec::new(JobKind::LoadImagePreview {
                location,
                cache_dir: None,
                hw_accel: None,
            }))
            .await;

        let _started = event_rx.recv().await;
        match event_rx.recv().await {
            Some(JobEvent::Completed(_, SuccessData::ImagePreview(Err(f)))) => {
                assert_eq!(f.kind, crate::media_preview::FailureKind::FileRejected)
            }
            other => panic!("expected a rejected preview, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn test_execute_mkdir() {
        let temp_dir = TempDir::new().unwrap();
        let backend = Arc::new(LocalFilesystemBackend::new());
        let archive_handler = Arc::new(MockArchiveHandler);
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();

        let executor = JobExecutor::new(backend, archive_handler, event_tx);

        let new_dir = temp_dir.path().join("test_dir");
        let spec = JobSpec::new(JobKind::Mkdir {
            location: Location::Local(new_dir.clone()),
        });

        executor.execute(spec).await;

        // Should receive a started event first
        let event = event_rx.recv().await;
        assert!(matches!(event, Some(JobEvent::Started(_))));

        // Then a completed event
        let event = event_rx.recv().await;
        match event {
            Some(JobEvent::Completed(_, SuccessData::OperationRecords(records))) => {
                assert_eq!(records.len(), 1);
                assert!(records[0].succeeded);
                let dir_location = Location::Local(new_dir.clone());
                assert_eq!(
                    records[0].undo,
                    crate::model::UndoAvailability::Available(
                        crate::model::ReversalAction::Delete {
                            target: dir_location.clone(),
                            recreate: Some(Box::new(crate::model::ReversalAction::Mkdir {
                                location: dir_location,
                            })),
                        }
                    )
                );
            }
            other => panic!("Expected OperationRecords success, got {other:?}"),
        }

        // Directory should exist
        assert!(new_dir.exists());
    }

    #[tokio::test]
    async fn test_execute_create_file() {
        let temp_dir = TempDir::new().unwrap();
        let backend = Arc::new(LocalFilesystemBackend::new());
        let archive_handler = Arc::new(MockArchiveHandler);
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();

        let executor = JobExecutor::new(backend, archive_handler, event_tx);

        let new_file = temp_dir.path().join("test_file.txt");
        let spec = JobSpec::new(JobKind::CreateFile {
            location: Location::Local(new_file.clone()),
        });

        executor.execute(spec).await;

        // Should receive a started event first
        let event = event_rx.recv().await;
        assert!(matches!(event, Some(JobEvent::Started(_))));

        // Then a completed event
        let event = event_rx.recv().await;
        match event {
            Some(JobEvent::Completed(_, SuccessData::OperationRecords(records))) => {
                assert_eq!(records.len(), 1);
                assert!(records[0].succeeded);
                let file_location = Location::Local(new_file.clone());
                assert_eq!(
                    records[0].undo,
                    crate::model::UndoAvailability::Available(
                        crate::model::ReversalAction::Delete {
                            target: file_location.clone(),
                            recreate: Some(Box::new(crate::model::ReversalAction::CreateFile {
                                location: file_location,
                            })),
                        }
                    )
                );
            }
            other => panic!("Expected OperationRecords success, got {other:?}"),
        }

        // File should exist
        assert!(new_file.exists());
        assert!(new_file.is_file());
    }

    #[tokio::test]
    async fn test_execute_change_attributes() {
        let temp_dir = TempDir::new().unwrap();
        let backend = Arc::new(LocalFilesystemBackend::new());
        let archive_handler = Arc::new(MockArchiveHandler);
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();

        let executor = JobExecutor::new(backend, archive_handler, event_tx);

        let file1 = temp_dir.path().join("a.txt");
        let file2 = temp_dir.path().join("b.txt");
        tokio::fs::write(&file1, b"x").await.unwrap();
        tokio::fs::write(&file2, b"y").await.unwrap();

        let spec = JobSpec::new(JobKind::ChangeAttributes {
            targets: vec![
                Location::Local(file1.clone()),
                Location::Local(file2.clone()),
            ],
            attrs: crate::model::AttributeChange {
                #[cfg(windows)]
                readonly: None,
                #[cfg(windows)]
                hidden: Some(true),
                #[cfg(windows)]
                system: None,
                #[cfg(windows)]
                archive: None,
                #[cfg(unix)]
                mode: None,
            },
        });

        executor.execute(spec).await;

        let event = event_rx.recv().await;
        assert!(matches!(event, Some(JobEvent::Started(_))));

        let event = event_rx.recv().await;
        match event {
            Some(JobEvent::Completed(_, SuccessData::AttributesChanged(outcomes))) => {
                assert_eq!(outcomes.len(), 2);
                assert!(outcomes.iter().all(|o| o.result.is_ok()));
            }
            other => panic!("Expected AttributesChanged success, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn test_execute_change_timestamps() {
        let temp_dir = TempDir::new().unwrap();
        let backend = Arc::new(LocalFilesystemBackend::new());
        let archive_handler = Arc::new(MockArchiveHandler);
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();

        let executor = JobExecutor::new(backend, archive_handler, event_tx);

        let file1 = temp_dir.path().join("a.txt");
        tokio::fs::write(&file1, b"x").await.unwrap();

        let new_modified =
            std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
        let spec = JobSpec::new(JobKind::ChangeTimestamps {
            targets: vec![Location::Local(file1.clone())],
            times: crate::model::TimestampChange {
                modified: Some(new_modified),
                accessed: None,
                #[cfg(windows)]
                created: None,
            },
        });

        executor.execute(spec).await;

        let event = event_rx.recv().await;
        assert!(matches!(event, Some(JobEvent::Started(_))));

        let event = event_rx.recv().await;
        match event {
            Some(JobEvent::Completed(_, SuccessData::TimestampsChanged(outcomes))) => {
                assert_eq!(outcomes.len(), 1);
                assert!(outcomes[0].result.is_ok());
            }
            other => panic!("Expected TimestampsChanged success, got {other:?}"),
        }

        let modified_after = tokio::fs::metadata(&file1)
            .await
            .unwrap()
            .modified()
            .unwrap();
        assert_eq!(modified_after, new_modified);
    }

    #[tokio::test]
    async fn test_execute_create_link() {
        let temp_dir = TempDir::new().unwrap();
        let backend = Arc::new(LocalFilesystemBackend::new());
        let archive_handler = Arc::new(MockArchiveHandler);
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();

        let executor = JobExecutor::new(backend, archive_handler, event_tx);

        let target = temp_dir.path().join("target.txt");
        let link = temp_dir.path().join("link.txt");
        tokio::fs::write(&target, b"content").await.unwrap();

        let spec = JobSpec::new(JobKind::CreateLink {
            target: Location::Local(target.clone()),
            link_path: Location::Local(link.clone()),
            kind: crate::model::LinkCreateKind::Hardlink,
        });

        executor.execute(spec).await;

        let event = event_rx.recv().await;
        assert!(matches!(event, Some(JobEvent::Started(_))));

        let event = event_rx.recv().await;
        match event {
            Some(JobEvent::Completed(_, SuccessData::OperationRecords(records))) => {
                assert_eq!(records.len(), 1);
                assert!(records[0].succeeded);
                let target_location = Location::Local(target.clone());
                let link_location = Location::Local(link.clone());
                assert_eq!(records[0].source, Some(target_location.clone()));
                assert_eq!(records[0].destination, Some(link_location.clone()));
                assert_eq!(
                    records[0].undo,
                    crate::model::UndoAvailability::Available(
                        crate::model::ReversalAction::Delete {
                            target: link_location.clone(),
                            recreate: Some(Box::new(crate::model::ReversalAction::CreateLink {
                                target: target_location,
                                link_path: link_location,
                                kind: crate::model::LinkCreateKind::Hardlink,
                            })),
                        }
                    )
                );
            }
            other => panic!("Expected OperationRecords success, got {other:?}"),
        }

        assert!(link.exists());
    }

    #[tokio::test]
    async fn test_execute_create_archive() {
        let temp_dir = TempDir::new().unwrap();
        let backend = Arc::new(LocalFilesystemBackend::new());
        let archive_handler = Arc::new(MockArchiveHandler);
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();

        let executor = JobExecutor::new(backend, archive_handler, event_tx);

        let file1 = temp_dir.path().join("a.txt");
        let file2 = temp_dir.path().join("b.txt");
        tokio::fs::write(&file1, b"x").await.unwrap();
        tokio::fs::write(&file2, b"y").await.unwrap();
        let archive = temp_dir.path().join("archive.zip");

        let sources = vec![
            Location::Local(file1.clone()),
            Location::Local(file2.clone()),
        ];
        let dest = Location::Local(archive.clone());

        let spec = JobSpec::new(JobKind::CreateArchive {
            sources: sources.clone(),
            dest: dest.clone(),
            original_size: 0,
        });

        executor.execute(spec).await;

        let event = event_rx.recv().await;
        assert!(matches!(event, Some(JobEvent::Started(_))));

        let event = event_rx.recv().await;
        match event {
            Some(JobEvent::Completed(_, SuccessData::OperationRecords(records))) => {
                assert_eq!(records.len(), 1);
                assert!(records[0].succeeded);
                assert_eq!(records[0].source, None);
                assert_eq!(records[0].destination, Some(dest.clone()));
                assert_eq!(
                    records[0].undo,
                    crate::model::UndoAvailability::Available(
                        crate::model::ReversalAction::Delete {
                            target: dest.clone(),
                            recreate: Some(Box::new(crate::model::ReversalAction::CreateArchive {
                                sources: sources.clone(),
                                dest: dest.clone(),
                            })),
                        }
                    )
                );
            }
            other => panic!("Expected OperationRecords success, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn test_execute_spawn_process_succeeds_with_suppressed_stdio() {
        let backend = Arc::new(LocalFilesystemBackend::new());
        let archive_handler = Arc::new(MockArchiveHandler);
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();
        let executor = JobExecutor::new(backend, archive_handler, event_tx);

        // Mirrors what `system_open_job`/`editor_job` actually spawn on Windows: a
        // transient `cmd.exe` that may print startup noise (e.g. a user's Clink AutoRun
        // hook failing to inject) if its stdio is inherited from us — `echo` stands in
        // for that noise here. The job must still complete successfully with stdio
        // redirected away from our own console.
        #[cfg(target_os = "windows")]
        let (program, args) = (
            "cmd".to_string(),
            vec![
                "/c".to_string(),
                "echo".to_string(),
                "should not reach our screen".to_string(),
            ],
        );
        #[cfg(not(target_os = "windows"))]
        let (program, args) = (
            "echo".to_string(),
            vec!["should not reach our screen".to_string()],
        );

        let spec = JobSpec::new(JobKind::SpawnProcess {
            program,
            args,
            wait: true,
        });

        executor.execute(spec).await;

        let event = event_rx.recv().await;
        assert!(matches!(event, Some(JobEvent::Started(_))));
        let event = event_rx.recv().await;
        assert!(matches!(
            event,
            Some(JobEvent::Completed(_, SuccessData::None))
        ));
    }

    #[tokio::test]
    async fn test_execute_copy() {
        let temp_dir = TempDir::new().unwrap();
        let backend = Arc::new(LocalFilesystemBackend::new());
        let archive_handler = Arc::new(MockArchiveHandler);
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();

        let executor = JobExecutor::new(backend, archive_handler, event_tx);

        // Create a source file
        let source_file = temp_dir.path().join("source.txt");
        tokio::fs::write(&source_file, b"test content")
            .await
            .unwrap();

        let dest_dir = temp_dir.path().join("dest");
        tokio::fs::create_dir(&dest_dir).await.unwrap();

        let spec = JobSpec::new(JobKind::Copy {
            sources: vec![Location::Local(source_file.clone())],
            dest: Location::Local(dest_dir.clone()),
        });

        executor.execute(spec).await;

        // Should receive started, progress, and completed events
        let mut received_started = false;
        let mut received_completed = false;

        while let Ok(event) = event_rx.try_recv() {
            match event {
                JobEvent::Started(_) => received_started = true,
                JobEvent::Completed(_, _) => received_completed = true,
                _ => {}
            }
        }

        assert!(received_started);
        assert!(received_completed);

        // Destination file should exist
        let dest_file = dest_dir.join("source.txt");
        assert!(dest_file.exists());
    }

    #[tokio::test]
    async fn test_execute_copy_produces_operation_records() {
        let temp_dir = TempDir::new().unwrap();
        let backend = Arc::new(LocalFilesystemBackend::new());
        let archive_handler = Arc::new(MockArchiveHandler);
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();
        let executor = JobExecutor::new(backend, archive_handler, event_tx);

        let src = temp_dir.path().join("a.txt");
        tokio::fs::write(&src, b"x").await.unwrap();
        let dest_dir = temp_dir.path().join("dest");
        tokio::fs::create_dir(&dest_dir).await.unwrap();

        let spec = JobSpec::new(JobKind::Copy {
            sources: vec![Location::Local(src.clone())],
            dest: Location::Local(dest_dir.clone()),
        });

        executor.execute(spec).await;

        // execute_copy sends Started, per-file Progress, then Completed —
        // skip everything but the terminal event.
        let event = loop {
            match event_rx.recv().await {
                Some(JobEvent::Started(_)) | Some(JobEvent::Progress(_, _)) => continue,
                other => break other,
            }
        };
        match event {
            Some(JobEvent::Completed(_, SuccessData::OperationRecords(records))) => {
                assert_eq!(records.len(), 1);
                assert!(records[0].succeeded);
                assert!(matches!(
                    records[0].undo,
                    crate::model::UndoAvailability::Available(
                        crate::model::ReversalAction::Delete { .. }
                    )
                ));
            }
            other => panic!("Expected OperationRecords success, got {other:?}"),
        }
        assert!(dest_dir.join("a.txt").exists());
    }

    #[tokio::test]
    async fn test_execute_copy_records_per_file_failure_without_aborting_batch() {
        let temp_dir = TempDir::new().unwrap();
        let backend = Arc::new(LocalFilesystemBackend::new());
        let archive_handler = Arc::new(MockArchiveHandler);
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();
        let executor = JobExecutor::new(backend, archive_handler, event_tx);

        let ok_src = temp_dir.path().join("ok.txt");
        tokio::fs::write(&ok_src, b"x").await.unwrap();
        let missing_src = temp_dir.path().join("missing.txt"); // never created
        let dest_dir = temp_dir.path().join("dest");
        tokio::fs::create_dir(&dest_dir).await.unwrap();

        let spec = JobSpec::new(JobKind::Copy {
            sources: vec![
                Location::Local(missing_src),
                Location::Local(ok_src.clone()),
            ],
            dest: Location::Local(dest_dir.clone()),
        });

        executor.execute(spec).await;

        // execute_copy sends Started, per-file Progress, then Completed —
        // skip everything but the terminal event.
        let event = loop {
            match event_rx.recv().await {
                Some(JobEvent::Started(_)) | Some(JobEvent::Progress(_, _)) => continue,
                other => break other,
            }
        };
        match event {
            Some(JobEvent::Completed(_, SuccessData::OperationRecords(records))) => {
                assert_eq!(records.len(), 2);
                assert!(!records[0].succeeded);
                assert!(matches!(
                    records[0].undo,
                    crate::model::UndoAvailability::NotApplicable
                ));
                assert!(records[1].succeeded);
            }
            other => panic!("Expected OperationRecords success, got {other:?}"),
        }
        // The second (valid) source still got copied despite the first failing.
        assert!(dest_dir.join("ok.txt").exists());
    }

    #[tokio::test]
    async fn test_execute_move_produces_operation_records() {
        let temp_dir = TempDir::new().unwrap();
        let backend = Arc::new(LocalFilesystemBackend::new());
        let archive_handler = Arc::new(MockArchiveHandler);
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();
        let executor = JobExecutor::new(backend, archive_handler, event_tx);

        let src = temp_dir.path().join("a.txt");
        tokio::fs::write(&src, b"x").await.unwrap();
        let dest_dir = temp_dir.path().join("dest");
        tokio::fs::create_dir(&dest_dir).await.unwrap();

        let spec = JobSpec::new(JobKind::Move {
            sources: vec![Location::Local(src.clone())],
            dest: Location::Local(dest_dir.clone()),
        });

        executor.execute(spec).await;

        // execute_move sends Started, per-file Progress, then Completed —
        // skip everything but the terminal event.
        let event = loop {
            match event_rx.recv().await {
                Some(JobEvent::Started(_)) | Some(JobEvent::Progress(_, _)) => continue,
                other => break other,
            }
        };
        match event {
            Some(JobEvent::Completed(_, SuccessData::OperationRecords(records))) => {
                assert_eq!(records.len(), 1);
                assert!(records[0].succeeded);
                let dest_location = Location::Local(dest_dir.join("a.txt"));
                let source_location = Location::Local(src.clone());
                assert_eq!(
                    records[0].undo,
                    crate::model::UndoAvailability::Available(crate::model::ReversalAction::Move {
                        from: dest_location,
                        to: source_location,
                    })
                );
            }
            other => panic!("Expected OperationRecords success, got {other:?}"),
        }
        assert!(!src.exists());
        assert!(dest_dir.join("a.txt").exists());
    }

    #[tokio::test]
    async fn test_execute_move_records_per_file_failure_without_aborting_batch() {
        let temp_dir = TempDir::new().unwrap();
        let backend = Arc::new(LocalFilesystemBackend::new());
        let archive_handler = Arc::new(MockArchiveHandler);
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();
        let executor = JobExecutor::new(backend, archive_handler, event_tx);

        let ok_src = temp_dir.path().join("ok.txt");
        tokio::fs::write(&ok_src, b"x").await.unwrap();
        let missing_src = temp_dir.path().join("missing.txt"); // never created
        let dest_dir = temp_dir.path().join("dest");
        tokio::fs::create_dir(&dest_dir).await.unwrap();

        let spec = JobSpec::new(JobKind::Move {
            sources: vec![
                Location::Local(missing_src),
                Location::Local(ok_src.clone()),
            ],
            dest: Location::Local(dest_dir.clone()),
        });

        executor.execute(spec).await;

        // execute_move sends Started, per-file Progress, then Completed —
        // skip everything but the terminal event.
        let event = loop {
            match event_rx.recv().await {
                Some(JobEvent::Started(_)) | Some(JobEvent::Progress(_, _)) => continue,
                other => break other,
            }
        };
        match event {
            Some(JobEvent::Completed(_, SuccessData::OperationRecords(records))) => {
                assert_eq!(records.len(), 2);
                assert!(!records[0].succeeded);
                assert!(matches!(
                    records[0].undo,
                    crate::model::UndoAvailability::NotApplicable
                ));
                assert!(records[1].succeeded);
            }
            other => panic!("Expected OperationRecords success, got {other:?}"),
        }
        // The second (valid) source still got moved despite the first failing.
        assert!(!ok_src.exists());
        assert!(dest_dir.join("ok.txt").exists());
    }

    #[tokio::test]
    async fn test_execute_rename_produces_operation_record() {
        let temp_dir = TempDir::new().unwrap();
        let backend = Arc::new(LocalFilesystemBackend::new());
        let archive_handler = Arc::new(MockArchiveHandler);
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();
        let executor = JobExecutor::new(backend, archive_handler, event_tx);

        let from = temp_dir.path().join("a.txt");
        tokio::fs::write(&from, b"x").await.unwrap();
        let to = temp_dir.path().join("b.txt");

        let spec = JobSpec::new(JobKind::Rename {
            from: Location::Local(from.clone()),
            to: Location::Local(to.clone()),
        });

        executor.execute(spec).await;

        let _started = event_rx.recv().await;
        let event = event_rx.recv().await;
        match event {
            Some(JobEvent::Completed(_, SuccessData::OperationRecords(records))) => {
                assert_eq!(records.len(), 1);
                assert!(records[0].succeeded);
                let from_location = Location::Local(from.clone());
                let to_location = Location::Local(to.clone());
                assert_eq!(
                    records[0].undo,
                    crate::model::UndoAvailability::Available(
                        crate::model::ReversalAction::Rename {
                            from: to_location,
                            to: from_location,
                        }
                    )
                );
            }
            other => panic!("Expected OperationRecords success, got {other:?}"),
        }
        assert!(!from.exists());
        assert!(to.exists());
    }

    #[tokio::test]
    async fn test_execute_rename_failure_is_not_undoable() {
        let temp_dir = TempDir::new().unwrap();
        let backend = Arc::new(LocalFilesystemBackend::new());
        let archive_handler = Arc::new(MockArchiveHandler);
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();
        let executor = JobExecutor::new(backend, archive_handler, event_tx);

        let from = temp_dir.path().join("missing.txt"); // never created
        let to = temp_dir.path().join("b.txt");

        let spec = JobSpec::new(JobKind::Rename {
            from: Location::Local(from.clone()),
            to: Location::Local(to.clone()),
        });

        executor.execute(spec).await;

        let _started = event_rx.recv().await;
        let event = event_rx.recv().await;
        match event {
            Some(JobEvent::Completed(_, SuccessData::OperationRecords(records))) => {
                assert_eq!(records.len(), 1);
                assert!(!records[0].succeeded);
                assert!(matches!(
                    records[0].undo,
                    crate::model::UndoAvailability::NotApplicable
                ));
            }
            other => panic!("Expected OperationRecords success, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn test_execute_delete_records_are_never_undoable() {
        let temp_dir = TempDir::new().unwrap();
        let backend = Arc::new(LocalFilesystemBackend::new());
        let archive_handler = Arc::new(MockArchiveHandler);
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();
        let executor = JobExecutor::new(backend, archive_handler, event_tx);

        let file = temp_dir.path().join("a.txt");
        tokio::fs::write(&file, b"x").await.unwrap();

        let spec = JobSpec::new(JobKind::Delete {
            targets: vec![Location::Local(file.clone())],
        });

        executor.execute(spec).await;

        // execute_delete sends Started, per-file Progress, then Completed —
        // skip everything but the terminal event (same pattern as the Copy
        // test above).
        let event = loop {
            match event_rx.recv().await {
                Some(JobEvent::Started(_)) | Some(JobEvent::Progress(_, _)) => continue,
                other => break other,
            }
        };
        match event {
            Some(JobEvent::Completed(_, SuccessData::OperationRecords(records))) => {
                assert_eq!(records.len(), 1);
                assert!(records[0].succeeded);
                assert!(matches!(
                    records[0].undo,
                    crate::model::UndoAvailability::NotApplicable
                ));
            }
            other => panic!("Expected OperationRecords success, got {other:?}"),
        }
        assert!(!file.exists());
    }

    #[tokio::test]
    async fn test_cancellation() {
        let temp_dir = TempDir::new().unwrap();
        let backend = Arc::new(LocalFilesystemBackend::new());
        let archive_handler = Arc::new(MockArchiveHandler);
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();

        let executor = JobExecutor::new(backend, archive_handler, event_tx);

        let spec = JobSpec::new(JobKind::ReadDirectory {
            location: Location::Local(temp_dir.path().to_path_buf()),
        });

        // Cancel the job before execution
        spec.cancel_token.cancel();

        executor.execute(spec).await;

        // Should receive a started event first
        let event = event_rx.recv().await;
        assert!(matches!(event, Some(JobEvent::Started(_))));

        // Then a cancelled event
        let event = event_rx.recv().await;
        assert!(matches!(event, Some(JobEvent::Cancelled(_))));
    }

    // ── DetectFileType / DetectFileTypesBatch (Phase 7.3) ──────────────────────

    #[tokio::test]
    async fn test_execute_detect_file_type_png_signature() {
        let temp_dir = TempDir::new().unwrap();
        let backend = Arc::new(LocalFilesystemBackend::new());
        let archive_handler = Arc::new(MockArchiveHandler);
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();
        let executor = JobExecutor::new(backend, archive_handler, event_tx);

        let png_path = temp_dir.path().join("picture.dat");
        let mut bytes = vec![0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];
        bytes.extend_from_slice(&[0u8; 32]); // trailing filler, irrelevant to detection
        tokio::fs::write(&png_path, &bytes).await.unwrap();

        let spec = JobSpec::new(JobKind::DetectFileType {
            path: png_path,
            purpose: crate::job::DetectFileTypePurpose::FileInfoDisplay,
        });

        executor.execute(spec).await;

        let event = event_rx.recv().await;
        assert!(matches!(event, Some(JobEvent::Started(_))));
        let event = event_rx.recv().await;
        let Some(JobEvent::Completed(_, SuccessData::FileTypeDetected { kind, header_bytes })) =
            event
        else {
            panic!("expected FileTypeDetected, got {:?}", event);
        };
        assert_eq!(kind, crate::magic::DetectedKind::Png);
        assert_eq!(
            &header_bytes[..8],
            &[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]
        );
    }

    #[tokio::test]
    async fn test_execute_detect_file_type_plain_text_is_unknown() {
        let temp_dir = TempDir::new().unwrap();
        let backend = Arc::new(LocalFilesystemBackend::new());
        let archive_handler = Arc::new(MockArchiveHandler);
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();
        let executor = JobExecutor::new(backend, archive_handler, event_tx);

        let text_path = temp_dir.path().join("notes.txt");
        tokio::fs::write(&text_path, b"just some plain text, nothing magic here\n")
            .await
            .unwrap();

        let spec = JobSpec::new(JobKind::DetectFileType {
            path: text_path.clone(),
            purpose: crate::job::DetectFileTypePurpose::FallbackOpen {
                location: crate::model::Location::Local(text_path),
            },
        });

        executor.execute(spec).await;

        let event = event_rx.recv().await;
        assert!(matches!(event, Some(JobEvent::Started(_))));
        let event = event_rx.recv().await;
        assert!(matches!(
            event,
            Some(JobEvent::Completed(
                _,
                SuccessData::FileTypeDetected {
                    kind: crate::magic::DetectedKind::Unknown,
                    ..
                }
            ))
        ));
    }

    #[tokio::test]
    async fn test_execute_detect_file_type_reports_failure_for_missing_file() {
        let temp_dir = TempDir::new().unwrap();
        let backend = Arc::new(LocalFilesystemBackend::new());
        let archive_handler = Arc::new(MockArchiveHandler);
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();
        let executor = JobExecutor::new(backend, archive_handler, event_tx);

        let missing_path = temp_dir.path().join("does_not_exist.bin");

        let spec = JobSpec::new(JobKind::DetectFileType {
            path: missing_path,
            purpose: crate::job::DetectFileTypePurpose::FileInfoDisplay,
        });

        executor.execute(spec).await;

        let event = event_rx.recv().await;
        assert!(matches!(event, Some(JobEvent::Started(_))));
        let event = event_rx.recv().await;
        assert!(matches!(event, Some(JobEvent::Failed(_, _))));
    }

    #[tokio::test]
    async fn test_execute_detect_file_types_batch_mixed_signatures() {
        let temp_dir = TempDir::new().unwrap();
        let backend = Arc::new(LocalFilesystemBackend::new());
        let archive_handler = Arc::new(MockArchiveHandler);
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();
        let executor = JobExecutor::new(backend, archive_handler, event_tx);

        let png_path = temp_dir.path().join("a.dat");
        tokio::fs::write(&png_path, [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A])
            .await
            .unwrap();

        let pdf_path = temp_dir.path().join("b.dat");
        tokio::fs::write(&pdf_path, b"%PDF-1.7\n%...")
            .await
            .unwrap();

        let text_path = temp_dir.path().join("c.dat");
        tokio::fs::write(&text_path, b"hello world").await.unwrap();

        // Included to prove a bad entry doesn't fail the whole batch.
        let missing_path = temp_dir.path().join("missing.dat");

        let spec = JobSpec::new(JobKind::DetectFileTypesBatch {
            paths: vec![
                png_path.clone(),
                pdf_path.clone(),
                text_path.clone(),
                missing_path.clone(),
            ],
        });

        executor.execute(spec).await;

        let event = event_rx.recv().await;
        assert!(matches!(event, Some(JobEvent::Started(_))));
        let event = event_rx.recv().await;
        let Some(JobEvent::Completed(_, SuccessData::FileTypesDetected(results))) = event else {
            panic!("expected FileTypesDetected, got {:?}", event);
        };

        assert_eq!(results.len(), 4);
        assert_eq!(
            results.iter().find(|(p, _)| *p == png_path).unwrap().1,
            crate::magic::DetectedKind::Png
        );
        assert_eq!(
            results.iter().find(|(p, _)| *p == pdf_path).unwrap().1,
            crate::magic::DetectedKind::Pdf
        );
        assert_eq!(
            results.iter().find(|(p, _)| *p == text_path).unwrap().1,
            crate::magic::DetectedKind::Unknown
        );
        assert_eq!(
            results.iter().find(|(p, _)| *p == missing_path).unwrap().1,
            crate::magic::DetectedKind::Unknown
        );
    }

    #[tokio::test]
    async fn test_execute_detect_file_type_empty_file_is_unknown() {
        let temp_dir = TempDir::new().unwrap();
        let backend = Arc::new(LocalFilesystemBackend::new());
        let archive_handler = Arc::new(MockArchiveHandler);
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();
        let executor = JobExecutor::new(backend, archive_handler, event_tx);

        let empty_path = temp_dir.path().join("empty.dat");
        tokio::fs::write(&empty_path, b"").await.unwrap();

        let spec = JobSpec::new(JobKind::DetectFileType {
            path: empty_path,
            purpose: crate::job::DetectFileTypePurpose::FileInfoDisplay,
        });

        executor.execute(spec).await;

        let event = event_rx.recv().await;
        assert!(matches!(event, Some(JobEvent::Started(_))));
        let event = event_rx.recv().await;
        assert!(matches!(
            event,
            Some(JobEvent::Completed(
                _,
                SuccessData::FileTypeDetected {
                    kind: crate::magic::DetectedKind::Unknown,
                    ..
                }
            ))
        ));
    }

    #[tokio::test]
    async fn test_execute_detect_file_types_batch_empty_paths_returns_empty_results() {
        let backend = Arc::new(LocalFilesystemBackend::new());
        let archive_handler = Arc::new(MockArchiveHandler);
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();
        let executor = JobExecutor::new(backend, archive_handler, event_tx);

        let spec = JobSpec::new(JobKind::DetectFileTypesBatch { paths: vec![] });

        executor.execute(spec).await;

        let event = event_rx.recv().await;
        assert!(matches!(event, Some(JobEvent::Started(_))));
        let event = event_rx.recv().await;
        assert!(matches!(
            event,
            Some(JobEvent::Completed(_, SuccessData::FileTypesDetected(results))) if results.is_empty()
        ));
    }

    #[tokio::test]
    async fn test_execute_move_to_trash() {
        let temp_dir = TempDir::new().unwrap();
        let file_path = temp_dir.path().join("trash_me.txt");
        std::fs::write(&file_path, b"x").unwrap();
        let backend = Arc::new(LocalFilesystemBackend::new());
        let archive_handler = Arc::new(MockArchiveHandler);
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();
        let executor = JobExecutor::new(backend, archive_handler, event_tx);

        let spec = JobSpec::new(JobKind::MoveToTrash {
            targets: vec![Location::Local(file_path.clone())],
            force_fallback: false,
        });
        executor.execute(spec).await;

        assert!(matches!(event_rx.recv().await, Some(JobEvent::Started(_))));
        let event = event_rx.recv().await;
        match event {
            Some(JobEvent::Completed(_, SuccessData::TrashMoved(outcomes))) => {
                assert_eq!(outcomes.len(), 1);
                assert!(outcomes[0].result.is_ok());
                assert!(outcomes[0].record.is_some());
            }
            other => panic!("expected TrashMoved success, got {other:?}"),
        }
        assert!(!file_path.exists());
    }

    #[tokio::test]
    async fn test_execute_move_to_trash_partial_failure_does_not_fail_fast() {
        let temp_dir = TempDir::new().unwrap();
        let ok_path = temp_dir.path().join("exists.txt");
        std::fs::write(&ok_path, b"x").unwrap();
        let missing_path = temp_dir.path().join("does_not_exist.txt");
        let backend = Arc::new(LocalFilesystemBackend::new());
        let archive_handler = Arc::new(MockArchiveHandler);
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();
        let executor = JobExecutor::new(backend, archive_handler, event_tx);

        let spec = JobSpec::new(JobKind::MoveToTrash {
            targets: vec![
                Location::Local(ok_path.clone()),
                Location::Local(missing_path.clone()),
            ],
            force_fallback: false,
        });
        executor.execute(spec).await;

        let _ = event_rx.recv().await; // Started
        let event = event_rx.recv().await;
        match event {
            Some(JobEvent::Completed(_, SuccessData::TrashMoved(outcomes))) => {
                assert_eq!(
                    outcomes.len(),
                    2,
                    "both targets must be represented, not fail-fast"
                );
                assert!(outcomes[0].result.is_ok());
                assert!(outcomes[1].result.is_err());
            }
            other => panic!("expected TrashMoved (partial success), got {other:?}"),
        }
    }

    #[tokio::test]
    async fn test_execute_restore_from_trash() {
        if crate::test_utils::is_ci() {
            eprintln!("skipping: CI's OS trash has no restore-tracking metadata");
            return;
        }
        let temp_dir = TempDir::new().unwrap();
        let file_path = temp_dir.path().join("restore_via_executor.txt");
        std::fs::write(&file_path, b"x").unwrap();
        let backend = Arc::new(LocalFilesystemBackend::new());
        let cancel_token = CancellationToken::new();
        let record = backend
            .move_to_trash(&Location::Local(file_path.clone()), false, &cancel_token)
            .await
            .unwrap();

        let archive_handler = Arc::new(MockArchiveHandler);
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();
        let executor = JobExecutor::new(backend, archive_handler, event_tx);

        let spec = JobSpec::new(JobKind::RestoreFromTrash {
            records: vec![record],
        });
        executor.execute(spec).await;

        let _ = event_rx.recv().await; // Started
        let event = event_rx.recv().await;
        match event {
            Some(JobEvent::Completed(_, SuccessData::TrashRestored(outcomes))) => {
                assert_eq!(outcomes.len(), 1);
                assert!(outcomes[0].result.is_ok());
            }
            other => panic!("expected TrashRestored success, got {other:?}"),
        }
        assert!(file_path.exists());
    }

    /// Best-effort cleanup of a real `.rwf-trash` directory this test wrote
    /// to at the true filesystem volume root (not a `TempDir`). Runs on
    /// `Drop` so it fires even if an assertion in the test body panics.
    /// Mirrors `RealTrashDirCleanup` in `backend/local.rs`.
    struct RealTrashDirCleanup(std::path::PathBuf);
    impl Drop for RealTrashDirCleanup {
        fn drop(&mut self) {
            if let Ok(entries) = std::fs::read_dir(&self.0) {
                for entry in entries.flatten() {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
        }
    }

    #[tokio::test]
    async fn test_execute_empty_trash() {
        let temp_dir = TempDir::new().unwrap();
        let file_path = temp_dir.path().join("fallback_purge_via_executor.txt");
        std::fs::write(&file_path, b"x").unwrap();
        let backend = Arc::new(LocalFilesystemBackend::new());
        let cancel_token = CancellationToken::new();
        // force_fallback: true, so this uses .rwf-trash at the real volume
        // root, NOT the real OS Recycle Bin. Scope is Fallback-only (NOT
        // All/OsManaged) so this test never purges the real OS trash.
        backend
            .move_to_trash(&Location::Local(file_path.clone()), true, &cancel_token)
            .await
            .expect("forced fallback move should succeed");
        let volume_root = temp_dir.path().ancestors().last().unwrap().to_path_buf();
        let trash_dir = volume_root.join(".rwf-trash");
        let _cleanup = RealTrashDirCleanup(trash_dir.clone());

        let archive_handler = Arc::new(MockArchiveHandler);
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();
        let executor = JobExecutor::new(backend, archive_handler, event_tx);

        let spec = JobSpec::new(JobKind::EmptyTrash {
            scope: crate::model::EmptyTrashScope::Fallback,
            older_than_days: None,
            fallback_roots: vec![volume_root],
        });
        executor.execute(spec).await;

        let _ = event_rx.recv().await; // Started
        let event = event_rx.recv().await;
        match event {
            Some(JobEvent::Completed(_, SuccessData::TrashEmptied { purged })) => {
                assert!(purged >= 1);
            }
            other => panic!("expected TrashEmptied, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn test_execute_reversal_deletes_a_copy_and_carries_recreate() {
        let temp_dir = TempDir::new().unwrap();
        let backend = Arc::new(LocalFilesystemBackend::new());
        let archive_handler = Arc::new(MockArchiveHandler);
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();
        let executor = JobExecutor::new(backend, archive_handler, event_tx);

        let src = temp_dir.path().join("a.txt");
        let copy = temp_dir.path().join("b.txt");
        tokio::fs::write(&src, b"x").await.unwrap();
        tokio::fs::write(&copy, b"x").await.unwrap(); // simulates the prior Copy's result

        let action = crate::model::ReversalAction::Delete {
            target: Location::Local(copy.clone()),
            recreate: Some(Box::new(crate::model::ReversalAction::Copy {
                from: Location::Local(src.clone()),
                to: Location::Local(copy.clone()),
            })),
        };
        let spec = JobSpec::new(JobKind::ExecuteReversal {
            actions: vec![action],
            operation_name: "Copy".to_string(),
            resulting_is_undo: true,
        });

        executor.execute(spec).await;

        // execute_reversal sends Started, per-action Progress, then Completed —
        // skip everything but the terminal event.
        let event = loop {
            match event_rx.recv().await {
                Some(JobEvent::Started(_)) | Some(JobEvent::Progress(_, _)) => continue,
                other => break other,
            }
        };
        match event {
            Some(JobEvent::Completed(_, SuccessData::OperationRecords(records))) => {
                assert_eq!(records.len(), 1);
                assert!(records[0].succeeded);
                assert!(matches!(
                    records[0].undo,
                    crate::model::UndoAvailability::Available(
                        crate::model::ReversalAction::Copy { .. }
                    )
                ));
            }
            other => panic!("Expected OperationRecords success, got {other:?}"),
        }
        assert!(!copy.exists());
    }

    #[tokio::test]
    async fn test_execute_reversal_move_self_flips() {
        let temp_dir = TempDir::new().unwrap();
        let backend = Arc::new(LocalFilesystemBackend::new());
        let archive_handler = Arc::new(MockArchiveHandler);
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();
        let executor = JobExecutor::new(backend, archive_handler, event_tx);

        let at_b = temp_dir.path().join("b.txt");
        let at_a = temp_dir.path().join("a.txt");
        tokio::fs::write(&at_b, b"x").await.unwrap();

        let action = crate::model::ReversalAction::Move {
            from: Location::Local(at_b.clone()),
            to: Location::Local(at_a.clone()),
        };
        let spec = JobSpec::new(JobKind::ExecuteReversal {
            actions: vec![action],
            operation_name: "Move".to_string(),
            resulting_is_undo: true,
        });

        executor.execute(spec).await;

        // execute_reversal sends Started, per-action Progress, then Completed —
        // skip everything but the terminal event.
        let event = loop {
            match event_rx.recv().await {
                Some(JobEvent::Started(_)) | Some(JobEvent::Progress(_, _)) => continue,
                other => break other,
            }
        };
        match event {
            Some(JobEvent::Completed(_, SuccessData::OperationRecords(records))) => {
                match &records[0].undo {
                    crate::model::UndoAvailability::Available(
                        crate::model::ReversalAction::Move { from, to },
                    ) => {
                        assert_eq!(from, &Location::Local(at_a.clone()));
                        assert_eq!(to, &Location::Local(at_b.clone()));
                    }
                    other => panic!("expected Move undo, got {other:?}"),
                }
            }
            other => panic!("Expected OperationRecords success, got {other:?}"),
        }
        assert!(at_a.exists());
        assert!(!at_b.exists());
    }

    #[tokio::test]
    async fn test_execute_reversal_copy_redoes_a_copy() {
        let temp_dir = TempDir::new().unwrap();
        let backend = Arc::new(LocalFilesystemBackend::new());
        let archive_handler = Arc::new(MockArchiveHandler);
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();
        let executor = JobExecutor::new(backend, archive_handler, event_tx);

        let src = temp_dir.path().join("a.txt");
        let dest = temp_dir.path().join("b.txt");
        tokio::fs::write(&src, b"x").await.unwrap();

        let src_loc = Location::Local(src.clone());
        let dest_loc = Location::Local(dest.clone());
        let action = crate::model::ReversalAction::Copy {
            from: src_loc.clone(),
            to: dest_loc.clone(),
        };
        let spec = JobSpec::new(JobKind::ExecuteReversal {
            actions: vec![action],
            operation_name: "Copy".to_string(),
            resulting_is_undo: true,
        });

        executor.execute(spec).await;

        let event = loop {
            match event_rx.recv().await {
                Some(JobEvent::Started(_)) | Some(JobEvent::Progress(_, _)) => continue,
                other => break other,
            }
        };
        match event {
            Some(JobEvent::Completed(_, SuccessData::OperationRecords(records))) => {
                assert_eq!(records.len(), 1);
                assert_eq!(
                    records[0],
                    crate::model::OperationRecord {
                        source: Some(src_loc.clone()),
                        destination: Some(dest_loc.clone()),
                        succeeded: true,
                        failure_reason: None,
                        undo: crate::model::UndoAvailability::Available(
                            crate::model::ReversalAction::Delete {
                                target: dest_loc.clone(),
                                recreate: Some(Box::new(crate::model::ReversalAction::Copy {
                                    from: src_loc,
                                    to: dest_loc,
                                })),
                            }
                        ),
                    }
                );
            }
            other => panic!("Expected OperationRecords success, got {other:?}"),
        }
        assert!(src.exists());
        assert!(dest.exists());
    }

    #[tokio::test]
    async fn test_execute_reversal_rename_self_flips() {
        let temp_dir = TempDir::new().unwrap();
        let backend = Arc::new(LocalFilesystemBackend::new());
        let archive_handler = Arc::new(MockArchiveHandler);
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();
        let executor = JobExecutor::new(backend, archive_handler, event_tx);

        let renamed = temp_dir.path().join("renamed.txt");
        let original = temp_dir.path().join("original.txt");
        tokio::fs::write(&renamed, b"x").await.unwrap();

        let renamed_loc = Location::Local(renamed.clone());
        let original_loc = Location::Local(original.clone());
        let action = crate::model::ReversalAction::Rename {
            from: renamed_loc.clone(),
            to: original_loc.clone(),
        };
        let spec = JobSpec::new(JobKind::ExecuteReversal {
            actions: vec![action],
            operation_name: "Rename".to_string(),
            resulting_is_undo: true,
        });

        executor.execute(spec).await;

        let event = loop {
            match event_rx.recv().await {
                Some(JobEvent::Started(_)) | Some(JobEvent::Progress(_, _)) => continue,
                other => break other,
            }
        };
        match event {
            Some(JobEvent::Completed(_, SuccessData::OperationRecords(records))) => {
                assert_eq!(
                    records[0],
                    crate::model::OperationRecord {
                        source: Some(renamed_loc.clone()),
                        destination: Some(original_loc.clone()),
                        succeeded: true,
                        failure_reason: None,
                        undo: crate::model::UndoAvailability::Available(
                            crate::model::ReversalAction::Rename {
                                from: original_loc.clone(),
                                to: renamed_loc.clone(),
                            }
                        ),
                    }
                );
            }
            other => panic!("Expected OperationRecords success, got {other:?}"),
        }
        assert!(original.exists());
        assert!(!renamed.exists());
    }

    #[tokio::test]
    async fn test_execute_reversal_mkdir_redoes_a_mkdir() {
        let temp_dir = TempDir::new().unwrap();
        let backend = Arc::new(LocalFilesystemBackend::new());
        let archive_handler = Arc::new(MockArchiveHandler);
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();
        let executor = JobExecutor::new(backend, archive_handler, event_tx);

        let new_dir = temp_dir.path().join("new_dir");
        let dir_loc = Location::Local(new_dir.clone());
        let action = crate::model::ReversalAction::Mkdir {
            location: dir_loc.clone(),
        };
        let spec = JobSpec::new(JobKind::ExecuteReversal {
            actions: vec![action],
            operation_name: "Create Folder".to_string(),
            resulting_is_undo: true,
        });

        executor.execute(spec).await;

        let event = loop {
            match event_rx.recv().await {
                Some(JobEvent::Started(_)) | Some(JobEvent::Progress(_, _)) => continue,
                other => break other,
            }
        };
        match event {
            Some(JobEvent::Completed(_, SuccessData::OperationRecords(records))) => {
                assert_eq!(
                    records[0],
                    crate::model::OperationRecord {
                        source: None,
                        destination: Some(dir_loc.clone()),
                        succeeded: true,
                        failure_reason: None,
                        undo: crate::model::UndoAvailability::Available(
                            crate::model::ReversalAction::Delete {
                                target: dir_loc.clone(),
                                recreate: Some(Box::new(crate::model::ReversalAction::Mkdir {
                                    location: dir_loc,
                                })),
                            }
                        ),
                    }
                );
            }
            other => panic!("Expected OperationRecords success, got {other:?}"),
        }
        assert!(new_dir.is_dir());
    }

    #[tokio::test]
    async fn test_execute_reversal_create_file_redoes_a_create_file() {
        let temp_dir = TempDir::new().unwrap();
        let backend = Arc::new(LocalFilesystemBackend::new());
        let archive_handler = Arc::new(MockArchiveHandler);
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();
        let executor = JobExecutor::new(backend, archive_handler, event_tx);

        let new_file = temp_dir.path().join("test_file.txt");
        let file_loc = Location::Local(new_file.clone());
        let action = crate::model::ReversalAction::CreateFile {
            location: file_loc.clone(),
        };
        let spec = JobSpec::new(JobKind::ExecuteReversal {
            actions: vec![action],
            operation_name: "Create File".to_string(),
            resulting_is_undo: true,
        });

        executor.execute(spec).await;

        let event = loop {
            match event_rx.recv().await {
                Some(JobEvent::Started(_)) | Some(JobEvent::Progress(_, _)) => continue,
                other => break other,
            }
        };
        match event {
            Some(JobEvent::Completed(_, SuccessData::OperationRecords(records))) => {
                assert_eq!(
                    records[0],
                    crate::model::OperationRecord {
                        source: None,
                        destination: Some(file_loc.clone()),
                        succeeded: true,
                        failure_reason: None,
                        undo: crate::model::UndoAvailability::Available(
                            crate::model::ReversalAction::Delete {
                                target: file_loc.clone(),
                                recreate: Some(Box::new(
                                    crate::model::ReversalAction::CreateFile { location: file_loc }
                                )),
                            }
                        ),
                    }
                );
            }
            other => panic!("Expected OperationRecords success, got {other:?}"),
        }
        assert!(new_file.exists());
        assert!(new_file.is_file());
    }

    #[tokio::test]
    async fn test_execute_reversal_create_link_redoes_a_link() {
        let temp_dir = TempDir::new().unwrap();
        let backend = Arc::new(LocalFilesystemBackend::new());
        let archive_handler = Arc::new(MockArchiveHandler);
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();
        let executor = JobExecutor::new(backend, archive_handler, event_tx);

        let target = temp_dir.path().join("target.txt");
        let link = temp_dir.path().join("link.txt");
        tokio::fs::write(&target, b"content").await.unwrap();

        let target_loc = Location::Local(target.clone());
        let link_loc = Location::Local(link.clone());
        let action = crate::model::ReversalAction::CreateLink {
            target: target_loc.clone(),
            link_path: link_loc.clone(),
            kind: crate::model::LinkCreateKind::Hardlink,
        };
        let spec = JobSpec::new(JobKind::ExecuteReversal {
            actions: vec![action],
            operation_name: "Create Link".to_string(),
            resulting_is_undo: true,
        });

        executor.execute(spec).await;

        let event = loop {
            match event_rx.recv().await {
                Some(JobEvent::Started(_)) | Some(JobEvent::Progress(_, _)) => continue,
                other => break other,
            }
        };
        match event {
            Some(JobEvent::Completed(_, SuccessData::OperationRecords(records))) => {
                assert_eq!(
                    records[0],
                    crate::model::OperationRecord {
                        source: Some(target_loc.clone()),
                        destination: Some(link_loc.clone()),
                        succeeded: true,
                        failure_reason: None,
                        undo: crate::model::UndoAvailability::Available(
                            crate::model::ReversalAction::Delete {
                                target: link_loc.clone(),
                                recreate: Some(Box::new(
                                    crate::model::ReversalAction::CreateLink {
                                        target: target_loc,
                                        link_path: link_loc,
                                        kind: crate::model::LinkCreateKind::Hardlink,
                                    }
                                )),
                            }
                        ),
                    }
                );
            }
            other => panic!("Expected OperationRecords success, got {other:?}"),
        }
        assert!(link.exists());
    }

    #[tokio::test]
    async fn test_execute_reversal_create_archive_redoes_an_archive() {
        let temp_dir = TempDir::new().unwrap();
        let backend = Arc::new(LocalFilesystemBackend::new());
        let archive_handler = Arc::new(MockArchiveHandler);
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();
        let executor = JobExecutor::new(backend, archive_handler, event_tx);

        let file1 = temp_dir.path().join("a.txt");
        let file2 = temp_dir.path().join("b.txt");
        tokio::fs::write(&file1, b"x").await.unwrap();
        tokio::fs::write(&file2, b"y").await.unwrap();
        let archive = temp_dir.path().join("archive.zip");

        let sources = vec![
            Location::Local(file1.clone()),
            Location::Local(file2.clone()),
        ];
        let dest = Location::Local(archive.clone());
        let action = crate::model::ReversalAction::CreateArchive {
            sources: sources.clone(),
            dest: dest.clone(),
        };
        let spec = JobSpec::new(JobKind::ExecuteReversal {
            actions: vec![action],
            operation_name: "Create Archive".to_string(),
            resulting_is_undo: true,
        });

        executor.execute(spec).await;

        let event = loop {
            match event_rx.recv().await {
                Some(JobEvent::Started(_)) | Some(JobEvent::Progress(_, _)) => continue,
                other => break other,
            }
        };
        match event {
            Some(JobEvent::Completed(_, SuccessData::OperationRecords(records))) => {
                assert_eq!(
                    records[0],
                    crate::model::OperationRecord {
                        source: None,
                        destination: Some(dest.clone()),
                        succeeded: true,
                        failure_reason: None,
                        undo: crate::model::UndoAvailability::Available(
                            crate::model::ReversalAction::Delete {
                                target: dest.clone(),
                                recreate: Some(Box::new(
                                    crate::model::ReversalAction::CreateArchive { sources, dest }
                                )),
                            }
                        ),
                    }
                );
            }
            other => panic!("Expected OperationRecords success, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn test_execute_reversal_restore_attributes_returns_prior_value() {
        let temp_dir = TempDir::new().unwrap();
        let backend = Arc::new(LocalFilesystemBackend::new());
        let cancel_token = CancellationToken::new();

        let target = temp_dir.path().join("attrs.txt");
        tokio::fs::write(&target, b"x").await.unwrap();
        let target_loc = Location::Local(target.clone());
        let no_op = crate::model::AttributeChange::default();

        let toggle_hidden = crate::model::AttributeChange {
            #[cfg(windows)]
            readonly: None,
            #[cfg(windows)]
            hidden: Some(true),
            #[cfg(windows)]
            system: None,
            #[cfg(windows)]
            archive: None,
            #[cfg(unix)]
            mode: Some(0o600),
        };

        // Simulate the forward "Change Attributes" op: toggle hidden on,
        // capturing what it returns as "previous" — this is exactly what the
        // forward executor stores as the reversal action's `attrs` field.
        let pristine = backend
            .set_attributes(&target_loc, &no_op, &cancel_token)
            .await
            .unwrap();
        let forward_previous = backend
            .set_attributes(&target_loc, &toggle_hidden, &cancel_token)
            .await
            .unwrap();
        assert_eq!(
            forward_previous, pristine,
            "forward op's captured previous must be the pristine state"
        );

        // State right before we run the reversal — this is exactly what the
        // reversal's own backend call must return as ITS "previous".
        let state_before_reversal = backend
            .set_attributes(&target_loc, &no_op, &cancel_token)
            .await
            .unwrap();

        let archive_handler = Arc::new(MockArchiveHandler);
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();
        let executor = JobExecutor::new(backend.clone(), archive_handler, event_tx);

        let action = crate::model::ReversalAction::RestoreAttributes {
            target: target_loc.clone(),
            attrs: forward_previous.clone(),
        };
        let spec = JobSpec::new(JobKind::ExecuteReversal {
            actions: vec![action],
            operation_name: "Change Attributes".to_string(),
            resulting_is_undo: true,
        });

        executor.execute(spec).await;

        let event = loop {
            match event_rx.recv().await {
                Some(JobEvent::Started(_)) | Some(JobEvent::Progress(_, _)) => continue,
                other => break other,
            }
        };
        match event {
            Some(JobEvent::Completed(_, SuccessData::OperationRecords(records))) => {
                assert_eq!(
                    records[0],
                    crate::model::OperationRecord {
                        source: None,
                        destination: Some(target_loc.clone()),
                        succeeded: true,
                        failure_reason: None,
                        undo: crate::model::UndoAvailability::Available(
                            crate::model::ReversalAction::RestoreAttributes {
                                target: target_loc.clone(),
                                attrs: state_before_reversal,
                            }
                        ),
                    }
                );
            }
            other => panic!("Expected OperationRecords success, got {other:?}"),
        }

        // Real effect: attributes are back to pristine.
        let final_state = backend
            .set_attributes(&target_loc, &no_op, &cancel_token)
            .await
            .unwrap();
        assert_eq!(final_state, pristine);
    }

    #[tokio::test]
    async fn test_execute_reversal_restore_timestamps_returns_prior_value() {
        let temp_dir = TempDir::new().unwrap();
        let backend = Arc::new(LocalFilesystemBackend::new());
        let cancel_token = CancellationToken::new();

        let target = temp_dir.path().join("times.txt");
        tokio::fs::write(&target, b"x").await.unwrap();
        let target_loc = Location::Local(target.clone());
        let no_op = crate::model::TimestampChange::default();

        let new_modified =
            std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
        let set_modified = crate::model::TimestampChange {
            modified: Some(new_modified),
            accessed: None,
            #[cfg(windows)]
            created: None,
        };

        // Simulate the forward "Change Timestamps" op: set `modified`,
        // capturing what it returns as "previous" — this is exactly what the
        // forward executor stores as the reversal action's `times` field.
        let pristine = backend
            .set_timestamps(&target_loc, &no_op, &cancel_token)
            .await
            .unwrap();
        let forward_previous = backend
            .set_timestamps(&target_loc, &set_modified, &cancel_token)
            .await
            .unwrap();
        assert_eq!(
            forward_previous, pristine,
            "forward op's captured previous must be the pristine state"
        );

        // State right before we run the reversal — this is exactly what the
        // reversal's own backend call must return as ITS "previous".
        let state_before_reversal = backend
            .set_timestamps(&target_loc, &no_op, &cancel_token)
            .await
            .unwrap();
        assert_eq!(state_before_reversal.modified, Some(new_modified));

        let archive_handler = Arc::new(MockArchiveHandler);
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();
        let executor = JobExecutor::new(backend.clone(), archive_handler, event_tx);

        let action = crate::model::ReversalAction::RestoreTimestamps {
            target: target_loc.clone(),
            times: forward_previous.clone(),
        };
        let spec = JobSpec::new(JobKind::ExecuteReversal {
            actions: vec![action],
            operation_name: "Change Timestamps".to_string(),
            resulting_is_undo: true,
        });

        executor.execute(spec).await;

        let event = loop {
            match event_rx.recv().await {
                Some(JobEvent::Started(_)) | Some(JobEvent::Progress(_, _)) => continue,
                other => break other,
            }
        };
        match event {
            Some(JobEvent::Completed(_, SuccessData::OperationRecords(records))) => {
                assert_eq!(
                    records[0],
                    crate::model::OperationRecord {
                        source: None,
                        destination: Some(target_loc.clone()),
                        succeeded: true,
                        failure_reason: None,
                        undo: crate::model::UndoAvailability::Available(
                            crate::model::ReversalAction::RestoreTimestamps {
                                target: target_loc.clone(),
                                times: state_before_reversal,
                            }
                        ),
                    }
                );
            }
            other => panic!("Expected OperationRecords success, got {other:?}"),
        }

        // Real effect: modified time is back to pristine.
        let modified_after = tokio::fs::metadata(&target)
            .await
            .unwrap()
            .modified()
            .unwrap();
        assert_eq!(modified_after, pristine.modified.unwrap());
    }

    #[tokio::test]
    async fn test_execute_reversal_trash_move_and_restore_round_trip() {
        if crate::test_utils::is_ci() {
            eprintln!("skipping: CI's OS trash has no restore-tracking metadata");
            return;
        }
        let temp_dir = TempDir::new().unwrap();
        let backend = Arc::new(LocalFilesystemBackend::new());
        let archive_handler = Arc::new(MockArchiveHandler);
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();
        let executor = JobExecutor::new(backend, archive_handler, event_tx);

        let file_path = temp_dir.path().join("trash_round_trip.txt");
        tokio::fs::write(&file_path, b"x").await.unwrap();
        let loc = Location::Local(file_path.clone());

        // Step 1: run MoveToTrash through the reversal executor — this is
        // what happens when the user redoes a "Move to Trash" they'd
        // previously undone. The resulting TrashRecord is OS-assigned, so we
        // capture the real one and use it to build the full expected value
        // (rather than trying to hardcode it), while asserting its `original`
        // field explicitly against the known target.
        let move_action = crate::model::ReversalAction::MoveToTrash {
            target: loc.clone(),
        };
        let spec = JobSpec::new(JobKind::ExecuteReversal {
            actions: vec![move_action],
            operation_name: "Move to Trash".to_string(),
            resulting_is_undo: true,
        });
        executor.execute(spec).await;

        let event = loop {
            match event_rx.recv().await {
                Some(JobEvent::Started(_)) | Some(JobEvent::Progress(_, _)) => continue,
                other => break other,
            }
        };
        let trash_record = match event {
            Some(JobEvent::Completed(_, SuccessData::OperationRecords(records))) => {
                assert_eq!(records.len(), 1);
                let trash_record = match &records[0].undo {
                    crate::model::UndoAvailability::Available(
                        crate::model::ReversalAction::RestoreFromTrash { record },
                    ) => record.clone(),
                    other => panic!("expected RestoreFromTrash undo, got {other:?}"),
                };
                assert_eq!(trash_record.original, loc);
                assert_eq!(
                    records[0],
                    crate::model::OperationRecord {
                        source: Some(loc.clone()),
                        destination: None,
                        succeeded: true,
                        failure_reason: None,
                        undo: crate::model::UndoAvailability::Available(
                            crate::model::ReversalAction::RestoreFromTrash {
                                record: trash_record.clone(),
                            }
                        ),
                    }
                );
                trash_record
            }
            other => panic!("Expected OperationRecords success, got {other:?}"),
        };
        assert!(!file_path.exists());

        // Step 2: run RestoreFromTrash through the reversal executor using
        // the exact record Step 1 produced — the round trip a user gets by
        // redoing then immediately undoing again. This half is fully known
        // ahead of time, so it gets a direct assert_eq.
        let restore_action = crate::model::ReversalAction::RestoreFromTrash {
            record: trash_record,
        };
        let spec = JobSpec::new(JobKind::ExecuteReversal {
            actions: vec![restore_action],
            operation_name: "Move to Trash".to_string(),
            resulting_is_undo: false,
        });
        executor.execute(spec).await;

        let event = loop {
            match event_rx.recv().await {
                Some(JobEvent::Started(_)) | Some(JobEvent::Progress(_, _)) => continue,
                other => break other,
            }
        };
        match event {
            Some(JobEvent::Completed(_, SuccessData::OperationRecords(records))) => {
                assert_eq!(
                    records[0],
                    crate::model::OperationRecord {
                        source: None,
                        destination: Some(loc.clone()),
                        succeeded: true,
                        failure_reason: None,
                        undo: crate::model::UndoAvailability::Available(
                            crate::model::ReversalAction::MoveToTrash {
                                target: loc.clone()
                            }
                        ),
                    }
                );
            }
            other => panic!("Expected OperationRecords success, got {other:?}"),
        }
        assert!(file_path.exists());
    }
}
