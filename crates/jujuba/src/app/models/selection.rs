//! The one selection, as the panes and the statusline show it.

use model::{ChangeId, HunkId, LineNumber, RepoPath, Side};
use outline::{EntryKey, Key, Level, Part};

use crate::app::{App, EvolutionPlace, Focused, models::ChangeLabel};

/// The selection: where the keys act, what they hold, and what the panes keep in view.
#[derive(Debug, PartialEq)]
pub struct SelectionModel<'a> {
    /// What has the focus border: the pane whose part of the selection the keys move, the list panel, or an overlay.
    pub focused: Focused,

    /// The level of the part that the keys move.
    pub level: Level,

    /// The ends of the selected range of commits, the anchor and then the head, or `None` while the stack has no
    /// commits.
    pub commits: Option<(&'a ChangeId, &'a ChangeId)>,

    /// The end where the part that the keys move started. It equals `head` unless the part is extended, and while the
    /// keys move the commits, whose ends `commits` gives.
    pub anchor: Path<'a>,

    /// What the keys act on: the end of the part that the keys move.
    pub head: Path<'a>,

    /// What every pane keeps in view: the head of the deepest part of the selection, also while the keys move a part
    /// above it.
    pub position: Path<'a>,

    /// The version of the selected commit that the panes show instead of the commit, as its place in the commit's
    /// evolution.
    pub version: Option<EvolutionPlace>,
}

/// The way from a commit of the document that the panes show down to a node or a folder.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Path<'a>(pub Vec<PathStep<'a>>);

impl<'a> Path<'a> {
    /// The path to `part`. A folder comes after its commit, in place of its entries.
    fn to(app: &'a App, part: Part<'a, HunkId>) -> Self {
        let (end, folder) = match part {
            Part::Node(node) => (node, None),
            Part::Folder(folder) => (folder.first().parent().unwrap_or(folder.first()), Some(folder)),
        };
        let steps = end.path().filter_map(|node| {
            Some(match node.key() {
                // The root holds the commits, and is never selected.
                Key::Root => return None,
                Key::Commit(id) => PathStep::Commit(ChangeLabel {
                    id,
                    prefix_len: app
                        .stack_commit(id)
                        .map_or(0, |commit| commit.details.change_id_prefix_len),
                }),
                Key::Entry(EntryKey::Description(_)) => PathStep::Description,
                Key::Entry(EntryKey::File(path)) => PathStep::File(path),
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
                .chain(folder.map(|folder| PathStep::Folder(folder.key())))
                .collect(),
        )
    }
}

/// A step of a [`Path`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathStep<'a> {
    /// A commit, or the newest commit of a range of several commits, whose combined diff the panes show.
    Commit(ChangeLabel<'a>),

    Description,
    File(&'a RepoPath),

    /// The folder of the directory at this path.
    Folder(&'a RepoPath),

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

impl<'a> SelectionModel<'a> {
    /// The selection, in the document that the panes show.
    pub fn new(app: &'a App) -> Self {
        let head = app.head_part();
        let tree = &app.document().tree;
        let anchor = match app.selection.nodes().filter(|nodes| nodes.is_in(tree)) {
            Some(nodes) => nodes.anchor_part(tree),
            None => head,
        };

        SelectionModel {
            focused: app.focused(),
            level: head.level(),
            commits: app.selection.commits().map(|commits| commits.ends()),
            anchor: Path::to(app, anchor),
            head: Path::to(app, head),
            position: Path::to(app, app.position()),
            version: app.shown_evolution_place(),
        }
    }
}
