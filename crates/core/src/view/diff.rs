//! Draws the diff pane: the lines in view, from the scroll position down.

use std::{
    io::Write as _,
    iter::{self, Peekable},
    ops::Range,
};

use itertools::Either;
use jujuba_diff::{RowHighlight, RowKind};
use jujuba_model::{LineNumber, Side};
use jujuba_syntax::Span;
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
    wrap::{DIFF_COMMENT_INDENT, DiffRowWidths, MAX_WRAP_ROWS, SplitHalves, SplitRowLayout, WrapSlice, wrap_line},
};

/// Draws the diff pane in `area`. When wrapping is disabled, draws text from `column` and returns the furthest column
/// it can scroll to horizontally; when wrapping is enabled, wraps lines within `area` and returns `0`.
pub fn draw(app: &App, frame: &mut Frame, area: Rect, column: u16) -> u16 {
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

    diff_scrollbar(app, &pane, body).draw(frame, area, border);
    if body.is_empty() {
        return 0;
    }

    let buffer = frame.buffer_mut();

    if app.view_options().wrap {
        let diff_scroll = app.scrolls().diff_scroll();
        let mut y = body.top();
        let mut index = diff_scroll.row as usize;
        let mut skip = diff_scroll.sub_row;

        while y < body.bottom() && index < pane.len() {
            let Some(line) = pane.line(index) else {
                break;
            };
            let remaining = Rect {
                y,
                height: body.bottom() - y,
                ..body
            };
            let drawn = draw_item_wrapped(buffer, remaining, skip, line.item);

            if let Some(pulse) = line.pulse
                && drawn > 0
            {
                let pulsed = Rect {
                    y,
                    height: drawn,
                    ..body
                };
                pulse::draw(buffer, pulsed, pulse.progress(), app.truecolor());
            }

            y += drawn;
            index += 1;
            skip = 0;
        }

        return 0;
    }

    let mut bound = text::ScrollBound::new(column);

    for (y, line) in pane.visible() {
        let row = Rect { y, height: 1, ..body };
        draw_item(buffer, row, line.item, &mut bound);

        if let Some(pulse) = line.pulse {
            pulse::draw(buffer, row, pulse.progress(), app.truecolor());
        }
    }

    bound.max()
}

