//! Draws the comments: their lines in the panes, and the comment editor.

use std::borrow::Cow;

use ratatui::{Frame, buffer::Buffer, layout::Rect};
use unicode_width::UnicodeWidthStr as _;

use crate::{
    app::{App, CommentEditor, Panes, open_inline_line},
    view::{
        fields::{Field, Kind},
        panel::{Body, Panel, Placement},
        panes::PaneComment,
        text, theme,
    },
    wrap::{OUTDATED_COMMENT_PREFIX, is_plain_ascii, outdated_comment_for_wrap, wrap_line},
};

/// Draws `comment`, a line of a comment's text, in `viewport`, a line of a pane, after `indent`. The bar before the
/// text is brighter on the comment that the next `cd` deletes.
pub fn draw_line(
    buffer: &mut Buffer,
    viewport: text::Viewport,
    comment: &PaneComment<'_>,
    indent: &str,
    bound: Option<&mut text::ScrollBound>,
) {
    if comment.is_selected {
        buffer.set_style(viewport.area, theme::SELECTED);
    }

    let bar = |style| match comment.is_next_deleted {
        true => theme::NEXT_DELETED_COMMENT,
        false => style,
    };

    let is_outdated = comment.line == 0 && comment.is_outdated;
    // A yanked comment folds to its first line, dimmed, and says when the lines under it changed, a hint that the agent
    // addressed it.
    if comment.comment.yanked || comment.is_reference {
        let mut lines = comment.comment.body.as_ref().lines();
        let first = lines.next().unwrap_or_default();
        let more = if lines.next().is_some() { " …" } else { "" };
        let changed = if is_outdated { "outdated · " } else { "" };
        let state = if comment.comment.yanked { "Yanked · " } else { "" };
        text::write_scrolled_spans(
            buffer,
            viewport.area,
            viewport.column,
            bound,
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

    let text = open_inline_line(comment.comment.body.as_ref(), comment.line).unwrap_or("…");

    text::write_scrolled_spans(
        buffer,
        viewport.area,
        viewport.column,
        bound,
        [
            (indent, theme::COMMENT),
            ("┃ ", bar(theme::COMMENT)),
            (if is_outdated { OUTDATED_COMMENT_PREFIX } else { "" }, theme::DIM),
            (text, theme::COMMENT),
        ],
    );
}

/// Draws `comment` wrapped within `area`, skipping `skip` leading visual sub-rows, and returns how many screen rows
/// were drawn. Folded (yanked or reference) comments and the overflow ellipsis line always occupy one visual row.
pub fn draw_wrapped_line(buffer: &mut Buffer, area: Rect, skip: u16, comment: &PaneComment<'_>, indent: &str) -> u16 {
    if area.height == 0 {
        return 0;
    }

    let is_outdated = comment.line == 0 && comment.is_outdated;
    let prefix_width = indent.width() + "┃ ".width();
    let text_width = usize::from(area.width).saturating_sub(prefix_width);

    let open_text = (!comment.comment.yanked && !comment.is_reference)
        .then(|| open_inline_line(comment.comment.body.as_ref(), comment.line))
        .flatten();

    // Folded/overflow comments and plain-ASCII lines that fit on one row share the zero-allocation single-row path.
    let wrapped_text: Option<Cow<'_, str>> = open_text.and_then(|text| {
        if is_outdated {
            outdated_comment_for_wrap(text, text_width).map(Cow::Owned)
        } else if text.len() <= text_width && is_plain_ascii(text) {
            None
        } else {
            Some(Cow::Borrowed(text))
        }
    });

    let Some(full_text) = wrapped_text else {
        if skip > 0 {
            return 0;
        }

        draw_line(
            buffer,
            text::Viewport {
                area: Rect { height: 1, ..area },
                column: 0,
            },
            comment,
            indent,
            None,
        );

        return 1;
    };

    let bar = match comment.is_next_deleted {
        true => theme::NEXT_DELETED_COMMENT,
        false => theme::COMMENT,
    };
    let outdated_len = if is_outdated { OUTDATED_COMMENT_PREFIX.len() } else { 0 };
    let mut drawn = 0u16;

    for slice in wrap_line(&full_text, text_width)
        .skip(usize::from(skip))
        .take(usize::from(area.height))
    {
        let row = Rect {
            y: area.y + drawn,
            height: 1,
            ..area
        };

        if comment.is_selected {
            buffer.set_style(row, theme::SELECTED);
        }

        let x = text::write_spans(buffer, row, [(indent, theme::COMMENT), ("┃ ", bar)]);
        let text_area = text::from_column(row, x);
        text::write_wrapped(
            buffer,
            text_area,
            &full_text[slice.bytes.clone()],
            slice.truncated,
            |byte| {
                if slice.bytes.start + byte < outdated_len {
                    theme::DIM
                } else {
                    theme::COMMENT
                }
            },
        );
        drawn += 1;
    }

    drawn
}

/// Draws the comment editor: a panel next to the selected rows of the focused pane, which are what the comment is on.
/// Its header says what the comment is on, shows `i/n` when editing several comments in a batch, shows `yanked` for a
/// yanked comment (because saving opens it again), and ends with the editor's keys.
pub fn draw_editor(app: &App, editor: &CommentEditor, panes: &Panes, frame: &mut Frame) {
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
