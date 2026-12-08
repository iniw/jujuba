//! Draws the list panel under the stack pane: the open list, or else the last list that was open, with a row per
//! item in the list's order, in columns that say where the item is and what it is, and the item that the list is on
//! highlighted and in view.

use std::ops::Range;

use diff::RowKind;
use itertools::{Either, Itertools as _};
use keymap::ListKind;
use model::{ChangeId, RepoPath, Side};
use ratatui::{
    Frame,
    layout::{Position, Rect},
    style::{Color, Modifier, Style},
};
use repo::{CopyKind, EvolutionEntry};
use review::{Comment, CommentTarget};

use crate::{
    app::{
        App, EvolutionPlace, Focused, ListItem, ListItems, Pane, PanelList, ReviewTarget, SearchMatch, Source,
        origin_label,
    },
    commits::{CommitModel, Entry, FileModel, index32},
    content::{HunkShape, ShapeBody},
    view::{
        CHANGE_ID_LEN, Scrollbar, display_title, draw_pane_border,
        fields::{self, Cell, Field, Kind},
        file_name, folder_name, short, text, theme,
    },
};

/// Draws the list panel in `area`.
pub(super) fn draw_list_panel(app: &App, frame: &mut Frame, area: Rect) {
    /// The background of the item that a closed list was left on.
    const REMEMBERED: Style = Style::new().bg(Color::Indexed(235));

    if area.is_empty() {
        return;
    }

    let list = app.panel_list();
    let len = list.items.len();
    let focused = app.focused() == Focused::Pane(Pane::List);
    let body = draw_pane_border(frame, area, header_fields(app, &list), focused);

    if len == 0 {
        let empty = match list.kind {
            ListKind::Comments => "No comments",
            ListKind::Unreviewed => "Everything is reviewed",
            ListKind::Search if app.search_query().is_none() => "No search yet",
            ListKind::Search => "No matches",
            ListKind::Evolution => "No evolution listed",
        };
        text::write(frame.buffer_mut(), body, empty, |_| theme::DIM);
        return;
    }

    let scrolls = app.scrolls();
    let offset = scrolls.first(Pane::List) as usize;
    let column = scrolls.column(Pane::List);
    Scrollbar {
        count: index32(len),
        first: index32(offset),
        mark: list.head.map(index32),
    }
    .draw(frame, area, focused);
    let shown = offset..(offset + usize::from(body.height)).min(len);
    let columns = app.list_panel_columns();
    let fixed_width = columns
        .natural_widths()
        .next()
        .unwrap_or(0)
        .min(usize::from(body.width / 2)) as u16;
    let content_width = body.width.saturating_sub(fixed_width + 2);
    let widths = (column == 0).then(|| columns.widths_after_gutter(usize::from(content_width)));
    let buffer = frame.buffer_mut();
    for (index, y) in shown.zip(body.top()..body.bottom()) {
        let cells = list.items.get(index).map_or_else(Vec::new, |item| item_row(app, &item));
        // While the search prompt looks through the list, its rows show the matches.
        let cells = match app.row_matches(index, &row_text(&cells)) {
            [] => cells,
            matches => highlight_cells(cells, matches),
        };
        let row = Rect { y, height: 1, ..body };
        match &list.selected {
            Some(selected) if selected.contains(&index) => buffer.set_style(row, theme::SELECTED),
            None if list.head == Some(index) => buffer.set_style(row, REMEMBERED),
            _ => {}
        }
        let (fixed, viewport) = text::Viewport::with_gutter(buffer, row, fixed_width, column);
        let mut cells = cells.into_iter();
        if let Some(cell) = cells.next() {
            let spans = cell.fit(usize::from(fixed.width));
            text::write_spans(buffer, fixed, spans.iter().map(|(text, style)| (text.as_str(), *style)));
        }
        let Some(widths) = &widths else {
            let mut left = 1;
            for (cell, width) in cells.zip(columns.natural_widths().skip(1)) {
                if let Some(segment) = viewport.segment(left, width) {
                    text::write_scrolled_spans(
                        buffer,
                        segment.area,
                        segment.column,
                        cell.spans.iter().map(|(text, style)| (text.as_str(), *style)),
                    );
                }
                left += width + 2;
            }
            continue;
        };
        let mut area = text::from_column(viewport.area, viewport.area.x.saturating_add(1));
        for (cell, width) in cells.zip(widths) {
            let Some(width) = *width else { continue };
            let spans = cell.fit(width);
            text::write_spans(buffer, area, spans.iter().map(|(text, style)| (text.as_str(), *style)));
            area = text::from_column(
                area,
                area.x.saturating_add(u16::try_from(width + 2).unwrap_or(u16::MAX)),
            );
        }
    }
}

