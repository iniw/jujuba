//! Draws the diff pane: the visible rows of the layout, from the scroll position down.

use std::{
    iter,
    ops::{Range, RangeInclusive},
};

use diff::{Highlights, LineEnding, RowHighlight, RowKind};
use itertools::Itertools as _;
use model::{DiffMode, HunkId, LineNumber, RepoPath, Side};
use outline::{Level, Node, Part};
use ratatui::{
    Frame,
    buffer::Buffer,
    layout::{Position, Rect},
    style::Style,
};
use repo::{CopyKind, EntryId};
use review::{CommentTarget, Progress};
use syntax::Span;

use crate::{
    app::{
        App, CHUNK_ROWS, ChunkRef, ErrorChain, EvolutionPlace, Focused, Item, Loading, MatchText, NoSemantic, NodeRef,
        Pane, PlainReason, Pulse, Row, SemanticStatus, SplitMode, Under, origin_label,
    },
    commits::{CommitModel, DescriptionLines, DiffKey, DiffState, FileModel, FileStatus, index32},
    content::{DiffShape, ShapeBody, TextDiff},
    view::{
        Scrollbar, comments, display_title, draw_pane_border,
        fields::{self, Field, Kind},
        plural, pulse, text, theme,
    },
};

/// Draws the diff pane in `area`, and returns the furthest column it can scroll to horizontally.
pub(super) fn draw(app: &App, frame: &mut Frame, area: Rect) -> u16 {
    if area.is_empty() {
        return 0;
    }

    let focused = app.focused() == Focused::Pane(Pane::Diff);
    let body = draw_pane_border(frame, area, header(app), focused);

    let document = app.document();
    match app.document_loading() {
        Some(Loading::Listing { .. }) if !document.has_entries() => {
            text::write(frame.buffer_mut(), body, "  Diffing…", |_| theme::DIM);
            return 0;
        }
        Some(Loading::Failed(error)) => {
            text::write(
                frame.buffer_mut(),
                body,
                &format!("  {}", ErrorChain(error.as_ref())),
                |_| theme::ERROR,
            );
            return 0;
        }
        _ => {}
    }

    let window = app.diff_window();
    let scroll = app.scrolls().first(Pane::Diff);
    // The first row of the position marks it, unless the position is on the commit, whose rows the window shows.
    let position = app.position();
    let position_row = match position {
        Part::Node(node) => document.layout.rows_of(node).start,
        Part::Folder(folder) => document.layout.rows_of(folder.first()).start,
    };
    Scrollbar {
        count: window.len(),
        first: scroll,
        mark: (position.level() > Level::Commit).then(|| window.index(position_row)),
    }
    .draw(frame, area, focused);
    let tokens = TokenSelection::new(app);
    let mut bound = text::ScrollBound::new(app.scrolls().column(Pane::Diff));
    let buffer = frame.buffer_mut();
    for (y, row) in (body.top()..body.bottom()).zip(window.rows(scroll..scroll + u32::from(body.height))) {
        if let Some(row @ Row { commit, item, .. }) = document.layout.row(row) {
            let line = Rect { y, height: 1, ..body };
            draw_item(app, buffer, line, row, &tokens, &mut bound);
            if let Some(pulse) = row_pulse(app, commit, item) {
                pulse::draw(buffer, line, pulse.progress(), app.truecolor());
            }
        }
    }

    bound.max()
}

/// The node that the row at `position` of the pane's body `body` shows: the line of a row, the hunk of a hunk's header,
/// the entry of a description's or a file's header, or the node that a comment shows under.
pub(super) fn node_at(app: &App, body: Rect, position: Position) -> Option<Node<'_, HunkId>> {
    let document = app.document();
    let window = app.diff_window();
    let index = app.scrolls().first(Pane::Diff) + u32::from(position.y - body.y);
    let row = window.rows(index..index + 1).next()?;
    match document.layout.row(row)? {
        Row {
            commit,
            item: Item::Comment { slot, .. },
            ..
        } => app.comment_node(app.layout().comment(commit, slot).id),
        // Side by side, the right half of a row shows the line of the new side.
        _ => document.node_at(row, position.x >= body.x + body.width / 2),
    }
}

/// The selected tokens, when the selection is at the token level: the line and the token index of each end, in
/// document order.
struct TokenSelection {
    ends: Option<(TokenEnd, TokenEnd)>,
}

impl TokenSelection {
    fn new(app: &App) -> Self {
        let Some((nodes, tree)) = app.selected_nodes().filter(|(nodes, _)| nodes.level() == Level::Token) else {
            return Self { ends: None };
        };

        let end = |token: Node<'_, HunkId>| (token.parent().map_or([0; 4], line_place), token.index_in_parent());
        let (anchor, head) = (end(nodes.anchor(tree)), end(nodes.head(tree)));

        Self {
            ends: Some(if anchor <= head { (anchor, head) } else { (head, anchor) }),
        }
    }

