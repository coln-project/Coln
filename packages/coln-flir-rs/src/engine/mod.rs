// SPDX-FileCopyrightText: 2026 Coln contributors
//
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Data structures expected by database engines or internal libraries.
//! Also exposed in a (future) Rust-based API. The idea of this module is that
//! everything in here does not make any assumptions about limitiations outside
//! of the Rust world imposed by other languages (this is handled in the
//! [`crate::ffi`] module). We have three layers, each defining how a tuple
//! and its scalar values are represented:
//!
//! 1. [mod@query]: From the perspective of coln-query.
//! 2. [mod@packed]: From the perspective of coln-store.
//! 3. [mod@public] and [mod@tx]: From the perspective of the public.
//!
//! For now the scalar values (and therefore tuples) on each layer are only
//! different with respect to their row id representation.

pub mod delta;
pub mod packed;
pub mod public;
pub mod query;
pub mod schema_store;
pub mod schema_table;
pub mod table;
pub mod tx;
