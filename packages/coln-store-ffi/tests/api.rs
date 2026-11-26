// SPDX-FileCopyrightText: 2026 Coln contributors
//
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Drives the exported C functions the way a foreign caller would.

use std::ffi::CStr;

use coln_flir_rs::ir::{
    BuiltinTy, ColType, ColumnEntry, EntityVariant, FlatRealm, Materialization, Path, Schema,
    TableEntry,
};
use coln_store::store::Store;
use coln_store_ffi::*;

const PENDING_BIT: u64 = 1 << 63;

/// Memoized `Const(name)` and `App(fn, arg)`, and an ordinary `Decl(name, root)`.
/// `App.fn` points at `App` rows too: the store does not check id column targets.
fn realm_json() -> String {
    let str_col = |name: &str| ColumnEntry {
        path: Path::from(name),
        col_type: ColType::BuiltinTy {
            builtin_ty: BuiltinTy::BuiltinStr,
        },
    };
    let id_col = |name: &str| ColumnEntry {
        path: Path::from(name),
        col_type: ColType::RowId {
            path: Path::from("Const"),
        },
    };
    let memoized = EntityVariant::View {
        materialization: Materialization::Memoized,
    };
    let table = |path: &str, entity_variant: EntityVariant, columns| TableEntry {
        path: Path::from(path),
        table: Schema {
            entity_variant,
            columns,
            primary_key: None,
        },
    };
    let realm = FlatRealm {
        tables: vec![
            table("Const", memoized.clone(), vec![str_col("name")]),
            table("App", memoized, vec![id_col("fn"), id_col("arg")]),
            table(
                "Decl",
                EntityVariant::Table,
                vec![str_col("name"), id_col("root")],
            ),
        ],
        definitions: Vec::new(),
        rules: Vec::new(),
    };
    serde_json::to_string(&realm).expect("serialise realm")
}

struct Fixture {
    store: *mut ColnStore,
    konst: u32,
    app: u32,
    decl: u32,
}

impl Fixture {
    fn new() -> Self {
        let json = realm_json();
        let store = unsafe { coln_store_new_from_ir_json(json.as_ptr().cast(), json.len()) };
        assert!(!store.is_null(), "{}", last_error());
        let table = |name: &str| {
            let idx = unsafe { coln_store_table(store, name.as_ptr().cast(), name.len()) };
            assert!(idx >= 0, "{}", last_error());
            idx as u32
        };
        Fixture {
            konst: table("Const"),
            app: table("App"),
            decl: table("Decl"),
            store,
        }
    }

    fn begin(&self) -> *mut ColnTxn {
        let txn = unsafe { coln_txn_begin(self.store) };
        assert!(!txn.is_null(), "{}", last_error());
        txn
    }

    fn rows(&self, table: u32) -> i64 {
        unsafe { coln_store_row_count(self.store, table) }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        unsafe { coln_store_free(self.store) };
    }
}

fn last_error() -> String {
    unsafe { CStr::from_ptr(coln_last_error()) }
        .to_string_lossy()
        .into_owned()
}

fn s(value: &str) -> ColnValue {
    ColnValue {
        kind: COLN_VALUE_STR,
        i32: 0,
        id: 0,
        str: value.as_ptr().cast(),
        str_len: value.len(),
    }
}

fn id(handle: u64) -> ColnValue {
    ColnValue {
        kind: COLN_VALUE_ID,
        i32: 0,
        id: handle,
        str: std::ptr::null(),
        str_len: 0,
    }
}

fn add(txn: *mut ColnTxn, table: u32, values: &[ColnValue]) -> Result<u64, String> {
    let mut out = 0;
    let status = unsafe { coln_txn_add(txn, table, values.as_ptr(), values.len(), &mut out) };
    if status == COLN_OK {
        Ok(out)
    } else {
        Err(last_error())
    }
}

