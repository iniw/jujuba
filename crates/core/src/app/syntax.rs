//! Syntax highlighting: the syntax trees of the files that the diff pane shows or is about to show, and the highlights
//! of the rows around the visible ones. The workers parse and highlight; the app asks for what the next frames need and
//! drops the rest.
//!
//! A file in the semantic diff mode also gets the semantic diff of its trees, which a worker computes once the trees
//! are parsed. Until it arrives, and when it can't be computed, the rows show the word mode's highlights.
//!
//! The highlights come in chunks of [`CHUNK_ROWS`] rows of a hunk, so that scrolling asks only for the chunks that come
//! into view, and a huge hunk, such as the one of a large new file, is never highlighted as a whole: highlighting
//! deeply nested text can take seconds.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    ops::Range,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use jujuba_diff::{Highlights, RowKind};
use jujuba_model::{DiffMode, HunkId, RepoPath};
use jujuba_outline::{Level, Node};
use jujuba_semantic::{FallbackReason, SemanticHighlights};
use jujuba_syntax::{Language, Span, Tree};

use crate::{
    app::{
        App, DiffScroll, DocumentKey, Effect, Item, Pane, Row, Selection,
        document::{Document, Window},
    },
    commits::{DiffKey, DiffState, Revision},
    content::{PreparedDiff, ShapeBody, TextDiff},
};

/// The syntax trees of the files around the visible rows, and the highlights of the chunks around them.
#[derive(Default)]
pub struct Highlighting {
    /// What the app has of the syntax of each file around the visible rows, with the file's semantic diff and the
    /// highlights of its chunks, so that dropping a file drops all of them.
    files: hashbrown::HashMap<FileKey, FileSyntax>,

    /// The files whose rows the diff pane showed last, newest first, whose syntax and highlights the app keeps while
    /// they are away from the view, so that going back to them draws them at once.
    shown: VecDeque<FileKey>,

    /// The rows around the view when the app last asked for the syntax of the files and chunks there.
    asked_for: Option<AskedFor>,

    /// Whether something other than a key happened since the app last asked, such as a new diff or a parse, which can
    /// change what the rows around the view need.
    pub is_stale: bool,
}

impl Highlighting {
    /// What the app has of the syntax of the versions `versions` of the file at `path`.
    fn file(&self, path: &RepoPath, versions: &DiffKey) -> Option<&FileSyntax> {
        self.files.get(&FileRef { path, versions })
    }
}

/// What the semantic mode of a file shows.
pub enum SemanticStatus<'a> {
    Ready(&'a SemanticHighlights),

    /// The semantic diff isn't ready yet, so the rows show the word mode's highlights meanwhile.
    Pending,

    /// The semantic diff is unavailable, so the rows show the word mode's highlights.
    Unavailable(NoSemantic),

    /// The file is added or deleted, so all its rows are whole added or removed lines, as in the word mode.
    WholeLines,
}

/// Why a file has no semantic diff.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoSemantic {
    /// No language matches the file.
    NoGrammar,

    /// The file shows as plain text, so it has no trees to compare.
    Plain(PlainReason),

    /// The semantic diff took longer than its deadline.
    Timeout,

    /// The semantic diff panicked, or its request had no texts to compare or trees of other texts.
    Failed,
}

/// Why a file in a language that jujuba highlights shows as plain text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlainReason {
    /// The file is larger than [`SizeLimits::syntax`](crate::SizeLimits::syntax).
    AboveSyntaxLimit,

    /// The file has lines longer than [`SizeLimits::tokenized_line`](crate::SizeLimits::tokenized_line).
    LongLines,

    /// A parse didn't finish before its deadline.
    Timeout,

    /// The file is too large for tree-sitter.
    TooLargeToParse,

    /// The parser panicked, or the file's diff has no texts to parse.
    Failed,
}

/// The syntax trees of the two versions of a file, or `None` for a side where the file doesn't exist.
#[derive(Debug)]
pub struct FileTrees {
    pub old: Option<Arc<Tree>>,
    pub new: Option<Arc<Tree>>,
}

