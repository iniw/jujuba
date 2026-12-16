//! Draws the app's state: the panes in the order of the review tree's levels, from the stack pane on the left, through
//! the files pane, to the diff pane on the right, and the statusline at the bottom, with the panel of the open overlay
//! on top.
//!
//! # UI as data
//!
//! [`draw`] projects [`App`] through its domain projections ([`PanelList`](crate::app::PanelList),
//! [`ShownComment`](crate::app::ShownComment), [`SearchProgress`](crate::app::SearchProgress),
//! [`SelectionPath`](crate::app::selection::SelectionPath)) and lazy viewport [`panes`]. The view
//! decides layout, glyphs, styles, labels and column widths. It derives nothing that actions depend on. State that only
//! affects rendering, such as [`Hold`], [`SideScrolls`] and cached list column widths, lives in [`ViewState`]. Nothing
//! in [`crate::app`] depends on this module; [`crate::Session`] mediates the handoff between them.
//!
//! # Stable layout
//!
//! Elements stay in place as the user moves around the UI, so the screen does not jump. Header rows, diff entry rows
//! and the statusline all go through [`fields::lay_out`]. It places fixed-width elements before ones that grow, pads
//! variable-width fields whose width is predictable, and centres notices so neighbouring elements do not shift.
//!
//! Other layers reinforce that stability across transitions. [`statusline`] anchors the mode stack to the right edge
//! so newly opened modes grow leftward without moving existing badges. [`Hold`] keeps the last complete frame on
//! screen briefly during reloads so panes do not flash empty. When a reload inserts or removes lines above the visible
//! diff, [`App::keep_anchor`](crate::app::App::keep_anchor) pins the shown rows in place.
//!
//! Drawing also obeys the constant-time per-frame budget of [`crate::app`]: each pane reads only the visible lines
//! from its lazy [`PaneModel`](panes::PaneModel), while [`text::Viewport`] writes cells only for visible
//! columns rather than scanning whole lines.

use itertools::Itertools as _;
use jujuba_keymap::{Action, Input, Menu, MenuRow, Overlay, Table};
use jujuba_model::RepoPath;
use jujuba_repo::RangeEnd;
use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Style},
    text::{Line, Span},
    widgets::{Block, Paragraph, Wrap},
};
use unicode_width::UnicodeWidthStr as _;

use self::{
    fields::{Field, Kind, Row},
    panel::{Body, Panel, Placement},
};
pub(crate) use self::{hold::Hold, side_scroll::SideScrolls};
use crate::app::{
    App, CHANGE_ID_LEN, ErrorChain, Focused, OverlayState, Pane, PickerRow, PickerState, PreviewStatus, SearchKind,
    SearchPrompt, TypedRevset, text::plural,
};

mod comments;
mod diff;
pub mod fields;
mod hold;
mod line_panes;
pub mod lists;
mod panel;
pub mod panes;
mod pulse;
mod side_scroll;
mod statusline;
pub mod text;

/// What the view keeps between frames: render-only state that [`App`] does not hold, because nothing in
/// [`crate::app`] or its behaviour tests depends on it.
#[derive(Default)]
pub(crate) struct ViewState {
    /// The panes of the last frame in which they were complete, which the screen shows for a while when the panes of
    /// the current state aren't.
    pub(crate) hold: Hold,

    pub(crate) side_scrolls: SideScrolls,

    /// Cached list panel column widths, measured incrementally per commit for the unreviewed list.
    list_columns: lists::ListColumns,
}

