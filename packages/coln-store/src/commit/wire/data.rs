// SPDX-FileCopyrightText: 2026 Coln contributors
//
// SPDX-License-Identifier: Apache-2.0 OR MIT

use std::io::Write;

use coln_flir_rs::engine::public::PublicRowId;
use coln_flir_rs::engine::schema_store::RefEntitySchema;
use coln_flir_rs::engine::tx::{PendingRowId, TxRowId, TxScalarValue};
use coln_flir_rs::hash::{CommitHash, HASH_SIZE};
use hexane::{Column, DeltaColumn};

use crate::commit::author::Author;
use crate::commit::leb128 as commit_leb128;
use crate::commit::wire::prim::{
    self, ValueMeta, decode_prim_value, encode_path, encode_prim_value,
};
use crate::{
    commit::{
        error::CodecError,
        hash_dict::{HashMapper, read_hash_dict, write_hash_dict},
        utils::read_slice,
    },
    ir::{BuiltinTy, ColType, Path},
    op::{OP_KIND_ADD, OP_KIND_DELETE, PendingOp},
    table::{TableMeta, TableOid},
};

// TODO change this to i32 when we support it as a column type
/// This encodes the hash index of all hashes referring to the current commit
const LOCAL_COMMIT_HASH_INDEX: i64 = -1;

/// Data structure to be hashed, in the order as the fields are defined here.
/// See also payload canonical payload encoding format.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CommitData {
    pub(crate) author: Author,
    pub(crate) deps: Vec<CommitHash>,
    /// Commit hashes referenced by op ids, dictionary order on the wire.
    pub(crate) other_hashes: Vec<CommitHash>,
    /// Identifier of the commit author. Currently a placeholder of all zeros.
    pub(crate) timestamp: i64,
    pub(crate) message: Option<String>,
    pub(crate) pending: Vec<PendingOp>,
    /// Uninterpreted trailing bytes, reserved for forward compatibility
    pub(crate) extra_bytes: Vec<u8>,
}

impl CommitData {
    pub(crate) fn new(
        deps: Vec<CommitHash>,
        author: Author,
        timestamp: i64,
        message: Option<String>,
        pending: Vec<PendingOp>,
    ) -> Self {
        Self {
            deps,
            author,
            timestamp,
            message,
            other_hashes: vec![],
            pending,
            extra_bytes: vec![],
        }
    }
}

// ── Canonical payload encoding ───────────────────────────────────────────
//
// A persisted or transmitted commit is framed as `header || payload`:
//
//   [MAGIC][checksum:4][chunk_type:1][data_len:leb]   (written by Header::write)
//   [payload]                                         (produced here)
//
// The hash and checksum are computed over the payload alone, so the framing is
// never part of the hash preimage. `serialize` and `deserialize` deal only with
// the payload; the header is written and parsed by the chunk layer.
//
// The payload is laid out like so (scalar integers use LEB128):
//
//   [author_len]
//   [author: author_len bytes]                   (author id)
//   [deps_count]
//   [CommitHash × deps_count]            (32 bytes each)
//   [other_hash_count]
//   [CommitHash × other_hash_count]      (32 bytes each)
//   [timestamp]
//   [message_len]                        (0 when None)
//   [message: utf-8 bytes]
//   [commit body]                        (operations, see encode_commit_body)
//   [extra_bytes]                        (trailing reserved bytes, see CommitData::extra_bytes)
//
pub(crate) fn serialize<'s, F>(
    data: &CommitData,
    hash_mapper: &HashMapper,
    table_meta_for: F,
) -> Result<Vec<u8>, CodecError>
where
    F: Fn(TableOid) -> Option<TableMeta<'s>>,
{
    let mut buf: Vec<u8> = Vec::new();

    commit_leb128::write_len(&mut buf, data.author.as_bytes().len());
    buf.write_all(data.author.as_bytes()).unwrap();
    commit_leb128::write_len(&mut buf, data.deps.len());
    for dep in &data.deps {
        buf.write_all(dep.as_bytes()).unwrap();
    }
    write_hash_dict(&mut buf, hash_mapper).expect("hash dictionary serializes");

    commit_leb128::write_i64(&mut buf, data.timestamp);

    let msg = data.message.as_deref().unwrap_or("");
    commit_leb128::write_len(&mut buf, msg.len());
    buf.write_all(msg.as_bytes()).unwrap();

    let body = encode_commit_body(&data.pending, table_meta_for, hash_mapper)?;
    buf.write_all(&body).unwrap();

    buf.write_all(&data.extra_bytes).unwrap();

    Ok(buf)
}

