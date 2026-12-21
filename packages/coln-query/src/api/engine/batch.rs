// SPDX-FileCopyrightText: 2026 Coln contributors
//
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! The batch engine, which recomputes the views from the store.

use super::Engine;
use crate::{
    api::{
        error::ColnQueryError,
        query::FlirProgram,
        transaction::{DataDelta, StoreDelta, TxOutcome},
    },
    error::QueryEngineError,
};
use coln_flir_rs::engine::table::STReadTxn;

/// The batch engine. It keeps no state between commits.
#[derive(Debug)]
pub(crate) struct BatchEngine;

impl Engine for BatchEngine {
    fn apply(
        &mut self,
        _flir_program: &FlirProgram,
        _delta: StoreDelta,
        _read: &impl STReadTxn,
    ) -> Result<TxOutcome, ColnQueryError> {
        Err(ColnQueryError::BatchUnavailable)
    }
    fn unsafe_apply(
        &mut self,
        _flir_program: &FlirProgram,
        _delta: StoreDelta,
    ) -> Result<DataDelta, ColnQueryError> {
        Err(ColnQueryError::BatchUnavailable)
    }
    fn rollback(&mut self) -> Result<(), QueryEngineError> {
        Ok(())
    }
    fn commit(&mut self) -> Result<(), QueryEngineError> {
        Ok(())
    }
}
