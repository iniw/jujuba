use std::{collections::HashMap, iter, ops::Range};

use itertools::{Either, Itertools};
use tree_house::{Injection, Layer, Syntax};
use tree_house_bindings::Node as TreeSitterNode;

use crate::{Language, language::Grammar};

#[cfg(test)]
mod tests;

/// A node of a [`Tree`](crate::Tree), in which the trees of injected languages take the place of the text that they
/// were parsed from. For example, the code block of a Markdown file has the nodes of the code's language as its
/// children.
///
/// An injection can cover several ranges of text, such as the lines of a code block in a block quote, without the
/// quote's markers in between. A node of the injected tree that crosses from one range to the next appears once in
/// each range, cut to the range, with the children that lie in that range. So every node of the injected tree appears
/// where its text is, between the nodes of the text around it. A node without text at the end of a range, such as a
/// token that the parser inserted at the end of a quoted line, is absent when its parent starts there too, because
/// its parent has no text in that range and is cut away.
#[derive(Clone)]
pub struct Node<'tree> {
    syntax: &'tree Syntax,

    hosts: &'tree Hosts,

    /// The tree that the node belongs to: the file's own tree, or the tree of an injected language.
    layer: Layer,

    node: TreeSitterNode<'tree>,

    /// The part of the node's text that this `Node` covers: all of it, or the part in one range of an injection.
    range: Range<u32>,
}

impl<'tree> Node<'tree> {
    /// The root of `syntax`'s own tree, whose injections `hosts` holds.
    pub(crate) fn root(syntax: &'tree Syntax, hosts: &'tree Hosts) -> Self {
        let node = syntax.tree().root_node();

        Self {
            syntax,
            hosts,
            layer: syntax.root(),
            range: node.byte_range(),
            node,
        }
    }

