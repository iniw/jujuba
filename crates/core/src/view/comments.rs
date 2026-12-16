//! Draws the comments: their lines in the panes, and the comment editor.

use ratatui::{Frame, buffer::Buffer};

use crate::{
    app::{App, CommentEditor, MAX_INLINE_LINES, Panes},
    view::{
        fields::{Field, Kind},
        panel::{Body, Panel, Placement},
        panes::PaneComment,
        text, theme,
    },
};

/// Draws `comment`, a line of a comment's text, in `viewport`, a line of a pane, after `indent`. The bar before the
/// text is brighter on the comment that the next `cd` deletes.
pub(super) fn draw_line(
    buffer: &mut Buffer,
    viewport: text::Viewport,
    comment: &PaneComment<'_>,
    indent: &str,
    bound: &mut text::ScrollBound,
) {
    if comment.is_selected {
        buffer.set_style(viewport.area, theme::SELECTED);
    }

    let bar = |style| match comment.is_next_deleted {
        true => theme::NEXT_DELETED_COMMENT,
        false => style,
    };

    let mut lines = comment.comment.body.as_ref().lines();
    let is_outdated = comment.line == 0 && comment.is_outdated;
    // A yanked comment folds to its first line, dimmed, and says when the lines under it changed, a hint that the agent
    // addressed it.
    if comment.comment.yanked || comment.is_reference {
        let first = lines.next().unwrap_or_default();
        let more = if lines.next().is_some() { " …" } else { "" };
        let changed = if is_outdated { "outdated · " } else { "" };
        let state = if comment.comment.yanked { "Yanked · " } else { "" };
        text::write_scrolled_spans(
            buffer,
            viewport.area,
            viewport.column,
            Some(bound),
            [
                (indent, theme::DIM),
                ("┃ ", bar(theme::DIM)),
                (state, theme::DIM),
                (changed, theme::PARTIAL),
                (first, theme::DIM),
                (more, theme::DIM),
            ],
        );
        return;
    }

    let text = match lines.nth(comment.line as usize) {
        Some(_) if comment.line as usize == MAX_INLINE_LINES - 1 && lines.next().is_some() => "…",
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
            (if is_outdated { "Outdated · " } else { "" }, theme::DIM),
            (text, theme::COMMENT),
        ],
    );
}

/// Draws the comment editor: a panel next to the selected rows of the focused pane, which are what the comment is on.
/// Its header says what the comment is on, shows `i/n` when editing several comments in a batch, shows `yanked` for a
/// yanked comment (because saving opens it again), and ends with the editor's keys.
pub(super) fn draw_editor(app: &App, editor: &CommentEditor, panes: &Panes, frame: &mut Frame) {
    let pane = app.focus_pane();
    let body = panes.body(pane);
    let row = |line: u32| body.y + u16::try_from(line).expect("a line of a pane's body fits in a row");
    let rows = app
        .selected_lines(pane, u32::from(body.height))
        .map_or(body.y..body.bottom(), |lines| row(lines.start)..row(lines.end));
    let mut header = vec![Field::name("Comment"), Field::text(Kind::Subject, editor.place.clone())];

    if let Some((index, total)) = editor.batch_progress() {
        header.push(Field::text(Kind::Count, format!("{index}/{total}")));
    }

    let outdated = editor.outdated_count(app);
    if outdated > 0 {
        let label = match outdated {
            1 => "Outdated".to_owned(),
            count => format!("{count} outdated"),
        };
        header.push(Field::text(Kind::State, label));
    }

    if editor.reopens() {
        header.push(Field::text(Kind::State, "yanked"));
    }

    header.extend(super::hints(app, jujuba_keymap::Input::CommentEditor));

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
        super::is_focused(app, jujuba_keymap::Overlay::Input(jujuba_keymap::Input::CommentEditor)),
    );
}