/// Encode the normal commit body after the shared commit metadata.
///
/// Layout:
/// `[op_kind_column: len-prefixed hexane Column<u32>]`
/// `[table_sequence_column: len-prefixed hexane Column<u32>]`
/// `[group_count]`
/// followed by one len-prefixed [`encode_op_group`] blob per first-seen table.
fn encode_commit_body<'s, F>(
    pending: &[PendingOp],
    table_meta_for: F,
    hash_mapper: &HashMapper,
) -> Result<Vec<u8>, CodecError>
where
    F: Fn(TableOid) -> Option<TableMeta<'s>>,
{
    // Grouping order entirely determined by the pending_op order
    let mut groups: Vec<(TableOid, Vec<&PendingOp>)> = Vec::new();
    /*  table_sequence[i] is the group index of the ith operation. It effectively
        stores the original order the operations are in.
        operation. For example, the following two set of operations will have
        two different table_sequence.
        add table1 xx
        add table2 yy 12
        add table1 zz
        table_sequence = [0, 1, 0]

        add table1 xx
        add table1 zz
        add table2 yy 12
        table_sequence = [0, 0, 1]

    */

    let mut table_sequence = Vec::with_capacity(pending.len());
    let mut op_kinds = Vec::with_capacity(pending.len());

    for op in pending {
        let table = op.table();
        let group_index = if let Some(index) = groups
            .iter()
            .position(|(group_table, _)| *group_table == table)
        {
            index
        } else {
            groups.push((table, Vec::new()));
            groups.len() - 1
        };
        groups[group_index].1.push(op);
        table_sequence.push(group_index as u32);
        op_kinds.push(if op.is_delete() {
            OP_KIND_DELETE
        } else {
            OP_KIND_ADD
        });
    }

    let mut buf = Vec::new();

    let op_kind_col = Column::<u32>::from_values(op_kinds).save();
    commit_leb128::write_len_prefixed_bytes(&mut buf, &op_kind_col);

    let table_sequence_col = Column::<u32>::from_values(table_sequence).save();
    commit_leb128::write_len_prefixed_bytes(&mut buf, &table_sequence_col);

    let group_count: u32 = groups
        .len()
        .try_into()
        .map_err(|_| CodecError::Other("too many op groups than u32::MAX".into()))?;
    commit_leb128::write_u32(&mut buf, group_count);

    // NOTE each group is encoded with its row and columns first, and then the column
    // body. Automerge does the header + concatenated body approach
    for (table_oid, ops) in &groups {
        let meta = table_meta_for(*table_oid).ok_or_else(|| {
            CodecError::SchemaError(format!("missing schema for table oid {table_oid}"))
        })?;
        let group_blob = encode_op_group(&meta.path, *table_oid, &meta.schema, ops, hash_mapper)?;
        commit_leb128::write_len_prefixed_bytes(&mut buf, &group_blob);
    }

    Ok(buf)
}

/// encode the row_ref column, which might be a pending id or a already resolved id
fn encode_txn_row_ref_column<T: Into<TxScalarValue>>(
    values: Vec<T>,
    hash_mapper: &HashMapper,
) -> Result<Vec<u8>, CodecError> {
    let mut hash_indices: Vec<i64> = Vec::with_capacity(values.len());
    let mut counters = Vec::with_capacity(values.len());

    for value in values {
        let value = value.into();
        let TxScalarValue::RowId(row_ref) = value else {
            return Err(CodecError::SchemaError(format!(
                "expected row reference, got {value:?}"
            )));
        };

        match row_ref {
            TxRowId::Existing(PublicRowId { commit, counter }) => {
                let hash_index = hash_mapper.index(commit).ok_or_else(|| {
                    CodecError::SchemaError(format!("missing commit hash in dictionary: {commit}"))
                })? as i64;
                hash_indices.push(hash_index);
                counters.push(counter);
            }
            TxRowId::Pending(temp_id) => {
                hash_indices.push(LOCAL_COMMIT_HASH_INDEX);
                counters.push(temp_id.counter());
            }
        }
    }

    let hash_index_col = Column::<i64>::from_values(hash_indices).save();
    let counter_col = DeltaColumn::<u32>::from_values(counters).save();

    let mut buf = Vec::new();
    commit_leb128::write_len_prefixed_bytes(&mut buf, &hash_index_col);
    commit_leb128::write_len_prefixed_bytes(&mut buf, &counter_col);
    Ok(buf)
}

fn encode_txn_prim_value_column<T: Into<TxScalarValue>>(
    values: Vec<T>,
    prim: &BuiltinTy,
) -> Result<Vec<u8>, CodecError> {
    let mut value_bytes = Vec::new();
    let mut buf = Vec::new();
    let mut meta: Vec<ValueMeta> = Vec::with_capacity(values.len());
    // TODO use RawColumn?
    for value in values {
        let meta_value = encode_prim_value(value, prim, &mut value_bytes)?;
        meta.push(meta_value);
    }
    let meta_blob = Column::<ValueMeta>::from_values(meta).save();
    commit_leb128::write_len_prefixed_bytes(&mut buf, &meta_blob);
    commit_leb128::write_len_prefixed_bytes(&mut buf, &value_bytes);
    Ok(buf)
}

/*
  NOTE encoding is hardcoded per `ColType` and must stay canonical/deterministic
 (commit bytes are hashed for identity). Revisit a per-column encoding tag only
 if a real workload shows an alternative encoding beats the tag overhead.
*/

/// Columnar encode for one schema column of transaction cell values.
fn encode_txn_value_column<T: Into<TxScalarValue>>(
    values: Vec<T>,
    col_type: &ColType,
    hash_mapper: &HashMapper,
) -> Result<Vec<u8>, CodecError> {
    match col_type {
        ColType::RowId { .. } => encode_txn_row_ref_column(values, hash_mapper),
        ColType::BuiltinTy { builtin_ty } => encode_txn_prim_value_column(values, builtin_ty),
    }
}

