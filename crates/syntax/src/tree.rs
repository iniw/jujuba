use std::{
    ops::Range,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use itertools::Itertools;
use ropey::RopeSlice;
use tree_house::Syntax;
use tree_house_bindings::{InputEdit, Point};

use crate::{
    Node, Span, highlight,
    language::{Grammar, Language, Loader},
    node::Hosts,
};

#[cfg(test)]
mod tests;

/// The syntax tree of one version of a file, together with the trees of the languages injected into it, such as the
/// code blocks of a Markdown file.
///
/// It keeps the text that it was parsed from, so that highlighting and reparsing can't be given a different text.
///
/// A tree takes 30 to 110 times as much memory as its text, and dropping the tree of a 300 KB file takes 1 to 2 ms. So
/// a cache of trees should weigh its entries by the size of their text and drop them on a worker thread. A diff should
/// parse one side and reparse the other from the hunks, which is much faster than a second parse.
#[derive(Debug)]
pub struct Tree {
    language: Language,
    text: Arc<str>,
    syntax: Syntax,
    hosts: Hosts,
}

impl Tree {
    /// Parses `text` as `language`.
    ///
    /// The parse stops with [`ParseError::Timeout`] at `deadline`, and with [`ParseError::Cancelled`] soon after
    /// `cancel` is set. A parse that meets a language for the first time, as the file's language or as an injected one,
    /// also compiles the language's queries, which takes up to 100 ms within the deadline. [`Language::load_all`] does
    /// that ahead of time.
    pub fn parse(
        language: Language,
        text: Arc<str>,
        deadline: Instant,
        cancel: &AtomicBool,
    ) -> Result<Self, ParseError> {
        // tree-house's `Syntax::new` can't be cancelled, so this parses the empty text, which is instant, and then
        // reparses it after an edit that inserts the whole text, which can be cancelled.
        let syntax = Syntax::new(
            RopeSlice::from(""),
            Grammar::Language(language).into(),
            deadline.saturating_duration_since(Instant::now()),
            &Loader,
        )
        .map_err(ParseError::from_tree_house)?;
        let empty = Self {
            language,
            text: Arc::from(""),
            hosts: Hosts::new(&syntax),
            syntax,
        };
        let edit = Edit {
            old: 0..0,
            new: 0..text.len(),
        };

        empty.reparse(text, &[edit], deadline, cancel)
    }

    /// Parses `text`, a new version of this tree's text, and reuses the parts of this tree that `edits` leave
    /// unchanged, which is much faster than parsing it from scratch. This tree stays as it is. An edit of a tree takes
    /// as long as the tree is deep, so where the edits would take longer than a parse, such as for many edits of a
    /// long chain of additions, this parses the text from scratch.
    ///
    /// `edits` must be sorted, must not overlap, and must cover every difference between the two texts. Debug builds
    /// check that the text outside of the edits is the same in both texts, but release builds don't, and parse the new
    /// text wrongly when it isn't. The deadline and the cancellation flag work as for [`Tree::parse`].
    ///
    /// The new tree can differ from a parse of the new text from scratch where the text has errors, because
    /// tree-sitter recovers from them depending on the nodes that it reuses, and so can the trees of the same text at
    /// different offsets. For example, the inline nodes of the Markdown `e~~,\n```` differ after an edit that changes
    /// nothing, and the arguments of the Rust macro `vec![1, 2]`, which the queries parse as a Rust file, parse into
    /// different nodes 300 and 400 bytes into a file, and differently again when a reparse moves them from one offset
    /// to the other. The semantic diff should expect such differences around errors.
    ///
    /// # Panics
    ///
    /// If an edit lies outside of its text, if the edits aren't sorted or overlap, or if the bytes between the edits
    /// don't have the same length in both texts.
    pub fn reparse(
        &self,
        text: Arc<str>,
        edits: &[Edit],
        deadline: Instant,
        cancel: &AtomicBool,
    ) -> Result<Self, ParseError> {
        // tree-house refuses texts of 512 MiB or more, but only after `Syntax::edit`, whose arithmetic overflows for
        // texts of 2 GiB or more. Below the limit, every offset of an edit fits in tree-sitter's `u32`.
        const MAX_LEN: usize = 512 << 20;
        if self.text.len() >= MAX_LEN || text.len() >= MAX_LEN {
            return Err(ParseError::TooLarge);
        }

        let mut syntax = self.syntax.clone();
        // The edits stop at the deadline, at the cancellation, and after about as long as a parse of the new text would
        // take at 10 MB/s, in which case the text is parsed from scratch.
        let cancelled = || cancel.load(Ordering::Relaxed);
        let give_up = Instant::now() + Duration::from_micros(text.len() as u64 / 10).max(Duration::from_millis(1));
        let mut too_slow = false;
        let edited = syntax.edit_until(&input_edits(&self.text, &text, edits), || {
            let now = Instant::now();
            too_slow = now >= give_up;

            cancelled() || now >= deadline || too_slow
        });
        if !edited {
            return if cancelled() {
                Err(ParseError::Cancelled)
            } else if Instant::now() >= deadline {
                Err(ParseError::Timeout)
            } else {
                debug_assert!(too_slow);

                Self::parse(self.language, text, deadline, cancel)
            };
        }

        syntax
            .parse(
                RopeSlice::from(&*text),
                deadline.saturating_duration_since(Instant::now()),
                Some(cancel),
                &Loader,
            )
            .map_err(ParseError::from_tree_house)?;

        Ok(Self {
            language: self.language,
            text,
            hosts: Hosts::new(&syntax),
            syntax,
        })
    }

    pub fn language(&self) -> Language {
        self.language
    }

    /// The text that the tree was parsed from.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// The root node of the file's own tree.
    pub fn root(&self) -> Node<'_> {
        Node::root(&self.syntax, &self.hosts)
    }

    /// The highlighted spans of `range` of the text. A range that goes past the end of the text is cut there.
    ///
    /// The spans come in the order of the text, don't overlap and lie within the range. Where captures nest, the
    /// innermost one gives the kind. Adjacent spans have different kinds, and text that no capture highlights has no
    /// span. The spans of a range are those of the whole text cut to the range, unless a capture that starts before
    /// the range covers more than about 500 others, such as the names of a long `#[derive(…)]` in Rust: tree-sitter
    /// tracks a limited number of matches at once and drops the oldest.
    ///
    /// Each call has a fixed cost of a few microseconds, so a view should highlight each run of visible rows with one
    /// call. Highlighting 50 lines of a large file takes under 0.1 ms, and the whole file tens of milliseconds.
    ///
    /// A highlight can't be cancelled, and the spans of text nested deeper than 65,535 levels, such as the inside of a
    /// JSON file of 100,000 nested arrays, take seconds to compute and have no kind. So the app should highlight the
    /// visible rows rather than whole large files.
    pub fn highlights(&self, range: Range<usize>) -> impl Iterator<Item = Span> + '_ {
        let end = range.end.min(self.text.len());

        highlight::highlights(&self.syntax, &self.text, to_u32(range.start.min(end))..to_u32(end))
    }
}

