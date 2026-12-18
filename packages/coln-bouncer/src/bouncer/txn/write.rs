// SPDX-FileCopyrightText: 2026 Coln contributors
//
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Write transactions: local operations are staged, validated by coln-query and
//! tentatively applied to coln-store, then committed or aborted in both.

use coln_flir_rs::{
    engine::public::{PublicDerivedDataDelta, PublicRowId, PublicViolations},
    engine::{
        delta::{Consolidated, PartialConsolidated, StoreDelta},
        packed::StoreTuple,
        query::QueryTuple,
        tx::{TxRowId, TxTuple},
    },
    hash::CommitHash,
    ir,
};
use coln_query::api::{
    ColnQuery,
    error::ColnQueryError,
    transaction::{self as query_tx, TryCommitErr, TryCommitOk, Tx},
    violations::{Interpretation, Violations},
};
use coln_store::store::{
    IdLookup, ReadView, Store, WriteTxn as StoreWriteTxn,
    commit::{CommitBatch, Unprepared},
    txn::{self as store_txn, ReadTxnable},
};

use super::read::{sealed::StoreView, unpack_tuple};
use crate::{
    bouncer::{Bouncer, ReadTxnable as _},
    error::{BouncerError, UserError},
};

// Txn states
pub trait TxnState {}

/// Operations are queued; neither the store nor the query engine has seen them.
pub struct Prepare {
    store: StoreWriteTxn<store_txn::Prepare>,
    /// A handle of its own rather than a borrow of the bouncer's, so that the
    /// transaction is `'static`. The engine is locked only on `try_commit`.
    query: ColnQuery,
}

/// Hard constraints are met and both engines hold tentative state that is
/// rolled back unless committed.
pub struct Pending {
    // Each field rolls back its own engine when dropped, so dropping `Pending`
    // undoes the transaction without a `Drop` impl here.
    store: StoreWriteTxn<store_txn::Pending>,
    query: Tx<query_tx::Pending>,
    derived_data_delta: PublicDerivedDataDelta,
    monitored_violations: PublicViolations,
}

/// Accepted by both engines.
pub struct Committed {
    cmt_hash: CommitHash,
    derived_data_delta: PublicDerivedDataDelta,
    monitored_violations: PublicViolations,
}

/// Discarded; neither engine retains any of its changes.
pub struct Aborted;

impl TxnState for Prepare {}
impl TxnState for Pending {}
impl TxnState for Committed {}
impl TxnState for Aborted {}

/// coln-bouncer implements the following state machine for (write) transactions
/// (as are coln-store and coln-query):
///
/// ```text
///                        Bouncer::begin_write()
///                                  │
///                                  ▼
///                   ┌──────────────────────────────┐
///                   │           Prepare            │
///                   └──────────────────────────────┘
///                                  │
///                                  │ try_commit() -> Ok(_)
///                                  ▼
///                   ┌──────────────────────────────┐
///                   │           Pending            │
///                   └──────────────────────────────┘
///                          │                │
///                 commit() │                │ abort()
///                          ▼                ▼
///                   ┌─────────────┐  ┌─────────────┐
///                   │  Committed  │  │   Aborted   │
///                   └─────────────┘  └─────────────┘
/// ```
///
/// - `Prepare` queues operations with `add`; `read` sees committed data only.
///   at this stage no data is applied, they are just buffered, and cannot be read
///   through the read APIs
/// - `try_commit` applies the operations tentatively to the store and runs them
///   through the query engine. A hard constraint violation, or any store
///   error, returns `Err` and leaves both engines unchanged.
/// - `Pending` holds the store's write lock and the query engine's rollback.
///   `read` sees the tentative base and derived data.
/// - `commit` commits the query engine and the store. `abort` rolls both back.
/// - Dropping `Prepare` discards queued operations. Dropping `Pending` rolls
///   both engines back, just like `abort`.
pub struct WriteTxn<S: TxnState> {
    state: S,
}

/// Applies incoming commits, validating and accepting each one independently.
pub struct ImportTxn<'a> {
    store: &'a Store,
    query: &'a ColnQuery,
}

impl Bouncer {
    #[must_use = "a write transaction must be committed or explicitly discarded"]
    pub fn begin_write(&self) -> WriteTxn<Prepare> {
        WriteTxn {
            state: Prepare {
                store: self.store.begin_write(),
                query: self.query.clone(),
            },
        }
    }

    pub fn begin_import(&self) -> ImportTxn<'_> {
        ImportTxn {
            store: &self.store,
            query: &self.query,
        }
    }
}

/// Reads see committed data, excluding this transaction's queued operations.
impl StoreView for WriteTxn<Prepare> {
    fn store_view(&self) -> ReadView<'_> {
        self.state.store.read()
    }
}

/// Reads see tentative base and derived data, including this transaction's operations.
impl StoreView for WriteTxn<Pending> {
    fn store_view(&self) -> ReadView<'_> {
        self.state.store.read()
    }
}

