// SPDX-FileCopyrightText: 2026 Coln contributors
//
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! This module defines the public API of the query engine intended to be mainly
//! used by `coln-store`. See the other module level documentations.

use crate::{
    api::{
        error::ColnQueryError,
        query::FlirProgram,
        transaction::{DataDelta, StoreDelta, TxOutcome},
    },
    error::QueryEngineError,
};
#[cfg(feature = "incremental")]
use crate::{
    api::{
        transaction::{DerivedDataDelta, TableDelta},
        violations::{ViolationsDelta, ViolationsSet},
    },
    error::RuntimeError,
    pipeline::Pipeline,
    relational::{Runtime, TupleValue, expr::SourceId, incremental::DbspRuntime},
};
#[cfg(feature = "incremental")]
use coln_flir_rs::engine::query::QueryTuple;
use coln_flir_rs::{
    engine::{schema_store::SchemaStore, table::STReadTxn},
    ir::{self, FlatRealm},
};
use parking_lot::{ArcMutexGuard, Mutex, RawMutex};
use std::sync::Arc;

pub mod error;
pub mod query;
pub mod transaction;
pub mod violations;

/// The main entrypoint for coln-store as a handle to operate upon.
///
/// The mutable [`Engine`] is behind a lock to enforce at most one
/// [transaction](transaction::Tx) at a time:
/// A [`Pending`](transaction::Pending) transaction holds the
/// lock until it is committed or aborted, and another transaction meanwhile
/// fails with [`ColnQueryError::TxAlreadyOpen`] rather than blocking.
///
/// The immutable [program](FlirProgram) is kept for its metadata which (among
/// other things) says whether a violated law aborts a transaction or merely
/// warns, and what schema to rebuild a [`TableDelta`] by.
/// It doubles as the [`Catalog`](crate::relational::catalog::Catalog)
/// an ad-hoc query is compiled against, which is why it is not behind the
/// engine's lock, as an ad-hoc query does not touch the (incremental) engine.
#[derive(Debug, Clone)]
pub struct ColnQuery {
    flir_program: Arc<FlirProgram>,
    engine: Arc<Mutex<Engine>>,
}

impl ColnQuery {
    /// Lowers the rules of `realm` into the incremental engine, reading every
    /// entity's schema from `schemas`, which must stem from the same `realm`.
    /// A build without the `incremental` feature runs on the batch engine,
    /// which cannot apply transactions yet and refuses them with
    /// [`ColnQueryError::BatchUnavailable`].
    pub fn init(realm: &FlatRealm, schemas: &SchemaStore) -> Result<Self, ColnQueryError> {
        Ok(FlirProgram::from_flat_realm(realm, schemas)
            .map_err(QueryEngineError::from)
            .and_then(Self::with_flir_program)?)
    }
    fn with_flir_program(mut flir_program: FlirProgram) -> Result<Self, QueryEngineError> {
        let engine = Engine::new(&mut flir_program)?;
        Ok(Self {
            flir_program: Arc::new(flir_program),
            engine: Arc::new(Mutex::new(engine)),
        })
    }
    /// Take the engine for one transaction, failing instead of blocking if
    /// another one holds it.
    fn lock(&self) -> Result<EngineGuard, ColnQueryError> {
        self.engine
            .try_lock_arc()
            .ok_or(ColnQueryError::TxAlreadyOpen)
    }
    /// Compile one ad-hoc query and evaluate it on the batch backend.
    ///
    /// The query is a conjunctive query's worth of [`ir::Prop`]s rather than a
    /// whole realm, so it lowers through the same machinery a rule's body does.
    /// What comes back is a [`Snapshot`](crate::relational::batch::Snapshot)
    /// and not a [`Delta`](crate::relational::incremental::dbsp::DbspOutputDelta):
    /// there is no previous state of an ad-hoc query for a delta to be relative to.
    fn adhoc_query(&self, query: Vec<ir::Prop>) -> Result<(), QueryEngineError> {
        // ```ignore
        // pub fn adhoc_query(
        //     &mut self,
        //     query: Vec<ir::Prop>,
        //     source: &dyn RelationSource, <-- This is TBD.
        // ) -> Result<Snapshot, QueryEngineError>
        // ```
        //
        // Adhoc queries need to have a catalog available with both base tables
        // and derived views..
        //
        // It answers for **derived views as well as base tables**. A view's rows
        // already travel back to coln-store as a `DerivedDataDelta`, so coln-store
        // holds them and can serve them like any table — which is what lets an
        // ad-hoc query read one, and is why the trait is not named for tables.
        //
        // That has a consequence for the catalog, and it is the part to settle
        // first. An ad-hoc plan names a view with a `SourceExpr` leaf, because
        // nothing binds it to a host variable the way a rule's statement does — but
        // `impl Catalog for FlirProgram` answers for base tables *only*, deliberately
        // (see its docs). The fix is not to widen that impl, which would let a rule
        // body reference a view as a source and bypass the circuit, but to add a
        // second view of the same program for ad-hoc compilation:
        // `fn adhoc_catalog(&self) -> impl Catalog + '_`, answering from
        // `base_tables` and then from `derived_views`, whose `RuleMeta` already
        // carries the `output_schema` such a leaf needs.
        //
        // Which also means a rule name and a base table name must not collide.
        // `base_table` and `rule_declaration` each reject duplicates within their own
        // map, and nothing checks across the two — harmless while the two namespaces
        // are separate, ambiguous the moment one catalog answers from both.
        todo!("Run adhoc query on batch query engine");
    }
    /// This intended for use during restarts. We already know that the data
    /// we are feeding in fulfills all constraints, so the bookkeeping to
    /// potentially undo a transaction can be skipped.
    ///
    /// # Correctness
    ///
    /// **Never** use this for unchecked inputs, otherwise, constraints may be
    /// violated without notice. If this returns an `Err`, the engine is in
    /// an unrecoverable state and it indicates a genuine bug. [`ColnQuery`]
    /// has to be recreated to recover from this.
    ///
    /// A build without the `incremental` feature returns
    /// [`ColnQueryError::BatchUnavailable`] instead. That is no bug and
    /// changes nothing.
    pub fn unsafe_apply(&self, delta: StoreDelta) -> Result<DataDelta, ColnQueryError> {
        let mut engine = self.lock()?;
        match &mut *engine {
            #[cfg(feature = "incremental")]
            Engine::Incremental(incremental) => {
                incremental.internal_apply(delta)?;
                Ok(DataDelta::try_from(
                    incremental.interpret_outputs(&self.flir_program)?,
                )?)
            }
            Engine::Batch => Err(ColnQueryError::BatchUnavailable),
        }
    }
}

