//! The swap rule: groups of old keys that leave only in the frame their replacements are all
//! uploaded (decision 0019 (d), 0015 S8).
//!
//! A pure function of the loaded keys that a new plan no longer keeps and of that plan. Each old
//! key needs every key of the new plan that draws any of its ground. Old keys that share a
//! needed key are one group: uploading the shared key early would draw it over the ground of
//! the old key that is still there.

use std::collections::{HashMap, HashSet};

use super::column::Column;
use super::plan::{Key, Plan};

/// Old keys and the new keys that replace them, which change places together.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Group {
    /// Loaded keys the plan no longer keeps.
    pub stale: Vec<Key>,
    /// Keys of the plan that draw the ground of `stale`, each once.
    pub needs: Vec<Key>,
}

/// The groups of `stale` keys under `plan`. A stale key whose ground the plan does not draw
/// (beyond the horizon) is in no group: it leaves at once.
pub fn groups(stale: &[Key], plan: &Plan) -> Vec<Group> {
    let mut groups: Vec<Group> = Vec::new();
    // The group of every needed key.
    let mut owner: HashMap<Key, usize> = HashMap::new();
    let mut needs: Vec<Key> = Vec::new();
    for &key in stale {
        needs.clear();
        let (origin, size) = key.footprint();
        for z in origin.z..origin.z + size {
            for x in origin.x..origin.x + size {
                plan.cover_keys(Column::new(x, z), &mut needs);
            }
        }
        let distinct: HashSet<Key> = needs.iter().copied().collect();
        if distinct.is_empty() {
            continue;
        }
        let mut touched: Vec<usize> = distinct
            .iter()
            .filter_map(|n| owner.get(n))
            .copied()
            .collect();
        touched.sort_unstable();
        touched.dedup();
        let target = touched.first().copied().unwrap_or_else(|| {
            groups.push(Group::default());
            groups.len() - 1
        });
        for &other in touched.iter().skip(1) {
            let merged = std::mem::take(&mut groups[other]);
            for need in &merged.needs {
                owner.insert(*need, target);
            }
            groups[target].stale.extend(merged.stale);
            groups[target].needs.extend(merged.needs);
        }
        groups[target].stale.push(key);
        for need in distinct {
            if owner.insert(need, target) != Some(target) {
                groups[target].needs.push(need);
            }
        }
    }
    groups.retain(|group| !group.stale.is_empty());
    groups
}

#[cfg(test)]
mod tests {
    use vox_world::{ChunkPos, TilePos};

    use super::*;
    use crate::streaming::lod::DEFAULT_HORIZON_BLOCKS;

    const RADIUS: i32 = 8;

    #[test]
    fn nothing_stale_is_no_group() {
        let plan = Plan::new(Column::new(0, 0), RADIUS, DEFAULT_HORIZON_BLOCKS);
        assert!(groups(&[], &plan).is_empty());
    }

    #[test]
    fn a_key_beyond_the_horizon_is_in_no_group() {
        let plan = Plan::new(Column::new(0, 0), RADIUS, DEFAULT_HORIZON_BLOCKS);
        let far = Column::new(10_000, 0);
        assert!(groups(&[Key::Column(far)], &plan).is_empty());
    }

    #[test]
    fn a_column_under_a_tile_needs_every_layer_of_that_tile() {
        let plan = Plan::new(Column::new(0, 0), RADIUS, DEFAULT_HORIZON_BLOCKS);
        let (_, tile) = plan.tiles()[0];
        let (origin, _) = Key::Tile(tile).footprint();
        let found = groups(&[Key::Column(origin)], &plan);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].stale, vec![Key::Column(origin)]);
        assert!(found[0].needs.contains(&Key::Tile(tile)));
        let unique: HashSet<Key> = found[0].needs.iter().copied().collect();
        assert_eq!(unique.len(), found[0].needs.len());
    }

    #[test]
    fn old_keys_that_share_a_replacement_are_one_group() {
        let plan = Plan::new(Column::new(0, 0), RADIUS, DEFAULT_HORIZON_BLOCKS);
        let (_, tile) = plan.tiles()[0];
        let (origin, size) = Key::Tile(tile).footprint();
        let stale = [
            Key::Column(origin),
            Key::Column(Column::new(origin.x + size - 1, origin.z + size - 1)),
        ];
        let found = groups(&stale, &plan);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].stale.len(), 2);
        // A tile of a layer the plan does not select has the same ground and joins them too.
        let spare = Key::Tile(TilePos::new(
            tile.level(),
            ChunkPos::new(tile.pos().x, 99, tile.pos().z),
        ));
        let found = groups(&[stale[0], spare], &plan);
        assert_eq!(found.len(), 1);
    }
}
