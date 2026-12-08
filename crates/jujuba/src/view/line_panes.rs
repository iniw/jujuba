//! Draws the panes that list lines: the stack pane, which lists the commits of the stack and the base below them, and
//! the files pane, which lists the entries of the position's commit in their folders. Each draws only the lines that
//! fit, from the first line that the app scrolled it to.

use model::{ChangeId, HunkId};
use outline::{FileLayout, Folder, Node, Part};
use ratatui::{
    Frame,
    buffer::Buffer,
    layout::{Position, Rect},
    style::Style,
};
use review::{CommentId, Progress};

use crate::{
    app::{
        App, DocumentKey, FilesLine, FilesPaneLines, Focused, GRAPH_COMMIT, GRAPH_ELIDED, MatchText, NodeRef, Pane,
        Pulse, StackLine,
    },
    commits::{FileStatus, index32},
    view::{
        Scrollbar, comments, commit_title, display_title, draw_pane_border,
        fields::{self, Field, Kind},
        file_name, pulse, text, theme,
    },
};

/// Draws the stack pane in `area`, and returns the furthest column it can scroll to horizontally.
pub(super) fn draw_stack(app: &App, frame: &mut Frame, area: Rect) -> u16 {
    if area.is_empty() {
        return 0;
    }

    // A picked branch shows by its name, and a range by its revsets, the head as the user would type it.
    let range = match app.reviewing().branch_name() {
        Some(name) => vec![(name.to_owned(), theme::BOOKMARK)],
        None => app.range_spans().to_vec(),
    };
    let mut header = vec![
        Field::name("Stack"),
        Field::progress(app.progress().stack()),
        Field::new(Kind::Subject, range),
    ];
    // A stack that failed to load again shows as it was, for as long as the error lasts.
    if let Some(error) = app.reload_error() {
        header.push(Field::new(Kind::Note, vec![(format!("stale: {error}"), theme::ERROR)]));
    }
    let focused = app.focused() == Focused::Pane(Pane::Stack);
    let body = draw_pane_border(frame, area, header, focused);

    let commits = app.commits();
    let lines = app.stack_pane_lines();
    let position_commits = app.position_commits();
    let first = app.scrolls().first(Pane::Stack) as usize;
    // The newest commit that holds the position marks it, or the head of the range while the position is on it.
    let marked = position_commits.first().copied().or_else(|| app.head_commit());
    Scrollbar {
        count: index32(lines.lines.len()),
        first: index32(first),
        mark: marked.map(|commit| index32(lines.line_of(commit))),
    }
    .draw(frame, area, focused);
    let count_width = progress_width(body, app.progress().max_commit_total());
    draw_lines(
        app,
        frame.buffer_mut(),
        body,
        lines.lines.len(),
        Pane::Stack,
        count_width,
        |line| {
            let (commit, comment) = match lines.lines[line] {
                StackLine::Commit(commit) => (commit, None),
                StackLine::Comment { commit, id } => (commit, Some(id)),
            };
            // A comment shows under the row of its commit, after the graph's edges that go on below the row.
            if let Some(id) = comment {
                let width = app.graph_line(commit).chars().count();
                return DrawnLine {
                    label: format!("{:width$} ", app.graph_continuation(commit)),
                    comment: Some(id),
                    ..DrawnLine::default()
                };
            }
            // A row shows the commit's node in the graph, its change ID and its title, in the colours of `jj log`.
            let mut drawn = DrawnLine::default();
            match commits.get(commit) {
                Some(model) => {
                    let is_working_copy = model.details.is_working_copy;
                    let prefix_style = match is_working_copy {
                        true => theme::WORKING_COPY_CHANGE_PREFIX,
                        false => theme::CHANGE_PREFIX,
                    };
                    let change =
                        fields::change_id(model.change.as_ref(), model.details.change_id_prefix_len, prefix_style);
                    let placeholder = match (model.files().is_empty(), is_working_copy) {
                        (false, _) => theme::DESCRIPTION_PLACEHOLDER,
                        (true, false) => theme::EMPTY_DESCRIPTION_PLACEHOLDER,
                        (true, true) => theme::WORKING_COPY_EMPTY_DESCRIPTION_PLACEHOLDER,
                    };
                    let node = if is_working_copy {
                        drawn.style = theme::WORKING_COPY;
                        ("@", theme::WORKING_COPY_NODE)
                    } else {
                        ("○", Style::new())
                    };
                    push_graph(&mut drawn, app, commit, node);
                    drawn.push(" ", Style::new());
                    for (text, style) in &change {
                        drawn.push(text, *style);
                    }
                    drawn.push(" ", Style::new());
                    // The label ends with the title, the description's first line, whose matches it highlights.
                    let title_start = drawn.label.len();
                    let (title, title_style) = display_title(model.title(), placeholder);
                    drawn.push(title, title_style);
                    let matches = app
                        .matches_on(
                            &DocumentKey::Stack,
                            NodeRef::line(index32(commit), 0, 0, 0),
                            MatchText::Description(model.description().map_or("", |description| &description.text)),
                        )
                        .iter()
                        .map(|bytes| title_start + bytes.start as usize..title_start + bytes.end as usize)
                        .collect();
                    DrawnLine {
                        matches,
                        pulse: app.commit_pulse(&model.change),
                        progress: app.progress().commit(commit).map(|progress| progress.total),
                        selected: app.is_commit_selected(commit),
                        holds_position: position_commits.contains(&commit),
                        ..drawn
                    }
                }
                // A base commit shows with the node of an immutable commit, as the default base, `trunk()`, is.
                None => {
                    let base = &app.shown_base()[commit - commits.len()];
                    push_graph(&mut drawn, app, commit, ("◆", theme::IMMUTABLE_NODE));
                    drawn.push(" ", Style::new());
                    for (text, style) in
                        fields::change_id(base.change_id.as_ref(), base.change_id_prefix_len, theme::CHANGE_PREFIX)
                    {
                        drawn.push(&text, style);
                    }
                    drawn.push(" ", Style::new());
                    let (title, title_style) = commit_title(base);
                    drawn.push(title, title_style);
                    drawn
                }
            }
        },
    )
}

