// SPDX-FileCopyrightText: 2026 Coln contributors
//
// SPDX-License-Identifier: Apache-2.0 OR MIT

use crate::{
    error::SyntaxError,
    host::{
        expr::{
            AssignExpr, BinaryExpr, CallExpr, Expr, ExprVisitor, FunctionExpr, GetIndexExpr,
            GroupingExpr, Literal, LiteralExpr, TupleExpr, UnaryExpr, VarExpr,
        },
        function::FunctionType,
        operator::Operator,
        resolver::ScopeStack,
        stmt::{BlockStmt, ExprStmt, Stmt, StmtVisitor, VarStmt},
        tuple::TupleType,
    },
    relational::{
        catalog::Catalog,
        expr::{
            Aggregate, AggregateExpr, AliasExpr, AntiJoinExpr, CartesianProductExpr, ConstantExpr,
            DifferenceExpr, DistinctExpr, EquiJoinExpr, FixedPointIterExpr, MultiWayEquiJoinExpr,
            OutputExpr, ProjectionExpr, RelExpr, RelExprVisitor, SelectionExpr, SourceExpr,
            UnionExpr,
        },
        relation::RelationType,
    },
    scalarial::ScalarType,
};
use std::collections::HashMap;
use std::fmt;

macro_rules! assert_type {
    ($value:expr, $variant:path) => {
        match $value {
            $variant(inner) => Ok(inner),
            _ => Err(SyntaxError::new(format!(
                "expected {} type, got: {}",
                stringify!($variant:path), $value
            ))),
        }
    };
}

/// This is "get me the type of this part of the AST but don't type check it".
pub struct TypeResolver<'a> {
    /// What the plan's [`SourceExpr`] leaves name: a leaf carries only a
    /// [`SourceId`](crate::relational::expr::SourceId), so this is where the
    /// type of an extensional relation comes from.
    ///
    /// It sits on the resolver rather than in [`TypeResolverContext`] because
    /// the context is per-traversal scope state, while the catalog is fixed for
    /// the whole run.
    catalog: &'a dyn Catalog,
}

impl<'a> TypeResolver<'a> {
    pub fn new(catalog: &'a dyn Catalog) -> Self {
        Self { catalog }
    }
    pub fn resolve<'b>(
        &mut self,
        stmts: impl IntoIterator<Item = &'b Stmt>,
        ctx: VisitorCtx,
    ) -> Result<Option<ExprType>, SyntaxError> {
        // Ensure we have a global scope before resolving.
        debug_assert!(ctx.scopes.just_global());
        // We do not call `visit_block` here because the root scope is created
        // in the `ScopeStack` constructor and should remain intact across
        // multiple calls to `resolve`.
        let ret = self.visit_stmts(stmts, ctx);
        // Ensure we have a global scope after resolving.
        debug_assert!(ctx.scopes.just_global());
        ret
    }
    pub fn resolve_expr(&mut self, expr: &Expr, ctx: VisitorCtx) -> VisitorResult {
        self.visit_expr(expr, ctx)
    }
    pub fn resolve_stmt(&mut self, stmt: &Stmt, ctx: VisitorCtx) -> VisitorResult {
        self.visit_stmt(stmt, ctx)
    }
    fn visit_stmts<'b>(
        &mut self,
        stmts: impl IntoIterator<Item = &'b Stmt>,
        ctx: VisitorCtx,
    ) -> Result<Option<ExprType>, SyntaxError> {
        stmts
            .into_iter()
            .try_fold(None, |_prev, stmt| Ok(Some(self.resolve_stmt(stmt, ctx)?)))
    }
    fn const_eval_uint(&self, expr: &Expr) -> Option<u64> {
        match expr {
            Expr::Literal(literal) => match literal.value {
                Literal::U64(n) => Some(n),
                _ => None,
            },
            Expr::Grouping(grouping) => self.const_eval_uint(&grouping.expr),
            Expr::Binary(binary) => {
                let left = self.const_eval_uint(&binary.left)?;
                let right = self.const_eval_uint(&binary.right)?;

                match binary.operator {
                    Operator::Addition => left.checked_add(right),
                    Operator::Subtraction => left.checked_sub(right),
                    Operator::Multiplication => left.checked_mul(right),
                    Operator::Division => left.checked_div(right),
                    _ => None,
                }
            }
            _ => None,
        }
    }
}

