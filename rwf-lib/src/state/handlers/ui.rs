use crate::job::JobSpec;
use crate::state::{
    collect_jump_file_fast_candidates, collect_jump_path_fast_candidates,
    get_share_root_from_location, update_state, AppState, StateUpdateResult, Transition,
};

impl AppState {
    pub(crate) fn handle_ui_transition(
        &mut self,
        transition: &Transition,
    ) -> Option<StateUpdateResult> {
        match transition {
            Transition::PaneRefreshed { tab_id, pane } => {
                if let Some(tab) = self.tabs.tabs.iter_mut().find(|t| t.id == *tab_id) {
                    let pane_model = match pane {
                        crate::model::ActivePane::Left => &mut tab.left_pane,
                        crate::model::ActivePane::Right => &mut tab.right_pane,
                    };
                    pane_model.is_loading = false;
                    pane_model.apply_sort();
                    pane_model.apply_current_filter();
                    pane_model
                        .update_scroll(self.ui.layout.pane_height, self.config.ui.scroll_offset);
                    Some(StateUpdateResult::with_ui_change())
                } else {
                    Some(StateUpdateResult::none())
                }
            }
            Transition::ChangeUIMode { mode } => {
                self.ui.mode = *mode;
                Some(StateUpdateResult::with_ui_change())
            }
            Transition::UpdatePaneHeight { height } => {
                self.ui.layout.pane_height = *height;
                Some(StateUpdateResult::with_ui_change())
            }
            Transition::UpdatePaneWidth { width } => {
                // `left_pane_width` is deliberately left alone: it is scaled to the new
                // width at render time (see `split_columns`).
                self.ui.layout.pane_width = *width;
                Some(StateUpdateResult::with_ui_change())
            }
            Transition::ShowDialog { dialog } => {
                self.dialogs.push(dialog.clone());
                Some(StateUpdateResult::with_ui_change())
            }
            Transition::CloseDialog => {
                self.dialogs.pop();
                Some(StateUpdateResult::with_ui_change())
            }
            Transition::ToggleTaskPanel => {
                self.ui.layout.show_task_panel = !self.ui.layout.show_task_panel;
                Some(StateUpdateResult::with_ui_change())
            }
            Transition::IncreaseTaskPanelHeight => {
                if self.ui.layout.task_panel_height < 20 {
                    self.ui.layout.task_panel_height += 1;
                }
                Some(StateUpdateResult::with_ui_change())
            }
            Transition::DecreaseTaskPanelHeight => {
                if self.ui.layout.task_panel_height > 3 {
                    self.ui.layout.task_panel_height -= 1;
                }
                Some(StateUpdateResult::with_ui_change())
            }
            Transition::WidenLeftPane => {
                Some(self.shift_pane_split(i32::from(crate::model::PANE_SPLIT_STEP)))
            }
            Transition::WidenRightPane => {
                Some(self.shift_pane_split(-i32::from(crate::model::PANE_SPLIT_STEP)))
            }
            Transition::ResetPaneSplit => {
                Some(if self.current_tab_mut().left_pane_width.take().is_some() {
                    StateUpdateResult::with_ui_change()
                } else {
                    StateUpdateResult::none()
                })
            }
            Transition::ScrollTaskPanelUp => {
                if self.ui.layout.task_panel_scroll_offset > 0 {
                    self.ui.layout.task_panel_scroll_offset -= 1;
                }
                Some(StateUpdateResult::with_ui_change())
            }
            Transition::ScrollTaskPanelDown => {
                let total_items =
                    self.jobs.queue.len() + self.jobs.active.len() + self.jobs.completed.len();

                if total_items > self.ui.layout.task_panel_height {
                    let max_scroll = total_items.saturating_sub(self.ui.layout.task_panel_height);
                    if self.ui.layout.task_panel_scroll_offset < max_scroll {
                        self.ui.layout.task_panel_scroll_offset += 1;
                    }
                }
                Some(StateUpdateResult::with_ui_change())
            }
            Transition::ConfirmDialog => {
                if let Some(dialog) = self.dialogs.current() {
                    match &dialog.content {
                        crate::dialog::DialogContent::Confirmation(_) => {
                            let title = dialog.title.as_str();
                            if title == "Copy" {
                                let sources: Vec<_> = {
                                    let pane = self.active_pane();
                                    if pane.marking.count() > 0 {
                                        pane.entries
                                            .iter()
                                            .filter(|e| pane.marking.is_marked(&e.location))
                                            .map(|e| e.location.clone())
                                            .collect()
                                    } else if let Some(entry) = pane.current_entry() {
                                        vec![entry.location.clone()]
                                    } else {
                                        vec![]
                                    }
                                };

                                if !sources.is_empty() {
                                    let dest = self.opposite_pane().current_location.clone();
                                    let job_spec =
                                        crate::job::JobSpec::new(crate::job::JobKind::Copy {
                                            sources,
                                            dest,
                                        });
                                    self.dialogs.pop();
                                    return Some(StateUpdateResult::with_job(job_spec));
                                }
                            } else if title == "Move" {
                                let sources: Vec<_> = {
                                    let pane = self.active_pane();
                                    if pane.marking.count() > 0 {
                                        pane.entries
                                            .iter()
                                            .filter(|e| pane.marking.is_marked(&e.location))
                                            .map(|e| e.location.clone())
                                            .collect()
                                    } else if let Some(entry) = pane.current_entry() {
                                        vec![entry.location.clone()]
                                    } else {
                                        vec![]
                                    }
                                };

                                if !sources.is_empty() {
                                    let dest = self.opposite_pane().current_location.clone();
                                    let job_spec =
                                        crate::job::JobSpec::new(crate::job::JobKind::Move {
                                            sources,
                                            dest,
                                        });
                                    self.dialogs.pop();
                                    return Some(StateUpdateResult::with_job(job_spec));
                                }
                            } else if title == "Delete" {
                                let targets: Vec<_> = {
                                    let pane = self.active_pane();
                                    if pane.marking.count() > 0 {
                                        pane.entries
                                            .iter()
                                            .filter(|e| pane.marking.is_marked(&e.location))
                                            .map(|e| e.location.clone())
                                            .collect()
                                    } else if let Some(entry) = pane.current_entry() {
                                        vec![entry.location.clone()]
                                    } else {
                                        vec![]
                                    }
                                };

                                if !targets.is_empty() {
                                    let job_spec =
                                        crate::job::JobSpec::new(crate::job::JobKind::Delete {
                                            targets,
                                        });
                                    self.dialogs.pop();
                                    return Some(StateUpdateResult::with_job(job_spec));
                                }
                            } else if title == "Configuration Editor Closed" {
                                self.dialogs.pop();
                                return Some(update_state(self, Transition::ReloadConfig));
                            }
                        }
                        crate::dialog::DialogContent::Input { .. } => {
                            let title = dialog.title.as_str();
                            let input = self.dialogs.input_buffer.clone();

                            if title == "Search" {
                                if !input.is_empty() {
                                    self.search.add_to_history(input.clone());
                                    if let Some(first_result) = self.search.current_result() {
                                        if let Some(index) = self
                                            .active_pane()
                                            .entries
                                            .iter()
                                            .position(|e| e.location == first_result.location)
                                        {
                                            self.dialogs.pop();
                                            return Some(update_state(
                                                self,
                                                Transition::CursorJump {
                                                    pane: self.ui.active_pane,
                                                    position: index,
                                                },
                                            ));
                                        }
                                    }
                                }
                                self.dialogs.pop();
                                return Some(update_state(
                                    self,
                                    Transition::ChangeUIMode {
                                        mode: crate::model::UIMode::Normal,
                                    },
                                ));
                            } else if title == "Create Directory" {
                                let current_location = self.active_pane().current_location.clone();
                                let new_dir_location = current_location.join(&input);
                                let job_spec =
                                    crate::job::JobSpec::new(crate::job::JobKind::Mkdir {
                                        location: new_dir_location,
                                    });
                                self.dialogs.pop();
                                return Some(StateUpdateResult::with_job(job_spec));
                            } else if title == "Create File" {
                                let current_location = self.active_pane().current_location.clone();
                                let new_file_location = current_location.join(&input);
                                let job_spec =
                                    crate::job::JobSpec::new(crate::job::JobKind::CreateFile {
                                        location: new_file_location,
                                    });
                                self.dialogs.pop();
                                return Some(StateUpdateResult::with_job(job_spec));
                            } else if title == "Wildcard Marking" {
                                if !input.is_empty() {
                                    self.dialogs.pop();
                                    return Some(update_state(
                                        self,
                                        Transition::MarkPattern { pattern: input },
                                    ));
                                }
                            } else if title == "Register Folder" {
                                if !input.is_empty() {
                                    self.dialogs.pop();
                                    let path = self.active_pane().current_location.display_path();
                                    return Some(update_state(
                                        self,
                                        Transition::RegisterCurrentFolder { name: input, path },
                                    ));
                                }
                            } else if title == "File Mask Filter" {
                                let mask = if input.is_empty() { None } else { Some(input) };
                                let pane = self.ui.active_pane;
                                self.dialogs.pop();
                                return Some(update_state(
                                    self,
                                    Transition::SetFileMask { pane, mask },
                                ));
                            }
                        }
                        crate::dialog::DialogContent::DeleteConfirm(
                            crate::dialog::DeleteConfirmDialog { targets, .. },
                        ) => {
                            let jobs_targets: Vec<_> =
                                targets.iter().map(|(loc, _)| loc.clone()).collect();
                            if !jobs_targets.is_empty() {
                                let job_spec =
                                    crate::job::JobSpec::new(crate::job::JobKind::Delete {
                                        targets: jobs_targets,
                                    });
                                self.dialogs.pop();
                                return Some(StateUpdateResult::with_job(job_spec));
                            }
                        }
                        crate::dialog::DialogContent::SimpleRename(_) => {
                            let new_name = self.dialogs.input_buffer.clone();
                            if !new_name.is_empty() {
                                if let Some(entry) = self.active_pane().current_entry() {
                                    let from = entry.location.clone();
                                    let to = from
                                        .parent()
                                        .unwrap_or_else(|| {
                                            self.active_pane().current_location.clone()
                                        })
                                        .join(&new_name);
                                    let job_spec =
                                        crate::job::JobSpec::new(crate::job::JobKind::Rename {
                                            from,
                                            to,
                                        });
                                    self.dialogs.pop();
                                    return Some(StateUpdateResult::with_job(job_spec));
                                }
                            }
                        }
                        crate::dialog::DialogContent::FileMask(crate::dialog::FileMaskDialog {
                            input,
                            ..
                        }) => {
                            let mask = if input.is_empty() {
                                None
                            } else {
                                Some(input.clone())
                            };
                            let pane = self.ui.active_pane;
                            self.dialogs.pop();
                            return Some(update_state(
                                self,
                                Transition::SetFileMask { pane, mask },
                            ));
                        }
                        crate::dialog::DialogContent::DriveSelection(
                            crate::dialog::DriveSelectionDialog {
                                drives,
                                selected_index,
                                filter,
                                ..
                            },
                        ) => {
                            let lower = filter.to_lowercase();
                            let filtered: Vec<&crate::model::drive::DriveInfo> =
                                if filter.is_empty() {
                                    drives.iter().collect()
                                } else {
                                    drives
                                        .iter()
                                        .filter(|d| {
                                            d.display_label().to_lowercase().contains(&lower)
                                                || d.path.to_lowercase().contains(&lower)
                                        })
                                        .collect()
                                };
                            if let Some(drive) = filtered.get(*selected_index) {
                                let location = crate::model::Location::Local(
                                    std::path::PathBuf::from(&drive.path),
                                );
                                let pane = self.ui.active_pane;
                                self.dialogs.pop();
                                return Some(update_state(
                                    self,
                                    Transition::ChangeLocation { pane, location },
                                ));
                            }
                        }
                        crate::dialog::DialogContent::RegisteredFolderSelector(
                            crate::dialog::RegisteredFolderSelectorContent {
                                selected_index, ..
                            },
                        ) => {
                            let folder_index = *selected_index;
                            if self.active_pane().marking.count() > 0 {
                                self.dialogs.pop();
                                return Some(update_state(
                                    self,
                                    Transition::MoveToRegisteredFolder { folder_index },
                                ));
                            } else {
                                self.dialogs.pop();
                                return Some(update_state(
                                    self,
                                    Transition::NavigateToRegisteredFolder { folder_index },
                                ));
                            }
                        }
                        _ => {}
                    }
                }
                self.dialogs.pop();
                Some(StateUpdateResult::with_ui_change())
            }
            Transition::CancelDialog => {
                self.dialogs.pop();
                Some(StateUpdateResult::with_ui_change())
            }
            Transition::ShowShellContextMenu => {
                let pane = self.active_pane();
                let marked = pane.marked_entries();
                let entries = if marked.is_empty() {
                    pane.current_entry().into_iter().collect()
                } else {
                    marked
                };
                let paths: Vec<std::path::PathBuf> = entries
                    .iter()
                    .filter_map(|e| match &e.location {
                        crate::model::Location::Local(p) => Some(p.clone()),
                        _ => None,
                    })
                    .collect();
                if paths.is_empty() {
                    // Nothing selectable, or a remote/archive location: no native menu.
                    return Some(StateUpdateResult::none());
                }
                // The native menu can take a moment to appear; say it was asked for.
                let first = Self::base_name(&paths[0].to_string_lossy());
                let name = if paths.len() > 1 {
                    format!("{first} (+{})", paths.len() - 1)
                } else {
                    first
                };
                let line = Self::task_line("Menu", &name, "opening shell menu…");
                Some(Self::with_launch_feedback(
                    crate::job::JobSpec::new(crate::job::JobKind::ShellContextMenu {
                        paths,
                        anchor: None,
                    }),
                    Some(line),
                ))
            }
            Transition::ShowContextMenu => {
                let dialog = crate::dialog::Dialog::context_menu();
                self.dialogs.push(dialog);

                // Kick off live content-type detection for the "Open With..." row
                // label (Phase 7.3b, Task 9) — mirrors the File Info dialog's
                // on-demand 'd'-key detection (same guard philosophy as Tasks 5/6/8:
                // magic-byte detection off, or a non-Local/directory entry, means
                // no doomed detect job and the row stays plain "Open With...").
                let entry = self.active_pane().current_entry().cloned();
                if let Some(entry) = entry {
                    let is_local = matches!(entry.location, crate::model::Location::Local(_));
                    if self.config.magic_byte_detection_enabled && is_local && !entry.is_dir {
                        let path: std::path::PathBuf = entry.location.display_path().into();
                        let job_spec =
                            crate::job::JobSpec::new(crate::job::JobKind::DetectFileType {
                                path,
                                purpose: crate::job::DetectFileTypePurpose::ContextMenuLabel,
                            });
                        let job_id = job_spec.id;
                        if let Some(dialog) = self.dialogs.current_mut() {
                            if let crate::dialog::DialogContent::ContextMenu(d) =
                                &mut dialog.content
                            {
                                d.detected_type_job_id = Some(job_id);
                            }
                        }
                        return Some(StateUpdateResult::with_job(job_spec));
                    }
                }
                Some(StateUpdateResult::with_ui_change())
            }
            Transition::ShowCustomFunctionsDialog => {
                let functions = self.custom_functions.clone();
                if functions.is_empty() {
                    tracing::info!(
                        "No custom functions loaded (custom_functions.json missing or empty)"
                    );
                    let mut result = StateUpdateResult::with_ui_change();
                    result.task_panel_logs.push(
                        "[WARN] No custom functions loaded — custom_functions.json is missing or empty"
                            .to_string(),
                    );
                    Some(result)
                } else {
                    let mut dialog = crate::dialog::Dialog::custom_function_selector(functions);
                    if let crate::dialog::DialogContent::CustomFunctionSelector(content) =
                        &mut dialog.content
                    {
                        content.origins = content
                            .functions
                            .iter()
                            .map(|f| (f.name.clone(), self.config_layers.function_origin(&f.name)))
                            .collect();
                    }
                    self.dialogs.push(dialog);
                    Some(StateUpdateResult::with_ui_change())
                }
            }
            Transition::InvokeCustomFunctionByName { name } => {
                let func = self
                    .custom_functions
                    .iter()
                    .find(|f| f.name == *name)
                    .cloned();
                if let Some(func) = func {
                    match self.custom_function_job(&func, None) {
                        crate::state::helpers::CustomFunctionOutcome::Menu => {
                            let title = func.name.clone();
                            let items = func.menu_items().to_vec();
                            self.dialogs
                                .push(crate::dialog::Dialog::custom_function_menu(title, items));
                            Some(StateUpdateResult::with_ui_change())
                        }
                        crate::state::helpers::CustomFunctionOutcome::Job(job_spec) => {
                            Some(StateUpdateResult::with_job(*job_spec))
                        }
                        crate::state::helpers::CustomFunctionOutcome::NeedsInput => {
                            // Previously this path silently stripped `$I` and ran the
                            // command with a hole in it; prompt like every other
                            // invocation route does.
                            let prompt =
                                crate::state::macro_expander::MacroExpander::extract_i_prompt(
                                    func.get_command().unwrap_or(""),
                                )
                                .unwrap_or_else(|| "Enter input".to_string());
                            self.dialogs.push(crate::dialog::Dialog::input(
                                "Custom Function Input",
                                &prompt,
                                "",
                            ));
                            self.pending_custom_function_input = Some(func);
                            Some(StateUpdateResult::with_ui_change())
                        }
                        crate::state::helpers::CustomFunctionOutcome::Nothing => None,
                    }
                } else {
                    tracing::warn!("InvokeCustomFunctionByName: no function named {:?}", name);
                    // Surfaced, not just logged: a bound key that does nothing looks like
                    // keybindings.json was ignored, when the function list is what's missing.
                    let mut result = StateUpdateResult::with_ui_change();
                    result.task_panel_logs.push(format!(
                        "[WARN] No custom function named \"{name}\" — check custom_functions.json"
                    ));
                    Some(result)
                }
            }
            Transition::ExecuteAssociation {
                command,
                working_dir,
                shell,
            } => {
                let job_spec = crate::job::JobSpec::execute_association(
                    command.clone(),
                    working_dir.clone(),
                    shell.clone(),
                );
                Some(StateUpdateResult::with_job(job_spec))
            }
            Transition::ExecuteAssociationChecked {
                path,
                command,
                working_dir,
                shell,
            } => {
                let line =
                    Self::launch_line(&path.to_string_lossy(), "launching with association…");
                let job_spec = self.checked_association_job(
                    path.clone(),
                    command.clone(),
                    working_dir.clone(),
                    shell.clone(),
                );
                Some(Self::with_launch_feedback(job_spec, Some(line)))
            }
            Transition::ShowOpenWithPicker { candidates, paths } => {
                // Reached via the flag-off/non-Local extension-only path in
                // `resolve_extension_association` — content-type detection never ran,
                // so there's no kind to show in the title.
                let dialog = crate::dialog::Dialog::open_with_picker(
                    paths.clone(),
                    candidates.clone(),
                    None,
                );
                self.dialogs.push(dialog);
                Some(StateUpdateResult::with_ui_change())
            }
            Transition::StartBatchOpenWith { paths } => {
                let job_spec =
                    crate::job::JobSpec::new(crate::job::JobKind::DetectFileTypesBatch {
                        paths: paths.clone(),
                    });
                Some(StateUpdateResult::with_job(job_spec))
            }
            Transition::CheckFallbackFileType { location } => {
                // Magic-byte detection only makes sense against a real filesystem
                // path. `display_path()` for non-Local locations (Archive, Ssh,
                // Cloud) is a synthetic string (e.g. "archive.zip#inner/notes.txt"),
                // not something `std::fs` can open — a DetectFileType job against
                // it would just fail. Skip detection for those and go straight to
                // the text viewer, exactly like before this fallback existed (the
                // viewer's LoadFileForViewer job is location-aware and handles
                // Archive/Ssh/Cloud correctly).
                match location {
                    crate::model::Location::Local(_) => {
                        let path: std::path::PathBuf = location.display_path().into();
                        let job_spec =
                            crate::job::JobSpec::new(crate::job::JobKind::DetectFileType {
                                path,
                                purpose: crate::job::DetectFileTypePurpose::FallbackOpen {
                                    location: location.clone(),
                                },
                            });
                        Some(StateUpdateResult::with_job(job_spec))
                    }
                    _ => Some(update_state(
                        self,
                        Transition::OpenTextViewer {
                            location: location.clone(),
                        },
                    )),
                }
            }
            Transition::ResolveAssociationByType { location } => {
                // Only reached for `Location::Local` (see `resolve_extension_association`'s
                // pre-check) — no non-Local branch needed here, unlike `CheckFallbackFileType`.
                let path: std::path::PathBuf = location.display_path().into();
                let job_spec = crate::job::JobSpec::new(crate::job::JobKind::DetectFileType {
                    path,
                    purpose: crate::job::DetectFileTypePurpose::ResolveAssociation {
                        location: location.clone(),
                    },
                });
                Some(StateUpdateResult::with_job(job_spec))
            }
            Transition::ShowDriveChangeDialog => {
                let mut entries = Vec::new();

                // 1. Home directory
                if let Some(home) = dirs::home_dir() {
                    entries.push(crate::model::drive::DriveInfo {
                        path: home.to_string_lossy().into_owned(),
                        label: "~ User Directory".to_string(),
                        drive_type: crate::model::drive::DriveType::Local,
                        total_space: None,
                        free_space: None,
                    });
                }

                // 2. Network shares discovered from both panes' history
                let (left_stack, right_stack, cur_left, cur_right) = {
                    let tab = self.current_tab();
                    let (ls, _) = tab
                        .history
                        .stack_and_pos(crate::model::ui::ActivePane::Left);
                    let (rs, _) = tab
                        .history
                        .stack_and_pos(crate::model::ui::ActivePane::Right);
                    (
                        ls.to_vec(),
                        rs.to_vec(),
                        tab.left_pane.current_location.clone(),
                        tab.right_pane.current_location.clone(),
                    )
                };
                let mut nw_roots: std::collections::BTreeSet<String> =
                    std::collections::BTreeSet::new();
                for loc in left_stack
                    .iter()
                    .chain(right_stack.iter())
                    .chain(std::iter::once(&cur_left))
                    .chain(std::iter::once(&cur_right))
                {
                    if let Some(root) = get_share_root_from_location(loc) {
                        nw_roots.insert(root);
                    }
                }
                for root in &nw_roots {
                    entries.push(crate::model::drive::DriveInfo {
                        path: root.clone(),
                        label: root.clone(),
                        drive_type: crate::model::drive::DriveType::Network,
                        total_space: None,
                        free_space: None,
                    });
                }

                // 3. System drives — listed by a worker and appended when they arrive.
                // Enumerating them asks every drive for its label and free space, and
                // a disconnected network drive answers only after a timeout; this used
                // to run right here, on the input thread (Phase 7.21-B).
                let job = crate::job::JobSpec::new(crate::job::JobKind::ListDrives);
                let mut dialog =
                    crate::dialog::Dialog::drive_selection(entries, self.ui.active_pane);
                if let crate::dialog::DialogContent::DriveSelection(d) = &mut dialog.content {
                    d.loading_job_id = Some(job.id);
                }
                self.dialogs.push(dialog);
                let mut result = StateUpdateResult::with_job(job);
                result.ui_changed = true;
                Some(result)
            }
            Transition::ShowFileInfo => {
                if let Some(entry) = self.active_pane().current_entry() {
                    let mut dialog = crate::dialog::Dialog::file_info(entry);
                    // Auto-start content-type detection the moment the dialog
                    // opens (Phase 7.3b, Task 13b) — this used to require an
                    // explicit `d` keypress, but detection is a cheap async
                    // `Job` (reads only the first ~64-300 bytes), not a
                    // blocking read, so gating it behind a manual trigger had
                    // no real payoff. Only meaningful for local entries —
                    // archive-internal/remote entries skip it, same guard the
                    // old manual-trigger handler used (real filesystem I/O is
                    // meaningless there).
                    if let crate::model::Location::Local(path) = &entry.location {
                        let job_spec =
                            crate::job::JobSpec::new(crate::job::JobKind::DetectFileType {
                                path: path.clone(),
                                purpose: crate::job::DetectFileTypePurpose::FileInfoDisplay,
                            });
                        let job_id = job_spec.id;
                        if let crate::dialog::DialogContent::FileInfo(d) = &mut dialog.content {
                            d.detecting = true;
                            d.detected_type_job_id = Some(job_id);
                        }
                        self.dialogs.push(dialog);
                        return Some(StateUpdateResult::with_job(job_spec));
                    }
                    // Non-local entries (archive-internal, remote): a real
                    // detect job against the synthetic display_path() would
                    // just fail, so report "not available" immediately rather
                    // than silently never detecting anything (same message
                    // the old manual `d`-trigger handler used).
                    if let crate::dialog::DialogContent::FileInfo(d) = &mut dialog.content {
                        d.detected_type = Some("not available for this location".to_string());
                    }
                    self.dialogs.push(dialog);
                    Some(StateUpdateResult::with_ui_change())
                } else {
                    Some(StateUpdateResult::none())
                }
            }
            Transition::ToggleFileInfoHeaderView => {
                // Pure UI-state flip (Phase 7.3b, Task 10) — flip whichever
                // FileInfo dialog is currently on top of the stack. No job;
                // routed through a Transition per the project's state-purity
                // rule (never mutate dialog content from the input/render
                // layers directly).
                if let Some(dialog) = self.dialogs.current_mut() {
                    if let crate::dialog::DialogContent::FileInfo(d) = &mut dialog.content {
                        d.header_hex_mode = !d.header_hex_mode;
                    }
                }
                Some(StateUpdateResult::with_ui_change())
            }
            Transition::ShowAttrTimestampDialog => {
                let pane = self.active_pane();
                let targets: Vec<crate::model::Location> = if pane.marking.count() > 0 {
                    pane.entries
                        .iter()
                        .filter(|e| pane.marking.is_marked(&e.location))
                        .map(|e| e.location.clone())
                        .collect()
                } else if let Some(entry) = pane.current_entry() {
                    vec![entry.location.clone()]
                } else {
                    Vec::new()
                };

                if targets.is_empty() {
                    return Some(StateUpdateResult::none());
                }

                self.dialogs
                    .push(crate::dialog::Dialog::attr_timestamp(targets));
                Some(StateUpdateResult::with_ui_change())
            }
            Transition::ConfirmAttrTimestampDialog => {
                let Some(dialog) = self.dialogs.current() else {
                    return Some(StateUpdateResult::none());
                };
                let crate::dialog::DialogContent::AttrTimestamp(d) = &dialog.content else {
                    return Some(StateUpdateResult::none());
                };

                let attrs = d.to_attribute_change();
                let times = d.to_timestamp_change();
                let targets = d.targets.clone();

                let mut jobs = Vec::new();
                if !attrs.is_empty() {
                    jobs.push(crate::job::JobSpec::new(
                        crate::job::JobKind::ChangeAttributes {
                            targets: targets.clone(),
                            attrs,
                        },
                    ));
                }
                if !times.is_empty() {
                    jobs.push(crate::job::JobSpec::new(
                        crate::job::JobKind::ChangeTimestamps { targets, times },
                    ));
                }

                self.dialogs.pop();

                if jobs.is_empty() {
                    return Some(StateUpdateResult::with_ui_change());
                }
                let mut result = StateUpdateResult::with_ui_change();
                result.jobs_to_start = jobs;
                Some(result)
            }
            Transition::ShowCreateLinkDialog => {
                let target = {
                    let pane = self.active_pane();
                    if pane.marking.count() > 0 {
                        pane.entries
                            .iter()
                            .find(|e| pane.marking.is_marked(&e.location))
                            .map(|e| e.location.clone())
                    } else {
                        pane.current_entry().map(|e| e.location.clone())
                    }
                };
                let Some(target) = target else {
                    return Some(StateUpdateResult::none());
                };

                // Create Link only makes sense between two local directories;
                // if the opposite pane is remote/archive there's nowhere
                // sensible to place the link.
                let dest_dir = match &self.opposite_pane().current_location {
                    crate::model::Location::Local(path) => path.clone(),
                    _ => return Some(StateUpdateResult::none()),
                };

                self.dialogs
                    .push(crate::dialog::Dialog::create_link(target, dest_dir));
                Some(StateUpdateResult::with_ui_change())
            }
            Transition::ConfirmCreateLinkDialog => {
                let Some(dialog) = self.dialogs.current() else {
                    return Some(StateUpdateResult::none());
                };
                let crate::dialog::DialogContent::CreateLink(d) = &dialog.content else {
                    return Some(StateUpdateResult::none());
                };
                if d.link_name.is_empty() {
                    return Some(StateUpdateResult::none());
                }

                let job_spec = crate::job::JobSpec::new(crate::job::JobKind::CreateLink {
                    target: d.target.clone(),
                    link_path: d.link_path(),
                    kind: d.kind,
                });

                self.dialogs.pop();
                Some(StateUpdateResult::with_job(job_spec))
            }
            Transition::ShowOperationReport => {
                self.dialogs
                    .push(self.operation_report_dialog_for_current_state());
                Some(StateUpdateResult::with_ui_change())
            }
            Transition::NavigateOperationReportHistory { older } => {
                let Some(dialog) = self.dialogs.current() else {
                    return Some(StateUpdateResult::none());
                };
                let crate::dialog::DialogContent::OperationReportView(content) = &dialog.content
                else {
                    return Some(StateUpdateResult::none());
                };

                // Re-derive against the live stacks rather than trusting the
                // dialog's own (possibly stale, if a job completed while
                // browsing) `history`.
                let slots = self.operation_history_slots();
                if slots.is_empty() {
                    return Some(StateUpdateResult::none());
                }
                // Re-locate the currently-displayed report by identity, not
                // by its stored index: if history evicted its front entry
                // (the history_size cap, see state/handlers/job.rs) while
                // this dialog was open, every surviving report's index in
                // the freshly rebuilt `slots` may differ from the stale
                // stored one — trusting the stale index would silently
                // show a different report than the one on screen. Only
                // fall back to the clamped stored index in the rarer case
                // where the displayed report itself is no longer part of
                // the live history (nothing to re-locate by id).
                let current_position = slots
                    .iter()
                    .position(|r| r.id == content.report.id)
                    .unwrap_or_else(|| content.history_cursor.min(slots.len() - 1));
                // `slots` is newest-first (index 0) to oldest-last — the
                // reverse order of the old flat-deque list this replaced —
                // so "older" now *increases* the index and "newer"
                // decreases it.
                let new_position = if *older {
                    (current_position + 1).min(slots.len() - 1)
                } else {
                    current_position.saturating_sub(1)
                };
                if new_position == current_position {
                    // Already at the boundary in the requested direction.
                    return Some(StateUpdateResult::none());
                }
                let actionable: Vec<bool> = slots
                    .iter()
                    .map(|r| self.is_undo_redo_target(r.id))
                    .collect();

                if let Some(dialog) = self.dialogs.current_mut() {
                    *dialog = crate::dialog::Dialog::operation_report_view_at(
                        slots,
                        actionable,
                        new_position,
                    );
                }
                Some(StateUpdateResult::with_ui_change())
            }
            Transition::CycleFileInfoHeaderEncoding => {
                // Pure UI-state flip (Phase 7.3b, Task 12) — cycle whichever
                // FileInfo dialog is currently on top of the stack through
                // TextEncoding::next(). The `e`-key guard in the input layer
                // only fires once `header_encoding` is `Some` (i.e. after
                // detection has run), so the `None` branch here should be
                // unreachable via the real UI path — but we still handle it
                // defensively (no-op) rather than panicking.
                if let Some(dialog) = self.dialogs.current_mut() {
                    if let crate::dialog::DialogContent::FileInfo(d) = &mut dialog.content {
                        if let Some(enc) = d.header_encoding {
                            d.header_encoding = Some(enc.next());
                        }
                    }
                }
                Some(StateUpdateResult::with_ui_change())
            }
            Transition::ShowVersion => {
                let dialog = crate::dialog::Dialog::version();
                self.dialogs.push(dialog);
                Some(StateUpdateResult::with_ui_change())
            }
            Transition::SaveLog => {
                let _ = self.log_manager.save_to_file();
                Some(StateUpdateResult::with_ui_change())
            }
            Transition::RotateHelpLanguage => {
                let current_lang = &self.config.help_language;
                let next_lang = crate::help_content::HelpContent::next_language(current_lang);
                self.config.help_language = next_lang.clone();

                if let Some(dialog) = self.dialogs.current_mut() {
                    if let crate::dialog::DialogContent::Help(crate::dialog::HelpDialog {
                        ref mut language,
                        ref mut entries,
                        ..
                    }) = dialog.content
                    {
                        *language = next_lang.clone();
                        let descriptions =
                            crate::help_content::ActionDescriptions::load(&next_lang);
                        *entries = crate::help_content::build_help_entries(
                            &self.config.key_bindings,
                            &descriptions,
                            &self.custom_functions,
                            self.config.help_show_unbound,
                            &self.config,
                            Some(&self.config_layers),
                        );
                    }
                }
                Some(StateUpdateResult::with_ui_change())
            }
            Transition::ShowRegisteredFolderDialog => {
                let folders = self.registered_folders.folders.clone();
                let dialog = crate::dialog::Dialog::registered_folder_selector(folders);
                self.dialogs.push(dialog);
                Some(StateUpdateResult::with_ui_change())
            }
            Transition::ShowJumpToPathDialog => {
                let root = self.active_pane().current_location.display_path();
                let fast_candidates = collect_jump_path_fast_candidates(self);
                let job_spec =
                    crate::job::JobSpec::new(crate::job::JobKind::CollectJumpCandidates {
                        root: root.clone(),
                        include_files: false,
                        max_results: self.config.jump_nav.jump_path_max_results,
                        max_depth: self.config.jump_nav.jump_path_max_depth,
                    });
                let job_id = job_spec.id;
                let mut dialog = crate::dialog::Dialog::jump_to_path(
                    root,
                    fast_candidates,
                    self.config.jump_nav.jump_path_max_depth,
                );
                if let crate::dialog::DialogContent::JumpToPath(crate::dialog::JumpToPathDialog {
                    loading_job_id,
                    ..
                }) = &mut dialog.content
                {
                    *loading_job_id = Some(job_id);
                }
                self.dialogs.push(dialog);
                Some(StateUpdateResult::with_job(job_spec))
            }
            Transition::ShowJumpToFileDialog => {
                let root = self.active_pane().current_location.display_path();
                let fast_candidates = collect_jump_file_fast_candidates(self);
                let job_spec =
                    crate::job::JobSpec::new(crate::job::JobKind::CollectJumpCandidates {
                        root: root.clone(),
                        include_files: true,
                        max_results: self.config.jump_nav.jump_file_max_results,
                        max_depth: self.config.jump_nav.jump_file_max_depth,
                    });
                let job_id = job_spec.id;
                // Which fast candidates are directories, straight from the pane's own
                // entries. The Enter handler reads this instead of stat-ing the target
                // on the input thread (Phase 7.21-B); the collector job adds its own.
                let fast_dirs: std::collections::HashSet<String> = self
                    .active_pane()
                    .entries
                    .iter()
                    .filter(|e| e.is_dir && e.name != "..")
                    .map(|e| e.location.display_path())
                    .collect();
                let mut dialog = crate::dialog::Dialog::jump_to_file(
                    root,
                    fast_candidates,
                    self.config.jump_nav.jump_file_max_depth,
                );
                if let crate::dialog::DialogContent::JumpToFile(crate::dialog::JumpToFileDialog {
                    loading_job_id,
                    dir_paths,
                    base_dir_paths,
                    ..
                }) = &mut dialog.content
                {
                    *loading_job_id = Some(job_id);
                    *base_dir_paths = fast_dirs.clone();
                    *dir_paths = fast_dirs;
                }
                self.dialogs.push(dialog);
                Some(StateUpdateResult::with_job(job_spec))
            }
            Transition::ChangeJumpDepth { deeper } => {
                let walk = self
                    .dialogs
                    .current_mut()
                    .and_then(|dialog| dialog.step_jump_depth(*deeper));
                let Some(walk) = walk else {
                    return Some(StateUpdateResult::none());
                };
                let nav = &self.config.jump_nav;
                let configured_cap = if walk.include_files {
                    nav.jump_file_max_results
                } else {
                    nav.jump_path_max_results
                };
                let job_spec =
                    crate::job::JobSpec::new(crate::job::JobKind::CollectJumpCandidates {
                        root: walk.root,
                        include_files: walk.include_files,
                        max_results: walk.depth.result_cap(configured_cap),
                        max_depth: walk.depth.depth,
                    });
                if let Some(dialog) = self.dialogs.current_mut() {
                    dialog.set_jump_loading_job(job_spec.id);
                }
                let mut result = StateUpdateResult::with_job(job_spec);
                result.ui_changed = true;
                if let Some(previous) = walk.previous_job_id {
                    if self.jobs.request_cancel(previous) {
                        result.jobs_to_cancel.push(previous);
                    }
                }
                Some(result)
            }
            Transition::RegisterCurrentFolder { name, path } => {
                if let Some(existing) = self.registered_folders.find_by_path(path) {
                    let log = format!(
                        "[Folder] Already registered as \"{}\" → {}",
                        existing.name, path
                    );
                    let mut result = StateUpdateResult::with_ui_change();
                    result.task_panel_logs.push(log);
                    return Some(result);
                }
                let folder = crate::dialog::RegisteredFolder::new(name.clone(), path.clone());
                self.registered_folders.add(folder);

                self.save_registered_folders();

                let log = format!("[Folder] Registered \"{}\" → {}", name, path);
                let mut result = StateUpdateResult::with_ui_change();
                result.task_panel_logs.push(log);
                Some(result)
            }
            Transition::NavigateToRegisteredFolder { folder_index } => {
                if let Some(folder) = self.registered_folders.folders.get(*folder_index) {
                    let expanded_path = self.registered_folders.expand_path(folder);
                    let location = crate::model::Location::Local(expanded_path);

                    self.dialogs.pop();
                    return Some(update_state(
                        self,
                        Transition::ChangeLocation {
                            pane: self.ui.active_pane,
                            location,
                        },
                    ));
                }
                Some(StateUpdateResult::none())
            }
            Transition::MoveToRegisteredFolder { folder_index } => {
                if let Some(folder) = self.registered_folders.folders.get(*folder_index) {
                    let expanded_path = self.registered_folders.expand_path(folder);
                    let dest = crate::model::Location::Local(expanded_path);

                    let sources: Vec<_> = {
                        let pane = self.active_pane();
                        if pane.marking.count() > 0 {
                            pane.entries
                                .iter()
                                .filter(|e| pane.marking.is_marked(&e.location))
                                .map(|e| e.location.clone())
                                .collect()
                        } else {
                            vec![]
                        }
                    };

                    if !sources.is_empty() {
                        let job_spec =
                            crate::job::JobSpec::new(crate::job::JobKind::Move { sources, dest });
                        self.dialogs.pop();
                        return Some(StateUpdateResult::with_job(job_spec));
                    }
                }
                Some(StateUpdateResult::none())
            }
            Transition::EditConfigFile => {
                let config_manager = crate::config::ConfigManager::new();
                let config_path = config_manager.config_path().to_string_lossy().to_string();
                let job_spec = JobSpec::new(Self::editor_job(&self.config, config_path, true));
                Some(StateUpdateResult::with_job(job_spec))
            }
            Transition::OpenWithEditor { path } => {
                let kind = Self::editor_job(&self.config, path.clone(), false);
                // A terminal editor takes over the screen, so the panel line
                // would never be seen; only the GUI launch gets feedback.
                let gui = matches!(kind, crate::job::JobKind::SpawnProcess { .. });
                let job_spec = JobSpec::new(kind);
                Some(Self::with_launch_feedback(
                    job_spec,
                    gui.then(|| Self::launch_line(path, "launching in editor…")),
                ))
            }
            Transition::OpenWithSystem { path } => {
                let job_spec = JobSpec::new(Self::system_open_job(path.clone()));
                Some(Self::with_launch_feedback(
                    job_spec,
                    Some(Self::launch_line(path, "launching with default app…")),
                ))
            }
            _ => None,
        }
    }
}

