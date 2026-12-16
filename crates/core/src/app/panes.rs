//! Where the panes are on the screen, and the first line that each pane shows: the follow rule, the one rule by which
//! the panes follow the selection, and the scrolling of view mode, which moves a pane freely until the selection
//! changes. Also the lines of the stack and the files panes, which the follow rule and view mode read.

use std::{borrow::Cow, ops::Range};

use hashbrown::HashMap;
use itertools::{Either, Itertools as _};
use jujuba_keymap::{Alignment, VerticalDirection};
use jujuba_model::{HunkId, Side};
use jujuba_outline::{Folds, Key, Level, LineKey, Node, NodeId, Part, PartId, Tree};
use jujuba_review::CommentId;
use ratatui::{
    layout::{Constraint, Layout, Position, Rect},
    widgets::Block,
};

use crate::{
    app::{App, CommentedRow, DiffScroll, DocumentKey, Pane, Selection, TargetId, document::Window, selection::Scope},
    commits::{CommitModel, Revision},
};

/// The areas of the panes on the screen, which the drawing, the mouse and the keys that scroll a pane all take from
/// here: from the left, the stack pane with the list panel under it, the files pane and the diff pane, and the
/// statusline at the bottom.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Panes {
    stack: Rect,
    list: Rect,
    files: Rect,
    diff: Rect,
    pub statusline: Rect,
}

impl Panes {
    /// The panes on a screen of `area`. The diff pane takes the width that the stack and files panes leave, and at
    /// least half of the screen's width, so that it has room to show the hunks side by side.
    pub fn new(area: Rect) -> Self {
        let [main, statusline] = Layout::vertical([Constraint::Fill(1), Constraint::Length(1)]).areas(area);

        let (stack, files) = (STACK_PANE_WIDTH.of(main.width), FILES_PANE_WIDTH.of(main.width));
        // On a narrow screen, the stack and files panes shrink in proportion to their widths.
        let room = main.width / DIFF_PANE_MIN_SHARE;
        let (stack, files) = if stack + files > room {
            let shrunk = u32::from(stack) * u32::from(room) / u32::from(stack + files);
            let stack = u16::try_from(shrunk).expect("a share of a width fits in a width");

            (stack, room - stack)
        } else {
            (stack, files)
        };
        let [column, files, diff] = Layout::horizontal([
            Constraint::Length(stack),
            Constraint::Length(files),
            Constraint::Fill(1),
        ])
        .areas(main);

        // The list panel takes a fixed share of the column, so that the stack pane keeps its height as lists change.
        let [stack, list] = Layout::vertical([
            Constraint::Fill(1),
            Constraint::Length(column.height / LIST_PANEL_HEIGHT_SHARE),
        ])
        .areas(column);

        Self {
            stack,
            list,
            files,
            diff,
            statusline,
        }
    }

    /// The area of `pane`, with its border.
    pub fn area(&self, pane: Pane) -> Rect {
        match pane {
            Pane::Stack => self.stack,
            Pane::List => self.list,
            Pane::Files => self.files,
            Pane::Diff => self.diff,
        }
    }

    /// The area of `pane` inside its border.
    pub fn body(&self, pane: Pane) -> Rect {
        Block::bordered().inner(self.area(pane))
    }

    /// The pane whose area holds `position`, if any.
    pub fn at(&self, position: Position) -> Option<Pane> {
        [Pane::Stack, Pane::List, Pane::Files, Pane::Diff]
            .into_iter()
            .find(|&pane| self.area(pane).contains(position))
    }
}

/// How wide a pane at the side of the diff pane is: a share of the screen's width, within limits.
struct SidePaneWidth {
    /// The pane takes one part in this many of the screen's width.
    screen_share: u16,

    min: u16,
    max: u16,
}

impl SidePaneWidth {
    /// The width of a pane on a screen of `screen_width` columns.
    fn of(&self, screen_width: u16) -> u16 {
        (screen_width / self.screen_share).clamp(self.min, self.max)
    }
}

const STACK_PANE_WIDTH: SidePaneWidth = SidePaneWidth {
    screen_share: 5,
    min: 28,
    max: 48,
};

const FILES_PANE_WIDTH: SidePaneWidth = SidePaneWidth {
    screen_share: 7,
    min: 24,
    max: 36,
};

/// The diff pane takes at least one part in this many of the screen's width, so the stack and files panes share the
/// rest.
const DIFF_PANE_MIN_SHARE: u16 = 2;

