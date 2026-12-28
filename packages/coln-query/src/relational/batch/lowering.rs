// SPDX-FileCopyrightText: 2026 Coln contributors
//
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Lowering from the logical plan to coln-batch's physical form.
//!
//! The whole statement list becomes one Datalog program: every bound
//! variable turns into a derived relation defined by one or more rules,
//! sources stay stored relations, and a `FixedPointIter` contributes
//! recursive rules for its accumulator. Evaluating the program with
//! coln-batch's semi-naive fixpoint then computes the entire plan,
//! including the dependencies between statements, in one run.
//!
//! Types travel with the columns. A source column has the type its
//! schema declares, a rule variable the type of the column it was created
//! for, and a derived relation the types of its head. Unifying two
//! columns of different types (a join, a selection against a literal of
//! the wrong type) is a lowering error, so the engine never sees an
//! ill-typed program.
//!
//! Scope of this slice: purely relational plans. Sources, constants
//! (materialized into base tables here, see [`ConstantTable`]), equi
//! joins on columns (chains are flattened into one n-ary rule body),
//! multi-way equi joins (FLIR's native n-ary node, consumed directly),
//! cartesian products, projections onto columns and literals, equality
//! selections against literals, unions, distinct, anti joins, outputs (also
//! bound to a variable, as the FLIR frontend writes them), and fixed points,
//! also with several accumulators for mutual recursion, whose step may name
//! intermediate relations before its result. Everything that needs the
//! scalar engine (computed columns, general conditions), anti joins without
//! `on` columns, and difference fail with a clear error instead of a wrong
//! answer.
//!
//! The tests at the bottom build up in difficulty and double as a guided
//! tour of the translation.

use indexmap::IndexSet;
use std::collections::HashMap;

use anyhow::{Context, Result, bail};
use coln_batch::query::{Atom, Term};
use coln_batch::rule::{Program, Rule};
use coln_batch::types::{Column, ScalarType, Schema, Value, Weight};

use super::values::{batch_schema, engine_value};
use crate::host::QueryIr;
use crate::host::expr::{Expr, Literal};
use crate::host::operator::Operator;
use crate::host::stmt::{Stmt, VarStmt};
use crate::relational::catalog::SourceSchemas;
use crate::relational::expr::{
    AntiJoinExpr, ConstantExpr, EquiJoinExpr, FixedPointIterExpr, MultiWayEquiJoinExpr,
    Multiplicity, OutputKind, RelExpr, SinkId, SourceExpr,
};
use crate::relational::relation::Tuple;

/// The result of lowering a logical plan.
#[derive(Debug)]
pub struct LoweredPlan {
    /// One Datalog program covering every statement of the plan.
    pub program: Program,
    /// Source id (schema name) to its schema, in tuple order.
    pub sources: HashMap<String, Schema>,
    /// The plan's [`ConstantExpr`] leaves, materialized: their rows are in the
    /// plan, so unlike a source there is nothing to wait for.
    pub constants: Vec<ConstantTable>,
    /// Sink id to the derived relation `output` reads.
    pub outputs: HashMap<String, String>,
    /// Schema per relation, sources and derived alike.
    pub schemas: HashMap<String, Schema>,
}

/// A constant of the plan, as far as lowering can take it: a named, typed base
/// table whose rows are known.
///
/// Not a [`Relation`](coln_batch::relation::Relation) yet, because encoding its
/// values into keys interns strings, and the dictionary those codes must agree
/// with is the runtime's — it is shared with every fed row. So the runtime
/// encodes this against its own dictionary (see [`BatchRuntime`](super::BatchRuntime)).
#[derive(Debug)]
pub struct ConstantTable {
    /// Synthetic: nothing addresses a constant, so the name only has to be
    /// unique among the program's relations and recognisable in a rule dump.
    /// The `__` prefix is the convention that keeps it clear of a source (a
    /// catalog path) and of a derived relation (a plan variable's name).
    pub name: String,
    pub schema: Schema,
    pub rows: Vec<Vec<Value>>,
}

/// Lower a plan (its statement list) into a [`LoweredPlan`]. `sources`
/// describes the base tables the plan's [`SourceExpr`] leaves name: the
/// batch projection of a [`Catalog`](crate::relational::catalog::Catalog).
pub fn lower(ir: &QueryIr, sources: &SourceSchemas) -> Result<LoweredPlan> {
    let available_sources = sources
        .iter()
        .map(|(id, schema)| {
            let schema = batch_schema(schema)
                .with_context(|| format!("in the schema of source {}", id.as_str()))?;
            Ok((id.as_str().to_string(), schema))
        })
        .collect::<Result<HashMap<_, _>>>()?;
    let mut lowerer = Lowerer {
        available_sources,
        ..Lowerer::default()
    };
    lowerer.lower_stmts(ir)?;
    let mut schemas: HashMap<String, Schema> = lowerer.sources.clone();
    for (name, info) in &lowerer.env {
        schemas.insert(name.clone(), info.schema.clone());
    }
    for (_, constant) in &lowerer.constants {
        schemas.insert(constant.name.clone(), constant.schema.clone());
    }
    Ok(LoweredPlan {
        program: lowerer.program,
        sources: lowerer.sources,
        constants: lowerer
            .constants
            .into_iter()
            .map(|(_, constant)| constant)
            .collect(),
        outputs: lowerer.outputs,
        schemas,
    })
}

/// What a plan variable is bound to: a relation plus its schema.
#[derive(Clone)]
struct RelInfo {
    relation: String,
    schema: Schema,
}

/// A column binding inside one rule body under construction.
#[derive(Clone, PartialEq, Eq, Debug)]
enum Bind {
    Var(usize),
    Lit(Value),
}

impl Bind {
    /// `body_vars` holds the body's variables in first-occurrence order, so a
    /// variable's position in it is its compacted index.
    fn term(&self, body_vars: &IndexSet<usize>) -> Result<Term> {
        match self {
            Bind::Var(v) => body_vars
                .get_index_of(v)
                .map(Term::Var)
                .context("head column refers to a variable that does not occur in the body"),
            Bind::Lit(value) => Ok(Term::Lit(value.clone())),
        }
    }
}

/// The visible columns of a lowered sub-expression: the output arity in
/// order, plus a lookup table that also knows alias-qualified names.
/// `None` marks a plain name that became ambiguous after a join.
#[derive(Clone, Default)]
struct Scope {
    columns: Vec<(String, Bind)>,
    names: HashMap<String, Option<Bind>>,
}

impl Scope {
    fn resolve(&self, name: &str) -> Result<Bind> {
        match self.names.get(name) {
            Some(Some(bind)) => Ok(bind.clone()),
            Some(None) => bail!("column {name} is ambiguous here, qualify it with an alias"),
            None => bail!("unknown column {name}"),
        }
    }

    fn substitute(&mut self, from: usize, to: &Bind) {
        for (_, bind) in &mut self.columns {
            if *bind == Bind::Var(from) {
                *bind = to.clone();
            }
        }
        for bind in self.names.values_mut() {
            if *bind == Some(Bind::Var(from)) {
                *bind = Some(to.clone());
            }
        }
    }

    /// The columns as a schema, with their types taken from `frame`.
    fn schema(&self, frame: &Frame) -> Schema {
        self.columns
            .iter()
            .map(|(name, bind)| Column::new(name.clone(), frame.ty(bind)))
            .collect()
    }
}

/// One rule body under construction: the variables (each with its type)
/// and the atoms.
#[derive(Clone, Default)]
struct Frame {
    var_types: Vec<ScalarType>,
    atoms: Vec<Atom>,
}

impl Frame {
    fn fresh(&mut self, ty: ScalarType) -> usize {
        self.var_types.push(ty);
        self.var_types.len() - 1
    }

    fn ty(&self, bind: &Bind) -> ScalarType {
        match bind {
            Bind::Var(v) => self.var_types[*v],
            Bind::Lit(value) => value.scalar_type(),
        }
    }

    /// Fail unless both bindings have the same type; `what` names the
    /// construct for the message.
    fn check_same_type(&self, left: &Bind, right: &Bind, what: &str) -> Result<()> {
        let (l, r) = (self.ty(left), self.ty(right));
        if l != r {
            bail!("{what} equates a {l} column with a {r} column");
        }
        Ok(())
    }

    fn substitute(&mut self, from: usize, to: &Bind) {
        let to = match to {
            Bind::Var(v) => Term::Var(*v),
            Bind::Lit(value) => Term::Lit(value.clone()),
        };
        for atom in &mut self.atoms {
            for term in &mut atom.terms {
                if *term == Term::Var(from) {
                    *term = to.clone();
                }
            }
        }
    }
}

#[derive(Default)]
struct Lowerer {
    program: Program,
    /// All base tables the catalog offers (id, schema).
    available_sources: HashMap<String, Schema>,
    /// The subset of `available_sources` the plan actually uses.
    sources: HashMap<String, Schema>,
    /// One entry per *distinct* constant the plan carries, in the order it was
    /// first reached: the node, and the base table its rows were turned into.
    /// Keyed by content, so two occurrences of one constant share a relation.
    constants: Vec<(ConstantExpr, ConstantTable)>,
    env: HashMap<String, RelInfo>,
    /// Plan variables bound to a tuple of relations, which only a fixed point
    /// evaluates to. Kept apart from `env`, so that a tuple is only ever read
    /// through an index, never as a relation itself.
    tuples: HashMap<String, Vec<RelInfo>>,
    outputs: HashMap<String, String>,
    /// How many anti joins were lowered so far, to name the next one.
    anti_joins: usize,
}

impl Lowerer {
    fn lower_stmts(&mut self, stmts: &[Stmt]) -> Result<()> {
        for stmt in stmts {
            match stmt {
                Stmt::Var(var) => self.lower_var_stmt(var)?,
                Stmt::Expr(expr_stmt) => self.lower_output_stmt(&expr_stmt.expr)?,
                Stmt::Block(_) => bail!("batch lowering does not support nested blocks yet"),
            }
        }
        Ok(())
    }