type VisitorCtx<'a, 'b> = &'a mut TypeResolverContext<'b>;
type VisitorResult = Result<ExprType, SyntaxError>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExprType {
    Scalar(ScalarType),
    Relation(RelationType),
    Function(FunctionType),
    Tuple(TupleType),
}

impl fmt::Display for ExprType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ExprType::Scalar(scalar_type) => write!(f, "{scalar_type}"),
            ExprType::Relation(relation_type) => write!(f, "{relation_type}"),
            ExprType::Function(function_type) => write!(f, "{function_type}"),
            ExprType::Tuple(tuple_type) => write!(f, "{tuple_type}"),
        }
    }
}

pub struct TypeResolverContext<'a> {
    scopes: ScopeStack<ExprType>,
    tuple_vars: &'a mut HashMap<String, ScalarType>,
}

impl TypeResolverContext<'_> {
    pub fn new<'a>(tuple_vars: &'a mut HashMap<String, ScalarType>) -> TypeResolverContext<'a> {
        TypeResolverContext {
            scopes: ScopeStack::new(),
            tuple_vars,
        }
    }
    fn begin_tuple_context(&mut self, relation_type: RelationType) {
        *self.tuple_vars = relation_type.into_tuple_vars();
    }
    fn get_type(&self, of: &str) -> Option<ExprType> {
        self.tuple_vars
            .get(of)
            .map(|scalar_type| ExprType::Scalar(*scalar_type))
            .or_else(|| {
                for scope in self.scopes.iter() {
                    if let Some(var_type) = scope.get(of) {
                        return Some(var_type.clone());
                    }
                }
                None
            })
    }
    fn end_tuple_context(&mut self) {
        self.tuple_vars.clear();
    }
}

impl TypeResolver<'_> {
    /// A helper method to deal with projections.
    fn visit_projection_attributes(
        &mut self,
        relation_type: RelationType,
        attributes: Option<&Vec<(String, Expr)>>,
        ctx: VisitorCtx,
    ) -> VisitorResult {
        let relation_type = if let Some(attributes) = attributes {
            ctx.begin_tuple_context(relation_type);
            let relation_type = attributes
                .iter()
                .map(|(name, expr)| {
                    self.visit_expr(expr, ctx).and_then(|expr_type| {
                        Ok((name, assert_type!(expr_type, ExprType::Scalar)?))
                    })
                })
                .collect::<Result<RelationType, _>>()?;
            ctx.end_tuple_context();
            relation_type
        } else {
            relation_type
        };
        Ok(ExprType::Relation(relation_type))
    }
}

