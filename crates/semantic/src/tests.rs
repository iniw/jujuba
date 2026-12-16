use std::assert_matches;
use std::collections::HashSet;
use std::fmt::Write as _;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use itertools::Itertools;
use jujuba_diff::{FileDiff, Highlights, RowHighlight, RowKind};
use jujuba_syntax::{Edit, Language, ParseError, Tree};
use proptest::collection::vec;
use proptest::prelude::*;
use proptest::sample::{Index, select};
use rstest::rstest;

use crate::items::{is_space, words};
use crate::{Fallback, FallbackReason, Limits, SemanticHighlights, Unavailable, highlights};

fn far_deadline() -> Instant {
    Instant::now() + Duration::from_secs(600)
}

/// The diff of two texts, with the tree of the old text and the tree of the new text reparsed from it, as the app
/// parses them, unless a parse doesn't finish before `deadline`.
fn diff_and_trees(
    language: Language,
    old: &str,
    new: &str,
    deadline: Instant,
) -> Result<(FileDiff, Tree, Tree), ParseError> {
    let diff = FileDiff::new(old, new).unwrap();
    let not_cancelled = AtomicBool::new(false);
    let old_tree = Tree::parse(language, old.into(), deadline, &not_cancelled)?;
    let edits = diff
        .edits()
        .map(|edit| Edit {
            old: edit.old,
            new: edit.new,
        })
        .collect_vec();
    let new_tree = old_tree.reparse(new.into(), &edits, deadline, &not_cancelled)?;

    Ok((diff, old_tree, new_tree))
}

fn diff_and_highlights(language: Language, old: &str, new: &str, limits: Limits) -> (FileDiff, SemanticHighlights) {
    let (diff, old_tree, new_tree) = diff_and_trees(language, old, new, far_deadline()).unwrap();
    let semantic = highlights(
        &diff,
        &old_tree,
        &new_tree,
        limits,
        far_deadline(),
        &AtomicBool::new(false),
    )
    .unwrap();

    (diff, semantic)
}

/// Renders the removed and added rows of the hunks of `diff` at `hunks`, with a sign, with `«»` around the ranges that
/// `highlights` highlights and `{}` around the rows that it highlights as a whole.
fn marked_rows(diff: &FileDiff, hunks: impl IntoIterator<Item = usize>, highlights: &Highlights) -> Vec<String> {
    hunks
        .into_iter()
        .flat_map(|hunk| diff.hunk(hunk).unwrap().rows())
        .filter_map(|row| {
            let sign = match row.kind {
                RowKind::Context { .. } => return None,
                RowKind::Removed { .. } => '-',
                RowKind::Added { .. } => '+',
            };
            let mut line = sign.to_string();

            match highlights.row(&row) {
                RowHighlight::WholeLine => write!(line, "{{{}}}", row.text).unwrap(),
                RowHighlight::Ranges(ranges) => {
                    let mut end = 0;
                    for range in ranges {
                        write!(line, "{}«{}»", &row.text[end..range.start], &row.text[range.clone()]).unwrap();
                        end = range.end;
                    }

                    line += &row.text[end..];
                }
            }

            Some(line)
        })
        .collect_vec()
}

fn all_hunks(diff: &FileDiff) -> impl Iterator<Item = usize> + use<> {
    0..diff.hunks().len()
}

