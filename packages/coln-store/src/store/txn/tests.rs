// SPDX-FileCopyrightText: 2026 Coln contributors
//
// SPDX-License-Identifier: Apache-2.0 OR MIT

use coln_flir_rs::engine::delta::{StoreDelta, TableDelta, ZRow};
use coln_flir_rs::engine::packed::{StoreScalarValue, StoreTuple};
use coln_flir_rs::engine::table::{STReadTxn, SortedTable, StoreST};
use coln_flir_rs::engine::tx::{PendingRowId, TxRowId, TxTuple};
use rstest::rstest;

use crate::ir::{BuiltinTy, ColType, ColumnEntry, EntityVariant, Path, Schema};
use crate::pack::id_packer::IdLookup;
use crate::store::Store;
use crate::store::error::StoreError;
use crate::store::txn::ReadTxnable;
use crate::table::ValidationError;
use crate::test_utils::{nodes_edges_store, single_int_store, single_memoized_int_store};

#[rstest]
fn sorted_table_at_reports_arity(#[from(single_int_store)] store: Store) {
    let path = Path::from("T");
    let read = StoreST::begin_read(&store);
    let tables = read.sorted_tables_at(&path);

    assert_eq!(tables.len(), 2);
    for table in tables {
        assert_eq!(table.arity(), 2); // Row ID plus the integer column.
    }
    assert!(read.sorted_tables_at(&Path::from("missing")).is_empty());
}

#[rstest]
fn validates_then_applies(#[from(single_int_store)] store: Store) {
    let path = Path::from("T");

    let mut txn = store.begin_write();
    txn.add(&path, vec![1i32]).expect("first add");
    txn.add(&path, vec![2i32]).expect("second add");

    txn.commit().expect("commit");

    assert_eq!(
        store.begin_read().table_at(&path).expect("T").row_count(),
        2
    );
}

/// Dropping a transaction after an add fails discards its earlier pending rows.
#[rstest]
fn unknown_table_leaves_store_unchanged(#[from(single_int_store)] store: Store) {
    let path = Path::from("T");

    let err = {
        let mut txn = store.begin_write();
        txn.add(&path, vec![1i32]).expect("first add");
        txn.add(&Path::from("missing"), vec![2i32]).unwrap_err()
    };

    assert!(matches!(
        err,
        StoreError::Validation(ValidationError::UnknownTable { .. })
    ));
    assert_eq!(
        store.begin_read().table_at(&path).expect("T").row_count(),
        0
    );
}

#[test]
fn duplicate_primary_key_within_batch() {
    let path = Path::from("T");
    let schema = Schema {
        entity_variant: EntityVariant::Table,
        columns: vec![ColumnEntry {
            path: Path::from("c0"),
            col_type: ColType::BuiltinTy {
                builtin_ty: BuiltinTy::BuiltinInt,
            },
        }],
        primary_key: Some(vec![0u64]),
    };
    let mut store = Store::new();
    store
        .create_table(path.clone(), schema)
        .expect("create table");

    let mut txn = store.begin_write();
    txn.add(&path, vec![1i32]).expect("first add");
    txn.add(&path, vec![1i32]).expect("second add");
    let err = txn.commit().err().expect("commit should fail");

    assert!(matches!(
        err,
        StoreError::Validation(ValidationError::DuplicatePrimaryKey)
    ));
    assert_eq!(
        store.begin_read().table_at(&path).expect("T").row_count(),
        0
    );
}

#[rstest]
fn single_insert_commits(#[from(single_int_store)] store: Store) {
    let path = Path::from("T");

    let mut txn = store.begin_write();
    let row_id = txn.add(&path, vec![42i32]).expect("add");
    let h = txn.commit().expect("commit").commit_hash();
    let read_txn = store.begin_read();
    let row_id = read_txn
        .id_lookup()
        .packed(&read_txn.promote_one(row_id, h))
        .unwrap();

    assert_eq!(
        read_txn.row_by_id(&path, &row_id),
        Some(StoreTuple::from_id_values(row_id, vec![42i32.into()]))
    );
}

