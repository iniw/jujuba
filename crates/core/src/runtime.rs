//! Performs the app's [`Effect`]s off the UI thread, and sends their results back as [`Event`]s.
//!
//! Keeping [`crate::app::App::update`] synchronous and constant-time depends on moving all I/O and CPU-heavy work out
//! of the event loop. [`Runtime`] owns the background tasks and worker pools that do that work:
//!
//! - The `jj` actor reads stacks, file contents, evolution and copy tracking through [`jujuba_repo`].
//! - The `store` task serialises SQLite writes through [`jujuba_store`] without blocking the UI.
//! - The `diffs` worker computes line diffs, word diffs and hunk traces on rayon threads.
//! - The `syntax` worker parses syntax trees, computes semantic diffs and highlights visible row chunks.
//! - The `query` worker runs fuzzy and regex search over commit descriptions, file paths and diff lines.
//!
//! Results return through a wakeable outbox as [`Event`]s. Each request carries a generation or revision key so that
//! stale results arriving after a newer stack or selection change can be discarded cheaply in
//! [`App::update`](crate::app::App::update).

use std::{
    any::Any,
    collections::HashMap,
    ops::RangeInclusive,
    panic::{self, AssertUnwindSafe},
    path::PathBuf,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
    time::Instant,
};

use futures::future;
use itertools::Itertools as _;
use jujuba_model::RepoPath;
use jujuba_review::{CarriedFile, CoveredGroup, CoveredTarget};
use tokio::{
    sync::{Notify, mpsc},
    task::{JoinHandle, JoinSet},
};

use crate::{
    HostRequest,
    app::{
        CombinedEntryKind, CoverageItem, CoverageRequest, Effect, Event, EvolutionRequest, FilesRequest, FilesSource,
        FoldRequest, FoldsRequest, FoundCoverage, FoundFold, ListedCombined, ListedFiles, ListedInterdiff,
        MAX_BRANCHES, MAX_EVOLUTION_ENTRIES, MAX_PICKER_COMMITS, MovedFilesRequest, Now, ResolveRequest,
        RewritesRequest, TraceRequest, trace_combined_files,
    },
    commits::{CombinedMarkKey, DiffKey},
    content::SizeLimits,
    runtime::{diffs::Diffs, store::StoreCommand},
};

mod diffs;
mod jj;
pub mod query;
mod store;
mod syntax;

/// Performs effects: the work on the repository and on the store on tasks of their own, and the work that needs the
/// CPU on rayon's threads. The UI thread never waits for any of it.
pub(crate) struct Runtime {
    outbox: Outbox,
    events: mpsc::UnboundedReceiver<Event>,

    /// The tasks that work on the repository, diff files and list the files of combined diffs, which end when the
    /// runtime is dropped.
    tasks: JoinSet<()>,

    jj: mpsc::UnboundedSender<(jj::Command, Job)>,
    store: mpsc::UnboundedSender<(StoreCommand, Job)>,

    /// The requests to list the files of the combined diffs of several commits, which one task lists one at a time, in
    /// order. Each key that extends the selection asks for a listing, which takes a second on a large stack, so the
    /// task skips a request that the app no longer waits for. The job of a skipped request ends without a result.
    combined_listings: mpsc::UnboundedSender<(FilesRequest, Job)>,

    diffs: Diffs,

    /// The sizes above which the work on a file or a description drops what it costs most.
    limits: SizeLimits,
    parser: syntax::Parser,

    /// The timers that the app asked for, which send [`Event::Wake`] when they fire.
    timers: Vec<Timer>,

    /// The time of a virtual clock, or `None` on the system's clock.
    virtual_now: Option<Now>,
}

impl Runtime {
    /// Returns a runtime that opens the workspace at `path` with jj's `config`, and diffs within `limits`. It must be
    /// created inside a Tokio runtime, on which it spawns its tasks.
    pub(crate) fn new(
        path: PathBuf,
        config: jujuba_repo::Config,
        limits: SizeLimits,
        clock: Clock,
    ) -> (Self, Shutdown) {
        let (events, receiver) = mpsc::unbounded_channel();
        let outbox = Outbox {
            events,
            running: Arc::default(),
            idle: Arc::default(),
        };
        let workspace = Arc::new(OnceLock::new());
        let mut tasks = JoinSet::new();
        let jj = jj::spawn(&mut tasks, path, config, workspace.clone(), &outbox);
        let (combined_listings, combined_listing_requests) = mpsc::unbounded_channel();
        tasks.spawn(list_combined_files(combined_listing_requests, limits));
        let (store, store_task) = store::spawn();
        let diffs = Diffs::spawn(&mut tasks, workspace, limits);

        let runtime = Self {
            outbox,
            events: receiver,
            tasks,
            jj,
            store,
            combined_listings,
            diffs,
            limits,
            parser: syntax::Parser::new(),
            timers: Vec::new(),
            virtual_now: (clock == Clock::Virtual).then(Now::read),
        };

        (runtime, Shutdown { store: store_task })
    }

