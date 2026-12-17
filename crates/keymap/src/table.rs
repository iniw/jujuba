use std::borrow::Cow;

use crossterm::event::KeyCode;
use strum::EnumMessage;

use crate::{Action, Alignment, Key, ListKind, Menu, Picker, VerticalDirection};

#[cfg(test)]
mod tests;

/// A table of [`Binding`]s: the keys of a mode, or keys that several modes share.
///
/// A mode looks a key up in its tables in order, as [`ModeStack`](crate::ModeStack) lists them, and the key means the
/// first of its actions that applies in the app's state. Pressing a key whose actions don't apply is
/// [`Unavailable`](crate::Pressed::Unavailable); input hints leave such keys out, while menus keep them visible with
/// `available: false` so they stay discoverable.
#[derive(Clone, Copy, Debug, PartialEq, Eq, strum::EnumIter)]
pub enum Table {
    /// The keys of the panes and of the lists, which share the movements and act on what the keys move.
    PanesAndLists,

    /// The keys that unlock the selection's anchor while extending, over those of the panes and the lists.
    Extend,

    ListsMenu,

    /// The keys of the comments menu, which act on the comments of the selection or of the comments list.
    CommentsMenu,

    /// The settings of the app.
    SettingsMenu,

    /// The keys of every menu.
    Menus,

    /// The keys of view mode, which [`Action::OpenView`] describes.
    View,

    CommentEditor,
    SearchPrompt,

    /// The keys of the pickers of workspaces, branches, the base and the head.
    Pickers,

    /// The keys shared by all text inputs.
    TextInput,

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
            Self::Menus => MENUS,
            Self::View => VIEW,
            Self::CommentEditor => COMMENT_EDITOR,
            Self::SearchPrompt => SEARCH_PROMPT,
            Self::Pickers => PICKERS,
            Self::TextInput => TEXT_INPUT,
            Self::Global => GLOBAL,
        }
    }

    /// The rows of the table's panel, one per bound action, in the order of the table.
    pub fn rows(self, applies: impl Fn(Action) -> bool) -> Vec<MenuRow> {
        MenuRow::rows(self.bindings(), applies)
    }

    /// The categorized sections of the table's panel. Larger tables (`SettingsMenu` and `View`) group their rows under
    /// headings; smaller tables return one unnamed section.
    pub fn sections(self, applies: impl Fn(Action) -> bool) -> Vec<MenuSection> {
        let rows = self.rows(applies);

        match self {
            Self::SettingsMenu => MenuSection::group_by(rows, |action| match action {
                Action::OpenPicker(_) => "Range",
                _ => "Display",
            }),
            Self::View => MenuSection::group_by(rows, |action| match action {
                Action::ScrollRows(_) | Action::ScrollColumns(_) | Action::ScrollPage(_) => "Scroll",
                Action::MoveHalfPage(_) | Action::First | Action::Last => "Move",
                Action::Align(_) => "Align selection",
                _ => "General",
            }),
            _ => vec![MenuSection { title: None, rows }],
        }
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

/// A categorized group of [`MenuRow`]s in a menu panel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuSection {
    /// The heading drawn with a horizontal separator above the rows, or `None` for small ungrouped menus.
    pub title: Option<&'static str>,

    pub rows: Vec<MenuRow>,
}

impl MenuSection {
    /// Groups consecutive `rows` that share the heading returned by `title`, keeping their order.
    pub(crate) fn group_by(rows: Vec<MenuRow>, title: impl Fn(Action) -> &'static str) -> Vec<Self> {
        let mut sections: Vec<Self> = Vec::new();
        for row in rows {
            let heading = title(row.action);
            match sections.last_mut() {
                Some(section) if section.title == Some(heading) => section.rows.push(row),
                _ => sections.push(Self {
                    title: Some(heading),
                    rows: vec![row],
                }),
            }
        }

        sections
    }
}

/// A row of a menu or of the hints of a text input: an action and the keys that mean it, such as `j` and `down` for
/// [`Action::Next`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuRow {
    /// The keys, in the order of the tables.
    pub keys: Vec<Key>,

    pub action: Action,

    /// Whether the action currently applies in the app's state. Unavailable rows still appear in menus so keys stay
    /// discoverable, and the view draws them dimmed.
    pub available: bool,
}

