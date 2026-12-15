//! The diff pane: the rows of the selected entries, or of the whole range while the keys move the commits.

use std::{
    borrow::Cow,
    iter,
    ops::{Range, RangeInclusive},
    sync::LazyLock,
};

use diff::{LineEnding, RowHighlight, RowKind};
use humansize::{BINARY, FormatSizeOptions, format_size};
use itertools::Itertools as _;
use model::{DiffMode, HunkId, LineNumber, RepoPath, Side};
use outline::{Level, Node, Part};
use repo::{CopyKind, EntryId};
use review::{CommentTarget, Progress};
use syntax::Span;

use crate::{
    app::{
        App, CHUNK_ROWS, ChunkRef, Document, ErrorChain, EvolutionPlace, Item, Loading, MatchText, NoSemantic, NodeRef,
        Pane, PlainReason, Pulse, Row, SemanticStatus, SplitMode, Under, Window, origin_label, text::plural,
    },
    commits::{CommitModel, DescriptionLines, DiffKey, DiffState, FileModel, FileStatus},
    content::{DiffShape, FileModeChange, HunkLineCounts, HunkShape, ShapeBody, TextDiff, WholeReason},
    view::panes::{ChangeLabel, PaneComment, PaneFrame, PaneModel},
};

/// How file sizes are formatted in notes, such as `1.5 MiB`.
static SIZE_FORMAT: LazyLock<FormatSizeOptions> = LazyLock::new(|| BINARY.decimal_places(1));

/// What the diff pane shows.
pub struct DiffPane<'a> {
    app: &'a App,
    document: &'a Document,

    /// The rows of the document that the pane shows.
    window: Window,

    body: DiffBody,
    tokens: TokenSelection,
    frame: PaneFrame,
}

impl<'a> DiffPane<'a> {
    /// What the diff pane shows.
    pub fn new(app: &'a App) -> Self {
        let document = app.document();
        let body = match app.document_loading() {
            Some(Loading::Listing { .. }) if !document.has_entries() => DiffBody::Listing,
            Some(Loading::Failed(error)) => DiffBody::Failed(ErrorChain(error.as_ref()).to_string()),
            _ => DiffBody::Lines,
        };

        let window = app.diff_window();
        // The first row of the position marks it, unless the position is on the commit, whose rows the window shows.
        let position = app.position();
        let position_row = match position {
            Part::Node(node) => document.layout.rows_of(node).start,
            Part::Folder(folder) => document.layout.rows_of(folder.first()).start,
        };
        let frame = PaneFrame::new(
            app,
            Pane::Diff,
            0,
            (position.level() > Level::Commit).then(|| window.index(position_row)),
        );

        Self {
            app,
            document,
            window,
            body,
            tokens: TokenSelection::new(app),
            frame,
        }
    }

    /// The notes on what the diff pane doesn't show of `file` and why: that it is only renamed or copied, the tokens
    /// and the syntax of long lines, the syntax of a file that has none, and the diff mode that the file or some of
    /// its hunks show instead of the app's. Each note on a mode names the mode that shows, as in
    /// `line mode: larger than 16 MiB`.
    fn file_notes(&self, file: &FileModel) -> Vec<Cow<'static, str>> {
        let copy = file.copy_source.as_ref().map(|source| match source.kind {
            CopyKind::Rename => "renamed",
            CopyKind::Copy => "copied",
        });
        if let Some(copy) = copy
            && file.is_copy_without_changes()
        {
            return vec![format!("{copy}, no changes").into()];
        }
        let Some(ShapeBody::Text(text)) = file.diff.shape().map(|shape| &shape.body) else {
            return Vec::new();
        };

        let mut notes = Vec::from_iter(copy.map(Cow::Borrowed));
        let limits = self.app.limits();
        let falls_back_to_lines = !text.has_words && self.app.diff_mode() != DiffMode::Line;

        if falls_back_to_lines {
            notes.push(format!("line mode: larger than {}", format_size(limits.word_diff, *SIZE_FORMAT)).into());
        }

        if text.has_long_lines {
            notes.push(
                format!(
                    "no tokens or syntax in lines over {}",
                    format_size(limits.tokenized_line, *SIZE_FORMAT)
                )
                .into(),
            );
        }

        let key = file.shown_key();
        let syntax = match self.app.plain_reason(&file.path, key) {
            // The note on tokens says it.
            Some(PlainReason::LongLines) | None => None,
            Some(reason) => Some(self.plain_reason_note(reason)),
        };

