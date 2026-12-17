//! The rows of fields: the headers of the panes and the panels, the rows that start the entries of the diff pane, and
//! the [`statusline`](super::statusline). One function lays out each of them, [`lay_out`], enforcing the stable-layout
//! principle of [`super`] so that every row follows the same rules and elements do not jump as the user moves around:
//!
//! - A row has up to three parts, each for one kind of thing: what the row is about at its start, a notice in its
//!   middle, and the keys at its end, such as a stack of modes or the hints of a text input. The notice is centred on
//!   the row, so that it doesn't move with the width of the other parts, except where it would cover them.
//! - The fields of a part come in the order of their [`Kind`]s, from those whose width changes least to those whose
//!   width changes most, so that a field whose width changes, such as a path, moves none of the fields before it.
//! - A field whose width usually stays within a width known in advance, such as the lines that a diff adds and removes,
//!   is padded to it, and only grows past it.
//! - A row that doesn't fit drops its least important fields first, then cuts its subject, such as a path or a revset,
//!   then its notice, and a stack of modes drops its bottom modes last.

use itertools::Itertools as _;
use jujuba_review::Progress;
use ratatui::style::Style;
use unicode_segmentation::UnicodeSegmentation as _;
use unicode_width::UnicodeWidthStr as _;

use crate::{
    app::text::age_text,
    view::{CHANGE_ID_LEN, theme},
};

#[cfg(test)]
mod tests;

/// The spans of `row` of `fields` in `width` columns: the fields of each part in the order of their kinds, those of one
/// kind in the order of `fields`, as far as they fit, as [`fit`] decides. The parts are at least a separator apart.
pub fn lay_out(row: Row, mut fields: Vec<Field>, width: usize) -> Vec<(String, Style)> {
    // A stable sort keeps the order of the fields of one kind, such as the hints.
    fields.sort_by_key(|field| (field.kind.part(), field.kind));
    let (start, end) = row.ends();
    let (separator, separator_style) = row.separator();
    let gap = separator.width();
    let inner = width.saturating_sub(start + end);
    let widths = fit(
        fields.iter().map(|field| {
            let width = field.width();

            (width, field.kind.priority(), field.cut(width))
        }),
        gap,
        inner,
    );

    let mut parts: [Vec<(String, Style)>; 3] = Default::default();
    let kept = fields
        .into_iter()
        .zip(widths)
        .filter_map(|(field, width)| Some((field, width?)));

    for (field, width) in kept {
        let part = &mut parts[field.kind.part() as usize];

        if !part.is_empty() {
            part.push((separator.to_owned(), separator_style));
        }

        let is_stack = field.kind == Kind::Stack;
        match field.content {
            Content::Path(path) => append_first_parts(path, width, part),
            Content::Spans(spans) if is_stack => part.extend(cut_last_parts(spans, width)),
            Content::Spans(spans) => part.extend(cut(spans, width)),
        }
    }

    let [start_width, middle_width, end_width] = parts.each_ref().map(|part| width_of(part));

    // The fit leaves at least a gap between the parts, unless a part is alone and wider than the row. It then starts at
    // the row's start, and what draws the row clips its end.
    let end_start = inner.saturating_sub(end_width);
    let lowest = if start_width > 0 { start_width + gap } else { 0 };
    let highest = match end_width {
        0 => inner,
        _ => end_start.saturating_sub(gap),
    };

    let centred = (width.saturating_sub(middle_width) / 2).saturating_sub(start);
    let middle_start = centred.min(highest.saturating_sub(middle_width)).max(lowest);

    let mut spans = vec![(" ".repeat(start), Style::new())];
    let mut column = 0;
    for (part, at) in parts.into_iter().zip([0, middle_start, end_start]) {
        if part.is_empty() {
            continue;
        }

        if at > column {
            spans.extend(row.fill(at - column));
        }

        column = at + width_of(&part);
        spans.extend(part);
    }

    spans.push((" ".repeat(end), Style::new()));
    spans.retain(|(text, _)| !text.is_empty());

    spans
}

/// How a row lays out its fields.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Row {
    /// The header of a pane or a panel, in its top border, with a space at each end.
    Header,

    /// The row that starts an entry of the diff pane while it shows several.
    Entry,

    /// The statusline, with a space at its start. Its end is the end of the last mode's badge, whose colour pads it.
    Statusline,
}

