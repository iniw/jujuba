//! The semantic diff mode: highlights the tokens that changed between the syntax trees of two versions of a file,
//! rather than the words that changed between their lines. So reindenting a block, moving a line break, wrapping code
//! in a block or adding an argument on a new line highlights only the tokens that the change added or removed.
//!
//! The line diff still decides the hunks and their rows, and the semantic mode only decides what to highlight within
//! the removed and added rows, as the word mode does. It compares the trees only around the changed lines, in the
//! scopes and regions that the module `scope` defines: pairs of nodes whose surroundings are the same on both sides.
//!
//! It compares a region as difftastic compares files: the nodes become lists and atoms, as the module `items`
//! describes, and a search finds the cheapest path through a graph whose vertices are positions in both sides and
//! whose edges keep atoms and delimiters unchanged or mark them as novel. The novel ones are highlighted.

use std::collections::VecDeque;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use jujuba_diff::{FileDiff, Highlights, RowHighlight, RowKind};
use jujuba_model::HunkId;
use jujuba_syntax::{Language, Tree};

use crate::items::{Entry, Item, Items, entry_reader, is_space};
use crate::scope::{Changes, RegionKind, Scope};
use crate::search::Search;

mod items;
mod pins;
mod scope;
mod search;
mod words;

#[cfg(test)]
mod tests;

/// Finds what the semantic mode highlights within the rows of `diff`, given the syntax trees of its old and new
/// texts.
///
/// A hunk gets the highlights of the word mode when the semantic diff can't compare the syntax of a change in it:
/// when a tree has an error there, when the comparison needs more work than `limits` allow, or when the trees parse the
/// unchanged text around the change differently. [`SemanticHighlights::fallbacks`] lists those hunks. The whole diff
/// stops with [`Unavailable::Timeout`] at `deadline`, and with [`Unavailable::Cancelled`] soon after `cancel` is set.
///
/// # Panics
///
/// If the text of `old` isn't the old text of `diff` or the text of `new` isn't its new text. The trees must have been
/// parsed from the texts of the diff, for example with [`Tree::reparse`] and the [edits](FileDiff::edits) of the diff.
pub fn highlights(
    diff: &FileDiff,
    old: &Tree,
    new: &Tree,
    limits: Limits,
    deadline: Instant,
    cancel: &AtomicBool,
) -> Result<SemanticHighlights, Unavailable> {
    assert!(
        *old.text() == *diff.old_text() && *new.text() == *diff.new_text(),
        "the trees are parsed from the texts of the diff"
    );
    let mut budget = Budget {
        work: limits.work_per_file,
        deadline,
        cancel,
        until_check: 0,
    };
    budget.check()?;
    let indentation_is_syntax = matches!(
        old.language(),
        Language::Yaml | Language::Markdown | Language::Helm | Language::Make | Language::Python | Language::Starlark
    );
    let found = scope::find(diff, old, new, indentation_is_syntax, &mut budget)?;

    let mut differ = Differ {
        old_text: old.text(),
        new_text: new.text(),
        changes: &found.line_changes,
        search: Search::new(limits.vertices_per_region),
        items: Vec::new(),
        unchanged: Items::default(),
        indentation_is_syntax,
        changed: Changed::default(),
        fallbacks: Fallbacks::default(),
    };
    let mut scope = Scope::default();
    for index in 0..found.len() {
        found.read(index, &mut scope, &mut budget)?;
        differ.diff_scope(&scope, &mut budget)?;
    }

    for change in &found.uncovered {
        differ
            .fallbacks
            .old
            .push((change.old.clone(), FallbackReason::SyntaxError));
        differ
            .fallbacks
            .new
            .push((change.new.clone(), FallbackReason::SyntaxError));
    }

    SemanticHighlights::new(diff, differ.changed, differ.fallbacks, &mut budget)
}

/// The limits of the work that the semantic diff of a file does.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// The most vertices that the search may find in the graph of one region. A region is the part of the trees around
    /// one or more changes that the semantic diff compares in one search, so the changes of a region share the limit.
    /// The search finds about 20 vertices per microsecond, and keeps up to about 150 bytes per vertex, with the stacks
    /// of lists that the vertices entered, so the limit bounds the time and the memory of one region.
    pub vertices_per_region: u32,

    /// The most work that the semantic diff of a file may do, counted as one unit for each node that it converts, each
    /// vertex that the search visits, each byte of a comment or string whose words it splits, and each word that it
    /// compares.
    pub work_per_file: usize,
}

