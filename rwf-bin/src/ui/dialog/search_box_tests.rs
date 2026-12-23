//! The filterable dialogs share one search box and one filter each (8.12 T6):
//! what is drawn as selected is what Enter / Delete act on.

use super::snapshot_tests::test_state;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{backend::TestBackend, buffer::Buffer, style::Color, style::Modifier, Terminal};
use rwf_lib::custom_function::CustomFunction;
use rwf_lib::dialog::{Dialog, DialogContent, HelpEntry, HelpTab, RegisteredFolder};
use rwf_lib::model::drive::{DriveInfo, DriveType};
use rwf_lib::model::ui::ActivePane;
use rwf_lib::AppState;

use super::frame::render_search_box;
use super::{
    handle_dialog_input, process_dialog_confirmation, process_dialog_delete, render_dialog,
    DialogAction,
};

/// A state whose search uses migemo with a one-word dictionary (けんさく → 検索).
pub(super) fn migemo_state() -> AppState {
    let dir = tempfile::tempdir().expect("tempdir");
    let dict = dir.path().join("migemo-dict");
    std::fs::write(&dict, ";; test\nけんさく\t検索\n").expect("write dict");
    let mut state = test_state();
    state.search.load_migemo_dict(&dict).expect("load dict");
    state.search.use_migemo = true;
    state
}

pub(super) fn press(state: &mut AppState, code: KeyCode, modifiers: KeyModifiers) -> DialogAction {
    let dialog = state.dialogs.current_mut().expect("dialog");
    handle_dialog_input(dialog, KeyEvent::new(code, modifiers), Some(&state.search))
}

pub(super) fn type_text(state: &mut AppState, text: &str) {
    for c in text.chars() {
        press(state, KeyCode::Char(c), KeyModifiers::NONE);
    }
}

/// Sets the query in one step. Typing it would search every half-typed prefix,
/// and `rustmigemo` panics on some of those with a dictionary this small.
pub(super) fn set_filter(state: &mut AppState, query: &str) {
    let dialog = state.dialogs.current_mut().expect("dialog");
    dialog.content.set_filter(query.to_string());
}

pub(super) fn draw(state: &AppState, width: u16, height: u16) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("terminal");
    let dialog = state.dialogs.current().expect("dialog");
    terminal
        .draw(|frame| render_dialog(frame, dialog, state))
        .expect("draw");
    terminal.backend().buffer().clone()
}

/// Text of row `y`, skipping the filler cell behind each wide character.
pub(super) fn row_text(buf: &Buffer, y: u16) -> String {
    let mut out = String::new();
    let mut x = 0;
    while x < buf.area.width {
        let symbol = buf[(x, y)].symbol();
        out.push_str(symbol);
        x += unicode_width::UnicodeWidthStr::width(symbol).max(1) as u16;
    }
    out
}

/// The list row drawn with the selection highlight.
pub(super) fn selected_row(buf: &Buffer) -> String {
    let rows: Vec<String> = (0..buf.area.height)
        .filter(|&y| {
            (0..buf.area.width).any(|x| {
                let cell = &buf[(x, y)];
                cell.bg == Color::White && cell.modifier.contains(Modifier::BOLD)
            })
        })
        .map(|y| row_text(buf, y))
        .collect();
    assert_eq!(rows.len(), 1, "exactly one selected row: {rows:?}");
    rows[0].clone()
}

fn frame_top(buf: &Buffer) -> u16 {
    (0..buf.area.height)
        .find(|&y| row_text(buf, y).contains('┌'))
        .expect("dialog border")
}

fn black_cells(buf: &Buffer, y: u16) -> usize {
    (0..buf.area.width)
        .filter(|&x| buf[(x, y)].bg == Color::Black)
        .count()
}

fn folders() -> Vec<RegisteredFolder> {
    vec![
        RegisteredFolder::new("other", "C:\\data\\zero"),
        RegisteredFolder::new("検索A", "C:\\data\\one"),
        RegisteredFolder::new("skip", "C:\\tmp"),
        RegisteredFolder::new("検索B", "C:\\data\\two"),
    ]
}

fn drive(path: &str, label: &str) -> DriveInfo {
    DriveInfo {
        path: path.to_string(),
        label: label.to_string(),
        drive_type: DriveType::Local,
        total_space: None,
        free_space: None,
    }
}