/// Encode a same-table group of add operations as schema-shaped column blobs.
///
/// Layout:
/// `[table_path_len][table_path: utf-8][row_count][column_count]`
/// followed by one len-prefixed column blob per schema column.
fn encode_op_group(
    table_path: &Path,
    table_oid: TableOid,
    schema: &RefEntitySchema,
    ops: &[&PendingOp],
    hash_mapper: &HashMapper,
) -> Result<Vec<u8>, CodecError> {
    let columns = schema.compiler_cols().inner();
    let mut rows: Vec<&[TxScalarValue]> = Vec::with_capacity(ops.len());
    for op in ops {
        let op_table = op.table();
        let values = op.column_values();
        if op_table != table_oid {
            return Err(CodecError::SchemaError(format!(
                "op group table mismatch: expected oid {table_oid}, got {op_table}"
            )));
        }
        if values.len() != columns.len() {
            return Err(CodecError::SchemaError(format!(
                "op group column count mismatch: expected {}, got {}",
                columns.len(),
                values.len()
            )));
        }
        rows.push(values);
    }

    let mut buf = Vec::new();
    let path = encode_path(table_path);
    buf.write_all(&path)?;

    commit_leb128::write_len(&mut buf, rows.len());

    commit_leb128::write_len(&mut buf, columns.len());

    for (column_index, col_entry) in columns.iter().enumerate() {
        let values = rows
            .iter()
            .map(|row| row[column_index].clone())
            .collect::<Vec<_>>();
        let blob = encode_txn_value_column(values, col_entry.ty(), hash_mapper)?;
        commit_leb128::write_len_prefixed_bytes(&mut buf, &blob);
    }

    Ok(buf)
}

/// Parse canonical payload bytes (the slice passed to [`crate::persist::chunk::hash`],
/// not including the chunk type or outer length prefix).
pub(crate) fn deserialize<'s, F>(data: &[u8], table_meta_for: F) -> Result<CommitData, CodecError>
where
    F: Fn(&Path) -> Option<TableMeta<'s>>,
{
    let mut pos = 0usize;

    let author_len = commit_leb128::read_len(data, &mut pos, "author_len")?;
    let author_bytes = read_slice(data, &mut pos, author_len, "author")?;
    let author = author_bytes.into();

    let deps_count = commit_leb128::read_len(data, &mut pos, "deps count")?;
    let mut deps = Vec::with_capacity(deps_count);
    for _ in 0..deps_count {
        let bytes = read_slice(data, &mut pos, HASH_SIZE, "dep hash")?;
        let mut h = [0u8; HASH_SIZE];
        h.copy_from_slice(bytes);
        deps.push(CommitHash(h));
    }

    let other_hashes = read_hash_dict(data, &mut pos)?;

    let timestamp = commit_leb128::read_i64(data, &mut pos, "timestamp")?;

    let msg_len = commit_leb128::read_len(data, &mut pos, "message length")?;
    let msg_bytes = read_slice(data, &mut pos, msg_len, "message")?;
    let message = if msg_len == 0 {
        None
    } else {
        Some(
            std::str::from_utf8(msg_bytes)
                .map_err(|_| CodecError::DataFormatError("commit message: invalid utf-8".into()))?
                .to_owned(),
        )
    };

    let pending = decode_commit_body(data, &mut pos, &other_hashes, table_meta_for)?;

    // The body ends at `pos`. Anything beyond it is `extra_bytes`.
    let extra_bytes = data[pos..].to_vec();

    Ok(CommitData {
        author,
        deps,
        other_hashes,
        timestamp,
        message,
        pending,
        extra_bytes,
    })
}

/// Decode the commit body, advancing `pos` past the bytes it consumes. Anything
/// left after `pos` belongs to [`CommitData::extra_bytes`].
fn decode_commit_body<'s, F>(
    data: &[u8],
    pos: &mut usize,
    hashes: &[CommitHash],
    table_meta_for: F,
) -> Result<Vec<PendingOp>, CodecError>
where
    F: Fn(&Path) -> Option<TableMeta<'s>>,
{
    let op_kind_blob = commit_leb128::read_len_prefixed_bytes(data, pos, "op kind column")?;
    let op_kinds: Vec<u32> = Column::<u32>::load(op_kind_blob)?.iter().collect();

    let table_sequence_blob =
        commit_leb128::read_len_prefixed_bytes(data, pos, "table sequence column")?;
    let table_sequence: Vec<u32> = Column::<u32>::load(table_sequence_blob)?.iter().collect();
    if table_sequence.len() != op_kinds.len() {
        return Err(CodecError::DataFormatError(format!(
            "table sequence and op_kinds length mismatch: op_kind {}, table_seq {}",
            op_kinds.len(),
            table_sequence.len()
        )));
    }

    let group_count = commit_leb128::read_len(data, pos, "op group count")?;
    let mut groups = Vec::with_capacity(group_count);
    for _ in 0..group_count {
        let group_blob = commit_leb128::read_len_prefixed_bytes(data, pos, "op group")?;
        groups.push(decode_op_group(group_blob, hashes, &table_meta_for)?);
    }

    // reconstruct the pending ops
    let mut group_offsets = vec![0usize; groups.len()];
    let mut pending = Vec::with_capacity(op_kinds.len());
    for op_idx in 0..op_kinds.len() {
        let op_kind = op_kinds[op_idx];
        if op_kind != OP_KIND_ADD {
            return Err(CodecError::DataFormatError(format!(
                "unknown op kind {op_kind}"
            )));
        }

        let group_idx = table_sequence[op_idx] as usize;
        let group = groups.get(group_idx).ok_or_else(|| {
            CodecError::DataFormatError(format!(
                "table sequence index {group_idx} out of bounds (group count {})",
                groups.len()
            ))
        })?;
        let row_idx = group_offsets[group_idx];
        let values = group
            .rows
            .get(row_idx)
            .cloned()
            .ok_or_else(|| {
                CodecError::DataFormatError(format!(
                    "op group {group_idx} exhausted at row {row_idx}"
                ))
            })?
            .into();
        group_offsets[group_idx] += 1;

        pending.push(PendingOp::add_pending(
            PendingRowId(op_idx as u32),
            group.table,
            values,
        ));
    }

    for (group_idx, (offset, group)) in group_offsets.iter().zip(&groups).enumerate() {
        if *offset != group.rows.len() {
            return Err(CodecError::DataFormatError(format!(
                "op group {group_idx} has {} unused rows",
                group.rows.len() - *offset
            )));
        }
    }

    Ok(pending)
}

