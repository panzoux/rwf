//! Application main loop
//!
//! This module implements a truly event-driven main loop with 0% idle CPU usage.

use anyhow::Result;
use crossterm::event::{self, Event};
use ratatui::{backend::CrosstermBackend, Terminal};
use rwf_lib::backend::{LocalFilesystemBackend, MultiFormatArchiveHandler};
use rwf_lib::job::{JobKind, JobSpec};
use rwf_lib::model::conflict::ConflictPair;
use rwf_lib::{process_pending_events, AppState, KeyBindings, Transition, WorkerPool};
use std::io::Stdout;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tracing::error;

use crate::ui::dialog::common::DIAGNOSTIC_REPORT_DIALOG_TITLE;
use crate::ui::render_ui;
use crate::ui::task_panel::TaskPanel;

/// How long quit waits for in-flight jobs to honour cancellation before abandoning
/// them. File operations check the cancel flag per chunk, well inside this.
pub const QUIT_GRACE: std::time::Duration = std::time::Duration::from_secs(2);

/// Application runner
pub struct App {
    state: AppState,
    key_bindings: KeyBindings,
    should_quit: bool,
    should_exit_and_cd: bool,
    worker_pool: Option<WorkerPool<LocalFilesystemBackend, MultiFormatArchiveHandler>>,
    /// Phase 7.5 D14: a small fixed pool that runs only background polls, so a poll
    /// hung on an unreachable share can stall polling but never a user operation.
    poll_pool: Option<WorkerPool<LocalFilesystemBackend, MultiFormatArchiveHandler>>,
    /// Shared by both pools; kept to apply a reloaded `Archive.SevenZipLibrary`.
    archive_handler: Arc<MultiFormatArchiveHandler>,
    last_key_press: Option<(String, Instant, bool)>, // (key, time, is_repeating)
    /// Keys with a Press seen but no matching Release yet (i.e. currently physically held).
    /// Used to tell a genuine OS auto-repeat burst (no Release in between) apart from two
    /// distinct human keypresses of the same key that merely land close together in time.
    keys_currently_held: std::collections::HashSet<String>,
    task_panel: TaskPanel,
    last_cleanup_check: Option<Instant>,
    pending_conflict_job: Option<(JobSpec, Vec<ConflictPair>, String, String)>,
    pending_job_submission: Vec<JobSpec>,
    // Search control fields
    last_search_input_time: Option<Instant>,
    search_dirty: bool,
    // Pattern rename debounce
    pattern_rename_dirty: bool,
    pattern_rename_last_changed: Option<Instant>,
    /// Cached (find, replace, use_regex, case_sensitive) waiting for debounce flush
    pattern_rename_pending: Option<(String, String, bool, bool)>,
    // Leap Navigation debounce
    leap_dirty: bool,
    last_leap_input_time: Option<Instant>,
    /// When the last spinner frame was drawn, so an in-flight job animates at
    /// `Display.SpinnerFrameMs` instead of forcing the main loop to spin at render
    /// speed. `None` whenever no job is active.
    last_spinner_frame: Option<Instant>,
    /// Set by Ctrl+L; consumed by the next `render()` call to force `terminal.clear()`
    /// before drawing. `terminal.draw()` alone is a diff against ratatui's own internal
    /// buffer — it can't detect (and so won't repaint) screen corruption written by an
    /// external process (e.g. a stray console message), since nothing in RWF's own state
    /// changed. `clear()` resets that internal buffer so the next draw repaints every cell.
    force_full_redraw: bool,
    /// Phase 7.15: pending diagnostic screen capture, consumed by the next `render()`.
    ///
    /// A request is a flag rather than an immediate capture because the screen
    /// only exists after `terminal.draw()`. Keeping the capture inside
    /// `render()` is also what preserves main-loop ownership of render state —
    /// no other thread ever reads the buffer.
    snapshot_request: Option<rwf_lib::diagnostics::SnapshotTrigger>,
    /// Phase 7.15: a stop was requested and the final snapshot is still pending.
    ///
    /// Stopping is two-step so the final capture shows the screen the user was
    /// looking at, not the report prompt that replaces it. The main loop pushes
    /// the prompt only once `snapshot_request` has been consumed by a render.
    pending_diag_report: bool,
}

/// Migemo status in the version lines when the user switched it off.
const MIGEMO_OFF: &str = "off (Search.UseMigemo)";

impl App {
    pub fn with_state_and_keybindings(
        state: AppState,
        _cwd_flag: bool,
        key_bindings: KeyBindings,
    ) -> Self {
        let backend = Arc::new(
            LocalFilesystemBackend::new().with_read_timeout(state.config.directory_read_timeout()),
        );
        // Only records the configured path: 7-Zip is loaded on a worker the first
        // time an archive job needs it.
        let archive_handler = Arc::new(MultiFormatArchiveHandler::with_sevenzip_library(
            state.config.archive.seven_zip_library_path(),
        ));
        let poll_pool = WorkerPool::new(
            rwf_lib::model::polling::POLL_POOL_WORKERS,
            Arc::clone(&backend),
            Arc::clone(&archive_handler),
        );
        let worker_pool = WorkerPool::new(
            state.config.worker_pool_size,
            backend,
            Arc::clone(&archive_handler),
        );
        let mut task_panel = TaskPanel::new();

        // Compact version info at startup
        for line in Self::build_version_info_compact(&state) {
            task_panel.add_log(line, crate::ui::task_panel::LogLevel::Info);
        }

        // A non-default layering mode changes what every list-type file means; say so.
        if state.config_layers.layering != rwf_lib::config_layers::ConfigLayering::Layered {
            task_panel.add_log(
                format!("Config: {}", state.config_layers.layering.label()),
                crate::ui::task_panel::LogLevel::Warn,
            );
        }

        // Warn immediately in the task panel for any config file that failed to parse
        use rwf_lib::config::ConfigLoadStatus;
        for r in &state.config_load_results {
            if let ConfigLoadStatus::Error(detail) = &r.status {
                let path_str = r.path.to_string_lossy();
                task_panel.add_log(
                    format!("[NG] {}: {}", path_str, detail),
                    crate::ui::task_panel::LogLevel::Fail,
                );
            }
        }

        // Check keybindings.json for duplicate keys (unless user config is ignored)
        if state.config_layers.layering.reads_user_files() {
            let kb_path = rwf_lib::config::ConfigManager::new()
                .keybindings_path()
                .to_path_buf();
            for warning in rwf_lib::check_keybindings_duplicates(&kb_path) {
                tracing::warn!("{}", warning);
                task_panel.add_log(warning, crate::ui::task_panel::LogLevel::Warn);
            }
        }

        // Log verbose info to session log so it's always discoverable
        for line in Self::build_version_info_verbose(&state) {
            tracing::info!("{}", line);
        }

        task_panel.add_log(
            "No active tasks".to_string(),
            crate::ui::task_panel::LogLevel::Info,
        );

        let mut app = Self {
            state,
            key_bindings,
            should_quit: false,
            should_exit_and_cd: false,
            worker_pool: Some(worker_pool),
            poll_pool: Some(poll_pool),
            archive_handler,
            last_key_press: None,
            keys_currently_held: std::collections::HashSet::new(),
            task_panel,
            last_cleanup_check: None,
            pending_conflict_job: None,
            pending_job_submission: Vec::new(),
            last_spinner_frame: None,
            last_search_input_time: None,
            search_dirty: false,
            pattern_rename_dirty: false,
            pattern_rename_last_changed: None,
            pattern_rename_pending: None,
            leap_dirty: false,
            last_leap_input_time: None,
            force_full_redraw: false,
            snapshot_request: None,
            pending_diag_report: false,
        };
        app.state.config.key_bindings = app.key_bindings.clone();
        app
    }

    fn build_version_info_compact(state: &AppState) -> Vec<String> {
        let version = env!("CARGO_PKG_VERSION");
        let git_hash = env!("GIT_HASH");
        let os = std::env::consts::OS;
        let arch = std::env::consts::ARCH;
        let log_path = state.log_manager.log_path().to_string_lossy().into_owned();
        let log_level = state.config.log_level.to_filter_string();
        let migemo = match state.search.migemo_engine_label() {
            _ if !state.config.search.use_migemo => MIGEMO_OFF,
            Some(label) if label == "built-in" => "available (built-in)",
            Some(_) => "available (C/Migemo)",
            None => "unavailable",
        };
        vec![
            format!("RWF v{} build {} | {}/{}", version, git_hash, os, arch),
            format!("Log [{}] {}", log_level, log_path),
            format!("Archives: ZIP, 7Z, TAR, TGZ, ISO | Migemo: {}", migemo),
        ]
    }

    fn build_version_info_verbose(state: &AppState) -> Vec<String> {
        let version = env!("CARGO_PKG_VERSION");
        let git_hash = env!("GIT_HASH");
        let os = std::env::consts::OS;
        let arch = std::env::consts::ARCH;
        let log_path = state.log_manager.log_path().to_string_lossy().into_owned();
        let log_level = state.config.log_level.to_filter_string();

        let migemo_line = match (
            state.search.migemo_dict_path(),
            state.search.migemo_engine_label(),
        ) {
            _ if !state.config.search.use_migemo => MIGEMO_OFF.to_string(),
            (Some(dict), Some(engine)) => format!("{dict} [{engine}]"),
            (None, Some(engine)) => format!("available [{engine}]"),
            _ => "unavailable".to_string(),
        };

        let mut lines = vec![
            format!("RWF v{} build {} | {}/{}", version, git_hash, os, arch),
            format!("Log: {}", log_path),
            format!("LogLevel: {} | Migemo: {}", log_level, migemo_line),
            "Archives: ZIP, 7Z, TAR, TGZ / Extract only: ISO".to_string(),
            format!("Config files ({}):", state.config_layers.layering.label()),
        ];

        use rwf_lib::config::ConfigLoadStatus;
        for r in &state.config_load_results {
            let path_str = r.path.to_string_lossy();
            let detail = r.detail().map(|d| format!("  ({d})")).unwrap_or_default();
            match &r.status {
                ConfigLoadStatus::Ok | ConfigLoadStatus::Default(_) => {
                    lines.push(format!(" [OK]      {path_str}{detail}"))
                }
                ConfigLoadStatus::Skipped(_) => {
                    lines.push(format!(" [Skipped] {path_str}{detail}"))
                }
                ConfigLoadStatus::Error(err) => {
                    lines.push(format!(" [NG]      {path_str}{detail}"));
                    lines.push(format!("           {}", err));
                }
            }
        }
        lines
    }

    fn log_version_info(&mut self) {
        for line in Self::build_version_info_compact(&self.state) {
            self.task_panel
                .add_log(line, crate::ui::task_panel::LogLevel::Info);
        }
    }

    fn log_version_info_verbose(&mut self) {
        for line in Self::build_version_info_verbose(&self.state) {
            self.task_panel
                .add_log(line, crate::ui::task_panel::LogLevel::Info);
        }
    }

    /// Job kinds that must run on the main thread and never reach the worker pool.
    ///
    /// `JobExecutor` rejects `SetClipboard` and `SuspendAndRun` outright ("reached
    /// worker pool unexpectedly"), and runs `ExecuteCustomFunction { suspend: true }`
    /// without ever handing over the terminal. All three are handled by the
    /// `pending_job_submission` drain in `run` instead.
    fn needs_main_thread(kind: &JobKind) -> bool {
        matches!(
            kind,
            JobKind::SetClipboard { .. }
                | JobKind::SuspendAndRun { .. }
                | JobKind::ExecuteCustomFunction { suspend: true, .. }
        )
    }

    /// Give a `ShellContextMenu` job the screen cell of the active pane's cursor row.
    ///
    /// The state handler cannot know pane geometry, so the menu would open at the mouse
    /// cursor. Must run on every path that hands a job to the pool: key-triggered jobs
    /// reach the pool from the `pending_job_submission` drain, not from `submit_job`.
    fn anchor_shell_menu(job_spec: &mut JobSpec) {
        if let JobKind::ShellContextMenu { anchor, .. } = &mut job_spec.kind {
            *anchor = crate::ui::active_cursor_anchor();
            tracing::info!(
                "[ContextMenu] pane cursor cell -> anchor={:?} (None = mouse cursor)",
                anchor
            );
        }
    }

    /// The one way a `JobSpec` produced outside the drain loop becomes running work.
    ///
    /// Submitting straight to the pool is what broke every clip menu: the main-thread
    /// interception lives in `run`'s drain, so anything bypassing it hits the
    /// executor's rejection arms. Queueing instead costs one main-loop tick.
    fn submit_job(&mut self, mut job_spec: JobSpec) {
        Self::anchor_shell_menu(&mut job_spec);
        if Self::needs_main_thread(&job_spec.kind) {
            // Not registered with `state.jobs` here: the drain runs these inline and
            // never emits a `CompleteJob`, so a registration would never be cleared.
            self.pending_job_submission.push(job_spec);
            return;
        }
        // A pane read registers as a quiet background job, so its tab spins while it
        // runs (Phase 7.22 §2). Every read reaches the pool through here.
        self.state.track_directory_read(&job_spec);
        self.state.jobs.start_job(job_spec.clone());
        let pool = if job_spec.origin == rwf_lib::job::JobOrigin::Poll {
            self.poll_pool.as_ref()
        } else {
            self.worker_pool.as_ref()
        };
        if let Some(pool) = pool {
            pool.submit_job(job_spec);
        }
    }

    /// Send `PollTick` when a visible pane is due and submit the polls it asks for
    /// (Phase 7.5 D5). The tick is sent only when something is due, so an idle loop
    /// does not record a transition per iteration. Returns whether a poll started.
    fn poll_if_due(&mut self, now: Instant) -> bool {
        if self.state.poll_due_in(now) != Some(Duration::ZERO) {
            return false;
        }
        let jobs = rwf_lib::state::update_state(
            &mut self.state,
            rwf_lib::state::Transition::PollTick { now },
        )
        .jobs_to_start;
        let started = !jobs.is_empty();
        for job in jobs {
            self.submit_job(job);
        }
        started
    }

    /// Ask a worker for the child counts of the directory under the cursor, when the
    /// SideBySide viewer is showing its preview and we do not already have them.
    ///
    /// The preview used to count inline in `render_ui_inner`, so a cursor resting on a
    /// directory on an unreachable mount blocked the draw path itself.
    fn prefetch_dir_preview_counts(&mut self) {
        use rwf_lib::model::ViewerLayout;
        if self.state.viewer.is_none()
            || self.state.ui.layout.viewer_layout != ViewerLayout::SideBySide
        {
            return;
        }
        let anchor = self.state.ui.layout.viewer_anchor_pane;
        let tab = self.state.current_tab();
        let pane = match anchor {
            rwf_lib::model::ActivePane::Left => &tab.left_pane,
            rwf_lib::model::ActivePane::Right => &tab.right_pane,
        };
        let Some(entry) = pane.current_entry() else {
            return;
        };
        if !entry.is_dir {
            return;
        }
        let location = entry.location.clone();
        if self.state.dir_preview_counts.contains_key(&location) {
            return;
        }
        // Already asked — the answer is on its way.
        let in_flight = self.state.jobs.active.values().any(|j| {
            matches!(
                &j.spec.kind,
                JobKind::CountDirectoryEntries { location: l } if *l == location
            )
        });
        if in_flight {
            return;
        }
        self.submit_job(JobSpec::new(JobKind::CountDirectoryEntries { location }));
    }

    /// Copy `text`, reporting the outcome where the user is looking.
    ///
    /// The session log alone was not feedback: every other job reports into the task
    /// panel, and a clip that says nothing is indistinguishable from the failure this
    /// replaced.
    fn run_clipboard_job(&mut self, text: &str) {
        let backend = self.state.config.clipboard.backend;
        let chars = text.chars().count();
        let stamp = chrono::Local::now().format("[%H:%M:%S]");
        let (line, level) = match rwf_lib::clipboard::set_text(text, backend) {
            Ok(via) => {
                let msg = format!("Copied {chars} chars to clipboard ({via})");
                self.state.log_manager.info(msg.clone());
                (
                    format!("{stamp} {msg}"),
                    crate::ui::task_panel::LogLevel::Info,
                )
            }
            Err(e) => {
                let msg = format!("Clipboard copy failed: {e}");
                self.state.log_manager.error(msg.clone());
                (
                    format!("{stamp} {msg}"),
                    crate::ui::task_panel::LogLevel::Fail,
                )
            }
        };
        self.task_panel.add_log(line, level);
        let h = self.state.ui.layout.task_panel_height;
        self.task_panel.scroll_to_end(h);
    }

    fn trigger_initial_directory_reads(&mut self) {
        let mut jobs: Vec<JobSpec> = Vec::new();
        for tab_index in 0..self.state.tabs.tabs.len() {
            let tab_id = self.state.tabs.tabs[tab_index].id;
            let left_loc = self.state.tabs.tabs[tab_index]
                .left_pane
                .current_location
                .clone();
            let right_loc = self.state.tabs.tabs[tab_index]
                .right_pane
                .current_location
                .clone();

            let job_l = JobSpec::new(JobKind::ReadDirectory { location: left_loc })
                .with_requesting_pane(tab_id, rwf_lib::model::ActivePane::Left)
                .with_origin(rwf_lib::job::JobOrigin::SessionRestore);
            self.state.tabs.tabs[tab_index].left_pane.is_loading = true;
            self.state.tabs.tabs[tab_index].left_pane.active_job_id = Some(job_l.id);
            jobs.push(job_l);

            let job_r = JobSpec::new(JobKind::ReadDirectory {
                location: right_loc,
            })
            .with_requesting_pane(tab_id, rwf_lib::model::ActivePane::Right)
            .with_origin(rwf_lib::job::JobOrigin::SessionRestore);
            self.state.tabs.tabs[tab_index].right_pane.is_loading = true;
            self.state.tabs.tabs[tab_index].right_pane.active_job_id = Some(job_r.id);
            jobs.push(job_r);
        }
        // Submitted after the loop so this shares `submit_job` with every other
        // caller rather than holding a `worker_pool` borrow across `&mut self`.
        for job in jobs {
            self.submit_job(job);
        }
    }

    /// Hand the console to a child process: the inverse of
    /// [`reclaim_terminal_modes`](Self::reclaim_terminal_modes). Focus reporting goes
    /// off too — the child must not receive our focus escape sequences as input.
    fn release_terminal_modes() {
        let _ = crossterm::execute!(std::io::stdout(), crossterm::event::DisableFocusChange);
        let _ = crossterm::terminal::disable_raw_mode();
        let _ = crossterm::execute!(std::io::stdout(), crossterm::terminal::LeaveAlternateScreen);
    }

    /// Put the terminal back into rwf's modes: raw input, alternate screen, focus
    /// reporting. Each call is idempotent, so this is safe when nothing was lost —
    /// which is what lets Ctrl+L use it unconditionally. A child that shared the
    /// console (a custom function run without `Suspend`) can leave the alternate
    /// screen and reset the console input mode on exit; the caller then clears so
    /// the next frame repaints every cell.
    fn reclaim_terminal_modes() {
        let _ = crossterm::terminal::enable_raw_mode();
        let _ = crossterm::execute!(std::io::stdout(), crossterm::terminal::EnterAlternateScreen);
        let _ = crossterm::execute!(std::io::stdout(), crossterm::event::EnableFocusChange);
    }

    /// Run a custom function with the terminal handed over to it, returning its stdout.
    ///
    /// rwf leaves the alternate screen and drops raw mode so the child owns the console,
    /// then restores both. **stdin and stderr are inherited, stdout is piped**: a TUI
    /// picker such as fzf draws its interface on stderr and prints the selection on
    /// stdout, so this split is what lets a full-screen picker be both interactive and
    /// consumable by `PipeToAction`.
    fn run_suspended(
        terminal: &mut ratatui::Terminal<ratatui::backend::CrosstermBackend<std::io::Stdout>>,
        command: &str,
        working_dir: &rwf_lib::model::Location,
        shell: Option<&str>,
    ) -> Result<String, String> {
        use std::process::Stdio;

        Self::release_terminal_modes();

        let mut cmd = Self::shell_command(command, shell);
        if let rwf_lib::model::Location::Local(dir) = working_dir {
            cmd.current_dir(dir);
        }
        let outcome = cmd
            .stdin(Stdio::inherit())
            .stderr(Stdio::inherit())
            .stdout(Stdio::piped())
            .output();

        // Restore before interpreting the result, so an error still leaves a usable screen.
        Self::reclaim_terminal_modes();
        let _ = terminal.clear();

        match outcome {
            Ok(out) => {
                let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
                // A picker the user cancelled exits non-zero with no output; that is a
                // normal outcome, not a failure worth an error line.
                if out.status.success() || !stdout.trim().is_empty() {
                    Ok(stdout)
                } else {
                    Err(format!("command exited with {}", out.status))
                }
            }
            Err(e) => Err(format!("cannot run '{command}': {e}")),
        }
    }

