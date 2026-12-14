//! Which comment `cc` edits, which `cd` deletes and which `cy` yanks. Each comment is on one level of the review tree,
//! the one that it was written at: commits, entries, hunks, lines or tokens. A comment on a folder is at the level of
//! entries, because the files pane shows folders and entries as rows of one level, and `h` and `l` don't move between a
//! folder and its entries. `cc` edits the comment at the selection's level that holds all of the selection.
//!
//! An entry without text to comment on, which is an empty description or a file whose diff shows no text, such as a
//! binary file, only has comments on it as a whole, on the commit or on the file, which `cc` writes at any level inside
//! it. So that comment is at the selection's level, in the files pane and in the diff pane.
//!
//! The comments of the selection are those among the levels that the pane with the focus shows: the stack pane shows
//! commits, the files pane entries, and the diff pane hunks, lines and tokens. They are the comments at the selection's
//! level and the levels below it that touch the selection, and the comments at the levels above it that hold all of the
//! selection. In the files pane, a comment touches the selection when it is on a selected file or on the selected
//! folder, so on a folder, the folder's comment is one of them and those on the files under it aren't.
//!
//! `cy` yanks all the comments of the selection. `cd` deletes one of them per press: one at the selection's level, or
//! else one at the nearest level below, or else one at the nearest level above. Within a level, it takes the first in
//! the order of the comments list. So repeated presses of `cd` delete the comments that `cy` yanks.

use std::{cmp::Reverse, collections::HashMap, iter, ops::RangeInclusive};

use itertools::Itertools as _;
use keymap::Action;
use model::{HunkId, RepoPath};
use outline::{Level, Node, Part};
use review::{Comment, CommentId, CommentTarget, TextLevel};

use crate::{
    app::{
        App, Depth, Document, Selection, TargetId,
        comments::{CommentPlace, CommentedRow, last_token},
        layout::Under,
    },
    commits::{CommitModel, Revision},
};

/// The selection, as `cc`, `cd` and `cy` look at the comments around it.
struct Here<'a> {
    app: &'a App,

    /// The level of the selection.
    level: Level,

    /// The levels that the pane with the focus shows.
    levels: RangeInclusive<Level>,

    /// The comments on folders and files that the files pane shows for the selection's commit, with the row of each.
    on_rows: HashMap<TargetId, CommentedRow<'a>>,

    /// The document of the selected nodes, which a selection of commits in the stack pane doesn't need.
    document: Option<&'a Document>,

    /// The commit of the document that holds the selected nodes.
    model: Option<&'a CommitModel>,

    /// The selected commits, the selected folder, which stands for its own row and not for the entries under it, or the
    /// selected nodes.
    selected: Extent<'a>,
}

/// The levels in the order that `cd` looks at them: the selection's level and those below it, from the top, and then
/// those above it, from the nearest.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Step {
    Down(Level),
    Up(Reverse<Level>),
}

/// Where the selection or a comment is.
enum Extent<'a> {
    /// The commits at these indices of the stack, in the stack pane.
    Commits(RangeInclusive<usize>),

    /// The folder of this directory, in the files pane.
    Folder(&'a RepoPath),

    /// The nodes from the first to the last, at one level, in document order, in the files or the diff pane.
    Nodes(Node<'a, HunkId>, Node<'a, HunkId>),
}

/// The comment that the next `cd` deletes, as [`App::comment_to_delete`] found it for a selection and a version of the
/// comments. Finding it takes time in proportion to the comments in view, so a frame doesn't look for it.
pub(super) struct NextDeleted {
    selection: Selection,

    /// The revisions of the comments in view and of their order.
    comments: (Revision, Revision),

    id: Option<CommentId>,
}

impl App {
    /// The comment that the next `cd` deletes, which the panes highlight, or `None` where `cd` doesn't apply or in the
    /// comments list (or a search over it), whose own selection shows the comments to delete.
    pub(crate) fn next_deleted(&self) -> Option<CommentId> {
        if self.is_comments_list() {
            return None;
        }

        self.next_deleted
            .as_ref()
            .and_then(|next| next.id)
            .filter(|_| self.availability(Action::DeleteComment).is_ok())
    }

    /// Finds the comment that the next `cd` deletes again, once the selection or the comments changed. Skips the work
    /// while the comments list (or a search over it) is open or while viewing a historical version, where `next_deleted`
    /// is never highlighted.
    pub(super) fn find_next_deleted(&mut self) {
        if self.is_comments_list() || self.selection.entry().is_some() {
            return;
        }

        let comments = (self.comments.all_revision(), self.comments.order_revision());
        if (self.next_deleted.as_ref())
            .is_some_and(|next| next.selection == self.selection && next.comments == comments)
        {
            return;
        }

        self.next_deleted = Some(NextDeleted {
            selection: self.selection.clone(),
            comments,
            id: self.comment_to_delete(),
        });
    }