impl AppState {
    /// True iff `report_id` is the live Undo *or* Redo target — the top of
    /// `undo_stack` or `redo_stack`. See `AppState::undo_stack`'s doc
    /// comment for why this, not "is it the newest entry in
    /// `operation_reports`", is what actually gates Undo/Redo.
    pub(crate) fn is_undo_redo_target(&self, report_id: u64) -> bool {
        self.undo_stack.last() == Some(&report_id) || self.redo_stack.last() == Some(&report_id)
    }

    /// The canonical, browsable Undo/Redo history for the Operation Report
    /// dialog's sidebar: one entry per *original* action, newest first —
    /// deliberately not the raw flat `operation_reports` audit log, which
    /// would list a just-undone report *and* the fresh "undo of it" record
    /// as two separate rows (confusing: the just-undone one reads as if
    /// it's still undo-able, when it isn't — its own undo record is what
    /// you'd redo instead). `redo_stack` (newest-undone first, by
    /// construction — see `undo_stack`'s doc comment) supplies the top
    /// portion; `undo_stack` reversed (newest-applied first) supplies the
    /// rest, so the two portions splice into one seamless
    /// newest-to-oldest list with no special-casing at the boundary.
    ///
    /// Falls back to the single latest audit-log entry (view-only) when
    /// nothing is currently undoable/redoable but something has been
    /// recorded (e.g. only a permanent Delete has ever happened), or an
    /// empty vec when nothing has been recorded at all.
    pub(crate) fn operation_history_slots(&self) -> Vec<crate::model::OperationReport> {
        if self.undo_stack.is_empty() && self.redo_stack.is_empty() {
            return self.operation_reports.back().cloned().into_iter().collect();
        }
        self.redo_stack
            .iter()
            .chain(self.undo_stack.iter().rev())
            .filter_map(|id| self.operation_reports.iter().find(|r| r.id == *id))
            .cloned()
            .collect()
    }