    /// Build the shell invocation for a custom-function command string.
    /// Mirrors the worker-pool path in `rwf-lib/src/job/job_executor.rs`, including
    /// `cmd /D /C` (see docs/IMPLICIT_CONTRACTS.md) and `raw_arg` so cmd.exe's own
    /// quoting rules are not corrupted by Rust's escaping.
    fn shell_command(command: &str, shell: Option<&str>) -> std::process::Command {
        let (program, arg, is_cmd) = match shell {
            Some("bash") => ("bash", "-c", false),
            Some("zsh") => ("zsh", "-c", false),
            Some("powershell") | Some("powershell.exe") => ("powershell", "-Command", false),
            Some("cmd") | Some("cmd.exe") => ("cmd", "/C", true),
            _ => {
                #[cfg(target_os = "windows")]
                {
                    ("cmd", "/C", true)
                }
                #[cfg(not(target_os = "windows"))]
                {
                    ("sh", "-c", false)
                }
            }
        };
        let mut cmd = std::process::Command::new(program);
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            if is_cmd {
                cmd.raw_arg("/D").raw_arg("/C").raw_arg(command);
            } else {
                cmd.arg(arg).arg(command);
            }
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = is_cmd;
            cmd.arg(arg).arg(command);
        }
        cmd
    }

    pub fn should_output_directory(&self) -> bool {
        self.should_exit_and_cd
    }
    pub fn get_exit_directory_public(&self) -> String {
        self.state.active_pane().current_location.display_path()
    }

    fn has_active_jobs(&self) -> bool {
        // A background poll is invisible (Phase 7.5 D11): it must not keep the spinner
        // redrawing every frame.
        let active = self
            .state
            .jobs
            .active
            .values()
            .any(|job| job.spec.origin != rwf_lib::job::JobOrigin::Poll);
        let background = self
            .state
            .background_jobs
            .get_active_jobs()
            .next()
            .is_some();
        if active || background {
            tracing::debug!(
                "[AppLoop] has_active_jobs=true (active={}, background={})",
                active,
                background
            );
        } else {
            tracing::debug!(
                "[AppLoop] has_active_jobs=false (active_count={})",
                self.state.jobs.active.len()
            );
        }
        active || background
    }

    pub async fn run(&mut self, terminal: &mut Terminal<CrosstermBackend<Stdout>>) -> Result<()> {
        // Phase 7.15: announce an already-running session (currently only the
        // RWF_DIAGNOSTICS env trigger, which fires before the App exists) so the
        // task panel carries a record of it alongside the persistent badge.
        // A session may already be running: the RWF_DIAGNOSTICS env trigger
        // fires in main() before the App exists. Key-triggered sessions do this
        // same work in `toggle_diagnostic_session`.
        if let Some(paths) = rwf_lib::diagnostics::current_session() {
            self.task_panel.add_pending_log(format!(
                "[DIAG] Recording diagnostic session to {}",
                paths.dir.display()
            ));
            self.record_effective_config();
            // Capture the starting screen and state. The event stream is a
            // sequence of deltas, so without this the transitions that follow
            // cannot be resolved to absolute state.
            self.request_snapshot(rwf_lib::diagnostics::SnapshotTrigger::Start);
        }

        self.trigger_initial_directory_reads();
        // Phase 7.5 D10a: background polling keys Unix paths by mount point. Windows
        // keys by drive letter or share, straight from the path.
        #[cfg(unix)]
        self.submit_job(JobSpec::new(JobKind::LoadMountTable));

        // Initial render
        let mut ui_needs_update = true;

        loop {
            if ui_needs_update {
                self.render(terminal)?;
                ui_needs_update = false;
            }

            // Set by step 4 when the spinner wants a frame that is not due yet.
            let mut spinner_due_in: Option<Duration> = None;

            // Phase 7.15: the final snapshot has now been consumed by a render,
            // so the capture shows the pre-prompt screen. Only now stop
            // recording and put the report prompt up — stopping first keeps
            // the typed report out of the bundle as a stream of keystrokes.
            if self.pending_diag_report && self.snapshot_request.is_none() {
                self.pending_diag_report = false;
                if self.state.config.diagnostics.prompt_for_report {
                    // Phase 7.17: multi-line so a report isn't squeezed onto
                    // one line (dogfooding on 2026-08-11 produced a 76-byte
                    // one-line report with a mid-sentence backspace visible
                    // in the recorded event stream — the box invited far
                    // less than the reporter had to say).
                    if rwf_lib::diagnostics::stop_session_awaiting_report().is_some() {
                        self.state
                            .dialogs
                            .push(rwf_lib::dialog::Dialog::multiline_input(
                                DIAGNOSTIC_REPORT_DIALOG_TITLE,
                                "What happened? (problem / expected behaviour)",
                                "",
                            ));
                    }
                    ui_needs_update = true;
                } else {
                    self.finish_diagnostic_session(None);
                    ui_needs_update = true;
                }
            }

            // 1. Process background events from workers
            let leap_active_pane_was_loading = if self.state.ui.mode == rwf_lib::model::UIMode::Leap
            {
                let ap = self.state.ui.active_pane;
                let tab = self.state.current_tab();
                match ap {
                    rwf_lib::model::ActivePane::Left => tab.left_pane.is_loading,
                    rwf_lib::model::ActivePane::Right => tab.right_pane.is_loading,
                }
            } else {
                false
            };

            let mut results = match self.worker_pool {
                Some(ref mut pool) => process_pending_events(pool, &mut self.state),
                None => Vec::new(),
            };
            if let Some(ref mut pool) = self.poll_pool {
                results.extend(process_pending_events(pool, &mut self.state));
            }
            if self.apply_worker_results(&results) {
                ui_needs_update = true;
            }

            // 1b. Background polling (Phase 7.5): after completions, so a poll that just
            // finished has scheduled its pane's next one.
            self.poll_if_due(Instant::now());

            // A pane read still running after the quiet period gets its task-panel line
            // now (Phase 7.22 §2.3): the read stuck on a dead share is the one the user
            // needs to see, and a local read is long finished by then.
            let quiet_due = self.state.quiet_jobs_due();
            if !quiet_due.is_empty() {
                let announced = rwf_lib::state::update_state(
                    &mut self.state,
                    rwf_lib::state::Transition::AnnounceQuietJobs { job_ids: quiet_due },
                );
                for log_msg in announced.task_panel_logs {
                    self.task_panel.add_pending_log(log_msg);
                }
                ui_needs_update = true;
            }

            // Re-apply leap filter immediately after active pane finishes loading a directory.
            if leap_active_pane_was_loading && self.state.ui.mode == rwf_lib::model::UIMode::Leap {
                let ap = self.state.ui.active_pane;
                let tab = self.state.current_tab();
                let now_loading = match ap {
                    rwf_lib::model::ActivePane::Left => tab.left_pane.is_loading,
                    rwf_lib::model::ActivePane::Right => tab.right_pane.is_loading,
                };
                if !now_loading {
                    self.perform_leap_filter();
                    self.leap_dirty = false;
                    self.last_leap_input_time = None;
                    ui_needs_update = true;
                }
            }

            // 2. Process pending job submissions (from transitions)
            let pending_jobs: Vec<JobSpec> = self.pending_job_submission.drain(..).collect();
            if !pending_jobs.is_empty() {
                ui_needs_update = true;
            }
            for mut job_spec in pending_jobs {
                Self::anchor_shell_menu(&mut job_spec);
                // SuspendAndRun: hand the terminal to the editor, then resume.
                // Must happen on the main thread before any pool interaction.
                if let JobKind::SuspendAndRun { program, args } = &job_spec.kind {
                    Self::release_terminal_modes();
                    let _ = std::process::Command::new(program).args(args).status();
                    Self::reclaim_terminal_modes();
                    let _ = terminal.clear();
                    continue;
                }

                // SetClipboard: main thread, because the OSC 52 fallback writes an
                // escape sequence to the terminal we own. Sub-millisecond, so there is
                // nothing to gain from handing it to the pool.
                if let JobKind::SetClipboard { text } = &job_spec.kind {
                    let text = text.clone();
                    self.run_clipboard_job(&text);
                    ui_needs_update = true;
                    continue;
                }

                // ExecuteCustomFunction with Suspend: like SuspendAndRun above, but the
                // child's stdout is captured so PipeToAction can consume it. stdin and
                // stderr stay inherited — a TUI picker like fzf draws on stderr and
                // writes its selection to stdout, which is exactly this split.
                if let JobKind::ExecuteCustomFunction {
                    command,
                    working_dir,
                    shell,
                    suspend: true,
                    ..
                } = &job_spec.kind
                {
                    let output =
                        Self::run_suspended(terminal, command, working_dir, shell.as_deref());
                    // Re-enter the normal completion path so PipeToAction, pane refresh
                    // and task-panel logging all behave exactly as for a pooled job.
                    self.state.jobs.start_job(job_spec.clone());
                    let result = match output {
                        Ok(stdout) => rwf_lib::job::OpResult::Success(
                            rwf_lib::job::SuccessData::CustomFunctionOutput(stdout),
                        ),
                        Err(e) => rwf_lib::job::OpResult::Failed(e),
                    };
                    let update = rwf_lib::state::update_state(
                        &mut self.state,
                        rwf_lib::state::Transition::CompleteJob {
                            job_id: job_spec.id,
                            result,
                        },
                    );
                    // Safe to push: `pending_jobs` is a drained snapshot, so this vec is
                    // empty and the next tick picks these up.
                    for job in update.jobs_to_start {
                        self.pending_job_submission.push(job);
                    }
                    ui_needs_update = true;
                    continue;
                }

                if let Some(ref pool) = self.worker_pool {
                    match &job_spec.kind {
                        JobKind::Copy { sources, dest } | JobKind::Move { sources, dest } => {
                            let conflicts = pool.detect_conflicts(sources, dest).await;
                            if conflicts.is_empty() {
                                let job_name = match &job_spec.kind {
                                    JobKind::Copy { sources, .. } => {
                                        format!("Copy ({} files)", sources.len())
                                    }
                                    JobKind::Move { sources, .. } => {
                                        format!("Move ({} files)", sources.len())
                                    }
                                    _ => "File Op".to_string(),
                                };
                                self.state.background_jobs.start_job(
                                    job_name.clone(),
                                    job_name.clone(),
                                    self.state.current_tab().id,
                                    String::new(),
                                    job_spec.clone(),
                                );
                                self.state.jobs.start_job(job_spec.clone());
                                // "Started" is logged solely by Transition::JobStarted
                                // once the worker pool picks the job up — don't
                                // duplicate it here.
                                pool.submit_job(job_spec);
                            } else {
                                let job_name = match &job_spec.kind {
                                    JobKind::Copy { sources, .. } => {
                                        format!("Copy ({} files)", sources.len())
                                    }
                                    JobKind::Move { sources, .. } => {
                                        format!("Move ({} files)", sources.len())
                                    }
                                    _ => "File Op".to_string(),
                                };
                                let op_name = match &job_spec.kind {
                                    JobKind::Move { .. } => "Move",
                                    _ => "Copy",
                                };
                                self.pending_conflict_job =
                                    Some((job_spec, conflicts.clone(), job_name.clone(), job_name));
                                self.state
                                    .dialogs
                                    .push(rwf_lib::dialog::Dialog::file_conflict(
                                        conflicts,
                                        0,
                                        self.state.config.text_input.edit_mode,
                                        op_name,
                                    ));
                            }
                        }
                        _ => {
                            tracing::info!(
                                "[AppLoop] Submitting pending job: id={:?}, kind={:?}",
                                job_spec.id,
                                job_spec.kind
                            );
                            // For ReadDirectory jobs, track active_job_id so CompleteJob can validate ownership.
                            // ChangeLocation/NavigateHistory set is_loading=true but cannot set active_job_id
                            // (job is submitted here, not in the state handler), so we set it now.
                            if let JobKind::ReadDirectory { .. } = &job_spec.kind {
                                if let Some((req_tab_id, req_pane)) = job_spec.requesting_pane {
                                    if let Some(tab) =
                                        self.state.tabs.tabs.iter_mut().find(|t| t.id == req_tab_id)
                                    {
                                        match req_pane {
                                            rwf_lib::model::ActivePane::Left => {
                                                tab.left_pane.active_job_id = Some(job_spec.id)
                                            }
                                            rwf_lib::model::ActivePane::Right => {
                                                tab.right_pane.active_job_id = Some(job_spec.id)
                                            }
                                        }
                                    }
                                }
                            }
                            self.state.jobs.start_job(job_spec.clone());
                            pool.submit_job(job_spec);
                        }
                    }
                }
            }

            // 3. Process logs
            if self.task_panel.pending_log_count() > 0 {
                self.task_panel
                    .process_pending_logs(self.state.config.job_manager.max_task_panel_log_lines);
                let h = self.state.ui.layout.task_panel_height;
                self.task_panel.scroll_to_end(h);
                ui_needs_update = true;
            }

            // 4. Redraw while jobs are active so the spinner (wall-clock based) animates.
            //
            // Rate-limited to the spinner's own frame interval. Setting
            // `ui_needs_update` unconditionally here forced the timeout below to zero
            // on every iteration, so the loop never slept for as long as any job was
            // running — diagnostic bundle 20260910-203646 recorded 1292 renders and
            // *zero* `Wake` events across an 8.4 s network-share timeout (~154 fps of
            // pure spin). The spinner only advances every `spinner_frame_ms`.
            if self.has_active_jobs() {
                let frame =
                    Duration::from_millis(self.state.config.display.spinner_frame_ms.max(1));
                match self.last_spinner_frame {
                    Some(drawn) if drawn.elapsed() < frame => {
                        // Sleep until the frame is actually due instead of spinning.
                        spinner_due_in = Some(frame - drawn.elapsed());
                    }
                    _ => {
                        self.last_spinner_frame = Some(Instant::now());
                        ui_needs_update = true;
                    }
                }
            } else {
                self.last_spinner_frame = None;
            }

            // 4b. Keep the SideBySide directory preview's counts warm, off the
            // draw path. Cheap and idempotent: it returns immediately unless the
            // cursor is on a directory whose counts are neither known nor pending.
            self.prefetch_dir_preview_counts();

            // 5. Search Mode Timer-Only Trigger
            if self.state.ui.mode == rwf_lib::model::UIMode::Search && self.search_dirty {
                if let Some(last_input) = self.last_search_input_time {
                    let debounce =
                        Duration::from_millis(self.state.config.search.search_debounce_ms);
                    if last_input.elapsed() >= debounce {
                        self.perform_incremental_search();
                        self.search_dirty = false;
                        self.last_search_input_time = None;
                        ui_needs_update = true;
                    }
                }
            }

            // 5b. Pattern Rename Debounce Flush
            if self.pattern_rename_dirty {
                if let Some(last_changed) = self.pattern_rename_last_changed {
                    let debounce =
                        Duration::from_millis(self.state.config.search.pattern_rename_debounce_ms);
                    if last_changed.elapsed() >= debounce {
                        if let Some((f, r, ur, cs)) = self.pattern_rename_pending.take() {
                            rwf_lib::state::update_state(
                                &mut self.state,
                                rwf_lib::state::Transition::UpdatePatternRenameFields {
                                    find: f,
                                    replace: r,
                                    use_regex: ur,
                                    case_sensitive: cs,
                                },
                            );
                        }
                        self.pattern_rename_dirty = false;
                        self.pattern_rename_last_changed = None;
                        ui_needs_update = true;
                    }
                }
            }

            // 5c. Leap Mode Debounce Flush
            if self.state.ui.mode == rwf_lib::model::UIMode::Leap && self.leap_dirty {
                if let Some(last_input) = self.last_leap_input_time {
                    let debounce_ms = self.state.config.jump_nav.leap_debounce_ms;
                    if last_input.elapsed() >= Duration::from_millis(debounce_ms) {
                        self.perform_leap_filter();
                        self.leap_dirty = false;
                        self.last_leap_input_time = None;
                        ui_needs_update = true;
                    }
                }
            }

            // 6. Cleanup
            if self
                .last_cleanup_check
                .is_none_or(|l| l.elapsed() >= Duration::from_secs(5))
            {
                self.state.background_jobs.cleanup_expired_jobs();
                self.last_cleanup_check = Some(Instant::now());
            }

            // 7. Adaptive Sleep (Next Wakeup Calculation)
            let mut next_wakeup = Duration::from_secs(1); // Default safety poll

            if self.search_dirty {
                if let Some(last_input) = self.last_search_input_time {
                    let debounce =
                        Duration::from_millis(self.state.config.search.search_debounce_ms);
                    next_wakeup = next_wakeup.min(debounce.saturating_sub(last_input.elapsed()));
                }
            }

            if self.pattern_rename_dirty {
                if let Some(last_changed) = self.pattern_rename_last_changed {
                    let debounce =
                        Duration::from_millis(self.state.config.search.pattern_rename_debounce_ms);
                    next_wakeup = next_wakeup.min(debounce.saturating_sub(last_changed.elapsed()));
                }
            }

            if self.leap_dirty {
                if let Some(last_input) = self.last_leap_input_time {
                    let debounce_ms = self.state.config.jump_nav.leap_debounce_ms;
                    let debounce = Duration::from_millis(debounce_ms);
                    next_wakeup = next_wakeup.min(debounce.saturating_sub(last_input.elapsed()));
                }
            }

            // Poll frequently while any pane is still loading so completion events
            // are picked up promptly. Interval is configurable for slow machines.
            let any_pane_loading = self
                .state
                .tabs
                .tabs
                .iter()
                .any(|t| t.left_pane.is_loading || t.right_pane.is_loading);
            if any_pane_loading {
                let poll_ms = self.state.config.job_manager.loading_poll_interval_ms;
                next_wakeup = next_wakeup.min(Duration::from_millis(poll_ms));
            }

            // Wake when the next pane is due for a poll, and promptly while a poll runs so
            // its result is picked up without waiting out the safety interval.
            if let Some(due) = self.state.poll_due_in(Instant::now()) {
                next_wakeup = next_wakeup.min(due);
            }
            if self.state.poll_in_flight() {
                let poll_ms = self.state.config.job_manager.loading_poll_interval_ms;
                next_wakeup = next_wakeup.min(Duration::from_millis(poll_ms));
            }

            // If UI needs update, render immediately without blocking
            if ui_needs_update {
                next_wakeup = Duration::from_millis(0);
            } else if let Some(due) = spinner_due_in {
                // Wake exactly when the next spinner frame is due, no sooner.
                next_wakeup = next_wakeup.min(due);
            }

            tracing::debug!(
                "[AppLoop] Adaptive poll timeout: {}ms",
                next_wakeup.as_millis()
            );

            // Phase 7.15: the highest-value event in the feature. Recorded only
            // when the loop is actually about to sleep — while `ui_needs_update`
            // is set the timeout is zero and the loop spins, which would flood
            // the stream without saying anything. An oversized `next_wakeup_ms`
            // here is the signature of a job completion that failed to shorten
            // the poll (see plan/7.15.diagnostic_report.md §1.5).
            if !next_wakeup.is_zero() {
                let active_jobs = self.state.jobs.active.len();
                rwf_lib::diagnostics::observe(|| rwf_lib::diagnostics::DiagnosticEvent::Wake {
                    next_wakeup_ms: next_wakeup.as_millis() as u64,
                    any_pane_loading,
                    active_jobs,
                });
            }

            // Wait for events OR timeout
            if self.handle_events(next_wakeup)? {
                ui_needs_update = true;
            }

            if self.should_quit {
                // Phase 7.15: capture the final screen before teardown. Must
                // render once more — `snapshot_request` is only consumed inside
                // `render()`, and the loop is about to break.
                if rwf_lib::diagnostics::is_active() {
                    self.request_snapshot(rwf_lib::diagnostics::SnapshotTrigger::Final);
                    if let Err(e) = self.render(terminal) {
                        tracing::warn!("[DIAG] final snapshot render failed: {e}");
                    }
                }

                if let Err(e) = self.state.save_session() {
                    error!("Save session failed: {}", e);
                }
                let active_ids: Vec<_> = self
                    .state
                    .background_jobs
                    .get_active_jobs()
                    .map(|j| j.id.uuid)
                    .collect();
                for id in active_ids {
                    self.state.background_jobs.cancel_job(id);
                }
                // Bounded: a worker stuck in an unreachable SMB listing ignores
                // the cancel above and would otherwise freeze quit for ~20 s.
                let worker_pool = self.worker_pool.take();
                let poll_pool = self.poll_pool.take();
                tokio::join!(
                    async {
                        if let Some(pool) = worker_pool {
                            pool.shutdown_within(QUIT_GRACE).await;
                        }
                    },
                    async {
                        if let Some(pool) = poll_pool {
                            pool.shutdown_within(QUIT_GRACE).await;
                        }
                    },
                );
                break;
            }
        }
        Ok(())
    }

    fn handle_events(&mut self, timeout: Duration) -> Result<bool> {
        let mut any_event = false;
        // Block until input OR timeout
        if event::poll(timeout)? {
            // Read ALL pending events to clear queue
            loop {
                if self.handle_terminal_event(event::read()?) {
                    any_event = true;
                }

                if !event::poll(Duration::from_millis(0))? {
                    break;
                }
            }
        }
        Ok(any_event)
    }

    /// Handle one terminal event. Returns whether the screen needs redrawing.
    fn handle_terminal_event(&mut self, ev: Event) -> bool {
        match ev {
            // Release is observed too (not just Press) so the repeat-debounce can tell a
            // genuine held key apart from two distinct fast keypresses.
            Event::Key(key) => {
                matches!(
                    key.kind,
                    crossterm::event::KeyEventKind::Press | crossterm::event::KeyEventKind::Release
                ) && self.handle_key_event(key)
            }
            Event::Resize(_, _) => {
                // Recalculate task panel view on terminal resize
                let h = self.state.ui.layout.task_panel_height;
                self.task_panel.scroll_to_end(h);
                true
            }
            // Phase 7.5 D17: the user may have just changed files in another window. The
            // next loop pass polls; nothing to redraw yet.
            Event::FocusGained => {
                rwf_lib::state::update_state(
                    &mut self.state,
                    rwf_lib::state::Transition::TerminalFocusGained,
                );
                false
            }
            _ => false,
        }
    }

    /// Decides whether a keypress should be processed or dropped as a repeat/debounce.
    ///
    /// A `Release` always clears the held-key marker and is never itself processed. For a
    /// `Press`, if no `Release` for this key was seen since its last `Press` (i.e. the OS is
    /// still delivering the same physical key-down as a repeat burst), the configured
    /// delay/rate throttle applies. If a `Release` *was* seen — meaning this is a distinct
    /// keypress rather than a continued hold — it is always accepted immediately, regardless
    /// of how soon it follows the previous press of the same key.
    fn should_process_key_repeat(
        &mut self,
        key_string: &str,
        kind: crossterm::event::KeyEventKind,
        now: Instant,
    ) -> bool {
        if kind == crossterm::event::KeyEventKind::Release {
            self.keys_currently_held.remove(key_string);
            return false;
        }

        let is_new_press = self.keys_currently_held.insert(key_string.to_string());
        if is_new_press {
            self.last_key_press = Some((key_string.to_string(), now, false));
            return true;
        }

        if let Some((last_key, last_time, is_repeating)) = &self.last_key_press {
            if last_key == key_string {
                let elapsed = now.duration_since(*last_time);
                if *is_repeating {
                    if elapsed < Duration::from_millis(self.state.config.key_repeat_rate_ms as u64)
                    {
                        return false;
                    }
                    self.last_key_press = Some((key_string.to_string(), now, true));
                } else {
                    if elapsed < Duration::from_millis(self.state.config.key_repeat_delay_ms as u64)
                    {
                        return false;
                    }
                    self.last_key_press = Some((key_string.to_string(), now, true));
                }
            } else {
                self.last_key_press = Some((key_string.to_string(), now, false));
            }
        } else {
            self.last_key_press = Some((key_string.to_string(), now, false));
        }
        true
    }

    fn handle_key_event(&mut self, key: crossterm::event::KeyEvent) -> bool {
        // A Release only updates the held-key bookkeeping (see should_process_key_repeat) so
        // the next Press of the same key can be told apart from an OS auto-repeat burst. It
        // must never itself trigger an action (redraw, dialog input, dispatch, etc).
        if key.kind == crossterm::event::KeyEventKind::Release {
            let key_string = rwf_lib::keybindings::format_key_event(&key);
            self.should_process_key_repeat(&key_string, key.kind, Instant::now());
            return false;
        }

        // Ctrl+L: force full redraw (works in any mode). Setting force_full_redraw makes
        // the next render() call re-assert rwf's terminal modes and terminal.clear()
        // before drawing — a plain re-render alone is a diff against ratatui's own buffer
        // and can't repaint corruption an external process wrote to the screen, since
        // nothing in RWF's own state changed. The modes matter when that process also
        // left the alternate screen or reset the console input mode.
        if key.code == crossterm::event::KeyCode::Char('l')
            && key
                .modifiers
                .contains(crossterm::event::KeyModifiers::CONTROL)
        {
            self.force_full_redraw = true;
            return true;
        }

        // Ctrl+W: emergency viewer escape (hardcoded, works regardless of mode or dialog state).
        // Cancels any in-progress viewer loading job and closes the viewer immediately.
        // Useful when the viewer appears stuck or unresponsive.
        if key.code == crossterm::event::KeyCode::Char('w')
            && key
                .modifiers
                .contains(crossterm::event::KeyModifiers::CONTROL)
            && self.state.viewer.is_some()
        {
            rwf_lib::state::update_state(&mut self.state, Transition::CloseViewer);
            return true;
        }

        let key_string = rwf_lib::keybindings::format_key_event(&key);
        tracing::info!(
            "[KEY] code={:?} modifiers={:?} kind={:?} formatted={:?}",
            key.code,
            key.modifiers,
            key.kind,
            key_string
        );
        let now = Instant::now();

        if !self.should_process_key_repeat(&key_string, key.kind, now) {
            return false;
        }

        // Phase 7.15: recorded after debounce so the stream contains only keys
        // that were actually acted on. A `Key` with no `Transition` following it
        // before the next event is exactly the "I pressed X and nothing
        // happened" report this feature exists to capture.
        rwf_lib::diagnostics::observe(|| rwf_lib::diagnostics::DiagnosticEvent::Key {
            key: key_string.clone(),
            mode: format!("{:?}", self.state.ui.mode),
            dialog: self.state.dialogs.current().map(|d| d.title.clone()),
        });

        // Diagnostic keys are global: checked before dialog input so a snapshot
        // can be taken while a dialog is up. See `handle_diagnostic_key`.
        if self.handle_diagnostic_key(&key_string) {
            return true;
        }

        // 1. Dialog handling
        if let Some(dialog) = self.state.dialogs.current_mut() {
            tracing::info!("[KEY] consumed by dialog: {:?}", dialog.title);
            match crate::ui::dialog::handle_dialog_input(dialog, key, Some(&self.state.search)) {
                crate::ui::dialog::DialogAction::Cancel => {
                    // Phase 7.15: dismissing the report prompt must still close
                    // the session. The bundle is already largely on disk and the
                    // user has done the reproduction work; leaving the session
                    // silently recording would be the worst of both.
                    let is_diag_report = dialog.title == DIAGNOSTIC_REPORT_DIALOG_TITLE;

                    if let rwf_lib::dialog::DialogContent::FileConflict { .. } = &dialog.content {
                        self.pending_conflict_job = None;
                    }
                    if let rwf_lib::dialog::DialogContent::PatternRename { .. } = &dialog.content {
                        self.pattern_rename_dirty = false;
                        self.pattern_rename_last_changed = None;
                        self.pattern_rename_pending = None;
                    }
                    let loading_job = match &dialog.content {
                        rwf_lib::dialog::DialogContent::JumpToFile(
                            rwf_lib::dialog::JumpToFileDialog { loading_job_id, .. },
                        ) => *loading_job_id,
                        rwf_lib::dialog::DialogContent::JumpToPath(
                            rwf_lib::dialog::JumpToPathDialog { loading_job_id, .. },
                        ) => *loading_job_id,
                        rwf_lib::dialog::DialogContent::DriveSelection(
                            rwf_lib::dialog::DriveSelectionDialog { loading_job_id, .. },
                        ) => *loading_job_id,
                        _ => None,
                    };
                    if let Some(job_id) = loading_job {
                        self.state.jobs.request_cancel(job_id);
                    }
                    let is_menu_dialog = matches!(
                        &dialog.content,
                        rwf_lib::dialog::DialogContent::CustomFunctionMenu { .. }
                    );
                    self.state.dialogs.pop();
                    // Esc on a CustomFunctionMenu closes the whole stack (not just the menu)
                    if is_menu_dialog {
                        if let Some(d) = self.state.dialogs.current() {
                            if matches!(
                                &d.content,
                                rwf_lib::dialog::DialogContent::CustomFunctionSelector { .. }
                            ) {
                                self.state.dialogs.pop();
                            }
                        }
                    }
                    if is_diag_report {
                        self.finish_diagnostic_session(None);
                    }
                    return true;
                }
                crate::ui::dialog::DialogAction::Confirm => {
                    let mut should_pop = true;
                    match &mut dialog.content {
                        rwf_lib::dialog::DialogContent::FileConflict(
                            rwf_lib::dialog::FileConflictDialog {
                                conflicts,
                                current_index,
                                decisions,
                                ..
                            },
                        ) => {
                            if *current_index + 1 < conflicts.len() {
                                *current_index += 1;
                                dialog.update_file_conflict_title();
                                should_pop = false;
                            } else if let Some((job_spec, conflicts_list, job_name, job_desc)) =
                                self.pending_conflict_job.take()
                            {
                                let conflict_decisions: Vec<_> = conflicts_list
                                    .iter()
                                    .zip(decisions.iter())
                                    .map(|(c, a)| rwf_lib::job::ConflictDecision {
                                        source: c.source_path.clone(),
                                        dest: c.dest_path.clone(),
                                        action: match a {
                                            rwf_lib::dialog::ConflictAction::Force => {
                                                rwf_lib::job::ConflictAction::Force
                                            }
                                            rwf_lib::dialog::ConflictAction::OverwriteIfNewer => {
                                                rwf_lib::job::ConflictAction::OverwriteIfNewer
                                            }
                                            rwf_lib::dialog::ConflictAction::Skip => {
                                                rwf_lib::job::ConflictAction::Skip
                                            }
                                            rwf_lib::dialog::ConflictAction::Rename {
                                                new_name,
                                            } => rwf_lib::job::ConflictAction::Rename {
                                                new_name: new_name.clone(),
                                            },
                                        },
                                    })
                                    .collect();

                                let mut final_job = job_spec.clone();
                                final_job.conflict_decisions = Some(conflict_decisions);
                                let tab_id = self.state.current_tab().id;
                                let tab_name = format!(
                                    "{}|{}",
                                    self.state
                                        .current_tab()
                                        .left_pane
                                        .current_location
                                        .display_path(),
                                    self.state
                                        .current_tab()
                                        .right_pane
                                        .current_location
                                        .display_path()
                                );
                                let _bg_job_id = self.state.background_jobs.start_job(
                                    job_name.clone(),
                                    job_desc,
                                    tab_id,
                                    tab_name,
                                    final_job.clone(),
                                );
                                self.submit_job(final_job);
                            }
                        }
                        _ => {
                            if let rwf_lib::dialog::DialogContent::PatternRename { .. } =
                                &dialog.content
                            {
                                self.pattern_rename_dirty = false;
                                self.pattern_rename_last_changed = None;
                                self.pattern_rename_pending = None;
                            }
                            let confirmed_job =
                                crate::ui::dialog::process_dialog_confirmation(&mut self.state);
                            // If process_dialog_confirmation pushed a new dialog, don't pop the old one.
                            if self.state.suppress_next_dialog_pop {
                                self.state.suppress_next_dialog_pop = false;
                                should_pop = false;
                            }
                            // Drain staging logs and reload flag written by built-in menu actions
                            let conf_logs: Vec<String> =
                                self.state.pending_confirmation_logs.drain(..).collect();
                            if !conf_logs.is_empty() {
                                for log in conf_logs {
                                    let level = if log.contains("[NG]") || log.contains("[FAIL]") {
                                        crate::ui::task_panel::LogLevel::Fail
                                    } else if log.contains("[Skipped]") {
                                        crate::ui::task_panel::LogLevel::Warn
                                    } else {
                                        crate::ui::task_panel::LogLevel::Info
                                    };
                                    self.task_panel.add_log(log, level);
                                }
                                let h = self.state.ui.layout.task_panel_height;
                                self.task_panel.scroll_to_end(h);
                            }
                            if self.state.confirmation_needs_keybinding_reload {
                                self.state.confirmation_needs_keybinding_reload = false;
                                self.reload_keybindings();
                            }
                            if let Some(job_spec) = confirmed_job {
                                // Register the file operations confirmed via dialog as background jobs: that
                                // is what lists them in the job manager and logs them in the task panel.
                                let background_job_name = match &job_spec.kind {
                                    JobKind::Delete { targets } => {
                                        Some(crate::ui::dialog::delete_job_name(targets))
                                    }
                                    JobKind::MoveToTrash { targets, .. } => {
                                        Some(crate::ui::dialog::trash_job_name(targets))
                                    }
                                    JobKind::EmptyTrash { .. } => Some("Empty trash".to_string()),
                                    JobKind::RestoreFromTrash { records } => {
                                        Some(crate::ui::dialog::restore_job_name(records))
                                    }
                                    JobKind::ExtractArchive { archive, .. } => {
                                        Some(crate::ui::dialog::extract_job_name(archive))
                                    }
                                    JobKind::CreateArchive { dest, .. } => {
                                        Some(crate::ui::dialog::create_archive_job_name(dest))
                                    }
                                    JobKind::ExecuteReversal {
                                        operation_name,
                                        resulting_is_undo,
                                        ..
                                    } => Some(format!(
                                        "{} {}",
                                        if *resulting_is_undo { "Undo" } else { "Redo" },
                                        operation_name
                                    )),
                                    _ => None,
                                };
                                if let Some(job_name) = background_job_name {
                                    let tab_id = self.state.current_tab().id;
                                    let tab_name = format!(
                                        "{}|{}",
                                        self.state
                                            .current_tab()
                                            .left_pane
                                            .current_location
                                            .display_path(),
                                        self.state
                                            .current_tab()
                                            .right_pane
                                            .current_location
                                            .display_path()
                                    );
                                    self.state.background_jobs.start_job(
                                        job_name.clone(),
                                        job_name.clone(),
                                        tab_id,
                                        tab_name,
                                        job_spec.clone(),
                                    );
                                    // "Started" is logged solely by Transition::JobStarted
                                    // once the worker pool picks the job up — don't
                                    // duplicate it here.
                                }
                                self.submit_job(job_spec);
                            }
                            // Drain jobs staged for a multi-job confirm (Phase 7.3 batch
                            // "Open With...": confirming a picker over a marked-file group
                            // starts one job per file, which `confirmed_job`'s single
                            // `Option<JobSpec>` can't carry). Same submission sequence as
                            // the single confirmed_job path above, minus Delete-specific
                            // background-job registration (these are never deletes).
                            let batch_jobs: Vec<JobSpec> =
                                self.state.pending_confirmation_jobs.drain(..).collect();
                            if !batch_jobs.is_empty() {
                                // Surface the batch start in the task panel — otherwise
                                // opening several marked files gives no visible feedback,
                                // unlike Copy/Delete which report progress.
                                self.task_panel.add_log(
                                    format!(
                                        "{} Open With: started {} job(s)",
                                        chrono::Local::now().format("[%H:%M:%S]"),
                                        batch_jobs.len()
                                    ),
                                    crate::ui::task_panel::LogLevel::Info,
                                );
                                let h = self.state.ui.layout.task_panel_height;
                                self.task_panel.scroll_to_end(h);
                            }
                            for job_spec in batch_jobs {
                                self.submit_job(job_spec);
                            }
                        }
                    }
                    if should_pop {
                        self.state.dialogs.pop();
                    }
                    return true;
                }
                crate::ui::dialog::DialogAction::DeleteSelected => {
                    if let Some(log_msg) = crate::ui::dialog::process_dialog_delete(&mut self.state)
                    {
                        self.task_panel
                            .add_log(log_msg, crate::ui::task_panel::LogLevel::Info);
                        let h = self.state.ui.layout.task_panel_height;
                        self.task_panel.scroll_to_end(h);
                    }
                    return true;
                }
                crate::ui::dialog::DialogAction::ConfirmAll => {
                    // Shift+Enter: all decisions already pushed by handle_file_conflict_input; submit job now
                    if let rwf_lib::dialog::DialogContent::FileConflict(
                        rwf_lib::dialog::FileConflictDialog { decisions, .. },
                    ) = &mut dialog.content
                    {
                        if let Some((job_spec, conflicts_list, job_name, job_desc)) =
                            self.pending_conflict_job.take()
                        {
                            let conflict_decisions: Vec<_> = conflicts_list
                                .iter()
                                .zip(decisions.iter())
                                .map(|(c, a)| rwf_lib::job::ConflictDecision {
                                    source: c.source_path.clone(),
                                    dest: c.dest_path.clone(),
                                    action: match a {
                                        rwf_lib::dialog::ConflictAction::Force => {
                                            rwf_lib::job::ConflictAction::Force
                                        }
                                        rwf_lib::dialog::ConflictAction::OverwriteIfNewer => {
                                            rwf_lib::job::ConflictAction::OverwriteIfNewer
                                        }
                                        rwf_lib::dialog::ConflictAction::Skip => {
                                            rwf_lib::job::ConflictAction::Skip
                                        }
                                        rwf_lib::dialog::ConflictAction::Rename { new_name } => {
                                            rwf_lib::job::ConflictAction::Rename {
                                                new_name: new_name.clone(),
                                            }
                                        }
                                    },
                                })
                                .collect();
                            let mut final_job = job_spec.clone();
                            final_job.conflict_decisions = Some(conflict_decisions);
                            let tab_id = self.state.current_tab().id;
                            let tab_name = format!(
                                "{}|{}",
                                self.state
                                    .current_tab()
                                    .left_pane
                                    .current_location
                                    .display_path(),
                                self.state
                                    .current_tab()
                                    .right_pane
                                    .current_location
                                    .display_path()
                            );
                            let _bg_job_id = self.state.background_jobs.start_job(
                                job_name.clone(),
                                job_desc,
                                tab_id,
                                tab_name,
                                final_job.clone(),
                            );
                            self.submit_job(final_job);
                        }
                    }
                    self.state.dialogs.pop();
                    return true;
                }
                crate::ui::dialog::DialogAction::PatternChanged => {
                    // Stash current fields for debounced preview regeneration
                    if let Some(dialog) = self.state.dialogs.current() {
                        if let rwf_lib::dialog::DialogContent::PatternRename(
                            rwf_lib::dialog::PatternRenameContent {
                                find,
                                replace,
                                use_regex,
                                case_sensitive,
                                ..
                            },
                        ) = &dialog.content
                        {
                            self.pattern_rename_pending =
                                Some((find.clone(), replace.clone(), *use_regex, *case_sensitive));
                            self.pattern_rename_dirty = true;
                            self.pattern_rename_last_changed = Some(Instant::now());
                        }
                    }
                    return true;
                }
                crate::ui::dialog::DialogAction::RotateLanguage => {
                    rwf_lib::state::update_state(
                        &mut self.state,
                        rwf_lib::state::Transition::RotateHelpLanguage,
                    );
                    return true;
                }
                crate::ui::dialog::DialogAction::OpenMenu { title, items } => {
                    let menu_dialog = rwf_lib::dialog::Dialog::custom_function_menu(title, items);
                    self.state.dialogs.push(menu_dialog);
                    return true;
                }
                crate::ui::dialog::DialogAction::ToggleHeaderView => {
                    // Dialog stays open — same pattern as RotateLanguage/OpenMenu
                    // above. Pure UI-state flip, no job to start, but forward
                    // jobs_to_start anyway to keep the pattern consistent with
                    // every other DialogAction handler (it will just be empty).
                    let result = rwf_lib::state::update_state(
                        &mut self.state,
                        rwf_lib::state::Transition::ToggleFileInfoHeaderView,
                    );
                    for job_spec in result.jobs_to_start {
                        self.pending_job_submission.push(job_spec);
                    }
                    return true;
                }
                crate::ui::dialog::DialogAction::CycleHeaderEncoding => {
                    // Dialog stays open — same pattern as ToggleHeaderView above.
                    // Pure UI-state flip, no job to start.
                    let result = rwf_lib::state::update_state(
                        &mut self.state,
                        rwf_lib::state::Transition::CycleFileInfoHeaderEncoding,
                    );
                    for job_spec in result.jobs_to_start {
                        self.pending_job_submission.push(job_spec);
                    }
                    return true;
                }
                crate::ui::dialog::DialogAction::ChangeJumpDepth { deeper } => {
                    // Dialog stays open while the new walk runs.
                    let result = rwf_lib::state::update_state(
                        &mut self.state,
                        rwf_lib::state::Transition::ChangeJumpDepth { deeper },
                    );
                    // Key repeat handles several presses before the queue drains, and a
                    // walk not submitted yet cannot be cancelled: drop it here.
                    if !result.jobs_to_start.is_empty() {
                        self.pending_job_submission.retain(|spec| {
                            !matches!(spec.kind, JobKind::CollectJumpCandidates { .. })
                        });
                    }
                    for job_spec in result.jobs_to_start {
                        self.pending_job_submission.push(job_spec);
                    }
                    return true;
                }
                crate::ui::dialog::DialogAction::NavigateReportHistory { older } => {
                    // Dialog stays open — same pattern as ToggleHeaderView above.
                    let result = rwf_lib::state::update_state(
                        &mut self.state,
                        rwf_lib::state::Transition::NavigateOperationReportHistory { older },
                    );
                    for job_spec in result.jobs_to_start {
                        self.pending_job_submission.push(job_spec);
                    }
                    return true;
                }
                _ => return true,
            }
        }

        // 2. Viewer mode handling
        if self.state.ui.mode == rwf_lib::model::UIMode::Viewer
            || self.state.ui.mode == rwf_lib::model::UIMode::ViewerSearch
            || self.state.ui.mode == rwf_lib::model::UIMode::ViewerCommand
        {
            // 2.0 "v"/"V"/Tab — viewer layout cycling (handled before search/command sub-modes)
            if self.state.ui.mode == rwf_lib::model::UIMode::Viewer {
                use rwf_lib::model::ViewerLayout;
                let layout = self.state.ui.layout.viewer_layout;
                match key_string.as_str() {
                    "v" => {
                        match layout {
                            ViewerLayout::SideBySide => {
                                rwf_lib::state::update_state(
                                    &mut self.state,
                                    Transition::ViewerSwitchLayout {
                                        layout: ViewerLayout::FullScreen,
                                    },
                                );
                            }
                            ViewerLayout::FullScreen => {
                                rwf_lib::state::update_state(
                                    &mut self.state,
                                    Transition::CloseViewer,
                                );
                            }
                        }
                        return true;
                    }
                    "V" => {
                        match layout {
                            ViewerLayout::FullScreen => {
                                rwf_lib::state::update_state(
                                    &mut self.state,
                                    Transition::ViewerSwitchLayout {
                                        layout: ViewerLayout::SideBySide,
                                    },
                                );
                            }
                            ViewerLayout::SideBySide => {
                                rwf_lib::state::update_state(
                                    &mut self.state,
                                    Transition::CloseViewer,
                                );
                            }
                        }
                        return true;
                    }
                    "Tab" | "Shift+Tab" if layout == ViewerLayout::SideBySide => {
                        self.state.ui.mode = rwf_lib::model::UIMode::Normal;
                        self.refresh_sbs_preview();
                        return true;
                    }
                    _ => {}
                }
            }

            // 2a. ViewerSearch: typing builds the query and searches incrementally
            if self.state.ui.mode == rwf_lib::model::UIMode::ViewerSearch {
                use crossterm::event::{KeyCode, KeyModifiers};
                match key.code {
                    KeyCode::Esc => {
                        self.state.ui.mode = rwf_lib::model::UIMode::Viewer;
                        self.state.viewer_search_input.clear();
                        rwf_lib::state::update_state(
                            &mut self.state,
                            Transition::ViewerClearSearch,
                        );
                        return true;
                    }
                    KeyCode::Enter => {
                        // Commit — stay in Viewer mode with current results.
                        self.state.ui.mode = rwf_lib::model::UIMode::Viewer;
                        return true;
                    }
                    KeyCode::Backspace => {
                        self.state.viewer_search_input.pop();
                        let query = self.state.viewer_search_input.clone();
                        let result = rwf_lib::state::update_state(
                            &mut self.state,
                            Transition::ViewerStartSearch { query },
                        );
                        for job in result.jobs_to_start {
                            self.pending_job_submission.push(job);
                        }
                        return true;
                    }
                    // Ctrl+~ or Ctrl+^ toggles case sensitivity while typing
                    KeyCode::Char('~') | KeyCode::Char('^')
                        if key.modifiers.contains(KeyModifiers::CONTROL) =>
                    {
                        rwf_lib::state::update_state(
                            &mut self.state,
                            Transition::ViewerToggleCaseSensitive,
                        );
                        return true;
                    }
                    KeyCode::Char(c) => {
                        self.state.viewer_search_input.push(c);
                        let query = self.state.viewer_search_input.clone();
                        let result = rwf_lib::state::update_state(
                            &mut self.state,
                            Transition::ViewerStartSearch { query },
                        );
                        for job in result.jobs_to_start {
                            self.pending_job_submission.push(job);
                        }
                        return true;
                    }
                    _ => return false,
                }
            }

            // 2b. ViewerCommand: line-jump (less-style "100g")
            if self.state.ui.mode == rwf_lib::model::UIMode::ViewerCommand {
                use crossterm::event::KeyCode;
                match key.code {
                    KeyCode::Esc => {
                        self.state.ui.mode = rwf_lib::model::UIMode::Viewer;
                        self.state.viewer_command_input.clear();
                        return true;
                    }
                    KeyCode::Char(c) if c.is_ascii_digit() => {
                        self.state.viewer_command_input.push(c);
                        return true;
                    }
                    KeyCode::Backspace => {
                        self.state.viewer_command_input.pop();
                        if self.state.viewer_command_input.is_empty() {
                            self.state.ui.mode = rwf_lib::model::UIMode::Viewer;
                        }
                        return true;
                    }
                    KeyCode::Char('g') | KeyCode::Char('<') => {
                        let vp = self.state.ui.layout.pane_height;
                        let tr = if let Ok(n) = self.state.viewer_command_input.parse::<usize>() {
                            Transition::ViewerJumpToLine {
                                line_idx: n.saturating_sub(1),
                                viewport_height: vp,
                            }
                        } else {
                            Transition::ViewerJumpToTop
                        };
                        rwf_lib::state::update_state(&mut self.state, tr);
                        self.state.ui.mode = rwf_lib::model::UIMode::Viewer;
                        self.state.viewer_command_input.clear();
                        return true;
                    }
                    KeyCode::Char('G') | KeyCode::Char('>') => {
                        let vp = self.state.ui.layout.pane_height;
                        let tr = if let Ok(n) = self.state.viewer_command_input.parse::<usize>() {
                            Transition::ViewerJumpToLine {
                                line_idx: n.saturating_sub(1),
                                viewport_height: vp,
                            }
                        } else {
                            Transition::ViewerJumpToBottom {
                                viewport_height: vp,
                            }
                        };
                        rwf_lib::state::update_state(&mut self.state, tr);
                        self.state.ui.mode = rwf_lib::model::UIMode::Viewer;
                        self.state.viewer_command_input.clear();
                        return true;
                    }
                    _ => return false,
                }
            }

            // 2c. Normal viewer actions
            let vp_height = self.state.ui.layout.pane_height;

            // Digit or ':' enters command mode.
            if self.state.ui.mode == rwf_lib::model::UIMode::Viewer {
                use crossterm::event::KeyCode;
                match key.code {
                    KeyCode::Char(c) if c.is_ascii_digit() => {
                        self.state.viewer_command_input.clear();
                        self.state.viewer_command_input.push(c);
                        self.state.ui.mode = rwf_lib::model::UIMode::ViewerCommand;
                        return true;
                    }
                    KeyCode::Char(':') => {
                        self.state.viewer_command_input.clear();
                        self.state.ui.mode = rwf_lib::model::UIMode::ViewerCommand;
                        return true;
                    }
                    _ => {}
                }
            }

            // Remaining normal viewer actions (keybinding lookup)
            if let Some(action) = self.key_bindings.viewer_mode.get(&key_string).cloned() {
                use rwf_lib::keybindings::Action;
                let tr = match action {
                    Action::ViewerClose => Some(Transition::CloseViewer),
                    Action::ViewerToggleHexMode => Some(Transition::ViewerToggleMode),
                    Action::ViewerScrollDown => Some(Transition::ViewerScrollDown {
                        viewport_height: vp_height,
                    }),
                    Action::ViewerScrollUp => Some(Transition::ViewerScrollUp),
                    Action::ViewerPageDown => Some(Transition::ViewerPageDown {
                        viewport_height: vp_height,
                    }),
                    Action::ViewerPageUp => Some(Transition::ViewerPageUp {
                        viewport_height: vp_height,
                    }),
                    Action::ViewerGoToTop => Some(Transition::ViewerJumpToTop),
                    Action::ViewerGoToBottom => Some(Transition::ViewerJumpToBottom {
                        viewport_height: vp_height,
                    }),
                    Action::ViewerClearSearch => Some(Transition::ViewerClearSearch),
                    Action::ViewerCycleEncoding => Some(Transition::ViewerCycleEncoding),
                    Action::ViewerBeginSearch => {
                        if let Some(ref mut viewer) = self.state.viewer {
                            viewer.search_forward = true;
                        }
                        self.state.ui.mode = rwf_lib::model::UIMode::ViewerSearch;
                        self.state.viewer_search_input.clear();
                        return true;
                    }
                    Action::ViewerBeginSearchBackward => {
                        if let Some(ref mut viewer) = self.state.viewer {
                            viewer.search_forward = false;
                        }
                        self.state.ui.mode = rwf_lib::model::UIMode::ViewerSearch;
                        self.state.viewer_search_input.clear();
                        return true;
                    }
                    Action::ViewerFindNext => Some(Transition::ViewerFindNext),
                    Action::ViewerFindPrev => Some(Transition::ViewerFindPrev),
                    Action::ViewerToggleCaseSensitive => {
                        Some(Transition::ViewerToggleCaseSensitive)
                    }
                    Action::ViewerScrollLeft => Some(Transition::ViewerScrollLeft { cols: 1 }),
                    Action::ViewerScrollRight => Some(Transition::ViewerScrollRight { cols: 1 }),
                    Action::ViewerFastScrollLeft => Some(Transition::ViewerScrollLeft { cols: 10 }),
                    Action::ViewerFastScrollRight => {
                        Some(Transition::ViewerScrollRight { cols: 10 })
                    }
                    Action::ViewerFastScrollUp => {
                        Some(Transition::ViewerFastScrollUp { lines: 10 })
                    }
                    Action::ViewerFastScrollDown => Some(Transition::ViewerFastScrollDown {
                        lines: 10,
                        viewport_height: vp_height,
                    }),
                    _ => None,
                };
                if let Some(t) = tr {
                    rwf_lib::state::update_state(&mut self.state, t);
                    return true;
                }
            }
            return false;
        }

        // 3. Search mode handling
        if self.state.ui.mode == rwf_lib::model::UIMode::Search {
            use crossterm::event::KeyCode;
            match key.code {
                KeyCode::Esc | KeyCode::Enter => {
                    self.state.ui.mode = rwf_lib::model::UIMode::Normal;
                    if key.code == KeyCode::Esc {
                        self.state.search.clear();
                    }
                    self.search_dirty = false;
                    self.last_search_input_time = None;
                    return true;
                }
                KeyCode::Backspace | KeyCode::Char(_) => {
                    if key.code == KeyCode::Backspace {
                        self.state.search.query.pop();
                    } else if let KeyCode::Char(c) = key.code {
                        self.state.search.query.push(c);
                    }
                    self.last_search_input_time = Some(Instant::now());
                    self.search_dirty = true;
                    return true;
                }
                KeyCode::Down | KeyCode::Up => {
                    let pane = self.state.active_pane();
                    let query = &self.state.search.query;
                    let target = if key.code == KeyCode::Down {
                        self.state
                            .search
                            .find_next_index(&pane.entries, pane.cursor + 1, query)
                    } else {
                        self.state.search.find_prev_index(
                            &pane.entries,
                            pane.cursor.saturating_sub(1),
                            query,
                        )
                    };
                    if let Some(idx) = target {
                        self.state.active_pane_mut().cursor = idx;
                        let height = self.state.ui.layout.pane_height;
                        self.state.active_pane_mut().update_scroll(height, 3);
                    }
                    return true;
                }
                _ => {}
            }
        }

        // 3.7 Leap mode handling
        if self.state.ui.mode == rwf_lib::model::UIMode::Leap {
            use crossterm::event::KeyCode;
            use rwf_lib::keybindings::Action;

            if let Some(action) = self.key_bindings.lookup_leap_action(&key_string) {
                match action {
                    Action::LeapConfirm => {
                        rwf_lib::state::update_state(
                            &mut self.state,
                            rwf_lib::state::Transition::LeapConfirm,
                        );
                        self.leap_dirty = false;
                        self.last_leap_input_time = None;
                        return true;
                    }
                    Action::LeapCancel => {
                        if let Some(leap) = self.state.leap.as_ref().cloned() {
                            let loc = rwf_lib::model::Location::Local(leap.root_dir.clone());
                            let pane = self.state.ui.active_pane;
                            let job_result = rwf_lib::state::update_state(
                                &mut self.state,
                                rwf_lib::state::Transition::ChangeLocation {
                                    pane,
                                    location: loc,
                                },
                            );
                            for job_spec in job_result.jobs_to_start {
                                self.pending_job_submission.push(job_spec);
                            }
                        }
                        rwf_lib::state::update_state(
                            &mut self.state,
                            rwf_lib::state::Transition::LeapCancel,
                        );
                        self.leap_dirty = false;
                        self.last_leap_input_time = None;
                        return true;
                    }
                    Action::LeapGoDeeperOrOpen => {
                        let entry = self.state.active_pane().current_entry().cloned();
                        if let Some(entry) = entry {
                            if entry.is_dir {
                                let new_dir = self
                                    .state
                                    .active_pane()
                                    .current_location
                                    .path()
                                    .map(|p| p.join(&entry.name))
                                    .unwrap_or_default();
                                if let Some(ref mut l) = self.state.leap {
                                    l.push_separator(new_dir.clone());
                                    l.last_valid_buffer = l.buffer.clone();
                                }
                                let loc = rwf_lib::model::Location::Local(new_dir);
                                let pane = self.state.ui.active_pane;
                                let job_result = rwf_lib::state::update_state(
                                    &mut self.state,
                                    rwf_lib::state::Transition::ChangeLocation {
                                        pane,
                                        location: loc,
                                    },
                                );
                                for job_spec in job_result.jobs_to_start {
                                    self.pending_job_submission.push(job_spec);
                                }
                                self.leap_dirty = false;
                                self.last_leap_input_time = None;
                            } else {
                                // Select file and exit leap
                                rwf_lib::state::update_state(
                                    &mut self.state,
                                    rwf_lib::state::Transition::LeapConfirm,
                                );
                                self.leap_dirty = false;
                                self.last_leap_input_time = None;
                            }
                        }
                        return true;
                    }
                    Action::LeapOpenFile => {
                        let entry = self.state.active_pane().current_entry().cloned();
                        if let Some(entry) = entry {
                            if entry.is_dir {
                                let new_dir = self
                                    .state
                                    .active_pane()
                                    .current_location
                                    .path()
                                    .map(|p| p.join(&entry.name))
                                    .unwrap_or_default();
                                if let Some(ref mut l) = self.state.leap {
                                    l.push_separator(new_dir.clone());
                                    l.last_valid_buffer = l.buffer.clone();
                                }
                                let loc = rwf_lib::model::Location::Local(new_dir);
                                let pane = self.state.ui.active_pane;
                                let job_result = rwf_lib::state::update_state(
                                    &mut self.state,
                                    rwf_lib::state::Transition::ChangeLocation {
                                        pane,
                                        location: loc,
                                    },
                                );
                                for job_spec in job_result.jobs_to_start {
                                    self.pending_job_submission.push(job_spec);
                                }
                                self.leap_dirty = false;
                                self.last_leap_input_time = None;
                            } else {
                                // Exit leap then trigger EnterDirectory on the selected file
                                rwf_lib::state::update_state(
                                    &mut self.state,
                                    rwf_lib::state::Transition::LeapConfirm,
                                );
                                self.leap_dirty = false;
                                self.last_leap_input_time = None;
                                let transitions = rwf_lib::input::action_to_transitions(
                                    &self.state,
                                    &Action::EnterDirectory,
                                );
                                for tr in transitions {
                                    let result = rwf_lib::state::update_state(&mut self.state, tr);
                                    for job_spec in result.jobs_to_start {
                                        self.pending_job_submission.push(job_spec);
                                    }
                                }
                            }
                        }
                        return true;
                    }
                    Action::LeapGoParent => {
                        let has_depth = self
                            .state
                            .leap
                            .as_ref()
                            .is_some_and(|l| l.buffer.contains('/'));
                        if has_depth {
                            rwf_lib::state::update_state(
                                &mut self.state,
                                rwf_lib::state::Transition::LeapGoParent,
                            );
                            // Use dir_stack (what we actually navigated through) rather than
                            // recomputing from the live filesystem path, so buffer/dir_stack
                            // depth can never drift out of sync with the real navigated depth.
                            let parent = self.state.leap.as_ref().map(|l| {
                                l.dir_stack
                                    .last()
                                    .map(|(dir, _)| dir.clone())
                                    .unwrap_or_else(|| l.root_dir.clone())
                            });
                            if let Some(parent) = parent {
                                let loc = rwf_lib::model::Location::Local(parent);
                                let pane = self.state.ui.active_pane;
                                let job_result = rwf_lib::state::update_state(
                                    &mut self.state,
                                    rwf_lib::state::Transition::ChangeLocation {
                                        pane,
                                        location: loc,
                                    },
                                );
                                for job_spec in job_result.jobs_to_start {
                                    self.pending_job_submission.push(job_spec);
                                }
                            }
                            // Re-arm the debounce so the remaining local filter (if any) is
                            // re-applied to the parent's listing, matching the Backspace path —
                            // otherwise a cache-hit ChangeLocation above leaves it unfiltered.
                            self.leap_dirty = true;
                            self.last_leap_input_time = Some(Instant::now());
                        }
                        return true;
                    }
                    Action::LeapCursorUp => {
                        let pane = self.state.active_pane_mut();
                        if pane.cursor > 0 {
                            pane.cursor -= 1;
                        }
                        let h = self.state.ui.layout.pane_height;
                        self.state.active_pane_mut().update_scroll(h, 3);
                        return true;
                    }
                    Action::LeapCursorDown => {
                        let len = self.state.active_pane().entries.len();
                        let pane = self.state.active_pane_mut();
                        if pane.cursor + 1 < len {
                            pane.cursor += 1;
                        }
                        let h = self.state.ui.layout.pane_height;
                        self.state.active_pane_mut().update_scroll(h, 3);
                        return true;
                    }
                    Action::LeapClearLocal => {
                        if let Some(ref mut l) = self.state.leap {
                            l.clear_local();
                        }
                        self.leap_dirty = true;
                        self.last_leap_input_time = Some(Instant::now());
                        return true;
                    }
                    Action::LeapClearAll => {
                        let root = self.state.leap.as_ref().map(|l| l.root_dir.clone());
                        if let Some(ref mut l) = self.state.leap {
                            l.clear_all();
                        }
                        if let Some(root) = root {
                            let loc = rwf_lib::model::Location::Local(root);
                            let pane = self.state.ui.active_pane;
                            let job_result = rwf_lib::state::update_state(
                                &mut self.state,
                                rwf_lib::state::Transition::ChangeLocation {
                                    pane,
                                    location: loc,
                                },
                            );
                            for job_spec in job_result.jobs_to_start {
                                self.pending_job_submission.push(job_spec);
                            }
                        }
                        self.leap_dirty = true;
                        self.last_leap_input_time = Some(Instant::now());
                        return true;
                    }
                    _ => {}
                }
            }

            // Backspace and character input
            match key.code {
                KeyCode::Backspace => {
                    let result = self
                        .state
                        .leap
                        .as_mut()
                        .map(|l| l.backspace())
                        .unwrap_or(rwf_lib::model::BackspaceResult::Empty);
                    match result {
                        rwf_lib::model::BackspaceResult::GoToParent => {
                            // Use dir_stack (what we actually navigated through) rather than
                            // recomputing from the live filesystem path — see LeapGoParent.
                            let parent = self.state.leap.as_ref().map(|l| {
                                l.dir_stack
                                    .last()
                                    .map(|(dir, _)| dir.clone())
                                    .unwrap_or_else(|| l.root_dir.clone())
                            });
                            if let Some(parent) = parent {
                                let loc = rwf_lib::model::Location::Local(parent);
                                let pane = self.state.ui.active_pane;
                                let job_result = rwf_lib::state::update_state(
                                    &mut self.state,
                                    rwf_lib::state::Transition::ChangeLocation {
                                        pane,
                                        location: loc,
                                    },
                                );
                                for job_spec in job_result.jobs_to_start {
                                    self.pending_job_submission.push(job_spec);
                                }
                            }
                            self.leap_dirty = true;
                            self.last_leap_input_time = Some(Instant::now());
                        }
                        rwf_lib::model::BackspaceResult::PopChar => {
                            self.leap_dirty = true;
                            self.last_leap_input_time = Some(Instant::now());
                        }
                        rwf_lib::model::BackspaceResult::Empty => {}
                    }
                    return true;
                }
                KeyCode::Char(c) => {
                    if let Some(ref mut l) = self.state.leap {
                        l.push_char(c);
                    }
                    self.leap_dirty = true;
                    self.last_leap_input_time = Some(Instant::now());
                    return true;
                }
                _ => {}
            }
            return true; // consume all unhandled keys in leap mode
        }

        // 3.5 SideBySide focus: Tab toggles focus to viewer; Esc closes SideBySide.
        if self.state.ui.mode == rwf_lib::model::UIMode::Normal
            && self.state.viewer.is_some()
            && self.state.ui.layout.viewer_layout == rwf_lib::model::ViewerLayout::SideBySide
        {
            match key_string.as_str() {
                "Tab" | "Shift+Tab" => {
                    self.state.ui.mode = rwf_lib::model::UIMode::Viewer;
                    return true;
                }
                "Escape" => {
                    // Close the SideBySide viewer; restore both file panes.
                    rwf_lib::state::update_state(&mut self.state, Transition::CloseViewer);
                    return true;
                }
                _ => {}
            }
        }

        // 3.6 Viewer open/cycle: "v" and "V" in normal mode
        if self.state.ui.mode == rwf_lib::model::UIMode::Normal
            && (key_string == "v" || key_string == "V")
        {
            use rwf_lib::model::ViewerLayout;
            if self.state.viewer.is_some() {
                // Viewer already open: "v" closes (FullScreen) or switches to FullScreen (SideBySide).
                // "V" closes (SideBySide) or switches to SideBySide (FullScreen).
                let layout = self.state.ui.layout.viewer_layout;
                if key_string == "v" {
                    match layout {
                        ViewerLayout::SideBySide => {
                            rwf_lib::state::update_state(
                                &mut self.state,
                                Transition::ViewerSwitchLayout {
                                    layout: ViewerLayout::FullScreen,
                                },
                            );
                        }
                        ViewerLayout::FullScreen => {
                            rwf_lib::state::update_state(&mut self.state, Transition::CloseViewer);
                        }
                    }
                } else {
                    match layout {
                        ViewerLayout::FullScreen => {
                            rwf_lib::state::update_state(
                                &mut self.state,
                                Transition::ViewerSwitchLayout {
                                    layout: ViewerLayout::SideBySide,
                                },
                            );
                        }
                        ViewerLayout::SideBySide => {
                            rwf_lib::state::update_state(&mut self.state, Transition::CloseViewer);
                        }
                    }
                }
            } else {
                // No viewer: open one. "v" uses preferred layout; "V" forces SideBySide.
                // Media files open in Image mode, other binaries in Hex, the rest in Text.
                if let Some(entry) = self.state.active_pane().current_entry().cloned() {
                    if !entry.is_dir {
                        let location = entry.location.clone();
                        let mode = Self::default_viewer_mode(&location);
                        let is_sbs = key_string == "V"; // "v" = always FullScreen; "V" = always SideBySide
                        let tr = if is_sbs {
                            Transition::OpenSideBySideViewer { location, mode }
                        } else {
                            match mode {
                                rwf_lib::model::ViewerMode::Hex => {
                                    Transition::OpenHexViewer { location }
                                }
                                rwf_lib::model::ViewerMode::Image => {
                                    Transition::OpenImageViewer { location }
                                }
                                rwf_lib::model::ViewerMode::Text => {
                                    Transition::OpenTextViewer { location }
                                }
                            }
                        };
                        let result = rwf_lib::state::update_state(&mut self.state, tr);
                        for job_spec in result.jobs_to_start {
                            self.pending_job_submission.push(job_spec);
                        }
                    }
                }
            }
            return true;
        }

        // 4. Normal key handling (transitions)
        if let Some(action) = self.key_bindings.map_key(&key) {
            use rwf_lib::keybindings::Action;
            // In SideBySide mode, pane-switching is disabled: the anchored file pane
            // stays on its side for the duration of the SideBySide session.
            if self.state.viewer.is_some()
                && self.state.ui.layout.viewer_layout == rwf_lib::model::ViewerLayout::SideBySide
                && matches!(
                    action,
                    Action::SwitchPane | Action::SwitchToLeftPane | Action::SwitchToRightPane
                )
            {
                return false;
            }
            tracing::info!("[KEY] action={:?}", action);
            // EnterLeap: enter leap navigation mode
            if action == Action::EnterLeap {
                if self.state.config.jump_nav.leap_enabled {
                    let root_dir = self
                        .state
                        .active_pane()
                        .current_location
                        .path()
                        .map(|p| p.to_path_buf())
                        .unwrap_or_default();
                    let root_cursor = self.state.active_pane().cursor;
                    rwf_lib::state::update_state(
                        &mut self.state,
                        rwf_lib::state::Transition::EnterLeap {
                            root_dir,
                            root_cursor,
                        },
                    );
                }
                return true;
            }
            // ShowVersionInfo / ShowVersionInfoVerbose: write to task panel, no state change
            if action == rwf_lib::keybindings::Action::ShowVersionInfo {
                self.log_version_info();
                return true;
            }
            if action == rwf_lib::keybindings::Action::ShowVersionInfoVerbose {
                self.log_version_info_verbose();
                return true;
            }
            // Task panel log scroll — operates on the widget, not app state
            if action == Action::ScrollTaskPanelUp {
                self.task_panel.scroll_up();
                return true;
            }
            if action == Action::ScrollTaskPanelDown {
                let h = self.state.ui.layout.task_panel_height;
                self.task_panel.scroll_down(h);
                return true;
            }
            let is_reload_config = action == rwf_lib::keybindings::Action::ReloadConfig;
            // Reload keybindings BEFORE the ReloadConfig transition so the state-generated
            // log includes the updated keybindings status.
            if is_reload_config {
                self.reload_keybindings();
            }
            let transitions = rwf_lib::input::action_to_transitions(&self.state, &action);
            tracing::info!("[KEY] transitions={}", transitions.len());
            let mut state_changed = false;
            for tr in transitions {
                if matches!(tr, Transition::Quit) {
                    self.should_quit = true;
                    return true;
                }
                if matches!(tr, Transition::ExitAndChangeDirectory) {
                    self.should_exit_and_cd = true;
                    self.should_quit = true;
                    return true;
                }
                let mut result = rwf_lib::state::update_state(&mut self.state, tr);
                for job_spec in result.jobs_to_start {
                    self.pending_job_submission.push(job_spec);
                }
                if !result.task_panel_tracked.is_empty() {
                    self.task_panel
                        .apply_tracked(std::mem::take(&mut result.task_panel_tracked));
                    let h = self.state.ui.layout.task_panel_height;
                    self.task_panel.scroll_to_end(h);
                    state_changed = true;
                }
                if !result.task_panel_logs.is_empty() {
                    for log_msg in result.task_panel_logs {
                        let level = if log_msg.contains("[NG]") || log_msg.contains("[FAIL]") {
                            crate::ui::task_panel::LogLevel::Fail
                        } else if log_msg.contains("[WARN]") {
                            crate::ui::task_panel::LogLevel::Warn
                        } else {
                            crate::ui::task_panel::LogLevel::Info
                        };
                        self.task_panel.add_log(log_msg, level);
                    }
                    let h = self.state.ui.layout.task_panel_height;
                    self.task_panel.scroll_to_end(h);
                    state_changed = true;
                }
                state_changed = state_changed || result.ui_changed;
            }
            if is_reload_config {
                self.archive_handler
                    .set_sevenzip_library(self.state.config.archive.seven_zip_library_path());
            }

            if self.refresh_sbs_preview() {
                state_changed = true;
            }
            return state_changed;
        }
        tracing::info!("[KEY] no action mapped for {:?}", key_string);
        false
    }

    fn render(&mut self, terminal: &mut Terminal<CrosstermBackend<Stdout>>) -> Result<()> {
        if self.force_full_redraw {
            Self::reclaim_terminal_modes();
            terminal.clear()?;
            self.force_full_redraw = false;
        }
        let size = terminal.size()?;

        // Phase 7.15: pairs with `Wake` — together they show whether a frame was
        // drawn between a job completing and the user seeing it.
        rwf_lib::diagnostics::observe(|| rwf_lib::diagnostics::DiagnosticEvent::Render {
            width: size.width,
            height: size.height,
            mode: format!("{:?}", self.state.ui.mode),
        });

        let tab_h = if self.state.ui.layout.show_tab_bar {
            1
        } else {
            0
        };
        let task_h = if self.state.ui.layout.show_task_panel {
            self.state.ui.layout.task_panel_height as u16
        } else {
            0
        };
        let pane_h = size.height.saturating_sub(tab_h + task_h + 4) as usize;
        let pane_w = size.width as usize;

        if self.state.ui.layout.pane_height != pane_h {
            let _ = rwf_lib::state::update_state(
                &mut self.state,
                Transition::UpdatePaneHeight { height: pane_h },
            );
        }
        if self.state.ui.layout.pane_width != pane_w {
            let _ = rwf_lib::state::update_state(
                &mut self.state,
                Transition::UpdatePaneWidth { width: pane_w },
            );
        }
        // Phase 7.15: a snapshot is taken here and nowhere else.
        //
        // The capture happens *inside* the draw closure rather than after it:
        // `Backend::buffer()` exists only on `TestBackend`, so with the real
        // `CrosstermBackend` the rendered cells are reachable only through
        // `Frame::buffer_mut()` while the frame is alive. That also keeps
        // render-state ownership intact — no other thread ever reads it.
        let trigger = self.snapshot_request.take();
        let mut screen: Option<String> = None;
        terminal.draw(|f| {
            render_ui(f, &self.state, &self.task_panel);
            if trigger.is_some() {
                screen = Some(crate::ui::screen_text::buffer_to_text(f.buffer_mut()));
            }
        })?;

        if let (Some(trigger), Some(screen)) = (trigger, screen) {
            let state = rwf_lib::diagnostics::DiagnosticStateSnapshot::capture(
                &self.state,
                rwf_lib::diagnostics::peek_seq(),
                trigger.label(),
            );
            rwf_lib::diagnostics::observe_snapshot(trigger, screen, &state);
        }

        Ok(())
    }

    /// Handle `F12` / `F11` (or whatever they are rebound to) before anything else.
    ///
    /// Returns `true` if the key was a diagnostic key and was consumed.
    ///
    /// Checked **ahead of dialog input** so a snapshot can be taken while a
    /// dialog is up — a dialog rendering bug is exactly the kind of thing worth
    /// capturing, and it would be unreachable otherwise. The defaults are
    /// function keys no dialog consumes; a user who rebinds these to printable
    /// characters will shadow them everywhere, which is the documented cost of
    /// making them global.
    ///
    /// The keymap is selected by current mode, so a binding present only in
    /// `ViewerMode` does not fire in `NormalMode`.
    fn handle_diagnostic_key(&mut self, key_string: &str) -> bool {
        use rwf_lib::keybindings::Action;
        use rwf_lib::model::UIMode;

        if !self.state.config.diagnostics.enabled {
            return false;
        }

        let action = match self.state.ui.mode {
            UIMode::Viewer | UIMode::ViewerSearch | UIMode::ViewerCommand => {
                self.key_bindings.viewer_mode.get(key_string).cloned()
            }
            UIMode::Leap => self.key_bindings.lookup_leap_action(key_string),
            _ => self.key_bindings.normal_mode.get(key_string).cloned(),
        };

        match action {
            Some(Action::ToggleDiagnosticSession) => {
                self.toggle_diagnostic_session();
                true
            }
            Some(Action::DiagnosticSnapshot) => {
                if rwf_lib::diagnostics::is_active() {
                    self.request_snapshot(rwf_lib::diagnostics::SnapshotTrigger::Manual);
                    self.task_panel
                        .add_pending_log("[DIAG] Snapshot captured".to_string());
                } else {
                    self.task_panel.add_pending_log(
                        "[DIAG] No diagnostic session running (press the toggle key first)"
                            .to_string(),
                    );
                }
                true
            }
            _ => false,
        }
    }

    /// Start a session, or begin the two-step stop.
    ///
    /// Stopping is deferred rather than immediate: the final snapshot must
    /// capture the screen *before* the report prompt covers it. See
    /// `pending_diag_report`.
    fn toggle_diagnostic_session(&mut self) {
        // With the prompt open recording has already stopped, but the key must
        // not start a new session until the prompt is answered.
        if rwf_lib::diagnostics::is_active() || self.diagnostic_report_open() {
            self.request_diagnostic_stop();
            return;
        }

        let configured = self.state.config.diagnostics.output_directory.clone();
        let root = if configured.is_empty() {
            rwf_lib::diagnostics::default_diagnostics_dir()
        } else {
            // Reuse the project's canonical expansion (it lives on
            // RegisteredFolderManager) so `%APPDATA%` / `${HOME}` / `$env:VAR`
            // behave here exactly as they do everywhere else in the config.
            std::path::PathBuf::from(self.state.registered_folders.expand_env_vars(&configured))
        };

        match rwf_lib::diagnostics::start_session(root, "key") {
            Some(paths) => {
                self.task_panel.add_pending_log(format!(
                    "[DIAG] Recording diagnostic session to {}",
                    paths.dir.display()
                ));
                self.record_effective_config();
                self.request_snapshot(rwf_lib::diagnostics::SnapshotTrigger::Start);
            }
            None => {
                self.task_panel
                    .add_pending_log("[DIAG] Could not start diagnostic session".to_string());
            }
        }
    }

    fn diagnostic_report_open(&self) -> bool {
        self.state
            .dialogs
            .stack
            .iter()
            .any(|d| d.title == DIAGNOSTIC_REPORT_DIALOG_TITLE)
    }

    /// The stop half of the toggle. Idempotent while a stop is under way: the
    /// session keeps recording until the prompt is answered, so a second press
    /// would otherwise open a second prompt. A background dialog (a failed read,
    /// say) can land on top of the prompt; pressing the key again brings the
    /// prompt back up with its text intact.
    fn request_diagnostic_stop(&mut self) {
        if self.pending_diag_report {
            return;
        }
        let dialogs = &mut self.state.dialogs.stack;
        if let Some(idx) = dialogs
            .iter()
            .position(|d| d.title == DIAGNOSTIC_REPORT_DIALOG_TITLE)
        {
            let report = dialogs.remove(idx);
            dialogs.push(report);
            return;
        }
        self.request_snapshot(rwf_lib::diagnostics::SnapshotTrigger::Final);
        self.pending_diag_report = true;
    }

    /// Reload keybindings.json layered over the built-ins, warn about duplicate keys,
    /// and store its load result. Runs before `Transition::ReloadConfig` so the
    /// state-generated report includes it. The layering mode comes from the
    /// config.json that is about to be reloaded, read here the same way the
    /// transition will read it.
    fn reload_keybindings(&mut self) {
        let manager = rwf_lib::config::ConfigManager::new();
        let config = rwf_lib::config_layers::load_app_config(&manager)
            .0
            .unwrap_or_else(|| self.state.config.clone());
        let layering = rwf_lib::config_layers::ConfigLayering::current(&config);
        let kb_path = manager.keybindings_path();
        if layering.reads_user_files() {
            for warning in rwf_lib::check_keybindings_duplicates(kb_path) {
                tracing::warn!("{}", warning);
                self.task_panel
                    .add_log(warning, crate::ui::task_panel::LogLevel::Warn);
            }
        }
        let (new_kb, kb_result) = rwf_lib::config_layers::load_keybindings(kb_path, layering);
        tracing::info!("Keybindings reloaded: {:?}", kb_result.status);
        self.key_bindings = new_kb.clone();
        self.state.config.key_bindings = new_kb;
        match self
            .state
            .config_load_results
            .iter_mut()
            .find(|r| r.path == kb_result.path)
        {
            Some(slot) => *slot = kb_result,
            None => {
                let at = self.state.config_load_results.len().min(1);
                self.state.config_load_results.insert(at, kb_result);
            }
        }
    }

    /// Write `config_effective.json` into the running session.
    ///
    /// Keybindings are serialised **separately** from `AppConfig`: the
    /// `key_bindings` field carries `#[serde(skip)]` (`config.rs:16`), so it is
    /// absent from the config JSON. Without them a `Key` event that resolved to
    /// no action is ambiguous — an unbound key and a remapped one look
    /// identical.
    fn record_effective_config(&self) {
        let load_results: Vec<_> = self
            .state
            .config_load_results
            .iter()
            .map(|r| {
                serde_json::json!({
                    "path": r.path.display().to_string(),
                    "status": format!("{:?}", r.status),
                    "layering": r.note,
                })
            })
            .collect();

        let layers = &self.state.config_layers;
        let custom_functions: Vec<_> = self
            .state
            .custom_functions
            .iter()
            .map(|f| {
                serde_json::json!({
                    "origin": layers.function_origin(&f.name).label(),
                    "function": f,
                })
            })
            .collect();
        let payload = serde_json::json!({
            "layering": layers.layering.label(),
            "config": self.state.config,
            "keybindings": self.key_bindings,
            "custom_functions": custom_functions,
            "extension_associations": self.state.extension_associations,
            "file_type_map": self.state.file_type_map,
            "load_results": load_results,
        });

        match serde_json::to_string_pretty(&payload) {
            Ok(json) => rwf_lib::diagnostics::record_effective_config(json),
            Err(e) => tracing::warn!("[DIAG] effective config not serializable: {e}"),
        }
    }

    /// Finish a session: stop it outright when no prompt is configured, or
    /// settle the report prompt that already stopped it.
    fn finish_diagnostic_session(&mut self, report: Option<String>) {
        let finished = if rwf_lib::diagnostics::is_active() {
            rwf_lib::diagnostics::stop_session(report)
        } else {
            rwf_lib::diagnostics::submit_report(report)
        };
        if let Some(paths) = finished {
            self.task_panel.add_pending_log(format!(
                "[DIAG] Session written to {} — contains file paths and screen contents, \
                 review before sharing",
                paths.dir.display()
            ));
        }
    }

    /// Queue a diagnostic screen capture for the next frame.
    ///
    /// No-op when no session is recording, so callers need not check first.
    /// A request already queued is not replaced — the earlier trigger wins,
    /// which matters when `Final` is requested during a frame that already had
    /// a `Manual` pending.
    fn request_snapshot(&mut self, trigger: rwf_lib::diagnostics::SnapshotTrigger) {
        if rwf_lib::diagnostics::is_active() && self.snapshot_request.is_none() {
            self.snapshot_request = Some(trigger);
        }
    }

    /// Apply the results of worker events: task-panel lines, requested pane refreshes,
    /// and the jobs completions ask for. Returns whether anything visible changed.
    fn apply_worker_results(&mut self, results: &[rwf_lib::state::StateUpdateResult]) -> bool {
        // Jobs that completions ask for, submitted at the end through `submit_job`.
        let mut follow_up_jobs: Vec<JobSpec> = Vec::new();
        let mut ui_changed = false;
        if !results.is_empty() {
            // debug, not info: background polls produce events every interval.
            tracing::debug!("[AppLoop] Processed {} events", results.len());
            ui_changed = true;
            for result in results {
                tracing::debug!(
                    "[AppLoop] Result: ui_changed={}, started_jobs={}",
                    result.ui_changed,
                    result.jobs_to_start.len()
                );
                for log_msg in &result.task_panel_logs {
                    self.task_panel.add_pending_log(log_msg.clone());
                }
                if !result.task_panel_tracked.is_empty() {
                    self.task_panel
                        .apply_tracked(result.task_panel_tracked.clone());
                }
                if result.reclaim_terminal {
                    self.force_full_redraw = true;
                }
                for refresh in &result.panes_to_refresh {
                    let tab_idx = refresh.tab_id; // array index stored by file-op handlers
                    let tab_id = self.state.tabs.tabs[tab_idx].id;
                    let location = if refresh.pane == rwf_lib::model::ActivePane::Left {
                        self.state.tabs.tabs[tab_idx]
                            .left_pane
                            .current_location
                            .clone()
                    } else {
                        self.state.tabs.tabs[tab_idx]
                            .right_pane
                            .current_location
                            .clone()
                    };
                    let job = JobSpec::new(JobKind::ReadDirectory { location })
                        .with_requesting_pane(tab_id, refresh.pane)
                        .with_origin(rwf_lib::job::JobOrigin::Refresh);
                    // Keep showing old entries during refresh (no loading indicator)
                    if refresh.pane == rwf_lib::model::ActivePane::Left {
                        self.state.tabs.tabs[tab_idx].left_pane.active_job_id = Some(job.id);
                    } else {
                        self.state.tabs.tabs[tab_idx].right_pane.active_job_id = Some(job.id);
                    }
                    follow_up_jobs.push(job);
                }
                // Not submitted inline: a completion can ask for a
                // `SetClipboard` (a `ClipText` PipeToAction) or an editor
                // `SuspendAndRun`, both of which the pool rejects.
                follow_up_jobs.extend(result.jobs_to_start.iter().cloned());
            }
        }
        for job_spec in follow_up_jobs {
            self.submit_job(job_spec);
        }
        // Phase 7.5 D16: a refresh can move or remove the file the SideBySide viewer is
        // previewing, so re-run the same sync the cursor keys run.
        if !results.is_empty() && self.refresh_sbs_preview() {
            ui_changed = true;
        }
        ui_changed
    }

    /// Called whenever the cursor might have moved in SideBySide file-pane mode.
    /// For files: reloads the viewer if the location changed.
    /// Directory preview counts are computed inline in render_ui (no state needed).
    /// Returns true if a state change requires a redraw.
    fn refresh_sbs_preview(&mut self) -> bool {
        if !should_refresh_sbs(
            self.state.viewer.is_some(),
            self.state.ui.layout.viewer_layout,
            self.state.ui.mode,
        ) {
            return false;
        }

        let anchor = self.state.ui.layout.viewer_anchor_pane;
        let entry = {
            let tab = self.state.current_tab();
            match anchor {
                rwf_lib::model::ActivePane::Left => tab.left_pane.current_entry().cloned(),
                rwf_lib::model::ActivePane::Right => tab.right_pane.current_entry().cloned(),
            }
        };

        let Some(entry) = entry else {
            return false;
        };

        if entry.is_dir {
            // Dir preview is rendered inline in render_ui — just signal a redraw.
            true
        } else {
            // File: reload viewer if the location changed, auto-selecting mode by extension.
            let new_loc = entry.location.clone();
            let current_loc = self.state.viewer.as_ref().map(|v| v.location.clone());
            if current_loc.as_ref() == Some(&new_loc) {
                return false;
            }
            let mode = Self::default_viewer_mode(&new_loc);
            let result = rwf_lib::state::update_state(
                &mut self.state,
                Transition::ReloadViewer {
                    location: new_loc,
                    mode,
                },
            );
            for job_spec in result.jobs_to_start {
                self.pending_job_submission.push(job_spec);
            }
            true
        }
    }

    /// Choose the default viewer mode for a file based on its extension.
    /// Image/video files open in Image mode (7.24), other binaries in Hex mode;
    /// everything else opens in Text mode.
    fn default_viewer_mode(location: &rwf_lib::model::Location) -> rwf_lib::model::ViewerMode {
        if rwf_lib::media_preview::media_kind(std::path::Path::new(&location.display_path()))
            .is_some()
        {
            return rwf_lib::model::ViewerMode::Image;
        }
        let ext = std::path::Path::new(&location.display_path())
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_lowercase())
            .unwrap_or_default();
        let is_binary = matches!(
            ext.as_str(),
            "mp4"
                | "mp3"
                | "avi"
                | "mov"
                | "mkv"
                | "wmv"
                | "flv"
                | "m4v"
                | "m4a"
                | "aac"
                | "flac"
                | "wav"
                | "ogg"
                | "opus"
                | "wma"
                | "jpg"
                | "jpeg"
                | "png"
                | "gif"
                | "bmp"
                | "webp"
                | "tiff"
                | "tif"
                | "ico"
                | "exe"
                | "dll"
                | "so"
                | "dylib"
                | "pdb"
                | "lib"
                | "a"
                | "zip"
                | "7z"
                | "rar"
                | "tar"
                | "gz"
                | "bz2"
                | "xz"
                | "zst"
                | "pdf"
                | "db"
                | "sqlite"
                | "sqlite3"
                | "iso"
                | "img"
                | "dmg"
        );
        if is_binary {
            rwf_lib::model::ViewerMode::Hex
        } else {
            rwf_lib::model::ViewerMode::Text
        }
    }

    fn perform_leap_filter(&mut self) {
        let leap = match self.state.leap.as_ref() {
            Some(l) => l.clone(),
            None => return,
        };

        let local_filter = leap.local_filter().to_string();
        let raw_entries = self.state.active_pane().raw_entries.clone();

        let (filtered, cursor) = rwf_lib::leap_filter::apply_leap_filter(
            &raw_entries,
            &local_filter,
            &self.state.search,
            self.state.config.jump_nav.leap_migemo_enabled,
            self.state.config.jump_nav.leap_migemo_min_chars,
        );

        let filtered_entries: Vec<rwf_lib::model::FileEntry> =
            filtered.into_iter().cloned().collect();

        if filtered_entries.is_empty() && !local_filter.is_empty() {
            match self.state.config.jump_nav.no_match_feedback {
                rwf_lib::config::NoMatchFeedback::TaskPanel => {
                    let valid = self
                        .state
                        .leap
                        .as_ref()
                        .map(|l| l.last_valid_buffer.clone())
                        .unwrap_or_default();
                    let removed: String =
                        leap.buffer.trim_start_matches(valid.as_str()).to_string();
                    if let Some(ref mut l) = self.state.leap {
                        l.buffer = valid;
                    }
                    self.task_panel.add_log(
                        format!("Leap: no match — removed \"{}\"", removed),
                        crate::ui::task_panel::LogLevel::Warn,
                    );
                    // Re-run with the restored buffer
                    self.perform_leap_filter();
                }
                rwf_lib::config::NoMatchFeedback::Inline => {
                    rwf_lib::state::update_state(
                        &mut self.state,
                        rwf_lib::state::Transition::LeapApplyFilter {
                            filtered_entries: Vec::new(),
                            cursor: 0,
                        },
                    );
                }
            }
            return;
        }

        // Single-directory auto-enter
        if filtered_entries.len() == 1 && filtered_entries[0].is_dir && !local_filter.is_empty() {
            let dir_name = filtered_entries[0].name.clone();
            let new_dir = self
                .state
                .active_pane()
                .current_location
                .path()
                .map(|p| p.join(&dir_name))
                .unwrap_or_default();
            if let Some(ref mut l) = self.state.leap {
                l.push_separator(new_dir.clone());
                l.last_valid_buffer = l.buffer.clone();
            }
            let loc = rwf_lib::model::Location::Local(new_dir);
            let pane = self.state.ui.active_pane;
            let job_result = rwf_lib::state::update_state(
                &mut self.state,
                rwf_lib::state::Transition::ChangeLocation {
                    pane,
                    location: loc,
                },
            );
            for job_spec in job_result.jobs_to_start {
                self.pending_job_submission.push(job_spec);
            }
            return;
        }

        // Update last_valid_buffer when we have matches
        if !filtered_entries.is_empty() {
            let buf = self
                .state
                .leap
                .as_ref()
                .map(|l| l.buffer.clone())
                .unwrap_or_default();
            rwf_lib::state::update_state(
                &mut self.state,
                rwf_lib::state::Transition::LeapUpdateLastValid { buffer: buf },
            );
        }

        rwf_lib::state::update_state(
            &mut self.state,
            rwf_lib::state::Transition::LeapApplyFilter {
                filtered_entries,
                cursor,
            },
        );
    }

    fn perform_incremental_search(&mut self) {
        let query = self.state.search.query.clone();
        if query.is_empty() {
            return;
        }
        let pane = self.state.active_pane();
        if let Some(m) = self
            .state
            .search
            .find_next_index(&pane.entries, pane.cursor, &query)
        {
            self.state.active_pane_mut().cursor = m;
            let h = self.state.ui.layout.pane_height;
            self.state.active_pane_mut().update_scroll(h, 3);
        }
    }
}

