// SPDX-FileCopyrightText: 2026 Coln contributors
//
// SPDX-License-Identifier: Apache-2.0 OR MIT

use coln_flir_rs::{engine::schema_table::ColnDef, ir::FlatRealm};
use serde::{Deserialize, Serialize};

use crate::commit::error::CodecError;
use crate::commit::leb128 as commit_leb128;

/// Version of the commit format. Stored once, at the front of the root
/// payload: every data commit descends from the root, so the root's version
/// governs how the whole graph is read.
pub(crate) const FORMAT_VERSION: u32 = 3;

#[derive(Serialize, Deserialize, Debug)]
pub(crate) struct RootCommitData {
    pub(crate) ir: FlatRealm,
    pub(crate) coln_def: ColnDef,
}

impl RootCommitData {
    pub(crate) fn new(ir: FlatRealm, coln_def: ColnDef) -> Self {
        Self { ir, coln_def }
    }
}

/// Encode the root payload as `[format_version][json]`: the
/// [`FORMAT_VERSION`] in LEB128, then the root data as compact JSON.
pub(crate) fn serialize_root(root: &RootCommitData) -> Result<Vec<u8>, CodecError> {
    let mut buf = Vec::new();
    commit_leb128::write_u32(&mut buf, FORMAT_VERSION);
    serde_json::to_writer(&mut buf, root)?;
    Ok(buf)
}

/// Decode a root payload, rejecting any format version but
/// [`FORMAT_VERSION`] before its JSON is read.
pub(crate) fn deserialize_root(data: &[u8]) -> Result<RootCommitData, CodecError> {
    let mut pos = 0;
    let version = commit_leb128::read_u32(data, &mut pos, "format version")?;
    if version != FORMAT_VERSION {
        return Err(CodecError::DataFormatError(format!(
            "unsupported format version: {version}"
        )));
    }
    Ok(serde_json::from_slice(&data[pos..])?)
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;
    use crate::ir::{Path, Schema, TableEntry};
    use crate::test_utils::{
        int_schema, non_empty_root_commit_data, root_commit_data, string_schema,
    };

    fn table_entry(path: &str, schema: Schema) -> TableEntry {
        TableEntry {
            path: Path::from(path),
            table: schema,
        }
    }

    #[rstest]
    fn root_payload_round_trips(non_empty_root_commit_data: RootCommitData) {
        let root = non_empty_root_commit_data;
        let bytes = serialize_root(&root).expect("encode root");
        let decoded = deserialize_root(&bytes).expect("decode root");

        assert_eq!(decoded.ir.tables.len(), 1);
        assert_eq!(decoded.ir.tables[0].path, Path::from("T"));
        assert_eq!(
            decoded.ir.tables[0].table.columns,
            int_schema(vec!["c0"], Some(vec![0])).columns
        );
        assert_eq!(decoded.ir.tables[0].table.primary_key, Some(vec![0]));
        assert_eq!(decoded.ir.rules.len(), 1);
        assert_eq!(decoded.ir.rules[0].path, Path::from("T.non_negative"));
        assert_eq!(decoded.coln_def.theory, "theory T");
        assert_eq!(decoded.coln_def.realm, "realm R");
    }

    #[rstest]
    fn root_payload_preserves_entity_order(
        #[from(root_commit_data)] mut left: RootCommitData,
        #[from(root_commit_data)] mut right: RootCommitData,
        #[from(int_schema)]
        #[with(vec!["c0"], Some(vec![0]))]
        int_schema: Schema,
        #[from(string_schema)]
        #[with(vec!["c0"], None)]
        string_schema: Schema,
    ) {
        let a = table_entry("A", int_schema);
        let b = table_entry("B", string_schema);
        left.ir.tables = vec![b.clone(), a.clone()];
        right.ir.tables = vec![a, b];

        assert_ne!(
            serialize_root(&left).expect("encode left"),
            serialize_root(&right).expect("encode right")
        );
    }

    #[rstest]
    fn root_payload_rejects_trailing_bytes(root_commit_data: RootCommitData) {
        let root = root_commit_data;
        let mut bytes = serialize_root(&root).expect("encode root");
        bytes.push(0);

        assert!(deserialize_root(&bytes).is_err());
    }

    #[rstest]
    fn root_payload_starts_with_format_version(root_commit_data: RootCommitData) {
        let bytes = serialize_root(&root_commit_data).expect("encode root");
        let mut pos = 0;

        assert_eq!(
            commit_leb128::read_u32(&bytes, &mut pos, "format version").expect("version"),
            FORMAT_VERSION
        );
    }

    #[rstest]
    fn root_payload_rejects_other_format_version(root_commit_data: RootCommitData) {
        let mut bytes = Vec::new();
        commit_leb128::write_u32(&mut bytes, FORMAT_VERSION + 1);
        serde_json::to_writer(&mut bytes, &root_commit_data).expect("encode json");

        assert!(matches!(
            deserialize_root(&bytes),
            Err(CodecError::DataFormatError(message))
                if message == format!("unsupported format version: {}", FORMAT_VERSION + 1)
        ));
    }
}