/// Draws `app` on `frame`, with the stack, files and diff panes of an earlier frame while the [`Hold`] of `state`
/// keeps them, each pane scrolled sideways as [`SideScrolls`] says, and records how far each drawn pane can scroll.
///
/// Called by [`crate::Session::draw`] after [`App::prepare_frame`]. Reads [`App`] strictly through its domain
/// projections, lazy [`panes`] and accessors, and never mutates application state.
pub(crate) fn draw(app: &App, frame: &mut Frame, state: &mut ViewState) {
    let panes = app.panes();

    if let Some(error) = app.blocking_error() {
        let block = Block::bordered().title(" jujuba ");
        frame.render_widget(
            Paragraph::new(ErrorChain(error).to_string())
                .style(theme::ERROR)
                .wrap(Wrap { trim: false })
                .block(block),
            Rect {
                height: panes.statusline.y,
                ..frame.area()
            },
        );
    } else {
        let areas = [Pane::Stack, Pane::Files, Pane::Diff].map(|pane| panes.area(pane));
        let complete = app.panes_draw_complete();

        if !state.hold.keeps(complete, areas, app.now().instant, frame.buffer_mut()) {
            let [stack, files, diff] = areas;
            let limit = line_panes::draw_stack(app, frame, stack, state.side_scrolls.column(Pane::Stack));
            state.side_scrolls.set_limit(Pane::Stack, limit);
            let limit = line_panes::draw_files(app, frame, files, state.side_scrolls.column(Pane::Files));
            state.side_scrolls.set_limit(Pane::Files, limit);
            let limit = diff::draw(app, frame, diff, state.side_scrolls.column(Pane::Diff));
            state.side_scrolls.set_limit(Pane::Diff, limit);
            state.hold.drew(complete, areas, frame.buffer_mut());
        }

        let limit = lists::draw_list_panel(
            app,
            frame,
            panes.area(Pane::List),
            state.side_scrolls.column(Pane::List),
            &mut state.list_columns,
        );
        state.side_scrolls.set_limit(Pane::List, limit);
    }

    statusline::draw(app, frame, panes.statusline);

    match app.modes().overlay() {
        Some(Overlay::Menu(menu)) => draw_menu(app, Some(menu), frame),
        Some(Overlay::View) => draw_menu(app, None, frame),
        Some(Overlay::Input(_)) | None => {}
    }

    match app.modes().input() {
        Some(OverlayState::Editor(editor)) => comments::draw_editor(app, editor, &panes, frame),
        Some(OverlayState::Search(prompt)) => draw_search_prompt(app, prompt, frame),
        Some(OverlayState::Picker(picker)) => draw_open_picker(app, picker, frame),
        None => {}
    }
}

/// How the panes name the folder of `directory`: the directory's path, such as `crates/repo/`.
pub(crate) fn folder_name(directory: &RepoPath) -> String {
    format!("{directory}/")
}

/// What jj shows in place of the title of a commit without a description.
const DESCRIPTION_PLACEHOLDER: &str = "(no description set)";

/// The title of a commit as the panes show it, and its style: the first line of its description, unstyled, or what jj
/// shows for a commit without one, in `placeholder`, such as [`theme::DESCRIPTION_PLACEHOLDER`].
pub(crate) fn display_title(first_line: &str, placeholder: Style) -> (&str, Style) {
    if first_line.is_empty() {
        (DESCRIPTION_PLACEHOLDER, placeholder)
    } else {
        (first_line, Style::new())
    }
}

/// The title of `commit` as [`display_title`] gives it, with the placeholder of a commit that isn't known to be empty,
/// or `root()` for the root commit, as `jj log` shows it.
fn commit_title(commit: &jujuba_repo::CommitMetadata) -> (&str, Style) {
    if commit.is_root {
        return ("root()", theme::ROOT);
    }

    display_title(
        commit.description.lines().next().unwrap_or_default(),
        theme::DESCRIPTION_PLACEHOLDER,
    )
}

/// The colours and styles of the view.
pub mod theme {
    use jujuba_keymap::{Mode, Overlay};
    use ratatui::style::{Color, Modifier, Style};

    use crate::app::Notice;
    use crate::view::SELECTION_BACKGROUND;

    pub(super) const SELECTED: Style = Style::new().bg(SELECTION_BACKGROUND);

    /// The rows of the stack and files panes that hold the position, while it is below their level.
    pub(super) const POSITION: Style = Style::new().bg(super::POSITION_BACKGROUND);
    pub(super) const SELECTED_TOKEN: Style = Style::new().add_modifier(Modifier::REVERSED);
    pub(super) const DIM: Style = Style::new().fg(Color::DarkGray);
    pub(super) const HEADER: Style = Style::new().add_modifier(Modifier::BOLD);
    pub(super) const REVIEWED: Style = Style::new().fg(Color::Green);
    pub(super) const PARTIAL: Style = Style::new().fg(Color::Yellow);

