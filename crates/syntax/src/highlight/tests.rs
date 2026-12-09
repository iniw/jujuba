use std::{
    ops::Range,
    sync::atomic::AtomicBool,
    time::{Duration, Instant},
};

use indoc::indoc;
use itertools::Itertools;
use rstest::rstest;

use crate::{Kind, Language, Span, Tree};

fn parse(language: Language, text: &str) -> Tree {
    let deadline = Instant::now() + Duration::from_secs(600);

    Tree::parse(language, text.into(), deadline, &AtomicBool::new(false)).unwrap()
}

/// The text and the kind of each span of the whole file.
fn highlighted(tree: &Tree) -> Vec<(&str, Kind)> {
    tree.highlights(0..tree.text().len())
        .map(|span| {
            (
                &tree.text()[span.range.start as usize..span.range.end as usize],
                span.kind,
            )
        })
        .collect()
}

const RUST: &str = indoc! {r#"
    /// Docs.
    fn main() {
        let x: u32 = 42; // note
        println!("hi\n");
    }
"#};

/// Each case lists some of the spans that the text must have, in order.
#[rstest]
#[case::rust(Language::Rust, RUST, &[
    ("/// Docs.\n", Kind::Comment),
    ("fn", Kind::Keyword),
    ("main", Kind::Function),
    ("u32", Kind::Type),
    ("42", Kind::Number),
    ("// note", Kind::Comment),
    ("println!", Kind::Function),
    ("\"hi", Kind::String),
    ("\\n", Kind::Escape),
])]
#[case::markdown(Language::Markdown, "# Title\n\nSome *em*, **strong** and `code`.\n\n- item\n", &[
    ("# Title\n", Kind::Heading),
    ("em", Kind::Emphasis),
    ("strong", Kind::Strong),
    ("code", Kind::Code),
    ("- ", Kind::ListMarker),
])]
#[case::toml(Language::Toml, "[package]\nname = \"x\" # c\n", &[
    ("package", Kind::Type),
    ("name", Kind::Property),
    ("\"x\"", Kind::String),
    ("# c", Kind::Comment),
])]
#[case::json(Language::Json, "{\"a\": [1, true]}\n", &[
    ("\"a\"", Kind::Property),
    ("1", Kind::Number),
    ("true", Kind::Constant),
])]
#[case::yaml(Language::Yaml, "key: value\n", &[("key", Kind::Property), ("value", Kind::String)])]
#[case::bash(Language::Bash, "echo \"$HOME\" | wc -l\n", &[
    ("echo", Kind::Function),
    ("HOME", Kind::Variable),
    ("|", Kind::Operator),
])]
#[case::nix(Language::Nix, "{ pkgs }: { x = pkgs.hello; }\n", &[
    ("pkgs", Kind::Variable),
    ("x", Kind::Property),
    ("hello", Kind::Property),
])]
#[case::typescript(Language::TypeScript, "function f(a: number) { return a; }\n", &[
    ("function", Kind::Keyword),
    ("f", Kind::Function),
    ("number", Kind::Type),
])]
#[case::tsx(Language::Tsx, "const e = <div className=\"a\" />;\n", &[
    ("div", Kind::Tag),
    ("className", Kind::Attribute),
])]
#[case::javascript(Language::JavaScript, "import x from 'y';\n", &[("import", Kind::Keyword), ("'y'", Kind::String)])]
#[case::jsx(Language::Jsx, "const e = <App x={1} />;\n", &[("App", Kind::Constructor), ("x", Kind::Attribute)])]
#[case::revset(Language::Revset, "trunk()..@ & ~description(glob:\"wip*\")", &[
    ("trunk", Kind::Function),
    ("..", Kind::Operator),
    ("@", Kind::Variable),
    ("&", Kind::Operator),
    ("~", Kind::Operator),
    ("description", Kind::Function),
    ("glob", Kind::Keyword),
    ("\"wip*\"", Kind::String),
])]
#[case::dockerfile(Language::Dockerfile, "FROM alpine\nRUN echo hi\n", &[
    ("FROM", Kind::Keyword),
    ("RUN", Kind::Keyword),
    ("echo", Kind::Function),
])]
#[case::helm(Language::Helm, "name: {{ .Values.name }}\n", &[
    ("name", Kind::Property),
    ("Values", Kind::Property),
])]
#[case::starlark(Language::Starlark, "load(\"//build:rules.bzl\", \"rule\")\n", &[
    ("load", Kind::Keyword),
    ("\"//build:rules.bzl\"", Kind::String),
])]
#[case::xml(Language::Xml, "<project name=\"example\" />\n", &[
    ("project", Kind::Tag),
    ("name", Kind::Property),
    ("example", Kind::String),
])]
#[case::diff(Language::Diff, "--- a/file\n+++ b/file\n@@ -1 +1 @@\n-before\n+after\n", &[
    ("-before", Kind::DiffDeletion),
    ("+after", Kind::DiffAddition),
])]
fn captures_map_to_kinds(#[case] language: Language, #[case] text: &str, #[case] expected: &[(&str, Kind)]) {
    let tree = parse(language, text);

    let spans = highlighted(&tree);

    let mut remaining = spans.iter();
    for expected in expected {
        assert!(
            remaining.any(|span| span == expected),
            "{expected:?} is missing or out of order in {spans:?}"
        );
    }
}