        // A file without syntax has no semantic diff either, for the same reason.
        let semantic = self.app.semantic_status(&file.path, key);

        match syntax {
            Some(syntax)
                if !falls_back_to_lines
                    && matches!(semantic, Some(SemanticStatus::Unavailable(NoSemantic::Plain(_)))) =>
            {
                notes.push(format!("word mode, no syntax: {syntax}").into());
            }
            Some(syntax) => notes.push(format!("no syntax: {syntax}").into()),
            // A file that falls back to the line mode shows no word mode either, so its note on the mode says all.
            None if falls_back_to_lines => {}
            None => notes.extend(self.semantic_note(&file.path, key)),
        }

        notes
    }

    /// What the header of the file at `path` with the versions `key` says of its semantic diff: why the file shows the
    /// word mode instead, or how many of its hunks do.
    fn semantic_note(&self, path: &RepoPath, key: &DiffKey) -> Option<Cow<'static, str>> {
        match self.app.semantic_status(path, key)? {
            SemanticStatus::Unavailable(reason) => {
                let reason = match reason {
                    NoSemantic::NoGrammar => "no grammar for this file".into(),
                    NoSemantic::Plain(reason) => self.plain_reason_note(reason),
                    NoSemantic::Timeout => "the diff took too long".into(),
                    NoSemantic::Failed => "the diff failed".into(),
                };

                Some(format!("word mode: {reason}").into())
            }
            SemanticStatus::Ready(semantic) if !semantic.fallbacks.is_empty() => {
                Some(format!("word mode in {}", plural(semantic.fallbacks.len(), "hunk")).into())
            }
            SemanticStatus::Ready(_) | SemanticStatus::Pending | SemanticStatus::WholeLines => None,
        }
    }

    /// Why a file has no syntax, as its header says it after "no syntax: " or "word mode, no syntax: ".
    fn plain_reason_note(&self, reason: PlainReason) -> Cow<'static, str> {
        let limits = self.app.limits();

        match reason {
            PlainReason::AboveSyntaxLimit => format!("larger than {}", format_size(limits.syntax, *SIZE_FORMAT)).into(),
            PlainReason::LongLines => format!("lines over {}", format_size(limits.tokenized_line, *SIZE_FORMAT)).into(),
            PlainReason::Timeout => "the parse took too long".into(),
            PlainReason::TooLargeToParse => "too large to parse".into(),
            PlainReason::Failed => "the parser failed".into(),
        }
    }

    /// What the pane shows in place of its lines, if anything.
    pub fn body(&self) -> &DiffBody {
        &self.body
    }

    /// What the fields of the header say of the entries of the focus's commit that the pane shows: the selected
    /// entries, or else all of them.
    fn shown_entries(&self) -> Option<DiffHeader<'a>> {
        let commit = self.app.head_node().ancestor(Level::Commit)?;
        let model = self.document.commits.get(commit.index_in_parent())?;
        let first_file = model.first_file_entry();
        let entry_count = model.file_entry(model.files().len());
        let shown = self.app.selected_entries();
        // The shown entries of the commit, as runs of consecutive entries, so that counting them takes a time that
        // grows with the number of runs rather than of entries.
        let runs = match shown {
            Some(entries) => {
                let place = |entry: Node<'_, HunkId>| {
                    (
                        entry.parent().map_or(0, |commit| commit.index_in_parent()),
                        entry.index_in_parent(),
                    )
                };
                let commit = commit.index_in_parent();

                entries
                    .runs_at(&self.document.tree, Level::Entry)
                    .filter_map(|[first, last]| {
                        let ((first_commit, first), (last_commit, last)) = (place(first), place(last));
                        let start = if first_commit < commit { 0 } else { first };
                        let end = if last_commit > commit { entry_count } else { last + 1 };

                        (first_commit <= commit && commit <= last_commit).then_some(start..end)
                    })
                    .collect_vec()
            }
            None => iter::once(0..entry_count).collect_vec(),
        };
        let count: usize = runs.iter().map(ExactSizeIterator::len).sum();
        let one = (count == 1).then(|| runs[0].start);
        let folder = shown.and_then(|entries| {
            match (
                entries.anchor_part(&self.document.tree),
                entries.head_part(&self.document.tree),
            ) {
                (Part::Folder(anchor), Part::Folder(head)) if anchor == head => Some(head),
                _ => None,
            }
        });
        // One file shows its notes in the header, as the pane has no row that starts the file.
        let one_file = one
            .filter(|_| folder.is_none())
            .and_then(|entry| entry.checked_sub(first_file))
            .map(|file| &model.files()[file]);

        let shown = match (folder, one, one_file) {
            (Some(folder), ..) => Shown::Folder(folder.key()),
            (None, _, Some(file)) => Shown::File(FileLabel::of(file)),
            (None, Some(_), None) => Shown::Description,
            (None, None, _) => {
                let descriptions: usize = runs
                    .iter()
                    .map(|run| run.end.min(first_file).saturating_sub(run.start))
                    .sum();

                Shown::Files(count - descriptions)
            }
        };

        let lines = runs
            .iter()
            .map(|run| model.entries_line_counts(run.clone()))
            .fold((0, 0), |(added, removed), (more, fewer)| {
                (added + more, removed + fewer)
            });
        let progress = self.app.document_progress(commit.index_in_parent()).map(|progress| {
            let shown: Progress = runs.iter().map(|run| progress.entries(run.clone())).sum();

            (shown, progress.total)
        });
        // The notes of one file show also when the file is the one entry of a folder.
        let notes = one
            .and_then(|entry| entry.checked_sub(first_file))
            .map_or_else(Vec::new, |file| self.file_notes(&model.files()[file]));

        Some(DiffHeader {
            shown,
            lines: Some(lines),
            progress,
            notes,
            is_inline_for_width: false,
        })
    }

    /// What the row `row` of the document shows.
    fn item(&self, Row { commit, item, offset }: Row) -> Option<DiffItem<'a>> {
        let commit_node = self.document.tree.root().child(commit)?;
        let model = &self.document.commits[commit];
        let is_selected = |node: Option<Node<'_, HunkId>>| node.is_some_and(|node| self.app.is_selected(node));
        let entry = |file: usize| commit_node.child(model.file_entry(file));
        let child = |node: Option<Node<'a, HunkId>>, index: usize| node?.child(index);
        let of_total = |progress: Progress| {
            let total = self.app.document_progress(commit)?.total;

            progress.is_known().then_some((progress, total))
        };

        Some(match item {
            Item::DescriptionHeader => {
                model.description()?;

                DiffItem::DescriptionHeader {
                    change: ChangeLabel {
                        id: &model.change,
                        prefix_len: self
                            .app
                            .commit_model(&model.change)
                            .map_or(0, |commit| commit.details.change_id_prefix_len),
                    },
                    progress: self
                        .app
                        .document_progress(commit)
                        .and_then(|progress| of_total(progress.description?)),
                    is_selected: is_selected(commit_node.child(0)),
                }
            }

            Item::DescriptionLines { start, .. } => {
                let line = start + offset;
                let hunk = child(commit_node.child(0), 0);
                let node = child(hunk, line as usize);
                let description = model.description()?;
                let selected_tokens = self.tokens.of(node);
                // An interdiff shows the change of the description as a diff, which shows as a file's hunk does.
                if let DescriptionLines::Diff(diff) = &description.lines {
                    let row = diff.hunk().row(line as usize)?;
                    return Some(DiffItem::Rows {
                        sides: RowSides::Inline(DiffSide {
                            is_selected: is_selected(node),
                            line: SideLine::Text(DiffText {
                                kind: row.kind,
                                text: row.text,
                                ending: None,
                                changed: DiffText::changed_in(row, diff.text.words.as_ref()),
                                syntax: None,
                                syntax_start: 0,
                                matches: &[],
                                commented: Vec::new(),
                                selected_tokens,
                            }),
                        }),
                        number_width: Some(diff.text.number_width()),
                        is_whole_file: false,
                    });
                }

                let text = description.line(line as usize);

                DiffItem::DescriptionLine {
                    number: line + 1,
                    line_count: hunk.map_or(1, |hunk| hunk.children().len().max(1)),
                    text,
                    is_selected: is_selected(node),
                    selected_tokens,
                    matches: self.app.matches_on(
                        self.app.document_key(),
                        NodeRef::line(commit as u32, 0, 0, line),
                        MatchText::Description(&description.text),
                    ),
                    commented: self
                        .document
                        .placements
                        .commented_bytes(commit, 0, Side::New, LineNumber::from_index(line), text.len())
                        .collect(),
                }
            }

            Item::DescriptionPlaceholder => {
                let description = model.description()?;

                DiffItem::DescriptionPlaceholder {
                    is_unchanged: matches!(description.lines, DescriptionLines::Unchanged),
                    title: description.title(),
                    is_selected: is_selected(child(child(commit_node.child(0), 0), 0)),
                }
            }

            Item::File { file } => {
                let file_model = &model.files()[file];

                DiffItem::FileHeader {
                    file: FileLabel::of(file_model),
                    path_matches: self.app.matches_on(
                        self.app.document_key(),
                        NodeRef::entry(commit as u32, model.file_entry(file) as u32),
                        MatchText::Path(&file_model.path),
                    ),
                    progress: self
                        .app
                        .document_progress(commit)
                        .and_then(|progress| of_total(progress.files[file])),
                    notes: self.file_notes(file_model),
                    is_selected: is_selected(entry(file)),
                }
            }

            Item::DiffPlaceholder { file } => DiffItem::DiffPlaceholder {
                error: match &model.files()[file].diff {
                    DiffState::Failed(error) => Some(ErrorChain(error.as_ref()).to_string()),
                    DiffState::Pending | DiffState::Ready(_) | DiffState::Outdated { .. } => None,
                },
            },

            Item::Hunk { file, hunk } => {
                let file_model = &model.files()[file];
                let ShapeBody::Text(shape) = &file_model.diff.shape()?.body else {
                    return None;
                };
                let hunk_shape = &shape.hunks[hunk];

                DiffItem::HunkHeader {
                    header: hunk_header(hunk_shape),
                    // A hunk of the combined diff of several commits belongs to no one commit, so it has no mark of
                    // its own.
                    is_reviewed: (!model.is_combined()).then(|| {
                        self.app
                            .is_hunk_reviewed(&model.change, &file_model.path, hunk_shape.id)
                    }),
                    fallback: self
                        .app
                        .semantic_fallback(&file_model.path, file_model.shown_key(), hunk_shape.id)
                        .map(|reason| reason.to_string()),
                    is_selected: is_selected(child(entry(file), hunk)),
                    is_split: self.document.layout.splits(file_model),
                }
            }

            Item::Rows { file, hunk, start, .. } => {
                let file_model = &model.files()[file];
                let hunk_node = child(entry(file), hunk);
                let [old, new] = self.document.layout.lines_of_row(commit, file, hunk, start + offset);
                let node = |line: Option<u32>| line.and_then(|line| hunk_node?.child(line as usize));
                let side = |line: Option<u32>, side: Option<Side>| DiffSide {
                    // Where one side has no line, that side shows the selection of the hunk.
                    is_selected: self.tokens.ends.is_none() && is_selected(node(line).or(hunk_node)),
                    line: line.map_or(SideLine::Empty, |line| {
                        let line_ref = NodeRef::line(commit as u32, model.file_entry(file) as u32, hunk as u32, line);

                        self.file_line(file_model, line_ref, side, self.tokens.of(node(Some(line))))
                    }),
                };

                DiffItem::Rows {
                    sides: match self.document.layout.splits(file_model) {
                        true => RowSides::Split {
                            old: side(old, Some(Side::Old)),
                            new: side(new, Some(Side::New)),
                        },
                        false => RowSides::Inline(side(old, None)),
                    },
                    number_width: file_model
                        .full
                        .as_ref()
                        .and_then(|full| full.text.as_ref())
                        .map(TextDiff::number_width),
                    is_whole_file: file_model.status != FileStatus::Modified,
                }
            }

            Item::Whole { file } => {
                let file_model = &model.files()[file];

                DiffItem::Whole {
                    // A file that is only copied or renamed says so in its header.
                    note: file_model
                        .diff
                        .shape()
                        .and_then(whole_note)
                        .filter(|_| !file_model.is_copy_without_changes()),
                    is_selected: is_selected(child(child(entry(file), 0), 0)),
                }
            }

            Item::ModeChange { file, hunk } => {
                let file_model = &model.files()[file];
                let (_, mode) = file_model.diff.shape()?.mode_hunk()?;

                DiffItem::HunkHeader {
                    header: mode_change_label(mode).to_owned(),
                    is_reviewed: (!model.is_combined())
                        .then(|| self.app.is_hunk_reviewed(&model.change, &file_model.path, mode.id())),
                    fallback: None,
                    is_selected: is_selected(child(child(entry(file), hunk), 0)),
                    is_split: false,
                }
            }

            Item::Comment { slot, .. } => {
                let placed = self.document.placements.comment(commit, slot);
                // Side by side, a comment on a line of a hunk shows on the half of its side.
                let is_split = match placed.under {
                    // The entries of the files follow the description's.
                    Under::Line { entry, .. } => entry
                        .checked_sub(model.first_file_entry())
                        .is_some_and(|file| self.document.layout.splits(&model.files()[file])),
                    Under::Entry(_) => false,
                };

                let comment = PaneComment::at(self.app, placed.id, offset)?;

                DiffItem::Comment {
                    half: is_split.then_some(match self.app.comments().target(placed.id) {
                        Some(CommentTarget::Text { side, .. }) => *side,
                        _ => Side::New,
                    }),
                    comment,
                }
            }
        })
    }

    /// The line `line` of `file`, as the side `side` of a row side by side shows it, or as an inline row does.
    fn file_line(
        &self,
        file: &'a FileModel,
        line: NodeRef,
        side: Option<Side>,
        selected_tokens: SelectedTokens,
    ) -> SideLine<'a> {
        let (hunk, row_index) = (line.hunk.unwrap_or_default(), line.line.unwrap_or_default());
        let Some((full, text)) = file.full.as_ref().and_then(|full| Some((full, full.text.as_ref()?))) else {
            return SideLine::Loading;
        };
        let (Some(diff_hunk), ShapeBody::Text(shape)) = (text.diff.hunk(hunk as usize), &full.shape.body) else {
            return SideLine::Empty;
        };
        let Some(row) = diff_hunk.row(row_index as usize) else {
            return SideLine::Empty;
        };

        let spans = self
            .app
            .chunk_spans(&ChunkRef {
                path: &file.path,
                versions: file.shown_key(),
                hunk,
                chunk: row_index / CHUNK_ROWS,
            })
            .map(|spans| match row.kind {
                RowKind::Removed { .. } => &spans.old[..],
                RowKind::Context { .. } | RowKind::Added { .. } => &spans.new[..],
            });
        // A context row shows the new side's line, except on the old side of a row side by side.
        let (commented_side, number) = match (row.kind, side) {
            (RowKind::Removed { old }, _) | (RowKind::Context { old, .. }, Some(Side::Old)) => (Side::Old, old),
            (RowKind::Context { new, .. } | RowKind::Added { new }, _) => (Side::New, new),
        };

        SideLine::Text(DiffText {
            kind: row.kind,
            text: row.text,
            ending: match row.ending {
                LineEnding::Missing => Some(EndingNote::NoNewline),
                LineEnding::CrLf if shape.shows_crlf(&shape.hunks[hunk as usize], row_index) => Some(EndingNote::CrLf),
                LineEnding::CrLf | LineEnding::Lf => None,
            },
            changed: DiffText::changed_in(row, self.app.row_highlights(&file.path, file.shown_key(), text)),
            syntax: spans,
            syntax_start: row.byte_range().start,
            matches: self
                .app
                .matches_on(self.app.document_key(), line, MatchText::File(file.shown_key())),
            commented: self
                .document
                .placements
                .commented_bytes(
                    line.commit as usize,
                    line.entry.unwrap_or_default() as usize,
                    commented_side,
                    number,
                    row.text.len(),
                )
                .collect(),
            selected_tokens,
        })
    }

    /// The pulse of the row that shows `item` of the commit at `commit`, while it fades: that of its description or of
    /// its hunk. Only the changes of the stack's commits pulse, and an interdiff's rows belong to none of them.
    fn pulse(&self, commit: usize, item: Item) -> Option<Pulse> {
        if self.app.interdiff().is_some() {
            return None;
        }

        let model = &self.document.commits[commit];

        match item {
            Item::DescriptionHeader | Item::DescriptionLines { .. } | Item::DescriptionPlaceholder => {
                self.app.description_pulse(&model.change)
            }
            Item::Hunk { file, hunk } | Item::Rows { file, hunk, .. } => {
                let file_model = &model.files()[file];
                let ShapeBody::Text(shape) = &file_model.diff.shape()?.body else {
                    return None;
                };
                self.app
                    .hunk_pulse(&model.change, &file_model.path, shape.hunks[hunk].id)
            }
            Item::ModeChange { file, .. } => {
                let file_model = &model.files()[file];
                let (_, mode) = file_model.diff.shape()?.mode_hunk()?;

                self.app.hunk_pulse(&model.change, &file_model.path, mode.id())
            }
            _ => None,
        }
    }
}

