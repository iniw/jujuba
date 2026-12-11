//! The state of the view that outlasts a run: what is under review, the arrangement of the panes with the diff mode,
//! the view of the stack, and the comment being written. The store keeps it per workspace, under [`view_state_key`], so
//! that two instances in two workspaces of a repository keep their own. The app keeps it as well as it can: a restore
//! takes what the stack still has, and drops the rest.
//!
//! The view is what the user saw of the stack: the selection with its evolution entry, the lists with their places, and
//! the search. Within a run, a new stack carries the view over by the changes that it names, as it carries the
//! selection, also when the working copy moves to another branch. The app restores the saved view at its start and at
//! a switch to another workspace.
//!
//! The restore happens in steps: what is under review, whose stack the app loads then, the parts that only need the
//! stack when that stack and the stored review are loaded, and the modes once the selection is restored, because the
//! modes act on it.

use std::{
    mem,
    time::{Duration, Instant},
};

use keymap::{Action, ListKind};
use ratatui::layout::{Position, Rect};
use serde::{Deserialize, Serialize};

use crate::app::{
    App, Effect, OverlayState, Panes, SavedScope, SavedSelection, SearchQuery, SearchScope, Selection, StoreState,
    ViewOptions,
    lists::{HunkRef, ItemKey, ListPlace, ListPlaces, ReviewTarget},
    reviewing::{Reviewing, SavedReviewing},
};

/// The sync of the view state with the store: how far its restore at start is, and what the app last saved.
#[derive(Default)]
pub(crate) struct ViewStateSync {
    /// Whether the view state that the store reads next restores what was under review: at start when the command line
    /// names no range, and not at a switch to another workspace, which keeps the range.
    restores_reviewing: bool,

    /// Whether the app selects the commit of the first unreviewed item when it shows its first stack, without a view
    /// to restore. A stack that the app shows later without a view keeps the selection that it carried over.
    unreviewed_at_first_start: bool,

    startup: Startup,

    /// The view of the stack that the store read, which the app restores once the stack arrives.
    saved_view: Option<StackView>,

    last_saved: Option<ViewState>,

    /// When the draft changed after the last save.
    changed_at: Option<Instant>,
}

impl ViewStateSync {
    pub(super) fn new(restores_reviewing: bool, unreviewed_at_first_start: bool) -> Self {
        Self {
            restores_reviewing,
            unreviewed_at_first_start,
            ..Self::default()
        }
    }
}

/// The view state of a workspace, as the store keeps it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ViewState {
    /// What was under review.
    reviewing: Option<SavedReviewing>,

    view_options: ViewOptions,

    /// The view of the stack, unless the app showed none.
    view: Option<StackView>,

    /// The text of the comment being written on the selection.
    draft: Option<String>,
}

impl ViewState {
    /// Whether the view state is the same as `other` but for the draft, whose changes the app saves after
    /// [`DEBOUNCE`].
    fn eq_without_draft(&self, other: &Self) -> bool {
        let Self {
            reviewing,
            view_options,
            view,
            draft: _,
        } = self;

        (reviewing, view_options, view) == (&other.reviewing, &other.view_options, &other.view)
    }
}

impl App {
    /// Takes the view state that the store held for the workspace, as the app encoded it, restores what needs no
    /// stack, and waits for the stack of the range under review to restore the rest.
    pub(super) fn view_state_loaded(&mut self, encoded: Option<&[u8]>) {
        let saved: Option<ViewState> = encoded.and_then(|encoded| postcard::from_bytes(encoded).ok());
        let state = &mut self.view_state;

        if let Some(saved) = &saved {
            if state.restores_reviewing
                && let Some(reviewing) = &saved.reviewing
            {
                self.reviewing = Reviewing::restore(reviewing);
                self.effects.push(Effect::Review(self.reviewing.range()));
            }

            self.view_options = saved.view_options.clone();
            self.panes = Panes::new(Rect::from((Position::ORIGIN, self.size)), &self.view_options);
        }

        state.restores_reviewing = false;
        state.saved_view = saved.as_ref().and_then(|saved| saved.view.clone());
        state.startup = Startup::AwaitingStack {
            draft: saved.as_ref().and_then(|saved| saved.draft.clone()),
        };
        state.last_saved = saved;
    }

