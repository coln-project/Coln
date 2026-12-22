import type * as Runtime from "@coln-project/interface";

export function createRealm(runtime: typeof Runtime) {
  return class TRealm {
    root: {
      X: Runtime.MutableSet<Runtime.RowId<"root.X">>,
      Y: Runtime.MutableSet<Runtime.RowId<"root.Y">>,
      R: (a: Runtime.RowId<"root.X">) => (b: Runtime.RowId<"root.Y">) => Runtime.MutableSet<Runtime.RowId<"root.R">>,
      slices: (x: Runtime.RowId<"root.X">) => (y: Runtime.RowId<"root.Y">) => (a: {
        entry: Runtime.RowId<"root.R">
      }) => Runtime.MutableSet<Runtime.RowId<"root.slices">>
    };

    constructor(mbouncer: Runtime.ManagedBouncer) {
      this.root = {
        X: (new runtime.InductiveViewSet(mbouncer, "root.X", [])),
        Y: (new runtime.InductiveViewSet(mbouncer, "root.Y", [])),
        R: (a: Runtime.RowId<"root.X">) => {
          return (b: Runtime.RowId<"root.Y">) => {
            return (new runtime.InductiveViewSet(mbouncer, "root.R", [a, b]));
          };
        },
        slices: (x: Runtime.RowId<"root.X">) => {
          return (y: Runtime.RowId<"root.Y">) => {
            return (a: { entry: Runtime.RowId<"root.R"> }) => {
              return (new runtime.InductiveViewSet(
                mbouncer,
                "root.slices",
                [x, y, a.entry]
              ));
            };
          };
        }
      };
    }
  };
}