/// Draws the files pane in `area`, and returns the furthest column it can scroll to horizontally.
pub(super) fn draw_files(app: &App, frame: &mut Frame, area: Rect) -> u16 {
    if area.is_empty() {
        return 0;
    }

    let focused = app.focused() == Focused::Pane(Pane::Files);
    let body = draw_pane_border(frame, area, files_header(app), focused);

    let Some(lines) = FilesPaneLines::new(app) else {
        return 0;
    };
    let first = app.scrolls().first(Pane::Files) as usize;
    Scrollbar {
        count: index32(lines.count()),
        first: index32(first),
        mark: lines.position().map(index32),
    }
    .draw(frame, area, focused);
    let (commit, model) = (lines.commit, lines.model);
    let progress = app.document_progress(commit.index_in_parent());
    let folds = &app.view_options().folds;
    let first_file = model.first_file_entry();
    let position_entry = app.position_entry();
    let holds_position = |entry: Node<'_, HunkId>| position_entry.is_some_and(|position| position.id() == entry.id());

    // A label ends with the file's path or the path's file name, whose bytes the matches of paths cover.
    let path_matches = |file: usize, label: &str| {
        let path: &str = model.files()[file].path.as_ref();
        let start = path.len() - label.len();
        suffix_matches(
            app.matches_on(
                app.document_key(),
                NodeRef::entry(index32(commit.index_in_parent()), index32(model.file_entry(file))),
                MatchText::Path(&model.files()[file].path),
            ),
            start,
        )
        .collect()
    };
    let file_line = |entry: Node<'_, HunkId>, file: usize| {
        let path: &str = model.files()[file].path.as_ref();
        // In a tree of directories, a file shows by its name, under the folders of its directories.
        let (depth, label) = match folds.layout() {
            FileLayout::Tree => (
                u16::try_from(path.matches('/').count()).unwrap_or(u16::MAX),
                file_name(&model.files()[file].path).to_owned(),
            ),
            FileLayout::Flat => (0, path.to_owned()),
        };
        DrawnLine {
            depth,
            matches: path_matches(file, &label),
            // Only the changes of the stack's commits pulse, and an interdiff's files belong to none of them.
            pulse: app
                .interdiff()
                .is_none()
                .then(|| app.file_pulse(&model.change, &model.files()[file].path))
                .flatten(),
            label,
            style: match model.files()[file].status {
                FileStatus::Added => theme::ADDED,
                FileStatus::Deleted => theme::REMOVED,
                FileStatus::Modified => Style::new(),
            },
            progress: progress.map(|progress| progress.files[file]),
            selected: app.holds_selected(entry),
            holds_position: holds_position(entry),
            ..DrawnLine::default()
        }
    };
    let description_line = |entry: Node<'_, HunkId>| DrawnLine {
        pulse: app
            .interdiff()
            .is_none()
            .then(|| app.description_pulse(&model.change))
            .flatten(),
        label: "description".to_owned(),
        progress: progress.and_then(|progress| progress.description),
        selected: app.holds_selected(entry),
        holds_position: holds_position(entry),
        ..DrawnLine::default()
    };
    // A folder shows whether it is open, its name, and the progress of everything in it.
    let folder_line = |folder: Folder<'_, HunkId>| {
        let marker = if folds.is_closed(folder.key()) { "▸" } else { "▾" };
        let path: &str = folder.key().as_ref();
        let name = format!("{}/", path.rsplit('/').next().unwrap_or(path));
        // The matches are in the folder's path and the `/` after it, and the label ends with its name and the `/`,
        // after the marker.
        let start = path.len() + 1 - name.len();
        let matches = app.folder_matches(app.document_key(), index32(commit.index_in_parent()), folder.key());
        let matches = suffix_matches(matches, start)
            .map(|bytes| bytes.start + marker.len() + 1..bytes.end + marker.len() + 1)
            .collect();
        DrawnLine {
            matches,
            depth: u16::try_from(path.matches('/').count()).unwrap_or(u16::MAX),
            label: format!("{marker} {name}"),
            style: theme::DIM,
            // A folder holds consecutive entries.
            progress: progress.map(|progress| {
                let first = folder.first().index_in_parent();
                progress.entries(first..first + folder.entries().len())
            }),
            selected: app.is_folder_selected(folder),
            holds_position: position_entry.is_some_and(|entry| {
                std::iter::successors(entry.folder(), |&folder| folder.parent()).any(|holder| holder == folder)
            }),
            ..DrawnLine::default()
        }
    };

    let row_line = |row: Part<'_, HunkId>| match row {
        Part::Folder(folder) => folder_line(folder),
        Part::Node(entry) => match entry.index_in_parent().checked_sub(first_file) {
            Some(file) => file_line(entry, file),
            None => description_line(entry),
        },
    };

    let count_width = progress_width(body, progress.map_or(0, |progress| progress.total.total()));
    draw_lines(
        app,
        frame.buffer_mut(),
        body,
        lines.count(),
        Pane::Files,
        count_width,
        |line| {
            match lines.line(line) {
                FilesLine::Separator => DrawnLine {
                    separator: true,
                    ..DrawnLine::default()
                },
                FilesLine::Row(_) => row_line(lines.row(line).expect("a row of the files pane is in the tree")),
                // A comment shows indented under the row that it is on.
                FilesLine::Comment(id) => DrawnLine {
                    depth: lines.row(line).map_or(0, |row| row_line(row).depth),
                    label: String::new(),
                    comment: Some(id),
                    ..DrawnLine::default()
                },
            }
        },
    )
}

