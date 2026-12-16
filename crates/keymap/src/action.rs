use crossterm::event::KeyEvent;

/// What the user asks the app to do.
///
/// Movements and selection actions mean the same thing at every level of the review tree rather than adding
/// level-specific shortcuts (see the [crate] docs). While a list is open, the same actions apply to its items
/// instead. Paired actions (such as [`Next`](Self::Next) with [`Previous`](Self::Previous), or [`Child`](Self::Child)
/// with [`Parent`](Self::Parent)) return to the prior state when applied in sequence, unless the first action was a
/// no-op or only scroll offset changed.
///
/// The app says whether an action applies in its state, which decides what a key means.
/// [`ModeStack::press`](crate::ModeStack::press) returns the action of a key without making the action's mode change,
/// which the app makes as it carries the action out, so that an action that the app refuses changes no mode.
///
/// Menus and hints use each bound variant's message as its label. Actions that open a menu, list or picker use its
/// name, and scroll and alignment actions use their parameters.
#[derive(Clone, Copy, Debug, PartialEq, Eq, strum::EnumMessage)]
pub enum Action {
    /// Selects the next node within the parent of the selection, and from the last one around to the first, but stops
    /// at the last one in extend mode. In a list, selects the next item, and in a picker, the next entry.
    #[strum(message = "Next")]
    Next,

    /// Selects the previous node within the parent of the selection, and from the first one around to the last, but
    /// stops at the first one in extend mode. In a list, selects the previous item, and in a picker, the
    /// previous entry.
    #[strum(message = "Previous")]
    Previous,

    /// Selects the parent of the selected node.
    #[strum(message = "Parent")]
    Parent,

    /// Selects the level below: the node there on the way to the position, or else the first child of the selected
    /// node.
    #[strum(message = "Child")]
    Child,

    /// Gives the keys to the stack pane, which selects the commits that hold the selection. The parts of the selection
    /// in the files and the diff pane stay, so that [`Position`](Self::Position) goes back to them.
    #[strum(message = "Back to commits")]
    Root,

    /// Selects the head's position in the deepest part of the selection, at that position's level. Pressing `l` until
    /// it reaches the position would select the same node.
    #[strum(message = "Back to position")]
    Position,

    /// Selects the first node at the level of the selection within its parent. In a list, selects the first
    /// item.
    #[strum(message = "Go to first")]
    First,

    /// Selects the last node at the level of the selection within its parent. In a list, selects the last
    /// item.
    #[strum(message = "Go to last")]
    Last,

    /// Selects every node at the selection's level within its parent in the tree, such as every commit at the commit
    /// level, and every item in a list.
    #[strum(message = "Select all")]
    SelectLevel,

    /// Scrolls the pane with the focus by this many rows, down for a positive number. The selection stays in place.
    ScrollRows(i32),

    /// Scrolls the Diff pane's text by this many columns, right for a positive number.
    ScrollColumns(i16),

    /// Scrolls the pane with the focus by its height. The selection stays in place.
    ScrollPage(VerticalDirection),

    /// Scrolls the pane with the focus by half its height and moves the selection's head by as many rows. The head
    /// can keep moving when the pane reaches either end. In extend mode, the move extends the selection.
    MoveHalfPage(VerticalDirection),

    /// Opens the selected folder of the files pane, which shows the rows inside it again. The selection stays on the
    /// folder.
    #[strum(message = "Open folder")]
    OpenFolder,

    /// Closes the innermost open folder of the files pane that holds the selection, which may be the selected folder,
    /// and selects it. A closed folder is one row, which hides the rows inside it.
    #[strum(message = "Close folder")]
    CloseFolder,

    /// Toggles whether everything under the selection is reviewed, and after marking it, selects the next unreviewed
    /// node at the same level in review order: from the oldest commit to the newest, and from top to bottom within a
    /// commit, or in a list, the next item. On a line or a token, it marks the whole hunk. It closes extend mode after a
    /// mark, because the next unreviewed node becomes the whole selection, and also after an unmark, so that `r` leaves
    /// the same mode either way.
    #[strum(message = "Toggle reviewed")]
    ToggleReviewed,

    /// Opens the comment editor on a new comment on the selection, at its level. Multiple comments can be written on
    /// the same item.
    #[strum(message = "Comment")]
    Comment,

    /// Opens the comment editor on the selected comment(s), one at a time: the selected comments of the comments list,
    /// or else the comments of the selection. Saving a yanked comment marks it open again.
    #[strum(message = "Edit comment")]
    EditComment,

    /// Opens the focused text at its cursor, or the selected file at the matching hunk or line in the working copy.
    #[strum(message = "Open in $EDITOR")]
    OpenInEditor,

