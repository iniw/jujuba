//! The contents of file versions and their diffs, as the workers in [`crate::runtime`] prepare them: text or binary,
//! within the size limits or not, and the line diff's rows inline and side by side.
//!
//! To uphold the constant-time UI and memory budget of [`crate::app`], a diff is split into two tiers: [`DiffShape`]
//! holds the little that the review tree, layout and progress need, which the app keeps for every file of the stack,
//! while [`PreparedDiff`] adds the full texts and highlights, which only drawing and writing comments need, so the app
//! keeps full diffs only for the commits around the selection.

use std::{
    collections::HashMap,
    ops::Range,
    sync::{Arc, LazyLock},
};

use diff::{FileDiff, Highlights, LineEnding, RowKind};
use humansize::{BINARY, FormatSizeOptions, format_size};
use itertools::Itertools as _;
use model::{HunkId, LineNumber};
pub(crate) use repo::ContentId;
use repo::{Contents, FileKind};

#[cfg(test)]
pub(crate) mod tests;

/// The sizes above which jujuba drops work on a file, so that a large file can't stall or exhaust it.
#[derive(Clone, Copy, Debug)]
pub struct SizeLimits {
    /// The largest file, in bytes, whose diff highlights the words that changed. Above it, the diff only marks whole
    /// lines.
    pub word_diff: usize,

    /// The largest file, in bytes, that jujuba diffs. Above it, the file shows its sizes and has one review mark for
    /// the whole file, like a binary file.
    pub diff: usize,

    /// The largest file, in bytes, whose syntax jujuba highlights. Parsing a file takes a few milliseconds per 100 KB,
    /// and its syntax tree takes 30 to 110 times its size in memory.
    pub syntax: usize,

    /// The longest line, in bytes, whose words are tokens of the review tree. Longer lines have no tokens, so that
    /// drawing the selection of a token never scans a huge line.
    pub tokenized_line: usize,
}

impl SizeLimits {
    /// The number of tokens of `line`, its words, or `None` if the line is longer than [`Self::tokenized_line`], so
    /// that it has none.
    pub(crate) fn token_count(self, line: &str) -> Option<u32> {
        (line.len() <= self.tokenized_line)
            .then(|| u32::try_from(diff::words(line).count()).expect("a short line has few words"))
    }
}

impl Default for SizeLimits {
    fn default() -> Self {
        Self {
            word_diff: 16 << 20,
            diff: 256 << 20,
            syntax: 1 << 20,
            tokenized_line: 10_000,
        }
    }
}

/// A version of a file, as a worker read it.
#[derive(Debug)]
pub(crate) struct FileContent {
    /// The ID of the version's content, which the ID of a whole-file hunk derives from, and which comment anchors
    /// record as the version of the text that they were written on.
    pub(crate) id: ContentId,
    pub(crate) kind: ContentKind,
}

impl FileContent {
    /// The content of the version whose content ID is `id`, from `contents`, which a read with the limit
    /// [`SizeLimits::diff`] returned.
    pub(crate) fn from_contents(id: ContentId, contents: Contents, limits: SizeLimits) -> Self {
        let bytes = match contents {
            Contents::Bytes(bytes) => bytes,
            Contents::TooLarge { size } => {
                let size = usize::try_from(size).unwrap_or(usize::MAX);
                return Self {
                    id,
                    kind: ContentKind::TooLarge { size },
                };
            }
        };
        let size = bytes.len();

        let kind = if size > limits.diff {
            ContentKind::TooLarge { size }
        } else if memchr::memchr(0, &bytes).is_some() {
            ContentKind::Binary { size }
        } else {
            match String::from_utf8(bytes) {
                Ok(text) => ContentKind::Text(text.into()),
                Err(_) => ContentKind::Binary { size },
            }
        };

        Self { id, kind }
    }

    /// The number of bytes that the content keeps in memory, for the weight of a cache entry.
    pub(crate) fn weight(&self) -> usize {
        match &self.kind {
            ContentKind::Text(text) => text.len(),
            ContentKind::Binary { .. } | ContentKind::TooLarge { .. } => 0,
        }
    }

