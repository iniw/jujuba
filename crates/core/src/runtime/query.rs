//! The matching of a search's query in a text: fuzzy, ranked as fzf ranks its matches, or by a regex.

use std::ops::Range;

use nucleo_matcher::{Config, Matcher, Utf32Str, pattern::Pattern};
use regex::Regex;
use regex_syntax::ParserBuilder;

use crate::{
    app::{SearchPattern, TextMatch, fuzzy_pattern},
    content::RowsText,
};

#[cfg(test)]
mod tests;

/// A query, ready to match texts on any thread. Each thread makes its own [`TextMatcher`] from it.
pub(super) enum Query {
    Fuzzy {
        pattern: Pattern,
        config: Config,

        /// The lowest score of a match, so that a short query doesn't match every line whose characters happen to
        /// include the query's in order, far apart.
        minimum: u32,
    },

    Regex {
        regex: Regex,
        match_each_row: bool,
    },
}

impl Query {
    /// The query of `pattern`. A fuzzy query ranks the starts of path components higher if `paths`, and the starts of
    /// words otherwise, and ignores case unless it has an upper-case letter.
    pub(super) fn new(pattern: SearchPattern, paths: bool) -> Self {
        match pattern {
            SearchPattern::Fuzzy(text) => {
                let config = if paths {
                    Config::DEFAULT.match_paths()
                } else {
                    Config::DEFAULT
                };

                let pattern = fuzzy_pattern(&text);
                // A match must score at least half of what the query scores in its own text, where all its characters
                // follow each other from the start of a word.
                let mut matcher = Matcher::new(config.clone());
                let mut chars = Vec::new();
                let minimum = pattern
                    .score(utf32(&text, &mut chars), &mut matcher)
                    .map_or(0, |score| score / 2);

                Self::Fuzzy {
                    pattern,
                    config,
                    minimum,
                }
            }
            SearchPattern::Regex(regex) => {
                // The inserted line feeds are visible to whole-text and CRLF assertions. In particular, a CR at
                // the end of a row would become part of a CRLF terminator.
                let match_each_row = ParserBuilder::new()
                    .multi_line(true)
                    .build()
                    .parse(regex.as_str())
                    .map_or(true, |hir| {
                        let looks = hir.properties().look_set();

                        looks.contains_anchor_haystack() || looks.contains_anchor_crlf()
                    });

                Self::Regex { regex, match_each_row }
            }
        }
    }

    pub(super) fn matcher(&self) -> TextMatcher<'_> {
        match self {
            Self::Fuzzy {
                pattern,
                config,
                minimum,
            } => TextMatcher::Fuzzy {
                pattern,
                minimum: *minimum,
                matcher: Box::new(Matcher::new(config.clone())),
                chars: Vec::new(),
                indices: Vec::new(),
            },
            Self::Regex { regex, match_each_row } => TextMatcher::Regex {
                regex,
                match_each_row: *match_each_row,
            },
        }
    }
}

/// Matches a [`Query`] in texts, reusing its buffers from one text to the next.
pub(super) enum TextMatcher<'q> {
    Fuzzy {
        pattern: &'q Pattern,
        minimum: u32,
        matcher: Box<Matcher>,

        /// The characters of a text that isn't ASCII.
        chars: Vec<char>,

        /// The indices of the characters that a match matched.
        indices: Vec<u32>,
    },

    Regex {
        regex: &'q Regex,
        match_each_row: bool,
    },
}