    /// Copies the selected comments of the comments list, or else the comments of the selection that repeated presses
    /// of [`DeleteComment`](Self::DeleteComment) would delete, to the clipboard as Markdown, and marks them yanked
    /// once the clipboard has them.
    #[strum(message = "Yank comments")]
    YankComments,

    /// Deletes the selected comments of the comments list, or else the nearest comment that the pane with the focus
    /// shows, among the levels that `h` and `l` move between there: one at the selection's level that touches the
    /// selection, or else one at the nearest level below that touches it, or else one at the nearest level above that
    /// holds all of the selection. Closes extend mode.
    #[strum(message = "Delete comment")]
    DeleteComment,

    /// Undoes the last review action that isn't undone yet: a mark, a deletion, a yank or a saved comment. It goes back
    /// to where the action was taken, with the list that was open then and extend mode as it was there.
    #[strum(message = "Undo")]
    Undo,

    /// Redoes the last review action that [`Undo`](Self::Undo) undid, unless a review action came after the undo. It
    /// goes back to where the action left the user, with extend mode as it was there.
    #[strum(message = "Redo")]
    Redo,

    /// Switches every file to the next diff mode: semantic, then word, then line.
    #[strum(message = "Diff mode")]
    CycleDiffMode,

    /// Locks the selection's anchor on the focused pane or list so that movements extend the range. Extending ends
    /// when a verb acts on the selection or when focus moves to another pane or list, and the range stays selected.
    #[strum(message = "Extend")]
    Extend,

    /// Closes the innermost overlay. A menu shows the menu under it again, if any, the comment editor drops the
    /// changes to the comment, and the search prompt drops its query and keeps the last search.
    #[strum(message = "Close")]
    Close,

    /// Unlocks the selection's anchor, and keeps the range selected.
    ///
    /// It is an action of its own rather than [`Close`](Self::Close), because the `?` menu lists the extend keys with
    /// this action, and a key that means [`Close`](Self::Close) there would close the `?` menu instead.
    #[strum(message = "Stop extending")]
    StopExtending,

    /// Leaves the innermost list. Over another list, that list takes the keys and selects the item at its cursor again.
    /// Over the tree, it gives the keys to the pane of the list's item, as [`GoToItems`](Self::GoToItems) does. In the
    /// tree, where there is no list to leave, it shows the full commit again instead of a version of it.
    ///
    /// It is an action of its own rather than [`Close`](Self::Close), because the `?` menu, which `esc` closes, lists
    /// what `esc` means under it, which is this action. When there is nothing to leave, it quietly does nothing.
    #[strum(message = "Close")]
    Leave,

    /// Shows the version of the commit before the one that the panes show, from the full commit, which is the newest
    /// end, towards the oldest version. The first version before the full commit is the change since the user's review,
    /// if there is one, and that change leaves out the newest version when both show the same change.
    #[strum(message = "Older version")]
    OlderVersion,

    /// Shows the version of the commit after the one that the panes show, which ends at the full commit, as
    /// [`OlderVersion`](Self::OlderVersion) goes back.
    #[strum(message = "Newer version")]
    NewerVersion,

    /// Shows the version of the commit that the change since the user's review starts from: the version that the user
    /// last reviewed, or the oldest listed version when the user hasn't reviewed one or it isn't listed.
    #[strum(message = "Reviewed or first version")]
    ReviewedVersion,

    /// Shows the full commit instead of a version of it.
    #[strum(message = "Full commit")]
    FullCommit,

    /// Opens view mode, whose keys scroll the pane with the focus and align the selection in it. Only four of them move
    /// the selection: `d` and `u` move it with the half page that they scroll, and `g` and `e` select the first and
    /// the last node. It stays open until [`Close`](Self::Close).
    #[strum(message = "View…")]
    OpenView,

    /// Scrolls the pane with the focus to place the selection's head at the given alignment.
    Align(Alignment),

    /// Opens `menu` on top of the open menus, if any.
    OpenMenu(crate::Menu),

    /// Opens the list over the open list, or in its place when it is the same list, which opens again. It opens at the
    /// item that it was left on, or the nearest one.
    OpenList(crate::ListKind),

    /// Leaves every list, and gives the keys to the pane of the selection's depth, with the selection on the list's
    /// selected items.
    #[strum(message = "Go to items")]
    GoToItems,

    /// Starts a new search: opens an empty search prompt, which searches as the user types, as a regex, what the pane
    /// with the focus shows. That is the rows of the open list (or the current search's scope when the search list
    /// itself is open), or else the descriptions of the commits in the stack pane, the paths in the files pane, or the
    /// lines that the diff pane shows.
    #[strum(message = "Search")]
    OpenSearchPrompt,

    /// Closes the search prompt, and opens the list of the matches of its query: at the best-ranked match of a
    /// fuzzy search, or at the first match at or after the selection of a regex search. An empty query closes the
    /// prompt as `esc` does, and keeps the last search.
    #[strum(message = "Search")]
    RunSearch,

