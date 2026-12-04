// SPDX-FileCopyrightText: 2026 Coln contributors
//
// SPDX-License-Identifier: Apache-2.0 OR MIT

use super::super::super::relation::{Tuple, TupleValue};
use super::super::schema::{StreamSchema, TupleKey};
use crate::{
    error::BuildError,
    host::InterpreterContext,
    host::expr::Expr,
    scalarial::{RowScalarEngine, ScalarTypedValue},
};

pub fn projection_helper(attributes: &[(String, Expr)]) -> ProjectionStrategy<'_> {
    let requires_projection = attributes
        .iter()
        .any(|(_, expr)| is_pickable(expr).is_none());
    // We disable the pick optimization for now, as it may cause trouble with
    // column ordering.
    let requires_projection = true;

    if requires_projection {
        ProjectionStrategy::Projection(ProjectionHelper::new(attributes))
    } else {
        ProjectionStrategy::Pick(PickHelper::new(attributes))
    }
}

pub enum ProjectionStrategy<'a> {
    Projection(ProjectionHelper),
    Pick(PickHelper<'a>),
}

pub struct ProjectionHelper {
    attributes: Vec<String>,
    maps: Vec<Expr>,
}

impl ProjectionHelper {
    fn new(attributes: &[(String, Expr)]) -> Self {
        let (attributes, maps) = attributes.iter().cloned().unzip();
        Self { attributes, maps }
    }
    // A type alias cannot name the returned closure's `impl Fn` type on stable.
    #[allow(clippy::type_complexity)]
    pub fn prepare<E: RowScalarEngine>(
        self,
        schema: &StreamSchema,
        engine: E,
    ) -> Result<
        (
            StreamSchema,
            impl Fn(InterpreterContext) -> (TupleKey, TupleValue) + Clone + use<E>,
        ),
        BuildError,
    > {
        let schema = schema.project(self.attributes);
        // Compile each attribute expression once, off the per-tuple hot path.
        let programs = self
            .maps
            .iter()
            .map(|map| engine.compile(map))
            .collect::<Result<Vec<_>, _>>()?;
        let projection = move |mut ctx: InterpreterContext| {
            let value: TupleValue = programs
                .iter()
                .map(|program| {
                    ScalarTypedValue::try_from(
                        engine
                            .run(program, &mut ctx)
                            .expect("Runtime error while interpreting projection function"),
                    )
                    .expect("Type error while interpreting projection function")
                })
                .collect();
            (TupleKey::empty(), value)
        };
        Ok((schema, projection))
    }
}

pub struct PickHelper<'a> {
    /// First element is the target name of the attribute.
    /// Second element is the source name of the attribute,
    /// if different from the target name.
    attributes: Vec<(&'a String, Option<&'a String>)>,
}

impl<'a> PickHelper<'a> {
    fn new(attributes: &'a [(String, Expr)]) -> Self {
        let attributes = attributes
            .iter()
            .map(|(target_name, expr)| {
                is_pickable(expr)
                    .map(|source_name| (source_name, Some(target_name)))
                    .expect("Non-pick expression in pick helper")
            })
            .collect();
        Self { attributes }
    }
    pub fn prepare(&self, schema: &StreamSchema) -> StreamSchema {
        schema.pick(&self.attributes)
    }
}

/// If the passed expression is _exclusively_ referencing a **tuple** variable
/// and not containing an alias (that is a "."), `Some` is returned with the
/// variable's name. Otherwise, `None` is returned.
///
/// An alias requires the interpreter to be run to have variables be
/// named according to their alias.
pub fn is_pickable(expr: &Expr) -> Option<&String> {
    match expr {
        // Unresolved variables are variables from a tuple context.
        Expr::Var(inner) => {
            if inner.resolved.is_none() && !inner.name.contains(".") {
                Some(&inner.name)
            } else {
                None
            }
        }
        _ => None,
    }
}
