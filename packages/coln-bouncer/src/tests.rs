// SPDX-FileCopyrightText: 2026 Coln contributors
//
// SPDX-License-Identifier: Apache-2.0 OR MIT

use coln_flir_rs::{
    engine::public::PublicScalarValue, engine::schema_table::ColnDef, fragment::Fragment, ir,
};
use coln_store::{
    store::{Store, error::StoreError, txn::ReadTxnable},
    table::ValidationError,
};
use rstest::{fixture, rstest};

use crate::{
    bouncer::{Bouncer, ReadTxnable as _},
    error::{BouncerError, UserError},
};

#[fixture]
fn only_ones_realm() -> ir::FlatRealm {
    let int = ir::ColType::BuiltinTy {
        builtin_ty: ir::BuiltinTy::BuiltinInt,
    };
    let row = ir::Prop::Atom {
        atom: ir::Atom {
            entity: "t".into(),
            row_id: None,
            values: vec![ir::ValueEntry {
                column: 0,
                term: ir::El::Var { index: 0 },
            }],
        },
    };
    // t(value = x) => t(value = x) and x == 1.
    ir::FlatRealm {
        tables: vec![ir::TableEntry {
            path: "t".into(),
            table: ir::Schema {
                entity_variant: ir::EntityVariant::Table,
                columns: vec![ir::ColumnEntry {
                    path: "value".into(),
                    col_type: int.clone(),
                }],
                primary_key: None,
            },
        }],
        definitions: vec![],
        rules: vec![ir::RuleEntry {
            path: "only_ones".into(),
            rule: ir::Rule {
                rule_variant: ir::RuleVariant::Enforced,
                vars: vec![("x".into(), int)],
                antecedents: vec![row.clone()],
                consequents: vec![
                    row,
                    ir::Prop::Eq {
                        equality: ir::Equality {
                            left: ir::El::Var { index: 0 },
                            right: ir::El::Lit {
                                lit: ir::Lit::Int { value: 1 },
                            },
                        },
                    },
                ],
            },
        }],
    }
}

#[fixture]
fn coln_def() -> ColnDef {
    ColnDef {
        theory: String::new(),
        realm: "OnlyOnes".into(),
    }
}

#[fixture]
fn only_ones(only_ones_realm: ir::FlatRealm, coln_def: ColnDef) -> Bouncer {
    Bouncer::try_new(only_ones_realm, coln_def).expect("create bouncer with an enforced rule")
}

// Plain store transactions let incoming commits violate query rules while
// retaining the same realm and root as the receiving bouncer.
fn plain_commits(realm: &ir::FlatRealm, coln_def: ColnDef, values: &[i32]) -> Vec<Fragment> {
    let source = Store::try_from_ir(realm, coln_def).expect("source store");
    let heads = source.begin_read().heads();
    for value in values {
        let mut txn = source.begin_write();
        txn.add(&ir::Path::from("t"), vec![*value])
            .expect("add row");
        txn.try_commit()
            .expect("prepare without query rules")
            .commit();
    }
    source.begin_read().fragments_after(&heads)
}

#[rstest]
fn rejected_commit_rolls_back_store_and_allows_next_transaction(only_ones: Bouncer) {
    let table = ir::Path::from("t");
    let mut tx = only_ones.begin_write();
    tx.add(&table, vec![1i32]).expect("add initial row");
    let initial = tx.commit().expect("commit initial row");
    let before = only_ones
        .begin_read()
        .scan_table(&table)
        .expect("table exists");
    assert_eq!(before.len(), 1);

    let mut tx = only_ones.begin_write();
    tx.add(&table, vec![1i32]).expect("add valid row");
    tx.add(&table, vec![2i32]).expect("add violating row");
    let violations = match tx.commit() {
        Err(BouncerError::Law(violations)) => violations,
        Err(error) => panic!("expected a hard constraint violation, got {error}"),
        Ok(_) => panic!("the enforced rule should reject value 2"),
    };
    assert!(!violations.is_empty());
    assert_eq!(
        violations
            .iter()
            .next()
            .expect("violated rule")
            .for_entity(),
        &ir::Path::from("only_ones"),
    );
    assert_eq!(
        only_ones
            .begin_read()
            .scan_table(&table)
            .expect("table exists"),
        before
    );
    assert!(
        only_ones
            .begin_read()
            .fragments_after(&[initial.cmt_hash()])
            .is_empty()
    );

    let mut tx = only_ones.begin_write();
    tx.add(&table, vec![1i32]).expect("add next valid row");
    let next = tx.commit().expect("commit after rejection");
    let after = only_ones
        .begin_read()
        .scan_table(&table)
        .expect("table exists");
    assert_eq!(after.len(), 2);
    assert!(after.contains(&before[0]));
    let added = only_ones
        .begin_read()
        .fragments_after(&[initial.cmt_hash()]);
    assert_eq!(added.len(), 1);
    assert_eq!(added[0].hash, next.cmt_hash());
    assert_eq!(added[0].parents, vec![initial.cmt_hash()]);
}