    /// A variable binding defines a derived relation named after the
    /// variable, filled by one rule per union branch (usually one).
    fn lower_var_stmt(&mut self, var: &VarStmt) -> Result<()> {
        let initializer = var
            .initializer
            .as_ref()
            .with_context(|| format!("variable {} has no initializer", var.name))?;
        self.bind(&var.name, initializer)
    }

    /// Bind the plan variable `name` to what `initializer` evaluates to.
    fn bind(&mut self, name: &str, initializer: &Expr) -> Result<()> {
        // An output passes its relation through unchanged, so the variable
        // binds to the tapped relation, which also becomes a sink. This is how
        // the FLIR frontend names every result: `var x = Output(..)`.
        if let Expr::Relational(RelExpr::Output(output)) = initializer {
            self.bind(name, &output.relation)?;
            let relation = self.lookup(name)?.relation.clone();
            self.record_output(&output.id, output.kind, relation);
            return Ok(());
        }
        let schema = match initializer {
            // Aliasing one relation variable to another.
            Expr::Var(inner) => {
                let info = self.lookup(&inner.name)?.clone();
                self.env.insert(name.to_string(), info.clone());
                return Ok(());
            }
            // Reading one relation of a tuple, which aliases it just like the
            // arm above.
            Expr::GetIndex(get_index) => {
                let elements = match &get_index.target {
                    Expr::Var(target) => self
                        .tuples
                        .get(&target.name)
                        .with_context(|| format!("unknown tuple variable {}", target.name))?
                        .clone(),
                    // A fixed point indexed right away, its tuple never bound.
                    Expr::Relational(RelExpr::FixedPointIter(fixed_point)) => {
                        self.lower_fixed_point(name, fixed_point)?
                    }
                    _ => {
                        bail!("batch lowering only indexes into a bound variable or a fixed point")
                    }
                };
                let info = tuple_element(&elements, &get_index.index)
                    .with_context(|| format!("while binding {name}"))?;
                self.env.insert(name.to_string(), info);
                return Ok(());
            }
            Expr::Relational(RelExpr::FixedPointIter(fixed_point)) => {
                let infos = self.lower_fixed_point(name, fixed_point)?;
                self.tuples.insert(name.to_string(), infos);
                return Ok(());
            }
            Expr::Relational(_) => self.push_rules_for(name, initializer)?,
            _ => bail!(
                "batch lowering only supports relational initializers, {name} is a host expression"
            ),
        };

        self.env.insert(
            name.to_string(),
            RelInfo {
                relation: name.to_string(),
                schema,
            },
        );
        Ok(())
    }

    /// Lower one relational expression into rules with the given head
    /// relation, one per branch of a union and one otherwise; returns the
    /// head's schema.
    fn push_rules_for(&mut self, head: &str, expr: &Expr) -> Result<Schema> {
        let union = match expr {
            Expr::Relational(RelExpr::Union(union)) => union,
            // The frontend wraps a union in a distinct, which is as free here
            // as in `lower_rel`.
            Expr::Relational(RelExpr::Distinct(distinct)) => {
                return self.push_rules_for(head, &distinct.relation);
            }
            _ => return self.push_rule_for(head, expr),
        };
        let mut schema: Option<Schema> = None;
        for branch in &union.relations {
            let branch_schema = self.push_rule_for(head, branch)?;
            match &schema {
                None => schema = Some(branch_schema),
                Some(first) => {
                    if first.types() != branch_schema.types() {
                        bail!(
                            "union branches for {head} have different schemas, {} and {}",
                            describe(first),
                            describe(&branch_schema)
                        );
                    }
                }
            }
        }
        schema.with_context(|| format!("union for {head} is empty"))
    }

    /// Lower one relational expression into a single rule with the given
    /// head relation; returns the head's schema.
    fn push_rule_for(&mut self, head: &str, expr: &Expr) -> Result<Schema> {
        let mut frame = Frame::default();
        let scope = self.lower_rel(expr, &mut frame)?;
        self.push_rule(head, frame, &scope, 1)
    }

    /// A fixed point defines each accumulator as a recursive relation:
    /// base rules from its initializer and rules from its element of the
    /// step's result, all with the accumulator's relation as their head.
    /// Relations the step names on the way become derived relations in the
    /// same recursion. Several accumulators recurse together, each reading
    /// the others, which is how mutually recursive views come out of the
    /// FLIR frontend. Semi-naive evaluation in coln-batch then iterates all
    /// of them to the fixpoint.
    ///
    /// Returns the accumulators' relations in order, the tuple the fixed
    /// point evaluates to. A single accumulator's relation is named after
    /// the fixed point itself, several get their index appended.
    fn lower_fixed_point(
        &mut self,
        head: &str,
        fixed_point: &FixedPointIterExpr,
    ) -> Result<Vec<RelInfo>> {
        let relation = |index: usize| match fixed_point.accumulators.len() {
            1 => head.to_string(),
            _ => format!("{head}[{index}]"),
        };
        let mut infos = Vec::with_capacity(fixed_point.accumulators.len());
        for (index, (_, init)) in fixed_point.accumulators.iter().enumerate() {
            let relation = relation(index);
            let schema = self.push_rules_for(&relation, init)?;
            infos.push(RelInfo { relation, schema });
        }

        // Inside the step, each accumulator name refers to the relation being
        // defined; those references are what make the rules recursive.
        let mut shadowed = Vec::new();
        for ((accumulator, _), info) in fixed_point.accumulators.iter().zip(&infos) {
            let previous = self.env.insert(accumulator.clone(), info.clone());
            shadowed.push((accumulator.clone(), previous));
        }

        // The step may name intermediate relations before its result, as the
        // FLIR frontend does with one per recursive rule. Each becomes a
        // derived relation of its own, read by the step rule and reading the
        // accumulators, so it joins the recursion. Its name is only visible
        // inside the step.
        let mut locals = Vec::new();
        let result = (|| {
            let Some((step, intermediates)) = fixed_point.step.stmts.split_last() else {
                bail!("the fixed point step for {head} is empty");
            };
            for intermediate in intermediates {
                let Stmt::Var(var) = intermediate else {
                    bail!(
                        "batch lowering expects the fixed point step for {head} to bind \
                         variables before its result"
                    );
                };
                if self.env.contains_key(&var.name) || self.tuples.contains_key(&var.name) {
                    bail!(
                        "the fixed point step for {head} rebinds {}, which is already bound",
                        var.name
                    );
                }
                locals.push(var.name.clone());
                self.lower_var_stmt(var)?;
            }
            let Stmt::Expr(step_expr) = step else {
                bail!("batch lowering expects the fixed point step to end in an expression");
            };
            let Expr::Tuple(step_tuple) = &step_expr.expr else {
                bail!("batch lowering expects the fixed point step to be a tuple");
            };
            if step_tuple.elements.len() != infos.len() {
                bail!(
                    "fixed point step for {head} has {} elements, but there are {} accumulators",
                    step_tuple.elements.len(),
                    infos.len()
                );
            }
            for (step_expr, info) in step_tuple.elements.iter().zip(&infos) {
                let step_schema = self.push_rules_for(&info.relation, step_expr)?;
                if step_schema.types() != info.schema.types() {
                    bail!(
                        "fixed point step for {} has schema {}, its base has {}",
                        info.relation,
                        describe(&step_schema),
                        describe(&info.schema)
                    );
                }
            }
            Ok(())
        })();

        for local in &locals {
            self.env.remove(local);
            self.tuples.remove(local);
        }
        for (accumulator, previous) in shadowed.into_iter().rev() {
            match previous {
                Some(info) => {
                    self.env.insert(accumulator, info);
                }
                None => {
                    self.env.remove(&accumulator);
                }
            }
        }
        result?;
        Ok(infos)
    }

    /// An output statement names a derived relation as a sink.
    fn lower_output_stmt(&mut self, expr: &Expr) -> Result<()> {
        let Expr::Relational(rel) = expr else {
            bail!("batch lowering only supports output statements at the top level");
        };
        let RelExpr::Output(output) = rel else {
            bail!("batch lowering only supports output statements at the top level");
        };
        let Expr::Var(var) = &output.relation else {
            bail!("batch lowering expects outputs to tap a bound variable");
        };
        let relation = self.lookup(&var.name)?.relation.clone();
        self.record_output(&output.id, output.kind, relation);
        Ok(())
    }

    /// Make `relation` readable under the sink id `id`.
    fn record_output(&mut self, id: &SinkId, kind: OutputKind, relation: String) {
        match kind {
            OutputKind::Channel => {
                self.outputs.insert(id.0.clone(), relation);
            }
            // Print-only taps have no readable result; nothing to record.
            OutputKind::Cli => {}
        }
    }

