//! Prepares the diffs of files, locates comments in new versions of their texts and searches texts and diffs: reads the
//! versions on Tokio's runtime, and diffs and searches them on rayon's threads.
//!
//! The requests wait in a queue, from which each worker takes the request nearest to the selected commit, so that the
//! commit that the user looks at is diffed first, also when the selection moves while the queue is long. As many
//! workers as rayon has threads take one request at a time, so that the others wait in the queue, in the order of their
//! distance to the selected commit. The caches are keyed by content: a file version's content by its content ID and a
//! diff by the versions on its two sides. So an entry never goes stale, and a diff that the agent's edits bring back,
//! such as after an undo, is ready at once.

use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    panic::{self, AssertUnwindSafe},
    pin::pin,
    sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError},
};

use diff::FileDiff;
use itertools::Itertools as _;
use model::{HunkId, RepoPath, TextChange};
use quick_cache::{Weighter, sync::Cache};
use repo::{Contents, FileVersion, Workspace};
use review::{Location, TextVersion};
use tokio::{
    sync::{Notify, Semaphore, oneshot},
    task::JoinSet,
};

use crate::{
    app::{DiffRequest, Event, LocateRequest, TextKind},
    commits::{DiffError, DiffKey},
    content::{ContentId, ContentKind, FileContent, PreparedDiff, RowsText, SizeLimits, Version},
    runtime::{Job, Outbox},
};

mod comment_head;
mod search;

/// The workers' shared state.
#[derive(Clone)]
pub(super) struct Diffs {
    caches: Arc<Caches>,
    queue: Arc<Mutex<Queue>>,

    /// Notified when requests join the queue, which wakes the workers that wait for one.
    queued: Arc<Notify>,

    /// The workspace, which the task that opens it sets before the first stack, and so before the first request.
    workspace: Arc<OnceLock<Workspace>>,

    /// The permits of the reads of file versions, which bound the reads that run at once.
    reads: Arc<Semaphore>,

    /// The permit to diff a large file, of which one diff runs at a time.
    large: Arc<Semaphore>,

    limits: SizeLimits,
}

impl Diffs {
    /// Returns the workers' shared state, and spawns the workers on `tasks`, which take the requests until the tasks
    /// end.
    pub(super) fn spawn(tasks: &mut JoinSet<()>, workspace: Arc<OnceLock<Workspace>>, limits: SizeLimits) -> Self {
        /// The most reads of file versions that run at once. More reads at once wouldn't finish sooner, because they
        /// share the disk, but would keep more contents in memory at once, and repo's reads run on Tokio's pool for
        /// blocking work, which doesn't bound them.
        const MAX_READS: usize = 4;

        let diffs = Self {
            caches: Arc::new(Caches {
                contents: super::cache(4096, 512 << 20, ByWeight),
                diffs: super::cache(4096, 256 << 20, ByWeight),
                rows_texts: super::cache(4096, 128 << 20, ByWeight),
            }),
            queue: Arc::default(),
            queued: Arc::default(),
            workspace,
            reads: Arc::new(Semaphore::new(MAX_READS)),
            large: Arc::new(Semaphore::new(1)),
            limits,
        };

        for _ in 0..rayon::current_num_threads() {
            tasks.spawn(diffs.clone().work());
        }

        diffs
    }

    /// Prepares the diffs that `requests` ask for, and sends them to `outbox`: those that the cache has at once, and
    /// the others from a worker once their turn comes.
    pub(super) fn request(&self, outbox: &Outbox, requests: Vec<DiffRequest>) {
        let (mut cached, mut missing) = (Vec::new(), Vec::new());

        for DiffRequest { key, path, commit } in requests {
            match self.caches.diffs.get(&key) {
                Some(diff) => cached.push((key, Ok(diff))),
                None => missing.push((
                    commit,
                    Queued {
                        key,
                        path,
                        reply: Reply::App(outbox.start()),
                    },
                )),
            }
        }

        if !cached.is_empty() {
            outbox.start().send(Event::Diffed(cached));
        }

        if missing.is_empty() {
            return;
        }

        let mut queue = self.lock_queue();
        for (commit, request) in missing {
            queue.requests.entry(commit).or_default().push_back(request);
        }

        drop(queue);
        self.queued.notify_waiters();
    }

