// SPDX-FileCopyrightText: 2026 Coln contributors
//
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Lowers an [`AggregateExpr`] onto DBSP's aggregation operators.
//!
//! One `map_index` turns each row into its group's key and the values of all
//! aggregate arguments. If every aggregate is a Count or a Sum, DBSP's
//! `aggregate_linear_postprocess` then keeps a running total per group (see
//! [`aggregate_linearly`]). Otherwise, one [`Fold`] computes every aggregate
//! of a group in a single pass over the group's rows (see
//! [`aggregate_by_folding`]).
//!
//! # Inputs that are not bags
//!
//! Aggregates are only defined on bags, where every row occurs a positive
//! number of times. A Z-set may also hold a row a negative number of times,
//! e.g., after a [`DifferenceExpr`](crate::relational::expr::DifferenceExpr)
//! whose right side is not contained in its left. Both paths judge a group by
//! its count and its Sums' totals, each weighted and added up over the
//! group's rows (see [`rows_of_group`]):
//!
//! - If the count is at least one, the group has an output row.
//! - If the count and all totals are zero, the group has no output row, as if
//!   it were empty.
//! - Otherwise, that is, if the count is negative, or zero while a total is
//!   not, the aggregation panics.
//!
//! So a group with negative weights goes unnoticed as long as its weights add
//! up like a bag's, e.g., `{a: +2, b: -1}`. An extremum of such a group only
//! considers the rows with a positive weight, after the weights of rows that
//! agree on all aggregate arguments are added up. A group with a count of at
//! least one always has such a row.

use super::super::super::relation::TupleValue;
use super::super::dbsp::{
    DbspRelation, Fold, HasZero, MulByRef, StreamWrapper, UnimplementedSemigroup, ZWeight,
};
use super::super::schema::{DbspTupleContext, StreamSchema, TupleKey};
use crate::{
    error::BuildError,
    host::{InterpreterContext, variable::Environment},
    relational::expr::{Aggregate, AggregateExpr, Extremum},
    scalarial::{RowScalarEngine, ScalarType, ScalarTypedValue},
};
use std::{
    cmp::Ordering,
    ops::{Add, AddAssign},
};

/// The schema and stream of `expr` applied to `relation`.
///
/// The output's key holds the group-by values. Its tuple holds the group-by
/// values followed by the aggregates, because downstream operators read a
/// row's columns from the tuple only.
pub fn aggregate_helper<E: RowScalarEngine>(
    relation: &DbspRelation,
    expr: &AggregateExpr,
    environment: &Environment,
    engine: E,
) -> Result<(StreamSchema, StreamWrapper), BuildError> {
    let schema = relation.schema().aggregate(
        expr.group_by.iter().map(|(name, _)| name.clone()),
        expr.aggregates.iter().map(|(name, _)| name.clone()),
    );

    // Compile each expression once, off the per-tuple hot path.
    let group_by = expr
        .group_by
        .iter()
        .map(|(_, group)| engine.compile(group))
        .collect::<Result<Vec<_>, _>>()?;
    let arguments = expr
        .aggregates
        .iter()
        .flat_map(|(_, aggregate)| aggregate.exprs())
        .map(|argument| engine.compile(argument))
        .collect::<Result<Vec<_>, _>>()?;
    let layouts = Layout::of(expr.aggregates.iter().map(|(_, aggregate)| aggregate));

    let indexed = relation.stream().map_index({
        let tuple_schema = relation.schema().tuple.clone();
        let environment = environment.clone();
        move |(_key, tuple)| {
            let environment = &mut environment.clone();
            let mut ctx = InterpreterContext::new(environment);
            ctx.extend_tuple_ctx(&None, &tuple_schema, tuple);
            let group = TupleKey {
                data: evaluate(&engine, &group_by, &mut ctx),
            };
            let arguments = TupleValue::new(evaluate(&engine, &arguments, &mut ctx));
            (group, arguments)
        }
    });

    let aggregated = if layouts.iter().all(Layout::is_linear) {
        aggregate_linearly(&indexed, layouts)
    } else {
        aggregate_by_folding(&indexed, layouts)
    };

    let rows = aggregated.map_index(|(group, aggregates)| {
        // We have to prepend the DBSP key to the aggregates computed because
        // our engine only exposes the DBSP value.
        let tuple = group.data.iter().chain(&aggregates.data).cloned();
        (group.clone(), TupleValue::new(tuple.collect()))
    });

    Ok((schema, rows))
}

