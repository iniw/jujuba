//! The commits under review as the app models them: their descriptions and files, the shapes of the diffs that the
//! workers prepared so far, and how a commit adds itself to the review tree.

use std::{
    collections::HashMap,
    iter,
    ops::{Range, RangeInclusive},
    slice,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
};

use jujuba_diff::RowKind;
use jujuba_model::{ChangeId, HunkId, LineNumber, RepoPath, Side};
use jujuba_outline::{Level, LineKey, Node, TreeBuilder};
use jujuba_repo::{CopySource, FileVersion};
use jujuba_review::DescriptionHash;

use crate::content::{DescriptionDiff, DiffShape, PreparedDiff, ShapeBody, SizeLimits};

#[cfg(test)]
mod tests;

/// A commit as a document shows it: a commit of the stack, the files that an evolution entry changed, or a selection of
/// several commits, which shows as one commit with the files that they change together.
#[derive(Debug)]
pub struct CommitModel {
    /// The change of the commit, or of the newest commit of a selection.
    pub change: ChangeId,

    /// What the model holds besides its files, for one commit or for a range of several.
    kind: ModelKind,

    pub details: CommitDetails,

    /// The files that the commit changes, in path order. Each change of the files, through
    /// [`files_mut`](Self::files_mut) or [`set_combined_files`](Self::set_combined_files), changes `revision` too,
    /// except for the full diffs, from which nothing is derived.
    files: Vec<FileModel>,

    /// A number that changes whenever the files change, such as when a diff arrives, so that what the app derives from
    /// the commit, such as its nodes in the review tree, can be kept until the number changes.
    revision: Revision,

    /// The running sums of the lines that the entries add and remove, as far as their diffs are ready. The element at
    /// `i` holds the sums of the entries before entry `i`, and the last element those of all entries. The first call of
    /// [`entries_line_counts`](Self::entries_line_counts) after a change of the files computes them.
    line_sums: OnceLock<Vec<(u32, u32)>>,

    /// Whether any file in `files` currently has [`DiffState::Pending`], cached until [`touch`](Self::touch).
    has_pending_diffs: OnceLock<bool>,
}

impl CommitModel {
    /// The commit `change`, with its description and its files. A line of the description longer than
    /// [`SizeLimits::tokenized_line`] has no tokens.
    pub fn new(
        change: ChangeId,
        description: &str,
        details: CommitDetails,
        files: Vec<FileModel>,
        limits: SizeLimits,
    ) -> Self {
        let description = DescriptionModel::new(description, DescriptionLines::text(description, limits));

        Self::with_description(change, description, details, files)
    }

    /// The commit of `description`, with its files.
    pub fn with_description(
        change: ChangeId,
        description: DescriptionModel,
        details: CommitDetails,
        files: Vec<FileModel>,
    ) -> Self {
        Self {
            change,
            kind: ModelKind::Commit(Some(description)),
            details,
            files,
            revision: Revision::next(),
            line_sums: OnceLock::new(),
            has_pending_diffs: OnceLock::new(),
        }
    }

    /// A placeholder for one commit whose interdiff files a worker is listing, with no description or files yet so the
    /// review tree still holds the commit node while [`Document::has_entries`](crate::app::Document::has_entries) stays
    /// false.
    pub fn listing(change: ChangeId) -> Self {
        Self {
            change,
            kind: ModelKind::Commit(None),
            details: CommitDetails::default(),
            files: Vec::new(),
            revision: Revision::next(),
            line_sums: OnceLock::new(),
            has_pending_diffs: OnceLock::new(),
        }
    }

    /// The combined diff of several commits, `changes`, newest first, which shows as one commit, its newest, with the
    /// files that the commits change together, and what it keeps of each of them, `combined_files`.
    pub fn combined(
        first: usize,
        changes: Vec<ChangeId>,
        files: Vec<FileModel>,
        combined_files: Vec<CombinedFile>,
    ) -> Self {
        Self {
            change: changes[0].clone(),
            kind: ModelKind::Combined {
                first,
                changes,
                files: combined_files,
                source_paths: OnceLock::new(),
            },
            details: CommitDetails::default(),
            files,
            revision: Revision::next(),
            line_sums: OnceLock::new(),
            has_pending_diffs: OnceLock::new(),
        }
    }

