// SPDX-FileCopyrightText: 2026 Coln contributors
//
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Syntax highlighting for the REPL, using the DuckDB shell's colour scheme.
//!
//! The lexer is deliberately forgiving: it runs on every keystroke, so it must
//! classify half-typed input such as an unterminated string rather than fail.

use std::ops::Range;

use terminal_colorsaurus::{QueryOptions, ThemeMode};

use crate::repl::ShellMode;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Style {
    Keyword,
    String,
    /// Numbers and coln row ids.
    Number,
    Comment,
    /// Unterminated strings, comments, and quoted identifiers.
    Error,
    /// The name part of the prompt, such as `coln-sql` in `coln-sql> `.
    Prompt,
    /// The prompt shown while a statement spans several lines.
    Continuation,
}

/// The DuckDB shell's dark and light colour schemes, as 256-colour ANSI codes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Palette {
    #[default]
    Dark,
    Light,
}

impl Palette {
    /// Pick the palette from the terminal's background colour, as DuckDB does.
    /// Falls back to dark when the terminal does not answer the query.
    pub(super) fn detect() -> Self {
        match terminal_colorsaurus::theme_mode(QueryOptions::default()) {
            Ok(ThemeMode::Dark) => Palette::Dark,
            Ok(ThemeMode::Light) => Palette::Light,
            Err(err) => {
                tracing::debug!(error = %err, "terminal background query failed; using dark palette");
                Palette::Dark
            }
        }
    }

    fn sgr(self, style: Style) -> &'static str {
        match (self, style) {
            (Palette::Dark, Style::Keyword) => "\x1b[1;38;5;33m",
            (Palette::Dark, Style::String) => "\x1b[38;5;220m",
            (Palette::Dark, Style::Number) => "\x1b[38;5;212m",
            (Palette::Dark, Style::Error) => "\x1b[38;5;203m",
            (Palette::Dark, Style::Prompt) => "\x1b[1;38;5;208m",
            (Palette::Light, Style::Keyword) => "\x1b[1;38;5;27m",
            (Palette::Light, Style::String) => "\x1b[38;5;58m",
            (Palette::Light, Style::Number) => "\x1b[38;5;90m",
            (Palette::Light, Style::Error) => "\x1b[38;5;124m",
            (Palette::Light, Style::Prompt) => "\x1b[1;38;5;166m",
            (_, Style::Comment | Style::Continuation) => "\x1b[90m",
        }
    }

    fn paint(self, style: Style, text: &str, out: &mut String) {
        out.push_str(self.sgr(style));
        out.push_str(text);
        out.push_str(RESET);
    }
}

const RESET: &str = "\x1b[0m";

#[rustfmt::skip]
const SQL_KEYWORDS: &[&str] = &[
    "ADD", "ALL", "ALTER", "AND", "AS", "ASC", "BEGIN", "BETWEEN", "BIGINT", "BY", "CASE",
    "COMMIT", "COPY", "CREATE", "CROSS", "CSV", "DEFAULT", "DELETE", "DELIMITER", "DESC",
    "DISTINCT", "DROP", "ELSE", "END", "EXCEPT", "EXISTS", "FALSE", "FORMAT", "FROM", "FULL",
    "GROUP", "HAVING", "HEADER", "IN", "INNER", "INSERT", "INT", "INTEGER", "INTERSECT", "INTO",
    "IS", "JOIN", "KEY", "LEFT", "LIKE", "LIMIT", "NOT", "NULL", "OFFSET", "ON", "OR", "ORDER",
    "OUTER", "PRIMARY", "REFERENCES", "RIGHT", "ROLLBACK", "SELECT", "SET", "STRING", "TABLE",
    "TEXT", "THEN", "TO", "TRANSACTION", "TRUE", "UNION", "UNIQUE", "UPDATE", "USING", "UUID",
    "VALUES", "VARCHAR", "WHEN", "WHERE", "WITH",
];

const COLN_KEYWORDS: &[&str] = &["add", "begin", "commit", "transact", "values"];

/// Wrap the classified spans of `line` in ANSI colour codes.
pub(super) fn highlight(palette: Palette, mode: ShellMode, line: &str) -> String {
    let mut out = String::with_capacity(line.len() * 2);
    let mut last = 0;
    for (range, style) in classify(mode, line) {
        out.push_str(&line[last..range.start]);
        palette.paint(style, &line[range.clone()], &mut out);
        last = range.end;
    }
    out.push_str(&line[last..]);
    out
}

/// Colour a prompt like `coln-sql> `: the name in the prompt colour, or the
/// whole of a `....> ` continuation prompt in grey.
pub(super) fn prompt(palette: Palette, prompt: &str) -> String {
    let name = prompt.trim_end_matches(['>', ' ']);
    let mut out = String::with_capacity(prompt.len() + 16);
    if name.chars().all(|c| c == '.') {
        palette.paint(Style::Continuation, prompt, &mut out);
    } else {
        palette.paint(Style::Prompt, name, &mut out);
        out.push_str(&prompt[name.len()..]);
    }
    out
}

