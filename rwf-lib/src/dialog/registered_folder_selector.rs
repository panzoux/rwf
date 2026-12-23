//! Registered folder selector dialog content.

use super::RegisteredFolder;
use crate::model::SearchModel;

#[derive(Debug, Clone)]
pub struct RegisteredFolderSelectorContent {
    pub folders: Vec<RegisteredFolder>,
    pub filter: String,
    pub selected_index: usize,
}

impl RegisteredFolderSelectorContent {
    pub fn new(folders: Vec<RegisteredFolder>) -> Self {
        Self {
            folders,
            filter: String::new(),
            selected_index: 0,
        }
    }
}

impl RegisteredFolderSelectorContent {
    /// Indices into `folders` of the rows the filter leaves, in display order.
    pub fn filtered_indices(&self, search: &SearchModel) -> Vec<usize> {
        self.folders
            .iter()
            .enumerate()
            .filter(|(_, f)| search.matches_query(&format!("{} {}", f.name, f.path), &self.filter))
            .map(|(i, _)| i)
            .collect()
    }

    /// Index into `folders` of the highlighted row: the one drawn as selected
    /// and the one `Enter` / `Delete` act on.
    pub fn selected_folder(&self, search: &SearchModel) -> Option<usize> {
        super::highlighted(&self.filtered_indices(search), self.selected_index)
    }
}