impl Default for Limits {
    /// Limits that keep the search of one region under about 30 ms and 80 MB, not counting the items of the region,
    /// and a file under about 250 ms, on a recent laptop.
    fn default() -> Self {
        Self {
            vertices_per_region: 1 << 19,
            work_per_file: 1 << 22,
        }
    }
}

/// What the semantic mode highlights within the rows of a diff.
#[derive(Clone, Debug)]
pub struct SemanticHighlights {
    pub highlights: Highlights,

    /// The hunks whose removed and added rows all have the highlights of the word mode, because the semantic diff
    /// couldn't compare the syntax of a change in them, in order.
    pub fallbacks: Vec<Fallback>,
}

impl SemanticHighlights {
    /// Highlights the `changed` byte ranges within the removed and added rows of `diff`, and the word mode's
    /// highlights within the hunks that have a row in a span of `fallbacks`.
    fn new(
        diff: &FileDiff,
        mut changed: Changed,
        mut fallbacks: Fallbacks,
        budget: &mut Budget,
    ) -> Result<Self, Unavailable> {
        changed.old.sort_unstable_by_key(|range| range.start);
        changed.new.sort_unstable_by_key(|range| range.start);
        fallbacks.old.sort_unstable_by_key(|(span, _)| span.start);
        fallbacks.new.sort_unstable_by_key(|(span, _)| span.start);
        let mut highlights = Highlights::whole_lines(diff);
        let mut hunk_fallbacks = Vec::new();
        // The removed rows come in the order of the old text and the added rows in the order of the new text, so the
        // ranges and spans that lie before the current row of their side don't concern later rows.
        let mut old_side = SideCursor {
            changed: &changed.old,
            fallbacks: &fallbacks.old,
        };
        let mut new_side = SideCursor {
            changed: &changed.new,
            fallbacks: &fallbacks.new,
        };
        let mut ranges = Vec::new();
        for hunk in diff.hunks() {
            let changed_rows = || hunk.rows().filter(|row| !matches!(row.kind, RowKind::Context { .. }));
            // A hunk shows the highlights of one mode, so a fallback of one of its changes gives all of its rows the
            // word mode's highlights.
            let reason = changed_rows().find_map(|row| match row.kind {
                RowKind::Removed { .. } => old_side.fallback(row.byte_range()),
                _ => new_side.fallback(row.byte_range()),
            });
            if let Some(reason) = reason {
                budget.check()?;
                highlights.set_word_highlights(&hunk);
                hunk_fallbacks.push(Fallback {
                    hunk: hunk.id(),
                    reason,
                });
                continue;
            }

            for row in changed_rows() {
                let side = match row.kind {
                    RowKind::Removed { .. } => &mut old_side,
                    _ => &mut new_side,
                };
                side.ranges_within(&row, &mut ranges);
                highlights.set(&row, RowHighlight::Ranges(&ranges));
            }
        }

        Ok(Self {
            highlights,
            fallbacks: hunk_fallbacks,
        })
    }
}

/// A hunk whose removed and added rows all have the highlights of the word mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fallback {
    pub hunk: HunkId,

    /// Why the semantic diff couldn't compare the first of the hunk's removed and added rows that it couldn't compare.
    pub reason: FallbackReason,
}

/// Why the semantic diff couldn't compare the syntax around a change.
#[derive(Clone, Copy, Debug, PartialEq, Eq, derive_more::Display)]
pub enum FallbackReason {
    /// A syntax tree has an error where the text changed, such as a delimiter that isn't closed yet while the code is
    /// being edited.
    #[display("syntax error")]
    SyntaxError,

    /// The comparison needed more work than the [`Limits`] allow.
    #[display("too complex")]
    TooComplex,

    /// The trees parse the unchanged lines around a change differently, such as code after a new `/*`, which the new
    /// tree parses as part of a comment. Either a token on an unchanged line has no token at the same place on the
    /// other side, or the search highlights a delimiter on an unchanged line, which the diff wouldn't show, and the
    /// delimiter has no copy on a changed row to highlight instead.
    #[display("unchanged lines parse differently")]
    ContextParsedDifferently,
}

/// Why the semantic diff of a whole file is unavailable.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Unavailable {
    #[error("The semantic diff didn't finish before its deadline")]
    Timeout,

    #[error("The semantic diff was cancelled")]
    Cancelled,
}

/// The comparison of the scopes of a file, with its buffers and what it found so far.
struct Differ<'a, 'tree> {
    old_text: &'tree str,
    new_text: &'tree str,

    /// The line changes, as [`scope::Scopes::line_changes`].
    changes: &'a Changes,

    search: Search,

    /// The items of both sides of each changed region of a scope, which the regions of later scopes reuse.
    items: Vec<(Items<'tree>, Items<'tree>)>,

