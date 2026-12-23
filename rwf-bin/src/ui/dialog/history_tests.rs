//! History dialog: search, tab switching and the all-tabs view (8.12 T7).

use crossterm::event::{KeyCode, KeyModifiers};
use ratatui::buffer::Buffer;
use rwf_lib::input::action_to_transitions;
use rwf_lib::job::{JobKind, JobSpec};
use rwf_lib::keybindings::Action;
use rwf_lib::model::ui::ActivePane;
use rwf_lib::model::Location;
use rwf_lib::state::update_state;
use rwf_lib::AppState;
use std::path::PathBuf;

use super::process_dialog_confirmation;
use super::search_box_tests::{
    draw, migemo_state, press, row_text, selected_row, set_filter, type_text,
};
use super::snapshot_tests::test_state;

fn loc(path: &str) -> Location {
    Location::Local(PathBuf::from(path))
}

/// Puts `paths` (oldest first) into one pane: all but the last become its
/// history, the last is where it is now.
fn visit(state: &mut AppState, tab: usize, side: ActivePane, paths: &[&str]) {
    let tab = &mut state.tabs.tabs[tab];
    let (current, history) = paths.split_last().expect("a path");
    for path in history {
        tab.history.push(side, loc(path));
    }
    match side {
        ActivePane::Left => tab.left_pane.current_location = loc(current),
        ActivePane::Right => tab.right_pane.current_location = loc(current),
    }
}

/// Three tabs, the first one current with its left pane active.
fn populate(state: &mut AppState) {
    state.tabs.create_tab();
    state.tabs.create_tab();
    state.tabs.active_index = 0;
    state.ui.active_pane = ActivePane::Left;
    visit(
        state,
        0,
        ActivePane::Left,
        &["/one/alpha", "/one/hjklgGq", "/one/shared", "/one/now"],
    );
    visit(state, 0, ActivePane::Right, &["/one/r_old", "/one/r_now"]);
    visit(state, 1, ActivePane::Left, &["/two/beta", "/two/now"]);
    visit(state, 1, ActivePane::Right, &["/one/shared", "/two/r_now"]);
    visit(state, 2, ActivePane::Left, &["/three/now"]);
    visit(state, 2, ActivePane::Right, &["/three/r_now"]);
}

fn open(state: &mut AppState) {
    for transition in action_to_transitions(state, &Action::ShowHistoryDialog) {
        update_state(state, transition);
    }
}

fn opened() -> AppState {
    let mut state = test_state();
    populate(&mut state);
    open(&mut state);
    state
}

fn title(state: &AppState) -> String {
    state.dialogs.current().expect("dialog").title.clone()
}

fn key(state: &mut AppState, code: KeyCode) {
    press(state, code, KeyModifiers::NONE);
}

fn shift(state: &mut AppState, code: KeyCode) {
    press(state, code, KeyModifiers::SHIFT);
}

/// The paths listed, top row first.
fn listed(state: &AppState) -> Vec<String> {
    let buf = draw(state, 100, 30);
    listed_in(&buf)
}

fn listed_in(buf: &Buffer) -> Vec<String> {
    (0..buf.area.height)
        .filter_map(|y| {
            let row = row_text(buf, y);
            if row.contains("[Enter]") {
                return None;
            }
            let start = row.find('/')?;
            let path: String = row[start..].chars().take_while(|c| *c != ' ').collect();
            (path.len() > 2).then_some(path)
        })
        .collect()
}

fn selected(state: &AppState) -> String {
    let buf = draw(state, 100, 30);
    selected_row(&buf)
}

fn location_of(state: &AppState, tab: usize, side: ActivePane) -> String {
    let tab = &state.tabs.tabs[tab];
    match side {
        ActivePane::Left => tab.left_pane.current_location.display_path(),
        ActivePane::Right => tab.right_pane.current_location.display_path(),
    }
}

fn history_of(state: &AppState, tab: usize) -> String {
    format!("{:?}", state.tabs.tabs[tab].history)
}

fn read_path(job: Option<JobSpec>) -> String {
    match job.expect("a job").kind {
        JobKind::ReadDirectory { location, .. } => location.display_path(),
        other => panic!("not a directory read: {other:?}"),
    }
}

