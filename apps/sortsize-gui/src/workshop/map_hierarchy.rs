use super::{MapTile, Prepared};
use crate::treemap::{MAX_TILES, Target, Weight, layout};
use sortsize_core::{
    inventory_contract::EntryKey,
    resources::{Category, Governor, Reservation},
};
use sortsize_store::inventory::{Kind, Result, queries::Row};
use std::{
    cmp::Reverse,
    collections::{BTreeMap, BinaryHeap},
};

pub(super) const MAX_DEPTH: u8 = 4;
pub(super) const BRANCH_ROWS: usize = 64;
const BRANCH_READS: usize = 16;
const BYTE_BUDGET: usize = 2 * 1024 * 1024;

#[derive(Default)]
pub(super) struct Branches {
    children: BTreeMap<sortsize_core::inventory_contract::EntryId, Vec<Row>>,
    memory: Vec<Reservation>,
}

impl Branches {
    /// A folder remains a single actionable tile when its children are unknown,
    /// truncated or exceed a budget. Never scale a sampled subset up to 100%.
    pub fn read(
        depth: u8,
        roots: impl Iterator<Item = (EntryKey, u64)>,
        mut children: impl FnMut(EntryKey) -> Result<Option<Vec<Row>>>,
    ) -> Result<Self> {
        let mut branches = Self::default();
        if depth <= 1 {
            return Ok(branches);
        }
        // Spend the next read on the largest remaining area, including nested
        // folders. A wide root thus still exposes the dominant deep branch.
        let mut queue: BinaryHeap<_> = roots
            .filter(|(_, bytes)| *bytes > 0)
            .map(|(key, bytes)| (bytes, Reverse(key), 1))
            .collect();
        if queue.is_empty() {
            return Ok(branches);
        }
        let governor = Governor::global();
        // One transient native page can hold 384 KiB plus its vector/paths.
        // Charge retained branches individually to leave room for SQLite's own
        // short-lived navigation frames and the preceding UI publication.
        const SCRATCH: usize = 512 * 1024;
        let Some(_scratch) = governor.reserve(Category::Publications, SCRATCH as u64, None) else {
            return Ok(branches);
        };
        let mut used = SCRATCH;
        for _ in 0..BRANCH_READS {
            let Some((bytes, Reverse(parent), level)) = queue.pop() else {
                break;
            };
            let mut rows = match children(parent) {
                Ok(Some(rows)) => rows,
                Ok(None) => continue,
                Err(sortsize_store::inventory::Error::Contract(
                    "publication memory budget" | "projection preparation memory budget",
                )) => break,
                Err(error) => return Err(error),
            };
            if rows.len() > BRANCH_ROWS || rows.iter().any(|r| r.logical.is_none()) {
                continue;
            }
            rows.retain(|r| r.logical.is_some_and(|b| b > 0));
            if rows.is_empty()
                || rows
                    .iter()
                    .map(|r| u128::from(r.logical.unwrap()))
                    .sum::<u128>()
                    != u128::from(bytes)
            {
                continue;
            }
            let cost: usize = rows
                .iter()
                .map(|r| 1024 + r.path.capacity().saturating_mul(16))
                .sum();
            if used.saturating_add(cost) > BYTE_BUDGET {
                continue;
            }
            let Some(memory) = governor.reserve(Category::Publications, cost as u64, None) else {
                continue;
            };
            branches.memory.push(memory);
            used += cost;
            rows.sort_unstable_by_key(|r| (std::cmp::Reverse(r.logical), r.key.entry));
            if level + 1 < depth.min(MAX_DEPTH) {
                queue.extend(
                    rows.iter()
                        .filter(|r| r.kind == Kind::Directory)
                        .map(|r| (r.logical.unwrap(), Reverse(r.key), level + 1)),
                );
            }
            branches.children.insert(parent.entry, rows);
        }
        Ok(branches)
    }