    /// Build the Operation Report dialog reflecting the current stack
    /// state — used both for the initial `Alt+o` open and to refresh an
    /// already-open dialog after an Undo/Redo completes (see
    /// `Transition::CompleteJob`'s `ExecuteReversal` handling), so
    /// continual Undo/Redo always lands on the right next target.
    ///
    /// Focuses the live Undo target (`undo_stack.last()`) if any, else the
    /// live Redo target (`redo_stack.last()`) — both sit right at
    /// `operation_history_slots()`'s boundary, so no searching is needed,
    /// just clamping for the defensive case where a stack-top id was
    /// evicted from `operation_reports` (the `history_size` cap) and so
    /// is missing from the slots list.
    pub(crate) fn operation_report_dialog_for_current_state(&self) -> crate::dialog::Dialog {
        let slots = self.operation_history_slots();
        let Some(last_index) = slots.len().checked_sub(1) else {
            // No operations recorded yet — open the dialog anyway, showing
            // its own empty state, instead of a task-panel log message.
            // `Alt+o` should do exactly one thing: open the Operation
            // Report dialog.
            return crate::dialog::Dialog::operation_report_empty();
        };
        let cursor = if !self.undo_stack.is_empty() {
            self.redo_stack.len()
        } else {
            self.redo_stack.len().saturating_sub(1)
        }
        .min(last_index);
        let actionable: Vec<bool> = slots
            .iter()
            .map(|r| self.is_undo_redo_target(r.id))
            .collect();
        crate::dialog::Dialog::operation_report_view_at(slots, actionable, cursor)
    }
}

