//! The task that owns the store: it opens the database, reads the review from it and queues the app's changes to it.
//! It closes the store, which applies the queued writes, once the runtime that sends it commands is gone, which
//! happens on every exit path, including a panic of the UI.

use std::path::PathBuf;

use model::ChangeId;
use store::Store;
use tokio::{sync::mpsc, task::JoinHandle};

use crate::{
    app::{ChangesReview, Event, SEARCH_HISTORY_KEY, StoredReview, view_state_key},
    runtime::Job,
};

/// Starts the task that owns the store, and returns the sender of its commands and its handle.
pub(super) fn spawn() -> (mpsc::UnboundedSender<(StoreCommand, Job)>, JoinHandle<()>) {
    /// How many milliseconds a query waits for another instance of the app to release the database.
    const BUSY_TIMEOUT_MS: u16 = 5000;

    let (commands, mut received) = mpsc::unbounded_channel::<(StoreCommand, Job)>();
    let task = tokio::spawn(async move {
        let mut store = None;
        while let Some((command, job)) = received.recv().await {
            match command {
                StoreCommand::Open { database, workspace } => match Store::open(&database, BUSY_TIMEOUT_MS).await {
                    Ok(opened) => {
                        let review = async {
                            Ok(StoredReview {
                                comments: opened.comments().await?,
                                marked: opened.marked_changes().await?,
                                search_history: opened.ui_state(SEARCH_HISTORY_KEY).await?,
                                view_state: opened.ui_state(&view_state_key(&workspace)).await?,
                            })
                        }
                        .await;
                        store = Some(opened);
                        job.send(Event::ReviewLoaded(Box::new(review)));
                    }
                    Err(error) => job.send(Event::ReviewLoaded(Box::new(Err(error)))),
                },

                StoreCommand::ReadViewState(workspace) => {
                    // A store that failed to open has no view state, and the app already showed why.
                    let view_state = match &store {
                        Some(store) => store.ui_state(&view_state_key(&workspace)).await,
                        None => Ok(None),
                    };
                    job.send(Event::ViewStateRead(Box::new(view_state)));
                }

                StoreCommand::LoadChanges(changes) => {
                    // Without a store, which failed to open, the review only lives in memory, and the app already
                    // showed why.
                    let Some(store) = &store else { continue };
                    let review = async move {
                        Ok(ChangesReview {
                            marks: store.marks(&changes).await?,
                            changes,
                        })
                    }
                    .await;
                    job.send(Event::ChangesLoaded(Box::new(review)));
                }

                StoreCommand::Write(write) => {
                    // As for reads, a store that failed to open saves nothing.
                    let Some(store) = &store else { continue };
                    let pending = store.write(write);
                    // The write counts as running until the store applied it, so that a test that waits until the app
                    // is idle sees it in the database.
                    tokio::spawn(async move {
                        if let Err(error) = pending.await {
                            job.send(Event::StoreFailed(error));
                        }
                    });
                }
            }
        }

        if let Some(store) = store {
            store.close().await;
        }
    });

    (commands, task)
}

/// What the app asks of the store.
pub(super) enum StoreCommand {
    /// Open the database at `database`, and read the comments, the changes with marks, the search history and the view
    /// state of `workspace`.
    Open {
        database: PathBuf,
        workspace: String,
    },

    /// Read the view state of this workspace.
    ReadViewState(String),

    /// Read the marks of these changes.
    LoadChanges(Vec<ChangeId>),

    Write(store::Write),
}