    /// Lower a relational expression into atoms of `frame`, returning the
    /// visible columns.
    fn lower_rel(&mut self, expr: &Expr, frame: &mut Frame) -> Result<Scope> {
        match expr {
            Expr::Var(var) => {
                let info = self.lookup(&var.name)?.clone();
                Ok(self.scope_from_atom(&info, frame))
            }
            Expr::Relational(rel) => match rel {
                RelExpr::Source(source) => self.lower_source(source, frame),
                RelExpr::Constant(constant) => self.lower_constant(constant, frame),
                RelExpr::Alias(alias) => {
                    let inner = self.lower_rel(&alias.relation, frame)?;
                    let mut names = inner.names.clone();
                    for (name, bind) in &inner.columns {
                        names.insert(format!("{}.{}", alias.alias, name), Some(bind.clone()));
                    }
                    Ok(Scope {
                        columns: inner.columns,
                        names,
                    })
                }
                // The backend reports every result row once (see `Snapshot`),
                // so distinct changes nothing it shows.
                RelExpr::Distinct(distinct) => self.lower_rel(&distinct.relation, frame),
                RelExpr::Projection(projection) => {
                    let inner = self.lower_rel(&projection.relation, frame)?;
                    let mut columns = Vec::with_capacity(projection.attributes.len());
                    let mut names = HashMap::new();
                    for (name, attribute) in &projection.attributes {
                        let bind = self
                            .lower_attribute(attribute, &inner)
                            .with_context(|| format!("in the projection attribute {name}"))?;
                        columns.push((name.clone(), bind.clone()));
                        names.insert(name.clone(), Some(bind));
                    }
                    Ok(Scope { columns, names })
                }
                RelExpr::Selection(selection) => {
                    let mut inner = self.lower_rel(&selection.relation, frame)?;
                    self.apply_selection(&selection.condition, frame, &mut inner)?;
                    Ok(inner)
                }
                RelExpr::EquiJoin(join) => self.lower_equi_join(join, frame),
                RelExpr::CartesianProduct(product) => self.lower_equi_join(&product.inner, frame),
                RelExpr::Union(_) => {
                    bail!("batch lowering supports union only as a direct variable initializer")
                }
                RelExpr::FixedPointIter(_) => {
                    bail!(
                        "batch lowering supports a fixed point only as a direct variable initializer"
                    )
                }
                RelExpr::Output(_) => bail!("outputs cannot be nested inside other operators"),
                RelExpr::MultiWayEquiJoin(join) => self.lower_multi_way(join, frame),
                RelExpr::AntiJoin(anti_join) => self.lower_anti_join(anti_join, frame),
                RelExpr::Difference(_) => bail!("batch lowering does not support Difference yet"),
            },
            _ => bail!("batch lowering expects a relational expression here"),
        }
    }

    fn lower_source(&mut self, source: &SourceExpr, frame: &mut Frame) -> Result<Scope> {
        let id = source.as_id().as_str().to_string();
        let schema = self
            .available_sources
            .get(&id)
            .with_context(|| format!("source {id} is not in the catalog"))?
            .clone();
        self.sources.insert(id.clone(), schema.clone());
        let info = RelInfo {
            relation: id,
            schema,
        };
        Ok(self.scope_from_atom(&info, frame))
    }

    /// A constant is a base table too — the plan just happens to carry its rows
    /// instead of naming someone who feeds them, so it is materialized here and
    /// then read exactly like a source.
    ///
    /// Two mismatches between the plan's constants and a coln-batch base table
    /// bite here, and both fail loudly rather than computing something slightly
    /// wrong: a coln-batch relation is a *set*, so a row held more than once has
    /// nowhere to put its copies; and its data is column-major with the row
    /// count read off the first column, so a relation with no columns cannot
    /// hold a row at all — which is precisely the unit relation.
    fn lower_constant(&mut self, constant: &ConstantExpr, frame: &mut Frame) -> Result<Scope> {
        if let Some((_, table)) = self
            .constants
            .iter()
            .find(|(lowered, _)| lowered == constant)
        {
            let info = RelInfo {
                relation: table.name.clone(),
                schema: table.schema.clone(),
            };
            return Ok(self.scope_from_atom(&info, frame));
        }
        let schema = batch_schema(constant.schema())
            .with_context(|| format!("in the constant relation {constant}"))?;
        if schema.arity() == 0 && !constant.is_empty() {
            bail!(
                "batch lowering does not support the constant relation {constant} yet: \
                 it holds a row without columns"
            );
        }
        let mut rows = Vec::with_capacity(constant.rows().len());
        for (row, copies) in constant.rows() {
            if *copies != Multiplicity::ONE {
                bail!(
                    "batch lowering cannot represent the constant relation {constant}: \
                     this backend lowers constants as sets for now, so row {} cannot be \
                     held {} times",
                    row.data_to_string(),
                    copies.get()
                );
            }
            rows.push(
                row.data
                    .iter()
                    .map(engine_value)
                    .collect::<Result<Vec<_>>>()
                    .with_context(|| format!("in the constant relation {constant}"))?,
            );
        }
        let name = format!("__const{}", self.constants.len());
        let info = RelInfo {
            relation: name.clone(),
            schema: schema.clone(),
        };
        self.constants
            .push((constant.clone(), ConstantTable { name, schema, rows }));
        Ok(self.scope_from_atom(&info, frame))
    }

    /// Place one atom over `info`'s relation with fresh variables, one per
    /// column, typed like the column.
    fn scope_from_atom(&mut self, info: &RelInfo, frame: &mut Frame) -> Scope {
        let arity = info.schema.arity();
        let mut columns = Vec::with_capacity(arity);
        let mut names = HashMap::new();
        let mut terms = Vec::with_capacity(arity);
        for column in info.schema.columns() {
            let var = frame.fresh(column.ty);
            terms.push(Term::Var(var));
            columns.push((column.name.clone(), Bind::Var(var)));
            names.insert(column.name.clone(), Some(Bind::Var(var)));
        }
        frame.atoms.push(Atom {
            relation: info.relation.clone(),
            terms,
        });
        Scope { columns, names }
    }

    /// Both join operands are lowered into the same frame; every `on`
    /// pair then unifies one variable of each side, which is exactly how
    /// a conjunctive query expresses an equi join. Chained joins land in
    /// the same frame too, so a chain flattens into one n-ary body and
    /// the executor picks its own order. Kept for frontends that emit
    /// binary chains; FLIR's native n-ary join takes
    /// [`Self::lower_multi_way`].
    fn lower_equi_join(&mut self, join: &EquiJoinExpr, frame: &mut Frame) -> Result<Scope> {
        let left = self.lower_rel(&join.left, frame)?;
        let mut right = self.lower_rel(&join.right, frame)?;
        let mut left = left;
        Self::unify_on(&join.on, &mut left, &mut right, frame)?;

        let mut names = left.names.clone();
        for (name, bind) in &right.names {
            match names.get(name) {
                // A plain name on both sides becomes ambiguous.
                Some(_) => {
                    names.insert(name.clone(), None);
                }
                None => {
                    names.insert(name.clone(), bind.clone());
                }
            }
        }
        let merged = Scope {
            columns: Vec::new(),
            names,
        };

        let columns = match &join.attributes {
            Some(attributes) => {
                let mut columns = Vec::with_capacity(attributes.len());
                for (name, attribute) in attributes {
                    let bind = self
                        .lower_attribute(attribute, &merged)
                        .with_context(|| format!("in the join attribute {name}"))?;
                    columns.push((name.clone(), bind));
                }
                columns
            }
            None => left
                .columns
                .iter()
                .chain(right.columns.iter())
                .cloned()
                .collect(),
        };

        let mut names = merged.names;
        for (name, bind) in &columns {
            names.insert(name.clone(), Some(bind.clone()));
        }
        Ok(Scope { columns, names })
    }

    /// Unify the two columns of every `on` pair, `left` and `right` both
    /// being lowered into `frame`.
    fn unify_on(
        on: &[(Expr, Expr)],
        left: &mut Scope,
        right: &mut Scope,
        frame: &mut Frame,
    ) -> Result<()> {
        for (left_expr, right_expr) in on {
            let left_name = Self::column_name(left_expr)?;
            let right_name = Self::column_name(right_expr)?;
            let left_bind = left.resolve(left_name)?;
            let right_bind = right.resolve(right_name)?;
            frame.check_same_type(
                &left_bind,
                &right_bind,
                &format!("join condition {left_name} = {right_name}"),
            )?;
            match (&left_bind, &right_bind) {
                (Bind::Var(l), _) => {
                    frame.substitute(*l, &right_bind);
                    left.substitute(*l, &right_bind);
                }
                (Bind::Lit(_), Bind::Var(r)) => {
                    frame.substitute(*r, &left_bind);
                    right.substitute(*r, &left_bind);
                }
                (Bind::Lit(a), Bind::Lit(b)) if a == b => {}
                (Bind::Lit(a), Bind::Lit(b)) => {
                    bail!("join condition compares two different literals, {a} and {b}")
                }
            }
        }
        Ok(())
    }

