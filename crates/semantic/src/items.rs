//! The syntax that the search compares, as difftastic models it.
//!
//! Each node of a syntax tree becomes an atom or a list. An atom is a token that the search compares as a whole, such
//! as an identifier, a number, a comment or a string. A list is a node with children, such as a block or the arguments
//! of a call. When the first and last children of a node are a pair of delimiters, such as `(` and `)`, the list holds
//! them as its own rather than as atoms, so that the search can keep both delimiters unchanged while the items between
//! them change, or mark both as added when code moves into new parentheses. An atom or a list that only one side has is
//! novel, and the semantic mode highlights the novel atoms and the delimiters of the novel lists.

use std::iter;
use std::ops::Range;

use itertools::Either;
use jujuba_syntax::{Language, Node};
use xxhash_rust::xxh3::{Xxh3Default, xxh3_64_with_seed};

use crate::{Budget, Failure, FallbackReason};

/// The syntax of one side of a region: the subtrees of its entries, as items in pre-order, with the end of each list
/// after its items. Its buffers are kept from one region to the next.
#[derive(Default)]
pub(crate) struct Items<'tree> {
    pub(crate) items: Vec<Item>,

    /// The text that the items lie in.
    text: &'tree str,

    /// The hashes of the tokens of the items in order, which are the atoms and the delimiters of the lists. Two texts
    /// with the same tokens differ only in whitespace or in the nesting of their nodes, which the semantic mode
    /// doesn't highlight.
    pub(crate) tokens: Vec<u64>,

    /// What the conversion does next.
    steps: Vec<Step<'tree>>,

    /// The entries of the node that the conversion looks at.
    children: Vec<Entry<'tree>>,
}

impl<'tree> Items<'tree> {
    /// Replaces the items with those of `entries`, which lie in `text`, and of the nodes in them.
    ///
    /// A node that has a delimiter, such as `(`, as its first child and the matching delimiter as its last child
    /// becomes a list with those delimiters, and any other node with several children becomes a list without
    /// delimiters. A node with one child becomes that child. Comments, strings and leaf nodes without spaces become
    /// atoms. The parts between the spaces of the other leaf nodes, and the words of the text between the children of
    /// a node, become atoms too.
    ///
    /// The tree of a language injected into the file, such as the arguments of a Rust macro, which the queries parse
    /// as a Rust file, has errors where the file has none, because its text is only a fragment. So in such a tree, an
    /// error node becomes a list like any other node, and a token that the parser inserted is left out.
    ///
    /// Fails with [`FallbackReason::SyntaxError`] when the entries hold an error node of the file's own tree, or a
    /// token that the parser inserted in it because the text lacks it, and with [`FallbackReason::TooComplex`] when
    /// the budget runs out.
    pub(crate) fn convert(
        &mut self,
        text: &'tree str,
        entries: &[Entry<'tree>],
        budget: &mut Budget,
    ) -> Result<(), Failure> {
        self.text = text;
        self.items.clear();
        self.tokens.clear();
        self.steps.clear();
        self.steps.extend(entries.iter().rev().map(|entry| Step::Convert {
            entry: entry.clone(),
            depth: 0,
        }));

        while let Some(step) = self.steps.pop() {
            budget.spend(1)?;

            match step {
                Step::Convert {
                    entry: Entry::Token(range),
                    depth,
                } => self.push_atom(text, AtomKind::Plain, range, depth),
                Step::Convert {
                    entry: Entry::Missing(_),
                    ..
                } => return Err(FallbackReason::SyntaxError.into()),
                Step::Convert {
                    entry: Entry::Node(node),
                    depth,
                } => {
                    if node.is_error() && !node.is_injected() {
                        return Err(FallbackReason::SyntaxError.into());
                    }
                    if let Some(atom) = AtomKind::of_node(&node) {
                        self.push_atom(text, atom, node.byte_range(), depth);
                        continue;
                    }

                    self.children.clear();
                    push_entries(&node, text, &mut self.children, budget)?;
                    let delimiters = delimiters(&self.children, text);

                    match &self.children[..] {
                        [] => continue,
                        [only] if delimiters.is_none() => {
                            self.steps.push(Step::Convert {
                                entry: only.clone(),
                                depth,
                            });
                            continue;
                        }
                        _ => {}
                    }

                    let range = node.byte_range();
                    let (open, close, inner) = match delimiters {
                        Some((open, close)) => (open, close, &self.children[1..self.children.len() - 1]),
                        None => (range.start..range.start, range.end..range.end, &self.children[..]),
                    };

                    let list = self.items.len();
                    self.items.push(Item {
                        kind: ItemKind::List,
                        bytes: to_u32(&open),
                        next: 0,
                        depth,
                        hash: 0,
                    });
                    self.steps.push(Step::End { list, close });
                    self.steps.extend(inner.iter().rev().map(|entry| Step::Convert {
                        entry: entry.clone(),
                        depth: depth + 1,
                    }));
                }
                Step::End { list, close } => {
                    let index = self.items.len() as u32;
                    self.items.push(Item {
                        kind: ItemKind::End,
                        hash: AtomKind::Plain.token_hash(&text[close.clone()]),
                        bytes: to_u32(&close),
                        next: index + 1,
                        depth: self.items[list].depth,
                    });
                    self.items[list].next = index + 1;
                }
            }
        }

        // A list hashes its delimiters and the hashes of its items, which come after it.
        for index in (0..self.items.len()).rev() {
            let item = &self.items[index];
            if item.kind != ItemKind::List {
                continue;
            }

            let end = item.next as usize - 1;
            let mut hash = Xxh3Default::new();
            hash.update(&AtomKind::Plain.token_hash(slice(text, &item.bytes)).to_le_bytes());

            let mut child = index + 1;
            while child < end {
                hash.update(&self.items[child].hash.to_le_bytes());
                child = self.items[child].next as usize;
            }

            hash.update(&self.items[end].hash.to_le_bytes());
            self.items[index].hash = hash.digest();
        }

        // A delimiter counts as the same token as an atom with its text, so that a parse that turns `|` from a
        // delimiter into text doesn't change the tokens.
        self.tokens.extend(
            self.items
                .iter()
                .filter(|item| !item.bytes.is_empty())
                .map(|item| match item.kind {
                    ItemKind::Atom(_) | ItemKind::End => item.hash,
                    ItemKind::List => AtomKind::Plain.token_hash(slice(text, &item.bytes)),
                }),
        );

        Ok(())
    }

    /// The text of an atom or of a delimiter.
    pub(crate) fn text_of(&self, item: &Item) -> &'tree str {
        slice(self.text, &item.bytes)
    }

