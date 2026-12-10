// SPDX-FileCopyrightText: 2026 Coln contributors
//
// SPDX-License-Identifier: Apache-2.0 OR MIT

use coln_flir_rs::{engine::schema_store::SchemaError, hash::CommitHash};

use crate::commit::error::CodecError;
use crate::table::ValidationError;

/// Store integrity error
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("store has active transactions")]
    StoreInUse,
    #[error(transparent)]
    Validation(#[from] ValidationError),
    #[error(transparent)]
    Encode(#[from] CodecError),
    #[error(transparent)]
    Commit(#[from] CommitApplyError),
    #[error(transparent)]
    Schema(#[from] SchemaError),
}

#[derive(Debug, thiserror::Error)]
pub enum CommitApplyError {
    #[error("A commit {0} with no dependency")]
    DanglingCommit(CommitHash),
    #[error("An existing commit with the same hash")]
    DuplicateCommit(CommitHash),
    #[error("Root commit {0} cannot be applied")]
    RootCommit(CommitHash),
    #[error("empty commit not allowed")]
    EmptyCommit,
}
