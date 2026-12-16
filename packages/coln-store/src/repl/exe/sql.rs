// SPDX-FileCopyrightText: 2026 Coln contributors
//
// SPDX-License-Identifier: Apache-2.0 OR MIT

use std::path::PathBuf;

use anyhow::{Context, Result, anyhow, bail};
use coln_flir_rs::engine::packed::{StoreScalarValue, WithRowId};

use crate::IdLookup;
use crate::ir::{ColumnEntry, EntityVariant, Path, Schema};
use crate::repl::Session;
use crate::repl::exe::{LoadedState, SchemaSummary, add_rows};
use crate::repl::parse::{SqlCol as Col, SqlCommand as Command};
use crate::store::{Store, txn::ReadTxnable};

#[derive(Debug, thiserror::Error)]
enum SQLModeError {
    #[error("table already exists: {table}")]
    TableExists { table: String },
    #[error("cannot create table after data commits have been recorded")]
    SchemaChangeAfterData,
}

pub(super) fn execute_sql(session: &mut Session, command: Command) -> Result<String> {
    match command {
        Command::CreateTable {
            table_name,
            columns,
        } => create_sql_table(session, table_name, columns),
        Command::Insert { .. } => Ok("SQL INSERT is not implemented yet".to_string()),
        Command::CopyFromCsv {
            table_name,
            path,
            delimiter,
        } => copy_from_csv(session, &table_name, &path, delimiter),
        Command::Select { table_name, limit } => select_all(session, &table_name, limit),
    }
}

/// Render up to `limit` rows of a table as an aligned text table, with the
/// row id as the first column.
fn select_all(session: &Session, table_name: &str, limit: Option<usize>) -> Result<String> {
    let loaded = session
        .loaded
        .as_ref()
        .ok_or_else(|| anyhow!("no schema loaded"))?;
    let read = loaded.store.begin_read();
    let table = read
        .table_at(&Path::from(table_name))
        .ok_or_else(|| anyhow!("unknown table: {table_name}"))?;
    let ids = read.id_lookup();
    let unpack = |id| {
        ids.unpacked(&id)
            .map(|id| id.to_string())
            .ok_or_else(|| anyhow!("row id {id:?} is not in the id dictionary"))
    };

    let header: Vec<String> = std::iter::once("row_id".to_string())
        .chain(
            table
                .schema()
                .compiler_cols()
                .inner()
                .iter()
                .map(|c| c.name().to_string()),
        )
        .collect();
    let mut rows = Vec::new();
    for tuple in table.scan().take(limit.unwrap_or(usize::MAX)) {
        let mut row = vec![unpack(tuple.row_id())?];
        for value in tuple.column_values() {
            row.push(match value {
                StoreScalarValue::RowId(id) => unpack(*id)?,
                StoreScalarValue::I32(v) => v.to_string(),
                StoreScalarValue::I64(v) => v.to_string(),
                StoreScalarValue::U32(v) => v.to_string(),
                StoreScalarValue::U64(v) => v.to_string(),
                StoreScalarValue::String(v) => v.clone(),
            });
        }
        rows.push(row);
    }

    Ok(render_text_table(&header, &rows))
}

/// psql-style aligned table followed by a `(n rows)` footer.
fn render_text_table(header: &[String], rows: &[Vec<String>]) -> String {
    let mut widths: Vec<usize> = header.iter().map(|h| h.chars().count()).collect();
    for row in rows {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.chars().count());
        }
    }
    let line = |cells: &[String]| {
        cells
            .iter()
            .zip(&widths)
            .map(|(cell, &width)| format!(" {cell:<width$} "))
            .collect::<Vec<_>>()
            .join("|")
            .trim_end()
            .to_string()
    };

    let mut out = vec![line(header)];
    out.push(
        widths
            .iter()
            .map(|&width| "-".repeat(width + 2))
            .collect::<Vec<_>>()
            .join("+"),
    );
    out.extend(rows.iter().map(|row| line(row)));
    let n = rows.len();
    out.push(format!("({n} row{})", if n == 1 { "" } else { "s" }));
    out.join("\n")
}

const COPY_CHUNK_ROWS: usize = 500_000;

/// Load a delimited file with a header row into an existing table, mapping
/// file columns to schema columns by name.
fn copy_from_csv(
    session: &mut Session,
    table_name: &str,
    path: &str,
    delimiter: u8,
) -> Result<String> {
    copy_from_csv_chunked(session, table_name, path, delimiter, COPY_CHUNK_ROWS)
}

