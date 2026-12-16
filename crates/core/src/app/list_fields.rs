//! Semantic searchable text fields of list items, decoupling list search from view formatting.

use std::{fmt::Write as _, ops::Range};

use itertools::Itertools as _;
use jujuba_diff::RowKind;
use jujuba_model::{ChangeId, RepoPath, Side};
use jujuba_review::{Comment, CommentTarget};

use crate::{
    app::{App, CHANGE_ID_LEN, ListItem, ReviewTarget, SearchMatch, models::SearchTarget},
    commits::CommitModel,
};

/// A semantic text field of a [`ListItem`] that list search matches against and the view highlights.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ListField {
    /// The commit's short change ID, or the oldest commit of a range.
    CommitOldest,

    /// The newest commit of a range of several commits.
    CommitNewest,

    /// Whether a comment is `open` or `yanked`.
    Status,

    /// The `outdated` label on an outdated comment.
    Outdated,

    /// Where the item lives (file name or `file:line`, folder, `"description"`, `"description of <id>"`, `"commit"`,
    /// `"commits"`, `"path"`, `"folder"`, or `"{n} locations"`).
    Place,

    /// The parent directory of a file in the unreviewed list.
    Directory,

    /// The item's main text (comment first line, file name, or matched line).
    Text,
}

/// The searchable semantic fields of a [`ListItem`], in display order.
///
/// List search joins non-empty fields with a single space so queries match within or across fields without depending
/// on column spacing, separators, or styles, and maps matched byte ranges back to each [`ListField`].
pub(crate) struct ListSearchFields {
    fields: Vec<(ListField, String)>,
}

impl ListSearchFields {
    /// The searchable fields of `item`, or empty if the item is gone.
    pub(crate) fn of(app: &App, item: &ListItem) -> Self {
        let mut fields = Vec::with_capacity(6);
        visit_item_fields(app, item, &mut |field, text| {
            fields.push((field, text.to_owned()));
        });

        Self { fields }
    }

    /// Writes the single-space-joined searchable text of an unreviewed target into `out`, clearing `out` first.
    pub(crate) fn write_unreviewed_text(app: &App, commit: usize, target: &ReviewTarget, out: &mut String) {
        out.clear();
        let mut first = true;
        visit_unreviewed_fields(app, commit, target, &mut |_, text| {
            push_joined(out, &mut first, text);
        });
    }

    /// Writes the single-space-joined searchable text of `item` into `out`, clearing `out` first.
    pub(crate) fn write_item_text(app: &App, item: &ListItem, out: &mut String) {
        out.clear();
        let mut first = true;
        visit_item_fields(app, item, &mut |_, text| {
            push_joined(out, &mut first, text);
        });
    }

    /// Joins all non-empty fields with a single space, as the search worker searches them.
    pub(crate) fn text(&self) -> String {
        self.fields
            .iter()
            .filter(|(_, text)| !text.is_empty())
            .map(|(_, text)| text.as_str())
            .join(" ")
    }

    /// Maps byte `matches` within [`text`](Self::text) back to byte ranges local to `target`.
    pub(crate) fn field_ranges(&self, matches: &[Range<u32>], target: ListField) -> Vec<Range<u32>> {
        if matches.is_empty() {
            return Vec::new();
        }

        let mut offset = 0usize;
        let mut first = true;
        let mut out = Vec::new();
        for (field, text) in &self.fields {
            if text.is_empty() {
                continue;
            }
            if !first {
                offset += 1;
            }
            first = false;

            if *field == target {
                for range in matches {
                    let from = (range.start as usize).saturating_sub(offset).min(text.len());
                    let to = (range.end as usize).saturating_sub(offset).min(text.len());
                    if from < to && text.is_char_boundary(from) && text.is_char_boundary(to) {
                        out.push(from as u32..to as u32);
                    }
                }
            }
            offset += text.len();
        }

        out
    }
}

fn push_joined(out: &mut String, first: &mut bool, text: &str) {
    if text.is_empty() {
        return;
    }
    if !*first {
        out.push(' ');
    }
    *first = false;
    out.push_str(text);
}