impl ExprVisitor<VisitorResult, VisitorCtx<'_, '_>> for TypeResolver<'_> {
    fn visit_literal_expr(&mut self, expr: &LiteralExpr, ctx: VisitorCtx) -> VisitorResult {
        Ok(ExprType::from(&expr.value))
    }

    fn visit_tuple_expr(&mut self, expr: &TupleExpr, ctx: VisitorCtx<'_, '_>) -> VisitorResult {
        let element_types = expr
            .elements
            .iter()
            .map(|expr| self.visit_expr(expr, ctx))
            .collect::<Result<Vec<ExprType>, _>>()?;
        Ok(ExprType::Tuple(TupleType::from(element_types)))
    }

    fn visit_get_index_expr(
        &mut self,
        expr: &GetIndexExpr,
        ctx: VisitorCtx<'_, '_>,
    ) -> VisitorResult {
        let index_type = self.visit_expr(&expr.index, ctx).and_then(|expr_type| {
            let scalar_type = assert_type!(expr_type, ExprType::Scalar)?;
            match scalar_type {
                ScalarType::U64 => Ok(scalar_type),
                _ => Err(SyntaxError::new(format!(
                    "expected {} type, got: {}",
                    ScalarType::U64,
                    scalar_type
                ))),
            }
        })?;

        match self.visit_expr(&expr.target, ctx)? {
            ExprType::Tuple(tuple_type) => {
                let const_index = self
                    .const_eval_uint(&expr.index)
                    .ok_or(SyntaxError::new("cannot compute tuple index statically"))?;
                tuple_type
                    .element_type(const_index as usize)
                    .ok_or(SyntaxError::new(format!(
                        "{} at index {const_index} is out of bounds.",
                        tuple_type.display_compact()
                    )))
                    .cloned()
            }
            expr_type => Err(SyntaxError::new(format!("cannot index {expr_type}"))),
        }
    }

    fn visit_grouping_expr(&mut self, expr: &GroupingExpr, ctx: VisitorCtx) -> VisitorResult {
        self.visit_expr(&expr.expr, ctx)
    }

    fn visit_binary_expr(&mut self, expr: &BinaryExpr, ctx: VisitorCtx) -> VisitorResult {
        self.visit_expr(&expr.left, ctx).and_then(|left_type| {
            let right_type = self.visit_expr(&expr.right, ctx)?;
            // Maybe don't perform real type checking here, just obtain the type
            // from the left expr.
            if left_type == right_type {
                Ok(left_type)
            } else {
                Err(SyntaxError::new("Incompatible types"))
            }
        })
    }

    fn visit_unary_expr(&mut self, expr: &UnaryExpr, ctx: VisitorCtx) -> VisitorResult {
        match expr.operator {
            Operator::Not => {
                // The NOT operator always returns a boolean.
                Ok(ExprType::Scalar(ScalarType::Bool))
            }
            _ => {
                // For other operators, we just return the type of the operand.
                self.visit_expr(&expr.operand, ctx)
            }
        }
    }

    fn visit_var_expr(&mut self, expr: &VarExpr, ctx: VisitorCtx) -> VisitorResult {
        let name = &expr.name;
        ctx.get_type(name)
            .ok_or_else(|| SyntaxError::new(format!("Variable {name} not found")))
    }

    fn visit_assign_expr(&mut self, expr: &AssignExpr, ctx: VisitorCtx) -> VisitorResult {
        // We return the type of the value that is being assigned.
        self.visit_expr(&expr.value, ctx)
    }

    fn visit_function_expr(&mut self, expr: &FunctionExpr, ctx: VisitorCtx) -> VisitorResult {
        // Produces the function's type but this requires a visitor over statements, too.
        todo!("Function exprs' type");
    }

    fn visit_call_expr(&mut self, expr: &CallExpr, ctx: VisitorCtx) -> VisitorResult {
        // Produces the function's return type.
        match self.visit_expr(&expr.callee, ctx)? {
            ExprType::Function(function_type) => Ok(*function_type.return_type),
            _ => Err(SyntaxError::new("Callee has non-function type")),
        }
    }

    fn visit_relational_expr(&mut self, expr: &RelExpr, ctx: VisitorCtx) -> VisitorResult {
        self.visit_rel(expr, ctx)
    }
}