struct DecodedOpGroup {
    table: TableOid,
    rows: Vec<Vec<TxScalarValue>>,
}

fn decode_op_group<'s, F>(
    data: &[u8],
    hashes: &[CommitHash],
    table_meta_for: &F,
) -> Result<DecodedOpGroup, CodecError>
where
    F: Fn(&Path) -> Option<TableMeta<'s>>,
{
    let mut pos = 0usize;

    let table_path = prim::decode_path(data, &mut pos)?;

    let row_count = commit_leb128::read_len(data, &mut pos, "op group row count")?;
    let column_count = commit_leb128::read_len(data, &mut pos, "op group column count")?;
    let meta = table_meta_for(&table_path).ok_or_else(|| {
        CodecError::SchemaError(format!("missing schema for table {table_path:?}"))
    })?;
    let table_oid = meta.oid;
    let schema = &meta.schema;
    let schema_columns = schema.compiler_cols().inner();
    let expected_column_count = schema_columns.len();
    if column_count != expected_column_count {
        return Err(CodecError::DataFormatError(format!(
            "op group column count mismatch: encoded {column_count}, schema expects {expected_column_count}"
        )));
    }

    let mut columns = Vec::with_capacity(column_count);
    for (column_index, col_entry) in schema_columns.iter().enumerate() {
        let column_blob =
            commit_leb128::read_len_prefixed_bytes(data, &mut pos, "op group column")?;
        let column = decode_txn_value_column(column_blob, col_entry.ty(), hashes)?;
        if column.len() != row_count {
            return Err(CodecError::DataFormatError(format!(
                "op group column {column_index} length mismatch: expected {row_count}, got {}",
                column.len()
            )));
        }
        columns.push(column);
    }

    if pos != data.len() {
        return Err(CodecError::DataFormatError(format!(
            "trailing bytes after op group: {} bytes",
            data.len() - pos
        )));
    }

    // Transposing the columns into rows
    let mut rows = Vec::with_capacity(row_count);
    for row_index in 0..row_count {
        rows.push(
            columns
                .iter()
                .map(|column| column[row_index].clone())
                .collect(),
        );
    }

    Ok(DecodedOpGroup {
        table: table_oid,
        rows,
    })
}

/// Decode a column produced by [`encode_txn_value_column`].
fn decode_txn_value_column(
    data: &[u8],
    col_type: &ColType,
    hashes: &[CommitHash],
) -> Result<Vec<TxScalarValue>, CodecError> {
    match col_type {
        ColType::RowId { .. } => decode_txn_row_ref_column(data, hashes),
        ColType::BuiltinTy { builtin_ty } => decode_txn_prim_value_column(data, builtin_ty),
    }
}

fn decode_txn_row_ref_column(
    data: &[u8],
    hashes: &[CommitHash],
) -> Result<Vec<TxScalarValue>, CodecError> {
    let mut pos = 0usize;
    let hash_index_blob =
        commit_leb128::read_len_prefixed_bytes(data, &mut pos, "txn row-ref hash-index column")?;
    let counter_blob =
        commit_leb128::read_len_prefixed_bytes(data, &mut pos, "txn row-ref counter column")?;
    if pos != data.len() {
        return Err(CodecError::DataFormatError(format!(
            "trailing bytes after txn row-ref column: {} bytes",
            data.len() - pos
        )));
    }

    let hash_indices: Vec<i64> = Column::<i64>::load(hash_index_blob)?.iter().collect();
    let counters: Vec<u32> = DeltaColumn::<u32>::load(counter_blob)?.iter().collect();
    if hash_indices.len() != counters.len() {
        return Err(CodecError::DataFormatError(format!(
            "txn row-ref subcolumn length mismatch: hash indexes {}, counters {}",
            hash_indices.len(),
            counters.len()
        )));
    }

    hash_indices
        .into_iter()
        .zip(counters)
        .map(|(hash_index, counter)| {
            if hash_index == LOCAL_COMMIT_HASH_INDEX {
                Ok(TxScalarValue::RowId(TxRowId::Pending(PendingRowId(
                    counter,
                ))))
            } else {
                let commit = hashes.get(hash_index as usize).copied().ok_or_else(|| {
                    CodecError::DataFormatError(format!(
                        "txn row-ref hash index {hash_index} out of bounds"
                    ))
                })?;
                Ok(TxScalarValue::RowId(TxRowId::Existing(PublicRowId {
                    commit,
                    counter,
                })))
            }
        })
        .collect()
}

