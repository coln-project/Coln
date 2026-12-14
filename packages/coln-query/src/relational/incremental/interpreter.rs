// SPDX-FileCopyrightText: 2026 Coln contributors
//
// SPDX-License-Identifier: Apache-2.0 OR MIT

use super::super::relation::{Relation, RelationRef, TupleValue};
use super::operators::{
    aggregate::aggregate_helper,
    coalesce::coalesce_helper,
    projection::{ProjectionStrategy, projection_helper},
    reindex::reindex_helper,
};
use super::schema::{DbspTupleContext, SchemaTuple, StreamSchema, TupleKey};
use crate::relational::expr::MultiWayEquiJoinExpr;
use crate::relational::incremental::dbsp::{
    AsDbspRelation, DbspInput, DbspRelation, OrdIndexedStreamInputHandle, ZWeight,
    new_constant_stream, new_ord_indexed_stream, new_relation,
};
use crate::relational::schema::TableSchema;
use crate::{
    error::BuildError,
    host::variable::{Value, VariableSlot},
    host::{
        expr::{Expr, VarExpr},
        interpreter::{EvalResult, HostInterpreter, InterpreterContext, assert_type, is_truthy},
        tuple::Tuple,
        walk::{Node, pre_order},
    },
    relational::catalog::SourceSchemas,
    relational::expr::{
        AggregateExpr, AliasExpr, AntiJoinExpr, CartesianProductExpr, ConstantExpr, DifferenceExpr,
        DistinctExpr, EquiJoinExpr, FixedPointIterExpr, OutputExpr, OutputKind, ProjectionExpr,
        RelExpr, RelExprVisitor, SelectionExpr, SinkId, SourceExpr, SourceId, UnionExpr,
    },
    relational::incremental::dbsp::{
        DbspError, DbspInputs, DbspOutput, NestedCircuit, OrdIndexedNestedStream, RootCircuit,
        StreamWrapper,
    },
    scalarial::{RowScalarEngine, TreeWalk},
};
use std::collections::HashMap;
use std::{cell::Ref, rc::Rc};

type Sources = HashMap<SourceId, Source>;

struct Source {
    schema: StreamSchema,
    handle: OrdIndexedStreamInputHandle,
    stream: StreamWrapper,
}

impl Source {
    /// Wire a fresh input stream for the relation `table` describes. The table
    /// schema comes from the plan's catalog, since a [`SourceExpr`] leaf only
    /// names its relation. This is the one place it is turned into a live
    /// stream and, with it, the one place a table's declared key(s) become the
    /// single key this circuit's `OrdIndexedZSet` is indexed by (see
    /// [`StreamSchema::from`]).
    fn new(table: &TableSchema, root_circuit: &mut RootCircuit) -> Self {
        let (stream, handle) = new_ord_indexed_stream(root_circuit);
        Source {
            schema: StreamSchema::from(table),
            handle,
            stream: StreamWrapper::from(stream),
        }
    }
}

/// The position of a constant in [`DbspInterpreter::constants`]. Assigned by
/// content, so two occurrences of the same constant share one index — and with
/// it one wired stream.
type ConstantIdx = usize;

/// Every _distinct_ [`ConstantExpr`] of the plan, in the order a pre-order walk
/// first reached it, with the root stream its rows were wired into.
type Constants = Vec<(ConstantExpr, Constant)>;

/// Unlike [`Source`], it does not carry a handle for inputting data.
struct Constant {
    schema: StreamSchema,
    stream: StreamWrapper,
}

impl Constant {
    /// Wire a constant's rows into a root stream. Unlike [`Source::new`] there
    /// is no handle: the rows are in the plan, so nothing feeds this relation
    /// and `feed` must not be able to reach it. See [`new_constant_stream`]
    /// for how a bag of rows becomes a delta.
    fn new(expr: &ConstantExpr, root_circuit: &RootCircuit) -> Self {
        let schema = StreamSchema::from(expr.schema());
        let rows = expr.rows().iter().map(|(row, copies)| {
            let weight = ZWeight::try_from(copies.get())
                .expect("ConstantExpr::validate rejects a multiplicity beyond i64::MAX");
            (row.clone(), weight)
        });
        let stream = new_constant_stream(root_circuit, &schema, rows);
        Constant {
            schema,
            stream: StreamWrapper::from(stream),
        }
    }
}