    /// The comment that `cc` edits: the first, in the order of the comments list, at the selection's level that holds
    /// all of the selection, such as a comment on lines 3 to 5 on line 4, or a comment on a range of commits on one of
    /// them.
    pub(super) fn comment_to_edit(&self) -> Option<CommentId> {
        let here = self.here()?;

        (here.candidates())
            .find(|comment| {
                comment.targets.iter().enumerate().any(|(index, _)| {
                    here.extent(TargetId {
                        comment: comment.id,
                        index,
                    })
                    .is_some_and(|(level, extent)| level == here.level && here.holds(&extent))
                })
            })
            .map(|comment| comment.id)
    }

    /// The comments that `cy` yanks: those of the selection, as the module describes, in the order of the comments
    /// list.
    pub(super) fn comments_of_selection(&self) -> Vec<CommentId> {
        self.here().map_or_else(Vec::new, |here| {
            here.comments_of_selection().map(|(_, comment)| comment.id).collect()
        })
    }

    /// The comment that `cd` deletes, as the module describes.
    pub(super) fn comment_to_delete(&self) -> Option<CommentId> {
        let here = self.here()?;
        let closest = Step::Down(here.level);
        let mut nearest = None;
        for (step, comment) in here.comments_of_selection() {
            if step == closest {
                return Some(comment.id);
            }
            if nearest.is_none_or(|(best, _)| step < best) {
                nearest = Some((step, comment.id));
            }
        }

        nearest.map(|(_, id)| id)
    }

    fn here(&self) -> Option<Here<'_>> {
        let levels = match self.selection.depth() {
            Depth::Stack => {
                return Some(Here {
                    app: self,
                    level: Level::Commit,
                    levels: Level::Commit..=Level::Commit,
                    on_rows: HashMap::new(),
                    document: None,
                    model: None,
                    selected: Extent::Commits(self.indices_of(&self.selection)?),
                });
            }
            Depth::Files => Level::Entry..=Level::Entry,
            Depth::Diff => Level::Hunk..=Level::Token,
        };

        let scope = self.scope(&self.selection)?;
        let (document, tree) = (scope.document, &scope.document.tree);
        let nodes = self.selection.nodes().filter(|nodes| nodes.is_in(tree))?;
        let selected = match (nodes.anchor_part(tree), nodes.head_part(tree)) {
            (Part::Folder(anchor), Part::Folder(head)) if anchor == head => Extent::Folder(head.key()),
            _ if nodes.level() == Level::Entry => {
                let mut runs = nodes.runs_at(tree, Level::Entry);
                let [first, last] = runs.next()?;

                Extent::Nodes(first, runs.last().map_or(last, |run| run[1]))
            }
            _ => {
                let (first, last) = nodes.ends(tree);

                Extent::Nodes(first, last)
            }
        };

        let model = document.commits.get(scope.bound.index_in_parent());
        let on_rows = model
            .map(|model| {
                self.files_pane_comments(model, scope.listed.is_none().then(|| scope.bound.index_in_parent()))
                    .into_iter()
                    .map(|(row, id)| (id, row))
                    .collect()
            })
            .unwrap_or_default();

        Some(Here {
            app: self,
            level: nodes.level(),
            levels,
            on_rows,
            document: Some(document),
            model,
            selected,
        })
    }
}

impl<'a> Here<'a> {
    /// The comments that can be of the selection, in the order of the comments list, which are found without looking
    /// at the others: those on commits of the selected commits, or else those on the commit of the selected entries
    /// that aren't on text, and those on text that show under the selected entries or their lines.
    fn candidates(&self) -> impl Iterator<Item = &'a Comment> + use<'a> {
        let app = self.app;
        let comments = &app.comments;
        let mut ids = match &self.selected {
            Extent::Commits(indices) => {
                let stack = app.stack.as_ref();
                let changes = indices.clone().filter_map(|index| Some(stack?.change(index)));

                comments.on(changes, false)
            }
            Extent::Folder(_) | Extent::Nodes(..) => {
                let changes = self.model.map_or(&[][..], |model| model.changes());

                comments.on(changes, false)
            }
        };
        if let (Extent::Nodes(first, last), Some(document)) = (&self.selected, self.document)
            && let Some((first_entry, last_entry)) = ends_at(*first, *last, Level::Entry)
        {
            let entries = iter::once(first_entry)
                .chain(first_entry.following(Level::Entry))
                .take_while(|entry| entry.cmp_in_document(last_entry).is_le());
            let first_hunk = first.ancestor(Level::Hunk);
            let last_hunk = last.ancestor(Level::Hunk);

            for entry in entries {
                let commit = entry
                    .ancestor(Level::Commit)
                    .map_or(0, |commit| commit.index_in_parent());
                let start = first_hunk
                    .filter(|_| entry.id() == first_entry.id())
                    .map_or(0, |hunk| hunk.index_in_parent());
                let end = last_hunk
                    .filter(|_| entry.id() == last_entry.id())
                    .map_or(usize::MAX, |hunk| hunk.index_in_parent());
                let placed = document.layout.entry_comments(commit, entry.index_in_parent());
                ids.extend(placed.iter().filter_map(|placed| {
                    if let (Under::Line { hunk: first, .. }, Under::Line { hunk: last, .. }) =
                        (placed.first, placed.under)
                        && (last < start || end < first)
                    {
                        return None;
                    }

                    Some(placed.id.comment)
                }));
            }
        }

        ids.into_iter()
            .filter_map(|id| Some((comments.rank(id)?, comments.get(id)?)))
            .sorted_unstable_by_key(|&(rank, _)| rank)
            .map(|(_, comment)| comment)
    }

