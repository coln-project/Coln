// SPDX-FileCopyrightText: 2026 Coln contributors
//
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! The central, read-only provider of every entity's [`ColnSchema`] a realm
//! declares, shared by coln-store, coln-query, and coln-bouncer.

use crate::{
    engine::schema_table::{
        ColnSchema, CompilerColIdx, CompilerCols, DerivedView, GroundTable, QueryEngineCol,
        QueryEngineColIdx, StoreEngineCols, Violations,
    },
    ir,
};
use core::fmt;
use either::Either;
use indexmap::{IndexMap, map::Entry};
use std::sync::Arc;

/// The schemas of every entity a [`FlatRealm`](ir::FlatRealm) declares, that
/// is, of its ground tables, its derived views, and its laws' violations,
/// keyed by the entity's name.
///
/// This is the one place schemas are derived from the FLIR. Everyone else
/// reads them from here. It is immutable once built and cheap to clone.
///
/// Names are unique across all kinds of entities. Iterating keeps the order
/// of declaration.
///
/// Two kinds of declarations have no schema in here:
///
/// - An [index](ir::EntityVariant::Index), as it declares no entity of its
///   own (@Vincent to you need it? Is it used yet at all?
///   Not used right now, possibly in the future?)
/// - A law with no consequents, as it holds trivially and hence has no
///   violations to report.
#[derive(Debug, Clone)]
pub struct SchemaStore(Arc<Inner>);

#[derive(Debug)]
struct Inner {
    entities: IndexMap<ir::Path, EntitySchema>,
    /// number of tables, excluding laws
    table_count: usize,
}

/// The schema of any entity, be it a ground table, a derived view, or a law,
/// for when the entity is known by name only.
///
/// Unlike [`RefEntitySchema`], which only covers what a rule may reference,
/// this covers everything a FLIR program can declare.
#[derive(Debug)]
pub enum EntitySchema {
    GroundTable(ColnSchema<GroundTable>),
    DerivedView(ColnSchema<DerivedView>),
    Law(LawSchema),
}

/// The schema of an entity a transaction may _insert_ rows into, that is, a
/// ground table, but neither a derived view nor a law's violations, whose
/// rows are derived.
pub enum InsertableSchema<'a> {
    GroundTable(&'a ColnSchema<GroundTable>),
    // In the future also HashConsTable, that's why here is an enum already.
}

impl InsertableSchema<'_> {
    /// The columns an inserted row supplies values for, in this order. They
    /// exclude the implicit row id, which the store assigns.
    pub fn compiler_cols(&self) -> &CompilerCols {
        match self {
            InsertableSchema::GroundTable(schema) => schema.compiler_cols(),
        }
    }
}

/// The schema of an entity an atom in a rule's body may _reference_, that is,
/// a ground table or a derived view, but not a law's violations.
#[derive(Debug, Clone, Copy)]
pub enum RefEntitySchema<'a> {
    GroundTable(&'a ColnSchema<GroundTable>),
    DerivedView(&'a ColnSchema<DerivedView>),
}

impl fmt::Display for RefEntitySchema<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RefEntitySchema::GroundTable(_) => write!(f, "ground table"),
            RefEntitySchema::DerivedView(_) => write!(f, "derived view"),
        }
    }
}

impl<'a> RefEntitySchema<'a> {
    /// Given a [`CompilerColIdx`] from the FLIR, indexing into the columns of
    /// the compiler view, what are the corresponding column(s) according to
    /// the query engine's view? This translation is necessary because row ids
    /// flatten into two columns from the perspective of the query engine,
    /// hence, a (compiler) index resolving to a row id column can result in
    /// two columns. A (compiler) index to a non row id column results in
    /// exactly one column.
    ///
    /// Returns [`None`] if `idx` is the implicit row id of a derived view,
    /// which has none.
    pub fn resolve_query_cols(
        &self,
        idx: CompilerColIdx,
    ) -> Option<impl ExactSizeIterator<Item = (QueryEngineColIdx, &QueryEngineCol)>> {
        match self {
            RefEntitySchema::GroundTable(ground) => {
                Some(Either::Left(ground.resolve_query_cols(idx)))
            }
            RefEntitySchema::DerivedView(view) => match idx {
                CompilerColIdx::RowId => None,
                CompilerColIdx::Column(idx) => Some(Either::Right(view.resolve_query_cols(idx))),
            },
        }
    }

