use itertools::Itertools as _;
use jujuba_model::ChangeId;

use crate::{
    commits::{CommitDetails, CommitModel},
    content::SizeLimits,
};

#[test]
fn description_lines_are_found_by_their_index() {
    let commit = CommitModel::new(
        ChangeId::from("kxqzvrmnlpwtsoyukxqzvrmnlpwtsoyu"),
        "title\r\n\nlast",
        CommitDetails::default(),
        Vec::new(),
        SizeLimits::default(),
    );
    let description = commit.description().expect("a commit has a description");

    assert_eq!(
        (0..4).map(|line| description.line(line)).collect_vec(),
        ["title", "", "last", ""]
    );
}