// 7.25: left/right pane split.
impl AppState {
    /// Terminal width as the renderer sees it (`Frame::area().width`).
    fn terminal_columns(&self) -> u16 {
        u16::try_from(self.ui.layout.pane_width).unwrap_or(u16::MAX)
    }

    /// Move the divider `delta` columns from where it is *drawn* now, and store the
    /// result against the current terminal width. Starting from the drawn width (not
    /// the stored one) means a key press on a narrow terminal never changes the value
    /// without visibly moving the divider.
    fn shift_pane_split(&mut self, delta: i32) -> StateUpdateResult {
        use crate::model::{split_columns, PaneSplit, MIN_PANE_COLUMNS};
        let total = self.terminal_columns();
        if total < 2 * MIN_PANE_COLUMNS {
            return StateUpdateResult::none();
        }
        let (current, _) = split_columns(total, self.current_tab().left_pane_width);
        let target = (i32::from(current) + delta).clamp(
            i32::from(MIN_PANE_COLUMNS),
            i32::from(total - MIN_PANE_COLUMNS),
        );
        let Ok(target) = u16::try_from(target) else {
            return StateUpdateResult::none();
        };
        if target == current {
            return StateUpdateResult::none();
        }
        self.current_tab_mut().left_pane_width = Some(PaneSplit {
            left: target,
            at_total: total,
        });
        StateUpdateResult::with_ui_change()
    }

    /// Columns of file text the open text viewer shows right now (7.25 §3.4): its
    /// frame (the whole terminal, or its side of the split in SideBySide) minus the
    /// border and the line-number prefix. Computed on demand for the search jump.
    pub(crate) fn viewer_text_width(&self) -> usize {
        use crate::model::{split_columns, viewer_text_columns, ActivePane, ViewerLayout};
        let total = self.terminal_columns();
        let frame = match self.ui.layout.viewer_layout {
            ViewerLayout::FullScreen => total,
            ViewerLayout::SideBySide => {
                let (left, right) = split_columns(total, self.current_tab().left_pane_width);
                // The viewer sits opposite the anchored file pane.
                match self.ui.layout.viewer_anchor_pane {
                    ActivePane::Left => right,
                    ActivePane::Right => left,
                }
            }
        };
        let lines = self.viewer.as_ref().map_or(0, |v| v.line_count());
        viewer_text_columns(usize::from(frame).saturating_sub(2), lines)
    }
}
