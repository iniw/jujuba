use std::{
    env, fs, io,
    path::{Path, PathBuf},
    time::SystemTime,
};

use jj_cli::config::{ConfigEnv, config_from_environment, default_config_layers, default_config_migrations};
use jj_lib::{
    config::{ConfigGetError, ConfigLoadError, ConfigMigrateError, ConfigSource},
    secure_config::{SecureConfig, SecureConfigError},
    settings::UserSettings,
};
use rand::SeedableRng as _;
use rand_chacha::ChaCha20Rng;

use crate::workspace::{OpenError, on_blocking_thread, workspace_loader};

#[cfg(test)]
mod tests;

/// Where jujuba reads jj's configuration from: the same layers as `jj`, which are jj's defaults, the system config,
/// the user's config, the repository's config and the workspace's config, with the environment variables that jj
/// reads in between.
#[derive(Clone, Debug)]
pub struct Config {
    env: ConfigEnv,

    /// The files and directories of the user's config, in the order that they are loaded. Those that don't exist are
    /// skipped, but their modification times are recorded like the others', so that creating one counts as a change.
    user_config: Vec<PathBuf>,

    /// The directory that holds one directory per config ID of a repository, `~/.config/jj/repos`, if jj's config
    /// directory is known.
    repo_configs_dir: Option<PathBuf>,

    /// The seed of the random numbers that create config IDs, from `$JJ_RANDOMNESS_SEED`.
    randomness_seed: Option<u64>,
}

impl Config {
    /// The configuration that `jj` would read in this process's environment, for example from `$JJ_CONFIG` or
    /// `~/.config/jj/config.toml`.
    pub fn from_environment() -> Self {
        let env = ConfigEnv::from_environment();

        Self {
            user_config: env.user_config_paths().map(Path::to_owned).collect(),
            repo_configs_dir: env.repo_configs_root_dir(),
            randomness_seed: env::var("JJ_RANDOMNESS_SEED").ok().and_then(|seed| seed.parse().ok()),
            env,
        }
    }

    /// Replaces the user's config with the config files (or directories of config files) at `paths`, as `$JJ_CONFIG`
    /// does for `jj`.
    #[must_use]
    pub fn with_user_config(mut self, paths: impl IntoIterator<Item = PathBuf>) -> Self {
        self.user_config = paths.into_iter().collect();

        self
    }

    /// Replaces the directory that holds the configs of the repositories, `~/.config/jj/repos`, with `dir`.
    #[must_use]
    pub fn with_repo_configs_dir(mut self, dir: PathBuf) -> Self {
        self.repo_configs_dir = Some(dir);

        self
    }

    /// The user's home directory, which jj expands `~` in paths to.
    pub(crate) fn home_dir(&self) -> Option<&Path> {
        self.env.home_dir()
    }

    /// Loads the settings of the workspace at `workspace_root`, whose repository is at `repo_path`. Returns them with
    /// the stamps of the files that they come from.
    pub(crate) fn settings(
        &self,
        repo_path: &Path,
        workspace_root: &Path,
    ) -> Result<(UserSettings, FileStamps), ConfigError> {
        let mut raw_config = config_from_environment(default_config_layers());
        let mut files = Vec::new();

        self.env.reload_system_config(&mut raw_config)?;
        files.extend(self.env.existing_system_config_paths().map(Path::to_owned));

        for path in &self.user_config {
            files.push(path.clone());

            if path.is_dir() {
                raw_config.as_mut().load_dir(ConfigSource::User, path)?;
                // A change to a file in the directory doesn't change the directory's time.
                files.extend(
                    fs::read_dir(path)
                        .into_iter()
                        .flatten()
                        .flatten()
                        .map(|entry| entry.path()),
                );
            } else if path.is_file() {
                raw_config.as_mut().load_file(ConfigSource::User, path)?;
            }
        }

        let repo_config = self.repo_configs_dir.clone().map(|root| ConfigFileLocation {
            root,
            dir: repo_path.to_owned(),
            id_file: "config-id",
            legacy_file: "config.toml",
        });
        let workspace_config = self.env.workspace_configs_root_dir().map(|root| ConfigFileLocation {
            root,
            dir: workspace_root.join(".jj"),
            id_file: "workspace-config-id",
            legacy_file: "workspace-config.toml",
        });

        for (source, location) in [
            (ConfigSource::Repo, repo_config),
            (ConfigSource::Workspace, workspace_config),
        ] {
            let Some(location) = location else {
                continue;
            };

            files.push(location.dir.join(location.id_file));
            files.push(location.dir.join(location.legacy_file));

            let path = location.path()?;

            if path.is_file() {
                raw_config.as_mut().load_file(source, &path)?;
            }

            files.push(path);
        }

        // jj resolves the conditional parts of the config, such as `--when.repositories`, against the paths of the
        // repository and the workspace.
        let mut env = self.env.clone();
        env.reset_repo_path(repo_path);
        env.reset_workspace_path(workspace_root);

        let mut config = env.resolve_config(&raw_config).map_err(ConfigError::Resolve)?;
        jj_lib::config::migrate(&mut config, &default_config_migrations())?;

        let settings = UserSettings::from_config_and_home_dir(config, self.env.home_dir().map(Path::to_owned))
            .map_err(ConfigError::Settings)?;

        Ok((settings, FileStamps::of(files)))
    }
}

/// The ID that jj keeps for a repository in `.jj/repo/config-id`, which names the directory of the repository's config
/// in jj's config directory, such as `~/.config/jj/repos/<id>`. All workspaces of a repository share it.
#[derive(Clone, Debug, PartialEq, Eq, derive_more::Display)]
pub struct ConfigId(String);

