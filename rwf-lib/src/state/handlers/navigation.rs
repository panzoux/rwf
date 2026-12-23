use crate::job::{JobKind, JobOrigin, JobSpec};
use crate::model::{ActivePane, Location};
use crate::state::{AppState, HistoryDirection, StateUpdateResult, Transition};
use tracing::debug;

impl AppState {
    pub(crate) fn handle_navigation_transition(
        &mut self,
        transition: &Transition,
    ) -> Option<StateUpdateResult> {
        match transition {
            Transition::SwitchPane => {
                let old_pane = self.ui.active_pane;
                self.ui.active_pane = self.ui.active_pane.opposite();
                debug!(
                    "SwitchPane transition: {:?} -> {:?}",
                    old_pane, self.ui.active_pane
                );
                Some(StateUpdateResult::with_ui_change())
            }
            Transition::CursorMove { pane, delta } => {
                let visible_height = self.ui.layout.pane_height;
                let scroll_margin = self.config.ui.scroll_offset;

                let tab = self.current_tab_mut();
                let pane_model = match pane {
                    crate::model::ActivePane::Left => &mut tab.left_pane,
                    crate::model::ActivePane::Right => &mut tab.right_pane,
                };

                if !pane_model.entries.is_empty() {
                    let new_cursor = (pane_model.cursor as isize + *delta)
                        .max(0)
                        .min(pane_model.entries.len() as isize - 1)
                        as usize;
                    pane_model.cursor = new_cursor;
                    pane_model.update_scroll(visible_height, scroll_margin);
                }
                Some(StateUpdateResult::with_ui_change())
            }
            Transition::CursorJump { pane, position } => {
                let visible_height = self.ui.layout.pane_height;
                let scroll_margin = self.config.ui.scroll_offset;

                let tab = self.current_tab_mut();
                let pane_model = match pane {
                    crate::model::ActivePane::Left => &mut tab.left_pane,
                    crate::model::ActivePane::Right => &mut tab.right_pane,
                };

                if !pane_model.entries.is_empty() {
                    pane_model.cursor = (*position).min(pane_model.entries.len().saturating_sub(1));
                    pane_model.update_scroll(visible_height, scroll_margin);
                }
                Some(StateUpdateResult::with_ui_change())
            }
            Transition::ChangeLocation { pane, location } => {
                debug!(
                    "ChangeLocation: pane = {:?}, location = {}",
                    pane,
                    location.display_path()
                );

                let tab_id = self.current_tab().id;
                Some(self.change_location_in_tab(tab_id, *pane, location))
            }

            Transition::NavigateUp { pane } => {
                let tab = self.current_tab();
                let current_location = match pane {
                    crate::model::ActivePane::Left => tab.left_pane.current_location.clone(),
                    crate::model::ActivePane::Right => tab.right_pane.current_location.clone(),
                };

                if let Some(parent) = current_location.parent() {
                    // No navigation_cache entry for `parent` means we've never left it
                    // this session (e.g. it's the app's startup directory) — restored_position
                    // will be None, so ChangeLocation's cursor defaults to 0. Fall back to
                    // selecting the child we're coming from by name, same lookup CompleteJob
                    // already does for `pending_cursor_name` (JumpToFile).
                    let had_cached_position = self.navigation_cache.restore(&parent).is_some();
                    let child_name = current_location.file_name();

                    let result = self.handle_navigation_transition(&Transition::ChangeLocation {
                        pane: *pane,
                        location: parent,
                    });

                    if !had_cached_position {
                        if let Some(name) = child_name {
                            let visible_height = self.ui.layout.pane_height;
                            let scroll_margin = self.config.ui.scroll_offset;
                            let tab_mut = self.current_tab_mut();
                            let pane_model = match pane {
                                crate::model::ActivePane::Left => &mut tab_mut.left_pane,
                                crate::model::ActivePane::Right => &mut tab_mut.right_pane,
                            };
                            if let Some(pos) =
                                pane_model.entries.iter().position(|e| e.name == name)
                            {
                                pane_model.cursor = pos;
                                pane_model.update_scroll(visible_height, scroll_margin);
                            } else {
                                pane_model.pending_cursor_name = Some(name);
                            }
                        }
                    }
                    result
                } else {
                    Some(StateUpdateResult::none())
                }
            }
            Transition::NavigateHistory { pane, direction } => {
                let location = {
                    let tab = self.current_tab_mut();
                    match direction {
                        HistoryDirection::Back => tab.history.go_back(*pane),
                        HistoryDirection::Forward => tab.history.go_forward(*pane),
                    }
                };

                if let Some(location) = location {
                    let tab_id = self.current_tab().id;
                    Some(self.show_history_location(tab_id, *pane, location))
                } else {
                    Some(StateUpdateResult::none())
                }
            }
            _ => None,
        }
    }

