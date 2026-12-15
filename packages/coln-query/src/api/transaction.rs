// SPDX-FileCopyrightText: 2026 Coln contributors
//
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Data structures used to define an interface for a database [Transaction](Tx).
//! A transaction can be in exactly one state of [Prepare], [Pending],
//! [Committed], [Aborted], [Rejected].
//!
//! Key data structures for passing deltas of row-oriented data are [ZRowExt],
//! [TableDelta], [StoreDelta], and [DerivedDataDelta]. A [transaction](Tx) is
//! processed by a [`ColnQuery`].

use crate::{
    api::{
        ColnQuery, Engine, EngineGuard,
        error::{ColnQueryError, UnsafeApplyError},
        query::FlirProgram,
        violations::{ViolationsDelta, ViolationsSet},
    },
    relational::TupleValue,
    scalarial::ScalarTypedValue,
    utils::cli_table::{
        Cell, CellStruct, CliReport, CliTableHeader, CliTableRow, Justify, PositionalHeader,
        ToCliReport, ZWeightedHeader,
    },
};
use coln_flir_rs::engine::{delta::Consolidated, table::STReadTxn};
pub use coln_flir_rs::engine::{
    delta::{
        PartialConsolidated, StoreDelta as StoreDeltaLib, TableDelta as TableDeltaLib, ZRow,
        ZWeight,
    },
    query::{QueryScalarValue, QueryTuple},
};
use std::{io, iter};

impl From<QueryScalarValue> for ScalarTypedValue {
    fn from(value: QueryScalarValue) -> Self {
        match value {
            QueryScalarValue::U64(value) => ScalarTypedValue::U64(value),
            QueryScalarValue::U32(value) => ScalarTypedValue::U32(value),
            QueryScalarValue::I64(value) => ScalarTypedValue::I64(value),
            QueryScalarValue::I32(value) => ScalarTypedValue::I32(value),
            QueryScalarValue::String(value) => ScalarTypedValue::String(value),
        }
    }
}

impl From<ScalarTypedValue> for QueryScalarValue {
    fn from(value: ScalarTypedValue) -> Self {
        match value {
            ScalarTypedValue::String(value) => QueryScalarValue::String(value),
            ScalarTypedValue::U64(value) => QueryScalarValue::U64(value),
            ScalarTypedValue::U32(value) => QueryScalarValue::U32(value),
            ScalarTypedValue::I64(value) => QueryScalarValue::I64(value),
            ScalarTypedValue::I32(value) => QueryScalarValue::I32(value),
            ScalarTypedValue::Bool(_) | ScalarTypedValue::Char(_) | ScalarTypedValue::Null(_) => {
                panic!("Query produced data type which is unsupported by coln")
            }
        }
    }
}

impl From<QueryTuple> for TupleValue {
    fn from(value: QueryTuple) -> Self {
        value.into_iter().map(ScalarTypedValue::from).collect()
    }
}

impl From<TupleValue> for QueryTuple {
    fn from(value: TupleValue) -> Self {
        value.data.into_iter().map(QueryScalarValue::from).collect()
    }
}

/// This is the `ZRow` type coln-query receives and outputs externally, based
/// on the [shared `ZRow` type](ZRow). Its tuple type is [`QueryTuple`].
/// Internally, coln-query uses [`crate::relational::relation::ZRowInt`].
pub type ZRowExt = ZRow<QueryTuple>;

#[cfg(test)]
#[macro_export]
macro_rules! zrow {
    ( $zweight:literal [$($key:expr),* $(,)?]) => {{
        let tuple = [$( QueryScalarValue::from($key) ),*].into_iter().collect::<QueryTuple>();
        ZRowExt::new($zweight, tuple).expect("non-zero zweight")
    }};
}