    /// The items of an unchanged region, for [`Differ::same_tokens`].
    unchanged: Items<'tree>,

    /// Whether the language of the file nests nodes by their indentation, as YAML and Markdown do, so that a change of
    /// indentation alone can change the syntax.
    indentation_is_syntax: bool,

    changed: Changed,
    fallbacks: Fallbacks,
}

impl<'tree> Differ<'_, 'tree> {
    /// Compares the changed regions of `scope`, unless the scope has the same tokens on both sides.
    fn diff_scope(&mut self, scope: &Scope<'tree>, budget: &mut Budget) -> Result<(), Unavailable> {
        // The search needs the items of each changed region, and their tokens tell whether the scope changed at all.
        let mut converted = Vec::new();
        for (index, region) in scope.changed_regions().enumerate() {
            if self.items.len() <= index {
                self.items.push(Default::default());
            }

            let (old_items, new_items) = &mut self.items[index];
            let items = if region.kind == RegionKind::SyntaxError {
                Err(FallbackReason::SyntaxError.into())
            } else {
                old_items
                    .convert(self.old_text, &scope.old[region.old.clone()], budget)
                    .and_then(|()| new_items.convert(self.new_text, &scope.new[region.new.clone()], budget))
            };
            converted.push(Failure::split(items)?);
        }

        if self.same_tokens(scope, &converted, budget)? {
            if self.indentation_is_syntax {
                self.mark_moved_rows(scope, &converted);
            }
            return Ok(());
        }

        for (index, (region, converted)) in scope.changed_regions().zip(converted).enumerate() {
            let (old_count, new_count) = (self.changed.old.len(), self.changed.new.len());
            let diffed = match converted {
                Ok(()) => {
                    let (old_items, new_items) = &self.items[index];
                    let searched = self
                        .search
                        .diff(old_items, new_items, self.changes, budget, &mut self.changed);

                    Failure::split(searched)?
                }
                Err(reason) => Err(reason),
            };
            if let Err(reason) = diffed {
                // The region's rows get the word mode's highlights instead of what the search found so far.
                self.changed.old.truncate(old_count);
                self.changed.new.truncate(new_count);
                let span = |entries: &[Entry]| {
                    let (first, last) = (entries.first()?, entries.last()?);

                    Some(first.byte_range().start..last.byte_range().end)
                };
                let old_span = span(&scope.old[region.old.clone()]);
                let new_span = span(&scope.new[region.new.clone()]);
                self.fallbacks.old.extend(old_span.map(|span| (span, reason)));
                self.fallbacks.new.extend(new_span.map(|span| (span, reason)));
            }
        }

        Ok(())
    }

    /// Marks the first token of each changed row of the changed regions of `scope` whose tokens are the same on both
    /// sides but whose nodes nest differently, such as a YAML key that moved out of a mapping by its indentation alone.
    /// The semantic mode never highlights spaces, so the token shows where the indentation changed the syntax. Only
    /// the line changes whose rows changed in their indentation alone are marked, a removed and an added row at a time,
    /// so that the two sides keep the same unhighlighted tokens.
    fn mark_moved_rows(&mut self, scope: &Scope<'tree>, converted: &[Result<(), FallbackReason>]) {
        for (index, _) in scope
            .changed_regions()
            .enumerate()
            .filter(|&(index, _)| converted[index].is_ok())
        {
            let (old_items, new_items) = &self.items[index];
            let nesting = |item: &Item| (item.kind, item.depth);
            if old_items.tokens != new_items.tokens
                || old_items
                    .items
                    .iter()
                    .map(nesting)
                    .eq(new_items.items.iter().map(nesting))
            {
                continue;
            }

            let span = |items: &Items| {
                let first = items.items.first().map_or(0, |item| item.bytes.start as usize);

                first..items.items.last().map_or(first, |item| item.bytes.end as usize)
            };

            for change in self.changes.touching(&span(old_items), &span(new_items)) {
                let change = self.changes.get(change);
                let old_rows = self.old_text[change.old.clone()].split_inclusive('\n');
                let new_rows = self.new_text[change.new.clone()].split_inclusive('\n');
                let unindented = |row: &'tree str| row.trim_start_matches(is_space);
                if !old_rows.clone().map(unindented).eq(new_rows.clone().map(unindented)) {
                    continue;
                }

                let (mut old_start, mut new_start) = (change.old.start, change.new.start);

                for (old_row, new_row) in old_rows.zip(new_rows) {
                    let indent = |row: &str| row.len() - row.trim_start_matches(is_space).len();
                    let (old_indent, new_indent) = (indent(old_row), indent(new_row));

                    if old_indent != new_indent {
                        let old_token = old_items.token_at(old_start + old_indent);
                        let new_token = new_items.token_at(new_start + new_indent);

                        if let (Some(old_token), Some(new_token)) = (old_token, new_token) {
                            self.changed.old.push(old_items.items[old_token as usize].byte_range());
                            self.changed.new.push(new_items.items[new_token as usize].byte_range());
                        }
                    }

                    (old_start, new_start) = (old_start + old_row.len(), new_start + new_row.len());
                }
            }
        }
    }

    /// Whether the old and the new entries of `scope` have the same tokens, which is when only spaces or the nesting
    /// of nodes changed in the scope. `converted` says whether each changed region was converted into
    /// [`Differ::items`].
    ///
    /// When a line occurs twice, such as `"x": null,`, the line diff can pair the first copy in the old text with the
    /// second copy in the new text, so that the regions on both sides of the pair differ by a copy of the line,
    /// although the scope as a whole doesn't change. So the tokens of the regions are compared as one sequence. The
    /// unchanged regions between them have the same tokens on both sides, which only need converting when the changed
    /// regions before them differ in their number of tokens. After the last changed region, the two sides get the
    /// same tokens, which can't make up for such a difference.
    fn same_tokens(
        &mut self,
        scope: &Scope<'tree>,
        converted: &[Result<(), FallbackReason>],
        budget: &mut Budget,
    ) -> Result<bool, Unavailable> {
        // The tokens of each side that the other side doesn't have yet, of which at most one side has any.
        let (mut old_tokens, mut new_tokens) = (VecDeque::<u64>::new(), VecDeque::new());
        // Drops the tokens that both sides have next, and says whether the sides still agree.
        let agree = |old_tokens: &mut VecDeque<u64>, new_tokens: &mut VecDeque<u64>| {
            while let (Some(old_token), Some(new_token)) = (old_tokens.front(), new_tokens.front())
                && old_token == new_token
            {
                old_tokens.pop_front();
                new_tokens.pop_front();
            }

            old_tokens.is_empty() || new_tokens.is_empty()
        };
        let mut changed_index = 0;
        let mut entries = Vec::new();
        for region in &scope.regions {
            if changed_index == converted.len() {
                break;
            }

            let balanced = old_tokens.is_empty() && new_tokens.is_empty();

            match region.kind {
                RegionKind::Unchanged | RegionKind::Skipped { .. } if balanced => {}
                RegionKind::Unchanged => {
                    if Failure::split(
                        self.unchanged
                            .convert(self.old_text, &scope.old[region.old.clone()], budget),
                    )?
                    .is_err()
                    {
                        return Ok(false);
                    }

                    old_tokens.extend(&self.unchanged.tokens);
                    new_tokens.extend(&self.unchanged.tokens);
                }
                // The entries that the scope skipped are the same on both sides, so their tokens only matter until
                // the two sides agree again, which takes a few entries when a changed region before them differs by
                // a copy of a line.
                RegionKind::Skipped { start, end } => {
                    let Some(node) = &scope.old_node else {
                        return Ok(false);
                    };
                    let mut reader = entry_reader(node, start, self.old_text);
                    while !(old_tokens.is_empty() && new_tokens.is_empty()) {
                        budget.tick()?;
                        entries.clear();
                        if !reader.read(&mut entries) {
                            break;
                        }

                        entries.retain(|entry: &Entry| entry.byte_range().start >= start);
                        if entries.first().is_some_and(|entry| entry.byte_range().start >= end) {
                            break;
                        }
                        if Failure::split(self.unchanged.convert(self.old_text, &entries, budget))?.is_err() {
                            return Ok(false);
                        }

                        old_tokens.extend(&self.unchanged.tokens);
                        new_tokens.extend(&self.unchanged.tokens);
                        if !agree(&mut old_tokens, &mut new_tokens) {
                            return Ok(false);
                        }
                    }
                }
                RegionKind::Changed | RegionKind::SyntaxError => {
                    if converted[changed_index].is_err() {
                        return Ok(false);
                    }

                    let (old_items, new_items) = &self.items[changed_index];
                    old_tokens.extend(&old_items.tokens);
                    new_tokens.extend(&new_items.tokens);
                    changed_index += 1;
                }
            }

            if !agree(&mut old_tokens, &mut new_tokens) {
                return Ok(false);
            }
        }

        Ok(old_tokens.is_empty() && new_tokens.is_empty())
    }
}

