use std::{collections::HashMap, fmt};

use itertools::Itertools;
use model::{ChangeId, Side};

use crate::{Anchor, Comment, CommentTarget, in_stack_order};

#[cfg(test)]
mod tests;

/// Comments as Markdown, for the user to hand to the agent. Its [`Display`](fmt::Display) impl writes the text.
///
/// Each range of commits gets a level-1 heading: one commit with its change ID, and several commits with the change IDs
/// of their ends and their number. Each comment gets a level-2 heading that says what it refers to, which names, among
/// others:
///
/// - The commit of a description in a range of several commits.
/// - A directory, by its path with a `/`.
/// - Text of a file, by its path and its place: whole lines, such as `src/x.rs:41-43`, or for text within lines, such
///   as a token, the line and the column where the text starts, counted in characters from 1, such as `src/x.rs:41:9`.
///
/// A comment on a description also quotes the text as it was when the comment was written. The heading of an outdated
/// comment gives the original location and text. A comment on multiple targets lists their locations before its
/// body. The comments come in the order of [`in_stack_order`].
///
/// ````markdown
/// # Review of kxqzvrmn
///
/// ## Description
///
/// > Mark hunks reviewed by content, so that rewrites
/// > reset only the hunks that changed.
///
/// Say why not by position.
///
/// ## src/review/mark.rs:41-43
///
/// Shouldn't this wrap around at the end?
/// ````
#[derive(Clone, Debug)]
pub struct Markdown<'a> {
    /// The position of each commit of the stack, newest first.
    stack: HashMap<&'a ChangeId, usize, foldhash::fast::RandomState>,

    /// The comments in output order, with the location and status of each target.
    comments: Vec<(&'a Comment, Vec<MarkdownTarget<'a>>)>,
}

/// The location to show for a target in the Markdown.
#[derive(Clone, Copy, Debug)]
pub struct MarkdownTarget<'a> {
    pub target: &'a CommentTarget,
    pub outdated: bool,
}

impl<'a> Markdown<'a> {
    /// The Markdown of `comments`. `stack` holds the commits under review, newest first, and gives the headings the
    /// numbers of commits. Comments on ranges with an end that isn't in `stack` come last. `position` orders the
    /// comments on text, as for [`in_stack_order`], and `target` gives the location and status of each target.
    pub fn new<P: Ord>(
        stack: &[&'a ChangeId],
        comments: impl IntoIterator<Item = &'a Comment>,
        position: impl Fn(&Comment) -> P,
        target: impl Fn(&'a Comment, usize) -> MarkdownTarget<'a>,
    ) -> Self {
        let comments = in_stack_order(stack.iter().copied(), comments, position);

        Self {
            stack: (0..)
                .zip(stack.iter().copied())
                .map(|(position, change)| (change, position))
                .collect(),
            comments: comments
                .into_iter()
                .map(|comment| {
                    (
                        comment,
                        (0..comment.targets.len()).map(|index| target(comment, index)).collect(),
                    )
                })
                .collect(),
        }
    }
}

impl fmt::Display for Markdown<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let ranges = self.comments.iter().chunk_by(|(comment, _)| &comment.commits);

        for (index, (commits, comments)) in ranges.into_iter().enumerate() {
            if index > 0 {
                writeln!(f)?;
            }

            let newest = self.stack.get(commits.newest());

            if commits.is_one() {
                let id = short(commits.newest());

                match newest {
                    Some(_) => writeln!(f, "# Review of {id}")?,
                    None => writeln!(f, "# Review of {id} (not in the stack)")?,
                }
            } else {
                write!(
                    f,
                    "# Review of {}..{}",
                    short(commits.oldest()),
                    short(commits.newest())
                )?;

                match newest.zip(self.stack.get(commits.oldest())) {
                    Some((newest, oldest)) => writeln!(f, " ({} commits)", oldest.abs_diff(*newest) + 1)?,
                    None => writeln!(f, " (not in the stack)")?,
                }
            }

            for (comment, targets) in comments {
                writeln!(f)?;

                if let [target] = targets.as_slice() {
                    write!(f, "## ")?;
                    target.write_location(f, commits.is_one())?;
                    writeln!(f, "\n")?;
                    match target.target {
                        CommentTarget::Description { anchor, .. } => write_snippet(f, anchor)?,
                        CommentTarget::Text { anchor, .. } if target.outdated => write_snippet(f, anchor)?,
                        _ => {}
                    }
                } else {
                    writeln!(f, "## Comment on {} locations\n", targets.len())?;
                    for target in targets {
                        write!(f, "- ")?;
                        target.write_location(f, commits.is_one())?;
                        writeln!(f)?;
                        if target.outdated
                            && let Some(anchor) = target.target.anchor()
                        {
                            let mut lines = anchor.snippet();
                            for line in lines.by_ref().take(3) {
                                writeln!(f, "  > {line}")?;
                            }
                            if lines.next().is_some() {
                                writeln!(f, "  > …")?;
                            }
                        }
                    }
                    writeln!(f)?;
                }

                writeln!(f, "{}", comment.body)?;
            }
        }

        Ok(())
    }
}