impl CliTableRow for TupleValue {
    fn as_cli_table_row(&self) -> impl Iterator<Item = CellStruct> + use<> {
        self.data
            .iter()
            .map(|field| {
                let justification = match field {
                    ScalarTypedValue::String(_) => Justify::Left,
                    _ => Justify::Right,
                };
                field.to_string().cell().justify(justification)
            })
            // Collected so that the iterator owns its cells instead of
            // borrowing the row it was built from.
            .collect::<Vec<_>>()
            .into_iter()
    }
}

impl CliTableRow for QueryTuple {
    fn as_cli_table_row(&self) -> impl Iterator<Item = CellStruct> + use<> {
        self.iter()
            .map(|field| {
                let justification = match field {
                    QueryScalarValue::String(_) => Justify::Left,
                    _ => Justify::Right,
                };
                field.to_string().cell().justify(justification)
            })
            // Collected so that the iterator owns its cells instead of
            // borrowing the row it was built from.
            .collect::<Vec<_>>()
            .into_iter()
    }
}

impl<Tuple: CliTableRow> CliTableRow for ZRow<Tuple> {
    /// The `zweight` is prepended to the `row`.
    fn as_cli_table_row(&self) -> impl Iterator<Item = CellStruct> + use<Tuple> {
        iter::once(self.zweight().to_string().cell().justify(Justify::Right))
            .chain(self.tuple().as_cli_table_row())
    }
}

pub type TableDelta = TableDeltaLib<QueryTuple>;

trait TableDeltaExt {
    fn cli_table_header(&self) -> impl CliTableHeader;
}

impl TableDeltaExt for TableDelta {
    /// A base table delta carries no schema, so its columns are numbered by
    /// position, with the arity taken from the first row.
    fn cli_table_header(&self) -> impl CliTableHeader {
        let columns = self.delta().first().map_or(0, |row| row.tuple().arity());
        ZWeightedHeader(PositionalHeader::new(columns))
    }
}

impl ToCliReport for TableDelta {
    fn to_cli_report(&self) -> std::io::Result<CliReport> {
        let mut report = CliReport::untitled();
        report.section(
            self.for_entity().to_string(),
            self.cli_table_header(),
            self.delta(),
        )?;
        Ok(report)
    }
}

/// An update of the EDB, that is, insertions or deletions of base facts.
///
/// Ideally, there is at most one entry per table.
pub type StoreDelta = StoreDeltaLib<PartialConsolidated, QueryTuple>;

/// An update of the IDB, that is, insertions or deletions of derived facts.
pub type DerivedDataDelta<Marker> = StoreDeltaLib<Marker, QueryTuple>;

impl<Marker> ToCliReport for DerivedDataDelta<Marker> {
    fn to_cli_report(&self) -> std::io::Result<CliReport> {
        let mut report = CliReport::new("StoreDelta");
        report.extend(
            self.deltas()
                .iter()
                .map(|delta| delta.to_cli_report())
                .collect::<std::io::Result<Vec<_>>>()?,
        );
        Ok(report)
    }
}

/// The query engine's primary API is a transaction represented as a state
/// machine with the following five states:
///
/// 1. [`Prepare`]: Data can be fed into the base tables (EDPs) in
///    row-oriented format.
/// 2. [`Pending`]: The query processing finished and all hard (enforced)
///    constraints are met. The **caller still has to explicitly call
///    [`commit`](Tx<Pending>::commit) to avoid a rollback**, or can call
///    [`abort`](Tx<Pending>::abort) to rollback the transaction for some
///    reason (maybe an end-user requested an abort).
/// 3. [`Committed`]: The transaction cannot be rolled back anymore and has
///    been committed. Any query results (derived views, monitored constraint
///    violations) can now be obtained.
/// 4. [`Aborted`]: For some reason the caller decided to abort.
///    The query engine's state has been rolled back as if the transaction
///    never happened.
/// 5. [`Rejected`]: The transaction could not commit because of some violations
///    of hard (enforced) constraints. Any state caused by the transaction
///    is already rolled back within the query engine. Any violation can be
///    reported back.
///
/// ```text
/// +------------+
/// |   Prepare  |
/// +------+-----+
///        |
///        | try_commit()
///        | (runs query engine and checks hard constraints)
///        |
///        +----------------+
///        |                |
///        met              violated
///        |                |
///        v                v
/// +------------+    +------------+
/// |  Pending   |    |  Rejected  |
/// +------+-----+    +------------+
///        |
///        +----------------+
///        |                |
///        commit()        abort()
///        |                |
///        v                v
/// +------------+    +------------+
/// | Committed  |    |  Aborted   |
/// +------------+    +------------+
/// ```
#[derive(Debug)]
pub struct Tx<State> {
    state: State,
}

