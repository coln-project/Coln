// SPDX-FileCopyrightText: 2026 Coln contributors
//
// SPDX-License-Identifier: Apache-2.0 OR MIT

use anyhow::{Context, Result, bail};
use coln_flir_rs::ir::BuiltinTy::{BuiltinInt, BuiltinStr};
use sqlparser::{
    ast::{
        ColumnDef, CopyLegacyOption, CopyOption, CopySource, CopyTarget, DataType, Expr, Insert,
        LimitClause, ObjectName, Query, SelectItem, SetExpr, Statement, TableFactor, TableObject,
        Value,
    },
    dialect::GenericDialect,
    parser::Parser,
};

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Col {
    pub(crate) col_name: String,
    pub(crate) col_typ: coln_flir_rs::ir::ColType,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Command {
    CreateTable {
        table_name: String,
        columns: Vec<Col>,
    },
    Insert {
        table_name: String,
        col_names: Vec<String>,
        values: Vec<Vec<String>>,
    },
    /// `COPY <table> FROM '<file>' WITH (FORMAT csv, HEADER true)`, with an
    /// optional `DELIMITER` such as `E'\t'` for tab-separated files.
    CopyFromCsv {
        table_name: String,
        path: String,
        delimiter: u8,
    },
    /// `SELECT * FROM <table> [LIMIT n]`.
    Select {
        table_name: String,
        limit: Option<usize>,
    },
}

pub(crate) fn parse_sql_statement(input: &str) -> Result<Command> {
    let dialect = GenericDialect {};
    let ast = Parser::parse_sql(&dialect, input).with_context(|| "failed to parse sql")?;

    // TODO support multi statement
    let [statement] = ast.as_slice() else {
        bail!("expected exactly one SQL statement");
    };

    match statement {
        Statement::CreateTable(sqlparser::ast::CreateTable { name, columns, .. }) => {
            parse_create_table(name, columns)
        }
        Statement::Insert(insert) => parse_insert(insert),
        Statement::Copy {
            source,
            to,
            target,
            options,
            legacy_options,
            values,
        } => parse_copy_from_csv(source, *to, target, options, legacy_options, values),
        Statement::Query(query) => parse_select(statement, query),
        _ => {
            bail!("Unsupported statements {}", input);
        }
    }
}

fn parse_create_table(name: &ObjectName, columns: &[ColumnDef]) -> Result<Command> {
    let mut cols = Vec::new();
    for col in columns {
        let col_typ = match &col.data_type {
            DataType::Int(_) | DataType::Integer(_) => coln_flir_rs::ir::ColType::BuiltinTy {
                builtin_ty: BuiltinInt,
            },
            DataType::Text | DataType::String(_) | DataType::Varchar(_) => {
                coln_flir_rs::ir::ColType::BuiltinTy {
                    builtin_ty: BuiltinStr,
                }
            }
            DataType::Uuid => coln_flir_rs::ir::ColType::RowId {
                path: "dummy".into(),
            },
            other => bail!("unsupported data type: {other}"),
        };
        cols.push(Col {
            col_name: col.name.to_string(),
            col_typ,
        })
    }
    Ok(Command::CreateTable {
        table_name: name.to_string(),
        columns: cols,
    })
}

fn parse_insert(insert: &Insert) -> Result<Command> {
    let TableObject::TableName(table) = &insert.table else {
        bail!("unsupported INSERT target: {}", insert.table);
    };
    if insert.columns.is_empty() {
        bail!("INSERT must specify column names");
    }
    if !insert.assignments.is_empty() {
        bail!("INSERT assignments are not supported");
    }
    if insert.returning.is_some() {
        bail!("INSERT RETURNING is not supported");
    }

    let source = insert
        .source
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("INSERT must provide VALUES"))?;
    let SetExpr::Values(values) = source.body.as_ref() else {
        bail!("only INSERT ... VALUES is supported");
    };

    let col_names = insert
        .columns
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>();
    let rows = values
        .rows
        .iter()
        .map(|row| {
            row.iter()
                .map(sql_expr_to_raw_value)
                .collect::<Result<Vec<_>>>()
        })
        .collect::<Result<Vec<_>>>()?;

    Ok(Command::Insert {
        table_name: table.to_string(),
        col_names,
        values: rows,
    })
}