    /// Saves the view state of the workspace that the app leaves for another, and reads the other's from the store.
    pub(super) fn switch_view_state(&mut self, workspace: &str) {
        self.save_view_state(DraftSave::Now);
        let state = &mut self.view_state;
        state.startup = Startup::AwaitingStore;
        state.saved_view = None;
        state.last_saved = None;
        self.effects.push(Effect::ReadViewState(workspace.to_owned()));
    }

    /// Takes the next steps of the start that what the app has now allows. It runs after each event and before each
    /// frame, but never while an event is handled, so that each step sees everything that the event changed, such as
    /// the store's state together with the view state that the store read.
    pub(super) fn advance_startup(&mut self) {
        if !self.shows_range() {
            return;
        }

        match &mut self.view_state.startup {
            Startup::AwaitingStore | Startup::Done => {}
            Startup::AwaitingStack { draft } => {
                let draft = draft.take();
                let selects_unreviewed = mem::take(&mut self.view_state.unreviewed_at_first_start);
                self.view_state.startup = match self.view_state.saved_view.take() {
                    Some(view) => {
                        // The lists and the search of the workspace that the app showed before don't belong to the
                        // view.
                        self.modes.close_lists();
                        self.search = None;

                        Startup::Restoring {
                            view: Box::new(view),
                            draft,
                            tried_search: false,
                        }
                    }
                    None if selects_unreviewed => Startup::SelectingUnreviewedCommit,
                    None => Startup::Done,
                };
                self.advance_startup();
            }
            Startup::Restoring { view, tried_search, .. } => {
                let (selection, restores_search) = (view.selection.clone(), !mem::replace(tried_search, true));
                let search = view.query.clone().filter(|_| restores_search);

                if let Some((query, scope)) = search
                    && let Some(scope) = self.stack.as_ref().and_then(|stack| scope.restored(stack))
                {
                    self.search_for(query, scope);
                }

                if self.restore_selection(&selection) {
                    let Startup::Restoring { view, draft, .. } = mem::take(&mut self.view_state.startup) else {
                        unreachable!("the start is restoring the view state");
                    };

                    self.restore_modes(*view, draft);
                    self.advance_startup();
                }
            }
            Startup::OpeningList { kind, .. } => {
                let kind = *kind;
                if kind == ListKind::Unreviewed && !self.unreviewed_place_is_known() {
                    return;
                }
                let Startup::OpeningList { draft, .. } = mem::replace(&mut self.view_state.startup, Startup::Done)
                else {
                    unreachable!("the start is opening a list");
                };

                self.act(Action::OpenList(kind));
                self.restore_draft(draft);
            }
            Startup::SelectingUnreviewedCommit => {
                if !self.unreviewed_place_is_known() {
                    return;
                }

                self.view_state.startup = Startup::Done;
                // Start in the stack pane on the commit that contains the first unreviewed item. Opening the list
                // selects that item. If nothing is left to review, keep the first commit selected.
                let Some((index, first)) = self.unreviewed.get(0) else {
                    return;
                };
                let item = first.key();
                let commit = self.stack.as_ref().map(|stack| Selection::commit(stack, index));
                self.set_list_place(
                    ListKind::Unreviewed,
                    ListPlace {
                        item: Some(item),
                        index: 0,
                    },
                );

                if let Some(commit) = commit {
                    self.selection = commit;
                    self.prefetch_startup_evolution();
                }
            }
        }
    }

    /// Ends the start, because the user acted, once the stack is shown: the app restores nothing more, and saves the
    /// view state from then on.
    pub(super) fn end_startup(&mut self) {
        if self.shows_range() && !matches!(self.view_state.startup, Startup::AwaitingStore) {
            self.view_state.startup = Startup::Done;
        }
    }

