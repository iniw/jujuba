//! Builds jj repositories in temporary directories, for tests.
//!
//! The repositories are built through jj-lib rather than the `jj` binary, so that they always match the version of
//! jj-lib that jujuba reads them with. Each change goes through a transaction, which writes an operation, as `jj`
//! would, and a change to the working-copy commit of the default workspace also updates its files on disk.
//!
//! The functions panic on errors, because a test can't go on without its repository.

use std::{
    any::TypeId,
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::Write as _,
    iter,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex, OnceLock, PoisonError},
    time::SystemTime,
};

use itertools::Itertools as _;
use jj_lib::{
    backend::{CopyId, TreeValue},
    commit::merge_commit_trees,
    config::{ConfigLayer, ConfigSource, StackedConfig},
    default_backend_factories::{default_backend_factories, default_working_copy_factories},
    git::{self, GitSubprocessOptions},
    gitignore::GitIgnoreFile,
    local_working_copy::LocalWorkingCopyFactory,
    matchers::{EverythingMatcher, NothingMatcher},
    merge::Merge,
    merged_tree::MergedTree,
    merged_tree_builder::MergedTreeBuilder,
    object_id::ObjectId as _,
    op_store::{RefTarget, RemoteRef, RemoteRefState},
    ref_name::{RefName, RemoteName, RemoteRefSymbol, WorkspaceName, WorkspaceNameBuf},
    repo::{ReadonlyRepo, Repo},
    repo_path::RepoPathBuf,
    settings::UserSettings,
    transaction::Transaction,
    working_copy::SnapshotOptions,
    workspace::{DefaultWorkspaceLoaderFactory, Workspace, WorkspaceLoaderFactory as _},
};
use jujuba_model::ChangeId;
use tempfile::TempDir;

/// A colocated jj repository in a temporary directory, which the test builds commit by commit.
///
/// The directory is deleted when the repository is dropped.
pub struct TestRepo {
    /// The temporary directory, which holds the default workspace and the workspaces that
    /// [`add_workspace`](Self::add_workspace) adds.
    dir: TempDir,

    /// The default workspace, whose files on disk the repository keeps up to date.
    workspace: Workspace,

    /// The workspaces that [`add_workspace`](Self::add_workspace) added, by name.
    other_workspaces: HashMap<String, Workspace>,

    /// The working-copy commit that the files of the default workspace show while
    /// [`pause_checkouts`](Self::pause_checkouts) keeps them as they are.
    paused_checkout: Option<Commit>,

    /// The repository at its latest operation.
    repo: Arc<ReadonlyRepo>,
}

impl TestRepo {
    /// Initializes a colocated repository, whose default workspace has an empty working-copy commit on the root
    /// commit.
    ///
    /// The repository is a copy of the one that the first call in the process initialized, because jj flushes each
    /// file that it writes to disk, which on macOS takes several milliseconds and waits for the flushes of every other
    /// process, while a copy flushes nothing.
    pub fn init() -> Self {
        static EMPTY: LazyLock<Snapshot> = LazyLock::new(|| {
            let dir = TempDir::new().expect("the temporary directory can be created");
            let root = dir.path().join("repo");
            fs::create_dir(&root).expect("the workspace directory can be created");

            let (workspace, repo) = pollster::block_on(Workspace::init_colocated_git(
                &settings(),
                &root,
                WorkspaceName::DEFAULT,
                // SHA-1, which Git uses by default.
                Default::default(),
            ))
            .expect("the repository can be initialized");

            Snapshot::of(TestRepo {
                dir,
                workspace,
                other_workspaces: HashMap::new(),
                paused_checkout: None,
                repo,
            })
        });

        EMPTY.restore()
    }

    /// Returns a copy of the repository that `build` builds, which only the first call with this `build` in the process
    /// builds, for a fixture that many tests start from, as [`init`](Self::init) does for the empty repository.
    ///
    /// `build` is a function or a closure that captures nothing, which must build the same repository whenever it runs,
    /// without other workspaces and without paused checkouts. The commits of the copies keep the times when the first
    /// call created them, so a test that shows those times relative to the present shouldn't start from a copy.
    pub fn build_once<F: FnOnce() -> Self + 'static>(build: F) -> Self {
        static BUILT: LazyLock<Mutex<HashMap<TypeId, Arc<OnceLock<Snapshot>>>>> = LazyLock::new(Default::default);