    /// The IDs of the hunks of the diff of the versions `key` of the file at `path`, from the cache, or else from a
    /// worker, which takes the request in its turn among those of the commit at `commit`.
    pub(super) async fn hunk_ids(
        &self,
        path: &RepoPath,
        key: &DiffKey,
        commit: usize,
    ) -> Result<Vec<HunkId>, DiffError> {
        let diff = match self.caches.diffs.get(key) {
            Some(diff) => diff,
            None => {
                let (sender, receiver) = oneshot::channel();
                self.lock_queue().requests.entry(commit).or_default().push_back(Queued {
                    key: key.clone(),
                    path: path.clone(),
                    reply: Reply::Task(sender),
                });
                self.queued.notify_waiters();
                // The workers only end with the runtime.
                receiver.await.map_err(|_| DiffError::Panicked)??
            }
        };

        Ok(diff.shape.hunk_ids().collect())
    }

    /// Makes the workers take the requests of the commit at `commit` first, then those of the commits nearest to it.
    pub(super) fn diff_first(&self, commit: usize) {
        self.lock_queue().selected_commit = commit;
    }

    /// Drops the app's requests of `keys` that no worker took yet, because the app no longer needs them. The requests
    /// of the runtime's tasks stay.
    pub(super) fn forget(&self, keys: &HashSet<DiffKey>) {
        let mut queue = self.lock_queue();
        for requests in queue.requests.values_mut() {
            requests.retain(|request| matches!(request.reply, Reply::Task(_)) || !keys.contains(&request.key));
        }

        queue.requests.retain(|_, requests| !requests.is_empty());
    }

    /// Finds the comments of `request` in the new version of their text: reads the new text and the texts of the
    /// anchors' versions on Tokio's runtime, from the cache or the repository, and diffs them on a rayon thread.
    pub(super) fn locate(&self, job: Job, request: LocateRequest) {
        let diffs = self.clone();
        tokio::spawn(async move {
            let new_text = diffs.text(&request.kind, &request.version).await;
            let old_texts = diffs.old_texts(&request).await;
            rayon::spawn(move || {
                // A panic on a rayon thread would abort the process, so a text that makes locating panic leaves its
                // comments where they were, which the app learns from the missing locations. So does a new text that
                // the repository no longer has.
                let located = new_text
                    .and_then(|new_text| {
                        panic::catch_unwind(AssertUnwindSafe(|| request.locate(&new_text, &old_texts))).ok()
                    })
                    .unwrap_or_else(|| request.anchors.iter().map(|(id, _)| (*id, None)).collect());

                job.send(Event::Located {
                    version: request.version,
                    located,
                });
            });
        });
    }

    /// Takes the requests nearest to the selected commit, one at a time, and sends their diffs, forever.
    async fn work(self) {
        loop {
            let Queued { key, path, reply } = self.next_request().await;
            let result = self.prepare(&path, &key).await;

            match reply {
                Reply::App(job) => job.send(Event::Diffed(vec![(key, result)])),
                Reply::Task(sender) => {
                    let _ = sender.send(result);
                }
            }
        }
    }

    /// Takes the request nearest to the selected commit, once there is one.
    async fn next_request(&self) -> Queued {
        loop {
            // The worker waits for the notification from before it looked at the queue, so that it can't miss the
            // requests that join the queue meanwhile.
            let mut queued = pin!(self.queued.notified());
            queued.as_mut().enable();
            if let Some(request) = self.lock_queue().take_nearest() {
                return request;
            }

            queued.await;
        }
    }

    /// Prepares the diff of the versions `key` of the file at `path`, and puts it and the versions' contents into the
    /// caches.
    async fn prepare(&self, path: &RepoPath, key: &DiffKey) -> Result<Arc<PreparedDiff>, DiffError> {
        let old = match &key.before {
            Some(version) => Some(self.read(path, version).await?),
            None => None,
        };

        let new = match &key.after {
            Some(version) => Some(self.read(path, version).await?),
            None => None,
        };

        // A line diff takes up to many times the size of its texts while it runs, so the workers diff one large file at
        // a time. A large diff waits for its turn here, rather than on a rayon thread that other work needs.
        let is_large = [&old, &new]
            .into_iter()
            .flatten()
            .any(|read| read.size() > self.limits.word_diff);
        let large = if is_large {
            Some(
                self.large
                    .clone()
                    .acquire_owned()
                    .await
                    .map_err(|_| DiffError::Panicked)?,
            )
        } else {
            None
        };

        // Telling text from binary content and diffing take the CPU, so they run on rayon's threads, where a panic
        // would abort the process. So a file that makes the diff panic only fails its own diff.
        let (caches, limits, key) = (self.caches.clone(), self.limits, key.clone());
        let (sender, receiver) = oneshot::channel();
        rayon::spawn(move || {
            let diff = panic::catch_unwind(AssertUnwindSafe(|| {
                let content = |version: Option<&FileVersion>, read: Option<VersionContent>| {
                    let content = match read? {
                        VersionContent::Cached(content) => content,
                        VersionContent::Read(contents) => {
                            let version = version?;
                            let content = Arc::new(FileContent::from_contents(version.content_id(), contents, limits));
                            caches.contents.insert(content.id.clone(), content.clone());

                            content
                        }
                    };
                    Some((content, version?.kind()))
                };
                let (old, new) = (content(key.before.as_ref(), old), content(key.after.as_ref(), new));
                let old = old.as_ref().map(|(content, kind)| Version { content, kind: *kind });
                let new = new.as_ref().map(|(content, kind)| Version { content, kind: *kind });

                let diff = {
                    let _large = large;

                    Arc::new(PreparedDiff::new(old, new, limits))
                };
                caches.diffs.insert(key, diff.clone());

                diff
            }));
            let _ = sender.send(diff);
        });

        receiver.await.ok().and_then(Result::ok).ok_or(DiffError::Panicked)
    }