/// Whether `refresh_sbs_preview` should do any work.
///
/// `UIMode::Viewer` is included, not just `Normal`: `restore_tab_ui_state` re-focuses the
/// viewer when a tab was left focused, and the anchor is re-pinned to the active pane on that
/// restore, so the viewer can be showing the previous tab's file. Within a single tab this
/// costs nothing — viewer-mode keys never reach `CursorMove`, so the anchor pane's cursor
/// cannot move and the caller's location-equality check bails out.
///
/// `ViewerSearch` / `ViewerCommand` stay excluded: `restore_tab_ui_state` never sets them,
/// so they would gain nothing, and reloading the buffer under an in-progress search or command
/// would discard its state.
fn should_refresh_sbs(
    has_viewer: bool,
    layout: rwf_lib::model::ViewerLayout,
    mode: rwf_lib::model::UIMode,
) -> bool {
    has_viewer
        && layout == rwf_lib::model::ViewerLayout::SideBySide
        && matches!(
            mode,
            rwf_lib::model::UIMode::Normal | rwf_lib::model::UIMode::Viewer
        )
}

#[cfg(test)]
mod suspended_command_tests {
    use super::*;

    fn fzf_available() -> bool {
        let probe = if cfg!(target_os = "windows") {
            "where"
        } else {
            "which"
        };
        std::process::Command::new(probe)
            .arg("fzf")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }

