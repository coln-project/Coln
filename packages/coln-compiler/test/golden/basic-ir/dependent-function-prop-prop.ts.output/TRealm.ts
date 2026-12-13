import type * as Runtime from "@coln-project/interface";

export function createRealm(runtime: typeof Runtime) {
  return class TRealm {
    root: {
      A: Runtime.MutableProp,
      B: (a: null) => Runtime.MutableProp,
      f: (a: null) => Runtime.Ref<null>
    };

    constructor(mbouncer: Runtime.ManagedBouncer) {
      this.root = {
        A: (new runtime.ViewProp(mbouncer, "root.A", [])),
        B: (a: null) => {
          return (new runtime.ViewProp(mbouncer, "root.B", []));
        },
        f: (a: null) => {
          return (new runtime.ConstRef(null));
        }
      };
    }
  };
}