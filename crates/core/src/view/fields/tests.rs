use ratatui::style::Style;
use rstest::rstest;

use crate::view::fields::{Field, Kind, PathSteps, Row, lay_out};

/// A header of a commit's files, its fields out of order.
fn header() -> Vec<Field> {
    vec![
        Field::text(Kind::Subject, "src/review/cursor.rs"),
        Field::name("Files"),
        Field::text(Kind::Age, "2 hours ago"),
        Field::lines((12, 3)),
        Field::place("0/7".to_owned(), Style::new(), 7),
    ]
}

fn text(row: Row, fields: Vec<Field>, width: usize) -> String {
    lay_out(row, fields, width).into_iter().map(|(text, _)| text).collect()
}

#[test]
fn a_row_orders_its_fields_by_how_often_their_widths_change_and_pads_them() {
    assert_eq!(
        text(Row::Header, header(), 200),
        " Files ·   0/7 · + 12 −  3 · 2 hours ago · src/review/cursor.rs "
    );
}

/// A statusline of `path`, a notice and a stack of three modes.
fn statusline(path: &str) -> Vec<Field> {
    let modes = ["EXTEND", "UNREVIEWED", "NORMAL"].map(|mode| (format!(" {mode} "), Style::new()));

    vec![
        Field::stack(modes),
        Field::text(Kind::Notice, "Wrapped around"),
        Field::text(Kind::Subject, path),
    ]
}

/// A row starts with what it is about and ends with the stack of modes, and its notice is centred on the row, unless
/// that would bring it nearer than a separator to the start, where it shifts into the gap.
#[rstest]
#[case::centred(
    "a › b",
    90,
    " a › b                                Wrapped around     EXTEND  ‹  UNREVIEWED  ‹  NORMAL "
)]
#[case::shifted_by_a_long_path(
    "pkvk › src/review/cursor/selection.rs › hunk 1/2",
    110,
    " pkvk › src/review/cursor/selection.rs › hunk 1/2   Wrapped around           EXTEND  ‹  UNREVIEWED  ‹  NORMAL "
)]
fn a_row_centres_its_notice_between_its_start_and_its_end(
    #[case] path: &str,
    #[case] width: usize,
    #[case] expected: &str,
) {
    assert_eq!(text(Row::Statusline, statusline(path), width), expected);
}

/// A header ends with its hints, with its border up to them, and drops its last hints first where it doesn't fit.
#[rstest]
#[case::wide(45, " Comment · a.rs ───── enter Save · esc Close ")]
#[case::narrow(30, " Comment · a.rs ── enter Save ")]
fn a_header_ends_with_its_hints(#[case] width: usize, #[case] expected: &str) {
    let fields = vec![
        Field::text(Kind::Hint, "enter Save"),
        Field::text(Kind::Hint, "esc Close"),
        Field::name("Comment"),
        Field::text(Kind::Subject, "a.rs"),
    ];

    assert_eq!(text(Row::Header, fields, width), expected);
}

/// A statusline that doesn't fit cuts the path first, then the notice, and drops the bottom modes of the stack last.
#[rstest]
#[case::path_cut(60, " pkvk…   Wrapped around    EXTEND  ‹  UNREVIEWED  ‹  NORMAL ")]
#[case::path_dropped(58, "       Wrapped around    EXTEND  ‹  UNREVIEWED  ‹  NORMAL ")]
#[case::notice_cut(45, " Wrappe…    EXTEND  ‹  UNREVIEWED  ‹  NORMAL ")]
#[case::notice_dropped(40, "       EXTEND  ‹  UNREVIEWED  ‹  NORMAL ")]
#[case::bottom_mode_dropped(30, "    EXTEND  ‹  UNREVIEWED  ‹ …")]
#[case::innermost_mode_alone(15, "    EXTEND  ‹ …")]
fn a_narrow_statusline_keeps_the_notice_longer_than_the_path_and_the_innermost_mode_longest(
    #[case] width: usize,
    #[case] expected: &str,
) {
    assert_eq!(text(Row::Statusline, statusline("pkvk › a.txt"), width), expected);
}

