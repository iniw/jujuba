//! Stacks for the tests, written as constants, and helpers that find and describe their nodes by their keys.

use itertools::Itertools;
use model::{ChangeId, LineNumber, RepoPath, Side};
use strum::IntoEnumIterator;

use crate::{
    EntryKey, Folds, Key, Level, LineKey, Moved, Movement, Node, NodeId, Part, Restored, Selection, SelectionKeys,
    Step, Tree, TreeBuilder, Within,
};

pub struct Commit<'a> {
    pub id: &'static str,

    /// The number of lines of the description, or 0 for a commit without a description.
    pub description_lines: u32,
    pub files: &'a [File<'a>],
}

#[derive(Clone, Copy)]
pub struct File<'a> {
    pub path: &'static str,
    pub hunks: &'a [Hunk<'a>],
}

#[derive(Clone, Copy)]
pub struct Hunk<'a> {
    pub key: &'static str,

    /// The lines of the hunk, each as its side (`-` or `+`) and its number, optionally followed by its number of
    /// tokens, such as `+10 2`.
    pub lines: &'a [&'a str],
}

/// A stack with a file without hunks, and tokens in some lines.
pub const STACK: &[Commit<'_>] = &[
    Commit {
        id: "top",
        description_lines: 2,
        files: &[
            File {
                path: "a.rs",
                hunks: &[
                    Hunk {
                        key: "a1",
                        lines: &["-1", "+1", "+2"],
                    },
                    Hunk {
                        key: "a2",
                        lines: &["+10 2"],
                    },
                ],
            },
            File {
                path: "b.rs",
                hunks: &[],
            },
            File {
                path: "c.rs",
                hunks: &[Hunk {
                    key: "c1",
                    lines: &["+5", "+6 1"],
                }],
            },
        ],
    },
    Commit {
        id: "middle",
        description_lines: 1,
        files: &[File {
            path: "d.rs",
            hunks: &[Hunk {
                key: "d1",
                lines: &["+1"],
            }],
        }],
    },
    Commit {
        id: "bottom",
        description_lines: 1,
        files: &[File {
            path: "e.rs",
            hunks: &[Hunk {
                key: "e1",
                lines: &["+1", "+2"],
            }],
        }],
    },
];

/// A stack whose files are in nested folders, with files outside them, and a commit whose last files are in a folder.
pub const FOLDERS: &[Commit<'_>] = &[
    Commit {
        id: "top",
        description_lines: 1,
        files: &[
            File {
                path: "Cargo.toml",
                hunks: &[],
            },
            File {
                path: "crates/a/lib.rs",
                hunks: &[Hunk {
                    key: "l1",
                    lines: &["+1"],
                }],
            },
            File {
                path: "crates/a/main.rs",
                hunks: &[],
            },
            File {
                path: "crates/b/x/y.rs",
                hunks: &[],
            },
            File {
                path: "z.rs",
                hunks: &[],
            },
        ],
    },
    Commit {
        id: "low",
        description_lines: 1,
        files: &[
            File {
                path: "src/a.rs",
                hunks: &[],
            },
            File {
                path: "src/b.rs",
                hunks: &[],
            },
        ],
    },
];

pub fn build(stack: &[Commit<'_>]) -> Tree<&'static str> {
    fill(Tree::builder(), stack)
}

/// Adds `stack` to `tree`, and builds it.
pub fn fill(mut tree: TreeBuilder<&'static str>, stack: &[Commit<'_>]) -> Tree<&'static str> {
    for commit in stack {
        add(&mut tree, commit);
    }

    tree.build()
}

