//! Application state management
//!
//! This module defines the central AppState structure and the Transition enum
//! for explicit state changes following the AppState pattern.

pub mod diagnostic_capture;
pub mod file_open;
mod handlers;
pub mod helpers;
pub mod macro_expander;

use crate::dialog::DialogStack;
use crate::job::{BackgroundJobManager, JobId, JobManager, JobSpec};
use crate::log_manager::LogManager;
use crate::model::{
    DirectoryCache, NavigationStateCache, SearchModel, TabManager, UIState, ViewerState,
};
use std::collections::VecDeque;
use std::time::Duration;

/// Where the user's persistent state files are read from and written to.
///
/// `None` means "not persisted": [`AppState::new`] starts with every path `None`, so a
/// state built by tests never reads or writes the developer's real config dir. The
/// production entry point ([`AppState::new_with_session`]) attaches
/// [`StoragePaths::user_config_dir`]; a test that needs persistence attaches its own
/// temp paths with [`AppState::attach_storage`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StoragePaths {
    /// `registered_directory.json`
    pub registered_folders: Option<std::path::PathBuf>,
    /// `session.json`
    pub session: Option<std::path::PathBuf>,
    /// Preview cache dir (`dirs::cache_dir()/rwf/thumbs`, Phase 7.24); `None` = no cache.
    pub preview_cache: Option<std::path::PathBuf>,
}

impl StoragePaths {
    /// The real per-user locations under `dirs::config_dir()/rwf/`.
    pub fn user_config_dir() -> Self {
        Self {
            registered_folders: Some(crate::dialog::RegisteredFolderManager::default_path()),
            session: Some(crate::session::SessionState::default_path()),
            preview_cache: dirs::cache_dir().map(|d| d.join("rwf").join("thumbs")),
        }
    }
}

/// Central application state coordinating all components
#[derive(Debug)]
pub struct AppState {
    /// Tab manager with independent pane states
    pub tabs: TabManager,
    /// Job manager for background operations
    pub jobs: JobManager,
    /// Background job manager for UI display
    pub background_jobs: BackgroundJobManager,
    /// Search state
    pub search: SearchModel,
    /// UI state
    pub ui: UIState,
    /// Dialog stack
    pub dialogs: DialogStack,
    /// Registered folder manager
    pub registered_folders: crate::dialog::RegisteredFolderManager,
    /// Persistence locations; all `None` unless attached (see [`StoragePaths`]).
    pub storage: StoragePaths,
    /// Directory cache for fast navigation
    pub cache: DirectoryCache,
    /// Navigation state cache for cursor/scroll position memory
    pub navigation_cache: NavigationStateCache,
    /// File viewer state (when in viewer mode)
    pub viewer: Option<ViewerState>,
    /// Job ID of the active viewer file-loading job (for cancel on close)
    pub viewer_job_id: Option<crate::job::JobId>,
    /// The preview cache sweep runs once per session (Phase 7.24).
    pub preview_sweep_started: bool,
    /// Job ID of the active background viewer search (for cancel on new search)
    pub viewer_search_job_id: Option<crate::job::JobId>,
    /// Search query being typed in ViewerSearch mode (not yet committed).
    pub viewer_search_input: String,
    /// Command being typed in ViewerCommand mode (line-jump digits).
    pub viewer_command_input: String,
    /// Session log manager
    pub log_manager: LogManager,
    /// Application configuration
    pub config: AppConfig,
    /// Last time a tab was created, for debouncing
    pub last_tab_created: Option<std::time::Instant>,
    /// File-type extension associations loaded from extension_associations.json
    pub extension_associations: Vec<crate::config::ExtensionAssociation>,
    /// Built-in extension → open-action map, loaded from file_type_map.json (or its
    /// embedded default if that file is absent/invalid). Checked by EnterDirectory
    /// after extension_associations and before the internal viewer.
    pub file_type_map: Vec<crate::config::FileTypeMapping>,
    /// Custom functions: the built-ins with custom_functions.json layered over them
    pub custom_functions: Vec<crate::custom_function::CustomFunction>,
    /// Which layering mode loaded the list-type config files, and which custom
    /// functions are still the built-in definition (Phase 7.26).
    pub config_layers: crate::config_layers::ConfigLayers,
    /// Load results for all config files, used by the verbose version info display
    pub config_load_results: Vec<crate::config::ConfigLoadResult>,
    /// Staging: logs produced by dialog-confirmation built-in actions (drained by app.rs each frame)
    pub pending_confirmation_logs: Vec<String>,
    /// Staging: jobs a dialog confirmation needs to start beyond the single job
    /// `process_dialog_confirmation`'s `Option<JobSpec>` return can carry (Phase 7.3
    /// batch "Open With...": confirming a picker for a marked-file group starts one
    /// job per file). Drained and submitted by app.rs each frame, mirroring
    /// `pending_confirmation_logs`. Not used by transition handlers — app-integration only.
    pub pending_confirmation_jobs: Vec<crate::job::JobSpec>,
    /// Child counts for directories shown in the SideBySide viewer preview,
    /// filled by `JobKind::CountDirectoryEntries`.
    ///
    /// Read by the renderer, never written by it — the preview must not touch the
    /// filesystem from inside the draw path. Cleared wholesale when it grows past a
    /// few hundred entries; the preview only ever needs the entry under the cursor,
    /// so precision here buys nothing and a growing map would leak for a session
    /// that browses a lot of directories.
    pub dir_preview_counts: std::collections::HashMap<crate::model::Location, (usize, usize)>,
    /// Error text of a failed pane `ReadDirectory`, keyed by the `ResolveFallbackPath`
    /// job sent to look for somewhere to land instead.
    ///
    /// The message has to survive the round trip: if no ancestor is readable either,
    /// the completion raises the dialog naming the *original* failure, not the
    /// fallback's. Entries are removed when that job completes.
    pub pending_read_failures: std::collections::HashMap<crate::job::JobId, String>,
    /// Background polling bookkeeping (Phase 7.5): polls in flight, when each visible
    /// pane is next due, and which panes' polls are failing.
    pub polling: crate::model::polling::PollingState,
    /// Staging: set true when a dialog confirmation triggered ReloadConfig (app.rs reloads keybindings)
    pub confirmation_needs_keybinding_reload: bool,
    /// Pending custom function awaiting $I user input; set when the Input dialog is pushed,
    /// consumed and cleared when that Input dialog confirms.
    pub pending_custom_function_input: Option<crate::custom_function::CustomFunction>,
    /// Set by process_dialog_confirmation when it pushes a new dialog; tells app.rs not to
    /// pop the current dialog (it was replaced by the newly pushed one).
    pub suppress_next_dialog_pop: bool,
    /// Leap Navigation state; Some while UIMode::Leap is active.
    pub leap: Option<crate::model::LeapState>,
    /// Bounded history of recent Operation Reports (Phase 7.6). Newest last.
    /// Capacity is `config.undo.history_size`, enforced in `handle_job_transition`.
    /// This is the append-only audit log everything ever gets recorded to
    /// (browsable read-only via Left/Right in the Operation Report dialog);
    /// `undo_stack`/`redo_stack` below are what actually drive Undo/Redo.
    pub operation_reports: VecDeque<crate::model::OperationReport>,
    /// Monotonically increasing ID source for `OperationReport::id`.
    pub next_operation_report_id: u64,
    /// The classic two-stack Undo/Redo model (Operation Report follow-up),
    /// layered on top of `operation_reports`: ids of currently-applied,
    /// undoable reports, last = next Undo target. Every completed
    /// undoable forward operation pushes its id here. Undoing pops this
    /// stack and pushes onto `redo_stack`; redoing does the reverse.
    ///
    /// Needed because `operation_reports` alone can't answer "what's next
    /// to undo": an Undo/Redo trigger appends a *new* report (the result
    /// of running the reversal) rather than removing the one it acted on,
    /// so `operation_reports.back()` is the wrong thing to act on again
    /// once anything has been undone.
    pub undo_stack: Vec<u64>,
    /// Ids of reports representing undone operations available to redo,
    /// last = next Redo target. Cleared whenever a genuinely new forward
    /// operation completes — the standard "a new edit discards the redo
    /// future" rule every undo/redo system follows.
    pub redo_stack: Vec<u64>,
}

impl AppState {
    /// Build a state with no persistence attached: registered folders and the session
    /// are neither loaded nor saved. Use [`AppState::new_with_session`] for the real app.
    pub fn new(config: AppConfig) -> Self {
        // Create log manager with configured settings.
        // Normalize path separators so display is consistent on Windows.
        let log_path =
            if config.log_save_path.starts_with('/') || config.log_save_path.contains(':') {
                // Absolute path — collect components to normalise separators
                std::path::Path::new(&config.log_save_path)
                    .components()
                    .collect::<std::path::PathBuf>()
            } else {
                // Relative: join each component individually so '/' in the value doesn't leak through
                let rel: std::path::PathBuf = std::path::Path::new(&config.log_save_path)
                    .components()
                    .collect();
                crate::logging::default_log_dir()
                    .parent()
                    .expect("default_log_dir() always ends with a joined \"logs\" component")
                    .join(rel)
            };

        let log_manager = LogManager::new(
            config.max_log_lines_in_memory,
            log_path,
            config.log_file_progress_threshold_ms,
        );

        let mut search = SearchModel::new();
        if config.search.use_migemo {
            match search.load_migemo_dict_auto(
                config.search.dict_path.as_deref(),
                config.search.migemo_library.as_deref(),
            ) {
                Ok(_) => {
                    search.use_migemo = true;
                    tracing::info!("Migemo dictionary loaded successfully; migemo search enabled");
                }
                Err(e) => {
                    tracing::warn!("Migemo dictionary load failed (Dictionary search feature will fallback to substring matching): {}", e);
                }
            }
        } else {
            tracing::info!("Migemo is off (Search.UseMigemo is false in config.json)");
        }

        // Phase 7.26: every list-type file layers over its built-in defaults. The
        // same call runs on reload, so startup and reload cannot drift apart.
        let layering = crate::config_layers::ConfigLayering::current(&config);
        let lists =
            crate::config_layers::load_list_configs(&crate::config::ConfigManager::new(), layering);
        let config_layers = crate::config_layers::ConfigLayers {
            layering,
            built_in_function_names: lists.built_in_function_names,
        };

        Self {
            tabs: TabManager::new(),
            jobs: JobManager::new(config.worker_pool_size),
            background_jobs: BackgroundJobManager::new(
                config.job_manager.max_simultaneous_jobs,
                Duration::from_secs(config.job_manager.job_retention_period_secs),
            ),
            search,
            ui: UIState::new(),
            dialogs: DialogStack::new(),
            registered_folders: crate::dialog::RegisteredFolderManager::new(),
            storage: StoragePaths::default(),
            cache: DirectoryCache::new(Duration::from_secs(30)),
            navigation_cache: NavigationStateCache::new(),
            viewer: None,
            viewer_job_id: None,
            preview_sweep_started: false,
            viewer_search_job_id: None,
            viewer_search_input: String::new(),
            viewer_command_input: String::new(),
            log_manager,
            config,
            last_tab_created: None,
            extension_associations: lists.extension_associations,
            file_type_map: lists.file_type_map,
            custom_functions: lists.custom_functions,
            config_layers,
            config_load_results: lists.results,
            pending_confirmation_logs: Vec::new(),
            pending_confirmation_jobs: Vec::new(),
            confirmation_needs_keybinding_reload: false,
            pending_read_failures: std::collections::HashMap::new(),
            polling: crate::model::polling::PollingState::default(),
            dir_preview_counts: std::collections::HashMap::new(),
            pending_custom_function_input: None,
            suppress_next_dialog_pop: false,
            leap: None,
            operation_reports: VecDeque::new(),
            next_operation_report_id: 0,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
        }
    }

    /// Follow `Search.UseMigemo` after a config change. Turning migemo off (and back on)
    /// applies at once; a dictionary skipped at startup stays unread until the next one,
    /// since converting it can take seconds.
    fn apply_use_migemo(&mut self) {
        self.search.use_migemo =
            self.config.search.use_migemo && self.search.is_migemo_dict_loaded();
    }

