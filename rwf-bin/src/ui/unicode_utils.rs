//! Unicode width utilities for proper CJK character handling
//!
//! Handles display width calculation and truncation for strings containing
//! multi-byte UTF-8 characters (Japanese, Chinese, Korean, etc.)

use unicode_width::UnicodeWidthStr;

/// Truncate string to fit within max display width (not character count)
/// Japanese characters have width 2, ASCII has width 1
pub fn truncate_to_width(s: &str, max_width: usize, ellipsis: &str) -> String {
    let current_width = s.width();

    if current_width <= max_width {
        return s.to_string();
    }

    // Reserve space for ellipsis
    let ellipsis_width = ellipsis.width();

    if max_width <= ellipsis_width {
        // Not enough space for ellipsis, just truncate
        return truncate_to_width_no_ellipsis(s, max_width);
    }

    let target_width = max_width - ellipsis_width;
    let mut current = 0;
    let mut byte_pos = 0;

    for (pos, ch) in s.char_indices() {
        let char_width = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(1);

        if current + char_width > target_width {
            byte_pos = pos;
            break;
        }

        current += char_width;
        byte_pos = pos + ch.len_utf8();
    }

    format!("{}{}", &s[..byte_pos], ellipsis)
}

/// Truncate without ellipsis
fn truncate_to_width_no_ellipsis(s: &str, max_width: usize) -> String {
    let mut current = 0;
    let mut byte_pos = 0;

    for (pos, ch) in s.char_indices() {
        let char_width = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(1);

        if current + char_width > max_width {
            byte_pos = pos;
            break;
        }

        current += char_width;
        byte_pos = pos + ch.len_utf8();
    }

    s[..byte_pos].to_string()
}

/// Pad string to target display width
pub fn pad_to_width(s: &str, target_width: usize) -> String {
    let current_width = s.width();

    if current_width >= target_width {
        s.to_string()
    } else {
        let padding = " ".repeat(target_width - current_width);
        format!("{}{}", s, padding)
    }
}

/// Cut out the display columns `skip_cols..skip_cols + width` of `s`, padded
/// with spaces to exactly `width` columns. A wide character cut in half by
/// either edge leaves a space in the column that falls inside.
pub fn slice_columns(s: &str, skip_cols: usize, width: usize) -> String {
    let end = skip_cols.saturating_add(width);
    let mut out = String::new();
    let mut used = 0; // columns written to `out`
    let mut col = 0; // column in `s` where the current char starts
    let mut kept_base = false;

    for ch in s.chars() {
        let char_width = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
        if char_width == 0 {
            if kept_base {
                out.push(ch);
            }
            continue;
        }

        let next = col + char_width;
        kept_base = col >= skip_cols && next <= end;
        if kept_base {
            out.push(ch);
            used += char_width;
        } else if next > skip_cols && col < end {
            let visible = next.min(end) - col.max(skip_cols);
            out.extend(std::iter::repeat_n(' ', visible));
            used += visible;
        }
        col = next;
        if col > end {
            break;
        }
    }

    out.extend(std::iter::repeat_n(' ', width - used));
    out
}

/// Smart truncate that preserves the end of the string (e.g., file extension)
/// Truncates from the middle with ellipsis to show both start and end
pub fn smart_truncate(s: &str, max_width: usize, ellipsis: &str) -> String {
    let current_width = s.width();

    if current_width <= max_width {
        return s.to_string();
    }

    let ellipsis_width = ellipsis.width();

    if max_width <= ellipsis_width {
        return truncate_to_width(s, max_width, ellipsis);
    }

    let available_width = max_width - ellipsis_width;

    // Split: 2/3 for start, 1/3 for end
    let width_for_end = available_width / 3;
    let width_for_start = available_width - width_for_end;

    // Find start portion
    let mut start_width = 0;
    let mut start_byte_pos = 0;
    for (pos, ch) in s.char_indices() {
        let char_width = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(1);
        if start_width + char_width > width_for_start {
            break;
        }
        start_width += char_width;
        start_byte_pos = pos + ch.len_utf8();
    }

    // Find end portion (scan backwards)
    let mut end_width = 0;
    let mut end_byte_pos = s.len();
    for (pos, ch) in s.char_indices().rev() {
        let char_width = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(1);
        if end_width + char_width > width_for_end {
            break;
        }
        end_width += char_width;
        end_byte_pos = pos;
    }

    // Make sure start and end don't overlap
    if start_byte_pos >= end_byte_pos {
        return truncate_to_width(s, max_width, ellipsis);
    }

    format!("{}{}{}", &s[..start_byte_pos], ellipsis, &s[end_byte_pos..])
}

