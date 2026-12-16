//! Draws the list panel under the stack pane: the open list, or else the last list that was open, with a row per
//! item in the list's order, in columns that say where the item is and what it is, and the item that the list is on
//! highlighted and in view.

use std::{borrow::Cow, collections::HashMap, iter, ops::Range};

use itertools::Itertools as _;
use jujuba_keymap::ListKind;
use jujuba_model::{ChangeId, RepoPath};
use jujuba_review::{Comment, CommentTarget};
use ratatui::{
    Frame,
    buffer::Buffer,
    layout::Rect,
    style::{Color, Modifier, Style},
};
use unicode_width::UnicodeWidthStr as _;

use crate::{
    app::{
        App, ListField, ListItem, ListItems, ListSearchFields, Pane, ReviewTarget, SearchMatch, SearchProgress,
        comment_place, diff_match_place_and_text,
        models::{ListModel, SearchTarget},
    },
    commits::{CommitModel, DiffKey, Revision},
    view::{
        Scrollbar, draw_pane_border,
        fields::{self, Field, Kind},
        panes::{ChangeLabel, PaneFrame, Piece},
        text, theme,
    },
};

/// Cached column widths of the list panel, measured over all items of its list so columns keep their widths while the
/// list scrolls. The columns of the unreviewed list are measured per commit and per file, and updated only for what
/// changed, so drawing does not format every item of a list of thousands.
#[derive(Default)]
pub(super) struct ListColumns {
    /// The fingerprint of what the rows showed when `columns` was measured.
    content: Option<u64>,

    /// For each commit of the stack, the columns of the rows of its description and hunks in the unreviewed list.
    /// Marks don't change them, and a reload re-measures only the commits that changed.
    commits: Vec<CommitRows>,

    /// The widest unreviewed columns and the stack document revision that produced them.
    unreviewed: Option<(Revision, Columns)>,

    columns: Columns,
}

impl ListColumns {
    /// Re-measures the columns of the list panel if what its rows show changed.
    fn update(&mut self, app: &App) {
        let kind = app.list_panel_kind();
        if kind == ListKind::Unreviewed {
            let revision = app.stack_document_revision();
            if self.content.is_none()
                && self
                    .unreviewed
                    .as_ref()
                    .is_some_and(|(measured, _)| *measured == revision)
            {
                return;
            }

            if self
                .unreviewed
                .as_ref()
                .is_none_or(|(measured, _)| *measured != revision)
            {
                self.update_unreviewed_rows(app);
                let columns = Columns::widest(self.commits.iter().map(|rows| &rows.columns));
                self.unreviewed = Some((revision, columns));
            }

            self.columns = self.unreviewed.as_ref().expect("the columns were measured").1.clone();
            // Mark `content` as `None` when showing `Unreviewed` so returning to `Unreviewed` skips fingerprinting
            // while switching to `Comments` or `Search` always re-checks its fingerprint.
            self.content = None;
            return;
        }

        let content = app.rows_fingerprint(kind);
        if self.content == Some(content) {
            return;
        }

        let items = app.list_items(kind);
        self.columns = Columns::of((0..items.len()).filter_map(|index| ListRow::at(app, items, index)));
        self.content = Some(content);
    }

    /// Re-measures the columns of the unreviewed list's rows for the commits that changed since they were measured,
    /// and in those, for the files whose diffs changed.
    fn update_unreviewed_rows(&mut self, app: &App) {
        let commits = app.commits();
        if self.commits.len() == commits.len()
            && iter::zip(&self.commits, commits).all(|(rows, model)| rows.revision == model.revision())
        {
            return;
        }

        // Fast path when the stack's commits kept their order: update only the changed commits in place without
        // draining into a `HashMap`.
        if self.commits.len() == commits.len()
            && iter::zip(&self.commits, commits).all(|(rows, model)| rows.change == model.change)
        {
            for (rows, model) in iter::zip(&mut self.commits, commits) {
                if rows.revision != model.revision() {
                    let old_files = std::mem::take(&mut rows.files);
                    *rows = CommitRows::build(model, old_files);
                }
            }
            return;
        }

        // A commit that changed keeps the columns of the files whose diffs it shows as before.
        let mut old: HashMap<ChangeId, CommitRows> =
            self.commits.drain(..).map(|rows| (rows.change.clone(), rows)).collect();
        self.commits.extend(commits.iter().map(|model| {
            let old_files = match old.remove(&model.change) {
                Some(old) if old.revision == model.revision() => return old,
                Some(old) => old.files,
                None => HashMap::new(),
            };

            CommitRows::build(model, old_files)
        }));
    }