#[test]
fn the_least_important_fields_drop_first_then_the_subject_is_cut() {
    // The age goes first, then the lines.
    assert_eq!(
        text(Row::Header, header(), 51),
        " Files ·   0/7 · + 12 −  3 · src/review/cursor.rs "
    );
    assert_eq!(
        text(Row::Header, header(), 39),
        " Files ·   0/7 · src/review/cursor.rs "
    );
    assert_eq!(text(Row::Header, header(), 26), " Files ·   0/7 · src/rev… ");
    assert_eq!(text(Row::Header, header(), 19), " Files ·   0/7 ");
    assert_eq!(text(Row::Header, header(), 3), " Files ");
}

#[test]
fn a_subject_of_wide_characters_is_cut_by_its_columns() {
    let fields = vec![Field::name("Rev"), Field::text(Kind::Subject, "日本語のテキスト")];

    assert_eq!(text(Row::Header, fields, 15), " Rev · 日本語… ");
}

/// A path field drops outer steps from the left into `… › <kept>` before cutting inside its focused last step from the
/// start, keeping the `… › ` indicator whenever outer steps were dropped and preserving the focus style across the
/// inner ellipsis.
#[rstest]
#[case::fits(
    80,
    " aaaa..cccc (3) › crates/core/ › src/statusline.rs › hunks 1..2/4        NORMAL "
)]
#[case::drops_commits(68, " … › crates/core/ › src/statusline.rs › hunks 1..2/4         NORMAL ")]
#[case::drops_folder(55, " … › src/statusline.rs › hunks 1..2/4           NORMAL ")]
#[case::drops_file(28, " … › hunks 1..2/4    NORMAL ")]
#[case::cuts_last_step_keeps_prefix_at_boundary(27, " … › …nks 1..2/4    NORMAL ")]
#[case::cuts_last_step_narrower(24, " … › … 1..2/4    NORMAL ")]
#[case::cuts_last_step_minimum(21, " … › ….2/4    NORMAL ")]
#[case::drops_path(20, "             NORMAL ")]
fn a_path_drops_outer_steps_from_the_left_and_keeps_its_focus(#[case] width: usize, #[case] expected: &str) {
    let focus = Style::new().reversed();
    let mut steps = PathSteps::with_capacity(4, 4);
    steps.push_text("aaaa..cccc (3)");
    steps.push_text("crates/core/");
    steps.push_text("src/statusline.rs");
    steps.push_text("hunks 1..2/4");
    steps.style_last(focus);

    let fields = vec![
        Field::path(steps),
        Field::stack([(" NORMAL ".to_owned(), Style::new())]),
    ];

    let spans = lay_out(Row::Statusline, fields, width);
    let rendered: String = spans.iter().map(|(text, _)| text.as_str()).collect();
    assert_eq!(rendered, expected);

    // When the focused step itself is cut after `… › `, the inner ellipsis inherits the focus style.
    if width == 24 {
        assert_eq!(spans[3], ("…".to_owned(), focus));
    }
}

/// A short focused step drops cleanly once `… › <last>` no longer fits rather than omitting `…` or printing `…41`.
#[rstest]
#[case::fits_with_prefix(18, " … › 41    NORMAL ")]
#[case::drops_below_prefix_plus_last(17, "          NORMAL ")]
fn a_short_focused_step_never_drops_its_outer_ellipsis(#[case] width: usize, #[case] expected: &str) {
    let mut steps = PathSteps::with_capacity(3, 3);
    steps.push_text("kxqz");
    steps.push_text("a.rs");
    steps.push_text("41");

    let fields = vec![
        Field::path(steps),
        Field::stack([(" NORMAL ".to_owned(), Style::new())]),
    ];

    assert_eq!(text(Row::Statusline, fields, width), expected);
}

#[test]
fn a_path_alone_still_cuts_from_the_left_on_a_narrow_row() {
    let mut steps = PathSteps::with_capacity(2, 2);
    steps.push_text("aaaa..cccc (3)");
    steps.push_text("hunks 1..2/4");

    assert_eq!(text(Row::Statusline, vec![Field::path(steps)], 13), " … › … 1..2/4");
}

#[test]
fn a_path_with_wide_characters_cuts_its_last_step_from_the_start_by_columns() {
    let mut steps = PathSteps::with_capacity(1, 1);
    steps.push_text("日本語のテキスト");
    let fields = vec![
        Field::path(steps),
        Field::stack([(" NORMAL ".to_owned(), Style::new())]),
    ];

    assert_eq!(text(Row::Statusline, fields, 21), " …テキスト    NORMAL ");
}
