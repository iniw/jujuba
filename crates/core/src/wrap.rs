//! Pure text-column measurement, word-aware soft wrapping, and diff-row column geometry shared between [`crate::app`]
//! and [`crate::view`].
//!
//! Keeping measurement and wrapping in one pure module ensures that scrolling, selection following, anchoring, mouse
//! hit-testing, and rendering always agree on how many visual rows a diff line takes, while keeping [`crate::app`] free
//! of any dependency on [`crate::view`].

use std::ops::Range;

use jujuba_model::Side;
use ratatui::layout::Rect;
use unicode_segmentation::UnicodeSegmentation as _;
use unicode_width::UnicodeWidthStr as _;

#[cfg(test)]
mod tests;

/// Wraps a single logical line into visual rows of at most `width` display columns, preferring whitespace boundaries
/// within a bounded lookback and falling back to character breaks. Preserves every byte verbatim without trimming
/// whitespace, and caps output at [`MAX_WRAP_ROWS`]. Always yields at least one [`WrapSlice`].
pub fn wrap_line(text: &str, width: usize) -> WrapSlices<'_> {
    WrapSlices {
        text,
        width,
        state: WrapState::At { offset: 0, emitted: 0 },
    }
}

/// Iterator over the visual rows of a logical line wrapped to `width` display columns.
pub struct WrapSlices<'a> {
    text: &'a str,
    width: usize,
    state: WrapState,
}

enum WrapState {
    At { offset: usize, emitted: usize },
    Done,
}

impl Iterator for WrapSlices<'_> {
    type Item = WrapSlice;

    fn next(&mut self) -> Option<Self::Item> {
        let WrapState::At { offset: start, emitted } = self.state else {
            return None;
        };

        if self.text.is_empty() || self.width == 0 {
            self.state = WrapState::Done;

            return Some(WrapSlice {
                bytes: 0..0,
                truncated: !self.text.is_empty(),
            });
        }

        if start >= self.text.len() {
            self.state = WrapState::Done;

            return None;
        }

        let rest = &self.text[start..];
        let max_lookback = (self.width / 4).min(MAX_WORD_LOOKBACK);
        let is_last_allowed = emitted + 1 >= MAX_WRAP_ROWS;

        // Fast path for printable ASCII (and ASCII + tabs) avoids UAX #29 grapheme segmentation and width tables.
        if let Some(slice) = next_ascii_slice(rest, start, self.width, max_lookback, is_last_allowed) {
            self.state = if slice.truncated || slice.bytes.end >= self.text.len() {
                WrapState::Done
            } else {
                WrapState::At {
                    offset: slice.bytes.end,
                    emitted: emitted + 1,
                }
            };

            return Some(slice);
        }

        let scan_end = self
            .text
            .floor_char_boundary(start.saturating_add(self.width.saturating_add(1).saturating_mul(BYTES_PER_CELL)));

        let mut breaker = WordBreaker::new();
        let mut escaped = [0u8; 16];

        for (local_byte, cluster) in self.text[start..scan_end].grapheme_indices(true) {
            let abs_byte = start + local_byte;
            let is_space = cluster.chars().all(char::is_whitespace);
            let (cells, _) = grapheme_cells(cluster, breaker.col, &mut escaped);

            if let Some(end) = breaker.step(abs_byte, cells, is_space, self.width, max_lookback, is_last_allowed) {
                self.state = if is_last_allowed {
                    WrapState::Done
                } else {
                    WrapState::At {
                        offset: end,
                        emitted: emitted + 1,
                    }
                };

                return Some(WrapSlice {
                    bytes: start..end,
                    truncated: is_last_allowed,
                });
            }
        }

        if scan_end < self.text.len() {
            self.state = if is_last_allowed {
                WrapState::Done
            } else {
                WrapState::At {
                    offset: scan_end,
                    emitted: emitted + 1,
                }
            };

            return Some(WrapSlice {
                bytes: start..scan_end,
                truncated: is_last_allowed,
            });
        }

        self.state = WrapState::Done;

        Some(WrapSlice {
            bytes: start..self.text.len(),
            truncated: false,
        })
    }
}

/// One visual row produced by wrapping a logical line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WrapSlice {
    /// Byte range within the logical line shown on this visual row.
    pub bytes: Range<usize>,

    /// Whether wrapping stopped at [`MAX_WRAP_ROWS`] (or at `width == 0`) with more text left after `bytes`.
    pub truncated: bool,
}

