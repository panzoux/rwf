//! Job management for background file operations
//!
//! This module implements the JobManager and related types for managing
//! asynchronous file operations via the rwf Worker Pool.

pub use crate::model::JobId;
use crate::model::Location;
use crate::pipe_to_action::PipeToAction;
pub use rwf_winmenu::CellAnchor;
use std::collections::{HashMap, VecDeque};
use std::time::{Duration, SystemTime};
use tokio_util::sync::CancellationToken;

/// Job specification submitted to the worker pool
#[derive(Debug, Clone)]
pub struct JobSpec {
    pub id: JobId,
    pub kind: JobKind,
    pub created_at: SystemTime,
    pub cancel_token: CancellationToken,
    pub conflict_decisions: Option<Vec<ConflictDecision>>,
    /// The tab **id** (not position) and side of the pane this job serves.
    pub requesting_pane: Option<(usize, crate::model::ActivePane)>,
    /// Why this job exists — lets a failure say "while restoring your session"
    /// instead of implying the user did something (Phase 7.22 §3.3).
    pub origin: JobOrigin,
    /// Task-panel row for this job: `(row key, "<ts> [Open] a.mp4 — launching…")`.
    /// Shown at dispatch and rewritten in place with `[OK]`/`[FAIL]` on
    /// completion, so one operation costs one row. The key is the id of the
    /// job that created the row; a follow-up job (association detect -> run)
    /// inherits the pair so the same row is finished by the last job.
    pub launch_log: Option<(JobId, String)>,
}

/// What started a job. Defaults to [`JobOrigin::UserAction`], so only the call sites
/// that know better have to say so.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum JobOrigin {
    /// Restoring saved tabs at startup — the user has operated nothing yet.
    SessionRestore,
    /// A direct consequence of a keypress.
    #[default]
    UserAction,
    /// An automatic re-read after a file operation.
    Refresh,
    /// A background poll of a visible pane (Phase 7.5). Silent: not a background job,
    /// never owns the pane, runs on its own worker pool.
    Poll,
}

/// Decision for resolving a file conflict
#[derive(Debug, Clone)]
pub struct ConflictDecision {
    pub source: Location,
    pub dest: Location,
    pub action: ConflictAction,
}

/// Action to take for a file conflict
#[derive(Debug, Clone)]
pub enum ConflictAction {
    Force,
    OverwriteIfNewer,
    Skip,
    Rename { new_name: String },
}

impl JobSpec {
    /// Create a new job specification with the given kind
    pub fn new(kind: JobKind) -> Self {
        Self {
            id: JobId::new(), // Generate unique UUID immediately
            kind,
            created_at: SystemTime::now(),
            cancel_token: CancellationToken::new(),
            conflict_decisions: None,
            requesting_pane: None,
            origin: JobOrigin::default(),
            launch_log: None,
        }
    }

    /// Attach the in-place task-panel line (see [`JobSpec::launch_log`]).
    pub fn with_launch_log(mut self, line: String) -> Self {
        self.launch_log = Some((self.id, line));
        self
    }

    /// Set the tab and pane that requested this job (for targeting results).
    ///
    /// `tab_id` is the tab's **id**, never its position — positions shift when a tab
    /// to the left closes. (This parameter used to be named `tab_idx` while every
    /// caller passed an id.)
    pub fn with_requesting_pane(mut self, tab_id: usize, pane: crate::model::ActivePane) -> Self {
        self.requesting_pane = Some((tab_id, pane));
        self
    }

    /// Record what started this job.
    pub fn with_origin(mut self, origin: JobOrigin) -> Self {
        self.origin = origin;
        self
    }

