use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers, ModifierKeyCode};
use itertools::Itertools;
use rstest::rstest;

use crate::{
    Action::{self, *},
    Input, Key, ListKind, Menu, Mode, ModeStack, Overlay, Picker, Pressed, TextInput,
};

/// A mode stack that keeps nothing of the lists and extend mode, and only the kind of a text input.
type Modes = ModeStack<(), Input, ()>;

impl TextInput for Input {
    fn kind(&self) -> Input {
        *self
    }
}

/// Opens the list mode of `kind`, which keeps nothing.
fn open_list(modes: &mut Modes, kind: ListKind) {
    modes.open_list(kind, drop);
}

/// What `key`, a key in the notation of the menus, means in `modes`, where `applies` says which actions apply.
fn press(modes: &Modes, key: &str, applies: impl Fn(Action) -> bool) -> Option<Pressed> {
    modes.press(key_event(key), applies)
}

/// The event of the key that `name` names in the notation of the menus, such as `j`, `esc` or `ctrl-d`.
fn key_event(name: &str) -> KeyEvent {
    let (modifiers, name) = [
        ("ctrl-", KeyModifiers::CONTROL),
        ("alt-", KeyModifiers::ALT),
        ("shift-", KeyModifiers::SHIFT),
    ]
    .into_iter()
    .find_map(|(prefix, modifiers)| Some((modifiers, name.strip_prefix(prefix)?)))
    .unwrap_or((KeyModifiers::NONE, name));

    let code = match name {
        "esc" => KeyCode::Esc,
        "enter" => KeyCode::Enter,
        "space" => KeyCode::Char(' '),
        _ => KeyCode::Char(name.chars().exactly_one().expect("an unnamed key is one character")),
    };

    KeyEvent::new(code, modifiers)
}

/// The keys of `rows` in the notation of the menus, with the action of each.
fn keys_of(rows: &[crate::MenuRow]) -> Vec<(String, Action)> {
    rows.iter()
        .flat_map(|row| row.keys.iter().map(|key| (key.to_string(), row.action)))
        .collect()
}

/// `close` closes exactly the innermost overlay, and leaves extend mode to `stop_extending` and the list modes to
/// `leave_list`.
#[rstest]
#[case::extend(|modes: &mut Modes| modes.extend(()), &[Mode::Tree, Mode::Extend])]
#[case::list(|modes: &mut Modes| open_list(modes, ListKind::Comments), &[Mode::Tree, Mode::List(ListKind::Comments)])]
#[case::menu_on_extend(
    |modes: &mut Modes| {
        modes.extend(());
        modes.open_menu(Menu::Settings);
    },
    &[Mode::Tree, Mode::Extend],
)]
#[case::menu_on_a_menu(
    |modes: &mut Modes| {
        modes.open_menu(Menu::Keymaps);
        modes.open_menu(Menu::Settings);
    },
    &[Mode::Tree, Mode::Overlay(Overlay::Menu(Menu::Keymaps))],
)]
#[case::view_on_a_list(
    |modes: &mut Modes| {
        open_list(modes, ListKind::Unreviewed);
        modes.open_view();
    },
    &[Mode::Tree, Mode::List(ListKind::Unreviewed)],
)]
#[case::comment_editor_on_extend(
    |modes: &mut Modes| {
        modes.extend(());
        modes.open_input(Input::CommentEditor);
    },
    &[Mode::Tree, Mode::Extend],
)]
fn close_closes_exactly_the_innermost_overlay(#[case] open: fn(&mut Modes), #[case] open_modes: &[Mode]) {
    let mut modes = Modes::default();
    open(&mut modes);

    modes.close();

    assert_eq!(modes.iter().collect_vec(), open_modes);
}

/// Closing a text input gives its state back, so that the app can save or drop it.
#[test]
fn closing_a_text_input_returns_its_state() {
    let mut modes = Modes::default();
    modes.open_input(Input::SearchPrompt);

    assert_eq!(modes.close(), Some(Input::SearchPrompt));
    assert_eq!(modes.close(), None);
}

