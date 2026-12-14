//! The documents that a worker lists, which the files and diff panes show instead of the stack's document: the combined
//! document of several commits, and that of an evolution entry of a commit. [`Documents`] holds each by the
//! [`DocumentKey`] that a selection names, so a selection only names its document by key, and finds the document here.
//!
//! The combined document of several commits has one commit that stands for them, with the files that the commits change
//! together, from the merge of their parents outside the range to the merge of their heads. It has no descriptions,
//! since each description belongs to its own commit, whose document shows it. Marks belong to one commit each, and the
//! hunks and lines of a file's combined diff belong to no one commit. So `r` marks what the files pane selects, a file
//! in every commit that changes it, and not the diff pane's hunks and lines, where it doesn't apply. `cc` writes a
//! comment on the range: on a file as a whole, or on text of the versions that the combined diff shows. A file shows
//! the progress of its hunks in the commits that change it.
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
    collections::HashMap,
    iter,
    ops::RangeInclusive,
    sync::{Arc, Weak},
};

use itertools::{Either, Itertools as _};
use model::{ChangeId, HunkId, RepoPath};
use outline::{Level, Node};
use repo::{BackendError, ChangedFile, EntryId, EvolutionEntry, Stack};

use crate::{
    app::{
        App, CommitRange, Depth, Effect, Inside, Nodes, Selection, Taken,
        document::Document,
        progress::CommitProgress,
        stack::{DiffRequests, file_models},
    },
    commits::{
        CombinedFile, CommitDetails, CommitFile, CommitModel, DescriptionLines, DescriptionModel, DiffError, DiffKey,
        DiffState, FileModel, HunkCommits, Revision,
    },
    content::{DiffShape, PreparedDiff, SizeLimits},
};

/// The documents that a worker lists.
#[derive(Default)]
pub(crate) struct Documents {
    listed: Vec<ListedDocument>,
}

impl Documents {
    /// The documents, with what the worker listed of them.
    pub(super) fn listed(&self) -> &[ListedDocument] {
        &self.listed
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

    /// The progress of a range of several commits, with the revisions of the model and of the stack's progress that it
    /// counts.
    progress: Option<(Revision, Revision, CommitProgress)>,
}

impl ListedDocument {
    /// The progress of the range of several commits that the document shows.
    pub(crate) fn progress(&self) -> Option<&CommitProgress> {
        self.progress.as_ref().map(|(_, _, progress)| progress)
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
    last: usize,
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
    Combined(Vec<ChangedFile>),

    Interdiff(ListedInterdiff),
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
    pub(crate) fn new(interdiff: repo::Interdiff, limits: SizeLimits) -> Self {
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
    Interdiff(repo::Interdiff),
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
        let prefetched = self.prefetched_entries();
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
            (DocumentKey::Combined(range), ListedFiles::Combined(files)) => {
                let Some(mut model) = listed.document.commits.pop() else {
                    return Taken::Dropped;
                };

                // The workers order diffs by their commit's distance from the focus, so the range's files count as its
                // newest commit's.
                let models = file_models(
                    model.files(),
                    &files,
                    &mut DiffRequests {
                        commit: range.first,
                        requested: &mut stack.requested,
                        new: &mut requests,
                    },
                );
                let changed = ChangedPaths::new(&self.stack_document.commits[range.first..=range.last]);
                let combined_files = files
                    .iter()
                    .map(|file| CombinedFile {
                        commit_files: changed.commit_files(file),
                        hunk_commits: HunkCommits::Unknown,
                    })
                    .collect();
                model.set_combined_files(models, combined_files);
                listed.document.set_commits(vec![model]);
                // A stack reload in the same batch can carry these files before the next refresh counts them.
                listed.progress = None;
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
        for listed in &mut self.documents.listed {
            listed.document.set_diff(key, result);
        }
    }

    /// Builds the trees and the layouts of the documents, and counts the progress of a range of several commits again
    /// when it or the progress of the stack changed, and returns whether it rebuilt a tree. Only the documents of
    /// ranges show comments and progress, because the files of an interdiff belong to no commit of the stack.
    pub(super) fn refresh_documents(&mut self) -> bool {
        let split = self.diff_layout_mode();
        let stack_progress = self.progress.revision();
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
                .is_some_and(|(revision, counted, _)| *revision == model.revision() && *counted == stack_progress);

            if !is_current {
                let progress = CommitProgress::combined(model, &self.progress, range.first, commits);
                listed.progress = Some((model.revision(), stack_progress, progress));
            }
        }

        rebuilt
    }

    /// For each file of a combined document that more than one commit changes, asks a worker to trace the commits that
    /// changed each of its hunks, once the file's diff and the diffs of its commit files are ready. A file that one
    /// commit changes needs no tracing, because that commit changed all of its hunks.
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
                .filter(|(_, (_, combined_file))| {
                    combined_file.commit_files.len() > 1 && matches!(combined_file.hunk_commits, HunkCommits::Unknown)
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

    /// The entries of the stack's document that the files selected inside a range of several commits stand for, which
    /// `r` marks: a file in every selected commit that changes it, also under an earlier name. `None` while the
    /// selected entries aren't found.
    pub(super) fn entries_in_commits(&self) -> Option<Vec<Node<'_, HunkId>>> {
        let scope = self.scope(&self.selection)?;
        let tree = &scope.document.tree;
        let nodes = self.selection.nodes().filter(|nodes| nodes.is_in(tree))?;
        let listed = scope.listed?;
        let (DocumentKey::Combined(range), Loading::Listed) = (&listed.key, &listed.loading) else {
            return None;
        };

        let mut entries = Vec::new();
        for entry in nodes.nodes(tree) {
            self.push_combined_entry_nodes(scope.document, range.first, entry, &mut entries);
        }

        Some(entries)
    }

    /// Pushes the stack entry nodes that `entry` (an entry of the combined document `document`, starting at stack
    /// commit `first`) stands for: the file in every commit of the range that changes it, also under an earlier name.
    pub(super) fn push_combined_entry_nodes<'a>(
        &'a self,
        document: &'a Document,
        first: usize,
        entry: Node<'_, HunkId>,
        out: &mut Vec<Node<'a, HunkId>>,
    ) {
        let Some(combined_files) = document.commits.first().and_then(CommitModel::combined_files) else {
            return;
        };
        let Some(combined_file) = combined_files.get(entry.index_in_parent()) else {
            return;
        };

        for commit_file in &combined_file.commit_files {
            let index = first + commit_file.commit;
            let Some(commit) = self.commits().get(index) else {
                continue;
            };
            let Ok(file) = commit.files().binary_search_by(|file| file.path.cmp(&commit_file.path)) else {
                continue;
            };
            if let Some(node) = self
                .stack_document
                .tree
                .root()
                .child(index)
                .and_then(|c| c.child(commit.file_entry(file)))
            {
                out.push(node);
            }
        }
    }

    /// Moves the selection inside a range of several commits to the first entry after the selection that isn't
    /// reviewed, and returns whether there is one.
    pub(super) fn go_to_next_unreviewed_in_combined(&mut self) -> bool {
        let Some(scope) = self.scope(&self.selection) else {
            return false;
        };
        let tree = &scope.document.tree;
        let (Some(listed), Some(nodes)) = (scope.listed, self.selection.nodes().filter(|nodes| nodes.is_in(tree)))
        else {
            return false;
        };
        let Some(last) = nodes.nodes(tree).last() else {
            return false;
        };

        let progress = listed.progress();
        let is_left = |entry: &Node<'_, HunkId>| {
            progress
                .and_then(|progress| progress.entry(entry.index_in_parent()))
                .is_none_or(|progress| !progress.is_complete())
        };
        let Some(next) = last.following(Level::Entry).find(is_left) else {
            return false;
        };
        let inside = Inside {
            files: Nodes::Found(outline::Selection::node(next)),
            diff: None,
        };
        self.selection = self.selection.with_inside(Some(inside), Depth::Files);

        true
    }

