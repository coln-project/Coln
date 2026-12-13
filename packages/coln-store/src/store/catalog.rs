// SPDX-FileCopyrightText: 2026 Coln contributors
//
// SPDX-License-Identifier: Apache-2.0 OR MIT

use std::collections::HashMap;

use coln_flir_rs::{
    engine::{
        schema_store::{LawSchema, SchemaStore},
        schema_table::ColnDef,
    },
    ir,
};

use crate::{
    commit::wire::RootCommitData,
    table::{TableMeta, TableOid},
};

#[derive(Debug)]
pub struct Catalog {
    /// Invariant: a table's oid is its position in `root_data.ir.tables`, which
    /// [`Self::table_meta`] relies on. Tables are only ever appended,
    /// never removed or reordered.
    pub(super) path_to_oid: HashMap<ir::Path, TableOid>,
    /// The root commit's payload: the realm's [IR](ir::FlatRealm) exactly as the
    /// user supplied it, and its Coln definition. This is the only copy of the
    /// IR, kept for persistence and for whoever needs the original declarations.
    pub(super) root_data: RootCommitData,
    /// A parsed schema representation used internally in the database backends
    /// NOT persisted
    pub(super) schemas: SchemaStore,
}

impl Catalog {
    pub(super) fn resolve_table(&self, path: &ir::Path) -> Option<TableOid> {
        self.path_to_oid.get(path).copied()
    }

    pub(super) fn table_count(&self) -> usize {
        self.schemas.table_count()
    }

    pub(super) fn laws(&self) -> impl Iterator<Item = (&ir::Path, &LawSchema)> {
        self.schemas.laws()
    }

    pub(super) fn json_ir(&self) -> String {
        serde_json::to_string(self.ir()).expect("stored root ir contains valid data")
    }

    pub(super) fn ir(&self) -> &ir::FlatRealm {
        &self.root_data.ir
    }

    pub(super) fn schemas(&self) -> &SchemaStore {
        &self.schemas
    }

    pub(super) fn coln_def(&self) -> &ColnDef {
        &self.root_data.coln_def
    }

    /// Path, oid, and schema for a registered table, looked up by oid.
    pub(super) fn table_meta(&self, oid: TableOid) -> Option<TableMeta<'_>> {
        let path = &self.ir().tables.get(oid)?.path;
        debug_assert_eq!(
            self.path_to_oid.get(path),
            Some(&oid),
            "table oid must equal its position in ir.tables"
        );
        Some(TableMeta::new(
            path.clone(),
            oid,
            self.schemas.referenceable(path)?,
        ))
    }
}
