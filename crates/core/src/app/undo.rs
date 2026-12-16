//! The changes that the user's review actions make, and their undo with `u`.
//!
//! Review data is modified only by explicit user actions (see the review model in [`super`]). Every such action goes
//! through [`Review`]: `r` marks or unmarks (deleting yanked comments under what it marks), `cd` deletes, a yank
//! marks comments as sent, and saving the comment editor adds, edits or reopens a comment. Each method of `Review`
//! makes one change, writes it to [`jujuba_store`], and returns it as a [`ReviewEdit`], a value that records exactly what
//! changed: the marks that were missing and are set now, but not those that were set already; the comments that it
//! deleted, whole, with their IDs, targets, anchors, bodies and yanked states; the body before and after an edit. The
//! action then records its changes with [`App::record`], together with the place where the user took it and the
//! summary of what it did. `u` and `U` uphold [`jujuba_keymap`]'s reversibility rule for review mutations.
//!
//! `u` pops the last action and applies the inverse of each of its changes, the last one first, through the same
//! methods of `Review`, so the store gets the same writes as for an action, in order, and a quit halfway leaves the
//! database consistent. An inverse is computed from the change alone, never from the state at the time of the undo:
//! undoing a mark that set two hunks of a partly reviewed file clears those two and leaves the others.
//!
//! A reload changes where the review shows after an action was recorded, but not the review itself: the app derives
//! from the new stack where each comment shows, whether it is outdated and which file it is on, and hunks appear and
//! disappear. None of that blocks an undo: a restored comment keeps the anchor that was stored when it was deleted,
//! and the app locates it in the current stack like any other, and a mark is restored by its content key whether its
//! hunk shows or not. Every change of the marks and the comments themselves goes through an action that the undo stack
//! records, and a new action forgets the actions to redo, so the items of the last action are always as it left them,
//! and those of the last undone action as its undo left them.
//!
//! An undo moves the action to the actions that `U` redoes. A redo makes the recorded edits again, in their order,
//! through the same methods, rather than taking the action again, which could do something else on the review as it is
//! now, such as delete comments that weren't there, and goes back to where the action left the user. The undo stack
//! keeps the last [`MAX_ACTIONS`] actions of the session.

use std::{collections::VecDeque, sync::Arc};

use itertools::Itertools as _;
use jujuba_keymap::{Action, ListKind};
use jujuba_model::ChangeId;
use jujuba_review::{
    Body, ChangeMarks, ChangeMarksBuilder, CombinedFileSelection, CombinedMarks, CombinedUnmarking, Comment, CommentId,
    Marks, ReviewedVersion, Unmarking,
};

use crate::{
    app::{
        App, Comments, Effect, SavedSelection,
        lists::ListPlace,
        marks::MarkCount,
        notice::{Info, Warning},
    },
    commits::Revision,
};

#[cfg(test)]
mod tests;

/// The actions that `u` undoes and those that `U` redoes, the last one last in each.
#[derive(Default)]
pub(crate) struct UndoStack {
    done: VecDeque<Recorded>,
    undone: Vec<Recorded>,

    /// The action that the key being handled took, until the key is handled and the place where the action left the
    /// user is known.
    unfinished: Option<Unfinished>,
}

impl UndoStack {
    /// Keeps the `edits` that an action, which `summary` describes, made at `before`, unless it changed nothing,
    /// until [`finish`](Self::finish) says where it left the user.
    pub(crate) fn record(&mut self, summary: String, edits: Vec<ReviewEdit>, before: UserPlace) {
        if !edits.is_empty() {
            self.unfinished = Some(Unfinished { summary, edits, before });
        }
    }

    /// Whether an action waits for [`finish`](Self::finish) to say where it left the user.
    pub(crate) fn awaits_place(&self) -> bool {
        self.unfinished.is_some()
    }

    /// Keeps the action that waits for its place, which is `after`, and forgets the actions that `U` would redo, as a
    /// new action does in an editor.
    pub(crate) fn finish(&mut self, after: UserPlace) {
        let Some(Unfinished { summary, edits, before }) = self.unfinished.take() else {
            return;
        };

        if self.done.len() == MAX_ACTIONS {
            self.done.pop_front();
        }

        self.done.push_back(Recorded {
            summary,
            edits,
            before,
            after,
        });
        self.undone.clear();
    }

