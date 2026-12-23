//! Tests for 8.12 T5 — jump dialog search depth and candidates.

use std::path::PathBuf;

use crate::dialog::{DialogContent, JumpDepth, JumpToFileDialog, JumpToPathDialog};
use crate::job::{JobId, JobKind, JobSpec, OpResult, SuccessData};
use crate::model::{ActivePane, Location};
use crate::state::{update_state, AppState, StateUpdateResult, Transition};
use crate::test_utils::{current_dialog, test_state, FileEntryBuilder};

fn path_dialog(state: &AppState) -> &JumpToPathDialog {
    match &current_dialog(state).content {
        DialogContent::JumpToPath(d) => d,
        other => panic!("expected JumpToPath, got {other:?}"),
    }
}

fn path_dialog_mut(state: &mut AppState) -> &mut JumpToPathDialog {
    match &mut state.dialogs.current_mut().expect("a dialog").content {
        DialogContent::JumpToPath(d) => d,
        other => panic!("expected JumpToPath, got {other:?}"),
    }
}

fn file_dialog(state: &AppState) -> &JumpToFileDialog {
    match &current_dialog(state).content {
        DialogContent::JumpToFile(d) => d,
        other => panic!("expected JumpToFile, got {other:?}"),
    }
}

/// Open a dialog and register its collector as running, as the app loop would.
fn open(state: &mut AppState, transition: Transition) -> JobSpec {
    let mut result = update_state(state, transition);
    let spec = result.jobs_to_start.remove(0);
    state.jobs.start_job(spec.clone());
    spec
}

fn change(state: &mut AppState, deeper: bool) -> StateUpdateResult {
    update_state(state, Transition::ChangeJumpDepth { deeper })
}

fn collect_params(spec: &JobSpec) -> (usize, usize) {
    match &spec.kind {
        JobKind::CollectJumpCandidates {
            max_results,
            max_depth,
            ..
        } => (*max_results, *max_depth),
        other => panic!("expected CollectJumpCandidates, got {other:?}"),
    }
}

fn complete(state: &mut AppState, job_id: JobId, found: &[(&str, bool)]) {
    let found = found.iter().map(|(p, d)| (p.to_string(), *d)).collect();
    update_state(
        state,
        Transition::CompleteJob {
            job_id,
            result: OpResult::Success(SuccessData::JumpCandidates(found)),
        },
    );
}

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}

/// A state whose active pane lists one subdirectory, `/base`.
fn state_with_base() -> AppState {
    let mut state = test_state();
    state.active_pane_mut().entries = vec![FileEntryBuilder::new("base")
        .dir(true)
        .path("/base")
        .build()];
    state.current_tab_mut().history = Default::default();
    let loc = Location::Local(PathBuf::from("/base"));
    state.current_tab_mut().left_pane.current_location = loc.clone();
    state.current_tab_mut().right_pane.current_location = loc;
    state
}

#[test]
fn title_shows_the_configured_depth() {
    let mut state = test_state();
    open(&mut state, Transition::ShowJumpToPathDialog);
    assert_eq!(current_dialog(&state).title, "Jump to Directory [depth 3]");
    state.dialogs.pop();
    open(&mut state, Transition::ShowJumpToFileDialog);
    assert_eq!(current_dialog(&state).title, "Jump to File [depth 4]");
}

#[test]
fn deeper_cancels_the_running_walk_and_starts_a_larger_one() {
    let mut state = test_state();
    let first = open(&mut state, Transition::ShowJumpToPathDialog);

    let mut result = change(&mut state, true);

    assert!(first.cancel_token.is_cancelled());
    assert!(result.ui_changed);
    let second = result.jobs_to_start.remove(0);
    assert_eq!(collect_params(&second), (1000, 4));
    assert_eq!(path_dialog(&state).loading_job_id, Some(second.id));
    assert_eq!(current_dialog(&state).title, "Jump to Directory [depth 4]");

    state.jobs.start_job(second.clone());
    let mut result = change(&mut state, false);
    assert!(second.cancel_token.is_cancelled());
    assert_eq!(collect_params(&result.jobs_to_start.remove(0)), (500, 3));
    assert_eq!(current_dialog(&state).title, "Jump to Directory [depth 3]");
}

#[test]
fn file_dialog_walks_files_at_the_new_depth() {
    let mut state = test_state();
    open(&mut state, Transition::ShowJumpToFileDialog);

    let mut result = change(&mut state, true);

    let spec = result.jobs_to_start.remove(0);
    assert_eq!(collect_params(&spec), (2000, 5));
    assert!(matches!(
        spec.kind,
        JobKind::CollectJumpCandidates {
            include_files: true,
            ..
        }
    ));
    assert_eq!(file_dialog(&state).loading_job_id, Some(spec.id));
    assert_eq!(current_dialog(&state).title, "Jump to File [depth 5]");
}