/// The cases of difftastic's manual that the semantic mode handles, and changes that a line or word diff shows badly.
#[rstest]
#[case::block_wrapped_in_an_if_and_reindented(
    Language::Rust,
    "fn f() {\n    foo();\n    bar(1);\n}\n",
    "fn f() {\n    if x {\n        foo();\n        bar(1);\n    }\n}\n",
    &["-    foo();", "-    bar(1);", "+    «if» «x» «{»", "+        foo();", "+        bar(1);", "+    «}»"],
)]
#[case::moved_line_break(
    Language::Rust,
    "fn f() {\n    foo(a,\n        b);\n}\n",
    "fn f() {\n    foo(a, b);\n}\n",
    &["-    foo(a,", "-        b);", "+    foo(a, b);"],
)]
#[case::insertion_in_the_middle(
    Language::Rust,
    "fn f() {\n    foo(bar(123));\n}\n",
    "fn f() {\n    foo(extra(bar(123)));\n}\n",
    &["-    foo(bar(123));", "+    foo(«extra(»bar(123)«)»);"],
)]
#[case::word_kept_rather_than_punctuation(
    Language::Rust,
    "fn f() {\n    foo(1, bar);\n}\n",
    "fn f() {\n    foo(bar, 2);\n}\n",
    &["-    foo(«1,» bar);", "+    foo(bar«,» «2»);"],
)]
#[case::same_depth_preferred(
    Language::Rust,
    "fn f() {\n    if true {\n        foo(123);\n    }\n    foo(456);\n}\n",
    "fn f() {\n    foo(789);\n}\n",
    &["-    «if» «true» «{»", "-        «foo(123);»", "-    «}»", "-    foo(«456»);", "+    foo(«789»);"],
)]
#[case::line_added_before_a_copy_of_it(
    Language::Rust,
    "fn f() {\n    step();\n    other();\n}\n",
    "fn f() {\n    step();\n    step();\n    other();\n}\n",
    &["+    «step();»"],
)]
#[case::line_removed_before_a_copy_of_it(
    Language::Rust,
    "fn f() {\n    done();\n    b();\n    done();\n}\n",
    "fn f() -> u32 {\n    done();\n}\n",
    &["-fn f() {", "-    «done();»", "-    «b();»", "+fn f() «->» «u32» {"],
)]
#[case::argument_added_on_a_new_line(
    Language::TypeScript,
    "f(a, b);\n",
    "f(\n  a,\n  b,\n  c,\n);\n",
    &["-f(a, b);", "+f(", "+  a,", "+  b«,»", "+  «c,»", "+);"],
)]
#[case::multiline_comment_moved_into_a_block(
    Language::TypeScript,
    "/* Hello\n * World. */\nfoo();\n",
    "if (x) {\n  /* Hello\n   * World. */\n  foo();\n}\n",
    &[
        "-/* Hello",
        "- * World. */",
        "-foo();",
        "+«if» «(x)» «{»",
        "+  /* Hello",
        "+   * World. */",
        "+  foo();",
        "+«}»",
    ],
)]
#[case::reformatted_list_with_a_changed_element(
    Language::Nix,
    "{\n  a = 1;\n  b = [ 1 2 ];\n}\n",
    "{\n  a = 1;\n  b = [\n    1\n    3\n  ];\n}\n",
    &["-  b = [ 1 «2» ];", "+  b = [", "+    1", "+    «3»", "+  ];"],
)]
#[case::attributes_wrapped_in_a_let(
    Language::Nix,
    "{\n  a = 1;\n}\n",
    "let\n  b = 2;\nin\n{\n  a = 1;\n}\n",
    &["+«let»", "+  «b» «=» «2;»", "+«in»"],
)]
#[case::reformatted_object_with_an_added_element(
    Language::Json,
    "{\"a\": 1, \"b\": [1, 2]}\n",
    "{\n  \"a\": 1,\n  \"b\": [1, 2, 3]\n}\n",
    &["-{\"a\": 1, \"b\": [1, 2]}", "+{", "+  \"a\": 1,", "+  \"b\": [1, 2«,» «3»]", "+}"],
)]
#[case::object_added_before_a_copy_of_it(
    Language::Json,
    "{\n  \"e\": [\n    {\"x\": 1},\n    {\"x\": 2}\n  ]\n}\n",
    "{\n  \"e\": [\n    {\"x\": 1},\n    {\"x\": 1},\n    {\"x\": 2}\n  ]\n}\n",
    &["+    «{\"x\":» «1},»"],
)]
#[case::table_removed_before_a_copy_of_its_line(
    Language::Toml,
    "[a]\ny = [1, 1, 2]\ny = [1, 1, 2]\n",
    "y = [1, 1, 2]\n",
    &["-«[a]»", "-«y» «=» «[1,» «1,» «2]»"],
)]
#[case::changed_word_of_a_paragraph(
    Language::Markdown,
    "# Title\n\nThe quick brown fox\njumps over the dog.\n",
    "# Title\n\nThe slow brown fox jumps\nover the dog.\n",
    &["-The «quick» brown fox", "-jumps over the dog.", "+The «slow» brown fox jumps", "+over the dog."],
)]
#[case::words_joined_in_a_paragraph(
    Language::Markdown,
    "hello world *c*\n",
    "helloworld *c*\n",
    &["-«hello» «world» *c*", "+«helloworld» *c*"],
)]
#[case::table_indented_into_code(
    Language::Markdown,
    "| a | b |\n",
    "    | a | b |\n",
    &["-| a | b |", "+    | a | b |"],
)]
#[case::list_item_split_after_its_marker(
    Language::Markdown,
    "1. first\n2. second\n",
    "1. first\n2.\n   second\n",
    &["-2. second", "+2.", "+   second"],
)]
#[case::argument_added_in_a_code_block(
    Language::Markdown,
    "Run it:\n\n```rust\nfn main() {\n    run(a);\n}\n```\n",
    "Run it:\n\n```rust\nfn main() {\n    run(\n        a,\n        b,\n    );\n}\n```\n",
    &["-    run(a);", "+    run(", "+        a«,»", "+        «b,»", "+    );"],
)]
#[case::no_break_space_between_words(
    Language::Bash,
    "echo a b\n",
    "echo a\u{a0}b\n",
    &["-echo «a» «b»", "+echo «a\u{a0}b»"],
)]
#[case::macro_invocation_added(
    Language::Rust,
    "fn f() {\n    a();\n}\n",
    "fn f() {\n    a();\n    assert!(x);\n}\n",
    &["+    «assert!(x);»"],
)]
#[case::statement_with_a_macro_wrapped_in_an_if(
    Language::Rust,
    "fn f() {\n    assert!(a);\n}\n",
    "fn f() {\n    if c {\n        assert!(a);\n    }\n}\n",
    &["-    assert!(a);", "+    «if» «c» «{»", "+        assert!(a);", "+    «}»"],
)]
#[case::macro_arguments_changed(
    Language::Rust,
    "fn f() {\n    assert_eq!(a, 1);\n    let v = vec![1, 2];\n    println!(\"{}\", v);\n    matches!(x, Some(_));\n\
        }\n",
    "fn f() {\n    assert_eq!(a, 2);\n    let v = vec![1, 2, 3];\n    println!(\"{} {}\", v, a);\n    matches!(x, Some(_) \
        | None);\n}\n",
    &[
        "-    assert_eq!(a, «1»);",
        "-    let v = vec![1, 2];",
        "-    println!(\"{}\", v);",
        "-    matches!(x, Some(_));",
        "+    assert_eq!(a, «2»);",
        "+    let v = vec![1, 2«,» «3»];",
        "+    println!(\"{} «{}»\", v«,» «a»);",
        "+    matches!(x, Some(_) «|» «None»);",
    ],
)]
#[case::block_ending_with_a_brace_wrapped_in_an_if(
    Language::Rust,
    "fn f() {\n    for a in b {\n        x();\n    }\n}\n",
    "fn f() {\n    if c {\n        for a in b {\n            x();\n        }\n    }\n}\n",
    &[
        "-    for a in b {",
        "-        x();",
        "+    «if» «c» «{»",
        "+        for a in b {",
        "+            x();",
        "+        «}»",
    ],
)]
#[case::block_ending_with_a_brace_unwrapped(
    Language::Rust,
    "fn f() {\n    if c {\n        for a in b {\n            x();\n        }\n    }\n}\n",
    "fn f() {\n    for a in b {\n        x();\n    }\n}\n",
    &[
        "-    «if» «c» «{»",
        "-        for a in b {",
        "-            x();",
        "-        «}»",
        "+    for a in b {",
        "+        x();",
    ],
)]
#[case::else_branch_added(
    Language::Rust,
    "fn f() {\n    if a {\n        x();\n    }\n}\n",
    "fn f() {\n    if a {\n        x();\n    } else {\n        y();\n    }\n}\n",
    &["+    «}» «else» «{»", "+        «y();»"],
)]
#[case::object_added_after_an_object(
    Language::Json,
    "{\n  \"a\": {\n    \"x\": 1\n  }\n}\n",
    "{\n  \"a\": {\n    \"x\": 1\n  },\n  \"b\": {\n    \"y\": 2\n  }\n}\n",
    &["+  «},»", "+  «\"b\":» «{»", "+    «\"y\":» «2»"],
)]
#[case::line_added_to_a_doc_comment(
    Language::TypeScript,
    "/**\n * Does a thing.\n * @param a the first\n */\nfunction f(a) {}\n",
    "/**\n * Does a thing.\n * @param a the first\n * @param b the second\n */\nfunction f(a, b) {}\n",
    &["+ «*» «@param» «b» «the» «second»", "-function f(a) {}", "+function f(a«,» «b») {}"],
)]
#[case::line_added_to_a_block_scalar(
    Language::Yaml,
    "steps:\n  - run: |\n      make\n      make test\n",
    "steps:\n  - run: |\n      make\n      make lint\n      make test\n",
    &["+      «make» «lint»"],
)]
#[case::line_added_to_a_heredoc(
    Language::Bash,
    "cat <<EOF\nline one\nline two\nEOF\n",
    "cat <<EOF\nline one\nline 1.5\nline two\nEOF\n",
    &["+«line» «1.5»"],
)]
#[case::line_removed_before_a_blank_first_line(
    Language::Rust,
    "use a;\n\nfn f() {}\n",
    "\nfn f() {}\n",
    &["-«use» «a;»"],
)]
#[case::first_line_after_a_byte_order_mark(
    Language::Rust,
    "\u{feff}use a;\n",
    "\u{feff}use b;\n",
    &["-\u{feff}use «a»;", "+\u{feff}use «b»;"],
)]
#[case::word_added_to_a_scalar_with_punctuation(
    Language::Yaml,
    "a: foo.bar\n",
    "a: foo.bar baz\n",
    &["-a: foo.bar", "+a: foo.bar «baz»"],
)]
#[case::nested_blocks_wrapped_in_an_if(
    Language::Rust,
    "fn f() {\n    for a in b {\n        if c {\n            x();\n        }\n    }\n}\n",
    "fn f() {\n    if d {\n        for a in b {\n            if c {\n                x();\n            }\n        }\n    \
        }\n}\n",
    &[
        "-    for a in b {",
        "-        if c {",
        "-            x();",
        "+    «if» «d» «{»",
        "+        for a in b {",
        "+            if c {",
        "+                x();",
        "+            «}»",
    ],
)]
#[case::list_item_header_added_inside_an_item(
    Language::Yaml,
    "steps:\n  - name: x\n    run: a\n    env: e\n",
    "steps:\n  - name: x\n    run: a\n  - name: y\n    env: e\n",
    &[
        "+  «-» «name:» «y»",
    ],
)]
#[case::list_item_header_removed(
    Language::Yaml,
    "steps:\n  - name: x\n    run: a\n  - name: y\n    run: b\n",
    "steps:\n  - name: x\n    run: a\n    run: b\n",
    &[
        "-  «-» «name:» «y»",
    ],
)]
#[case::job_split_in_two(
    Language::Yaml,
    "jobs:\n  build:\n    steps:\n      - run: a\n      - run: b\n",
    "jobs:\n  build:\n    steps:\n      - run: a\n  test:\n    steps:\n      - run: b\n",
    &[
        "+  «test:»",
        "+    «steps:»",
    ],
)]
#[case::comment_and_list_item_header_removed(
    Language::Yaml,
    "steps:\n  - run: build\n    # Only on mac.\n  - run: test\n    if: mac\n",
    "steps:\n  - run: build\n    if: mac\n",
    &[
        "-    «# Only on mac.»",
        "-  «-» «run:» «test»",
    ],
)]
#[case::heading_between_two_lists_removed(
    Language::Markdown,
    "# A\n\n- one\n- two\n\n## B\n\n- three\n",
    "# A\n\n- one\n- two\n- three\n",
    &[
        "-",
        "-«##» «B»",
        "-",
    ],
)]
#[case::match_with_a_block_arm_wrapped_in_an_if(
    Language::Rust,
    "fn f() {\n    match a {\n        B => {\n            x();\n        }\n        _ => y(),\n    }\n}\n",
    "fn f() {\n    if c {\n        match a {\n            B => {\n                x();\n            }\n            \
        _ => y(),\n        }\n    }\n}\n",
    &[
        "-    match a {",
        "-        B => {",
        "-            x();",
        "+    «if» «c» «{»",
        "+        match a {",
        "+            B => {",
        "+                x();",
        "+            «}»",
        "+            «_» «=>» «y(),»",
        "-        «_» «=>» «y(),»",
    ],
)]
#[case::loop_and_the_statement_after_it_wrapped_in_an_if(
    Language::Rust,
    "fn f() {\n    for a in b {\n        x();\n    }\n    y();\n}\n",
    "fn f() {\n    if c {\n        for a in b {\n            x();\n        }\n        y();\n    }\n}\n",
    &[
        "-    for a in b {",
        "-        x();",
        "+    «if» «c» «{»",
        "+        for a in b {",
        "+            x();",
        "+        «}»",
        "+        «y();»",
        "-    «y();»",
    ],
)]
#[case::nested_closures_wrapped_in_an_if(
    Language::Rust,
    "fn f() {\n    group.bench(|b| {\n        b.iter(|| {\n            x();\n        });\n    });\n}\n",
    "fn f() {\n    if c {\n        group.bench(|b| {\n            b.iter(|| {\n                x();\n            });\n        \
        });\n    }\n}\n",
    &[
        "-    group.bench(|b| {",
        "-        b.iter(|| {",
        "-            x();",
        "+    «if» «c» «{»",
        "+        group.bench(|b| {",
        "+            b.iter(|| {",
        "+                x();",
        "+            });",
        "-    });",
        "+    «}»",
    ],
)]
#[case::nested_calls_wrapped_in_an_if(
    Language::TypeScript,
    "function f() {\n  bench(\"a\", (b) => {\n    b.iter(() => {\n      x();\n    });\n  });\n}\n",
    "function f() {\n  if (c) {\n    bench(\"a\", (b) => {\n      b.iter(() => {\n        x();\n      });\n    });\n  \
        }\n}\n",
    &[
        "-  bench(\"a\", (b) => {",
        "-    b.iter(() => {",
        "-      x();",
        "+  «if» «(c)» «{»",
        "+    bench(\"a\", (b) => {",
        "+      b.iter(() => {",
        "+        x();",
        "+      });",
        "-  });",
        "+  «}»",
    ],
)]
#[case::if_with_a_loop_wrapped_in_a_try(
    Language::TypeScript,
    "function f() {\n  if (a) {\n    for (const b of c) {\n      x();\n    }\n    y();\n  }\n}\n",
    "function f() {\n  try {\n    if (a) {\n      for (const b of c) {\n        x();\n      }\n      y();\n    }\n  \
        } finally {\n    z();\n  }\n}\n",
    &[
        "-  if (a) {",
        "-    for (const b of c) {",
        "-      x();",
        "+  «try» «{»",
        "+    if (a) {",
        "+      for (const b of c) {",
        "+        x();",
        "+      «}»",
        "+      «y();»",
        "-    «y();»",
        "+  «}» «finally» «{»",
        "+    «z();»",
    ],
)]
#[case::rec_added_to_an_attribute_set(
    Language::Nix,
    "{\n  foo = {\n    a = 1;\n  };\n}\n",
    "{\n  foo = rec {\n    a = 1;\n  };\n}\n",
    &[
        "-  foo = «{»",
        "+  foo = «rec» «{»",
    ],
)]
#[case::first_pair_of_the_last_table_added(
    Language::Toml,
    "[package]\nname = \"a\"\n\n[features]\n",
    "[package]\nname = \"a\"\n\n[features]\ndefault = []\n",
    &[
        "+«default» «=» «[]»",
    ],
)]
#[case::only_pair_of_the_last_table_removed(
    Language::Toml,
    "[package]\nname = \"a\"\n\n[lints.rust.missing-docs]\npriority = -1\n",
    "[package]\nname = \"a\"\n\n[lints.rust.missing-docs]\n",
    &[
        "-«priority» «=» «-1»",
    ],
)]
#[case::yaml_key_moved_out_by_its_indentation(
    Language::Yaml,
    "a:\n  b: 1\n  c: 2\n",
    "a:\n  b: 1\nc: 2\n",
    &[
        "-  «c»: 2",
        "+«c»: 2",
    ],
)]
#[case::markdown_item_nested_by_its_indentation(
    Language::Markdown,
    "- one\n- two\n",
    "- one\n  - two\n",
    &[
        "-«-» two",
        "+  «-» two",
    ],
)]
#[case::python_statement_moved_out_of_a_block(
    Language::Python,
    "if ready:\n    prepare()\n    send()\n",
    "if ready:\n    prepare()\nsend()\n",
    &["-    «send»()", "+«send»()"],
)]
#[case::starlark_statement_moved_out_of_a_function(
    Language::Starlark,
    "def f():\n    prepare()\n    send()\n",
    "def f():\n    prepare()\nsend()\n",
    &["-    «send»()", "+«send»()"],
)]
#[case::helm_key_moved_out_by_its_indentation(
    Language::Helm,
    "name: {{ .Release.Name }}\na:\n  b: 1\n  c: 2\n",
    "name: {{ .Release.Name }}\na:\n  b: 1\nc: 2\n",
    &["-  «c»: 2", "+«c»: 2"],
)]
fn the_semantic_mode_highlights_only_the_syntax_that_changed(
    #[case] language: Language,
    #[case] old: &str,
    #[case] new: &str,
    #[case] expected: &[&str],
) {
    let (diff, semantic) = diff_and_highlights(language, old, new, Limits::default());

    assert_eq!(semantic.fallbacks, []);
    assert_eq!(marked_rows(&diff, all_hunks(&diff), &semantic.highlights), expected);
}

