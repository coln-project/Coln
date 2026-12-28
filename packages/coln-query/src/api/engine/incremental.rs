// SPDX-FileCopyrightText: 2026 Coln contributors
//
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! The incremental engine, built on DBSP.

use super::Engine;
use crate::{
    api::{
        error::ColnQueryError,
        query::FlirProgram,
        transaction::{DataDelta, DerivedDataDelta, StoreDelta, TableDelta, TxOutcome},
        violations::{ViolationsDelta, ViolationsSet},
    },
    error::{QueryEngineError, RuntimeError},
    pipeline::Pipeline,
    relational::{Runtime, TupleValue, expr::SourceId, incremental::DbspRuntime},
};
use coln_flir_rs::{
    engine::{query::QueryTuple, table::STReadTxn},
    ir,
};

/// The incremental engine, a standing DBSP computation. It maintains the views
/// from each transaction's delta alone.
#[derive(Debug)]
pub(crate) struct IncrementalEngine {
    /// The standing incremental computation over every rule declared at init.
    incremental_runtime: DbspRuntime,
    /// If a transaction is currently being applied, this is `Some(StoreDelta)`.
    ongoing_tx: Option<StoreDelta>,
}

impl IncrementalEngine {
    /// Lowers the rules of `flir_program` into a DBSP circuit.
    pub(crate) fn new(flir_program: &mut FlirProgram) -> Result<Self, QueryEngineError> {
        Ok(Self {
            incremental_runtime: Pipeline::incremental().runtime(flir_program)?,
            ongoing_tx: None,
        })
    }
    fn internal_apply(&mut self, delta: StoreDelta) -> Result<(), QueryEngineError> {
        for delta in delta.into_table_deltas() {
            let (entity, delta) = delta.into_parts();
            let source_id = SourceId::from(entity.0);
            let effective = self.incremental_runtime.feed(
                &source_id,
                delta.into_iter().map(|zrow| zrow.map(TupleValue::from)),
            )?;
            if !effective {
                // TODO: Find a solution for logging.
                println!("Delta references unknown source '{}'", source_id);
            }
        }
        self.incremental_runtime.commit()?;
        Ok(())
    }
    /// Drain every readable output, discarding what they hold. For resetting the
    /// handles after a commit whose results must not be observed, e.g., a rollback.
    fn discard_outputs(&self) {
        for (_sink_id, _delta) in self.incremental_runtime.all_outputs() {}
    }
    fn interpret_outputs(
        &mut self,
        flir_program: &FlirProgram,
    ) -> Result<TxOutcome, QueryEngineError> {
        let mut hard_violations = ViolationsSet::empty();
        let mut soft_violations = ViolationsDelta::empty();
        let mut derived_data_delta = DerivedDataDelta::empty();
        // We must drain all outputs first, so upon short-circuiting due to an
        // error while processing below, we have absorbed all effects of the
        // ongoing commit and they don't leak into the next commit.
        let drained: Vec<_> = self.incremental_runtime.all_outputs().collect();
        for (sink_id, delta) in drained {
            let delta = TableDelta::new(
                ir::Path::from(&sink_id.0),
                delta
                    .view()
                    .to_zrows()
                    .map(|zrow| zrow.map(QueryTuple::from)),
            );
            if delta.is_empty() {
                // The sink has not reported anything in this iteration.
                continue;
            }
            if let Some(derived_view_meta) = flir_program.logical().derived_view_meta(sink_id) {
                // Safety: Due to every sink being unique, we have at most one
                // TableDelta per output entity.
                derived_data_delta.unsafe_extend(Some(delta));
            } else {
                let sink_meta = flir_program.logical().law_meta(sink_id).ok_or_else(|| {
                    RuntimeError::new(format!(
                        "Bug: FLIR program does not know output sink {}",
                        sink_id
                    ))
                })?;
                match sink_meta.kind() {
                    // How to deal with the schema mismatch between coln-query,
                    // coln-store, and coln-compiler? Reporting may require the
                    // latter view, while coln-store may want to store it in its
                    // view. Looks like we need transformations in all directions...
                    ir::RuleVariant::Enforced => {
                        // An enforced rule's violation set is empty after every
                        // committed transaction, because any transaction that violates
                        // one is rolled back. So there is never a hard violation
                        // for a transaction to retract, and a negative zweight here
                        // means that an invariant broke, that is, some path fed the
                        // circuit without checking: `unsafe_apply` returning an
                        // `UnsafeApplyError` is the one that can.
                        debug_assert!(
                            delta.iter().find(|zrow| zrow.is_retraction()).is_none(),
                            "enforced rule {} retracts a violation it never reported",
                            delta.for_entity()
                        );
                        hard_violations.extend(Some(delta));
                    }
                    ir::RuleVariant::Monitored => {
                        soft_violations.extend(Some(delta));
                    }
                }
            }
        }
        // Both guards are the same emptiness check, but they answer different
        // questions, and [`TxOutcome`] documents why: for an enforced rule the
        // circuit reports against an empty set, so a non-empty delta *is* the
        // violation set; for a monitored one it reports against what previous
        // transactions left behind, so a non-empty delta means the set changed.
        // Which is why the retractions are passed on rather than filtered out.
        if !hard_violations.is_empty() {
            return Ok(TxOutcome::HardViolationsSet(hard_violations));
        }
        // At least be warned if output deltas are not consolidated.
        debug_assert!(derived_data_delta.is_fully_consolidated());
        Ok(TxOutcome::DerivedDataDelta(DataDelta::new(
            derived_data_delta,
            soft_violations,
        )))
    }
}

impl Engine for IncrementalEngine {
    fn apply(
        &mut self,
        flir_program: &FlirProgram,
        delta: StoreDelta,
        _read: &impl STReadTxn,
    ) -> Result<TxOutcome, ColnQueryError> {
        self.ongoing_tx = Some(delta.clone());
        self.internal_apply(delta)?;
        Ok(self.interpret_outputs(flir_program)?)
    }
    fn unsafe_apply(
        &mut self,
        flir_program: &FlirProgram,
        delta: StoreDelta,
    ) -> Result<DataDelta, ColnQueryError> {
        self.internal_apply(delta)?;
        Ok(DataDelta::try_from(self.interpret_outputs(flir_program)?)?)
    }
    /// Undoes the last transaction by rolling back every state change caused
    /// by that transaction. Should only fail in exceptional circumstances.
    fn rollback(&mut self) -> Result<(), QueryEngineError> {
        let retracted_delta = if let Some(tx) = self.ongoing_tx.take() {
            tx.retract()
        } else {
            return Ok(());
        };
        self.internal_apply(retracted_delta)?;
        self.discard_outputs();
        Ok(())
    }
    /// Commits the last transaction. Currently, it only forgets what a
    /// rollback would need, but committing may do more in the future, e.g.,
    /// persisting state, which is why it is fallible.
    fn commit(&mut self) -> Result<(), QueryEngineError> {
        self.ongoing_tx = None;
        Ok(())
    }
}
