use std::{
    collections::{HashMap, HashSet},
    panic::{self, AssertUnwindSafe},
};

use itertools::Itertools as _;
use jujuba_diff::{FileDiff, RowKind};
use jujuba_model::Side;
use jujuba_repo::{ChangedFile, CopyKind, Parent, Stack};
use jujuba_review::{Anchor, CommentTarget, Location, TextVersion};
use tokio::sync::oneshot;

use super::Diffs;
use crate::{
    app::{Event, HeadCheck, HeadStatus, HeadTarget, LocateRequest, TargetId, TextKind},
    commits::DiffKey,
    content::{ShapeBody, WholeReason},
    runtime::Job,
};

impl Diffs {
    pub(crate) fn check_comment_head(&self, job: Job, check: HeadCheck) {
        let diffs = self.clone();
        tokio::spawn(async move {
            let files = check.files.get_or_init(|| review_files(&check.stack)).await;
            let statuses = match files {
                Some(files) => diffs.check_head_targets(&check.stack, files, check.targets).await,
                None => check
                    .targets
                    .into_iter()
                    .map(|target| (target.id, HeadStatus::Unknown))
                    .collect(),
            };

            job.send(Event::CommentHeadChecked {
                generation: check.generation,
                statuses,
            });
        });
    }

    async fn check_head_targets(
        &self,
        stack: &Stack,
        files: &[ChangedFile],
        targets: Vec<HeadTarget>,
    ) -> Vec<(TargetId, HeadStatus)> {
        let by_path: HashMap<_, _> = files.iter().map(|file| (&file.path, file)).collect();
        let renamed: HashMap<_, _> = files
            .iter()
            .filter_map(|file| {
                let source = file.source.as_ref().filter(|source| source.kind == CopyKind::Rename)?;

                Some((&source.path, file))
            })
            .collect();
        let head = &stack.commits()[0].metadata.commit_id;
        let mut moves = HashMap::new();
        let mut statuses = Vec::with_capacity(targets.len());
        let mut groups = HashMap::<_, Vec<_>>::new();
        for target in targets {
            let has_side = |file: &&ChangedFile| match target.side {
                Side::Old => file.change.before().is_some(),
                Side::New => file.change.after().is_some(),
            };
            let mut file = by_path
                .get(&target.path)
                .copied()
                .filter(has_side)
                .or_else(|| renamed.get(&target.path).copied().filter(has_side));
            if file.is_none() && (&target.written_on != head || !stack.commits()[0].shows_recorded_files()) {
                let moved = match moves.entry(target.written_on.clone()) {
                    std::collections::hash_map::Entry::Occupied(moved) => moved.into_mut(),
                    std::collections::hash_map::Entry::Vacant(entry) => {
                        entry.insert(stack.moved_files(&target.written_on, 0).await.ok())
                    }
                };
                let Some(moved) = moved else {
                    statuses.push((target.id, HeadStatus::Unknown));
                    continue;
                };
                file = moved
                    .iter()
                    .filter(|(from, _)| from == &target.path)
                    .filter_map(|(_, path)| by_path.get(path).copied())
                    .filter(has_side)
                    .exactly_one()
                    .ok();
            }
            match file {
                Some(file) => groups.entry((&file.path, target.side)).or_default().push(target),
                None => statuses.push((target.id, HeadStatus::Outdated)),
            }
        }

        for ((path, side), targets) in groups {
            let file = by_path[path];
            let key = DiffKey {
                before: file.change.before().cloned(),
                after: file.change.after().cloned(),
            };
            let version = match side {
                Side::Old => &key.before,
                Side::New => &key.after,
            };
            let Some(version) = version else {
                statuses.extend(targets.into_iter().map(|target| (target.id, HeadStatus::Outdated)));
                continue;
            };
            let prepared = match self.caches.diffs.get(&key) {
                Some(prepared) => Ok(prepared),
                None => self.prepare(path, &key).await,
            };
            let Ok(prepared) = prepared else {
                statuses.extend(targets.into_iter().map(|target| (target.id, HeadStatus::Unknown)));
                continue;
            };
            let Some(text) = &prepared.text else {
                let too_large = matches!(
                    prepared.shape.body,
                    ShapeBody::Whole {
                        reason: WholeReason::TooLarge,
                        ..
                    }
                );
                statuses.extend(targets.into_iter().map(|target| {
                    (
                        target.id,
                        if too_large {
                            HeadStatus::Unknown
                        } else {
                            HeadStatus::Outdated
                        },
                    )
                }));
                continue;
            };

            let new_text = match side {
                Side::Old => text.old.clone(),
                Side::New => text.new.clone(),
            };
            let version = TextVersion::new(version.content_id().as_ref());
            let levels = targets.iter().map(|target| target.level).collect_vec();
            let request = LocateRequest {
                kind: TextKind::File(path.clone()),
                version,
                anchors: targets.into_iter().map(|target| (target.id, target.anchor)).collect(),
            };
            let old_texts = self.old_texts(&request).await;
            let path = path.clone();
            let (sender, receiver) = oneshot::channel();
            rayon::spawn(move || {
                let results = panic::catch_unwind(AssertUnwindSafe(|| {
                    let locations = request.locate(&new_text, &old_texts);
                    let text = &prepared.text.as_ref().expect("the file has a text diff").diff;
                    request
                        .anchors
                        .iter()
                        .zip(locations)
                        .zip(levels)
                        .map(|(((_, original), (id, location)), level)| {
                            let anchor = match location {
                                Some(Location::SameVersion) => original.clone(),
                                Some(Location::Moved(anchor)) => anchor,
                                Some(Location::Outdated { .. }) => return (id, HeadStatus::Outdated),
                                None => return (id, HeadStatus::Unknown),
                            };
                            let status = if in_review_diff(text, side, &anchor) {
                                HeadStatus::Current(CommentTarget::Text {
                                    path: path.clone(),
                                    side,
                                    anchor,
                                    level,
                                })
                            } else {
                                HeadStatus::Outdated
                            };
                            (id, status)
                        })
                        .collect_vec()
                }))
                .unwrap_or_else(|_| {
                    request
                        .anchors
                        .iter()
                        .map(|(id, _)| (*id, HeadStatus::Unknown))
                        .collect()
                });
                let _ = sender.send(results);
            });
            statuses.extend(receiver.await.expect("the worker sends the locations"));
        }

        statuses
    }
}