    pub(super) const REMOVED: Style = Style::new().fg(Color::Red);
    pub(super) const ADDED: Style = Style::new().fg(Color::Green);
    pub(super) const REMOVED_CHANGE: Style = Style::new().fg(Color::Red).bg(Color::Indexed(52));
    pub(super) const ADDED_CHANGE: Style = Style::new().fg(Color::Green).bg(super::ADDED_CHANGE_BACKGROUND);

    /// The changed words of a highlighted removed or added line, whose foreground is the syntax's.
    pub(super) const REMOVED_BACKGROUND: Style = Style::new().bg(Color::Indexed(52));
    pub(super) const ADDED_BACKGROUND: Style = Style::new().bg(super::ADDED_CHANGE_BACKGROUND);

    pub(super) const BOOKMARK: Style = Style::new().fg(Color::Magenta);

    // The parts of a commit as `jj log` colours them by default. They use the terminal's named colours, as jj does, so
    // that the terminal's palette gives them the same colours as in `jj log`.

    /// The shortest unique prefix of a change ID, which `jj log` highlights.
    pub(super) const CHANGE_PREFIX: Style = Style::new().fg(Color::Magenta).add_modifier(Modifier::BOLD);
    pub(super) const WORKING_COPY_CHANGE_PREFIX: Style =
        Style::new().fg(Color::LightMagenta).add_modifier(Modifier::BOLD);

    /// The rest of a change ID after its shortest unique prefix.
    pub(super) const CHANGE_REST: Style = Style::new().fg(Color::DarkGray);

    /// The row of the working-copy commit in the stack pane.
    pub(super) const WORKING_COPY: Style = Style::new().add_modifier(Modifier::BOLD);
    pub(super) const WORKING_COPY_NODE: Style = Style::new().fg(Color::Green).add_modifier(Modifier::BOLD);
    pub(super) const IMMUTABLE_NODE: Style = Style::new().fg(Color::LightCyan).add_modifier(Modifier::BOLD);

    /// The end of an edge to an elided ancestor in the stack pane's graph.
    pub(super) const ELIDED: Style = Style::new().fg(Color::DarkGray);

    /// The placeholder of a commit without a description, and that of an empty commit, which changes no files.
    pub(super) const DESCRIPTION_PLACEHOLDER: Style = Style::new().fg(Color::Yellow);
    pub(super) const EMPTY_DESCRIPTION_PLACEHOLDER: Style = Style::new().fg(Color::Green);
    pub(super) const WORKING_COPY_EMPTY_DESCRIPTION_PLACEHOLDER: Style = Style::new().fg(Color::LightGreen);

    /// What the root commit shows in place of its description.
    pub(super) const ROOT: Style = Style::new().fg(Color::Green);

    /// The matches of the search.
    pub(super) const SEARCH_MATCH: Style = Style::new().fg(Color::Black).bg(super::MATCH_BACKGROUND);
    pub(super) const ERROR: Style = Style::new().fg(Color::Red);
    pub(super) const FOCUS_BORDER: Style = Style::new().fg(super::FOCUS_BORDER_COLOR);
    pub(super) const EXTEND_BORDER: Style = Style::new().fg(super::EXTEND_BORDER_COLOR);
    pub(super) const BORDER: Style = Style::new().fg(Color::DarkGray);
    pub(super) const EXTEND_BADGE: Style = Style::new()
        .fg(Color::Black)
        .bg(super::EXTEND_BORDER_COLOR)
        .add_modifier(Modifier::BOLD);

    /// The mark of a scrollbar, on the row of the line that shows the position.
    pub(super) const SCROLL_MARK: Style = Style::new().fg(Color::White);

    pub(super) const COMMENT: Style = Style::new().fg(Color::Yellow);

