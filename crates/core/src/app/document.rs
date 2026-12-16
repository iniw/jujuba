//! A document is what the files and diff panes show: the commits of the stack, the combined diff of several commits,
//! or an interdiff, which shows the files that an evolution entry changed as one commit. Each document has its own
//! review tree, domain comment placements, and logical row layout, so that the one selection, clicks, drawing and
//! highlighting work the same in all of them.

use std::{collections::HashMap, ops::Range, sync::Arc};

use itertools::Itertools as _;
use jujuba_model::{HunkId, Side};
use jujuba_outline::{Level, Node, Tree};
use jujuba_review::CommentTarget;

use crate::{
    app::{
        CommentPlacements, Item, Layout, Row, SplitMode, Under,
        comments::{Comments, TargetId},
        placement::{PlacedComment, PlacedComments},
    },
    commits::{self, CommitModel, DiffError, DiffKey, DiffState, FileModel, Revision},
    content::PreparedDiff,
};

/// Commits as the diff pane shows them, with their review tree, comment placements, and logical row layout.
///
/// The app builds the tree and the layout together from the commits when it refreshes, but a new stack replaces the
/// commits before the refresh. So code that reads the tree and the layout together, such as the node of a row, must
/// not reach the commits through either of them, because the commits may be newer.
pub struct Document {
    /// The commits, which [`set_commits`](Self::set_commits) replaces.
    pub commits: Vec<CommitModel>,

    pub tree: Tree<HunkId>,

    pub placements: CommentPlacements,

    pub layout: Layout,

    /// Changes when the commit models or the order of the commits changes.
    revision: Revision,

    /// The document and comments revisions that the placements used last.
    placement_inputs: Option<(Revision, Option<Revision>)>,

    /// The document, comments and split mode that the layout used last.
    layout_inputs: Option<(Revision, Option<Revision>, SplitMode)>,

    /// Whether the tree must be rebuilt, because a commit changed.
    pub tree_is_stale: bool,

    /// The revision of each commit of the tree, in order.
    tree_revisions: Vec<Revision>,

    /// The tree before the last rebuild, which the selection is carried from, and whose memory the next rebuild
    /// reuses.
    previous_tree: Option<Tree<HunkId>>,

    /// The files whose diff a worker prepares, by the versions of the diff, as the index of their commit and their
    /// index in it. A document can have tens of thousands of files, and a diff arrives for each, so a diff must find
    /// its files without looking through all of them.
    waiting: HashMap<DiffKey, Vec<(usize, usize)>>,
}

impl Document {
    /// Whether the document has a description or a file to show. A range of several commits has none until a worker
    /// listed the files that its commits change together.
    pub fn has_entries(&self) -> bool {
        self.commits
            .iter()
            .any(|commit| commit.description().is_some() || !commit.files().is_empty())
    }

    /// Replaces the commits with `commits`, whose files wait for the diffs that they don't have yet.
    pub fn set_commits(&mut self, commits: Vec<CommitModel>) {
        self.waiting.clear();

        for (index, commit) in commits.iter().enumerate() {
            for (file_index, file) in commit.files().iter().enumerate() {
                if matches!(file.diff, DiffState::Pending | DiffState::Outdated { .. }) {
                    self.waiting
                        .entry(file.key.clone())
                        .or_default()
                        .push((index, file_index));
                }
            }
        }

        let changed = self.tree_is_stale
            || self.tree_revisions.len() != commits.len()
            || self
                .tree_revisions
                .iter()
                .zip(&commits)
                .any(|(old, commit)| *old != commit.revision());
        self.commits = commits;

        if changed {
            self.invalidate();
        }
    }

    pub fn revision(&self) -> Revision {
        self.revision
    }

    /// Marks the tree, placements, and layout stale after a commit's diff changed.
    pub fn invalidate(&mut self) {
        self.revision = Revision::next();
        self.tree_is_stale = true;
    }

    /// Whether a file of the document waits for the diff of the versions `key`.
    pub fn waits_for(&self, key: &DiffKey) -> bool {
        self.waiting.contains_key(key)
    }

    /// Takes the files that wait for the diff of the versions `key`, as the index of their commit and their index in
    /// it, which then wait no more.
    pub fn take_waiting(&mut self, key: &DiffKey) -> Vec<(usize, usize)> {
        self.waiting.remove(key).unwrap_or_default()
    }