#[rstest]
fn transaction_resolves_pending_row_references_with_commit_hash(
    #[from(nodes_edges_store)] store: Store,
) {
    let nodes = Path::from("Nodes");
    let edges = Path::from("Edges");

    let mut tx = store.begin_write();
    let node_temp = tx.add(&nodes, TxTuple::empty()).expect("add node");
    let edge_temp = tx.add(&edges, vec![node_temp]).expect("add edge");
    let h = tx.commit().expect("commit").commit_hash();
    let read = store.begin_read();
    let ids = read.promote([node_temp, edge_temp], h);
    let [node_id, edge_id] = ids.try_into().unwrap();

    assert_eq!(node_id.commit, h);
    assert_eq!(node_id.counter, 0);
    assert_eq!(edge_id.commit, h);
    assert_eq!(edge_id.counter, 1);

    let node_id = read.id_lookup().packed(&node_id).unwrap();
    let edge_id = read.id_lookup().packed(&edge_id).unwrap();
    assert_eq!(
        read.row_by_id(&edges, &edge_id),
        Some(StoreTuple::from_id_values(
            edge_id,
            vec![StoreScalarValue::RowId(node_id)]
        ))
    );
}

#[rstest]
fn committed_row_handle_can_be_used_in_later_transaction(#[from(nodes_edges_store)] store: Store) {
    let nodes = Path::from("Nodes");
    let edges = Path::from("Edges");

    let mut tx = store.begin_write();
    let node = tx.add(&nodes, TxTuple::empty()).expect("add node");
    let first_commit = tx.commit().expect("commit node").commit_hash();

    let node_id = store.begin_read().promote_one(node, first_commit);
    assert_eq!(node_id.commit, first_commit);

    let mut tx = store.begin_write();
    let edge = tx.add(&edges, vec![node_id]).expect("add edge");
    let h = tx.commit().expect("commit edge").commit_hash();

    let read = store.begin_read();
    let edge_id = read.id_lookup().packed(&read.promote_one(edge, h)).unwrap();
    let node_id = read.id_lookup().packed(&node_id).unwrap();

    assert_eq!(
        read.row_by_id(&edges, &edge_id),
        Some(StoreTuple::from_id_values(
            edge_id,
            vec![StoreScalarValue::RowId(node_id)]
        ))
    );
}

#[rstest]
fn constructor_add_reuses_committed_id_without_staging_a_row(
    #[from(single_memoized_int_store)] store: Store,
) {
    let path = Path::from("T");
    let mut tx = store.begin_write();
    let first = tx.add(&path, vec![7i32]).expect("add first row");
    let hash = tx.commit().expect("commit first row").commit_hash();
    let existing = store.begin_read().promote_one(first, hash);

    let mut tx = store.begin_write();
    assert_eq!(
        tx.add(&path, vec![7i32]).expect("reuse existing row"),
        TxRowId::Existing(existing)
    );
    assert_eq!(
        tx.add(&path, vec![8i32]).expect("add different row"),
        TxRowId::Pending(PendingRowId(0)),
        "reusing a row must not consume a pending ID"
    );
    tx.commit().expect("commit different row");

    let read = store.begin_read();
    assert_eq!(read.scan_table(&path).expect("T").len(), 2);
    let packed = read.id_lookup().packed(&existing).expect("existing ID");
    assert_eq!(
        read.row_by_id(&path, &packed),
        Some(StoreTuple::from_id_values(packed, vec![7i32.into()]))
    );
}

#[rstest]
fn constructor_add_with_only_existing_data_leaves_transaction_empty(
    #[from(single_memoized_int_store)] store: Store,
) {
    let path = Path::from("T");
    let mut tx = store.begin_write();
    let first = tx.add(&path, vec![7i32]).expect("add first row");
    let hash = tx.commit().expect("commit first row").commit_hash();
    let existing = store.begin_read().promote_one(first, hash);

    let mut tx = store.begin_write();
    assert_eq!(
        tx.add(&path, vec![7i32]).expect("reuse existing row"),
        TxRowId::Existing(existing)
    );
    assert!(matches!(
        tx.commit().err().expect("no operations were staged"),
        StoreError::Commit(crate::store::error::CommitApplyError::EmptyCommit)
    ));
    let read = store.begin_read();
    assert_eq!(read.heads(), vec![hash]);
    assert_eq!(read.scan_table(&path).expect("T").len(), 1);
}

