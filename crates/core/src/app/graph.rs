//! The graph of the stack pane, as `jj log` draws it in one line per commit: each branch of the history is a
//! column, a commit sits in its column, a merge opens a column for each other parent, and the columns of children
//! that share a parent close into the parent's column.

use std::iter;

use itertools::Itertools as _;
use jujuba_repo::Parent;

#[cfg(test)]
mod tests;

/// The graph of a stack: for each line of the stack pane, the commits first and then the base, the cells of the
/// columns, two characters each, with the commit's own column marked by `@`.
#[derive(Debug, Default)]
pub(crate) struct Graph {
    lines: Vec<String>,

    /// For each line, the cells of the edges that go on below it, such as under a line that the pane puts between two
    /// commits.
    continuations: Vec<String>,
}

impl Graph {
    /// The graph of commits with the parents `parents`, in the order of `jj log`, on top of `base_len` visible base
    /// commits.
    pub(crate) fn new(parents: &[&[Parent]], base_len: usize) -> Self {
        let commit_count = parents.len();
        let mut columns: Vec<Option<Target>> = Vec::new();
        let mut lines = Vec::with_capacity(commit_count + base_len);
        let mut continuations = Vec::with_capacity(commit_count + base_len);

        let parents = parents.iter().copied().chain(iter::repeat_n(&[][..], base_len));

        for (line, parents) in parents.enumerate() {
            // The commit takes the leftmost column that waits for it, or the leftmost free column if none does, as a
            // head of the history.
            let waiting = (0..columns.len())
                .filter(|&column| columns[column] == Some(Target::Line(line)))
                .collect_vec();
            let own = waiting.first().copied().unwrap_or_else(|| free_column(&mut columns));

            // The edges to elided ancestors end on the line after their commit, as `~`.
            let elided = (0..columns.len())
                .filter(|&column| columns[column] == Some(Target::Elided))
                .collect_vec();

            for &column in &elided {
                columns[column] = None;
            }

            // The columns of the commit's other children close into its column.
            let closing = waiting.get(1..).unwrap_or_default();

            for &column in closing {
                columns[column] = None;
            }

            // The first parent continues the commit's column, and each other parent joins the column that waits for
            // it already, or opens one.
            let mut targets = parents.iter().filter_map(|parent| match *parent {
                Parent::Stack(index) => Some(Target::Line(index)),
                Parent::Base(index) => (index < base_len).then_some(Target::Line(commit_count + index)),
                Parent::Elided => Some(Target::Elided),
            });
            columns[own] = targets.next();

            let mut opening = Vec::new();
            for target in targets {
                if target != Target::Elided && columns.contains(&Some(target)) {
                    continue;
                }

                let column = free_column(&mut columns);
                columns[column] = Some(target);
                opening.push(column);
            }

            lines.push(draw_line(&columns, own, closing, &opening, &elided));

            while columns.last() == Some(&None) {
                columns.pop();
            }

            let mut continuation: String = columns
                .iter()
                .map(|column| if column.is_some() { "│ " } else { "  " })
                .collect();
            continuation.truncate(continuation.trim_end().len());
            continuations.push(continuation);
        }

        Self { lines, continuations }
    }

    /// The cells of the graph on the pane's line `line`.
    pub(crate) fn line(&self, line: usize) -> &str {
        self.lines.get(line).map_or("", String::as_str)
    }

    /// The cells of the edges that go on below the pane's line `line`.
    pub(crate) fn continuation(&self, line: usize) -> &str {
        self.continuations.get(line).map_or("", String::as_str)
    }
}

/// The mark of a commit's own cell, which the pane replaces with the commit's marker.
pub(crate) const COMMIT: char = '@';

/// The end of an edge to an elided ancestor of the base, on the line after the commit that the edge leaves.
pub(crate) const ELIDED: char = '~';

/// What a column of the graph waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Target {
    /// The commit at this line of the pane.
    Line(usize),

    /// An ancestor of the base, which the graph doesn't show.
    Elided,
}

/// The leftmost column that waits for nothing, which it adds if every column waits.
fn free_column(columns: &mut Vec<Option<Target>>) -> usize {
    columns.iter().position(Option::is_none).unwrap_or_else(|| {
        columns.push(None);

        columns.len() - 1
    })
}

/// The cells of a line: the commit in its column `own`, the columns of `closing` ending in it from the right, those of
/// `opening` starting from it, the `elided` edges ending, and the other columns that go on, with a horizontal line from
/// the commit to the columns that end or start on the line.
fn draw_line(columns: &[Option<Target>], own: usize, closing: &[usize], opening: &[usize], elided: &[usize]) -> String {
    let joined = || closing.iter().chain(opening).copied();
    let low = joined().min().map_or(own, |column| column.min(own));
    let high = joined().max().map_or(own, |column| column.max(own));
    let width = columns
        .len()
        .max(high + 1)
        .max(elided.iter().max().map_or(0, |&column| column + 1));

    let mut line = String::with_capacity(width * 6);
    for column in 0..width {
        let cell = if column == own {
            COMMIT
        } else if closing.contains(&column) {
            '╯'
        } else if opening.contains(&column) {
            if column < own { '╭' } else { '╮' }
        } else if elided.contains(&column) {
            ELIDED
        } else if low < column && column < high {
            '─'
        } else if columns.get(column).copied().flatten().is_some() {
            '│'
        } else {
            ' '
        };
        line.push(cell);
        line.push(if low <= column && column < high { '─' } else { ' ' });
    }

    line.truncate(line.trim_end().len());

    line
}