/// This is the initial state of a [transaction](Tx) and it is open to receive
/// table deltas.
#[derive(Debug)]
pub struct Prepare {
    delta: StoreDelta,
}

/// The transaction is ready to apply in theory, that is, all _enforced_
/// constraints are met (although some _monitored_ constraints may be violated).
/// Yet, the transaction awaits either an approval or an end user abort. Without
/// an explicit approval, any state change caused by the transaction will be
/// undone.
///
/// It holds [`ColnQuery`]'s engine exclusively until it is committed,
/// aborted, or dropped, so another transaction meanwhile fails with
/// [`ColnQueryError::TxAlreadyOpen`].
#[derive(Debug)]
pub struct Pending {
    guard: RollbackGuard,
    delta: DataDelta,
}

/// Rolls the engine back when dropped, unless it has been
/// [`disarm`](Self::disarm)ed first. This is what makes the API foolproof: a
/// caller who neither commits nor aborts gets the conservative outcome.
///
/// The guard is a field of [`Pending`] rather than [`Pending`] itself carrying
/// the [`Drop`] impl, and that is the whole point of it existing. A type that
/// implements `Drop` cannot be destructured — Rust has to keep it whole to hand
/// it to `drop` — so `commit` and `abort` would have to move each field out from
/// under the destructor by hand, with a `ManuallyDrop` and one `ptr::read` per
/// field. Confining `Drop` to the one field that actually needs it leaves
/// `Pending` an ordinary struct that can be taken apart safely, and adding a
/// field to it costs nothing.
///
/// The engine's lock is released only after the rollback, as the guard's
/// fields drop after its `drop` ran.
struct RollbackGuard {
    engine: EngineGuard,
    armed: bool,
}

/// Implemented by hand, as the lock guard does not implement `Debug`.
impl std::fmt::Debug for RollbackGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RollbackGuard")
            .field("engine", &*self.engine)
            .field("armed", &self.armed)
            .finish()
    }
}

