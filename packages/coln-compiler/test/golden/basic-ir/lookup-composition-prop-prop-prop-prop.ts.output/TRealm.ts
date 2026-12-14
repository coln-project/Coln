import type * as Runtime from "@coln-project/interface";

export function createRealm(runtime: typeof Runtime) {
  return class TRealm {
    root: {
      A: Runtime.MutableProp,
      B: Runtime.MutableProp,
      C: Runtime.MutableProp,
      E: (a: null) => Runtime.MutableProp,
      first: (a: null) => Runtime.Ref<null>,
      second: (a: null) => Runtime.Ref<null>,
      edge: (x: null) => Runtime.Ref<null>
    };

    constructor(mbouncer: Runtime.ManagedBouncer) {
      this.root = {
        A: (new runtime.ViewProp(mbouncer, "root.A", [])),
        B: (new runtime.ViewProp(mbouncer, "root.B", [])),
        C: (new runtime.ViewProp(mbouncer, "root.C", [])),
        E: (a: null) => {
          return (new runtime.ViewProp(mbouncer, "root.E", []));
        },
        first: (a: null) => {
          return (new runtime.ConstRef(null));
        },
        second: (a: null) => {
          return (new runtime.ConstRef(null));
        },
        edge: (x: null) => {
          return (new runtime.ConstRef(null));
        }
      };
    }
  };
}