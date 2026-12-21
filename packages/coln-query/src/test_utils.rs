// SPDX-FileCopyrightText: 2026 Coln contributors
//
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! This module is only available if compiling with the `test` feature.
//! It provides helpers for testing and benchmarking purposes.

use crate::{
    host::QueryIr,
    program::QueryProgram,
    relational::{
        TupleValue,
        catalog::{Catalog, SourceSchemas},
        expr::SourceId,
        incremental::{dbsp::ZWeight, schema::TupleKey},
        relation::{Tuple, ZRowInt},
        schema::{Column, EntityRef, TableSchema},
    },
    scalarial::{ScalarType, ScalarTypedValue},
};
use std::borrow::Cow;
use std::fmt::Debug;

/// For dumping test artefacts to either stdout or a file under
/// `${CARGO_TARGET_DIR}/test_artefacts` if [`DUMP_VAR`](dump::DUMP_VAR) is set.
pub mod dump {
    use std::fmt;
    use std::path::PathBuf;

    /// The environment variable that, if defined, sends a test's [`Dump`] to
    /// files rather than to stdout.
    pub const DUMP_VAR: &str = "COLN_QUERY_TEST_DUMP";

    /// Where a test's debugging artefacts go: if [`DUMP_VAR`] is set, into files
    /// under `target/test_artefacts/<name>/`, otherwise to stdout.
    ///
    /// The target directory is found from the test binary, which sits in
    /// `target/<profile>/deps/`, as Cargo only tells integration tests where it
    /// is. That also respects a relocated `CARGO_TARGET_DIR`.
    ///
    /// Tests run in parallel, so each should dump under a `name` of its own.
    pub struct Dump {
        name: String,
        dir: Option<PathBuf>,
    }

    impl Dump {
        pub fn new(name: &str) -> Self {
            let dir = std::env::var_os(DUMP_VAR).map(|_| {
                let exe = std::env::current_exe().expect("the test binary has a path");
                let target = exe
                    .ancestors()
                    .nth(3)
                    .expect("the test binary sits in target/<profile>/deps");
                let dir = target.join("test_artefacts").join(name);
                std::fs::create_dir_all(&dir).expect("the artefact directory is creatable");
                println!("dumping {name} into {}", dir.display());
                dir
            });
            Dump {
                name: name.to_owned(),
                dir,
            }
        }

        /// Writes `content` to the file `file`, or prints it under a header
        /// naming that file.
        pub fn write(&self, file: &str, content: impl fmt::Display) {
            match &self.dir {
                Some(dir) => std::fs::write(dir.join(file), content.to_string())
                    .expect("the artefact is writable"),
                None => println!("--- {}/{file} ---\n{content}", self.name),
            }
        }
    }
}

type RowIdHash = u32;
type RowIdCtr = u32;

/// Builders for FLIR by hand, for the realms no `.json` fixture covers — a
/// monitored rule today, since coln-compiler does not emit one yet.
///
/// These are the [`ir`](coln_flir_rs::ir) halves only. A caller that also needs
/// the *lowering's*
/// own vocabulary (`FriendlyVar` and friends, to drive
/// [`FlirProgram`](crate::api::query::FlirProgram) internals directly) keeps that
/// next to those tests; what lives here is the part every such test states the
/// same way.
pub mod flir_builders {
    use coln_flir_rs::ir;

    /// A ground table `name` whose columns are given as `(name, type)` pairs, in
    /// order, and which declares no primary key of its own.
    pub fn table_entry(name: &str, columns: Vec<(&str, ir::ColType)>) -> ir::TableEntry {
        ir::TableEntry {
            path: ir::Path::from(name),
            table: ir::Schema {
                entity_variant: ir::EntityVariant::Table,
                columns: columns
                    .into_iter()
                    .map(|(name, col_type)| ir::ColumnEntry {
                        path: ir::Path::from(name),
                        col_type,
                    })
                    .collect(),
                primary_key: None,
            },
        }
    }