    /// The bar of the comment that the next `cd` deletes, brighter than a comment's.
    pub(super) const NEXT_DELETED_COMMENT: Style = Style::new()
        .fg(super::NEXT_DELETED_COMMENT_COLOR)
        .add_modifier(Modifier::BOLD);

    /// The text that a comment refers to, underlined in the comment's colour.
    pub(super) const COMMENTED: Style = Style::new()
        .underline_color(Color::Yellow)
        .add_modifier(Modifier::UNDERLINED);

    /// The selected level in the statusline.
    pub(super) const INVERTED: Style = Style::new().add_modifier(Modifier::REVERSED);

    /// Characters that the text escapes, such as control characters.
    pub(super) const ESCAPED: Style = Style::new().add_modifier(Modifier::DIM);

    /// The style of a count of reviewed hunks: green when complete, yellow when partly reviewed, and `base` when
    /// nothing is reviewed or the count is unknown.
    pub(super) fn progress(progress: jujuba_review::Progress, base: Style) -> Style {
        if progress.is_complete() {
            REVIEWED
        } else if progress.is_known() && progress.reviewed() > 0 {
            PARTIAL
        } else {
            base
        }
    }

    /// The style of a pane's border and scrollbar: highlighted while the pane has the focus, in the extend colour while
    /// movements extend its selection, and muted otherwise.
    pub(super) fn pane_border(focused: bool, extending: bool) -> Style {
        match (focused, extending) {
            (true, true) => EXTEND_BORDER,
            (true, false) => FOCUS_BORDER,
            (false, _) => BORDER,
        }
    }

    /// The style of the statusline's badge of `mode`, in the colour of its kind: the tree, a list, a menu, view mode or
    /// a text input.
    pub(super) fn mode(mode: Mode) -> Style {
        let background = match mode {
            Mode::Tree => 110,
            Mode::List(_) => 140,
            Mode::Overlay(Overlay::Menu(_)) => 175,
            Mode::Overlay(Overlay::View) => 186,
            Mode::Overlay(Overlay::Input(_)) => 114,
        };
        Style::new()
            .fg(Color::Black)
            .bg(Color::Indexed(background))
            .add_modifier(Modifier::BOLD)
    }

    /// The style of `notice` in the statusline: coloured text on a background tinted with the colour of its level.
    pub(super) fn notice(notice: &Notice) -> Style {
        let (foreground, background) = match notice {
            Notice::Info(_) => (Color::Indexed(250), Color::Indexed(236)),
            Notice::Warning(_) => (Color::Indexed(221), Color::Indexed(58)),
            Notice::Error(_) => (Color::Indexed(210), Color::Indexed(52)),
        };
        Style::new().fg(foreground).bg(background)
    }

    /// The style of text that the syntax highlighting gives `kind`, which only sets the foreground and modifiers, so
    /// that the diff's highlights stay visible as backgrounds.
    pub fn syntax(kind: jujuba_syntax::Kind) -> Style {
        use jujuba_syntax::Kind;

        let color = |color| Style::new().fg(color);

        match kind {
            Kind::Keyword => color(Color::Magenta),
            Kind::Function | Kind::Tag => color(Color::Blue),
            Kind::Type | Kind::Constructor | Kind::Namespace => color(Color::Cyan),
            Kind::String | Kind::Code => color(Color::Green),
            Kind::Escape | Kind::ListMarker => color(Color::Yellow),
            Kind::Number | Kind::Constant => color(Color::Indexed(215)),
            Kind::Attribute | Kind::Label => color(Color::LightMagenta),
            Kind::Comment | Kind::Quote => color(Color::DarkGray).add_modifier(Modifier::ITALIC),
            Kind::Heading => color(Color::Blue).add_modifier(Modifier::BOLD),
            Kind::Emphasis => Style::new().add_modifier(Modifier::ITALIC),
            Kind::Strong => Style::new().add_modifier(Modifier::BOLD),
            Kind::Strikethrough => Style::new().add_modifier(Modifier::CROSSED_OUT),
            Kind::Link => color(Color::Cyan).add_modifier(Modifier::UNDERLINED),
            Kind::DiffAddition => ADDED,
            Kind::DiffDeletion => REMOVED,
            Kind::DiffChange => color(Color::Yellow),
            Kind::Operator | Kind::Punctuation | Kind::Variable | Kind::Property => Style::new(),
        }
    }
}