/// Number of visual rows `text` occupies when wrapped to `width` display columns (always in `1..=MAX_WRAP_ROWS`).
pub fn wrapped_height(text: &str, width: usize) -> u16 {
    if text.len() <= width && is_plain_ascii(text) {
        return 1;
    }

    u16::try_from(wrap_line(text, width).count()).expect("MAX_WRAP_ROWS fits in u16")
}

/// Number of visual rows an open comment line occupies when preceded by [`OUTDATED_COMMENT_PREFIX`], avoiding heap
/// allocation when it fits on one plain-ASCII row.
pub fn wrapped_outdated_comment_height(text: &str, width: usize) -> u16 {
    outdated_comment_for_wrap(text, width).map_or(1, |full| wrapped_height(&full, width))
}

/// Returns a bounded string combining [`OUTDATED_COMMENT_PREFIX`] and `text` when an open outdated comment line needs
/// wrapping or non-ASCII measurement, or `None` when it fits cleanly on one plain-ASCII row.
pub fn outdated_comment_for_wrap(text: &str, width: usize) -> Option<String> {
    if text.len().saturating_add(OUTDATED_COMMENT_PREFIX_WIDTH) <= width && is_plain_ascii(text) {
        return None;
    }

    // Bound allocation on huge single-line comments to what `MAX_WRAP_ROWS` rows can inspect, leaving trailing bytes so
    // the final row still marks `truncated = true`.
    let ascii_limit = MAX_WRAP_ROWS.saturating_mul(width).saturating_add(2);
    let prefix = if text.len() > ascii_limit
        && text.as_bytes()[..ascii_limit]
            .iter()
            .all(|byte| matches!(byte, b' '..=b'~' | b'\t'))
    {
        &text[..ascii_limit]
    } else {
        let scan_limit = MAX_WRAP_ROWS
            .saturating_add(1)
            .saturating_mul(width.saturating_add(1))
            .saturating_mul(BYTES_PER_CELL);

        if text.len() > scan_limit {
            &text[..text.floor_char_boundary(scan_limit)]
        } else {
            text
        }
    };

    let mut full = String::with_capacity(OUTDATED_COMMENT_PREFIX.len() + prefix.len());
    full.push_str(OUTDATED_COMMENT_PREFIX);
    full.push_str(prefix);

    Some(full)
}

/// Text-column widths for diff-pane rows within a body of `body_width` columns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiffRowWidths {
    body_width: u16,
}

impl DiffRowWidths {
    pub fn new(body_width: u16) -> Self {
        Self { body_width }
    }

    /// Gutter width in cells (before `┊`) for an inline diff row whose line numbers are `number_width` digits wide.
    pub fn inline_diff_gutter(number_width: usize) -> u16 {
        u16::try_from(2 * number_width + 1).unwrap_or(u16::MAX)
    }

    /// Gutter width in cells (before `┊`) for a description with `line_count` lines.
    pub fn description_gutter(line_count: usize) -> u16 {
        let digits = line_count.max(1).ilog10() as usize + 1;

        u16::try_from(digits).unwrap_or(u16::MAX)
    }

    /// Available text width for an inline diff row whose line numbers are `number_width` digits wide.
    pub fn inline_diff(self, number_width: usize) -> usize {
        let content = content_after_gutter(self.body_width, Self::inline_diff_gutter(number_width));

        // One column is taken by the `+` / `-` / ` ` diff sign.
        usize::from(content.saturating_sub(1))
    }

    /// Available text widths `(old, new)` for a split diff row whose line numbers are `number_width` digits wide.
    pub fn split_diff(self, number_width: Option<usize>) -> (usize, usize) {
        let layout = SplitRowLayout::new(Rect::new(0, 0, self.body_width, 1), number_width);

        // One column on each side is taken by the diff sign.
        (
            usize::from(layout.sides[0].1.width.saturating_sub(1)),
            usize::from(layout.sides[1].1.width.saturating_sub(1)),
        )
    }

    /// Available text width for a description line in a description with `line_count` lines.
    pub fn description_line(self, line_count: usize) -> usize {
        usize::from(content_after_gutter(
            self.body_width,
            Self::description_gutter(line_count),
        ))
    }

