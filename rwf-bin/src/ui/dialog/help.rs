//! Help dialog rendering, entry filtering, and input handling.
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

use crate::ui::smart_truncate;
use crate::ui::unicode_utils::pad_to_width;

use crossterm::event::{KeyEvent, KeyModifiers};
use rwf_lib::dialog::HelpDialog;
use rwf_lib::model::SearchModel;

use super::frame::render_search_box;
use super::DialogAction;

/// Handle key input for the Help viewer: tab switching, scrolling, search query
/// editing, regex toggle, and language rotation.
pub(super) fn handle_input(
    dialog: &mut HelpDialog,
    key: KeyEvent,
    search: Option<&SearchModel>,
) -> DialogAction {
    let fallback = SearchModel::new();
    let search = search.unwrap_or(&fallback);
    let HelpDialog {
        entries,
        query,
        regex_mode,
        show_unbound,
        active_tab,
        scroll_pos,
        ..
    } = dialog;
    use crossterm::event::KeyCode;
    use rwf_lib::dialog::HelpTab;

    // Compute filtered count for scroll clamping
    let filtered_count = help_filter_entries(
        entries,
        active_tab,
        *show_unbound,
        query,
        *regex_mode,
        search,
    )
    .len();
    let list_height_estimate: usize = 20; // conservative; true height used in render

    match key.code {
        // Close
        KeyCode::Esc => return DialogAction::Cancel,

        // Tab switching by Ctrl+1-4
        KeyCode::Char('1') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            *active_tab = HelpTab::NormalMode;
            *scroll_pos = 0;
            query.clear();
        }
        KeyCode::Char('2') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            *active_tab = HelpTab::ViewerMode;
            *scroll_pos = 0;
            query.clear();
        }
        KeyCode::Char('3') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            *active_tab = HelpTab::LeapMode;
            *scroll_pos = 0;
            query.clear();
        }
        KeyCode::Char('4') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            *active_tab = HelpTab::DialogMode;
            *scroll_pos = 0;
            query.clear();
        }
        KeyCode::Char('5') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            *active_tab = HelpTab::CustomFunctions;
            *scroll_pos = 0;
            query.clear();
        }

        // Tab switching Ctrl+PageUp / Ctrl+PageDown
        KeyCode::PageUp if key.modifiers.contains(KeyModifiers::CONTROL) => {
            *active_tab = active_tab.prev();
            *scroll_pos = 0;
            query.clear();
        }
        KeyCode::PageDown if key.modifiers.contains(KeyModifiers::CONTROL) => {
            *active_tab = active_tab.next();
            *scroll_pos = 0;
            query.clear();
        }

        // Scroll — Up/Down arrow only (j/k are search input)
        KeyCode::Up if key.modifiers == KeyModifiers::NONE => {
            if *scroll_pos > 0 {
                *scroll_pos -= 1;
            }
        }
        KeyCode::Down if key.modifiers == KeyModifiers::NONE => {
            let max_scroll = filtered_count.saturating_sub(list_height_estimate);
            if *scroll_pos < max_scroll {
                *scroll_pos += 1;
            }
        }
        KeyCode::PageUp => {
            *scroll_pos = scroll_pos.saturating_sub(list_height_estimate);
        }
        KeyCode::PageDown => {
            let max_scroll = filtered_count.saturating_sub(list_height_estimate);
            *scroll_pos = (*scroll_pos + list_height_estimate).min(max_scroll);
        }
        KeyCode::Home => {
            *scroll_pos = 0;
        }
        KeyCode::End => {
            *scroll_pos = filtered_count.saturating_sub(list_height_estimate);
        }

        // Commands stay on Ctrl so every printable key reaches the search box.
        // Ctrl+U: toggle show_unbound
        KeyCode::Char('u' | 'U') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            *show_unbound = !*show_unbound;
            *scroll_pos = 0;
        }
        KeyCode::Char('') => {
            *show_unbound = !*show_unbound;
            *scroll_pos = 0;
        }

        // Ctrl+L (with or without Shift): switch language
        KeyCode::Char('l' | 'L') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            return DialogAction::RotateLanguage;
        }
        KeyCode::Char('') => return DialogAction::RotateLanguage,

        // Ctrl+R: toggle regex mode
        KeyCode::Char('r') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            *regex_mode = !*regex_mode;
            *scroll_pos = 0;
        }

        // Ctrl+K: clear query
        KeyCode::Char('k') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            query.clear();
            *scroll_pos = 0;
        }
        KeyCode::Char('\x0b') => {
            query.clear();
            *scroll_pos = 0;
        }

        // Backspace: remove last char from query
        KeyCode::Backspace if key.modifiers == KeyModifiers::NONE => {
            if !query.is_empty() {
                let mut chars = query.chars();
                chars.next_back();
                *query = chars.as_str().to_string();
                *scroll_pos = 0;
            }
        }

        // Printable chars: append to query
        KeyCode::Char(c)
            if !key.modifiers.contains(KeyModifiers::CONTROL)
                && !key.modifiers.contains(KeyModifiers::ALT)
                && !key.modifiers.contains(KeyModifiers::SUPER) =>
        {
            query.push(c);
            *scroll_pos = 0;
        }

        _ => {}
    }
    DialogAction::None
}