#[rstest]
fn ordinary_table_add_stages_a_new_row_for_existing_data(#[from(single_int_store)] store: Store) {
    let path = Path::from("T");
    let mut tx = store.begin_write();
    tx.add(&path, vec![7i32]).expect("add first row");
    assert_eq!(
        tx.add(&path, vec![7i32]).expect("add equal pending row"),
        TxRowId::Pending(PendingRowId(1))
    );
    tx.commit().expect("commit first row");

    let mut tx = store.begin_write();
    assert_eq!(
        tx.add(&path, vec![7i32]).expect("add equal row"),
        TxRowId::Pending(PendingRowId(0))
    );
    tx.commit().expect("commit equal row");
    assert_eq!(store.begin_read().scan_table(&path).expect("T").len(), 3);
}

#[rstest]
fn constructor_add_reuses_id_when_a_reference_is_a_noncanonical_alias(
    #[from(single_memoized_int_store)] mut store: Store,
) {
    let term = Path::from("T");
    let refs = Path::from("Refs");
    let mut schema =
        crate::test_utils::id_schema(vec!["term"], None, ColType::RowId { path: term.clone() });
    schema.entity_variant = EntityVariant::View {
        materialization: crate::ir::Materialization::Memoized,
    };
    store
        .create_table(refs.clone(), schema)
        .expect("create Refs");

    let mut tx = store.begin_write();
    let first = tx.add(&term, vec![7i32]).expect("add first term");
    let reference = tx.add(&refs, vec![first]).expect("add reference");
    assert_eq!(
        tx.add(&refs, vec![first]).expect("reuse pending reference"),
        reference
    );
    drop(tx);

    // Incoming commits can contain duplicate rows even though local adds reuse IDs.
    let commit = {
        use crate::commit::{Commit, author::Author, wire::CommitData};
        use crate::op::PendingOp;

        let read = store.begin_read();
        let term_oid = read.table_at(&term).expect("T").oid();
        let refs_oid = read.table_at(&refs).expect("Refs").oid();
        Commit::from_commit_data(
            CommitData::new(
                read.heads(),
                Author::default(),
                0,
                None,
                vec![
                    PendingOp::add(PendingRowId(0), term_oid, vec![7i32].into()),
                    PendingOp::add(PendingRowId(1), refs_oid, vec![first].into()),
                    PendingOp::add(PendingRowId(2), term_oid, vec![7i32].into()),
                ],
            ),
            |oid| read.read().catalog.table_meta(oid),
        )
        .expect("build incoming commit")
    };
    let hash = commit.hash();
    store
        .apply_commits_plain([commit])
        .expect("apply incoming commit");
    let alias = PendingRowId(2).resolve(hash);
    let existing = store.begin_read().promote_one(reference, hash);
    assert_ne!(store.begin_read().promote_one(first, hash), alias);

    let mut tx = store.begin_write();
    assert_eq!(
        tx.add(&refs, vec![alias]).expect("reuse reference"),
        TxRowId::Existing(existing)
    );
}

