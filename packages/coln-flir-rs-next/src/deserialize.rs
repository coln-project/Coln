// SPDX-FileCopyrightText: 2026 Coln contributors
//
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Converting data into FLIR. Mirrors `SExp.Deserialize` in the Haskell
//! package `coln-flir`: deserialization is the partial inverse of
//! serialization ([`ToDatum`](crate::datum::ToDatum) and friends).
//!
//! Unlike the Haskell implementation, which reports errors in all independent
//! parts of the input, this stops at the first error.

use crate::datum::{Datum, Env, SimpleDatum, Symbol};
use crate::printer::print_simple;
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DeserErrorKind {
    /// A datum has the wrong shape (e.g. a keyword where a list was expected)
    UnexpectedDatum,
    /// A keyword is not one of the keywords allowed in its position
    UnexpectedKeyword,
    /// A list has the wrong number of elements
    WrongLength,
    /// A variable is not bound in the enclosing context
    UnboundVariable,
    /// A variable refers to more than one binding in the enclosing context
    AmbiguousVariable,
}

/// A deserialization error, at the location of the offending datum (if any).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeserError<L> {
    pub kind: DeserErrorKind,
    pub message: String,
    pub loc: Option<L>,
}

impl<L: fmt::Display> fmt::Display for DeserError<L> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.loc {
            Some(l) => write!(f, "{} at {l}", self.message),
            None => f.write_str(&self.message),
        }
    }
}

impl<L: fmt::Debug + fmt::Display> std::error::Error for DeserError<L> {}

impl<L> DeserError<L> {
    /// Use `loc` as the location if the error does not have one; for errors
    /// about the contents of a list as a whole.
    pub fn or_at(mut self, loc: &L) -> Self
    where
        L: Clone,
    {
        if self.loc.is_none() {
            self.loc = Some(loc.clone());
        }
        self
    }
}

pub type Result<T, L> = std::result::Result<T, DeserError<L>>;

/// Conversion from a datum (Haskell: `Deserialize`).
pub trait FromDatum: Sized {
    fn from_datum<L: Clone>(d: &Datum<L>) -> Result<Self, L>;
}

/// Conversion from a sequence of data spliced into an enclosing list
/// (Haskell: `DeserializeMany`). Errors about the length of the sequence have
/// no location; the caller should add the location of the enclosing list
/// with [`DeserError::or_at`].
pub trait FromData: Sized {
    fn from_data<L: Clone>(ds: &[Datum<L>]) -> Result<Self, L>;
}

/// Conversion from a datum, in an environment giving names to variables
/// (Haskell: `DeserializeInEnv`).
pub trait FromDatumIn: Sized {
    fn from_datum_in<L: Clone>(env: &Env, d: &Datum<L>) -> Result<Self, L>;
}

// Errors
//------------------------------------------------------------------------------

pub fn fail_at<T, L: Clone>(
    d: Option<&Datum<L>>,
    kind: DeserErrorKind,
    message: String,
) -> Result<T, L> {
    Err(DeserError {
        kind,
        message,
        loc: d.map(|d| d.loc().clone()),
    })
}

pub fn describe<L>(d: &Datum<L>) -> String {
    match d {
        Datum::Simple(s, _) => {
            let mut out = String::from("`");
            print_simple(&mut out, s);
            out.push('`');
            out
        }
        Datum::Compound(xs, _) if xs.len() == 1 => "a list of 1 element".into(),
        Datum::Compound(xs, _) => format!("a list of {} elements", xs.len()),
    }
}

pub fn unexpected<T, L: Clone>(what: &str, d: &Datum<L>) -> Result<T, L> {
    fail_at(
        Some(d),
        DeserErrorKind::UnexpectedDatum,
        format!("expected {what}, found {}", describe(d)),
    )
}

/// An error about a list `xs` having the wrong length, located at `at` (or
/// nowhere, for [`FromData`]).
pub fn wrong_length<T, L: Clone>(
    at: Option<&Datum<L>>,
    what: &str,
    n: usize,
    xs: &[Datum<L>],
) -> Result<T, L> {
    fail_at(
        at,
        DeserErrorKind::WrongLength,
        format!("expected {n} {what}, found {}", xs.len()),
    )
}

// Combinators
//------------------------------------------------------------------------------

pub fn compound<L: Clone>(d: &Datum<L>) -> Result<&[Datum<L>], L> {
    match d {
        Datum::Compound(xs, _) => Ok(xs),
        _ => unexpected("a list", d),
    }
}

/// A compound of exactly `n` elements
pub fn compound_n<L: Clone>(n: usize, d: &Datum<L>) -> Result<&[Datum<L>], L> {
    let xs = compound(d)?;
    if xs.len() != n {
        return wrong_length(Some(d), "elements in the list", n, xs);
    }
    Ok(xs)
}

pub fn tuple2<L: Clone>(d: &Datum<L>) -> Result<(&Datum<L>, &Datum<L>), L> {
    let xs = compound_n(2, d)?;
    Ok((&xs[0], &xs[1]))
}

/// Three borrowed data
pub type Triple<'a, L> = (&'a Datum<L>, &'a Datum<L>, &'a Datum<L>);

pub fn tuple3<L: Clone>(d: &Datum<L>) -> Result<Triple<'_, L>, L> {
    let xs = compound_n(3, d)?;
    Ok((&xs[0], &xs[1], &xs[2]))
}