/// The versions of a file at a path, which its syntax belongs to. The same versions can be in two languages at two
/// paths, such as a Rust file and its backup copy.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct FileKey {
    pub path: RepoPath,
    pub versions: DiffKey,
}

impl FileKey {
    pub fn new(path: &RepoPath, versions: &DiffKey) -> Self {
        Self {
            path: path.clone(),
            versions: versions.clone(),
        }
    }
}

/// A chunk of rows of a hunk: the rows from `chunk * CHUNK_ROWS` of the hunk at `hunk` of the diff of `file`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ChunkKey {
    pub file: FileKey,
    pub hunk: u32,
    pub chunk: u32,
}

/// A [`ChunkKey`] by reference, which finds a chunk without copying the path and the versions of its file, as the
/// diff pane does for each row that it draws.
pub struct ChunkRef<'a> {
    pub path: &'a RepoPath,
    pub versions: &'a DiffKey,
    pub hunk: u32,
    pub chunk: u32,
}

/// The highlighted spans of a chunk's text on each side, by their bytes in the side's text, in order.
#[derive(Debug, Default)]
pub struct ChunkSpans {
    pub old: Vec<Span>,
    pub new: Vec<Span>,
}

/// A request to parse the versions of the file of `key`, whose diff is `diff`, as `language`.
#[derive(Debug)]
pub struct ParseRequest {
    pub id: u64,
    pub key: FileKey,
    pub language: Language,
    pub diff: Arc<PreparedDiff>,
    pub cancel: Arc<AtomicBool>,
}

/// A request for the semantic diff of the file whose diff is `diff` and whose versions have the trees `old` and `new`.
#[derive(Debug)]
pub struct SemanticRequest {
    pub id: u64,
    pub key: FileKey,
    pub language: Language,
    pub diff: Arc<PreparedDiff>,
    pub old: Arc<Tree>,
    pub new: Arc<Tree>,
    pub cancel: Arc<AtomicBool>,
}

/// A request to highlight the bytes `old` of the old text and `new` of the new text of a chunk.
#[derive(Debug)]
pub struct HighlightRequest {
    pub chunk: ChunkKey,
    pub trees: Arc<FileTrees>,
    pub old: Range<usize>,
    pub new: Range<usize>,
}

