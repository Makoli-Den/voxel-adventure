//! What streaming wants around one camera column: the full-detail columns and the
//! level-of-detail tiles, as a pure value (decision 0015, step S7).
//!
//! The tile selection ([`super::lod::select_tiles`]) splits the horizon disc into leaves. The
//! leaves of level 0 are full-detail columns with blocks in the game's world; the leaves of level
//! 1 and up are tiles that keep only a mesh. The view radius still decides the columns the
//! player can always reach ([`area::wanted`]); the selection guarantees that each of them is a
//! level-0 leaf, and its level-0 leaves reach a little farther (up to 3.6 chunks), so those are
//! loaded as columns too. That makes the drawn ground a partition:
//!
//! **Coverage rule.** Every place of the ground inside the horizon is drawn by exactly one of a
//! loaded column or a loaded tile of level 1 or more, once nothing is queued. A column is kept
//! while it is a level-0 leaf, or while it is in the keep range of the view radius
//! ([`area::is_kept`]) **and** no selected tile of level 1 or more covers it. The second half
//! keeps the old hysteresis where no tile competes (beyond the horizon, or with no tiles at
//! all) and never lets a column stay under a tile.
//!
//! **Swap rule (`super::swap`).** A column or tile the plan stops keeping is not removed while
//! it still covers ground that the plan wants drawn by keys that are not loaded yet. It stays
//! until all of those keys are uploaded, and leaves in that same frame ([`Plan::cover_keys`]
//! says which keys draw a ground column). So the ground is never bare and never drawn twice.
//!
//! With a horizon of 0 the plan has no tiles and the columns are exactly the old area.

use std::collections::HashSet;

use vox_world::{ChunkPos, MAX_LOD_LEVEL, TilePos, tile_layers_in};

use super::area;
use super::column::Column;
use super::job::TILE_LAYER;
use super::lod;

/// A key of streaming of either kind: what a group of the swap rule is made of.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Key {
    /// A full-detail column.
    Column(Column),
    /// One layer of a tile of level 1 or more.
    Tile(TilePos),
}

impl Key {
    /// The ground the key draws: its lowest-`x`, lowest-`z` column and its side in columns.
    pub fn footprint(self) -> (Column, i32) {
        match self {
            Self::Column(column) => (column, 1),
            Self::Tile(tile) => {
                let size = 1_i32 << tile.level();
                (Column::new(tile.pos().x * size, tile.pos().z * size), size)
            }
        }
    }
}

/// A key of streaming with its squared distance in blocks from the camera column's centre to
/// its nearest point ([`lod::distance_squared`]): the nearest-first order of all work.
pub type Near<K> = (i64, K);

/// The columns and tiles wanted around one camera column. Built when the camera enters another
/// column (one selection, about 26 us at horizon 2048), not every frame.
#[derive(Debug)]
pub struct Plan {
    /// The camera's column.
    centre: Column,
    /// The full-detail radius in chunks.
    radius: i32,
    /// Columns to load, nearest first: the view radius's area and the level-0 leaves.
    columns: Vec<Near<Column>>,
    /// The same columns, to look up.
    column_set: HashSet<Column>,
    /// The level-0 leaves, which are kept whatever the radius says.
    leaf_columns: HashSet<Column>,
    /// Tiles of level 1 or more to load, nearest first.
    tiles: Vec<Near<TilePos>>,
    /// The same tiles, to look up.
    tile_set: HashSet<TilePos>,
    /// The selected tile columns (the leaves of level 1 or more, at their selection's layer),
    /// which are what a column of chunks is covered by.
    leaf_set: HashSet<TilePos>,
    /// The quadtree nodes of level 1 or more (at the selection's layer) that have a column of
    /// `column_set` or a tile of `leaf_set` strictly inside: where [`Self::cover_keys_of`] must
    /// look deeper.
    branches: HashSet<TilePos>,
}