#[test]
fn nothing_starts_at_either_end() {
    let mut state = test_state();
    let first = open(&mut state, Transition::ShowJumpToPathDialog);
    assert!(change(&mut state, false).jobs_to_start.is_empty());
    assert!(!first.cancel_token.is_cancelled());

    for expected in 4..=8 {
        let result = change(&mut state, true);
        assert_eq!(collect_params(&result.jobs_to_start[0]).1, expected);
    }
    assert!(change(&mut state, true).jobs_to_start.is_empty());
    assert_eq!(path_dialog(&state).depth.depth, 8);
}

#[test]
fn a_configured_depth_of_eight_or_more_is_fixed() {
    let mut state = test_state();
    state.config.jump_nav.jump_path_max_depth = 10;
    open(&mut state, Transition::ShowJumpToPathDialog);
    assert!(change(&mut state, true).jobs_to_start.is_empty());
    assert!(change(&mut state, false).jobs_to_start.is_empty());
    assert_eq!(current_dialog(&state).title, "Jump to Directory [depth 10]");
}

#[test]
fn result_cap_doubles_per_level_up_to_32_times() {
    let mut depth = JumpDepth::new(1);
    let mut caps = vec![depth.result_cap(10)];
    while depth.step(true) {
        caps.push(depth.result_cap(10));
    }
    assert_eq!(caps, [10, 20, 40, 80, 160, 320, 320, 320]);
    assert_eq!(depth.result_cap(usize::MAX), usize::MAX);
}

#[test]
fn a_superseded_walk_is_ignored() {
    let mut state = state_with_base();
    let first = open(&mut state, Transition::ShowJumpToPathDialog);
    let mut result = change(&mut state, true);
    let second = result.jobs_to_start.remove(0);

    complete(&mut state, first.id, &[("/stale", true)]);

    let dialog = path_dialog(&state);
    assert_eq!(dialog.candidates, strings(&["/base"]));
    assert_eq!(dialog.loading_job_id, Some(second.id));
}

#[test]
fn completion_replaces_the_previous_walk_and_keeps_the_base() {
    let mut state = state_with_base();
    let first = open(&mut state, Transition::ShowJumpToPathDialog);
    complete(&mut state, first.id, &[("/base", true), ("/base/x", true)]);
    let deeper = change(&mut state, true).jobs_to_start.remove(0);
    state.jobs.start_job(deeper.clone());
    complete(
        &mut state,
        deeper.id,
        &[("/base/x", true), ("/base/x/y", true)],
    );
    assert_eq!(
        path_dialog(&state).candidates,
        strings(&["/base", "/base/x", "/base/x/y"])
    );

    let shallower = change(&mut state, false).jobs_to_start.remove(0);
    state.jobs.start_job(shallower.clone());
    // The previous results stay on screen while the new walk runs.
    assert_eq!(path_dialog(&state).suggestions.len(), 3);
    complete(&mut state, shallower.id, &[("/base/x", true)]);

    let dialog = path_dialog(&state);
    assert_eq!(dialog.candidates, strings(&["/base", "/base/x"]));
    assert_eq!(dialog.suggestions, dialog.candidates);
    assert_eq!(dialog.loading_job_id, None);
}

#[test]
fn file_completion_replaces_directory_flags_too() {
    let mut state = state_with_base();
    let first = open(&mut state, Transition::ShowJumpToFileDialog);
    complete(&mut state, first.id, &[("/base/old", true)]);
    let second = change(&mut state, true).jobs_to_start.remove(0);
    state.jobs.start_job(second.clone());
    complete(
        &mut state,
        second.id,
        &[("/base/new", true), ("/base/f", false)],
    );

    let dialog = file_dialog(&state);
    assert_eq!(
        dialog.candidates,
        strings(&["/base", "/base/new", "/base/f"])
    );
    let expected: std::collections::HashSet<String> =
        strings(&["/base", "/base/new"]).into_iter().collect();
    assert_eq!(dialog.dir_paths, expected);
}