/// The row at `position` of the files pane's body `body`: an entry or a folder.
pub(super) fn row_at(app: &App, body: Rect, position: Position) -> Option<Part<'_, HunkId>> {
    let lines = FilesPaneLines::new(app)?;
    let line = app.scrolls().first(Pane::Files) as usize + usize::from(position.y - body.y);

    lines.row(line)
}

/// The commit at `position` of the stack pane's body `body`: that of the row there, or of the row that the comment
/// there shows under.
pub(super) fn commit_at(app: &App, body: Rect, position: Position) -> Option<Node<'_, HunkId>> {
    let line = app.scrolls().first(Pane::Stack) as usize + usize::from(position.y - body.y);

    app.stack_document()
        .tree
        .root()
        .child(app.stack_pane_lines().commit(line)?)
}

/// A line of a pane, as it draws.
#[derive(Default)]
struct DrawnLine {
    /// How many levels the line is indented.
    depth: u16,

    label: String,
    style: Style,

    /// The parts of the label that have styles of their own, which patch `style`: the bytes of each part, in order, and
    /// its style.
    styles: Vec<(std::ops::Range<usize>, Style)>,

    /// The bytes of the label that matches of the search cover, in order.
    matches: Vec<std::ops::Range<usize>>,

    /// The pulse of the line's commit or file, which a reload changed, while it fades.
    pulse: Option<Pulse>,
    progress: Option<Progress>,
    separator: bool,