impl TextMatcher<'_> {
    /// Finds the ranges of the match in one row, merging adjacent occurrences of a regex.
    pub(super) fn find(&mut self, text: &str) -> Option<TextMatch> {
        match self {
            Self::Fuzzy {
                pattern,
                minimum,
                matcher,
                chars,
                indices,
            } => {
                indices.clear();
                let score = pattern.indices(utf32(text, chars), matcher, indices)?;
                if score < *minimum {
                    return None;
                }

                indices.sort_unstable();
                indices.dedup();

                Some(TextMatch {
                    ranges: char_runs(text, indices),
                    score,
                })
            }
            Self::Regex { regex, .. } => {
                let matches = regex
                    .find_iter(text)
                    .filter(|found| !found.is_empty())
                    .filter_map(|found| Some(u32::try_from(found.start()).ok()?..u32::try_from(found.end()).ok()?));
                let mut ranges = Vec::new();
                for range in matches {
                    push_regex_range(&mut ranges, range);
                }

                (!ranges.is_empty()).then_some(TextMatch { ranges, score: 0 })
            }
        }
    }

    /// The matches of the query in the rows at `indices` of `rows`, one per matching row, in order. A regex can scan
    /// the joined text unless its assertions need the exact row boundaries. Rows touched by a match that consumes a
    /// line feed are searched again on their own because that match may have hidden matches within those rows.
    pub(super) fn find_in_rows(&mut self, rows: &RowsText, indices: Range<usize>) -> Vec<(usize, TextMatch)> {
        let mut found: Vec<(usize, TextMatch)> = Vec::new();
        let text = rows.text.as_str();
        let end = |row: usize| rows.rows.get(row).map_or(text.len(), |row| row.start as usize);
        // Without the line feed.
        let row_text = |row: usize| &text[rows.rows[row].start as usize..end(row + 1) - 1];
        let Self::Regex {
            regex,
            match_each_row: false,
        } = self
        else {
            return indices
                .filter_map(|row| Some((row, self.find(row_text(row))?)))
                .collect();
        };

        let first = end(indices.start);
        let row_of = |byte: usize| rows.rows.partition_point(|row| row.start as usize <= byte) - 1;
        let mut row = indices.start;
        let mut next_row = end(row + 1);
        let mut crossing = Vec::new();
        for matched in regex
            .find_iter(&text[first..end(indices.end)])
            .filter(|matched| !matched.is_empty())
        {
            let (from, to) = (first + matched.start(), first + matched.end());

            if from >= next_row {
                row = if from < end(row + 2) { row + 1 } else { row_of(from) };
                next_row = end(row + 1);
            }

            if to >= next_row {
                crossing.extend(row..=row_of(to - 1));
                continue;
            }

            let start = end(row);
            let (Ok(from), Ok(to)) = (u32::try_from(from - start), u32::try_from(to - start)) else {
                continue;
            };
            match found.last_mut() {
                Some((last_row, text_match)) if *last_row == row => push_regex_range(&mut text_match.ranges, from..to),
                _ => found.push((
                    row,
                    TextMatch {
                        ranges: std::iter::once(from..to).collect(),
                        score: 0,
                    },
                )),
            }
        }

        if crossing.is_empty() {
            return found;
        }

        crossing.dedup();
        found.retain(|(row, _)| crossing.binary_search(row).is_err());
        found.extend(
            crossing
                .into_iter()
                .filter_map(|row| Some((row, self.find(row_text(row))?))),
        );
        found.sort_unstable_by_key(|(row, _)| *row);

        found
    }
}

fn push_regex_range(ranges: &mut Vec<Range<u32>>, range: Range<u32>) {
    if let Some(last) = ranges.last_mut()
        && last.end == range.start
    {
        last.end = range.end;
    } else {
        ranges.push(range);
    }
}

/// `text` as nucleo matches it, one character per `char`, so that the indices of a match are those of the characters.
/// [`Utf32Str::new`] would take the first character of each grapheme instead.
fn utf32<'a>(text: &'a str, chars: &'a mut Vec<char>) -> Utf32Str<'a> {
    if text.is_ascii() {
        return Utf32Str::Ascii(text.as_bytes());
    }

    chars.clear();
    chars.extend(text.chars());

    Utf32Str::Unicode(chars)
}

/// The byte ranges of the runs of consecutive characters of `text` at `indices`, which are sorted.
fn char_runs(text: &str, indices: &[u32]) -> Vec<Range<u32>> {
    let mut runs: Vec<Range<u32>> = Vec::new();
    let mut wanted = indices.iter().copied().peekable();
    for (index, (start, character)) in (0u32..).zip(text.char_indices()) {
        if wanted.peek() != Some(&index) {
            continue;
        }

        wanted.next();
        let (Ok(start), Ok(length)) = (u32::try_from(start), u32::try_from(character.len_utf8())) else {
            break;
        };
        match runs.last_mut() {
            Some(run) if run.end == start => run.end = start + length,
            _ => runs.push(start..start + length),
        }

        if wanted.peek().is_none() {
            break;
        }
    }

    runs
}
