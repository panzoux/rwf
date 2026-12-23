//! Custom function selector and menu rendering and input handling.
//!
//! Rendering split from dialog/mod.rs in M3 (move-only; snapshot-protected).
//! Input handling moved from dialog/mod.rs in M4 S5.

use ratatui::{
    layout::Rect,
    style::Modifier,
    text::{Line, Span},
    widgets::Paragraph,
    Frame,
};
use unicode_width::UnicodeWidthStr;

use crate::ui::smart_truncate;
use crate::ui::unicode_utils::{pad_to_width, truncate_to_width};

use crossterm::event::{KeyEvent, KeyModifiers};
use rwf_lib::custom_function::MenuItem;
use rwf_lib::dialog::{CustomFunctionMenuDialog, CustomFunctionSelectorContent};
use rwf_lib::model::SearchModel;

use super::frame::{hit_status, render_selector_layout};
use super::DialogAction;

/// Blank columns between a menu item's name and its description.
const MENU_GUTTER: usize = 2;

/// A description column narrower than this is dropped rather than truncated to
/// noise — names alone must stay readable on a narrow terminal. A column wide
/// enough for every description is always shown, however narrow.
const MIN_DESCRIPTION_COLUMNS: usize = 20;

/// Display widths of the name column and of the widest description, over the
/// selectable items (separators contribute neither).
fn menu_column_widths(items: &[MenuItem]) -> (usize, usize) {
    let selectable = || items.iter().filter(|i| i.is_selectable());
    let name_w = selectable().map(|i| i.name.width()).max().unwrap_or(0);
    let desc_w = selectable()
        .filter_map(|i| i.description.as_deref())
        .map(|d| d.width())
        .max()
        .unwrap_or(0);
    (name_w, desc_w)
}

/// Display width of the widest menu row as it would render with room to spare:
/// the name column, plus the gutter and description column when any item has a
/// description. Drives the dialog's width so the box and the rows agree.
pub(super) fn menu_content_width(items: &[MenuItem]) -> usize {
    match menu_column_widths(items) {
        (name_w, 0) => name_w,
        (name_w, desc_w) => name_w + MENU_GUTTER + desc_w,
    }
}