    /// Undoes the last action, which moves to the actions that `U` redoes. Returns `None` when there is nothing to
    /// undo.
    pub(crate) fn undo(&mut self, review: &mut Review<'_>) -> Option<UndoRedoOutcome> {
        let recorded = self.done.pop_back()?;

        for edit in recorded.edits.iter().rev() {
            review.apply(&edit.inverse());
        }

        let undone = UndoRedoOutcome {
            summary: recorded.summary.clone(),
            place: recorded.before.clone(),
        };
        self.undone.push(recorded);

        Some(undone)
    }

    /// Makes the edits of the last undone action again, in their order, which moves the action back to those that
    /// `u` undoes. Returns `None` when there is nothing to redo.
    pub(crate) fn redo(&mut self, review: &mut Review<'_>) -> Option<UndoRedoOutcome> {
        let recorded = self.undone.pop()?;

        for edit in &recorded.edits {
            review.apply(edit);
        }

        let redone = UndoRedoOutcome {
            summary: recorded.summary.clone(),
            place: recorded.after.clone(),
        };
        self.done.push_back(recorded);

        Some(redone)
    }
}

/// An edit of the review, which holds what its inverse needs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ReviewEdit {
    /// These marks were missing and are set now.
    Marked(Vec<ChangeMarks>),

    /// These marks were set and are removed now.
    Unmarked(Vec<ChangeMarks>),

    /// These combined marks were missing and are set now.
    CombinedMarked(Vec<CombinedMarks>),

    /// These combined marks were set and are removed now.
    CombinedUnmarked(Vec<CombinedMarks>),

    /// The version of `change` that the user last reviewed changed from `before` to `after`.
    ReviewedVersion {
        change: ChangeId,
        before: Option<ReviewedVersion>,
        after: Option<ReviewedVersion>,
    },

    /// These comments were added, as they were then.
    Added(Vec<Comment>),

    /// These comments were deleted, as they were then.
    Deleted(Vec<Comment>),

    /// These comments were open and are yanked now.
    Yanked(Vec<CommentId>),

    /// These comments were yanked and are open now.
    Reopened(Vec<CommentId>),

    /// The body of the comment `id` changed from `before` to `after`.
    Edited { id: CommentId, before: Body, after: Body },
}

impl ReviewEdit {
    /// The edit that takes this one back.
    fn inverse(&self) -> Self {
        match self.clone() {
            Self::Marked(marks) => Self::Unmarked(marks),
            Self::Unmarked(marks) => Self::Marked(marks),
            Self::CombinedMarked(marks) => Self::CombinedUnmarked(marks),
            Self::CombinedUnmarked(marks) => Self::CombinedMarked(marks),
            Self::ReviewedVersion { change, before, after } => Self::ReviewedVersion {
                change,
                before: after,
                after: before,
            },
            Self::Added(comments) => Self::Deleted(comments),
            Self::Deleted(comments) => Self::Added(comments),
            Self::Yanked(ids) => Self::Reopened(ids),
            Self::Reopened(ids) => Self::Yanked(ids),
            Self::Edited { id, before, after } => Self::Edited {
                id,
                before: after,
                after: before,
            },
        }
    }
}

/// Where the user was before or after an action, which its undo or its redo goes back to.
#[derive(Clone, Debug)]
pub(crate) struct UserPlace {
    selection: SavedSelection,

    /// The list that was open, with its cursor.
    list: Option<OpenListPlace>,

    /// Whether the user was extending the selection, or the list's cursor while a list was open.
    extending: bool,
}

/// What an undo or a redo did: it applied the inverses of the changes of the action that `summary` describes, or the
/// changes again, and the user goes back to `place`.
#[derive(Debug)]
pub(crate) struct UndoRedoOutcome {
    pub(crate) summary: String,
    pub(crate) place: UserPlace,
}

/// The marks and the comments, which the review actions change, with the writes that make the same changes in the
/// store.
pub(crate) struct Review<'a> {
    marks: &'a mut Marks,
    comments: &'a mut Comments,
    writes: Vec<jujuba_store::Write>,
    combined_keys_changed: bool,
}

