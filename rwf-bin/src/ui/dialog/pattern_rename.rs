//! Pattern rename dialog rendering and input handling.
//!
//! Rendering split from dialog/mod.rs in M3 (move-only; snapshot-protected).
//! Input handling moved from dialog/mod.rs in M4 S5.

use ratatui::{
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
    Frame,
};

use crate::ui::smart_truncate;
use crate::ui::unicode_utils::slice_columns;
use unicode_width::UnicodeWidthStr;

use crossterm::event::{KeyEvent, KeyModifiers};
use rwf_lib::dialog::PatternRenameContent;

use super::DialogAction;

/// Width of the dialog on a screen of `screen_width` columns.
pub(super) fn dialog_width(screen_width: u16) -> u16 {
    ((screen_width * 80) / 100)
        .max(40)
        .min(screen_width.saturating_sub(2))
}

/// Columns one file name gets in the preview list, in a dialog interior `width` wide.
fn name_columns(width: usize, preview_mode: u8) -> usize {
    match preview_mode {
        0 => width.saturating_sub(5) / 2, // 2=indicator+space, 3=" ║ "
        _ => width.saturating_sub(2),
    }
}

/// The scroll at which the end of the longest shown name reaches the right edge.
fn max_horizontal_scroll(
    preview: &[(String, String)],
    show_all: bool,
    preview_mode: u8,
    name_columns: usize,
) -> usize {
    preview
        .iter()
        .filter(|(original, renamed)| show_all || original != renamed)
        .map(|(original, renamed)| match preview_mode {
            0 => original.width().max(renamed.width()),
            1 => renamed.width(),
            _ => original.width(),
        })
        .max()
        .unwrap_or(0)
        .saturating_sub(name_columns)
}

/// First text column to show, and the cursor's column in the box, all in display
/// columns: `scroll` moved as little as needed to keep the cursor in a box `width` wide.
fn textbox_view(text: &str, cursor: usize, scroll: usize, width: usize) -> (usize, usize) {
    let before: String = text.chars().take(cursor).collect();
    let cursor_col = before.width();
    // The cursor may stand one column past the end of the text.
    let last_useful = (text.width() + 1).saturating_sub(width);
    let scroll = scroll
        .min(last_useful)
        .min(cursor_col)
        .max((cursor_col + 1).saturating_sub(width));
    (scroll, cursor_col - scroll)
}

/// Handle key input: Find/Replace textboxes + Alt+R/S flag toggles + preview scroll.
pub(super) fn handle_input(dialog: &mut PatternRenameContent, key: KeyEvent) -> DialogAction {
    let screen_width = crossterm::terminal::size().map_or(80, |(w, _)| w);
    let interior = dialog_width(screen_width).saturating_sub(2) as usize;
    handle_input_in(dialog, key, interior)
}