    /// The comment that the line shows after its label, which is then the graph's edges or empty.
    comment: Option<CommentId>,

    /// Whether the line shows as selected.
    selected: bool,

    /// Whether the line's row holds the position, which shows over the selection.
    holds_position: bool,
}

impl DrawnLine {
    /// Appends `text` to the label, in `style`.
    fn push(&mut self, text: &str, style: Style) {
        let start = self.label.len();
        self.label.push_str(text);
        self.styles.push((start..self.label.len(), style));
    }
}

/// The fields of the files pane's header, which describe the commits whose entries it lists: for several commits, their
/// number and their range, and for one commit, its age, since its row in the stack pane shows its change ID and title;
/// then the number of files, the lines that they add and remove, and the progress of the files and the description.
fn files_header(app: &App) -> Vec<Field> {
    let mut header = vec![Field::name("Files")];
    let Some((commit, model)) = FilesPaneLines::commit(app) else {
        return header;
    };
    let changes = model.changes();
    if let [newest, .., oldest] = changes {
        let prefix = |change: &ChangeId| {
            app.commit_model(change)
                .map_or(0, |commit| commit.details.change_id_prefix_len)
        };
        let mut range = fields::change_id(oldest.as_ref(), prefix(oldest), theme::CHANGE_PREFIX);
        range.push(("..".to_owned(), Style::new()));
        range.extend(fields::change_id(newest.as_ref(), prefix(newest), theme::CHANGE_PREFIX));
        header.push(Field::count(changes.len(), "commit"));
        header.push(Field::new(Kind::Subject, range));
    } else if let Some(authored) = model.details.authored {
        header.push(Field::age(authored, app.now().timestamp));
    }
    header.push(Field::count(model.files().len(), "file"));
    header.push(Field::lines(model.line_counts()));
    if let Some(progress) = app.document_progress(commit.index_in_parent()) {
        header.push(Field::progress(progress.total));
    }

    header
}

/// The width of the progress column, sized for `max_total`, with room for at least two digits on each side (`5`
/// columns) and limited to half of the body.
fn progress_width(body: Rect, max_total: usize) -> u16 {
    let digits = (max_total.max(1).ilog10() as u16 + 1).max(2);
    (2 * digits + 1).min(body.width / 2)
}

