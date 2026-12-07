use std::assert_matches;

use itertools::Itertools as _;
use model::RepoPath;
use rand::{RngExt as _, SeedableRng as _};
use rand_chacha::ChaCha20Rng;
use repo_fixture::TestRepo;
use rstest::rstest;

use super::{
    FileVersion, HunkLevel, MarkerStyle, MaterializeOptions, SameChangeRule, StoredTerm, StoredVersion, Version,
};
use crate::{
    ContentId, Contents, FileKind, InvalidContentId, Range, ReadError,
    test_support::{Merges, READ_LIMIT, index_of, load},
};

/// The path of the file `a`.
fn path_a() -> RepoPath {
    RepoPath::new("a").expect("the path is valid")
}

#[tokio::test]
async fn a_conflict_reads_with_conflict_markers() {
    let merges = Merges::new();
    let stack = load(merges.repo.root(), merges.range()).await;
    let merge = &stack.commits()[index_of(&stack, &merges.merge)];
    let conflict = merge.files[0]
        .change
        .before()
        .expect("`a` is conflicted before the merge");

    let contents = stack
        .workspace()
        .read(&path_a(), conflict, READ_LIMIT)
        .await
        .expect("the conflict can be read");

    let Contents::Bytes(bytes) = contents else {
        panic!("the conflict is small");
    };
    let text = String::from_utf8(bytes).expect("the conflict is text");
    assert!(
        text.starts_with("<<<<<<<") && text.contains("left") && text.contains("right"),
        "{text}"
    );
}

#[tokio::test]
async fn a_version_larger_than_the_limit_isnt_read() {
    let mut repo = TestRepo::init();
    let commit = repo.commit(&[&repo.root_commit()], "commit", &[("a", Some("0123456789"))]);
    repo.edit(&commit);
    let stack = load(repo.root(), Range::default()).await;
    let version = stack.commits()[0].files[0].change.after().expect("the commit adds `a`");

    let contents = stack
        .workspace()
        .read(&path_a(), version, 9)
        .await
        .expect("the size can be read");

    assert_eq!(contents, Contents::TooLarge { size: 10 });
}

#[tokio::test]
async fn a_content_id_reads_the_same_content_as_its_version() {
    let merges = Merges::new();
    let stack = load(merges.repo.root(), merges.range()).await;
    let mut conflicts = 0;

    for commit in stack.commits() {
        for file in commit.files.iter() {
            for version in [file.change.before(), file.change.after()].into_iter().flatten() {
                let id =
                    ContentId::from_bytes(version.content_id().as_ref().to_vec()).expect("the bytes are a content ID");

                let by_id = stack.workspace().read_content(&file.path, &id, READ_LIMIT).await;
                let by_version = stack.workspace().read(&file.path, version, READ_LIMIT).await;

                assert_eq!(
                    by_id.expect("the content can be read by its ID"),
                    by_version.expect("the version can be read"),
                    "{version:?}"
                );
                assert_eq!(&id.decode().expect("the ID decodes"), version);
                conflicts += usize::from(version.kind() == FileKind::Conflict);
            }
        }
    }

    assert!(conflicts > 0, "a conflict is among the versions");
}

#[tokio::test]
async fn the_content_id_of_a_conflict_holds_the_options_that_it_reads_with() {
    let merges = Merges::new();
    let stack = load(merges.repo.root(), merges.range()).await;
    let merge = &stack.commits()[index_of(&stack, &merges.merge)];
    let conflict = merge.files[0]
        .change
        .before()
        .expect("`a` is conflicted before the merge");
    let Version::Conflict(conflict) = &conflict.0 else {
        panic!("`a` is conflicted before the merge");
    };
    let with_options = |marker_style, hunk_level| {
        let mut conflict = conflict.clone();
        conflict.options.marker_style = marker_style;
        conflict.options.hunk_level = hunk_level;
        FileVersion(Version::Conflict(conflict))
    };
    let diff = with_options(MarkerStyle::Diff, HunkLevel::Line);
    let git = with_options(MarkerStyle::Git, HunkLevel::Line);
    let words = with_options(MarkerStyle::Diff, HunkLevel::Word);
    assert_ne!(diff.content_id(), git.content_id());
    assert_ne!(diff.content_id(), words.content_id());

    let read = async |version: &FileVersion| {
        let contents = stack
            .workspace()
            .read_content(&path_a(), &version.content_id(), READ_LIMIT)
            .await
            .expect("the conflict can be read");
        let Contents::Bytes(bytes) = contents else {
            panic!("the conflict is small");
        };
        String::from_utf8(bytes).expect("the conflict is text")
    };

    assert!(
        read(&diff).await.contains("%%%%%%%"),
        "the diff style shows the diff of a side"
    );
    assert!(read(&git).await.contains("|||||||"), "the Git style shows the base");
}