impl RelExprVisitor<VisitorResult, VisitorCtx<'_, '_>> for TypeResolver<'_> {
    fn visit_source_expr(&mut self, expr: &SourceExpr, ctx: VisitorCtx) -> VisitorResult {
        // The leaf names its relation; the catalog says what that relation is.
        let schema = self.catalog.source_schema(&expr.id).ok_or_else(|| {
            SyntaxError::new(format!(
                "Source '{}' is not described by the catalog this plan is typed against",
                expr.id
            ))
        })?;
        Ok(ExprType::Relation(RelationType::from(schema.as_ref())))
    }

    fn visit_constant_expr(&mut self, expr: &ConstantExpr, ctx: VisitorCtx) -> VisitorResult {
        // The leaf carries its own schema, so no catalog is consulted.
        Ok(ExprType::Relation(RelationType::from(expr.schema())))
    }

    fn visit_output_expr(&mut self, expr: &OutputExpr, ctx: VisitorCtx) -> VisitorResult {
        // Output is a pass-through tap; its type is its inner relation's type.
        self.visit_expr(&expr.relation, ctx)
    }

    fn visit_alias_expr(&mut self, expr: &AliasExpr, ctx: VisitorCtx) -> VisitorResult {
        self.visit_expr(&expr.relation, ctx)
    }

    fn visit_distinct_expr(&mut self, expr: &DistinctExpr, ctx: VisitorCtx) -> VisitorResult {
        self.visit_expr(&expr.relation, ctx)
    }

    fn visit_union_expr(&mut self, expr: &UnionExpr, ctx: VisitorCtx) -> VisitorResult {
        let first = expr
            .relations
            .first()
            .ok_or_else(|| SyntaxError::new("Union expr with no operands"))?;
        self.visit_expr(first, ctx)
    }

    fn visit_difference_expr(&mut self, expr: &DifferenceExpr, ctx: VisitorCtx) -> VisitorResult {
        // We just take the left's schema, even though we could take right's schema
        // equally well.
        self.visit_expr(&expr.left, ctx)
    }

    fn visit_selection_expr(&mut self, expr: &SelectionExpr, ctx: VisitorCtx) -> VisitorResult {
        // Selections don't alter the schema.
        self.visit_expr(&expr.relation, ctx)
    }

    fn visit_projection_expr(&mut self, expr: &ProjectionExpr, ctx: VisitorCtx) -> VisitorResult {
        let relation_type = self
            .visit_expr(&expr.relation, ctx)
            .and_then(|expr_type| assert_type!(expr_type, ExprType::Relation))?;
        self.visit_projection_attributes(relation_type, Some(&expr.attributes), ctx)
    }

    fn visit_cartesian_product_expr(
        &mut self,
        expr: &CartesianProductExpr,
        ctx: VisitorCtx,
    ) -> VisitorResult {
        self.visit_equi_join_expr(&expr.inner, ctx)
    }

    fn visit_equi_join_expr(&mut self, expr: &EquiJoinExpr, ctx: VisitorCtx) -> VisitorResult {
        let left_relation_type = self
            .visit_expr(&expr.left, ctx)
            .and_then(|expr_type| assert_type!(expr_type, ExprType::Relation))?;
        let right_relation_type = self
            .visit_expr(&expr.right, ctx)
            .and_then(|expr_type| assert_type!(expr_type, ExprType::Relation))?;
        let joined = left_relation_type.join(right_relation_type);
        self.visit_projection_attributes(joined, expr.attributes.as_ref(), ctx)
    }

    fn visit_multi_way_equi_join_expr(
        &mut self,
        expr: &MultiWayEquiJoinExpr,
        ctx: VisitorCtx<'_, '_>,
    ) -> VisitorResult {
        let mut relations = expr.relations.iter();
        let first_relation_type = relations
            .next()
            .ok_or_else(|| SyntaxError::new("Multi way equi join with no operands"))
            .and_then(|first_relation| {
                self.visit_expr(first_relation, ctx)
                    .and_then(|expr_type| assert_type!(expr_type, ExprType::Relation))
            })?;
        let joined = relations.try_fold(first_relation_type, |fold, relation| {
            let relation_type = self
                .visit_expr(relation, ctx)
                .and_then(|expr_type| assert_type!(expr_type, ExprType::Relation))?;
            Ok(fold.join(relation_type))
        })?;
        self.visit_projection_attributes(joined, expr.attributes.as_ref(), ctx)
    }

    fn visit_anti_join_expr(&mut self, expr: &AntiJoinExpr, ctx: VisitorCtx) -> VisitorResult {
        self.visit_expr(&expr.left, ctx)
    }

    fn visit_aggregate_expr(&mut self, expr: &AggregateExpr, ctx: VisitorCtx) -> VisitorResult {
        let relation_type = self
            .visit_expr(&expr.relation, ctx)
            .and_then(|expr_type| assert_type!(expr_type, ExprType::Relation))?;
        // Each output column with the per-row expression to type, if any, and
        // the column's type if the aggregate fixes it: a count is a `u64` (see
        // `Aggregate::Count`) and a sum has its declared result type. Any other
        // column takes its expression's type, which for an extremum is the
        // type of what it yields.
        let columns = expr
            .group_by
            .iter()
            .map(|(name, expr)| (name, Some(expr), None))
            .chain(
                expr.aggregates
                    .iter()
                    .map(|(name, aggregate)| match aggregate {
                        Aggregate::Count => (name, None, Some(ScalarType::U64)),
                        Aggregate::Sum { argument, result } => {
                            (name, Some(argument), Some(*result))
                        }
                        Aggregate::Extremum(extremum) => (name, Some(extremum.yielded()), None),
                    }),
            );
        ctx.begin_tuple_context(relation_type);
        let relation_type = columns
            .map(|(name, expr, fixed)| {
                let typed = expr
                    .map(|expr| {
                        self.visit_expr(expr, ctx)
                            .and_then(|expr_type| assert_type!(expr_type, ExprType::Scalar))
                    })
                    .transpose()?;
                let scalar_type = fixed
                    .or(typed)
                    .expect("Every column has an expression or a fixed type");
                Ok((name, scalar_type))
            })
            .collect::<Result<RelationType, _>>()?;
        ctx.end_tuple_context();
        Ok(ExprType::Relation(relation_type))
    }

    fn visit_fixed_point_iter_expr(
        &mut self,
        expr: &FixedPointIterExpr,
        ctx: VisitorCtx,
    ) -> VisitorResult {
        // We steal each relation's type from its accumulator's type, and the
        // node evaluates to a tuple of them.
        let types = expr
            .accumulators
            .iter()
            .map(|(_, init)| self.visit_expr(init, ctx))
            .collect::<Result<Vec<ExprType>, _>>()?;
        Ok(ExprType::Tuple(TupleType::from(types)))
    }
}