    /// The index of the atom whose bytes hold `range`, if there is one. The items are in the order of their bytes, and
    /// an atom holds no other item, so it is the last item with bytes that starts at or before `range`.
    pub(crate) fn atom_holding(&self, range: &Range<usize>) -> Option<u32> {
        let after = self
            .items
            .partition_point(|item| item.bytes.start as usize <= range.start);
        let index = (0..after).rev().find(|&index| !self.items[index].bytes.is_empty())?;
        let item = &self.items[index];

        (matches!(item.kind, ItemKind::Atom(_)) && range.end <= item.bytes.end as usize).then_some(index as u32)
    }

    /// The index of the item whose token, an atom or a delimiter, starts at `byte`, if there is one.
    pub(crate) fn token_at(&self, byte: usize) -> Option<u32> {
        let first = self.items.partition_point(|item| (item.bytes.start as usize) < byte);

        (first..self.items.len())
            .take_while(|&index| self.items[index].bytes.start as usize == byte)
            .find(|&index| !self.items[index].bytes.is_empty())
            .map(|index| index as u32)
    }

    /// The `bytes` of the text that the items lie in.
    pub(crate) fn text_at(&self, bytes: &Range<usize>) -> &'tree str {
        &self.text[bytes.clone()]
    }

    /// Whether the item at `index` and the item at `other_index` of `other` are lists with the same delimiters.
    pub(crate) fn same_delimiters(&self, index: u32, other: &Items, other_index: u32) -> bool {
        let (item, other_item) = (&self.items[index as usize], &other.items[other_index as usize]);
        if item.kind != ItemKind::List || other_item.kind != ItemKind::List {
            return false;
        }

        let (end, other_end) = (
            &self.items[item.next as usize - 1],
            &other.items[other_item.next as usize - 1],
        );

        self.text_of(item) == other.text_of(other_item) && self.text_of(end) == other.text_of(other_end)
    }

    fn push_atom(&mut self, text: &str, kind: AtomKind, range: Range<usize>, depth: u32) {
        let index = self.items.len() as u32;
        let bytes = to_u32(&range);
        self.items.push(Item {
            kind: ItemKind::Atom(kind),
            hash: kind.token_hash(slice(text, &bytes)),
            bytes,
            next: index + 1,
            depth,
        });
    }
}

