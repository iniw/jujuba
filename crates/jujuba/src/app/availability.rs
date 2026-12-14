//! Which [`Action`]s apply in the app's state, which decides what each key means, and why the others don't.
//!
//! Together with [`keymap`], this keeps key lookup, menu entries and input hints driven by one set of rules rather than
//! per-pane special cases.

use keymap::{Action, Menu};

use crate::app::App;

impl App {
    /// Whether `action` applies in the app's state: used by [`keymap::ModeStack::press`], input hints, and menus.
    pub(crate) fn applies(&self, action: Action) -> bool {
        match action {
            // `enter` opens items when a list is focused and falls back to `OpenFolder` in the panes.
            Action::GoToItems => self.list().is_some(),
            _ => self.availability(action).is_ok(),
        }
    }

    /// Whether `action` applies in the app's state, and if not, why.
    ///
    /// Boundary no-ops (such as `]` on the full commit, `esc` with nothing to leave, or folder keys outside a folder)
    /// are `Ok(())` and quietly do nothing when run; only genuine semantic blocks return `Err`. The hints and the `?`
    /// menu ask it for their keys on every frame, so each answer stays a constant-time check of the state (see
    /// [`super`]).
    pub(crate) fn availability(&self, action: Action) -> Result<(), Unavailability> {
        let shows_version = self.selection.entry().is_some();
        let in_list = self.list().is_some();
        let require = |condition: bool, reason| if condition { Ok(()) } else { Err(reason) };

        match action {
            Action::Next
            | Action::Previous
            | Action::First
            | Action::Last
            | Action::SelectLevel
            | Action::ScrollRows(_)
            | Action::ScrollColumns(_)
            | Action::ScrollPage(_)
            | Action::MoveHalfPage(_)
            | Action::Align(_)
            | Action::Extend
            | Action::StopExtending
            | Action::Close
            | Action::Leave
            | Action::GoToItems
            | Action::OpenFolder
            | Action::CloseFolder
            | Action::OpenInEditor
            | Action::Undo
            | Action::Redo
            | Action::OpenView
            | Action::OpenMenu(Menu::Keymaps | Menu::Lists | Menu::Settings)
            | Action::OpenList(_)
            | Action::OpenSearchPrompt
            | Action::RunSearch
            | Action::ToggleSearchKind
            | Action::OpenPicker(_)
            | Action::Pick
            | Action::SaveComment
            | Action::InsertNewline
            | Action::Input(_)
            | Action::ToggleFileTree
            | Action::CycleDiffMode
            | Action::CycleSplitMode
            | Action::Suspend
            | Action::Quit => Ok(()),

            Action::Parent | Action::Child | Action::Root | Action::Position => {
                require(!in_list, Unavailability::InList)
            }

            Action::ToggleReviewed => self.mark_scope().map(drop),
            Action::OpenMenu(Menu::Comments)
            | Action::Comment
            | Action::EditComment
            | Action::YankComments
            | Action::DeleteComment => require(!shows_version, Unavailability::CommentOnVersion),

            Action::OlderVersion | Action::NewerVersion | Action::ReviewedVersion | Action::FullCommit => {
                self.entries_availability()
            }
        }
    }
}

/// Why an action is blocked in the app's state, displayed directly in the statusline when the user presses its key.
#[derive(Clone, Copy, Debug, PartialEq, Eq, derive_more::Display)]
pub enum Unavailability {
    /// Pane navigation (`h`, `l`, `H`, `L`) while a list is focused.
    #[display("In a list · press `enter` to move in the panes")]
    InList,

    /// Marks belong to the full commit rather than a historical version of it.
    #[display("Can't mark a historical version · press `}}` for the full commit")]
    MarkOnVersion,

    /// Comments belong to the full commit rather than a historical version of it.
    #[display("Can't comment on a historical version · press `}}` for the full commit")]
    CommentOnVersion,

    /// Hunks of a combined diff across several commits belong to no single commit.
    #[display("Select one commit to mark hunks, or press `h` to mark files")]
    MarkMultipleCommitsInDiff,

    /// Combined diff hunks or comments on them selected from a list (where `h` is unavailable).
    #[display("Select one commit to mark hunks")]
    MarkMultipleCommitsInList,

    /// Versions belong to a single commit rather than a multi-commit range.
    #[display("Select one commit to browse its versions")]
    VersionsNeedOneCommit,
}
