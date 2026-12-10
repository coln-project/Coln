// SPDX-FileCopyrightText: 2026 Coln contributors
//
// SPDX-License-Identifier: Apache-2.0 OR MIT

use serde::de::Error as DeError;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use specta::Type;
use std::{
    collections::HashSet,
    fmt::{self, Display},
};

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, Type)]
#[serde(transparent)]
pub struct Path(pub String);

impl Path {
    pub fn from<S: Into<String>>(value: S) -> Self {
        Path(value.into())
    }

    pub fn append<S: AsRef<str>>(&self, segment: S) -> Self {
        Path(format!("{}.{}", self.0, segment.as_ref()))
    }
}

impl From<Path> for String {
    fn from(value: Path) -> Self {
        value.0
    }
}

impl From<&str> for Path {
    fn from(value: &str) -> Self {
        Path(value.into())
    }
}

impl AsRef<str> for Path {
    fn as_ref(&self) -> &str {
        self.0.as_ref()
    }
}

impl fmt::Display for Path {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

#[cfg(feature = "test-utils")]
impl PartialEq<str> for Path {
    fn eq(&self, other: &str) -> bool {
        self.0.as_str() == other
    }
}

/// A column name is given by a [`Path`].
pub type ColName = Path;

/// An index into the [`vars`](Rule::vars) array of a [`Rule`].
///
/// Note: An `FId` in `coln-compiler`.
pub type VarIdx = u64;

/// An index into a relation's physical [`columns`](Schema::columns).
pub type ColumnIdx = u64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuiltinTy {
    BuiltinInt,
    BuiltinStr,
    // TODO add floating point number primitives
    // arbitrary precision integers (store as two cols)
    // arbitrary precision rationals (fractions)
    // IEEE 754 floats 16, 32, 64 bits
    // bfloat
}

impl Serialize for BuiltinTy {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match self {
            BuiltinTy::BuiltinInt => serializer.serialize_str("builtinInt"),
            BuiltinTy::BuiltinStr => serializer.serialize_str("builtinString"),
        }
    }
}

impl<'de> Deserialize<'de> for BuiltinTy {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let s = String::deserialize(deserializer)?;
        match s.as_str() {
            "builtinInt" => Ok(BuiltinTy::BuiltinInt),
            "builtinString" => Ok(BuiltinTy::BuiltinStr),
            _ => Err(DeError::unknown_variant(
                &s,
                &["builtinInt", "builtinString"],
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "tag", rename_all = "camelCase")]
pub enum ColType {
    /// A foreign key into another table by referencing its _row id_ through
    /// the provided path.
    RowId { path: Path },
    /// A data column with the scalar type [`BuiltinTy`].
    #[serde(rename = "builtin")]
    BuiltinTy {
        #[serde(rename = "type")]
        builtin_ty: BuiltinTy,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Materialization {
    Recomputed,
    Memoized,
    Materialized,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum IndexMethod {
    BTree,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "tag", rename_all = "camelCase")]
pub enum EntityVariant {
    /// A base table of the extensional database (EDB).
    Table,
    /// A derived view of the intensional database (IDB).
    View { materialization: Materialization },
    /// Tell `coln-store` to create an index and possibly hint to `coln-query`.
    Index {
        method: IndexMethod,
        columns: Vec<ColName>,
    },
}

impl Display for EntityVariant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            EntityVariant::Table => "table",
            EntityVariant::View { .. } => "view",
            EntityVariant::Index { .. } => "index",
        };
        f.write_str(name)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ColumnEntry {
    pub path: ColName,
    #[serde(rename = "type")]
    pub col_type: ColType,
}

/// Describes a schema of a relation.
///
/// Note: An `Entity` in `coln-compiler`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Schema {
    pub entity_variant: EntityVariant,
    /// The columns of the table in their physical order.
    pub columns: Vec<ColumnEntry>,
    /// A `None` indicates that there is no primary key. `Some(vec![])` means
    /// that there is at most one row in the table. `Some(vec![0, 3])`
    /// encodes a compound primary key consisting of the columns at those
    /// physical indexes.
    ///
    /// At the moment there is only support for a single (compound) primary key.
    pub primary_key: Option<Vec<ColumnIdx>>,
}

/// A literal expression.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "tag", rename_all = "lowercase")]
pub enum Lit {
    #[serde(rename = "int")]
    Int { value: i32 },
    #[serde(rename = "string")]
    String { value: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "tag", rename_all = "lowercase")]
pub enum El {
    Lit { lit: Lit },
    Var { index: VarIdx },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ValueEntry {
    pub column: ColumnIdx,
    pub term: El,
}

/// An [`Atom`] references an entity (a relation or a table) to bring some of
/// its fields into the scope of a [`Rule`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Atom {
    /// The "name" of the entity being referenced by this [`Atom`].
    pub entity: Path,
    /// To bring the `row_id` of the [`Entity`](Self::entity) into scope.
    ///
    /// Note: A [`Some(El::Lit)`](El::Lit) does not make sense in this context,
    /// as we do not support a row id literal at the moment, I suppose.
    pub row_id: Option<El>,
    /// To bring some columns of the [`Entity`](Self::entity) into scope.
    pub values: Vec<ValueEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "tag", rename_all = "lowercase")]
pub enum Prop {
    Atom {
        atom: Atom,
    },
    Eq {
        #[serde(flatten)]
        equality: Equality,
    },
}

/// An equality condition between the left and the right term, that is,
/// we assert `left == right`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Equality {
    pub left: El,
    pub right: El,
}

