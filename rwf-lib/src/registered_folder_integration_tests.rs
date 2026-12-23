//! Integration tests for registered folders
//!
//! Tests:
//! - Folder registration
//! - Navigation to registered folder
//! - Environment variable expansion
//! - Moving marked files to registered folder

#[cfg(test)]
mod tests {
    use crate::dialog::RegisteredFolder;
    use crate::model::Location;
    use crate::state::{update_state, Transition};
    use crate::test_utils::{test_state, FileEntryBuilder};
    use std::env;
    use std::path::PathBuf;

    #[test]
    fn test_register_current_folder() {
        let mut state = test_state();

        // Clear any pre-loaded folders
        state.registered_folders = crate::dialog::RegisteredFolderManager::new();

        // Set current location
        let location = Location::Local(PathBuf::from("/test/folder"));
        state.current_tab_mut().left_pane.current_location = location.clone();

        // Register the folder
        let result = update_state(
            &mut state,
            Transition::RegisterCurrentFolder {
                name: "Test Folder".to_string(),
                path: "/test/folder".to_string(),
            },
        );

        assert!(result.ui_changed);
        assert_eq!(state.registered_folders.folders.len(), 1);
        assert_eq!(state.registered_folders.folders[0].name, "Test Folder");
        assert_eq!(state.registered_folders.folders[0].path, "/test/folder");
    }

    #[test]
    fn test_show_registered_folder_dialog() {
        let mut state = test_state();

        // Clear any pre-loaded folders and add test folders
        state.registered_folders = crate::dialog::RegisteredFolderManager::new();
        state
            .registered_folders
            .add(RegisteredFolder::new("Home", "/home/user"));
        state
            .registered_folders
            .add(RegisteredFolder::new("Work", "/work/project"));

        // Show the dialog
        let result = update_state(&mut state, Transition::ShowRegisteredFolderDialog);

        assert!(result.ui_changed);
        assert!(!state.dialogs.is_empty());

        // Verify dialog content
        if let Some(dialog) = state.dialogs.current() {
            match &dialog.content {
                crate::dialog::DialogContent::RegisteredFolderSelector(
                    crate::dialog::RegisteredFolderSelectorContent {
                        folders,
                        filter,
                        selected_index,
                    },
                ) => {
                    assert_eq!(folders.len(), 2);
                    assert_eq!(filter, "");
                    assert_eq!(*selected_index, 0);
                }
                _ => panic!("Expected RegisteredFolderSelector dialog"),
            }
        } else {
            panic!("Expected dialog to be shown");
        }
    }

    #[test]
    fn test_navigate_to_registered_folder() {
        let mut state = test_state();

        // Clear any pre-loaded folders
        state.registered_folders = crate::dialog::RegisteredFolderManager::new();

        // Add a registered folder
        state
            .registered_folders
            .add(RegisteredFolder::new("Test", "/test/path"));

        // Navigate to the folder
        let result = update_state(
            &mut state,
            Transition::NavigateToRegisteredFolder { folder_index: 0 },
        );

        assert!(result.ui_changed);
        assert_eq!(result.jobs_to_start.len(), 1);

        // Verify the location changed
        let expected_location = Location::Local(PathBuf::from("/test/path"));
        assert_eq!(
            state.current_tab().left_pane.current_location,
            expected_location
        );
    }

    #[test]
    fn test_navigate_to_invalid_folder_index() {
        let mut state = test_state();

        // Clear any pre-loaded folders
        state.registered_folders = crate::dialog::RegisteredFolderManager::new();

        // Try to navigate to a non-existent folder
        let result = update_state(
            &mut state,
            Transition::NavigateToRegisteredFolder { folder_index: 99 },
        );

        assert!(!result.ui_changed);
        assert_eq!(result.jobs_to_start.len(), 0);
    }

    #[test]
    fn test_environment_variable_expansion_in_navigation() {
        let mut state = test_state();

        // Clear any pre-loaded folders
        state.registered_folders = crate::dialog::RegisteredFolderManager::new();

        // Set an environment variable
        env::set_var("TEST_HOME", "/home/testuser");

        // Add a registered folder with environment variable
        state
            .registered_folders
            .add(RegisteredFolder::new("Home", "$TEST_HOME/documents"));

        // Navigate to the folder
        let result = update_state(
            &mut state,
            Transition::NavigateToRegisteredFolder { folder_index: 0 },
        );

        assert!(result.ui_changed);

        // Verify the environment variable was expanded
        let expected_location = Location::Local(PathBuf::from("/home/testuser/documents"));
        assert_eq!(
            state.current_tab().left_pane.current_location,
            expected_location
        );

        // Clean up
        env::remove_var("TEST_HOME");
    }

