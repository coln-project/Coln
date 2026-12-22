// SPDX-FileCopyrightText: 2026 Coln contributors
//
// SPDX-License-Identifier: Apache-2.0 OR MIT

mod sql;
mod tables;

use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, anyhow, bail};
use coln_flir_rs::engine::{
    public::PublicRowId,
    schema_store::RefEntitySchema,
    schema_table::ColnDef,
    tx::{PendingRowId, TxRowId, TxScalarValue, TxTuple},
};

use crate::ir::{BuiltinTy, ColType, ColumnIdx, EntityVariant, FlatRealm, Schema};
use crate::repl::{
    Session, ShellMode, Step,
    parse::{
        ColnCommand, MetaCommand, SqlCommand,
        coln::{self, BatchAssignment, parse_cell_value, parse_cell_value_batch},
    },
};
use crate::store::{Store, txn::ReadTxnable};

fn help_text(mode: ShellMode) -> String {
    let mut lines = vec![
        "Commands:",
        "  .help",
        "  .exit",
        "  .quit",
        "  .load <ir-json-path> [<coln-path> [<realm>]]",
        "  .open <store-path>",
        "  .save <store-path>",
        "  .tables",
        "  .ir",
        "  .dump <table>",
    ];

    match mode {
        ShellMode::Coln => lines.extend([
            "  add <table> values (...), (...);",
            "  begin transact; name = add <table> values (...); ... commit;",
            "",
            "Examples:",
            "  .help",
            "  .load tests/data/Path.json tests/data/path.coln Path",
            "  .tables",
            "  .dump T",
            "  add T values (7 \"alice\"), (8 \"bob\");",
            "  begin transact; g = add Graphs values (); e = add G0 values (g); commit;",
        ]),
        ShellMode::Sql => lines.extend([
            "  create table <table> (<column> <type>, ...);",
            "  copy <table> from '<file.csv>' with (format csv, header true);",
            "  copy <table> from '<file.tsv>' with (format csv, header true, delimiter E'\\t');",
            "  select * from <table> [limit <n>];",
            "",
            "Examples:",
            "  .help",
            "  .tables",
            "  .dump Person",
            "  create table Person (name text, age integer);",
            "  copy Person from 'tests/data/people.csv' with (format csv, header true);",
            "  copy Decl from 'decl.csv' with (format csv, header true, delimiter E'\\t');",
            "  select * from Person limit 10;",
        ]),
    }

    lines.join("\n")
}

pub(super) fn execute_sql(session: &mut Session, command: SqlCommand) -> Result<String> {
    sql::execute_sql(session, command)
}

