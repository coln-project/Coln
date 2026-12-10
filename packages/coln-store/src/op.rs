// SPDX-FileCopyrightText: 2026 Coln contributors
//
// SPDX-License-Identifier: Apache-2.0 OR MIT

use coln_flir_rs::{
    engine::{
        delta::{ZRow, ZWeight},
        packed::WithRowId,
        public::PublicTuple,
        tx::{PendingRowId, TxRowId, TxScalarValue, TxTuple},
    },
    hash::CommitHash,
};

use crate::table::TableOid;

pub const OP_KIND_ADD: u32 = 0;
pub const OP_KIND_DELETE: u32 = 1;

/// A single-row change to one table.
///
/// Ops form an ordered sequence within a commit (including across tables),
/// which is why each row carries its table instead of being grouped.
/// The row's [`zweight`](ZRow::zweight) is always `1` (add) or `-1` (delete):
/// the constructors are the only way to build an `Op`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Op<T> {
    table: TableOid,
    row: ZRow<T>,
}

impl<T> Op<T> {
    pub fn add(table: TableOid, tuple: T) -> Self {
        Self::with_weight(table, 1, tuple)
    }

    /// Delete a row. Retain the full tuple so deletion can produce a
    /// retraction delta.
    pub fn delete(table: TableOid, tuple: T) -> Self {
        Self::with_weight(table, -1, tuple)
    }

    fn with_weight(table: TableOid, zweight: ZWeight, tuple: T) -> Self {
        Self {
            table,
            row: ZRow::new_unchecked(zweight, tuple),
        }
    }

    pub fn table(&self) -> TableOid {
        self.table
    }

    pub fn row(&self) -> &ZRow<T> {
        &self.row
    }

    pub fn tuple(&self) -> &T {
        self.row.tuple()
    }

    pub fn into_row(self) -> ZRow<T> {
        self.row
    }

    pub fn is_add(&self) -> bool {
        self.row.is_assertion()
    }

    pub fn is_delete(&self) -> bool {
        self.row.is_retraction()
    }

    /// Converts the tuple via `f`, keeping the table and the kind of change.
    pub fn map<U>(self, f: impl FnOnce(T) -> U) -> Op<U> {
        Op {
            table: self.table,
            row: self.row.map(f),
        }
    }
}

impl<T: WithRowId> Op<T> {
    pub fn id(&self) -> T::RowId {
        self.tuple().row_id()
    }

    /// Schema column values, excluding the tuple's leading row ID.
    pub fn column_values(&self) -> &[T::Scalar] {
        self.tuple().column_values()
    }
}

pub type PublicOp = Op<PublicTuple>;

/// An operation staged within a transaction, whose row ids may still be
/// pending.
pub(crate) type PendingOp = Op<TxTuple>;

impl PendingOp {
    pub(crate) fn add_pending(row_id: PendingRowId, table: TableOid, values: TxTuple) -> Self {
        let tuple = std::iter::once(TxScalarValue::RowId(TxRowId::Pending(row_id)))
            .chain(values)
            .collect();
        Self::add(table, tuple)
    }

    pub(crate) fn resolve(self, commit: CommitHash) -> PublicOp {
        self.map(|tuple| {
            tuple
                .into_iter()
                .map(|value| value.map(|id| id.resolve(commit)))
                .collect()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use coln_flir_rs::{
        engine::public::{PublicRowId, PublicScalarValue},
        hash::HASH_SIZE,
    };

    #[test]
    fn resolve_preserves_columns_and_resolves_each_row_id_once() {
        let hash = CommitHash([1; HASH_SIZE]);
        let existing = PublicRowId {
            commit: CommitHash([2; HASH_SIZE]),
            counter: 7,
        };
        let columns = vec![
            TxScalarValue::RowId(TxRowId::Pending(PendingRowId(0))),
            TxScalarValue::RowId(TxRowId::Existing(existing)),
            TxScalarValue::I32(42),
        ];
        let op = PendingOp::add_pending(PendingRowId(1), 3, columns.clone().into());
        assert_eq!(op.column_values(), columns);

        let resolved = op.resolve(hash);
        assert_eq!(resolved.table(), 3);
        assert_eq!(resolved.id(), PendingRowId(1).resolve(hash));
        assert!(
            resolved.is_add(),
            "resolving an add must preserve its operation kind"
        );
        assert_eq!(
            &resolved.tuple()[..],
            [
                PublicScalarValue::RowId(PendingRowId(1).resolve(hash)),
                PublicScalarValue::RowId(PendingRowId(0).resolve(hash)),
                PublicScalarValue::RowId(existing),
                PublicScalarValue::I32(42),
            ]
        );
    }

    #[test]
    fn resolve_empty_row_contains_only_its_id() {
        let hash = CommitHash([1; HASH_SIZE]);
        let op = PendingOp::add_pending(PendingRowId(0), 3, TxTuple::empty());
        assert!(op.column_values().is_empty());

        let resolved = op.resolve(hash);
        assert!(
            resolved.is_add(),
            "resolving an add must preserve its operation kind"
        );
        assert_eq!(
            &resolved.tuple()[..],
            [PublicScalarValue::RowId(PendingRowId(0).resolve(hash))]
        );
    }
}