impl From<&Literal> for ExprType {
    fn from(value: &Literal) -> Self {
        Self::Scalar(value.scalar_type())
    }
}

impl StmtVisitor<VisitorResult, VisitorCtx<'_, '_>> for TypeResolver<'_> {
    fn visit_var_stmt(&mut self, stmt: &VarStmt, ctx: VisitorCtx) -> VisitorResult {
        todo!();
    }

    fn visit_expr_stmt(&mut self, stmt: &ExprStmt, ctx: VisitorCtx) -> VisitorResult {
        todo!();
    }

    fn visit_block_stmt(&mut self, stmt: &BlockStmt, ctx: VisitorCtx) -> VisitorResult {
        todo!();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        relational::catalog::SourceSchemas, relational::expr::ConstantExpr,
        test_utils::table_schema,
    };

    fn var(name: &str) -> Expr {
        Expr::from(VarExpr::new(name))
    }

    /// An empty relation with columns `a: u64`, `b: bool` and `c: i64`.
    fn relation() -> Expr {
        Expr::from(ConstantExpr::empty(table_schema(
            "r",
            [
                ("a", ScalarType::U64),
                ("b", ScalarType::Bool),
                ("c", ScalarType::I64),
            ],
            [],
        )))
    }

    fn resolve(expr: &Expr) -> VisitorResult {
        let catalog = SourceSchemas::new();
        let mut tuple_vars = HashMap::new();
        let mut ctx = TypeResolverContext::new(&mut tuple_vars);
        TypeResolver::new(&catalog).resolve_expr(expr, &mut ctx)
    }

    fn relation_type(fields: &[(&str, ScalarType)]) -> ExprType {
        let names: Vec<String> = fields.iter().map(|(name, _)| name.to_string()).collect();
        ExprType::Relation(
            names
                .iter()
                .zip(fields.iter().map(|(_, scalar_type)| *scalar_type))
                .collect(),
        )
    }

    #[test]
    fn an_aggregation_outputs_its_group_by_attributes_then_its_aggregates() {
        let aggregated = Expr::from(
            AggregateExpr::new(
                relation(),
                vec![("k".to_string(), var("a"))],
                vec![
                    ("n".to_string(), Aggregate::count()),
                    ("s".to_string(), Aggregate::sum(var("c"), ScalarType::I64)),
                    ("l".to_string(), Aggregate::min(var("c"))),
                    ("m".to_string(), Aggregate::arg_max(var("a"), var("b"))),
                ],
            )
            .expect("a well-formed aggregation"),
        );
        // The input's columns are gone: only the declared outputs remain. A
        // count is a `u64`, a sum has its declared result type, a plain extremum
        // the type of `by` and an arg extremum the type of its witness.
        assert_eq!(
            resolve(&aggregated).expect("a typeable aggregation"),
            relation_type(&[
                ("k", ScalarType::U64),
                ("n", ScalarType::U64),
                ("s", ScalarType::I64),
                ("l", ScalarType::I64),
                ("m", ScalarType::Bool),
            ])
        );
    }

    #[test]
    fn a_global_aggregation_outputs_only_its_aggregates() {
        let aggregated = Expr::from(
            AggregateExpr::new(
                relation(),
                vec![],
                vec![("n".to_string(), Aggregate::count())],
            )
            .expect("a well-formed aggregation"),
        );
        assert_eq!(
            resolve(&aggregated).expect("a typeable aggregation"),
            relation_type(&[("n", ScalarType::U64)])
        );
    }

    #[test]
    fn an_aggregate_argument_is_typed_against_the_input_row() {
        // `z` is not a column of the input, so there is nothing to type it by.
        let aggregated = Expr::from(
            AggregateExpr::new(
                relation(),
                vec![],
                vec![("s".to_string(), Aggregate::sum(var("z"), ScalarType::I64))],
            )
            .expect("a well-formed aggregation"),
        );
        assert!(resolve(&aggregated).is_err());
    }
}
