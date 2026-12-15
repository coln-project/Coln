// SPDX-FileCopyrightText: 2026 Coln contributors
//
// SPDX-License-Identifier: Apache-2.0 OR MIT

import * as native from "../../native/index.js"
import type * as types from "@coln-project/interface"

type NativeRead = native.Bouncer | native.WriteTxn

class NodeRead implements types.BouncerRead {
  constructor(protected reader: NativeRead) {}

  all_proj(where: types.WhereClause, select: number[]): types.PublicTuple[] {
    return JSON.parse(this.reader.allProj(JSON.stringify(where), JSON.stringify(select)))
  }

  all_row_id(where: types.WhereClause): types.PublicRowId[] {
    return JSON.parse(this.reader.allRowId(JSON.stringify(where)))
  }

  one_proj(where: types.WhereClause, select: number[]): types.PublicTuple {
    return JSON.parse(this.reader.oneProj(JSON.stringify(where), JSON.stringify(select)))
  }

  exists(where: types.WhereClause): boolean {
    return this.reader.exists(JSON.stringify(where))
  }

  colnDef(): types.ColnDef {
    return this.reader.colnDef()
  }

  jsonIr(): string {
    return this.reader.jsonIr()
  }

  /** All rows of `table`, or `null` if there is no such table. */
  scan_table(table: types.Path): types.PublicTuple[] | null {
    const rows = this.reader.scanTable(table)
    return rows === null ? null : JSON.parse(rows)
  }
}

/** A write transaction, valid only inside the `NodeBouncer.write` callback. */
export class NodeWriteTxn extends NodeRead implements types.BouncerWriteTxn {
  constructor(private txn: native.WriteTxn) {
    super(txn)
  }

  add(table_name: types.Path, values: types.TxTuple): types.TxRowId {
    return JSON.parse(this.txn.add(table_name, JSON.stringify(values)))
  }
}

/** The native coln-bouncer. Reads outside `write` are implicit read transactions. */
export class NodeBouncer extends NodeRead implements types.Bouncer {
  private constructor(private bouncer: native.Bouncer) {
    super(bouncer)
  }

  /**
   * A fresh bouncer for the realm whose IR is `ir` (as JSON), compiled from
   * the coln source described by `colnDef`.
   */
  static fromIr(ir: string, colnDef: types.ColnDef): NodeBouncer {
    return new NodeBouncer(native.bouncerFromIr(ir, colnDef))
  }

  /**
   * Build a bouncer from scratch out of commits received from another
   * replica. `chunks` must contain exactly one root commit, which carries the
   * realm's IR; the other commits are validated and applied on top of it.
   * Unlike `applyChunkBytes`, if any commit is rejected no bouncer is returned
   * and an error is thrown.
   *
   * Also returns the soft violations of each applied commit, in the order
   * they were applied, as `applyChunkBytes` does.
   */
  static fromCommitBytes(chunks: Uint8Array[]): {
    bouncer: NodeBouncer
    violations: types.PublicViolations[]
  } {
    const res = native.bouncerFromCommitBytes(chunks)
    return { bouncer: new NodeBouncer(res.bouncer), violations: JSON.parse(res.violations) }
  }

  heads(): types.CommitHash[] {
    return JSON.parse(this.bouncer.heads())
  }

  fragmentsAfter(haveHeads: types.CommitHash[]): types.Fragment[] {
    return this.bouncer.fragmentsAfter(JSON.stringify(haveHeads))
  }

  applyChunkBytes(chunks: Uint8Array[]): types.PublicViolations[] {
    return JSON.parse(this.bouncer.applyChunkBytes(chunks))
  }

  /** `Bouncer.write`, whose callback also gets the Node-only `scan_table`. */
  write(f: (txn: NodeWriteTxn) => void): types.CommitResult {
    // napi-rs does not round-trip arbitrary thrown values through native
    // code (e.g. a thrown string), so rethrow the callback's own value.
    let thrown: { value: unknown } | null = null
    let res: string
    try {
      res = this.bouncer.write((txn) => {
        try {
          f(new NodeWriteTxn(txn))
        } catch (value) {
          thrown = { value }
          throw new Error("write callback threw")
        }
      })
    } catch (e) {
      if (thrown !== null) throw (thrown as { value: unknown }).value
      throw e
    }
    return JSON.parse(res)
  }
}
