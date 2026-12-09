use rstest::rstest;

use crate::{ChangeId, DiffMode, LineNumber, RepoPath, Side};

#[rstest]
#[case::directory_before_a_sibling_file_with_a_longer_name("a/b", "a.txt")]
#[case::shorter_path_first("a", "a/b")]
#[case::components_compare_as_text("a/B", "a/b")]
fn paths_sort_component_by_component(#[case] first: &str, #[case] second: &str) {
    assert!(RepoPath::new(first) < RepoPath::new(second));
}

/// The store keeps these names, so a rename of a variant must not change them.
#[test]
fn stored_names_stay_the_same() {
    assert_eq!([Side::Old, Side::New].map(<&str>::from), ["old", "new"]);
    assert_eq!("old".parse(), Ok(Side::Old));
}

/// The app stores values that it serializes with postcard, such as the selection in its view state. postcard writes a
/// newtype as the value that it wraps and an enum by the index of its variant, so the order of the variants is part of
/// the stored form, which this test pins down.
#[test]
fn stored_forms_stay_the_same() {
    const CHANGE_ID: &str = "kxqzvrmnlpwtsoyuzzmlntkvpnyrqkwq";

    let stored = postcard::to_allocvec(&(
        ChangeId::from(CHANGE_ID),
        RepoPath::new("a.rs"),
        7_u128,
        LineNumber::new(42),
        Side::New,
        DiffMode::Word,
    ))
    .expect("the values serialize");

    assert_eq!(
        stored,
        [&[32], CHANGE_ID.as_bytes(), &[4], b"a.rs", &[7, 42, 1, 1]].concat()
    );
}