    /// The n-ary join FLIR emits, consumed natively: every participant
    /// is lowered into the same frame, and each join variable unifies
    /// one column per occurrence. This is the direct construction of an
    /// n-ary rule body, no flattening involved. The output schema
    /// follows the documented left-to-right fold: a join variable
    /// appears once, named after the variable and carried by the first
    /// relation binding it, and a later column is dropped when an
    /// earlier relation already contributes an active column of the
    /// same name.
    fn lower_multi_way(&mut self, join: &MultiWayEquiJoinExpr, frame: &mut Frame) -> Result<Scope> {
        let mut scopes = Vec::with_capacity(join.relations.len());
        for relation in &join.relations {
            scopes.push(self.lower_rel(relation, frame)?);
        }

        // Unify each join variable's occurrences (the constructor
        // guarantees at least two, in relation order) and remember which
        // column carries the variable (first occurrence) and which ones
        // it deactivates (the rest).
        let mut carried: HashMap<(usize, String), Option<String>> = HashMap::new();
        for variable in &join.on {
            let mut kept: Option<Bind> = None;
            for (relation, occurrence) in &variable.occurrences {
                let column = Self::column_name(occurrence)
                    .with_context(|| format!("in join variable {}", variable.name))?
                    .to_string();
                let bind = scopes[*relation]
                    .resolve(&column)
                    .with_context(|| format!("in join variable {}", variable.name))?;
                kept = Some(match kept {
                    None => {
                        carried.insert((*relation, column), Some(variable.name.clone()));
                        bind
                    }
                    Some(kept) => {
                        carried.insert((*relation, column), None);
                        frame.check_same_type(
                            &kept,
                            &bind,
                            &format!("join variable {}", variable.name),
                        )?;
                        match (&kept, &bind) {
                            (Bind::Var(l), _) => {
                                frame.substitute(*l, &bind);
                                for scope in &mut scopes {
                                    scope.substitute(*l, &bind);
                                }
                                bind
                            }
                            (Bind::Lit(_), Bind::Var(r)) => {
                                frame.substitute(*r, &kept);
                                for scope in &mut scopes {
                                    scope.substitute(*r, &kept);
                                }
                                kept
                            }
                            (Bind::Lit(a), Bind::Lit(b)) if a == b => kept,
                            (Bind::Lit(a), Bind::Lit(b)) => bail!(
                                "join variable {} equates two different literals, {a} and {b}",
                                variable.name
                            ),
                        }
                    }
                });
            }
        }

        // The schema fold, left to right over the participants.
        let mut columns: Vec<(String, Bind)> = Vec::new();
        for (relation, scope) in scopes.iter().enumerate() {
            for (name, bind) in &scope.columns {
                match carried.get(&(relation, name.clone())) {
                    Some(Some(variable_name)) => {
                        columns.push((variable_name.clone(), bind.clone()));
                    }
                    Some(None) => {}
                    None => {
                        if columns.iter().all(|(active, _)| active != name) {
                            columns.push((name.clone(), bind.clone()));
                        }
                    }
                }
            }
        }

        // Name lookup for a projection step: alias-qualified names from
        // the participants (first one wins), plain names from the fold.
        let mut names: HashMap<String, Option<Bind>> = HashMap::new();
        for scope in &scopes {
            for (name, bind) in &scope.names {
                if name.contains('.') {
                    names.entry(name.clone()).or_insert(bind.clone());
                }
            }
        }
        for (name, bind) in &columns {
            names.insert(name.clone(), Some(bind.clone()));
        }
        let merged = Scope {
            columns: columns.clone(),
            names,
        };

        let columns = match &join.attributes {
            Some(attributes) => {
                let mut projected = Vec::with_capacity(attributes.len());
                for (name, attribute) in attributes {
                    let bind = self
                        .lower_attribute(attribute, &merged)
                        .with_context(|| format!("in the join attribute {name}"))?;
                    projected.push((name.clone(), bind));
                }
                projected
            }
            None => columns,
        };

        let mut names = merged.names;
        for (name, bind) in &columns {
            names.insert(name.clone(), Some(bind.clone()));
        }
        Ok(Scope { columns, names })
    }

    /// An anti join keeps the left rows that match no right row on the `on`
    /// columns. The engine has no such operator, but a rule can subtract (see
    /// [`Rule::weight`]): one rule adds every left row, a second one takes
    /// away those that join the right side. A recursion cannot subtract, so
    /// the engine refuses an anti join that takes part in one.
    fn lower_anti_join(&mut self, anti_join: &AntiJoinExpr, frame: &mut Frame) -> Result<Scope> {
        let on = &anti_join.on;
        if on.is_empty() {
            bail!("batch lowering does not support an anti join without `on` columns yet");
        }
        let name = format!("__anti{}", self.anti_joins);
        self.anti_joins += 1;

        // The right side as the set of its `on` columns, so that a left row
        // goes once, however many right rows it matches.
        let mut body = Frame::default();
        let mut right = self.lower_rel(&anti_join.right, &mut body)?;
        right.columns = on
            .iter()
            .map(|(_, column)| {
                let column = Self::column_name(column)?;
                Ok((column.to_string(), right.resolve(column)?))
            })
            .collect::<Result<_>>()?;
        let relation = format!("{name}_right");
        let schema = self.push_rule(&relation, body, &right, 1)?;
        self.program.distinct.insert(relation.clone());
        let right = RelInfo { relation, schema };

        // Every left row, minus those that join the right side.
        let mut body = Frame::default();
        let mut left = self.lower_rel(&anti_join.left, &mut body)?;
        let schema = self.push_rule(&name, body.clone(), &left, 1)?;
        let mut right = self.scope_from_atom(&right, &mut body);
        Self::unify_on(on, &mut left, &mut right, &mut body)?;
        self.push_rule(&name, body, &left, -1)?;

        let kept = RelInfo {
            relation: name,
            schema,
        };
        Ok(self.scope_from_atom(&kept, frame))
    }

    /// The attributes this slice supports: a column reference or a
    /// literal. Computed attributes arrive with the scalar engine.
    fn lower_attribute(&self, attribute: &Expr, scope: &Scope) -> Result<Bind> {
        match attribute {
            Expr::Var(var) => scope.resolve(&var.name),
            Expr::Literal(literal) => Ok(Bind::Lit(engine_value(&literal.value)?)),
            _ => bail!(
                "computed attributes need the scalar engine and are not supported in this slice"
            ),
        }
    }

    /// The conditions this slice supports: column equals literal (either
    /// side). Everything else needs the scalar engine.
    fn apply_selection(
        &self,
        condition: &Expr,
        frame: &mut Frame,
        scope: &mut Scope,
    ) -> Result<()> {
        let Expr::Binary(binary) = condition else {
            bail!("selection conditions beyond column = literal need the scalar engine");
        };
        if binary.operator != Operator::Equal {
            bail!("selection conditions beyond column = literal need the scalar engine");
        }
        let (column, literal) = match (&binary.left, &binary.right) {
            (Expr::Var(var), Expr::Literal(lit)) => (&var.name, engine_value(&lit.value)?),
            (Expr::Literal(lit), Expr::Var(var)) => (&var.name, engine_value(&lit.value)?),
            _ => bail!("selection conditions beyond column = literal need the scalar engine"),
        };
        let bind = scope.resolve(column)?;
        let column_type = frame.ty(&bind);
        if column_type != literal.scalar_type() {
            bail!(
                "selection compares column {column} ({column_type}) with the {} literal {literal}",
                literal.scalar_type()
            );
        }
        match bind {
            Bind::Var(v) => {
                let pinned = Bind::Lit(literal);
                frame.substitute(v, &pinned);
                scope.substitute(v, &pinned);
            }
            Bind::Lit(existing) if existing == literal => {}
            Bind::Lit(existing) => {
                bail!("column {column} is already pinned to {existing}, cannot equal {literal}")
            }
        }
        Ok(())
    }

    /// Compact the frame's variables to a dense range and emit the rule with
    /// the given [`Rule::weight`]; returns the head's schema.
    fn push_rule(
        &mut self,
        head_relation: &str,
        frame: Frame,
        scope: &Scope,
        weight: Weight,
    ) -> Result<Schema> {
        let schema = scope.schema(&frame);
        // Insertion order is the compaction: a variable's position in the set
        // is the dense index it is rewritten to.
        let body_vars: IndexSet<usize> = frame
            .atoms
            .iter()
            .flat_map(|atom| &atom.terms)
            .filter_map(|term| match term {
                Term::Var(v) => Some(*v),
                _ => None,
            })
            .collect();
        let body = frame
            .atoms
            .into_iter()
            .map(|atom| Atom {
                relation: atom.relation,
                terms: atom
                    .terms
                    .into_iter()
                    .map(|term| match term {
                        Term::Var(v) => Term::Var(
                            body_vars
                                .get_index_of(&v)
                                .expect("every body variable was just collected"),
                        ),
                        lit => lit,
                    })
                    .collect(),
            })
            .collect();
        let head_terms = scope
            .columns
            .iter()
            .map(|(name, bind)| {
                bind.term(&body_vars)
                    .with_context(|| format!("column {name}"))
            })
            .collect::<Result<Vec<_>>>()?;
        self.program.rules.push(Rule {
            var_names: (0..body_vars.len()).map(|i| format!("v{i}")).collect(),
            head: Atom {
                relation: head_relation.to_string(),
                terms: head_terms,
            },
            body,
            weight,
        });
        Ok(schema)
    }

    fn lookup(&self, name: &str) -> Result<&RelInfo> {
        self.env
            .get(name)
            .with_context(|| format!("unknown plan variable {name}"))
    }
    fn column_name(expr: &Expr) -> Result<&str> {
        match expr {
            Expr::Var(var) => Ok(&var.name),
            _ => bail!("join conditions must reference columns by name"),
        }
    }
}

/// A schema for error messages: `(name: type, …)`.
fn describe(schema: &Schema) -> String {
    let columns: Vec<String> = schema
        .columns()
        .iter()
        .map(|c| format!("{}: {}", c.name, c.ty))
        .collect();
    format!("({})", columns.join(", "))
}

/// The relation a tuple holds at `index`, which must be a literal.
fn tuple_element(elements: &[RelInfo], index: &Expr) -> Result<RelInfo> {
    let Expr::Literal(index) = index else {
        bail!("batch lowering only supports a literal tuple index");
    };
    let Literal::U64(index) = index.value else {
        bail!("a tuple index must be an unsigned integer");
    };
    usize::try_from(index)
        .ok()
        .and_then(|index| elements.get(index))
        .cloned()
        .with_context(|| {
            format!(
                "index {index} is out of bounds for a {}-tuple",
                elements.len()
            )
        })
}

#[cfg(test)]
mod tests {
    //! A guided tour of the translation, from a single source scan to a
    //! recursive fixed point. Read the tests in order; each one adds a
    //! single concept on top of the previous.

    use super::*;
    use crate::host::expr::{BinaryExpr, GetIndexExpr, Literal, LiteralExpr, TupleExpr, VarExpr};
    use crate::host::stmt::{BlockStmt, ExprStmt, VarStmt};
    use crate::relational::expr::{
        AliasExpr, CartesianProductExpr, DifferenceExpr, DistinctExpr, JoinVariable, OutputExpr,
        ProjectionExpr, SelectionExpr, SinkId, SourceId, UnionExpr,
    };
    use crate::relational::relation::TupleValue;
    use crate::relational::schema::{Column as PlanColumn, EntityRef, TableSchema};
    use crate::scalarial::{ScalarType as PlanType, ScalarTypedValue};
    use crate::test_utils::table_schema;
    use crate::tuple;
    use coln_batch::fixpoint::{self, Exec};
    use coln_batch::generic_join;
    use coln_batch::query::Catalog;
    use coln_batch::relation::Relation;

