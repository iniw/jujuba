//! The task that owns the store: it opens the database, reads the review from it and queues the app's changes to it.
//! It closes the store, which applies the queued writes, once the runtime that sends it commands is gone, which
//! happens on every exit path, including a panic of the UI.

use std::path::PathBuf;

use jujuba_model::ChangeId;
use jujuba_store::Store;
use tokio::{sync::mpsc, task::JoinHandle};

use crate::{
    app::{ChangesReview, Event, StoredReview},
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
                StoreCommand::Open(database) => match Store::open(&database, BUSY_TIMEOUT_MS).await {
                    Ok(opened) => {
                        let review = async {
                            Ok(StoredReview {
                                comments: opened.comments().await?,
                                marked: opened.marked_changes().await?.collect(),
                                combined_marks: opened.combined_marks().await?,
                            })
                        }
                        .await;
                        // A store whose review failed to load saves nothing, as one that failed to open: the app
                        // doesn't know what it holds, so a write such as an unmark could delete a mark that the
                        // user made in an earlier run.
                        if review.is_ok() {
                            store = Some(opened);
                        } else {
                            opened.close().await;
                        }
                        job.send(Event::ReviewLoaded(Box::new(review)));
                    }
                    Err(error) => job.send(Event::ReviewLoaded(Box::new(Err(error)))),
                },

                StoreCommand::LoadChanges(changes) => {
                    // Without a store, which failed to open or to load the review, the review only lives in memory, and
                    // the app already showed why.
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
                    // As for the marks, a store that failed to open saves nothing.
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
    /// Open the database at this path, and read the comments and the changes with marks.
    Open(PathBuf),

    /// Read the marks of these changes.
    LoadChanges(Vec<ChangeId>),

    Write(jujuba_store::Write),
}