    pub fn apply(mut self, page: &mut Prepared) {
        if self.children.is_empty() {
            return;
        }
        let mut leaves = page.tiles.len();
        let mut output = Vec::new();
        let mut pending = Vec::new();
        for tile in std::mem::take(&mut page.tiles).into_iter().rev() {
            let key = usize::try_from(tile.node_id)
                .ok()
                .and_then(|i| page.frame.rows.get(i))
                .map(|r| r.key);
            pending.push((tile, key));
        }
        while let Some((tile, key)) = pending.pop() {
            let Some(children) = key
                .and_then(|k| self.children.remove(&k.entry))
                .filter(|rows| leaves + rows.len() - 1 <= MAX_TILES)
            else {
                output.push(tile);
                continue;
            };
            let weights: Vec<_> = children
                .iter()
                .enumerate()
                .map(|(i, r)| Weight {
                    target: Target::Node(i),
                    bytes: r.logical.unwrap(),
                })
                .collect();
            let rects = layout(
                &weights,
                f64::from(tile.w) * 1000.,
                f64::from(tile.h) * 350.,
            );
            if rects.len() != children.len() {
                output.push(tile);
                continue;
            }
            leaves += children.len() - 1;
            let total: f64 = weights.iter().map(|w| w.bytes as f64).sum();
            let mut band = 0.;
            let mut next = Vec::new();
            for ((row, rect), weight) in children.into_iter().zip(rects).zip(weights) {
                let fraction = weight.bytes as f64 / total;
                let id = page.map_keys.len();
                page.map_keys.push(row.key);
                let name = row
                    .path
                    .file_name()
                    .map(std::path::Path::new)
                    .unwrap_or(&row.path);
                let size = page.units.format(weight.bytes);
                let directory = row.kind == Kind::Directory;
                let partial = directory && tile.partial;
                next.push((
                    MapTile {
                        node_id: -3 - id as i32,
                        name: crate::tree::native_label(name).into(),
                        path: crate::tree::native_label(&row.path).into(),
                        size: if partial {
                            format!("≥ {size}").into()
                        } else {
                            size.into()
                        },
                        directory,
                        partial,
                        color_index: (row.key.entry.0 % 8) as i32,
                        x: tile.x + tile.w * rect.x as f32,
                        y: tile.y + tile.h * rect.y as f32,
                        w: tile.w * rect.width as f32,
                        h: tile.h * rect.height as f32,
                        band_x: tile.band_x + tile.band_w * band as f32,
                        band_w: tile.band_w * fraction as f32,
                    },
                    Some(row.key),
                ));
                band += fraction;
            }
            pending.extend(next.into_iter().rev());
        }
        page.tiles = output;
        page._map_memory = self.memory;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sortsize_core::inventory_contract::{EntryId, GenerationId, InventoryId};

    fn key(id: u64) -> EntryKey {
        EntryKey {
            inventory: InventoryId(1),
            generation: GenerationId(1),
            entry: EntryId(id),
        }
    }
    fn child(id: u64, bytes: Option<u64>) -> Row {
        Row {
            key: key(id),
            path: format!("folder-{id}").into(),
            kind: Kind::Directory,
            logical: bytes,
        }
    }
    #[test]
    fn bounded_hierarchy_keeps_unmeasured_truncated_and_inconsistent_folders_intact() {
        crate::test_gate::hold();
        let branches = Branches::read(4, (1..=4).map(|id| (key(id), 20)), |k| {
            Ok(match k.entry.0 {
                1 => Some(vec![child(10, None)]),
                2 => None,
                3 => Some(vec![child(30, Some(21))]),
                4 => Some(vec![child(40, Some(20))]),
                _ => {
                    return Err(sortsize_store::inventory::Error::Contract(
                        "publication memory budget",
                    ));
                }
            })
        })
        .unwrap();
        assert_eq!(branches.children.len(), 1);
        assert!(branches.children.contains_key(&EntryId(4)));
    }
    #[test]
    fn default_depth_reads_no_descendants_and_deeper_reads_are_capped() {
        crate::test_gate::hold();
        Branches::read(1, std::iter::once((key(1), 1)), |_| {
            panic!("unexpected descendant read")
        })
        .unwrap();
        let mut reads = 0;
        let branches = Branches::read(u8::MAX, (1..=200).map(|i| (key(i), 1)), |k| {
            reads += 1;
            Ok(Some(vec![child(1000 + k.entry.0, Some(1))]))
        })
        .unwrap();
        assert_eq!(reads, BRANCH_READS);
        assert_eq!(branches.children.len(), reads);
    }
}
