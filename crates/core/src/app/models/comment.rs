//! The comments, as they show in the current stack.

use jujuba_review::Comment;

use crate::app::App;

/// A comment as it shows in the current stack.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CommentModel<'a> {
    /// The comment, where its text is now.
    pub comment: &'a Comment,

    /// How many of the comment's targets changed since the user wrote the comment.
    pub outdated_count: usize,
}

impl<'a> CommentModel<'a> {
    /// The comments in view in `app`, in the order of the comments list.
    pub fn all(app: &'a App) -> impl Iterator<Item = Self> {
        app.comments().in_order().map(|comment| Self::of(app, comment))
    }

    pub(crate) fn of(app: &'a App, comment: &'a Comment) -> Self {
        Self {
            comment,
            outdated_count: app.comment_outdated_count(comment.id),
        }
    }

    /// Whether any target of the comment changed since the user wrote the comment.
    pub fn is_outdated(self) -> bool {
        self.outdated_count != 0
    }
}
