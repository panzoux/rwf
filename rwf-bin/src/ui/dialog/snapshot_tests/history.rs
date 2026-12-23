//! Snapshots for `DialogContent::HistoryDialog`.

use super::{snapshot_dialog, test_state};
use rwf_lib::dialog::{Dialog, HistoryPane, HistoryTab};
use rwf_lib::model::ui::ActivePane;
use rwf_lib::model::Location;
use std::path::PathBuf;

/// The dialog as opened from tab `tab` (0-based).
fn history_dialog(
    tab: usize,
    side: ActivePane,
    left: Vec<Location>,
    left_pos: usize,
    right: Vec<Location>,
    right_pos: usize,
) -> Dialog {
    let mut tabs = vec![HistoryTab::default(); tab];
    tabs.push(HistoryTab {
        left: HistoryPane {
            entries: left,
            current_pos: left_pos,
        },
        right: HistoryPane {
            entries: right,
            current_pos: right_pos,
        },
    });
    Dialog::history_dialog(tabs, tab, side)
}

#[test]
fn history_dialog_left_pane_active() {
    let state = test_state();
    let left_entries = vec![
        Location::Local(PathBuf::from("/test/a")),
        Location::Local(PathBuf::from("/test/b")),
        Location::Local(PathBuf::from("/test/c")),
    ];
    let right_entries = vec![
        Location::Local(PathBuf::from("/home/user")),
        Location::Local(PathBuf::from("/home/documents")),
    ];
    let dialog = history_dialog(0, ActivePane::Left, left_entries, 1, right_entries, 0);
    snapshot_dialog("history_dialog_left_pane_active", &dialog, &state);
}

#[test]
fn history_dialog_right_pane_active() {
    let state = test_state();
    let left_entries = vec![
        Location::Local(PathBuf::from("/test/a")),
        Location::Local(PathBuf::from("/test/b")),
    ];
    let right_entries = vec![
        Location::Local(PathBuf::from("/home/user")),
        Location::Local(PathBuf::from("/home/documents")),
        Location::Local(PathBuf::from("/home/downloads")),
    ];
    let dialog = history_dialog(1, ActivePane::Right, left_entries, 0, right_entries, 2);
    snapshot_dialog("history_dialog_right_pane_active", &dialog, &state);
}

#[test]
fn history_dialog_multiple_entries() {
    let state = test_state();
    let left_entries = vec![
        Location::Local(PathBuf::from("/test/first")),
        Location::Local(PathBuf::from("/test/second")),
        Location::Local(PathBuf::from("/test/third")),
        Location::Local(PathBuf::from("/test/fourth")),
    ];
    let right_entries = vec![
        Location::Local(PathBuf::from("/home/a")),
        Location::Local(PathBuf::from("/home/b")),
        Location::Local(PathBuf::from("/home/c")),
        Location::Local(PathBuf::from("/home/d")),
        Location::Local(PathBuf::from("/home/e")),
    ];
    let dialog = history_dialog(2, ActivePane::Left, left_entries, 2, right_entries, 3);
    snapshot_dialog("history_dialog_multiple_entries", &dialog, &state);
}
