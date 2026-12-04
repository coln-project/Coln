// SPDX-FileCopyrightText: 2026 Coln contributors
//
// SPDX-License-Identifier: Apache-2.0 OR MIT

use coln_flir_rs::{
    engine::{
        delta::{TableDelta, ZRow},
        packed::{StoreTuple, WithRowId},
        public::PublicTuple,
        tx::{PendingRowId, TxRowId, TxScalarValue, TxTuple},
    },
    hash::CommitHash,
    ir,
};

use crate::table::TableOid;

#[derive(Debug, PartialEq, Eq, Clone)]
pub enum Op<Oid: Clone, T: Clone + WithRowId> {
    Add { table: Oid, values: T },
    // Retain the full tuple so deletion can produce a retraction delta.
    Delete { table: Oid, values: T },
}

impl<O: Clone, T: Clone + WithRowId> Op<O, T> {
    pub fn id(&self) -> T::RowId {
        self.values().row_id()
    }

    pub fn values(&self) -> &T {
        match self {
            Op::Add { values, .. } => values,
            Op::Delete { values, .. } => values,
        }
    }

    pub fn table(&self) -> O {
        match self {
            Op::Add { table, .. } => table.clone(),
            Op::Delete { table, .. } => table.clone(),
        }
    }

    pub fn map_oid<O2: Clone>(self, f: impl FnOnce(O) -> O2) -> Op<O2, T> {
        match self {
            Op::Add { table, values } => Op::Add {
                table: f(table),
                values,
            },
            Op::Delete { table, values } => Op::Delete {
                table: f(table),
                values,
            },
        }
    }
}

pub const OP_KIND_ADD: u32 = 0;
pub const OP_KIND_DELETE: u32 = 1;

pub type PublicOp = Op<TableOid, PublicTuple>;

pub type PackedOp = Op<TableOid, StoreTuple>;

/// An operation that contains a path, used to interface with TableDelta
pub type PackedPathOp = Op<ir::Path, StoreTuple>;

impl From<PackedPathOp> for ZRow<StoreTuple> {
    fn from(value: PackedPathOp) -> Self {
        match value {
            Op::Add { values, .. } => ZRow::new_unchecked(1, values),
            Op::Delete { values, .. } => ZRow::new_unchecked(-1, values),
        }
    }
}

impl From<PackedPathOp> for TableDelta<StoreTuple> {
    fn from(op: PackedPathOp) -> Self {
        Self::new(op.table(), std::iter::once(op.into()))
    }
}

/// An operation staged within a transaction.
// Needs newtype because of we want resolve function on it
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PendingOp(Op<TableOid, TxTuple>);

impl PendingOp {
    pub(crate) fn add(row_id: PendingRowId, table: TableOid, values: TxTuple) -> Self {
        let values = std::iter::once(TxScalarValue::RowId(TxRowId::Pending(row_id)))
            .chain(values)
            .collect();
        Self(Op::Add { table, values })
    }

    pub(crate) fn table(&self) -> TableOid {
        self.0.table()
    }

    /// Schema column values, excluding the tuple's leading row ID.
    pub(crate) fn column_values(&self) -> &[TxScalarValue] {
        self.0.values().column_values()
    }

    pub(crate) fn resolve(self, commit: CommitHash) -> PublicOp {
        match self.0 {
            Op::Add { table, values } => PublicOp::Add {
                table,
                values: values
                    .into_iter()
                    .map(|value| value.map(|id| id.resolve(commit)))
                    .collect(),
            },
            Op::Delete { table, values } => PublicOp::Delete {
                table,
                values: values
                    .into_iter()
                    .map(|value| value.map(|id| id.resolve(commit)))
                    .collect(),
            },
        }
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
        let op = PendingOp::add(PendingRowId(1), 3, columns.clone().into());
        assert_eq!(op.column_values(), columns);

        let resolved = op.resolve(hash);
        assert_eq!(resolved.table(), 3);
        assert_eq!(resolved.id(), PendingRowId(1).resolve(hash));
        let PublicOp::Add { values, .. } = resolved else {
            panic!("resolving an add must preserve its operation kind");
        };
        assert_eq!(
            &values[..],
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
        let op = PendingOp::add(PendingRowId(0), 3, TxTuple::empty());
        assert!(op.column_values().is_empty());

        let PublicOp::Add { values, .. } = op.resolve(hash) else {
            panic!("resolving an add must preserve its operation kind");
        };
        assert_eq!(
            &values[..],
            [PublicScalarValue::RowId(PendingRowId(0).resolve(hash))]
        );
    }
}