    fn size(&self) -> usize {
        match &self.kind {
            ContentKind::Text(text) => text.len(),
            ContentKind::Binary { size } | ContentKind::TooLarge { size } => *size,
        }
    }
}

/// What a file version holds.
#[derive(Debug)]
pub(crate) enum ContentKind {
    Text(Arc<str>),

    /// Content with a NUL byte or invalid UTF-8.
    Binary {
        size: usize,
    },

    /// Content larger than [`SizeLimits::diff`], whose bytes aren't kept.
    TooLarge {
        size: usize,
    },
}

/// A side of a change, as [`PreparedDiff::new`] takes it: the content, and the kind of the version, which a whole-file
/// mark must tell apart, such as a file that became executable.
#[derive(Clone, Copy)]
pub(crate) struct Version<'a> {
    pub(crate) content: &'a FileContent,
    pub(crate) kind: FileKind,
}

impl Version<'_> {
    /// What identifies the version in a whole-file mark: its content ID followed by its kind, so that a change of the
    /// executable bit or of a file into a symlink gets a mark of its own.
    fn identity(self) -> Vec<u8> {
        let kind = match self.kind {
            FileKind::File { executable: false } => 0,
            FileKind::File { executable: true } => 1,
            FileKind::Symlink => 2,
            FileKind::Submodule => 3,
            FileKind::Conflict => 4,
        };

        let id: &[u8] = self.content.id.as_ref();

        [id, &[kind]].concat()
    }
}

/// The diff of two versions of a file: its shape, and for a text diff, the texts and the highlights.
#[derive(Debug)]
pub struct PreparedDiff {
    pub(crate) shape: Arc<DiffShape>,

    /// The diff of the texts, unless the file has no hunks of text.
    pub(crate) text: Option<TextDiff>,
}

impl PreparedDiff {
    /// Diffs `old` and `new`, the versions before and after a change, or `None` where the file doesn't exist.
    pub(crate) fn new(old: Option<Version<'_>>, new: Option<Version<'_>>, limits: SizeLimits) -> Self {
        let text = |version: Option<Version<'_>>| match version.map(|version| &version.content.kind) {
            None => Some(Arc::<str>::from("")),
            Some(ContentKind::Text(text)) => Some(text.clone()),
            Some(ContentKind::Binary { .. } | ContentKind::TooLarge { .. }) => None,
        };
        let is_too_large = |version: Option<Version<'_>>| {
            version.is_some_and(|version| matches!(version.content.kind, ContentKind::TooLarge { .. }))
        };

        let (old_id, new_id) = (
            old.map(|old| old.content.id.clone()),
            new.map(|new| new.content.id.clone()),
        );
        let executable = |version: Option<Version<'_>>| {
            version.is_some_and(|version| matches!(version.kind, FileKind::File { executable: true }))
        };
        let (old_executable, new_executable) = (executable(old), executable(new));
        let mode_change = (old_executable != new_executable).then_some(FileModeChange {
            executable: new_executable,
        });
        let whole = |reason| ShapeBody::Whole {
            reason,
            old_size: old.map(|old| old.content.size()),
            new_size: new.map(|new| new.content.size()),
            hunk: review::whole_file_hunk(
                old.map(Version::identity).as_deref(),
                new.map(Version::identity).as_deref(),
            ),
        };

        let (body, text) = match (text(old), text(new)) {
            _ if is_too_large(old) || is_too_large(new) => (whole(WholeReason::TooLarge), None),
            (Some(old_text), Some(new_text)) => match FileDiff::new(old_text.clone(), new_text.clone()) {
                Ok(diff) if diff.hunks().len() == 0 => (whole(WholeReason::NoTextChange), None),
                Ok(diff) => {
                    let has_words = old_text.len().max(new_text.len()) <= limits.word_diff;
                    let words = has_words.then(|| diff.word_highlights());
                    let shape = TextShape::new(&diff, words.as_ref(), limits);
                    let text = TextDiff {
                        words,
                        diff,
                        old: old_text,
                        new: new_text,
                    };

                    (ShapeBody::Text(shape), Some(text))
                }
                Err(_) => (whole(WholeReason::TooLarge), None),
            },
            _ => (whole(WholeReason::Binary), None),
        };

        Self {
            shape: Arc::new(DiffShape {
                old_id,
                new_id,
                body,
                mode_change,
            }),
            text,
        }
    }

    /// The number of bytes that the diff keeps in memory, roughly, for the weight of a cache entry: its rows, and the
    /// texts of its versions, which it keeps alive also once the cache of the contents dropped them.
    pub(crate) fn weight(&self) -> usize {
        let rows = match &self.shape.body {
            ShapeBody::Text(shape) => shape.signs.len(),
            ShapeBody::Whole { .. } => 0,
        };

        let texts = self.text.as_ref().map_or(0, |text| text.old.len() + text.new.len());

        // A row costs about 40 bytes: its sign, token count and side-by-side row in the shape, and its line in the
        // `FileDiff`. The 128 bytes are those of the structs themselves.
        rows * 40 + texts + 128
    }
}