#[test]
fn opens_on_the_current_location_newest_on_top() {
    let state = opened();
    assert_eq!(title(&state), "History [Tab 1 | Left]");
    assert_eq!(
        listed(&state),
        ["/one/now", "/one/shared", "/one/hjklgGq", "/one/alpha"]
    );
    assert!(selected(&state).contains("> /one/now"));
}

#[test]
fn letters_are_search_text_not_movement() {
    let mut state = opened();
    type_text(&mut state, "hjklgGq");
    assert_eq!(listed(&state), ["/one/hjklgGq"]);
}

#[test]
fn tokens_are_anded_and_migemo_applies() {
    let mut state = migemo_state();
    state.tabs.active_index = 0;
    visit(
        &mut state,
        0,
        ActivePane::Left,
        &["/a/検索/data", "/a/検索/other", "/a/skip/data", "/a/now"],
    );
    open(&mut state);
    type_text(&mut state, "a da");
    assert_eq!(listed(&state).len(), 2);
    set_filter(&mut state, "kensaku data");
    let rows = listed(&state);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert!(rows[0].ends_with("/data"), "{rows:?}");
}

#[test]
fn editing_the_search_text_moves_to_the_first_match() {
    let mut state = opened();
    key(&mut state, KeyCode::End);
    assert!(selected(&state).contains("/one/alpha"));
    type_text(&mut state, "one");
    assert!(selected(&state).contains("/one/now"));
    key(&mut state, KeyCode::End);
    key(&mut state, KeyCode::Backspace);
    assert!(selected(&state).contains("/one/now"));
    press(&mut state, KeyCode::Char('k'), KeyModifiers::CONTROL);
    assert_eq!(listed(&state).len(), 4);
}

#[test]
fn movement_keys_stay_inside_the_filtered_list() {
    let mut state = opened();
    key(&mut state, KeyCode::Down);
    assert!(selected(&state).contains("/one/shared"));
    key(&mut state, KeyCode::PageDown);
    assert!(selected(&state).contains("/one/alpha"));
    key(&mut state, KeyCode::Down);
    assert!(selected(&state).contains("/one/alpha"));
    key(&mut state, KeyCode::Up);
    assert!(selected(&state).contains("/one/hjklgGq"));
    key(&mut state, KeyCode::PageUp);
    assert!(selected(&state).contains("/one/now"));
    key(&mut state, KeyCode::Up);
    assert!(selected(&state).contains("/one/now"));
    key(&mut state, KeyCode::End);
    assert!(selected(&state).contains("/one/alpha"));
    key(&mut state, KeyCode::Home);
    assert!(selected(&state).contains("/one/now"));
}

#[test]
fn star_toggles_every_tab_without_duplicates() {
    let mut state = opened();
    press(&mut state, KeyCode::Char('*'), KeyModifiers::SHIFT);
    assert_eq!(title(&state), "History [All tabs]");
    assert_eq!(
        listed(&state),
        [
            "/one/now",
            "/one/shared",
            "/one/hjklgGq",
            "/one/alpha",
            "/one/r_now",
            "/one/r_old",
            "/two/now",
            "/two/beta",
            "/two/r_now",
            "/three/now",
            "/three/r_now",
        ]
    );
    key(&mut state, KeyCode::Char('*'));
    assert_eq!(title(&state), "History [Tab 1 | Left]");
    assert_eq!(listed(&state).len(), 4);
}

#[test]
fn all_view_starts_with_the_active_side() {
    let mut state = test_state();
    populate(&mut state);
    state.ui.active_pane = ActivePane::Right;
    open(&mut state);
    key(&mut state, KeyCode::Char('*'));
    let rows = listed(&state);
    assert_eq!(rows[..3], ["/one/r_now", "/one/r_old", "/one/now"]);
}