    /// Whether the model is the combined diff of several commits.
    pub fn is_combined(&self) -> bool {
        matches!(self.kind, ModelKind::Combined { .. })
    }

    /// The index of the file that stands for `path` in the newest commit at `indices` that changes it. The indices
    /// are relative to the first commit that this model stands for. One commit's file is the one at `path`.
    pub fn file_of(&self, indices: RangeInclusive<usize>, path: &RepoPath) -> Option<usize> {
        let ModelKind::Combined {
            files, source_paths, ..
        } = &self.kind
        else {
            return self.files().binary_search_by(|file| file.path.cmp(path)).ok();
        };

        let paths = source_paths.get_or_init(|| {
            let mut paths: HashMap<RepoPath, Vec<(usize, usize)>> = HashMap::new();
            for (index, file) in files.iter().enumerate() {
                for source in &file.commit_files {
                    paths
                        .entry(source.path.clone())
                        .or_default()
                        .push((source.commit, index));
                }
            }

            for sources in paths.values_mut() {
                sources.sort_unstable();
            }

            paths
        });
        let sources = paths.get(path)?;
        let (commit, index) = *sources.get(sources.partition_point(|(commit, _)| commit < indices.start()))?;

        indices.contains(&commit).then_some(index)
    }

    /// The stack index of the newest commit of a combined diff.
    pub fn combined_first(&self) -> Option<usize> {
        match &self.kind {
            ModelKind::Commit(_) => None,
            ModelKind::Combined { first, .. } => Some(*first),
        }
    }

    /// For a combined diff, what it keeps of each of its files, by the index of the file.
    pub fn combined_files(&self) -> Option<&[CombinedFile]> {
        match &self.kind {
            ModelKind::Commit(_) => None,
            ModelKind::Combined { files, .. } => Some(files),
        }
    }

    /// The files of a combined diff, and what it keeps of them.
    pub fn into_combined_files(self) -> (Vec<FileModel>, Vec<CombinedFile>) {
        let combined_files = match self.kind {
            ModelKind::Commit(_) => Vec::new(),
            ModelKind::Combined { files, .. } => files,
        };

        (self.files, combined_files)
    }

    /// Replaces the files of a combined diff with `files`, and what it keeps of them with `combined_files`. A file
    /// whose diff and whose commit files' diffs have the same versions as before keeps what the app knew of the commits
    /// of its hunks. The model gets a new revision, as with [`files_mut`](Self::files_mut).
    pub fn set_combined_files(&mut self, files: Vec<FileModel>, mut combined_files: Vec<CombinedFile>) {
        let ModelKind::Combined {
            files: old_combined_files,
            source_paths,
            ..
        } = &mut self.kind
        else {
            panic!("only a combined diff has combined files");
        };
        for (file, combined_file) in files.iter().zip(&mut combined_files) {
            let Ok(old) = self.files.binary_search_by(|old| old.path.cmp(&file.path)) else {
                continue;
            };
            let old_combined_file = &old_combined_files[old];

            if combined_file
                .versions(file)
                .eq(old_combined_file.versions(&self.files[old]))
            {
                combined_file.hunk_commits = old_combined_file.hunk_commits.clone();
            }
        }

        *old_combined_files = combined_files;
        source_paths.take();
        self.files = files;
        self.touch();
    }

    /// Sets what the app knows of the commits that changed each hunk of the file at index `file` of a range of several
    /// commits. The revision stays, because nothing is derived from them.
    pub fn set_hunk_commits(&mut self, file: usize, hunk_commits: HunkCommits) {
        if let ModelKind::Combined { files, .. } = &mut self.kind
            && let Some(combined_file) = files.get_mut(file)
        {
            combined_file.hunk_commits = hunk_commits;
        }
    }

    /// The changes of the commits that the model stands for, newest first.
    pub fn changes(&self) -> &[ChangeId] {
        match &self.kind {
            ModelKind::Commit(_) => slice::from_ref(&self.change),
            ModelKind::Combined { changes, .. } => changes,
        }
    }