impl From<&Source> for Relation {
    fn from(source: &Source) -> Self {
        Relation::new(DbspRelation::new(
            source.schema.clone(),
            source.stream.clone(),
        ))
    }
}

impl From<Sources> for DbspInputs {
    fn from(sources: Sources) -> Self {
        DbspInputs::from_named_inputs(
            sources
                .into_iter()
                // We drop the stream in `source` because it is !Send to be able
                // to cross the `DbspRuntime::init_circuit` boundary.
                .map(|(name, source)| (name.0, DbspInput::new(source.schema, source.handle))),
        )
    }
}

type Sinks = Vec<(SinkId, OutputKind, DbspOutput)>;

/// Identifies an outer relation bridged into a fixed-point step, so repeated
/// references share a single `delta0` import node rather than wiring one each.
#[derive(Clone, PartialEq, Eq, Hash)]
enum ImportKey {
    /// An outer relation reached by variable, keyed by its resolved slot and
    /// the element indices leading to it through (nested) tuples the variable
    /// holds. The path is empty if the variable holds the relation itself.
    Var {
        slot: VariableSlot,
        path: Vec<usize>,
    },
    /// A [`SourceExpr`] leaf, keyed by source name.
    Source(SourceId),
    /// A [`ConstantExpr`] leaf, keyed by its position among the plan's
    /// constants which is a content-derived identity, see [`ConstantIdx`].
    Constant(ConstantIdx),
}

/// State that only exists while walking a [`FixedPointIterExpr`] step body,
/// i.e. while building a nested circuit.
struct StepContext {
    /// The nested circuit that outer relations must be `delta0`'d into. Owned
    /// (cheap `Rc` clone) so it outlives the `recursive` setup closure and is
    /// reachable from [`visit_var_expr`](DbspInterpreter::visit_var_expr).
    nested_circuit: NestedCircuit,
    /// Outer relations already bridged into this step, so each is imported once.
    imports: HashMap<ImportKey, RelationRef>,
}

/// The DBSP (incremental) eval backend. It supplies the relational operators
/// ([`RelExprVisitor`]); the host layer is inherited from [`HostInterpreter`].
pub struct DbspInterpreter<E: RowScalarEngine = TreeWalk> {
    root_circuit: RootCircuit,
    /// The scalar engine driven on the per-tuple hot path (selection conditions,
    /// projection attributes, join keys).
    engine: E,
    /// Every input stream the plan needs, keyed by the [`SourceId`] its
    /// [`SourceExpr`] leaves name it by. Wired once in [`new`](Self::new) from
    /// the schemas the pipeline resolved, so a leaf is _bound_ here.
    sources: Sources,
    /// Every constant the plan carries, wired in [`new`](Self::new) alongside
    /// the sources and for the same reason. Looked up by content, so any plan
    /// referring to the same constant `N` times still builds just one stream.
    constants: Constants,
    /// Output read handles collected while walking the plan, one per
    /// [`OutputExpr`] tap, in plan order. The backend drains these after
    /// interpretation to wire the runtime's named outputs.
    sinks: Sinks,
    /// `Some` while walking a [`FixedPointIterExpr`] step body (a nested
    /// circuit). Outer relations the step reaches — variables from an enclosing
    /// scope or [`SourceExpr`] leaves — arrive as root streams and are
    /// `delta0`'d into the nested circuit on first use; this holds the target
    /// circuit and the import memo. `None` at the top level.
    step: Option<StepContext>,
}

