//! The documents that a worker lists, which the files and diff panes show instead of the stack's document: the combined
//! document of several commits, and that of an evolution entry of a commit. [`Documents`] holds each by the
//! [`DocumentKey`] that a selection names, so a selection only names its document by key, and finds the document here.
//!
//! The combined document of several commits has one commit that stands for them, with the files that the commits change
//! together, from the merge of their parents outside the range to the merge of their heads, plus any files whose
//! changes cancel out across the range. It has no descriptions, since each description belongs to its own commit, whose
//! document shows it. In both the files and diff panes, `r` marks hunks and files directly on the single commit when
//! only one commit matches the combined diff, or in combined hunk marks keyed by the file's [`jujuba_review::ChangeGroup`]
//! (covering the constituent commits once every combined hunk is reviewed). `cc` writes a comment on the range: on a
//! file as a whole, or on text of the versions that the combined diff shows. A file shows the progress of its combined
//! hunks.
//!
//! The document of an entry of a commit's [evolution](super::evolution) is the interdiff of the entry, its change
//! against the entry before it, as one commit that stands for the entry's files. Marks and comments belong to the full
//! commit, so the actions that change them don't apply there.
//!
//! [`Documents`] holds the document that the selection names, and those that a key may show next, so that they are
//! usually ready when the key comes: the entries before and after the one that the panes show, and the newest entry of
//! the commit that the selection rests on outside lists. It drops the others. A new stack lists the files of the
//! selected range's document again, for the range in the new stack, keeping what it shows until the files arrive.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    iter,
    ops::RangeInclusive,
    sync::{Arc, Weak},
};

use itertools::{Either, Itertools as _};
use jujuba_model::{ChangeId, RepoPath};
use jujuba_repo::{BackendError, ChangedFile, CopyKind, EntryId, EvolutionEntry, FileChange, Parent, Stack};

use crate::{
    app::{
        App, CommitRange, Effect, Selection, Taken,
        document::Document,
        progress::CommitProgress,
        stack::{DiffRequests, file_models, file_models_with_cache},
    },
    commits::{
        CombinedFile, CombinedMarkKey, CommitDetails, CommitFile, CommitModel, DescriptionLines, DescriptionModel,
        DiffError, DiffKey, DiffState, FileModel, FileStatus, HunkCommits, Revision,
    },
    content::{DiffShape, PreparedDiff, ShapeBody, SizeLimits, WholeReason},
};

/// The documents that a worker lists.
#[derive(Default)]
pub(crate) struct Documents {
    listed: Vec<ListedDocument>,
    revision: Revision,
}

impl Documents {
    /// The documents, with what the worker listed of them.
    pub(super) fn listed(&self) -> &[ListedDocument] {
        &self.listed
    }

    /// Bumps whenever a combined document finishes listing or receives a diff.
    pub(super) fn revision(&self) -> Revision {
        self.revision
    }

    /// The cached progress of a listed combined document whose model, stack progress, and combined marks revisions
    /// match `(model_revision, stack_progress, combined_marks)`.
    pub(super) fn combined_progress(
        &self,
        model_revision: Revision,
        stack_progress: Revision,
        combined_marks: Revision,
    ) -> Option<&CommitProgress> {
        self.listed.iter().find_map(|listed| {
            let (rev, counted, marks_rev, progress) = listed.progress.as_ref()?;
            (*rev == model_revision && *counted == stack_progress && *marks_rev == combined_marks).then_some(progress)
        })
    }

    /// The document of `key`, if the app holds it.
    pub(super) fn get(&self, key: &DocumentKey) -> Option<&ListedDocument> {
        self.listed.iter().find(|listed| listed.key == *key)
    }

    /// The document of the evolution entry `entry` of the commit of `change`, if the app holds it.
    pub(crate) fn entry(&self, change: &ChangeId, entry: &EntryId) -> Option<&ListedDocument> {
        self.listed.iter().find(|listed| {
            matches!(&listed.key, DocumentKey::Entry { change: other, entry: version }
                if other == change && version == entry)
        })
    }
}

/// A document that a worker lists the files of.
pub(crate) struct ListedDocument {
    pub(crate) key: DocumentKey,
    pub(crate) document: Document,
    pub(crate) loading: Loading,

    /// The progress of a range of several commits, with the revisions of the model, the stack's progress, and the
    /// combined marks that it counts.
    progress: Option<(Revision, Revision, Revision, CommitProgress)>,
}

impl ListedDocument {
    /// The progress of the range of several commits that the document shows.
    pub(crate) fn progress(&self) -> Option<&CommitProgress> {
        self.progress.as_ref().map(|(_, _, _, progress)| progress)
    }
}

/// Which document the files and diff panes show for a selection.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum DocumentKey {
    Stack,

    /// The interdiff of the evolution entry `entry` of the commit of `change`, its change against the entry before it.
    Entry {
        change: ChangeId,
        entry: EntryId,
    },

    /// The combined diff of a range of commits in one stack.
    Combined(CombinedRange),
}

/// The indices of a range's commits and the generation of the stack they belong to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct CombinedRange {
    generation: u64,
    pub(super) first: usize,
    pub(super) last: usize,
}

/// Whether a worker listed the files of a document.
pub(crate) enum Loading {
    /// A worker lists the files for the request `request`. The request holds a weak reference to `_waiting`, whose
    /// only strong reference is here, so the worker skips the request once the app no longer waits for it: when it
    /// drops the document or asks again.
    Listing {
        request: u64,
        _waiting: Arc<()>,
    },

    Listed,
    Failed(Box<BackendError>),
}

/// What a worker listed of a document's files.
#[derive(Debug)]
pub enum ListedFiles {
    /// The files that several commits change together.
    Combined(ListedCombined),