    /// The content of `version` of the file at `path`, from the cache, or else read with the limit
    /// [`SizeLimits::diff`], so that a larger file reads only its size.
    async fn read(&self, path: &RepoPath, version: &FileVersion) -> Result<VersionContent, DiffError> {
        if let Some(content) = self.caches.contents.get(&version.content_id()) {
            return Ok(VersionContent::Cached(content));
        }

        let workspace = self
            .workspace
            .get()
            .expect("the workspace is open before the first stack");
        let limit = u64::try_from(self.limits.diff).unwrap_or(u64::MAX);
        let _permit = self
            .reads
            .acquire()
            .await
            .expect("the permits of the reads are never closed");

        Ok(VersionContent::Read(workspace.read(path, version, limit).await?))
    }

    /// The texts of the versions that the anchors of `request` were written on, or `None` for a version whose text is
    /// gone, such as a file version that the repository no longer has.
    async fn old_texts(&self, request: &LocateRequest) -> HashMap<TextVersion, Option<Arc<str>>> {
        let mut texts = HashMap::new();
        for (_, anchor) in &request.anchors {
            let version = anchor.version();
            if version == &request.version || texts.contains_key(version) {
                continue;
            }

            texts.insert(version.clone(), self.text(&request.kind, version).await);
        }

        texts
    }

    /// The text of the version `version` of a text of the kind `kind`, unless it is gone, too large or not text.
    async fn text(&self, kind: &TextKind, version: &TextVersion) -> Option<Arc<str>> {
        match kind {
            // A description has no content ID, so its version is its text.
            TextKind::Description => str::from_utf8(version.as_ref()).ok().map(Arc::from),
            TextKind::File(path) => self.text_of(path, version).await,
        }
    }

    /// The text of the version of the file at `path` whose content ID is `version`, from the cache, or else read from
    /// the repository, unless the repository no longer has it, it is too large to diff or it isn't text.
    async fn text_of(&self, path: &RepoPath, version: &TextVersion) -> Option<Arc<str>> {
        let id = ContentId::from_bytes(version.as_ref())
            .expect("the anchor of a comment on a file holds the content ID of the file's version");
        let content = match self.caches.contents.get(&id) {
            Some(content) => content,
            None => {
                let workspace = self.workspace.get()?;
                let limit = u64::try_from(self.limits.diff).unwrap_or(u64::MAX);
                let contents = {
                    let _permit = self
                        .reads
                        .acquire()
                        .await
                        .expect("the permits of the reads are never closed");

                    workspace.read_content(path, &id, limit).await.ok()?
                };
                if let Contents::TooLarge { .. } = contents {
                    return None;
                }

                let content = Arc::new(FileContent::from_contents(id, contents, self.limits));
                self.caches.contents.insert(content.id.clone(), content.clone());

                content
            }
        };

        match &content.kind {
            ContentKind::Text(text) => Some(text.clone()),
            ContentKind::Binary { .. } | ContentKind::TooLarge { .. } => None,
        }
    }

