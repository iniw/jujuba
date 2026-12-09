use std::{
    borrow::Cow,
    fmt, io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use futures::{TryStreamExt as _, executor::block_on};
use itertools::Itertools as _;
use jj_cli::{
    cli_util::{find_workspace_dir, load_fileset_aliases, load_revset_aliases},
    command_error::CommandError,
    ui::Ui,
};
use jj_frontend::{
    revset_util::try_resolve_trunk_alias,
    runner::SnapshotConfig,
    workspace_env::{WorkspaceEnvironment, WorkspaceEnvironmentDiagnostics, WorkspaceEnvironmentError},
};
use jj_lib::{
    backend::{self, BackendError, CopyRecord},
    config::ConfigGetError,
    conflicts::ConflictMaterializeOptions,
    copies::CopyRecords,
    dag_walk_async,
    default_backend_factories::{default_backend_factories, default_working_copy_factories},
    file_util,
    fileset::{self, FilesetDiagnostics, FilesetParseError},
    git,
    gitignore::{GitIgnoreError, GitIgnoreFile},
    local_working_copy::{ExecChangeSetting, LocalWorkingCopy, TreeStateSettings},
    op_heads_store::OpHeadsStoreError,
    op_store::{OpStoreError, OperationId},
    op_walk,
    operation::Operation,
    ref_name::{WorkspaceName, WorkspaceNameBuf},
    repo::{ReadonlyRepo, RepoLoader, RepoLoaderError},
    repo_path::RepoPath as JjRepoPath,
    settings::HumanByteSize,
    store::Store,
    working_copy::WorkingCopy as _,
    workspace::{DefaultWorkspaceLoaderFactory, WorkspaceLoadError, WorkspaceLoader, WorkspaceLoaderFactory as _},
};

use crate::{
    config::{Config, ConfigError, FileStamps},
    copies::commit_copy_records,
    range::{RangeError, RevsetError},
    rewrites::Predecessors,
};

#[cfg(test)]
mod tests;

/// A jj workspace that jujuba reviews: its configuration, and the repository it belongs to.
///
/// It is cheap to clone and can be sent to other threads.
///
/// jujuba only reads the repository, so that it can't disturb an agent that runs `jj` in the workspace: it never
/// writes an operation, never takes the working-copy lock and never changes jj's state of the working copy. The only
/// things that it writes are those that jj-lib writes as a side effect of reading:
///
/// - Content-addressed objects in the Git store: the contents and trees of the changed files of the working copy,
///   which a snapshot stores, and the trees of merged parents and of rebased commits. No commit refers to them, so
///   they stay as loose objects. A snapshot after a save of one file in a directory of 100 files, in a repository of
///   30 such directories, added 3 objects, which take 12 KB on disk, so an hour of saves once a second adds about
///   43 MB. After about 2,200 saves, the loose objects pass the 6,700 at which Git's automatic gc starts, which then
///   warns on `git` commands that it can't remove them. `jj util gc`, or `git gc` followed by `git prune`, removes
///   them.
/// - The index of an operation, if jj's is missing, as `jj` would build it.
/// - One temporary file in `.jj/working_copy` when the workspace is opened, which jj-lib creates and deletes to check
///   whether the file system supports the executable bit.
///
/// Apart from these, jujuba creates the repository's config ID if it has none, through
/// [`ConfigId::find_or_create`](crate::ConfigId::find_or_create).
#[derive(Clone)]
pub struct Workspace(Arc<WorkspaceData>);

impl Workspace {
    /// Opens the workspace that contains `path`, which may be its root or any directory inside it, with the
    /// configuration that `config` reads. jujuba reads the files of a repository from its Git store, so it only opens
    /// a repository that jj stores in Git.
    pub async fn open(path: &Path, config: Config) -> Result<Self, OpenError> {
        let path = path.to_owned();

        on_blocking_thread(move || async move { Self::open_on_this_thread(&path, &config) }).await
    }

    /// Opens the workspace, as [`open`](Self::open) does, on the calling thread, which it blocks while it reads files.
    fn open_on_this_thread(path: &Path, config: &Config) -> Result<Self, OpenError> {
        let loader = workspace_loader(path)?;
        let (settings, mut stamps) = config.settings(loader.repo_path(), loader.workspace_root())?;
        let workspace = loader.load(
            &settings,
            &default_backend_factories(),
            &default_working_copy_factories(),
        )?;
        if git::get_git_backend(workspace.repo_loader().store()).is_err() {
            return Err(OpenError::NotGit);
        }

        // The aliases can only fail to load because of a config value of the wrong type, and jj-cli reports that as a
        // `CommandError`, which keeps the cause as a trait object.
        let aliases_error = |error: CommandError| OpenError::Aliases(error.error);
        let env = WorkspaceEnvironment::new(
            &mut WorkspaceEnvironmentDiagnostics::new(),
            &workspace,
            workspace.workspace_root(),
            Default::default(),
            load_fileset_aliases(&Ui::null(), settings.config()).map_err(aliases_error)?,
            load_revset_aliases(&Ui::null(), settings.config()).map_err(aliases_error)?,
        )?;

        let conflict_options = ConflictMaterializeOptions {
            marker_style: env.conflict_marker_style(),
            marker_len: None,
            merge: settings.merge_options()?,
        };

        let state_path = workspace.workspace_root().join(".jj").join("working_copy");
        let (snapshot_settings, ignore_files) =
            SnapshotSettings::new(&env, workspace.repo_loader(), &state_path, config)?;
        stamps.extend(ignore_files);

        Ok(Self(Arc::new(WorkspaceData {
            root: workspace.workspace_root().to_owned(),
            repo_path: workspace.repo_path().to_owned(),
            state_path,
            name: workspace.workspace_name().to_owned(),
            config: Mutex::new(config.clone()),
            loader: workspace.repo_loader().clone(),
            env,
            conflict_options,
            snapshot_settings,
            stamps,
            copies: Mutex::default(),
            predecessors: Mutex::default(),
        })))
    }

    /// The root directory of the workspace.
    pub fn root(&self) -> &Path {
        &self.0.root
    }

    /// The name of the workspace, such as `default`.
    pub fn name(&self) -> &str {
        self.0.name.as_str()
    }

    /// The directory of the repository, which all workspaces of the repository share. It identifies the repository.
    pub fn repo_path(&self) -> &Path {
        &self.0.repo_path
    }

    /// The predecessors of commits that the lookups of rewritten changes and of folded files read from the operations.
    pub(crate) fn predecessors(&self) -> &Mutex<Predecessors> {
        &self.0.predecessors
    }

    pub(crate) fn workspace_name(&self) -> &WorkspaceName {
        &self.0.name
    }

    pub(crate) fn store(&self) -> &Arc<Store> {
        self.0.loader.store()
    }

    /// The copies and renames that jj recorded from each of the commits `roots` to each of the commits `heads`, from
    /// those of the last call if it had the same commits.
    pub(crate) async fn commit_copies(
        &self,
        store: &Store,
        roots: &[backend::CommitId],
        heads: &[backend::CommitId],
    ) -> Result<CopyRecords, BackendError> {
        let cached = {
            let cache = self.0.copies.lock().expect("no thread panics while it holds the lock");

            cache
                .as_ref()
                .filter(|cached| cached.roots == roots && cached.heads == heads)
                .map(|cached| cached.records.clone())
        };
        let records = match cached {
            Some(records) => records,
            None => {
                let records: Arc<[CopyRecord]> = commit_copy_records(store, roots, heads).await?.into();
                *self.0.copies.lock().expect("no thread panics while it holds the lock") = Some(CachedCopies {
                    roots: roots.to_vec(),
                    heads: heads.to_vec(),
                    records: records.clone(),
                });

                records
            }
        };

        let mut copies = CopyRecords::default();
        copies.add_records(records.iter().cloned());

        Ok(copies)
    }

    pub(crate) fn conflict_options(&self) -> &ConflictMaterializeOptions {
        &self.0.conflict_options
    }

    pub(crate) fn snapshot_settings(&self) -> &SnapshotSettings {
        &self.0.snapshot_settings
    }

    pub(crate) fn state_path(&self) -> &Path {
        &self.0.state_path
    }

    /// Returns whether a file that the workspace's settings come from changed since the workspace was opened, so that
    /// opening it again would read other settings. It blocks the calling thread while it reads the files' times.
    pub(crate) fn settings_changed(&self) -> bool {
        self.0.stamps.changed()
    }

    /// Opens the workspace again, with the same configuration, to read the files that its settings come from again.
    /// It blocks the calling thread while it reads them.
    pub(crate) fn reopen(&self) -> Result<Self, OpenError> {
        let config = self
            .0
            .config
            .lock()
            .expect("no thread panics while it holds the lock")
            .clone();

        Self::open_on_this_thread(&self.0.root, &config)
    }

    /// Returns the workspace's environment for revsets in `repo`. `jj` replaces `trunk()` with `root()` when it names
    /// a bookmark that doesn't exist, and so does this.
    pub(crate) async fn revset_env(&self, repo: &ReadonlyRepo) -> Cow<'_, WorkspaceEnvironment> {
        let mut env = Cow::Borrowed(&self.0.env);

        if try_resolve_trunk_alias(repo, &env.revset_parse_context())
            .await
            .is_err()
        {
            let env = env.to_mut();
            env.revset_aliases_map_mut()
                .insert("trunk()", "root()", None)
                .expect("`root()` is a valid revset");
            env.reload_revset_expressions(&mut WorkspaceEnvironmentDiagnostics::new())
                .expect("the revsets loaded before, and `trunk()` only changed to `root()`");
        }

        env
    }

    /// Returns the current operation of the repository, without writing an operation.
    ///
    /// `RepoLoader::load_at_head` would merge several operation heads into a new operation, so this picks one of the
    /// heads instead: the newest of those that descend from the operation that jj last updated the working copy at,
    /// so that the working copy belongs to the picked operation. Several heads remain only until the next `jj` command
    /// merges them, so the stack is briefly missing the changes of the other heads.
    pub(crate) async fn current_operation(&self) -> Result<Operation, LoadError> {
        let loader = &self.0.loader;
        let op_store = loader.op_store();

        let ids = loader.op_heads_store().get_op_heads().await?;
        let operations = futures::future::try_join_all(ids.into_iter().map(async |id| {
            let data = op_store.read_operation(&id).await?;

            Ok::<_, OpStoreError>(Operation::new(op_store.clone(), id, data))
        }))
        .await?;

        // A `jj` process that writes an operation adds the new head before it removes the old one, so a head can be
        // an ancestor of another for a moment.
        let mut heads = dag_walk_async::heads(
            operations,
            |operation| operation.id().clone(),
            async |operation| operation.parents().await,
        )
        .await?
        .into_iter()
        .collect_vec();
        // Two heads may end in the same millisecond, and the IDs order them the same way every time.
        heads.sort_unstable_by_key(|operation| (operation.metadata().time.end.timestamp, operation.id().clone()));

        if heads.len() > 1
            && let Some(checkout) = self.checkout_operation()
        {
            for head in heads.iter().rev() {
                if descends_from(head, &checkout).await? {
                    return Ok(head.clone());
                }
            }
        }

        Ok(heads.pop().expect("the operation heads store always has a head"))
    }

    /// Loads the repository at `operation`.
    pub(crate) async fn load_at(&self, operation: &Operation) -> Result<Arc<ReadonlyRepo>, LoadError> {
        Ok(self.0.loader.load_at(operation).await?)
    }

    /// Returns the operation that jj last updated the working copy at, as `.jj/working_copy/checkout` records it, or
    /// `None` if the file can't be read.
    fn checkout_operation(&self) -> Option<OperationId> {
        let working_copy = LocalWorkingCopy::load(
            self.store().clone(),
            self.0.root.clone(),
            self.0.state_path.clone(),
            self.0.loader.settings(),
        )
        .ok()?;

        Some(working_copy.operation_id().clone())
    }
}