/// The background of the selected rows.
pub const SELECTION_BACKGROUND: Color = Color::Indexed(237);

/// The background of the rows that hold the position, a lighter shade of the selection's.
pub const POSITION_BACKGROUND: Color = Color::Indexed(240);

/// The background of the changed text of an added row.
pub const ADDED_CHANGE_BACKGROUND: Color = Color::Indexed(22);

/// The colour of the focus border, the border of the element where the keys act.
pub const FOCUS_BORDER_COLOR: Color = Color::Cyan;

/// The colour of the focus border and statusline badge while movements extend the selection.
pub const EXTEND_BORDER_COLOR: Color = Color::Indexed(215);

/// The background of a match of the search.
pub const MATCH_BACKGROUND: Color = Color::Yellow;

/// The colour of the bar of the comment that the next `cd` deletes.
pub const NEXT_DELETED_COMMENT_COLOR: Color = Color::LightYellow;

/// Draws the panel of `menu`, the innermost menu, or of view mode if `None`, with its categorized sections and keys,
/// above the right end of the statusline. Sections that don't fit the height of the screen continue in another column
/// without splitting a section header from its rows.
fn draw_menu(app: &App, menu: Option<Menu>, frame: &mut Frame) {
    let applies = |action| app.applies(action);
    let (overlay, name, sections) = match menu {
        Some(menu) => (
            Overlay::Menu(menu),
            menu.label(),
            app.modes().menu_sections(menu, app.is_extending(), applies),
        ),
        None => (Overlay::View, "View", Table::View.sections(applies)),
    };

    // Format each row's keys once so measuring and rendering reuse the same strings.
    let key_strings: Vec<Vec<(Vec<String>, usize)>> = sections
        .iter()
        .map(|section| {
            section
                .rows
                .iter()
                .map(|row| {
                    let names = row.keys.iter().map(ToString::to_string).collect_vec();
                    let width = names
                        .iter()
                        .map(|name| name.width() + 2)
                        .sum::<usize>()
                        .saturating_sub(2);
                    (names, width)
                })
                .collect_vec()
        })
        .collect_vec();
    let key_width = key_strings.iter().flatten().map(|(_, width)| *width).max().unwrap_or(0);

    let format_row = |row: &MenuRow, (names, width): (Vec<String>, usize)| {
        let mut spans = vec![Span::raw(" ")];
        let text_style = if row.available { Style::new() } else { theme::DIM };

        for (index, name) in names.into_iter().enumerate() {
            if index > 0 {
                spans.push(Span::styled(", ", theme::DIM));
            }

            spans.push(Span::styled(name, text_style));
        }

        spans.push(Span::raw(" ".repeat(key_width - width + 2)));
        spans.push(Span::styled(row.label(), text_style));

        let options = app.view_options();
        let value = match row.action {
            Action::CycleDiffMode => Some(app.diff_mode().to_string()),
            Action::CycleSplitMode => Some(options.split.to_string()),
            Action::ToggleFileTree => Some(options.folds.layout().to_string()),
            _ => None,
        };
        if let Some(value) = value {
            spans.push(Span::styled(format!(" · {value}"), theme::DIM));
        }

        Line::from(spans)
    };

    let formatted_sections = sections
        .iter()
        .zip(key_strings)
        .map(|(section, section_keys)| {
            let rows = section
                .rows
                .iter()
                .zip(section_keys)
                .map(|(row, keys)| format_row(row, keys))
                .collect_vec();
            (section.title, rows)
        })
        .collect_vec();
    let cell_width = formatted_sections
        .iter()
        .flat_map(|(title, rows)| rows.iter().map(Line::width).chain(title.map(|t| 1 + t.width() + 2)))
        .max()
        .unwrap_or(0);

    let format_header = |title: &'static str| {
        let rule_width = cell_width.saturating_sub(1 + title.width() + 1).max(1);
        Line::from(vec![
            Span::raw(" "),
            Span::styled(title, theme::DIM),
            Span::raw(" "),
            Span::styled("─".repeat(rule_width), theme::BORDER),
        ])
    };

    // The panel's borders and the statusline take three rows.
    let max_height = usize::from(frame.area().height.saturating_sub(3)).max(1);
    let mut columns: Vec<Vec<Line<'_>>> = vec![Vec::new()];

    for (title, rows) in formatted_sections {
        let section_len = rows.len() + usize::from(title.is_some());
        let current_len = columns.last().map_or(0, Vec::len);

        // Keep a whole section in one column when it fits in a column, and never orphan a header on the last row.
        if current_len > 0
            && ((section_len <= max_height && current_len + section_len > max_height)
                || (title.is_some() && current_len + 2 > max_height))
        {
            columns.push(Vec::new());
        }

        if let Some(title) = title {
            columns
                .last_mut()
                .expect("columns is non-empty")
                .push(format_header(title));
        }

        for row in rows {
            if columns.last().expect("columns is non-empty").len() >= max_height {
                columns.push(Vec::new());
            }
            columns.last_mut().expect("columns is non-empty").push(row);
        }
    }

    let height = columns.iter().map(Vec::len).max().unwrap_or(1).max(1);
    let column_stride = cell_width + 2;
    let lines = (0..height)
        .map(|row_index| {
            let mut line = Line::default();
            for (col_index, column) in columns.iter_mut().enumerate() {
                if let Some(cell) = column.get_mut(row_index) {
                    let target_x = col_index * column_stride;
                    if line.width() < target_x {
                        line.push_span(" ".repeat(target_x - line.width()));
                    }
                    line.extend(std::mem::take(&mut cell.spans));
                }
            }
            line
        })
        .collect_vec();

    // The body leaves a column after the longest line, as before the first.
    let width = lines.iter().map(Line::width).max().unwrap_or(0) + 1;
    let placement = Placement::Corner {
        width: u16::try_from(width).unwrap_or(u16::MAX),
        height: u16::try_from(lines.len()).unwrap_or(u16::MAX),
    };
    Panel {
        header: vec![Field::name(name)],
        placement,
        body: Body::Text(lines),
    }
    .draw(frame, is_focused(app, overlay));
}

