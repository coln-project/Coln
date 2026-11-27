// SPDX-FileCopyrightText: 2026 Coln contributors
//
// SPDX-License-Identifier: Apache-2.0 OR MIT

mod col;
pub mod handle;
pub(crate) mod index;
pub mod sorted;
mod undo;

use coln_flir_rs::engine::delta::ZRow;
use coln_flir_rs::engine::packed::{
    PackedRowId, StoreScalarType, StoreScalarValue, StoreTuple, WithRowId,
};
use coln_flir_rs::ir::{EntityVariant, Materialization};
use coln_flir_rs::public::{PublicScalarType, PublicScalarValue};
pub use handle::TableHandle;

use std::collections::{HashMap, HashSet};
use std::fmt::Write;

use crate::ir;
use crate::ir::Schema;
use crate::pack::IdPacker;
use crate::rollback::Rollback;
use crate::rowing::Rowing;
use crate::table::col::{Column, IdColumn};
use crate::table::index::{IndexMeta, TableIndex};
use crate::table::undo::UndoOp;

pub type TableOid = usize;

/// Identity and schema for a registered table.
#[derive(Debug, Clone)]
pub struct TableMeta {
    pub path: ir::Path,
    pub oid: TableOid,
    pub schema: Schema,
}

impl TableMeta {
    pub(crate) fn new<P: Into<ir::Path>>(path: P, oid: TableOid, schema: Schema) -> Self {
        Self {
            path: path.into(),
            oid,
            schema,
        }
    }

    /// Checks that a row has the right number of values for this table. This is
    /// a preliminary check that is done as soon as an operation is added. More
    /// complex check is in validate_insert and deferred at commit time
    pub(crate) fn validate_column_count(&self, got: usize) -> Result<(), ValidationError> {
        let expected = self.schema.columns.len();
        if got != expected {
            return Err(ValidationError::ColumnCount { expected, got });
        }
        Ok(())
    }

    pub(crate) fn oid(&self) -> TableOid {
        self.oid
    }
}