#[test]
fn a_go_declaration_after_many_line_comments_keeps_its_highlighting() {
    let comments = "// comment\n".repeat(500);
    let text = format!("package main\n{comments}func main() {{}}\n");
    let deadline = Instant::now() + Duration::from_secs(1);
    let tree = Tree::parse(Language::Go, text.into(), deadline, &AtomicBool::new(false)).unwrap();

    assert!(highlighted(&tree).contains(&("func", Kind::Keyword)));
}

#[test]
fn code_blocks_in_markdown_are_highlighted_in_their_language() {
    let markdown = r#"
```rust,ignore
fn main() {}
```

```toml
b = 1
```

```
#!/bin/sh
echo hi
```

```python
def f(): pass
```

```json5
{name: 'example',}
```

```jsonc
{"enabled": true,}
```

```mermaid
flowchart TD
    A --> B
```

```fish
set value 1
```
"#;
    let tree = parse(Language::Markdown, markdown);

    let spans = highlighted(&tree);

    let mut remaining = spans.iter();
    for expected in [
        ("fn", Kind::Keyword),
        ("main", Kind::Function),
        ("b", Kind::Property),
        ("echo", Kind::Function),
        ("def", Kind::Keyword),
        ("name", Kind::Property),
        ("\"enabled\"", Kind::Property),
        ("flowchart", Kind::Keyword),
        // An unknown language leaves the code as it is.
        ("\nset value 1\n", Kind::Code),
    ] {
        assert!(
            remaining.any(|span| *span == expected),
            "{expected:?} is missing or out of order in {spans:?}"
        );
    }
}

/// The shebang of injected code chooses its language, as it does for a file.
#[rstest]
#[case::markdown_code_block_with_env_and_a_variable(
    Language::Markdown,
    "```\n#!/usr/bin/env NODE_ENV=test node\nlet x = 1;\n```\n",
    ("let", Kind::Keyword),
)]
#[case::markdown_code_block_with_env_and_an_option(
    Language::Markdown,
    "```\n#!/usr/bin/env -u FOO bash\necho hi\n```\n",
    ("echo", Kind::Function),
)]
#[case::nix_shell_in_a_quoted_code_block(
    Language::Markdown,
    "> ```\n> #!/usr/bin/env nix-shell\n> #! nix-shell -i bash -p hello\n> echo hi\n> ```\n",
    ("echo", Kind::Function),
)]
#[case::shebang_after_a_blank_line_of_a_quoted_code_block(
    Language::Markdown,
    "> ```\n>\n> #!/bin/sh\n> echo hi\n> ```\n",
    ("echo", Kind::Function),
)]
#[case::nix_string_with_nix_shell(
    Language::Nix,
    "{ a = ''\n  #!/usr/bin/env nix-shell\n  #! nix-shell -i bash\n  echo hi\n''; }\n",
    ("echo", Kind::Function),
)]
fn the_shebang_of_injected_code_chooses_its_language(
    #[case] language: Language,
    #[case] text: &str,
    #[case] expected: (&str, Kind),
) {
    let tree = parse(language, text);

    let spans = highlighted(&tree);

    assert!(spans.contains(&expected), "{expected:?} is missing from {spans:?}");
}

/// The spans of `range` of a Rust file, and those of the whole file cut to the range.
fn spans_of_the_range_and_of_the_whole_file(text: &str, range: Range<usize>) -> (Vec<Span>, Vec<Span>) {
    let tree = parse(Language::Rust, text);
    let (start, end) = (range.start as u32, range.end.min(text.len()) as u32);

    let spans = tree.highlights(range).collect_vec();

    let cut = tree
        .highlights(0..text.len())
        .filter_map(|span| {
            let cut = span.range.start.max(start)..span.range.end.min(end);

            (!cut.is_empty()).then_some(Span {
                range: cut,
                kind: span.kind,
            })
        })
        .collect_vec();

    (spans, cut)
}

/// The spans of a range are those of the whole file, cut to the range, so that highlighting the visible rows gives
/// the same result as highlighting the whole file.
#[rstest]
#[case::empty(30..30)]
#[case::from_the_middle_of_a_comment(4..20)]
#[case::from_the_middle_of_a_string(66..72)]
#[case::one_line(22..51)]
#[case::past_the_end(50..1000)]
fn a_range_has_the_spans_of_the_whole_file_within_it(#[case] range: Range<usize>) {
    let (spans, cut) = spans_of_the_range_and_of_the_whole_file(RUST, range);

    assert_eq!(spans, cut);
}

/// A capture that starts before a range and covers many others, such as a `derive` of many names, leaves the spans of
/// the range those of the whole file, up to the limit of matches that tree-sitter tracks at once.
#[test]
fn a_range_in_a_long_derive_has_the_spans_of_the_whole_file_within_it() {
    let names = (0..300).map(|index| format!("T{index}")).join(", ");
    let text = format!("#[derive({names})]\nstruct S;\n");
    let last_name = text.find("T299").unwrap();

    let (spans, cut) = spans_of_the_range_and_of_the_whole_file(&text, last_name..text.len());

    assert_eq!(spans, cut);
}
