//! Draws the list panel under the stack pane: the open list, or else the last list that was open, with a row per
//! item in the list's order, in columns that say where the item is and what it is, and the item that the list is on
//! highlighted and in view.

use keymap::ListKind;
use ratatui::{
    Frame,
    buffer::Buffer,
    layout::Rect,
    style::{Color, Modifier, Style},
};

use crate::{
    app::{
        App, EvolutionPlace,
        models::{Columns, ListCell, ListHeader, ListPanel, ListPart, PaneModel as _},
    },
    view::{
        Scrollbar, draw_pane_border,
        fields::{self, Field, Kind},
        text, theme,
    },
};

/// Draws the list panel in `area`, and returns the furthest column it can scroll to horizontally.
pub(super) fn draw_list_panel(app: &App, frame: &mut Frame, area: Rect, column: u16) -> u16 {
    /// The background of the item that a closed list was left on.
    const REMEMBERED: Style = Style::new().bg(Color::Indexed(235));

    if area.is_empty() {
        return 0;
    }

    let panel = ListPanel::new(app);
    let header = panel.header();
    let panel_frame = panel.frame();
    let body = draw_pane_border(frame, area, header_fields(&header), panel_frame.is_focused);

    if panel.is_empty() {
        let empty = match header.kind {
            ListKind::Comments => "No comments",
            ListKind::Unreviewed => "Everything is reviewed",
            ListKind::Search if header.query.is_none() => "No search yet",
            ListKind::Search => "No matches",
            ListKind::Evolution => "No evolution listed",
        };
        text::write(frame.buffer_mut(), body, empty, |_| theme::DIM);
        return 0;
    }

    Scrollbar {
        count: panel.len() as u32,
        first: panel_frame.first,
        mark: panel_frame.position_line,
    }
    .draw(frame, area, panel_frame.is_focused);
    let columns = panel.columns();
    let content_width = body.width.saturating_sub(panel_frame.gutter_width + 2);
    let widths = (column == 0).then(|| widths_after_gutter(columns, usize::from(content_width)));
    let buffer = frame.buffer_mut();

    for (y, line) in panel.visible() {
        let row = Rect { y, height: 1, ..body };

        if line.is_selected {
            buffer.set_style(row, theme::SELECTED);
        } else if !header.is_open && line.is_head {
            buffer.set_style(row, REMEMBERED);
        }

        let (fixed, viewport) = text::Viewport::with_gutter(buffer, row, panel_frame.gutter_width, column);
        // A cell is cut with the marker where it is wider than its column, which copies its text.
        let write_cell = |buffer: &mut Buffer, area: Rect, cell: &ListCell, width: usize| {
            if cell.width() <= width {
                text::write_spans(buffer, area, spans(cell));
                return;
            }

            if cell
                .text
                .first()
                .is_some_and(|piece| piece.kind.part == ListPart::Directory)
            {
                text::write_spans(buffer, area, fields::cut_start(spans(cell), width));
            } else {
                let owned = spans(cell).map(|(text, style)| (text.to_owned(), style)).collect();
                let cut = fields::cut(owned, width);
                text::write_spans(buffer, area, cut.iter().map(|(text, style)| (text.as_str(), *style)));
            }
        };
        let mut cells = line.row.cells.iter();

        if let Some(cell) = cells.next() {
            write_cell(buffer, fixed, cell, usize::from(fixed.width));
        }

        let Some(widths) = &widths else {
            let mut left = 1;
            for (cell, width) in cells.zip(columns.widths().skip(1)) {
                if let Some(segment) = viewport.segment(left, width) {
                    text::write_scrolled_spans(buffer, segment.area, segment.column, None, spans(cell));
                }

                left += width + 2;
            }
            continue;
        };

        let mut area = text::from_column(viewport.area, viewport.area.x.saturating_add(1));
        for (cell, width) in cells.zip(widths) {
            let Some(width) = *width else { continue };
            write_cell(buffer, area, cell, width);
            area = text::from_column(
                area,
                area.x.saturating_add(u16::try_from(width + 2).unwrap_or(u16::MAX)),
            );
        }
    }

    let viewport_width = body.width.saturating_sub(
        panel_frame
            .gutter_width
            .min(body.width.saturating_sub(1))
            .saturating_add(1),
    );
    let mut total = 0usize;
    for width in columns.widths().skip(1) {
        total = if total == 0 { 1 + width } else { total + 2 + width };
    }

    u16::try_from(total).unwrap_or(u16::MAX).saturating_sub(viewport_width)
}

