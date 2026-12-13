// SPDX-FileCopyrightText: 2026 Coln contributors
//
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! S-expression data, and the traits for converting FLIR into data. Mirrors
//! `SExp.Datum` in the Haskell package `coln-flir`.

/// A symbol, written `'name`. Symbols name tables, rules and laws.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Symbol(pub String);

impl Symbol {
    pub fn new(s: impl Into<String>) -> Self {
        Symbol(s.into())
    }
}

impl From<&str> for Symbol {
    fn from(s: &str) -> Self {
        Symbol(s.into())
    }
}

/// A datum that is not a list.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum SimpleDatum {
    /// An integer, e.g. `-3`
    Int(i64),
    /// A string, e.g. `"hello"`
    String(String),
    /// A variable, e.g. `%x`
    Var(String),
    /// A symbol, e.g. `'root.V`
    Symbol(Symbol),
    /// A keyword, e.g. `table`
    Keyword(String),
    /// A byte string, written in base64, e.g. `#AA==`
    Hash(Vec<u8>),
}

/// An s-expression datum, annotated with locations of type `L` (`()` for data
/// that were not read from text).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Datum<L = ()> {
    Simple(SimpleDatum, L),
    Compound(Vec<Datum<L>>, L),
}

impl<L> Datum<L> {
    pub fn loc(&self) -> &L {
        match self {
            Datum::Simple(_, l) | Datum::Compound(_, l) => l,
        }
    }

    /// Forget the locations.
    pub fn strip(&self) -> Datum {
        match self {
            Datum::Simple(s, _) => Datum::Simple(s.clone(), ()),
            Datum::Compound(xs, _) => Datum::Compound(xs.iter().map(Datum::strip).collect(), ()),
        }
    }
}

pub fn compound(xs: Vec<Datum>) -> Datum {
    Datum::Compound(xs, ())
}

pub fn simple(s: SimpleDatum) -> Datum {
    Datum::Simple(s, ())
}

pub fn kw(k: &str) -> Datum {
    simple(SimpleDatum::Keyword(k.into()))
}

pub fn var(x: &str) -> Datum {
    simple(SimpleDatum::Var(x.into()))
}

/// Conversion into a datum (Haskell: `Serialize`).
pub trait ToDatum {
    fn to_datum(&self) -> Datum;
}

/// Conversion into a sequence of data, which are spliced into an enclosing
/// list (Haskell: `SerializeMany`).
pub trait ToData {
    fn to_data(&self) -> Vec<Datum>;
}

/// The names of the variables in a context, indexed by [`Id`](crate::flir::Id).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Env {
    pub names: Vec<String>,
}

/// Conversion into a datum, in an environment giving names to variables
/// (Haskell: `SerializeInEnv`).
pub trait ToDatumIn {
    fn to_datum_in(&self, env: &Env) -> Datum;
}

impl ToDatum for Datum {
    fn to_datum(&self) -> Datum {
        self.clone()
    }
}

impl<T: ToDatum> ToDatum for [T] {
    fn to_datum(&self) -> Datum {
        compound(self.iter().map(ToDatum::to_datum).collect())
    }
}

impl<T: ToDatum> ToDatum for Vec<T> {
    fn to_datum(&self) -> Datum {
        self.as_slice().to_datum()
    }
}

impl<A: ToDatum, B: ToDatum> ToDatum for (A, B) {
    fn to_datum(&self) -> Datum {
        compound(vec![self.0.to_datum(), self.1.to_datum()])
    }
}

impl<A: ToDatum, B: ToDatum, C: ToDatum> ToDatum for (A, B, C) {
    fn to_datum(&self) -> Datum {
        compound(vec![
            self.0.to_datum(),
            self.1.to_datum(),
            self.2.to_datum(),
        ])
    }
}

impl ToDatum for SimpleDatum {
    fn to_datum(&self) -> Datum {
        simple(self.clone())
    }
}

impl ToDatum for i64 {
    fn to_datum(&self) -> Datum {
        simple(SimpleDatum::Int(*self))
    }
}

impl ToDatum for Symbol {
    fn to_datum(&self) -> Datum {
        simple(SimpleDatum::Symbol(self.clone()))
    }
}