fn parse_copy_from_csv(
    source: &CopySource,
    to: bool,
    target: &CopyTarget,
    options: &[CopyOption],
    legacy_options: &[CopyLegacyOption],
    values: &[Option<String>],
) -> Result<Command> {
    if to {
        bail!("COPY TO is not supported");
    }
    let CopySource::Table {
        table_name,
        columns,
    } = source
    else {
        bail!("COPY FROM only supports a table source");
    };
    if !columns.is_empty() {
        bail!("COPY column lists are not supported");
    }
    let CopyTarget::File { filename } = target else {
        bail!("COPY FROM only supports a file source");
    };
    if !legacy_options.is_empty() {
        bail!("legacy COPY options are not supported; use WITH (FORMAT csv, HEADER true)");
    }
    if !values.is_empty() {
        bail!("inline COPY values are not supported");
    }

    let mut format_csv = false;
    let mut header = false;
    let mut delimiter = b',';
    for option in options {
        match option {
            CopyOption::Format(format) => {
                if !format.value.eq_ignore_ascii_case("csv") {
                    bail!("unsupported COPY format: {format}");
                }
                format_csv = true;
            }
            CopyOption::Header(value) => header = *value,
            CopyOption::Delimiter(value) => delimiter = *value as u8,
            other => bail!("unsupported COPY option: {other}"),
        }
    }
    if !format_csv {
        bail!("COPY requires FORMAT csv");
    }
    if !header {
        bail!("COPY requires HEADER true");
    }

    Ok(Command::CopyFromCsv {
        table_name: table_name.to_string(),
        path: filename.clone(),
        delimiter,
    })
}

const SELECT_USAGE: &str = "only `SELECT * FROM <table> [LIMIT n]` is supported";

fn parse_select(statement: &Statement, query: &Query) -> Result<Command> {
    let SetExpr::Select(select) = query.body.as_ref() else {
        bail!(SELECT_USAGE);
    };
    let [SelectItem::Wildcard(_)] = select.projection.as_slice() else {
        bail!(SELECT_USAGE);
    };
    let [from] = select.from.as_slice() else {
        bail!(SELECT_USAGE);
    };
    let TableFactor::Table { name, .. } = &from.relation else {
        bail!(SELECT_USAGE);
    };
    let limit = match &query.limit_clause {
        None => None,
        Some(LimitClause::LimitOffset {
            limit: Some(Expr::Value(value)),
            offset: None,
            limit_by,
        }) if limit_by.is_empty() => {
            let Value::Number(n, _) = &value.value else {
                bail!("LIMIT must be a non-negative integer");
            };
            Some(
                n.parse::<usize>()
                    .with_context(|| format!("LIMIT must be a non-negative integer, got {n}"))?,
            )
        }
        Some(_) => bail!(SELECT_USAGE),
    };

    // `Select` and `Query` carry many optional clauses (WHERE, GROUP BY,
    // ORDER BY, joins, ...). Rather than check each, require the statement to
    // print back exactly as the canonical form we accept.
    let mut canonical = format!("SELECT * FROM {name}");
    if let Some(limit_clause) = &query.limit_clause {
        canonical.push_str(&limit_clause.to_string());
    }
    if statement.to_string() != canonical {
        bail!(SELECT_USAGE);
    }

    Ok(Command::Select {
        table_name: name.to_string(),
        limit,
    })
}

fn sql_expr_to_raw_value(expr: &Expr) -> Result<String> {
    let Expr::Value(value) = expr else {
        bail!("only literal INSERT values are supported");
    };

    match &value.value {
        Value::SingleQuotedString(value) | Value::DoubleQuotedString(value) => Ok(value.clone()),
        Value::Number(value, _) => Ok(value.clone()),
        other => bail!("unsupported INSERT value: {other}"),
    }
}
