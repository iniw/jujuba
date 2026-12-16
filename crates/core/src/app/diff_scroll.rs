//! Visual-row scrolling math and bounded per-viewport height cache for the diff pane (treating each logical row as one
//! visual row when wrapping is disabled).
//!
//! Logical rows come from [`super::Layout`] (`0..window.len()`), while each logical row occupies `1..=MAX_WRAP_ROWS`
//! visual screen rows depending on the diff pane's width and [`super::ViewOptions::wrap`]. Every operation here inspects
//! only rows near the viewport, keeping per-event and per-frame work O(viewport height).

use std::{cell::RefCell, mem, ops::Range};

use hashbrown::HashMap;
use jujuba_keymap::Alignment;

use crate::{
    app::{App, Document, Item, Pane, Row, SplitMode, Window, open_inline_line},
    commits::{DescriptionLines, Revision},
    wrap::{DiffRowWidths, wrapped_height, wrapped_outdated_comment_height},
};

#[cfg(test)]
mod tests;

/// Scroll position in the diff pane: a logical window-row index plus a visual sub-row offset inside that row.
///
/// Ordered lexicographically, which matches absolute visual row order across the window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct DiffScroll {
    /// Index of the first visible logical row within the diff window.
    pub row: u32,

    /// Visual sub-row offset within `row` (always `0` when wrapping is disabled).
    pub sub_row: u16,
}

impl DiffScroll {
    /// Top visual row of the logical row `row`.
    pub const fn row(row: u32) -> Self {
        Self { row, sub_row: 0 }
    }

    /// Last visual row of the window (`(count - 1, height(count - 1) - 1)`), or `(0, 0)` when empty.
    pub fn last_visual_row(count: u32, height_of: impl Fn(u32) -> u16) -> Self {
        if count == 0 {
            return Self::default();
        }

        let last = count - 1;

        Self {
            row: last,
            sub_row: height_of(last).max(1) - 1,
        }
    }

    /// Advances `self` forward by `delta` visual rows within `0..count`, returning `(count, 0)` if it reaches the end.
    pub fn advance(self, mut delta: u32, count: u32, height_of: impl Fn(u32) -> u16) -> Self {
        let mut cur = self;

        while delta > 0 && cur.row < count {
            let height = u32::from(height_of(cur.row).max(1));
            let remaining = height.saturating_sub(u32::from(cur.sub_row));

            if delta < remaining {
                cur.sub_row += delta as u16;

                return cur;
            }

            delta -= remaining;
            cur = Self::row(cur.row + 1);
        }

        cur
    }

    /// Steps `self` backward by `delta` visual rows, saturating at `(0, 0)`. Accepts `(count, 0)` as the exclusive end
    /// of the window.
    pub fn retreat(self, mut delta: u32, height_of: impl Fn(u32) -> u16) -> Self {
        let mut cur = self;

        while delta > 0 {
            let sub = u32::from(cur.sub_row);

            if delta <= sub {
                cur.sub_row -= delta as u16;

                return cur;
            }

            delta -= sub;

            if cur.row == 0 {
                return Self::default();
            }

            cur.row -= 1;
            let height = u32::from(height_of(cur.row).max(1));

            if delta <= height {
                cur.sub_row = (height - delta) as u16;

                return cur;
            }

            delta -= height;
            cur.sub_row = 0;
        }

        cur
    }

    /// Clamps `self` to a valid position in `0..count` that leaves no blank rows at the bottom of a `viewport_height`
    /// pane when rows exist above it.
    pub fn clamp(self, count: u32, viewport_height: u32, height_of: impl Fn(u32) -> u16) -> Self {
        if count == 0 {
            return Self::default();
        }

        let normalized = if self.row >= count {
            Self::last_visual_row(count, &height_of)
        } else if self.sub_row == 0 {
            self
        } else {
            Self {
                row: self.row,
                sub_row: self.sub_row.min(height_of(self.row).max(1) - 1),
            }
        };

        // Every logical row occupies at least one visual row, so `max_top` is always at or after
        // `count.saturating_sub(viewport_height)`. Avoid measuring the tail of the window when we are already above it.
        let safe_top = Self::row(count.saturating_sub(viewport_height));

        if normalized <= safe_top {
            return normalized;
        }

        let max_top = Self::row(count).retreat(viewport_height, &height_of);

        normalized.min(max_top)
    }

