use std::{collections::HashMap, fmt, path::Path};

use itertools::Itertools;
use model::{ChangeId, RepoPath, Side};

use crate::{Anchor, Comment, CommentTarget, in_stack_order};

#[cfg(test)]
mod tests;

/// Comments as Markdown, for the user to hand to the agent. Its [`Display`](fmt::Display) impl writes the text.
///
/// Each range of commits gets a level-1 heading: one commit with its change ID and title, and several commits with the
/// change IDs of their ends and their number. Each comment gets a level-2 heading that says what it refers to, which
/// names, among others:
///
/// - The commit of a description in a range of several commits.
/// - A directory, by its path with a `/`.
/// - Text of a file, by its path and its place: whole lines, such as `src/x.rs:41-43`, or for text within lines, such
///   as a token, the line and the column where the text starts, counted in characters from 1, such as `src/x.rs:41:9`.
///
/// A comment on text also shows the text as it was when the comment was written: the text of a description as a quote,
/// and the text of a file as a code block whose language comes from the file's extension. The heading of an outdated
/// comment says that its lines changed, and gives the place that the comment was written on, because the comment has
/// no current place. A comment that the user sent before ends with a note that says so. The comments come in the order
/// of [`in_stack_order`]. For example:
///
/// ````markdown
/// # Review of kxqzvrmn "wip: fix cursor"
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
/// ```rust
/// fn advance(&mut self) {
///     self.cursor = self.next_unreviewed();
/// }
/// ```
///
/// Shouldn't this wrap around at the end?
/// ````
#[derive(Clone, Debug)]
pub struct Markdown<'a> {
    /// The position of each commit of the stack, newest first, and its description.
    stack: HashMap<&'a ChangeId, (usize, &'a str), foldhash::fast::RandomState>,

    /// The comments, in the order that the Markdown lists them, each with whether it is outdated.
    comments: Vec<(&'a Comment, bool)>,
}

impl<'a> Markdown<'a> {
    /// The Markdown of `comments`. `stack` holds the commits under review, newest first, and gives the headings their
    /// titles and the numbers of commits. Comments on ranges with an end that isn't in `stack` come last. `position`
    /// orders the comments on text, as for [`in_stack_order`], and `is_outdated` says which comments on text are
    /// outdated.
    pub fn new<P: Ord>(
        stack: &[StackCommit<'a>],
        comments: impl IntoIterator<Item = &'a Comment>,
        position: impl Fn(&Comment) -> P,
        is_outdated: impl Fn(&Comment) -> bool,
    ) -> Self {
        let comments = in_stack_order(stack.iter().map(|commit| commit.change), comments, position);

        Self {
            stack: (0..)
                .zip(stack)
                .map(|(position, commit)| (commit.change, (position, commit.description)))
                .collect(),
            comments: comments
                .into_iter()
                .map(|comment| (comment, is_outdated(comment)))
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
                match newest.map(|(_, description)| description.lines().next().unwrap_or_default()) {
                    Some("") => writeln!(f, "# Review of {id} (no description set)")?,
                    Some(title) => writeln!(f, "# Review of {id} \"{}\"", Escaped(title))?,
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
                    Some(((newest, _), (oldest, _))) => writeln!(f, " ({} commits)", oldest.abs_diff(*newest) + 1)?,
                    None => writeln!(f, " (not in the stack)")?,
                }
            }

            for &(comment, outdated) in comments {
                writeln!(f)?;

                match &comment.target {
                    CommentTarget::Commits if commits.is_one() => writeln!(f, "## Commit\n")?,
                    CommentTarget::Commits => writeln!(f, "## Commits\n")?,
                    CommentTarget::Description { change, anchor, .. } => {
                        write!(f, "## Description")?;
                        if !commits.is_one() {
                            write!(f, " of {}", short(change))?;
                        }
                        if outdated {
                            write!(f, " (lines changed, was {})", PlaceInWords(anchor))?;
                        }
                        writeln!(f, "\n")?;
                        for line in anchor.snippet() {
                            if line.is_empty() {
                                writeln!(f, ">")?;
                            } else {
                                writeln!(f, "> {line}")?;
                            }
                        }
                        writeln!(f)?;
                    }
                    CommentTarget::Directory(path) => {
                        writeln!(f, "## {}/\n", Escaped(path.as_ref()))?;
                    }
                    CommentTarget::File { path, .. } => writeln!(f, "## {}\n", Escaped(path.as_ref()))?,
                    CommentTarget::Text { path, side, anchor, .. } => {
                        let heading = Escaped(path.as_ref());
                        let removed = if *side == Side::Old { "removed text, " } else { "" };
                        if outdated {
                            writeln!(
                                f,
                                "## {heading} ({removed}lines changed, was {})\n",
                                PlaceInWords(anchor)
                            )?;
                        } else {
                            write!(f, "## {heading}:{}", Place(anchor))?;
                            if *side == Side::Old {
                                write!(f, " (removed text)")?;
                            }
                            writeln!(f, "\n")?;
                        }

                        // The fence must be longer than any run of backticks in the snippet, or it would end there.
                        let backticks = anchor
                            .snippet()
                            .flat_map(|line| line.split(|char| char != '`'))
                            .map(str::len)
                            .max()
                            .unwrap_or(0);
                        let fence_len = (backticks + 1).max(3);

                        writeln!(f, "{:`<fence_len$}{}", "", language(path).unwrap_or_default())?;
                        for line in anchor.snippet() {
                            writeln!(f, "{line}")?;
                        }
                        writeln!(f, "{:`<fence_len$}\n", "")?;
                    }
                }

                writeln!(f, "{}", comment.body)?;
                if comment.sent {
                    writeln!(f, "\n(Sent in an earlier review.)")?;
                }
            }
        }

        Ok(())
    }
}

/// A commit of the stack, which the Markdown names in the heading of its comments.
#[derive(Clone, Copy, Debug)]
pub struct StackCommit<'a> {
    pub change: &'a ChangeId,

    /// The commit's current description, whose first line is its title.
    pub description: &'a str,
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

/// Text with its control characters escaped, such as a line feed as `\n`, so that a path or a title that the agent
/// chose can't add lines, such as headings, to the Markdown.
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

/// The language of a code block that shows the file at `path`: the name that Markdown renderers know for the file's
/// extension, or the extension itself if it is a single word, or `None` for a file without such an extension.
fn language(path: &RepoPath) -> Option<&str> {
    let extension = Path::new(path.as_ref()).extension()?.to_str()?;

    Some(match extension {
        "bash" | "sh" => "bash",
        "c" | "h" => "c",
        "cc" | "cpp" | "cxx" | "hh" | "hpp" => "cpp",
        "cs" => "csharp",
        "ex" | "exs" => "elixir",
        "hs" => "haskell",
        "js" | "cjs" | "mjs" => "javascript",
        "kt" | "kts" => "kotlin",
        "md" => "markdown",
        "ml" | "mli" => "ocaml",
        "py" => "python",
        "rb" => "ruby",
        "rs" => "rust",
        "ts" | "cts" | "mts" => "typescript",
        "yml" => "yaml",
        // A language is one word for the renderers, so an extension with other characters would garble the fence.
        extension
            if extension
                .chars()
                .all(|char| char.is_ascii_alphanumeric() || matches!(char, '+' | '-' | '_')) =>
        {
            extension
        }
        _ => return None,
    })
}
