//! The evolution of a commit: the versions that its change went through and that changed its diff, each shown as its
//! interdiff, the change against the version before it. The first entry is the change since the version that the user
//! last reviewed, if it differs. A selection of one commit may name a version of it, which the panes then show instead
//! of the commit, and the evolution list is a list of the versions, whose cursor selects them. The versions are
//! numbered from the oldest, so that a newer entry, such as one that a snapshot adds, leaves the numbers of the others
//! alone. Marks and comments belong to the full commit, so the actions that change them don't apply while a version
//! shows, except `r` on the items of the unreviewed list, which are the full commit's.
//!
//! `[` and `]` walk the entries from the full commit to the oldest version and back, in the panes and in the unreviewed
//! list, and skip the newest version where it is the same change as the change since the review. `{` goes to the
//! version that the change since the review starts from, and `}` back to the full commit. When the selection moves to
//! another commit, the change since the review and the version that it starts from stay what the panes show, in the
//! other commit's evolution, and any other version falls back to the full commit.
//!
//! The app keeps the evolutions that it shows or may show next, as a worker listed them: of the commit whose version a
//! selection names or whose evolution the evolution list shows, of the commit whose evolution the list panel shows, and
//! of the commit that the selection rests on, whose newest version the [documents](super::documents) prepare. A worker
//! lists an evolution again when the stack or the version that the user last reviewed changes, since the first entry
//! is the change since that version.

use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};

use itertools::Itertools as _;
use keymap::ListKind;
use model::ChangeId;
use repo::{EntryId, EvolutionEntry, EvolutionError, Interdiff, ListedEvolution, Origin, ReviewedCommit, Stack};
use review::ReviewedVersion;

use crate::{
    app::{
        App, CommitRange, DocumentKey, Effect, FilesSource, Selection, Taken,
        availability::{Place, Unavailability},
        lists::ItemKey,
        notice::Warning,
    },
    commits::Revision,
};

/// The evolutions that the app keeps, as the module describes.
#[derive(Default)]
pub(crate) struct Evolutions {
    listed: Vec<Evolution>,

    /// The commit that the selection rests on, and when the app can prefetch its evolution.
    resting: Option<(ChangeId, Instant)>,

    /// The commit whose evolution a key asked for before a worker listed it, and the version that the panes go to once
    /// it is listed, while the selection stays on the full commit.
    awaited: Option<(ChangeId, Awaited)>,
}

impl Evolutions {
    /// The evolution of the commit of `change`, if the app keeps it.
    pub(crate) fn get(&self, change: &ChangeId) -> Option<&Evolution> {
        self.listed.iter().find(|evolution| evolution.change == *change)
    }

    /// Passes the newest entry's interdiff to the first document request for it in this stack.
    pub(super) fn entry_files(&mut self, change: &ChangeId, id: &EntryId, generation: u64) -> Option<FilesSource> {
        let evolution = self.listed.iter_mut().find(|evolution| evolution.change == *change)?;
        let index = *evolution.entry_indices.get(id)?;
        if index == 0
            && evolution.listed_for.0 == generation
            && let Some(interdiff) = evolution.newest_interdiff.take()
        {
            return Some(FilesSource::Interdiff(interdiff));
        }

        Some(FilesSource::Entry(Box::new(evolution.entries.as_ref()?[index].clone())))
    }
}

/// The evolution of a commit.
pub(crate) struct Evolution {
    pub(crate) change: ChangeId,

    /// The entries, newest first, once a worker listed them. A listing again keeps them until it ends. A failed listing
    /// leaves an empty list of entries.
    pub(crate) entries: Option<Arc<[EvolutionEntry]>>,

    /// The interdiff received with the current listing, until a document asks for the newest entry's files.
    newest_interdiff: Option<Interdiff>,

    /// The position of each entry in the current listing.
    entry_indices: HashMap<EntryId, usize>,

    /// The revision of the entries, which changes with each listing that the app takes.
    pub(crate) revision: Revision,

    /// The generation of the stack and the version of the change that the user last reviewed that the entries were
    /// listed for, or are being listed for.
    listed_for: (u64, Option<ReviewedVersion>),