    /// The comments of the selection, as the module describes, in the order of the comments list, each with the step
    /// of the levels at which `cd` reaches it.
    fn comments_of_selection(self) -> impl Iterator<Item = (Step, &'a Comment)> {
        self.candidates().filter_map(move |comment| {
            let step = comment
                .targets
                .iter()
                .enumerate()
                .filter_map(|(index, _)| {
                    let (level, extent) = self.extent(TargetId {
                        comment: comment.id,
                        index,
                    })?;
                    if !self.levels.contains(&level) {
                        return None;
                    }
                    match level < self.level {
                        true => self.holds(&extent).then_some(Step::Up(Reverse(level))),
                        false => self.touches(&extent).then_some(Step::Down(level)),
                    }
                })
                .min()?;
            Some((step, comment))
        })
    }

    /// The level of `comment` and where it is in the selection's document, if the pane with the focus shows it
    /// there.
    fn extent(&self, id: TargetId) -> Option<(Level, Extent<'a>)> {
        let app = self.app;
        let comment = app.comments.get(id.comment)?;
        let target = app.comments.target(id)?;
        let level = level_of(target);
        let first = match self.selected {
            Extent::Commits(_) => {
                return match target {
                    CommentTarget::Commits => {
                        app.comments.place(id)?;

                        Some((level, Extent::Commits(app.comments.indices(comment.id)?)))
                    }
                    _ => None,
                };
            }
            Extent::Folder(_) => {
                return match self.on_rows.get(&id)? {
                    CommentedRow::Folder(directory) => Some((level, Extent::Folder(directory))),
                    CommentedRow::File(_) => None,
                };
            }
            Extent::Nodes(first, _) => first,
        };

        let document = self.document?;
        let extent = match target {
            // A new comment on an empty description is on its commit, since it has no text to anchor to, so the
            // comment on the commit alone counts as the description's, at any level inside it.
            CommentTarget::Commits => {
                let commit = first.ancestor(Level::Commit)?;
                let model = document.commits.get(commit.index_in_parent())?;
                let description = model.description()?;
                if !(description.lines.is_empty()
                    && comment.commits.is_one()
                    && *comment.commits.newest() == model.change)
                {
                    return None;
                }

                let entry = commit.child(0)?;
                return Some((self.level, Extent::Nodes(entry, entry)));
            }
            // A folder's comment is only on a selection of the folder alone, and not on a range of rows that holds it.
            CommentTarget::Directory(_) => None,
            CommentTarget::File { .. } => {
                let CommentedRow::File(file) = *self.on_rows.get(&id)? else {
                    return None;
                };

                let commit = first.ancestor(Level::Commit)?;
                let model = document.commits.get(commit.index_in_parent())?;
                let entry = commit.child(model.file_entry(file))?;
                // A new comment inside a file whose diff shows no text, such as a binary file, is on the whole file,
                // so the comment on the file is at any level inside it.
                let shows_text = document.file_of(entry).is_some_and(|(_, file)| file.shows_text());
                let level = if shows_text { Level::Entry } else { self.level };
                return Some((level, Extent::Nodes(entry, entry)));
            }
            CommentTarget::Description { .. } | CommentTarget::Text { .. } => {
                let (commit, placed) = document.layout.placed(id)?;
                let commit = document.tree.root().child(commit)?;
                let node_of = |under: Under| match under {
                    Under::Entry(entry) => commit.child(entry),
                    Under::Line { entry, hunk, line } => commit.child(entry)?.child(hunk)?.child(line as usize),
                };
                let (first, last) = (node_of(placed.first)?, node_of(placed.under)?);
                if level == Level::Entry {
                    let entry = last.ancestor(Level::Entry)?;
                    return Some((level, Extent::Nodes(entry, entry)));
                }

                text_extent(target, app.comments.place(id)?, level, first, last)
            }
        };

        Some((level, extent?))
    }