    Interdiff(ListedInterdiff),
}

/// What several commits changed together, as a worker prepared it for their combined diff.
#[derive(Debug)]
pub struct ListedCombined {
    files: Vec<ChangedFile>,
    entries: Vec<CombinedEntry>,
}

impl ListedCombined {
    /// Traces the per-commit files of `range` in `stack` that compose `files`, including cancelled-out files.
    pub(crate) fn new(stack: &Stack, range: RangeInclusive<usize>, files: Vec<ChangedFile>) -> Self {
        let entries = trace_combined_files(stack.commits(), range, &files);
        Self { files, entries }
    }
}

/// What an evolution entry changed, as a worker prepared it for its interdiff.
#[derive(Debug)]
pub struct ListedInterdiff {
    /// The entry's description.
    pub(crate) description: String,

    /// The lines of the entry's description: the diff against the description before the entry, if it changed.
    pub(crate) description_lines: DescriptionLines,

    pub(crate) files: Vec<ChangedFile>,
}

impl ListedInterdiff {
    /// What `interdiff` changed, with the diff of its description within `limits`.
    pub(crate) fn new(interdiff: jujuba_repo::Interdiff, limits: SizeLimits) -> Self {
        Self {
            description_lines: DescriptionLines::change(&interdiff.old_description, &interdiff.description, limits),
            description: interdiff.description,
            files: interdiff.files,
        }
    }
}

/// A request to list the files of a document at the operation of `stack`.
#[derive(Debug)]
pub(crate) struct FilesRequest {
    pub(crate) id: u64,
    pub(crate) stack: Stack,
    pub(crate) files: FilesSource,

    /// Whether the app still waits for the files, which it does while the token of the document's
    /// [`Loading::Listing`] isn't dropped.
    pub(crate) waited_for: Weak<()>,
}

/// Which files a document shows.
#[derive(Debug)]
pub(crate) enum FilesSource {
    /// Those that the commits at these indices of the stack change together, for their combined diff.
    Combined(RangeInclusive<usize>),

    /// Those that an evolution entry of a commit changed against the entry before it.
    Entry(Box<EvolutionEntry>),

    /// The interdiff that the evolution listing already computed for the entry.
    Interdiff(jujuba_repo::Interdiff),
}

/// A request to trace the commits that changed each hunk of a file of a range of several commits, through the diffs of
/// the file in the range and in each of its sources, as [`DiffShape::hunk_commits`] describes.
#[derive(Debug)]
pub(crate) struct TraceRequest {
    /// The file's path in the range, which finds the file when the result arrives.
    pub(crate) path: RepoPath,

    /// The versions of the diffs, as [`CombinedFile::versions`] gives them, which tell whether the result still fits
    /// the file.
    pub(crate) versions: Vec<DiffKey>,

    /// The diff of the file in the range.
    pub(crate) diff: Arc<DiffShape>,

    /// The diffs of the file in its commit files, newest first.
    pub(crate) commit_diffs: Vec<Arc<DiffShape>>,
}

impl App {
    /// Whether `key` is the document that `selection` names: the stack's for one commit, the interdiff of the evolution
    /// entry that it names of its commit, or the combined document of its range of several commits.
    pub(super) fn names(&self, selection: &Selection, key: &DocumentKey) -> bool {
        let (Some(stack), Some(commits)) = (&self.stack, selection.commits()) else {
            return false;
        };
        let indices = commits.indices(stack);
        let is_one = indices.start() == indices.end();

        match (key, selection.entry()) {
            (DocumentKey::Stack, None) => is_one,
            (DocumentKey::Entry { change, entry }, Some(version)) => {
                is_one && stack.change(*indices.start()) == change && entry == version
            }
            (DocumentKey::Combined(range), None) => {
                range.generation == stack.generation && (range.first..=range.last) == indices
            }
            _ => false,
        }
    }

    /// The key of the document that `selection` names, as [`names`](Self::names) finds it.
    pub(super) fn key_of(&self, selection: &Selection) -> Option<DocumentKey> {
        let stack = self.stack.as_ref()?;
        let indices = selection.commits()?.indices(stack);
        if let Some(entry) = selection.entry() {
            return Some(DocumentKey::Entry {
                change: stack.change(*indices.start()).clone(),
                entry: entry.clone(),
            });
        }
        if indices.start() == indices.end() {
            return Some(DocumentKey::Stack);
        }

        Some(DocumentKey::Combined(CombinedRange {
            generation: stack.generation,
            first: *indices.start(),
            last: *indices.end(),
        }))
    }

    /// Asks for the documents that the selection names, and for those that the next keys may need, unless the app
    /// holds them. It then drops the other documents, after it turns the parts of the selection that their trees hold
    /// into keys.
    pub(super) fn update_documents(&mut self) {
        self.update_evolutions();
        let prefetched = self.prefetched_entries().collect_vec();
        let is_wanted = |app: &Self, key: &DocumentKey| app.names(&app.selection, key) || prefetched.contains(key);

        if self.documents.listed.iter().any(|listed| !is_wanted(self, &listed.key)) {
            let dropped = self
                .documents
                .listed
                .iter()
                .filter(|listed| !is_wanted(self, &listed.key))
                .map(|listed| listed.key.clone())
                .collect_vec();
            self.detach_insides(&dropped);
            self.documents.listed.retain(|listed| !dropped.contains(&listed.key));
        }

        for key in self.key_of(&self.selection).into_iter().chain(prefetched) {
            if key == DocumentKey::Stack || self.documents.get(&key).is_some() {
                continue;
            }

            if let Some(listed) = self.new_document(key, None) {
                self.documents.listed.push(listed);
                self.highlighting.is_stale = true;
            }
        }
    }