impl<E: RowScalarEngine> DbspInterpreter<E> {
    /// Wires one root stream per relation leaf of the plan, up front: an input
    /// per source it names, and a constant per bag of rows it carries.
    ///
    /// Eagerly rather than on first visit, because adding a root node once a
    /// nested circuit is under construction is not safe: DBSP hands out an input
    /// handle through `&mut RootCircuit`, which the nested circuit's constructor
    /// closure has already borrowed, and a node added to the parent from inside
    /// that closure lands at a position its assigned id no longer matches.
    /// Wiring everything before interpretation starts is what lets a
    /// [`FixedPointIterExpr`] step body reach a source or a constant at all,
    /// without a pre-pass hoisting that body's leaves out by hand. Both
    /// arguments came from a walk of this same plan, so the sets are the ones
    /// lazy wiring would have reached.
    ///
    /// Sources are sorted by [`SourceId`], so that circuit construction does not
    /// inherit the iteration order of a [`HashMap`]; `constants` arrive in plan
    /// order, which is deterministic already.
    pub fn new(
        mut root_circuit: RootCircuit,
        engine: E,
        sources: SourceSchemas,
        constants: Vec<ConstantExpr>,
    ) -> Self {
        let mut wired_sources = Sources::with_capacity(sources.len());
        let mut sources: Vec<_> = sources.into_iter().collect();
        sources.sort_by(|(left, _), (right, _)| left.as_str().cmp(right.as_str()));
        for (id, table) in sources {
            wired_sources.insert(id, Source::new(&table, &mut root_circuit));
        }

        let mut wired_constants = Constants::with_capacity(constants.len());
        for expr in constants {
            // Two occurrences of the same constant are the same relation (the
            // node's `PartialEq` is bag equality), so they share one stream.
            // This is where they are deduped.
            if wired_constants.iter().any(|(wired, _)| *wired == expr) {
                continue;
            }
            let constant = Constant::new(&expr, &root_circuit);
            wired_constants.push((expr, constant));
        }

        Self {
            root_circuit,
            engine,
            sources: wired_sources,
            constants: wired_constants,
            sinks: Vec::new(),
            step: None,
        }
    }

    /// Bridge an outer relation into the current step's nested circuit via
    /// `delta0`, memoized by `key` so repeated references reuse one import node.
    /// Must only be called while [`step`](Self::step) is `Some`.
    fn bridge_import(
        &mut self,
        key: ImportKey,
        schema: StreamSchema,
        root_stream: &StreamWrapper,
    ) -> RelationRef {
        let step = self
            .step
            .as_mut()
            .expect("bridge_import called outside a fixed-point step");
        if let Some(bridged) = step.imports.get(&key) {
            return Rc::clone(bridged);
        }
        let bridged = new_relation(schema, root_stream.delta0(&step.nested_circuit));
        step.imports.insert(key, Rc::clone(&bridged));
        bridged
    }

    /// Bridge every outer relation `value` holds into the current step, be it
    /// the value itself or an element of a (nested) tuple, which is rebuilt
    /// around the bridged relations. `path` locates `value` within the value of
    /// the variable at `slot`. Everything else is returned verbatim: relations
    /// defined within the step are already nested streams, and non-relation
    /// values (scalars, functions) are never bridged.
    fn bridge_value(&mut self, slot: VariableSlot, path: &[usize], value: Value) -> Value {
        match value {
            Value::Relation(relation) => {
                let borrowed = relation.borrow();
                let borrowed = borrowed.as_dbsp();
                let StreamWrapper::Root(_) = borrowed.stream() else {
                    return Value::Relation(Rc::clone(&relation));
                };
                Value::Relation(self.bridge_import(
                    ImportKey::Var {
                        slot,
                        path: path.to_vec(),
                    },
                    borrowed.schema().clone(),
                    borrowed.stream(),
                ))
            }
            Value::Tuple(tuple) => Value::Tuple(
                tuple
                    .into_iter()
                    .enumerate()
                    .map(|(index, element)| {
                        self.bridge_value(slot, &[path, &[index]].concat(), element)
                    })
                    .collect(),
            ),
            value => value,
        }
    }

    /// Take the feed handles collected while walking the plan. Called once by
    /// the backend after [`interpret`](crate::host::interpreter::HostInterpreter::interpret).
    pub fn take_inputs(&mut self) -> DbspInputs {
        let sources = std::mem::take(&mut self.sources);
        DbspInputs::from(sources)
    }

    /// Take the output handles collected while walking the plan. Called once by
    /// the backend after [`interpret`](crate::host::interpreter::HostInterpreter::interpret).
    pub fn take_outputs(&mut self) -> Vec<(SinkId, OutputKind, DbspOutput)> {
        std::mem::take(&mut self.sinks)
    }
}

type VisitorCtx<'a, 'b> = &'a mut InterpreterContext<'b>;
type ExprVisitorResult = Result<Value, BuildError>;

impl<E: RowScalarEngine> HostInterpreter for DbspInterpreter<E> {
    /// Bridge from the host layer into the DBSP relational operators.
    fn visit_relational_expr(&mut self, expr: &RelExpr, ctx: VisitorCtx) -> ExprVisitorResult {
        self.visit_rel(expr, ctx)
    }

