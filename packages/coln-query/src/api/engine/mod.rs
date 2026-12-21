// SPDX-FileCopyrightText: 2026 Coln contributors
//
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! The engines a [`ColnQuery`](super::ColnQuery) can run on, each behind the
//! [`Engine`] trait. Cargo features decide which engines a build has, and
//! [`ActiveEngine`] holds the one a [`ColnQuery`](super::ColnQuery) uses.

mod batch;
#[cfg(feature = "incremental")]
mod incremental;

use crate::{
    api::{
        error::ColnQueryError,
        query::FlirProgram,
        transaction::{DataDelta, StoreDelta, TxOutcome},
    },
    error::QueryEngineError,
};
use batch::BatchEngine;
use coln_flir_rs::engine::table::STReadTxn;
#[cfg(feature = "incremental")]
use incremental::IncrementalEngine;

/// What a [transaction](super::transaction::Tx) asks of an engine: derive the
/// views and check the laws of a commit, then keep it or undo it.
pub(crate) trait Engine {
    /// Executes and applies the transaction given by the updates in `delta`,
    /// remembering it to [`rollback`](Self::rollback) if need be. The engine
    /// may read the store through `read` meanwhile.
    fn apply(
        &mut self,
        flir_program: &FlirProgram,
        delta: StoreDelta,
        read: &impl STReadTxn,
    ) -> Result<TxOutcome, ColnQueryError>;
    /// Applies `delta` without remembering it for a rollback, see
    /// [`ColnQuery::unsafe_apply`](super::ColnQuery::unsafe_apply).
    fn unsafe_apply(
        &mut self,
        flir_program: &FlirProgram,
        delta: StoreDelta,
    ) -> Result<DataDelta, ColnQueryError>;
    /// Undoes the last transaction. Should only fail in exceptional
    /// circumstances.
    fn rollback(&mut self) -> Result<(), QueryEngineError>;
    /// Commits the last transaction.
    fn commit(&mut self) -> Result<(), QueryEngineError>;
}

/// The engine a [`ColnQuery`](super::ColnQuery) runs on. An enum rather than
/// a `Box<dyn Engine>`: [`Engine::apply`] takes any [`STReadTxn`], so it
/// cannot be called through a trait object. Each variant passes every call on
/// to its engine.
#[derive(Debug)]
pub(crate) enum ActiveEngine {
    #[cfg(feature = "incremental")]
    Incremental(Box<IncrementalEngine>),
    Batch(BatchEngine),
}

impl ActiveEngine {
    /// The incremental engine over the rules of `flir_program` if this build
    /// has one, the batch engine otherwise.
    pub(crate) fn new(flir_program: &mut FlirProgram) -> Result<Self, QueryEngineError> {
        #[cfg(feature = "incremental")]
        let engine = Self::Incremental(Box::new(IncrementalEngine::new(flir_program)?));
        #[cfg(not(feature = "incremental"))]
        let engine = Self::Batch(BatchEngine);
        Ok(engine)
    }
}

impl Engine for ActiveEngine {
    fn apply(
        &mut self,
        flir_program: &FlirProgram,
        delta: StoreDelta,
        read: &impl STReadTxn,
    ) -> Result<TxOutcome, ColnQueryError> {
        match self {
            #[cfg(feature = "incremental")]
            Self::Incremental(engine) => engine.apply(flir_program, delta, read),
            Self::Batch(engine) => engine.apply(flir_program, delta, read),
        }
    }
    fn unsafe_apply(
        &mut self,
        flir_program: &FlirProgram,
        delta: StoreDelta,
    ) -> Result<DataDelta, ColnQueryError> {
        match self {
            #[cfg(feature = "incremental")]
            Self::Incremental(engine) => engine.unsafe_apply(flir_program, delta),
            Self::Batch(engine) => engine.unsafe_apply(flir_program, delta),
        }
    }
    fn rollback(&mut self) -> Result<(), QueryEngineError> {
        match self {
            #[cfg(feature = "incremental")]
            Self::Incremental(engine) => engine.rollback(),
            Self::Batch(engine) => engine.rollback(),
        }
    }
    fn commit(&mut self) -> Result<(), QueryEngineError> {
        match self {
            #[cfg(feature = "incremental")]
            Self::Incremental(engine) => engine.commit(),
            Self::Batch(engine) => engine.commit(),
        }
    }
}