fn drives() -> Vec<DriveInfo> {
    vec![
        drive("C:\\data\\zero", "other"),
        drive("C:\\data\\one", "検索A"),
        drive("C:\\tmp", "skip"),
        drive("C:\\data\\two", "検索B"),
    ]
}

fn functions() -> Vec<CustomFunction> {
    vec![
        CustomFunction::new("other", "echo zero").with_description("data"),
        CustomFunction::new("検索A", "echo one").with_description("data"),
        CustomFunction::new("skip", "echo three"),
        CustomFunction::new("検索B", "echo two").with_description("data"),
    ]
}

fn open_folders(state: &mut AppState) {
    state.registered_folders = rwf_lib::dialog::RegisteredFolderManager::new();
    for folder in folders() {
        state.registered_folders.add(folder);
    }
    state
        .dialogs
        .push(Dialog::registered_folder_selector(folders()));
}

fn location(state: &AppState) -> String {
    state.active_pane().current_location.display_path()
}

#[test]
fn registered_folder_enter_acts_on_the_highlighted_migemo_match() {
    let mut state = migemo_state();
    open_folders(&mut state);
    set_filter(&mut state, "kensaku data");
    press(&mut state, KeyCode::Down, KeyModifiers::NONE);

    let row = selected_row(&draw(&state, 80, 24));
    assert!(row.contains("C:\\data\\two"), "row: {row}");

    process_dialog_confirmation(&mut state);
    assert!(location(&state).ends_with("two"), "{}", location(&state));
}

#[test]
fn registered_folder_delete_removes_the_highlighted_match() {
    let mut state = migemo_state();
    open_folders(&mut state);
    set_filter(&mut state, "kensaku data");
    press(&mut state, KeyCode::Down, KeyModifiers::NONE);
    assert!(selected_row(&draw(&state, 80, 24)).contains("C:\\data\\two"));

    let log = process_dialog_delete(&mut state).expect("removed");
    assert!(log.contains("C:\\data\\two"), "{log}");

    // The selection stays inside the filtered list: only 検索A matches now.
    let row = selected_row(&draw(&state, 80, 24));
    assert!(row.contains("C:\\data\\one"), "row: {row}");
    let DialogContent::RegisteredFolderSelector(d) =
        &state.dialogs.current().expect("dialog").content
    else {
        panic!("folder dialog")
    };
    assert_eq!(d.selected_index, 0);
}

#[test]
fn drive_enter_goes_to_the_highlighted_migemo_match() {
    let mut state = migemo_state();
    state
        .dialogs
        .push(Dialog::drive_selection(drives(), ActivePane::Left));
    set_filter(&mut state, "kensaku data");
    press(&mut state, KeyCode::Down, KeyModifiers::NONE);

    let row = selected_row(&draw(&state, 80, 24));
    assert!(row.contains("検索B"), "row: {row}");

    process_dialog_confirmation(&mut state);
    assert!(location(&state).ends_with("two"), "{}", location(&state));
}

#[test]
fn custom_function_enter_runs_the_highlighted_migemo_match() {
    let mut state = migemo_state();
    state
        .dialogs
        .push(Dialog::custom_function_selector(functions()));
    set_filter(&mut state, "kensaku data");
    press(&mut state, KeyCode::Down, KeyModifiers::NONE);

    let row = selected_row(&draw(&state, 80, 24));
    assert!(row.contains("検索B"), "row: {row}");

    let job = process_dialog_confirmation(&mut state).expect("job");
    let kind = format!("{:?}", job.kind);
    assert!(kind.contains("echo two"), "{kind}");
}

#[test]
fn custom_function_enter_opens_the_menu_of_the_highlighted_match() {
    let mut state = migemo_state();
    let menu: CustomFunction = serde_json::from_value(serde_json::json!({
        "Name": "検索メニュー",
        "Menu": [{ "Name": "item", "Command": "x" }],
    }))
    .expect("menu function");
    assert!(menu.is_menu());
    let mut all = functions();
    all.push(menu);
    state.dialogs.push(Dialog::custom_function_selector(all));
    set_filter(&mut state, "kensaku");
    press(&mut state, KeyCode::End, KeyModifiers::NONE);

    // Called directly: `handle_dialog_input` takes `Enter` itself before this
    // handler sees it.
    let DialogContent::CustomFunctionSelector(selector) =
        &mut state.dialogs.current_mut().expect("dialog").content
    else {
        panic!("selector")
    };
    let action = super::custom_function::handle_selector_input(
        selector,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        Some(&state.search),
    );
    assert!(
        matches!(&action, DialogAction::OpenMenu { title, .. } if title == "検索メニュー"),
        "{:?}",
        selected_row(&draw(&state, 80, 24))
    );
}