/// Builds the diff pane's scrollbar. When wrapping is on and the logical row count fits within `body.height`, sums
/// cached visual row heights across those `<= body.height` rows so overflowing wrapped panes still show a scrollbar
/// while keeping work O(viewport height).
fn diff_scrollbar(app: &App, pane: &DiffPane<'_>, body: Rect) -> Scrollbar {
    let pane_frame = pane.frame();
    let count = pane.len() as u32;

    if app.view_options().wrap && count > 0 && count <= u32::from(body.height) {
        let heights = app.diff_row_heights();
        let scroll = app.scrolls().diff_scroll();
        let mut total = 0u32;
        let mut first = 0u32;
        let mut mark = None;

        for row in 0..count {
            if row == scroll.row {
                first = total + u32::from(scroll.sub_row);
            }

            if pane_frame.position_line == Some(row) {
                mark = Some(total);
            }

            total += u32::from(heights.height(row));
        }

        return Scrollbar {
            count: total,
            first,
            mark,
        };
    }

    Scrollbar {
        count,
        first: pane_frame.first,
        mark: pane_frame.position_line,
    }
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
            let gutter = DiffRowWidths::description_gutter(line_count);
            let (fixed, viewport) = text::Viewport::with_gutter(buffer, area, gutter, bound.column());
            draw_line_number(buffer, fixed, Some(LineNumber::new(number)), usize::from(gutter));
            let mut styler = description_styler(
                text,
                matches,
                &commented,
                &selected_tokens,
                usize::from(bound.column()) + usize::from(viewport.area.width),
            );
            text::write_scrolled(buffer, viewport.area, text, viewport.column, Some(bound), |byte| {
                styler.style_at(byte)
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
                    let halves = SplitHalves::of(area);
                    draw_separator(halves, buffer, false);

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
            let sides = [(&old, Side::Old), (&new, Side::New)];

            draw_split_row(
                buffer,
                area,
                number_width,
                old.is_selected,
                new.is_selected,
                |buffer, index, number, content| {
                    let (side, of) = sides[index];
                    draw_side(
                        buffer,
                        content,
                        side,
                        number_width,
                        is_whole_file,
                        Some((of, number)),
                        bound,
                    );
                },
            );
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
                    let halves = SplitHalves::of(area);
                    draw_separator(halves, buffer, false);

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
            comments::draw_line(buffer, viewport, &comment, DIFF_COMMENT_INDENT, Some(bound));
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
    let Some(ending) = ending_note(line.ending) else {
        return;
    };
    text::write(buffer, text::from_column(area, x), ending, |_| theme::DIM);
}

/// Draws `line`, a line of a diff: its line number(s) of `number_width` digits in the gutter, and the sign and the
/// text.
///
/// The syntax gives the text its foreground. Without it, a removed or added row is red or green, and its changed words
/// have a darker background too; with it, the sign is red or green, and the changed words only have the background.
/// The rows of an added or deleted file, `is_whole_file`, are all changed, so they only have the sign's colour, and
/// the text keeps the syntax's colours or the default foreground. Returns the column after the text.
fn draw_diff_text(
    buffer: &mut Buffer,
    area: Rect,
    line: &DiffText<'_>,
    number_width: usize,
    is_whole_file: bool,
    split: Option<(Side, Rect)>,
    bound: &mut text::ScrollBound,
) -> u16 {
    let column = bound.column();
    let parts = DiffLineParts::of(line, is_whole_file);
    let viewport = match split {
        Some((side, fixed)) => {
            let num = match side {
                Side::Old => parts.old,
                Side::New => parts.new,
            };
            draw_line_number(buffer, fixed, num, number_width);

            text::Viewport { area, column }
        }
        None => {
            let gutter_width = DiffRowWidths::inline_diff_gutter(number_width);
            let (fixed, viewport) = text::Viewport::with_gutter(buffer, area, gutter_width, column);
            draw_inline_line_numbers(buffer, fixed, parts.old, parts.new, number_width);

            viewport
        }
    };
    let x = draw_single_cell(buffer, viewport.area, parts.sign, parts.sign_style);
    let area = text::from_column(viewport.area, x);

    let mut styler = diff_styler(
        line,
        parts.base,
        parts.changed,
        usize::from(column) + usize::from(area.width),
    );

    text::write_scrolled(buffer, area, line.text, viewport.column, Some(bound), |byte| {
        styler.style_at(byte)
    })
}

/// Draws `item` wrapped within `area`, skipping `skip` leading visual sub-rows, and returns how many screen rows were
/// drawn.
fn draw_item_wrapped(buffer: &mut Buffer, area: Rect, skip: u16, item: DiffItem<'_>) -> u16 {
    if area.is_empty() {
        return 0;
    }

    match item {
        DiffItem::DescriptionLine {
            number,
            line_count,
            text,
            is_selected,
            selected_tokens,
            matches,
            commented,
        } => {
            let gutter = DiffRowWidths::description_gutter(line_count);
            let text_width = DiffRowWidths::new(area.width).description_line(line_count);
            let token_columns = wrapped_token_columns(skip, area.height, text_width);
            let mut styler = description_styler(text, matches, &commented, &selected_tokens, token_columns);
            let mut drawn = 0u16;

            for (sub_row, slice) in wrap_line(text, text_width)
                .enumerate()
                .skip(usize::from(skip))
                .take(usize::from(area.height))
            {
                let row = Rect {
                    y: area.y + drawn,
                    height: 1,
                    ..area
                };

                if is_selected {
                    buffer.set_style(row, theme::SELECTED);
                }

                let (fixed, viewport) = text::Viewport::with_gutter(buffer, row, gutter, 0);

                if sub_row == 0 {
                    draw_line_number(buffer, fixed, Some(LineNumber::new(number)), usize::from(gutter));
                } else {
                    draw_wrap_indicator(buffer, fixed);
                }

                text::write_wrapped(
                    buffer,
                    viewport.area,
                    &text[slice.bytes.clone()],
                    slice.truncated,
                    |local_byte| styler.style_at(slice.bytes.start + local_byte),
                );
                drawn += 1;
            }

            drawn
        }

        DiffItem::Rows {
            sides: RowSides::Inline(side),
            number_width,
            is_whole_file,
        } if matches!(side.line, SideLine::Text(_)) => {
            let SideLine::Text(line) = &side.line else {
                unreachable!()
            };

            draw_inline_wrapped(buffer, area, skip, side.is_selected, line, number_width, is_whole_file)
        }

        DiffItem::Rows {
            sides: RowSides::Split { old, new },
            number_width,
            is_whole_file,
        } => draw_split_wrapped(buffer, area, skip, &old, &new, number_width, is_whole_file),

        DiffItem::Comment { comment, half } => match half {
            Some(side) => {
                let halves = SplitHalves::of(area);
                let target = match side {
                    Side::Old => halves.left,
                    Side::New => halves.right,
                };
                let drawn = comments::draw_wrapped_line(buffer, target, skip, &comment, DIFF_COMMENT_INDENT);

                for offset in 0..drawn {
                    let row = Rect {
                        y: area.y + offset,
                        height: 1,
                        ..area
                    };
                    draw_separator(SplitHalves::of(row), buffer, false);
                }

                drawn
            }
            None => comments::draw_wrapped_line(buffer, area, skip, &comment, DIFF_COMMENT_INDENT),
        },

        other => {
            if skip > 0 {
                return 0;
            }

            let row = Rect { height: 1, ..area };
            let mut bound = text::ScrollBound::default();
            draw_item(buffer, row, other, &mut bound);

            1
        }
    }
}

/// Draws an inline diff text row wrapped across `area`, skipping `skip` leading visual sub-rows.
fn draw_inline_wrapped(
    buffer: &mut Buffer,
    area: Rect,
    skip: u16,
    is_selected: bool,
    line: &DiffText<'_>,
    number_width: Option<usize>,
    is_whole_file: bool,
) -> u16 {
    let number_width = number_width.unwrap_or(0);
    let gutter_width = DiffRowWidths::inline_diff_gutter(number_width);
    let text_width = DiffRowWidths::new(area.width).inline_diff(number_width);
    let mut wrapped = wrapped_diff_side(line, is_whole_file, text_width, skip, area.height);
    let mut sub_row = skip;
    let mut drawn = 0u16;

    while drawn < area.height
        && let Some((slice, ending)) = wrapped.next_slice()
    {
        let row = Rect {
            y: area.y + drawn,
            height: 1,
            ..area
        };

        if is_selected {
            buffer.set_style(row, theme::SELECTED);
        }

        let (fixed, viewport) = text::Viewport::with_gutter(buffer, row, gutter_width, 0);

        if sub_row == 0 {
            draw_inline_line_numbers(buffer, fixed, wrapped.parts.old, wrapped.parts.new, number_width);
        } else {
            draw_wrap_indicator(buffer, fixed);
        }

        wrapped.draw_content(buffer, viewport.area, &slice, ending, sub_row);
        drawn += 1;
        sub_row += 1;
    }

    drawn
}

/// Draws a split diff row wrapped across `area`, skipping `skip` leading visual sub-rows, with each side's wrap
/// indicator in its own slot of the shared left gutter.
fn draw_split_wrapped(
    buffer: &mut Buffer,
    area: Rect,
    skip: u16,
    old: &DiffSide<'_>,
    new: &DiffSide<'_>,
    number_width: Option<usize>,
    is_whole_file: bool,
) -> u16 {
    let (left_text_width, right_text_width) = DiffRowWidths::new(area.width).split_diff(number_width);
    let digits = number_width.unwrap_or(0);
    let side_refs = [(old, Side::Old), (new, Side::New)];
    let mut side_wraps = [
        match &old.line {
            SideLine::Text(line) => Some(wrapped_diff_side(
                line,
                is_whole_file,
                left_text_width,
                skip,
                area.height,
            )),
            SideLine::Empty | SideLine::Loading => None,
        },
        match &new.line {
            SideLine::Text(line) => Some(wrapped_diff_side(
                line,
                is_whole_file,
                right_text_width,
                skip,
                area.height,
            )),
            SideLine::Empty | SideLine::Loading => None,
        },
    ];

    let mut sub_row = skip;
    let mut drawn = 0u16;

    while drawn < area.height {
        let slices = [
            side_wraps[0].as_mut().and_then(WrappedDiffSide::next_slice),
            side_wraps[1].as_mut().and_then(WrappedDiffSide::next_slice),
        ];

        if sub_row > 0 && slices[0].is_none() && slices[1].is_none() {
            break;
        }

        let row = Rect {
            y: area.y + drawn,
            height: 1,
            ..area
        };

        draw_split_row(
            buffer,
            row,
            number_width,
            old.is_selected,
            new.is_selected,
            |buffer, index, number, content| {
                let (side, of) = side_refs[index];

                if sub_row == 0 && matches!(side.line, SideLine::Loading) {
                    text::write(buffer, content, "  …", |_| theme::DIM);
                } else if let (Some(wrapped), Some((slice, ending))) = (&mut side_wraps[index], &slices[index]) {
                    if sub_row == 0 {
                        let num = match of {
                            Side::Old => wrapped.parts.old,
                            Side::New => wrapped.parts.new,
                        };
                        draw_line_number(buffer, number, num, digits);
                    } else {
                        draw_wrap_indicator(buffer, number);
                    }

                    wrapped.draw_content(buffer, content, slice, *ending, sub_row);
                }
            },
        );

        drawn += 1;
        sub_row += 1;
    }

    drawn
}

/// Draws one split diff row's shared gutter divider, selection backgrounds, side contents, and center separator.
fn draw_split_row(
    buffer: &mut Buffer,
    row: Rect,
    number_width: Option<usize>,
    old_selected: bool,
    new_selected: bool,
    mut draw_side: impl FnMut(&mut Buffer, usize, Rect, Rect),
) {
    let layout = SplitRowLayout::new(row, number_width);
    draw_split_gutter_divider(buffer, row, layout.gutter);

    for (index, (is_selected, (number, content))) in
        [old_selected, new_selected].into_iter().zip(layout.sides).enumerate()
    {
        if is_selected {
            buffer.set_style(content, theme::SELECTED);
            buffer.set_style(number, theme::SELECTED);
        }

        draw_side(buffer, index, number, content);
    }

    let are_both_selected = old_selected && new_selected;

    if are_both_selected && let Some((fixed, _)) = layout.gutter {
        let gutter = Rect {
            width: (fixed.width + 1).min(row.width),
            ..fixed
        };
        buffer.set_style(gutter, theme::SELECTED);
    }

    draw_separator(layout.halves, buffer, are_both_selected);
}

/// Per-side wrapped slice iterator and incremental styler for one diff line.
struct WrappedDiffSide<'a, B: Iterator<Item = Range<usize>>> {
    line: &'a DiffText<'a>,
    parts: DiffLineParts,
    styler: DiffLineStyler<'a, B>,
    slices: Peekable<crate::wrap::WrapSlices<'a>>,
}

/// Builds a [`WrappedDiffSide`] advanced past `skip` leading visual sub-rows, seeking its styler to the first drawn
/// byte offset.
fn wrapped_diff_side<'a>(
    line: &'a DiffText<'a>,
    is_whole_file: bool,
    text_width: usize,
    skip: u16,
    area_height: u16,
) -> WrappedDiffSide<'a, impl Iterator<Item = Range<usize>> + 'a> {
    let parts = DiffLineParts::of(line, is_whole_file);
    let token_columns = wrapped_token_columns(skip, area_height, text_width);
    let mut styler = diff_styler(line, parts.base, parts.changed, token_columns);
    let mut slices = wrap_line(line.text, text_width).peekable();

    for _ in 0..skip {
        if slices.next().is_none() {
            break;
        }
    }

    if let Some(first) = slices.peek() {
        styler.seek(first.bytes.start);
    }

    WrappedDiffSide {
        line,
        parts,
        styler,
        slices,
    }
}