/// A part of a node's text that the semantic diff compares: a child node, or a token of text that no child covers.
#[derive(Clone)]
pub(crate) enum Entry<'tree> {
    Node(Node<'tree>),

    /// A word of text between the children of a node, such as a word of a paragraph in Markdown, or a part of a leaf
    /// node between spaces.
    Token(Range<usize>),

    /// A token that the parser inserted at this byte because the text lacks it, such as the `}` of a block that isn't
    /// closed yet.
    Missing(usize),
}

impl Entry<'_> {
    pub(crate) fn byte_range(&self) -> Range<usize> {
        match self {
            Entry::Node(node) => node.byte_range(),
            Entry::Token(range) => range.clone(),
            Entry::Missing(byte) => *byte..*byte,
        }
    }

    /// Whether this entry and `other` are nodes of the same kind or both tokens.
    pub(crate) fn same_kind(&self, other: &Entry) -> bool {
        match (self, other) {
            (Entry::Node(node), Entry::Node(other)) => node.kind() == other.kind(),
            (Entry::Token(_), Entry::Token(_)) | (Entry::Missing(_), Entry::Missing(_)) => true,
            _ => false,
        }
    }
}

/// An atom, a list or the end of a list, in the order of the text.
#[derive(Clone, Debug)]
pub(crate) struct Item {
    pub(crate) kind: ItemKind,

    /// The bytes of an atom, of a list's opening delimiter, or of the closing delimiter at the end of a list. A list
    /// without delimiters has empty ranges at its start and its end.
    pub(crate) bytes: Range<u32>,

    /// The index of the item after this one and everything in it: the next item that the same list holds, or the end
    /// of that list.
    pub(crate) next: u32,

    /// The number of lists that hold the item.
    pub(crate) depth: u32,

    /// A hash of the item's text and structure, which is the same for items that the search considers unchanged.
    pub(crate) hash: u64,
}

impl Item {
    /// The bytes of the item, as [`Item::bytes`] holds them.
    pub(crate) fn byte_range(&self) -> Range<usize> {
        self.bytes.start as usize..self.bytes.end as usize
    }

    /// The bytes of the token of the item, an atom or a delimiter, or `None` for the empty delimiters of a list
    /// without delimiters.
    pub(crate) fn token_bytes(&self) -> Option<Range<usize>> {
        (!self.bytes.is_empty()).then(|| self.byte_range())
    }

    /// Whether this item and `other` are the same atom or the same list, with the same items.
    pub(crate) fn same_content(&self, other: &Item) -> bool {
        self.hash == other.hash && self.kind == other.kind
    }