/// Adds `commit` to `tree`.
pub fn add(tree: &mut TreeBuilder<&'static str>, commit: &Commit<'_>) {
    let mut commit_builder = tree.commit(change_id(commit.id));
    if commit.description_lines > 0 {
        let mut description = commit_builder.description(change_id(commit.id), "text");
        for index in 0..commit.description_lines {
            description.line(LineKey {
                side: Side::New,
                number: LineNumber::from_index(index),
            });
        }
    }

    let mut files = commit_builder.files();
    for file in commit.files {
        let mut file_builder = files.file(repo_path(file.path));
        for hunk in file.hunks {
            let mut hunk_builder = file_builder.hunk(hunk.key);
            for line in hunk.lines {
                let (key, tokens) = line.split_once(' ').unwrap_or((line, "0"));
                let (side, number) = key.split_at(1);
                let side = match side {
                    "-" => Side::Old,
                    "+" => Side::New,
                    _ => panic!("the line {line} starts with its side"),
                };
                let number = LineNumber::from_index(number.parse::<u32>().expect("a line has a number") - 1);
                hunk_builder
                    .line(LineKey { side, number })
                    .tokens(tokens.parse().expect("a line has a number of tokens"));
            }
        }
    }
}

/// A tree with a selection in it, which moves within the whole tree, and the folds of the files pane.
pub struct Outline {
    tree: Tree<&'static str>,
    selection: Selection,
    pub folds: Folds,
}

impl Outline {
    pub fn new(tree: Tree<&'static str>) -> Self {
        Self {
            selection: Selection::node(tree.root()),
            tree,
            folds: Folds::default(),
        }
    }

    pub fn tree(&self) -> &Tree<&'static str> {
        &self.tree
    }

    pub fn head(&self) -> Node<'_, &'static str> {
        self.selection.head(&self.tree)
    }

    pub fn head_part(&self) -> Part<'_, &'static str> {
        self.selection.head_part(&self.tree)
    }

    pub fn anchor(&self) -> Node<'_, &'static str> {
        self.selection.anchor(&self.tree)
    }

    pub fn selected_nodes(&self) -> impl Iterator<Item = Node<'_, &'static str>> {
        self.selection.nodes(&self.tree)
    }

    /// Describes the selected nodes.
    pub fn selected(&self) -> Vec<String> {
        self.selected_nodes().map(describe).collect_vec()
    }

    pub fn selected_at(&self, level: Level) -> impl Iterator<Item = Node<'_, &'static str>> {
        self.selection.at(&self.tree, level).into_iter()
    }

    pub fn covers(&self, id: NodeId) -> bool {
        self.tree.node(id).is_some_and(|node| self.selection.covers(node))
    }

    pub fn go(&mut self, movement: Movement, extending: bool) -> Moved {
        self.selection
            .go(Within::Node(self.tree.root()), &self.folds, movement, extending)
    }

    pub fn select(&mut self, id: NodeId) -> bool {
        let Some(node) = self.tree.node(id) else {
            return false;
        };
        let selection = Selection::node(node);

        std::mem::replace(&mut self.selection, selection) != self.selection
    }

    pub fn extend_to(&mut self, id: NodeId) -> bool {
        self.tree.node(id).is_some_and(|node| {
            self.selection
                .go_to(Within::Node(self.tree.root()), Part::Node(node), true)
        })
    }

    pub fn select_level(&mut self) -> bool {
        self.selection.select_level(Within::Node(self.tree.root()), &self.folds)
    }

    pub fn keys(&self) -> SelectionKeys<&'static str> {
        self.selection.keys(&self.tree)
    }

    pub fn restore(&mut self, keys: &SelectionKeys<&'static str>) -> Restored {
        let (selection, restored) = Selection::restore(&self.tree, keys);
        self.selection = selection;

        restored
    }

    pub fn replace_tree(&mut self, tree: Tree<&'static str>) -> Restored {
        let (selection, restored) = self.selection.carry(&self.tree, &tree);
        (self.tree, self.selection) = (tree, selection);

        restored
    }

    pub fn find_path(&self, path: &[Step<&'static str>]) -> Node<'_, &'static str> {
        self.tree.find(path)
    }

    /// Selects the part that [`describe_part`] describes as `path`.
    pub fn select_part(&mut self, path: &str) {
        self.selection = Selection::part(find_part(&self.tree, path));
    }

    /// Describes the folders of the tree that the selection holds.
    pub fn selected_folders(&self) -> Vec<String> {
        self.tree
            .nodes(Level::Commit)
            .flat_map(|commit| commit.folders())
            .filter(|&folder| self.selection.selects_folder(folder))
            .map(|folder| describe_part(Part::Folder(folder)))
            .collect()
    }
}

