//! Writes text into the buffer cell by cell, so that a line costs time in proportion to the cells it fills rather than
//! to its length, and so that control characters can't move the terminal's cursor.

use ratatui::{buffer::Buffer, layout::Rect, style::Style};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::view::theme;

#[cfg(test)]
mod tests;

/// Writes `text` on the row `area.y` from `area.x`, styling each grapheme cluster with the style that `style_at`
/// gives its first byte, and returns the column after the text. The text stays within `area` and the buffer, and where
/// it doesn't fit, it ends with a marker. Control characters show as `^X` or `<XX>`, and characters that reorder text,
/// such as a right-to-left override, as their code point, so that they can't garble the screen.
pub(crate) fn write(buffer: &mut Buffer, area: Rect, text: &str, mut style_at: impl FnMut(usize) -> Style) -> u16 {
    /// The width of a tab stop.
    const TAB_WIDTH: u16 = 4;

    let area = area.intersection(buffer.area);
    if area.is_empty() {
        return area.x;
    }
    let right = area.right();
    let mut x = area.x;
    // The first column of the last cluster that the text drew.
    let mut last = area.x;
    let limit = text.floor_char_boundary(usize::from(area.width) * BYTES_PER_CELL);
    let mut escaped = [0u8; 16];

    for (start, cluster) in text[..limit].grapheme_indices(true) {
        let style = style_at(start);
        let first = cluster.chars().next().unwrap_or_default();

        if first == '\t' {
            let cells = TAB_WIDTH - (x - area.x) % TAB_WIDTH;
            if x + cells > right {
                return cut(buffer, area, x, last);
            }
            last = x;
            for _ in 0..cells {
                buffer[(x, area.y)].set_symbol(" ").set_style(style);
                x += 1;
            }
        } else if let Some(escape) = escape(first, &mut escaped) {
            if x + u16::try_from(escape.len()).unwrap_or(u16::MAX) > right {
                return cut(buffer, area, x, last);
            }
            last = x;
            for index in 0..escape.len() {
                buffer[(x, area.y)]
                    .set_symbol(&escape[index..=index])
                    .set_style(style.patch(theme::ESCAPED));
                x += 1;
            }
        } else {
            let cells = u16::try_from(cluster.width()).unwrap_or(u16::MAX);
            if cells == 0 {
                continue;
            }
            if x.saturating_add(cells) > right {
                return cut(buffer, area, x, last);
            }
            last = x;
            buffer[(x, area.y)].set_symbol(cluster).set_style(style);
            for skipped in 1..cells {
                buffer[(x + skipped, area.y)].reset();
            }
            x += cells;
        }
    }

    if limit < text.len() {
        return cut(buffer, area, x, last);
    }

    x
}

/// Writes each text of `spans` with its style, one after the other, as [`write()`] does, and returns the column after
/// them.
pub(crate) fn write_spans<'a>(
    buffer: &mut Buffer,
    mut area: Rect,
    spans: impl IntoIterator<Item = (&'a str, Style)>,
) -> u16 {
    for (text, style) in spans {
        area = from_column(area, write(buffer, area, text, |_| style));
    }

    area.x
}

/// The part of `area` from the column `x` on.
pub(crate) fn from_column(area: Rect, x: u16) -> Rect {
    let x = x.clamp(area.x, area.right());

    Rect {
        x,
        width: area.right() - x,
        ..area
    }
}

/// The most bytes per cell that a line may need: a grapheme cluster with combining marks takes several characters, and
/// the text beyond this many bytes per cell can't fit, so it is never scanned.
pub(crate) const BYTES_PER_CELL: usize = 32;

/// Puts the marker of a cut line at the last cell of `area`, or at `x` if the line ends before it. Where the marker
/// takes a cell of the last cluster that the line drew, from the column `last`, the rest of the cluster goes too, so
/// that a wide character doesn't cover the marker.
fn cut(buffer: &mut Buffer, area: Rect, x: u16, last: u16) -> u16 {
    /// The marker at the right edge of a line that doesn't fit.
    const CUT_MARKER: &str = "…";

    let marker = x.min(area.right() - 1);
    if marker < x {
        for column in last..marker {
            buffer[(column, area.y)].set_symbol(" ");
        }
    }
    buffer[(marker, area.y)]
        .set_symbol(CUT_MARKER)
        .set_style(theme::ESCAPED);

    area.right()
}

/// Whether `character` changes the direction of the text after it, which a terminal would apply to the rest of the
/// row: the marks and the embeddings, overrides and isolates of Unicode's bidirectional algorithm.
fn is_bidi_control(character: char) -> bool {
    matches!(character, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// Writes how `character` shows escaped into `buffer`, and returns it, if it must be escaped: `^X` for an ASCII control
/// character, `<XX>` for another control character, and `<U+XXXX>` for a bidi control character.
fn escape(character: char, buffer: &mut [u8; 16]) -> Option<&str> {
    use std::io::Write as _;

    let mut cursor = std::io::Cursor::new(&mut buffer[..]);
    let result = match u32::from(character) {
        code @ 0..0x20 => write!(cursor, "^{}", char::from_u32(code + 0x40).unwrap_or('?')),
        0x7f => write!(cursor, "^?"),
        code if character.is_control() => write!(cursor, "<{code:02x}>"),
        code if is_bidi_control(character) => write!(cursor, "<U+{code:04X}>"),
        _ => return None,
    };
    result.expect("an escape fits in 16 bytes");
    let len = usize::try_from(cursor.position()).expect("the escape is short");

    Some(std::str::from_utf8(&buffer[..len]).expect("the escape is ASCII"))
}
