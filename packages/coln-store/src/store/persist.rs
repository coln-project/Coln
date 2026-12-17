// SPDX-FileCopyrightText: 2026 Coln contributors
//
// SPDX-License-Identifier: Apache-2.0 OR MIT

use crate::commit::DataCommit;
use crate::commit::error::CodecError;
use crate::commit::frame::Frame;
use crate::store::error::StoreError;
use crate::store::txn::ReadTxnable;
use crate::store::{ReadTxn, ReadView, Store};

impl Store {
    pub fn encode(&self) -> Result<Vec<u8>, CodecError> {
        self.begin_read().encode()
    }
}

impl ReadTxn {
    pub fn encode(&self) -> Result<Vec<u8>, CodecError> {
        self.read().encode()
    }
}

impl ReadView<'_> {
    /// Every commit framed (see [`crate::commit::header::Header::write`]) and
    /// written back to back, in topological order with the root first:
    ///
    /// `[chunk_header || payload] × commit count`
    ///
    /// There is no store envelope: these are the same bytes as the commits
    /// sent one by one, and the format version lives in the root payload.
    pub fn encode(&self) -> Result<Vec<u8>, CodecError> {
        let data = self.data;
        let mut buf: Vec<u8> = Vec::new();
        Frame::from(data.commits.root_commit()).write(&mut buf);
        for commit in data.commits.iter_topological() {
            Frame::from(commit).write(&mut buf);
        }

        Ok(buf)
    }
}

impl Store {
    /// Decode bytes produced by [`Self::encode`]: the same as
    /// [`Self::try_from_commits_bytes`] with them as one buffer.
    ///
    /// Returns a store initialized from the root and checked data commits that
    /// still need to be applied. No data commits are replayed by this method.
    pub fn decode(data: &[u8]) -> Result<(Self, Vec<DataCommit>), StoreError> {
        Self::try_from_commits_bytes([data])
    }

    #[cfg(feature = "native")]
    /// Restore a store without deriving data or checking rules.
    /// Rejects snapshots whose commits cannot all be applied.
    pub(crate) fn decode_plain(data: &[u8]) -> Result<Self, StoreError> {
        let store = Self::try_from_commit_bytes_plain([data])?;
        if store.data.read().has_pending() {
            return Err(CodecError::DataContentError(
                "store snapshot contains commits that could not be applied".into(),
            )
            .into());
        }
        Ok(store)
    }
}

#[cfg(test)]
mod tests {
    use coln_flir_rs::engine::packed::{StoreScalarValue, StoreTuple};
    use coln_flir_rs::hash::{CommitHash, HASH_SIZE};
    use rstest::{fixture, rstest};

    use std::io::Write;

    use super::*;
    use crate::commit::author::Author;
    use crate::commit::header::{ChunkType, Header};
    use crate::commit::leb128 as commit_leb128;
    use crate::commit::wire::root::FORMAT_VERSION;
    use crate::commit::wire::{CommitData, RootCommitData};
    use crate::ir::Path;
    use crate::pack::id_packer::IdLookup;
    use crate::test_utils::non_empty_root_commit_data;

    #[fixture]
    fn int_store(non_empty_root_commit_data: RootCommitData) -> Store {
        let RootCommitData { ir, coln_def } = non_empty_root_commit_data;
        Store::try_from_ir(&ir, coln_def).expect("store")
    }

    /// Length of the magic at the start of every chunk header.
    const CHUNK_MAGIC_LEN: usize = 4;

    fn frame_chunk(chunk_type: ChunkType, payload: &[u8]) -> Vec<u8> {
        let header = Header::new(chunk_type, payload);
        let mut buf = Vec::new();
        header.write(&mut buf);
        buf.write_all(payload).unwrap();
        buf
    }

    fn read_encoded_chunks(data: &[u8]) -> Vec<(u8, Vec<u8>)> {
        let chunks = Frame::decode_all(data).expect("encoded store");
        chunks
            .into_iter()
            .map(|chunk| {
                let chunk_type = chunk.chunk_type();
                let (_, payload) = chunk.into_parts();
                (u8::from(chunk_type), payload)
            })
            .collect()
    }

    fn is_data_format_error(result: Result<Store, StoreError>) -> bool {
        matches!(
            result,
            Err(err)
                if matches!(
                    &err,
                    StoreError::Encode(CodecError::DataFormatError(_))
                )
        )
    }

    fn is_data_content_error(result: Result<Store, StoreError>) -> bool {
        matches!(
            result,
            Err(err)
                if matches!(
                    &err,
                    StoreError::Encode(CodecError::DataContentError(_))
                )
        )
    }

