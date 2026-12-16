use itertools::Itertools as _;
use jujuba_model::{ChangeId, HunkId, RepoPath};
use rstest::rstest;

use crate::{
    CarriedFile, ChangeGroup, ChangeMarks, CombinedFileSelection, CombinedMarks, CombinedUnmarking, CoveredGroup,
    CoveredTarget, DescriptionHash, FileMarks, FoldStep, Marks, ReviewedVersion, Unmarking, file_mode_hunk,
    no_net_change_hunk, whole_file_hunk,
};

fn change() -> ChangeId {
    ChangeId::from("kxqzvrmnlpwtsoyukxqzvrmnlpwtsoyu")
}

fn repo_path(path: &str) -> RepoPath {
    RepoPath::new(path)
}

/// The marks of the description `description`, if any, and of several hunks in each of several files.
fn marks(description: Option<&str>, files: &[(&str, &[u128])]) -> ChangeMarks {
    ChangeMarks {
        change: change(),
        description_hash: description.map(DescriptionHash::of),
        files: files
            .iter()
            .map(|&(path, hunks)| FileMarks {
                path: repo_path(path),
                hunks: hunks.to_vec(),
            })
            .collect(),
    }
}

fn hunks(hunks: &[u128]) -> impl Iterator<Item = HunkId> {
    hunks.iter().copied()
}

/// The marks of the first change, loaded with `marks`.
fn loaded(marks: ChangeMarks) -> Marks {
    let mut all = Marks::default();
    all.load([change()], vec![marks], []);

    all
}

#[test]
fn a_hunk_counts_as_reviewed_only_under_its_marked_id() {
    let all = loaded(marks(Some("wip"), &[("a.rs", &[1, 2]), ("b.rs", &[3])]));

    // A rewrite that changed hunk 2 of `a.rs` would give it a new ID, such as 4, which has no mark.
    let reviewed = all.of(&change()).unwrap();

    assert!(reviewed.is_hunk_reviewed(&repo_path("a.rs"), 1));
    assert!(!reviewed.is_hunk_reviewed(&repo_path("a.rs"), 4));
    assert_eq!(
        reviewed
            .file_progress(&repo_path("a.rs"), Some(hunks(&[1, 4])))
            .to_string(),
        "1/2"
    );
    assert!(
        reviewed
            .file_progress(&repo_path("b.rs"), Some(hunks(&[3])))
            .is_complete()
    );
}

#[test]
fn a_mark_belongs_to_its_change_and_path() {
    let other = ChangeId::from("vrmnkxqzlpwtsoyuvrmnkxqzlpwtsoyu");
    let mut all = loaded(marks(None, &[("a.rs", &[1])]));
    all.load([other.clone()], Vec::new(), []);

    assert!(!all.of(&other).unwrap().is_hunk_reviewed(&repo_path("a.rs"), 1));
    assert!(!all.of(&change()).unwrap().is_hunk_reviewed(&repo_path("b.rs"), 1));
}

/// The app may add up the progress of a commit before it has computed the diffs of all its files, and such a commit
/// must not show as reviewed.
#[test]
fn a_file_whose_hunks_are_unknown_keeps_every_sum_incomplete() {
    let all = loaded(marks(Some("wip"), &[]));
    let reviewed = all.of(&change()).unwrap();

    let progress = reviewed.description_progress(DescriptionHash::of("wip"))
        + reviewed.file_progress(&repo_path("a.rs"), None::<[HunkId; 0]>)
        + reviewed.file_progress(&repo_path("b.rs"), Some(hunks(&[1])));

    assert!(!progress.is_known());
    assert!(!progress.is_complete());
    assert_eq!(progress.to_string(), "1/?");
}

/// The store keeps description hashes, so a change to the hash would make every reviewed description unreviewed. The
/// expected value comes from `xxhsum -H2`.
#[test]
fn the_description_hash_is_stable() {
    assert_eq!(
        u128::from(DescriptionHash::of("wip: fix cursor\n")),
        0x7052_8e2e_f773_5b83_30d9_2367_2300_462b
    );
}

/// The store keeps the IDs of whole-file hunks, so a change to them would make every reviewed binary file unreviewed.
/// The expected values come from `xxhsum -H2` over the bytes that `whole_file_hunk` documents.
#[test]
fn the_whole_file_hunk_is_stable() {
    assert_eq!(
        whole_file_hunk(Some(b"old"), Some(b"new")),
        0x6419_e682_06c9_0772_23bd_2bd5_a177_0215
    );
    assert_eq!(
        whole_file_hunk(None, Some(b"new")),
        0xb198_d8dd_f78a_7308_8b85_398d_ecbb_66fd
    );
}

