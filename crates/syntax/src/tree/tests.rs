use std::{
    assert_matches,
    fmt::Write,
    iter,
    ops::Range,
    sync::{
        Arc, LazyLock,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use gix_imara_diff::{Algorithm, Diff, InternedInput};
use indoc::indoc;
use itertools::Itertools;
use proptest::{collection::vec, prelude::*, sample::Index};
use rstest::rstest;
use tree_house_bindings::Point;

use crate::{Edit, Language, Node, ParseError, Tree, tree::input_edits};

fn far_deadline() -> Instant {
    Instant::now() + Duration::from_secs(600)
}

/// A Rust file that takes tens of milliseconds to parse.
fn large_rust_file() -> Arc<str> {
    "fn f() { let x = [1, 2, 3]; }\n".repeat(20_000).into()
}

#[rstest]
#[case::deadline_already_passed(Duration::ZERO)]
#[case::deadline_passes_during_the_parse(Duration::from_millis(1))]
fn a_parse_past_its_deadline_fails(#[case] budget: Duration) {
    let not_cancelled = AtomicBool::new(false);
    // The first parse of a language compiles its queries, which would use up the budget before the parse starts.
    let small = Tree::parse(Language::Rust, "fn f() {}\n".into(), far_deadline(), &not_cancelled).unwrap();

    let deadline = Instant::now() + budget;
    let parse = Tree::parse(Language::Rust, large_rust_file(), deadline, &not_cancelled);
    let edit = Edit {
        old: 0..small.text().len(),
        new: 0..large_rust_file().len(),
    };
    let reparse = small.reparse(large_rust_file(), &[edit], deadline, &not_cancelled);

    assert_eq!(parse.err(), Some(ParseError::Timeout));
    assert_eq!(reparse.err(), Some(ParseError::Timeout));
}

#[test]
fn a_cancelled_parse_fails() {
    let small = Tree::parse(
        Language::Rust,
        "fn f() {}\n".into(),
        far_deadline(),
        &AtomicBool::new(false),
    )
    .unwrap();
    let cancelled = AtomicBool::new(true);

    let parse = Tree::parse(Language::Rust, large_rust_file(), far_deadline(), &cancelled);
    let edit = Edit {
        old: 0..small.text().len(),
        new: 0..large_rust_file().len(),
    };
    let reparse = small.reparse(large_rust_file(), &[edit], far_deadline(), &cancelled);

    assert_eq!(parse.err(), Some(ParseError::Cancelled));
    assert_eq!(reparse.err(), Some(ParseError::Cancelled));
}

/// The queries can take much longer than tree-sitter's parse, so they stop at the deadline and the cancellation too.
/// The injections query of this Nix file takes a few hundred milliseconds, because a comment, which isn't valid Nix,
/// sits between its bindings. Deadlines and cancellations at every 50 ms of the parse stop it within 50 ms.
#[test]
fn queries_stop_at_the_deadline_and_the_cancellation() {
    const STEP: Duration = Duration::from_millis(50);
    const LATENESS: Duration = Duration::from_millis(50);

    let package = |index| {
        format!(
            "  pkg{index} = mkDerivation {{\n    buildPhase = ''\n      echo ${{toString {index}}}\n    '';\n  }};\n"
        )
    };
    let text: Arc<str> = iter::once("{\n".to_owned())
        .chain((0..250).map(package))
        .chain(iter::once("// x\n".to_owned()))
        .chain((250..500).map(package))
        .chain(iter::once("}\n".to_owned()))
        .collect::<String>()
        .into();
    let not_cancelled = AtomicBool::new(false);
    Language::load_all();
    let start = Instant::now();
    Tree::parse(Language::Nix, text.clone(), far_deadline(), &not_cancelled).unwrap();
    let whole_parse = start.elapsed();

    // A later parse can be faster than the one timed above, so the budgets stay below four fifths of its time. The
    // parse with the deadline and the cancelled one run at the same time, which halves the test's time.
    let mut budget = STEP;
    while budget < whole_parse * 4 / 5 {
        let cancel = AtomicBool::new(false);
        let ((past_deadline, past_deadline_after), (cancelled, cancelled_after)) = thread::scope(|scope| {
            let past_deadline = scope.spawn(|| {
                let start = Instant::now();
                let parse = Tree::parse(Language::Nix, text.clone(), start + budget, &not_cancelled);

                (parse, start.elapsed())
            });
            let start = Instant::now();
            scope.spawn(|| {
                thread::sleep(budget);
                cancel.store(true, Ordering::Relaxed);
            });
            let cancelled = Tree::parse(Language::Nix, text.clone(), far_deadline(), &cancel);
            let cancelled_after = start.elapsed();

            (
                past_deadline.join().expect("the parse doesn't panic"),
                (cancelled, cancelled_after),
            )
        });

        assert_eq!(
            past_deadline.err(),
            Some(ParseError::Timeout),
            "a deadline after {budget:?}"
        );
        assert!(
            past_deadline_after < budget + LATENESS,
            "a deadline after {budget:?}: {past_deadline_after:?}"
        );
        assert_eq!(
            cancelled.err(),
            Some(ParseError::Cancelled),
            "a cancellation after {budget:?}"
        );
        assert!(
            cancelled_after < budget + LATENESS,
            "a cancellation after {budget:?}: {cancelled_after:?}"
        );
        budget += STEP;
    }
}

/// An edit of a tree takes as long as the tree is deep, so a reparse after many edits of a deep tree would take
/// seconds, here for a sum of 10,000 terms with every other term changed. It takes about as long as a parse from
/// scratch instead, and stops at deadlines and cancellations during the edits.
#[test]
fn a_reparse_after_many_edits_of_a_deep_tree_takes_about_as_long_as_a_parse() {
    const LATENESS: Duration = Duration::from_millis(50);

    // Every other term is `a` in the old text and `b` in the new one, and each such letter is an edit.
    let mut old = String::from("fn run() -> u32 {\n    a0\n");
    let mut edits = Vec::new();
    for index in 1..10_000 {
        if index % 2 == 0 {
            let at = old.len() + "    + ".len();
            edits.push(Edit {
                old: at..at + 1,
                new: at..at + 1,
            });
        }

        writeln!(old, "    + a{index}").expect("writing to a `String` succeeds");
    }

    old.push_str("}\n");

    let mut new = old.clone().into_bytes();
    for edit in &edits {
        new[edit.new.start] = b'b';
    }

    let new = String::from_utf8(new).expect("the new text is ASCII");
    let not_cancelled = AtomicBool::new(false);
    let tree = Tree::parse(Language::Rust, old.into(), far_deadline(), &not_cancelled).unwrap();
    let new: Arc<str> = new.into();

    let start = Instant::now();
    let reparsed = tree.reparse(new.clone(), &edits, far_deadline(), &not_cancelled);
    assert!(reparsed.is_ok());
    assert!(start.elapsed() < Duration::from_secs(1), "{:?}", start.elapsed());

    for budget in (0..20).map(Duration::from_millis) {
        let start = Instant::now();
        let past_deadline = tree.reparse(new.clone(), &edits, start + budget, &not_cancelled);
        assert_matches!(
            past_deadline,
            Ok(_) | Err(ParseError::Timeout),
            "a deadline after {budget:?}"
        );
        assert!(
            start.elapsed() < budget + LATENESS,
            "a deadline after {budget:?}: {:?}",
            start.elapsed()
        );
    }

    let cancelled = tree.reparse(new, &edits, far_deadline(), &AtomicBool::new(true));
    assert_eq!(cancelled.err(), Some(ParseError::Cancelled));
}

/// Each case lists the start, the old end and the new end of each edit, as rows from 0 and columns in bytes. The
/// positions are those of the old text, as if no earlier edit had changed it.
#[rstest]
#[case::within_a_line(
    "let x = 1;\n",
    "let xy = 1;\n",
    vec![Edit { old: 4..5, new: 4..6 }],
    vec![[(0, 4), (0, 5), (0, 6)]],
)]
#[case::across_lines(
    "a\nb\nc\n",
    "a\nx\ny\nz\nc\n",
    vec![Edit { old: 2..4, new: 2..8 }],
    vec![[(1, 0), (2, 0), (4, 0)]],
)]
#[case::after_an_edit_that_adds_lines(
    "a\nbé\nc\n",
    "a\nx\ny\nbé\nc!\n",
    vec![Edit { old: 2..2, new: 2..6 }, Edit { old: 7..7, new: 11..12 }],
    vec![[(1, 0), (1, 0), (3, 0)], [(2, 1), (2, 1), (2, 2)]],
)]
#[case::inside_a_character("é\n", "è\n", vec![Edit { old: 1..2, new: 1..2 }], vec![[(0, 1), (0, 2), (0, 2)]])]
#[case::insertion_at_the_start_replaces_the_first_character(
    "éa\n",
    "x\néa\n",
    vec![Edit { old: 0..0, new: 0..2 }],
    vec![[(0, 0), (0, 2), (1, 2)]],
)]
fn edits_convert_to_tree_sitter_positions_in_the_old_text(
    #[case] old: &str,
    #[case] new: &str,
    #[case] edits: Vec<Edit>,
    #[case] expected: Vec<[(u32, u32); 3]>,
) {
    let point = |point: Point| (point.row, point.col);

    let points = input_edits(old, new, &edits)
        .iter()
        .map(|edit| [edit.start_point, edit.old_end_point, edit.new_end_point].map(point))
        .collect_vec();

    assert_eq!(points, expected);
}