    /// The request of the listing that a worker runs, and when it started, if one runs.
    listing: Option<(u64, Instant)>,

    /// The index of the entry that the change since the review starts from: that of the version that the user last
    /// reviewed, or else of the oldest version, or `None` without listed versions.
    base: Option<usize>,

    /// Whether the change since the review is the same change as the newest version, because the version before the
    /// newest one is the reviewed one, so that walking the versions skips the newest one.
    duplicate: bool,
}

impl Evolution {
    /// The index and the entry with the identity `id`, if the listed entries have it.
    pub(crate) fn entry(&self, id: &EntryId) -> Option<(usize, &EvolutionEntry)> {
        let index = *self.entry_indices.get(id)?;

        Some((index, &self.entries.as_ref()?[index]))
    }

    /// The identity of the entry that the change since the review starts from.
    fn base_entry(&self) -> Option<&EntryId> {
        Some(self.entries.as_ref()?.get(self.base?)?.id())
    }
}

/// A version that the panes go to once a worker lists the evolution of its commit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Awaited {
    /// The newest entry, which [`OlderVersion`](keymap::Action::OlderVersion) shows first.
    Newest,

    /// The entry that the change since the review starts from.
    Base,
}

/// Where a key that walks the evolution entries of the selected commit goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WalkTarget {
    /// To the entry at this index of the commit's evolution, or to the full commit for `None`.
    To(Option<usize>),

    /// To an entry that the evolution, which isn't listed yet, decides.
    Await(Awaited),

    /// Nowhere yet, because the evolution isn't listed yet.
    Loading,

    /// Nowhere, because the commit has no versions.
    Empty,
}

/// Where an evolution entry is in the evolution of its commit, which the header of the diff pane and the header of the
/// list panel each show in their own way. It displays as `2/3` for the second of three versions, with a ✓ on the
/// version that the user last reviewed, or as `since your review`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, derive_more::Display)]
pub enum EvolutionPlace {
    /// A worker hasn't listed the entries yet.
    #[display("loading…")]
    Unlisted,

    /// None of the `recorded` versions that jj recorded, as when the entry that the list was left on is gone.
    #[display("–/{recorded}")]
    Nowhere { recorded: usize },

    /// The change since the user's review, which comes before the versions that jj recorded.
    #[display("since your review")]
    SinceReview,

    /// The version numbered `number`, from the oldest, of the `recorded` versions that jj recorded.
    #[display("{number}/{recorded}{}", if *reviewed { " ✓" } else { "" })]
    Version {
        number: usize,
        recorded: usize,

        /// Whether it is the version that the user last reviewed.
        reviewed: bool,
    },
}

/// A request to list the evolution of the commit at `index` of `stack`.
#[derive(Debug)]
pub(crate) struct EvolutionRequest {
    pub(crate) id: u64,
    pub(crate) stack: Stack,
    pub(crate) index: usize,

    /// The version of the change that the user last reviewed, whose change to the current version comes first, if it
    /// differs.
    pub(crate) reviewed: Option<ReviewedCommit>,
}

impl App {
    /// Prefetches the evolution as soon as startup selects the first unreviewed commit.
    pub(super) fn prefetch_startup_evolution(&mut self) {
        self.evolutions.resting = one_commit(&self.selection).map(|change| (change.clone(), self.now.instant));
    }

