//! Draws the statusline, whose three parts each say one thing. The start says where the focus is: the path from the
//! commit to the focus with the focus's level inverted, and whether an evolution that the app shows is still loading.
//! The middle says what just happened: the notice, or else the errors that last, centred on the line. The end says
//! which mode receives the keys: a badge for each open mode, read backwards from the innermost mode to the tree at the
//! bottom of the stack, which stays at the right edge, so that each mode that opens appears to the left of the mode
//! that it opens over.
//!
//! Where the line doesn't fit, the path is cut first, then the notice, and the stack drops its bottom modes last, as
//! the priorities of the fields' kinds decide.

use std::fmt::Write as _;

use model::{HunkId, Side};
use outline::{EntryKey, Key, Level, Node, Part};
use ratatui::{Frame, layout::Rect, style::Style};

use crate::{
    app::App,
    view::{
        CHANGE_ID_LEN,
        fields::{self, Field, Kind, PATH_SEPARATOR, Row},
        folder_name, short, text, theme,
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

/// The spans of the path from the commit to the focus, with the focus's level inverted.
fn path(app: &App) -> Vec<(String, Style)> {
    let focus = app.head_part();
    let mut path = Vec::new();
    // A folder shows after its commit, in place of its first entry.
    let (path_end, folder) = match focus {
        Part::Node(node) => (node, None),
        Part::Folder(folder) => (folder.first().parent().unwrap_or(folder.first()), Some(folder)),
    };
    // The root holds the commits, and is never selected.
    for node in path_end.path().skip(1) {
        if !path.is_empty() {
            path.push((PATH_SEPARATOR.to_owned(), theme::DIM));
        }
        let style = if folder.is_none() && node.level() == focus.level() {
            theme::INVERTED
        } else {
            Style::new()
        };
        match node.key() {
            Key::Commit(change) => {
                let prefix = app
                    .stack_commit(change)
                    .map_or(0, |commit| commit.details.change_id_prefix_len);
                path.extend(
                    fields::change_id(change.as_ref(), prefix, theme::CHANGE_PREFIX)
                        .into_iter()
                        .map(|(text, id_style)| (text, style.patch(id_style))),
                );
            }
            _ => path.push((node_label(node), style)),
        }
    }
    if let Some(folder) = folder {
        path.push((PATH_SEPARATOR.to_owned(), theme::DIM));
        path.push((folder_name(folder.key()), theme::INVERTED));
    }

    path
}

/// How the statusline names `node`.
fn node_label(node: Node<'_, HunkId>) -> String {
    let mut label = String::new();
    match node.key() {
        Key::Root => {}
        Key::Commit(change) => label.push_str(short(change.as_ref(), CHANGE_ID_LEN)),
        Key::Entry(EntryKey::Description(_)) => label.push_str("description"),
        Key::Entry(EntryKey::File(path)) => label.push_str(path.as_ref()),
        Key::Hunk(_) => {
            let count = node.parent().map_or(0, |file| file.children().len());
            let _ = write!(label, "hunk {}/{count}", node.index_in_parent() + 1);
        }
        Key::Line(line) => {
            if node
                .ancestor(Level::Entry)
                .is_some_and(|entry| matches!(entry.key(), Key::Entry(EntryKey::Description(_))))
            {
                // A description's line is numbered within the description.
                label.push_str("line ");
            }
            if line.side == Side::Old {
                label.push('-');
            }
            let _ = write!(label, "{}", line.number);
        }
        Key::Token(index) => {
            let _ = write!(label, "token {}", index + 1);
        }
    }

    label
}
