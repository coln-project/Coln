import type * as Runtime from "@coln-project/interface";

export function createRealm(runtime: typeof Runtime) {
  return class TRealm {
    root: {
      X: Runtime.MutableProp,
      Y: Runtime.MutableProp,
      next: (a: null) => Runtime.Ref<null>
    };

    constructor(mbouncer: Runtime.ManagedBouncer) {
      this.root = {
        X: (new runtime.ViewProp(mbouncer, "root.X", [])),
        Y: (new runtime.ViewProp(mbouncer, "root.Y", [])),
        next: (a: null) => {
          return (new runtime.ConstRef(null));
        }
      };
    }
  };
}