/// A change of the spaces in a string changes the program's data, so the string is highlighted as a whole, in each
/// kind of string that the grammars have. When a kind isn't recognized as a string, its words are tokens, whose spaces
/// aren't highlighted.
#[rstest]
#[case::rust_string(Language::Rust, "let s = \"a b\";\n", "let s = \"a  b\";\n", "\"a b\"")]
#[case::rust_raw_string(Language::Rust, "let s = r\"a b\";\n", "let s = r\"a  b\";\n", "r\"a b\"")]
#[case::rust_char(Language::Rust, "let c = ' ';\n", "let c = '\t';\n", "' '")]
#[case::typescript_string(Language::TypeScript, "let s = \"a b\";\n", "let s = \"a  b\";\n", "\"a b\"")]
#[case::typescript_template(
    Language::TypeScript,
    "let s = `a ${b} c`;\n",
    "let s = `a ${b}  c`;\n",
    "`a ${b} c`"
)]
#[case::json_string(Language::Json, "{\"s\": \"a b\"}\n", "{\"s\": \"a  b\"}\n", "\"a b\"")]
#[case::nix_string(Language::Nix, "{ s = \"a b\"; }\n", "{ s = \"a  b\"; }\n", "\"a b\"")]
#[case::nix_indented_string(Language::Nix, "{ s = ''a b''; }\n", "{ s = ''a  b''; }\n", "''a b''")]
#[case::toml_string(Language::Toml, "s = \"a b\"\n", "s = \"a  b\"\n", "\"a b\"")]
#[case::yaml_double_quotes(Language::Yaml, "s: \"a b\"\n", "s: \"a  b\"\n", "\"a b\"")]
#[case::yaml_single_quotes(Language::Yaml, "s: 'a b'\n", "s: 'a  b'\n", "'a b'")]
#[case::yaml_block(Language::Yaml, "s: |\n  a b\n", "s: |\n  a  b\n", "a b")]
#[case::bash_string(Language::Bash, "echo \"a b\"\n", "echo \"a  b\"\n", "\"a b\"")]
#[case::bash_raw_string(Language::Bash, "echo 'a b'\n", "echo 'a  b'\n", "'a b'")]
#[case::bash_ansi_c_string(Language::Bash, "echo $'a b'\n", "echo $'a  b'\n", "$'a b'")]
#[case::bash_translated_string(Language::Bash, "x=$\"a b\"\n", "x=$\"a  b\"\n", "$\"a b\"")]
#[case::bash_heredoc(Language::Bash, "cat <<EOF\na b\nEOF\n", "cat <<EOF\na  b\nEOF\n", "a b")]
#[case::markdown_code_span(Language::Markdown, "Run `a b` now.\n", "Run `a  b` now.\n", "`a b`")]
#[case::go_string(
    Language::Go,
    "package main\nvar s = \"a b\"\n",
    "package main\nvar s = \"a  b\"\n",
    "\"a b\""
)]
#[case::hcl_string(Language::Hcl, "name = \"a b\"\n", "name = \"a  b\"\n", "\"a b\"")]
#[case::html_attribute(Language::Html, "<p class=\"a b\">x</p>", "<p class=\"a  b\">x</p>", "\"a b\"")]
#[case::html_text(Language::Html, "<pre>a b</pre>", "<pre>a  b</pre>", "a b")]
#[case::hcl_heredoc(Language::Hcl, "a = <<EOF\na b\nEOF\n", "a = <<EOF\na  b\nEOF\n", "a b")]
#[case::properties_value(Language::Properties, "key=a b\n", "key=a  b\n", "a b")]
#[case::sql_literal(Language::Sql, "SELECT 'a b';\n", "SELECT 'a  b';\n", "'a b'")]
fn changed_spaces_in_a_string_highlight_the_string(
    #[case] language: Language,
    #[case] old: &str,
    #[case] new: &str,
    #[case] old_string: &str,
) {
    let (diff, semantic) = diff_and_highlights(language, old, new, Limits::default());

    let rows = marked_rows(&diff, all_hunks(&diff), &semantic.highlights);
    assert!(
        rows.iter().any(|row| row.contains(&format!("«{old_string}»"))),
        "{rows:?}"
    );
}

