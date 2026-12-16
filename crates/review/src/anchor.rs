use std::ops::Range;

use derive_more::{AsRef, From};
use itertools::Itertools;
use jujuba_model::{LineNumber, TextChange, TextPosition};

#[cfg(test)]
mod tests;

/// The text that a comment refers to in a version of a text, and the lines that hold it.
///
/// A text is a file on one side of a diff, or a commit's description, as a list of lines that [`str::lines`] splits.
/// The anchored text is the range between two positions in it, such as a token, or whole lines, which run from the
/// start of their first line to the start of the line after their last, so that they hold their line feeds. When the
/// text changes, the app diffs the anchor's version against the new version, and [`Anchor::locate`] maps the range
/// through the changes, as a code review maps its comments to a new version of a pull request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Anchor {
    version: TextVersion,
    range: Range<TextPosition>,

    /// The lines that hold the range, in full, each followed by a line feed.
    lines: Box<str>,
}

impl Anchor {
    /// Anchors `range` in the version `version` of a text, whose lines from the line of the range's start to the line
    /// of its last character are `lines`, in full and without their line endings.
    pub fn new<'a>(
        version: TextVersion,
        range: Range<TextPosition>,
        lines: impl IntoIterator<Item = &'a str>,
    ) -> Result<Self, AnchorError> {
        let last_line = range
            .end
            .line_before()
            .filter(|_| range.start < range.end)
            .ok_or(AnchorError::Empty)?;

        let mut joined = String::new();
        let mut count: u32 = 0;
        for line in lines {
            if line.contains('\n') {
                return Err(AnchorError::LineFeed {
                    line: LineNumber::from_index(range.start.line.index() + count),
                });
            }

            joined.push_str(line);
            joined.push('\n');
            count += 1;
        }

        let expected = (last_line.get() - range.start.line.get()) as usize + 1;
        if count as usize != expected {
            return Err(AnchorError::LineCount {
                expected,
                actual: count as usize,
            });
        }

        let anchor = Self {
            version,
            range,
            lines: joined.into(),
        };

        // Each end must be at a character boundary of its line or at the line's line feed. An end may also be at the
        // start of the line after the anchor's lines, which `line` doesn't have, so that end is checked against an
        // empty line.
        for end in [anchor.range.start, anchor.range.end] {
            if !anchor.line(end.line).unwrap_or_default().is_char_boundary(end.byte) {
                return Err(AnchorError::NotCharBoundary {
                    line: end.line,
                    byte: end.byte,
                });
            }
        }

        Ok(anchor)
    }

    /// The version of the text that the anchor was placed in.
    pub fn version(&self) -> &TextVersion {
        &self.version
    }

    /// The range of the anchored text in its version of the text.
    pub fn range(&self) -> Range<TextPosition> {
        self.range.clone()
    }

    /// The line of the last character of the anchored text, which is the line before its end when the end is at the
    /// start of a line.
    pub fn last_line(&self) -> LineNumber {
        self.range
            .end
            .line_before()
            .expect("an anchored text isn't empty, so a character comes before its end")
    }

    /// Whether the anchored text is whole lines, from the start of a line to the start of a line.
    pub fn is_whole_lines(&self) -> bool {
        self.range.start.byte == 0 && self.range.end.byte == 0
    }

    /// The lines that hold the range, in full, each followed by a line feed.
    pub fn lines(&self) -> &str {
        &self.lines
    }

    /// The anchored text, line by line, without the line feed of whole lines.
    pub fn snippet(&self) -> impl Iterator<Item = &str> {
        // The lines come one after the other in `lines`, which ends where the line after them would start.
        let offset = |position: TextPosition| {
            let lines_before = (position.line.get() - self.range.start.line.get()) as usize;

            self.lines
                .split_inclusive('\n')
                .take(lines_before)
                .map(str::len)
                .sum::<usize>()
                + position.byte
        };
        let text = &self.lines[offset(self.range.start)..offset(self.range.end)];

        text.strip_suffix('\n').unwrap_or(text).split('\n')
    }

    /// Where the anchored text is in the version `to` of the text, whose lines are `text`, given `changes`, the changes
    /// from the version `from` to `to`, in the order of the text. Returns `None` when `from` isn't the anchor's
    /// version, because then the changes don't apply to the anchored text.
    ///
    /// When no change touches the anchored text, it is unchanged, and the changes before it only move it, also within
    /// its lines. A change touches it when it replaces some of it or inserts text within it. Then the comment is
    /// outdated, and it belongs after the line of the last character that the first such change put in its place.
    ///
    /// The changes must compare lines without their line endings, as [`str::lines`] returns them. Changes that report
    /// a change of only the ending of a line, such as a line that gained the final line feed, make the comments on that
    /// line feed outdated.
    pub fn locate(
        &self,
        from: &TextVersion,
        to: &TextVersion,
        text: &[&str],
        changes: &[TextChange],
    ) -> Option<Location> {
        if *to == self.version {
            return Some(Location::SameVersion);
        }
        if *from != self.version {
            return None;
        }

        let Range { start, end } = self.range;
        // The last change before the anchored text, which decides where the text moves.
        let mut before = None;
        for change in changes {
            let touches = if change.old.is_empty() {
                start < change.old.start && change.old.start < end
            } else {
                change.old.start < end && start < change.old.end
            };
            if touches {
                return Some(Location::Outdated {
                    after: change.new.end.line_before(),
                });
            }
            if change.old.start >= end {
                break;
            }

            before = Some(change);
        }

        // A position on the line where that change ends keeps its distance from the change's end, and a position on a
        // later line keeps its byte and moves by as many lines as the changes added before it.
        let moved = |position: TextPosition| match before {
            Some(change) if change.old.end.line == position.line => TextPosition {
                line: change.new.end.line,
                byte: change.new.end.byte + (position.byte - change.old.end.byte),
            },
            Some(change) => {
                let index = position.line.index() - change.old.end.line.index() + change.new.end.line.index();

                TextPosition {
                    line: LineNumber::from_index(index),
                    byte: position.byte,
                }
            }
            None => position,
        };
        let range = moved(start)..moved(end);
        let last_line = range.end.line_before().unwrap_or(range.start.line);
        let lines = text.get(range.start.line.index() as usize..=last_line.index() as usize);

        // The anchor's lines disagree with `text` only when they don't come from the anchor's version of the text.
        Some(
            match lines.and_then(|lines| Self::new(to.clone(), range, lines.iter().copied()).ok()) {
                Some(anchor) => Location::Moved(anchor),
                None => self.outdated_in(text),
            },
        )
    }

    /// Where the anchored text is in `text`, the lines of the version `to` of the text, when the app can't get the
    /// anchor's own version back to diff it, for example because the repository no longer has it.
    ///
    /// When `text` holds the anchor's lines exactly once, the anchored text is at the same positions in them. Otherwise
    /// the comment is outdated.
    pub fn locate_without_diff(&self, to: &TextVersion, text: &[&str]) -> Location {
        if *to == self.version {
            return Location::SameVersion;
        }

        let line_count = (self.last_line().get() - self.range.start.line.get()) as usize + 1;
        let found = text
            .windows(line_count)
            .positions(|window| window.iter().copied().eq(self.lines.split_terminator('\n')))
            .exactly_one();
        let Ok(found) = found else {
            return self.outdated_in(text);
        };
        let found = u32::try_from(found).expect("a text has fewer lines than `LineNumber` can count");
        let moved = |position: TextPosition| TextPosition {
            line: LineNumber::from_index(position.line.index() - self.range.start.line.index() + found),
            byte: position.byte,
        };

        Location::Moved(Self {
            version: to.clone(),
            range: moved(self.range.start)..moved(self.range.end),
            lines: self.lines.clone(),
        })
    }

    /// The line `line` of the text without its line feed, if the anchor holds it.
    fn line(&self, line: LineNumber) -> Option<&str> {
        let index = line.index().checked_sub(self.range.start.line.index())?;

        self.lines.split_terminator('\n').nth(index as usize)
    }

    /// The location of the comment when the anchored text isn't in `text`, the lines of another version: after the
    /// anchor's last line, or after the end of `text` if `text` is shorter.
    fn outdated_in(&self, text: &[&str]) -> Location {
        let lines_above = text.len().min(self.last_line().get() as usize);

        // The comment goes under the last of the lines above it, whose index is one less than their number.
        Location::Outdated {
            after: lines_above
                .checked_sub(1)
                .map(|index| LineNumber::from_index(index as u32)),
        }
    }
}