impl<B: Iterator<Item = Range<usize>>> WrappedDiffSide<'_, B> {
    fn next_slice(&mut self) -> Option<(WrapSlice, Option<EndingNote>)> {
        let slice = self.slices.next()?;
        let ending = if !slice.truncated && self.line.ending.is_some() && self.slices.peek().is_none() {
            self.line.ending
        } else {
            None
        };

        Some((slice, ending))
    }

    fn draw_content(
        &mut self,
        buffer: &mut Buffer,
        area: Rect,
        slice: &WrapSlice,
        ending: Option<EndingNote>,
        sub_row: u16,
    ) {
        let (sign, sign_style) = if sub_row == 0 {
            (self.parts.sign, self.parts.sign_style)
        } else {
            (" ", theme::DIM)
        };
        let x = draw_single_cell(buffer, area, sign, sign_style);
        let text_area = text::from_column(area, x);
        let start = slice.bytes.start;
        let slice_text = &self.line.text[slice.bytes.clone()];
        let end_x = text::write_wrapped(buffer, text_area, slice_text, slice.truncated, |local_byte| {
            self.styler.style_at(start + local_byte)
        });

        if let Some(ending) = ending_note(ending) {
            text::write(buffer, text::from_column(area, end_x), ending, |_| theme::DIM);
        }
    }
}