    /// The selected tokens of `line`: all of them, those in a range, or none.
    fn of(&self, line: Option<Node<'_, HunkId>>) -> SelectedTokens {
        let (Some(((first_line, first), (last_line, last))), Some(line)) = (self.ends, line) else {
            return SelectedTokens::None;
        };
        let line = line_place(line);
        if !(first_line..=last_line).contains(&line) {
            return SelectedTokens::None;
        }

        match (line == first_line, line == last_line) {
            (false, false) => SelectedTokens::All,
            (true, false) => SelectedTokens::Some(first..=usize::MAX),
            (false, true) => SelectedTokens::Some(0..=last),
            (true, true) => SelectedTokens::Some(first..=last),
        }
    }
}

/// An end of the selected tokens: the place of its line in the document, and its index in the line.
type TokenEnd = (LinePlace, usize);

/// The place of a line in the document: the indices of its commit, its entry, its hunk, or 0 for a description's line,
/// and the line among its parent's children. Side by side, the two lines of a row have different places, as they
/// follow each other in the document.
type LinePlace = [usize; 4];

/// The tokens of a line that the selection holds.
enum SelectedTokens {
    None,
    All,
    Some(RangeInclusive<usize>),
}

impl SelectedTokens {
    /// The byte ranges of the selected tokens of `text`, as far as `width` cells can show it, so that a long line
    /// costs no more than a short one.
    fn bytes(&self, text: &str, columns: usize) -> Vec<Range<usize>> {
        let SelectedTokens::Some(selected) = self else {
            return Vec::new();
        };
        let drawable = &text[..text.floor_char_boundary(columns * text::BYTES_PER_CELL)];

        diff::words(drawable)
            .enumerate()
            .skip(*selected.start())
            .take_while(|(index, _)| selected.contains(index))
            .map(|(_, range)| range)
            .collect()
    }

    /// `style`, with the selection's highlight if `byte` is in a selected token of `bytes`.
    fn style(&self, style: Style, bytes: &[Range<usize>], byte: usize) -> Style {
        let is_selected = match self {
            Self::None => false,
            Self::All => true,
            Self::Some(_) => bytes.iter().any(|range| range.contains(&byte)),
        };

        if is_selected {
            style.patch(theme::SELECTED_TOKEN)
        } else {
            style
        }
    }
}

/// The halves of a row of a hunk side by side: the old side on the left and the new side on the right, with a separator
/// between them, in the same column on every row of the pane.
struct Halves {
    left: Rect,
    separator: Rect,
    right: Rect,
}

impl Halves {
    /// The halves of `area`, a row of the diff pane, while the pane shows the hunks of `file` side by side.
    fn of(app: &App, area: Rect, file: &FileModel) -> Option<Self> {
        if !app.layout().splits(file) {
            return None;
        }
        let half = area.width / 2;
        let left = Rect {
            width: half.saturating_sub(1),
            ..area
        };
        let separator = Rect {
            x: area.x + left.width,
            width: half.min(1),
            ..area
        };

        Some(Self {
            left,
            separator,
            right: text::from_column(area, area.x + half),
        })
    }

    /// Draws the separator, with the selection's background when both halves have it.
    fn draw_separator(&self, buffer: &mut Buffer, selected: bool) {
        if selected {
            buffer.set_style(self.separator, theme::SELECTED);
        }
        text::write(buffer, self.separator, "│", |_| theme::DIM);
    }
}

/// What styles the text of a diff row, besides the kind of the row.
struct RowStyling<'a> {
    /// The changes in the row's line, without which the whole line shows as changed.
    highlights: Option<&'a Highlights>,

    /// The syntax's spans of the row's line.
    spans: Option<&'a [Span]>,

    /// The search's matches in the row's line.
    matches: &'a [Range<u32>],

    /// The bytes of the row's line that comments refer to.
    commented: &'a [Range<usize>],

    /// The tokens of the row's line that the selection holds.
    selected: &'a SelectedTokens,

    /// The first column of text that the pane shows.
    column: u16,
}

/// The fields of the pane's header: the entries that the pane shows, or the version with its place in the evolution,
/// age, origin and line counts, and whether the hunks show inline because the pane is too narrow for side by side.
fn header(app: &App) -> Vec<Field> {
    let document = app.document();
    let mut header = vec![Field::name("Diff")];
    match app.interdiff() {
        Some(_) => {
            if let Some(place) = app.shown_evolution_place() {
                header.push(Field::text(Kind::Place, version(&place)));
            }
            if let Some(entry) = app.shown_evolution_entry() {
                if let Some(timestamp) = &entry.timestamp {
                    header.push(Field::age(timestamp.timestamp(), app.now().timestamp));
                }
                // The versions of the change since the review already say what it is.
                if *entry.id() != EntryId::SinceReview {
                    header.push(Field::text(Kind::Subject, origin_label(entry)));
                }
            }
            header.push(Field::lines(
                document.commits.first().map_or((0, 0), CommitModel::line_counts),
            ));
        }
        None => header.extend(shown_entries_header(app)),
    }

    // Side by side needs a wide pane, and a narrower one shows the hunks inline.
    if app.view_options().split == SplitMode::Auto && app.diff_layout_mode() == SplitMode::Inline {
        header.push(Field::text(Kind::Note, "inline: too narrow"));
    }

    header
}

