//! The review of a stack of commits: which hunks and descriptions the user marked as reviewed, the comments they
//! wrote on ranges of commits, and the Markdown of the comments, which the user hands to the agent.
//!
//! The crate holds the review in memory and does no I/O. To ask what is reviewed, the app passes in the hunks of the
//! current diffs, and to place comments, the changes from the versions of the texts that they were written on. The
//! `store` crate persists the review.

mod anchor;
mod comment;
mod mark;
mod markdown;

pub use anchor::{Anchor, AnchorError, Location, TextVersion};
pub use comment::{
    Body, ChangeRange, Comment, CommentId, CommentTarget, CommentTargets, InvalidCommentId, TextLevel, in_stack_order,
};
pub use mark::{
    CarriedFile, ChangeMarks, DescriptionHash, FileMarks, FoldStep, Marks, Progress, ReviewedInChange, ReviewedVersion,
    Unmarking, file_mode_hunk, whole_file_hunk,
};
pub use markdown::{Markdown, MarkdownTarget};