    /// Whether the app shows the stack of the range under review in the workspace under review, which it doesn't until
    /// the stack of the range that the view state restored arrives, or the stack of the workspace that the app switched
    /// to.
    pub(super) fn shows_range(&self) -> bool {
        self.stack.as_ref().is_some_and(|stack| {
            *stack.stack.range() == self.reviewing.range() && stack.workspace.as_deref() == self.workspace_name()
        })
    }

    /// Saves the view state if it changed: at once, or after a change of only the draft, as `draft_save` says.
    pub(super) fn save_view_state(&mut self, draft_save: DraftSave) {
        if !matches!(self.view_state.startup, Startup::Done) || self.store != StoreState::Open {
            return;
        }

        let current = self.current_view_state();
        let state = &mut self.view_state;
        if state.last_saved.as_ref() == Some(&current) {
            state.changed_at = None;
            return;
        }

        let only_draft = state
            .last_saved
            .as_ref()
            .is_some_and(|last| last.eq_without_draft(&current));

        if only_draft && draft_save == DraftSave::Debounced {
            match state.changed_at {
                Some(changed_at) if self.now.instant - changed_at >= DEBOUNCE => {}
                Some(_) => return,
                None => {
                    state.changed_at = Some(self.now.instant);
                    self.effects.push(Effect::WakeAfter(DEBOUNCE));
                    return;
                }
            }
        }

        state.changed_at = None;
        self.write_view_state(&current);
        self.view_state.last_saved = Some(current);
    }

    /// Whether the item at the unreviewed list's place is known: the commit of its description or hunk has its diffs,
    /// or without an item, the commits from the oldest up to the first one with something unreviewed do, so that the
    /// list's first item is the first in review order.
    fn unreviewed_place_is_known(&self) -> bool {
        let item = &self.list_places().get(ListKind::Unreviewed).item;
        // The commits come newest first, and review order starts at the oldest.
        for index in (0..self.stack_document.commits.len()).rev() {
            let Some(progress) = self.progress.commit(index) else {
                return false;
            };
            if !progress.total.is_known() {
                // The description comes before the files. With no saved review to reconcile, its commit can be
                // selected once the earlier commits and the description's review state are known.
                return matches!(self.view_state.startup, Startup::SelectingUnreviewedCommit)
                    && item.is_none()
                    && self.named_changes.is_empty()
                    && progress
                        .description
                        .is_some_and(|description| description.is_known() && !description.is_complete())
                    && matches!(self.unreviewed.get(0), Some((first, ReviewTarget::Description(_))) if first == index);
            }

            let is_place = match item {
                Some(ItemKey::Hunk(HunkRef { change, .. }) | ItemKey::Description(change)) => {
                    *change == self.stack_document.commits[index].change
                }
                _ => progress.total.reviewed() < progress.total.total(),
            };
            if is_place {
                return true;
            }
        }

        !self.stack_document.commits.is_empty()
    }

    /// Selects `saved`, the selection of the view state, and returns whether the document of its range found the nodes
    /// of its parts, which it may only find once it has listed its files and the diffs that hold them arrived.
    fn restore_selection(&mut self, saved: &SavedSelection) -> bool {
        self.selection = self.restored(saved);
        // The modes that the restore opens next act on the nodes.
        self.resolve_insides();

        !self.selection.is_awaiting()
    }

    /// Restores the places of the lists and the modes of `view`, once the selection is restored, and leaves the list
    /// that was open to open once its item is known, with `draft`.
    fn restore_modes(&mut self, view: StackView, draft: Option<String>) {
        self.restore_list_places(view.places, view.shown_kind);
        self.view_state.startup = match view.list {
            Some(kind) => Startup::OpeningList { kind, draft },
            None => {
                self.restore_draft(draft);

                Startup::Done
            }
        };
    }