#[test]
fn completion_keeps_the_selected_path_or_clamps() {
    let mut state = state_with_base();
    let first = open(&mut state, Transition::ShowJumpToPathDialog);
    complete(
        &mut state,
        first.id,
        &[("/base/a", true), ("/base/b", true)],
    );
    path_dialog_mut(&mut state).selected_index = 2; // "/base/b"

    let second = change(&mut state, true).jobs_to_start.remove(0);
    state.jobs.start_job(second.clone());
    complete(
        &mut state,
        second.id,
        &[("/base/b", true), ("/base/a", true)],
    );
    assert_eq!(path_dialog(&state).selected_index, 1);

    let third = change(&mut state, false).jobs_to_start.remove(0);
    state.jobs.start_job(third.clone());
    complete(&mut state, third.id, &[]);
    assert_eq!(path_dialog(&state).selected_index, 0);
}

/// The walk's completion must narrow the list the way typing does (migemo included).
#[test]
fn completion_filters_with_the_search_model() {
    let mut state = state_with_base();
    state.search.case_sensitive = true;
    let spec = open(&mut state, Transition::ShowJumpToPathDialog);
    path_dialog_mut(&mut state).query = "Doc".to_string();

    complete(
        &mut state,
        spec.id,
        &[("/base/Doc", true), ("/base/doc", true)],
    );

    let dialog = path_dialog(&state);
    assert_eq!(
        dialog.suggestions,
        state.search.filter_paths(&dialog.candidates, "Doc")
    );
    assert_eq!(dialog.suggestions, strings(&["/base/Doc"]));
}

#[test]
fn a_cancelled_or_failed_walk_ends_the_loading_state() {
    for result in [
        Some(OpResult::Failed("boom".to_string())),
        Some(OpResult::Cancelled),
        None,
    ] {
        let mut state = state_with_base();
        let spec = open(&mut state, Transition::ShowJumpToPathDialog);
        let transition = match result {
            Some(result) => Transition::CompleteJob {
                job_id: spec.id,
                result,
            },
            None => Transition::AcknowledgeCancel { job_id: spec.id },
        };
        update_state(&mut state, transition);
        let found = state.dialogs.stack.iter().find_map(|d| match &d.content {
            DialogContent::JumpToPath(d) => Some(d),
            _ => None,
        });
        let found = found.expect("the jump dialog stays open");
        assert_eq!(found.loading_job_id, None);
        assert_eq!(found.candidates, strings(&["/base"]));
    }
}

#[test]
fn a_cancelled_old_walk_leaves_the_new_one_loading() {
    let mut state = test_state();
    let first = open(&mut state, Transition::ShowJumpToPathDialog);
    let second = change(&mut state, true).jobs_to_start.remove(0);

    update_state(
        &mut state,
        Transition::AcknowledgeCancel { job_id: first.id },
    );

    assert_eq!(path_dialog(&state).loading_job_id, Some(second.id));
}

#[test]
fn candidates_include_every_tabs_history_and_locations_newest_first() {
    let mut state = state_with_base();
    let at = |p: &str| Location::Local(PathBuf::from(p));
    let other = state.tabs.create_tab();
    {
        let tab = &mut state.tabs.tabs[other];
        tab.history = Default::default();
        tab.left_pane.current_location = at("/o/left");
        tab.right_pane.current_location = at("/o/right");
        tab.history.push(ActivePane::Left, at("/o/l1"));
        tab.history.push(ActivePane::Left, at("/c/l2")); // duplicate of the current tab
        tab.history.push(ActivePane::Right, at("/o/r1"));
    }
    state.tabs.active_index = 0;
    let listed = std::mem::take(&mut state.active_pane_mut().entries);
    state.ui.active_pane = ActivePane::Right;
    state.active_pane_mut().entries = listed;
    {
        let tab = state.current_tab_mut();
        tab.left_pane.current_location = at("/c/left");
        tab.right_pane.current_location = at("/c/right");
        tab.history.push(ActivePane::Left, at("/c/l1"));
        tab.history.push(ActivePane::Left, at("/c/l2"));
        tab.history.push(ActivePane::Right, at("/c/r1"));
        tab.history.push(ActivePane::Right, at("/c/right"));
    }

    open(&mut state, Transition::ShowJumpToPathDialog);

    let expected: Vec<String> = [
        "/base", // current pane subdirectory
        "/c/right", "/c/left", "/c/r1", "/c/l2", "/c/l1", // current tab
        "/o/right", "/o/left", "/o/r1", "/o/l1", // other tab
    ]
    .iter()
    .map(|p| at(p).display_path())
    .collect();
    let mut got = path_dialog(&state).candidates.clone();
    got.retain(|c| {
        !state
            .registered_folders
            .folders
            .iter()
            .any(|f| c.contains(&f.path))
    });
    assert_eq!(got, expected);
}
