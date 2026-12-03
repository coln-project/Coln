// SPDX-FileCopyrightText: 2026 Coln contributors
//
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! A scalar of the host language.

/// Generated as the scalar subset of the host's
/// [`Value`](crate::host::variable::Value), see there.
pub use crate::host::variable::ScalarTypedValue;
use std::fmt::{self, Display, Formatter};

impl ScalarTypedValue {
    /// Which [`ScalarType`] this value is of. The value side of the same
    /// distinction the type side spells out, so a consumer holding data and a
    /// schema can check one against the other.
    pub fn scalar_type(&self) -> ScalarType {
        match self {
            ScalarTypedValue::String(_) => ScalarType::String,
            ScalarTypedValue::U64(_) => ScalarType::U64,
            ScalarTypedValue::U32(_) => ScalarType::U32,
            ScalarTypedValue::I64(_) => ScalarType::I64,
            ScalarTypedValue::I32(_) => ScalarType::I32,
            ScalarTypedValue::Bool(_) => ScalarType::Bool,
            ScalarTypedValue::Char(_) => ScalarType::Char,
            ScalarTypedValue::Null(()) => ScalarType::Null,
        }
    }
}

impl Default for ScalarTypedValue {
    fn default() -> Self {
        ScalarTypedValue::Null(())
    }
}

impl From<String> for ScalarTypedValue {
    fn from(value: String) -> Self {
        ScalarTypedValue::String(value)
    }
}

impl From<&str> for ScalarTypedValue {
    fn from(value: &str) -> Self {
        ScalarTypedValue::String(value.to_owned())
    }
}

impl From<u64> for ScalarTypedValue {
    fn from(value: u64) -> Self {
        ScalarTypedValue::U64(value)
    }
}

impl From<i64> for ScalarTypedValue {
    fn from(value: i64) -> Self {
        ScalarTypedValue::I64(value)
    }
}

impl From<char> for ScalarTypedValue {
    fn from(value: char) -> Self {
        ScalarTypedValue::Char(value)
    }
}

impl From<bool> for ScalarTypedValue {
    fn from(value: bool) -> Self {
        ScalarTypedValue::Bool(value)
    }
}

impl From<()> for ScalarTypedValue {
    fn from(value: ()) -> Self {
        ScalarTypedValue::Null(value)
    }
}

impl Display for ScalarTypedValue {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            // Quoted and escaped, as a bare string would be indistinguishable
            // from a variable of the same name when printed as a literal.
            ScalarTypedValue::String(value) => write!(f, "{value:?}"),
            ScalarTypedValue::U64(value) => write!(f, "{value}"),
            ScalarTypedValue::U32(value) => write!(f, "{value}"),
            ScalarTypedValue::I64(value) => write!(f, "{value}"),
            ScalarTypedValue::I32(value) => write!(f, "{value}"),
            ScalarTypedValue::Bool(value) => write!(f, "{value}"),
            ScalarTypedValue::Char(value) => write!(f, "{value:?}"),
            ScalarTypedValue::Null(()) => write!(f, "null"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScalarType {
    String,
    U64,
    U32,
    I64,
    I32,
    Bool,
    Char,
    Null,
}

impl Display for ScalarType {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let name = match self {
            ScalarType::String => "string",
            ScalarType::U64 => "u64",
            ScalarType::U32 => "u32",
            ScalarType::I64 => "i64",
            ScalarType::I32 => "i32",
            ScalarType::Bool => "bool",
            ScalarType::Char => "char",
            ScalarType::Null => "null",
        };
        write!(f, "{name}")
    }
}
