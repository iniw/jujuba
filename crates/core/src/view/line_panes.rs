//! Draws the panes that list lines: the stack pane, which lists the commits of the stack and the base below them, and
//! the files pane, which lists the entries of the position's commit in their folders. Each draws only the lines that
//! fit, from the first line that the app scrolled it to.

use std::ops::Range;

use jujuba_review::Progress;
use ratatui::{Frame, layout::Rect, style::Style};

use crate::{
    app::{App, GRAPH_COMMIT, GRAPH_ELIDED, HighlightedRevset, Pulse},
    commits::FileStatus,
    view::{
        Scrollbar, comments, display_title, draw_pane_border,
        fields::{self, Field, Kind},
        panes::{
            ChangeLabel, FilesHeader, FilesLine, FilesPane, PaneComment, PaneModel, RangeLabel, RowState, StackLine,
            StackPane,
        },
        pulse, text, theme,
    },
};

/// Draws the stack pane in `area`, and returns the furthest column it can scroll to horizontally.
pub(super) fn draw_stack(app: &App, frame: &mut Frame, area: Rect, column: u16) -> u16 {
    if area.is_empty() {
        return 0;
    }

    let pane = StackPane::new(app);
    let stack = pane.header();
    let mut header = vec![
        Field::name("Stack"),
        Field::progress(stack.progress),
        Field::new(
            Kind::Subject,
            match stack.range {
                RangeLabel::Branch(name) => vec![(name.to_owned(), theme::BOOKMARK)],
                RangeLabel::Revsets(revsets) => revsets
                    .into_iter()
                    .flat_map(HighlightedRevset::pieces)
                    .map(|(text, kind)| (text.to_owned(), kind.map_or_else(Style::new, theme::syntax)))
                    .collect(),
            },
        ),
    ];
    // A stack that failed to load again shows as it was, for as long as the error lasts.
    if let Some(error) = stack.stale {
        header.push(Field::new(Kind::Note, vec![(format!("stale: {error}"), theme::ERROR)]));
    }

    draw_pane(app, frame, &pane, header, column, |line| {
        let mut drawn = DrawnLine::default();

        match line {
            // A row shows the commit's node in the graph, its change ID and its title, in the colours of `jj log`.
            StackLine::Commit {
                change,
                title,
                graph,
                is_working_copy,
                is_empty,
                progress,
                state,
                title_matches,
                pulse,
            } => {
                let (node, prefix_style) = match is_working_copy {
                    true => (("@", theme::WORKING_COPY_NODE), theme::WORKING_COPY_CHANGE_PREFIX),
                    false => (("○", Style::new()), theme::CHANGE_PREFIX),
                };

                if is_working_copy {
                    drawn.style = theme::WORKING_COPY;
                }

                let placeholder = match (is_empty, is_working_copy) {
                    (false, _) => theme::DESCRIPTION_PLACEHOLDER,
                    (true, false) => theme::EMPTY_DESCRIPTION_PLACEHOLDER,
                    (true, true) => theme::WORKING_COPY_EMPTY_DESCRIPTION_PLACEHOLDER,
                };

                drawn.push_commit(graph, node, change, prefix_style);
                // The label ends with the title, the description's first line, whose matches it highlights.
                let title_start = drawn.label.len();
                let (title, title_style) = display_title(title, placeholder);
                drawn.push(title, title_style);

                DrawnLine {
                    matches: title_matches
                        .iter()
                        .map(|bytes| title_start + bytes.start as usize..title_start + bytes.end as usize)
                        .collect(),
                    pulse,
                    progress,
                    state,
                    ..drawn
                }
            }
            // A base commit shows with the node of an immutable commit, as the default base, `trunk()`, is.
            StackLine::Base {
                change,
                title,
                is_root,
                graph,
            } => {
                drawn.push_commit(graph, ("◆", theme::IMMUTABLE_NODE), change, theme::CHANGE_PREFIX);
                // The root commit shows as `jj log` shows it.
                let (title, title_style) = match is_root {
                    true => ("root()", theme::ROOT),
                    false => display_title(title, theme::DESCRIPTION_PLACEHOLDER),
                };
                drawn.push(title, title_style);

                drawn
            }
            // A comment shows under the row of its commit, after the graph's edges that go on below the row.
            StackLine::Comment {
                graph,
                graph_width,
                comment,
            } => DrawnLine {
                label: format!("{graph:graph_width$} "),
                comment: Some(comment),
                ..drawn
            },
        }
    })
}