impl<'a> PaneModel for DiffPane<'a> {
    type Header = DiffHeader<'a>;
    type Line = DiffLine<'a>;

    fn header(&self) -> DiffHeader<'a> {
        let header = match self.app.interdiff() {
            Some(_) => {
                let entry = self.app.shown_evolution_entry();

                Some(DiffHeader {
                    shown: Shown::Version {
                        place: self.app.shown_evolution_place(),
                        at: entry.and_then(|entry| Some(entry.timestamp.as_ref()?.timestamp())),
                        // The versions of the change since the review already say what it is.
                        origin: entry
                            .filter(|entry| *entry.id() != EntryId::SinceReview)
                            .map(origin_label),
                    },
                    lines: Some(self.document.commits.first().map_or((0, 0), CommitModel::line_counts)),
                    progress: None,
                    notes: Vec::new(),
                    is_inline_for_width: false,
                })
            }
            None => self.shown_entries(),
        };

        DiffHeader {
            // Side by side needs a wide pane, and a narrower one shows the hunks inline.
            is_inline_for_width: self.app.view_options().split == SplitMode::Auto
                && self.app.diff_layout_mode() == SplitMode::Inline,
            ..header.unwrap_or(DiffHeader {
                shown: Shown::Nothing,
                lines: None,
                progress: None,
                notes: Vec::new(),
                is_inline_for_width: false,
            })
        }
    }

    fn len(&self) -> usize {
        match self.body {
            DiffBody::Lines => self.window.len() as usize,
            DiffBody::Listing | DiffBody::Failed(_) => 0,
        }
    }

    fn line(&self, index: usize) -> Option<DiffLine<'a>> {
        if index >= self.len() {
            return None;
        }

        let row = self.document.layout.row(self.window.row(index as u32))?;
        let (commit, item) = (row.commit, row.item);

        Some(DiffLine {
            item: self.item(row)?,
            pulse: self.pulse(commit, item),
        })
    }

    fn frame(&self) -> PaneFrame {
        self.frame
    }
}