/// Bytes that don't decode as a version, or that decode as a conflict that no tree holds.
#[rstest]
#[case::not_a_version(&[7; 20])]
// A conflict of one absent term.
#[case::one_absent_term(&[3, 1, 0, 0, 0, 0, 0])]
// A conflict of one directory.
#[case::one_directory(&[3, 1, 1, 3, 0, 0, 0, 0, 0])]
// A conflict of three absent terms.
#[case::three_absent_terms(&[3, 3, 0, 0, 0, 0, 0, 0, 0])]
fn bytes_that_no_version_gives_arent_a_content_id(#[case] bytes: &[u8]) {
    assert_matches!(ContentId::from_bytes(bytes), Err(InvalidContentId));
}

#[tokio::test]
async fn a_content_id_that_the_repository_doesnt_have_isnt_found() {
    let mut other = TestRepo::init();
    let commit = other.commit(&[&other.root_commit()], "commit", &[("a", Some("a\n"))]);
    other.edit(&commit);
    let other_stack = load(other.root(), Range::default()).await;
    let version = other_stack.commits()[0].files[0]
        .change
        .after()
        .expect("the commit adds `a`");

    let repo = TestRepo::init();
    let stack = load(repo.root(), Range::default()).await;
    let result = stack
        .workspace()
        .read_content(&path_a(), &version.content_id(), READ_LIMIT)
        .await;

    assert_matches!(result, Err(ReadError::NotFound));
}