    /// The node's type in its grammar, such as `function_item`, or for an anonymous node its text, such as `{`.
    pub fn kind(&self) -> &'tree str {
        self.node.kind()
    }

    /// The language that parsed this node, which can be an injection into the file.
    pub fn language(&self) -> Language {
        match Grammar::from(self.syntax.layer(self.layer).language) {
            Grammar::Language(language) => language,
            Grammar::MarkdownInline => Language::Markdown,
        }
    }

    /// Whether the node's type has a name in its grammar. Anonymous nodes are the keywords and punctuation that a
    /// grammar spells out, such as `fn` or `{`.
    pub fn is_named(&self) -> bool {
        self.node.is_named()
    }

    /// Whether the node is an `ERROR` node, which holds text that the parser couldn't fit into the grammar.
    pub fn is_error(&self) -> bool {
        // tree-sitter gives `ERROR` nodes the largest symbol.
        self.node.kind_id() == u16::MAX
    }

    /// Whether the parser inserted the node for a token that the text lacks, such as the type in `fn f(a: ) {}`. The
    /// node has no text, and can be named or anonymous.
    pub fn is_missing(&self) -> bool {
        self.node.is_missing()
    }

    /// Whether the node belongs to the tree of a language injected into the file, such as the code of a Markdown code
    /// block, or the arguments of a Rust macro, which the queries parse as a Rust file. Such a tree can have errors and
    /// missing nodes where the file has none, because its text is only a fragment, such as the `x` of `assert!(x)`.
    pub fn is_injected(&self) -> bool {
        self.layer != self.syntax.root()
    }

    /// The bytes of the text that the node covers.
    pub fn byte_range(&self) -> Range<usize> {
        self.range.start as usize..self.range.end as usize
    }

    /// Whether the node has children. For most nodes, this doesn't iterate over the children.
    pub fn has_children(&self) -> bool {
        if self.range == self.node.byte_range() && !self.hosts_injections() {
            self.node.child_count() > 0
        } else {
            self.children().next().is_some()
        }
    }

    /// The node's children, in the order of the text.
    ///
    /// Where the node holds text that a language is injected into, such as the content of a Markdown code block, the
    /// nodes of the injected tree replace the node's own children there.
    pub fn children(&self) -> impl Iterator<Item = Node<'tree>> + use<'tree> {
        self.children_from(self.range.start as usize)
    }

    /// The node's children from the one that contains `byte` onward, or from the first one after `byte` if none
    /// contains it. A child without text at `byte` comes first. Unless the node holds injected text, this finds that
    /// child in time logarithmic in the number of children, so a walk can go down to the nodes around an offset
    /// cheaply, even in a long list, and take the children between two offsets with [`Iterator::take_while`].
    pub fn children_from(&self, byte: usize) -> impl Iterator<Item = Node<'tree>> + use<'tree> {
        let Self {
            syntax, hosts, layer, ..
        } = *self;
        let range = self.range.clone();
        let byte = u32::try_from(byte).unwrap_or(u32::MAX).max(range.start);
        // Whether a child with the range `child` lies before `byte`, which it does unless it contains `byte`, lies
        // after it, or has no text and starts at `byte`.
        let before = move |child: &Range<u32>| child.end <= byte && child.start < byte;
        let cut = move |node: TreeSitterNode<'tree>, layer: Layer, within: &Range<u32>| {
            let node_range = node.byte_range();
            let cut = node_range.start.max(within.start)..node_range.end.min(within.end);
            // A node without text stays where it is, if that is within the range.
            let inside = cut.start < cut.end || contains(within, &node_range);

            inside.then_some(Node {
                syntax,
                hosts,
                layer,
                node,
                range: cut,
            })
        };

        let mut injections = self.injections().peekable();
        if injections.peek().is_none() {
            // tree-sitter finds the first child that ends after an offset by descending the balanced tree of
            // repeated children, so a seek in a long list doesn't step over each child before `byte`. The seek uses
            // the offset `byte - 1`, so that it also finds the children that have no text and start at `byte`, and
            // the loop below skips the children that end at `byte`. At the start of the node, the first child is
            // where the children start.
            let mut cursor = self.node.walk();
            let mut first = if byte > self.node.start_byte() {
                cursor.goto_first_child_for_byte(byte - 1).is_some()
            } else {
                cursor.goto_first_child()
            };
            while first && before(&cursor.node().byte_range()) {
                first = cursor.goto_next_sibling();
            }

            let children = iter::successors(first.then(|| cursor.node()), move |_| {
                cursor.goto_next_sibling().then(|| cursor.node())
            });
            return Either::Left(
                children
                    .filter_map(move |node| cut(node, layer, &range))
                    .skip_while(move |child| before(&child.range)),
            );
        }

        let injections = injections.collect_vec();
        // The injections are sorted and don't overlap, so only the last one that starts at or before a child can
        // hold it.
        let own_children = self
            .node
            .children()
            .filter_map(|node| cut(node, layer, &range))
            .filter(|child| {
                let following = injections.partition_point(|injection| injection.range.start <= child.range.start);

                following
                    .checked_sub(1)
                    .is_none_or(|holder| !contains(&injections[holder].range, &child.range))
            })
            .collect_vec();
        let injected_children = injections
            .into_iter()
            .filter_map(|injection| {
                let tree = syntax
                    .layer(injection.layer)
                    .tree()
                    .expect("injections without a tree are left out");
                let within = injection.range.start.max(range.start)..injection.range.end.min(range.end);

                cut(tree.root_node(), injection.layer, &within)
            })
            .collect_vec();

        // A node without text comes before a node that starts at the same offset.
        Either::Right(
            own_children
                .into_iter()
                .merge_by(injected_children, |own, injected| {
                    (own.range.start, own.range.end) <= (injected.range.start, injected.range.end)
                })
                .skip_while(move |child| before(&child.range)),
        )
    }

    /// Whether the text of an injection comes from this node.
    fn hosts_injections(&self) -> bool {
        self.injections().next().is_some()
    }

    /// The injections whose text comes from this node, in the part of it that the walk shows.
    ///
    /// Injections whose language has no tree are left out, because they have no nodes to replace the text with. A
    /// node can have a child of the same range and kind, and then the innermost of them is the one that the text comes
    /// from. No vendored query has such a content node, but an update of the queries could bring one.
    fn injections(&self) -> impl Iterator<Item = &'tree Injection> + use<'tree> {
        let node_range = self.node.byte_range();
        let node_kind = self.node.kind_id();
        let range = self.range.clone();
        let mut injections = self
            .hosts
            .of(self.layer, &node_range)
            .iter()
            .filter(move |injection| {
                injection.node_kind == node_kind
                    && injection.range.start < range.end
                    && injection.range.end > range.start
            })
            .peekable();
        let innermost = injections.peek().is_some()
            && !self
                .node
                .children()
                .any(|child| child.byte_range() == node_range && child.kind_id() == node_kind);

        if innermost {
            Either::Left(injections)
        } else {
            Either::Right(iter::empty())
        }
    }
}

/// The injections of each tree, sorted by the range of the node that their text comes from, so that a node finds the
/// injections of its text by binary search, rather than by looking at every injection in its text. Injections whose
/// language has no tree are left out.
#[derive(Debug)]
pub(crate) struct Hosts(HashMap<Layer, Vec<Injection>>);

impl Hosts {
    pub(crate) fn new(syntax: &Syntax) -> Self {
        let mut hosts = HashMap::new();
        let mut layers = vec![syntax.root()];
        while let Some(layer) = layers.pop() {
            let mut injections = syntax
                .layer(layer)
                .injections_at_byte_idx(0)
                .filter(|injection| syntax.layer(injection.layer).tree().is_some())
                .cloned()
                .collect_vec();
            layers.extend(injections.iter().map(|injection| injection.layer).unique());
            injections.sort_unstable_by_key(|injection| {
                (
                    injection.node_range.start,
                    injection.node_range.end,
                    injection.range.start,
                )
            });
            hosts.insert(layer, injections);
        }

        Self(hosts)
    }

    /// The injections of `layer` whose text comes from a node of `range`, sorted by their text.
    fn of(&self, layer: Layer, range: &Range<u32>) -> &[Injection] {
        let Some(injections) = self.0.get(&layer) else {
            return &[];
        };

        let key = |injection: &Injection| (injection.node_range.start, injection.node_range.end);
        let start = injections.partition_point(|injection| key(injection) < (range.start, range.end));
        let end = injections.partition_point(|injection| key(injection) <= (range.start, range.end));

        &injections[start..end]
    }
}

/// Whether `outer` contains all of `inner`.
fn contains(outer: &Range<u32>, inner: &Range<u32>) -> bool {
    outer.start <= inner.start && inner.end <= outer.end
}