    #[test]
    fn encode_store_writes_root_commit_chunk() {
        let store = Store::new();
        let bytes = store.encode().unwrap();
        let chunks = read_encoded_chunks(&bytes);
        let read = store.begin_read();
        let root = read.data.commits.root_commit();

        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0].0, u8::from(ChunkType::RootCommit));
        assert_eq!(chunks[0].1, root.payload());
    }

    #[rstest]
    fn encode_store_writes_topological_commit_chunks(#[from(int_store)] store: Store) {
        let table = Path::from("T");
        let mut hashes = Vec::new();
        for value in [99_i32, 100_i32] {
            let mut txn = store.begin_write();
            txn.add(&table, vec![value]).expect("add row");
            hashes.push(txn.commit().expect("commit").commit_hash());
        }

        let expected = {
            let read = store.begin_read();
            let mut expected = vec![(
                u8::from(ChunkType::RootCommit),
                read.data.commits.root_commit().payload().to_vec(),
            )];
            expected.extend(hashes.iter().map(|hash| {
                let commit = read.commit_by_hash(hash).expect("stored commit");
                (u8::from(ChunkType::DataCommit), commit.payload().to_vec())
            }));
            expected
        };
        let bytes = store.encode().unwrap();
        let chunks = read_encoded_chunks(&bytes);

        assert_eq!(chunks, expected);
    }

    #[test]
    fn store_decode_rejects_unsupported_version() {
        let bytes = Store::new().encode().unwrap();
        let root_payload = read_encoded_chunks(&bytes)
            .into_iter()
            .next()
            .expect("root chunk")
            .1;
        let mut pos = 0;
        let version = commit_leb128::read_u32(&root_payload, &mut pos, "format version")
            .expect("root payload starts with its format version");
        assert_eq!(version, FORMAT_VERSION);

        let mut payload = Vec::new();
        commit_leb128::write_u32(&mut payload, 999);
        payload.write_all(&root_payload[pos..]).unwrap();
        let bytes = frame_chunk(ChunkType::RootCommit, &payload);

        assert!(matches!(
            Store::decode_plain(&bytes),
            Err(StoreError::Encode(CodecError::DataFormatError(message)))
                if message == "unsupported format version: 999"
        ));
    }

    #[test]
    fn store_decode_rejects_unknown_chunk_type() {
        let mut chunk = frame_chunk(ChunkType::RootCommit, &[]);
        // Skip the chunk magic and checksum to replace the type tag.
        chunk[8] = 99;

        assert!(matches!(
            Store::decode_plain(&chunk),
            Err(StoreError::Encode(CodecError::DataFormatError(message)))
                if message == "unknown chunk type 99"
        ));
    }

    #[test]
    fn store_decode_rejects_truncated_chunk() {
        let bytes = Store::new().encode().unwrap();
        let truncated = &bytes[..bytes.len() - 1];

        assert!(is_data_format_error(Store::decode_plain(truncated)));
    }

    #[test]
    fn store_decode_rejects_partial_chunk_after_chunks() {
        let mut bytes = Store::new().encode().unwrap();
        bytes.push(0x47); // partial chunk: not even a full magic

        assert!(is_data_format_error(Store::decode_plain(&bytes)));
    }

    #[test]
    fn store_decode_rejects_flipped_checksum_byte() {
        let bytes = Store::new().encode().expect("encode store");
        assert!(
            Store::decode_plain(&bytes).is_ok(),
            "baseline store should decode"
        );

        let mut corrupted = bytes.clone();
        // Skip the 4-byte chunk magic to land on the stored checksum.
        let checksum_byte = CHUNK_MAGIC_LEN;
        corrupted[checksum_byte] ^= 0xFF;

        let err = Store::decode_plain(&corrupted).expect_err("checksum mismatch");
        assert!(matches!(
            err,
            StoreError::Encode(CodecError::ChecksumMismatch)
        ));
    }

    #[test]
    fn store_decode_rejects_flipped_chunk_magic_byte() {
        let bytes = Store::new().encode().expect("encode store");
        assert!(
            Store::decode_plain(&bytes).is_ok(),
            "baseline store should decode"
        );

        let mut corrupted = bytes.clone();
        corrupted[0] ^= 0xFF;

        assert!(is_data_format_error(Store::decode_plain(&corrupted)));
    }

    #[test]
    fn store_decode_rejects_multiple_roots() {
        let bytes = Store::new().encode().unwrap();
        let root_payload = read_encoded_chunks(&bytes)
            .into_iter()
            .next()
            .expect("root chunk")
            .1;
        let framed = frame_chunk(ChunkType::RootCommit, &root_payload);
        let bytes = [framed.clone(), framed].concat();

        assert!(is_data_format_error(Store::decode_plain(&bytes)));
    }

    #[test]
    fn store_decode_rejects_missing_dependency() {
        let root_bytes = Store::new().encode().unwrap();
        let root_chunk = read_encoded_chunks(&root_bytes)
            .into_iter()
            .next()
            .expect("root chunk");
        let missing = CommitHash([0xff; HASH_SIZE]);
        let commit = DataCommit::from_commit_data(
            CommitData::new(vec![missing], Author::foo(), 42, None, vec![]),
            |_| None,
        )
        .expect("commit with missing dependency");
        let bytes = [
            frame_chunk(ChunkType::RootCommit, &root_chunk.1),
            frame_chunk(ChunkType::DataCommit, commit.payload()),
        ]
        .concat();

        assert!(is_data_content_error(Store::decode_plain(&bytes)));
    }

    #[test]
    fn store_round_trip_empty() {
        let store = Store::new();
        let root = store.begin_read().data.commits.root_commit().hash();

        let bytes = store.encode().unwrap();
        let restored = Store::decode_plain(&bytes).unwrap();

        assert_eq!(restored.table_count(), 0);
        let read = restored.begin_read();
        assert_eq!(read.data.commits.root_commit().hash(), root);
        assert_eq!(read.heads(), vec![root]);
    }

    #[rstest]
    fn store_round_trip_replays_commits_and_preserves_graph(#[from(int_store)] store: Store) {
        let root = store.begin_read().data.commits.root_commit().hash();
        let table = Path::from("T");
        let mut txn = store.begin_write();
        let live_id = txn.add(&table, vec![99_i32]).expect("add row");
        let commit = txn.commit().expect("commit").commit_hash();
        let row_id = store.begin_read().promote_one(live_id, commit);

        let bytes = store.encode().unwrap();
        let restored = Store::decode_plain(&bytes).unwrap();

        let read = restored.begin_read();
        let packed = read
            .id_lookup()
            .packed(&row_id)
            .expect("restored store interned the commit hash");
        assert_eq!(
            read.row_by_id(&table, &packed),
            Some(StoreTuple::from(vec![
                StoreScalarValue::RowId(packed),
                StoreScalarValue::I32(99),
            ]))
        );
        assert_eq!(
            read.commit_by_hash(&commit).expect("restored commit").deps,
            vec![root]
        );
        assert_eq!(read.heads(), vec![commit]);
    }

    #[test]
    fn store_decode_rejects_missing_root() {
        assert!(is_data_format_error(Store::decode_plain(&[])));
    }

    #[test]
    fn store_decode_rejects_bad_magic() {
        assert!(is_data_format_error(Store::decode_plain(b"XXXX________")));
    }

    #[test]
    fn store_decode_rejects_truncated_input() {
        assert!(Store::decode_plain(b"GM").is_err());
        assert!(Store::decode_plain(b"GMcm").is_err());
    }

    /// Every commit of `store`, each framed in its own buffer, as a peer
    /// would receive them.
    fn commit_buffers(store: &Store) -> Vec<Vec<u8>> {
        let read = store.begin_read();
        let commits = &read.data.commits;
        std::iter::once(Frame::from(commits.root_commit()).encoded())
            .chain(commits.iter_topological().map(|c| Frame::from(c).encoded()))
            .collect()
    }

    fn two_commit_store(store: Store) -> Store {
        let table = Path::from("T");
        for value in [99_i32, 100_i32] {
            let mut txn = store.begin_write();
            txn.add(&table, vec![value]).expect("add row");
            txn.commit().expect("commit");
        }
        store
    }

    #[rstest]
    fn encoded_store_is_its_commits_back_to_back(#[from(int_store)] store: Store) {
        let store = two_commit_store(store);

        assert_eq!(store.encode().unwrap(), commit_buffers(&store).concat());
    }

    #[rstest]
    fn store_loads_alike_from_one_buffer_or_one_per_commit(#[from(int_store)] store: Store) {
        let store = two_commit_store(store);
        let encoded = store.encode().unwrap();

        let whole = Store::try_from_commit_bytes_plain([&encoded]).expect("one buffer");
        let split =
            Store::try_from_commit_bytes_plain(commit_buffers(&store)).expect("one per commit");

        assert_eq!(whole.encode().unwrap(), encoded);
        assert_eq!(split.encode().unwrap(), encoded);
    }

    #[rstest]
    fn encoded_store_applies_onto_a_store_with_the_same_root(#[from(int_store)] store: Store) {
        let store = two_commit_store(store);
        let encoded = store.encode().unwrap();
        let root_only = commit_buffers(&store).swap_remove(0);
        let mut restored = Store::try_from_commit_bytes_plain([root_only]).expect("root");

        restored
            .apply_chunk_bytes_plain([encoded.clone()])
            .expect("apply encoded store");

        assert_eq!(restored.encode().unwrap(), encoded);
    }
}