/// The list panel takes one part in this many of the height of the column that it shares with the stack pane.
const LIST_PANEL_HEIGHT_SHARE: u16 = 3;

/// The first line of each pane. The Diff pane counts its lines from the start of its window, with a visual sub-row
/// offset when soft wrapping is enabled.
#[derive(Clone, Copy, Debug, Default)]
pub struct Scrolls {
    stack: u32,
    list: u32,
    files: u32,
    diff: DiffScroll,

    /// Whether view mode scrolled a pane since the selection last changed, so that the panes keep their scrolls
    /// wherever the selection is.
    pub free: bool,
}

impl Scrolls {
    /// The first line that `pane` shows.
    pub fn first(&self, pane: Pane) -> u32 {
        match pane {
            Pane::Stack => self.stack,
            Pane::List => self.list,
            Pane::Files => self.files,
            Pane::Diff => self.diff.row,
        }
    }

    /// Sets the first logical line of `pane`, resetting any diff sub-row offset when `pane` is [`Pane::Diff`].
    pub fn set_first(&mut self, pane: Pane, first: u32) {
        match pane {
            Pane::Stack => self.stack = first,
            Pane::List => self.list = first,
            Pane::Files => self.files = first,
            Pane::Diff => self.diff = DiffScroll::row(first),
        }
    }

    /// The scroll position of the diff pane, including its visual sub-row offset.
    pub fn diff_scroll(&self) -> DiffScroll {
        self.diff
    }

    /// Sets the scroll position of the diff pane, including its visual sub-row offset.
    pub fn set_diff_scroll(&mut self, scroll: DiffScroll) {
        self.diff = scroll;
    }

    /// Resets the diff pane's visual sub-row offset to `0`, keeping its top logical row.
    pub fn reset_diff_sub_row(&mut self) {
        self.diff.sub_row = 0;
    }
}

/// A change of how far a pane is scrolled sideways, which the app asks the view for. How far a pane is scrolled
/// sideways is the view's own state, because nothing that the app does depends on it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SideScroll {
    /// Scroll `pane` by `columns`, to the right for a positive number, as far as its text goes.
    By { pane: Pane, columns: i16 },

    /// Show `pane` from its first column again, because it shows something else now.
    Reset(Pane),
}

/// What a pane shows of a selection, in the pane's lines.
pub struct PaneSelection {
    /// The number of lines of the pane.
    pub count: u32,

    /// The lines from the selection's first to its last.
    pub selected: Range<u32>,

    /// The lines of the selection's head.
    pub head: Range<u32>,
}

impl PaneSelection {
    /// The first line that a pane of `height` lines, which started at `first`, shows of the selection by the follow
    /// rule: it scrolls as little as it can to show the whole selection with a margin of [`SCROLLOFF`] lines around it,
    /// which shrinks on a short pane so that it never keeps the selection from fitting. A selection that doesn't fit
    /// shows its head that way, and a head that doesn't fit shows from its start, with the margin above it. The head is
    /// the row of the range's head commit in the stack pane, the row of the list's head item in the list panel, the row
    /// that holds the position in the files pane, and the rows of the position in the diff pane.
    pub fn follow(&self, first: u32, height: u32) -> u32 {
        let margin = SCROLLOFF.min(height / 4);
        let showing = |lines: &Range<u32>| {
            let room = height.checked_sub(lines.end - lines.start)?;
            let margin = margin.min(room / 2);
            let top = lines.start.saturating_sub(margin);
            let bottom = (lines.end + margin).min(self.count);

            Some(first.min(top).max(bottom.saturating_sub(height)))
        };
        let first = showing(&self.selected)
            .or_else(|| showing(&self.head))
            .unwrap_or_else(|| self.head.start.saturating_sub(margin));

        first.min(self.count.saturating_sub(height))
    }

    /// The selection, with the lines `comment` of the comment at the cursor of the open list, if the pane shows it, as
    /// its head.
    fn with_comment(self, comment: Option<Range<u32>>) -> Self {
        match comment {
            Some(comment) => Self {
                count: self.count,
                selected: self.selected.start.min(comment.start)..self.selected.end.max(comment.end),
                head: comment,
            },
            None => self,
        }
    }
}

/// The lines of the stack pane: a row per commit, then per commit of the base, with the comments on commits under the
/// row of the oldest commit of their range.
#[derive(Clone, Default)]
pub struct StackPaneLines {
    pub lines: Vec<StackLineRef>,
    commit_lines: Vec<usize>,
    comment_lines: HashMap<CommentId, usize>,
}