/// Until the store read a change's marks, the change has no reviewed state, rather than an empty one, so that nothing
/// shows it as unreviewed. A later read doesn't replace the marks that the user changed since the first one.
#[test]
fn only_loaded_changes_have_a_reviewed_state_and_loading_again_keeps_it() {
    let mut all = Marks::default();
    assert!(all.of(&change()).is_none());

    all.load(
        [change()],
        vec![marks(None, &[("a.rs", &[1])])],
        [(change(), ReviewedVersion::new(*b"version"))],
    );
    all.remove(&[marks(None, &[("a.rs", &[1])])]);
    all.load(
        [change()],
        vec![marks(None, &[("a.rs", &[1, 2])])],
        [(change(), ReviewedVersion::new(*b"other version"))],
    );

    let reviewed = all.of(&change()).unwrap();
    assert!(!reviewed.is_hunk_reviewed(&repo_path("a.rs"), 1));
    assert!(!reviewed.is_hunk_reviewed(&repo_path("a.rs"), 2));
    assert_eq!(reviewed.reviewed_version(), Some(&ReviewedVersion::new(*b"version")));
}

/// A change that `jj squash` moved into the change keeps its reviewed hunks there, and unmarking a hunk removes the
/// mark from the change that holds it.
#[test]
fn the_marks_of_a_change_rewritten_into_another_count_for_it() {
    let squashed = ChangeId::from("zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz");
    let mut all = Marks::default();
    let squashed_marks = ChangeMarks {
        change: squashed.clone(),
        ..marks(None, &[("b.rs", &[2])])
    };
    all.load(
        [change(), squashed.clone()],
        vec![marks(None, &[("a.rs", &[1])]), squashed_marks.clone()],
        [],
    );
    all.set_rewritten([(change(), vec![squashed])]);

    let reviewed = all.of(&change()).unwrap();
    assert!(reviewed.is_hunk_reviewed(&repo_path("b.rs"), 2));
    assert!(
        reviewed
            .file_progress(&repo_path("b.rs"), Some(hunks(&[2])))
            .is_complete()
    );

    let unmarked = marks(None, &[("a.rs", &[1]), ("b.rs", &[2])]);
    assert_eq!(
        all.unmarking(&unmarked),
        Unmarking {
            removed: vec![marks(None, &[("a.rs", &[1])]), squashed_marks],
            removed_combined: Vec::new(),
            kept: marks(None, &[]),
        }
    );
}

/// The changes of the steps of a fold, which jj folded into the first change: its own previous version, a second
/// change, and a third change that was itself folded from two others.
fn steps() -> [ChangeId; 4] {
    [
        "mmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmm",
        "nnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnn",
        "pppppppppppppppppppppppppppppppp",
        "qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqq",
    ]
    .map(ChangeId::from)
}

/// The marks of the hunks `hunks` of `a.rs` in `change`.
fn marks_in(change: &ChangeId, hunks: &[u128]) -> ChangeMarks {
    ChangeMarks {
        change: change.clone(),
        ..marks(None, &[("a.rs", hunks)])
    }
}

/// The first change with the file `a.rs`, whose hunks 1 and 2 come from a fold of the first change's own hunk 10, the
/// second change's hunk 20, and the third change's hunk 30, which is itself folded from the hunks 31 and 32 of two
/// other changes. The marks of `marked` are loaded.
fn fold(marked: &[ChangeMarks]) -> Marks {
    let [second, third, fourth, fifth] = steps();
    let step = |change: &ChangeId, hunk: u128, steps: Vec<FoldStep>| FoldStep {
        change: change.clone(),
        hunks: vec![hunk],
        steps,
    };
    let mut all = Marks::default();
    all.load(
        [change(), second.clone(), third.clone(), fourth.clone(), fifth.clone()],
        marked.to_vec(),
        [],
    );
    all.set_carried(
        change(),
        vec![CarriedFile {
            path: repo_path("a.rs"),
            hunks: hunks(&[1, 2]).collect(),
            steps: vec![
                step(&change(), 10, Vec::new()),
                step(&second, 20, Vec::new()),
                step(
                    &third,
                    30,
                    vec![step(&fourth, 31, Vec::new()), step(&fifth, 32, Vec::new())],
                ),
            ],
        }],
    );

    all
}

