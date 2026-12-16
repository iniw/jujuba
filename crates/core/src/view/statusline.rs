//! Draws the statusline using [`fields::lay_out`]. Its three parts each say one thing. The start says where the focus
//! is: the path from the commit to the focus with the focus's level inverted, and whether an evolution that the app
//! shows is still loading. The middle says what just happened: the notice, or else the errors that last, centred on
//! the line. The end says which mode receives the keys: a badge for each open mode, read backwards from the innermost
//! mode to the tree at the bottom of the stack. Anchoring the stack to the right edge means each mode that opens
//! appears to the left of the mode it opens over without shifting existing badges, following the stable-layout
//! principle of [`super`].
//!
//! Where the line doesn't fit, the path is cut first, then the notice, and the stack drops its bottom modes last, as
//! the priorities of the fields' kinds decide.

use jujuba_keymap::Mode;
use jujuba_model::Side;
use ratatui::{Frame, layout::Rect, style::Style};

use crate::{
    app::{App, PathStep},
    view::{
        fields::{self, Field, Kind, PATH_SEPARATOR, Row},
        folder_name, text, theme,
    },
};

/// Draws the statusline of `app` in `area`.
pub(super) fn draw(app: &App, frame: &mut Frame, area: Rect) {
    if app.is_loading() {
        text::write(frame.buffer_mut(), area, " Loading…", |_| theme::DIM);
        return;
    }

    let mut fields = vec![Field::new(Kind::Subject, path(app))];

    if app.waits_for_evolution() {
        fields.push(Field::new(Kind::Note, vec![("loading…".to_owned(), theme::DIM)]));
    }

    match app.notice() {
        Some(notice) => fields.push(Field::new(
            Kind::Notice,
            vec![(format!(" {notice} "), theme::notice(notice))],
        )),
        None => fields.extend(
            app.lasting_errors()
                .map(|error| Field::new(Kind::Notice, vec![(error, theme::ERROR)])),
        ),
    }

    fields.push(Field::stack(mode_badges(app)));

    let spans = fields::lay_out(Row::Statusline, fields, usize::from(area.width));
    text::write_spans(
        frame.buffer_mut(),
        area,
        spans.iter().map(|(text, style)| (text.as_str(), *style)),
    );
}

/// The badges of the open modes and extend state, read from the innermost to the bottom of the stack. While extending
/// in the tree panes, `EXTEND` replaces `NORMAL`; in a list, `EXTEND` sits above the innermost list and under overlays.
fn mode_badges(app: &App) -> Vec<(String, Style)> {
    let extending = app.is_extending();
    let has_list = app.modes().list().is_some();
    let mut badges = Vec::new();
    let mut placed_extend = false;

    for mode in app.modes().iter() {
        if extending && has_list && !placed_extend && matches!(mode, Mode::Overlay(_)) {
            badges.push((" EXTEND ".to_owned(), theme::EXTEND_BADGE));
            placed_extend = true;
        }

        match mode {
            Mode::Tree if extending && !has_list => {
                badges.push((" EXTEND ".to_owned(), theme::EXTEND_BADGE));
                placed_extend = true;
            }
            mode => badges.push((format!(" {mode} "), theme::mode(mode))),
        }
    }

    if extending && !placed_extend {
        badges.push((" EXTEND ".to_owned(), theme::EXTEND_BADGE));
    }

    badges.reverse();
    badges
}

/// The spans of the path from the commit to the focus, with the focus, the path's last step, inverted.
fn path(app: &App) -> Vec<(String, Style)> {
    let head = app.head_path();
    let mut spans = Vec::new();

    if let Some(commit) = &head.commit {
        let style = if head.steps.is_empty() {
            theme::INVERTED
        } else {
            Style::new()
        };
        spans.extend(
            fields::change_id(commit.id.as_ref(), commit.prefix_len, theme::CHANGE_PREFIX)
                .into_iter()
                .map(|(text, id_style)| (text, style.patch(id_style))),
        );
    }

    for (index, step) in head.steps.iter().enumerate() {
        if !spans.is_empty() {
            spans.push((PATH_SEPARATOR.to_owned(), theme::DIM));
        }

        let style = if index + 1 == head.steps.len() {
            theme::INVERTED
        } else {
            Style::new()
        };
        let label = match step {
            PathStep::Description => "description".to_owned(),
            PathStep::File(path) => path.to_string(),
            PathStep::Folder(directory) => folder_name(directory),
            PathStep::Hunk { index, count } => format!("hunk {}/{count}", index + 1),
            PathStep::Line { side, number } => {
                // A description's line is numbered within the description.
                let noun = if matches!(head.steps.first(), Some(PathStep::Description)) {
                    "line "
                } else {
                    ""
                };

                let sign = if *side == Side::Old { "-" } else { "" };

                format!("{noun}{sign}{number}")
            }
            PathStep::Token(index) => format!("token {}", index + 1),
        };
        spans.push((label, style));
    }

    spans
}