impl App {
    /// Asks the workers to parse the files that have rows around the visible ones, to compute their semantic diffs in
    /// the semantic mode, and to highlight their chunks there. It drops the trees and highlights of the other files,
    /// except those of the last [`KEPT_FILES`] files that the diff pane showed. "Around" is one pane's height above and
    /// below, so that scrolling finds the next rows highlighted.
    pub fn request_highlights(&mut self) {
        let body = self.panes().body(Pane::Diff);
        let height = u32::from(body.height);
        let asked_for = Some(AskedFor {
            document: self.document_key().clone(),
            scroll: self.scrolls.diff_scroll(),
            window: self.diff_window(),
            width: body.width,
            height,
            wrap: self.view_options.wrap,
            layout: self.document().layout.revision(),
        });
        if !self.highlighting.is_stale && self.highlighting.asked_for == asked_for {
            return;
        }

        self.highlighting.is_stale = false;
        self.highlighting.asked_for.clone_from(&asked_for);
        let (files, visible) = self.rows_around_view(height);
        let (highlighting, requests) = (&mut self.highlighting, &mut self.requests);

        for key in visible {
            highlighting.shown.retain(|shown| *shown != key);
            highlighting.shown.push_front(key);
        }

        highlighting.shown.truncate(KEPT_FILES);
        let shown = &highlighting.shown;
        let mut dropped = Vec::new();
        highlighting.files.retain(|key, syntax| {
            // The files that the diff pane showed last keep all that the app has of them.
            if shown.contains(key) {
                return true;
            }
            let Some(around) = files.get(key) else {
                match syntax {
                    FileSyntax::Parsing { cancel, .. } => cancel.store(true, Ordering::Relaxed),
                    FileSyntax::Parsed { trees, semantic, .. } => {
                        dropped.push(trees.clone());

                        if let Some(SemanticState::Computing { cancel, .. }) = semantic {
                            cancel.store(true, Ordering::Relaxed);
                        }
                    }
                    FileSyntax::Plain(_) => {}
                }
                return false;
            };
            if let FileSyntax::Parsed { chunks, .. } = syntax {
                chunks.retain(|chunk, _| around.chunks.contains(chunk));
            }

            true
        });

        for (key, around) in &files {
            let hashbrown::hash_map::EntryRef::Vacant(entry) = highlighting.files.entry_ref(key) else {
                continue;
            };

            let syntax = match around.diff.language(&key.path, self.limits.syntax) {
                Err(reason) => FileSyntax::Plain(reason),
                Ok(language) => {
                    let (id, cancel) = (requests.next(), Arc::new(AtomicBool::new(false)));
                    self.effects.push(Effect::Parse(Box::new(ParseRequest {
                        id,
                        key: key.clone(),
                        language,
                        diff: around.diff.clone(),
                        cancel: cancel.clone(),
                    })));

                    FileSyntax::Parsing { request: id, cancel }
                }
            };
            entry.insert(syntax);
        }

        for (key, around) in &files {
            let (Some(FileSyntax::Parsed { trees, semantic, .. }), DiffMode::Semantic) =
                (highlighting.files.get_mut(key), self.view_options.diff_mode)
            else {
                continue;
            };

            // An added or deleted file has only added or removed rows, which both modes highlight as whole lines.
            let (Some(old), Some(new)) = (&trees.old, &trees.new) else {
                continue;
            };
            if semantic.is_some() {
                continue;
            }

            let (id, cancel) = (requests.next(), Arc::new(AtomicBool::new(false)));
            self.effects.push(Effect::SemanticDiff(Box::new(SemanticRequest {
                id,
                key: key.clone(),
                language: old.language(),
                diff: around.diff.clone(),
                old: old.clone(),
                new: new.clone(),
                cancel: cancel.clone(),
            })));
            *semantic = Some(SemanticState::Computing { request: id, cancel });
        }

        for (key, around) in &files {
            let Some(FileSyntax::Parsed { trees, chunks, .. }) = highlighting.files.get_mut(key) else {
                continue;
            };
            for &(hunk, chunk) in &around.chunks {
                let hashbrown::hash_map::Entry::Vacant(entry) = chunks.entry((hunk, chunk)) else {
                    continue;
                };
                let Some((old, new)) = around.diff.chunk_ranges(hunk, chunk) else {
                    continue;
                };

                entry.insert(ChunkState::Requested);
                self.effects.push(Effect::Highlight(Box::new(HighlightRequest {
                    chunk: ChunkKey {
                        file: key.clone(),
                        hunk,
                        chunk,
                    },
                    trees: trees.clone(),
                    old,
                    new,
                })));
            }
        }

        if !dropped.is_empty() {
            self.effects.push(Effect::DropTrees(dropped));
        }
    }