    /// The documents of the evolution entries that a key may show next: the entries before and after the one that the
    /// selection names, around the ends, and the newest entry of the commit that the selection rests on outside lists,
    /// once the app keeps its evolution.
    fn prefetched_entries(&self) -> Vec<DocumentKey> {
        let Some(change) = self
            .selection
            .commits()
            .filter(|commits| commits.is_one())
            .map(CommitRange::head)
        else {
            return Vec::new();
        };
        let Some(evolution) = self.evolutions.get(change) else {
            return Vec::new();
        };
        let Some(entries) = &evolution.entries else {
            return Vec::new();
        };
        let indices = match self.selection.entry() {
            Some(version) => {
                let Some((index, _)) = evolution.entry(version) else {
                    return Vec::new();
                };

                let count = entries.len();
                // With two entries, both neighbours are the other entry, and `dedup` drops the second, which follows
                // it.
                Either::Left(
                    [(index + count - 1) % count, (index + 1) % count]
                        .into_iter()
                        .filter(move |&neighbour| neighbour != index)
                        .dedup(),
                )
            }
            None if self.list().is_none() && !entries.is_empty() => Either::Right(iter::once(0)),
            None => return Vec::new(),
        };

        indices
            .into_iter()
            .map(|index| DocumentKey::Entry {
                change: change.clone(),
                entry: entries[index].id().clone(),
            })
            .collect()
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

/// The files that the commits of a selection change, by path, which find the files of the commits that a file of the
/// selection stands for without searching every commit for every file.
struct ChangedPaths<'a> {
    /// The commits that change each path, by their index among the selected commits, newest first, with the file.
    by_path: HashMap<&'a RepoPath, Vec<(usize, &'a FileModel)>>,
}

impl<'a> ChangedPaths<'a> {
    /// The files of `commits`, newest first, by path and index within the range.
    fn new(commits: &'a [CommitModel]) -> Self {
        let mut by_path: HashMap<&RepoPath, Vec<_>> = HashMap::new();
        for (index, commit) in commits.iter().enumerate() {
            for file in commit.files() {
                by_path.entry(&file.path).or_default().push((index, file));
            }
        }

        Self { by_path }
    }

    /// The files of the selected commits that `file`, a file that they change together, stands for, newest first:
    /// the file in each commit that changes it, under the path that it has in that commit, which a rename changes for
    /// the commits before it.
    fn commit_files(&self, file: &ChangedFile) -> Vec<CommitFile> {
        let mut commit_files = Vec::new();
        let (mut path, mut after) = (&file.path, 0);

        'paths: loop {
            for &(commit, model) in self.by_path.get(path).map_or(&[][..], Vec::as_slice) {
                if commit < after {
                    continue;
                }

                commit_files.push(CommitFile {
                    commit,
                    path: path.clone(),
                    key: model.key.clone(),
                });
                after = commit + 1;
                // The commits before a rename change the file under its earlier name.
                if let Some(source) = model.copy_source.as_ref().filter(|source| source.path != *path) {
                    path = &source.path;
                    continue 'paths;
                }
            }
            break;
        }

        commit_files
    }
}
