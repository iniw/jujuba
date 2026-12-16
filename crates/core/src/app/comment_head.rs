//! Where each text target maps in the diff at the selected review head.
use std::{
    collections::{HashMap, HashSet},
    mem,
    sync::Arc,
};

use jujuba_model::{CommitId, RepoPath, Side};
use jujuba_repo::{ChangedFile, Stack};
use jujuba_review::{Anchor, Comment, CommentId, CommentTarget, CommentTargets, MarkdownTarget};
use tokio::sync::OnceCell;

use crate::{
    app::{App, Effect, OverlayState, TargetId},
    commits::Revision,
};

#[derive(Default)]
pub struct CommentHead {
    generation: u64,
    revision: Revision,
    placements: Option<Revision>,
    draft: Option<CommentId>,
    files: Arc<OnceCell<Option<Vec<ChangedFile>>>>,
    comments: HashMap<CommentId, HeadComment>,
    pending: usize,
}

struct HeadComment {
    statuses: Vec<Option<HeadStatus>>,
    pending: usize,
    outdated: usize,
}

impl CommentHead {
    pub fn reset_for(&mut self, generation: u64) {
        if self.generation != generation {
            *self = Self {
                generation,
                revision: Revision::next(),
                ..Self::default()
            };
        }
    }

    pub fn revision(&self) -> Revision {
        self.revision
    }

    pub fn status(&self, id: TargetId) -> Option<&HeadStatus> {
        self.comments.get(&id.comment)?.statuses.get(id.index)?.as_ref()
    }

    pub fn awaits_workers(&self) -> bool {
        self.pending != 0
    }

    pub fn checks_pending(&self, ids: impl IntoIterator<Item = CommentId>) -> bool {
        self.pending != 0
            && ids
                .into_iter()
                .any(|id| self.comments.get(&id).is_some_and(|comment| comment.pending != 0))
    }

    fn remove(&mut self, id: CommentId) {
        if let Some(comment) = self.comments.remove(&id) {
            self.pending -= comment.pending;
            self.revision = Revision::next();
        }
    }

    fn queue(
        &mut self,
        comment: CommentId,
        written_on: &CommitId,
        targets: &CommentTargets,
        requests: &mut Vec<HeadTarget>,
    ) {
        use std::collections::hash_map::Entry;

        let Entry::Vacant(entry) = self.comments.entry(comment) else {
            return;
        };
        let start = requests.len();
        let statuses = targets
            .iter()
            .enumerate()
            .map(|(index, target)| match target {
                CommentTarget::Text {
                    path,
                    side,
                    anchor,
                    level,
                } => {
                    requests.push(HeadTarget {
                        id: TargetId { comment, index },
                        written_on: written_on.clone(),
                        path: path.clone(),
                        side: *side,
                        anchor: anchor.clone(),
                        level: *level,
                    });

                    None
                }
                _ => Some(HeadStatus::Unknown),
            })
            .collect();
        let pending = requests.len() - start;
        self.pending += pending;
        entry.insert(HeadComment {
            statuses,
            pending,
            outdated: 0,
        });
    }
}

/// The result of mapping a text target into the review head's diff.
#[derive(Debug)]
pub enum HeadStatus {
    Current(CommentTarget),
    Outdated,
    Unknown,
}

impl HeadStatus {
    pub fn is_outdated(&self) -> bool {
        matches!(self, Self::Outdated)
    }
}

#[derive(Debug)]
pub struct HeadCheck {
    pub stack: Stack,
    pub generation: u64,
    pub files: Arc<OnceCell<Option<Vec<ChangedFile>>>>,
    pub targets: Vec<HeadTarget>,
}

#[derive(Debug)]
pub struct HeadTarget {
    pub id: TargetId,
    pub written_on: CommitId,
    pub path: RepoPath,
    pub side: Side,
    pub anchor: Anchor,
    pub level: jujuba_review::TextLevel,
}

impl App {
    pub fn check_comment_head(&mut self) {
        let Some(stack) = &self.stack else { return };
        let draft = match self.modes.input() {
            Some(OverlayState::Editor(editor)) => editor.draft(),
            _ => None,
        };
        let head = &mut self.comment_head;
        let draft_id = draft.map(|(id, ..)| id);
        if head.draft != draft_id
            && let Some(previous) = mem::replace(&mut head.draft, draft_id)
            && self.comments.written(previous).is_none()
        {
            head.remove(previous);
        }

        let placements = self.comments.inputs;
        let check_all = head.placements != Some(placements);
        head.placements = Some(placements);
        let changed = mem::take(&mut self.comments.head_changed);
        for id in &changed {
            if self.comments.written(*id).is_none() && draft_id != Some(*id) {
                head.remove(*id);
            }
        }

        let written = if check_all {
            itertools::Either::Left(self.comments.written.values())
        } else {
            itertools::Either::Right(changed.iter().filter_map(|id| self.comments.written(*id)))
        };
        let mut targets = Vec::new();
        for comment in written.filter(|comment| self.comments.indices(comment.id).is_some()) {
            head.queue(comment.id, &comment.written_on, &comment.targets, &mut targets);
        }
        if let Some((id, written_on, anchors)) = draft {
            head.queue(id, written_on, anchors, &mut targets);
        }

        if !targets.is_empty() {
            self.effects.push(Effect::CheckCommentHead(Box::new(HeadCheck {
                stack: stack.stack.clone(),
                generation: self.generation,
                files: head.files.clone(),
                targets,
            })));
        }
    }

    pub fn comment_head_checked(&mut self, generation: u64, statuses: Vec<(TargetId, HeadStatus)>) {
        if self.generation != generation {
            return;
        }

        let head = &mut self.comment_head;
        let mut changed = HashSet::new();
        for (id, status) in statuses {
            let Some(comment) = head.comments.get_mut(&id.comment) else {
                continue;
            };
            let Some(slot @ None) = comment.statuses.get_mut(id.index) else {
                continue;
            };
            comment.pending -= 1;
            head.pending -= 1;
            comment.outdated += usize::from(status.is_outdated());
            *slot = Some(status);
            if self.comments.written(id.comment).is_some() {
                changed.insert(id.comment);
            }
            head.revision = Revision::next();
        }

        self.comment_head_changed(changed);
    }

    pub fn comment_target_outdated(&self, id: TargetId) -> bool {
        match self.comment_head.status(id) {
            Some(HeadStatus::Current(_)) => false,
            Some(HeadStatus::Outdated) => true,
            Some(HeadStatus::Unknown) | None => self.comments.place(id).is_some_and(|place| place.outdated),
        }
    }

    pub fn comment_outdated_count(&self, id: CommentId) -> usize {
        if self.comments.get(id).is_some() {
            self.comments.outdated_count(id)
        } else {
            self.comment_head
                .comments
                .get(&id)
                .map_or(0, |comment| comment.outdated)
        }
    }

    pub fn markdown_target<'a>(&'a self, comment: &'a Comment, id: TargetId) -> MarkdownTarget<'a> {
        let outdated = self.comment_target_outdated(id);
        let target = match self.comment_head.status(id) {
            Some(HeadStatus::Current(target)) => target,
            _ if outdated => &self.comments.written(id.comment).expect("the comment exists").targets[id.index],
            _ => &comment.targets[id.index],
        };

        MarkdownTarget { target, outdated }
    }
}