#[test]
fn clearing_the_filter_keeps_the_selection_in_range() {
    let mut state = migemo_state();
    open_folders(&mut state);
    set_filter(&mut state, "kensaku");
    press(&mut state, KeyCode::Down, KeyModifiers::NONE);
    press(&mut state, KeyCode::Char('k'), KeyModifiers::CONTROL);

    // Ctrl+K keeps the index (1), now into the whole list.
    let row = selected_row(&draw(&state, 80, 24));
    assert!(row.contains("C:\\data\\one"), "row: {row}");
}

fn selector_dialogs(count: usize) -> Vec<(&'static str, Dialog)> {
    let names = (0..count).map(|i| format!("item{i:02}"));
    vec![
        (
            "folders",
            Dialog::registered_folder_selector(
                names
                    .clone()
                    .map(|n| RegisteredFolder::new(n, "C:\\x"))
                    .collect(),
            ),
        ),
        (
            "drives",
            Dialog::drive_selection(
                names.clone().map(|n| drive("C:\\x", &n)).collect(),
                ActivePane::Left,
            ),
        ),
        (
            "functions",
            Dialog::custom_function_selector(names.map(|n| CustomFunction::new(n, "x")).collect()),
        ),
    ]
}

#[test]
fn selectors_put_the_search_box_on_top_and_the_hint_at_the_bottom() {
    for (name, dialog) in selector_dialogs(3) {
        let mut state = test_state();
        state.dialogs.push(dialog);
        let buf = draw(&state, 80, 24);
        let top = frame_top(&buf);

        assert!(black_cells(&buf, top + 1) > 30, "{name}: black field");
        assert!(row_text(&buf, top + 1).contains("3 hits"), "{name}: status");
        assert!(
            row_text(&buf, top + 2).contains("────"),
            "{name}: separator"
        );
        assert!(row_text(&buf, top + 3).contains("item00"), "{name}: list");
        for y in 0..buf.area.height {
            let row = row_text(&buf, y);
            assert!(!row.contains('/'), "{name}: {row}");
        }
    }
}

#[test]
fn selector_hints_are_not_clipped_at_80_columns() {
    let expected = ["[Esc] Cancel", "^K: clear", "[Esc] Cancel"];
    for ((name, dialog), tail) in selector_dialogs(3).into_iter().zip(expected) {
        let mut state = test_state();
        state.dialogs.push(dialog);
        let buf = draw(&state, 80, 24);
        assert!(
            (0..buf.area.height).any(|y| row_text(&buf, y).contains(tail)),
            "{name}: hint ends with {tail}"
        );
    }
}

#[test]
fn selectors_show_the_last_item_above_the_hint() {
    for (name, dialog) in selector_dialogs(40) {
        let mut state = test_state();
        state.dialogs.push(dialog);
        press(&mut state, KeyCode::End, KeyModifiers::NONE);
        let buf = draw(&state, 80, 24);
        assert!(selected_row(&buf).contains("item39"), "{name}");
        let bottom = (0..buf.area.height)
            .find(|&y| row_text(&buf, y).contains('└'))
            .expect("bottom border");
        assert!(row_text(&buf, bottom - 2).contains("item39"), "{name}");
    }
}

#[test]
fn selectors_say_no_match() {
    for (name, dialog) in selector_dialogs(3) {
        let mut state = test_state();
        state.dialogs.push(dialog);
        type_text(&mut state, "zzz");
        let buf = draw(&state, 80, 24);
        let row = row_text(&buf, frame_top(&buf) + 1);
        assert!(row.contains("zzz"), "{name}: {row}");
        assert!(row.contains("No match"), "{name}: {row}");
    }
}

