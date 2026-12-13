// SPDX-FileCopyrightText: 2026 Coln contributors
//
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Reading s-expressions. Mirrors `SExp.Reader` in the Haskell package
//! `coln-flir`: it is a partial inverse (up to whitespace) of the
//! [printer](crate::printer), and reports the same errors as the Haskell
//! reader, at the same locations.

use crate::datum::{Datum, SimpleDatum, Symbol};
use crate::printer::{needs_escape, valid_word_inner, valid_word_start};
use std::fmt;

/// A range of byte offsets into the input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Span {
    pub start: usize,
    pub end: usize,
}

impl fmt::Display for Span {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.start, self.end)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SExpErrorKind {
    /// A `(` with no matching `)`
    UnclosedParen,
    /// A `)` with no matching `(`
    UnmatchedCloseParen,
    /// A string or backtick-quoted word with no closing delimiter
    UnclosedQuote,
    /// A backslash escape that the printer does not produce
    InvalidEscape,
    /// An integer literal that does not fit in an `i64`
    IntOutOfRange,
    /// A hash whose contents are not valid padded base64
    InvalidHash,
    /// A character that cannot begin (or continue) a datum here
    UnexpectedCharacter,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
#[error("{} at {span}", self.message())]
pub struct SExpError {
    pub kind: SExpErrorKind,
    pub span: Span,
}

impl SExpError {
    pub fn message(&self) -> &'static str {
        match self.kind {
            SExpErrorKind::UnclosedParen => "unclosed parenthesis",
            SExpErrorKind::UnmatchedCloseParen => "unmatched closing parenthesis",
            SExpErrorKind::UnclosedQuote => "unclosed quotation",
            SExpErrorKind::InvalidEscape => "invalid escape sequence",
            SExpErrorKind::IntOutOfRange => "integer literal out of range",
            SExpErrorKind::InvalidHash => "invalid base64 in hash",
            SExpErrorKind::UnexpectedCharacter if self.span.start == self.span.end => {
                "unexpected end of input"
            }
            SExpErrorKind::UnexpectedCharacter => "unexpected character",
        }
    }
}

type Result<T> = std::result::Result<T, SExpError>;

fn is_whitespace(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r')
}

fn is_base64(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=')
}

struct Reader<'a> {
    src: &'a str,
    pos: usize,
}