    /// Opens the comment editor with `draft` on the selection, as `cc` opens it: on the comment at the selection's
    /// level that holds all of the selection, or on a new one.
    fn restore_draft(&mut self, draft: Option<String>) {
        let Some(draft) = draft else {
            return;
        };

        self.act(Action::Comment);

        if let Some(OverlayState::Editor(editor)) = self.modes.input_mut() {
            editor.set_text(&draft);
        }
    }

    /// The view of the stack as it is now, if the app shows one.
    fn stack_view(&self) -> Option<StackView> {
        self.stack.as_ref()?;

        Some(StackView {
            selection: self.saved(&self.selection),
            list: self.list().map(|list| list.kind()),
            shown_kind: self.list_panel_kind(),
            places: self.list_places().clone(),
            query: self
                .search_query()
                .cloned()
                .zip(self.search_scope().map(SearchScope::saved)),
        })
    }

    /// The view state as it is now.
    fn current_view_state(&self) -> ViewState {
        let draft = match self.modes.input() {
            Some(OverlayState::Editor(editor)) => Some(editor.textarea.lines().join("\n")),
            _ => None,
        };

        ViewState {
            reviewing: Some(self.reviewing.saved()),
            view_options: self.view_options.clone(),
            view: self.stack_view(),
            draft,
        }
    }

    fn write_view_state(&mut self, state: &ViewState) {
        let Some(workspace) = self.workspace_name() else {
            return;
        };
        self.effects.push(Effect::Write(store::Write::SaveUiState {
            key: view_state_key(workspace),
            value: postcard::to_allocvec(state).expect("the view state encodes"),
        }));
    }
}

/// The key of the view state of the workspace `workspace` in the store's state of the interface.
pub(crate) fn view_state_key(workspace: &str) -> String {
    format!("view {workspace}")
}

/// When [`App::save_view_state`] saves a change of only the draft of a comment.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum DraftSave {
    /// Once the draft didn't change for [`DEBOUNCE`], for which the app asks the runtime to wake it.
    Debounced,

    /// At once, as when the app quits.
    Now,
}

/// What the user had of the stack.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct StackView {
    /// The selection, by the keys of its commits, its version and its parts inside them.
    selection: SavedSelection,

    /// The open list, the innermost one if several are open.
    list: Option<ListKind>,

    /// The list that the list panel shows while no list is open.
    shown_kind: ListKind,

    /// The place of each list, which it opens at.
    places: ListPlaces,

    /// The query of the search, with how it matches and what it looks through.
    query: Option<(SearchQuery, SavedScope)>,
}

/// The step that the startup of the app is at, or the restore of a view after a switch to another workspace, which goes
/// through the same steps. Each step waits for what it needs, whichever order the stack, the stored review and the
/// diffs arrive in. The user's first input ends the startup at whatever step it is at, once the stack of the range
/// shows and the store read the view state.
#[derive(Default)]
enum Startup {
    /// The store is opening, so the app doesn't know yet whether the last run left a view state.
    #[default]
    AwaitingStore,

    /// The app waits for the stack of the range under review, to restore the saved view, with the draft of the comment
    /// of the last run, or else to start as at a first start.
    AwaitingStack { draft: Option<String> },

    /// The app restores the saved view: the search at once, and then the selection and the modes once
    /// the nodes of the saved selection exist.
    Restoring {
        view: Box<StackView>,
        draft: Option<String>,

        /// Whether the app tried to restore the search, which it does once, at the first step.
        tried_search: bool,
    },

    /// The app opens the list that was open, with the draft of the comment that was being written. It opens the
    /// unreviewed list only once the item at its place is known, because its items depend on the diffs.
    OpeningList { kind: ListKind, draft: Option<String> },

    /// At a first start, the app selects the commit of the unreviewed list's first item once the item is known, and
    /// leaves the list closed on that item.
    SelectingUnreviewedCommit,

    /// The start is over, and the app saves the view state as it changes.
    Done,
}

/// How long the app waits after a change of the draft before it saves it, so that typing doesn't write on every key.
const DEBOUNCE: Duration = Duration::from_millis(500);
