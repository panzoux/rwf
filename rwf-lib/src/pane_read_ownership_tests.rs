//! 8.12 T4: which read a pane is waiting for.
//!
//! A read of a slow directory keeps running after the user leaves it. Entering the
//! directory again must wait for that read instead of starting another, and a read
//! the pane no longer waits for must not change the pane — neither by listing into
//! it nor, when it fails, by moving it somewhere else.

#[cfg(test)]
mod tests {
    use crate::job::{JobKind, JobOrigin, JobSpec, OpResult, SuccessData};
    use crate::model::{ActivePane, FileEntry, Location, PaneModel};
    use crate::state::{update_state, AppState, HistoryDirection, StateUpdateResult, Transition};
    use crate::test_utils::{entries, test_state};
    use std::path::PathBuf;

    fn loc(path: &str) -> Location {
        Location::Local(PathBuf::from(path))
    }

    fn pane(state: &AppState, tab: usize, side: ActivePane) -> &PaneModel {
        match side {
            ActivePane::Left => &state.tabs.tabs[tab].left_pane,
            ActivePane::Right => &state.tabs.tabs[tab].right_pane,
        }
    }

    fn left(state: &AppState) -> &PaneModel {
        pane(state, 0, ActivePane::Left)
    }

    fn names(pane: &PaneModel) -> Vec<&str> {
        pane.entries.iter().map(|e| e.name.as_str()).collect()
    }

    /// What `App::submit_job` does for every job bound for the pool.
    fn submit(state: &mut AppState, update: &StateUpdateResult) {
        for spec in &update.jobs_to_start {
            state.track_directory_read(spec);
            state.jobs.start_job(spec.clone());
        }
    }

    fn apply(state: &mut AppState, transition: Transition) -> StateUpdateResult {
        let update = update_state(state, transition);
        submit(state, &update);
        update
    }

    fn go(state: &mut AppState, side: ActivePane, path: &str) -> StateUpdateResult {
        apply(
            state,
            Transition::ChangeLocation {
                pane: side,
                location: loc(path),
            },
        )
    }

    fn only_job(update: &StateUpdateResult) -> JobSpec {
        assert_eq!(update.jobs_to_start.len(), 1, "one job expected");
        update.jobs_to_start[0].clone()
    }

    fn complete(state: &mut AppState, spec: &JobSpec, result: OpResult) -> StateUpdateResult {
        apply(
            state,
            Transition::CompleteJob {
                job_id: spec.id,
                result,
            },
        )
    }

    fn listing(names: &[&str]) -> OpResult {
        OpResult::Success(SuccessData::DirectoryRead(entries(names)))
    }

    fn timed_out() -> OpResult {
        OpResult::Failed("timed out: no response for 30 s".to_string())
    }

    fn cache(state: &mut AppState, path: &str, names: &[&str]) {
        let listed: Vec<FileEntry> = entries(names);
        state.cache.insert(loc(path), listed);
    }

    /// A state whose left pane is loading `/data/slow`, with `/data` cached.
    fn reading_slow() -> (AppState, JobSpec) {
        let mut state = test_state();
        cache(&mut state, "/data", &["slow"]);
        let read = only_job(&go(&mut state, ActivePane::Left, "/data/slow"));
        (state, read)
    }

    #[test]
    fn leaving_a_directory_forgets_the_name_the_cursor_was_to_land_on() {
        let mut state = test_state();
        state.current_tab_mut().left_pane.pending_cursor_name = Some("new".to_string());

        go(&mut state, ActivePane::Left, "/data/slow");

        assert_eq!(left(&state).pending_cursor_name, None);
    }

    #[test]
    fn re_entering_a_directory_waits_for_the_read_already_running() {
        let (mut state, read) = reading_slow();
        go(&mut state, ActivePane::Left, "/data");

        let update = go(&mut state, ActivePane::Left, "/data/slow");

        assert!(update.jobs_to_start.is_empty(), "no second read");
        assert!(update.ui_changed);
        assert!(left(&state).is_loading);
        assert_eq!(left(&state).active_job_id, Some(read.id));

        complete(&mut state, &read, listing(&["a", "b"]));

        assert!(!left(&state).is_loading);
        assert_eq!(left(&state).active_job_id, None);
        assert_eq!(names(left(&state)), ["a", "b"]);
    }

    #[test]
    fn history_navigation_waits_for_the_read_already_running() {
        let (mut state, read) = reading_slow();
        go(&mut state, ActivePane::Left, "/data");
        cache(&mut state, "/more", &["m"]);
        go(&mut state, ActivePane::Left, "/more");

        // History holds the places left behind, so one step back is `/data/slow`.
        let update = apply(
            &mut state,
            Transition::NavigateHistory {
                pane: ActivePane::Left,
                direction: HistoryDirection::Back,
            },
        );

        assert_eq!(left(&state).current_location, loc("/data/slow"));
        assert!(update.jobs_to_start.is_empty(), "no second read");
        assert_eq!(left(&state).active_job_id, Some(read.id));
    }

