import type * as Runtime from "@coln-project/interface";

export function createRealm(runtime: typeof Runtime) {
  return class TRealm {
    root: {
      A: Runtime.MutableProp,
      B: (a: null) => Runtime.MutableSet<Runtime.RowId<"root.B">>,
      E: (x: null) => (a: Runtime.RowId<"root.B">) => Runtime.MutableSet<Runtime.RowId<"root.E">>,
      next: (x: null) => Runtime.Ref<Runtime.RowId<"root.B">>,
      nextedge: (x: null) => Runtime.Ref<Runtime.RowId<"root.E">>
    };

    constructor(mbouncer: Runtime.ManagedBouncer) {
      this.root = {
        A: (new runtime.ViewProp(mbouncer, "root.A", [])),
        B: (a: null) => {
          return (new runtime.InductiveViewSet(mbouncer, "root.B", []));
        },
        E: (x: null) => {
          return (a: Runtime.RowId<"root.B">) => {
            return (new runtime.InductiveViewSet(mbouncer, "root.E", [a]));
          };
        },
        next: (x: null) => {
          return (new runtime.BaseTableRef(
            mbouncer,
            "root.next",
            [],
            [0, 1],
            {
              flatten: (a: Runtime.RowId<"root.B">) => {
                return [a];
              },
              reconstruct: (result: Runtime.PublicTuple) => {
                return (new runtime.RowId(
                  { type: "Existing", value: result[0] as Runtime.PublicRowId },
                  "root.B"
                ));
              }
            }
          ));
        },
        nextedge: (x: null) => {
          return (new runtime.BaseTableRef(
            mbouncer,
            "root.nextedge",
            [],
            [0, 1],
            {
              flatten: (a: Runtime.RowId<"root.E">) => {
                return [a];
              },
              reconstruct: (result: Runtime.PublicTuple) => {
                return (new runtime.RowId(
                  { type: "Existing", value: result[0] as Runtime.PublicRowId },
                  "root.E"
                ));
              }
            }
          ));
        }
      };
    }
  };
}