/// What the diff pane shows in its body.
#[derive(Debug, PartialEq, Eq)]
pub enum DiffBody {
    /// A worker lists the files of the document, which has no entries yet.
    Listing,

    /// The files of the document failed to list, with the error's chain of causes.
    Failed(String),

    /// The lines of the document.
    Lines,
}

/// The header of the diff pane.
#[derive(Debug, PartialEq)]
pub struct DiffHeader<'a> {
    pub shown: Shown<'a>,

    /// The lines that what the pane shows adds and removes, as far as the diffs are ready.
    pub lines: Option<(u32, u32)>,

    /// The progress of the shown entries, and that of all entries of their commit.
    pub progress: Option<(Progress, Progress)>,

    /// The notes of the one file that the pane shows alone, which has no row that starts it.
    pub notes: Vec<Cow<'static, str>>,

    /// Whether the hunks show inline only because the pane is too narrow to show them side by side.
    pub is_inline_for_width: bool,
}

/// What the diff pane shows, as its header names it.
#[derive(Debug, PartialEq)]
pub enum Shown<'a> {
    /// No commit.
    Nothing,

    /// The description alone.
    Description,

    /// One file alone.
    File(FileLabel<'a>),

    /// Everything under the folder of this directory.
    Folder(&'a RepoPath),

    /// Several entries, of which this many are files.
    Files(usize),

    /// A version of the commit, as the change from the version before it.
    Version {
        /// The place of the version in the commit's evolution.
        place: Option<EvolutionPlace>,

        /// When the version was made.
        at: Option<jiff::Timestamp>,

        /// What made the version, unless its place says it.
        origin: Option<&'a str>,
    },
}

/// A file as the diff pane names it: by its path, after the path that it was renamed or copied from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileLabel<'a> {
    pub path: &'a RepoPath,
    pub copied_from: Option<&'a RepoPath>,
}