    /// Builds the review tree from the commits if a commit changed since the last build, copying the commits that
    /// didn't change from the current tree, and keeps the current tree as the previous one. Returns whether it rebuilt
    /// the tree.
    pub fn rebuild_tree(&mut self) -> bool {
        if !std::mem::take(&mut self.tree_is_stale) {
            return false;
        }

        let old = &self.tree;
        let old_commits: HashMap<_, _> = self.tree_revisions.iter().copied().zip(old.root().children()).collect();
        // A commit whose revision is the same as before kept its model, so its nodes are the same.
        if old_commits.len() == self.commits.len()
            && self
                .commits
                .iter()
                .zip(&self.tree_revisions)
                .all(|(commit, revision)| commit.revision() == *revision)
        {
            return false;
        }

        let mut builder = self.previous_tree.take().map_or_else(Tree::builder, Tree::into_builder);
        for commit in &self.commits {
            match old_commits.get(&commit.revision()) {
                Some(&node) => builder.copy_commit(node),
                None => commit.add_to(&mut builder),
            }
        }

        self.previous_tree = Some(std::mem::replace(&mut self.tree, builder.build()));
        self.tree_revisions.clear();
        self.tree_revisions
            .extend(self.commits.iter().map(|commit| commit.revision()));

        true
    }

    /// Updates domain comment placements for commits whose model or comment placements changed.
    /// Returns whether any commit's placements or order changed.
    pub fn update_placements(&mut self, comments: Option<&Comments>) -> bool {
        let inputs = (self.revision, comments.map(PlacedComments::all_placement_revision));
        if self.placement_inputs == Some(inputs) {
            return false;
        }

        self.placement_inputs = Some(inputs);

        self.placements.update(&self.commits, comments)
    }

    /// Lays out the changed commits with `comments` under their nodes and the hunks arranged according to `split`.
    /// Returns whether the layout changed.
    pub fn update_layout(&mut self, comments: Option<&Comments>, split: SplitMode) -> bool {
        self.update_placements(comments);

        let inputs = (self.revision, comments.map(Comments::all_revision), split);
        if self.layout_inputs == Some(inputs) {
            return false;
        }

        self.layout_inputs = Some(inputs);

        self.layout.update(&self.commits, &self.placements, comments, split)
    }

    /// The diff-pane rows of the comment `id`, if placed and laid out in this document.
    pub fn comment_rows(&self, id: TargetId) -> Option<Range<u32>> {
        let (commit, slot) = self.placements.slot_of(id)?;

        self.layout.comment_rows(commit, slot)
    }

    /// The split half (`Side::Old` or `Side::New`) that shows `placed` in `commit`, or `None` when the comment spans
    /// the full diff pane width.
    pub fn comment_half(&self, commit: usize, placed: &PlacedComment, comments: &Comments) -> Option<Side> {
        let model = self.commits.get(commit)?;
        let is_split = match placed.under {
            Under::Line { entry, .. } => entry
                .checked_sub(model.first_file_entry())
                .and_then(|file| model.files().get(file))
                .is_some_and(|file| self.layout.splits(file)),
            Under::Entry(_) => false,
        };

        is_split.then_some(match comments.target(placed.id) {
            Some(CommentTarget::Text { side, .. }) => *side,
            _ => Side::New,
        })
    }

    /// Gives the diff of the versions `key` to the files that wait for it.
    pub fn set_diff(&mut self, key: &DiffKey, result: &Result<Arc<PreparedDiff>, Arc<DiffError>>) {
        let files = self.take_waiting(key);
        if files.is_empty() {
            return;
        }

        for (commit, file) in files {
            // Borrowing the files mutably makes a new revision of the commit, which the layout lays out again.
            let file = &mut self.commits[commit].files_mut()[file];

            match result {
                Ok(diff) => {
                    file.diff = DiffState::Ready(diff.shape.clone());
                    file.full = Some(diff.clone());
                }
                Err(error) => {
                    file.diff = DiffState::Failed(error.clone());
                    file.full = None;
                }
            }
        }

        self.invalidate();
    }

    /// The commit and the file of `node`, a node at or below a file's entry.
    pub fn file_of(&self, node: Node<'_, HunkId>) -> Option<(&CommitModel, &FileModel)> {
        commits::file_of(&self.commits, node)
    }