    /// The description that the commit shows before its files, or `None` for a combined diff or a listing interdiff.
    pub fn description(&self) -> Option<&DescriptionModel> {
        match &self.kind {
            ModelKind::Commit(description) => description.as_ref(),
            ModelKind::Combined { .. } => None,
        }
    }

    /// The first line of the commit's description, or nothing for a combined diff.
    pub fn title(&self) -> &str {
        self.description().map_or("", DescriptionModel::title)
    }

    /// The index among the commit's entries of its first file, since the files come after the description.
    pub fn first_file_entry(&self) -> usize {
        usize::from(self.description().is_some())
    }

    /// The index among the commit's entries of its file at index `file`.
    pub fn file_entry(&self, file: usize) -> usize {
        self.first_file_entry() + file
    }

    /// What the entry at `entry` of the commit is: the description, or a file after it.
    pub fn entry(&self, entry: usize) -> Option<Entry<'_>> {
        match (entry.checked_sub(self.first_file_entry()), self.description()) {
            (None, Some(description)) => Some(Entry::Description(description)),
            (Some(file), _) => self.files.get(file).map(Entry::File),
            (None, None) => None,
        }
    }

    /// The files that the commit changes, in path order.
    pub fn files(&self) -> &[FileModel] {
        &self.files
    }

    /// The index and model of the file at `path`, if this commit changes it.
    pub fn file(&self, path: &RepoPath) -> Option<(usize, &FileModel)> {
        let index = self.files.binary_search_by(|file| file.path.cmp(path)).ok()?;

        Some((index, &self.files[index]))
    }

    /// The files that the commit changes, to change them. The model gets a new revision, so that what the app derived
    /// from the files is derived again.
    pub fn files_mut(&mut self) -> &mut Vec<FileModel> {
        self.touch();

        &mut self.files
    }

    /// The number that changes whenever the files change.
    pub fn revision(&self) -> Revision {
        self.revision
    }

    /// Whether any file of this commit currently has [`DiffState::Pending`], cached until the files change.
    pub fn has_pending_diffs(&self) -> bool {
        *self
            .has_pending_diffs
            .get_or_init(|| self.files.iter().any(|file| matches!(file.diff, DiffState::Pending)))
    }

    /// The version of this commit that a mark records, or `None` if it has no version or currently shows an outdated
    /// diff from an earlier stack.
    pub fn current_version(&self) -> Option<&jujuba_review::ReviewedVersion> {
        let version = self.details.version.as_ref()?;
        let shows_outdated = self
            .files()
            .iter()
            .any(|file| matches!(file.diff, DiffState::Outdated { .. }));

        (!shows_outdated).then_some(version)
    }

    /// The lines that the diffs of the files add and remove, as far as the diffs are ready, and in an interdiff, the
    /// lines that the diff of the description adds and removes.
    pub fn line_counts(&self) -> (u32, u32) {
        self.entries_line_counts(0..self.file_entry(self.files.len()))
    }

    /// The lines that the entries at the indices `entries` add and remove, as far as their diffs are ready, in a time
    /// that doesn't grow with the number of entries.
    pub fn entries_line_counts(&self, entries: Range<usize>) -> (u32, u32) {
        let sums = self.line_sums.get_or_init(|| {
            let counts = (0..self.file_entry(self.files.len())).map(|entry| self.entry_line_counts(entry));
            let sums = counts.scan((0, 0), |(added, removed), (more, fewer)| {
                (*added, *removed) = (*added + more, *removed + fewer);

                Some((*added, *removed))
            });

            iter::once((0, 0)).chain(sums).collect()
        });
        let ((added_before, removed_before), (added, removed)) = (sums[entries.start], sums[entries.end]);

        (added - added_before, removed - removed_before)
    }

    /// Keeps the full diffs of `diffs`, by their versions, for drawing, in each file with those versions whose diff is
    /// ready. Nothing derives from the full diffs, so the revision stays.
    pub fn keep_full_diffs(&mut self, diffs: &HashMap<&DiffKey, &Arc<PreparedDiff>>) {
        for file in &mut self.files {
            if matches!(file.diff, DiffState::Ready(_))
                && let Some(&diff) = diffs.get(&file.key)
            {
                file.full = Some(diff.clone());
            }
        }
    }

    /// Drops the full diffs of the files, once the commit is far from the selected commit. The revision stays, as for
    /// [`keep_full_diffs`](Self::keep_full_diffs).
    pub fn drop_full_diffs(&mut self) {
        for file in &mut self.files {
            file.full = None;
        }
    }

    /// Adds the commit to the review tree: its description, with one hunk that holds its lines, then its files, with
    /// the hunks of the files whose diff is ready, their rows as lines and the words of the rows as tokens.
    ///
    /// A context row is keyed by its line on the new side. A description without lines and a file without hunks of
    /// text have one hunk with one line, which stands for the whole description or file. A description's hunk is keyed
    /// by the description's hash. An executable-bit change alongside text gets its own hunk with one line so the
    /// user can select and mark it separately.
    pub fn add_to(&self, tree: &mut TreeBuilder<HunkId>) {
        let mut commit = tree.commit(self.change.clone());

        if let Some(model) = self.description() {
            let mut hunk = commit.description(self.change.clone(), u128::from(model.hash));

            match &model.lines {
                DescriptionLines::Text { token_counts, .. } if !token_counts.is_empty() => {
                    for (index, &token_count) in token_counts.iter().enumerate() {
                        hunk.line(LineKey {
                            side: Side::New,
                            number: LineNumber::from_index(offset(index)),
                        })
                        .tokens(token_count);
                    }
                }
                DescriptionLines::Diff(diff) => {
                    for (row, &token_count) in diff.hunk().rows().zip(&diff.token_counts) {
                        hunk.line(line_key(row.kind)).tokens(token_count);
                    }
                }
                DescriptionLines::Text { .. } | DescriptionLines::Unchanged => {
                    hunk.line(LineKey {
                        side: Side::New,
                        number: LineNumber::from_index(0),
                    });
                }
            }
        }

        let mut files = commit.files();
        for file in &self.files {
            let mut file_builder = files.file(file.path.clone());
            let Some(shape) = file.diff.shape() else {
                continue;
            };

            match &shape.body {
                ShapeBody::Text(text) => {
                    for hunk in &text.hunks {
                        let mut hunk_builder = file_builder.hunk(hunk.id);
                        let token_counts = &text.token_counts[hunk.rows.start as usize..hunk.rows.end as usize];

                        for (kind, &token_count) in text.row_kinds(hunk).zip(token_counts) {
                            hunk_builder.line(line_key(kind)).tokens(token_count);
                        }
                    }

                    if let Some((_, mode)) = shape.mode_hunk() {
                        file_builder.hunk(mode.id()).line(LineKey {
                            side: Side::New,
                            number: LineNumber::from_index(0),
                        });
                    }
                }
                ShapeBody::Whole { hunk, .. } => {
                    file_builder.hunk(*hunk).line(LineKey {
                        side: Side::New,
                        number: LineNumber::from_index(0),
                    });
                }
            }
        }
    }

    /// The lines that the entry at `index` of the entries adds and removes, as far as its diff is ready.
    fn entry_line_counts(&self, index: usize) -> (u32, u32) {
        match self.entry(index) {
            Some(Entry::Description(description)) => match &description.lines {
                DescriptionLines::Diff(diff) => diff.line_counts(),
                DescriptionLines::Text { .. } | DescriptionLines::Unchanged => (0, 0),
            },
            Some(Entry::File(file)) => match file.diff.shape().map(|shape| &shape.body) {
                Some(ShapeBody::Text(text)) => (text.added_lines, text.removed_lines),
                Some(ShapeBody::Whole { .. }) | None => (0, 0),
            },
            None => (0, 0),
        }
    }

    /// Gives the model a new revision, and drops what it counted of its files, before a change of the files.
    fn touch(&mut self) {
        self.revision = Revision::next();
        self.line_sums = OnceLock::new();
        self.has_pending_diffs = OnceLock::new();
    }
}