    /// Build the `ExecuteCustomFunction` job that runs an extension association's
    /// command. Shared by every call site that runs an association command
    /// (with or without a preceding magic-byte mismatch check) so they can't
    /// drift apart on `pipe_to_action` or future field additions.
    pub fn execute_association(
        command: String,
        working_dir: Location,
        shell: Option<String>,
    ) -> Self {
        Self::new(JobKind::ExecuteCustomFunction {
            command,
            working_dir,
            pipe_to_action: None,
            shell,
            suspend: false,
        })
    }
}

/// Types of background jobs
#[derive(Debug, Clone, PartialEq)]
pub enum JobKind {
    ReadDirectory {
        location: Location,
    },
    /// Read the mount table once at startup (Unix), so background polling can key a
    /// path by the mount it lives on (Phase 7.5 D10a).
    LoadMountTable,
    Copy {
        sources: Vec<Location>,
        dest: Location,
    },
    Move {
        sources: Vec<Location>,
        dest: Location,
    },
    Delete {
        targets: Vec<Location>,
    },
    MoveToTrash {
        targets: Vec<Location>,
        /// Skip the OS trash and go straight to the `.rwf-trash` fallback.
        /// Mirrors `TrashConfig.force_fallback`, resolved once at the point
        /// the job is built (same pattern as `DeleteConfirmDialog.to_trash`).
        force_fallback: bool,
    },
    RestoreFromTrash {
        records: Vec<crate::model::TrashRecord>,
    },
    EmptyTrash {
        scope: crate::model::EmptyTrashScope,
        /// `None` purges everything in scope now. `Some(days)` is reserved
        /// for a future Phase 7.5 automatic sweep — not driven by anything
        /// yet in this phase.
        older_than_days: Option<u32>,
        /// Volume roots (from currently open panes) whose `.rwf-trash`
        /// fallback directory, if any, gets swept when `scope` includes
        /// `Fallback`.
        fallback_roots: Vec<std::path::PathBuf>,
    },
    /// Non-destructive count/size scan of the trash (OS-managed + `.rwf-trash`
    /// fallback dirs), used to populate the EmptyTrash confirm dialog before
    /// the real (destructive) `EmptyTrash` job runs.
    ScanTrash {
        fallback_roots: Vec<std::path::PathBuf>,
    },
    /// Non-destructive listing of every trashed item, for the trash-browser
    /// dialog (Phase 7.7 Task 16).
    ListTrash {
        fallback_roots: Vec<std::path::PathBuf>,
    },
    Mkdir {
        location: Location,
    },
    CreateFile {
        location: Location,
    },
    ChangeAttributes {
        targets: Vec<Location>,
        attrs: crate::model::AttributeChange,
    },
    CreateLink {
        target: Location,
        link_path: Location,
        kind: crate::model::LinkCreateKind,
    },
    ChangeTimestamps {
        targets: Vec<Location>,
        times: crate::model::TimestampChange,
    },
    Rename {
        from: Location,
        to: Location,
    },
    CalculateSize {
        location: Location,
    },
    ExtractArchive {
        archive: Location,
        dest: Location,
    },
    CreateArchive {
        sources: Vec<Location>,
        dest: Location,
        original_size: u64,
    },
    ExecuteCustomFunction {
        command: String,
        working_dir: Location,
        pipe_to_action: Option<PipeToAction>,
        shell: Option<String>,
        /// Hand the terminal to the command instead of running it in the worker pool.
        /// Intercepted in the app layer (`rwf-bin/src/app.rs`) — a job with this set
        /// never reaches the pool. The child inherits stdin/stderr so a TUI (fzf, vim)
        /// can draw; stdout is captured and fed to `pipe_to_action` exactly as the
        /// pooled path does.
        suspend: bool,
    },
    /// Shallow count of a directory's children, for the SideBySide viewer's
    /// directory preview.
    ///
    /// A job because the preview used to call `std::fs::read_dir` from inside
    /// `render_ui_inner` — in the draw path, on the cursor entry, which can sit on a
    /// network share. The comment there claimed local reads are sub-millisecond and
    /// that the render only fires on state changes; neither held once a background
    /// job was running.
    CountDirectoryEntries {
        location: Location,
    },
    /// Find the nearest existing ancestor of a pane path that could not be read.
    ///
    /// The probing this does used to run synchronously in `session::restore_tabs`,
    /// before the first frame was ever drawn — one `exists()` per restored path plus
    /// one per ancestor. On a dead network share every one of those blocks for the
    /// full name-resolution timeout, which is the "black screen for a few seconds at
    /// startup" of diagnostic bundle 20260910-203646. Restoring no longer probes at
    /// all; the pane's own `ReadDirectory` discovers the path is unreadable, and only
    /// then does this job go looking for somewhere to land — on a worker thread.
    ResolveFallbackPath {
        requested: Location,
    },
    /// Enumerate drives and mounted volumes for the drive-selection dialog.
    ///
    /// `volume_info::get_all_drives` asks every drive for its label and free space, and
    /// a disconnected network drive answers each only after a timeout. It used to run
    /// inside `update_state`, on the input thread, while the dialog opened (Phase
    /// 7.21-B); now the dialog opens at once and the drives arrive.
    ListDrives,
    /// Decide what a custom function's printed path is — a directory to open, a file to
    /// run or edit — for its `PipeToAction`. That takes a stat of whatever the command
    /// printed, possibly on a dead mount, and used to run inside `update_state`.
    ResolvePipeTarget {
        action: PipeToAction,
        output: String,
        working_dir: std::path::PathBuf,
    },
    /// Check Undo/Redo rows against the filesystem before running them. One stat per
    /// row, which used to run on Enter in the confirm handler; the completion either
    /// starts `ExecuteReversal` or shows the blocked-rows summary.
    PreflightReversal {
        actions: Vec<crate::model::ReversalAction>,
        operation_name: String,
        resulting_is_undo: bool,
    },
    /// Put `text` on the system clipboard. Intercepted on the main thread in the app
    /// layer: the OSC 52 fallback needs the terminal handle, and keeping it there
    /// leaves the state layer free of side effects.
    SetClipboard {
        text: String,
    },
    /// Spawn a program directly (no shell), avoiding cmd.exe quote-mangling.
    /// `program` is the executable name/path; `args` are its arguments.
    /// `wait`: if true, the job stays active until the spawned process exits
    /// (used for the config editor so the reload prompt appears when it closes).
    SpawnProcess {
        program: String,
        args: Vec<String>,
        wait: bool,
    },
    /// Show the native Windows Explorer context menu for `paths` (all in one folder)
    /// and run the chosen command. Blocks the job until the menu and any dialog it
    /// opened are done. Fails on non-Windows platforms.
    ShellContextMenu {
        paths: Vec<std::path::PathBuf>,
        /// Where to open the menu. Only the UI layer knows the pane geometry, so the
        /// state handler leaves this `None` and the app fills it in on submission;
        /// `None` means the mouse cursor.
        anchor: Option<CellAnchor>,
    },
    /// Run a terminal (TUI) program by suspending rwf, handing it the terminal,
    /// and resuming when the program exits. Intercepted in the app layer — never
    /// reaches the worker pool.
    SuspendAndRun {
        program: String,
        args: Vec<String>,
    },
    Search {
        location: Location,
        pattern: String,
        recursive: bool,
    },
    LoadFileForViewer {
        location: Location,
        /// true = text mode (build newline index); false = hex mode
        index_lines: bool,
        /// Files larger than this (in bytes) use Seekable mode instead of InMemory.
        large_file_threshold: usize,
    },
    /// Decode an image / video frame for the viewer's Image mode (Phase 7.24).
    /// `cache_dir = None` disables the disk cache (tests). `hw_accel` is the
    /// configured ffmpeg `-hwaccel` method for videos (`None` = CPU).
    LoadImagePreview {
        location: Location,
        cache_dir: Option<std::path::PathBuf>,
        hw_accel: Option<String>,
    },
    /// Age / size sweep of the preview cache, once per session (Phase 7.24).
    SweepPreviewCache {
        cache_dir: std::path::PathBuf,
    },
    /// Background search over the viewer's file (hex or text mode).
    ViewerSearch {
        location: Location,
        /// Pre-computed migemo regex (text mode only); None = plain query.
        migemo_pattern: Option<String>,
        query: String,
        is_hex_mode: bool,
        encoding: crate::model::viewer::TextEncoding,
        case_sensitive: bool,
        large_file_threshold: usize,
    },
    PatternRename {
        targets: Vec<Location>,
        find: String,
        replace: String,
        use_regex: bool,
        case_sensitive: bool,
    },
    CompareFiles {
        left: Location,
        right: Location,
    },
    SplitFile {
        source: Location,
        dest_dir: Location,
        chunk_size: u64,
    },
    JoinFiles {
        parts: Vec<Location>,
        dest: Location,
    },
    /// Countdown test job for testing job management features
    CountDown {
        duration_secs: u32,
        start_value: u32,
    },
    /// Collect jump-navigation candidates by walking the filesystem
    CollectJumpCandidates {
        root: String,
        include_files: bool,
        max_results: usize,
        max_depth: usize,
    },
    /// Magic-byte content-type detection for a single file (Phase 7.3).
    /// `purpose` tells the job-completion handler what UI action follows.
    DetectFileType {
        path: std::path::PathBuf,
        purpose: DetectFileTypePurpose,
    },
    /// Magic-byte content-type detection for multiple files at once
    /// (used for grouping marked files in the "Open With..." picker).
    DetectFileTypesBatch {
        paths: Vec<std::path::PathBuf>,
    },
    /// Runs a batch of `ReversalAction`s — the mechanism behind both Undo
    /// and Redo (Phase 7.6). `operation_name` is the *base* name to carry
    /// into the resulting report's title (e.g. "Copy", never "Undo Copy" —
    /// the "Undo"/"Redo" prefix is derived from `resulting_is_undo` at
    /// display time, see `OperationReport::title`).
    ExecuteReversal {
        actions: Vec<crate::model::ReversalAction>,
        operation_name: String,
        resulting_is_undo: bool,
    },
}