    /// The declared columns from the compiler's view, without the implicit row id.
    pub fn compiler_cols(&self) -> &'a CompilerCols {
        match self {
            RefEntitySchema::GroundTable(coln_schema) => coln_schema.compiler_cols(),
            RefEntitySchema::DerivedView(coln_schema) => coln_schema.compiler_cols(),
        }
    }

    pub fn storage_cols(&self) -> &'a StoreEngineCols {
        match self {
            RefEntitySchema::GroundTable(coln_schema) => coln_schema.storage_cols(),
            RefEntitySchema::DerivedView(coln_schema) => coln_schema.storage_cols(),
        }
    }

    pub fn primary_key(&self) -> Option<&'a [ir::ColumnIdx]> {
        match self {
            RefEntitySchema::GroundTable(coln_schema) => coln_schema.primary_key(),
            // ? Could derived view have primary key?
            RefEntitySchema::DerivedView(coln_schema) => coln_schema.primary_key(),
        }
    }
}

/// What the [`SchemaStore`] knows about a law: whether its violations abort
/// a transaction, and their schema.
#[derive(Debug)]
pub struct LawSchema {
    kind: ir::RuleVariant,
    violations: ColnSchema<Violations>,
}

impl LawSchema {
    /// Whether a violation of the law aborts a transaction or is only
    /// reported.
    pub fn kind(&self) -> ir::RuleVariant {
        self.kind
    }
    /// The schema of the law's violations. See
    /// [`ir::Rule::violation_vars`] for which columns it has.
    pub fn violations(&self) -> &ColnSchema<Violations> {
        &self.violations
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SchemaError {
    #[error("'{0}' is declared more than once")]
    DuplicateEntity(ir::Path),
}

impl TryFrom<&ir::FlatRealm> for SchemaStore {
    type Error = SchemaError;

    fn try_from(realm: &ir::FlatRealm) -> Result<Self, Self::Error> {
        let tables = realm.tables.iter().filter_map(|table| {
            let entity = match table.table.entity_variant {
                ir::EntityVariant::Table => {
                    EntitySchema::GroundTable(Option::from(&table.table).expect("a ground table"))
                }
                ir::EntityVariant::View { .. } => {
                    EntitySchema::DerivedView(Option::from(&table.table).expect("a derived view"))
                }
                ir::EntityVariant::Index { .. } => return None,
            };
            Some((&table.path, entity))
        });
        let laws = realm
            .rules
            .iter()
            .filter(|law| !law.rule.consequents.is_empty())
            .map(|law| {
                let violations = ColnSchema::for_law(
                    law.rule.violation_vars().map(|(_, (name, ty))| (name, ty)),
                );
                let schema = LawSchema {
                    kind: law.rule.rule_variant,
                    violations,
                };
                (&law.path, EntitySchema::Law(schema))
            });

        let mut entities = IndexMap::new();
        for (path, entity) in tables.chain(laws) {
            match entities.entry(path.clone()) {
                Entry::Occupied(_) => return Err(SchemaError::DuplicateEntity(path.clone())),
                Entry::Vacant(slot) => slot.insert(entity),
            };
        }
        Ok(SchemaStore(Arc::new(Inner {
            entities,
            table_count: realm.tables.len(),
        })))
    }
}

impl SchemaStore {
    pub fn table_count(&self) -> usize {
        self.0.table_count
    }

    /// The schema of `entity`, whichever kind of entity it is.
    pub fn get(&self, entity: &ir::Path) -> Option<&EntitySchema> {
        self.0.entities.get(entity)
    }
    /// The schema of `entity` if a rule may reference it, that is, if it is a
    /// ground table or a derived view.
    pub fn referenceable(&self, entity: &ir::Path) -> Option<RefEntitySchema<'_>> {
        match self.get(entity)? {
            EntitySchema::GroundTable(schema) => Some(RefEntitySchema::GroundTable(schema)),
            EntitySchema::DerivedView(schema) => Some(RefEntitySchema::DerivedView(schema)),
            EntitySchema::Law(_) => None,
        }
    }
    /// The schema of `entity` if a transaction may insert rows into it, that
    /// is, if it is a ground table.
    pub fn insertable(&self, entity: &ir::Path) -> Option<InsertableSchema<'_>> {
        match self.get(entity)? {
            EntitySchema::GroundTable(schema) => Some(InsertableSchema::GroundTable(schema)),
            EntitySchema::DerivedView(_) | EntitySchema::Law(_) => None,
        }
    }
    /// The schema of the ground table `entity`, if it is one.
    pub fn ground_table(&self, entity: &ir::Path) -> Option<&ColnSchema<GroundTable>> {
        match self.get(entity)? {
            EntitySchema::GroundTable(schema) => Some(schema),
            _ => None,
        }
    }
    /// The schema of the derived view `entity`, if it is one.
    pub fn derived_view(&self, entity: &ir::Path) -> Option<&ColnSchema<DerivedView>> {
        match self.get(entity)? {
            EntitySchema::DerivedView(schema) => Some(schema),
            _ => None,
        }
    }
    /// The schema of the law `entity`, if it is one.
    pub fn law(&self, entity: &ir::Path) -> Option<&LawSchema> {
        match self.get(entity)? {
            EntitySchema::Law(schema) => Some(schema),
            _ => None,
        }
    }
    /// Every entity, in the order of declaration.
    pub fn iter(&self) -> impl Iterator<Item = (&ir::Path, &EntitySchema)> {
        self.0.entities.iter()
    }
    /// Every ground table, in the order of declaration.
    pub fn ground_tables(&self) -> impl Iterator<Item = (&ir::Path, &ColnSchema<GroundTable>)> {
        self.iter().filter_map(|(path, schema)| match schema {
            EntitySchema::GroundTable(schema) => Some((path, schema)),
            _ => None,
        })
    }
    /// Every derived view, in the order of declaration.
    pub fn derived_views(&self) -> impl Iterator<Item = (&ir::Path, &ColnSchema<DerivedView>)> {
        self.iter().filter_map(|(path, schema)| match schema {
            EntitySchema::DerivedView(schema) => Some((path, schema)),
            _ => None,
        })
    }
    /// Every law, in the order of declaration.
    pub fn laws(&self) -> impl Iterator<Item = (&ir::Path, &LawSchema)> {
        self.iter().filter_map(|(path, schema)| match schema {
            EntitySchema::Law(schema) => Some((path, schema)),
            _ => None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        engine::schema_table::CompilerColIdx,
        ir::{Atom, BuiltinTy, ColType, ColumnEntry, El, Materialization, Path, Prop, ValueEntry},
    };

    fn int() -> ColType {
        ColType::BuiltinTy {
            builtin_ty: BuiltinTy::BuiltinInt,
        }
    }

    fn row_id_of(target: &str) -> ColType {
        ColType::RowId {
            path: Path::from(target),
        }
    }

    fn entity(
        path: &str,
        entity_variant: ir::EntityVariant,
        columns: &[(&str, ColType)],
    ) -> ir::TableEntry {
        ir::TableEntry {
            path: Path::from(path),
            table: ir::Schema {
                entity_variant,
                columns: columns
                    .iter()
                    .map(|(name, col_type)| ColumnEntry {
                        path: Path::from(*name),
                        col_type: col_type.clone(),
                    })
                    .collect(),
                primary_key: None,
            },
        }
    }

    fn table(path: &str, columns: &[(&str, ColType)]) -> ir::TableEntry {
        entity(path, ir::EntityVariant::Table, columns)
    }

    fn view(path: &str, columns: &[(&str, ColType)]) -> ir::TableEntry {
        let materialization = Materialization::Materialized;
        entity(path, ir::EntityVariant::View { materialization }, columns)
    }

    fn atom(entity: &str, row_id: Option<El>, values: &[ir::VarIdx]) -> Prop {
        Prop::Atom {
            atom: Atom {
                entity: Path::from(entity),
                row_id,
                values: (0..)
                    .zip(values)
                    .map(|(column, index)| ValueEntry {
                        column,
                        term: El::Var { index: *index },
                    })
                    .collect(),
            },
        }
    }

    fn law(
        path: &str,
        vars: &[(&str, ColType)],
        antecedents: Vec<Prop>,
        consequents: Vec<Prop>,
    ) -> ir::RuleEntry {
        ir::RuleEntry {
            path: Path::from(path),
            rule: ir::Rule {
                rule_variant: ir::RuleVariant::Enforced,
                vars: vars
                    .iter()
                    .map(|(name, ty)| (Path::from(*name), ty.clone()))
                    .collect(),
                antecedents,
                consequents,
            },
        }
    }

    fn realm(tables: Vec<ir::TableEntry>, rules: Vec<ir::RuleEntry>) -> ir::FlatRealm {
        ir::FlatRealm {
            tables,
            definitions: vec![],
            rules,
        }
    }

    fn compiler_col_names<M: crate::engine::schema_table::RowIdMode>(
        schema: &ColnSchema<M>,
    ) -> Vec<&str> {
        schema
            .compiler_cols()
            .inner()
            .iter()
            .map(|col| col.name().as_ref())
            .collect()
    }

    /// `u(ref = r) => t(row_id = r, a = y)`: every `u` references some `t`.
    /// The violations list the row id `r` but not `y`, which only the
    /// consequent binds.
    #[test]
    fn a_law_s_violations_list_the_row_id_but_not_an_existential() {
        let schemas = SchemaStore::try_from(&realm(
            vec![
                table("t", &[("a", int())]),
                table("u", &[("ref", row_id_of("t"))]),
            ],
            vec![law(
                "law",
                &[("r", row_id_of("t")), ("y", int())],
                vec![atom("u", None, &[0])],
                vec![atom("t", Some(El::Var { index: 0 }), &[1])],
            )],
        ))
        .expect("a valid realm");

        let law = schemas.law(&Path::from("law")).expect("law has a schema");
        assert!(matches!(law.kind(), ir::RuleVariant::Enforced));
        let violations = law.violations();
        assert_eq!(compiler_col_names(violations), ["r"]);
        let query: Vec<&str> = violations
            .query_cols()
            .inner()
            .iter()
            .map(|col| col.name().as_ref())
            .collect();
        assert_eq!(query, ["r.RowIdHash", "r.RowIdCtr"]);
        assert!(violations.primary_key().is_none());
    }

    #[test]
    fn accessors_tell_the_kinds_of_entities_apart() {
        let schemas = SchemaStore::try_from(&realm(
            vec![table("t", &[("a", int())]), view("v", &[("a", int())])],
            vec![law(
                "m",
                &[("x", int())],
                vec![atom("t", None, &[0])],
                vec![atom("v", None, &[0])],
            )],
        ))
        .expect("a valid realm");
        let [t, v, m, nope] = ["t", "v", "m", "nope"].map(Path::from);

        assert!(matches!(
            schemas.get(&t),
            Some(EntitySchema::GroundTable(_))
        ));
        assert!(matches!(
            schemas.get(&v),
            Some(EntitySchema::DerivedView(_))
        ));
        assert!(matches!(schemas.get(&m), Some(EntitySchema::Law(_))));
        assert!(schemas.get(&nope).is_none());

        assert!(schemas.ground_table(&t).is_some());
        assert!(schemas.ground_table(&v).is_none());
        assert!(schemas.derived_view(&v).is_some());
        assert!(schemas.derived_view(&m).is_none());
        assert!(schemas.law(&m).is_some());
        assert!(schemas.law(&t).is_none());

        assert!(matches!(
            schemas.referenceable(&t),
            Some(RefEntitySchema::GroundTable(_))
        ));
        assert!(matches!(
            schemas.referenceable(&v),
            Some(RefEntitySchema::DerivedView(_))
        ));
        assert!(schemas.referenceable(&m).is_none());
        assert!(schemas.referenceable(&nope).is_none());

        assert!(matches!(
            schemas.insertable(&t),
            Some(InsertableSchema::GroundTable(_))
        ));
        assert!(schemas.insertable(&v).is_none());
        assert!(schemas.insertable(&m).is_none());
        assert!(schemas.insertable(&nope).is_none());

        // Only a ground table has an implicit row id to resolve.
        let t = schemas.ground_table(&t).expect("checked");
        assert_eq!(t.resolve_query_cols(CompilerColIdx::RowId).len(), 2);
    }

    #[test]
    fn a_name_is_unique_across_kinds_of_entities() {
        let error = SchemaStore::try_from(&realm(
            vec![table("t", &[("a", int())])],
            vec![law(
                "t",
                &[("x", int())],
                vec![atom("t", None, &[0])],
                vec![atom("t", None, &[0])],
            )],
        ))
        .expect_err("a law named like a table is rejected");
        assert!(matches!(error, SchemaError::DuplicateEntity(path) if path == Path::from("t")));
    }

    #[test]
    fn a_law_with_no_consequent_has_no_schema() {
        let schemas = SchemaStore::try_from(&realm(
            vec![table("t", &[("a", int())])],
            vec![law(
                "m",
                &[("x", int())],
                vec![atom("t", None, &[0])],
                vec![],
            )],
        ))
        .expect("a valid realm");
        assert!(schemas.get(&Path::from("m")).is_none());
    }

    #[test]
    fn iterating_keeps_the_order_of_declaration() {
        let schemas =
            SchemaStore::try_from(&crate::test_utils::load_theory_from_json("GraphRealm.json"))
                .expect("a valid realm");
        let realm = crate::test_utils::load_theory_from_json("GraphRealm.json");
        let declared: Vec<&Path> = realm
            .tables
            .iter()
            .filter(|table| !matches!(table.table.entity_variant, ir::EntityVariant::Index { .. }))
            .map(|table| &table.path)
            .chain(
                realm
                    .rules
                    .iter()
                    .filter(|law| !law.rule.consequents.is_empty())
                    .map(|law| &law.path),
            )
            .collect();
        let stored: Vec<&Path> = schemas.iter().map(|(path, _)| path).collect();
        assert_eq!(stored, declared);
    }
}