pub(super) fn help_filter_entries<'a>(
    entries: &'a [rwf_lib::dialog::HelpEntry],
    active_tab: &rwf_lib::dialog::HelpTab,
    show_unbound: bool,
    query: &str,
    regex_mode: bool,
    search: &SearchModel,
) -> Vec<&'a rwf_lib::dialog::HelpEntry> {
    let tab_filtered: Vec<&rwf_lib::dialog::HelpEntry> = entries
        .iter()
        .filter(|e| e.tab == *active_tab)
        .filter(|e| show_unbound || !e.keys.is_empty())
        .collect();

    if query.is_empty() {
        return tab_filtered;
    }

    if regex_mode {
        if let Ok(re) = regex::Regex::new(&format!("(?i){}", query)) {
            tab_filtered
                .into_iter()
                .filter(|e| {
                    let haystack = format!("{} {} {}", e.category, e.description, e.keys.join(" "));
                    re.is_match(&haystack)
                })
                .collect()
        } else {
            tab_filtered
        }
    } else {
        tab_filtered
            .into_iter()
            .filter(|e| {
                let haystack = format!("{} {} {}", e.category, e.description, e.keys.join(" "));
                search.matches_query(&haystack, query)
            })
            .collect()
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_help_dialog(
    frame: &mut Frame,
    area: Rect,
    _dialog_area: Rect,
    entries: &[rwf_lib::dialog::HelpEntry],
    query: &str,
    regex_mode: bool,
    show_unbound: bool,
    active_tab: &rwf_lib::dialog::HelpTab,
    scroll_pos: usize,
    language: &str,
    search: &SearchModel,
) {
    use rwf_lib::dialog::HelpTab;
    use unicode_width::UnicodeWidthStr;

    let base = crate::ui::dialog::common::DIALOG_TEXT;
    let tab_active = crate::ui::dialog::common::DIALOG_SELECTED.add_modifier(Modifier::BOLD);
    let tab_inactive = crate::ui::dialog::common::DIALOG_DIM;
    let unbound_style = crate::ui::dialog::common::DIALOG_DIM;
    let hint_style = crate::ui::dialog::common::DIALOG_DIM;

    let w = area.width.saturating_sub(2) as usize; // 1-char margin each side

    // ── Row 0: Tab bar ──────────────────────────────────────────────────────
    if area.height >= 1 {
        let tabs = [
            (HelpTab::NormalMode, "^1:Normal"),
            (HelpTab::ViewerMode, "^2:Viewer"),
            (HelpTab::LeapMode, "^3:Leap"),
            (HelpTab::DialogMode, "^4:Dialog"),
            (HelpTab::CustomFunctions, "^5:Custom"),
        ];
        let mut spans: Vec<Span> = Vec::new();
        for (i, (tab, label)) in tabs.iter().enumerate() {
            if i > 0 {
                spans.push(Span::styled("  ", base));
            }
            if tab == active_tab {
                spans.push(Span::styled(format!("[{}]", label), tab_active));
            } else {
                spans.push(Span::styled(label.to_string(), tab_inactive));
            }
        }
        frame.render_widget(
            Paragraph::new(Line::from(spans)).style(base),
            Rect::new(area.x + 1, area.y, w as u16, 1),
        );
    }

    // ── Row 1: Search field ─────────────────────────────────────────────────
    if area.height >= 2 {
        let row = Rect::new(area.x + 1, area.y + 1, w as u16, 1);
        let prefix = if regex_mode { "[regex] " } else { "" };
        let prefix_width = (prefix.width() as u16).min(row.width);
        frame.render_widget(
            Paragraph::new(prefix).style(crate::ui::dialog::common::DIALOG_INPUT),
            Rect::new(row.x, row.y, prefix_width, 1),
        );
        render_search_box(
            frame,
            Rect::new(row.x + prefix_width, row.y, row.width - prefix_width, 1),
            query,
            "",
        );
    }

    if area.height < 3 {
        return;
    }

    // ── Filter and compute column widths ────────────────────────────────────
    let filtered =
        help_filter_entries(entries, active_tab, show_unbound, query, regex_mode, search);
    let count = filtered.len();

    // Compute column widths from visible entries (unicode display width)
    let min_cat_w: usize = 10;
    let min_desc_w: usize = 20;
    let min_keys_w: usize = 8;

    let (max_cat_w, _max_desc_w, max_keys_w) =
        filtered
            .iter()
            .fold((min_cat_w, min_desc_w, min_keys_w), |(mc, md, mk), e| {
                let kw = if e.keys.is_empty() {
                    "(unbound)".width()
                } else {
                    e.keys.join(", ").width()
                };
                (
                    mc.max(UnicodeWidthStr::width(e.category.as_str())),
                    md.max(UnicodeWidthStr::width(e.description.as_str())),
                    mk.max(kw),
                )
            });

    // Distribute space: 2 chars separator between columns
    // Total = cat_w + 2 + desc_w + 2 + keys_w; cap at w
    let avail = w.saturating_sub(4); // 2 separators of 2 chars each
                                     // Keys column is smallest — let description flex, cap category
    let cat_w = max_cat_w.min(avail / 4).max(min_cat_w);
    let keys_w = max_keys_w.min(avail / 4).max(min_keys_w);
    let desc_w = avail
        .saturating_sub(cat_w)
        .saturating_sub(keys_w)
        .max(min_desc_w);

    // ── Rows 2..height-2: entry list ─────────────────────────────────────────
    let list_start_y = area.y + 2;
    let list_height = area.height.saturating_sub(3) as usize; // -tab -search -hint

    // Clamp scroll so the last entry is always at the bottom (no trailing blank rows)
    let effective_scroll = if filtered.len() > list_height {
        scroll_pos.min(filtered.len() - list_height)
    } else {
        0
    };

    for (row, entry) in filtered
        .iter()
        .skip(effective_scroll)
        .take(list_height)
        .enumerate()
    {
        let y = list_start_y + row as u16;
        if y >= area.y + area.height.saturating_sub(1) {
            break;
        }

        let keys_str = if entry.keys.is_empty() {
            "(unbound)".to_string()
        } else {
            entry.keys.join(", ")
        };
        let is_unbound = entry.keys.is_empty();

        // Truncate each column to its width
        let cat_s = smart_truncate(&entry.category, cat_w, "…");
        let desc_s = smart_truncate(&entry.description, desc_w, "…");
        let keys_s = smart_truncate(&keys_str, keys_w, "…");

        let row_style = if is_unbound { unbound_style } else { base };

        let line = Line::from(vec![
            Span::styled(pad_to_width(&cat_s, cat_w), row_style),
            Span::styled("  ", row_style),
            Span::styled(pad_to_width(&desc_s, desc_w), row_style),
            Span::styled("  ", row_style),
            Span::styled(keys_s, row_style),
        ]);
        frame.render_widget(Paragraph::new(line), Rect::new(area.x + 1, y, w as u16, 1));
    }

    // ── Last row: hint line ──────────────────────────────────────────────────
    let hint_y = area.y + area.height.saturating_sub(1);
    let unbound_indicator = if show_unbound {
        "^U:hide unbound"
    } else {
        "^U:show unbound"
    };
    let hint_text = format!(
        "({})  {}  ^L:lang({})  ^R:regex",
        count, unbound_indicator, language
    );
    frame.render_widget(
        Paragraph::new(smart_truncate(&hint_text, w, "…")).style(hint_style),
        Rect::new(area.x + 1, hint_y, w as u16, 1),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyCode;

    fn press(dialog: &mut HelpDialog, code: KeyCode, modifiers: KeyModifiers) -> DialogAction {
        handle_input(dialog, KeyEvent::new(code, modifiers), None)
    }

    /// Plain letters belong to the search box: "u" and "L" used to toggle
    /// unbound entries / rotate the language instead (bundle `20260926-115630`).
    #[test]
    fn plain_u_and_capital_l_are_typed_into_the_query() {
        let mut dialog = HelpDialog::new("en".to_string());
        let unbound_before = dialog.show_unbound;
        press(&mut dialog, KeyCode::Char('u'), KeyModifiers::NONE);
        let action = press(&mut dialog, KeyCode::Char('L'), KeyModifiers::SHIFT);
        assert_eq!(dialog.query, "uL");
        assert_eq!(dialog.show_unbound, unbound_before);
        assert!(matches!(action, DialogAction::None));
    }

    #[test]
    fn ctrl_u_toggles_unbound_entries() {
        let mut dialog = HelpDialog::new("en".to_string());
        let before = dialog.show_unbound;
        press(&mut dialog, KeyCode::Char('u'), KeyModifiers::CONTROL);
        assert_eq!(dialog.show_unbound, !before);
        assert!(dialog.query.is_empty());
    }

    #[test]
    fn ctrl_l_and_ctrl_shift_l_rotate_the_language() {
        let mut dialog = HelpDialog::new("en".to_string());
        for (code, modifiers) in [
            (KeyCode::Char('l'), KeyModifiers::CONTROL),
            (
                KeyCode::Char('L'),
                KeyModifiers::CONTROL | KeyModifiers::SHIFT,
            ),
        ] {
            let action = press(&mut dialog, code, modifiers);
            assert!(
                matches!(action, DialogAction::RotateLanguage),
                "{code:?} {modifiers:?}"
            );
        }
        assert!(dialog.query.is_empty());
    }

    /// The key column starts at the same buffer x whether the category and
    /// description are ASCII or wide characters.
    #[test]
    fn key_column_stays_aligned_with_japanese_text() {
        use ratatui::{backend::TestBackend, Terminal};
        use rwf_lib::dialog::{HelpEntry, HelpTab};

        let entry = |category: &str, description: &str| HelpEntry {
            category: category.to_string(),
            description: description.to_string(),
            keys: vec!["#".to_string()],
            action_name: String::new(),
            tab: HelpTab::NormalMode,
        };
        let entries = [
            entry("Navigation", "Move the cursor up"),
            entry("移動", "カーソルを上へ移動する"),
            entry("ファイル操作の分類は長い", &"とても長い説明文".repeat(10)),
        ];

        let mut terminal = Terminal::new(TestBackend::new(80, 12)).expect("terminal");
        terminal
            .draw(|frame| {
                let area = frame.area();
                render_help_dialog(
                    frame,
                    area,
                    area,
                    &entries,
                    "",
                    false,
                    false,
                    &HelpTab::NormalMode,
                    0,
                    "ja",
                    &SearchModel::new(),
                )
            })
            .expect("draw");
        let buf = terminal.backend().buffer();
        let key_columns: Vec<u16> = (0..buf.area.height)
            .flat_map(|y| (0..buf.area.width).filter(move |&x| buf[(x, y)].symbol() == "#"))
            .collect();
        assert_eq!(key_columns.len(), entries.len());
        assert!(
            key_columns.iter().all(|&x| x == key_columns[0]),
            "key column x per row: {key_columns:?}"
        );
    }
}