/// Why a `JobKind::DetectFileType` job was started — tells the job-completion
/// handler what UI action should follow the detection result.
#[derive(Debug, Clone, PartialEq)]
pub enum DetectFileTypePurpose {
    /// Detection is running immediately before executing `command`, to warn
    /// the user if the detected content type disagrees with the extension's
    /// declared type before running it.
    CheckAssociationMismatch {
        command: String,
        working_dir: Location,
        shell: Option<String>,
    },
    /// Detection is running as a fallback for an unregistered extension, to
    /// decide whether to route to `Transition::OpenWithSystem` (known
    /// non-text kind) or fall through to the text viewer (`Unknown`).
    /// Carries the original `Location` so the text-viewer fallback can be
    /// opened directly (the viewer takes a `Location`, not a filesystem path).
    FallbackOpen { location: crate::model::Location },
    /// Resolve Open With candidates for one file using its detected kind
    /// (Phase 7.3b): FileType-matching associations are tried first, with
    /// extension-only entries as fallback. Only `location` is needed — the
    /// extension is derived from it, and candidates are resolved from state at
    /// completion time (see `state/handlers/job.rs`'s `DetectFileType` arm).
    ResolveAssociation { location: crate::model::Location },
    /// Detection was requested on demand from the File Information dialog.
    FileInfoDisplay,
    /// Detection started automatically when the context menu was opened on a
    /// Local regular file (Phase 7.3b, Task 9), to show the detected content
    /// type inline on the "Open With..." row before the user commits to
    /// opening the picker.
    ContextMenuLabel,
}

