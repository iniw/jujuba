use std::borrow::Cow;

use crossterm::event::KeyCode;
use strum::EnumMessage;

use crate::{Action, Alignment, Key, ListKind, Menu, Picker, VerticalDirection};

#[cfg(test)]
mod tests;

/// A table of [`Binding`]s: the keys of a mode, or keys that several modes share.
///
/// A mode looks a key up in its tables in order, as [`ModeStack`](crate::ModeStack) lists them, and the key means the
/// first of its actions that applies in the app's state. So the menus and the hints leave out a key whose actions
/// don't apply, and pressing it is [`Unavailable`](crate::Pressed::Unavailable).
#[derive(Clone, Copy, Debug, PartialEq, Eq, strum::EnumIter)]
pub enum Table {
    /// The keys of the panes and of the lists, which share the movements and act on what the keys move.
    PanesAndLists,

    /// The keys of extend mode, over those of the panes and the lists.
    Extend,

    ListsMenu,

    /// The keys of the comments menu, which act on the comments of the panes' selection.
    CommentsMenu,

    /// The settings of the pane with the focus, and the panes menu.
    SettingsMenu,

    /// The keys that show and hide the panes.
    PanesMenu,

    /// The keys of every menu.
    Menus,

    /// The keys of view mode, which [`Action::OpenView`] describes.
    View,

    CommentEditor,
    SearchPrompt,

    /// The keys of the pickers of workspaces, branches, the base and the head.
    Pickers,

    /// The keys that apply in every mode but the comment editor, where quitting would lose the draft.
    Global,
}

impl Table {
    /// The bindings of this table, in the order that the menus and the hints list them.
    pub fn bindings(self) -> &'static [Binding] {
        match self {
            Self::PanesAndLists => PANES_AND_LISTS,
            Self::Extend => EXTEND,
            Self::ListsMenu => LISTS_MENU,
            Self::CommentsMenu => COMMENTS_MENU,
            Self::SettingsMenu => SETTINGS_MENU,
            Self::PanesMenu => PANES_MENU,
            Self::Menus => MENUS,
            Self::View => VIEW,
            Self::CommentEditor => COMMENT_EDITOR,
            Self::SearchPrompt => SEARCH_PROMPT,
            Self::Pickers => PICKERS,
            Self::Global => GLOBAL,
        }
    }

    /// The rows of the table's panel, one per action that applies, in the order of the table.
    pub fn rows(self, applies: impl Fn(Action) -> bool) -> Vec<MenuRow> {
        MenuRow::rows(self.bindings(), applies)
    }

    /// The rows that the header of a text input's panel hints: those of [`rows`](Self::rows) but the row of
    /// [`Action::Suspend`], which works in every mode.
    pub fn hints(self, applies: impl Fn(Action) -> bool) -> Vec<MenuRow> {
        self.rows(|action| action != Action::Suspend && applies(action))
    }
}

/// A key and the actions that it means in a [`Table`], of which the first that applies runs.
#[derive(Clone, Copy, Debug)]
pub struct Binding {
    pub key: Key,

    /// The actions, in the order in which the key tries them.
    pub actions: &'static [Action],
}

impl Binding {
    /// The first of the actions that `applies` accepts, if any.
    pub fn action(&self, applies: impl Fn(Action) -> bool) -> Option<Action> {
        self.actions.iter().copied().find(|&action| applies(action))
    }

    const fn new(key: Key, actions: &'static [Action]) -> Self {
        Self { key, actions }
    }
}

/// A row of a menu or of the hints of a text input: an action and the keys that mean it, such as `j` and `down` for
/// [`Action::Next`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuRow {
    /// The keys, in the order of the tables.
    pub keys: Vec<Key>,

    pub action: Action,
}

