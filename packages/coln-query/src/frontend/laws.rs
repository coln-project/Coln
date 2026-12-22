// SPDX-FileCopyrightText: 2026 Coln contributors
//
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Laws, a Datalog extension for implications a program expects to hold and
//! reports the violations of. See [`Law`].

use super::{
    Atom, Bind, Conjunction, IdOf, Identifiable, Language, Predicate, Prop, Rule, TypedVar,
};
use std::collections::HashSet;

/// A law `antecedent => consequent`. Similar to a [`Rule`]'s body, the
/// antecedent and the consequent are each a [`Conjunction`] of [atoms](Atom)
/// and [conditions](super::Cond), also united under their umbrella term
/// [proposition](Prop).
///
/// The expectation of a law is that the implication holds. Where it does
/// _not_, its violations are reported: the assignments of the antecedent's
/// variables for which the consequent does not hold, that is,
/// `!(antecedent => consequent)`. [`lower`](Self::lower) derives them by
/// ordinary [rules](Rule). Due to the negation, this extension requires
/// Datalog with negation, and coln-query happens to implement stratified
/// negation.
///
/// The consequent is negated as a whole, `!(c₁, ..., cₙ)`, which no single rule
/// body can express due to DeMorgan's laws and (a lack of) parenthesis
/// (support) in rule bodies. Hence, the consequent becomes a helper predicate
/// of its own, named by [`Language::derive_pred_id`] with the tag `consequent`,
/// and the law's rule negates that one atom. For a law `m`, in FLIR's naming:
///
/// ```text
/// m#consequent(x) :- t(_, _, x), x == 1.
/// m(x)            :- t(_, _, x), !m#consequent(x).
/// ```
///
/// The helper's body is the antecedent joined with the consequent, and its
/// columns are the law's violation variables, which are what the negated atom
/// matches on. A variable only the consequent grounds is projected away in
/// the helper's head, which makes it existential.
///
/// The antecedent in the helper's body does not change the result, as the
/// law's rule only checks the helper for assignments of the antecedent anyway.
/// It is there to limit the helper to those assignments. Without it, a
/// consequent such as `r(a), r(b), r(c)` derives the cross product of `r`
/// with itself, no matter how few assignments the antecedent has. The price is
/// computing the antecedent twice.
///
/// The exception is a consequent sharing no variable with the antecedent. Its
/// helper is the consequent alone, with no column and at most one row, as
/// joining the antecedent would only turn it into a cross product with it.
///
/// A consequent sharing variables with the antecedent in some propositions
/// but not in others, such as `u(x), v(y)` for the antecedent `t(x)`, still
/// yields a cross product in the helper. Evaluating `v(y)` on its own is a
/// general optimization of rule bodies rather than a matter of laws and, hence,
/// not done in here (and not yet at all!).
///
/// No helper is needed, and the consequent is _inlined_ negated into the law's
/// rule instead, if:
///
/// 1. It is a single proposition, which can be negated on its own: negating
///    several of them takes parentheses no Datalog rule body has.
/// 2. The antecedent grounds every variable the consequent uses. A variable only
///    the consequent uses is existential, which a single negated atom or
///    condition cannot express: `!u(x, y)` leaves `y` ungrounded, and a negated
///    `!u(x, y)` turns into `u(x, y)`, which asks for _some_ `y` rather than
///    _every_ `y`. An empty antecedent grounds nothing and hence only admits a
///    proposition using no variable.
///
/// For the example above, the inlined version is:
///
/// ```text
/// m(x) :- t(_, _, x), x != 1.
/// ```
#[derive(Debug, Clone)]
pub struct Law<L: Language> {
    /// The law's predicate, which its violations are reported under.
    name: L::PredId,
    /// The rule deriving the law's violations.
    rule_id: L::RuleId,
    /// The variables a violation lists, in this order. See
    /// [`new`](Self::new) for which ones these are.
    violation_vars: Vec<L::Var>,
    /// Can be empty, as it then demands the consequent to be true at all times.
    antecedent: Conjunction<L>,
    /// Has to be non-empty. An empty consequent holds trivially, so a law
    /// with one has no violations to derive.
    consequent: Conjunction<L>,
    /// What the frontend attaches to both rules the law lowers to.
    meta: L::RuleMeta,
}

