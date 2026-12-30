import type * as Runtime from "@coln-project/interface";

export function createRealm(runtime: typeof Runtime) {
  return class T {
    root: { model: { X: Runtime.MutableSet<Runtime.RowId<"root.model.X">> } };

    constructor(mbouncer: Runtime.ManagedBouncer) {
      this.root = {
        model: { X: (new runtime.BaseSet(mbouncer, "root.model.X", [])) }
      };
    }
  };
}