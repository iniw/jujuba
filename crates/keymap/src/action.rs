use crossterm::event::KeyEvent;

/// What the user asks the app to do.
///
/// The movements and the actions on the selection mean the same at every level of the review tree. While a list is
/// open, they apply to its items instead.
///
/// The app says whether an action applies in its state, which decides what a key means.
/// [`ModeStack::press`](crate::ModeStack::press) returns the action of a key without making the action's mode change,
/// which the app makes as it carries the action out, so that an action that the app refuses changes no mode.
///
/// The message of each variant that a table binds is its label in the menus and in the hints of the text inputs, except
/// for [`OpenMenu`](Self::OpenMenu), [`OpenList`](Self::OpenList) and [`OpenPicker`](Self::OpenPicker), whose labels
/// are those of what they open.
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

    /// Scrolls the pane with the focus down by one line, without moving the selection, which may leave the view:
    /// the next key that moves the selection brings the pane back to it.
    #[strum(message = "Scroll down")]
    ScrollDown,

    /// Scrolls the pane with the focus up by one line, without moving the selection, which may leave the view: the
    /// next key that moves the selection brings the pane back to it.
    #[strum(message = "Scroll up")]
    ScrollUp,

    /// Scrolls the text of the Diff pane one column to the left.
    #[strum(message = "Scroll left")]
    ScrollLeft,

    /// Scrolls the text of the Diff pane one column to the right.
    #[strum(message = "Scroll right")]
    ScrollRight,

    /// Scrolls the pane with the focus down by half its height, and moves the selection's head down as many lines, so
    /// that it stays on its screen row and lands on what the pane shows there, at the selection's level. Where the pane
    /// can't scroll further, the head still moves, as far as the last item. In extend mode, the move extends the
    /// selection, as `j` does.
    #[strum(message = "Half page down")]
    HalfPageDown,

    /// Scrolls the pane with the focus up by half its height, and moves the selection's head up as many lines, as
    /// [`HalfPageDown`](Self::HalfPageDown) moves it down.
    #[strum(message = "Half page up")]
    HalfPageUp,

    /// Scrolls the pane with the focus down by its height, without moving the selection, which may leave the view: the
    /// next key that moves the selection brings the pane back to it.
    #[strum(message = "Page down")]
    PageDown,

    /// Scrolls the pane with the focus up by its height, without moving the selection, which may leave the view: the
    /// next key that moves the selection brings the pane back to it.
    #[strum(message = "Page up")]
    PageUp,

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
    /// commit, or in a list, the next item. Marking also deletes the comments under what it marks that were sent to the
    /// agent, but not the open ones, and on a line or a token, it marks the whole hunk. It closes extend mode after a
    /// mark, because the next unreviewed node becomes the whole selection, and also after an unmark, so that `r` leaves
    /// the same mode either way.
    #[strum(message = "Toggle reviewed")]
    ToggleReviewed,

    /// Opens the comment editor on the comment at the selection's level that holds all of the selection, such as a
    /// comment on lines 3 to 5 while line 4 is selected, or a comment on a range of commits on one of them. If the user
    /// sent that comment to the agent, saving marks it open again, so that it goes to the agent with the next comments.
    /// Without one, opens the editor on a new comment on the selection, at its level.
    #[strum(message = "Comment")]
    Comment,

    /// Opens the file of the selection in the user's editor, at the selected line, when the file on disk is the version
    /// that the view shows.
    #[strum(message = "Open in $EDITOR")]
    OpenInEditor,

    /// Copies the selected comments of the comments list to the clipboard, as Markdown, and marks them sent once the
    /// clipboard has them.
    #[strum(message = "Yank and mark sent")]
    YankComments,

    /// Copies the comments that repeated presses of [`DeleteNearestComment`](Self::DeleteNearestComment)
    /// would delete to the clipboard, as Markdown, and marks them sent once the clipboard has them. So on a line, it
    /// yanks the comments on the line, on its tokens and on its hunk, and in the files pane, only the comments on the
    /// selected folder or files.
    #[strum(message = "Yank and mark sent")]
    YankCommentsOfSelection,

    /// Deletes the selected comments of the comments list, and closes extend mode, because the deleted comments can't
    /// stay a range of items.
    #[strum(message = "Delete")]
    DeleteComments,

    /// Deletes the nearest comment that the pane with the focus shows, among the levels that `h` and `l` move between
    /// there: one at the selection's level that touches the selection, or else one at the nearest level below that
    /// touches it, or else one at the nearest level above that holds all of the selection. So on a hunk, it deletes
    /// the comment on the hunk, and then the comments on its lines, one per press, and on a line without comments on
    /// it or its tokens, the comment on its hunk. The stack pane has one level, the commits, and the files pane one
    /// level, its rows, so there it deletes only the comments on the selected commits, or on the selected folder or
    /// files.
    #[strum(message = "Delete comment")]
    DeleteNearestComment,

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

    /// Opens extend mode, in which the selection is a range of nodes at the same level, and movements move its head.
    /// Extend mode closes when the focus moves to another pane or list, and the range stays selected.
    #[strum(message = "Extend")]
    Extend,

    /// Closes the innermost overlay. A menu shows the menu under it again, if any, the comment editor drops the
    /// changes to the comment, and the search prompt drops its query and keeps the last search.
    #[strum(message = "Close")]
    Close,

    /// Closes extend mode, and keeps the range selected.
    ///
    /// It is an action of its own rather than [`Close`](Self::Close), because the `?` menu lists the keys of extend
    /// mode with this action, and a key that means [`Close`](Self::Close) there would close the `?` menu instead.
    #[strum(message = "Close")]
    StopExtending,

    /// Leaves the innermost list, which returns to where the user was when it opened: the selection, the panel and the
    /// list's place from then, and the list under it, if it opened over one. In the tree, where there is no list to
    /// leave, it shows the full commit again instead of a version of it.
    ///
    /// It is an action of its own rather than [`Close`](Self::Close), because the `?` menu, which `esc` closes, lists
    /// what `esc` means under it, which is this action, and that applies only where there is something to leave.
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

    /// Scrolls the pane with the focus so that the selection's head starts at its top, as far as the pane scrolls.
    #[strum(message = "Selection to top")]
    AlignTop,

    /// Scrolls the pane with the focus so that the selection's head is in its middle, as far as the pane scrolls.
    #[strum(message = "Selection to middle")]
    AlignMiddle,

    /// Scrolls the pane with the focus so that the selection's head ends at its bottom, as far as the pane scrolls.
    #[strum(message = "Selection to bottom")]
    AlignBottom,

    /// Opens `menu` on top of the open menus, if any.
    OpenMenu(crate::Menu),

    /// Opens the list over the open list, or in its place when it is the same list, which opens again. It opens at the
    /// item that it was left on, or the nearest one. The evolution list opens at the version that the panes show, if
    /// they show one.
    OpenList(crate::ListKind),

    /// Leaves every list, and gives the keys to the pane of the selection's depth, with the selection on the list's
    /// selected items. From the evolution list, the panes keep showing the version of the list's entry, and from the
    /// unreviewed list, whose items are the full commit's, they show the full commit.
    #[strum(message = "Go to items")]
    GoToItems,

    /// Starts a new search: opens an empty search prompt, which searches as the user types, fuzzily, what the pane
    /// with the focus shows. That is the rows of the open list, or else the descriptions of the commits in the stack
    /// pane, the paths in the files pane, or the lines that the diff pane shows.
    #[strum(message = "Search")]
    OpenSearchPrompt,

    /// Closes the search prompt, and opens the list of the matches of its query: at the best-ranked match of a
    /// fuzzy search, or at the first match at or after the selection of a regex search. An empty query closes the
    /// prompt as `esc` does, and keeps the last search.
    #[strum(message = "Search")]
    RunSearch,

    /// Switches the search prompt between a fuzzy search and a search by regex, and keeps the text of the query.
    #[strum(message = "Fuzzy ↔ regex")]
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

    /// Opens the comment in `$EDITOR`. The comment editor stays open, with the text from `$EDITOR`.
    #[strum(message = "Edit in $EDITOR")]
    EditExternally,

    /// Edits the text of the open text input, which is the comment editor, the search prompt or a picker's query,
    /// with this key.
    Input(KeyEvent),

    /// Cycles the diff pane through auto, inline and split.
    #[strum(message = "Split mode")]
    CycleSplitMode,

    /// Switches the files pane between a file tree and a flat list.
    #[strum(message = "File layout")]
    ToggleFileTree,

    /// Collapses or expands the files pane.
    #[strum(message = "Files pane")]
    ToggleFilesPane,

    /// Collapses or expands the stack pane, with the list panel under it.
    #[strum(message = "Stack pane")]
    ToggleStackPane,

    /// Stops jujuba as ctrl-z stops a program in a shell, until the shell's `fg` continues it.
    #[strum(message = "Suspend")]
    Suspend,

    /// Quits jujuba.
    #[strum(message = "Quit")]
    Quit,
}