impl Row {
    fn separator(self) -> (&'static str, Style) {
        match self {
            Self::Header | Self::Statusline => (" · ", theme::DIM),
            Self::Entry => ("  ", Style::new()),
        }
    }

    /// The columns of padding at the start and at the end of the row.
    fn ends(self) -> (usize, usize) {
        match self {
            Self::Header => (1, 1),
            Self::Entry => (0, 0),
            Self::Statusline => (1, 0),
        }
    }

    /// The spans that fill `width` columns between two parts of the row. A header continues its border between them,
    /// with a space next to each part.
    fn fill(self, width: usize) -> Vec<(String, Style)> {
        match self {
            Self::Header if width > 2 => vec![
                (" ".to_owned(), Style::new()),
                ("─".repeat(width - 2), Style::new()),
                (" ".to_owned(), Style::new()),
            ],
            _ => vec![(" ".repeat(width), Style::new())],
        }
    }
}

/// A breadcrumb path of styled steps stored in one flat span buffer rather than one `Vec` per step.
#[derive(Clone, Debug, Default)]
pub struct PathSteps {
    spans: Vec<(String, Style)>,

    /// `(exclusive_end_index_in_spans, display_width)` for each step, in order.
    steps: Vec<(usize, usize)>,

    /// Total display width of all steps plus their [`PATH_SEPARATOR`]s.
    total_width: usize,
}

impl PathSteps {
    pub fn with_capacity(spans: usize, steps: usize) -> Self {
        Self {
            spans: Vec::with_capacity(spans),
            steps: Vec::with_capacity(steps),
            total_width: 0,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.steps.is_empty()
    }

    /// Appends a single unstyled step.
    pub fn push_text(&mut self, text: impl Into<String>) {
        let text = text.into();
        let width = text.width();
        self.spans.push((text, Style::new()));
        self.record_step(width);
    }

    /// Appends a step built by pushing one or more styled spans directly into the buffer.
    pub fn push_spans(&mut self, build: impl FnOnce(&mut Vec<(String, Style)>)) {
        let start = self.spans.len();
        build(&mut self.spans);
        let width = width_of(&self.spans[start..]);
        self.record_step(width);
    }

    /// Patches `style` onto every span of the last step.
    pub fn style_last(&mut self, style: Style) {
        let Some(&(end, _)) = self.steps.last() else {
            return;
        };
        let start = self.step_start(self.steps.len() - 1);

        for (_, span_style) in &mut self.spans[start..end] {
            *span_style = style.patch(*span_style);
        }
    }

    fn record_step(&mut self, width: usize) {
        if !self.steps.is_empty() {
            self.total_width += PATH_SEPARATOR.width();
        }

        self.total_width += width;
        self.steps.push((self.spans.len(), width));
    }

    fn step_start(&self, step: usize) -> usize {
        step.checked_sub(1).map_or(0, |index| self.steps[index].0)
    }

    fn width(&self) -> usize {
        self.total_width
    }

    fn last_step_width(&self) -> usize {
        self.steps.last().map_or(0, |&(_, width)| width)
    }
}

/// A field of a row: its text in spans, and its kind.
#[derive(Clone, Debug)]
pub struct Field {
    content: Content,
    kind: Kind,
}

/// The text of a [`Field`].
#[derive(Clone, Debug)]
enum Content {
    Spans(Vec<(String, Style)>),

    /// Path steps joined by [`PATH_SEPARATOR`], cut from the left by whole steps so the focused last step stays
    /// visible.
    Path(PathSteps),
}

impl Field {
    pub fn new(kind: Kind, spans: Vec<(String, Style)>) -> Self {
        Self {
            content: Content::Spans(spans),
            kind,
        }
    }

    /// A breadcrumb path of `steps`, joined by a dim [`PATH_SEPARATOR`], which drops outer steps from the left where
    /// it doesn't fit so that the last step stays visible.
    pub fn path(steps: PathSteps) -> Self {
        Self {
            content: Content::Path(steps),
            kind: Kind::Subject,
        }
    }

    /// A field of `text` without a style.
    pub fn text(kind: Kind, text: impl Into<String>) -> Self {
        Self::new(kind, vec![(text.into(), Style::new())])
    }