    fn columns(&self) -> &Columns {
        &self.columns
    }
}

/// The columns of the rows that the description and every hunk of a commit have in the unreviewed list, whether they
/// are reviewed or not.
struct CommitRows {
    change: ChangeId,

    /// The revision of the commit that the columns were measured for.
    revision: Revision,

    columns: Columns,

    /// The columns of the rows of the hunks of each file whose diff is known, by the versions of the diff that the
    /// file shows and the length of the prefix of the commit's change ID, which are what the rows show.
    files: HashMap<(DiffKey, usize), Columns>,
}

impl CommitRows {
    fn build(model: &CommitModel, mut old_files: HashMap<(DiffKey, usize), Columns>) -> Self {
        // A file whose diff isn't known yet has no rows.
        let mut files = HashMap::with_capacity(model.files().len());
        files.extend(
            model
                .files()
                .iter()
                .filter(|file| file.diff.shape().is_some())
                .map(|file| {
                    let key = (file.shown_key().clone(), model.details.change_id_prefix_len);
                    let columns = old_files
                        .remove(&key)
                        .unwrap_or_else(|| Columns::of([ListRow::hunk(&model.change, Some(model), &file.path)]));

                    (key, columns)
                }),
        );
        let description = Columns::of([ListRow::description(&model.change, Some(model))]);

        Self {
            change: model.change.clone(),
            revision: model.revision(),
            columns: Columns::widest(iter::once(&description).chain(files.values())),
            files,
        }
    }
}