fn decode_txn_prim_value_column(
    data: &[u8],
    prim: &BuiltinTy,
) -> Result<Vec<TxScalarValue>, CodecError> {
    let mut pos = 0usize;
    let meta_blob =
        commit_leb128::read_len_prefixed_bytes(data, &mut pos, "txn prim value meta column")?;
    let value_blob =
        commit_leb128::read_len_prefixed_bytes(data, &mut pos, "txn prim value column")?;
    if pos != data.len() {
        return Err(CodecError::DataFormatError(format!(
            "trailing bytes after txn prim value column: {} bytes",
            data.len() - pos
        )));
    }

    let meta: Vec<ValueMeta> = Column::<ValueMeta>::load(meta_blob)?.iter().collect();
    let mut values = Vec::with_capacity(meta.len());
    let mut offset = 0usize;

    for m in &meta {
        let len = m.length();
        let end = offset
            .checked_add(len)
            .filter(|e| *e <= value_blob.len())
            .ok_or_else(|| {
                CodecError::DataFormatError(format!(
                    "value column overrun: offset {offset} + len {len} > {}",
                    value_blob.len()
                ))
            })?;
        let bytes = &value_blob[offset..end];

        let value = decode_prim_value(*m, prim, bytes)?;
        values.push(value);
        offset = end;
    }
    if offset != value_blob.len() {
        return Err(CodecError::DataFormatError(format!(
            "trailing bytes in value column: {} bytes",
            value_blob.len() - offset
        )));
    }

    Ok(values)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commit::wire::prim::ValueType;
    use crate::ir::{BuiltinTy, ColType, ColumnEntry, EntityVariant, Path, Schema};
    use crate::test_utils::schema_store;
    use coln_flir_rs::engine::tx::TxTuple;

    #[test]
    fn txn_row_ref_column_round_trips_existing_and_pending_refs() {
        let ha = CommitHash([1u8; HASH_SIZE]);
        let hb = CommitHash([2u8; HASH_SIZE]);
        let mut hash_mapper = HashMapper::new();
        hash_mapper.insert(ha);
        hash_mapper.insert(hb);
        let values = vec![
            TxScalarValue::RowId(TxRowId::Existing(PublicRowId {
                commit: ha,
                counter: 7,
            })),
            TxScalarValue::RowId(TxRowId::Pending(PendingRowId(0))),
            TxScalarValue::RowId(TxRowId::Existing(PublicRowId {
                commit: hb,
                counter: 11,
            })),
            TxScalarValue::RowId(TxRowId::Pending(PendingRowId(2))),
        ];

        let encoded =
            encode_txn_row_ref_column(values.clone(), &hash_mapper).expect("encode row refs");
        let decoded =
            decode_txn_row_ref_column(&encoded, hash_mapper.hashes()).expect("decode row refs");

        assert_eq!(decoded, values);
    }

    #[test]
    fn txn_row_ref_column_rejects_non_ref_values() {
        let err = encode_txn_row_ref_column(vec![TxScalarValue::I32(42)], &HashMapper::new())
            .expect_err("int is not a row ref");

        assert!(matches!(err, CodecError::SchemaError(_)));
    }

    #[test]
    fn txn_row_ref_column_rejects_unmapped_existing_hashes() {
        let value = TxScalarValue::RowId(TxRowId::Existing(PublicRowId {
            commit: CommitHash([9u8; HASH_SIZE]),
            counter: 1,
        }));
        let err = encode_txn_row_ref_column(vec![value], &HashMapper::new())
            .expect_err("existing hash must be in dictionary");

        assert!(matches!(err, CodecError::SchemaError(_)));
    }

    #[test]
    fn txn_value_column_round_trips_int() {
        let col = ColType::BuiltinTy {
            builtin_ty: BuiltinTy::BuiltinInt,
        };
        let values: Vec<TxScalarValue> = vec![1i32.into(), 2i32.into(), (-3i32).into()];
        let encoded = encode_txn_value_column(values.clone(), &col, &HashMapper::new())
            .expect("encode int col");
        let decoded = decode_txn_value_column(&encoded, &col, &[]).expect("decode int col");
        assert_eq!(decoded, values);
    }

    #[test]
    fn txn_value_column_round_trips_string() {
        let col = ColType::BuiltinTy {
            builtin_ty: BuiltinTy::BuiltinStr,
        };
        let values: Vec<TxScalarValue> = vec!["a".into(), "bc".into()];
        let encoded = encode_txn_value_column(values.clone(), &col, &HashMapper::new())
            .expect("encode str col");
        let decoded = decode_txn_value_column(&encoded, &col, &[]).expect("decode str col");
        assert_eq!(decoded, values);
    }

    #[test]
    fn txn_value_column_round_trips_int_boundaries() {
        let col = ColType::BuiltinTy {
            builtin_ty: BuiltinTy::BuiltinInt,
        };
        // Span every leb byte-length boundary, including the signed extremes,
        // so the declared meta length must agree with the signed-leb encoding.
        let values: Vec<TxScalarValue> = vec![
            0i32.into(),
            (-1i32).into(),
            1i32.into(),
            127i32.into(),
            128i32.into(),
            (-128i32).into(),
            i32::MIN.into(),
            i32::MAX.into(),
        ];
        let encoded = encode_txn_value_column(values.clone(), &col, &HashMapper::new())
            .expect("encode int col");
        let decoded = decode_txn_value_column(&encoded, &col, &[]).expect("decode int col");
        assert_eq!(decoded, values);
    }

    #[test]
    fn txn_value_column_round_trips_empty_strings_and_empty_column() {
        let col = ColType::BuiltinTy {
            builtin_ty: BuiltinTy::BuiltinStr,
        };

        // Zero-length values interleaved with non-empty ones: the value blob
        // is shorter than the row count, so offsets must advance by zero.
        let values: Vec<TxScalarValue> = vec!["".into(), "x".into(), "".into()];
        let encoded = encode_txn_value_column(values.clone(), &col, &HashMapper::new())
            .expect("encode str col");
        let decoded = decode_txn_value_column(&encoded, &col, &[]).expect("decode str col");
        assert_eq!(decoded, values);

        // Zero rows: empty meta and value blobs must round-trip to an empty column.
        let empty: Vec<TxScalarValue> = vec![];
        let encoded = encode_txn_value_column(empty.clone(), &col, &HashMapper::new())
            .expect("encode empty col");
        let decoded = decode_txn_value_column(&encoded, &col, &[]).expect("decode empty col");
        assert_eq!(decoded, empty);
    }

    #[test]
    fn txn_value_column_decode_rejects_meta_length_overrun() {
        let col = ColType::BuiltinTy {
            builtin_ty: BuiltinTy::BuiltinInt,
        };
        // The meta claims a 5-byte value, but the value blob is empty.
        let meta_blob =
            Column::<ValueMeta>::from_values(vec![ValueMeta::new(ValueType::Leb, 5)]).save();
        let value_blob: Vec<u8> = Vec::new();
        let mut data = Vec::new();
        commit_leb128::write_len_prefixed_bytes(&mut data, &meta_blob);
        commit_leb128::write_len_prefixed_bytes(&mut data, &value_blob);

        let err = decode_txn_value_column(&data, &col, &[]).expect_err("length overrun");
        assert!(matches!(err, CodecError::DataFormatError(_)));
    }

    #[test]
    fn txn_value_column_entity_delegates_to_row_ref_encoding() {
        let ha = CommitHash([1u8; HASH_SIZE]);
        let mut hash_mapper = HashMapper::new();
        hash_mapper.insert(ha);
        let col = ColType::RowId {
            path: Path::from("T.E"),
        };
        let values = vec![
            TxScalarValue::RowId(TxRowId::Existing(PublicRowId {
                commit: ha,
                counter: 1,
            })),
            TxScalarValue::RowId(TxRowId::Pending(PendingRowId(0))),
        ];
        let encoded =
            encode_txn_value_column(values.clone(), &col, &hash_mapper).expect("encode entity col");
        let decoded = decode_txn_value_column(&encoded, &col, hash_mapper.hashes())
            .expect("decode entity col");
        assert_eq!(decoded, values);
    }

    #[test]
    fn txn_value_column_rejects_type_mismatch_for_int_column() {
        let col = ColType::BuiltinTy {
            builtin_ty: BuiltinTy::BuiltinInt,
        };
        let err = encode_txn_value_column(
            vec![TxScalarValue::String("nope".into())],
            &col,
            &HashMapper::new(),
        )
        .expect_err("string in int column");
        assert!(matches!(err, CodecError::SchemaError(_)));
    }

    #[test]
    fn op_group_encodes_schema_columns() {
        let table = Path::from("T");
        let table_oid = 0;
        let entity = Path::from("T.E");
        let schema = Schema {
            entity_variant: EntityVariant::Table,
            columns: vec![
                ColumnEntry {
                    path: Path::from("c0"),
                    col_type: ColType::BuiltinTy {
                        builtin_ty: BuiltinTy::BuiltinInt,
                    },
                },
                ColumnEntry {
                    path: Path::from("c1"),
                    col_type: ColType::BuiltinTy {
                        builtin_ty: BuiltinTy::BuiltinStr,
                    },
                },
                ColumnEntry {
                    path: Path::from("c2"),
                    col_type: ColType::RowId { path: entity },
                },
            ],
            primary_key: None,
        };
        let ha = CommitHash([1u8; HASH_SIZE]);
        let mut hash_mapper = HashMapper::new();
        hash_mapper.insert(ha);
        let ops = [
            PendingOp::add_pending(
                PendingRowId(0),
                table_oid,
                vec![
                    1i32.into(),
                    "a".into(),
                    TxScalarValue::RowId(TxRowId::Existing(PublicRowId {
                        commit: ha,
                        counter: 7,
                    })),
                ]
                .into(),
            ),
            PendingOp::add_pending(
                PendingRowId(1),
                table_oid,
                vec![
                    2i32.into(),
                    "b".into(),
                    TxScalarValue::RowId(TxRowId::Pending(PendingRowId(0))),
                ]
                .into(),
            ),
        ];
        let op_refs: Vec<&PendingOp> = ops.iter().collect();

        let schemas = schema_store([(table.clone(), schema.clone())]);
        let ref_schema = schemas.referenceable(&table).expect("T");
        let encoded = encode_op_group(&table, table_oid, &ref_schema, &op_refs, &hash_mapper)
            .expect("encode group");
        let mut pos = 0usize;
        let path = prim::decode_path(&encoded, &mut pos).unwrap();
        assert_eq!(path.to_string(), "T");
        assert_eq!(
            commit_leb128::read_len(&encoded, &mut pos, "row count").unwrap(),
            2
        );
        assert_eq!(
            commit_leb128::read_len(&encoded, &mut pos, "column count").unwrap(),
            3
        );

        for (index, col_entry) in schema.columns.iter().enumerate() {
            let blob =
                commit_leb128::read_len_prefixed_bytes(&encoded, &mut pos, "column blob").unwrap();
            let decoded = decode_txn_value_column(blob, &col_entry.col_type, hash_mapper.hashes())
                .expect("decode col");
            let expected: Vec<TxScalarValue> = match index {
                0 => vec![1i32.into(), 2i32.into()],
                1 => vec!["a".into(), "b".into()],
                2 => vec![
                    TxScalarValue::RowId(TxRowId::Existing(PublicRowId {
                        commit: ha,
                        counter: 7,
                    })),
                    TxScalarValue::RowId(TxRowId::Pending(PendingRowId(0))),
                ],
                _ => unreachable!(),
            };
            assert_eq!(decoded, expected);
        }
        assert_eq!(pos, encoded.len());
    }

    #[test]
    fn op_group_rejects_table_mismatch() {
        let schema = Schema {
            entity_variant: EntityVariant::Table,
            columns: vec![],
            primary_key: None,
        };
        let table = Path::from("T");
        let schemas = schema_store([(table.clone(), schema)]);
        let schema = schemas.referenceable(&table).expect("T");
        let op = PendingOp::add_pending(PendingRowId(0), 1, TxTuple::empty());
        let err = encode_op_group(&table, 0, &schema, &[&op], &HashMapper::new())
            .expect_err("table mismatch");
        assert!(matches!(err, CodecError::SchemaError(_)));
    }

    #[test]
    fn op_group_rejects_column_count_mismatch() {
        let table = Path::from("T");
        let schema = Schema {
            entity_variant: EntityVariant::Table,
            columns: vec![ColumnEntry {
                path: Path::from("c0"),
                col_type: ColType::BuiltinTy {
                    builtin_ty: BuiltinTy::BuiltinInt,
                },
            }],
            primary_key: None,
        };
        let schemas = schema_store([(table.clone(), schema)]);
        let schema = schemas.referenceable(&table).expect("T");
        let op = PendingOp::add_pending(PendingRowId(0), 0, TxTuple::empty());
        let err = encode_op_group(&table, 0, &schema, &[&op], &HashMapper::new())
            .expect_err("column count mismatch");
        assert!(matches!(err, CodecError::SchemaError(_)));
    }

    #[test]
    fn commit_body_encodes_table_sequence_and_first_seen_groups() {
        let table_a = Path::from("A");
        let table_b = Path::from("B");
        let schema_a = Schema {
            entity_variant: EntityVariant::Table,
            columns: vec![ColumnEntry {
                path: Path::from("c0"),
                col_type: ColType::BuiltinTy {
                    builtin_ty: BuiltinTy::BuiltinInt,
                },
            }],
            primary_key: None,
        };
        let schema_b = Schema {
            entity_variant: EntityVariant::Table,
            columns: vec![ColumnEntry {
                path: Path::from("c0"),
                col_type: ColType::BuiltinTy {
                    builtin_ty: BuiltinTy::BuiltinStr,
                },
            }],
            primary_key: None,
        };
        let store = schema_store([(table_a.clone(), schema_a), (table_b.clone(), schema_b)]);
        let schemas = [
            TableMeta::new(
                table_a.clone(),
                0,
                store.referenceable(&table_a).expect("A"),
            ),
            TableMeta::new(
                table_b.clone(),
                1,
                store.referenceable(&table_b).expect("B"),
            ),
        ];
        let pending = vec![
            PendingOp::add_pending(PendingRowId(0), 0, vec![1i32].into()),
            PendingOp::add_pending(PendingRowId(1), 1, vec!["x"].into()),
            PendingOp::add_pending(PendingRowId(2), 0, vec![2i32].into()),
        ];

        let encoded = encode_commit_body(
            &pending,
            |oid| schemas.iter().find(|meta| meta.oid == oid).cloned(),
            &HashMapper::new(),
        )
        .expect("encode commit body");

        let mut pos = 0usize;

        let op_kind_blob =
            commit_leb128::read_len_prefixed_bytes(&encoded, &mut pos, "op kind").unwrap();
        let op_kinds: Vec<u32> = Column::<u32>::load(op_kind_blob).unwrap().iter().collect();
        assert_eq!(op_kinds, vec![OP_KIND_ADD, OP_KIND_ADD, OP_KIND_ADD]);

        let sequence_blob =
            commit_leb128::read_len_prefixed_bytes(&encoded, &mut pos, "sequence").unwrap();
        let table_sequence: Vec<u32> = Column::<u32>::load(sequence_blob).unwrap().iter().collect();
        assert_eq!(table_sequence, vec![0, 1, 0]);

        assert_eq!(
            commit_leb128::read_len(&encoded, &mut pos, "group count").unwrap(),
            2
        );

        let group_a =
            commit_leb128::read_len_prefixed_bytes(&encoded, &mut pos, "group a").unwrap();
        let mut group_pos = 0usize;
        let path = prim::decode_path(group_a, &mut group_pos).unwrap();
        assert_eq!(path.to_string(), "A");
        assert_eq!(
            commit_leb128::read_len(group_a, &mut group_pos, "group a rows").unwrap(),
            2
        );
        assert_eq!(
            commit_leb128::read_len(group_a, &mut group_pos, "group a columns").unwrap(),
            1
        );

        let group_b =
            commit_leb128::read_len_prefixed_bytes(&encoded, &mut pos, "group b").unwrap();
        let mut group_pos = 0usize;
        let path = prim::decode_path(group_b, &mut group_pos).unwrap();
        assert_eq!(path.to_string(), "B");
        assert_eq!(
            commit_leb128::read_len(group_b, &mut group_pos, "group b rows").unwrap(),
            1
        );
        assert_eq!(
            commit_leb128::read_len(group_b, &mut group_pos, "group b columns").unwrap(),
            1
        );

        assert_eq!(pos, encoded.len());
    }

    #[test]
    fn commit_body_round_trips_interleaved_groups() {
        let table_a = Path::from("A");
        let table_b = Path::from("B");
        let schema_a = Schema {
            entity_variant: EntityVariant::Table,
            columns: vec![ColumnEntry {
                path: Path::from("c0"),
                col_type: ColType::BuiltinTy {
                    builtin_ty: BuiltinTy::BuiltinInt,
                },
            }],
            primary_key: None,
        };
        let schema_b = Schema {
            entity_variant: EntityVariant::Table,
            columns: vec![ColumnEntry {
                path: Path::from("c0"),
                col_type: ColType::BuiltinTy {
                    builtin_ty: BuiltinTy::BuiltinStr,
                },
            }],
            primary_key: None,
        };
        let store = schema_store([(table_a.clone(), schema_a), (table_b.clone(), schema_b)]);
        let schemas = [
            TableMeta::new(
                table_a.clone(),
                0,
                store.referenceable(&table_a).expect("A"),
            ),
            TableMeta::new(
                table_b.clone(),
                1,
                store.referenceable(&table_b).expect("B"),
            ),
        ];
        let encode_table_meta =
            |oid: TableOid| schemas.iter().find(|meta| meta.oid == oid).cloned();
        let decode_table_meta =
            |path: &Path| schemas.iter().find(|meta| &meta.path == path).cloned();
        let pending = vec![
            PendingOp::add_pending(PendingRowId(0), 0, vec![1i32].into()),
            PendingOp::add_pending(PendingRowId(1), 1, vec!["x"].into()),
            PendingOp::add_pending(PendingRowId(2), 0, vec![2i32].into()),
        ];

        let encoded = encode_commit_body(&pending, encode_table_meta, &HashMapper::new())
            .expect("encode body");
        let mut pos = 0usize;
        let decoded =
            decode_commit_body(&encoded, &mut pos, &[], decode_table_meta).expect("decode body");

        assert_eq!(decoded, pending);
        assert_eq!(pos, encoded.len());
    }

    #[test]
    fn commit_body_decode_rejects_missing_schema() {
        let schema = Schema {
            entity_variant: EntityVariant::Table,
            columns: vec![],
            primary_key: None,
        };
        let table = Path::from("T");
        let store = schema_store([(table.clone(), schema)]);
        let meta = TableMeta::new(table.clone(), 0, store.referenceable(&table).expect("T"));
        let pending = vec![PendingOp::add_pending(PendingRowId(0), 0, TxTuple::empty())];
        let encoded = encode_commit_body(
            &pending,
            |oid| (oid == 0).then(|| meta.clone()),
            &HashMapper::new(),
        )
        .expect("encode body");

        let mut pos = 0usize;
        let err =
            decode_commit_body(&encoded, &mut pos, &[], |_| None).expect_err("missing schema");
        assert!(matches!(err, CodecError::SchemaError(_)));
    }

    #[test]
    fn commit_body_rejects_missing_schema() {
        let pending = vec![PendingOp::add_pending(PendingRowId(0), 0, TxTuple::empty())];

        let err =
            encode_commit_body(&pending, |_| None, &HashMapper::new()).expect_err("missing schema");
        assert!(matches!(err, CodecError::SchemaError(_)));
    }

    #[test]
    fn serialize_round_trips_trailing_extra_bytes() {
        let mut data = CommitData::new(vec![], Author::foo(), 7, Some("hi".to_owned()), vec![]);
        data.extra_bytes = vec![0xde, 0xad, 0xbe, 0xef];

        let bytes = serialize(&data, &HashMapper::new(), |_| None).expect("serialize");
        let decoded = deserialize(&bytes, |_| None).expect("deserialize");

        assert_eq!(decoded, data);
        assert_eq!(decoded.extra_bytes, vec![0xde, 0xad, 0xbe, 0xef]);

        // Re-serializing reproduces identical bytes, so the commit hash is stable
        // even though the current version does not interpret the extra bytes.
        let reencoded = serialize(&decoded, &HashMapper::new(), |_| None).expect("reserialize");
        assert_eq!(reencoded, bytes);
    }

    #[test]
    fn serialize_defaults_to_empty_extra_bytes() {
        let data = CommitData::new(vec![], Author::foo(), 0, None, vec![]);
        let bytes = serialize(&data, &HashMapper::new(), |_| None).expect("serialize");
        let decoded = deserialize(&bytes, |_| None).expect("deserialize");
        assert!(decoded.extra_bytes.is_empty());
    }
}
