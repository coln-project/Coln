// SPDX-FileCopyrightText: 2026 Coln contributors
//
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Scalar and tuple representations tailored for Javascript's weirdness:
//! Its `number` type cannot represent [`u64`] and [`i64`] and so far we
//! do not want to support Javascript's `bigint`.

use crate::{
    engine::{
        packed::StoreScalarType,
        public::{PublicRowId, PublicScalarValue, PublicTuple},
        tx::{TxRowId, TxTuple},
    },
    ir,
    tuple::{NativeScalar, Tuple},
};
use serde::{Deserialize, Serialize};
use specta::Type;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
pub struct JsPublicTuple(pub(crate) Tuple<JsPublicScalarValue>);

impl TryFrom<PublicTuple> for JsPublicTuple {
    type Error = JsFfiError;

    fn try_from(value: PublicTuple) -> Result<Self, Self::Error> {
        Ok(Self(
            value
                .into_iter()
                .map(JsScalarValue::try_from)
                .collect::<Result<Tuple<_>, _>>()?,
        ))
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
pub struct JsTxTuple(pub(crate) Tuple<JsTxScalarValue>);

impl JsTxTuple {
    /// The input path into the database engines: resolves each value against
    /// the type of its column, given by `columns`, the target table's schema
    /// columns.
    pub fn try_into_tx(self, columns: &[ir::ColumnEntry]) -> Result<TxTuple, JsFfiError> {
        if self.0.arity() != columns.len() {
            return Err(JsFfiError::ColumnCount {
                expected: columns.len(),
                got: self.0.arity(),
            });
        }
        self.0
            .inner
            .into_iter()
            .zip(columns)
            .enumerate()
            .map(|(column, (value, entry))| {
                value.into_native(column, StoreScalarType::from(&entry.col_type))
            })
            .collect()
    }
}

impl TryFrom<TxTuple> for JsTxTuple {
    type Error = JsFfiError;

    fn try_from(value: TxTuple) -> Result<Self, Self::Error> {
        Ok(Self(
            value
                .into_iter()
                .map(JsScalarValue::try_from)
                .collect::<Result<Tuple<_>, _>>()?,
        ))
    }
}

type JsPublicScalarValue = JsScalarValue<PublicRowId>;

type JsTxScalarValue = JsScalarValue<TxRowId>;

/// The scalars crossing the public FFI Javascript boundary:
///
/// All integer types collapse into [`JsScalarValue::Number`]. 32-bit integers
/// always fit; 64-bit integers are only converted if they lie within
/// ±`Number.MAX_SAFE_INTEGER` (2^53 - 1) and are rejected otherwise, so every
/// value round-trips through a JS `number` without precision loss.
///
/// The untagged encoding is unambiguous on the JS side: a row id is an object,
/// an integer a number and a `String` a string. Mapping a `Number` back to a
/// specific integer type requires deserializing against the column types.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
#[serde(untagged)]
pub(crate) enum JsScalarValue<RowId> {
    RowId(RowId),
    /// Javascript's number is an `f64` (IEEE-754 double-precision). Rust's
    /// [`f64`] shares the same bit-layout.
    // Typed as `i32` for specta only, which yields a plain TS `number`: an
    // `f64` would also admit `null`, as serde_json encodes `NaN` and `±Inf`
    // that way. Ours are always integers, though.
    Number(#[specta(type = i32)] f64),
    String(String),
}

/// `Number.MAX_SAFE_INTEGER`: the largest integer `n` such that `n` and `n + 1`
/// are both exactly representable as an [`f64`].
const MAX_SAFE_INTEGER: i64 = (1 << 53) - 1;

/// In particular this covers the conversion from
///
/// - [PublicScalarValue] and
/// - [TxScalarValue](crate::engine::tx::TxScalarValue)
///
/// for the output path of the database engines.
impl<RowId> TryFrom<NativeScalar<RowId>> for JsScalarValue<RowId> {
    type Error = JsFfiError;

    fn try_from(value: NativeScalar<RowId>) -> Result<Self, Self::Error> {
        match value {
            NativeScalar::RowId(v) => Ok(JsScalarValue::RowId(v)),
            NativeScalar::I32(v) => Ok(JsScalarValue::Number(v.into())),
            NativeScalar::U32(v) => Ok(JsScalarValue::Number(v.into())),
            NativeScalar::String(v) => Ok(JsScalarValue::String(v)),
            NativeScalar::I64(v) if (-MAX_SAFE_INTEGER..=MAX_SAFE_INTEGER).contains(&v) => {
                Ok(JsScalarValue::Number(v as f64))
            }
            NativeScalar::I64(v) => Err(JsFfiError::Conversion {
                from: PublicScalarValue::I64(v),
            }),
            NativeScalar::U64(v) if v <= MAX_SAFE_INTEGER as u64 => {
                Ok(JsScalarValue::Number(v as f64))
            }
            NativeScalar::U64(v) => Err(JsFfiError::Conversion {
                from: PublicScalarValue::U64(v),
            }),
        }
    }
}

impl<RowId> JsScalarValue<RowId> {
    /// Resolves a JS value to the native scalar its column, at index `column`,
    /// expects.
    ///
    /// This is the input path into the database engines and the inverse of the
    /// `TryFrom<NativeScalar<RowId>>` conversion.
    fn into_native(
        self,
        column: usize,
        expected: StoreScalarType,
    ) -> Result<NativeScalar<RowId>, JsFfiError> {
        use NativeScalar as N;
        let not_representable = |value| JsFfiError::NotRepresentable {
            column,
            value,
            expected,
        };
        match (self, expected) {
            (Self::RowId(v), N::RowId(_)) => Ok(N::RowId(v)),
            (Self::String(v), N::String(_)) => Ok(N::String(v)),
            (Self::Number(v), N::I32(_)) => {
                safe_int(v).map(N::I32).ok_or_else(|| not_representable(v))
            }
            (Self::Number(v), N::U32(_)) => {
                safe_int(v).map(N::U32).ok_or_else(|| not_representable(v))
            }
            (Self::Number(v), N::I64(_)) => {
                safe_int(v).map(N::I64).ok_or_else(|| not_representable(v))
            }
            (Self::Number(v), N::U64(_)) => {
                safe_int(v).map(N::U64).ok_or_else(|| not_representable(v))
            }
            (got, expected) => Err(JsFfiError::TypeMismatch {
                column,
                expected,
                got: got.kind(),
            }),
        }
    }

    /// The name of the JS type of this value, for error messages.
    fn kind(&self) -> &'static str {
        match self {
            Self::RowId(_) => "row id",
            Self::Number(_) => "number",
            Self::String(_) => "string",
        }
    }
}

/// `Some` iff `v` is an integer within ±[`MAX_SAFE_INTEGER`] that fits `T`.
///
/// `fract` rules out fractions and, as it is `NaN` for them, `NaN` and `±Inf`.
/// Within the safe range, `as i64` is exact.
fn safe_int<T: TryFrom<i64>>(v: f64) -> Option<T> {
    (v.fract() == 0.0 && v.abs() <= MAX_SAFE_INTEGER as f64)
        .then(|| T::try_from(v as i64).ok())
        .flatten()
}

#[derive(Debug, thiserror::Error)]
pub enum JsFfiError {
    #[error("cannot represent {from} in JS primitive")]
    Conversion { from: PublicScalarValue },
    #[error("column count mismatch: expected {expected}, got {got}")]
    ColumnCount { expected: usize, got: usize },
    #[error("type mismatch at column {column}: expected {expected}, got {got}")]
    TypeMismatch {
        column: usize,
        expected: StoreScalarType,
        got: &'static str,
    },
    #[error("value {value} at column {column} is not representable as {expected}")]
    NotRepresentable {
        column: usize,
        value: f64,
        expected: StoreScalarType,
    },
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::{
        engine::tx::{PendingRowId, TxScalarValue},
        ffi::hash::ALL_ZERO_HASH,
        ir::{BuiltinTy, ColType, ColumnEntry, Path},
    };

    const ROW_ID: PublicRowId = PublicRowId {
        commit: ALL_ZERO_HASH,
        counter: 3,
    };

    fn row_id_json() -> serde_json::Value {
        json!({ "commit": "00".repeat(32), "counter": 3 })
    }

    fn column(col_type: ColType) -> ColumnEntry {
        ColumnEntry {
            path: Path::from("c"),
            col_type,
        }
    }

    fn int_column() -> ColumnEntry {
        column(ColType::BuiltinTy {
            builtin_ty: BuiltinTy::BuiltinInt,
        })
    }

    fn str_column() -> ColumnEntry {
        column(ColType::BuiltinTy {
            builtin_ty: BuiltinTy::BuiltinStr,
        })
    }

    fn row_id_column() -> ColumnEntry {
        column(ColType::RowId {
            path: Path::from("T"),
        })
    }

    fn js_tx_tuple(json: serde_json::Value) -> JsTxTuple {
        serde_json::from_value(json).unwrap()
    }

    // The JS side relies on scalars being untagged: a row id is an object, an
    // integer a number and a string a string.
    #[test]
    fn public_tuple_json_is_untagged() {
        let tuple = PublicTuple::from(vec![
            PublicScalarValue::RowId(ROW_ID),
            PublicScalarValue::I32(-7),
            PublicScalarValue::String("a".into()),
        ]);
        let js = JsPublicTuple::try_from(tuple).unwrap();
        // `f64`s serialize with a fraction, which `serde_json::Value`
        // distinguishes from an integer.
        assert_eq!(
            serde_json::to_value(&js).unwrap(),
            json!([row_id_json(), -7.0, "a"])
        );
        assert_eq!(
            serde_json::from_value::<JsPublicTuple>(json!([row_id_json(), -7, "a"])).unwrap(),
            js
        );
    }

    #[test]
    fn tx_tuple_json_is_untagged() {
        let js = js_tx_tuple(json!([
            { "type": "Pending", "value": 0 },
            { "type": "Existing", "value": row_id_json() },
            5,
            "x",
        ]));
        let columns = [row_id_column(), row_id_column(), int_column(), str_column()];
        assert_eq!(
            js.try_into_tx(&columns).unwrap().as_slice(),
            [
                TxScalarValue::RowId(TxRowId::Pending(PendingRowId(0))),
                TxScalarValue::RowId(TxRowId::Existing(ROW_ID)),
                TxScalarValue::I32(5),
                TxScalarValue::String("x".into()),
            ]
        );
    }

    #[test]
    fn rejects_non_scalar_json() {
        for bad in [json!([true]), json!([null]), json!([[1]])] {
            assert!(serde_json::from_value::<JsTxTuple>(bad).is_err());
        }
    }

    #[test]
    fn rejects_numbers_not_fitting_the_column() {
        for bad in [1.5, 2147483648.0, -2147483649.0] {
            let err = js_tx_tuple(json!([bad])).try_into_tx(&[int_column()]);
            assert!(
                matches!(err, Err(JsFfiError::NotRepresentable { column: 0, .. })),
                "{bad}: {err:?}"
            );
        }
    }

    #[test]
    fn rejects_type_mismatch() {
        let err = js_tx_tuple(json!(["x"])).try_into_tx(&[int_column()]);
        assert!(matches!(
            err,
            Err(JsFfiError::TypeMismatch {
                column: 0,
                got: "string",
                ..
            })
        ));
    }

    #[test]
    fn rejects_column_count_mismatch() {
        let err = js_tx_tuple(json!([1, 2])).try_into_tx(&[int_column()]);
        assert!(matches!(
            err,
            Err(JsFfiError::ColumnCount {
                expected: 1,
                got: 2
            })
        ));
    }

    #[test]
    fn safe_int_bounds() {
        let max = MAX_SAFE_INTEGER as f64;
        assert_eq!(safe_int::<i64>(max), Some(MAX_SAFE_INTEGER));
        assert_eq!(safe_int::<i64>(-max), Some(-MAX_SAFE_INTEGER));
        assert_eq!(safe_int::<u64>(max), Some(MAX_SAFE_INTEGER as u64));
        assert_eq!(safe_int::<i64>(max + 1.0), None);
        assert_eq!(safe_int::<u64>(-1.0), None);
        assert_eq!(safe_int::<u32>(u32::MAX as f64), Some(u32::MAX));
        assert_eq!(safe_int::<u32>(u32::MAX as f64 + 1.0), None);
        assert_eq!(safe_int::<i32>(-0.0), Some(0));
        for bad in [0.5, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(safe_int::<i64>(bad), None, "{bad}");
        }
    }

    #[test]
    fn output_rejects_unsafe_64_bit_integers() {
        let ok = |v: PublicScalarValue| JsPublicScalarValue::try_from(v).is_ok();
        assert!(ok(PublicScalarValue::I64(MAX_SAFE_INTEGER)));
        assert!(ok(PublicScalarValue::I64(-MAX_SAFE_INTEGER)));
        assert!(ok(PublicScalarValue::U64(MAX_SAFE_INTEGER as u64)));
        assert!(!ok(PublicScalarValue::I64(MAX_SAFE_INTEGER + 1)));
        assert!(!ok(PublicScalarValue::I64(-MAX_SAFE_INTEGER - 1)));
        assert!(!ok(PublicScalarValue::U64(MAX_SAFE_INTEGER as u64 + 1)));
    }
}