/// Extend mode extends the range of what has the focus, and a list holds another range than the tree or the list
/// under it, so opening or closing a list mode closes extend mode, also where the focus returns to.
#[rstest]
#[case::open_a_list(
    |modes: &mut Modes| open_list(modes, ListKind::Comments),
    &[Mode::Tree, Mode::List(ListKind::Unreviewed), Mode::List(ListKind::Search), Mode::List(ListKind::Comments)],
)]
#[case::leave_a_list(
    |modes: &mut Modes| {
        modes.leave_list();
    },
    &[Mode::Tree, Mode::List(ListKind::Unreviewed)],
)]
#[case::open_the_same_list_again(
    |modes: &mut Modes| open_list(modes, ListKind::Search),
    &[Mode::Tree, Mode::List(ListKind::Unreviewed), Mode::List(ListKind::Search)],
)]
#[case::close_every_list(Modes::close_lists, &[Mode::Tree])]
fn opening_or_closing_a_list_mode_closes_extend_mode(#[case] change: fn(&mut Modes), #[case] open_modes: &[Mode]) {
    let mut modes = Modes::default();
    open_list(&mut modes, ListKind::Unreviewed);
    open_list(&mut modes, ListKind::Search);
    modes.extend(());

    change(&mut modes);

    assert_eq!(modes.iter().collect_vec(), open_modes);
}

/// The list that is open opens again in its place, over what it opened over, and gets what the app kept of the list
/// that it replaces, so that it can return to where that one opened.
#[test]
fn the_open_list_opens_again_in_its_place() {
    let mut modes = ModeStack::<&str, Input, ()>::default();
    modes.open_list(ListKind::Comments, |_| "comments");
    modes.open_list(ListKind::Unreviewed, |_| "unreviewed");

    let mut replaced = None;
    modes.open_list(ListKind::Unreviewed, |list| {
        replaced = list;
        "unreviewed again"
    });

    assert_eq!(replaced, Some("unreviewed"));
    assert_eq!(
        modes.lists().collect_vec(),
        [
            (ListKind::Comments, &"comments"),
            (ListKind::Unreviewed, &"unreviewed again")
        ]
    );
    assert_eq!(modes.leave_list(), Some((ListKind::Unreviewed, "unreviewed again")));
    assert_eq!(modes.list(), Some((ListKind::Comments, &"comments")));
}

/// A menu opens over menus, once, and never over view mode or a text input, which take every key.
#[rstest]
#[case::the_same_menu_twice(
    |modes: &mut Modes| modes.open_menu(Menu::Keymaps),
    &[Mode::Tree, Mode::Overlay(Overlay::Menu(Menu::Keymaps))],
)]
#[case::view(Modes::open_view, &[Mode::Tree, Mode::Overlay(Overlay::View)])]
#[case::comment_editor(
    |modes: &mut Modes| modes.open_input(Input::CommentEditor),
    &[Mode::Tree, Mode::Overlay(Overlay::Input(Input::CommentEditor))],
)]
fn a_menu_opens_only_over_menus(#[case] open: fn(&mut Modes), #[case] open_modes: &[Mode]) {
    let mut modes = Modes::default();
    open(&mut modes);

    modes.open_menu(Menu::Keymaps);

    assert_eq!(modes.iter().collect_vec(), open_modes);
}

/// A key closes the menus unless it opens another menu or closes the innermost one, also when the app refuses its
/// action, so that the next key doesn't act in a menu.
#[rstest]
#[case::action(Pressed::Action(First), &[Mode::Tree])]
#[case::unavailable(Pressed::Unavailable { key: Key::char('r'), actions: vec![ToggleReviewed] }, &[Mode::Tree])]
#[case::unmapped(Pressed::Unmapped(Key::char('x')), &[Mode::Tree])]
#[case::another_menu(
    Pressed::Action(OpenMenu(Menu::Panes)),
    &[Mode::Tree, Mode::Overlay(Overlay::Menu(Menu::Keymaps)), Mode::Overlay(Overlay::Menu(Menu::Settings))],
)]
#[case::close(
    Pressed::Action(Close),
    &[Mode::Tree, Mode::Overlay(Overlay::Menu(Menu::Keymaps)), Mode::Overlay(Overlay::Menu(Menu::Settings))],
)]
fn a_key_closes_the_menus_unless_it_opens_or_closes_one(#[case] pressed: Pressed, #[case] open_modes: &[Mode]) {
    let mut modes = Modes::default();
    modes.open_menu(Menu::Keymaps);
    modes.open_menu(Menu::Settings);

    modes.close_menus_after(&pressed);

    assert_eq!(modes.iter().collect_vec(), open_modes);
}