/// The parser can't fit all tokens into the syntax while the user types, so the hunk gets the highlights of the word
/// mode.
#[rstest]
#[case::block_that_isnt_closed_yet(
    Language::Rust,
    "fn f() {\n    foo();\n}\n",
    "fn f() {\n    if x {\n    foo();\n}\n"
)]
#[case::missing_parenthesis(Language::TypeScript, "f(a);\n", "f(a;\n")]
#[case::missing_type(Language::Rust, "fn f(a: u32) {}\n", "fn f(a: ) {}\n")]
#[case::missing_json_value(Language::Json, "{\"a\": 1, \"b\": 2}\n", "{\"a\": , \"b\": 2}\n")]
#[case::missing_nix_value(Language::Nix, "{ a = 1; b = 2; }\n", "{ a = ; b = 2; }\n")]
#[case::error_node(Language::Rust, "fn f() {\n    foo(a, b);\n}\n", "fn f() {\n    foo(a b c);\n}\n")]
#[case::line_break_in_an_inline_table(Language::Toml, "z = { a = 1 }\n", "z = {\n  a = 1 }\n")]
// tree-sitter-yaml can give an error node as the root that doesn't cover all of the text, so a change after it lies in
// no node.
#[case::change_outside_the_root(Language::Yaml, "a: 1\nb: 2\n", "a: 1\n  b: 2\nc: 3\n")]
fn hunk_with_a_syntax_error_gets_the_word_highlights(#[case] language: Language, #[case] old: &str, #[case] new: &str) {
    let (diff, semantic) = diff_and_highlights(language, old, new, Limits::default());

    assert_eq!(
        semantic.fallbacks,
        [Fallback {
            hunk: diff.hunk(0).unwrap().id(),
            reason: FallbackReason::SyntaxError
        }]
    );
    assert_eq!(
        marked_rows(&diff, all_hunks(&diff), &semantic.highlights),
        marked_rows(&diff, all_hunks(&diff), &diff.word_highlights())
    );
}