        // Each function and closure has a type of its own, which tells the repositories apart, unless the closure
        // captures values, which its type doesn't hold.
        const { assert!(size_of::<F>() == 0, "`build` captures nothing") };
        let snapshot = BUILT
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(TypeId::of::<F>())
            .or_default()
            .clone();

        snapshot.get_or_init(|| Snapshot::of(build())).restore()
    }

    /// The root directory of the default workspace.
    pub fn root(&self) -> &Path {
        self.workspace.workspace_root()
    }

    /// The root commit, which every other commit descends from.
    pub async fn root_commit(&self) -> Commit {
        Commit(self.repo.store().root_commit().await)
    }

    /// The visible commit with the description `description`, for example of a copy that
    /// [`build_once`](Self::build_once) returns, whose commits the test didn't get from the fixture's calls.
    ///
    /// # Panics
    ///
    /// If no visible commit or several have the description.
    pub fn find(&self, description: &str) -> Commit {
        let store = self.repo.store();
        let mut found = Vec::new();
        let mut seen = HashSet::new();
        let mut pending = self.repo.view().heads().iter().cloned().collect_vec();
        while let Some(id) = pending.pop() {
            if !seen.insert(id.clone()) {
                continue;
            }

            let commit = store.get_commit(&id).expect("a visible commit exists");
            pending.extend(commit.parent_ids().iter().cloned());

            if commit.description() == description {
                found.push(commit);
            }
        }

        Commit(
            found
                .into_iter()
                .exactly_one()
                .expect("one visible commit has the description"),
        )
    }

    /// The working-copy commit of the default workspace.
    pub fn working_copy(&self) -> Commit {
        self.working_copy_of(WorkspaceName::DEFAULT.as_str())
    }

    /// The working-copy commit of the workspace named `name`.
    pub fn working_copy_of(&self, name: &str) -> Commit {
        let id = self
            .repo
            .view()
            .get_wc_commit_id(WorkspaceName::new(name))
            .expect("the workspace has a working-copy commit");

        Commit(
            self.repo
                .store()
                .get_commit(id)
                .expect("the working-copy commit exists"),
        )
    }

    /// Creates a commit with `description` on `parents`, or on the root commit if `parents` is empty.
    /// The files come from merging the parents and applying `changes`. `(path, Some(content))` writes a file and
    /// `(path, None)` deletes one. A conflict between parents stays unless `changes` writes or deletes the file.
    pub fn commit(&mut self, parents: &[&Commit], description: &str, changes: &[(&str, Option<&str>)]) -> Commit {
        self.transact("commit", async |tx| {
            let parents = if parents.is_empty() {
                vec![tx.repo().store().root_commit().await]
            } else {
                parents.iter().map(|parent| parent.0.clone()).collect_vec()
            };
            let merged = merge_commit_trees(tx.repo().store(), tx.repo().index(), &parents)
                .await
                .expect("the trees of the parents can be merged");
            let tree = tree_with(&merged, changes).await;

            let commit = tx
                .repo_mut()
                .new_commit(parents.iter().map(|parent| parent.id().clone()).collect(), tree)
                .set_description(description)
                .write()
                .await
                .expect("the commit can be written");

            Commit(commit)
        })
    }

    /// Rewrites `commit` with `changes` applied to its files, as [`commit`](Self::commit) applies them, and
    /// rebases its descendants onto the rewritten commit. The rewritten commit keeps the change ID.
    pub fn rewrite(&mut self, commit: &Commit, changes: &[(&str, Option<&str>)]) -> Commit {
        self.transact("rewrite", async |tx| {
            let tree = tree_with(&commit.0.tree(), changes).await;

            let rewritten = tx
                .repo_mut()
                .rewrite_commit(&commit.0)
                .await
                .set_tree(tree)
                .write()
                .await
                .expect("the commit can be rewritten");

            Commit(rewritten)
        })
    }

    /// Rewrites `commit` with the description `description`, as `jj describe` does, and rebases its descendants onto
    /// the rewritten commit. The rewritten commit keeps the change ID and the tree.
    pub fn describe(&mut self, commit: &Commit, description: &str) -> Commit {
        self.transact("describe", async |tx| {
            let rewritten = tx
                .repo_mut()
                .rewrite_commit(&commit.0)
                .await
                .set_description(description)
                .write()
                .await
                .expect("the commit can be rewritten");

            Commit(rewritten)
        })
    }

    /// Rebases `commit` onto `onto`, and rebases its descendants. The rebased commit keeps the change ID, and has
    /// conflicts where its changes and those of `onto` touch the same lines.
    pub fn rebase(&mut self, commit: &Commit, onto: &Commit) -> Commit {
        self.transact("rebase", async |tx| {
            let rebased = jj_lib::rewrite::rebase_commit(tx.repo_mut(), commit.0.clone(), vec![onto.0.id().clone()])
                .await
                .expect("the commit can be rebased");

            Commit(rebased)
        })
    }

    /// Moves the changes of `sources` into `destination`, as `jj squash --from sources --into destination` does, and
    /// returns the rewritten destination. The destination and the sources become its predecessors, as `jj squash`
    /// records them, and the sources are abandoned.
    pub fn squash(&mut self, sources: &[&Commit], destination: &Commit) -> Commit {
        self.transact("squash", async |tx| {
            let mut terms = vec![(destination.0.tree(), "destination".to_owned())];
            for source in sources {
                let parent_tree = source
                    .0
                    .parent_tree(tx.repo().index())
                    .await
                    .expect("the parent tree of the source can be read");
                terms.push((parent_tree, "source's parents".to_owned()));
                terms.push((source.0.tree(), "source".to_owned()));
            }

            let tree = MergedTree::merge(Merge::from_vec(terms))
                .await
                .expect("the changes of the sources apply to the destination");

            for source in sources {
                tx.repo_mut().record_abandoned_commit(&source.0);
            }

            let predecessors = iter::once(destination)
                .chain(sources.iter().copied())
                .map(|commit| commit.0.id().clone())
                .collect();
            let squashed = tx
                .repo_mut()
                .rewrite_commit(&destination.0)
                .await
                .set_tree(tree)
                .set_predecessors(predecessors)
                .write()
                .await
                .expect("the destination can be rewritten");

            Commit(squashed)
        })
    }

    /// Splits `commit` in two, as `jj split` does: the first commit keeps the change ID and the changes of `commit` to
    /// `paths`, and a new commit on it, with a new change ID, gets the other changes. Returns the two commits.
    pub fn split(&mut self, commit: &Commit, paths: &[&str]) -> (Commit, Commit) {
        self.transact("split", async |tx| {
            let parent_tree = commit
                .0
                .parent_tree(tx.repo().index())
                .await
                .expect("the parent tree can be read");
            let mut builder = MergedTreeBuilder::new(parent_tree);
            for path in paths {
                let path = RepoPathBuf::from_internal_string(*path).expect("the path is a valid repository path");
                let value = commit.0.tree().path_value(&path).await.expect("the file can be read");
                builder
                    .set_or_remove_merge(path, value)
                    .expect("the value fits the tree");
            }

            let first_tree = builder.write_tree().await.expect("the tree can be written");

            let first = tx
                .repo_mut()
                .rewrite_commit(&commit.0)
                .await
                .set_tree(first_tree)
                .write()
                .await
                .expect("the first commit can be written");
            let second = tx
                .repo_mut()
                .new_commit(vec![first.id().clone()], commit.0.tree())
                .set_description(commit.0.description())
                .set_predecessors(vec![commit.0.id().clone()])
                .write()
                .await
                .expect("the second commit can be written");

            (Commit(first), Commit(second))
        })
    }

    /// Makes `commit` the working-copy commit of the default workspace, as `jj edit` does.
    pub fn edit(&mut self, commit: &Commit) {
        self.transact("edit", async |tx| {
            tx.repo_mut()
                .edit(WorkspaceName::DEFAULT.to_owned(), &commit.0)
                .await
                .expect("the commit can be edited");
        });
    }

    /// Points `trunk()` at `commit`, through the remote bookmark `main@origin` that jj's default `trunk()` alias
    /// looks for.
    pub fn set_trunk(&mut self, commit: &Commit) {
        self.set_remote_bookmark("main", "origin", commit);
    }

    /// Points the tracked remote bookmark `name@remote` at `commit`, as `jj git fetch` does after someone pushed it.
    pub fn set_remote_bookmark(&mut self, name: &str, remote: &str, commit: &Commit) {
        self.transact("set remote bookmark", async |tx| {
            let symbol = RemoteRefSymbol {
                name: RefName::new(name),
                remote: RemoteName::new(remote),
            };

            let remote_ref = RemoteRef {
                target: RefTarget::normal(commit.0.id().clone()),
                state: RemoteRefState::Tracked,
            };

            tx.repo_mut().set_remote_bookmark(symbol, remote_ref);
        });
    }

    /// Snapshots the files of the default workspace into its working-copy commit, as `jj status` does, and returns the
    /// rewritten commit.
    pub fn snapshot_working_copy(&mut self) -> Commit {
        let working_copy = self.working_copy();

        pollster::block_on(async {
            let mut locked = self
                .workspace
                .start_working_copy_mutation()
                .await
                .expect("the working copy can be locked");
            let options = SnapshotOptions {
                base_ignores: GitIgnoreFile::empty(),
                progress: None,
                start_tracking_matcher: &EverythingMatcher,
                force_tracking_matcher: &NothingMatcher,
                max_new_file_size: u64::MAX,
            };
            let (tree, _stats) = locked
                .locked_wc()
                .snapshot(&options)
                .await
                .expect("the working copy can be snapshotted");

            let mut tx = self.repo.start_transaction();
            let snapshot = tx
                .repo_mut()
                .rewrite_commit(&working_copy.0)
                .await
                .set_tree(tree)
                .write()
                .await
                .expect("the working-copy commit can be rewritten");
            tx.repo_mut()
                .rebase_descendants()
                .await
                .expect("the descendants can be rebased");
            self.repo = tx
                .commit("snapshot working copy")
                .await
                .expect("the transaction can be committed");

            locked
                .finish(self.repo.op_id().clone())
                .await
                .expect("the working copy can be unlocked");

            Commit(snapshot)
        })
    }

    /// Points the local bookmark `name` at `commit`.
    pub fn set_bookmark(&mut self, name: &str, commit: &Commit) {
        self.transact("set bookmark", async |tx| {
            tx.repo_mut()
                .set_local_bookmark_target(RefName::new(name), RefTarget::normal(commit.0.id().clone()));
        });
    }

    /// Abandons `commit`, as `jj abandon` does: its children move onto its parents, and when it is the working-copy
    /// commit, a new empty working-copy commit takes its place on its parents.
    pub fn abandon(&mut self, commit: &Commit) {
        self.transact("abandon", async |tx| {
            tx.repo_mut().record_abandoned_commit(&commit.0);
        });
    }

    /// Restores the repository to the operation before the latest one, as `jj undo` does, in a new operation: the
    /// commits that the latest operation abandoned or rewrote come back.
    pub fn undo(&mut self) {
        let view = pollster::block_on(self.previous_repo()).view().store_view().clone();
        self.transact("undo", async |tx| tx.repo_mut().set_view(view));
    }

    /// Creates another visible commit of the change of `commit`, on the same parents, with `changes` applied to its
    /// files, as a concurrent rewrite does, so that the change becomes divergent. Returns the new commit.
    pub fn diverge(&mut self, commit: &Commit, changes: &[(&str, Option<&str>)]) -> Commit {
        self.transact("diverge", async |tx| {
            let tree = tree_with(&commit.0.tree(), changes).await;

            let divergent = tx
                .repo_mut()
                .new_commit(commit.0.parent_ids().to_vec(), tree)
                .set_change_id(commit.0.change_id().clone())
                .set_description(commit.0.description())
                .write()
                .await
                .expect("the commit can be written");

            Commit(divergent)
        })
    }

    /// Deletes the local bookmark `name`, as `jj bookmark delete` does.
    pub fn delete_bookmark(&mut self, name: &str) {
        self.transact("delete bookmark", async |tx| {
            tx.repo_mut()
                .set_local_bookmark_target(RefName::new(name), RefTarget::absent());
        });
    }

    /// Changes the description of `commit` in an operation on top of the operation before the latest one, as a
    /// `jj describe` that ran at the same time as the latest command would. The repository then has two operation
    /// heads, until a `jj` command merges them.
    ///
    /// `commit` must already exist at the operation before the latest one, because the new operation starts there. The
    /// fixture's later changes build on the latest operation, not on the new one.
    pub fn describe_concurrently(&mut self, commit: &Commit, description: &str) {
        pollster::block_on(async {
            let mut tx = self.previous_repo().await.start_transaction();
            tx.repo_mut()
                .rewrite_commit(&commit.0)
                .await
                .set_description(description)
                .write()
                .await
                .expect("the commit can be rewritten");
            tx.repo_mut()
                .rebase_descendants()
                .await
                .expect("the descendants can be rebased");
            tx.commit("describe concurrently")
                .await
                .expect("the transaction can be committed");
        });
    }

    /// Writes `content` to the file at `path` in the default workspace, creating its parent directories.
    pub fn write(&self, path: &str, content: &str) {
        let path = self.root().join(path);

        fs::create_dir_all(path.parent().expect("a file in the workspace has a parent"))
            .expect("the parent directories can be created");
        fs::write(&path, content).expect("the file can be written");
    }

    /// Adds a workspace named `name`, colocated with a Git worktree as `jj workspace add` creates it, whose
    /// working-copy commit is a new commit on `parent`. Returns its root directory, with symbolic links resolved as jj
    /// resolves them.
    pub fn add_workspace(&mut self, name: &str, parent: &Commit) -> PathBuf {
        let root = self.dir.path().join(name);

        let subprocess_options = GitSubprocessOptions::from_settings(&settings()).expect("the Git settings are valid");
        git::create_worktree(self.repo.store(), subprocess_options, &root).expect("the Git worktree can be created");

        let (mut workspace, repo) = pollster::block_on(Workspace::init_workspace_with_existing_repo(
            &root,
            self.workspace.repo_path(),
            &self.repo,
            &LocalWorkingCopyFactory {},
            WorkspaceNameBuf::from(name),
            Some(WorkspaceName::DEFAULT),
        ))
        .expect("the workspace can be added");

        self.repo = repo;

        // Like `jj workspace add`, this replaces the empty working-copy commit on the root commit, which the new
        // workspace starts with, by a new commit on `parent`, and then checks out that commit.
        let name = workspace.workspace_name().to_owned();
        let commit = self.transact("add workspace", async |tx| {
            tx.repo_mut()
                .check_out(name, &parent.0)
                .await
                .expect("the new working-copy commit can be created")
        });

        pollster::block_on(workspace.check_out(self.repo.op_id().clone(), None, &commit))
            .expect("the workspace can check out its working-copy commit");

        let root = workspace.workspace_root().to_owned();
        self.other_workspaces
            .insert(workspace.workspace_name().as_str().to_owned(), workspace);

        root
    }

    /// Checks out the working-copy commit of the workspace named `name`, which [`add_workspace`](Self::add_workspace)
    /// added, as `jj workspace update-stale` does after another workspace rewrote that commit: jj updates the files and
    /// its state of the working copy, without a new operation.
    pub fn update_stale_workspace(&mut self, name: &str) {
        let commit = self.working_copy_of(name);
        let workspace = self.other_workspaces.get_mut(name).expect("the workspace was added");

        pollster::block_on(workspace.check_out(self.repo.op_id().clone(), None, &commit.0))
            .expect("the workspace can check out its working-copy commit");
    }

    /// Keeps the files of the default workspace and jj's state of them as they are, until
    /// [`resume_checkouts`](Self::resume_checkouts), as if `jj` had written an operation that changes the
    /// working-copy commit, but not yet updated the working copy.
    pub fn pause_checkouts(&mut self) {
        if self.paused_checkout.is_none() {
            self.paused_checkout = Some(self.working_copy());
        }
    }

    /// Checks out the working-copy commit of the default workspace, if it changed since
    /// [`pause_checkouts`](Self::pause_checkouts).
    pub fn resume_checkouts(&mut self) {
        if let Some(old_working_copy) = self.paused_checkout.take() {
            self.check_out_if_changed(&old_working_copy);
        }
    }

    /// Runs `change` in a transaction, rebases the descendants of the commits that it rewrote or abandoned, commits the
    /// transaction, and checks out the new working-copy commit of the default workspace if it changed, unless
    /// checkouts are paused. Returns what `change` returns.
    fn transact<T>(&mut self, description: &str, change: impl AsyncFnOnce(&mut Transaction) -> T) -> T {
        let old_working_copy = self.working_copy();

        let mut tx = self.repo.start_transaction();
        let result = pollster::block_on(async {
            let result = change(&mut tx).await;
            tx.repo_mut()
                .rebase_descendants()
                .await
                .expect("the descendants can be rebased");

            result
        });
        self.repo = pollster::block_on(tx.commit(description)).expect("the transaction can be committed");

        if self.paused_checkout.is_none() {
            self.check_out_if_changed(&old_working_copy);
        }

        result
    }

    /// The repository at the first parent of the latest operation.
    async fn previous_repo(&self) -> Arc<ReadonlyRepo> {
        let parents = self
            .repo
            .operation()
            .parents()
            .await
            .expect("the latest operation has a parent");
        let parent = parents.first().expect("the latest operation isn't the root operation");

        self.repo
            .loader()
            .load_at(parent)
            .await
            .expect("the repository loads at the previous operation")
    }

    /// Checks out the working-copy commit of the default workspace if it isn't `old_working_copy`, whose files the
    /// workspace shows.
    fn check_out_if_changed(&mut self, old_working_copy: &Commit) {
        let new_working_copy = self.working_copy();

        if new_working_copy.0.id() != old_working_copy.0.id() {
            pollster::block_on(self.workspace.check_out(
                self.repo.op_id().clone(),
                Some(&old_working_copy.0.tree()),
                &new_working_copy.0,
            ))
            .expect("the new working-copy commit can be checked out");
        }
    }
}

