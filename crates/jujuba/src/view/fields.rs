//! The rows of fields: the headers of the panes and the panels, the rows that start the entries of the diff pane, and
//! the statusline. One function lays out each of them, [`lay_out`], so that every row follows the same rules:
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

use std::{
    sync::{Arc, atomic::AtomicBool},
    time::Instant,
};

use itertools::Itertools as _;
use ratatui::style::Style;
use review::Progress;
use syntax::{Language, Tree};
use unicode_segmentation::UnicodeSegmentation as _;
use unicode_width::UnicodeWidthStr as _;

use crate::view::{CHANGE_ID_LEN, theme};

#[cfg(test)]
mod tests;

/// The spans of `row` of `fields` in `width` columns: the fields of each part in the order of their kinds, those of one
/// kind in the order of `fields`, as far as they fit, as [`fit`] decides. The parts are at least a separator apart.
pub(crate) fn lay_out(row: Row, mut fields: Vec<Field>, width: usize) -> Vec<(String, Style)> {
    // A stable sort keeps the order of the fields of one kind, such as the hints.
    fields.sort_by_key(|field| (field.kind.part(), field.kind));
    let (start, end) = row.ends();
    let (separator, separator_style) = row.separator();
    let gap = separator.width();
    let inner = width.saturating_sub(start + end);
    let widths = fit(
        fields
            .iter()
            .map(|field| (field.width(), field.kind.priority(), field.cut())),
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
        part.extend(match field.cut() {
            Some(Cut::LastParts { .. }) => cut_last_parts(field.spans, width),
            _ => cut(field.spans, width),
        });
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
pub(crate) enum Row {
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

/// A field of a row: its text in spans, and its kind.
#[derive(Clone, Debug)]
pub(crate) struct Field {
    spans: Vec<(String, Style)>,
    kind: Kind,
}

impl Field {
    pub(crate) fn new(kind: Kind, spans: Vec<(String, Style)>) -> Self {
        Self { spans, kind }
    }

    /// A field of `text` without a style.
    pub(crate) fn text(kind: Kind, text: impl Into<String>) -> Self {
        Self::new(kind, vec![(text.into(), Style::new())])
    }

    pub(crate) fn name(name: &str) -> Self {
        Self::new(Kind::Name, vec![(name.to_owned(), theme::HEADER)])
    }

    /// A stack of `modes`, one span each, from the innermost mode to the bottom of the stack, apart by a dim
    /// [`STACK_SEPARATOR`].
    pub(crate) fn stack(modes: impl IntoIterator<Item = (String, Style)>) -> Self {
        let spans = itertools::intersperse_with(modes, || (STACK_SEPARATOR.to_owned(), theme::DIM));

        Self::new(Kind::Stack, spans.collect())
    }

    /// A state of `spans`, padded to `width` columns, the width of the state's widest value.
    pub(crate) fn state(mut spans: Vec<(String, Style)>, width: usize) -> Self {
        let padding = width.saturating_sub(width_of(&spans));
        if padding > 0 {
            spans.push((" ".repeat(padding), Style::new()));
        }

        Self::new(Kind::State, spans)
    }

    /// A place of `text`, such as `2/5`, right-aligned in the width of the place of the last of `total` things.
    pub(crate) fn place(text: String, style: Style, total: usize) -> Self {
        /// The fewest columns of a place, such as `3/12`, so that the places of most totals take the same width.
        const MIN_PLACE: usize = 4;

        let width = (2 * total.to_string().len() + 1).max(MIN_PLACE);
        let padding = width.saturating_sub(text.width());

        Self::new(Kind::Place, vec![(" ".repeat(padding), Style::new()), (text, style)])
    }

    /// The progress of a review, green when it is complete and yellow while it is partial.
    pub(crate) fn progress(progress: Progress) -> Self {
        Self::progress_of(progress, progress)
    }

    /// The progress of a part of `whole`, padded to the width of `whole`'s total, so that the progress of every part of
    /// a commit, such as its files and folders, has the same width.
    pub(crate) fn progress_of(progress: Progress, whole: Progress) -> Self {
        Self::place(
            progress.to_string(),
            theme::progress(progress, Style::new()),
            whole.total(),
        )
    }

    /// The lines that a diff adds and removes, as [`line_counts`] shows them.
    pub(crate) fn lines(counts: (u32, u32)) -> Self {
        Self::new(Kind::Lines, line_counts(counts))
    }

    /// `count` things, such as `1 file` or `8 files`.
    pub(crate) fn count(count: usize, noun: &str) -> Self {
        Self::text(Kind::Count, crate::view::plural(count, noun))
    }

    /// How long ago `then` was at `now`.
    pub(crate) fn age(then: jiff::Timestamp, now: jiff::Timestamp) -> Self {
        Self::text(Kind::Age, age_text(then, now))
    }

    fn width(&self) -> usize {
        width_of(&self.spans)
    }

    /// How the field is cut to fit before it drops, if it is.
    fn cut(&self) -> Option<Cut> {
        match self.kind {
            Kind::Subject | Kind::Note | Kind::Notice => Some(Cut::End),
            Kind::Stack => {
                let innermost = self.spans.first().map_or(0, |(text, _)| text.width());
                let least = innermost + STACK_SEPARATOR.width() + CUT.width();

                Some(Cut::LastParts {
                    least: least.min(self.width()),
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
pub(crate) enum Kind {
    /// The name of a pane or a panel.
    Name,

    /// A state, such as the search prompt's kind or a comment's `sent`. [`Field::state`] pads a state to the width of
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
enum Cut {
    /// The field keeps its start, and the marker replaces its end, as for a path.
    End,

    /// The field keeps its first parts, and the marker replaces its last parts, as for a stack of modes. It is never
    /// narrower than `least` columns, its first part before the marker.
    LastParts { least: usize },
}

/// A cell of a table, such as a row of the list panel, which drops with its column, as [`Columns`] decides.
#[derive(Clone, Debug)]
pub(crate) struct Cell {
    pub(crate) spans: Vec<(String, Style)>,

    /// Whether the cell's column is cut to fit before it drops.
    cuts: bool,
}

impl Cell {
    pub(crate) fn new(spans: Vec<(String, Style)>) -> Self {
        Self { spans, cuts: false }
    }

    /// The cell, whose column is cut to fit before it drops.
    pub(crate) fn cutting(mut self) -> Self {
        self.cuts = true;
        self
    }

    /// The spans of the cell in `width` columns, cut with the marker if it is wider.
    pub(crate) fn fit(self, width: usize) -> Vec<(String, Style)> {
        cut(self.spans, width)
    }
}

/// The columns of a table: each as wide as its widest cell, and whether the first row's cell cuts. A table that doesn't
/// fit drops its columns from the right, and cuts a column whose cells cut before it drops.
#[derive(Default)]
pub(crate) struct Columns(Vec<(usize, bool)>);

impl Columns {
    /// The width of each column before any are cut or dropped.
    pub(crate) fn natural_widths(&self) -> impl Iterator<Item = usize> + '_ {
        self.0.iter().map(|&(width, _)| width)
    }

    /// The columns of the table of `rows`.
    pub(crate) fn of(rows: impl IntoIterator<Item = Vec<Cell>>) -> Self {
        let mut columns: Vec<(usize, bool)> = Vec::new();
        for row in rows {
            if columns.is_empty() {
                columns = row.into_iter().map(|cell| (width_of(&cell.spans), cell.cuts)).collect();
                continue;
            }
            for ((widest, _), cell) in columns.iter_mut().zip(row) {
                *widest = (*widest).max(width_of(&cell.spans));
            }
        }

        Self(columns)
    }

    /// The columns of the tables of `tables`, whose rows the table of all their rows has: each as wide as the widest of
    /// those columns, and cut if the first table's is.
    pub(crate) fn widest<'a>(tables: impl IntoIterator<Item = &'a Self>) -> Self {
        let mut columns: Vec<(usize, bool)> = Vec::new();
        for table in tables {
            if columns.is_empty() {
                columns.clone_from(&table.0);
                continue;
            }
            for ((widest, _), (width, _)) in columns.iter_mut().zip(&table.0) {
                *widest = (*widest).max(*width);
            }
        }

        Self(columns)
    }

    /// The widths of the columns in `width` columns, apart by two spaces, as [`fit`] decides with each column less
    /// important than the one on its left. A column that drops has no width.
    pub(crate) fn widths(&self, width: usize) -> Vec<Option<usize>> {
        let priority = |index: usize| u8::try_from(self.0.len() - index).unwrap_or(u8::MAX);

        fit(
            (0..)
                .zip(&self.0)
                .map(|(index, &(widest, cuts))| (widest, priority(index), cuts.then_some(Cut::End))),
            2,
            width,
        )
    }
}

/// The spans of the lines that a diff adds and removes, three digits each, such as `+ 12 −  3`.
pub(crate) fn line_counts((added, removed): (u32, u32)) -> Vec<(String, Style)> {
    vec![
        (format!("+{added:>3}"), theme::ADDED),
        (" ".to_owned(), Style::new()),
        (format!("−{removed:>3}"), theme::REMOVED),
    ]
}

/// The spans of the first [`CHANGE_ID_LEN`] characters of a change ID, or of its shortest unique prefix, the first
/// `prefix` characters, where that is longer, with the prefix in `prefix_style`, as `jj log` shows it.
pub(crate) fn change_id(change: &str, prefix: usize, prefix_style: Style) -> Vec<(String, Style)> {
    let shown = &change[..change.len().min(CHANGE_ID_LEN.max(prefix))];
    let prefix = prefix.min(shown.len());

    vec![
        (shown[..prefix].to_owned(), prefix_style),
        (shown[prefix..].to_owned(), theme::CHANGE_REST),
    ]
}

/// How long ago `then` was at `now`, as a person says it, such as `5 minutes ago` or `3 months ago`.
pub(crate) fn age_text(then: jiff::Timestamp, now: jiff::Timestamp) -> String {
    match age_in_units(then, now) {
        None => "just now".to_owned(),
        Some((count, unit)) => format!(
            "{} ago",
            crate::view::plural(usize::try_from(count).unwrap_or(usize::MAX), unit)
        ),
    }
}

/// How long ago `then` was at `now`, in whole units of the largest unit that fits, such as `(5, "minute")`, or `None`
/// within the first minute. The [`age_text`] changes exactly when it changes.
pub(crate) fn age_in_units(then: jiff::Timestamp, now: jiff::Timestamp) -> Option<(i64, &'static str)> {
    const MINUTE: i64 = 60;
    const HOUR: i64 = 60 * MINUTE;
    const DAY: i64 = 24 * HOUR;
    const MONTH: i64 = 30 * DAY;
    const YEAR: i64 = 365 * DAY;

    let seconds = now.as_second().saturating_sub(then.as_second()).max(0);
    match seconds {
        0..MINUTE => None,
        MINUTE..HOUR => Some((seconds / MINUTE, "minute")),
        HOUR..DAY => Some((seconds / HOUR, "hour")),
        DAY..MONTH => Some((seconds / DAY, "day")),
        MONTH..YEAR => Some((seconds / MONTH, "month")),
        _ => Some((seconds / YEAR, "year")),
    }
}

/// The spans of `revset` with its syntax highlighted, as a revset of jj, with a parse that stops at `deadline`, which a
/// revset of a few words never reaches.
pub(crate) fn revset(revset: &str, deadline: Instant) -> Vec<(String, Style)> {
    let tree = Tree::parse(Language::Revset, Arc::from(revset), deadline, &AtomicBool::new(false));
    let mut spans = Vec::new();
    let mut end = 0;
    if let Ok(tree) = &tree {
        for span in tree.highlights(0..revset.len()) {
            let (start, stop) = (span.range.start as usize, span.range.end as usize);
            if start < end || !revset.is_char_boundary(start) || !revset.is_char_boundary(stop) {
                continue;
            }
            spans.push((revset[end..start].to_owned(), Style::new()));
            spans.push((revset[start..stop].to_owned(), theme::syntax(span.kind)));
            end = stop;
        }
    }
    spans.push((revset[end..].to_owned(), Style::new()));
    spans.retain(|(text, _)| !text.is_empty());

    spans
}

/// The widths at which `fields` fit in `width` columns, `gap` columns apart, or `None` for a field that drops. Each
/// field comes with its full width, its priority and how it is cut, if it is. While the fields don't fit, the field
/// with the lowest priority drops, the rightmost of equals. But when a field that cuts has that priority or a lower
/// one, the rightmost such field is cut instead, and drops only where the room left is narrower than it can be cut to:
/// `MIN_CUT` columns and the marker for [`Cut::End`], and its least width for [`Cut::LastParts`].
///
/// One field stays, however narrow `width` is. It stays whole, and what draws the row clips its end, unless it is cut
/// by its parts, as [`Cut::LastParts`] does: then it is cut to fit, but no narrower than its least width.
fn fit(fields: impl Iterator<Item = (usize, u8, Option<Cut>)>, gap: usize, width: usize) -> Vec<Option<usize>> {
    /// The fewest columns that a field cut at its end keeps before its marker, so that it still says something.
    const MIN_CUT: usize = 4;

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
fn cut(spans: Vec<(String, Style)>, width: usize) -> Vec<(String, Style)> {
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

fn width_of(spans: &[(String, Style)]) -> usize {
    spans.iter().map(|(text, _)| text.width()).sum()
}

/// The separator between the parts of a path, such as the levels of the selection.
pub(crate) const PATH_SEPARATOR: &str = " › ";

/// The separator between the modes of a stack, which points from each mode to the mode that opened over it.
const STACK_SEPARATOR: &str = " ‹ ";

/// The marker in place of what a field or a cell cuts.
const CUT: &str = "…";
