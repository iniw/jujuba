//! Draws the diff pane: the lines in view, from the scroll position down.

use std::{
    iter::{self, Peekable},
    ops::Range,
};

use itertools::Either;
use jujuba_diff::{RowHighlight, RowKind};
use jujuba_model::{LineNumber, Side};
use ratatui::{Frame, buffer::Buffer, layout::Rect, style::Style};

use crate::{
    app::{App, EvolutionPlace},
    view::{
        Scrollbar, comments, display_title, draw_pane_border,
        fields::{self, Field, Kind},
        folder_name,
        panes::{
            DiffBody, DiffHeader, DiffItem, DiffPane, DiffSide, DiffText, EndingNote, FileLabel, PaneModel as _,
            RowSides, SelectedTokens, Shown, SideLine,
        },
        pulse, text, theme,
    },
};

/// Draws the diff pane in `area`, with its text from the column `column`, and returns the furthest column it can
/// scroll to horizontally.
pub(super) fn draw(app: &App, frame: &mut Frame, area: Rect, column: u16) -> u16 {
    if area.is_empty() {
        return 0;
    }

    let pane = DiffPane::new(app);
    let pane_frame = pane.frame();
    let border = theme::pane_border(pane_frame.is_focused, pane_frame.is_extending);
    let body = draw_pane_border(frame, area, header(app, pane.header()), border);

    match pane.body() {
        DiffBody::Listing => {
            text::write(frame.buffer_mut(), body, "  Diffing…", |_| theme::DIM);
            return 0;
        }
        DiffBody::Failed(error) => {
            text::write(frame.buffer_mut(), body, &format!("  {error}"), |_| theme::ERROR);
            return 0;
        }
        DiffBody::Lines => {}
    }

    Scrollbar {
        count: pane.len() as u32,
        first: pane_frame.first,
        mark: pane_frame.position_line,
    }
    .draw(frame, area, border);
    let mut bound = text::ScrollBound::new(column);
    let buffer = frame.buffer_mut();

    for (y, line) in pane.visible() {
        let row = Rect { y, height: 1, ..body };
        draw_item(buffer, row, line.item, &mut bound);

        if let Some(pulse) = line.pulse {
            pulse::draw(buffer, row, pulse.progress(), app.truecolor());
        }
    }

    bound.max()
}

/// The fields of the pane's header: the entries that the pane shows, or the version with its place in the evolution,
/// age, origin and line counts, and whether the hunks show inline because the pane is too narrow for side by side.
fn header(app: &App, header: DiffHeader<'_>) -> Vec<Field> {
    let mut fields = vec![Field::name("Diff")];

    match header.shown {
        Shown::Nothing | Shown::Files(0) => {}
        Shown::Description => fields.push(Field::text(Kind::Subject, "description")),
        Shown::File(file) => fields.push(Field::text(Kind::Subject, file_label(file))),
        Shown::Folder(directory) => fields.push(Field::text(Kind::Subject, folder_name(directory))),
        Shown::Files(count) => fields.push(Field::count(count, "file")),
        Shown::Version { place, at, origin } => {
            // The version's place in the evolution, such as `Version 3 of 5`, with a ✓ on the version that the user
            // last reviewed.
            fields.extend(place.map(|place| {
                let version = match place {
                    EvolutionPlace::Version {
                        number,
                        recorded,
                        reviewed,
                    } => {
                        let mark = if reviewed { " ✓" } else { "" };

                        format!("Version {number} of {recorded}{mark}")
                    }
                    EvolutionPlace::SinceReview => "Since your review".to_owned(),
                    EvolutionPlace::Unlisted => "loading…".to_owned(),
                    EvolutionPlace::Nowhere { recorded } => format!("–/{recorded}"),
                };
                Field::text(Kind::Place, version)
            }));
            fields.extend(at.map(|at| Field::age(at, app.now().timestamp)));
            fields.extend(origin.map(|origin| Field::text(Kind::Subject, origin)));
        }
    }

    fields.extend(header.lines.map(Field::lines));
    fields.extend(header.progress.map(|(shown, total)| Field::progress_of(shown, total)));
    fields.extend(
        header
            .notes
            .into_iter()
            .map(|note| Field::new(Kind::Note, vec![(note.into_owned(), theme::DIM)])),
    );

    if header.is_inline_for_width {
        fields.push(Field::text(Kind::Note, "inline: too narrow"));
    }

    fields
}

