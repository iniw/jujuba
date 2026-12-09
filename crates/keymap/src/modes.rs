use std::{
    fmt::{self, Write as _},
    iter, mem,
};

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind};
use itertools::{Either, Itertools as _};

use crate::{Action, Binding, Key, MenuRow, Table};

#[cfg(test)]
mod tests;

/// The open modes, from the tree at the bottom to the innermost mode, which receives the keys, with what the app keeps
/// of each: `L` of an open list, `T` of an open text input, and `E` of extend mode.
///
/// The stack has a fixed shape, so that only valid stacks exist:
///
/// 1. The tree, which is always open.
/// 2. Optionally list modes, whose cursor moves the selection. A list opens over the list that is open, which `esc`
///    then returns to. It replaces the open list instead when that list is the same list, which opens again.
/// 3. Optionally overlays, which receive every key while they are open: menus, each opened by a key of the one under
///    it, or one of view mode and the text inputs (the comment editor, the search prompt or a picker).
///
/// Extend mode can be open only on the innermost list mode, or on the tree while no list mode is open, because it
/// extends the range of what has the focus, and another list or another pane of the tree holds another range. So
/// opening or closing a list mode closes extend mode, and the app closes it when the focus moves to another pane of
/// the tree. Either way the range stays selected. `esc` closes exactly the innermost mode, and closes none when the
/// tree is the innermost mode, where it closes the version of a commit that the panes show. `enter` in a list closes
/// every list mode. A key of a menu closes every menu, unless it opens another menu, or is `esc`, which closes only
/// the innermost one. View mode stays open until `esc`.
///
/// Each mode has its own table of keys, and the app says with each lookup which actions apply in its state. The app
/// makes the mode change of each action that it carries out, because only it knows whether the action succeeded and
/// what to keep of the mode that it opens.
#[derive(Clone, Debug)]
pub struct ModeStack<L, T, E> {
    /// What the app keeps of extend mode while it is open on the innermost list mode, or on the tree while no list mode
    /// is open.
    extending: Option<E>,

    /// The open list modes, from the bottom.
    lists: Vec<(ListKind, L)>,

    overlays: Overlays<T>,
}

impl<L, T: TextInput, E> ModeStack<L, T, E> {
    /// Returns what `event` means in the innermost mode: the first action of the key that `applies` accepts in the
    /// app's state. A key without such an action is [`Action::Input`] in a text input, and elsewhere unavailable if
    /// the open modes bind it, and unmapped if they don't. It changes no mode, so that the app can refuse the action:
    /// [`close_menus_after`](Self::close_menus_after) closes the menus that the key leaves, and the app makes the
    /// action's mode change as it carries the action out.
    ///
    /// Returns `None` when `event` is the release of a key, or the press of a modifier key alone, a lock key or a
    /// media key.
    pub fn press(&self, event: KeyEvent, applies: impl Fn(Action) -> bool) -> Option<Pressed> {
        // Terminals with the kitty keyboard protocol report the releases of keys, and with its flag that reports all
        // keys as escape codes, also the presses of modifier keys alone, lock keys and media keys. None of them is a
        // key that the user pressed to act in jujuba, so none may close a menu.
        if event.kind == KeyEventKind::Release
            || matches!(
                event.code,
                KeyCode::Modifier(_) | KeyCode::CapsLock | KeyCode::NumLock | KeyCode::ScrollLock | KeyCode::Media(_)
            )
        {
            return None;
        }

        let key = Key::from(event);
        let pressed = match (self.action(key, applies), self.overlay()) {
            (Some(action), _) => Pressed::Action(action),
            (None, Some(Overlay::Input(_))) => Pressed::Action(Action::Input(event)),
            (None, _) => {
                let actions = self
                    .bindings(key)
                    .flat_map(|binding| binding.actions)
                    .copied()
                    .collect_vec();

                if actions.is_empty() {
                    Pressed::Unmapped(key)
                } else {
                    Pressed::Unavailable { key, actions }
                }
            }
        };

        Some(pressed)
    }

