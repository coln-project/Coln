// SPDX-FileCopyrightText: 2026 Coln contributors
//
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! C ABI for coln-store. The matching declarations are in `include/coln_store.h`.
//!
//! Row ids cross the boundary as a single `u64` handle:
//!
//! - committed row: `commit_idx << 32 | counter`, the store's packed id, with
//!   bit 63 clear;
//! - pending row: bit 63 set, a 31-bit transaction epoch in bits 32..63, and the
//!   pending counter in the low 32 bits.
//!
//! The epoch lets `coln_txn_add` reject a pending id that belongs to another
//! transaction. Pending counters restart at 0 in every transaction, so without
//! it a stale id would silently name an unrelated row.
//!
//! A store allows one open write transaction at a time, and every transaction
//! must be committed or aborted before its store is freed.

use std::cell::RefCell;
use std::ffi::{CString, c_char};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use coln_flir_rs::engine::packed::{PackedRowId, StoreScalarValue, WithRowId};
use coln_flir_rs::engine::schema::ColnDef;
use coln_flir_rs::engine::tx::{PendingRowId, TxRowId, TxScalarValue, TxTuple};
use coln_flir_rs::hash::{CommitHash, HASH_SIZE};
use coln_flir_rs::ir::{self, FlatRealm};
use coln_flir_rs::tuple::PublicScalar;
use coln_store::IdLookup;
use coln_store::store::Store;
use coln_store::store::error::{CommitApplyError, StoreError};
use coln_store::store::txn::{Prepare, ReadTxnable, WriteTxn};

pub const COLN_OK: i32 = 0;
pub const COLN_EMPTY_COMMIT: i32 = 1;
pub const COLN_ERROR: i32 = -1;

pub const COLN_VALUE_ID: u32 = 0;
pub const COLN_VALUE_I32: u32 = 1;
pub const COLN_VALUE_STR: u32 = 2;

pub const COLN_HASH_SIZE: usize = HASH_SIZE;

const PENDING_BIT: u64 = 1 << 63;
const EPOCH_MASK: u32 = 0x7fff_ffff;

/// One cell of a row passed to [`coln_txn_add`]. Only the field selected by
/// `kind` is read.
#[repr(C)]
pub struct ColnValue {
    pub kind: u32,
    pub i32: i32,
    pub id: u64,
    pub str: *const c_char,
    pub str_len: usize,
}

pub struct ColnStore {
    store: Store,
    paths: Arc<[ir::Path]>,
    next_epoch: u32,
    txn_open: AtomicBool,
}

pub struct ColnTxn {
    txn: WriteTxn<Prepare>,
    epoch: u32,
    paths: Arc<[ir::Path]>,
    store: *const ColnStore,
}

enum Handle {
    Existing(PackedRowId),
    Pending { epoch: u32, counter: u32 },
}

fn decode_handle(handle: u64) -> Handle {
    if handle & PENDING_BIT != 0 {
        Handle::Pending {
            epoch: ((handle >> 32) as u32) & EPOCH_MASK,
            counter: handle as u32,
        }
    } else {
        Handle::Existing(PackedRowId {
            commit_idx: (handle >> 32) as u32,
            counter: handle as u32,
        })
    }
}

fn encode_existing(id: PackedRowId) -> Result<u64, String> {
    if id.commit_idx > EPOCH_MASK {
        return Err(format!(
            "commit index {} does not fit in a handle",
            id.commit_idx
        ));
    }
    Ok((u64::from(id.commit_idx) << 32) | u64::from(id.counter))
}

fn encode_pending(epoch: u32, id: PendingRowId) -> u64 {
    PENDING_BIT | (u64::from(epoch & EPOCH_MASK) << 32) | u64::from(id.counter())
}

thread_local! {
    static LAST_ERROR: RefCell<CString> = RefCell::new(CString::default());
}

fn set_last_error(message: &str) {
    let message = CString::new(message.replace('\0', " ")).expect("NUL bytes were replaced");
    LAST_ERROR.with(|slot| *slot.borrow_mut() = message);
}