    /// A rule `antecedents => consequents` of the given [variant](ir::RuleVariant),
    /// over the given variables.
    ///
    /// Both sides are [`Prop`](ir::Prop)s rather than [`Atom`](ir::Atom)s, so a
    /// side may carry conditions as well as atoms — which is what a rule needs to
    /// say anything more interesting than "these relations join". See
    /// [`atom_props`] for the atoms-only case.
    pub fn rule_entry<'a>(
        name: &str,
        variant: ir::RuleVariant,
        vars: impl IntoIterator<Item = (&'a str, ir::ColType)>,
        antecedents: Vec<ir::Prop>,
        consequents: Vec<ir::Prop>,
    ) -> ir::RuleEntry {
        ir::RuleEntry {
            path: ir::Path::from(name),
            rule: ir::Rule {
                rule_variant: variant,
                vars: vars
                    .into_iter()
                    .map(|(name, col_type)| (ir::Path::from(name), col_type))
                    .collect(),
                antecedents,
                consequents,
            },
        }
    }

    /// One side of a rule that is nothing but atoms.
    pub fn atom_props(atoms: Vec<ir::Atom>) -> Vec<ir::Prop> {
        atoms.into_iter().map(atom_prop).collect()
    }

    pub fn atom_prop(atom: ir::Atom) -> ir::Prop {
        ir::Prop::Atom { atom }
    }

    /// A condition as one side of a rule sees it. [`equality`] on its own is
    /// what [`ConjunctiveQuery`](crate::api::query) holds, before the split into
    /// atoms and conditions has happened.
    pub fn eq_prop(equality: ir::Equality) -> ir::Prop {
        ir::Prop::Eq { equality }
    }

    /// An atom over `entity`, optionally binding its row id, and binding or
    /// constraining the columns named by index in `values`.
    pub fn atom(
        entity: &str,
        row_id: Option<ir::El>,
        values: Vec<(ir::ColumnIdx, ir::El)>,
    ) -> ir::Atom {
        ir::Atom {
            entity: ir::Path::from(entity),
            row_id,
            values: values
                .into_iter()
                .map(|(column, term)| ir::ValueEntry { column, term })
                .collect(),
        }
    }

    pub fn builtin_int() -> ir::ColType {
        ir::ColType::BuiltinTy {
            builtin_ty: ir::BuiltinTy::BuiltinInt,
        }
    }

    pub fn row_id_of(entity: &str) -> ir::ColType {
        ir::ColType::RowId {
            path: ir::Path::from(entity),
        }
    }

    pub fn var_term(index: ir::VarIdx) -> ir::El {
        ir::El::Var { index }
    }

    pub fn lit_term(value: i32) -> ir::El {
        ir::El::Lit {
            lit: ir::Lit::Int { value },
        }
    }

    pub fn equality(left: ir::El, right: ir::El) -> ir::Equality {
        ir::Equality { left, right }
    }
}

/// A realm with a single *monitored* rule, so that the one path
/// [`TxOutcome::SoftViolationsDelta`](crate::api::transaction::TxOutcome::SoftViolationsDelta)
/// describes can actually be driven.
///
/// The rule reads `t(a = x) => t(a = x) and x == 1`, which the lowering turns
/// into `AntiJoin(t(x), σ(x == 1) t(x))`: its violations are exactly the rows of
/// `t` whose `a` is not `1`. Trivial to violate, and trivial to repair again,
/// which is the pair of transactions the monitored semantics turn on.
pub mod monitored_flir {
    use super::flir_builders;
    use crate::test_utils::{RowIdCtr, RowIdHash};
    use coln_flir_rs::{
        engine::query::{QueryScalarValue, QueryTuple},
        ir,
    };

    /// The one ground table.
    pub const TABLE: &str = "t";
    /// The monitored rule, and so also the sink its violations arrive on.
    pub const RULE: &str = "m";
    /// The only value of `a` the rule tolerates.
    pub const PERMITTED: i32 = 1;

    pub fn realm() -> ir::FlatRealm {
        // The single variable `x`, bound to column 0 (`a`) on both sides.
        let x = || vec![(0, flir_builders::var_term(0))];
        ir::FlatRealm {
            tables: vec![flir_builders::table_entry(
                TABLE,
                vec![("a", flir_builders::builtin_int())],
            )],
            definitions: vec![],
            rules: vec![flir_builders::rule_entry(
                RULE,
                ir::RuleVariant::Monitored,
                [("x", flir_builders::builtin_int())],
                flir_builders::atom_props(vec![flir_builders::atom(TABLE, None, x())]),
                vec![
                    flir_builders::atom_prop(flir_builders::atom(TABLE, None, x())),
                    flir_builders::eq_prop(flir_builders::equality(
                        flir_builders::var_term(0),
                        flir_builders::lit_term(PERMITTED),
                    )),
                ],
            )],
        }
    }