#[rstest]
fn constructor_add_reuses_pending_id_when_references_are_aliases(
    #[from(single_memoized_int_store)] mut store: Store,
) {
    let term = Path::from("T");
    let refs = Path::from("Refs");
    let mut schema =
        crate::test_utils::id_schema(vec!["term"], None, ColType::RowId { path: term.clone() });
    schema.entity_variant = EntityVariant::View {
        materialization: crate::ir::Materialization::Memoized,
    };
    store
        .create_table(refs.clone(), schema)
        .expect("create Refs");

    // An incoming commit adds T(7) twice, so the two ids are unioned into one
    // class. No Refs row exists yet, so only the pending lookup can match.
    let commit = {
        use crate::commit::{Commit, author::Author, wire::CommitData};
        use crate::op::PendingOp;

        let read = store.begin_read();
        let term_oid = read.table_at(&term).expect("T").oid();
        Commit::from_commit_data(
            CommitData::new(
                read.heads(),
                Author::default(),
                0,
                None,
                vec![
                    PendingOp::add(PendingRowId(0), term_oid, vec![7i32].into()),
                    PendingOp::add(PendingRowId(1), term_oid, vec![7i32].into()),
                ],
            ),
            |oid| read.read().catalog.table_meta(oid),
        )
        .expect("build incoming commit")
    };
    let hash = commit.hash();
    store
        .apply_commits_plain([commit])
        .expect("apply incoming commit");
    let first = PendingRowId(0).resolve(hash);
    let second = PendingRowId(1).resolve(hash);
    assert_ne!(first, second);

    let mut tx = store.begin_write();
    let reference = tx.add(&refs, vec![first]).expect("add reference");
    assert_eq!(reference, TxRowId::Pending(PendingRowId(0)));
    assert_eq!(
        tx.add(&refs, vec![second]).expect("add aliased reference"),
        reference,
        "an alias of a staged reference must reuse its pending ID"
    );
    tx.commit().expect("commit reference");

    let read = store.begin_read();
    assert_eq!(read.scan_table(&refs).expect("Refs").len(), 1);
    assert_eq!(read.scan_table(&term).expect("T").len(), 1);
}

/// Rows whose key refers to their own commit skip the index search for stored
/// duplicates, so equal rows within one incoming commit must still collapse,
/// and a later commit repeating such a row must still find the stored one.
#[rstest]
fn incoming_rows_referring_to_their_own_commit_are_deduplicated(
    #[from(single_memoized_int_store)] mut store: Store,
) {
    use crate::commit::{Commit, author::Author, wire::CommitData};
    use crate::op::PendingOp;

    let term = Path::from("T");
    let refs = Path::from("Refs");
    let mut schema =
        crate::test_utils::id_schema(vec!["term"], None, ColType::RowId { path: term.clone() });
    schema.entity_variant = EntityVariant::View {
        materialization: crate::ir::Materialization::Memoized,
    };
    store
        .create_table(refs.clone(), schema)
        .expect("create Refs");
    let incoming = |store: &Store, ops: Vec<PendingOp>| {
        let read = store.begin_read();
        Commit::from_commit_data(
            CommitData::new(read.heads(), Author::default(), 0, None, ops),
            |oid| read.read().catalog.table_meta(oid),
        )
        .expect("build incoming commit")
    };
    let (term_oid, refs_oid) = {
        let read = store.begin_read();
        (
            read.table_at(&term).expect("T").oid(),
            read.table_at(&refs).expect("Refs").oid(),
        )
    };
    let pending = |n| TxRowId::Pending(PendingRowId(n));

    // Refs(#0) appears twice, both referring to this commit's own T(7).
    let first = incoming(
        &store,
        vec![
            PendingOp::add(PendingRowId(0), term_oid, vec![7i32].into()),
            PendingOp::add(PendingRowId(1), refs_oid, vec![pending(0)].into()),
            PendingOp::add(PendingRowId(2), refs_oid, vec![pending(0)].into()),
            PendingOp::add(PendingRowId(3), term_oid, vec![8i32].into()),
            PendingOp::add(PendingRowId(4), refs_oid, vec![pending(3)].into()),
        ],
    );
    let h1 = first.hash();
    store
        .apply_commits_plain([first])
        .expect("apply first commit");
    {
        let read = store.begin_read();
        assert_eq!(read.scan_table(&refs).expect("Refs").len(), 2);
        assert_eq!(read.scan_table(&term).expect("T").len(), 2);
        assert_eq!(
            read.promote_one(pending(2), h1),
            read.promote_one(pending(1), h1),
            "the duplicate Refs row resolves to the first one"
        );
    }

    // A later commit repeats Refs(T(7)); its key refers to the earlier commit,
    // so the stored row must be found through the index.
    let t7 = TxRowId::Existing(PendingRowId(0).resolve(h1));
    let second = incoming(
        &store,
        vec![PendingOp::add(PendingRowId(0), refs_oid, vec![t7].into())],
    );
    let h2 = second.hash();
    store
        .apply_commits_plain([second])
        .expect("apply second commit");
    let read = store.begin_read();
    assert_eq!(read.scan_table(&refs).expect("Refs").len(), 2);
    assert_eq!(
        read.promote_one(pending(0), h2),
        read.promote_one(pending(1), h1),
        "the repeated row resolves to the stored one"
    );
}