    /// Switches the search prompt between a search by regex and a fuzzy search, and keeps the text of the query.
    #[strum(message = "Regex ↔ fuzzy")]
    ToggleSearchKind,

    /// Opens the picker, with an empty query.
    OpenPicker(crate::Picker),

    /// Opens the selected entry of the picker, or sets the typed revset in the picker of the base or the head, and
    /// closes the picker. It also closes every open list and extend mode, because the tree's selection moves to the
    /// opened entry, or to the new range.
    #[strum(message = "Pick")]
    Pick,

    /// Saves the comment, and closes the comment editor.
    #[strum(message = "Save")]
    SaveComment,

    /// Starts a new line in the comment editor.
    #[strum(message = "Newline")]
    InsertNewline,

    /// Edits the text of the open text input, which is the comment editor, the search prompt or a picker's query,
    /// with this key.
    Input(KeyEvent),

    /// Cycles the diff pane through auto, inline and split.
    #[strum(message = "Split mode")]
    CycleSplitMode,

    /// Toggles soft wrapping of long lines in the diff pane.
    #[strum(message = "Wrap")]
    ToggleWrap,

    /// Switches the files pane between a file tree and a flat list.
    #[strum(message = "File layout")]
    ToggleFileTree,

    /// Stops jujuba as ctrl-z stops a program in a shell, until the shell's `fg` continues it.
    #[strum(message = "Suspend")]
    Suspend,

    /// Quits jujuba.
    #[strum(message = "Quit")]
    Quit,
}

impl Action {
    /// The category of the action in the `?` keymaps menu.
    pub fn group(self) -> Group {
        match self {
            Self::Next
            | Self::Previous
            | Self::Parent
            | Self::Child
            | Self::Root
            | Self::Position
            | Self::First
            | Self::Last
            | Self::SelectLevel
            | Self::MoveHalfPage(_)
            | Self::Extend
            | Self::StopExtending
            | Self::OpenFolder
            | Self::GoToItems
            | Self::CloseFolder => Group::Movement,

            Self::ToggleReviewed
            | Self::Undo
            | Self::Redo
            | Self::OpenMenu(crate::Menu::Comments)
            | Self::Comment
            | Self::EditComment
            | Self::YankComments
            | Self::DeleteComment
            | Self::SaveComment
            | Self::InsertNewline
            | Self::OpenInEditor => Group::Review,

            Self::OlderVersion | Self::NewerVersion | Self::ReviewedVersion | Self::FullCommit => Group::Versions,

            Self::OpenMenu(crate::Menu::Lists)
            | Self::OpenList(_)
            | Self::OpenSearchPrompt
            | Self::RunSearch
            | Self::ToggleSearchKind => Group::Lists,

            Self::OpenView
            | Self::OpenMenu(crate::Menu::Settings)
            | Self::OpenPicker(_)
            | Self::ScrollRows(_)
            | Self::ScrollColumns(_)
            | Self::ScrollPage(_)
            | Self::Align(_)
            | Self::CycleDiffMode
            | Self::CycleSplitMode
            | Self::ToggleWrap
            | Self::ToggleFileTree => Group::View,

            Self::Close
            | Self::Leave
            | Self::OpenMenu(crate::Menu::Keymaps)
            | Self::Pick
            | Self::Input(_)
            | Self::Suspend
            | Self::Quit => Group::General,
        }
    }
}

/// The direction of a page scroll.
#[derive(Clone, Copy, Debug, PartialEq, Eq, strum::Display)]
#[strum(serialize_all = "lowercase")]
pub enum VerticalDirection {
    Up,
    Down,
}

impl VerticalDirection {
    /// The signed offset for moving this many rows in the direction.
    pub fn row_offset(self, rows: u16) -> i32 {
        match self {
            Self::Up => -i32::from(rows),
            Self::Down => i32::from(rows),
        }
    }
}

/// Where the pane places the selection's head after scrolling.
#[derive(Clone, Copy, Debug, PartialEq, Eq, strum::Display)]
#[strum(serialize_all = "lowercase")]
pub enum Alignment {
    Top,
    Middle,
    Bottom,
}

/// A category of actions in the `?` keymaps menu, in the order in which its sections appear.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, strum::IntoStaticStr)]
pub enum Group {
    /// Moving the selection, or the cursor of a list.
    Movement,

    /// Marking what is reviewed, undoing it, commenting, and opening in `$EDITOR`.
    Review,

    /// Walking the evolution versions of a commit.
    Versions,

    /// The lists and the search.
    Lists,

    /// Scrolling, view options, and settings.
    View,

    /// Closing, the `?` menu, suspending, and quitting.
    General,
}

impl Group {
    /// The heading that the `?` menu draws above the section's rows.
    pub fn title(self) -> &'static str {
        self.into()
    }
}