#[rstest]
fn failed_local_validation_does_not_poison_sync(
    mut only_ones_realm: ir::FlatRealm,
    coln_def: ColnDef,
) {
    only_ones_realm.tables[0].table.primary_key = Some(vec![0]);
    only_ones_realm.rules.clear();
    let target = Bouncer::try_new(only_ones_realm.clone(), coln_def.clone())
        .expect("bouncer with a primary key");
    let table = ir::Path::from("t");

    let mut tx = target.begin_write();
    tx.add(&table, vec![1i32]).expect("initial row");
    tx.commit().expect("initial commit");
    let before = target.begin_read().scan_table(&table).expect("table");

    let mut tx = target.begin_write();
    tx.add(&table, vec![1i32]).expect("duplicate row");
    assert!(matches!(
        tx.commit(),
        Err(BouncerError::StoreError(StoreError::Validation(
            ValidationError::DuplicatePrimaryKey
        )))
    ));
    assert_eq!(
        target.begin_read().scan_table(&table).expect("table"),
        before
    );

    // Even an empty delivery must not retry the aborted local transaction.
    assert!(
        target
            .begin_import()
            .apply_chunk_bytes([])
            .expect("empty sync")
            .is_empty()
    );
    let incoming = plain_commits(&only_ones_realm, coln_def, &[2]);
    target
        .begin_import()
        .apply_chunk_bytes(incoming.into_iter().map(|chunk| chunk.bytes))
        .expect("valid sync after local failure");
    let rows = target.begin_read().scan_table(&table).expect("table");
    assert_eq!(rows.len(), 2);
    assert!(rows.contains(&before[0]));
    assert!(rows.iter().any(|row| row[1] == PublicScalarValue::I32(2)));
}

#[rstest]
fn sync_hard_rejection_preserves_earlier_commits_and_blocks_descendants(
    only_ones_realm: ir::FlatRealm,
    coln_def: ColnDef,
    only_ones: Bouncer,
) {
    let chunks = plain_commits(&only_ones_realm, coln_def, &[1, 2, 1]);
    let root = only_ones.begin_read().fragments_after(&[])[0].hash;
    let table = ir::Path::from("t");

    assert!(matches!(
        only_ones.begin_import().apply_chunk_bytes(chunks.iter().map(|chunk| chunk.bytes.clone())),
        Err(BouncerError::Law(violations))
            if !violations.is_empty()
    ));
    let rows = only_ones.begin_read().scan_table(&table).expect("table");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0][1], PublicScalarValue::I32(1));
    let applied = only_ones.begin_read().fragments_after(&[root]);
    assert_eq!(applied.len(), 1);
    assert_eq!(applied[0].hash, chunks[0].hash);

    // The rejected commit is discarded, and its descendant remains blocked.
    assert!(
        only_ones
            .begin_import()
            .apply_chunk_bytes([])
            .expect("retry pending")
            .is_empty()
    );
    assert_eq!(
        only_ones.begin_read().scan_table(&table).expect("table"),
        rows
    );

    let mut tx = only_ones.begin_write();
    tx.add(&table, vec![1i32]).expect("valid local row");
    let local = tx.commit().expect("both engines recovered after rejection");
    assert_eq!(
        only_ones
            .begin_read()
            .scan_table(&table)
            .expect("table")
            .len(),
        2
    );
    let added = only_ones.begin_read().fragments_after(&[chunks[0].hash]);
    assert_eq!(added.len(), 1);
    assert_eq!(added[0].hash, local.cmt_hash());
    assert_eq!(added[0].parents, vec![chunks[0].hash]);
}

#[rstest]
fn sync_soft_violation_reports_the_violation_and_applies_later_commits(
    mut only_ones_realm: ir::FlatRealm,
    coln_def: ColnDef,
) {
    only_ones_realm.rules[0].rule.rule_variant = ir::RuleVariant::Monitored;
    let chunks = plain_commits(&only_ones_realm, coln_def.clone(), &[2, 1]);
    let target = Bouncer::try_new(only_ones_realm, coln_def).expect("monitored realm");
    let root = target.begin_read().fragments_after(&[])[0].hash;

    let reports = target
        .begin_import()
        .apply_chunk_bytes(chunks.iter().map(|chunk| chunk.bytes.clone()))
        .expect("soft violation permits both commits");
    assert_eq!(reports.len(), 2);
    let violations = reports[0].iter().collect::<Vec<_>>();
    assert_eq!(violations.len(), 1);
    assert_eq!(violations[0].for_entity(), &ir::Path::from("only_ones"));
    assert_eq!(violations[0].delta().len(), 1);
    assert_eq!(violations[0].delta()[0].zweight(), 1);
    assert!(reports[1].is_empty());
    let mut values = target
        .begin_read()
        .scan_table(&ir::Path::from("t"))
        .expect("table")
        .into_iter()
        .map(|row| match row[1] {
            PublicScalarValue::I32(value) => value,
            ref other => panic!("expected integer, got {other:?}"),
        })
        .collect::<Vec<_>>();
    values.sort();
    assert_eq!(values, vec![1, 2]);
    let hashes = target
        .begin_read()
        .fragments_after(&[root])
        .into_iter()
        .map(|chunk| chunk.hash)
        .collect::<Vec<_>>();
    assert_eq!(hashes, vec![chunks[0].hash, chunks[1].hash]);

    assert!(
        target
            .begin_import()
            .apply_chunk_bytes(chunks.into_iter().map(|chunk| chunk.bytes))
            .expect("repeated delivery")
            .is_empty()
    );
}