impl RollbackGuard {
    fn armed(engine: EngineGuard) -> Self {
        Self {
            engine,
            armed: true,
        }
    }
    /// The engine, with the guard left armed, so an operation that fails still
    /// rolls back on the way out.
    fn engine(&mut self) -> &mut Engine {
        &mut self.engine
    }
    /// Stop the implicit rollback: from here on dropping the guard does nothing.
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for RollbackGuard {
    fn drop(&mut self) {
        if self.armed {
            // Happens in best-effort manner to avoid panicking in Drop impls.
            // Possibly log the event, though.
            let _ = self.engine.rollback();
        }
    }
}

/// The transaction is done and fully applied to the query engine. No rollback
/// is possible anymore.
#[derive(Debug)]
pub struct Committed {
    delta: DataDelta,
}

/// The transaction is committable in theory, that is, it does _not_ violate any
/// constraint, _but the caller decided to abort regardless_.
/// Any state caused by the transaction is already rolled back.
#[derive(Debug)]
pub struct Aborted {}

/// The transaction _must be_ rejected because some hard (enforced) constraints
/// are violated. Any state caused by the transaction is already rolled back.
#[derive(Debug)]
pub struct Rejected {
    violations: ViolationsSet,
}

/// The outcomes that can happen if updates are applied to the store:
///
/// 1. [`Self::DerivedDataDelta`], if no hard constraints are violated (but
///    possibly soft constraints).
/// 2. [`Self::HardViolationsSet`], if hard constraints are violated.
///
/// We treat hard constraint violations as perfectly normal use and report them
/// back as part of the `Ok` case of a `Result` and reserve the `Err` case
/// for hard engine errors.
///
/// # A set on one arm, a delta on the other
///
/// [`HardViolationsSet`](Self::HardViolationsSet) reports the violations that
/// *exist*. [`DataDelta`](Self::DerivedDataDelta) reports how the monitored
/// violations *changed*. The rows are the same shape either way, which
/// is why they are [two types](super::violations) rather than one.
/// Which of the two a rule's violations carry follows from what the engine
/// does when one occurs:
///
/// A transaction violating an enforced (hard) constraint is rolled back,
/// so the set of those violations is empty after every committed transaction.
/// Whatever the engine reports is therefore measured against nothing,
/// which makes it the whole set.
///
/// A monitored (soft) violation is tolerated and committed, so *that* set
/// accumulates across transactions, and the engine reports it relative to what
/// was already there: a positive [`ZWeight`] is a violation that appeared,
/// a negative one a violation this transaction resolved.
/// Which is the right shape, because the engine does not keep the set
/// (the caller does, and a caller can only maintain one if needed).
/// To know whether any monitored violation is currently outstanding,
/// apply these deltas to your own set and ask *it* by integrating over the
/// respective `zweight`s.
pub enum TxOutcome {
    /// All constraints are met and updates in derived data are communicated
    /// back next to updates in the soft violations produced by monitored rules.
    DerivedDataDelta(DataDelta),
    /// Enforced constraints are violated. The violations, in full, as a set.
    HardViolationsSet(ViolationsSet),
}

#[derive(Debug, Clone)]
pub struct DataDelta {
    derived: DerivedDataDelta<Consolidated>,
    soft_violations: ViolationsDelta,
}

impl DataDelta {
    pub fn new(derived: DerivedDataDelta<Consolidated>, soft_violations: ViolationsDelta) -> Self {
        Self {
            derived,
            soft_violations,
        }
    }
    fn derived_data_delta(&self) -> &DerivedDataDelta<Consolidated> {
        &self.derived
    }
    fn soft_violations(&self) -> &ViolationsDelta {
        &self.soft_violations
    }
    pub fn take_derived_data_delta(&mut self) -> DerivedDataDelta<Consolidated> {
        std::mem::take(&mut self.derived)
    }
    pub fn take_soft_violations(&mut self) -> ViolationsDelta {
        std::mem::take(&mut self.soft_violations)
    }
}

impl TryFrom<TxOutcome> for DataDelta {
    type Error = UnsafeApplyError;