/// Handle key input for the Custom Function Selector: incremental search + arrow navigation.
pub(super) fn handle_selector_input(
    dialog: &mut CustomFunctionSelectorContent,
    key: KeyEvent,
    search: Option<&SearchModel>,
) -> DialogAction {
    let fallback = SearchModel::new();
    let search = search.unwrap_or(&fallback);
    use crossterm::event::KeyCode;
    let filtered_count = dialog.filtered_indices(search).len();
    let selected = dialog.selected_function(search);
    let CustomFunctionSelectorContent {
        functions,
        selected_index,
        filter,
        ..
    } = dialog;
    match key.code {
        KeyCode::Esc => return DialogAction::Cancel,
        KeyCode::Enter => {
            if let Some(func) = selected.map(|i| &functions[i]) {
                if func.is_menu() {
                    let title = func.name.clone();
                    let items = func.menu_items().to_vec();
                    return DialogAction::OpenMenu { title, items };
                }
            }
            return DialogAction::Confirm;
        }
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
        KeyCode::Char('k') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            filter.clear();
        }
        KeyCode::Char('\x0b') => {
            filter.clear();
        }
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

/// Handle key input for the Custom Function Menu: second-level menu with separator
/// skipping and char-jump.
pub(super) fn handle_menu_input(
    dialog: &mut CustomFunctionMenuDialog,
    key: KeyEvent,
) -> DialogAction {
    let CustomFunctionMenuDialog {
        items,
        selected_index,
    } = dialog;
    use crossterm::event::KeyCode;
    match key.code {
        KeyCode::Esc => return DialogAction::Cancel,
        KeyCode::Enter => return DialogAction::Confirm,
        KeyCode::Up | KeyCode::Char('k') if key.modifiers == KeyModifiers::NONE => {
            let mut idx = *selected_index;
            loop {
                if idx == 0 {
                    break;
                }
                idx -= 1;
                if items[idx].is_selectable() {
                    *selected_index = idx;
                    break;
                }
            }
        }
        KeyCode::Down | KeyCode::Char('j') if key.modifiers == KeyModifiers::NONE => {
            let mut idx = *selected_index;
            loop {
                if idx + 1 >= items.len() {
                    break;
                }
                idx += 1;
                if items[idx].is_selectable() {
                    *selected_index = idx;
                    break;
                }
            }
        }
        KeyCode::Home => {
            for (i, item) in items.iter().enumerate() {
                if item.is_selectable() {
                    *selected_index = i;
                    break;
                }
            }
        }
        KeyCode::End => {
            for (i, item) in items.iter().enumerate().rev() {
                if item.is_selectable() {
                    *selected_index = i;
                    break;
                }
            }
        }
        KeyCode::Char(c) if key.modifiers == KeyModifiers::NONE => {
            // Jump to next selectable item whose name starts with c (case-insensitive)
            let lower = c.to_lowercase().next().unwrap_or(c);
            let start = *selected_index + 1;
            let wrap_iter = (start..items.len()).chain(0..start);
            for i in wrap_iter {
                let item = &items[i];
                if item.is_selectable() && item.name.to_lowercase().starts_with(lower) {
                    *selected_index = i;
                    break;
                }
            }
        }
        _ => {}
    }
    DialogAction::None
}

pub(super) fn render_custom_function_selector(
    frame: &mut Frame,
    area: Rect,
    dialog: &CustomFunctionSelectorContent,
    search: &SearchModel,
) {
    let base_style = crate::ui::dialog::common::DIALOG_TEXT;
    let selected_style = crate::ui::dialog::common::DIALOG_SELECTED.add_modifier(Modifier::BOLD);
    let hint_style = crate::ui::dialog::common::DIALOG_DIM;

    let filtered = dialog.filtered_indices(search);
    let selected = dialog.selected_function(search);
    let list = render_selector_layout(
        frame,
        area,
        &dialog.filter,
        &hit_status(filtered.len(), false),
        "[Enter] Execute  [Esc] Cancel",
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
        let func = &dialog.functions[index];
        // Built-in / user tag, right-aligned in its own column (Phase 7.26).
        let tag = dialog
            .origins
            .get(&func.name)
            .map(|o| format!(" {:>8}", o.label()))
            .unwrap_or_default();
        let name_w = item_width.saturating_sub(2 + tag.width());
        let label = if let Some(desc) = &func.description {
            let desc_w = name_w.saturating_sub(func.name.width() + 3);
            if desc_w > 4 {
                pad_to_width(
                    &format!("{}  {}", func.name, smart_truncate(desc, desc_w, "…")),
                    name_w,
                )
            } else {
                smart_truncate(&func.name, name_w, "…")
            }
        } else {
            smart_truncate(&func.name, name_w, "…")
        };
        let is_selected = Some(index) == selected;
        let style = if is_selected {
            selected_style
        } else {
            base_style
        };
        let tag_style = if is_selected { style } else { hint_style };
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(format!(" {}", pad_to_width(&label, name_w)), style),
                Span::styled(tag, tag_style),
            ]))
            .style(style),
            Rect::new(list.x, list.y + row as u16, list.width, 1),
        );
    }
}

