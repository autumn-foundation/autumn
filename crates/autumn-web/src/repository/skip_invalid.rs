//! The batches of the generated `save_many_skip_invalid`.

use std::ops::Range;

use diesel::result::{DatabaseErrorKind, Error as DieselError};

use crate::db::{database_sqlstate, is_row_sqlstate};
use crate::{AutumnError, AutumnResult};

/// The sizes a rejected chunk is split into, largest first. A piece of the
/// last size that is rejected again goes in row by row.
///
/// A failed batch first writes the rows before the bad one, and those are lost
/// work. Small pieces keep that part low: halves would write about twice as
/// many lost rows for a file with 1% bad rows.
///
/// `SQLite` has none. Its batch is a loop of one-row statements, so a split
/// sends more statements than a row-by-row pass.
const SPLIT_SIZES: &[usize] = if cfg!(feature = "sqlite") {
    &[]
} else {
    &[20, 5]
};

/// After this many failed batches, a failed piece of the chunk goes in row by
/// row. This bounds the extra statements for a chunk with many bad rows.
const MAX_FAILED_BATCHES: usize = 40;

/// The next rows that `save_many_skip_invalid` writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkipInvalidStep {
    /// Write these rows in one statement and one transaction.
    Batch(Range<usize>),
    /// Write each of these rows in its own transaction.
    Rows(Range<usize>),
}

/// Which rows `save_many_skip_invalid` writes together.
///
/// Each chunk goes in as one batch. When the database rejects it, the plan
/// splits it to find the bad rows, so the good rows still go in together. The
/// steps keep the order of the input and cover each row once, apart from the
/// batches that failed and so wrote nothing.
///
/// Framework plumbing for `#[repository]`.
#[doc(hidden)]
#[derive(Debug)]
pub struct SkipInvalidPlan {
    rows: usize,
    chunk_size: usize,
    /// The first row that is not in a chunk yet.
    next_chunk: usize,
    /// The pieces of the current chunk that are left, last one first.
    pieces: Vec<Range<usize>>,
    /// The batch that [`Self::next_step`] gave last.
    batch: Range<usize>,
    /// Whether [`Self::batch`] is a whole chunk.
    whole_chunk: bool,
    failed_batches: usize,
    /// The rows of the last failed batch, if they go in one by one.
    one_by_one: Option<Range<usize>>,
}

impl SkipInvalidPlan {
    /// A plan for `rows` rows, at most `chunk_size` in one statement.
    #[must_use]
    pub const fn new(rows: usize, chunk_size: usize) -> Self {
        Self {
            rows,
            chunk_size: if chunk_size == 0 { 1 } else { chunk_size },
            next_chunk: 0,
            pieces: Vec::new(),
            batch: 0..0,
            whole_chunk: false,
            failed_batches: 0,
            one_by_one: None,
        }
    }

    /// The rows to write next. `None` when all are done.
    pub fn next_step(&mut self) -> Option<SkipInvalidStep> {
        if let Some(rows) = self.one_by_one.take() {
            return Some(SkipInvalidStep::Rows(rows));
        }
        self.whole_chunk = self.pieces.is_empty();
        self.batch = if let Some(piece) = self.pieces.pop() {
            piece
        } else if self.next_chunk < self.rows {
            let start = self.next_chunk;
            self.next_chunk = self.rows.min(start.saturating_add(self.chunk_size));
            self.failed_batches = 0;
            start..self.next_chunk
        } else {
            return None;
        };
        Some(SkipInvalidStep::Batch(self.batch.clone()))
    }

    /// Record that the last batch failed with `error`, and wrote nothing.
    ///
    /// # Errors
    ///
    /// Returns `error` when a whole chunk failed for a reason that is no row's
    /// own, such as a timeout.
    pub fn batch_failed(&mut self, error: AutumnError) -> AutumnResult<()> {
        let row_error = is_row_error(&error);
        if self.whole_chunk && !row_error {
            return Err(error);
        }
        self.failed_batches += 1;
        let rows = self.batch.clone();
        let size = SPLIT_SIZES.iter().find(|size| **size < rows.len());
        match size {
            // Any other error of a piece goes to the row-by-row pass, which
            // reports it with its rows.
            Some(&size) if row_error && self.failed_batches <= MAX_FAILED_BATCHES => {
                let pieces = rows
                    .clone()
                    .step_by(size)
                    .map(|start| start..rows.end.min(start + size));
                self.pieces.extend(pieces.rev());
            }
            _ => self.one_by_one = Some(rows),
        }
        Ok(())
    }
}