impl<L: Language> Law<L> {
    /// Create a new [`Law`]. Regarding the fields meaning refer to the
    /// respective field doc.
    ///
    /// `vars` are all variables of the law, in the order a violation should
    /// list them. Of those, a violation lists only the ones the antecedent
    /// grounds, as a variable only the consequent grounds is existential and
    /// has no value a violation could carry.
    pub fn new(
        name: L::PredId,
        rule_id: L::RuleId,
        vars: impl IntoIterator<Item = L::Var>,
        antecedent: Conjunction<L>,
        consequent: Conjunction<L>,
        meta: L::RuleMeta,
    ) -> Self {
        let grounded: HashSet<&IdOf<L::Var>> =
            antecedent.grounded_vars().map(Identifiable::id).collect();
        let violation_vars = vars
            .into_iter()
            .filter(|var| grounded.contains(var.id()))
            .collect();
        Self {
            name,
            rule_id,
            violation_vars,
            antecedent,
            consequent,
            meta,
        }
    }
    /// The variables a violation lists, in this order, and hence the columns
    /// of the law's predicate [`lower`](Self::lower) returns.
    pub fn violation_vars(&self) -> &[L::Var] {
        &self.violation_vars
    }
    /// The law's predicate, deriving its violations, and, unless the
    /// consequent is inlined, the helper predicate deriving its consequent, in
    /// this order. *Each is defined by a single rule*.
    pub fn lower(self) -> (Predicate<L>, Option<Predicate<L>>) {
        let Law {
            name,
            rule_id,
            violation_vars,
            mut antecedent,
            consequent,
            meta,
        } = self;
        debug_assert!(
            !consequent.is_empty(),
            "law '{name}' has an empty consequent, which holds trivially"
        );

        let grounded: HashSet<&IdOf<L::Var>> =
            antecedent.grounded_vars().map(Identifiable::id).collect();
        let shares_vars = consequent.vars().any(|var| grounded.contains(var.id()));
        let consequent = match <[_; 1]>::try_from(consequent.0) {
            Ok([lone]) if lone.as_ref().vars().all(|var| grounded.contains(var.id())) => {
                antecedent.push(!lone);
                None
            }
            Ok(lone) => Some(lone.into_iter().collect()),
            Err(props) => Some(Conjunction(props)),
        };

        let helper = consequent.map(|consequent| {
            // Joined with the antecedent, the helper's body grounds every
            // violation var, so the helper has all of them as columns.
            // Otherwise, its body uses none of them.
            let (helper_vars, helper_body): (&[L::Var], Conjunction<L>) = match shares_vars {
                true => (
                    &violation_vars,
                    antecedent.clone().into_iter().chain(consequent).collect(),
                ),
                false => (&[], consequent),
            };
            let helper_name = L::derive_pred_id(&name, "consequent");
            let helper_fields = || helper_vars.iter().cloned().map(Bind::Var);
            antecedent.push(Prop::Atom(Atom::new_negated(
                helper_name.clone(),
                helper_fields().enumerate(),
            )));
            Predicate {
                name: helper_name.clone(),
                columns: helper_vars.iter().map(TypedVar::column).collect(),
                rules: vec![Rule {
                    id: L::derive_rule_id(&rule_id, "consequent"),
                    head: Atom::new_head(helper_name, helper_fields().collect()),
                    body: helper_body,
                    meta: meta.clone(),
                }],
            }
        });
        let law = Predicate {
            name: name.clone(),
            columns: violation_vars.iter().map(TypedVar::column).collect(),
            rules: vec![Rule {
                id: rule_id,
                head: Atom::new_head(name, violation_vars.into_iter().map(Bind::Var).collect()),
                body: antecedent,
                meta,
            }],
        };
        (law, helper)
    }
}

#[cfg(test)]
mod tests {
    use super::super::{LogicalProgram, test_utils::*};
    use super::*;

    /// The law `m` over `vars`, `antecedent => consequent`, each side a
    /// [`conjunction`] spec.
    fn law(vars: &[&str], antecedent: &[&str], consequent: &[&str]) -> Law<TestLanguage> {
        Law::new(
            "m".into(),
            "m".into(),
            vars.iter().map(|name| var(name)),
            conjunction(antecedent),
            conjunction(consequent),
            (),
        )
    }

    /// The law's predicate and its helper predicate, if any, printed in that
    /// order.
    fn lowered(law: Law<TestLanguage>) -> (String, Option<String>) {
        let (law, helper) = law.lower();
        (law.to_string(), helper.map(|helper| helper.to_string()))
    }

