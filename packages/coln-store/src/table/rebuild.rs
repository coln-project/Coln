// SPDX-FileCopyrightText: 2026 Coln contributors
//
// SPDX-License-Identifier: Apache-2.0 OR MIT

use std::collections::HashSet;

use coln_flir_rs::engine::{
    delta::ZRow,
    packed::{PackedRowId, StoreScalarValue, StoreTuple},
};

use crate::pack::IdPacker;
use crate::rowing::Rowing;
use crate::table::{Table, col::Column};

impl Table {
    // Rebuilding

    #[expect(dead_code)]
    // Rebuild using rebuild_index
    fn rebuild_incremental(&mut self, rowing: &Rowing, id_packer: &IdPacker) {
        let mut ops = Vec::new();
        for old in rowing.displaced() {
            // A row whose own id was displaced is rebuilt here, including any
            // stale ids in its cells. Referring-row handling below skips it.
            if let Some(old_cells) = self.row_by_id(old) {
                let new_rid = rowing.canonical_id(&old, id_packer);
                let new_cells = Self::canonicalise_cells(&old_cells, rowing, id_packer);

                // Displacement onto an id that the table already has. Do not stage
                // an addition in this case.
                let collapses = self.row_ids.position(new_rid).is_ok();
                debug_assert!(
                    !collapses
                        || self.row_by_id(new_rid).is_some_and(|stored| {
                            Self::canonicalise_cells(&stored, rowing, id_packer) == new_cells
                        }),
                    "collapsing {old:?} onto {new_rid:?} would discard differing cells"
                );

                ops.push(ZRow::new_unchecked(
                    -1,
                    StoreTuple::from_id_values(old, old_cells),
                ));
                if !collapses {
                    ops.push(ZRow::new_unchecked(
                        1,
                        StoreTuple::from_id_values(new_rid, new_cells),
                    ));
                }
            }

            // Clone the small referring-row list so staging can mutably borrow
            // the table. Rows with stale identities are owned by the branch
            // above and must not be staged a second time here.
            let referring = self.rebuild_index.get(&old).cloned().unwrap_or_default();
            for row_id in referring {
                if rowing.canonical_id(&row_id, id_packer) != row_id {
                    continue;
                }
                let old_cells = self
                    .row_by_id(row_id)
                    .expect("a referring row is present in the table");
                let new_cells = Self::canonicalise_cells(&old_cells, rowing, id_packer);
                if new_cells == old_cells {
                    continue;
                }

                ops.push(ZRow::new_unchecked(
                    -1,
                    StoreTuple::from_id_values(row_id, old_cells),
                ));
                ops.push(ZRow::new_unchecked(
                    1,
                    StoreTuple::from_id_values(row_id, new_cells),
                ));
            }
        }
        self.stage_rebuild(ops);
    }

    fn rebuild_full(&mut self, rowing: &Rowing, id_packer: &IdPacker) {
        let stale: HashSet<PackedRowId> = rowing.displaced().collect();
        let mut ops = Vec::new();

        for row_idx in 0..self.row_count() {
            let old_row_id = self.row_ids.at(row_idx);
            let row_stale = stale.contains(&old_row_id);
            let cells_stale = self.cols.iter().any(|column| match column {
                Column::Id(ids) => stale.contains(&ids.at(row_idx)),
                Column::U64(_)
                | Column::I64(_)
                | Column::I32(_)
                | Column::U32(_)
                | Column::Str(_) => false,
            });
            if !row_stale && !cells_stale {
                continue;
            }

            let new_row_id = rowing.canonical_id(&old_row_id, id_packer);
            let old_cells: StoreTuple = self
                .cols
                .iter()
                .map(|column| {
                    column
                        .get_packed(row_idx)
                        .expect("all table columns have the same row count")
                })
                .collect();
            let new_cells = Self::canonicalise_cells(&old_cells, rowing, id_packer);
            let collapses = row_stale && self.row_ids.position(new_row_id).is_ok();

            debug_assert!(
                !collapses
                    || self.row_by_id(new_row_id).is_some_and(|stored| {
                        Self::canonicalise_cells(&stored, rowing, id_packer) == new_cells
                    }),
                "collapsing {old_row_id:?} onto {new_row_id:?} would discard differing cells"
            );

            ops.push(ZRow::new_unchecked(
                -1,
                StoreTuple::from_id_values(old_row_id, old_cells),
            ));
            if !collapses {
                ops.push(ZRow::new_unchecked(
                    1,
                    StoreTuple::from_id_values(new_row_id, new_cells),
                ));
            }
        }
        self.stage_rebuild(ops);
    }

    /// Stages a rebuild's changes with every deletion before every addition,
    /// so the table applies them as two segments (see
    /// [`crate::op::OpSegment`]).
    ///
    /// Deleting first also means an added row is compared, for primary keys
    /// and structural unions, against the rebuilt table rather than against
    /// rows the rebuild is about to replace.
    fn stage_rebuild(&mut self, mut ops: Vec<ZRow<StoreTuple>>) {
        // Stable, so each kind keeps the order the rebuild found it in.
        ops.sort_by_key(|zrow| zrow.zweight());
        self.stage_updates(ops);
    }

    pub(crate) fn rebuild(&mut self, rowing: &Rowing, id_packer: &IdPacker) {
        self.rebuild_full(rowing, id_packer)
    }

    /// Rewrite every id cell to its canonical id, leaving other cells alone.
    fn canonicalise_cells(
        values: &StoreTuple,
        rowing: &Rowing,
        id_packer: &IdPacker,
    ) -> StoreTuple {
        values
            .iter()
            .map(|cell| match cell {
                StoreScalarValue::RowId(id) => {
                    StoreScalarValue::RowId(rowing.canonical_id(id, id_packer))
                }
                other => other.clone(),
            })
            .collect()
    }
}
