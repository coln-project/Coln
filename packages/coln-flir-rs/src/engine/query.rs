// SPDX-FileCopyrightText: 2026 Coln contributors
//
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! The query engine's [tuple](QueryTuple) and its supported
//! [scalar values](QueryScalarValue).

use crate::{
    engine::{
        packed::{PackedRowId, StoreScalarValue, StoreTuple},
        public::{PublicRowId, PublicTuple},
        schema::{ColnSchema, DerivedView, NoImplicitRowId},
    },
    tuple::{QueryScalar, Tuple},
};
use std::{fmt, iter};

/// The _value_ of a scalar in coln-query.
pub type QueryScalarValue = QueryScalar;

/// The _type_ representing the supported scalar values by coln-query.
pub type QueryScalarType = QueryScalar<(), (), (), (), ()>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryTuple(Tuple<QueryScalarValue>);

impl fmt::Display for QueryTuple {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

impl From<StoreTuple> for QueryTuple {
    fn from(value: StoreTuple) -> Self {
        let inner = value
            .0
            .inner
            .into_iter()
            .flat_map(|scalar| match scalar {
                StoreScalarValue::RowId(row_id) => {
                    let hash = QueryScalarValue::U32(row_id.commit_idx);
                    let counter = QueryScalarValue::U32(row_id.counter);
                    iter::once(hash).chain(Some(counter))
                }
                v @ (StoreScalarValue::U64(_)
                | StoreScalarValue::U32(_)
                | StoreScalarValue::I64(_)
                | StoreScalarValue::I32(_)
                | StoreScalarValue::String(_)) => {
                    iter::once(QueryScalar::try_from(v).expect("non rowid scalar should match"))
                        .chain(None)
                }
            })
            .collect();
        Self(Tuple { inner })
    }
}

impl QueryTuple {
    pub fn iter(&self) -> std::slice::Iter<'_, QueryScalarValue> {
        self.0.iter()
    }

    pub fn arity(&self) -> usize {
        self.0.arity()
    }

    /// Converts into a [`StoreTuple`] by replacing every row id (which, for
    /// the query engine, is two adjacent columns of uints) with a
    /// [`PackedRowId`].
    ///
    /// Used when storing derived data deltas in coln-store.
    pub fn into_store(
        self,
        schema: &ColnSchema<DerivedView>,
        mut id_alloc: impl FnMut() -> PackedRowId,
    ) -> StoreTuple {
        let values = self.into_store_values(schema);
        StoreTuple::from_id_values(id_alloc(), values)
    }

    /// Converts into a [`PublicTuple`] by replacing every row id (which, for
    /// the query engine, is two adjacent columns of uints) with a
    /// [`PublicRowId`] that `unpack` resolves the packed row id to.
    ///
    /// Used when reporting either derived data deltas or violations back to
    /// the user. Such tuples have no row id of their own, so `schema` has no
    /// implicit row id either, but they may well reference other rows.
    pub fn into_public<Marker: NoImplicitRowId>(
        self,
        schema: &ColnSchema<Marker>,
        unpack: impl Fn(PackedRowId) -> PublicRowId,
    ) -> PublicTuple {
        self.into_store_values(schema)
            .map(|scalar| scalar.map(&unpack))
            .collect()
    }

    /// The values of the columns of `schema`, with every row id, which the
    /// query engine flattens into two adjacent columns, packed again.
    fn into_store_values<Marker: NoImplicitRowId>(
        self,
        schema: &ColnSchema<Marker>,
    ) -> impl Iterator<Item = StoreScalarValue> {
        let mut scalars = self.into_iter();
        assert_eq!(
            scalars.len(),
            schema.query_cols().inner().len(),
            "query tuple does not fit its schema"
        );

        schema
            .compiler_cols()
            .inner()
            .iter()
            .map(move |col| match col.ty() {
                crate::ir::ColType::RowId { .. } => {
                    let commit_idx = match scalars.next() {
                        Some(QueryScalarValue::U32(value)) => value,
                        _ => panic!("row id commit index must be a u32"),
                    };
                    let counter = match scalars.next() {
                        Some(QueryScalarValue::U32(value)) => value,
                        _ => panic!("row id counter must be a u32"),
                    };
                    StoreScalarValue::RowId(PackedRowId {
                        commit_idx,
                        counter,
                    })
                }
                crate::ir::ColType::BuiltinTy { .. } => StoreScalarValue::from(
                    scalars
                        .next()
                        .expect("the tuple fits the arity of its schema"),
                ),
            })
    }
}

impl IntoIterator for QueryTuple {
    type Item = QueryScalarValue;
    type IntoIter = std::vec::IntoIter<Self::Item>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.into_iter()
    }
}

impl FromIterator<QueryScalarValue> for QueryTuple {
    fn from_iter<T: IntoIterator<Item = QueryScalarValue>>(iter: T) -> Self {
        Self(iter.into_iter().collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        engine::{public::PublicScalarValue, schema::Violations},
        ffi::hash::CommitHash,
        ir,
    };

    #[test]
    fn into_public_unpacks_a_flattened_row_id() {
        let r = (
            ir::Path::from("r"),
            ir::ColType::RowId {
                path: ir::Path::from("t"),
            },
        );
        let x = (
            ir::Path::from("x"),
            ir::ColType::BuiltinTy {
                builtin_ty: ir::BuiltinTy::BuiltinInt,
            },
        );
        let schema =
            ColnSchema::<Violations>::for_law(&ir::Path::from("law"), [(&r.0, &r.1), (&x.0, &x.1)]);
        let tuple: QueryTuple = [
            QueryScalarValue::U32(3),
            QueryScalarValue::U32(7),
            QueryScalarValue::I32(42),
        ]
        .into_iter()
        .collect();

        let commit = CommitHash([1; 32]);
        let public = tuple.into_public(&schema, |packed| {
            assert_eq!(packed.commit_idx, 3);
            PublicRowId {
                commit,
                counter: packed.counter,
            }
        });

        assert_eq!(
            &*public,
            [
                PublicScalarValue::RowId(PublicRowId { commit, counter: 7 }),
                PublicScalarValue::I32(42),
            ]
        );
    }
}