/// The rows of a diff's hunks as one text, which a search scans at once rather than row by row: the text of each row,
/// followed by a line feed. The search builds it at the first search of the diff.
#[derive(Debug, Default)]
pub(crate) struct RowsText {
    pub(crate) text: String,

    /// Where each row starts in `text`, in order.
    pub(crate) rows: Vec<RowStart>,
}

impl RowsText {
    /// The rows of the hunks of `diff` as one text.
    pub(crate) fn new(diff: &PreparedDiff) -> Self {
        let mut rows_text = Self::default();
        let Some(text) = &diff.text else {
            return rows_text;
        };
        for (hunk, rows) in (0..).zip(text.diff.hunks()) {
            for (row, line) in (0..).zip(rows.rows()) {
                let start = u32::try_from(rows_text.text.len())
                    .expect("the rows of a diff that a size limit allows are under 4 GiB");
                rows_text.rows.push(RowStart { start, hunk, row });
                rows_text.text.push_str(line.text);
                rows_text.text.push('\n');
            }
        }

        rows_text
    }

    /// The number of bytes that the text and the starts of its rows take, for the weight of a cache entry.
    pub(crate) fn weight(&self) -> usize {
        self.text.len() + self.rows.len() * size_of::<RowStart>()
    }
}

/// Where a row of a diff starts in its [`RowsText`]: its byte, its hunk and its index in the hunk.
#[derive(Clone, Copy, Debug)]
pub(crate) struct RowStart {
    pub(crate) start: u32,
    pub(crate) hunk: u32,
    pub(crate) row: u32,
}

/// The line diff of two texts, with the texts that its rows refer to.
#[derive(Debug)]
pub(crate) struct TextDiff {
    pub(crate) diff: FileDiff,
    pub(crate) old: Arc<str>,
    pub(crate) new: Arc<str>,

    /// The changed words of the word mode, unless a text is larger than [`SizeLimits::word_diff`].
    pub(crate) words: Option<Highlights>,
}

impl TextDiff {
    /// The number of digits of the largest line number of the diff, so that the line numbers line up across its
    /// hunks.
    pub(crate) fn number_width(&self) -> usize {
        let last = self
            .diff
            .hunk(self.diff.hunks().len() - 1)
            .expect("a text diff has hunks");
        let largest = last.old_lines().end.get().max(last.new_lines().end.get());

        largest.checked_ilog10().unwrap_or(0) as usize + 1
    }
}

/// How the app writes the size of a file or of a limit, such as `9.8 KiB` or `16 MiB`.
pub(crate) static SIZE_FORMAT: LazyLock<FormatSizeOptions> = LazyLock::new(|| BINARY.decimal_places(1));

/// The diff of a commit's description against an earlier description, which an interdiff shows: one hunk with every
/// line of both, since a description reads best whole, and the changed words.
#[derive(Debug)]
pub(crate) struct DescriptionDiff {
    pub(crate) text: TextDiff,

    /// The number of tokens of each row of the hunk.
    pub(crate) token_counts: Vec<u32>,
}

