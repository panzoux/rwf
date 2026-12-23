//! Navigation history dialog content.
//!
//! The dialog holds a copy of every tab's history, taken when it was opened.
//! What is listed, what is highlighted and what `Enter` does all come from
//! [`HistoryDialogContent::filtered_rows`], so they cannot disagree.

use std::collections::HashSet;

use crate::model::ui::ActivePane;
use crate::model::{Location, SearchModel};

/// One pane's history, oldest first.
#[derive(Debug, Clone, Default)]
pub struct HistoryPane {
    pub entries: Vec<Location>,
    /// The entry that is the pane's current position.
    pub current_pos: usize,
}

/// The histories of one tab.
#[derive(Debug, Clone, Default)]
pub struct HistoryTab {
    pub left: HistoryPane,
    pub right: HistoryPane,
}

impl HistoryTab {
    fn pane(&self, side: ActivePane) -> &HistoryPane {
        match side {
            ActivePane::Left => &self.left,
            ActivePane::Right => &self.right,
        }
    }
}

/// One listed entry and where it came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HistoryRow<'a> {
    pub location: &'a Location,
    pub tab: usize,
    pub side: ActivePane,
    /// Position in that pane's `entries`, whatever the filter hides.
    pub index: usize,
}

/// What `Enter` on the highlighted row does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HistoryTarget {
    /// Move within the history of a pane of the current tab.
    HistoryIndex { pane: ActivePane, index: usize },
    /// Go to a location of another tab or of the all-tabs view.
    Location(Location),
}

#[derive(Debug, Clone)]
pub struct HistoryDialogContent {
    pub tabs: Vec<HistoryTab>,
    /// The tab that was active when the dialog was opened.
    pub current_tab: usize,
    /// The pane that was active then; the all-tabs view lists it first.
    pub opened_side: ActivePane,
    pub shown_tab: usize,
    pub shown_side: ActivePane,
    pub all_tabs: bool,
    pub filter: String,
    /// Row of [`Self::filtered_rows`]; row 0 is drawn at the top.
    pub selected_index: usize,
}

impl HistoryDialogContent {
    pub fn new(tabs: Vec<HistoryTab>, current_tab: usize, active_pane: ActivePane) -> Self {
        let mut content = Self {
            tabs,
            current_tab,
            opened_side: active_pane,
            shown_tab: current_tab,
            shown_side: active_pane,
            all_tabs: false,
            filter: String::new(),
            selected_index: 0,
        };
        // Start on the current location.
        content.selected_index = content.tabs.get(current_tab).map_or(0, |tab| {
            let pane = tab.pane(active_pane);
            pane.entries
                .len()
                .saturating_sub(1)
                .saturating_sub(pane.current_pos)
        });
        content
    }

    /// The listed rows, newest first: one pane's history, or with `all_tabs`
    /// every pane's (the current tab first, the opened side first) with each
    /// path once.
    pub fn filtered_rows(&self, search: &SearchModel) -> Vec<HistoryRow<'_>> {
        let panes: Vec<(usize, ActivePane)> = if self.all_tabs {
            let sides = [self.opened_side, other_side(self.opened_side)];
            std::iter::once(self.current_tab)
                .chain((0..self.tabs.len()).filter(|&t| t != self.current_tab))
                .flat_map(|tab| sides.map(|side| (tab, side)))
                .collect()
        } else {
            vec![(self.shown_tab, self.shown_side)]
        };

        let mut seen = HashSet::new();
        let mut rows = Vec::new();
        for (tab, side) in panes {
            let Some(history) = self.tabs.get(tab) else {
                continue;
            };
            for (index, location) in history.pane(side).entries.iter().enumerate().rev() {
                let path = location.display_path();
                if !search.matches_query(&path, &self.filter) {
                    continue;
                }
                if self.all_tabs && !seen.insert(path) {
                    continue;
                }
                rows.push(HistoryRow {
                    location,
                    tab,
                    side,
                    index,
                });
            }
        }
        rows
    }

    /// The row drawn as selected and the one `Enter` acts on.
    pub fn highlighted_row(&self, search: &SearchModel) -> Option<HistoryRow<'_>> {
        let rows = self.filtered_rows(search);
        rows.get(self.selected_index.min(rows.len().saturating_sub(1)))
            .copied()
    }

    /// Whether `row` is where its pane is now (in the all-tabs view: where the
    /// pane the dialog was opened from is).
    pub fn is_current_position(&self, row: &HistoryRow<'_>) -> bool {
        let pane_matches =
            !self.all_tabs || (row.tab == self.current_tab && row.side == self.opened_side);
        pane_matches
            && self
                .tabs
                .get(row.tab)
                .is_some_and(|tab| tab.pane(row.side).current_pos == row.index)
    }

    pub fn enter_target(&self, search: &SearchModel) -> Option<HistoryTarget> {
        let row = self.highlighted_row(search)?;
        Some(if !self.all_tabs && row.tab == self.current_tab {
            HistoryTarget::HistoryIndex {
                pane: row.side,
                index: row.index,
            }
        } else {
            HistoryTarget::Location(row.location.clone())
        })
    }

    /// The most rows any view can list.
    pub fn max_rows(&self) -> usize {
        self.tabs
            .iter()
            .map(|t| t.left.entries.len() + t.right.entries.len())
            .sum()
    }

    /// Show the other pane of the shown tab. Nothing in the all-tabs view.
    pub fn show_side(&mut self, side: ActivePane) {
        if !self.all_tabs && side != self.shown_side {
            self.shown_side = side;
            self.selected_index = 0;
        }
    }

    pub fn toggle_side(&mut self) {
        self.show_side(other_side(self.shown_side));
    }

    /// Show the next or previous tab, wrapping round; leaves the all-tabs view.
    pub fn step_tab(&mut self, forward: bool) {
        let count = self.tabs.len();
        if count == 0 {
            return;
        }
        let step = if forward { 1 } else { count - 1 };
        let tab = (self.shown_tab + step) % count;
        if self.all_tabs || tab != self.shown_tab {
            self.all_tabs = false;
            self.shown_tab = tab;
            self.selected_index = 0;
        }
    }

    pub fn toggle_all_tabs(&mut self) {
        self.all_tabs = !self.all_tabs;
        self.selected_index = 0;
    }

    /// Dialog title for the current view.
    pub fn title(&self) -> String {
        if self.all_tabs {
            return "History [All tabs]".to_string();
        }
        let side = match self.shown_side {
            ActivePane::Left => "Left",
            ActivePane::Right => "Right",
        };
        format!("History [Tab {} | {side}]", self.shown_tab + 1)
    }
}

fn other_side(side: ActivePane) -> ActivePane {
    match side {
        ActivePane::Left => ActivePane::Right,
        ActivePane::Right => ActivePane::Left,
    }
}