    /// Keeps the evolutions that the module names, and asks a worker for those that the app doesn't have, or has for
    /// another stack or reviewed version, once the marks of their changes are loaded.
    pub(super) fn update_evolutions(&mut self) {
        let one = |selection: &Selection| one_commit(selection).cloned();
        // A version that the panes await is only shown while they show the full commit.
        let selected = one(&self.selection).filter(|_| self.selection.entry().is_none());
        self.evolutions
            .awaited
            .take_if(|(change, _)| selected.as_ref() != Some(change));
        let mut wanted = one(&self.selection)
            .filter(|_| self.selection.entry().is_some())
            .into_iter()
            .chain(self.evolution_list_change().cloned())
            .chain(self.evolutions.awaited.as_ref().map(|(change, _)| change.clone()))
            .collect_vec();

        let resting = one(&self.selection).filter(|_| self.list().is_none() && self.selection.entry().is_none());

        match (resting, &self.evolutions.resting) {
            (Some(change), Some((rested, ready_at))) if change == *rested => {
                if self.now.instant >= *ready_at {
                    wanted.push(change);
                }
            }
            (Some(change), _) => {
                self.evolutions.resting = Some((change, self.now.instant + PREFETCH_DELAY));
                self.effects.push(Effect::WakeAfter(PREFETCH_DELAY));
            }
            (None, _) => self.evolutions.resting = None,
        }

        self.evolutions
            .listed
            .retain(|evolution| wanted.contains(&evolution.change));
        let Some(stack) = &self.stack else {
            return;
        };
        for change in wanted.into_iter().unique() {
            let Some(index) = stack.index_of(&change) else {
                continue;
            };

            // The marks hold the version that the user reviewed, which decides the entries, so an evolution listed
            // before them would lack the change since the review, and a selection on that entry would leave it.
            let Some(marks) = self.marks.of(&change) else {
                continue;
            };
            let reviewed = marks.reviewed_version().cloned();
            let listed_for = (self.generation, reviewed);
            let listed_index = match self
                .evolutions
                .listed
                .iter()
                .position(|evolution| evolution.change == change)
            {
                Some(listed_index) if self.evolutions.listed[listed_index].listed_for == listed_for => continue,
                Some(listed_index) => listed_index,
                None => {
                    self.evolutions.listed.push(Evolution {
                        change: change.clone(),
                        entries: None,
                        newest_interdiff: None,
                        entry_indices: HashMap::new(),
                        revision: Revision::next(),
                        listed_for: listed_for.clone(),
                        listing: None,
                        base: None,
                        duplicate: false,
                    });

                    self.evolutions.listed.len() - 1
                }
            };

            let request = self.requests.next();
            self.effects.push(Effect::ListEvolution(Box::new(EvolutionRequest {
                id: request,
                stack: stack.stack.clone(),
                index,
                reviewed: self.reviewed_commit(&change),
            })));
            let evolution = &mut self.evolutions.listed[listed_index];
            evolution.listed_for = listed_for;
            evolution.listing = Some((request, self.now.instant));
            evolution.newest_interdiff = None;

            if evolution.entries.is_none() {
                self.effects.push(Effect::WakeAfter(LOADING_DELAY));
            }
        }
    }

