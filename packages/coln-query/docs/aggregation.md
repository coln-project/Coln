# Aggregation in Datalog: Design

Status: draft, from the design discussion. Target: compile to relational
operators and run on DBSP circuits.

## 1. Goals

- Support aggregation, including **recursion through monotone aggregation**
  (shortest paths, Pareto-optimal paths, path counting).
- Keep the lattice structure **out of the schema**: no special lattice datatypes
  on columns.
- One uniform semantic model, lowering to incremental DBSP circuits.
- Semi-naive evaluation is not a goal in itself. DBSP's nested
  incrementalization takes its place.

## 2. Overview

Aggregates are split by **output shape**:

| Category                | Group maps to         | Syntax                   | Members (v1)                                                                                                   |
| ----------------------- | --------------------- | ------------------------ | -------------------------------------------------------------------------------------------------------------- |
| **Selection**           | a subset of its rows  | subsumption rules (`<=`) | min, max, argmin/argmax (with ties), lexicographic tie-breaking, Pareto, ε/box dominance, relational dominance |
| **Fold**                | one value             | head aggregates          | `sum`, `count`                                                                                                 |
| _Annotation_ (deferred) | each row plus a value | tbd                      | rank, row_number, lag/lead, running sums                                                                       |

Formally, both selections and folds are folds into a commutative monoid per
group. Selections use the antichain monoid (⊕ = minimal elements of the union),
whose elements are subsets of the input and can therefore be encoded as rows.

### Semantic model of an IDB predicate

> A predicate's relation is the **union of its rules' outputs**, followed by
> **at most one combine step**: either _prune_ (subsumption rules) or _fold_
> (head aggregate).

- A predicate may not have both subsumption rules and a head fold. Use two
  predicates instead.
- All rules of a folded predicate must use the same fold in the same column.

### Conventions

- Variables are lowercase (Soufflé style).
- Running example: `edge(x, y, w)` is a weighted directed graph, `node(x)` lists
  all nodes, and `reach(x, y)` is the transitive closure.

## 3. Selections: subsumption

### Syntax and semantics

```prolog
p(ū1) <= p(ū2) :- cond(ū1, ū2, ...).
```

- The left tuple is **removed** if some **other** candidate tuple (`ū1 ≠ ū2`)
  satisfies `cond`.
- Columns equated between the two atoms form the **join key** ("group").
  Competition need not be a partition, though: `cond` may relate tuples through
  other relations.
- `cond` is an ordinary rule body. It may contain conjunctions, disjunction
  (`;`), arithmetic and monotone functions (e.g. `box(·)`), and atoms of
  **lower-strata** relations.
- Several `<=` rules on one predicate are combined as a **union** of dominance
  reasons.
- **Semantics: "dominated by any candidate".** This lowers to a single antijoin.
  It coincides with "dominated by a survivor" when the union of dominance rules
  is transitive and well-founded.

### Examples

```prolog
% min (shortest distance)
sp(x, y, d)       :- edge(x, y, d).
sp(x, y, d1 + d2) :- sp(x, z, d1), edge(z, y, d2).
sp(x, y, d1) <= sp(x, y, d2) :- d2 < d1.

% max with a monotone body function (widest / bottleneck path)
wp(x, y, w)          :- edge(x, y, w).
wp(x, y, min(b1, w)) :- wp(x, z, b1), edge(z, y, w).
wp(x, y, b1) <= wp(x, y, b2) :- b2 > b1.

% argmin with ties: all predecessors on shortest paths (shortest-path DAG)
spp(x, y, d, x)       :- edge(x, y, d).
spp(x, y, d1 + d2, z) :- spp(x, z, d1, _), edge(z, y, d2).
spp(x, y, d1, p1) <= spp(x, y, d2, p2) :- d2 < d1.

% argmin with a single witness (deterministic tie-break)
spp(x, y, d1, p1) <= spp(x, y, d2, p2) :- d2 < d1 ; d2 = d1, p2 < p1.

% Pareto over (time, cost) with a witness column
pr(x, y, t, c, x)             :- edge(x, y, t, c).
pr(x, y, t1 + t2, c1 + c2, z) :- pr(x, z, t1, c1, _), edge(z, y, t2, c2).
pr(x, y, t1, c1, p1) <= pr(x, y, t2, c2, p2) :-
    t2 <= t1, c2 <= c1, (t2 < t1 ; c2 < c1).

% box ε-dominance (a strict partial order, unlike additive ε)
pr(x, y, t1, c1, p1) <= pr(x, y, t2, c2, p2) :-
    box(t2) <= box(t1), box(c2) <= box(c1),
    ( box(t2) < box(t1) ; box(c2) < box(c1)
    ; box(t2) = box(t1), box(c2) = box(c1), (t2 < t1 ; t2 = t1, c2 < c1) ).

% relational dominance (lower-strata relation in the condition)
rt(x, y, t1, c1, v1) <= rt(x, y, t2, c2, v2) :-
    t2 <= t1, c2 <= c1, (t2 < t1 ; c2 < c1), substitutes(v2, v1).

% non-partition competition (graph neighborhood)
peak(x, v1) <= peak(y, v2) :- edge(x, y, _), v2 > v1.
```

