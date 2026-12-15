//! The list panel: the open list, or else the last list that was open, with a row per item in the list's order, in
//! columns that say where the item is and what it is.

use std::{borrow::Cow, ops::Range};

use itertools::Itertools as _;
use keymap::ListKind;
use model::{ChangeId, RepoPath};
use review::{Comment, CommentTarget};
use unicode_width::UnicodeWidthStr as _;

use crate::{
    app::{
        App, ListField, ListItem, ListItems, ListSearchFields, Pane, PanelList, ReviewTarget, SearchMatch, SearchQuery,
        list_fields::{comment_place, diff_match_place_and_text},
        models::{ChangeLabel, PaneFrame, PaneModel, Piece, search::SearchTarget},
    },
    commits::CommitModel,
};

/// What the list panel shows.
pub struct ListPanel<'a> {
    app: &'a App,
    list: PanelList<'a>,
    frame: PaneFrame,
}

impl<'a> ListPanel<'a> {
    /// What the list panel shows.
    pub fn new(app: &'a App) -> Self {
        let list = app.panel_list();
        // The first column doesn't scroll sideways, and takes at most half of the panel.
        let body = app.panes().body(Pane::List);
        let first_column = app.list_panel_columns().widths().next().unwrap_or(0);
        let gutter_width = u16::try_from(first_column).unwrap_or(u16::MAX).min(body.width / 2);
        let frame = PaneFrame::new(app, Pane::List, gutter_width, list.head.map(|index| index as u32));

        Self { app, list, frame }
    }
}

impl ListRow {
    /// The item at `index` and its row, with empty cells for an item that is gone.
    pub(crate) fn at(app: &App, items: ListItems<'_>, index: usize) -> Option<(ListItem, Self)> {
        let item = items.get(index)?;
        let row = Self::of(app, &item, FieldMatches::NONE);

        Some((item, row))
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
    pub(crate) fn description(change: &ChangeId, model: Option<&CommitModel>) -> Self {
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
    pub(crate) fn hunk(change: &ChangeId, model: Option<&CommitModel>, path: &RepoPath) -> Self {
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

impl<'a> ListPanel<'a> {
    /// The columns of the panel, measured over all items of its list, so that they keep their widths while the list
    /// scrolls.
    pub fn columns(&self) -> &'a Columns {
        self.app.list_panel_columns()
    }

    /// The item at `index`, without formatting its row.
    #[cfg(test)]
    pub(crate) fn item(&self, index: usize) -> Option<ListItem> {
        self.list.items.get(index)
    }

    /// All items of the list, in order, without formatting their rows.
    #[cfg(test)]
    pub(crate) fn items(&self) -> impl Iterator<Item = ListItem> + '_ {
        (0..self.list.items.len()).filter_map(|index| self.list.items.get(index))
    }

    /// The indices of the items selected by the open list, or `None` when the list is closed or empty.
    #[cfg(test)]
    pub(crate) fn selected(&self) -> Option<Range<usize>> {
        self.list.selected.clone().filter(|range| !range.is_empty())
    }
}

impl<'a> PaneModel for ListPanel<'a> {
    type Header = ListHeader<'a>;
    type Line = ListLine;

    fn header(&self) -> ListHeader<'a> {
        let is_search = self.list.kind == ListKind::Search;

        ListHeader {
            kind: self.list.kind,
            head: self.list.head,
            len: self.list.items.len(),
            is_open: self.list.selected.is_some(),
            query: self.app.search_query().filter(|_| is_search),
            search_place: self.app.search_place(self.list.head).filter(|_| is_search),
        }
    }

    fn len(&self) -> usize {
        self.list.items.len()
    }

    fn line(&self, index: usize) -> Option<ListLine> {
        let item = self.list.items.get(index)?;
        let fields = ListSearchFields::of(self.app, &item);
        // While the search prompt looks through the list, its rows show the matches.
        let row = match self.app.row_matches(index, &fields.text()) {
            [] => ListRow::of(self.app, &item, FieldMatches::NONE),
            matches => ListRow::of(self.app, &item, FieldMatches::some(&fields, matches)),
        };

        Some(ListLine {
            item,
            row,
            is_selected: self
                .list
                .selected
                .as_ref()
                .is_some_and(|selected| selected.contains(&index)),
            is_head: self.list.head == Some(index),
        })
    }

    fn frame(&self) -> PaneFrame {
        self.frame
    }
}

/// The header of the list panel.
#[derive(Debug, PartialEq)]
pub struct ListHeader<'a> {
    pub kind: ListKind,

    /// The index of the item that the list is on, or was left on, or `None` without items.
    pub head: Option<usize>,

    /// The number of items.
    pub len: usize,

    /// Whether the list is open, rather than the last list that was open.
    pub is_open: bool,

    /// The query of the last search, in the search list.
    pub query: Option<&'a SearchQuery>,

    /// The position and total number of matches in the search list, or `searching…` while a search takes a while.
    /// A `+` after the total means the search reached its limit.
    pub search_place: Option<String>,
}

/// A row of the list panel.
#[derive(Debug, PartialEq)]
pub struct ListLine {
    /// The item that the row shows.
    pub item: ListItem,

    /// The row, with the matches of the search prompt highlighted while it looks through the list.
    pub row: ListRow,

    /// Whether the open list selects the item.
    pub is_selected: bool,

    /// Whether the list is on the item, or was left on it.
    pub is_head: bool,
}

/// The cells of a row of the list panel, by column. An item that is gone has none.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ListRow {
    pub cells: Vec<ListCell>,
}

/// A cell of a row of the list panel, which drops with its column, as [`Columns`] decides.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListCell {
    pub text: Vec<Piece<'static, ListText>>,

    /// Whether the cell's column is cut to fit before it drops.
    pub cuts: bool,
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
    pub fn width(&self) -> usize {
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
pub struct ListText {
    pub part: ListPart,

    /// Whether a match of a search covers the piece.
    pub is_matched: bool,
}

/// The part of a list's row that a piece of text belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ListPart {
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
pub struct Columns(Vec<(usize, bool)>);

impl Columns {
    /// The columns of the table of `rows`.
    pub(crate) fn of(rows: impl IntoIterator<Item = ListRow>) -> Self {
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
    pub(crate) fn widest<'a>(tables: impl IntoIterator<Item = &'a Self>) -> Self {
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
    pub fn widths(&self) -> impl Iterator<Item = usize> + '_ {
        self.0.iter().map(|&(width, _)| width)
    }

    /// For each column, its width before any are cut or dropped, and whether it is cut to fit before it drops.
    pub fn iter(&self) -> impl Iterator<Item = (usize, bool)> + '_ {
        self.0.iter().copied()
    }
}
