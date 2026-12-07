use rstest::rstest;

use crate::{ChangeId, CommitId, DiffMode, HunkId, LineNumber, RepoPath, Side};

#[rstest]
#[case::root_commit("zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz")]
#[case::every_letter("kkllmmnnooppqqrrssttuuvvwwxxyyzz")]
fn change_ids_as_jj_writes_them_are_valid(#[case] id: &str) {
    assert_eq!(ChangeId::new(id).map(|id| id.to_string()), Ok(id.to_owned()));
}

#[rstest]
#[case::empty("")]
#[case::prefix("kxqzvrmn")]
#[case::odd_length("kxqzvrmnlpwtsoyuzzmlntkvpnyrqkw")]
#[case::longer_than_16_bytes("kxqzvrmnlpwtsoyuzzmlntkvpnyrqkwqkk")]
#[case::upper_case("KXQZVRMNLPWTSOYUZZMLNTKVPNYRQKWQ")]
#[case::letter_before_k("jxqzvrmnlpwtsoyuzzmlntkvpnyrqkwq")]
#[case::commit_id_in_hex("0123456789abcdef0123456789abcdef")]
fn other_change_ids_are_invalid(#[case] id: &str) {
    assert!(ChangeId::new(id).is_err());
}

#[test]
fn commit_ids_as_jj_writes_them_are_valid() {
    let id = "0123456789abcdef0123456789abcdef01234567";

    assert_eq!(CommitId::new(id).map(|id| id.to_string()), Ok(id.to_owned()));
}

#[rstest]
#[case::empty("")]
#[case::prefix("0123456789ab")]
#[case::upper_case("0123456789ABCDEF0123456789ABCDEF01234567")]
#[case::change_id("kxqzvrmnlpwtsoyuzzmlntkvpnyrqkwqkxqzvrmn")]
fn other_commit_ids_are_invalid(#[case] id: &str) {
    assert!(CommitId::new(id).is_err());
}

#[rstest]
#[case::file_in_root("a")]
#[case::file_in_directory("src/lib.rs")]
#[case::spaces_and_line_feeds("a b/c\nd")]
#[case::components_that_jj_accepts_but_doesnt_write("a/../.")]
fn paths_as_jj_writes_them_are_valid(#[case] path: &str) {
    assert_eq!(RepoPath::new(path).map(|path| path.to_string()), Ok(path.to_owned()));
}

#[rstest]
#[case::root("")]
#[case::slash("/")]
#[case::absolute("/a")]
#[case::directory("a/")]
#[case::empty_component("a//b")]
fn other_paths_are_invalid(#[case] path: &str) {
    assert!(RepoPath::new(path).is_err());
}

#[rstest]
#[case::directory_before_a_sibling_file_with_a_longer_name("a/b", "a.txt")]
#[case::shorter_path_first("a", "a/b")]
#[case::components_compare_as_text("a/B", "a/b")]
fn paths_sort_component_by_component(#[case] first: &str, #[case] second: &str) {
    let path = |path| RepoPath::new(path).expect("the path is valid");

    assert!(path(first) < path(second));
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
        ChangeId::new(CHANGE_ID).expect("the change ID is valid"),
        RepoPath::new("a.rs").expect("the path is valid"),
        HunkId::from(7),
        LineNumber::from_index(41),
        Side::New,
        DiffMode::Word,
    ))
    .expect("the values serialize");

    assert_eq!(
        stored,
        [&[32], CHANGE_ID.as_bytes(), &[4], b"a.rs", &[7, 42, 1, 1]].concat()
    );
}

/// A stored value is checked as the constructor checks it, so that a stored change ID or path that isn't valid fails to
/// load rather than making a value that the type doesn't allow.
#[test]
fn stored_values_that_arent_valid_fail_to_load() {
    assert!(postcard::from_bytes::<ChangeId>(&[2, b'k', b'x']).is_err());
    assert!(postcard::from_bytes::<RepoPath>(&[3, b'a', b'/', b'/']).is_err());
    assert!(postcard::from_bytes::<CommitId>(&[2, b'0', b'g']).is_err());
}