    /// Whether `extent` holds all of the selection.
    fn holds(&self, extent: &Extent<'_>) -> bool {
        match (&self.selected, extent) {
            (Extent::Commits(selected), Extent::Commits(commits)) => {
                commits.start() <= selected.start() && selected.end() <= commits.end()
            }
            (Extent::Folder(selected), Extent::Folder(directory)) => selected == directory,
            (Extent::Nodes(first, last), Extent::Nodes(start, end)) => {
                let Some((first, last)) = ends_at(*first, *last, start.level()) else {
                    return false;
                };
                start.cmp_in_document(first).is_le() && last.cmp_in_document(*end).is_le()
            }
            _ => false,
        }
    }

    /// Whether `extent` and the selection have something in common.
    fn touches(&self, extent: &Extent<'_>) -> bool {
        match (&self.selected, extent) {
            (Extent::Commits(selected), Extent::Commits(commits)) => {
                commits.start() <= selected.end() && selected.start() <= commits.end()
            }
            (Extent::Folder(selected), Extent::Folder(directory)) => selected == directory,
            (Extent::Nodes(first, last), Extent::Nodes(start, end)) => {
                let Some((first, last)) = ends_at(*first, *last, start.level()) else {
                    return false;
                };
                start.cmp_in_document(last).is_le() && first.cmp_in_document(*end).is_le()
            }
            _ => false,
        }
    }
}

/// The nodes at `level` where the nodes from `first` to `last` start and end: their first and last nodes at `level`
/// below them, or the nodes at `level` that hold them. `None` if they have no nodes at `level`, such as lines without
/// tokens.
fn ends_at<'t>(
    first: Node<'t, HunkId>,
    last: Node<'t, HunkId>,
    level: Level,
) -> Option<(Node<'t, HunkId>, Node<'t, HunkId>)> {
    match first.level() <= level {
        true => Some((first.descendants(level).next()?, last.descendants(level).next_back()?)),
        false => Some((first.ancestor(level)?, last.ancestor(level)?)),
    }
}

/// Where `comment`, a comment on text at `level`, one of the hunk, line and token levels, is in its document, whose
/// text starts at the line or entry `first` and ends at `last`, as the layout places it: its hunks, its lines, or its
/// tokens. A comment whose text the layout doesn't show shows at the start or the end of its entry, so it is at the
/// first or the last node there. A comment on tokens of lines without tokens is on the lines.
fn text_extent<'d>(
    target: &CommentTarget,
    place: &CommentPlace,
    level: Level,
    first: Node<'d, HunkId>,
    last: Node<'d, HunkId>,
) -> Option<Extent<'d>> {
    if last.level() == Level::Entry {
        // A comment without a line shows at the start of its entry, and one whose lines don't show at its end.
        let at_start = place.line.is_none();
        let edge = |level| {
            let mut nodes = last.descendants(level);

            match at_start {
                true => nodes.next(),
                false => nodes.next_back(),
            }
        };
        let node = edge(level).or_else(|| edge(Level::Line)).unwrap_or(last);
        return Some(Extent::Nodes(node, node));
    }

    match level {
        Level::Hunk => Some(Extent::Nodes(first.ancestor(Level::Hunk)?, last.ancestor(Level::Hunk)?)),
        // The anchor of an outdated comment is in another version of the text, whose tokens the lines don't have.
        Level::Token if !place.outdated => {
            let anchor = target.anchor()?;
            let first_line = anchor.lines().split_terminator('\n').next()?;
            let start = anchor.range().start.byte;
            let first_token = diff::words(first_line)
                .position(|word| word.contains(&start))
                .and_then(|token| first.child(token))
                .or_else(|| first.children().next());
            let last_token = last_token(anchor)
                .and_then(|token| last.child(token))
                .or_else(|| last.children().next_back());

            Some(match first_token.zip(last_token) {
                Some((first_token, last_token)) => Extent::Nodes(first_token, last_token),
                None => Extent::Nodes(first, last),
            })
        }
        _ => Some(Extent::Nodes(first, last)),
    }
}

/// The level of the review tree that a comment on `target` is on: a commit for a comment on commits, and an entry for
/// one on a folder, because the files pane shows folders and entries as rows of one level.
fn level_of(target: &CommentTarget) -> Level {
    match target {
        CommentTarget::Commits => Level::Commit,
        CommentTarget::Directory(_) | CommentTarget::File { .. } => Level::Entry,
        CommentTarget::Description { level, .. } | CommentTarget::Text { level, .. } => match level {
            TextLevel::Entry => Level::Entry,
            TextLevel::Hunk => Level::Hunk,
            TextLevel::Line => Level::Line,
            TextLevel::Token => Level::Token,
        },
    }
}
