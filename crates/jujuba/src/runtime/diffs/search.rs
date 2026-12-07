//! The search of the sources of a request: the texts that the app sends, and the rows of the diffs of files. The
//! sources are searched in parallel on rayon's threads, first those whose texts the worker has at once, whose matches
//! go to the app right away, and then the diffs that it has to prepare, whose matches follow as they are found.

use std::{
    mem,
    panic::{self, AssertUnwindSafe},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use futures::{StreamExt as _, future};
use itertools::Itertools as _;
use rayon::iter::{IntoParallelIterator as _, ParallelIterator as _};
use tokio::sync::oneshot;

use crate::{
    app::{Event, MAX_MATCHES, SearchMatch, SearchRequest, SearchResults, Source, TextMatch},
    content::{PreparedDiff, RowsText},
    runtime::{Job, diffs::Diffs, query::Query},
};

impl Diffs {
    /// Finds the matches that `request` asks for, and sends them to `job` as it finds them.
    pub(in crate::runtime) fn search(&self, job: Job, request: SearchRequest) {
        let diffs = self.clone();
        tokio::spawn(async move { diffs.find(&job, request).await });
    }

    /// Searches the sources of `request` whose texts the worker has and sends their matches. Then, until the search is
    /// cancelled, it prepares the missing diffs, puts them into the cache, and sends the matches in them. Each message
    /// holds the results of all the sources that the search scanned so far, which the app takes as they are. They keep
    /// only the first [`MAX_MATCHES`] matches in the order of the sources, so once the matches of the sources before a
    /// source make up that many, the search stops preparing the diffs of the sources after it.
    async fn find(&self, job: &Job, request: SearchRequest) {
        /// How often a search that prepares diffs sends the matches that it found so far.
        const PROGRESS_INTERVAL: Duration = Duration::from_millis(50);

        let SearchRequest {
            id,
            pattern,
            paths,
            one_item_per_source,
            sources,
            cancel,
        } = request;
        let query = Arc::new(Query::new(pattern, paths));
        // The index of the first source that can't add to the first `MAX_MATCHES`.
        let limit = AtomicUsize::new(sources.len());
        let mut kept = Kept {
            counts: vec![0; sources.len()],
            matches: Vec::new(),
        };
        let results = |kept: &Kept| kept.results(&sources, one_item_per_source);

        let (mut ready, mut missing) = (Vec::new(), Vec::new());
        for (index, source) in sources.iter().enumerate() {
            match source {
                Source::Diff { key, .. } => match self.caches.rows_texts.get(key) {
                    Some(rows) => ready.push((index, Some(DiffRows::Joined(rows)))),
                    None => match self.caches.diffs.peek(key) {
                        Some(diff) => ready.push((index, Some(DiffRows::Diff(diff)))),
                        None => missing.push(index),
                    },
                },
                _ => ready.push((index, None)),
            }
        }
        let Some(scanned) = self.scan(&query, &sources, ready, &cancel).await else {
            return;
        };
        kept.add(scanned, &limit);
        let done = missing
            .first()
            .is_none_or(|&first| first >= limit.load(Ordering::Relaxed));
        job.send(Event::Searched {
            id,
            results: results(&kept),
            done,
        });
        if done {
            return;
        }

        // The missing sources are in order, so the first that the limit excludes ends the stream.
        let mut prepared = futures::stream::iter(missing)
            .take_while(|&index| future::ready(index < limit.load(Ordering::Relaxed)))
            .map(|index| {
                let source = &sources[index];
                async move {
                    let Source::Diff { key, path, .. } = source else {
                        unreachable!("only diffs are missing");
                    };
                    (index, self.prepare(path, key).await.ok().map(DiffRows::Diff))
                }
            })
            .buffer_unordered(rayon::current_num_threads());
        let mut batch = Vec::new();
        let mut sent = Instant::now();
        loop {
            let next = prepared.next().await;
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            let is_last = next.is_none();
            if let Some((index, diff)) = next {
                batch.push((index, diff));
            }
            if !is_last && sent.elapsed() < PROGRESS_INTERVAL {
                continue;
            }
            let Some(scanned) = self.scan(&query, &sources, mem::take(&mut batch), &cancel).await else {
                return;
            };
            if kept.add(scanned, &limit) || is_last {
                job.send(Event::Searched {
                    id,
                    results: results(&kept),
                    done: is_last,
                });
            }
            if is_last {
                return;
            }
            sent = Instant::now();
        }
    }

    /// The matches of `query` in the sources at the indices of `batch`, each with its rows if it is a diff's, searched
    /// in parallel on rayon's threads, in order, or `None` once the search is cancelled. A large diff's matches come in
    /// several parts, one per chunk of its rows.
    async fn scan(
        &self,
        query: &Arc<Query>,
        sources: &Arc<[Source]>,
        batch: Vec<(usize, Option<DiffRows>)>,
        cancel: &Arc<AtomicBool>,
    ) -> Option<Vec<(usize, Vec<SearchMatch>)>> {
        /// The most rows of a diff that one task of a search looks through, so that the threads share the rows of a
        /// large diff.
        const CHUNK_ROWS: usize = 2048;

        let (query, sources, caches, cancelled) = (query.clone(), sources.clone(), self.caches.clone(), cancel.clone());
        let (sender, receiver) = oneshot::channel();
        rayon::spawn(move || {
            // A panic on a rayon thread would abort the process, so a batch that makes the search panic has no matches.
            let matches = panic::catch_unwind(AssertUnwindSafe(|| {
                let chunks = batch
                    .into_par_iter()
                    .flat_map_iter(|(index, rows)| {
                        let rows = rows.map(|rows| match (rows, &sources[index]) {
                            (DiffRows::Joined(rows), _) => rows,
                            (DiffRows::Diff(diff), Source::Diff { key, .. }) => {
                                let rows = Arc::new(RowsText::new(&diff));
                                caches.rows_texts.insert(key.clone(), rows.clone());
                                rows
                            }
                            (DiffRows::Diff(_), _) => unreachable!("only the source of a diff has its rows"),
                        });
                        let count = rows.as_ref().map_or(0, |rows| rows.rows.len());
                        (0..count.div_ceil(CHUNK_ROWS).max(1)).map(move |chunk| {
                            let range = chunk * CHUNK_ROWS..((chunk + 1) * CHUNK_ROWS).min(count);
                            (index, rows.clone(), range)
                        })
                    })
                    .collect::<Vec<_>>();
                chunks
                    .into_par_iter()
                    .map_init(
                        || query.matcher(),
                        |matcher, (index, diff_rows, rows)| {
                            if cancelled.load(Ordering::Relaxed) {
                                return (index, Vec::new());
                            }
                            // The matches by the hunk and the row of a diff, or the line of a description.
                            let mut matches: Vec<((u32, u32), TextMatch)> = Vec::new();
                            let mut texts = Vec::new();
                            match (&sources[index], diff_rows) {
                                (Source::Description { text, .. }, _) => {
                                    for (line, text) in (0..).zip(text.lines()) {
                                        matcher.find(text, &mut texts);
                                        matches.extend(texts.drain(..).map(|found| ((0, line), found)));
                                    }
                                }
                                (Source::Diff { .. }, Some(text)) => {
                                    matches.extend(matcher.find_in_rows(&text, rows).into_iter().map(
                                        |(row, found)| {
                                            let row = text.rows[row];
                                            ((row.hunk, row.row), found)
                                        },
                                    ));
                                }
                                (source, _) => {
                                    if let Some(text) = source.line() {
                                        matcher.find(&text, &mut texts);
                                        matches.extend(texts.drain(..).map(|found| ((0, 0), found)));
                                    }
                                }
                            }
                            // Several matches of a regex in one line are one match, as the line is one row of the list.
                            matches.dedup_by(|(next_place, next), (first_place, first)| {
                                let is_same_line = first_place == next_place;
                                if is_same_line {
                                    first.ranges.append(&mut next.ranges);
                                }
                                is_same_line
                            });
                            matches.truncate(MAX_MATCHES);
                            let source = u32::try_from(index).expect("a search has fewer than 2^32 sources");
                            let matches = matches
                                .into_iter()
                                .map(|((hunk, line), found)| SearchMatch {
                                    source,
                                    hunk,
                                    line,
                                    ranges: found.ranges.into(),
                                    score: found.score,
                                })
                                .collect();
                            (index, matches)
                        },
                    )
                    .collect::<Vec<_>>()
            }));
            let _ = sender.send(matches.unwrap_or_default());
        });

        let matches = receiver.await.ok()?;
        (!cancel.load(Ordering::Relaxed)).then_some(matches)
    }
}

/// The matches that a search keeps of the sources that it scanned so far.
struct Kept {
    /// The number of matches of each source.
    counts: Vec<usize>,

    /// The first [`MAX_MATCHES`] matches, in the order of the sources.
    matches: Vec<SearchMatch>,
}

impl Kept {
    /// Adds the matches of the sources in `scanned`, moves `limit`, the index of the first source that can't add to
    /// the first [`MAX_MATCHES`] matches, and returns whether any of the matches were kept.
    fn add(&mut self, mut scanned: Vec<(usize, Vec<SearchMatch>)>, limit: &AtomicUsize) -> bool {
        for (index, matches) in &scanned {
            self.counts[*index] += matches.len();
        }
        let mut total = 0;
        if let Some(last) = self.counts[..limit.load(Ordering::Relaxed)].iter().position(|count| {
            total += count;
            total >= MAX_MATCHES
        }) {
            limit.store(last + 1, Ordering::Relaxed);
        }
        // The parts of a large diff are in order already, and a stable sort keeps them so.
        scanned.sort_by_key(|(index, _)| *index);
        let mut found = scanned
            .into_iter()
            .filter(|(index, _)| *index < limit.load(Ordering::Relaxed))
            .flat_map(|(_, matches)| matches)
            .peekable();
        let Some(first) = found.peek() else {
            return false;
        };
        // Each source is scanned once, so the new matches go between the matches of the sources before and after them.
        let after = self
            .matches
            .split_off(self.matches.partition_point(|old| old.source < first.source));
        self.matches
            .extend(found.merge_by(after, |new, old| new.source < old.source));
        self.matches.truncate(MAX_MATCHES);

        true
    }

    /// The results of the kept matches in `sources`, as [`SearchResults::new`] builds them.
    fn results(&self, sources: &[Source], one_item_per_source: bool) -> SearchResults {
        let is_truncated = self.counts.iter().sum::<usize>() >= MAX_MATCHES;
        SearchResults::new(sources, &self.matches, one_item_per_source, is_truncated)
    }
}

/// The rows of a diff that a search scans: their text from the cache, or the diff, whose rows the scan joins into a
/// text and caches.
enum DiffRows {
    Joined(Arc<RowsText>),
    Diff(Arc<PreparedDiff>),
}