/// A file that a fold combined counts as reviewed while each step does, by its own marks or by the steps that it was
/// folded from, and the marks of each step's change review only that step.
#[rstest]
#[case::every_step_marked(vec![(0, vec![10]), (1, vec![20]), (2, vec![30])], true)]
#[case::a_step_reviewed_by_its_own_steps(vec![(0, vec![10]), (1, vec![20]), (3, vec![31]), (4, vec![32])], true)]
#[case::a_step_left_unmarked(vec![(0, vec![10]), (2, vec![30])], false)]
#[case::a_step_whose_own_steps_are_partly_marked(vec![(0, vec![10]), (1, vec![20]), (3, vec![31])], false)]
#[case::the_marks_of_another_step(vec![(0, vec![10]), (1, vec![20, 30])], false)]
fn a_folded_file_is_reviewed_while_each_step_is(#[case] marked: Vec<(usize, Vec<u128>)>, #[case] reviewed: bool) {
    let changes = std::iter::once(change()).chain(steps()).collect_vec();
    let marked = marked
        .iter()
        .map(|(change, hunks)| marks_in(&changes[*change], hunks))
        .collect_vec();
    let all = fold(&marked);

    let of_change = all.of(&change()).unwrap();
    assert_eq!(of_change.is_hunk_reviewed(&repo_path("a.rs"), 1), reviewed);
    assert_eq!(
        of_change
            .file_progress(&repo_path("a.rs"), Some(hunks(&[1, 2, 3])))
            .reviewed(),
        if reviewed { 2 } else { 0 }
    );
}

/// The marks that review a step can change after the fold, as when the user marks the step's hunk in the commit that
/// `jj undo` brought back, and the folded file follows them.
#[test]
fn a_folded_file_follows_the_marks_of_its_steps() {
    let [second, third, ..] = steps();
    let mut all = fold(&[marks_in(&change(), &[10]), marks_in(&second, &[20])]);
    let is_reviewed = |all: &Marks| all.of(&change()).unwrap().is_hunk_reviewed(&repo_path("a.rs"), 2);
    assert!(!is_reviewed(&all));

    all.insert(&[marks_in(&third, &[30])]);
    assert!(is_reviewed(&all));
    assert_eq!(all.carriers_of(&third).collect_vec(), [&change()]);

    all.remove(&[marks_in(&second, &[20])]);
    assert!(!is_reviewed(&all));
}

/// Unmarking a hunk of a folded file removes the marks of the steps that review it, including those of a step's own
/// steps, and marks the other hunks of the file in the change, so that only the unmarked hunk becomes unreviewed.
#[test]
fn unmarking_a_hunk_of_a_folded_file_removes_the_marks_of_its_steps_and_keeps_its_other_hunks() {
    let [second, third, fourth, fifth] = steps();
    let mut all = fold(&[
        marks_in(&change(), &[10]),
        marks_in(&second, &[20]),
        marks_in(&third, &[30]),
        marks_in(&fourth, &[31]),
        marks_in(&fifth, &[32]),
    ]);

    let unmarking = all.unmarking(&marks(None, &[("a.rs", &[1])]));
    let by_change = |marks: &&ChangeMarks| marks.change.to_string();
    assert_eq!(
        unmarking.removed.iter().sorted_by_key(by_change).collect_vec(),
        [
            &marks_in(&change(), &[10]),
            &marks_in(&second, &[20]),
            &marks_in(&third, &[30]),
            &marks_in(&fourth, &[31]),
            &marks_in(&fifth, &[32]),
        ]
        .into_iter()
        .sorted_by_key(by_change)
        .collect_vec()
    );
    assert_eq!(unmarking.kept, marks(None, &[("a.rs", &[2])]));

    all.remove(&unmarking.removed);
    all.insert(&[unmarking.kept]);
    let of_change = all.of(&change()).unwrap();
    assert!(!of_change.is_hunk_reviewed(&repo_path("a.rs"), 1));
    assert!(of_change.is_hunk_reviewed(&repo_path("a.rs"), 2));
}

#[test]
fn a_change_group_canonicalizes_and_requires_at_least_one_change() {
    let [second, ..] = steps();
    assert_eq!(ChangeGroup::new([]), None);
    assert_eq!(ChangeGroup::new([change()]).unwrap().changes(), &[change()]);
    assert_eq!(ChangeGroup::new([change(), change()]).unwrap().changes(), &[change()]);

    let forward = ChangeGroup::new([change(), second.clone()]).unwrap();
    let reverse = ChangeGroup::new([second.clone(), change(), second]).unwrap();
    assert_eq!(forward, reverse);
}