impl MenuRow {
    /// The label of the action, for the menus and the hints. A key that opens a menu shows the menu's name
    /// with an ellipsis, such as `Lists…`.
    pub fn label(&self) -> Cow<'static, str> {
        let scroll = |direction, faster| {
            let pace = if faster { " faster" } else { "" };
            Cow::Owned(format!("Scroll {direction}{pace}"))
        };
        match self.action {
            Action::ScrollRows(rows) => scroll(if rows < 0 { "up" } else { "down" }, rows.unsigned_abs() > 1),
            Action::ScrollColumns(columns) => {
                scroll(if columns < 0 { "left" } else { "right" }, columns.unsigned_abs() > 1)
            }
            Action::ScrollPage(direction) => Cow::Owned(format!("Page {direction}")),
            Action::MoveHalfPage(direction) => Cow::Owned(format!("Half page {direction}")),
            Action::Align(alignment) => Cow::Owned(format!("Selection to {alignment}")),
            Action::OpenMenu(menu) => Cow::Owned(format!("{}…", menu.label())),
            Action::OpenList(list) => Cow::Borrowed(list.label()),
            Action::OpenPicker(picker) => Cow::Borrowed(picker.label()),
            action => Cow::Borrowed(
                action
                    .get_message()
                    .unwrap_or_else(|| panic!("{action:?}, which a table binds, has no message")),
            ),
        }
    }

    /// The rows of `bindings`, one per action that a key means, in the order of `bindings`. A key means the first of
    /// the actions of its first binding that `applies` accepts, as [`ModeStack`](crate::ModeStack) looks it up, and a
    /// key that means nothing has no row.
    pub(crate) fn rows<'a>(
        bindings: impl IntoIterator<Item = &'a Binding>,
        applies: impl Fn(Action) -> bool,
    ) -> Vec<Self> {
        let mut rows: Vec<Self> = Vec::new();
        for binding in bindings {
            if rows.iter().any(|row| row.keys.contains(&binding.key)) {
                continue;
            }
            let Some(action) = binding.action(&applies) else {
                continue;
            };
            match rows.iter_mut().find(|row| row.action == action) {
                Some(row) => row.keys.push(binding.key),
                None => rows.push(Self {
                    keys: vec![binding.key],
                    action,
                }),
            }
        }

        rows
    }
}

static PANES_AND_LISTS: &[Binding] = &[
    Binding::new(Key::char('j'), &[Action::Next]),
    Binding::new(Key::plain(KeyCode::Down), &[Action::Next]),
    Binding::new(Key::char('k'), &[Action::Previous]),
    Binding::new(Key::plain(KeyCode::Up), &[Action::Previous]),
    Binding::new(Key::char('h'), &[Action::Parent]),
    Binding::new(Key::char('l'), &[Action::Child]),
    Binding::new(Key::char('H'), &[Action::Root]),
    Binding::new(Key::char('L'), &[Action::Position]),
    Binding::new(Key::char('%'), &[Action::SelectLevel]),
    Binding::new(Key::char('v'), &[Action::Extend]),
    Binding::new(Key::char('r'), &[Action::ToggleReviewed]),
    Binding::new(Key::char('u'), &[Action::Undo]),
    Binding::new(Key::char('U'), &[Action::Redo]),
    Binding::new(Key::char('c'), &[Action::OpenMenu(Menu::Comments), Action::EditComment]),
    Binding::new(Key::char('y'), &[Action::YankComments]),
    Binding::new(Key::char('d'), &[Action::DeleteComments]),
    Binding::new(Key::plain(KeyCode::Enter), &[Action::OpenFolder, Action::GoToItems]),
    Binding::new(Key::plain(KeyCode::Backspace), &[Action::CloseFolder]),
    Binding::new(Key::plain(KeyCode::Esc), &[Action::Leave]),
    Binding::new(Key::char('o'), &[Action::OpenInEditor]),
    Binding::new(Key::char('['), &[Action::OlderVersion]),
    Binding::new(Key::char(']'), &[Action::NewerVersion]),
    Binding::new(Key::char('{'), &[Action::ReviewedVersion]),
    Binding::new(Key::char('}'), &[Action::FullCommit]),
    Binding::new(Key::char('/'), &[Action::OpenSearchPrompt]),
    Binding::new(Key::char('s'), &[Action::OpenMenu(Menu::Lists)]),
    Binding::new(Key::char('z'), &[Action::OpenView]),
    Binding::new(Key::char(' '), &[Action::OpenMenu(Menu::Settings)]),
    Binding::new(Key::char('?'), &[Action::OpenMenu(Menu::Keymaps)]),
    Binding::new(Key::char('q'), &[Action::Quit]),
];

static EXTEND: &[Binding] = &[
    Binding::new(Key::plain(KeyCode::Esc), &[Action::StopExtending]),
    Binding::new(Key::char('v'), &[Action::StopExtending]),
];

static LISTS_MENU: &[Binding] = &[
    Binding::new(Key::char('u'), &[Action::OpenList(ListKind::Unreviewed)]),
    Binding::new(Key::char('c'), &[Action::OpenList(ListKind::Comments)]),
    Binding::new(Key::char('e'), &[Action::OpenList(ListKind::Evolution)]),
    Binding::new(Key::char('/'), &[Action::OpenList(ListKind::Search)]),
];

static COMMENTS_MENU: &[Binding] = &[
    Binding::new(Key::char('y'), &[Action::YankCommentsOfSelection]),
    Binding::new(Key::char('d'), &[Action::DeleteNearestComment]),
    Binding::new(Key::char('c'), &[Action::Comment]),
];