/// The index of the item at `position` of the panel's body `body`, if a row shows one there.
pub(super) fn item_at(app: &App, body: Rect, position: Position) -> Option<usize> {
    let len = app.panel_list().items.len();
    let index = app.scrolls().first(Pane::List) as usize + usize::from(position.y.checked_sub(body.y)?);

    (index < len).then_some(index)
}

/// The columns of all rows of the list that the panel shows, rather than of the rows in view, so that they keep their
/// widths while the list scrolls.
pub(crate) fn columns(app: &App) -> fields::Columns {
    fields::Columns::of(app.panel_list().items.iter().map(|item| item_row(app, &item)))
}

/// The columns of the row that the unreviewed list has for the description of `model`, whether it is reviewed or not.
pub(crate) fn description_columns(model: &CommitModel) -> fields::Columns {
    fields::Columns::of([description_row(&model.change, Some(model))])
}

/// The columns of the rows that the unreviewed list has for the hunks of `file`, a file of `model`, whether they are
/// reviewed or not.
pub(crate) fn hunks_columns(model: &CommitModel, file: &FileModel) -> fields::Columns {
    let row = |shape| hunk_row(&model.change, Some(model), &file.path, Some(file), shape);
    let rows = match file.diff.shape().map(|shape| &shape.body) {
        Some(ShapeBody::Text(text)) => Either::Left(text.hunks.iter().map(|hunk| row(Some(hunk)))),
        Some(ShapeBody::Whole { .. }) => Either::Right(Some(row(None)).into_iter()),
        None => Either::Right(None.into_iter()),
    };

    fields::Columns::of(rows)
}

/// The text of the row of `item`, as the list panel shows it: the text of its cells, two spaces apart.
pub(crate) fn item_text(app: &App, item: &ListItem) -> String {
    row_text(&item_row(app, item))
}

/// The fields of the panel's header: the list's name, what it lists, and the place of its head among its items.
fn header_fields(app: &App, list: &PanelList<'_>) -> Vec<Field> {
    let len = list.items.len();
    // The place counts the items from 1, so a list without items is at 0.
    let position =
        |head: Option<usize>| Field::place(format!("{}/{len}", head.map_or(0, |head| head + 1)), Style::new(), len);

    match list.items {
        ListItems::Comments(_) => vec![Field::name("Comments"), position(list.head)],
        ListItems::Unreviewed(_) => vec![Field::name("Unreviewed"), position(list.head)],
        ListItems::Search(_) => {
            let mut header = vec![Field::name("Search")];
            if let Some(query) = app.search_query() {
                header.push(Field::text(Kind::Subject, format!("{} \"{}\"", query.kind, query.text)));
            }
            header.push(
                app.search_place(list.head)
                    .map_or_else(|| position(list.head), |place| Field::place(place, Style::new(), len)),
            );
            header
        }
        ListItems::Evolution { change, entries } => {
            let mut header = vec![Field::name("Evolution")];
            if let Some(model) = change.and_then(|change| app.commit_model(change)) {
                header.push(Field::new(
                    Kind::Subject,
                    fields::change_id(
                        model.change.as_ref(),
                        model.details.change_id_prefix_len,
                        theme::CHANGE_PREFIX,
                    ),
                ));
            }
            let place = change.map_or(EvolutionPlace::Unlisted, |change| {
                app.evolution_place(change, entries, list.head)
            });
            let place = match place {
                // The list has no rows, which the place says as a list without items does.
                EvolutionPlace::Unlisted => "0/0".to_owned(),
                // The rows mark the reviewed version, so the header leaves the mark out.
                EvolutionPlace::Version { number, recorded, .. } => format!("{number}/{recorded}"),
                place => place.to_string(),
            };
            header.push(Field::place(place, Style::new(), len));
            header
        }
    }
}