    /// One row of [`TABLE`]: the implicit row id, which reaches the query engine
    /// as its two halves, followed by the declared column `a`.
    pub fn row(row_id_hash: RowIdHash, row_id_ctr: RowIdCtr, a: i32) -> QueryTuple {
        [
            QueryScalarValue::from(row_id_hash),
            QueryScalarValue::from(row_id_ctr),
            QueryScalarValue::from(a),
        ]
        .into_iter()
        .collect()
    }
}

pub mod flir {
    use crate::{
        api::transaction::{StoreDelta, TableDelta, ZRowExt},
        test_utils::{RowIdCtr, RowIdHash},
    };
    use coln_flir_rs::{
        engine::{
            packed::StoreScalarValue,
            query::{QueryScalarValue, QueryTuple},
            table::{ColIdx, RowIdx, STReadTxn, SortedTable},
        },
        ir,
    };
    use std::{collections::HashMap, marker::PhantomData};

    /// Stands in for the store's read view in tests of the incremental
    /// engine, which takes only the delta. It holds no tables.
    pub struct EmptyStore;

    impl STReadTxn for EmptyStore {
        fn sorted_tables_at(
            &self,
            _table: &ir::Path,
        ) -> Vec<impl SortedTable<Value = StoreScalarValue>> {
            Vec::<NoTable>::new()
        }
    }

    /// The table type of [`EmptyStore`]. It has no values, as the store has
    /// no table to hand out.
    pub enum NoTable {}

    impl SortedTable for NoTable {
        type Value = StoreScalarValue;
        fn arity(&self) -> usize {
            match *self {}
        }
        fn len(&self) -> usize {
            match *self {}
        }
        fn sort_order(&self) -> &[ColIdx] {
            match *self {}
        }
        fn value(&self, _row: RowIdx, _col: ColIdx) -> Option<StoreScalarValue> {
            match *self {}
        }
    }

    /// A realm of the compiler's golden test suite, as a marker type: it names
    /// the `.json` fixture and keys the paths of its tables (see
    /// [`EntityPath`]), but holds no state of its own.
    pub trait JsonFlir {
        const NAME: &'static str;

        fn load() -> ir::FlatRealm {
            coln_flir_rs::test_utils::load_theory_from_json(format!("{}.json", Self::NAME))
        }
    }

    /// Builds the ground table deltas of the realm `R`, row by row, and hands
    /// them out an epoch at a time.
    pub struct Flir<R> {
        hash: RowIdHash,
        ctr: RowIdCtr,
        ground_tables: HashMap<ir::Path, TableDelta>,
        phantom: PhantomData<R>,
    }

    impl<R: JsonFlir> Flir<R> {
        pub fn new() -> Self {
            Self {
                hash: 0,
                ctr: 0,
                ground_tables: HashMap::new(),
                phantom: PhantomData,
            }
        }
        /// The realm `R`, see [`JsonFlir::load`].
        pub fn load(&self) -> ir::FlatRealm {
            R::load()
        }
        pub fn epoch(&self) -> RowIdHash {
            self.hash
        }
        pub fn ctr(&self) -> RowIdCtr {
            self.ctr
        }
        pub fn next_row_id(&mut self) -> RowId {
            RowId::new(self.epoch(), self.next_ctr())
        }
        pub fn next_epoch(&mut self) -> StoreDelta {
            self.hash += 1;
            self.ctr = 0;
            let store_delta: StoreDelta = self
                .ground_tables
                .drain()
                .map(|(_, table_delta)| table_delta)
                .collect();
            debug_assert!(self.ground_tables.is_empty());
            store_delta
        }
        pub fn next_ctr(&mut self) -> RowIdCtr {
            let ctr = self.ctr;
            self.ctr += 1;
            ctr
        }
        fn with_zweight(zweight: i64, row: QueryTuple) -> ZRowExt {
            ZRowExt::new(zweight, row).expect("non-zero zweight")
        }
        fn table_delta<E>(&mut self, entry: &E) -> &mut TableDelta
        where
            E: EntityPath<R>,
        {
            let ir_path = E::ir_path();
            if !self.ground_tables.contains_key(&ir_path) {
                self.ground_tables
                    .insert(ir_path.clone(), TableDelta::new(ir_path.clone(), []));
            }
            self.ground_tables.get_mut(&ir_path).expect("just added")
        }
        fn insert_to_table_delta<E>(&mut self, entry: &E)
        where
            E: EntityPath<R> + Entity,
        {
            self.table_delta(entry)
                .extend([Self::with_zweight(1, entry.to_row())]);
        }
        fn delete_from_table_delta<E>(&mut self, entry: &E)
        where
            E: EntityPath<R> + Entity,
        {
            self.table_delta(entry)
                .extend([Self::with_zweight(-1, entry.to_row())]);
        }
        /// Inserts the entity `entity` builds from the next row id, and hands
        /// it back for later rows to reference.
        pub fn insert<E>(&mut self, entity: impl FnOnce(RowId) -> E) -> E
        where
            E: EntityPath<R> + Entity,
        {
            let entity = entity(self.next_row_id());
            self.insert_to_table_delta(&entity);
            entity
        }
        pub fn remove<E>(&mut self, entity: &E)
        where
            E: EntityPath<R> + Entity,
        {
            self.delete_from_table_delta(entity);
        }
    }

