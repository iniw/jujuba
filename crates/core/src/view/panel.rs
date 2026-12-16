//! The floating panels: the search prompt, the comment editor, the menus and the pickers, which open over the
//! panes. Each is a box like a pane's, with the focus border while it has the focus and a header in its top border,
//! which fits its width as a pane's header does, and a body: a line or lines that the user types, a list, or text.

use std::ops::Range;

use ratatui::{
    Frame,
    layout::Rect,
    style::Style,
    text::Line,
    widgets::{Clear, Paragraph},
};
use ratatui_textarea::TextArea;
use unicode_segmentation::UnicodeSegmentation as _;
use unicode_width::UnicodeWidthStr as _;

use crate::view::{draw_pane_border, fields::Field, text, theme};

/// A panel over the panes.
pub(super) struct Panel<'a> {
    /// The fields of the header.
    pub(super) header: Vec<Field>,

    pub(super) placement: Placement,
    pub(super) body: Body<'a>,
}

impl Panel<'_> {
    /// Draws the panel on `frame`, with the focus border if `focused`.
    pub(super) fn draw(self, frame: &mut Frame, focused: bool) {
        let area = self.placement.area(frame.area());
        frame.render_widget(Clear, area);
        let body = draw_pane_border(frame, area, self.header, theme::pane_border(focused, false));

        match self.body {
            Body::Input { input, colors, ghost } => draw_input(frame, body, input, colors, ghost),
            Body::Editor(editor) => frame.render_widget(editor, body),
            Body::Picker {
                input,
                colors,
                count,
                selected,
                row,
            } => {
                draw_input(frame, Rect { height: 1, ..body }, input, colors, None);
                let list = Rect {
                    y: body.y + 1,
                    height: body.height.saturating_sub(1),
                    ..body
                };
                let buffer = frame.buffer_mut();
                // The list centres on the selected row where it doesn't fit.
                let height = usize::from(list.height);
                let offset = selected.saturating_sub(height / 2).min(count.saturating_sub(height));

                for (index, y) in (offset..count).zip(list.top()..list.bottom()) {
                    let area = Rect { y, height: 1, ..list };

                    if index == selected {
                        buffer.set_style(area, theme::SELECTED);
                    }

                    text::write_spans(
                        buffer,
                        area,
                        row(index).iter().map(|(text, style)| (text.as_str(), *style)),
                    );
                }
            }
            Body::Text(lines) => frame.render_widget(Paragraph::new(lines), body),
        }
    }
}

/// Where a panel is on the screen.
pub(super) enum Placement {
    /// As wide as the screen, with its one row of body above the statusline and its bottom border over it.
    Statusline,

    /// Above the right end of the statusline, with a body of `width` columns and `height` rows.
    Corner { width: u16, height: u16 },

    /// In the middle of the screen, at most `width` columns wide and `height` rows high, borders included.
    Middle { width: u16, height: u16 },

    /// As wide as `pane`'s area, and `height` rows high, borders included, next to the screen rows `rows` of what it is
    /// about, which it never covers: below them where it fits, else above them, else on the side with more room,
    /// shrunk to fit. Only where neither side has room for a line between the borders does it lie over the last rows.
    Rows { pane: Rect, rows: Range<u16>, height: u16 },
}

impl Placement {
    /// The area of a panel on a screen of `screen`, whose last row is the statusline.
    pub(super) fn area(&self, screen: Rect) -> Rect {
        let statusline = screen.bottom().saturating_sub(1);

        match *self {
            Self::Statusline => {
                let top = statusline.saturating_sub(2);

                Rect {
                    y: top,
                    height: screen.bottom() - top,
                    ..screen
                }
            }
            Self::Corner { width, height } => {
                let (width, height) = ((width + 2).min(screen.width), (height + 2).min(statusline - screen.y));

                Rect {
                    x: screen.right() - width,
                    y: statusline - height,
                    width,
                    height,
                }
            }
            Self::Middle { width, height } => {
                let (width, height) = (width.min(screen.width), height.min(screen.height));

                Rect {
                    x: screen.x + (screen.width - width) / 2,
                    y: screen.y + (screen.height - height) / 2,
                    width,
                    height,
                }
            }
            Self::Rows { pane, ref rows, height } => {
                // The smallest panel: its borders around one line.
                const SMALLEST: u16 = 3;
                let (above, below) = (rows.start - screen.y, statusline.saturating_sub(rows.end));
                let (y, height) = if below >= height {
                    (rows.end, height)
                } else if above >= height {
                    (rows.start - height, height)
                } else if below.max(above) >= SMALLEST {
                    if below >= above {
                        (rows.end, below)
                    } else {
                        (rows.start - above, above)
                    }
                } else {
                    let height = height.min(statusline - screen.y);

                    (statusline - height, height)
                };
                Rect { y, height, ..pane }
            }
        }
    }
}

/// What a panel shows inside its border.
pub(super) enum Body<'a> {
    /// One line that the user types, with the foreground colours of `colors` over its text, and dim `ghost` text after
    /// it, which the user can accept, where the line fits.
    Input {
        input: &'a TextArea<'static>,
        colors: &'a [(String, Style)],
        ghost: Option<&'a str>,
    },

    /// Lines that the user types.
    Editor(&'a TextArea<'static>),

    /// A line that the user types, above `count` rows that `row` builds. The row at `selected` is selected and in
    /// view.
    Picker {
        input: &'a TextArea<'static>,
        colors: &'a [(String, Style)],
        count: usize,
        selected: usize,
        row: Box<dyn Fn(usize) -> Vec<(String, Style)> + 'a>,
    },

    Text(Vec<Line<'a>>),
}

/// Draws `input`, a line that the user types, in `area`. While the line fits, so that the text area doesn't scroll it,
/// it also draws the foreground colours of `colors` over the text and the dim `ghost` text after the cursor.
fn draw_input(
    frame: &mut Frame,
    area: Rect,
    input: &TextArea<'static>,
    colors: &[(String, Style)],
    ghost: Option<&str>,
) {
    frame.render_widget(input, area);
    let [line] = input.lines() else {
        return;
    };
    if line.width() >= usize::from(area.width) {
        return;
    }

    let buffer = frame.buffer_mut();

    if let Some(ghost) = ghost {
        // The cursor covers the ghost's first character.
        let column = area.x + u16::try_from(line.width()).unwrap_or(u16::MAX);
        let mut graphemes = ghost.graphemes(true);

        if let Some(first) = graphemes.next() {
            buffer[(column, area.y)].set_symbol(first);
        }

        text::write(buffer, text::from_column(area, column + 1), graphemes.as_str(), |_| {
            theme::DIM
        });
    }

    let mut x = area.x;
    for (text, style) in colors {
        for grapheme in text.graphemes(true) {
            if let Some(color) = style.fg {
                buffer[(x, area.y)].set_fg(color);
            }

            x += u16::try_from(grapheme.width()).unwrap_or(u16::MAX);
        }
    }
}