/// Replace control characters with visible Unicode control-picture glyphs so
/// they can't corrupt terminal rendering or break width accounting.
///
/// Iterates `.chars()` (Unicode codepoints, not raw bytes), so normal and CJK
/// characters pass through untouched — only C0/C1 control codes and DEL are
/// remapped. Shared by the file viewer's text-mode rendering and the File
/// Info dialog's header-bytes text-mode audit view, so both decode/sanitize
/// through the exact same pipeline.
pub fn sanitize_for_display(s: &str) -> String {
    s.chars()
        .map(|c| {
            let n = c as u32;
            match n {
                0x00..=0x1F => char::from_u32(0x2400 + n).unwrap_or('·'), // ␀..␟
                0x7F => '\u{2421}',                                       // ␡
                0x80..=0x9F => '·', // C1 controls — no Unicode picture; use middle dot
                _ => c,
            }
        })
        .collect()
}

/// Shorten a path to fit within max display width.
/// Prefers `prefix…\last_component` so both the root and the destination are visible.
pub fn shorten_path(path: &str, max_width: usize, ellipsis: &str) -> String {
    let current_width = path.width();

    if current_width <= max_width {
        return path.to_string();
    }

    let ell_width = ellipsis.width();

    if let Some(last_sep_byte) = path.rfind(['/', '\\']) {
        let sep_char = &path[last_sep_byte..last_sep_byte + 1]; // "/" or "\"
        let last_component = &path[last_sep_byte + 1..]; // e.g. "plan"

        // Tail = "…\last_component" — always shown when it fits
        let tail_width = ell_width + 1 /* sep */ + last_component.width();

        if tail_width <= max_width {
            let remaining = max_width - tail_width;
            let prefix = truncate_to_width_no_ellipsis(path, remaining);
            return format!("{}{}{}{}", prefix, ellipsis, sep_char, last_component);
        }

        // Tail alone too wide — try just "…last_component"
        let minimal_width = ell_width + last_component.width();
        if minimal_width <= max_width {
            return format!("{}{}", ellipsis, last_component);
        }
    }

    // Last component is too long to fit at all, truncate from end
    truncate_to_width(path, max_width, ellipsis)
}

#[cfg(test)]
mod tests {
    use super::*;
    use unicode_width::UnicodeWidthStr;

    #[test]
    fn test_truncate_ascii() {
        // ASCII characters have width 1
        let result = truncate_to_width("hello world", 8, "...");
        assert_eq!(result, "hello...");
        assert!(result.width() <= 8);
    }

    #[test]
    fn test_truncate_japanese() {
        // Japanese characters have width 2
        // "日本語" = 3 chars, width 6
        let result = truncate_to_width("日本語ファイル", 8, "...");
        // Should fit "日本語" (width 6) + "..." (width 3) = 9, but max is 8
        // So should fit "日本" (width 4) + "..." (width 3) = 7
        assert!(result.width() <= 8);
        assert!(result.ends_with("..."));
    }

    #[test]
    fn test_truncate_mixed() {
        // Mixed ASCII and Japanese
        let result = truncate_to_width("test日本語.txt", 10, "...");
        // "test" = 4, "日本語" = 6, ".txt" = 4
        // Total width = 14, should truncate
        assert!(result.width() <= 10);
        assert!(result.ends_with("..."));
    }

