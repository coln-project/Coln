// SPDX-FileCopyrightText: 2026 Coln contributors
//
// SPDX-License-Identifier: Apache-2.0 OR MIT

pub mod author;
pub mod chunk;
pub mod error;
pub(crate) mod frame;
pub mod graph;
pub(crate) mod hash_dict;
pub mod header;
pub(crate) mod leb128;
pub(crate) mod utils;
pub mod wire;

use std::{borrow::Cow, marker::PhantomData};

use coln_flir_rs::{
    engine::tx::{TxRowId, TxScalarValue},
    hash::CommitHash,
};

use crate::{
    commit::{
        author::Author,
        error::CodecError,
        hash_dict::HashMapper,
        header::{ChunkType, Header},
        wire::{CommitData, RootCommitData},
    },
    ir::Path,
    op::PendingOp,
    op::PublicOp,
    table::{TableMeta, TableOid},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Root;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Data;

// TODO consider unifying this with chunk, right now it's a bit of a mess when a
// TODO chunk is used or a commit should be used

/// A commit: canonical payload bytes, content hash, and parsed metadata.
///
/// Same broad shape as Automerge’s `Change`: payload bytes plus decoded
/// metadata. Like Automerge, ops stay encoded in the payload and are decoded
/// on demand (see [`Commit::resolved_ops`]); only the small metadata fields
/// are kept decoded. This keeps the commit graph from retaining a second,
/// decoded copy of every op.
///
/// [`Commit::bytes`] holds the payload only. [`Commit::header`] retains the
/// parsed or derived chunk header, and [`frame::Frame`] owns framed byte encoding.
/// The hash is
/// `blake3(chunk_type:u8 || data_len:u64_le || payload)`, computed over the
/// payload, so verifying a loaded commit is re-running
/// [`crate::commit::header::hash`] on [`Commit::payload`] and comparing to
/// [`Commit::hash`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Commit<'a, T> {
    /// Canonical payload bytes (the chunk body, without the header).
    bytes: Cow<'a, [u8]>,
    pub(crate) header: Header,
    pub author: Author,
    /// Commit hashes referenced by op ids, dictionary order on the wire.
    /// Does not store the hash of this transaction, which would be stored in header
    pub other_hashes: Vec<CommitHash>,
    /// parents of this commit
    pub deps: Vec<CommitHash>,
    /// Identifier of the commit author. Currently a placeholder of all zeros.
    pub timestamp: i64,
    pub message: Option<String>,
    pub num_ops: usize, // not serialised to bytes
    marker: PhantomData<T>,
}

pub type DataCommit = Commit<'static, Data>;
pub type RootCommit = Commit<'static, Root>;

impl RootCommit {
    /// Creating the commit data structure from the deserialized root data
    pub(crate) fn from_root_data(root: &RootCommitData) -> Result<Self, CodecError> {
        let bytes = wire::serialize_root(root)?;

        Ok(Self::from_root_bytes(bytes))
    }

    fn from_root_payload(header: Header, bytes: Vec<u8>) -> Self {
        Commit {
            bytes: Cow::Owned(bytes),
            header,
            deps: vec![],
            author: Author::foo(),
            timestamp: 0,
            message: None,
            other_hashes: vec![],
            num_ops: 0, // root commit does not have operations
            marker: PhantomData,
        }
    }

    fn from_root_bytes(bytes: Vec<u8>) -> Self {
        let header = Header::new(ChunkType::RootCommit, &bytes);
        Self::from_root_payload(header, bytes)
    }

    pub(crate) fn root_payload(&self) -> RootCommitData {
        wire::deserialize_root(self.payload()).expect("stored root commit contains valid data")
    }
}