/// Number of leading columns that must be unique, derived from the schema's primary key.
fn unique_prefix_len(schema: &Schema) -> Option<usize> {
    match &schema.primary_key {
        None => None,
        Some(pk) if pk.is_empty() => Some(0),
        Some(pk) => Some(pk.len()),
    }
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum ValidationError {
    #[error("column count mismatch: expected {expected}, got {got}")]
    ColumnCount { expected: usize, got: usize },
    #[error("type mismatch at column {column}: expected {expected}, got {got}")]
    TypeMismatch {
        column: usize,
        expected: StoreScalarType,
        got: PublicScalarType,
    },
    #[error("duplicate primary key")]
    DuplicatePrimaryKey,
    /// No table registered for this path (e.g. batch apply).
    #[error("unknown table: {path:?}")]
    UnknownTable { path: ir::Path },
    /// No table registered for this store-local oid.
    #[error("unknown table oid: {oid}")]
    UnknownTableOid { oid: TableOid },
    #[error("table mismatch: expected: {expected:?}, actual: {actual:?}")]
    TableMismatch {
        expected: ir::Path,
        actual: ir::Path,
    },
    #[error("invalid row handle: {reason}")]
    InvalidTxnLiveRowId { reason: String },
    #[error("invalid index key for index: expected <= {expected} values, got {got}")]
    InvalidIndexKey { expected: usize, got: usize },
    #[error("lookup column {column} is outside the table's {column_count} columns")]
    InvalidLookupColumn { column: usize, column_count: usize },
    #[error("passed in row id is not valid {packed_id}")]
    InvalidRowId { packed_id: PackedRowId },
}

/// Columnar store: `cols[i]` is all values for schema column `i` (same length per column).
///
/// Row ids are dictionary encoded: each distinct commit hash is stored once
/// in the store-wide [`IdPacker`] and rows refer to it by a `u32` index
/// (see [`PackedRowId`]). The dictionary is append-only, so packed ids stay
/// valid for the lifetime of the store. The [`Store`](crate::store::Store)
/// owns the dictionary and packs mutations before staging them in a table;
/// [`TableRef`] bundles the table and dictionary for decoded reads.
#[derive(Debug)]
pub struct Table {
    // metadata
    oid: TableOid,
    path: ir::Path,
    schema: Schema,

    // actual data
    row_ids: IdColumn,
    cols: Vec<Column>,

    // the first n
    pk: Option<usize>,
    // A single index on all columns
    index: TableIndex,

    // buffering rollback
    pending_updates: Vec<ZRow<StoreTuple>>,
    undo_log: Option<Vec<UndoOp>>,

    // A constructor table
    cons: bool,
    // Map each rowid to the rows that refer to them.
    rebuild_index: HashMap<PackedRowId, Vec<PackedRowId>>,
}

impl Table {
    // Basic accessors

    pub(crate) fn new<P: Into<ir::Path>>(path: P, oid: TableOid, schema: Schema) -> Self {
        let cols = schema
            .columns
            .iter()
            .map(|column| Column::new(StoreScalarType::from(&column.col_type)))
            .collect();

        let pk = unique_prefix_len(&schema);

        let except_rowid: Vec<usize> = (0..schema.columns.len()).collect();
        let index = TableIndex::new(&except_rowid, &schema);
        let cons = matches!(
            schema.entity_variant,
            EntityVariant::View {
                materialization: Materialization::Memoized
            }
        );

        Self {
            oid,
            path: path.into(),
            schema,
            cons,
            row_ids: IdColumn::new(),
            cols,
            index,
            pk,
            pending_updates: Vec::new(),
            undo_log: None,
            rebuild_index: HashMap::new(),
        }
    }

    pub(crate) fn schema(&self) -> &Schema {
        &self.schema
    }

    pub(crate) fn path(&self) -> &ir::Path {
        &self.path
    }

    pub(crate) fn oid(&self) -> TableOid {
        self.oid
    }

    pub(crate) fn cons(&self) -> bool {
        self.cons
    }

    pub(crate) fn meta(&self) -> TableMeta {
        TableMeta::new(self.path.clone(), self.oid, self.schema.clone())
    }

    pub(crate) fn row_count(&self) -> usize {
        // We need to return row_ids here, because cols might be empty for tables with only ids but nothing else
        self.row_ids.len()
    }

    pub(crate) fn index_meta(&self) -> IndexMeta<'_> {
        IndexMeta {
            key_cols: self.index.key_cols(),
        }
    }

    // Returns the first n columns that are required to be unique in this table
    pub(crate) fn unique_columns(&self) -> Option<usize> {
        self.pk
    }
}

impl Table {
    // Accessing a row or a cell

    /// O(N * log S) as first find out the index from the row_id, and then do a
    /// lookup on each column
    pub(crate) fn row_by_id(&self, row_id: PackedRowId) -> Option<StoreTuple> {
        let row_idx = self.row_ids.position(row_id).ok()?;
        (0..self.schema.columns.len())
            .map(|col_idx| {
                self.cols
                    .get(col_idx)
                    .and_then(|col| col.get_packed(row_idx))
            })
            .collect()
    }

    pub(crate) fn row_by_idx(&self, row_idx: usize) -> Option<StoreTuple> {
        let row_id = self.row_id_by_idx(row_idx)?;
        let values = (0..self.schema.columns.len())
            .map(|col_idx| self.cell_by_idx(row_idx, col_idx))
            .collect::<Option<StoreTuple>>()?;
        Some(StoreTuple::from_id_values(row_id, values))
    }

    /// Row id at a given physical row index.
    pub(crate) fn row_id_by_idx(&self, row_idx: usize) -> Option<PackedRowId> {
        self.row_ids.get(row_idx)
    }

    /// Cell at `(row_idx, col_idx)` in columnar storage.
    /// O(1) to locate the column, roughly O(log S) to find by index in a slab.
    pub(crate) fn cell_by_idx(&self, row_idx: usize, col_idx: usize) -> Option<StoreScalarValue> {
        self.cols
            .get(col_idx)
            .and_then(|col| col.get_packed(row_idx))
    }

    /// Find the index of the row given a `row_id`. Internal API only.
    fn packed_rowid_idx(&self, row_id: PackedRowId) -> Option<usize> {
        self.row_ids.position(row_id).ok()
    }

