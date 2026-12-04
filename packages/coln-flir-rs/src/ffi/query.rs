// SPDX-FileCopyrightText: 2026 Coln contributors
//
// SPDX-License-Identifier: Apache-2.0 OR MIT

use crate::{engine::public::PublicRowId, ffi::js::JsPublicTuple, ir::Path};
use serde::{Deserialize, Serialize};
use specta::Type;

#[derive(Debug, Type, Serialize, Deserialize)]
pub struct WhereClause {
    pub table_name: Path,
    pub row_id: Option<PublicRowId>,
    /// A prefix of column values. JS-typed for now, as `WhereClause` is to be
    /// replaced by ad-hoc queries handled by coln-batch.
    pub values: JsPublicTuple,
}
