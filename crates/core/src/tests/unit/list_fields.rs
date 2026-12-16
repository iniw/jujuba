use jujuba_diff::RowKind;
use jujuba_model::{LineNumber, RepoPath};

use crate::app::list_fields::{ListField, ListSearchFields, diff_match_place_and_text};

#[test]
fn field_ranges_maps_cross_field_and_skips_empty_fields() {
    let fields = ListSearchFields::from(vec![
        (ListField::CommitOldest, "abcd".to_owned()),
        (ListField::Status, String::new()),
        (ListField::Place, "lib.rs:10".to_owned()),
        (ListField::Text, "hello café".to_owned()),
    ]);

    assert_eq!(fields.text(), "abcd lib.rs:10 hello café");
    // Match spanning the end of CommitOldest ("cd"), the space, and the start of Place ("lib").
    let cross = std::slice::from_ref(&(2..8));
    assert_eq!(
        fields.field_ranges(cross, ListField::CommitOldest),
        std::slice::from_ref(&(2..4))
    );
    assert_eq!(
        fields.field_ranges(cross, ListField::Place),
        std::slice::from_ref(&(0..3))
    );
    assert_eq!(fields.field_ranges(cross, ListField::Text), []);

    // Match inside UTF-8 multibyte character is safely dropped rather than panicking.
    let text_start = "abcd lib.rs:10 ".len() as u32;
    let bad_utf8 = text_start + 9..text_start + 10; // middle of 'é'
    assert_eq!(
        fields.field_ranges(std::slice::from_ref(&bad_utf8), ListField::Text),
        []
    );

    // Exact UTF-8 character range succeeds.
    let good_utf8 = text_start + 6..text_start + 11; // "café"
    assert_eq!(
        fields.field_ranges(std::slice::from_ref(&good_utf8), ListField::Text),
        std::slice::from_ref(&(6..11))
    );
}

#[test]
fn diff_match_place_formats_added_removed_and_missing_rows() {
    let path = RepoPath::new("src/lib.rs");
    assert_eq!(
        diff_match_place_and_text(
            &path,
            Some((
                RowKind::Added {
                    new: LineNumber::new(42)
                },
                "fn a()"
            ))
        ),
        ("lib.rs:42".to_owned(), "fn a()")
    );
    assert_eq!(
        diff_match_place_and_text(
            &path,
            Some((
                RowKind::Removed {
                    old: LineNumber::new(7)
                },
                "fn old()"
            ))
        ),
        ("lib.rs:-7".to_owned(), "fn old()")
    );
    assert_eq!(diff_match_place_and_text(&path, None), ("lib.rs".to_owned(), ""));
}