/// A commit of a [`TestRepo`].
#[derive(Clone, Debug)]
pub struct Commit(jj_lib::commit::Commit);

impl Commit {
    /// The ID of the commit's change, which stays the same when [`TestRepo::rewrite`] rewrites the commit.
    pub fn change_id(&self) -> ChangeId {
        // The repository is stored in Git, and jj's Git backend gives every change an ID of 16 bytes.
        ChangeId::from(self.0.change_id().reverse_hex())
    }

    /// The ID of the commit, in hex.
    pub fn commit_id(&self) -> String {
        self.0.id().hex()
    }
}

/// The directories and files of a [`TestRepo`], from which [`restore`](Self::restore) makes copies of the repository
/// without writing them through jj.
///
/// jj makes the disk flush each file that it writes, which on macOS is an `F_FULLFSYNC` that takes several milliseconds
/// and waits for the flushes of every other process. So building a repository through jj takes most of the time of
/// a test, and the flushes of tests that run in parallel wait for each other, while a copy flushes nothing.
struct Snapshot {
    /// Each directory and file by its path in the repository's temporary directory, each directory before what it
    /// holds.
    entries: Vec<(PathBuf, Entry)>,

    /// How many change IDs jj drew from the random numbers of [`settings`] to build the repository, which a copy draws
    /// too, so that its new commits get the change IDs that those of the repository would.
    change_ids: usize,
}