    /// Takes the evolution entries that a worker listed for the request `id`, unless the app dropped the request, and
    /// returns what it changed: an evolution that the app shows, or one that it may show next. If the selection names a
    /// version that the new entries lack, it moves to the entry at that version's index in the old entries, counted
    /// from the newest, or to the commit itself when the evolution is empty or the version is the change since the
    /// review, and its document moves with it. The selection then goes to the version that it awaits, if any. The
    /// documents of the versions whose interdiffs changed list their files again. An evolution that is empty or failed
    /// says so while the app shows it.
    pub(super) fn evolution_listed(&mut self, id: u64, result: Result<ListedEvolution, EvolutionError>) -> Taken {
        let Some(index) = self
            .evolutions
            .listed
            .iter()
            .position(|evolution| evolution.listing.is_some_and(|(request, _)| request == id))
        else {
            return Taken::Dropped;
        };
        let change = self.evolutions.listed[index].change.clone();
        let shows = self.shows_evolution_of(&change);
        // The list panel shows the evolution list also while it is closed.
        let taken = match shows || self.evolution_list_change() == Some(&change) {
            true => Taken::Seen,
            false => Taken::Unseen,
        };

        let listed = match result {
            Ok(listed) => {
                if listed.entries.is_empty() && shows {
                    self.notify(Warning::NoEvolution);
                }
                listed
            }
            Err(error) => {
                if shows {
                    self.report(&error);
                }

                ListedEvolution::default()
            }
        };
        let entries: Arc<[EvolutionEntry]> = listed.entries.into();

        let reviewed = self.reviewed_commit(&change);
        let is_reviewed =
            |entry: &EvolutionEntry| reviewed.as_ref().is_some_and(|reviewed| entry.is_reviewed(reviewed));
        // The base of the change since the review is the reviewed version, or else the oldest one, as when the user
        // reviewed no version, or one older than the listed ones.
        let mut versions = entries.iter().positions(|entry| *entry.id() != EntryId::SinceReview);
        let base = versions
            .clone()
            .find(|&index| is_reviewed(&entries[index]))
            .or_else(|| versions.next_back());
        let duplicate = matches!(&*entries, [since_review, _, before, ..]
            if *since_review.id() == EntryId::SinceReview && is_reviewed(before));
        let evolution = &mut self.evolutions.listed[index];
        evolution.listing = None;
        evolution.newest_interdiff = listed.newest_interdiff;
        evolution.entry_indices.clear();

        for (index, entry) in entries.iter().enumerate() {
            evolution.entry_indices.entry(entry.id().clone()).or_insert(index);
        }

        let old = evolution.entries.replace(entries.clone());
        evolution.revision = Revision::next();
        evolution.base = base;
        evolution.duplicate = duplicate;

        let place_of = |version: &EntryId| {
            old.as_deref()
                .and_then(|old| old.iter().position(|entry| entry.id() == version))
        };
        let mut moved = None;

        if let Some(version) = self
            .selection
            .entry()
            .filter(|_| {
                self.selection
                    .commits()
                    .is_some_and(|commits| *commits.head() == change)
            })
            .filter(|version| !entries.iter().any(|entry| entry.id() == *version))
            .cloned()
        {
            // The change since the review is the same kind of version for every commit, as the keys carry it, rather
            // than a place in the evolution.
            let place = place_of(&version).unwrap_or(0).min(entries.len().saturating_sub(1));
            let new = entries
                .get(place)
                .filter(|_| version != EntryId::SinceReview)
                .map(|entry| entry.id().clone());
            self.selection = self.selection.with_entry(new.clone());
            moved = new.map(|new| (version, new));
        }

        if let Some((_, awaited)) = self.evolutions.awaited.take_if(|(awaited, _)| *awaited == change) {
            let evolution = &self.evolutions.listed[index];
            let entry = match awaited {
                Awaited::Newest => entries.first(),
                Awaited::Base => evolution.base.map(|base| &entries[base]),
            };
            if let Some(entry) = entry {
                self.selection = self.selection.with_entry(Some(entry.id().clone()));
            }
        }

        let versions = self
            .documents
            .listed()
            .iter()
            .filter_map(|listed| match &listed.key {
                DocumentKey::Entry { change: other, entry } if *other == change => Some(entry.clone()),
                _ => None,
            })
            .collect_vec();

        for version in versions {
            match entries.iter().find(|entry| *entry.id() == version) {
                Some(now) => {
                    let before = place_of(&version).and_then(|index| old.as_deref()?.get(index));

                    if before.is_none_or(|before| !has_same_interdiff(before, now)) {
                        self.list_entry_again(&change, &version, &version);
                    }
                }
                None => {
                    if let Some((_, new)) = moved.as_ref().filter(|(old, _)| *old == version) {
                        self.list_entry_again(&change, &version, new);
                    }
                }
            }
        }

        taken
    }

    /// Whether the statusline says that an evolution is loading: the app shows the evolution and has waited for its
    /// first listing for longer than [`LOADING_DELAY`].
    pub(crate) fn waits_for_evolution(&self) -> bool {
        self.evolutions.listed.iter().any(|evolution| {
            evolution.entries.is_none()
                && evolution
                    .listing
                    .is_some_and(|(_, since)| self.now.instant - since >= LOADING_DELAY)
                && self.shows_evolution_of(&evolution.change)
        })
    }

    /// Whether the statusline started to say that an evolution is loading after `since`, as
    /// [`waits_for_evolution`](Self::waits_for_evolution) finds it.
    pub(super) fn evolution_turned_loading(&self, since: Instant) -> bool {
        self.evolutions.listed.iter().any(|evolution| {
            evolution.entries.is_none()
                && evolution.listing.is_some_and(|(_, started)| {
                    let loading_at = started + LOADING_DELAY;

                    since < loading_at && loading_at <= self.now.instant
                })
                && self.shows_evolution_of(&evolution.change)
        })
    }

