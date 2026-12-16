use jujuba_keymap::Alignment;

use super::DiffScroll;

#[test]
fn advance_and_retreat_are_inverses_across_variable_heights() {
    let heights = [1u16, 3, 2, 1, 4];
    let count = heights.len() as u32;
    let h = |r: u32| heights[r as usize];

    let total: u32 = heights.iter().map(|&x| u32::from(x)).sum();
    let mut positions = Vec::new();
    for step in 0..=total {
        let pos = DiffScroll::default().advance(step, count, h);
        positions.push(pos);
        assert_eq!(pos.retreat(step, h), DiffScroll::default());
    }

    assert_eq!(positions.last().copied(), Some(DiffScroll::row(count)));
    // Positions are strictly increasing in lexicographic order.
    assert!(positions.windows(2).all(|pair| pair[0] < pair[1]));
}

#[test]
fn follow_keeps_wrapped_selection_and_margin_visible() {
    // 5 logical rows with visual heights [2, 3, 2, 1, 2] (total 10 visual rows).
    let heights = [2u16, 3, 2, 1, 2];
    let count = heights.len() as u32;
    let h = |r: u32| heights[r as usize];

    // Viewport height 5, selecting row 2 (height 2, visual rows 5..7), starting at top (0, 0).
    // Margin = min(3, 5/4) = 1. Room = 5 - 2 = 3, m = min(1, 1) = 1.
    // Bottom of row 2 + 1 margin = visual row 8 -> min_first = visual row 3 = (1, 1).
    let next = DiffScroll::default().follow(2..3, 2..3, count, 5, 3, h);
    assert_eq!(next, DiffScroll { row: 1, sub_row: 1 });

    // A single row taller than the viewport falls back to its top minus margin.
    let tall = [1u16, 1, 8, 1];
    let next = DiffScroll::default().follow(2..3, 2..3, 4, 4, 3, |r| tall[r as usize]);
    assert_eq!(next, DiffScroll { row: 1, sub_row: 0 });
}

#[test]
fn align_places_wrapped_head_at_top_middle_and_bottom() {
    let heights = [2u16, 2, 3, 2, 2];
    let count = heights.len() as u32;
    let h = |r: u32| heights[r as usize];

    assert_eq!(DiffScroll::align(Alignment::Top, 2..3, count, 5, h), DiffScroll::row(2));
    // Head row 2 has visual rows 4..7 (height 3); in viewport 5, bottom puts visual row 7 at bottom -> start at 2 = (1, 0).
    assert_eq!(
        DiffScroll::align(Alignment::Bottom, 2..3, count, 5, h),
        DiffScroll::row(1)
    );
    // Middle: ceil(5/2) - ceil(3/2) = 3 - 2 = 1 row above -> visual row 3 = (1, 1).
    assert_eq!(
        DiffScroll::align(Alignment::Middle, 2..3, count, 5, h),
        DiffScroll { row: 1, sub_row: 1 }
    );

    // On a single wrapped row taller than the viewport, Middle centers within the row rather than overshooting Bottom.
    let tall = [1u16, 1, 20, 1, 1, 1, 1, 1];
    let tall_h = |r: u32| tall[r as usize];
    let top = DiffScroll::align(Alignment::Top, 2..3, 8, 10, tall_h);
    let mid = DiffScroll::align(Alignment::Middle, 2..3, 8, 10, tall_h);
    let bot = DiffScroll::align(Alignment::Bottom, 2..3, 8, 10, tall_h);
    assert_eq!(top, DiffScroll { row: 2, sub_row: 0 });
    assert_eq!(mid, DiffScroll { row: 2, sub_row: 5 });
    assert_eq!(bot, DiffScroll { row: 2, sub_row: 10 });
    assert!(top <= mid && mid <= bot);
}

#[test]
fn row_at_offset_and_visual_range_match_layout() {
    let heights = [2u16, 3, 1];
    let count = heights.len() as u32;
    let h = |r: u32| heights[r as usize];
    let top = DiffScroll { row: 0, sub_row: 1 };

    // On screen of height 4: y=0 -> row 0 (sub 1), y=1..4 -> row 1 (sub 0,1,2).
    assert_eq!(top.row_at_offset(0, count, h), Some(0));
    assert_eq!(top.row_at_offset(1, count, h), Some(1));
    assert_eq!(top.row_at_offset(3, count, h), Some(1));
    assert_eq!(top.row_at_offset(4, count, h), Some(2));
    assert_eq!(top.row_at_offset(5, count, h), None);

    assert_eq!(top.visual_range_of(1..2, count, 4, h), 1..4);
    assert_eq!(top.visual_range_of(0..1, count, 4, h), 0..1);
    assert_eq!(top.visual_range_of(2..2, count, 4, h), 0..0);
    assert_eq!(top.visible_end(count, 0, h), 0);
    assert_eq!(top.visible_end(count, 4, h), 2);
    assert_eq!(top.visible_end(count, 5, h), 3);
}