    #[test]
    fn shell_command_uses_cmd_d_c_on_windows() {
        // /D must precede /C so the user's AutoRun hook (Clink and friends) does not
        // run inside the transient shell and print into the terminal we just handed
        // over. See docs/IMPLICIT_CONTRACTS.md.
        let cmd = App::shell_command("echo hi", None);
        let program = cmd.get_program().to_string_lossy().into_owned();
        if cfg!(target_os = "windows") {
            assert_eq!(program, "cmd");
        } else {
            assert_eq!(program, "sh");
        }
    }

    #[test]
    fn shell_command_honours_an_explicit_shell() {
        let cmd = App::shell_command("pwd", Some("bash"));
        assert_eq!(cmd.get_program().to_string_lossy(), "bash");
    }

    /// End-to-end for everything a `Suspend: true` fzf entry does *except* the
    /// terminal handover itself: the shell invocation, the working directory, stdout
    /// capture, and the relative-path resolution that lets a picker's output drive
    /// navigation without a `join-path (pwd)` wrapper.
    ///
    /// fzf's interactive walker requires a TTY, which the test harness has not, so the
    /// candidates are piped in and `--filter` selects non-interactively. The plumbing
    /// under test is identical.
    #[test]
    fn fzf_output_resolves_to_a_parent_directory_and_a_cursor_target() {
        if !fzf_available() {
            eprintln!("skipping: fzf not on PATH");
            return;
        }
        let tmp = tempfile::tempdir().expect("tempdir");
        std::fs::write(tmp.path().join("target_file.txt"), b"x").expect("write");
        std::fs::write(tmp.path().join("other.txt"), b"x").expect("write");

        let lister = if cfg!(target_os = "windows") {
            "dir /b"
        } else {
            "ls"
        };
        let mut cmd = App::shell_command(&format!("{lister} | fzf --filter=target_file"), None);
        let out = cmd
            .current_dir(tmp.path())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .output()
            .expect("fzf runs");
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        assert_eq!(
            stdout.trim(),
            "target_file.txt",
            "fzf should print the relative name it matched"
        );

        // The output is relative; JumpToPath must resolve it against the pane directory
        // and, because it names a file, target the parent with the cursor on the file.
        let result = rwf_lib::pipe_to_action::process_pipe_to_action(
            &rwf_lib::pipe_to_action::PipeToAction::JumpToPath,
            stdout.trim(),
            tmp.path(),
        )
        .expect("relative file resolves");

        match result {
            rwf_lib::pipe_to_action::PipeToActionResult::JumpToPath {
                location: rwf_lib::model::Location::Local(path),
                cursor_name,
            } => {
                assert_eq!(path, tmp.path());
                assert_eq!(cursor_name.as_deref(), Some("target_file.txt"));
            }
            other => panic!("expected JumpToPath, got {other:?}"),
        }
    }
}

