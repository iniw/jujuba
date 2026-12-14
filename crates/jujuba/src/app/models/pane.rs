//! What the panes show, as plain data that the view draws and the tests check.
//!
//! The app owns what a pane shows and where, which is the identity, the text, the counts and the state of each line,
//! and the view owns only how it looks. So every pane is a [`PaneModel`], whose lines carry what they are and how the
//! selection holds them. A line is built only when it is asked for, so a frame costs time in proportion to the lines
//! in view.

use std::{borrow::Cow, fmt::Debug};

use model::ChangeId;
use ratatui::layout::{Position, Rect};
use review::{Comment, CommentId};

use crate::app::{App, Focused, Pane};

/// What a pane shows: a header, and lines that scroll under it.
pub trait PaneModel {
    type Header: Debug + PartialEq;
    type Line: Debug + PartialEq;

    fn header(&self) -> Self::Header;

    /// The number of lines.
    fn len(&self) -> usize;

    /// Whether the pane has no lines.
    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The line at `index`, counted from the pane's first line rather than from the first line in view.
    fn line(&self, index: usize) -> Option<Self::Line>;

    fn frame(&self) -> PaneFrame;

    /// All lines of the pane, from its first line to its last.
    fn lines(&self) -> impl Iterator<Item = Self::Line> {
        (0..self.len()).filter_map(|index| self.line(index))
    }

    /// The lines in view, each with the row of the screen that shows it.
    fn visible(&self) -> impl Iterator<Item = (u16, Self::Line)> {
        let PaneFrame { body, first, .. } = self.frame();

        (first as usize..self.len())
            .zip(body.top()..body.bottom())
            .filter_map(|(index, y)| Some((y, self.line(index)?)))
    }

    /// The index of the line that the screen shows at `position`.
    fn line_at(&self, position: Position) -> Option<usize> {
        let PaneFrame { body, first, .. } = self.frame();
        if !body.contains(position) {
            return None;
        }

        let index = first as usize + usize::from(position.y - body.y);

        (index < self.len()).then_some(index)
    }
}

/// Where a pane is on the screen, and how far it is scrolled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PaneFrame {
    /// The pane with its border.
    pub area: Rect,

    /// The pane inside its border, which shows the lines.
    pub body: Rect,

    /// The width of the column at the left of each line that doesn't scroll sideways, such as the progress of a row.
    pub gutter_width: u16,

    /// The index of the first line in view.
    pub first: u32,

    /// Whether the pane has the focus border.
    pub is_focused: bool,

    /// Whether movements in this pane extend its selection.
    pub is_extending: bool,

    /// The line that the scrollbar marks: the one that shows the position.
    pub position_line: Option<u32>,
}

impl PaneFrame {
    /// The frame of `pane` in `app`, whose gutter is `gutter_width` columns wide where it fits, and whose scrollbar
    /// marks `position_line`.
    pub(super) fn new(app: &App, pane: Pane, gutter_width: u16, position_line: Option<u32>) -> Self {
        let panes = app.panes();
        let body = panes.body(pane);
        let is_focused = app.focused() == Focused::Pane(pane);

        Self {
            area: panes.area(pane),
            body,
            gutter_width: gutter_width.min(body.width.saturating_sub(1)),
            first: app.scrolls().first(pane),
            is_focused,
            is_extending: is_focused && app.is_extending(),
            position_line,
        }
    }
}

/// How the selection holds a row of a pane.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RowState {
    /// Whether the row shows as selected.
    pub is_selected: bool,

    /// Whether the row holds the position, which shows over the selection.
    pub holds_position: bool,
}

/// A change ID as the panes show it: its first characters, with the shortest prefix that names its commit highlighted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChangeLabel<'a> {
    pub id: &'a ChangeId,

    /// The length of the shortest prefix of the ID that names the commit, or 0 for a commit that the stack lacks.
    pub prefix_len: usize,
}

impl<'a> ChangeLabel<'a> {
    /// The characters of the ID that the panes show, split into the prefix that names the commit and the rest.
    pub fn shown(self) -> (&'a str, &'a str) {
        let id: &str = self.id.as_ref();
        let shown = &id[..id.len().min(CHANGE_ID_LEN.max(self.prefix_len))];

        shown.split_at(self.prefix_len.min(shown.len()))
    }
}

/// A piece of a text, and what it is, by which the view styles it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Piece<'a, K> {
    pub text: Cow<'a, str>,
    pub kind: K,
}

impl<'a, K> Piece<'a, K> {
    pub(crate) fn new(text: impl Into<Cow<'a, str>>, kind: K) -> Self {
        Self {
            text: text.into(),
            kind,
        }
    }
}

/// A line of a comment's text that a pane shows under what the comment is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PaneComment<'a> {
    pub comment: &'a Comment,

    /// The index of the line of the comment's text that the pane's line shows. A yanked comment shows only its first.
    pub line: u32,

    /// Whether this target is outdated in the review head.
    pub is_outdated: bool,

    /// Whether this row refers to the body displayed at the first target.
    pub is_reference: bool,

    /// Whether the open comments list selects the comment.
    pub is_selected: bool,

    /// Whether the comment is the one that the next `cd` deletes.
    pub is_next_deleted: bool,
}

impl<'a> PaneComment<'a> {
    /// The line `line` of the text of the comment `id` of `app`, as a pane shows it, or `None` for a comment that is
    /// gone.
    pub(crate) fn new(app: &'a App, id: CommentId, line: u32) -> Option<Self> {
        Self::at(app, app.comments().first_target(id)?, line)
    }

    pub(crate) fn at(app: &'a App, target: crate::app::TargetId, line: u32) -> Option<Self> {
        let id = target.comment;
        Some(Self {
            comment: app.comments().get(id)?,
            line,
            is_outdated: app.comment_target_outdated(target),
            is_reference: app.comments().first_target(id) != Some(target),
            is_selected: app.list().is_some_and(|list| list.selected_comments().contains(&id)),
            is_next_deleted: app.next_deleted() == Some(id),
        })
    }
}

/// How many characters of a change ID the app shows, unless its shortest unique prefix is longer.
pub(crate) const CHANGE_ID_LEN: usize = 4;