/// A reparse reuses the unchanged nodes of the old tree, even after an insertion at the start of the text. tree-sitter
/// shares those nodes between the trees, so they keep their IDs. The property test checks that the reparsed tree is
/// the right one.
#[rstest]
#[case::insertion_at_the_start(0)]
#[case::insertion_on_the_second_line(10)]
fn a_reparse_reuses_the_unchanged_nodes(#[case] at: usize) {
    let old = "fn a() {}\nfn b() {}\nfn c() {}\n";
    let new: Arc<str> = format!("{}// x\n{}", &old[..at], &old[at..]).into();
    let edit = Edit {
        old: at..at,
        new: at..at + 5,
    };
    let tree = Tree::parse(Language::Rust, old.into(), far_deadline(), &AtomicBool::new(false)).unwrap();
    let last_item_id = |tree: &Tree| {
        let root = tree.syntax.tree().root_node();

        root.child(root.child_count() - 1).unwrap().id()
    };

    let reparsed = tree
        .reparse(new, &[edit], far_deadline(), &AtomicBool::new(false))
        .unwrap();

    assert_eq!(last_item_id(&reparsed), last_item_id(&tree));
}

/// The grammars are recent enough for the newest syntax of their languages. Nix's pipe operators can't be mixed in one
/// expression.
#[rstest]
#[case::nix_pipe_operators(Language::Nix, "x |> f |> g\n")]
#[case::nix_reverse_pipe_operators(Language::Nix, "g <| f <| x\n")]
#[case::rust_let_chains(Language::Rust, "fn f() { if let Some(x) = a && x > 1 {} }\n")]
#[case::rust_async_closures(Language::Rust, "fn f() { let g = async |x: u32| x + 1; }\n")]
#[case::rust_gen_blocks(Language::Rust, "fn f() { let g = gen { yield 1; }; }\n")]
#[case::typescript_satisfies(Language::TypeScript, "const x = { a: 1 } satisfies Record<string, number>;\n")]
#[case::typescript_decorators(Language::TypeScript, "@Component({}) class A { @Input() x: number = 1; }\n")]
fn the_newest_syntax_parses_without_errors(#[case] language: Language, #[case] text: &str) {
    fn has_errors(node: &tree_house_bindings::Node) -> bool {
        node.kind() == "ERROR" || node.is_missing() || node.children().any(|child| has_errors(&child))
    }

    let tree = Tree::parse(language, text.into(), far_deadline(), &AtomicBool::new(false)).unwrap();

    assert!(!has_errors(&tree.syntax.tree().root_node()));
}