impl DescriptionDiff {
    /// The diff of `old` into `new`, or `None` if it shows no change, as when they differ only by a final newline, or
    /// if it fails, as for texts of 4 GiB.
    pub(crate) fn new(old: &str, new: &str, limits: SizeLimits) -> Option<Self> {
        // jj ends the descriptions that its commands write with a newline, but a program that writes through jj-lib may
        // leave it out, which the diff shouldn't point out.
        let with_newline = |text: &str| match text.is_empty() || text.ends_with('\n') {
            true => Arc::<str>::from(text),
            false => Arc::<str>::from(format!("{text}\n")),
        };
        let (old, new) = (with_newline(old), with_newline(new));
        let diff = FileDiff::with_context(old.clone(), new.clone(), u32::MAX).ok()?;
        let hunk = diff.hunk(0)?;
        let token_counts = hunk
            .rows()
            .map(|row| limits.token_count(row.text).unwrap_or(0))
            .collect();
        let words = (old.len().max(new.len()) <= limits.word_diff).then(|| diff.word_highlights());

        Some(Self {
            text: TextDiff { diff, old, new, words },
            token_counts,
        })
    }

    /// The rows of the diff's one hunk.
    pub(crate) fn hunk(&self) -> diff::Hunk<'_> {
        self.text.diff.hunk(0).expect("a description's diff has its one hunk")
    }

    /// The numbers of lines that the diff adds and removes.
    pub(crate) fn line_counts(&self) -> (u32, u32) {
        (self.text.diff.added_line_count(), self.text.diff.removed_line_count())
    }
}

/// What the review tree, the layout and the progress need of a diff.
#[derive(Debug)]
pub(crate) struct DiffShape {
    /// The content IDs of the versions before and after, or `None` where the file doesn't exist.
    pub(crate) old_id: Option<ContentId>,
    pub(crate) new_id: Option<ContentId>,

    pub(crate) body: ShapeBody,

    mode_change: Option<FileModeChange>,
}

impl DiffShape {
    /// The mode change of a file that also has text hunks, with its index after them. Whole-file hunks already
    /// include the mode in their IDs.
    pub(crate) fn mode_hunk(&self) -> Option<(usize, FileModeChange)> {
        let ShapeBody::Text(text) = &self.body else {
            return None;
        };
        Some((text.hunks.len(), self.mode_change?))
    }

    /// What a file without hunks of text shows instead: why, and its sizes.
    pub(crate) fn whole_note(&self) -> Option<String> {
        let ShapeBody::Whole {
            reason,
            old_size,
            new_size,
            ..
        } = &self.body
        else {
            return None;
        };

        let sizes = match (old_size, new_size) {
            (Some(old), Some(new)) => format!(
                "{} → {}",
                format_size(*old, *SIZE_FORMAT),
                format_size(*new, *SIZE_FORMAT)
            ),
            (None, Some(size)) => format!("added, {}", format_size(*size, *SIZE_FORMAT)),
            (Some(size), None) => format!("deleted, {}", format_size(*size, *SIZE_FORMAT)),
            (None, None) => String::new(),
        };

        let note = match self.mode_change {
            Some(mode) if *reason == WholeReason::NoTextChange => mode.label(),
            _ => reason.note(),
        };

        Some(format!("{note} · {sizes}"))
    }

    /// The IDs of the hunks.
    pub(crate) fn hunk_ids(&self) -> impl Iterator<Item = HunkId> + '_ {
        let (text, whole) = match &self.body {
            ShapeBody::Text(shape) => (
                Some(shape.hunks.iter().map(|hunk| hunk.id)),
                self.mode_change.map(FileModeChange::id),
            ),
            ShapeBody::Whole { hunk, .. } => (None, Some(*hunk)),
        };

