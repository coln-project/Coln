// SPDX-FileCopyrightText: 2026 Coln contributors
//
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! In the transitive closure realm, `refl` derives `connected(x, x)` for every
//! vertex, and `snoc` derives it a second time once `x` lies on a cycle. The
//! store keeps `connected` as a set, so each pair must end up there once.

use std::collections::BTreeSet;

use coln_bouncer::bouncer::{Bouncer, ReadTxnable as _};
use coln_flir_rs::{
    engine::{
        public::{PublicRowId, PublicScalarValue},
        schema_table::ColnDef,
        tx::{TxRowId, TxTuple},
    },
    ir::{FlatRealm, Path},
};

static TC_IR: &str = include_str!("../../coln-flir-rs/tests/data/TransitiveClosureRealm.json");

fn bouncer() -> Bouncer {
    let ir: FlatRealm = serde_json::from_str(TC_IR).expect("valid tc ir");
    let coln_def = ColnDef {
        theory: String::new(),
        realm: "TransitiveClosureRealm".into(),
    };
    Bouncer::try_new(ir, coln_def).expect("create bouncer")
}

/// Commits `count` new vertices and the edges between them, given by index.
fn commit_graph(bouncer: &Bouncer, count: usize, edges: &[(usize, usize)]) -> Vec<PublicRowId> {
    let mut tx = bouncer.begin_write();
    let vertices = (0..count)
        .map(|_| {
            tx.add(&Path::from("root.V"), TxTuple::empty())
                .expect("add vertex")
        })
        .collect::<Vec<_>>();
    for &(from, to) in edges {
        tx.add(&Path::from("root.E"), vec![vertices[from], vertices[to]])
            .expect("add edge");
    }
    let committed = tx.commit().expect("commit graph");
    bouncer.begin_read().promote(vertices, committed.cmt_hash())
}

/// Commits one more edge between two committed vertices.
fn commit_edge(bouncer: &Bouncer, from: PublicRowId, to: PublicRowId) {
    let mut tx = bouncer.begin_write();
    tx.add(
        &Path::from("root.E"),
        vec![TxRowId::from(from), TxRowId::from(to)],
    )
    .expect("add edge");
    tx.commit().expect("commit edge");
}

fn connected_pairs(bouncer: &Bouncer) -> BTreeSet<(PublicRowId, PublicRowId)> {
    let rows = bouncer
        .begin_read()
        .scan_table(&Path::from("init.trans-closure.connected"))
        .expect("derived view");
    let pairs = rows
        .iter()
        .map(|row| match (&row[1], &row[2]) {
            (PublicScalarValue::RowId(from), PublicScalarValue::RowId(to)) => (*from, *to),
            other => panic!("expected two vertex references, got {other:?}"),
        })
        .collect::<BTreeSet<_>>();
    assert_eq!(pairs.len(), rows.len(), "derived pairs must be unique");
    pairs
}

#[test]
fn self_loop() {
    let bouncer = bouncer();
    let [a] = commit_graph(&bouncer, 1, &[(0, 0)]).try_into().unwrap();
    assert_eq!(connected_pairs(&bouncer), BTreeSet::from([(a, a)]));
}

#[test]
fn cycle_in_one_commit() {
    let bouncer = bouncer();
    let [a, b] = commit_graph(&bouncer, 2, &[(0, 1), (1, 0)])
        .try_into()
        .unwrap();
    assert_eq!(
        connected_pairs(&bouncer),
        BTreeSet::from([(a, a), (a, b), (b, a), (b, b)])
    );
}

#[test]
fn cycle_closed_in_a_second_commit() {
    let bouncer = bouncer();
    let [a, b] = commit_graph(&bouncer, 2, &[(0, 1)]).try_into().unwrap();
    commit_edge(&bouncer, b, a);
    assert_eq!(
        connected_pairs(&bouncer),
        BTreeSet::from([(a, a), (a, b), (b, a), (b, b)])
    );
}
