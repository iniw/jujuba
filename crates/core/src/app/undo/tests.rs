use std::assert_matches;

use itertools::Itertools as _;
use jujuba_model::{ChangeId, CommitId, RepoPath};
use jujuba_review::{
    Body, ChangeMarks, ChangeRange, Comment, CommentId, CommentTarget, CommentTargets, DescriptionHash, FileMarks,
    Marks, ReviewedVersion,
};
use jujuba_store::{Store, Write};
use proptest::prelude::*;
use tempfile::TempDir;

use crate::app::{
    Comments, SavedSelection,
    undo::{Review, ReviewEdit, Toggled, UndoStack, UserPlace},
};

const CHANGES: [&str; 2] = ["kxqzvrmnlpwtsoyukxqzvrmnlpwtsoyu", "vrmnkxqzlpwtsoyuvrmnkxqzlpwtsoyu"];
const PATHS: [&str; 2] = ["a.rs", "b.rs"];
const HUNKS: u128 = 3;

fn change(index: usize) -> ChangeId {
    ChangeId::from(CHANGES[index])
}

/// The marks of `hunks` of `a.rs` in the first change.
fn hunks(hunks: &[u128]) -> ChangeMarks {
    ChangeMarks {
        change: change(0),
        description_hash: None,
        files: vec![FileMarks {
            path: RepoPath::new(PATHS[0]),
            hunks: hunks.to_vec(),
        }],
    }
}

/// The version `version` of the first change, as a toggle takes it.
fn version(version: &str) -> Vec<(ChangeId, ReviewedVersion)> {
    vec![(change(0), ReviewedVersion::new(version.as_bytes()))]
}

fn comment(body: &str, yanked: bool) -> Comment {
    Comment {
        id: CommentId::generate(),
        commits: ChangeRange::one(change(0)),
        written_on: CommitId::from("0".repeat(40)),
        targets: CommentTargets::one(CommentTarget::Commits),
        body: Body::new(body).unwrap(),
        yanked,
    }
}

/// A place with no selection and no list, since these tests don't go anywhere.
fn place() -> UserPlace {
    UserPlace {
        selection: SavedSelection::Empty,
        list: None,
        extending: false,
    }
}

/// The marks and the comments, which the tests change through [`Review`] and compare.
struct State {
    marks: Marks,
    comments: Comments,

    /// The IDs of the comments that the test made, which may be gone from `comments`.
    ids: Vec<CommentId>,
}

/// What the review shows of the marks in [`CHANGES`], [`PATHS`] and [`HUNKS`], and of the comments.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Shown {
    marks: Vec<(usize, Option<ReviewedVersion>, bool, Vec<bool>)>,
    comments: Vec<Comment>,
}

impl State {
    /// The state with `comments`, and the marks of [`CHANGES`] loaded, without a mark.
    fn with_comments(comments: impl IntoIterator<Item = Comment>) -> Self {
        let mut state = Self {
            marks: Marks::default(),
            comments: Comments::default(),
            ids: Vec::new(),
        };
        state.marks.load((0..CHANGES.len()).map(change), Vec::new(), []);

        let comments = comments.into_iter().collect_vec();
        state.ids = comments.iter().map(|comment| comment.id).collect();
        state.comments.replace(comments);

        state
    }

    fn review(&mut self) -> Review<'_> {
        Review::new(&mut self.marks, &mut self.comments)
    }

    fn shown(&self) -> Shown {
        Shown::of(
            &self.marks,
            self.ids.iter().filter_map(|&id| self.comments.written(id)).cloned(),
        )
    }

    /// Records `changes`, and returns the writes of their undo. Checks on the way that a redo makes the changes again,
    /// and undoes them once more.
    fn undo_after(&mut self, undo: &mut UndoStack, edits: Vec<ReviewEdit>) -> Vec<Write> {
        undo.record("the action".to_owned(), edits, place());
        undo.finish(place());
        let after = self.shown();
        let mut review = self.review();
        undo.undo(&mut review).expect("an action was recorded");
        let writes = review.into_writes();

        let before = self.shown();
        undo.redo(&mut self.review()).expect("an action was undone");
        assert_eq!(self.shown(), after, "a redo makes the changes again");
        undo.undo(&mut self.review());
        assert_eq!(self.shown(), before);

        writes
    }
}

