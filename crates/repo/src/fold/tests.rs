use std::collections::HashMap;

use itertools::Itertools as _;
use model::ChangeId;
use repo_fixture::{Commit, TestRepo};
use rstest::rstest;

use crate::{
    FoldStep, Range,
    test_support::{index_of, load, revset},
};

/// A series on trunk: `first` adds the file `a` and the file `b`, and `second` and `third` change `a` at lines far
/// apart.
fn series() -> (TestRepo, [Commit; 3]) {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[]);
    repo.set_trunk(&trunk);
    let first = repo.commit(
        &[&trunk],
        "first",
        &[("a", Some("1\n2\n3\n4\n5\n6\n7\n8\n")), ("b", Some("b\n"))],
    );
    let second = repo.commit(&[&first], "second", &[("a", Some("one\n2\n3\n4\n5\n6\n7\n8\n"))]);
    let third = repo.commit(&[&second], "third", &[("a", Some("one\n2\n3\n4\n5\n6\n7\neight\n"))]);

    (repo, [first, second, third])
}

/// Folds `second` and `third` into `first` with one squash.
fn in_one_squash(repo: &mut TestRepo, [first, second, third]: &[Commit; 3]) -> Commit {
    repo.squash(&[second, third], first)
}

/// Folds `second` into `first`, and then `third`, which the first squash rebased, into the result.
fn one_squash_after_the_other(repo: &mut TestRepo, [first, second, _]: &[Commit; 3]) -> Commit {
    let folded = repo.squash(&[second], first);
    repo.squash(&[&repo.find("third")], &folded)
}

/// Folds `third` into `first`, past `second`, which changed `a` before it.
fn past_a_commit_between(repo: &mut TestRepo, [first, _, third]: &[Commit; 3]) -> Commit {
    repo.squash(&[third], first)
}

/// Folds the series in one squash, and then writes the file `c` in the result, as an agent's later edit does.
fn then_an_edit_of_another_file(repo: &mut TestRepo, commits: &[Commit; 3]) -> Commit {
    let folded = in_one_squash(repo, commits);
    repo.rewrite(&folded, &[("c", Some("c\n"))])
}

/// Folds the series in one squash, and then changes `a` in the result.
fn then_an_edit_of_the_file(repo: &mut TestRepo, commits: &[Commit; 3]) -> Commit {
    let folded = in_one_squash(repo, commits);
    repo.rewrite(&folded, &[("a", Some("one\n2\n3\nfour\n5\n6\n7\neight\n"))])
}

/// The files of the commit that `fold` leaves whose change is a chain of the steps of the fold, each with its chain as
/// the descriptions of the original commits of its steps' changes, such as `first(first second) third` for a step of
/// `first` that is itself the chain of `first` and `second`. `b`, which only `first` changes, is never folded, because
/// its change in the fold is that of `first`, whose marks review it without a chain.
#[rstest]
#[case::in_one_squash(in_one_squash, &[("a", "first second third")])]
#[case::one_squash_after_the_other(one_squash_after_the_other, &[("a", "first(first second) third")])]
#[case::past_a_commit_between(past_a_commit_between, &[])]
#[case::then_an_edit_of_another_file(then_an_edit_of_another_file, &[("a", "first second third")])]
#[case::then_an_edit_of_the_file(then_an_edit_of_the_file, &[])]
#[tokio::test]
async fn the_files_of_a_fold_are_the_chains_of_its_steps_that_line_up(
    #[case] fold: fn(&mut TestRepo, &[Commit; 3]) -> Commit,
    #[case] expected: &[(&str, &str)],
) {
    let (mut repo, commits) = series();
    let names: HashMap<ChangeId, &str> = commits
        .iter()
        .zip(["first", "second", "third"])
        .map(|(commit, name)| (commit.change_id(), name))
        .collect();
    let folded = fold(&mut repo, &commits);

    let range = Range {
        head: revset(&[&folded]),
        ..Range::default()
    };
    let stack = load(repo.root(), range).await;
    let files = stack
        .folded_files(index_of(&stack, &folded))
        .await
        .expect("the fold can be read");

    let files = files
        .iter()
        .map(|file| (file.path.to_string(), describe(&file.steps, &names)))
        .collect_vec();
    let expected = expected
        .iter()
        .map(|&(path, chain)| (path.to_owned(), chain.to_owned()))
        .collect_vec();
    assert_eq!(files, expected);
}

/// The descriptions of the original commits of the changes of `steps`, by `names`, each followed by its own chain in
/// parentheses if it has one.
fn describe(steps: &[FoldStep], names: &HashMap<ChangeId, &str>) -> String {
    steps
        .iter()
        .map(|step| {
            let name = names[&step.change_id];
            match step.steps.is_empty() {
                true => name.to_owned(),
                false => format!("{name}({})", describe(&step.steps, names)),
            }
        })
        .join(" ")
}