    /// Starts the work of `effect` on the appropriate background task or worker pool, or returns the [`HostRequest`]
    /// that the terminal host must handle itself (such as yanking to the clipboard, suspending, or opening `$EDITOR`).
    ///
    /// Called by [`crate::Session::handle`] and [`crate::Session::draw`] so that [`crate::app::App`] never touches I/O
    /// or worker threads directly.
    pub(crate) fn perform(&mut self, effect: Effect) -> Option<HostRequest> {
        // The tasks only end after the runtime is gone, so their channels stay open.
        match effect {
            Effect::Review(range) => {
                let _ = self.jj.send((jj::Command::Review(range), self.outbox.start()));
            }
            Effect::Diffs(requests) => self.diffs.request(&self.outbox, requests),
            Effect::TraceHunks(request) => {
                let job = self.outbox.start();
                rayon::spawn(move || {
                    let TraceRequest {
                        path,
                        versions,
                        diff,
                        commit_diffs,
                    } = *request;
                    // A panic on a rayon thread would abort the process, so diffs that make tracing panic leave the
                    // file's hunks untraced.
                    let commit_diffs = commit_diffs.iter().map(|diff| &**diff).collect_vec();

                    if let Ok(hunks) = panic::catch_unwind(AssertUnwindSafe(|| diff.hunk_commits(&commit_diffs))) {
                        job.send(Event::HunksTraced { path, versions, hunks });
                    }
                });
            }
            Effect::DiffFirst(commit) => self.diffs.diff_first(commit),
            Effect::ForgetDiffs(keys) => self.diffs.forget(&keys),
            Effect::Locate(request) => self.diffs.locate(self.outbox.start(), *request),
            Effect::CheckCommentHead(check) => self.diffs.check_comment_head(self.outbox.start(), *check),
            Effect::FindRewrites(request) => {
                let job = self.outbox.start();
                tokio::spawn(async move {
                    let RewritesRequest {
                        generation,
                        stack,
                        changes,
                    } = *request;
                    let result = stack.rewritten_into(changes.iter().cloned()).await;
                    job.send(Event::RewritesFound { generation, result });
                });
            }
            Effect::FindMovedFiles(request) => {
                let job = self.outbox.start();
                tokio::spawn(async move {
                    let MovedFilesRequest { stack, commits, index } = *request;
                    let result = stack.moved_files(&commits.from, index).await;
                    job.send(Event::MovedFilesFound { commits, result });
                });
            }
            Effect::FindFolds(request) => {
                tokio::spawn(find_folds(*request, self.diffs.clone(), self.outbox.start()));
            }
            Effect::FindCoverage(request) => {
                tokio::spawn(find_coverage(*request, self.diffs.clone(), self.outbox.start()));
            }
            Effect::Parse(request) => self.parser.parse(self.outbox.start(), *request),
            Effect::SemanticDiff(request) => self.parser.semantic(self.outbox.start(), *request),
            Effect::Search(request) => self.diffs.search(self.outbox.start(), *request),
            Effect::ListFiles(request) => {
                let job = self.outbox.start();

                match request.files {
                    FilesSource::Combined(_) => {
                        let _ = self.combined_listings.send((*request, job));
                    }
                    FilesSource::Entry(_) | FilesSource::Interdiff(_) => {
                        tokio::spawn(list_files(*request, self.limits, job));
                    }
                }
            }
            Effect::ListEvolution(request) => {
                let job = self.outbox.start();
                tokio::spawn(async move {
                    let EvolutionRequest {
                        id,
                        stack,
                        index,
                        reviewed,
                    } = *request;
                    let since_review = reviewed.and_then(|reviewed| stack.since_review(index, &reviewed));
                    let evolution = stack.evolution(index, MAX_EVOLUTION_ENTRIES).await;
                    let result = match evolution {
                        Ok(entries) => {
                            let entries = since_review.into_iter().chain(entries).collect();
                            Ok(stack.changed_evolution_entries(index, entries).await)
                        }
                        Err(error) => Err(error),
                    };
                    job.send(Event::EvolutionListed { id, result });
                });
            }
            Effect::ListWorkspaces(stack) => {
                let job = self.outbox.start();
                tokio::spawn(async move {
                    let result = stack.workspaces().await;
                    job.send(Event::WorkspacesListed(Box::new(result)));
                });
            }
            Effect::ListBranches(stack) => {
                let job = self.outbox.start();
                tokio::spawn(async move {
                    let result = stack.branches(MAX_BRANCHES).await;
                    job.send(Event::BranchesListed(Box::new(result)));
                });
            }
            Effect::Switch { path, range } => {
                let _ = self.jj.send((jj::Command::Switch { path, range }, self.outbox.start()));
            }
            Effect::Resolve(request) => {
                let job = self.outbox.start();
                tokio::spawn(async move {
                    let ResolveRequest {
                        id,
                        stack,
                        revset,
                        purpose,
                    } = *request;
                    let result = stack.list_commits(&revset, MAX_PICKER_COMMITS).await;
                    job.send(Event::Resolved { id, purpose, result });
                });
            }
            Effect::CheckOpen(request) => {
                let job = self.outbox.start();
                tokio::task::spawn_blocking(move || job.send(Event::OpenChecked(request.locate())));
            }
            Effect::Highlight(request) => syntax::Parser::highlight(self.outbox.start(), *request),
            Effect::DropTrees(trees) => syntax::Parser::drop_trees(trees),
            Effect::WakeAfter(delay) => self.timers.push(Timer {
                at: self.now().instant + delay,
                is_awaited: true,
            }),
            Effect::RedrawAfter(delay) => self.timers.push(Timer {
                at: self.now().instant + delay,
                is_awaited: false,
            }),
            Effect::OpenStore(database) => self.send_to_store(StoreCommand::Open(database)),
            Effect::LoadChanges(changes) => self.send_to_store(StoreCommand::LoadChanges(changes)),
            Effect::Write(write) => self.send_to_store(StoreCommand::Write(write)),
            Effect::Yank(text) => return Some(HostRequest::Yank(text)),
            Effect::EditText(edit) => return Some(HostRequest::EditText(edit)),
            Effect::OpenFile { path, line } => return Some(HostRequest::OpenFile { path, line }),
            Effect::Suspend => return Some(HostRequest::Suspend),
            Effect::Quit => return Some(HostRequest::Quit),
        }

        None
    }