#[cfg(test)]
mod key_repeat_debounce_tests {
    use super::*;
    use crossterm::event::KeyEventKind;

    fn test_app() -> App {
        let state = rwf_lib::AppState::new(rwf_lib::AppConfig::default());
        App::with_state_and_keybindings(state, false, rwf_lib::KeyBindings::default())
    }

    // Regression test for: a dialog list (e.g. Select Drive) silently dropping every other
    // Down/Up press when a user taps at ordinary human speed. Root cause was that a swallowed
    // repeat never updated `last_key_press`, so two genuinely distinct keypresses of the same
    // key landing within `key_repeat_delay_ms` of each other were indistinguishable from a
    // held-key OS auto-repeat burst. Windows reliably reports a Release between distinct
    // presses (confirmed in crossterm's WindowsEventSource), so a Release seen in between is
    // used to tell the two cases apart.
    #[tokio::test]
    async fn distinct_press_after_release_is_never_throttled() {
        let mut app = test_app();
        let t0 = Instant::now();

        assert!(app.should_process_key_repeat("Down", KeyEventKind::Press, t0));

        // Genuine key-up observed before the next press.
        assert!(!app.should_process_key_repeat("Down", KeyEventKind::Release, t0));

        // Second press arrives well within key_repeat_delay_ms (default 300ms), but since a
        // Release was seen in between, it must be accepted immediately, not throttled.
        let t1 = t0 + Duration::from_millis(100);
        assert!(app.should_process_key_repeat("Down", KeyEventKind::Press, t1));
    }

    #[tokio::test]
    async fn held_key_without_release_is_throttled_then_repeats() {
        let mut app = test_app();
        let t0 = Instant::now();

        assert!(app.should_process_key_repeat("Down", KeyEventKind::Press, t0));

        // No Release observed: a genuine OS auto-repeat burst from a held key.
        let t1 = t0 + Duration::from_millis(100); // < key_repeat_delay_ms (300)
        assert!(!app.should_process_key_repeat("Down", KeyEventKind::Press, t1));

        let t2 = t0 + Duration::from_millis(350); // >= key_repeat_delay_ms
        assert!(app.should_process_key_repeat("Down", KeyEventKind::Press, t2));

        let t3 = t2 + Duration::from_millis(20); // >= key_repeat_rate_ms (15)
        assert!(app.should_process_key_repeat("Down", KeyEventKind::Press, t3));
    }

    #[tokio::test]
    async fn different_key_is_never_throttled() {
        let mut app = test_app();
        let t0 = Instant::now();

        assert!(app.should_process_key_repeat("Down", KeyEventKind::Press, t0));
        let t1 = t0 + Duration::from_millis(10);
        assert!(app.should_process_key_repeat("Up", KeyEventKind::Press, t1));
    }
}

#[cfg(test)]
mod polling_loop_tests {
    use super::*;
    use rwf_lib::model::Location;

    /// Phase 7.5 D14: a due poll goes to the dedicated poll pool, never the user pool,
    /// and its result reaches the pane through the normal event path.
    #[tokio::test]
    async fn a_due_poll_runs_on_the_poll_pool_and_updates_the_pane() {
        let left = tempfile::TempDir::new().expect("temp dir");
        let right = tempfile::TempDir::new().expect("temp dir");
        std::fs::write(left.path().join("outside.txt"), b"x").expect("write");
        let mut state = rwf_lib::AppState::new(rwf_lib::AppConfig::default());
        state.config.polling_interval_ms = 1000;
        {
            let tab = state.current_tab_mut();
            tab.left_pane.current_location = Location::Local(left.path().to_path_buf());
            tab.right_pane.current_location = Location::Local(right.path().to_path_buf());
        }
        let mut app =
            App::with_state_and_keybindings(state, false, rwf_lib::KeyBindings::default());

        assert!(
            app.poll_if_due(Instant::now()),
            "both panes are due at start"
        );
        assert!(
            !app.has_active_jobs(),
            "polls do not keep the spinner running"
        );

        let mut user_pool_events = 0;
        for _ in 0..400 {
            if let Some(pool) = app.worker_pool.as_mut() {
                user_pool_events += rwf_lib::process_pending_events(pool, &mut app.state).len();
            }
            if let Some(pool) = app.poll_pool.as_mut() {
                rwf_lib::process_pending_events(pool, &mut app.state);
            }
            if !app.state.poll_in_flight() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        assert!(!app.state.poll_in_flight(), "both polls completed");
        assert_eq!(user_pool_events, 0, "nothing ran on the user pool");
        let names: Vec<_> = app
            .state
            .current_tab()
            .left_pane
            .entries
            .iter()
            .map(|e| e.name.clone())
            .collect();
        assert_eq!(names, vec!["outside.txt".to_string()]);
        assert!(
            !app.poll_if_due(Instant::now()),
            "not due again until the interval passes"
        );
    }

    /// Phase 7.5 D17: a `FocusGained` terminal event polls the visible panes at once.
    #[tokio::test]
    async fn focus_gained_makes_the_visible_panes_due_at_once() {
        let mut state = rwf_lib::AppState::new(rwf_lib::AppConfig::default());
        state.config.polling_interval_ms = 1000;
        {
            let tab = state.current_tab_mut();
            tab.left_pane.current_location = Location::Local(r"C:\work".into());
            tab.right_pane.current_location = Location::Local(r"D:\data".into());
        }
        let mut app =
            App::with_state_and_keybindings(state, false, rwf_lib::KeyBindings::default());
        app.poll_if_due(Instant::now());
        let polls: Vec<_> = app
            .state
            .polling
            .in_flight
            .values()
            .map(|p| p.job_id)
            .collect();
        for job_id in polls {
            rwf_lib::state::update_state(
                &mut app.state,
                rwf_lib::state::Transition::CompleteJob {
                    job_id,
                    result: rwf_lib::job::OpResult::Cancelled,
                },
            );
        }
        assert!(!app.poll_if_due(Instant::now()), "settled");

        app.handle_terminal_event(Event::FocusGained);

        assert!(
            app.poll_if_due(Instant::now()),
            "focus gained polls at once"
        );
    }
}

#[cfg(test)]
mod sbs_refresh_sync_tests {
    use super::*;
    use rwf_lib::model::{ActivePane, FileEntry, Location, ViewerMode};
    use rwf_lib::state::{update_state, Transition};

