use std::{iter, ops::Range};

use itertools::Itertools;
use tree_house::{
    Syntax,
    highlighter::{Highlight, Highlighter},
};

use crate::language::Loader;

#[cfg(test)]
mod tests;

/// What a span of highlighted text is, which a theme maps to a style.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, strum::FromRepr)]
#[repr(u8)]
pub enum Kind {
    Attribute,
    Comment,
    Constant,

    /// A variant of an enum or a constructor, such as `Some` in Rust.
    Constructor,

    /// An escape sequence in a string, such as `\n`.
    Escape,

    Function,
    Keyword,

    /// A label, or a lifetime in Rust.
    Label,

    Namespace,
    Number,
    Operator,

    /// A field of a struct or a property of an object.
    Property,

    Punctuation,
    String,

    /// The name of a markup element, such as an HTML tag.
    Tag,

    Type,
    Variable,

    // The kinds of Markdown's elements.
    /// A heading, with its `#` markers.
    Heading,

    Emphasis,
    Strong,
    Strikethrough,

    /// The text, label or URL of a link.
    Link,

    /// The marker of an item of a list, such as `-` or `1.`.
    ListMarker,

    /// A block quote.
    Quote,

    /// Inline code and code blocks. Their text can have other kinds on top, from the code's language.
    Code,

    DiffAddition,
    DiffDeletion,
    DiffChange,
}

impl Kind {
    /// The kind of a query scope, such as `keyword.control.import`: the kind of the longest prefix of the
    /// scope that has one. Some scopes have none, such as `embedded`.
    pub(crate) fn from_scope(mut scope: &str) -> Option<Self> {
        loop {
            let kind = match scope {
                "attribute" => Self::Attribute,
                "comment" => Self::Comment,
                "boolean" | "constant" => Self::Constant,
                "constant.character" | "string" => Self::String,
                "character.special" | "constant.character.escape" | "string.escape" => Self::Escape,
                "constant.numeric" | "float" | "number" => Self::Number,
                "constructor" | "type.enum.variant" => Self::Constructor,
                "diff.plus" => Self::DiffAddition,
                "diff.minus" => Self::DiffDeletion,
                "diff.delta" => Self::DiffChange,
                "function" | "method" => Self::Function,
                "conditional" | "include" | "keyword" | "preproc" | "repeat" => Self::Keyword,
                "label" => Self::Label,
                "markup.bold" => Self::Strong,
                "markup.heading" | "title" => Self::Heading,
                "markup.italic" => Self::Emphasis,
                "markup.link" => Self::Link,
                "markup.list" => Self::ListMarker,
                "markup.quote" => Self::Quote,
                "markup.raw" => Self::Code,
                "markup.strikethrough" => Self::Strikethrough,
                "module" | "namespace" => Self::Namespace,
                // The Rust queries capture the `?` operator and the `derive` of attributes as `special`.
                "operator" | "special" => Self::Operator,
                "punctuation" => Self::Punctuation,
                "tag" => Self::Tag,
                "type" => Self::Type,
                "parameter" | "variable" => Self::Variable,
                "field" | "property" | "variable.member" | "variable.other.member" => Self::Property,
                _ => {
                    scope = scope.rsplit_once('.')?.0;
                    continue;
                }
            };
            return Some(kind);
        }
    }

    /// The highlight that tree-house reports for the captures of this kind.
    pub(crate) fn highlight(self) -> Highlight {
        Highlight::new(self as u32)
    }

    fn from_highlight(highlight: Highlight) -> Self {
        u8::try_from(highlight.get())
            .ok()
            .and_then(Self::from_repr)
            .expect("every highlight that the languages configure is a kind")
    }
}

/// A span of text that has a highlighting kind.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Span {
    /// The bytes of the text that the span covers.
    pub range: Range<u32>,

    pub kind: Kind,
}

/// The highlighted spans of `range` of `text`, which `syntax` was parsed from, as [`Tree::highlights`] describes them.
///
/// [`Tree::highlights`]: crate::Tree::highlights
pub(crate) fn highlights<'tree>(
    syntax: &'tree Syntax,
    text: &'tree str,
    range: Range<u32>,
) -> impl Iterator<Item = Span> + use<'tree> {
    let mut highlighter = Highlighter::new(syntax, text, &Loader, range.clone());
    let mut position = range.start;

    // The pieces of text between the offsets where captures start or end, with the kind of the innermost capture that
    // covers each piece. The highlighter reports the captures that start or end at an offset when it advances there,
    // and the captures that cover the start of the range can start before it.
    let pieces = iter::from_fn(move || {
        while position < range.end {
            let next_event = highlighter.next_event_offset();
            if next_event <= position {
                highlighter.advance();
                continue;
            }

            let end = next_event.min(range.end);
            let kind = highlighter.active_highlights().next_back().map(Kind::from_highlight);
            let piece = (position..end, kind);
            position = end;
            return Some(piece);
        }

        None
    });

    pieces
        .filter_map(|(range, kind)| Some(Span { range, kind: kind? }))
        .coalesce(|previous, next| {
            if previous.kind == next.kind && previous.range.end == next.range.start {
                Ok(Span {
                    range: previous.range.start..next.range.end,
                    kind: previous.kind,
                })
            } else {
                Err((previous, next))
            }
        })
}
