//! Draws the statusline, whose three parts each say one thing. The start says where the focus is: the path from the
//! commit to the focus with the focus's level inverted, and whether an evolution that the app shows is still loading.
//! The middle says what just happened: the notice, or else the errors that last, centred on the line. The end says
//! which mode receives the keys: a badge for each open mode, read backwards from the innermost mode to the tree at the
//! bottom of the stack, which stays at the right edge, so that each mode that opens appears to the left of the mode
//! that it opens over.
//!
//! Where the line doesn't fit, the path is cut first, then the notice, and the stack drops its bottom modes last, as
//! the priorities of the fields' kinds decide.

use model::Side;
use ratatui::{Frame, layout::Rect, style::Style};

use crate::{
    app::{
        App,
        models::{PathStep, SelectionModel},
    },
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

    let modes = app
        .modes()
        .iter()
        .rev()
        .map(|mode| (format!(" {mode} "), theme::mode(mode)));
    fields.push(Field::stack(modes));

    let spans = fields::lay_out(Row::Statusline, fields, usize::from(area.width));
    text::write_spans(
        frame.buffer_mut(),
        area,
        spans.iter().map(|(text, style)| (text.as_str(), *style)),
    );
}

/// The spans of the path from the commit to the focus, with the focus, the path's last step, inverted.
fn path(app: &App) -> Vec<(String, Style)> {
    let steps = SelectionModel::new(app).head.0;
    let mut path = Vec::new();
    for (index, step) in steps.iter().enumerate() {
        if index > 0 {
            path.push((PATH_SEPARATOR.to_owned(), theme::DIM));
        }

        let style = if index + 1 == steps.len() {
            theme::INVERTED
        } else {
            Style::new()
        };
        let label = match step {
            PathStep::Commit { id, prefix_len } => {
                path.extend(
                    fields::change_id(id.as_ref(), *prefix_len, theme::CHANGE_PREFIX)
                        .into_iter()
                        .map(|(text, id_style)| (text, style.patch(id_style))),
                );
                continue;
            }
            PathStep::Description => "description".to_owned(),
            PathStep::File(path) => path.to_string(),
            PathStep::Folder(directory) => folder_name(directory),
            PathStep::Hunk { index, count } => format!("hunk {}/{count}", index + 1),
            PathStep::Line { side, number } => {
                // A description's line is numbered within the description.
                let noun = if steps.contains(&PathStep::Description) {
                    "line "
                } else {
                    ""
                };

                let sign = if *side == Side::Old { "-" } else { "" };

                format!("{noun}{sign}{number}")
            }
            PathStep::Token(index) => format!("token {}", index + 1),
        };
        path.push((label, style));
    }

    path
}