/// Chased rules are not reported as a rule but defined separately as a
/// [`DefinitionEntry`] under the top-level
/// [`definitions`](FlatRealm::definitions).
#[derive(Debug, Copy, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RuleVariant {
    /// Violations of _enforced_ rules cause a transaction to abort.
    Enforced,
    /// Violations of _monitored_ rules are just reported back to the user but
    /// still allow a transaction to commit.
    Monitored,
}

/// A `Rule` is an implication and must be true in all valid states of
/// `coln-store` and `coln-query`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Rule {
    pub rule_variant: RuleVariant,
    /// The variables the rule binds.
    pub vars: Vec<(ColName, ColType)>,
    /// The left-hand side of the implication.
    pub antecedents: Vec<Prop>,
    /// The right-hand side of the implication.
    pub consequents: Vec<Prop>,
}

impl Rule {
    /// The variables a violation of this rule lists, in the order of
    /// [`vars`](Self::vars), each with its index into the latter.
    ///
    /// These are the variables an atom of the [antecedents](Self::antecedents)
    /// binds. A variable only the consequents bind is existential, and one only
    /// an [equality](Prop::Eq) uses is not bound at all, so neither has a value
    /// a violation could carry.
    ///
    /// This relies on the FLIR having no negated atoms, as a negated atom
    /// would not bind its variables either. coln-query lowers a law along the
    /// same lines and checks that both agree.
    pub fn violation_vars(&self) -> impl Iterator<Item = (VarIdx, &(ColName, ColType))> {
        let bound: HashSet<VarIdx> = self
            .antecedents
            .iter()
            .filter_map(|prop| match prop {
                Prop::Atom { atom } => Some(atom),
                Prop::Eq { .. } => None,
            })
            .flat_map(|atom| {
                let values = atom.values.iter().map(|value| &value.term);
                atom.row_id.iter().chain(values)
            })
            .filter_map(|el| match el {
                El::Var { index } => Some(*index),
                El::Lit { .. } => None,
            })
            .collect();
        (0..)
            .zip(&self.vars)
            .filter(move |(idx, _)| bound.contains(idx))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Definition {
    pub vars: Vec<(ColName, ColType)>,
    pub antecedents: Vec<Prop>,
    pub definand: Path,
    pub arguments: Vec<El>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TableEntry {
    /// The "name" of the table.
    pub path: Path,
    #[serde(rename = "value")]
    pub table: Schema,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuleEntry {
    /// The "name" of the rule.
    pub path: Path,
    #[serde(rename = "value")]
    pub rule: Rule,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DefinitionEntry {
    pub path: Path,
    #[serde(rename = "value")]
    pub definition: Definition,
}

/// The top-level type of a flattened realm and the starting point of the FLIR.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FlatRealm {
    /// The tables of the flattened realm.
    #[serde(rename = "entities")]
    pub tables: Vec<TableEntry>,
    /// How derived views are computed. These contain the chased laws.
    pub definitions: Vec<DefinitionEntry>,
    /// The rules (laws) of the flattened realm.
    pub rules: Vec<RuleEntry>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn int() -> ColType {
        ColType::BuiltinTy {
            builtin_ty: BuiltinTy::BuiltinInt,
        }
    }

    fn var(index: VarIdx) -> El {
        El::Var { index }
    }

    fn atom(entity: &str, row_id: Option<El>, values: Vec<El>) -> Prop {
        Prop::Atom {
            atom: Atom {
                entity: Path::from(entity),
                row_id,
                values: (0..)
                    .zip(values)
                    .map(|(column, term)| ValueEntry { column, term })
                    .collect(),
            },
        }
    }

    fn eq(left: El, right: El) -> Prop {
        Prop::Eq {
            equality: Equality { left, right },
        }
    }

    /// A rule over the variables `names`, all of them ints.
    fn rule(names: &[&str], antecedents: Vec<Prop>, consequents: Vec<Prop>) -> Rule {
        Rule {
            rule_variant: RuleVariant::Monitored,
            vars: names
                .iter()
                .map(|name| (Path::from(*name), int()))
                .collect(),
            antecedents,
            consequents,
        }
    }

    fn violation_var_names(rule: &Rule) -> Vec<&str> {
        rule.violation_vars()
            .map(|(_, (name, _))| name.as_ref())
            .collect()
    }

    #[test]
    fn a_violation_lists_the_variables_the_antecedent_binds_in_declaration_order() {
        // `t(y, x)` binds both, but the violation keeps the order of `vars`.
        let rule = rule(
            &["x", "y"],
            vec![atom("t", None, vec![var(1), var(0)])],
            vec![atom("u", None, vec![var(0)])],
        );
        assert_eq!(violation_var_names(&rule), ["x", "y"]);
        assert_eq!(
            rule.violation_vars()
                .map(|(idx, _)| idx)
                .collect::<Vec<_>>(),
            [0, 1]
        );
    }

    #[test]
    fn a_variable_only_the_consequent_binds_is_existential() {
        let rule = rule(
            &["x", "y"],
            vec![atom("t", None, vec![var(0)])],
            vec![atom("u", None, vec![var(0), var(1)])],
        );
        assert_eq!(violation_var_names(&rule), ["x"]);
    }

    #[test]
    fn an_equality_binds_no_variable() {
        let rule = rule(
            &["x", "y"],
            vec![atom("t", None, vec![var(0)]), eq(var(0), var(1))],
            vec![atom("u", None, vec![var(0)])],
        );
        assert_eq!(violation_var_names(&rule), ["x"]);
    }

    #[test]
    fn a_row_id_binds_its_variable() {
        let rule = rule(
            &["r", "x"],
            vec![atom(
                "t",
                Some(var(0)),
                vec![El::Lit {
                    lit: Lit::Int { value: 1 },
                }],
            )],
            vec![atom("u", None, vec![var(0)])],
        );
        assert_eq!(violation_var_names(&rule), ["r"]);
    }

    #[test]
    fn an_empty_antecedent_binds_nothing() {
        let rule = rule(&["x"], vec![], vec![atom("u", None, vec![var(0)])]);
        assert!(violation_var_names(&rule).is_empty());
    }
}