    /// Opens the evolution list of the selected commit, or of the newest commit of a selected range, which then becomes
    /// the selection. The list opens at the version that the selection shows, or else at the entry that the list was
    /// left on, if it is of the same commit, or else at the newest one.
    pub(super) fn open_evolution_list(&mut self) {
        let Some(stack) = &self.stack else {
            return self.notify(Warning::StackLoading);
        };
        let Some(newest) = self.selection.commits().map(|commits| *commits.indices(stack).start()) else {
            return self.notify(Warning::NoCommits);
        };
        let change = stack.change(newest).clone();
        let under = self.under_list(ListKind::Evolution);

        if !self.selection.commits().is_some_and(CommitRange::is_one) {
            self.selection = Selection::commit(stack, newest);
        }

        let item = |entry: EntryId| ItemKey::Evolution {
            change: change.clone(),
            entry,
        };
        let version = self.selection.entry().cloned();
        let mut place = self.list_places().get(ListKind::Evolution).clone();

        match version {
            Some(version) => place.item = Some(item(version)),
            None if matches!(&place.item, Some(ItemKey::Evolution { change: other, .. }) if *other == change) => {}
            None => place = Default::default(),
        }

        self.set_list_place(ListKind::Evolution, place);
        self.set_evolution_list_change(change);
        self.open_list(ListKind::Evolution, under);
    }

    /// The selection of the version `entry` of the commit of `change`. If the selection is on that one commit, it keeps
    /// its parts inside and only names the version. Otherwise it is the whole commit in that version.
    pub(super) fn entry_selection(&self, change: &ChangeId, entry: &EntryId) -> Option<Selection> {
        let stack = self.stack.as_ref()?;
        let selection = match self.selection.commits() {
            Some(commits) if commits.is_one() && commits.head() == change => self.selection.clone(),
            _ => Selection::commit(stack, stack.index_of(change)?),
        };

        Some(selection.with_entry(Some(entry.clone())))
    }

    /// The place of the version that the panes show, while they show one.
    pub(crate) fn shown_evolution_place(&self) -> Option<EvolutionPlace> {
        let (change, entry) = self.selected_entry()?;
        let evolution = self.evolutions.get(change);
        let index = evolution
            .and_then(|evolution| evolution.entry(entry))
            .map(|(index, _)| index);

        Some(self.evolution_place(
            change,
            evolution.and_then(|evolution| evolution.entries.as_deref()),
            index,
        ))
    }

    /// The place of the entry at `index` of `entries`, the evolution of `change` once a worker listed it.
    pub(crate) fn evolution_place(
        &self,
        change: &ChangeId,
        entries: Option<&[EvolutionEntry]>,
        index: Option<usize>,
    ) -> EvolutionPlace {
        let Some(entries) = entries else {
            return EvolutionPlace::Unlisted;
        };
        let since_review = entries.first().is_some_and(|entry| *entry.id() == EntryId::SinceReview);
        let recorded = entries.len() - usize::from(since_review);

        match index {
            None => EvolutionPlace::Nowhere { recorded },
            Some(index) if *entries[index].id() == EntryId::SinceReview => EvolutionPlace::SinceReview,
            Some(index) => EvolutionPlace::Version {
                number: entries.len() - index,
                recorded,
                reviewed: self
                    .reviewed_commit(change)
                    .is_some_and(|reviewed| entries[index].is_reviewed(&reviewed)),
            },
        }
    }

    /// The evolution entry of the version that the panes show, once a worker listed the entries.
    pub(crate) fn shown_evolution_entry(&self) -> Option<&EvolutionEntry> {
        let (change, entry) = self.selected_entry()?;
        let (_, entry) = self.evolutions.get(change)?.entry(entry)?;

        Some(entry)
    }

    /// The listed entries of the evolution of the commit of `change`, if the app keeps them.
    pub(crate) fn evolution_entries(&self, change: &ChangeId) -> Option<&Arc<[EvolutionEntry]>> {
        self.evolutions.get(change)?.entries.as_ref()
    }