    #[test]
    fn test_truncate_no_truncation_needed() {
        let result = truncate_to_width("short", 10, "...");
        assert_eq!(result, "short");
    }

    #[test]
    fn test_truncate_exact_fit() {
        let result = truncate_to_width("exactly10!", 10, "...");
        assert_eq!(result, "exactly10!");
    }

    #[test]
    fn test_truncate_very_small_width() {
        // When max_width is too small for ellipsis
        let result = truncate_to_width("hello", 2, "...");
        assert!(result.width() <= 2);
    }

    #[test]
    fn test_pad_ascii() {
        let result = pad_to_width("hello", 10);
        assert_eq!(result.width(), 10);
        assert!(result.starts_with("hello"));
    }

    #[test]
    fn test_pad_japanese() {
        // "日本" = 2 chars, width 4
        let result = pad_to_width("日本", 10);
        assert_eq!(result.width(), 10);
        assert!(result.starts_with("日本"));
    }

    #[test]
    fn test_pad_no_padding_needed() {
        let result = pad_to_width("exactly10!", 10);
        assert_eq!(result, "exactly10!");
    }

    #[test]
    fn test_pad_already_too_long() {
        let result = pad_to_width("this is too long", 5);
        assert_eq!(result, "this is too long");
    }

    #[test]
    fn test_slice_columns_ascii() {
        assert_eq!(slice_columns("abcdefgh", 0, 4), "abcd");
        assert_eq!(slice_columns("abcdefgh", 3, 4), "defg");
    }

    #[test]
    fn test_slice_columns_cjk() {
        assert_eq!(slice_columns("日本語テキスト", 0, 6), "日本語");
        assert_eq!(slice_columns("日本語テキスト", 2, 4), "本語");
        assert_eq!(slice_columns("a日b本", 1, 3), "日b");
    }

    #[test]
    fn test_slice_columns_pads_to_exact_width() {
        assert_eq!(slice_columns("ab", 0, 5), "ab   ");
        assert_eq!(slice_columns("日本", 0, 7), "日本   ");
    }

    #[test]
    fn test_slice_columns_wide_char_split_at_left_edge() {
        assert_eq!(slice_columns("日本語", 1, 4), " 本 ");
        assert_eq!(slice_columns("日ab", 1, 3), " ab");
    }

    #[test]
    fn test_slice_columns_wide_char_split_at_right_edge() {
        assert_eq!(slice_columns("日本語", 0, 5), "日本 ");
        // Nothing narrower may slip into the column the wide char left blank.
        assert_eq!(slice_columns("a日b", 0, 2), "a ");
    }

    #[test]
    fn test_slice_columns_skip_beyond_end() {
        assert_eq!(slice_columns("abc", 3, 3), "   ");
        assert_eq!(slice_columns("日本", 500, 4), "    ");
    }

    #[test]
    fn test_slice_columns_zero_width() {
        assert_eq!(slice_columns("abc", 0, 0), "");
        assert_eq!(slice_columns("日本", 1, 0), "");
    }

    #[test]
    fn test_slice_columns_keeps_combining_mark_with_its_base() {
        // U+0301 has no width of its own: it goes wherever its base goes.
        assert_eq!(slice_columns("e\u{301}x", 0, 1), "e\u{301}");
        assert_eq!(slice_columns("e\u{301}x", 1, 1), "x");
    }

    #[test]
    fn test_shorten_path_ascii() {
        let result = shorten_path("/home/user/documents/file.txt", 20, "...");
        assert!(result.width() <= 20);
        // Should preserve filename
        assert!(result.contains("file.txt"));
    }

    #[test]
    fn test_shorten_path_japanese() {
        let result = shorten_path("/home/user/日本語ファイル.txt", 20, "...");
        assert!(result.width() <= 20);
        // Should preserve filename
        assert!(result.contains("日本語"));
    }

    #[test]
    fn test_shorten_path_no_shortening_needed() {
        let result = shorten_path("/short/path", 20, "...");
        assert_eq!(result, "/short/path");
    }