    pub fn name(name: &str) -> Self {
        Self::new(Kind::Name, vec![(name.to_owned(), theme::HEADER)])
    }

    /// A stack of `modes`, one span each, from the innermost mode to the bottom of the stack, apart by a dim
    /// [`STACK_SEPARATOR`].
    pub fn stack(modes: impl IntoIterator<Item = (String, Style)>) -> Self {
        let spans = itertools::intersperse_with(modes, || (STACK_SEPARATOR.to_owned(), theme::DIM));

        Self::new(Kind::Stack, spans.collect())
    }

    /// A state of `spans`, padded to `width` columns, the width of the state's widest value.
    pub fn state(mut spans: Vec<(String, Style)>, width: usize) -> Self {
        let padding = width.saturating_sub(width_of(&spans));

        if padding > 0 {
            spans.push((" ".repeat(padding), Style::new()));
        }

        Self::new(Kind::State, spans)
    }

    /// A place of `text`, such as `12/34`, right-aligned in the width of the place of the last of `total` things.
    pub fn place(text: String, style: Style, total: usize) -> Self {
        /// The fewest columns of a place, such as `12/34`, so that 1- and 2-digit totals take the same width.
        const MIN_PLACE: usize = 5;

        let width = (2 * total.to_string().len() + 1).max(MIN_PLACE);
        let padding = width.saturating_sub(text.width());

        Self::new(Kind::Place, vec![(" ".repeat(padding), Style::new()), (text, style)])
    }

    /// The progress of a review, green when it is complete and yellow while it is partial.
    pub fn progress(progress: Progress) -> Self {
        Self::progress_of(progress, progress)
    }

    /// The progress of a part of `whole`, padded to the width of `whole`'s total, so that the progress of every part of
    /// a commit, such as its files and folders, has the same width.
    pub fn progress_of(progress: Progress, whole: Progress) -> Self {
        Self::place(
            progress.to_string(),
            theme::progress(progress, Style::new()),
            whole.total(),
        )
    }

    /// The lines that a diff adds and removes, as [`line_counts`] shows them.
    pub fn lines(counts: (u32, u32)) -> Self {
        Self::new(Kind::Lines, line_counts(counts))
    }

    /// `count` things, such as `1 file` or `8 files`.
    pub fn count(count: usize, noun: &str) -> Self {
        Self::text(Kind::Count, crate::view::plural(count, noun))
    }

    /// How long ago `then` was at `now`.
    pub fn age(then: jiff::Timestamp, now: jiff::Timestamp) -> Self {
        Self::text(Kind::Age, age_text(then, now))
    }

    fn width(&self) -> usize {
        match &self.content {
            Content::Spans(spans) => width_of(spans),
            Content::Path(path) => path.width(),
        }
    }

    /// How the field is cut to fit before it drops, if it is.
    fn cut(&self, full_width: usize) -> Option<Cut> {
        match (&self.content, self.kind) {
            (Content::Path(path), _) => {
                let min_step = MIN_CUT + CUT.width();
                let least = if path.steps.len() > 1 {
                    let prefix = CUT.width() + PATH_SEPARATOR.width();

                    (prefix + path.last_step_width().min(min_step)).min(full_width)
                } else {
                    full_width.min(min_step)
                };

                Some(Cut::FirstParts { least })
            }
            (Content::Spans(_), Kind::Subject | Kind::Note | Kind::Notice) => Some(Cut::End),
            (Content::Spans(spans), Kind::Stack) => {
                let innermost = spans.first().map_or(0, |(text, _)| text.width());
                let least = innermost + STACK_SEPARATOR.width() + CUT.width();

                Some(Cut::LastParts {
                    least: least.min(full_width),
                })
            }
            _ => None,
        }
    }
}

/// What a field holds, which decides where its row puts it and how long it stays where the row doesn't fit. Within a
/// part of a row, the fields come in the order of the kinds below, so a kind whose width changes more often comes
/// later.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    /// The name of a pane or a panel.
    Name,

    /// A state, such as the search prompt's kind or a comment's `yanked`. [`Field::state`] pads a state to the width of
    /// its widest value.
    State,

    /// A stack of modes, such as the statusline's, which [`Field::stack`] makes, at the end of its row. Where it
    /// doesn't fit, it drops its bottom modes and keeps the innermost mode, because the innermost mode receives the
    /// keys.
    Stack,