/// Draws the `┊` divider cell immediately after a split row's shared gutter, matching [`text::Viewport::with_gutter`].
fn draw_split_gutter_divider(buffer: &mut Buffer, row: Rect, gutter: Option<(Rect, u16)>) {
    if !row.is_empty()
        && let Some((fixed, _)) = gutter
        && let Some(cell) = buffer.cell_mut((fixed.right(), row.y))
    {
        cell.set_symbol("┊").set_style(theme::DIM);
    }
}

/// Draws one single-cell symbol at the start of `area` without running grapheme segmentation, returning the next column.
fn draw_single_cell(buffer: &mut Buffer, area: Rect, symbol: &str, style: Style) -> u16 {
    let area = area.intersection(buffer.area);
    if area.is_empty() {
        return area.x;
    }

    buffer[(area.x, area.y)].set_symbol(symbol).set_style(style);

    area.x + 1
}

/// Draws the wrap continuation glyph (`↪`) right-aligned in `area` without allocating.
fn draw_wrap_indicator(buffer: &mut Buffer, area: Rect) {
    const WRAP_INDICATOR: &str = "↪";

    let area = area.intersection(buffer.area);
    if !area.is_empty() {
        buffer[(area.right() - 1, area.y)]
            .set_symbol(WRAP_INDICATOR)
            .set_style(theme::DIM);
    }
}