impl<'a> FileLabel<'a> {
    fn of(file: &'a FileModel) -> Self {
        Self {
            path: &file.path,
            copied_from: file.copy_source.as_ref().map(|source| &source.path),
        }
    }
}

/// A line of the diff pane.
#[derive(Debug, PartialEq)]
pub struct DiffLine<'a> {
    pub item: DiffItem<'a>,

    /// The pulse of the line's description or hunk, which a reload changed, while it fades.
    pub pulse: Option<Pulse>,
}

/// What a line of the diff pane shows.
#[derive(Debug, PartialEq)]
pub enum DiffItem<'a> {
    /// The row that starts a commit's description.
    DescriptionHeader {
        change: ChangeLabel<'a>,

        /// The progress of the description, once it is known, and that of the whole commit.
        progress: Option<(Progress, Progress)>,

        is_selected: bool,
    },

    /// A line of a description.
    DescriptionLine {
        /// The number of the line in the description, from 1.
        number: u32,

        /// The number of lines of the description, which the widest line number has.
        line_count: usize,

        text: &'a str,
        is_selected: bool,
        selected_tokens: SelectedTokens,

        /// The bytes of `text` that the matches of the search cover, in order.
        matches: &'a [Range<u32>],

        /// The bytes of `text` that comments refer to.
        commented: Vec<Range<usize>>,
    },

    /// The one line that shows in place of a description's lines when it has none to show.
    DescriptionPlaceholder {
        /// Whether an interdiff leaves the description unchanged, rather than the description being empty.
        is_unchanged: bool,

        /// The first line of the description, which is empty for a commit without one.
        title: &'a str,

        is_selected: bool,
    },

    /// The row that starts a file.
    FileHeader {
        file: FileLabel<'a>,

        /// The bytes of the file's path that the matches of the search cover, in order.
        path_matches: &'a [Range<u32>],

        /// The progress of the file, once it is known, and that of the whole commit.
        progress: Option<(Progress, Progress)>,

        /// What the pane doesn't show of the file and why.
        notes: Vec<Cow<'static, str>>,

        is_selected: bool,
    },

    /// What stands in for the hunks of a file whose diff isn't ready, or failed with this error.
    DiffPlaceholder { error: Option<String> },

    /// The header of a hunk.
    HunkHeader {
        /// The lines that the hunk covers on each side, as `git diff` writes them.
        header: String,

        /// Whether the hunk is reviewed, or `None` for a hunk of the combined diff of several commits, which has no
        /// mark of its own.
        is_reviewed: Option<bool>,

        /// Why the semantic mode shows the hunk with the word mode's highlights, if it does.
        fallback: Option<String>,

        is_selected: bool,

        /// Whether the hunk's rows show side by side.
        is_split: bool,
    },

    /// A row of a hunk: a line inline, or a line on each side.
    Rows {
        sides: RowSides<'a>,

        /// The number of digits of the largest line number of the file's diff, or `None` until the app has its text.
        number_width: Option<usize>,

        /// Whether the file is added or deleted, so that all of its rows are changed.
        is_whole_file: bool,
    },

    /// The one line of a file without hunks of text, which describes the change.
    Whole { note: Option<String>, is_selected: bool },

    /// A line of a comment's text.
    Comment {
        comment: PaneComment<'a>,

        /// The side whose half shows the comment, where the rows show side by side.
        half: Option<Side>,
    },
}

