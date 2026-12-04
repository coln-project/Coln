// SPDX-FileCopyrightText: 2026 Coln contributors
//
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Conversions between the pipeline's scalar vocabulary and the batch
//! engine's. The two agree on every type except `Null` and the 32-bit
//! integers, which the engine does not store: a schema or row carrying them
//! is rejected at the boundary instead of being mapped to something else.
//! Widening a 32-bit integer on the way in would be lossless, but the way
//! out could not tell it from a 64-bit one, so its column would come back
//! with a different type than the plan gave it.

use anyhow::{Result, bail};
use coln_batch::types::{Column as BatchColumn, ScalarType as BatchType, Schema, Value};

use crate::relational::schema::TableSchema;
use crate::scalarial::{ScalarType, ScalarTypedValue};

/// The engine's type for a plan type.
pub(crate) fn batch_type(ty: ScalarType) -> Result<BatchType> {
    Ok(match ty {
        ScalarType::U64 => BatchType::Uint,
        ScalarType::I64 => BatchType::Iint,
        ScalarType::Bool => BatchType::Bool,
        ScalarType::Char => BatchType::Char,
        ScalarType::String => BatchType::String,
        // TODO: @Jan, native support for the 32-bit integers?
        ScalarType::U32 | ScalarType::I32 => {
            bail!("the batch backend does not store {ty} values")
        }
        ScalarType::Null => bail!("the batch backend does not store null values"),
    })
}

/// The plan type for an engine type.
pub(crate) fn plan_type(ty: BatchType) -> ScalarType {
    match ty {
        BatchType::Uint => ScalarType::U64,
        BatchType::Iint => ScalarType::I64,
        BatchType::Bool => ScalarType::Bool,
        BatchType::Char => ScalarType::Char,
        BatchType::String => ScalarType::String,
    }
}

/// A base table's schema in the engine's vocabulary.
pub(crate) fn batch_schema(schema: &TableSchema) -> Result<Schema> {
    schema
        .columns()
        .iter()
        .map(|column| {
            Ok(BatchColumn::new(
                column.name(),
                batch_type(column.scalar_type())?,
            ))
        })
        .collect()
}

/// A fed cell or a plan literal as an engine value.
pub(crate) fn engine_value(value: &ScalarTypedValue) -> Result<Value> {
    Ok(match value {
        ScalarTypedValue::String(s) => Value::String(s.clone()),
        ScalarTypedValue::U64(u) => Value::Uint(*u),
        ScalarTypedValue::I64(i) => Value::Iint(*i),
        ScalarTypedValue::Bool(b) => Value::Bool(*b),
        ScalarTypedValue::Char(c) => Value::Char(*c),
        ScalarTypedValue::U32(_) | ScalarTypedValue::I32(_) | ScalarTypedValue::Null(()) => {
            bail!(
                "the batch backend does not store {} values",
                value.scalar_type()
            )
        }
    })
}

/// An engine value as a pipeline cell.
pub(crate) fn pipeline_value(value: Value) -> ScalarTypedValue {
    match value {
        Value::String(s) => ScalarTypedValue::String(s),
        Value::Uint(u) => ScalarTypedValue::U64(u),
        Value::Iint(i) => ScalarTypedValue::I64(i),
        Value::Bool(b) => ScalarTypedValue::Bool(b),
        Value::Char(c) => ScalarTypedValue::Char(c),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_type_maps_both_ways_except_null_and_32_bit_integers() {
        for ty in [
            ScalarType::U64,
            ScalarType::I64,
            ScalarType::Bool,
            ScalarType::Char,
            ScalarType::String,
        ] {
            assert_eq!(plan_type(batch_type(ty).unwrap()), ty);
        }
        for ty in [ScalarType::Null, ScalarType::U32, ScalarType::I32] {
            assert!(batch_type(ty).is_err());
        }
    }

    #[test]
    fn values_round_trip() {
        let values = [
            ScalarTypedValue::U64(7),
            ScalarTypedValue::I64(-7),
            ScalarTypedValue::Bool(true),
            ScalarTypedValue::Char('x'),
            ScalarTypedValue::String("seven".into()),
        ];
        for value in values {
            assert_eq!(pipeline_value(engine_value(&value).unwrap()), value);
        }
        for value in [
            ScalarTypedValue::Null(()),
            ScalarTypedValue::U32(7),
            ScalarTypedValue::I32(-7),
        ] {
            assert!(engine_value(&value).is_err());
        }
    }
}