    /// Whether the selection shows a version of the commit of `change`, or awaits one, or the evolution list shows its
    /// evolution.
    fn shows_evolution_of(&self, change: &ChangeId) -> bool {
        let shows_version = self.selection.entry().is_some()
            && self.selection.commits().is_some_and(|commits| commits.head() == change);
        let awaits = self
            .evolutions
            .awaited
            .as_ref()
            .is_some_and(|(awaited, _)| awaited == change);
        let in_list = self.list().is_some_and(|list| list.kind() == ListKind::Evolution)
            && self.evolution_list_change() == Some(change);

        shows_version || awaits || in_list
    }

    /// Whether the keys that walk the versions of a commit apply, and if not, why: they apply while the selection is on
    /// one commit, in the panes or in the unreviewed list, whose items are hunks and descriptions of one commit each.
    pub(super) fn entries_availability(&self) -> Result<(), Unavailability> {
        if !self.list().is_none_or(|list| list.kind() == ListKind::Unreviewed) {
            return Err(Unavailability::Only(Place::PanesAndUnreviewedList));
        }

        one_commit(&self.selection)
            .map(drop)
            .ok_or(Unavailability::Only(Place::OneCommit))
    }

    /// Where [`OlderVersion`](keymap::Action::OlderVersion) goes: from the full commit to the newest entry, which is
    /// the change since the review if there is one, and from an entry to the next older one, skipping the newest
    /// version where it duplicates the change since the review. `None` at the oldest entry.
    pub(super) fn older_entry(&self) -> Option<WalkTarget> {
        let change = one_commit(&self.selection)?;
        let version = self.selection.entry();
        let Some((evolution, entries)) = self.listed_evolution(change) else {
            return Some(match version {
                None => WalkTarget::Await(Awaited::Newest),
                Some(_) => WalkTarget::Loading,
            });
        };
        let older = match version {
            None => 0,
            Some(version) => match evolution.entry(version)?.0 + 1 {
                1 if evolution.duplicate => 2,
                older => older,
            },
        };

        (older < entries.len()).then_some(WalkTarget::To(Some(older)))
    }

    /// Where [`NewerVersion`](keymap::Action::NewerVersion) goes: from an entry to the next newer one, as
    /// [`older_entry`](Self::older_entry) walks back, and from the newest entry to the full commit. `None` on the
    /// full commit.
    pub(super) fn newer_entry(&self) -> Option<WalkTarget> {
        let change = one_commit(&self.selection)?;
        let version = self.selection.entry()?;
        if *version == EntryId::SinceReview {
            return Some(WalkTarget::To(None));
        }
        let Some((evolution, _)) = self.listed_evolution(change) else {
            return Some(WalkTarget::Loading);
        };
        let newer = match evolution.entry(version)?.0.checked_sub(1) {
            Some(1) if evolution.duplicate => Some(0),
            newer => newer,
        };

        Some(WalkTarget::To(newer))
    }

    /// Where [`ReviewedVersion`](keymap::Action::ReviewedVersion) goes: to the entry that the change since the review
    /// starts from.
    pub(super) fn reviewed_version(&self) -> Option<WalkTarget> {
        let change = one_commit(&self.selection)?;
        let Some((evolution, _)) = self.listed_evolution(change) else {
            return Some(WalkTarget::Await(Awaited::Base));
        };

        Some(
            evolution
                .base
                .map_or(WalkTarget::Empty, |base| WalkTarget::To(Some(base))),
        )
    }

    /// Shows the version that `walk` goes to, as a key that walks the versions found it. The selection keeps its parts
    /// inside the commit, whose keys find them in the version's document.
    pub(super) fn walk_entries(&mut self, walk: Option<WalkTarget>) {
        let Some(change) = one_commit(&self.selection).cloned() else {
            return;
        };
        match walk {
            Some(WalkTarget::To(index)) => {
                let entry = index.and_then(|index| Some(self.evolution_entries(&change)?.get(index)?.id().clone()));
                self.selection = self.selection.with_entry(entry);
            }
            Some(WalkTarget::Await(awaited)) => self.evolutions.awaited = Some((change, awaited)),
            Some(WalkTarget::Loading) => self.notify(Warning::EvolutionLoading),
            Some(WalkTarget::Empty) => self.notify(Warning::NoEvolution),
            None => {}
        }
    }

    /// Shows the full commit instead of a version of it, or one that the panes await.
    pub(super) fn show_full_commit(&mut self) {
        self.selection = self.selection.with_entry(None);
        self.evolutions.awaited = None;
    }