    /// Park the active tab's live UI state on the tab itself: the cursor side, and the
    /// viewer moved into its `tab_viewer` slot with AppState reset to "no viewer".
    /// Called before switching away from a tab.
    fn save_tab_ui_state(&mut self) {
        let idx = self.tabs.active_index;
        // `ui.active_pane` is one live value shared by every tab. Park it here or the
        // next tab inherits whichever side this one happened to be on.
        self.tabs.tabs[idx].active_pane = self.ui.active_pane;
        let tv = &mut self.tabs.tabs[idx].tab_viewer;
        tv.viewer = self.viewer.take();
        tv.viewer_job_id = self.viewer_job_id.take();
        tv.viewer_search_job_id = self.viewer_search_job_id.take();
        tv.viewer_layout = self.ui.layout.viewer_layout;
        tv.viewer_preferred_layout = self.ui.layout.viewer_preferred_layout;
        tv.viewer_anchor_pane = self.ui.layout.viewer_anchor_pane;
        tv.viewer_was_focused = matches!(
            self.ui.mode,
            crate::model::UIMode::Viewer
                | crate::model::UIMode::ViewerSearch
                | crate::model::UIMode::ViewerCommand
        );
        tv.viewer_search_input = std::mem::take(&mut self.viewer_search_input);
        tv.viewer_command_input = std::mem::take(&mut self.viewer_command_input);

        // Reset global viewer fields to default "no viewer" state.
        self.ui.layout.viewer_layout = crate::model::ViewerLayout::FullScreen;
        self.ui.layout.viewer_preferred_layout = crate::model::ViewerLayout::FullScreen;
        if matches!(
            self.ui.mode,
            crate::model::UIMode::Viewer
                | crate::model::UIMode::ViewerSearch
                | crate::model::UIMode::ViewerCommand
        ) {
            self.ui.mode = crate::model::UIMode::Normal;
        }
    }

    /// Load the newly active tab's parked UI state back into AppState: its cursor side,
    /// and its viewer from the `tab_viewer` slot. Called after switching to a new tab.
    fn restore_tab_ui_state(&mut self) {
        let idx = self.tabs.active_index;
        self.ui.active_pane = self.tabs.tabs[idx].active_pane;
        let tv = &mut self.tabs.tabs[idx].tab_viewer;
        self.viewer = tv.viewer.take();
        self.viewer_job_id = tv.viewer_job_id.take();
        self.viewer_search_job_id = tv.viewer_search_job_id.take();
        self.ui.layout.viewer_layout = tv.viewer_layout;
        self.ui.layout.viewer_preferred_layout = tv.viewer_preferred_layout;
        self.ui.layout.viewer_anchor_pane = tv.viewer_anchor_pane;
        self.viewer_search_input = std::mem::take(&mut tv.viewer_search_input);
        self.viewer_command_input = std::mem::take(&mut tv.viewer_command_input);
        let was_focused = tv.viewer_was_focused;

        // Reset the slot to default so it's clean for next time.
        *tv = crate::model::TabViewerState::default();

        // In SideBySide the anchor is the authority for which pane is on screen, so it
        // wins over the parked cursor side. The two normally agree -- the anchor was
        // pinned from `ui.active_pane` when the session opened, and `SwitchPane` is
        // blocked while it lasts -- but if they ever diverge, following the parked side
        // would put the cursor on a pane that is not being drawn.
        if self.viewer.is_some()
            && self.ui.layout.viewer_layout == crate::model::ViewerLayout::SideBySide
        {
            self.ui.active_pane = self.ui.layout.viewer_anchor_pane;
        }

        if was_focused && self.viewer.is_some() {
            self.ui.mode = crate::model::UIMode::Viewer;
        }
    }

    /// Find the viewer that started `job_id`: the live one, or a background tab's
    /// stashed slot.
    ///
    /// A viewer load outlives the tab hand-off -- `save_tab_ui_state` moves a
    /// still-loading viewer into its tab's slot while the job keeps running -- and the
    /// `ViewerReady` event carries no tab identity. Without this lookup a late buffer
    /// lands in whatever viewer happens to be live, showing the wrong tab's file, and
    /// the tab that actually started the load is left permanently empty.
    ///
    /// The `bool` says whether the match is the on-screen viewer, so callers know
    /// whether the delivery is worth a redraw.
    fn viewer_for_job(
        &mut self,
        job_id: crate::job::JobId,
    ) -> Option<(&mut crate::model::viewer::ViewerState, bool)> {
        if self.viewer_job_id == Some(job_id) {
            return self.viewer.as_mut().map(|v| (v, true));
        }
        self.tabs
            .tabs
            .iter_mut()
            .find(|t| t.tab_viewer.viewer_job_id == Some(job_id))
            .and_then(|t| t.tab_viewer.viewer.as_mut())
            .map(|v| (v, false))
    }

    /// Replace the live viewer with a fresh one on `location` in `mode` and start its
    /// jobs: always the byte load (Hex/Text need it; Image falls back to Hex), plus the
    /// preview -- and, once per session, the cache sweep -- in Image mode. Cancels the
    /// jobs of the viewer it replaces. Callers set layout / UI mode themselves.
    fn begin_viewer_load(
        &mut self,
        location: &crate::model::Location,
        mode: crate::model::ViewerMode,
    ) -> StateUpdateResult {
        use crate::job::{JobKind, JobSpec};
        if let Some(id) = self.viewer_job_id.take() {
            self.jobs.request_cancel(id);
        }
        if let Some(id) = self.viewer.as_ref().and_then(|v| v.image.as_ref()?.job_id) {
            self.jobs.request_cancel(id);
        }
        let mut viewer = crate::model::ViewerState::new(location.clone());
        viewer.mode = mode;
        let threshold = (self.config.viewer_large_file_threshold_mb as usize) * 1024 * 1024;
        let load = JobSpec::new(JobKind::LoadFileForViewer {
            location: location.clone(),
            index_lines: mode == crate::model::ViewerMode::Text,
            large_file_threshold: threshold,
        });
        self.viewer_job_id = Some(load.id);
        let mut result = StateUpdateResult::with_job(load);
        if mode == crate::model::ViewerMode::Image {
            let cache_dir = self.storage.preview_cache.clone();
            let preview = JobSpec::new(JobKind::LoadImagePreview {
                location: location.clone(),
                cache_dir: cache_dir.clone(),
                hw_accel: self.config.image_preview.hw_accel().map(str::to_string),
            });
            viewer.image = Some(crate::model::ImagePreviewState {
                job_id: Some(preview.id),
                result: None,
            });
            result.jobs_to_start.push(preview);
            if let Some(dir) = cache_dir.filter(|_| !self.preview_sweep_started) {
                self.preview_sweep_started = true;
                result
                    .jobs_to_start
                    .push(JobSpec::new(JobKind::SweepPreviewCache { cache_dir: dir }));
            }
        }
        self.viewer = Some(viewer);
        result
    }

    /// The viewer -- live or stashed in a background tab -- whose preview job is `job_id`.
    /// `None` = superseded (the viewer moved on): drop the result.
    fn viewer_for_image_job(
        &mut self,
        job_id: crate::job::JobId,
    ) -> Option<(&mut crate::model::viewer::ViewerState, bool)> {
        let owns = |v: &crate::model::viewer::ViewerState| {
            v.image.as_ref().and_then(|i| i.job_id) == Some(job_id)
        };
        if self.viewer.as_ref().is_some_and(owns) {
            return self.viewer.as_mut().map(|v| (v, true));
        }
        self.tabs
            .tabs
            .iter_mut()
            .filter_map(|t| t.tab_viewer.viewer.as_mut())
            .find(|v| owns(v))
            .map(|v| (v, false))
    }

    /// Pin the SideBySide viewer to the side opposite the active pane.
    ///
    /// Must be called at every transition into `ViewerLayout::SideBySide` that *opens* a
    /// SideBySide session -- `OpenSideBySideViewer` and `ViewerSwitchLayout`. A stale
    /// anchor makes the SideBySide layout render the *other* file pane: the wrong entry
    /// list, the wrong pane-info counts, and a path line with no active marker.
    ///
    /// Restoring a tab is *not* such a transition and must not call this: that tab's
    /// session already chose a side, and `restore_tab_ui_state` brings it back.
    fn pin_sbs_anchor(&mut self) {
        self.ui.layout.viewer_anchor_pane = self.ui.active_pane;
    }

    /// Cancel the previous search, start a background ViewerSearch job, and return the result.
    fn start_viewer_search_background(&mut self, query: &str) -> StateUpdateResult {
        use crate::job::{JobKind, JobSpec};
        use crate::model::viewer::hex_query_has_pattern;

        let viewer = match self.viewer.as_mut() {
            Some(v) => v,
            None => return StateUpdateResult::with_ui_change(),
        };

        viewer.search_query = Some(query.to_string());
        viewer.search_matches.clear();
        viewer.search_match_index = None;
        viewer.address_query = None;
        viewer.is_searching = false;

        if query.is_empty() {
            return StateUpdateResult::with_ui_change();
        }

        let is_hex = viewer.mode == crate::model::ViewerMode::Hex;
        let location = viewer.location.clone();
        let encoding = viewer.encoding;
        let case_sensitive = viewer.case_sensitive;
        let threshold = (self.config.viewer_large_file_threshold_mb as usize) * 1024 * 1024;

        if is_hex {
            // Apply address jump immediately (no I/O).
            if let Some(ref buf) = self
                .viewer
                .as_ref()
                .expect("self.viewer is Some — checked by the early return above")
                .buffer
            {
                let file_size = buf.bytes.len();
                self.viewer
                    .as_mut()
                    .expect("self.viewer is Some — checked by the early return above")
                    .hex_apply_address_jump(query, file_size);
            }
            // If there's no byte pattern to scan, we're done.
            if !hex_query_has_pattern(query) {
                return StateUpdateResult::with_ui_change();
            }
        }

        let migemo_pat = if !is_hex {
            self.search.get_migemo_regex(query, case_sensitive)
        } else {
            None
        };

        self.viewer
            .as_mut()
            .expect("self.viewer is Some — checked by the early return above")
            .is_searching = true;
        let job = JobSpec::new(JobKind::ViewerSearch {
            location,
            migemo_pattern: migemo_pat,
            query: query.to_string(),
            is_hex_mode: is_hex,
            encoding,
            case_sensitive,
            large_file_threshold: threshold,
        });
        self.viewer_search_job_id = Some(job.id);
        let mut result = StateUpdateResult::with_ui_change();
        result.jobs_to_start.push(job);
        result
    }

    /// Get a reference to the current active tab
    pub fn current_tab(&self) -> &crate::model::TabState {
        &self.tabs.tabs[self.tabs.active_index]
    }

    /// Get a mutable reference to the current active tab
    pub fn current_tab_mut(&mut self) -> &mut crate::model::TabState {
        &mut self.tabs.tabs[self.tabs.active_index]
    }

    /// Get a reference to the active pane in the current tab
    pub fn active_pane(&self) -> &crate::model::PaneModel {
        let tab = self.current_tab();
        match self.ui.active_pane {
            crate::model::ActivePane::Left => &tab.left_pane,
            crate::model::ActivePane::Right => &tab.right_pane,
        }
    }

    /// Get a mutable reference to the active pane in the current tab
    pub fn active_pane_mut(&mut self) -> &mut crate::model::PaneModel {
        let active_pane = self.ui.active_pane;
        let tab = self.current_tab_mut();
        match active_pane {
            crate::model::ActivePane::Left => &mut tab.left_pane,
            crate::model::ActivePane::Right => &mut tab.right_pane,
        }
    }

    /// Get a reference to the opposite (inactive) pane in the current tab
    pub fn opposite_pane(&self) -> &crate::model::PaneModel {
        let tab = self.current_tab();
        match self.ui.active_pane {
            crate::model::ActivePane::Left => &tab.right_pane,
            crate::model::ActivePane::Right => &tab.left_pane,
        }
    }

    /// Clear marks on every pane in every tab
    pub fn unmark_all_panes(&mut self) {
        for tab in self.tabs.tabs.iter_mut() {
            tab.left_pane.marking.unmark_all();
            tab.right_pane.marking.unmark_all();
        }
    }

    /// Attach persistence locations and load the registered folders from them.
    pub fn attach_storage(&mut self, storage: StoragePaths) {
        if let Some(path) = &storage.registered_folders {
            if let Err(e) = self.registered_folders.load_from_file(path) {
                tracing::warn!("Failed to load registered folders: {}", e);
            }
        }
        self.storage = storage;
    }

    /// Persist the registered folders; a no-op when no storage is attached.
    pub fn save_registered_folders(&self) {
        if let Some(path) = &self.storage.registered_folders {
            if let Err(e) = self.registered_folders.save_to_file(path) {
                tracing::warn!("Failed to save registered folders: {}", e);
            }
        }
    }

    /// Save current state to session storage; a no-op when no storage is attached.
    pub fn save_session(&mut self) -> Result<(), crate::session::SessionError> {
        let Some(path) = self.storage.session.clone() else {
            return Ok(());
        };

        // The active tab's cursor side is live in `ui.active_pane`; every other tab
        // parked its own on the way out. Park this one too so all of them serialise.
        let idx = self.tabs.active_index;
        self.tabs.tabs[idx].active_pane = self.ui.active_pane;

        let session = crate::session::save_session(
            &self.tabs.tabs,
            self.tabs.active_index,
            self.ui.active_pane,
            &std::collections::HashSet::new(),
            self.ui.layout.show_task_panel,
            self.ui.layout.task_panel_height,
        );

        session.save_to_file(&path)
    }

