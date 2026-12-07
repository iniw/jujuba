use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use rstest::rstest;

use crate::Key;

#[rstest]
#[case::symbol('%', '%')]
#[case::uppercase_letter('D', 'D')]
#[case::lowercase_letter('d', 'D')]
fn a_character_with_shift_is_the_shifted_character(#[case] reported: char, #[case] shifted: char) {
    let event = KeyEvent::new(KeyCode::Char(reported), KeyModifiers::SHIFT);

    assert_eq!(Key::from(event), Key::char(shifted));
}