/// The sides of a row of a hunk.
#[derive(Debug, PartialEq)]
pub enum RowSides<'a> {
    /// One line, with the numbers of both sides.
    Inline(DiffSide<'a>),

    /// The line of the old side on the left, and that of the new side on the right.
    Split { old: DiffSide<'a>, new: DiffSide<'a> },
}

/// A side of a row of a hunk.
#[derive(Debug, PartialEq)]
pub struct DiffSide<'a> {
    /// Whether the side shows as selected. While tokens are selected, only they do.
    pub is_selected: bool,

    pub line: SideLine<'a>,
}

/// What a side of a row shows.
#[derive(Debug, PartialEq)]
pub enum SideLine<'a> {
    /// Nothing, as where the other side has a line that this side lacks.
    Empty,

    /// The app doesn't have the text of the file yet.
    Loading,

    Text(DiffText<'a>),
}

/// A line of a diff.
#[derive(Debug, PartialEq)]
pub struct DiffText<'a> {
    /// Whether the line is unchanged, removed or added, with its line numbers.
    pub kind: RowKind,

    pub text: &'a str,

    /// What the line says of its line ending, if that is worth saying.
    pub ending: Option<EndingNote>,

    /// What the diff mode highlights as changed within the line.
    pub changed: RowHighlight<'a>,

    /// The syntax's spans of the line's side of its chunk, in order, whose bytes count from the start of the file's
    /// text, or `None` without syntax.
    pub syntax: Option<&'a [Span]>,

    /// The byte of the file's text at which `text` starts.
    pub syntax_start: usize,

    /// The bytes of `text` that the matches of the search cover, in order.
    pub matches: &'a [Range<u32>],

    /// The bytes of `text` that comments refer to.
    pub commented: Vec<Range<usize>>,

    pub selected_tokens: SelectedTokens,
}