/// A description that a commit shows, which is an entry of the commit.
#[derive(Debug)]
pub struct DescriptionModel {
    pub text: Arc<str>,
    pub hash: DescriptionHash,

    /// The lines of the description's entry.
    pub lines: DescriptionLines,
}

impl DescriptionModel {
    /// The description `text`, whose entry has `lines`.
    pub fn new(text: &str, lines: DescriptionLines) -> Self {
        Self {
            text: text.into(),
            hash: DescriptionHash::of(text),
            lines,
        }
    }

    /// Whether the change has no description, so that its entry shows a placeholder, which is nothing to review: its
    /// hunk counts towards no progress, and `r` doesn't mark it.
    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// The first line of the description.
    pub fn title(&self) -> &str {
        self.text.lines().next().unwrap_or_default()
    }

    /// The text of the line at `index` of the description's entry, or nothing if the entry has fewer lines.
    pub fn line(&self, index: usize) -> &str {
        match &self.lines {
            DescriptionLines::Text { ranges, .. } => ranges
                .get(index)
                .map_or("", |range| &self.text[range.start as usize..range.end as usize]),
            DescriptionLines::Diff(diff) => diff.hunk().row(index).map_or("", |row| row.text),
            DescriptionLines::Unchanged => "",
        }
    }
}