    /// Lists the files of the combined document again at a new stack, for the selection's range in the new stack, from
    /// `old`, the key that the selection named before. The app drops a combined document whose range now has fewer
    /// than two commits, and the interdiffs of a commit that the new stack lacks.
    pub(super) fn list_documents_again(&mut self, old: Option<DocumentKey>) {
        let new = self.key_of(&self.selection);
        let listed = std::mem::take(&mut self.documents.listed);

        for listed in listed {
            match &listed.key {
                DocumentKey::Combined(_) => {
                    if old.as_ref() != Some(&listed.key) {
                        continue;
                    }
                    let Some(key) = new.clone().filter(|key| matches!(key, DocumentKey::Combined(_))) else {
                        continue;
                    };
                    if let Some(listed) = self.new_document(key, Some(listed)) {
                        self.documents.listed.push(listed);
                    }
                }
                DocumentKey::Entry { change, .. } => {
                    if self
                        .stack
                        .as_ref()
                        .is_some_and(|stack| stack.index_of(change).is_some())
                    {
                        self.documents.listed.push(listed);
                    }
                }
                DocumentKey::Stack => {}
            }
        }
    }

    /// Lists the files of an evolution entry of the commit of `change` again, because its interdiff changed: the entry
    /// was `old` and is now `entry`. The document of `old` becomes that of `entry` and keeps what it shows until the
    /// files arrive. If the app already holds a document of `entry`, it drops the document of `old` instead.
    pub(super) fn list_entry_again(&mut self, change: &ChangeId, old: &EntryId, entry: &EntryId) {
        let Some(operation) = self.stack.as_ref().map(|stack| stack.stack.clone()) else {
            return;
        };
        let Some(index) = self.documents.listed.iter().position(|listed| {
            matches!(&listed.key, DocumentKey::Entry { change: other, entry: listed_entry }
                if other == change && listed_entry == old)
        }) else {
            return;
        };
        if old != entry && self.documents.entry(change, entry).is_some() {
            self.documents.listed.remove(index);
            return;
        }
        let Some(files) = self.evolutions.entry_files(change, entry, self.generation) else {
            return;
        };

        let loading = self.request_files(operation, files);
        let listed = &mut self.documents.listed[index];
        listed.key = DocumentKey::Entry {
            change: change.clone(),
            entry: entry.clone(),
        };
        listed.loading = loading;
    }

    /// Takes the files that a worker listed for the document of the request `id`, unless the app dropped the request,
    /// asks the workers for their diffs, and returns what it changed: the document that the panes show, or one that
    /// they may show next. The files keep the diffs that the document has for their versions. The next refresh carries
    /// the selection to the new tree and keeps the diff pane's rows where they were.
    pub(super) fn files_listed(&mut self, id: u64, result: Result<ListedFiles, BackendError>) -> Taken {
        let Some(index) = (self.documents.listed.iter())
            .position(|listed| matches!(listed.loading, Loading::Listing { request, .. } if request == id))
        else {
            return Taken::Dropped;
        };
        let taken = match self.names(&self.selection, &self.documents.listed[index].key) {
            true => Taken::Seen,
            false => Taken::Unseen,
        };

        let (Some(stack), listed) = (&mut self.stack, &mut self.documents.listed[index]) else {
            return Taken::Dropped;
        };
        let files = match result {
            Ok(files) => files,
            Err(error) => {
                listed.loading = Loading::Failed(Box::new(error));
                return taken;
            }
        };

        let mut requests = Vec::new();

        match (&listed.key, files) {
            (DocumentKey::Entry { change, .. }, ListedFiles::Interdiff(interdiff)) => {
                let commit = stack.indices.get(change).copied().unwrap_or_default();
                let old = listed.document.commits.first().map_or(&[][..], |commit| commit.files());
                let files = file_models(
                    old,
                    &interdiff.files,
                    &mut DiffRequests {
                        commit,
                        requested: &mut stack.requested,
                        new: &mut requests,
                    },
                );
                let description = DescriptionModel::new(&interdiff.description, interdiff.description_lines);
                listed.document.set_commits(vec![CommitModel::with_description(
                    change.clone(),
                    description,
                    CommitDetails::default(),
                    files,
                )]);
            }
            (DocumentKey::Combined(range), ListedFiles::Combined(combined)) => {
                let Some(mut model) = listed.document.commits.pop() else {
                    return Taken::Dropped;
                };

                let range_commits = &self.stack_document.commits[range.first..=range.last];
                // Reuse ready diffs from the stack when the commit file already holds its full text diff or doesn't
                // show text lines, avoiding redundant worker jobs and avoiding pending delays for unchanged/single-
                // commit files.
                let cached = range_commits.iter().flat_map(|commit| commit.files());
                // The workers order diffs by their commit's distance from the focus, so the range's files count as its
                // newest commit's.
                let models = file_models_with_cache(
                    model.files(),
                    cached,
                    &combined.files,
                    &mut DiffRequests {
                        commit: range.first,
                        requested: &mut stack.requested,
                        new: &mut requests,
                    },
                );
                let mut net_models = models.into_iter();
                let (models, combined_files) = combined
                    .entries
                    .into_iter()
                    .map(|entry| {
                        let file_model = match entry.kind {
                            CombinedEntryKind::Net(_) => {
                                let model = net_models.next().expect("each net entry matches one net file");
                                debug_assert_eq!(model.path, entry.path);
                                model
                            }
                            CombinedEntryKind::NoNetChange => FileModel {
                                path: entry.path,
                                status: FileStatus::Unchanged,
                                key: DiffKey {
                                    before: None,
                                    after: None,
                                },
                                diff: DiffState::Ready(DiffShape::no_net_change()),
                                full: None,
                                copy_source: None,
                            },
                        };

                        (
                            file_model,
                            CombinedFile {
                                commit_files: entry.commit_files,
                                mark_key: entry.mark_key,
                                hunk_commits: HunkCommits::Unknown,
                            },
                        )
                    })
                    .unzip();

                model.set_combined_files(models, combined_files);
                listed.document.set_commits(vec![model]);
                // A stack reload in the same batch can carry these files before the next refresh counts them.
                listed.progress = None;
                self.documents.revision = Revision::next();
            }
            _ => return Taken::Dropped,
        }

        listed.loading = Loading::Listed;

        if !requests.is_empty() {
            self.effects.push(Effect::Diffs(requests));
        }

        taken
    }

