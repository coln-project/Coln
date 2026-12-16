// SPDX-FileCopyrightText: 2026 Coln contributors
//
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Rendering for `.tables`: one box per table listing its columns, laid out
//! side by side to fit the terminal, in the style of DuckDB's `.tables`.

use crate::ir::EntityVariant;
use crate::repl::exe::{SchemaSummary, TableSummary};

/// Layout width when the output is not a terminal.
const DEFAULT_WIDTH: usize = 80;
/// Spaces between two boxes on the same line.
const GAP: usize = 1;

const UNDERLINE: &str = "\x1b[4m";
const NO_UNDERLINE: &str = "\x1b[24m";

/// Render every table of `schema` as a box, under a rule naming its source.
///
/// `row_count` gives a table's number of rows, if it has stored rows. `width`
/// is the terminal's width: boxes wrap onto further lines to fit it. With
/// `styled`, the names of primary key columns are underlined with ANSI escape
/// codes.
pub(super) fn render_tables(
    schema: &SchemaSummary,
    row_count: impl Fn(&str) -> Option<usize>,
    width: Option<usize>,
    styled: bool,
) -> String {
    if schema.tables.is_empty() {
        return "no tables".to_string();
    }

    let width = width.unwrap_or(DEFAULT_WIDTH);
    let boxes: Vec<Vec<String>> = schema
        .tables
        .iter()
        .map(|table| table_box(table, row_count(&table.path), styled))
        .collect();

    let mut body = Vec::new();
    let mut layout_width = 0;
    for line in pack(&boxes, width) {
        let line_width: usize = line.iter().map(|&index| box_width(&boxes[index])).sum();
        layout_width = layout_width.max(line_width + GAP * (line.len() - 1));
        body.extend(join_side_by_side(&boxes, &line));
    }

    let mut out = vec![rule(&schema.source.display().to_string(), layout_width)];
    out.extend(body);
    out.join("\n")
}

/// The lines of one table's box, all of the same width once escape codes are
/// left out.
fn table_box(table: &TableSummary, rows: Option<usize>, styled: bool) -> Vec<String> {
    let mut content = vec![Line::Centered(table.path.clone())];
    if !matches!(table.entity_variant, EntityVariant::Table) {
        content.push(Line::Centered(format!("({})", table.entity_variant)));
    }
    content.push(Line::Blank);

    if table.columns.is_empty() {
        content.push(Line::Left("(no columns)".to_string()));
    } else {
        let name_width = table
            .columns
            .iter()
            .map(|column| text_width(&column.name))
            .max()
            .unwrap_or(0);
        content.extend(table.columns.iter().map(|column| Line::Column {
            name: column.name.clone(),
            pad: name_width - text_width(&column.name),
            ty: column.ty.clone(),
            underline: styled && column.primary_key,
        }));
    }

    if let Some(rows) = rows {
        content.push(Line::Blank);
        content.push(Line::Centered(format!(
            "{rows} row{}",
            if rows == 1 { "" } else { "s" }
        )));
    }

    let inner = content.iter().map(Line::width).max().unwrap_or(0);
    let border = "─".repeat(inner + 2);
    let mut lines = vec![format!("┌{border}┐")];
    lines.extend(
        content
            .iter()
            .map(|line| format!("│ {} │", line.render(inner))),
    );
    lines.push(format!("└{border}┘"));
    lines
}

enum Line {
    Blank,
    Left(String),
    Centered(String),
    /// A column's name, padded by `pad` spaces to line up the types.
    Column {
        name: String,
        pad: usize,
        ty: String,
        underline: bool,
    },
}

impl Line {
    /// The width on screen, which leaves out escape codes.
    fn width(&self) -> usize {
        match self {
            Line::Blank => 0,
            Line::Left(text) | Line::Centered(text) => text_width(text),
            Line::Column { name, pad, ty, .. } => text_width(name) + pad + 2 + text_width(ty),
        }
    }

    /// The line padded with spaces to exactly `inner` characters on screen.
    fn render(&self, inner: usize) -> String {
        let left = match self {
            Line::Centered(_) => (inner - self.width()) / 2,
            _ => 0,
        };
        let text = match self {
            Line::Blank => String::new(),
            Line::Left(text) | Line::Centered(text) => text.clone(),
            Line::Column {
                name,
                pad,
                ty,
                underline,
            } => {
                let name = if *underline {
                    format!("{UNDERLINE}{name}{NO_UNDERLINE}")
                } else {
                    name.clone()
                };
                format!("{name}{}  {ty}", " ".repeat(*pad))
            }
        };
        let right = inner - left - self.width();
        format!("{}{text}{}", " ".repeat(left), " ".repeat(right))
    }
}

/// The width of a box, read from its top border, which has no escape codes.
fn box_width(table_box: &[String]) -> usize {
    text_width(&table_box[0])
}

/// Group boxes, in order, into lines no wider than `width`. A box wider than
/// `width` gets a line to itself.
fn pack(boxes: &[Vec<String>], width: usize) -> Vec<Vec<usize>> {
    let mut lines: Vec<Vec<usize>> = Vec::new();
    let mut used = 0;
    for (index, table_box) in boxes.iter().enumerate() {
        let this_width = box_width(table_box);
        match lines.last_mut() {
            Some(line) if used + GAP + this_width <= width => {
                line.push(index);
                used += GAP + this_width;
            }
            _ => {
                lines.push(vec![index]);
                used = this_width;
            }
        }
    }
    lines
}