/// A pane that hides can't keep its toggle in the settings, which only show the settings of the pane with the focus,
/// so the settings open the panes menu.
static SETTINGS_MENU: &[Binding] = &[
    Binding::new(Key::char('b'), &[Action::OpenPicker(Picker::Base)]),
    Binding::new(Key::char('h'), &[Action::OpenPicker(Picker::Head)]),
    Binding::new(Key::char('B'), &[Action::OpenPicker(Picker::Branch)]),
    Binding::new(Key::char('w'), &[Action::OpenPicker(Picker::Workspace)]),
    Binding::new(Key::char('t'), &[Action::ToggleFileTree]),
    Binding::new(Key::char('d'), &[Action::CycleDiffMode]),
    Binding::new(Key::char('v'), &[Action::CycleSplitMode]),
    Binding::new(Key::char('p'), &[Action::OpenMenu(Menu::Panes)]),
];

static PANES_MENU: &[Binding] = &[
    Binding::new(Key::char('s'), &[Action::ToggleStackPane]),
    Binding::new(Key::char('f'), &[Action::ToggleFilesPane]),
];

static MENUS: &[Binding] = &[Binding::new(Key::plain(KeyCode::Esc), &[Action::Close])];

static VIEW: &[Binding] = &[
    Binding::new(Key::char('j'), &[Action::ScrollRows(1)]),
    Binding::new(Key::char('k'), &[Action::ScrollRows(-1)]),
    Binding::new(Key::char('h'), &[Action::ScrollColumns(-1)]),
    Binding::new(Key::char('l'), &[Action::ScrollColumns(1)]),
    Binding::new(Key::char('J'), &[Action::ScrollRows(5)]),
    Binding::new(Key::char('K'), &[Action::ScrollRows(-5)]),
    Binding::new(Key::char('H'), &[Action::ScrollColumns(-8)]),
    Binding::new(Key::char('L'), &[Action::ScrollColumns(8)]),
    Binding::new(Key::char('d'), &[Action::MoveHalfPage(VerticalDirection::Down)]),
    Binding::new(Key::char('u'), &[Action::MoveHalfPage(VerticalDirection::Up)]),
    Binding::new(
        Key::plain(KeyCode::PageDown),
        &[Action::ScrollPage(VerticalDirection::Down)],
    ),
    Binding::new(
        Key::plain(KeyCode::PageUp),
        &[Action::ScrollPage(VerticalDirection::Up)],
    ),
    Binding::new(Key::char('g'), &[Action::First]),
    Binding::new(Key::char('e'), &[Action::Last]),
    Binding::new(Key::char('t'), &[Action::Align(Alignment::Top)]),
    Binding::new(Key::char('z'), &[Action::Align(Alignment::Middle)]),
    Binding::new(Key::char('b'), &[Action::Align(Alignment::Bottom)]),
    Binding::new(Key::plain(KeyCode::Esc), &[Action::Close]),
];

/// `enter` saves, and the keys of a newline are those that terminals send for shift-enter: shift-enter where the
/// terminal reports it, and otherwise alt-enter or ctrl-j. The other keys edit the text, such as the keys of readline.
static COMMENT_EDITOR: &[Binding] = &[
    Binding::new(Key::plain(KeyCode::Enter), &[Action::SaveComment]),
    Binding::new(Key::shift(KeyCode::Enter), &[Action::InsertNewline]),
    Binding::new(Key::alt(KeyCode::Enter), &[Action::InsertNewline]),
    Binding::new(Key::ctrl('j'), &[Action::InsertNewline]),
    Binding::new(Key::plain(KeyCode::Esc), &[Action::Close]),
    Binding::new(Key::ctrl('g'), &[Action::EditExternally]),
    // The editor leaves out the global keys, whose ctrl-c would lose the draft, but suspending keeps it.
    Binding::new(Key::ctrl('z'), &[Action::Suspend]),
];

static SEARCH_PROMPT: &[Binding] = &[
    Binding::new(Key::plain(KeyCode::Enter), &[Action::RunSearch]),
    Binding::new(Key::ctrl('r'), &[Action::ToggleSearchKind]),
    Binding::new(Key::plain(KeyCode::Esc), &[Action::Close]),
];

static PICKERS: &[Binding] = &[
    Binding::new(Key::plain(KeyCode::Down), &[Action::Next]),
    Binding::new(Key::ctrl('n'), &[Action::Next]),
    Binding::new(Key::plain(KeyCode::Up), &[Action::Previous]),
    Binding::new(Key::ctrl('p'), &[Action::Previous]),
    Binding::new(Key::plain(KeyCode::Enter), &[Action::Pick]),
    Binding::new(Key::plain(KeyCode::Esc), &[Action::Close]),
];

static GLOBAL: &[Binding] = &[
    Binding::new(Key::ctrl('z'), &[Action::Suspend]),
    Binding::new(Key::ctrl('c'), &[Action::Quit]),
];
