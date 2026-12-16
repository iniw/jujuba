//! Times parsing, reparsing, highlighting and walking large files, and counts their allocations.

use std::{
    fmt::Write,
    sync::{Arc, LazyLock, atomic::AtomicBool},
    time::{Duration, Instant},
};

use divan::{AllocProfiler, Bencher};
use itertools::Itertools as _;
use jujuba_syntax::{Edit, Language, Node, Tree};
use strum::VariantArray;

#[global_allocator]
static ALLOCATOR: AllocProfiler = AllocProfiler::system();

fn main() {
    // Compiling the queries isn't part of what the benchmarks time.
    Language::load_all();
    divan::main();
}

/// A generated file. All inputs are the same in every run.
#[derive(Clone, Copy, Debug, strum::Display, VariantArray)]
enum Input {
    /// Functions, types, doc comments, macros and strings, in 13,300 lines.
    #[strum(to_string = "Rust, 300 KB")]
    Rust,

    /// Paragraphs, lists and code blocks in Rust, TOML and Bash, in 22,000 lines.
    #[strum(to_string = "Markdown, 240 KB")]
    Markdown,
}

impl Input {
    fn language(self) -> Language {
        match self {
            Self::Rust => Language::Rust,
            Self::Markdown => Language::Markdown,
        }
    }

    fn text(self) -> Arc<str> {
        static RUST: LazyLock<Arc<str>> = LazyLock::new(|| {
            let mut text = String::new();
            for index in 0..700 {
                write!(
                    text,
                    "/// Returns the value of item {index}, which `Item{index}::new` builds.
#[derive(Clone, Debug)]
pub struct Item{index} {{
    name: String,
    count: u32,
}}

impl Item{index} {{
    pub fn new(name: &str) -> Self {{
        Self {{ name: name.to_owned(), count: {index} }}
    }}

    fn value(&self) -> Option<u32> {{
        let doubled = self.count.checked_mul(2)?;
        println!(\"{{}}: {{doubled}}\\n\", self.name);
        Some(doubled + 1)
    }}
}}

"
                )
                .expect("writing to a `String` succeeds");
            }

            text.into()
        });
        static MARKDOWN: LazyLock<Arc<str>> = LazyLock::new(|| {
            let mut text = String::new();
            for index in 0..1000 {
                write!(
                    text,
                    "## Section {index}

Some *emphasis*, **strong** text, `code` and a [link](https://example.com/{index}).

- an item
- another item

```rust
fn item_{index}() -> u32 {{
    {index}
}}
```

```toml
[package]
name = \"item-{index}\"
```

```sh
echo {index} | wc -l
```

"
                )
                .expect("writing to a `String` succeeds");
            }

            text.into()
        });

        match self {
            Self::Rust => RUST.clone(),
            Self::Markdown => MARKDOWN.clone(),
        }
    }

    fn tree(self) -> Tree {
        parse(self.language(), self.text())
    }
}

fn parse(language: Language, text: Arc<str>) -> Tree {
    let deadline = Instant::now() + Duration::from_secs(60);

    Tree::parse(language, text, deadline, &AtomicBool::new(false)).expect("the input parses before the deadline")
}

#[divan::bench(args = Input::VARIANTS)]
fn parse_from_scratch(bencher: Bencher, input: Input) {
    let text = input.text();
    bencher.bench(|| parse(input.language(), text.clone()));
}

/// A line inserted into an input before it is reparsed.
#[derive(Clone, Copy, Debug, strum::Display)]
enum Insertion {
    #[strum(to_string = "{0}, at the start")]
    Start(Input),

    #[strum(to_string = "{0}, on the second line")]
    SecondLine(Input),

    #[strum(to_string = "{0}, in the middle")]
    Middle(Input),
}

#[divan::bench(args = [
    Insertion::Start(Input::Rust),
    Insertion::SecondLine(Input::Rust),
    Insertion::Middle(Input::Rust),
    Insertion::Start(Input::Markdown),
    Insertion::SecondLine(Input::Markdown),
    Insertion::Middle(Input::Markdown),
])]
fn reparse_after_an_inserted_line(bencher: Bencher, insertion: Insertion) {
    const LINE: &str = "// x\n";

    let (Insertion::Start(input) | Insertion::SecondLine(input) | Insertion::Middle(input)) = insertion;
    let tree = input.tree();
    let text = tree.text();
    let at = match insertion {
        Insertion::Start(_) => 0,
        Insertion::SecondLine(_) => text.find('\n').map_or(0, |newline| newline + 1),
        Insertion::Middle(_) => text[..text.len() / 2].rfind('\n').map_or(0, |newline| newline + 1),
    };
    let new_text: Arc<str> = format!("{}{LINE}{}", &text[..at], &text[at..]).into();
    let edits = [Edit {
        old: at..at,
        new: at..at + LINE.len(),
    }];
    let deadline = Instant::now() + Duration::from_secs(600);
    let not_cancelled = AtomicBool::new(false);

    bencher.bench(|| tree.reparse(new_text.clone(), &edits, deadline, &not_cancelled));
}