/// Draws the search prompt, as wide as the screen over the bottom of the panes and the statusline, with the query in
/// its body. Its header says how the query matches, what the search looks through, and how many matches it has or the
/// error of its regex, and ends with the prompt's keys.
fn draw_search_prompt(app: &App, prompt: &SearchPrompt, frame: &mut Frame) {
    let kinds = [SearchKind::Fuzzy, SearchKind::Regex].map(|kind| kind.to_string().width());
    let mut header = vec![
        Field::name("Search"),
        Field::state(
            vec![(prompt.kind.to_string(), Style::new())],
            kinds.into_iter().max().unwrap_or(0),
        ),
        Field::text(Kind::Subject, prompt.scope().pane()),
    ];

    match prompt.status(app.now().instant) {
        PreviewStatus::Idle => {}
        PreviewStatus::Invalid(error) => header.push(Field::new(Kind::Note, vec![(error, theme::ERROR)])),
        PreviewStatus::Search { progress, has_sources } => {
            let more = if progress.is_truncated || progress.is_slow {
                "+"
            } else {
                ""
            };
            let count = match progress.matches.len() {
                0 if progress.is_slow || !has_sources => "searching…".to_owned(),
                0 if progress.is_done => "no matches".to_owned(),
                1 if more.is_empty() => "1 match".to_owned(),
                count => format!("{count}{more} matches"),
            };
            header.push(Field::text(Kind::Count, count));
        }
    }

    header.extend(hints(app, Input::SearchPrompt));

    Panel {
        header,
        placement: Placement::Statusline,
        body: Body::Input {
            input: &prompt.query,
            colors: &[],
            ghost: app.search_completion(),
        },
    }
    .draw(frame, is_focused(app, Overlay::Input(Input::SearchPrompt)));
}

