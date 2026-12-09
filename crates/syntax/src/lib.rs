//! Parses and highlights files with tree-sitter grammars and queries through Helix's tree-house
//! library, which the workspace vendors. No other crate sees tree-house's API, and none may depend on the
//! `tree-sitter` crate, which would link a second copy of the tree-sitter C library.

pub use highlight::{Kind, Span};
pub use language::Language;
pub use node::Node;
pub use tree::{Edit, ParseError, Tree};

mod highlight;
mod language;
mod node;
mod tree;