impl<'a> DiffText<'a> {
    /// What a diff mode with the highlights `highlights` highlights as changed within `row`. Without highlights, a changed
    /// line is changed as a whole.
    fn changed_in(row: diff::Row<'a>, highlights: Option<&'a diff::Highlights>) -> RowHighlight<'a> {
        match highlights {
            _ if matches!(row.kind, RowKind::Context { .. }) => RowHighlight::Ranges(&[]),
            Some(highlights) => highlights.row(&row),
            None => RowHighlight::WholeLine,
        }
    }
}

/// What a line of a diff says of its line ending.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EndingNote {
    /// The line is the last one of its text and has no line ending.
    NoNewline,

    /// The line ends with a carriage return and a line feed, where the lines around it don't.
    CrLf,
}

/// The tokens of a line that the selection holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SelectedTokens {
    None,
    All,

    /// The tokens at these indices of the line.
    Some(RangeInclusive<usize>),
}

/// The selected tokens, when the selection is at the token level: their ends, in document order.
struct TokenSelection {
    ends: Option<(TokenEnd, TokenEnd)>,
}

impl TokenSelection {
    fn new(app: &App) -> Self {
        let Some((nodes, tree)) = app.selected_nodes().filter(|(nodes, _)| nodes.level() == Level::Token) else {
            return Self { ends: None };
        };
        let (anchor, head) = (TokenEnd::of(nodes.anchor(tree)), TokenEnd::of(nodes.head(tree)));

        Self {
            ends: Some(if anchor <= head { (anchor, head) } else { (head, anchor) }),
        }
    }