    fn lock_queue(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The caches, bounded by the bytes that their entries keep alive. A diff shares the texts of its versions with their
/// contents, but keeps them alive after the contents' cache dropped them, so both weigh the texts.
struct Caches {
    /// The contents of file versions by their content IDs, which the comments' anchors refer to too.
    contents: Cache<ContentId, Arc<FileContent>, ByWeight>,

    diffs: Cache<DiffKey, Arc<PreparedDiff>, ByWeight>,

    /// The rows of diffs as one text, which the searches build from the diffs and scan.
    rows_texts: Cache<DiffKey, Arc<RowsText>, ByWeight>,
}

/// The requests that no worker took yet, by the index of their commit in the stack.
#[derive(Default)]
struct Queue {
    /// The index of the commit that the user looks at.
    selected_commit: usize,

    requests: BTreeMap<usize, VecDeque<Queued>>,
}

impl Queue {
    /// Takes the request whose commit is nearest to the selected commit.
    fn take_nearest(&mut self) -> Option<Queued> {
        let after = self
            .requests
            .range(self.selected_commit..)
            .next()
            .map(|(&commit, _)| commit);
        let before = self
            .requests
            .range(..self.selected_commit)
            .next_back()
            .map(|(&commit, _)| commit);
        let commit = match (before, after) {
            (Some(before), Some(after)) if self.selected_commit - before < after - self.selected_commit => before,
            (_, Some(after)) => after,
            (before, None) => before?,
        };

        let requests = self.requests.get_mut(&commit)?;
        let request = requests.pop_front();

        if requests.is_empty() {
            self.requests.remove(&commit);
        }

        request
    }
}

struct Queued {
    key: DiffKey,
    path: RepoPath,
    reply: Reply,
}

/// Where a worker sends the diff of a request.
enum Reply {
    /// To the app, as [`Event::Diffed`]. The request counts as running work until a worker sends its diff, or until
    /// the app forgets it.
    App(Job),

    /// To a task of the runtime that waits for it, such as the one that finds the carried files of folded commits.
    Task(oneshot::Sender<Result<Arc<PreparedDiff>, DiffError>>),
}

/// A version of a file that a worker needs: its content from the cache, or what it read.
enum VersionContent {
    Cached(Arc<FileContent>),
    Read(Contents),
}

impl VersionContent {
    /// The number of bytes that decide whether diffing the version is large work: the bytes that a read returned, or
    /// the weight of a cached version. It is 0 for a version that is too large to diff, and for a cached version that
    /// isn't text.
    fn size(&self) -> usize {
        match self {
            Self::Cached(content) => content.weight(),
            Self::Read(Contents::Bytes(bytes)) => bytes.len(),
            Self::Read(Contents::TooLarge { .. }) => 0,
        }
    }
}

/// Weighs a cache entry by the bytes that it keeps.
#[derive(Clone)]
struct ByWeight;

impl<K, V: Weight> Weighter<K, V> for ByWeight {
    fn weight(&self, _: &K, value: &V) -> u64 {
        // An entry that weighs nothing would never be evicted.
        value.weight().max(1) as u64
    }
}

trait Weight {
    fn weight(&self) -> usize;
}

impl Weight for Arc<FileContent> {
    fn weight(&self) -> usize {
        FileContent::weight(self)
    }
}

impl Weight for Arc<PreparedDiff> {
    fn weight(&self) -> usize {
        PreparedDiff::weight(self)
    }
}

impl Weight for Arc<RowsText> {
    fn weight(&self) -> usize {
        RowsText::weight(self)
    }
}

impl LocateRequest {
    /// Locates each anchor through the changes from the text of its version, which `old_texts` holds, to `new_text`,
    /// the text of the request's version, or by its lines where its version's text is gone.
    fn locate(
        &self,
        new_text: &Arc<str>,
        old_texts: &HashMap<TextVersion, Option<Arc<str>>>,
    ) -> Vec<(crate::app::TargetId, Option<Location>)> {
        let lines = std::cell::OnceCell::new();
        let mut changes: HashMap<&TextVersion, Option<Vec<TextChange>>> = HashMap::new();

        self.anchors
            .iter()
            .map(|(id, anchor)| {
                let from = anchor.version();
                if from == &self.version {
                    return (*id, Some(Location::SameVersion));
                }
                let changes = changes.entry(from).or_insert_with(|| {
                    let old = old_texts.get(from)?.clone()?;

                    Some(FileDiff::new(old, new_text.clone()).ok()?.text_changes())
                });

                let lines = lines.get_or_init(|| new_text.lines().collect_vec());
                let location = match changes {
                    Some(changes) => anchor.locate(from, &self.version, lines, changes),
                    None => Some(anchor.locate_without_diff(&self.version, lines)),
                };
                (*id, location)
            })
            .collect()
    }
}
