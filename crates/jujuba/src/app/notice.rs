//! The notices: short messages that the statusline shows for a few seconds. Every notice is here, in the enum of its
//! level.

use std::{fmt, time::Duration};

use itertools::Itertools as _;
use keymap::Key;
use model::{DiffMode, RepoPath};

use crate::app::{
    App, Effect, ErrorChain, MIN_SPLIT_WIDTH,
    availability::{Place, Unavailability},
    editor::TargetError,
    marks::MarkCount,
    open::OpenInEditorError,
};
use crate::view::plural;

/// A message for the user, at one of three levels.
#[derive(derive_more::Display, derive_more::From)]
pub(crate) enum Notice {
    #[from]
    Info(Info),

    #[from]
    Warning(Warning),

    /// Something failed, such as the clipboard or the store, with the error's chain of causes.
    Error(String),
}

impl Notice {
    /// The level of the notice: a notice only replaces one of its level or a lower one.
    fn level(&self) -> u8 {
        match self {
            Self::Info(_) => 0,
            Self::Warning(_) => 1,
            Self::Error(_) => 2,
        }
    }
}

/// What an action did, when the screen doesn't show it on its own.
pub(crate) enum Info {
    /// The app reviews another workspace, with this name.
    Switched(String),

    /// A movement went past the last or the first node of what this names, such as the stack or a hunk, and came back
    /// at the other end.
    Wrapped(&'static str),

    Emptied(Emptied),

    /// A reload turned descriptions and hunks that were reviewed into unreviewed.
    Unreviewed(MarkCount),

    /// This many comments went to the clipboard, and are sent.
    Yanked(usize),

    Deleted(usize),

    /// `r` marked what it marks reviewed and deleted this many sent comments under it, after which nothing is left to
    /// review if `emptied`.
    DeletedSent {
        count: usize,
        emptied: bool,
    },

    /// An undo reverted the action of this summary, such as "marking 2 hunks reviewed".
    Undid(String),

    Redid(String),
    DiffMode(DiffMode),
}

impl fmt::Display for Info {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Switched(workspace) => write!(f, "Reviewing the workspace {workspace}"),
            Self::Wrapped(around) => write!(f, "Wrapped around the {around}"),
            Self::Emptied(emptied) => write!(f, "{emptied}"),
            Self::Unreviewed(count) => {
                let them = if count.total() == 1 { "it" } else { "them" };
                write!(f, "{count} changed since your review · press `su` to review {them}")
            }
            Self::Yanked(count) => {
                let them = if *count == 1 { "it" } else { "them" };
                write!(f, "Yanked {} and marked {them} sent", plural(*count, "comment"))
            }
            Self::Deleted(count) => write!(f, "Deleted {}", plural(*count, "comment")),
            Self::DeletedSent { count, emptied } => {
                let reviewed = if *emptied {
                    Emptied::Review.to_string()
                } else {
                    "Reviewed".to_owned()
                };
                write!(f, "{reviewed} · deleted {}", plural(*count, "sent comment"))
            }
            Self::Undid(summary) => write!(f, "Undid {summary}"),
            Self::Redid(summary) => write!(f, "Redid {summary}"),
            Self::DiffMode(mode) => write!(f, "Diff mode: {mode}"),
        }
    }
}

/// What became empty: the review, which has nothing left to review, or the comments list, which has no comment left.
#[derive(Clone, Copy, derive_more::Display)]
pub(crate) enum Emptied {
    #[display("Nothing left to review")]
    Review,

    #[display("No comments left")]
    Comments,
}

/// Why the app didn't do what a key asked, because of the current state, such as what is selected or still loading.
#[derive(derive_more::Display)]
pub(crate) enum Warning {
    /// The open modes bind the key, but none of its actions applies in the app's state, for this reason.
    #[display("`{_0}` {_1}")]
    Unavailable(Key, Unavailability),

    /// The open modes bind the key to several actions, each of which works only in one of these places, and the key
    /// is in none of them.
    #[display("`{_0}` works only {}", _1.iter().join(" or "))]
    OnlyIn(Key, Vec<Place>),

    /// The open modes don't bind the key.
    #[display("`{_0}` isn't mapped · press `?` for the available mappings")]
    Unmapped(Key),

    /// The open menu or view mode doesn't bind the key, and its panel lists the keys that it binds.
    #[display("`{_0}` isn't mapped")]
    UnmappedInPanel(Key),

    #[display("The review is still loading")]
    ReviewLoading,

    #[display("The stack is still loading")]
    StackLoading,

    #[display("The selection is still loading")]
    SelectionLoading,

    #[display("The diffs of the selection are still loading")]
    DiffsLoading,

    #[display("The selection has nothing to review")]
    NothingToReview,

    #[display("The selection has no comments")]
    NoComments,

    #[display("Nothing to pick")]
    NothingToPick,

    #[display("Nothing to undo")]
    NothingToUndo,

    #[display("Nothing to redo")]
    NothingToRedo,

    #[display("The selection isn't in a folder")]
    NoFolder,

    #[display("No matches for “{_0}”")]
    NoMatches(String),

    #[display("The commit has no earlier versions")]
    NoEvolution,

    #[display("The evolution is still loading")]
    EvolutionLoading,

    #[display("The stack has no commits")]
    NoCommits,

    /// The diff pane is too narrow for side by side, so it shows the diff inline.
    #[display("Side by side needs {MIN_SPLIT_WIDTH} columns, so the diff shows inline")]
    TooNarrowToSplit,

    /// The file at this path is too large for this diff mode to highlight its words.
    #[display("Diff mode: {_0}, but {_1} is too large to highlight words")]
    TooLargeForWords(DiffMode, RepoPath),

    /// jj didn't record the root of the workspace of this name.
    #[display("jj didn't record where the workspace {_0} is")]
    UnknownWorkspace(String),

    CantComment(TargetError),
    CantOpen(OpenInEditorError),
}

/// A notice and until when it shows.
pub(super) struct ShownNotice {
    notice: Notice,
    until: std::time::Instant,
}

impl App {
    /// Shows `notice` in the statusline for a few seconds, unless a notice of a higher level shows.
    pub(super) fn notify(&mut self, notice: impl Into<Notice>) {
        let notice = notice.into();
        if self.notice().is_some_and(|shown| shown.level() > notice.level()) {
            return;
        }
        self.notice = Some(ShownNotice {
            notice,
            until: self.now.instant + NOTICE_DURATION,
        });
        self.effects.push(Effect::RedrawAfter(NOTICE_DURATION));
    }

    /// Drops the notice once its time is up, and returns whether it dropped one.
    pub(super) fn drop_expired_notice(&mut self) -> bool {
        let now = self.now.instant;

        self.notice.take_if(|shown| shown.until <= now).is_some()
    }

    /// Stops showing the notice that shows, if it is an info notice.
    pub(super) fn drop_info_notice(&mut self) {
        self.notice.take_if(|shown| matches!(shown.notice, Notice::Info(_)));
    }

    /// Shows `error` in the statusline for a few seconds.
    pub(super) fn report(&mut self, error: &dyn std::error::Error) {
        self.notify(Notice::Error(ErrorChain(error).to_string()));
    }

    /// The notice that shows now.
    pub(crate) fn notice(&self) -> Option<&Notice> {
        self.notice
            .as_ref()
            .filter(|shown| self.now.instant < shown.until)
            .map(|shown| &shown.notice)
    }
}

/// How long a notice shows.
const NOTICE_DURATION: Duration = Duration::from_secs(5);
