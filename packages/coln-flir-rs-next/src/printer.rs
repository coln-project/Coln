// SPDX-FileCopyrightText: 2026 Coln contributors
//
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Printing s-expressions. Mirrors `SExp.Printer` in the Haskell package
//! `coln-flir`, and produces exactly the same text.
//!
//! The Haskell printer renders a compound datum as the `prettyprinter`
//! document `"(" <> group (nest 1 (vsep items)) <> ")"`, laid out with
//! `layoutPretty defaultLayoutOptions` (80 columns, ribbon fraction 1). For
//! documents of this restricted shape, the layout algorithm amounts to the
//! following: a compound is printed on one line if it fits, together with the
//! closing parentheses that immediately follow it, within the page width.
//! Otherwise, its elements are put on separate lines, indented one more space
//! than the *nesting level* of the compound (which is the number of enclosing
//! compounds, not the column of its opening parenthesis).

use crate::datum::{Datum, SimpleDatum};
use crate::letter_table::LETTER_RANGES;
use std::fmt::Write;

/// The page width used by the Haskell implementation.
pub const DEFAULT_WIDTH: usize = 80;

/// GHC's `Data.Char.isLetter`.
pub fn is_letter(c: char) -> bool {
    let c = c as u32;
    LETTER_RANGES
        .binary_search_by(|&(lo, hi)| {
            if hi < c {
                std::cmp::Ordering::Less
            } else if lo > c {
                std::cmp::Ordering::Greater
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .is_ok()
}

pub fn valid_word_start(c: char) -> bool {
    is_letter(c) || c == '.' || c == '/'
}

pub fn valid_word_inner(c: char) -> bool {
    valid_word_start(c) || c.is_ascii_digit() || c == '-'
}

/// Whether `c` must be escaped inside text delimited by `delim`.
pub fn needs_escape(delim: char, c: char) -> bool {
    c == delim || c == '\\' || c < '\x20'
}

fn escape_for_delim(out: &mut String, delim: char, t: &str) {
    for c in t.chars() {
        if !needs_escape(delim, c) {
            out.push(c);
            continue;
        }
        match c {
            c if c == delim => {
                out.push('\\');
                out.push(delim);
            }
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c => write!(out, "\\u{:04x}", c as u32).unwrap(),
        }
    }
}

/// A word (variable, symbol or keyword name), quoted with backticks if it
/// contains non-word characters.
fn word_safe(out: &mut String, t: &str) {
    let mut chars = t.chars();
    let plain = match chars.next() {
        None => false,
        Some(c) => valid_word_start(c) && chars.all(valid_word_inner),
    };
    if plain {
        out.push_str(t);
    } else {
        out.push('`');
        escape_for_delim(out, '`', t);
        out.push('`');
    }
}

/// Print a simple datum.
pub fn print_simple(out: &mut String, s: &SimpleDatum) {
    match s {
        SimpleDatum::Int(i) => write!(out, "{i}").unwrap(),
        SimpleDatum::String(t) => {
            out.push('"');
            escape_for_delim(out, '"', t);
            out.push('"');
        }
        SimpleDatum::Var(v) => {
            out.push('%');
            word_safe(out, v);
        }
        SimpleDatum::Symbol(s) => {
            out.push('\'');
            word_safe(out, &s.0);
        }
        SimpleDatum::Keyword(k) => word_safe(out, k),
        SimpleDatum::Hash(h) => {
            out.push('#');
            out.push_str(&crate::base64::encode(h));
        }
    }
}

/// Print a datum on a single line.
pub fn print_flat<L>(out: &mut String, d: &Datum<L>) {
    match d {
        Datum::Simple(s, _) => print_simple(out, s),
        Datum::Compound(xs, _) => {
            out.push('(');
            for (i, x) in xs.iter().enumerate() {
                if i > 0 {
                    out.push(' ');
                }
                print_flat(out, x);
            }
            out.push(')');
        }
    }
}

struct Printer {
    out: String,
    /// The start of the current line in `out`
    line_start: usize,
    width: usize,
}

impl Printer {
    /// The current column, counted in characters as `prettyprinter` does
    fn column(&self) -> usize {
        self.out[self.line_start..].chars().count()
    }

    fn newline(&mut self, indent: usize) {
        self.out.push('\n');
        self.line_start = self.out.len();
        self.out.extend(std::iter::repeat_n(' ', indent));
    }

    /// Print `d` with nesting level `nest`, where `trailing` characters will
    /// follow it on the same line.
    fn datum<L>(&mut self, d: &Datum<L>, nest: usize, trailing: usize) {
        let Datum::Compound(xs, _) = d else {
            print_flat(&mut self.out, d);
            return;
        };
        let mut flat = String::new();
        print_flat(&mut flat, d);
        if self.column() + flat.chars().count() + trailing <= self.width {
            self.out.push_str(&flat);
            return;
        }
        self.out.push('(');
        for (i, x) in xs.iter().enumerate() {
            if i > 0 {
                self.newline(nest + 1);
            }
            let last = i + 1 == xs.len();
            self.datum(x, nest + 1, if last { trailing + 1 } else { 0 });
        }
        self.out.push(')');
    }
}

/// Print a datum, as the Haskell `pretty`.
pub fn print_datum<L>(d: &Datum<L>) -> String {
    print_data(std::slice::from_ref(d))
}

/// Print a sequence of data on separate lines, as the Haskell
/// `vsep (pretty <$> ds)`. The result does not end in a newline.
pub fn print_data<L>(ds: &[Datum<L>]) -> String {
    print_data_with_width(ds, DEFAULT_WIDTH)
}

/// Like [`print_data`], with a page width other than [`DEFAULT_WIDTH`].
pub fn print_data_with_width<L>(ds: &[Datum<L>], width: usize) -> String {
    let mut p = Printer {
        out: String::new(),
        line_start: 0,
        width,
    };
    for (i, d) in ds.iter().enumerate() {
        if i > 0 {
            p.newline(0);
        }
        p.datum(d, 0, 0);
    }
    p.out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::datum::{compound, kw, simple};

    #[test]
    fn letter_table_is_sorted_and_disjoint() {
        for w in LETTER_RANGES.windows(2) {
            assert!(w[0].0 <= w[0].1 && w[0].1 + 1 < w[1].0, "{w:?}");
        }
    }

    #[test]
    fn letters() {
        assert!(is_letter('a') && is_letter('Z') && is_letter('é') && is_letter('漢'));
        assert!(!is_letter('1') && !is_letter('-') && !is_letter(' ') && !is_letter('\u{301}'));
    }

    #[test]
    fn words() {
        let p = |s: SimpleDatum| {
            let mut out = String::new();
            print_simple(&mut out, &s);
            out
        };
        assert_eq!(p(SimpleDatum::Keyword("abc".into())), "abc");
        assert_eq!(p(SimpleDatum::Keyword("".into())), "``");
        assert_eq!(p(SimpleDatum::Keyword("=".into())), "`=`");
        assert_eq!(p(SimpleDatum::Var("a.b-1".into())), "%a.b-1");
        assert_eq!(p(SimpleDatum::Var("1a".into())), "%`1a`");
        assert_eq!(p(SimpleDatum::Symbol("a`b".into())), "'`a\\`b`");
        assert_eq!(
            p(SimpleDatum::String("\"\u{1}\n".into())),
            "\"\\\"\\u0001\\n\""
        );
        assert_eq!(p(SimpleDatum::Hash(vec![0, 1])), "#AAE=");
        assert_eq!(p(SimpleDatum::Int(i64::MIN)), "-9223372036854775808");
    }

    #[test]
    fn breaks_lines_by_nesting_level() {
        let d = compound(vec![
            kw("a"),
            compound(vec![kw("bbbb"), kw("cccc"), kw("dddd")]),
            simple(SimpleDatum::Int(1)),
        ]);
        assert_eq!(
            print_data_with_width(std::slice::from_ref(&d), 80),
            "(a (bbbb cccc dddd) 1)"
        );
        assert_eq!(
            print_data_with_width(std::slice::from_ref(&d), 18),
            "(a\n (bbbb cccc dddd)\n 1)"
        );
        assert_eq!(
            print_data_with_width(&[d], 10),
            "(a\n (bbbb\n  cccc\n  dddd)\n 1)"
        );
    }

    #[test]
    fn counts_trailing_parentheses() {
        // The inner list fits in 10 columns on its own, but not together with
        // the closing parenthesis of the outer list.
        let d = compound(vec![kw("a"), compound(vec![kw("bbb"), kw("ccc")])]);
        assert_eq!(print_data_with_width(&[d], 10), "(a\n (bbb\n  ccc))");
    }
}
