//! The list panel: the open list, or else the last list that was open, with a row per item in the list's order, in
//! columns that say where the item is and what it is.

use std::{borrow::Cow, ops::Range};

use diff::RowKind;
use itertools::Itertools as _;
use keymap::ListKind;
use model::{ChangeId, RepoPath, Side};
use repo::EvolutionEntry;
use review::{Comment, CommentTarget};
use unicode_width::UnicodeWidthStr as _;

use crate::{
    app::{
        App, EvolutionPlace, ListItem, ListItems, Pane, PanelList, ReviewTarget, SearchMatch, SearchQuery, Source,
        models::{ChangeLabel, PaneFrame, PaneModel, Piece},
        origin_label,
        text::age_text,
    },
    commits::{CommitModel, Entry},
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
    /// The text of every cell in this row, joined by spaces.
    #[cfg(test)]
    pub(crate) fn plain_text(&self) -> String {
        self.cells
            .iter()
            .map(|cell| cell.text.iter().map(|piece| piece.text.as_ref()).join(""))
            .join(" ")
    }

    /// The item at `index` and its row, with empty cells for an item that is gone.
    pub(crate) fn at(app: &App, items: ListItems<'_>, index: usize) -> Option<(ListItem, Self)> {
        let item = items.get(index)?;
        let row = Self::of(app, &item, index);

        Some((item, row))
    }

    fn of(app: &App, item: &ListItem, index: usize) -> Self {
        let cells = match item {
            ListItem::Comment(id) => app
                .comments()
                .get(*id)
                .map_or_else(Vec::new, |comment| Self::comment_cells(app, comment)),
            ListItem::Unreviewed { commit, target } => Self::unreviewed(app, *commit, target).cells,
            ListItem::Match(found) => Self::match_cells(app, found),
            ListItem::Evolution { change, entry } => app
                .evolutions
                .get(change)
                .and_then(|evolution| {
                    let entries = evolution.entries.as_deref()?;
                    // Search results can still refer to an entry after its position changed.
                    let index = if entries.get(index).is_some_and(|listed| listed.id() == entry) {
                        index
                    } else {
                        evolution.entry(entry)?.0
                    };
                    Some(Self::evolution_cells(app, change, entries, index))
                })
                .unwrap_or_default(),
        };

        Self { cells }
    }

    pub(crate) fn unreviewed(app: &App, commit: usize, target: &ReviewTarget) -> Self {
        let model = app.commits().get(commit);

        match target {
            ReviewTarget::Description(change) => Self::description(change, model),
            ReviewTarget::Hunk(hunk) => Self::hunk(&hunk.change, model, &hunk.path),
        }
    }

    /// The cells of the entry at `index` of `entries`, the evolution of the commit of `change`: its version, with a
    /// mark on the reviewed one, its age and its origin.
    fn evolution_cells(app: &App, change: &ChangeId, entries: &[EvolutionEntry], index: usize) -> Vec<ListCell> {
        let entry = &entries[index];
        let (number, mark) = match app.evolution_place(change, Some(entries), Some(index)) {
            EvolutionPlace::Version { number, reviewed, .. } => (number.to_string(), if reviewed { " ✓" } else { "" }),
            _ => (String::new(), ""),
        };

        let age = entry.timestamp.as_ref().map_or_else(String::new, |timestamp| {
            age_text(timestamp.timestamp(), app.now().timestamp)
        });

        vec![
            ListCell::new([(number.into(), ListPart::Text), (mark.into(), ListPart::Reviewed)]),
            ListCell::new([(age.into(), ListPart::Secondary)]),
            ListCell::new([(origin_label(entry).to_owned().into(), ListPart::Text)]).cutting(),
        ]
    }

    /// The cells of a comment: its commits, its status, its place, and its first line. A range of several commits
    /// shows as the change IDs of its ends, such as `lwrp..ypyp`.
    fn comment_cells(app: &App, comment: &Comment) -> Vec<ListCell> {
        let commits = &comment.commits;
        let place: Cow<'static, str> = if comment.targets.len() > 1 {
            format!("{} locations", comment.targets.len()).into()
        } else {
            match comment.targets.first() {
                CommentTarget::Commits if commits.is_one() => "commit".into(),
                CommentTarget::Commits => "commits".into(),
                CommentTarget::Description { .. } if commits.is_one() => "description".into(),
                CommentTarget::Description { change, .. } => format!(
                    "description of {}",
                    ChangeLabel {
                        id: change,
                        prefix_len: 0
                    }
                    .shown()
                    .1
                )
                .into(),
                CommentTarget::Directory(key) => format!("{key}/").into(),
                CommentTarget::File { path, .. } => path.file_name().to_owned().into(),
                CommentTarget::Text { path, side, anchor, .. } => {
                    let sign = if *side == Side::Old { "-" } else { "" };

                    format!("{}:{sign}{}", path.file_name(), anchor.range().start.line).into()
                }
            }
        };
        let state = if comment.yanked { "yanked" } else { "open" };
        let outdated = app.comment_outdated_count(comment.id);
        let (state, state_part) = match (outdated, comment.targets.len()) {
            (0, _) => (
                Cow::Borrowed(state),
                if comment.yanked {
                    ListPart::Secondary
                } else {
                    ListPart::Open
                },
            ),
            (_, 1) => (format!("{state} · outdated").into(), ListPart::Outdated),
            (outdated, targets) => (
                format!("{state} · {outdated} of {targets} outdated").into(),
                ListPart::Outdated,
            ),
        };

        let first_line = comment.body.as_ref().lines().next().unwrap_or_default();
        let commits = match commits.is_one() {
            true => ListCell::commit(commits.newest(), app.commit_model(commits.newest())),
            false => ListCell::range(app, commits.oldest(), commits.newest()),
        };

        let place_part = match comment.targets.first() {
            CommentTarget::Directory(_) => ListPart::Directory,
            _ => ListPart::Secondary,
        };

        vec![
            commits,
            ListCell::new([(state, state_part)]),
            ListCell::new([(place, place_part)]).cutting(),
            ListCell::new([(first_line.to_owned().into(), ListPart::Text)]).cutting(),
        ]
    }

    /// The cells of a match of the search: its commit, its place, and the text that it was found in with the matched
    /// characters highlighted, or the row of the list's item that it was found in.
    fn match_cells(app: &App, found: &SearchMatch) -> Vec<ListCell> {
        let Some(source) = app.match_source(found) else {
            return Vec::new();
        };

        let document = app.search_document();
        // A match names its commit by its index, and the matches before a reload stay until the new ones arrive, so
        // the document may have no commit at the index.
        let model = |commit: u32| document.and_then(|document| document.commits.get(commit as usize));
        let commit = |commit: u32| {
            model(commit).map_or_else(
                || ListCell::new([]),
                |model| match model.changes() {
                    [newest, .., oldest] => ListCell::range(app, oldest, newest),
                    _ => ListCell::commit(&model.change, app.commit_model(&model.change)),
                },
            )
        };
        let line = |text: &str, line: u32| text.lines().nth(line as usize).unwrap_or_default().to_owned();
        let (commit, place, text): (_, Cow<'static, str>, _) = match source {
            Source::Item { item, index, .. } => return Self::of(app, item, *index).highlighted(&found.ranges).cells,
            Source::Description { entry, text } => (commit(entry.commit), "description".into(), line(text, found.line)),
            Source::Path { entry, path } => (commit(entry.commit), "path".into(), path.to_string()),
            Source::Folder { commit: index, .. } => (
                commit(*index),
                "folder".into(),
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
                let name = file.map_or("", |file| file.path.file_name());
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
                (commit(entry.commit), place.into(), text)
            }
        };

        // The text shows without its leading whitespace.
        let indent = text.len() - text.trim_start().len();
        let shown = ListCell::new([(text[indent..].to_owned().into(), ListPart::Text)]).cutting();
        let ranges = found
            .ranges
            .iter()
            .map(|range| range.start.saturating_sub(indent as u32)..range.end.saturating_sub(indent as u32))
            .collect_vec();
        let shown = Self { cells: vec![shown] }
            .highlighted(&ranges)
            .cells
            .pop()
            .expect("a cell stays a cell");

        vec![commit, ListCell::new([(place, ListPart::Secondary)]), shown]
    }

    /// The row that the unreviewed list has for the description of the commit of `change`, whose model is
    /// `model` while the stack has it.
    pub(crate) fn description(change: &ChangeId, model: Option<&CommitModel>) -> Self {
        Self {
            cells: vec![
                ListCell::commit(change, model),
                ListCell::new([("description".into(), ListPart::Text)]).cutting(),
            ],
        }
    }

    /// The row that the unreviewed list has for a hunk of the file at `path` of the commit of `change`, whose
    /// model is `model` while the stack has it: its commit, and the file and its directory.
    pub(crate) fn hunk(change: &ChangeId, model: Option<&CommitModel>, path: &RepoPath) -> Self {
        // The file's name comes first, so that a narrow panel cuts its directory rather than its name.
        let directory = path.as_ref().rsplit_once('/').map_or("", |(directory, _)| directory);
        let directory = (!directory.is_empty()).then(|| (format!("  {directory}").into(), ListPart::Secondary));
        let name = (path.file_name().to_owned().into(), ListPart::Text);

        Self {
            cells: vec![
                ListCell::commit(change, model),
                ListCell::new([name].into_iter().chain(directory)).cutting(),
            ],
        }
    }

    /// The text of the row: that of its cells, two spaces apart, as the panel draws them where they fit. A search of the
    /// list looks through it.
    pub fn text(&self) -> String {
        self.cells
            .iter()
            .map(|cell| cell.text.iter().map(|piece| &piece.text).format(""))
            .join("  ")
    }

    /// The row, with the bytes of `matches` in its [`text`](Self::text) as matched.
    fn highlighted(self, matches: &[Range<u32>]) -> Self {
        let mut offset = 0;
        let cells = self
            .cells
            .into_iter()
            .map(|mut cell| {
                let mut pieces = Vec::new();
                for Piece { text, kind } in cell.text {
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

                        pieces.push(Piece::new(text[start..from].to_owned(), kind));
                        pieces.push(Piece::new(text[from..to].to_owned(), matched));
                        start = to;
                    }

                    pieces.push(Piece::new(text[start..].to_owned(), kind));
                    offset += text.len();
                }

                pieces.retain(|piece| !piece.text.is_empty());
                cell.text = pieces;
                // The two spaces before the next cell.
                offset += 2;

                cell
            })
            .collect();

        Self { cells }
    }
}

