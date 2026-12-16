use std::borrow::Cow;

use itertools::Itertools as _;

use crate::view::lists::{ListCell, ListPart, merge_matched_cells};

#[test]
fn highlight_pieces_preserves_parts_and_merges_matches() {
    let base = ListCell::new([
        (Cow::Borrowed("ab"), ListPart::ChangePrefix),
        (Cow::Borrowed("cd"), ListPart::ChangeRest),
    ])
    .highlighted(std::slice::from_ref(&(1..3)));
    assert_eq!(
        base.text
            .iter()
            .map(|piece| (piece.text.as_ref(), piece.kind.part, piece.kind.is_matched))
            .collect_vec(),
        [
            ("a", ListPart::ChangePrefix, false),
            ("b", ListPart::ChangePrefix, true),
            ("c", ListPart::ChangeRest, true),
            ("d", ListPart::ChangeRest, false),
        ]
    );

    let extra = ListCell::new([
        (Cow::Borrowed("ab"), ListPart::ChangePrefix),
        (Cow::Borrowed("cd"), ListPart::ChangeRest),
    ])
    .highlighted(std::slice::from_ref(&(3..4)));
    let merged = merge_matched_cells(vec![base], vec![extra]);
    assert_eq!(
        merged[0]
            .text
            .iter()
            .map(|piece| (piece.text.as_ref(), piece.kind.is_matched))
            .collect_vec(),
        [("a", false), ("b", true), ("c", true), ("d", true)]
    );
}
