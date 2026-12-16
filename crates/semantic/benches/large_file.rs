//! Times the semantic diff of generated files with changes of different shapes, from common edits to the cases that
//! need the most work under the default limits, and counts its allocations.

use std::fmt::Write as _;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use divan::{AllocProfiler, Bencher};
use itertools::Itertools;
use jujuba_diff::FileDiff;
use jujuba_semantic::Limits;
use jujuba_syntax::{Edit, Language, Tree};
use strum::VariantArray;

#[global_allocator]
static ALLOCATOR: AllocProfiler = AllocProfiler::system();

fn main() {
    divan::main();
}

/// A pair of texts to diff. All inputs are the same in every run.
#[derive(Clone, Copy, Debug, strum::Display, VariantArray)]
enum Input {
    /// A file of 1,000 functions, of which every 10th changed in one of 10 ways.
    #[strum(to_string = "300 KB, 100 edits of 10 kinds")]
    ScatteredEdits,

    /// A function whose 2,000 statements moved into an `if` block, so that every line of it changed.
    #[strum(to_string = "2,000 statements wrapped in an if")]
    ReindentedBlock,

    /// A call whose arguments all changed, which gives the search many paths of almost the same cost, so that it finds
    /// almost as many vertices as the default limit allows.
    #[strum(to_string = "360 arguments replaced, near the vertex limit")]
    NearVertexLimit,

    /// Blank lines added between the functions of a file with a macro in each. Each blank line is a change of spaces
    /// in the root, which also holds the injected arguments of all macros.
    #[strum(to_string = "1 MB, 3,000 blank lines added")]
    BlankLines,

    /// A line inserted in the middle of a list, whose node has hundreds of thousands of children.
    #[strum(to_string = "1 MB, a line inserted into a list")]
    LongList,

    /// Lines inserted near the start and near the end of a list, whose node has hundreds of thousands of children, so
    /// that one scope holds both changes.
    #[strum(to_string = "1 MB, two lines inserted far apart into a list")]
    LongListTwoLines,

    /// Long strings that changed in one character each, whose words the search compares pair by pair.
    #[strum(to_string = "1 MB, 340 long strings changed")]
    LongStrings,

    /// An expression nested 20,000 deep, with every second term changed.
    #[strum(to_string = "250 KB, 10,000 changes 20,000 deep")]
    DeepExpression,
}

impl Input {
    fn texts(self) -> (String, String) {
        match self {
            Self::ScatteredEdits => {
                let old = (0..1000).map(|index| function(index, None)).join("\n");
                let new = (0..1000)
                    .map(|index| function(index, (index % 10 == 0).then_some(index / 10 % 10)))
                    .join("\n");

                (old, new)
            }
            Self::ReindentedBlock => {
                let statements = |indent: &str| {
                    (0..2000)
                        .map(|index| format!("{indent}let value_{index} = compute({index}, \"step {index}\");\n"))
                        .join("")
                };

                (
                    format!("fn run() {{\n{}}}\n", statements("    ")),
                    format!("fn run() {{\n    if enabled {{\n{}    }}\n}}\n", statements("        ")),
                )
            }
            Self::NearVertexLimit => {
                let call = |prefix: &str| {
                    let arguments = (0..360).map(|index| format!("{prefix}{index}")).join(", ");

                    format!("fn run() {{\n    call({arguments});\n}}\n")
                };

                (call("old_"), call("new_"))
            }
            Self::BlankLines => {
                let functions = |blank_lines: &str| {
                    (0..3100)
                        .map(|index| {
                            function(index, None).replace("    total\n", "    println!(\"{total}\");\n    total\n")
                        })
                        .join(blank_lines)
                };

                (functions("\n"), functions("\n\n"))
            }
            Self::LongList => {
                let list = |inserted: &str| {
                    let mut text = String::from("const X: &[u8] = &[\n");
                    for index in 0..340_000 {
                        text.push_str(if index == 170_000 { inserted } else { "0,\n" });
                    }

                    text + "];\n"
                };

                (list("0,\n"), list("0,\n1,\n"))
            }
            Self::LongListTwoLines => {
                let list = |inserted: &str| {
                    let mut text = String::from("const X: &[u8] = &[\n");
                    for index in 0..340_000 {
                        text.push_str(if index == 10 || index == 339_990 {
                            inserted
                        } else {
                            "0,\n"
                        });
                    }

                    text + "];\n"
                };

                (list("0,\n"), list("0,\n1,\n"))
            }
            Self::LongStrings => {
                let strings = |changed: bool| {
                    let mut text = String::from("const BLOBS: &[&str] = &[\n");
                    for string in 0..340 {
                        let letters = (0..2900).map(|index| char::from(b'a' + ((string * 7 + index * 13) % 16) as u8));
                        let mut letters = letters.collect::<String>();

                        if changed {
                            letters.replace_range(1450..1451, "z");
                        }

                        writeln!(text, "    \"{letters}\",").unwrap();
                    }

                    text + "];\n"
                };

                (strings(false), strings(true))
            }
            Self::DeepExpression => {
                let expression = |changed: bool| {
                    let terms = (1..20_000)
                        .map(|index| format!("    + {}{index}\n", if changed && index % 2 == 1 { "b" } else { "a" }))
                        .join("");

                    format!("fn run() -> u32 {{\n    a0\n{terms}}}\n")
                };

                (expression(false), expression(true))
            }
        }
    }
}

