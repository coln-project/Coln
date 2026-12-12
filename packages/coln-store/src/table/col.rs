// SPDX-FileCopyrightText: 2026 Coln contributors
//
// SPDX-License-Identifier: Apache-2.0 OR MIT

use std::cmp::Ordering;
use std::ops::Range;

use coln_flir_rs::engine::{
    packed::{PackedRowId, StoreScalarType, StoreScalarValue},
    public::PublicScalarValue,
};

use crate::pack::IdPacker;

/// Columnar storage for [`PackedRowId`]s, split into two parallel columns.
///
/// Commit indexes are RLE encoded: rows created by the same commit form long
/// runs of the same `u32`. Counters are delta encoded: they ascend within a
/// commit, so consecutive deltas are mostly 1.
#[derive(Debug, Clone)]
pub(super) struct IdColumn {
    commit_idxs: hexane::Column<u32>,
    counters: hexane::DeltaColumn<u32>,
}

impl IdColumn {
    pub(super) fn new() -> Self {
        IdColumn {
            commit_idxs: hexane::Column::new(),
            counters: hexane::DeltaColumn::new(),
        }
    }

    pub(super) fn get(&self, row: usize) -> Option<PackedRowId> {
        Some(PackedRowId {
            commit_idx: self.commit_idxs.get(row)?,
            counter: self.counters.get(row)?,
        })
    }

    /// Returns the id at `row`.
    ///
    /// Panics when `row` is out of bounds.
    pub(super) fn at(&self, row: usize) -> PackedRowId {
        self.get(row).unwrap()
    }

    pub(super) fn splice<I>(&mut self, index: usize, del: usize, ids: I)
    where
        I: IntoIterator<Item = PackedRowId>,
    {
        let (it_idx, it_counter): (Vec<_>, Vec<_>) = ids
            .into_iter()
            .map(|packed| (packed.commit_idx, packed.counter))
            .unzip();
        self.commit_idxs.splice(index, del, it_idx);
        self.counters.splice(index, del, it_counter);
    }

    /// Removes `n` ids starting at `index`.
    pub(super) fn remove_n(&mut self, index: usize, n: usize) {
        self.splice(index, n, std::iter::empty());
    }

    /// Sorted position of `id`: `Ok(row)` when present, `Err(row)` with the
    /// insertion point otherwise. Requires ids sorted by
    /// `(commit_idx, counter)`.
    pub(super) fn position(&self, id: PackedRowId) -> Result<usize, usize> {
        let run = self.commit_idxs.scope_to_value(id.commit_idx, ..);
        if run.is_empty() {
            return Err(run.start);
        }

        // Counters within a commit usually arrive ascending, so new ids
        // mostly land at the end of their commit run; check it first to keep
        // commit-order inserts constant time.
        let last = self.counters.get(run.end - 1).expect("run is in bounds");
        match last.cmp(&id.counter) {
            Ordering::Less => return Err(run.end),
            Ordering::Equal => return Ok(run.end - 1),
            Ordering::Greater => {}
        }

        let found = self.counters.scope_to_value(id.counter, run);
        if found.is_empty() {
            Err(found.start)
        } else {
            Ok(found.start)
        }
    }

    pub(super) fn len(&self) -> usize {
        self.counters.len()
    }

    pub(super) fn scope_to_value(&self, value: PackedRowId, range: Range<usize>) -> Range<usize> {
        let range = self.commit_idxs.scope_to_value(value.commit_idx, range);
        self.counters.scope_to_value(value.counter, range)
    }
}

/// One column of typed storage. The variant is fixed by the schema column type.
/// Each id is 8 bytes instead of a 40-byte [`PublicScalarValue`].
///
/// `I32` cells are widened to `i64` in storage and narrowed back on read.
/// Widening keeps the sort order that [`Column::scope_to_value`] relies on,
/// which a `u32` bit cast would not.
#[derive(Debug, Clone)]
pub(super) enum Column {
    Id(IdColumn),
    U64(hexane::Column<u64>),
    I64(hexane::Column<i64>),
    I32(hexane::Column<i64>), // TODO change to i32 when hexane supports it
    U32(hexane::Column<u32>),
    Str(hexane::Column<String>),
}

impl Column {
    pub(super) fn new(kind: StoreScalarType) -> Self {
        match kind {
            StoreScalarType::RowId(_) => Column::Id(IdColumn::new()),
            StoreScalarType::U64(()) => Column::U64(hexane::Column::new()),
            StoreScalarType::I64(()) => Column::I64(hexane::Column::new()),
            StoreScalarType::I32(()) => Column::I32(hexane::Column::new()),
            StoreScalarType::U32(()) => Column::U32(hexane::Column::new()),
            StoreScalarType::String(()) => Column::Str(hexane::Column::new()),
        }
    }