impl WriteTxn<Prepare> {
    /// Queues a row of `values` for `table`, in the order of the columns of
    /// its [insertable](coln_flir_rs::engine::schema_store::SchemaStore::insertable)
    /// schema. Returns an error if `table` is not insertable, e.g., because
    /// it is a derived view, whose rows are derived rather than inserted.
    pub fn add(
        &mut self,
        table: &ir::Path,
        values: impl Into<TxTuple>,
    ) -> Result<TxRowId, BouncerError> {
        if self.schemas().insertable(table).is_none() {
            return Err(UserError::NotInsertable(table.clone()).into());
        }
        Ok(self.state.store.add(table, values)?)
    }

    #[must_use = "a pending transaction rolls back unless committed"]
    pub fn try_commit(self) -> Result<WriteTxn<Pending>, BouncerError> {
        let Prepare { store, query } = self.state;
        let mut store = store.try_commit()?;
        let delta = store.store_delta();
        // On `Err`, `store` drops here and rolls back its tentative changes.
        let (mut pending_query_tx, num_ops) = validate_and_derive(&query, &store, delta)?;
        let hash = store.prepared_hash();
        let monitored_violations =
            violations_to_public(&store, pending_query_tx.take_soft_violations());
        let derived_data_delta = pending_query_tx.take_derived_data_delta();
        let derived_data_delta =
            query_delta_to_store_delta(&store, derived_data_delta, hash, num_ops);
        // We must clone here because coln-store consumes the packed tuples
        // while the user gets their public form. Unpacking works before
        // applying because `query_to_store` already packed this commit's hash.
        let public_derived_data_delta =
            store_delta_to_public_delta(&store.read(), derived_data_delta.clone());
        store
            .apply_derived_view(derived_data_delta)
            .expect("applying derived data from coln-query should not fail");
        Ok(WriteTxn {
            state: Pending {
                store,
                query: pending_query_tx,
                derived_data_delta: public_derived_data_delta,
                monitored_violations,
            },
        })
    }

    /// Convenience for `try_commit()?.commit()`.
    pub fn commit(self) -> Result<WriteTxn<Committed>, BouncerError> {
        self.try_commit()?.commit()
    }

    /// Discard this transaction without applying its queued operations.
    pub fn abort(self) -> WriteTxn<Aborted> {
        WriteTxn { state: Aborted }
    }
}

impl WriteTxn<Pending> {
    /// The hash this transaction will be committed under, e.g. for promoting
    /// its row ids before committing.
    pub fn prepared_hash(&self) -> CommitHash {
        self.state.store.prepared_hash()
    }

    pub fn derived_data_delta(&self) -> &PublicDerivedDataDelta {
        &self.state.derived_data_delta
    }

    pub fn monitored_violations(&self) -> &PublicViolations {
        &self.state.monitored_violations
    }

    pub fn commit(self) -> Result<WriteTxn<Committed>, BouncerError> {
        let Pending {
            store,
            query,
            derived_data_delta,
            monitored_violations,
        } = self.state;
        // coln-query commits first because it is the only fallible step. If it
        // fails, it rolls itself back and `store` rolls back when dropped.
        let _ = query.commit()?;
        let cmt_hash = store.commit().commit_hash();
        Ok(WriteTxn {
            state: Committed {
                cmt_hash,
                derived_data_delta,
                monitored_violations,
            },
        })
    }

    pub fn abort(self) -> WriteTxn<Aborted> {
        let Pending { store, query, .. } = self.state;
        if let Err(error) = query.abort() {
            panic!("coln query encounters unrecoverable error: {error}")
        }
        store.abort();
        WriteTxn { state: Aborted }
    }
}

impl WriteTxn<Committed> {
    pub fn cmt_hash(&self) -> CommitHash {
        self.state.cmt_hash
    }

    pub fn derived_data_delta(&self) -> &PublicDerivedDataDelta {
        &self.state.derived_data_delta
    }

    pub fn monitored_violations(&self) -> &PublicViolations {
        &self.state.monitored_violations
    }

    // TODO return all monitored constraints, maybe?
}

