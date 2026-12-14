// SPDX-FileCopyrightText: 2026 Coln contributors
//
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Lowers an [`AggregateExpr`] onto DBSP's `aggregate` operator.
//!
//! One `map_index` turns each row into its group's key and the values of all
//! aggregate arguments. One [`Fold`] then computes every aggregate of a group
//! in a single pass over the group's rows. For every group a step changes,
//! DBSP runs the fold again over all of that group's rows, so an update costs
//! time linear in the size of the groups it touches.

use super::super::super::relation::TupleValue;
use super::super::dbsp::{DbspRelation, StreamWrapper, ZWeight};
use super::super::schema::{DbspTupleContext, StreamSchema, TupleKey};
use crate::{
    error::BuildError,
    host::{InterpreterContext, variable::Environment},
    relational::expr::{Aggregate, AggregateExpr, Extremum},
    scalarial::{RowScalarEngine, ScalarType, ScalarTypedValue},
};
use dbsp::{algebra::UnimplementedSemigroup, operator::Fold};
use std::cmp::Ordering;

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

    let fold =
        Fold::<TupleValue, Accumulator, UnimplementedSemigroup<Accumulator>, _, _>::with_output(
            Accumulator::new(&layouts),
            {
                let layouts = layouts.clone();
                move |accumulator: &mut Accumulator, arguments: &TupleValue, weight: ZWeight| {
                    accumulator.step(&layouts, arguments, weight)
                }
            },
            move |accumulator: Accumulator| accumulator.finish(&layouts),
        );

    let aggregated = indexed.aggregate(fold).map_index(|(group, aggregates)| {
        let tuple = group.data.iter().chain(&aggregates.data).cloned();
        (group.clone(), TupleValue::new(tuple.collect()))
    });

    Ok((schema, aggregated))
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
}

/// The running state of every aggregate of one group, one [`State`] per
/// aggregate in the order of [`AggregateExpr::aggregates`].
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
    states: Vec<State>,
}

#[derive(
    Clone,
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
    /// The number of rows seen so far.
    Count(ZWeight),
    /// The total so far, added up wider than any argument type so that only
    /// the final sum has to fit its result type.
    Sum(i128),
    /// The best `(by)` or `(by, witness)` seen so far.
    Extremum(Option<TupleValue>),
}

impl Default for State {
    fn default() -> Self {
        State::Count(0)
    }
}

impl Accumulator {
    fn new(layouts: &[Layout]) -> Self {
        let states = layouts
            .iter()
            .map(|layout| match layout {
                Layout::Count => State::Count(0),
                Layout::Sum { .. } => State::Sum(0),
                Layout::Extremum { .. } => State::Extremum(None),
            })
            .collect();
        Self { states }
    }

    /// Takes one row of the group into account. `weight` is how often the
    /// group holds it.
    fn step(&mut self, layouts: &[Layout], arguments: &TupleValue, weight: ZWeight) {
        // DBSP only passes rows with a non-zero weight. A negative one means
        // the input is not a bag, and no aggregate is defined on it.
        assert!(
            weight > 0,
            "An aggregation's input holds a row {} times. Aggregates are only \
             defined on relations where every row occurs a positive number of times.",
            weight
        );
        for (layout, state) in layouts.iter().zip(&mut self.states) {
            match (layout, state) {
                (Layout::Count, State::Count(count)) => *count += weight,
                (Layout::Sum { at, .. }, State::Sum(total)) => {
                    *total = to_i128(&arguments.data[*at])
                        .checked_mul(i128::from(weight))
                        .and_then(|summand| total.checked_add(summand))
                        .expect("A sum's running total overflowed i128");
                }
                (Layout::Extremum { direction, at, len }, State::Extremum(best)) => {
                    let candidate = &arguments.data[*at..*at + *len];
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

    /// The aggregates of a group with at least one row, in order.
    fn finish(self, layouts: &[Layout]) -> TupleValue {
        let values = layouts
            .iter()
            .zip(self.states)
            .map(|(layout, state)| match (layout, state) {
                (_, State::Count(count)) => {
                    ScalarTypedValue::U64(u64::try_from(count).expect("A count is positive"))
                }
                (Layout::Sum { result, .. }, State::Sum(total)) => narrow(total, *result),
                // The yielded value is the witness if there is one and `by`
                // otherwise, so it is the last argument either way.
                (_, State::Extremum(best)) => best
                    .and_then(|mut best| best.data.pop())
                    .expect("A group with a row has an extremum"),
                (layout, state) => {
                    unreachable!("State {state:?} was not built for layout {layout:?}")
                }
            });
        TupleValue::new(values.collect())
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