/// Draws the files pane in `area`, and returns the furthest column it can scroll to horizontally.
pub(super) fn draw_files(app: &App, frame: &mut Frame, area: Rect, column: u16) -> u16 {
    if area.is_empty() {
        return 0;
    }

    let pane = FilesPane::new(app);
    let header = files_header(app, pane.header());

    draw_pane(app, frame, &pane, header, column, |line| {
        let mut drawn = DrawnLine {
            depth: line.depth(),
            ..DrawnLine::default()
        };

        if let Some(row) = line.row() {
            drawn.progress = row.progress;
            drawn.state = row.state;
            drawn.pulse = row.pulse;
        }

        match line {
            FilesLine::Description { .. } => drawn.label.push_str("description"),
            FilesLine::File {
                path,
                name,
                status,
                row,
                ..
            } => {
                // The label is the end of the file's path, whose bytes the matches of paths cover.
                drawn.matches = suffix_matches(row.matches, path.as_ref().len() - name.len()).collect();
                drawn.label.push_str(name);
                drawn.style = match status {
                    FileStatus::Added => theme::ADDED,
                    FileStatus::Deleted => theme::REMOVED,
                    FileStatus::Modified => Style::new(),
                    FileStatus::Unchanged => theme::DIM,
                };
            }
            // A folder shows whether it is open and its name.
            FilesLine::Folder {
                path, is_closed, row, ..
            } => {
                let marker = if is_closed { "▸" } else { "▾" };
                let name = format!("{}/", path.file_name());
                // The matches are in the folder's path and the `/` after it, and the label ends with its name and
                // the `/`, after the marker.
                drawn.matches = suffix_matches(row.matches, path.as_ref().len() + 1 - name.len())
                    .map(|bytes| bytes.start + marker.len() + 1..bytes.end + marker.len() + 1)
                    .collect();
                drawn.label = format!("{marker} {name}");
                drawn.style = theme::DIM;
            }
            FilesLine::Separator => drawn.separator = true,
            FilesLine::Comment { comment, .. } => drawn.comment = Some(comment),
        }

        drawn
    })
}

/// A line of a pane, as it draws.
#[derive(Default)]
struct DrawnLine<'a> {
    /// How many levels the line is indented.
    depth: usize,

    label: String,
    style: Style,

    /// The parts of the label that have styles of their own, which patch `style`: the bytes of each part, in order, and
    /// its style.
    styles: Vec<(Range<usize>, Style)>,

    /// The bytes of the label that matches of the search cover, in order.
    matches: Vec<Range<usize>>,

    /// The pulse of the line's commit or file, which a reload changed, while it fades.
    pulse: Option<Pulse>,
    progress: Option<Progress>,
    separator: bool,

    /// The comment that the line shows after its label, which is then the graph's edges or empty.
    comment: Option<PaneComment<'a>>,

    state: RowState,
}

impl DrawnLine<'_> {
    /// Appends `text` to the label, in `style`.
    fn push(&mut self, text: &str, style: Style) {
        let start = self.label.len();
        self.label.push_str(text);
        self.styles.push((start..self.label.len(), style));
    }

    /// Appends what a commit's row shows before its title: the cells of `graph` on the row, with `node`, the commit's
    /// marker and its style, in the commit's own cell, and the ends of edges to elided ancestors in the style that jj
    /// gives them, then the change ID of `change`, with its prefix in `prefix_style`.
    fn push_commit(&mut self, graph: &str, node: (&str, Style), change: ChangeLabel<'_>, prefix_style: Style) {
        if graph.is_empty() {
            self.push(node.0, node.1);
        } else {
            let mut end = 0;
            for (start, cell) in graph.match_indices([GRAPH_COMMIT, GRAPH_ELIDED]) {
                self.push(&graph[end..start], Style::new());

                if cell.starts_with(GRAPH_COMMIT) {
                    self.push(node.0, node.1);
                } else {
                    self.push(cell, theme::ELIDED);
                }

                end = start + cell.len();
            }

            self.push(&graph[end..], Style::new());
        }

        self.push(" ", Style::new());

        for (text, style) in fields::change_id(change.id.as_ref(), change.prefix_len, prefix_style) {
            self.push(&text, style);
        }

        self.push(" ", Style::new());
    }
}