    // Small plan-building helpers, mirroring how the logical tests in
    // lib.rs write their plans, just terser.

    fn src(name: &str) -> SourceId {
        SourceId::from(name)
    }

    /// One catalog for every rung: the base tables a plan may name. The
    /// first three are plain unsigned integer tables; `person` carries
    /// every kind of column the engine types.
    fn test_sources() -> SourceSchemas {
        let uint_tables = [
            ("edge", vec!["from", "to"]),
            ("r", vec!["a", "b"]),
            ("s", vec!["c", "d"]),
        ]
        .into_iter()
        .map(|(name, columns)| {
            let columns = columns
                .into_iter()
                .map(|column| PlanColumn::new(column, PlanType::U64))
                .collect();
            (
                SourceId::from(name),
                TableSchema::new(EntityRef::from(name), columns, vec![]),
            )
        });
        let person = (
            SourceId::from("person"),
            TableSchema::new(
                EntityRef::from("person"),
                vec![
                    PlanColumn::new("id", PlanType::U64),
                    PlanColumn::new("name", PlanType::String),
                    PlanColumn::new("age", PlanType::I64),
                    PlanColumn::new("active", PlanType::Bool),
                ],
                vec![],
            ),
        );
        uint_tables.chain(std::iter::once(person)).collect()
    }

    fn lower_plan(stmts: Vec<Stmt>) -> Result<LoweredPlan> {
        lower(&QueryIr::new(stmts), &test_sources())
    }

    fn let_rel(name: &str, initializer: impl Into<Expr>) -> Stmt {
        Stmt::from(VarStmt {
            name: name.to_string(),
            initializer: Some(initializer.into()),
        })
    }

    fn var(name: &str) -> Expr {
        Expr::from(VarExpr::new(name))
    }

    fn lit(value: u64) -> Expr {
        Expr::from(LiteralExpr {
            value: Literal::U64(value),
        })
    }

    fn literal(value: Literal) -> Expr {
        Expr::from(LiteralExpr { value })
    }

    fn out(name: &str) -> Stmt {
        Stmt::from(ExprStmt {
            expr: Expr::from(OutputExpr {
                relation: var(name),
                id: SinkId::from(name),
                kind: OutputKind::Channel,
            }),
        })
    }

    fn join_variable(name: &str, occurrences: &[(usize, &str)]) -> JoinVariable {
        JoinVariable {
            name: name.to_string(),
            occurrences: occurrences
                .iter()
                .map(|(relation, column)| (*relation, var(column)))
                .collect(),
        }
    }

    fn named_columns(pairs: &[(&str, &str)]) -> Vec<(String, Expr)> {
        pairs
            .iter()
            .map(|(name, column)| (name.to_string(), var(column)))
            .collect()
    }

    fn equals(column: &str, value: Literal) -> Expr {
        Expr::from(BinaryExpr {
            operator: Operator::Equal,
            left: var(column),
            right: literal(value),
        })
    }

    /// Run a lowered plan over hand-built relations with coln-batch's
    /// semi-naive fixpoint and the worst-case-optimal executor.
    fn run(plan: &LoweredPlan, edb: Catalog) -> Catalog {
        fixpoint::semi_naive(&plan.program, &edb, generic_join::execute as Exec)
            .unwrap()
            .catalog
    }

    fn rel(name: &str, columns: [&str; 2], rows_: &[(u64, u64)]) -> Relation {
        Relation::new(
            name,
            columns,
            vec![
                rows_.iter().map(|r| r.0).collect(),
                rows_.iter().map(|r| r.1).collect(),
            ],
        )
    }

    fn rows(relation: &Relation) -> Vec<Vec<u64>> {
        (0..relation.len()).map(|i| relation.row(i)).collect()
    }

    /// The plan's constants encoded into a catalog of their own, the way
    /// [`BatchBackend::build`](super::super::BatchBackend) does it.
    fn constant_catalog(plan: &LoweredPlan) -> Catalog {
        let mut edb = Catalog::new();
        for constant in &plan.constants {
            edb.insert_rows(
                constant.name.clone(),
                constant.schema.clone(),
                constant.rows.clone(),
            )
            .unwrap();
        }
        edb
    }

    /// The `person` table with typed rows, in a catalog of its own.
    fn people() -> Catalog {
        let mut edb = Catalog::new();
        edb.insert_rows(
            "person",
            Schema::new([
                Column::new("id", ScalarType::Uint),
                Column::new("name", ScalarType::String),
                Column::new("age", ScalarType::Iint),
                Column::new("active", ScalarType::Bool),
            ]),
            vec![
                vec![1u64.into(), "ann".into(), (-5i64).into(), true.into()],
                vec![2u64.into(), "bob".into(), 30i64.into(), false.into()],
                vec![3u64.into(), "ann".into(), 7i64.into(), true.into()],
            ],
        )
        .unwrap();
        edb
    }

    /// Step 1: a source becomes a stored atom, a variable becomes a
    /// derived relation, and an output names what to read. The smallest
    /// possible translation: one rule that copies the source.
    #[test]
    fn s01_source_becomes_a_stored_atom() {
        let plan = lower_plan(vec![
            let_rel("edges", SourceExpr::new(src("edge"))),
            out("edges"),
        ])
        .unwrap();

        assert_eq!(plan.sources["edge"].names(), vec!["from", "to"]);
        assert_eq!(plan.outputs["edges"], "edges");
        assert_eq!(plan.program.rules.len(), 1);
        let rule = &plan.program.rules[0];
        assert_eq!(rule.head.relation, "edges");
        assert_eq!(rule.body.len(), 1);
        assert_eq!(rule.body[0].relation, "edge");

        let result = run(&plan, {
            let mut edb = Catalog::new();
            edb.insert(rel("edge", ["from", "to"], &[(0, 1), (1, 2)]));
            edb
        });
        assert_eq!(
            rows(result.get("edges").unwrap()),
            vec![vec![0, 1], vec![1, 2]]
        );
    }

    /// Step 2: a projection is just the rule head. Selecting, reordering
    /// and renaming columns costs nothing at runtime.
    #[test]
    fn s02_projection_is_the_rule_head() {
        let plan = lower_plan(vec![
            let_rel("edges", SourceExpr::new(src("edge"))),
            let_rel(
                "swapped",
                ProjectionExpr {
                    relation: var("edges"),
                    attributes: named_columns(&[("target", "to"), ("origin", "from")]),
                },
            ),
            out("swapped"),
        ])
        .unwrap();

        assert_eq!(plan.schemas["swapped"].names(), vec!["target", "origin"]);

        let result = run(&plan, {
            let mut edb = Catalog::new();
            edb.insert(rel("edge", ["from", "to"], &[(0, 1)]));
            edb
        });
        assert_eq!(rows(result.get("swapped").unwrap()), vec![vec![1, 0]]);
    }

    /// Step 3: a projection can also pin a literal column. It lands as a
    /// literal directly in the rule head.
    #[test]
    fn s03_projection_can_pin_a_literal() {
        let plan = lower_plan(vec![
            let_rel("edges", SourceExpr::new(src("edge"))),
            let_rel(
                "tagged",
                ProjectionExpr {
                    relation: var("edges"),
                    attributes: vec![
                        ("from".to_string(), var("from")),
                        ("tag".to_string(), lit(7)),
                    ],
                },
            ),
            out("tagged"),
        ])
        .unwrap();

        let head = &plan.program.rules[1].head;
        assert_eq!(head.terms[1], Term::lit(7u64));

        let result = run(&plan, {
            let mut edb = Catalog::new();
            edb.insert(rel("edge", ["from", "to"], &[(3, 4)]));
            edb
        });
        assert_eq!(rows(result.get("tagged").unwrap()), vec![vec![3, 7]]);
    }

    /// Step 4: distinct is free. The backend reports every result row once,
    /// so the operator lowers to nothing at all.
    #[test]
    fn s04_distinct_is_free() {
        let plain = lower_plan(vec![
            let_rel("edges", SourceExpr::new(src("edge"))),
            out("edges"),
        ])
        .unwrap();
        let deduped = lower_plan(vec![
            let_rel(
                "edges",
                DistinctExpr {
                    relation: Expr::from(SourceExpr::new(src("edge"))),
                },
            ),
            out("edges"),
        ])
        .unwrap();

        assert_eq!(plain.program.rules.len(), deduped.program.rules.len());
        assert_eq!(
            plain.program.rules[0].body.len(),
            deduped.program.rules[0].body.len()
        );
    }

    /// Step 5: an equality selection pins a column to a literal inside
    /// the atom. The executor then only ever sees matching rows; there is
    /// no separate filter step.
    #[test]
    fn s05_selection_pins_a_column() {
        let plan = lower_plan(vec![
            let_rel(
                "from_three",
                SelectionExpr {
                    relation: Expr::from(SourceExpr::new(src("edge"))),
                    condition: equals("from", Literal::U64(3)),
                },
            ),
            out("from_three"),
        ])
        .unwrap();

        let body_atom = &plan.program.rules[0].body[0];
        assert_eq!(body_atom.terms[0], Term::lit(3u64));

        let result = run(&plan, {
            let mut edb = Catalog::new();
            edb.insert(rel("edge", ["from", "to"], &[(3, 4), (5, 6)]));
            edb
        });
        assert_eq!(rows(result.get("from_three").unwrap()), vec![vec![3, 4]]);
    }