impl<'a> Review<'a> {
    pub(crate) fn new(marks: &'a mut Marks, comments: &'a mut Comments) -> Self {
        Self {
            marks,
            comments,
            writes: Vec::new(),
            combined_keys_changed: false,
        }
    }

    /// Whether any `(ChangeGroup, RepoPath)` key in combined marks was newly created or emptied.
    pub(crate) fn combined_keys_changed(&self) -> bool {
        self.combined_keys_changed
    }

    /// The writes that make the changes in the store, in the order of the changes.
    pub(crate) fn into_writes(self) -> Vec<jujuba_store::Write> {
        self.writes
    }

    /// Toggles the reviewed state of a selection, whose per-commit hunks and descriptions are `selection` and whose
    /// multi-commit combined file hunks are `combined`: if all of them are marked, removes their marks, and else sets
    /// the missing marks and makes `versions`, the current versions of the selection's changes, the reviewed ones.
    /// Changes nothing if the marks of any referenced change aren't loaded.
    pub(crate) fn toggle(
        &mut self,
        selection: Vec<ChangeMarks>,
        combined: Vec<CombinedFileSelection>,
        versions: Vec<(ChangeId, ReviewedVersion)>,
    ) -> Result<Toggled, NotLoaded> {
        let marks = &*self.marks;
        let missing_single = selection
            .iter()
            .map(|selected| Some(marks.of(&selected.change)?.filter(selected.clone(), false)))
            .collect::<Option<Vec<_>>>()
            .ok_or(NotLoaded)?;

        let missing_combined = marks.missing_combined(&combined).ok_or(NotLoaded)?;

        let mut edits = Vec::new();

        if missing_single.iter().all(ChangeMarks::is_empty) && missing_combined.is_empty() {
            let CombinedUnmarking {
                mut removed,
                mut removed_combined,
                kept: combined_kept,
                kept_combined,
            } = marks.unmarking_combined(&combined);
            let mut kept_builder = ChangeMarksBuilder::default();
            kept_builder.extend(combined_kept);

            // A mark may be on a change that jj rewrote into the selected one, which keeps it, and a carried or
            // covered hunk is reviewed through its fold steps or combined group.
            for selected in &selection {
                let Unmarking {
                    removed: removed_part,
                    removed_combined: removed_combined_part,
                    kept: kept_part,
                } = marks.unmarking(selected);
                removed.extend(removed_part);
                removed_combined.extend(removed_combined_part);

                if !kept_part.is_empty() {
                    kept_builder.extend(std::iter::once(kept_part));
                }
            }

            let kept = kept_builder.finish_excluding(&removed);

            if !removed.is_empty() {
                edits.push(ReviewEdit::Unmarked(removed));
            }

            if !removed_combined.is_empty() {
                edits.push(ReviewEdit::CombinedUnmarked(removed_combined));
            }

            if !kept.is_empty() {
                edits.push(ReviewEdit::Marked(kept));
            }

            if !kept_combined.is_empty() {
                edits.push(ReviewEdit::CombinedMarked(kept_combined));
            }

            self.apply_all(&edits);

            let mut count = mark_count(&selection);
            count.hunks += combined.iter().map(|target| target.selected.len()).sum::<usize>();

            return Ok(Toggled {
                marked: false,
                count,
                edits,
            });
        }

        let missing_single = missing_single
            .into_iter()
            .filter(|marks| !marks.is_empty())
            .collect_vec();
        let mut count = mark_count(&missing_single);
        count.hunks += combined_mark_count(&missing_combined);

        if !missing_single.is_empty() {
            edits.push(ReviewEdit::Marked(missing_single));
        }

        if !missing_combined.is_empty() {
            edits.push(ReviewEdit::CombinedMarked(missing_combined));
        }

        for (change, version) in versions {
            let before = self
                .marks
                .of(&change)
                .and_then(|reviewed| reviewed.reviewed_version())
                .cloned();

            if before.as_ref() != Some(&version) {
                edits.push(ReviewEdit::ReviewedVersion {
                    change,
                    before,
                    after: Some(version),
                });
            }
        }

        self.apply_all(&edits);

        Ok(Toggled {
            marked: true,
            count,
            edits,
        })
    }