/// Draws the open picker: its header with what it picks, how many entries it has and its keys, the typed text, and its
/// rows. A picker of the range highlights the typed revset, and says the error of a typed text that is no revset when
/// no row matches it.
fn draw_open_picker(app: &App, picker: &PickerState, frame: &mut Frame) {
    /// The panel of a picker on a screen.
    const PICKER: Placement = Placement::Middle { width: 100, height: 20 };

    let (rows, selected) = picker.rows();
    let error = |error: String| Field::new(Kind::Note, vec![(error, theme::ERROR)]);
    let listing = || Field::new(Kind::Note, vec![("listing…".to_owned(), theme::DIM)]);
    let (name, status) = match picker {
        PickerState::Workspace(picker) => (
            "Workspace",
            match picker.error() {
                Some(message) => error(message.to_owned()),
                None if picker.is_listing() => listing(),
                None => Field::count(picker.count(), "workspace"),
            },
        ),
        PickerState::Branch(picker) => (
            "Branch",
            match picker.error() {
                Some(message) => error(message.to_owned()),
                None if picker.is_listing() => listing(),
                None => Field::count(picker.count(), "bookmark"),
            },
        ),
        PickerState::Range(range) => (
            match range.end {
                RangeEnd::Base => "Base",
                RangeEnd::Head => "Head",
            },
            match &range.typed {
                TypedRevset::Invalid(message) if rows.is_empty() => error(message.clone()),
                TypedRevset::Resolved { commits, .. } => Field::count(commits.len(), "commit"),
                _ => Field::count(range.picker.count(), "commit"),
            },
        ),
    };
    let row = |index: usize| match &rows[index] {
        PickerRow::Current(name) => {
            let mut spans = match picker {
                PickerState::Workspace(_) => vec![(format!("@ {name}"), Style::new())],
                PickerState::Branch(_) => vec![(format!(" {name}"), theme::BOOKMARK)],
                PickerState::Range(range) => range
                    .current_spans
                    .pieces()
                    .map(|(text, kind)| (text.to_owned(), kind.map_or_else(Style::new, theme::syntax)))
                    .collect(),
            };
            spans.push(("  · current".to_owned(), theme::DIM));

            spans
        }
        PickerRow::Revset {
            spans, commit_count, ..
        } => {
            let mut spans = spans
                .pieces()
                .map(|(text, kind)| (text.to_owned(), kind.map_or_else(Style::new, theme::syntax)))
                .collect_vec();
            spans.push((format!("  · {}", plural(*commit_count, "commit")), theme::DIM));

            spans
        }
        PickerRow::Commit(commit) => {
            let mut spans = fields::change_id(
                commit.change_id.as_ref(),
                commit.change_id_prefix_len,
                theme::CHANGE_PREFIX,
            );
            for bookmark in &commit.bookmarks {
                spans.push((format!(" {bookmark}"), theme::BOOKMARK));
            }

            let (title, title_style) = commit_title(commit);
            spans.push((format!(" {title}"), title_style));

            spans
        }
        PickerRow::Workspace(workspace) => {
            let current = if Some(workspace.name.as_str()) == app.workspace_name() {
                "@"
            } else {
                " "
            };

            let commit = &workspace.working_copy;
            let (title, title_style) = commit_title(commit);
            let mut spans = vec![(format!("{current} {}  ", workspace.name), Style::new())];
            spans.extend(fields::change_id(
                commit.change_id.as_ref(),
                commit.change_id_prefix_len,
                theme::CHANGE_PREFIX,
            ));
            spans.push((format!(" {title}"), title_style));

            spans
        }
        PickerRow::Branch(branch) => {
            let commit = &branch.commit;
            let (title, title_style) = commit_title(commit);
            let mut spans = vec![(format!(" {}", branch.name), theme::BOOKMARK)];

            if let PickerState::Branch(picker) = picker
                && picker.current() == Some(branch.name.as_str())
            {
                spans.push(("  · current".to_owned(), theme::DIM));
            }

            spans.push((format!("  {}  ", plural(branch.commit_count, "commit")), theme::DIM));
            spans.extend(fields::change_id(
                commit.change_id.as_ref(),
                commit.change_id_prefix_len,
                theme::CHANGE_PREFIX,
            ));
            spans.push((format!(" {title}"), title_style));

            spans
        }
    };

    let mut header = vec![Field::name(name), status];
    header.extend(hints(app, Input::Picker(picker.kind())));
    // The typed revset is highlighted as a revset.
    let colors = match picker {
        PickerState::Range(range) => range
            .query_spans
            .pieces()
            .map(|(text, kind)| (text.to_owned(), kind.map_or_else(Style::new, theme::syntax)))
            .collect(),
        PickerState::Workspace(_) | PickerState::Branch(_) => Vec::new(),
    };
    Panel {
        header,
        placement: PICKER,
        body: Body::Picker {
            input: picker.query(),
            colors: &colors,
            count: rows.len(),
            selected,
            row: Box::new(row),
        },
    }
    .draw(frame, is_focused(app, Overlay::Input(Input::Picker(picker.kind()))));
}