impl Snapshot {
    /// Reads the directories and files of `repo`, which has no other workspaces, because those refer to the directory
    /// of the repository.
    fn of(repo: TestRepo) -> Self {
        assert!(
            repo.other_workspaces.is_empty() && repo.paused_checkout.is_none(),
            "a snapshot keeps the files of the default workspace and jj's state of them"
        );

        // jj's random numbers give no position, so this finds the position of the change ID that the repository would
        // draw next among those of new random numbers.
        let length = repo.repo.store().change_id_length();
        let next = repo.repo.settings().get_rng().new_change_id(length);
        let new = settings().get_rng();
        let change_ids = iter::repeat_with(|| new.new_change_id(length))
            .take(100_000)
            .position(|change_id| change_id == next)
            .expect("the repository's random numbers are those of the settings");

        let mut entries = Vec::new();
        let mut directories = vec![PathBuf::new()];
        while let Some(directory) = directories.pop() {
            let read = fs::read_dir(repo.dir.path().join(&directory)).expect("the directory can be read");

            for entry in read {
                let entry = entry.expect("the directory can be read");
                let path = directory.join(entry.file_name());
                let metadata = entry.metadata().expect("the metadata can be read");

                if metadata.is_dir() {
                    entries.push((path.clone(), Entry::Directory));
                    directories.push(path);
                } else {
                    assert!(metadata.is_file(), "the repository holds only directories and files");
                    let content = fs::read(entry.path()).expect("the file can be read");
                    let modified = metadata.modified().expect("the file system records when files change");
                    entries.push((path, Entry::File { content, modified }));
                }
            }
        }

        Self { entries, change_ids }
    }