    /// Restore state from session storage; a no-op when no storage is attached.
    pub fn restore_session(&mut self) -> Result<(), crate::session::SessionError> {
        let Some(path) = self.storage.session.clone() else {
            return Ok(());
        };
        let session = crate::session::SessionState::load_from_file(&path)?;
        self.apply_session(&session);
        Ok(())
    }

    /// Apply a loaded session to this state (the file-free half of `restore_session`).
    pub(crate) fn apply_session(&mut self, session: &crate::session::SessionState) {
        // Restore tabs verbatim — no path probing here. A saved path that has since
        // vanished is discovered by the pane's own ReadDirectory and repaired by
        // `JobKind::ResolveFallbackPath`; doing it here blocked startup for the full
        // network timeout on every unreachable path (bundle 20260910-203646).
        self.tabs.tabs = crate::session::restore_tabs(session);

        // Prevent duplicate IDs: next_tab_id must be greater than all restored IDs
        self.tabs.update_next_id_after_restore();

        // Restore active tab index (ensure it's valid)
        if session.active_tab_index < self.tabs.tabs.len() {
            self.tabs.active_index = session.active_tab_index;
        } else {
            self.tabs.active_index = 0;
        }

        // Restore the cursor side. Each tab carries its own; the session-wide value is
        // the active tab's, and is authoritative for it -- a session file written before
        // the side became per-tab has only that one, with every tab defaulting to Left.
        let restored_pane: crate::model::ActivePane = session.active_pane.into();
        let idx = self.tabs.active_index;
        self.tabs.tabs[idx].active_pane = restored_pane;
        self.ui.active_pane = restored_pane;

        // Restore task panel settings
        self.ui.layout.show_task_panel = session.show_task_panel;
        self.ui.layout.task_panel_height = session.task_panel_height;
    }

    /// The production constructor: attach the user's config dir as storage (loading
    /// the registered folders), then restore the saved session.
    pub fn new_with_session(config: AppConfig) -> Self {
        let mut state = Self::new(config);
        state.attach_storage(StoragePaths::user_config_dir());

        // Try to restore session, but don't fail if it doesn't work
        if let Err(e) = state.restore_session() {
            tracing::warn!("Failed to restore session: {}", e);
        }

        state
    }
}

pub use crate::config::AppConfig;

/// Explicit state change operations
#[derive(Debug, Clone)]
pub enum Transition {
    // Navigation transitions
    CursorMove {
        pane: crate::model::ActivePane,
        delta: isize,
    },
    CursorJump {
        pane: crate::model::ActivePane,
        position: usize,
    },
    ChangeLocation {
        pane: crate::model::ActivePane,
        location: crate::model::Location,
    },
    NavigateUp {
        pane: crate::model::ActivePane,
    },
    NavigateHistory {
        pane: crate::model::ActivePane,
        direction: HistoryDirection,
    },
    NavigateToHistoryIndex {
        pane: crate::model::ActivePane,
        index: usize,
    },
    SwitchPane,
    SyncPanes,
    SwapPanes,

    // Tab management
    CreateTab,
    CloseTab {
        index: usize,
    },
    NextTab,
    PrevTab,
    SwitchTab {
        index: usize,
    },

    // File marking
    ToggleMark {
        location: crate::model::Location,
    },
    MarkAll,
    UnmarkAll,
    MarkPattern {
        pattern: String,
    },
    MarkRange {
        start: usize,
        end: usize,
    },
    InvertMarks,
    EnterRangeMarkingMode,

    // UI Events
    PaneRefreshed {
        tab_id: usize,
        pane: crate::model::ActivePane,
    },

    // Background jobs
    EnqueueJob {
        spec: JobSpec,
    },
    StartNextJob,
    JobStarted {
        job_id: JobId,
    },
    UpdateJobProgress {
        job_id: JobId,
        progress: f64,
    },
    UpdateJobProgressWithDetail {
        job_id: JobId,
        progress: f64,
        progress_message: String,
        operation_detail: String,
    },
    CompleteJob {
        job_id: JobId,
        result: crate::job::OpResult,
    },
    CancelJob {
        job_id: JobId,
    },
    AcknowledgeCancel {
        job_id: JobId,
    },
    /// Write the task-panel line for quiet jobs (pane reads) that have now run past
    /// `QUIET_JOB_ANNOUNCE_AFTER`. The app loop fires this only when
    /// `AppState::quiet_jobs_due` is non-empty, so it does not flood diagnostics.
    AnnounceQuietJobs {
        job_ids: Vec<JobId>,
    },
    /// Read a pane's directory again — the read-failure dialog's `[Retry]`.
    /// `tab_id` is the tab's id, not its position.
    /// Time has passed: poll whichever visible panes are due (Phase 7.5 D5). The App loop
    /// sends this only when `AppState::poll_due_in` says a pane is due.
    PollTick {
        now: std::time::Instant,
    },
    /// A worker reports how long a background poll took (Phase 7.5), just before its result.
    JobElapsed {
        job_id: crate::job::JobId,
        elapsed: std::time::Duration,
    },
    /// Stop polling the active pane's drive for the session; a poll running on it is
    /// cancelled and its result discarded (Phase 7.5 D10e, D18).
    StopPolling,
    /// Resume polling the active pane's drive after a manual or automatic stop, from the
    /// base interval, polling at once.
    StartPolling,
    /// `StopPolling` if the active pane's drive is polled, else `StartPolling`.
    TogglePolling,
    /// The terminal regained focus: poll the visible panes at once, since the user may
    /// have just changed something in another window (Phase 7.5 D17).
    TerminalFocusGained,
    RetryPaneRead {
        tab_id: usize,
        side: crate::model::ActivePane,
    },
    CreateBackgroundJob {
        spec: JobSpec,
        name: String,
        description: String,
    },
    CreateAndStartFileJob {
        spec: JobSpec,
        name: String,
        description: String,
    },
    CreatePendingFileJob {
        spec: JobSpec,
        name: String,
        description: String,
    },
    CreateAndStartCountDownJob {
        spec: JobSpec,
        name: String,
        description: String,
    },
    AddTaskPanelLog {
        message: String,
    },

    // View settings
    ChangeSortMode {
        pane: crate::model::ActivePane,
        mode: crate::model::SortMode,
    },
    ChangeSortOrder {
        pane: crate::model::ActivePane,
        order: crate::model::SortOrder,
    },
    ChangeDisplayMode {
        pane: crate::model::ActivePane,
        mode: crate::model::DisplayMode,
    },
    SetFileMask {
        pane: crate::model::ActivePane,
        mask: Option<String>,
    },
    ToggleHidden,
    Refresh {
        pane: crate::model::ActivePane,
    },
    RefreshAndClearMarks {
        pane: crate::model::ActivePane,
    },
    RefreshNoClearMarks {
        pane: crate::model::ActivePane,
    },

    // UI state
    ChangeUIMode {
        mode: crate::model::UIMode,
    },
    UpdatePaneHeight {
        height: usize,
    },
    UpdatePaneWidth {
        width: usize,
    },
    ShowDialog {
        dialog: crate::dialog::Dialog,
    },
    CloseDialog,
    UpdateDialogInput {
        input: String,
    },
    ConfirmDialog,
    CancelDialog,
    ToggleTaskPanel,
    IncreaseTaskPanelHeight,
    DecreaseTaskPanelHeight,
    /// Move the left/right pane divider right by `PANE_SPLIT_STEP` columns (7.25).
    WidenLeftPane,
    /// Move the left/right pane divider left by `PANE_SPLIT_STEP` columns (7.25).
    WidenRightPane,
    /// Return the left/right pane divider to the even split (7.25).
    ResetPaneSplit,
    ScrollTaskPanelUp,
    ScrollTaskPanelDown,
    ShowContextMenu,
    /// Open the native OS shell context menu for the marked files (or the cursor file).
    ShowShellContextMenu,
    ShowCustomFunctionsDialog,
    /// Invoke a custom function (or menu) by name, resolved from state.custom_functions at runtime.
    InvokeCustomFunctionByName {
        name: String,
    },
    /// Execute a command from a file-type extension association (Phase 6.2)
    ExecuteAssociation {
        command: String,
        working_dir: crate::model::Location,
        shell: Option<String>,
    },
    /// Gate in front of `ExecuteAssociation` (Phase 7.3): sniffs the target
    /// file's magic bytes and warns before running `command` if the content
    /// looks like an executable but the extension disagrees. Behaves exactly
    /// like `ExecuteAssociation` when `magic_byte_detection_enabled` is off.
    ExecuteAssociationChecked {
        path: std::path::PathBuf,
        command: String,
        working_dir: crate::model::Location,
        shell: Option<String>,
    },
    /// Open the "Open With..." picker (Phase 7.3): shown when 2+ `ExtensionAssociation`
    /// entries match the cursor entry's extension, so the user picks which to run
    /// instead of the first match silently winning. Opens only; nothing runs until the
    /// user confirms a selection (see `DialogContent::OpenWithPicker`'s confirm handler).
    /// `paths` is a single-element vec for the ordinary cursor-file flow, or a group of
    /// marked files sharing a (DetectedKind, extension) pair for the batch flow.
    ShowOpenWithPicker {
        candidates: Vec<crate::config::ExtensionAssociation>,
        paths: Vec<std::path::PathBuf>,
    },
    /// Start the batch "Open With..." flow (Phase 7.3 §3): 2+ marked files were
    /// targeted by `Action::OpenWith`. Kicks off `JobKind::DetectFileTypesBatch` to
    /// classify all of them; the completion handler groups by (DetectedKind,
    /// extension) and routes each group (skip / auto-run / picker) from there.
    StartBatchOpenWith {
        paths: Vec<std::path::PathBuf>,
    },
    /// Fallback for `EnterDirectory` when neither an `ExtensionAssociation`
    /// nor a `FileTypeMapping` matched (Phase 7.3 §6): detects the file's
    /// content type before deciding between `OpenWithSystem` (known
    /// non-text kind) and the internal text viewer (`Unknown`), instead of
    /// unconditionally opening the text viewer.
    CheckFallbackFileType {
        location: crate::model::Location,
    },
    /// Detect-then-resolve entry point (Phase 7.3b): started by
    /// `resolve_extension_association` instead of resolving extension-only
    /// candidates inline, when magic-byte detection is enabled and `location` is
    /// a local file. Starts a `JobKind::DetectFileType { ResolveAssociation }`
    /// job; the completion handler resolves FileType-first / extension-fallback
    /// candidates and executes/prompts/falls through accordingly.
    ResolveAssociationByType {
        location: crate::model::Location,
    },
    ShowDriveChangeDialog,
    /// Opens the File Information dialog and immediately starts content-type
    /// detection for local entries (Phase 7.3b, Task 13b reversed the old
    /// manual-trigger design — see `state/handlers/ui.rs`'s handler for the
    /// full reasoning). Detection completion is still routed the same way
    /// as before, by `detected_type_job_id` recorded on the `FileInfoDialog`.
    ShowFileInfo,
    /// Toggle the open File Information dialog's header-bytes view between
    /// hex/offset/ASCII and raw text (Phase 7.3b, Task 10). Pure UI-state
    /// flip — no job — but still routed through a Transition per this
    /// project's state-purity rule.
    ToggleFileInfoHeaderView,
    /// Cycle the open File Information dialog's manual text-encoding
    /// override for the header-bytes text-mode view (Phase 7.3b, Task 12).
    /// Pure UI-state flip — no job — same pattern as
    /// `ToggleFileInfoHeaderView` above.
    CycleFileInfoHeaderEncoding,
    ShowVersion,
    SaveLog,
    RotateHelpLanguage,
    EditConfigFile,
    OpenWithEditor {
        path: String,
    },
    OpenWithSystem {
        path: String,
    },
    ShowRegisteredFolderDialog,
    RegisterCurrentFolder {
        name: String,
        path: String,
    },
    ShowJumpToPathDialog,
    /// Search one level deeper or shallower in the open jump dialog
    ChangeJumpDepth {
        deeper: bool,
    },
    ShowJumpToFileDialog,
    NavigateToRegisteredFolder {
        folder_index: usize,
    },
    MoveToRegisteredFolder {
        folder_index: usize,
    },

    // Configuration
    ReloadConfig,
    UpdateConfig {
        config: Box<AppConfig>,
    },

    // Search
    StartSearch {
        query: String,
    },
    UpdateSearchQuery {
        query: String,
    },
    UpdateSearchResults {
        results: Vec<crate::model::FileEntry>,
    },
    NextSearchResult,
    PrevSearchResult,
    ClearSearch,