impl Action {
    /// The group of the action, by which the `?` menu orders its rows.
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
            | Self::HalfPageDown
            | Self::HalfPageUp
            | Self::Extend => Group::Moving,

            Self::ToggleReviewed | Self::Undo | Self::Redo | Self::OpenPicker(_) => Group::Reviewing,

            Self::OpenMenu(crate::Menu::Comments)
            | Self::Comment
            | Self::YankComments
            | Self::YankCommentsOfSelection
            | Self::DeleteComments
            | Self::DeleteNearestComment
            | Self::SaveComment
            | Self::InsertNewline
            | Self::EditExternally => Group::Comments,

            Self::OpenMenu(crate::Menu::Lists)
            | Self::OpenList(_)
            | Self::GoToItems
            | Self::OpenSearchPrompt
            | Self::RunSearch
            | Self::ToggleSearchKind => Group::Lists,

            Self::OpenView
            | Self::OpenMenu(crate::Menu::Settings | crate::Menu::Panes)
            | Self::OpenFolder
            | Self::CloseFolder
            | Self::OpenInEditor
            | Self::OlderVersion
            | Self::NewerVersion
            | Self::ReviewedVersion
            | Self::FullCommit
            | Self::ScrollDown
            | Self::ScrollUp
            | Self::ScrollLeft
            | Self::ScrollRight
            | Self::PageDown
            | Self::PageUp
            | Self::AlignTop
            | Self::AlignMiddle
            | Self::AlignBottom
            | Self::CycleDiffMode
            | Self::CycleSplitMode
            | Self::ToggleFileTree
            | Self::ToggleFilesPane
            | Self::ToggleStackPane => Group::View,

            Self::Close
            | Self::StopExtending
            | Self::Leave
            | Self::OpenMenu(crate::Menu::Keymaps)
            | Self::Pick
            | Self::Input(_)
            | Self::Suspend
            | Self::Quit => Group::General,
        }
    }

    /// Where the `?` menu lists the action: the actions by group, then the keys that open more keys, which are the
    /// menus and view mode, by group, so that they read as one block, then the other general actions, such as
    /// suspending, and quitting last.
    pub(crate) fn keymaps_place(self) -> (u8, Group) {
        let block = match (self, self.group()) {
            (Self::OpenMenu(_) | Self::OpenView, _) => 1,
            (Self::Quit, _) => 3,
            (_, Group::General) => 2,
            _ => 0,
        };

        (block, self.group())
    }
}

/// A kind of action, in the order in which the `?` menu lists them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Group {
    /// Moving the selection, or the cursor of a list.
    Moving,

    /// Marking what is reviewed, undoing it, and choosing what to review.
    Reviewing,

    Comments,

    /// The lists and the search.
    Lists,

    /// What the panes show and how.
    View,

    /// Closing, the `?` menu and quitting.
    General,
}
