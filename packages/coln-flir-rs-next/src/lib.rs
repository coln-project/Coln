// SPDX-FileCopyrightText: 2026 Coln contributors
//
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! The Rust implementation of FLIR, the first-order logic intermediate
//! representation produced by the Coln compiler.
//!
//! This crate mirrors the Haskell package `coln-flir`:
//!
//! - [`datum`] corresponds to `SExp.Datum`: s-expression data, and the traits
//!   for converting FLIR into data.
//! - [`printer`] corresponds to `SExp.Printer`. It produces exactly the same
//!   text as the Haskell printer (including line breaking).
//! - [`reader`] corresponds to `SExp.Reader`.
//! - [`deserialize`] corresponds to `SExp.Deserialize`: converting data back
//!   into FLIR.
//! - [`flir`] corresponds to `Coln.FLIR`: the FLIR syntax tree itself.
//!
//! The tests check that FLIR printed by Haskell is read by this crate and
//! printed back byte-for-byte identically, so that FLIR roundtrips from Haskell
//! through Rust and back.
//!
//! ```
//! use coln_flir_rs_next::{flir::Schema, read_flir, print_flir};
//!
//! let src = "(table 'root.V (ground) ())\n(table 'root.E (ground) ((%a 'root.V) (%b 'root.V)))";
//! let schema: Schema = read_flir(src).unwrap();
//! assert_eq!(schema.declarations.len(), 2);
//! assert_eq!(print_flir(&schema), src);
//! ```

mod base64;
pub mod datum;
pub mod deserialize;
pub mod flir;
mod letter_table;
pub mod printer;
pub mod reader;

use datum::{ToData, ToDatum};
use deserialize::{DeserError, FromData, FromDatum};
use reader::{SExpError, Span};

/// An error from [`read_flir`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ReadError {
    #[error(transparent)]
    SExp(#[from] SExpError),
    #[error(transparent)]
    Deser(#[from] DeserError<Span>),
}

/// Read FLIR (for example a [`Schema`](flir::Schema)) from its textual
/// representation.
pub fn read_flir<T: FromData>(src: &str) -> Result<T, ReadError> {
    let data = reader::read_data(src)?;
    Ok(T::from_data(&data)?)
}

/// Read a bunch of FLIR from its textual representation
pub fn read_many_flir<T: FromDatum>(src: &str) -> Result<Vec<T>, ReadError> {
    let data = reader::read_data(src)?;
    Ok(data
        .iter()
        .map(T::from_datum)
        .collect::<Result<Vec<T>, DeserError<Span>>>()?)
}

/// Print FLIR (for example a [`Schema`](flir::Schema)) as text, in the same
/// way as the Haskell implementation.
pub fn print_flir<T: ToData>(x: &T) -> String {
    printer::print_data(&x.to_data())
}

/// Print FLIR (for example a [`Schema`](flir::Schema)) as text, in the same
/// way as the Haskell implementation.
pub fn print_many_flir<T: ToDatum>(xs: &[T]) -> String {
    printer::print_data(&xs.iter().map(|x| x.to_datum()).collect::<Vec<_>>())
}