    /// Closes the open menus after a key that [`press`](Self::press) found to mean `pressed`, unless the key opens
    /// another menu or closes only the innermost one. The app calls it before it carries the action out, so that the
    /// menus close also when it refuses the action, and the next key doesn't act in a menu.
    pub fn close_menus_after(&mut self, pressed: &Pressed) {
        if !matches!(pressed, Pressed::Action(Action::OpenMenu(_) | Action::Close)) {
            self.close_menus();
        }
    }

    /// The action that `key` means in the open modes, where `applies` says which actions apply, as
    /// [`press`](Self::press) finds it, but without taking a key that means nothing as the input of a text input.
    pub fn action(&self, key: Key, applies: impl Fn(Action) -> bool) -> Option<Action> {
        self.bindings(key).find_map(|binding| binding.action(&applies))
    }

    /// The rows that the panel of `menu` lists, one per action, where `applies` says which actions apply. A menu lists
    /// its own keys in the order of its table, and the `?` menu lists every key of the modes under it, with what the
    /// key means there, with the keys that open more keys together before the general ones, and quitting last.
    pub fn menu_rows(&self, menu: Menu, applies: impl Fn(Action) -> bool) -> Vec<MenuRow> {
        let Some(table) = menu.table() else {
            let mut rows = MenuRow::rows(self.tables_under_overlay().flat_map(Table::bindings), applies);
            // A stable sort keeps the order of the tables in each group.
            rows.sort_by_key(|row| row.action.keymaps_place());
            return rows;
        };

        table.rows(applies)
    }

    /// Opens `menu` over the open menus, unless it is open already. A menu opens only over menus, because view mode
    /// and the text inputs take every key.
    pub fn open_menu(&mut self, menu: Menu) {
        if let Overlays::Menus(menus) = &mut self.overlays
            && !menus.contains(&menu)
        {
            menus.push(menu);
        }
    }

    /// Closes the open menus.
    pub fn close_menus(&mut self) {
        if let Overlays::Menus(menus) = &mut self.overlays {
            menus.clear();
        }
    }

    /// Opens view mode in place of the open overlays.
    pub fn open_view(&mut self) {
        self.overlays = Overlays::View;
    }

    /// Opens the text input that `input` is the state of, in place of the open overlays.
    pub fn open_input(&mut self, input: T) {
        self.overlays = Overlays::Input(input);
    }

    /// Closes the innermost overlay, if any, and returns the state of the text input that it closed, if it closed one.
    /// A menu shows the menu under it again, if any.
    pub fn close(&mut self) -> Option<T> {
        match &mut self.overlays {
            Overlays::Menus(menus) => {
                menus.pop();

                None
            }
            Overlays::View | Overlays::Input(_) => self.close_overlays(),
        }
    }

    /// Closes every overlay, and returns the state of the text input that it closed, if it closed one.
    pub fn close_overlays(&mut self) -> Option<T> {
        match mem::take(&mut self.overlays) {
            Overlays::Input(input) => Some(input),
            Overlays::Menus(_) | Overlays::View => None,
        }
    }

    /// Opens extend mode on what the movements move, with what the app keeps of it.
    pub fn extend(&mut self, extend: E) {
        self.extending = Some(extend);
    }

    /// Closes extend mode, if it is open.
    pub fn stop_extending(&mut self) {
        self.extending = None;
    }

    /// Opens the list mode of `kind` over the open list modes, with the list that `open` makes, and closes extend
    /// mode. The list that is open opens again in its place when it is the same list, and `open` gets it, so that the
    /// new list can return to where that one opened.
    pub fn open_list(&mut self, kind: ListKind, open: impl FnOnce(Option<L>) -> L) {
        let replaced = self.lists.pop_if(|(open, _)| *open == kind).map(|(_, list)| list);
        self.lists.push((kind, open(replaced)));
        self.extending = None;
    }

    /// Closes the innermost list mode, and extend mode with it, and returns the list that it closed, if any.
    pub fn leave_list(&mut self) -> Option<(ListKind, L)> {
        let left = self.lists.pop();

        if left.is_some() {
            self.extending = None;
        }

        left
    }