/// [`handle_input`] for a dialog interior `width` columns wide.
fn handle_input_in(dialog: &mut PatternRenameContent, key: KeyEvent, width: usize) -> DialogAction {
    let PatternRenameContent {
        find,
        find_cursor_pos,
        find_scroll_pos,
        replace,
        replace_cursor_pos,
        replace_scroll_pos,
        use_regex,
        case_sensitive,
        focused_field,
        preview_scroll,
        preview_horizontal_scroll,
        preview,
        error_message,
        preview_mode,
        show_all,
    } = dialog;
    use crate::ui::text_input::{TextInput, TextInputAction};
    use crossterm::event::KeyCode;

    // Alt+R → toggle regex mode
    if key.modifiers.contains(KeyModifiers::ALT) && key.code == KeyCode::Char('r') {
        *use_regex = !*use_regex;
        *error_message = None;
        return DialogAction::PatternChanged;
    }
    // Alt+S → toggle case sensitive
    if key.modifiers.contains(KeyModifiers::ALT) && key.code == KeyCode::Char('s') {
        *case_sensitive = !*case_sensitive;
        *error_message = None;
        return DialogAction::PatternChanged;
    }
    // Alt+P → cycle preview mode: 0=SIDE-BY-SIDE → 1=Preview → 2=Original → 0
    if key.modifiers.contains(KeyModifiers::ALT) && key.code == KeyCode::Char('p') {
        *preview_mode = (*preview_mode + 1) % 3;
        *preview_scroll = 0;
        *preview_horizontal_scroll = 0;
        return DialogAction::None;
    }
    // Alt+A → toggle show_all (MATCHES ↔ All)
    if key.modifiers.contains(KeyModifiers::ALT) && key.code == KeyCode::Char('a') {
        *show_all = !*show_all;
        *preview_scroll = 0;
        return DialogAction::None;
    }

    // Tab / BackTab: cycle find(0) → replace(1) → filelist(2) → find(0)
    if key.code == KeyCode::Tab {
        if key.modifiers.contains(KeyModifiers::SHIFT) {
            *focused_field = if *focused_field == 0 {
                2
            } else {
                *focused_field - 1
            };
        } else {
            *focused_field = (*focused_field + 1) % 3;
        }
        return DialogAction::None;
    }
    if key.code == KeyCode::BackTab {
        *focused_field = if *focused_field == 0 {
            2
        } else {
            *focused_field - 1
        };
        return DialogAction::None;
    }

    if key.code == KeyCode::Esc {
        return DialogAction::Cancel;
    }
    if key.code == KeyCode::Enter {
        // Detect duplicate target names before executing
        let mut seen = std::collections::HashSet::new();
        let has_collision = preview
            .iter()
            .any(|(orig, new_name)| orig != new_name && !seen.insert(new_name.clone()));
        if has_collision {
            *error_message = Some("Multiple files would be renamed to the same name".to_string());
            return DialogAction::None;
        }
        return DialogAction::Confirm;
    }

    // Up/Down: always scroll the preview list (regardless of focused field)
    // Cap at filtered_count-1 so Down never goes past the last item
    let filtered_count = if *show_all {
        preview.len()
    } else {
        preview.iter().filter(|(a, b)| a != b).count()
    };
    let scroll_max = filtered_count.saturating_sub(1);
    if key.code == KeyCode::Up && key.modifiers == KeyModifiers::NONE {
        *preview_scroll = preview_scroll.saturating_sub(1);
        return DialogAction::None;
    }
    if key.code == KeyCode::Down && key.modifiers == KeyModifiers::NONE {
        *preview_scroll = (*preview_scroll + 1).min(scroll_max);
        return DialogAction::None;
    }

    // Page Up/Down scrolls the preview list
    if key.code == KeyCode::PageUp {
        *preview_scroll = preview_scroll.saturating_sub(5);
        return DialogAction::None;
    }
    if key.code == KeyCode::PageDown {
        *preview_scroll = (*preview_scroll + 5).min(scroll_max);
        return DialogAction::None;
    }

    // When filelist (2) is focused: Left/Right scroll horizontally, Ctrl+Left/Right jumps
    if *focused_field == 2 {
        let max = max_horizontal_scroll(
            preview,
            *show_all,
            *preview_mode,
            name_columns(width, *preview_mode),
        );
        let scroll = (*preview_horizontal_scroll).min(max);
        *preview_horizontal_scroll = match (key.code, key.modifiers) {
            (KeyCode::Left, KeyModifiers::NONE) => scroll.saturating_sub(1),
            (KeyCode::Right, KeyModifiers::NONE) => (scroll + 1).min(max),
            (KeyCode::Left, m) if m.contains(KeyModifiers::CONTROL) => 0,
            (KeyCode::Right, m) if m.contains(KeyModifiers::CONTROL) => max,
            _ => scroll,
        };
        return DialogAction::None;
    }

    // Text editing for focused textbox (0 or 1)
    if *focused_field == 0 || *focused_field == 1 {
        let (text, cursor, scroll) = if *focused_field == 0 {
            (find as &mut String, find_cursor_pos, find_scroll_pos)
        } else {
            (
                replace as &mut String,
                replace_cursor_pos,
                replace_scroll_pos,
            )
        };
        let mut ti = TextInput::new(Some(text.clone()), rwf_lib::config::EditMode::Emacs);
        ti.set_original_text(text.clone());
        ti.set_cursor(*cursor);
        ti.set_scroll(*scroll);
        let action = ti.handle_input(&key);
        let new_text = ti.text().to_string();
        let changed = new_text != *text;
        *text = new_text;
        *cursor = ti.cursor();
        *scroll = ti.scroll();
        match action {
            TextInputAction::Confirm => return DialogAction::Confirm,
            TextInputAction::Cancel => return DialogAction::Cancel,
            _ => {
                return if changed {
                    DialogAction::PatternChanged
                } else {
                    DialogAction::None
                }
            }
        }
    }
    DialogAction::None
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_pattern_rename_dialog(
    frame: &mut Frame,
    area: Rect,
    find: &str,
    find_cursor_pos: usize,
    find_scroll_pos: usize,
    replace: &str,
    replace_cursor_pos: usize,
    replace_scroll_pos: usize,
    use_regex: bool,
    case_sensitive: bool,
    preview: &[(String, String)],
    focused_field: usize,
    preview_scroll: usize,
    preview_horizontal_scroll: usize,
    error_message: Option<&str>,
    preview_mode: u8,
    show_all: bool,
) {
    let base = crate::ui::dialog::common::DIALOG_TEXT;
    let hint = crate::ui::dialog::common::DIALOG_DIM;
    let active = crate::ui::dialog::common::DIALOG_SELECTED.add_modifier(Modifier::BOLD);
    let w = area.width as usize;

    // Helper: render one labeled textbox row
    let render_textbox = |frame: &mut Frame,
                          y: u16,
                          label: &str,
                          text: &str,
                          cursor: usize,
                          scroll: usize,
                          focused: bool| {
        let label_len = label.len() as u16;
        let tw = area.width.saturating_sub(label_len + 2) as usize;
        frame.render_widget(
            Paragraph::new(label.to_string()).style(base),
            Rect::new(area.x, y, label_len, 1),
        );
        let (scroll, cursor_col) = textbox_view(text, cursor, scroll, tw);
        let visible = slice_columns(text, scroll, tw);
        let input_style = if focused {
            Style::default().fg(Color::Black).bg(Color::Yellow)
        } else {
            crate::ui::dialog::common::DIALOG_SELECTED
        };
        frame.render_widget(
            Paragraph::new(visible).style(input_style),
            Rect::new(area.x + label_len, y, tw as u16, 1),
        );
        if focused {
            let cx = area.x + label_len + cursor_col as u16;
            frame.set_cursor_position((cx.min(area.x + area.width.saturating_sub(1)), y));
        }
    };

    // Row 0: Find field
    render_textbox(
        frame,
        area.y,
        "Find:    ",
        find,
        find_cursor_pos,
        find_scroll_pos,
        focused_field == 0,
    );

    // Row 1: Replace field
    render_textbox(
        frame,
        area.y + 1,
        "Replace: ",
        replace,
        replace_cursor_pos,
        replace_scroll_pos,
        focused_field == 1,
    );

    // Row 2: regex/case flags + expert syntax hint
    let regex_mark = if use_regex { "[●]" } else { "[○]" };
    let case_mark = if case_sensitive { "[●]" } else { "[○]" };
    let flags_line = format!(
        "{} Regex (Alt+R) {} Case (Alt+S) | s/find/repl/[gi] tr/from/to/",
        regex_mark, case_mark
    );
    frame.render_widget(
        Paragraph::new(smart_truncate(&flags_line, w.saturating_sub(1), "…")).style(hint),
        Rect::new(area.x, area.y + 2, area.width, 1),
    );

    // Row 3: preview-mode selector + filter selector
    {
        let modes = ["SIDE-BY-SIDE", "Preview", "Original"];
        let mut spans: Vec<Span> = Vec::new();
        for (i, &name) in modes.iter().enumerate() {
            if i > 0 {
                spans.push(Span::styled("  ", hint));
            }
            if preview_mode == i as u8 {
                spans.push(Span::styled(format!("[{}]", name), active));
            } else {
                spans.push(Span::styled(name.to_string(), hint));
            }
        }
        spans.push(Span::styled("  (Alt+P)", hint));
        spans.push(Span::styled("   Filter: ", hint));
        if !show_all {
            spans.push(Span::styled("[MATCHES]", active));
            spans.push(Span::styled("  ", hint));
            spans.push(Span::styled("All", hint));
        } else {
            spans.push(Span::styled("MATCHES", hint));
            spans.push(Span::styled("  ", hint));
            spans.push(Span::styled("[All]", active));
        }
        spans.push(Span::styled("  (Alt+A)", hint));
        frame.render_widget(
            Paragraph::new(Line::from(spans)).style(hint),
            Rect::new(area.x, area.y + 3, area.width, 1),
        );
    }

    // Row 4: horizontal separator — highlighted when filelist (focused_field==2) has focus
    let (sep_style, sep_line) = if focused_field == 2 {
        let dashes: String = std::iter::repeat_n('─', w.saturating_sub(9)).collect();
        (
            crate::ui::dialog::common::DIALOG_SELECTED.add_modifier(Modifier::BOLD),
            format!("▶ LIST {}", dashes),
        )
    } else {
        (hint, std::iter::repeat_n('─', w).collect())
    };
    frame.render_widget(
        Paragraph::new(sep_line).style(sep_style),
        Rect::new(area.x, area.y + 4, area.width, 1),
    );

    // Rows 5..area.height-1: filtered preview list
    let preview_area_h = area.height.saturating_sub(6); // find+replace+flags+mode-row+separator+status
    let filtered: Vec<&(String, String)> = if show_all {
        preview.iter().collect()
    } else {
        preview.iter().filter(|(a, b)| a != b).collect()
    };
    let max_scroll = filtered.len().saturating_sub(preview_area_h as usize);
    let effective_scroll = preview_scroll.min(max_scroll);
    let col_w = name_columns(w, preview_mode);
    // The names can get shorter, or the window wider, after the scroll was set.
    let preview_horizontal_scroll = preview_horizontal_scroll.min(max_horizontal_scroll(
        preview,
        show_all,
        preview_mode,
        col_w,
    ));

    for (i, (original, renamed)) in filtered
        .iter()
        .skip(effective_scroll)
        .take(preview_area_h as usize)
        .enumerate()
    {
        let y = area.y + 5 + i as u16;
        if y >= area.y + area.height.saturating_sub(1) {
            break;
        }
        let changed = original != renamed;
        let indicator = if changed { "√" } else { "╴" };
        // Horizontal scroll applied to content only; indicator and ║ stay fixed.
        // Scroll and column widths are both in display columns, not characters.
        let line = match preview_mode {
            0 => {
                // Side-by-side: scroll both columns independently, separator stays put
                format!(
                    "{} {} ║ {}",
                    indicator,
                    slice_columns(original, preview_horizontal_scroll, col_w),
                    slice_columns(renamed, preview_horizontal_scroll, col_w)
                )
            }
            mode => {
                let name = if mode == 1 { renamed } else { original };
                format!(
                    "{} {}",
                    indicator,
                    slice_columns(name, preview_horizontal_scroll, col_w)
                )
            }
        };
        let row_style = if changed {
            Style::default().fg(Color::Yellow).bg(Color::DarkGray)
        } else {
            Style::default().fg(Color::Gray).bg(Color::DarkGray)
        };
        frame.render_widget(
            Paragraph::new(line).style(row_style),
            Rect::new(area.x, y, area.width, 1),
        );
    }

    // Last row: error or status
    let status_y = area.y + area.height.saturating_sub(1);
    if let Some(err) = error_message {
        frame.render_widget(
            Paragraph::new(smart_truncate(err, w.saturating_sub(1), "…"))
                .style(Style::default().fg(Color::Red).bg(Color::DarkGray)),
            Rect::new(area.x, status_y, area.width, 1),
        );
    } else {
        let match_count = preview.iter().filter(|(a, b)| a != b).count();
        let status = format!(
            " Matches: {}  Alt+R/S: regex/case  Enter: OK  Esc: cancel",
            match_count
        );
        frame.render_widget(
            Paragraph::new(smart_truncate(&status, w.saturating_sub(1), "…")).style(hint),
            Rect::new(area.x, status_y, area.width, 1),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyCode;
    use ratatui::{backend::TestBackend, Terminal};

    /// Buffer x of every `║`, one entry per screen row that has one.
    fn separator_columns(preview: &[(String, String)], scroll: usize) -> Vec<Vec<u16>> {
        let mut terminal = Terminal::new(TestBackend::new(40, 12)).expect("terminal");
        terminal
            .draw(|frame| {
                let area = frame.area();
                render_pattern_rename_dialog(
                    frame, area, "", 0, 0, "", 0, 0, false, false, preview, 0, 0, scroll, None, 0,
                    true,
                )
            })
            .expect("draw");
        let buf = terminal.backend().buffer();
        (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .filter(|&x| buf[(x, y)].symbol() == "║")
                    .collect::<Vec<u16>>()
            })
            .filter(|xs| !xs.is_empty())
            .collect()
    }

    #[test]
    fn side_by_side_separator_stays_in_one_column_with_wide_names() {
        let preview: Vec<(String, String)> = [
            "report.txt",
            "日本語のとても長いファイル名です.txt",
            "a日本.txt",
            "写真2026.jpg",
        ]
        .iter()
        .map(|n| (n.to_string(), format!("新{n}")))
        .collect();

        // 40 columns: indicator + space + 17 + " ║ " + 17, so ║ is at x = 20.
        for scroll in [0, 1, 3, 100] {
            assert_eq!(
                separator_columns(&preview, scroll),
                vec![vec![20u16]; preview.len()],
                "horizontal scroll {scroll}"
            );
        }
    }

    #[test]
    fn list_scroll_stops_at_the_end_of_the_longest_name_and_comes_back_at_once() {
        let mut dialog = PatternRenameContent::new();
        dialog.focused_field = 2;
        // 10 wide characters = 20 columns, in name columns of (25 - 5) / 2 = 10.
        dialog.preview = vec![("a.txt".to_string(), "日".repeat(10))];
        let mut press = |code, modifiers| {
            handle_input_in(&mut dialog, KeyEvent::new(code, modifiers), 25);
            dialog.preview_horizontal_scroll
        };

        assert_eq!(press(KeyCode::Right, KeyModifiers::CONTROL), 10);
        assert_eq!(press(KeyCode::Right, KeyModifiers::NONE), 10);
        assert_eq!(press(KeyCode::Left, KeyModifiers::NONE), 9);
        assert_eq!(press(KeyCode::Left, KeyModifiers::CONTROL), 0);
    }

    #[test]
    fn list_does_not_scroll_when_every_name_fits() {
        let mut dialog = PatternRenameContent::new();
        dialog.focused_field = 2;
        dialog.preview = vec![("a.txt".to_string(), "b.txt".to_string())];
        let key = KeyEvent::new(KeyCode::Right, KeyModifiers::NONE);
        handle_input_in(&mut dialog, key, 60);
        assert_eq!(dialog.preview_horizontal_scroll, 0);
    }

    /// The screen after typing `text` into Find: its row, and the cursor's column.
    fn find_row_after_typing(text: &str, width: u16) -> (String, u16) {
        let mut dialog = PatternRenameContent::new();
        for c in text.chars() {
            let key = KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE);
            handle_input_in(&mut dialog, key, width as usize);
        }
        let mut terminal = Terminal::new(TestBackend::new(width, 12)).expect("terminal");
        terminal
            .draw(|frame| {
                let area = frame.area();
                render_pattern_rename_dialog(
                    frame,
                    area,
                    &dialog.find,
                    dialog.find_cursor_pos,
                    dialog.find_scroll_pos,
                    "",
                    0,
                    0,
                    false,
                    false,
                    &[],
                    0,
                    0,
                    0,
                    None,
                    0,
                    true,
                )
            })
            .expect("draw");
        let cursor = terminal.get_cursor_position().expect("cursor");
        let buf = terminal.backend().buffer();
        let mut row = String::new();
        let mut x = 0;
        while x < width {
            let symbol = buf[(x, 0)].symbol();
            row.push_str(symbol);
            x += symbol.width().max(1) as u16;
        }
        (row.trim_end().to_string(), cursor.x)
    }

    #[test]
    fn cursor_follows_wide_characters_in_columns() {
        // The label takes 9 columns; 日本語 takes 6.
        assert_eq!(
            find_row_after_typing("日本語", 60),
            ("Find:    日本語".to_string(), 15)
        );
        // 30 wide characters in a box of 60 - 11 = 49 columns: the end stays in view.
        let (row, cursor) = find_row_after_typing(&format!("{}終", "日".repeat(29)), 60);
        assert!(row.ends_with('終'), "{row}");
        assert_eq!(cursor, 9 + 48);
        // The box is wider than the text: nothing is scrolled away.
        let (row, _) = find_row_after_typing(&format!("始{}", "日".repeat(22)), 60);
        assert!(row.starts_with("Find:    始"), "{row}");
    }
}
