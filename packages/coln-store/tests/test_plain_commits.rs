// SPDX-FileCopyrightText: 2026 Coln contributors
//
// SPDX-License-Identifier: Apache-2.0 OR MIT

use coln_flir_rs::engine::{schema_table::ColnDef, tx::TxTuple};
use coln_flir_rs::ir::{FlatRealm, Path};
use coln_store::store::Store;
use coln_store::store::txn::ReadTxnable;

#[test]
fn plain_replay_preserves_commits_without_materializing_derived_rows() {
    let ir: FlatRealm = serde_json::from_str(include_str!(
        "../../coln-flir-rs/tests/data/TransitiveClosureRealm.json"
    ))
    .expect("transitive closure IR");
    assert!(!ir.definitions.is_empty());
    let coln_def = ColnDef {
        theory: String::new(),
        realm: "TransitiveClosureRealm".into(),
    };
    let source = Store::try_from_ir(&ir, coln_def.clone()).expect("source store");
    let target = Store::try_from_ir(&ir, coln_def).expect("target store");
    let vertex = Path::from("root.V");
    let derived = Path::from("init.trans-closure.connected");
    let mut txn = source.begin_write();
    txn.add(&vertex, TxTuple::empty()).expect("add vertex");
    txn.try_commit().expect("commit vertex").commit();

    let chunks = source.begin_read().fragments_after(&[]);
    let restored = Store::try_from_commit_bytes_plain(chunks.iter().map(|chunk| &chunk.bytes))
        .expect("restore commit bytes");
    let target_heads = target.begin_read().heads();
    target
        .prepare_commit_bytes(
            source
                .begin_read()
                .fragments_after(&target_heads)
                .into_iter()
                .map(|chunk| chunk.bytes),
        )
        .and_then(|batch| batch.apply_plain())
        .expect("apply commit bytes");
    let (decoded, commits) =
        Store::try_from_commits_bytes([source.encode().expect("encode snapshot")])
            .expect("decode snapshot");
    let mut batch = decoded.prepare_commits(commits, true).expect("batch");
    while let Some(prepared) = batch.prepare_next().expect("replay snapshot") {
        batch = prepared.accept_prepared();
    }

    for store in [restored, target, decoded] {
        let read = store.begin_read();
        assert_eq!(read.table_at(&vertex).expect("vertex table").row_count(), 1);
        // The reflexive closure would contain a row if the query engine ran.
        assert_eq!(
            read.table_at(&derived).expect("derived view").row_count(),
            0
        );
        assert_eq!(read.heads(), source.begin_read().heads());
        drop(read);
        assert_eq!(
            store.encode().expect("re-encode snapshot"),
            source.encode().expect("original snapshot"),
        );
    }
}