    pub(crate) fn scan(&self) -> impl Iterator<Item = StoreTuple> {
        (0..self.row_count()).filter_map(move |row_idx| self.row_by_idx(row_idx))
    }

    pub(crate) fn index_seek<'s>(
        &'s self,
        key: &[StoreScalarValue],
    ) -> Result<impl Iterator<Item = PackedRowId> + use<'s>, ValidationError> {
        if key.len() > self.index.key_cols().len() {
            return Err(ValidationError::InvalidIndexKey {
                expected: self.index.key_cols().len(),
                got: key.len(),
            });
        }
        Ok(self.index.get(key))
    }
}

impl Table {
    // Basic validation against schema

    /// Checks schema and primary-key constraints against rows already stored.
    pub(crate) fn validate_insert(
        &self,
        values: &[PublicScalarValue],
        dict: &IdPacker,
    ) -> Result<(), ValidationError> {
        // duplicated as txn::add(), but this is cheap enough we can afford to
        // do it here just in case.
        self.meta().validate_column_count(values.len())?;

        for (i, (col_entry, value)) in self.schema.columns.iter().zip(values.iter()).enumerate() {
            let expected = StoreScalarType::from(&col_entry.col_type);
            let got = value.ty();
            if !expected.sloppy_eq(&got) {
                return Err(ValidationError::TypeMismatch {
                    column: i,
                    expected,
                    got,
                });
            }
        }

        if let Some(cols) = &self.pk {
            let Some(key) = (0..*cols)
                .map(|ci| dict.try_pack_value(&values[ci]))
                .collect::<Option<StoreTuple>>()
            else {
                // If we cannot pack, then the primary key should be absent, so no need to check
                return Ok(());
            };
            if self.index.contains_key(&key) {
                return Err(ValidationError::DuplicatePrimaryKey);
            }
        };
        Ok(())
    }

    /// Values at primary-key columns for this row.
    /// A primary key definition would occur in tables that do not end up in Query
    /// An empty primary key means the table would have at most one row.
    pub(crate) fn primary_key_values(
        &self,
        values: &[PublicScalarValue],
    ) -> Option<Vec<PublicScalarValue>> {
        self.schema.primary_key.as_ref().and_then(|pk| {
            if pk.is_empty() {
                Some(Vec::new())
            } else {
                pk.iter()
                    .map(|i| Some(values[*i as usize].clone()))
                    .collect()
            }
        })
    }
}

#[must_use]
pub(crate) struct TableSnapshot;

impl Rollback for Table {
    type Snapshot = TableSnapshot;

    // Take a snapshot of the table, which should then start recording all of the
    // operations that are recorded in the table.
    // Returns a handle to the user so they can roll back the changes applied
    fn snapshot(&mut self) -> Self::Snapshot {
        assert!(
            self.undo_log.is_none(),
            "nested table snapshots are not supported"
        );
        assert!(
            self.pending_updates.is_empty(),
            "cannot snapshot a table with staged updates"
        );

        self.undo_log = Some(Vec::new());
        TableSnapshot
    }

    fn commit(&mut self, _snapshot: Self::Snapshot) {
        assert!(
            self.pending_updates.is_empty(),
            "cannot commit a snapshot with staged updates"
        );
        self.undo_log.take().expect("table has no active snapshot");
    }

    fn rollback_to(&mut self, _snapshot: Self::Snapshot) {
        self.pending_updates.clear();

        let undo_ops = self.undo_log.take().expect("table has no active snapshot");
        for undo_op in undo_ops.into_iter().rev() {
            self.apply_undo(undo_op);
        }
    }
}

impl Table {
    pub(crate) fn stage_updates(&mut self, ops: Vec<ZRow<StoreTuple>>) {
        self.pending_updates.extend(ops);
    }

    /// Stage an already packed operation without changing the materialised table.
    pub(crate) fn stage_update(&mut self, op: ZRow<StoreTuple>) {
        self.pending_updates.push(op);
    }

    // Apply the staged updates to the table. Rollback support will record
    // inverse operations separately before these operations are consumed.
    pub(crate) fn apply_staged_ops(&mut self, rowing: &mut Rowing) -> Result<(), ValidationError> {
        let ops = std::mem::take(&mut self.pending_updates);
        self.apply_ops(ops, rowing)
    }