    // Viewer
    OpenTextViewer {
        location: crate::model::Location,
    },
    OpenHexViewer {
        location: crate::model::Location,
    },
    /// Open the FullScreen viewer on a media file in Image mode (Phase 7.24).
    OpenImageViewer {
        location: crate::model::Location,
    },
    OpenSideBySideViewer {
        location: crate::model::Location,
        mode: crate::model::ViewerMode,
    },
    /// Reload viewer content with an explicit mode. Used for auto-preview:
    /// cursor moves in SideBySide file pane update the viewer live.
    ReloadViewer {
        location: crate::model::Location,
        mode: crate::model::ViewerMode,
    },
    CloseViewer,
    ViewerSwitchLayout {
        layout: crate::model::ViewerLayout,
    },
    ViewerReady {
        /// The load job that produced this buffer. Routed by id: the viewer that
        /// started it may since have been stashed into a background tab's slot.
        job_id: crate::job::JobId,
        buffer: crate::model::viewer::ViewerBuffer,
        encoding: crate::model::viewer::TextEncoding,
    },
    ViewerLoadComplete {
        contents: Vec<u8>,
    },
    ViewerSearchComplete {
        job_id: crate::job::JobId,
        matches: Vec<(usize, usize, usize)>,
    },
    ViewerCycleEncoding,
    ViewerToggleMode,
    ViewerScrollDown {
        viewport_height: usize,
    },
    ViewerScrollUp,
    ViewerPageDown {
        viewport_height: usize,
    },
    ViewerPageUp {
        viewport_height: usize,
    },
    ViewerJumpToTop,
    ViewerJumpToBottom {
        viewport_height: usize,
    },
    ViewerJumpToLine {
        line_idx: usize,
        viewport_height: usize,
    },
    ViewerMoveToLineStart,
    ViewerMoveToLineEnd {
        viewport_width: usize,
    },
    ViewerStartSearch {
        query: String,
    },
    ViewerFindNext,
    ViewerFindPrev,
    ViewerClearSearch,
    ViewerToggleCaseSensitive,
    ViewerScrollLeft {
        cols: usize,
    },
    ViewerScrollRight {
        cols: usize,
    },
    ViewerFastScrollUp {
        lines: usize,
    },
    ViewerFastScrollDown {
        lines: usize,
        viewport_height: usize,
    },

    /// Open the attribute/timestamp change dialog for marked entries, or the
    /// cursor entry if none are marked (Phase 7.11).
    ShowAttrTimestampDialog,
    /// Apply the currently-edited attribute/timestamp change and enqueue the
    /// corresponding Job(s), closing the dialog.
    ConfirmAttrTimestampDialog,
    /// Open the Create Link dialog for the cursor entry (or first marked
    /// entry), placing the link in the opposite pane's directory (Phase 7.12).
    ShowCreateLinkDialog,
    /// Enqueue the CreateLink Job for the currently-edited dialog state,
    /// closing the dialog.
    ConfirmCreateLinkDialog,
    /// Open the Operation Report dialog for the most recent report in
    /// history (Phase 7.6). No-op with an info log if history is empty.
    ShowOperationReport,
    /// Move the Operation Report dialog's view to an older (`older: true`)
    /// or newer (`older: false`) report in `AppState.operation_reports`.
    /// No-op (clamped, doesn't wrap) at either end of history, and a no-op
    /// if the current dialog isn't `OperationReportView`.
    NavigateOperationReportHistory {
        older: bool,
    },

    // Pattern rename operations
    ShowPatternRenameDialog,
    UpdatePatternRenameFields {
        find: String,
        replace: String,
        use_regex: bool,
        case_sensitive: bool,
    },
    ExecutePatternRename {
        find: String,
        replace: String,
        use_regex: bool,
        case_sensitive: bool,
        targets: Vec<crate::model::Location>,
    },

    // File comparison and split/join operations
    CompareFiles {
        left: crate::model::Location,
        right: crate::model::Location,
    },
    ShowComparisonView {
        diff: crate::job::FileDiff,
    },
    CloseComparisonView,
    ShowSplitJoinDialog,
    ExecuteFileSplit {
        source: crate::model::Location,
        dest_dir: crate::model::Location,
        chunk_size: u64,
    },
    ExecuteFileJoin {
        parts: Vec<crate::model::Location>,
        dest: crate::model::Location,
    },

    // Application control
    Quit,
    ExitAndChangeDirectory,

    // Leap Navigation
    EnterLeap {
        root_dir: std::path::PathBuf,
        root_cursor: usize,
    },
    LeapApplyFilter {
        filtered_entries: Vec<crate::model::FileEntry>,
        cursor: usize,
    },
    LeapUpdateLastValid {
        buffer: String,
    },
    LeapGoParent,
    LeapClearLocal,
    LeapClearAll,
    LeapConfirm,
    LeapCancel,
}

/// History navigation direction
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum HistoryDirection {
    Back,
    Forward,
}

/// Result of applying a state transition
pub struct StateUpdateResult {
    /// Jobs to start
    pub jobs_to_start: Vec<JobSpec>,
    /// Jobs to cancel
    pub jobs_to_cancel: Vec<JobId>,
    /// Completed job IDs (for logging)
    pub completed_jobs: Vec<JobId>,
    /// Failed job IDs (for logging)
    pub failed_jobs: Vec<JobId>,
    /// Cancelled job IDs (for logging)
    pub cancelled_jobs: Vec<JobId>,
    /// Started job IDs (for logging)
    pub started_jobs: Vec<JobId>,
    /// Log messages for task panel
    pub task_panel_logs: Vec<String>,
    /// Keyed task-panel lines: a later entry with the same job id replaces the
    /// earlier row in place instead of adding another (launch feedback).
    pub task_panel_tracked: Vec<(JobId, String)>,
    /// Panes that need refreshing
    pub panes_to_refresh: Vec<PaneRefresh>,
    /// Whether the UI needs to be redrawn
    pub ui_changed: bool,
    /// Signal to app.rs to reload keybindings from file (set by ReloadConfig)
    pub reload_keybindings: bool,
    /// Signal to app.rs to re-assert raw mode and the alternate screen and repaint.
    /// Set when a custom function that ran without `Suspend` finishes: it shared the
    /// console with rwf, and a TUI such as fzf leaves the alternate screen on exit.
    pub reclaim_terminal: bool,
}

impl StateUpdateResult {
    /// Fold another result's side effects into this one.
    ///
    /// Destructures `other` BY VALUE so that adding a new field to
    /// `StateUpdateResult` becomes a compile error here instead of a silently
    /// dropped field — the hazard this replaces was hand-rolled
    /// field-by-field merges at re-entrant `update_state` call sites (Phase
    /// 7.3 code review follow-up).
    pub fn absorb(&mut self, other: StateUpdateResult) {
        let StateUpdateResult {
            jobs_to_start,
            jobs_to_cancel,
            completed_jobs,
            failed_jobs,
            cancelled_jobs,
            started_jobs,
            task_panel_logs,
            task_panel_tracked,
            panes_to_refresh,
            ui_changed,
            reload_keybindings,
            reclaim_terminal,
        } = other;
        self.task_panel_tracked.extend(task_panel_tracked);
        self.jobs_to_start.extend(jobs_to_start);
        self.jobs_to_cancel.extend(jobs_to_cancel);
        self.completed_jobs.extend(completed_jobs);
        self.failed_jobs.extend(failed_jobs);
        self.cancelled_jobs.extend(cancelled_jobs);
        self.started_jobs.extend(started_jobs);
        self.task_panel_logs.extend(task_panel_logs);
        self.panes_to_refresh.extend(panes_to_refresh);
        self.ui_changed = self.ui_changed || ui_changed;
        self.reload_keybindings = self.reload_keybindings || reload_keybindings;
        self.reclaim_terminal = self.reclaim_terminal || reclaim_terminal;
    }

    /// Create an empty result with no side effects
    pub fn none() -> Self {
        Self {
            jobs_to_start: Vec::new(),
            jobs_to_cancel: Vec::new(),
            completed_jobs: Vec::new(),
            failed_jobs: Vec::new(),
            cancelled_jobs: Vec::new(),
            started_jobs: Vec::new(),
            task_panel_logs: Vec::new(),
            task_panel_tracked: Vec::new(),
            panes_to_refresh: Vec::new(),
            ui_changed: false,
            reload_keybindings: false,
            reclaim_terminal: false,
        }
    }

    /// Create a result that starts a job
    pub fn with_job(job: JobSpec) -> Self {
        Self {
            jobs_to_start: vec![job],
            jobs_to_cancel: Vec::new(),
            completed_jobs: Vec::new(),
            failed_jobs: Vec::new(),
            cancelled_jobs: Vec::new(),
            started_jobs: Vec::new(),
            task_panel_logs: Vec::new(),
            task_panel_tracked: Vec::new(),
            panes_to_refresh: Vec::new(),
            ui_changed: true,
            reload_keybindings: false,
            reclaim_terminal: false,
        }
    }

    /// Create a result that only triggers UI update
    pub fn with_ui_change() -> Self {
        Self {
            jobs_to_start: Vec::new(),
            jobs_to_cancel: Vec::new(),
            completed_jobs: Vec::new(),
            failed_jobs: Vec::new(),
            cancelled_jobs: Vec::new(),
            started_jobs: Vec::new(),
            task_panel_logs: Vec::new(),
            task_panel_tracked: Vec::new(),
            panes_to_refresh: Vec::new(),
            ui_changed: true,
            reload_keybindings: false,
            reclaim_terminal: false,
        }
    }

    /// Create a result that refreshes a specific pane
    pub fn with_refresh(tab_id: usize, pane: crate::model::ActivePane) -> Self {
        Self {
            jobs_to_start: Vec::new(),
            jobs_to_cancel: Vec::new(),
            completed_jobs: Vec::new(),
            failed_jobs: Vec::new(),
            cancelled_jobs: Vec::new(),
            started_jobs: Vec::new(),
            task_panel_logs: Vec::new(),
            task_panel_tracked: Vec::new(),
            panes_to_refresh: vec![PaneRefresh { tab_id, pane }],
            ui_changed: true,
            reload_keybindings: false,
            reclaim_terminal: false,
        }
    }

    /// Create a result that cancels a job
    pub fn with_cancel(job_id: JobId) -> Self {
        Self {
            jobs_to_start: Vec::new(),
            jobs_to_cancel: vec![job_id],
            completed_jobs: Vec::new(),
            failed_jobs: Vec::new(),
            cancelled_jobs: Vec::new(),
            started_jobs: Vec::new(),
            task_panel_logs: Vec::new(),
            task_panel_tracked: Vec::new(),
            panes_to_refresh: Vec::new(),
            ui_changed: true,
            reload_keybindings: false,
            reclaim_terminal: false,
        }
    }
}

/// Identifies a pane that needs refreshing
#[derive(Debug, Clone)]
pub struct PaneRefresh {
    pub tab_id: usize,
    pub pane: crate::model::ActivePane,
}