/// Runs `f`, turning an `Err` or a panic into `on_error` plus a stored message.
fn guard<T>(on_error: T, f: impl FnOnce() -> Result<T, String>) -> T {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(Ok(value)) => {
            set_last_error("");
            value
        }
        Ok(Err(message)) => {
            set_last_error(&message);
            on_error
        }
        Err(panic) => {
            let message = panic
                .downcast_ref::<&str>()
                .map(|s| (*s).to_owned())
                .or_else(|| panic.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "unknown panic".to_owned());
            set_last_error(&format!("panic in coln-store: {message}"));
            on_error
        }
    }
}

unsafe fn str_arg<'a>(ptr: *const c_char, len: usize) -> Result<&'a str, String> {
    if ptr.is_null() {
        return Err("null string argument".to_owned());
    }
    // SAFETY: the caller guarantees `ptr` points to `len` readable bytes.
    let bytes = unsafe { std::slice::from_raw_parts(ptr.cast::<u8>(), len) };
    std::str::from_utf8(bytes).map_err(|e| format!("string is not UTF-8: {e}"))
}

/// Message for the last failed call on this thread, or an empty string after a
/// successful one. Valid until the next `coln_*` call on the same thread.
#[unsafe(no_mangle)]
pub extern "C" fn coln_last_error() -> *const c_char {
    LAST_ERROR.with(|slot| slot.borrow().as_ptr())
}

/// Creates a store from a `FlatRealm` serialised as JSON. Returns null on error.
///
/// # Safety
///
/// `json` must point to `len` readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coln_store_new_from_ir_json(
    json: *const c_char,
    len: usize,
) -> *mut ColnStore {
    guard(std::ptr::null_mut(), || {
        // SAFETY: forwarded from this function's contract.
        let json = unsafe { str_arg(json, len)? };
        let ir: FlatRealm =
            serde_json::from_str(json).map_err(|e| format!("invalid IR JSON: {e}"))?;
        let coln_def = ColnDef {
            theory: String::new(),
            realm: String::new(),
        };
        let store = Store::try_from_ir(&ir, coln_def).map_err(|e| e.to_string())?;
        let paths: Arc<[ir::Path]> = ir.tables.iter().map(|t| t.path.clone()).collect();
        Ok(Box::into_raw(Box::new(ColnStore {
            store,
            paths,
            next_epoch: 0,
            txn_open: AtomicBool::new(false),
        })))
    })
}

/// Frees a store. Null is ignored.
///
/// # Safety
///
/// `store` must come from [`coln_store_new_from_ir_json`], not be freed yet, and
/// have no open transaction.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coln_store_free(store: *mut ColnStore) {
    if !store.is_null() {
        // SAFETY: ownership returns to Rust per the contract above.
        drop(unsafe { Box::from_raw(store) });
    }
}

/// Index of the table at `path`, or -1 if there is none.
///
/// # Safety
///
/// `store` must be a live store and `path` must point to `len` readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coln_store_table(
    store: *const ColnStore,
    path: *const c_char,
    len: usize,
) -> i64 {
    guard(-1, || {
        // SAFETY: forwarded from this function's contract.
        let (store, path) = unsafe { (store_ref(store)?, str_arg(path, len)?) };
        store
            .paths
            .iter()
            .position(|p| p.as_ref() == path)
            .map(|i| i as i64)
            .ok_or_else(|| format!("unknown table {path}"))
    })
}

/// Number of rows currently stored in table `table`, or -1 on error.
///
/// # Safety
///
/// `store` must be a live store.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coln_store_row_count(store: *const ColnStore, table: u32) -> i64 {
    guard(-1, || {
        // SAFETY: forwarded from this function's contract.
        let store = unsafe { store_ref(store)? };
        let read = store.store.begin_read();
        let handle = read
            .table(table as usize)
            .ok_or_else(|| format!("unknown table index {table}"))?;
        Ok(handle.row_count() as i64)
    })
}