    fn file(name: &str) -> FileEntry {
        FileEntry {
            name: name.to_string(),
            location: Location::Local(format!("/test/{name}").into()),
            size: 1,
            is_dir: false,
            is_hidden: false,
            modified: std::time::SystemTime::UNIX_EPOCH,
            marked: false,
            calculated_size: None,
            is_symlink: false,
            link_target: None,
            link_kind: None,
        }
    }

    #[test]
    fn media_files_default_to_image_mode_and_other_binaries_to_hex() {
        let local = |p: &str| Location::Local(std::path::PathBuf::from(p));
        assert_eq!(
            App::default_viewer_mode(&local("/t/a.PNG")),
            ViewerMode::Image
        );
        assert_eq!(
            App::default_viewer_mode(&local("/t/a.mkv")),
            ViewerMode::Image
        );
        assert_eq!(
            App::default_viewer_mode(&local("/t/a.mp3")),
            ViewerMode::Hex
        );
        assert_eq!(
            App::default_viewer_mode(&local("/t/a.exe")),
            ViewerMode::Hex
        );
        assert_eq!(
            App::default_viewer_mode(&local("/t/a.rs")),
            ViewerMode::Text
        );
    }

    /// Phase 7.5 D16: when a refresh removes the file the SideBySide viewer previews,
    /// the preview follows the cursor instead of showing the deleted file.
    #[tokio::test]
    async fn a_refresh_that_removes_the_previewed_file_moves_the_preview() {
        let state = rwf_lib::AppState::new(rwf_lib::AppConfig::default());
        let mut app =
            App::with_state_and_keybindings(state, false, rwf_lib::KeyBindings::default());
        update_state(
            &mut app.state,
            Transition::OpenSideBySideViewer {
                location: file("a.txt").location,
                mode: ViewerMode::Text,
            },
        );
        let anchor = app.state.ui.layout.viewer_anchor_pane;
        {
            let tab = app.state.current_tab_mut();
            let pane = match anchor {
                ActivePane::Left => &mut tab.left_pane,
                ActivePane::Right => &mut tab.right_pane,
            };
            pane.current_location = Location::Local("/test".into());
            pane.raw_entries = vec![file("a.txt"), file("b.txt")];
            pane.entries = pane.raw_entries.clone();
            pane.cursor = 0;
        }

        let read = update_state(&mut app.state, Transition::Refresh { pane: anchor })
            .jobs_to_start
            .remove(0);
        app.state.jobs.start_job(read.clone());
        let completed = update_state(
            &mut app.state,
            Transition::CompleteJob {
                job_id: read.id,
                result: rwf_lib::job::OpResult::Success(rwf_lib::job::SuccessData::DirectoryRead(
                    vec![file("b.txt")],
                )),
            },
        );
        app.apply_worker_results(&[completed]);

        assert_eq!(
            app.state.viewer.as_ref().map(|v| v.location.clone()),
            Some(file("b.txt").location)
        );
    }
}

#[cfg(test)]
mod force_full_redraw_tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    fn test_app() -> App {
        let state = rwf_lib::AppState::new(rwf_lib::AppConfig::default());
        App::with_state_and_keybindings(state, false, rwf_lib::KeyBindings::default())
    }

    // Regression test for: Ctrl+L ("force full redraw") not actually fixing screen
    // corruption left by an external process (e.g. a stray console message from a shell
    // AutoRun hook). A plain re-render is a diff against ratatui's own buffer and can't
    // repaint cells RWF's own state didn't change — render() must terminal.clear() first,
    // which this flag signals it to do on the very next call.
    #[tokio::test]
    async fn ctrl_l_sets_force_full_redraw_flag() {
        let mut app = test_app();
        assert!(!app.force_full_redraw);

        app.handle_key_event(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL));

        assert!(app.force_full_redraw);
    }

    // Bundle 20260919-133522: fzf run without `Suspend` left the alternate screen on
    // exit and rwf kept drawing onto PowerShell's buffer until restarted.
    #[tokio::test]
    async fn a_finished_unsuspended_custom_function_forces_a_full_redraw() {
        let mut app = test_app();
        let mut result = rwf_lib::state::StateUpdateResult::none();
        result.reclaim_terminal = true;

        app.apply_worker_results(&[result]);

        assert!(app.force_full_redraw);
    }

    #[tokio::test]
    async fn ordinary_worker_results_do_not_force_a_redraw() {
        let mut app = test_app();
        app.apply_worker_results(&[rwf_lib::state::StateUpdateResult::with_ui_change()]);
        assert!(!app.force_full_redraw);
    }
}

/// Diagnostic reproduction for the reported "leap arrow-nav lands on unexpected entries" bug.
/// Not (yet) a pass/fail regression test — it prints observed state after each step so the
/// hypothesis (navigation_cache being polluted by leap's temporarily-filtered entries list)
/// can be confirmed or refuted against a real filesystem + real worker pool before deciding
/// on a fix. Run with `cargo test -p rwf leap_investigation -- --nocapture --test-threads=1`.
#[cfg(test)]
mod leap_investigation {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use rwf_lib::job::JobSpec;
    use rwf_lib::model::{FileEntry, Location};
    use std::time::SystemTime;
    use tempfile::TempDir;

    fn dir_entry(name: &str, path: &std::path::Path) -> FileEntry {
        FileEntry {
            name: name.to_string(),
            location: Location::Local(path.to_path_buf()),
            size: 0,
            is_dir: true,
            is_hidden: false,
            modified: SystemTime::now(),
            marked: false,
            calculated_size: None,
            is_symlink: false,
            link_target: None,
            link_kind: None,
        }
    }

    fn press(app: &mut App, code: KeyCode) {
        app.handle_key_event(KeyEvent::new(code, KeyModifiers::NONE));
    }

    /// Submits whatever ReadDirectory jobs the last key produced and waits for them to
    /// complete against the real (tempdir-backed) worker pool, mirroring what `App::run`'s
    /// main loop does each tick.
    async fn flush_jobs(app: &mut App) {
        let jobs: Vec<JobSpec> = app.pending_job_submission.drain(..).collect();
        let mut submitted = Vec::new();
        for job_spec in jobs {
            // Mirrors the drain's main-thread interception. Without it this helper
            // would hand `SetClipboard` to the pool — the very bug it should catch.
            if let JobKind::SetClipboard { text } = &job_spec.kind {
                let text = text.clone();
                app.run_clipboard_job(&text);
                continue;
            }
            submitted.push(job_spec.id);
            app.state.jobs.start_job(job_spec.clone());
            if let Some(pool) = app.worker_pool.as_ref() {
                pool.submit_job(job_spec);
            }
        }
        // A job reports `Started` before it completes, so waiting for the first
        // event is not enough: wait until none of the submitted jobs is active.
        for _ in 0..200 {
            if let Some(pool) = app.worker_pool.as_mut() {
                rwf_lib::process_pending_events(pool, &mut app.state);
            }
            if !submitted
                .iter()
                .any(|id| app.state.jobs.active.contains_key(id))
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    fn dump(app: &App, label: &str) {
        let pane = app.state.active_pane();
        let names: Vec<&str> = pane.entries.iter().map(|e| e.name.as_str()).collect();
        eprintln!(
            "[{label}] location={} cursor={} entries={:?} leap_buffer={:?}",
            pane.current_location.display_path(),
            pane.cursor,
            names,
            app.state.leap.as_ref().map(|l| l.buffer.clone())
        );
    }

    /// This began as a diagnostic repro for a reported bug ("leap right/left arrow navigation
    /// lands on unexpected entries") using the exact D:\ftest1\test2\test3\test4 tree and
    /// keystroke sequence from the report. Against a clean session (no pre-existing stale
    /// navigation_cache/DirectoryCache entries) it did NOT reproduce the anomaly — Right/Left
    /// correctly track one real directory level at a time via dir_stack. It's kept as a
    /// regression test locking in that correct behavior; the most likely real contributor to
    /// the reported bug (navigation_cache never being invalidated on delete/rename, so a
    /// stale cursor from an earlier session could resurface after recreating a same-named
    /// directory) is covered separately in cache_integration_tests.rs.
    #[tokio::test]
    async fn repro_d_ftest1_test2_test3_test4() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().to_path_buf();
        std::fs::create_dir(root.join("AAA_first")).unwrap();
        std::fs::create_dir(root.join("backup")).unwrap();
        std::fs::create_dir_all(
            root.join("ftest1")
                .join("test2")
                .join("test3")
                .join("test4"),
        )
        .unwrap();

        let mut state = rwf_lib::AppState::new(rwf_lib::AppConfig::default());
        let root_entries = vec![
            dir_entry("AAA_first", &root.join("AAA_first")),
            dir_entry("backup", &root.join("backup")),
            dir_entry("ftest1", &root.join("ftest1")),
        ];
        state.current_tab_mut().left_pane.current_location = Location::Local(root.clone());
        state.current_tab_mut().left_pane.raw_entries = root_entries.clone();
        state.current_tab_mut().left_pane.entries = root_entries.clone();
        state.current_tab_mut().left_pane.cursor = 1; // "backup" — matches the reported starting cursor
        state
            .cache
            .insert(Location::Local(root.clone()), root_entries);

        let mut app =
            App::with_state_and_keybindings(state, false, rwf_lib::KeyBindings::default());

        press(&mut app, KeyCode::F(3));
        dump(&app, "after F3 (enter leap)");
        eprintln!(
            "  root_cursor captured = {}",
            app.state.leap.as_ref().unwrap().root_cursor
        );

        press(&mut app, KeyCode::Char('f'));
        app.perform_leap_filter();
        flush_jobs(&mut app).await;
        dump(&app, "after 'f'");

        press(&mut app, KeyCode::Char('t'));
        app.perform_leap_filter();
        flush_jobs(&mut app).await;
        dump(&app, "after 't'");

        // "ft" is a unique prefix match for ftest1 at the root, so typing it alone
        // auto-enters ftest1 — Right/Left haven't been pressed yet at this point.
        assert_eq!(
            app.state.active_pane().current_location,
            Location::Local(root.join("ftest1"))
        );

        press(&mut app, KeyCode::Right);
        flush_jobs(&mut app).await;
        dump(&app, "after Right #1");

        // Right must descend into ftest1's actual only child, test2 — not skip ahead.
        assert_eq!(
            app.state.active_pane().current_location,
            Location::Local(root.join("ftest1").join("test2"))
        );
        assert_eq!(app.state.active_pane().entries[0].name, "test3");

        press(&mut app, KeyCode::Left);
        flush_jobs(&mut app).await;
        dump(&app, "after Left #1");

        // Left must go back exactly one level (to ftest1), not further.
        assert_eq!(
            app.state.active_pane().current_location,
            Location::Local(root.join("ftest1"))
        );
        assert_eq!(app.state.active_pane().entries[0].name, "test2");

        // Inspect what navigation_cache thinks D:\'s cursor is at this point, independent
        // of whatever ChangeLocation currently has in pane.entries.
        let root_loc = Location::Local(root.clone());
        eprintln!(
            "  navigation_cache.restore(root) = {:?}",
            app.state.navigation_cache.restore(&root_loc)
        );
    }

    /// Regression test for "Esc should return to where leap mode started, but stays at the
    /// leap-navigated directory instead". Descends two levels via leap, then presses Escape,
    /// and checks the pane actually lands back on the original (pre-leap) directory.
    #[tokio::test]
    async fn escape_restores_original_pre_leap_directory() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().to_path_buf();
        std::fs::create_dir_all(root.join("lc").join("op")).unwrap();

        let mut state = rwf_lib::AppState::new(rwf_lib::AppConfig::default());
        let root_entries = vec![dir_entry("lc", &root.join("lc"))];
        state.current_tab_mut().left_pane.current_location = Location::Local(root.clone());
        state.current_tab_mut().left_pane.raw_entries = root_entries.clone();
        state.current_tab_mut().left_pane.entries = root_entries.clone();
        state.current_tab_mut().left_pane.cursor = 0;
        state
            .cache
            .insert(Location::Local(root.clone()), root_entries);

        let mut app =
            App::with_state_and_keybindings(state, false, rwf_lib::KeyBindings::default());

        press(&mut app, KeyCode::F(3));
        dump(&app, "after F3 (enter leap)");

        press(&mut app, KeyCode::Char('l'));
        press(&mut app, KeyCode::Char('c'));
        app.perform_leap_filter();
        flush_jobs(&mut app).await;
        dump(&app, "after 'lc' (auto-enter lc)");

        press(&mut app, KeyCode::Char('o'));
        press(&mut app, KeyCode::Char('p'));
        app.perform_leap_filter();
        flush_jobs(&mut app).await;
        dump(&app, "after 'op' (auto-enter op)");

        assert_eq!(
            app.state.active_pane().current_location,
            Location::Local(root.join("lc").join("op")),
            "sanity check: leap should have navigated two levels deep before Escape"
        );

        press(&mut app, KeyCode::Esc);
        flush_jobs(&mut app).await;
        dump(&app, "after Escape");

        assert_eq!(
            app.state.active_pane().current_location,
            Location::Local(root.clone()),
            "Escape must restore the directory leap mode was entered from"
        );
    }

    /// Investigates a reported behavior: typing "ft 1" in leap mode (space as an AND-segment
    /// separator, per leap_filter::parse_segments) is expected to narrow ["ftest1", "ftest2"]
    /// down to just "ftest1" (only it contains "1"), but a screenshot showed both still
    /// listed after typing the space and the digit.
    #[tokio::test]
    async fn space_separated_segments_and_filter_narrows_to_match() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().to_path_buf();
        std::fs::create_dir(root.join("ftest1")).unwrap();
        std::fs::create_dir(root.join("ftest2")).unwrap();

        let mut state = rwf_lib::AppState::new(rwf_lib::AppConfig::default());
        let root_entries = vec![
            dir_entry("ftest1", &root.join("ftest1")),
            dir_entry("ftest2", &root.join("ftest2")),
        ];
        state.current_tab_mut().left_pane.current_location = Location::Local(root.clone());
        state.current_tab_mut().left_pane.raw_entries = root_entries.clone();
        state.current_tab_mut().left_pane.entries = root_entries.clone();
        state.current_tab_mut().left_pane.cursor = 0;
        state
            .cache
            .insert(Location::Local(root.clone()), root_entries);

        let mut app =
            App::with_state_and_keybindings(state, false, rwf_lib::KeyBindings::default());

        press(&mut app, KeyCode::F(3));
        dump(&app, "after F3 (enter leap)");

        for c in ['f', 't'] {
            press(&mut app, KeyCode::Char(c));
        }
        app.perform_leap_filter();
        flush_jobs(&mut app).await;
        dump(&app, "after 'ft'");

        press(&mut app, KeyCode::Char(' '));
        eprintln!(
            "  leap.buffer immediately after space keypress = {:?}",
            app.state.leap.as_ref().map(|l| l.buffer.clone())
        );
        app.perform_leap_filter();
        flush_jobs(&mut app).await;
        dump(&app, "after 'ft '");

        press(&mut app, KeyCode::Char('1'));
        eprintln!(
            "  leap.buffer immediately after '1' keypress = {:?}",
            app.state.leap.as_ref().map(|l| l.buffer.clone())
        );
        eprintln!(
            "  use_migemo={} dict_loaded={} regex_for_'1'={:?}",
            app.state.search.use_migemo,
            app.state.search.is_migemo_dict_loaded(),
            app.state.search.get_migemo_regex("1", false)
        );
        app.perform_leap_filter();
        flush_jobs(&mut app).await;
        dump(&app, "after 'ft 1'");

        // "ft 1" now uniquely matches only ftest1 (ftest2 correctly excluded), so the
        // existing single-match auto-enter behavior navigates straight into it.
        assert_eq!(
            app.state.active_pane().current_location,
            Location::Local(root.join("ftest1")),
            "\"ft 1\" (AND of segments \"ft\" and \"1\") should match only ftest1 and auto-enter it"
        );
    }
}

