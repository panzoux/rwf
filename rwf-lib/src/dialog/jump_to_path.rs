//! Jump to Directory dialog content.

use crate::job::JobId;
use crate::model::SearchModel;
use std::collections::HashSet;

/// Deepest search `Shift+Right` reaches (a deeper configured value stays fixed).
const JUMP_DEPTH_LIMIT: usize = 8;
/// The result cap doubles per extra level, this many times at most (x32).
const JUMP_CAP_MAX_DOUBLINGS: u32 = 5;

/// Search depth of a jump dialog. The configured value is both default and minimum.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JumpDepth {
    pub depth: usize,
    pub min_depth: usize,
    pub max_depth: usize,
}

impl JumpDepth {
    pub fn new(configured: usize) -> Self {
        Self {
            depth: configured,
            min_depth: configured,
            max_depth: configured.max(JUMP_DEPTH_LIMIT),
        }
    }

    /// Move one level. Returns false (and changes nothing) at either end.
    pub fn step(&mut self, deeper: bool) -> bool {
        let next = if deeper {
            self.depth.saturating_add(1).min(self.max_depth)
        } else {
            self.depth.saturating_sub(1).max(self.min_depth)
        };
        let changed = next != self.depth;
        self.depth = next;
        changed
    }

    /// Result cap at the current depth, from the cap configured for `min_depth`.
    pub fn result_cap(&self, configured_cap: usize) -> usize {
        let doublings =
            (self.depth.saturating_sub(self.min_depth)).min(JUMP_CAP_MAX_DOUBLINGS as usize) as u32;
        configured_cap.saturating_mul(1 << doublings)
    }
}

#[derive(Debug, Clone)]
pub struct JumpToPathDialog {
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
    /// Search depth shown in the title and used by the disk walk
    pub depth: JumpDepth,
    /// Current AND-filtered subset of candidates
    pub suggestions: Vec<String>,
    /// Currently selected suggestion index
    pub selected_index: usize,
    /// Root path for recursive search and relative-path fallback
    pub search_root: String,
    /// Background job collecting more candidates; None when done
    pub loading_job_id: Option<JobId>,
}

impl JumpToPathDialog {
    pub fn new(search_root: String, candidates: Vec<String>, depth: usize) -> Self {
        let suggestions = candidates.clone();
        Self {
            query: String::new(),
            cursor_pos: 0,
            scroll_pos: 0,
            base_candidates: candidates.clone(),
            depth: JumpDepth::new(depth),
            candidates,
            suggestions,
            selected_index: 0,
            search_root,
            loading_job_id: None,
        }
    }

    /// Replace the previous walk's results with `found`, keeping the base candidates.
    pub fn apply_collected(&mut self, found: &[(String, bool)], search: &SearchModel) {
        self.candidates = merge_collected(&self.base_candidates, found);
        let selected = self.suggestions.get(self.selected_index).cloned();
        self.suggestions = search.filter_paths(&self.candidates, &self.query);
        self.selected_index = reselect(&self.suggestions, selected, self.selected_index);
    }
}

/// `base` followed by the paths of `found` that are not already in it.
pub(super) fn merge_collected(base: &[String], found: &[(String, bool)]) -> Vec<String> {
    let mut seen: HashSet<&str> = base.iter().map(String::as_str).collect();
    let mut merged = base.to_vec();
    merged.extend(
        found
            .iter()
            .filter(|(path, _)| seen.insert(path.as_str()))
            .map(|(path, _)| path.clone()),
    );
    merged
}

/// Index of `selected` in the new list, else the old index clamped to it.
pub(super) fn reselect(suggestions: &[String], selected: Option<String>, old: usize) -> usize {
    selected
        .and_then(|path| suggestions.iter().position(|s| *s == path))
        .unwrap_or_else(|| old.min(suggestions.len().saturating_sub(1)))
}