    /// The selected tokens of `line`: all of them, those in a range, or none.
    fn of(&self, line: Option<Node<'_, HunkId>>) -> SelectedTokens {
        let (Some((first, last)), Some(line)) = (self.ends, line) else {
            return SelectedTokens::None;
        };
        let line = LinePlace::of(line);
        if !(first.line..=last.line).contains(&line) {
            return SelectedTokens::None;
        }

        match (line == first.line, line == last.line) {
            (false, false) => SelectedTokens::All,
            (true, false) => SelectedTokens::Some(first.token..=usize::MAX),
            (false, true) => SelectedTokens::Some(0..=last.token),
            (true, true) => SelectedTokens::Some(first.token..=last.token),
        }
    }
}

/// An end of the selected tokens, which orders as the tokens follow each other in the document.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct TokenEnd {
    line: LinePlace,

    /// The index of the token in its line.
    token: usize,
}

impl TokenEnd {
    /// The end at `token`, a node at the token level.
    fn of(token: Node<'_, HunkId>) -> Self {
        Self {
            line: token.parent().map(LinePlace::of).unwrap_or_default(),
            token: token.index_in_parent(),
        }
    }
}

/// The place of a line in the document, which orders as the lines follow each other in the document. Side by side, the
/// two lines of a row have different places.
#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
struct LinePlace {
    commit: usize,
    entry: usize,

    /// The index of the line's hunk in its entry, or 0 for a description's line.
    hunk: usize,

    /// The index of the line among the lines of its hunk.
    line: usize,
}

impl LinePlace {
    /// The place of `line`, a node at the line level.
    fn of(line: Node<'_, HunkId>) -> Self {
        let index = |level| line.ancestor(level).map_or(0, Node::index_in_parent);

        Self {
            commit: index(Level::Commit),
            entry: index(Level::Entry),
            hunk: index(Level::Hunk),
            line: line.index_in_parent(),
        }
    }
}

/// The hunk's header, as `git diff` writes it, where a side without lines starts at the line before.
fn hunk_header(hunk: &HunkShape) -> String {
    let side = |start: LineNumber, count: u32| {
        let start = if count == 0 { start.get() - 1 } else { start.get() };

        format!("{start},{count}")
    };
    let HunkLineCounts {
        context,
        removed,
        added,
    } = hunk.line_counts;

    format!(
        "@@ -{} +{} @@",
        side(hunk.old_start, context + removed),
        side(hunk.new_start, context + added)
    )
}

/// What a file without hunks of text shows instead: why, and its sizes.
fn whole_note(shape: &DiffShape) -> Option<String> {
    let ShapeBody::Whole {
        reason,
        old_size,
        new_size,
        ..
    } = &shape.body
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

    let note = match shape.mode_change() {
        Some(mode) if *reason == WholeReason::NoTextChange => mode_change_label(mode),
        _ => whole_reason_note(*reason),
    };

    Some(if sizes.is_empty() {
        note.to_owned()
    } else {
        format!("{note} · {sizes}")
    })
}

fn mode_change_label(mode: FileModeChange) -> &'static str {
    match mode.is_executable() {
        true => "Executable bit set",
        false => "Executable bit removed",
    }
}

fn whole_reason_note(reason: WholeReason) -> &'static str {
    match reason {
        WholeReason::Binary => "Binary",
        WholeReason::TooLarge => "Too large to diff",
        WholeReason::NoTextChange => "No change to the text",
        WholeReason::NoNetChange => "No net change in selected commits",
    }
}