fn help_dialog(regex_mode: bool, query: &str) -> Dialog {
    let mut dialog = Dialog::help_with_language("en");
    let DialogContent::Help(help) = &mut dialog.content else {
        panic!("help dialog")
    };
    help.entries = ["検索する", "コピーする"]
        .iter()
        .map(|description| HelpEntry {
            category: "Navigation".to_string(),
            description: description.to_string(),
            keys: vec!["x".to_string()],
            action_name: String::new(),
            tab: HelpTab::NormalMode,
        })
        .collect();
    help.regex_mode = regex_mode;
    help.query = query.to_string();
    dialog
}

#[test]
fn help_search_line_is_a_black_field_without_a_slash() {
    let mut state = test_state();
    state.dialogs.push(help_dialog(false, "する"));
    let buf = draw(&state, 80, 24);
    let y = frame_top(&buf) + 2;
    assert!(black_cells(&buf, y) > 30);
    let row = row_text(&buf, y);
    assert!(row.contains("する") && !row.contains('/'), "{row}");
}

#[test]
fn help_keeps_the_regex_prefix() {
    let mut state = test_state();
    state.dialogs.push(help_dialog(true, "コピ."));
    let buf = draw(&state, 80, 24);
    let y = frame_top(&buf) + 2;
    let row = row_text(&buf, y);
    assert!(row.contains("[regex] コピ."), "{row}");
    assert!(black_cells(&buf, y) > 30);
}

#[test]
fn help_search_uses_migemo() {
    let mut state = migemo_state();
    state.dialogs.push(help_dialog(false, "kensaku"));
    let buf = draw(&state, 80, 24);
    let screen: String = (0..buf.area.height).map(|y| row_text(&buf, y)).collect();
    assert!(screen.contains("検索する"), "{screen}");
    assert!(!screen.contains("コピーする"), "{screen}");
}

#[test]
fn filterable_dialogs_survive_tiny_terminals() {
    let mut dialogs: Vec<Dialog> = selector_dialogs(3).into_iter().map(|(_, d)| d).collect();
    dialogs.push(help_dialog(false, "日本語"));
    dialogs.push(help_dialog(true, "日本語"));
    for dialog in dialogs {
        let mut state = test_state();
        state.dialogs.push(dialog);
        for (width, height) in [(1, 1), (3, 2), (8, 3), (12, 4), (20, 5), (40, 6)] {
            draw(&state, width, height);
        }
    }
}

fn search_box(width: u16, query: &str, status: &str) -> (Buffer, ratatui::layout::Position) {
    let mut terminal = Terminal::new(TestBackend::new(width, 1)).expect("terminal");
    terminal
        .draw(|frame| {
            let area = frame.area();
            render_search_box(frame, area, query, status);
        })
        .expect("draw");
    let cursor = terminal.get_cursor_position().expect("cursor");
    (terminal.backend().buffer().clone(), cursor)
}

#[test]
fn search_box_has_a_field_a_right_aligned_status_and_a_cursor() {
    let (buf, cursor) = search_box(30, "abc", "3 hits");
    assert_eq!(row_text(&buf, 0), format!("{:<20}{:>10}", "abc", "3 hits"));
    assert!((0..20).all(|x| buf[(x, 0)].bg == Color::Black));
    assert!((20..30).all(|x| buf[(x, 0)].bg == Color::Gray));
    assert_eq!(cursor.x, 3);
}

#[test]
fn search_box_shows_the_tail_of_a_long_wide_query() {
    let query = format!("{}末尾", "日本語".repeat(10));
    let (buf, cursor) = search_box(30, &query, "No match");
    let row = row_text(&buf, 0);
    assert!(row.ends_with("  No match"), "{row}");
    // 19 columns of tail (one is left for the cursor); the wide character cut
    // by the left edge becomes a blank.
    assert!(row.starts_with(" "), "{row}");
    assert!(row.contains("末尾"), "{row}");
    assert_eq!(cursor.x, 19);
    assert_eq!(buf[(19, 0)].symbol(), " ");
    assert_eq!(buf[(19, 0)].bg, Color::Black);
}

#[test]
fn search_box_without_status_uses_the_whole_row() {
    let (buf, _) = search_box(30, "abc", "");
    assert!((0..30).all(|x| buf[(x, 0)].bg == Color::Black));
}

#[test]
fn search_box_survives_tiny_widths() {
    for width in 1..14 {
        search_box(width, "日本語のながい検索", "No match");
    }
}
