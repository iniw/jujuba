use itertools::Itertools as _;
use jujuba_repo::Parent::{self, Base, Elided, Stack};
use rstest::rstest;

use crate::app::graph::Graph;

#[rstest]
#[case::a_linear_stack_is_one_column(&[&[Stack(1)][..], &[Base(0)]], 1, &["@", "@", "@"])]
// A merge of two branches on the same base commit.
#[case::a_merge_opens_a_column_that_closes_into_the_base(
    &[&[Stack(2), Stack(1)][..], &[Base(0)], &[Base(0)]],
    1,
    &["@─╮", "│ @", "@ │", "@─╯"],
)]
#[case::two_heads_side_by_side_share_a_parent(
    &[&[Stack(2)][..], &[Stack(2)], &[Base(0)]],
    1,
    &["@", "│ @", "@─╯", "@"],
)]
#[case::an_elided_parent_ends_its_column_on_the_next_line(&[&[Base(0), Elided][..]], 1, &["@─╮", "@ ~"])]
fn lines(#[case] parents: &[&[Parent]], #[case] base_len: usize, #[case] expected: &[&str]) {
    let graph = Graph::new(parents, base_len);

    let lines = (0..parents.len() + base_len).map(|line| graph.line(line)).collect_vec();

    assert_eq!(lines, expected);
}