/// Focusing the tree closes every mode but a text input, whose text it would lose, and the modes under it.
#[rstest]
#[case::comment_editor(
    |modes: &mut Modes| {
        modes.extend(());
        modes.open_input(Input::CommentEditor);
    },
    &[Mode::Tree, Mode::Extend, Mode::Overlay(Overlay::Input(Input::CommentEditor))],
)]
#[case::menus(
    |modes: &mut Modes| {
        open_list(modes, ListKind::Comments);
        modes.extend(());
        modes.open_menu(Menu::Keymaps);
        modes.open_menu(Menu::Settings);
    },
    &[Mode::Tree],
)]
#[case::view(
    |modes: &mut Modes| {
        open_list(modes, ListKind::Comments);
        modes.extend(());
        modes.open_view();
    },
    &[Mode::Tree],
)]
fn focusing_the_tree_closes_every_mode_but_a_text_input(#[case] open: fn(&mut Modes), #[case] open_modes: &[Mode]) {
    let mut modes = Modes::default();
    open(&mut modes);

    modes.focus_tree();

    assert_eq!(modes.iter().collect_vec(), open_modes);
}

/// A key means the first of its actions that applies, such as `enter`, which opens a folder in the files pane, and
/// goes to the items in a list. Where none applies, the key is unavailable with all its actions.
#[rstest]
#[case::first(|_: Action| true, Pressed::Action(OpenFolder))]
#[case::second(|action: Action| action != OpenFolder, Pressed::Action(GoToItems))]
#[case::neither(
    |_: Action| false,
    Pressed::Unavailable { key: Key::plain(KeyCode::Enter), actions: vec![OpenFolder, GoToItems] },
)]
fn a_key_means_the_first_of_its_actions_that_applies(#[case] applies: fn(Action) -> bool, #[case] expected: Pressed) {
    let modes = Modes::default();

    assert_eq!(press(&modes, "enter", applies), Some(expected));
}

#[test]
fn a_held_key_repeats_its_action() {
    let modes = Modes::default();

    let repeat = KeyEvent::new_with_kind(KeyCode::Char('j'), KeyModifiers::NONE, KeyEventKind::Repeat);

    assert_eq!(modes.press(repeat, |_| true), Some(Pressed::Action(Next)));
}

#[rstest]
#[case::release(KeyEvent::new_with_kind(KeyCode::Char('g'), KeyModifiers::NONE, KeyEventKind::Release))]
#[case::modifier_alone(KeyEvent::new(KeyCode::Modifier(ModifierKeyCode::LeftShift), KeyModifiers::SHIFT))]
#[case::caps_lock(KeyEvent::new(KeyCode::CapsLock, KeyModifiers::NONE))]
fn a_menu_waits_for_the_press_of_a_key(#[case] event: KeyEvent) {
    let mut modes = Modes::default();
    modes.open_menu(Menu::Goto);

    assert_eq!(modes.press(event, |_| true), None);
}

/// `q` quits in the tree, but a text input takes it as text.
#[rstest]
#[case::comment_editor(Input::CommentEditor)]
#[case::search_prompt(Input::SearchPrompt)]
#[case::base_picker(Input::Picker(Picker::Base))]
fn a_text_input_takes_the_keys_that_it_doesnt_map(#[case] input: Input) {
    let mut modes = Modes::default();
    modes.open_input(input);

    assert_eq!(
        press(&modes, "q", |_| true),
        Some(Pressed::Action(Input(key_event("q"))))
    );
}