    /// Whether `document` would draw its rows `rows` complete: each with its text, its syntax, and in the semantic mode
    /// the semantic diff of its file, which the notes on a file's header row depend on. A file whose diff failed shows
    /// its error, which is complete.
    pub fn draws_complete(&self, document: &Document, rows: impl IntoIterator<Item = u32>) -> bool {
        // The chunk of the previous row, which most rows share, so that only a row of another chunk is looked up.
        let mut previous: Option<(usize, usize, usize, u32)> = None;

        rows.into_iter().all(|row| match document.layout.row(row) {
            Some(Row {
                commit,
                item: Item::DiffPlaceholder { file },
                ..
            }) => matches!(document.commits[commit].files()[file].diff, DiffState::Failed(_)),
            // A file's header row notes where its semantic diff is unavailable or hunks show the word mode instead,
            // which is known only once the semantic diff is no longer pending.
            Some(Row {
                commit,
                item: Item::File { file },
                ..
            }) => {
                let file = &document.commits[commit].files()[file];

                !matches!(
                    self.semantic_status(&file.path, file.shown_key()),
                    Some(SemanticStatus::Pending)
                )
            }
            Some(Row {
                commit,
                item: Item::Rows { file, hunk, start, .. },
                offset,
            }) => document
                .layout
                .lines_of_row(commit, file, hunk, start + offset)
                .into_iter()
                .flatten()
                .all(|line| {
                    let chunk = line / CHUNK_ROWS;
                    if previous.replace((commit, file, hunk, chunk)) == Some((commit, file, hunk, chunk)) {
                        return true;
                    }

                    let file = &document.commits[commit].files()[file];

                    file.full.is_some()
                        && self.is_highlighted(&file.path, file.shown_key(), std::iter::once((hunk as u32, chunk)))
                }),
            _ => true,
        })
    }

    /// Takes the trees that a worker parsed for the request `id`, unless the app dropped the request, and returns
    /// whether it took them.
    pub fn parsed(&mut self, key: FileKey, id: u64, result: Result<Arc<FileTrees>, PlainReason>) -> bool {
        let Some(syntax) = self.highlighting.files.get_mut(&key) else {
            return false;
        };
        if !matches!(syntax, FileSyntax::Parsing { request, .. } if *request == id) {
            return false;
        }

        *syntax = match result {
            Ok(trees) => FileSyntax::Parsed {
                trees,
                semantic: None,
                chunks: hashbrown::HashMap::new(),
            },
            Err(reason) => FileSyntax::Plain(Some(reason)),
        };

        true
    }

    /// Takes the semantic diff that a worker computed for the request `id`, unless the app dropped the request, and
    /// returns whether it took it.
    pub fn semantic_diffed(
        &mut self,
        key: &FileKey,
        id: u64,
        result: Result<Arc<SemanticHighlights>, NoSemantic>,
    ) -> bool {
        let Some(FileSyntax::Parsed {
            semantic: Some(state), ..
        }) = self.highlighting.files.get_mut(key)
        else {
            return false;
        };
        if !matches!(state, SemanticState::Computing { request, .. } if *request == id) {
            return false;
        }

        *state = match result {
            Ok(highlights) => SemanticState::Ready(highlights),
            Err(reason) => SemanticState::Unavailable(reason),
        };

        true
    }

    /// What the semantic mode shows of the file at `path` with the versions `key`, or `None` if it isn't in the
    /// semantic mode or nothing is known yet of its syntax, as when it is away from the visible rows.
    pub fn semantic_status(&self, path: &RepoPath, key: &DiffKey) -> Option<SemanticStatus<'_>> {
        if self.diff_mode() != DiffMode::Semantic {
            return None;
        }