    #[test]
    fn test_environment_variable_expansion_unix_braces() {
        let mut state = test_state();

        // Clear any pre-loaded folders
        state.registered_folders = crate::dialog::RegisteredFolderManager::new();

        // Set an environment variable with unique name for this test
        env::set_var("TEST_VAR_INTEGRATION_UNIX_BRACES", "value");

        // Add a registered folder with braced environment variable
        state.registered_folders.add(RegisteredFolder::new(
            "Test",
            "${TEST_VAR_INTEGRATION_UNIX_BRACES}/path",
        ));

        // Navigate to the folder
        let result = update_state(
            &mut state,
            Transition::NavigateToRegisteredFolder { folder_index: 0 },
        );

        assert!(result.ui_changed);

        // Verify the environment variable was expanded
        let expected_location = Location::Local(PathBuf::from("value/path"));
        assert_eq!(
            state.current_tab().left_pane.current_location,
            expected_location
        );

        // Clean up
        env::remove_var("TEST_VAR_INTEGRATION_UNIX_BRACES");
    }

    #[test]
    fn test_environment_variable_expansion_powershell() {
        let mut state = test_state();

        // Clear any pre-loaded folders
        state.registered_folders = crate::dialog::RegisteredFolderManager::new();

        // Set an environment variable with unique name for this test
        env::set_var("TEST_VAR_INTEGRATION_POWERSHELL", "psvalue");

        // Add a registered folder with PowerShell-style environment variable
        state.registered_folders.add(RegisteredFolder::new(
            "Test",
            "$env:TEST_VAR_INTEGRATION_POWERSHELL/path",
        ));

        // Navigate to the folder
        let result = update_state(
            &mut state,
            Transition::NavigateToRegisteredFolder { folder_index: 0 },
        );

        assert!(result.ui_changed);

        // Verify the environment variable was expanded
        let expected_location = Location::Local(PathBuf::from("psvalue/path"));
        assert_eq!(
            state.current_tab().left_pane.current_location,
            expected_location
        );

        // Clean up
        env::remove_var("TEST_VAR_INTEGRATION_POWERSHELL");
    }

    #[test]
    fn test_move_marked_files_to_registered_folder() {
        let mut state = test_state();

        // Clear any pre-loaded folders
        state.registered_folders = crate::dialog::RegisteredFolderManager::new();

        // Add some files to the active pane
        let entries = vec![
            FileEntryBuilder::new("file1.txt")
                .path("/source/file1.txt")
                .size(100)
                .build(),
            FileEntryBuilder::new("file2.txt")
                .path("/source/file2.txt")
                .size(200)
                .build(),
        ];

        state.current_tab_mut().left_pane.entries = entries;

        // Mark the files
        state
            .current_tab_mut()
            .left_pane
            .marking
            .mark(Location::Local(PathBuf::from("/source/file1.txt")));
        state
            .current_tab_mut()
            .left_pane
            .marking
            .mark(Location::Local(PathBuf::from("/source/file2.txt")));

        // Add a registered folder
        state
            .registered_folders
            .add(RegisteredFolder::new("Destination", "/dest/folder"));

        // Move marked files to the registered folder
        let result = update_state(
            &mut state,
            Transition::MoveToRegisteredFolder { folder_index: 0 },
        );

        assert!(result.ui_changed);
        assert_eq!(result.jobs_to_start.len(), 1);

        // Verify a move job was created
        if let Some(job_spec) = result.jobs_to_start.first() {
            match &job_spec.kind {
                crate::job::JobKind::Move { sources, dest } => {
                    assert_eq!(sources.len(), 2);
                    assert_eq!(*dest, Location::Local(PathBuf::from("/dest/folder")));
                }
                _ => panic!("Expected Move job"),
            }
        } else {
            panic!("Expected a job to be created");
        }
    }