    /// The path of a ground table in the realm `R`.
    pub trait EntityPath<R: JsonFlir> {
        const PATH: &'static str;
        fn ir_path() -> ir::Path {
            ir::Path::from(Self::PATH)
        }
    }

    pub trait Entity {
        fn to_row(&self) -> QueryTuple;
        fn row_id(&self) -> RowId;
    }

    /// A column referencing a row of the entity `E`: a row of that entity, or a
    /// bare [`RowId`], which need not identify any row at all, so that a test
    /// can reference a dangling one.
    pub trait Reference<E> {
        fn row_id(&self) -> RowId;
    }

    impl<E> Reference<E> for RowId {
        fn row_id(&self) -> RowId {
            *self
        }
    }

    #[derive(Clone, Copy)]
    pub struct RowId {
        hash: RowIdHash,
        ctr: RowIdCtr,
    }

    impl RowId {
        pub fn new(hash: RowIdHash, ctr: RowIdCtr) -> Self {
            Self { hash, ctr }
        }
        pub fn hash(&self) -> RowIdHash {
            self.hash
        }
        pub fn ctr(&self) -> RowIdCtr {
            self.ctr
        }
    }

    /// A row of a ground table: its own row id, followed by the row id of each
    /// row it references, in column order.
    pub struct Row {
        row_id: RowId,
        references: Vec<RowId>,
    }

    impl Entity for Row {
        fn to_row(&self) -> QueryTuple {
            std::iter::once(&self.row_id)
                .chain(&self.references)
                .flat_map(|row_id| {
                    [
                        QueryScalarValue::from(row_id.hash()),
                        QueryScalarValue::from(row_id.ctr()),
                    ]
                })
                .collect()
        }

        fn row_id(&self) -> RowId {
            self.row_id
        }
    }

    /// Defines an [`Entity`] per ground table, a [`Row`] that references a row
    /// of each column's type (see [`Reference`]), at the path it has in each of
    /// the given FLIRs.
    macro_rules! tables {
        (for $flirs:tt { $($entity:ident($($column:ident: $column_type:ty),*) => $path:literal),+ $(,)? }) => {
            $( tables!(@table $flirs $entity($($column: $column_type),*) => $path); )+
        };
        (@table [$($flir:ty),+] $entity:ident($($column:ident: $column_type:ty),*) => $path:literal) => {
            pub struct $entity(Row);

            impl $entity {
                pub fn new(row_id: RowId $(, $column: impl Reference<$column_type>)*) -> Self {
                    Self(Row {
                        row_id,
                        references: vec![$($column.row_id()),*],
                    })
                }
            }

            impl Reference<$entity> for &$entity {
                fn row_id(&self) -> RowId {
                    self.0.row_id()
                }
            }

            impl Entity for $entity {
                fn to_row(&self) -> QueryTuple {
                    self.0.to_row()
                }

                fn row_id(&self) -> RowId {
                    self.0.row_id()
                }
            }

            $(
                impl EntityPath<$flir> for $entity {
                    const PATH: &'static str = $path;
                }
            )+
        };
    }

    tables!(for [GraphRealm, TriangleRealm, TransitiveClosureRealm] {
        Vertex() => "root.V",
        Edge(from: Vertex, to: Vertex) => "root.E",
    });

