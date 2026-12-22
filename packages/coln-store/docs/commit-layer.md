# Commit Layer

This note explains the current commit layer implementation. It is intended for
contributors working on `packages/coln-store/src/commit`, not for external users of
the REPL or store API.

## Commit Graph

A `Store` keeps a `CommitGraph`, which is a DAG of commits. The graph starts with
one special root commit. That root commit is created when a theory is loaded into
a store, and its payload stores the theory-derived table schemas, table ids, and
laws.

Normal commits represent transactions. Each transaction records the current graph
heads as its dependencies, so the next commit points back to the commits it builds
on. A commit stores metadata such as dependencies, timestamp, optional message, and
hash references. Its main data is `pending`, the list of operations produced by
the transaction before their temporary row ids are resolved into final row ids.

## Commit Payloads

Root commits and normal commits use different payload formats:

1. The root commit payload, in `commit/wire/root.rs`, is the commit format
   version as LEB128 followed by the theory's IR and definition as JSON. The
   version is stored only here: every commit descends from the root, so the
   root's version says how the whole graph is read. Decoding rejects any other
   version before reading the JSON.
2. A normal commit payload, in `commit/wire/data.rs`, serializes commit metadata
   first, then serializes the commit body.

Across commit payloads and chunk headers, scalar integer fields use strict
LEB128 encoding through `commit/leb128.rs`. Decoders reject overlong encodings so
each integer has a canonical byte representation. Tags remain single raw bytes,
commit hashes remain fixed 32-byte values, and embedded `hexane` columns keep
their own internal encoding.

The normal commit metadata layout is:

```text
[deps_count]
[CommitHash x deps_count]
[author:32 bytes]
[timestamp]
[message_len][message:utf-8]
[other_hash_count][CommitHash x other_hash_count]
[commit body]
```

## Commit Body Encoding

The commit body is where transaction operations are stored. It starts with the
number of operations, a column of operation kinds, a column describing which table
group each operation belongs to, and then one encoded group per table:

```text
[op_count]
[op_kind_column_len][op_kind_column]
[table_sequence_column_len][table_sequence_column]
[group_count]
[op_group_len][op_group] x group_count
```

Operations for the same table are grouped together in first-seen table order. This
lets each table group encode rows in a schema-shaped, columnar form with hexane:
one column blob per schema column. The `table_sequence_column` preserves the
original transaction order, so decoding can interleave rows from the table groups
back into the original operation sequence.

Each operation group starts with `[table_path_len][table_path:utf-8][row_count]`
and `[column_count]`, followed by one LEB128 length-prefixed `hexane` blob per
schema column. Row-reference columns are encoded as two LEB128 length-prefixed
`hexane` subcolumns: hash indexes and row counters.

For example, suppose a transaction contains these operations:

```text
op 0: add Person values ("Ada", 37)
op 1: add Pet values ("Byron", ref(op 0))
op 2: add Person values ("Grace", 85)
```

The first-seen table order is `Person`, then `Pet`, so the body stores:

```text
op_kind_column       = [add, add, add]
table_sequence       = [0, 1, 0]

group 0: table Person
  name column        = ["Ada", "Grace"]
  age column         = [37, 85]

group 1: table Pet
  name column        = ["Byron"]
  owner column       = [ref(op 0)]
```

During decoding, `table_sequence = [0, 1, 0]` means: take the next row from the
`Person` group, then the next row from the `Pet` group, then the next row from the
`Person` group. That reconstructs the same pending operation order the transaction
started with.

## Store Serialization

When the whole store is serialized, `Store::encode` in `store/persist.rs` writes
every commit chunk back to back in commit graph topological order. That means
parents are written before children, with the root commit first. Each chunk is
framed by its own header:

```text
[magic:4 bytes][checksum:4 bytes][chunk_type:u8][payload_len][payload] x commit count
```

There is no store envelope around the chunks. Each chunk has its own magic,
checksum and length, so a reader takes chunks until the bytes run out, and the
format version lives in the root payload. An encoded store is therefore the
same bytes as its commits sent one by one. `Store::try_from_commits_bytes` and
`Store::prepare_commit_bytes` take buffers that each hold one or more chunks,
so they read a whole store, a single synced commit, or any mix of the two.

Nothing records how many chunks there are, so a store cut off exactly between
two chunks still parses. A reader notices only when a remaining commit depends
on a missing one: `Store::decode_plain` rejects a snapshot with commits left
pending.

Loading reverses the process: decode the root, rebuild an empty store from its
schemas and laws, decode the normal commits using those schemas, and apply the
commits once their dependencies are available.

For replay without the query engine, use `Store::try_from_commit_bytes_plain` to
create a store, `Store::prepare_commit_bytes` followed by
`CommitBatch::apply_plain` to apply encoded commits to an existing store, or `Store::apply_commits_plain` for already checked commits.
These APIs validate schemas and apply commits in dependency order, but skip
derived data and rule checks. Blocked commits stay pending and are retried on the
next plain apply call. The internal `Store::decode_plain` method uses the same
plain replay path, but rejects snapshots whose dependencies cannot all be
satisfied.

`Store::try_from_commits_bytes` also reads what `Store::encode` writes, given
it as one buffer. It returns a store initialized from the root and checked data
commits that still need to be applied. Callers that need derived data and rule
checks can prepare those commits as a `CommitBatch`, then process each prepared
commit through bouncer before accepting it.

## Tables as Materialised Views

Commit payloads are the stored transaction history. Tables are the materialised
view used for validation, law checking, and reads. When a commit is applied to a
store, `Store::apply_commit_ready` first unpacks the commit into resolved table
operations with `cmt.resolved_ops()`, applies those operations to the tables with
`apply_batch`, and then records the commit in the commit graph.

```mermaid
flowchart BT
    subgraph Materialised View
        Tables["Store tables<br/>column storage"]
        Reads["reads, validation,<br/>and law checks"]
        Tables --> Reads
    end

    subgraph Apply Commit
        Pending["pending ops"]
        Resolved["resolved ops<br/>final row ids"]
        ApplyBatch["Store::apply_batch"]
        Record["record_in_commit_graph"]
        Pending --> Resolved --> ApplyBatch --> Record
    end


    ApplyBatch --> Tables
```

The important split is that the commit graph keeps the durable sequence of
changes, while the tables keep the current replayed state. Applying the same set
of commits from the root rebuilds the table contents.
