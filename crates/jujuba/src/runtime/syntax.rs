//! Parses file versions, computes the semantic diffs of their trees and highlights chunks of their rows, on rayon's
//! threads.
//!
//! The trees are cached by content and language, so each version is parsed once, whichever commits show it. A file's
//! old version is parsed from scratch and its new version is parsed again from the old tree and the edits of the line
//! diff, which is much faster than a second parse. The cache drops the trees that it evicts on the worker that inserts
//! a new one, because dropping a large tree takes milliseconds. The semantic diffs are cached too, by the contents and
//! the language of the two versions, since a diff that timed out or one of a large file would take as long again.

use std::{
    ops::Range,
    panic::{self, AssertUnwindSafe},
    sync::Arc,
    time::{Duration, Instant},
};

use itertools::Itertools as _;
use quick_cache::{Weighter, sync::Cache};
use semantic::{Limits, SemanticHighlights, Unavailable};
use syntax::{Edit, Language, ParseError, Tree};

use crate::{
    app::{ChunkSpans, Event, FileTrees, HighlightRequest, NoSemantic, ParseRequest, PlainReason, SemanticRequest},
    content::{ContentId, PreparedDiff},
    runtime::Job,
};

/// The caches of the workers' trees and semantic diffs, each bounded by an estimate of its memory.
#[derive(Clone)]
pub(super) struct Parser {
    trees: Arc<Cache<(ContentId, Language), Arc<Tree>, ByTreeWeight>>,
    semantic: Arc<Cache<SemanticKey, CachedSemantic, BySemanticWeight>>,
}

impl Parser {
    pub(super) fn new() -> Self {
        // Compiling the queries of every language takes about 230 ms, which the first parse of each language would
        // spend within its deadline otherwise.
        rayon::spawn(Language::load_all);

        Self {
            trees: Arc::new(super::cache(1024, 512 << 20, ByTreeWeight)),
            semantic: Arc::new(super::cache(1024, 256 << 20, BySemanticWeight)),
        }
    }

    /// Parses the versions that `request` asks for, and sends their trees to `job`.
    pub(super) fn parse(&self, job: Job, request: ParseRequest) {
        let parser = self.clone();
        rayon::spawn(move || {
            // A panic on a rayon thread would abort the process, so a text that makes the parser panic only shows as
            // plain text.
            let result =
                panic::catch_unwind(AssertUnwindSafe(|| parser.trees_of(&request))).unwrap_or(Err(PlainReason::Failed));
            job.send(Event::Parsed {
                key: request.key,
                id: request.id,
                result,
            });
        });
    }

    /// Computes the semantic diff that `request` asks for, or takes it from the cache, and sends it to `job`. A
    /// cancelled diff sends nothing, since the app dropped its request.
    pub(super) fn semantic(&self, job: Job, request: SemanticRequest) {
        let parser = self.clone();
        rayon::spawn(move || {
            let Some(result) = parser.semantic_of(&request) else {
                return;
            };
            job.send(Event::SemanticDiffed {
                key: request.key,
                id: request.id,
                result,
            });
        });
    }

    /// Highlights the rows of the chunk that `request` asks for, and sends the spans to `job`.
    pub(super) fn highlight(job: Job, request: HighlightRequest) {
        rayon::spawn(move || {
            let spans = |tree: &Option<Arc<Tree>>, range: &Range<usize>| match tree {
                Some(tree) if !range.is_empty() => tree.highlights(range.clone()).collect(),
                _ => Vec::new(),
            };
            let trees = &request.trees;
            let spans = panic::catch_unwind(AssertUnwindSafe(|| ChunkSpans {
                old: spans(&trees.old, &request.old),
                new: spans(&trees.new, &request.new),
            }))
            .unwrap_or_default();
            job.send(Event::Highlighted {
                chunk: request.chunk,
                spans: Arc::new(spans),
            });
        });
    }

    /// Drops `trees` on a worker.
    pub(super) fn drop_trees(trees: Vec<Arc<FileTrees>>) {
        rayon::spawn(move || drop(trees));
    }

