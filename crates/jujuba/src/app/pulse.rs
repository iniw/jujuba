//! The pulse of what a reload changed: the commits that the agent rewrote, their descriptions and files that changed
//! and the hunks that are new get a background that fades over [`PULSE_DURATION`] into the cell's usual background.
//! The app asks to be woken for each frame of the fade, and only while a pulse fades.

use std::{
    collections::HashMap,
    mem,
    time::{Duration, Instant},
};

use model::{ChangeId, HunkId, RepoPath};

use crate::app::{App, Effect, marks::MarkCount, notice::Info};

/// A pulse while it fades.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pulse {
    /// How far the fade is, from 0 at its start to 1 at its end.
    progress: f32,
}

impl Pulse {
    /// How far the fade is, from 0 at its start to 1 at its end.
    pub fn progress(self) -> f32 {
        self.progress
    }
}

/// When a reload changed each node, for the nodes whose pulse still fades.
#[derive(Default)]
pub(crate) struct Pulses {
    commits: HashMap<ChangeId, Instant>,
    descriptions: HashMap<ChangeId, Instant>,
    files: hashbrown::HashMap<(ChangeId, RepoPath), Instant>,
    hunks: hashbrown::HashMap<(ChangeId, RepoPath, HunkId), Instant>,

    /// The earliest time a pulse can expire.
    next_expiry: Option<Instant>,

    /// Whether the app asked to be woken for the next frame of a fade.
    wakes: bool,

    /// The number of descriptions and hunks that reloads of the current stack turned from reviewed into unreviewed,
    /// which the notice shows: the descriptions that the agent rewrote, and the new hunks of files that lost a reviewed
    /// hunk. It also holds what earlier stacks turned unreviewed and no notice showed yet.
    pub(super) unreviewed: MarkCount,

    /// The new hunks of files that lost a reviewed hunk, by change and path, which count in `unreviewed` if they are
    /// unreviewed once the app knows what reviews the stack's hunks: the changes that jj rewrote into the stack's
    /// commits, and the carried files of those commits.
    pub(super) new_hunks: Vec<(ChangeId, RepoPath, HunkId)>,

    /// The count of `unreviewed` that the last notice showed.
    notified: MarkCount,
}

impl Pulses {
    /// Starts counting what reloads of a new stack turn unreviewed, on top of what no notice showed yet. The notice of
    /// a stack waits until the app knows what reviews its hunks, so a new stack can arrive before it showed.
    pub(super) fn start_stack(&mut self) {
        self.unreviewed = MarkCount {
            descriptions: self.unreviewed.descriptions - self.notified.descriptions,
            hunks: self.unreviewed.hunks - self.notified.hunks,
        };
        self.notified = MarkCount::default();
    }

    /// Starts a pulse of the commit of `change` at `now`.
    pub(super) fn start_commit(&mut self, change: ChangeId, now: Instant) {
        self.commits.insert(change, now);
        self.next_expiry.get_or_insert(now + PULSE_DURATION);
    }

    /// Starts a pulse of the description of the commit of `change` at `now`.
    pub(super) fn start_description(&mut self, change: ChangeId, now: Instant) {
        self.descriptions.insert(change, now);
        self.next_expiry.get_or_insert(now + PULSE_DURATION);
    }

    /// Starts a pulse of the file at `path` of the commit of `change` at `now`.
    pub(super) fn start_file(&mut self, change: ChangeId, path: RepoPath, now: Instant) {
        self.files.insert((change, path), now);
        self.next_expiry.get_or_insert(now + PULSE_DURATION);
    }

    /// Starts a pulse of the hunk `hunk` of the file at `path` of the commit of `change` at `now`.
    pub(super) fn start_hunk(&mut self, change: ChangeId, path: RepoPath, hunk: HunkId, now: Instant) {
        self.hunks.insert((change, path, hunk), now);
        self.next_expiry.get_or_insert(now + PULSE_DURATION);
    }

    /// Drops the pulses that faded out at `now`, and returns whether any is still fading.
    fn prune(&mut self, now: Instant) -> bool {
        let Some(expiry) = self.next_expiry else { return false };
        if now < expiry {
            return true;
        }

        let mut next_expiry: Option<Instant> = None;
        let mut fades = |since: &mut Instant| {
            let expiry = *since + PULSE_DURATION;
            if now >= expiry {
                return false;
            }

            next_expiry = Some(next_expiry.map_or(expiry, |next| next.min(expiry)));

            true
        };
        self.commits.retain(|_, since| fades(since));
        self.descriptions.retain(|_, since| fades(since));
        self.files.retain(|_, since| fades(since));
        self.hunks.retain(|_, since| fades(since));

        self.next_expiry = next_expiry;

        next_expiry.is_some()
    }
}