/// Exclusive access to the [`Engine`] which does not borrow the [`ColnQuery`]
/// handle it came from.
type EngineGuard = ArcMutexGuard<RawMutex, Engine>;

/// The state a [transaction](transaction::Tx) mutates: the engine that derives
/// the views and checks the laws.
#[derive(Debug)]
enum Engine {
    /// Maintains the views from each transaction's delta.
    #[cfg(feature = "incremental")]
    Incremental(Box<IncrementalEngine>),
    /// Is to recompute the views from the store on every commit. It cannot
    /// apply a transaction yet and refuses with
    /// [`ColnQueryError::BatchUnavailable`]. A build without the `incremental`
    /// feature, e.g., for WebAssembly, runs on it.
    Batch,
}

impl Engine {
    /// The incremental engine over the rules of `flir_program` if this build
    /// has one, the batch engine otherwise.
    fn new(flir_program: &mut FlirProgram) -> Result<Self, QueryEngineError> {
        #[cfg(feature = "incremental")]
        let engine = Self::Incremental(Box::new(IncrementalEngine::new(flir_program)?));
        #[cfg(not(feature = "incremental"))]
        let engine = Self::Batch;
        Ok(engine)
    }
    /// Executes and applies the transaction given by the updates in `delta`,
    /// remembering it to [`rollback`](Self::rollback) if need be.
    fn apply(
        &mut self,
        flir_program: &FlirProgram,
        delta: StoreDelta,
    ) -> Result<TxOutcome, ColnQueryError> {
        match self {
            #[cfg(feature = "incremental")]
            Self::Incremental(engine) => Ok(engine.apply(flir_program, delta)?),
            Self::Batch => Err(ColnQueryError::BatchUnavailable),
        }
    }
    /// Like [`apply`](Self::apply), but the engine may read the store through
    /// `read` while it applies `delta`.
    fn apply_with_read(
        &mut self,
        flir_program: &FlirProgram,
        delta: StoreDelta,
        read: &impl STReadTxn,
    ) -> Result<TxOutcome, ColnQueryError> {
        match self {
            // Maintains the views from `delta` alone.
            #[cfg(feature = "incremental")]
            Self::Incremental(engine) => Ok(engine.apply(flir_program, delta)?),
            // Is to recompute the views from `read`, which it cannot yet.
            Self::Batch => Err(ColnQueryError::BatchUnavailable),
        }
    }
    /// Undoes the last transaction. Should only fail in exceptional
    /// circumstances.
    fn rollback(&mut self) -> Result<(), QueryEngineError> {
        match self {
            #[cfg(feature = "incremental")]
            Self::Incremental(engine) => engine.rollback(),
            // The batch engine applies no transaction, so there is none to undo.
            Self::Batch => Ok(()),
        }
    }
    /// Commits the last transaction.
    fn commit(&mut self) -> Result<(), QueryEngineError> {
        match self {
            #[cfg(feature = "incremental")]
            Self::Incremental(engine) => engine.commit(),
            Self::Batch => Ok(()),
        }
    }
}