fn visit_item_fields(app: &App, item: &ListItem, emit: &mut impl FnMut(ListField, &str)) {
    match item {
        ListItem::Comment(id) => {
            if let Some(comment) = app.comments().get(*id) {
                visit_comment_fields(app, comment, emit);
            }
        }
        ListItem::Unreviewed { commit, target } => visit_unreviewed_fields(app, *commit, target, emit),
        ListItem::Match(found) => visit_search_match_fields(app, found, emit),
    }
}

fn visit_unreviewed_fields(app: &App, commit: usize, target: &ReviewTarget, emit: &mut impl FnMut(ListField, &str)) {
    let model = app.commits().get(commit);

    match target {
        ReviewTarget::Description(change) => {
            emit(ListField::CommitOldest, short_change_id(change, model));
            emit(ListField::Text, "description");
        }
        ReviewTarget::Hunk(hunk) => {
            emit(ListField::CommitOldest, short_change_id(&hunk.change, model));
            emit(ListField::Text, hunk.path.file_name());
            if let Some((directory, _)) = hunk.path.as_ref().rsplit_once('/')
                && !directory.is_empty()
            {
                emit(ListField::Directory, directory);
            }
        }
    }
}

fn visit_comment_fields(app: &App, comment: &Comment, emit: &mut impl FnMut(ListField, &str)) {
    let commits = &comment.commits;

    if commits.is_one() {
        let change = commits.newest();
        emit(
            ListField::CommitOldest,
            short_change_id(change, app.commit_model(change)),
        );
    } else {
        let (oldest, newest) = (commits.oldest(), commits.newest());
        emit(
            ListField::CommitOldest,
            short_change_id(oldest, app.commit_model(oldest)),
        );
        emit(
            ListField::CommitNewest,
            short_change_id(newest, app.commit_model(newest)),
        );
    }

    emit(ListField::Status, if comment.yanked { "yanked" } else { "open" });
    if app.comment_outdated_count(comment.id) > 0 {
        emit(ListField::Outdated, "outdated");
    }

    let place = comment_place(comment);
    emit(ListField::Place, &place);
    emit(
        ListField::Text,
        comment.body.as_ref().lines().next().unwrap_or_default(),
    );
}

fn visit_search_match_fields(app: &App, found: &SearchMatch, emit: &mut impl FnMut(ListField, &str)) {
    let Some(target) = SearchTarget::resolve(app, found) else {
        return;
    };

    let document = app.search_document();
    let emit_commit = |commit: usize, emit: &mut dyn FnMut(ListField, &str)| {
        let Some(model) = document.and_then(|document| document.commits.get(commit)) else {
            return;
        };
        match model.changes() {
            [newest, .., oldest] => {
                emit(
                    ListField::CommitOldest,
                    short_change_id(oldest, app.commit_model(oldest)),
                );
                emit(
                    ListField::CommitNewest,
                    short_change_id(newest, app.commit_model(newest)),
                );
            }
            _ => {
                emit(
                    ListField::CommitOldest,
                    short_change_id(&model.change, app.commit_model(&model.change)),
                );
            }
        }
    };

    match target {
        SearchTarget::ListItem(item) => visit_item_fields(app, item, emit),
        SearchTarget::Description { commit, text } => {
            emit_commit(commit, emit);
            emit(ListField::Place, "description");
            emit(ListField::Text, text.trim_start());
        }
        SearchTarget::Path { commit, path } => {
            emit_commit(commit, emit);
            emit(ListField::Place, "path");
            emit(ListField::Text, path.as_ref());
        }
        SearchTarget::Folder { commit, path } => {
            emit_commit(commit, emit);
            emit(ListField::Place, "folder");
            let mut folder = String::with_capacity(path.as_ref().len() + 1);
            folder.push_str(path.as_ref());
            folder.push('/');
            emit(ListField::Text, &folder);
        }
        SearchTarget::Diff { commit, path, row } => {
            emit_commit(commit, emit);
            let (place, text) = diff_match_place_and_text(path, row);
            emit(ListField::Place, &place);
            emit(ListField::Text, text.trim_start());
        }
    }
}

/// The short change ID slice shown for `change`, using `model`'s unique prefix length when loaded.
fn short_change_id<'a>(change: &'a ChangeId, model: Option<&CommitModel>) -> &'a str {
    let prefix_len = model.map_or(0, |model| model.details.change_id_prefix_len);
    let id: &str = change.as_ref();

    &id[..id.len().min(CHANGE_ID_LEN.max(prefix_len))]
}

