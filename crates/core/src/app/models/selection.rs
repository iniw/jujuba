//! The one selection, as the panes and the statusline show it.

use jujuba_model::{ChangeId, HunkId, LineNumber, RepoPath, Side};
use jujuba_outline::{EntryKey, Key, Level, Part};

use crate::app::{App, EvolutionPlace, Focused};

/// The selection: where the keys act, what they hold, and what the panes keep in view.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectionModel {
    /// What has the focus border: the pane whose part of the selection the keys move, the list panel, or an overlay.
    pub focused: Focused,

    /// Whether movements currently extend the selection of the focused pane or list.
    pub is_extending: bool,

    /// The level of the part that the keys move.
    pub level: Level,

    /// The ends of the selected range of commits, the anchor and then the head, or `None` while the stack has no
    /// commits.
    pub commits: Option<(ChangeId, ChangeId)>,

    /// The end where the part that the keys move started. It equals `head` unless the part is extended, and while the
    /// keys move the commits, whose ends `commits` gives.
    pub anchor: Path,

    /// What the keys act on: the end of the part that the keys move.
    pub head: Path,

    /// What every pane keeps in view: the head of the deepest part of the selection, also while the keys move a part
    /// above it.
    pub position: Path,

    /// The version of the selected commit that the panes show instead of the commit, as its place in the commit's
    /// evolution.
    pub version: Option<EvolutionPlace>,
}

/// The way from a commit of the document that the panes show down to a node or a folder.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Path(pub Vec<PathStep>);

impl Path {
    /// The change ID of the path's commit step, if it starts with one.
    #[cfg(test)]
    pub fn commit(&self) -> Option<&ChangeId> {
        match self.0.first() {
            Some(PathStep::Commit { id, .. }) => Some(id),
            _ => None,
        }
    }

    /// The steps of the path after its commit step.
    #[cfg(test)]
    pub fn after_commit(&self) -> &[PathStep] {
        match self.0.first() {
            Some(PathStep::Commit { .. }) => &self.0[1..],
            _ => &self.0,
        }
    }

    /// The path to `part`. A folder comes after its commit, in place of its entries.
    fn to(app: &App, part: Part<'_, HunkId>) -> Self {
        let (end, folder) = match part {
            Part::Node(node) => (node, None),
            Part::Folder(folder) => (folder.first().parent().unwrap_or(folder.first()), Some(folder)),
        };
        let steps = end.path().filter_map(|node| {
            Some(match node.key() {
                // The root holds the commits, and is never selected.
                Key::Root => return None,
                Key::Commit(id) => PathStep::Commit {
                    id: id.clone(),
                    prefix_len: app
                        .stack_commit(id)
                        .map_or(0, |commit| commit.details.change_id_prefix_len),
                },
                Key::Entry(EntryKey::Description(_)) => PathStep::Description,
                Key::Entry(EntryKey::File(path)) => PathStep::File(path.clone()),
                Key::Hunk(_) => PathStep::Hunk {
                    index: node.index_in_parent(),
                    count: node.parent().map_or(0, |entry| entry.children().len()),
                },
                Key::Line(line) => PathStep::Line {
                    side: line.side,
                    number: line.number,
                },
                Key::Token(index) => PathStep::Token(index),
            })
        });

        Self(
            steps
                .chain(folder.map(|folder| PathStep::Folder(folder.key().clone())))
                .collect(),
        )
    }
}

/// A step of a [`Path`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PathStep {
    /// A commit, or the newest commit of a range of several commits, whose combined diff the panes show.
    Commit {
        id: ChangeId,
        prefix_len: usize,
    },

    Description,
    File(RepoPath),

    /// The folder of the directory at this path.
    Folder(RepoPath),

    /// The hunk at `index` of the `count` hunks of its entry.
    Hunk {
        index: usize,
        count: usize,
    },

    /// The line numbered `number` on `side` of a file's diff, or among the lines of a description.
    Line {
        side: Side,
        number: LineNumber,
    },

    /// The token at this index of its line.
    Token(usize),
}

impl SelectionModel {
    /// The selection, in the document that the panes show.
    pub fn new(app: &App) -> Self {
        let head = app.head_part();
        let tree = &app.document().tree;
        let anchor = match app.selection.nodes().filter(|nodes| nodes.is_in(tree)) {
            Some(nodes) => nodes.anchor_part(tree),
            None => head,
        };

        SelectionModel {
            focused: app.focused(),
            is_extending: app.is_extending(),
            level: head.level(),
            commits: app
                .selection
                .commits()
                .map(|commits| commits.ends())
                .map(|(anchor, head)| (anchor.clone(), head.clone())),
            anchor: Path::to(app, anchor),
            head: Path::to(app, head),
            position: Path::to(app, app.position()),
            version: app.shown_evolution_place(),
        }
    }
}
