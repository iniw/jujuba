//! jujuba: an [`Input`] that reads a `&str`, which unlike a rope needs no index of the text.

use std::ops;

use crate::Input;

pub struct StrInput<'a> {
    text: &'a str,
    cursor: &'a str,
}

impl<'a> StrInput<'a> {
    pub fn new(text: &'a str) -> Self {
        StrInput { text, cursor: text }
    }
}

impl<'a> Input for StrInput<'a> {
    type Cursor = &'a str;

    fn cursor_at(&mut self, _offset: u32) -> &mut &'a str {
        // The cursor of a `&str` has one chunk, the whole text, at offset 0, so it serves every offset.
        self.cursor = self.text;
        &mut self.cursor
    }

    fn eq(&mut self, range1: ops::Range<u32>, range2: ops::Range<u32>) -> bool {
        let bytes = self.text.as_bytes();
        bytes[range1.start as usize..range1.end as usize] == bytes[range2.start as usize..range2.end as usize]
    }
}