    /// Applies ops in order. Each run of consecutive additions is applied as
    /// one batch ([`Self::apply_adds`]); removals are applied one by one.
    fn apply_ops(
        &mut self,
        ops: impl IntoIterator<Item = ZRow<StoreTuple>>,
        rowing: &mut Rowing,
    ) -> Result<(), ValidationError> {
        let mut adds = Vec::new();
        for op in ops {
            if op.zweight() == 1 {
                adds.push(op.into_tuple());
                continue;
            }
            self.apply_adds(std::mem::take(&mut adds), rowing)?;
            let undo_op = self.apply_op(op, rowing)?;
            if let Some(undo_log) = &mut self.undo_log {
                undo_log.push(undo_op);
            }
        }
        self.apply_adds(adds, rowing)
    }

    /// Inserts a batch of rows, with the same result as inserting them one by
    /// one in order through [`Self::insert_row`]: the same primary key errors,
    /// the same structural unions, and the same stored rows.
    ///
    /// Everything is checked before anything is written, so an error leaves
    /// the table untouched. Then the batch is sorted by index key: each run of
    /// equal keys needs at most one index search, which yields both an equal
    /// stored row (for the structural union) and the insert position. Keys
    /// that sort after the last index entry need no search and are appended
    /// in one splice per column, as are rows whose ids follow the last stored
    /// row id.
    fn apply_adds(
        &mut self,
        rows: Vec<StoreTuple>,
        rowing: &mut Rowing,
    ) -> Result<(), ValidationError> {
        if rows.is_empty() {
            return Ok(());
        }
        let rows: Vec<(PackedRowId, Vec<StoreScalarValue>)> = rows
            .into_iter()
            .map(|tuple| {
                let row_id = tuple.row_id();
                (row_id, tuple.into_column_values().collect())
            })
            .collect();

        // Primary key: against stored rows and earlier rows of the batch.
        if let Some(unique_cols) = self.pk {
            let mut seen = HashSet::new();
            for (_, values) in &rows {
                let prefix = &values[..unique_cols];
                if self.index.contains_key(prefix) || !seen.insert(prefix.to_vec()) {
                    return Err(ValidationError::DuplicatePrimaryKey);
                }
            }
        }

        // Batch rows in index order: (key cells, row id).
        let mut order: Vec<usize> = (0..rows.len()).collect();
        order.sort_by(|&a, &b| {
            let (id_a, key_a) = &rows[a];
            let (id_b, key_b) = &rows[b];
            key_a.cmp(key_b).then(id_a.cmp(id_b))
        });

        let last_entry = self.index.last();
        // Only a key strictly after the last key can have no equal stored row.
        let key_after_last = |key: &[StoreScalarValue]| match &last_entry {
            None => true,
            Some((last_key, _)) => key > last_key.as_slice(),
        };
        let after_last = |key: &[StoreScalarValue], id: PackedRowId| match &last_entry {
            None => true,
            Some((last_key, last_id)) => (key, id) > (last_key.as_slice(), *last_id),
        };

        let mut unions: Vec<(usize, PackedRowId)> = Vec::new(); // (row index, old id)
        let mut placed: Vec<(usize, usize)> = Vec::new(); // (row index, index position)
        let mut appended: Vec<usize> = Vec::new();
        let mut group_start = 0;
        while group_start < order.len() {
            let key = &rows[order[group_start]].1;
            let mut group_end = group_start + 1;
            while group_end < order.len() && rows[order[group_end]].1 == *key {
                group_end += 1;
            }
            let group = &order[group_start..group_end];

            // A key after the last stored key has no equal stored row and
            // belongs after every entry, so it needs no search.
            let key_range = (!key_after_last(key)).then(|| self.index.key_range(key));
            let stored = key_range
                .as_ref()
                .and_then(|range| self.index.first_in(range));
            for &row in group {
                let (row_id, values) = &rows[row];
                match &key_range {
                    Some(range) if !after_last(values, *row_id) => {
                        placed.push((row, self.index.position_in(range.clone(), *row_id)));
                    }
                    _ => appended.push(row),
                }
            }

            // Each row is unioned with the smallest equal id stored or added
            // before it, as the row-by-row path's index lookup would find.
            if self.cons {
                let mut by_arrival = group.to_vec();
                by_arrival.sort_unstable();
                let mut smallest = stored;
                for row in by_arrival {
                    let row_id = rows[row].0;
                    if let Some(old) = smallest {
                        unions.push((row, old));
                    }
                    smallest = Some(smallest.map_or(row_id, |old| old.min(row_id)));
                }
            }
            group_start = group_end;
        }

        // Row ids: new, and those after the last stored id can be appended.
        let last_row_id = self.row_ids.last();
        let mut by_id: Vec<usize> = (0..rows.len()).collect();
        by_id.sort_by_key(|&row| rows[row].0);
        for pair in by_id.windows(2) {
            assert_ne!(
                rows[pair[0]].0, rows[pair[1]].0,
                "should never insert a rowid that already exists"
            );
        }
        let split =
            by_id.partition_point(|&row| last_row_id.is_some_and(|last| rows[row].0 <= last));
        for &row in &by_id[..split] {
            if self.row_ids.position(rows[row].0).is_ok() {
                panic!("should never insert a rowid that already exists");
            }
        }

        // Writes. Index: append, then insert the rest at positions computed
        // against the index before this batch, from the last position down so
        // no insertion shifts a position still to be used.
        unions.sort_unstable_by_key(|&(row, _)| row);
        for (row, old) in unions {
            rowing.stage_union(self.oid, old, rows[row].0);
        }
        self.index.append(
            appended
                .iter()
                .map(|&row| (rows[row].1.clone(), rows[row].0))
                .collect(),
        );
        for &(row, position) in placed.iter().rev() {
            self.index
                .insert_at(position, rows[row].1.clone(), rows[row].0);
        }

        // Row storage, ordered by row id.
        let (inner, tail) = by_id.split_at(split);
        for &row in inner {
            let (row_id, values) = &rows[row];
            let pos = match self.row_ids.position(*row_id) {
                Ok(pos) | Err(pos) => pos,
            };
            self.row_ids.insert(pos, *row_id);
            for (column, value) in self.cols.iter_mut().zip(values) {
                column.insert(pos, value.clone());
            }
        }
        let tail_ids: Vec<PackedRowId> = tail.iter().map(|&row| rows[row].0).collect();
        self.row_ids.extend(&tail_ids);
        for (i, column) in self.cols.iter_mut().enumerate() {
            column.extend(tail.iter().map(|&row| rows[row].1[i].clone()));
        }

        if let Some(undo_log) = &mut self.undo_log {
            undo_log.extend(
                rows.iter()
                    .map(|(row_id, _)| UndoOp::UndoAdd { row_id: *row_id }),
            );
        }
        Ok(())
    }