    /// Gives the files of the documents with the versions `key` their diff.
    pub(super) fn documents_diffed(&mut self, key: &DiffKey, result: &Result<Arc<PreparedDiff>, Arc<DiffError>>) {
        let mut combined_changed = false;
        for listed in &mut self.documents.listed {
            let before = listed.document.commits.first().map(CommitModel::revision);
            listed.document.set_diff(key, result);
            if matches!(listed.key, DocumentKey::Combined(_))
                && listed.document.commits.first().map(CommitModel::revision) != before
            {
                combined_changed = true;
            }
        }
        if combined_changed {
            self.documents.revision = Revision::next();
        }
    }

    /// Builds the trees and the layouts of the documents, and counts the progress of a range of several commits again
    /// when it, the stack's progress, or combined marks changed, and returns whether it rebuilt a tree. Only the
    /// documents of ranges show comments and progress, because the files of an interdiff belong to no commit of the
    /// stack.
    pub(super) fn refresh_documents(&mut self) -> bool {
        let split = self.diff_layout_mode();
        let stack_progress = self.progress.revision();
        let combined_marks = self.combined_marks_revision;
        let commits = &self.stack_document.commits;
        let mut rebuilt = false;
        for listed in &mut self.documents.listed {
            rebuilt |= listed.document.rebuild_tree();
            let is_combined = matches!(listed.key, DocumentKey::Combined(_));
            listed
                .document
                .update_layout(is_combined.then_some(&self.comments), split);
            let DocumentKey::Combined(range) = listed.key else {
                continue;
            };
            let Some(model) = listed
                .document
                .commits
                .first()
                .filter(|_| matches!(listed.loading, Loading::Listed))
            else {
                continue;
            };
            let is_current = listed
                .progress
                .as_ref()
                .is_some_and(|(revision, counted, marks_rev, _)| {
                    *revision == model.revision() && *counted == stack_progress && *marks_rev == combined_marks
                });

            if !is_current {
                let progress = CommitProgress::combined(model, &self.progress, &self.marks, range.first, commits);
                listed.progress = Some((model.revision(), stack_progress, combined_marks, progress));
            }
        }

        rebuilt
    }

    /// For each file of a combined document that more than one commit changes (and isn't a [`WholeReason::NoNetChange`]
    /// file), asks a worker to trace the commits that changed each of its hunks, once the file's diff and the diffs of
    /// its commit files are ready. A file that one commit changes needs no tracing, because that commit changed all of
    /// its hunks.
    pub(super) fn trace_hunks(&mut self) {
        let commits = &self.stack_document.commits;
        let commit_file_diff = |first: usize, commit_file: &CommitFile| {
            let commit = commits.get(first + commit_file.commit)?;
            let file = &commit.files()[commit
                .files()
                .binary_search_by(|file| file.path.cmp(&commit_file.path))
                .ok()?];

            match &file.diff {
                DiffState::Ready(shape) if file.key == commit_file.key => Some(shape.clone()),
                _ => None,
            }
        };

        for listed in &mut self.documents.listed {
            let (DocumentKey::Combined(range), Loading::Listed) = (&listed.key, &listed.loading) else {
                continue;
            };
            let Some(model) = listed.document.commits.first_mut() else {
                continue;
            };
            let requests = model
                .files()
                .iter()
                .zip(model.combined_files().unwrap_or_default())
                .enumerate()
                .filter(|(_, (file, combined_file))| {
                    combined_file.commit_files.len() > 1
                        && matches!(combined_file.hunk_commits, HunkCommits::Unknown)
                        && !matches!(
                            file.diff.shape().map(|shape| &shape.body),
                            Some(ShapeBody::Whole {
                                reason: WholeReason::NoNetChange,
                                ..
                            })
                        )
                })
                .filter_map(|(index, (file, combined_file))| {
                    let DiffState::Ready(diff) = &file.diff else {
                        return None;
                    };
                    let request = TraceRequest {
                        path: file.path.clone(),
                        versions: combined_file.versions(file).cloned().collect(),
                        diff: diff.clone(),
                        commit_diffs: combined_file
                            .commit_files
                            .iter()
                            .map(|file| commit_file_diff(range.first, file))
                            .collect::<Option<_>>()?,
                    };

                    Some((index, request))
                })
                .collect_vec();

            for (index, request) in requests {
                model.set_hunk_commits(index, HunkCommits::Tracing);
                self.effects.push(Effect::TraceHunks(Box::new(request)));
            }
        }
    }

    /// Gives `hunks`, the commits that changed each hunk of the file at `path`, to each combined document whose file at
    /// `path` waits for the trace of the diffs `versions`. Returns whether a document took them.
    pub(super) fn hunks_traced(&mut self, path: &RepoPath, versions: &[DiffKey], hunks: Vec<Vec<usize>>) -> bool {
        let hunks: Arc<[Vec<usize>]> = hunks.into();
        let mut taken = false;
        for listed in &mut self.documents.listed {
            let Some(model) = listed.document.commits.first_mut().filter(|model| model.is_combined()) else {
                continue;
            };
            let Ok(index) = model.files().binary_search_by(|file| file.path.cmp(path)) else {
                continue;
            };
            let combined_file = &model.combined_files().unwrap_or_default()[index];

            if matches!(combined_file.hunk_commits, HunkCommits::Tracing)
                && combined_file.versions(&model.files()[index]).eq(versions)
            {
                model.set_hunk_commits(index, HunkCommits::Traced(hunks.clone()));
                taken = true;
            }
        }

        taken
    }