/// Computes all aggregates of a group in one pass over the group's rows. For
/// every group a step changes, DBSP runs the fold again over all of that
/// group's rows, so an update costs time linear in the size of the groups it
/// touches.
fn aggregate_by_folding(indexed: &StreamWrapper, layouts: Vec<Layout>) -> StreamWrapper {
    let fold =
        Fold::<TupleValue, Accumulator, UnimplementedSemigroup<Accumulator>, _, _>::with_output(
            Accumulator::new(&layouts),
            {
                let layouts = layouts.clone();
                move |accumulator: &mut Accumulator, arguments: &TupleValue, weight: ZWeight| {
                    accumulator.step(&layouts, arguments, weight)
                }
            },
            // A fold has to output something for every group it sees. The
            // empty tuple stands for "no row": every aggregation has at least
            // one aggregate, so a real row is never empty.
            move |accumulator: Accumulator| accumulator.finish(&layouts).unwrap_or_default(),
        );
    indexed
        .aggregate(fold)
        .filter(|(_group, aggregates)| !aggregates.data.is_empty())
}

/// [Aggregate::Count] and [Aggregate::Sum] are linear (see
/// [`LinearAccumulator`] for what that means). So DBSP keeps one
/// [`LinearAccumulator`] per group and updates it from a step's changes alone,
/// without reading the group's other rows. Hence, an update costs time linear
/// in the size of the change, as opposed to time linear in the size of the
/// groups it touches as with [aggregate_by_folding], providing a fast-path
/// for purely linear aggregates.
fn aggregate_linearly(indexed: &StreamWrapper, layouts: Vec<Layout>) -> StreamWrapper {
    indexed.aggregate_linear_postprocess(
        {
            let layouts = layouts.clone();
            move |arguments: &TupleValue| LinearAccumulator::of_row(&layouts, arguments)
        },
        move |accumulator: LinearAccumulator| accumulator.finish(&layouts),
    )
}

/// Runs each of `programs` against the row in `ctx`.
fn evaluate<E: RowScalarEngine>(
    engine: &E,
    programs: &[E::Program],
    ctx: &mut InterpreterContext,
) -> Vec<ScalarTypedValue> {
    programs
        .iter()
        .map(|program| {
            ScalarTypedValue::try_from(
                engine
                    .run(program, ctx)
                    .expect("Runtime error while interpreting an aggregation expression"),
            )
            .expect("Type error while interpreting an aggregation expression")
        })
        .collect()
}

/// Where one aggregate finds its arguments in the row the fold sees. That row
/// holds the arguments of all aggregates one after another, in the order of
/// [`AggregateExpr::aggregates`] and [`Aggregate::exprs`].
#[derive(Clone, Copy, Debug)]
enum Layout {
    Count,
    Sum {
        at: usize,
        result: ScalarType,
    },
    /// The arguments are `by` and, for an arg-extremum, `witness` right after.
    Extremum {
        direction: Extremum,
        at: usize,
        len: usize,
    },
}

impl Layout {
    fn of<'a>(aggregates: impl Iterator<Item = &'a Aggregate>) -> Vec<Self> {
        aggregates
            .scan(0, |at, aggregate| {
                let layout = match aggregate {
                    Aggregate::Count => Layout::Count,
                    Aggregate::Sum { result, .. } => Layout::Sum {
                        at: *at,
                        result: *result,
                    },
                    Aggregate::Extremum(extremum) => Layout::Extremum {
                        direction: extremum.direction,
                        at: *at,
                        len: aggregate.exprs().count(),
                    },
                };
                *at += aggregate.exprs().count();
                Some(layout)
            })
            .collect()
    }

    /// Only [Aggregate::Count] and [Aggregate::Sum] are linear.
    fn is_linear(&self) -> bool {
        matches!(self, Layout::Count | Layout::Sum { .. })
    }
}

#[derive(
    Clone,
    Default,
    Debug,
    Eq,
    PartialEq,
    Ord,
    PartialOrd,
    Hash,
    size_of::SizeOf,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
    feldera_macros::IsNone,
    feldera_macros::OrdRepr,
)]
#[archive_attr(derive(Ord, Eq, PartialEq, PartialOrd))]
enum State {
    /// A count needs no state of its own, see [`Accumulator::count`].
    #[default]
    Count,
    /// The total so far, added up wider than any argument type so that only
    /// the final sum has to fit its result type.
    Sum(i128),
    /// The best `(by)` or `(by, witness)` seen so far.
    Extremum(Option<TupleValue>),
}

/// The running state of one group: its count, and one [`State`] per aggregate
/// in the order of [`AggregateExpr::aggregates`].
#[derive(
    Clone,
    Default,
    Debug,
    Eq,
    PartialEq,
    Ord,
    PartialOrd,
    Hash,
    size_of::SizeOf,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
    feldera_macros::IsNone,
    feldera_macros::OrdRepr,
)]
#[archive_attr(derive(Ord, Eq, PartialEq, PartialOrd))]
struct Accumulator {
    /// The weights of the group's rows, added up. Kept for every aggregation,
    /// not only for one with a Count, to tell whether the group has an output
    /// row (see [`rows_of_group`]).
    count: ZWeight,
    states: Vec<State>,
}