/// Print the boxes `line` indexes next to each other, top-aligned.
fn join_side_by_side(boxes: &[Vec<String>], line: &[usize]) -> Vec<String> {
    let height = line
        .iter()
        .map(|&index| boxes[index].len())
        .max()
        .unwrap_or(0);
    let gap = " ".repeat(GAP);
    (0..height)
        .map(|row| {
            line.iter()
                .map(|&index| {
                    let table_box = &boxes[index];
                    table_box
                        .get(row)
                        .cloned()
                        .unwrap_or_else(|| " ".repeat(box_width(table_box)))
                })
                .collect::<Vec<_>>()
                .join(&gap)
                .trim_end()
                .to_string()
        })
        .collect()
}

/// A horizontal rule `width` characters wide with `title` in its middle.
fn rule(title: &str, width: usize) -> String {
    let title = format!(" {title} ");
    let dashes = width.saturating_sub(text_width(&title)).max(4);
    let left = dashes / 2;
    format!("{}{title}{}", "─".repeat(left), "─".repeat(dashes - left))
}

fn text_width(text: &str) -> usize {
    text.chars().count()
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::repl::exe::ColumnSummary;

    fn table(path: &str, columns: &[(&str, &str)]) -> TableSummary {
        TableSummary {
            path: path.to_string(),
            entity_variant: EntityVariant::Table,
            columns: columns
                .iter()
                .map(|(name, ty)| ColumnSummary {
                    name: name.to_string(),
                    ty: ty.to_string(),
                    primary_key: false,
                })
                .collect(),
        }
    }

    fn person_keyed_by_name() -> SchemaSummary {
        let mut person = table("Person", &[("name", "string"), ("age", "int")]);
        person.columns[0].primary_key = true;
        schema(vec![person])
    }

    fn schema(tables: Vec<TableSummary>) -> SchemaSummary {
        SchemaSummary {
            source: PathBuf::from("<sql>"),
            table_count: tables.len(),
            law_count: 0,
            tables,
        }
    }

    #[test]
    fn renders_one_box_per_table() {
        let schema = schema(vec![
            table("Person", &[("name", "string"), ("age", "int")]),
            table("Pet", &[("owner", "entity(Person)")]),
        ]);
        let rows = |path: &str| (path == "Person").then_some(2);
        let rendered = render_tables(&schema, rows, Some(80), true);
        let expected = [
            "───────────────── <sql> ──────────────────",
            "┌──────────────┐ ┌───────────────────────┐",
            "│    Person    │ │          Pet          │",
            "│              │ │                       │",
            "│ name  string │ │ owner  entity(Person) │",
            "│ age   int    │ └───────────────────────┘",
            "│              │",
            "│    2 rows    │",
            "└──────────────┘",
        ];
        assert_eq!(rendered, expected.join("\n"), "\n{rendered}");
    }

    #[test]
    fn wraps_boxes_to_the_terminal_width() {
        let schema = schema(vec![
            table("A", &[("x", "int")]),
            table("B", &[("y", "int")]),
        ]);
        let wide = render_tables(&schema, |_| None, Some(80), false);
        let narrow = render_tables(&schema, |_| None, Some(10), false);
        assert_eq!(wide.lines().count(), 1 + 5);
        assert_eq!(narrow.lines().count(), 1 + 5 + 5);
    }

    #[test]
    fn marks_views_and_tables_without_columns() {
        let mut view = table("V", &[("x", "int")]);
        view.entity_variant = EntityVariant::View {
            materialization: crate::ir::Materialization::Memoized,
        };
        let schema = schema(vec![table("Graphs", &[]), view]);
        let rendered = render_tables(&schema, |_| Some(1), None, false);
        assert!(rendered.contains("│ (no columns) │"), "\n{rendered}");
        assert!(rendered.contains("(view)"), "\n{rendered}");
        assert!(rendered.contains("1 row "), "\n{rendered}");
    }

    #[test]
    fn underlines_primary_key_columns_when_styled() {
        let rendered = render_tables(&person_keyed_by_name(), |_| None, None, true);
        let expected = [
            "──── <sql> ─────",
            "┌──────────────┐",
            "│    Person    │",
            "│              │",
            "│ \x1b[4mname\x1b[24m  string │",
            "│ age   int    │",
            "└──────────────┘",
        ];
        assert_eq!(rendered, expected.join("\n"), "\n{rendered}");
    }

    #[test]
    fn leaves_primary_key_columns_plain_when_unstyled() {
        let rendered = render_tables(&person_keyed_by_name(), |_| None, None, false);
        assert!(!rendered.contains('\x1b'), "\n{rendered}");
        assert!(rendered.contains("│ name  string │"), "\n{rendered}");
    }

    #[test]
    fn reports_no_tables() {
        assert_eq!(
            render_tables(&schema(vec![]), |_| None, None, false),
            "no tables"
        );
    }
}