impl DataCommit {
    pub(crate) fn from_commit_data<'s, F>(
        mut data: CommitData,
        table_meta_for: F,
    ) -> Result<Self, CodecError>
    where
        F: Fn(TableOid) -> Option<TableMeta<'s>>,
    {
        let mut hash_mapper = HashMapper::new();
        collect_op_hashes(&data.pending, &mut hash_mapper);
        data.other_hashes = hash_mapper.hashes().to_vec();
        let bytes = wire::serialize(&data, &hash_mapper, table_meta_for)?;
        Ok(Self::from_commit_bytes(bytes, data))
    }

    fn from_commit_bytes(bytes: Vec<u8>, data: CommitData) -> Self {
        let header = Header::new(ChunkType::DataCommit, &bytes);
        Self::from_commit_payload(header, bytes, data)
    }

    fn from_commit_payload(header: Header, bytes: Vec<u8>, data: CommitData) -> Self {
        Commit {
            bytes: Cow::Owned(bytes),
            header,
            deps: data.deps,
            author: data.author,
            timestamp: data.timestamp,
            message: data.message,
            other_hashes: data.other_hashes,
            num_ops: data.pending.len(),
            marker: PhantomData,
        }
    }

    /// Ops of this commit with row ids resolved against the commit hash.
    ///
    /// Ops are not retained in decoded form: this re-decodes them from the
    /// canonical payload, so the returned iterator owns its data and borrows
    /// neither the commit nor `table_meta_for`, hence the 'static.
    pub(crate) fn resolved_ops<'s, F>(&self, table_meta_for: F) -> Result<Vec<PublicOp>, CodecError>
    where
        F: Fn(&Path) -> Option<TableMeta<'s>>,
    {
        let hash = self.hash();
        let pending = wire::deserialize(self.payload(), table_meta_for)?.pending;
        Ok(pending
            .into_iter()
            .map(move |pending| pending.resolve(hash))
            .collect())
    }
}

impl<'a, T> Commit<'a, T> {
    pub fn hash(&self) -> CommitHash {
        self.header.hash
    }

    /// Canonical payload bytes: the slice that [`hash`](crate::commit::header::hash) is run on.
    pub fn payload(&self) -> &[u8] {
        self.bytes.as_ref()
    }

    /// Consumes the commit and returns its payload as bytes
    pub fn into_bytes(self) -> Vec<u8> {
        self.bytes.into_owned()
    }
}

