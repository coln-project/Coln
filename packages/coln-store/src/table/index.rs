// SPDX-FileCopyrightText: 2026 Coln contributors
//
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Sorted secondary indexes over table columns.
//!
//! An index stores a copy of its key columns plus a row id locator, ordered
//! lexicographically by (key cells..., row id). The row id tiebreak makes
//! entries unique, so duplicate keys are representable and removal is exact.
//!
//! Indexes are derived data: they are rebuilt by replaying commits. They might
//! be persisted for performance reasons in the future.

use core::panic;
use std::ops::Range;

use coln_flir_rs::engine::{
    packed::{PackedRowId, StoreScalarValue},
    schema_store::RefEntitySchema,
};

#[cfg(test)]
use coln_flir_rs::engine::packed::StoreTuple;

use super::{Column, IdColumn, ValidationError};

pub struct IndexMeta<'a> {
    pub key_cols: &'a [usize],
}

/// Index for tables, with support for dynamic sizing and types.
/// But the dynamic types are restricted to what types each table support.
/// Use hexane.
#[derive(Debug, Clone)]
pub(super) struct TableIndex {
    key_cols: Vec<usize>,
    keys: Vec<Column>,
    values: IdColumn,
}

impl TableIndex {
    pub(super) fn key_cols(&self) -> &[usize] {
        &self.key_cols
    }

    pub(super) fn new(key_cols: &[usize], schema: &RefEntitySchema) -> Self {
        let keys = key_cols
            .iter()
            .map(|&column_idx| {
                let column = schema
                    .storage_cols()
                    .without_row_id()
                    .get(column_idx)
                    .unwrap_or_else(|| {
                        panic!("index references missing schema column {column_idx}")
                    });
                Column::new(*column.ty())
            })
            .collect();

        Self {
            key_cols: key_cols.to_vec(),
            keys,
            values: IdColumn::new(),
        }
    }

    /// Narrows to the entries whose key equals `key` (a full key), returning
    /// that range; when there is none it is empty at the insertion point.
    ///
    /// With `unique_prefix`, an entry sharing the first `unique_prefix` cells
    /// of `key` is a primary-key clash: the range is narrowed one key column
    /// at a time, so the check is read off the same pass.
    pub(super) fn locate(
        &self,
        key: &[StoreScalarValue],
        unique_prefix: Option<usize>,
    ) -> Result<Range<usize>, ValidationError> {
        if key.len() != self.key_cols.len() {
            panic!("located key length must be the same as the index length");
        }

        let mut range = 0..self.values.len();
        // An empty unique prefix means the table holds at most one row.
        if unique_prefix == Some(0) && !range.is_empty() {
            return Err(ValidationError::DuplicatePrimaryKey);
        }
        for (matched, (column, cell)) in self.keys.iter().zip(key).enumerate() {
            range = column.scope_to_value(cell, range);
            if unique_prefix == Some(matched + 1) && !range.is_empty() {
                return Err(ValidationError::DuplicatePrimaryKey);
            }
        }
        Ok(range)
    }

    /// The lowest row id in an equal-key `range` from [`Self::locate`].
    pub(super) fn first_value_in(&self, range: &Range<usize>) -> Option<PackedRowId> {
        (!range.is_empty()).then(|| self.values.at(range.start))
    }

    /// The entries for `value` within an equal-key `range`; when there is
    /// none it is empty at the position `value` belongs.
    pub(super) fn scope_to_value(&self, range: Range<usize>, value: PackedRowId) -> Range<usize> {
        if range.is_empty() {
            return range;
        }
        self.values.scope_to_value(value, range)
    }

    /// Replaces the `del` entries starting at `position` with `entries`, given
    /// as `(key, row id)` in index order, in one splice per column. Nothing is
    /// validated: the caller keeps the index sorted.
    pub(super) fn splice<'v, I>(&mut self, position: usize, del: usize, entries: I)
    where
        I: Iterator<Item = (&'v [StoreScalarValue], PackedRowId)> + Clone,
    {
        for (c, column) in self.keys.iter_mut().enumerate() {
            column.splice(position, del, entries.clone().map(|(key, _)| &key[c]));
        }
        self.values
            .splice(position, del, entries.map(|(_, value)| value));
    }

    /// Removes `n` entries starting at `position`.
    pub(super) fn remove_n(&mut self, position: usize, n: usize) {
        self.splice(position, n, std::iter::empty());
    }

    /// Every entry as `(key, row id)`, in index order.
    #[cfg(test)]
    pub(super) fn entries(&self) -> Vec<(StoreTuple, PackedRowId)> {
        (0..self.values.len())
            .map(|row| {
                let key = self
                    .keys
                    .iter()
                    .map(|column| column.get_packed(row).expect("one cell per entry"))
                    .collect();
                (key, self.values.at(row))
            })
            .collect()
    }

    /// Get does not require the key to be the same length as declared by the index
    /// if the key is shorter, we just return all the rows that matches the key
    pub(super) fn get<'s>(
        &'s self,
        key: &[StoreScalarValue],
    ) -> impl Iterator<Item = PackedRowId> + use<'s> {
        if key.len() > self.key_cols().len() {
            panic!("get must be on a key that is smaller/equal to the actual index column length");
        }

