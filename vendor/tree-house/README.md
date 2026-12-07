# tree-house

The `bindings` and `highlighter` crates of [tree-house](https://github.com/helix-editor/tree-house), helix's library
for tree-sitter, copied from revision `cdaa1913bda634301068f7050f900f1cccde2f4c`. They are licensed under the Mozilla
Public License 2.0, whose text is in `LICENSE`, and the tree-sitter C library in `bindings/vendor` under the MIT
license.

jujuba vendors them rather than depending on the crates.io release, because the release can't cancel a parse, and
because jujuba needs the local changes below. To update, copy the two directories from a newer revision, apply the
changes again, and update the revision here.

## Local changes

Comments that start with `jujuba:` mark the changes.

- The injections and locals queries stop at the deadline and when the cancellation flag is set, as the parse already
  does. Without that, the injections query of a broken Nix file of 118 KB ran 2.7 s past a deadline of 100 ms and
  couldn't be cancelled. `bindings` gains `with_query_progress`, which runs the queries of a closure with a progress
  callback (`ts_query_cursor_exec_with_options`), and `Syntax::parse` runs the queries of each layer in it. After a
  stopped parse, the `Syntax` can lack layers, so the caller should drop it rather than parse again. In tree-sitter's
  `query.c`, a query that the callback stops halts, because `ts_query_cursor_next_capture` otherwise advanced it
  again while a finished match waited, and the callback runs every 10 operations rather than 100, which costs no
  measurable time. `Syntax::edit_until` edits the trees until a callback says to stop, because each edit takes as
  long as a tree is deep, and 5,000 edits of a sum of 10,000 terms took 24 s.
- The highlighter reads a `&str` rather than a ropey `RopeSlice`, through `bindings`' new `StrInput`, because creating
  a `RopeSlice` of a `&str` counts its characters and lines, which cost each highlight of a 3 MB file 310 µs.
- `TREE_SITTER_MATCH_LIMIT` is 4096 rather than 256, as its comment explains.
- `Injection` has the range and the kind of the node that its text comes from, `node_range` and `node_kind`, so that a
  walk of the trees can put the injected tree in place of that node's children. The range of the injection's text
  alone doesn't tell, because every ancestor of the node holds that text too, and the range alone doesn't either,
  because an ancestor can have the same range, such as YAML's `block_node` around a `block_scalar`. A reparse that
  keeps an injection of more than 1 KB, which an edit only partly touches, now also compares the node, because edits
  only map its range approximately.
- An injection that a shebang chooses hands the loader the injected text from the shebang on, rather than the program
  that a regex takes from the shebang, so that the loader can read the shebang as it does for a file, with the options
  of `env` and the `#! nix-shell` lines.
- `ts_tree_cursor_goto_first_child_for_byte` in tree-sitter's `tree_cursor.c` goes on with the following children
  when a hidden child that ends after the offset holds no visible child that does, rather than give up. It gave up
  in Markdown's trees and in injected trees, so a seek missed children that it should have found.
- `highlighter/Cargo.toml` allows the `deprecated` lint, because kstring 2.0.5 deprecates `KString`, and jujuba's
  build denies warnings.