    #[test]
    fn the_helper_joins_the_antecedent_with_the_consequent() {
        // Without `t(x)`, the helper would leave `x` ungrounded in the first
        // case and derive the cross product of `u` with itself in the second.
        assert_eq!(
            lowered(law(&["x"], &["t(x)"], &["x > 1", "x < 5"])),
            (
                ".decl m(x: u64)\nm(x) :- t(x), !m#consequent(x).".into(),
                Some(".decl m#consequent(x: u64)\nm#consequent(x) :- t(x), x > 1, x < 5.".into()),
            )
        );
        assert_eq!(
            lowered(law(&["x", "y"], &["t(x, y)"], &["u(x)", "u(y)"])),
            (
                ".decl m(x: u64, y: u64)\nm(x, y) :- t(x, y), !m#consequent(x, y).".into(),
                Some(
                    ".decl m#consequent(x: u64, y: u64)\nm#consequent(x, y) :- t(x, y), u(x), u(y)."
                        .into()
                ),
            )
        );
    }

    #[test]
    fn a_variable_only_the_consequent_grounds_is_existential() {
        // `y` has no value a violation could carry, so neither predicate has
        // a column for it.
        assert_eq!(
            lowered(law(&["x", "y"], &["t(x)"], &["u(x, y)"])),
            (
                ".decl m(x: u64)\nm(x) :- t(x), !m#consequent(x).".into(),
                Some(".decl m#consequent(x: u64)\nm#consequent(x) :- t(x), u(x, y).".into()),
            )
        );
    }

    #[test]
    fn a_consequent_sharing_no_variable_does_not_join_the_antecedent() {
        // The helper has no column, so its negation matches on nothing, and
        // joining `t(x)` would only make it a cross product.
        assert_eq!(
            lowered(law(&["x", "y"], &["t(x)"], &["u(y)", "v(y)"])),
            (
                ".decl m(x: u64)\nm(x) :- t(x), !m#consequent().".into(),
                Some(".decl m#consequent()\nm#consequent() :- u(y), v(y).".into()),
            )
        );
    }

    #[test]
    fn the_columns_follow_the_given_variables_not_their_occurrence() {
        assert_eq!(
            lowered(law(&["y", "x"], &["t(x, y)"], &["u(x, y, z)"])),
            (
                ".decl m(y: u64, x: u64)\nm(y, x) :- t(x, y), !m#consequent(y, x).".into(),
                Some(
                    ".decl m#consequent(y: u64, x: u64)\nm#consequent(y, x) :- t(x, y), u(x, y, z)."
                        .into()
                ),
            )
        );
    }

    #[test]
    fn a_lone_proposition_the_antecedent_grounds_is_inlined_negated() {
        for (consequent, negated) in [("u(x)", "!u(x)"), ("!u(x)", "u(x)"), ("x == 1", "x != 1")] {
            assert_eq!(
                lowered(law(&["x"], &["t(x)"], &[consequent])),
                (format!(".decl m(x: u64)\nm(x) :- t(x), {negated}."), None)
            );
        }
        assert_eq!(
            lowered(law(&[], &[], &["u"])),
            (".decl m()\nm() :- !u().".into(), None)
        );
    }

    #[test]
    fn a_lone_proposition_with_an_existential_variable_is_not_inlined() {
        // Inlined, `!u(x, y)` would turn into `u(x, y)`, asking for some `y`
        // rather than every `y`.
        assert_eq!(
            lowered(law(&["x"], &["t(x)"], &["!u(x, y)"])),
            (
                ".decl m(x: u64)\nm(x) :- t(x), !m#consequent(x).".into(),
                Some(".decl m#consequent(x: u64)\nm#consequent(x) :- t(x), !u(x, y).".into()),
            )
        );
        // An empty antecedent grounds nothing.
        assert_eq!(
            lowered(law(&["x"], &[], &["u(x)"])),
            (
                ".decl m()\nm() :- !m#consequent().".into(),
                Some(".decl m#consequent()\nm#consequent() :- u(x).".into()),
            )
        );
    }

    #[test]
    fn a_lowered_law_is_a_valid_program() {
        // With a helper, whether the consequent alone would be safe or not,
        // and without one.
        for consequent in [&["u(x)", "x == 1"][..], &["x > 1", "x < 5"], &["u(x)"]] {
            let (law, helper) = law(&["x"], &["t(x)"], consequent).lower();
            let mut predicates = vec![pred("t", &[&[]]), pred("u", &[&[]]), law];
            predicates.extend(helper);
            let program = program(predicates);
            program
                .verify()
                .unwrap_or_else(|rejected| panic!("{consequent:?}: {}", rejected.error));
        }
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "law 'm' has an empty consequent")]
    fn an_empty_consequent_is_rejected() {
        law(&["x"], &["t(x)"], &[]).lower();
    }
}
