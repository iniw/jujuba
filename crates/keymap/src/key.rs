use std::fmt;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

#[cfg(test)]
mod tests;

/// A key and the modifiers held with it, as the table maps them.
///
/// It displays the way the menus write keys, such as `j`, `%`, `space`, `esc`, `pagedown` or `ctrl-d`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Key {
    code: KeyCode,
    modifiers: KeyModifiers,
}

impl Key {
    pub(crate) const fn char(character: char) -> Self {
        Self::plain(KeyCode::Char(character))
    }

    pub(crate) const fn ctrl(character: char) -> Self {
        Self::with(KeyCode::Char(character), KeyModifiers::CONTROL)
    }

    pub(crate) const fn shift(code: KeyCode) -> Self {
        Self::with(code, KeyModifiers::SHIFT)
    }

    pub(crate) const fn alt(code: KeyCode) -> Self {
        Self::with(code, KeyModifiers::ALT)
    }

    pub(crate) const fn plain(code: KeyCode) -> Self {
        Self::with(code, KeyModifiers::NONE)
    }

    const fn with(code: KeyCode, modifiers: KeyModifiers) -> Self {
        Self { code, modifiers }
    }
}

impl From<KeyEvent> for Key {
    /// Takes the key and the modifiers of `event`, but folds shift into a character key, so that a character with
    /// shift matches the mapping of the shifted character. Terminals differ in whether they report shift for `%` or
    /// `D`. With the kitty keyboard protocol's flag that reports all keys as escape codes, they report shift and `d`
    /// for `D`, so a lowercase ASCII letter with shift becomes the uppercase letter.
    ///
    /// That flag alone reports `%` as shift and `5`, and only the keyboard layout says which symbol that is, so `Key`
    /// can't recover `%`. The kitty flag that reports alternate keys adds the shifted symbol, which crossterm then
    /// reports as the character. So the app must set the flag that reports alternate keys whenever it sets the flag
    /// that reports all keys as escape codes.
    fn from(event: KeyEvent) -> Self {
        match event.code {
            KeyCode::Char(character) if event.modifiers.contains(KeyModifiers::SHIFT) => Self {
                code: KeyCode::Char(character.to_ascii_uppercase()),
                modifiers: event.modifiers.difference(KeyModifiers::SHIFT),
            },

            code => Self {
                code,
                modifiers: event.modifiers,
            },
        }
    }
}

impl fmt::Display for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (modifier, name) in [
            (KeyModifiers::CONTROL, "ctrl"),
            (KeyModifiers::ALT, "alt"),
            (KeyModifiers::SHIFT, "shift"),
        ] {
            if self.modifiers.contains(modifier) {
                write!(f, "{name}-")?;
            }
        }

        // crossterm's names are capitalized and differ between platforms, such as "Return" on macOS for enter, so every
        // key gets its own name, also those that the table doesn't map, which the warning of an unmapped key names.
        match self.code {
            KeyCode::Char(' ') => f.write_str("space"),
            KeyCode::Char(character) => write!(f, "{character}"),
            KeyCode::Esc => f.write_str("esc"),
            KeyCode::Enter => f.write_str("enter"),
            KeyCode::Backspace => f.write_str("backspace"),
            KeyCode::Delete => f.write_str("delete"),
            KeyCode::Insert => f.write_str("insert"),
            // Terminals report shift-tab as back tab with shift.
            KeyCode::Tab | KeyCode::BackTab => f.write_str("tab"),
            KeyCode::Up => f.write_str("up"),
            KeyCode::Down => f.write_str("down"),
            KeyCode::Left => f.write_str("left"),
            KeyCode::Right => f.write_str("right"),
            KeyCode::Home => f.write_str("home"),
            KeyCode::End => f.write_str("end"),
            KeyCode::PageUp => f.write_str("pageup"),
            KeyCode::PageDown => f.write_str("pagedown"),
            KeyCode::F(number) => write!(f, "f{number}"),
            KeyCode::PrintScreen => f.write_str("printscreen"),
            KeyCode::Pause => f.write_str("pause"),
            KeyCode::Menu => f.write_str("menu"),
            KeyCode::KeypadBegin => f.write_str("begin"),
            KeyCode::Null => f.write_str("null"),
            // `ModeStack::press` drops these keys, so that nothing shows them.
            KeyCode::CapsLock | KeyCode::ScrollLock | KeyCode::NumLock | KeyCode::Media(_) | KeyCode::Modifier(_) => {
                write!(f, "{:?}", self.code)
            }
        }
    }
}
