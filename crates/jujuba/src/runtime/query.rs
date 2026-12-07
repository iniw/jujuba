//! The matching of a search's query in a text: fuzzy, ranked as fzf ranks its matches, or by a regex.

use std::ops::Range;

use nucleo_matcher::{Config, Matcher, Utf32Str, pattern::Pattern};
use regex::Regex;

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

    Regex(Regex),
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
            SearchPattern::Regex(regex) => Self::Regex(regex),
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
            Self::Regex(regex) => TextMatcher::Regex(regex),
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

    Regex(&'q Regex),
}

impl TextMatcher<'_> {
    /// Adds the matches of the query in `text` to `found`: at most one fuzzy match, whose ranges are the runs of the
    /// characters that it matched, or every match of the regex that isn't empty, without overlaps.
    pub(super) fn find(&mut self, text: &str, found: &mut Vec<TextMatch>) {
        match self {
            Self::Fuzzy {
                pattern,
                minimum,
                matcher,
                chars,
                indices,
            } => {
                indices.clear();
                let Some(score) = pattern.indices(utf32(text, chars), matcher, indices) else {
                    return;
                };
                if score < *minimum {
                    return;
                }
                indices.sort_unstable();
                indices.dedup();
                found.push(TextMatch {
                    ranges: char_runs(text, indices),
                    score,
                });
            }
            Self::Regex(regex) => {
                found.extend(
                    regex
                        .find_iter(text)
                        .filter(|found| !found.is_empty())
                        .filter_map(|found| {
                            let range = u32::try_from(found.start()).ok()?..u32::try_from(found.end()).ok()?;
                            Some(TextMatch {
                                ranges: vec![range],
                                score: 0,
                            })
                        }),
                );
            }
        }
    }

    /// The matches of the query in the rows at `indices` of `rows`, in order, each with the index of its row. A regex
    /// runs over the text of all those rows at once, which is much faster than row by row, and looks at a row on its
    /// own only where a match crosses the line feed after it, which a match within one row wouldn't.
    pub(super) fn find_in_rows(&mut self, rows: &RowsText, indices: Range<usize>) -> Vec<(usize, TextMatch)> {
        let mut found = Vec::new();
        let text = rows.text.as_str();
        let end = |row: usize| rows.rows.get(row).map_or(text.len(), |row| row.start as usize);
        // Without the line feed.
        let row_text = |row: usize| &text[rows.rows[row].start as usize..end(row + 1) - 1];
        let Self::Regex(regex) = self else {
            let mut matches = Vec::new();
            for row in indices {
                self.find(row_text(row), &mut matches);
                found.extend(matches.drain(..).map(|found| (row, found)));
            }
            return found;
        };

        let first = end(indices.start);
        let row_of = |byte: usize| rows.rows.partition_point(|row| row.start as usize <= first + byte) - 1;
        let mut crossing = Vec::new();
        for matched in regex
            .find_iter(&text[first..end(indices.end)])
            .filter(|matched| !matched.is_empty())
        {
            let row = row_of(matched.start());
            let start = rows.rows[row].start as usize - first;
            if matched.end() > start + row_text(row).len() {
                crossing.extend(row..=row_of(matched.end() - 1));
                continue;
            }
            let (Ok(from), Ok(to)) = (
                u32::try_from(matched.start() - start),
                u32::try_from(matched.end() - start),
            ) else {
                continue;
            };
            let range = from..to;
            found.push((
                row,
                TextMatch {
                    ranges: vec![range],
                    score: 0,
                },
            ));
        }
        if crossing.is_empty() {
            return found;
        }
        crossing.dedup();
        found.retain(|(row, _)| crossing.binary_search(row).is_err());
        let mut matches = Vec::new();
        for &row in &crossing {
            self.find(row_text(row), &mut matches);
            found.extend(matches.drain(..).map(|found| (row, found)));
        }
        found.sort_by_key(|(row, found)| (*row, found.ranges.first().map(|range| range.start)));

        found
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