/// The lines of a description's entry, as the review tree and the diff pane show them.
#[derive(Debug)]
pub enum DescriptionLines {
    /// The lines of the description.
    Text {
        /// The byte range of each line, without its line ending.
        ranges: Vec<Range<u32>>,

        /// The number of tokens of each line.
        token_counts: Vec<u32>,
    },

    /// In an interdiff, the change of the description from the one before the evolution entry, as the rows of its
    /// diff.
    Diff(Box<DescriptionDiff>),

    /// In an interdiff, a description that the evolution entry didn't change, which has no lines and shows as one row,
    /// so that it doesn't stand out from the changed files around it.
    Unchanged,
}

impl DescriptionLines {
    /// The lines of `description`. A line longer than [`SizeLimits::tokenized_line`] has no tokens.
    pub fn text(description: &str, limits: SizeLimits) -> Self {
        let (ranges, token_counts) = description
            .lines()
            .map(|line| {
                let start = line.as_ptr() as usize - description.as_ptr() as usize;

                (
                    offset(start)..offset(start + line.len()),
                    limits.token_count(line).unwrap_or(0),
                )
            })
            .unzip();

        Self::Text { ranges, token_counts }
    }

    /// The lines that an interdiff shows of the description `new`, which the evolution entry changed from `old`: the
    /// rows of the diff, or none if the entry left the description as it was. When the diff shows no change, as when
    /// only a final newline differs, or fails, they are the lines of `new`.
    pub fn change(old: &str, new: &str, limits: SizeLimits) -> Self {
        if old == new {
            return Self::Unchanged;
        }

        DescriptionDiff::new(old, new, limits)
            .map_or_else(|| Self::text(new, limits), |diff| Self::Diff(Box::new(diff)))
    }