    /// Closes every list mode, and extend mode if one was open.
    pub fn close_lists(&mut self) {
        if !self.lists.is_empty() {
            self.lists.clear();
            self.extending = None;
        }
    }

    /// Gives the keys to the tree: closes the menus or view mode, every list mode and extend mode. A text input stays
    /// open, with the modes under it, because closing it would lose its text.
    ///
    /// The app calls it on a click in the tree's panes, before the app selects the node under the pointer.
    pub fn focus_tree(&mut self) {
        if let Overlays::Input(_) = self.overlays {
            return;
        }

        self.overlays = Overlays::default();
        self.lists.clear();
        self.extending = None;
    }

    /// What the app keeps of extend mode, while it is open on the innermost list mode, or on the tree while no list
    /// mode is open.
    pub fn extending(&self) -> Option<&E> {
        self.extending.as_ref()
    }

    /// The innermost list mode, whose cursor the movements move, with what the app keeps of it.
    pub fn list(&self) -> Option<(ListKind, &L)> {
        self.lists.last().map(|(kind, list)| (*kind, list))
    }

    /// The innermost list mode, as [`list`](Self::list) returns it, to change what the app keeps of it.
    pub fn list_mut(&mut self) -> Option<(ListKind, &mut L)> {
        self.lists.last_mut().map(|(kind, list)| (*kind, list))
    }

    /// The open list modes, from the bottom, with what the app keeps of each.
    pub fn lists(&self) -> impl DoubleEndedIterator<Item = (ListKind, &L)> {
        self.lists.iter().map(|(kind, list)| (*kind, list))
    }

    /// The open list modes, as [`lists`](Self::lists) returns them, to change what the app keeps of them.
    pub fn lists_mut(&mut self) -> impl Iterator<Item = (ListKind, &mut L)> {
        self.lists.iter_mut().map(|(kind, list)| (*kind, list))
    }

    /// The innermost overlay, which receives the keys.
    pub fn overlay(&self) -> Option<Overlay> {
        match &self.overlays {
            Overlays::Menus(menus) => menus.last().copied().map(Overlay::Menu),
            Overlays::View => Some(Overlay::View),
            Overlays::Input(input) => Some(Overlay::Input(input.kind())),
        }
    }

    /// The state of the open text input, which is the innermost overlay while it is open.
    pub fn input(&self) -> Option<&T> {
        match &self.overlays {
            Overlays::Input(input) => Some(input),
            Overlays::Menus(_) | Overlays::View => None,
        }
    }

    /// The state of the open text input, as [`input`](Self::input) returns it, to change it.
    pub fn input_mut(&mut self) -> Option<&mut T> {
        match &mut self.overlays {
            Overlays::Input(input) => Some(input),
            Overlays::Menus(_) | Overlays::View => None,
        }
    }

    /// What receives the keys: the innermost overlay, or else the innermost list mode, or else the tree.
    pub fn focus(&self) -> Focus {
        match (self.overlay(), self.list()) {
            (Some(overlay), _) => Focus::Overlay(overlay),
            (None, Some((kind, _))) => Focus::List(kind),
            (None, None) => Focus::Tree,
        }
    }

    /// The open modes, from the tree at the bottom to the innermost mode.
    pub fn iter(&self) -> impl DoubleEndedIterator<Item = Mode> {
        let lists = self.lists.iter().map(|(kind, _)| Mode::List(*kind));
        let overlays = match &self.overlays {
            Overlays::Menus(menus) => Either::Left(menus.iter().copied().map(Overlay::Menu)),
            Overlays::View => Either::Right(Some(Overlay::View).into_iter()),
            Overlays::Input(input) => Either::Right(Some(Overlay::Input(input.kind())).into_iter()),
        };

        iter::once(Mode::Tree)
            .chain(lists)
            .chain(self.extending.is_some().then_some(Mode::Extend))
            .chain(overlays.map(Mode::Overlay))
    }