    /// Scrolls `self` by `delta` visual rows (down for positive), clamped to the pane's bounds.
    pub fn scroll_by(self, delta: i32, count: u32, viewport_height: u32, height_of: impl Fn(u32) -> u16) -> Self {
        if count == 0 {
            return Self::default();
        }

        let moved = if delta >= 0 {
            self.advance(delta.unsigned_abs(), count, &height_of)
        } else {
            self.retreat(delta.unsigned_abs(), &height_of)
        };

        moved.clamp(count, viewport_height, &height_of)
    }

    /// Follows `selected` and `head` in a pane of `viewport_height` visual rows by the same follow rule as
    /// [`super::panes::PaneSelection::follow`], measuring only rows around `selected` and `head`.
    pub fn follow(
        self,
        selected: Range<u32>,
        head: Range<u32>,
        count: u32,
        viewport_height: u32,
        margin: u32,
        height_of: impl Fn(u32) -> u16,
    ) -> Self {
        if count == 0 || viewport_height == 0 {
            return Self::default();
        }

        let pos = self.clamp(count, viewport_height, &height_of);
        let margin = margin.min(viewport_height / 4);

        let showing = |lines: &Range<u32>| {
            let range_height = bounded_range_height(lines.clone(), viewport_height, &height_of)?;
            let room = viewport_height - range_height;
            let margin = margin.min(room / 2);
            let top = Self::row(lines.start).retreat(margin, &height_of);
            let bottom_end = Self::row(lines.end).advance(margin, count, &height_of);
            let min_first = bottom_end.retreat(viewport_height, &height_of);

            Some(pos.min(top).max(min_first))
        };

        let target = showing(&selected)
            .or_else(|| showing(&head))
            .unwrap_or_else(|| Self::row(head.start).retreat(margin, &height_of));

        if target == pos {
            return pos;
        }

        target.clamp(count, viewport_height, &height_of)
    }

    /// Scrolls so that `head` sits at `alignment` in a pane of `viewport_height` visual rows.
    pub fn align(
        alignment: Alignment,
        head: Range<u32>,
        count: u32,
        viewport_height: u32,
        height_of: impl Fn(u32) -> u16,
    ) -> Self {
        if count == 0 || viewport_height == 0 {
            return Self::default();
        }

        let target = match alignment {
            Alignment::Top => Self::row(head.start),
            Alignment::Bottom => Self::row(head.end).retreat(viewport_height, &height_of),
            Alignment::Middle => match bounded_range_height(head.clone(), viewport_height, &height_of) {
                Some(height) => {
                    let above = viewport_height.div_ceil(2).saturating_sub(height.div_ceil(2));

                    Self::row(head.start).retreat(above, &height_of)
                }
                None if head.end.saturating_sub(head.start) == 1 => {
                    let row_height = u32::from(height_of(head.start).max(1));
                    let sub_row = (row_height.saturating_sub(viewport_height) / 2) as u16;

                    Self {
                        row: head.start,
                        sub_row,
                    }
                }
                None => {
                    let mid = (head.start + head.end).div_ceil(2);
                    let raw = Self::row(mid).retreat(viewport_height.div_ceil(2), &height_of);
                    let top = Self::row(head.start);
                    let bottom = Self::row(head.end).retreat(viewport_height, &height_of);

                    Ord::clamp(raw, top, top.max(bottom))
                }
            },
        };

        target.clamp(count, viewport_height, &height_of)
    }

    /// Logical window row displayed at screen offset `y_offset` below `self`, if within `0..count`.
    pub fn row_at_offset(self, y_offset: u32, count: u32, height_of: impl Fn(u32) -> u16) -> Option<u32> {
        let target = self.advance(y_offset, count, height_of);

        (target.row < count).then_some(target.row)
    }

    /// Visual screen-row offset of `target` from `self` if `target` lies within `0..viewport_height` visual rows of
    /// `self`.
    pub fn visual_offset_of(
        self,
        target: Self,
        count: u32,
        viewport_height: u32,
        height_of: impl Fn(u32) -> u16,
    ) -> Option<u32> {
        if target < self || target.row >= count {
            return None;
        }

        let mut y = 0u32;
        let mut row = self.row;
        let mut skip = u32::from(self.sub_row);

        while row < count && y < viewport_height {
            let height = u32::from(height_of(row).max(1));

            if row == target.row {
                let sub = u32::from(target.sub_row);
                let offset = y + sub.saturating_sub(skip);

                return (offset < viewport_height).then_some(offset);
            }

            y += height.saturating_sub(skip);
            skip = 0;
            row += 1;
        }

        None
    }