    /// The number of lines.
    pub fn len(&self) -> usize {
        match self {
            Self::Text { ranges, .. } => ranges.len(),
            Self::Diff(diff) => diff.token_counts.len(),
            Self::Unchanged => 0,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// What the stack pane and the files pane's header show about a commit, besides its description.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CommitDetails {
    /// When the author wrote the commit, whose age the files pane's header shows.
    pub authored: Option<jiff::Timestamp>,

    /// The length of the shortest prefix of the change ID that names the commit, which the panes highlight.
    pub change_id_prefix_len: usize,

    pub is_working_copy: bool,

    /// The version of the commit that a mark records as the one that the user reviewed: the trees and the description
    /// that the stack shows, as [`jujuba_repo::ReviewedCommit::encode`] encodes them. The documents of a range of several
    /// commits and of a version of a commit have none.
    pub version: Option<jujuba_review::ReviewedVersion>,
}

/// A file that a commit changes.
#[derive(Debug)]
pub struct FileModel {
    pub path: RepoPath,
    pub status: FileStatus,

    /// The versions that the file's diff compares.
    pub key: DiffKey,

    pub diff: DiffState,

    /// The full diff of the shape that `diff` holds, while the file's commit is near the selected commit.
    pub full: Option<Arc<PreparedDiff>>,

    /// Where the file comes from, if its commit copies or renames it.
    pub copy_source: Option<CopySource>,
}

impl FileModel {
    /// Whether the diff shows lines of the file's text, which a comment can be on. A file whose diff shows it as a
    /// whole, such as a binary file, or whose diff isn't known, only has comments on the whole file.
    pub fn shows_text(&self) -> bool {
        matches!(self.diff.shape().map(|shape| &shape.body), Some(ShapeBody::Text(_)))
    }

    /// The versions of the diff that the file shows: its own, or those of the outdated diff that it shows until its
    /// own is ready. The full diff and the highlights of the rows that the pane draws belong to them.
    pub fn shown_key(&self) -> &DiffKey {
        match &self.diff {
            DiffState::Outdated { key, .. } => key,
            DiffState::Pending | DiffState::Ready(_) | DiffState::Failed(_) => &self.key,
        }
    }

    /// Whether the file's commit copies or renames it and leaves its content as it was.
    pub fn is_copy_without_changes(&self) -> bool {
        self.copy_source.is_some() && self.key.before == self.key.after
    }

    /// The IDs of the file's hunks, or `None` while its diff isn't known.
    pub fn hunk_ids(&self) -> Option<impl Iterator<Item = HunkId> + '_> {
        self.diff.shape().map(DiffShape::hunk_ids)
    }
}

/// How a commit changes a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileStatus {
    Added,
    Deleted,
    Modified,

    /// In a combined diff, a file whose changes across the selected commits cancel out (`before == after`).
    Unchanged,
}

/// The two versions of a file that a diff compares, which identify the diff: diffs of the same versions are the same.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct DiffKey {
    /// The version before the change, or `None` if the change added the file.
    pub before: Option<FileVersion>,

    /// The version after the change, or `None` if the change deleted the file.
    pub after: Option<FileVersion>,
}

/// Whether the diff of a file is ready.
#[derive(Clone, Debug)]
pub enum DiffState {
    /// A worker is preparing the diff.
    Pending,

    Ready(Arc<DiffShape>),

    /// A worker is preparing the diff of the file's current versions, and this is the diff of its versions in the
    /// previous stack, which the app shows meanwhile, so that the tree keeps the file's hunks and the selection and
    /// the scroll stay where they are.
    Outdated {
        shape: Arc<DiffShape>,

        /// The versions of the outdated diff, which the highlights of its rows belong to.
        key: DiffKey,
    },

    Failed(Arc<DiffError>),
}

impl DiffState {
    /// The shape of the diff that the app shows: the current one, or the outdated one until the current one is ready.
    pub fn shape(&self) -> Option<&DiffShape> {
        match self {
            Self::Ready(shape) | Self::Outdated { shape, .. } => Some(shape),
            Self::Pending | Self::Failed(_) => None,
        }
    }

    /// The shape of the diff of the file's current versions, if it is ready.
    pub fn current(&self) -> Option<&DiffShape> {
        match self {
            Self::Ready(shape) => Some(shape),
            Self::Pending | Self::Outdated { .. } | Self::Failed(_) => None,
        }
    }
}

/// Why a worker failed to prepare a diff.
#[derive(Debug, thiserror::Error)]
pub enum DiffError {
    #[error("Failed to read the file")]
    Read(#[from] jujuba_repo::ReadError),

    #[error("The diff failed")]
    Panicked,
}

/// How a file of a combined diff reads and writes review marks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CombinedMarkKey {
    /// The combined diff is identical to one commit's diff (`commit_files.len() == 1`, not [`FileStatus::Unchanged`],
    /// and both path and [`DiffKey`] match), so marks read and write that commit's normal per-commit marks directly.
    Direct { commit: usize, path: RepoPath },

    /// All other combined files (multiple touching commits, divergent copies sharing one `ChangeId`, cancelled-out
    /// files, or a cross-commit copy/rename whose combined diff key differs from the single commit's) read and write
    /// combined marks under this canonical [`ChangeGroup`](jujuba_review::ChangeGroup).
    Group(jujuba_review::ChangeGroup),
}