    #[test]
    fn test_shorten_path_windows() {
        let result = shorten_path("C:\\Users\\test\\日本語\\file.txt", 20, "...");
        assert!(result.width() <= 20);
    }

    #[test]
    fn test_no_crash_on_long_japanese_filename() {
        // This was causing crashes before
        let long_japanese = "日本語".repeat(20);
        let result = truncate_to_width(&long_japanese, 30, "...");
        assert!(result.width() <= 30);
        // Should not panic
    }

    #[test]
    fn test_emoji_handling() {
        // Emojis can have varying widths
        let result = truncate_to_width("test🎉emoji", 10, "...");
        assert!(result.width() <= 10);
    }

    #[test]
    fn test_zero_width_characters() {
        // Combining characters have width 0
        let result = truncate_to_width("café", 5, "..."); // é might be combining
        assert!(result.width() <= 5);
    }

    #[test]
    fn test_smart_truncate_no_truncation() {
        let result = smart_truncate("short.txt", 20, "...");
        assert_eq!(result, "short.txt");
    }

    #[test]
    fn test_smart_truncate_preserves_extension() {
        let result = smart_truncate("very_long_filename_here.txt", 20, "...");
        assert!(result.width() <= 20);
        assert!(result.starts_with("very_long"));
        assert!(result.ends_with(".txt"));
        assert!(result.contains("..."));
    }

    #[test]
    fn test_smart_truncate_japanese_filename() {
        // "日本語ファイル名.txt" = width 18
        let result = smart_truncate("日本語ファイル名.txt", 15, "...");
        assert!(result.width() <= 15);
        assert!(result.contains("..."));
        assert!(result.ends_with(".txt"));
    }

    #[test]
    fn test_smart_truncate_mixed_chars() {
        let result = smart_truncate("test日本語file.txt", 15, "...");
        assert!(result.width() <= 15);
        assert!(result.contains("..."));
        assert!(result.ends_with(".txt"));
    }

    #[test]
    fn test_smart_truncate_very_small_width() {
        let result = smart_truncate("filename.txt", 5, "...");
        assert!(result.width() <= 5);
    }

    #[test]
    fn test_smart_truncate_exact_ellipsis_width() {
        let result = smart_truncate("filename.txt", 3, "...");
        assert!(result.width() <= 3);
    }

    #[test]
    fn test_smart_truncate_split_ratio() {
        // Test that split is approximately 2/3 start, 1/3 end
        let result = smart_truncate("abcdefghijklmnopqrstuvwxyz.txt", 20, "...");
        assert!(result.width() <= 20);
        assert!(result.contains("..."));
        // Should have more chars at start than end (excluding extension)
        let parts: Vec<&str> = result.split("...").collect();
        assert_eq!(parts.len(), 2);
    }

    #[test]
    fn test_smart_truncate_no_extension() {
        let result = smart_truncate("verylongfilenamewithoutextension", 20, "...");
        assert!(result.width() <= 20);
        assert!(result.contains("..."));
    }

    #[test]
    fn test_smart_truncate_japanese_no_extension() {
        let result = smart_truncate("日本語ファイル名前", 10, "...");
        assert!(result.width() <= 10);
        assert!(result.contains("..."));
    }

    #[test]
    fn test_sanitize_for_display_passes_through_cjk() {
        // Normal and CJK characters must be untouched.
        let result = sanitize_for_display("hello 日本語 world");
        assert_eq!(result, "hello 日本語 world");
    }

    #[test]
    fn test_sanitize_for_display_replaces_c0_controls() {
        let result = sanitize_for_display("a\tb\nc");
        assert_eq!(result, "a␉b␊c");
    }

    #[test]
    fn test_sanitize_for_display_replaces_del_and_c1() {
        let s = format!("a{}b{}c", '\u{7F}', '\u{85}');
        let result = sanitize_for_display(&s);
        assert_eq!(result, "a\u{2421}b·c");
    }
}