    /// Step 6: an equi join is a shared variable. Both operands become
    /// atoms in the same body, and every `on` pair merges one variable of
    /// each side into one. That is the whole translation of a join.
    #[test]
    fn s06_equi_join_is_a_shared_variable() {
        let plan = lower_plan(vec![
            let_rel(
                "joined",
                EquiJoinExpr {
                    left: Expr::from(SourceExpr::new(src("r"))),
                    right: Expr::from(SourceExpr::new(src("s"))),
                    on: vec![(var("b"), var("c"))],
                    attributes: None,
                },
            ),
            out("joined"),
        ])
        .unwrap();

        let rule = &plan.program.rules[0];
        assert_eq!(rule.body.len(), 2);
        // The join column is the same variable in both atoms.
        assert_eq!(rule.body[0].terms[1], rule.body[1].terms[0]);

        let result = run(&plan, {
            let mut edb = Catalog::new();
            edb.insert(rel("r", ["a", "b"], &[(1, 10), (2, 20)]));
            edb.insert(rel("s", ["c", "d"], &[(10, 100), (30, 300)]));
            edb
        });
        assert_eq!(
            rows(result.get("joined").unwrap()),
            vec![vec![1, 10, 10, 100]]
        );
    }

    /// Step 7: chained joins flatten into one n-ary body. The nested
    /// logical tree becomes a single rule with three atoms, and the
    /// executor picks its own join order. This is the agreed stopgap for
    /// the missing n-ary join node in the shared plan.
    #[test]
    fn s07_join_chains_flatten_into_one_body() {
        let plan = lower_plan(vec![
            let_rel("e", SourceExpr::new(src("edge"))),
            let_rel(
                "three_hops",
                EquiJoinExpr {
                    left: Expr::from(EquiJoinExpr {
                        left: Expr::from(AliasExpr {
                            relation: var("e"),
                            alias: "h1".to_string(),
                        }),
                        right: Expr::from(AliasExpr {
                            relation: var("e"),
                            alias: "h2".to_string(),
                        }),
                        on: vec![(var("to"), var("from"))],
                        attributes: Some(named_columns(&[("start", "h1.from"), ("mid", "h2.to")])),
                    }),
                    right: Expr::from(AliasExpr {
                        relation: var("e"),
                        alias: "h3".to_string(),
                    }),
                    on: vec![(var("mid"), var("from"))],
                    attributes: Some(named_columns(&[("start", "start"), ("end", "h3.to")])),
                },
            ),
            out("three_hops"),
        ])
        .unwrap();

        // One rule, three atoms: the tree flattened.
        let rule = &plan.program.rules[1];
        assert_eq!(rule.body.len(), 3);

        let result = run(&plan, {
            let mut edb = Catalog::new();
            edb.insert(rel("edge", ["from", "to"], &[(0, 1), (1, 2), (2, 3)]));
            edb
        });
        assert_eq!(rows(result.get("three_hops").unwrap()), vec![vec![0, 3]]);
    }

    /// Step 8: a cartesian product is the same translation with an empty
    /// `on` list: two atoms that simply share no variable.
    #[test]
    fn s08_cartesian_product_shares_no_variable() {
        let plan = lower_plan(vec![
            let_rel(
                "pairs",
                CartesianProductExpr::new(
                    Expr::from(SourceExpr::new(src("r"))),
                    Expr::from(SourceExpr::new(src("s"))),
                    None,
                ),
            ),
            out("pairs"),
        ])
        .unwrap();

        let result = run(&plan, {
            let mut edb = Catalog::new();
            edb.insert(rel("r", ["a", "b"], &[(1, 1), (2, 2)]));
            edb.insert(rel("s", ["c", "d"], &[(9, 9)]));
            edb
        });
        assert_eq!(result.get("pairs").unwrap().len(), 2);
    }

    /// Step 9: the n-ary join FLIR emits, consumed natively. One
    /// MultiWayEquiJoinExpr lowers to a single rule body with one
    /// variable per equality class, no flattening involved. The cyclic
    /// triangle is the shape that needs this: every pair of atoms
    /// shares a variable, and the executor must see all three atoms at
    /// once.
    #[test]
    fn s09_multi_way_join_is_native() {
        let triangle = MultiWayEquiJoinExpr::new(
            vec![var("e"), var("e"), var("e")],
            vec![
                join_variable("x", &[(0, "from"), (2, "to")]),
                join_variable("y", &[(0, "to"), (1, "from")]),
                join_variable("z", &[(1, "to"), (2, "from")]),
            ],
            None,
        )
        .unwrap();
        let plan = lower_plan(vec![
            let_rel("e", SourceExpr::new(src("edge"))),
            let_rel("triangles", triangle),
            out("triangles"),
        ])
        .unwrap();

        // One rule, three atoms over the derived edge relation, and the
        // documented schema fold: every join variable appears exactly
        // once, under its variable name.
        let rule = &plan.program.rules[1];
        assert_eq!(rule.body.len(), 3);
        assert_eq!(plan.schemas["triangles"].names(), vec!["x", "y", "z"]);

        // Edges 1→2→3→1 close a triangle; 1→4 is a dead end. The three
        // result rows are the rotations of the one triangle.
        let result = run(&plan, {
            let mut edb = Catalog::new();
            edb.insert(rel(
                "edge",
                ["from", "to"],
                &[(1, 2), (2, 3), (3, 1), (1, 4)],
            ));
            edb
        });
        assert_eq!(
            rows(result.get("triangles").unwrap()),
            vec![vec![1, 2, 3], vec![2, 3, 1], vec![3, 1, 2]]
        );
    }

    /// Step 10: aliases only affect name resolution. `h1.from` and a plain
    /// `from` resolve to the same variable; nothing changes in the rule.
    #[test]
    fn s10_aliases_are_pure_name_resolution() {
        let plan = lower_plan(vec![
            let_rel(
                "joined",
                EquiJoinExpr {
                    left: Expr::from(AliasExpr {
                        relation: Expr::from(SourceExpr::new(src("r"))),
                        alias: "left".to_string(),
                    }),
                    right: Expr::from(AliasExpr {
                        relation: Expr::from(SourceExpr::new(src("s"))),
                        alias: "right".to_string(),
                    }),
                    on: vec![(var("b"), var("c"))],
                    attributes: Some(named_columns(&[("a", "left.a"), ("d", "right.d")])),
                },
            ),
            out("joined"),
        ])
        .unwrap();

        assert_eq!(plan.schemas["joined"].names(), vec!["a", "d"]);

        let result = run(&plan, {
            let mut edb = Catalog::new();
            edb.insert(rel("r", ["a", "b"], &[(1, 10)]));
            edb.insert(rel("s", ["c", "d"], &[(10, 100)]));
            edb
        });
        assert_eq!(rows(result.get("joined").unwrap()), vec![vec![1, 100]]);
    }

    /// Step 11: referencing a bound variable places an atom over the
    /// derived relation, exactly like referencing a source. The chain of
    /// statements becomes a chain of rules, and the fixpoint evaluation
    /// orders them by data dependency on its own.
    #[test]
    fn s11_bound_variables_become_derived_atoms() {
        let plan = lower_plan(vec![
            let_rel("edges", SourceExpr::new(src("edge"))),
            let_rel(
                "targets",
                ProjectionExpr {
                    relation: var("edges"),
                    attributes: named_columns(&[("node", "to")]),
                },
            ),
            out("targets"),
        ])
        .unwrap();

        // The second rule's body reads the *derived* relation "edges".
        assert_eq!(plan.program.rules[1].body[0].relation, "edges");

        let result = run(&plan, {
            let mut edb = Catalog::new();
            edb.insert(rel("edge", ["from", "to"], &[(0, 1), (1, 2)]));
            edb
        });
        assert_eq!(rows(result.get("targets").unwrap()), vec![vec![1], vec![2]]);
    }

    /// Step 12: a union is one rule per branch with the same head. Set
    /// semantics deduplicate overlaps for free, also under the distinct the
    /// frontend wraps a union in.
    #[test]
    fn s12_union_is_one_rule_per_branch() {
        let plan = lower_plan(vec![
            let_rel("left", SourceExpr::new(src("r"))),
            let_rel("right", SourceExpr::new(src("s"))),
            let_rel(
                "both",
                DistinctExpr {
                    relation: Expr::from(UnionExpr {
                        relations: vec![var("left"), var("right")],
                    }),
                },
            ),
            out("both"),
        ])
        .unwrap();

        let heads: Vec<&str> = plan
            .program
            .rules
            .iter()
            .filter(|rule| rule.head.relation == "both")
            .map(|rule| rule.body[0].relation.as_str())
            .collect();
        assert_eq!(heads, vec!["left", "right"]);

        let result = run(&plan, {
            let mut edb = Catalog::new();
            edb.insert(rel("r", ["a", "b"], &[(1, 1), (2, 2)]));
            edb.insert(rel("s", ["c", "d"], &[(2, 2), (3, 3)]));
            edb
        });
        assert_eq!(result.get("both").unwrap().len(), 3);
    }

    /// Step 13: the payoff. A fixed point lowers to a base rule plus a
    /// recursive step rule, and coln-batch's semi-naive evaluation
    /// computes the closure. This is the arithmetic-free shape of Leo's
    /// `test_iteration`, translated end to end.
    #[test]
    fn s13_fixed_point_reaches_the_closure() {
        let plan = lower_plan(vec![
            let_rel("edges", SourceExpr::new(src("edge"))),
            let_rel(
                "closure",
                FixedPointIterExpr {
                    accumulators: vec![("cur".to_string(), var("edges"))],
                    step: BlockStmt {
                        stmts: vec![Stmt::from(ExprStmt {
                            expr: Expr::from(TupleExpr {
                                elements: vec![Expr::from(EquiJoinExpr {
                                    left: Expr::from(AliasExpr {
                                        relation: var("cur"),
                                        alias: "walk".to_string(),
                                    }),
                                    right: Expr::from(AliasExpr {
                                        relation: var("edges"),
                                        alias: "step".to_string(),
                                    }),
                                    on: vec![(var("to"), var("from"))],
                                    attributes: Some(named_columns(&[
                                        ("from", "walk.from"),
                                        ("to", "step.to"),
                                    ])),
                                })],
                            }),
                        })],
                    },
                },
            ),
            // The fixed point is a 1-tuple, whose relation is read by index.
            let_rel(
                "closure_set",
                GetIndexExpr {
                    target: var("closure"),
                    index: lit(0),
                },
            ),
            out("closure_set"),
        ])
        .unwrap();

        // A base rule and a recursive rule, both defining "closure"; the
        // step rule reads "closure" in its own body.
        let closure_rules: Vec<_> = plan
            .program
            .rules
            .iter()
            .filter(|rule| rule.head.relation == "closure")
            .collect();
        assert_eq!(closure_rules.len(), 2);
        assert!(
            closure_rules[1]
                .body
                .iter()
                .any(|atom| atom.relation == "closure")
        );

        let result = run(&plan, {
            let mut edb = Catalog::new();
            edb.insert(rel("edge", ["from", "to"], &[(0, 1), (1, 2), (2, 3)]));
            edb
        });
        assert_eq!(
            rows(result.get("closure").unwrap()),
            vec![
                vec![0, 1],
                vec![0, 2],
                vec![0, 3],
                vec![1, 2],
                vec![1, 3],
                vec![2, 3],
            ]
        );
    }