### Static checks

1. **Strictness and acyclicity of the union** of all dominance rules on a
   predicate. Two rules that are each strict orders can together form cycles,
   which over-prunes. Check this mechanically for the fragment of comparisons
   between monotone functions of columns, combined as a product order plus a
   lexicographic tie-break. Outside that fragment, warn.
2. **Strict conditions are required.** With payload or witness columns, a
   non-strict condition makes tuples with equal scores remove each other.
3. **Polarity of the condition:** anything worse than the dominated tuple must
   also be dominated, and anything better than the dominating tuple must also
   dominate. This yields a per-column direction (e.g. "smaller `d` is better").
4. **Referenced relations** in `cond` must come from lower strata. A relation in
   the same SCC would be anti-monotone and is rejected.
5. **Exact vs. approximate classification:**
   - _Exact:_ a product order on raw columns.
   - _Approximate:_ anything else, e.g. ε/box. Inside recursion, approximation
     compounds along paths, giving a guarantee of the form (1+ε)^k. Record this
     for diagnostics and the optimizer.

## 4. Folds: head aggregation

### Syntax and semantics

```prolog
p(k1, ..., kn, sum<e>)     :- body.
p(k1, ..., kn, count<v̄>)   :- body.
p(k1, ..., kn, agg<>)      :- body.   % identity contribution
```

- **Group key:** all other head arguments.
- **Scope:** the fold combines contributions from **all rules** of the
  predicate.
- **Contribution identity (`sum`):** one contribution per **distinct binding of
  the rule body's named variables**, per rule. `_` is projected away. This
  avoids silently collapsing equal values. The known gotcha is the SQL one:
  joining an atom that binds an extra variable multiplies contributions.
- **`count<v̄>`:** the number of distinct `v̄` (equivalently, `sum<1>` over
  distinct `v̄`).
- **`agg<>`:** contributes nothing but makes the group exist, so it yields the
  identity (0) for empty groups.
- There are **no `min`/`max` folds**: they are selections. Any `min<>`/`max<>`
  is an error.

### Examples

```prolog
% weighted out-degree, including isolated nodes
wout(x, sum<w>) :- edge(x, y, w).       % y is in the binding: equal weights both count
wout(x, sum<>)  :- node(x).

% out-degree and reachable-set size, with zeros
outdeg(x, count<y>) :- edge(x, y, _).
outdeg(x, count<>)  :- node(x).
nreach(x, count<y>) :- reach(x, y).
nreach(x, count<>)  :- node(x).

% number of paths in a DAG (recursive fold)
npaths(x, y, sum<1>) :- edge(x, y, _).
npaths(x, y, sum<n>) :- npaths(x, z, n), edge(z, y, _).   % one contribution per predecessor z

% company control (recursive fold + upward-closed threshold)
cv(x, y, sum<s>) :- owns(x, y, s).
cv(x, y, sum<s>) :- controls(x, z), owns(z, y, s).
controls(x, y)   :- cv(x, y, s), s > 50.
```

Note on company control: direct ownership and ownership via a controlled `z` are
separate rules, so their contributions differ by rule. Check that the binding
identity gives the intended count if `x` itself can be a `z`.

## 5. Polarity analysis (to be designed in detail)

- **Criterion:** premappability (PreM), γ(T(I)) = γ(T(γ(I))). Polarity analysis
  is a sound syntactic approximation of it.
- **Granularity:** per SCC, covering folds and selections together (mixed SCCs
  such as company control exist).
- **Directions:**
  - folds are _non-decreasing_, which requires non-negative contributions;
  - selections take their per-column directions from the dominance condition.