impl ImportTxn<'_> {
    /// Apply each ready commit independently. Earlier accepted commits remain
    /// applied if a later commit is rejected; blocked descendants remain pending.
    pub fn apply_chunk_bytes(
        self,
        bytes: impl IntoIterator<Item = Vec<u8>>,
    ) -> Result<Vec<PublicViolations>, BouncerError> {
        let batch = self.store.prepare_commit_bytes(bytes)?;
        self.apply_batch(batch)
    }

    pub(crate) fn apply_batch(
        self,
        mut batch: CommitBatch<Unprepared>,
    ) -> Result<Vec<PublicViolations>, BouncerError> {
        let mut reports = Vec::new();
        while batch.has_ready() {
            let mut prepared = batch.prepare_next()?.expect("ready commit");
            let hash = prepared.prepared_hash();
            let delta = prepared.store_delta();
            let validated = validate_and_derive(self.query, &prepared, delta)
                .and_then(|(pending, num_ops)| Ok((pending.commit()?, num_ops)));
            let (mut committed, num_ops) = match validated {
                Ok(validated) => validated,
                Err(error) => {
                    prepared.reject_prepared();
                    return Err(error);
                }
            };
            let derived = query_delta_to_store_delta(
                &prepared,
                committed.take_derived_data_delta(),
                hash,
                num_ops,
            );
            prepared
                .apply_derived_view(derived)
                .expect("applying derived data from coln-query should not fail");
            reports.push(violations_to_public(
                &prepared,
                committed.take_soft_violations(),
            ));
            batch = prepared.accept_prepared();
        }
        Ok(reports)
    }
}

/// Run the given `delta` through coln-query, returning its [`Tx`] kind in
/// [pending state](query_tx::Pending) on success next to the number of applied
/// base operations. The latter is used to number derived rows.
///
/// `read` has to see the commit `delta` stems from. Hard violations may
/// reference the commit's own rows, whose row ids only `read` can unpack. The
/// batch engine (a build without `incremental`) will also read the store
/// through it to recompute the views.
fn validate_and_derive(
    coln_query: &ColnQuery,
    read: &impl ReadTxnable,
    delta: StoreDelta<PartialConsolidated, StoreTuple>,
) -> Result<(Tx<query_tx::Pending>, u32), BouncerError> {
    // Derived row ids follow every base operation, including multiple rows in
    // the same table delta.
    let num_ops = delta
        .deltas()
        .iter()
        .map(|td| td.delta().len())
        .sum::<usize>() as u32;
    let tx = Tx::new(delta.map(|td| td.map(QueryTuple::from)));
    // Lent for this call only: the view ends before derived rows are applied.
    let view = read.read();
    match tx.try_commit_with_read(coln_query, &view) {
        Ok(TryCommitOk::Pending(pending)) => Ok((pending, num_ops)),
        Ok(TryCommitOk::Rejected(mut rejected)) => Err(BouncerError::Law(violations_to_public(
            read,
            rejected.take_hard_violations(),
        ))),
        // Not an engine bug, so no panic: another transaction still holds the
        // engine, or the batch engine cannot apply transactions yet.
        Err(TryCommitErr::TxApplyError(
            error @ (ColnQueryError::TxAlreadyOpen | ColnQueryError::BatchUnavailable),
        )) => Err(error.into()),
        Err(TryCommitErr::TxApplyError(error) | TryCommitErr::RollbackError(error)) => {
            panic!("coln query encounters unrecoverable error: {error}")
        }
    }
}

/// Convert a store delta of [`StoreTuple`]s into its public form by unpacking
/// row ids through `view`.
fn store_delta_to_public_delta(
    view: &ReadView<'_>,
    store_delta: StoreDelta<Consolidated, StoreTuple>,
) -> PublicDerivedDataDelta {
    store_delta.map(|td| td.map(|tuple| unpack_tuple(view, tuple)))
}

/// Convert a store delta of [`QueryTuple`]s into a store delta of
/// [`StoreTuple`]s, by the schemas `read` knows each derived view by. Row ids
/// are allocated starting from `num_ops`.
fn query_delta_to_store_delta(
    read: &impl ReadTxnable,
    query_store_delta: StoreDelta<Consolidated, QueryTuple>,
    cmt_hash: CommitHash,
    mut num_ops: u32,
) -> StoreDelta<Consolidated, StoreTuple> {
    let mut id_alloc = || {
        let row_id = PublicRowId {
            commit: cmt_hash,
            counter: num_ops,
        };
        num_ops += 1;
        read.id_lookup()
            .packed(&row_id)
            .expect("hash already packed")
    };
    query_store_delta.map(|td| {
        let schema = read
            .schemas()
            .derived_view(td.for_entity())
            .unwrap_or_else(|| {
                panic!(
                    "coln-query reports delta of '{}', which is no known derived view",
                    td.for_entity()
                )
            });
        td.map(|qt| qt.into_store(schema, &mut id_alloc))
    })
}

/// Convert `violations` into their public form, by the schemas `read` knows
/// each law's violations by, unpacking row ids through `read`.
fn violations_to_public<I: Interpretation>(
    read: &impl ReadTxnable,
    violations: Violations<I>,
) -> PublicViolations {
    StoreDelta::<Consolidated, QueryTuple>::from(violations).map(|td| {
        let law = read.schemas().law(td.for_entity()).unwrap_or_else(|| {
            panic!(
                "coln-query reports violations of '{}', which is no known law",
                td.for_entity()
            )
        });
        td.map(|tuple| {
            tuple.into_public(law.violations(), |id| {
                read.id_lookup()
                    .unpacked(&id)
                    .expect("a violation's row id can be unpacked")
            })
        })
    })
}