    fn trees_of(&self, request: &ParseRequest) -> Result<Arc<FileTrees>, PlainReason> {
        /// The longest that a parse of one version may take before the file shows as plain text.
        const PARSE_DEADLINE: Duration = Duration::from_secs(1);

        let PreparedDiff { shape, text, .. } = &*request.diff;
        let text = text.as_ref().ok_or(PlainReason::Failed)?;
        let (language, cancel) = (request.language, &*request.cancel);
        let parse = || -> Result<FileTrees, ParseError> {
            let old = match &shape.old_id {
                None => None,
                Some(id) => Some(self.cached(id, language, || {
                    Tree::parse(language, text.old.clone(), Instant::now() + PARSE_DEADLINE, cancel)
                })?),
            };
            let new = match &shape.new_id {
                None => None,
                Some(id) => Some(self.cached(id, language, || {
                    let deadline = Instant::now() + PARSE_DEADLINE;
                    let Some(old) = &old else {
                        return Tree::parse(language, text.new.clone(), deadline, cancel);
                    };

                    let edits = text
                        .diff
                        .edits()
                        .map(|edit| Edit {
                            old: edit.old,
                            new: edit.new,
                        })
                        .collect_vec();

                    old.reparse(text.new.clone(), &edits, deadline, cancel)
                })?),
            };

            Ok(FileTrees { old, new })
        };

        // A cancelled parse's result goes nowhere, since the app dropped its request.
        parse().map(Arc::new).map_err(|error| match error {
            ParseError::Timeout | ParseError::Cancelled => PlainReason::Timeout,
            ParseError::TooLarge => PlainReason::TooLargeToParse,
        })
    }

    /// The tree of the content `id` in `language` from the cache, or else from `parse`, which then goes into the cache.
    fn cached(
        &self,
        id: &ContentId,
        language: Language,
        parse: impl FnOnce() -> Result<Tree, ParseError>,
    ) -> Result<Arc<Tree>, ParseError> {
        let key = (id.clone(), language);
        if let Some(tree) = self.trees.get(&key) {
            return Ok(tree);
        }

        let tree = Arc::new(parse()?);
        self.trees.insert(key, tree.clone());

        Ok(tree)
    }

    /// The semantic diff that `request` asks for, or `None` if the app cancelled the request, which a later request
    /// computes again.
    fn semantic_of(&self, request: &SemanticRequest) -> Option<Result<Arc<SemanticHighlights>, NoSemantic>> {
        /// The longest that the semantic diff of a file may take before the file shows the word mode's highlights.
        const SEMANTIC_DEADLINE: Duration = Duration::from_secs(1);

        let (Some(text), Some(old_id), Some(new_id)) = (
            request.diff.text.as_ref(),
            &request.diff.shape.old_id,
            &request.diff.shape.new_id,
        ) else {
            return Some(Err(NoSemantic::Failed));
        };

        // The trees must be those of the diff's texts. Trees of other versions mean that the app paired them wrongly,
        // which says nothing about the versions, so the failure isn't cached.
        if *request.old.text() != *text.diff.old_text() || *request.new.text() != *text.diff.new_text() {
            return Some(Err(NoSemantic::Failed));
        }

        let key: SemanticKey = (old_id.clone(), new_id.clone(), request.language);
        if let Some(cached) = self.semantic.get(&key) {
            return Some(cached.result);
        }

        let deadline = Instant::now() + SEMANTIC_DEADLINE;
        // A panic on a rayon thread would abort the process, so a diff that makes the semantic diff panic only shows
        // the word mode's highlights.
        let result = panic::catch_unwind(AssertUnwindSafe(|| {
            semantic::highlights(
                &text.diff,
                &request.old,
                &request.new,
                Limits::default(),
                deadline,
                &request.cancel,
            )
        }));
        let result = match result {
            Ok(Ok(highlights)) => Ok(Arc::new(highlights)),
            Ok(Err(Unavailable::Cancelled)) => return None,
            Ok(Err(Unavailable::Timeout)) => Err(NoSemantic::Timeout),
            Err(_) => Err(NoSemantic::Failed),
        };
        self.semantic.insert(
            key,
            CachedSemantic {
                result: result.clone(),
                text_len: text.old.len() + text.new.len(),
            },
        );

        Some(result)
    }
}

/// The contents of the old and the new version of a file, and their language, which decide its semantic diff.
type SemanticKey = (ContentId, ContentId, Language);

/// A semantic diff, or why it is unavailable, with the size of the file's texts, which its weight derives from.
#[derive(Clone)]
struct CachedSemantic {
    result: Result<Arc<SemanticHighlights>, NoSemantic>,
    text_len: usize,
}

/// Weighs a semantic diff by the texts of its file, since its highlights grow with the changed rows.
#[derive(Clone)]
struct BySemanticWeight;

impl Weighter<SemanticKey, CachedSemantic> for BySemanticWeight {
    fn weight(&self, _: &SemanticKey, cached: &CachedSemantic) -> u64 {
        (cached.text_len as u64).max(1)
    }
}

/// Weighs a tree by its text, since a tree takes 30 to 110 times as much memory.
#[derive(Clone)]
struct ByTreeWeight;

impl Weighter<(ContentId, Language), Arc<Tree>> for ByTreeWeight {
    fn weight(&self, _: &(ContentId, Language), tree: &Arc<Tree>) -> u64 {
        (tree.text().len() as u64 * 64).max(1)
    }
}
