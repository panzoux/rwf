//! Custom function selector dialog content.

use crate::custom_function::CustomFunction;
use crate::model::SearchModel;

#[derive(Debug, Clone)]
pub struct CustomFunctionSelectorContent {
    pub functions: Vec<CustomFunction>,
    pub filter: String,
    pub selected_index: usize,
    /// Built-in or user, by function name (Phase 7.26). Empty = show no marker.
    pub origins: std::collections::HashMap<String, crate::model::config_origin::ConfigOrigin>,
}

impl CustomFunctionSelectorContent {
    pub fn new(functions: Vec<CustomFunction>) -> Self {
        Self {
            functions,
            filter: String::new(),
            selected_index: 0,
            origins: std::collections::HashMap::new(),
        }
    }
}

impl CustomFunctionSelectorContent {
    /// Indices into `functions` of the rows the filter leaves, in display order.
    pub fn filtered_indices(&self, search: &SearchModel) -> Vec<usize> {
        self.functions
            .iter()
            .enumerate()
            .filter(|(_, f)| {
                search.matches_query(
                    &format!("{} {}", f.name, f.description.as_deref().unwrap_or("")),
                    &self.filter,
                )
            })
            .map(|(i, _)| i)
            .collect()
    }

    /// Index into `functions` of the highlighted row: the one drawn as selected
    /// and the one `Enter` / `Delete` act on.
    pub fn selected_function(&self, search: &SearchModel) -> Option<usize> {
        super::highlighted(&self.filtered_indices(search), self.selected_index)
    }
}