/// [`copy_from_csv`] with an explicit chunk size, separated out for tests.
///
/// Each chunk commits as its own transaction, so a malformed record part way
/// through the file leaves earlier chunks committed.
/// This is also done to reduce peak memory usage: sometimes importing large files
/// with lots of commit hashes can blow up the memory.
fn copy_from_csv_chunked(
    session: &mut Session,
    table_name: &str,
    path: &str,
    delimiter: u8,
    chunk_rows: usize,
) -> Result<String> {
    let loaded = session
        .loaded
        .as_mut()
        .ok_or_else(|| anyhow!("no schema loaded"))?;
    let column_names: Vec<String> = loaded
        .store
        .begin_read()
        .table_at(&Path::from(table_name))
        .ok_or_else(|| anyhow!("unknown table: {table_name}"))?
        .schema()
        .compiler_cols()
        .inner()
        .iter()
        .map(|column| column.name().to_string())
        .collect();

    let mut reader = csv::ReaderBuilder::new()
        .has_headers(true)
        .delimiter(delimiter)
        .from_path(path)
        .with_context(|| format!("failed to open csv {path}"))?;
    let headers = reader
        .headers()
        .with_context(|| format!("failed to read csv header from {path}"))?
        .clone();

    let mut indices = Vec::with_capacity(column_names.len());
    for name in &column_names {
        let mut matches = headers
            .iter()
            .enumerate()
            .filter(|(_, header)| header == name);
        let Some((index, _)) = matches.next() else {
            bail!("csv {path} is missing column: {name}");
        };
        if matches.next().is_some() {
            bail!("csv {path} has duplicate column: {name}");
        }
        indices.push(index);
    }

    let mut total = 0usize;
    let mut chunk: Vec<Vec<String>> = Vec::with_capacity(chunk_rows.min(1024));
    for (row_index, record) in reader.records().enumerate() {
        let record = record
            .with_context(|| format!("failed to read csv row {} from {path}", row_index + 1))?;
        let mut row = Vec::with_capacity(indices.len());
        for (&index, name) in indices.iter().zip(&column_names) {
            let field = record.get(index).ok_or_else(|| {
                anyhow!("csv row {}: missing field for column {name}", row_index + 1)
            })?;
            row.push(field.to_string());
        }
        chunk.push(row);

        if chunk.len() >= chunk_rows {
            total += add_rows(&mut loaded.store, table_name, &chunk)?.len();
            tracing::debug!("copied {total} rows into the store so far");
            chunk.clear();
        }
    }
    if !chunk.is_empty() {
        total += add_rows(&mut loaded.store, table_name, &chunk)?.len();
    }

    Ok(format!("copied {total} rows into {table_name}"))
}

fn create_sql_table(
    session: &mut Session,
    table_name: String,
    columns: Vec<Col>,
) -> Result<String> {
    let loaded = session.loaded.get_or_insert_with(empty_sql_state);
    let path = Path::from(table_name.as_str());
    let schema = sql_schema_from_cols(columns);

    if loaded.store.resolve_table(&path).is_some() {
        return Err(SQLModeError::TableExists { table: table_name }.into());
    }
    let has_data_commits = {
        let read = loaded.store.begin_read();
        read.heads()
            .iter()
            .any(|head| read.commit_by_hash(head).is_some())
    };
    if has_data_commits {
        return Err(SQLModeError::SchemaChangeAfterData.into());
    }

    loaded.store.create_table(path, schema)?;
    loaded.schema = SchemaSummary::from_store(loaded.schema.source.clone(), &loaded.store);

    Ok(format!("created table {table_name}"))
}

fn empty_sql_state() -> LoadedState {
    let store = Store::new();
    let source = PathBuf::from("<sql>");
    let schema = SchemaSummary::from_store(source, &store);
    LoadedState { store, schema }
}

fn sql_schema_from_cols(columns: Vec<Col>) -> Schema {
    Schema {
        entity_variant: EntityVariant::Table,
        columns: columns
            .into_iter()
            .map(|column| ColumnEntry {
                path: Path::from(column.col_name.as_str()),
                col_type: column.col_typ,
            })
            .collect(),
        primary_key: None,
    }
}

#[cfg(test)]
mod tests {
    use coln_flir_rs::ir::ColType;

    use super::*;
    use crate::repl::ShellMode;

    fn sql_session_with_person() -> Session {
        let mut session = Session {
            loaded: None,
            shell_mode: ShellMode::Sql,
            ..Session::default()
        };
        create_sql_table(
            &mut session,
            "Person".to_string(),
            vec![
                Col {
                    col_name: "name".to_string(),
                    col_typ: ColType::BuiltinTy {
                        builtin_ty: coln_flir_rs::ir::BuiltinTy::BuiltinStr,
                    },
                },
                Col {
                    col_name: "age".to_string(),
                    col_typ: ColType::BuiltinTy {
                        builtin_ty: coln_flir_rs::ir::BuiltinTy::BuiltinInt,
                    },
                },
            ],
        )
        .expect("create table");
        session
    }

