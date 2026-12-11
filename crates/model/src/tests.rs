use rstest::rstest;

use crate::{RepoPath, Side};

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