#[test]
fn combined_marks_cover_individual_commits_once_complete_and_unmarking_preserves_siblings() {
    let [second, ..] = steps();
    let group = ChangeGroup::new([change(), second.clone()]).unwrap();
    let mut all = Marks::default();
    all.load([change(), second.clone()], Vec::new(), []);
    all.set_covered(vec![CoveredGroup {
        group: group.clone(),
        path: repo_path("new.rs"),
        hunks: vec![100, 200],
        targets: vec![
            CoveredTarget {
                change: change(),
                path: repo_path("old.rs"),
                hunks: vec![1, 2],
            },
            CoveredTarget {
                change: second.clone(),
                path: repo_path("new.rs"),
                hunks: vec![3],
            },
        ],
    }]);

    // Marking only one of the two combined hunks doesn't cover the commits yet.
    all.insert_combined(&[CombinedMarks {
        group: group.clone(),
        files: vec![FileMarks {
            path: repo_path("new.rs"),
            hunks: vec![100],
        }],
    }]);
    assert!(all.is_combined_hunk_reviewed(&group, &repo_path("new.rs"), 100));
    assert!(!all.of(&change()).unwrap().is_hunk_reviewed(&repo_path("old.rs"), 1));
    assert!(!all.of(&second).unwrap().is_hunk_reviewed(&repo_path("new.rs"), 3));

    // Marking the remaining combined hunk covers both commits immediately, including across the rename.
    all.insert_combined(&[CombinedMarks {
        group: group.clone(),
        files: vec![FileMarks {
            path: repo_path("new.rs"),
            hunks: vec![200],
        }],
    }]);
    assert!(all.of(&change()).unwrap().is_hunk_reviewed(&repo_path("old.rs"), 1));
    assert!(all.of(&change()).unwrap().is_hunk_reviewed(&repo_path("old.rs"), 2));
    assert!(all.of(&second).unwrap().is_hunk_reviewed(&repo_path("new.rs"), 3));

    // Unmarking one hunk in the first commit breaks the combined coverage and keeps the commit's other hunk marked.
    let unmarking = all.unmarking(&marks(None, &[("old.rs", &[1])]));
    assert!(unmarking.removed.is_empty());
    assert_eq!(
        unmarking.removed_combined,
        vec![CombinedMarks {
            group,
            files: vec![FileMarks {
                path: repo_path("new.rs"),
                hunks: vec![100, 200],
            }],
        }]
    );
    assert_eq!(unmarking.kept, marks(None, &[("old.rs", &[2])]));

    all.remove_combined(&unmarking.removed_combined);
    all.insert(&[unmarking.kept]);
    assert!(!all.of(&change()).unwrap().is_hunk_reviewed(&repo_path("old.rs"), 1));
    assert!(all.of(&change()).unwrap().is_hunk_reviewed(&repo_path("old.rs"), 2));
    assert!(!all.of(&second).unwrap().is_hunk_reviewed(&repo_path("new.rs"), 3));
}

#[test]
fn combined_marks_carry_onto_a_squashed_commit_including_partial_marks() {
    let [second, ..] = steps();
    let group = ChangeGroup::new([change(), second.clone()]).unwrap();
    let mut all = Marks::default();
    all.load([change(), second.clone()], Vec::new(), []);
    all.insert_combined(&[CombinedMarks {
        group: group.clone(),
        files: vec![FileMarks {
            path: repo_path("a.rs"),
            hunks: vec![100],
        }],
    }]);
    // `second` was squashed into `change()`, so all changes of `group` are now represented by `change()`.
    all.set_rewritten([(change(), vec![second])]);

    let of_change = all.of(&change()).unwrap();
    assert!(of_change.is_hunk_reviewed(&repo_path("a.rs"), 100));
    assert!(!of_change.is_hunk_reviewed(&repo_path("a.rs"), 200));

    let unmarking = all.unmarking(&marks(None, &[("a.rs", &[100])]));
    assert_eq!(
        unmarking.removed_combined,
        vec![CombinedMarks {
            group,
            files: vec![FileMarks {
                path: repo_path("a.rs"),
                hunks: vec![100],
            }],
        }]
    );
    assert!(unmarking.kept.is_empty());
}