pub(super) fn render_custom_function_menu(
    frame: &mut Frame,
    area: Rect,
    items: &[rwf_lib::custom_function::MenuItem],
    selected_index: usize,
) {
    let base_style = crate::ui::dialog::common::DIALOG_TEXT;
    let selected_style = crate::ui::dialog::common::DIALOG_SELECTED.add_modifier(Modifier::BOLD);
    let sep_style = crate::ui::dialog::common::DIALOG_DIM;
    let hint_style = crate::ui::dialog::common::DIALOG_DIM;
    let desc_style = crate::ui::dialog::common::DIALOG_DIM;
    let selected_desc_style =
        crate::ui::dialog::common::DIALOG_SELECTED_DIM.remove_modifier(Modifier::BOLD);

    // item_width = inner width - 4 (2 left-indent + 2 right-margin for items)
    let item_width = area.width.saturating_sub(4) as usize;

    // Two columns: name, then the description in whatever room is left after the
    // leading space, the name column and the gutter.
    let (name_w, desc_w) = menu_column_widths(items);
    let desc_room = item_width.saturating_sub(1 + name_w + MENU_GUTTER);
    let show_desc = desc_w > 0 && (desc_room >= desc_w || desc_room >= MIN_DESCRIPTION_COLUMNS);

    // Hint at offset+1 with full inner width-2 — avoids the 1-char right clip from offset+2
    let hint_y = area.y + area.height.saturating_sub(1);
    frame.render_widget(
        Paragraph::new("[Enter] Execute  [Esc] Close").style(hint_style),
        Rect::new(area.x + 1, hint_y, area.width.saturating_sub(2), 1),
    );

    let list_height = area.height.saturating_sub(1) as usize;
    let scroll_start = if selected_index >= list_height {
        selected_index + 1 - list_height
    } else {
        0
    };

    for row in 0..list_height {
        let ii = scroll_start + row;
        if ii >= items.len() {
            break;
        }
        let item = &items[ii];
        if item.is_separator() {
            // Separator spans item_width
            let sep = "─".repeat(item_width.saturating_sub(1));
            frame.render_widget(
                Paragraph::new(sep).style(sep_style),
                Rect::new(area.x + 2, area.y + row as u16, item_width as u16, 1),
            );
        } else {
            // Names are not truncated: the dialog is sized to fit the longest one.
            let (style, item_desc_style) = if ii == selected_index {
                (selected_style, selected_desc_style)
            } else {
                (base_style, desc_style)
            };
            let line = match item.description.as_deref() {
                Some(desc) if show_desc => Line::from(vec![
                    Span::raw(format!(" {}", pad_to_width(&item.name, name_w))),
                    Span::raw(" ".repeat(MENU_GUTTER)),
                    Span::styled(truncate_to_width(desc, desc_room, "…"), item_desc_style),
                ]),
                _ => Line::from(format!(" {}", item.name)),
            };
            frame.render_widget(
                Paragraph::new(line).style(style),
                Rect::new(area.x + 2, area.y + row as u16, item_width as u16, 1),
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
        let mut dialog = CustomFunctionSelectorContent::new(Vec::new());
        for c in ['j', 'k'] {
            handle_selector_input(
                &mut dialog,
                KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE),
                None,
            );
        }
        assert_eq!(dialog.filter, "jk");
    }

    /// Japanese names and descriptions must not push the right-hand
    /// built-in / user tag column around.
    #[test]
    fn selector_tag_column_stays_aligned_with_japanese_text() {
        use ratatui::{backend::TestBackend, Terminal};
        use rwf_lib::custom_function::CustomFunction;
        use rwf_lib::model::config_origin::ConfigOrigin;

        let functions: Vec<CustomFunction> = [
            ("Open editor", "Open the file in an editor"),
            ("Edit", "選択したファイルをエディタで開く"),
            (
                "圧縮する",
                "選択したファイルをまとめて圧縮して日付の付いた名前にする",
            ),
        ]
        .iter()
        .map(|(name, description)| {
            serde_json::from_value(serde_json::json!({
                "Name": name,
                "Command": "x",
                "Description": description,
            }))
            .expect("custom function")
        })
        .collect();
        let origins = functions
            .iter()
            .map(|f| (f.name.clone(), ConfigOrigin::User))
            .collect();

        let mut dialog = CustomFunctionSelectorContent::new(functions.clone());
        dialog.origins = origins;
        let mut terminal = Terminal::new(TestBackend::new(60, 8)).expect("terminal");
        terminal
            .draw(|frame| {
                let area = frame.area();
                render_custom_function_selector(frame, area, &dialog, &SearchModel::new())
            })
            .expect("draw");
        let buf = terminal.backend().buffer();
        let tag_columns: Vec<u16> = (2..2 + functions.len() as u16)
            .map(|y| {
                (0..buf.area.width - 3)
                    .find(|&x| {
                        "user"
                            .chars()
                            .zip(x..)
                            .all(|(c, x)| buf[(x, y)].symbol() == c.to_string())
                    })
                    .expect("tag on the row")
            })
            .collect();
        assert!(
            tag_columns.iter().all(|&x| x == tag_columns[0]),
            "tag column x per row: {tag_columns:?}"
        );
    }

    /// A Japanese name is measured in columns (8), not bytes (12), so the
    /// description beside it is not cut short while there is still room.
    #[test]
    fn selector_japanese_name_does_not_shorten_the_description() {
        use ratatui::{backend::TestBackend, Terminal};
        use rwf_lib::custom_function::CustomFunction;

        let functions: Vec<CustomFunction> = vec![serde_json::from_value(serde_json::json!({
            "Name": "圧縮する",
            "Command": "x",
            "Description": "abcdefghijklmnopqrstuvwxy",
        }))
        .expect("custom function")];

        let dialog = CustomFunctionSelectorContent::new(functions);
        let mut terminal = Terminal::new(TestBackend::new(44, 4)).expect("terminal");
        terminal
            .draw(|frame| {
                let area = frame.area();
                render_custom_function_selector(frame, area, &dialog, &SearchModel::new())
            })
            .expect("draw");
        let buf = terminal.backend().buffer();
        let row: String = (0..buf.area.width).map(|x| buf[(x, 2)].symbol()).collect();
        assert!(row.contains("abcdefghijklmnopqrstuvwxy"), "row: {row}");
    }
}