/// Byte ranges of `line` that get a colour, in order and non-overlapping.
pub(super) fn classify(mode: ShellMode, line: &str) -> Vec<(Range<usize>, Style)> {
    if line.trim_start().starts_with('.') {
        return classify_meta(line);
    }
    match mode {
        ShellMode::Sql => classify_sql(line),
        ShellMode::Coln => classify_coln(line),
    }
}

/// Like DuckDB: the command as a keyword and each argument as a string.
fn classify_meta(line: &str) -> Vec<(Range<usize>, Style)> {
    let mut spans = Vec::new();
    let mut words = line.split_whitespace();
    let mut offset = 0;
    let mut next_range = |word: &str| {
        let start = offset + line[offset..].find(word).expect("word comes from line");
        offset = start + word.len();
        start..offset
    };
    if let Some(command) = words.next() {
        spans.push((next_range(command), Style::Keyword));
    }
    for argument in words {
        spans.push((next_range(argument), Style::String));
    }
    spans
}

fn classify_sql(line: &str) -> Vec<(Range<usize>, Style)> {
    let bytes = line.as_bytes();
    let mut spans = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let start = i;
        let style = match bytes[i] {
            b'-' if bytes.get(i + 1) == Some(&b'-') => {
                i = line.len();
                Some(Style::Comment)
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => match line[i + 2..].find("*/") {
                Some(j) => {
                    i += 2 + j + 2;
                    Some(Style::Comment)
                }
                None => {
                    i = line.len();
                    Some(Style::Error)
                }
            },
            b'\'' => {
                let (end, closed) = sql_string_end(bytes, i + 1, false);
                i = end;
                Some(if closed { Style::String } else { Style::Error })
            }
            b'e' | b'E' if bytes.get(i + 1) == Some(&b'\'') => {
                let (end, closed) = sql_string_end(bytes, i + 2, true);
                i = end;
                Some(if closed { Style::String } else { Style::Error })
            }
            // Quoted identifier: plain, but consumed so its contents are not keywords.
            b'"' => match closing_quote(line, i) {
                Some(end) => {
                    i = end;
                    None
                }
                None => {
                    i = line.len();
                    Some(Style::Error)
                }
            },
            b'0'..=b'9' => {
                i = skip_while(bytes, i, |b| b.is_ascii_digit() || b == b'.');
                Some(Style::Number)
            }
            b if is_ident_start(b) => {
                i = skip_while(bytes, i, is_ident_continue);
                let word = &line[start..i];
                SQL_KEYWORDS
                    .iter()
                    .any(|k| k.eq_ignore_ascii_case(word))
                    .then_some(Style::Keyword)
            }
            _ => {
                i += line[i..].chars().next().map_or(1, char::len_utf8);
                None
            }
        };
        if let Some(style) = style {
            spans.push((start..i, style));
        }
    }
    spans
}

/// Scan a string literal whose body starts at `i`. Returns the index just past
/// the closing quote and `true`, or the end of input and `false` if the string
/// is unterminated. A doubled `''` is an escaped quote; in `E'...'` strings so
/// is `\'`.
fn sql_string_end(bytes: &[u8], mut i: usize, backslash_escapes: bool) -> (usize, bool) {
    while i < bytes.len() {
        match bytes[i] {
            b'\\' if backslash_escapes => i += 2,
            b'\'' if bytes.get(i + 1) == Some(&b'\'') => i += 2,
            b'\'' => return (i + 1, true),
            _ => i += 1,
        }
    }
    (bytes.len(), false)
}

fn classify_coln(line: &str) -> Vec<(Range<usize>, Style)> {
    let bytes = line.as_bytes();
    let mut spans = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let start = i;
        let style = match bytes[i] {
            b'"' => match closing_quote(line, i) {
                Some(end) => {
                    i = end;
                    Some(Style::String)
                }
                None => {
                    i = line.len();
                    Some(Style::Error)
                }
            },
            b'#' => {
                i = skip_while(bytes, i + 1, |b| b.is_ascii_hexdigit() || b == b':');
                Some(Style::Number)
            }
            b'-' | b'0'..=b'9' => {
                i = skip_while(bytes, i + 1, |b| b.is_ascii_digit());
                (i > start + 1 || bytes[start] != b'-').then_some(Style::Number)
            }
            b if is_ident_start(b) => {
                i = skip_while(bytes, i, is_ident_continue);
                COLN_KEYWORDS
                    .contains(&&line[start..i])
                    .then_some(Style::Keyword)
            }
            _ => {
                i += line[i..].chars().next().map_or(1, char::len_utf8);
                None
            }
        };
        if let Some(style) = style {
            spans.push((start..i, style));
        }
    }
    spans
}

/// Index just past the `"` closing the one at `open`, if there is one.
fn closing_quote(line: &str, open: usize) -> Option<usize> {
    line[open + 1..].find('"').map(|j| open + 1 + j + 1)
}

fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

