// SPDX-FileCopyrightText: 2026 Coln contributors
//
// SPDX-License-Identifier: Apache-2.0 OR MIT

use std::fmt;

use super::diagnostic::Diagnostic;
use super::span::Span;

/// The atoms of the language, i.e., the leaves of an s-expression. They are
/// shared by tokens and s-expressions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Atom {
    Symbol(Symbol),
    Literal(Literal),
}

/// A name. Its namespace is determined by its prefix, so user-supplied names
/// can never clash with builtins. The stored name excludes the prefix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Symbol {
    /// An unprefixed name of a builtin form or operation, e.g., `rule`.
    Builtin(String),
    /// A user-supplied identifier, e.g., `'person`.
    Ident(String),
    /// A variable, e.g., `%x` or `%1`.
    Var(String),
}

impl Symbol {
    pub const IDENT_PREFIX: char = '\'';
    pub const VAR_PREFIX: char = '%';

    /// The name without its namespace prefix.
    pub fn name(&self) -> &str {
        match self {
            Symbol::Builtin(name) | Symbol::Ident(name) | Symbol::Var(name) => name,
        }
    }

    /// A description of the namespace for diagnostics.
    pub fn namespace(&self) -> &'static str {
        match self {
            Symbol::Builtin(_) => "builtin",
            Symbol::Ident(_) => "identifier",
            Symbol::Var(_) => "variable",
        }
    }
}

/// Renders the symbol as written in the source, i.e., with its prefix.
impl fmt::Display for Symbol {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Symbol::Builtin(name) => f.write_str(name),
            Symbol::Ident(name) => write!(f, "{}{name}", Symbol::IDENT_PREFIX),
            Symbol::Var(name) => write!(f, "{}{name}", Symbol::VAR_PREFIX),
        }
    }
}