/// A version of a text, as the app identifies it: the content ID of a version of a file, or the whole text of a
/// description, which has no content ID. The app uses it to get the anchor's version of the text back, to diff it
/// against a newer version.
#[derive(Clone, Debug, PartialEq, Eq, Hash, AsRef, From)]
#[as_ref([u8])]
pub struct TextVersion(Box<[u8]>);

impl TextVersion {
    /// Wraps `bytes`, which identify a version of a text as the app chooses. Any bytes are valid, because only the app
    /// knows what they mean.
    pub fn new(bytes: impl Into<Box<[u8]>>) -> Self {
        Self(bytes.into())
    }
}

/// Why a range and its lines can't make an anchor.
#[derive(Debug, thiserror::Error)]
pub enum AnchorError {
    #[error("The range holds no text")]
    Empty,

    #[error("The anchor got {actual} lines, but its range covers {expected}")]
    LineCount { expected: usize, actual: usize },

    #[error("Line {line} contains a line feed, so it isn't a line that `str::lines` returns")]
    LineFeed { line: LineNumber },

    #[error("Byte {byte} isn't a character boundary in line {line}")]
    NotCharBoundary { line: LineNumber, byte: usize },
}

/// Where a comment belongs in a version of the text that its anchor was placed in.
#[derive(Clone, Debug)]
pub enum Location {
    /// The version is the anchor's own, so the comment stays where it is.
    SameVersion,

    /// The anchored text is unchanged in the new version, where it has this anchor, which holds the new version, the
    /// text's range in it and the lines that hold it there.
    Moved(Anchor),

    /// The anchored text changed, so the comment is outdated. It belongs after the line `after` of the new version, or
    /// at its start when `after` is `None`. The comment keeps its anchor, which still refers to the version that it was
    /// written on.
    Outdated { after: Option<LineNumber> },
}
