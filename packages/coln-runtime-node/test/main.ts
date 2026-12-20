// SPDX-FileCopyrightText: 2026 Coln contributors
//
// SPDX-License-Identifier: Apache-2.0 OR MIT

// Tests of the node runtime through `Coln`, against TransitiveClosure.
// Run from `dist/test` after `just test` has generated the realm's IR there.

import { test } from "node:test"
import assert from "node:assert/strict"
import { readFileSync } from "node:fs"
import { NodeBouncer } from "../src/typescript/index.js"
import { Coln, type ColnDef, type CommitHash, type Fragment } from "@coln-project/interface"
import * as runtime from "@coln-project/interface"
import { createRealm } from "./bindings/TransitiveClosure.js"

const ir = readFileSync(new URL("./TransitiveClosure.json", import.meta.url), "utf8")
const colnDef: ColnDef = {
  theory: readFileSync(new URL("../../test/definitions.coln", import.meta.url), "utf8"),
  realm: "TransitiveClosure",
}

const Realm = createRealm(runtime)
type Db = Coln<InstanceType<typeof Realm>>

function fresh(): Db {
  return new Coln(Realm, NodeBouncer.fromIr(ir, colnDef))
}

function bytes(fragments: Fragment[]): Uint8Array[] {
  return fragments.map((f) => f.bytes)
}

/** A new replica built from every commit of `db`, and its soft violations. */
function replicate(db: Db) {
  const { bouncer, violations } = NodeBouncer.fromCommitBytes(bytes(db.fragmentsAfter([])))
  return { replica: new Coln(Realm, bouncer), violations }
}

/** Commit a write that adds one vertex; returns the commit's hash. */
function addVertex(db: Db): CommitHash {
  return db.write(({ root }) => root.graph.V.add()).asPublic().commit
}

/** Heads compared as a set: their order is not part of the contract. */
function assertSameHeads(a: Db, b: Db) {
  assert.deepEqual([...a.heads()].sort(), [...b.heads()].sort())
}

// colnDef and jsonIr

test("colnDef and jsonIr return what the realm was built from", () => {
  const db = fresh()
  assert.deepEqual(db.colnDef(), colnDef)
  assert.deepEqual(JSON.parse(db.jsonIr()), JSON.parse(ir))
})

test("fromIr accepts the output of jsonIr and colnDef", () => {
  const a = fresh()
  const b = new Coln(Realm, NodeBouncer.fromIr(a.jsonIr(), a.colnDef()))
  assert.deepEqual(b.colnDef(), colnDef)
  assert.equal(b.jsonIr(), a.jsonIr())
})

test("colnDef and jsonIr travel with the root commit", () => {
  const a = fresh()
  addVertex(a)
  const { replica: b } = replicate(a)
  assert.deepEqual(b.colnDef(), colnDef)
  assert.equal(b.jsonIr(), a.jsonIr())
})

// heads and fragmentsAfter

test("a fresh realm's only head is its root commit", () => {
  const db = fresh()
  const fragments = db.fragmentsAfter([])
  assert.equal(fragments.length, 1)
  assert.deepEqual(fragments[0].parents, [])
  assert.deepEqual(db.heads(), [fragments[0].hash])
})

test("each write becomes the single head", () => {
  const db = fresh()
  const c1 = addVertex(db)
  assert.deepEqual(db.heads(), [c1])
  const c2 = addVertex(db)
  assert.deepEqual(db.heads(), [c2])
})

test("fragmentsAfter([]) lists every commit, parents first", () => {
  const db = fresh()
  const [root] = db.heads()
  const c1 = addVertex(db)
  const c2 = addVertex(db)
  const fragments = db.fragmentsAfter([])
  assert.deepEqual(fragments.map((f) => f.hash), [root, c1, c2])
  assert.deepEqual(fragments.map((f) => f.parents), [[], [root], [c1]])
  for (const f of fragments) assert.ok(f.bytes instanceof Uint8Array)
})