    /// A place among others, such as the progress `3/12` or a list's `2/5`, right-aligned in the width of its total.
    Place,

    /// The lines that a diff adds and removes, three digits each.
    Lines,

    /// A number of things, such as `8 files`.
    Count,

    /// How long ago something happened, such as `2 hours ago`.
    Age,

    /// A key of a text input with its label, such as `esc Close`, at the end of its row.
    Hint,

    /// What the row is about, such as a path, a revset or a query, which is cut to fit before it drops.
    Subject,

    /// A note that comes and goes, such as why a file has no syntax, which is cut to fit before it drops.
    Note,

    /// A notice or an error of the statusline, in the middle of its row, which is cut to fit before it drops.
    Notice,
}

impl Kind {
    /// The part of the row that holds a field of this kind.
    fn part(self) -> Part {
        match self {
            Self::Notice => Part::Middle,
            Self::Stack | Self::Hint => Part::End,
            _ => Part::Start,
        }
    }

    /// Of two fields, the one whose kind has the lower priority drops first.
    fn priority(self) -> u8 {
        match self {
            Self::Name => u8::MAX,
            // A count says what the row is about, such as how many commits the files pane lists, where a place repeats
            // what the rows below it show, such as their progress.
            Self::Count => 90,
            Self::Place => 80,
            Self::State | Self::Stack => 75,
            // A notice says what just happened, which nothing else shows, so it stays longer than the path, which the
            // panes show too. The innermost mode stays longer still, because it receives the keys.
            Self::Notice => 72,
            Self::Subject => 70,
            Self::Lines => 50,
            Self::Age => 40,
            Self::Note => 30,
            // The hints are the same each time a text input opens, where what the input is about and its errors change.
            Self::Hint => 20,
        }
    }
}

/// A part of a row, in the order of the row.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Part {
    Start,
    Middle,
    End,
}

/// How a field is cut to fit before it drops.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cut {
    /// The field keeps its start, and the marker replaces its end, as for a file path.
    End,

    /// The field drops outer steps from the left into `… › <kept>` before cutting the start of its last step, as for a
    /// scope breadcrumb. It drops when another field remains and room is narrower than `least` columns.
    FirstParts { least: usize },

    /// The field keeps its first parts, and the marker replaces its last parts, as for a stack of modes. It is never
    /// narrower than `least` columns, its first part before the marker.
    LastParts { least: usize },
}

/// The spans of the lines that a diff adds and removes, three digits each, such as `+ 12 −  3`.
pub fn line_counts((added, removed): (u32, u32)) -> Vec<(String, Style)> {
    vec![
        (format!("+{added:>3}"), theme::ADDED),
        (" ".to_owned(), Style::new()),
        (format!("−{removed:>3}"), theme::REMOVED),
    ]
}

/// The spans of the first [`CHANGE_ID_LEN`] characters of a change ID, or of its shortest unique prefix, the first
/// `prefix` characters, where that is longer, with the prefix in `prefix_style`, as `jj log` shows it.
pub fn change_id(change: &str, prefix: usize, prefix_style: Style) -> Vec<(String, Style)> {
    let mut spans = Vec::with_capacity(2);
    push_change_id(&mut spans, change, prefix, prefix_style);

    spans
}

/// Appends the spans of [`change_id`] directly into `out`.
pub fn push_change_id(out: &mut Vec<(String, Style)>, change: &str, prefix: usize, prefix_style: Style) {
    let shown = &change[..change.len().min(CHANGE_ID_LEN.max(prefix))];
    let prefix = prefix.min(shown.len());

    out.push((shown[..prefix].to_owned(), prefix_style));
    out.push((shown[prefix..].to_owned(), theme::CHANGE_REST));
}