impl StackPaneLines {
    fn new(app: &App) -> Self {
        // A stable sort keeps the comments under one commit in the order of the comments list.
        let mut comments = app
            .stack_pane_comments()
            .sorted_by_key(|&(commit, _)| commit)
            .peekable();
        let count = app.commits().len() + app.shown_base().len();
        let mut lines = Vec::with_capacity(count + comments.len());
        let mut commit_lines = Vec::with_capacity(count);
        let mut comment_lines = HashMap::with_capacity(comments.len());
        for commit in 0..count {
            commit_lines.push(lines.len());
            lines.push(StackLineRef::Commit(commit));

            while let Some((_, id)) = comments.next_if(|&(under, _)| under == commit) {
                comment_lines.entry(id).or_insert(lines.len());
                lines.push(StackLineRef::Comment { commit, id });
            }
        }

        Self {
            lines,
            commit_lines,
            comment_lines,
        }
    }

    /// The line of the row of the commit at `commit`.
    pub fn line_of(&self, commit: usize) -> usize {
        self.commit_lines.get(commit).copied().unwrap_or(self.lines.len())
    }

    /// The commit of the row at `line`, or of the row that the comment at `line` shows under.
    pub fn commit(&self, line: usize) -> Option<usize> {
        match *self.lines.get(line)? {
            StackLineRef::Commit(commit) | StackLineRef::Comment { commit, .. } => Some(commit),
        }
    }
}

/// A line of the stack pane.
#[derive(Clone, Copy)]
pub enum StackLineRef {
    /// The row of the commit at this index of the commits, followed by those of the base.
    Commit(usize),

    /// A comment, under the row of the commit at `commit`.
    Comment { commit: usize, id: CommentId },
}

/// The lines of the files pane: the rows of the entries of the position's commit, as the folds show them, with a
/// separator between the description and the files, and the comments on folders and files under their rows.
pub struct FilesPaneLines<'a> {
    pub commit: Node<'a, HunkId>,
    pub model: &'a CommitModel,
    tree: &'a Tree<HunkId>,
    rows: Cow<'a, FileRows>,

    /// The line of the row that holds the position, or `None` while the position is on the commit or above it.
    position: Option<usize>,

    /// The lines from the first row that the files pane's part of the selection selects or reaches into to the last,
    /// or every line without that part.
    selected: Range<usize>,
}

impl<'a> FilesPaneLines<'a> {
    /// The lines of the files pane, with the lines of the position and the selection, which the app keeps from its
    /// last [`App::update_files_pane`] while what they show is the same, and else finds in time in proportion to the
    /// number of rows.
    pub fn new(app: &'a App) -> Option<Self> {
        let (commit, model) = app.shown_commit()?;
        let tree = &app.document().tree;
        let cache = &app.files_pane;
        let shows = cache.shows(commit.id(), &app.view_options().folds, app.comments.all_revision());
        let rows = match shows {
            true => Cow::Borrowed(&cache.rows),
            false => Cow::Owned(app.files_pane_lines(commit, model)),
        };

        let (row, entries) = (app.files_pane_row(), app.selected_entries());
        let (position, selected) = match &cache.ends {
            Some(ends) if shows && ends.row == row.id() && ends.entries.as_ref() == entries => {
                (ends.position, ends.selected.clone())
            }
            _ => rows.ends(tree, commit.index_in_parent(), &app.view_options().folds, row, entries),
        };

        Some(Self {
            commit,
            model,
            tree,
            rows,
            position,
            selected,
        })
    }

    pub fn count(&self) -> usize {
        self.rows.lines.len()
    }

    /// The line of the row that holds the position, or `None` while the position is on the commit or above it.
    pub fn position(&self) -> Option<usize> {
        self.position
    }

    /// The line at `index`.
    pub fn line(&self, index: usize) -> FilesLineRef {
        self.rows.lines[index]
    }

    /// The row that `line` shows, or that the comment at `line` shows under, or `None` for the separator.
    pub fn row(&self, line: usize) -> Option<Part<'a, HunkId>> {
        let mut line = *self.rows.lines.get(line)?;

        if let FilesLineRef::Comment { owner, .. } = line {
            line = self.rows.lines[owner];
        }

        let FilesLineRef::Row(row) = line else { return None };

        self.tree.part(row)
    }
}

/// A line of the files pane.
#[derive(Clone, Copy)]
pub enum FilesLineRef {
    /// A row: an entry, or a folder.
    Row(PartId),