/// Whether a row's own values caused `error`: a constraint violation, or a
/// value that Postgres cannot store, such as one too long for its column.
/// A timeout or a lost connection is not a row's own.
fn is_row_error(error: &AutumnError) -> bool {
    // `SQLite` has no SQLSTATE, so its constraint violations are known by kind.
    let constraint = matches!(
        error.downcast_ref::<DieselError>(),
        Some(DieselError::DatabaseError(
            DatabaseErrorKind::UniqueViolation
                | DatabaseErrorKind::ForeignKeyViolation
                | DatabaseErrorKind::NotNullViolation
                | DatabaseErrorKind::CheckViolation
                | DatabaseErrorKind::ExclusionViolation,
            _,
        ))
    );
    constraint || database_sqlstate(error).is_some_and(is_row_sqlstate)
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn database(kind: DatabaseErrorKind) -> AutumnError {
        AutumnError::from(DieselError::DatabaseError(
            kind,
            Box::new("rejected".to_owned()),
        ))
    }

    /// The result of a run against a table that rejects the `bad` rows.
    #[derive(Debug, Default)]
    struct Run {
        saved: Vec<usize>,
        failed: Vec<usize>,
        transactions: usize,
    }

    fn run(rows: usize, chunk_size: usize, bad: impl Fn(usize) -> bool) -> Run {
        let mut plan = SkipInvalidPlan::new(rows, chunk_size);
        let mut run = Run::default();
        while let Some(step) = plan.next_step() {
            match step {
                SkipInvalidStep::Batch(range) => {
                    assert!(!range.is_empty() && range.len() <= chunk_size.max(1));
                    run.transactions += 1;
                    if range.clone().any(&bad) {
                        plan.batch_failed(database(DatabaseErrorKind::UniqueViolation))
                            .expect("a constraint is a row's own error");
                    } else {
                        run.saved.extend(range);
                    }
                }
                SkipInvalidStep::Rows(range) => {
                    run.transactions += range.len();
                    for row in range {
                        if bad(row) {
                            run.failed.push(row);
                        } else {
                            run.saved.push(row);
                        }
                    }
                }
            }
        }
        run
    }

    proptest! {
        /// Each row is saved or reported once, in input order.
        #[test]
        fn every_row_is_settled_once_in_order(
            rows in 0_usize..2_500,
            chunk_size in 0_usize..1_200,
            seed in proptest::collection::vec(any::<bool>(), 1..40),
            every in 1_usize..60,
        ) {
            let bad = |row: usize| row.is_multiple_of(every) && seed[row % seed.len()];
            let run = run(rows, chunk_size, bad);
            let good: Vec<usize> = (0..rows).filter(|row| !bad(*row)).collect();
            let rejected: Vec<usize> = (0..rows).filter(|row| bad(*row)).collect();
            prop_assert_eq!(run.saved, good);
            prop_assert_eq!(run.failed, rejected);
        }
    }

    #[test]
    fn a_clean_input_takes_one_transaction_for_each_chunk() {
        assert_eq!(run(2_500, 1_000, |_| false).transactions, 3);
        assert_eq!(run(0, 1_000, |_| true).transactions, 0);
    }

    #[cfg(not(feature = "sqlite"))]
    #[test]
    fn one_bad_row_does_not_send_its_chunk_row_by_row() {
        for bad in [0, 499, 999] {
            // The chunk, its pieces of 20, 4 of 5, and 5 rows.
            assert_eq!(run(1_000, 1_000, |row| row == bad).transactions, 60);
        }
    }

    #[cfg(not(feature = "sqlite"))]
    #[test]
    fn a_chunk_of_bad_rows_costs_a_bounded_number_of_extra_transactions() {
        // One transaction for each row, and at most a tenth more.
        assert!(run(1_000, 1_000, |_| true).transactions <= 1_100);
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn sqlite_sends_a_rejected_chunk_row_by_row() {
        assert_eq!(run(1_000, 1_000, |row| row == 5).transactions, 1_001);
    }

    #[test]
    fn a_chunk_that_no_row_broke_ends_the_call() {
        let mut plan = SkipInvalidPlan::new(1_500, 1_000);
        plan.next_step();
        let error = plan
            .batch_failed(AutumnError::from(DieselError::BrokenTransactionManager))
            .expect_err("not a row's own error");
        assert!(error.downcast_ref::<DieselError>().is_some());
        // The second chunk ends the call too, after a good first one.
        let mut plan = SkipInvalidPlan::new(1_500, 1_000);
        plan.next_step();
        assert_eq!(plan.next_step(), Some(SkipInvalidStep::Batch(1_000..1_500)));
        assert!(
            plan.batch_failed(database(DatabaseErrorKind::Unknown))
                .is_err()
        );
    }

    #[cfg(not(feature = "sqlite"))]
    #[test]
    fn another_error_in_a_piece_is_reported_row_by_row() {
        let mut plan = SkipInvalidPlan::new(100, 1_000);
        plan.next_step();
        plan.batch_failed(database(DatabaseErrorKind::CheckViolation))
            .expect("a constraint");
        assert_eq!(plan.next_step(), Some(SkipInvalidStep::Batch(0..20)));
        plan.batch_failed(database(DatabaseErrorKind::Unknown))
            .expect("a piece reports its rows");
        assert_eq!(plan.next_step(), Some(SkipInvalidStep::Rows(0..20)));
        assert_eq!(plan.next_step(), Some(SkipInvalidStep::Batch(20..40)));
    }
}