    /// Deletes the comments `ids`, which may repeat.
    pub(crate) fn delete(&mut self, ids: &[CommentId]) -> Option<ReviewEdit> {
        let comments = ids
            .iter()
            .unique()
            .filter_map(|&id| self.comments.written(id).cloned())
            .collect_vec();

        self.applied(ReviewEdit::Deleted(comments))
    }

    /// Marks the comments `ids`, which may repeat, as yanked, those that weren't.
    pub(crate) fn yank(&mut self, ids: &[CommentId]) -> Option<ReviewEdit> {
        let open = ids
            .iter()
            .unique()
            .copied()
            .filter(|&id| self.comments.written(id).is_some_and(|comment| !comment.yanked))
            .collect();

        self.applied(ReviewEdit::Yanked(open))
    }

    /// Marks the comment `id` as open again, if it was yanked.
    pub(crate) fn reopen(&mut self, id: CommentId) -> Option<ReviewEdit> {
        let yanked = self.comments.written(id).is_some_and(|comment| comment.yanked);

        self.applied(ReviewEdit::Reopened(if yanked { vec![id] } else { Vec::new() }))
    }

    /// Adds `comment`, which the user just wrote.
    pub(crate) fn add(&mut self, comment: Comment) -> ReviewEdit {
        let edit = ReviewEdit::Added(vec![comment]);
        self.apply(&edit);

        edit
    }

    /// Gives the comment `id` the body `body`, if it has another one.
    pub(crate) fn edit(&mut self, id: CommentId, body: Body) -> Option<ReviewEdit> {
        let before = self.comments.written(id)?.body.clone();
        if before == body {
            return None;
        }

        self.applied(ReviewEdit::Edited {
            id,
            before,
            after: body,
        })
    }

    /// Applies `edit`, and returns it, unless it changes nothing.
    fn applied(&mut self, edit: ReviewEdit) -> Option<ReviewEdit> {
        let is_empty = match &edit {
            ReviewEdit::Deleted(comments) | ReviewEdit::Added(comments) => comments.is_empty(),
            ReviewEdit::Yanked(ids) | ReviewEdit::Reopened(ids) => ids.is_empty(),
            ReviewEdit::Marked(_)
            | ReviewEdit::Unmarked(_)
            | ReviewEdit::CombinedMarked(_)
            | ReviewEdit::CombinedUnmarked(_)
            | ReviewEdit::ReviewedVersion { .. }
            | ReviewEdit::Edited { .. } => false,
        };
        if is_empty {
            return None;
        }

        self.apply(&edit);

        Some(edit)
    }

    fn apply_all(&mut self, edits: &[ReviewEdit]) {
        for edit in edits {
            self.apply(edit);
        }
    }

    /// Makes `edit` in memory, and queues the write that makes it in the store.
    fn apply(&mut self, edit: &ReviewEdit) {
        let write = match edit {
            ReviewEdit::Marked(marks) => {
                self.marks.insert(marks);

                jujuba_store::Write::Marks {
                    marks: marks.clone(),
                    set: true,
                }
            }
            ReviewEdit::Unmarked(marks) => {
                self.marks.remove(marks);

                jujuba_store::Write::Marks {
                    marks: marks.clone(),
                    set: false,
                }
            }
            ReviewEdit::CombinedMarked(marks) => {
                self.combined_keys_changed |= self.marks.insert_combined(marks);

                jujuba_store::Write::CombinedMarks {
                    marks: marks.clone(),
                    set: true,
                }
            }
            ReviewEdit::CombinedUnmarked(marks) => {
                self.combined_keys_changed |= self.marks.remove_combined(marks);

                jujuba_store::Write::CombinedMarks {
                    marks: marks.clone(),
                    set: false,
                }
            }
            ReviewEdit::ReviewedVersion { change, after, .. } => {
                self.marks.set_reviewed_version(change, after.clone());

                jujuba_store::Write::ReviewedVersion {
                    change: change.clone(),
                    version: after.clone(),
                }
            }
            ReviewEdit::Added(comments) => {
                for comment in comments {
                    self.comments.insert(comment.clone());
                }

                jujuba_store::Write::InsertComments(comments.clone())
            }
            ReviewEdit::Deleted(comments) => {
                let ids = comments.iter().map(|comment| comment.id).collect_vec();
                self.comments.remove(&ids);

                jujuba_store::Write::DeleteComments(ids)
            }
            ReviewEdit::Yanked(ids) | ReviewEdit::Reopened(ids) => {
                let yanked = matches!(edit, ReviewEdit::Yanked(_));

                for &id in ids {
                    self.comments.set_yanked(id, yanked);
                }

                jujuba_store::Write::SetCommentsYanked {
                    ids: ids.clone(),
                    yanked,
                }
            }
            ReviewEdit::Edited { id, after, .. } => {
                self.comments.set_body(*id, after.clone());

                jujuba_store::Write::EditComment {
                    id: *id,
                    body: after.clone(),
                }
            }
        };

        self.writes.push(write);
    }
}