/// Draws `item`, what a line of the diff pane shows, in `area`, which is one line high: a header, a line of a
/// description or a diff, a placeholder or a comment, filled with the selection's colour where it shows a selected
/// node.
fn draw_item(buffer: &mut Buffer, area: Rect, item: DiffItem<'_>, bound: &mut text::ScrollBound) {
    let fill = |buffer: &mut Buffer, is_selected: bool| {
        if is_selected {
            buffer.set_style(area, theme::SELECTED);
        }
    };

    match item {
        DiffItem::DescriptionHeader {
            change,
            progress,
            is_selected,
        } => {
            fill(buffer, is_selected);

            let mut label = fields::change_id(change.id.as_ref(), change.prefix_len, theme::CHANGE_PREFIX);
            for (_, style) in &mut label {
                *style = theme::HEADER.patch(*style);
            }

            label.push((" description".to_owned(), theme::HEADER));
            let mut row = vec![Field::name("▸"), Field::new(Kind::Subject, label)];
            row.extend(progress.map(|(description, total)| Field::progress_of(description, total)));
            draw_fields(buffer, area, row);
        }

        DiffItem::DescriptionLine {
            number,
            line_count,
            text,
            is_selected,
            selected_tokens,
            matches,
            commented,
        } => {
            fill(buffer, is_selected);
            let width = line_count.ilog10() as usize + 1;
            let (fixed, viewport) = text::Viewport::with_gutter(buffer, area, width as u16, bound.column());
            text::write(buffer, fixed, &format!("{number:>width$}"), |_| theme::DIM);
            let mut bytes = selected_bytes(
                &selected_tokens,
                text,
                usize::from(bound.column()) + usize::from(viewport.area.width),
            )
            .peekable();
            text::write_scrolled(buffer, viewport.area, text, viewport.column, Some(bound), |byte| {
                let style = commented_style(search_match(Style::new(), matches, byte), &commented, byte);

                selected_style(&selected_tokens, style, &mut bytes, byte)
            });
        }

        DiffItem::DescriptionPlaceholder {
            is_unchanged,
            title,
            is_selected,
        } => {
            fill(buffer, is_selected);
            // The description is unchanged or else empty, and the title of an empty description is jj's placeholder.
            let label = if is_unchanged {
                "  description unchanged · "
            } else {
                "  "
            };

            let (title, title_style) = display_title(title, theme::DESCRIPTION_PLACEHOLDER);
            text::write_spans(
                buffer,
                area,
                [(label, theme::DIM), (title, theme::DIM.patch(title_style))],
            );
        }

        DiffItem::FileHeader {
            file,
            path_matches,
            progress,
            notes,
            is_selected,
        } => {
            fill(buffer, is_selected);
            let label = file_label(file);
            // The label ends with the path, which the search's matches of paths highlight.
            let path_start = label.len() - file.path.as_ref().len();
            let mut spans: Vec<(String, Style)> = Vec::new();
            for (byte, character) in label.char_indices() {
                let style = match byte.checked_sub(path_start) {
                    Some(byte) => search_match(theme::HEADER, path_matches, byte),
                    None => theme::HEADER,
                };
                match spans.last_mut() {
                    Some((text, last)) if *last == style => text.push(character),
                    _ => spans.push((character.to_string(), style)),
                }
            }

            let mut row = vec![Field::name("▸"), Field::new(Kind::Subject, spans)];
            row.extend(progress.map(|(file, total)| Field::progress_of(file, total)));
            row.extend(
                notes
                    .into_iter()
                    .map(|note| Field::new(Kind::Note, vec![(note.into_owned(), theme::DIM)])),
            );
            draw_fields(buffer, area, row);
        }

        DiffItem::DiffPlaceholder { error: Some(error) } => {
            text::write(buffer, area, &format!("  {error}"), |_| theme::ERROR);
        }
        DiffItem::DiffPlaceholder { error: None } => {
            text::write(buffer, area, "  Diffing…", |_| theme::DIM);
        }

        DiffItem::HunkHeader {
            header,
            is_reviewed,
            fallback,
            is_selected,
            is_split,
        } => {
            fill(buffer, is_selected);
            // Side by side, the header is on the old side, and the separator goes through it as through every row of
            // the hunk.
            let area = match is_split {
                true => {
                    let halves = Halves::of(area);
                    halves.draw_separator(buffer, false);

                    halves.left
                }
                false => area,
            };
            let x = text::write(buffer, area, &header, |_| theme::DIM);
            let area = text::from_column(area, x + 2);
            let x = match is_reviewed {
                Some(true) => text::write(buffer, area, "✓", |_| theme::REVIEWED),
                Some(false) => text::write(buffer, area, "○", |_| theme::DIM),
                None => area.x,
            };
            if let Some(reason) = fallback {
                let area = text::from_column(area, x);
                text::write(buffer, area, &format!(" · word mode: {reason}"), |_| theme::DIM);
            }
        }

        DiffItem::Rows {
            sides: RowSides::Inline(side),
            number_width,
            is_whole_file,
        } => {
            if side.is_selected {
                buffer.set_style(area, theme::SELECTED);
            }

            draw_side(buffer, area, &side, number_width, is_whole_file, None, bound);
        }

        DiffItem::Rows {
            sides: RowSides::Split { old, new },
            number_width,
            is_whole_file,
        } => {
            let halves = Halves::of(area);
            // The numbers of both sides are in one gutter at the left of the row.
            let gutter = number_width.map(|width| {
                // The screen is far narrower than a number of digits that doesn't fit its coordinates.
                let width = u16::try_from(width).unwrap_or(u16::MAX);
                let (fixed, viewport) = text::Viewport::with_gutter(
                    buffer,
                    area,
                    (2 * width + 1).min(halves.left.width.saturating_sub(1)),
                    bound.column(),
                );

                (fixed, viewport.area, width)
            });

            for (side, half, of) in [(&old, halves.left, Side::Old), (&new, halves.right, Side::New)] {
                let number = gutter.map_or(Rect::default(), |(fixed, _, width)| {
                    let start = if of == Side::Old { 0 } else { width + 1 };
                    let area = text::from_column(fixed, fixed.x + start);

                    Rect {
                        width: width.min(area.width),
                        ..area
                    }
                });
                let area = gutter.map_or(half, |(_, content, _)| half.intersection(content));

                if side.is_selected {
                    buffer.set_style(area, theme::SELECTED);
                    buffer.set_style(number, theme::SELECTED);
                }

                draw_side(
                    buffer,
                    area,
                    side,
                    number_width,
                    is_whole_file,
                    Some((of, number)),
                    bound,
                );
            }

            let are_both_selected = old.is_selected && new.is_selected;

            if are_both_selected && let Some((fixed, _, _)) = gutter {
                let gutter = Rect {
                    width: (fixed.width + 1).min(area.width),
                    ..fixed
                };
                buffer.set_style(gutter, theme::SELECTED);
            }

            halves.draw_separator(buffer, are_both_selected);
        }

        DiffItem::Whole { note, is_selected } => {
            fill(buffer, is_selected);

            if let Some(note) = note {
                text::write(buffer, area, &format!("  {note}"), |_| theme::DIM);
            }
        }

        DiffItem::Comment { comment, half } => {
            let area = match half {
                Some(side) => {
                    let halves = Halves::of(area);
                    halves.draw_separator(buffer, false);

                    match side {
                        Side::Old => halves.left,
                        Side::New => halves.right,
                    }
                }
                None => area,
            };
            let viewport = text::Viewport {
                area,
                column: bound.column(),
            };
            comments::draw_line(buffer, viewport, &comment, "    ", bound);
        }
    }
}

