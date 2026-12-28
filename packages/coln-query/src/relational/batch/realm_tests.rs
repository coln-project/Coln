// SPDX-FileCopyrightText: 2026 Coln contributors
//
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Whole realms from the compiler's golden tests, run on both backends.
//!
//! A realm goes the full way: its FLIR (`coln-flir-rs/tests/data`) through
//! the FLIR frontend into a plan, which both backends run. Both get the same
//! base rows, and every output, a view or the violations of a law, must hold
//! the same rows on both.

use std::collections::{BTreeSet, HashSet};

use anyhow::Result;
use coln_flir_rs::engine::{query::QueryScalarValue, schema_store::SchemaStore};
use dbsp::typed_batch::IndexedZSetReader;

use crate::api::query::FlirProgram;
use crate::api::transaction::{StoreDelta, TableDelta, ZRowExt};
use crate::pipeline::Pipeline;
use crate::relational::Runtime;
use crate::relational::expr::{SinkId, SourceId};
use crate::relational::relation::TupleValue;
use crate::test_utils::flir::{
    BipartiteGraphOverRealm, BipartiteGraphRealm, Blue, BlueOver, BlueRed, BlueRedOver, Edge, Flir,
    GraphRealm, JsonFlir, Red, RedBlue, RedBlueOver, RedOver, RowId, TransitiveClosureRealm,
    TriangleRealm, Vertex,
};

/// Run realm `R` over `rows` on both backends and compare every output.
/// Returns the outputs that hold rows, with their number.
fn outputs_match_incremental<R: JsonFlir>(rows: StoreDelta) -> Result<Vec<(String, usize)>> {
    let realm = R::load();
    let schemas = SchemaStore::try_from(&realm)?;
    let mut batch =
        Pipeline::batch().runtime(&mut FlirProgram::from_flat_realm(&realm, &schemas)?)?;
    let mut incremental =
        Pipeline::incremental().runtime(&mut FlirProgram::from_flat_realm(&realm, &schemas)?)?;

    for table in rows.into_table_deltas() {
        let (entity, delta) = table.into_parts();
        let source = SourceId::from(entity.0);
        let delta: Vec<_> = delta
            .into_iter()
            .map(|zrow| zrow.map(TupleValue::from))
            .collect();
        assert!(batch.feed(&source, delta.clone())?, "batch knows {source}");
        assert!(
            incremental.feed(&source, delta)?,
            "incremental knows {source}"
        );
    }
    batch.commit()?;
    incremental.commit()?;

    let outputs: HashSet<&SinkId> = batch.list_outputs().collect();
    assert_eq!(
        outputs,
        incremental.list_outputs().collect::<HashSet<_>>(),
        "the outputs of {}",
        R::NAME
    );

    let mut sizes = Vec::new();
    for output in outputs {
        // The batch backend reports a view as a set. The incremental one
        // counts how often a row of a recursive view is derived, e.g. twice
        // for a vertex on a cycle, which reaches itself directly and around
        // the cycle. So compare which rows each holds, not their counts.
        // One commit from empty, so the incremental delta is the full state.
        let on_incremental: BTreeSet<TupleValue> = incremental
            .output(output)?
            .debug_view(false)
            .to_zset()
            .iter()
            .map(|(row, (), weight)| {
                assert!(weight > 0, "{output} holds {row:?} {weight} times");
                row
            })
            .collect();
        let on_batch = batch.output(output)?;
        let batch_rows: BTreeSet<TupleValue> = on_batch.rows().iter().cloned().collect();
        assert_eq!(batch_rows.len(), on_batch.len(), "{output} repeats a row");
        assert_eq!(batch_rows, on_incremental, "{output} of {}", R::NAME);
        if !on_batch.is_empty() {
            sizes.push((output.as_str().to_string(), on_batch.len()));
        }
    }
    sizes.sort();
    Ok(sizes)
}

#[test]
fn graph_views_match_incremental() -> Result<()> {
    let mut driver = Flir::<GraphRealm>::new();
    let [v0, v1, v2, _lonely] = [(); 4].map(|()| driver.insert(Vertex::new));
    driver.insert(|row_id| Edge::new(row_id, &v0, &v1));
    driver.insert(|row_id| Edge::new(row_id, &v1, &v2));
    driver.insert(|row_id| Edge::new(row_id, &v0, &v2));
    driver.insert(|row_id| Edge::new(row_id, &v2, &v2));

    // Every edge is one outgoing edge of its tail and one incoming edge of
    // its head; the lonely vertex has neither.
    assert_eq!(
        outputs_match_incremental::<GraphRealm>(driver.next_epoch())?,
        [
            ("view.incoming-edges".to_string(), 4),
            ("view.outgoing-edges".to_string(), 4)
        ]
    );
    Ok(())
}

#[test]
fn triangle_views_match_incremental() -> Result<()> {
    let mut driver = Flir::<TriangleRealm>::new();
    let [a, b, c, d] = [(); 4].map(|()| driver.insert(Vertex::new));
    // Two triangles, a b c and b c d, sharing the edge b → c.
    for (from, to) in [(&a, &b), (&b, &c), (&a, &c), (&c, &d), (&b, &d)] {
        driver.insert(|row_id| Edge::new(row_id, from, to));
    }
    // A cycle is not a triangle here: it needs a → c, not c → a.
    driver.insert(|row_id| Edge::new(row_id, &d, &a));

    assert_eq!(
        outputs_match_incremental::<TriangleRealm>(driver.next_epoch())?,
        [("view.triangle".to_string(), 2)]
    );
    Ok(())
}