    /// Clipped visual screen-row range (`0..viewport_height`) covered by the logical rows `rows` when scrolled to `self`.
    pub fn visual_range_of(
        self,
        rows: Range<u32>,
        count: u32,
        viewport_height: u32,
        height_of: impl Fn(u32) -> u16,
    ) -> Range<u32> {
        if rows.is_empty() || rows.end <= self.row || viewport_height == 0 {
            return 0..0;
        }

        let mut start = if rows.start <= self.row { Some(0u32) } else { None };
        let mut end = None;
        let mut y = 0u32;
        let mut row = self.row;
        let mut skip = u32::from(self.sub_row);

        while row < count && y < viewport_height {
            if row == rows.start {
                start = Some(y);
            }

            let height = u32::from(height_of(row).max(1));
            let visible_end = (y + height.saturating_sub(skip)).min(viewport_height);

            if row + 1 == rows.end {
                end = Some(visible_end);
                break;
            }

            y = visible_end;
            skip = 0;
            row += 1;
        }

        match (start, end) {
            (Some(start), Some(end)) => start..end,
            (Some(start), None) => start..viewport_height,
            (None, _) => viewport_height..viewport_height,
        }
    }

    /// Exclusive logical window-row index after the last row visible on a `viewport_height` screen.
    pub fn visible_end(self, count: u32, viewport_height: u32, height_of: impl Fn(u32) -> u16) -> u32 {
        if viewport_height == 0 {
            return self.row.min(count);
        }

        let end = self.advance(viewport_height, count, height_of);

        if end.sub_row > 0 {
            (end.row + 1).min(count)
        } else {
            end.row.min(count)
        }
    }
}

/// Precomputed context for querying diff-pane visual row heights across one operation without repeating pane-layout
/// lookups or cache-key validation on every row.
pub struct DiffRowHeights<'a> {
    app: &'a App,
    document: &'a Document,
    window: Window,
    width: Option<u16>,
}

impl DiffRowHeights<'_> {
    /// Visual row height of window row `index` (`0..self.window.len()`). Always `>= 1`, and returns `1` without
    /// touching the cache when wrapping is disabled.
    pub fn height(&self, index: u32) -> u16 {
        let Some(width) = self.width else {
            return 1;
        };
        let row = self.window.row(index);

        self.app.diff_height_cache.get_or_insert(row, || {
            self.app
                .diff_row_height_at_width(self.document, row, DiffRowWidths::new(width))
        })
    }

    /// The diff window whose logical rows this height context queries.
    pub fn window(&self) -> &Window {
        &self.window
    }
}

impl App {
    /// Captures the diff pane's current document, window, and validated cache state once so a loop of height queries
    /// stays fast.
    pub fn diff_row_heights(&self) -> DiffRowHeights<'_> {
        let document = self.document();
        let window = self.diff_window();
        let width = self.view_options.wrap.then(|| {
            let width = self.panes().body(Pane::Diff).width;
            self.diff_height_cache.prepare(HeightCacheKey {
                document: document.revision(),
                layout: document.layout.revision(),
                full_diffs: self.full_diffs_revision,
                comments: self.comments.all_revision(),
                comment_head: self.comment_head.revision(),
                split: document.layout.split(),
                width,
            });

            width
        });