impl MarkdownTarget<'_> {
    fn write_location(&self, f: &mut fmt::Formatter<'_>, one_commit: bool) -> fmt::Result {
        match self.target {
            CommentTarget::Commits if one_commit => write!(f, "Commit"),
            CommentTarget::Commits => write!(f, "Commits"),
            CommentTarget::Description { change, anchor, .. } => {
                write!(f, "Description")?;
                if !one_commit {
                    write!(f, " of {}", short(change))?;
                }
                if self.outdated {
                    write!(f, " (outdated, originally {})", PlaceInWords(anchor))?;
                }

                Ok(())
            }
            CommentTarget::Directory(path) => write!(f, "{}/", Escaped(path.as_ref())),
            CommentTarget::File { path } => write!(f, "{}", Escaped(path.as_ref())),
            CommentTarget::Text { path, side, anchor, .. } => {
                let path = Escaped(path.as_ref());
                if self.outdated {
                    let removed = if *side == Side::Old { "removed text, " } else { "" };
                    write!(f, "{path} ({removed}outdated, originally {})", PlaceInWords(anchor))
                } else {
                    write!(f, "{path}:{}", Place(anchor))?;
                    if *side == Side::Old {
                        write!(f, " (removed text)")?;
                    }

                    Ok(())
                }
            }
        }
    }
}

fn write_snippet(f: &mut fmt::Formatter<'_>, anchor: &Anchor) -> fmt::Result {
    for line in anchor.snippet() {
        if line.is_empty() {
            writeln!(f, ">")?;
        } else {
            writeln!(f, "> {line}")?;
        }
    }

    writeln!(f)
}

/// The place of an anchored text, as a heading names it after the path: its lines, such as `9` or `9-11`, or for text
/// within lines, the line and the column where it starts, such as `9:5`.
struct Place<'a>(&'a Anchor);

impl fmt::Display for Place<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (first, last) = (self.0.range().start.line, self.0.last_line());

        match (self.0.is_whole_lines(), first == last) {
            (true, true) => write!(f, "{first}"),
            (true, false) => write!(f, "{first}-{last}"),
            (false, _) => write!(f, "{first}:{}", self.0.column()),
        }
    }
}

/// The place of an anchored text as words, such as `line 9`, `lines 9-11` or `line 9, column 5`.
struct PlaceInWords<'a>(&'a Anchor);

impl fmt::Display for PlaceInWords<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (first, last) = (self.0.range().start.line, self.0.last_line());

        match (self.0.is_whole_lines(), first == last) {
            (true, true) => write!(f, "line {first}"),
            (true, false) => write!(f, "lines {first}-{last}"),
            (false, _) => write!(f, "line {first}, column {}", self.0.column()),
        }
    }
}

/// Text with its control characters escaped, such as a line feed as `\n`, so that a path that the agent chose can't
/// add lines, such as headings, to the Markdown.
struct Escaped<'a>(&'a str);

impl fmt::Display for Escaped<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for char in self.0.chars() {
            if char.is_control() {
                write!(f, "{}", char.escape_default())?;
            } else {
                write!(f, "{char}")?;
            }
        }

        Ok(())
    }
}

impl Anchor {
    /// The column where the anchored text starts, counted in characters from 1, as editors and compilers count it.
    fn column(&self) -> usize {
        let first_line = self.lines().split('\n').next().unwrap_or_default();

        first_line[..self.range().start.byte].chars().count() + 1
    }
}

/// The first characters of `change`, which name it in the headings.
fn short(change: &ChangeId) -> &str {
    let id: &str = change.as_ref();

    id.get(..8).unwrap_or(id)
}
