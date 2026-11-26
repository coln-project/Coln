/*
 * SPDX-FileCopyrightText: 2026 Coln contributors
 *
 * SPDX-License-Identifier: Apache-2.0 OR MIT
 *
 * C ABI for coln-store. Link against the `coln_store_ffi` static library
 * (plus -lpthread -ldl -lm on Linux).
 *
 * Row ids are 64-bit handles. A committed row id has bit 63 clear; a pending
 * row id (valid only inside the transaction that created it) has bit 63 set.
 * Pass pending ids to coln_txn_commit to turn them into committed ids; using a
 * pending id in a later transaction is rejected.
 *
 * Every function that can fail records a message readable with
 * coln_last_error(). A store allows one open write transaction at a time, and
 * every transaction must be committed or aborted before its store is freed.
 * Handles are not thread-safe.
 */
#ifndef COLN_STORE_H
#define COLN_STORE_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#define COLN_OK 0
#define COLN_EMPTY_COMMIT 1
#define COLN_ERROR (-1)

#define COLN_VALUE_ID 0u
#define COLN_VALUE_I32 1u
#define COLN_VALUE_STR 2u

#define COLN_HASH_SIZE 32

#define COLN_ROW_ID_PENDING_BIT (UINT64_C(1) << 63)

typedef struct ColnStore ColnStore;
typedef struct ColnTxn ColnTxn;

/* One cell of a row. Only the field selected by `kind` is read. */
typedef struct ColnValue {
    uint32_t kind;
    int32_t i32;
    uint64_t id;
    const char *str; /* UTF-8, not necessarily NUL-terminated */
    size_t str_len;
} ColnValue;

/* Message for the last failed call on this thread ("" after a success).
 * Valid until the next coln_* call on the same thread. */
const char *coln_last_error(void);

/* Creates a store from a FlatRealm serialised as JSON. NULL on error. */
ColnStore *coln_store_new_from_ir_json(const char *json, size_t len);
void coln_store_free(ColnStore *store);

/* Index of the table at `path`, or -1. */
int64_t coln_store_table(const ColnStore *store, const char *path, size_t len);
/* Rows currently stored in table `table`, or -1. */
int64_t coln_store_row_count(const ColnStore *store, uint32_t table);
/* Writes the encoded store to a file. COLN_OK or COLN_ERROR. */
int32_t coln_store_encode_to_file(const ColnStore *store, const char *path, size_t len);
/* Writes every table to <dir>/<table>.tsv: per row, its id then its columns,
 * tab-separated. Ids are decimal handles; strings escape backslash, tab,
 * newline, and carriage return as \\, \t, \n, \r. COLN_OK or COLN_ERROR. */
int32_t coln_store_export_tsv(const ColnStore *store, const char *dir, size_t len);

/* Opens a write transaction. NULL on error, including when one is open. */
ColnTxn *coln_txn_begin(ColnStore *store);

/* Adds a row and writes its id to `out`. In memoized (hash-consed) tables an
 * equal row returns the existing id, committed or staged earlier in this
 * transaction. COLN_OK or COLN_ERROR. */
int32_t coln_txn_add(ColnTxn *txn, uint32_t table, const ColnValue *values, size_t n,
                     uint64_t *out);

/* Commits and frees the transaction, then rewrites the `n` ids in `ids` to
 * committed, canonical ids. Writes the commit hash to `out_hash` if non-NULL.
 * Returns COLN_EMPTY_COMMIT if no rows were staged (nothing is committed and
 * `out_hash` is zeroed). On COLN_ERROR the transaction is rolled back and
 * `ids` are unchanged. */
int32_t coln_txn_commit(ColnTxn *txn, uint64_t *ids, size_t n, uint8_t *out_hash);

/* Discards the staged rows and frees the transaction. */
void coln_txn_abort(ColnTxn *txn);

#ifdef __cplusplus
}
#endif

#endif /* COLN_STORE_H */
