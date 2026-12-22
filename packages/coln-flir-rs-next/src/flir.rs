// SPDX-FileCopyrightText: 2026 Coln contributors
//
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! The FLIR syntax tree. Mirrors the modules `Coln.FLIR.*` in the Haskell
//! package `coln-flir`, whose specification (`coln-flir/doc/spec.pdf`)
//! describes the meaning of each construct.

use crate::datum::{
    Datum, Env, SimpleDatum, Symbol, ToData, ToDatum, ToDatumIn, compound, kw, simple, var,
};
use crate::deserialize::{
    self as de, FromData, FromDatum, FromDatumIn, Result, headed, keyword_of, unexpected,
    wrong_length,
};

// Types
//------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PrimType {
    String,
    Int,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ValType {
    Prim(PrimType),
    /// The row ID of a table
    RowId(Symbol),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Binding {
    pub name: String,
    pub ty: ValType,
}

pub type Bindings = Vec<Binding>;

pub fn bindings_to_env(bs: &[Binding]) -> Env {
    Env {
        names: bs.iter().map(|b| b.name.clone()).collect(),
    }
}

impl ToDatum for PrimType {
    fn to_datum(&self) -> Datum {
        match self {
            PrimType::String => kw("string"),
            PrimType::Int => kw("int"),
        }
    }
}

impl FromDatum for PrimType {
    fn from_datum<L: Clone>(d: &Datum<L>) -> Result<Self, L> {
        Ok(match keyword_of(d, &["string", "int"])? {
            "string" => PrimType::String,
            _ => PrimType::Int,
        })
    }
}

impl ToDatum for ValType {
    fn to_datum(&self) -> Datum {
        match self {
            ValType::Prim(p) => p.to_datum(),
            ValType::RowId(s) => s.to_datum(),
        }
    }
}

impl FromDatum for ValType {
    fn from_datum<L: Clone>(d: &Datum<L>) -> Result<Self, L> {
        match d {
            Datum::Simple(SimpleDatum::Symbol(s), _) => Ok(ValType::RowId(s.clone())),
            Datum::Simple(SimpleDatum::Keyword(_), _) => {
                Ok(ValType::Prim(PrimType::from_datum(d)?))
            }
            _ => unexpected("a type (a primitive type keyword or a table symbol)", d),
        }
    }
}

impl ToDatum for Binding {
    fn to_datum(&self) -> Datum {
        compound(vec![var(&self.name), self.ty.to_datum()])
    }
}

impl FromDatum for Binding {
    fn from_datum<L: Clone>(d: &Datum<L>) -> Result<Self, L> {
        let (x, t) = de::tuple2(d)?;
        Ok(Binding {
            name: de::var(x)?,
            ty: ValType::from_datum(t)?,
        })
    }
}

// Terms
//------------------------------------------------------------------------------

/// A variable, as an index into the enclosing context
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Id(pub usize);

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum PrimLiteral {
    String(String),
    Int(i64),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Term {
    Var(Id),
    LitPrim(PrimLiteral),
    /// A row ID literal, consisting of a hash and a count
    LitId(Vec<u8>, i64),
}

impl ToDatumIn for Id {
    fn to_datum_in(&self, env: &Env) -> Datum {
        var(&env.names[self.0])
    }
}

impl FromDatumIn for Id {
    fn from_datum_in<L: Clone>(env: &Env, d: &Datum<L>) -> Result<Self, L> {
        env.lookup(d).map(Id)
    }
}

impl ToDatum for PrimLiteral {
    fn to_datum(&self) -> Datum {
        match self {
            PrimLiteral::String(t) => simple(SimpleDatum::String(t.clone())),
            PrimLiteral::Int(i) => i.to_datum(),
        }
    }
}

impl FromDatum for PrimLiteral {
    fn from_datum<L: Clone>(d: &Datum<L>) -> Result<Self, L> {
        match d {
            Datum::Simple(SimpleDatum::String(t), _) => Ok(PrimLiteral::String(t.clone())),
            Datum::Simple(SimpleDatum::Int(i), _) => Ok(PrimLiteral::Int(*i)),
            _ => unexpected("a string or integer literal", d),
        }
    }
}

impl ToDatumIn for Term {
    fn to_datum_in(&self, env: &Env) -> Datum {
        match self {
            Term::Var(i) => i.to_datum_in(env),
            Term::LitPrim(l) => l.to_datum(),
            Term::LitId(h, c) => compound(vec![simple(SimpleDatum::Hash(h.clone())), c.to_datum()]),
        }
    }
}

impl FromDatumIn for Term {
    fn from_datum_in<L: Clone>(env: &Env, d: &Datum<L>) -> Result<Self, L> {
        match d {
            Datum::Simple(SimpleDatum::Var(_), _) => Ok(Term::Var(Id::from_datum_in(env, d)?)),
            Datum::Simple(SimpleDatum::String(_) | SimpleDatum::Int(_), _) => {
                Ok(Term::LitPrim(PrimLiteral::from_datum(d)?))
            }
            Datum::Compound(..) => {
                let (h, c) = de::tuple2(d)?;
                Ok(Term::LitId(de::hash(h)?, de::int(c)?))
            }
            _ => unexpected("a term (a variable, literal, or row ID literal)", d),
        }
    }
}

// Propositions
//------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Atom {
    pub table: Symbol,
    pub row_id: Option<Term>,
    pub args: Vec<Term>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Equation {
    pub at_type: ValType,
    pub lhs: Term,
    pub rhs: Term,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Prop {
    Atomic(Atom),
    Equality(Equation),
}

/// A conjunction of clauses
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Conjunction {
    pub props: Vec<Prop>,
}

impl ToDatumIn for Atom {
    fn to_datum_in(&self, env: &Env) -> Datum {
        let mut xs = vec![self.table.to_datum()];
        if let Some(t) = &self.row_id {
            xs.push(compound(vec![kw("id"), t.to_datum_in(env)]));
        }
        xs.extend(self.args.iter().map(|t| t.to_datum_in(env)));
        compound(xs)
    }
}

fn is_headed_by<L>(d: &Datum<L>, k: &str) -> bool {
    matches!(d, Datum::Compound(xs, _)
        if matches!(xs.first(), Some(Datum::Simple(SimpleDatum::Keyword(k2), _)) if k2 == k))
}

impl FromDatumIn for Atom {
    fn from_datum_in<L: Clone>(env: &Env, d: &Datum<L>) -> Result<Self, L> {
        let [t, rest @ ..] = de::compound(d)? else {
            return unexpected("an atom (a list starting with a table symbol)", d);
        };
        let table = de::symbol(t)?;
        let (row_id, args) = match rest {
            [r, args @ ..] if is_headed_by(r, "id") => {
                let (_, i) = de::tuple2(r)?;
                (Some(Term::from_datum_in(env, i)?), args)
            }
            args => (None, args),
        };
        Ok(Atom {
            table,
            row_id,
            args: args
                .iter()
                .map(|a| Term::from_datum_in(env, a))
                .collect::<Result<_, L>>()?,
        })
    }
}

impl ToDatumIn for Equation {
    fn to_datum_in(&self, env: &Env) -> Datum {
        compound(vec![
            kw("="),
            self.at_type.to_datum(),
            self.lhs.to_datum_in(env),
            self.rhs.to_datum_in(env),
        ])
    }
}

impl FromDatumIn for Equation {
    fn from_datum_in<L: Clone>(env: &Env, d: &Datum<L>) -> Result<Self, L> {
        match headed(d, &["="])?.1 {
            [t, l, r] => Ok(Equation {
                at_type: ValType::from_datum(t)?,
                lhs: Term::from_datum_in(env, l)?,
                rhs: Term::from_datum_in(env, r)?,
            }),
            args => wrong_length(Some(d), "arguments to `=`", 3, args),
        }
    }
}

impl ToDatumIn for Prop {
    fn to_datum_in(&self, env: &Env) -> Datum {
        match self {
            Prop::Atomic(a) => a.to_datum_in(env),
            Prop::Equality(e) => e.to_datum_in(env),
        }
    }
}

impl FromDatumIn for Prop {
    fn from_datum_in<L: Clone>(env: &Env, d: &Datum<L>) -> Result<Self, L> {
        match d {
            _ if is_headed_by(d, "=") => Ok(Prop::Equality(Equation::from_datum_in(env, d)?)),
            Datum::Compound(xs, _)
                if matches!(xs.first(), Some(Datum::Simple(SimpleDatum::Symbol(_), _))) =>
            {
                Ok(Prop::Atomic(Atom::from_datum_in(env, d)?))
            }
            _ => unexpected("a clause (an atom or an equation)", d),
        }
    }
}

impl ToDatumIn for Conjunction {
    fn to_datum_in(&self, env: &Env) -> Datum {
        let mut xs = vec![kw("and")];
        xs.extend(self.props.iter().map(|c| c.to_datum_in(env)));
        compound(xs)
    }
}

impl FromDatumIn for Conjunction {
    fn from_datum_in<L: Clone>(env: &Env, d: &Datum<L>) -> Result<Self, L> {
        let (_, args) = headed(d, &["and"])?;
        Ok(Conjunction {
            props: args
                .iter()
                .map(|c| Prop::from_datum_in(env, c))
                .collect::<Result<_, L>>()?,
        })
    }
}

// Rules and laws
//------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Rule {
    pub context: Bindings,
    pub antecedent: Conjunction,
    pub consequent: Atom,
}

impl ToData for Rule {
    fn to_data(&self) -> Vec<Datum> {
        let env = bindings_to_env(&self.context);
        vec![
            self.context.to_datum(),
            self.antecedent.to_datum_in(&env),
            self.consequent.to_datum_in(&env),
        ]
    }
}

impl FromData for Rule {
    fn from_data<L: Clone>(ds: &[Datum<L>]) -> Result<Self, L> {
        let [c, a, k] = ds else {
            return wrong_length(None, "elements in a rule declaration", 3, ds);
        };
        let context = Bindings::from_datum(c)?;
        let env = bindings_to_env(&context);
        Ok(Rule {
            antecedent: Conjunction::from_datum_in(&env, a)?,
            consequent: Atom::from_datum_in(&env, k)?,
            context,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LawVariant {
    /// Never allowed to be broken
    Enforced,
    /// May be broken at certain points in the construction of a database
    Monitored,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Law {
    pub variant: LawVariant,
    pub context: Bindings,
    pub antecedent: Conjunction,
    pub consequent: Conjunction,
}

impl ToDatum for LawVariant {
    fn to_datum(&self) -> Datum {
        match self {
            LawVariant::Enforced => kw("enforced"),
            LawVariant::Monitored => kw("monitored"),
        }
    }
}

impl FromDatum for LawVariant {
    fn from_datum<L: Clone>(d: &Datum<L>) -> Result<Self, L> {
        Ok(match keyword_of(d, &["enforced", "monitored"])? {
            "enforced" => LawVariant::Enforced,
            _ => LawVariant::Monitored,
        })
    }
}

impl ToData for Law {
    fn to_data(&self) -> Vec<Datum> {
        let env = bindings_to_env(&self.context);
        vec![
            self.variant.to_datum(),
            self.context.to_datum(),
            self.antecedent.to_datum_in(&env),
            self.consequent.to_datum_in(&env),
        ]
    }
}

impl FromData for Law {
    fn from_data<L: Clone>(ds: &[Datum<L>]) -> Result<Self, L> {
        let [v, c, a, k] = ds else {
            return wrong_length(None, "elements in a law declaration", 4, ds);
        };
        let variant = LawVariant::from_datum(v)?;
        let context = Bindings::from_datum(c)?;
        let env = bindings_to_env(&context);
        Ok(Law {
            variant,
            antecedent: Conjunction::from_datum_in(&env, a)?,
            consequent: Conjunction::from_datum_in(&env, k)?,
            context,
        })
    }
}

// Tables
//------------------------------------------------------------------------------

/// The number of leading columns forming the primary key
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PrimaryKey {
    pub columns: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum TableVariant {
    Ground(Option<PrimaryKey>),
    View,
    Cons,
    Union(Vec<Symbol>),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TableSpec {
    pub variant: TableVariant,
    pub columns: Bindings,
}

impl ToDatum for PrimaryKey {
    fn to_datum(&self) -> Datum {
        compound(vec![kw("primarykey"), self.columns.to_datum()])
    }
}

impl FromDatum for PrimaryKey {
    fn from_datum<L: Clone>(d: &Datum<L>) -> Result<Self, L> {
        match headed(d, &["primarykey"])?.1 {
            [k] => Ok(PrimaryKey {
                columns: de::int(k)?,
            }),
            args => wrong_length(Some(d), "argument to `primarykey`", 1, args),
        }
    }
}

impl ToDatum for TableVariant {
    fn to_datum(&self) -> Datum {
        match self {
            TableVariant::Ground(Some(pk)) => compound(vec![kw("ground"), pk.to_datum()]),
            TableVariant::Ground(None) => compound(vec![kw("ground")]),
            TableVariant::View => kw("view"),
            TableVariant::Cons => kw("cons"),
            TableVariant::Union(summands) => {
                let mut xs = vec![kw("union")];
                xs.extend(summands.iter().map(ToDatum::to_datum));
                compound(xs)
            }
        }
    }
}

impl FromDatum for TableVariant {
    fn from_datum<L: Clone>(d: &Datum<L>) -> Result<Self, L> {
        match d {
            Datum::Simple(..) => Ok(match keyword_of(d, &["view", "cons"])? {
                "view" => TableVariant::View,
                _ => TableVariant::Cons,
            }),
            Datum::Compound(..) => match headed(d, &["ground", "union"])? {
                ("ground", []) => Ok(TableVariant::Ground(None)),
                ("ground", [pk]) => Ok(TableVariant::Ground(Some(PrimaryKey::from_datum(pk)?))),
                ("ground", args) => {
                    wrong_length(Some(d), "or fewer arguments to `ground`", 1, args)
                }
                (_, args) => Ok(TableVariant::Union(
                    args.iter().map(de::symbol).collect::<Result<_, L>>()?,
                )),
            },
        }
    }
}

impl ToData for TableSpec {
    fn to_data(&self) -> Vec<Datum> {
        vec![self.variant.to_datum(), self.columns.to_datum()]
    }
}

impl FromData for TableSpec {
    fn from_data<L: Clone>(ds: &[Datum<L>]) -> Result<Self, L> {
        let [v, cs] = ds else {
            return wrong_length(None, "elements in a table declaration", 2, ds);
        };
        Ok(TableSpec {
            variant: TableVariant::from_datum(v)?,
            columns: Bindings::from_datum(cs)?,
        })
    }
}

// Modules
//------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum DeclarationBody {
    Table(TableSpec),
    Rule(Rule),
    Law(Law),
}

/// A list of named declarations
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct Module {
    pub declarations: Vec<(Symbol, DeclarationBody)>,
}

fn decl_to_datum(name: &Symbol, body: &DeclarationBody) -> Datum {
    let (k, rest) = match body {
        DeclarationBody::Table(t) => ("table", t.to_data()),
        DeclarationBody::Rule(r) => ("rule", r.to_data()),
        DeclarationBody::Law(l) => ("law", l.to_data()),
    };
    let mut xs = vec![kw(k), name.to_datum()];
    xs.extend(rest);
    compound(xs)
}

fn decl_from_datum<L: Clone>(d: &Datum<L>) -> Result<(Symbol, DeclarationBody), L> {
    let (k, args) = headed(d, &["table", "rule", "law"])?;
    let [x, body @ ..] = args else {
        return wrong_length(Some(d), "or more elements in a declaration", 2, args);
    };
    let name = de::symbol(x)?;
    let body = match k {
        "table" => TableSpec::from_data(body).map(DeclarationBody::Table),
        "rule" => Rule::from_data(body).map(DeclarationBody::Rule),
        _ => Law::from_data(body).map(DeclarationBody::Law),
    }
    .map_err(|e| e.or_at(d.loc()))?;
    Ok((name, body))
}

impl ToData for Module {
    fn to_data(&self) -> Vec<Datum> {
        self.declarations
            .iter()
            .map(|(x, body)| decl_to_datum(x, body))
            .collect()
    }
}

impl FromData for Module {
    fn from_data<L: Clone>(ds: &[Datum<L>]) -> Result<Self, L> {
        Ok(Module {
            declarations: ds.iter().map(decl_from_datum).collect::<Result<_, L>>()?,
        })
    }
}

// Queries
//------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Query {
    pub context: Bindings,
    pub predicate: Conjunction,
}

impl ToDatum for Query {
    fn to_datum(&self) -> Datum {
        let e = bindings_to_env(&self.context);
        compound(vec![
            kw("query"),
            self.context.to_datum(),
            self.predicate.to_datum_in(&e),
        ])
    }
}

impl FromDatum for Query {
    fn from_datum<L: Clone>(d: &Datum<L>) -> Result<Self, L> {
        match headed(d, &["query"])?.1 {
            [c, p] => {
                let context = Bindings::from_datum(c)?;
                let e = bindings_to_env(&context);
                let predicate = Conjunction::from_datum_in(&e, p)?;
                Ok(Query { context, predicate })
            }
            args => wrong_length(Some(d), "body of `query`", 2, args),
        }
    }
}