    fn try_from(outcome: TxOutcome) -> Result<Self, Self::Error> {
        match outcome {
            TxOutcome::DerivedDataDelta(delta) => Ok(delta),
            TxOutcome::HardViolationsSet(violations) => Err(UnsafeApplyError { violations }),
        }
    }
}

pub enum TryCommitOk {
    Pending(Tx<Pending>),
    Rejected(Tx<Rejected>),
}

#[cfg(test)]
impl TryCommitOk {
    pub fn expect_pending_and_commit(self) -> Tx<Committed> {
        match self {
            TryCommitOk::Pending(pending) => pending.commit().expect("valid tx"),
            TryCommitOk::Rejected(mut rejected) => {
                panic!(
                    "Expected valid tx but got hard constraint {}",
                    rejected.take_hard_violations()
                )
            }
        }
    }
    pub fn expect_rejected(self) -> Tx<Rejected> {
        match self {
            TryCommitOk::Rejected(rejected) => rejected,
            TryCommitOk::Pending(pending) => {
                panic!("Expected invalid tx but got pending {:?}", pending)
            }
        }
    }
}

#[derive(Debug, Clone)]
pub enum TryCommitErr {
    /// Applying the transaction failed. Either another transaction is still
    /// open ([`ColnQueryError::TxAlreadyOpen`]), which is the caller's to fix,
    /// or this build's batch engine cannot apply transactions yet
    /// ([`ColnQueryError::BatchUnavailable`]), or the engine failed, which
    /// indicates a bug.
    TxApplyError(ColnQueryError),
    /// Rolling back a rejected transaction failed, which indicates a bug.
    RollbackError(ColnQueryError),
}

impl From<TryCommitErr> for anyhow::Error {
    fn from(value: TryCommitErr) -> Self {
        match value {
            TryCommitErr::TxApplyError(err) | TryCommitErr::RollbackError(err) => {
                anyhow::Error::new(err)
            }
        }
    }
}

impl Tx<Prepare> {
    pub fn empty() -> Self {
        Tx {
            state: Prepare {
                delta: StoreDelta::empty(),
            },
        }
    }
    pub fn new(store_delta: impl Into<StoreDelta>) -> Self {
        Tx {
            state: Prepare {
                delta: store_delta.into(),
            },
        }
    }
    /// Convenience method to add data beyond initialization.
    pub fn insert(&mut self, deltas: impl IntoIterator<Item = TableDelta>) {
        self.state.delta.extend(deltas);
    }
    /// Runs the transaction on `query`'s engine and checks the hard
    /// constraints. On success, the returned [`Pending`] transaction holds the
    /// engine until it is committed or aborted; a [`Rejected`] one holds
    /// nothing, as it is rolled back already.
    pub fn try_commit(self, query: &ColnQuery) -> Result<TryCommitOk, TryCommitErr> {
        self.try_commit_by(query, |engine, flir_program, delta| {
            engine.apply(flir_program, delta)
        })
    }
    /// Like [`try_commit`](Self::try_commit), but the engine may read the
    /// store through `read`. It must show the store during this commit: the
    /// base tables with this transaction's rows, and the views without the
    /// rows this commit derives. The incremental engine ignores `read`, as it
    /// maintains the views from the delta alone. The batch engine is to
    /// recompute them from `read` instead.
    ///
    /// `read` is borrowed for this call only. A [`Pending`] transaction does
    /// not keep it.
    pub fn try_commit_with_read(
        self,
        query: &ColnQuery,
        read: &impl STReadTxn,
    ) -> Result<TryCommitOk, TryCommitErr> {
        self.try_commit_by(query, |engine, flir_program, delta| {
            engine.apply_with_read(flir_program, delta, read)
        })
    }
    /// What [`try_commit`](Self::try_commit) and
    /// [`try_commit_with_read`](Self::try_commit_with_read) share: lock the
    /// engine, `apply` the transaction, and roll it back on violations.
    fn try_commit_by(
        self,
        query: &ColnQuery,
        apply: impl FnOnce(&mut Engine, &FlirProgram, StoreDelta) -> Result<TxOutcome, ColnQueryError>,
    ) -> Result<TryCommitOk, TryCommitErr> {
        let mut engine = query.lock().map_err(TryCommitErr::TxApplyError)?;
        match apply(&mut engine, &query.flir_program, self.state.delta)
            .map_err(TryCommitErr::TxApplyError)?
        {
            TxOutcome::DerivedDataDelta(delta) => Ok(TryCommitOk::Pending(Tx {
                state: Pending {
                    guard: RollbackGuard::armed(engine),
                    delta,
                },
            })),
            TxOutcome::HardViolationsSet(violations) => {
                engine
                    .rollback()
                    .map_err(|error| TryCommitErr::RollbackError(error.into()))?;
                Ok(TryCommitOk::Rejected(Tx {
                    state: Rejected { violations },
                }))
            }
        }
    }
}

impl Tx<Pending> {
    pub fn commit(self) -> Result<Tx<Committed>, ColnQueryError> {
        // Plain destructuring: `Pending` has no `Drop` of its own, only its
        // guard field has.
        let Pending { mut guard, delta } = self.state;
        // The guard stays armed across the commit, so a commit that fails is
        // undone when the guard drops on the way out — a half-committed
        // transaction is never left behind. Only a commit that succeeded has
        // nothing left to undo.
        guard.engine().commit()?;
        guard.disarm();
        Ok(Tx {
            state: Committed { delta },
        })
    }
    pub fn abort(self) -> Result<Tx<Aborted>, ColnQueryError> {
        // The two deltas are simply dropped here, as an aborted transaction has
        // no results to report.
        let Pending { mut guard, .. } = self.state;
        // Disarmed *before* the rollback, unlike [`commit`](Self::commit) above:
        // the guard's own job is to roll back, so leaving it armed here would
        // only retry — inside a destructor, and with the error already reported —
        // an operation that just failed.
        guard.disarm();
        guard.engine().rollback()?;
        Ok(Tx { state: Aborted {} })
    }
}

impl Tx<Pending> {
    pub fn derived_data_delta(&self) -> &DerivedDataDelta<Consolidated> {
        self.state.delta.derived_data_delta()
    }
    pub fn soft_violations(&self) -> &ViolationsDelta {
        self.state.delta.soft_violations()
    }
    /// Takes the derived data delta caused by this transaction.
    ///
    /// Note that the data is then also gone in the [`Committed`] state.
    pub fn take_derived_data_delta(&mut self) -> DerivedDataDelta<Consolidated> {
        self.state.delta.take_derived_data_delta()
    }
    /// Takes the soft violations caused by this transaction.
    ///
    /// Note that the data is then also gone in the [`Committed`] state.
    pub fn take_soft_violations(&mut self) -> ViolationsDelta {
        self.state.delta.take_soft_violations()
    }
}

impl Tx<Committed> {
    /// Takes the derived data delta caused by this transaction.
    pub fn take_derived_data_delta(&mut self) -> DerivedDataDelta<Consolidated> {
        self.state.delta.take_derived_data_delta()
    }
    /// Takes the soft violations caused by this transaction.
    pub fn take_soft_violations(&mut self) -> ViolationsDelta {
        self.state.delta.take_soft_violations()
    }
}

impl Tx<Rejected> {
    pub fn take_hard_violations(&mut self) -> ViolationsSet {
        std::mem::take(&mut self.state.violations)
    }
}

impl<State: ToCliReport> ToCliReport for Tx<State> {
    /// [`Tx`] deliberately does not implement `Display` because pretty printing
    /// as a table may cause an error, and `Display`'s `fmt` should be kept
    /// error-free. Hence, use the `Display` of the resulting [`CliReport`]
    /// instead.
    fn to_cli_report(&self) -> io::Result<CliReport> {
        self.state.to_cli_report()
    }
}

impl ToCliReport for Prepare {
    fn to_cli_report(&self) -> io::Result<CliReport> {
        let mut report = CliReport::new("Prepare");
        report.nest(self.delta.to_cli_report()?);
        Ok(report)
    }
}

impl ToCliReport for Pending {
    fn to_cli_report(&self) -> io::Result<CliReport> {
        let mut report = CliReport::new("Pending");
        report.nest(self.delta.to_cli_report()?);
        Ok(report)
    }
}

impl ToCliReport for Committed {
    fn to_cli_report(&self) -> io::Result<CliReport> {
        let mut report = CliReport::new("Committed");
        report.nest(self.delta.to_cli_report()?);
        Ok(report)
    }
}

impl ToCliReport for Rejected {
    fn to_cli_report(&self) -> io::Result<CliReport> {
        let mut report = CliReport::new("Rejected");
        report.nest(self.violations.to_cli_report()?);
        Ok(report)
    }
}

impl ToCliReport for DataDelta {
    fn to_cli_report(&self) -> io::Result<CliReport> {
        let mut report = CliReport::untitled();
        report.nest(self.derived.to_cli_report()?);
        report.nest(self.soft_violations.to_cli_report()?);
        Ok(report)
    }
}
