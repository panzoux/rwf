//! Navigation history dialog rendering and input handling.
//!
//! Rendering split from dialog/mod.rs in M3 (move-only; snapshot-protected).
//! Input handling moved from dialog/mod.rs in M4 S5.

use ratatui::{layout::Rect, style::Modifier, widgets::Paragraph, Frame};

use crate::ui::smart_truncate;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use rwf_lib::dialog::{Dialog, DialogContent, HistoryDialogContent};
use rwf_lib::model::ui::ActivePane;
use rwf_lib::model::SearchModel;

use super::frame::{hit_status, render_selector_layout};
use super::DialogAction;

/// Rows moved by PageUp / PageDown, as in the jump dialogs.
const PAGE: usize = 10;

/// Handle key input: incremental search, `↑↓`/Home/End/Page movement,
/// Tab/`←→` switch pane, `Shift+←→` switch tab, `*` all tabs. Takes the whole
/// `Dialog` because the title follows the view.
pub(super) fn handle_input(
    dialog: &mut Dialog,
    key: KeyEvent,
    search: Option<&SearchModel>,
) -> DialogAction {
    let fallback = SearchModel::new();
    let search = search.unwrap_or(&fallback);
    let DialogContent::HistoryDialog(history) = &mut dialog.content else {
        return DialogAction::None;
    };
    let chorded = key
        .modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER);
    let last = history.filtered_rows(search).len().saturating_sub(1);
    match key.code {
        KeyCode::Esc => return DialogAction::Cancel,
        KeyCode::Enter => return DialogAction::Confirm,
        KeyCode::Left if key.modifiers == KeyModifiers::SHIFT => history.step_tab(false),
        KeyCode::Right if key.modifiers == KeyModifiers::SHIFT => history.step_tab(true),
        KeyCode::Left => history.show_side(ActivePane::Left),
        KeyCode::Right => history.show_side(ActivePane::Right),
        KeyCode::Tab => history.toggle_side(),
        KeyCode::Up => history.selected_index = history.selected_index.saturating_sub(1),
        KeyCode::Down => history.selected_index = (history.selected_index + 1).min(last),
        KeyCode::PageUp => history.selected_index = history.selected_index.saturating_sub(PAGE),
        KeyCode::PageDown => history.selected_index = (history.selected_index + PAGE).min(last),
        KeyCode::Home => history.selected_index = 0,
        KeyCode::End => history.selected_index = last,
        KeyCode::Backspace => {
            if history.filter.pop().is_some() {
                history.selected_index = 0;
            }
        }
        // Ctrl+K: clear search (also raw \x0b from the Windows Console API),
        // keeping the row as the other filterable dialogs do.
        KeyCode::Char('k') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            history.filter.clear()
        }
        KeyCode::Char('\x0b') => history.filter.clear(),
        KeyCode::Char('*') if !chorded => history.toggle_all_tabs(),
        KeyCode::Char(c) if !chorded => {
            history.filter.push(c);
            history.selected_index = 0;
        }
        _ => {}
    }
    let last = history.filtered_rows(search).len().saturating_sub(1);
    history.selected_index = history.selected_index.min(last);
    dialog.title = history.title();
    DialogAction::None
}

pub(super) fn render_history_dialog(
    frame: &mut Frame,
    area: Rect,
    history: &HistoryDialogContent,
    search: &SearchModel,
) {
    let base_style = crate::ui::dialog::common::DIALOG_TEXT;
    let selected_style = crate::ui::dialog::common::DIALOG_SELECTED.add_modifier(Modifier::BOLD);
    let current_marker_style =
        crate::ui::dialog::common::DIALOG_ACCENT_YELLOW.add_modifier(Modifier::BOLD);

    let rows = history.filtered_rows(search);
    let list = render_selector_layout(
        frame,
        area,
        &history.filter,
        &hit_status(rows.len(), false),
        "[Enter] Go [Tab/←→] Side [S-←→] Tab [*] All [Esc] Cancel",
    );

    let list_height = usize::from(list.height);
    let selected = history.selected_index.min(rows.len().saturating_sub(1));
    let scroll_start = (selected + 1).saturating_sub(list_height);

    for (row, (index, entry)) in rows
        .iter()
        .enumerate()
        .skip(scroll_start)
        .take(list_height)
        .enumerate()
    {
        let path = smart_truncate(
            &entry.location.display_path(),
            usize::from(list.width).saturating_sub(2),
            "…",
        );
        let (prefix, style) = if index == selected {
            (">", selected_style)
        } else if history.is_current_position(entry) {
            ("*", current_marker_style)
        } else {
            (" ", base_style)
        };
        frame.render_widget(
            Paragraph::new(format!("{prefix} {path}")).style(style),
            Rect::new(list.x, list.y + row as u16, list.width, 1),
        );
    }
}