    /// Step 14: everything outside this slice fails loudly with a clear
    /// message instead of producing a wrong answer.
    #[test]
    fn s14_unsupported_features_fail_loudly() {
        let err = lower_plan(vec![let_rel(
            "difference",
            Expr::from(DifferenceExpr {
                left: Expr::from(SourceExpr::new(src("r"))),
                right: Expr::from(SourceExpr::new(src("s"))),
            }),
        )])
        .unwrap_err();
        assert!(err.to_string().contains("Difference"));

        let err = lower_plan(vec![let_rel(
            "anti",
            Expr::from(AntiJoinExpr {
                left: Expr::from(SourceExpr::new(src("r"))),
                right: Expr::from(SourceExpr::new(src("s"))),
                on: vec![],
            }),
        )])
        .unwrap_err();
        assert!(err.to_string().contains("anti join without `on` columns"));

        let err = lower_plan(vec![let_rel(
            "computed",
            ProjectionExpr {
                relation: Expr::from(SourceExpr::new(src("r"))),
                attributes: vec![(
                    "sum".to_string(),
                    Expr::from(BinaryExpr {
                        operator: Operator::Less,
                        left: var("a"),
                        right: var("b"),
                    }),
                )],
            },
        )])
        .unwrap_err();
        assert!(format!("{err:#}").contains("scalar engine"), "{err:#}");

        let err = lower_plan(vec![let_rel("missing", SourceExpr::new(src("nope")))]).unwrap_err();
        assert!(err.to_string().contains("not in the catalog"));

        let err = lower_plan(vec![let_rel(
            "nested",
            ProjectionExpr {
                relation: Expr::from(OutputExpr {
                    relation: Expr::from(SourceExpr::new(src("r"))),
                    id: SinkId::from("inner"),
                    kind: OutputKind::Channel,
                }),
                attributes: named_columns(&[("a", "a")]),
            },
        )])
        .unwrap_err();
        assert!(err.to_string().contains("nested"));
    }

    /// Step 15: columns keep their types. A source's schema types the
    /// rule variables, a selection may pin a string or a signed integer,
    /// and a derived relation's schema carries the types on, so the
    /// engine decodes real values on the way out.
    #[test]
    fn s15_columns_keep_their_types() {
        let plan = lower_plan(vec![
            let_rel(
                "anns",
                SelectionExpr {
                    relation: Expr::from(SourceExpr::new(src("person"))),
                    condition: equals("name", Literal::String("ann".into())),
                },
            ),
            let_rel(
                "young",
                SelectionExpr {
                    relation: var("anns"),
                    condition: equals("age", Literal::I64(-5)),
                },
            ),
            let_rel(
                "picked",
                ProjectionExpr {
                    relation: var("young"),
                    attributes: vec![
                        ("who".to_string(), var("name")),
                        ("id".to_string(), var("id")),
                        ("note".to_string(), literal(Literal::String("seen".into()))),
                    ],
                },
            ),
            out("picked"),
        ])
        .unwrap();

        assert_eq!(
            plan.sources["person"].types(),
            vec![
                ScalarType::Uint,
                ScalarType::String,
                ScalarType::Iint,
                ScalarType::Bool
            ]
        );
        assert_eq!(plan.schemas["picked"].names(), vec!["who", "id", "note"]);
        assert_eq!(
            plan.schemas["picked"].types(),
            vec![ScalarType::String, ScalarType::Uint, ScalarType::String]
        );

        let result = run(&plan, people());
        assert_eq!(
            result.rows_of("picked").unwrap(),
            vec![vec!["ann".into(), 1u64.into(), "seen".into()]]
        );
        // The unknown name never matches, and that is not an error.
        let plan = lower_plan(vec![
            let_rel(
                "nobody",
                SelectionExpr {
                    relation: Expr::from(SourceExpr::new(src("person"))),
                    condition: equals("name", Literal::String("zed".into())),
                },
            ),
            out("nobody"),
        ])
        .unwrap();
        assert!(run(&plan, people()).get("nobody").unwrap().is_empty());
    }

    /// Step 16: type errors are lowering errors. Joining or comparing
    /// columns of different types is rejected before any data is read.
    #[test]
    fn s16_type_mismatches_fail_at_lowering() {
        // A uint column joined with a string column.
        let err = lower_plan(vec![let_rel(
            "bad_join",
            EquiJoinExpr {
                left: Expr::from(SourceExpr::new(src("r"))),
                right: Expr::from(SourceExpr::new(src("person"))),
                on: vec![(var("a"), var("name"))],
                attributes: None,
            },
        )])
        .unwrap_err();
        assert!(
            err.to_string().contains("uint column with a string column"),
            "{err}"
        );

        // A string column compared with an integer literal.
        let err = lower_plan(vec![let_rel(
            "bad_selection",
            SelectionExpr {
                relation: Expr::from(SourceExpr::new(src("person"))),
                condition: equals("name", Literal::U64(3)),
            },
        )])
        .unwrap_err();
        assert!(
            err.to_string().contains("(string) with the uint literal 3"),
            "{err}"
        );

        // A multi-way join variable spanning two types.
        let err = lower_plan(vec![let_rel(
            "bad_multi",
            MultiWayEquiJoinExpr::new(
                vec![
                    Expr::from(SourceExpr::new(src("r"))),
                    Expr::from(SourceExpr::new(src("person"))),
                ],
                vec![join_variable("k", &[(0, "a"), (1, "age")])],
                None,
            )
            .unwrap(),
        )])
        .unwrap_err();
        assert!(err.to_string().contains("join variable k"), "{err}");

        // Union branches must agree on types, not only on arity.
        let err = lower_plan(vec![
            let_rel(
                "ids",
                ProjectionExpr {
                    relation: Expr::from(SourceExpr::new(src("person"))),
                    attributes: named_columns(&[("v", "id")]),
                },
            ),
            let_rel(
                "names",
                ProjectionExpr {
                    relation: Expr::from(SourceExpr::new(src("person"))),
                    attributes: named_columns(&[("v", "name")]),
                },
            ),
            let_rel(
                "mixed",
                UnionExpr {
                    relations: vec![var("ids"), var("names")],
                },
            ),
        ])
        .unwrap_err();
        assert!(err.to_string().contains("different schemas"), "{err}");
    }

    /// Step 17: a constant is a base table the plan brought with it. Nothing
    /// feeds it, so lowering materializes it right here and the rule body reads
    /// it exactly as it reads a source.
    #[test]
    fn s17_a_constant_becomes_a_materialized_base_table() {
        let pairs = table_schema("pairs", [("a", PlanType::U64), ("b", PlanType::U64)], []);
        let constant = ConstantExpr::set(pairs, [tuple!(1u64, 2u64), tuple!(3u64, 4u64)]).unwrap();
        let plan = lower_plan(vec![let_rel("pairs", constant), out("pairs")]).unwrap();

        // One materialized table, and the body reads it under the synthetic
        // name — nothing addresses a constant, so the name only has to be
        // unique and recognisable.
        assert_eq!(plan.constants.len(), 1);
        assert_eq!(plan.constants[0].name, "__const0");
        assert_eq!(plan.constants[0].schema.names(), vec!["a", "b"]);
        assert_eq!(plan.program.rules[0].body[0].relation, "__const0");
        assert_eq!(plan.schemas["__const0"].names(), vec!["a", "b"]);

        // The runtime encodes these into the catalog it hands the fixpoint,
        // alongside the fed sources (see `BatchRuntime::materialize_sources`
        // and `BatchBackend::build`), which is what this mimics.
        let result = run(&plan, constant_catalog(&plan));
        assert_eq!(
            rows(result.get("pairs").unwrap()),
            vec![vec![1, 2], vec![3, 4]]
        );
    }

    /// Step 18: a constant carries values of any type the engine stores, not
    /// just the ones that happen to be their own key. Strings are the case that
    /// shows it: the engine compares dictionary codes, so a constant's strings
    /// are interned when the runtime encodes it and decoded again on the way
    /// out, exactly like a fed row's.
    #[test]
    fn s18_a_constant_carries_every_type_the_engine_stores() {
        let words = table_schema("words", [("w", PlanType::String), ("n", PlanType::I64)], []);
        let constant =
            ConstantExpr::set(words, [tuple!("ann", -5i64), tuple!("bob", 30i64)]).unwrap();
        let plan = lower_plan(vec![let_rel("words", constant), out("words")]).unwrap();

        assert_eq!(
            plan.constants[0].schema.types(),
            vec![ScalarType::String, ScalarType::Iint]
        );

        let result = run(&plan, constant_catalog(&plan));
        assert_eq!(
            result.rows_of("words").unwrap(),
            vec![
                vec![Value::String("ann".into()), Value::Iint(-5)],
                vec![Value::String("bob".into()), Value::Iint(30)],
            ]
        );
    }