    fn apply_op(
        &mut self,
        op: ZRow<StoreTuple>,
        rowing: &mut Rowing,
    ) -> Result<UndoOp, ValidationError> {
        match op.zweight() {
            1 => {
                let values = op.into_tuple();
                let row_id = values.row_id();
                self.insert_row(values.into_column_values(), row_id, rowing)?;
                Ok(UndoOp::UndoAdd { row_id })
            }
            -1 => {
                let values = op.into_tuple();
                let row_id = values.row_id();
                let values = self.remove_packed(row_id);
                Ok(UndoOp::UndoDelete { row_id, values })
            }
            _ => panic!("got zweight other than 1 or -1"),
        }
    }

    fn apply_undo(&mut self, undo_op: UndoOp) {
        match undo_op {
            UndoOp::UndoAdd { row_id } => {
                self.remove_packed(row_id);
            }
            // inserting when undo cannot fail, and does not need rowing, primary key check, etc.
            UndoOp::UndoDelete { row_id, values } => self.insert_packed(values, row_id),
        }
    }
}

impl Table {
    // Rebuilding

    #[expect(dead_code)]
    // Rebuild using rebuild_index
    fn rebuild_incremental(&mut self, rowing: &Rowing, id_packer: &IdPacker) {
        for old in rowing.displaced() {
            // A row whose own id was displaced is rebuilt here, including any
            // stale ids in its cells. Referring-row handling below skips it.
            if let Some(old_cells) = self.row_by_id(old) {
                let new_rid = rowing.canonical_id(&old, id_packer);
                let new_cells = Self::canonicalise_cells(&old_cells, rowing, id_packer);

                // Displacement onto an id that the table already has. Do not stage
                // an addition in this case.
                let collapses = self.row_ids.position(new_rid).is_ok();
                debug_assert!(
                    !collapses
                        || self.row_by_id(new_rid).is_some_and(|stored| {
                            Self::canonicalise_cells(&stored, rowing, id_packer) == new_cells
                        }),
                    "collapsing {old:?} onto {new_rid:?} would discard differing cells"
                );

                self.stage_update(ZRow::new_unchecked(
                    -1,
                    StoreTuple::from_id_values(old, old_cells),
                ));
                if !collapses {
                    self.stage_update(ZRow::new_unchecked(
                        1,
                        StoreTuple::from_id_values(new_rid, new_cells),
                    ));
                }
            }

            // Clone the small referring-row list so staging can mutably borrow
            // the table. Rows with stale identities are owned by the branch
            // above and must not be staged a second time here.
            let referring = self.rebuild_index.get(&old).cloned().unwrap_or_default();
            for row_id in referring {
                if rowing.canonical_id(&row_id, id_packer) != row_id {
                    continue;
                }
                let old_cells = self
                    .row_by_id(row_id)
                    .expect("a referring row is present in the table");
                let new_cells = Self::canonicalise_cells(&old_cells, rowing, id_packer);
                if new_cells == old_cells {
                    continue;
                }

                self.stage_update(ZRow::new_unchecked(
                    -1,
                    StoreTuple::from_id_values(old, old_cells),
                ));
                self.stage_update(ZRow::new_unchecked(
                    1,
                    StoreTuple::from_id_values(row_id, new_cells),
                ));
            }
        }
    }

