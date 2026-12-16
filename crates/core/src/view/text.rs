//! Writes text into the buffer cell by cell, so that control characters can't move the terminal's cursor and drawing a
//! line costs time in proportion to the visible cells it fills rather than to its total length. That keeps wide lines
//! within the constant-time per-frame budget of [`crate::app`] and [`super`].

use ratatui::{buffer::Buffer, layout::Rect, style::Style};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::view::theme;

#[cfg(test)]
mod tests;

/// A window onto the scrollable columns of a row.
#[derive(Clone, Copy)]
pub(crate) struct Viewport {
    pub(crate) area: Rect,
    pub(crate) column: u16,
}

impl Viewport {
    /// Splits a row into a fixed gutter and a scrollable viewport, and draws the separator between them.
    pub(crate) fn with_gutter(buffer: &mut Buffer, row: Rect, width: u16, column: u16) -> (Rect, Self) {
        let fixed = Rect {
            width: width.min(row.width.saturating_sub(1)),
            ..row
        };

        if !row.is_empty()
            && let Some(cell) = buffer.cell_mut((fixed.right(), row.y))
        {
            cell.set_symbol("┊").set_style(theme::DIM);
        }

        let area = from_column(row, fixed.right().saturating_add(1));

        (fixed, Self { area, column })
    }

    /// The visible part of a segment starting at column `left` of the scrollable row, with an offset into the segment.
    pub(crate) fn segment(self, left: usize, width: usize) -> Option<Self> {
        let column = usize::from(self.column);
        let start = left.max(column);
        let end = left.saturating_add(width).min(column + usize::from(self.area.width));
        if start >= end {
            return None;
        }

        Some(Self {
            area: Rect {
                x: self.area.x + (start - column) as u16,
                width: (end - start) as u16,
                ..self.area
            },
            column: (start - left) as u16,
        })
    }
}

/// Tracks the furthest column a pane's scrollable rows can scroll to horizontally during a draw.
#[derive(Clone, Copy, Default)]
pub(crate) struct ScrollBound {
    column: u16,
    max: u16,
}

impl ScrollBound {
    pub(crate) fn new(column: u16) -> Self {
        Self { column, max: 0 }
    }

    /// The first column of text that the pane shows.
    pub(crate) fn column(self) -> u16 {
        self.column
    }

    pub(crate) fn max(self) -> u16 {
        self.max
    }

    fn record(&mut self, overflow: u16, unused: u16) {
        let limit = if overflow > 0 {
            self.column.saturating_add(overflow)
        } else {
            self.column.saturating_sub(unused)
        };
        self.max = self.max.max(limit);
    }
}

/// Writes `text` on the row `area.y` from `area.x`, styling each grapheme cluster with the style that `style_at`
/// gives its first byte, and returns the column after the text. The text stays within `area` and the buffer, and where
/// it doesn't fit, it ends with a marker. Control characters show as `^X` or `<XX>`, and characters that reorder text,
/// such as a right-to-left override, as their code point, so that they can't garble the screen.
pub(crate) fn write(buffer: &mut Buffer, area: Rect, text: &str, style_at: impl FnMut(usize) -> Style) -> u16 {
    write_scrolled(buffer, area, text, 0, None, style_at)
}

