# Queries

The queries in this directory are copied unchanged from the `runtime/queries` directory of
[mitos](https://github.com/mitos-editor/mitos), a fork of helix, at revision `1c114596aa80e332aee3d5f59b996ee67a60ccf5`.
They are the highlights and injections queries of the languages that jujuba supports, together with the directories
that they inherit from (`ecma`, `_javascript`, `_jsx` and `_typescript`). Paths in the queries' comments refer to
mitos's repository.

The locals queries are left out, because they take a fifth of the time of a parse and only change the kind of a few
variables. Without them, the patterns of the JavaScript and TypeScript queries that skip local variables
(`#is-not? local`) match those too.

To update the queries, copy them from a newer revision of mitos, in the same commit that updates the grammars to the
revisions that mitos pins, and update the revisions here and in the workspace's `Cargo.toml`.

## Licenses

The queries are licensed under the Mozilla Public License 2.0:

> This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not
> distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

`markdown/injections.scm` and `markdown.inline/highlights.scm` say that they come from nvim-treesitter, whose queries
are licensed under the Apache License 2.0, but name no license themselves. A part of `yaml/injections.scm` comes from
nvim-treesitter too, under the Apache License 2.0, as the file says.

## Grammar versions

A query only compiles against a grammar that has every node type and field that it names, so the queries must match
the revisions of the grammars. As of 2026-12-04, each grammar is the newest revision of its repository, which is also
the revision that mitos pins in its `languages.toml`, except for YAML. The dependency is a crate on crates.io or the
grammar's repository:

| Queries                       | Grammar repository                          | Revision  | Dependency                      |
| ----------------------------- | ------------------------------------------- | --------- | ------------------------------- |
| `bash`                        | `tree-sitter/tree-sitter-bash`              | `a06c2e4` | `tree-sitter-bash` 0.25.1       |
| `javascript`, `jsx`           | `tree-sitter/tree-sitter-javascript`        | `58404d8` | `tree-sitter-javascript` 0.25.0 |
| `jjrevset`                    | `bryceberger/tree-sitter-jjrevset`          | `d9af239` | git                             |
| `json`                        | `tree-sitter/tree-sitter-json`              | `254c42a` | git                             |
| `markdown`, `markdown.inline` | `tree-sitter-grammars/tree-sitter-markdown` | `41ff24a` | `tree-sitter-md` 0.5.4          |
| `nix`                         | `numtide/tree-sitter-nix`                   | `381ec8d` | git                             |
| `rust`                        | `tree-sitter/tree-sitter-rust`              | `77a3747` | `tree-sitter-rust` 0.24.2       |
| `toml`                        | `tree-sitter-grammars/tree-sitter-toml`     | `64b5683` | `tree-sitter-toml-ng` 0.7.0     |
| `typescript`, `tsx`           | `tree-sitter/tree-sitter-typescript`        | `75b3874` | `tree-sitter-typescript` 0.23.2 |
| `yaml`                        | `tree-sitter-grammars/tree-sitter-yaml`     | `a1c4812` | git                             |

The crates.io releases of Bash, Markdown and TOML were published from these revisions. Those of JavaScript and
TypeScript were published from older revisions, and that of Rust from a commit that its repository doesn't have, but
their `parser.c`, `scanner.c` and `node-types.json` are the same as at these revisions. The releases of JSON, Nix and
YAML are older than the revisions, and jj's revsets have no release, so those grammars come from their repositories as
git dependencies.

bryceberger's grammar is the only tree-sitter grammar for jj's revsets, and nvim-treesitter has no queries for it.

numtide's fork of the Nix grammar is ahead of nix-community's original with newer syntax, such as the pipe operators.
For YAML, helix and mitos pin ikatyang's original grammar, which is no longer maintained, while nvim-treesitter pins
the maintained fork in tree-sitter-grammars. The fork has the node types that the queries use, so the queries stay
those of mitos rather than nvim-treesitter's, which use Neovim's predicates and capture names.