/// The version at `place` in the evolution, such as `Version 3 of 5`, with a ✓ on the version that the user last
/// reviewed.
fn version(place: &EvolutionPlace) -> String {
    match place {
        EvolutionPlace::Version {
            number,
            recorded,
            reviewed,
        } => {
            let mark = if *reviewed { " ✓" } else { "" };
            format!("Version {number} of {recorded}{mark}")
        }
        EvolutionPlace::SinceReview => "Since your review".to_owned(),
        EvolutionPlace::Unlisted | EvolutionPlace::Nowhere { .. } => place.to_string(),
    }
}

/// The fields that describe the entries of the focus's commit that the diff pane shows: the selected entries, or else
/// all of them. The fields say what the entries are (the path of one file or folder, the description, or how many
/// files show), the lines that they add and remove, their progress, and the notes of one file.
fn shown_entries_header(app: &App) -> Vec<Field> {
    let document = app.document();
    let Some(commit) = app.head_node().ancestor(Level::Commit) else {
        return Vec::new();
    };
    let Some(model) = document.commits.get(commit.index_in_parent()) else {
        return Vec::new();
    };
    let first_file = model.first_file_entry();
    let entry_count = model.file_entry(model.files().len());
    let shown = app.selected_entries();
    // The shown entries of the commit, as runs of consecutive entries, so that counting them takes a time that grows
    // with the number of runs rather than of entries.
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
                .runs_at(&document.tree, Level::Entry)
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
    let folder =
        shown.and_then(
            |entries| match (entries.anchor_part(&document.tree), entries.head_part(&document.tree)) {
                (Part::Folder(anchor), Part::Folder(head)) if anchor == head => Some(head),
                _ => None,
            },
        );

    let mut header = match (folder, one) {
        (Some(folder), _) => vec![Field::text(Kind::Subject, super::folder_name(folder.key()))],
        (None, Some(entry)) if entry >= first_file => {
            let file = &model.files()[entry - first_file];
            vec![Field::text(Kind::Subject, file_label(file))]
        }
        (None, Some(_)) => vec![Field::text(Kind::Subject, "description")],
        (None, None) => {
            let shown_descriptions: usize = runs
                .iter()
                .map(|run| run.end.min(first_file).saturating_sub(run.start))
                .sum();
            let files = count - shown_descriptions;
            (files > 0).then(|| Field::count(files, "file")).into_iter().collect()
        }
    };
    let counts = runs
        .iter()
        .map(|run| model.entries_line_counts(run.clone()))
        .fold((0, 0), |(added, removed), (more, fewer)| {
            (added + more, removed + fewer)
        });
    header.push(Field::lines(counts));
    if let Some(progress) = app.document_progress(commit.index_in_parent()) {
        let shown: Progress = runs.iter().map(|run| progress.entries(run.clone())).sum();
        header.push(Field::progress_of(shown, progress.total));
    }
    // One file shows its notes here, as the pane has no row that starts the file.
    if let Some(entry) = one
        && entry >= first_file
    {
        let file = &model.files()[entry - first_file];
        header.extend(
            file_notes(app, file)
                .into_iter()
                .map(|note| Field::new(Kind::Note, vec![(note, theme::DIM)])),
        );
    }

    header
}