/// A self-denoting value. A new kind of literal only needs to be added here,
/// in the lexer and in [`Lowerer::lower_literal`](super::Lowerer::lower_literal).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Literal {
    Int(i64),
    Str(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum TokenKind {
    LParen,
    RParen,
    Atom(Atom),
    /// A malformed token. A diagnostic has already been emitted for it.
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Token {
    pub kind: TokenKind,
    pub span: Span,
}

const COMMENT_START: &str = "//";

/// A streaming lexer. It never aborts: malformed input yields
/// [`TokenKind::Error`] tokens and pushes diagnostics into the sink passed to
/// [`next_token`](Self::next_token).
pub(super) struct Lexer<'src> {
    src: &'src str,
    pos: usize,
}

impl<'src> Lexer<'src> {
    pub fn new(src: &'src str) -> Self {
        Self { src, pos: 0 }
    }

    /// The byte length of the input, i.e., the offset of the end of input.
    pub fn end(&self) -> usize {
        self.src.len()
    }

    pub fn next_token(&mut self, diagnostics: &mut Vec<Diagnostic>) -> Option<Token> {
        self.skip_trivia();
        let start = self.pos;
        let c = self.rest().chars().next()?;
        let kind = match c {
            '(' => {
                self.pos += 1;
                TokenKind::LParen
            }
            ')' => {
                self.pos += 1;
                TokenKind::RParen
            }
            '"' => self.lex_string(diagnostics),
            _ => self.lex_atom(diagnostics),
        };
        Some(Token {
            kind,
            span: Span::new(start, self.pos),
        })
    }

    fn rest(&self) -> &'src str {
        &self.src[self.pos..]
    }

    /// Skips whitespace and `//` line comments.
    fn skip_trivia(&mut self) {
        loop {
            let rest = self.rest();
            let trimmed = rest.trim_start();
            self.pos += rest.len() - trimmed.len();
            if !trimmed.starts_with(COMMENT_START) {
                return;
            }
            self.pos += trimmed.find('\n').unwrap_or(trimmed.len());
        }
    }

    /// Lexes a symbol or an integer: a maximal run of characters that are not
    /// whitespace, `(`, `)` or `"`, stopping in front of a `//` comment.
    ///
    /// A run starting with a namespace prefix is always a symbol (`%1` is the
    /// variable named `1`), otherwise one matching `-?[0-9]+` is an integer.
    fn lex_atom(&mut self, diagnostics: &mut Vec<Diagnostic>) -> TokenKind {
        let start = self.pos;
        let rest = self.rest();
        let len = rest
            .char_indices()
            .find(|&(i, c)| {
                c.is_whitespace()
                    || matches!(c, '(' | ')' | '"')
                    || rest[i..].starts_with(COMMENT_START)
            })
            .map_or(rest.len(), |(i, _)| i);
        self.pos += len;
        let text = &rest[..len];
        let span = Span::new(start, self.pos);

        match text.chars().next() {
            Some(prefix @ (Symbol::IDENT_PREFIX | Symbol::VAR_PREFIX)) => {
                lex_prefixed(prefix, &text[prefix.len_utf8()..], span, diagnostics)
            }
            _ if is_int_literal(text) => lex_int(text, span, diagnostics),
            _ => TokenKind::Atom(Atom::Symbol(Symbol::Builtin(text.to_owned()))),
        }
    }

    /// Lexes a double-quoted string with the escapes `\"`, `\\`, `\n`, `\t`.
    fn lex_string(&mut self, diagnostics: &mut Vec<Diagnostic>) -> TokenKind {
        let open = Span::new(self.pos, self.pos + 1);
        self.pos += 1;
        let mut value = String::new();
        let mut malformed = false;
        let mut chars = self.rest().char_indices();
        let base = self.pos;
        while let Some((i, c)) = chars.next() {
            match c {
                '"' => {
                    self.pos = base + i + 1;
                    return if malformed {
                        TokenKind::Error
                    } else {
                        TokenKind::Atom(Atom::Literal(Literal::Str(value)))
                    };
                }
                '\\' => match chars.next() {
                    Some((_, '"')) => value.push('"'),
                    Some((_, '\\')) => value.push('\\'),
                    Some((_, 'n')) => value.push('\n'),
                    Some((_, 't')) => value.push('\t'),
                    Some((j, other)) => {
                        malformed = true;
                        let span = Span::new(base + i, base + j + other.len_utf8());
                        diagnostics.push(
                            Diagnostic::error(format!("unknown escape sequence `\\{other}`"), span)
                                .with_note(r#"supported escapes are `\"`, `\\`, `\n` and `\t`"#),
                        );
                    }
                    // Unterminated; reported below.
                    None => break,
                },
                _ => value.push(c),
            }
        }
        self.pos = self.src.len();
        diagnostics.push(
            Diagnostic::error("unterminated string literal", Span::empty_at(self.pos))
                .with_primary_message("expected `\"`")
                .with_secondary(open, "string starts here"),
        );
        TokenKind::Error
    }
}

/// Lexes the `name` following a namespace `prefix` in the token at `span`.
fn lex_prefixed(
    prefix: char,
    name: &str,
    span: Span,
    diagnostics: &mut Vec<Diagnostic>,
) -> TokenKind {
    match name.chars().next() {
        None => {
            diagnostics.push(Diagnostic::error(
                format!("expected a name after `{prefix}`"),
                span,
            ));
            TokenKind::Error
        }
        Some(second @ (Symbol::IDENT_PREFIX | Symbol::VAR_PREFIX)) => {
            let start = span.start + prefix.len_utf8();
            diagnostics.push(
                Diagnostic::error(
                    "namespace prefixes cannot be stacked",
                    Span::new(start, start + second.len_utf8()),
                )
                .with_secondary(
                    Span::new(span.start, start),
                    "the namespace is already given here",
                ),
            );
            TokenKind::Error
        }
        Some(_) => {
            let name = name.to_owned();
            TokenKind::Atom(Atom::Symbol(match prefix {
                Symbol::IDENT_PREFIX => Symbol::Ident(name),
                Symbol::VAR_PREFIX => Symbol::Var(name),
                _ => unreachable!("not a namespace prefix: {prefix}"),
            }))
        }
    }
}

fn lex_int(text: &str, span: Span, diagnostics: &mut Vec<Diagnostic>) -> TokenKind {
    match text.parse::<i64>() {
        Ok(value) => TokenKind::Atom(Atom::Literal(Literal::Int(value))),
        Err(_) => {
            diagnostics.push(
                Diagnostic::error("integer literal out of range", span).with_note(format!(
                    "integers must lie within [{}, {}]",
                    i64::MIN,
                    i64::MAX
                )),
            );
            TokenKind::Error
        }
    }
}

/// Whether `text` matches `-?[0-9]+`.
fn is_int_literal(text: &str) -> bool {
    let digits = text.strip_prefix('-').unwrap_or(text);
    !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ops::Range;

    fn lex(src: &str) -> (Vec<Token>, Vec<Diagnostic>) {
        let mut lexer = Lexer::new(src);
        let mut diagnostics = Vec::new();
        let tokens = std::iter::from_fn(|| lexer.next_token(&mut diagnostics)).collect();
        (tokens, diagnostics)
    }

    fn kinds(src: &str) -> Vec<TokenKind> {
        let (tokens, diagnostics) = lex(src);
        assert_eq!(diagnostics, vec![], "unexpected diagnostics for {src:?}");
        tokens.into_iter().map(|t| t.kind).collect()
    }

    fn sym(s: &str) -> TokenKind {
        TokenKind::Atom(Atom::Symbol(Symbol::Builtin(s.to_owned())))
    }

    fn ident(s: &str) -> TokenKind {
        TokenKind::Atom(Atom::Symbol(Symbol::Ident(s.to_owned())))
    }

    fn var(s: &str) -> TokenKind {
        TokenKind::Atom(Atom::Symbol(Symbol::Var(s.to_owned())))
    }

    #[test]
    fn namespaces() {
        assert_eq!(
            kinds("'person %x %1 %-1 'a/b foo'bar (%y)"),
            vec![
                ident("person"),
                var("x"),
                var("1"),
                var("-1"),
                ident("a/b"),
                sym("foo'bar"),
                TokenKind::LParen,
                var("y"),
                TokenKind::RParen,
            ]
        );
        // The span includes the prefix.
        let (tokens, _) = lex(" %x");
        assert_eq!(tokens[0].span, Span::new(1, 3));
    }

    #[test]
    fn symbol_display_round_trips() {
        let (tokens, _) = lex("rule 'person %1");
        let shown: Vec<_> = tokens
            .iter()
            .map(|t| match &t.kind {
                TokenKind::Atom(Atom::Symbol(s)) => s.to_string(),
                other => panic!("expected a symbol, got {other:?}"),
            })
            .collect();
        assert_eq!(shown, vec!["rule", "'person", "%1"]);
    }

    #[test]
    fn lone_prefix() {
        let (tokens, diagnostics) = lex("% ' ok");
        assert_eq!(tokens[0].kind, TokenKind::Error);
        assert_eq!(tokens[1].kind, TokenKind::Error);
        assert_eq!(tokens[2].kind, sym("ok"));
        let reported: Vec<_> = diagnostics
            .iter()
            .map(|d| (d.message.as_str(), d.primary.span))
            .collect();
        assert_eq!(
            reported,
            vec![
                ("expected a name after `%`", Span::new(0, 1)),
                ("expected a name after `'`", Span::new(2, 3)),
            ]
        );
    }

    #[test]
    fn stacked_prefixes() {
        let (tokens, diagnostics) = lex("%'x %%y");
        assert_eq!(tokens[0].kind, TokenKind::Error);
        assert_eq!(tokens[0].span, Span::new(0, 3));
        assert_eq!(tokens[1].kind, TokenKind::Error);
        let d = &diagnostics[0];
        assert_eq!(d.message, "namespace prefixes cannot be stacked");
        assert_eq!(d.primary.span, Span::new(1, 2));
        assert_eq!(d.secondary[0].span, Span::new(0, 1));
        assert_eq!(diagnostics[1].primary.span, Span::new(5, 6));
    }

    fn int(i: i64) -> TokenKind {
        TokenKind::Atom(Atom::Literal(Literal::Int(i)))
    }

    fn str(s: &str) -> TokenKind {
        TokenKind::Atom(Atom::Literal(Literal::Str(s.to_owned())))
    }

    #[test]
    fn atoms_and_parens() {
        use TokenKind::*;
        assert_eq!(
            kinds("(foo 42 -7 - +1 \"hi\")"),
            vec![
                LParen,
                sym("foo"),
                int(42),
                int(-7),
                sym("-"),
                sym("+1"),
                str("hi"),
                RParen
            ]
        );
    }

    #[test]
    fn spans() {
        let (tokens, _) = lex("  (ab \"c\")");
        let spans: Vec<_> = tokens.iter().map(|t| Range::from(t.span)).collect();
        assert_eq!(spans, vec![2..3, 3..5, 6..9, 9..10]);
    }

    #[test]
    fn comments() {
        assert_eq!(kinds("// only a comment"), vec![]);
        assert_eq!(kinds("a // c1\n// c2\nb"), vec![sym("a"), sym("b")]);
        assert_eq!(kinds("foo// note"), vec![sym("foo")]);
        assert_eq!(kinds("/ a/b"), vec![sym("/"), sym("a/b")]);
    }

    #[test]
    fn string_escapes() {
        assert_eq!(kinds(r#""a\"b\\c\nd\te""#), vec![str("a\"b\\c\nd\te")]);
        // A comment marker inside a string is not a comment.
        assert_eq!(kinds(r#""// x""#), vec![str("// x")]);
    }

    #[test]
    fn unknown_escape() {
        let (tokens, diagnostics) = lex(r#""a\qb" c"#);
        assert_eq!(tokens[0].kind, TokenKind::Error);
        assert_eq!(tokens[0].span, Span::new(0, 6));
        assert_eq!(tokens[1].kind, sym("c"));
        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0].primary.span, Span::new(2, 4));
    }

    #[test]
    fn unterminated_string() {
        let (tokens, diagnostics) = lex("x \"abc");
        assert_eq!(tokens[1].kind, TokenKind::Error);
        assert_eq!(diagnostics.len(), 1);
        let d = &diagnostics[0];
        assert_eq!(d.message, "unterminated string literal");
        assert_eq!(d.primary.span, Span::empty_at(6));
        assert_eq!(d.secondary[0].span, Span::new(2, 3));
    }

    #[test]
    fn int_overflow() {
        let (tokens, diagnostics) = lex("99999999999999999999 ok");
        assert_eq!(tokens[0].kind, TokenKind::Error);
        assert_eq!(tokens[1].kind, sym("ok"));
        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0].primary.span, Span::new(0, 20));
    }
}