    /// The line between the description and the files, which no movement selects.
    Separator,

    /// A comment, under the row that it is on.
    Comment { owner: usize, id: TargetId },
}

/// The lines of the stack pane as the app built them last, which it builds again only when what they show changes: the
/// stack, or the comments or their order.
#[derive(Default)]
pub struct StackPaneCache {
    /// What the lines show, as [`App::stack_pane_shows`] takes it, or `None` before the first build.
    shows: Option<StackPaneShows>,
    lines: StackPaneLines,
}

/// The number of the stack, unless there is none, and the revisions of the comments and of their order.
type StackPaneShows = (Option<u64>, Revision, Revision);

/// The lines of the files pane as the app built them last, which it builds again only when what they show changes:
/// the commit, whose node changes with the tree, the folds, or the comments.
#[derive(Default)]
pub struct FilesPaneCache {
    commit: Option<NodeId>,
    folds: Folds,
    comments: Option<Revision>,
    rows: FileRows,

    /// The lines of the position and the selection among the lines, which the app finds again only when the lines, the
    /// position or the selection change.
    ends: Option<FilesPaneEnds>,
}

/// The lines of the position and the selection among the lines of the files pane, and the row of the position and the
/// selected entries that they were found for.
struct FilesPaneEnds {
    row: PartId,
    entries: Option<jujuba_outline::Selection>,
    position: Option<usize>,
    selected: Range<usize>,
}

#[derive(Clone, Default)]
struct FileRows {
    lines: Vec<FilesLineRef>,
    folder_lines: HashMap<PartId, usize>,
    comment_lines: HashMap<CommentId, usize>,

    /// Entry indices of the rows for visible entries and closed folders. The ranges cover the commit's entries
    /// without overlapping. Open folders have separate rows of their own, before the rows that they hold.
    leaves: Vec<(Range<u32>, usize)>,
}

impl FileRows {
    /// The line of the position and the range spanning the first through the last selected row.
    fn ends(
        &self,
        tree: &Tree<HunkId>,
        commit_index: usize,
        folds: &Folds,
        row: Part<'_, HunkId>,
        entries: Option<&jujuba_outline::Selection>,
    ) -> (Option<usize>, Range<usize>) {
        let entry_order = |node: Node<'_, HunkId>| {
            let parent = node.parent().expect("an entry belongs to a commit");

            (parent.index_in_parent(), node.index_in_parent() as u32)
        };
        let position = match row {
            Part::Folder(_) => self.folder_lines.get(&row.id()).copied(),
            Part::Node(node) if node.level() == Level::Entry => {
                let (parent, entry) = entry_order(node);

                (parent == commit_index)
                    .then(|| self.leaves.binary_search_by_key(&entry, |(range, _)| range.start).ok())
                    .flatten()
                    .map(|index| self.leaves[index].1)
            }
            Part::Node(_) => None,
        };
        let Some(entries) = entries else {
            let last = self.leaves.last().map_or(0, |(_, line)| *line);
            return (position, 0..last + 1);
        };

        let mut first = None;
        let mut last = None;
        for [start, end] in entries.runs_at(tree, Level::Entry) {
            let (start, end) = (entry_order(start), entry_order(end));
            let from = self
                .leaves
                .partition_point(|(range, _)| (commit_index, range.start) < start);
            let to = self
                .leaves
                .partition_point(|(range, _)| (commit_index, range.end - 1) <= end);
            let Some([(_, start_line), more @ ..]) = self.leaves.get(from..to) else {
                continue;
            };

            let leaf_part = |line| match self.lines[line] {
                FilesLineRef::Row(row) => tree.part(row).expect("a leaf row belongs to the files pane's tree"),
                _ => unreachable!("each leaf is a row"),
            };
            let start_part = leaf_part(*start_line);
            // A closed folder at the start of a range can be unselected even when all of its entries are selected.
            // Every further leaf in the run starts after the first selected entry.
            let start_line = match start_part {
                Part::Folder(folder) if !entries.selects_folder(folder) => {
                    let Some((_, start_line)) = more.first() else {
                        continue;
                    };
                    *start_line
                }
                _ => *start_line,
            };
            first.get_or_insert_with(|| {
                std::iter::successors(folds.parent_row(leaf_part(start_line)), |folder| folder.parent())
                    .filter(|&folder| entries.selects_folder(folder))
                    .last()
                    .map_or(start_line, |folder| self.folder_lines[&Part::Folder(folder).id()])
            });
            last = Some(more.last().map_or(start_line, |(_, line)| *line));
        }