#[test]
fn transitive_closure_views_match_incremental() -> Result<()> {
    let mut driver = Flir::<TransitiveClosureRealm>::new();
    let [a, b, c, _lonely] = [(); 4].map(|()| driver.insert(Vertex::new));
    // A path a → b → c, with a cycle between b and c.
    for (from, to) in [(&a, &b), (&b, &c), (&c, &b)] {
        driver.insert(|row_id| Edge::new(row_id, from, to));
    }

    // Every vertex reaches itself (4), and a reaches b and c, b reaches c,
    // c reaches b (4 more). The cycle adds nothing new after one round.
    assert_eq!(
        outputs_match_incremental::<TransitiveClosureRealm>(driver.next_epoch())?,
        [("init.trans-closure.connected".to_string(), 8)]
    );
    Ok(())
}

#[test]
fn bipartite_views_match_incremental() -> Result<()> {
    let mut driver = Flir::<BipartiteGraphRealm>::new();
    let [r0, r1, r2] = [(); 3].map(|()| driver.insert(Red::new));
    let [b0, b1] = [(); 2].map(|()| driver.insert(Blue::new));
    // Red to blue and back: r0 → b0 → r1 → b1 → r2.
    driver.insert(|row_id| RedBlue::new(row_id, &r0, &b0));
    driver.insert(|row_id| RedBlue::new(row_id, &r1, &b1));
    driver.insert(|row_id| BlueRed::new(row_id, &b0, &r1));
    driver.insert(|row_id| BlueRed::new(row_id, &b1, &r2));

    // Each colour connects to itself, and through the other colour along the
    // path: r0 to r1 and r2, r1 to r2, and b0 to b1, which needs r1 to reach
    // itself first. So both views recurse through each other.
    assert_eq!(
        outputs_match_incremental::<BipartiteGraphRealm>(driver.next_epoch())?,
        [
            ("init.connection-info.blue-blue".to_string(), 3),
            ("init.connection-info.red-red".to_string(), 6)
        ]
    );
    Ok(())
}

#[test]
fn a_dangling_edge_violates_the_foreign_key() -> Result<()> {
    let mut driver = Flir::<TransitiveClosureRealm>::new();
    let [a, b] = [(); 2].map(|()| driver.insert(Vertex::new));
    // A row id that no vertex has.
    let ghost = RowId::new(99, 0);
    driver.insert(|row_id| Edge::new(row_id, &a, &b));
    driver.insert(|row_id| Edge::new(row_id, &b, ghost));
    driver.insert(|row_id| Edge::new(row_id, ghost, &a));

    // The edges to and from the ghost violate the key. The closure ignores
    // them: a and b reach themselves, and a reaches b.
    assert_eq!(
        outputs_match_incremental::<TransitiveClosureRealm>(driver.next_epoch())?,
        [
            ("init.trans-closure.connected".to_string(), 3),
            ("root.E.foreignKey".to_string(), 2)
        ]
    );
    Ok(())
}

#[test]
fn an_edge_with_the_wrong_annotation_violates_the_foreign_key() -> Result<()> {
    let mut driver = Flir::<BipartiteGraphOverRealm>::new();
    let [r0, r1] = [(); 2].map(|()| driver.insert(Red::new));
    let b0 = driver.insert(Blue::new);
    let x0 = driver.insert(|row_id| RedOver::new(row_id, &r0));
    let x1 = driver.insert(|row_id| RedOver::new(row_id, &r1));
    let y0 = driver.insert(|row_id| BlueOver::new(row_id, &b0));
    // r0 → b0 → r1, and r0 → b0 again with the annotation of r1.
    driver.insert(|row_id| RedBlueOver::new(row_id, &r0, &x0, &b0, &y0));
    driver.insert(|row_id| BlueRedOver::new(row_id, &b0, &y0, &r1, &x1));
    driver.insert(|row_id| RedBlueOver::new(row_id, &r0, &x1, &b0, &y0));

    // Every node connects to itself, and over the annotations also r0 to r1.
    assert_eq!(
        outputs_match_incremental::<BipartiteGraphOverRealm>(driver.next_epoch())?,
        [
            ("init.connection-info.blue-blue".to_string(), 1),
            ("init.connection-info.blue-blue-over".to_string(), 1),
            ("init.connection-info.red-red".to_string(), 2),
            ("init.connection-info.red-red-over".to_string(), 3),
            ("root.red-blue-over.foreignKey".to_string(), 1)
        ]
    );
    Ok(())
}

struct GraphOfGraphsRealm;

impl JsonFlir for GraphOfGraphsRealm {
    const NAME: &'static str = "GraphOfGraphsRealm";
}

#[test]
fn a_missing_action_violates_a_monitored_law() -> Result<()> {
    // `test_utils` has no rows for this realm. A row is its own id and the ids
    // it references, each a pair of columns.
    let table = |path: &str, rows: &[&[u32]]| {
        let rows = rows.iter().map(|ids| {
            let columns = ids.iter().flat_map(|&ctr| [0, ctr]);
            ZRowExt::new(1, columns.map(QueryScalarValue::U32).collect()).expect("non-zero")
        });
        TableDelta::new(path, rows)
    };
    // One edge between two base vertices, two fiber vertices over its tail and
    // one over its head. The action moves only one of the two along the edge.
    let rows = StoreDelta::from_iter([
        table("root.base.V", &[&[0], &[1]]),
        table("root.base.E", &[&[10, 0, 1]]),
        table("root.fiber.V", &[&[20, 0], &[21, 0], &[22, 1]]),
        table("root.action.V", &[&[30, 0, 1, 10, 20, 22]]),
    ]);

    assert_eq!(
        outputs_match_incremental::<GraphOfGraphsRealm>(rows)?,
        [
            ("init.connection.t".to_string(), 3),
            ("root.action.V.total".to_string(), 1),
            ("view.total.V".to_string(), 3)
        ]
    );
    Ok(())
}