pub(super) fn execute_meta(session: &mut Session, command: MetaCommand) -> Result<Step> {
    match command {
        MetaCommand::Help => Ok(Step::Continue(help_text(session.shell_mode))),
        MetaCommand::Load {
            ir_path,
            coln_path,
            realm,
        } => {
            let loaded = load_schema(
                std::path::Path::new(&ir_path),
                std::path::Path::new(&coln_path),
                &realm,
            )?;
            tracing::info!(
                source = %loaded.schema.source.display(),
                table_count = loaded.store.table_count(),
                law_count = loaded.schema.law_count,
                "loaded schema"
            );
            let message = format!(
                "loaded schema from {} (tables: {}, laws: {})",
                loaded.schema.source.display(),
                loaded.store.table_count(),
                loaded.schema.law_count
            );
            session.loaded = Some(loaded);
            Ok(Step::Continue(message))
        }
        MetaCommand::Open { path } => {
            let loaded = load_store(std::path::Path::new(&path))?;
            tracing::info!(
                source = %loaded.schema.source.display(),
                table_count = loaded.store.table_count(),
                law_count = loaded.schema.law_count,
                "loaded store"
            );
            let message = format!(
                "loaded store from {} (tables: {}, laws: {})",
                loaded.schema.source.display(),
                loaded.store.table_count(),
                loaded.schema.law_count
            );
            session.loaded = Some(loaded);
            Ok(Step::Continue(message))
        }
        MetaCommand::Ir => {
            let store = session.loaded.as_ref().map(|loaded| &loaded.store);
            Ok(Step::Continue(render_ir(store)?))
        }
        MetaCommand::Dump { table } => {
            let loaded = session
                .loaded
                .as_mut()
                .ok_or_else(|| anyhow!("no schema loaded"))?;
            let read = loaded.store.begin_read();
            let tbl = read
                .table_at(&crate::ir::Path::from(table.clone()))
                .ok_or_else(|| anyhow!("unknown table: {table}"))?;
            Ok(Step::Continue(tbl.dump()))
        }
        MetaCommand::Tables => {
            let loaded = session
                .loaded
                .as_ref()
                .ok_or_else(|| anyhow!("no schema loaded"))?;
            let read = loaded.store.begin_read();
            let row_count = |path: &str| {
                read.table_at(&crate::ir::Path::from(path))
                    .map(|table| table.row_count())
            };
            // Only a terminal has a width, and only a terminal should get
            // escape codes.
            let styled = session.display_width.is_some();
            Ok(Step::Continue(tables::render_tables(
                &loaded.schema,
                row_count,
                session.display_width,
                styled,
            )))
        }
        MetaCommand::Save { path } => {
            let loaded = session
                .loaded
                .as_mut()
                .ok_or_else(|| anyhow!("no schema loaded"))?;
            let bytes = loaded.store.encode()?;
            let mut path = PathBuf::from(&path);
            if path.extension().is_none() {
                path.add_extension("colnstore");
            }

            fs::write(&path, &bytes).with_context(|| format!("cannot find path {path:?}"))?;
            Ok(Step::Continue(format!(
                "saved store to {}",
                path.as_os_str().display()
            )))
        }
        MetaCommand::Exit => Ok(Step::Exit),
    }
}