impl Shown {
    fn of(marks: &Marks, comments: impl IntoIterator<Item = Comment>) -> Self {
        let marks = (0..CHANGES.len())
            .map(|index| {
                let reviewed = marks.of(&change(index)).expect("the marks are loaded");
                let hunks = PATHS
                    .iter()
                    .flat_map(|path| (0..HUNKS).map(|hunk| reviewed.is_hunk_reviewed(&RepoPath::new(*path), hunk)))
                    .collect();

                (
                    index,
                    reviewed.reviewed_version().cloned(),
                    reviewed.is_description_reviewed(DescriptionHash::of("wip")),
                    hunks,
                )
            })
            .collect();

        Self {
            marks,
            comments: comments.into_iter().collect(),
        }
    }
}

#[test]
fn undoing_a_mark_clears_only_the_marks_that_it_set_and_puts_the_version_back() {
    let mut state = State::with_comments([]);
    state
        .review()
        .toggle(vec![hunks(&[1])], Vec::new(), version("1111"))
        .unwrap();
    let before = state.shown();

    let toggled = state
        .review()
        .toggle(vec![hunks(&[1, 2])], Vec::new(), version("2222"))
        .unwrap();
    let writes = state.undo_after(&mut UndoStack::default(), toggled.edits);

    assert!(toggled.marked);
    assert_eq!(toggled.count.total(), 1);
    assert_eq!(state.shown(), before);
    // The version changed last, so it goes back first.
    assert_matches!(
        writes.as_slice(),
        [
            Write::ReviewedVersion { version: Some(version), .. },
            Write::Marks { marks, set: false },
        ] if version.as_ref() == b"1111" && *marks == [hunks(&[2])]
    );
}

#[test]
fn undoing_a_first_mark_forgets_the_version_and_undoing_an_unmark_keeps_it() {
    let mut state = State::with_comments([]);
    let mut undo = UndoStack::default();
    let empty = state.shown();

    let toggled = state
        .review()
        .toggle(vec![hunks(&[1, 2])], Vec::new(), version("1111"))
        .unwrap();
    undo.record("marking".to_owned(), toggled.edits, place());
    undo.finish(place());
    let marked = state.shown();
    let toggled = state
        .review()
        .toggle(vec![hunks(&[1, 2])], Vec::new(), version("2222"))
        .unwrap();
    state.undo_after(&mut undo, toggled.edits);

    assert!(!toggled.marked);
    assert_eq!(toggled.count.total(), 2);
    assert_eq!(state.shown(), marked);
    undo.undo(&mut state.review());
    assert_eq!(state.shown(), empty);
}

/// A change whose marks the store hasn't read yet can't be toggled, because the marks that load later would replace
/// what the toggle did.
#[test]
fn a_toggle_of_marks_that_arent_loaded_changes_nothing() {
    let mut state = State::with_comments([]);
    let unloaded = ChangeMarks {
        change: ChangeId::from("mmmmmmmmyyyyyyyymmmmmmmmyyyyyyyy"),
        ..hunks(&[1])
    };

    let mut review = state.review();
    let toggled = review.toggle(vec![hunks(&[1]), unloaded], Vec::new(), version("1111"));

    assert_matches!(toggled, Err(_));
    assert!(review.into_writes().is_empty());
}