/// Draws a row of the diff pane's document in `area`, which is one line high: a header, a line of a description or a
/// diff, a placeholder or a comment, filled with the selection's colour where the row shows a selected node, and with
/// the tokens of `tokens` selected.
fn draw_item<'a>(
    app: &'a App,
    buffer: &mut Buffer,
    area: Rect,
    Row { commit, item, offset }: Row,
    tokens: &TokenSelection,
    bound: &mut text::ScrollBound,
) {
    let document = app.document();
    let Some(commit_node) = document.tree.root().child(commit) else {
        return;
    };
    let model = &document.commits[commit];
    let fill = |buffer: &mut Buffer, node: Option<Node<'_, HunkId>>| {
        if node.is_some_and(|node| app.is_selected(node)) {
            buffer.set_style(area, theme::SELECTED);
        }
    };
    let entry = |file: u32| commit_node.child(model.file_entry(file as usize));
    let child = |node: Option<Node<'a, HunkId>>, index: u32| node?.child(index as usize);

    match item {
        Item::DescriptionHeader => {
            let Some(model) = model.description() else {
                return;
            };
            fill(buffer, commit_node.child(0));
            let prefix = app
                .commit_model(&model.change)
                .map_or(0, |commit| commit.details.change_id_prefix_len);
            let mut label = fields::change_id(model.change.as_ref(), prefix, theme::CHANGE_PREFIX)
                .into_iter()
                .map(|(text, style)| (text, theme::HEADER.patch(style)))
                .collect_vec();
            label.push((" description".to_owned(), theme::HEADER));
            let mut row = vec![Field::name("▸"), Field::new(Kind::Subject, label)];
            let progress = app.document_progress(commit).and_then(|progress| {
                let description = progress.description?;
                description
                    .is_known()
                    .then(|| Field::progress_of(description, progress.total))
            });
            row.extend(progress);
            draw_fields(buffer, area, row);
        }

        Item::DescriptionLines { start, .. } => {
            let line = start + offset;
            let hunk = child(commit_node.child(0), 0);
            let node = child(hunk, line);
            let Some(model) = model.description() else {
                return;
            };
            fill(buffer, node);
            let selected = tokens.of(node);
            let column = app.scrolls().column(Pane::Diff);
            // An interdiff shows the change of the description as a diff, which is drawn as a file's hunk is.
            if let DescriptionLines::Diff(diff) = &model.lines {
                if let Some(row) = diff.hunk().row(line as usize) {
                    let highlights = diff.text.words.as_ref();
                    let styling = RowStyling {
                        highlights,
                        spans: None,
                        matches: &[],
                        commented: &[],
                        selected: &selected,
                        column,
                    };
                    draw_diff_row((buffer, bound), area, &diff.text, row, false, None, styling);
                }
                return;
            }
            let text = model.line(line as usize);
            let lines = hunk.map_or(1, |hunk| hunk.children().len().max(1));
            let width = lines.ilog10() as usize + 1;
            let (fixed, viewport) = text::Viewport::with_gutter(buffer, area, width as u16, column);
            let number = line + 1;
            text::write(buffer, fixed, &format!("{number:>width$}"), |_| theme::DIM);
            let bytes = selected.bytes(text, usize::from(column) + usize::from(viewport.area.width));
            let matches = app.matches_on(
                app.document_key(),
                NodeRef::line(index32(commit), 0, 0, line),
                MatchText::Description(&model.text),
            );
            let commented = app.commented_bytes(commit, 0, Side::New, LineNumber::from_index(line), text);
            text::write_scrolled(buffer, viewport.area, text, viewport.column, Some(bound), |byte| {
                let style = commented_style(search_match(Style::new(), matches, byte), &commented, byte);
                selected.style(style, &bytes, byte)
            });
        }

        Item::DescriptionPlaceholder => {
            let Some(model) = model.description() else {
                return;
            };
            fill(buffer, child(child(commit_node.child(0), 0), 0));
            // The description is unchanged or else empty, and the title of an empty description is jj's placeholder.
            let label = match &model.lines {
                DescriptionLines::Unchanged => "  description unchanged · ",
                _ => "  ",
            };
            let (title, title_style) = display_title(model.title(), theme::DESCRIPTION_PLACEHOLDER);
            text::write_spans(
                buffer,
                area,
                [(label, theme::DIM), (title, theme::DIM.patch(title_style))],
            );
        }

        Item::File { file } => {
            fill(buffer, entry(file));
            let index = file as usize;
            draw_file_header(
                app,
                buffer,
                area,
                commit,
                model.file_entry(index),
                &model.files()[index],
                index,
            );
        }

        Item::DiffPlaceholder { file } => match &model.files()[file as usize].diff {
            DiffState::Failed(error) => {
                text::write(buffer, area, &format!("  {}", ErrorChain(error.as_ref())), |_| {
                    theme::ERROR
                });
            }
            DiffState::Pending | DiffState::Ready(_) | DiffState::Outdated { .. } => {
                text::write(buffer, area, "  Diffing…", |_| theme::DIM);
            }
        },

        Item::Hunk { file, hunk } => {
            let file_model = &model.files()[file as usize];
            fill(buffer, child(entry(file), hunk));
            let Some(ShapeBody::Text(shape)) = file_model.diff.shape().map(|shape| &shape.body) else {
                return;
            };
            let hunk_shape = &shape.hunks[hunk as usize];
            // Side by side, the header is on the old side, and the separator goes through it as through every row of
            // the hunk.
            let area = match Halves::of(app, area, file_model) {
                Some(halves) => {
                    halves.draw_separator(buffer, false);
                    halves.left
                }
                None => area,
            };
            let x = text::write(buffer, area, &hunk_shape.header(), |_| theme::DIM);
            let area = text::from_column(area, x + 2);
            // A hunk of the combined diff of several commits belongs to no one commit, so it has no mark of its own.
            let x = match model.is_combined() {
                true => area.x,
                false => {
                    let reviewed = app.is_hunk_reviewed(&model.change, &file_model.path, hunk_shape.id);
                    draw_review_mark(buffer, area, reviewed)
                }
            };
            draw_fallback(
                app,
                buffer,
                text::from_column(area, x),
                (&file_model.path, file_model.shown_key()),
                hunk_shape.id,
            );
        }

        Item::Rows { file, hunk, start, .. } => {
            let file_model = &model.files()[file as usize];
            let hunk_node = child(entry(file), hunk);
            let [old, new] = app.layout().lines_of_row(commit, file, hunk, start + offset);
            let halves = Halves::of(app, area, file_model);
            let sides = match &halves {
                Some(halves) => [
                    Some((old, halves.left, Some(Side::Old))),
                    Some((new, halves.right, Some(Side::New))),
                ],
                None => [Some((old, area, None)), None],
            };
            let node = |line: Option<u32>| line.and_then(|line| hunk_node?.child(line as usize));

            let split_gutter = halves.as_ref().and_then(|halves| {
                let text = file_model.full.as_ref()?.text.as_ref()?;
                let width = gutter_width(text) as u16;
                let (fixed, viewport) = text::Viewport::with_gutter(
                    buffer,
                    area,
                    (2 * width + 1).min(halves.left.width.saturating_sub(1)),
                    app.scrolls().column(Pane::Diff),
                );
                Some((fixed, viewport.area, width))
            });
            let mut selected_halves = 0;
            for (line, area, side) in sides.into_iter().flatten() {
                let split = side.map(|side| {
                    let number = split_gutter.map_or(Rect::default(), |(fixed, _, width)| {
                        let start = if side == Side::Old { 0 } else { width + 1 };
                        let area = text::from_column(fixed, fixed.x + start);
                        Rect {
                            width: width.min(area.width),
                            ..area
                        }
                    });
                    (side, number)
                });
                let area = split_gutter.map_or(area, |(_, content, _)| area.intersection(content));
                // Where one side has no line, that side shows the selection of the hunk.
                if tokens.ends.is_none() && node(line).or(hunk_node).is_some_and(|node| app.is_selected(node)) {
                    buffer.set_style(area, theme::SELECTED);
                    if let Some((_, number)) = split {
                        buffer.set_style(number, theme::SELECTED);
                    }
                    selected_halves += 1;
                }
                let Some(line) = line else { continue };
                let selected = tokens.of(node(Some(line)));
                let line_ref = NodeRef::line(index32(commit), index32(model.file_entry(file as usize)), hunk, line);
                draw_row(app, (buffer, bound), area, file_model, line_ref, split, &selected);
            }
            if let Some(halves) = &halves {
                if selected_halves == 2
                    && let Some((fixed, _, _)) = split_gutter
                {
                    let gutter = Rect {
                        width: (fixed.width + 1).min(area.width),
                        ..fixed
                    };
                    buffer.set_style(gutter, theme::SELECTED);
                }
                halves.draw_separator(buffer, selected_halves == 2);
            }
        }

        Item::Whole { file } => {
            let file_model = &model.files()[file as usize];
            fill(buffer, child(child(entry(file), 0), 0));
            // A file that is only copied or renamed says so in its header.
            if let Some(note) = file_model.diff.shape().and_then(whole_note)
                && !file_model.is_copy_without_changes()
            {
                text::write(buffer, area, &note, |_| theme::DIM);
            }
        }

        Item::Comment { slot, .. } => {
            let placed = app.layout().comment(commit, slot);
            // Side by side, a comment on a line of a hunk shows on the half of its side.
            let halves = match placed.under {
                // The entries of the files follow the description's.
                Under::Line { entry, .. } => (entry as usize)
                    .checked_sub(model.first_file_entry())
                    .and_then(|file| Halves::of(app, area, &model.files()[file])),
                Under::Entry(_) => None,
            };
            let area = match halves {
                Some(halves) => {
                    halves.draw_separator(buffer, false);
                    let side = app.comments().get(placed.id).map(|comment| match comment.target {
                        CommentTarget::Text { side, .. } => side,
                        _ => Side::New,
                    });
                    match side {
                        Some(Side::Old) => halves.left,
                        Some(Side::New) | None => halves.right,
                    }
                }
                None => area,
            };
            comments::draw_line(
                app,
                buffer,
                text::Viewport {
                    area,
                    column: app.scrolls().column(Pane::Diff),
                },
                placed.id,
                offset,
                "    ",
                bound,
            );
        }
    }
}