    #[test]
    fn test_move_to_registered_folder_with_no_marked_files() {
        let mut state = test_state();

        // Clear any pre-loaded folders
        state.registered_folders = crate::dialog::RegisteredFolderManager::new();

        // Add a registered folder
        state
            .registered_folders
            .add(RegisteredFolder::new("Destination", "/dest/folder"));

        // Try to move with no marked files
        let result = update_state(
            &mut state,
            Transition::MoveToRegisteredFolder { folder_index: 0 },
        );

        assert!(!result.ui_changed);
        assert_eq!(result.jobs_to_start.len(), 0);
    }

    #[test]
    fn test_move_to_invalid_registered_folder() {
        let mut state = test_state();

        // Clear any pre-loaded folders
        state.registered_folders = crate::dialog::RegisteredFolderManager::new();

        // Mark a file
        state
            .current_tab_mut()
            .left_pane
            .marking
            .mark(Location::Local(PathBuf::from("/source/file.txt")));

        // Try to move to a non-existent folder
        let result = update_state(
            &mut state,
            Transition::MoveToRegisteredFolder { folder_index: 99 },
        );

        assert!(!result.ui_changed);
        assert_eq!(result.jobs_to_start.len(), 0);
    }

    #[test]
    fn test_multiple_environment_variables_in_path() {
        let mut state = test_state();

        // Clear any pre-loaded folders
        state.registered_folders = crate::dialog::RegisteredFolderManager::new();

        // Set multiple environment variables
        env::set_var("VAR1", "first");
        env::set_var("VAR2", "second");

        // Add a registered folder with multiple environment variables
        state
            .registered_folders
            .add(RegisteredFolder::new("Test", "$VAR1/${VAR2}/path"));

        // Navigate to the folder
        let result = update_state(
            &mut state,
            Transition::NavigateToRegisteredFolder { folder_index: 0 },
        );

        assert!(result.ui_changed);

        // Verify both environment variables were expanded
        let expected_location = Location::Local(PathBuf::from("first/second/path"));
        assert_eq!(
            state.current_tab().left_pane.current_location,
            expected_location
        );

        // Clean up
        env::remove_var("VAR1");
        env::remove_var("VAR2");
    }

    #[test]
    fn test_nonexistent_environment_variable_unchanged() {
        let mut state = test_state();

        // Clear any pre-loaded folders
        state.registered_folders = crate::dialog::RegisteredFolderManager::new();

        // Ensure the variable doesn't exist
        env::remove_var("NONEXISTENT_VAR");

        // Add a registered folder with a non-existent environment variable
        state
            .registered_folders
            .add(RegisteredFolder::new("Test", "$NONEXISTENT_VAR/path"));

        // Navigate to the folder
        let result = update_state(
            &mut state,
            Transition::NavigateToRegisteredFolder { folder_index: 0 },
        );

        assert!(result.ui_changed);

        // The path should contain the unexpanded variable or be left as-is
        let location = &state.current_tab().left_pane.current_location;
        match location {
            Location::Local(path) => {
                let path_str = path.to_string_lossy();
                // The variable should either remain unexpanded or the path should be as-is
                assert!(
                    path_str.contains("NONEXISTENT_VAR") || path_str == "$NONEXISTENT_VAR/path"
                );
            }
            _ => panic!("Expected Local location"),
        }
    }

    #[test]
    fn test_register_folder_dialog_confirmation() {
        let mut state = test_state();

        // Clear any pre-loaded folders
        state.registered_folders = crate::dialog::RegisteredFolderManager::new();

        // Set current location
        let location = Location::Local(PathBuf::from("/test/folder"));
        state.current_tab_mut().left_pane.current_location = location.clone();

        // Show the register folder dialog
        state.dialogs.push(crate::dialog::Dialog::input(
            "Register Folder",
            "Enter folder name:",
            "",
        ));

        // Set the input buffer
        state.dialogs.input_buffer = "My Folder".to_string();

        // Confirm the dialog
        let result = update_state(&mut state, Transition::ConfirmDialog);

        assert!(result.ui_changed);
        assert_eq!(state.registered_folders.folders.len(), 1);
        assert_eq!(state.registered_folders.folders[0].name, "My Folder");
        assert_eq!(state.registered_folders.folders[0].path, "/test/folder");
    }