/// Draws the list panel in `area`, and returns the furthest column it can scroll to horizontally.
pub(super) fn draw_list_panel(
    app: &App,
    frame: &mut Frame,
    area: Rect,
    column: u16,
    columns_cache: &mut ListColumns,
) -> u16 {
    /// The background of the item that a closed list was left on.
    const REMEMBERED: Style = Style::new().bg(Color::Indexed(235));

    if area.is_empty() {
        return 0;
    }

    let model = ListModel::new(app);
    let list = model.panel_list();
    // The first column doesn't scroll sideways, and takes at most half of the panel.
    let gutter_width = if model.is_empty() {
        0
    } else {
        columns_cache.update(app);
        let first_column = columns_cache.columns().widths().next().unwrap_or(0);
        u16::try_from(first_column)
            .unwrap_or(u16::MAX)
            .min(app.panes().body(Pane::List).width / 2)
    };
    let panel_frame = PaneFrame::new(app, Pane::List, gutter_width, model.head.map(|index| index as u32));
    let border = theme::pane_border(panel_frame.is_focused, panel_frame.is_extending);
    let body = draw_pane_border(frame, area, header_fields(&model), border);

    if model.is_empty() {
        let empty = match model.kind {
            ListKind::Comments => "No comments",
            ListKind::Unreviewed => "Everything is reviewed",
            ListKind::Search if model.query.is_none() => "No search yet",
            ListKind::Search => "No matches",
        };
        text::write(frame.buffer_mut(), body, empty, |_| theme::DIM);
        return 0;
    }

    Scrollbar {
        count: model.len() as u32,
        first: panel_frame.first,
        mark: panel_frame.position_line,
    }
    .draw(frame, area, border);
    let columns = columns_cache.columns();
    let content_width = body.width.saturating_sub(panel_frame.gutter_width + 2);
    let widths = (column == 0).then(|| widths_after_gutter(columns, usize::from(content_width)));
    let buffer = frame.buffer_mut();

    for (index, y) in
        (panel_frame.first as usize..list.items.len()).zip(panel_frame.body.top()..panel_frame.body.bottom())
    {
        let Some(item) = list.items.get(index) else {
            continue;
        };
        // While the search prompt looks through the list, its rows show the matches.
        let list_row = match app.row_matches(index) {
            Some((source, matches)) => {
                let fields = ListSearchFields::of(app, &item);
                if *source == fields.text() {
                    ListRow::of(app, &item, FieldMatches::some(&fields, matches))
                } else {
                    ListRow::of(app, &item, FieldMatches::NONE)
                }
            }
            None => ListRow::of(app, &item, FieldMatches::NONE),
        };
        let is_selected = list.selected.as_ref().is_some_and(|selected| selected.contains(&index));
        let is_head = list.head == Some(index);
        let row = Rect { y, height: 1, ..body };

        if is_selected {
            buffer.set_style(row, theme::SELECTED);
        } else if !model.is_open && is_head {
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
        let mut cells = list_row.cells.iter();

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

/// Formats the search list's head position among `progress`'s matches, `"searching…"` while the search takes a while,
/// or `None` until the first matches arrive. A `+` after the count says that the search stopped at its limit.
pub fn search_place(progress: SearchProgress<'_>, head: Option<usize>) -> Option<String> {
    if progress.is_slow {
        return Some("searching…".to_owned());
    }

    if !progress.is_done && progress.matches.is_empty() {
        return None;
    }

    let more = if progress.is_truncated { "+" } else { "" };

    Some(format!(
        "{}/{}{more}",
        head.map_or(0, |head| head + 1),
        progress.matches.len()
    ))
}

/// The fields of the panel's header: the list's name, what it lists, and the place of its head among its items.
fn header_fields(model: &ListModel<'_>) -> Vec<Field> {
    let len = model.len();
    // The place counts the items from 1, so a list without items is at 0.
    let position = Field::place(
        format!("{}/{len}", model.head.map_or(0, |head| head + 1)),
        Style::new(),
        len,
    );

    match model.kind {
        ListKind::Comments => vec![Field::name("Comments"), position],
        ListKind::Unreviewed => vec![Field::name("Unreviewed"), position],
        ListKind::Search => {
            let mut fields = vec![Field::name("Search")];

            if let Some(query) = model.query {
                fields.push(Field::text(Kind::Subject, format!("{} \"{}\"", query.kind, query.text)));
            }

            let place = model
                .search_progress
                .and_then(|progress| search_place(progress, model.head));

            fields.push(place.map_or(position, |place| Field::place(place, Style::new(), len)));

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

/// The cells of a row of the list panel, by column. An item that is gone has none.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct ListRow {
    cells: Vec<ListCell>,
}

impl ListRow {
    /// The row of the item at `index`, with empty cells for an item that is gone.
    fn at(app: &App, items: ListItems<'_>, index: usize) -> Option<Self> {
        let item = items.get(index)?;
        Some(Self::of(app, &item, FieldMatches::NONE))
    }

    fn of(app: &App, item: &ListItem, matches: FieldMatches<'_>) -> Self {
        let cells = match item {
            ListItem::Comment(id) => app
                .comments()
                .get(*id)
                .map_or_else(Vec::new, |comment| Self::comment_cells(app, comment, matches)),
            ListItem::Unreviewed { commit, target } => Self::unreviewed(app, *commit, target, matches).cells,
            ListItem::Match(found) => Self::match_cells(app, found, matches),
        };

        Self { cells }
    }

    fn of_with_item_matches(app: &App, item: &ListItem, ranges: &[Range<u32>]) -> Self {
        if ranges.is_empty() {
            return Self::of(app, item, FieldMatches::NONE);
        }

        let fields = ListSearchFields::of(app, item);
        Self::of(app, item, FieldMatches::some(&fields, ranges))
    }

    fn unreviewed(app: &App, commit: usize, target: &ReviewTarget, matches: FieldMatches<'_>) -> Self {
        let model = app.commits().get(commit);

        match target {
            ReviewTarget::Description(change) => Self::description_highlighted(change, model, matches),
            ReviewTarget::Hunk(hunk) => Self::hunk_highlighted(&hunk.change, model, &hunk.path, matches),
        }
    }

    /// The cells of a comment: its commits, its status, its place, and its first line. A range of several commits
    /// shows as the change IDs of its ends, such as `lwrp..ypyp`.
    fn comment_cells(app: &App, comment: &Comment, matches: FieldMatches<'_>) -> Vec<ListCell> {
        let commits = &comment.commits;
        let place = comment_place(comment);
        let state = if comment.yanked { "yanked" } else { "open" };
        let outdated = app.comment_outdated_count(comment.id);
        let state_part = match (outdated, comment.yanked) {
            (0, true) => ListPart::Secondary,
            (0, false) => ListPart::Open,
            (_, _) => ListPart::Outdated,
        };
        let mut state_pieces = Vec::with_capacity(if outdated > 0 { 3 } else { 1 });
        push_field_piece(
            &mut state_pieces,
            Cow::Borrowed(state),
            state_part,
            matches,
            ListField::Status,
        );
        if outdated > 0 {
            let prefix: Cow<'static, str> = match comment.targets.len() {
                1 => " · ".into(),
                targets => format!(" · {outdated} of {targets} ").into(),
            };
            state_pieces.push(list_piece(prefix, state_part));
            push_field_piece(
                &mut state_pieces,
                Cow::Borrowed("outdated"),
                state_part,
                matches,
                ListField::Outdated,
            );
        }

        let first_line = comment.body.as_ref().lines().next().unwrap_or_default();
        let commits = match commits.is_one() {
            true => ListCell::commit_highlighted(
                commits.newest(),
                app.commit_model(commits.newest()),
                matches,
                ListField::CommitOldest,
            ),
            false => ListCell::range_highlighted(app, commits.oldest(), commits.newest(), matches),
        };

        let place_part = match comment.targets.first() {
            CommentTarget::Directory(_) => ListPart::Directory,
            _ => ListPart::Secondary,
        };

        vec![
            commits,
            ListCell {
                text: state_pieces,
                cuts: false,
            },
            ListCell::new([(place.into(), place_part)])
                .cutting()
                .highlighted_field(matches, ListField::Place),
            ListCell::new([(first_line.to_owned().into(), ListPart::Text)])
                .cutting()
                .highlighted_field(matches, ListField::Text),
        ]
    }

    /// The cells of a match of the search: its commit, its place, and the text that it was found in with the matched
    /// characters highlighted, or the row of the list's item that it was found in.
    fn match_cells(app: &App, found: &SearchMatch, matches: FieldMatches<'_>) -> Vec<ListCell> {
        let Some(target) = SearchTarget::resolve(app, found) else {
            return Vec::new();
        };

        let document = app.search_document();
        // A match names its commit by its index, and the matches before a reload stay until the new ones arrive, so
        // the document may have no commit at the index.
        let commit = |commit: usize| {
            document.and_then(|document| document.commits.get(commit)).map_or_else(
                || ListCell::new([]),
                |model| match model.changes() {
                    [newest, .., oldest] => ListCell::range_highlighted(app, oldest, newest, matches),
                    _ => ListCell::commit_highlighted(
                        &model.change,
                        app.commit_model(&model.change),
                        matches,
                        ListField::CommitOldest,
                    ),
                },
            )
        };
        let (commit, place, text): (_, Cow<'static, str>, _) = match target {
            SearchTarget::ListItem(item) => {
                if let Some((fields, prompt_ranges)) = matches.inner {
                    let combined = Self::of_with_item_matches(app, item, &found.ranges);
                    let prompt = Self::of(app, item, FieldMatches::some(fields, prompt_ranges));

                    return merge_matched_cells(combined.cells, prompt.cells);
                }

                return Self::of_with_item_matches(app, item, &found.ranges).cells;
            }
            SearchTarget::Description { commit: index, text } => (commit(index), "description".into(), text.to_owned()),
            SearchTarget::Path { commit: index, path } => (commit(index), "path".into(), path.to_string()),
            SearchTarget::Folder { commit: index, path } => (commit(index), "folder".into(), format!("{path}/")),
            SearchTarget::Diff {
                commit: index,
                path,
                row,
            } => {
                let (place, text) = diff_match_place_and_text(path, row);
                (commit(index), place.into(), text.to_owned())
            }
        };

        // The text shows without its leading whitespace.
        let indent = text.len() - text.trim_start().len();
        let shown = ListCell::new([(text[indent..].to_owned().into(), ListPart::Text)]).cutting();
        let shown = if indent == 0 {
            shown.highlighted(&found.ranges)
        } else {
            let ranges = found
                .ranges
                .iter()
                .map(|range| range.start.saturating_sub(indent as u32)..range.end.saturating_sub(indent as u32))
                .collect_vec();
            shown.highlighted(&ranges)
        }
        .highlighted_field(matches, ListField::Text);

        vec![
            commit,
            ListCell::new([(place, ListPart::Secondary)]).highlighted_field(matches, ListField::Place),
            shown,
        ]
    }

    /// The row that the unreviewed list has for the description of the commit of `change`, whose model is
    /// `model` while the stack has it.
    fn description(change: &ChangeId, model: Option<&CommitModel>) -> Self {
        Self::description_highlighted(change, model, FieldMatches::NONE)
    }

    fn description_highlighted(change: &ChangeId, model: Option<&CommitModel>, matches: FieldMatches<'_>) -> Self {
        Self {
            cells: vec![
                ListCell::commit_highlighted(change, model, matches, ListField::CommitOldest),
                ListCell::new([("description".into(), ListPart::Text)])
                    .cutting()
                    .highlighted_field(matches, ListField::Text),
            ],
        }
    }

    /// The row that the unreviewed list has for a hunk of the file at `path` of the commit of `change`, whose
    /// model is `model` while the stack has it: its commit, and the file and its directory.
    fn hunk(change: &ChangeId, model: Option<&CommitModel>, path: &RepoPath) -> Self {
        Self::hunk_highlighted(change, model, path, FieldMatches::NONE)
    }

    fn hunk_highlighted(
        change: &ChangeId,
        model: Option<&CommitModel>,
        path: &RepoPath,
        matches: FieldMatches<'_>,
    ) -> Self {
        // The file's name comes first, so that a narrow panel cuts its directory rather than its name.
        let directory = path
            .as_ref()
            .rsplit_once('/')
            .map(|(dir, _)| dir)
            .filter(|dir| !dir.is_empty());
        let mut pieces = Vec::with_capacity(if directory.is_some() { 3 } else { 1 });
        push_field_piece(
            &mut pieces,
            path.file_name().to_owned().into(),
            ListPart::Text,
            matches,
            ListField::Text,
        );
        if let Some(directory) = directory {
            pieces.push(list_piece(Cow::Borrowed("  "), ListPart::Secondary));
            push_field_piece(
                &mut pieces,
                directory.to_owned().into(),
                ListPart::Secondary,
                matches,
                ListField::Directory,
            );
        }

        Self {
            cells: vec![
                ListCell::commit_highlighted(change, model, matches, ListField::CommitOldest),
                ListCell {
                    text: pieces,
                    cuts: true,
                },
            ],
        }
    }
}

fn list_piece(text: Cow<'static, str>, part: ListPart) -> Piece<'static, ListText> {
    Piece::new(
        text,
        ListText {
            part,
            is_matched: false,
        },
    )
}

fn push_field_piece(
    out: &mut Vec<Piece<'static, ListText>>,
    text: Cow<'static, str>,
    part: ListPart,
    matches: FieldMatches<'_>,
    field: ListField,
) {
    let piece = list_piece(text, part);
    let Some((fields, ranges)) = matches.inner else {
        out.push(piece);
        return;
    };
    let field_ranges = fields.field_ranges(ranges, field);
    if field_ranges.is_empty() {
        out.push(piece);
    } else {
        out.extend(highlight_pieces(vec![piece], &field_ranges));
    }
}

/// Optional search-prompt match ranges over the semantic fields of a list item.
#[derive(Clone, Copy)]
struct FieldMatches<'a> {
    inner: Option<(&'a ListSearchFields, &'a [Range<u32>])>,
}

impl<'a> FieldMatches<'a> {
    const NONE: Self = Self { inner: None };

    fn some(fields: &'a ListSearchFields, ranges: &'a [Range<u32>]) -> Self {
        Self {
            inner: (!ranges.is_empty()).then_some((fields, ranges)),
        }
    }
}

/// Marks the byte `matches` in `pieces` as matched without changing other pieces' existing match flags.
fn highlight_pieces(pieces: Vec<Piece<'static, ListText>>, matches: &[Range<u32>]) -> Vec<Piece<'static, ListText>> {
    if matches.is_empty() {
        return pieces;
    }

    let mut offset = 0;
    let mut out = Vec::with_capacity(pieces.len());
    for Piece { text, kind } in pieces {
        let end_offset = offset + text.len();
        if !matches
            .iter()
            .any(|range| (range.start as usize) < end_offset && (range.end as usize) > offset)
        {
            out.push(Piece { text, kind });
            offset = end_offset;
            continue;
        }

        let matched = ListText {
            is_matched: true,
            ..kind
        };
        let mut start = 0;
        for range in matches {
            let (from, to) = (
                (range.start as usize).saturating_sub(offset).clamp(start, text.len()),
                (range.end as usize).saturating_sub(offset).clamp(start, text.len()),
            );
            if from >= to || !text.is_char_boundary(from) || !text.is_char_boundary(to) {
                continue;
            }

            if from > start {
                out.push(Piece::new(text[start..from].to_owned(), kind));
            }
            out.push(Piece::new(text[from..to].to_owned(), matched));
            start = to;
        }

        if start < text.len() {
            out.push(Piece::new(text[start..].to_owned(), kind));
        }
        offset = end_offset;
    }

    out
}

/// Unions the `is_matched` flags of two identically-structured cell lists (outer search match + live prompt preview).
fn merge_matched_cells(base: Vec<ListCell>, extra: Vec<ListCell>) -> Vec<ListCell> {
    base.into_iter()
        .zip(extra)
        .map(|(cell, extra)| {
            let mut ranges = Vec::new();
            let mut offset = 0u32;
            for piece in &extra.text {
                let len = piece.text.len() as u32;
                if piece.kind.is_matched {
                    ranges.push(offset..offset + len);
                }
                offset += len;
            }
            cell.highlighted(&ranges)
        })
        .collect()
}

/// A cell of a row of the list panel, which drops with its column, as [`Columns`] decides.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ListCell {
    text: Vec<Piece<'static, ListText>>,

    /// Whether the cell's column is cut to fit before it drops.
    cuts: bool,
}

impl ListCell {
    fn new(text: impl IntoIterator<Item = (Cow<'static, str>, ListPart)>) -> Self {
        Self {
            text: text
                .into_iter()
                .map(|(text, part)| {
                    Piece::new(
                        text,
                        ListText {
                            part,
                            is_matched: false,
                        },
                    )
                })
                .collect(),
            cuts: false,
        }
    }

    /// The cell, whose column is cut to fit before it drops.
    fn cutting(mut self) -> Self {
        self.cuts = true;

        self
    }

    fn highlighted(mut self, matches: &[Range<u32>]) -> Self {
        self.text = highlight_pieces(self.text, matches);

        self
    }

    fn highlighted_field(mut self, matches: FieldMatches<'_>, field: ListField) -> Self {
        if let Some((fields, ranges)) = matches.inner {
            let field_ranges = fields.field_ranges(ranges, field);
            if !field_ranges.is_empty() {
                self.text = highlight_pieces(self.text, &field_ranges);
            }
        }

        self
    }

    /// The number of columns that the cell's text takes.
    fn width(&self) -> usize {
        self.text.iter().map(|piece| piece.text.width()).sum()
    }

    /// The cell of the short change ID of the commit of `change`, with the prefix that names it while the stack has the
    /// commit as `model`.
    fn commit_highlighted(
        change: &ChangeId,
        model: Option<&CommitModel>,
        matches: FieldMatches<'_>,
        field: ListField,
    ) -> Self {
        let (prefix, rest) = ChangeLabel {
            id: change,
            prefix_len: model.map_or(0, |model| model.details.change_id_prefix_len),
        }
        .shown();

        Self::new([
            (prefix.to_owned().into(), ListPart::ChangePrefix),
            (rest.to_owned().into(), ListPart::ChangeRest),
        ])
        .highlighted_field(matches, field)
    }

    /// The cell of the short change IDs of the ends of a range of several commits, such as `lwrp..ypyp`.
    fn range_highlighted(app: &App, oldest: &ChangeId, newest: &ChangeId, matches: FieldMatches<'_>) -> Self {
        let mut range = Self::commit_highlighted(oldest, app.commit_model(oldest), matches, ListField::CommitOldest);
        range.text.push(list_piece(Cow::Borrowed(".."), ListPart::Secondary));
        range
            .text
            .extend(Self::commit_highlighted(newest, app.commit_model(newest), matches, ListField::CommitNewest).text);

        range
    }
}

/// What a piece of a cell's text is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ListText {
    part: ListPart,

    /// Whether a match of a search covers the piece.
    is_matched: bool,
}

/// The part of a list's row that a piece of text belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ListPart {
    /// The prefix of a change ID that names its commit.
    ChangePrefix,

    ChangeRest,

    /// What the item is, such as the first line of a comment or the name of a file.
    Text,

    /// What says where the item is or how old it is, which shows less prominent.
    Secondary,

    /// A folder path, whose last component identifies the folder when the path is cut.
    Directory,

    /// The state of a comment that isn't yanked yet.
    Open,

    /// The state of a comment whose anchored lines changed since.
    Outdated,
}

/// The columns of a table: each as wide as its widest cell, and whether the first row's cell cuts. A table that doesn't
/// fit drops its columns from the right, and cuts a column whose cells cut before it drops.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Columns(Vec<(usize, bool)>);

impl Columns {
    /// The columns of the table of `rows`.
    fn of(rows: impl IntoIterator<Item = ListRow>) -> Self {
        let mut columns: Vec<(usize, bool)> = Vec::new();
        for row in rows {
            if columns.is_empty() {
                columns = row.cells.iter().map(|cell| (cell.width(), cell.cuts)).collect();
                continue;
            }

            for ((widest, _), cell) in columns.iter_mut().zip(row.cells) {
                *widest = (*widest).max(cell.width());
            }
        }

        Self(columns)
    }

    /// The columns of the tables of `tables`, whose rows the table of all their rows has: each as wide as the widest of
    /// those columns, and cut if the first table's is.
    fn widest<'a>(tables: impl IntoIterator<Item = &'a Self>) -> Self {
        let mut columns: Vec<(usize, bool)> = Vec::new();
        for table in tables {
            if columns.is_empty() {
                columns.clone_from(&table.0);
                continue;
            }

            for ((widest, _), (width, _)) in columns.iter_mut().zip(&table.0) {
                *widest = (*widest).max(*width);
            }
        }

        Self(columns)
    }

    /// The width of each column before any are cut or dropped.
    fn widths(&self) -> impl Iterator<Item = usize> + '_ {
        self.0.iter().map(|&(width, _)| width)
    }

    /// For each column, its width before any are cut or dropped, and whether it is cut to fit before it drops.
    fn iter(&self) -> impl Iterator<Item = (usize, bool)> + '_ {
        self.0.iter().copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn highlight_pieces_preserves_parts_and_merges_matches() {
        let base = ListCell::new([
            (Cow::Borrowed("ab"), ListPart::ChangePrefix),
            (Cow::Borrowed("cd"), ListPart::ChangeRest),
        ])
        .highlighted(std::slice::from_ref(&(1..3)));
        assert_eq!(
            base.text
                .iter()
                .map(|piece| (piece.text.as_ref(), piece.kind.part, piece.kind.is_matched))
                .collect_vec(),
            [
                ("a", ListPart::ChangePrefix, false),
                ("b", ListPart::ChangePrefix, true),
                ("c", ListPart::ChangeRest, true),
                ("d", ListPart::ChangeRest, false),
            ]
        );

        let extra = ListCell::new([
            (Cow::Borrowed("ab"), ListPart::ChangePrefix),
            (Cow::Borrowed("cd"), ListPart::ChangeRest),
        ])
        .highlighted(std::slice::from_ref(&(3..4)));
        let merged = merge_matched_cells(vec![base], vec![extra]);
        assert_eq!(
            merged[0]
                .text
                .iter()
                .map(|piece| (piece.text.as_ref(), piece.kind.is_matched))
                .collect_vec(),
            [("a", false), ("b", true), ("c", true), ("d", true)]
        );
    }
}
