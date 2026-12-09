//! The comments, as they show in the current stack.

use review::Comment;

use crate::app::App;

/// A comment as it shows in the current stack.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CommentModel<'a> {
    /// The comment, where its text is now.
    pub comment: &'a Comment,

    /// Whether the current stack shows the comment somewhere.
    pub is_shown: bool,

    /// Whether the text that the comment is on changed since the user wrote the comment.
    pub is_outdated: bool,
}

impl<'a> CommentModel<'a> {
    /// The comments of `app`, in the order of the comments list.
    pub fn all(app: &'a App) -> impl Iterator<Item = Self> {
        app.comments().in_order().map(|comment| {
            let place = app.comments().place(comment.id);

            Self {
                comment,
                is_shown: place.is_some(),
                is_outdated: place.is_some_and(|place| place.outdated),
            }
        })
    }
}
