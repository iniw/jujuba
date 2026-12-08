//! Draws the app's state: the panes in the order of the review tree's levels, from the stack pane on the left, through
//! the files pane, to the diff pane on the right, and the statusline at the bottom, with the panel of the open overlay
//! on top.

use itertools::Itertools as _;
use keymap::{Action, Input, Menu, MenuRow, Overlay, Table};
use model::RepoPath;
use outline::{Part, PartId};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Position, Rect},
    style::{Color, Style},
    text::{Line, Span},
    widgets::{Block, Paragraph, Wrap},
};
use repo::RangeEnd;
use unicode_width::UnicodeWidthStr as _;

pub(crate) use self::{
    fields::{Columns, age_in_units, revset as revset_spans},
    hold::Hold,
    lists::{columns as list_panel_columns, description_columns, hunks_columns, item_text},
};
use self::{
    fields::{Field, Kind, Row},
    panel::{Body, Panel, Placement},
};
use crate::app::{
    App, ErrorChain, Focused, OverlayState, Pane, PaneVisibility, PickerRow, PickerState, SearchKind, SearchPrompt,
    TypedRevset,
};

mod comments;
mod diff;
mod fields;
mod hold;
mod line_panes;
mod lists;
mod panel;
mod pulse;
mod statusline;
mod text;

/// Draws `app` on `frame`, with the stack, files and diff panes of an earlier frame while `hold` keeps them, and
/// returns the furthest horizontal scroll column of each pane that was drawn.
pub(crate) fn draw(app: &App, frame: &mut Frame, hold: &mut Hold) -> [Option<u16>; 4] {
    let panes = Panes::new(frame.area(), app);
    let mut horizontal_limits = [None; 4];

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
        horizontal_limits = [Some(0); 4];
    } else {
        let areas = [Pane::Stack, Pane::Files, Pane::Diff].map(|pane| panes.area(pane));
        let complete = app.panes_draw_complete();
        if !hold.keeps(complete, areas, app.now().instant, frame.buffer_mut()) {
            horizontal_limits[Pane::Stack as usize] = Some(line_panes::draw_stack(app, frame, areas[0]));
            horizontal_limits[Pane::Files as usize] = Some(line_panes::draw_files(app, frame, areas[1]));
            horizontal_limits[Pane::Diff as usize] = Some(diff::draw(app, frame, areas[2]));
            hold.drew(complete, areas, frame.buffer_mut());
        }
        horizontal_limits[Pane::List as usize] = Some(lists::draw_list_panel(app, frame, panes.area(Pane::List)));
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

    horizontal_limits
}

/// The areas of the panes on the screen, which the drawing, the mouse and the keys that scroll a pane all take from
/// here: from the left, the stack pane with the list panel under it, the files pane and the diff pane, and the
/// statusline at the bottom.
pub(crate) struct Panes {
    stack: Rect,
    list: Rect,
    files: Rect,
    diff: Rect,
    pub(crate) statusline: Rect,
}

impl Panes {
    /// The panes of `app` on a screen of `area`. The diff pane takes the width that the stack and files panes leave,
    /// and at least half of the screen's width, so that it has room to show the hunks side by side.
    pub(crate) fn new(area: Rect, app: &App) -> Self {
        let [main, statusline] = Layout::vertical([Constraint::Fill(1), Constraint::Length(1)]).areas(area);

        let options = app.view_options();
        let width = |visibility, share: u16, min: u16, max: u16| match visibility {
            PaneVisibility::Hidden => 0,
            PaneVisibility::Shown => (main.width / share).clamp(min, max),
        };
        let (stack, files) = (
            width(options.stack_pane, 5, 28, 48),
            width(options.files_pane, 7, 24, 36),
        );
        // On a narrow screen, the stack and files panes shrink in proportion to their widths.
        let room = main.width / 2;
        let (stack, files) = if stack + files > room {
            let shrunk = u32::from(stack) * u32::from(room) / u32::from(stack + files);
            let stack = u16::try_from(shrunk).expect("a share of a width fits in a width");
            (stack, room - stack)
        } else {
            (stack, files)
        };
        let [column, files, diff] = Layout::horizontal([
            Constraint::Length(stack),
            Constraint::Length(files),
            Constraint::Fill(1),
        ])
        .areas(main);

        // The list panel takes a third of the column, so that the stack pane keeps its height as lists change.
        let [stack, list] =
            Layout::vertical([Constraint::Fill(1), Constraint::Length(column.height / 3)]).areas(column);

        Self {
            stack,
            list,
            files,
            diff,
            statusline,
        }
    }

    /// The area of `pane`, with its border.
    pub(crate) fn area(&self, pane: Pane) -> Rect {
        match pane {
            Pane::Stack => self.stack,
            Pane::List => self.list,
            Pane::Files => self.files,
            Pane::Diff => self.diff,
        }
    }