    #[test]
    fn test_registered_folder_selector_dialog_confirmation_for_navigation() {
        let mut state = test_state();

        // Clear any pre-loaded folders
        state.registered_folders = crate::dialog::RegisteredFolderManager::new();

        // Add registered folders
        state
            .registered_folders
            .add(RegisteredFolder::new("Folder1", "/path1"));
        state
            .registered_folders
            .add(RegisteredFolder::new("Folder2", "/path2"));

        // Show the selector dialog
        let folders = state.registered_folders.folders.clone();
        state
            .dialogs
            .push(crate::dialog::Dialog::registered_folder_selector(folders));

        // Confirm the dialog (should navigate to the first folder)
        let result = update_state(&mut state, Transition::ConfirmDialog);

        assert!(result.ui_changed);
        assert_eq!(result.jobs_to_start.len(), 1);

        // Verify navigation to the first folder
        let expected_location = Location::Local(PathBuf::from("/path1"));
        assert_eq!(
            state.current_tab().left_pane.current_location,
            expected_location
        );
    }

    #[test]
    fn test_registered_folder_selector_dialog_confirmation_for_move() {
        let mut state = test_state();

        // Clear any pre-loaded folders
        state.registered_folders = crate::dialog::RegisteredFolderManager::new();

        // Add a file entry to the pane
        let file_entry = FileEntryBuilder::new("file.txt")
            .path("/source/file.txt")
            .build();
        state.current_tab_mut().left_pane.entries = vec![file_entry];

        // Mark the file
        state
            .current_tab_mut()
            .left_pane
            .marking
            .mark(Location::Local(PathBuf::from("/source/file.txt")));

        // Add registered folders
        state
            .registered_folders
            .add(RegisteredFolder::new("Destination", "/dest"));

        // Show the selector dialog
        let folders = state.registered_folders.folders.clone();
        state
            .dialogs
            .push(crate::dialog::Dialog::registered_folder_selector(folders));

        // Confirm the dialog (should create a move job)
        let result = update_state(&mut state, Transition::ConfirmDialog);

        assert!(result.ui_changed);
        assert_eq!(result.jobs_to_start.len(), 1);

        // Verify a move job was created
        if let Some(job_spec) = result.jobs_to_start.first() {
            match &job_spec.kind {
                crate::job::JobKind::Move { sources, dest } => {
                    assert_eq!(sources.len(), 1);
                    assert_eq!(*dest, Location::Local(PathBuf::from("/dest")));
                }
                _ => panic!("Expected Move job"),
            }
        }
    }

    /// Content + mtime of a file, or `None` if it does not exist.
    fn file_fingerprint(
        path: &std::path::Path,
    ) -> Option<(Vec<u8>, Option<std::time::SystemTime>)> {
        let content = std::fs::read(path).ok()?;
        let mtime = std::fs::metadata(path).and_then(|m| m.modified()).ok();
        Some((content, mtime))
    }

    /// Drive the register-folder dialog to confirmation, as the user would.
    fn confirm_register_folder(state: &mut crate::state::AppState, name: &str) {
        state.current_tab_mut().left_pane.current_location =
            Location::Local(PathBuf::from("/test/folder"));
        state.dialogs.push(crate::dialog::Dialog::input(
            "Register Folder",
            "Enter folder name:",
            "",
        ));
        state.dialogs.input_buffer = name.to_string();
        update_state(state, Transition::ConfirmDialog);
    }

    /// Guard: a test-built state has no storage attached, so registering a folder must
    /// not touch the developer's real `registered_directory.json` (it used to be
    /// overwritten with `[{"name":"My Folder","path":"/test/folder"}]` on every run).
    #[test]
    fn test_register_folder_never_touches_real_config_file() {
        let real_path = crate::dialog::RegisteredFolderManager::default_path();
        let before = file_fingerprint(&real_path);

        let mut state = test_state();
        assert_eq!(state.storage, crate::state::StoragePaths::default());
        confirm_register_folder(&mut state, "Guard Folder");
        assert_eq!(state.registered_folders.folders.len(), 1);

        assert_eq!(
            file_fingerprint(&real_path),
            before,
            "registering a folder in a test modified {}",
            real_path.display()
        );
    }