/// Active job with execution state
#[derive(Debug, Clone)]
pub struct Job {
    pub spec: JobSpec,
    pub state: ExecutionState,
    pub progress: f64,
    pub started_at: Option<SystemTime>,
    pub cancel_requested: bool,
}

/// Job execution state
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ExecutionState {
    Pending,
    Running,
    Cancelling,
    Completed,
}

/// Result of a completed job
#[derive(Debug, Clone)]
pub struct JobResult {
    pub id: JobId,
    pub kind: JobKind,
    pub completed_at: SystemTime,
    pub result: OpResult,
}

/// Operation result
#[derive(Debug, Clone)]
pub enum OpResult {
    Success(SuccessData),
    Failed(String),
    Cancelled,
}

/// Success data for different operation types
#[derive(Debug, Clone)]
pub enum SuccessData {
    DirectoryRead(Vec<crate::model::FileEntry>),
    /// Mount points, for keying polled paths by drive on Unix (Phase 7.5 D10a).
    MountTable(Vec<std::path::PathBuf>),
    SizeCalculated(u64),
    CustomFunctionOutput(String),
    SearchResults(Vec<crate::model::FileEntry>),
    FileContents(Vec<u8>),
    /// `LoadImagePreview` outcome. A preview failure is still a *successful job*: the
    /// viewer shows the reason and falls back to Hex.
    ImagePreview(crate::media_preview::PreviewResult),
    ComparisonResult(FileDiff),
    /// Jump candidates as `(path, is_dir)`.
    ///
    /// The flag is carried rather than recomputed because the collector already
    /// knows it (it decides whether to recurse), and the alternative was
    /// `Path::is_dir()` per visible row **per frame** in the Jump-to-File renderer —
    /// a blocking stat inside the draw path, which hangs the UI on a slow mount.
    JumpCandidates(Vec<(String, bool)>),
    FileTypeDetected {
        kind: crate::magic::DetectedKind,
        header_bytes: Vec<u8>,
    },
    FileTypesDetected(Vec<(std::path::PathBuf, crate::magic::DetectedKind)>),
    AttributesChanged(Vec<crate::model::FileOpOutcome<crate::model::AttributeChange>>),
    TimestampsChanged(Vec<crate::model::FileOpOutcome<crate::model::TimestampChange>>),
    TrashMoved(Vec<crate::model::TrashOutcome>),
    TrashRestored(Vec<crate::model::RestoreOutcome>),
    TrashEmptied {
        purged: usize,
    },
    TrashScanned {
        count: usize,
        total_size: u64,
    },
    TrashListed(Vec<crate::model::TrashRecord>),
    /// Shallow child counts for a directory preview.
    DirectoryCounts {
        files: usize,
        dirs: usize,
    },
    /// Nearest existing ancestor of an unreadable pane path, or `None` when
    /// nothing in the chain survives (an unmounted drive, an unreachable host).
    FallbackPath(Option<Location>),
    /// Every drive and mounted volume, for the drive-selection dialog.
    Drives(Vec<crate::model::drive::DriveInfo>),
    /// What a custom function's printed path resolved to.
    PipeTarget(crate::pipe_to_action::PipeToActionResult),
    /// Undo/Redo rows split into those that can run now and those blocked, with why.
    ReversalPreflight {
        ready: Vec<crate::model::ReversalAction>,
        blocked: Vec<(crate::model::ReversalAction, String)>,
    },
    /// Per-file breakdown for a completed Copy/Move/Rename/Delete/Mkdir/
    /// CreateFile/CreateLink/CreateArchive/ExecuteReversal job (Phase 7.6).
    OperationRecords(Vec<crate::model::OperationRecord>),
    None,
}