test("fragmentsAfter skips commits reachable from the given heads", () => {
  const db = fresh()
  const c1 = addVertex(db)
  const c2 = addVertex(db)
  assert.deepEqual(db.fragmentsAfter([c1]).map((f) => f.hash), [c2])
  assert.deepEqual(db.fragmentsAfter(db.heads()), [])
})

// Replication

test("fromCommitBytes rebuilds a replica with the same heads", () => {
  const a = fresh()
  addVertex(a)
  addVertex(a)
  const { replica: b, violations } = replicate(a)
  assertSameHeads(a, b)
  // One report per data commit; this realm monitors no laws.
  assert.deepEqual(violations, [[], []])
})

test("applyChunkBytes catches a replica up", () => {
  const a = fresh()
  const { replica: b } = replicate(a)
  addVertex(a)
  addVertex(a)
  const violations = b.applyChunkBytes(bytes(a.fragmentsAfter(b.heads())))
  assert.deepEqual(violations, [[], []])
  assertSameHeads(a, b)
})

test("applyChunkBytes holds a commit until its parent arrives", () => {
  const a = fresh()
  const { replica: b } = replicate(a)
  const before = b.heads()
  addVertex(a)
  addVertex(a)
  const [parent, child] = a.fragmentsAfter(b.heads())

  assert.deepEqual(b.applyChunkBytes([child.bytes]), [])
  assert.deepEqual(b.heads(), before)

  assert.equal(b.applyChunkBytes([parent.bytes]).length, 2)
  assertSameHeads(a, b)
})

test("concurrent writes on two replicas merge into two heads", () => {
  const a = fresh()
  const { replica: b } = replicate(a)
  const ca = addVertex(a)
  const cb = addVertex(b)

  a.applyChunkBytes(bytes(b.fragmentsAfter(a.heads())))
  b.applyChunkBytes(bytes(a.fragmentsAfter(b.heads())))

  assert.deepEqual([...a.heads()].sort(), [ca, cb].sort())
  assertSameHeads(a, b)
})

test("applyChunkBytes rejects bytes that are not a commit", () => {
  const db = fresh()
  const heads = db.heads()
  assert.throws(() => db.applyChunkBytes([new Uint8Array([1, 2, 3])]))
  assert.deepEqual(db.heads(), heads)
})

// Reads inside a write

// TODO convert to Coln once the bouncer implements all_proj, all_row_id,
// one_proj and exists: read through the realm inside `db.write` (e.g.
// `root.graph.V.values()`) instead of scan_table on the bare bouncer and txn.
test("a write transaction reads committed rows, not its own", () => {
  const bouncer = NodeBouncer.fromIr(ir, colnDef)
  const first = bouncer.write((txn) => {
    txn.add("root.graph.V", [])
  }).row_ids[0]

  bouncer.write((txn) => {
    assert.deepEqual(txn.scan_table("root.graph.V"), [[first]])
    txn.add("root.graph.V", [])
    // The row just added is not visible until the transaction commits.
    assert.deepEqual(txn.scan_table("root.graph.V"), [[first]])
  })

  assert.equal(bouncer.scan_table("root.graph.V")!.length, 2)
})

// writes

test("a realm write commits its rows and returns their ids", () => {
  const db = fresh()
  const [root] = db.heads()

  const [v0, v1, v2] = db.write(({ root: { graph: g } }) => {
    const vs = [g.V.add(), g.V.add(), g.V.add()]
    g.E(vs[0])(vs[1]).add()
    g.E(vs[1])(vs[2]).add()
    return vs
  })

  const [commit] = db.fragmentsAfter([root])
  assert.deepEqual(db.heads(), [commit.hash])
  for (const v of [v0, v1, v2]) assert.equal(v.asPublic().commit, commit.hash)
  assert.equal(new Set([v0, v1, v2].map((v) => v.asPublic().counter)).size, 3)

  // TODO enable when read queries are implemented by coln-batch
  // assert.ok(db.realm.trans_closure.connected(v0)(v2).isTrue())
  // db.realm.down_set(v1).values().map((d) => d.connected)
})