/// Writes the encoded store (all commits) to the file at `path`.
///
/// # Safety
///
/// `store` must be a live store and `path` must point to `len` readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coln_store_encode_to_file(
    store: *const ColnStore,
    path: *const c_char,
    len: usize,
) -> i32 {
    guard(COLN_ERROR, || {
        // SAFETY: forwarded from this function's contract.
        let (store, path) = unsafe { (store_ref(store)?, str_arg(path, len)?) };
        let bytes = store.store.encode().map_err(|e| e.to_string())?;
        std::fs::write(path, bytes).map_err(|e| format!("cannot write {path}: {e}"))?;
        Ok(COLN_OK)
    })
}

/// Writes every table to `<dir>/<table>.tsv`, creating `dir` if needed. Each
/// line is a row: its id handle, then its columns, tab-separated. Ids are
/// decimal handles. In strings, backslash, tab, newline, and carriage return
/// are escaped as `\\`, `\t`, `\n`, and `\r`.
///
/// # Safety
///
/// `store` must be a live store and `dir` must point to `len` readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coln_store_export_tsv(
    store: *const ColnStore,
    dir: *const c_char,
    len: usize,
) -> i32 {
    guard(COLN_ERROR, || {
        // SAFETY: forwarded from this function's contract.
        let (store, dir) = unsafe { (store_ref(store)?, str_arg(dir, len)?) };
        let dir = std::path::Path::new(dir);
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        let read = store.store.begin_read();
        for path in store.paths.iter() {
            let rows = read
                .scan_table(path)
                .ok_or_else(|| format!("unknown table {path}"))?;
            let mut out = String::new();
            for row in rows {
                out.push_str(&encode_existing(row.row_id())?.to_string());
                for cell in row.column_values() {
                    out.push('\t');
                    match cell {
                        StoreScalarValue::RowId(id) => {
                            out.push_str(&encode_existing(*id)?.to_string())
                        }
                        StoreScalarValue::I32(v) => out.push_str(&v.to_string()),
                        StoreScalarValue::I64(v) => out.push_str(&v.to_string()),
                        StoreScalarValue::U32(v) => out.push_str(&v.to_string()),
                        StoreScalarValue::U64(v) => out.push_str(&v.to_string()),
                        StoreScalarValue::String(v) => escape_tsv(v, &mut out),
                    }
                }
                out.push('\n');
            }
            let file = dir.join(format!("{path}.tsv"));
            std::fs::write(&file, out)
                .map_err(|e| format!("cannot write {}: {e}", file.display()))?;
        }
        Ok(COLN_OK)
    })
}

fn escape_tsv(value: &str, out: &mut String) {
    for c in value.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c => out.push(c),
        }
    }
}

/// Opens a write transaction. Returns null on error, including when the store
/// already has an open transaction.
///
/// # Safety
///
/// `store` must be a live store that outlives the returned transaction.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coln_txn_begin(store: *mut ColnStore) -> *mut ColnTxn {
    guard(std::ptr::null_mut(), || {
        if store.is_null() {
            return Err("null store".to_owned());
        }
        // SAFETY: non-null and live per the contract; no other `&mut` exists
        // because transactions only hold a shared pointer.
        let store = unsafe { &mut *store };
        if store.txn_open.swap(true, Ordering::AcqRel) {
            return Err("the store already has an open transaction".to_owned());
        }
        let epoch = store.next_epoch;
        store.next_epoch = (store.next_epoch + 1) & EPOCH_MASK;
        let txn = store.store.begin_write();
        Ok(Box::into_raw(Box::new(ColnTxn {
            txn,
            epoch,
            paths: Arc::clone(&store.paths),
            store,
        })))
    })
}

