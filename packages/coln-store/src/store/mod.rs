// SPDX-FileCopyrightText: 2026 Coln contributors
//
// SPDX-License-Identifier: Apache-2.0 OR MIT

mod catalog;
pub mod commit;
mod data;
pub mod error;
mod persist;
mod rebuild;
pub mod txn;

use std::collections::HashMap;
use std::sync::Arc;

use coln_flir_rs::engine::schema_store::LawSchema;
use coln_flir_rs::engine::{schema_store::SchemaStore, schema_table::ColnDef};
use parking_lot::RwLock;
use tracing::info;

use crate::commit::chunk::Chunk;
use crate::commit::error::CodecError;
use crate::commit::frame::Frame;
use crate::commit::graph::CommitGraph;
use crate::commit::wire::RootCommitData;
use crate::commit::{DataCommit, RootCommit};
use crate::ir::{self, FlatRealm};
use crate::pack::IdPacker;
pub use crate::pack::id_packer::IdLookup;
use crate::rowing::Rowing;
use crate::store::catalog::Catalog;
use crate::store::data::StoreData;
use crate::store::error::StoreError;
pub use crate::store::txn::{ReadTxn, ReadView, WriteTxn};
use crate::table::{Table, TableMeta, TableOid};

#[derive(Debug)]
pub struct Store {
    catalog: Arc<Catalog>,
    data: Arc<RwLock<StoreData>>,
}

impl Store {
    // Constructors and basic accessors

    /// # Panics
    ///
    /// If we fail to start Coln Query, which is probably a fatal problem
    pub fn new() -> Self {
        let ir = FlatRealm {
            tables: Vec::new(),
            definitions: Vec::new(),
            rules: Vec::new(),
        };
        let empty_colndef = ColnDef {
            theory: String::new(),
            realm: String::new(),
        };
        Self::try_from_ir(&ir, empty_colndef).expect("empty root commit should build")
    }

    // create stores from theory

    /// Builds an empty [`Table`] for every table `ir` declares, with oids in
    /// order of declaration. The schemas are derived once into a [`SchemaStore`];
    /// `ir` itself is kept unchanged as the root commit's payload.
    pub fn try_from_ir(ir: &FlatRealm, coln_def: ColnDef) -> Result<Self, StoreError> {
        info!(
            table_count = ir.tables.len(),
            rule_count = ir.rules.len(),
            "building store from theory"
        );

        let schemas = SchemaStore::try_from(ir)?;
        let mut path_to_oid = HashMap::new();
        let mut tables = HashMap::new();

        for (oid, entry) in ir.tables.iter().enumerate() {
            let table = Table::new(
                entry.path.clone(),
                oid,
                &schemas
                    .referenceable(&entry.path)
                    .expect("ir tables consistent with SchemaStore"),
            );
            path_to_oid.insert(entry.path.clone(), oid);
            tables.insert(oid, table);
        }

        let root_data = RootCommitData::new(ir.clone(), coln_def);
        let commits = Self::graph_with_root_commit(&root_data)?;

        let data = Arc::new(RwLock::new(StoreData {
            tables,
            id_packer: IdPacker::new(),
            commits,
            rowing: Rowing::new(),
            pending_commits: Vec::new(),
        }));

        Ok(Self {
            catalog: Arc::new(Catalog {
                path_to_oid,
                root_data,
                schemas,
            }),
            data,
        })
    }

    fn graph_with_root_commit(root_commit: &RootCommitData) -> Result<CommitGraph, CodecError> {
        Ok(CommitGraph::new(RootCommit::from_root_data(root_commit)?))
    }

    // Creating a store from bytes

    /// Takes some bytes that _contain_ the root commits
    /// Attempt to create a [`Store`] out of it, and also the other commits left
    /// to be applied. Callers need to make a [`CommitBatch`] out of it, and apply
    /// We cannot just apply the commits here because it might involve query
    /// engine to derive new data
    ///
    /// Each buffer holds one or more framed commits back to back, so the
    /// output of [`Self::encode`] and commits received one by one are read
    /// alike. The returned data commits are decoded against the root's
    /// schemas and have their dependencies checked.
    pub fn try_from_commits_bytes(
        bytes: impl IntoIterator<Item = impl AsRef<[u8]>>,
    ) -> Result<(Self, Vec<DataCommit>), StoreError> {
        let mut frames = Vec::new();
        for bytes in bytes {
            frames.extend(Frame::decode_all(bytes.as_ref())?);
        }
        let (roots, frames): (Vec<_>, Vec<_>) = frames.into_iter().partition(Frame::is_root);
        let root = match <[Frame; 1]>::try_from(roots) {
            Ok([root]) => root,
            Err(roots) if roots.is_empty() => {
                return Err(
                    CodecError::DataFormatError("commit graph has no root commit".into()).into(),
                );
            }
            Err(_) => {
                return Err(CodecError::DataFormatError(
                    "commit graph has multiple root commits".into(),
                )
                .into());
            }
        };

        let Chunk::Root(root_commit) = Chunk::from_frame(root, |_| None)? else {
            unreachable!("root frames were selected above");
        };
        let root_payload = root_commit.root_payload();
        let mut store = Store::try_from_ir(&root_payload.ir, root_payload.coln_def)?;

        let commits = frames
            .into_iter()
            .map(|frame| {
                match Chunk::from_frame(frame, |path| {
                    store
                        .resolve_table(path)
                        .and_then(|oid| store.table_meta(oid))
                })? {
                    Chunk::Data(commit) => Ok(commit),
                    Chunk::Root(_) => unreachable!("root frames were split off above"),
                }
            })
            .collect::<Result<Vec<_>, StoreError>>()?;

        let data = Arc::get_mut(&mut store.data)
            .expect("new store data is not shared")
            .get_mut();
        data.commits = CommitGraph::new(root_commit);
        data.check_commit_deps(commits.iter())?;
        Ok((store, commits))
    }
}