/// The reason why a parse failed.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum ParseError {
    #[error("The parse didn't finish before its deadline")]
    Timeout,

    #[error("The parse was cancelled")]
    Cancelled,

    /// The text is 512 MiB or larger, which tree-sitter can't parse in a useful time.
    #[error("The text is too large to parse")]
    TooLarge,
}

impl ParseError {
    fn from_tree_house(error: tree_house::Error) -> Self {
        match error {
            tree_house::Error::Timeout => Self::Timeout,
            tree_house::Error::Cancelled => Self::Cancelled,
            tree_house::Error::ExceededMaximumSize => Self::TooLarge,
            // `Loader` has a configuration for every language, and the test that loads every grammar checks their ABI.
            // tree-house computes the ranges of injections from the nodes of their parent's tree, which are sorted and
            // don't overlap, and it never returns `Unknown`.
            tree_house::Error::NoRootConfig
            | tree_house::Error::IncompatibleGrammar(..)
            | tree_house::Error::InvalidRanges
            | tree_house::Error::Unknown => panic!("tree-house failed to parse: {error}"),
        }
    }
}

/// A replacement of a byte range of an old version of a text with a byte range of its new version, such as a hunk of a
/// line diff.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Edit {
    pub old: Range<usize>,
    pub new: Range<usize>,
}