/// A comment whose middle line stays unchanged is pinned to the comment that holds that line on the other side, so a
/// copy of the comment elsewhere is highlighted, and the text that isn't highlighted is the same on both sides.
#[test]
fn comment_with_an_unchanged_line_keeps_its_place() {
    let (diff, semantic) = diff_and_highlights(
        Language::TypeScript,
        "/* a\n * keep\n * b */\nfoo();\n",
        "/* x\n * keep\n * y */\nif (c) {\n    /* a\n     * keep\n     * b */\n}\nfoo();\n",
        Limits::default(),
    );

    // The text of each side's rows that isn't highlighted, without spaces.
    let unhighlighted = |removed: bool| {
        let mut text = String::new();
        for row in diff.hunks().flat_map(|hunk| hunk.rows()) {
            let ranges = match (row.kind, semantic.highlights.row(&row)) {
                (RowKind::Context { .. }, _) => &[][..],
                (RowKind::Removed { .. }, _) if !removed => continue,
                (RowKind::Added { .. }, _) if removed => continue,
                (_, RowHighlight::WholeLine) => continue,
                (_, RowHighlight::Ranges(ranges)) => ranges,
            };
            text.extend(
                row.text
                    .char_indices()
                    .filter(|&(index, c)| !is_space(c) && !ranges.iter().any(|range| range.contains(&index)))
                    .map(|(_, c)| c),
            );
        }

        text
    };
    assert_eq!(semantic.fallbacks, []);
    assert_eq!(unhighlighted(true), unhighlighted(false));
}

/// An unchanged line in a comment or a string must lie in the comment or string that holds the same line on the other
/// side, or tokens around the two could pair across the line. When the line moves into another one, or the comment or
/// string splits in two, the hunk gets the word mode's highlights.
#[rstest]
#[case::indented_string_split_in_two(
    Language::Nix,
    "{\n  t = ''\n    line one\n  '';\n}\n",
    "{\n  t = ''\n  '';\n  u = ''\n    line one\n  '';\n}\n"
)]
#[case::block_scalar_split_in_two(Language::Yaml, "a: |\n  one\nz: 1\n", "a: |\n  zero\nb: |\n  one\nz: 1\n")]
#[case::line_moved_into_a_new_string_before(
    Language::Rust,
    "fn f() {\n    let s = \"one two\n        three four\n        five six\";\n}\n",
    "fn f() {\n    let t = \"zero\n        three four\n        \";\n    let s = \"one two\n        five six\";\n}\n"
)]
#[case::comments_around_a_closing_line_removed(
    Language::TypeScript,
    "/**\n    */\n    export interface Config {\n    }\n    /**\n}\n*/\nexport interface Path {\n}\n",
    "export interface Config {\n}\nexport interface Path {\n}\n"
)]
fn line_of_a_string_in_another_string_gets_the_word_highlights(
    #[case] language: Language,
    #[case] old: &str,
    #[case] new: &str,
) {
    let (diff, semantic) = diff_and_highlights(language, old, new, Limits::default());

    assert_eq!(
        semantic.fallbacks,
        [Fallback {
            hunk: diff.hunk(0).unwrap().id(),
            reason: FallbackReason::ContextParsedDifferently
        }]
    );
}

/// A change whose syntax has an error gets the highlights of the word mode, and a change in another hunk keeps the
/// semantic ones.
#[test]
fn hunk_without_a_syntax_error_keeps_the_semantic_highlights() {
    let between = "\nfn g() {}\n".repeat(5);
    let old = format!("fn f() {{\n    foo(a, b);\n}}\n{between}fn h() {{\n    baz(1, 2);\n}}\n");
    let new = format!("fn f() {{\n    foo(a b c);\n}}\n{between}fn h() {{\n    baz(\n        1, 2,\n    );\n}}\n");

    let (diff, semantic) = diff_and_highlights(Language::Rust, &old, &new, Limits::default());

    assert_eq!(
        semantic.fallbacks,
        [Fallback {
            hunk: diff.hunk(0).unwrap().id(),
            reason: FallbackReason::SyntaxError
        }]
    );
    assert_eq!(
        marked_rows(&diff, [1], &semantic.highlights),
        ["-    baz(1, 2);", "+    baz(", "+        1, 2«,»", "+    );"]
    );
}

/// Code after a new line that opens a template string is part of the string in the new tree, so the semantic diff
/// can't highlight the change without highlighting the unchanged lines.
#[test]
fn unchanged_lines_that_parse_differently_get_the_word_highlights() {
    let (diff, semantic) = diff_and_highlights(
        Language::TypeScript,
        "a();\nb();\nc();\n",
        "x = `\na();\nb();\n`;\nc();\n",
        Limits::default(),
    );

    assert_eq!(
        semantic.fallbacks,
        [Fallback {
            hunk: diff.hunk(0).unwrap().id(),
            reason: FallbackReason::ContextParsedDifferently
        }]
    );
    assert_eq!(
        marked_rows(&diff, all_hunks(&diff), &semantic.highlights),
        marked_rows(&diff, all_hunks(&diff), &diff.word_highlights())
    );
}

/// A hunk shows the highlights of one mode, so when one of its changes falls back to the word mode, all of its rows
/// do, including those of a change that the semantic diff compared.
#[rstest]
#[case::change_without_an_error_in_the_hunk(
    "fn f() {\n    foo(a, b);\n}\n\nfn g() {\n    baz(1, 2);\n}\n",
    "fn f() {\n    foo(a b c);\n}\n\nfn g() {\n    baz(\n        1, 2,\n    );\n}\n"
)]
#[case::row_whose_only_change_is_its_line_ending("fn f() {\n    a();\n}", "fn f() {\n    a();\n}\n}\n")]
fn hunk_with_a_fallback_gets_the_word_highlights_in_all_rows(#[case] old: &str, #[case] new: &str) {
    let (diff, semantic) = diff_and_highlights(Language::Rust, old, new, Limits::default());

    assert_eq!(diff.hunks().len(), 1);
    assert_eq!(semantic.fallbacks.len(), 1);
    assert_eq!(
        marked_rows(&diff, all_hunks(&diff), &semantic.highlights),
        marked_rows(&diff, all_hunks(&diff), &diff.word_highlights())
    );
}