    /// The tables of the open modes, in the order in which they decide what a key means.
    pub(crate) fn tables(&self) -> impl Iterator<Item = Table> {
        let overlay = self.overlay();
        // The `?` menu acts on the keys that it lists, those of the modes under it.
        let under_overlay = matches!(overlay, None | Some(Overlay::Menu(Menu::Keymaps)));
        let own = match overlay {
            Some(Overlay::Menu(menu)) => [menu.table(), Some(Table::Menus)],
            Some(Overlay::View) => [Some(Table::View), None],
            Some(Overlay::Input(input)) => input.tables().map(Some),
            None => [None, None],
        };

        // Quitting from the comment editor would lose the draft.
        let global = !under_overlay && overlay != Some(Overlay::Input(Input::CommentEditor));

        own.into_iter()
            .flatten()
            .chain(self.tables_under_overlay().filter(move |_| under_overlay))
            .chain(global.then_some(Table::Global))
    }

    /// The bindings of `key` in the open modes, in the order in which they decide what it means.
    fn bindings(&self, key: Key) -> impl Iterator<Item = &'static Binding> {
        self.tables()
            .flat_map(Table::bindings)
            .filter(move |binding| binding.key == key)
    }

    /// The tables of the panes or the list, under the overlays, in the order in which they decide what a key means.
    fn tables_under_overlay(&self) -> impl Iterator<Item = Table> {
        self.extending
            .is_some()
            .then_some(Table::Extend)
            .into_iter()
            .chain([Table::PanesAndLists, Table::Global])
    }
}

impl<L, T, E> Default for ModeStack<L, T, E> {
    fn default() -> Self {
        Self {
            extending: None,
            lists: Vec::new(),
            overlays: Overlays::default(),
        }
    }
}

/// The state that the app keeps of an open text input, which says which text input it is, so that the mode stack
/// can't hold the state of one text input as another.
pub trait TextInput {
    fn kind(&self) -> Input;
}

/// The open overlays, in one of the shapes that they can have.
#[derive(Clone, Debug)]
enum Overlays<T> {
    /// The open menus, from the bottom, which are none while no overlay is open.
    Menus(Vec<Menu>),

    View,

    /// A text input, with the state that the app keeps of it.
    Input(T),
}

impl<T> Default for Overlays<T> {
    fn default() -> Self {
        Self::Menus(Vec::new())
    }
}

/// What a key that the user pressed means in the open modes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pressed {
    Action(Action),

    /// The open modes bind the key, but none of its actions applies in the app's state.
    Unavailable {
        key: Key,

        /// The actions of the key in the open modes, of which it means the first that applies, in that order.
        actions: Vec<Action>,
    },

    /// The open modes don't bind the key.
    Unmapped(Key),
}

/// A menu, which shows a panel of its keys.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Menu {
    /// The `?` menu, which lists every key of the modes under it.
    Keymaps,

    Lists,

    /// The actions on the comments of the tree's selection: writing one, yanking them and deleting them.
    Comments,

    /// The settings of the pane with the focus.
    Settings,

    Panes,
}

impl Menu {
    /// The name of the menu in the title of its panel and in the label of the key that opens it.
    pub fn label(self) -> &'static str {
        match self {
            Self::Keymaps => "Keymaps",
            Self::Lists => "Lists",
            Self::Comments => "Comments",
            Self::Settings => "Settings",
            Self::Panes => "Panes",
        }
    }

    /// The menu's own table, or none for the `?` menu, whose keys are those of the modes under it.
    fn table(self) -> Option<Table> {
        match self {
            Self::Keymaps => None,
            Self::Lists => Some(Table::ListsMenu),
            Self::Comments => Some(Table::CommentsMenu),
            Self::Settings => Some(Table::SettingsMenu),
            Self::Panes => Some(Table::PanesMenu),
        }
    }
}

/// A kind of list: items scattered through the tree, like the quickfix list of an editor, whose cursor selects the
/// nodes of its items while the list's mode is open.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize, strum::EnumIter)]
pub enum ListKind {
    /// The comments.
    Comments,

    /// The descriptions and hunks that aren't reviewed, in review order, which `r` goes through. The user reviews by
    /// opening this list and pressing `r` until the list is empty, the first time and every time after. It is the
    /// default, because the list panel shows it until the user opens another list.
    #[default]
    Unreviewed,