/// Converts `edits` from `old` to `new` to tree-sitter's edits.
///
/// tree-house applies the edits from the last to the first, so the positions of each edit are those of the old text,
/// as if no earlier edit had changed it: its new end is its start plus the length of its replacement. Rows count from 0
/// and columns count bytes.
///
/// An insertion at the start of the text would move the start of the range that the root's tree covers, and tree-house
/// then parses the whole text again rather than reuse the tree. So such an insertion becomes an edit that replaces the
/// old text's first character with the inserted text followed by that character.
fn input_edits(old: &str, new: &str, edits: &[Edit]) -> Vec<InputEdit> {
    let first_character = old.chars().next().map_or(0, char::len_utf8);
    // An edit may start or end inside a character, which slicing a `str` would panic on.
    let (old, new) = (old.as_bytes(), new.as_bytes());

    // The ends of the previous edit in both texts, and its end point in the old text.
    let (mut old_end, mut new_end, mut end_point) = (0, 0, Point::ZERO);
    let mut input_edits = edits
        .iter()
        .map(|edit| {
            assert!(
                old_end <= edit.old.start && edit.old.start <= edit.old.end && edit.old.end <= old.len(),
                "the edit {edit:?} must lie within the old text, after the previous edit"
            );
            assert!(
                new_end <= edit.new.start && edit.new.start <= edit.new.end && edit.new.end <= new.len(),
                "the edit {edit:?} must lie within the new text, after the previous edit"
            );
            assert_eq!(
                edit.old.start - old_end,
                edit.new.start - new_end,
                "the bytes before the edit {edit:?} must have the same length in both texts"
            );
            debug_assert_eq!(old[old_end..edit.old.start], new[new_end..edit.new.start]);

            let start_point = point_after(end_point, &old[old_end..edit.old.start]);
            (old_end, new_end) = (edit.old.end, edit.new.end);
            end_point = point_after(start_point, &old[edit.old.clone()]);

            InputEdit {
                start_byte: to_u32(edit.old.start),
                old_end_byte: to_u32(edit.old.end),
                new_end_byte: to_u32(edit.old.start + edit.new.len()),
                start_point,
                old_end_point: end_point,
                new_end_point: point_after(start_point, &new[edit.new.clone()]),
            }
        })
        .collect_vec();
    assert_eq!(
        old.len() - old_end,
        new.len() - new_end,
        "the bytes after the last edit must have the same length in both texts"
    );
    debug_assert_eq!(old[old_end..], new[new_end..]);

    // The first character of the old text follows the insertion in the new text, unless the next edit changes it.
    if let [insertion, rest @ ..] = &mut input_edits[..]
        && insertion.start_byte == 0
        && insertion.old_end_byte == 0
        && first_character > 0
        && rest
            .first()
            .is_none_or(|next| next.start_byte >= to_u32(first_character))
    {
        let inserted = insertion.new_end_byte as usize;
        insertion.old_end_byte = to_u32(first_character);
        insertion.new_end_byte = to_u32(inserted + first_character);
        insertion.old_end_point = point_after(Point::ZERO, &old[..first_character]);
        insertion.new_end_point = point_after(Point::ZERO, &new[..inserted + first_character]);
    }

    input_edits
}

/// The position after `text` when it starts at `start`.
fn point_after(start: Point, text: &[u8]) -> Point {
    match text.iter().rposition(|&byte| byte == b'\n') {
        Some(last_newline) => Point {
            row: start.row + to_u32(text.iter().filter(|&&byte| byte == b'\n').count()),
            col: to_u32(text.len() - last_newline - 1),
        },
        None => Point {
            row: start.row,
            col: start.col + to_u32(text.len()),
        },
    }
}

/// Converts a byte offset or count to tree-sitter's type.
///
/// # Panics
///
/// If `offset` doesn't fit, which `Tree::reparse` rules out by refusing texts of 512 MiB or more.
fn to_u32(offset: usize) -> u32 {
    u32::try_from(offset).expect("the text is shorter than 512 MiB")
}