/// The hints at the end of the input's header, with the first key and label of each action, such as `esc Close`.
fn hints(app: &App, input: Input) -> impl Iterator<Item = Field> {
    input.hints(|action| app.applies(action)).map(|row| {
        Field::new(
            Kind::Hint,
            vec![(format!("{} {}", row.keys[0], row.label()), theme::DIM)],
        )
    })
}

/// Draws the border of a pane in `area` in `border`, with the header of `fields` in its top border, and returns the
/// area inside the border. The header is written over the border, so the parts of the header without a colour of their
/// own, such as the name, take the border's colour. The header goes through the text writer, so that control characters
/// in a title, such as a commit's description, show escaped.
fn draw_pane_border(frame: &mut Frame, area: Rect, fields: Vec<Field>, border: Style) -> Rect {
    let block = Block::bordered().border_style(border);
    let body = block.inner(area);
    frame.render_widget(block, area);
    let width = area.width.saturating_sub(2);
    let spans = fields::lay_out(Row::Header, fields, usize::from(width));
    text::write_spans(
        frame.buffer_mut(),
        Rect {
            x: area.x + 1,
            width,
            height: 1,
            ..area
        },
        spans.iter().map(|(text, style)| (text.as_str(), *style)),
    );

    body
}

/// A pane's scrollbar, in lines of the pane: it has `count` lines, shows them from `first`, and marks the line `mark`.
pub(super) struct Scrollbar {
    pub(super) count: u32,
    pub(super) first: u32,
    pub(super) mark: Option<u32>,
}

impl Scrollbar {
    /// Draws the scrollbar in the right border of the pane in `area`, which [`draw_pane_border`] drew, in `style`. The
    /// border is the track. The thumb covers the part of it that stands for the lines on screen, and the mark the line
    /// `mark`. A pane whose lines fit gets neither.
    pub(super) fn draw(self, frame: &mut Frame, area: Rect, style: Style) {
        let Self { count, first, mark } = self;
        let height = area.height.saturating_sub(2);
        if height == 0 || count <= u32::from(height) || area.width < 2 {
            return;
        }

        // The track's row of a line, as a number of rows from the top, which is below `height` for a line of the pane.
        let row = |line: u32| u64::from(line) * u64::from(height) / u64::from(count);
        let y = |row: u64| area.y + 1 + u16::try_from(row).unwrap_or(height).min(height - 1);
        // The thumb ends at the row of the line after the last one on screen, rounded up, so that it covers at least
        // the row of its first line.
        let start = row(first);
        let end = (u64::from(first + u32::from(height)) * u64::from(height)).div_ceil(u64::from(count));
        let x = area.right() - 1;
        let buffer = frame.buffer_mut();

        for row in start..end {
            buffer[(x, y(row))].set_symbol("┃").set_style(style);
        }

        if let Some(mark) = mark {
            buffer[(x, y(row(mark)))].set_symbol("◀").set_style(theme::SCROLL_MARK);
        }
    }
}

/// Whether `overlay` has the focus, as every panel has while it is open.
fn is_focused(app: &App, overlay: Overlay) -> bool {
    app.focused() == Focused::Overlay(overlay)
}
