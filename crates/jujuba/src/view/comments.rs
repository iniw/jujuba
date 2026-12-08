//! Draws the comments: their lines in the panes, and the comment editor.

use ratatui::{Frame, buffer::Buffer};
use review::CommentId;

use crate::{
    app::{App, CommentEditor, MAX_INLINE_LINES},
    view::{
        Panes,
        fields::{Field, Kind},
        panel::{Body, Panel, Placement},
        text, theme,
    },
};

/// Draws the line `line` of the comment `id` in `viewport`, a line of a pane, after `indent`. The bar before the text
/// is brighter on the comment that the next `cd` deletes.
pub(super) fn draw_line(
    app: &App,
    buffer: &mut Buffer,
    viewport: text::Viewport,
    id: CommentId,
    line: u32,
    indent: &str,
    bound: &mut text::ScrollBound,
) {
    let Some(comment) = app.comments().get(id) else {
        return;
    };
    let selected = app.list().is_some_and(|list| list.selected_comments().contains(&id));
    if selected {
        buffer.set_style(viewport.area, theme::SELECTED);
    }
    let bar = |style| match app.next_deleted() == Some(id) {
        true => theme::NEXT_DELETED_COMMENT,
        false => style,
    };

    let mut lines = comment.body.as_ref().lines();
    let outdated = line == 0 && app.comments().place(id).is_some_and(|place| place.outdated);
    // A sent comment folds to its first line, dimmed, and says when the lines under it changed, a hint that the agent
    // addressed it.
    if comment.sent {
        let first = lines.next().unwrap_or_default();
        let more = if lines.next().is_some() { " …" } else { "" };
        let changed = if outdated { "lines changed · " } else { "" };
        text::write_scrolled_spans(
            buffer,
            viewport.area,
            viewport.column,
            Some(bound),
            [
                (indent, theme::DIM),
                ("┃ ", bar(theme::DIM)),
                ("Sent · ", theme::DIM),
                (changed, theme::PARTIAL),
                (first, theme::DIM),
                (more, theme::DIM),
            ],
        );
        return;
    }
    let text = match lines.nth(line as usize) {
        Some(_) if line as usize == MAX_INLINE_LINES - 1 && lines.next().is_some() => "…",
        Some(text) => text,
        None => "",
    };

    text::write_scrolled_spans(
        buffer,
        viewport.area,
        viewport.column,
        Some(bound),
        [
            (indent, theme::COMMENT),
            ("┃ ", bar(theme::COMMENT)),
            (if outdated { "Lines changed · " } else { "" }, theme::DIM),
            (text, theme::COMMENT),
        ],
    );
}

/// Draws the comment editor: a panel next to the selected rows of the focused pane, which are what the comment is on.
/// Its header says what the comment is on, shows `sent` for a sent comment, because saving the comment opens it again,
/// and ends with the editor's keys.
pub(super) fn draw_editor(app: &App, editor: &CommentEditor, panes: &Panes, frame: &mut Frame) {
    let pane = app.focus_pane();
    let body = panes.body(pane);
    let row = |line: u32| body.y + u16::try_from(line).expect("a line of a pane's body fits in a row");
    let rows = app
        .selected_lines(pane, u32::from(body.height))
        .map_or(body.y..body.bottom(), |lines| row(lines.start)..row(lines.end));
    let mut header = vec![Field::name("Comment"), Field::text(Kind::Subject, editor.place.clone())];
    if editor.reopens() {
        header.push(Field::text(Kind::State, "sent"));
    }
    header.extend(super::hints(app, keymap::Table::CommentEditor));

    Panel {
        header,
        placement: Placement::Rows {
            pane: panes.area(pane),
            rows,
            height: 12,
        },
        body: Body::Editor(&editor.textarea),
    }
    .draw(
        frame,
        super::is_focused(app, keymap::Overlay::Input(keymap::Input::CommentEditor)),
    );
}