/// What a combined diff keeps of one of its files besides the file's model: the files of the selected
/// commits that it stands for, how its review marks are keyed, and the commits that changed each of its hunks.
#[derive(Debug)]
pub struct CombinedFile {
    /// The files of the selected commits that the file stands for, newest first: the file in each commit that changes
    /// it.
    pub commit_files: Vec<CommitFile>,

    /// How review marks for this combined file are read and written, precomputed when the combined document is built.
    pub mark_key: Option<CombinedMarkKey>,

    pub hunk_commits: HunkCommits,
}

impl CombinedFile {
    /// The versions of the diffs that the commits of the hunks of `file`, the file of the range, are traced through:
    /// those of `file`, then those of its commit files.
    pub fn versions<'a>(&'a self, file: &'a FileModel) -> impl Iterator<Item = &'a DiffKey> {
        iter::once(&file.key).chain(self.commit_files.iter().map(|file| &file.key))
    }
}

/// A file of a selected commit that a file of a combined diff stands for.
#[derive(Clone, Debug)]
pub struct CommitFile {
    /// The index of the commit relative to the start of the combined diff's range.
    pub commit: usize,

    /// The path of the file in the commit.
    pub path: RepoPath,

    /// The versions that the commit's diff of the file compares.
    pub key: DiffKey,
}

/// What the app knows of the commits that changed each hunk of a file of a combined diff, which a worker traces through
/// the diffs of the file in the range and in each of its commit files, as [`DiffShape::hunk_commits`] describes.
#[derive(Clone, Debug)]
pub enum HunkCommits {
    /// Nothing, until the diffs are ready.
    Unknown,

    /// A worker traces them.
    Tracing,

    /// The indices among the file's commit files of the commits that changed each hunk, by the index of the hunk.
    Traced(Arc<[Vec<usize>]>),
}

/// A number that identifies a version of a [`CommitModel`]. Each new number is larger than all before it, so two models
/// with the same number are the same.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Revision(u64);

impl Revision {
    pub fn next() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);

        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

/// A new revision, unlike any before it.
impl Default for Revision {
    fn default() -> Self {
        Self::next()
    }
}

/// An entry of a commit.
#[derive(Clone, Copy, Debug)]
pub enum Entry<'a> {
    Description(&'a DescriptionModel),

    File(&'a FileModel),
}

/// The commit and the file of `node`, a node of the review tree of `commits` at or below a file's entry.
pub fn file_of<'c>(commits: &'c [CommitModel], node: Node<'_, HunkId>) -> Option<(&'c CommitModel, &'c FileModel)> {
    let commit = commits.get(node.ancestor(Level::Commit)?.index_in_parent())?;

    match commit.entry(node.ancestor(Level::Entry)?.index_in_parent())? {
        Entry::File(file) => Some((commit, file)),
        Entry::Description(_) => None,
    }
}

/// What a [`CommitModel`] holds besides its files.
#[derive(Debug)]
enum ModelKind {
    /// One commit, with its description once listed, which it shows before its files.
    Commit(Option<DescriptionModel>),

    /// The combined diff of several commits, which shows as one commit, with what it keeps of each of its files besides
    /// the file's model, by the index of the file. It shows no description, since each description belongs to its own
    /// commit.
    Combined {
        first: usize,
        changes: Vec<ChangeId>,
        files: Vec<CombinedFile>,
        source_paths: OnceLock<HashMap<RepoPath, Vec<(usize, usize)>>>,
    },
}

/// The key of a row of a diff of the kind `kind`: a removed row by its line on the old side, and the others by their
/// line on the new side.
fn line_key(kind: RowKind) -> LineKey {
    match kind {
        RowKind::Removed { old } => LineKey {
            side: Side::Old,
            number: old,
        },
        RowKind::Context { new, .. } | RowKind::Added { new } => LineKey {
            side: Side::New,
            number: new,
        },
    }
}

fn offset(value: usize) -> u32 {
    u32::try_from(value).expect("a description is shorter than 4 GiB")
}
