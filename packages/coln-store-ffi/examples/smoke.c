/*
 * SPDX-FileCopyrightText: 2026 Coln contributors
 *
 * SPDX-License-Identifier: Apache-2.0 OR MIT
 *
 * Minimal C caller: builds f(f) in a memoized table, commits, re-adds it in a
 * second transaction, and checks the ids match. See README.md for build steps.
 */
#include <stdio.h>
#include <string.h>

#include "coln_store.h"

static const char *REALM =
    "{\"entities\":["
    "{\"path\":\"Const\",\"value\":{\"entityVariant\":{\"tag\":\"view\",\"materialization\":\"memoized\"},"
    "\"columns\":[{\"path\":\"name\",\"type\":{\"tag\":\"builtin\",\"type\":\"builtinString\"}}],\"primaryKey\":null}},"
    "{\"path\":\"App\",\"value\":{\"entityVariant\":{\"tag\":\"view\",\"materialization\":\"memoized\"},"
    "\"columns\":[{\"path\":\"fn\",\"type\":{\"tag\":\"rowId\",\"path\":\"Const\"}},"
    "{\"path\":\"arg\",\"type\":{\"tag\":\"rowId\",\"path\":\"Const\"}}],\"primaryKey\":null}}"
    "],\"definitions\":[],\"rules\":[]}";

static ColnValue str_value(const char *s) {
    ColnValue v = {COLN_VALUE_STR, 0, 0, s, strlen(s)};
    return v;
}

static ColnValue id_value(uint64_t id) {
    ColnValue v = {COLN_VALUE_ID, 0, id, NULL, 0};
    return v;
}

static int fail(const char *what) {
    fprintf(stderr, "%s failed: %s\n", what, coln_last_error());
    return 1;
}

/* Adds Const("f") and App(f, f); writes their ids to ids[0] and ids[1]. */
static int add_term(ColnTxn *txn, uint32_t konst, uint32_t app, uint64_t ids[2]) {
    ColnValue name = str_value("f");
    if (coln_txn_add(txn, konst, &name, 1, &ids[0]) != COLN_OK) return fail("add Const");
    ColnValue args[2] = {id_value(ids[0]), id_value(ids[0])};
    if (coln_txn_add(txn, app, args, 2, &ids[1]) != COLN_OK) return fail("add App");
    return 0;
}

int main(void) {
    ColnStore *store = coln_store_new_from_ir_json(REALM, strlen(REALM));
    if (!store) return fail("store");
    uint32_t konst = (uint32_t)coln_store_table(store, "Const", 5);
    uint32_t app = (uint32_t)coln_store_table(store, "App", 3);

    uint64_t first[2], second[2];
    uint8_t hash[COLN_HASH_SIZE];

    ColnTxn *txn = coln_txn_begin(store);
    if (!txn || add_term(txn, konst, app, first)) return fail("first txn");
    if (coln_txn_commit(txn, first, 2, hash) != COLN_OK) return fail("commit");

    txn = coln_txn_begin(store);
    if (!txn || add_term(txn, konst, app, second)) return fail("second txn");
    int status = coln_txn_commit(txn, NULL, 0, NULL);

    printf("first:  const=%#llx app=%#llx\n", (unsigned long long)first[0],
           (unsigned long long)first[1]);
    printf("second: const=%#llx app=%#llx\n", (unsigned long long)second[0],
           (unsigned long long)second[1]);
    printf("second commit status: %d (1 = empty), rows: Const=%lld App=%lld\n", status,
           (long long)coln_store_row_count(store, konst), (long long)coln_store_row_count(store, app));

    int ok = first[0] == second[0] && first[1] == second[1] && status == COLN_EMPTY_COMMIT;
    coln_store_free(store);
    puts(ok ? "OK" : "MISMATCH");
    return ok ? 0 : 1;
}