    /// With storage attached, the registered folders are saved to (and only to) the
    /// injected path.
    #[test]
    fn test_register_folder_saves_to_attached_storage_path() {
        let real_path = crate::dialog::RegisteredFolderManager::default_path();
        let before = file_fingerprint(&real_path);

        let dir = crate::test_utils::temp_dir();
        let injected = dir.path().join("registered_directory.json");
        let mut state = test_state();
        state.attach_storage(crate::state::StoragePaths {
            registered_folders: Some(injected.clone()),
            session: None,
            preview_cache: None,
        });
        confirm_register_folder(&mut state, "Injected Folder");

        let saved: Vec<RegisteredFolder> =
            serde_json::from_str(&std::fs::read_to_string(&injected).unwrap()).unwrap();
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].name, "Injected Folder");
        assert_eq!(saved[0].path, "/test/folder");
        assert_eq!(file_fingerprint(&real_path), before);

        // And a fresh state attached to the same path loads them back.
        let mut reloaded = test_state();
        reloaded.attach_storage(state.storage.clone());
        assert_eq!(reloaded.registered_folders.folders.len(), 1);
    }

    /// Same guard for the session file: saving without storage attached is a no-op.
    #[test]
    fn test_save_session_without_storage_never_touches_real_session_file() {
        let real_path = crate::session::SessionState::default_path();
        let before = file_fingerprint(&real_path);

        let mut state = test_state();
        state.save_session().unwrap();
        state.restore_session().unwrap();

        assert_eq!(file_fingerprint(&real_path), before);
    }

    // --- duplicate prevention (8.12 T2) ------------------------------------------

    /// A state whose only registered folder is `name` at `path`, with nothing on disk yet.
    fn state_with_folder(name: &str, path: &str) -> (crate::state::AppState, tempfile::TempDir) {
        let dir = crate::test_utils::temp_dir();
        let mut state = test_state();
        state.attach_storage(crate::state::StoragePaths {
            registered_folders: Some(dir.path().join("registered_directory.json")),
            session: None,
            preview_cache: None,
        });
        state
            .registered_folders
            .add(RegisteredFolder::new(name, path));
        (state, dir)
    }

    fn register(
        state: &mut crate::state::AppState,
        name: &str,
        path: &str,
    ) -> crate::state::StateUpdateResult {
        update_state(
            state,
            Transition::RegisterCurrentFolder {
                name: name.to_string(),
                path: path.to_string(),
            },
        )
    }

    fn assert_duplicate(existing: &str, again: &str) {
        let (mut state, dir) = state_with_folder("First", existing);

        register(&mut state, "Second", again);

        assert_eq!(
            state.registered_folders.folders.len(),
            1,
            "{again:?} is the same folder as {existing:?}"
        );
        assert!(!dir.path().join("registered_directory.json").exists());
    }

    fn assert_distinct(existing: &str, other: &str) {
        let (mut state, dir) = state_with_folder("First", existing);

        register(&mut state, "Second", other);

        assert_eq!(
            state.registered_folders.folders.len(),
            2,
            "{other:?} is not the same folder as {existing:?}"
        );
        assert!(dir.path().join("registered_directory.json").exists());
    }

    #[test]
    fn the_same_path_under_another_name_is_not_registered_and_not_saved() {
        assert_duplicate("/test/folder", "/test/folder");
    }

    #[test]
    fn a_duplicate_is_reported_with_the_existing_name() {
        let (mut state, _dir) = state_with_folder("First", "/test/folder");

        let result = register(&mut state, "Second", "/test/folder");

        assert_eq!(
            result.task_panel_logs,
            vec!["[Folder] Already registered as \"First\" → /test/folder".to_string()]
        );
    }

    #[test]
    fn a_trailing_separator_does_not_make_a_new_folder() {
        assert_duplicate("/test/folder", "/test/folder/");
        assert_duplicate("/test/folder/", "/test/folder");
    }

    #[test]
    fn an_environment_variable_form_matches_the_expanded_form() {
        env::set_var("RWF_DUP_TEST_DIR", "/test/expanded");
        assert_duplicate("${RWF_DUP_TEST_DIR}/sub", "/test/expanded/sub");
        assert_duplicate("/test/expanded", "$env:RWF_DUP_TEST_DIR");
    }

    #[test]
    fn a_root_is_matched_and_keeps_its_separator() {
        assert_duplicate("/", "/");
        assert_distinct("/", "/test");
    }

    #[test]
    fn a_different_path_is_still_registered() {
        assert_distinct("/test/folder", "/test/folder2");
        assert_distinct("/test/folder", "/test");
    }

    #[cfg(windows)]
    #[test]
    fn windows_paths_ignore_case_and_slash_direction() {
        assert_duplicate(r"C:\Work\Project", "c:/work/project/");
        assert_duplicate(r"C:\", "c:/");
        // `C:` is the drive's current directory, not its root.
        assert_distinct(r"C:\", "C:");
    }
}
