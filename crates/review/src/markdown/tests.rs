use std::ops::Range;

use indoc::{formatdoc, indoc};
use itertools::Itertools as _;
use model::{ChangeId, CommitId, LineNumber, RepoPath, Side, TextPosition};
use rstest::rstest;

use crate::{
    Anchor, Body, ChangeRange, Comment, CommentId, CommentTarget, Markdown, StackCommit, TextLevel, TextVersion,
};

fn comment(change: &ChangeId, target: CommentTarget, body: &str) -> Comment {
    Comment {
        id: CommentId::generate(),
        commits: ChangeRange::one(change.clone()),
        written_on: CommitId::new("0".repeat(40)).unwrap(),
        target,
        body: Body::new(body).unwrap(),
        sent: false,
    }
}

/// The position at `byte` of the line `number`.
fn at(number: u32, byte: usize) -> TextPosition {
    TextPosition {
        line: LineNumber::from_index(number - 1),
        byte,
    }
}

/// The whole lines from `first` to `last`.
fn lines(first: u32, last: u32) -> Range<TextPosition> {
    at(first, 0)..at(last + 1, 0)
}

/// An anchor on `range` in `text`.
fn anchor(text: &str, range: Range<TextPosition>) -> Anchor {
    let (first, last) = (range.start.line, range.end.line_before().unwrap());
    let lines = text
        .lines()
        .skip(first.index() as usize)
        .take((last.get() - first.get()) as usize + 1);

    Anchor::new(TextVersion::new(*b"v"), range, lines).unwrap()
}

fn file_text(path: &str, side: Side, text: &str, range: Range<TextPosition>) -> CommentTarget {
    CommentTarget::Text {
        path: RepoPath::new(path).unwrap(),
        side,
        anchor: anchor(text, range),
        level: TextLevel::Line,
    }
}