#[test]
fn shift_arrows_switch_tabs_and_wrap() {
    let mut state = opened();
    shift(&mut state, KeyCode::Right);
    assert_eq!(title(&state), "History [Tab 2 | Left]");
    assert_eq!(listed(&state), ["/two/now", "/two/beta"]);
    shift(&mut state, KeyCode::Right);
    shift(&mut state, KeyCode::Right);
    assert_eq!(title(&state), "History [Tab 1 | Left]");
    shift(&mut state, KeyCode::Left);
    assert_eq!(title(&state), "History [Tab 3 | Left]");

    // Out of the all view: on to the neighbour of the tab shown before it.
    key(&mut state, KeyCode::Char('*'));
    shift(&mut state, KeyCode::Left);
    assert_eq!(title(&state), "History [Tab 2 | Left]");
}

#[test]
fn shift_arrows_with_one_tab_stay_on_it() {
    let mut state = test_state();
    visit(&mut state, 0, ActivePane::Left, &["/a/old", "/a/now"]);
    open(&mut state);
    shift(&mut state, KeyCode::Right);
    shift(&mut state, KeyCode::Left);
    assert_eq!(title(&state), "History [Tab 1 | Left]");
    assert_eq!(listed(&state), ["/a/now", "/a/old"]);
}

#[test]
fn side_keys_switch_pane_and_do_nothing_in_the_all_view() {
    let mut state = opened();
    for (code, side) in [
        (KeyCode::Tab, "Right"),
        (KeyCode::Tab, "Left"),
        (KeyCode::Right, "Right"),
        (KeyCode::Right, "Right"),
        (KeyCode::Left, "Left"),
    ] {
        key(&mut state, code);
        assert_eq!(title(&state), format!("History [Tab 1 | {side}]"));
    }
    key(&mut state, KeyCode::Char('*'));
    key(&mut state, KeyCode::Down);
    for code in [KeyCode::Tab, KeyCode::Left, KeyCode::Right] {
        key(&mut state, code);
        assert_eq!(title(&state), "History [All tabs]");
        assert!(selected(&state).contains("/one/shared"));
    }
    key(&mut state, KeyCode::Char('*'));
    assert_eq!(title(&state), "History [Tab 1 | Left]");
}

#[test]
fn switching_views_keeps_the_search_text_and_selects_the_top() {
    let mut state = opened();
    type_text(&mut state, "now");
    for step in 0..4 {
        key(&mut state, KeyCode::End);
        match step {
            0 => key(&mut state, KeyCode::Tab),
            1 => shift(&mut state, KeyCode::Right),
            2 => key(&mut state, KeyCode::Char('*')),
            _ => key(&mut state, KeyCode::Char('*')),
        }
        let rows = listed(&state);
        assert!(rows.iter().all(|r| r.ends_with("now")), "{rows:?}");
        assert!(selected(&state).contains(&rows[0]), "step {step}: {rows:?}");
    }
}

#[test]
fn enter_on_a_filtered_row_moves_in_the_history_of_the_shown_pane() {
    let mut state = opened();
    type_text(&mut state, "alpha");
    assert!(selected(&state).contains("/one/alpha"));
    let job = process_dialog_confirmation(&mut state);
    assert_eq!(read_path(job), "/one/alpha");
    assert_eq!(location_of(&state, 0, ActivePane::Left), "/one/alpha");
    // Index 0 of the stack: the history position moved, nothing was pushed.
    let (stack, pos) = state.tabs.tabs[0].history.stack_and_pos(ActivePane::Left);
    assert_eq!((stack.len(), pos), (3, 0));
}

#[test]
fn enter_on_the_other_side_of_the_current_tab_moves_that_side() {
    let mut state = opened();
    key(&mut state, KeyCode::Tab);
    type_text(&mut state, "r_old");
    let job = process_dialog_confirmation(&mut state);
    assert_eq!(read_path(job), "/one/r_old");
    assert_eq!(location_of(&state, 0, ActivePane::Right), "/one/r_old");
    assert_eq!(location_of(&state, 0, ActivePane::Left), "/one/now");
}