        text.into_iter().flatten().chain(whole)
    }

    /// The index of the hunk `id` among the hunks, if the diff has it.
    pub(crate) fn hunk_index(&self, id: HunkId) -> Option<usize> {
        match &self.body {
            ShapeBody::Text(shape) => shape
                .hunk_indices
                .get(&id)
                .map(|&index| index as usize)
                .or_else(|| (self.mode_change?.id() == id).then_some(shape.hunks.len())),
            ShapeBody::Whole { hunk, .. } => (*hunk == id).then_some(0),
        }
    }

    /// The commits that changed the lines of each hunk, as indices into `commits`. This diff is the diff of a file over
    /// several commits, and `commits` holds the file's diff in each of those commits that changes it, newest first, so
    /// each diff starts from the version that the next one ends with. An added line follows the diffs back from the
    /// newest to the commit that added it, and a removed line follows them forward from the oldest to the commit that
    /// removed it.
    ///
    /// A hunk whose lines can't be followed counts as changed by every commit: the one hunk of a diff without text
    /// hunks, every hunk when a commit's diff has no text hunks, and a hunk none of whose lines lead to a commit, as
    /// when the diffs align the lines differently.
    pub(crate) fn hunk_commits(&self, commits: &[&DiffShape]) -> Vec<Vec<usize>> {
        let every = || (0..commits.len()).collect_vec();
        let mode_commit = || {
            self.mode_change.map(|mode| {
                commits
                    .iter()
                    .position(|commit| commit.mode_change == Some(mode))
                    .map_or_else(every, |index| vec![index])
            })
        };
        let ShapeBody::Text(text) = &self.body else {
            let mode_only = matches!(
                self.body,
                ShapeBody::Whole {
                    reason: WholeReason::NoTextChange,
                    ..
                }
            );
            return vec![mode_only.then(mode_commit).flatten().unwrap_or_else(every)];
        };
        let changes = commits
            .iter()
            .map(|commit| match &commit.body {
                ShapeBody::Text(text) => Some(text.line_changes()),
                ShapeBody::Whole {
                    reason: WholeReason::NoTextChange,
                    ..
                } => Some(LineChanges(Vec::new())),
                ShapeBody::Whole { .. } => None,
            })
            .collect::<Option<Vec<_>>>();
        let Some(changes) = changes else {
            let mut traced = vec![every(); text.hunks.len()];
            traced.extend(mode_commit());
            return traced;
        };

        text.hunks
            .iter()
            .map(|hunk| {
                let mut found = text
                    .row_kinds(hunk)
                    .filter_map(|kind| match kind {
                        RowKind::Context { .. } => None,
                        RowKind::Added { new } => {
                            let mut line = new.index();

                            changes.iter().position(|changes| match changes.old_line(line) {
                                Some(old) => {
                                    line = old;

                                    false
                                }
                                None => true,
                            })
                        }
                        RowKind::Removed { old } => {
                            let mut line = old.index();

                            changes.iter().rposition(|changes| match changes.new_line(line) {
                                Some(new) => {
                                    line = new;

                                    false
                                }
                                None => true,
                            })
                        }
                    })
                    .collect_vec();
                found.sort_unstable();
                found.dedup();

                if found.is_empty() { every() } else { found }
            })
            .chain(mode_commit())
            .collect()
    }
}

/// The executable bit after it changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FileModeChange {
    executable: bool,
}

impl FileModeChange {
    #[cfg(test)]
    pub(crate) fn is_executable(self) -> bool {
        self.executable
    }

    pub(crate) fn id(self) -> HunkId {
        review::file_mode_hunk(self.executable)
    }

    pub(crate) fn label(self) -> &'static str {
        match self.executable {
            true => "Executable bit set",
            false => "Executable bit removed",
        }
    }
}

/// The hunks of a diff.
#[derive(Debug)]
pub(crate) enum ShapeBody {
    Text(TextShape),

    /// A file whose change has no hunks of text, which the review marks as a whole.
    Whole {
        reason: WholeReason,
        old_size: Option<usize>,
        new_size: Option<usize>,

        /// The one hunk of the file, for its review mark.
        hunk: HunkId,
    },
}

/// The hunks of a text diff and their rows, without the texts.
#[derive(Debug)]
pub(crate) struct TextShape {
    pub(crate) hunks: Vec<HunkShape>,

    /// The index in `hunks` of each hunk, by its ID.
    hunk_indices: HashMap<HunkId, u32>,

    /// Whether each row of all hunks, in order, is a context, removed or added line.
    signs: Vec<Sign>,

    /// The number of tokens of each row of all hunks, in order.
    pub(crate) token_counts: Vec<u32>,