/// Draws the row that starts `file`, the file at `index` of the files of the commit at `commit`, whose entry is
/// `entry`: its path, its progress and its notes, as [`file_notes`] gives them.
fn draw_file_header(
    app: &App,
    buffer: &mut Buffer,
    area: Rect,
    commit: usize,
    entry: usize,
    file: &FileModel,
    index: usize,
) {
    let label = file_label(file);
    // The label ends with the path, which the search's matches of paths highlight.
    let path_start = label.len() - file.path.as_ref().len();
    let matches = app.matches_on(
        app.document_key(),
        NodeRef::entry(index32(commit), index32(entry)),
        MatchText::Path(&file.path),
    );
    let mut spans: Vec<(String, Style)> = Vec::new();
    for (byte, character) in label.char_indices() {
        let style = match byte.checked_sub(path_start) {
            Some(byte) => search_match(theme::HEADER, matches, byte),
            None => theme::HEADER,
        };
        match spans.last_mut() {
            Some((text, last)) if *last == style => text.push(character),
            _ => spans.push((character.to_string(), style)),
        }
    }
    let mut row = vec![Field::name("▸"), Field::new(Kind::Subject, spans)];

    let progress = app.document_progress(commit).and_then(|progress| {
        let file = progress.files[index];
        file.is_known().then(|| Field::progress_of(file, progress.total))
    });
    row.extend(progress);
    row.extend(
        file_notes(app, file)
            .into_iter()
            .map(|note| Field::new(Kind::Note, vec![(note, theme::DIM)])),
    );
    draw_fields(buffer, area, row);
}