/// The arguments `a0` to `a{count - 1}`, all changed into `b0` to `b{count - 1}`, which gives the search many paths of
/// almost the same cost, and a simple change in another hunk.
fn arguments_all_changed(count: usize) -> (String, String) {
    let arguments = |prefix: &str| (0..count).map(|index| format!("{prefix}{index}")).join(", ");
    let text = |prefix: &str, last: u32| {
        format!(
            "fn f() {{\n    call({});\n}}\n{}\nfn g() {{\n    last({last});\n}}\n",
            arguments(prefix),
            "\n".repeat(10)
        )
    };

    (text("a", 1), text("b", 2))
}

#[rstest]
#[case::too_many_vertices(Limits { vertices_per_region: 1000, ..Limits::default() }, &[0])]
#[case::too_much_work(Limits { work_per_file: 1000, ..Limits::default() }, &[0, 1])]
fn change_over_the_limits_gets_the_word_highlights(#[case] limits: Limits, #[case] fallback_hunks: &[usize]) {
    let (old, new) = arguments_all_changed(200);

    let (diff, semantic) = diff_and_highlights(Language::Rust, &old, &new, limits);

    let expected = fallback_hunks
        .iter()
        .map(|&hunk| Fallback {
            hunk: diff.hunk(hunk).unwrap().id(),
            reason: FallbackReason::TooComplex,
        })
        .collect_vec();
    assert_eq!(semantic.fallbacks, expected);
    assert_eq!(
        marked_rows(&diff, [0], &semantic.highlights),
        marked_rows(&diff, [0], &diff.word_highlights())
    );
}

/// A bound on the time a diff takes after its deadline or its cancellation, which is far more than the few
/// milliseconds it takes, so that a slow machine doesn't fail the tests, and far less than the seconds of work that
/// the inputs need.
const STOP_LATENCY: Duration = Duration::from_secs(2);

#[rstest]
#[case::deadline_already_passed(Duration::ZERO, false, Unavailable::Timeout)]
#[case::deadline_passes_during_the_search(Duration::from_millis(5), false, Unavailable::Timeout)]
#[case::cancelled(Duration::from_secs(600), true, Unavailable::Cancelled)]
fn diff_that_stops_is_unavailable(
    #[case] time_to_deadline: Duration,
    #[case] cancelled: bool,
    #[case] expected: Unavailable,
) {
    // Without limits, the search of this change takes seconds.
    let (old, new) = arguments_all_changed(2000);
    let (diff, old_tree, new_tree) = diff_and_trees(Language::Rust, &old, &new, far_deadline()).unwrap();
    let limits = Limits {
        vertices_per_region: u32::MAX,
        work_per_file: usize::MAX,
    };

    let started = Instant::now();
    let semantic = highlights(
        &diff,
        &old_tree,
        &new_tree,
        limits,
        started + time_to_deadline,
        &AtomicBool::new(cancelled),
    );

    assert_eq!(semantic.err(), Some(expected));
    assert!(started.elapsed() < time_to_deadline.min(Duration::from_millis(5)) + STOP_LATENCY);
}

/// Inputs whose diff takes far longer than the deadline in a step of the semantic diff outside the search: finding the
/// scopes, converting the syntax, and diffing words. The diff returns [`Unavailable::Timeout`] within
/// [`STOP_LATENCY`]. The test doesn't tell which check stopped it: without the checks of one step, the check of a
/// later step, such as the one of the budget that converting the syntax spends, still stops the diff in time.
#[rstest]
#[case::deep_expression_with_many_changes(Language::Rust, &|changed| {
    let terms = (1..40_000)
        .map(|index| format!("    + {}{index}\n", if changed && index % 2 == 1 { "b" } else { "a" }))
        .collect::<String>();
    format!("fn run() -> u32 {{\n    a0\n{terms}}}\n")
})]
#[case::long_block_wrapped_in_an_if(Language::Rust, &|changed| {
    let statements = (0..20_000)
        .map(|index| format!("    let value_{index} = compute({index}, \"step {index}\");\n"))
        .collect::<String>();
    if changed {
        format!("fn run() {{\n    if enabled {{\n{statements}    }}\n}}\n")
    } else {
        format!("fn run() {{\n{statements}}}\n")
    }
})]
#[case::many_comments_with_a_changed_word(Language::Rust, &|changed| {
    let comments = (0..3000).map(|index| {
        let word = if changed { "changed" } else { "original" };
        format!("    // Comment {index} explains the {word} step of the computation in several plain words.\n")
    });
    format!("fn f() {{\n{}}}\n", comments.collect::<String>())
})]
fn diff_of_a_large_input_stops_at_its_deadline(#[case] language: Language, #[case] text: &dyn Fn(bool) -> String) {
    let (old, new) = (text(false), text(true));
    // A parse of the new text from scratch is much faster than a reparse for some of these inputs.
    let not_cancelled = AtomicBool::new(false);
    let old_tree = Tree::parse(language, old.as_str().into(), far_deadline(), &not_cancelled).unwrap();
    let new_tree = Tree::parse(language, new.as_str().into(), far_deadline(), &not_cancelled).unwrap();
    let diff = FileDiff::new(old.as_str(), new.as_str()).unwrap();

    let started = Instant::now();
    let semantic = highlights(
        &diff,
        &old_tree,
        &new_tree,
        Limits::default(),
        started + Duration::from_millis(1),
        &not_cancelled,
    );

    assert_matches!(semantic, Err(Unavailable::Timeout));
    assert!(started.elapsed() < STOP_LATENCY, "took {:?}", started.elapsed());
}

/// A line inserted before a statement corresponds to nothing on the other side, so the search doesn't compare the
/// statement after it, however long it is.
#[test]
fn line_inserted_before_a_long_statement_stays_within_the_limits() {
    let elements = (0..5000).map(|index| format!("        {index},\n")).collect::<String>();
    let function = |extra: &str| format!("fn run() {{\n    let a = 1;\n{extra}    let v = [\n{elements}    ];\n}}\n");
    let limits = Limits {
        vertices_per_region: 1000,
        work_per_file: 1000,
    };

    let (diff, semantic) = diff_and_highlights(Language::Rust, &function(""), &function("    let e = 2;\n"), limits);

    assert_eq!(semantic.fallbacks, []);
    assert_eq!(
        marked_rows(&diff, all_hunks(&diff), &semantic.highlights),
        ["+    «let» «e» «=» «2;»"]
    );
}

/// Splitting lines of a list at its start and at its end changes lines far apart, and the scope skips the elements
/// between them. The line diff pairs copies of the repeated line differently than the tokens do, but the tokens of the
/// whole list are the same on both sides, so nothing is highlighted.
#[test]
fn reformatted_long_list_highlights_nothing() {
    let middle = "  0,\n".repeat(200);
    let old = format!("[\n  0, 0,\n{middle}  0, 0\n]\n");
    let new = format!("[\n  0,\n  0,\n{middle}  0,\n  0\n]\n");

    let (diff, semantic) = diff_and_highlights(Language::Json, &old, &new, Limits::default());

    assert_eq!(semantic.fallbacks, []);
    assert!(
        marked_rows(&diff, all_hunks(&diff), &semantic.highlights)
            .iter()
            .all(|row| !row.contains('«')),
    );
}