/// The widths of the scrollable columns of `columns` after the first, with two spaces between them, in `width`
/// columns of the screen. A column that doesn't fit has no width: the columns drop from the right, and a column whose
/// cells cut is cut before it drops.
fn widths_after_gutter(columns: &Columns, width: usize) -> Vec<Option<usize>> {
    let count = columns.iter().count();
    let priority = |index: usize| u8::try_from(count - index).unwrap_or(u8::MAX);

    fields::fit(
        (0..)
            .zip(columns.iter().skip(1))
            .map(|(index, (widest, cuts))| (widest, priority(index), cuts.then_some(fields::Cut::End))),
        2,
        width,
    )
}

/// The fields of the panel's header: the list's name, what it lists, and the place of its head among its items.
fn header_fields(header: &ListHeader<'_>) -> Vec<Field> {
    let len = header.len;
    // The place counts the items from 1, so a list without items is at 0.
    let position = Field::place(
        format!("{}/{len}", header.head.map_or(0, |head| head + 1)),
        Style::new(),
        len,
    );

    match header.kind {
        ListKind::Comments => vec![Field::name("Comments"), position],
        ListKind::Unreviewed => vec![Field::name("Unreviewed"), position],
        ListKind::Search => {
            let mut fields = vec![Field::name("Search")];

            if let Some(query) = header.query {
                fields.push(Field::text(Kind::Subject, format!("{} \"{}\"", query.kind, query.text)));
            }

            fields.push(
                header
                    .search_place
                    .as_ref()
                    .map_or(position, |place| Field::place(place.clone(), Style::new(), len)),
            );

            fields
        }
        ListKind::Evolution => {
            let mut fields = vec![Field::name("Evolution")];
            let (change, place) = header.evolution.unwrap_or((None, EvolutionPlace::Unlisted));

            if let Some(change) = change {
                fields.push(Field::new(
                    Kind::Subject,
                    fields::change_id(change.id.as_ref(), change.prefix_len, theme::CHANGE_PREFIX),
                ));
            }

            let place = match place {
                // The list has no rows, which the place says as a list without items does.
                EvolutionPlace::Unlisted => "0/0".to_owned(),
                // The rows mark the reviewed version, so the header leaves the mark out.
                EvolutionPlace::Version { number, recorded, .. } => format!("{number}/{recorded}"),
                place => place.to_string(),
            };
            fields.push(Field::place(place, Style::new(), len));

            fields
        }
    }
}

/// The spans of `cell`, in the styles of its parts.
fn spans(cell: &ListCell) -> impl DoubleEndedIterator<Item = (&str, Style)> {
    cell.text.iter().map(|piece| {
        let style = match piece.kind.part {
            ListPart::ChangePrefix => theme::CHANGE_PREFIX,
            ListPart::ChangeRest => theme::CHANGE_REST,
            ListPart::Text => Style::new(),
            ListPart::Secondary | ListPart::Directory => theme::DIM,
            ListPart::Reviewed => theme::REVIEWED,
            ListPart::Open => theme::COMMENT,
            ListPart::Outdated => theme::PARTIAL,
        };
        let style = if piece.kind.is_matched {
            style.patch(MATCHED)
        } else {
            style
        };
        (piece.text.as_ref(), style)
    })
}

/// The matched characters of a match of the search, which stand out from the text without the background that the
/// diff pane gives the matches.
const MATCHED: Style = Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD);