/// Phase 7.7 Task 14: confirming a "move to trash" DeleteConfirm dialog must register a
/// background job with a trash-specific label ("Move '...' to Trash"), same as a real
/// (non-trash) Delete already does via `delete_job_name`. Before Task 14 this fell through
/// the `if let JobKind::Delete { .. }` check in app.rs (which only matches the physical-delete
/// job kind) and the job never appeared in the task panel with any name at all.
/// Browsing archives as virtual folders through the real App and worker pool
/// (plan/8.11): Enter into an archive, into a directory inside it, back out with
/// Backspace, and copy a file out of the archive into the other pane.
#[cfg(test)]
mod archive_virtual_folder_tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use rwf_lib::backend::ArchiveHandler;
    use rwf_lib::model::{FileEntry, Location};
    use std::path::{Path, PathBuf};
    use std::time::SystemTime;
    use tempfile::TempDir;

    fn entry(path: &Path, is_dir: bool) -> FileEntry {
        FileEntry {
            name: path.file_name().unwrap().to_string_lossy().into_owned(),
            location: Location::Local(path.to_path_buf()),
            size: if is_dir {
                0
            } else {
                std::fs::metadata(path).unwrap().len()
            },
            is_dir,
            is_hidden: false,
            modified: SystemTime::now(),
            marked: false,
            calculated_size: None,
            is_symlink: false,
            link_target: None,
            link_kind: None,
        }
    }

    /// One deliberate key press (not a held-key repeat: the same key twice in a row
    /// within the repeat delay would otherwise be debounced).
    fn press(app: &mut App, code: KeyCode) {
        app.last_key_press = None;
        app.keys_currently_held.clear();
        app.handle_key_event(KeyEvent::new(code, KeyModifiers::NONE));
    }

    /// Submit what the last keys queued and process results until no job is left
    /// running (or 5 s pass), like `App::run`'s loop.
    async fn settle(app: &mut App) {
        for _ in 0..1000 {
            let jobs: Vec<rwf_lib::job::JobSpec> = app.pending_job_submission.drain(..).collect();
            for job_spec in jobs {
                app.state.jobs.start_job(job_spec.clone());
                if let Some(pool) = app.worker_pool.as_ref() {
                    pool.submit_job(job_spec);
                }
            }
            if let Some(pool) = app.worker_pool.as_mut() {
                let results = rwf_lib::process_pending_events(pool, &mut app.state);
                for r in results {
                    app.pending_job_submission.extend(r.jobs_to_start);
                }
            }
            let busy = !app.pending_job_submission.is_empty()
                || app.state.active_pane().is_loading
                || app.state.opposite_pane().is_loading;
            if !busy {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("jobs did not settle");
    }

    fn names(app: &App) -> Vec<String> {
        let mut v: Vec<String> = app
            .state
            .active_pane()
            .entries
            .iter()
            .map(|e| e.name.clone())
            .collect();
        v.sort();
        v
    }

    fn cursor_to(app: &mut App, name: &str) {
        let pane = app.state.active_pane();
        let i = pane
            .entries
            .iter()
            .position(|e| e.name == name)
            .unwrap_or_else(|| {
                panic!("{name} not in {:?}", names(app));
            });
        app.state.active_pane_mut().cursor = i;
    }

    fn inner_of(app: &App) -> Option<(PathBuf, PathBuf)> {
        match &app.state.active_pane().current_location {
            Location::Archive {
                archive_path,
                inner_path,
            } => match archive_path.as_ref() {
                Location::Local(p) => Some((p.clone(), inner_path.clone())),
                _ => None,
            },
            _ => None,
        }
    }

    async fn make_zip(dir: &Path) -> PathBuf {
        let src = dir.join("src");
        std::fs::create_dir_all(src.join("docs").join("deep")).unwrap();
        std::fs::write(src.join("readme.txt"), b"hello").unwrap();
        std::fs::write(src.join("docs").join("日本語.txt"), "あいう".as_bytes()).unwrap();
        std::fs::write(src.join("docs").join("deep").join("x.bin"), [7u8; 300]).unwrap();
        let zip = dir.join("t.zip");
        rwf_lib::backend::ZipArchiveHandler::new()
            .create_archive(
                &[
                    Location::Local(src.join("readme.txt")),
                    Location::Local(src.join("docs")),
                ],
                &Location::Local(zip.clone()),
                &tokio_util::sync::CancellationToken::new(),
            )
            .await
            .unwrap();
        zip
    }

    /// An App whose left pane lists `files` in `root` and whose right pane is `out`.
    fn app_at(root: &Path, files: &[PathBuf], out: &Path) -> App {
        let mut state = rwf_lib::AppState::new(rwf_lib::AppConfig::default());
        let entries: Vec<FileEntry> = files.iter().map(|p| entry(p, false)).collect();
        let tab = state.current_tab_mut();
        tab.left_pane.current_location = Location::Local(root.to_path_buf());
        tab.left_pane.raw_entries = entries.clone();
        tab.left_pane.entries = entries.clone();
        tab.left_pane.cursor = 0;
        tab.right_pane.current_location = Location::Local(out.to_path_buf());
        tab.right_pane.raw_entries = Vec::new();
        tab.right_pane.entries = Vec::new();
        state
            .cache
            .insert(Location::Local(root.to_path_buf()), entries);
        App::with_state_and_keybindings(state, false, rwf_lib::KeyBindings::default())
    }

    #[tokio::test]
    async fn enter_browse_and_leave_a_zip_with_subdirectories() {
        let tmp = TempDir::new().unwrap();
        let zip = make_zip(tmp.path()).await;
        let out = tmp.path().join("out");
        std::fs::create_dir_all(&out).unwrap();
        let mut app = app_at(tmp.path(), std::slice::from_ref(&zip), &out);

        press(&mut app, KeyCode::Enter);
        settle(&mut app).await;
        assert_eq!(inner_of(&app), Some((zip.clone(), PathBuf::new())));
        assert_eq!(names(&app), ["docs", "readme.txt"]);

        cursor_to(&mut app, "docs");
        press(&mut app, KeyCode::Enter);
        settle(&mut app).await;
        assert_eq!(inner_of(&app), Some((zip.clone(), PathBuf::from("docs"))));
        assert_eq!(names(&app), ["deep", "日本語.txt"]);

        cursor_to(&mut app, "deep");
        press(&mut app, KeyCode::Enter);
        settle(&mut app).await;
        assert_eq!(names(&app), ["x.bin"]);
        assert_eq!(app.state.active_pane().entries[0].size, 300);

        press(&mut app, KeyCode::Backspace);
        settle(&mut app).await;
        assert_eq!(inner_of(&app), Some((zip.clone(), PathBuf::from("docs"))));
        press(&mut app, KeyCode::Backspace);
        settle(&mut app).await;
        assert_eq!(inner_of(&app), Some((zip.clone(), PathBuf::new())));
        press(&mut app, KeyCode::Backspace);
        settle(&mut app).await;
        assert_eq!(
            app.state.active_pane().current_location,
            Location::Local(tmp.path().to_path_buf()),
            "Backspace at the archive root leaves the archive"
        );
    }

    /// Wait until `path` exists with `len` bytes, settling jobs meanwhile.
    async fn wait_for(app: &mut App, path: &Path, len: u64) {
        for _ in 0..400 {
            settle(app).await;
            if std::fs::metadata(path).map(|m| m.len()).ok() == Some(len) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// Press a key, then confirm any dialog it opened (conflict prompts) with Enter.
    fn press_and_confirm(app: &mut App, code: KeyCode) {
        press(app, code);
        for _ in 0..3 {
            if app.state.dialogs.stack.is_empty() {
                break;
            }
            press(app, KeyCode::Enter);
        }
    }

    /// `c` inside a virtual folder copies a file, and a directory with its subtree,
    /// out of the archive into the other pane.
    #[tokio::test]
    async fn copy_out_of_a_virtual_folder() {
        let tmp = TempDir::new().unwrap();
        let zip = make_zip(tmp.path()).await;
        let out = tmp.path().join("out");
        std::fs::create_dir_all(&out).unwrap();
        let mut app = app_at(tmp.path(), std::slice::from_ref(&zip), &out);

        press(&mut app, KeyCode::Enter);
        settle(&mut app).await;
        cursor_to(&mut app, "docs");
        press(&mut app, KeyCode::Enter);
        settle(&mut app).await;

        cursor_to(&mut app, "日本語.txt");
        press_and_confirm(&mut app, KeyCode::Char('c'));
        let copied = out.join("日本語.txt");
        wait_for(&mut app, &copied, 9).await;
        assert_eq!(std::fs::read_to_string(&copied).unwrap(), "あいう");

        cursor_to(&mut app, "deep");
        press_and_confirm(&mut app, KeyCode::Char('c'));
        let nested = out.join("deep").join("x.bin");
        wait_for(&mut app, &nested, 300).await;
        assert_eq!(std::fs::read(&nested).unwrap(), [7u8; 300]);

        // Copying the same file again goes through the conflict check and overwrites.
        std::fs::write(&copied, b"stale").unwrap();
        cursor_to(&mut app, "日本語.txt");
        press_and_confirm(&mut app, KeyCode::Char('c'));
        wait_for(&mut app, &copied, 9).await;
        assert_eq!(std::fs::read_to_string(&copied).unwrap(), "あいう");
        assert!(app.state.dialogs.stack.is_empty(), "dialog left open");
    }

    /// `u` on an archive file: confirm the dialog, the whole archive lands in the
    /// other pane.
    #[tokio::test]
    async fn extract_a_rar_and_a_zip_into_the_other_pane() {
        if cfg!(windows) && rwf_7zlib_available().is_none() {
            eprintln!("skipping: no 7-Zip on this Windows machine");
            return;
        }
        let tmp = TempDir::new().unwrap();
        let rar = tmp.path().join("e.rar");
        std::fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../rwf-lib/test_data/editd169e.rar"),
            &rar,
        )
        .unwrap();
        let zip = make_zip(tmp.path()).await;
        let out = tmp.path().join("out");
        std::fs::create_dir_all(&out).unwrap();
        let mut app = app_at(tmp.path(), &[rar.clone(), zip.clone()], &out);
        for (name, probe, len) in [
            ("e.rar", out.join("editdisk.exe"), 560_640u64),
            ("t.zip", out.join("docs").join("deep").join("x.bin"), 300),
        ] {
            cursor_to(&mut app, name);
            press(&mut app, KeyCode::Char('u'));
            assert!(
                !app.state.dialogs.stack.is_empty(),
                "{name}: no extraction dialog"
            );
            press(&mut app, KeyCode::Enter);
            for _ in 0..400 {
                settle(&mut app).await;
                if probe.exists() && std::fs::metadata(&probe).unwrap().len() == len {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert_eq!(
                std::fs::metadata(&probe).map(|m| m.len()).ok(),
                Some(len),
                "{name}"
            );
            assert!(
                app.state.dialogs.stack.is_empty(),
                "{name}: dialog left open"
            );
        }
    }

    /// RAR (7z.dll on Windows; unrar-ng on Linux / macOS) as a virtual folder.
    #[tokio::test]
    async fn rar_opens_as_a_virtual_folder() {
        let rar = Path::new(env!("CARGO_MANIFEST_DIR")).join("../rwf-lib/test_data/editd169e.rar");
        if cfg!(windows) && rwf_7zlib_available().is_none() {
            eprintln!("skipping: no 7-Zip on this Windows machine");
            return;
        }
        let tmp = TempDir::new().unwrap();
        let local = tmp.path().join("e.rar");
        std::fs::copy(&rar, &local).unwrap();
        let mut app = app_at(tmp.path(), std::slice::from_ref(&local), tmp.path());
        press(&mut app, KeyCode::Enter);
        settle(&mut app).await;
        assert_eq!(inner_of(&app), Some((local, PathBuf::new())));
        assert_eq!(
            names(&app),
            [
                "editdisk.cnt",
                "editdisk.exe",
                "editdisk.hlp",
                "editdisk.ini",
                "readme.txt",
                "types.ini"
            ]
        );
    }

    fn rwf_7zlib_available() -> Option<()> {
        let candidates =
            [std::env::var_os("ProgramFiles")
                .map(|d| PathBuf::from(d).join("7-Zip").join("7z.dll"))];
        candidates
            .into_iter()
            .flatten()
            .any(|p| p.is_file())
            .then_some(())
    }
}

#[cfg(test)]
mod trash_job_panel_tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use rwf_lib::dialog::Dialog;
    use rwf_lib::model::Location;
    use tempfile::TempDir;

    fn test_app_with_delete_confirm_dialog(to_trash: bool) -> App {
        let tmp = TempDir::new().unwrap();
        let file_path = tmp.path().join("doomed.txt");
        std::fs::write(&file_path, b"bye").unwrap();

        let mut state = rwf_lib::AppState::new(rwf_lib::AppConfig::default());
        let targets = vec![(Location::Local(file_path), false)];
        state
            .dialogs
            .push(Dialog::delete_confirm(targets, to_trash, false));
        // Keep the TempDir alive for the file's lifetime by leaking it — the test only
        // needs the path to exist long enough for App construction/confirm, not beyond.
        std::mem::forget(tmp);

        App::with_state_and_keybindings(state, false, rwf_lib::KeyBindings::default())
    }

    #[tokio::test]
    async fn confirming_move_to_trash_registers_trash_labeled_background_job() {
        let mut app = test_app_with_delete_confirm_dialog(true);

        app.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

        let job = app
            .state
            .background_jobs
            .get_all_jobs()
            .next()
            .expect("confirming a move-to-trash dialog should register a background job");
        assert_eq!(job.name, "Move 'doomed.txt' to Trash");
    }

    #[tokio::test]
    async fn confirming_physical_delete_still_registers_delete_labeled_background_job() {
        let mut app = test_app_with_delete_confirm_dialog(false);

        app.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

        let job = app
            .state
            .background_jobs
            .get_all_jobs()
            .next()
            .expect("confirming a delete dialog should register a background job");
        assert_eq!(job.name, "Delete 'doomed.txt'");
    }
}

/// Phase 7.7 Task 19: confirming the "Configuration Editor Closed / Reload configuration?"
/// dialog through the real key -> dialog -> confirm pipeline was a no-op — `DialogContent::
/// Confirmation` had no arm in `process_dialog_confirmation`, so it fell through to the
/// catch-all `_ => { debug!("Unknown dialog content type"); }` and just closed the dialog.
/// The matching reload logic only ever ran via `Transition::ConfirmDialog`, which is dead in
/// production (only `rwf-lib`'s own integration tests call it directly, bypassing real input).
/// `Transition::ReloadConfig` always pushes "Configuration reloaded:" as its first task-panel
/// log line regardless of which files it actually finds on disk, so that's used here as an
/// environment-independent proof the real reload ran (not just that the dialog closed).
#[cfg(test)]
mod reload_config_confirm_tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use rwf_lib::dialog::ConfirmableAction;
    use rwf_lib::dialog::Dialog;

    fn test_app_with_reload_confirm_dialog() -> App {
        let mut state = rwf_lib::AppState::new(rwf_lib::AppConfig::default());
        state.dialogs.push(Dialog::action_confirm(
            "Configuration Editor Closed",
            "Reload configuration?",
            None,
            ConfirmableAction::ReloadConfig,
        ));
        App::with_state_and_keybindings(state, false, rwf_lib::KeyBindings::default())
    }

    #[tokio::test]
    async fn confirming_reload_prompt_actually_reloads_config() {
        let mut app = test_app_with_reload_confirm_dialog();

        app.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

        assert!(
            app.state.dialogs.is_empty(),
            "dialog should be popped after confirm"
        );
        // process_dialog_confirmation stages logs into state.pending_confirmation_logs, but
        // app.rs's confirm handler drains that straight into task_panel within the same
        // handle_key_event call — so by the time we get here, task_panel is where to look.
        let logged: Vec<String> = (0..app.task_panel.log_count())
            .filter_map(|i| app.task_panel.get_log_entry(i))
            .map(|e| e.message.clone())
            .collect();
        assert!(
            logged.iter().any(|l| l.contains("Configuration reloaded:")),
            "confirming should have run Transition::ReloadConfig and logged its result, got: {:?}",
            logged
        );
    }
}

/// Phase 7.7 Task 19: confirming the EmptyTrash confirm dialog (built by the ScanTrash
/// completion handler) submits a real `JobKind::EmptyTrash` job via `process_dialog_
/// confirmation`'s `Option<JobSpec>` return — a different code path than DeleteConfirm/
/// MoveToTrash, which the Task 14 match in this file doesn't cover. Without adding
/// `JobKind::EmptyTrash` to that match, the job would run silently with no task-panel entry
/// at all (a UX regression from before this task, when EmptyTrash ran via
/// `Transition::CreateAndStartFileJob`, which self-registers).
#[cfg(test)]
mod empty_trash_job_panel_tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use rwf_lib::dialog::ConfirmableAction;
    use rwf_lib::dialog::Dialog;

    #[tokio::test]
    async fn confirming_empty_trash_registers_labeled_background_job() {
        let mut state = rwf_lib::AppState::new(rwf_lib::AppConfig::default());
        state.dialogs.push(Dialog::action_confirm(
            "Empty Trash",
            "Permanently empty 3 items (4.0 KB) from the trash? This cannot be undone.",
            Some(rwf_lib::dialog::ConfirmStats {
                count: 3,
                total_size: 4096,
            }),
            ConfirmableAction::EmptyTrash {
                fallback_roots: vec![std::path::PathBuf::from("C:\\")],
            },
        ));
        let mut app =
            App::with_state_and_keybindings(state, false, rwf_lib::KeyBindings::default());

        app.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

        let job = app
            .state
            .background_jobs
            .get_all_jobs()
            .next()
            .expect("confirming EmptyTrash should register a background job");
        assert_eq!(job.name, "Empty trash");
    }
}

/// Phase 7.7 Task 16: confirming the trash browser dialog (built by the ListTrash
/// completion handler) must submit a real `JobKind::RestoreFromTrash` job for the
/// *selected* record specifically — not the first one, not all of them — and, like
/// every other job submitted via `process_dialog_confirmation`'s return value, register
/// a labeled background job so the user sees restore progress/success in the task panel.
/// The label shows the full destination path (not just the filename) — after a restore
/// completes, the task-panel "[OK]" line reuses this same name, and the filename alone
/// doesn't tell the user which of possibly many `foo.txt`s across the tree it went to.
#[cfg(test)]
mod trash_browser_restore_tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use rwf_lib::dialog::Dialog;
    use rwf_lib::model::{Location, TrashLocation, TrashRecord};
    use std::path::PathBuf;
    use std::time::SystemTime;

    fn record(name: &str) -> TrashRecord {
        TrashRecord {
            original: Location::Local(PathBuf::from(format!("C:\\{name}"))),
            trash_location: TrashLocation::Fallback {
                trash_path: PathBuf::from(format!("C:\\.rwf-trash\\{name}")),
                trashed_at: 0,
            },
            size: 1,
            modified: SystemTime::UNIX_EPOCH,
        }
    }

    #[tokio::test]
    async fn confirming_selected_item_restores_that_item_not_the_first() {
        let mut state = rwf_lib::AppState::new(rwf_lib::AppConfig::default());
        let mut dialog = Dialog::trash_browser(vec![record("first.txt"), record("second.txt")]);
        if let rwf_lib::dialog::DialogContent::TrashBrowser(d) = &mut dialog.content {
            d.selected_index = 1;
        }
        state.dialogs.push(dialog);
        let mut app =
            App::with_state_and_keybindings(state, false, rwf_lib::KeyBindings::default());

        app.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

        assert!(
            app.state.dialogs.is_empty(),
            "dialog should be popped after confirm"
        );
        let job = app
            .state
            .background_jobs
            .get_all_jobs()
            .next()
            .expect("confirming restore should register a background job");
        assert_eq!(job.name, "Restore to 'C:\\second.txt'");
    }
}

/// Phase 7.6 Task 17: pressing Enter on the Operation Report dialog is the trigger that
/// actually makes Undo/Redo run. `process_dialog_confirmation`'s new `OperationReportView`
/// arm pre-flight-checks the selected rows' `ReversalAction`s and either (a) submits a
/// `JobKind::ExecuteReversal` job directly when nothing is blocked, or (b) pushes a summary
/// `ActionConfirmDialog` carrying `ConfirmableAction::ExecuteReversal { actions: ready, .. }`
/// when some rows are currently blocked, so the user can choose to proceed with just the
/// ready ones. Before this task neither path existed — Enter fell through to the catch-all
/// and just closed the dialog with no job ever starting.
#[cfg(test)]
mod operation_report_confirm_tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use rwf_lib::dialog::ConfirmableAction;
    use rwf_lib::dialog::{Dialog, DialogContent};
    use rwf_lib::model::{
        Location, OperationRecord, OperationReport, ReversalAction, UndoAvailability,
    };
    use tempfile::TempDir;

    fn test_app_with_operation_report_dialog(report: OperationReport) -> App {
        let mut state = rwf_lib::AppState::new(rwf_lib::AppConfig::default());
        state.dialogs.push(Dialog::operation_report_view(report));
        App::with_state_and_keybindings(state, false, rwf_lib::KeyBindings::default())
    }

    /// Run the pre-flight job the confirm started, as a worker and the event loop would.
    /// The check itself is a stat per row, so it no longer runs on Enter (Phase 7.21-B).
    fn complete_preflight(app: &mut App) {
        let (job_id, actions) = app
            .state
            .jobs
            .active
            .values()
            .find_map(|j| match &j.spec.kind {
                JobKind::PreflightReversal { actions, .. } => Some((j.spec.id, actions.clone())),
                _ => None,
            })
            .expect("confirming the report must start the pre-flight job");
        let (ready, blocked) = rwf_lib::job::preflight_check(&actions);
        let result = rwf_lib::state::update_state(
            &mut app.state,
            rwf_lib::state::Transition::CompleteJob {
                job_id,
                result: rwf_lib::job::OpResult::Success(
                    rwf_lib::job::SuccessData::ReversalPreflight { ready, blocked },
                ),
            },
        );
        for job in result.jobs_to_start {
            app.submit_job(job);
        }
    }

    #[tokio::test]
    async fn confirming_operation_report_with_all_rows_ready_starts_reversal_job_directly() {
        let dir = TempDir::new().unwrap();
        let copy = dir.path().join("b.txt");
        std::fs::write(&copy, b"x").unwrap();

        let report = OperationReport {
            id: 1,
            operation_name: "Copy".to_string(),
            records: vec![OperationRecord {
                source: Some(Location::Local(dir.path().join("a.txt"))),
                destination: Some(Location::Local(copy.clone())),
                succeeded: true,
                failure_reason: None,
                undo: UndoAvailability::Available(ReversalAction::Delete {
                    target: Location::Local(copy.clone()),
                    recreate: None,
                }),
            }],
            finished_at: std::time::SystemTime::now(),
            is_undo: false,
        };
        let mut app = test_app_with_operation_report_dialog(report);

        app.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        complete_preflight(&mut app);

        // No pre-flight blockers, so the job should start immediately, and
        // the Operation Report dialog stays open (not popped) so the user
        // can keep undoing/redoing without reopening Alt+o.
        assert_eq!(
            app.state.dialogs.stack.len(),
            1,
            "the report dialog should stay open across the confirm: {:?}",
            app.state.dialogs
        );
        assert!(matches!(
            app.state.dialogs.current().map(|d| &d.content),
            Some(DialogContent::OperationReportView(_))
        ));
        let job = app
            .state
            .jobs
            .active
            .values()
            .next()
            .expect("a job should have been started");
        match &job.spec.kind {
            JobKind::ExecuteReversal {
                actions,
                operation_name,
                resulting_is_undo,
            } => {
                assert_eq!(actions.len(), 1);
                assert_eq!(operation_name, "Copy");
                // report.is_undo was false, so the resulting action must be
                // labeled as the Undo (the flip, not a hardcoded value).
                assert!(*resulting_is_undo);
            }
            other => panic!("expected JobKind::ExecuteReversal, got {other:?}"),
        }
        let bg_job = app
            .state
            .background_jobs
            .get_all_jobs()
            .next()
            .expect("confirming should register a labeled background job");
        assert_eq!(bg_job.name, "Undo Copy");
    }

    #[tokio::test]
    async fn confirming_operation_report_with_some_rows_blocked_shows_summary_first() {
        let dir = TempDir::new().unwrap();
        let ok_target = dir.path().join("ok.txt");
        std::fs::write(&ok_target, b"x").unwrap();
        let missing_target = dir.path().join("missing.txt");

        let report = OperationReport {
            id: 1,
            operation_name: "Delete".to_string(),
            records: vec![
                OperationRecord {
                    source: Some(Location::Local(ok_target.clone())),
                    destination: None,
                    succeeded: true,
                    failure_reason: None,
                    undo: UndoAvailability::Available(ReversalAction::Delete {
                        target: Location::Local(ok_target.clone()),
                        recreate: None,
                    }),
                },
                OperationRecord {
                    source: Some(Location::Local(missing_target.clone())),
                    destination: None,
                    succeeded: true,
                    failure_reason: None,
                    undo: UndoAvailability::Available(ReversalAction::Delete {
                        target: Location::Local(missing_target.clone()),
                        recreate: None,
                    }),
                },
            ],
            finished_at: std::time::SystemTime::now(),
            is_undo: false,
        };
        let mut app = test_app_with_operation_report_dialog(report);

        app.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        complete_preflight(&mut app);

        // One row is blocked (target no longer exists) — no reversal should have
        // started yet, and a summary confirm dialog should now sit on top of
        // the (not-popped) Operation Report dialog.
        assert!(
            !app.state
                .jobs
                .active
                .values()
                .any(|j| matches!(j.spec.kind, JobKind::ExecuteReversal { .. })),
            "a blocked row must not start a job before the user confirms the summary"
        );
        assert_eq!(
            app.state.dialogs.stack.len(),
            2,
            "the original dialog should still be underneath the new summary dialog: {:?}",
            app.state.dialogs
        );
        let summary = app.state.dialogs.current().expect("summary dialog");
        match &summary.content {
            DialogContent::Confirmation(d) => {
                assert!(
                    d.message.contains("1 of 2 rows can be undone"),
                    "unexpected summary message: {}",
                    d.message
                );
                match &d.action {
                    ConfirmableAction::ExecuteReversal { actions, .. } => {
                        assert_eq!(actions.len(), 1);
                    }
                    other => panic!("expected ConfirmableAction::ExecuteReversal, got {other:?}"),
                }
            }
            other => panic!("expected DialogContent::Confirmation, got {other:?}"),
        }

        // Confirming the summary should now submit the job with only the
        // ready action (not the originally-selected pair, which includes the
        // blocked one). A Release must be delivered between the two Enter
        // presses first — `should_process_key_repeat`'s debounce treats a
        // second Press of the still-"held" same key as an OS auto-repeat
        // burst and swallows it, exactly like a real terminal would send
        // Press-then-Release for each physical keystroke.
        let mut release = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
        release.kind = crossterm::event::KeyEventKind::Release;
        app.handle_key_event(release);
        app.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

        // Confirming the summary pops only the summary — the underlying
        // report dialog stays open (see the direct-submit path's test
        // above for why) so it's the new top of the stack.
        assert_eq!(
            app.state.dialogs.stack.len(),
            1,
            "the summary should be popped, leaving the report dialog open: {:?}",
            app.state.dialogs
        );
        assert!(matches!(
            app.state.dialogs.current().map(|d| &d.content),
            Some(DialogContent::OperationReportView(_))
        ));
        let job = app
            .state
            .jobs
            .active
            .values()
            .next()
            .expect("confirming the summary should start a job");
        match &job.spec.kind {
            JobKind::ExecuteReversal {
                actions,
                operation_name,
                resulting_is_undo,
            } => {
                assert_eq!(
                    actions.len(),
                    1,
                    "only the ready action should be submitted"
                );
                assert!(matches!(
                    &actions[0],
                    ReversalAction::Delete { target, .. } if target == &Location::Local(ok_target.clone())
                ));
                assert_eq!(operation_name, "Delete");
                assert!(*resulting_is_undo);
            }
            other => panic!("expected JobKind::ExecuteReversal, got {other:?}"),
        }
    }
}

/// History-navigation follow-up (2026-08-17 plan): Shift+Up/Shift+Down in the Operation
/// Report dialog dispatch `DialogAction::NavigateReportHistory`, which app.rs must turn
/// into a `Transition::NavigateOperationReportHistory` call. This test exercises the
/// real `App::handle_key_event` pipeline end to end (not `update_state` directly, which
/// is already covered by the state-layer tests) to prove the app.rs wiring itself works.
#[cfg(test)]
mod operation_report_navigation_tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use rwf_lib::dialog::DialogContent;
    use rwf_lib::model::OperationReport;

    #[tokio::test]
    async fn shift_down_navigates_to_an_older_report_and_shift_up_returns() {
        let older_report = OperationReport {
            id: 1,
            operation_name: "Copy".to_string(),
            records: vec![],
            finished_at: std::time::SystemTime::now(),
            is_undo: false,
        };
        let newer_report = OperationReport {
            id: 2,
            operation_name: "Move".to_string(),
            records: vec![],
            finished_at: std::time::SystemTime::now(),
            is_undo: false,
        };

        let mut state = rwf_lib::AppState::new(rwf_lib::AppConfig::default());
        state.operation_reports.push_back(older_report);
        state.operation_reports.push_back(newer_report);
        // What `handle_job_transition`'s `CompleteJob` would have done for
        // each real Copy/Move completion: put its id on the live undo
        // stack, oldest first.
        state.undo_stack.extend([1, 2]);
        rwf_lib::state::update_state(&mut state, rwf_lib::state::Transition::ShowOperationReport);
        let mut app =
            App::with_state_and_keybindings(state, false, rwf_lib::KeyBindings::default());

        app.handle_key_event(KeyEvent::new(KeyCode::Down, KeyModifiers::SHIFT));

        match app.state.dialogs.current().map(|d| &d.content) {
            Some(DialogContent::OperationReportView(content)) => {
                assert_eq!(content.report.operation_name, "Copy");
                assert!(!content.is_actionable());
            }
            other => panic!("expected DialogContent::OperationReportView, got {other:?}"),
        }

        app.handle_key_event(KeyEvent::new(KeyCode::Up, KeyModifiers::SHIFT));

        match app.state.dialogs.current().map(|d| &d.content) {
            Some(DialogContent::OperationReportView(content)) => {
                assert_eq!(content.report.operation_name, "Move");
                assert!(content.is_actionable());
            }
            other => panic!("expected DialogContent::OperationReportView, got {other:?}"),
        }
    }
}

