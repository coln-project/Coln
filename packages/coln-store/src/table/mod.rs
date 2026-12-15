// SPDX-FileCopyrightText: 2026 Coln contributors
//
// SPDX-License-Identifier: Apache-2.0 OR MIT

mod col;
pub mod handle;
pub(crate) mod index;
mod rebuild;
mod segment;
pub mod sorted;

use coln_flir_rs::engine::{
    delta::ZRow,
    packed::{PackedRowId, StoreScalarType, StoreScalarValue, StoreTuple},
    public::{PublicScalarType, PublicScalarValue},
    schema_store::RefEntitySchema,
};
pub use handle::TableHandle;

use std::collections::HashMap;
use std::fmt::Write;

use crate::pack::IdPacker;
use crate::rollback::Rollback;
use crate::rowing::Rowing;
use crate::table::col::{Column, IdColumn};
use crate::table::index::{IndexMeta, TableIndex};
use crate::{ir, op::OpSegment};

pub type TableOid = usize;

/// Identity and schema for a registered table.
#[derive(Debug, Clone)]
pub struct TableMeta<'a> {
    pub path: ir::Path,
    pub oid: TableOid,
    pub schema: RefEntitySchema<'a>,
}

impl<'a> TableMeta<'a> {
    pub(crate) fn new<P: Into<ir::Path>>(
        path: P,
        oid: TableOid,
        schema: RefEntitySchema<'a>,
    ) -> Self {
        Self {
            path: path.into(),
            oid,
            schema,
        }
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

    // actual data
    row_ids: IdColumn,
    cols: Vec<Column>,

    // the first n
    pk: Option<usize>,
    // A single index on all columns
    index: TableIndex,

    // buffering rollback
    pending_updates: Vec<ZRow<StoreTuple>>,
    undo_log: Option<Vec<OpSegment<StoreTuple>>>,

    // A constructor table
    cons: bool,
    // Map each rowid to the rows that refer to them.
    rebuild_index: HashMap<PackedRowId, Vec<PackedRowId>>,
}

impl Table {
    // Basic accessors

    pub(crate) fn new<P: Into<ir::Path>>(path: P, oid: TableOid, schema: &RefEntitySchema) -> Self {
        let cols: Vec<Column> = schema
            .storage_cols()
            .without_row_id()
            .iter()
            .map(|column| Column::new(*column.ty()))
            .collect();

        let pk = schema.primary_key().map(<[_]>::len);

        let except_rowid: Vec<usize> = (0..cols.len()).collect();
        let index = TableIndex::new(&except_rowid, schema);
        // TODO: Integrate cons tables properly: map `View { Memoized }` to a
        // `RefEntitySchema::ConsTable` and test for that instead. Until then,
        // every derived view counts as a cons table, which also (wrongly)
        // covers `Materialized` and `Recomputed` views.
        let cons = matches!(schema, RefEntitySchema::DerivedView(_));

        Self {
            oid,
            path: path.into(),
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

    pub(crate) fn path(&self) -> &ir::Path {
        &self.path
    }

    pub(crate) fn oid(&self) -> TableOid {
        self.oid
    }

    /// Checks that a row has the right number of values for this table. This is
    /// a preliminary check that is done as soon as an operation is added. More
    /// complex check is in validate_insert and deferred at commit time
    pub(crate) fn validate_column_count(&self, got: usize) -> Result<(), ValidationError> {
        let expected = self.cols.len();
        if got != expected {
            return Err(ValidationError::ColumnCount { expected, got });
        }
        Ok(())
    }

    pub(crate) fn cons(&self) -> bool {
        self.cons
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
        (0..self.cols.len())
            .map(|col_idx| {
                self.cols
                    .get(col_idx)
                    .and_then(|col| col.get_packed(row_idx))
            })
            .collect()
    }

    pub(crate) fn row_by_idx(&self, row_idx: usize) -> Option<StoreTuple> {
        let row_id = self.row_id_by_idx(row_idx)?;
        let values = (0..self.cols.len())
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
        schema: RefEntitySchema<'_>,
        dict: &IdPacker,
    ) -> Result<(), ValidationError> {
        // duplicated as txn::add(), but this is cheap enough we can afford to
        // do it here just in case.
        self.validate_column_count(values.len())?;

        for (i, (col_entry, value)) in schema
            .storage_cols()
            .without_row_id()
            .iter()
            .zip(values.iter())
            .enumerate()
        {
            let expected = *col_entry.ty();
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
        schema: RefEntitySchema<'_>,
    ) -> Option<Vec<PublicScalarValue>> {
        schema.primary_key().as_ref().and_then(|pk| {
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

impl Table {
    pub(crate) fn stage_update(&mut self, op: ZRow<StoreTuple>) {
        self.pending_updates.push(op);
    }

    pub(crate) fn stage_updates(&mut self, ops: impl IntoIterator<Item = ZRow<StoreTuple>>) {
        self.pending_updates.extend(ops);
    }

    /// Insert a new row now, as a one-row segment: see
    /// [`Self::apply_segment`].
    pub(super) fn insert_row(
        &mut self,
        values: impl IntoIterator<Item = StoreScalarValue>,
        row_id: PackedRowId,
        rowing: &mut Rowing,
    ) -> Result<(), ValidationError> {
        let row = StoreTuple::from_id_values(row_id, values);
        self.apply_segment(OpSegment::Add(vec![row]), rowing)
    }
}

impl Table {
    // For debugging for testing

    /// Dump table contents row by row for debugging.
    pub(crate) fn dump(&self, schema: RefEntitySchema<'_>, dict: &IdPacker) -> String {
        let mut out = String::new();
        let _ = writeln!(
            out,
            "{} {} (rows: {}, cols: {})",
            schema,
            self.path,
            self.row_count(),
            self.cols.len()
        );

        for row_idx in 0..self.row_count() {
            // should be fine here as
            let row_id = dict.unpack_row_id(self.row_ids.at(row_idx));
            let _ = write!(out, "[{row_idx}] row_id={row_id}");
            for col_idx in 0..self.cols.len() {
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

#[cfg(test)]
mod tests;