impl Reader<'_> {
    fn peek(&self) -> Option<char> {
        self.src[self.pos..].chars().next()
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.pos += c.len_utf8();
        Some(c)
    }

    fn eat(&mut self, c: char) -> bool {
        if self.peek() == Some(c) {
            self.pos += c.len_utf8();
            true
        } else {
            false
        }
    }

    fn eat_while(&mut self, p: impl Fn(char) -> bool) {
        while self.peek().is_some_and(&p) {
            self.bump();
        }
    }

    /// The span of the next character, or an empty span at end of input
    fn next_char_span(&self) -> Span {
        let len = self.peek().map_or(0, char::len_utf8);
        Span {
            start: self.pos,
            end: self.pos + len,
        }
    }

    fn fail_next<T>(&self, kind: SExpErrorKind) -> Result<T> {
        Err(SExpError {
            kind,
            span: self.next_char_span(),
        })
    }

    fn whitespace(&mut self) {
        self.eat_while(is_whitespace);
    }

    /// Bare atoms must be followed by whitespace, a parenthesis, or end of
    /// input.
    fn delimited(&self) -> Result<()> {
        match self.peek() {
            None => Ok(()),
            Some(c) if is_whitespace(c) || c == '(' || c == ')' => Ok(()),
            Some(_) => self.fail_next(SExpErrorKind::UnexpectedCharacter),
        }
    }

    /// Text delimited by `delim`, using the escapes produced by the printer.
    fn quoted(&mut self, delim: char) -> Result<String> {
        let open = self.next_char_span();
        let opened = self.eat(delim);
        debug_assert!(opened);
        let mut out = String::new();
        loop {
            let start = self.pos;
            self.eat_while(|c| !needs_escape(delim, c));
            out.push_str(&self.src[start..self.pos]);
            match self.peek() {
                Some(c) if c == delim => {
                    self.bump();
                    return Ok(out);
                }
                Some('\\') => out.push(self.escaped(delim)?),
                None => {
                    return Err(SExpError {
                        kind: SExpErrorKind::UnclosedQuote,
                        span: open,
                    });
                }
                Some(_) => return self.fail_next(SExpErrorKind::UnexpectedCharacter),
            }
        }
    }

    fn escaped(&mut self, delim: char) -> Result<char> {
        let start = self.pos;
        self.bump(); // the backslash
        let invalid = |r: &Self| {
            Err(SExpError {
                kind: SExpErrorKind::InvalidEscape,
                span: Span { start, end: r.pos },
            })
        };
        let Some(c) = self.bump() else {
            return invalid(self);
        };
        match c {
            c if c == delim => Ok(delim),
            '\\' => Ok('\\'),
            'n' => Ok('\n'),
            'r' => Ok('\r'),
            't' => Ok('\t'),
            'b' => Ok('\u{8}'),
            'f' => Ok('\u{c}'),
            'u' => {
                let mut n = 0;
                for _ in 0..4 {
                    match self.peek().and_then(|c| c.to_digit(16)) {
                        Some(d) => {
                            self.bump();
                            n = 16 * n + d;
                        }
                        None => return invalid(self),
                    }
                }
                // surrogate code points are not characters
                match char::from_u32(n) {
                    Some(c) => Ok(c),
                    None => invalid(self),
                }
            }
            _ => invalid(self),
        }
    }

    fn word(&mut self) -> Result<String> {
        match self.peek() {
            Some('`') => self.quoted('`'),
            Some(c) if valid_word_start(c) => {
                let start = self.pos;
                self.bump();
                self.eat_while(valid_word_inner);
                Ok(self.src[start..self.pos].to_string())
            }
            _ => self.fail_next(SExpErrorKind::UnexpectedCharacter),
        }
    }

    fn int(&mut self) -> Result<i64> {
        let start = self.pos;
        let negative = self.eat('-');
        if !self.peek().is_some_and(|c| c.is_ascii_digit()) {
            return self.fail_next(SExpErrorKind::UnexpectedCharacter);
        }
        let digits_start = self.pos;
        self.eat_while(|c| c.is_ascii_digit());
        let digits = &self.src[digits_start..self.pos];
        // Parse with the sign, so that `i64::MIN` is in range.
        let mut n: Option<i64> = Some(0);
        for d in digits.bytes() {
            let d = i64::from(d - b'0');
            n = n.and_then(|n| n.checked_mul(10)).and_then(|n| {
                if negative {
                    n.checked_sub(d)
                } else {
                    n.checked_add(d)
                }
            });
        }
        n.ok_or(SExpError {
            kind: SExpErrorKind::IntOutOfRange,
            span: Span {
                start,
                end: self.pos,
            },
        })
    }

    fn hash(&mut self) -> Result<Vec<u8>> {
        self.bump(); // '#'
        let start = self.pos;
        self.eat_while(is_base64);
        crate::base64::decode(&self.src.as_bytes()[start..self.pos]).ok_or(SExpError {
            kind: SExpErrorKind::InvalidHash,
            span: Span {
                start,
                end: self.pos,
            },
        })
    }

    /// A simple datum, which must be followed by a delimiter
    fn simple(&mut self) -> Result<SimpleDatum> {
        let d = match self.peek() {
            Some('"') => SimpleDatum::String(self.quoted('"')?),
            Some('%') => {
                self.bump();
                SimpleDatum::Var(self.word()?)
            }
            Some('\'') => {
                self.bump();
                SimpleDatum::Symbol(Symbol(self.word()?))
            }
            Some('#') => SimpleDatum::Hash(self.hash()?),
            Some(c) if c == '-' || c.is_ascii_digit() => SimpleDatum::Int(self.int()?),
            Some(c) if c == '`' || valid_word_start(c) => SimpleDatum::Keyword(self.word()?),
            _ => return self.fail_next(SExpErrorKind::UnexpectedCharacter),
        };
        self.delimited()?;
        Ok(d)
    }

    /// A single datum. Does not skip leading whitespace.
    fn datum(&mut self) -> Result<Datum<Span>> {
        let start = self.pos;
        match self.peek() {
            Some('(') => {
                let xs = self.compound()?;
                Ok(Datum::Compound(
                    xs,
                    Span {
                        start,
                        end: self.pos,
                    },
                ))
            }
            Some(')') => self.fail_next(SExpErrorKind::UnmatchedCloseParen),
            _ => {
                let s = self.simple()?;
                Ok(Datum::Simple(
                    s,
                    Span {
                        start,
                        end: self.pos,
                    },
                ))
            }
        }
    }

    fn compound(&mut self) -> Result<Vec<Datum<Span>>> {
        let open = self.next_char_span();
        self.bump(); // '('
        let mut xs = Vec::new();
        loop {
            self.whitespace();
            match self.peek() {
                Some(')') => {
                    self.bump();
                    return Ok(xs);
                }
                None => {
                    return Err(SExpError {
                        kind: SExpErrorKind::UnclosedParen,
                        span: open,
                    });
                }
                Some(_) => xs.push(self.datum()?),
            }
        }
    }

    fn data(&mut self) -> Result<Vec<Datum<Span>>> {
        let mut xs = Vec::new();
        loop {
            self.whitespace();
            if self.peek().is_none() {
                return Ok(xs);
            }
            xs.push(self.datum()?);
        }
    }
}

