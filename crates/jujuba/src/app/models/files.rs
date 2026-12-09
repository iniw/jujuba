//! The files pane: the entries of the position's commit in their folders, with the comments on folders and files
//! under their rows.

use std::ops::Range;

use model::{HunkId, RepoPath};
use outline::{FileLayout, Folder, Node, Part};
use review::Progress;

use crate::{
    app::{
        App, MatchText, NodeRef, Pane, Pulse,
        models::{ChangeLabel, PaneComment, PaneFrame, PaneModel, RowState, stack::progress_width},
        panes::{FilesLineRef, FilesPaneLines},
        progress::CommitProgress,
    },
    commits::FileStatus,
};

/// What the files pane shows.
pub struct FilesPane<'a> {
    app: &'a App,

    /// The lines, or `None` while the panes show no commit.
    lines: Option<FilesPaneLines<'a>>,

    /// The progress of the commit whose entries the pane lists.
    progress: Option<&'a CommitProgress>,

    /// The entry that holds the position, while the position is below the entries.
    position_entry: Option<Node<'a, HunkId>>,

    frame: PaneFrame,
}

impl<'a> FilesPane<'a> {
    /// What the files pane shows.
    pub fn new(app: &'a App) -> Self {
        let lines = FilesPaneLines::new(app);
        let progress = lines
            .as_ref()
            .and_then(|lines| app.document_progress(lines.commit.index_in_parent()));
        let body = app.panes().body(Pane::Files);
        let frame = PaneFrame::new(
            app,
            Pane::Files,
            progress_width(body.width, progress.map_or(0, |progress| progress.total.total())),
            lines
                .as_ref()
                .and_then(|lines| lines.position())
                .map(|index| index as u32),
        );

        FilesPane {
            app,
            lines,
            progress,
            position_entry: app.position_entry(),
            frame,
        }
    }
}

impl<'a> FilesPane<'a> {
    /// The row that the line at `index` shows, or that the comment there shows under: an entry or a folder of the
    /// document that the panes show.
    pub(crate) fn part(&self, index: usize) -> Option<Part<'a, HunkId>> {
        self.lines.as_ref()?.row(index)
    }

    fn row(&self, lines: &FilesPaneLines<'a>, row: Part<'a, HunkId>) -> FilesLine<'a> {
        let (commit, model) = (lines.commit, lines.model);
        let commit_index = commit.index_in_parent() as u32;
        let folds = &self.app.view_options().folds;
        let holds_position = |entry: Node<'_, HunkId>| self.position_entry.is_some_and(|held| held.id() == entry.id());
        // Only the changes of the stack's commits pulse, and an interdiff's files belong to none of them.
        let pulses = self.app.interdiff().is_none();

        match row {
            Part::Folder(folder) => FilesLine::Folder {
                path: folder.key(),
                is_closed: folds.is_closed(folder.key()),
                depth: folder.key().depth(),
                row: FilesRow {
                    // A folder holds consecutive entries.
                    progress: self.progress.map(|progress| {
                        let first = folder.first().index_in_parent();

                        progress.entries(first..first + folder.entries().len())
                    }),
                    state: RowState {
                        is_selected: self.app.is_folder_selected(folder),
                        holds_position: self.position_entry.is_some_and(|entry| {
                            std::iter::successors(entry.folder(), |&folder: &Folder<'_, HunkId>| folder.parent())
                                .any(|holder| holder == folder)
                        }),
                    },
                    matches: self
                        .app
                        .folder_matches(self.app.document_key(), commit_index, folder.key()),
                    pulse: None,
                },
            },
            Part::Node(entry) => {
                let state = RowState {
                    is_selected: self.app.holds_selected(entry),
                    holds_position: holds_position(entry),
                };
                let Some(file) = entry.index_in_parent().checked_sub(model.first_file_entry()) else {
                    return FilesLine::Description {
                        row: FilesRow {
                            progress: self.progress.and_then(|progress| progress.description),
                            state,
                            matches: &[],
                            pulse: pulses.then(|| self.app.description_pulse(&model.change)).flatten(),
                        },
                    };
                };
                let path = &model.files()[file].path;
                // In a tree of directories, a file shows by its name, under the folders of its directories.
                let (depth, name) = match folds.layout() {
                    FileLayout::Tree => (path.depth(), path.file_name()),
                    FileLayout::Flat => (0, path.as_ref()),
                };

                FilesLine::File {
                    path,
                    name,
                    status: model.files()[file].status,
                    depth,
                    row: FilesRow {
                        progress: self.progress.map(|progress| progress.files[file]),
                        state,
                        matches: self.app.matches_on(
                            self.app.document_key(),
                            NodeRef::entry(commit_index, model.file_entry(file) as u32),
                            MatchText::Path(path),
                        ),
                        pulse: pulses.then(|| self.app.file_pulse(&model.change, path)).flatten(),
                    },
                }
            }
        }
    }
}