/// File comparison result
#[derive(Debug, Clone)]
pub struct FileDiff {
    pub left_path: String,
    pub right_path: String,
    pub differences: Vec<DiffChunk>,
}

/// A chunk of differences in file comparison
#[derive(Debug, Clone)]
pub struct DiffChunk {
    pub left_start: usize,
    pub left_lines: Vec<String>,
    pub right_start: usize,
    pub right_lines: Vec<String>,
    pub chunk_type: DiffType,
}

/// Type of difference
#[derive(Debug, Clone, PartialEq)]
pub enum DiffType {
    Equal,
    Modified,
    Added,
    Deleted,
}

// ============================================================================
// Background Job Types (for UI display)
// ============================================================================

/// Unique identifier for a background job with display-friendly short ID
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BackgroundJobId {
    pub uuid: JobId,
    pub short_id: u32,
}

/// Job status for UI display
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobStatus {
    Pending,
    Running,
    Completed,
    Failed,
    Cancelled,
}

/// Background job with user-visible metadata
#[derive(Debug, Clone)]
pub struct BackgroundJob {
    pub id: BackgroundJobId,
    pub name: String,
    pub description: String,
    pub status: JobStatus,
    /// 0.0 to 1.0, despite the name.
    pub progress_percent: f64,
    pub progress_message: String,
    pub current_operation_detail: String,
    pub start_time: SystemTime,
    pub end_time: Option<SystemTime>,
    pub cancel_token: CancellationToken,
    /// The tab's **id** (as in `JobSpec::requesting_pane`), never its position — a
    /// position names a different tab once a tab to its left closes.
    pub tab_id: usize,
    pub tab_name: String,
    /// A quiet job — a pane's directory read — writes nothing to the task panel until
    /// it has run for `QUIET_JOB_ANNOUNCE_AFTER`, or fails. Most reads finish in
    /// milliseconds; logging every one would bury the panel.
    pub quiet: bool,
    /// Set once a quiet job has been announced. From then on it logs its outcome like
    /// any other job.
    pub announced: bool,
}