    /// Reads the app's clock.
    pub(crate) fn now(&self) -> Now {
        self.virtual_now.unwrap_or_else(Now::read)
    }

    /// Waits for the next event from the runtime's work, or for the next timer. A task that panicked becomes an event
    /// too, so that the app can show that the work stopped.
    pub(crate) async fn next_event(&mut self) -> Event {
        loop {
            // A virtual clock moves only when the host skips to a timer, so its timers never fire on their own.
            let next_timer = match self.virtual_now {
                Some(_) => None,
                None => self.timers.iter().map(|timer| timer.at).min(),
            };
            let sleep = tokio::time::sleep_until(next_timer.unwrap_or_else(Instant::now).into());

            tokio::select! {
                event = self.events.recv() => return event.expect("the runtime holds a sender of its own channel"),
                Some(Err(error)) = self.tasks.join_next(), if !self.tasks.is_empty() => {
                    if error.is_panic() {
                        return Event::TaskPanicked(panic_message(error.into_panic()));
                    }
                }
                () = sleep, if next_timer.is_some() => return self.fire_timers(),
            }
        }
    }

    /// Whether the app waits for a timer of [`Effect::WakeAfter`], which a host that waits until the app is idle must
    /// wait for too.
    pub(crate) fn awaits_timer(&self) -> bool {
        self.timers.iter().any(|timer| timer.is_awaited)
    }

    /// Moves a virtual clock ahead to the next timer, and returns the event of the timers that fire then, or `None`
    /// without a timer or on the system's clock, which can't move.
    pub(crate) fn skip_to_next_timer(&mut self) -> Option<Event> {
        let next_timer = self.timers.iter().map(|timer| timer.at).min()?;
        let now = self.virtual_now.as_mut()?;
        now.instant = now.instant.max(next_timer);

        Some(self.fire_timers())
    }