    fn rebuild_full(&mut self, rowing: &Rowing, id_packer: &IdPacker) {
        let stale: HashSet<PackedRowId> = rowing.displaced().collect();

        for row_idx in 0..self.row_count() {
            let old_row_id = self.row_ids.at(row_idx);
            let row_stale = stale.contains(&old_row_id);
            let cells_stale = self.cols.iter().any(|column| match column {
                Column::Id(ids) => stale.contains(&ids.at(row_idx)),
                Column::U64(_)
                | Column::I64(_)
                | Column::I32(_)
                | Column::U32(_)
                | Column::Str(_) => false,
            });
            if !row_stale && !cells_stale {
                continue;
            }

            let new_row_id = rowing.canonical_id(&old_row_id, id_packer);
            let old_cells: StoreTuple = self
                .cols
                .iter()
                .map(|column| {
                    column
                        .get_packed(row_idx)
                        .expect("all table columns have the same row count")
                })
                .collect();
            let new_cells = Self::canonicalise_cells(&old_cells, rowing, id_packer);
            let collapses = row_stale && self.row_ids.position(new_row_id).is_ok();

            debug_assert!(
                !collapses
                    || self.row_by_id(new_row_id).is_some_and(|stored| {
                        Self::canonicalise_cells(&stored, rowing, id_packer) == new_cells
                    }),
                "collapsing {old_row_id:?} onto {new_row_id:?} would discard differing cells"
            );

            self.stage_update(ZRow::new_unchecked(
                -1,
                StoreTuple::from_id_values(old_row_id, old_cells),
            ));
            if !collapses {
                self.stage_update(ZRow::new_unchecked(
                    1,
                    StoreTuple::from_id_values(new_row_id, new_cells),
                ));
            }
        }
    }

    pub(crate) fn rebuild(&mut self, rowing: &Rowing, id_packer: &IdPacker) {
        self.rebuild_full(rowing, id_packer)
    }

    /// Rewrite every id cell to its canonical id, leaving other cells alone.
    fn canonicalise_cells(
        values: &StoreTuple,
        rowing: &Rowing,
        id_packer: &IdPacker,
    ) -> StoreTuple {
        values
            .iter()
            .map(|cell| match cell {
                StoreScalarValue::RowId(id) => {
                    StoreScalarValue::RowId(rowing.canonical_id(id, id_packer))
                }
                other => other.clone(),
            })
            .collect()
    }
}

impl Table {
    // Actually modifying the table content