    #[test]
    fn the_other_pane_gets_its_own_read() {
        let (mut state, read) = reading_slow();

        let other = only_job(&go(&mut state, ActivePane::Right, "/data/slow"));

        assert_ne!(other.id, read.id);
        assert_eq!(
            pane(&state, 0, ActivePane::Right).active_job_id,
            Some(other.id)
        );
    }

    #[test]
    fn another_tab_gets_its_own_read() {
        let (mut state, read) = reading_slow();
        let index = state.tabs.create_tab();
        state.tabs.active_index = index;

        let other = only_job(&go(&mut state, ActivePane::Left, "/data/slow"));

        assert_ne!(other.id, read.id);
    }

    #[test]
    fn a_read_being_cancelled_is_not_reused() {
        let (mut state, read) = reading_slow();
        go(&mut state, ActivePane::Left, "/data");
        state.jobs.request_cancel(read.id);

        let again = only_job(&go(&mut state, ActivePane::Left, "/data/slow"));

        assert_ne!(again.id, read.id);
        assert_eq!(left(&state).active_job_id, Some(again.id));
    }

    #[test]
    fn a_poll_read_is_not_reused() {
        let mut state = test_state();
        let tab_id = state.tabs.tabs[0].id;
        let poll = JobSpec::new(JobKind::ReadDirectory {
            location: loc("/data/slow"),
        })
        .with_requesting_pane(tab_id, ActivePane::Left)
        .with_origin(JobOrigin::Poll);
        state.jobs.start_job(poll.clone());

        let read = only_job(&go(&mut state, ActivePane::Left, "/data/slow"));

        assert_ne!(read.id, poll.id);
    }

    #[test]
    fn a_finished_read_is_not_reused() {
        let (mut state, read) = reading_slow();
        complete(&mut state, &read, listing(&["a"]));
        go(&mut state, ActivePane::Left, "/data");
        state.cache.invalidate(&loc("/data/slow"));

        let again = only_job(&go(&mut state, ActivePane::Left, "/data/slow"));

        assert_ne!(again.id, read.id);
    }

    #[test]
    fn refresh_during_a_loading_read_waits_for_it() {
        let (mut state, read) = reading_slow();

        let update = apply(
            &mut state,
            Transition::Refresh {
                pane: ActivePane::Left,
            },
        );

        assert!(update.jobs_to_start.is_empty());
        assert_eq!(left(&state).active_job_id, Some(read.id));
    }

    #[test]
    fn refresh_of_a_loaded_pane_reads_again_even_with_a_read_in_flight() {
        let mut state = test_state();
        let tab_id = state.tabs.tabs[0].id;
        let location = left(&state).current_location.clone();
        // The kind of read `app.rs` starts after a file operation: no loading flag.
        let earlier = JobSpec::new(JobKind::ReadDirectory { location })
            .with_requesting_pane(tab_id, ActivePane::Left)
            .with_origin(JobOrigin::Refresh);
        state.jobs.start_job(earlier.clone());
        state.tabs.tabs[0].left_pane.active_job_id = Some(earlier.id);

        let fresh = only_job(&apply(
            &mut state,
            Transition::Refresh {
                pane: ActivePane::Left,
            },
        ));

        assert_ne!(fresh.id, earlier.id);
    }

    #[test]
    fn a_read_left_behind_does_not_list_into_a_cached_directory() {
        let (mut state, read) = reading_slow();
        go(&mut state, ActivePane::Left, "/data");
        assert_eq!(left(&state).active_job_id, None);

        complete(&mut state, &read, listing(&["a", "b"]));

        assert_eq!(left(&state).current_location, loc("/data"));
        assert_eq!(names(left(&state)), ["slow"]);
        assert!(
            state.cache.get(&loc("/data/slow")).is_some(),
            "still cached"
        );
    }

    #[test]
    fn a_cached_history_step_disowns_the_read() {
        let mut state = test_state();
        cache(&mut state, "/data", &["slow"]);
        go(&mut state, ActivePane::Left, "/data");
        go(&mut state, ActivePane::Left, "/data/slow");
        go(&mut state, ActivePane::Left, "/data/third");

        apply(
            &mut state,
            Transition::NavigateHistory {
                pane: ActivePane::Left,
                direction: HistoryDirection::Back,
            },
        );

        assert_eq!(left(&state).current_location, loc("/data"));
        assert_eq!(left(&state).active_job_id, None);
    }

