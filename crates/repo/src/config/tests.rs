use std::fs;

use jj_lib::secure_config::SecureConfig;
use jujuba_repo_fixture::TestRepo;
use rand::SeedableRng as _;
use rand_chacha::ChaCha20Rng;
use rstest::rstest;
use tempfile::TempDir;

use crate::{Config, ConfigId};

#[rstest]
#[case::existing(Some("0123456789abcdef0123"))]
#[case::missing(None)]
#[tokio::test]
async fn a_repository_has_the_config_id_that_jj_finds(#[case] existing: Option<&str>) {
    let repo = TestRepo::init();
    let repo_path = repo
        .root()
        .canonicalize()
        .expect("the workspace exists")
        .join(".jj")
        .join("repo");

    if let Some(id) = existing {
        fs::write(repo_path.join("config-id"), id).expect("the config ID can be written");
    }

    let repo_configs = TempDir::new().expect("the temporary directory can be created");
    let config = Config::from_environment()
        .with_user_config([])
        .with_repo_configs_dir(repo_configs.path().to_owned());

    let id = ConfigId::find_or_create(repo.root(), config)
        .await
        .expect("the config ID can be created")
        .to_string();

    if let Some(existing) = existing {
        assert_eq!(id, existing);
    }

    // `jj` finds the repository's config through `maybe_load_config`, which creates nothing for an ID whose directory
    // exists, and warns when it creates something.
    let loaded = SecureConfig::new_repo(repo_path)
        .maybe_load_config(&mut ChaCha20Rng::seed_from_u64(0), repo_configs.path())
        .expect("jj finds the repository's config");
    assert_eq!(
        loaded.config_file,
        Some(repo_configs.path().join(&id).join("config.toml"))
    );
    assert_eq!(loaded.warnings, Vec::<String>::new());
}
