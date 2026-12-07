//! Which actions apply in the app's state, which decides what each key means, and why the others don't.

use keymap::{Action, ListKind, Menu};

use crate::app::{App, Depth};

impl App {
    /// Whether `action` makes sense in the app's state, and if not, why: the keys, the hints of the text inputs and the
    /// `?` menu all ask it. It says whether the action has anything to act on here at all. When it applies but finds
    /// nothing to do right now, such as nothing to review, the action warns as it runs. The hints and the `?` menu ask
    /// it for their keys on every frame, so each answer is a cheap check of the state.
    ///
    /// Where several reasons hold, it gives the one about where the focus is before the one about what the panes show.
    pub(crate) fn availability(&self, action: Action) -> Result<(), Unavailability> {
        let shows_version = self.selection.entry().is_some();
        let list = self.list().map(|list| list.kind());
        let depth = self.selection.depth();
        let require = |condition: bool, reason| if condition { Ok(()) } else { Err(reason) };

        match action {
            Action::Next
            | Action::Previous
            | Action::First
            | Action::Last
            | Action::SelectLevel
            | Action::ScrollDown
            | Action::ScrollUp
            | Action::HalfPageDown
            | Action::HalfPageUp
            | Action::PageDown
            | Action::PageUp
            | Action::AlignTop
            | Action::AlignMiddle
            | Action::AlignBottom
            | Action::Extend
            | Action::StopExtending
            | Action::Close
            | Action::OpenView
            | Action::OpenMenu(Menu::Keymaps | Menu::Goto | Menu::Lists | Menu::Panes)
            | Action::OpenList(_)
            | Action::RunSearch
            | Action::ToggleSearchKind
            | Action::Pick
            | Action::SaveComment
            | Action::InsertNewline
            | Action::EditExternally
            | Action::Input(_)
            | Action::ToggleFilesPane
            | Action::ToggleStackPane
            | Action::Suspend
            | Action::Quit => Ok(()),

            Action::Parent | Action::Child | Action::Root | Action::Position | Action::OpenMenu(Menu::Settings) => {
                require(list.is_none(), Unavailability::Only(Place::Panes))
            }

            Action::ToggleReviewed => self.mark_scope().map(drop),
            Action::Undo | Action::Redo | Action::Comment => {
                require(!shows_version, Unavailability::Only(Place::FullCommit))
            }
            Action::OpenMenu(Menu::Comments) | Action::YankCommentsOfSelection | Action::DeleteNearestComment => {
                require(list.is_none(), Unavailability::Only(Place::Panes))?;
                require(!shows_version, Unavailability::Only(Place::FullCommit))
            }
            Action::YankComments | Action::DeleteComments => {
                require(
                    list == Some(ListKind::Comments),
                    Unavailability::Only(Place::CommentsList),
                )?;
                require(!shows_version, Unavailability::Only(Place::FullCommit))
            }

            Action::OpenFolder | Action::CloseFolder => require(
                list.is_none() && depth == Depth::Files,
                Unavailability::Only(Place::FilesPane),
            ),
            Action::OpenInEditor => require(
                list.is_some() || depth > Depth::Stack,
                Unavailability::Only(Place::Files),
            ),
            Action::GoToItems => require(list.is_some(), Unavailability::Only(Place::List)),
            Action::OpenSearchPrompt => require(list != Some(ListKind::Search), Unavailability::InSearchResults),
            Action::Leave => require(list.is_some() || shows_version, Unavailability::NothingToLeave),
            Action::OlderVersion => {
                self.entries_availability()?;
                require(self.older_entry().is_some(), Unavailability::NoOlderVersion)
            }
            Action::NewerVersion => {
                self.entries_availability()?;
                require(self.newer_entry().is_some(), Unavailability::NoNewerVersion)
            }
            Action::ReviewedVersion => self.entries_availability(),
            Action::FullCommit => {
                self.entries_availability()?;
                require(shows_version, Unavailability::Only(Place::Version))
            }

            Action::OpenPicker(_) => require(depth == Depth::Stack, Unavailability::Only(Place::StackPane)),
            Action::ToggleFileTree => require(depth == Depth::Files, Unavailability::Only(Place::FilesPane)),
            Action::CycleDiffMode | Action::ToggleSplit => {
                require(depth == Depth::Diff, Unavailability::Only(Place::DiffPane))
            }
        }
    }
}

/// Why an action doesn't apply in the app's state. It displays as what the statusline says after the key of the
/// action, such as "works only in the Files pane", which tells the user where the key works.
#[derive(Clone, Copy, Debug, PartialEq, Eq, derive_more::Display)]
pub(crate) enum Unavailability {
    /// The action works only in this place.
    #[display("works only {_0}")]
    Only(Place),

    /// A search of the matches of a search would only find them again.
    #[display("doesn't work in the Search list")]
    InSearchResults,

    /// No list is open, and the panes show the full commit.
    #[display("has nothing to leave")]
    NothingToLeave,

    /// The panes show the oldest version of the commit.
    #[display("has no older version to go to")]
    NoOlderVersion,

    /// The panes show the full commit, which is newer than all its versions.
    #[display("has no newer version to go to")]
    NoNewerVersion,

    /// An empty description shows a placeholder, which isn't something to review.
    #[display("has nothing to review in an empty description")]
    NothingToReviewInEmptyDescription,

    /// The stack is loaded and has no commits, so the selection is empty.
    #[display("has no commits to mark")]
    NoCommits,
}

/// Where an action works, as the statusline says it after "works only", such as "in the Files pane".
#[derive(Clone, Copy, Debug, PartialEq, Eq, derive_more::Display)]
pub(crate) enum Place {
    /// The settings of the stack pane, such as the pickers of the range under review, show only while it has the focus.
    #[display("in the Stack pane")]
    StackPane,

    /// The folders and the tree of files are those of the files pane.
    #[display("in the Files pane")]
    FilesPane,

    /// The settings of the diff pane, such as the diff mode, show only while it has the focus.
    #[display("in the Diff pane")]
    DiffPane,

    /// The stack pane selects commits, which have no file to open.
    #[display("on files")]
    Files,

    /// A list has one level, which its items are on, and no settings, which are those of the pane with the focus. The
    /// comments menu acts on the comments of the panes' selection.
    #[display("in the panes")]
    Panes,

    /// `y` and `d` only yank and delete in the comments list, which shows the comments, so that a stray key acts on
    /// nothing. The comments menu yanks and deletes the comments of the panes' selection.
    #[display("in the Comments list")]
    CommentsList,

    /// Marks and comments belong to the full commit, so the actions on them mean nothing on a version of it.
    #[display("on the full commit")]
    FullCommit,

    /// The action leaves a list for the items that its cursor selects.
    #[display("in a list")]
    List,

    /// The keys that walk the versions of a commit apply in the panes and in the unreviewed list, whose items are hunks
    /// and descriptions of one commit each.
    #[display("in the panes and the Unreviewed list")]
    PanesAndUnreviewedList,

    /// The selection is on several commits, or on none, and only one commit has versions to walk.
    #[display("on one commit")]
    OneCommit,

    /// The diff pane shows several commits, or none, and its nodes then belong to no one commit, so they have no
    /// marks.
    #[display("on one commit in the Diff pane")]
    OneCommitInDiffPane,

    /// The comments list lists comments rather than what they are on, and the items of the evolution list are versions,
    /// so neither has anything to mark.
    #[display("in the panes, the Unreviewed list and the Search list")]
    PanesUnreviewedListAndSearchResults,

    /// The panes already show the full commit.
    #[display("on a version")]
    Version,
}
