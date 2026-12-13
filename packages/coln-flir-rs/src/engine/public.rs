// SPDX-FileCopyrightText: 2026 Coln contributors
//
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Public facing [tuples](PublicTuple) and its supported
//! [scalar values](PublicScalarValue). Also, how row ids are exposed to the
//! public: [PublicRowId].

use crate::{
    engine::{
        delta::{Consolidated, StoreDelta},
        packed::{PackedRowId, StoreTuple, WithRowId},
        tx::{TxRowId, TxTuple},
    },
    ffi::hash::CommitHash,
    tuple::{NativeScalar, NativeScalarType, ScalarKind, Tuple},
};
use ena::unify::UnifyValue;
use serde::{Deserialize, Serialize};
use specta::Type;
use std::fmt;
use std::ops::Deref;

/// The unique id that identifies each row in a table, a (hash, counter)-pair.
///
/// It is managed by the database and read-only for the user.
#[derive(
    Copy, Clone, Eq, PartialEq, Ord, PartialOrd, Debug, Hash, Serialize, Deserialize, Type,
)]
pub struct PublicRowId {
    pub commit: CommitHash,
    pub counter: u32,
}

impl fmt::Display for PublicRowId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in &self.commit.0[..6] {
            write!(f, "{byte:02x}")?;
        }
        write!(f, ":{}", self.counter)
    }
}

// For id canonicalisation id coln-store, too lazy to use newtype in coln-store
impl UnifyValue for PublicRowId {
    type Error = ena::unify::NoError;

    fn unify_values(value1: &Self, value2: &Self) -> Result<Self, Self::Error> {
        Ok(*value1.min(value2))
    }
}

pub type PublicScalarValue = NativeScalar<PublicRowId>;

impl ScalarKind for PublicRowId {
    type Ty = PublicRowIdType;

    fn ty(_instance: &Self) -> Self::Ty {
        PublicRowIdType(())
    }
}

/// The _type_ representing all instances of a [`PublicRowId`].
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct PublicRowIdType(());

impl fmt::Display for PublicRowIdType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PublicRowId")
    }
}

/// The _type_ representing the supported scalar values visible to the external
/// world.
pub type PublicScalarType = NativeScalarType<PublicRowIdType>;

/// A public facing tuple value, consumed by the Rust API or FFIs, where the row
/// ids are resolved to be (hash, counter) pairs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicTuple(pub(crate) Tuple<PublicScalarValue>);

impl WithRowId for PublicTuple {
    type RowId = PublicRowId;
    type Scalar = PublicScalarValue;

    /// The row id a stored row leads with.
    fn row_id(&self) -> Self::RowId {
        match self.first() {
            Some(PublicScalarValue::RowId(id)) => *id,
            other => panic!("stored rows lead with their row id, got {other:?}"),
        }
    }

    fn column_values(&self) -> &[Self::Scalar] {
        &self[1..]
    }

    fn into_column_values(self) -> std::vec::IntoIter<Self::Scalar> {
        let mut values = self.into_iter();
        values.next();
        values
    }
}

impl PublicTuple {
    pub fn from_tx(tuple: TxTuple, promote: impl Fn(TxRowId) -> PublicRowId) -> Self {
        let inner = tuple
            .0
            .inner
            .into_iter()
            .map(|scalar| scalar.map(&promote))
            .collect();
        Self(Tuple { inner })
    }

    pub fn from_store(tuple: StoreTuple, unpack: impl Fn(PackedRowId) -> PublicRowId) -> Self {
        let inner = tuple
            .0
            .inner
            .into_iter()
            .map(|scalar| scalar.map(&unpack))
            .collect();
        Self(Tuple { inner })
    }
}

impl Deref for PublicTuple {
    type Target = [PublicScalarValue];

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl From<Vec<PublicScalarValue>> for PublicTuple {
    fn from(values: Vec<PublicScalarValue>) -> Self {
        Self(values.into())
    }
}

impl FromIterator<PublicScalarValue> for PublicTuple {
    fn from_iter<T: IntoIterator<Item = PublicScalarValue>>(iter: T) -> Self {
        Self(iter.into_iter().collect())
    }
}

impl IntoIterator for PublicTuple {
    type Item = PublicScalarValue;
    type IntoIter = std::vec::IntoIter<Self::Item>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.into_iter()
    }
}

impl fmt::Display for PublicTuple {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

/// How a delta of derived data (views) in response to a transaction is reported
/// via the FFI boundary. Row ids are unpacked, i.e., carry their commit hash.
pub type PublicDerivedDataDelta = StoreDelta<Consolidated, PublicTuple>;

/// How laws' violations are reported via the FFI boundary (no matter if they
/// stem from monitored laws (soft violations) or enforced laws (hard
/// violations).
///
/// One type serves both because an enforced law's violations are reported
/// against an empty set: its rows are all assertions, so the violation set
/// coln-query reports for hard violations is a valid delta, too. For monitored
/// laws, a negative zweight is a violation that was resolved.
pub type PublicViolations = StoreDelta<Consolidated, PublicTuple>;
