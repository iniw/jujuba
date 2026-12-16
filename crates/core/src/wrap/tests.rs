use itertools::Itertools as _;
use rstest::rstest;
use unicode_width::UnicodeWidthStr as _;

use super::{
    DiffRowWidths, MAX_WRAP_ROWS, OUTDATED_COMMENT_PREFIX, OUTDATED_COMMENT_PREFIX_WIDTH, outdated_comment_for_wrap,
    wrap_line, wrapped_height, wrapped_outdated_comment_height,
};

fn slices(text: &str, width: usize) -> Vec<(&str, bool)> {
    wrap_line(text, width)
        .map(|slice| (&text[slice.bytes], slice.truncated))
        .collect_vec()
}

#[test]
fn empty_line_occupies_one_untruncated_row() {
    assert_eq!(slices("", 20), [("", false)]);
    assert_eq!(wrapped_height("", 20), 1);
    assert_eq!(slices("", 0), [("", false)]);
}

#[test]
fn zero_width_truncates_non_empty_line_in_one_row() {
    assert_eq!(slices("hello", 0), [("", true)]);
    assert_eq!(wrapped_height("hello", 0), 1);
}

#[rstest]
#[case::fits_exactly("abcdefghij", 10, &["abcdefghij"])]
#[case::word_break_preserves_trailing_space("alpha beta gamma", 12, &["alpha beta ", "gamma"])]
#[case::word_ends_exactly_at_edge("alpha beta gamma", 10, &["alpha beta", " gamma"])]
#[case::long_word_falls_back_to_char_break("let very_long_identifier_name = 1;", 16, &["let very_long_id", "entifier_name = ", "1;"])]
#[case::leading_indentation_does_not_create_blank_row("    foobar", 6, &["    fo", "obar"])]
#[case::leading_indentation_still_breaks_after_first_word("    foo bar", 9, &["    foo ", "bar"])]
#[case::wide_chars_respect_display_width("日日日日", 5, &["日日", "日日"])]
#[case::wide_char_wider_than_width_makes_progress("日a", 1, &["日", "a"])]
#[case::zero_width_after_overflowing_wide_char_stays_on_row("日\u{200b}", 1, &["日\u{200b}"])]
#[case::tabs_expand_to_tab_stops("a\tbcdef", 6, &["a\tbc", "def"])]
#[case::tabs_with_word_break("\talpha beta gamma", 12, &["\talpha ", "beta gamma"])]
#[case::ascii_followed_by_combining_mark("abcdefghi\u{0301}jkl", 10, &["abcdefghi\u{0301}j", "kl"])]
#[case::space_followed_by_combining_mark_breaks_word("alpha b cd \u{0301}xyz", 10, &["alpha b ", "cd \u{0301}xyz"])]
#[case::tab_prefix_and_space_with_combining_mark("\ta a \u{0301}日\ta", 7, &["\ta ", "a \u{0301}日", "\ta"])]
#[case::control_char_uses_escaped_width("abcd\u{7}ef", 5, &["abcd", "\u{7}ef"])]
fn wraps_lines_predictably_without_losing_bytes(#[case] text: &str, #[case] width: usize, #[case] expected: &[&str]) {
    let wrapped = slices(text, width);
    let pieces = wrapped.iter().map(|&(piece, _)| piece).collect_vec();
    assert_eq!(pieces, expected);
    assert!(wrapped.iter().all(|&(_, truncated)| !truncated));

    // Concatenating all slices reproduces the original line byte-for-byte.
    let rejoined: String = pieces.into_iter().collect();
    assert_eq!(rejoined, text);
}

#[test]
fn huge_line_caps_at_max_wrap_rows_and_marks_last_row_truncated() {
    let text = "x".repeat(MAX_WRAP_ROWS * 10 + 50);
    let wrapped = wrap_line(&text, 10).collect_vec();

    assert_eq!(wrapped.len(), MAX_WRAP_ROWS);
    assert!(wrapped[..MAX_WRAP_ROWS - 1].iter().all(|slice| !slice.truncated));
    assert!(wrapped[MAX_WRAP_ROWS - 1].truncated);
    assert_eq!(wrapped[MAX_WRAP_ROWS - 1].bytes.len(), 10);
}

#[test]
fn outdated_comment_wrapping_matches_prefix_width_and_bounds_allocation() {
    assert_eq!(OUTDATED_COMMENT_PREFIX.width(), OUTDATED_COMMENT_PREFIX_WIDTH);
    assert!(outdated_comment_for_wrap("short", 20).is_none());
    assert_eq!(wrapped_outdated_comment_height("short", 20), 1);

    let huge = "x".repeat(100_000);
    let bounded = outdated_comment_for_wrap(&huge, 20).expect("long comment wraps");
    assert!(bounded.len() < 2_000);
    assert_eq!(wrapped_outdated_comment_height(&huge, 20), MAX_WRAP_ROWS as u16);
}

#[test]
fn diff_row_widths_handle_small_and_normal_panes_without_underflow() {
    for body_width in [0, 1, 2, 5, 20, 100, 160] {
        let widths = DiffRowWidths::new(body_width);
        let _ = widths.inline_diff(3);
        let _ = widths.split_diff(Some(3));
        let _ = widths.split_diff(None);
        let _ = widths.description_line(25);
        let _ = widths.comment_line(None);
        let _ = widths.comment_line(Some(jujuba_model::Side::Old));
        let _ = widths.comment_line(Some(jujuba_model::Side::New));
    }

    // On a 100-col diff body with 2-digit line numbers:
    // inline: gutter 5 + `┊` 1 + sign 1 = 7 -> 93 cols
    let widths = DiffRowWidths::new(100);
    assert_eq!(widths.inline_diff(2), 93);
    // split: left half = 49, gutter 5 + `┊` 1 + sign 1 = 7 -> 42 cols; right half = 50, sign 1 -> 49 cols
    assert_eq!(widths.split_diff(Some(2)), (42, 49));
    // description with 100 lines: gutter 3 + `┊` 1 = 4 -> 96 cols
    assert_eq!(widths.description_line(100), 96);
}