    /// Replaces the `del` cells starting at `row` with schema-validated
    /// `cells`, in order, in one splice.
    ///
    /// Panics on a type mismatch, which `Table::validate_insert` rules out
    /// before rows reach storage, or if `row + del` exceeds the length.
    pub(super) fn splice<'v>(
        &mut self,
        row: usize,
        del: usize,
        cells: impl IntoIterator<Item = &'v StoreScalarValue>,
    ) {
        fn mismatch(value: &StoreScalarValue) -> ! {
            panic!("cell type mismatch: column does not store {}", value.ty())
        }
        let cells = cells.into_iter();
        match self {
            Column::Id(column) => column.splice(
                row,
                del,
                cells.map(|value| match value {
                    StoreScalarValue::RowId(id) => *id,
                    other => mismatch(other),
                }),
            ),
            Column::U64(column) => column.splice(
                row,
                del,
                cells.map(|value| match value {
                    StoreScalarValue::U64(x) => *x,
                    other => mismatch(other),
                }),
            ),
            Column::I64(column) => column.splice(
                row,
                del,
                cells.map(|value| match value {
                    StoreScalarValue::I64(x) => *x,
                    other => mismatch(other),
                }),
            ),
            Column::I32(column) => column.splice(
                row,
                del,
                cells.map(|value| match value {
                    StoreScalarValue::I32(x) => i64::from(*x),
                    other => mismatch(other),
                }),
            ),
            Column::U32(column) => column.splice(
                row,
                del,
                cells.map(|value| match value {
                    StoreScalarValue::U32(x) => *x,
                    other => mismatch(other),
                }),
            ),
            Column::Str(column) => column.splice(
                row,
                del,
                cells.map(|value| match value {
                    StoreScalarValue::String(x) => x.as_str(),
                    other => mismatch(other),
                }),
            ),
        }
    }

    /// Removes `n` cells starting at `row`.
    pub(super) fn remove_n(&mut self, row: usize, n: usize) {
        self.splice(row, n, std::iter::empty());
    }

    /// Cell at `row` with its row id resolved through `packer`.
    pub(super) fn get(&self, row: usize, packer: &IdPacker) -> Option<PublicScalarValue> {
        self.get_packed(row)
            .map(|value| value.map(|id| packer.unpack_row_id(id)))
    }

    /// Cell at `row` as stored, with packed row ids.
    pub(super) fn get_packed(&self, row: usize) -> Option<StoreScalarValue> {
        match self {
            Column::Id(cells) => cells.get(row).map(StoreScalarValue::RowId),
            Column::U64(cells) => cells.get(row).map(StoreScalarValue::U64),
            Column::I64(cells) => cells.get(row).map(StoreScalarValue::I64),
            Column::I32(cells) => cells.get(row).map(|value| {
                StoreScalarValue::I32(
                    i32::try_from(value).expect("i32 column only stores widened i32 values"),
                )
            }),
            Column::U32(cells) => cells.get(row).map(StoreScalarValue::U32),
            Column::Str(cells) => cells
                .get(row)
                .map(|s| StoreScalarValue::String(s.to_owned())),
        }
    }

    pub(super) fn scope_to_value(
        &self,
        value: &StoreScalarValue,
        range: Range<usize>,
    ) -> Range<usize> {
        match (self, value) {
            (Column::Id(column), StoreScalarValue::RowId(value)) => {
                column.scope_to_value(*value, range)
            }
            (Column::U64(column), StoreScalarValue::U64(value)) => {
                column.scope_to_value(*value, range)
            }
            (Column::I64(column), StoreScalarValue::I64(value)) => {
                column.scope_to_value(*value, range)
            }
            (Column::I32(column), StoreScalarValue::I32(value)) => {
                column.scope_to_value(i64::from(*value), range)
            }
            (Column::U32(column), StoreScalarValue::U32(value)) => {
                column.scope_to_value(*value, range)
            }
            (Column::Str(column), StoreScalarValue::String(value)) => {
                column.scope_to_value(value.as_str(), range)
            }
            (_column, value) => panic!(
                "index key type mismatch: column does not store {}",
                value.ty()
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `IdColumn::position` finds stored rows and insertion points through
    /// the end-of-run fast path, the binary search, and the empty-run case.
    #[test]
    fn id_column_position_finds_rows_and_insertion_points() {
        let mut ids = IdColumn::new();
        // Commit 0 with even counters 0, 2, ..., 126, then commit 1 with one row.
        let commit_0 = (0..64).map(|row| PackedRowId {
            commit_idx: 0,
            counter: row * 2,
        });
        let commit_1 = PackedRowId {
            commit_idx: 1,
            counter: 5,
        };
        ids.splice(0, 0, commit_0.chain([commit_1]));

        for row in 0..64 {
            let id = PackedRowId {
                commit_idx: 0,
                counter: row as u32 * 2,
            };
            assert_eq!(ids.position(id), Ok(row), "counter {}", row * 2);
        }

        let absent = |commit_idx, counter| PackedRowId {
            commit_idx,
            counter,
        };
        // Odd counters fall between stored rows.
        assert_eq!(ids.position(absent(0, 7)), Err(4));
        // Before the first row of the run.
        assert_eq!(ids.position(absent(1, 0)), Err(64));
        // Past the end of the run (fast path).
        assert_eq!(ids.position(absent(0, 999)), Err(64));
        // Commit without any rows sorts after everything.
        assert_eq!(ids.position(absent(2, 0)), Err(65));
    }
}