        Some(match self.highlighting.file(path, key)? {
            FileSyntax::Plain(None) => SemanticStatus::Unavailable(NoSemantic::NoGrammar),
            FileSyntax::Plain(Some(reason)) => SemanticStatus::Unavailable(NoSemantic::Plain(*reason)),
            FileSyntax::Parsed {
                semantic: Some(semantic),
                ..
            } => match semantic {
                SemanticState::Ready(highlights) => SemanticStatus::Ready(highlights),
                SemanticState::Computing { .. } => SemanticStatus::Pending,
                SemanticState::Unavailable(reason) => SemanticStatus::Unavailable(*reason),
            },
            FileSyntax::Parsed { trees, .. } if trees.old.is_none() || trees.new.is_none() => {
                SemanticStatus::WholeLines
            }
            FileSyntax::Parsing { .. } | FileSyntax::Parsed { .. } => SemanticStatus::Pending,
        })
    }

    /// The highlights within the rows of the file at `path`, whose diff of the versions `key` is `text`, in the diff
    /// mode, or `None` for whole lines.
    pub fn row_highlights<'a>(&'a self, path: &RepoPath, key: &DiffKey, text: &'a TextDiff) -> Option<&'a Highlights> {
        match self.diff_mode() {
            DiffMode::Line => None,
            DiffMode::Word => text.words.as_ref(),
            DiffMode::Semantic => match self.semantic_status(path, key) {
                Some(SemanticStatus::Ready(semantic)) => Some(&semantic.highlights),
                _ => text.words.as_ref(),
            },
        }
    }

    /// Why the semantic mode shows the hunk `hunk` of the file at `path` with the versions `key` with the word mode's
    /// highlights, if it does.
    pub fn semantic_fallback(&self, path: &RepoPath, key: &DiffKey, hunk: HunkId) -> Option<FallbackReason> {
        match self.semantic_status(path, key)? {
            SemanticStatus::Ready(semantic) => semantic
                .fallbacks
                .iter()
                .find(|fallback| fallback.hunk == hunk)
                .map(|fallback| fallback.reason),
            SemanticStatus::Pending | SemanticStatus::Unavailable(_) | SemanticStatus::WholeLines => None,
        }
    }

    /// Takes the highlights of `chunk`, unless the chunk left the rows around the visible ones meanwhile, and returns
    /// whether it took them.
    pub fn highlighted(&mut self, chunk: ChunkKey, spans: Arc<ChunkSpans>) -> bool {
        let Some(FileSyntax::Parsed { chunks, .. }) = self.highlighting.files.get_mut(&chunk.file) else {
            return false;
        };
        let Some(state) = chunks.get_mut(&(chunk.hunk, chunk.chunk)) else {
            return false;
        };
        *state = ChunkState::Ready(spans);

        true
    }

    /// The highlights of `chunk`, once they are ready.
    pub fn chunk_spans(&self, chunk: &ChunkRef<'_>) -> Option<&ChunkSpans> {
        let FileSyntax::Parsed { chunks, .. } = self.highlighting.file(chunk.path, chunk.versions)? else {
            return None;
        };

        match chunks.get(&(chunk.hunk, chunk.chunk))? {
            ChunkState::Ready(spans) => Some(spans),
            ChunkState::Requested => None,
        }
    }

    /// Why the file at `path` with the versions `key` shows as plain text, if it is in a language that jujuba
    /// highlights.
    pub fn plain_reason(&self, path: &RepoPath, key: &DiffKey) -> Option<PlainReason> {
        match self.highlighting.file(path, key)? {
            FileSyntax::Plain(reason) => *reason,
            FileSyntax::Parsing { .. } | FileSyntax::Parsed { .. } => None,
        }
    }

    /// The files with rows from one pane's height above the visible rows to one below them, with their full diffs and
    /// the chunks of those rows. They include the rows that the nodes of [`nodes_shown_next`](Self::nodes_shown_next)
    /// would show, so that those draw with their highlights from their first frame. It also returns the files of the
    /// visible rows, in order.
    fn rows_around_view(&self, height: u32) -> (FilesAround, Vec<FileKey>) {
        let document = self.document();
        let heights = self.diff_row_heights();
        let window = heights.window();
        let scroll = self.scrolls.diff_scroll();
        let count = window.len();
        let height_of = |index: u32| heights.height(index);
        let visible_end = scroll.visible_end(count, height, height_of);
        let above_start = scroll.retreat(height, height_of).row;
        let below_end = DiffScroll::row(visible_end).visible_end(count, height, height_of);
        let mut files = HashMap::new();
        document.add_rows(window.rows(above_start..below_end), &mut files);

        for node in self.nodes_shown_next() {
            let window = document.window_of(node);
            let start = window.index(document.layout.rows_of(node).start);
            document.add_rows(window.rows(start.saturating_sub(height)..start + height), &mut files);
        }

        // While a version shows, the stack's document keeps the highlights of its visible rows, so that it shows them
        // at once when the commit shows again.
        if self.interdiff().is_some()
            && let Some(commit) = self
                .head_commit()
                .and_then(|commit| self.stack_document.tree.root().child(commit))
        {
            let stack = &self.stack_document;
            let window = stack.window_of(commit);
            stack.add_rows(window.rows(scroll.row..scroll.row + height), &mut files);
        }

        // The versions that the diff pane may show next get those of the rows that it would show of them.
        for listed in self.documents.listed() {
            if let DocumentKey::Entry { entry, .. } = &listed.key
                && !self.names(&self.selection, &listed.key)
                && let Some((document, rows)) = self.rows_to_show(&self.selection.with_entry(Some(entry.clone())))
            {
                document.add_rows(rows, &mut files);
            }
        }

        let mut visible_files: Vec<(usize, usize)> = Vec::new();
        for row in window.rows(scroll.row..visible_end) {
            if let Some(Row {
                commit,
                item: Item::Rows { file, .. },
                ..
            }) = document.layout.row(row)
                && visible_files.last() != Some(&(commit, file))
            {
                visible_files.push((commit, file));
            }
        }

        let visible_files = visible_files
            .into_iter()
            .map(|(commit, file)| {
                let file = &document.commits[commit].files()[file];

                FileKey::new(&file.path, file.shown_key())
            })
            .collect();

        (files, visible_files)
    }

    /// The nodes of the shown document that a key or two may select next:
    ///
    /// - While a list is open, the two items before and the two after its cursor, as far as the stack's document shows
    ///   them, and nothing else.
    /// - Below the commit level, the two entries before and the two after the head's entry, across commits, with the
    ///   last line of each entry before, where `k` arrives, and the head's commit, which `h` shows from its top.
    /// - At the commit level, the commits before and after the head's commit, and their first files.
    /// - Outside an interdiff, the next node that isn't reviewed, which `r` selects after it marks the selection.
    fn nodes_shown_next(&self) -> Vec<Node<'_, HunkId>> {
        if self.list().is_some() {
            return match self.document_key() {
                DocumentKey::Stack => self.list_nodes_near_head(2).collect(),
                DocumentKey::Entry { .. } | DocumentKey::Combined(_) => Vec::new(),
            };
        }

        let head = self.head_node();
        let mut nodes = Vec::new();

        match head.ancestor(Level::Entry) {
            Some(entry) => {
                nodes.extend(entry.parent());

                for forward in [false, true] {
                    let mut entry = entry;
                    for _ in 0..2 {
                        let Some(next) = next_entry(entry, forward) else {
                            break;
                        };
                        entry = next;
                        nodes.push(entry);

                        if !forward {
                            nodes.extend(entry.descendants(Level::Line).next_back());
                        }
                    }
                }
            }
            None => {
                if let Some(commit) = head.ancestor(Level::Commit)
                    && let Some(root) = commit.parent()
                {
                    // `j` and `k` go around the ends of the commits.
                    let (index, count) = (commit.index_in_parent(), root.children().len());
                    let neighbours = [(index + count - 1) % count, (index + 1) % count];

                    for neighbour in neighbours.into_iter().filter_map(|index| root.child(index)) {
                        nodes.push(neighbour);
                        nodes.extend(neighbour.child(1));
                    }
                }
            }
        }

        if self.interdiff().is_none() {
            nodes.extend(self.next_unreviewed());
        }

        nodes
    }

    /// Whether the versions `versions` of the file at `path` have their syntax, their semantic diff in the semantic
    /// mode, and the highlights of `chunks`, by their hunks and their indices in them, or are known to show without
    /// them.
    fn is_highlighted(
        &self,
        path: &RepoPath,
        versions: &DiffKey,
        mut chunks: impl Iterator<Item = (u32, u32)>,
    ) -> bool {
        match self.highlighting.file(path, versions) {
            None | Some(FileSyntax::Parsing { .. }) => false,
            Some(FileSyntax::Plain(_)) => true,
            Some(FileSyntax::Parsed {
                trees,
                semantic,
                chunks: ready,
            }) => {
                let has_semantic = self.diff_mode() != DiffMode::Semantic
                    || trees.old.is_none()
                    || trees.new.is_none()
                    || matches!(semantic, Some(SemanticState::Ready(_) | SemanticState::Unavailable(_)));

                has_semantic && chunks.all(|chunk| matches!(ready.get(&chunk), Some(ChunkState::Ready(_))))
            }
        }
    }

    /// The document that `selection` names and the rows that the diff pane would show of it, by the follow rule, once
    /// it showed `selection`, if the app holds the document.
    fn rows_to_show(&self, selection: &Selection) -> Option<(&Document, Range<u32>)> {
        let scope = self.scope(selection)?;
        let height = self.diff_body_height();
        let window = self.window(selection, scope);
        let selected = self.diff_selection(selection, scope, &window);
        let first = selected.follow(self.scrolls.first(Pane::Diff), height);

        Some((scope.document, window.rows(first..first + height)))
    }
}

