use std::{
    collections::HashMap,
    iter,
    ops::Range,
    sync::atomic::AtomicBool,
    time::{Duration, Instant},
};

use indoc::indoc;
use itertools::Itertools;
use proptest::{collection::vec, prelude::*, sample::Index};
use rstest::rstest;

use crate::{Language, Node, Tree};

fn parse(language: Language, text: &str) -> Tree {
    let deadline = Instant::now() + Duration::from_secs(600);

    Tree::parse(language, text.into(), deadline, &AtomicBool::new(false)).unwrap()
}

/// The kind and the byte range of each child of the first node of `kind` in pre-order.
fn children_of_first<'tree>(node: Node<'tree>, kind: &str) -> Option<Vec<(&'tree str, Range<usize>)>> {
    if node.kind() == kind {
        return Some(
            node.children()
                .map(|child| (child.kind(), child.byte_range()))
                .collect(),
        );
    }

    node.children().find_map(|child| children_of_first(child, kind))
}

#[test]
fn injected_trees_take_the_place_of_their_text() {
    let code_block = parse(Language::Markdown, "# Title\n\n```rust\nfn main() {}\n```\n");
    // In a block quote, the quote's markers at the start of each line belong to Markdown, between the injected code.
    let quoted_code_block = parse(Language::Markdown, "> ```sh\n> echo hi\n> ```\n");

    assert_eq!(
        children_of_first(code_block.root(), "code_fence_content"),
        Some(vec![("source_file", 17..30)])
    );
    assert_eq!(
        children_of_first(quoted_code_block.root(), "code_fence_content"),
        Some(vec![("program", 10..18), ("block_continuation", 18..20)])
    );
}

/// The nodes in pre-order, each with its kind and text, after checking that the children of each node are sorted,
/// don't overlap and lie within the node.
fn checked_walk(tree: &Tree) -> Vec<(&str, &str)> {
    let mut nodes = Vec::new();
    let mut stack = vec![tree.root()];
    while let Some(node) = stack.pop() {
        let range = node.byte_range();
        nodes.push((node.kind(), &tree.text()[range.clone()]));
        let children = node.children().collect_vec();
        let mut end = range.start;
        for child in &children {
            let child_range = child.byte_range();
            assert!(
                end <= child_range.start && child_range.end <= range.end,
                "{} {child_range:?} lies outside of {} {range:?} or overlaps a sibling",
                child.kind(),
                node.kind(),
            );
            end = child_range.end;
        }

        stack.extend(children.into_iter().rev());
    }

    nodes
}

/// A node of an injected tree that crosses from one range of the injection to the next appears in each range, cut to
/// it. Each case lists some of the nodes that the walk must have, in order.
#[rstest]
#[case::comment_and_string_in_a_quoted_code_block(
    Language::Markdown,
    "> ```js\n> /* a\n> b */\n> let s = `x\n> y`;\n> ```\n",
    &[
        ("comment", "/* a\n"),
        ("block_continuation", "> "),
        ("comment", "b */"),
        ("template_string", "`x\n"),
        ("block_continuation", "> "),
        ("template_string", "y`"),
    ],
)]
#[case::macro_in_a_code_block_of_a_list_item(
    Language::Markdown,
    "1. x\n\n   ```rust\n   f!(a,\n      b);\n   ```\n",
    &[("macro_invocation", "f!(a,\n"), ("block_continuation", "   "), ("macro_invocation", "   b)")],
)]
#[case::empty_tree_before_a_marker_at_the_same_offset(
    Language::Markdown,
    "> ```js\n>\n> ```\n",
    &[("program", ""), ("block_continuation", "> ")],
)]
#[case::string_around_an_interpolation_in_nix(
    Language::Nix,
    "{ buildPhase = ''\n  echo \"a ${x} b\"\n''; }\n",
    &[("string", "\"a "), ("interpolation", "${x}"), ("string", " b\"")],
)]
fn nodes_that_cross_ranges_of_an_injection_appear_in_each(
    #[case] language: Language,
    #[case] text: &str,
    #[case] expected: &[(&str, &str)],
) {
    let tree = parse(language, text);

    let nodes = checked_walk(&tree);

    let mut remaining = nodes.iter();
    for expected in expected {
        assert!(
            remaining.any(|node| node == expected),
            "{expected:?} is missing or out of order in {nodes:?}"
        );
    }
}

