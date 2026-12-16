use ratatui::{buffer::Buffer, layout::Rect, style::Style};
use rstest::rstest;

use crate::view::text::{write, write_scrolled, write_wrapped};

/// The text of the first row of `buffer`, without trailing spaces.
fn row(buffer: &Buffer) -> String {
    let width = usize::from(buffer.area.width);
    let text: String = buffer.content[..width]
        .iter()
        .map(ratatui::buffer::Cell::symbol)
        .collect();

    text.trim_end().to_owned()
}

#[rstest]
#[case::control_character("a\u{7}b", "a^Gb")]
#[case::escape_sequence("\u{1b}[31mred", "^[[31mred")]
#[case::delete("a\u{7f}b", "a^?b")]
#[case::c1_control("a\u{9b}b", "a<9b>b")]
#[case::bidi_override("a\u{202e}b", "a<U+202E>b")]
#[case::tab("a\tb", "a   b")]
#[case::cut_at_the_edge("abcdefghijklmnop", "abcdefghi…")]
// The marker replaces the wide character that ends at the edge, whose first cell would cover it.
#[case::cut_after_a_wide_character_at_the_edge("日日日日日日", "日 日 日 日  …")]
fn text_shows_escaped_and_cut(#[case] text: &str, #[case] shown: &str) {
    let area = Rect::new(0, 0, 10, 1);
    let mut buffer = Buffer::empty(area);

    write(&mut buffer, area, text, |_| Style::new());

    assert_eq!(row(&buffer), shown);
}

/// A caller may pass an area that reaches past the buffer, such as a header's area after a long path, and the text must
/// stay in the buffer rather than panic.
#[rstest]
#[case::wider_than_the_buffer(Rect::new(4, 0, 20, 1), "    a lon…")]
#[case::right_of_the_buffer(Rect::new(12, 0, 5, 1), "")]
#[case::below_the_buffer(Rect::new(0, 3, 10, 1), "")]
fn text_stays_inside_the_buffer(#[case] area: Rect, #[case] shown: &str) {
    let mut buffer = Buffer::empty(Rect::new(0, 0, 10, 1));

    write(&mut buffer, area, "a long line that doesn't fit", |_| Style::new());

    assert_eq!(row(&buffer), shown);
}

#[rstest]
#[case::tab("a\tb", 2, "  b")]
#[case::wide_character("日abc", 1, " abc")]
#[case::control_character("a\u{7}b", 2, "Gb")]
fn horizontal_scrolling_counts_display_columns(#[case] text: &str, #[case] column: u16, #[case] shown: &str) {
    let area = Rect::new(0, 0, 10, 1);
    let mut buffer = Buffer::empty(area);

    write_scrolled(&mut buffer, area, text, column, None, |_| Style::new());

    assert_eq!(row(&buffer), shown);
}

#[test]
fn write_wrapped_skips_zero_width_clusters_at_area_edge_without_panicking() {
    let area = Rect::new(0, 0, 10, 1);
    let mut buffer = Buffer::empty(area);

    let x = write_wrapped(&mut buffer, area, "aaaaaaaaaa\u{200b}", false, |_| Style::new());

    assert_eq!(x, 10);
    assert_eq!(row(&buffer), "aaaaaaaaaa");
}
