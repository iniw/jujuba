use std::{env, path::PathBuf, process::ExitCode};

use clap::Parser;
use etcetera::BaseStrategy as _;
use jujuba_core::{Clock, ErrorChain, Options, ReviewRange, SizeLimits};

mod clipboard;
mod editor;
mod host;
mod signals;
mod terminal;

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();

    match run(cli).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("jjb: {}", ErrorChain(&error));

            ExitCode::FAILURE
        }
    }
}

async fn run(cli: Cli) -> Result<(), Error> {
    let directories = etcetera::choose_base_strategy()?;
    let options = Options {
        path: cli.path,
        review_range: match cli.branch {
            Some(name) => ReviewRange::Branch(name),
            None => ReviewRange::Range {
                base: cli.base.map(Into::into),
                head: cli.head.map(Into::into),
            },
        },
        jj_config: jujuba_repo::Config::from_environment(),
        limits: SizeLimits::default(),
        truecolor: env::var("COLORTERM").is_ok_and(|value| matches!(value.as_str(), "truecolor" | "24bit")),
        state_dir: directories.state_dir().unwrap_or_else(|| directories.data_dir()),
        clock: Clock::System,
    };

    host::run(options).await?;

    Ok(())
}

/// Terminal app for reviewing AI agent work in a jj repository.
#[derive(Parser)]
#[command(name = "jjb", version)]
struct Cli {
    /// Path to a jj workspace.
    #[arg(default_value = ".")]
    path: PathBuf,

    /// Exclusive start of the review range (default: `trunk()`).
    #[arg(long, value_name = "REVSET")]
    base: Option<String>,

    /// Inclusive end of the review range (default: `heads(@::)`).
    #[arg(long, value_name = "REVSET")]
    head: Option<String>,

    /// Local bookmark to review instead of `--base`/`--head`.
    ///
    /// The branch starts after the nearest ancestor bookmarks or `trunk()`.
    #[arg(long, value_name = "NAME", conflicts_with_all = ["base", "head"])]
    branch: Option<String>,
}

#[derive(Debug, thiserror::Error)]
enum Error {
    #[error("Failed to find the home directory, under which the review is saved")]
    StateDir(#[from] etcetera::HomeDirError),

    #[error(transparent)]
    Host(#[from] host::Error),
}