pub(super) fn execute_coln(session: &mut Session, command: ColnCommand) -> Result<String> {
    match command {
        ColnCommand::Add { table, rows } => {
            let loaded = session
                .loaded
                .as_mut()
                .ok_or_else(|| anyhow!("no schema loaded"))?;
            let row_ids = add_rows(&mut loaded.store, &table, &rows)?;
            let row_ids = row_ids
                .into_iter()
                .map(|row_id| format!("#{row_id}"))
                .collect::<Vec<_>>()
                .join(", ");
            Ok(format!("inserted into {table} rows [{row_ids}]"))
        }
        ColnCommand::Batch { assignments } => {
            let loaded = session
                .loaded
                .as_mut()
                .ok_or_else(|| anyhow!("no schema loaded"))?;
            run_transact(&mut loaded.store, &assignments)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchemaSummary {
    pub(crate) source: PathBuf,
    pub(crate) table_count: usize,
    pub(crate) law_count: usize,
    pub(crate) tables: Vec<TableSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableSummary {
    pub(crate) path: String,
    pub(crate) entity_variant: EntityVariant,
    pub(crate) columns: Vec<ColumnSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnSummary {
    pub(crate) name: String,
    /// The column's type as shown to users, such as `int` or `entity(T)`.
    pub(crate) ty: String,
    /// Whether the column is part of the table's primary key.
    pub(crate) primary_key: bool,
}

pub struct LoadedState {
    pub(crate) store: Store,
    pub(crate) schema: SchemaSummary,
}

impl LoadedState {
    pub fn store(&self) -> &Store {
        &self.store
    }
}

fn format_col_type(col_type: &ColType) -> String {
    match col_type {
        ColType::RowId { path } => format!("entity({path})"),
        ColType::BuiltinTy { builtin_ty } => match builtin_ty {
            BuiltinTy::BuiltinInt => "int".to_string(),
            BuiltinTy::BuiltinStr => "string".to_string(),
        },
    }
}

fn summarize_columns(table: &Schema) -> Vec<ColumnSummary> {
    let key = table.primary_key.as_deref().unwrap_or_default();
    table
        .columns
        .iter()
        .enumerate()
        .map(|(index, column)| ColumnSummary {
            name: column.path.to_string(),
            ty: format_col_type(&column.col_type),
            primary_key: key.contains(&(index as ColumnIdx)),
        })
        .collect()
}

impl SchemaSummary {
    pub(crate) fn from_store(source: PathBuf, store: &Store) -> Self {
        let mut summary = Self::in_declaration_order(source, store);
        summary.tables.sort_by(|a, b| a.path.cmp(&b.path));
        summary
    }

    /// Tables as `store`'s realm declares them, and its laws, that is, its
    /// rules with consequents: a rule without any holds trivially.
    fn in_declaration_order(source: PathBuf, store: &Store) -> Self {
        let theory = store.ir();
        let tables = theory
            .tables
            .iter()
            .map(|entry| TableSummary {
                path: entry.path.to_string(),
                entity_variant: entry.table.entity_variant.clone(),
                columns: summarize_columns(&entry.table),
            })
            .collect();

        Self {
            source,
            table_count: theory.tables.len(),
            law_count: store.laws().count(),
            tables,
        }
    }
}

pub fn load_store(path: &Path) -> Result<LoadedState> {
    let bytes =
        fs::read(path).with_context(|| format!("failed to read store {}", path.display()))?;
    let store = Store::decode_plain(&bytes)
        .with_context(|| format!("failed to decode store {}", path.display()))?;
    let schema = SchemaSummary::from_store(path.to_path_buf(), &store);
    Ok(LoadedState { store, schema })
}

pub fn load_schema(ir_path: &Path, coln_path: &Path, realm: &str) -> Result<LoadedState> {
    let ir_input = fs::read_to_string(ir_path)
        .with_context(|| format!("failed to read schema {}", ir_path.display()))?;
    let theory: FlatRealm = serde_json::from_str(&ir_input)
        .with_context(|| format!("failed to parse schema {}", ir_path.display()))?;
    let coln_source = if coln_path.as_os_str().is_empty() {
        String::new()
    } else {
        fs::read_to_string(coln_path)
            .with_context(|| format!("failed to read Coln source {}", coln_path.display()))?
    };
    let store = Store::try_from_ir(
        &theory,
        ColnDef {
            theory: coln_source,
            realm: realm.to_owned(),
        },
    )?;
    let schema = SchemaSummary::in_declaration_order(ir_path.to_path_buf(), &store);
    Ok(LoadedState { store, schema })
}

fn render_ir(store: Option<&Store>) -> Result<String> {
    let store = store.ok_or_else(|| anyhow!("no schema loaded"))?;
    Ok(store.json_ir())
}

pub fn add_rows(
    store: &mut Store,
    table_name: &str,
    raw_rows: &[Vec<String>],
) -> Result<Vec<PublicRowId>> {
    let table_path = crate::ir::Path::from(table_name);
    let oid = store
        .resolve_table(&table_path)
        .ok_or_else(|| anyhow!("unknown table: {table_name}"))?;

    let table = store
        .table_meta(oid)
        .ok_or_else(|| anyhow!("unknown table: {table_name}"))?;
    let mut rows = Vec::new();
    for raw_values in raw_rows {
        rows.push(parse_txn_values(&table.schema, raw_values)?);
    }

    let mut tx = store.begin_write();
    let mut temp_ids = Vec::new();
    for values in rows {
        temp_ids.push(tx.add(&table_path, values)?);
    }
    let commit = tx.commit()?.commit_hash();
    let row_ids = store.begin_read().promote(temp_ids, commit);
    Ok(row_ids)
}

/// Parse and commit a batch transaction, allowing later rows to refer to earlier bindings.
pub fn run_transact(store: &mut Store, assignments: &[BatchAssignment]) -> Result<String> {
    let mut bindings: HashMap<String, PendingRowId> = HashMap::new();
    let mut pending = Vec::new();

    for (index, a) in assignments.iter().enumerate() {
        if bindings.contains_key(&a.name) {
            bail!("duplicate binding: {}", a.name);
        }
        let table_path = crate::ir::Path::from(a.table.as_str());
        let table = store
            .resolve_table(&table_path)
            .and_then(|oid| store.table_meta(oid))
            .ok_or_else(|| anyhow!("unknown table: {}", a.table))?;

        let expected = table.schema.compiler_cols().inner().len();
        if a.row.len() != expected {
            bail!(
                "column count mismatch: expected {expected}, got {}",
                a.row.len()
            );
        }

        let mut values = Vec::with_capacity(expected);
        for (idx, column) in table.schema.compiler_cols().inner().iter().enumerate() {
            let v = parse_cell_value_batch(column.ty(), &a.row[idx], &bindings).map_err(
                |e| match e {
                    coln::ParserError::UnknownBinding(name) => {
                        anyhow!("unknown binding: {name}")
                    }
                    coln::ParserError::InvalidValue(message) => {
                        anyhow!("column {idx}: {message}")
                    }
                    coln::ParserError::InvalidInput(message) => {
                        anyhow!("invalid intput: {message}")
                    }
                },
            )?;
            values.push(v);
        }

        let temp_id = PendingRowId::from(index as u32);
        bindings.insert(a.name.clone(), temp_id);
        pending.push((a.name.clone(), table_path, values, temp_id));
    }

    let mut tx = store.begin_write();
    for (_, table_path, values, _) in pending.iter() {
        tx.add(table_path, values.clone())?;
    }
    let commit = tx.commit()?.commit_hash();

    let parts = pending
        .into_iter()
        .map(|(name, _, _, temp_id)| format!("{}=#{}", name, temp_id.resolve(commit)))
        .collect::<Vec<_>>();
    let message = format!("committed batch: {}", parts.join(", "));
    Ok(message)
}

fn parse_txn_values(schema: &RefEntitySchema, raw_values: &[String]) -> Result<TxTuple> {
    let columns = schema.compiler_cols().inner();
    let expected = columns.len();
    if raw_values.len() != expected {
        bail!(
            "column count mismatch: expected {expected}, got {}",
            raw_values.len()
        );
    }

    columns
        .iter()
        .enumerate()
        .map(|(idx, column)| -> Result<TxScalarValue> {
            let raw = &raw_values[idx];
            parse_cell_value(column.ty(), raw)
                .map(|v| v.map(TxRowId::Existing))
                .map_err(|message| anyhow!("column {idx}: {message}"))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    static GRAPH_IR: &str = "GraphRealm.json";
    static GRAPH_REALM: &str = "GraphRealm";

    fn graph_ir_path() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../coln-flir-rs/tests/data")
            .join(GRAPH_IR)
    }

    fn load_graph_schema() -> LoadedState {
        load_schema(&graph_ir_path(), Path::new(""), GRAPH_REALM).expect("load schema")
    }

    #[rstest::rstest]
    fn add_rows_returns_stored_ids_after_deduplication(
        #[from(crate::test_utils::single_memoized_int_store)] mut store: Store,
    ) {
        use crate::IdLookup;

        let ids = add_rows(&mut store, "T", &[vec!["7".into()], vec!["7".into()]])
            .expect("add duplicate terms");
        assert_eq!(ids.len(), 2);
        assert_eq!(ids[0], ids[1]);

        let read = store.begin_read();
        let table = read.table_at(&"T".into()).expect("T");
        assert_eq!(table.row_count(), 1);
        let packed = read.id_lookup().packed(&ids[0]).expect("stored id");
        assert!(table.row_by_id(&packed).is_some());
    }

    #[test]
    fn coln_help_lists_only_coln_statements() {
        let help = help_text(ShellMode::Coln);
        assert!(help.contains(".load <ir-json-path> [<coln-path> [<realm>]]"));
        assert!(help.contains("add <table> values"));
        assert!(help.contains("begin transact;"));
        assert!(!help.contains("create table"));
        assert!(!help.contains("copy <table> from"));
    }

    #[test]
    fn sql_help_lists_only_sql_statements() {
        let help = help_text(ShellMode::Sql);
        assert!(help.contains(".load <ir-json-path> [<coln-path> [<realm>]]"));
        assert!(help.contains("create table <table>"));
        assert!(help.contains("copy <table> from '<file.csv>' with (format csv, header true);"));
        assert!(help.contains("select * from <table> [limit <n>];"));
        assert!(!help.contains("add <table> values"));
        assert!(!help.contains("begin transact;"));
    }

    #[test]
    fn tables_draws_a_box_per_table() {
        let mut session = Session {
            loaded: Some(load_graph_schema()),
            ..Session::default()
        };
        let Step::Continue(rendered) =
            execute_meta(&mut session, MetaCommand::Tables).expect("render tables")
        else {
            panic!("unexpected exit");
        };
        assert!(rendered.contains("GraphRealm.json ──"), "\n{rendered}");
        assert!(rendered.contains("(view)"), "\n{rendered}");
        assert!(rendered.contains("root.V"), "\n{rendered}");
        assert!(rendered.contains("│ a  entity(root.V) │"), "\n{rendered}");
        assert!(rendered.contains("│ b  entity(root.V) │"), "\n{rendered}");
        assert!(rendered.contains("0 rows"), "\n{rendered}");
    }

    #[test]
    fn tables_requires_loaded_schema() {
        let err = execute_meta(&mut Session::default(), MetaCommand::Tables).unwrap_err();
        assert_eq!(err.to_string(), "no schema loaded");
    }

    #[test]
    fn loads_schema_summary_from_fixture() {
        let loaded = load_graph_schema();
        assert_eq!(loaded.store.table_count(), 4);
        assert_eq!(loaded.schema.table_count, 4);
        // The fixture declares two rules, but only one with consequents.
        assert_eq!(loaded.schema.law_count, 1);
        assert_eq!(loaded.schema.tables[0].path, "root.V");
        let coln_def = loaded.store.coln_def();
        assert!(coln_def.theory.is_empty());
        assert_eq!(coln_def.realm, GRAPH_REALM);
    }

    #[test]
    fn summary_marks_primary_key_columns() {
        let loaded = load_graph_schema();
        let keyed = |path: &str| -> Vec<bool> {
            let table = loaded.schema.tables.iter().find(|t| t.path == path);
            let columns = &table.expect("table in fixture").columns;
            columns.iter().map(|column| column.primary_key).collect()
        };
        assert_eq!(keyed("root.E"), [false, false]);
        assert_eq!(keyed("view.outgoing-edges"), [true, true, true]);
    }

    #[test]
    fn loads_schema_without_coln_metadata() {
        let loaded = load_schema(&graph_ir_path(), Path::new(""), "").expect("load schema");
        let coln_def = loaded.store.coln_def();

        assert!(coln_def.theory.is_empty());
        assert!(coln_def.realm.is_empty());
    }

    #[test]
    fn renders_ir_json() {
        let loaded = load_graph_schema();
        let rendered = render_ir(Some(&loaded.store)).expect("render ir");
        assert_eq!(rendered, loaded.store.json_ir());
        let parsed: FlatRealm = serde_json::from_str(&rendered).expect("parse ir json");
        assert_eq!(parsed.tables.len(), loaded.store.table_count());
        assert_eq!(parsed.rules.len(), loaded.store.ir().rules.len());
    }

    #[test]
    fn renders_ir_requires_loaded_store() {
        let err = render_ir(None).expect_err("no schema");
        assert!(err.to_string().contains("no schema loaded"));
    }
}