#[cfg(feature = "native")]
impl Store {
    // To apply bytes to store, but without deriving new data
    // mostly for testing and repl

    /// Restores a store from commit bytes without running the query engine.
    /// Derived data and rule checks are skipped. Commits with missing dependencies
    /// remain pending until their parents arrive.
    pub fn try_from_commit_bytes_plain(
        bytes: impl IntoIterator<Item = impl AsRef<[u8]>>,
    ) -> Result<Self, StoreError> {
        let (mut store, commits) = Self::try_from_commits_bytes(bytes)?;
        store.apply_commits_plain(commits)?;
        Ok(store)
    }

    /// Decodes and applies commit bytes without running the query engine.
    /// Schema validation still applies. Commits with missing dependencies remain
    /// pending and are retried on the next plain apply call.
    pub(crate) fn apply_chunk_bytes_plain(
        &mut self,
        bytes: impl IntoIterator<Item = Vec<u8>>,
    ) -> Result<(), StoreError> {
        self.prepare_commit_bytes(bytes)?.apply_plain()
    }

    pub(crate) fn apply_commits_plain(
        &mut self,
        commits: impl IntoIterator<Item = DataCommit>,
    ) -> Result<(), StoreError> {
        self.prepare_commits(commits, true)?.apply_plain()
    }
}

impl Store {
    // Catalog access, no lock needed

    pub fn resolve_table(&self, path: &ir::Path) -> Option<TableOid> {
        self.catalog.resolve_table(path)
    }

    pub fn table_count(&self) -> usize {
        self.catalog.table_count()
    }

    pub fn laws(&self) -> impl Iterator<Item = (&ir::Path, &LawSchema)> {
        self.catalog.laws()
    }

    pub fn json_ir(&self) -> String {
        self.catalog.json_ir()
    }

    pub fn ir(&self) -> &ir::FlatRealm {
        self.catalog.ir()
    }

    /// The schema of every entity the [IR](Self::ir) declares. Cheap to
    /// clone, as all clones share the same schemas.
    pub fn schemas(&self) -> &SchemaStore {
        self.catalog.schemas()
    }

    pub fn coln_def(&self) -> &ColnDef {
        self.catalog.coln_def()
    }

    pub fn table_meta(&self, oid: TableOid) -> Option<TableMeta<'_>> {
        self.catalog.table_meta(oid)
    }
}

impl Store {
    // for debugging and testing and experiments

    #[cfg(feature = "native")]
    // used in SQL mode only
    pub(crate) fn create_table(
        &mut self,
        path: ir::Path,
        schema: ir::Schema,
    ) -> Result<TableOid, StoreError> {
        // Owned transactions can remain alive during a mutable borrow of Store.
        let catalog = Arc::get_mut(&mut self.catalog).ok_or(StoreError::StoreInUse)?;
        let data = Arc::get_mut(&mut self.data)
            .ok_or(StoreError::StoreInUse)?
            .get_mut();

        // Build the new root commit and schemas before mutating, so a codec
        // or schema error leaves the store unchanged.
        let oid = data.tables.len();
        let mut ir = catalog.ir().clone();
        ir.tables.push(ir::TableEntry {
            path: path.clone(),
            table: schema.clone(),
        });
        let schemas = SchemaStore::try_from(&ir)?;
        let root_data = RootCommitData::new(ir, catalog.root_data.coln_def.clone());
        let commits = Self::graph_with_root_commit(&root_data)?;

        let table = Table::new(path.clone(), oid, &schemas.referenceable(&path).unwrap());
        catalog.path_to_oid.insert(path, oid);
        catalog.root_data = root_data;
        catalog.schemas = schemas;
        data.tables.insert(oid, table);
        data.commits = commits;
        Ok(oid)
    }

    /// Dump every table in the store for debugging, in ascending [`TableOid`] order,
    /// separated by a blank line.
    ///
    /// Takes a read lock, so calling this while the same thread holds a
    /// [`ReadTxn`] may deadlock if a writer is waiting.
    pub fn dump(&self) -> String {
        let data = self.data.read();
        let mut oids: Vec<TableOid> = data.tables.keys().copied().collect();
        oids.sort_unstable();
        oids.into_iter()
            .map(|oid| {
                let t = &data.tables[&oid];
                let schema = self.catalog.schemas.referenceable(t.path()).unwrap();
                t.dump(schema, &data.id_packer)
            })
            .collect::<Vec<_>>()
            .join("\n\n")
    }
}

impl Default for Store {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests;