    /// Available text width for an inline comment in the diff pane, optionally constrained to one `half` in split view.
    pub fn comment_line(self, half: Option<Side>) -> usize {
        let area_width = match half {
            Some(side) => {
                let halves = SplitHalves::of(Rect::new(0, 0, self.body_width, 1));

                match side {
                    Side::Old => halves.left.width,
                    Side::New => halves.right.width,
                }
            }
            None => self.body_width,
        };

        usize::from(area_width).saturating_sub(DIFF_COMMENT_PREFIX_WIDTH)
    }
}

/// The halves of a split row in the diff pane: the old side on the left and the new side on the right, with a
/// separator between them in the same column on every row of the pane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SplitHalves {
    pub left: Rect,
    pub separator: Rect,
    pub right: Rect,
}

impl SplitHalves {
    /// Splits `area` into left, separator, and right rectangles.
    pub fn of(area: Rect) -> Self {
        let half = area.width / 2;
        let left = Rect {
            width: half.saturating_sub(1),
            ..area
        };
        let separator = Rect {
            x: area.x + left.width,
            width: half.min(1),
            ..area
        };

        Self {
            left,
            separator,
            right: from_column(area, area.x + half),
        }
    }
}

/// Column layout of one split diff row, sharing the left line-number gutter across both halves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SplitRowLayout {
    pub halves: SplitHalves,

    /// Shared fixed gutter on the left (before `┊`) and the column width of each side's line number, if known.
    pub gutter: Option<(Rect, u16)>,

    /// `(number_slot, content_area)` for `[Side::Old, Side::New]`.
    pub sides: [(Rect, Rect); 2],
}

impl SplitRowLayout {
    /// Lays out a split diff row inside `row` with `number_width` digits per line number.
    pub fn new(row: Rect, number_width: Option<usize>) -> Self {
        let halves = SplitHalves::of(row);
        let gutter = number_width.map(|width| {
            let digits = u16::try_from(width).unwrap_or(u16::MAX);
            let fixed_width = 2u16
                .saturating_mul(digits)
                .saturating_add(1)
                .min(halves.left.width.saturating_sub(1))
                .min(row.width.saturating_sub(1));
            let fixed = Rect {
                width: fixed_width,
                ..row
            };
            let content = from_column(row, fixed.right().saturating_add(1));

            (fixed, content, digits)
        });

        let side_rects = |of: Side, half: Rect| {
            let number = gutter.map_or(Rect::default(), |(fixed, _, digits)| {
                let start = if of == Side::Old { 0 } else { digits.saturating_add(1) };
                let slot = from_column(fixed, fixed.x.saturating_add(start));

                Rect {
                    width: digits.min(slot.width),
                    ..slot
                }
            });
            let content = gutter.map_or(half, |(_, content, _)| half.intersection(content));

            (number, content)
        };

        Self {
            halves,
            gutter: gutter.map(|(fixed, _, digits)| (fixed, digits)),
            sides: [side_rects(Side::Old, halves.left), side_rects(Side::New, halves.right)],
        }
    }
}

/// Visual width in cells and optional ASCII replacement of `cluster` starting at display column `column`.
pub fn grapheme_cells<'a>(cluster: &str, column: usize, escaped: &'a mut [u8; 16]) -> (usize, Option<&'a str>) {
    let first = cluster.chars().next().unwrap_or_default();

    if first == '\t' {
        let cells = TAB_WIDTH - column % TAB_WIDTH;

        (cells, Some(&"    "[..cells]))
    } else if let Some(escaped) = escape(first, escaped) {
        (escaped.len(), Some(escaped))
    } else {
        (cluster.width(), None)
    }
}

/// Whether every byte of `text` is printable ASCII (`0x20..=0x7e`), meaning each byte is one grapheme cluster and one
/// display column with no tabs or control escapes.
pub fn is_plain_ascii(text: &str) -> bool {
    text.bytes().all(|byte| matches!(byte, b' '..=b'~'))
}

/// The part of `area` from the column `x` on.
pub fn from_column(area: Rect, x: u16) -> Rect {
    let x = x.clamp(area.x, area.right());

    Rect {
        x,
        width: area.right() - x,
        ..area
    }
}

/// The most bytes per cell that a line may need: a grapheme cluster with combining marks takes several characters, and
/// text beyond this many bytes per cell cannot fit, so scanning stops there.
pub const BYTES_PER_CELL: usize = 32;

/// Maximum visual rows a single logical line wraps into before truncating with an ellipsis on the final row. Bounds
/// per-frame work on pathological single-line files such as minified bundles.
pub const MAX_WRAP_ROWS: usize = 64;