/// How the pane names `file`: its path, after the path that it was renamed or copied from.
fn file_label(file: &FileModel) -> String {
    match &file.copy_source {
        Some(source) => format!("{} → {}", source.path, file.path),
        None => file.path.to_string(),
    }
}

/// Draws the row of `fields` that starts an entry, in `area`.
fn draw_fields(buffer: &mut Buffer, area: Rect, fields: Vec<Field>) {
    let spans = fields::lay_out(fields::Row::Entry, fields, usize::from(area.width));
    text::write_spans(buffer, area, spans.iter().map(|(text, style)| (text.as_str(), *style)));
}

/// The notes on what the pane doesn't show of `file` and why: that it is only renamed or copied, the tokens and the
/// syntax of long lines, the syntax of a file that has none, and the diff mode that the file or some of its hunks show
/// instead of the app's. Each note on a mode names the mode that shows, as in `line mode: larger than 16.0 MiB`.
fn file_notes(app: &App, file: &FileModel) -> Vec<String> {
    let copy = file.copy_source.as_ref().map(|source| match source.kind {
        CopyKind::Rename => "renamed",
        CopyKind::Copy => "copied",
    });
    if let Some(copy) = copy
        && file.is_copy_without_changes()
    {
        return vec![format!("{copy}, no changes")];
    }
    let Some(ShapeBody::Text(text)) = file.diff.shape().map(|shape| &shape.body) else {
        return Vec::new();
    };

    let mut notes = Vec::from_iter(copy.map(str::to_owned));
    let limits = app.limits();
    let falls_back_to_lines = !text.has_words && app.diff_mode() != DiffMode::Line;
    if falls_back_to_lines {
        notes.push(format!("line mode: larger than {}", size_label(limits.word_diff)));
    }
    if text.has_long_lines {
        notes.push(format!(
            "no tokens or syntax in lines over {}",
            size_label(limits.tokenized_line)
        ));
    }
    let key = file.shown_key();
    let syntax = match app.plain_reason(&file.path, key) {
        // The note on tokens says it.
        Some(PlainReason::LongLines) | None => None,
        Some(reason) => Some(plain_reason(app, reason)),
    };
    // A file without syntax has no semantic diff either, for the same reason.
    let semantic = app.semantic_status(&file.path, key);
    match syntax {
        Some(syntax)
            if !falls_back_to_lines && matches!(semantic, Some(SemanticStatus::Unavailable(NoSemantic::Plain(_)))) =>
        {
            notes.push(format!("word mode, no syntax: {syntax}"));
        }
        Some(syntax) => notes.push(format!("no syntax: {syntax}")),
        // A file that falls back to the line mode shows no word mode either, so its note on the mode says all.
        None if falls_back_to_lines => {}
        None => notes.extend(semantic_note(app, &file.path, key)),
    }

    notes
}

/// Draws the row `line` of `file`, with both line numbers inline or its side's number in the shared split gutter.
fn draw_row(
    app: &App,
    (buffer, bound): (&mut Buffer, &mut text::ScrollBound),
    area: Rect,
    file: &FileModel,
    line: NodeRef,
    split: Option<(Side, Rect)>,
    selected: &SelectedTokens,
) {
    let (hunk, row_index) = (line.hunk.unwrap_or_default(), line.line.unwrap_or_default());
    let Some((full, text)) = file.full.as_ref().and_then(|full| Some((full, full.text.as_ref()?))) else {
        text::write(buffer, area, "  …", |_| theme::DIM);
        return;
    };
    let (Some(diff_hunk), ShapeBody::Text(shape)) = (text.diff.hunk(hunk as usize), &full.shape.body) else {
        return;
    };
    let Some(row) = diff_hunk.row(row_index as usize) else {
        return;
    };
    let ending = match row.ending {
        LineEnding::Missing => Some(" no newline at end"),
        LineEnding::CrLf if shape.shows_crlf(&shape.hunks[hunk as usize], row_index) => Some(" CRLF"),
        LineEnding::CrLf | LineEnding::Lf => None,
    };

    let spans: Option<&[Span]> = app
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
    let highlights = app.row_highlights(&file.path, file.shown_key(), text);
    let side = split.map(|(side, _)| side);
    // A context row shows the new side's line, except on the old side of a split row.
    let (commented_side, number) = match (row.kind, side) {
        (RowKind::Removed { old }, _) | (RowKind::Context { old, .. }, Some(Side::Old)) => (Side::Old, old),
        (RowKind::Context { new, .. } | RowKind::Added { new }, _) => (Side::New, new),
    };
    let commented = app.commented_bytes(
        line.commit as usize,
        line.entry.unwrap_or_default(),
        commented_side,
        number,
        row.text,
    );

    let styling = RowStyling {
        highlights,
        spans,
        matches: app.matches_on(app.document_key(), line, MatchText::File(file.shown_key())),
        commented: &commented,
        selected,
        column: app.scrolls().column(Pane::Diff),
    };
    let x = draw_diff_row(
        (buffer, bound),
        area,
        text,
        row,
        file.status != FileStatus::Modified,
        split,
        styling,
    );
    if let Some(ending) = ending {
        text::write(buffer, text::from_column(area, x), ending, |_| theme::DIM);
    }
}

