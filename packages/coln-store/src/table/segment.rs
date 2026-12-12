// SPDX-FileCopyrightText: 2026 Coln contributors
//
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Applying an [`OpSegment`] to a table as one batch.
//!
//! A segment is visited in two orders, each a permutation of its rows: index
//! order `(key cells, row id)` for the index, and row-id order for columnar
//! storage. Positions are computed against the table as it was before the
//! batch, rows sharing a position (or, for deletes, adjacent positions) are
//! coalesced into one splice, and the splices are applied from the last
//! position down so that no splice shifts a position still to be used.

use std::cmp::Ordering;
use std::ops::Range;

use coln_flir_rs::engine::packed::{PackedRowId, StoreTuple, WithRowId};

use crate::op::{OpSegment, order_by};
use crate::rowing::Rowing;
use crate::table::{Table, ValidationError};

/// Index order. The index covers every column in schema order (see
/// [`Table::new`]), so a row's index key is its column values.
fn index_order(a: &StoreTuple, b: &StoreTuple) -> Ordering {
    a.column_values()
        .cmp(b.column_values())
        .then_with(|| a.row_id().cmp(&b.row_id()))
}

fn row_id_order(a: &StoreTuple, b: &StoreTuple) -> Ordering {
    a.row_id().cmp(&b.row_id())
}

/// Groups non-decreasing insert positions into runs that share a position:
/// `(position, range of the batch order inserted there)`.
fn insert_runs(positions: &[usize]) -> Vec<(usize, Range<usize>)> {
    debug_assert!(positions.is_sorted(), "insert positions follow batch order");
    let mut runs = Vec::new();
    let mut start = 0;
    for group in positions.chunk_by(|a, b| a == b) {
        runs.push((group[0], start..start + group.len()));
        start += group.len();
    }
    runs
}

/// Groups increasing positions into runs of adjacent ones: `(first, count)`.
fn delete_runs(positions: &[usize]) -> Vec<(usize, usize)> {
    debug_assert!(
        positions.is_sorted_by(|a, b| a < b),
        "delete positions are distinct and follow batch order"
    );
    positions
        .chunk_by(|a, b| a + 1 == *b)
        .map(|group| (group[0], group.len()))
        .collect()
}

impl Table {
    // Apply the staged updates to the table. Rollback support will record
    // inverse operations separately before these operations are consumed.
    pub(crate) fn apply_staged_ops(&mut self, rowing: &mut Rowing) -> Result<(), ValidationError> {
        let ops = std::mem::take(&mut self.pending_updates);
        for segment in OpSegment::from_zrows(ops) {
            self.apply_segment(segment, rowing)?;
        }
        Ok(())
    }

    /// Applies one segment and records its inverse in the undo log.
    ///
    /// An addition is checked in full before anything is written, so a
    /// primary-key clash leaves the table untouched. On a cons table, each
    /// added row structurally identical to another row (stored or in the
    /// batch) is staged in `rowing` for union with the lowest such id; a later
    /// rebuild pass collapses them.
    pub(super) fn apply_segment(
        &mut self,
        segment: OpSegment<StoreTuple>,
        rowing: &mut Rowing,
    ) -> Result<(), ValidationError> {
        let undo = match segment {
            OpSegment::Add(rows) => {
                let unions = self.add_rows(&rows, self.pk)?;
                if self.cons {
                    for (anchor, row_id) in unions {
                        rowing.stage_union(self.oid, anchor, row_id);
                    }
                }
                OpSegment::Delete(rows)
            }
            OpSegment::Delete(rows) => OpSegment::Add(self.delete_rows(&rows)),
        };
        if let Some(undo_log) = &mut self.undo_log {
            undo_log.push(undo);
        }
        Ok(())
    }

    /// Reverts a segment taken from the undo log. The state being restored
    /// was valid, so there is no primary-key check and no union to stage.
    pub(super) fn apply_undo(&mut self, segment: OpSegment<StoreTuple>) {
        match segment {
            OpSegment::Add(rows) => {
                self.add_rows(&rows, None)
                    .expect("an addition without a unique prefix cannot fail");
            }
            OpSegment::Delete(rows) => {
                self.delete_rows(&rows);
            }
        }
    }