    pub(crate) added_lines: u32,
    pub(crate) removed_lines: u32,

    /// Whether the diff highlights the changed words, which it doesn't above [`SizeLimits::word_diff`].
    pub(crate) has_words: bool,

    /// Whether some lines are longer than [`SizeLimits::tokenized_line`], so they have no tokens.
    pub(crate) has_long_lines: bool,

    /// The rows of all hunks side by side, in order, which [`HunkShape::split`] divides into hunks.
    split_rows: Vec<SplitRow>,

    /// The rows of all hunks, by their indices in order, whose line ends with CRLF while the line of the row that it
    /// pairs with side by side doesn't, sorted. Such a row says that it ends with CRLF, since nothing else shows why
    /// the two lines differ.
    crlf_rows: Vec<u32>,
}

impl TextShape {
    /// The shape of `diff`, whose word highlights are `words`, which are `None` above the word diff's size limit.
    fn new(diff: &FileDiff, words: Option<&Highlights>, limits: SizeLimits) -> Self {
        // The added row that the word mode paired with each removed row, by their indices in the rows of all hunks.
        let partners: HashMap<usize, usize> = words.map(|words| words.pairs().collect()).unwrap_or_default();
        let mut split_rows = Vec::new();
        let mut signs = Vec::new();
        let mut token_counts = Vec::new();
        let mut has_long_lines = false;
        let mut crlf_rows = Vec::new();
        // Whether each row of the hunk that the loop is at ends with CRLF.
        let mut is_crlf = Vec::new();
        let hunks = diff
            .hunks()
            .map(|hunk| {
                let start = signs.len();
                let mut line_counts = HunkLineCounts::default();
                is_crlf.clear();

                for row in hunk.rows() {
                    is_crlf.push(row.ending == LineEnding::CrLf);
                    signs.push(match row.kind {
                        RowKind::Context { .. } => {
                            line_counts.context += 1;

                            Sign::Context
                        }
                        RowKind::Removed { .. } => {
                            line_counts.removed += 1;

                            Sign::Removed
                        }
                        RowKind::Added { .. } => {
                            line_counts.added += 1;

                            Sign::Added
                        }
                    });
                    token_counts.push(limits.token_count(row.text).unwrap_or_else(|| {
                        has_long_lines = true;

                        0
                    }));
                }

                let split_start = split_rows.len();
                lay_out_side_by_side(
                    &signs[start..],
                    |row| partners.get(&(start + row)).map(|partner| partner - start),
                    words.is_some(),
                    &mut split_rows,
                );
                // A context row is the same line on both sides, so only a removed row and its added row can differ.
                for row in &split_rows[split_start..] {
                    if let SplitRow {
                        left: Some(left),
                        right: Some(right),
                    } = *row
                        && left != right
                        && is_crlf[left as usize] != is_crlf[right as usize]
                    {
                        let crlf = if is_crlf[left as usize] { left } else { right };
                        crlf_rows.push(index(start) + crlf);
                    }
                }

                HunkShape {
                    id: hunk.id(),
                    old_start: hunk.old_lines().start,
                    new_start: hunk.new_lines().start,
                    rows: index(start)..index(signs.len()),
                    split: index(split_start)..index(split_rows.len()),
                    line_counts,
                }
            })
            .collect_vec();
        crlf_rows.sort_unstable();

        Self {
            hunk_indices: (0..).zip(&hunks).map(|(index, hunk)| (hunk.id, index)).collect(),
            hunks,
            signs,
            token_counts,
            added_lines: diff.added_line_count(),
            removed_lines: diff.removed_line_count(),
            has_words: words.is_some(),
            has_long_lines,
            split_rows,
            crlf_rows,
        }
    }

    /// Whether the row at `row` of `hunk` ends with CRLF while the row that it pairs with side by side doesn't.
    pub(crate) fn shows_crlf(&self, hunk: &HunkShape, row: u32) -> bool {
        self.crlf_rows.binary_search(&(hunk.rows.start + row)).is_ok()
    }

    /// The rows of `hunk` side by side.
    pub(crate) fn split_rows(&self, hunk: &HunkShape) -> &[SplitRow] {
        &self.split_rows[hunk.split.start as usize..hunk.split.end as usize]
    }