/// Pieces of files that stay valid in any order, so that the trees have no errors, whose recovery could differ between
/// a reparse and a parse from scratch. Some differ from each other in a single token. They call no macros, because the
/// queries inject Rust into the arguments of macros, which aren't valid Rust files.
static RUST_ITEMS: LazyLock<[String; 12]> = LazyLock::new(|| {
    [
        indoc! {"
            fn a() {
                let x = 1;
            }
        "}
        .to_owned(),
        indoc! {"
            fn a() {
                let x = 2;
            }
        "}
        .to_owned(),
        indoc! {"
            struct S {
                field: u32,
            }
        "}
        .to_owned(),
        indoc! {"
            /// Docs with `code`.
            fn b(x: u32) -> u32 {
                x + 1
            }
        "}
        .to_owned(),
        indoc! {"
            macro_rules! m {
                () => {};
            }
        "}
        .to_owned(),
        "const C: &str = \"text\";\n".to_owned(),
        indoc! {"
            impl S {
                fn new() -> Self {
                    Self { field: 0 }
                }
            }
        "}
        .to_owned(),
        "// A comment.\n".to_owned(),
        "\n".to_owned(),
        indoc! {r#"
            fn c() {
                print("{}", [1, 2]);
            }
        "#}
        .to_owned(),
        format!("fn long() {{\n{}}}\n", "    let x = 1;\n".repeat(80)),
        format!(
            "fn long() {{\n{}    let x = 2;\n{}}}\n",
            "    let x = 1;\n".repeat(40),
            "    let x = 1;\n".repeat(39)
        ),
    ]
});

/// Pieces of Markdown files, whose code blocks inject other languages. Two are code blocks of more than 1 KB, which
/// differ in a line and in their closing fence, so that a reparse keeps their injection where an edit only touches a
/// part of it.
static MARKDOWN_ITEMS: LazyLock<[String; 12]> = LazyLock::new(|| {
    let line = "fn f() { let x = 1; }\n";
    [
        "# Title\n\n".to_owned(),
        "Some *emphasis* and `code`.\n\n".to_owned(),
        indoc! {r#"
            ```rust
            fn main() {
                print("hi");
            }
            ```

        "#}
        .to_owned(),
        indoc! {"
            ```rust
            fn main() {}
            ```

        "}
        .to_owned(),
        indoc! {r#"
            ```toml
            [package]
            name = "x"
            ```

        "#}
        .to_owned(),
        indoc! {"
            ```sh
            echo hi | wc -l
            ```

        "}
        .to_owned(),
        "- item one\n- item **two**\n\n".to_owned(),
        indoc! {"
            > quoted [link](https://example.com)
            > ```js
            > let x = 1;
            > ```

        "}
        .to_owned(),
        indoc! {"
            ```
            plain
            ```

        "}
        .to_owned(),
        "Paragraph\nwith two lines.\n\n".to_owned(),
        format!("```rust\n{}```\n\n", line.repeat(60)),
        format!("```rust\n{}fn g() {{}}\n{}````\n\n", line.repeat(30), line.repeat(29)),
    ]
});

/// A change to the list of items of a file.
#[derive(Clone, Debug)]
enum Change {
    Insert { at: Index, item: usize },
    Remove { at: Index },
    Replace { at: Index, item: usize },
}

fn change() -> impl Strategy<Value = Change> {
    prop_oneof![
        (any::<Index>(), 0..12usize).prop_map(|(at, item)| Change::Insert { at, item }),
        any::<Index>().prop_map(|at| Change::Remove { at }),
        (any::<Index>(), 0..12usize).prop_map(|(at, item)| Change::Replace { at, item }),
    ]
}

impl Change {
    fn apply(&self, items: &mut Vec<usize>) {
        match *self {
            Self::Insert { ref at, item } => items.insert(at.index(items.len() + 1), item),
            Self::Remove { ref at } if !items.is_empty() => {
                items.remove(at.index(items.len()));
            }
            Self::Replace { ref at, item } if !items.is_empty() => {
                let at = at.index(items.len());
                items[at] = item;
            }
            Self::Remove { .. } | Self::Replace { .. } => {}
        }
    }
}

/// The edits from `old` to `new`: the hunks of a line diff, as the app computes them, or with `precise`, each hunk
/// without the bytes at its start and end that didn't change.
fn edits(old: &str, new: &str, precise: bool) -> Vec<Edit> {
    // The texts end with a newline, so the offsets of the line starts end with the length of the text.
    let line_starts = |text: &str| {
        iter::once(0)
            .chain(text.match_indices('\n').map(|(newline, _)| newline + 1))
            .collect_vec()
    };
    let (old_lines, new_lines) = (line_starts(old), line_starts(new));
    let input = InternedInput::new(old, new);

    Diff::compute(Algorithm::Histogram, &input)
        .hunks()
        .map(|hunk| {
            let mut old_range = old_lines[hunk.before.start as usize]..old_lines[hunk.before.end as usize];
            let mut new_range = new_lines[hunk.after.start as usize]..new_lines[hunk.after.end as usize];

            if precise {
                let (old_bytes, new_bytes) = (&old.as_bytes()[old_range.clone()], &new.as_bytes()[new_range.clone()]);
                let prefix = iter::zip(old_bytes, new_bytes).take_while(|(a, b)| a == b).count();
                let suffix = iter::zip(old_bytes[prefix..].iter().rev(), new_bytes[prefix..].iter().rev())
                    .take_while(|(a, b)| a == b)
                    .count();
                old_range = old_range.start + prefix..old_range.end - suffix;
                new_range = new_range.start + prefix..new_range.end - suffix;
            }

            Edit {
                old: old_range,
                new: new_range,
            }
        })
        .collect()
}

/// The nodes of `tree` in pre-order, each with its depth.
fn nodes(tree: &Tree) -> Vec<(usize, &str, bool, Range<usize>)> {
    fn walk<'tree>(node: Node<'tree>, depth: usize, nodes: &mut Vec<(usize, &'tree str, bool, Range<usize>)>) {
        nodes.push((depth, node.kind(), node.is_named(), node.byte_range()));

        for child in node.children() {
            walk(child, depth + 1, nodes);
        }
    }

    let mut nodes = Vec::new();
    walk(tree.root(), 0, &mut nodes);

    nodes
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// Each step changes the file, reparses it from the previous tree, and compares the result with a parse of the
    /// new text from scratch. Several steps check that a reparsed tree reparses correctly too.
    #[test]
    fn a_reparse_gives_the_tree_and_highlights_of_a_parse_from_scratch(
        (language, items) in prop_oneof![
            Just((Language::Rust, &*RUST_ITEMS)),
            Just((Language::Markdown, &*MARKDOWN_ITEMS)),
        ],
        first in vec(0..12usize, 0..8),
        steps in vec(vec(change(), 1..4), 1..4),
        precise in any::<bool>(),
    ) {
        let text = |indices: &[usize]| -> Arc<str> {
            indices.iter().map(|&index| items[index].as_str()).collect::<String>().into()
        };
        let not_cancelled = AtomicBool::new(false);

        let mut indices = first;
        let mut tree = Tree::parse(language, text(&indices), far_deadline(), &not_cancelled).unwrap();
        for changes in steps {
            for change in &changes {
                change.apply(&mut indices);
            }
            let new_text = text(&indices);
            let edits = edits(tree.text(), &new_text, precise);

            let reparsed = tree.reparse(new_text.clone(), &edits, far_deadline(), &not_cancelled).unwrap();
            let parsed = Tree::parse(language, new_text, far_deadline(), &not_cancelled).unwrap();

            prop_assert_eq!(nodes(&reparsed), nodes(&parsed));
            prop_assert_eq!(
                reparsed.highlights(0..reparsed.text().len()).collect_vec(),
                parsed.highlights(0..parsed.text().len()).collect_vec()
            );
            tree = reparsed;
        }
    }
}

/// A reparse after an edit that only touches a part of a long injection, such as the end of a code block of more than
/// 1 KB, gives the tree of a parse from scratch, with the edits of a line diff or with the bytes that changed.
#[rstest]
#[case::backquote_added_to_the_closing_fence(false, "````\n\ntext\n", true)]
#[case::longer_closing_fence(true, "````\n\ntext\n", false)]
#[case::second_block_after_the_long_one(true, "```\n\n```rust\nfn g() {}\n```\n\ntext\n", false)]
#[case::shorter_block(false, "```\ntext\n", false)]
fn a_reparse_after_an_edit_at_the_end_of_a_long_code_block_gives_the_tree_of_a_parse(
    #[case] full_block: bool,
    #[case] end: &str,
    #[case] precise: bool,
) {
    let line = "fn f() { let x = 1; }\n";
    let old = format!("# T\n\n```rust\n{}```\n\ntext\n", line.repeat(60));
    let new = format!("# T\n\n```rust\n{}{end}", line.repeat(if full_block { 60 } else { 59 }));
    let not_cancelled = AtomicBool::new(false);
    let tree = Tree::parse(Language::Markdown, old.as_str().into(), far_deadline(), &not_cancelled).unwrap();

    let reparsed = tree
        .reparse(
            new.as_str().into(),
            &edits(&old, &new, precise),
            far_deadline(),
            &not_cancelled,
        )
        .unwrap();

    let parsed = Tree::parse(Language::Markdown, new.into(), far_deadline(), &not_cancelled).unwrap();
    assert_eq!(nodes(&reparsed), nodes(&parsed));
}