impl<'a> PaneModel for FilesPane<'a> {
    type Header = FilesHeader<'a>;
    type Line = FilesLine<'a>;

    fn header(&self) -> FilesHeader<'a> {
        let label = |id| ChangeLabel {
            id,
            prefix_len: self
                .app
                .commit_model(id)
                .map_or(0, |commit| commit.details.change_id_prefix_len),
        };

        FilesHeader {
            shown: FilesPaneLines::commit(self.app).map(|(commit, model)| {
                let changes = model.changes();

                ShownCommits {
                    count: changes.len(),
                    range: match changes {
                        [newest, .., oldest] => Some((label(oldest), label(newest))),
                        _ => None,
                    },
                    authored: model.details.authored,
                    files: model.files().len(),
                    lines: model.line_counts(),
                    progress: self
                        .app
                        .document_progress(commit.index_in_parent())
                        .map(|progress| progress.total),
                }
            }),
        }
    }

    fn len(&self) -> usize {
        self.lines.as_ref().map_or(0, FilesPaneLines::count)
    }

    fn line(&self, index: usize) -> Option<FilesLine<'a>> {
        let lines = self.lines.as_ref()?;
        if index >= lines.count() {
            return None;
        }

        Some(match lines.line(index) {
            FilesLineRef::Separator => FilesLine::Separator,
            FilesLineRef::Row(_) => self.row(lines, lines.row(index)?),
            // A comment shows indented under the row that it is on.
            FilesLineRef::Comment { id, .. } => FilesLine::Comment {
                depth: match lines.row(index)? {
                    Part::Folder(folder) => folder.key().depth(),
                    Part::Node(entry) if self.app.view_options().folds.layout() == FileLayout::Tree => entry
                        .index_in_parent()
                        .checked_sub(lines.model.first_file_entry())
                        .map_or(0, |file| lines.model.files()[file].path.depth()),
                    Part::Node(_) => 0,
                },
                comment: PaneComment::new(self.app, id, 0)?,
            },
        })
    }

    fn frame(&self) -> PaneFrame {
        self.frame
    }
}

/// The header of the files pane.
#[derive(Debug, PartialEq)]
pub struct FilesHeader<'a> {
    /// The commits whose entries the pane lists, or `None` while the panes show no commit.
    pub shown: Option<ShownCommits<'a>>,
}

/// The commits whose entries the files pane lists: one commit, or a range of several.
#[derive(Debug, PartialEq)]
pub struct ShownCommits<'a> {
    /// The number of commits.
    pub count: usize,

    /// The oldest and the newest commit of a range of several commits.
    pub range: Option<(ChangeLabel<'a>, ChangeLabel<'a>)>,

    /// When the author wrote the commit, for one commit.
    pub authored: Option<jiff::Timestamp>,

    /// The number of files that the commits change.
    pub files: usize,

    /// The lines that the commits add and remove, as far as the diffs are ready.
    pub lines: (u32, u32),

    /// The progress of the description and the files together.
    pub progress: Option<Progress>,
}

/// A line of the files pane.
#[derive(Debug, PartialEq)]
pub enum FilesLine<'a> {
    /// The description of the commit.
    Description { row: FilesRow<'a> },

    File {
        path: &'a RepoPath,

        /// How the row names the file: by its path, or by its file name under the folders of its directories.
        name: &'a str,

        status: FileStatus,

        /// How many folders the row is under.
        depth: usize,

        row: FilesRow<'a>,
    },

    /// A folder, which shows the progress of everything in it.
    Folder {
        /// The path of the folder's directory.
        path: &'a RepoPath,

        is_closed: bool,
        depth: usize,
        row: FilesRow<'a>,
    },

    /// The line between the description and the files, which no movement selects.
    Separator,

    /// A comment on a folder or a file, under its row.
    Comment { depth: usize, comment: PaneComment<'a> },
}

impl<'a> FilesLine<'a> {
    /// How many folders the line is under.
    pub fn depth(&self) -> usize {
        match *self {
            Self::File { depth, .. } | Self::Folder { depth, .. } | Self::Comment { depth, .. } => depth,
            Self::Description { .. } | Self::Separator => 0,
        }
    }

    /// The row of an entry or a folder, or `None` for the separator and for a comment.
    pub fn row(&self) -> Option<&FilesRow<'a>> {
        match self {
            Self::Description { row } | Self::File { row, .. } | Self::Folder { row, .. } => Some(row),
            Self::Separator | Self::Comment { .. } => None,
        }
    }
}

/// What the row of an entry or a folder shows besides its name.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FilesRow<'a> {
    pub progress: Option<Progress>,
    pub state: RowState,

    /// The bytes of the file's path, or of the folder's path and the `/` after it, that the matches of the search
    /// cover, in order.
    pub matches: &'a [Range<u32>],

    /// The pulse of the description or the file, which a reload changed, while it fades.
    pub pulse: Option<Pulse>,
}