/// The incremental engine, a standing DBSP computation.
#[cfg(feature = "incremental")]
#[derive(Debug)]
struct IncrementalEngine {
    /// The standing incremental computation over every rule declared at init.
    incremental_runtime: DbspRuntime,
    /// If a transaction is currently being applied, this is `Some(StoreDelta)`.
    ongoing_tx: Option<StoreDelta>,
}

#[cfg(feature = "incremental")]
impl IncrementalEngine {
    /// Lowers the rules of `flir_program` into a DBSP circuit.
    fn new(flir_program: &mut FlirProgram) -> Result<Self, QueryEngineError> {
        Ok(Self {
            incremental_runtime: Pipeline::incremental().runtime(flir_program)?,
            ongoing_tx: None,
        })
    }
    /// Executes and applies the transaction given by the updates in `delta`,
    /// remembering it to [`rollback`](Self::rollback) if need be.
    fn apply(
        &mut self,
        flir_program: &FlirProgram,
        delta: StoreDelta,
    ) -> Result<TxOutcome, QueryEngineError> {
        self.ongoing_tx = Some(delta.clone());
        self.internal_apply(delta)?;
        self.interpret_outputs(flir_program)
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

#[cfg(test)]
mod test {
    use super::*;
    use crate::{
        api::transaction::{QueryScalarValue, TableDelta, TryCommitErr, TryCommitOk, Tx, ZRowExt},
        test_utils::{
            self,
            flir::{self, Flir, JsonFlir},
        },
        utils::cli_table::ToCliReport,
        zrow,
    };
    use anyhow::{Error, Result};

    /// [`ColnQuery::init`] with the [`SchemaStore`] built from `realm`, as
    /// coln-store would do.
    fn init(realm: &FlatRealm) -> Result<ColnQuery> {
        let schemas = SchemaStore::try_from(realm)?;
        Ok(ColnQuery::init(realm, &schemas)?)
    }

    fn main_usage() -> Result<(), Error> {
        let flat_realm = FlatRealm {
            tables: vec![],
            definitions: vec![],
            rules: vec![],
        };
        let coln_query = init(&flat_realm)?;

        let mut tx = Tx::empty();
        // You can add deltas for tables until you call try_commit() on the tx.
        tx.insert(std::iter::once(TableDelta::new("SomeTable", [])));

        // If you are ready, try committing the transaction and pass in the handle:
        match tx.try_commit(&coln_query) {
            Ok(TryCommitOk::Pending(pending)) => {
                // To peek at the data (without taking it) for presenting it to
                // the user. You can also take the data out here early using the
                // `take_*` methods but then the `Committed` state does not have
                // it anymore.
                let derived_data_delta = pending.derived_data_delta();
                let soft_violations = pending.soft_violations();
                // Call either commit or abort on `pending`. If commit() isn't
                // called the tx is rolled back upon dropping `pending`!
                let mut committed = pending.commit()?;
                // This is how you can access the results:
                let derived_data_delta = committed.take_derived_data_delta();
                let soft_violations = committed.take_soft_violations();
                // Commit the tx in coln-store, too, and call it a day :)
                //
                // If for some reason you don't want to commit the transaction
                // you should better explicitly call abort() (and deal with
                // the potential error) instead of relying on the fallback
                // mechanism on dropping `pending`.
                // This is how you can call abort:
                // let aborted = pending.abort()?;
            }
            Ok(TryCommitOk::Rejected(mut rejected)) => {
                // A hard constraint has been violated.
                // At this point in time coln-query has already rolled back
                // its internal state.
                // In this arm, coln-store must roll back to keep the two in
                // sync and report back the violations:
                let violations = rejected.take_hard_violations();
            }
            Err(TryCommitErr::TxApplyError(ColnQueryError::TxAlreadyOpen)) => {
                // Another `Tx<Pending>` of this `ColnQuery` (or one of its
                // clones) has neither been committed nor aborted yet.
            }
            // The next two can also be combined, as they share the same error
            // type and should be considered a bug, I guess.
            // Err(TryCommitErr::TxApplyError(err)) | Err(TryCommitErr::RollbackError(err)) => {}
            Err(TryCommitErr::TxApplyError(err)) => {
                // An error while trying to apply the tx.
            }
            Err(TryCommitErr::RollbackError(err)) => {
                // An error during the rollback of the pending tx.
            }
        };

        Ok(())
    }

    fn restart_usage() -> Result<(), Error> {
        let flat_realm = FlatRealm {
            tables: vec![],
            definitions: vec![],
            rules: vec![],
        };
        let coln_query = init(&flat_realm)?;

        // In a previous session all data we feed in here must have gone through
        // the transaction dance shown above. Make sure to feed in the whole DB
        // upon restarting.
        let trusted_history = StoreDelta::empty();

        match coln_query.unsafe_apply(trusted_history) {
            Ok(mut data_delta) => {
                // Update coln-store with the derived delta and report back the
                // delta of soft violations caused by monitored rules.
                let derived_data_delta = data_delta.take_derived_data_delta();
                let soft_violations_delta = data_delta.take_soft_violations();
            }
            Err(err) => {
                // This is bad: If it is an UnsafeApplyError, a hard constraint
                // has been violated but the data should have been checked during
                // a previous run. A query engine error indicates a bug, too.
            }
        };

        Ok(())
    }

    #[test]
    fn graph_flir() -> Result<()> {
        use flir::{Edge, GraphRealm, Vertex};

        let mut driver = Flir::<GraphRealm>::new();
        let flat_realm = driver.load();
        let schemas = SchemaStore::try_from(&flat_realm)?;
        let flir_program = FlirProgram::from_flat_realm(&flat_realm, &schemas)?;
        let coln_query = ColnQuery::with_flir_program(flir_program)?;

        let mut tx0 = Tx::empty();
        let [v0, v1, v2] = [(); 3].map(|()| driver.insert(Vertex::new));
        tx0.insert(driver.next_epoch().into_table_deltas());
        println!("> Tx0\n{}", tx0.to_cli_report()?);
        let mut tx0 = tx0.try_commit(&coln_query)?.expect_pending_and_commit();
        println!("> Tx0\n{}", tx0.to_cli_report()?);
        assert!(tx0.take_derived_data_delta().is_empty());
        assert!(tx0.take_soft_violations().is_empty());

        let mut tx1 = Tx::empty();
        driver.insert(|row_id| Edge::new(row_id, &v0, &v1));
        driver.insert(|row_id| Edge::new(row_id, &v1, &v2));
        tx1.insert(driver.next_epoch().into_table_deltas());
        println!("> Tx1\n{}", tx1.to_cli_report()?);
        let mut tx1 = tx1.try_commit(&coln_query)?.expect_pending_and_commit();
        println!("> Tx1\n{}", tx1.to_cli_report()?);
        let derived_data_delta = tx1.take_derived_data_delta();
        assert_eq!(derived_data_delta.size(), 2);
        assert_eq!(
            derived_data_delta["view.outgoing-edges"],
            [
                zrow!(1 [0_u32, 0_u32, 0_u32, 1_u32, 1_u32, 0_u32]),
                zrow!(1 [0_u32, 1_u32, 0_u32, 2_u32, 1_u32, 1_u32])
            ]
        );
        assert_eq!(
            derived_data_delta["view.incoming-edges"],
            [
                zrow!(1 [0_u32, 1_u32, 0_u32, 0_u32, 1_u32, 0_u32]),
                zrow!(1 [0_u32, 2_u32, 0_u32, 1_u32, 1_u32, 1_u32])
            ]
        );
        assert!(tx1.take_soft_violations().is_empty());

        let mut tx2 = Tx::empty();
        // Just some row ids which haven't been used yet for sure.
        let dangling_row_id_1 = flir::RowId::new(999, 999);
        let dangling_row_id_2 = flir::RowId::new(1000, 1000);
        // Although the vertex does not violate a contraint, this vertex must be
        // rolled back because tx2 is invalid due to the other inserts.
        let v_rollback = driver.insert(Vertex::new);
        driver.insert(|row_id| Edge::new(row_id, &v0, dangling_row_id_1));
        driver.insert(|row_id| Edge::new(row_id, dangling_row_id_1, &v1));
        driver.insert(|row_id| Edge::new(row_id, dangling_row_id_1, dangling_row_id_2));
        tx2.insert(driver.next_epoch().into_table_deltas());
        println!("> Tx2\n{}", tx2.to_cli_report()?);
        let mut tx2 = tx2.try_commit(&coln_query)?.expect_rejected();
        println!("> Tx2\n{}", tx2.to_cli_report()?);
        let violations = tx2.take_hard_violations();
        let violations = violations.into_inner();
        assert_eq!(violations.len(), 1);
        let violation = &violations[0];
        assert_eq!(violation.for_entity(), "root.E.foreignKey");
        assert_eq!(violation.delta().len(), 3);

        let mut tx3 = Tx::empty();
        driver.insert(|row_id| Edge::new(row_id, &v0, &v_rollback));
        tx3.insert(driver.next_epoch().into_table_deltas());
        println!("> Tx3\n{}", tx3.to_cli_report()?);
        let mut tx3 = tx3.try_commit(&coln_query)?.expect_rejected();
        println!("> Tx3\n{}", tx3.to_cli_report()?);
        let violations = tx3.take_hard_violations();
        let violations = violations.into_inner();
        assert_eq!(violations.len(), 1);
        let violation = &violations[0];
        assert_eq!(violation.for_entity(), "root.E.foreignKey");
        assert_eq!(violation.delta().len(), 1);

        Ok(())
    }

    #[test]
    fn triangle_flir() -> Result<()> {
        use flir::{Edge, TriangleRealm, Vertex};

        let mut driver = Flir::<TriangleRealm>::new();
        let coln_query = init(&driver.load())?;

        let mut tx0 = Tx::empty();
        let [v0, v1, v2, v3] = [(); 4].map(|()| driver.insert(Vertex::new));
        driver.insert(|row_id| Edge::new(row_id, &v0, &v1));
        driver.insert(|row_id| Edge::new(row_id, &v1, &v2));
        driver.insert(|row_id| Edge::new(row_id, &v2, &v3));
        tx0.insert(driver.next_epoch().into_table_deltas());
        println!("> Tx0\n{}", tx0.to_cli_report()?);
        let mut tx0 = tx0.try_commit(&coln_query)?.expect_pending_and_commit();
        println!("> Tx0\n{}", tx0.to_cli_report()?);
        assert!(tx0.take_soft_violations().is_empty());
        assert!(tx0.take_derived_data_delta().is_empty());

        let mut tx1 = Tx::empty();
        driver.insert(|row_id| Edge::new(row_id, &v2, &v0));
        driver.insert(|row_id| Edge::new(row_id, &v3, &v0));
        driver.insert(|row_id| Edge::new(row_id, &v3, &v1));
        tx1.insert(driver.next_epoch().into_table_deltas());
        println!("> Tx1\n{}", tx1.to_cli_report()?);
        let mut tx1 = tx1.try_commit(&coln_query)?.expect_pending_and_commit();
        println!("> Tx1\n{}", tx1.to_cli_report()?);
        assert!(tx1.take_soft_violations().is_empty());
        let derived_data_delta = tx1.take_derived_data_delta();
        assert_eq!(derived_data_delta.size(), 1);
        assert_eq!(
            derived_data_delta["view.triangle"],
            [
                zrow!(1 [0_u32, 2_u32, 0_u32, 3_u32, 0_u32, 0_u32, 0_u32, 6_u32, 1_u32, 1_u32, 1_u32, 0_u32]),
                zrow!(1 [0_u32, 3_u32, 0_u32, 0_u32, 0_u32, 1_u32, 1_u32, 1_u32, 0_u32, 4_u32, 1_u32, 2_u32])
            ]
        );

        Ok(())
    }

    #[test]
    fn transitive_closure_flir() -> Result<()> {
        use flir::{Edge, TransitiveClosureRealm, Vertex};

        let mut driver = Flir::<TransitiveClosureRealm>::new();
        let coln_query = init(&driver.load())?;

        let mut tx0 = Tx::empty();
        let [v0, v1, v2, v3] = [(); 4].map(|()| driver.insert(Vertex::new));
        let e1 = driver.insert(|row_id| Edge::new(row_id, &v0, &v1));
        let e2 = driver.insert(|row_id| Edge::new(row_id, &v1, &v2));
        driver.insert(|row_id| Edge::new(row_id, &v2, &v3));
        tx0.insert(driver.next_epoch().into_table_deltas());
        println!("> Tx0\n{}", tx0.to_cli_report()?);
        let mut tx0 = tx0.try_commit(&coln_query)?.expect_pending_and_commit();
        println!("> Tx0\n{}", tx0.to_cli_report()?);
        assert!(tx0.take_soft_violations().is_empty());
        let mut derived_data_table_deltas = tx0.take_derived_data_delta().into_table_deltas();
        assert_eq!(derived_data_table_deltas.len(), 1);
        let trans_closure_delta = derived_data_table_deltas.pop().expect("checked");
        assert_eq!(
            trans_closure_delta.for_entity(),
            "init.trans-closure.connected"
        );
        let (entity, trans_closure_delta) = trans_closure_delta.into_parts();
        assert_eq!(trans_closure_delta.len(), 10);

        let mut tx1 = Tx::empty();
        driver.remove(&e1);
        driver.remove(&e2);
        tx1.insert(driver.next_epoch().into_table_deltas());
        println!("> Tx1\n{}", tx1.to_cli_report()?);
        let mut tx1 = tx1.try_commit(&coln_query)?.expect_pending_and_commit();
        println!("> Tx1\n{}", tx1.to_cli_report()?);
        assert!(tx1.take_soft_violations().is_empty());
        assert_eq!(
            tx1.take_derived_data_delta()
                .into_table_deltas()
                .pop()
                .expect("one delta only")
                .into_parts()
                .1
                .len(),
            5
        );

        Ok(())
    }

    /// A derived row of `weight` over the `rows` it references, in column
    /// order: a view row has no row id of its own.
    fn derived_row(weight: i64, rows: &[&dyn flir::Entity]) -> ZRowExt {
        let tuple: QueryTuple = rows
            .iter()
            .flat_map(|row| {
                let row_id = row.row_id();
                [
                    QueryScalarValue::from(row_id.hash()),
                    QueryScalarValue::from(row_id.ctr()),
                ]
            })
            .collect();
        ZRowExt::new(weight, tuple).expect("non-zero zweight")
    }

    #[test]
    fn bipartite_trans_closure_flir() -> Result<()> {
        use flir::{BipartiteGraphRealm, Blue, BlueRed, Red, RedBlue};

        let mut driver = Flir::<BipartiteGraphRealm>::new();
        let coln_query = init(&driver.load())?;

        // An alternating chain r0 → b0 → r1 → b1 → r2 → b2. `red-red` connects
        // two red nodes through a `blue-blue` connection, and vice versa, so
        // `red-red(r0, r2)` needs `blue-blue(b0, b1)`, which needs
        // `red-red(r1, r1)`: the iteration goes around both predicates.
        let mut tx0 = Tx::empty();
        let [r0, r1, r2] = [(); 3].map(|()| driver.insert(Red::new));
        let [b0, b1, b2] = [(); 3].map(|()| driver.insert(Blue::new));
        driver.insert(|row_id| RedBlue::new(row_id, &r0, &b0));
        let b0_r1 = driver.insert(|row_id| BlueRed::new(row_id, &b0, &r1));
        driver.insert(|row_id| RedBlue::new(row_id, &r1, &b1));
        driver.insert(|row_id| BlueRed::new(row_id, &b1, &r2));
        driver.insert(|row_id| RedBlue::new(row_id, &r2, &b2));
        tx0.insert(driver.next_epoch().into_table_deltas());
        let mut tx0 = tx0.try_commit(&coln_query)?.expect_pending_and_commit();
        println!("> Tx0\n{}", tx0.to_cli_report()?);
        assert!(tx0.take_soft_violations().is_empty());
        let derived = tx0.take_derived_data_delta();
        assert_eq!(
            derived["init.connection-info.red-red"],
            [
                derived_row(1, &[&r0, &r0]),
                derived_row(1, &[&r1, &r1]),
                derived_row(1, &[&r2, &r2]),
                derived_row(1, &[&r0, &r1]),
                derived_row(1, &[&r1, &r2]),
                derived_row(1, &[&r0, &r2]),
            ]
        );
        assert_eq!(
            derived["init.connection-info.blue-blue"],
            [
                derived_row(1, &[&b0, &b0]),
                derived_row(1, &[&b1, &b1]),
                derived_row(1, &[&b2, &b2]),
                derived_row(1, &[&b0, &b1]),
                derived_row(1, &[&b1, &b2]),
                derived_row(1, &[&b0, &b2]),
            ]
        );

        // Cutting the chain at b0 → r1 retracts everything connecting across
        // the cut, in both predicates.
        let mut tx1 = Tx::empty();
        driver.remove(&b0_r1);
        tx1.insert(driver.next_epoch().into_table_deltas());
        let mut tx1 = tx1.try_commit(&coln_query)?.expect_pending_and_commit();
        println!("> Tx1\n{}", tx1.to_cli_report()?);
        assert!(tx1.take_soft_violations().is_empty());
        let derived = tx1.take_derived_data_delta();
        assert_eq!(
            derived["init.connection-info.red-red"],
            [derived_row(-1, &[&r0, &r1]), derived_row(-1, &[&r0, &r2])]
        );
        assert_eq!(
            derived["init.connection-info.blue-blue"],
            [derived_row(-1, &[&b0, &b1]), derived_row(-1, &[&b0, &b2])]
        );

        Ok(())
    }

    #[test]
    fn bipartite_graph_over_flir() -> Result<()> {
        use flir::{
            BipartiteGraphOverRealm, Blue, BlueOver, BlueRedOver, Red, RedBlueOver, RedOver,
        };

        let mut driver = Flir::<BipartiteGraphOverRealm>::new();
        let coln_query = init(&driver.load())?;

        // r0 → b0 → r1 over annotated nodes. The mutually recursive pair is
        // seeded only by lifting the reflexive `red-red` and `blue-blue` and
        // by its own reflexive rules, which both derive the same rows.
        let mut tx0 = Tx::empty();
        let [r0, r1] = [(); 2].map(|()| driver.insert(Red::new));
        let b0 = driver.insert(Blue::new);
        let x0 = driver.insert(|row_id| RedOver::new(row_id, &r0));
        let x1 = driver.insert(|row_id| RedOver::new(row_id, &r1));
        let y0 = driver.insert(|row_id| BlueOver::new(row_id, &b0));
        driver.insert(|row_id| RedBlueOver::new(row_id, &r0, &x0, &b0, &y0));
        let b0_r1 = driver.insert(|row_id| BlueRedOver::new(row_id, &b0, &y0, &r1, &x1));
        tx0.insert(driver.next_epoch().into_table_deltas());
        let mut tx0 = tx0.try_commit(&coln_query)?.expect_pending_and_commit();
        println!("> Tx0\n{}", tx0.to_cli_report()?);
        assert!(tx0.take_soft_violations().is_empty());
        let derived = tx0.take_derived_data_delta();
        // The reflexive rows have two derivations each, `lift` and `refl`, but
        // a predicate with several rules is a set, so each is reported once.
        assert_eq!(
            derived["init.connection-info.red-red-over"],
            [
                derived_row(1, &[&r0, &x0, &r0, &x0]),
                derived_row(1, &[&r0, &x0, &r1, &x1]),
                derived_row(1, &[&r1, &x1, &r1, &x1]),
            ]
        );
        assert_eq!(
            derived["init.connection-info.blue-blue-over"],
            [derived_row(1, &[&b0, &y0, &b0, &y0])]
        );

        let mut tx1 = Tx::empty();
        driver.remove(&b0_r1);
        tx1.insert(driver.next_epoch().into_table_deltas());
        let mut tx1 = tx1.try_commit(&coln_query)?.expect_pending_and_commit();
        println!("> Tx1\n{}", tx1.to_cli_report()?);
        let derived = tx1.take_derived_data_delta();
        assert_eq!(derived.size(), 1);
        assert_eq!(
            derived["init.connection-info.red-red-over"],
            [derived_row(-1, &[&r0, &x0, &r1, &x1])]
        );

        Ok(())
    }

    #[test]
    fn analysis_flir_without_base_case_is_rejected() {
        // Every rule of the component of `points-to` and `points-to-field`
        // reads one of the two, so nothing seeds their fixed point.
        let error = init(&flir::AnalysisRealm::load())
            .expect_err("a component without a base case is rejected");
        let error = format!("{error:#}");
        assert!(
            error.contains(
                "component {'init.analysis.points-to', 'init.analysis.points-to-field'} \
                 has no base case"
            ),
            "{error}"
        );
    }

    /// One transaction to break a monitored rule, one to repair it. The point of
    /// the pair is the *second* one: it changes the monitored violations without
    /// introducing any, which is the only case where the delta a monitored sink
    /// reports and the set of violations that exist come apart.
    #[test]
    fn a_transaction_repairing_a_monitored_violation_reports_it_as_resolved() -> Result<()> {
        use test_utils::monitored_flir::{self as monitored, PERMITTED, RULE, TABLE};

        let coln_query = init(&monitored::realm())?;
        // `PERMITTED` is the only value of `a` the rule tolerates, so this row
        // violates it and no other.
        let offending = monitored::row(0, 0, PERMITTED + 1);
        let tx_with = |zweight| {
            let mut tx = Tx::empty();
            tx.insert(Some(TableDelta::new(
                TABLE,
                [ZRowExt::new(zweight, offending.clone()).expect("non-zero zweight")],
            )));
            tx
        };

        // Inserting it makes the violation appear. Monitored, so the transaction
        // still commits.
        let mut committed = tx_with(1)
            .try_commit(&coln_query)?
            .expect_pending_and_commit();
        let appeared = committed.take_soft_violations();
        assert_eq!(
            appeared
                .iter()
                .map(|delta| delta.for_entity())
                .collect::<Vec<_>>(),
            vec![RULE],
            "the monitored rule must report on its own sink"
        );
        assert!(
            appeared
                .iter()
                .all(|table| table.iter().all(ZRowExt::is_assertion)),
            "a violation that appeared is asserted, not retracted: {appeared}"
        );

        // Retracting the same row repairs it.
        let mut committed = tx_with(-1)
            .try_commit(&coln_query)?
            .expect_pending_and_commit();
        let resolved = committed.take_soft_violations();
        assert_eq!(
            resolved
                .iter()
                .map(|delta| delta.for_entity())
                .collect::<Vec<_>>(),
            vec![RULE],
            "the monitored rule must report on its own sink and a retraction of \
            a monitored violation must not be swallowed"
        );
        assert!(
            resolved
                .iter()
                .all(|table| table.iter().all(ZRowExt::is_retraction)),
            "repairing a violation must not read as introducing one: {resolved}"
        );

        Ok(())
    }

    /// `∀x. t(x) ⇒ ∃y. u(y)`: the consequent shares no variable with the
    /// antecedent, so it holds or fails as a whole. Every row of `t` violates
    /// the rule for as long as `u` is empty, and none does once it is not.
    ///
    /// `y` is the consequent's own, so a violation carries `x` only: there is
    /// no `y` that a violation could name.
    #[test]
    fn a_consequent_sharing_no_variable_holds_or_fails_as_a_whole() -> Result<()> {
        use test_utils::{flir_builders as flir, monitored_flir::row};
        let realm = coln_flir_rs::ir::FlatRealm {
            tables: ["t", "u"]
                .map(|name| flir::table_entry(name, vec![("a", flir::builtin_int())]))
                .into(),
            definitions: vec![],
            rules: vec![flir::rule_entry(
                "m",
                coln_flir_rs::ir::RuleVariant::Monitored,
                [("x", flir::builtin_int()), ("y", flir::builtin_int())],
                flir::atom_props(vec![flir::atom("t", None, vec![(0, flir::var_term(0))])]),
                flir::atom_props(vec![flir::atom("u", None, vec![(0, flir::var_term(1))])]),
            )],
        };
        let coln_query = init(&realm)?;
        let insert = |table, row| {
            let mut tx = Tx::empty();
            tx.insert(Some(TableDelta::new(
                table,
                [ZRowExt::new(1, row).expect("non-zero zweight")],
            )));
            tx
        };

        let mut committed = insert("t", row(0, 0, 7))
            .try_commit(&coln_query)?
            .expect_pending_and_commit();
        assert_eq!(
            committed.take_soft_violations().into_inner(),
            vec![TableDelta::new("m", [zrow!(1[7_i32])])],
            "with `u` empty, the row of `t` violates the rule"
        );

        let mut committed = insert("u", row(0, 1, 8))
            .try_commit(&coln_query)?
            .expect_pending_and_commit();
        assert_eq!(
            committed.take_soft_violations().into_inner(),
            vec![TableDelta::new("m", [zrow!(-1[7_i32])])],
            "a row of `u`, whichever, resolves the violation"
        );

        Ok(())
    }
}