/// The cells of the row of `item`.
fn item_row(app: &App, item: &ListItem) -> Vec<Cell> {
    match item {
        ListItem::Comment(id) => app
            .comments()
            .get(*id)
            .map_or_else(Vec::new, |comment| comment_row(app, comment)),
        ListItem::Unreviewed { commit, target } => unreviewed_row(app, *commit, target),
        ListItem::Match(found) => match_row(app, found),
        ListItem::Evolution { change, entry } => app
            .evolution_entries(change)
            .and_then(|entries| {
                let index = entries.iter().position(|listed| listed.id() == entry)?;
                Some(evolution_row(app, change, entries, index))
            })
            .unwrap_or_default(),
    }
}

/// The text of the row of `cells`, two spaces apart, as the panel draws them where they fit.
fn row_text(cells: &[Cell]) -> String {
    cells
        .iter()
        .map(|cell| cell.spans.iter().map(|(text, _)| text).format(""))
        .join("  ")
}

/// `cells`, the cells of a row, with the bytes of `matches` in the row's text highlighted.
fn highlight_cells(cells: Vec<Cell>, matches: &[Range<u32>]) -> Vec<Cell> {
    let mut offset = 0;
    cells
        .into_iter()
        .map(|mut cell| {
            let mut spans = Vec::new();
            for (text, style) in cell.spans {
                let mut start = 0;
                for range in matches {
                    let (from, to) = (
                        (range.start as usize).saturating_sub(offset).clamp(start, text.len()),
                        (range.end as usize).saturating_sub(offset).clamp(start, text.len()),
                    );
                    if from >= to || !text.is_char_boundary(from) || !text.is_char_boundary(to) {
                        continue;
                    }
                    spans.push((text[start..from].to_owned(), style));
                    spans.push((text[from..to].to_owned(), style.patch(MATCHED)));
                    start = to;
                }
                spans.push((text[start..].to_owned(), style));
                offset += text.len();
            }
            spans.retain(|(text, _)| !text.is_empty());
            cell.spans = spans;
            // The two spaces before the next cell.
            offset += 2;
            cell
        })
        .collect()
}

/// The cells of the entry at `index` of `entries`, the evolution of the commit of `change`: its version, with a mark
/// on the reviewed one, its age, its origin and its line counts.
fn evolution_row(app: &App, change: &ChangeId, entries: &[EvolutionEntry], index: usize) -> Vec<Cell> {
    let entry = &entries[index];
    let (number, mark) = match app.evolution_place(change, Some(entries), Some(index)) {
        EvolutionPlace::Version { number, reviewed, .. } => (number.to_string(), if reviewed { " ✓" } else { "" }),
        _ => (String::new(), ""),
    };
    let origin = origin_label(entry);
    let counts = app.entry_document(change, entry.id()).map(|document| {
        document
            .commits
            .iter()
            .map(CommitModel::line_counts)
            .fold((0, 0), |(added, removed), (more, fewer)| {
                (added + more, removed + fewer)
            })
    });
    vec![
        Cell::new(vec![(number, Style::new()), (mark.to_owned(), theme::REVIEWED)]),
        Cell::new(vec![(
            entry.timestamp.as_ref().map_or_else(String::new, |timestamp| {
                fields::age_text(timestamp.timestamp(), app.now().timestamp)
            }),
            theme::DIM,
        )]),
        Cell::new(vec![(origin.to_owned(), Style::new())]).cutting(),
        Cell::new(counts.map(fields::line_counts).unwrap_or_default()),
    ]
}

/// The cells of an unreviewed description or hunk of the commit at `commit` of the stack, as [`description_row`] and
/// [`hunk_row`] make them.
fn unreviewed_row(app: &App, commit: usize, item: &ReviewTarget) -> Vec<Cell> {
    match item {
        ReviewTarget::Description(change) => description_row(change, app.commits().get(commit)),
        ReviewTarget::Hunk(hunk) => {
            let found = app.hunk_file(commit, hunk);
            hunk_row(
                &hunk.change,
                found.map(|(model, ..)| model),
                &hunk.path,
                found.map(|(_, file, _)| file),
                found.and_then(|(.., shape)| shape),
            )
        }
    }
}

/// The cells of the description of the commit of `change`, whose model is `model` while the stack has it: its commit
/// and its title.
fn description_row(change: &ChangeId, model: Option<&CommitModel>) -> Vec<Cell> {
    let (title, title_style) = display_title(model.map_or("", CommitModel::title), theme::DESCRIPTION_PLACEHOLDER);

    vec![
        commit_cell(change, model),
        Cell::new(vec![("description".to_owned(), Style::new())]).cutting(),
        Cell::new(vec![(title.to_owned(), theme::DIM.patch(title_style))]).cutting(),
        Cell::new(Vec::new()),
    ]
}

