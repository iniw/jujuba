//! A revset with the kinds of its syntax, which the app finds once, so that a frame doesn't parse it.

use std::{
    sync::{Arc, atomic::AtomicBool},
    time::Instant,
};

use jujuba_syntax::{Kind, Language, Tree};

/// A revset of jj, split into the pieces of its syntax, by whose kinds the view colours it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HighlightedRevset(Vec<(String, Option<Kind>)>);

impl HighlightedRevset {
    /// `revset` with the kinds of its syntax, from a parse that stops at `deadline`, which a revset of a few words
    /// never reaches. A revset that doesn't parse has no kinds.
    pub(crate) fn parse(revset: &str, deadline: Instant) -> Self {
        let tree = Tree::parse(Language::Revset, Arc::from(revset), deadline, &AtomicBool::new(false));
        let mut pieces = Vec::new();
        let mut end = 0;

        if let Ok(tree) = &tree {
            for span in tree.highlights(0..revset.len()) {
                let (start, stop) = (span.range.start as usize, span.range.end as usize);
                if start < end || !revset.is_char_boundary(start) || !revset.is_char_boundary(stop) {
                    continue;
                }

                pieces.push((revset[end..start].to_owned(), None));
                pieces.push((revset[start..stop].to_owned(), Some(span.kind)));
                end = stop;
            }
        }

        pieces.push((revset[end..].to_owned(), None));
        pieces.retain(|(text, _)| !text.is_empty());

        Self(pieces)
    }

    /// The pieces of the revset, in order, each with the kind of its syntax if it has one.
    pub fn pieces(&self) -> impl Iterator<Item = (&str, Option<Kind>)> {
        self.0.iter().map(|(text, kind)| (text.as_str(), *kind))
    }
}