/// Draws one right-aligned line number into `area` when `Some`, leaving `area` untouched when `None`.
fn draw_line_number(buffer: &mut Buffer, area: Rect, number: Option<LineNumber>, width: usize) {
    let Some(number) = number else {
        return;
    };
    let area = area.intersection(buffer.area);
    if area.is_empty() {
        return;
    }

    let mut stack = [0u8; 32];
    let formatted = format_number_into(&mut stack, number, width);
    let area_width = usize::from(area.width);
    let truncated = formatted.len() > area_width;
    let len = if truncated {
        area_width.saturating_sub(1)
    } else {
        formatted.len()
    };

    for i in 0..len {
        buffer[(area.x + i as u16, area.y)]
            .set_symbol(&formatted[i..i + 1])
            .set_style(theme::DIM);
    }

    if truncated {
        buffer[(area.right() - 1, area.y)].set_symbol("…").set_style(theme::DIM);
    }
}

/// Draws both inline line numbers (`old new`) into `area`.
fn draw_inline_line_numbers(
    buffer: &mut Buffer,
    area: Rect,
    old: Option<LineNumber>,
    new: Option<LineNumber>,
    width: usize,
) {
    let area = area.intersection(buffer.area);
    if area.is_empty() {
        return;
    }

    let col_width = u16::try_from(width).unwrap_or(u16::MAX);
    let old_area = Rect {
        width: col_width.min(area.width),
        ..area
    };
    draw_line_number(buffer, old_area, old, width);

    let new_area = text::from_column(area, area.x.saturating_add(col_width).saturating_add(1));
    draw_line_number(
        buffer,
        Rect {
            width: col_width.min(new_area.width),
            ..new_area
        },
        new,
        width,
    );
}