impl App {
    /// Drops the pulses that faded out, and asks to be woken for the next frame of those that are still fading.
    pub(super) fn animate_pulses(&mut self, woken: bool) {
        let pulses = &mut self.pulses;

        if woken {
            pulses.wakes = false;
        }

        if pulses.prune(self.now.instant) && !pulses.wakes {
            pulses.wakes = true;
            self.effects.push(Effect::WakeAfter(PULSE_FRAME));
        }
    }

    /// Whether a pulse faded since the last frame, which asked to be woken for the next frame of the fade.
    pub(super) fn pulses_fade(&self) -> bool {
        self.pulses.wakes
    }

    /// The pulse of the commit of `change`, while it fades.
    pub(crate) fn commit_pulse(&self, change: &ChangeId) -> Option<Pulse> {
        self.pulse(*self.pulses.commits.get(change)?)
    }

    /// The pulse of the description of the commit of `change`, while it fades.
    pub(crate) fn description_pulse(&self, change: &ChangeId) -> Option<Pulse> {
        self.pulse(*self.pulses.descriptions.get(change)?)
    }

    /// Shows how many descriptions and hunks reloads of the current stack turned from reviewed into unreviewed, if
    /// that grew since the last notice, once the app knows what reviews the stack's hunks. A fold of reviewed commits
    /// thus shows no notice for the hunks that their carried files keep reviewed.
    pub(super) fn notify_unreviewed(&mut self) {
        if self.awaits_rewrites || self.awaits_folds() {
            return;
        }

        for (change, path, hunk) in mem::take(&mut self.pulses.new_hunks) {
            if !self.is_hunk_reviewed(&change, &path, hunk) {
                self.pulses.unreviewed.hunks += 1;
            }
        }

        let count = self.pulses.unreviewed;
        if count.total() <= self.pulses.notified.total() {
            return;
        }

        self.pulses.notified = count;
        self.notify(Info::Unreviewed(count));
    }

    /// The pulse of the file at `path` of the commit of `change`, while it fades.
    pub(crate) fn file_pulse(&self, change: &ChangeId, path: &RepoPath) -> Option<Pulse> {
        self.pulse(*self.pulses.files.get(&FileRef { change, path })?)
    }

    /// The pulse of the hunk `hunk` of the file at `path` of the commit of `change`, while it fades.
    pub(crate) fn hunk_pulse(&self, change: &ChangeId, path: &RepoPath, hunk: HunkId) -> Option<Pulse> {
        self.pulse(*self.pulses.hunks.get(&HunkRef { change, path, hunk })?)
    }

    /// Whether the terminal draws 24-bit colours, which the pulses fade through.
    pub(crate) fn truecolor(&self) -> bool {
        self.truecolor
    }

    /// The pulse that started at `since`, or `None` once it faded out.
    fn pulse(&self, since: Instant) -> Option<Pulse> {
        let progress = (self.now.instant - since).as_secs_f32() / PULSE_DURATION.as_secs_f32();

        (progress < 1.0).then_some(Pulse { progress })
    }
}

/// The key of a file's pulse by reference, which finds the pulse without copying the change and the path, as the files
/// pane does for each row that it draws. It hashes as the key does, because the derived `Hash` of both hashes the
/// change and the path in this order.
#[derive(Hash)]
struct FileRef<'a> {
    change: &'a ChangeId,
    path: &'a RepoPath,
}

impl hashbrown::Equivalent<(ChangeId, RepoPath)> for FileRef<'_> {
    fn equivalent(&self, (change, path): &(ChangeId, RepoPath)) -> bool {
        self.change == change && self.path == path
    }
}

/// The key of a hunk's pulse by reference, as [`FileRef`] is for a file, for each row that the diff pane draws.
#[derive(Hash)]
struct HunkRef<'a> {
    change: &'a ChangeId,
    path: &'a RepoPath,
    hunk: HunkId,
}

impl hashbrown::Equivalent<(ChangeId, RepoPath, HunkId)> for HunkRef<'_> {
    fn equivalent(&self, (change, path, hunk): &(ChangeId, RepoPath, HunkId)) -> bool {
        self.change == change && self.path == path && self.hunk == *hunk
    }
}

/// How long a pulse takes to fade out.
const PULSE_DURATION: Duration = Duration::from_millis(500);

/// How long the app waits between two frames of a fade.
const PULSE_FRAME: Duration = Duration::from_millis(33);