    /// Waits for the next event from the runtime's work, or returns `None` when no work is running anymore.
    pub(crate) async fn next_event_or_idle(&mut self) -> Option<Event> {
        if let Ok(event) = self.events.try_recv() {
            return Some(event);
        }
        if self.is_idle() {
            return None;
        }

        let idle = self.outbox.idle.clone();

        tokio::select! {
            event = self.next_event() => Some(event),
            () = idle.notified() => None,
        }
    }

    /// The results of the runtime's work that wait to be handled, as many as wait now, without waiting for more. The
    /// diffs that wait one after the other are one event, so that a burst of diffs, such as those of a commit of many
    /// files, costs the app one update rather than one per file.
    pub(crate) fn queued_events(&mut self) -> Vec<Event> {
        let mut events: Vec<Event> = Vec::new();
        for _ in 0..self.events.len() {
            let Ok(event) = self.events.try_recv() else {
                break;
            };
            match (events.last_mut(), event) {
                (Some(Event::Diffed(diffs)), Event::Diffed(more)) => diffs.extend(more),
                (_, event) => events.push(event),
            }
        }

        events
    }

    /// Whether no work is running and no result is waiting to be handled. The timers don't count as work.
    pub(crate) fn is_idle(&self) -> bool {
        self.outbox.running.load(Ordering::Acquire) == 0 && self.events.is_empty()
    }

    fn send_to_store(&self, command: StoreCommand) {
        let _ = self.store.send((command, self.outbox.start()));
    }

    /// Drops the timers whose time has come, and returns the event that they send.
    fn fire_timers(&mut self) -> Event {
        let now = self.now().instant;
        self.timers.retain(|timer| timer.at > now);

        Event::Wake
    }
}

/// The clock that the app reads the time from, for its timers and for what it draws relative to the time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Clock {
    /// The system's clock.
    System,

    /// A clock that stands at the time when the app started, except that the host moves it to the app's next timer
    /// with [`Session::skip_to_next_timer`](crate::Session::skip_to_next_timer). So the app sees the same times
    /// however long its work takes, as a test needs, and its timers fire only when the host moves the clock. Its time
    /// of day stays where it started, so that what the app draws relative to it, such as the age of a commit, stays
    /// the same while the host skips the timers of notices and debounces.
    Virtual,
}

/// The end of a runtime's work that must finish after the runtime is gone: the store applies the writes that are
/// still queued and closes the database.
#[must_use = "the review's last changes may be lost unless the host waits for the shutdown"]
pub struct Shutdown {
    store: JoinHandle<()>,
}

impl Shutdown {
    /// Waits until the store applied its queued writes and closed the database.
    pub async fn wait(self) {
        if let Err(error) = self.store.await
            && error.is_panic()
        {
            std::panic::resume_unwind(error.into_panic());
        }
    }
}

/// Where the runtime's work sends its results, and the count of the work that is still running.
#[derive(Clone)]
pub(crate) struct Outbox {
    events: mpsc::UnboundedSender<Event>,
    running: Arc<AtomicUsize>,

    /// Notified when the last running work ends, which may send no event, such as a write to the store.
    idle: Arc<Notify>,
}

impl Outbox {
    /// Counts a new piece of work as running.
    pub(crate) fn start(&self) -> Job {
        self.running.fetch_add(1, Ordering::AcqRel);

        Job { outbox: self.clone() }
    }
}

/// Work that the runtime started, which counts as running until it is dropped. It sends its results before it is
/// dropped, so that a caller that sees no running work and no queued event knows that nothing is coming.
pub(crate) struct Job {
    outbox: Outbox,
}

impl Job {
    /// Sends a result of the work to the app.
    pub(crate) fn send(&self, event: Event) {
        // The receiver only goes away with the runtime, when nobody waits for the result anymore.
        let _ = self.outbox.events.send(event);
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        if self.outbox.running.fetch_sub(1, Ordering::AcqRel) == 1 {
            // A stored permit wakes the next wait, so that it doesn't miss the end of work that ended before it began.
            self.outbox.idle.notify_one();
        }
    }
}

/// A timer that the app asked for.
struct Timer {
    /// When the timer fires, on the app's clock.
    at: Instant,

    /// Whether waiting until the app is idle waits for the timer, as for [`Effect::WakeAfter`].
    is_awaited: bool,
}