/// The number of rows of a hunk that the workers highlight together.
pub const CHUNK_ROWS: u32 = 32;

/// What the app has of the syntax of a file.
enum FileSyntax {
    /// A worker parses the file's versions, until the request's flag cancels it.
    Parsing { request: u64, cancel: Arc<AtomicBool> },

    /// The trees of the file's versions, with what the app has of the file's semantic diff and of the highlights of its
    /// chunks.
    Parsed {
        trees: Arc<FileTrees>,

        /// The semantic diff, once the app asked for it: in the semantic mode, for a file with both trees.
        semantic: Option<SemanticState>,

        /// The highlights of the chunks around the visible rows, by their hunks and their indices in them.
        chunks: hashbrown::HashMap<(u32, u32), ChunkState>,
    },

    /// The file has no syntax highlighting, for this reason, or because no language matches it.
    Plain(Option<PlainReason>),
}

/// What the app has of the semantic diff of a file.
enum SemanticState {
    /// A worker computes the semantic diff, until the request's flag cancels it.
    Computing {
        request: u64,
        cancel: Arc<AtomicBool>,
    },

    Ready(Arc<SemanticHighlights>),
    Unavailable(NoSemantic),
}

/// A [`FileKey`] by reference, which finds a file without copying its path and its versions, as the diff pane does for
/// each row that it draws. It hashes as the `FileKey` does, because the derived `Hash` of both hashes the path and the
/// versions in this order.
#[derive(Hash)]
struct FileRef<'a> {
    path: &'a RepoPath,
    versions: &'a DiffKey,
}