    /// The bytes from the start of the item to the end of everything in it, given the items that it belongs to.
    pub(crate) fn span(&self, items: &[Item]) -> Range<u32> {
        match self.kind {
            ItemKind::List => self.bytes.start..items[self.next as usize - 1].bytes.end,
            ItemKind::Atom(_) | ItemKind::End => self.bytes.clone(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ItemKind {
    Atom(AtomKind),
    List,

    /// The end of the list whose items precede it.
    End,
}

/// How the search compares an atom with a different atom.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AtomKind {
    /// An atom that is highlighted as a whole, such as an identifier or a number.
    Plain,

    /// A comment, which counts as unchanged when only the spaces at the start or end of its lines changed, such as
    /// their indentation.
    Comment,

    /// A string, which counts as unchanged only when its text is the same, spaces included.
    String,
}

impl AtomKind {
    /// The kind of atom that `node` is as a whole, if the search doesn't look at its children. Only named nodes are
    /// comments or strings.
    pub(crate) fn of_node(node: &Node) -> Option<Self> {
        if !node.is_named() {
            return None;
        }

        let kind = node.kind();
        if kind.ends_with("comment") || kind == "Comment" {
            return Some(Self::Comment);
        }

        // Some grammars use the same name for text values that other grammars use for structured nodes.
        let is_string = match kind {
            "literal" => node.language() == Language::Sql,
            "text" => matches!(node.language(), Language::GoTemplate | Language::Html),
            "value" => matches!(node.language(), Language::Ini | Language::Properties),
            "AttValue"
            | "CharData"
            | "ansi_c_string"
            | "bare_string"
            | "block_scalar"
            | "char_literal"
            | "code_span"
            | "double_quote_scalar"
            | "double_quoted_string"
            | "expandable_here_string_literal"
            | "expandable_string_literal"
            | "heredoc_body"
            | "indented_string_expression"
            | "interpreted_string_literal"
            | "json_string"
            | "quoted_attribute_value"
            | "quoted_string"
            | "quoted_template"
            | "raw_string"
            | "raw_string_literal"
            | "rune_literal"
            | "single_quote_scalar"
            | "single_quoted_string"
            | "string"
            | "string_expression"
            | "string_lit"
            | "string_literal"
            | "string_value"
            | "template_literal"
            | "template_string"
            | "translated_string" => true,
            _ => false,
        };

        is_string.then_some(Self::String)
    }

    /// The hash of an atom of this kind with `text`, which is the same for atoms that the search considers unchanged.
    fn token_hash(self, text: &str) -> u64 {
        match self {
            // The lines of a comment that moved into a block are indented further, but the comment says the same.
            AtomKind::Comment => {
                let mut hash = Xxh3Default::new();
                hash.update(&[self as u8]);

                for line in text.lines() {
                    hash.update(line.trim_matches(is_space).as_bytes());
                    hash.update(b"\n");
                }

                hash.digest()
            }
            AtomKind::Plain | AtomKind::String => xxh3_64_with_seed(text.as_bytes(), self as u64),
        }
    }
}

/// A reader of the entries of `node` from around `byte` onward: from the word before `byte` and the spaces after it.
/// The word can be text between the children of the node, which the reader can only tell apart from a child by reading
/// the children from the one that holds the word's start. Starting there also reads a child without text in the spaces
/// before `byte`, such as a token that the parser inserted after `=` in `a = ;`.
pub(crate) fn entry_reader<'text, 'tree>(
    node: &Node<'tree>,
    byte: usize,
    text: &'text str,
) -> EntryReader<'text, 'tree, impl Iterator<Item = Node<'tree>> + use<'tree>> {
    let range = node.byte_range();
    let before = &text[range.start..byte.clamp(range.start, range.end)];
    let start = range.start
        + before
            .trim_end_matches(is_space)
            .trim_end_matches(|c| !is_space(c))
            .len();

    EntryReader {
        children: node.children_from(start),
        text,
        covered: start,
        end: range.end,
        finished: false,
    }
}

/// Reads the entries of a node from a byte onward: its children, the words of the text between them, and the tokens
/// that the parser inserted in the file's own tree. Children whose text is only spaces hold no token and are left out,
/// unless they are error nodes of the file's own tree.
pub(crate) struct EntryReader<'text, 'tree, I: Iterator<Item = Node<'tree>>> {
    children: I,
    text: &'text str,

    /// The end of the text that the entries read so far cover.
    covered: usize,

    /// The end of the node.
    end: usize,

    finished: bool,
}

impl<'tree, I: Iterator<Item = Node<'tree>>> EntryReader<'_, 'tree, I> {
    /// Appends the next child to `entries`, with the words before it, or, after the last child, the words after it.
    /// Returns whether it appended anything.
    pub(crate) fn read(&mut self, entries: &mut Vec<Entry<'tree>>) -> bool {
        if self.finished {
            return false;
        }

        for child in self.children.by_ref() {
            let range = child.byte_range();
            if range.is_empty() && holds_missing(&child) {
                push_words(self.text, self.covered..range.start, entries);
                self.covered = self.covered.max(range.start);
                entries.push(Entry::Missing(range.start));
                return true;
            }
            if is_blank(&self.text[range.clone()]) && !(child.is_error() && !child.is_injected()) {
                continue;
            }

            push_words(self.text, self.covered..range.start, entries);
            self.covered = self.covered.max(range.end);
            entries.push(Entry::Node(child));
            return true;
        }

        self.finished = true;
        let count = entries.len();
        push_words(self.text, self.covered..self.end, entries);

        entries.len() > count
    }
}

/// Whether `c` is whitespace between tokens in the grammars of the `jujuba-syntax` crate: a space, a tab, a line break,
/// a vertical tab or a form feed. Other whitespace, such as a no-break space, is text whose changes the semantic mode
/// highlights.
pub(crate) fn is_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r' | '\u{b}' | '\u{c}')
}

/// Whether `text` has no characters but [spaces](is_space).
pub(crate) fn is_blank(text: &str) -> bool {
    text.chars().all(is_space)
}

/// The byte ranges of the words of `text` without the [spaces](is_space) between them: the [`jujuba_diff::words`], with other
/// whitespace, such as a no-break space, kept as words of its own.
pub(crate) fn words(text: &str) -> impl Iterator<Item = Range<usize>> + '_ {
    jujuba_diff::words(text).flat_map(move |word| {
        let word_text = &text[word.clone()];
        if !word_text.starts_with(char::is_whitespace) {
            return Either::Left(iter::once(word));
        }

        // `jujuba_diff::words` joins all whitespace into one word, so the whitespace that isn't a space is split out of it.
        Either::Right(
            word_text
                .split(is_space)
                .filter(|piece| !piece.is_empty())
                .map(move |piece| {
                    let start = word.start + (piece.as_ptr() as usize - word_text.as_ptr() as usize);

                    start..start + piece.len()
                }),
        )
    })
}