    /// The listed document that the panes show an evolution entry of a commit in, if they show one.
    pub(crate) fn interdiff(&self) -> Option<&ListedDocument> {
        self.scope(&self.selection)?
            .listed
            .filter(|listed| matches!(listed.key, DocumentKey::Entry { .. }))
    }

    /// Whether a worker listed the files of the document that the panes show, if a worker lists them.
    pub(crate) fn document_loading(&self) -> Option<&Loading> {
        Some(&self.scope(&self.selection)?.listed?.loading)
    }

    /// The documents of the evolution entries that a key may show next: the entries before and after the one that the
    /// selection names, around the ends, and the newest entry of the commit that the selection rests on outside lists,
    /// once the app keeps its evolution.
    fn prefetched_entries(&self) -> impl Iterator<Item = DocumentKey> + '_ {
        let entries = self
            .selection
            .commits()
            .filter(|commits| commits.is_one())
            .map(CommitRange::head)
            .and_then(|change| {
                let evolution = self.evolutions.get(change)?;
                let entries = evolution.entries.as_ref()?;
                let indices = match self.selection.entry() {
                    Some(version) => {
                        let (index, _) = evolution.entry(version)?;
                        let count = entries.len();
                        // With two entries, both neighbours are the other entry, and `dedup` drops the second, which
                        // follows it.
                        Either::Left(
                            [(index + count - 1) % count, (index + 1) % count]
                                .into_iter()
                                .filter(move |&neighbour| neighbour != index)
                                .dedup(),
                        )
                    }
                    None if self.list().is_none() && !entries.is_empty() => Either::Right(iter::once(0)),
                    None => return None,
                };

                Some(indices.map(move |index| DocumentKey::Entry {
                    change: change.clone(),
                    entry: entries[index].id().clone(),
                }))
            });

        entries.into_iter().flatten()
    }

    /// The document of `key`, whose files a worker lists. It keeps what `previous`, the document of the same range in
    /// an earlier stack, holds until the files arrive: the files with their diffs and the files of the commits that
    /// they stand for, the progress and the tree, which lets the next refresh carry the selection and keep the diff
    /// pane's rows in place. `None` if the stack lacks a commit of the document, or
    /// the evolution of its commit isn't listed or lacks its entry.
    fn new_document(&mut self, key: DocumentKey, previous: Option<ListedDocument>) -> Option<ListedDocument> {
        let stack = self.stack.as_ref()?;
        let operation = stack.stack.clone();
        let (files, document, progress) = match &key {
            DocumentKey::Stack => return None,
            DocumentKey::Entry { change, entry } => {
                stack.index_of(change)?;
                let files = self.evolutions.entry_files(change, entry, self.generation)?;

                (files, Document::default(), None)
            }
            DocumentKey::Combined(range) => {
                let indices = range.first..=range.last;
                let changes = indices.clone().map(|index| stack.change(index).clone()).collect();
                let (mut document, progress) = previous
                    .map(|previous| (previous.document, previous.progress))
                    .unwrap_or_default();
                let (files, combined_files) = document
                    .commits
                    .pop()
                    .map(CommitModel::into_combined_files)
                    .unwrap_or_default();
                document.set_commits(vec![CommitModel::combined(range.first, changes, files, combined_files)]);

                (FilesSource::Combined(indices), document, progress)
            }
        };
        let loading = self.request_files(operation, files);

        Some(ListedDocument {
            key,
            document,
            loading,
            progress,
        })
    }

    /// Asks a worker for the files `files` of a document at the operation of `stack`, and returns the state of the
    /// document while the worker lists them.
    fn request_files(&mut self, stack: Stack, files: FilesSource) -> Loading {
        let (request, waiting) = (self.requests.next(), Arc::new(()));
        self.effects.push(Effect::ListFiles(Box::new(FilesRequest {
            id: request,
            stack,
            files,
            waited_for: Arc::downgrade(&waiting),
        })));

        Loading::Listing {
            request,
            _waiting: waiting,
        }
    }
}

/// One file in a combined diff over a stack range, in path order with unique paths.
#[derive(Debug)]
pub(crate) struct CombinedEntry {
    pub(crate) path: RepoPath,
    pub(crate) kind: CombinedEntryKind,

    /// Per-commit files covered by this combined entry, ordered by `(commit, path)`.
    pub(crate) commit_files: Vec<CommitFile>,

    /// How review marks for this combined entry are read and written.
    pub(crate) mark_key: Option<CombinedMarkKey>,
}

/// Whether a [`CombinedEntry`] appears in `Stack::diff` or had its changes cancel out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CombinedEntryKind {
    /// File present in `net_files` at this index.
    Net(usize),

    /// File touched by commits in the range whose net change cancels out (`before == after`).
    NoNetChange,
}

/// Traces which per-commit files in `stack_commits[range]` compose each net file in `net_files`, plus any files touched
/// in the range whose net change cancels out, returning one sorted, path-unique list of [`CombinedEntry`]s.
///
/// Walks the commit parent DAG from `stack_commits` rather than a linear index cutoff so diamond merges, renames
/// followed by deletion, rename-away + recreate, cross-commit copies, and overwritten paths are all traced accurately.
pub(crate) fn trace_combined_files(
    stack_commits: &[Arc<jujuba_repo::Commit>],
    range: RangeInclusive<usize>,
    net_files: &[ChangedFile],
) -> Vec<CombinedEntry> {
    CombinedTracer::new(stack_commits, range, net_files).trace()
}