/// The fields of the files pane's header, which describe the commits whose entries it lists: for several commits, their
/// number and their range, and for one commit, its age, since its row in the stack pane shows its change ID and title;
/// then the number of files, the lines that they add and remove, and the progress of the files and the description.
fn files_header(app: &App, header: FilesHeader<'_>) -> Vec<Field> {
    let mut fields = vec![Field::name("Files")];
    let Some(shown) = header.shown else {
        return fields;
    };
    if let Some((oldest, newest)) = shown.range {
        let id = |label: ChangeLabel<'_>| fields::change_id(label.id.as_ref(), label.prefix_len, theme::CHANGE_PREFIX);
        let mut range = id(oldest);
        range.push(("..".to_owned(), Style::new()));
        range.extend(id(newest));
        fields.push(Field::count(shown.count, "commit"));
        fields.push(Field::new(Kind::Subject, range));
    } else if let Some(authored) = shown.authored {
        fields.push(Field::age(authored, app.now().timestamp));
    }

    fields.push(Field::count(shown.files, "file"));
    fields.push(Field::lines(shown.lines));
    fields.extend(shown.progress.map(Field::progress));

    fields
}

/// Draws `pane` with `header` in its border and its lines in view, from its scroll position, and returns the furthest
/// column the pane can scroll to horizontally. `drawn` says how a line draws, and only the lines in view are built.
fn draw_pane<'a, P: PaneModel>(
    app: &App,
    frame: &mut Frame,
    pane: &P,
    header: Vec<Field>,
    column: u16,
    drawn: impl Fn(P::Line) -> DrawnLine<'a>,
) -> u16 {
    let pane_frame = pane.frame();
    let border = theme::pane_border(pane_frame.is_focused, pane_frame.is_extending);
    let body = draw_pane_border(frame, pane_frame.area, header, border);
    if pane.is_empty() {
        return 0;
    }

    Scrollbar {
        count: pane.len() as u32,
        first: pane_frame.first,
        mark: pane_frame.position_line,
    }
    .draw(frame, pane_frame.area, border);

    let buffer = frame.buffer_mut();
    let mut bound = text::ScrollBound::new(column);
    for (y, line) in pane.visible() {
        let line = drawn(line);
        let row = Rect { y, height: 1, ..body };

        if line.state.holds_position {
            buffer.set_style(row, theme::POSITION);
        } else if line.state.is_selected {
            buffer.set_style(row, theme::SELECTED);
        }

        let (fixed, viewport) = text::Viewport::with_gutter(buffer, row, pane_frame.gutter_width, column);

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
        let indent = 1 + line.depth.saturating_mul(2).min(usize::from(row.width / 3));
        let Some(label) = viewport.segment(indent, usize::MAX) else {
            continue;
        };
        if let Some(comment) = &line.comment {
            comments::draw_line(buffer, label, comment, &line.label, &mut bound);
            continue;
        }

        text::write_scrolled(
            buffer,
            label.area,
            &line.label,
            label.column,
            Some(&mut bound),
            |byte| {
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
            },
        );

        if let Some(pulse) = line.pulse {
            pulse::draw(buffer, row, pulse.progress(), app.truecolor());
        }
    }

    bound.max()
}

/// The bytes of `matches`, matches in a text, that fall in the text's suffix from `start`, counted from `start`.
fn suffix_matches(matches: &[Range<u32>], start: usize) -> impl Iterator<Item = Range<usize>> + '_ {
    matches.iter().filter_map(move |bytes| {
        let bytes = (bytes.start as usize).max(start) - start..(bytes.end as usize).saturating_sub(start);

        (!bytes.is_empty()).then_some(bytes)
    })
}