impl ConfigId {
    /// Returns the config ID of the repository of the workspace that contains `path`, and creates it if the repository
    /// has none yet, as `jj` does when it first needs the repository's config: it writes the ID to
    /// `.jj/repo/config-id`, and creates the ID's directory in jj's config directory, with the metadata that jj keeps
    /// there. Like `jj`, it also moves the config file of an older jj there, and gives a copied repository its own ID.
    ///
    /// Call it before [`Workspace::open`](crate::Workspace::open): the workspace's settings come from the file that
    /// the ID names, so a workspace that opened before the ID existed opens again at its next update, and loads its
    /// stack anew.
    pub async fn find_or_create(path: &Path, config: Config) -> Result<Self, OpenError> {
        let path = path.to_owned();

        on_blocking_thread(move || async move {
            let loader = workspace_loader(&path)?;
            let repo_configs_dir = config.repo_configs_dir.as_deref().ok_or(ConfigError::NoConfigDir)?;
            // jj-cli seeds the random numbers in the same way, in `ConfigEnv::from_environment`.
            let mut rng = config
                .randomness_seed
                .map_or_else(rand::make_rng, ChaCha20Rng::seed_from_u64);

            // This is the one place where jujuba writes to jj's state, which it otherwise only reads. jj creates the
            // ID too when a command first needs the repository's config, such as `jj config edit --repo`, so the ID
            // is the one that `jj` finds afterwards.
            let loaded = SecureConfig::new_repo(loader.repo_path().to_owned())
                .load_config(&mut rng, repo_configs_dir)
                .map_err(ConfigError::CreateConfigId)?;
            // The repository's config file is in the directory that its ID names.
            let id = loaded
                .config_file
                .as_deref()
                .and_then(Path::parent)
                .and_then(Path::file_name)
                .and_then(|id| id.to_str())
                .expect("`load_config` returns a config file in the directory of a hex ID");

            Ok(Self(id.to_owned()))
        })
        .await
    }
}

/// An error that prevented reading jj's configuration.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("Failed to load a config file")]
    Load(#[from] ConfigLoadError),

    #[error("Failed to read the config ID file {path}")]
    ReadConfigId {
        path: PathBuf,

        #[source]
        source: io::Error,
    },

    #[error("The config ID in {path} is not a hex string")]
    InvalidConfigId { path: PathBuf },

    #[error("jj's config directory is unknown")]
    NoConfigDir,

    #[error("Failed to find or create the repository's config ID")]
    CreateConfigId(#[source] SecureConfigError),

    #[error("Failed to resolve the conditional config")]
    Resolve(#[source] ConfigGetError),

    #[error("Failed to migrate the config")]
    Migrate(#[from] ConfigMigrateError),

    #[error("Invalid settings")]
    Settings(#[source] ConfigGetError),
}

/// The modification times of the files that a workspace's settings come from, so that a change to one of them can be
/// noticed. A file that doesn't exist has no time, so creating it counts as a change too.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct FileStamps(Vec<(PathBuf, Option<SystemTime>)>);

impl FileStamps {
    pub(crate) fn of(paths: impl IntoIterator<Item = PathBuf>) -> Self {
        Self(
            paths
                .into_iter()
                .map(|path| {
                    let stamp = modified(&path);

                    (path, stamp)
                })
                .collect(),
        )
    }

    /// Adds the stamps of `other`.
    pub(crate) fn extend(&mut self, other: Self) {
        self.0.extend(other.0);
    }

    /// Returns whether a file changed, appeared or disappeared since the stamps were taken.
    pub(crate) fn changed(&self) -> bool {
        self.0.iter().any(|(path, stamp)| modified(path) != *stamp)
    }
}

/// Where the config file of a repository or of a workspace is. jj keeps it in the user's config directory, in a
/// directory named after an ID that a file in the repository holds.
///
/// `jj` finds the file through `jj_lib::secure_config::SecureConfig`, but that may write to the repository: it
/// migrates a config file of an older jj to the new location, and gives a copied repository its own ID. Reading the
/// settings must not write to the repository, so it reads the file that the ID names, or else the config file of an
/// older jj, which `jj` would move to that file unchanged.
struct ConfigFileLocation {
    /// The directory of the user's config that holds one directory per config ID.
    root: PathBuf,

    /// The directory that holds the ID file, `.jj/repo` for a repository and `.jj` for a workspace.
    dir: PathBuf,

    /// The name of the file in `dir` that holds the config ID.
    id_file: &'static str,

    /// The name of the config file in `dir` that jj used before it moved the file out of the repository.
    legacy_file: &'static str,
}

impl ConfigFileLocation {
    /// Returns the path of the config file, which may not exist.
    fn path(&self) -> Result<PathBuf, ConfigError> {
        let id_path = self.dir.join(self.id_file);

        match fs::read_to_string(&id_path) {
            Ok(id) if !id.is_empty() && id.chars().all(|c| c.is_ascii_hexdigit()) => {
                Ok(self.root.join(id).join("config.toml"))
            }
            Ok(_) => Err(ConfigError::InvalidConfigId { path: id_path }),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(self.dir.join(self.legacy_file)),
            Err(source) => Err(ConfigError::ReadConfigId { path: id_path, source }),
        }
    }
}

fn modified(path: &Path) -> Option<SystemTime> {
    path.metadata().and_then(|metadata| metadata.modified()).ok()
}