impl Plan {
    /// The plan around `centre` for a full-detail radius of `radius` chunks and a horizon of
    /// `horizon` blocks. A horizon of 0 or less selects no tiles: only the radius's area.
    pub fn new(centre: Column, radius: i32, horizon: i32) -> Self {
        let camera = centre.chunk(TILE_LAYER);
        let leaves = if horizon > 0 {
            lod::select_tiles(camera, radius, horizon)
        } else {
            Vec::new()
        };
        let (level0, coarse): (Vec<TilePos>, Vec<TilePos>) =
            leaves.into_iter().partition(|tile| tile.level() == 0);
        let leaf_set = coarse.iter().copied().collect();
        // Every layer of a tile column that can show a face is a tile of its own, at the
        // column's distance.
        let tiles: Vec<Near<TilePos>> = coarse
            .into_iter()
            .flat_map(|tile| {
                let distance = lod::distance_squared(camera, tile);
                tile_layers_in(tile.level()).map(move |layer| {
                    let pos = ChunkPos::new(tile.pos().x, layer, tile.pos().z);
                    (distance, TilePos::new(tile.level(), pos))
                })
            })
            .collect();
        let mut plan = Self {
            centre,
            radius,
            columns: Vec::new(),
            column_set: HashSet::new(),
            leaf_columns: level0.iter().map(|tile| Column::of(tile.pos())).collect(),
            tile_set: tiles.iter().map(|(_, tile)| *tile).collect(),
            leaf_set,
            tiles,
            branches: HashSet::new(),
        };
        plan.columns = plan.wanted_columns(camera);
        plan.column_set = plan.columns.iter().map(|(_, column)| *column).collect();
        plan.branches = plan.branch_nodes();
        plan
    }

    /// Every ancestor of every column and leaf tile of the plan, up to [`MAX_LOD_LEVEL`]. A walk
    /// up stops at the first ancestor already there, whose own ancestors are there too, so the
    /// cost is about one insert per key.
    fn branch_nodes(&self) -> HashSet<TilePos> {
        let mut branches = HashSet::new();
        let columns = self.column_set.iter().map(|c| (0, c.x, c.z));
        let tiles = self
            .leaf_set
            .iter()
            .map(|t| (t.level(), t.pos().x, t.pos().z));
        for (level, x, z) in columns.chain(tiles) {
            for parent in level + 1..=MAX_LOD_LEVEL {
                let shift = parent - level;
                let pos = ChunkPos::new(x >> shift, TILE_LAYER, z >> shift);
                if !branches.insert(TilePos::new(parent, pos)) {
                    break;
                }
            }
        }
        branches
    }

    /// The radius's area and the level-0 leaves, without repeats and without any column the
    /// plan would not keep, nearest first.
    fn wanted_columns(&self, camera: ChunkPos) -> Vec<Near<Column>> {
        let area = area::wanted(self.centre, self.radius);
        let mut seen: HashSet<Column> = HashSet::with_capacity(area.len());
        let mut columns: Vec<Near<Column>> = area
            .into_iter()
            .chain(self.leaf_columns.iter().copied())
            .filter(|column| seen.insert(*column) && self.keeps_column(*column))
            .map(|column| {
                let tile = TilePos::chunk(column.chunk(TILE_LAYER));
                (lod::distance_squared(camera, tile), column)
            })
            .collect();
        // Ties by (z, x), so the order is the same on every call.
        columns.sort_unstable_by_key(|(distance, column)| (*distance, column.z, column.x));
        columns
    }

    /// Columns to load, nearest first.
    pub fn columns(&self) -> &[Near<Column>] {
        &self.columns
    }

    /// Tiles of level 1 or more to load, nearest first.
    pub fn tiles(&self) -> &[Near<TilePos>] {
        &self.tiles
    }

    /// Whether a column that is tracked stays: see the coverage rule in the module comment.
    pub fn keeps_column(&self, column: Column) -> bool {
        self.leaf_columns.contains(&column)
            || (area::is_kept(self.centre, column, self.radius) && !self.covers(column))
    }