    /// The matches of the last search, or no items when there was no search. Only
    /// [`OpenSearchPrompt`](Action::OpenSearchPrompt) starts a search.
    Search,

    /// The evolution entries of the selected commit, or of the newest commit of a selected range: the versions that the
    /// change went through, each shown as the interdiff from the version before it, which the panes show as the cursor
    /// selects them. Leaving the list with [`GoToItems`](Action::GoToItems) keeps showing the version of its entry.
    Evolution,
}

impl ListKind {
    /// The label of the key that opens the list.
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Comments => "Comments",
            Self::Unreviewed => "Unreviewed",
            Self::Search => "Last search",
            Self::Evolution => "Evolution",
        }
    }
}

/// A mode that sits on top of the stack and receives every key while it is open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Overlay {
    Menu(Menu),

    /// View mode, whose keys scroll the pane with the focus and align the selection in it, as [`Action::OpenView`]
    /// describes, and which shows a panel of its keys until `esc` closes it.
    View,

    Input(Input),
}

/// A text input: an overlay in which a key that the overlay doesn't map edits the text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Input {
    CommentEditor,

    /// The search prompt, which edits the query of a search.
    SearchPrompt,

    /// A picker, which filters its entries by a query.
    Picker(Picker),
}

impl Input {
    /// The bindings that the input's header shows. It omits suspend, which works in every mode.
    pub fn hints(self, applies: impl Fn(Action) -> bool) -> Vec<MenuRow> {
        MenuRow::rows(self.tables().into_iter().flat_map(Table::bindings), |action| {
            action != Action::Suspend && applies(action)
        })
    }

    fn tables(self) -> [Table; 2] {
        let own = match self {
            Self::CommentEditor => Table::CommentEditor,
            Self::SearchPrompt => Table::SearchPrompt,
            Self::Picker(_) => Table::Pickers,
        };
        [own, Table::TextInput]
    }
}

/// What a picker picks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Picker {
    /// The workspace to review.
    Workspace,

    /// The branch to review, by its bookmark. The picker lists the local bookmarks, and the range of a picked bookmark
    /// is its branch, as its pull request shows it.
    Branch,

    /// The base of the range under review. The picker lists recent commits and bookmarks, and also takes a typed
    /// revset.
    Base,

    /// The head of the range under review. The picker lists recent commits and bookmarks, and also takes a typed
    /// revset.
    Head,
}

impl Picker {
    /// The label of the key that opens the picker.
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Workspace => "Workspace",
            Self::Branch => "Branch",
            Self::Base => "Base",
            Self::Head => "Head",
        }
    }
}

/// What receives the keys, which the app draws with the focus border: the tree, whose pane the app finds from the
/// selection's depth, the list panel, or an overlay.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Focus {
    Tree,
    List(ListKind),
    Overlay(Overlay),
}

/// A mode in the [`ModeStack`].
///
/// It displays as the statusline names it, in capitals, such as `UNREVIEWED`, where every text input is `INSERT`, and a
/// menu is its label with an ellipsis, as the `?` menu writes the key that opens it, such as `LISTS…`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// The panes of the tree, at the bottom of the stack.
    Tree,

    /// The selection of the mode under it is a range, and movements move its head.
    Extend,

    List(ListKind),
    Overlay(Overlay),
}

impl fmt::Display for Mode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Self::Tree => "NORMAL",
            Self::Extend => "EXTEND",
            Self::List(ListKind::Comments) => "COMMENTS",
            Self::List(ListKind::Unreviewed) => "UNREVIEWED",
            Self::List(ListKind::Search) => "SEARCH",
            Self::List(ListKind::Evolution) => "EVOLUTION",
            Self::Overlay(Overlay::Menu(menu)) => {
                for character in menu.label().chars().flat_map(char::to_uppercase) {
                    formatter.write_char(character)?;
                }
                return formatter.write_char('…');
            }
            Self::Overlay(Overlay::View) => "VIEW",
            Self::Overlay(Overlay::Input(_)) => "INSERT",
        };

        formatter.write_str(name)
    }
}
