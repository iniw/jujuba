//! Loads the stack of a range in a workspace, lists the evolution of its newest commit, then watches the workspace
//! for a number of seconds, applies each notification, and prints each new stack. It checks the crate against a real
//! repository while `jj` and an editor work in it.

use std::{path::PathBuf, time::Duration};

use clap::Parser;
use itertools::Itertools as _;
use jujuba_repo::{ChangedPaths, Config, Notification, Parent, Range, Revset, Stack, WorkingCopyFiles, Workspace};
use tokio::time::{Instant, timeout_at};

#[derive(Parser)]
struct Args {
    /// The workspace, or a directory inside it.
    workspace: PathBuf,

    /// How long to watch the workspace, in seconds.
    #[arg(long, default_value_t = 30)]
    seconds: u64,

    /// The base of the range.
    #[arg(long, default_value = "trunk()")]
    base: String,

    /// The head of the range.
    #[arg(long, default_value = "@")]
    head: String,
}

#[tokio::main]
async fn main() {
    let args = Args::parse();
    let range = Range {
        base: Revset::from(args.base),
        head: Revset::from(args.head),
    };

    let workspace = Workspace::open(&args.workspace, Config::from_environment())
        .await
        .expect("the workspace opens");
    println!("opened {}", workspace.root().display());

    // The watcher starts before the load, so that it reports every change after the load.
    let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
    let _watcher = workspace
        .watch(move |notification| {
            let _ = sender.send(notification);
        })
        .expect("the watcher starts");

    let mut live = workspace.open_live(range).await.expect("the stack loads");
    println!("loaded");
    print_stack(live.stack());

    let first_snapshot = Notification {
        repository_changed: false,
        paths: ChangedPaths::Unknown,
    };

    if let Some(stack) = live.apply(first_snapshot).await.expect("the first snapshot succeeds") {
        println!("took the first snapshot");
        print_stack(&stack);
    }

    if !live.stack().commits().is_empty() {
        let stack = live.stack();
        let evolution = stack.evolution(0, 100).await.expect("the evolution can be walked");
        println!("listed {} evolution entries of the newest commit", evolution.len());

        for entry in &evolution {
            let interdiff = stack.interdiff(entry).await.expect("the interdiff can be computed");
            println!(
                "  {} {:?} ({} files)",
                &entry.commit_id.as_ref()[..12],
                entry.origin,
                interdiff.files.len()
            );
        }
    }

    let deadline = Instant::now() + Duration::from_secs(args.seconds);

    while let Ok(Some(notification)) = timeout_at(deadline, receiver.recv()).await {
        let notification = notification.expect("the watcher works");
        let description = format!("{notification:?}");

        match live.apply(notification).await {
            Ok(Some(stack)) => {
                println!("applied {description}");
                print_stack(&stack);
            }

            Ok(None) => println!("applied {description}, unchanged"),
            Err(error) => println!("failed to apply {description}: {error:?}"),
        }
    }
}

fn print_stack(stack: &Stack) {
    let short = |change_id: &jujuba_model::ChangeId| change_id.as_ref()[..8].to_owned();

    for (index, commit) in stack.commits().iter().enumerate() {
        let parents = commit
            .parents
            .iter()
            .map(|parent| match *parent {
                Parent::Stack(index) => short(&stack.commits()[index].metadata.change_id),
                Parent::Base(index) => format!("base {}", short(&stack.base()[index].change_id)),
                Parent::Elided => "~".to_owned(),
            })
            .join(", ");
        let description = commit.metadata.description.lines().next().unwrap_or("");

        println!(
            "  {index:>3} {} {description} ({} files) -> {}",
            short(&commit.metadata.change_id),
            commit.files.len(),
            parents
        );
    }

    for base in stack.base() {
        println!(
            "  base {} {}",
            short(&base.change_id),
            base.description.lines().next().unwrap_or("")
        );
    }

    match stack.working_copy() {
        Some(working_copy) => {
            let files = match &working_copy.files {
                WorkingCopyFiles::Snapshot { taken_at } => format!("snapshot taken at {taken_at}"),
                WorkingCopyFiles::Pending => "pending".to_owned(),
                WorkingCopyFiles::Stale => "stale".to_owned(),
                WorkingCopyFiles::Failed { error } => format!("failed: {error:?}"),
            };

            println!("  working copy at {}: {files}", working_copy.index);
        }

        None => println!("  working copy outside the stack"),
    }
}