impl BackgroundJob {
    /// Check if this job is currently active (pending or running)
    pub fn is_active(&self) -> bool {
        matches!(self.status, JobStatus::Pending | JobStatus::Running)
    }

    /// Get status character for display
    pub fn status_char(&self) -> char {
        match self.status {
            JobStatus::Pending => 'P',
            JobStatus::Running => 'R',
            JobStatus::Completed => 'C',
            JobStatus::Failed => 'F',
            JobStatus::Cancelled => 'X',
        }
    }
}

/// Progress update for jobs
#[derive(Debug, Clone)]
pub struct JobProgress {
    pub percent: f64,
    pub message: String,
    pub current_operation_detail: String,
}

/// Manages background job queue and execution
#[derive(Debug)]
pub struct JobManager {
    /// FIFO queue of pending jobs
    pub queue: VecDeque<JobSpec>,
    /// Currently executing jobs
    pub active: HashMap<JobId, Job>,
    /// Recently completed jobs
    pub completed: VecDeque<JobResult>,
    /// Maximum parallel jobs
    pub max_parallel: usize,
    /// Performance metrics
    total_enqueued: u64,
    total_completed: u64,
    total_cancelled: u64,
    total_failed: u64,
}

impl JobManager {
    /// Create a new job manager with the specified maximum parallel jobs
    pub fn new(max_parallel: usize) -> Self {
        Self {
            queue: VecDeque::with_capacity(32), // Pre-allocate for common case
            active: HashMap::with_capacity(max_parallel),
            completed: VecDeque::with_capacity(100),
            max_parallel,
            total_enqueued: 0,
            total_completed: 0,
            total_cancelled: 0,
            total_failed: 0,
        }
    }

    /// Enqueue a new job and return its ID
    pub fn enqueue(&mut self, spec: JobSpec) -> JobId {
        let id = spec.id;
        self.queue.push_back(spec);
        self.total_enqueued += 1;
        id
    }