/// Formats `number` right-aligned to `width` columns inside `buf` without heap allocation.
fn format_number_into(buf: &mut [u8; 32], number: LineNumber, width: usize) -> &str {
    let width = width.min(buf.len());
    let mut cursor = std::io::Cursor::new(&mut buf[..]);
    let _ = write!(cursor, "{:>width$}", number.get());
    let len = usize::try_from(cursor.position()).expect("formatted number fits in 32 bytes");

    std::str::from_utf8(&buf[..len]).expect("formatted line number is ASCII")
}

/// Bounds token-selection scanning for wrapped rows to the drawn columns (capped at [`MAX_WRAP_ROWS`]).
fn wrapped_token_columns(skip: u16, area_height: u16, text_width: usize) -> usize {
    let rows = (usize::from(skip) + usize::from(area_height)).min(MAX_WRAP_ROWS);

    rows.saturating_mul(text_width.max(1))
}

/// Incremental byte-level styler for a plain description line, advancing cursors through search matches and selected
/// tokens in byte order.
struct DescriptionStyler<'a, B: Iterator<Item = Range<usize>>> {
    matches: &'a [Range<u32>],
    commented: &'a [Range<usize>],
    selected_tokens: &'a SelectedTokens,
    bytes: Peekable<B>,
}

/// Builds an incremental byte-level styler for a plain description line, bounding token scanning to `token_columns`.
fn description_styler<'a>(
    text: &'a str,
    matches: &'a [Range<u32>],
    commented: &'a [Range<usize>],
    selected_tokens: &'a SelectedTokens,
    token_columns: usize,
) -> DescriptionStyler<'a, impl Iterator<Item = Range<usize>> + 'a> {
    DescriptionStyler {
        matches,
        commented,
        selected_tokens,
        bytes: selected_bytes(selected_tokens, text, token_columns).peekable(),
    }
}

impl<B: Iterator<Item = Range<usize>>> DescriptionStyler<'_, B> {
    fn style_at(&mut self, byte: usize) -> Style {
        let style = commented_style(
            search_match_cursor(Style::new(), &mut self.matches, byte),
            self.commented,
            byte,
        );

        selected_style(self.selected_tokens, style, &mut self.bytes, byte)
    }
}

/// Display suffix for a line ending note shown after the last visual row of a diff line.
fn ending_note(ending: Option<EndingNote>) -> Option<&'static str> {
    match ending {
        Some(EndingNote::NoNewline) => Some(" no newline at end"),
        Some(EndingNote::CrLf) => Some(" CRLF"),
        None => None,
    }
}

/// Precomputed line numbers, diff sign, and base/changed styles for one diff row.
#[derive(Clone, Copy)]
struct DiffLineParts {
    old: Option<LineNumber>,
    new: Option<LineNumber>,
    sign: &'static str,
    sign_style: Style,
    base: Style,
    changed: Style,
}

impl DiffLineParts {
    fn of(line: &DiffText<'_>, is_whole_file: bool) -> Self {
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
            (RowKind::Added { new }, false, false) => {
                (None, Some(new), "+", theme::DIM, theme::ADDED, theme::ADDED_CHANGE)
            }
            (RowKind::Added { new }, false, true) => (
                None,
                Some(new),
                "+",
                theme::ADDED,
                Style::new(),
                theme::ADDED_BACKGROUND,
            ),
        };

        Self {
            old,
            new,
            sign,
            sign_style,
            base,
            changed,
        }
    }
}