/// Draws `side`, a side of a row of a hunk, in `area`: its line with both line numbers inline, or with its side's
/// number in `split`, the side and the area of its number in the gutter that the sides share.
fn draw_side(
    buffer: &mut Buffer,
    area: Rect,
    side: &DiffSide<'_>,
    number_width: Option<usize>,
    is_whole_file: bool,
    split: Option<(Side, Rect)>,
    bound: &mut text::ScrollBound,
) {
    let line = match &side.line {
        SideLine::Empty => return,
        SideLine::Loading => {
            text::write(buffer, area, "  …", |_| theme::DIM);
            return;
        }
        SideLine::Text(line) => line,
    };
    let x = draw_diff_text(
        buffer,
        area,
        line,
        number_width.unwrap_or(0),
        is_whole_file,
        split,
        bound,
    );
    let ending = match line.ending {
        Some(EndingNote::NoNewline) => " no newline at end",
        Some(EndingNote::CrLf) => " CRLF",
        None => return,
    };
    text::write(buffer, text::from_column(area, x), ending, |_| theme::DIM);
}

/// Draws `line`, a line of a diff: its line numbers of `width` digits in the gutter, and the sign and the text.
///
/// The syntax gives the text its foreground. Without it, a removed or added row is red or green, and its changed words
/// have a darker background too; with it, the sign is red or green, and the changed words only have the background.
/// The rows of an added or deleted file, `is_whole_file`, are all changed, so they only have the sign's colour, and
/// the text keeps the syntax's colours or the default foreground. Returns the column after the text.
fn draw_diff_text(
    buffer: &mut Buffer,
    area: Rect,
    line: &DiffText<'_>,
    width: usize,
    is_whole_file: bool,
    split: Option<(Side, Rect)>,
    bound: &mut text::ScrollBound,
) -> u16 {
    let column = bound.column();
    let number = |number: Option<LineNumber>| match number {
        Some(number) => format!("{:>width$}", number.get()),
        None => " ".repeat(width),
    };
    let (old, new, sign, sign_style, base, changed) = match (line.kind, is_whole_file, line.syntax.is_some()) {
        (RowKind::Context { old, new }, ..) => (Some(old), Some(new), " ", theme::DIM, Style::new(), Style::new()),
        (RowKind::Removed { old }, true, _) => (Some(old), None, "-", theme::REMOVED, Style::new(), Style::new()),
        (RowKind::Added { new }, true, _) => (None, Some(new), "+", theme::ADDED, Style::new(), Style::new()),
        (RowKind::Removed { old }, false, false) => {
            (Some(old), None, "-", theme::DIM, theme::REMOVED, theme::REMOVED_CHANGE)
        }
        (RowKind::Removed { old }, false, true) => (
            Some(old),
            None,
            "-",
            theme::REMOVED,
            Style::new(),
            theme::REMOVED_BACKGROUND,
        ),
        (RowKind::Added { new }, false, false) => (None, Some(new), "+", theme::DIM, theme::ADDED, theme::ADDED_CHANGE),
        (RowKind::Added { new }, false, true) => (
            None,
            Some(new),
            "+",
            theme::ADDED,
            Style::new(),
            theme::ADDED_BACKGROUND,
        ),
    };
    let (fixed, viewport, gutter) = match split {
        Some((side, fixed)) => {
            let gutter = number(match side {
                Side::Old => old,
                Side::New => new,
            });

            (fixed, text::Viewport { area, column }, gutter)
        }
        None => {
            let gutter = format!("{} {}", number(old), number(new));
            let (fixed, viewport) = text::Viewport::with_gutter(buffer, area, gutter.len() as u16, column);

            (fixed, viewport, gutter)
        }
    };
    text::write(buffer, fixed, &gutter, |_| theme::DIM);
    let x = text::write(buffer, viewport.area, sign, |_| sign_style);
    let area = text::from_column(viewport.area, x);

    let mut bytes = selected_bytes(
        &line.selected_tokens,
        line.text,
        usize::from(column) + usize::from(area.width),
    )
    .peekable();
    let start = line.syntax_start;
    // The bytes come in order, so the span of each byte is the next one that doesn't end before it.
    let mut spans = line
        .syntax
        .map(|spans| &spans[spans.partition_point(|span| (span.range.end as usize) <= start)..]);

    text::write_scrolled(buffer, area, line.text, viewport.column, Some(bound), |byte| {
        let is_changed = match line.changed {
            RowHighlight::WholeLine => true,
            RowHighlight::Ranges(ranges) => ranges
                .get(ranges.partition_point(|range| range.end <= byte))
                .is_some_and(|range| range.contains(&byte)),
        };

        let syntax = spans.as_mut().and_then(|spans| {
            let byte = start + byte;

            while spans.first().is_some_and(|span| (span.range.end as usize) <= byte) {
                *spans = &spans[1..];
            }

            spans.first().filter(|span| span.range.start as usize <= byte)
        });
        let syntax = syntax.map_or(base, |span| theme::syntax(span.kind));
        let style = syntax.patch(if is_changed { changed } else { Style::new() });
        let style = commented_style(search_match(style, line.matches, byte), &line.commented, byte);

        selected_style(&line.selected_tokens, style, &mut bytes, byte)
    })
}