Allowed uses of a lattice-valued column `v` inside its SCC (shown for "smaller
is better"):

| Use                                                                         | Verdict                                                       |
| --------------------------------------------------------------------------- | ------------------------------------------------------------- |
| `v + c`, `v + w`, `min(v, w)`, `max(v, w)`, `v * c` (c ≥ 0)                 | OK (monotone)                                                 |
| filter in the "upward-closed" direction (`v <= k` for min, `s > k` for sum) | OK                                                            |
| filter in the other direction, or `=`, `!=`                                 | reject                                                        |
| `v` used as a join key or unified with another relation's column            | reject                                                        |
| `v` under negation, or flowing into the opposite direction                  | reject                                                        |
| a subsumed predicate under negation                                         | reject inside the SCC (its frontier shrinks as well as grows) |

Polarity establishes **correctness**, not termination (see §6).

## 6. Termination analysis

**Position graph.** Nodes are (predicate, column). Edges run from body positions
to head positions:

- **copy edges** where a variable passes through unchanged;
- **generating edges** where the value goes through a computed term (`d1 + d2`).

**Diagnostic:** a cycle through a generating edge means the value at that
position may grow without bound. This is a weak-acyclicity /
argument-restrictedness-style approximation, so the analysis issues **warnings,
not errors**.

The analysis also suggests the fix: generating positions must be ordered by a
selection (or folded), and copy-only positions form the natural key.

**Coverage rule.** Every generating position must take part in the dominance
order, unless another ordered position is guaranteed to increase strictly along
every cycle. Example: pruning only by `d2 < d1` with `c` as payload diverges on
zero-`d` / positive-`c` cycles.

**Ways to discharge the warning:**

1. a subsumption rule covering the generating positions;
2. a fold on the position, with a well-foundedness argument;
3. a bounding filter (e.g. `d <= 100` with strictly positive increments);
4. a declaration that the input is acyclic.

**Data assumptions** (non-negative or positive weights) come from types
(unsigned), declared constraints on EDB relations, or runtime checks. Warnings
name the missing assumption.

Example message:

> `sp` columns 3 and 4 are computed recursively and may grow without bound on
> cyclic input. Add a subsumption rule over (3, 4) keyed by (1, 2), add a fold
> or a bounding filter, or declare `edge` acyclic.

## 7. Lowering to DBSP

### Folds

- Lowering: union of the rule outputs → `map` to (key, contribution identity,
  value) → `distinct` → group-by `sum`/`count`.
- `sum` and `count` are linear, so incremental maintenance is O(1) per change
  and needs no ordered trace.
- `agg<>` rules contribute a zero row per key.

### Selections: general circuit

For a predicate `p` with generating rules R₁..Rₙ and subsumption rules S₁..Sₘ:

```
p_prev = z⁻¹(p)                                   // inside the nested (recursive) circuit
cand   = distinct( R₁(p_prev, …) ∪ … ∪ Rₙ(p_prev, …) )
dom_j  = distinct( map(left)( filter(φⱼ_residual ∧ left ≠ right)(
             cand ⋈_{Kⱼ} cand [⋈ lower-strata relations in φⱼ] ) ) )
dom    = distinct( dom_1 ∪ … ∪ dom_m )
p      = cand − dom                                // dom ⊆ cand, so weights stay 0/1
```

- **Kⱼ:** the columns equated between the two atoms. Equalities that go through
  other relations become additional equi-joins.
- **φⱼ_residual:** the remaining condition (inequalities, functions,
  disjunctions), applied as a filter.
- **Pruning every round.** The rules read the pruned `p_prev`, giving
  Bellman–Ford-style rounds, which keeps `cand` finite.
- **Retractions.** Retracted frontier tuples retract their derived candidates in
  the next round through negative Z-set weights. DBSP's nested
  incrementalization handles this, including deletions in the outer input.

### Specializations (pattern-matched on the condition)

| Shape of the (subsumption) condition                                            | Query IR                                                                    | Lowering                                                                                                                                |
| ------------------------------------------------------------------------------- | --------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------- |
| equi-key or no key, lexicographic order (one column: min/max, argmin with ties) | `AggregateExpr` + `EquiJoinExpr` (semijoin)                                 | per-key extremum over the order, then a semijoin of `cand` on (key, order values); no semijoin if the order covers every non-key column |
| equi-key, product order (Pareto frontier)                                       | `SkylineExpr` (TBD); until then as below                                    | per-group frontier operator, sort-and-sweep in 2-D (DBSP's group transformers only run in the root circuit)                             |
| equi-key, anything else                                                         | `EquiJoinExpr` + `SelectionExpr` + `DistinctExpr` + `DifferenceExpr`        | general self-join, residual filter, then difference                                                                                     |
| key reachable only through other relations                                      | as above, with equi-joins through those relations                           | equi-joins through those relations, then the residual filter                                                                            |
| no key, not lexicographic                                                       | as above, with a `ThetaJoinExpr` or `CartesianProductExpr` as the self-join | cross product (quadratic): warn, or use a range-join index for a single inequality                                                      |

- **Two axes.** The rows combine how the key is formed (equated columns,
  through other relations, or none) with the shape of the order. A
  lexicographic order needs the key to be a function of the row, which an
  empty key is: a global extremum is an `AggregateExpr` without group-by
  attributes, at linear cost.
- **Recursion is orthogonal.** If `p` is recursive, whichever lowering applies
  sits inside the step of a `FixedPointIterExpr`, the `AggregateExpr` of the
  first row included. If it is not, there is no fixed point.
- **Why an aggregate only covers lexicographic orders.** An aggregate maps a
  group to one row, so it can only compute a threshold, and the semijoin brings
  back the rows that equal it. The survivors under a lexicographic order are
  exactly the rows that equal one tuple, the best one. The survivors of a
  Pareto frontier share no such tuple, so a frontier needs an operator that
  maps a group to a set of rows.

### Operational notes

- **Memory:** nested traces store every candidate, not just the frontier. For
  Pareto routing this is roughly in-degree × the predecessors' frontier sizes,
  so watch it on dense graphs.
- **Inner-loop iteration cap** with a clear runtime error, since termination
  analysis only warns.
- **Floats:** add-then-retract is not exact in floating point, so incremental
  results can drift from recomputation, and ties are unstable. Prefer integers
  or decimals in folds and ordered columns, or document floats as approximate.
- **Overflow:** recursive arithmetic needs checked operations. Wraparound breaks
  monotonicity and termination.

## 8. Rationale for rejected alternatives

- **Lattice datatypes on columns (Flix/Ascent style):** this moves the problem
  into the schema, which is a non-goal.
- **Stratified body aggregation only:** recursion through aggregation would be
  impossible, and with it shortest paths on cyclic graphs.
- **Body aggregation for folds:** its scope is the rule rather than the
  predicate, so the semantic model would have two places where aggregation
  happens. Recursive folds would need helper predicates or a one-rule
  restriction, and lattice columns would have to be inferred. Its ergonomic
  benefits (zeros via guards, inline aggregates) can be added later as sugar.
- **Head aggregation for selections (`pareto<d asc, c asc>`):** it reads poorly.
  It cannot express relational dominance, competition that isn't a partition, or
  modular pruning reasons without an escape hatch that amounts to subsumption
  anyway.
- **Folds for min/max:** min and max are selections. Keeping them only in
  subsumption avoids two ways to write the same thing, and their lowering is
  specialized anyway.

## 9. Deferred extensions (must stay additive)

- **k-subsumption** `p(…) <=[k] p(…) :- cond.`: removed if dominated by ≥ k
  others. This gives top-k and k-shortest paths and is premappable for path
  extension. Treat it as one primitive for polarity analysis.
- **Annotations** (window functions): stratified only. Semantically derivable
  from folds over self-joins, but they deserve dedicated operators.
- **Body aggregates as sugar** for stratified uses
  (`n = count : { edge(x, _, _) }`): desugar to a fresh helper predicate with a
  head fold plus an identity rule from the guard.
- **Opaque orders** (`by dom` with a user-defined order): allowed in stratified
  positions only, unless annotated.

**Grammar compatibility:** make sure `<=[k]`, annotation syntax and
body-aggregate expressions remain unambiguous to parse.

## 10. Open decisions

- [ ] Keep `| …` as an explicit override that coarsens contribution identity, or
      drop it in favor of helper predicates.
- [ ] Whether `count<v̄>` is formally sugar for `sum<1>` over distinct `v̄`.
- [ ] Exact fragment in which strictness and acyclicity of dominance unions are
      checked; behavior outside it (warn or reject).
- [ ] Mechanism for data assumptions (unsigned types, EDB constraints, runtime
      checks).
- [ ] Policy for floats (forbid in ordered or folded columns, or document as
      approximate).
- [ ] Iteration-cap default and how the error is reported.
- [ ] Detailed design of polarity analysis (§5), including payload columns used
      as join keys inside recursion.