    /// `to`, a selection that the keys move to from the current one, with the version that the current one shows, as
    /// far as it carries over. On the same commit, every version stays. On another commit, the change since the review
    /// stays where that commit has one, and the version that the change since the review starts from becomes that of
    /// the other commit, which it awaits while the other commit's evolution isn't listed. Any other version belongs to
    /// its commit, so the other commit shows in full.
    pub(super) fn carrying_entry(&mut self, to: Selection) -> Selection {
        let (Some(from), Some(change)) = (one_commit(&self.selection), one_commit(&to)) else {
            return to;
        };
        if to.entry().is_some() {
            return to;
        }
        if from == change {
            return to.with_entry(self.selection.entry().cloned());
        }

        let shows_base = match self.selection.entry() {
            Some(version) => self
                .evolutions
                .get(from)
                .and_then(Evolution::base_entry)
                .is_some_and(|base| base == version),
            None => self.evolutions.awaited.as_ref() == Some(&(from.clone(), Awaited::Base)),
        };

        let listed = self.listed_evolution(change).map(|(evolution, _)| evolution);
        let version = match self.selection.entry() {
            Some(EntryId::SinceReview) => match listed {
                Some(evolution) => evolution.entry(&EntryId::SinceReview).map(|_| EntryId::SinceReview),
                None => Some(EntryId::SinceReview),
            },
            _ if shows_base => match listed {
                Some(evolution) => evolution.base_entry().cloned(),
                None => {
                    self.evolutions.awaited = Some((change.clone(), Awaited::Base));

                    None
                }
            },
            _ => None,
        };

        to.with_entry(version)
    }

    /// The evolution of the commit of `change` with its entries, once a worker listed them.
    fn listed_evolution(&self, change: &ChangeId) -> Option<(&Evolution, &[EvolutionEntry])> {
        let evolution = self.evolutions.get(change)?;

        Some((evolution, evolution.entries.as_deref()?))
    }

    /// The version of a commit that the selection names, and the commit's change.
    fn selected_entry(&self) -> Option<(&ChangeId, &EntryId)> {
        let commits = self.selection.commits()?;

        Some((commits.head(), self.selection.entry()?))
    }

    /// The version of `change` that the user last reviewed, as the marks keep it.
    fn reviewed_commit(&self, change: &ChangeId) -> Option<ReviewedCommit> {
        ReviewedCommit::decode(self.marks.of(change)?.reviewed_version()?.as_ref())
    }
}

/// The change of the one commit that `selection` selects, if it selects one.
fn one_commit(selection: &Selection) -> Option<&ChangeId> {
    selection
        .commits()
        .filter(|commits| commits.is_one())
        .map(CommitRange::head)
}

/// What created `entry`, as the panes name it: jj's operation, jujuba's snapshot, or the change since the review.
pub(crate) fn origin_label(entry: &EvolutionEntry) -> &str {
    match &entry.origin {
        Origin::Operation(description) => description,
        Origin::Snapshot => "snapshot",
        Origin::Unknown => "unknown operation",
        Origin::SinceReview => "since your review",
    }
}

/// The most entries that a listing of an evolution holds, which keeps the walk of jj's operations short.
pub(crate) const MAX_EVOLUTION_ENTRIES: usize = 100;

/// Whether `new`, an entry of a later listing of the same evolution as `old`, shows the same interdiff: a recorded
/// commit's interdiff never changes, and a snapshot's only with a new snapshot. The change since the review is listed
/// again with every listing, because the current version may have changed.
fn has_same_interdiff(old: &EvolutionEntry, new: &EvolutionEntry) -> bool {
    match old.id() {
        EntryId::Recorded(_) => old.id() == new.id(),
        EntryId::Snapshot => new.id() == old.id() && new.timestamp == old.timestamp,
        EntryId::SinceReview => false,
    }
}

/// How long the app waits for the first listing of an evolution that it shows before the statusline says that it is
/// loading.
const LOADING_DELAY: Duration = Duration::from_millis(150);

/// How long the selection rests on a commit before the app prepares the newest version of the commit.
const PREFETCH_DELAY: Duration = Duration::from_millis(150);