    tables!(for [BipartiteGraphRealm, BipartiteGraphOverRealm] {
        Red() => "root.red",
        Blue() => "root.blue",
        RedBlue(a: Red, b: Blue) => "root.red-blue",
        BlueRed(a: Blue, b: Red) => "root.blue-red",
    });

    tables!(for [BipartiteGraphOverRealm] {
        RedOver(a: Red) => "root.red-over",
        BlueOver(a: Blue) => "root.blue-over",
        RedBlueOver(v: Red, a: RedOver, w: Blue, b: BlueOver) => "root.red-blue-over",
        BlueRedOver(w: Blue, a: BlueOver, v: Red, b: RedOver) => "root.blue-red-over",
    });

    pub struct GraphRealm;

    impl JsonFlir for GraphRealm {
        const NAME: &'static str = "GraphRealm";
    }

    pub struct TriangleRealm;

    impl JsonFlir for TriangleRealm {
        const NAME: &'static str = "TriangleRealm";
    }

    pub struct TransitiveClosureRealm;

    impl JsonFlir for TransitiveClosureRealm {
        const NAME: &'static str = "TransitiveClosureRealm";
    }

    /// The realm of `bipartite-trans-closure.coln`: `red-red` and `blue-blue`
    /// connect the nodes of one colour through a path via the other colour,
    /// so each is derived from the other, and both form one component.
    pub struct BipartiteGraphRealm;

    impl JsonFlir for BipartiteGraphRealm {
        const NAME: &'static str = "BipartiteGraphRealm";
    }

    /// The realm of `tricky-clique-pair.coln`: like [`BipartiteGraphRealm`],
    /// but over annotated nodes, where `red-red-over` and `blue-blue-over` are
    /// the mutually recursive pair, seeded by lifting the plain `red-red` and
    /// `blue-blue`, which are reflexive only.
    pub struct BipartiteGraphOverRealm;

    impl JsonFlir for BipartiteGraphOverRealm {
        const NAME: &'static str = "BipartiteGraphOverRealm";
    }

    /// The realm of `tricky-self-clique.coln`, whose component of `points-to`
    /// and `points-to-field` has no rule reading anything but the component.
    pub struct AnalysisRealm;

    impl JsonFlir for AnalysisRealm {
        const NAME: &'static str = "AnalysisRealm";
    }
}

/// Assemble a [`TableSchema`] the way a test states one: named and typed columns
/// in physical order, plus the names of the columns forming its primary key
/// (empty for a relation that declares none).
pub fn table_schema<'a>(
    name: &str,
    columns: impl IntoIterator<Item = (&'a str, ScalarType)>,
    key: impl IntoIterator<Item = &'a str>,
) -> TableSchema {
    let columns: Vec<Column> = columns
        .into_iter()
        .map(|(name, scalar_type)| Column::new(name, scalar_type))
        .collect();
    let key: Vec<usize> = key
        .into_iter()
        .map(|key_column| {
            columns
                .iter()
                .position(|column| column.name() == key_column)
                .unwrap_or_else(|| panic!("key column '{key_column}' is not a column of '{name}'"))
        })
        .collect();
    let primary_keys = if key.is_empty() { vec![] } else { vec![key] };
    TableSchema::new(EntityRef::from(name), columns, primary_keys)
}

/// A [`QueryProgram`] assembled by hand: the plan under test, plus the schemas
/// of the relations its [`SourceExpr`](crate::relational::expr::SourceExpr)
/// leaves name.
pub struct TestProgram {
    code: QueryIr,
    sources: SourceSchemas,
}

impl TestProgram {
    /// `schemas` are keyed by their own [`name`](TableSchema::name), which is
    /// the name a [`SourceExpr` leaf](crate::relational::expr::SourceExpr)
    /// refers to them.
    pub fn new(code: impl Into<QueryIr>, schemas: impl IntoIterator<Item = TableSchema>) -> Self {
        Self {
            code: code.into(),
            sources: schemas
                .into_iter()
                .map(|schema| (SourceId::from(schema.name()), schema))
                .collect(),
        }
    }
}

/// A test states its schemas outright, so they are already in resolved form and
/// this delegates to [`SourceSchemas`]' own [`Catalog`] impl, the
/// [`Cow::Borrowed`] side, where a stored schema is lent rather than built.
impl Catalog for TestProgram {
    fn source_schema(&self, id: &SourceId) -> Option<Cow<'_, TableSchema>> {
        self.sources.source_schema(id)
    }
}