fn is_ident_continue(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn skip_while(bytes: &[u8], mut i: usize, pred: impl Fn(u8) -> bool) -> usize {
    while i < bytes.len() && pred(bytes[i]) {
        i += 1;
    }
    i
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The highlighted substrings of `line`, paired with their style.
    fn words(mode: ShellMode, line: &str) -> Vec<(&str, Style)> {
        classify(mode, line)
            .into_iter()
            .map(|(range, style)| (&line[range], style))
            .collect()
    }

    #[test]
    fn sql_keywords_literals_and_identifiers() {
        use Style::*;
        assert_eq!(
            words(
                ShellMode::Sql,
                "select * from Person where name = 'o''neil' and age is not null limit 10;"
            ),
            vec![
                ("select", Keyword),
                ("from", Keyword),
                ("where", Keyword),
                ("'o''neil'", String),
                ("and", Keyword),
                ("is", Keyword),
                ("not", Keyword),
                ("null", Keyword),
                ("limit", Keyword),
                ("10", Number),
            ]
        );
    }

    #[test]
    fn sql_escape_string_and_quoted_identifier() {
        use Style::*;
        assert_eq!(
            words(
                ShellMode::Sql,
                r#"copy "select" from 'a.tsv' with (delimiter E'\'');"#
            ),
            vec![
                ("copy", Keyword),
                ("from", Keyword),
                ("'a.tsv'", String),
                ("with", Keyword),
                ("delimiter", Keyword),
                (r"E'\''", String),
            ]
        );
    }

    #[test]
    fn sql_comments() {
        use Style::*;
        assert_eq!(
            words(ShellMode::Sql, "select /* all */ * -- rest"),
            vec![
                ("select", Keyword),
                ("/* all */", Comment),
                ("-- rest", Comment)
            ]
        );
    }

    #[test]
    fn unterminated_tokens_are_errors_to_end_of_line() {
        use Style::*;
        assert_eq!(
            words(ShellMode::Sql, "select 'abc"),
            vec![("select", Keyword), ("'abc", Error)]
        );
        assert_eq!(
            words(ShellMode::Sql, "select \"ab"),
            vec![("select", Keyword), ("\"ab", Error)]
        );
        assert_eq!(
            words(ShellMode::Sql, "select /* ab"),
            vec![("select", Keyword), ("/* ab", Error)]
        );
        assert_eq!(
            words(ShellMode::Coln, "add T values (\"ali"),
            vec![("add", Keyword), ("values", Keyword), ("\"ali", Error)]
        );
    }

    #[test]
    fn coln_statement() {
        use Style::*;
        assert_eq!(
            words(
                ShellMode::Coln,
                "begin transact; g = add T values (-7 \"select\" #0a1b:2); commit;"
            ),
            vec![
                ("begin", Keyword),
                ("transact", Keyword),
                ("add", Keyword),
                ("values", Keyword),
                ("-7", Number),
                ("\"select\"", String),
                ("#0a1b:2", Number),
                ("commit", Keyword),
            ]
        );
    }

    #[test]
    fn meta_command_and_arguments() {
        use Style::*;
        assert_eq!(
            words(ShellMode::Sql, "  .load a.json  load Path"),
            vec![
                (".load", Keyword),
                ("a.json", String),
                ("load", String),
                ("Path", String),
            ]
        );
    }

    /// Codes captured from `duckdb -dark-mode` and `duckdb -light-mode` (v2.0.0).
    #[test]
    fn palettes_match_duckdb() {
        assert_eq!(
            highlight(Palette::Dark, ShellMode::Sql, "select 'a', 1, 'b"),
            "\x1b[1;38;5;33mselect\x1b[0m \x1b[38;5;220m'a'\x1b[0m, \
             \x1b[38;5;212m1\x1b[0m, \x1b[38;5;203m'b\x1b[0m"
        );
        assert_eq!(
            highlight(Palette::Light, ShellMode::Sql, "select 'a', 1, 'b"),
            "\x1b[1;38;5;27mselect\x1b[0m \x1b[38;5;58m'a'\x1b[0m, \
             \x1b[38;5;90m1\x1b[0m, \x1b[38;5;124m'b\x1b[0m"
        );
    }

    #[test]
    fn prompt_colours_name_or_continuation() {
        assert_eq!(
            prompt(Palette::Dark, "coln-sql> "),
            "\x1b[1;38;5;208mcoln-sql\x1b[0m> "
        );
        assert_eq!(
            prompt(Palette::Light, "coln-store> "),
            "\x1b[1;38;5;166mcoln-store\x1b[0m> "
        );
        assert_eq!(prompt(Palette::Dark, "....> "), "\x1b[90m....> \x1b[0m");
    }

    #[test]
    fn non_ascii_text_is_preserved() {
        let line = "select 'héllo' from tàble";
        let colored = highlight(Palette::Dark, ShellMode::Sql, line);
        let plain = colored
            .replace(Palette::Dark.sgr(Style::Keyword), "")
            .replace(Palette::Dark.sgr(Style::String), "")
            .replace(RESET, "");
        assert_eq!(plain, line);
    }
}