/// Writes the part of `text` from `column` on, keeping tab stops relative to the start of the text. When `bound` is
/// given, measures up to [`SCROLL_LOOKAHEAD`] columns past the right edge of `area` to record the pane's horizontal
/// scroll limit without scanning arbitrarily long lines.
pub(crate) fn write_scrolled(
    buffer: &mut Buffer,
    area: Rect,
    text: &str,
    column: u16,
    bound: Option<&mut ScrollBound>,
    mut style_at: impl FnMut(usize) -> Style,
) -> u16 {
    let area = area.intersection(buffer.area);
    if area.is_empty() {
        return area.x;
    }

    let column = usize::from(column);
    let end_col = column + usize::from(area.width);
    let lookahead = if bound.is_some() { SCROLL_LOOKAHEAD } else { 0 };
    let scan_end = end_col + lookahead;
    let limit = text.floor_char_boundary(scan_end * BYTES_PER_CELL);
    let mut position = 0;
    let mut x = area.x;
    // The cut marker may replace the last grapheme, including all its cells if it is wide.
    let mut last = x;
    let mut cut_at = None;
    let mut escaped = [0u8; 16];

    for (byte, cluster) in text[..limit].grapheme_indices(true) {
        let first = cluster.chars().next().unwrap_or_default();
        let (cells, replacement) = if first == '\t' {
            let cells = TAB_WIDTH - position % TAB_WIDTH;

            (cells, Some(&"    "[..cells]))
        } else if let Some(escaped) = escape(first, &mut escaped) {
            (escaped.len(), Some(escaped))
        } else {
            (cluster.width(), None)
        };

        let hidden = column.saturating_sub(position);
        position += cells;
        if cut_at.is_some() {
            if position >= scan_end {
                break;
            }
            continue;
        }
        if cells <= hidden {
            continue;
        }

        let shown = cells - hidden;
        if shown > usize::from(area.right() - x) {
            cut_at = Some(cut(buffer, area, x, last));
            if bound.is_none() || position >= scan_end {
                break;
            }
            continue;
        }

        let shown = shown as u16;
        let style = style_at(byte);
        last = x;

        if let Some(replacement) = replacement {
            let style = if first == '\t' {
                style
            } else {
                style.patch(theme::ESCAPED)
            };
            for index in hidden..replacement.len() {
                buffer[(x, area.y)]
                    .set_symbol(&replacement[index..=index])
                    .set_style(style);
                x += 1;
            }
        } else {
            // The terminal can't draw just the part of a wide character that remains after scrolling.
            if hidden == 0 {
                buffer[(x, area.y)].set_symbol(cluster).set_style(style);

                for skipped in 1..shown {
                    buffer[(x + skipped, area.y)].reset();
                }
            }

            x += shown;
        }
    }

    if limit < text.len() {
        if cut_at.is_none() {
            cut_at = Some(cut(buffer, area, x, last));
        }

        position = scan_end;
    }

    if let Some(bound) = bound {
        let overflow = position.saturating_sub(end_col).min(SCROLL_LOOKAHEAD) as u16;
        let unused = end_col.saturating_sub(position) as u16;
        bound.record(overflow, unused);
    }

    cut_at.unwrap_or(x)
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

/// Writes styled spans from `column` on. Tab stops count from the start of the text.
pub(crate) fn write_scrolled_spans<'a>(
    buffer: &mut Buffer,
    area: Rect,
    column: u16,
    bound: Option<&mut ScrollBound>,
    spans: impl IntoIterator<Item = (&'a str, Style)>,
) {
    if column == 0 && bound.is_none() {
        write_spans(buffer, area, spans);
        return;
    }

    let lookahead = if bound.is_some() { SCROLL_LOOKAHEAD } else { 0 };
    // Keep enough extra bytes for the writer to tell that it cut the text at its scan limit.
    let limit = (usize::from(area.width) + usize::from(column) + lookahead) * BYTES_PER_CELL + 4;
    let mut joined = String::new();
    let mut styles = Vec::new();
    for (text, style) in spans.into_iter().filter(|(text, _)| !text.is_empty()) {
        let end = text.floor_char_boundary(limit - joined.len());
        joined.push_str(&text[..end]);
        styles.push((joined.len(), style));
        if end < text.len() {
            break;
        }
    }

    let mut styles = styles.into_iter().peekable();
    write_scrolled(buffer, area, &joined, column, bound, |byte| {
        while styles.next_if(|&(end, _)| end <= byte).is_some() {}

        styles.peek().map_or_else(Style::new, |&(_, style)| style)
    });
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

const TAB_WIDTH: usize = 4;

/// How many columns past the viewport [`write_scrolled`] measures to bound the next horizontal scroll step.
const SCROLL_LOOKAHEAD: usize = 32;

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