/// A function of about 300 bytes, changed in the way `edit` picks.
fn function(index: usize, edit: Option<usize>) -> String {
    let comment = if edit == Some(0) { "Adds up" } else { "Computes" };
    let label = if edit == Some(1) { "entry" } else { "label" };
    let factor = if edit == Some(2) { "scale" } else { "factor" };
    let operator = if edit == Some(3) { "*" } else { "+" };
    let call = if edit == Some(4) {
        format!("helper_{index}(\n                value,\n                \"{label} {index}\",\n            )")
    } else {
        format!("helper_{index}(value, \"{label} {index}\")")
    };

    let body = format!(
        "    let mut total = 0;\n    for value in input {{\n        if *value % {} == 0 {{\n            total {operator}= value \
         * {factor};\n        }} else {{\n            total -= {call};\n        }}\n    }}\n",
        index % 7 + 2,
    );
    let body = match edit {
        Some(5) => body.replace(
            "    let mut total = 0;\n",
            "    let mut total = 0;\n    let start = now();\n",
        ),
        Some(6) => body.replace("    let mut total = 0;\n", ""),
        Some(7) => {
            let indented = body.lines().map(|line| format!("    {line}\n")).join("");

            format!("    if enabled {{\n{indented}    }}\n")
        }
        Some(8) => body.replace("% ", "%\n            "),
        _ => body,
    };

    let result = if edit == Some(9) { "total.min(limit)" } else { "total" };

    format!(
        "/// {comment} the value number {index}.\nfn function_{index}(input: &[u32], {factor}: u32) -> u32 {{\n{body}    \
         {result}\n}}\n"
    )
}

fn far_deadline() -> Instant {
    Instant::now() + Duration::from_secs(600)
}

#[divan::bench(args = Input::VARIANTS)]
fn semantic_highlights(bencher: Bencher, input: &Input) {
    let (old, new) = input.texts();
    let diff = FileDiff::new(old.as_str(), new.as_str()).unwrap();
    let not_cancelled = AtomicBool::new(false);
    let old_tree = Tree::parse(Language::Rust, old.into(), far_deadline(), &not_cancelled).unwrap();
    let edits = diff
        .edits()
        .map(|edit| Edit {
            old: edit.old,
            new: edit.new,
        })
        .collect_vec();
    let new_tree = old_tree
        .reparse(new.into(), &edits, far_deadline(), &not_cancelled)
        .unwrap();
    let highlights = || {
        jujuba_semantic::highlights(
            &diff,
            &old_tree,
            &new_tree,
            Limits::default(),
            far_deadline(),
            &not_cancelled,
        )
    };
    // A change that falls back to the word highlights would time the word mode instead.
    assert_eq!(highlights().unwrap().fallbacks, []);

    bencher.bench(highlights);
}
