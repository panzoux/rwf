//! Drive selection dialog content.

use crate::job::JobId;
use crate::model::drive::DriveInfo;
use crate::model::SearchModel;

#[derive(Debug, Clone)]
pub struct DriveSelectionDialog {
    pub drives: Vec<DriveInfo>,
    pub selected_index: usize,
    pub filter: String,
    /// The `ListDrives` job whose drives are still to be appended; `None` once they
    /// have arrived (or for a dialog built with its full list).
    pub loading_job_id: Option<JobId>,
}

impl DriveSelectionDialog {
    pub fn new(drives: Vec<DriveInfo>) -> Self {
        Self {
            drives,
            selected_index: 0,
            filter: String::new(),
            loading_job_id: None,
        }
    }
}

impl DriveSelectionDialog {
    /// Indices into `drives` of the rows the filter leaves, in display order.
    pub fn filtered_indices(&self, search: &SearchModel) -> Vec<usize> {
        self.drives
            .iter()
            .enumerate()
            .filter(|(_, d)| {
                search.matches_query(&format!("{} {}", d.display_label(), d.path), &self.filter)
            })
            .map(|(i, _)| i)
            .collect()
    }

    /// Index into `drives` of the highlighted row: the one drawn as selected
    /// and the one `Enter` / `Delete` act on.
    pub fn selected_drive(&self, search: &SearchModel) -> Option<usize> {
        super::highlighted(&self.filtered_indices(search), self.selected_index)
    }
}