/// What [`Review::toggle`] did.
#[derive(Debug)]
pub(crate) struct Toggled {
    /// Whether it marked, rather than unmarked.
    pub(crate) marked: bool,

    /// The number of descriptions and hunks that it marked or unmarked.
    pub(crate) count: MarkCount,

    pub(crate) edits: Vec<ReviewEdit>,
}

/// The marks of a change that the app hasn't loaded from the store yet, which a toggle can't change, because the marks
/// that load later would replace what it did.
#[derive(Debug, thiserror::Error)]
#[error("The review is still loading")]
pub(crate) struct NotLoaded;

impl App {
    /// Runs `act` on the review, then gives its writes to the store.
    pub(super) fn change_review<T>(&mut self, act: impl FnOnce(&mut Review<'_>) -> T) -> T {
        let mut review = Review::new(&mut self.marks, &mut self.comments);
        let result = act(&mut review);

        if review.combined_keys_changed() {
            self.combined_keys_revision = Revision::next();
        }

        let writes = review.into_writes();
        self.write_review(writes);

        result
    }

    /// Gives `writes`, the writes of changes of the review, to the store.
    pub(super) fn write_review(&mut self, writes: Vec<jujuba_store::Write>) {
        for write in writes {
            match &write {
                jujuba_store::Write::Marks { marks, set } => {
                    let changes = marks.iter().map(|change_marks| &change_marks.change);
                    self.marks_changed_in(changes.clone().cloned());

                    if *set {
                        // The marks count for the commits that jj rewrites the changes into later.
                        Arc::make_mut(&mut self.named_changes).extend(changes.cloned());
                    }
                }
                jujuba_store::Write::CombinedMarks { marks, set } => {
                    self.combined_marks_revision = Revision::next();

                    // Include both `group.changes()` (so unmarking/undoing the last mark of a squashed group still
                    // dirties the commit it was rewritten into via `self.rewritten`) and any covered target changes.
                    let affected = marks
                        .iter()
                        .flat_map(|group_marks| {
                            group_marks.group.changes().iter().chain(
                                group_marks
                                    .files
                                    .iter()
                                    .flat_map(|file| self.marks.covered_changes_of(&group_marks.group, &file.path)),
                            )
                        })
                        .unique()
                        .cloned()
                        .collect_vec();
                    self.marks_changed_in(affected);

                    if *set {
                        let changes = marks
                            .iter()
                            .flat_map(|group_marks| group_marks.group.changes().iter().cloned());
                        Arc::make_mut(&mut self.named_changes).extend(changes);
                    }
                }
                jujuba_store::Write::InsertComments(comments) => {
                    let changes = comments.iter().flat_map(|comment| comment.commits.changes());
                    Arc::make_mut(&mut self.named_changes).extend(changes.cloned());
                }
                _ => {}
            }

            self.effects.push(Effect::Write(write));
        }
    }

    /// Keeps the `edits` that an action, which `summary` describes, made at `place`, for `u`. An action that changed
    /// the review also drops the info notice of the action before it, which may describe the review as it was, as
    /// "Nothing left to review" does before an unmark, so the action must show its own notice after this.
    pub(super) fn record(&mut self, summary: String, edits: Vec<ReviewEdit>, place: UserPlace) {
        if !edits.is_empty() {
            self.drop_info_notice();
        }

        self.undo.record(summary, edits, place);
    }

    /// Where the user is: the selection, the open list with its place, and whether the user extends.
    pub(super) fn user_place(&self) -> UserPlace {
        let list = self
            .list()
            .map(|list| list.kind())
            .zip(self.list_anchor().cloned())
            .map(|(kind, anchor)| OpenListPlace {
                kind,
                head: self.list_place(kind).clone(),
                anchor,
            });

        UserPlace {
            selection: self.saved(&self.selection),
            list,
            extending: self.is_extending(),
        }
    }

    /// Keeps where the last review action left the user, once the key that took it is handled.
    pub(super) fn finish_recording(&mut self) {
        if self.undo.awaits_place() {
            let place = self.user_place();
            self.undo.finish(place);
        }
    }

    /// Undoes the last review action, and goes back to where the user took it.
    pub(super) fn undo(&mut self) {
        self.undo_or_redo(true);
    }

    /// Redoes the last undone review action, and goes back to where it left the user.
    pub(super) fn redo(&mut self) {
        self.undo_or_redo(false);
    }

    /// Undoes the last review action if `back`, or else redoes the last undone one, and goes to its place.
    fn undo_or_redo(&mut self, back: bool) {
        let mut review = Review::new(&mut self.marks, &mut self.comments);
        let done = if back {
            self.undo.undo(&mut review)
        } else {
            self.undo.redo(&mut review)
        };

        if review.combined_keys_changed() {
            self.combined_keys_revision = Revision::next();
        }

        let writes = review.into_writes();
        self.write_review(writes);

        match done {
            None => self.notify(if back {
                Warning::NothingToUndo
            } else {
                Warning::NothingToRedo
            }),
            Some(UndoRedoOutcome { summary, place }) => {
                // The lists take their items from the marks and the comments as they are now.
                self.refresh();
                self.go_to(place);
                self.notify(if back {
                    Info::Undid(summary)
                } else {
                    Info::Redid(summary)
                });
            }
        }
    }

    /// Selects `place`, or the nearest nodes, and opens its list instead of the open ones, with its cursor on the items
    /// that it was on, or the nearest ones, as the list opens at the item that it was left on, and extends as the user
    /// did there.
    fn go_to(&mut self, place: UserPlace) {
        self.clear_awaited_evolution();
        self.modes.close_lists();
        let selection = self.restored(&place.selection);
        self.selection = selection;

        if let Some(OpenListPlace { kind, head, anchor }) = place.list {
            self.set_list_place(kind, head);
            self.act(Action::OpenList(kind));
            self.set_list_anchor(&anchor);
        }

        // The place's extend state extends the range of the scope that has the focus there.
        if place.extending {
            self.start_extending();
        } else {
            self.stop_extending();
        }
    }
}

/// An action as [`UndoStack`] keeps it.
struct Recorded {
    /// What the action did, such as "marking 2 hunks reviewed", for the notices of its undo and its redo.
    summary: String,