impl QueryProgram for TestProgram {
    fn code(&self) -> &QueryIr {
        &self.code
    }

    fn take_code(&mut self) -> QueryIr {
        std::mem::take(&mut self.code)
    }
}

/// Convenience: turn input entities (with per-row z-weights) into the value rows
/// that [`crate::relational::Runtime::feed`] expects.
pub fn rows<E: InputRel>(entities: impl IntoIterator<Item = (E, ZWeight)>) -> Vec<ZRowInt> {
    entities
        .into_iter()
        .map(|(entity, weight)| ZRowInt::new(weight, entity.into()).expect("non-zero zweight"))
        .collect()
}

/// Convenience: turn input entities into value rows all carrying `weight`.
pub fn rows_with_weight<E: InputRel>(
    entities: impl IntoIterator<Item = E>,
    weight: ZWeight,
) -> Vec<ZRowInt> {
    entities
        .into_iter()
        .map(|entity| ZRowInt::new(weight, entity.into()).expect("non-zero zweight"))
        .collect()
}

pub trait InputRel: Into<TupleValue> + Clone + Debug {
    fn schema() -> TableSchema;

    /// The name a plan's [`SourceExpr`](crate::relational::expr::SourceExpr)
    /// leaf refers to this relation by. Derived from the schema's name, so a
    /// leaf and the [`TestProgram`] catalog entry describing it cannot drift
    /// apart.
    fn id() -> SourceId {
        SourceId::from(Self::schema().name())
    }
}

#[derive(Clone, Debug)]
pub struct PersonRel {
    person_id: u64,
    name: String,
    age: u64,
    profession_id: u64,
}

impl InputRel for PersonRel {
    fn schema() -> TableSchema {
        table_schema(
            "person",
            [
                ("person_id", ScalarType::U64),
                ("name", ScalarType::String),
                ("age", ScalarType::U64),
                ("profession_id", ScalarType::U64),
            ],
            ["person_id"],
        )
    }
}

impl From<PersonRel> for TupleKey {
    fn from(person: PersonRel) -> Self {
        TupleKey {
            data: vec![ScalarTypedValue::U64(person.person_id)],
        }
    }
}

impl From<PersonRel> for TupleValue {
    fn from(person: PersonRel) -> Self {
        TupleValue {
            data: vec![
                ScalarTypedValue::U64(person.person_id),
                ScalarTypedValue::String(person.name),
                ScalarTypedValue::U64(person.age),
                ScalarTypedValue::U64(person.profession_id),
            ],
        }
    }
}

#[derive(Clone, Debug)]
pub struct ProfessionRel {
    profession_id: u64,
    name: String,
}

impl InputRel for ProfessionRel {
    fn schema() -> TableSchema {
        table_schema(
            "profession",
            [
                ("profession_id", ScalarType::U64),
                ("name", ScalarType::String),
            ],
            ["profession_id"],
        )
    }
}

impl From<ProfessionRel> for TupleKey {
    fn from(profession: ProfessionRel) -> Self {
        TupleKey {
            data: vec![ScalarTypedValue::U64(profession.profession_id)],
        }
    }
}

impl From<ProfessionRel> for TupleValue {
    fn from(profession: ProfessionRel) -> Self {
        TupleValue {
            data: vec![
                ScalarTypedValue::U64(profession.profession_id),
                ScalarTypedValue::String(profession.name),
            ],
        }
    }
}

pub fn person_profession_data() -> [(Vec<PersonRel>, Vec<ProfessionRel>); 1] {
    [(
        vec![
            PersonRel {
                person_id: 0,
                name: "Alice".to_string(),
                age: 20,
                profession_id: 0,
            },
            PersonRel {
                person_id: 1,
                name: "Bob".to_string(),
                age: 30,
                profession_id: 1,
            },
            PersonRel {
                person_id: 2,
                name: "Charlie".to_string(),
                age: 40,
                profession_id: 0,
            },
        ],
        vec![
            ProfessionRel {
                profession_id: 0,
                name: "Engineer".to_string(),
            },
            ProfessionRel {
                profession_id: 1,
                name: "Doctor".to_string(),
            },
        ],
    )]
}