/// The Markdown of `comments`, ordered by where their anchors start, with the comments in `outdated` outdated.
fn markdown(stack: &[StackCommit<'_>], comments: &[Comment], outdated: &[&Comment]) -> String {
    Markdown::new(
        stack,
        comments,
        |comment| comment.target.anchor().map(|anchor| anchor.range().start),
        |comment| outdated.contains(&comment),
    )
    .to_string()
}

/// The example in the documentation of `Markdown`.
#[test]
fn comments_on_lines_quote_the_description_and_show_code_in_a_code_block() {
    let change = ChangeId::new("kxqzvrmnlpwtsoyukxqzvrmnlpwtsoyu").unwrap();
    let description = indoc! {"
        wip: fix cursor

        Mark hunks reviewed by content, so that rewrites
        reset only the hunks that changed.
    "};
    let file = (1..=40)
        .map(|line| format!("// {line}\n"))
        .chain([indoc! {"
            fn advance(&mut self) {
                self.cursor = self.next_unreviewed();
            }
        "}
        .to_owned()])
        .collect::<String>();
    let comments = [
        comment(
            &change,
            file_text("src/review/mark.rs", Side::New, &file, lines(41, 43)),
            "Shouldn't this wrap around at the end?",
        ),
        comment(
            &change,
            CommentTarget::Description {
                change: change.clone(),
                anchor: anchor(description, lines(3, 4)),
                level: TextLevel::Line,
            },
            "Say why not by position.",
        ),
    ];
    let stack = [StackCommit {
        change: &change,
        description,
    }];

    assert_eq!(
        markdown(&stack, &comments, &[]),
        indoc! {r#"
            # Review of kxqzvrmn "wip: fix cursor"

            ## Description

            > Mark hunks reviewed by content, so that rewrites
            > reset only the hunks that changed.

            Say why not by position.

            ## src/review/mark.rs:41-43

            ```rust
            fn advance(&mut self) {
                self.cursor = self.next_unreviewed();
            }
            ```

            Shouldn't this wrap around at the end?
        "#}
    );
}

#[test]
fn each_range_and_comment_has_a_heading_that_says_what_it_refers_to_and_a_sent_one_a_note() {
    let titled = ChangeId::new("mmmmmmmmyyyyyyyymmmmmmmmyyyyyyyy").unwrap();
    let untitled = ChangeId::new("kkkkkkkkxxxxxxxxkkkkkkkkxxxxxxxx").unwrap();
    let gone = ChangeId::new("ppppppppqqqqqqqqppppppppqqqqqqqq").unwrap();
    let both = |target, body| Comment {
        commits: ChangeRange::new([titled.clone(), untitled.clone()]).unwrap(),
        ..comment(&titled, target, body)
    };
    let comments = [
        both(
            CommentTarget::Description {
                change: titled.clone(),
                anchor: anchor("review: marks\n", lines(1, 1)),
                level: TextLevel::Line,
            },
            "Say why.",
        ),
        both(CommentTarget::Commits, "Squash these."),
        comment(
            &titled,
            CommentTarget::Directory(RepoPath::new("src").unwrap()),
            "Split this module.",
        ),
        comment(&titled, CommentTarget::Commits, "Split this."),
        Comment {
            sent: true,
            ..comment(&titled, CommentTarget::Commits, "And test it.")
        },
        comment(
            &titled,
            CommentTarget::File {
                path: RepoPath::new("src/a.rs").unwrap(),
            },
            "Rename this file.",
        ),
        comment(
            &titled,
            file_text("README", Side::Old, "old\n", lines(1, 1)),
            "Why was this removed?",
        ),
        comment(&untitled, CommentTarget::Commits, "Describe this."),
        comment(&gone, CommentTarget::Commits, "Gone."),
    ];
    let stack = [
        StackCommit {
            change: &titled,
            description: "review: marks\n\nMore.\n",
        },
        StackCommit {
            change: &untitled,
            description: "",
        },
    ];

    assert_eq!(
        markdown(&stack, &comments, &[]),
        indoc! {r#"
            # Review of kkkkkkkk..mmmmmmmm (2 commits)

            ## Commits

            Squash these.

            ## Description of mmmmmmmm

            > review: marks

            Say why.

            # Review of mmmmmmmm "review: marks"

            ## Commit

            Split this.

            ## Commit

            And test it.

            (Sent in an earlier review.)

            ## README:1 (removed text)

            ```
            old
            ```

            Why was this removed?

            ## src/

            Split this module.

            ## src/a.rs

            Rename this file.

            # Review of kkkkkkkk (no description set)

            ## Commit

            Describe this.

            # Review of pppppppp (not in the stack)

            ## Commit

            Gone.
        "#}
    );
}

#[rstest]
#[case::text_within_a_line(
    "src/x.rs",
    "let é = f(a, b);\n",
    at(1, 9)..at(1, 16),
    indoc! {"
        ## src/x.rs:1:9

        ```rust
        f(a, b)
        ```
    "}
)]
#[case::backticks(
    "src/x.rs",
    "/// Returns ```a```.\n",
    lines(1, 1),
    indoc! {"
        ## src/x.rs:1

        ````rust
        /// Returns ```a```.
        ````
    "}
)]
#[case::blank_lines(
    "src/x.rs",
    "a\n\n  b\n",
    lines(1, 3),
    indoc! {"
        ## src/x.rs:1-3

        ```rust
        a

          b
        ```
    "}
)]
#[case::extension_that_is_not_a_word(
    "notes.a b",
    "a\n",
    lines(1, 1),
    indoc! {"
        ## notes.a b:1

        ```
        a
        ```
    "}
)]
fn comments_on_a_files_text_show_the_text_in_a_code_block(
    #[case] path: &str,
    #[case] text: &str,
    #[case] range: Range<TextPosition>,
    #[case] section: &str,
) {
    let change = ChangeId::new("kxqzvrmnlpwtsoyukxqzvrmnlpwtsoyu").unwrap();
    let comments = [comment(&change, file_text(path, Side::New, text, range), "Why?")];
    let stack = [StackCommit {
        change: &change,
        description: "wip",
    }];

    assert_eq!(
        markdown(&stack, &comments, &[]),
        formatdoc! {r#"
            # Review of kxqzvrmn "wip"

            {section}
            Why?
        "#}
    );
}

/// An outdated comment's anchor holds the line numbers of the version that it was written on, which the current version
/// doesn't have, so its heading must not pass them off as current.
#[test]
fn an_outdated_comment_says_that_its_lines_changed_and_which_they_were() {
    let change = ChangeId::new("kxqzvrmnlpwtsoyukxqzvrmnlpwtsoyu").unwrap();
    let text = indoc! {"
        one
        two
        three
    "};
    let comments = [
        comment(
            &change,
            CommentTarget::Description {
                change: change.clone(),
                anchor: anchor(text, lines(2, 2)),
                level: TextLevel::Line,
            },
            "Say why.",
        ),
        comment(&change, file_text("a.rs", Side::New, text, lines(2, 3)), "Why?"),
        comment(&change, file_text("b.rs", Side::Old, text, lines(1, 1)), "Why not?"),
        comment(
            &change,
            file_text("c.rs", Side::New, text, at(2, 1)..at(2, 3)),
            "Rename it.",
        ),
    ];
    let stack = [StackCommit {
        change: &change,
        description: "wip",
    }];

    assert_eq!(
        markdown(&stack, &comments, &comments.iter().collect_vec()),
        indoc! {r#"
            # Review of kxqzvrmn "wip"

            ## Description (lines changed, was line 2)

            > two

            Say why.

            ## a.rs (lines changed, was lines 2-3)

            ```rust
            two
            three
            ```

            Why?

            ## b.rs (removed text, lines changed, was line 1)

            ```rust
            one
            ```

            Why not?

            ## c.rs (lines changed, was line 2, column 2)

            ```rust
            wo
            ```

            Rename it.
        "#}
    );
}

/// The agent chooses the paths and the titles, so control characters in them must not change the structure of the
/// Markdown that the user hands back to it.
#[test]
fn control_characters_in_paths_and_titles_are_escaped() {
    let change = ChangeId::new("kxqzvrmnlpwtsoyukxqzvrmnlpwtsoyu").unwrap();
    let comments = [comment(
        &change,
        CommentTarget::File {
            path: RepoPath::new("a\n# Review of zzzzzzzz \"fake\"\n\n## b.rs").unwrap(),
        },
        "Why?",
    )];
    let stack = [StackCommit {
        change: &change,
        description: "wip\u{1b}[31m red\rcr",
    }];

    assert_eq!(
        markdown(&stack, &comments, &[]),
        indoc! {r#"
            # Review of kxqzvrmn "wip\u{1b}[31m red\rcr"

            ## a\n# Review of zzzzzzzz "fake"\n\n## b.rs

            Why?
        "#}
    );
}