/// Pure function to update state based on transition
pub fn update_state(state: &mut AppState, transition: Transition) -> StateUpdateResult {
    // Phase 7.15: the single choke point for diagnostics. Job events reach here
    // too — `event_receiver::process_pending_events` maps every `JobEvent` to a
    // `Transition` before applying it — so one observation covers both.
    // Costs one atomic load when no diagnostic session is running.
    crate::diagnostics::observe(|| {
        let debug = format!("{transition:?}");
        crate::diagnostics::DiagnosticEvent::Transition {
            name: crate::diagnostics::variant_name(&debug).to_string(),
            detail: crate::diagnostics::truncate_detail(&debug),
        }
    });

    if let Some(result) = state.handle_navigation_transition(&transition) {
        return result;
    }

    if let Some(result) = state.handle_tab_transition(&transition) {
        return result;
    }

    if let Some(result) = state.handle_marking_transition(&transition) {
        return result;
    }

    if let Some(result) = state.handle_job_transition(&transition) {
        return result;
    }

    if let Some(result) = state.handle_job_management_transition(&transition) {
        return result;
    }

    if let Some(result) = state.handle_ui_transition(&transition) {
        return result;
    }

    if let Some(result) = state.handle_view_transition(&transition) {
        return result;
    }

    if let Some(result) = state.handle_search_transition(&transition) {
        return result;
    }

    if let Some(result) = state.handle_viewer_transition(&transition) {
        return result;
    }

    if let Some(result) = state.handle_advanced_transition(&transition) {
        return result;
    }

    if let Some(result) = state.handle_polling_transition(&transition) {
        return result;
    }

    match transition {
        Transition::UpdateDialogInput { input } => {
            state.dialogs.input_buffer = input.clone();

            // If in search mode, update search query in real-time
            if state.ui.mode == crate::model::UIMode::Search {
                state.search.query = input;

                // Filter entries in real-time
                let tab = &state.tabs.tabs[state.tabs.active_index];
                let entries = match state.ui.active_pane {
                    crate::model::ActivePane::Left => &tab.left_pane.entries,
                    crate::model::ActivePane::Right => &tab.right_pane.entries,
                };
                state.search.filter_entries(entries);
            }

            StateUpdateResult::with_ui_change()
        }

        Transition::ReloadConfig => {
            let config_manager = crate::config::ConfigManager::new();

            // Remember settings that require restart to take effect
            let old_workers = state.config.worker_pool_size;
            let old_migemo = state.config.search.dict_path.clone();
            let old_migemo_library = state.config.search.migemo_library.clone();
            let old_use_migemo = state.config.search.use_migemo;

            // Reload config.json. A file that fails to load keeps the running config.
            let (new_config, config_result) =
                crate::config_layers::load_app_config(&config_manager);
            if let Some(new_config) = new_config {
                state.config = new_config;
                // Phase 7.5: intervals restart from the new base; stopped drives stay
                // stopped.
                for change in
                    state
                        .polling
                        .reset_intervals(crate::model::polling::PollingState::interval(
                            state.config.polling_interval_ms,
                        ))
                {
                    tracing::info!("[Poll] {change}");
                }
            }

            // Reload the list-type files through the same path startup uses.
            let layering = crate::config_layers::ConfigLayering::current(&state.config);
            let colors_result = crate::config_layers::load_colors(
                config_manager.colors_path(),
                layering,
                &mut state.config.display.colors,
            );
            let lists = crate::config_layers::load_list_configs(&config_manager, layering);
            state.extension_associations = lists.extension_associations;
            state.file_type_map = lists.file_type_map;
            state.custom_functions = lists.custom_functions;
            state.config_layers = crate::config_layers::ConfigLayers {
                layering,
                built_in_function_names: lists.built_in_function_names,
            };

            // keybindings.json is reloaded in app.rs before this transition, so its
            // result is already current; keep it (found by path, not by slot, since
            // a state built without main.rs has no keybindings row).
            let kb_result = state
                .config_load_results
                .iter()
                .find(|r| r.path == config_manager.keybindings_path())
                .cloned();
            state.config_load_results = [config_result, colors_result]
                .into_iter()
                .chain(kb_result)
                .chain(lists.results)
                .collect();

            // Build feedback messages
            use crate::config::ConfigLoadStatus;
            let mut messages: Vec<String> = Vec::new();
            messages.push("Configuration reloaded:".to_string());
            messages.push(format!(
                "  Layering: {}",
                state.config_layers.layering.label()
            ));

            // Show status for each config file
            for r in &state.config_load_results {
                let filename = r
                    .path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| r.path.to_string_lossy().into_owned());
                let detail = r.detail().map(|d| format!(" ({d})")).unwrap_or_default();
                let line = match &r.status {
                    ConfigLoadStatus::Ok | ConfigLoadStatus::Default(_) => {
                        format!("  [OK]      {filename}{detail}")
                    }
                    ConfigLoadStatus::Skipped(_) => format!("  [Skipped] {filename}{detail}"),
                    ConfigLoadStatus::Error(err) => {
                        format!("  [NG]      {filename} — {err}{detail}")
                    }
                };
                messages.push(line);
            }

            // Restart-required notice
            let mut restart_items: Vec<&str> = Vec::new();
            if state.config.worker_pool_size != old_workers {
                restart_items.push("worker thread count");
            }
            if state.config.search.dict_path != old_migemo {
                restart_items.push("Migemo dictionary path");
            }
            if state.config.search.migemo_library != old_migemo_library {
                restart_items.push("Migemo library path");
            }
            state.apply_use_migemo();
            if state.config.search.use_migemo && !old_use_migemo && !state.search.use_migemo {
                restart_items.push("Migemo search");
            }
            if !restart_items.is_empty() {
                messages.push(format!(
                    "  Note: restart required to apply: {}.",
                    restart_items.join(", ")
                ));
            }

            let mut result = StateUpdateResult::with_ui_change();
            result.task_panel_logs = messages;
            result.reload_keybindings = true;
            result
        }

        Transition::UpdateConfig { config } => {
            state.jobs.max_parallel = config.worker_pool_size;
            state.config = *config;
            state.apply_use_migemo();
            for change in
                state
                    .polling
                    .reset_intervals(crate::model::polling::PollingState::interval(
                        state.config.polling_interval_ms,
                    ))
            {
                tracing::info!("[Poll] {change}");
            }
            StateUpdateResult::with_ui_change()
        }

        Transition::Quit => StateUpdateResult::none(),

        Transition::ExitAndChangeDirectory => StateUpdateResult::none(),

        // Leap Navigation
        Transition::EnterLeap {
            root_dir,
            root_cursor,
        } => {
            state.leap = Some(crate::model::LeapState::new(root_dir, root_cursor));
            state.ui.mode = crate::model::UIMode::Leap;
            StateUpdateResult::none()
        }

        Transition::LeapApplyFilter {
            filtered_entries,
            cursor,
        } => {
            let pane = state.active_pane_mut();
            pane.entries = filtered_entries;
            pane.cursor = cursor;
            let height = state.ui.layout.pane_height;
            state.active_pane_mut().update_scroll(height, 3);
            StateUpdateResult::none()
        }

        Transition::LeapUpdateLastValid { buffer } => {
            if let Some(ref mut leap) = state.leap {
                leap.last_valid_buffer = buffer;
            }
            StateUpdateResult::none()
        }

        Transition::LeapGoParent => {
            if let Some(ref mut leap) = state.leap {
                leap.go_parent();
            }
            StateUpdateResult::none()
        }

        Transition::LeapClearLocal => {
            if let Some(ref mut leap) = state.leap {
                leap.clear_local();
            }
            StateUpdateResult::none()
        }

        Transition::LeapClearAll => {
            if let Some(ref mut leap) = state.leap {
                leap.clear_all();
            }
            StateUpdateResult::none()
        }

        Transition::LeapConfirm => {
            state.leap = None;
            state.ui.mode = crate::model::UIMode::Normal;
            // Remember which entry was selected so we can restore the cursor after
            // apply_current_filter() expands entries back to the full list.
            let selected_location = state
                .active_pane()
                .current_entry()
                .map(|e| e.location.clone());
            let pane = state.active_pane_mut();
            pane.apply_current_filter();
            if let Some(loc) = selected_location {
                if let Some(idx) = pane.entries.iter().position(|e| e.location == loc) {
                    pane.cursor = idx;
                }
            }
            StateUpdateResult::none()
        }

        Transition::LeapCancel => {
            if let Some(leap) = state.leap.take() {
                state.ui.mode = crate::model::UIMode::Normal;
                // Directory restoration handled by caller (app.rs navigates to root_dir first).
                let pane = state.active_pane_mut();
                pane.cursor = leap.root_cursor;
                pane.apply_current_filter();
            }
            StateUpdateResult::none()
        }

        _ => StateUpdateResult::none(),
    }
}

/// Collect fast (instant) candidates for Jump to Directory dialog.
/// Returns current pane subdirs + registered folders + every tab's locations and
/// navigation history (current tab first, newest first).
/// The disk walk is done asynchronously by a CollectJumpCandidates job.
fn collect_jump_path_fast_candidates(state: &AppState) -> Vec<String> {
    use std::collections::HashSet;

    let mut candidates: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    // 1. Current pane subdirs
    let pane = state.active_pane();
    for entry in &pane.entries {
        if entry.is_dir && entry.name != ".." {
            let p = entry.location.display_path();
            if seen.insert(p.clone()) {
                candidates.push(p);
            }
        }
    }

    // 2. Registered folders (expanded)
    for folder in &state.registered_folders.folders {
        let p = state
            .registered_folders
            .expand_path(folder)
            .to_string_lossy()
            .into_owned();
        if !p.is_empty() && seen.insert(p.clone()) {
            candidates.push(p);
        }
    }

    // 3. Both panes of every tab: where it is now, then its history, newest first.
    let current = state.tabs.active_index;
    let sides = [
        state.ui.active_pane,
        match state.ui.active_pane {
            crate::model::ui::ActivePane::Left => crate::model::ui::ActivePane::Right,
            crate::model::ui::ActivePane::Right => crate::model::ui::ActivePane::Left,
        },
    ];
    let other_tabs = state
        .tabs
        .tabs
        .iter()
        .enumerate()
        .filter(|(index, _)| *index != current)
        .map(|(_, tab)| tab);
    for tab in std::iter::once(state.current_tab()).chain(other_tabs) {
        let locations = sides.map(|side| match side {
            crate::model::ui::ActivePane::Left => &tab.left_pane.current_location,
            crate::model::ui::ActivePane::Right => &tab.right_pane.current_location,
        });
        let history = sides
            .iter()
            .flat_map(|side| tab.history.stack_and_pos(*side).0.iter().rev());
        for loc in locations.into_iter().chain(history) {
            let p = loc.display_path();
            if !p.is_empty() && seen.insert(p.clone()) {
                candidates.push(p);
            }
        }
    }

    candidates
}

/// Collect fast (instant) candidates for Jump to File dialog.
/// Returns current pane items (files AND dirs). The disk walk is async.
fn collect_jump_file_fast_candidates(state: &AppState) -> Vec<String> {
    let mut candidates: Vec<String> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();

    let pane = state.active_pane();
    for entry in &pane.entries {
        if entry.name == ".." {
            continue;
        }
        let p = entry.location.display_path();
        if seen.insert(p.clone()) {
            candidates.push(p);
        }
    }

    candidates
}