#[divan::bench(args = Input::VARIANTS)]
fn highlight_the_whole_file(bencher: Bencher, input: Input) {
    let tree = input.tree();
    bencher.bench(|| tree.highlights(0..tree.text().len()).count());
}

/// Highlights 50 lines in the middle of the file, as a view of them does.
#[divan::bench(args = Input::VARIANTS)]
fn highlight_50_lines(bencher: Bencher, input: Input) {
    let tree = input.tree();
    let text = tree.text();
    let start = text[..text.len() / 2].rfind('\n').map_or(0, |newline| newline + 1);
    let end = text[start..]
        .match_indices('\n')
        .nth(49)
        .map_or(text.len(), |(newline, _)| start + newline + 1);
    bencher.bench(|| tree.highlights(start..end).count());
}

/// Highlights an empty range, which shows the cost of a call.
#[divan::bench(args = Input::VARIANTS)]
fn highlight_an_empty_range(bencher: Bencher, input: Input) {
    let tree = input.tree();
    let middle = tree.text().len() / 2;
    bencher.bench(|| tree.highlights(middle..middle).count());
}

/// Visits every node, across the injected trees.
#[divan::bench(args = Input::VARIANTS)]
fn walk_the_whole_tree(bencher: Bencher, input: Input) {
    let tree = input.tree();
    bencher.bench(|| {
        let mut nodes: Vec<Node<'_>> = vec![tree.root()];
        let mut count = 0;
        while let Some(node) = nodes.pop() {
            count += 1;
            nodes.extend(node.children());
        }

        count
    });
}

/// Goes down from the root to the leaf at the middle of the file, as the semantic diff does to the nodes around a
/// hunk.
#[divan::bench(args = Input::VARIANTS)]
fn seek_the_leaf_in_the_middle(bencher: Bencher, input: Input) {
    let tree = input.tree();
    let middle = tree.text().len() / 2;
    bencher.bench(|| {
        let mut node = tree.root();
        let mut depth = 0;
        while let Some(child) = node.children_from(middle).next() {
            node = child;
            depth += 1;
        }

        depth
    });
}

/// Visits the nodes of 50 lines in the middle of the file, and none outside of them.
#[divan::bench(args = Input::VARIANTS)]
fn walk_50_lines(bencher: Bencher, input: Input) {
    let tree = input.tree();
    let text = tree.text();
    let start = text[..text.len() / 2].rfind('\n').map_or(0, |newline| newline + 1);
    let end = text[start..]
        .match_indices('\n')
        .nth(49)
        .map_or(text.len(), |(newline, _)| start + newline + 1);
    bencher.bench(|| {
        let mut nodes: Vec<Node<'_>> = vec![tree.root()];
        let mut count = 0;
        while let Some(node) = nodes.pop() {
            count += 1;
            nodes.extend(
                node.children_from(start)
                    .take_while(|child| child.byte_range().start < end),
            );
        }

        count
    });
}

/// A file whose seeks are long: a Rust list of 340,000 elements, or 3,000 functions that each call a macro, whose
/// arguments are injected.
#[derive(Clone, Copy, Debug, strum::Display, VariantArray)]
enum Seek {
    #[strum(to_string = "a list of 340,000 elements")]
    LongList,

    #[strum(to_string = "3,000 macros")]
    ManyInjections,
}

/// Goes down from the root to the leaf in the middle of the file, where the semantic diff seeks a change.
#[divan::bench(args = Seek::VARIANTS)]
fn seek_the_leaf_in_the_middle_of(bencher: Bencher, seek: Seek) {
    let text: String = match seek {
        Seek::LongList => {
            let elements = (0..340_000).map(|index| index.to_string()).join(", ");

            format!("const L: [u32; 340000] = [{elements}];\n")
        }
        Seek::ManyInjections => (0..3_000)
            .map(|index| format!("fn f{index}() {{\n    println!(\"{{}}\", {index});\n}}\n"))
            .collect(),
    };
    let tree = parse(Language::Rust, text.into());
    let middle = tree.text().len() / 2;
    bencher.bench(|| {
        let mut node = tree.root();
        let mut depth = 0;
        while let Some(child) = node.children_from(middle).next() {
            node = child;
            depth += 1;
        }

        depth
    });
}