/// The search of a long block that moved into an `if` would visit more vertices than the limit allows, unless it keeps
/// the statements that occur once on each side unchanged.
#[test]
fn long_block_wrapped_in_an_if_highlights_only_the_if() {
    let statements = |indent: &str| {
        (0..2000)
            .map(|index| format!("{indent}let value_{index} = compute({index}, \"step {index}\");\n"))
            .join("")
    };
    let old = format!("fn run() {{\n{}}}\n", statements("    "));
    let new = format!("fn run() {{\n    if enabled {{\n{}    }}\n}}\n", statements("        "));

    let (diff, semantic) = diff_and_highlights(Language::Rust, &old, &new, Limits::default());

    assert_eq!(semantic.fallbacks, []);
    let highlighted = marked_rows(&diff, all_hunks(&diff), &semantic.highlights)
        .into_iter()
        .filter(|row| row.contains('«'))
        .collect_vec();
    assert_eq!(highlighted, ["+    «if» «enabled» «{»", "+    «}»"]);
}

/// A comment that gained a line is compared with the comment that it became, however many words the line has, but a
/// line with more words than the word diff takes is highlighted as a whole.
#[test]
fn long_line_added_to_a_comment_is_highlighted_as_a_whole() {
    let words = (0..5000).map(|index| format!("w{index}")).join(" ");
    let old = "/*\n * a\n */\nfn f() {}\n";
    let new = format!("/*\n * a\n * {words}\n */\nfn f() {{}}\n");

    let (diff, semantic) = diff_and_highlights(Language::Rust, old, &new, Limits::default());

    assert_eq!(semantic.fallbacks, []);
    assert_eq!(
        marked_rows(&diff, all_hunks(&diff), &semantic.highlights),
        [format!("+ «* {words}»")]
    );
}

/// Comments and strings that resemble each other show the words that changed, and those that don't are highlighted as
/// wholes.
#[rstest]
#[case::changed_word_of_a_string(
    Language::Rust,
    "let s = \"hello big world\";\n",
    "let s = \"hello small world\";\n",
    &["-let s = \"hello «big» world\";", "+let s = \"hello «small» world\";"],
)]
#[case::unrelated_string(
    Language::Rust,
    "let s = \"hello big world\";\n",
    "let s = \"other text entirely\";\n",
    &["-let s = «\"hello big world\"»;", "+let s = «\"other text entirely\"»;"],
)]
#[case::changed_word_of_a_comment(
    Language::Rust,
    "// The quick brown fox.\nfoo();\n",
    "// The slow brown fox.\nfoo();\n",
    &["-// The «quick» brown fox.", "+// The «slow» brown fox."],
)]
#[case::comments_paired_by_their_words(
    Language::Rust,
    "// Opens the file.\n// Reads the lines.\nfoo();\n",
    "// Reads all lines.\nfoo();\n",
    &["-«// Opens the file.»", "-// Reads «the» lines.", "+// Reads «all» lines."],
)]
fn resembling_comments_and_strings_show_their_changed_words(
    #[case] language: Language,
    #[case] old: &str,
    #[case] new: &str,
    #[case] expected: &[&str],
) {
    let (diff, semantic) = diff_and_highlights(language, old, new, Limits::default());

    assert_eq!(semantic.fallbacks, []);
    assert_eq!(marked_rows(&diff, all_hunks(&diff), &semantic.highlights), expected);
}

