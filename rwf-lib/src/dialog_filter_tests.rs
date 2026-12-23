//! One filter per filterable dialog, through `SearchModel::matches_query` (8.12 T6).

use crate::dialog::{
    Dialog, DialogContent, HistoryDialogContent, HistoryPane, HistoryTab, HistoryTarget,
    RegisteredFolder, RegisteredFolderSelectorContent,
};
use crate::model::drive::{DriveInfo, DriveType};
use crate::model::ui::ActivePane;
use crate::model::{Location, SearchModel};
use crate::state::{update_state, Transition};
use crate::test_utils::test_state;

fn migemo_search() -> SearchModel {
    let dir = tempfile::tempdir().expect("tempdir");
    let dict = dir.path().join("migemo-dict");
    std::fs::write(&dict, ";; test\nけんさく\t検索\n").expect("write dict");
    let mut search = SearchModel::new();
    search.load_migemo_dict(&dict).expect("load dict");
    search.use_migemo = true;
    search
}

fn folders() -> Vec<RegisteredFolder> {
    vec![
        RegisteredFolder::new("other", "/data/zero"),
        RegisteredFolder::new("検索A", "/data/one"),
        RegisteredFolder::new("skip", "/tmp"),
        RegisteredFolder::new("検索B", "/data/two"),
    ]
}

#[test]
fn matches_query_is_an_and_of_tokens() {
    let search = SearchModel::new();
    assert!(search.matches_query("Alpha /data/one", "one ALPHA"));
    assert!(!search.matches_query("Alpha /data/one", "alpha two"));
    assert!(search.matches_query("anything", ""));
    assert!(search.matches_query("anything", "  　 "));
}

#[test]
fn matches_query_uses_migemo_when_enabled() {
    assert!(migemo_search().matches_query("検索 /data", "kensaku data"));
    assert!(!SearchModel::new().matches_query("検索 /data", "kensaku"));
}

#[test]
fn selection_maps_through_the_filter_and_never_leaves_it() {
    let search = migemo_search();
    let mut dialog = RegisteredFolderSelectorContent::new(folders());
    dialog.filter = "kensaku data".to_string();
    assert_eq!(dialog.filtered_indices(&search), vec![1, 3]);
    assert_eq!(dialog.selected_folder(&search), Some(1));
    dialog.selected_index = 9;
    assert_eq!(dialog.selected_folder(&search), Some(3));
    dialog.filter = "nothing".to_string();
    assert_eq!(dialog.selected_folder(&search), None);
}

#[test]
fn confirm_transition_goes_to_the_filtered_registered_folder() {
    let mut state = test_state();
    state.search = migemo_search();
    state.registered_folders = crate::dialog::RegisteredFolderManager::new();
    for folder in folders() {
        state.registered_folders.add(folder);
    }
    let mut dialog = Dialog::registered_folder_selector(folders());
    if let DialogContent::RegisteredFolderSelector(d) = &mut dialog.content {
        d.filter = "kensaku data".to_string();
        d.selected_index = 1;
    }
    state.dialogs.push(dialog);

    update_state(&mut state, Transition::ConfirmDialog);

    let location = state.active_pane().current_location.display_path();
    assert!(location.ends_with("two"), "{location}");
}

#[test]
fn confirm_transition_goes_to_the_filtered_drive() {
    let mut state = test_state();
    state.search = migemo_search();
    let drives = folders()
        .into_iter()
        .map(|f| DriveInfo {
            path: f.path,
            label: f.name,
            drive_type: DriveType::Local,
            total_space: None,
            free_space: None,
        })
        .collect();
    let mut dialog = Dialog::drive_selection(drives, ActivePane::Left);
    if let DialogContent::DriveSelection(d) = &mut dialog.content {
        d.filter = "kensaku data".to_string();
        d.selected_index = 1;
    }
    state.dialogs.push(dialog);

    update_state(&mut state, Transition::ConfirmDialog);

    let location = state.active_pane().current_location.display_path();
    assert!(location.ends_with("two"), "{location}");
}

fn history_pane(paths: &[&str]) -> HistoryPane {
    HistoryPane {
        entries: paths.iter().map(|p| Location::Local((*p).into())).collect(),
        current_pos: paths.len().saturating_sub(1),
    }
}

#[test]
fn history_rows_keep_the_original_index_through_the_filter() {
    let search = SearchModel::new();
    let tab = HistoryTab {
        left: history_pane(&["/a/x", "/b/y", "/c/x"]),
        right: history_pane(&[]),
    };
    let mut history = HistoryDialogContent::new(vec![tab], 0, ActivePane::Left);
    history.filter = "x".to_string();
    history.selected_index = 9;
    let indices: Vec<usize> = history
        .filtered_rows(&search)
        .iter()
        .map(|r| r.index)
        .collect();
    assert_eq!(indices, vec![2, 0]);
    assert_eq!(
        history.enter_target(&search),
        Some(HistoryTarget::HistoryIndex {
            pane: ActivePane::Left,
            index: 0
        })
    );
    history.toggle_all_tabs();
    assert_eq!(
        history.enter_target(&search),
        Some(HistoryTarget::Location(Location::Local("/c/x".into())))
    );
}

#[test]
fn empty_history_has_nothing_to_act_on() {
    let search = SearchModel::new();
    for tabs in [Vec::new(), vec![HistoryTab::default()]] {
        let mut history = HistoryDialogContent::new(tabs, 0, ActivePane::Right);
        for _ in 0..2 {
            history.step_tab(true);
            history.step_tab(false);
            history.toggle_side();
            assert!(history.filtered_rows(&search).is_empty());
            assert_eq!(history.enter_target(&search), None);
            history.toggle_all_tabs();
        }
    }
}