/// Draws the lines of `pane` that fit in `area`, from its scroll position, and returns the furthest column the pane can
/// scroll to horizontally. `line` builds the line at an index, and only the drawn lines are built.
fn draw_lines(
    app: &App,
    buffer: &mut Buffer,
    area: Rect,
    count: usize,
    pane: Pane,
    count_width: u16,
    line: impl Fn(usize) -> DrawnLine,
) -> u16 {
    let scrolls = app.scrolls();
    let first = scrolls.first(pane) as usize;
    let column = scrolls.column(pane);
    let mut bound = text::ScrollBound::new(column);
    for (index, y) in (first..count).zip(area.top()..area.bottom()) {
        let line = line(index);
        let row = Rect { y, height: 1, ..area };
        if line.holds_position {
            buffer.set_style(row, theme::POSITION);
        } else if line.selected {
            buffer.set_style(row, theme::SELECTED);
        }

        let (fixed, viewport) = text::Viewport::with_gutter(buffer, row, count_width, column);
        if let Some(progress) = line.progress {
            let count = progress.to_string();
            let width = u16::try_from(count.len()).unwrap_or(u16::MAX).min(fixed.width);
            let counter = Rect {
                x: fixed.right() - width,
                width,
                ..fixed
            };
            text::write(buffer, counter, &count, |_| theme::progress(progress, theme::DIM));
        }
        if line.separator {
            let label = text::from_column(viewport.area, viewport.area.x.saturating_add(1));
            text::write(buffer, label, &"─".repeat(usize::from(label.width)), |_| theme::DIM);
            continue;
        }
        // The indentation and label occupy the same scrollable row. Cap the indentation so that deep trees
        // still show their names at the left edge.
        let indent = 1 + line.depth.saturating_mul(2).min(row.width / 3);
        let Some(label) = viewport.segment(usize::from(indent), usize::MAX) else {
            continue;
        };
        if let Some(id) = line.comment {
            comments::draw_line(app, buffer, label, id, 0, &line.label, &mut bound);
            continue;
        }
        text::write_scrolled(buffer, label.area, &line.label, label.column, Some(&mut bound), |byte| {
            let style = line
                .styles
                .iter()
                .find(|(bytes, _)| bytes.contains(&byte))
                .map_or(line.style, |&(_, style)| line.style.patch(style));
            if line.matches.iter().any(|range| range.contains(&byte)) {
                style.patch(theme::SEARCH_MATCH)
            } else {
                style
            }
        });
        if let Some(pulse) = line.pulse {
            pulse::draw(buffer, row, pulse.progress(), app.truecolor());
        }
    }

    bound.max()
}

/// Appends the graph's cells on the row of the commit at `commit` to the label of `drawn`, with `node`, the commit's
/// marker and its style, in the commit's own cell, and the ends of edges to elided ancestors in the style that jj gives
/// them.
fn push_graph(drawn: &mut DrawnLine, app: &App, commit: usize, node: (&str, Style)) {
    let cells = app.graph_line(commit);
    if cells.is_empty() {
        drawn.push(node.0, node.1);
        return;
    }

    let mut end = 0;
    for (start, cell) in cells.match_indices([GRAPH_COMMIT, GRAPH_ELIDED]) {
        drawn.push(&cells[end..start], Style::new());
        if cell.starts_with(GRAPH_COMMIT) {
            drawn.push(node.0, node.1);
        } else {
            drawn.push(cell, theme::ELIDED);
        }
        end = start + cell.len();
    }
    drawn.push(&cells[end..], Style::new());
}

/// The bytes of `matches`, matches in a text, that fall in the text's suffix from `start`, counted from `start`.
fn suffix_matches(matches: &[std::ops::Range<u32>], start: usize) -> impl Iterator<Item = std::ops::Range<usize>> + '_ {
    matches.iter().filter_map(move |bytes| {
        let bytes = (bytes.start as usize).max(start) - start..(bytes.end as usize).saturating_sub(start);
        (!bytes.is_empty()).then_some(bytes)
    })
}