/// The cells of a hunk of the file at `path` of the commit of `change`, whose models are `model` and `file` while the
/// stack has them, and whose shape is `shape` while its diff is known: its commit, the file and its directory, and
/// the hunk's header and its line counts.
fn hunk_row(
    change: &ChangeId,
    model: Option<&CommitModel>,
    path: &RepoPath,
    file: Option<&FileModel>,
    shape: Option<&HunkShape>,
) -> Vec<Cell> {
    // A file without hunks of text, which the review marks as a whole, says why in place of a header.
    let header = match shape {
        Some(shape) => shape.header(),
        None => file.map_or_else(String::new, whole_file_label),
    };
    // The file's name comes first, so that a narrow panel cuts its directory rather than its name.
    let directory = path.as_ref().rsplit_once('/').map_or("", |(directory, _)| directory);
    let mut path = vec![(file_name(path).to_owned(), Style::new())];
    if !directory.is_empty() {
        path.push((format!("  {directory}"), theme::DIM));
    }

    vec![
        commit_cell(change, model),
        Cell::new(path).cutting(),
        // The column holds the titles of descriptions too, which cut, and its first row decides whether it cuts.
        Cell::new(vec![(header, theme::DIM)]).cutting(),
        shape.map_or_else(
            || Cell::new(Vec::new()),
            |shape| {
                Cell::new(fields::line_counts((
                    shape.line_counts.added,
                    shape.line_counts.removed,
                )))
            },
        ),
    ]
}

/// The cells of a comment: its commits, its place, whether it is open or was sent, and its first line. A range of
/// several commits shows as the change IDs of its ends, such as `lwrp..ypyp`.
fn comment_row(app: &App, comment: &Comment) -> Vec<Cell> {
    let commits = &comment.commits;
    let place = match &comment.target {
        CommentTarget::Commits if commits.is_one() => "commit".to_owned(),
        CommentTarget::Commits => "commits".to_owned(),
        CommentTarget::Description { .. } if commits.is_one() => "description".to_owned(),
        CommentTarget::Description { change, .. } => {
            format!("description of {}", short(change.as_ref(), CHANGE_ID_LEN))
        }
        CommentTarget::Directory(key) => folder_name(key),
        CommentTarget::File { path, .. } => file_name(path).to_owned(),
        CommentTarget::Text { path, side, anchor, .. } => {
            let sign = if *side == Side::Old { "-" } else { "" };
            format!("{}:{sign}{}", file_name(path), anchor.range().start.line)
        }
    };
    let outdated = app.comments().place(comment.id).is_some_and(|place| place.outdated);
    let (state, state_style) = match (comment.sent, outdated) {
        (false, _) => ("open", theme::COMMENT),
        (true, false) => ("sent", theme::DIM),
        (true, true) => ("sent · lines changed", theme::PARTIAL),
    };
    let first_line = comment.body.as_ref().lines().next().unwrap_or_default();

    let commits = match commits.is_one() {
        true => commit_cell(commits.newest(), app.commit_model(commits.newest())),
        false => range_cell(app, commits.oldest(), commits.newest()),
    };

    // The first line is cut before the state drops, since a cut text keeps its meaning.
    vec![
        commits,
        Cell::new(vec![(place, theme::DIM)]),
        Cell::new(vec![(state.to_owned(), state_style)]),
        Cell::new(vec![(first_line.to_owned(), Style::new())]).cutting(),
    ]
}

