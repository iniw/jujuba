//! What is under review: a range from a base to a head. By default the head is `heads(@::)`, the tips of the
//! working-copy commit's branch. The app keeps the revset rather than the commits that it resolves to, so the range
//! follows the working-copy commit to whatever branch it moves to.
//!
//! Every change of what is under review is a method of [`Reviewing`].

use repo::{LoadError, Range, RangeEnd, Revset};
use serde::{Deserialize, Serialize};

use crate::app::{App, Effect};

/// What the app reviews: the range from `base` to `head`, and the bookmark whose branch the range is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Reviewing {
    base: Revset,
    head: Head,

    /// The bookmark whose branch the range is, from the user's pick of the branch until they pick an end of the range.
    branch: Option<String>,
}

impl Reviewing {
    /// The range from `base` to `head`, which default to `trunk()` and the tips of the working-copy commit's branch.
    pub(crate) fn new(base: Option<Revset>, head: Option<Revset>) -> Self {
        let mut reviewing = Self::default();

        if let Some(base) = base {
            reviewing.base = base;
        }

        if let Some(head) = head {
            reviewing.pick_end(RangeEnd::Head, head);
        }

        reviewing
    }

    /// The branch of the local bookmark `name`, as [`Range::branch`] names it.
    pub(crate) fn branch(name: &str) -> Self {
        let Range { base, head } = Range::branch(name);

        Self {
            base,
            head: Head::Picked(head),
            branch: Some(name.to_owned()),
        }
    }

    /// The range under review.
    pub(crate) fn range(&self) -> Range {
        match &self.head {
            Head::WorkingCopy => Range {
                base: self.base.clone(),
                head: Range::default().head,
            },
            Head::Picked(head) => Range {
                base: self.base.clone(),
                head: head.clone(),
            },
        }
    }

    /// The revset of `end` as the user would type it.
    pub(crate) fn end(&self, end: RangeEnd) -> Revset {
        match (end, &self.head) {
            (RangeEnd::Base, _) => self.base.clone(),
            (RangeEnd::Head, Head::WorkingCopy) => Range::default().head,
            (RangeEnd::Head, Head::Picked(head)) => head.clone(),
        }
    }

    /// The bookmark whose branch the range is.
    pub(crate) fn branch_name(&self) -> Option<&str> {
        self.branch.as_deref()
    }

    /// Makes `revset` the `end` of the range. The default head follows the working-copy commit's branch again.
    pub(crate) fn pick_end(&mut self, end: RangeEnd, revset: Revset) {
        match end {
            RangeEnd::Base => self.base = revset,
            RangeEnd::Head if revset == Range::default().head => self.head = Head::WorkingCopy,
            RangeEnd::Head => self.head = Head::Picked(revset),
        }

        self.branch = None;
    }

    /// Reviews the branch of the local bookmark `name`.
    pub(crate) fn pick_branch(&mut self, name: &str) {
        *self = Self::branch(name);
    }

    pub(super) fn saved(&self) -> SavedReviewing {
        SavedReviewing {
            base: self.base.to_string(),
            head: match &self.head {
                Head::WorkingCopy => SavedHead::WorkingCopy,
                Head::Picked(head) => SavedHead::Picked(head.to_string()),
            },
            branch: self.branch.clone(),
        }
    }

    pub(super) fn restore(saved: &SavedReviewing) -> Self {
        Self {
            base: saved.base.as_str().into(),
            head: match &saved.head {
                SavedHead::WorkingCopy => Head::WorkingCopy,
                SavedHead::Picked(head) => Head::Picked(head.as_str().into()),
            },
            branch: saved.branch.clone(),
        }
    }
}

impl Default for Reviewing {
    fn default() -> Self {
        Self {
            base: Range::default().base,
            head: Head::WorkingCopy,
            branch: None,
        }
    }
}

/// What is under review, as the view state keeps it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct SavedReviewing {
    base: String,
    head: SavedHead,
    branch: Option<String>,
}

impl App {
    /// Takes the failure of a load, whose error lasts until a load succeeds. What is under review goes back to the
    /// shown stack's, or to the default range while no stack shows, as when the view state names a range that no
    /// longer resolves, rather than show the error until the user picks another range.
    ///
    /// The app asks the jj task for that range, unless the app shows its stack and the jj task still reviews it, which
    /// `still_under_review` names: the jj task may review a range whose stack the app dropped as stale, such as the
    /// default range at a start that restores another range. The error then shows as a notice, since the range's stack
    /// clears it.
    pub(super) fn load_failed(&mut self, error: LoadError, still_under_review: Option<&Range>) {
        let fallback = self.shown_stack_review.clone().unwrap_or_default();

        if self.reviewing != fallback {
            if self.shown_stack_review.is_none() || still_under_review != Some(&fallback.range()) {
                self.report(&error);
                self.effects.push(Effect::Review(fallback.range()));
            }

            self.reviewing = fallback;
        }

        self.load_error = Some(error);
    }

    /// What is under review.
    pub(crate) fn reviewing(&self) -> &Reviewing {
        &self.reviewing
    }
}

/// The head of the range under review.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Head {
    /// The tips of the working-copy commit's branch.
    WorkingCopy,

    /// A revset that the user gave on the command line or picked.
    Picked(Revset),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum SavedHead {
    WorkingCopy,
    Picked(String),
}
