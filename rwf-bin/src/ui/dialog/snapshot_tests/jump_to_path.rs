//! Snapshots for `DialogContent::JumpToPath`.
//!
//! Built directly with fixed candidate lists — never via transitions, which
//! scan the real filesystem.

use super::{snapshot_dialog, test_state};
use rwf_lib::dialog::{Dialog, DialogContent};

#[test]
fn jump_to_path_empty() {
    let state = test_state();
    let dialog = Dialog::jump_to_path("/test".to_string(), vec![], 3);
    snapshot_dialog("jump_to_path_empty", &dialog, &state);
}

#[test]
fn jump_to_path_suggestions() {
    let state = test_state();
    let dialog = Dialog::jump_to_path(
        "/test".to_string(),
        vec![
            "/test/alpha".to_string(),
            "/test/beta".to_string(),
            "/test/gamma/delta".to_string(),
        ],
        3,
    );
    snapshot_dialog("jump_to_path_suggestions", &dialog, &state);
}

#[test]
fn jump_to_path_query_and_selection() {
    let state = test_state();
    let mut dialog = Dialog::jump_to_path(
        "/test".to_string(),
        vec![
            "/test/alpha".to_string(),
            "/test/albatross".to_string(),
            "/test/beta".to_string(),
        ],
        3,
    );
    if let DialogContent::JumpToPath(rwf_lib::dialog::JumpToPathDialog {
        query,
        cursor_pos,
        suggestions,
        selected_index,
        ..
    }) = &mut dialog.content
    {
        *query = "al".to_string();
        *cursor_pos = 2;
        *suggestions = vec!["/test/alpha".to_string(), "/test/albatross".to_string()];
        *selected_index = 1;
    }
    snapshot_dialog("jump_to_path_query_selected", &dialog, &state);
}

/// The preview used to cut paths at byte 1024, which panics inside a Japanese character.
#[test]
fn a_very_long_japanese_path_is_previewed_without_panicking() {
    let state = test_state();
    let path = format!("/ab/{}", "階層/".repeat(300));
    assert!(!path.is_char_boundary(1024));
    for dialog in [
        Dialog::jump_to_path("/a".to_string(), vec![path.clone()], 3),
        Dialog::jump_to_file("/a".to_string(), vec![path.clone()], 4),
    ] {
        super::render_dialog_to_string(&dialog, &state, 80, 24);
    }
}