    /// Writes the directories and files into a new temporary directory, and opens the repository there.
    fn restore(&self) -> TestRepo {
        let dir = TempDir::new().expect("the temporary directory can be created");

        for (path, entry) in &self.entries {
            let path = dir.path().join(path);

            match entry {
                Entry::Directory => fs::create_dir(&path).expect("the directory can be created"),
                Entry::File { content, modified } => {
                    let mut file = File::create(&path).expect("the file can be created");
                    file.write_all(content).expect("the file can be written");
                    file.set_modified(*modified).expect("the time of the file can be set");
                }
            }
        }

        // jj resolves the paths of the workspaces that it records relative to the repository's path, which is
        // canonical when jj initializes the repository, so a path through a symbolic link, such as macOS's `/tmp`,
        // would resolve them to paths that don't exist.
        let root = fs::canonicalize(dir.path().join("repo")).expect("the workspace's path can be resolved");
        let workspace = DefaultWorkspaceLoaderFactory
            .create(&root)
            .and_then(|loader| {
                loader.load(
                    &settings(),
                    &default_backend_factories(),
                    &default_working_copy_factories(),
                )
            })
            .expect("the workspace loads");
        let repo = pollster::block_on(workspace.repo_loader().load_at_head(Some(workspace.workspace_name())))
            .expect("the repository loads");
        let rng = repo.settings().get_rng();

        for _ in 0..self.change_ids {
            rng.new_change_id(repo.store().change_id_length());
        }

        TestRepo {
            dir,
            workspace,
            other_workspaces: HashMap::new(),
            paused_checkout: None,
            repo,
        }
    }
}