    /// The kinds of the rows of `hunk`, with their line numbers, in order.
    pub(crate) fn row_kinds(&self, hunk: &HunkShape) -> impl Iterator<Item = RowKind> + '_ {
        let (mut old, mut new) = (hunk.old_start.index(), hunk.new_start.index());

        self.signs[hunk.rows.start as usize..hunk.rows.end as usize]
            .iter()
            .map(move |sign| match sign {
                Sign::Context => {
                    (old, new) = (old + 1, new + 1);

                    RowKind::Context {
                        old: LineNumber::from_index(old - 1),
                        new: LineNumber::from_index(new - 1),
                    }
                }
                Sign::Removed => {
                    old += 1;

                    RowKind::Removed {
                        old: LineNumber::from_index(old - 1),
                    }
                }
                Sign::Added => {
                    new += 1;

                    RowKind::Added {
                        new: LineNumber::from_index(new - 1),
                    }
                }
            })
    }

    /// The changes of the diff, in order.
    fn line_changes(&self) -> LineChanges {
        let mut changes = Vec::new();
        for hunk in &self.hunks {
            let (mut old, mut new) = (hunk.old_start.index(), hunk.new_start.index());
            // The change of the run of removed and added rows that the loop is in.
            let mut change: Option<LineChange> = None;
            for sign in &self.signs[hunk.rows.start as usize..hunk.rows.end as usize] {
                match sign {
                    Sign::Context => {
                        changes.extend(change.take());
                        (old, new) = (old + 1, new + 1);
                    }
                    Sign::Removed => {
                        old += 1;
                        change.get_or_insert(LineChange::at(old - 1, new)).old.end = old;
                    }
                    Sign::Added => {
                        new += 1;
                        change.get_or_insert(LineChange::at(old, new - 1)).new.end = new;
                    }
                }
            }

            changes.extend(change);
        }

        LineChanges(changes)
    }
}

/// A row of a hunk side by side: the row of the hunk that its left side shows, a removed or a context line, and the
/// one that its right side shows, an added or the same context line, by their indices within the hunk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SplitRow {
    pub(crate) left: Option<u32>,
    pub(crate) right: Option<u32>,
}

/// A hunk of a [`TextShape`].
#[derive(Debug)]
pub(crate) struct HunkShape {
    pub(crate) id: HunkId,

    /// The first line that the hunk shows on each side.
    pub(crate) old_start: LineNumber,
    pub(crate) new_start: LineNumber,

    /// The hunk's rows, as indices into the rows of all hunks.
    pub(crate) rows: Range<u32>,

    /// The hunk's rows side by side, as indices into the side-by-side rows of all hunks.
    pub(crate) split: Range<u32>,

    /// The numbers of the hunk's context, removed and added rows.
    pub(crate) line_counts: HunkLineCounts,
}

impl HunkShape {
    /// The hunk's header, as `git diff` writes it, where a side without lines starts at the line before.
    pub(crate) fn header(&self) -> String {
        let side = |start: LineNumber, count: u32| {
            let start = if count == 0 { start.get() - 1 } else { start.get() };

            format!("{start},{count}")
        };
        let HunkLineCounts {
            context,
            removed,
            added,
        } = self.line_counts;

        format!(
            "@@ -{} +{} @@",
            side(self.old_start, context + removed),
            side(self.new_start, context + added)
        )
    }
}

/// The numbers of the context, removed and added rows of a hunk.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct HunkLineCounts {
    pub(crate) context: u32,
    pub(crate) removed: u32,
    pub(crate) added: u32,
}

/// Why a file has no hunks of text, such as `binary`, as the file's row in the unreviewed list says it after the path.
#[derive(Clone, Copy, Debug, PartialEq, Eq, strum::Display)]
pub(crate) enum WholeReason {
    #[strum(to_string = "binary")]
    Binary,

    /// A version is larger than [`SizeLimits::diff`], or too large for the line diff.
    #[strum(to_string = "too large to diff")]
    TooLarge,