/// The effective diff has one unambiguous head when every other commit has a child in the review range.
async fn review_files(stack: &Stack) -> Option<Vec<ChangedFile>> {
    let commits = stack.commits();
    match commits {
        [] => return None,
        [commit] => return Some(commit.files.to_vec()),
        _ => {}
    }
    let parents: HashSet<_> = commits
        .iter()
        .flat_map(|commit| &commit.parents)
        .filter_map(|parent| match parent {
            Parent::Stack(parent) => Some(*parent),
            _ => None,
        })
        .collect();
    if parents.len() + 1 != commits.len() {
        return None;
    }

    stack.diff(0..=commits.len() - 1).await.ok()
}

/// An old-side target stays current while the final diff still removes its text. New-side targets may refer to
/// context lines, so they stay current while the diff still shows the anchored region.
fn in_review_diff(diff: &FileDiff, side: Side, anchor: &Anchor) -> bool {
    let first = anchor.range().start.line;
    let last = anchor.last_line();

    match side {
        Side::Old => {
            diff.hunks()
                .filter(|hunk| hunk.old_lines().start <= last && first < hunk.old_lines().end)
                .flat_map(|hunk| hunk.rows())
                .filter(|row| matches!(row.kind, RowKind::Removed { old } if first <= old && old <= last))
                .count()
                == (last.index() - first.index() + 1) as usize
        }
        Side::New => diff.hunks().any(|hunk| {
            let lines = hunk.new_lines();
            lines.start <= last && first < lines.end
        }),
    }
}