    /// Insert a row into columnar storage at its sorted position.
    ///
    /// Only does primary key check, but no other validation.
    pub(super) fn insert_row(
        &mut self,
        values: impl IntoIterator<
            Item = StoreScalarValue,
            IntoIter = std::vec::IntoIter<StoreScalarValue>,
        >,
        row_id: PackedRowId,
        rowing: &mut Rowing,
    ) -> Result<(), ValidationError> {
        let values = values.into_iter();
        // Checked before anything is recorded, so a rejected row leaves behind
        // neither an index entry nor a staged union.
        if let Some(unique_cols) = self.pk
            && self.index.contains_key(&values.as_slice()[..unique_cols])
        {
            return Err(ValidationError::DuplicatePrimaryKey);
        };

        // A structurally identical row is stored anyway: rowing unions the two
        // ids and a later rebuild pass collapses them.
        if self.cons
            && let Some(old) = self
                .index_seek(values.as_slice())
                .expect("valid structural index and key structure")
                .next()
        {
            rowing.stage_union(self.oid, old, row_id);
        }

        // Checks for existing row ids
        if let Ok(_pos) = self.row_ids.position(row_id) {
            panic!("should never insert a rowid that already exists");
        }

        self.insert_packed(values, row_id);
        Ok(())
    }

    /// Place a row in columnar storage and every index, with no validation
    fn insert_packed(
        &mut self,
        values: impl IntoIterator<
            Item = StoreScalarValue,
            IntoIter = std::vec::IntoIter<StoreScalarValue>,
        >,
        row_id: PackedRowId,
    ) {
        let values = values.into_iter();
        debug_assert_eq!(values.len(), self.schema.columns.len());

        self.index
            .insert(values.clone().collect::<StoreTuple>(), row_id);

        // TODO this should only be maintained when a table needs rebuild, i.e. a structural table.
        // for child in Self::referenced_ids(&values) {
        //     self.rebuild_index.entry(child).or_default().push(row_id);
        // }

        let pos: usize = match self.row_ids.position(row_id) {
            Ok(pos) | Err(pos) => pos,
        };
        self.row_ids.insert(pos, row_id);
        for (i, v) in values.enumerate() {
            self.cols[i].insert(pos, v);
        }
    }

    /// Take a row out of columnar storage and every index, returning its cells
    fn remove_packed(&mut self, row_id: PackedRowId) -> StoreTuple {
        let row_idx = self
            .row_ids
            .position(row_id)
            .expect("removal target should be present");
        let values = self
            .row_by_id(row_id)
            .expect("removal target should have a complete row");

        self.index.remove(&values, row_id);

        // for child in Self::referenced_ids(&values) {
        //     let referring = self
        //         .rebuild_index
        //         .get_mut(&child)
        //         .expect("a stored row is recorded against every id it refers to");
        //     let pos = referring
        //         .iter()
        //         .position(|rid| *rid == row_id)
        //         .expect("a stored row is recorded against every id it refers to");
        //     referring.swap_remove(pos);
        //     if referring.is_empty() {
        //         self.rebuild_index.remove(&child);
        //     }
        // }
        self.row_ids.remove(row_idx);
        for column in &mut self.cols {
            column.remove(row_idx);
        }
        values
    }
}

impl Table {
    // For debugging for testing

    /// Dump table contents row by row for debugging.
    pub(crate) fn dump(&self, dict: &IdPacker) -> String {
        let mut out = String::new();
        let _ = writeln!(
            out,
            "{} {} (rows: {}, cols: {})",
            self.schema.entity_variant,
            self.path,
            self.row_count(),
            self.schema.columns.len()
        );

        for row_idx in 0..self.row_count() {
            // should be fine here as
            let row_id = dict.unpack_row_id(self.row_ids.at(row_idx));
            let _ = write!(out, "[{row_idx}] row_id={row_id}");
            for col_idx in 0..self.schema.columns.len() {
                let value = self.cols[col_idx]
                    .get(row_idx, dict)
                    .expect("columns have one cell per row");
                let _ = write!(out, " | c{col_idx}={value}");
            }
            let _ = writeln!(out);
        }

        out
    }
}

#[cfg(test)]
mod tests;