    /// The texts are the same, as when only the executable bit changed, or a file was added or deleted empty.
    #[strum(to_string = "no change to the text")]
    NoTextChange,
}

impl WholeReason {
    /// The reason as it starts the note that the diff pane shows in place of the file's hunks, such as `Binary`.
    pub(crate) fn note(self) -> &'static str {
        match self {
            Self::Binary => "Binary",
            Self::TooLarge => "Too large to diff",
            Self::NoTextChange => "No change to the text",
        }
    }
}

/// The changes of a line diff, in order, which tell where a line of one text is in the other.
struct LineChanges(Vec<LineChange>);

impl LineChanges {
    /// Where the line at index `line` of the new text is in the old text, or `None` if the diff added it.
    fn old_line(&self, line: u32) -> Option<u32> {
        let before = self.0.partition_point(|change| change.new.end <= line);
        if self.0.get(before).is_some_and(|change| change.new.start <= line) {
            return None;
        }

        Some(match before.checked_sub(1) {
            Some(change) => line - self.0[change].new.end + self.0[change].old.end,
            None => line,
        })
    }

    /// Where the line at index `line` of the old text is in the new text, or `None` if the diff removed it.
    fn new_line(&self, line: u32) -> Option<u32> {
        let before = self.0.partition_point(|change| change.old.end <= line);
        if self.0.get(before).is_some_and(|change| change.old.start <= line) {
            return None;
        }

        Some(match before.checked_sub(1) {
            Some(change) => line - self.0[change].old.end + self.0[change].new.end,
            None => line,
        })
    }
}

/// A change of a line diff: the lines of the old text that it removes and those of the new text that it adds, by their
/// indices. One of them is empty where the change only adds or only removes lines, and starts where the lines go.
struct LineChange {
    old: Range<u32>,
    new: Range<u32>,
}

impl LineChange {
    /// The change that removes and adds no lines yet, at the line `old` of the old text and `new` of the new text.
    fn at(old: u32, new: u32) -> Self {
        Self {
            old: old..old,
            new: new..new,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sign {
    Context,
    Removed,
    Added,
}

/// Adds the rows side by side of a hunk whose rows have the signs `signs` to `split_rows`: each context row on both
/// sides, and in each change, each removed row next to the added row that `partner` pairs it with, by their indices
/// within the hunk, with the rows without a partner on rows of their own, in order. Without the word mode's pairs, as
/// above its size limit, the rows of a change pair by their positions.
fn lay_out_side_by_side(
    signs: &[Sign],
    partner: impl Fn(usize) -> Option<usize>,
    has_pairs: bool,
    split_rows: &mut Vec<SplitRow>,
) {
    let row = |left: Option<usize>, right: Option<usize>| SplitRow {
        left: left.map(index),
        right: right.map(index),
    };
    let mut start = 0;
    for chunk in signs.chunk_by(|a, b| (*a == Sign::Context) == (*b == Sign::Context)) {
        let rows = start..start + chunk.len();
        start = rows.end;
        if chunk[0] == Sign::Context {
            split_rows.extend(rows.map(|line| row(Some(line), Some(line))));
            continue;
        }

        let added = rows.start + chunk.iter().take_while(|sign| **sign == Sign::Removed).count();
        let (removed, added) = (rows.start..added, added..rows.end);
        if !has_pairs {
            let count = removed.len().max(added.len());
            split_rows.extend((0..count).map(|offset| {
                row(
                    Some(removed.start + offset).filter(|line| removed.contains(line)),
                    Some(added.start + offset).filter(|line| added.contains(line)),
                )
            }));
            continue;
        }

        let mut next_added = added.start;
        for line in removed {
            match partner(line) {
                Some(pair) => {
                    split_rows.extend((next_added..pair).map(|line| row(None, Some(line))));
                    split_rows.push(row(Some(line), Some(pair)));
                    next_added = pair + 1;
                }
                None => split_rows.push(row(Some(line), None)),
            }
        }

        split_rows.extend((next_added..added.end).map(|line| row(None, Some(line))));
    }
}

fn index(len: usize) -> u32 {
    u32::try_from(len).expect("a diff has fewer than 2^32 rows")
}