/// The cells of a match of the search: its commit, its place, and the text that it was found in with the matched
/// characters highlighted, or the row of the list's item that it was found in.
fn match_row(app: &App, found: &SearchMatch) -> Vec<Cell> {
    let Some(source) = app.match_source(found) else {
        return Vec::new();
    };
    let document = app.search_document();
    // A match names its commit by its index, and the matches before a reload stay until the new ones arrive, so the
    // document may have no commit at the index.
    let model = |commit: u32| document.and_then(|document| document.commits.get(commit as usize));
    let commit = |commit: u32| model(commit).map_or_else(|| Cell::new(Vec::new()), |model| commits_cell(app, model));
    let line = |text: &str, line: u32| text.lines().nth(line as usize).unwrap_or_default().to_owned();
    let (commit, place, text) = match source {
        Source::Item { item, .. } => return highlight_cells(item_row(app, item), &found.ranges),
        Source::Description { entry, text } => (commit(entry.commit), "description".to_owned(), line(text, found.line)),
        Source::Path { entry, path } => (commit(entry.commit), "path".to_owned(), path.to_string()),
        Source::Folder { commit: index, .. } => (
            commit(*index),
            "folder".to_owned(),
            source.line().map(String::from).unwrap_or_default(),
        ),
        Source::Diff { entry, key, .. } => {
            let file = model(entry.commit).and_then(|model| match model.entry(entry.entry? as usize)? {
                Entry::File(file) => Some(file),
                Entry::Description(_) => None,
            });
            let row = file
                .filter(|file| file.shown_key() == key)
                .and_then(|file| file.full.as_ref()?.text.as_ref())
                .and_then(|text| text.diff.hunk(found.hunk as usize)?.row(found.line as usize));
            let name = file.map_or("", |file| file_name(&file.path));
            let (place, text) = match row {
                Some(row) => {
                    let line = match row.kind {
                        RowKind::Context { new, .. } | RowKind::Added { new } => new.to_string(),
                        RowKind::Removed { old } => format!("-{old}"),
                    };
                    (format!("{name}:{line}"), row.text.to_owned())
                }
                None => (name.to_owned(), String::new()),
            };
            (commit(entry.commit), place, text)
        }
    };

    vec![
        commit,
        Cell::new(vec![(place, theme::DIM)]),
        Cell::new(highlighted(&text, &found.ranges)).cutting(),
    ]
}

/// The cell of the commits of `model`, a commit of a document: its short change ID, or the change IDs of the ends of
/// a range of several commits, such as `lwrp..ypyp`.
fn commits_cell(app: &App, model: &CommitModel) -> Cell {
    match model.changes() {
        [newest, .., oldest] => range_cell(app, oldest, newest),
        _ => commit_cell(&model.change, app.commit_model(&model.change)),
    }
}

/// The cell of the short change IDs of the ends of a range of several commits, such as `lwrp..ypyp`.
fn range_cell(app: &App, oldest: &ChangeId, newest: &ChangeId) -> Cell {
    let mut range = commit_cell(oldest, app.commit_model(oldest));
    range.spans.push(("..".to_owned(), theme::DIM));
    range.spans.extend(commit_cell(newest, app.commit_model(newest)).spans);

    range
}

/// The spans of `text` without its leading whitespace, with the bytes of `ranges` highlighted as matches.
fn highlighted(text: &str, ranges: &[Range<u32>]) -> Vec<(String, Style)> {
    let start = text.len() - text.trim_start().len();
    let mut spans = Vec::new();
    let mut end = start;
    for range in ranges {
        let (from, to) = ((range.start as usize).max(end), (range.end as usize).min(text.len()));
        if from >= to || !text.is_char_boundary(from) || !text.is_char_boundary(to) {
            continue;
        }
        spans.push((text[end..from].to_owned(), Style::new()));
        spans.push((text[from..to].to_owned(), MATCHED));
        end = to;
    }
    spans.push((text[end..].to_owned(), Style::new()));
    spans.retain(|(text, _)| !text.is_empty());

    spans
}

/// The cell of the short change ID of the commit of `change`, with the prefix that names it highlighted while the
/// stack has the commit as `model`.
fn commit_cell(change: &ChangeId, model: Option<&CommitModel>) -> Cell {
    let change = change.as_ref();

    Cell::new(fields::change_id(
        change,
        model.map_or(0, |model| model.details.change_id_prefix_len),
        theme::CHANGE_PREFIX,
    ))
}

/// What `file` is, when its diff has no hunks of text: renamed or copied without changes, or the reason, such as
/// `binary`.
fn whole_file_label(file: &FileModel) -> String {
    if let Some(source) = file.copy_source.as_ref().filter(|_| file.is_copy_without_changes()) {
        return match source.kind {
            CopyKind::Rename => "renamed".to_owned(),
            CopyKind::Copy => "copied".to_owned(),
        };
    }

    match file.diff.shape().map(|shape| &shape.body) {
        Some(ShapeBody::Whole { reason, .. }) => reason.to_string(),
        Some(ShapeBody::Text(_)) | None => String::new(),
    }
}

/// The matched characters of a match of the search, which stand out from the text without the background that the
/// diff pane gives the matches.
const MATCHED: Style = Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD);