/// The `?` menu acts on the keys that it lists: a key of a menu opens that menu on top, `esc` closes the `?` menu, and
/// any other key means what it means under the `?` menu.
#[rstest]
#[case::menu("space", OpenMenu(Menu::Settings))]
#[case::esc("esc", Close)]
#[case::other("v", Extend)]
fn a_key_of_the_keymaps_menu_means_what_it_means_under_it(#[case] key: &str, #[case] action: Action) {
    let mut modes = Modes::default();
    modes.open_menu(Menu::Keymaps);

    assert_eq!(press(&modes, key, |_| true), Some(Pressed::Action(action)));
}

/// The keys of every mode mean what its panel or the `?` menu lists, because both ask the app the same question. In a
/// menu, a key that the panel doesn't list closes the menu with `esc`, and quits or suspends with `ctrl-c` or
/// `ctrl-z`. Any other key that isn't listed is unavailable, with its actions, if the open modes bind it, and unmapped
/// if not.
#[rstest]
fn every_key_means_what_the_menus_say(
    #[values(
        |_: Action| true,
        |_: Action| false,
        |action: Action| !matches!(action, OpenFolder | Parent | Leave | Close | OpenMenu(Menu::Panes) | OpenPicker(_)),
    )]
    applies: fn(Action) -> bool,
    #[values(
        |_: &mut Modes| {},
        |modes: &mut Modes| modes.extend(()),
        |modes: &mut Modes| open_list(modes, ListKind::Comments),
        |modes: &mut Modes| {
            open_list(modes, ListKind::Unreviewed);
            modes.extend(());
        },
        |modes: &mut Modes| modes.open_menu(Menu::Goto),
        |modes: &mut Modes| modes.open_menu(Menu::Lists),
        |modes: &mut Modes| modes.open_menu(Menu::Comments),
        |modes: &mut Modes| modes.open_menu(Menu::Settings),
        |modes: &mut Modes| {
            modes.open_menu(Menu::Settings);
            modes.open_menu(Menu::Panes);
        },
    )]
    open: fn(&mut Modes),
) {
    let characters = (' '..='~').map(|character| KeyEvent::new(KeyCode::Char(character), KeyModifiers::NONE));
    let ctrl_characters = ('a'..='z').map(|character| KeyEvent::new(KeyCode::Char(character), KeyModifiers::CONTROL));
    let named = [
        KeyCode::Esc,
        KeyCode::Enter,
        KeyCode::Tab,
        KeyCode::Backspace,
        KeyCode::Up,
        KeyCode::Down,
        KeyCode::Left,
        KeyCode::Right,
    ]
    .map(|code| KeyEvent::new(code, KeyModifiers::NONE));
    let mut modes = Modes::default();
    open(&mut modes);
    let menu = match modes.overlay() {
        Some(Overlay::Menu(menu)) => Some(menu),
        _ => None,
    };
    let listed = match menu {
        Some(menu) => keys_of(&modes.menu_rows(menu, applies)),
        None => {
            let mut keymaps = modes.clone();
            keymaps.open_menu(Menu::Keymaps);
            keys_of(&keymaps.menu_rows(Menu::Keymaps, applies))
        }
    };
    assert!(listed.iter().map(|(key, _)| key).all_unique(), "{listed:?}");

    for event in characters.chain(ctrl_characters).chain(named) {
        let key = Key::from(event);
        let pressed = modes.press(event, applies);
        let context = format!("`{key}` in {:?}: {pressed:?}", modes.iter().collect_vec());
        let expected = match listed.iter().find(|(listed, _)| *listed == key.to_string()) {
            Some(&(_, action)) => action,
            None if menu.is_some() && event.code == KeyCode::Esc && applies(Close) => Close,
            None if menu.is_some() && key == Key::ctrl('c') && applies(Quit) => Quit,
            None if menu.is_some() && key == Key::ctrl('z') && applies(Suspend) => Suspend,
            None => {
                let bound = modes.bindings(key).next().is_some();
                assert!(
                    matches!(
                        (&pressed, bound),
                        (Some(Pressed::Unavailable { .. }), true) | (Some(Pressed::Unmapped(_)), false)
                    ),
                    "{context}"
                );
                continue;
            }
        };

        assert_eq!(pressed, Some(Pressed::Action(expected)), "{context}");
    }
}