fn commit(txn: *mut ColnTxn, ids: &mut [u64]) -> (i32, [u8; COLN_HASH_SIZE]) {
    let mut hash = [0xffu8; COLN_HASH_SIZE];
    let status = unsafe { coln_txn_commit(txn, ids.as_mut_ptr(), ids.len(), hash.as_mut_ptr()) };
    (status, hash)
}

#[test]
fn equal_rows_share_ids_and_commit_promotes_cached_ids() {
    let fx = Fixture::new();
    let txn = fx.begin();
    let f = add(txn, fx.konst, &[s("f")]).unwrap();
    assert_eq!(
        add(txn, fx.konst, &[s("f")]).unwrap(),
        f,
        "staged row reused"
    );
    let a = add(txn, fx.konst, &[s("a")]).unwrap();
    let fa = add(txn, fx.app, &[id(f), id(a)]).unwrap();
    let faa = add(txn, fx.app, &[id(fa), id(a)]).unwrap();
    assert_ne!(fa, faa);
    let d1 = add(txn, fx.decl, &[s("thm"), id(faa)]).unwrap();
    let d2 = add(txn, fx.decl, &[s("thm"), id(faa)]).unwrap();
    assert_ne!(d1, d2, "ordinary tables are not hash-consed");
    for handle in [f, a, fa, faa] {
        assert_ne!(handle & PENDING_BIT, 0, "new rows are pending");
    }

    let mut cache = [f, a, fa, faa];
    let (status, hash) = commit(txn, &mut cache);
    assert_eq!(status, COLN_OK, "{}", last_error());
    assert_ne!(hash, [0; COLN_HASH_SIZE]);
    assert!(cache.iter().all(|h| h & PENDING_BIT == 0), "{cache:x?}");
    assert_eq!(
        (fx.rows(fx.konst), fx.rows(fx.app), fx.rows(fx.decl)),
        (2, 2, 2)
    );

    // A new transaction with an empty client cache finds every row again.
    let txn = fx.begin();
    let f2 = add(txn, fx.konst, &[s("f")]).unwrap();
    let a2 = add(txn, fx.konst, &[s("a")]).unwrap();
    let fa2 = add(txn, fx.app, &[id(f2), id(a2)]).unwrap();
    let faa2 = add(txn, fx.app, &[id(fa2), id(a2)]).unwrap();
    assert_eq!([f2, a2, fa2, faa2], cache);
    let mut ids = [f2, faa2];
    let (status, hash) = commit(txn, &mut ids);
    assert_eq!(status, COLN_EMPTY_COMMIT, "{}", last_error());
    assert_eq!(hash, [0; COLN_HASH_SIZE]);
    assert_eq!(ids, [cache[0], cache[3]], "committed ids pass through");
    assert_eq!(fx.rows(fx.app), 2);
}

#[test]
fn pending_id_from_an_earlier_transaction_is_rejected() {
    let fx = Fixture::new();
    let txn = fx.begin();
    let x = add(txn, fx.konst, &[s("x")]).unwrap();
    // The client forgets to promote `x` at commit.
    assert_eq!(commit(txn, &mut []).0, COLN_OK, "{}", last_error());

    let txn = fx.begin();
    let y = add(txn, fx.konst, &[s("y")]).unwrap();
    assert_eq!(y & 0xffff_ffff, x & 0xffff_ffff, "same pending counter");
    let err = add(txn, fx.app, &[id(x), id(x)]).unwrap_err();
    assert!(err.contains("pending row id from transaction 0"), "{err}");
    assert_eq!(commit(txn, &mut [x]).0, COLN_ERROR);
    assert!(last_error().contains("pending row id"), "{}", last_error());
    assert_eq!(fx.rows(fx.konst), 1, "failed commit rolled back");
}

#[test]
fn only_one_transaction_at_a_time() {
    let fx = Fixture::new();
    let txn = fx.begin();
    assert!(unsafe { coln_txn_begin(fx.store) }.is_null());
    assert!(last_error().contains("already has an open transaction"));
    unsafe { coln_txn_abort(txn) };
    let txn = fx.begin();
    unsafe { coln_txn_abort(txn) };
}