/// Leading indentation drawn before the `"┃ "` bar of an inline comment in the diff pane.
pub const DIFF_COMMENT_INDENT: &str = "    ";

/// Prefix shown before the first line of an open outdated inline comment.
pub const OUTDATED_COMMENT_PREFIX: &str = "Outdated · ";

/// Tracks display column and the latest whitespace-to-word boundary within one visual row.
struct WordBreaker {
    col: usize,
    has_non_space: bool,
    prev_is_space: bool,
    word_break: Option<(usize, usize)>,
}

impl WordBreaker {
    fn new() -> Self {
        Self {
            col: 0,
            has_non_space: false,
            prev_is_space: false,
            word_break: None,
        }
    }

    /// Consumes a cluster starting at `byte` with display width `cells`. Returns `Some(end)` when a positive-width
    /// cluster would overflow `width`, choosing the last word break within `max_lookback` unless `is_last_allowed` or
    /// `is_space`.
    fn step(
        &mut self,
        byte: usize,
        cells: usize,
        is_space: bool,
        width: usize,
        max_lookback: usize,
        is_last_allowed: bool,
    ) -> Option<usize> {
        if self.has_non_space && self.prev_is_space && !is_space {
            self.word_break = Some((byte, self.col));
        }

        if cells > 0 && self.col > 0 && self.col + cells > width {
            let end = if is_last_allowed {
                byte
            } else {
                match self.word_break {
                    Some((break_byte, break_col)) if !is_space && self.col - break_col <= max_lookback => break_byte,
                    _ => byte,
                }
            };

            return Some(end);
        }

        self.col += cells;
        self.prev_is_space = is_space;

        if !is_space {
            self.has_non_space = true;
        }

        None
    }
}

/// Computes the next wrapped slice directly on bytes when the visible prefix is printable ASCII (plus optional tabs).
/// Returns `None` if a non-ASCII or control byte could affect grapheme boundaries or column width within the slice.
fn next_ascii_slice(
    rest: &str,
    start: usize,
    width: usize,
    max_lookback: usize,
    is_last_allowed: bool,
) -> Option<WrapSlice> {
    let bytes = rest.as_bytes();

    if bytes.len() <= width && is_plain_ascii(rest) {
        return Some(WrapSlice {
            bytes: start..start + bytes.len(),
            truncated: false,
        });
    }

    let mut breaker = WordBreaker::new();

    for (index, &byte) in bytes.iter().enumerate() {
        let (cells, is_space) = match byte {
            b'\t' => (TAB_WIDTH - breaker.col % TAB_WIDTH, true),
            b' ' => (1, true),
            b'!'..=b'~' => (1, false),
            _ => return None,
        };

        if let Some(end) = breaker.step(index, cells, is_space, width, max_lookback, is_last_allowed) {
            // A non-ASCII byte right after the overflowing ASCII byte could be a combining mark attaching to it (for
            // example `" \u{0301}"` is a non-space cluster in UAX #29); fall back to the Unicode loop.
            if bytes.get(index + 1).is_some_and(|&next| !next.is_ascii()) {
                return None;
            }

            return Some(WrapSlice {
                bytes: start..start + end,
                truncated: is_last_allowed,
            });
        }
    }

    Some(WrapSlice {
        bytes: start..start + bytes.len(),
        truncated: false,
    })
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

/// Columns remaining after a fixed gutter of `gutter` cells and its 1-cell `┊` separator.
fn content_after_gutter(body_width: u16, gutter: u16) -> u16 {
    let fixed = gutter.min(body_width.saturating_sub(1));

    body_width.saturating_sub(fixed.saturating_add(1))
}

/// Whether `character` changes the direction of the text after it, which a terminal would apply to the rest of the
/// row: the marks and the embeddings, overrides and isolates of Unicode's bidirectional algorithm.
fn is_bidi_control(character: char) -> bool {
    matches!(character, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// Visual width of a horizontal tab stop, in cells.
const TAB_WIDTH: usize = 4;

/// Maximum columns to look back for a whitespace break before falling back to a character break.
const MAX_WORD_LOOKBACK: usize = 20;

/// Width in cells of the `"    ┃ "` prefix drawn before each visual row of an inline comment in the diff pane.
const DIFF_COMMENT_PREFIX_WIDTH: usize = DIFF_COMMENT_INDENT.len() + 2;

/// Display width in cells of [`OUTDATED_COMMENT_PREFIX`].
const OUTDATED_COMMENT_PREFIX_WIDTH: usize = 11;
