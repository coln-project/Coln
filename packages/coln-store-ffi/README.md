# coln-store-ffi

A C ABI for coln-store, built as a static library. The declarations are in
`include/coln_store.h`.

## Building and Linking

```sh
cargo build --release -p coln-store-ffi
cc -Ipackages/coln-store-ffi/include your_program.c \
   target/release/libcoln_store_ffi.a -lpthread -ldl -lm
```

`examples/smoke.c` is a complete caller. It builds `f(f)` in a memoized table,
commits, adds the same term again in a second transaction, and checks that both
transactions return the same ids.

## Creating a Store

`coln_store_new_from_ir_json` takes a `FlatRealm` serialised as JSON, the same
IR the REPL loads with `.load`. Tables whose entity variant is
`{"tag": "view", "materialization": "memoized"}` are hash-consed: adding a row
equal to a committed row, or to a row staged earlier in the same transaction,
returns the existing id. Other tables always add a new row.

## Row Ids

Row ids are `uint64_t` handles:

- a committed id has bit 63 clear and holds the store's packed id
  (`commit_idx << 32 | counter`);
- a pending id has bit 63 set, a 31-bit transaction epoch in bits 32 to 62, and
  the pending counter in the low 32 bits.

A pending id is only valid in the transaction that created it. Pass the pending
ids you want to keep to `coln_txn_commit`, which rewrites them in place to
committed ids. Using a pending id from another transaction is rejected with an
error. Committed ids passed to `coln_txn_commit` are canonicalised.

Committed handles are stable for the lifetime of the store in one process. They
are not stable across encoding and decoding the store, because commit indexes
are assigned when commits are applied.

## Transactions

- One write transaction can be open per store at a time.
- Every transaction must be committed or aborted before its store is freed.
- `coln_txn_commit` returns `COLN_EMPTY_COMMIT` when the transaction staged no
  rows, which happens when every added row already existed. Nothing is
  committed, and this is not an error.
- On `COLN_ERROR`, the transaction is rolled back and the ids passed in are left
  unchanged.

## Exporting Tables

`coln_store_export_tsv` writes every table to `<dir>/<table>.tsv`. Each line is
a row: its id handle, then its columns, separated by tabs. Ids are decimal
handles, and strings escape backslash, tab, newline, and carriage return as
`\\`, `\t`, `\n`, and `\r`.

## Errors and Threads

Functions report failure through their return value and record a message
readable with `coln_last_error()`. Panics inside coln-store are caught at the
boundary and reported the same way. Handles are not thread-safe.

## Values

Cells are `ColnValue`s with one of three kinds, matching the column types a Coln
schema can declare: `COLN_VALUE_ID`, `COLN_VALUE_I32`, and `COLN_VALUE_STR`
(UTF-8, not necessarily NUL-terminated).
