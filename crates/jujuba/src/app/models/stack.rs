//! The stack pane: the commits of the stack and the base below them, with the comments on commits under their rows.

use std::{borrow::Cow, ops::Range};

use review::Progress;

use crate::app::{
    App, DocumentKey, HighlightedRevset, MatchText, NodeRef, Pane, Pulse,
    models::{ChangeLabel, PaneComment, PaneFrame, PaneModel, RowState},
    panes::{StackLineRef, StackPaneLines},
};

/// What the stack pane shows.
pub struct StackPane<'a> {
    app: &'a App,
    lines: Cow<'a, StackPaneLines>,

    /// The indices of the commits whose rows hold the position.
    position_commits: Vec<usize>,

    frame: PaneFrame,
}

impl<'a> StackPane<'a> {
    /// What the stack pane shows. Building it takes time in proportion to the number of commits of the selected
    /// range, and none that grows with the stack.
    pub fn new(app: &'a App) -> Self {
        let lines = app.stack_pane_lines();
        let position_commits = app.position_commits();
        // The newest commit that holds the position marks it, or the head of the range while the position is on it.
        let marked = position_commits.first().copied().or_else(|| app.head_commit());
        let body = app.panes().body(Pane::Stack);
        let frame = PaneFrame::new(
            app,
            Pane::Stack,
            progress_width(body.width, app.progress().max_commit_total()),
            marked.map(|commit| lines.line_of(commit) as u32),
        );

        StackPane {
            app,
            lines,
            position_commits,
            frame,
        }
    }
}

impl StackPane<'_> {
    /// The index in the stack of the commit of the row at `index`, or of the row that the comment there shows under.
    /// The commits of the base follow those of the stack.
    pub(crate) fn commit(&self, index: usize) -> Option<usize> {
        self.lines.commit(index)
    }
}

impl<'a> PaneModel for StackPane<'a> {
    type Header = StackHeader<'a>;
    type Line = StackLine<'a>;

    fn header(&self) -> StackHeader<'a> {
        StackHeader {
            progress: self.app.progress().stack(),
            range: match self.app.reviewing().branch_name() {
                Some(name) => RangeLabel::Branch(name),
                None => RangeLabel::Revsets(self.app.range_spans()),
            },
            stale: self.app.reload_error().map(|error| error.to_string()),
        }
    }

    fn len(&self) -> usize {
        self.lines.lines.len()
    }

    fn line(&self, index: usize) -> Option<StackLine<'a>> {
        let commit = match *self.lines.lines.get(index)? {
            StackLineRef::Commit(commit) => commit,
            StackLineRef::Comment { commit, id } => {
                return Some(StackLine::Comment {
                    graph: self.app.graph_continuation(commit),
                    graph_width: self.app.graph_line(commit).chars().count(),
                    comment: PaneComment::new(self.app, id, 0)?,
                });
            }
        };

        let commits = self.app.commits();
        let graph = self.app.graph_line(commit);
        let Some(model) = commits.get(commit) else {
            let base = self.app.shown_base().get(commit - commits.len())?;
            return Some(StackLine::Base {
                change: ChangeLabel {
                    id: &base.change_id,
                    prefix_len: base.change_id_prefix_len,
                },
                title: base.description.lines().next().unwrap_or_default(),
                is_root: base.is_root,
                graph,
            });
        };

        Some(StackLine::Commit {
            change: ChangeLabel {
                id: &model.change,
                prefix_len: model.details.change_id_prefix_len,
            },
            title: model.title(),
            graph,
            is_working_copy: model.details.is_working_copy,
            is_empty: model.files().is_empty(),
            progress: self.app.progress().commit(commit).map(|progress| progress.total),
            state: RowState {
                is_selected: self.app.is_commit_selected(commit),
                holds_position: self.position_commits.contains(&commit),
            },
            title_matches: self.app.matches_on(
                &DocumentKey::Stack,
                NodeRef::line(commit as u32, 0, 0, 0),
                MatchText::Description(model.description().map_or("", |description| &description.text)),
            ),
            pulse: self.app.commit_pulse(&model.change),
        })
    }

    fn frame(&self) -> PaneFrame {
        self.frame
    }
}

/// The header of the stack pane.
#[derive(Debug, PartialEq)]
pub struct StackHeader<'a> {
    /// The progress of the review of the whole stack.
    pub progress: Progress,

    /// The range under review.
    pub range: RangeLabel<'a>,

    /// The error of the last load of the stack, while the pane shows the stack as it was before.
    pub stale: Option<String>,
}

/// How the stack pane names the range under review.
#[derive(Debug, PartialEq)]
pub enum RangeLabel<'a> {
    /// The name of the bookmark whose branch the user picked.
    Branch(&'a str),

    /// The revsets of the range's ends, as the user would type them, with the kinds of their syntax, or `None`
    /// until the app highlighted them.
    Revsets(Option<&'a HighlightedRevset>),
}

/// A line of the stack pane.
#[derive(Debug, PartialEq)]
pub enum StackLine<'a> {
    /// A commit of the stack.
    Commit {
        change: ChangeLabel<'a>,

        /// The first line of the commit's description, which is empty for a commit without one.
        title: &'a str,

        /// The cells of the graph on the commit's row, in which a marker stands for the commit's node.
        graph: &'a str,

        is_working_copy: bool,

        /// Whether the commit changes no file.
        is_empty: bool,

        progress: Option<Progress>,
        state: RowState,

        /// The bytes of `title` that the matches of the search cover, in order.
        title_matches: &'a [Range<u32>],

        /// The pulse of the commit, which a reload changed, while it fades.
        pulse: Option<Pulse>,
    },

    /// A commit of the base, below the stack.
    Base {
        change: ChangeLabel<'a>,
        title: &'a str,
        is_root: bool,
        graph: &'a str,
    },

    /// A comment on commits, under the row of the oldest commit of its range.
    Comment {
        /// The cells of the graph's edges that go on below the commit's row.
        graph: &'a str,

        /// The width of the graph on the commit's row, after which the comment shows.
        graph_width: usize,

        comment: PaneComment<'a>,
    },
}

/// The width of the column of a row's progress, sized for a progress of `max_total` hunks, with room for at least two
/// digits on each side (`5` columns) and limited to half of a body of `body_width` columns.
pub(super) fn progress_width(body_width: u16, max_total: usize) -> u16 {
    let digits = (max_total.max(1).ilog10() as u16 + 1).max(2);

    (2 * digits + 1).min(body_width / 2)
}