/// Nested arrays in a quoted code block, each of which crosses from the first line of the block to the second.
#[test]
fn deep_nesting_across_ranges_of_an_injection() {
    let depth = 14_000;
    let text = format!("> ```json\n> {}\n> {}\n> ```\n", "[".repeat(depth), "]".repeat(depth));
    let tree = parse(Language::Markdown, &text);

    let arrays = checked_walk(&tree).iter().filter(|(kind, _)| *kind == "array").count();

    // Each array appears once on each line.
    assert_eq!(arrays, 2 * depth);
}

/// A token of the walk or of tree-house's trees: the tree it belongs to, its kind and its text's range.
type Token = (String, String, Range<u32>);

/// The tokens that the walk must have, from tree-house's trees: each leaf of each tree, cut to each range of the
/// injection that the tree was parsed from, unless it lies in the text of an injection of one of its ancestors. A leaf
/// whose own text is injected stays.
fn tokens_of_the_trees(tree: &Tree) -> Vec<Token> {
    let syntax = tree.root().syntax;
    let mut tokens = Vec::new();
    let mut layers = vec![(syntax.root(), iter::once(0..u32::MAX).collect_vec())];
    while let Some((layer, ranges)) = layers.pop() {
        let data = syntax.layer(layer);
        let tree = data.tree().expect("every layer of the walk has a tree");
        let injections = data
            .injections_at_byte_idx(0)
            .filter(|injection| syntax.layer(injection.layer).tree().is_some())
            .collect_vec();
        let mut injected: HashMap<_, Vec<_>> = HashMap::new();
        for injection in &injections {
            injected
                .entry(injection.layer)
                .or_default()
                .push(injection.range.clone());
        }

        layers.extend(injected);

        // The leaves under a node that an injection's text comes from lie in the injection's text, unless they are
        // children that the injection leaves out. That node has the injection's range and kind, and is the innermost
        // of them where several have both.
        let mut nodes = vec![(tree.root_node(), Vec::new())];
        while let Some((node, mut hosts)) = nodes.pop() {
            let node_range = node.byte_range();
            if node.child_count() > 0 {
                let identity = (node_range, node.kind_id());
                let is_host = injections
                    .iter()
                    .any(|injection| (injection.node_range.clone(), injection.node_kind) == identity)
                    && !node
                        .children()
                        .any(|child| (child.byte_range(), child.kind_id()) == identity);

                if is_host {
                    hosts.push(identity);
                }

                nodes.extend(node.children().map(|child| (child, hosts.clone())));
                continue;
            }

            for range in &ranges {
                let cut = node_range.start.max(range.start)..node_range.end.min(range.end);
                let replaced = injections.iter().any(|injection| {
                    hosts.contains(&(injection.node_range.clone(), injection.node_kind))
                        && injection.range.start <= cut.start
                        && cut.end <= injection.range.end
                });

                if cut.start < cut.end && !replaced {
                    tokens.push((format!("{layer:?}"), node.kind().to_owned(), cut));
                }
            }
        }
    }

    tokens.sort_unstable_by(|a, b| (a.2.start, a.2.end, &a.0, &a.1).cmp(&(b.2.start, b.2.end, &b.0, &b.1)));

    tokens
}

/// The tokens of the walk: the nodes with text that have no children in their own tree.
fn tokens_of_the_walk(tree: &Tree) -> Vec<Token> {
    checked_walk(tree);
    let mut tokens = Vec::new();
    let mut stack = vec![tree.root()];
    while let Some(node) = stack.pop() {
        if node.node.child_count() == 0 && node.range.start < node.range.end {
            tokens.push((format!("{:?}", node.layer), node.kind().to_owned(), node.range.clone()));
        }

        stack.extend(node.children());
    }

    tokens.sort_unstable_by(|a, b| (a.2.start, a.2.end, &a.0, &a.1).cmp(&(b.2.start, b.2.end, &b.0, &b.1)));

    tokens
}