        DiffRowHeights {
            app: self,
            document,
            window,
            width,
        }
    }

    /// Number of visual screen rows that document row `row` occupies when wrapped to `widths`.
    fn diff_row_height_at_width(&self, document: &Document, row: u32, widths: DiffRowWidths) -> u16 {
        let Some(Row { commit, item, offset }) = document.layout.row(row) else {
            return 1;
        };
        let Some(model) = document.commits.get(commit) else {
            return 1;
        };

        match item {
            Item::DescriptionLines { start, .. } => {
                let Some(description) = model.description() else {
                    return 1;
                };
                let line = (start + offset) as usize;

                if let DescriptionLines::Diff(diff) = &description.lines {
                    let Some(row) = diff.hunk().row(line) else {
                        return 1;
                    };

                    return wrapped_height(row.text, widths.inline_diff(diff.text.number_width()));
                }

                let text = description.line(line);

                wrapped_height(text, widths.description_line(description.lines.len().max(1)))
            }

            Item::Rows { file, hunk, start, .. } => {
                let Some(file_model) = model.files().get(file) else {
                    return 1;
                };
                let Some(text) = file_model.full.as_ref().and_then(|full| full.text.as_ref()) else {
                    return 1;
                };
                let Some(diff_hunk) = text.diff.hunk(hunk) else {
                    return 1;
                };

                let number_width = text.number_width();
                let [old, new] = document.layout.lines_of_row(commit, file, hunk, start + offset);

                if document.layout.splits(file_model) {
                    let (left_width, right_width) = widths.split_diff(Some(number_width));
                    let left = old
                        .and_then(|line| diff_hunk.row(line as usize))
                        .map_or(1, |row| wrapped_height(row.text, left_width));

                    // Context rows show the same line on both halves, and the right half is never narrower than the
                    // left when it fits on one row.
                    if old == new && left == 1 && right_width >= left_width {
                        return 1;
                    }

                    let right = new
                        .and_then(|line| diff_hunk.row(line as usize))
                        .map_or(1, |row| wrapped_height(row.text, right_width));

                    left.max(right)
                } else {
                    let width = widths.inline_diff(number_width);

                    old.and_then(|line| diff_hunk.row(line as usize))
                        .map_or(1, |row| wrapped_height(row.text, width))
                }
            }

            Item::Comment { slot, .. } => {
                let placed = document.placements.comment(commit, slot);
                let Some(comment) = self.comments.get(placed.id.comment) else {
                    return 1;
                };
                let is_reference = self.comments.first_target(comment.id) != Some(placed.id);

                if comment.yanked || is_reference {
                    return 1;
                }

                let Some(text) = open_inline_line(comment.body.as_ref(), offset) else {
                    return 1;
                };

                let half = document.comment_half(commit, placed, &self.comments);
                let width = widths.comment_line(half);

                if offset == 0 && self.comment_target_outdated(placed.id) {
                    wrapped_outdated_comment_height(text, width)
                } else {
                    wrapped_height(text, width)
                }
            }

            Item::DescriptionHeader
            | Item::DescriptionPlaceholder
            | Item::File { .. }
            | Item::DiffPlaceholder { .. }
            | Item::Hunk { .. }
            | Item::Whole { .. }
            | Item::ModeChange { .. } => 1,
        }
    }
}

/// Maximum cached logical-row visual heights kept per generation before rotating into the previous generation.
const HEIGHT_CACHE_LIMIT: usize = 512;

/// Bounded two-generation cache of logical-row visual heights for the diff pane, invalidated whenever any input to
/// height calculation changes.
#[derive(Default)]
pub(super) struct DiffHeightCache {
    inner: RefCell<HeightCacheInner>,
}

#[derive(Default)]
struct HeightCacheInner {
    key: Option<HeightCacheKey>,
    current: HashMap<u32, u16>,
    previous: HashMap<u32, u16>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct HeightCacheKey {
    document: Revision,
    layout: Revision,
    full_diffs: Revision,
    comments: Revision,
    comment_head: Revision,
    split: SplitMode,
    width: u16,
}

impl DiffHeightCache {
    /// Ensures the cache matches `key`, clearing stale entries once per height-query context.
    fn prepare(&self, key: HeightCacheKey) {
        let mut cache = self.inner.borrow_mut();

        if cache.key != Some(key) {
            cache.current.clear();
            cache.previous.clear();
            cache.key = Some(key);
        }
    }

    /// Returns the cached visual height of `row` or computes and caches it under the active key.
    fn get_or_insert(&self, row: u32, compute: impl FnOnce() -> u16) -> u16 {
        let promoted = {
            let cache = self.inner.borrow();

            if let Some(&height) = cache.current.get(&row) {
                return height;
            }

            cache.previous.get(&row).copied()
        };

        let height = promoted.unwrap_or_else(|| compute().max(1));
        let mut cache = self.inner.borrow_mut();

        if cache.current.len() >= HEIGHT_CACHE_LIMIT {
            let mut recycled = mem::take(&mut cache.previous);
            recycled.clear();
            cache.previous = mem::replace(&mut cache.current, recycled);
        }

        cache.current.insert(row, height);

        height
    }
}

/// Sums the visual heights of `rows`, returning `None` as soon as the sum exceeds `limit`.
fn bounded_range_height(mut rows: Range<u32>, limit: u32, height_of: &impl Fn(u32) -> u16) -> Option<u32> {
    if rows.end.saturating_sub(rows.start) > limit {
        return None;
    }

    rows.try_fold(0u32, |acc, row| {
        let next = acc + u32::from(height_of(row).max(1));

        (next <= limit).then_some(next)
    })
}