    /// Move one tab's pane to `location`, saving the position it leaves in that tab's
    /// history. The tab need not be the active one: a failed read moves the pane that
    /// asked for it, wherever the user is by then.
    pub(crate) fn change_location_in_tab(
        &mut self,
        tab_id: usize,
        side: ActivePane,
        location: &Location,
    ) -> StateUpdateResult {
        let cached_entries = self.cache.get(location);

        let Some(tab) = self.tabs.tabs.iter_mut().find(|t| t.id == tab_id) else {
            return StateUpdateResult::none();
        };
        let pane_model = match side {
            ActivePane::Left => &mut tab.left_pane,
            ActivePane::Right => &mut tab.right_pane,
        };
        let current_location = pane_model.current_location.clone();
        self.navigation_cache.save(
            current_location.clone(),
            pane_model.cursor,
            pane_model.scroll_offset,
        );
        let (cursor, scroll_offset) = self.navigation_cache.restore(location).unwrap_or((0, 0));
        tab.history.push(side, current_location);

        let pane_model = match side {
            ActivePane::Left => &mut tab.left_pane,
            ActivePane::Right => &mut tab.right_pane,
        };
        pane_model.current_location = location.clone();
        pane_model.cursor = cursor;
        pane_model.scroll_offset = scroll_offset;

        if let Some(entries) = cached_entries {
            pane_model.show_cached_listing(entries);
            if !pane_model.entries.is_empty() {
                pane_model.cursor = pane_model.cursor.min(pane_model.entries.len() - 1);
            } else {
                pane_model.cursor = 0;
                pane_model.scroll_offset = 0;
            }
            StateUpdateResult::with_ui_change()
        } else {
            // Keep the cursor/scroll_offset set above: CompleteJob clamps them via
            // update_scroll() once entries arrive, without losing the position.
            pane_model.entries.clear();
            // A name to land on was for the directory being left.
            pane_model.pending_cursor_name = None;
            self.begin_pane_read(tab_id, side, location.clone())
        }
    }

    /// Show a location taken from the pane's history, which is already positioned on it.
    pub(crate) fn show_history_location(
        &mut self,
        tab_id: usize,
        side: ActivePane,
        location: Location,
    ) -> StateUpdateResult {
        let cached_entries = self.cache.get(&location);
        let Some(tab) = self.tabs.tabs.iter_mut().find(|t| t.id == tab_id) else {
            return StateUpdateResult::none();
        };
        let pane_model = match side {
            ActivePane::Left => &mut tab.left_pane,
            ActivePane::Right => &mut tab.right_pane,
        };
        pane_model.current_location = location.clone();
        pane_model.cursor = 0;
        pane_model.scroll_offset = 0;
        if let Some(entries) = cached_entries {
            pane_model.show_cached_listing(entries);
            StateUpdateResult::with_ui_change()
        } else {
            pane_model.entries.clear();
            self.begin_pane_read(tab_id, side, location)
        }
    }

    /// Make the pane wait for a read of `location`: the one already running for this
    /// pane if there is one, otherwise a new job (8.12 T4). A slow directory would
    /// otherwise collect one stuck worker per visit.
    ///
    /// Not for the re-read after a file operation: a read that started before the
    /// operation can list what was there before it.
    pub(crate) fn begin_pane_read(
        &mut self,
        tab_id: usize,
        side: ActivePane,
        location: Location,
    ) -> StateUpdateResult {
        let Some(tab) = self.tabs.tabs.iter_mut().find(|t| t.id == tab_id) else {
            return StateUpdateResult::none();
        };
        let pane_model = match side {
            ActivePane::Left => &mut tab.left_pane,
            ActivePane::Right => &mut tab.right_pane,
        };

        let owned = pane_model.active_job_id;
        let running = self
            .jobs
            .active
            .values()
            .filter(|job| {
                !job.cancel_requested
                    && job.spec.origin != JobOrigin::Poll
                    && job.spec.requesting_pane == Some((tab_id, side))
                    && matches!(&job.spec.kind,
                        JobKind::ReadDirectory { location: reading } if *reading == location)
            })
            .max_by_key(|job| (Some(job.spec.id) == owned, job.spec.created_at))
            .map(|job| job.spec.id);

        pane_model.is_loading = true;
        if let Some(job_id) = running {
            pane_model.active_job_id = Some(job_id);
            return StateUpdateResult::with_ui_change();
        }
        let job_spec =
            JobSpec::new(JobKind::ReadDirectory { location }).with_requesting_pane(tab_id, side);
        pane_model.active_job_id = Some(job_spec.id);
        StateUpdateResult::with_job(job_spec)
    }
}