#[rstest]
#[case::abort(true)]
#[case::drop(false)]
fn discarded_write_does_not_apply_or_validate_queued_rows(only_ones: Bouncer, #[case] abort: bool) {
    let table = ir::Path::from("t");
    let heads = only_ones.begin_read().heads();
    let mut tx = only_ones.begin_write();
    tx.add(&table, vec![2i32]).expect("queue violating row");
    assert!(tx.scan_table(&table).expect("table").is_empty());
    if abort {
        tx.abort();
    } else {
        drop(tx);
    }
    assert_eq!(only_ones.begin_read().heads(), heads);
    assert!(
        only_ones
            .begin_read()
            .scan_table(&table)
            .expect("table")
            .is_empty()
    );

    let mut tx = only_ones.begin_write();
    let id = tx.add(&table, vec![1i32]).expect("valid row");
    let result = tx.commit().expect("commit after discarded write");
    let read = only_ones.begin_read();
    let public = read.promote_one(id, result.cmt_hash());
    let row = read.row_by_id(&table, &public).expect("public row lookup");
    assert_eq!(row[1], PublicScalarValue::I32(1));
    assert_eq!(read.promote([id], result.cmt_hash()), vec![public]);
    assert_eq!(read.canonical_row_id(&public), Some(public));
    assert_eq!(read.coln_def().realm, "OnlyOnes");
    assert!(serde_json::from_str::<ir::FlatRealm>(&read.json_ir()).is_ok());
    assert!(
        read.row_by_id(&ir::Path::from("missing"), &public)
            .is_none()
    );
}

/// Only a ground table takes inserted rows: a law's violations are derived,
/// and an unknown name has no schema at all.
#[rstest]
fn only_an_insertable_table_takes_added_rows(only_ones: Bouncer) {
    let mut tx = only_ones.begin_write();
    for table in ["only_ones", "missing"].map(ir::Path::from) {
        assert!(tx.schemas().insertable(&table).is_none());
        assert!(matches!(
            tx.add(&table, vec![1i32]),
            Err(BouncerError::UserError(UserError::NotInsertable(path))) if path == table
        ));
    }
    let table = ir::Path::from("t");
    assert!(tx.schemas().insertable(&table).is_some());
    tx.add(&table, vec![1i32]).expect("t is insertable");
}

/// Without the incremental engine, coln-query cannot apply a transaction yet.
/// The bouncer reports that as an error, and the table and the commit history
/// stay as they were. Run with `cargo test -p coln-bouncer --no-default-features
/// --features native --lib without_incremental`, and select no other package:
/// coln-query's own tests turn `incremental` back on.
#[cfg(not(feature = "incremental"))]
mod without_incremental {
    use coln_query::api::error::ColnQueryError;

    use super::*;

    #[rstest]
    fn without_incremental_a_local_write_is_refused(only_ones: Bouncer) {
        let table = ir::Path::from("t");
        let root = only_ones.begin_read().fragments_after(&[])[0].hash;
        // A second time, to show that the first left no transaction open.
        for _ in 0..2 {
            let mut tx = only_ones.begin_write();
            tx.add(&table, vec![1i32]).expect("add row");
            assert!(matches!(
                tx.commit(),
                Err(BouncerError::QueryError(ColnQueryError::BatchUnavailable))
            ));
        }
        let read = only_ones.begin_read();
        assert!(read.scan_table(&table).expect("table").is_empty());
        assert!(read.fragments_after(&[root]).is_empty());
    }

    #[rstest]
    fn without_incremental_an_import_is_refused(
        only_ones_realm: ir::FlatRealm,
        coln_def: ColnDef,
        only_ones: Bouncer,
    ) {
        let table = ir::Path::from("t");
        let root = only_ones.begin_read().fragments_after(&[])[0].hash;
        let incoming = plain_commits(&only_ones_realm, coln_def, &[1]);
        assert!(matches!(
            only_ones
                .begin_import()
                .apply_chunk_bytes(incoming.into_iter().map(|chunk| chunk.bytes)),
            Err(BouncerError::QueryError(ColnQueryError::BatchUnavailable))
        ));
        let read = only_ones.begin_read();
        assert!(read.scan_table(&table).expect("table").is_empty());
        assert!(read.fragments_after(&[root]).is_empty());
    }
}
