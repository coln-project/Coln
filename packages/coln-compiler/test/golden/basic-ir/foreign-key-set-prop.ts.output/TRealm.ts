import type * as Runtime from "@coln-project/interface";

export function createRealm(runtime: typeof Runtime) {
  return class TRealm {
    root: {
      V: Runtime.MutableSet<Runtime.RowId<"root.V">>,
      E: (a: Runtime.RowId<"root.V">) => Runtime.MutableProp
    };

    constructor(mbouncer: Runtime.ManagedBouncer) {
      this.root = {
        V: (new runtime.InductiveViewSet(mbouncer, "root.V", [])),
        E: (a: Runtime.RowId<"root.V">) => {
          return (new runtime.ViewProp(mbouncer, "root.E", [a]));
        }
      };
    }
  };
}