/// The changed ranges and the fallback spans of one side, from the current row of that side onward.
struct SideCursor<'a> {
    changed: &'a [Range<usize>],
    fallbacks: &'a [(Range<usize>, FallbackReason)],
}

impl SideCursor<'_> {
    /// The reason of the first fallback span that `bytes`, the bytes of a row, overlaps. An empty row, such as a
    /// blank line, overlaps a span when its position lies in the span.
    fn fallback(&mut self, bytes: Range<usize>) -> Option<FallbackReason> {
        while self.fallbacks.first().is_some_and(|(span, _)| span.end <= bytes.start) {
            self.fallbacks = &self.fallbacks[1..];
        }

        self.fallbacks
            .iter()
            .take_while(|(span, _)| span.start < bytes.end.max(bytes.start + 1))
            .map(|&(_, reason)| reason)
            .next()
    }

    /// Replaces `ranges` with the changed ranges within `row`, relative to the start of its text, without the spaces
    /// at their ends. A token that spans several rows, such as a block comment, is highlighted in each of them,
    /// without the indentation of its lines.
    fn ranges_within(&mut self, row: &jujuba_diff::Row, ranges: &mut Vec<Range<usize>>) {
        let bytes = row.byte_range();

        while self.changed.first().is_some_and(|range| range.end <= bytes.start) {
            self.changed = &self.changed[1..];
        }

        ranges.clear();

        for range in self.changed.iter().take_while(|range| range.start < bytes.end) {
            let start = range.start.max(bytes.start) - bytes.start;
            let end = range.end.min(bytes.end) - bytes.start;
            let text = &row.text[start..end];
            let start = start + (text.len() - text.trim_start_matches(is_space).len());
            let end = end - (text.len() - text.trim_end_matches(is_space).len());

            match ranges.last_mut() {
                _ if start >= end => {}
                Some(Range { end: last_end, .. }) if *last_end == start => *last_end = end,
                _ => ranges.push(start..end),
            }
        }
    }
}