    /// Inserts `rows` into the index and columnar storage, rejecting a key
    /// whose first `unique_prefix` cells are taken by a stored row or by
    /// another row of the batch. Nothing is written unless every row passes.
    ///
    /// Returns `(anchor, row id)` for each row with a structurally identical
    /// row, where `anchor` is the lowest id among the identical stored rows,
    /// or failing that among the identical batch rows.
    ///
    /// The anchor is the one row of a group of identical rows that every
    /// other batch row of the group is unioned with: a star of `k - 1` unions
    /// connects the group as well as every pair would. A stored identical row
    /// already belongs to the group from earlier unions, so joining it joins
    /// the existing group. The anchor is not the canonical id: [`Rowing`]
    /// picks that later, as the group's lowest public id. For example:
    ///
    /// ```text
    /// stored:  r5 (1, 2)    r8 (3, 4)
    /// batch:   r2 (1, 2)    r9 (1, 2)    r4 (7, 7)    r1 (7, 7)    r6 (3, 5)
    ///
    /// key     stored   batch     anchor   unions
    /// (1, 2)  r5       r2, r9    r5       (r5, r2), (r5, r9)  stored wins over the lower r2
    /// (7, 7)  -        r1, r4    r1       (r1, r4)            lowest batch id
    /// (3, 5)  -        r6        r6       -                   nothing identical
    /// ```
    ///
    /// The unions do not depend on the order the rows arrived in: whichever
    /// pairs connect a group, `Rowing` ends with the same canonical id and the
    /// same displaced ids.
    ///
    /// Panics if a row id is already stored or repeats within `rows`.
    fn add_rows(
        &mut self,
        rows: &[StoreTuple],
        unique_prefix: Option<usize>,
    ) -> Result<Vec<(PackedRowId, PackedRowId)>, ValidationError> {
        debug_assert!(
            rows.iter()
                .all(|row| row.column_values().len() == self.cols.len()),
            "every row has one cell per column"
        );

        // Index plan. In index order, rows sharing a key, and so rows sharing
        // a unique prefix, are adjacent.
        let by_key = order_by(rows, index_order);
        if let Some(prefix) = unique_prefix
            && by_key.windows(2).any(|pair| {
                rows[pair[0]].column_values()[..prefix] == rows[pair[1]].column_values()[..prefix]
            })
        {
            return Err(ValidationError::DuplicatePrimaryKey);
        }

        let mut index_positions = Vec::with_capacity(rows.len());
        let mut unions = Vec::new();
        for group in by_key.chunk_by(|&a, &b| rows[a].column_values() == rows[b].column_values()) {
            let range = self
                .index
                .locate(rows[group[0]].column_values(), unique_prefix)?;

            // The group is in row-id order, so its first row has its lowest id.
            let anchor = self
                .index
                .first_value_in(&range)
                .unwrap_or_else(|| rows[group[0]].row_id());
            for &row in group {
                let row_id = rows[row].row_id();
                if row_id != anchor {
                    unions.push((anchor, row_id));
                }
                index_positions.push(self.index.scope_to_value(range.clone(), row_id).end);
            }
        }

        // Storage plan.
        let by_id = order_by(rows, row_id_order);
        let row_positions: Vec<usize> = by_id
            .iter()
            .map(|&row| match self.row_ids.position(rows[row].row_id()) {
                Err(position) => position,
                Ok(_) => panic!("should never insert a rowid that already exists"),
            })
            .collect();
        assert!(
            by_id
                .windows(2)
                .all(|pair| rows[pair[0]].row_id() != rows[pair[1]].row_id()),
            "should never insert a rowid that already exists"
        );

        // Writes, from the last position down.
        for (position, run) in insert_runs(&index_positions).into_iter().rev() {
            let entries = by_key[run]
                .iter()
                .map(|&row| (rows[row].column_values(), rows[row].row_id()));
            self.index.splice(position, 0, entries);
        }
        for (position, run) in insert_runs(&row_positions).into_iter().rev() {
            let run = &by_id[run];
            self.row_ids
                .splice(position, 0, run.iter().map(|&row| rows[row].row_id()));
            for (c, column) in self.cols.iter_mut().enumerate() {
                column.splice(
                    position,
                    0,
                    run.iter().map(|&row| &rows[row].column_values()[c]),
                );
            }
        }

        Ok(unions)
    }

    /// Removes the rows with the ids of `rows` from the index and columnar
    /// storage, returning them as they were stored.
    ///
    /// Only the row ids of `rows` are read: the stored cells are what the
    /// index is keyed by and what an undo restores.
    ///
    /// Panics if a row id is not stored or repeats within `rows`.
    fn delete_rows(&mut self, rows: &[StoreTuple]) -> Vec<StoreTuple> {
        // Storage plan, which also reads back the stored rows.
        let by_id = order_by(rows, row_id_order);
        let row_positions: Vec<usize> = by_id
            .iter()
            .map(|&row| {
                self.row_ids
                    .position(rows[row].row_id())
                    .expect("removal target should be present")
            })
            .collect();
        assert!(
            row_positions.windows(2).all(|pair| pair[0] != pair[1]),
            "a segment removes each row at most once"
        );
        let stored: Vec<StoreTuple> = row_positions
            .iter()
            .map(|&position| {
                self.row_by_idx(position)
                    .expect("a stored row has one cell per column")
            })
            .collect();

        // Index plan: one search per distinct key.
        let by_key = order_by(&stored, index_order);
        let mut index_positions = Vec::with_capacity(stored.len());
        for group in
            by_key.chunk_by(|&a, &b| stored[a].column_values() == stored[b].column_values())
        {
            let range = self
                .index
                .locate(stored[group[0]].column_values(), None)
                .expect("locating without a unique prefix cannot fail");
            for &row in group {
                let found = self
                    .index
                    .scope_to_value(range.clone(), stored[row].row_id());
                assert_eq!(found.len(), 1, "a stored row has one index entry");
                index_positions.push(found.start);
            }
        }

        // Writes, from the last position down.
        for (position, n) in delete_runs(&index_positions).into_iter().rev() {
            self.index.remove_n(position, n);
        }
        for (position, n) in delete_runs(&row_positions).into_iter().rev() {
            self.row_ids.remove_n(position, n);
            for column in &mut self.cols {
                column.remove_n(position, n);
            }
        }

        stored
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn insert_runs_coalesce_equal_positions() {
        assert_eq!(insert_runs(&[]), vec![]);
        assert_eq!(
            insert_runs(&[0, 0, 3, 5, 5, 5]),
            vec![(0, 0..2), (3, 2..3), (5, 3..6)]
        );
    }

    #[test]
    fn delete_runs_coalesce_adjacent_positions() {
        assert_eq!(delete_runs(&[]), vec![]);
        assert_eq!(
            delete_runs(&[0, 1, 2, 4, 6, 7]),
            vec![(0, 3), (4, 1), (6, 2)]
        );
    }
}