#[test]
fn unmarking_combined_preserves_siblings_and_handles_independent_commit_marks() {
    let [second, ..] = steps();
    let group = ChangeGroup::new([change(), second.clone()]).unwrap();
    let path = repo_path("a.rs");
    let commit_marks = vec![marks_in(&change(), &[1]), marks_in(&second, &[2])];

    // 1. Direct combined marks only: removing hunk 100 removes only hunk 100.
    let mut all = Marks::default();
    all.load([change(), second.clone()], Vec::new(), []);
    all.upsert_covered(CoveredGroup {
        group: group.clone(),
        path: path.clone(),
        hunks: vec![100, 200],
        targets: vec![
            CoveredTarget {
                change: change(),
                path: path.clone(),
                hunks: vec![1],
            },
            CoveredTarget {
                change: second.clone(),
                path: path.clone(),
                hunks: vec![2],
            },
        ],
    });
    all.insert_combined(&[CombinedMarks {
        group: group.clone(),
        files: vec![FileMarks {
            path: path.clone(),
            hunks: vec![100, 200],
        }],
    }]);
    let selection = |all_commit_diffs_ready| CombinedFileSelection {
        group: group.clone(),
        path: path.clone(),
        selected: vec![100],
        all_hunks: vec![100, 200],
        commit_marks: commit_marks.clone(),
        all_commit_diffs_ready,
    };

    assert_eq!(
        all.unmarking_combined(&[selection(true)]),
        CombinedUnmarking {
            removed: Vec::new(),
            removed_combined: vec![CombinedMarks {
                group: group.clone(),
                files: vec![FileMarks {
                    path: path.clone(),
                    hunks: vec![100],
                }],
            }],
            kept: Vec::new(),
            kept_combined: Vec::new(),
        }
    );

    // 2. Independent per-commit marks on both commits: missing_combined returns empty, and unmarking hunk 100 removes
    // the individual marks and keeps sibling hunk 200 in combined marks.
    let mut all = Marks::default();
    all.load([change(), second], commit_marks.clone(), []);
    assert_eq!(all.missing_combined(&[selection(true)]), Some(Vec::new()));
    let unmarking = all.unmarking_combined(&[selection(true)]);
    assert_eq!(unmarking.removed.len(), 2);
    assert!(unmarking.removed_combined.is_empty());
    assert!(unmarking.kept.is_empty());
    assert_eq!(
        unmarking.kept_combined,
        vec![CombinedMarks {
            group: group.clone(),
            files: vec![FileMarks {
                path: path.clone(),
                hunks: vec![200],
            }],
        }]
    );

    // 3. When constituent commit diffs aren't all ready, never treat commits as independently reviewed.
    assert_eq!(
        all.missing_combined(&[selection(false)]),
        Some(vec![CombinedMarks {
            group: group.clone(),
            files: vec![FileMarks {
                path: path.clone(),
                hunks: vec![100],
            }],
        }])
    );
    let unmarking = all.unmarking_combined(&[selection(false)]);
    assert!(unmarking.removed.is_empty());
    assert!(unmarking.kept_combined.is_empty());

    // 4. Incremental upsert_covered / remove_covered toggles coverage without touching other groups.
    all.upsert_covered(CoveredGroup {
        group: group.clone(),
        path: path.clone(),
        hunks: vec![100],
        targets: vec![CoveredTarget {
            change: change(),
            path: path.clone(),
            hunks: vec![9],
        }],
    });
    all.insert_combined(&[CombinedMarks {
        group: group.clone(),
        files: vec![FileMarks {
            path: path.clone(),
            hunks: vec![100],
        }],
    }]);
    assert!(all.of(&change()).unwrap().is_hunk_reviewed(&path, 9));
    all.remove_covered(&group, &path);
    assert!(!all.of(&change()).unwrap().is_hunk_reviewed(&path, 9));

    // 5. Duplicate target `(change, path)` entries (e.g. divergent copies sharing a ChangeId) merge their hunks.
    let single = ChangeGroup::new([change()]).unwrap();
    all.upsert_covered(CoveredGroup {
        group: single.clone(),
        path: path.clone(),
        hunks: vec![300],
        targets: vec![
            CoveredTarget {
                change: change(),
                path: path.clone(),
                hunks: vec![11],
            },
            CoveredTarget {
                change: change(),
                path: path.clone(),
                hunks: vec![12],
            },
        ],
    });
    all.insert_combined(&[CombinedMarks {
        group: single,
        files: vec![FileMarks {
            path: path.clone(),
            hunks: vec![300],
        }],
    }]);
    assert!(all.of(&change()).unwrap().is_hunk_reviewed(&path, 11));
    assert!(all.of(&change()).unwrap().is_hunk_reviewed(&path, 12));
}

#[test]
fn no_net_change_hunk_is_distinct() {
    assert_ne!(no_net_change_hunk(), whole_file_hunk(None, None));
    assert_ne!(no_net_change_hunk(), file_mode_hunk(false));
    assert_ne!(no_net_change_hunk(), file_mode_hunk(true));
}