#[rstest]
fn constructor_add_reuses_pending_id_for_the_same_table_and_values(
    #[from(single_memoized_int_store)] mut store: Store,
) {
    let term = Path::from("T");
    let other = Path::from("Other");
    let schema = store
        .begin_read()
        .table_at(&term)
        .expect("T")
        .schema()
        .clone();
    store
        .create_table(other.clone(), schema)
        .expect("create Other");

    let mut tx = store.begin_write();
    let first = tx.add(&term, vec![7_i32]).expect("add first term");
    let second = tx.add(&term, vec![7_i32]).expect("add equal term");
    assert_eq!(first, TxRowId::Pending(PendingRowId(0)));
    assert_eq!(second, first);
    assert_eq!(
        tx.add(&other, vec![7i32])
            .expect("same values in another table"),
        TxRowId::Pending(PendingRowId(1))
    );
    assert_eq!(
        tx.add(&term, vec![8i32]).expect("different values"),
        TxRowId::Pending(PendingRowId(2)),
        "reusing a pending row must not consume another ID"
    );
    let hash = tx.commit().expect("commit terms").commit_hash();

    let read = store.begin_read();
    let stored = read.promote_one(second, hash);
    assert_eq!(read.scan_table(&term).expect("T").len(), 2);
    assert_eq!(read.scan_table(&other).expect("Other").len(), 1);

    let view = read
        .row_by_id(
            &term,
            &read.id_lookup().packed(&first.resolve(hash)).unwrap(),
        )
        .expect("class row is stored");
    assert_eq!(
        view.first(),
        Some(&StoreScalarValue::RowId(
            read.id_lookup().packed(&stored).unwrap()
        ))
    );
    let first = read.promote_one(first, hash);
    assert_eq!(first, stored);
}

#[rstest]
fn transaction_commit_updates_commit_graph_heads_and_deps(#[from(single_int_store)] store: Store) {
    let path = Path::from("T");
    let root = store.begin_read().data.commits.root_commit().hash();

    let mut tx = store.begin_write();
    tx.add(&path, vec![1i32]).expect("add first row");
    let first = tx.commit().expect("first commit").commit_hash();

    {
        let read = store.begin_read();
        let commit = read.commit_by_hash(&first).expect("first commit is stored");
        assert_eq!(commit.deps, vec![root]);
        assert_eq!(read.heads(), vec![first]);
    }

    let mut tx = store.begin_write();
    tx.add(&path, vec![2i32]).expect("add second row");
    let second = tx.commit().expect("second commit").commit_hash();

    let read = store.begin_read();
    let commit = read
        .commit_by_hash(&second)
        .expect("second commit is stored");
    assert_eq!(commit.deps, vec![first]);
    assert_eq!(read.heads(), vec![second]);
}

/// Reads through a preparing write transaction exclude its pending operations.
#[rstest]
fn transaction_store_read_sees_committed_rows_not_pending(#[from(single_int_store)] store: Store) {
    let path = Path::from("T");

    let mut tx = store.begin_write();
    let pending_id = tx.add(&path, vec![1i32]).expect("add");
    let h = tx.commit().expect("commit").commit_hash();

    let mut tx = store.begin_write();
    let row_id = tx
        .id_lookup()
        .packed(&tx.promote_one(pending_id, h))
        .unwrap();

    assert_eq!(
        tx.row_by_id(&path, &row_id),
        Some(StoreTuple::from_id_values(row_id, vec![1i32.into()]))
    );

    tx.add(&path, vec![2i32]).expect("add pending");
    assert_eq!(tx.scan_table(&path).expect("T").len(), 1);
    drop(tx);
}