/// Read a sequence of data separated by whitespace, up to the end of input.
pub fn read_data(src: &str) -> Result<Vec<Datum<Span>>> {
    Reader { src, pos: 0 }.data()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::datum::{compound, kw};

    fn read(src: &str) -> Result<Vec<Datum>> {
        read_data(src).map(|ds| ds.iter().map(Datum::strip).collect())
    }

    fn simples(src: &str) -> Vec<SimpleDatum> {
        read(src)
            .unwrap()
            .into_iter()
            .map(|d| match d {
                Datum::Simple(s, ()) => s,
                d => panic!("not simple: {d:?}"),
            })
            .collect()
    }

    #[test]
    fn extreme_integers() {
        assert_eq!(
            simples("-9223372036854775808 9223372036854775807 -0"),
            vec![
                SimpleDatum::Int(i64::MIN),
                SimpleDatum::Int(i64::MAX),
                SimpleDatum::Int(0)
            ]
        );
    }

    #[test]
    fn words_and_escapes() {
        assert_eq!(
            simples(r#"abc %a.b-c/1 'x `` `a\`b` "\"\u0001\n" #AAE= #"#),
            vec![
                SimpleDatum::Keyword("abc".into()),
                SimpleDatum::Var("a.b-c/1".into()),
                SimpleDatum::Symbol("x".into()),
                SimpleDatum::Keyword("".into()),
                SimpleDatum::Keyword("a`b".into()),
                SimpleDatum::String("\"\u{1}\n".into()),
                SimpleDatum::Hash(vec![0, 1]),
                SimpleDatum::Hash(vec![]),
            ]
        );
    }

    #[test]
    fn whitespace_around_parentheses() {
        assert_eq!(
            read(" ( a\r\n( ) ) ").unwrap(),
            vec![compound(vec![kw("a"), compound(vec![])])]
        );
    }

    #[test]
    fn spans() {
        let ds = read_data("(a \"b\")").unwrap();
        assert_eq!(*ds[0].loc(), Span { start: 0, end: 7 });
        let Datum::Compound(xs, _) = &ds[0] else {
            panic!()
        };
        assert_eq!(*xs[1].loc(), Span { start: 3, end: 6 });
    }

    /// The same cases as the Haskell reader tests.
    #[test]
    fn errors() {
        use SExpErrorKind::*;
        let cases = [
            ("(a (b)", UnclosedParen, (0, 1)),
            ("a)", UnmatchedCloseParen, (1, 2)),
            ("\"abc", UnclosedQuote, (0, 1)),
            ("%`ab", UnclosedQuote, (1, 2)),
            ("\"a\\qb\"", InvalidEscape, (2, 4)),
            ("\"\\ud800\"", InvalidEscape, (1, 7)),
            ("\"\\u12\"", InvalidEscape, (1, 5)),
            ("\"a\nb\"", UnexpectedCharacter, (2, 3)),
            ("99999999999999999999", IntOutOfRange, (0, 20)),
            ("-99999999999999999999", IntOutOfRange, (0, 21)),
            ("#a", InvalidHash, (1, 2)),
            ("1abc", UnexpectedCharacter, (1, 2)),
            ("abc\"x\"", UnexpectedCharacter, (3, 4)),
            ("(%)", UnexpectedCharacter, (2, 3)),
            ("'", UnexpectedCharacter, (1, 1)),
            ("-", UnexpectedCharacter, (1, 1)),
            ("a [", UnexpectedCharacter, (2, 3)),
        ];
        for (src, kind, (start, end)) in cases {
            assert_eq!(
                read(src),
                Err(SExpError {
                    kind,
                    span: Span { start, end }
                }),
                "{src:?}"
            );
        }
    }
}