/// The widths at which `fields` fit in `width` columns, `gap` columns apart, or `None` for a field that drops. Each
/// field comes with its full width, its priority and how it is cut, if it is. While the fields don't fit, the field
/// with the lowest priority drops, the rightmost of equals. But when a field that cuts has that priority or a lower
/// one, the rightmost such field is cut instead, and drops only where the room left is narrower than it can be cut to:
/// `MIN_CUT` columns and the marker for [`Cut::End`], and its `least` width for [`Cut::FirstParts`] and
/// [`Cut::LastParts`].
///
/// One field stays, however narrow `width` is. A [`Cut::End`] or uncut field stays whole and what draws the row clips
/// its end, a [`Cut::FirstParts`] field cuts from the left to the remaining width with no `least` floor, and a
/// [`Cut::LastParts`] field cuts to fit, no narrower than its `least` width.
pub fn fit(fields: impl Iterator<Item = (usize, u8, Option<Cut>)>, gap: usize, width: usize) -> Vec<Option<usize>> {
    let (mut widths, priorities, cuts): (Vec<_>, Vec<_>, Vec<_>) = fields
        .map(|(width, priority, cut)| (Some(width), priority, cut))
        .multiunzip();
    let total = |widths: &[Option<usize>]| {
        let kept = widths.iter().flatten().count();

        widths.iter().flatten().sum::<usize>() + gap * kept.saturating_sub(1)
    };

    while total(&widths) > width {
        let kept = (0..widths.len()).filter(|&index| widths[index].is_some());
        let alone = kept.clone().count() == 1;
        let lowest = kept
            .clone()
            .rev()
            .min_by_key(|&index| priorities[index])
            .expect("a field is kept");
        let cutting = kept.rev().find_map(|index| {
            cuts[index]
                .filter(|_| priorities[index] <= priorities[lowest])
                .map(|cut| (index, cut))
        });
        let Some((cutting, cut)) = cutting else {
            if alone {
                break;
            }

            widths[lowest] = None;
            continue;
        };

        let without = total(&widths) - widths[cutting].unwrap_or_default();
        let room = width.saturating_sub(without);

        match cut {
            Cut::End if !alone && room >= MIN_CUT + CUT.width() => widths[cutting] = Some(room),
            Cut::FirstParts { least } if alone || room >= least => widths[cutting] = Some(room),
            Cut::LastParts { least } if alone || room >= least => widths[cutting] = Some(room.max(least)),
            _ if alone => {}
            _ => {
                widths[cutting] = None;
                continue;
            }
        }
        break;
    }

    widths
}

/// `spans` cut to `width` columns, with the marker at their end, if they are wider.
pub fn cut(spans: Vec<(String, Style)>, width: usize) -> Vec<(String, Style)> {
    if width_of(&spans) <= width {
        return spans;
    }

    let room = width.saturating_sub(CUT.width());
    let mut used = 0;
    let mut kept = Vec::new();
    'spans: for (text, style) in spans {
        let mut taken = String::new();
        for grapheme in text.graphemes(true) {
            if used + grapheme.width() > room {
                kept.push((taken, style));
                break 'spans;
            }

            used += grapheme.width();
            taken.push_str(grapheme);
        }

        kept.push((taken, style));
    }

    let style = kept.last().map_or(Style::new(), |(_, style)| *style);
    kept.push((CUT.to_owned(), style));

    kept
}

/// The trailing graphemes of `spans` that fit in `width` columns with a marker at their start.
pub fn cut_start<'a>(
    spans: impl DoubleEndedIterator<Item = (&'a str, Style)>,
    width: usize,
) -> impl Iterator<Item = (&'a str, Style)> {
    let mut room = width.saturating_sub(CUT.width());
    let mut kept = Vec::new();

    for (text, style) in spans.rev() {
        let start = tail_start(text, &mut room);
        kept.push((&text[start..], style));

        if start > 0 {
            break;
        }
    }

    kept.push((CUT, theme::DIM));

    kept.into_iter().rev()
}

/// `spans`, of parts apart by separators, as [`Field::stack`] makes them, cut to `width` columns, with their last parts
/// dropped and the marker in their place, if they are wider. The first part stays, however narrow `width` is.
fn cut_last_parts(mut spans: Vec<(String, Style)>, width: usize) -> Vec<(String, Style)> {
    if spans.len() < 3 || width_of(&spans) <= width {
        return spans;
    }

    // The last of the spans that stay before the marker, which is a separator.
    let mut end = spans.len() - 2;
    while end > 1 && width_of(&spans[..=end]) + CUT.width() > width {
        end -= 2;
    }

    spans.truncate(end + 1);
    spans.push((CUT.to_owned(), theme::DIM));

    spans
}