/// Committing an empty transaction does not modify the commit graph
#[test]
fn txn_empty_commit_not_added() {
    let store = Store::new();
    let (root, heads, commits) = {
        let read = store.begin_read();
        let graph = &read.data.commits;
        (
            graph.root_commit().hash(),
            read.heads(),
            graph
                .iter_topological()
                .map(|c| c.hash())
                .collect::<Vec<_>>(),
        )
    };

    let error = store.begin_write().commit().err().expect("empty commit");
    assert!(matches!(
        error,
        StoreError::Commit(crate::store::error::CommitApplyError::EmptyCommit)
    ));
    let read = store.begin_read();
    let graph = &read.data.commits;
    assert_eq!(graph.root_commit().hash(), root);
    assert_eq!(read.heads(), heads);
    assert_eq!(
        graph
            .iter_topological()
            .map(|c| c.hash())
            .collect::<Vec<_>>(),
        commits
    );
}

/// Reading from WriteTxn<Pending> would be able to see the pending changes
#[rstest]
fn pending_read_reuses_write_lock_and_sees_tentative_rows(#[from(single_int_store)] store: Store) {
    let path = Path::from("T");
    let heads = store.begin_read().heads();
    let mut tx = store.begin_write();
    let id = tx.add(&path, vec![42i32]).expect("add");
    assert!(tx.scan_table(&path).expect("T").is_empty());
    let mut pending = tx.try_commit().expect("prepare");
    let hash = pending.prepared_hash();
    assert!(
        store.data.try_read().is_none(),
        "pending holds the write lock"
    );
    let public = pending.promote_one(id, hash);
    let packed = pending.id_lookup().packed(&public).expect("packed id");
    let expected = StoreTuple::from_id_values(packed, vec![42i32.into()]);
    assert_eq!(pending.row_by_id(&path, &packed), Some(expected.clone()));
    assert_eq!(
        pending.scan_table(&path).expect("T"),
        vec![expected.clone()]
    );
    assert_eq!(pending.heads(), heads);
    assert!(pending.commit_by_hash(&hash).is_none());
    assert!(!pending.store_delta().is_empty());
    assert!(pending.store_delta().is_empty());
    assert_eq!(pending.scan_table(&path).expect("T"), vec![expected]);
    assert_eq!(pending.commit().commit_hash(), hash);
    assert_eq!(store.begin_read().heads(), vec![hash]);
}

#[rstest]
#[case::commit(0)]
#[case::abort(1)]
#[case::drop(2)]
fn derived_rows_follow_pending_transaction_outcome(
    #[from(single_int_store)] store: Store,
    #[case] outcome: u8,
) {
    let path = Path::from("T");
    let heads = store.begin_read().heads();
    let mut tx = store.begin_write();
    let id = tx.add(&path, vec![1i32]).expect("add base row");
    let mut pending = tx.try_commit().expect("prepare");
    let hash = pending.prepared_hash();
    let derived = {
        let mut id = pending.promote_one(id, hash);
        id.counter += 1;
        let id = pending.id_lookup().packed(&id).expect("derived id");
        StoreTuple::from_id_values(id, vec![2i32.into()])
    };
    pending
        .apply_derived_view(
            StoreDelta::new([TableDelta::new(
                path.clone(),
                [ZRow::new_unchecked(1, derived)],
            )])
            .consolidate(),
        )
        .expect("apply derived row");
    assert_eq!(pending.scan_table(&path).expect("T").len(), 2);
    match outcome {
        0 => {
            pending.commit();
        }
        1 => {
            pending.abort();
        }
        _ => drop(pending),
    }
    let read = store.begin_read();
    assert_eq!(
        read.scan_table(&path).expect("T").len(),
        if outcome == 0 { 2 } else { 0 }
    );
    assert_eq!(read.heads(), if outcome == 0 { vec![hash] } else { heads });
    assert!(!read.has_pending());
}
