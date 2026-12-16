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

/// Reviews what AI agents write in a jj repository.
///
/// Without `--base`, `--head` and `--branch`, jujuba reviews `trunk()..heads(@::)`.
#[derive(Parser)]
#[command(name = "jjb", version)]
struct Cli {
    /// A directory inside the workspace to review.
    #[arg(default_value = ".")]
    path: PathBuf,

    /// The revset that the range under review starts after, as in `base..head`. When only `--head` is set, the base is
    /// `trunk()`.
    #[arg(long, value_name = "REVSET")]
    base: Option<String>,

    /// The revset that the range under review ends at. When only `--base` is set, the head is `heads(@::)`, the tips
    /// of the working-copy commit's branch.
    #[arg(long, value_name = "REVSET")]
    head: Option<String>,

    /// The local bookmark whose branch to review, as its pull request shows it: from the bookmark down to, and without,
    /// the nearest ancestors that carry a bookmark or are in `trunk()`.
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