impl Accumulator {
    fn new(layouts: &[Layout]) -> Self {
        let states = layouts
            .iter()
            .map(|layout| match layout {
                Layout::Count => State::Count,
                Layout::Sum { .. } => State::Sum(0),
                Layout::Extremum { .. } => State::Extremum(None),
            })
            .collect();
        Self { count: 0, states }
    }

    /// Takes one tuple of the group's argument values into account. `weight`
    /// is the summed weight of the input rows it came from, and is never zero.
    fn step(&mut self, layouts: &[Layout], arguments: &TupleValue, weight: ZWeight) {
        self.count = self
            .count
            .checked_add(weight)
            .expect("A group's row count overflowed i64");
        for (layout, state) in layouts.iter().zip(&mut self.states) {
            match (layout, state) {
                (Layout::Count, State::Count) => {}
                (Layout::Sum { at, .. }, State::Sum(total)) => {
                    *total = to_i128(&arguments.data[*at])
                        .checked_mul(i128::from(weight))
                        .and_then(|summand| total.checked_add(summand))
                        .expect("A sum's running total overflowed i128");
                }
                (Layout::Extremum { direction, at, len }, State::Extremum(best)) => {
                    let candidate = &arguments.data[*at..*at + *len];
                    // Null orders above every other value, so `max` would
                    // pick it and `min` skip it. How aggregates treat null is
                    // not decided yet, so we fail instead.
                    assert!(
                        !candidate.contains(&ScalarTypedValue::Null(())),
                        "An extremum's arguments must not be null"
                    );
                    // A tuple with a negative weight is not in the group, see
                    // "Inputs that are not bags" in the module docs.
                    if weight < 0 {
                        continue;
                    }
                    let wins = best.as_ref().is_none_or(|best| {
                        let ordering = candidate.cmp(best.data.as_slice());
                        match direction {
                            Extremum::Min => ordering == Ordering::Less,
                            Extremum::Max => ordering == Ordering::Greater,
                        }
                    });
                    if wins {
                        *best = Some(TupleValue::new(candidate.to_vec()));
                    }
                }
                (layout, state) => {
                    unreachable!("State {state:?} was not built for layout {layout:?}")
                }
            }
        }
    }

    /// The aggregates of the group in order, or `None` if the group has no
    /// output row.
    fn finish(self, layouts: &[Layout]) -> Option<TupleValue> {
        let totals = self.states.iter().filter_map(|state| match state {
            State::Sum(total) => Some(*total),
            _ => None,
        });
        let count = rows_of_group(self.count, totals)?;
        let values = layouts
            .iter()
            .zip(self.states)
            .map(|(layout, state)| match (layout, state) {
                (Layout::Count, State::Count) => ScalarTypedValue::U64(count),
                (Layout::Sum { result, .. }, State::Sum(total)) => narrow(total, *result),
                // The yielded value is the witness if there is one and `by`
                // otherwise, so it is the last argument either way.
                (_, State::Extremum(best)) => best
                    .and_then(|mut best| best.data.pop())
                    .expect("A group with a count of at least one has a positive weight"),
                (layout, state) => {
                    unreachable!("State {state:?} was not built for layout {layout:?}")
                }
            });
        Some(TupleValue::new(values.collect()))
    }
}

/// The number of rows of a group, or `None` if the group has no output row,
/// judged by the group's `count` and its Sums' `totals`. See "Inputs that are
/// not bags" in the module docs.
fn rows_of_group(count: ZWeight, mut totals: impl Iterator<Item = i128>) -> Option<u64> {
    const NOT_A_BAG: &str = "Aggregates are only defined on relations where every row \
                             occurs a positive number of times.";
    match count {
        1.. => Some(count.unsigned_abs()),
        0 if totals.all(|total| total == 0) => None,
        0 => panic!(
            "An aggregation's input holds a group whose rows' weights add up to 0, \
             but whose sums do not. {NOT_A_BAG}"
        ),
        _ => panic!(
            "An aggregation's input holds a group whose rows' weights add up to {count}. \
             {NOT_A_BAG}"
        ),
    }
}