    /// The node that the row `row` shows: the line of a row, the hunk of a hunk's header, or the entry of a
    /// description's or a file's header, or `None` for the row of a comment. Side by side, it is the line on the left,
    /// if the row has one. Each row of a file whose diff isn't known yet shows the file.
    pub fn node_at_row(&self, row: u32) -> Option<Node<'_, HunkId>> {
        self.node_at(row, false)
    }

    /// The node that the row `row` shows, as [`node_at_row`](Self::node_at_row) finds it, but on its right side if
    /// `right` and the hunks show side by side.
    pub fn node_at(&self, row: u32, right: bool) -> Option<Node<'_, HunkId>> {
        let Row { commit, item, offset } = self.layout.row(row)?;
        let commit_node = self.tree.root().child(commit)?;
        let layout = self.layout.commit(commit)?;
        let entry = match item {
            Item::Comment { .. } => return None,
            Item::DescriptionHeader | Item::DescriptionPlaceholder | Item::DescriptionLines { .. } => 0,
            Item::File { file }
            | Item::DiffPlaceholder { file }
            | Item::Hunk { file, .. }
            | Item::Rows { file, .. }
            | Item::ModeChange { file, .. }
            | Item::Whole { file } => layout.file_entry(file),
        };
        let entry = commit_node.child(entry)?;
        if entry.children().len() == 0 {
            return Some(entry);
        }

        match item {
            Item::DescriptionLines { start, .. } => entry.child(0)?.child((start + offset) as usize),
            Item::Hunk { hunk, .. } => entry.child(hunk),
            Item::Rows { file, hunk, start, .. } => {
                let [left, right_line] = self.layout.lines_of_row(commit, file, hunk, start + offset);
                let line = if right {
                    right_line.or(left)
                } else {
                    left.or(right_line)
                };
                entry.child(hunk)?.child(line? as usize)
            }
            Item::DescriptionPlaceholder | Item::Whole { .. } => entry.child(0)?.child(0),
            Item::ModeChange { hunk, .. } => entry.child(hunk)?.child(0),
            _ => Some(entry),
        }
    }

    /// The rows that the diff pane shows of a selection of `node` alone: those of its entry, of its commit above the
    /// entry level, or every row for the root. An entry that shows alone, because it holds `node` or is the only entry
    /// of the commit that holds it, shows without the row that starts it, as [`Layout::rows_after_start`] gives them.
    pub fn window_of(&self, node: Node<'_, HunkId>) -> Window {
        let shown = node
            .ancestor(Level::Entry)
            .or_else(|| node.ancestor(Level::Commit))
            .unwrap_or(node);
        let entry = match shown.level() {
            Level::Entry => Some(shown),
            _ => shown
                .children()
                .exactly_one()
                .ok()
                .filter(|child| child.level() == Level::Entry),
        };

        Window {
            rows: entry.map_or_else(
                || self.layout.rows_of(shown),
                |entry| self.layout.rows_after_start(entry),
            ),
        }
    }

    /// The rows that the diff pane shows of `entries`, a range of entries of the tree, as
    /// [`window_of`](Self::window_of) gives those of one entry.
    pub fn window_of_entries(&self, entries: &jujuba_outline::Selection) -> Window {
        let mut runs = entries.runs_at(&self.tree, Level::Entry);
        let Some([first, mut last]) = runs.next() else {
            return Window::default();
        };
        if let Some([_, end]) = runs.last() {
            last = end;
        }

        if first.id() == last.id() {
            return self.window_of(first);
        }

        Window {
            rows: self.layout.rows_of(first).start..self.layout.rows_of(last).end,
        }
    }

    /// The current tree and the one before the last rebuild.
    pub fn trees(&self) -> impl Iterator<Item = &Tree<HunkId>> {
        [&self.tree].into_iter().chain(&self.previous_tree)
    }
}

impl Default for Document {
    fn default() -> Self {
        Self {
            commits: Vec::new(),
            tree: Tree::builder().build(),
            placements: CommentPlacements::default(),
            layout: Layout::default(),
            revision: Revision::default(),
            placement_inputs: None,
            layout_inputs: None,
            tree_is_stale: false,
            tree_revisions: Vec::new(),
            previous_tree: None,
            waiting: HashMap::new(),
        }
    }
}

/// The rows of a document that the diff pane shows: those of the selected entries, of the selected commits, or of the
/// whole document. [`index`](Self::index) gives the pane's line of a document's row, and [`row`](Self::row) the other
/// way.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Window {
    rows: Range<u32>,
}

impl Window {
    /// The number of rows.
    pub fn len(&self) -> u32 {
        self.rows.end - self.rows.start
    }

    /// The pane's line of the document's row `row`: 0 for a row before the window, or the number of rows for a row
    /// past it.
    pub fn index(&self, row: u32) -> u32 {
        row.clamp(self.rows.start, self.rows.end) - self.rows.start
    }

    /// The document's row at the pane's line `index`, or the last row for an index past it, or 0 without rows.
    pub fn row(&self, index: u32) -> u32 {
        match self.rows.is_empty() {
            true => 0,
            false => (self.rows.start + index).min(self.rows.end - 1),
        }
    }

    /// The document's rows at the pane's lines `indices`, as far as the window has them.
    pub fn rows(&self, indices: Range<u32>) -> Range<u32> {
        let row = |index: u32| (self.rows.start + index).min(self.rows.end);

        row(indices.start)..row(indices.end)
    }
}