// The workspace's environment and settings aren't `Debug`.
impl fmt::Debug for Workspace {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Workspace")
            .field("root", &self.0.root)
            .field("name", &self.0.name)
            .finish_non_exhaustive()
    }
}

/// An error that prevented opening a workspace.
#[derive(Debug, thiserror::Error)]
pub enum OpenError {
    #[error("Failed to resolve the path {path}")]
    Canonicalize {
        path: PathBuf,

        #[source]
        source: io::Error,
    },

    #[error("Failed to load the workspace")]
    Workspace(#[from] WorkspaceLoadError),

    #[error("The repository isn't stored in Git")]
    NotGit,

    #[error("Failed to read the config")]
    Config(#[from] ConfigError),

    #[error("Invalid value in the config")]
    InvalidConfig(#[from] ConfigGetError),

    #[error("Failed to read the aliases from the config")]
    Aliases(#[source] Arc<dyn std::error::Error + Send + Sync>),

    #[error("Failed to set up the workspace's revsets")]
    Environment(#[from] WorkspaceEnvironmentError),

    #[error("Invalid `snapshot.auto-track`")]
    AutoTrack(#[source] FilesetParseError),

    #[error("Failed to read Git's ignore files")]
    GitIgnore(#[from] GitIgnoreError),
}

/// An error that prevented loading the stack.
#[derive(Debug, thiserror::Error)]
pub enum LoadError {
    /// The workspace's config changed, and opening the workspace again with it failed.
    #[error("Failed to open the workspace again after its config changed")]
    Open(#[from] OpenError),

    #[error("Failed to read the operation heads")]
    OpHeads(#[from] OpHeadsStoreError),

    #[error("Failed to read an operation")]
    OpStore(#[from] OpStoreError),

    #[error("Failed to load the repository")]
    Repo(#[from] RepoLoaderError),

    #[error(transparent)]
    Range(RangeError),

    /// An error in the evaluation of the range as a whole, which can't be blamed on one of its two revsets.
    #[error(transparent)]
    Revset(#[from] RevsetError),

    #[error("Failed to read from the repository")]
    Backend(#[from] BackendError),
}

/// The settings that a snapshot of the working copy needs, which `jj` reads from the config.
pub(crate) struct SnapshotSettings {
    pub(crate) tree_state: TreeStateSettings,
    pub(crate) config: SnapshotConfig,
}

impl SnapshotSettings {
    /// Reads the settings of the workspace, and returns them with the stamps of Git's ignore files that they come
    /// from.
    fn new(
        env: &WorkspaceEnvironment,
        loader: &RepoLoader,
        state_path: &Path,
        config: &Config,
    ) -> Result<(Self, FileStamps), OpenError> {
        let settings = env.settings();

        let mut tree_state = TreeStateSettings::try_from_user_settings(settings)?;

        // `TreeState::load` checks whether the file system supports the executable bit by creating a temporary file
        // in `.jj/working_copy`, and jujuba must not write there on every snapshot. So this checks once, as
        // `TreeState::load` does, and passes on the result.
        if let ExecChangeSetting::Auto = tree_state.exec_change_setting {
            tree_state.exec_change_setting = match file_util::check_executable_bit_support(state_path) {
                Ok(false) => ExecChangeSetting::Ignore,
                Ok(true) | Err(_) => ExecChangeSetting::Respect,
            };
        }

        let pattern = settings.get_string("snapshot.auto-track")?;
        let auto_tracking_matcher = fileset::parse(
            &mut FilesetDiagnostics::new(),
            &pattern,
            &env.fileset_parse_context_for_config(),
        )
        .map_err(OpenError::AutoTrack)?
        .to_matcher();

        // 0 means no limit.
        let HumanByteSize(max_new_file_size) =
            settings.get_value_with("snapshot.max-new-file-size", TryInto::try_into)?;
        let max_new_file_size = if max_new_file_size == 0 {
            u64::MAX
        } else {
            max_new_file_size
        };

        let (base_ignores, ignore_files) = base_ignores(loader, env.workspace_root(), config)?;

        let config = SnapshotConfig {
            auto_tracking_matcher,
            base_ignores,
            max_new_file_size,
            // jujuba doesn't import Git's refs, which a snapshot by `jj` in a colocated workspace does.
            git_import_options: None,
        };

        Ok((Self { tree_state, config }, ignore_files))
    }
}

/// Returns the loader of the workspace that contains `path`, which may be its root or any directory inside it.
pub(crate) fn workspace_loader(path: &Path) -> Result<Box<dyn WorkspaceLoader>, OpenError> {
    let path = path.canonicalize().map_err(|source| OpenError::Canonicalize {
        path: path.to_owned(),
        source,
    })?;

    Ok(DefaultWorkspaceLoaderFactory.create(find_workspace_dir(&path))?)
}

/// Runs the future that `work` returns to completion on a thread for blocking work, and returns its output, so that no
/// future of jujuba blocks the thread that polls it.
///
/// jj-lib's futures never suspend: its Git backend reads and inflates objects inside its async functions, and its
/// snapshot of the working copy waits for rayon. So they block the thread that runs them, which must not be a thread
/// of the app's runtime. Some of them also aren't `Send`, because jj-lib declares the traits behind them with
/// `#[async_trait(?Send)]`.
pub(crate) async fn on_blocking_thread<T, F>(work: impl FnOnce() -> F + Send + 'static) -> T
where
    T: Send + 'static,
    F: Future<Output = T>,
{
    match tokio::task::spawn_blocking(move || block_on(work())).await {
        Ok(value) => value,
        Err(error) => match error.try_into_panic() {
            Ok(panic) => std::panic::resume_unwind(panic),
            Err(error) => panic!("the runtime shut down while jujuba read the repository: {error}"),
        },
    }
}

struct WorkspaceData {
    root: PathBuf,
    repo_path: PathBuf,

    /// The directory of jj's state of the working copy, `.jj/working_copy`.
    state_path: PathBuf,

    name: WorkspaceNameBuf,

    /// The configuration that the workspace was opened with. jj's `ConfigEnv` caches the paths that it finds in a
    /// `RefCell`, so the mutex makes the workspace `Sync`.
    config: Mutex<Config>,

    loader: RepoLoader,
    env: WorkspaceEnvironment,
    conflict_options: ConflictMaterializeOptions,
    snapshot_settings: SnapshotSettings,

    /// The stamps of the files that the settings come from, which tell when the workspace must be opened again.
    stamps: FileStamps,

    /// The copies and renames that jj recorded between the commits of the last [`Stack::diff`](crate::Stack::diff),
    /// which the next diff of the same commits reuses.
    copies: Mutex<Option<CachedCopies>>,

    /// The predecessors of commits that the lookups of rewritten changes and of folded files read from the operations.
    predecessors: Mutex<Predecessors>,
}

/// The copies and renames that jj recorded from each of the commits `roots` to each of the commits `heads`, which never
/// change for the same commits.
struct CachedCopies {
    roots: Vec<backend::CommitId>,
    heads: Vec<backend::CommitId>,
    records: Arc<[CopyRecord]>,
}

/// Returns the ignore patterns that apply to the whole workspace, as `jj` reads them: Git's excludes file and the Git
/// repository's `info/exclude`. Returns them with the stamps of these files.
fn base_ignores(
    loader: &RepoLoader,
    workspace_root: &Path,
    config: &Config,
) -> Result<(Arc<GitIgnoreFile>, FileStamps), GitIgnoreError> {
    let mut ignores = GitIgnoreFile::empty();

    let backend = git::get_git_backend(loader.store()).expect("`Workspace::open` only opens Git repositories");

    let git_repo = backend.git_repo();

    let excludes_file = match git_repo.config_snapshot().string("core.excludesFile") {
        // Git reads a relative path in `core.excludesFile` relative to the working tree.
        Some(value) => str::from_utf8(&value)
            .ok()
            .map(|value| workspace_root.join(file_util::expand_home_path(value, config.home_dir()))),

        // Git's default is `$XDG_CONFIG_HOME/git/ignore`, and `$XDG_CONFIG_HOME` defaults to `~/.config` on every
        // platform.
        None => match std::env::var_os("XDG_CONFIG_HOME") {
            Some(dir) if !dir.is_empty() => Some(PathBuf::from(dir).join("git").join("ignore")),
            _ => std::env::home_dir().map(|home| home.join(".config").join("git").join("ignore")),
        },
    };

    let info_exclude = backend.git_repo_path().join("info").join("exclude");

    if let Some(path) = &excludes_file {
        ignores = ignores.chain_with_file(JjRepoPath::root(), path.clone())?;
    }

    ignores = ignores.chain_with_file(JjRepoPath::root(), info_exclude.clone())?;

    Ok((ignores, FileStamps::of(excludes_file.into_iter().chain([info_exclude]))))
}

/// Returns whether `operation` is `ancestor` or one of its descendants.
async fn descends_from(operation: &Operation, ancestor: &OperationId) -> Result<bool, OpStoreError> {
    let ancestor_start = operation
        .op_store()
        .read_operation(ancestor)
        .await?
        .metadata
        .time
        .start
        .timestamp;

    // An operation ends after its ancestors, so the walk can stop at the first operation that ended before `ancestor`
    // started.
    op_walk::walk_ancestors(std::slice::from_ref(operation))
        .try_take_while(|candidate| std::future::ready(Ok(candidate.metadata().time.end.timestamp >= ancestor_start)))
        .try_any(|candidate| std::future::ready(candidate.id() == ancestor))
        .await
}
