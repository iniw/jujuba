//! Draws the statusline using [`fields::lay_out`]. Its three parts each say one thing. The start says the active
//! nested scope from the selected commits down to the focused level (including any listed evolution version, with the
//! innermost step inverted), and whether an evolution that the app shows is still loading. The middle says what just
//! happened: the notice, or else the errors that last, centred on the line. The end says which mode receives the keys:
//! a badge for each open mode, read backwards from the innermost mode to the tree at the bottom of the stack. Anchoring
//! the stack to the right edge means each mode that opens appears to the left of the mode it opens over without
//! shifting existing badges, following the stable-layout principle of [`super`].
//!
//! Where the line doesn't fit, the scope path drops outer steps from the left first so the active focus stays visible,
//! then the notice cuts, and the stack drops its bottom modes last, as the priorities of the fields' kinds decide.

use jujuba_keymap::Mode;
use ratatui::{Frame, layout::Rect, style::Style};

use crate::{
    app::{
        App, CommitsScope, CrossEntryLevel, DiffScope, EntriesScope, EntryCounts, EntryScope, EvolutionPlace,
        HunkRange, LineRange, SelectionScope, TokenRange,
        text::{line_range, plural},
    },
    view::{
        fields::{self, Field, Kind, PathSteps, Row},
        folder_name, text, theme,
    },
};

#[cfg(test)]
mod tests;

/// Draws the statusline of `app` in `area`.
pub fn draw(app: &App, frame: &mut Frame, area: Rect) {
    if app.is_loading() {
        text::write(frame.buffer_mut(), area, " Loading…", |_| theme::DIM);
        return;
    }

    let mut fields = Vec::new();
    let steps = scope_steps(&app.selection_scope());

    if !steps.is_empty() {
        fields.push(Field::path(steps));
    }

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

/// The steps of the active scope chain from the selected commits down to the innermost step, with that step inverted.
fn scope_steps(scope: &SelectionScope) -> PathSteps {
    let Some(commits) = &scope.commits else {
        return PathSteps::default();
    };

    let (spans_cap, steps_cap) = if scope.diff.is_some() { (8, 5) } else { (4, 3) };
    let mut steps = PathSteps::with_capacity(spans_cap, steps_cap);
    steps.push_spans(|spans| push_commit_spans(spans, commits));

    if let Some(version) = scope.version
        && let Some(label) = version_label(version)
    {
        steps.push_text(label);
    }

    if let Some(files) = &scope.files {
        steps.push_text(entries_label(files));
    }

    if let Some(diff) = &scope.diff {
        push_diff_steps(&mut steps, scope.files.as_ref(), diff);
    }

    steps.style_last(theme::INVERTED);

    steps
}

fn push_commit_spans(spans: &mut Vec<(String, Style)>, commits: &CommitsScope) {
    match commits {
        CommitsScope::One(commit) => {
            fields::push_change_id(spans, commit.id.as_ref(), commit.prefix_len, theme::CHANGE_PREFIX);
        }
        CommitsScope::Range { oldest, newest, count } => {
            fields::push_change_id(spans, oldest.id.as_ref(), oldest.prefix_len, theme::CHANGE_PREFIX);
            spans.push(("..".to_owned(), Style::new()));
            fields::push_change_id(spans, newest.id.as_ref(), newest.prefix_len, theme::CHANGE_PREFIX);
            spans.push((format!(" ({count})"), Style::new()));
        }
    }
}

fn version_label(version: EvolutionPlace) -> Option<String> {
    match version {
        EvolutionPlace::Unlisted => None,
        EvolutionPlace::SinceReview => Some("since review".to_owned()),
        EvolutionPlace::Version {
            number,
            recorded,
            reviewed,
        } => {
            let mark = if reviewed { " ✓" } else { "" };

            Some(format!("v{number}/{recorded}{mark}"))
        }
        EvolutionPlace::Nowhere { recorded } => Some(format!("–/{recorded}")),
    }
}

fn entries_label(entries: &EntriesScope) -> String {
    match entries {
        EntriesScope::Description => "description".to_owned(),
        EntriesScope::File(path) => path.to_string(),
        EntriesScope::Folder(directory) => folder_name(directory),
        EntriesScope::Multiple(counts) => entry_counts_label(*counts),
    }
}

fn entry_counts_label(counts: EntryCounts) -> String {
    if counts.has_description {
        format!("description + {}", plural(counts.files, "file"))
    } else {
        plural(counts.files, "file")
    }
}

fn push_diff_steps(steps: &mut PathSteps, files: Option<&EntriesScope>, diff: &DiffScope) {
    match diff {
        DiffScope::Single {
            entry,
            hunks,
            lines,
            tokens,
        } => {
            if let Some(label) = diff_entry_label(files, entry) {
                steps.push_text(label);
            }

            if let Some(hunks) = hunks {
                steps.push_text(hunk_label(*hunks));
            }

            if let Some(lines) = lines {
                steps.push_text(lines_label(matches!(entry, EntryScope::Description), *lines));
            }

            if let Some(tokens) = tokens {
                steps.push_text(tokens_label(*tokens));
            }
        }
        DiffScope::CrossEntry { entries, level, count } => {
            let noun = match level {
                CrossEntryLevel::Hunk => "hunk",
                CrossEntryLevel::Line => "line",
                CrossEntryLevel::Token => "token",
            };
            let items = plural(*count, noun);
            let label = match files {
                Some(EntriesScope::Multiple(selected)) if selected == entries => items,
                _ => format!("{} · {items}", entry_counts_label(*entries)),
            };

            steps.push_text(label);
        }
    }
}

/// The entry step for a single-entry diff selection, omitted when the enclosing files scope already names that exact
/// entry, and shortened relative to an enclosing folder.
fn diff_entry_label(files: Option<&EntriesScope>, entry: &EntryScope) -> Option<String> {
    match (files, entry) {
        (Some(EntriesScope::Description), EntryScope::Description) => None,
        (Some(EntriesScope::File(selected)), EntryScope::File(path)) if selected == path => None,
        (Some(EntriesScope::Folder(directory)), EntryScope::File(path)) => {
            let relative = path
                .as_ref()
                .strip_prefix(directory.as_ref())
                .and_then(|rest| rest.strip_prefix('/'))
                .unwrap_or(path.as_ref());

            Some(relative.to_owned())
        }
        (_, EntryScope::Description) => Some("description".to_owned()),
        (_, EntryScope::File(path)) => Some(path.to_string()),
    }
}

fn hunk_label(hunks: HunkRange) -> String {
    if hunks.first == hunks.last {
        format!("hunk {}/{}", hunks.first + 1, hunks.count)
    } else {
        format!("hunks {}..{}/{}", hunks.first + 1, hunks.last + 1, hunks.count)
    }
}

fn lines_label(is_description: bool, lines: LineRange) -> String {
    let range = line_range(lines.first, lines.last);

    if !is_description {
        return range.to_string();
    }

    let noun = if lines.first == lines.last { "line " } else { "lines " };

    format!("{noun}{range}")
}

fn tokens_label(tokens: TokenRange) -> String {
    match tokens {
        TokenRange::WithinLine { first, last } if first == last => format!("token {}", first + 1),
        TokenRange::WithinLine { first, last } => format!("tokens {}..{}", first + 1, last + 1),
        TokenRange::AcrossLines { count } => plural(count, "token"),
    }
}