// collects all the hashes that are mentioned in the ops.
fn collect_op_hashes(pending: &[PendingOp], hash_mapper: &mut HashMapper) {
    for op in pending {
        for value in op.column_values() {
            if let TxScalarValue::RowId(TxRowId::Existing(row_id)) = value {
                hash_mapper.insert(row_id.commit);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use coln_flir_rs::engine::schema_store::SchemaStore;
    use coln_flir_rs::engine::{
        public::{PublicRowId, PublicScalarValue},
        tx::{PendingRowId, TxRowId, TxScalarValue},
    };
    use coln_flir_rs::hash::HASH_SIZE;
    use coln_flir_rs::ir::Schema;
    use rstest::{fixture, rstest};

    use super::*;
    use crate::commit::{chunk::Chunk, frame::Frame, header::hash};
    use crate::ir::{BuiltinTy, ColType, ColumnEntry, Path};
    use crate::table::{TableMeta, TableOid};
    use crate::test_utils::{
        id_col_type, id_schema, int_schema, non_empty_root_commit_data, schema_store,
    };

    fn zero_hash() -> CommitHash {
        CommitHash([0u8; HASH_SIZE])
    }

    /// Two realms, as both declare a table `T`: the payload realm with an int
    /// `T` (oid 0) and a mixed `U.V` (oid 1), and one whose `T` (oid 0) is a
    /// pair of entity references.
    struct TestTableMetadata {
        payload: SchemaStore,
        entity_pair: SchemaStore,
    }

    impl TestTableMetadata {
        const PAYLOAD_TABLES: [&str; 2] = ["T", "U.V"];

        fn meta<'a>(schemas: &'a SchemaStore, path: &str, oid: TableOid) -> TableMeta<'a> {
            let path = Path::from(path);
            let schema = schemas.referenceable(&path).expect("declared test table");
            TableMeta::new(path, oid, schema)
        }

        fn int_for_oid(&self, oid: TableOid) -> Option<TableMeta<'_>> {
            (oid == 0).then(|| Self::meta(&self.payload, "T", 0))
        }

        fn payload_for_oid(&self, oid: TableOid) -> Option<TableMeta<'_>> {
            let path = Self::PAYLOAD_TABLES.get(oid)?;
            Some(Self::meta(&self.payload, path, oid))
        }

        fn payload_for_path(&self, path: &Path) -> Option<TableMeta<'_>> {
            let oid = Self::PAYLOAD_TABLES
                .iter()
                .position(|table| Path::from(*table) == *path)?;
            self.payload_for_oid(oid)
        }

        fn entity_pair_for_oid(&self, oid: TableOid) -> Option<TableMeta<'_>> {
            (oid == 0).then(|| Self::meta(&self.entity_pair, "T", 0))
        }
    }

    #[fixture]
    fn table_metadata(
        #[from(int_schema)]
        #[with(vec!["c0"], None)]
        int_schema: Schema,
        #[from(id_schema)]
        #[with(
            vec!["c0", "c1"],
            None,
            id_col_type(Path::from("T.E"))
        )]
        entity_pair_schema: Schema,
    ) -> TestTableMetadata {
        let mut mixed_schema = entity_pair_schema.clone();
        mixed_schema.columns.push(ColumnEntry {
            path: Path::from("c2"),
            col_type: ColType::BuiltinTy {
                builtin_ty: BuiltinTy::BuiltinStr,
            },
        });

        TestTableMetadata {
            payload: schema_store([
                (Path::from("T"), int_schema),
                (Path::from("U.V"), mixed_schema),
            ]),
            entity_pair: schema_store([(Path::from("T"), entity_pair_schema)]),
        }
    }

    fn data(
        deps: Vec<CommitHash>,
        author: Author,
        timestamp: i64,
        message: Option<&str>,
        pending: Vec<PendingOp>,
    ) -> CommitData {
        CommitData::new(deps, author, timestamp, message.map(str::to_owned), pending)
    }

    #[rstest]
    fn decode_root_preserves_payload_and_hash(non_empty_root_commit_data: RootCommitData) {
        let original = Commit::from_root_data(&non_empty_root_commit_data).expect("build root");

        let bytes = Frame::from(&original).encoded();
        let [chunk] = <[Frame; 1]>::try_from(Frame::decode_all(&bytes).expect("decode root chunk"))
            .expect("one frame");
        let decoded = Chunk::from_frame(chunk, |_| None).expect("decode root");

        let Chunk::Root(decoded) = decoded else {
            panic!("expected a root commit");
        };
        assert_eq!(decoded.header.chunk_type, ChunkType::RootCommit);
        assert_eq!(decoded.hash(), original.hash());
        assert_eq!(decoded.payload(), original.payload());
        assert!(decoded.deps.is_empty());
    }

    #[rstest]
    fn decode_data_preserves_payload_metadata_and_ops(table_metadata: TestTableMetadata) {
        let dep = zero_hash();
        let deps = vec![dep];
        let rid = PublicRowId {
            commit: dep,
            counter: 7,
        };
        let pending = vec![
            PendingOp::add_pending(PendingRowId(0), 0, vec![1i32].into()),
            PendingOp::add_pending(
                PendingRowId(1),
                1,
                vec![
                    TxScalarValue::RowId(TxRowId::Existing(rid)),
                    TxScalarValue::RowId(TxRowId::Pending(PendingRowId(0))),
                    TxScalarValue::String("x".into()),
                ]
                .into(),
            ),
        ];
        let original = Commit::from_commit_data(
            data(deps.clone(), Author::foo(), 42, Some("hi"), pending.clone()),
            |oid| table_metadata.payload_for_oid(oid),
        )
        .expect("build commit");

        let bytes = Frame::from(&original).encoded();
        let [chunk] =
            <[Frame; 1]>::try_from(Frame::decode_all(&bytes).expect("decode commit chunk"))
                .expect("one frame");
        let decoded = Chunk::from_frame(chunk, |path| table_metadata.payload_for_path(path))
            .expect("decode commit");

        let Chunk::Data(decoded) = decoded else {
            panic!("expected a data commit");
        };
        assert_eq!(decoded.header.chunk_type, ChunkType::DataCommit);
        assert_eq!(decoded.hash(), original.hash());
        assert_eq!(decoded.payload(), original.payload());
        assert_eq!(decoded.deps, deps);
        assert_eq!(decoded.timestamp, 42);
        assert_eq!(decoded.message.as_deref(), Some("hi"));
        assert_eq!(decoded.other_hashes, vec![dep]);

        // Ops are decoded from the payload on demand and resolve against the
        // commit hash.
        let hash = decoded.hash();
        let expected: Vec<PublicOp> = pending.into_iter().map(|op| op.resolve(hash)).collect();
        let got: Vec<PublicOp> = decoded
            .resolved_ops(|path| table_metadata.payload_for_path(path))
            .expect("resolve ops");
        assert_eq!(got, expected);
        assert_eq!(got[0].id(), PendingRowId(0).resolve(hash));
        assert!(got[1].is_add(), "expected an add operation");
        assert_eq!(
            &got[1].tuple()[..],
            &[
                PublicScalarValue::RowId(PendingRowId(1).resolve(hash)),
                PublicScalarValue::RowId(rid),
                PublicScalarValue::RowId(PendingRowId(0).resolve(hash)),
                PublicScalarValue::String("x".into()),
            ]
        );
    }

    #[test]
    fn build_produces_stable_hash() {
        let deps = vec![zero_hash()];
        let pending: Vec<PendingOp> = vec![];
        let a = Commit::from_commit_data(
            data(deps.clone(), Author::foo(), 0, None, pending.clone()),
            |_| None,
        )
        .expect("build a");
        let b = Commit::from_commit_data(data(deps, Author::foo(), 0, None, pending), |_| None)
            .expect("build b");
        assert_eq!(a.hash(), b.hash());
    }

    #[test]
    fn different_timestamps_produce_different_hashes() {
        let pending: Vec<PendingOp> = vec![];
        let a = Commit::from_commit_data(
            data(vec![], Author::foo(), 1, None, pending.clone()),
            |_| None,
        )
        .expect("build a");
        let b = Commit::from_commit_data(data(vec![], Author::foo(), 2, None, pending), |_| None)
            .expect("build b");
        assert_ne!(a.hash(), b.hash());
    }

    #[test]
    fn different_messages_produce_different_hashes() {
        let pending: Vec<PendingOp> = vec![];
        let a = Commit::from_commit_data(
            data(vec![], Author::foo(), 0, Some("hello"), pending.clone()),
            |_| None,
        )
        .expect("build a");
        let b = Commit::from_commit_data(
            data(vec![], Author::foo(), 0, Some("world"), pending),
            |_| None,
        )
        .expect("build b");
        assert_ne!(a.hash(), b.hash());
    }

    #[test]
    fn different_authors_produce_different_hashes() {
        let pending: Vec<PendingOp> = vec![];
        let a = Commit::from_commit_data(
            data(
                vec![],
                Author::from(vec![0u8; 32]),
                0,
                None,
                pending.clone(),
            ),
            |_| None,
        )
        .expect("build a");
        let b = Commit::from_commit_data(
            data(vec![], Author::from(vec![1u8; 32]), 0, None, pending),
            |_| None,
        )
        .expect("build b");
        assert_ne!(a.hash(), b.hash());
    }

    #[rstest]
    fn different_ops_produce_different_hashes(table_metadata: TestTableMetadata) {
        let op = PendingOp::add_pending(PendingRowId(0), 0, vec![42].into());
        let a = Commit::from_commit_data(data(vec![], Author::foo(), 0, None, vec![op]), |oid| {
            table_metadata.int_for_oid(oid)
        })
        .expect("build a");

        let op2 = PendingOp::add_pending(PendingRowId(0), 0, vec![99].into());
        let b = Commit::from_commit_data(data(vec![], Author::foo(), 0, None, vec![op2]), |oid| {
            table_metadata.int_for_oid(oid)
        })
        .expect("build b");

        assert_ne!(a.hash(), b.hash());
    }

    #[test]
    fn hash_is_function_of_bytes() {
        let pending: Vec<PendingOp> = vec![];
        let commit =
            Commit::from_commit_data(data(vec![], Author::foo(), 0, None, pending), |_| None)
                .expect("build commit");
        let expected = hash(ChunkType::DataCommit, commit.payload());
        assert_eq!(commit.hash(), expected);
    }

    #[rstest]
    fn root_commit_wraps_and_decodes_root_payload(non_empty_root_commit_data: RootCommitData) {
        let commit = Commit::from_root_data(&non_empty_root_commit_data).expect("build root");

        assert_eq!(commit.header.chunk_type, ChunkType::RootCommit);
        assert!(commit.deps.is_empty());
        assert_eq!(commit.hash(), hash(ChunkType::RootCommit, commit.payload()));

        let decoded = commit.root_payload();
        let ir = &decoded.ir;
        assert_eq!(ir.tables.len(), 1);
        assert_eq!(ir.tables[0].path, Path::from("T"));
        assert_eq!(
            ir.tables[0].table.columns,
            int_schema(vec!["c0"], Some(vec![0])).columns
        );
        assert_eq!(ir.tables[0].table.primary_key, Some(vec![0]));
        assert_eq!(ir.rules.len(), 1);
        assert_eq!(ir.rules[0].path, Path::from("T.non_negative"));
    }

    #[rstest]
    fn build_records_metadata_and_pending_ops(table_metadata: TestTableMetadata) {
        let dep = zero_hash();
        let deps = vec![dep];
        let author = Author::foo();
        let rid = PublicRowId {
            commit: dep,
            counter: 7,
        };
        let op0 = PendingOp::add_pending(PendingRowId(0), 0, vec![1i32].into());
        let op1 = PendingOp::add_pending(
            PendingRowId(1),
            1,
            vec![
                TxScalarValue::RowId(TxRowId::Existing(rid)),
                TxScalarValue::RowId(TxRowId::Pending(PendingRowId(0))),
                TxScalarValue::String("x".into()),
            ]
            .into(),
        );
        let pending = vec![op0, op1];
        let commit = Commit::from_commit_data(
            data(deps.clone(), author, 42, Some("hi"), pending.clone()),
            |oid| table_metadata.payload_for_oid(oid),
        )
        .expect("build commit");

        assert_eq!(commit.deps, deps);
        assert_eq!(commit.timestamp, 42);
        assert_eq!(commit.message.as_deref(), Some("hi"));
        assert_eq!(commit.other_hashes, vec![dep]);
        assert_eq!(
            wire::data::deserialize(commit.payload(), |path| {
                table_metadata.payload_for_path(path)
            })
            .expect("decode payload")
            .pending,
            pending,
            "ops live in the payload, decodable on demand"
        );
        assert!(!commit.payload().is_empty());
    }

    #[rstest]
    fn payload_decode_round_trips_columnar_commit(table_metadata: TestTableMetadata) {
        let dep = zero_hash();
        let deps = vec![dep];
        let author = Author::foo();
        let rid = PublicRowId {
            commit: dep,
            counter: 7,
        };
        let op0 = PendingOp::add_pending(PendingRowId(0), 0, vec![1i32].into());
        let op1 = PendingOp::add_pending(
            PendingRowId(1),
            1,
            vec![
                TxScalarValue::RowId(TxRowId::Existing(rid)),
                TxScalarValue::RowId(TxRowId::Pending(PendingRowId(0))),
                TxScalarValue::String("x".into()),
            ]
            .into(),
        );
        let pending = vec![op0, op1];
        let commit =
            Commit::from_commit_data(data(deps, author, 42, Some("hi"), pending.clone()), |oid| {
                table_metadata.payload_for_oid(oid)
            })
            .expect("build commit");

        let got = wire::data::deserialize(commit.payload(), |path| {
            table_metadata.payload_for_path(path)
        })
        .expect("decode commit");
        assert_eq!(got.deps, commit.deps);
        assert_eq!(got.author, commit.author);
        assert_eq!(got.timestamp, commit.timestamp);
        assert_eq!(got.message, commit.message);
        assert_eq!(got.other_hashes, commit.other_hashes);
        assert_eq!(got.pending, pending);
    }

    #[rstest]
    fn other_hashes_contain_right_hashes(table_metadata: TestTableMetadata) {
        let ha = CommitHash([1u8; HASH_SIZE]);
        let hb = CommitHash([2u8; HASH_SIZE]);
        let rid_a = PublicRowId {
            commit: ha,
            counter: 0,
        };
        let rid_b = PublicRowId {
            commit: hb,
            counter: 3,
        };
        // also point to ha
        let rid_a_later = PublicRowId {
            commit: ha,
            counter: 99,
        };

        let op0 = PendingOp::add_pending(
            PendingRowId(0),
            0,
            vec![
                TxScalarValue::RowId(TxRowId::Existing(rid_a)),
                TxScalarValue::RowId(TxRowId::Existing(rid_a)),
            ]
            .into(),
        );
        let op1 = PendingOp::add_pending(
            PendingRowId(1),
            0,
            vec![
                TxScalarValue::RowId(TxRowId::Existing(rid_b)),
                TxScalarValue::RowId(TxRowId::Existing(rid_a_later)),
            ]
            .into(),
        );
        let commit = Commit::from_commit_data(
            data(vec![], Author::foo(), 0, None, vec![op0, op1]),
            |oid| table_metadata.entity_pair_for_oid(oid),
        )
        .expect("build commit");
        assert_eq!(
            commit.other_hashes,
            vec![ha, hb],
            "hash dict lists each referenced commit once, in first-seen order"
        );

        let op_int = PendingOp::add_pending(PendingRowId(0), 0, vec![42].into());
        let no_row_refs =
            Commit::from_commit_data(data(vec![], Author::foo(), 0, None, vec![op_int]), |oid| {
                table_metadata.int_for_oid(oid)
            })
            .expect("build");
        assert!(
            no_row_refs.other_hashes.is_empty(),
            "no Existing row refs → empty hash dictionary"
        );
    }
}