    /// Whether a tile that is tracked stays: only while it is selected.
    pub fn keeps_tile(&self, tile: TilePos) -> bool {
        self.tile_set.contains(&tile)
    }

    /// Whether a selected tile of level 1 or more contains `column`.
    pub fn covers(&self, column: Column) -> bool {
        self.covering_level(column).is_some()
    }

    /// The level of the selected tile that contains `column`, if any.
    fn covering_level(&self, column: Column) -> Option<u8> {
        (1..=MAX_LOD_LEVEL).find(|&level| {
            let pos = ChunkPos::new(column.x >> level, TILE_LAYER, column.z >> level);
            self.leaf_set.contains(&TilePos::new(level, pos))
        })
    }

    /// Appends the keys of this plan that draw the ground column `column`: the column itself, or
    /// every layer of the tile that covers it. Nothing if the plan draws nothing there (beyond
    /// the horizon).
    pub fn cover_keys(&self, column: Column, keys: &mut Vec<Key>) {
        if self.column_set.contains(&column) {
            keys.push(Key::Column(column));
        } else if let Some(level) = self.covering_level(column) {
            keys.extend(tile_layers_in(level).map(|layer| {
                let pos = ChunkPos::new(column.x >> level, layer, column.z >> level);
                Key::Tile(TilePos::new(level, pos))
            }));
        }
    }

    /// Appends the keys of this plan that draw any ground of `key`'s footprint: the same keys as
    /// [`Self::cover_keys`] for every column of it (some may repeat), found by walking down the
    /// quadtree only where the plan has keys ([`Self::branch_nodes`]) instead of column by
    /// column: a stale tile of level 7 is 16,384 columns.
    pub fn cover_keys_of(&self, key: Key, keys: &mut Vec<Key>) {
        let (origin, size) = key.footprint();
        let level = size.trailing_zeros() as u8;
        // A key of this plan at the footprint's own level or coarser draws all of it.
        if level == 0
            || self
                .covering_level(origin)
                .is_some_and(|found| found >= level)
        {
            self.cover_keys(origin, keys);
        } else {
            self.cover_below(level, origin.x >> level, origin.z >> level, keys);
        }
    }