/// Contains only unit tuples, that is, 0-tuples or tuples with zero fields.
/// Think of it as Rust's `()` unit type but applied to tuples.
#[derive(Copy, Clone, Debug)]
pub struct UnitRel {}

impl UnitRel {
    pub fn new_unit_tuple() -> Self {
        Self {}
    }
    pub fn named_schema(name: &'static str) -> TableSchema {
        table_schema(name, [], [])
    }
}

impl InputRel for UnitRel {
    fn schema() -> TableSchema {
        // Zero columns and zero keys.
        table_schema("unit", [], [])
    }
}

impl From<UnitRel> for TupleKey {
    fn from(fact: UnitRel) -> Self {
        TupleKey::empty()
    }
}

impl From<UnitRel> for TupleValue {
    fn from(fact: UnitRel) -> Self {
        TupleValue::empty()
    }
}

#[derive(Copy, Clone, Debug)]
pub struct PlainRel {
    a: u64,
    b: u64,
    c: u64,
}

impl PlainRel {
    pub fn new(a: u64, b: u64, c: u64) -> Self {
        Self { a, b, c }
    }
    const STEPS: usize = 1;
    pub fn test_data_1() -> [Vec<PlainRel>; Self::STEPS] {
        [vec![
            PlainRel::new(1, 2, 3),
            PlainRel::new(4, 5, 6),
            PlainRel::new(7, 8, 9),
        ]]
    }
    pub fn test_data_2() -> [Vec<PlainRel>; Self::STEPS] {
        [vec![PlainRel::new(1, 2, 3)]]
    }
    pub fn test_data_3() -> [Vec<PlainRel>; Self::STEPS] {
        [vec![PlainRel::new(4, 5, 6)]]
    }
}

impl InputRel for PlainRel {
    fn schema() -> TableSchema {
        table_schema(
            "plain",
            [
                ("a", ScalarType::U64),
                ("b", ScalarType::U64),
                ("c", ScalarType::U64),
            ],
            [],
        )
    }
}

impl From<PlainRel> for TupleKey {
    fn from(fact: PlainRel) -> Self {
        TupleKey { data: vec![] }
    }
}

impl From<PlainRel> for TupleValue {
    fn from(fact: PlainRel) -> Self {
        TupleValue {
            data: vec![
                ScalarTypedValue::U64(fact.a),
                ScalarTypedValue::U64(fact.b),
                ScalarTypedValue::U64(fact.c),
            ],
        }
    }
}

#[derive(Copy, Clone, Debug)]
pub struct EdgeRel {
    from: u64,
    to: u64,
    weight: u64,
    active: bool,
}

impl EdgeRel {
    pub fn new(from: u64, to: u64, weight: u64) -> Self {
        Self {
            from,
            to,
            weight,
            active: true,
        }
    }
}

impl InputRel for EdgeRel {
    fn schema() -> TableSchema {
        table_schema(
            "edges",
            [
                ("from", ScalarType::U64),
                ("to", ScalarType::U64),
                ("weight", ScalarType::U64),
                ("active", ScalarType::Bool),
            ],
            ["from", "to"],
        )
    }
}

impl From<EdgeRel> for TupleKey {
    fn from(edge: EdgeRel) -> Self {
        TupleKey {
            data: vec![
                ScalarTypedValue::U64(edge.from),
                ScalarTypedValue::U64(edge.to),
            ],
        }
    }
}

impl From<EdgeRel> for TupleValue {
    fn from(edge: EdgeRel) -> Self {
        TupleValue {
            data: vec![
                ScalarTypedValue::U64(edge.from),
                ScalarTypedValue::U64(edge.to),
                ScalarTypedValue::U64(edge.weight),
                ScalarTypedValue::Bool(edge.active),
            ],
        }
    }
}

#[derive(Copy, Clone, Debug)]
pub struct SetRel {
    rep_id: u64,
    ctr: u64,
    key: u64,
    value: u64,
}

impl SetRel {
    pub fn new(rep_id: u64, ctr: u64, key: u64, value: u64) -> Self {
        Self {
            rep_id,
            ctr,
            key,
            value,
        }
    }
}

impl InputRel for SetRel {
    fn schema() -> TableSchema {
        table_schema(
            "set",
            [
                ("RepId", ScalarType::U64),
                ("Ctr", ScalarType::U64),
                ("Key", ScalarType::U64),
                ("Value", ScalarType::U64),
            ],
            ["RepId", "Ctr"],
        )
    }
}