    #[test]
    fn syncing_to_a_cached_directory_disowns_the_read() {
        let (mut state, _read) = reading_slow();
        cache(&mut state, "/other", &["x"]);
        go(&mut state, ActivePane::Right, "/other");
        state.ui.active_pane = ActivePane::Right;

        apply(&mut state, Transition::SyncPanes);

        assert_eq!(left(&state).current_location, loc("/other"));
        assert_eq!(left(&state).active_job_id, None);
        assert!(!left(&state).is_loading);
    }

    #[test]
    fn swapping_panes_does_not_leave_a_pane_loading() {
        let (mut state, read) = reading_slow();
        cache(&mut state, "/other", &["x"]);
        go(&mut state, ActivePane::Right, "/other");

        apply(&mut state, Transition::SwapPanes);
        complete(&mut state, &read, listing(&["a"]));

        assert_eq!(names(left(&state)), ["x"]);
        assert!(!left(&state).is_loading);
        assert_eq!(left(&state).active_job_id, None);
    }

    #[test]
    fn a_superseded_read_that_fails_is_ignored() {
        let (mut state, read) = reading_slow();
        let newer = only_job(&go(&mut state, ActivePane::Left, "/data/other"));

        let update = complete(&mut state, &read, timed_out());

        assert!(update.jobs_to_start.is_empty(), "no fallback search");
        assert!(state.pending_read_failures.is_empty());
        assert!(state.dialogs.is_empty());
        assert!(left(&state).is_loading, "the newer read is still running");
        assert_eq!(left(&state).active_job_id, Some(newer.id));
    }

    #[test]
    fn a_read_left_for_a_cached_directory_that_fails_is_ignored() {
        let (mut state, read) = reading_slow();
        go(&mut state, ActivePane::Left, "/data");

        let update = complete(&mut state, &read, timed_out());

        assert!(update.jobs_to_start.is_empty());
        assert!(state.dialogs.is_empty());
    }

    /// The fallback search a failed read of `/data/slow` asks for.
    fn failed_slow_read() -> (AppState, JobSpec) {
        let (mut state, read) = reading_slow();
        let update = complete(&mut state, &read, timed_out());
        let fallback = only_job(&update);
        assert!(matches!(fallback.kind, JobKind::ResolveFallbackPath { .. }));
        (state, fallback)
    }

    fn found(path: &str) -> OpResult {
        OpResult::Success(SuccessData::FallbackPath(Some(loc(path))))
    }

    #[test]
    fn a_fallback_moves_the_pane_of_the_tab_that_asked() {
        let (mut state, fallback) = failed_slow_read();
        let index = state.tabs.create_tab();
        state.tabs.active_index = index;
        let active_before = pane(&state, index, ActivePane::Left)
            .current_location
            .clone();

        complete(&mut state, &fallback, found("/data"));

        assert_eq!(left(&state).current_location, loc("/data"));
        assert_eq!(names(left(&state)), ["slow"]);
        assert_eq!(state.tabs.active_index, index);
        assert_eq!(
            pane(&state, index, ActivePane::Left).current_location,
            active_before,
            "the active tab stays where it was"
        );
    }

    #[test]
    fn a_fallback_that_needs_a_read_hands_it_to_the_pane_that_asked() {
        let (mut state, fallback) = failed_slow_read();
        let tab_id = state.tabs.tabs[0].id;
        state.tabs.active_index = state.tabs.create_tab();

        let update = complete(&mut state, &fallback, found("/uncached"));

        let read = only_job(&update);
        assert_eq!(read.requesting_pane, Some((tab_id, ActivePane::Left)));
        assert_eq!(left(&state).active_job_id, Some(read.id));
        assert!(left(&state).is_loading);
    }

    #[test]
    fn a_fallback_arriving_after_the_user_moved_on_does_nothing() {
        for result in [
            found("/data"),
            OpResult::Success(SuccessData::FallbackPath(None)),
        ] {
            let (mut state, fallback) = failed_slow_read();
            go(&mut state, ActivePane::Left, "/elsewhere");

            let update = complete(&mut state, &fallback, result);

            assert_eq!(left(&state).current_location, loc("/elsewhere"));
            assert!(update.jobs_to_start.is_empty());
            assert!(update.task_panel_logs.iter().all(|l| !l.contains("opened")));
            assert!(state.dialogs.is_empty());
            assert!(state.pending_read_failures.is_empty());
        }
    }

    #[test]
    fn a_fallback_leaves_a_pane_that_is_reading_again() {
        let (mut state, fallback) = failed_slow_read();
        apply(
            &mut state,
            Transition::Refresh {
                pane: ActivePane::Left,
            },
        );

        complete(&mut state, &fallback, found("/data"));

        assert_eq!(left(&state).current_location, loc("/data/slow"));
    }
}