/// Reads content IDs that no version gives: conflicts of any shape over real and unreal object IDs, real IDs with a
/// byte changed or cut short, and random bytes. The test fails if a check of the bytes or a read panics.
#[tokio::test(flavor = "multi_thread")]
async fn a_read_of_any_content_id_never_panics() {
    use jj_lib::{object_id::ObjectId as _, repo::Repo as _};

    const READS: usize = 150_000;

    let merges = Merges::new();
    let stack = load(merges.repo.root(), merges.range()).await;
    let workspace = stack.workspace();

    // Object IDs of every length and kind: none, cut short, of a missing object, of SHA-256's length, and the real IDs
    // of blobs, trees and commits.
    let mut pool: Vec<Vec<u8>> = vec![
        vec![],
        vec![0; 19],
        vec![0; 20],
        vec![0xff; 20],
        vec![1; 21],
        vec![2; 32],
    ];
    let mut real_ids = Vec::new();
    for commit in stack.commits() {
        let id = jj_lib::backend::CommitId::try_from_hex(commit.metadata.commit_id.as_ref()).expect("the ID is hex");
        let recorded = stack
            .repo()
            .store()
            .get_commit_async(&id)
            .await
            .expect("the commit can be read");
        pool.push(id.to_bytes());
        pool.extend(recorded.tree().tree_ids().iter().map(|id| id.to_bytes()));
        for file in commit.files.iter() {
            for version in [file.change.before(), file.change.after()].into_iter().flatten() {
                real_ids.push(version.content_id());
                if let Version::File { id, .. } = &version.0 {
                    pool.push(id.to_bytes());
                }
            }
        }
    }

    // A seeded generator gives the same bytes in every run, so that a failure reproduces.
    let mut rng = ChaCha20Rng::seed_from_u64(0x5eed);
    let styles = [
        MarkerStyle::Diff,
        MarkerStyle::DiffExperimental,
        MarkerStyle::Snapshot,
        MarkerStyle::Git,
    ];
    for _ in 0..READS {
        let bytes: Vec<u8> = match rng.random_range(0..10) {
            0 => (0..rng.random_range(0..40)).map(|_| rng.random()).collect(),

            1 => {
                let mut bytes = real_ids[rng.random_range(0..real_ids.len())].as_ref().to_vec();
                if rng.random() {
                    let at = rng.random_range(0..bytes.len());
                    bytes[at] = rng.random();
                } else {
                    bytes.truncate(rng.random_range(0..bytes.len()));
                }
                bytes
            }

            2 => {
                let id = pool[rng.random_range(0..pool.len())].clone();
                let stored = match rng.random_range(0..3) {
                    0 => StoredVersion::File {
                        id,
                        executable: rng.random(),
                    },
                    1 => StoredVersion::Symlink { id },
                    _ => StoredVersion::Submodule { commit: id },
                };
                postcard::to_allocvec(&stored).expect("a stored version serializes")
            }

            _ => {
                let count = [1, 2, 3, 3, 3, 4, 5, 5, 7, 9][rng.random_range(0..10)];
                let terms = (0..count)
                    .map(|_| {
                        let id = pool[rng.random_range(0..pool.len())].clone();
                        match rng.random_range(0..6) {
                            0 => None,
                            1 | 2 => Some(StoredTerm::File {
                                id,
                                executable: rng.random(),
                            }),
                            3 => Some(StoredTerm::Symlink { id }),
                            4 => Some(StoredTerm::Submodule { commit: id }),
                            _ => Some(StoredTerm::Tree { id }),
                        }
                    })
                    .collect_vec();
                let label =
                    |rng: &mut ChaCha20Rng| ["", "side", "a\nb", "\u{0}", "<<<<<<<"][rng.random_range(0..5)].to_owned();
                let labels = match rng.random_range(0..5) {
                    0 => Vec::new(),
                    1 => vec![String::new(); count],
                    2 => (0..rng.random_range(0..8)).map(|_| label(&mut rng)).collect(),
                    _ => (0..count).map(|_| label(&mut rng)).collect(),
                };
                let stored = StoredVersion::Conflict {
                    terms,
                    labels,
                    options: MaterializeOptions {
                        marker_style: styles[rng.random_range(0..4)],
                        hunk_level: [HunkLevel::Line, HunkLevel::Word][rng.random_range(0..2)],
                        same_change: [SameChangeRule::Keep, SameChangeRule::Accept][rng.random_range(0..2)],
                    },
                };
                postcard::to_allocvec(&stored).expect("a stored version serializes")
            }
        };

        let limit = [0, 5, READ_LIMIT, READ_LIMIT][rng.random_range(0..4)];
        if let Ok(id) = ContentId::from_bytes(bytes) {
            let _ = workspace.read_content(&path_a(), &id, limit).await;
        }
    }
}

/// The ID of a version whose object ID has the length of a SHA-256 hash, in a repository that uses SHA-1.
#[rstest]
// File { id: [2; 32], executable: false }
#[case::file(&[&[0, 32][..], &[2; 32][..], &[0][..]].concat())]
// Symlink { id: [2; 32] }
#[case::symlink(&[&[1, 32][..], &[2; 32][..]].concat())]
// Conflict { terms: [Some(File { id: [2; 32], executable: false }), None, None], labels: [], options: (Diff, Line, Keep) }
#[case::conflict(&[&[3, 3, 1, 0, 32][..], &[2; 32][..], &[0, 0, 0, 0, 0, 0, 0][..]].concat())]
#[tokio::test]
async fn an_object_id_of_another_hash_is_invalid(#[case] bytes: &[u8]) {
    let repo = TestRepo::init();
    let stack = load(repo.root(), Range::default()).await;

    let result = stack
        .workspace()
        .read_content(
            &path_a(),
            &ContentId::from_bytes(bytes).expect("the bytes are a content ID"),
            READ_LIMIT,
        )
        .await;

    assert_matches!(result, Err(ReadError::OtherHashKind));
}