pub fn int<L: Clone>(d: &Datum<L>) -> Result<i64, L> {
    match d {
        Datum::Simple(SimpleDatum::Int(i), _) => Ok(*i),
        _ => unexpected("an integer", d),
    }
}

pub fn string<L: Clone>(d: &Datum<L>) -> Result<String, L> {
    match d {
        Datum::Simple(SimpleDatum::String(t), _) => Ok(t.clone()),
        _ => unexpected("a string", d),
    }
}

pub fn var<L: Clone>(d: &Datum<L>) -> Result<String, L> {
    match d {
        Datum::Simple(SimpleDatum::Var(t), _) => Ok(t.clone()),
        _ => unexpected("a variable", d),
    }
}

pub fn symbol<L: Clone>(d: &Datum<L>) -> Result<Symbol, L> {
    match d {
        Datum::Simple(SimpleDatum::Symbol(s), _) => Ok(s.clone()),
        _ => unexpected("a symbol", d),
    }
}

pub fn keyword<L: Clone>(d: &Datum<L>) -> Result<&str, L> {
    match d {
        Datum::Simple(SimpleDatum::Keyword(k), _) => Ok(k),
        _ => unexpected("a keyword", d),
    }
}

pub fn hash<L: Clone>(d: &Datum<L>) -> Result<Vec<u8>, L> {
    match d {
        Datum::Simple(SimpleDatum::Hash(h), _) => Ok(h.clone()),
        _ => unexpected("a hash", d),
    }
}

fn quoted_keyword(k: &str) -> String {
    let mut out = String::from("`");
    print_simple(&mut out, &SimpleDatum::Keyword(k.into()));
    out.push('`');
    out
}

/// Check that `d` is one of the `allowed` keywords, and return it.
pub fn keyword_of<'a, L: Clone>(d: &'a Datum<L>, allowed: &[&str]) -> Result<&'a str, L> {
    let k = keyword(d)?;
    if allowed.contains(&k) {
        return Ok(k);
    }
    let alternatives = match allowed {
        [k] => quoted_keyword(k),
        _ => format!(
            "one of {}",
            allowed
                .iter()
                .map(|k| quoted_keyword(k))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    };
    fail_at(
        Some(d),
        DeserErrorKind::UnexpectedKeyword,
        format!("expected {alternatives}, found {}", quoted_keyword(k)),
    )
}

/// A compound starting with one of the `allowed` keywords, of the form
/// `(k args...)`. Returns the keyword and the arguments.
pub fn headed<'a, L: Clone>(
    d: &'a Datum<L>,
    allowed: &[&str],
) -> Result<(&'a str, &'a [Datum<L>]), L> {
    match compound(d)? {
        [] => unexpected("a list starting with a keyword", d),
        [k, args @ ..] => Ok((keyword_of(k, allowed)?, args)),
    }
}

impl FromDatum for Datum {
    fn from_datum<L: Clone>(d: &Datum<L>) -> Result<Self, L> {
        Ok(d.strip())
    }
}

impl<T: FromDatum> FromDatum for Vec<T> {
    fn from_datum<L: Clone>(d: &Datum<L>) -> Result<Self, L> {
        compound(d)?.iter().map(T::from_datum).collect()
    }
}

impl<A: FromDatum, B: FromDatum> FromDatum for (A, B) {
    fn from_datum<L: Clone>(d: &Datum<L>) -> Result<Self, L> {
        let (x, y) = tuple2(d)?;
        Ok((A::from_datum(x)?, B::from_datum(y)?))
    }
}

impl<A: FromDatum, B: FromDatum, C: FromDatum> FromDatum for (A, B, C) {
    fn from_datum<L: Clone>(d: &Datum<L>) -> Result<Self, L> {
        let (x, y, z) = tuple3(d)?;
        Ok((A::from_datum(x)?, B::from_datum(y)?, C::from_datum(z)?))
    }
}

impl FromDatum for SimpleDatum {
    fn from_datum<L: Clone>(d: &Datum<L>) -> Result<Self, L> {
        match d {
            Datum::Simple(s, _) => Ok(s.clone()),
            _ => unexpected("a simple datum", d),
        }
    }
}

impl FromDatum for i64 {
    fn from_datum<L: Clone>(d: &Datum<L>) -> Result<Self, L> {
        int(d)
    }
}

impl FromDatum for Symbol {
    fn from_datum<L: Clone>(d: &Datum<L>) -> Result<Self, L> {
        symbol(d)
    }
}

impl Env {
    /// Look up the index of the variable `d`.
    pub fn lookup<L: Clone>(&self, d: &Datum<L>) -> Result<usize, L> {
        let x = var(d)?;
        let mut indices = self
            .names
            .iter()
            .enumerate()
            .filter(|(_, n)| **n == x)
            .map(|(i, _)| i);
        match (indices.next(), indices.next()) {
            (Some(i), None) => Ok(i),
            (None, _) => fail_at(
                Some(d),
                DeserErrorKind::UnboundVariable,
                format!("unbound variable {}", describe(d)),
            ),
            (Some(_), Some(_)) => fail_at(
                Some(d),
                DeserErrorKind::AmbiguousVariable,
                format!(
                    "variable {} is bound more than once in the context",
                    describe(d)
                ),
            ),
        }
    }
}