    /// The area of `pane` inside its border.
    pub(crate) fn body(&self, pane: Pane) -> Rect {
        Block::bordered().inner(self.area(pane))
    }

    /// The pane whose area holds `position`, if any.
    pub(crate) fn at(&self, position: Position) -> Option<Pane> {
        [Pane::Stack, Pane::List, Pane::Files, Pane::Diff]
            .into_iter()
            .find(|&pane| self.area(pane).contains(position))
    }
}

/// The part that a click at `position` selects, on a screen of `area`: the node of the row or line under it in the
/// diff pane or the stack pane, or the entry or folder of the row under it in the files pane. The part belongs to the
/// document that the files and diff panes show, or for the stack pane, to the stack's document.
pub(crate) fn part_at(app: &App, area: Rect, position: Position) -> Option<PartId> {
    let panes = Panes::new(area, app);
    let pane = panes.at(position).filter(|&pane| panes.body(pane).contains(position))?;

    let part = match pane {
        Pane::Diff => diff::node_at(app, panes.body(pane), position).map(Part::Node),
        Pane::Files => line_panes::row_at(app, panes.body(pane), position),
        Pane::Stack => line_panes::commit_at(app, panes.body(pane), position).map(Part::Node),
        Pane::List => return None,
    };

    part.map(Part::id)
}

/// The index of the item that a click at `position` selects in the list panel, on a screen of `area`, if the panel
/// shows one there.
pub(crate) fn list_panel_item_at(app: &App, area: Rect, position: Position) -> Option<usize> {
    let body = Panes::new(area, app).body(Pane::List);

    lists::item_at(app, body, position).filter(|_| body.contains(position))
}

/// `count` and `noun`, in the plural unless `count` is 1, such as `1 commit` or `2 commits`.
pub(crate) fn plural(count: usize, noun: &str) -> String {
    if count == 1 {
        format!("1 {noun}")
    } else {
        format!("{count} {noun}s")
    }
}

/// How the panes name the folder of `directory`: the directory's path, such as `crates/repo/`.
pub(crate) fn folder_name(directory: &RepoPath) -> String {
    format!("{directory}/")
}

/// The last component of `path`.
pub(crate) fn file_name(path: &RepoPath) -> &str {
    let path: &str = path.as_ref();

    path.rsplit('/').next().unwrap_or(path)
}

/// The first `len` characters of an ID, which is ASCII.
pub(crate) fn short(id: &str, len: usize) -> &str {
    &id[..id.len().min(len)]
}

/// How many characters of a change ID the app shows, unless its shortest unique prefix is longer.
pub(crate) const CHANGE_ID_LEN: usize = 4;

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
fn commit_title(commit: &repo::CommitMetadata) -> (&str, Style) {
    if commit.is_root {
        return ("root()", theme::ROOT);
    }

    display_title(
        commit.description.lines().next().unwrap_or_default(),
        theme::DESCRIPTION_PLACEHOLDER,
    )
}

/// The colours and styles of the view.
pub(crate) mod theme {
    use keymap::{Mode, Overlay};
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
    pub(super) const BORDER: Style = Style::new().fg(Color::DarkGray);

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
    pub(super) fn progress(progress: review::Progress, base: Style) -> Style {
        if progress.is_complete() {
            REVIEWED
        } else if progress.is_known() && progress.reviewed() > 0 {
            PARTIAL
        } else {
            base
        }
    }