#[test]
fn enter_elsewhere_changes_only_the_active_pane_of_the_current_tab() {
    // Another tab's view (its right side), then the all view.
    for all_view in [false, true] {
        let mut state = opened();
        let other = history_of(&state, 1);
        if all_view {
            key(&mut state, KeyCode::Char('*'));
        } else {
            shift(&mut state, KeyCode::Right);
            key(&mut state, KeyCode::Right);
        }
        type_text(&mut state, "two r_now");
        assert!(selected(&state).contains("/two/r_now"));
        let job = process_dialog_confirmation(&mut state);
        assert_eq!(read_path(job), "/two/r_now");
        assert_eq!(location_of(&state, 0, ActivePane::Left), "/two/r_now");
        assert_eq!(location_of(&state, 0, ActivePane::Right), "/one/r_now");
        assert_eq!(location_of(&state, 1, ActivePane::Right), "/two/r_now");
        assert_eq!(history_of(&state, 1), other);
        // Recorded as a normal move in the current tab.
        let (stack, _) = state.tabs.tabs[0].history.stack_and_pos(ActivePane::Left);
        assert_eq!(stack.last(), Some(&loc("/one/now")));
    }
}

#[test]
fn enter_without_a_match_does_nothing() {
    let mut state = opened();
    type_text(&mut state, "zzz");
    assert!(listed(&state).is_empty());
    let history = history_of(&state, 0);
    for code in [KeyCode::Down, KeyCode::End, KeyCode::PageDown, KeyCode::Up] {
        key(&mut state, code);
    }
    assert!(process_dialog_confirmation(&mut state).is_none());
    assert_eq!(location_of(&state, 0, ActivePane::Left), "/one/now");
    assert_eq!(history_of(&state, 0), history);
}

#[test]
fn wide_paths_keep_the_highlighted_row_and_the_enter_target_together() {
    let mut state = test_state();
    let first = format!("/日本語/{}/一番", "長いフォルダ名".repeat(8));
    let second = format!("/日本語/{}/二番", "長いフォルダ名".repeat(8));
    visit(&mut state, 0, ActivePane::Left, &[&first, &second, "/now"]);
    open(&mut state);
    key(&mut state, KeyCode::Down);
    let row = selected_row(&draw(&state, 80, 24));
    assert!(row.contains("二番") && row.contains('│'), "{row}");
    assert_eq!(read_path(process_dialog_confirmation(&mut state)), second);
}

#[test]
fn a_long_list_scrolls_to_the_selection() {
    let mut state = test_state();
    let paths: Vec<String> = (0..60).map(|i| format!("/p/{i:02}")).collect();
    let paths: Vec<&str> = paths.iter().map(String::as_str).collect();
    visit(&mut state, 0, ActivePane::Left, &paths);
    open(&mut state);
    key(&mut state, KeyCode::End);
    assert!(selected_row(&draw(&state, 80, 24)).contains("/p/00"));
}

#[test]
fn an_empty_history_draws_and_ignores_every_key() {
    let mut state = test_state();
    state.dialogs.push(rwf_lib::dialog::Dialog::history_dialog(
        Vec::new(),
        0,
        ActivePane::Left,
    ));
    for code in [
        KeyCode::Up,
        KeyCode::Down,
        KeyCode::Home,
        KeyCode::End,
        KeyCode::PageUp,
        KeyCode::PageDown,
        KeyCode::Tab,
        KeyCode::Char('*'),
        KeyCode::Backspace,
    ] {
        key(&mut state, code);
        shift(&mut state, KeyCode::Right);
    }
    draw(&state, 80, 24);
    assert!(process_dialog_confirmation(&mut state).is_none());
}

#[test]
fn tiny_terminals_do_not_panic() {
    let mut state = opened();
    for (width, height) in [(80, 8), (40, 6), (20, 5), (10, 3), (4, 2), (1, 1)] {
        draw(&state, width, height);
    }
    type_text(&mut state, "zzz");
    for (width, height) in [(20, 5), (4, 2)] {
        draw(&state, width, height);
    }
}

#[test]
fn the_hint_fits_an_80_column_terminal() {
    let buf = draw(&opened(), 80, 24);
    let screen: String = (0..24).map(|y| row_text(&buf, y)).collect();
    for part in ["Tab/←→", "S-←→", "[*]", "[Esc] Cancel"] {
        assert!(screen.contains(part), "missing {part}");
    }
}