/// Adds a row to table `table` and writes its handle to `out`. For memoized
/// (hash-consed) tables an equal row returns the existing handle, either a
/// committed one or one staged earlier in this transaction.
///
/// # Safety
///
/// `txn` must be a live transaction, `values` must point to `n` readable
/// [`ColnValue`]s, and `out` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coln_txn_add(
    txn: *mut ColnTxn,
    table: u32,
    values: *const ColnValue,
    n: usize,
    out: *mut u64,
) -> i32 {
    guard(COLN_ERROR, || {
        if txn.is_null() || out.is_null() || (values.is_null() && n > 0) {
            return Err("null argument".to_owned());
        }
        // SAFETY: non-null and live per the contract.
        let txn = unsafe { &mut *txn };
        let path = txn
            .paths
            .get(table as usize)
            .ok_or_else(|| format!("unknown table index {table}"))?
            .clone();
        let cells = if n == 0 {
            &[][..]
        } else {
            // SAFETY: `values` points to `n` readable values per the contract.
            unsafe { std::slice::from_raw_parts(values, n) }
        };
        let tuple = cells
            .iter()
            .map(|cell| txn.scalar(cell))
            .collect::<Result<TxTuple, String>>()?;
        let id = txn.txn.add(&path, tuple).map_err(|e| e.to_string())?;
        let handle = match id {
            TxRowId::Pending(pending) => encode_pending(txn.epoch, pending),
            TxRowId::Existing(public) => {
                let packed = txn
                    .txn
                    .read()
                    .id_lookup()
                    .packed(&public)
                    .ok_or("store returned an id it cannot pack")?;
                encode_existing(packed)?
            }
        };
        // SAFETY: `out` is writable per the contract.
        unsafe { out.write(handle) };
        Ok(COLN_OK)
    })
}

/// Commits and frees the transaction. Then rewrites each of the `n` handles in
/// `ids` to its committed, canonical form: pending handles from this
/// transaction become committed handles, and committed handles are
/// canonicalised. The commit hash is written to `out_hash` if it is not null.
///
/// Returns [`COLN_EMPTY_COMMIT`] if the transaction staged no rows; nothing is
/// committed, `out_hash` is zeroed, and `ids` are still canonicalised. On
/// [`COLN_ERROR`] the transaction is rolled back and `ids` are unchanged.
///
/// # Safety
///
/// `txn` must be a live transaction whose store is still live, `ids` must
/// point to `n` writable handles (or be null with `n == 0`), and `out_hash`
/// must be null or point to [`COLN_HASH_SIZE`] writable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coln_txn_commit(
    txn: *mut ColnTxn,
    ids: *mut u64,
    n: usize,
    out_hash: *mut u8,
) -> i32 {
    guard(COLN_ERROR, || {
        if txn.is_null() || (ids.is_null() && n > 0) {
            return Err("null argument".to_owned());
        }
        // SAFETY: ownership returns to Rust per the contract.
        let ColnTxn {
            txn, epoch, store, ..
        } = *unsafe { Box::from_raw(txn) };
        // SAFETY: the store outlives its transactions per the contract.
        let store = unsafe { &*store };
        let _close = CloseTxn(store);
        commit_and_promote(txn, epoch, store, ids, n, out_hash)
    })
}