/// Draws `row` of `text`: its line numbers in the gutter, and the sign and the text in
/// the styles of `styling`.
///
/// The syntax gives the text its foreground. Without it, a removed or added row is red or green, and its changed words
/// have a darker background too; with it, the sign is red or green, and the changed words only have the background.
/// The rows of an added or deleted file, `is_whole_file`, are all changed, so they only have the sign's colour, and
/// the text keeps the syntax's colours or the default foreground. Returns the column after the text.
fn draw_diff_row(
    (buffer, bound): (&mut Buffer, &mut text::ScrollBound),
    area: Rect,
    text: &TextDiff,
    row: diff::Row<'_>,
    is_whole_file: bool,
    split: Option<(Side, Rect)>,
    RowStyling {
        highlights,
        spans,
        matches,
        commented,
        selected,
        column,
    }: RowStyling<'_>,
) -> u16 {
    let width = gutter_width(text);
    let number = |number: Option<LineNumber>| match number {
        Some(number) => format!("{:>width$}", number.get()),
        None => " ".repeat(width),
    };
    let (old, new, sign, sign_style, base, changed) = match (row.kind, is_whole_file, spans.is_some()) {
        (RowKind::Context { old, new }, ..) => (Some(old), Some(new), " ", theme::DIM, Style::new(), Style::new()),
        (RowKind::Removed { old }, true, _) => (Some(old), None, "-", theme::REMOVED, Style::new(), Style::new()),
        (RowKind::Added { new }, true, _) => (None, Some(new), "+", theme::ADDED, Style::new(), Style::new()),
        (RowKind::Removed { old }, false, false) => {
            (Some(old), None, "-", theme::DIM, theme::REMOVED, theme::REMOVED_CHANGE)
        }
        (RowKind::Removed { old }, false, true) => (
            Some(old),
            None,
            "-",
            theme::REMOVED,
            Style::new(),
            theme::REMOVED_BACKGROUND,
        ),
        (RowKind::Added { new }, false, false) => (None, Some(new), "+", theme::DIM, theme::ADDED, theme::ADDED_CHANGE),
        (RowKind::Added { new }, false, true) => (
            None,
            Some(new),
            "+",
            theme::ADDED,
            Style::new(),
            theme::ADDED_BACKGROUND,
        ),
    };
    let (fixed, viewport, gutter) = match split {
        Some((side, fixed)) => {
            let gutter = number(match side {
                Side::Old => old,
                Side::New => new,
            });
            (fixed, text::Viewport { area, column }, gutter)
        }
        None => {
            let gutter = format!("{} {}", number(old), number(new));
            let (fixed, viewport) = text::Viewport::with_gutter(buffer, area, gutter.len() as u16, column);
            (fixed, viewport, gutter)
        }
    };
    text::write(buffer, fixed, &gutter, |_| theme::DIM);
    let x = text::write(buffer, viewport.area, sign, |_| sign_style);
    let area = text::from_column(viewport.area, x);

    let highlight = match highlights {
        _ if matches!(row.kind, RowKind::Context { .. }) => RowHighlight::Ranges(&[]),
        Some(highlights) => highlights.row(&row),
        None => RowHighlight::WholeLine,
    };
    let bytes = selected.bytes(row.text, usize::from(column) + usize::from(area.width));
    let start = row.byte_range().start;
    // The bytes come in order, so the span of each byte is the next one that doesn't end before it.
    let mut spans = spans.map(|spans| &spans[spans.partition_point(|span| (span.range.end as usize) <= start)..]);

    text::write_scrolled(buffer, area, row.text, viewport.column, Some(bound), |byte| {
        let is_changed = match highlight {
            RowHighlight::WholeLine => true,
            RowHighlight::Ranges(ranges) => ranges
                .get(ranges.partition_point(|range| range.end <= byte))
                .is_some_and(|range| range.contains(&byte)),
        };
        let syntax = spans.as_mut().and_then(|spans| {
            let byte = start + byte;
            while spans.first().is_some_and(|span| (span.range.end as usize) <= byte) {
                *spans = &spans[1..];
            }
            spans.first().filter(|span| span.range.start as usize <= byte)
        });
        let syntax = syntax.map_or(base, |span| theme::syntax(span.kind));
        let style = syntax.patch(if is_changed { changed } else { Style::new() });
        let style = commented_style(search_match(style, matches, byte), commented, byte);
        selected.style(style, &bytes, byte)
    })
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
        (Some(old), Some(new)) => format!("{} → {}", size_label(*old), size_label(*new)),
        (None, Some(size)) => format!("added, {}", size_label(*size)),
        (Some(size), None) => format!("deleted, {}", size_label(*size)),
        (None, None) => String::new(),
    };

    Some(format!("  {} · {sizes}", reason.note()))
}

/// What the header of the file at `path` with the versions `key` says of its semantic diff: why the file shows the word
/// mode instead, or how many of its hunks do.
fn semantic_note(app: &App, path: &RepoPath, key: &DiffKey) -> Option<String> {
    match app.semantic_status(path, key)? {
        SemanticStatus::Unavailable(reason) => Some(format!("word mode: {}", no_semantic(app, reason))),
        SemanticStatus::Ready(semantic) if !semantic.fallbacks.is_empty() => {
            Some(format!("word mode in {}", plural(semantic.fallbacks.len(), "hunk")))
        }
        SemanticStatus::Ready(_) | SemanticStatus::Pending | SemanticStatus::WholeLines => None,
    }
}