    /// Read a variable, with one DBSP-specific twist: inside a fixed-point step,
    /// a relation coming from an enclosing scope arrives as a *root* stream and
    /// must be `delta0`'d into the nested circuit before any operator uses it.
    /// That includes relations inside a tuple, such as the one an outer
    /// [`FixedPointIterExpr`] evaluates to, so a step may index into it. See
    /// [`bridge_value`](DbspInterpreter::bridge_value). This is what makes
    /// a FixedPointIter's step's outer references work without an explicit
    /// imports list.
    fn visit_var_expr(&mut self, expr: &VarExpr, ctx: &mut InterpreterContext) -> EvalResult {
        // Tuple-context (field) references are scalars; hand them back verbatim,
        // exactly as the default host implementation does.
        if let Some(value) = ctx.tuple_vars.get(&expr.name) {
            return Ok(Value::from(value.clone()));
        }
        let resolved = *expr
            .resolved
            .as_ref()
            .unwrap_or_else(|| panic!("Unresolved variable '{}'.", expr.name));
        let value = ctx.environment.lookup_var(&resolved).clone();
        // Bridging is only necessary inside a step.
        if self.step.is_none() {
            return Ok(value);
        }
        Ok(self.bridge_value(resolved, &[], value))
    }
}

impl<E: RowScalarEngine> RelExprVisitor<ExprVisitorResult, VisitorCtx<'_, '_>>
    for DbspInterpreter<E>
{
    fn visit_source_expr(&mut self, expr: &SourceExpr, ctx: VisitorCtx) -> ExprVisitorResult {
        // Every source the plan names was wired in `new`, so this only binds the
        // leaf to its stream. Exactly one stream per source, however many leaves
        // name it.
        // We snapshot the stream and schema to drop the borrow on `sources`
        // before any `&mut self` call below.
        let (schema, root_stream) = {
            let source = self.sources.get(&expr.id).ok_or_else(|| {
                BuildError::new(format!(
                    "Source '{}' was not among the sources this plan was resolved to",
                    expr.id
                ))
            })?;
            (source.schema.clone(), source.stream.clone())
        };
        // Inside a fixed-point step the source is an outer relation and must be
        // `delta0`'d into the nested circuit, just like an outer variable.
        let relation = if self.step.is_some() {
            self.bridge_import(ImportKey::Source(expr.id.clone()), schema, &root_stream)
        } else {
            new_relation(schema, root_stream)
        };
        Ok(Value::Relation(relation))
    }

    fn visit_constant_expr(&mut self, expr: &ConstantExpr, ctx: VisitorCtx) -> ExprVisitorResult {
        // Every constant the plan carries was wired in `new`, so this only binds
        // the leaf to its respective stream, similar to `visit_source_expr`.
        // We snapshot the stream and schema to drop the borrow on `constants`
        // before any `&mut self` call below.
        let (index, schema, root_stream) = {
            let index = self
                .constants
                .iter()
                .position(|(wired, _)| wired == expr)
                .ok_or_else(|| {
                    BuildError::new(format!(
                        "the constant relation {expr} is not among the wired constants"
                    ))
                })?;
            let (_, constant) = &self.constants[index];
            (index, constant.schema.clone(), constant.stream.clone())
        };
        // Inside a fixed-point step the constant is an outer relation and must
        // be `delta0`'d into the nested circuit, just like a source. Being
        // loop-invariant, it enters at the first iteration and never changes.
        let relation = if self.step.is_some() {
            self.bridge_import(ImportKey::Constant(index), schema, &root_stream)
        } else {
            new_relation(schema, root_stream)
        };
        Ok(Value::Relation(relation))
    }

    fn visit_output_expr(&mut self, expr: &OutputExpr, ctx: VisitorCtx) -> ExprVisitorResult {
        // Evaluate the tapped relation, wire an output read handle for it, and
        // return the relation *unchanged* so the tap is transparent to any
        // downstream operator.
        let relation = self
            .visit_expr(&expr.relation, ctx)
            .and_then(|value| assert_type!(value, Value::Relation))?;
        let output = DbspOutput::from(&*relation.borrow());
        self.sinks.push((expr.id.clone(), expr.kind, output));
        Ok(Value::Relation(relation))
    }

    fn visit_alias_expr(&mut self, expr: &AliasExpr, ctx: VisitorCtx) -> ExprVisitorResult {
        ctx.set_alias(expr.alias.clone());
        self.visit_expr(&expr.relation, ctx)
    }

    fn visit_distinct_expr(&mut self, expr: &DistinctExpr, ctx: VisitorCtx) -> ExprVisitorResult {
        let relation = self
            .visit_expr(&expr.relation, ctx)
            .and_then(|value| assert_type!(value, Value::Relation))
            .map(coalesce_helper)?;
        let relation_ref = relation.borrow();

        let distincted = relation_ref.as_dbsp().stream().distinct();

        Ok(Value::Relation(new_relation(
            relation_ref.as_dbsp().schema().clone(),
            distincted,
        )))
    }

    fn visit_union_expr(&mut self, expr: &UnionExpr, ctx: VisitorCtx) -> ExprVisitorResult {
        let relations: Vec<RelationRef> = expr
            .relations
            .iter()
            .map(|relation| {
                self.visit_expr(relation, ctx)
                    .and_then(|value| assert_type!(value, Value::Relation))
                    .map(coalesce_helper)
            })
            .collect::<Result<Vec<_>, _>>()?;

        let relations: Vec<Ref<'_, Relation>> =
            relations.iter().map(|relation| relation.borrow()).collect();

        let (first, others) = relations
            .split_first()
            .expect("Resolver has *not* done its job and ensured that there are at least two operands to a union!");

        let unioned = first
            .as_dbsp()
            .stream()
            .sum(others.iter().map(|relation| relation.as_dbsp().stream()));

        Ok(Value::Relation(new_relation(
            first.as_dbsp().schema().clone(),
            unioned,
        )))
    }

    fn visit_difference_expr(
        &mut self,
        expr: &DifferenceExpr,
        ctx: VisitorCtx,
    ) -> ExprVisitorResult {
        let left = self
            .visit_expr(&expr.left, ctx)
            .and_then(|value| assert_type!(value, Value::Relation))
            .map(coalesce_helper)?;
        let right = self
            .visit_expr(&expr.right, ctx)
            .and_then(|value| assert_type!(value, Value::Relation))
            .map(coalesce_helper)?;

        let left_ref = left.borrow();

        let differenced = left_ref
            .as_dbsp()
            .stream()
            .minus(right.borrow().as_dbsp().stream());

        Ok(Value::Relation(new_relation(
            left_ref.as_dbsp().schema().clone(),
            differenced,
        )))
    }

    fn visit_selection_expr(&mut self, expr: &SelectionExpr, ctx: VisitorCtx) -> ExprVisitorResult {
        let relation = self
            .visit_expr(&expr.relation, ctx)
            .and_then(|value| assert_type!(value, Value::Relation))?;
        let relation_ref = relation.borrow();
        let relation_clone = Rc::clone(&relation);

        let engine = self.engine.clone();
        let condition = engine.compile(&expr.condition)?;
        let environment = ctx.environment.clone();
        let selected = relation_ref
            .as_dbsp()
            .stream()
            .filter(move |(_key, tuple)| {
                // No need to run resolver here, already resolved!
                let borrowed = relation_clone.borrow();
                let schema = borrowed.as_dbsp().schema();
                let environment = &mut environment.clone();
                let mut new_ctx = InterpreterContext::new(environment);
                new_ctx.extend_tuple_ctx(&None, &schema.tuple, tuple);
                let value = engine
                    .run(&condition, &mut new_ctx)
                    .expect("Runtime error while interpreting selection condition");
                is_truthy(&value)
            });

        Ok(Value::Relation(new_relation(
            relation_ref.as_dbsp().schema().select(),
            selected,
        )))
    }

    fn visit_projection_expr(
        &mut self,
        expr: &ProjectionExpr,
        ctx: VisitorCtx,
    ) -> ExprVisitorResult {
        let relation = self
            .visit_expr(&expr.relation, ctx)
            .and_then(|value| assert_type!(value, Value::Relation))?;
        let relation_ref = relation.borrow();

        let (schema, projected) = match projection_helper(&expr.attributes) {
            ProjectionStrategy::Projection(projection) => {
                let (schema, projection) =
                    projection.prepare(relation_ref.as_dbsp().schema(), self.engine.clone())?;
                let projected = relation_ref.as_dbsp().stream().map_index({
                    let relation_clone = Rc::clone(&relation);
                    let environment = ctx.environment.clone();
                    move |(key, tuple)| {
                        let borrowed = relation_clone.borrow();
                        let schema = borrowed.as_dbsp().schema();
                        let environment = &mut environment.clone();
                        let mut new_ctx = InterpreterContext::new(environment);
                        new_ctx.extend_tuple_ctx(&None, &schema.tuple, tuple);
                        projection(new_ctx)
                    }
                });
                (schema, projected)
            }
            ProjectionStrategy::Pick(pick) => {
                let schema = pick.prepare(relation_ref.as_dbsp().schema());
                let picked = relation_ref.as_dbsp().stream().clone();
                (schema, picked)
            }
        };

        Ok(Value::Relation(new_relation(schema, projected)))
    }

    fn visit_cartesian_product_expr(
        &mut self,
        expr: &CartesianProductExpr,
        ctx: VisitorCtx,
    ) -> ExprVisitorResult {
        self.visit_equi_join_expr(&expr.inner, ctx)
    }

    fn visit_equi_join_expr(&mut self, expr: &EquiJoinExpr, ctx: VisitorCtx) -> ExprVisitorResult {
        let left = self
            .visit_expr(&expr.left, ctx)
            .and_then(|value| assert_type!(value, Value::Relation))?;
        // Note the order here. Before we evaluate the right expression,
        // we have to consume the alias of the left relation because it is
        // replaced by the right relation's alias otherwise.
        let left_alias = ctx.consume_alias();

        let right = self
            .visit_expr(&expr.right, ctx)
            .and_then(|value| assert_type!(value, Value::Relation))?;
        let right_alias = ctx.consume_alias();

        let (left_key_fields, right_key_fields): (Vec<&Expr>, Vec<&Expr>) =
            expr.on.iter().map(|(left, right)| (left, right)).unzip();

        let (left_indexed, key_fields) = reindex_helper(
            &left,
            left_key_fields.as_slice(),
            ctx.environment,
            self.engine.clone(),
        )?;
        let (right_indexed, _) = reindex_helper(
            &right,
            right_key_fields.as_slice(),
            ctx.environment,
            self.engine.clone(),
        )?;

        let joined_schema = left
            .borrow()
            .as_dbsp()
            .schema()
            .join(right.borrow().as_dbsp().schema(), key_fields);

        let (schema, projection) = match expr
            .attributes
            .as_ref()
            .map(|attributes| projection_helper(attributes))
        {
            Some(ProjectionStrategy::Projection(projection)) => {
                let (projected_schema, projection) =
                    projection.prepare(&joined_schema, self.engine.clone())?;
                (projected_schema, Some(projection))
            }
            Some(ProjectionStrategy::Pick(pick)) => {
                let picked_schema = pick.prepare(&joined_schema);
                (picked_schema, None)
            }
            None => (joined_schema, None),
        };

        let joined = left_indexed.join_index(&right_indexed, {
            let left_rel = Rc::clone(&left);
            let right_rel = Rc::clone(&right);
            let environment = ctx.environment.clone();
            move |key: &TupleKey, left: &TupleValue, right: &TupleValue| {
                let (left_borrow, right_borrow) = (left_rel.borrow(), right_rel.borrow());
                let left_schema = left_borrow.as_dbsp().schema();
                let right_schema = right_borrow.as_dbsp().schema();
                let joined_tuple: TupleValue = SchemaTuple::new(&left_schema.tuple, left)
                    .join(&SchemaTuple::new(&right_schema.tuple, right))
                    .collect();
                let key_tuple_pair = if let Some(projection) = &projection {
                    let environment = &mut environment.clone();
                    let mut new_ctx = InterpreterContext::new(environment);
                    new_ctx.extend_tuple_ctx(&left_alias, &left_schema.tuple, left);
                    new_ctx.extend_tuple_ctx(&right_alias, &right_schema.tuple, right);
                    projection(new_ctx)
                } else {
                    (key.clone(), joined_tuple)
                };
                Some(key_tuple_pair)
            }
        });

        Ok(Value::Relation(new_relation(schema, joined)))
    }

    fn visit_multi_way_equi_join_expr(
        &mut self,
        expr: &MultiWayEquiJoinExpr,
        ctx: VisitorCtx<'_, '_>,
    ) -> ExprVisitorResult {
        // Unreachable through the pipeline: a DBSP circuit joins two streams at
        // a time, which is why `DbspBackend::lower` folds every multi way join
        // into a chain of binary ones before the plan reaches this interpreter.
        // Getting here means the plan skipped that stage.
        unimplemented!(
            "Multi way equi joins are not supported by DBSP. \
             `DbspBackend::lower` (see `relational::incremental::lowering`) folds them \
             into a sequence of binary equi joins; run the plan through `Pipeline` \
             rather than building a circuit from an unlowered plan."
        )
    }

    fn visit_anti_join_expr(&mut self, expr: &AntiJoinExpr, ctx: VisitorCtx) -> ExprVisitorResult {
        let left = self
            .visit_expr(&expr.left, ctx)
            .and_then(|value| assert_type!(value, Value::Relation))?;

        let right = self
            .visit_expr(&expr.right, ctx)
            .and_then(|value| assert_type!(value, Value::Relation))?;

        let (left_key_fields, right_key_fields): (Vec<&Expr>, Vec<&Expr>) =
            expr.on.iter().map(|(left, right)| (left, right)).unzip();

        let (left_indexed, key_fields) = reindex_helper(
            &left,
            left_key_fields.as_slice(),
            ctx.environment,
            self.engine.clone(),
        )?;
        let (right_indexed, _) = reindex_helper(
            &right,
            right_key_fields.as_slice(),
            ctx.environment,
            self.engine.clone(),
        )?;

        let anti_joined_schema = left
            .borrow()
            .as_dbsp()
            .schema()
            .anti_join(right.borrow().as_dbsp().schema(), key_fields);
        let anti_joined = left_indexed.anti_join_index(&right_indexed);

        Ok(Value::Relation(new_relation(
            anti_joined_schema,
            anti_joined,
        )))
    }

    fn visit_aggregate_expr(&mut self, expr: &AggregateExpr, ctx: VisitorCtx) -> ExprVisitorResult {
        let relation = self
            .visit_expr(&expr.relation, ctx)
            .and_then(|value| assert_type!(value, Value::Relation))?;
        let (schema, aggregated) = aggregate_helper(
            relation.borrow().as_dbsp(),
            expr,
            ctx.environment,
            self.engine.clone(),
        )?;
        Ok(Value::Relation(new_relation(schema, aggregated)))
    }

    fn visit_fixed_point_iter_expr(
        &mut self,
        expr: &FixedPointIterExpr,
        ctx: VisitorCtx,
    ) -> ExprVisitorResult {
        // [`StreamWrapper`] is single-level, so a fixed point nested inside
        // another cannot be represented (it would need a twice-`delta0`'d
        // stream). Reject it with a clear error rather than panic on the second
        // `delta0`.
        if self.step.is_some() {
            return Err(BuildError::new(
                "nested fixed-point iterations are not supported.",
            ));
        }

        // Each accumulator's initial value, as the root stream seeding it and
        // the schema it fixes for the accumulator. The values are coalesced,
        // since the result is a union of each with what the step accumulates.
        let seeds = expr
            .accumulators
            .iter()
            .map(|(_, init)| {
                let init = self
                    .visit_expr(init, ctx)
                    .and_then(|value| assert_type!(value, Value::Relation))
                    .map(coalesce_helper)?;
                let init = init.borrow();
                let init = init.as_dbsp();
                Ok((init.stream().clone(), init.schema().clone()))
            })
            .collect::<Result<Vec<(StreamWrapper, StreamSchema)>, BuildError>>()?;

        // A source or constant referenced inside the step needs no special
        // handling: Adding a root node once a nested circuit is under
        // construction is not safe with DBSP (see `new`), but `new` wired
        // every relation leaf of the plan before interpretation began and thus,
        // has already been constructed at this point. Inside the step each
        // relation leaf is `delta0`'d like any outer relation.

        // DBSP does not allow outputting a stream attached to a child circuit.
        pre_order(&expr.step.stmts)
            .filter_map(Node::as_output)
            .next()
            .map_or(Ok(()), |_output_expr| {
                Err(BuildError::new(
                    "a fix point's step body must not contain output expressions",
                ))
            })?;

        // A build error raised while walking the step body cannot be returned
        // through `recursive`'s closure (its error channel is DBSP's
        // `SchedulerError`), so stash it here and propagate it once the circuit
        // is closed.
        let mut step_error: Option<BuildError> = None;
        let root_circuit = self.root_circuit.clone();
        // One recursive stream per accumulator, all of the same type, so their
        // number need only be known at runtime.
        let accumulated = root_circuit
            .recursive_dynamic(
                seeds.len(),
                |nested_circuit, accs: Vec<OrdIndexedNestedStream>| {
                    // Enter the step: any outer relation the body reaches (an outer
                    // variable or a `SourceExpr`) is now `delta0`'d into this nested
                    // circuit on first use — see `visit_var_expr`/`visit_source_expr`.
                    self.step = Some(StepContext {
                        nested_circuit: nested_circuit.clone(),
                        imports: HashMap::new(),
                    });
                    // The accumulators are the sole step-local bindings: each one's
                    // initial value `delta0`'d in, plus its recursive feedback.
                    // delta0 does not alter the schema.
                    let accumulators: Vec<RelationRef> = seeds
                        .iter()
                        .zip(&accs)
                        .map(|((init, schema), acc)| {
                            let accumulator = init.delta0(nested_circuit).plus(&acc.clone().into());
                            new_relation(schema.clone(), accumulator)
                        })
                        .collect();
                    let result = self.visit_block(&expr.step.stmts, ctx, move |environment| {
                        // In declaration order, which is the order the resolver
                        // assigned their slots in.
                        accumulators
                            .into_iter()
                            .for_each(|accumulator| environment.define_var(accumulator));
                    });
                    // Leave the step before propagating so the state is correct for
                    // any sibling code walked after this fixed point.
                    self.step = None;
                    match result.and_then(|value| yield_step_streams(value, &seeds)) {
                        Ok(streams) => Ok(streams),
                        Err(error) => {
                            // Stash the real cause and hand back the prior
                            // accumulators as inert placeholders; we bail out right
                            // after `recursive_dynamic` returns.
                            step_error = Some(error);
                            Ok(accs)
                        }
                    }
                },
            )
            .map_err(|error| BuildError::from(DbspError::from(error)))?;

        if let Some(error) = step_error {
            return Err(error);
        }

        // Each accumulator's fixed point, in declaration order.
        let fixed_points: Tuple = seeds
            .into_iter()
            .zip(accumulated)
            .map(|((init, schema), accumulated)| {
                Value::Relation(new_relation(schema, init.plus(&accumulated.into())))
            })
            .collect();
        Ok(Value::from(fixed_points))
    }
}