fn commit_and_promote(
    txn: WriteTxn<Prepare>,
    epoch: u32,
    store: &ColnStore,
    ids: *mut u64,
    n: usize,
    out_hash: *mut u8,
) -> Result<i32, String> {
    let handles = if n == 0 {
        &mut [][..]
    } else {
        // SAFETY: `ids` points to `n` writable handles per the caller's contract.
        unsafe { std::slice::from_raw_parts_mut(ids, n) }
    };
    for &handle in handles.iter() {
        if let Handle::Pending { epoch: e, .. } = decode_handle(handle)
            && e != epoch
        {
            return Err(stale_pending_message(e, epoch));
        }
    }

    let (status, hash) = match txn.try_commit() {
        Ok(pending) => {
            let hash = pending.commit().commit_hash();
            (COLN_OK, Some(hash))
        }
        Err(StoreError::Commit(CommitApplyError::EmptyCommit)) => (COLN_EMPTY_COMMIT, None),
        Err(e) => return Err(e.to_string()),
    };

    let read = store.store.begin_read();
    let lookup = read.id_lookup();
    let tx_ids = handles
        .iter()
        .map(|&handle| match decode_handle(handle) {
            Handle::Pending { counter, .. } => {
                hash.ok_or_else(|| "pending id in a transaction that staged no rows".to_owned())?;
                Ok(TxRowId::Pending(PendingRowId(counter)))
            }
            Handle::Existing(packed) => lookup
                .unpacked(&packed)
                .map(TxRowId::Existing)
                .ok_or_else(|| format!("unknown row id {handle:#x}")),
        })
        .collect::<Result<Vec<_>, String>>()?;
    // The hash only resolves pending ids, which an empty commit cannot have.
    let promoted = read.promote(tx_ids, hash.unwrap_or(CommitHash([0; HASH_SIZE])));
    for (slot, public) in handles.iter_mut().zip(promoted) {
        let packed = lookup
            .packed(&public)
            .ok_or("promoted id is not known to the store")?;
        *slot = encode_existing(packed)?;
    }

    if !out_hash.is_null() {
        let bytes = hash.map(|h| h.0).unwrap_or([0; COLN_HASH_SIZE]);
        // SAFETY: `out_hash` points to COLN_HASH_SIZE writable bytes per the contract.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), out_hash, COLN_HASH_SIZE) };
    }
    Ok(status)
}

/// Discards the transaction's staged rows and frees it. Null is ignored.
///
/// # Safety
///
/// `txn` must be a live transaction whose store is still live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coln_txn_abort(txn: *mut ColnTxn) {
    if txn.is_null() {
        return;
    }
    // SAFETY: ownership returns to Rust per the contract.
    let txn = unsafe { Box::from_raw(txn) };
    // SAFETY: the store outlives its transactions per the contract.
    let _close = CloseTxn(unsafe { &*txn.store });
    drop(txn);
}

/// Marks the store's transaction as closed when dropped, including on panic.
struct CloseTxn<'a>(&'a ColnStore);

impl Drop for CloseTxn<'_> {
    fn drop(&mut self) {
        self.0.txn_open.store(false, Ordering::Release);
    }
}

unsafe fn store_ref<'a>(store: *const ColnStore) -> Result<&'a ColnStore, String> {
    // SAFETY: the caller guarantees a non-null `store` is live.
    unsafe { store.as_ref() }.ok_or_else(|| "null store".to_owned())
}

fn stale_pending_message(found: u32, expected: u32) -> String {
    format!(
        "pending row id from transaction {found} used in transaction {expected}; \
         promote pending ids at commit and do not reuse them afterwards"
    )
}

impl ColnTxn {
    fn scalar(&self, cell: &ColnValue) -> Result<TxScalarValue, String> {
        match cell.kind {
            COLN_VALUE_ID => {
                let id = match decode_handle(cell.id) {
                    Handle::Pending { epoch, counter } => {
                        if epoch != self.epoch {
                            return Err(stale_pending_message(epoch, self.epoch));
                        }
                        TxRowId::Pending(PendingRowId(counter))
                    }
                    Handle::Existing(packed) => self
                        .txn
                        .read()
                        .id_lookup()
                        .unpacked(&packed)
                        .map(TxRowId::Existing)
                        .ok_or_else(|| format!("unknown row id {:#x}", cell.id))?,
                };
                Ok(PublicScalar::RowId(id))
            }
            COLN_VALUE_I32 => Ok(PublicScalar::I32(cell.i32)),
            COLN_VALUE_STR => {
                // SAFETY: the caller of `coln_txn_add` guarantees string cells
                // point to `str_len` readable bytes.
                let s = unsafe { str_arg(cell.str, cell.str_len)? };
                Ok(PublicScalar::String(s.to_owned()))
            }
            other => Err(format!("unknown value kind {other}")),
        }
    }
}
