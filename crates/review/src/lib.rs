//! The review of a stack of commits: which hunks and descriptions the user marked as reviewed, the comments they
//! wrote on ranges of commits, and the Markdown of the comments, which the user hands to the agent.
//!
//! Review data (the [`Marks`], [`ReviewedVersion`]s and [`Comment`]s in this crate) belongs to individual changes
//! or groups of changes ([`ChangeGroup`] for combined hunk marks, [`ChangeRange`] for comments). It is modified only
//! on explicit user actions and is never pruned, because jj operations such as `jj undo` or `jj op restore` can bring
//! abandoned commits back. Marks of hunks that no longer appear simply sit idle and count for nothing until a commit
//! or combined diff containing that hunk appears again.
//!
//! The crate holds the review in memory and does no I/O. Everything tied to the repository's current state is derived
//! rather than stored: to ask what is reviewed, the caller passes in the hunks of the current diffs (see [`Marks`]),
//! and to place comments, the caller passes in the changes from the versions of the texts that they were written on
//! (see [`Anchor`]). The `jujuba-store` crate persists the review data.

mod anchor;
mod comment;
mod mark;
mod markdown;

pub use anchor::{Anchor, AnchorError, Location, TextVersion};
pub use comment::{
    Body, ChangeRange, Comment, CommentId, CommentTarget, CommentTargets, InvalidCommentId, TextLevel, in_review_order,
};
pub use mark::{
    CarriedFile, ChangeGroup, ChangeMarks, ChangeMarksBuilder, CombinedFileMarks, CombinedFileSelection, CombinedMarks,
    CombinedUnmarking, CoveredGroup, CoveredTarget, DescriptionHash, FileMarks, FoldStep, Marks, Progress,
    ReviewedInChange, ReviewedVersion, Unmarking, file_mode_hunk, no_net_change_hunk, whole_file_hunk,
};
pub use markdown::{Markdown, MarkdownTarget};