/// The bytes `range` of `text`.
pub(crate) fn slice<'text>(text: &'text str, range: &Range<u32>) -> &'text str {
    &text[range.start as usize..range.end as usize]
}

/// Converts a byte range of a text that a syntax tree was parsed from, which is shorter than 512 MiB.
pub(crate) fn to_u32(range: &Range<usize>) -> Range<u32> {
    range.start as u32..range.end as u32
}

enum Step<'tree> {
    Convert {
        entry: Entry<'tree>,
        depth: u32,
    },

    /// Ends the list at `list` in the items, after its items.
    End {
        list: usize,
        close: Range<usize>,
    },
}

/// Appends the entries of `node` to `entries`. A leaf node is one token, or a token for each part of it between
/// spaces, such as each word of a YAML scalar, so that a space added to a leaf highlights only what it added. The
/// entries of another node are those that [`entry_reader`] reads.
fn push_entries<'tree>(
    node: &Node<'tree>,
    text: &str,
    entries: &mut Vec<Entry<'tree>>,
    budget: &mut Budget,
) -> Result<(), Failure> {
    let range = node.byte_range();
    if node.has_children() {
        let mut reader = entry_reader(node, range.start, text);
        while reader.read(entries) {
            budget.tick()?;
        }
        return Ok(());
    }

    // A leaf's text can include spaces around its token, such as the space after the `2.` of a Markdown list item.
    let leaf = &text[range.clone()];
    entries.extend(leaf.split(is_space).filter(|part| !part.is_empty()).map(|part| {
        let start = range.start + (part.as_ptr() as usize - leaf.as_ptr() as usize);

        Entry::Token(start..start + part.len())
    }));

    Ok(())
}

/// Whether `node`, a node without text, is or holds a node that the parser inserted in the file's own tree because the
/// text lacks it, such as the value of `a = ;` in Nix, which is an expression without text that holds a missing
/// identifier.
fn holds_missing(node: &Node) -> bool {
    let mut nodes = vec![node.clone()];
    while let Some(node) = nodes.pop() {
        if node.is_missing() && !node.is_injected() {
            return true;
        }

        nodes.extend(node.children());
    }

    false
}

/// Appends the [`words`] of `range` of `text` as tokens. The range is empty when it starts at or after its end, such as
/// between a child and the next child when an error node overlaps them.
fn push_words(text: &str, range: Range<usize>, entries: &mut Vec<Entry>) {
    if range.start >= range.end {
        return;
    }

    let words_text = &text[range.clone()];
    // The text between two children is nearly always empty or spaces.
    if is_blank(words_text) {
        return;
    }

    entries.extend(words(words_text).map(|word| Entry::Token(range.start + word.start..range.start + word.end)));
}

/// The byte ranges of the opening and closing delimiters of a node with `children`, if its first and last children are
/// a pair of delimiters, such as `(` and `)`.
fn delimiters(children: &[Entry], text: &str) -> Option<(Range<usize>, Range<usize>)> {
    let [Entry::Node(first), .., Entry::Node(last)] = children else {
        return None;
    };
    if first.is_named() || last.is_named() {
        return None;
    }

    let (open, close) = (first.byte_range(), last.byte_range());
    let pair = (&text[open.clone()], &text[close.clone()]);

    matches!(
        pair,
        ("(", ")") | ("[", "]") | ("{" | "${", "}") | ("<", ">") | ("|", "|")
    )
    .then_some((open, close))
}