impl MenuRow {
    /// The label of the action, for the menus. A key that opens a menu shows the menu's name with an ellipsis, such as
    /// `Lists…`.
    pub fn label(&self) -> Cow<'static, str> {
        let scroll = |direction: &'static str, steps: u32| match steps {
            1 => Cow::Borrowed(direction),
            steps => Cow::Owned(format!("{direction} ({steps}×)")),
        };

        match self.action {
            Action::ScrollRows(rows) => scroll(if rows < 0 { "Up" } else { "Down" }, rows.unsigned_abs()),
            Action::ScrollColumns(columns) => scroll(
                if columns < 0 { "Left" } else { "Right" },
                u32::from(columns.unsigned_abs()),
            ),
            Action::ScrollPage(direction) => Cow::Owned(format!("Page {direction}")),
            Action::MoveHalfPage(direction) => Cow::Owned(format!("Half page {direction}")),
            Action::Align(alignment) => Cow::Borrowed(alignment.into()),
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

    /// The label of the action in an inline text-input header, omitting nouns that the header already supplies (such as
    /// `Next` and `Previous` in a picker whose header names what it picks).
    pub fn hint_label(&self) -> Cow<'static, str> {
        match self.action {
            Action::Next => Cow::Borrowed("Next"),
            Action::Previous => Cow::Borrowed("Previous"),
            _ => self.label(),
        }
    }

    /// The rows of `bindings`, one per action, in the order of `bindings`. Each bound key resolves to the first of its
    /// actions that `applies` accepts across all tables (`available: true`), or else falls back to the first action of
    /// its first binding (`available: false`) so unavailable keys remain visible in menus.
    pub(crate) fn rows<'a>(
        bindings: impl IntoIterator<Item = &'a Binding>,
        applies: impl Fn(Action) -> bool,
    ) -> Vec<Self> {
        let bindings: Vec<&'a Binding> = bindings.into_iter().collect();
        let mut rows: Vec<Self> = Vec::new();
        let mut seen_keys: Vec<Key> = Vec::new();

        for binding in &bindings {
            if seen_keys.contains(&binding.key) {
                continue;
            }
            seen_keys.push(binding.key);

            let resolved = bindings
                .iter()
                .filter(|candidate| candidate.key == binding.key)
                .find_map(|candidate| candidate.action(&applies))
                .map(|action| (action, true))
                .or_else(|| binding.actions.first().copied().map(|action| (action, false)));
            let Some((action, available)) = resolved else {
                continue;
            };

            match rows.iter_mut().find(|row| row.action == action) {
                Some(row) => row.keys.push(binding.key),
                None => rows.push(Self {
                    keys: vec![binding.key],
                    action,
                    available,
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
    Binding::new(Key::char('l'), &[Action::Child]),
    Binding::new(Key::plain(KeyCode::Right), &[Action::Child]),
    Binding::new(Key::char('h'), &[Action::Parent]),
    Binding::new(Key::plain(KeyCode::Left), &[Action::Parent]),
    Binding::new(Key::char('H'), &[Action::Root]),
    Binding::new(Key::char('L'), &[Action::Position]),
    Binding::new(Key::char('%'), &[Action::SelectLevel]),
    Binding::new(Key::char('v'), &[Action::Extend]),
    Binding::new(Key::char('r'), &[Action::ToggleReviewed]),
    Binding::new(Key::char('u'), &[Action::Undo]),
    Binding::new(Key::char('U'), &[Action::Redo]),
    Binding::new(Key::char('c'), &[Action::OpenMenu(Menu::Comments)]),
    Binding::new(Key::plain(KeyCode::Enter), &[Action::GoToItems, Action::OpenFolder]),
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
    Binding::new(Key::char('r'), &[Action::OpenList(ListKind::Unreviewed)]),
    Binding::new(Key::char('c'), &[Action::OpenList(ListKind::Comments)]),
    Binding::new(Key::char('/'), &[Action::OpenList(ListKind::Search)]),
];

static COMMENTS_MENU: &[Binding] = &[
    Binding::new(Key::char('c'), &[Action::Comment]),
    Binding::new(Key::char('e'), &[Action::EditComment]),
    Binding::new(Key::char('y'), &[Action::YankComments]),
    Binding::new(Key::char('d'), &[Action::DeleteComment]),
];

static SETTINGS_MENU: &[Binding] = &[
    Binding::new(Key::char('b'), &[Action::OpenPicker(Picker::Base)]),
    Binding::new(Key::char('h'), &[Action::OpenPicker(Picker::Head)]),
    Binding::new(Key::char('B'), &[Action::OpenPicker(Picker::Branch)]),
    Binding::new(Key::char('W'), &[Action::OpenPicker(Picker::Workspace)]),
    Binding::new(Key::char('t'), &[Action::ToggleFileTree]),
    Binding::new(Key::char('d'), &[Action::CycleDiffMode]),
    Binding::new(Key::char('v'), &[Action::CycleSplitMode]),
    Binding::new(Key::char('w'), &[Action::ToggleWrap]),
];

static MENUS: &[Binding] = &[Binding::new(Key::plain(KeyCode::Esc), &[Action::Close])];

static VIEW: &[Binding] = &[
    Binding::new(Key::char('j'), &[Action::ScrollRows(1)]),
    Binding::new(Key::plain(KeyCode::Down), &[Action::ScrollRows(1)]),
    Binding::new(Key::char('k'), &[Action::ScrollRows(-1)]),
    Binding::new(Key::plain(KeyCode::Up), &[Action::ScrollRows(-1)]),
    Binding::new(Key::char('h'), &[Action::ScrollColumns(-1)]),
    Binding::new(Key::plain(KeyCode::Left), &[Action::ScrollColumns(-1)]),
    Binding::new(Key::char('l'), &[Action::ScrollColumns(1)]),
    Binding::new(Key::plain(KeyCode::Right), &[Action::ScrollColumns(1)]),
    Binding::new(Key::char('J'), &[Action::ScrollRows(5)]),
    Binding::new(Key::char('K'), &[Action::ScrollRows(-5)]),
    Binding::new(Key::char('H'), &[Action::ScrollColumns(-8)]),
    Binding::new(Key::char('L'), &[Action::ScrollColumns(8)]),
    Binding::new(
        Key::plain(KeyCode::PageDown),
        &[Action::ScrollPage(VerticalDirection::Down)],
    ),
    Binding::new(
        Key::plain(KeyCode::PageUp),
        &[Action::ScrollPage(VerticalDirection::Up)],
    ),
    Binding::new(Key::char('d'), &[Action::MoveHalfPage(VerticalDirection::Down)]),
    Binding::new(Key::char('u'), &[Action::MoveHalfPage(VerticalDirection::Up)]),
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

static TEXT_INPUT: &[Binding] = &[Binding::new(Key::ctrl('g'), &[Action::OpenInEditor])];

static GLOBAL: &[Binding] = &[
    Binding::new(Key::ctrl('z'), &[Action::Suspend]),
    Binding::new(Key::ctrl('c'), &[Action::Quit]),
];