#[test]
fn the_stack_keeps_only_the_last_actions() {
    let mut state = State::with_comments([]);
    let mut undo = UndoStack::default();
    for hunk in 0..=crate::app::undo::MAX_ACTIONS {
        let toggled = state
            .review()
            .toggle(vec![hunks(&[hunk as u128])], Vec::new(), Vec::new())
            .unwrap();
        undo.record("marking".to_owned(), toggled.edits, place());
        undo.finish(place());
    }

    let mut undone = 0;
    while undo.undo(&mut state.review()).is_some() {
        undone += 1;
    }

    assert_eq!(undone, crate::app::undo::MAX_ACTIONS);
    let reviewed = state.marks.of(&change(0)).unwrap();
    assert!(reviewed.is_hunk_reviewed(&RepoPath::new(PATHS[0]), 0));
    assert!(!reviewed.is_hunk_reviewed(&RepoPath::new(PATHS[0]), 1));
}

/// An action or an undo, as the property test takes them.
#[derive(Clone, Debug)]
enum Step {
    /// `r` on the marks of these hunks of the first path, and of the description if `description`, in the change
    /// `change`, on the version `version`.
    Toggle {
        change: usize,
        hunks: Vec<u128>,
        description: bool,
        version: Option<u8>,
    },
    Delete(Vec<usize>),
    Send(Vec<usize>),
    Add(bool),
    Edit {
        comment: usize,
        body: u8,
        reopens: bool,
    },
    Undo,
    Redo,
}

fn step() -> impl Strategy<Value = Step> {
    let comments = || proptest::collection::vec(0..4_usize, 0..3);

    prop_oneof![
        (
            0..CHANGES.len(),
            proptest::collection::vec(0..HUNKS, 0..3),
            any::<bool>(),
            proptest::option::of(0..3_u8)
        )
            .prop_map(|(change, hunks, description, version)| Step::Toggle {
                change,
                hunks,
                description,
                version
            }),
        comments().prop_map(Step::Delete),
        comments().prop_map(Step::Send),
        any::<bool>().prop_map(Step::Add),
        (0..4_usize, 0..3_u8, any::<bool>()).prop_map(|(comment, body, reopens)| Step::Edit { comment, body, reopens }),
        Just(Step::Undo),
        Just(Step::Undo),
        Just(Step::Redo),
    ]
}

/// What a store that got `writes`, after the writes that stored `initial`, shows after it is reopened, for the
/// comments `ids`.
fn stored(initial: Vec<Comment>, writes: Vec<Write>, ids: &[CommentId]) -> Shown {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    runtime.block_on(async {
        let directory = TempDir::new().unwrap();
        let path = directory.path().join("review.db");
        let store = Store::open(&path, 5000).await.unwrap();
        drop(store.write(Write::InsertComments(initial)));

        for write in writes {
            drop(store.write(write));
        }

        store.close().await;

        let store = Store::open(&path, 5000).await.unwrap();
        let changes = (0..CHANGES.len()).map(change).collect_vec();
        let saved = store.marks(&changes).await.unwrap();
        let mut marks = Marks::default();
        marks.load(changes, saved.marks, saved.versions);
        let comments = store.comments().await.unwrap();
        let shown = Shown::of(
            &marks,
            ids.iter()
                .filter_map(|id| comments.iter().find(|comment| comment.id == *id))
                .cloned(),
        );
        store.close().await;

        shown
    })
}

