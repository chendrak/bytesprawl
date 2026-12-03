//! Platform-independent core of Bytesprawl: the file tree model, chart layouts,
//! formatting helpers, a sample dataset and the scanner.

pub mod category;
pub mod demo;
pub mod dupes;
pub mod format;
pub mod layout;
#[cfg(kani)]
mod proofs;
pub mod query;
pub mod scan;
pub mod suggest;
pub mod tree;

pub use category::Category;
pub use tree::{Node, NodeId, NodeKind, Tree, TreeBuilder};