/// Pieces of Markdown files with code blocks in block quotes and list items, whose code injects other languages in
/// turn, such as Rust's macros. The lines of such a code block are separate ranges of its injection.
const MARKDOWN_ITEMS: [&str; 11] = [
    indoc! {"
        1. Wait for either:

           ```rust
           tokio::select! {
               _ = a() => {
                   b();
               }
           }
           ```

    "},
    indoc! {"
        > ```rust
        > f!(g(1,
        > 2));
        > ```

    "},
    indoc! {r#"
        1. Build the request:

           ```rust
           let body = json!({
               "a": 1,
           });
           ```

    "#},
    indoc! {"
        > ```js
        >
        > ```

    "},
    indoc! {"
        > ```js
        > /* a
        > b */
        > let s = `x
        > y`;
        > ```

    "},
    indoc! {r#"
        ```nix
        { a = ''
          echo "a ${b} c"
        ''; }
        ```

    "#},
    indoc! {r#"
        > - a
        >   ```rust
        >   /// Docs with `code`:
        >   ///
        >   /// ```
        >   /// let x = vec![1,
        >   ///     2];
        >   /// ```
        >   fn f() { println!("{}",
        >       g!(1,
        >          2)); }
        >   ```
        > - b

    "#},
    indoc! {"
        # Title

        Some *emphasis* and `code`.

    "},
    indoc! {"
        > ```markdown
        > # T
        >
        > > ```nix
        > > { a = ''
        > >   echo ${b}
        > > ''; }
        > > ```
        > ```

    "},
    "> a\n> b\n\n",
    "- a\n  b\n\n",
];

/// Some cases have a node of the same range as the node that an injection's text comes from, such as YAML's
/// `block_node` around a `block_scalar`, and Markdown's `paragraph` around an `inline` at the end of a file without a
/// final newline.
#[rstest]
#[case::macro_in_a_code_block_of_a_list_item(Language::Markdown, MARKDOWN_ITEMS[0])]
#[case::macro_over_two_lines_of_a_quoted_code_block(Language::Markdown, MARKDOWN_ITEMS[1])]
#[case::json_in_a_macro_in_a_code_block_of_a_list_item(Language::Markdown, MARKDOWN_ITEMS[2])]
#[case::yaml_block_scalar(Language::Yaml, "run: |\n  echo hi\n")]
#[case::quoted_paragraph_without_a_final_newline(Language::Markdown, "> a\n> b")]
#[case::list_item_without_a_final_newline(Language::Markdown, "- a\n  b")]
fn the_walk_has_every_token_of_the_trees_once(#[case] language: Language, #[case] text: &str) {
    let tree = parse(language, text);

    assert_eq!(tokens_of_the_walk(&tree), tokens_of_the_trees(&tree));
}

/// Checks that each node's children from any offset are the children that end after it, or start at it, and that a
/// node has children when the walk gives it some.
fn check_children_from(tree: &Tree) -> Result<(), TestCaseError> {
    let mut stack = vec![tree.root()];
    while let Some(node) = stack.pop() {
        let children = node
            .children()
            .map(|child| (child.kind(), child.byte_range()))
            .collect_vec();
        prop_assert_eq!(node.has_children(), !children.is_empty());

        for byte in node.byte_range().start..=node.byte_range().end {
            let expected = children
                .iter()
                .filter(|(_, range)| range.end > byte || range.start >= byte)
                .cloned()
                .collect_vec();
            let from = node
                .children_from(byte)
                .map(|child| (child.kind(), child.byte_range()))
                .collect_vec();
            prop_assert_eq!(from, expected, "{} {:?} from {}", node.kind(), node.byte_range(), byte);
        }

        stack.extend(node.children());
    }

    Ok(())
}

/// Files of the other languages, with injections and with long lists, whose children `children_from` seeks in.
const SAMPLES: [(Language, &str); 8] = [
    (
        Language::Rust,
        indoc! {"
            /// Docs.
            fn f() {
                assert!(x);
                let v = vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
            }
        "},
    ),
    (
        Language::Nix,
        indoc! {r#"
            { a = ''
              echo "a ${b} c"
            ''; d = [ 1 2 3 4 5 6 7 8 9 10 ]; }
        "#},
    ),
    (
        Language::Yaml,
        indoc! {"
            on: push
            jobs:
              build:
                steps:
                  - run: |
                      echo hi
                      ls
        "},
    ),
    (
        Language::TypeScript,
        "const x: number[] = [1, 2, 3, 4, 5, 6, 7, 8];\nfunction f(a: string) { return a; }\n",
    ),
    (
        Language::Tsx,
        "const e = <div className=\"a\">{[1, 2, 3].map((x) => <b>{x}</b>)}</div>;\n",
    ),
    (
        Language::Json,
        "{\"a\": [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12], \"b\": {\"c\": null}}\n",
    ),
    (
        Language::Toml,
        indoc! {r#"
            [package]
            name = "x"
            list = [1, 2, 3, 4, 5, 6, 7, 8]
        "#},
    ),
    (
        Language::Bash,
        "#!/bin/sh\nfor x in 1 2 3 4 5 6 7 8; do echo \"$x\" | wc -l; done\n",
    ),
];

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// Files made of the items, some with a few bytes deleted so that their trees have errors, and some without a
    /// final newline, have the tokens of their trees in the walk, and seek children as `children` gives them.
    #[test]
    fn the_walk_of_any_file_has_every_token_of_the_trees_once(
        items in vec(0..MARKDOWN_ITEMS.len(), 1..5),
        deletion in proptest::option::of((any::<Index>(), 1..4usize)),
        final_newline in any::<bool>(),
    ) {
        let mut text = items.iter().map(|&item| MARKDOWN_ITEMS[item]).collect::<String>();
        if let Some((at, len)) = deletion {
            let at = at.index(text.len());
            text.replace_range(at..(at + len).min(text.len()), "");
        }
        if !final_newline {
            text.truncate(text.trim_end_matches('\n').len());
        }
        let tree = parse(Language::Markdown, &text);

        prop_assert_eq!(tokens_of_the_walk(&tree), tokens_of_the_trees(&tree));
        check_children_from(&tree)?;
    }

    /// The samples of the other languages, some with a few bytes deleted, seek children as `children` gives them.
    #[test]
    fn children_from_any_offset_of_any_language(
        sample in any::<Index>(),
        deletion in proptest::option::of((any::<Index>(), 1..4usize)),
    ) {
        let (language, text) = SAMPLES[sample.index(SAMPLES.len())];
        let mut text = text.to_owned();
        if let Some((at, len)) = deletion {
            let at = at.index(text.len());
            text.replace_range(at..(at + len).min(text.len()), "");
        }
        let tree = parse(language, &text);

        prop_assert_eq!(tokens_of_the_walk(&tree), tokens_of_the_trees(&tree));
        check_children_from(&tree)?;
    }
}

/// `children_from` starts at the child that contains an offset, or at the first child after it. A child that ends at
/// the offset doesn't contain it.
#[rstest]
#[case::inside_a_child(11, &["function_item", "function_item"])]
#[case::at_the_end_of_a_child(9, &["function_item", "function_item"])]
#[case::at_the_start(0, &["function_item", "function_item", "function_item"])]
#[case::at_the_end(30, &[])]
fn children_from_an_offset(#[case] byte: usize, #[case] expected: &[&str]) {
    let tree = parse(Language::Rust, "fn a() {}\nfn b() {}\nfn c() {}\n");

    let kinds = tree.root().children_from(byte).map(|child| child.kind()).collect_vec();

    assert_eq!(kinds, expected);
}

/// The parser marks the text that it couldn't fit into the grammar as an error, and inserts a missing token where the
/// text lacks one.
#[test]
fn errors_and_missing_nodes() {
    let tree = parse(Language::Rust, "fn f(a: ) {}\nfn g( {\n");
    let mut stack = vec![tree.root()];
    let (mut errors, mut missing) = (Vec::new(), Vec::new());

    while let Some(node) = stack.pop() {
        if node.is_error() {
            errors.push(node.byte_range());
        }

        if node.is_missing() {
            missing.push((node.kind(), node.is_named(), node.byte_range()));
        }

        stack.extend(node.children());
    }

    assert_eq!(missing, [("type_identifier", true, 7..7)]);
    assert!(!errors.is_empty(), "the unclosed parameters of `g` are an error");
}

/// The arguments of a Rust macro parse as a Rust file, so their tree has errors and missing nodes where the file has
/// none, and those nodes are injected.
#[test]
fn errors_of_injected_fragments_are_injected() {
    let tree = parse(
        Language::Rust,
        "fn f() {\n    assert!(x);\n    assert_eq!(a, \"b\");\n}\n",
    );
    let mut stack = vec![tree.root()];
    let (mut own, mut injected_errors) = (Vec::new(), 0);

    while let Some(node) = stack.pop() {
        if !node.is_injected() {
            own.push(node.kind());
        } else if node.is_error() || node.is_missing() {
            injected_errors += 1;
        }

        stack.extend(node.children());
    }

    assert!(injected_errors > 0, "the macros' arguments have errors");
    assert!(own.contains(&"function_item") && own.contains(&"token_tree"), "{own:?}");
    assert!(!own.contains(&"ERROR"), "{own:?}");
}