proptest! {
    /// Each undo brings back what the review showed before the action that it undoes, each redo what it showed after
    /// the action, a new action forgets the actions to redo, and undoing everything brings back the initial marks and
    /// comments. The store gets the same changes: reopened, it shows what the review shows in memory.
    #[test]
    fn undo_and_redo_restore_the_review_before_and_after_each_action(
        steps in proptest::collection::vec(step(), 0..40),
        round_trip in 0..6_usize,
    ) {
        let initial = vec![comment("open", false), comment("yanked", true), comment("third", false)];
        let mut state = State::with_comments(initial.clone());
        let mut undo = UndoStack::default();
        let mut writes = Vec::new();
        // The review before and after each recorded action, the last one last, and those of the undone actions.
        let mut done: Vec<(Shown, Shown)> = Vec::new();
        let mut undone: Vec<(Shown, Shown)> = Vec::new();

        for step in steps {
            let id = |state: &State, index: usize| {
                state.ids.iter().copied().filter(|&id| state.comments.written(id).is_some()).nth(index)
            };
            let shown = state.shown();
            let (changes, step_writes) = match step {
                Step::Undo | Step::Redo => {
                    let is_undo = matches!(step, Step::Undo);
                    let mut review = state.review();
                    let result = if is_undo { undo.undo(&mut review) } else { undo.redo(&mut review) };
                    writes.extend(review.into_writes());
                    let (from, to) = if is_undo { (&mut done, &mut undone) } else { (&mut undone, &mut done) };
                    match from.pop() {
                        Some((before, after)) => {
                            prop_assert!(result.is_some());
                            prop_assert_eq!(&state.shown(), if is_undo { &before } else { &after });
                            to.push((before, after));
                        }
                        None => prop_assert!(result.is_none()),
                    }
                    continue;
                }
                Step::Toggle { change, hunks, description, version } => {
                    let marks = ChangeMarks {
                        change: self::change(change),
                        description_hash: description.then(|| DescriptionHash::of("wip")),
                        files: vec![FileMarks {
                            path: RepoPath::new(PATHS[0]),
                            hunks,
                        }],
                    };
                    let versions = version
                        .map(|version| (self::change(change), ReviewedVersion::new(version.to_string().into_bytes())))
                        .into_iter()
                        .collect();
                    let mut review = state.review();
                    let Toggled { edits, .. } = review
                        .toggle(vec![marks], Vec::new(), versions)
                        .expect("the marks are loaded");
                    (edits, review.into_writes())
                }
                Step::Delete(indices) => {
                    let ids = indices.into_iter().filter_map(|index| id(&state, index)).collect_vec();
                    let mut review = state.review();
                    (review.delete(&ids).into_iter().collect(), review.into_writes())
                }
                Step::Send(indices) => {
                    let ids = indices.into_iter().filter_map(|index| id(&state, index)).collect_vec();
                    let mut review = state.review();
                    (review.yank(&ids).into_iter().collect(), review.into_writes())
                }
                Step::Add(yanked) => {
                    let added = comment("added", yanked);
                    state.ids.push(added.id);
                    let mut review = state.review();
                    (vec![review.add(added)], review.into_writes())
                }
                Step::Edit { comment, body, reopens } => {
                    let Some(id) = id(&state, comment) else { continue };
                    let mut review = state.review();
                    let reopened = reopens.then(|| review.reopen(id)).flatten();
                    let edited = review.edit(id, Body::new(&format!("body {body}")).unwrap());
                    (edited.into_iter().chain(reopened).collect(), review.into_writes())
                }
            };
            writes.extend(step_writes);
            if !changes.is_empty() {
                done.push((shown, state.shown()));
                undone.clear();
            }
            undo.record("the action".to_owned(), changes, place());
            undo.finish(place());
        }

        // Undos followed by as many redos leave the review as it was.
        let start = state.shown();
        let round_trip = round_trip.min(done.len());
        for _ in 0..round_trip {
            let mut review = state.review();
            undo.undo(&mut review);
            writes.extend(review.into_writes());
        }
        for _ in 0..round_trip {
            let mut review = state.review();
            undo.redo(&mut review);
            writes.extend(review.into_writes());
        }
        prop_assert_eq!(&state.shown(), &start);
        prop_assert_eq!(stored(initial, writes, &state.ids), start);

        while let Some((expected, _)) = done.pop() {
            let undone = undo.undo(&mut state.review());
            prop_assert!(undone.is_some());
            prop_assert_eq!(state.shown(), expected);
        }
        prop_assert!(undo.undo(&mut state.review()).is_none());
    }
}