#[test]
fn errors_are_reported() {
    let fx = Fixture::new();
    let bad = "Nope";
    assert_eq!(
        unsafe { coln_store_table(fx.store, bad.as_ptr().cast(), bad.len()) },
        -1
    );
    assert!(last_error().contains("unknown table Nope"));
    assert_eq!(unsafe { coln_store_row_count(fx.store, 99) }, -1);

    let json = "{not json";
    assert!(unsafe { coln_store_new_from_ir_json(json.as_ptr().cast(), json.len()) }.is_null());
    assert!(last_error().contains("invalid IR JSON"));

    let txn = fx.begin();
    assert!(
        add(txn, 99, &[])
            .unwrap_err()
            .contains("unknown table index 99")
    );
    let invalid_utf8 = [0xffu8, 0xfe];
    let cell = ColnValue {
        kind: COLN_VALUE_STR,
        i32: 0,
        id: 0,
        str: invalid_utf8.as_ptr().cast(),
        str_len: invalid_utf8.len(),
    };
    assert!(
        add(txn, fx.konst, &[cell])
            .unwrap_err()
            .contains("not UTF-8")
    );
    assert!(
        !add(txn, fx.konst, &[s("a"), s("b")])
            .unwrap_err()
            .is_empty()
    );
    assert!(
        add(txn, fx.konst, &[id(0x1234)]).is_err(),
        "unknown committed id"
    );
    unsafe { coln_txn_abort(txn) };
}

#[test]
fn encoded_store_round_trips() {
    let fx = Fixture::new();
    let txn = fx.begin();
    let f = add(txn, fx.konst, &[s("f")]).unwrap();
    add(txn, fx.app, &[id(f), id(f)]).unwrap();
    assert_eq!(commit(txn, &mut []).0, COLN_OK);

    let path = std::env::temp_dir().join(format!("coln-store-ffi-{}.bin", std::process::id()));
    let path_str = path.to_str().unwrap();
    let status =
        unsafe { coln_store_encode_to_file(fx.store, path_str.as_ptr().cast(), path_str.len()) };
    assert_eq!(status, COLN_OK, "{}", last_error());
    let bytes = std::fs::read(&path).unwrap();
    std::fs::remove_file(&path).unwrap();

    let (_, commits) = Store::decode(&bytes).expect("decode encoded store");
    assert_eq!(commits.len(), 1, "one data commit after the root");
}

#[test]
fn tables_export_as_tsv() {
    let fx = Fixture::new();
    let txn = fx.begin();
    let f = add(txn, fx.konst, &[s("f\tg\n\\")]).unwrap();
    add(txn, fx.app, &[id(f), id(f)]).unwrap();
    let mut ids = [f];
    assert_eq!(commit(txn, &mut ids).0, COLN_OK);

    let dir = std::env::temp_dir().join(format!("coln-store-ffi-tsv-{}", std::process::id()));
    let dir_str = dir.to_str().unwrap();
    let status = unsafe { coln_store_export_tsv(fx.store, dir_str.as_ptr().cast(), dir_str.len()) };
    assert_eq!(status, COLN_OK, "{}", last_error());
    let read = |table: &str| std::fs::read_to_string(dir.join(format!("{table}.tsv"))).unwrap();
    let (konst, app, decl) = (read("Const"), read("App"), read("Decl"));
    std::fs::remove_dir_all(&dir).unwrap();

    assert_eq!(konst, format!("{}\tf\\tg\\n\\\\\n", ids[0]));
    let app_cells: Vec<&str> = app.trim_end().split('\t').collect();
    assert_eq!(app_cells[1..], [ids[0].to_string(), ids[0].to_string()]);
    assert_eq!(decl, "", "empty tables export as empty files");
}