/// Appends `path` into `out`, cut from the left to `width` columns when it doesn't fit: outer steps drop into
/// `… › <kept>` first, and if even `… › <last>` doesn't fit, `… › ` stays and the last step itself is cut from its
/// start so the rightmost focus stays visible.
fn append_first_parts(mut path: PathSteps, width: usize, out: &mut Vec<(String, Style)>) {
    if path.steps.is_empty() {
        return;
    }

    if path.total_width <= width {
        append_path_steps(&mut path, 0, out);
        return;
    }

    let separator_width = PATH_SEPARATOR.width();
    let prefix_width = CUT.width() + separator_width;
    let mut kept_width = path.total_width;
    let mut prev_end = 0;

    for (first_kept, &(step_end, step_width)) in (1..).zip(&path.steps[..path.steps.len() - 1]) {
        kept_width -= step_width + separator_width;
        prev_end = step_end;

        if prefix_width + kept_width <= width {
            out.push((CUT.to_owned(), theme::DIM));
            out.push((PATH_SEPARATOR.to_owned(), theme::DIM));
            append_path_steps(&mut path, first_kept, out);

            return;
        }
    }

    let cut_width = if path.steps.len() > 1 && width > prefix_width {
        out.push((CUT.to_owned(), theme::DIM));
        out.push((PATH_SEPARATOR.to_owned(), theme::DIM));
        width - prefix_width
    } else {
        width
    };

    push_cut_start(path.spans.drain(prev_end..), cut_width, out);
}

/// Appends `path`'s steps starting at `first_kept` directly into `out`, separated by a dim [`PATH_SEPARATOR`].
fn append_path_steps(path: &mut PathSteps, first_kept: usize, out: &mut Vec<(String, Style)>) {
    let mut span_start = path.step_start(first_kept);
    let kept_steps = path.steps.len() - first_kept;
    out.reserve((path.spans.len() - span_start) + kept_steps.saturating_sub(1));

    let mut drained = path.spans.drain(span_start..);

    for (offset, &(end, _)) in path.steps[first_kept..].iter().enumerate() {
        if offset > 0 {
            out.push((PATH_SEPARATOR.to_owned(), theme::DIM));
        }

        let count = end - span_start;
        out.extend(drained.by_ref().take(count));
        span_start = end;
    }
}

/// Appends the trailing graphemes of `spans` that fit in `width` columns into `out`, preceded by `…` styled like the
/// first kept span so an inverted focus stays solid across the marker.
fn push_cut_start(
    spans: impl DoubleEndedIterator<Item = (String, Style)>,
    width: usize,
    out: &mut Vec<(String, Style)>,
) {
    if width == 0 {
        return;
    }

    let mut room = width.saturating_sub(CUT.width());
    let start_len = out.len();
    let mut fallback_style = theme::DIM;

    for (mut text, style) in spans.rev() {
        fallback_style = style;
        let offset = tail_start(&text, &mut room);

        if offset < text.len() {
            if offset > 0 {
                text.drain(..offset);
            }

            out.push((text, style));
        }

        if offset > 0 {
            break;
        }
    }

    let marker_style = out[start_len..].last().map_or(fallback_style, |(_, style)| *style);
    out.push((CUT.to_owned(), marker_style));
    out[start_len..].reverse();
}

/// The byte offset of the trailing suffix of `text` that fits in `*room` columns, subtracting the kept width from
/// `*room`.
fn tail_start(text: &str, room: &mut usize) -> usize {
    let mut start = text.len();

    for (index, grapheme) in text.grapheme_indices(true).rev() {
        let width = grapheme.width();

        if width > *room {
            break;
        }

        *room -= width;
        start = index;
    }

    start
}

fn width_of(spans: &[(String, Style)]) -> usize {
    spans.iter().map(|(text, _)| text.width()).sum()
}

/// The fewest columns that a field cut at an end keeps besides its marker, so that it still says something.
const MIN_CUT: usize = 4;

/// The separator between the parts of a path, such as the levels of the selection.
pub const PATH_SEPARATOR: &str = " › ";

/// The separator between the modes of a stack, which points from each mode to the mode that opened over it.
const STACK_SEPARATOR: &str = " ‹ ";

/// The marker in place of what a field or a cell cuts.
const CUT: &str = "…";