        let fallback = position.unwrap_or(0);

        (position, first.unwrap_or(fallback)..last.unwrap_or(fallback) + 1)
    }
}

impl FilesPaneCache {
    fn shows(&self, commit: NodeId, folds: &Folds, comments: Revision) -> bool {
        self.commit == Some(commit) && self.folds == *folds && self.comments == Some(comments)
    }
}

impl App {
    /// The commit whose entries are listed, with its model: the commit of the position in the document that the files
    /// and diff panes show, or the document's first commit while the position is above the commits.
    pub fn shown_commit(&self) -> Option<(Node<'_, HunkId>, &CommitModel)> {
        let document = self.document();
        let commit = self
            .position()
            .node()
            .ancestor(Level::Commit)
            .or_else(|| document.tree.nodes(Level::Commit).next())?;

        Some((commit, document.commits.get(commit.index_in_parent())?))
    }

    /// The lines of the stack pane, which the app keeps from its last [`App::update_stack_pane`] while what they show
    /// is the same, and else builds in time in proportion to the number of commits.
    pub fn stack_pane_lines(&self) -> Cow<'_, StackPaneLines> {
        match self.stack_pane.shows == Some(self.stack_pane_shows()) {
            true => Cow::Borrowed(&self.stack_pane.lines),
            false => Cow::Owned(StackPaneLines::new(self)),
        }
    }

    /// Builds the lines of the stack pane again if what they show changed since it last built them.
    pub fn update_stack_pane(&mut self) {
        let shows = self.stack_pane_shows();

        if self.stack_pane.shows != Some(shows) {
            self.stack_pane = StackPaneCache {
                shows: Some(shows),
                lines: StackPaneLines::new(self),
            };
        }
    }

    /// What the lines of the stack pane show: the stack, and the comments on its commits in the order of the comments
    /// list.
    fn stack_pane_shows(&self) -> StackPaneShows {
        (
            self.stack.as_ref().map(|stack| stack.generation),
            self.comments.all_revision(),
            self.comments.order_revision(),
        )
    }

    /// Builds the lines of the files pane again if what they show changed since it last built them, and finds the
    /// lines of the position and the selection again if they or the lines changed.
    pub fn update_files_pane(&mut self) {
        let Some((commit, model)) = self.shown_commit() else {
            return;
        };
        let commit_index = commit.index_in_parent();
        let (folds, comments) = (&self.view_options.folds, self.comments.all_revision());

        if !self.files_pane.shows(commit.id(), folds, comments) {
            self.files_pane = FilesPaneCache {
                commit: Some(commit.id()),
                folds: folds.clone(),
                comments: Some(comments),
                rows: self.files_pane_lines(commit, model),
                ends: None,
            };
        }

        let (row, entries) = (self.files_pane_row(), self.selected_entries());
        let ends = &self.files_pane.ends;
        if ends
            .as_ref()
            .is_some_and(|ends| ends.row == row.id() && ends.entries.as_ref() == entries)
        {
            return;
        }

        let (position, selected) = self
            .files_pane
            .rows
            .ends(&self.document().tree, commit_index, folds, row, entries);
        self.files_pane.ends = Some(FilesPaneEnds {
            row: row.id(),
            entries: entries.cloned(),
            position,
            selected,
        });
    }

    /// The row of the files pane that holds the position: the row of the position's entry for a position below the
    /// entries, the row of the outermost closed folder that hides the position, or else the position's own row.
    fn files_pane_row(&self) -> Part<'_, HunkId> {
        let position = self.position();
        let row = match position.node().ancestor(Level::Entry) {
            Some(entry) if position.level() > Level::Entry => Part::Node(entry),
            _ => position,
        };

        let folds = &self.view_options().folds;

        folds.closed_around(row).last().map_or(row, Part::Folder)
    }

    /// The pane that view mode scrolls: the list panel while a list is open, and else the pane whose part of the
    /// selection the keys move.
    pub fn scrolled_pane(&self) -> Pane {
        match self.list() {
            Some(_) => Pane::List,
            None => self.focus_pane(),
        }
    }

    /// The lines of `pane`'s body, counted from its top, that show the pane's part of the selection, within the
    /// `height` lines that the body shows, or `None` when the pane shows none of it.
    pub fn selected_lines(&self, pane: Pane, height: u32) -> Option<Range<u32>> {
        let selected = self.pane_selection(pane)?.selected;

        if pane == Pane::Diff {
            let heights = self.diff_row_heights();

            return Some(self.scrolls.diff_scroll().visual_range_of(
                selected,
                heights.window().len(),
                height,
                |index| heights.height(index),
            ));
        }

        let first = self.scrolls.first(pane);
        let shown = |line: u32| line.clamp(first, first + height) - first;

        Some(shown(selected.start)..shown(selected.end))
    }

    /// What the diff pane shows of `selection` in `window`, the rows that it shows of `scope`'s document: the rows of
    /// the selection's deepest found part, from its anchor to its head, also while the keys move a part above it.
    /// Without such a part, it is the whole window. The comment at the cursor of the comments list counts as the head.
    pub fn diff_selection(&self, selection: &Selection, scope: Scope<'_>, window: &Window) -> PaneSelection {
        let (tree, layout) = (&scope.document.tree, &scope.document.layout);
        let rows_of = |part: Part<'_, HunkId>| match part {
            Part::Node(node) => layout.rows_of(node),
            Part::Folder(folder) => {
                let last = folder.entries().next_back().unwrap_or(folder.first());

                layout.rows_of(folder.first()).start..layout.rows_of(last).end
            }
        };
        let in_window = |rows: Range<u32>| window.index(rows.start)..window.index(rows.end);
        let count = window.len();
        let (selected, head) = match selection.deepest().filter(|nodes| nodes.is_in(tree)) {
            Some(nodes) => {
                let (anchor, head) = (rows_of(nodes.anchor_part(tree)), rows_of(nodes.head_part(tree)));

                (
                    in_window(anchor.start.min(head.start)..anchor.end.max(head.end)),
                    in_window(head),
                )
            }
            _ => (0..count, 0..count),
        };

        let comment = self
            .listed_comment()
            .and_then(|id| self.comments.first_target(id))
            .and_then(|id| scope.document.comment_rows(id))
            .map(in_window);

        PaneSelection { count, selected, head }.with_comment(comment)
    }

    /// Scrolls each pane by the follow rule, [`PaneSelection::follow`], unless view mode scrolled the panes since the
    /// selection last changed: then each keeps its scroll, as far as its lines go. Each pane follows its own part of
    /// the selection and the position, and none reads which pane has the focus, so moving the focus scrolls no pane.
    pub fn place_panes(&mut self) {
        self.update_stack_pane();
        self.update_files_pane();
        let panes = self.panes();

        for pane in [Pane::Stack, Pane::List, Pane::Files, Pane::Diff] {
            let height = u32::from(panes.body(pane).height);
            if height == 0 {
                continue;
            }
            let Some(selection) = self.pane_selection(pane) else {
                continue;
            };

            if pane == Pane::Diff {
                let heights = self.diff_row_heights();
                let next = match self.scrolls.free {
                    true => self
                        .scrolls
                        .diff_scroll()
                        .clamp(selection.count, height, |index| heights.height(index)),
                    false => self.scrolls.diff_scroll().follow(
                        selection.selected,
                        selection.head,
                        selection.count,
                        height,
                        SCROLLOFF,
                        |index| heights.height(index),
                    ),
                };
                self.scrolls.set_diff_scroll(next);
                continue;
            }

            let first = self.scrolls.first(pane);
            let next = match self.scrolls.free {
                true => first.min(selection.count.saturating_sub(height)),
                false => selection.follow(first, height),
            };
            self.scrolls.set_first(pane, next);
        }
    }

    /// Scrolls the pane with the focus so that the selection's head shows where `alignment` says, as far as the pane's
    /// lines go, and leaves the scroll free.
    pub fn align(&mut self, alignment: Alignment) {
        let pane = self.scrolled_pane();
        let height = u32::from(self.panes().body(pane).height);
        let Some(PaneSelection { count, head, .. }) = self.pane_selection(pane) else {
            return;
        };

        if pane == Pane::Diff {
            let heights = self.diff_row_heights();
            let next = DiffScroll::align(alignment, head, count, height, |index| heights.height(index));
            self.scrolls.set_diff_scroll(next);
            self.scrolls.free = true;
            return;
        }

        let first = match alignment {
            Alignment::Top => head.start,
            Alignment::Middle => (head.start + head.end).div_ceil(2).saturating_sub(height.div_ceil(2)),
            Alignment::Bottom => head.end.saturating_sub(height),
        };
        self.scrolls.set_first(pane, first.min(count.saturating_sub(height)));
        self.scrolls.free = true;
    }

    /// Scrolls the pane with the focus by `lines`, down for a positive number, as far as its lines go, without moving
    /// the selection, which may leave the view.
    pub fn scroll(&mut self, lines: i32) {
        let pane = self.scrolled_pane();
        let height = u32::from(self.panes().body(pane).height);
        let Some(PaneSelection { count, .. }) = self.pane_selection(pane) else {
            return;
        };

        if pane == Pane::Diff {
            let heights = self.diff_row_heights();
            let next = self
                .scrolls
                .diff_scroll()
                .scroll_by(lines, count, height, |index| heights.height(index));
            self.scrolls.set_diff_scroll(next);
            self.scrolls.free = true;
            return;
        }

        let next = self
            .scrolls
            .first(pane)
            .saturating_add_signed(lines)
            .min(count.saturating_sub(height));
        self.scrolls.set_first(pane, next);
        self.scrolls.free = true;
    }

    /// Scrolls the pane with the focus by half its height and moves the selection's head by as many
    /// lines, so that it stays on its screen line: to what the pane shows there after the scroll, as a click there
    /// finds it, at the selection's level. Where the pane can't scroll as far, the head still moves, as far as the
    /// pane's first or last line. In extend mode, the move extends the selection, or the open list's cursor.
    pub fn move_half_page(&mut self, direction: VerticalDirection) {
        let pane = self.scrolled_pane();
        let body = self.panes().body(pane);
        let lines = direction.row_offset((body.height / 2).max(1));
        let head = self
            .pane_selection(pane)
            .map(|selection| (selection.head.start, selection.count));

        let diff_target = if pane == Pane::Diff {
            head.map(|(head_start, count)| {
                let heights = self.diff_row_heights();
                let before = self.scrolls.diff_scroll();
                let start = if before.row == head_start {
                    before
                } else {
                    DiffScroll::row(head_start)
                };
                let moved = if lines >= 0 {
                    start.advance(lines.unsigned_abs(), count, |index| heights.height(index))
                } else {
                    start.retreat(lines.unsigned_abs(), |index| heights.height(index))
                };

                if moved.row >= count {
                    DiffScroll::last_visual_row(count, |index| heights.height(index))
                } else {
                    moved
                }
            })
        } else {
            None
        };

        self.scroll(lines);
        let Some((head, count)) = head else {
            return;
        };

        let row = if let Some(target) = diff_target {
            let heights = self.diff_row_heights();
            let offset = self
                .scrolls
                .diff_scroll()
                .visual_offset_of(target, count, u32::from(body.height), |index| heights.height(index));

            let Some(row) = offset.and_then(|row| u16::try_from(row).ok()) else {
                return;
            };

            row
        } else {
            let line = head.saturating_add_signed(lines).min(count.saturating_sub(1));
            let Some(row) = line
                .checked_sub(self.scrolls.first(pane))
                .and_then(|row| u16::try_from(row).ok())
                .filter(|&row| row < body.height)
            else {
                return;
            };

            row
        };

        // Side by side, a line of the new side shows on the right half of its row.
        let on_new_side = self
            .scope(&self.selection)
            .and_then(|scope| self.selection.head_in(scope).node().ancestor(Level::Line))
            .is_some_and(|line| matches!(line.key(), Key::Line(LineKey { side: Side::New, .. })));
        let x = if on_new_side { body.x + body.width / 2 } else { body.x };
        // The move skips a row without an item, such as the files pane's separator, for the next row in its direction.
        let mut rows = match direction {
            VerticalDirection::Down => Either::Left(row..body.height),
            VerticalDirection::Up => Either::Right((0..=row).rev()),
        }
        .map(|row| Position::new(x, body.y + row));
        let extending = self.is_extending();

        match pane {
            Pane::List => {
                if let Some(index) = rows.find_map(|position| self.list_panel_item_at(position)) {
                    self.go_to_in_list(index);
                }
            }
            _ => {
                if let Some(shown) = rows.find_map(|position| self.node_or_folder_at(position)) {
                    self.go_to_part(shown, extending);
                }
            }
        }
    }

    /// The areas of the panes on the screen of the last frame.
    pub fn panes(&self) -> Panes {
        debug_assert_eq!(
            self.panes,
            Panes::new(self.area()),
            "the areas are laid out again whenever the screen's size changes"
        );

        self.panes
    }

    /// Lays out the areas of the panes again, after the screen's size changed, so that reading them costs nothing.
    pub fn lay_out_panes(&mut self) {
        self.panes = Panes::new(self.area());
    }

    /// The current scroll positions.
    pub fn scrolls(&self) -> Scrolls {
        self.scrolls
    }

    /// The lines of the files pane for `commit`, whose model is `model`, which takes time in proportion to the number
    /// of its rows.
    fn files_pane_lines(&self, commit: Node<'_, HunkId>, model: &CommitModel) -> FileRows {
        let first_file = model.first_file_entry();
        // The stack's document has its commits at their indices in the stack.
        let first = (*self.document_key() == DocumentKey::Stack).then(|| commit.index_in_parent());
        let mut comments = self.files_pane_comments(model, first).into_group_map();
        let mut rows = FileRows::default();
        // The separator comes before the first row of the files, after the description's row, if there are both.
        let mut is_separated = first_file == 0;
        let folds = &self.view_options().folds;

        for row in folds.rows(commit) {
            let is_file = match row {
                Part::Node(entry) => entry.index_in_parent() >= first_file,
                Part::Folder(_) => true,
            };
            if is_file && !is_separated {
                rows.lines.push(FilesLineRef::Separator);
                is_separated = true;
            }

            let index = rows.lines.len();
            rows.lines.push(FilesLineRef::Row(row.id()));

            match row {
                Part::Node(entry) => {
                    let start = entry.index_in_parent() as u32;
                    rows.leaves.push((start..start + 1, index));
                }
                Part::Folder(folder) => {
                    rows.folder_lines.insert(row.id(), index);

                    if folds.is_closed(folder.key()) {
                        let start = folder.first().index_in_parent() as u32;
                        rows.leaves.push((start..start + folder.entries().len() as u32, index));
                    }
                }
            }

            let commented = match row {
                Part::Node(entry) => entry.index_in_parent().checked_sub(first_file).map(CommentedRow::File),
                Part::Folder(folder) => Some(CommentedRow::Folder(folder.key())),
            };
            if let Some(ids) = commented.and_then(|commented| comments.remove(&commented)) {
                for target in ids {
                    let id = target.comment;
                    rows.comment_lines.entry(id).or_insert(rows.lines.len());
                    rows.lines.push(FilesLineRef::Comment {
                        owner: index,
                        id: target,
                    });
                }
            }
        }

        rows
    }

    /// What `pane` shows of the selection, or `None` when it shows none of it.
    fn pane_selection(&self, pane: Pane) -> Option<PaneSelection> {
        let line = |index: usize| (index as u32)..index as u32 + 1;

        match pane {
            Pane::Stack => {
                let indices = self.indices_of(&self.selection)?;
                let lines = self.stack_pane_lines();
                let selection = PaneSelection {
                    count: lines.lines.len() as u32,
                    selected: (lines.line_of(*indices.start()) as u32)..lines.line_of(*indices.end()) as u32 + 1,
                    head: line(lines.line_of(self.head_commit()?)),
                };
                let comment = self
                    .listed_comment()
                    .and_then(|id| lines.comment_lines.get(&id).copied());

                Some(selection.with_comment(comment.map(line)))
            }
            Pane::List => {
                let list = self.panel_list();
                let head = list.head?;
                let selected = list.selected.unwrap_or(head..head + 1);

                Some(PaneSelection {
                    count: list.items.len() as u32,
                    selected: (selected.start as u32)..selected.end as u32,
                    head: line(head),
                })
            }
            Pane::Files => {
                let lines = FilesPaneLines::new(self)?;
                let selection = PaneSelection {
                    count: lines.count() as u32,
                    selected: (lines.selected.start as u32)..lines.selected.end as u32,
                    head: line(lines.position.unwrap_or(0)),
                };
                let comment = self
                    .listed_comment()
                    .and_then(|id| lines.rows.comment_lines.get(&id).copied());

                Some(selection.with_comment(comment.map(line)))
            }
            Pane::Diff => {
                let scope = self.scope(&self.selection)?;

                Some(self.diff_selection(&self.selection, scope, &self.window(&self.selection, scope)))
            }
        }
    }

    /// The comment at the cursor of the open list, which the panes show as the head of the selection.
    fn listed_comment(&self) -> Option<CommentId> {
        self.list()?.head()?.comment()
    }
}

/// The rows of context that a pane shows above and below the selection, where they fit, as neovim's `scrolloff`.
const SCROLLOFF: u32 = 3;