/// The running state of a group whose aggregates are all linear: its number
/// of rows and one total per Sum, in the order of [`AggregateExpr::aggregates`].
///
/// **Linearity.** An aggregate function `f` is linear if
/// `f(a + b) = f(a) + f(b)` for all Z-sets `a` and `b`, where `a + b` adds up
/// the weights of each row. It follows that `f` of a Z-set is the sum of `f`
/// of each of its rows, multiplied by the row's weight. So `f` of a group can
/// be kept up to date by adding `f` of each change, and a retraction, whose
/// weight is negative, subtracts. Count (`f` of a row is 1) and Sum (`f` of a
/// row is its argument) are linear. Min and Max are not: after retracting the
/// minimum, the new minimum depends on the remaining rows, which the old
/// minimum says nothing about.
///
/// DBSP multiplies each row's accumulator by the row's weight and adds them
/// up per group. A group whose accumulator is zero has no output row. The
/// count is part of the accumulator so that a group whose sums are all zero
/// still has one.
///
/// Zero is always `{ count: 0, totals: [] }`, because a zero built by
/// [`HasZero::zero`] does not know how many totals there are, and the derived
/// equality has to agree with [`HasZero::is_zero`].
#[derive(
    Clone,
    Default,
    Debug,
    Eq,
    PartialEq,
    Ord,
    PartialOrd,
    Hash,
    size_of::SizeOf,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
    feldera_macros::IsNone,
    feldera_macros::OrdRepr,
)]
#[archive_attr(derive(Ord, Eq, PartialEq, PartialOrd))]
struct LinearAccumulator {
    count: ZWeight,
    totals: Vec<i128>,
}

impl LinearAccumulator {
    /// The accumulator of one row held once.
    fn of_row(layouts: &[Layout], arguments: &TupleValue) -> Self {
        let totals = layouts
            .iter()
            .filter_map(|layout| match layout {
                Layout::Sum { at, .. } => Some(to_i128(&arguments.data[*at])),
                _ => None,
            })
            .collect();
        Self { count: 1, totals }
    }

    /// Brings a zero accumulator into its one form, see [`LinearAccumulator`].
    fn normalized(mut self) -> Self {
        if self.is_zero() {
            self.totals.clear();
        }
        self
    }

    /// The aggregates of a group, in order.
    fn finish(self, layouts: &[Layout]) -> TupleValue {
        let count = rows_of_group(self.count, self.totals.iter().copied())
            .expect("DBSP drops a group whose accumulator is zero");
        let mut totals = self.totals.into_iter();
        let values = layouts.iter().map(|layout| match layout {
            Layout::Count => ScalarTypedValue::U64(count),
            Layout::Sum { result, .. } => {
                narrow(totals.next().expect("One total per sum"), *result)
            }
            Layout::Extremum { .. } => unreachable!("An extremum is not linear"),
        });
        TupleValue::new(values.collect())
    }
}

impl HasZero for LinearAccumulator {
    fn is_zero(&self) -> bool {
        self.count == 0 && self.totals.iter().all(|total| *total == 0)
    }

    fn zero() -> Self {
        Self::default()
    }
}

impl Add for &LinearAccumulator {
    type Output = LinearAccumulator;

    fn add(self, other: Self) -> LinearAccumulator {
        let mut sum = self.clone();
        sum += other;
        sum
    }
}

impl AddAssign<&LinearAccumulator> for LinearAccumulator {
    fn add_assign(&mut self, other: &Self) {
        self.count = self
            .count
            .checked_add(other.count)
            .expect("A group's row count overflowed i64");
        // One side may be zero, which has no totals.
        if self.totals.len() < other.totals.len() {
            self.totals.resize(other.totals.len(), 0);
        }
        for (total, other) in self.totals.iter_mut().zip(&other.totals) {
            *total = total
                .checked_add(*other)
                .expect("A sum's running total overflowed i128");
        }
        if self.is_zero() {
            self.totals.clear();
        }
    }
}

impl MulByRef<ZWeight> for LinearAccumulator {
    type Output = Self;

    fn mul_by_ref(&self, weight: &ZWeight) -> Self {
        Self {
            count: self
                .count
                .checked_mul(*weight)
                .expect("A group's row count overflowed i64"),
            totals: self
                .totals
                .iter()
                .map(|total| {
                    total
                        .checked_mul(i128::from(*weight))
                        .expect("A sum's running total overflowed i128")
                })
                .collect(),
        }
        .normalized()
    }
}

/// Widens a sum's argument for adding it up.
fn to_i128(value: &ScalarTypedValue) -> i128 {
    match value {
        ScalarTypedValue::U64(value) => i128::from(*value),
        ScalarTypedValue::U32(value) => i128::from(*value),
        ScalarTypedValue::I64(value) => i128::from(*value),
        ScalarTypedValue::I32(value) => i128::from(*value),
        other => panic!(
            "A sum's argument has to be an integer, but it is {other} of type {}",
            other.scalar_type()
        ),
    }
}

/// Converts a finished sum to its declared result type.
fn narrow(total: i128, result: ScalarType) -> ScalarTypedValue {
    let narrowed = match result {
        ScalarType::U64 => u64::try_from(total).ok().map(ScalarTypedValue::U64),
        ScalarType::I64 => i64::try_from(total).ok().map(ScalarTypedValue::I64),
        other => panic!("A sum's result type is u64 or i64, but it is declared {other}"),
    };
    narrowed.unwrap_or_else(|| panic!("The sum {total} does not fit its result type {result}"))
}
