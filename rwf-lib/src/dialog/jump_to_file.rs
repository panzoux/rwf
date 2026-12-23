//! Jump to File dialog content.

use super::jump_to_path::{merge_collected, reselect};
use super::JumpDepth;
use crate::job::JobId;
use crate::model::SearchModel;

#[derive(Debug, Clone)]
pub struct JumpToFileDialog {
    /// Current search query
    pub query: String,
    /// Cursor position in the query (in character count, not bytes)
    pub cursor_pos: usize,
    /// Horizontal scroll position for the query field
    pub scroll_pos: usize,
    /// `base_candidates` plus what the last finished disk walk found
    pub candidates: Vec<String>,
    /// Candidates known when the dialog opened; every walk's results are added to these
    pub base_candidates: Vec<String>,
    /// Which of `base_candidates` are directories
    pub base_dir_paths: std::collections::HashSet<String>,
    /// Search depth shown in the title and used by the disk walk
    pub depth: JumpDepth,
    /// Current AND-filtered subset of candidates
    pub suggestions: Vec<String>,
    /// Which of `candidates` are directories, so the renderer can mark them with a
    /// trailing `/` without stat-ing anything. A set rather than a parallel vector
    /// because `suggestions` is a filtered subset that is rebuilt on every keystroke.
    pub dir_paths: std::collections::HashSet<String>,
    /// Currently selected suggestion index
    pub selected_index: usize,
    /// Root path for recursive search and relative-path fallback
    pub search_root: String,
    /// Background job collecting more candidates; None when done
    pub loading_job_id: Option<JobId>,
}

impl JumpToFileDialog {
    pub fn new(search_root: String, candidates: Vec<String>, depth: usize) -> Self {
        let suggestions = candidates.clone();
        Self {
            query: String::new(),
            cursor_pos: 0,
            scroll_pos: 0,
            base_candidates: candidates.clone(),
            base_dir_paths: std::collections::HashSet::new(),
            depth: JumpDepth::new(depth),
            candidates,
            suggestions,
            dir_paths: std::collections::HashSet::new(),
            selected_index: 0,
            search_root,
            loading_job_id: None,
        }
    }

    /// Replace the previous walk's results with `found`, keeping the base candidates.
    pub fn apply_collected(&mut self, found: &[(String, bool)], search: &SearchModel) {
        self.candidates = merge_collected(&self.base_candidates, found);
        self.dir_paths = self.base_dir_paths.clone();
        self.dir_paths.extend(
            found
                .iter()
                .filter(|(_, is_dir)| *is_dir)
                .map(|(path, _)| path.clone()),
        );
        let selected = self.suggestions.get(self.selected_index).cloned();
        self.suggestions = search.filter_paths(&self.candidates, &self.query);
        self.selected_index = reselect(&self.suggestions, selected, self.selected_index);
    }
}
