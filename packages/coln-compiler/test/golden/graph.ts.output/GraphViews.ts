import schema from "./GraphViews.json";
export {schema};
import * as runtime from "@coln-project/runtime";
import * as Graph from "./Graph.ts";

export class View {
  root: Graph.View;

  constructor(store: runtime.StoreHandle) {
    this.root = {
      V: (new runtime.RowIdSet.View(store, "GraphViews.V", [])),
      E: (a: runtime.Value) => {
        return (b: runtime.Value) => {
          return (new runtime.RowIdSet.View(store, "GraphViews.E", [a, b]));
        };
      }
    };
  }
}

export class Transaction extends View {
  root: Graph.Transaction;

  constructor(
    store: runtime.StoreHandle,
    transaction: runtime.TransactionHandle
  ) {
    super(store);
    this.root = {
      V: (new runtime.RowIdSet.Transaction(
        store,
        "GraphViews.V",
        [],
        transaction
      )),
      E: (a: runtime.Value) => {
        return (b: runtime.Value) => {
          return (new runtime.RowIdSet.Transaction(
            store,
            "GraphViews.E",
            [a, b],
            transaction
          ));
        };
      }
    };
  }
}