    /// The style of the statusline's badge of `mode`, in the colour of its kind: the tree, a list, extend mode, a menu,
    /// view mode or a text input.
    pub(super) fn mode(mode: Mode) -> Style {
        let background = match mode {
            Mode::Tree => 110,
            Mode::List(_) => 140,
            Mode::Extend => 215,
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
    pub(crate) fn syntax(kind: syntax::Kind) -> Style {
        use syntax::Kind;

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
            Kind::Operator | Kind::Punctuation | Kind::Variable | Kind::Property => Style::new(),
        }
    }
}

/// The background of the selected rows.
pub(crate) const SELECTION_BACKGROUND: Color = Color::Indexed(237);

/// The background of the rows that hold the position, a lighter shade of the selection's.
pub(crate) const POSITION_BACKGROUND: Color = Color::Indexed(240);

/// The background of the changed text of an added row.
pub(crate) const ADDED_CHANGE_BACKGROUND: Color = Color::Indexed(22);

/// The colour of the focus border, the border of the element where the keys act.
pub(crate) const FOCUS_BORDER_COLOR: Color = Color::Cyan;

/// The background of a match of the search.
pub(crate) const MATCH_BACKGROUND: Color = Color::Yellow;

/// The colour of the bar of the comment that the next `cd` deletes.
pub(crate) const NEXT_DELETED_COMMENT_COLOR: Color = Color::LightYellow;

/// Draws the panel of `menu`, the innermost menu, or of view mode if `None`, with its keys, above the right end of the
/// statusline. The keys that don't fit the height of the screen continue in another column.
fn draw_menu(app: &App, menu: Option<Menu>, frame: &mut Frame) {
    let applies = |action| app.availability(action).is_ok();
    let (overlay, name, rows) = match menu {
        Some(menu) => (Overlay::Menu(menu), menu.label(), app.modes().menu_rows(menu, applies)),
        None => (Overlay::View, "View", Table::View.rows(applies)),
    };
    // The keys of a row are joined by a muted comma, such as `j, down`.
    let keys_width = |row: &MenuRow| row.keys.iter().map(|key| key.to_string().width() + 2).sum::<usize>() - 2;
    let key_width = rows.iter().map(keys_width).max().unwrap_or(0);
    let cells = rows
        .iter()
        .map(|row| {
            let mut spans = vec![Span::raw(" ")];
            for (index, key) in row.keys.iter().enumerate() {
                if index > 0 {
                    spans.push(Span::styled(", ", theme::DIM));
                }
                spans.push(Span::raw(key.to_string()));
            }
            spans.push(Span::raw(" ".repeat(key_width - keys_width(row) + 2)));
            spans.push(Span::raw(row.label()));
            let options = app.view_options();
            let value = match row.action {
                Action::CycleDiffMode => Some(app.diff_mode().to_string()),
                Action::CycleSplitMode => Some(options.split.to_string()),
                Action::ToggleFileTree => Some(options.folds.layout().to_string()),
                Action::ToggleFilesPane => Some(options.files_pane.to_string()),
                Action::ToggleStackPane => Some(options.stack_pane.to_string()),
                _ => None,
            };
            if let Some(value) = value {
                spans.push(Span::styled(format!(" · {value}"), theme::DIM));
            }
            Line::from(spans)
        })
        .collect_vec();
    let cell_width = cells.iter().map(Line::width).max().unwrap_or(0);
    // The panel's borders and the statusline take three rows.
    let height = usize::from(frame.area().height.saturating_sub(3)).clamp(1, cells.len().max(1));
    let lines = (0..height)
        .map(|row| {
            let mut line = Line::default();
            for cell in cells.iter().skip(row).step_by(height) {
                if line.width() > 0 {
                    line.push_span(" ".repeat(cell_width + 1 - line.width() % (cell_width + 1)));
                }
                line.extend(cell.spans.iter().cloned());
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
        Some(Ok(count)) => header.push(Field::text(Kind::Count, count)),
        Some(Err(error)) => header.push(Field::new(Kind::Note, vec![(error, theme::ERROR)])),
        None => {}
    }
    header.extend(hints(app, Table::SearchPrompt));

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
    const PICKER: Placement = Placement::Middle { width: 80, height: 20 };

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
                PickerState::Range(range) => range.current_spans.clone(),
            };
            spans.push(("  · current".to_owned(), theme::DIM));
            spans
        }
        PickerRow::Revset {
            spans, commit_count, ..
        } => {
            let mut spans = spans.to_vec();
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
    header.extend(hints(app, Table::Pickers));
    Panel {
        header,
        placement: PICKER,
        body: Body::Picker {
            input: picker.query(),
            // The typed revset is highlighted as a revset.
            colors: match picker {
                PickerState::Range(range) => &range.query_spans,
                PickerState::Workspace(_) | PickerState::Branch(_) => &[],
            },
            count: rows.len(),
            selected,
            row: Box::new(row),
        },
    }
    .draw(frame, is_focused(app, Overlay::Input(Input::Picker(picker.kind()))));
}

/// The hints of the text input whose keys `table` holds, for the end of its header: each action that applies, with its
/// first key and its label, such as `esc Close`.
fn hints(app: &App, table: Table) -> impl Iterator<Item = Field> {
    table
        .hints(|action| app.availability(action).is_ok())
        .into_iter()
        .map(|row| {
            Field::new(
                Kind::Hint,
                vec![(format!("{} {}", row.keys[0], row.label()), theme::DIM)],
            )
        })
}

/// Draws the border of a pane in `area`, highlighted while the pane has the focus, with the header of `fields` in its
/// top border, and returns the area inside the border. The header is written over the border, so the parts of the
/// header without a colour of their own, such as the name, take the border's colour. The header goes through the text
/// writer, so that control characters in a title, such as a commit's description, show escaped.
fn draw_pane_border(frame: &mut Frame, area: Rect, fields: Vec<Field>, focused: bool) -> Rect {
    let block = Block::bordered().border_style(if focused { theme::FOCUS_BORDER } else { theme::BORDER });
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
    /// Draws the scrollbar in the right border of the pane in `area`, which [`draw_pane_border`] drew, in the border's
    /// colour, highlighted while the pane has the focus. The border is the track. The thumb covers the part of it that
    /// stands for the lines on screen, and the mark the line `mark`. A pane whose lines fit gets neither.
    pub(super) fn draw(self, frame: &mut Frame, area: Rect, focused: bool) {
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
        let style = if focused { theme::FOCUS_BORDER } else { theme::BORDER };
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