/// The halves of a row of a hunk side by side: the old side on the left and the new side on the right, with a separator
/// between them, in the same column on every row of the pane.
struct Halves {
    left: Rect,
    separator: Rect,
    right: Rect,
}

impl Halves {
    /// The halves of `area`, a row of the diff pane.
    fn of(area: Rect) -> Self {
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
            right: text::from_column(area, area.x + half),
        }
    }

    /// Draws the separator, with the selection's background when both halves have it.
    fn draw_separator(&self, buffer: &mut Buffer, selected: bool) {
        if selected {
            buffer.set_style(self.separator, theme::SELECTED);
        }

        text::write(buffer, self.separator, "│", |_| theme::DIM);
    }
}

/// How the pane names `file`: its path, after the path that it was renamed or copied from.
fn file_label(file: FileLabel<'_>) -> String {
    match file.copied_from {
        Some(source) => format!("{source} → {}", file.path),
        None => file.path.to_string(),
    }
}

/// Draws the row of `fields` that starts an entry, in `area`.
fn draw_fields(buffer: &mut Buffer, area: Rect, fields: Vec<Field>) {
    let spans = fields::lay_out(fields::Row::Entry, fields, usize::from(area.width));
    text::write_spans(buffer, area, spans.iter().map(|(text, style)| (text.as_str(), *style)));
}