struct CombinedTracer<'a> {
    commits: &'a [Arc<jujuba_repo::Commit>],
    first: usize,
    last: usize,
    net_files: &'a [ChangedFile],

    /// Commits in `0..len` that have no child inside `first..=last`.
    heads: Vec<usize>,

    /// Whether `commits` forms a single linear chain where each `c < len - 1` has `c + 1` as its only in-range parent.
    is_linear: bool,

    /// Whether every in-range parent edge `c -> p` satisfies `p > c`.
    is_topo: bool,

    /// Sorted `(path, commit)` index of every file touched by any commit in `0..len`.
    path_commits: Vec<(&'a RepoPath, usize)>,

    /// Sorted, deduplicated `(source_path, commit)` index where `commit` renamed `source_path` to another path.
    renamed_away: Vec<(&'a RepoPath, usize)>,

    /// Index of each path in `net_files`.
    net_index: HashMap<&'a RepoPath, usize>,

    /// `(commit, path)` pairs already claimed by a combined entry.
    consumed: HashSet<(usize, &'a RepoPath)>,
}

impl<'a> CombinedTracer<'a> {
    fn new(
        stack_commits: &'a [Arc<jujuba_repo::Commit>],
        range: RangeInclusive<usize>,
        net_files: &'a [ChangedFile],
    ) -> Self {
        let (first, last) = (*range.start(), *range.end());
        let commits = &stack_commits[first..=last];
        let len = commits.len();

        let mut is_parent = vec![false; len];
        let mut is_linear = len > 0;
        let mut is_topo = true;
        let mut path_commits = Vec::new();
        let mut renamed_away = Vec::new();

        for (c, commit) in commits.iter().enumerate() {
            let mut in_range_parents = 0usize;

            for parent in &commit.parents {
                if let Parent::Stack(p) = *parent
                    && (first..=last).contains(&p)
                {
                    let rel = p - first;
                    is_parent[rel] = true;
                    in_range_parents += 1;

                    if rel <= c {
                        is_topo = false;
                    }

                    if c + 1 != rel {
                        is_linear = false;
                    }
                }
            }

            if in_range_parents != usize::from(c + 1 < len) {
                is_linear = false;
            }

            for file in commit.files.iter() {
                path_commits.push((&file.path, c));

                if let Some(source) = file
                    .source
                    .as_ref()
                    .filter(|source| source.kind == CopyKind::Rename && source.path != file.path)
                {
                    renamed_away.push((&source.path, c));
                }
            }
        }

        path_commits.sort_unstable();
        renamed_away.sort_unstable();
        renamed_away.dedup();

        let heads = (0..len).filter(|&c| !is_parent[c]).collect_vec();
        let net_index = net_files
            .iter()
            .enumerate()
            .map(|(index, file)| (&file.path, index))
            .collect();

        Self {
            commits,
            first,
            last,
            net_files,
            heads,
            is_linear,
            is_topo,
            path_commits,
            renamed_away,
            net_index,
            consumed: HashSet::new(),
        }
    }

    fn slice_for_path<'b>(entries: &'b [(&'a RepoPath, usize)], path: &RepoPath) -> &'b [(&'a RepoPath, usize)] {
        let start = entries.partition_point(|&(p, _)| p < path);
        let tail = &entries[start..];
        let len = tail.partition_point(|&(p, _)| p == path);

        &tail[..len]
    }

    fn commits_for_path(&self, path: &RepoPath) -> &[(&'a RepoPath, usize)] {
        Self::slice_for_path(&self.path_commits, path)
    }

    fn renamed_away_for_path(&self, path: &RepoPath) -> &[(&'a RepoPath, usize)] {
        Self::slice_for_path(&self.renamed_away, path)
    }

    fn is_renamed_away(&self, c: usize, path: &RepoPath) -> bool {
        self.renamed_away.binary_search(&(path, c)).is_ok()
    }

    fn has_commit_from(&self, path: &RepoPath, from: usize) -> bool {
        self.commits_for_path(path).last().is_some_and(|&(_, c)| c >= from)
    }

    /// On a linear range, returns the earliest commit `>= from` touching `path`, or `None` if `path` is renamed away
    /// before any such commit or never touched again.
    fn next_linear_commit(&self, path: &RepoPath, from: usize) -> Option<usize> {
        let commits = self.commits_for_path(path);
        let idx = commits.partition_point(|&(_, c)| c < from);
        let next_commit = commits.get(idx)?.1;

        let renames = self.renamed_away_for_path(path);
        let rename_idx = renames.partition_point(|&(_, c)| c < from);

        if renames.get(rename_idx).is_some_and(|&(_, r)| r < next_commit) {
            return None;
        }

        Some(next_commit)
    }

    fn push_from<T: Copy>(&self, work: &mut Vec<(usize, &'a RepoPath, T)>, from: usize, path: &'a RepoPath, extra: T) {
        if self.is_linear {
            if let Some(next) = self.next_linear_commit(path, from) {
                work.push((next, path, extra));
            }
        } else if !self.is_topo || self.has_commit_from(path, from) {
            work.push((from, path, extra));
        }
    }

    fn push_parents<T: Copy>(&self, work: &mut Vec<(usize, &'a RepoPath, T)>, c: usize, path: &'a RepoPath, extra: T) {
        if self.is_linear {
            if c + 1 < self.commits.len()
                && let Some(next) = self.next_linear_commit(path, c + 1)
            {
                work.push((next, path, extra));
            }
        } else {
            for parent in self.parents_of(c) {
                if !self.is_topo || self.has_commit_from(path, parent) {
                    work.push((parent, path, extra));
                }
            }
        }
    }

    fn parents_of(&self, c: usize) -> impl Iterator<Item = usize> + '_ {
        let (first, last) = (self.first, self.last);
        self.commits[c].parents.iter().filter_map(move |parent| match *parent {
            Parent::Stack(p) if (first..=last).contains(&p) => Some(p - first),
            _ => None,
        })
    }

    fn file_at(&self, c: usize, path: &RepoPath) -> Option<&'a ChangedFile> {
        let files = &self.commits[c].files;
        files
            .binary_search_by(|file| file.path.cmp(path))
            .ok()
            .map(|index| &files[index])
    }

    fn trace(mut self) -> Vec<CombinedEntry> {
        let mut entries: BTreeMap<RepoPath, CombinedEntry> = self
            .net_files
            .iter()
            .enumerate()
            .map(|(index, net_file)| {
                let commit_files = self.trace_net_file(net_file);
                (
                    net_file.path.clone(),
                    CombinedEntry {
                        path: net_file.path.clone(),
                        kind: CombinedEntryKind::Net(index),
                        commit_files,
                        mark_key: None,
                    },
                )
            })
            .collect();

        // Walk remaining unconsumed commit files (cancelled-out, overwritten, or deleted-after-rename histories),
        // newest commit first (`commit.files` is already sorted by path).
        let commits = self.commits;

        for (start_commit, commit) in commits.iter().enumerate() {
            for file in commit.files.iter() {
                let start_path = &file.path;

                if self.consumed.contains(&(start_commit, start_path)) {
                    continue;
                }

                let (mut commit_files, deleted_net_target) = self.trace_unconsumed(start_commit, start_path);

                if commit_files.is_empty() {
                    continue;
                }

                // Route deleted-after-rename chains (`deleted_net_target`) onto their deleted net entry before falling
                // back to `start_path` (which merges onto an overwritten net entry if one exists, or otherwise records
                // a `NoNetChange` entry).
                let target_path = deleted_net_target.map_or(start_path, |net_idx| &self.net_files[net_idx].path);

                match entries.get_mut(target_path) {
                    Some(existing) => {
                        existing.commit_files.extend(commit_files);
                        sort_dedup_commit_files(&mut existing.commit_files);
                    }
                    None => {
                        sort_dedup_commit_files(&mut commit_files);
                        entries.insert(
                            target_path.clone(),
                            CombinedEntry {
                                path: target_path.clone(),
                                kind: CombinedEntryKind::NoNetChange,
                                commit_files,
                                mark_key: None,
                            },
                        );
                    }
                }
            }
        }

        let mut entries: Vec<CombinedEntry> = entries.into_values().collect();

        for entry in &mut entries {
            entry.mark_key = self.compute_mark_key(entry);
        }

        entries
    }

    /// Computes how review marks for `entry` are keyed: [`CombinedMarkKey::Direct`] only when the combined diff is
    /// guaranteed to match one commit's file identically, and [`CombinedMarkKey::Group`] otherwise.
    fn compute_mark_key(&self, entry: &CombinedEntry) -> Option<CombinedMarkKey> {
        let net_file = match entry.kind {
            CombinedEntryKind::Net(index) => Some(&self.net_files[index]),
            CombinedEntryKind::NoNetChange => None,
        };

        if entry.commit_files.len() == 1
            && let Some(net) = net_file
            && net.path == entry.commit_files[0].path
            && DiffKey::of(&net.change) == entry.commit_files[0].key
        {
            return Some(CombinedMarkKey::Direct {
                commit: entry.commit_files[0].commit,
                path: entry.commit_files[0].path.clone(),
            });
        }

        let mut changes = entry
            .commit_files
            .iter()
            .map(|cf| self.commits[cf.commit].metadata.change_id.clone())
            .collect_vec();

        // When a file has no net change, has no traced commit files (e.g. a deleted path whose sole in-range history
        // was renamed away onto another path), had `entry.path` renamed away in the range (e.g. rename-away + recreate
        // + edit), or is a single-commit file whose combined diff key differs from that commit's diff, include every
        // commit touching or renaming away `entry.path` in the group key so coverage recomputes the same range on
        // restart without marking those commits as covered targets.
        let key_changed = net_file.is_none()
            || entry.commit_files.is_empty()
            || !self.renamed_away_for_path(&entry.path).is_empty()
            || (entry.commit_files.len() == 1
                && net_file.is_some_and(|net| DiffKey::of(&net.change) != entry.commit_files[0].key));

        if key_changed {
            for &(_, c) in self.commits_for_path(&entry.path) {
                changes.push(self.commits[c].metadata.change_id.clone());
            }

            for &(_, c) in self.renamed_away_for_path(&entry.path) {
                changes.push(self.commits[c].metadata.change_id.clone());
            }
        }

        // When the net file carries a cross-commit copy or rename from `source.path`, commits touching or renaming away
        // `source.path` (such as an older delete/rename before a recreate) affect `Stack::diff`'s match and diff key,
        // so include them in the group key.
        let net_source = net_file
            .and_then(|net| net.source.as_ref())
            .filter(|source| source.path != entry.path)
            .map(|source| &source.path);

        if let Some(source_path) = net_source {
            for &(_, c) in self.commits_for_path(source_path) {
                changes.push(self.commits[c].metadata.change_id.clone());
            }

            for &(_, c) in self.renamed_away_for_path(source_path) {
                changes.push(self.commits[c].metadata.change_id.clone());
            }
        }

        // Symmetrically, when a constituent commit copied or renamed `src -> path` but the combined diff no longer
        // carries `src` as its source (e.g. a later commit recreated `src`), include commits touching or renaming away
        // `src` in the group key.
        for cf in &entry.commit_files {
            if let Some(file) = self.file_at(cf.commit, &cf.path)
                && let Some(source) = file.source.as_ref().filter(|source| source.path != cf.path)
                && net_source != Some(&source.path)
            {
                for &(_, c) in self.commits_for_path(&source.path) {
                    changes.push(self.commits[c].metadata.change_id.clone());
                }

                for &(_, c) in self.renamed_away_for_path(&source.path) {
                    changes.push(self.commits[c].metadata.change_id.clone());
                }
            }
        }

        jujuba_review::ChangeGroup::new(changes).map(CombinedMarkKey::Group)
    }

    fn trace_net_file(&mut self, net_file: &'a ChangedFile) -> Vec<CommitFile> {
        let mut commit_files = Vec::new();
        // Maps `(commit, path)` to whether it was already explored with `consumes == true`.
        let mut visited: HashMap<(usize, &'a RepoPath), bool> = HashMap::new();
        let mut work = Vec::with_capacity(self.heads.len());

        for &head in &self.heads {
            self.push_from(&mut work, head, &net_file.path, true);
        }

        // In a non-linear merge where one branch renamed `a -> b`, another edited `a`, and the merge deleted `a`, `b`'s
        // net file carries `Rename(a)`; starting from `a` at the heads picks up the merge's deletion and the sibling
        // branch's edit. On a linear range, any commit touching `a` after a rename-away is an unrelated lifecycle.
        if !self.is_linear
            && let Some(source) = net_file
                .source
                .as_ref()
                .filter(|source| source.kind == CopyKind::Rename && source.path != net_file.path)
        {
            for &head in &self.heads {
                self.push_from(&mut work, head, &source.path, true);
            }
        }

        while let Some((c, path, consumes)) = work.pop() {
            if let Some(&prev_consumes) = visited.get(&(c, path))
                && (prev_consumes || !consumes)
            {
                continue;
            }

            visited.insert((c, path), consumes);

            if let Some(file) = self.file_at(c, path) {
                if consumes {
                    self.consumed.insert((c, &file.path));
                }

                commit_files.push(CommitFile {
                    commit: c,
                    path: file.path.clone(),
                    key: DiffKey::of(&file.change),
                });

                if let Some(source) = file.source.as_ref().filter(|source| source.path != *path) {
                    let next_consumes = consumes && source.kind == CopyKind::Rename;
                    self.push_parents(&mut work, c, &source.path, next_consumes);
                } else if matches!(file.change, FileChange::Added { .. }) {
                    // A fresh `Added` stops the walk on `path` so a recreated file doesn't claim history from before a
                    // rename-away; if the net diff itself detected a cross-commit copy/rename from another path (either
                    // starting at `net_file.path` or continuing past a delete+recreate barrier on a `Rename` source
                    // path), follow that source into the parents.
                    if let Some(source) = net_file.source.as_ref().filter(|source| {
                        (*path == net_file.path && source.path != *path)
                            || (source.kind == CopyKind::Rename && *path == source.path)
                    }) {
                        let next_consumes = consumes && source.kind == CopyKind::Rename;
                        self.push_parents(&mut work, c, &source.path, next_consumes);
                    }
                } else {
                    self.push_parents(&mut work, c, path, consumes);
                }
            } else if !self.is_renamed_away(c, path) {
                self.push_parents(&mut work, c, path, consumes);
            }
        }

        sort_dedup_commit_files(&mut commit_files);

        commit_files
    }

    /// Walks backward from an unconsumed `(start_commit, start_path)`. If a rename chain leads back to a path whose net
    /// entry is `FileChange::Deleted` (e.g. edit -> rename -> delete), returns that net file's index so the chain
    /// merges onto the deleted net file instead of spawning a separate `NoNetChange` entry.
    fn trace_unconsumed(&mut self, start_commit: usize, start_path: &'a RepoPath) -> (Vec<CommitFile>, Option<usize>) {
        let mut commit_files = Vec::new();
        let mut deleted_net_target = None;
        let mut visited: HashSet<(usize, &'a RepoPath)> = HashSet::new();
        let mut work = vec![(start_commit, start_path, ())];

        while let Some((c, path, ())) = work.pop() {
            if !visited.insert((c, path)) {
                continue;
            }

            if let Some(file) = self.file_at(c, path)
                && !self.consumed.contains(&(c, &file.path))
            {
                self.consumed.insert((c, &file.path));
                commit_files.push(CommitFile {
                    commit: c,
                    path: file.path.clone(),
                    key: DiffKey::of(&file.change),
                });

                if let Some(source) = file
                    .source
                    .as_ref()
                    .filter(|source| source.kind == CopyKind::Rename && source.path != *path)
                {
                    // Always update `deleted_net_target` as renames walk backward so multi-hop rename chains (`c -> b
                    // -> a`) attach to the origin `Deleted(a)` net entry rather than an intermediate deleted path.
                    if let Some(&net_idx) = self.net_index.get(&source.path)
                        && matches!(self.net_files[net_idx].change, FileChange::Deleted { .. })
                    {
                        deleted_net_target = Some(net_idx);
                    }

                    self.push_parents(&mut work, c, &source.path, ());
                } else if !matches!(file.change, FileChange::Added { .. }) {
                    self.push_parents(&mut work, c, path, ());
                }
            } else if !self.is_renamed_away(c, path) {
                self.push_parents(&mut work, c, path, ());
            }
        }

        (commit_files, deleted_net_target)
    }
}

fn sort_dedup_commit_files(commit_files: &mut Vec<CommitFile>) {
    commit_files.sort_unstable_by(|a, b| a.commit.cmp(&b.commit).then(a.path.cmp(&b.path)));
    commit_files.dedup_by(|a, b| a.commit == b.commit && a.path == b.path);
}