        self.scope_key(key).map(|position| self.values.at(position))
    }

    pub(super) fn contains_key(&self, key: &[StoreScalarValue]) -> bool {
        self.get(key).next().is_some()
    }

    fn scope_key(&self, key: &[StoreScalarValue]) -> Range<usize> {
        if key.len() > self.key_cols().len() {
            panic!(
                "scope_key must be on a key that is smaller/equal to the actual index column length"
            );
        }

        self.keys
            .iter()
            .zip(key)
            .fold(0..self.values.len(), |range, (column, value)| {
                column.scope_to_value(value, range)
            })
    }
}

#[cfg(test)]
mod tests {
    use coln_flir_rs::engine::packed::StoreScalarType;
    use rstest::{fixture, rstest};

    use super::*;

    /// Index over `i32` key columns, bypassing the schema so tests can pick
    /// the cell kind directly. Defaults to a single key column.
    #[fixture]
    fn i32_index(#[default(&[0])] key_cols: &[usize]) -> TableIndex {
        TableIndex {
            key_cols: key_cols.to_vec(),
            keys: key_cols
                .iter()
                .map(|_| Column::new(StoreScalarType::I32(())))
                .collect(),
            values: IdColumn::new(),
        }
    }

    fn packed(counter: u32) -> PackedRowId {
        PackedRowId {
            commit_idx: 0,
            counter,
        }
    }

    fn i32_key(cells: &[i32]) -> StoreTuple {
        cells.iter().copied().map(StoreScalarValue::I32).collect()
    }

    /// Places one entry the way `Table::add_rows` places each batch row:
    /// narrow to its key, then to its row id, and splice it in there.
    fn place(index: &mut TableIndex, key: &[i32], row_id: PackedRowId) {
        let key = i32_key(key);
        let range = index.locate(&key, None).unwrap();
        let position = index.scope_to_value(range, row_id).end;
        index.splice(position, 0, std::iter::once((&key[..], row_id)));
    }

    /// Removes one entry the way `Table::delete_rows` finds each one.
    fn take(index: &mut TableIndex, key: &[i32], row_id: PackedRowId) {
        let range = index.locate(&i32_key(key), None).unwrap();
        let found = index.scope_to_value(range, row_id);
        assert_eq!(found.len(), 1, "the entry is present");
        index.remove_n(found.start, 1);
    }

    fn get(index: &TableIndex, key: &[i32]) -> Vec<PackedRowId> {
        index.get(&i32_key(key)).collect()
    }

    /// Create an index on just one column and check look up works fine.
    #[rstest]
    fn basic_lookup(#[from(i32_index)] mut index: TableIndex) {
        let rows = [(5, packed(1)), (1, packed(2)), (9, packed(3))];
        for (key, row_id) in rows {
            place(&mut index, &[key], row_id);
        }

        for (key, row_id) in rows {
            assert_eq!(get(&index, &[key]), vec![row_id]);
        }
        assert!(!index.contains_key(&i32_key(&[3])));
    }

    /// If there are multiple keys of the same value, then `get` returns all
    /// of them in row id order, whatever order they were placed in.
    #[rstest]
    fn duplicate_keys_return_all_values(#[from(i32_index)] mut index: TableIndex) {
        place(&mut index, &[5], packed(3));
        place(&mut index, &[7], packed(4));
        place(&mut index, &[5], packed(1));
        place(&mut index, &[5], packed(2));

        assert_eq!(get(&index, &[5]), vec![packed(1), packed(2), packed(3)]);
    }

    /// Removing each duplicate-key entry by row id clears that key and leaves
    /// other keys untouched.
    #[rstest]
    fn duplicate_key_removal(#[from(i32_index)] mut index: TableIndex) {
        place(&mut index, &[5], packed(2));
        place(&mut index, &[7], packed(3));
        place(&mut index, &[5], packed(1));

        take(&mut index, &[5], packed(1));
        take(&mut index, &[5], packed(2));

        assert_eq!(get(&index, &[5]), vec![]);
        assert_eq!(get(&index, &[7]), vec![packed(3)]);
    }

