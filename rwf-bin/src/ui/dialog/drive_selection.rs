//! Drive selection dialog rendering and input handling.
//!
//! Rendering split from dialog/mod.rs in M3 (move-only; snapshot-protected).
//! Input handling moved from dialog/mod.rs in M4 S5.

use ratatui::{layout::Rect, style::Modifier, widgets::Paragraph, Frame};

use crossterm::event::{KeyEvent, KeyModifiers};
use rwf_lib::dialog::DriveSelectionDialog;
use rwf_lib::model::SearchModel;

use crate::ui::smart_truncate;

use super::frame::{hit_status, render_selector_layout};
use super::DialogAction;

/// Handle key input: incremental search + arrow navigation.
pub(super) fn handle_input(
    dialog: &mut DriveSelectionDialog,
    key: KeyEvent,
    search: Option<&SearchModel>,
) -> DialogAction {
    let fallback = SearchModel::new();
    let search = search.unwrap_or(&fallback);
    use crossterm::event::KeyCode;
    let filtered_count = dialog.filtered_indices(search).len();
    let DriveSelectionDialog {
        selected_index,
        filter,
        ..
    } = dialog;
    match key.code {
        KeyCode::Esc => return DialogAction::Cancel,
        KeyCode::Enter => return DialogAction::Confirm,
        // Arrows only: j/k are search input.
        KeyCode::Up if key.modifiers == KeyModifiers::NONE => {
            if *selected_index > 0 {
                *selected_index -= 1;
            }
        }
        KeyCode::Down if key.modifiers == KeyModifiers::NONE => {
            if *selected_index + 1 < filtered_count {
                *selected_index += 1;
            }
        }
        KeyCode::Home => {
            *selected_index = 0;
        }
        KeyCode::End => {
            *selected_index = filtered_count.saturating_sub(1);
        }
        KeyCode::Backspace => {
            if !filter.is_empty() {
                let mut chars = filter.chars();
                chars.next_back();
                *filter = chars.as_str().to_string();
                *selected_index = 0;
            }
        }
        // Ctrl+K: clear search (also handle raw \x0b from Windows Console API)
        // Do NOT reset selected_index — cursor stays on current item.
        KeyCode::Char('k') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            filter.clear();
        }
        KeyCode::Char('\x0b') => {
            filter.clear();
        }
        // Printable chars: add to search filter (reset to top for new search)
        KeyCode::Char(c)
            if !key.modifiers.contains(KeyModifiers::CONTROL)
                && !key.modifiers.contains(KeyModifiers::ALT)
                && !key.modifiers.contains(KeyModifiers::SUPER) =>
        {
            filter.push(c);
            *selected_index = 0;
        }
        _ => {}
    }
    let count = dialog.filtered_indices(search).len();
    dialog.selected_index = dialog.selected_index.min(count.saturating_sub(1));
    DialogAction::None
}

pub(super) fn render_drive_selection_dialog(
    frame: &mut Frame,
    area: Rect,
    dialog: &DriveSelectionDialog,
    search: &SearchModel,
) {
    let base_style = crate::ui::dialog::common::DIALOG_TEXT;
    let selected_style = crate::ui::dialog::common::DIALOG_SELECTED.add_modifier(Modifier::BOLD);
    let hint_style = crate::ui::dialog::common::DIALOG_DIM;
    let loading = dialog.loading_job_id.is_some();

    let filtered = dialog.filtered_indices(search);
    let selected = dialog.selected_drive(search);
    let list = render_selector_layout(
        frame,
        area,
        &dialog.filter,
        &hit_status(filtered.len(), loading),
        "Enter: go  Esc: cancel  ↑↓: select  Bksp: del char  ^K: clear",
    );

    let item_width = usize::from(list.width);
    let list_height = usize::from(list.height);
    let selected_row = filtered
        .iter()
        .position(|&i| Some(i) == selected)
        .unwrap_or(0);
    let scroll_start = (selected_row + 1).saturating_sub(list_height);

    for (row, &index) in filtered
        .iter()
        .skip(scroll_start)
        .take(list_height)
        .enumerate()
    {
        let drive = &dialog.drives[index];
        let label = smart_truncate(&drive.display_label(), item_width.saturating_sub(2), "…");
        let style = if Some(index) == selected {
            selected_style
        } else {
            base_style
        };
        frame.render_widget(
            Paragraph::new(format!(" {}", label)).style(style),
            Rect::new(list.x, list.y + row as u16, list.width, 1),
        );
    }

    // The system drives come from a worker (a dead network drive answers only after a
    // timeout); say so under the entries that are already here.
    if loading {
        let row = filtered.len().saturating_sub(scroll_start);
        if row < list_height {
            frame.render_widget(
                Paragraph::new("  listing drives…").style(hint_style),
                Rect::new(list.x, list.y + row as u16, list.width, 1),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyCode;

    /// `j`/`k` are search input, not navigation: a search box that eats letters
    /// cannot find anything containing them (bundle `20260926-115630`).
    #[test]
    fn j_and_k_are_typed_into_the_filter() {
        let mut dialog = DriveSelectionDialog::new(Vec::new());
        for c in ['j', 'k'] {
            handle_input(
                &mut dialog,
                KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE),
                None,
            );
        }
        assert_eq!(dialog.filter, "jk");
    }
}