/// A JSON value with few distinct words, some of them not ASCII, so that two values share many tokens.
#[derive(Clone, Debug)]
enum Json {
    Number(u8),
    String(Vec<&'static str>),
    Null,
    Array(Vec<Json>),
    Object(Vec<(&'static str, Json)>),
}

fn json() -> impl Strategy<Value = Json> {
    let word = || select(&["alpha", "beta", "x", "é", "中文", "😀", "a\u{a0}b", "\u{2003}"][..]);
    let leaf = prop_oneof![
        (0u8..10).prop_map(Json::Number),
        vec(word(), 0..4).prop_map(Json::String),
        Just(Json::Null),
    ];

    leaf.prop_recursive(4, 40, 5, move |inner| {
        prop_oneof![
            vec(inner.clone(), 0..5).prop_map(Json::Array),
            vec((word(), inner), 0..5).prop_map(Json::Object),
        ]
    })
}

/// A JSON text, with the places where its tokens start and end, and where the words of its strings start and end, which
/// are the only places where a highlighted range may start or end.
#[derive(Default)]
struct PrintedJson {
    text: String,
    starts: HashSet<usize>,
    ends: HashSet<usize>,

    /// The spaces between tokens, as indices into `[nothing, space, line break]`, used in turn.
    layout: Vec<usize>,
    next_layout: usize,
}

impl PrintedJson {
    fn new(json: &Json, layout: Vec<usize>) -> Self {
        let mut printed = Self {
            layout,
            ..Self::default()
        };
        printed.value(json, 0);
        printed.text.push('\n');

        printed
    }

    fn value(&mut self, json: &Json, depth: usize) {
        match json {
            Json::Number(number) => self.token(&number.to_string()),
            Json::String(words) => self.string(&words.join(" ")),
            Json::Null => self.token("null"),
            Json::Array(items) => {
                self.token("[");

                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        self.token(",");
                    }

                    self.space(depth + 1);
                    self.value(item, depth + 1);
                }

                self.space(depth);
                self.token("]");
            }
            Json::Object(members) => {
                self.token("{");

                for (index, (key, value)) in members.iter().enumerate() {
                    if index > 0 {
                        self.token(",");
                    }

                    self.space(depth + 1);
                    self.string(key);
                    self.token(":");
                    self.space(depth + 1);
                    self.value(value, depth + 1);
                }

                self.space(depth);
                self.token("}");
            }
        }
    }

    fn token(&mut self, token: &str) {
        self.starts.insert(self.text.len());
        self.text += token;
        self.ends.insert(self.text.len());
    }

    /// Prints a string, whose words the semantic mode may highlight one by one.
    fn string(&mut self, content: &str) {
        let start = self.text.len();
        self.token(&format!("\"{content}\""));
        let string = &self.text[start..];

        for word in words(string) {
            self.starts.insert(start + word.start);
            self.ends.insert(start + word.end);
        }
    }

    fn space(&mut self, depth: usize) {
        let choice = self.layout.get(self.next_layout).copied().unwrap_or_default();
        self.next_layout = (self.next_layout + 1) % self.layout.len().max(1);

        match choice {
            0 => {}
            1 => self.text.push(' '),
            _ => write!(self.text, "\n{}", "  ".repeat(depth)).unwrap(),
        }
    }
}

fn layout() -> impl Strategy<Value = Vec<usize>> {
    vec(0..3usize, 1..20)
}

/// Every highlighted range of a row outside the hunks with fallbacks lies within the row, starts and ends where a token
/// or a word of a string does, and has no spaces at its ends, and the ranges of a row are in order and apart.
fn check_ranges(diff: &FileDiff, semantic: &SemanticHighlights, old: &PrintedJson, new: &PrintedJson) {
    let fallback_hunks = semantic
        .fallbacks
        .iter()
        .map(|fallback| fallback.hunk)
        .collect::<HashSet<_>>();
    let hunks = diff.hunks().filter(|hunk| !fallback_hunks.contains(&hunk.id()));

    for row in hunks.flat_map(|hunk| hunk.rows()) {
        let printed = match row.kind {
            RowKind::Context { .. } => {
                assert_matches!(semantic.highlights.row(&row), RowHighlight::Ranges([]));
                continue;
            }
            RowKind::Removed { .. } => old,
            RowKind::Added { .. } => new,
        };

        let RowHighlight::Ranges(ranges) = semantic.highlights.row(&row) else {
            panic!("the row {:?} is highlighted as a whole", row.text);
        };
        for range in ranges {
            let text = &row.text[range.clone()];
            assert!(!text.is_empty());
            assert_eq!(
                text.trim_matches(is_space),
                text,
                "the highlight of {text:?} in {:?} has spaces",
                row.text
            );
            let start = row.byte_range().start;
            assert!(
                printed.starts.contains(&(start + range.start)) && printed.ends.contains(&(start + range.end)),
                "the highlight of {text:?} in {:?} doesn't start and end at tokens",
                row.text
            );
        }

        assert!(ranges.iter().tuple_windows().all(|(a, b)| a.end < b.start));
    }
}

/// The text of the removed rows if `removed`, and otherwise of the added rows, together with all other text of the
/// side, without spaces and without what `highlights` highlights.
fn unhighlighted(diff: &FileDiff, highlights: &Highlights, text: &str, removed: bool) -> String {
    let mut highlighted = vec![false; text.len()];
    for row in diff.hunks().flat_map(|hunk| hunk.rows()) {
        let on_side = match row.kind {
            RowKind::Context { .. } => false,
            RowKind::Removed { .. } => removed,
            RowKind::Added { .. } => !removed,
        };
        if !on_side {
            continue;
        }

        let bytes = row.byte_range();

        match highlights.row(&row) {
            RowHighlight::WholeLine => highlighted[bytes].fill(true),
            RowHighlight::Ranges(ranges) => {
                for range in ranges {
                    highlighted[bytes.start + range.start..bytes.start + range.end].fill(true);
                }
            }
        }
    }

    text.char_indices()
        .filter(|&(index, character)| !highlighted[index] && !is_space(character))
        .map(|(_, character)| character)
        .collect()
}

proptest! {
    #[test]
    fn highlights_lie_on_tokens(
        old in json(),
        new in json(),
        old_layout in layout(),
        new_layout in layout(),
    ) {
        let (old, new) = (PrintedJson::new(&old, old_layout), PrintedJson::new(&new, new_layout));

        let (diff, semantic) = diff_and_highlights(Language::Json, &old.text, &new.text, Limits::default());

        check_ranges(&diff, &semantic, &old, &new);
    }

    /// What the semantic mode leaves without a highlight is the same text on both sides, so every token that only one
    /// side has is highlighted, and a row with such a token has a highlight.
    #[test]
    fn unhighlighted_text_is_the_same_on_both_sides(
        old in json(),
        new in json(),
        old_layout in layout(),
        new_layout in layout(),
    ) {
        let (old, new) = (PrintedJson::new(&old, old_layout), PrintedJson::new(&new, new_layout));

        let (diff, semantic) = diff_and_highlights(Language::Json, &old.text, &new.text, Limits::default());

        // The line diff can pair unchanged lines that hold delimiters of different lists, which no tree diff can keep
        // unchanged, so the semantic mode falls back to the word mode there.
        prop_assume!(semantic.fallbacks.is_empty());
        prop_assert_eq!(
            unhighlighted(&diff, &semantic.highlights, &old.text, true),
            unhighlighted(&diff, &semantic.highlights, &new.text, false),
            "rows: {:#?}",
            marked_rows(&diff, all_hunks(&diff), &semantic.highlights)
        );
    }

    /// Texts with the same tokens differ only in spaces, which the semantic mode never highlights.
    #[test]
    fn same_tokens_give_no_highlights(json in json(), old_layout in layout(), new_layout in layout()) {
        let (old, new) = (PrintedJson::new(&json, old_layout), PrintedJson::new(&json, new_layout));

        let (diff, semantic) = diff_and_highlights(Language::Json, &old.text, &new.text, Limits::default());

        assert_eq!(semantic.fallbacks, []);
        check_ranges(&diff, &semantic, &old, &new);
        for row in diff.hunks().flat_map(|hunk| hunk.rows()) {
            assert_matches!(semantic.highlights.row(&row), RowHighlight::Ranges([]));
        }
    }

    /// Any text in eight of the languages, with any change, gives ranges within the rows, in order, on character
    /// boundaries.
    #[test]
    fn any_change_gives_ranges_within_rows(
        language in select(&[
            Language::Bash,
            Language::Json,
            Language::Markdown,
            Language::Nix,
            Language::Rust,
            Language::Toml,
            Language::TypeScript,
            Language::Yaml,
        ][..]),
        old in "[a-z0-9(){}\\[\\];:,.=+*#`'\" \n\t\u{e9}\u{4e2d}\u{1f600}\u{a0}\u{2003}-]{0,300}",
        replaced_start in any::<Index>(),
        replaced_len in 0..40usize,
        replacement in "[a-z0-9(){}\\[\\];:,.=+*#`'\" \n\t\u{e9}\u{4e2d}\u{1f600}\u{a0}\u{2003}-]{0,40}",
    ) {
        let start = old.floor_char_boundary(replaced_start.index(old.len() + 1));
        let end = old.floor_char_boundary(start + replaced_len);
        let new = format!("{}{replacement}{}", &old[..start], &old[end..]);

        // tree-sitter takes minutes to parse a few of these texts as TypeScript.
        let parse_deadline = Instant::now() + Duration::from_secs(1);
        let Ok((diff, old_tree, new_tree)) = diff_and_trees(language, &old, &new, parse_deadline) else {
            return Err(TestCaseError::reject("the parse takes too long"));
        };
        let not_cancelled = AtomicBool::new(false);
        let semantic =
            highlights(&diff, &old_tree, &new_tree, Limits::default(), far_deadline(), &not_cancelled).unwrap();

        for row in diff.hunks().flat_map(|hunk| hunk.rows()) {
            if let RowHighlight::Ranges(ranges) = semantic.highlights.row(&row) {
                assert!(ranges.iter().all(|range| range.start < range.end && row.text.get(range.clone()).is_some()));
                assert!(ranges.iter().tuple_windows().all(|(a, b)| a.end < b.start));
            }
        }
    }
}