/// Reduces the value a [`FixedPointIterExpr`]'s step evaluated to into the
/// nested streams `recursive_dynamic` expects, one per accumulator, in order.
///
/// The step has to produce exactly one relation per accumulator, each with as
/// many columns as its accumulator: Its stream is fed back as that accumulator
/// and unioned with that accumulator's seed. The relations are coalesced, since
/// a union requires it.
fn yield_step_streams(
    value: Option<Value>,
    seeds: &[(StreamWrapper, StreamSchema)],
) -> Result<Vec<OrdIndexedNestedStream>, BuildError> {
    let value = value
        .ok_or_else(|| BuildError::new("Fixed point iteration body did not return a value."))?;
    let relations = assert_type!(value, Value::Tuple)?;
    if relations.len() != seeds.len() {
        return Err(BuildError::new(format!(
            "Fixed point iteration body evaluates to a {}-tuple, but there are {} accumulators.",
            relations.len(),
            seeds.len()
        )));
    }
    relations
        .into_iter()
        .zip(seeds)
        .enumerate()
        .map(|(index, (relation, (_, seed_schema)))| {
            let relation = assert_type!(relation, Value::Relation).map(coalesce_helper)?;
            let relation = relation.borrow();
            let relation = relation.as_dbsp();
            let (columns, seed_columns) = (relation.schema().tuple.len(), seed_schema.tuple.len());
            if columns != seed_columns {
                return Err(BuildError::new(format!(
                    "Fixed point iteration body yields {columns} columns for accumulator \
                     {index}, but its initial value has {seed_columns}."
                )));
            }
            Ok(relation.stream().expect_nested().clone())
        })
        .collect()
}