/// Incremental byte-level styler for a diff line, advancing cursors through syntax spans, changed ranges, search
/// matches, and selected tokens in byte order.
struct DiffLineStyler<'a, B: Iterator<Item = Range<usize>>> {
    line: &'a DiffText<'a>,
    base: Style,
    changed: Style,
    changed_ranges: Option<&'a [Range<usize>]>,
    matches: &'a [Range<u32>],
    spans: Option<&'a [Span]>,
    bytes: Peekable<B>,
}

/// Builds an incremental byte-level styler for `line`, bounding token-selection scanning to `token_columns` cells
/// from the start of the line.
fn diff_styler<'a>(
    line: &'a DiffText<'a>,
    base: Style,
    changed: Style,
    token_columns: usize,
) -> DiffLineStyler<'a, impl Iterator<Item = Range<usize>> + 'a> {
    let start = line.syntax_start;
    // The bytes come in order, so the span of each byte is the next one that doesn't end before it.
    let spans = line
        .syntax
        .map(|spans| &spans[spans.partition_point(|span| (span.range.end as usize) <= start)..]);
    let changed_ranges = match line.changed {
        RowHighlight::WholeLine => None,
        RowHighlight::Ranges(ranges) => Some(ranges),
    };
    let bytes = selected_bytes(&line.selected_tokens, line.text, token_columns).peekable();

    DiffLineStyler {
        line,
        base,
        changed,
        changed_ranges,
        matches: line.matches,
        spans,
        bytes,
    }
}

impl<B: Iterator<Item = Range<usize>>> DiffLineStyler<'_, B> {
    /// Advances slice cursors to `byte` in O(log n) when rendering begins mid-line (`skip > 0`).
    fn seek(&mut self, byte: usize) {
        if byte == 0 {
            return;
        }

        if let Some(spans) = &mut self.spans {
            let abs = self.line.syntax_start + byte;
            *spans = &spans[spans.partition_point(|span| (span.range.end as usize) <= abs)..];
        }

        if let Some(ranges) = &mut self.changed_ranges {
            *ranges = &ranges[ranges.partition_point(|range| range.end <= byte)..];
        }

        if let Ok(byte32) = u32::try_from(byte) {
            self.matches = &self.matches[self.matches.partition_point(|range| range.end <= byte32)..];
        }
    }

    fn style_at(&mut self, byte: usize) -> Style {
        let is_changed = match &mut self.changed_ranges {
            None => true,
            Some(ranges) => {
                while ranges.first().is_some_and(|range| range.end <= byte) {
                    *ranges = &ranges[1..];
                }

                ranges.first().is_some_and(|range| range.contains(&byte))
            }
        };

        let syntax = self.spans.as_mut().and_then(|spans| {
            let byte = self.line.syntax_start + byte;

            while spans.first().is_some_and(|span| (span.range.end as usize) <= byte) {
                *spans = &spans[1..];
            }

            spans.first().filter(|span| span.range.start as usize <= byte)
        });
        let syntax = syntax.map_or(self.base, |span| theme::syntax(span.kind));
        let style = syntax.patch(if is_changed { self.changed } else { Style::new() });
        let style = commented_style(
            search_match_cursor(style, &mut self.matches, byte),
            &self.line.commented,
            byte,
        );

        selected_style(&self.line.selected_tokens, style, &mut self.bytes, byte)
    }
}

/// Draws the center separator of `halves`, with the selection's background when both halves have it.
fn draw_separator(halves: SplitHalves, buffer: &mut Buffer, selected: bool) {
    if selected {
        buffer.set_style(halves.separator, theme::SELECTED);
    }

    draw_single_cell(buffer, halves.separator, "│", theme::DIM);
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

/// `style`, with the highlight of a search match, advancing `matches` in byte order in amortized O(1).
fn search_match_cursor(style: Style, matches: &mut &[Range<u32>], byte: usize) -> Style {
    let in_match = u32::try_from(byte).is_ok_and(|byte| {
        while matches.first().is_some_and(|range| range.end <= byte) {
            *matches = &matches[1..];
        }

        matches.first().is_some_and(|range| range.contains(&byte))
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
