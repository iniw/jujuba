use std::assert_matches;

use itertools::Itertools as _;
use rstest::rstest;

use crate::{
    app::{SearchKind, SearchPattern, TextMatch, search::SearchQuery},
    content::{RowStart, RowsText},
    runtime::query::Query,
};

fn pattern(text: &str, kind: SearchKind) -> Option<SearchPattern> {
    let query = SearchQuery {
        text: text.to_owned(),
        kind,
    };

    SearchPattern::new(&query).expect("the pattern compiles")
}

fn fuzzy(query: &str, text: &str) -> Option<TextMatch> {
    let pattern = pattern(query, SearchKind::Fuzzy).expect("the query has something to match");

    Query::new(pattern, false).matcher().find(text)
}

#[test]
fn a_fuzzy_query_skips_characters_scattered_far_apart() {
    assert_eq!(fuzzy("fn", "if the line is long and has an n"), None);
    assert!(fuzzy("fn", "fn main() {}").is_some());
}

#[rstest]
#[case::negation("!zzz", "fn a() {}", "let x = !zzz;")]
#[case::anchors("b()$", "fn b() {}", "let x = b()$;")]
#[case::prefix("^fn", "fn a() {}", "x ^fn y")]
fn every_character_of_a_fuzzy_query_is_literal(#[case] query: &str, #[case] other: &str, #[case] literal: &str) {
    assert_eq!(fuzzy(query, other), None);
    assert!(fuzzy(query, literal).is_some());
}

#[rstest]
#[case::spaces(" ", SearchKind::Fuzzy)]
#[case::empty_regex("", SearchKind::Regex)]
fn a_query_without_anything_to_match_is_no_search(#[case] text: &str, #[case] kind: SearchKind) {
    assert_matches!(pattern(text, kind), None);
}

#[test]
fn a_fuzzy_match_covers_the_bytes_of_the_matched_characters() {
    let found = fuzzy("été", "un été chaud").expect("the query matches");

    assert_eq!(
        found.ranges.iter().map(|range| (range.start, range.end)).collect_vec(),
        [(3, 8)]
    );
}

#[rstest]
#[case::lower_case(r"f\w", &[(0, 2), (3, 5)])]
#[case::upper_case(r"F\w", &[(0, 2)])]
#[case::upper_case_escapes(r"f\W", &[])]
#[case::upper_case_class_name(r"\p{Latin}o", &[(3, 5)])]
#[case::adjacent_matches(r"\w", &[(0, 2), (3, 5)])]
fn a_regex_finds_each_match_with_smart_case(#[case] regex: &str, #[case] expected: &[(u32, u32)]) {
    let pattern = pattern(regex, SearchKind::Regex).expect("the regex has something to match");
    let found = Query::new(pattern, false).matcher().find("Fn fo");

    let ranges = found
        .into_iter()
        .flat_map(|found| found.ranges)
        .map(|range| (range.start, range.end))
        .collect_vec();
    assert_eq!(ranges, expected);
}

/// A regex finds the same matches in the text of all rows at once as in each row on its own, also where a match would
/// cross from one row into the next.
#[rstest]
#[case::start_of_a_row(r"^\w")]
#[case::end_of_a_row(r"b$")]
#[case::across_a_line_feed(r"\s+\w")]
#[case::start_of_text(r"\Ac")]
#[case::end_of_text(r"c\z")]
#[case::without_multiline(r"(?-m)c$")]
#[case::whole_text_with_nonempty_alternative(r"\Ac|\w")]
#[case::several_matches_per_row(r"\w")]
#[case::trailing_carriage_return(r"(?mR)a\r^")]
fn a_regex_finds_in_all_rows_what_it_finds_in_each_row(#[case] regex: &str) {
    let rows = ["fn a\r", "  fn b", "c"];
    let mut text = RowsText::default();
    for (row, line) in (0..).zip(rows) {
        let start = u32::try_from(text.text.len()).expect("the text is short");
        text.rows.push(RowStart { start, hunk: 0, row });
        text.text.push_str(line);
        text.text.push('\n');
    }

    let pattern = pattern(regex, SearchKind::Regex).expect("the regex has something to match");
    let query = Query::new(pattern, false);

    let mut matcher = query.matcher();
    let each_row = (0..)
        .zip(rows)
        .filter_map(|(row, line)| Some((row, matcher.find(line)?)))
        .collect_vec();
    assert!(!each_row.is_empty(), "{regex} should match a row in this fixture");
    assert_eq!(query.matcher().find_in_rows(&text, 0..rows.len()), each_row);
}