/// A directory or a file of a [`Snapshot`].
enum Entry {
    Directory,
    File {
        content: Vec<u8>,

        /// When the file last changed, which jj records for the files of the working copy.
        modified: SystemTime,
    },
}

/// Returns `base` with `changes` applied, as [`TestRepo::commit`] describes them.
async fn tree_with(base: &MergedTree, changes: &[(&str, Option<&str>)]) -> MergedTree {
    let store = base.store();
    let mut builder = MergedTreeBuilder::new(base.clone());

    for &(path, content) in changes {
        let path = RepoPathBuf::from_internal_string(path).expect("the path is a valid repository path");

        let value = match content {
            Some(content) => {
                let id = store
                    .write_file(&path, &mut content.as_bytes())
                    .await
                    .expect("the file can be written");

                Some(TreeValue::File {
                    id,
                    executable: false,
                    copy_id: CopyId::placeholder(),
                })
            }

            None => None,
        };

        builder.set_or_remove(path, value);
    }

    builder.write_tree().await.expect("the tree can be written")
}

/// The settings that the repositories are built with: jj-lib's defaults, a fixed author and a fixed seed for change
/// IDs.
fn settings() -> UserSettings {
    let mut config = StackedConfig::with_defaults();

    let mut layer = ConfigLayer::empty(ConfigSource::User);
    layer
        .set_value("user.name", "Test User")
        .expect("the name is a valid value");
    layer
        .set_value("user.email", "test.user@example.com")
        .expect("the email is a valid value");
    // The same change IDs in every run, so that a failing test fails the same way again.
    layer
        .set_value("debug.randomness-seed", 0)
        .expect("the seed is a valid value");
    config.add_layer(layer);

    UserSettings::from_config_and_home_dir(config, None).expect("the settings are valid")
}