/// The byte ranges of the tokens of `text` that `selected` holds, when it holds some of them, as far as `columns`
/// cells can show the text, so that a long line costs no more than a short one.
fn selected_bytes<'a>(
    selected: &'a SelectedTokens,
    text: &'a str,
    columns: usize,
) -> impl Iterator<Item = Range<usize>> + 'a {
    let SelectedTokens::Some(selected) = selected else {
        return Either::Left(iter::empty());
    };

    let drawable = &text[..text.floor_char_boundary(columns * text::BYTES_PER_CELL)];

    Either::Right(
        jujuba_diff::words(drawable)
            .enumerate()
            .skip(*selected.start())
            .take_while(|(index, _)| selected.contains(index))
            .map(|(_, range)| range),
    )
}

/// `style`, with the selection's highlight if `byte` is in a token that `selected` holds, of which `bytes` yields the
/// ranges in order when it holds some of the line's tokens. `byte` must advance in order across calls.
fn selected_style(
    selected: &SelectedTokens,
    style: Style,
    bytes: &mut Peekable<impl Iterator<Item = Range<usize>>>,
    byte: usize,
) -> Style {
    let is_selected = match selected {
        SelectedTokens::None => false,
        SelectedTokens::All => true,
        SelectedTokens::Some(_) => {
            while bytes.next_if(|range| range.end <= byte).is_some() {}
            bytes.peek().is_some_and(|range| range.contains(&byte))
        }
    };

    if is_selected {
        style.patch(theme::SELECTED_TOKEN)
    } else {
        style
    }
}

/// `style`, with the highlight of a search match if `byte` is in one of `matches`, which are in order.
fn search_match(style: Style, matches: &[Range<u32>], byte: usize) -> Style {
    let in_match = u32::try_from(byte).is_ok_and(|byte| {
        matches
            .get(matches.partition_point(|range| range.end <= byte))
            .is_some_and(|range| range.contains(&byte))
    });

    if in_match {
        style.patch(theme::SEARCH_MATCH)
    } else {
        style
    }
}

/// `style`, with the mark of commented text if `byte` is in one of the ranges of `commented`.
fn commented_style(style: Style, commented: &[Range<usize>], byte: usize) -> Style {
    if commented.iter().any(|range| range.contains(&byte)) {
        style.patch(theme::COMMENTED)
    } else {
        style
    }
}
