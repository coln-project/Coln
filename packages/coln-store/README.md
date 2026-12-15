# Coln Store

Coln Store is the storage engine for Coln. Roughly it ought to support:

1. Efficient storage and query of data
2. Native version control
3. Concurrency at scale
4. Conflict resolution where appropriate

This repo lets you give the store a compiled Coln theory, load it, and then add
data to its tables.

Example of loading a schema and inserting several related rows. Type `.help`
for the full command list (for example `.load`, `.rules`, `.dump`, `.tables`,
`.open`, `.save`, `add`, and the batch form below).

## Transaction

Rust callers use `Store::begin_read()` for a consistent `ReadTxn` and
`Store::begin_write()` to queue local operations. A `ReadTxn` owns its read lock
and remains usable after the originating `Store` is dropped. Its `read()` method
returns a borrowed `ReadView`; table handles and iterators borrow the protected
data. Dropping the `ReadTxn` releases its lock. Schema changes return
`StoreError::StoreInUse` while transactions still own the store's resources.

A preparing write's `read()`
excludes its queued operations. After `try_commit()`, `read()` returns the same
read interface over tentatively applied data, borrowing the existing write lock
without acquiring another lock. The prepared commit is not yet in the commit
graph; use `prepared_hash()` for its hash.

A pending write can install derived data with `apply_derived_view()` before
`commit()` accepts its base and derived changes and releases the lock. `abort()`
or dropping the pending write rolls both back. Borrowed read views prevent
mutation or completion of the write until they are dropped. Commit batches expose
the same read interface through `read()`.

A **transaction** is a single multi-line statement: `begin transact;` … `commit;`. Each
line inside is an `add` that may bind the new row id to a name (`name = add
TABLE values (...);`). These ids are assigned by the storage layer and can then
be referred to later on. For example, `e1 = add Path.G.E values (g0 v1 v2);`
is referring to `v1` and `v2` as vertex ids previously inserted.
The whole batch is submitted when you end it with `commit;`.

The snippet below loads the `paths` theory, creates two graphs (`g0`, `g1`),
records `g1` as the designated graph for the `Path.G0` and `Path.G1` indices,
adds two vertices on `g0`, and adds one edge between them on `g0`.

After `commit`, inspect what landed with `.dump <table>`. For example,
`.dump Path.Graphs`, `.dump Path.G.V`, or `.dump Path.G.E`, list every
table with its columns and row count with `.tables`, or print all compiled
rules with `.rules`.

```text
coln-store> .load tests/data/Path.json tests/data/path.coln Path
begin transact;
  g0 = add Path.Graphs values ();
  g1 = add Path.Graphs values ();

  i1 = add Path.G0 values (g1);
  i2 = add Path.G1 values (g1);

  v1 = add Path.G.V values (g0);
  v2 = add Path.G.V values (g0);

  e1 = add Path.G.E values (g0 v1 v2);

commit;

.save paths.bin
.open paths.bin

.load tests/data/ExprRealm.json tests/data/expr.coln ExprRealm
begin transact;
    t0 = add ExprRealm.exprs.t values ();
    t1 = add ExprRealm.exprs.t values ();
    t2 = add ExprRealm.exprs.t values ();
    va = add ExprRealm.v0 values ();
    vb = add ExprRealm.v0 values ();

    ta = add ExprRealm.exprs.vars values (va t0);
    tb = add ExprRealm.exprs.vars values (vb t1);

    apb = add ExprRealm.exprs.plus values (t0 t1 t2);

commit;

```

Test the transitive closure computation:

```text
.load ../coln-flir-rs/tests/data/TransitiveClosureRealm.json

begin transact;
    va = add root.V values ();
    vb = add root.V values ();
    vc = add root.V values ();

    e1 = add root.E values (va vb);
    e2 = add root.E values (vb vc);
commit;
```

To get a violation of the law, say (`Path.Hom.V.total`), change the line
`i1 = add Path.G0 values (g1);` to `i1 = add Path.G0 values (g0)` so that we
do not have a morphism between `Path.G0` and `Path.G1`.

## Commits

Commit (`commit/mod.rs`) is a central data structure to Coln Store. It is conceptually
analogous to git commits. Each transaction (as above) will be mapped to a commit
which is internally stored as a node in the commit graph, which is a DAG. A commit
consists of metadata such as the time it was created and any commit messages associated
with it, along with its main body, which is the operations as defined in the transaction.

`CommitGraph` requires one `RootCommit` at construction and stores data commits
separately. `root_commit()` returns the root directly, `get_data()` looks up data
commits, and `iter_topological()` visits data commits only. Membership checks include
the root, and serialization writes the root before the ordered data commits.
`Store::chunks_after()` returns parsed root and data chunks missing from the
supplied heads' ancestry. With no supplied heads, it returns the root first,
followed by all data commits in dependency order.

Commits are currently mainly used in the (de)serialisation of the store. Here is
a breakdown of what happens when the user asks to serialize the store to bytes
(so it can be stored on disk)

1. serialising some meta information like version in a header.
2. serialising commits one by one in topological order, where the first (root) commit
is a special commit that stores the schema and law information. This root commit
is created automatically when we load the theory into a store.
3. all subsequent commits are therefore the children (implicitly) of the
root commit. Root commit (wire/metadata.rs) and normal commit (wire/data.rs)
are serialized differently.
    1. for root commit, we serialize schema and law, plus a bunch of other metadata
    2. for normal commit, we serialize all the metadata including time, commit
    messages, hashes, and commit body. The commit body itself is serialized by
    grouping together all operations on the same table, and applying columnar
    compression using hexane. Scalar wire fields use canonical LEB128 encoding,
    while fixed tags, hashes, raw bytes, and hexane column payloads keep their
    own encodings.

## Test Coverage

This repo uses [`cargo-llvm-cov`](https://github.com/taiki-e/cargo-llvm-cov)
for Rust test coverage.

Install it once:

```sh
cargo install cargo-llvm-cov
```

Generate an HTML coverage report:

```sh
./scripts/coverage.sh
```

The report is written to `coverage/html`. For CI-style output, run:

```sh
cargo llvm-cov --workspace --lcov --output-path lcov.info
```