/// Returns an outline of `stack` with the node at `path` selected.
pub fn outline_at(stack: &[Commit<'_>], path: &str) -> Outline {
    let mut outline = Outline::new(build(stack));
    let id = find(outline.tree(), path).id();
    outline.select(id);

    outline
}

/// Returns the change ID that the tests call `name`, which has at most 16 bytes: the bytes of the name, followed by
/// zeros up to the 16 bytes of a change ID, in jj's reverse-hex form. [`describe`] turns it back into the name.
pub fn change_id(name: &str) -> ChangeId {
    let mut bytes = [0; 16];
    bytes[..name.len()].copy_from_slice(name.as_bytes());
    let id: String = bytes
        .iter()
        .flat_map(|byte| [byte >> 4, byte & 0xf])
        .map(|digit| char::from(b'z' - digit))
        .collect();

    ChangeId::new(id).expect("16 bytes in reverse-hex form are a change ID")
}

/// Returns `path` as the path of a file, which it must be.
pub fn repo_path(path: &str) -> RepoPath {
    RepoPath::new(path).expect("the path is valid")
}

/// Returns the name that [`change_id`] turned into `id`.
fn name(id: &ChangeId) -> String {
    let bytes = id
        .as_ref()
        .as_bytes()
        .as_chunks()
        .0
        .iter()
        .map(|&[high, low]| (b'z' - high) << 4 | (b'z' - low))
        .take_while(|&byte| byte != 0)
        .collect_vec();

    String::from_utf8(bytes).expect("the name is UTF-8")
}

/// Returns folds with the folders `closed` closed, each named by its path.
pub fn folds(closed: &[&str]) -> Folds {
    let mut folds = Folds::default();
    for &path in closed {
        folds.close(repo_path(path));
    }

    folds
}

/// Returns the part of `tree` that [`describe_part`] describes as `path`: a node, or a folder.
pub fn find_part<'t>(tree: &'t Tree<&'static str>, path: &str) -> Part<'t, &'static str> {
    tree.nodes(Level::Commit)
        .flat_map(|commit| commit.folders())
        .map(Part::Folder)
        .find(|&part| describe_part(part) == path)
        .unwrap_or_else(|| Part::Node(find(tree, path)))
}

/// Describes a node as [`describe`] does, or a folder by its commit and its path with a `/`, such as `top › src/`.
pub fn describe_part(part: Part<'_, &'static str>) -> String {
    match part {
        Part::Node(node) => describe(node),
        Part::Folder(folder) => {
            let commit = describe(folder.first().parent().expect("an entry is in a commit"));
            format!("{commit} › {}/", folder.key())
        }
    }
}

/// Returns the node of `tree` that [`describe`] describes as `path`.
pub fn find<'t>(tree: &'t Tree<&'static str>, path: &str) -> Node<'t, &'static str> {
    Level::iter()
        .flat_map(|level| tree.nodes(level))
        .find(|&node| describe(node) == path)
        .unwrap_or_else(|| panic!("no node is at {path}"))
}

/// Describes a node by the keys of its path from the root, such as `top › a.rs › a2 › +10 › token 1`.
pub fn describe(node: Node<'_, &'static str>) -> String {
    if node.level() == Level::Root {
        return "root".to_owned();
    }

    node.path()
        .skip(1)
        .map(|node| match node.key() {
            Key::Root => unreachable!("the path skips the root"),
            Key::Commit(change) => name(change),
            Key::Entry(EntryKey::Description(_)) => "description".to_owned(),
            Key::Entry(EntryKey::File(path)) => path.to_string(),
            Key::Hunk(key) => (*key).to_owned(),
            Key::Line(LineKey {
                side: Side::Old,
                number,
            }) => format!("-{number}"),
            Key::Line(LineKey {
                side: Side::New,
                number,
            }) => format!("+{number}"),
            Key::Token(index) => format!("token {index}"),
        })
        .join(" › ")
}