/// Lists the files of `request`, with the diff of the description of an interdiff within `limits`, and sends them to
/// `job`.
async fn list_files(FilesRequest { id, stack, files, .. }: FilesRequest, limits: SizeLimits, job: Job) {
    let interdiff = match files {
        FilesSource::Combined(indices) => {
            let result = match stack.diff(indices.clone()).await {
                // Tracing the commit DAG and paths is CPU work, which must not block the async or UI threads.
                Ok(files) => Ok(ListedFiles::Combined(
                    tokio::task::spawn_blocking(move || ListedCombined::new(&stack, indices, files))
                        .await
                        .unwrap_or_else(|error| std::panic::resume_unwind(error.into_panic())),
                )),
                Err(error) => Err(error),
            };
            return job.send(Event::FilesListed { id, result });
        }
        FilesSource::Entry(entry) => stack.interdiff(&entry).await,
        FilesSource::Interdiff(interdiff) => Ok(interdiff),
    };
    let result = match interdiff {
        // Diffing the description is CPU work, which must not block the async threads.
        Ok(interdiff) => Ok(ListedFiles::Interdiff(
            tokio::task::spawn_blocking(move || ListedInterdiff::new(interdiff, limits))
                .await
                .unwrap_or_else(|error| std::panic::resume_unwind(error.into_panic())),
        )),
        Err(error) => Err(error),
    };
    job.send(Event::FilesListed { id, result });
}

/// Finds the carried files of the commits of `request`, with the hunks of the commits' diffs and of their steps' diffs
/// from `diffs`, and sends them to `job`. A file whose diff or whose step's diff failed isn't carried. The workers take
/// the diffs in their turn among the requests of the commit.
async fn find_folds(FoldsRequest { stack, folds }: FoldsRequest, diffs: Diffs, job: Job) {
    let mut found = Vec::with_capacity(folds.len());
    for FoldRequest { change, index, key } in folds {
        let result = match stack.folded_files(index).await {
            Ok(folded) => {
                let files = &stack.commits()[index].files;
                let carried = folded.into_iter().map(async |folded| {
                    let file = files.binary_search_by(|file| file.path.cmp(&folded.path)).ok()?;
                    let hunks = diffs
                        .hunk_ids(&folded.path, &DiffKey::of(&files[file].change), index)
                        .await
                        .ok()?;
                    let steps = fold_steps(folded.steps, &folded.path, index, &diffs).await?;

                    Some(CarriedFile {
                        path: folded.path,
                        hunks,
                        steps,
                    })
                });

                Ok(future::join_all(carried).await.into_iter().flatten().collect())
            }
            Err(error) => Err(error),
        };
        found.push(FoundFold { change, key, result });
    }

    job.send(Event::FoldsFound(found));
}