    /// Enqueue multiple jobs in batch (more efficient than individual enqueues)
    pub fn enqueue_batch(&mut self, specs: Vec<JobSpec>) -> Vec<JobId> {
        let mut ids = Vec::with_capacity(specs.len());
        for spec in specs {
            ids.push(spec.id);
            self.queue.push_back(spec);
            self.total_enqueued += 1;
        }
        ids
    }

    /// Check if a new job can be started
    pub fn can_start_job(&self) -> bool {
        self.active.len() < self.max_parallel && !self.queue.is_empty()
    }

    /// Pop the next job from the FIFO queue
    pub fn pop_next_job(&mut self) -> Option<JobSpec> {
        self.queue.pop_front()
    }

    /// Pop multiple jobs from the queue (batch operation)
    pub fn pop_next_jobs(&mut self, count: usize) -> Vec<JobSpec> {
        let available = (self.max_parallel - self.active.len())
            .min(self.queue.len())
            .min(count);
        let mut jobs = Vec::with_capacity(available);
        for _ in 0..available {
            if let Some(spec) = self.queue.pop_front() {
                jobs.push(spec);
            }
        }
        jobs
    }

    /// Mark a job as started
    pub fn start_job(&mut self, spec: JobSpec) {
        // Phase 7.15: single observation point for job submission — every
        // `pool.submit_job` path in rwf-bin routes through here first.
        crate::diagnostics::observe(|| crate::diagnostics::DiagnosticEvent::JobSubmit {
            job_id: format!("{:?}", spec.id),
            kind: crate::diagnostics::variant_name(&format!("{:?}", spec.kind)).to_string(),
        });

        // Every job is registered, including a second read of a pane whose first read is
        // still running. This used to be dropped as a duplicate, but callers submit to
        // the pool regardless and the transition has already moved the pane's
        // `active_job_id` to the new read — so its completion found no spec and the pane
        // stayed loading forever (Phase 7.5 D13). The superseded read's result is
        // discarded on completion by the `active_job_id` ownership check instead.

        let job = Job {
            spec: spec.clone(),
            state: ExecutionState::Pending,
            progress: 0.0,
            started_at: None,
            cancel_requested: false,
        };
        self.active.insert(spec.id, job);
    }

    /// Mark multiple jobs as started (batch operation)
    pub fn start_jobs(&mut self, specs: Vec<JobSpec>) {
        for spec in specs {
            let job = Job {
                spec: spec.clone(),
                state: ExecutionState::Pending,
                progress: 0.0,
                started_at: None,
                cancel_requested: false,
            };
            self.active.insert(spec.id, job);
        }
    }

    /// Update job progress
    pub fn update_progress(&mut self, job_id: JobId, progress: f64) {
        if let Some(job) = self.active.get_mut(&job_id) {
            job.progress = progress;
        }
    }

    /// Mark a job as completed
    pub fn complete_job(&mut self, job_id: JobId, result: OpResult) {
        if let Some(job) = self.active.remove(&job_id) {
            // Update statistics
            match &result {
                OpResult::Success(_) => self.total_completed += 1,
                OpResult::Failed(_) => self.total_failed += 1,
                OpResult::Cancelled => self.total_cancelled += 1,
            }

            let job_result = JobResult {
                id: job_id,
                kind: job.spec.kind.clone(),
                completed_at: SystemTime::now(),
                result,
            };
            self.completed.push_back(job_result);

            // Keep only last 100 completed jobs
            if self.completed.len() > 100 {
                self.completed.pop_front();
            }
        }
    }

    /// Request cancellation of a job
    pub fn request_cancel(&mut self, job_id: JobId) -> bool {
        // Cancel active job
        if let Some(job) = self.active.get_mut(&job_id) {
            job.spec.cancel_token.cancel();
            job.state = ExecutionState::Cancelling;
            job.cancel_requested = true;
            return true;
        }

        // Remove from queue
        if let Some(pos) = self.queue.iter().position(|spec| spec.id == job_id) {
            let spec = self
                .queue
                .remove(pos)
                .expect("pos was just found via position() on the same queue");
            spec.cancel_token.cancel();

            self.total_cancelled += 1;

            let job_result = JobResult {
                id: job_id,
                kind: spec.kind,
                completed_at: SystemTime::now(),
                result: OpResult::Cancelled,
            };
            self.completed.push_back(job_result);
            return true;
        }

        false
    }