    /// A missing key, or a row id missing under a present key, gives an empty
    /// range at the position the entry would take.
    #[rstest]
    fn value_range_is_empty_for_missing_entries(#[from(i32_index)] mut index: TableIndex) {
        place(&mut index, &[5], packed(2));
        place(&mut index, &[7], packed(3));
        place(&mut index, &[5], packed(1));

        let missing_key = index.locate(&i32_key(&[4]), None).unwrap();
        assert_eq!(missing_key, 0..0);
        assert_eq!(index.scope_to_value(missing_key, packed(1)), 0..0);

        let key_5 = index.locate(&i32_key(&[5]), None).unwrap();
        assert_eq!(key_5, 0..2);
        assert_eq!(index.scope_to_value(key_5, packed(9)), 2..2);
    }

    /// `locate` and `first_in` report the lowest row id stored under the
    /// identical full key, and ignore rows that only share a prefix.
    #[rstest]
    fn locate_reports_identical_key(
        #[from(i32_index)]
        #[with(&[0, 1])]
        mut index: TableIndex,
    ) {
        let identical = |index: &TableIndex, key: &[i32]| {
            let range = index.locate(&i32_key(key), None).unwrap();
            index.first_value_in(&range)
        };

        assert_eq!(identical(&index, &[1, 2]), None);
        place(&mut index, &[1, 2], packed(5));
        // Shares only the first column: not identical.
        assert_eq!(identical(&index, &[1, 3]), None);
        place(&mut index, &[1, 3], packed(6));
        assert_eq!(identical(&index, &[1, 2]), Some(packed(5)));
        // A lower row id under the key becomes the one reported.
        place(&mut index, &[1, 2], packed(1));
        assert_eq!(identical(&index, &[1, 2]), Some(packed(1)));

        assert_eq!(get(&index, &[1, 2]), vec![packed(1), packed(5)]);
        assert_eq!(get(&index, &[1, 3]), vec![packed(6)]);
    }

    /// A taken unique prefix is a clash, while a key differing within the
    /// prefix is not.
    #[rstest]
    fn locate_rejects_taken_unique_prefix(
        #[from(i32_index)]
        #[with(&[0, 1])]
        mut index: TableIndex,
    ) {
        place(&mut index, &[1, 2], packed(1));

        assert_eq!(
            index.locate(&i32_key(&[1, 7]), Some(1)),
            Err(ValidationError::DuplicatePrimaryKey)
        );
        assert_eq!(
            index.locate(&i32_key(&[1, 2]), Some(2)),
            Err(ValidationError::DuplicatePrimaryKey)
        );
        assert_eq!(index.locate(&i32_key(&[2, 2]), Some(1)), Ok(1..1));
        assert_eq!(index.locate(&i32_key(&[1, 7]), Some(2)), Ok(1..1));
    }

    /// An empty unique prefix admits a single row, and in a zero-column
    /// index every row is identical to every other.
    #[rstest]
    fn locate_empty_prefix_and_zero_columns(
        #[from(i32_index)]
        #[with(&[])]
        mut index: TableIndex,
    ) {
        assert_eq!(index.locate(&i32_key(&[]), Some(0)), Ok(0..0));
        place(&mut index, &[], packed(1));
        assert_eq!(
            index.locate(&i32_key(&[]), Some(0)),
            Err(ValidationError::DuplicatePrimaryKey)
        );

        place(&mut index, &[], packed(2));
        let range = index.locate(&i32_key(&[]), None).unwrap();
        assert_eq!(range, 0..2);
        assert_eq!(index.first_value_in(&range), Some(packed(1)));
    }

    /// Entries stay sorted by (c1, c0, row id) under adversarial placement
    /// order, with the second key column deciding ties.
    #[rstest]
    fn entries_stay_sorted_with_multi_column_keys(
        #[from(i32_index)]
        #[with(&[1, 0])]
        mut index: TableIndex,
    ) {
        let entries = [
            ([2, 0], packed(3)),
            ([1, 2], packed(4)),
            ([1, 1], packed(2)),
            ([0, 9], packed(5)),
            ([1, 1], packed(1)),
        ];
        for (key, row_id) in entries {
            place(&mut index, &key, row_id);
        }

        assert_eq!(
            index.entries(),
            vec![
                (i32_key(&[0, 9]), packed(5)),
                (i32_key(&[1, 1]), packed(1)),
                (i32_key(&[1, 1]), packed(2)),
                (i32_key(&[1, 2]), packed(4)),
                (i32_key(&[2, 0]), packed(3)),
            ]
        );
    }
}