/// Resolves the combined and per-commit hunk IDs for stored combined marks active in `stack`.
///
/// Groups items by their commit range so `stack.diff` and [`trace_combined_files`] run at most once per unique range,
/// guaranteeing exact agreement with combined document construction while skipping cancelled items.
async fn find_coverage(CoverageRequest { stack, items }: CoverageRequest, diffs: Diffs, job: Job) {
    let mut by_range: HashMap<(usize, usize), Vec<CoverageItem>> = HashMap::new();
    for item in items {
        by_range
            .entry((*item.range.start(), *item.range.end()))
            .or_default()
            .push(item);
    }

    let range_futs = by_range.into_iter().map(async |((first, last), group_items)| {
        if group_items.iter().all(|item| item.waited_for.strong_count() == 0) {
            return Vec::new();
        }

        let range: RangeInclusive<usize> = first..=last;
        let Ok(net_files) = stack.diff(range.clone()).await else {
            return group_items
                .into_iter()
                .filter(|item| item.waited_for.strong_count() > 0)
                .map(|item| FoundCoverage {
                    group: item.group,
                    path: item.path,
                    key: item.key,
                    covered: None,
                })
                .collect_vec();
        };

        let stack_for_trace = stack.clone();
        let (net_files, traced) = tokio::task::spawn_blocking(move || {
            let traced = trace_combined_files(stack_for_trace.commits(), range, &net_files);

            (net_files, traced)
        })
        .await
        .unwrap_or_else(|error| std::panic::resume_unwind(error.into_panic()));

        let item_futs = group_items.into_iter().map(async |item| {
            let CoverageItem {
                group,
                path,
                key,
                waited_for,
                ..
            } = item;

            if waited_for.strong_count() == 0 {
                return None;
            }

            let entry = traced
                .binary_search_by(|entry| entry.path.cmp(&path))
                .ok()
                .map(|index| &traced[index])
                .filter(|entry| matches!(entry.mark_key.as_ref(), Some(CombinedMarkKey::Group(g)) if g == &group));

            let covered = match entry {
                Some(entry) => {
                    let combined_hunks = match entry.kind {
                        CombinedEntryKind::NoNetChange => Some(vec![jujuba_review::no_net_change_hunk()]),
                        CombinedEntryKind::Net(index) => {
                            let diff_key = DiffKey::of(&net_files[index].change);
                            diffs.hunk_ids(&path, &diff_key, first).await.ok()
                        }
                    };

                    match combined_hunks {
                        Some(hunks) => {
                            let target_futs = entry.commit_files.iter().map(async |cf| {
                                let commit = first + cf.commit;
                                let target_hunks = diffs.hunk_ids(&cf.path, &cf.key, commit).await.ok()?;

                                Some(CoveredTarget {
                                    change: stack.commits()[commit].metadata.change_id.clone(),
                                    path: cf.path.clone(),
                                    hunks: target_hunks,
                                })
                            });
                            let resolved_targets: Option<Vec<CoveredTarget>> =
                                future::join_all(target_futs).await.into_iter().collect();

                            resolved_targets.map(|targets| CoveredGroup {
                                group: group.clone(),
                                path: path.clone(),
                                hunks,
                                targets,
                            })
                        }
                        None => None,
                    }
                }
                None => None,
            };

            Some(FoundCoverage {
                group,
                path,
                key,
                covered,
            })
        });

        future::join_all(item_futs).await.into_iter().flatten().collect_vec()
    });

    let found = future::join_all(range_futs).await.into_iter().flatten().collect_vec();

    if !found.is_empty() {
        job.send(Event::CoverageFound(found));
    }
}

/// The steps of the review of `steps`, the steps of the chain of the file at `path` of the commit at `commit`, with the
/// hunks of their diffs from `diffs`, or `None` if a step's diff failed. A step whose own steps' diffs failed has no
/// steps.
async fn fold_steps(
    steps: Vec<jujuba_repo::FoldStep>,
    path: &RepoPath,
    commit: usize,
    diffs: &Diffs,
) -> Option<Vec<jujuba_review::FoldStep>> {
    let mut review_steps = Vec::with_capacity(steps.len());
    for step in steps {
        let hunks = diffs.hunk_ids(path, &DiffKey::of(&step.change), commit).await.ok()?;
        let steps = Box::pin(fold_steps(step.steps, path, commit, diffs))
            .await
            .unwrap_or_default();
        review_steps.push(jujuba_review::FoldStep {
            change: step.change_id,
            hunks,
            steps,
        });
    }

    Some(review_steps)
}

/// Lists the files of the combined diffs of several commits that `requests` asks for, one at a time, in order. It
/// skips a request that the app no longer waits for, so that the keys that move through several selections don't
/// wait for the listings of those that they passed.
async fn list_combined_files(mut requests: mpsc::UnboundedReceiver<(FilesRequest, Job)>, limits: SizeLimits) {
    while let Some((request, job)) = requests.recv().await {
        if request.waited_for.strong_count() > 0 {
            list_files(request, limits, job).await;
        }
    }
}

/// A cache of about `items` entries whose weights add up to at most `capacity`, in one shard. quick_cache splits the
/// capacity among its shards otherwise, and never keeps an entry that weighs more than one shard's part, such as the
/// tree or the diff of a large file.
fn cache<K, V, W>(items: usize, capacity: u64, weighter: W) -> quick_cache::sync::Cache<K, V, W>
where
    K: Eq + std::hash::Hash,
    V: Clone,
    W: quick_cache::Weighter<K, V> + Clone,
{
    let options = quick_cache::OptionsBuilder::new()
        .estimated_items_capacity(items)
        .weight_capacity(capacity)
        .shards(1)
        .build()
        .expect("the options of the cache are valid");

    quick_cache::sync::Cache::with_options(options, weighter, Default::default(), Default::default())
}

/// The message of a panic, from its payload.
fn panic_message(payload: Box<dyn Any + Send>) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|message| (*message).to_owned())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "a task panicked".to_owned())
}