/// The searchable place string of `comment`, matching what the comments list displays in its place column.
pub(crate) fn comment_place(comment: &Comment) -> String {
    if comment.targets.len() > 1 {
        return format!("{} locations", comment.targets.len());
    }

    match comment.targets.first() {
        CommentTarget::Commits if comment.commits.is_one() => "commit".to_owned(),
        CommentTarget::Commits => "commits".to_owned(),
        CommentTarget::Description { .. } if comment.commits.is_one() => "description".to_owned(),
        CommentTarget::Description { change, .. } => format!("description of {}", short_change_id(change, None)),
        CommentTarget::Directory(key) => format!("{key}/"),
        CommentTarget::File { path, .. } => path.file_name().to_owned(),
        CommentTarget::Text { path, side, anchor, .. } => {
            let sign = if *side == Side::Old { "-" } else { "" };

            format!("{}:{sign}{}", path.file_name(), anchor.range().start.line)
        }
    }
}

/// The searchable place and line text of a diff match.
pub(crate) fn diff_match_place_and_text<'a>(path: &RepoPath, row: Option<(RowKind, &'a str)>) -> (String, &'a str) {
    let name = path.file_name();
    match row {
        Some((kind, text)) => {
            let mut place = String::with_capacity(name.len() + 8);
            place.push_str(name);
            place.push(':');
            match kind {
                RowKind::Context { new, .. } | RowKind::Added { new } => {
                    let _ = write!(place, "{new}");
                }
                RowKind::Removed { old } => {
                    let _ = write!(place, "-{old}");
                }
            }

            (place, text)
        }
        None => (name.to_owned(), ""),
    }
}

#[cfg(test)]
mod tests {
    use jujuba_model::LineNumber;

    use super::*;

    #[test]
    fn field_ranges_maps_cross_field_and_skips_empty_fields() {
        let fields = ListSearchFields {
            fields: vec![
                (ListField::CommitOldest, "abcd".to_owned()),
                (ListField::Status, String::new()),
                (ListField::Place, "lib.rs:10".to_owned()),
                (ListField::Text, "hello café".to_owned()),
            ],
        };

        assert_eq!(fields.text(), "abcd lib.rs:10 hello café");
        // Match spanning the end of CommitOldest ("cd"), the space, and the start of Place ("lib").
        let cross = std::slice::from_ref(&(2..8));
        assert_eq!(
            fields.field_ranges(cross, ListField::CommitOldest),
            std::slice::from_ref(&(2..4))
        );
        assert_eq!(
            fields.field_ranges(cross, ListField::Place),
            std::slice::from_ref(&(0..3))
        );
        assert_eq!(fields.field_ranges(cross, ListField::Text), []);

        // Match inside UTF-8 multibyte character is safely dropped rather than panicking.
        let text_start = "abcd lib.rs:10 ".len() as u32;
        let bad_utf8 = text_start + 9..text_start + 10; // middle of 'é'
        assert_eq!(
            fields.field_ranges(std::slice::from_ref(&bad_utf8), ListField::Text),
            []
        );

        // Exact UTF-8 character range succeeds.
        let good_utf8 = text_start + 6..text_start + 11; // "café"
        assert_eq!(
            fields.field_ranges(std::slice::from_ref(&good_utf8), ListField::Text),
            std::slice::from_ref(&(6..11))
        );
    }

    #[test]
    fn diff_match_place_formats_added_removed_and_missing_rows() {
        let path = RepoPath::new("src/lib.rs");
        assert_eq!(
            diff_match_place_and_text(
                &path,
                Some((
                    RowKind::Added {
                        new: LineNumber::new(42)
                    },
                    "fn a()"
                ))
            ),
            ("lib.rs:42".to_owned(), "fn a()")
        );
        assert_eq!(
            diff_match_place_and_text(
                &path,
                Some((
                    RowKind::Removed {
                        old: LineNumber::new(7)
                    },
                    "fn old()"
                ))
            ),
            ("lib.rs:-7".to_owned(), "fn old()")
        );
        assert_eq!(diff_match_place_and_text(&path, None), ("lib.rs".to_owned(), ""));
    }
}