    edits: Vec<ReviewEdit>,

    /// Where the user took the action, which an undo goes back to.
    before: UserPlace,

    /// Where the action left the user, which a redo goes back to.
    after: UserPlace,
}

/// An action that waits for the place where it left the user.
struct Unfinished {
    summary: String,
    edits: Vec<ReviewEdit>,
    before: UserPlace,
}

/// Where an open list was: its kind, and the places of the head and of the anchor of its cursor.
#[derive(Clone, Debug)]
struct OpenListPlace {
    kind: ListKind,
    head: ListPlace,
    anchor: ListPlace,
}

/// The number of descriptions and hunks that `marks` mark.
fn mark_count(marks: &[ChangeMarks]) -> MarkCount {
    MarkCount {
        descriptions: marks.iter().filter(|change| change.description_hash.is_some()).count(),
        hunks: marks
            .iter()
            .flat_map(|change| &change.files)
            .map(|file| file.hunks.len())
            .sum(),
    }
}

fn combined_mark_count(marks: &[CombinedMarks]) -> usize {
    marks
        .iter()
        .flat_map(|group| &group.files)
        .map(|file| file.hunks.len())
        .sum()
}

/// The most actions that `u` undoes, which bounds the memory that the stack takes in a long session.
const MAX_ACTIONS: usize = 1000;