/// 8.12 T5: Shift+Left/Right in a jump dialog must reach
/// `Transition::ChangeJumpDepth` and submit the walk it asks for, while plain
/// arrows and typing stay with the dialog.
#[cfg(test)]
mod jump_depth_key_tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use rwf_lib::job::JobKind;

    fn walk_depths(app: &App) -> Vec<usize> {
        app.pending_job_submission
            .iter()
            .filter_map(|spec| match &spec.kind {
                JobKind::CollectJumpCandidates { max_depth, .. } => Some(*max_depth),
                _ => None,
            })
            .collect()
    }

    fn title(app: &App) -> &str {
        app.state.dialogs.current().map_or("", |d| d.title.as_str())
    }

    #[tokio::test]
    async fn shift_arrows_change_the_depth_and_plain_arrows_do_not() {
        for (transition, name, base) in [
            (
                rwf_lib::state::Transition::ShowJumpToPathDialog,
                "Jump to Directory",
                3,
            ),
            (
                rwf_lib::state::Transition::ShowJumpToFileDialog,
                "Jump to File",
                4,
            ),
        ] {
            let mut state = rwf_lib::AppState::new(rwf_lib::AppConfig::default());
            rwf_lib::state::update_state(&mut state, transition);
            let mut app =
                App::with_state_and_keybindings(state, false, rwf_lib::KeyBindings::default());

            for code in [KeyCode::Left, KeyCode::Right] {
                app.handle_key_event(KeyEvent::new(code, KeyModifiers::NONE));
            }
            app.handle_key_event(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::SHIFT));
            assert!(walk_depths(&app).is_empty());
            assert_eq!(title(&app), format!("{name} [depth {base}]"));

            app.handle_key_event(KeyEvent::new(KeyCode::Right, KeyModifiers::SHIFT));
            assert_eq!(walk_depths(&app), vec![base + 1]);
            assert_eq!(title(&app), format!("{name} [depth {}]", base + 1));

            app.handle_key_event(KeyEvent::new(KeyCode::Left, KeyModifiers::SHIFT));
            // Neither walk was submitted yet: only the latest is worth running.
            assert_eq!(walk_depths(&app), vec![base]);
            assert_eq!(title(&app), format!("{name} [depth {base}]"));
        }
    }
}

#[cfg(test)]
mod history_key_tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use rwf_lib::job::JobKind;
    use rwf_lib::model::ui::ActivePane;

    /// Shift+arrows and `Enter` through the real key path: another tab's row
    /// moves the current tab only, and its directory read is submitted.
    #[tokio::test]
    async fn enter_on_another_tabs_row_reads_it_into_the_current_tab() {
        let mut state = rwf_lib::AppState::new(rwf_lib::AppConfig::default());
        state.tabs.create_tab();
        state.tabs.active_index = 0;
        state.ui.active_pane = ActivePane::Left;
        state.tabs.tabs[1].left_pane.current_location =
            rwf_lib::Location::Local(std::path::PathBuf::from("/rwf-test/other-tab"));
        let before = format!("{:?}", state.tabs.tabs[1].history);
        for transition in rwf_lib::input::action_to_transitions(
            &state,
            &rwf_lib::keybindings::Action::ShowHistoryDialog,
        ) {
            rwf_lib::state::update_state(&mut state, transition);
        }
        let mut app =
            App::with_state_and_keybindings(state, false, rwf_lib::KeyBindings::default());

        app.handle_key_event(KeyEvent::new(KeyCode::Right, KeyModifiers::SHIFT));
        assert_eq!(
            app.state.dialogs.current().map(|d| d.title.as_str()),
            Some("History [Tab 2 | Left]")
        );
        app.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

        assert!(app.state.dialogs.is_empty());
        assert_eq!(app.state.tabs.active_index, 0);
        assert!(app
            .state
            .active_pane()
            .current_location
            .display_path()
            .ends_with("other-tab"));
        assert_eq!(format!("{:?}", app.state.tabs.tabs[1].history), before);
        // The pane waits for a read that was really submitted.
        let job_id = app.state.active_pane().active_job_id.expect("a read");
        assert!(matches!(
            app.state.jobs.active.get(&job_id).map(|j| &j.spec.kind),
            Some(JobKind::ReadDirectory { location, .. })
                if location.display_path().ends_with("other-tab")
        ));
    }
}

#[cfg(test)]
mod sbs_refresh_guard_tests {
    use super::*;
    use rwf_lib::model::{UIMode, ViewerLayout};

    /// `UIMode::Viewer` must pass the guard. `restore_tab_ui_state` re-focuses the viewer
    /// when a tab was left focused, and re-pins the anchor to the active pane on that restore
    /// — so the viewer can be left showing the *previous* tab's file. Excluding this mode is
    /// what made that staleness visible until the next cursor move.
    #[test]
    fn viewer_focus_still_refreshes() {
        assert!(should_refresh_sbs(
            true,
            ViewerLayout::SideBySide,
            UIMode::Viewer
        ));
        assert!(should_refresh_sbs(
            true,
            ViewerLayout::SideBySide,
            UIMode::Normal
        ));
    }

    /// A reload here would pull the buffer out from under an in-progress search or command
    /// and discard its state. `restore_tab_ui_state` never sets either mode, so excluding
    /// them costs nothing.
    #[test]
    fn viewer_search_and_command_are_left_alone() {
        for mode in [UIMode::ViewerSearch, UIMode::ViewerCommand] {
            assert!(
                !should_refresh_sbs(true, ViewerLayout::SideBySide, mode),
                "{mode:?} must not trigger a reload"
            );
        }
    }

    /// The other two arms of the guard are unchanged.
    #[test]
    fn requires_a_viewer_in_side_by_side() {
        assert!(!should_refresh_sbs(
            false,
            ViewerLayout::SideBySide,
            UIMode::Normal
        ));
        assert!(!should_refresh_sbs(
            true,
            ViewerLayout::FullScreen,
            UIMode::Normal
        ));
    }
}

/// The `F6` clip menu produced a modal "Copy to clipboard failed: SetClipboard reached
/// worker pool unexpectedly" (diagnostic bundle 20260910-004934, seq 48).
///
/// `SetClipboard`, `SuspendAndRun` and `ExecuteCustomFunction { suspend: true }` can only
/// run on the main thread, and `App::run`'s `pending_job_submission` drain is the only
/// place that knows how. The dialog-confirm path called `pool.submit_job` directly
/// instead, so every clip entry reached `JobExecutor`, which rejects the kind outright.
/// The same bypass applies to the context menu, the `T` function selector and the `$I`
/// input dialog — every clip route except a direct keybinding.
#[cfg(test)]
mod main_thread_job_routing_tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use rwf_lib::custom_function::{CustomFunction, MenuItem};
    use rwf_lib::dialog::Dialog;

    /// Deliberately not a name from the shipped defaults: `AppState::new` loads the
    /// developer's real custom_functions.json from the OS config dir, and name lookup
    /// takes the first match.
    const CLIP_FN: &str = "rwf test routing clip path";

    fn app_with_clip_menu_open() -> App {
        let mut state = rwf_lib::AppState::new(rwf_lib::AppConfig::default());
        let mut func = CustomFunction::new(CLIP_FN, "unused");
        func.command = None;
        func.clip_text = Some("$P".to_string());
        state.custom_functions.push(func);
        state.dialogs.push(Dialog::custom_function_menu(
            "menu_clip_paths".to_string(),
            vec![MenuItem::new("clip path", CLIP_FN)],
        ));
        App::with_state_and_keybindings(state, false, rwf_lib::KeyBindings::default())
    }

    #[tokio::test]
    async fn confirming_a_clip_menu_item_keeps_the_job_off_the_worker_pool() {
        let mut app = app_with_clip_menu_open();

        app.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

        assert!(
            app.pending_job_submission
                .iter()
                .any(|j| matches!(j.kind, JobKind::SetClipboard { .. })),
            "the clip job must be queued for the main-thread handler, not the pool"
        );
        assert!(
            app.state
                .jobs
                .active
                .values()
                .all(|j| !matches!(j.spec.kind, JobKind::SetClipboard { .. })),
            "a main-thread job must not be registered as pool work"
        );

        // What the drain in `run` then does with it.
        let queued: Vec<JobSpec> = app.pending_job_submission.drain(..).collect();
        for job in queued {
            if let JobKind::SetClipboard { text } = &job.kind {
                let text = text.clone();
                app.run_clipboard_job(&text);
            }
        }

        let logged: Vec<String> = (0..app.task_panel.log_count())
            .filter_map(|i| app.task_panel.get_log_entry(i))
            .map(|e| e.message.clone())
            .collect();
        assert!(
            !logged.iter().any(|l| l.contains("reached worker pool")),
            "the pool rejection must be gone, got: {logged:?}"
        );
        assert!(
            logged.iter().any(|l| l.contains("clipboard")),
            "the clip must report its outcome in the task panel, got: {logged:?}"
        );
        assert!(
            app.state.dialogs.is_empty(),
            "a successful clip must not leave a dialog on the stack"
        );
    }

    #[test]
    fn every_job_kind_the_pool_rejects_is_routed_to_the_main_thread() {
        // Kept in lockstep with `JobExecutor::execute`'s "reached worker pool
        // unexpectedly" arms and its `suspend: _` comment.
        assert!(App::needs_main_thread(&JobKind::SetClipboard {
            text: String::new()
        }));
        assert!(App::needs_main_thread(&JobKind::SuspendAndRun {
            program: String::new(),
            args: Vec::new(),
        }));
        assert!(App::needs_main_thread(&JobKind::ExecuteCustomFunction {
            command: String::new(),
            working_dir: rwf_lib::model::Location::Local(std::path::PathBuf::from("/")),
            pipe_to_action: None,
            shell: None,
            suspend: true,
        }));
        assert!(!App::needs_main_thread(&JobKind::ExecuteCustomFunction {
            command: String::new(),
            working_dir: rwf_lib::model::Location::Local(std::path::PathBuf::from("/")),
            pipe_to_action: None,
            shell: None,
            suspend: false,
        }));
    }
}

#[cfg(test)]
mod pane_read_visibility_tests {
    use super::*;

    /// Phase 7.22 §2.4: at startup every restored pane's read fires at once, and none
    /// used to show — the tab spinner and the task panel both read `background_jobs`,
    /// which pane reads never joined. Diagnostic bundle `20260910-203646` caught two
    /// reads running against `jobs.background = []`.
    #[tokio::test]
    async fn startup_reads_spin_their_own_tabs_and_know_they_are_a_restore() {
        let mut state = rwf_lib::AppState::new(rwf_lib::AppConfig::default());
        state.tabs.create_tab();
        let ids: Vec<usize> = state.tabs.tabs.iter().map(|t| t.id).collect();
        let mut app =
            App::with_state_and_keybindings(state, false, rwf_lib::KeyBindings::default());

        app.trigger_initial_directory_reads();

        for id in ids {
            assert_eq!(
                app.state.background_jobs.get_active_job_count(id),
                2,
                "tab id {id}: both panes' reads must spin that tab"
            );
        }
        let reads: Vec<_> = app
            .state
            .jobs
            .active
            .values()
            .filter(|j| matches!(j.spec.kind, JobKind::ReadDirectory { .. }))
            .collect();
        assert!(!reads.is_empty());
        assert!(
            reads
                .iter()
                .all(|j| j.spec.origin == rwf_lib::job::JobOrigin::SessionRestore),
            "a failure dialog must be able to say \"while restoring your session\""
        );
    }
}

#[cfg(test)]
mod diagnostic_stop_tests {
    use super::*;
    use rwf_lib::dialog::Dialog;
    use rwf_lib::dialog::DialogContent;

    fn test_app() -> App {
        let state = rwf_lib::AppState::new(rwf_lib::AppConfig::default());
        App::with_state_and_keybindings(state, false, rwf_lib::KeyBindings::default())
    }

    fn report_dialog(text: &str) -> Dialog {
        Dialog::multiline_input(DIAGNOSTIC_REPORT_DIALOG_TITLE, "What happened?", text)
    }

    fn titles(app: &App) -> Vec<&str> {
        app.state
            .dialogs
            .stack
            .iter()
            .map(|d| d.title.as_str())
            .collect()
    }

    #[tokio::test]
    async fn first_stop_defers_the_report_prompt() {
        let mut app = test_app();
        app.request_diagnostic_stop();
        assert!(app.pending_diag_report);
        assert!(app.state.dialogs.is_empty());
    }

    // Bundle 20260919-012856: a failed SMB read pushed "Directory Unavailable" over
    // the report prompt; F12 pressed there opened a second prompt on top, leaving
    // the first one buried under the error dialog.
    #[tokio::test]
    async fn stop_while_report_is_buried_raises_it_instead_of_opening_another() {
        let mut app = test_app();
        app.state.dialogs.push(report_dialog("half-typed"));
        app.state
            .dialogs
            .push(Dialog::error("Directory Unavailable"));

        app.request_diagnostic_stop();

        assert!(!app.pending_diag_report, "no second prompt may be queued");
        assert_eq!(titles(&app).len(), 2);
        let top = app.state.dialogs.current().expect("a dialog is open");
        assert_eq!(top.title, DIAGNOSTIC_REPORT_DIALOG_TITLE);
        match &top.content {
            DialogContent::MultiLineInput(d) => assert_eq!(d.lines, vec!["half-typed"]),
            other => panic!("expected the report prompt, got {other:?}"),
        }
    }

    // Recording stops when the prompt opens, so the key would otherwise start a
    // fresh session on top of an unanswered prompt.
    #[tokio::test]
    async fn toggle_with_prompt_open_does_not_start_a_session() {
        let mut app = test_app();
        app.state.dialogs.push(report_dialog(""));
        app.state
            .dialogs
            .push(Dialog::error("Directory Unavailable"));

        app.toggle_diagnostic_session();

        assert!(!rwf_lib::diagnostics::is_active());
        assert_eq!(
            app.state.dialogs.current().map(|d| d.title.as_str()),
            Some(DIAGNOSTIC_REPORT_DIALOG_TITLE)
        );
    }

    #[tokio::test]
    async fn stop_while_prompt_is_pending_is_ignored() {
        let mut app = test_app();
        app.pending_diag_report = true;
        app.request_diagnostic_stop();
        assert!(app.pending_diag_report);
        assert!(app.state.dialogs.is_empty());
    }
}

/// `Enter` on a menu-type function in the selector closed the dialog without opening the
/// menu: `handle_dialog_input` confirmed before the selector's own handler could answer
/// `OpenMenu`. These go through `App::handle_key_event` because the handler alone was right.
#[cfg(test)]
mod custom_function_selector_menu_tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
    use rwf_lib::custom_function::CustomFunction;
    use rwf_lib::dialog::{Dialog, DialogContent};

    // Not names a real config would hold: `AppState::new` loads the developer's own
    // custom_functions.json and lookup takes the first match.
    const PLAIN: &str = "rwf test selector plain";
    const ASKS: &str = "rwf test selector asks";
    const MENU: &str = "rwf test selector menu";
    const SUBMENU: &str = "rwf test selector submenu";

    fn function(json: serde_json::Value) -> CustomFunction {
        serde_json::from_value(json).expect("custom function")
    }

    /// The selector is open with the first function highlighted.
    fn app_with_selector() -> App {
        let functions = vec![
            function(serde_json::json!({ "Name": PLAIN, "ClipText": "plain text" })),
            function(serde_json::json!({ "Name": ASKS, "Command": "echo $I\"Your name\"" })),
            function(serde_json::json!({ "Name": MENU, "Menu": [
                { "Name": "plain", "Action": PLAIN },
                { "Name": "asks", "Action": ASKS },
                { "Name": "submenu", "Action": SUBMENU },
                { "Name": "delete", "Action": "DeleteFile" },
            ]})),
            function(serde_json::json!({ "Name": SUBMENU, "Menu": [
                { "Name": "plain", "Action": PLAIN },
            ]})),
        ];
        let mut state = rwf_lib::AppState::new(rwf_lib::AppConfig::default());
        state.custom_functions.extend(functions.clone());
        state
            .dialogs
            .push(Dialog::custom_function_selector(functions));
        App::with_state_and_keybindings(state, false, rwf_lib::KeyBindings::default())
    }

    fn press(app: &mut App, code: KeyCode) {
        app.handle_key_event(KeyEvent::new(code, KeyModifiers::NONE));
        let mut release = KeyEvent::new(code, KeyModifiers::NONE);
        release.kind = KeyEventKind::Release;
        app.handle_key_event(release);
    }

    fn type_text(app: &mut App, text: &str) {
        for c in text.chars() {
            press(app, KeyCode::Char(c));
        }
    }

    /// Opens `MENU` from the selector and highlights its item number `item`.
    fn open_menu_at(app: &mut App, item: usize) {
        press(app, KeyCode::Down);
        press(app, KeyCode::Down);
        press(app, KeyCode::Enter);
        assert_eq!(open_menu(app), Some(MENU));
        for _ in 0..item {
            press(app, KeyCode::Down);
        }
    }

    /// Title of the menu on top of the stack.
    fn open_menu(app: &App) -> Option<&str> {
        let top = app.state.dialogs.current()?;
        matches!(top.content, DialogContent::CustomFunctionMenu(_)).then_some(top.title.as_str())
    }

    fn titles(app: &App) -> Vec<&str> {
        app.state
            .dialogs
            .stack
            .iter()
            .map(|d| d.title.as_str())
            .collect()
    }

    fn clip_jobs(app: &App) -> usize {
        app.pending_job_submission
            .iter()
            .filter(|j| matches!(&j.kind, JobKind::SetClipboard { text } if text == "plain text"))
            .count()
    }

    #[tokio::test]
    async fn enter_opens_the_menu() {
        let mut app = app_with_selector();
        open_menu_at(&mut app, 0);
    }

    #[tokio::test]
    async fn enter_opens_the_menu_of_the_filtered_match() {
        let mut app = app_with_selector();
        type_text(&mut app, "submenu");
        press(&mut app, KeyCode::Enter);
        assert_eq!(open_menu(&app), Some(SUBMENU), "stack: {:?}", titles(&app));
    }

    #[tokio::test]
    async fn esc_in_the_menu_closes_the_whole_stack() {
        let mut app = app_with_selector();
        open_menu_at(&mut app, 0);
        press(&mut app, KeyCode::Esc);
        assert!(app.state.dialogs.is_empty(), "left: {:?}", titles(&app));
    }

    #[tokio::test]
    async fn choosing_a_menu_item_runs_it_and_closes_the_whole_stack() {
        let mut app = app_with_selector();
        open_menu_at(&mut app, 0);
        press(&mut app, KeyCode::Enter);
        assert_eq!(clip_jobs(&app), 1);
        assert!(app.state.dialogs.is_empty(), "left: {:?}", titles(&app));
    }

    #[tokio::test]
    async fn a_menu_item_that_opens_a_dialog_leaves_only_that_dialog() {
        let mut app = app_with_selector();
        app.state.config.trash.confirm_before_move = true;
        let path = std::path::PathBuf::from("rwf-test-never-created");
        let pane = app.state.active_pane_mut();
        pane.entries = vec![rwf_lib::model::FileEntry {
            name: "rwf-test-never-created".to_string(),
            location: rwf_lib::model::Location::Local(path),
            size: 0,
            calculated_size: None,
            modified: std::time::SystemTime::UNIX_EPOCH,
            is_dir: false,
            is_hidden: false,
            marked: false,
            is_symlink: false,
            link_target: None,
            link_kind: None,
        }];
        pane.cursor = 0;
        open_menu_at(&mut app, 3);
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.state.dialogs.stack.len(), 1, "{:?}", titles(&app));
        assert!(matches!(
            app.state.dialogs.current().map(|d| &d.content),
            Some(DialogContent::DeleteConfirm(_))
        ));
    }

    #[tokio::test]
    async fn a_menu_item_that_needs_input_asks_for_it() {
        let mut app = app_with_selector();
        open_menu_at(&mut app, 1);
        press(&mut app, KeyCode::Enter);
        assert_eq!(titles(&app), ["Custom Function Input"]);
        press(&mut app, KeyCode::Esc);
        assert!(app.state.dialogs.is_empty(), "left: {:?}", titles(&app));
    }

    #[tokio::test]
    async fn a_menu_item_naming_a_menu_opens_it() {
        let mut app = app_with_selector();
        open_menu_at(&mut app, 2);
        press(&mut app, KeyCode::Enter);
        assert_eq!(titles(&app), [SUBMENU]);
        press(&mut app, KeyCode::Enter);
        assert_eq!(clip_jobs(&app), 1);
        assert!(app.state.dialogs.is_empty(), "left: {:?}", titles(&app));
    }

    #[tokio::test]
    async fn enter_still_runs_an_ordinary_function() {
        let mut app = app_with_selector();
        press(&mut app, KeyCode::Enter);
        assert_eq!(clip_jobs(&app), 1);
        assert!(app.state.dialogs.is_empty(), "left: {:?}", titles(&app));
    }

    #[tokio::test]
    async fn enter_still_asks_for_the_input_of_an_input_function() {
        let mut app = app_with_selector();
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Enter);
        assert_eq!(
            titles(&app).last(),
            Some(&"Custom Function Input"),
            "{:?}",
            titles(&app)
        );
        type_text(&mut app, "rwf");
        press(&mut app, KeyCode::Enter);
        assert!(app.state.dialogs.is_empty(), "left: {:?}", titles(&app));
        assert!(
            app.state.jobs.active.values().any(|j| matches!(
                &j.spec.kind,
                JobKind::ExecuteCustomFunction { command, .. } if command.contains("rwf")
            )),
            "the command must run with the typed text"
        );
    }
}

/// Extracting or creating an archive must be listed like any other file operation:
/// the job manager is the only place to see and cancel it.
#[cfg(test)]
mod archive_job_panel_tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use rwf_lib::dialog::Dialog;
    use rwf_lib::Location;

    /// The name of the background job after pressing Enter in `dialog`.
    fn confirmed_job_name(dialog: Dialog) -> Option<String> {
        let mut state = rwf_lib::AppState::new(rwf_lib::AppConfig::default());
        state.dialogs.push(dialog);
        let mut app =
            App::with_state_and_keybindings(state, false, rwf_lib::KeyBindings::default());
        app.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        let job = app.state.background_jobs.get_all_jobs().next()?;
        assert!(app.state.jobs.active.contains_key(&job.id.uuid));
        Some(job.name.clone())
    }

    fn local(path: &str) -> Location {
        Location::Local(std::path::PathBuf::from(path))
    }

    #[tokio::test]
    async fn confirming_an_extraction_registers_a_background_job() {
        let dialog = Dialog::extraction_confirm(local("/a/photos.zip"), local("/b"), 3);
        assert_eq!(
            confirmed_job_name(dialog).as_deref(),
            Some("Extract 'photos.zip'")
        );

        let folder = Location::Archive {
            archive_path: Box::new(local("/a/photos.zip")),
            inner_path: "2026/may".into(),
        };
        let dialog = Dialog::extraction_confirm(folder, local("/b"), 3);
        assert_eq!(confirmed_job_name(dialog).as_deref(), Some("Extract 'may'"));
    }

    /// "Terminate Job" (or `c`) used to close the dialog and nothing else, for every
    /// kind of job.
    #[tokio::test]
    async fn terminating_a_job_in_the_job_manager_cancels_that_job() {
        let state = rwf_lib::AppState::new(rwf_lib::AppConfig::default());
        let mut app =
            App::with_state_and_keybindings(state, false, rwf_lib::KeyBindings::default());
        let specs: Vec<_> = (0..3)
            .map(|i| {
                let spec = JobSpec::new(JobKind::Delete { targets: vec![] });
                app.state.background_jobs.start_job(
                    format!("job {i}"),
                    String::new(),
                    0,
                    String::new(),
                    spec.clone(),
                );
                app.state.jobs.start_job(spec.clone());
                spec
            })
            .collect();
        // Finished jobs are listed last, so the rows are: job 1, job 2, job 0.
        app.state.background_jobs.mark_job_completed(specs[0].id);

        app.state.dialogs.push(Dialog::job_manager());
        for code in [KeyCode::Down, KeyCode::Char('c')] {
            app.handle_key_event(KeyEvent::new(code, KeyModifiers::NONE));
        }

        let cancelled: Vec<_> = specs
            .iter()
            .map(|s| s.cancel_token.is_cancelled())
            .collect();
        assert_eq!(cancelled, [false, false, true]);
        assert!(app.state.dialogs.is_empty());

        let done = rwf_lib::state::update_state(
            &mut app.state,
            Transition::AcknowledgeCancel {
                job_id: specs[2].id,
            },
        );
        assert!(done.task_panel_logs[0].ends_with("job 2: [WARN] Cancelled"));
    }

    #[tokio::test]
    async fn confirming_a_compression_registers_a_background_job() {
        let edit_mode = rwf_lib::AppConfig::default().text_input.edit_mode;
        let mut dialog = Dialog::compression(vec![local("/a/photos")], edit_mode);
        if let rwf_lib::dialog::DialogContent::Compression(compression) = &mut dialog.content {
            compression.archive_name = "photos.zip".to_string();
        }
        assert_eq!(
            confirmed_job_name(dialog).as_deref(),
            Some("Create archive 'photos.zip'")
        );
    }
}