    /// Appends the keys strictly inside the quadtree node `(level, x, z)`, `level >= 1`.
    fn cover_below(&self, level: u8, x: i32, z: i32, keys: &mut Vec<Key>) {
        let node = TilePos::new(level, ChunkPos::new(x, TILE_LAYER, z));
        if !self.branches.contains(&node) {
            return;
        }
        let child = level - 1;
        for (dx, dz) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
            let (cx, cz) = (2 * x + dx, 2 * z + dz);
            let pos = ChunkPos::new(cx, TILE_LAYER, cz);
            if child == 0 {
                let column = Column::new(cx, cz);
                if self.column_set.contains(&column) {
                    keys.push(Key::Column(column));
                }
            } else if self.leaf_set.contains(&TilePos::new(child, pos)) {
                keys.extend(
                    tile_layers_in(child)
                        .map(|layer| Key::Tile(TilePos::new(child, ChunkPos::new(cx, layer, cz)))),
                );
            } else {
                self.cover_below(child, cx, cz, keys);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::streaming::lod::DEFAULT_HORIZON_BLOCKS;

    /// The default radius of the game.
    const RADIUS: i32 = 8;

    #[test]
    fn without_a_horizon_the_plan_is_the_old_area() {
        let centre = Column::new(3, -5);
        let plan = Plan::new(centre, RADIUS, 0);
        assert!(plan.tiles().is_empty());
        let mut columns: Vec<Column> = plan.columns().iter().map(|(_, c)| *c).collect();
        let mut wanted = area::wanted(centre, RADIUS);
        columns.sort_by_key(|c| (c.z, c.x));
        wanted.sort_by_key(|c| (c.z, c.x));
        assert_eq!(columns, wanted);
        // The old hysteresis: one margin beyond the radius is kept, farther is not.
        let edge = |d| Column::new(centre.x + d, centre.z);
        assert!(plan.keeps_column(edge(RADIUS + area::UNLOAD_MARGIN)));
        assert!(!plan.keeps_column(edge(RADIUS + area::UNLOAD_MARGIN + 1)));
    }

    #[test]
    fn the_columns_are_the_area_and_the_level_0_leaves() {
        let centre = Column::new(-7, 12);
        let plan = Plan::new(centre, RADIUS, DEFAULT_HORIZON_BLOCKS);
        let columns: HashSet<Column> = plan.columns().iter().map(|(_, c)| *c).collect();
        assert_eq!(columns.len(), plan.columns().len(), "no repeats");
        for column in area::wanted(centre, RADIUS) {
            assert!(columns.contains(&column), "{column:?}");
        }
        let leaves: HashSet<Column> =
            lod::select_tiles(centre.chunk(0), RADIUS, DEFAULT_HORIZON_BLOCKS)
                .into_iter()
                .filter(|t| t.level() == 0)
                .map(|t| Column::of(t.pos()))
                .collect();
        assert!(leaves.is_subset(&columns));
        assert!(plan.tiles().iter().all(|(_, t)| t.level() >= 1));
        assert!(!plan.tiles().is_empty());
    }

    #[test]
    fn columns_and_tiles_are_nearest_first() {
        let plan = Plan::new(Column::new(1, 1), RADIUS, DEFAULT_HORIZON_BLOCKS);
        assert!(plan.columns().windows(2).all(|w| w[0].0 <= w[1].0));
        assert!(plan.tiles().windows(2).all(|w| w[0].0 <= w[1].0));
        assert_eq!(plan.columns()[0], (0, Column::new(1, 1)));
    }

    #[test]
    fn no_wanted_or_kept_column_lies_under_a_tile() {
        for centre in [Column::new(0, 0), Column::new(-1, -1), Column::new(37, -90)] {
            let plan = Plan::new(centre, RADIUS, DEFAULT_HORIZON_BLOCKS);
            for (_, column) in plan.columns() {
                assert!(!plan.covers(*column), "{column:?}");
            }
            // Every column a tile covers is not kept, even inside the radius's keep range.
            for (_, tile) in plan.tiles() {
                let size = 1 << tile.level();
                let column = Column::new(tile.pos().x * size, tile.pos().z * size);
                assert!(plan.covers(column));
                assert!(!plan.keeps_column(column));
            }
        }
    }

    #[test]
    fn covers_finds_the_tile_of_a_negative_column() {
        let plan = Plan::new(Column::new(0, 0), RADIUS, DEFAULT_HORIZON_BLOCKS);
        let (_, tile) = *plan
            .tiles()
            .iter()
            .find(|(_, t)| t.pos().x < 0 && t.pos().z < 0)
            .expect("a tile at negative coordinates");
        let size = 1 << tile.level();
        // The last column of the tile on both axes.
        let column = Column::new(
            tile.pos().x * size + size - 1,
            tile.pos().z * size + size - 1,
        );
        assert!(plan.covers(column));
        assert!(plan.keeps_tile(tile));
    }

    #[test]
    fn cover_keys_of_a_footprint_are_the_cover_keys_of_its_columns() {
        // The keys of a plan around another centre are stale keys of every level, some beyond
        // the horizon of the first plan, some under finer or coarser leaves of it.
        const HORIZON: i32 = 8192;
        let plan = Plan::new(Column::new(0, 0), RADIUS, HORIZON);
        for other in [Column::new(37, -5), Column::new(-300, 260)] {
            let old = Plan::new(other, RADIUS, HORIZON);
            let stale = old
                .columns()
                .iter()
                .map(|(_, column)| Key::Column(*column))
                .chain(old.tiles().iter().map(|(_, tile)| Key::Tile(*tile)));
            for key in stale {
                let mut fast = Vec::new();
                plan.cover_keys_of(key, &mut fast);
                let mut slow = Vec::new();
                let (origin, size) = key.footprint();
                for z in origin.z..origin.z + size {
                    for x in origin.x..origin.x + size {
                        plan.cover_keys(Column::new(x, z), &mut slow);
                    }
                }
                let fast: HashSet<Key> = fast.into_iter().collect();
                let slow: HashSet<Key> = slow.into_iter().collect();
                assert_eq!(fast, slow, "{key:?}");
            }
        }
    }

    /// The meshes a plan can make: a column of chunks per level-0 leaf and a mesh per tile
    /// layer of the tiles of level 1 or more (the layers of the plan, not only the leaves).
    fn plan_meshes(plan: &Plan) -> usize {
        plan.leaf_columns.len() + plan.tiles().len()
    }

    #[test]
    fn the_real_tile_layer_meshes_of_a_plan_stay_inside_the_budget() {
        // The budget counts meshes, not leaves: summed over the real layers of the plan, at the
        // largest radius with its clamped horizon (MAX_LEAVES) and at the game's defaults
        // (radius 8, horizon 4096: at most 1,165 leaves, of them 308 columns, and two layers for
        // each of the other 857, since tiles of every level from 1 up are two layers).
        use crate::streaming::lod::{MAX_LEAVES, max_horizon_for};
        const DEFAULT_BUDGET: usize = 308 + 2 * 857;
        let largest = 16;
        for (radius, horizon, budget) in [
            (largest, max_horizon_for(largest), MAX_LEAVES),
            (RADIUS, DEFAULT_HORIZON_BLOCKS, DEFAULT_BUDGET),
        ] {
            for centre in [
                Column::new(0, 0),
                Column::new(-37, 51),
                Column::new(250, -9),
            ] {
                let meshes = plan_meshes(&Plan::new(centre, radius, horizon));
                assert!(
                    meshes <= budget,
                    "radius {radius}, horizon {horizon}, {centre:?}: {meshes} > {budget}"
                );
            }
        }
    }

    /// The meshes a plan makes, as the keys the renderer holds them under.
    fn plan_keys(plan: &Plan) -> HashSet<Key> {
        let columns = plan.columns().iter().map(|(_, c)| Key::Column(*c));
        let tiles = plan.tiles().iter().map(|(_, t)| Key::Tile(*t));
        columns.chain(tiles).collect()
    }

    #[test]
    fn a_swap_at_the_root_level_keeps_both_plans_inside_the_renderer_cap() {
        // While a swap uploads, the meshes of the old plan and of the new one are alive
        // together (the swap rule keeps old ground until the new keys are in). The worst case
        // is a camera step the size of a root tile, 2^MAX_LOD_LEVEL columns: the plans then
        // share only their far tiles. Checked at the settings that fill the budget most.
        use crate::streaming::lod::{RENDERER_MAX_MESHES, max_horizon_for};
        let root_columns = 1_i32 << MAX_LOD_LEVEL;
        let largest = 16;
        let mut worst = 0;
        for (radius, horizon) in [
            (largest, max_horizon_for(largest)),
            (RADIUS, DEFAULT_HORIZON_BLOCKS),
        ] {
            for step in [1, root_columns / 2, root_columns, 2 * root_columns] {
                for (dx, dz) in [(1, 0), (0, 1), (1, 1), (-1, 1)] {
                    let from = Column::new(-37, 51);
                    let to = Column::new(from.x + dx * step, from.z + dz * step);
                    let mut live = plan_keys(&Plan::new(from, radius, horizon));
                    live.extend(plan_keys(&Plan::new(to, radius, horizon)));
                    worst = worst.max(live.len());
                    assert!(
                        live.len() <= RENDERER_MAX_MESHES,
                        "radius {radius}, horizon {horizon}, step {step}: {} live",
                        live.len()
                    );
                }
            }
        }
        println!("worst live meshes during a swap: {worst}");
    }
}