impl<'a> ListPanel<'a> {
    /// The columns of the panel, measured over all items of its list, so that they keep their widths while the list
    /// scrolls.
    pub fn columns(&self) -> &'a Columns {
        self.app.list_panel_columns()
    }
}

impl<'a> PaneModel for ListPanel<'a> {
    type Header = ListHeader<'a>;
    type Line = ListLine;

    fn header(&self) -> ListHeader<'a> {
        let evolution = match self.list.items {
            ListItems::Evolution { change, entries } => Some((
                change
                    .and_then(|change| self.app.commit_model(change))
                    .map(|model| ChangeLabel {
                        id: &model.change,
                        prefix_len: model.details.change_id_prefix_len,
                    }),
                change.map_or(EvolutionPlace::Unlisted, |change| {
                    self.app.evolution_place(change, entries, self.list.head)
                }),
            )),
            ListItems::Comments(_) | ListItems::Unreviewed(_) | ListItems::Search(_) => None,
        };

        let is_search = self.list.kind == ListKind::Search;

        ListHeader {
            kind: self.list.kind,
            head: self.list.head,
            len: self.list.items.len(),
            is_open: self.list.selected.is_some(),
            query: self.app.search_query().filter(|_| is_search),
            search_place: self.app.search_place(self.list.head).filter(|_| is_search),
            evolution,
        }
    }

    fn len(&self) -> usize {
        self.list.items.len()
    }

    fn line(&self, index: usize) -> Option<ListLine> {
        let (item, row) = ListRow::at(self.app, self.list.items, index)?;
        // While the search prompt looks through the list, its rows show the matches.
        let row = match self.app.row_matches(index, &row.text()) {
            [] => row,
            matches => row.highlighted(matches),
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

    /// In the evolution list, the commit whose evolution it lists, while the stack has it, and the place of the head
    /// in the evolution.
    pub evolution: Option<(Option<ChangeLabel<'a>>, EvolutionPlace)>,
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

    /// The number of columns that the cell's text takes.
    pub fn width(&self) -> usize {
        self.text.iter().map(|piece| piece.text.width()).sum()
    }

    /// The cell of the short change ID of the commit of `change`, with the prefix that names it while the stack has the
    /// commit as `model`.
    fn commit(change: &ChangeId, model: Option<&CommitModel>) -> Self {
        let (prefix, rest) = ChangeLabel {
            id: change,
            prefix_len: model.map_or(0, |model| model.details.change_id_prefix_len),
        }
        .shown();

        Self::new([
            (prefix.to_owned().into(), ListPart::ChangePrefix),
            (rest.to_owned().into(), ListPart::ChangeRest),
        ])
    }

    /// The cell of the short change IDs of the ends of a range of several commits, such as `lwrp..ypyp`.
    fn range(app: &App, oldest: &ChangeId, newest: &ChangeId) -> Self {
        let mut range = ListCell::commit(oldest, app.commit_model(oldest));
        range
            .text
            .extend(ListCell::new([("..".into(), ListPart::Secondary)]).text);
        range
            .text
            .extend(ListCell::commit(newest, app.commit_model(newest)).text);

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

    /// The mark of the version that the user reviewed.
    Reviewed,

    /// The state of a comment that isn't yanked yet.
    Open,

    /// The state of a yanked comment whose lines changed since.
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