/// Extract `\\server\share` root from a `Location::Local` network path.
/// Returns `None` for non-network paths.
fn get_share_root_from_location(loc: &crate::model::Location) -> Option<String> {
    if let crate::model::Location::Local(path) = loc {
        let s = path.to_string_lossy();
        let normalized = s.replace('/', "\\");
        if normalized.starts_with("\\\\") {
            let clean = normalized.trim_start_matches('\\');
            let parts: Vec<&str> = clean.split('\\').filter(|p| !p.is_empty()).collect();
            return match parts.len() {
                0 => None,
                1 => Some(format!("\\\\{}", parts[0])),
                _ => Some(format!("\\\\{}\\{}", parts[0], parts[1])),
            };
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ActivePane;

    #[test]
    fn test_current_tab() {
        let config = AppConfig::default();
        let state = AppState::new(config);

        let tab = state.current_tab();
        assert_eq!(tab.id, 0);
    }

    #[test]
    fn test_current_tab_mut() {
        let config = AppConfig::default();
        let mut state = AppState::new(config);

        let tab = state.current_tab_mut();
        tab.id = 42;

        assert_eq!(state.current_tab().id, 42);
    }

    #[test]
    fn test_active_pane_left() {
        let config = AppConfig::default();
        let mut state = AppState::new(config);
        state.ui.active_pane = ActivePane::Left;

        let pane = state.active_pane();
        // Verify we get the left pane
        assert_eq!(pane.cursor, 0);
    }

    #[test]
    fn test_active_pane_right() {
        let config = AppConfig::default();
        let mut state = AppState::new(config);
        state.ui.active_pane = ActivePane::Right;

        let pane = state.active_pane();
        // Verify we get the right pane
        assert_eq!(pane.cursor, 0);
    }

    #[test]
    fn test_active_pane_mut() {
        let config = AppConfig::default();
        let mut state = AppState::new(config);
        state.ui.active_pane = ActivePane::Left;

        {
            let pane = state.active_pane_mut();
            pane.cursor = 5;
        }

        assert_eq!(state.current_tab().left_pane.cursor, 5);
        assert_eq!(state.current_tab().right_pane.cursor, 0);
    }

    #[test]
    fn test_opposite_pane_when_left_active() {
        let config = AppConfig::default();
        let mut state = AppState::new(config);
        state.ui.active_pane = ActivePane::Left;

        // Modify right pane
        state.current_tab_mut().right_pane.cursor = 10;

        // opposite_pane should return right pane
        let opposite = state.opposite_pane();
        assert_eq!(opposite.cursor, 10);
    }

    #[test]
    fn test_opposite_pane_when_right_active() {
        let config = AppConfig::default();
        let mut state = AppState::new(config);
        state.ui.active_pane = ActivePane::Right;

        // Modify left pane
        state.current_tab_mut().left_pane.cursor = 15;

        // opposite_pane should return left pane
        let opposite = state.opposite_pane();
        assert_eq!(opposite.cursor, 15);
    }

    #[test]
    fn test_helper_methods_with_multiple_tabs() {
        let config = AppConfig::default();
        let mut state = AppState::new(config);

        // Create a second tab
        state.tabs.create_tab();
        state.tabs.active_index = 1;

        // Modify the second tab's left pane
        state.current_tab_mut().left_pane.cursor = 20;

        // Verify current_tab returns the second tab
        assert_eq!(state.current_tab().id, 1);
        assert_eq!(state.active_pane().cursor, 20);
    }

    #[test]
    fn test_switch_pane_transition() {
        let config = AppConfig::default();
        let mut state = AppState::new(config);

        assert_eq!(state.ui.active_pane, ActivePane::Left);

        let result = update_state(&mut state, Transition::SwitchPane);
        assert!(result.ui_changed);
        assert_eq!(state.ui.active_pane, ActivePane::Right);

        let result = update_state(&mut state, Transition::SwitchPane);
        assert!(result.ui_changed);
        assert_eq!(state.ui.active_pane, ActivePane::Left);
    }

    #[test]
    fn test_create_tab_transition() {
        let config = AppConfig::default();
        let mut state = AppState::new(config);

        assert_eq!(state.tabs.tabs.len(), 1);
        assert_eq!(state.tabs.active_index, 0);

        let result = update_state(&mut state, Transition::CreateTab);
        assert!(result.ui_changed);
        assert_eq!(state.tabs.tabs.len(), 2);
        assert_eq!(state.tabs.active_index, 1);
    }

    #[test]
    fn test_close_tab_transition() {
        let config = AppConfig::default();
        let mut state = AppState::new(config);

        // Create two more tabs
        state.tabs.create_tab();
        state.tabs.create_tab();
        assert_eq!(state.tabs.tabs.len(), 3);

        let result = update_state(&mut state, Transition::CloseTab { index: 1 });
        assert!(result.ui_changed);
        assert_eq!(state.tabs.tabs.len(), 2);
    }

    /// Closing a tab to the left of the active one must keep the *same* tab active.
    /// The transition clamps the index against the new length, which cannot catch
    /// this -- the index stays in range and quietly selects the neighbour instead.
    #[test]
    fn test_close_tab_left_of_active_keeps_the_same_tab_on_screen() {
        let config = AppConfig::default();
        let mut state = AppState::new(config);

        state.tabs.create_tab();
        state.tabs.create_tab();
        state.tabs.active_index = 1;
        let active_id = state.tabs.tabs[1].id;

        update_state(&mut state, Transition::CloseTab { index: 0 });

        assert_eq!(state.tabs.tabs.len(), 2);
        assert_eq!(state.tabs.active_index, 0);
        assert_eq!(
            state.tabs.tabs[state.tabs.active_index].id, active_id,
            "closing a tab on the left switched the user to a different tab"
        );
    }

    #[test]
    fn test_close_last_tab_fails() {
        let config = AppConfig::default();
        let mut state = AppState::new(config);

        let result = update_state(&mut state, Transition::CloseTab { index: 0 });
        assert!(!result.ui_changed);
        assert_eq!(state.tabs.tabs.len(), 1);
    }

    /// Diagnostic bundle `20260909-222639`: tab 1 on the left pane, tab 2 switched to
    /// the right, back to tab 1 -- which came back on the *right*. `ui.active_pane` is a
    /// single live value shared by every tab, so whichever pane was last chosen anywhere
    /// followed the user into every other tab.
    #[test]
    fn test_each_tab_remembers_its_own_cursor_side() {
        let mut state = AppState::new(AppConfig::default());
        state.tabs.create_tab();

        // Tab 0 stays on the left.
        state.ui.active_pane = ActivePane::Left;

        // Tab 1 moves to the right.
        update_state(&mut state, Transition::NextTab);
        update_state(&mut state, Transition::SwitchPane);
        assert_eq!(state.ui.active_pane, ActivePane::Right);

        // Back to tab 0: its own side, not tab 1's.
        update_state(&mut state, Transition::PrevTab);
        assert_eq!(state.tabs.active_index, 0);
        assert_eq!(
            state.ui.active_pane,
            ActivePane::Left,
            "tab 1's cursor side followed the user into tab 0"
        );

        // ...and forward again: tab 1 kept its own.
        update_state(&mut state, Transition::NextTab);
        assert_eq!(
            state.ui.active_pane,
            ActivePane::Right,
            "tab 1 lost the side it was left on"
        );
    }

    /// `SwitchTab` jumps by index and owes the same hand-off as Next/Prev.
    #[test]
    fn test_switch_tab_by_index_restores_the_cursor_side() {
        let mut state = AppState::new(AppConfig::default());
        state.tabs.create_tab();
        state.tabs.create_tab();

        update_state(&mut state, Transition::SwitchTab { index: 2 });
        update_state(&mut state, Transition::SwitchPane);
        assert_eq!(state.ui.active_pane, ActivePane::Right);

        update_state(&mut state, Transition::SwitchTab { index: 0 });
        assert_eq!(state.ui.active_pane, ActivePane::Left);

        update_state(&mut state, Transition::SwitchTab { index: 2 });
        assert_eq!(state.ui.active_pane, ActivePane::Right);
    }

    /// A brand-new tab starts on the left rather than inheriting the side of the tab it
    /// was created from, and the tab left behind keeps its own.
    #[test]
    fn test_create_tab_starts_on_the_left_and_leaves_the_old_side_intact() {
        let mut state = AppState::new(AppConfig::default());
        update_state(&mut state, Transition::SwitchPane);
        assert_eq!(state.ui.active_pane, ActivePane::Right);

        update_state(&mut state, Transition::CreateTab);
        assert_eq!(state.tabs.active_index, 1);
        assert_eq!(
            state.ui.active_pane,
            ActivePane::Left,
            "the new tab inherited the previous tab's cursor side"
        );

        update_state(&mut state, Transition::PrevTab);
        assert_eq!(state.ui.active_pane, ActivePane::Right);
    }

    /// Closing the active tab lands on another one, which brings its own side with it.
    #[test]
    fn test_closing_the_active_tab_restores_the_next_tabs_cursor_side() {
        let mut state = AppState::new(AppConfig::default());
        state.tabs.create_tab();

        // Tab 1 is on the right; tab 0 stays on the left.
        update_state(&mut state, Transition::NextTab);
        update_state(&mut state, Transition::SwitchPane);
        assert_eq!(state.ui.active_pane, ActivePane::Right);

        // Close tab 1 -> tab 0 becomes active, on the left where it was left.
        update_state(&mut state, Transition::CloseTab { index: 1 });
        assert_eq!(state.tabs.active_index, 0);
        assert_eq!(state.ui.active_pane, ActivePane::Left);
    }

    #[test]
    fn test_next_tab_transition() {
        let config = AppConfig::default();
        let mut state = AppState::new(config);
        state.tabs.create_tab();
        state.tabs.create_tab();

        assert_eq!(state.tabs.active_index, 0);

        let result = update_state(&mut state, Transition::NextTab);
        assert!(result.ui_changed);
        assert_eq!(state.tabs.active_index, 1);

        update_state(&mut state, Transition::NextTab);
        assert_eq!(state.tabs.active_index, 2);

        // Should wrap around
        update_state(&mut state, Transition::NextTab);
        assert_eq!(state.tabs.active_index, 0);
    }

    #[test]
    fn test_prev_tab_transition() {
        let config = AppConfig::default();
        let mut state = AppState::new(config);
        state.tabs.create_tab();
        state.tabs.create_tab();

        assert_eq!(state.tabs.active_index, 0);

        // Should wrap around to last tab
        let result = update_state(&mut state, Transition::PrevTab);
        assert!(result.ui_changed);
        assert_eq!(state.tabs.active_index, 2);

        update_state(&mut state, Transition::PrevTab);
        assert_eq!(state.tabs.active_index, 1);
    }

    #[test]
    fn test_toggle_mark_transition() {
        use crate::model::Location;
        use std::path::PathBuf;

        let config = AppConfig::default();
        let mut state = AppState::new(config);

        let location = Location::Local(PathBuf::from("/test/file.txt"));

        assert!(!state
            .current_tab_mut()
            .left_pane
            .marking
            .is_marked(&location));

        let result = update_state(
            &mut state,
            Transition::ToggleMark {
                location: location.clone(),
            },
        );
        assert!(result.ui_changed);
        assert!(state
            .current_tab_mut()
            .left_pane
            .marking
            .is_marked(&location));

        let result = update_state(
            &mut state,
            Transition::ToggleMark {
                location: location.clone(),
            },
        );
        assert!(result.ui_changed);
        assert!(!state
            .current_tab_mut()
            .left_pane
            .marking
            .is_marked(&location));
    }

    #[test]
    fn test_mark_all_transition() {
        use crate::model::{FileEntry, Location};
        use std::path::PathBuf;
        use std::time::SystemTime;

        let config = AppConfig::default();
        let mut state = AppState::new(config);

        // Add some entries to the active pane
        let entries = vec![
            FileEntry {
                name: "file1.txt".to_string(),
                location: Location::Local(PathBuf::from("/test/file1.txt")),
                size: 100,
                is_dir: false,
                is_hidden: false,
                modified: SystemTime::now(),
                marked: false,
                calculated_size: None,
                is_symlink: false,
                link_target: None,
                link_kind: None,
            },
            FileEntry {
                name: "file2.txt".to_string(),
                location: Location::Local(PathBuf::from("/test/file2.txt")),
                size: 200,
                is_dir: false,
                is_hidden: false,
                modified: SystemTime::now(),
                marked: false,
                calculated_size: None,
                is_symlink: false,
                link_target: None,
                link_kind: None,
            },
        ];
        state.active_pane_mut().entries = entries;

        let result = update_state(&mut state, Transition::MarkAll);
        assert!(result.ui_changed);
        assert_eq!(state.current_tab_mut().left_pane.marking.count(), 2);
    }

    #[test]
    fn test_unmark_all_transition() {
        use crate::model::Location;
        use std::path::PathBuf;

        let config = AppConfig::default();
        let mut state = AppState::new(config);

        state
            .current_tab_mut()
            .left_pane
            .marking
            .toggle(Location::Local(PathBuf::from("/test/file1.txt")));
        state
            .current_tab_mut()
            .left_pane
            .marking
            .toggle(Location::Local(PathBuf::from("/test/file2.txt")));
        assert_eq!(state.current_tab_mut().left_pane.marking.count(), 2);

        let result = update_state(&mut state, Transition::UnmarkAll);
        assert!(result.ui_changed);
        assert_eq!(state.current_tab_mut().left_pane.marking.count(), 0);
    }

    #[test]
    fn test_mark_pattern_transition() {
        use crate::model::{FileEntry, Location};
        use std::path::PathBuf;
        use std::time::SystemTime;

        let config = AppConfig::default();
        let mut state = AppState::new(config);

        let entries = vec![
            FileEntry {
                name: "test.txt".to_string(),
                location: Location::Local(PathBuf::from("/test/test.txt")),
                size: 100,
                is_dir: false,
                is_hidden: false,
                modified: SystemTime::now(),
                marked: false,
                calculated_size: None,
                is_symlink: false,
                link_target: None,
                link_kind: None,
            },
            FileEntry {
                name: "other.doc".to_string(),
                location: Location::Local(PathBuf::from("/test/other.doc")),
                size: 200,
                is_dir: false,
                is_hidden: false,
                modified: SystemTime::now(),
                marked: false,
                calculated_size: None,
                is_symlink: false,
                link_target: None,
                link_kind: None,
            },
        ];
        state.active_pane_mut().entries = entries;

        let result = update_state(
            &mut state,
            Transition::MarkPattern {
                pattern: "*.txt".to_string(),
            },
        );
        assert!(result.ui_changed);
        assert_eq!(state.current_tab_mut().left_pane.marking.count(), 1);
        assert!(state
            .current_tab_mut()
            .left_pane
            .marking
            .is_marked(&Location::Local(PathBuf::from("/test/test.txt"))));
    }

    #[test]
    fn test_mark_range_transition() {
        use crate::model::{FileEntry, Location};
        use std::path::PathBuf;
        use std::time::SystemTime;

        let config = AppConfig::default();
        let mut state = AppState::new(config);

        let entries = vec![
            FileEntry {
                name: "f1.txt".to_string(),
                location: Location::Local(PathBuf::from("/test/f1.txt")),
                size: 10,
                is_dir: false,
                is_hidden: false,
                modified: SystemTime::now(),
                marked: false,
                calculated_size: None,
                is_symlink: false,
                link_target: None,
                link_kind: None,
            },
            FileEntry {
                name: "f2.txt".to_string(),
                location: Location::Local(PathBuf::from("/test/f2.txt")),
                size: 10,
                is_dir: false,
                is_hidden: false,
                modified: SystemTime::now(),
                marked: false,
                calculated_size: None,
                is_symlink: false,
                link_target: None,
                link_kind: None,
            },
            FileEntry {
                name: "f3.txt".to_string(),
                location: Location::Local(PathBuf::from("/test/f3.txt")),
                size: 10,
                is_dir: false,
                is_hidden: false,
                modified: SystemTime::now(),
                marked: false,
                calculated_size: None,
                is_symlink: false,
                link_target: None,
                link_kind: None,
            },
        ];
        state.active_pane_mut().entries = entries;

        let result = update_state(&mut state, Transition::MarkRange { start: 0, end: 1 });
        assert!(result.ui_changed);
        assert_eq!(state.current_tab_mut().left_pane.marking.count(), 2);
    }

    #[test]
    fn test_invert_marks_transition() {
        use crate::model::{FileEntry, Location};
        use std::path::PathBuf;
        use std::time::SystemTime;

        let config = AppConfig::default();
        let mut state = AppState::new(config);

        let entries = vec![
            FileEntry {
                name: "f1.txt".to_string(),
                location: Location::Local(PathBuf::from("/test/f1.txt")),
                size: 10,
                is_dir: false,
                is_hidden: false,
                modified: SystemTime::now(),
                marked: false,
                calculated_size: None,
                is_symlink: false,
                link_target: None,
                link_kind: None,
            },
            FileEntry {
                name: "f2.txt".to_string(),
                location: Location::Local(PathBuf::from("/test/f2.txt")),
                size: 10,
                is_dir: false,
                is_hidden: false,
                modified: SystemTime::now(),
                marked: false,
                calculated_size: None,
                is_symlink: false,
                link_target: None,
                link_kind: None,
            },
        ];
        state.active_pane_mut().entries = entries;

        state
            .current_tab_mut()
            .left_pane
            .marking
            .toggle(Location::Local(PathBuf::from("/test/f1.txt")));
        assert_eq!(state.current_tab_mut().left_pane.marking.count(), 1);

        let result = update_state(&mut state, Transition::InvertMarks);
        assert!(result.ui_changed);
        assert_eq!(state.current_tab_mut().left_pane.marking.count(), 1);
        assert!(state
            .current_tab_mut()
            .left_pane
            .marking
            .is_marked(&Location::Local(PathBuf::from("/test/f2.txt"))));
    }

    #[test]
    fn test_enter_range_marking_mode_transition() {
        let config = AppConfig::default();
        let mut state = AppState::new(config);

        state.active_pane_mut().cursor = 5;

        let result = update_state(&mut state, Transition::EnterRangeMarkingMode);
        assert!(result.ui_changed);
        assert_eq!(state.ui.range_marking_start, Some(5));
    }

    #[test]
    fn test_cursor_move_transition() {
        let config = AppConfig::default();
        let mut state = AppState::new(config);

        // Add some dummy entries so cursor has somewhere to move
        state.active_pane_mut().entries = vec![
            crate::model::FileEntry::dummy("f1"),
            crate::model::FileEntry::dummy("f2"),
            crate::model::FileEntry::dummy("f3"),
        ];

        assert_eq!(state.active_pane().cursor, 0);

        let result = update_state(
            &mut state,
            Transition::CursorMove {
                pane: ActivePane::Left,
                delta: 1,
            },
        );
        assert!(result.ui_changed);
        assert_eq!(state.active_pane().cursor, 1);

        update_state(
            &mut state,
            Transition::CursorMove {
                pane: ActivePane::Left,
                delta: 1,
            },
        );
        assert_eq!(state.active_pane().cursor, 2);

        // Should clamp to last entry
        update_state(
            &mut state,
            Transition::CursorMove {
                pane: ActivePane::Left,
                delta: 1,
            },
        );
        assert_eq!(state.active_pane().cursor, 2);

        // Should clamp to 0
        update_state(
            &mut state,
            Transition::CursorMove {
                pane: ActivePane::Left,
                delta: -10,
            },
        );
        assert_eq!(state.active_pane().cursor, 0);
    }

    #[test]
    fn test_cursor_jump_transition() {
        let config = AppConfig::default();
        let mut state = AppState::new(config);

        state.active_pane_mut().entries = vec![
            crate::model::FileEntry::dummy("f1"),
            crate::model::FileEntry::dummy("f2"),
            crate::model::FileEntry::dummy("f3"),
        ];

        let result = update_state(
            &mut state,
            Transition::CursorJump {
                pane: ActivePane::Left,
                position: 2,
            },
        );
        assert!(result.ui_changed);
        assert_eq!(state.active_pane().cursor, 2);

        // Should clamp
        update_state(
            &mut state,
            Transition::CursorJump {
                pane: ActivePane::Left,
                position: 100,
            },
        );
        assert_eq!(state.active_pane().cursor, 2);
    }

    #[test]
    fn test_change_location_with_cache_hit() {
        use crate::model::Location;
        use std::path::PathBuf;

        let config = AppConfig::default();
        let mut state = AppState::new(config);

        let loc = Location::Local(PathBuf::from("/test"));
        let entries = vec![crate::model::FileEntry::dummy("file")];
        state.cache.insert(loc.clone(), entries);

        let result = update_state(
            &mut state,
            Transition::ChangeLocation {
                pane: ActivePane::Left,
                location: loc.clone(),
            },
        );

        assert!(result.ui_changed);
        assert_eq!(result.jobs_to_start.len(), 0);
        assert_eq!(state.active_pane().current_location, loc);
        assert_eq!(state.active_pane().entries.len(), 1);
    }

    #[test]
    fn test_change_location_with_cache_miss() {
        use crate::model::Location;
        use std::path::PathBuf;

        let config = AppConfig::default();
        let mut state = AppState::new(config);

        let loc = Location::Local(PathBuf::from("/new_place"));

        let result = update_state(
            &mut state,
            Transition::ChangeLocation {
                pane: ActivePane::Left,
                location: loc.clone(),
            },
        );

        assert!(result.ui_changed);
        assert_eq!(result.jobs_to_start.len(), 1);
        assert!(matches!(
            result.jobs_to_start[0].kind,
            crate::job::JobKind::ReadDirectory { .. }
        ));
        assert_eq!(state.active_pane().current_location, loc);
    }

    #[test]
    fn test_enqueue_job_transition() {
        use crate::job::{JobKind, JobSpec};
        let config = AppConfig::default();
        let mut state = AppState::new(config);

        let job_spec = JobSpec::new(JobKind::CountDown {
            duration_secs: 1,
            start_value: 1,
        });

        assert_eq!(state.jobs.queue.len(), 0);

        let result = update_state(&mut state, Transition::EnqueueJob { spec: job_spec });
        assert!(result.ui_changed);
        assert_eq!(state.jobs.queue.len(), 1);
    }

    #[test]
    fn test_start_next_job_transition() {
        use crate::job::{JobKind, JobSpec};
        let config = AppConfig::default();
        let mut state = AppState::new(config);

        let job_spec = JobSpec::new(JobKind::CountDown {
            duration_secs: 1,
            start_value: 1,
        });
        state.jobs.enqueue(job_spec);

        assert_eq!(state.jobs.queue.len(), 1);
        assert_eq!(state.jobs.active.len(), 0);

        let result = update_state(&mut state, Transition::StartNextJob);
        assert!(result.ui_changed);
        assert_eq!(result.jobs_to_start.len(), 1);
        assert_eq!(state.jobs.queue.len(), 0);
        assert_eq!(state.jobs.active.len(), 1);
    }

    #[test]
    fn test_job_started_transition() {
        use crate::job::{ExecutionState, JobKind, JobSpec};
        let config = AppConfig::default();
        let mut state = AppState::new(config);

        let spec = JobSpec::new(JobKind::CountDown {
            duration_secs: 1,
            start_value: 1,
        });
        let job_id = spec.id;
        state.jobs.start_job(spec);

        assert!(matches!(
            state.jobs.active.get(&job_id).unwrap().state,
            ExecutionState::Pending
        ));

        let result = update_state(&mut state, Transition::JobStarted { job_id });
        assert!(result.ui_changed);
        assert!(matches!(
            state.jobs.active.get(&job_id).unwrap().state,
            ExecutionState::Running
        ));
    }

    #[test]
    fn test_complete_job_transition() {
        use crate::job::{JobKind, JobSpec, OpResult, SuccessData};
        let config = AppConfig::default();
        let mut state = AppState::new(config);

        let spec = JobSpec::new(JobKind::CountDown {
            duration_secs: 1,
            start_value: 1,
        });
        let job_id = spec.id;
        state.jobs.start_job(spec);

        let result = update_state(
            &mut state,
            Transition::CompleteJob {
                job_id,
                result: OpResult::Success(SuccessData::None),
            },
        );

        assert!(result.ui_changed);
        assert_eq!(state.jobs.active.len(), 0);
        assert_eq!(state.jobs.completed.len(), 1);
    }

    /// Regression test for the Task 4 (`42e07ad`) data-corruption bug: since
    /// `execute_rename` (Phase 7.6) always returns `OpResult::Success` — even
    /// when the rename failed on disk, recording the failure in the
    /// `OperationRecord` instead — the in-memory pane patch must key off the
    /// record's own `succeeded` flag, not the outer `OpResult` variant.
    /// A failed rename must leave the pane entry at its original name/location.
    #[test]
    fn test_complete_job_rename_failure_does_not_patch_pane() {
        use crate::job::{JobKind, JobSpec, OpResult, SuccessData};
        use crate::model::{Location, OperationRecord, UndoAvailability};
        use std::path::PathBuf;

        let config = AppConfig::default();
        let mut state = AppState::new(config);

        let from = Location::Local(PathBuf::from("/test/old.txt"));
        let to = Location::Local(PathBuf::from("/test/new.txt"));

        let mut original_entry = crate::test_utils::entry("old.txt");
        original_entry.location = from.clone();
        {
            let tab = state.current_tab_mut();
            tab.left_pane.raw_entries = vec![original_entry.clone()];
            tab.left_pane.entries = vec![original_entry.clone()];
        }

        let spec = JobSpec::new(JobKind::Rename {
            from: from.clone(),
            to: to.clone(),
        });
        let job_id = spec.id;
        state.jobs.start_job(spec);

        let failed_record = OperationRecord {
            source: Some(from.clone()),
            destination: Some(to.clone()),
            succeeded: false,
            failure_reason: Some("name conflict".to_string()),
            undo: UndoAvailability::NotApplicable,
        };

        let result = update_state(
            &mut state,
            Transition::CompleteJob {
                job_id,
                result: OpResult::Success(SuccessData::OperationRecords(vec![failed_record])),
            },
        );

        let tab = state.current_tab();
        assert!(
            tab.left_pane
                .raw_entries
                .iter()
                .any(|e| e.location == from && e.name == "old.txt"),
            "entry must remain at its original location/name after a failed rename"
        );
        assert!(
            !tab.left_pane.raw_entries.iter().any(|e| e.location == to),
            "entry must not be patched to the new location on a failed rename"
        );
        // Sanity: this is still a valid CompleteJob transition.
        assert_eq!(state.jobs.active.len(), 0);
        assert_eq!(state.jobs.completed.len(), 1);
        let _ = result;
    }

    #[test]
    fn test_complete_job_delete_partial_failure_only_removes_succeeded_entries() {
        use crate::job::{JobKind, JobSpec, OpResult, SuccessData};
        use crate::model::{Location, OperationRecord, UndoAvailability};
        use std::path::PathBuf;

        let config = AppConfig::default();
        let mut state = AppState::new(config);

        let gone = Location::Local(PathBuf::from("/test/gone.txt"));
        let kept = Location::Local(PathBuf::from("/test/kept.txt"));

        let mut gone_entry = crate::test_utils::entry("gone.txt");
        gone_entry.location = gone.clone();
        let mut kept_entry = crate::test_utils::entry("kept.txt");
        kept_entry.location = kept.clone();
        {
            let tab = state.current_tab_mut();
            tab.left_pane.raw_entries = vec![gone_entry.clone(), kept_entry.clone()];
            tab.left_pane.entries = vec![gone_entry.clone(), kept_entry.clone()];
        }

        let spec = JobSpec::new(JobKind::Delete {
            targets: vec![gone.clone(), kept.clone()],
        });
        let job_id = spec.id;
        state.jobs.start_job(spec);

        let records = vec![
            OperationRecord {
                source: Some(gone.clone()),
                destination: None,
                succeeded: true,
                failure_reason: None,
                undo: UndoAvailability::NotApplicable,
            },
            OperationRecord {
                source: Some(kept.clone()),
                destination: None,
                succeeded: false,
                failure_reason: Some("permission denied".to_string()),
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

        let tab = state.current_tab();
        assert!(
            !tab.left_pane.raw_entries.iter().any(|e| e.location == gone),
            "the successfully deleted entry must be removed from the pane"
        );
        assert!(
            tab.left_pane.raw_entries.iter().any(|e| e.location == kept),
            "the entry whose delete failed must remain in the pane"
        );
        // Sanity: this is still a valid CompleteJob transition.
        assert_eq!(state.jobs.active.len(), 0);
        assert_eq!(state.jobs.completed.len(), 1);
        let _ = result;
    }

    #[test]
    fn test_complete_job_execute_reversal_refreshes_affected_panes() {
        // ExecuteReversal (Phase 7.6 Undo/Redo) has no in-memory patch —
        // it must force a refresh of whichever pane shows a directory one
        // of the completed records touched, or the pane silently goes
        // stale after Undo/Redo runs (found during the branch's final
        // holistic review — every other file-mutating job kind either
        // patches in-memory or pushes panes_to_refresh; this one did
        // neither before this fix).
        use crate::job::{JobKind, JobSpec, OpResult, SuccessData};
        use crate::model::{
            ActivePane, Location, OperationRecord, ReversalAction, UndoAvailability,
        };
        use std::path::PathBuf;

        let config = AppConfig::default();
        let mut state = AppState::new(config);

        let dest_dir = PathBuf::from("/test/dest");
        {
            let tab = state.current_tab_mut();
            tab.left_pane.current_location = Location::Local(dest_dir.clone());
        }

        let restored = Location::Local(dest_dir.join("a.txt"));
        let spec = JobSpec::new(JobKind::ExecuteReversal {
            actions: vec![ReversalAction::Copy {
                from: Location::Local(PathBuf::from("/test/src/a.txt")),
                to: restored.clone(),
            }],
            operation_name: "Copy".to_string(),
            resulting_is_undo: false,
        });
        let job_id = spec.id;
        state.jobs.start_job(spec);

        let records = vec![OperationRecord {
            source: Some(Location::Local(PathBuf::from("/test/src/a.txt"))),
            destination: Some(restored),
            succeeded: true,
            failure_reason: None,
            undo: UndoAvailability::NotApplicable,
        }];

        let result = update_state(
            &mut state,
            Transition::CompleteJob {
                job_id,
                result: OpResult::Success(SuccessData::OperationRecords(records)),
            },
        );

        assert!(
            result
                .panes_to_refresh
                .iter()
                .any(|r| r.tab_id == 0 && matches!(r.pane, ActivePane::Left)),
            "the pane showing the record's destination directory must be refreshed, got: {:?}",
            result.panes_to_refresh
        );
    }

    #[test]
    fn test_cancel_job_transition() {
        use crate::job::{JobKind, JobSpec};
        let config = AppConfig::default();
        let mut state = AppState::new(config);

        let spec = JobSpec::new(JobKind::CountDown {
            duration_secs: 5,
            start_value: 5,
        });
        let job_id = spec.id;
        state.jobs.start_job(spec);

        let result = update_state(&mut state, Transition::CancelJob { job_id });
        assert!(result.ui_changed);
        assert_eq!(result.jobs_to_cancel.len(), 1);
        assert_eq!(result.jobs_to_cancel[0], job_id);
        assert!(state.jobs.active.get(&job_id).unwrap().cancel_requested);
    }

    #[test]
    fn test_sync_panes_transition() {
        use crate::model::Location;
        use std::path::PathBuf;

        let config = AppConfig::default();
        let mut state = AppState::new(config);

        let loc = Location::Local(PathBuf::from("/source"));
        state.current_tab_mut().left_pane.current_location = loc.clone();
        state.ui.active_pane = ActivePane::Left;

        let result = update_state(&mut state, Transition::SyncPanes);

        assert!(result.ui_changed);
        assert_eq!(state.current_tab().right_pane.current_location, loc);
        // Should trigger directory read for right pane (if not cached)
        assert_eq!(result.jobs_to_start.len(), 1);
    }

    #[test]
    fn test_swap_panes_transition() {
        use crate::model::Location;
        use std::path::PathBuf;

        let config = AppConfig::default();
        let mut state = AppState::new(config);

        let loc1 = Location::Local(PathBuf::from("/loc1"));
        let loc2 = Location::Local(PathBuf::from("/loc2"));

        state.current_tab_mut().left_pane.current_location = loc1.clone();
        state.current_tab_mut().right_pane.current_location = loc2.clone();

        let result = update_state(&mut state, Transition::SwapPanes);
        assert!(result.ui_changed);

        assert_eq!(state.current_tab().left_pane.current_location, loc2);
        assert_eq!(state.current_tab().right_pane.current_location, loc1);
    }

    #[test]
    fn test_change_ui_mode_transition() {
        use crate::model::UIMode;
        let config = AppConfig::default();
        let mut state = AppState::new(config);

        assert_eq!(state.ui.mode, UIMode::Normal);

        let result = update_state(
            &mut state,
            Transition::ChangeUIMode {
                mode: UIMode::Dialog,
            },
        );
        assert!(result.ui_changed);
        assert_eq!(state.ui.mode, UIMode::Dialog);
    }

    #[test]
    fn test_show_dialog_transition() {
        use crate::dialog::Dialog;
        let config = AppConfig::default();
        let mut state = AppState::new(config);

        let dialog = Dialog::action_confirm(
            "Title",
            "Message",
            None,
            crate::dialog::ConfirmableAction::ReloadConfig,
        );

        let result = update_state(&mut state, Transition::ShowDialog { dialog });
        assert!(result.ui_changed);
        assert!(state.dialogs.current().is_some());
        assert_eq!(state.dialogs.current().unwrap().title, "Title");
    }

    #[test]
    fn test_close_dialog_transition() {
        use crate::dialog::Dialog;
        let config = AppConfig::default();
        let mut state = AppState::new(config);

        state.dialogs.push(Dialog::action_confirm(
            "Title",
            "Message",
            None,
            crate::dialog::ConfirmableAction::ReloadConfig,
        ));
        assert!(state.dialogs.current().is_some());

        let result = update_state(&mut state, Transition::CloseDialog);
        assert!(result.ui_changed);
        assert!(state.dialogs.current().is_none());
    }

    #[test]
    fn show_operation_report_opens_the_most_recent_report() {
        let mut state = crate::test_utils::test_state();
        state
            .operation_reports
            .push_back(crate::model::OperationReport {
                id: 1,
                operation_name: "Copy".to_string(),
                records: vec![],
                finished_at: std::time::SystemTime::now(),
                is_undo: false,
            });
        // What `handle_job_transition`'s `CompleteJob` would have done for
        // a real undoable Copy: put its id on the live undo stack.
        state.undo_stack.push(1);

        update_state(&mut state, Transition::ShowOperationReport);

        match state.dialogs.current().map(|d| &d.content) {
            Some(crate::dialog::DialogContent::OperationReportView(content)) => {
                assert!(
                    content.is_actionable(),
                    "opening via ShowOperationReport must show the live undo-stack target as actionable"
                );
                assert_eq!(
                    content.history.len(),
                    1,
                    "only one report exists in this test's history"
                );
            }
            other => panic!("expected DialogContent::OperationReportView, got {other:?}"),
        }
    }

    #[test]
    fn show_operation_report_opens_an_empty_dialog_when_history_empty() {
        // `Alt+o` must do exactly one thing: open the Operation Report
        // dialog — even with nothing recorded yet, it should show its own
        // empty state rather than silently logging to the task panel with
        // no dialog appearing at all.
        let mut state = crate::test_utils::test_state();
        let result = update_state(&mut state, Transition::ShowOperationReport);
        assert!(result.ui_changed);

        match state.dialogs.current().map(|d| &d.content) {
            Some(crate::dialog::DialogContent::OperationReportView(content)) => {
                assert!(content.report.records.is_empty());
                assert!(content.is_actionable());
                // The sidebar always renders (see `render_operation_report_dialog`),
                // so `history` must be genuinely empty here — not a
                // single fake entry for the placeholder report, which
                // would show as a misleading browsable row for an
                // operation that never happened.
                assert!(content.history.is_empty());
            }
            other => panic!("expected DialogContent::OperationReportView, got {other:?}"),
        }
    }

    fn sample_operation_report(id: u64, name: &str) -> crate::model::OperationReport {
        crate::model::OperationReport {
            id,
            operation_name: name.to_string(),
            records: vec![],
            finished_at: std::time::SystemTime::now(),
            is_undo: false,
        }
    }

    #[test]
    fn navigate_older_moves_to_the_previous_report() {
        let mut state = crate::test_utils::test_state();
        state
            .operation_reports
            .push_back(sample_operation_report(1, "Copy"));
        state
            .operation_reports
            .push_back(sample_operation_report(2, "Move"));
        state
            .operation_reports
            .push_back(sample_operation_report(3, "Delete"));
        // All three completed as real undoable ops would: each pushed
        // its id onto the live undo stack, oldest first.
        state.undo_stack.extend([1, 2, 3]);
        update_state(&mut state, Transition::ShowOperationReport);

        update_state(
            &mut state,
            Transition::NavigateOperationReportHistory { older: true },
        );

        match state.dialogs.current().map(|d| &d.content) {
            Some(crate::dialog::DialogContent::OperationReportView(content)) => {
                assert_eq!(content.report.operation_name, "Move");
                assert_eq!(content.history_cursor, 1);
                assert_eq!(content.history.len(), 3);
                assert!(!content.is_actionable());
            }
            other => panic!("expected DialogContent::OperationReportView, got {other:?}"),
        }
    }

    #[test]
    fn navigate_older_clamps_at_the_oldest_report() {
        let mut state = crate::test_utils::test_state();
        state
            .operation_reports
            .push_back(sample_operation_report(1, "Copy"));
        state
            .operation_reports
            .push_back(sample_operation_report(2, "Move"));
        state.undo_stack.extend([1, 2]);
        update_state(&mut state, Transition::ShowOperationReport);

        update_state(
            &mut state,
            Transition::NavigateOperationReportHistory { older: true },
        );
        update_state(
            &mut state,
            Transition::NavigateOperationReportHistory { older: true },
        );
        update_state(
            &mut state,
            Transition::NavigateOperationReportHistory { older: true },
        );

        match state.dialogs.current().map(|d| &d.content) {
            Some(crate::dialog::DialogContent::OperationReportView(content)) => {
                assert_eq!(content.report.operation_name, "Copy");
                // `history` is newest-first, so the oldest entry clamps at
                // the *last* index (1 of 2 here), not 0.
                assert_eq!(content.history_cursor, 1);
            }
            other => panic!("expected DialogContent::OperationReportView, got {other:?}"),
        }
    }

    #[test]
    fn navigate_newer_returns_toward_the_latest_report() {
        let mut state = crate::test_utils::test_state();
        state
            .operation_reports
            .push_back(sample_operation_report(1, "Copy"));
        state
            .operation_reports
            .push_back(sample_operation_report(2, "Move"));
        state.undo_stack.extend([1, 2]);
        update_state(&mut state, Transition::ShowOperationReport);
        update_state(
            &mut state,
            Transition::NavigateOperationReportHistory { older: true },
        );

        update_state(
            &mut state,
            Transition::NavigateOperationReportHistory { older: false },
        );

        match state.dialogs.current().map(|d| &d.content) {
            Some(crate::dialog::DialogContent::OperationReportView(content)) => {
                assert_eq!(content.report.operation_name, "Move");
                assert!(content.is_actionable());
            }
            other => panic!("expected DialogContent::OperationReportView, got {other:?}"),
        }
    }

    #[test]
    fn navigate_history_on_a_different_dialog_is_a_noop() {
        let mut state = crate::test_utils::test_state();
        state
            .operation_reports
            .push_back(sample_operation_report(1, "Copy"));
        // No dialog open at all — must not panic.
        let result = update_state(
            &mut state,
            Transition::NavigateOperationReportHistory { older: true },
        );
        assert!(!result.ui_changed);
        assert!(state.dialogs.is_empty());
    }

    #[test]
    fn navigate_history_relocates_by_id_after_front_eviction() {
        // If history evicts its front entry (the history_size cap, see
        // state/handlers/job.rs) while the dialog is open browsing an
        // older report, every surviving report's raw index shifts down by
        // the eviction count. Trusting the stale stored index instead of
        // re-locating the currently-displayed report by its `id` would
        // silently treat a *different* report as "current" — this proves
        // the handler doesn't do that.
        let mut state = crate::test_utils::test_state();
        state
            .operation_reports
            .push_back(sample_operation_report(1, "Copy"));
        state
            .operation_reports
            .push_back(sample_operation_report(2, "Move"));
        state
            .operation_reports
            .push_back(sample_operation_report(3, "Delete"));
        state.undo_stack.extend([1, 2, 3]);
        update_state(&mut state, Transition::ShowOperationReport); // shows id 3 (newest-first index 0)
        update_state(
            &mut state,
            Transition::NavigateOperationReportHistory { older: true },
        ); // shows id 2 (index 1)

        // Simulate the history_size cap evicting the oldest report (id 1)
        // while the dialog is still showing id 2 — exactly what
        // `state/handlers/job.rs`'s eviction does when a new report is
        // pushed past the cap. `undo_stack` still lists id 1 (eviction
        // doesn't touch it — see `AppState::undo_stack`'s doc comment on
        // graceful degradation here), but the freshly rebuilt `history`
        // drops it since its report data is gone, shifting id 3 and id 2
        // down by one index.
        state.operation_reports.pop_front();
        assert_eq!(state.operation_reports.len(), 2);

        // Navigate newer. A buggy raw-index implementation would treat the
        // stale position (1) as "current" — which is now id 3 in the
        // post-eviction list — and, already clamped at the last index,
        // incorrectly no-op instead of moving forward from the report
        // actually on screen (id 2) to the next one (id 3).
        let result = update_state(
            &mut state,
            Transition::NavigateOperationReportHistory { older: false },
        );
        assert!(
            result.ui_changed,
            "must move forward from the report actually displayed, not a stale index"
        );

        match state.dialogs.current().map(|d| &d.content) {
            Some(crate::dialog::DialogContent::OperationReportView(content)) => {
                assert_eq!(content.report.id, 3);
                assert_eq!(content.report.operation_name, "Delete");
                assert!(content.is_actionable());
            }
            other => panic!("expected DialogContent::OperationReportView, got {other:?}"),
        }
    }
}