    /// Acknowledge job cancellation
    pub fn acknowledge_cancel(&mut self, job_id: JobId) {
        if let Some(job) = self.active.remove(&job_id) {
            self.total_cancelled += 1;

            let job_result = JobResult {
                id: job_id,
                kind: job.spec.kind,
                completed_at: SystemTime::now(),
                result: OpResult::Cancelled,
            };
            self.completed.push_back(job_result);
        }
    }

    /// Get job manager statistics
    pub fn stats(&self) -> JobManagerStats {
        JobManagerStats {
            queued: self.queue.len(),
            active: self.active.len(),
            completed_recent: self.completed.len(),
            max_parallel: self.max_parallel,
            total_enqueued: self.total_enqueued,
            total_completed: self.total_completed,
            total_cancelled: self.total_cancelled,
            total_failed: self.total_failed,
        }
    }

    /// Clear completed jobs older than the specified duration
    pub fn cleanup_old_completed(&mut self, max_age: Duration) {
        let now = SystemTime::now();
        self.completed.retain(|result| {
            if let Ok(elapsed) = now.duration_since(result.completed_at) {
                elapsed < max_age
            } else {
                true // Keep if we can't determine age
            }
        });
    }
}

/// Job manager statistics
#[derive(Debug, Clone)]
pub struct JobManagerStats {
    pub queued: usize,
    pub active: usize,
    pub completed_recent: usize,
    pub max_parallel: usize,
    pub total_enqueued: u64,
    pub total_completed: u64,
    pub total_cancelled: u64,
    pub total_failed: u64,
}

pub mod background_job_manager;
pub mod failure_kind;
pub mod job_executor;
pub mod report_builder;
pub mod undo_preflight;

#[cfg(test)]
mod job_properties;

pub use background_job_manager::{BackgroundJobEvent, BackgroundJobManager, BackgroundJobStats};
pub use failure_kind::FailureKind;
pub use job_executor::detect_conflicts;
pub use job_executor::JobExecutor;
pub use report_builder::build_operation_report;
pub use undo_preflight::{blocked_summary, preflight_check, PreflightOutcome};

/// Events sent from workers to the UI thread
#[derive(Debug, Clone)]
pub enum JobEvent {
    /// Job has started execution
    Started(JobId),
    /// How long the worker spent executing a background poll (Phase 7.5), sent just before
    /// its result. Timed here because the App loop often receives a fast poll's start and
    /// result in the same batch.
    Elapsed(JobId, std::time::Duration),
    /// Job progress update (job_id, progress 0.0-1.0)
    Progress(JobId, f64),
    /// Job progress update with detail messages (job_id, progress, progress_message, operation_detail)
    ProgressWithDetail(JobId, f64, String, String),
    /// Job completed successfully
    Completed(JobId, crate::job::SuccessData),
    /// Job failed with error
    Failed(JobId, String),
    /// Job was cancelled
    Cancelled(JobId),
    /// Viewer file opened: mmap ready and line-index building started.
    /// Sent immediately so the UI can render the first visible lines before
    /// the full line index is built. The ViewerBuffer's line_index Arc is
    /// shared with the background indexer — no copy, just Arc::clone.
    ViewerReady(
        JobId,
        crate::model::viewer::ViewerBuffer,
        crate::model::viewer::TextEncoding,
    ),
    /// Background viewer search completed. Contains the match list.
    ViewerSearchComplete(JobId, Vec<(usize, usize, usize)>),
}