impl hashbrown::Equivalent<FileKey> for FileRef<'_> {
    fn equivalent(&self, key: &FileKey) -> bool {
        *self.path == key.path && *self.versions == key.versions
    }
}

/// The files around the visible rows.
type FilesAround = HashMap<FileKey, FileAround>;

/// A file around the visible rows.
struct FileAround {
    diff: Arc<PreparedDiff>,

    /// The chunks of the file's rows around the visible ones, by their hunks and their indices in them.
    chunks: HashSet<(u32, u32)>,
}

enum ChunkState {
    Requested,
    Ready(Arc<ChunkSpans>),
}

/// The rows that the app last asked for the syntax of.
#[derive(Clone, Debug, PartialEq, Eq)]
struct AskedFor {
    /// The document that the diff pane showed.
    document: DocumentKey,

    scroll: DiffScroll,

    /// The rows that the diff pane showed of its document.
    window: Window,

    /// The width of the diff pane's body.
    width: u16,

    /// The height of the diff pane's body.
    height: u32,

    wrap: bool,

    /// The layout revision of the shown document, covering split mode and comment changes.
    layout: Revision,
}

impl PreparedDiff {
    /// The language of the file at `path` with this diff, or why the file has no highlighting: `None` when no language
    /// matches it.
    fn language(&self, path: &RepoPath, limit: usize) -> Result<Language, Option<PlainReason>> {
        let Some(text) = &self.text else {
            return Err(None);
        };
        let detection_text = if self.shape.new_id.is_some() {
            &text.new
        } else {
            &text.old
        };
        let exceeds_limit = text.old.len().max(text.new.len()) > limit;
        let language = if exceeds_limit {
            // A known filename is enough to report the size limit, so Helm detection can skip scanning the text.
            Language::detect(path.as_ref(), "").or_else(|| Language::detect(path.as_ref(), detection_text))
        } else {
            Language::detect(path.as_ref(), detection_text)
        }
        .ok_or(None)?;
        if exceeds_limit {
            return Err(Some(PlainReason::AboveSyntaxLimit));
        }
        if matches!(&self.shape.body, ShapeBody::Text(shape) if shape.has_long_lines) {
            return Err(Some(PlainReason::LongLines));
        }

        Ok(language)
    }