/// The byte ranges of the tokens that changed on each side.
#[derive(Default)]
struct Changed {
    old: Vec<Range<usize>>,
    new: Vec<Range<usize>>,
}

/// The spans of the regions that the semantic diff couldn't compare on each side, with the reasons.
#[derive(Default)]
struct Fallbacks {
    old: Vec<(Range<usize>, FallbackReason)>,
    new: Vec<(Range<usize>, FallbackReason)>,
}

/// Why the comparison of a region stopped.
#[derive(Debug, derive_more::From)]
enum Failure {
    /// The region gets the word mode's highlights.
    Fallback(FallbackReason),

    /// The whole diff stops.
    Unavailable(Unavailable),
}

impl Failure {
    /// Turns a fallback of a region into an inner error, and keeps a stop of the whole diff as the outer error.
    fn split<T>(result: Result<T, Self>) -> Result<Result<T, FallbackReason>, Unavailable> {
        match result {
            Ok(value) => Ok(Ok(value)),
            Err(Self::Fallback(reason)) => Ok(Err(reason)),
            Err(Self::Unavailable(unavailable)) => Err(unavailable),
        }
    }
}

/// The work that the semantic diff of a file may still do, and when it must stop.
struct Budget<'a> {
    work: usize,
    deadline: Instant,
    cancel: &'a AtomicBool,

    /// The steps left until the next check of the deadline and of the cancellation.
    until_check: usize,
}

impl Budget<'_> {
    /// The steps between two checks of the deadline and of the cancellation. 1,024 steps take tens of microseconds.
    const CHECK_INTERVAL: usize = 1024;

    /// Spends `work`, and fails with [`FallbackReason::TooComplex`] when there is less left.
    fn spend(&mut self, work: usize) -> Result<(), Failure> {
        self.work = self.work.checked_sub(work).ok_or(FallbackReason::TooComplex)?;
        self.until_check = self.until_check.saturating_sub(work.max(1));

        if self.until_check == 0 {
            self.check()?;
        }

        Ok(())
    }

    /// Counts a step of work that the budget doesn't limit, but which must stop at the deadline or the cancellation.
    fn tick(&mut self) -> Result<(), Unavailable> {
        self.until_check = self.until_check.saturating_sub(1);

        if self.until_check == 0 {
            self.check()?;
        }

        Ok(())
    }

    /// Checks the deadline and the cancellation now, which a step that may take long does before it starts.
    fn check(&mut self) -> Result<(), Unavailable> {
        self.until_check = Self::CHECK_INTERVAL;

        if self.cancel.load(Ordering::Relaxed) {
            Err(Unavailable::Cancelled)
        } else if Instant::now() >= self.deadline {
            Err(Unavailable::Timeout)
        } else {
            Ok(())
        }
    }
}