/// Why a file has no semantic diff, as its header says it after "word mode: ".
fn no_semantic(app: &App, reason: NoSemantic) -> String {
    match reason {
        NoSemantic::NoGrammar => "no grammar for this file".to_owned(),
        NoSemantic::Plain(reason) => plain_reason(app, reason),
        NoSemantic::Timeout => "the diff took too long".to_owned(),
        NoSemantic::Failed => "the diff failed".to_owned(),
    }
}

/// Why a file has no syntax, as its header says it after "no syntax: " or "word mode, no syntax: ".
fn plain_reason(app: &App, reason: PlainReason) -> String {
    let limits = app.limits();
    match reason {
        PlainReason::AboveSyntaxLimit => format!("larger than {}", size_label(limits.syntax)),
        PlainReason::LongLines => format!("lines over {}", size_label(limits.tokenized_line)),
        PlainReason::Timeout => "the parse took too long".to_owned(),
        PlainReason::TooLargeToParse => "too large to parse".to_owned(),
        PlainReason::Failed => "the parser failed".to_owned(),
    }
}

/// Draws why the semantic mode shows the hunk `hunk` of the file at `path` with the versions `key` with the word mode's
/// highlights, if it does, after the hunk's header.
fn draw_fallback(app: &App, buffer: &mut Buffer, area: Rect, (path, key): (&RepoPath, &DiffKey), hunk: HunkId) {
    if let Some(reason) = app.semantic_fallback(path, key, hunk) {
        text::write(buffer, area, &format!(" · word mode: {reason}"), |_| theme::DIM);
    }
}

/// The width of the line numbers of `text`'s diff: the digits of its largest line number, so that they line up across
/// its hunks.
fn gutter_width(text: &TextDiff) -> usize {
    let last = text
        .diff
        .hunk(text.diff.hunks().len() - 1)
        .expect("a text diff has hunks");
    let largest = last.old_lines().end.get().max(last.new_lines().end.get());

    largest.checked_ilog10().unwrap_or(0) as usize + 1
}

/// `style`, with the highlight of a search match if `byte` is in one of `matches`, which are in order.
fn search_match(style: Style, matches: &[Range<u32>], byte: usize) -> Style {
    let in_match = u32::try_from(byte).is_ok_and(|byte| {
        matches
            .get(matches.partition_point(|range| range.end <= byte))
            .is_some_and(|range| range.contains(&byte))
    });

    if in_match {
        style.patch(theme::SEARCH_MATCH)
    } else {
        style
    }
}

/// `style`, with the mark of commented text if `byte` is in one of the ranges of `commented`.
fn commented_style(style: Style, commented: &[Range<usize>], byte: usize) -> Style {
    if commented.iter().any(|range| range.contains(&byte)) {
        style.patch(theme::COMMENTED)
    } else {
        style
    }
}

/// The pulse of the row that shows `item` of the commit at `commit`, while it fades: that of its description or of its
/// hunk. Only the changes of the stack's commits pulse, and an interdiff's rows belong to none of them.
fn row_pulse(app: &App, commit: usize, item: Item) -> Option<Pulse> {
    if app.interdiff().is_some() {
        return None;
    }
    let model = &app.document().commits[commit];
    match item {
        Item::DescriptionHeader | Item::DescriptionLines { .. } | Item::DescriptionPlaceholder => {
            app.description_pulse(&model.description()?.change)
        }
        Item::Hunk { file, hunk } | Item::Rows { file, hunk, .. } => {
            let file_model = &model.files()[file as usize];
            let Some(ShapeBody::Text(shape)) = file_model.diff.shape().map(|shape| &shape.body) else {
                return None;
            };
            app.hunk_pulse(&model.change, &file_model.path, shape.hunks[hunk as usize].id)
        }
        _ => None,
    }
}

/// Draws whether a hunk is reviewed, in `area`, and returns the column after the mark.
fn draw_review_mark(buffer: &mut Buffer, area: Rect, reviewed: bool) -> u16 {
    let (mark, style) = if reviewed {
        ("✓", theme::REVIEWED)
    } else {
        ("○", theme::DIM)
    };
    text::write(buffer, area, mark, |_| style)
}

/// `size` in bytes, in the largest unit that keeps it at 1 or more.
fn size_label(size: usize) -> String {
    const UNITS: [&str; 4] = ["B", "KiB", "MiB", "GiB"];

    let mut value = size as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }

    if unit == 0 {
        format!("{size} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// The place of `line`, a node at the line level, in the document.
fn line_place(line: Node<'_, HunkId>) -> LinePlace {
    let index = |level| line.ancestor(level).map_or(0, Node::index_in_parent);

    [
        index(Level::Commit),
        index(Level::Entry),
        index(Level::Hunk),
        line.index_in_parent(),
    ]
}