    #[test]
    fn copy_requires_loaded_schema() {
        let err = copy_from_csv(
            &mut Session::default(),
            "Person",
            "tests/data/people.csv",
            b',',
        )
        .unwrap_err();
        assert_eq!(err.to_string(), "no schema loaded");
    }

    #[test]
    fn copy_rejects_unknown_table() {
        let mut session = sql_session_with_person();
        let err =
            copy_from_csv(&mut session, "Missing", "tests/data/people.csv", b',').unwrap_err();
        assert_eq!(err.to_string(), "unknown table: Missing");
    }

    #[test]
    fn copy_rejects_missing_file() {
        let mut session = sql_session_with_person();
        let err =
            copy_from_csv(&mut session, "Person", "tests/data/missing.csv", b',').unwrap_err();
        assert!(
            err.to_string()
                .contains("failed to open csv tests/data/missing.csv")
        );
    }

    /// A chunk size smaller than the file splits the copy into one commit per
    /// chunk while still ingesting every row.
    #[test]
    fn copy_commits_in_chunks() {
        let mut session = sql_session_with_person();
        let message =
            copy_from_csv_chunked(&mut session, "Person", "tests/data/people.csv", b',', 1)
                .expect("chunked copy");
        assert_eq!(message, "copied 2 rows into Person");

        let loaded = session.loaded.as_ref().expect("loaded session");
        let read = loaded.store.begin_read();
        let table = read.table_at(&"Person".into()).expect("Person table");
        assert_eq!(table.row_count(), 2);

        let data_commits = read
            .chunks_after(&[])
            .iter()
            .filter(|chunk| matches!(chunk, crate::commit::chunk::Chunk::Data(_)))
            .count();
        assert_eq!(data_commits, 2, "one commit per chunk");
    }

    #[test]
    fn copy_imports_tab_delimited_file() {
        let mut session = sql_session_with_person();
        let message = copy_from_csv(&mut session, "Person", "tests/data/people.tsv", b'\t')
            .expect("copy tsv");
        assert_eq!(message, "copied 2 rows into Person");

        let loaded = session.loaded.as_ref().expect("loaded session");
        let dump = loaded
            .store
            .begin_read()
            .table_at(&"Person".into())
            .expect("Person table")
            .dump();
        assert!(dump.contains("alice"));
        assert!(dump.contains("41"));
    }

    #[test]
    fn copy_rejects_missing_csv_column() {
        let mut session = Session {
            loaded: None,
            shell_mode: ShellMode::Sql,
            ..Session::default()
        };
        create_sql_table(
            &mut session,
            "Person".to_string(),
            vec![Col {
                col_name: "email".to_string(),
                col_typ: ColType::BuiltinTy {
                    builtin_ty: coln_flir_rs::ir::BuiltinTy::BuiltinStr,
                },
            }],
        )
        .expect("create table");

        let err = copy_from_csv(&mut session, "Person", "tests/data/people.csv", b',').unwrap_err();
        assert_eq!(
            err.to_string(),
            "csv tests/data/people.csv is missing column: email"
        );
    }

    #[test]
    fn copy_rejects_duplicate_csv_column() {
        let mut session = sql_session_with_person();
        let err =
            copy_from_csv(&mut session, "Person", "tests/data/people_dup.csv", b',').unwrap_err();
        assert_eq!(
            err.to_string(),
            "csv tests/data/people_dup.csv has duplicate column: name"
        );
    }

    #[test]
    fn select_renders_rows_up_to_limit() {
        let mut session = sql_session_with_person();
        copy_from_csv(&mut session, "Person", "tests/data/people.csv", b',').expect("copy");

        let all = select_all(&session, "Person", None).expect("select all");
        let lines: Vec<&str> = all.lines().collect();
        assert_eq!(lines[0], " row_id         | name  | age");
        assert_eq!(lines[1], "----------------+-------+-----");
        assert!(lines[2].ends_with(" | alice | 30"), "{all}");
        assert!(lines[3].ends_with(" | bob   | 41"), "{all}");
        assert_eq!(lines[4], "(2 rows)");

        let one = select_all(&session, "Person", Some(1)).expect("select limit 1");
        assert_eq!(one.lines().count(), 4);
        assert!(one.ends_with("(1 row)"));
    }

    #[test]
    fn select_rejects_unknown_table() {
        let session = sql_session_with_person();
        let err = select_all(&session, "Missing", None).unwrap_err();
        assert_eq!(err.to_string(), "unknown table: Missing");
    }

    #[test]
    fn copy_rejects_invalid_int_value() {
        let mut session = sql_session_with_person();
        let err = copy_from_csv(
            &mut session,
            "Person",
            "tests/data/people_bad_int.csv",
            b',',
        )
        .unwrap_err();
        assert_eq!(err.to_string(), "column 1: invalid int: not-a-number");
    }
}