    /// The bytes of the old and of the new text that the rows of the chunk at `chunk` of the hunk at `hunk` show.
    fn chunk_ranges(&self, hunk: u32, chunk: u32) -> Option<(Range<usize>, Range<usize>)> {
        let hunk = self.text.as_ref()?.diff.hunk(hunk as usize)?;

        let (mut old, mut new): (Option<Range<usize>>, Option<Range<usize>>) = (None, None);
        let start = (chunk * CHUNK_ROWS) as usize;

        for row in hunk.rows().skip(start).take(CHUNK_ROWS as usize) {
            let side = match row.kind {
                RowKind::Removed { .. } => &mut old,
                RowKind::Context { .. } | RowKind::Added { .. } => &mut new,
            };

            let range = row.byte_range();
            *side = Some(side.as_ref().map_or(range.start, |side| side.start)..range.end);
        }

        Some((old.unwrap_or(0..0), new.unwrap_or(0..0)))
    }
}

impl Document {
    /// Adds the files of the rows `rows`, with their full diffs and the chunks of the rows, to `files`.
    fn add_rows(&self, rows: impl IntoIterator<Item = u32>, files: &mut FilesAround) {
        // The chunk of the previous line, which most lines share, so that only a line of another chunk adds one.
        let mut previous: Option<(usize, usize, usize, u32)> = None;
        for row in rows {
            let Some(Row {
                commit,
                item: Item::Rows { file, hunk, start, .. },
                offset,
            }) = self.layout.row(row)
            else {
                continue;
            };
            for line in self
                .layout
                .lines_of_row(commit, file, hunk, start + offset)
                .into_iter()
                .flatten()
            {
                let chunk = line / CHUNK_ROWS;
                if previous.replace((commit, file, hunk, chunk)) == Some((commit, file, hunk, chunk)) {
                    continue;
                }

                let file = &self.commits[commit].files()[file];
                let Some(full) = &file.full else { continue };

                // The full diff is the one that the file shows, of its own versions or of the outdated ones.
                let key = FileKey::new(&file.path, file.shown_key());
                let around = files.entry(key).or_insert_with(|| FileAround {
                    diff: full.clone(),
                    chunks: HashSet::new(),
                });
                around.chunks.insert((hunk as u32, chunk));
            }
        }
    }
}

/// The entry after `entry` in the document if `forward`, or else the one before it. After the last entry of a commit
/// comes the first entry of the next commit, and before the first entry comes the last entry of the previous commit.
fn next_entry<'t>(entry: Node<'t, HunkId>, forward: bool) -> Option<Node<'t, HunkId>> {
    let commit = entry.parent()?;
    let sibling = |node: Node<'t, HunkId>| {
        let parent = node.parent()?;

        match forward {
            true => parent.child(node.index_in_parent() + 1),
            false => parent.child(node.index_in_parent().checked_sub(1)?),
        }
    };

    sibling(entry).or_else(|| {
        let mut entries = sibling(commit)?.children();

        if forward { entries.next() } else { entries.next_back() }
    })
}

/// The number of files that the diff pane showed last whose syntax and highlights the app keeps.
const KEPT_FILES: usize = 4;