    /// Step 19: where the plan's constants and a coln-batch base table do not
    /// line up, lowering says so instead of quietly dropping copies or rows.
    #[test]
    fn s19_a_constant_this_backend_cannot_represent_fails_loudly() {
        // This backend lowers constants as sets for now, so copies have
        // nowhere to go.
        let twice = ConstantExpr::set(
            table_schema("ones", [("a", PlanType::U64)], []),
            [tuple!(1u64), tuple!(1u64)],
        )
        .unwrap();
        let err = lower_plan(vec![let_rel("ones", twice)]).unwrap_err();
        assert!(format!("{err:#}").contains("sets"));

        // The unit relation holds one row without columns, which this backend
        // does not lower yet.
        let err = lower_plan(vec![let_rel("unit", ConstantExpr::unit())]).unwrap_err();
        assert!(format!("{err:#}").contains("a row without columns"));

        // `Null` is the one plan type the engine does not store, in a constant
        // as much as in a schema or a fed row.
        let nulls = ConstantExpr::set(
            table_schema("nulls", [("n", PlanType::Null)], []),
            [TupleValue::new(vec![ScalarTypedValue::Null(())])],
        )
        .unwrap();
        let err = lower_plan(vec![let_rel("nulls", nulls)]).unwrap_err();
        assert!(format!("{err:#}").contains("does not store null values"));
    }

    /// Step 20: an output bound to a variable, `var x = Output(..)`, as the
    /// FLIR frontend writes every result. The variable binds to the tapped
    /// relation, so later statements can read it, and the tap is a sink.
    #[test]
    fn s20_an_output_can_initialize_a_variable() {
        let plan = lower_plan(vec![
            let_rel(
                "targets",
                OutputExpr {
                    relation: Expr::from(ProjectionExpr {
                        relation: Expr::from(SourceExpr::new(src("edge"))),
                        attributes: named_columns(&[("node", "to")]),
                    }),
                    id: SinkId::from("targets"),
                    kind: OutputKind::Channel,
                },
            ),
            let_rel(
                "loops",
                OutputExpr {
                    relation: var("targets"),
                    id: SinkId::from("loops"),
                    kind: OutputKind::Channel,
                },
            ),
        ])
        .unwrap();

        assert_eq!(plan.outputs["targets"], "targets");
        // Reading the variable reads the tapped relation, not a copy.
        assert_eq!(plan.outputs["loops"], "targets");

        let result = run(&plan, {
            let mut edb = Catalog::new();
            edb.insert(rel("edge", ["from", "to"], &[(0, 1), (1, 2)]));
            edb
        });
        assert_eq!(rows(result.get("targets").unwrap()), vec![vec![1], vec![2]]);
    }

    /// Step 21: a fixed point step that names a relation before its result,
    /// as the FLIR frontend writes one per recursive rule. The named relation
    /// is derived from the accumulator and feeds it back, so both recurse
    /// together; outside the step its name is unknown.
    #[test]
    fn s21_a_fixed_point_step_can_name_intermediate_relations() {
        let closure = |after: Vec<Stmt>| {
            let mut stmts = vec![
                let_rel("edges", SourceExpr::new(src("edge"))),
                let_rel(
                    "closure",
                    FixedPointIterExpr {
                        accumulators: vec![("cur".to_string(), var("edges"))],
                        step: BlockStmt {
                            stmts: vec![
                                let_rel(
                                    "walked",
                                    EquiJoinExpr {
                                        left: Expr::from(AliasExpr {
                                            relation: var("cur"),
                                            alias: "walk".to_string(),
                                        }),
                                        right: Expr::from(AliasExpr {
                                            relation: var("edges"),
                                            alias: "step".to_string(),
                                        }),
                                        on: vec![(var("to"), var("from"))],
                                        attributes: Some(named_columns(&[
                                            ("from", "walk.from"),
                                            ("to", "step.to"),
                                        ])),
                                    },
                                ),
                                Stmt::from(ExprStmt {
                                    expr: Expr::from(TupleExpr {
                                        elements: vec![var("walked")],
                                    }),
                                }),
                            ],
                        },
                    },
                ),
                let_rel(
                    "closure_set",
                    GetIndexExpr {
                        target: var("closure"),
                        index: lit(0),
                    },
                ),
            ];
            stmts.extend(after);
            lower_plan(stmts)
        };

        let plan = closure(vec![out("closure_set")]).unwrap();
        let result = run(&plan, {
            let mut edb = Catalog::new();
            edb.insert(rel("edge", ["from", "to"], &[(0, 1), (1, 2), (2, 3)]));
            edb
        });
        assert_eq!(
            rows(result.get("closure").unwrap()),
            vec![
                vec![0, 1],
                vec![0, 2],
                vec![0, 3],
                vec![1, 2],
                vec![1, 3],
                vec![2, 3],
            ]
        );

        let err = closure(vec![out("walked")]).unwrap_err();
        assert!(format!("{err:#}").contains("walked"), "{err:#}");
    }

    /// Step 22: mutual recursion. A fixed point with two accumulators defines
    /// two relations that read each other: walks of odd length extend walks
    /// of even length by an edge and the other way round. The even walks
    /// start out empty, as the FLIR frontend seeds a member without a base
    /// rule. The fixed point is a 2-tuple, read by index.
    #[test]
    fn s22_two_accumulators_recurse_together() {
        let step = |walk: &str| {
            Expr::from(EquiJoinExpr {
                left: Expr::from(AliasExpr {
                    relation: var(walk),
                    alias: "walk".to_string(),
                }),
                right: Expr::from(AliasExpr {
                    relation: var("edges"),
                    alias: "step".to_string(),
                }),
                on: vec![(var("to"), var("from"))],
                attributes: Some(named_columns(&[("from", "walk.from"), ("to", "step.to")])),
            })
        };
        let edge_schema = test_sources()[&src("edge")].clone();
        let plan = lower_plan(vec![
            let_rel("edges", SourceExpr::new(src("edge"))),
            let_rel(
                "walks",
                FixedPointIterExpr {
                    accumulators: vec![
                        ("odd".to_string(), var("edges")),
                        (
                            "even".to_string(),
                            Expr::from(ConstantExpr::empty(edge_schema)),
                        ),
                    ],
                    step: BlockStmt {
                        stmts: vec![Stmt::from(ExprStmt {
                            expr: Expr::from(TupleExpr {
                                elements: vec![step("even"), step("odd")],
                            }),
                        })],
                    },
                },
            ),
            let_rel(
                "odd_walks",
                GetIndexExpr {
                    target: var("walks"),
                    index: lit(0),
                },
            ),
            let_rel(
                "even_walks",
                GetIndexExpr {
                    target: var("walks"),
                    index: lit(1),
                },
            ),
            out("odd_walks"),
            out("even_walks"),
        ])
        .unwrap();

        // The empty seed is a constant, which the runtime materializes
        // alongside the sources (see s17).
        let result = run(&plan, {
            let mut edb = constant_catalog(&plan);
            edb.insert(rel("edge", ["from", "to"], &[(0, 1), (1, 2), (2, 3)]));
            edb
        });
        let walks = |output: &str| rows(result.get(&plan.outputs[output]).unwrap());
        assert_eq!(
            walks("odd_walks"),
            vec![vec![0, 1], vec![0, 3], vec![1, 2], vec![2, 3]]
        );
        assert_eq!(walks("even_walks"), vec![vec![0, 2], vec![1, 3]]);
    }

    /// Step 23: an anti join is a rule that adds every left row and one that
    /// takes the matched ones away. Row 1 of `r` goes once, although it matches
    /// two rows of `s`. An anti join over another is how the frontend writes a
    /// rule body with two negated atoms.
    #[test]
    fn s23_an_anti_join_subtracts_the_matched_rows() {
        let anti_join = |left: Expr, right: &str, column: &str| {
            Expr::from(AntiJoinExpr {
                left,
                right: Expr::from(SourceExpr::new(src(right))),
                on: vec![(var("a"), var(column))],
            })
        };
        let not_in_s = anti_join(Expr::from(SourceExpr::new(src("r"))), "s", "c");
        let plan = lower_plan(vec![
            let_rel("kept", anti_join(not_in_s, "edge", "from")),
            out("kept"),
        ])
        .unwrap();

        let result = run(&plan, {
            let mut edb = Catalog::new();
            edb.insert(rel("r", ["a", "b"], &[(1, 10), (2, 20), (3, 30)]));
            edb.insert(rel("s", ["c", "d"], &[(1, 100), (1, 101)]));
            edb.insert(rel("edge", ["from", "to"], &[(3, 0)]));
            edb
        });
        assert_eq!(rows(result.get("kept").unwrap()), vec![vec![2, 20]]);
    }

    /// Step 24: a recursion cannot subtract. An anti join that takes part in
    /// one lowers like any other, but the engine refuses to run the program.
    #[test]
    fn s24_an_anti_join_in_a_recursion_is_refused() {
        let plan = lower_plan(vec![
            let_rel("edges", SourceExpr::new(src("edge"))),
            let_rel(
                "walks",
                FixedPointIterExpr {
                    accumulators: vec![("cur".to_string(), var("edges"))],
                    step: BlockStmt {
                        stmts: vec![Stmt::from(ExprStmt {
                            expr: Expr::from(TupleExpr {
                                elements: vec![Expr::from(AntiJoinExpr {
                                    left: var("cur"),
                                    right: Expr::from(SourceExpr::new(src("r"))),
                                    on: vec![(var("from"), var("a"))],
                                })],
                            }),
                        })],
                    },
                },
            ),
        ])
        .unwrap();

        let mut edb = Catalog::new();
        edb.insert(rel("edge", ["from", "to"], &[(0, 1)]));
        edb.insert(rel("r", ["a", "b"], &[(0, 0)]));
        let error = fixpoint::semi_naive(&plan.program, &edb, generic_join::execute as Exec)
            .err()
            .expect("the engine must not run this");
        assert!(error.to_string().contains("cannot take rows away"));
    }
}