impl From<SetRel> for TupleKey {
    fn from(set_op: SetRel) -> Self {
        TupleKey::from_iter([set_op.rep_id, set_op.ctr])
    }
}

impl From<SetRel> for TupleValue {
    fn from(set_op: SetRel) -> Self {
        TupleValue::from_iter([set_op.rep_id, set_op.ctr, set_op.key, set_op.value])
    }
}

#[derive(Copy, Clone, Debug)]
pub struct PredRel {
    from_rep_id: u64,
    from_ctr: u64,
    to_rep_id: u64,
    to_ctr: u64,
}

impl PredRel {
    pub fn new(from_rep_id: u64, from_ctr: u64, to_rep_id: u64, to_ctr: u64) -> Self {
        Self {
            from_rep_id,
            from_ctr,
            to_rep_id,
            to_ctr,
        }
    }
}

impl InputRel for PredRel {
    fn schema() -> TableSchema {
        table_schema(
            "pred",
            [
                ("FromRepId", ScalarType::U64),
                ("FromCtr", ScalarType::U64),
                ("ToRepId", ScalarType::U64),
                ("ToCtr", ScalarType::U64),
            ],
            ["FromRepId", "FromCtr", "ToRepId", "ToCtr"],
        )
    }
}

impl From<PredRel> for TupleKey {
    fn from(pred_rel: PredRel) -> Self {
        TupleKey::from_iter([
            pred_rel.from_rep_id,
            pred_rel.from_ctr,
            pred_rel.to_rep_id,
            pred_rel.to_ctr,
        ])
    }
}

impl From<PredRel> for TupleValue {
    fn from(pred_rel: PredRel) -> Self {
        TupleValue::from_iter([
            pred_rel.from_rep_id,
            pred_rel.from_ctr,
            pred_rel.to_rep_id,
            pred_rel.to_ctr,
        ])
    }
}

/// This function returns test data for an operation history of the MVR CRDT
/// store. The history is as follows.
/// The notation is `set_<replica_id>_<counter>(<key>, <value>)`.
///
/// 1. step (just one root operation setting register with key 1 to value 1):
///
/// ```text
/// set_0_0(1, 1)
/// ```
///
/// 2. step (concurrent writes by replica 0 and 1):
///
/// ```text
///               ---> set_0_1(1, 2)
/// set_0_0(1, 1)
///               ---> set_1_0(1, 3)
/// ```
///
/// 3. step (replica 1 does a "merge" operation overwriting the previous
///    conflict):
///
/// ```text
///               ---> set_0_1(1, 2)
/// set_0_0(1, 1)                    ---> set_1_2(1, 4)
///               ---> set_1_0(1, 3)
/// ```
///
/// 4. step (replica 0 overwrites a not-yet delivered operation):
///
/// ```text
///               ---> set_0_1(1, 2)
/// set_0_0(1, 1)                    ---> set_1_2(1, 4) ---> missing ---> set_0_4(1, 6)
///               ---> set_1_0(1, 3)
/// ```
///
/// 5. step (replica 0's missing operation arrives):
///
/// ```text
///               ---> set_0_1(1, 2)
/// set_0_0(1, 1)                    ---> set_1_2(1, 4) ---> set_0_3(1, 5) ---> set_0_4(1, 6)
///               ---> set_1_0(1, 3)
/// ```
pub fn mvr_store_operation_history() -> [(Vec<PredRel>, Vec<SetRel>); 5] {
    [
        (vec![], vec![SetRel::new(0, 0, 1, 1)]),
        (
            vec![PredRel::new(0, 0, 0, 1), PredRel::new(0, 0, 1, 0)],
            vec![SetRel::new(0, 1, 1, 2), SetRel::new(1, 0, 1, 3)],
        ),
        (
            vec![PredRel::new(0, 1, 1, 2), PredRel::new(1, 0, 1, 2)],
            vec![SetRel::new(1, 2, 1, 4)],
        ),
        (
            vec![PredRel::new(0, 3, 0, 4)],
            vec![SetRel::new(0, 4, 1, 6)],
        ),
        (
            vec![PredRel::new(1, 2, 0, 3)],
            vec![SetRel::new(0, 3, 1, 5)],
        ),
    ]
}
