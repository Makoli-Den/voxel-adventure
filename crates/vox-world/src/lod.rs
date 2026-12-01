//! Level-of-detail tiles (decision 0015, step S4): coarse copies of the terrain for the far
//! horizon, made by the same generator and meshed by the same mesher.
//!
//! A tile of level `k` is an ordinary [`Chunk`] of 32 x 32 x 32 **cells**, each cell
//! `2^k` blocks wide but at most [`MAX_VERTICAL_CELL`] blocks tall ([`cell_extent`]), so it
//! covers `32 * 2^k` blocks on X and Z and `32 * min(2^k, 2)` on Y. Level 0 is a chunk.
//! Tiles are fixed to the world grid (tile `(x, y, z)` of level `k` starts at block
//! `32 * (2^k * x, min(2^k, 2) * y, 2^k * z)`), never to the camera, so point sampling does
//! not shimmer.
//!
//! The module holds the tile position ([`TilePos`]), the generator
//! ([`generate_lod_chunk`]) and the two small helpers that mesh a tile alone with a solid
//! stand-in below ([`solid_chunk`], [`build_tile_mesh_into`]), plus [`skirt_quads`] to count
//! the walls that close the cracks between levels.

use std::ops::RangeInclusive;

use crate::block::BlockId;
use crate::bounds::{CHUNK_SIZE_I32, WORLD_FLOOR_Y};
use crate::chunk::{CHUNK_SIZE, Chunk, LocalPos};
use crate::chunk_pos::ChunkPos;
use crate::landscape::{
    ColumnInfo, LAKE_CELL, LAKE_CELLS_PER_AXIS, Landscape, MAX_SURFACE, SEA_LEVEL,
};
use crate::mesh::{ChunkMesh, Face, Rules, VERTICES_PER_QUAD, build_mesh_with_rules_into};
use crate::registry::FaceTextures;
use crate::terrain::{Layers, TerrainBlocks, block_at_depth};
use crate::world::Neighbours;

/// The coarsest level. Its cells are `2^7 = 128` blocks wide and its tile covers
/// `32 * 128 = 4096` blocks per axis, so a quadtree of such tiles reaches a horizon of 32 km
/// (decision 0019) with a handful of root tiles. Cells this wide are coarser than the hills, but
/// a level is used only where a cell covers a few pixels on the screen; levels above the
/// horizon's need are never selected.
pub const MAX_LOD_LEVEL: u8 = 7;

/// `CHUNK_SIZE` in `i64`, the type cell indices are computed in: the cell index of a tile
/// at the end of the `i32` range does not fit `i32`.
const CHUNK_SIZE_I64: i64 = CHUNK_SIZE as i64;

/// The tallest a cell of a far tile may be, in blocks (decision 0019): terraces are then at most
/// this high at every level. 2 keeps a far tile near the quads of a level-1 tile; 4 is the
/// fallback if tiles cost too much.
pub const MAX_VERTICAL_CELL: i32 = 2;

/// Width in blocks of one cell of a tile of `level` on X and Z: `2^level`.
///
/// A level above [`MAX_LOD_LEVEL`] counts as [`MAX_LOD_LEVEL`], so the function is total
/// (a shift by 32 or more would overflow).
///
/// # Example
///
/// ```
/// use vox_world::cell_size;
///
/// assert_eq!(cell_size(0), 1);
/// assert_eq!(cell_size(2), 4);
/// ```
pub const fn cell_size(level: u8) -> i32 {
    let level = if level > MAX_LOD_LEVEL {
        MAX_LOD_LEVEL
    } else {
        level
    };
    1 << level
}

/// Size in blocks of one cell of a tile of `level` on each axis `[x, y, z]`: [`cell_size`] on X
/// and Z, and at most [`MAX_VERTICAL_CELL`] on Y. A renderer scales a tile mesh by this, axis
/// by axis.
///
/// # Example
///
/// ```
/// use vox_world::cell_extent;
///
/// assert_eq!(cell_extent(1), [2, 2, 2]);
/// assert_eq!(cell_extent(3), [8, 2, 8]);
/// ```
pub const fn cell_extent(level: u8) -> [i32; 3] {
    let wide = cell_size(level);
    let tall = if wide < MAX_VERTICAL_CELL {
        wide
    } else {
        MAX_VERTICAL_CELL
    };
    [wide, tall, wide]
}

/// Where a tile sits in the world: its level and its position in that level's own grid.
///
/// Level 0 is a chunk: `TilePos::chunk(pos)`. At level `k` the position counts tiles of
/// `32 * 2^k` blocks, so tile `(1, 0, 0)` of level 2 starts at block `x = 128`. A level
/// above [`MAX_LOD_LEVEL`] is clamped to [`MAX_LOD_LEVEL`] by [`TilePos::new`], so two equal
/// tiles are always equal as map keys too (the fields are private for that reason).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TilePos {
    /// Level of detail: cells are `2^level` blocks. At most [`MAX_LOD_LEVEL`].
    level: u8,
    /// Position in the grid of this level.
    pos: ChunkPos,
}

impl TilePos {
    /// The tile of `level` at `pos`. A level above [`MAX_LOD_LEVEL`] becomes
    /// [`MAX_LOD_LEVEL`].
    pub const fn new(level: u8, pos: ChunkPos) -> Self {
        let level = if level > MAX_LOD_LEVEL {
            MAX_LOD_LEVEL
        } else {
            level
        };
        Self { level, pos }
    }

    /// Level of detail: cells are [`cell_size`]`(level)` blocks.
    pub const fn level(self) -> u8 {
        self.level
    }

    /// Position in the grid of this tile's level.
    pub const fn pos(self) -> ChunkPos {
        self.pos
    }

    /// The full-detail tile (level 0) that is the chunk at `pos`.
    pub const fn chunk(pos: ChunkPos) -> Self {
        Self::new(0, pos)
    }

    /// Edge length of the tile in blocks on X and Z: 32 cells of [`cell_size`] blocks each.
    pub const fn extent(self) -> i32 {
        CHUNK_SIZE_I32 * cell_size(self.level)
    }

    /// Height of the tile (one layer) in blocks on Y: 32 cells of [`cell_extent`]`[1]` blocks.
    pub const fn height(self) -> i32 {
        CHUNK_SIZE_I32 * cell_extent(self.level)[1]
    }

    /// World position of the tile's lowest corner in blocks. Saturates like
    /// [`ChunkPos::origin`] far outside the usable world instead of wrapping.
    pub const fn origin(self) -> [i32; 3] {
        let extent = self.extent();
        [
            self.pos.x.saturating_mul(extent),
            self.pos.y.saturating_mul(self.height()),
            self.pos.z.saturating_mul(extent),
        ]
    }
}

/// Half a cell in blocks: the offset of the centre block from a cell's lowest corner, and the
/// amount added before the division that rounds a height to a cell row.
const fn half_cell(cell: i32) -> i32 {
    cell / 2
}

/// `height / cell` rounded to the nearest integer, a tie rounding up. As integer arithmetic
/// that is `floor((height + cell / 2) / cell)`, which is also right for negative heights
/// (`div_euclid` floors, so -3 with a cell of 4 gives -1, not 0). With a cell of 1 it is
/// `height` itself.
fn round_to_cell(height: i32, cell: i32) -> i32 {
    height.saturating_add(half_cell(cell)).div_euclid(cell)
}

/// The cell row (cell index along Y, in the level's grid) that holds the surface block at
/// `height`: the height in cells of [`cell_extent`]`(level)[1]` blocks, rounded to nearest.
fn surface_cell(height: i32, level: u8) -> i32 {
    round_to_cell(height, cell_extent(level)[1])
}

/// The tile layers (tile `y` coordinates, inclusive) of level `level` that can hold terrain:
/// from layer 0, whose bottom is below the lowest possible ground, to the layer of the highest
/// possible ground cell ([`MAX_SURFACE`]). A tile of level 1 or more is 64 blocks tall (cells
/// of 2 blocks), so the mountains (up to block 160) need layers 0 to 2 at every such level.
/// A tile of any level shows its terrain in these layers.
///
/// # Example
///
/// ```
/// use vox_world::tile_layers;
///
/// assert_eq!(tile_layers(1), 0..=2);
/// assert_eq!(tile_layers(4), 0..=2);
/// ```
pub fn tile_layers(level: u8) -> RangeInclusive<i32> {
    let top_cell = surface_cell(MAX_SURFACE, level);
    0..=top_cell.div_euclid(CHUNK_SIZE_I32)
}

/// The tile layers of tiles of `level` that can show a face: the layers of [`tile_layers`]
/// minus those under the sea, which are uniform and cost neither a job nor a mesh.
///
/// Every column's top (ground or water) is at least [`SEA_LEVEL`], so every cell row under the
/// one that holds the sea level is solid with solid neighbours, in every column: no face. The
/// first layer is the one that holds that row. The layers above are not skipped: whether a
/// tile has mountains in it is not known without sampling its columns (a bound from the
/// lattice values of the mountain field is always above the threshold, because the threshold
/// is close to the field's median, measured), so a tile of flat land still has a layer for
/// the mountains that may be there; its job finds it empty.
///
/// # Example
///
/// ```
/// use vox_world::tile_layers_in;
///
/// // Tiles of level 1 or more are 64 blocks tall; the sea level (64) is the bottom of layer 1.
/// assert_eq!(tile_layers_in(1), 1..=2);
/// assert_eq!(tile_layers_in(4), 1..=2);
/// ```
pub fn tile_layers_in(level: u8) -> RangeInclusive<i32> {
    let first = surface_cell(SEA_LEVEL, level).div_euclid(CHUNK_SIZE_I32);
    first..=*tile_layers(level).end()
}

/// The number of layers in [`tile_layers_in`] for a tile of `level`: what the mesh budget of a
/// selection counts per tile (a tile of level 0 is one column of chunks, counted as one).
///
/// # Example
///
/// ```
/// use vox_world::tile_layer_bound;
///
/// assert_eq!(tile_layer_bound(0), 1);
/// assert_eq!(tile_layer_bound(1), tile_layer_bound(4));
/// ```
pub fn tile_layer_bound(level: u8) -> usize {
    if level == 0 {
        return 1;
    }
    tile_layers_in(level).count()
}

/// Generates the terrain of the tile `tile` as a chunk of cells, without trees. The same
/// arguments always give the same chunk, and level 0 equals the terrain of
/// [`generate_chunk`](crate::generate_chunk) with its trees left out (tiles ignore trees at
/// every level; the full-detail chunks draw them).
///
/// From level 1 up, a cell column takes the **mean of the landscape at its 4 corners**: the
/// blocks at the cell's lowest corner and one cell further on X, on Z and on both (a 2 x 2 box
/// filter, so the terrain is smoothed and not lifted). Neighbouring cells share corners, and
/// the corners of level `k + 1` are corners of level `k`, so levels share samples. The ground
/// height and the water level are averaged and rounded to the nearest block; the biome is that
/// of the lowest corner. Level 0 is the column's own block. With `g` the ground height and `t`
/// the top (the water surface where the column has water, else `g`), the cells are solid up to
/// and including row `surface_cell(t)` (see that function: `t` in cells of [`cell_extent`]`[1]`
/// blocks, rounded to nearest, ties up, floor-based for negative heights). Which block a solid cell holds follows the full-detail column:
///
/// - the cells between the ground cell (`surface_cell(g)`) and the top cell are water,
///   the top cell included;
/// - the ground cell is the biome's surface block;
/// - a cell below the ground cell takes the block the full-detail column has at the cell's
///   highest block, but at most one below the ground, by the same layer rule as the generator
///   (filler within the filler depth, stone deeper). The filler layer is 3 blocks, thinner
///   than a cell at coarse levels, so the cell under the surface is filler in most columns at
///   every level and deeper cells are stone;
/// - the cell row that holds [`WORLD_FLOOR_Y`] and every row below it is `blocks.bedrock`;
/// - everything above the top cell is air.
///
/// At coarse levels a shallow river or lake can round away (its water surface and its
/// ground fall in the same cell row), so far away only the seas and the big lakes show water.
///
/// The result is correct for any tile layer, the way [`generate_chunk`](crate::generate_chunk)
/// is: a layer above every surface is all air, a layer below the floor all bedrock, so a
/// worker can ask for any layer without first checking the world bounds. [`tile_layers`]
/// says which layers can hold terrain.
///
/// The cost is 1,089 column evaluations (33 x 33 corners; 1,024 at level 0) and one fill,
/// about that of one chunk.
///
/// # Example
///
/// ```
/// use vox_world::{generate_lod_chunk, BlockId, ChunkPos, LocalPos, TerrainBlocks, TilePos};
///
/// let blocks = TerrainBlocks {
///     grass: BlockId(1),
///     dirt: BlockId(2),
///     stone: BlockId(3),
///     sand: BlockId(4),
///     gravel: BlockId(5),
///     snow: BlockId(6),
///     water: BlockId(7),
///     log: BlockId(8),
///     leaves: BlockId(9),
///     bedrock: BlockId(10),
/// };
/// // Level 2: cells of 4 blocks, so this tile covers 128 x 128 x 128 blocks. Layer 0 holds
/// // the deep ground, so it has stone.
/// let tile = generate_lod_chunk(1, TilePos::new(2, ChunkPos::new(0, 0, 0)), &blocks);
/// assert!(LocalPos::all().any(|pos| tile.get(pos) == blocks.stone));
/// ```
pub fn generate_lod_chunk(seed: u32, tile: TilePos, blocks: &TerrainBlocks) -> Chunk {
    let mut chunk = Chunk::new();
    let level = tile.level();
    let [cell, cell_height, _] = cell_extent(level);
    let [origin_x, _, origin_z] = tile.origin();
    let base_row = i64::from(tile.pos().y) * CHUNK_SIZE_I64;
    let floor_row = i64::from(WORLD_FLOOR_Y).div_euclid(i64::from(cell_height));
    // One block more than the tile, for the far corners of the last cells.
    let last = tile.extent();
    let landscape = Landscape::for_area(
        seed,
        [origin_x, origin_z],
        [origin_x.saturating_add(last), origin_z.saturating_add(last)],
    );
    let mut corners = CornerRows::new(&landscape, origin_x, origin_z, cell);
    // HOT PATH: 1,024 cell columns per tile, from 1,089 corner samples at levels above 0
    // (each corner is shared by four cells, so a row of corners is sampled once and kept for
    // the next row), the same cost as one chunk; the cells of a column are written by one loop.
    for z in 0..CHUNK_SIZE {
        corners.advance(&landscape, origin_x, origin_z, cell, z);
        for x in 0..CHUNK_SIZE {
            let info = if level == 0 {
                // Level 0 is the block itself, so it equals `generate_chunk`.
                landscape.column(
                    origin_x.saturating_add(x as i32),
                    origin_z.saturating_add(z as i32),
                )
            } else {
                corners.cell(x)
            };
            let column = CellColumn {
                base_row,
                top_row: i64::from(surface_cell(info.top(), level)),
                ground_row: i64::from(surface_cell(info.ground, level)),
                floor_row,
                ground: info.ground,
                cell_height,
                layers: Layers::of(&info, blocks),
                water: blocks.water,
            };
            fill_cell_column(&mut chunk, x, z, &column, blocks.bedrock);
        }
    }
    chunk
}

/// Corner samples per tile axis: one more than the cells, because a cell is bounded by corners
/// on both sides.
const CORNERS: usize = CHUNK_SIZE + 1;

/// Number of corners of a cell, the divisor of the mean in [`CornerRows::cell`].
const CELL_CORNERS: i32 = 4;

/// The two rows of cell corners around the cell row being filled, so every corner of a tile is
/// sampled once (decision 0019): the corners of level `k + 1` are a subset of those of level
/// `k` (cells are powers of two on the same grid), so neighbouring levels share samples and a
/// level border does not jump by a whole independent sample.
struct CornerRows {
    /// The corners at the lower edge of the current cell row, `[x]`.
    lower: [ColumnInfo; CORNERS],
    /// The corners at its upper edge.
    upper: [ColumnInfo; CORNERS],
}

impl CornerRows {
    /// Samples the lower edge of cell row 0 into `upper`, which the first
    /// [`CornerRows::advance`] moves down. Level 0 (`cell` is 1) never reads corners, so it
    /// samples nothing.
    fn new(landscape: &Landscape, origin_x: i32, origin_z: i32, cell: i32) -> Self {
        let first = landscape.column(origin_x, origin_z);
        let mut rows = Self {
            lower: [first; CORNERS],
            upper: [first; CORNERS],
        };
        if cell > 1 {
            rows.sample(landscape, origin_x, origin_z, cell);
        }
        rows
    }

    /// Samples the row of corners at world `z` into `upper`.
    fn sample(&mut self, landscape: &Landscape, origin_x: i32, z: i32, cell: i32) {
        for (i, slot) in self.upper.iter_mut().enumerate() {
            // `i <= 32` and `cell <= 128`: far inside `i32`.
            let x = origin_x.saturating_add(i as i32 * cell);
            *slot = landscape.column(x, z);
        }
    }

    /// Moves to cell row `z`: the old upper corners become the lower ones, and the corners at
    /// the upper edge of row `z` are sampled. Does nothing at level 0 (`cell` is 1).
    fn advance(
        &mut self,
        landscape: &Landscape,
        origin_x: i32,
        origin_z: i32,
        cell: i32,
        z: usize,
    ) {
        if cell == 1 {
            return;
        }
        std::mem::swap(&mut self.lower, &mut self.upper);
        let upper_z = origin_z.saturating_add((z as i32 + 1) * cell);
        self.sample(landscape, origin_x, upper_z, cell);
    }

    /// The column of cell `x` in the current row: the mean of its 4 corners' ground and water
    /// level (a 2 x 2 box filter: it smooths without lifting the terrain, which a maximum
    /// would do), rounded to the nearest block. The biome is that of the cell's lowest corner.
    fn cell(&self, x: usize) -> ColumnInfo {
        let corners = [
            &self.lower[x],
            &self.lower[x + 1],
            &self.upper[x],
            &self.upper[x + 1],
        ];
        let mean = |value: fn(&ColumnInfo) -> i32| {
            let sum: i32 = corners.iter().map(|corner| value(corner)).sum();
            (sum + CELL_CORNERS / 2).div_euclid(CELL_CORNERS)
        };
        ColumnInfo {
            ground: mean(|info| info.ground),
            water_level: mean(|info| info.water_level),
            biome: self.lower[x].biome,
        }
    }
}

// A tile and the corner just past it are scanned for lakes as one area. Tiles are aligned to
// their own extent, a power of two, so a tile of `n` lake cells (or less) touches at most
// `n + 1` of them with that corner, and the landscape must keep that many.
const _: () = assert!(
    CHUNK_SIZE_I32 * cell_size(MAX_LOD_LEVEL) + LAKE_CELL <= LAKE_CELL * LAKE_CELLS_PER_AXIS as i32
);

/// What [`fill_cell_column`] needs to know about one column of cells.
struct CellColumn {
    /// Cell row of the tile's lowest cell row.
    base_row: i64,
    /// Cell row of the top cell (the water surface, or the ground cell).
    top_row: i64,
    /// Cell row of the ground cell, which holds the surface block.
    ground_row: i64,
    /// Cell row that holds the world floor.
    floor_row: i64,
    /// Ground height in blocks, sampled at the column's centre.
    ground: i32,
    /// Cell height in blocks.
    cell_height: i32,
    /// The blocks of the column's layers.
    layers: Layers,
    /// The water block.
    water: BlockId,
}

/// Writes the solid cells of one column: rows from the tile's bottom up to the top cell
/// or the tile's top, whichever is lower. Rows above are left as air.
fn fill_cell_column(chunk: &mut Chunk, x: usize, z: usize, column: &CellColumn, bedrock: BlockId) {
    let highest = (column.top_row - column.base_row).min(CHUNK_SIZE_I64 - 1);
    if highest < 0 {
        return;
    }
    for local in 0..=highest {
        let block = cell_block(column.base_row + local, column, bedrock);
        // `local` is in `0..32` and `x`, `z` come from the tile loops, so `new` cannot fail;
        // the library never panics, so the impossible case is skipped.
        if let Some(pos) = LocalPos::new(x, local as usize, z) {
            chunk.set(pos, block);
        }
    }
}

/// The block of the solid cell at `row` (at or below the top cell), see
/// [`generate_lod_chunk`] for the rules.
fn cell_block(row: i64, column: &CellColumn, bedrock: BlockId) -> BlockId {
    if row <= column.floor_row {
        return bedrock;
    }
    if row > column.ground_row {
        return column.water;
    }
    if row == column.ground_row {
        return column.layers.surface;
    }
    let cell = i64::from(column.cell_height);
    let highest_block = row * cell + (cell - 1);
    // At most one below the ground: a cell under the ground cell is never the surface.
    let sampled = highest_block.min(i64::from(column.ground) - 1);
    // At least 1 because `sampled <= ground - 1`; the conversion cannot fail for heights and
    // rows near the world, and the fallback (a very deep cell: stone) is only a guard.
    let depth = i32::try_from(i64::from(column.ground) - sampled).unwrap_or(i32::MAX);
    block_at_depth(depth, &column.layers)
}

/// A chunk made of `block` only. The stand-in below a tile (use the bedrock block) so the
/// underside of the terrain, which nobody can see, produces no faces.
pub fn solid_chunk(block: BlockId) -> Chunk {
    let mut chunk = Chunk::new();
    for pos in LocalPos::all() {
        chunk.set(pos, block);
    }
    chunk
}

/// Meshes a tile **alone**: no horizontal neighbours, so every side of the tile that holds
/// solid cells becomes a wall down to the bottom (the skirts), and `below` stands in for
/// the layer under it (see [`solid_chunk`]). A tile mesh therefore depends only on the tile,
/// never on the tiles beside it or their levels. Replaces the contents of `mesh`.
///
/// Water goes to the `water` stream as its top only, "deep" where the column reaches the
/// stand-in (decision 0020, step 5d).
pub fn build_tile_mesh_into(
    tile: &Chunk,
    below: &Chunk,
    textures: &FaceTextures,
    mesh: &mut ChunkMesh,
) {
    let mut around = [None; Face::COUNT];
    around[usize::from(Face::NegY.index())] = Some(below);
    let rules = Rules {
        textures,
        tile: true,
    };
    build_mesh_with_rules_into(tile, &Neighbours::new(around), &rules, mesh);
}

/// Vertex coordinate of the far border of a tile: `CHUNK_SIZE`, which fits the `u8` of
/// [`ChunkVertex`](crate::ChunkVertex) positions (checked below).
const BORDER: u8 = CHUNK_SIZE as u8;
const _: () = assert!(CHUNK_SIZE <= u8::MAX as usize);

/// How many quads of a tile mesh are skirts: sideways quads (`+-X`, `+-Z`) that lie on the
/// tile's own border plane, the walls that close the crack to a neighbour of another level.
/// A tile meshed with [`build_tile_mesh_into`] has them on every side where it is solid.
pub fn skirt_quads(mesh: &ChunkMesh) -> usize {
    let border = BORDER;
    mesh.vertices
        .chunks_exact(VERTICES_PER_QUAD)
        .filter(|quad| {
            let [x, _, z] = quad[0].position;
            let face = quad[0].face;
            (face == Face::NegX.index() && x == 0)
                || (face == Face::PosX.index() && x == border)
                || (face == Face::NegZ.index() && z == 0)
                || (face == Face::PosZ.index() && z == border)
        })
        .count()
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;
    use crate::bounds::{HIGHEST_CHUNK_LAYER, LOWEST_CHUNK_LAYER};
    use crate::landscape::ColumnInfo;
    use crate::mesh::identity_textures;
    use crate::terrain::{TEST_BLOCKS, generate_chunk_without_trees};

    const GRASS: BlockId = TEST_BLOCKS.grass;
    const DIRT: BlockId = TEST_BLOCKS.dirt;
    const STONE: BlockId = TEST_BLOCKS.stone;
    const BEDROCK: BlockId = TEST_BLOCKS.bedrock;
    const WATER: BlockId = TEST_BLOCKS.water;

    fn lod(seed: u32, level: u8, x: i32, y: i32, z: i32) -> Chunk {
        generate_lod_chunk(
            seed,
            TilePos::new(level, ChunkPos::new(x, y, z)),
            &TEST_BLOCKS,
        )
    }

    fn at(chunk: &Chunk, x: usize, y: usize, z: usize) -> BlockId {
        LocalPos::new(x, y, z).map_or(BlockId::AIR, |pos| chunk.get(pos))
    }

    fn same(a: &Chunk, b: &Chunk) -> bool {
        LocalPos::all().all(|pos| a.get(pos) == b.get(pos))
    }

    /// Row of the topmost non-air cell of a column, or `None` for an empty column.
    fn top_row(chunk: &Chunk, x: usize, z: usize) -> Option<usize> {
        (0..CHUNK_SIZE)
            .rev()
            .find(|&y| !at(chunk, x, y, z).is_air())
    }

    #[test]
    fn level_zero_equals_generate_chunk() {
        for seed in [0, 1, 2, 99, 0xDEAD_BEEF] {
            for layer in [
                LOWEST_CHUNK_LAYER - 1,
                LOWEST_CHUNK_LAYER,
                LOWEST_CHUNK_LAYER + 1,
                -1,
                0,
                1,
                2,
                3,
                HIGHEST_CHUNK_LAYER,
                HIGHEST_CHUNK_LAYER + 1,
            ] {
                for (x, z) in [(0, 0), (-1, 0), (3, -2), (-17, 40), (1000, -1000)] {
                    let pos = ChunkPos::new(x, layer, z);
                    let expected = generate_chunk_without_trees(seed, pos, &TEST_BLOCKS);
                    let tile = generate_lod_chunk(seed, TilePos::chunk(pos), &TEST_BLOCKS);
                    assert!(same(&expected, &tile), "seed {seed}, chunk {pos:?}");
                }
            }
        }
    }

    #[test]
    fn cell_size_is_a_power_of_two_and_clamped() {
        assert_eq!(cell_size(0), 1);
        assert_eq!(cell_size(1), 2);
        assert_eq!(cell_size(MAX_LOD_LEVEL), 128);
        assert_eq!(cell_size(MAX_LOD_LEVEL + 1), 128);
        assert_eq!(cell_size(u8::MAX), 128);
    }

    #[test]
    fn cell_extent_caps_the_vertical_cell() {
        assert_eq!(cell_extent(0), [1, 1, 1]);
        assert_eq!(cell_extent(1), [2, 2, 2]);
        assert_eq!(cell_extent(2), [4, MAX_VERTICAL_CELL, 4]);
        for level in [3, MAX_LOD_LEVEL, u8::MAX] {
            let wide = cell_size(level);
            assert_eq!(cell_extent(level), [wide, MAX_VERTICAL_CELL, wide]);
        }
    }

    #[test]
    fn no_cell_is_taller_than_the_cap_or_wider_than_it_is_tall() {
        for level in 0..=MAX_LOD_LEVEL {
            let [wide, tall, deep] = cell_extent(level);
            assert!(tall <= MAX_VERTICAL_CELL && tall <= wide);
            assert_eq!(wide, deep);
        }
    }

    #[test]
    fn tile_origin_and_extent_follow_the_level() {
        // Level 2: cells of 4 blocks wide and 2 tall, so a tile is 128 wide and 64 tall.
        let tile = TilePos::new(2, ChunkPos::new(1, -1, 3));
        assert_eq!(tile.extent(), 128);
        assert_eq!(tile.height(), 64);
        assert_eq!(tile.origin(), [128, -64, 384]);
        assert_eq!(
            TilePos::chunk(ChunkPos::new(1, 2, 3)).origin(),
            [32, 64, 96]
        );
        assert_eq!(TilePos::new(4, ChunkPos::ORIGIN).extent(), 512);
        assert_eq!(TilePos::new(4, ChunkPos::ORIGIN).height(), 64);
        assert_eq!(TilePos::chunk(ChunkPos::ORIGIN).height(), 32);
    }

    #[test]
    fn tile_origin_saturates() {
        let far = TilePos::new(4, ChunkPos::new(i32::MAX, i32::MIN, i32::MAX));
        assert_eq!(far.origin(), [i32::MAX, i32::MIN, i32::MAX]);
    }

    #[test]
    fn surface_cell_rounds_to_nearest_with_ties_up() {
        // Hand-computed: level 2 has cells of 4, so heights 8..=9 are row 2, 10..=13 row 3.
        for (height, row) in [(8, 2), (9, 2), (10, 3), (11, 3), (12, 3), (13, 3), (14, 4)] {
            assert_eq!(round_to_cell(height, 4), row, "height {height}");
        }
        // Cells of 2: ties (odd heights) round up.
        for (height, row) in [(8, 4), (9, 5), (10, 5), (11, 6)] {
            assert_eq!(round_to_cell(height, 2), row, "height {height}");
        }
        // Cells of 16; 8 is exactly the tie, 7 is below it.
        assert_eq!(round_to_cell(7, 16), 0);
        assert_eq!(round_to_cell(8, 16), 1);
        assert_eq!(round_to_cell(23, 16), 1);
        assert_eq!(round_to_cell(24, 16), 2);
        // A cell of 1 is the identity, negative heights included.
        for height in [-513, -1, 0, 24] {
            assert_eq!(round_to_cell(height, 1), height);
        }
        // The surface row of a level is the rounding to its vertical cell: 2 from level 1 up.
        for level in 1..=MAX_LOD_LEVEL {
            assert_eq!(surface_cell(9, level), 5);
        }
        assert_eq!(surface_cell(9, 0), 9);
    }

    #[test]
    fn surface_cell_rounds_negative_heights_down_towards_the_nearer_row() {
        // Level 2: -2 is the tie between rows -1 (-4) and 0 (0), and ties go up.
        for (height, row) in [(-1, 0), (-2, 0), (-3, -1), (-5, -1), (-6, -1), (-7, -2)] {
            assert_eq!(round_to_cell(height, 4), row, "height {height}");
        }
        for (height, row) in [(-1, 0), (-2, -1), (-3, -1), (-4, -2), (-5, -2)] {
            assert_eq!(round_to_cell(height, 2), row, "height {height}");
        }
    }

    #[test]
    fn surface_cell_is_within_half_a_cell_of_the_height() {
        for level in 0..=MAX_LOD_LEVEL {
            let cell = cell_extent(level)[1];
            for height in -600..600 {
                let blocks_from_row = i64::from(surface_cell(height, level)) * i64::from(cell);
                let error = (blocks_from_row - i64::from(height)).abs();
                assert!(
                    error <= i64::from(cell) / 2,
                    "level {level}, height {height}"
                );
            }
        }
    }

    /// The landscape column at a literal world column `(x, z)`, computed on its own (never
    /// from the tile code under test).
    fn info_at(seed: u32, x: i32, z: i32) -> ColumnInfo {
        Landscape::for_area(seed, [x, z], [x, z]).column(x, z)
    }

    /// What a tile of `level` makes of the cell whose lowest corner is the world column
    /// `(wx, wz)`, computed on its own: the mean (rounded to the nearest block) of the ground and
    /// the water level of the four corners, and the biome of the lowest one.
    fn cell_info(seed: u32, level: u8, wx: i32, wz: i32) -> ColumnInfo {
        let cell = 1_i32 << level;
        let corners = [
            info_at(seed, wx, wz),
            info_at(seed, wx + cell, wz),
            info_at(seed, wx, wz + cell),
            info_at(seed, wx + cell, wz + cell),
        ];
        let mean = |value: fn(&ColumnInfo) -> i32| {
            let sum: i32 = corners.iter().map(value).sum();
            (sum as f64 / 4.0 + 0.5).floor() as i32
        };
        ColumnInfo {
            ground: mean(|info| info.ground),
            water_level: mean(|info| info.water_level),
            biome: corners[0].biome,
        }
    }

    /// The cells of one column of the tile column `(tx, tz)` of `level`, from row 0 of tile
    /// layer 0 up through the highest layer that can hold terrain: `rows[i]` is cell row `i`.
    fn cell_column(seed: u32, level: u8, tx: i32, tz: i32, x: usize, z: usize) -> Vec<BlockId> {
        let mut rows = Vec::new();
        for layer in tile_layers(level) {
            let tile = lod(seed, level, tx, layer, tz);
            rows.extend((0..CHUNK_SIZE).map(|y| at(&tile, x, y, z)));
        }
        rows
    }

    /// Index of the topmost non-air cell of a cell column.
    fn top_of(rows: &[BlockId]) -> usize {
        rows.iter().rposition(|b| !b.is_air()).unwrap()
    }

    /// The world column of the lowest corner of cell `(x, z)` of the level's tile column
    /// `(tx, tz)`: the tile's origin plus the cell's start, written out by hand.
    fn corner_of(level: u8, tx: i32, tz: i32, x: usize, z: usize) -> (i32, i32) {
        let cell = 1_i32 << level;
        let extent = 32 * cell;
        (tx * extent + x as i32 * cell, tz * extent + z as i32 * cell)
    }

    #[test]
    fn tile_layers_reach_the_highest_ground() {
        assert_eq!(tile_layers(0), 0..=5);
        for level in 1..=MAX_LOD_LEVEL {
            assert_eq!(tile_layers(level), 0..=2);
        }
        for level in 0..=MAX_LOD_LEVEL {
            // The layer after the last one is air for every column: the highest top cell.
            let top_cell = i64::from(surface_cell(MAX_SURFACE, level));
            let last = i64::from(*tile_layers(level).end());
            assert!(top_cell < (last + 1) * 32 && top_cell >= last * 32);
        }
    }

    #[test]
    fn cell_columns_average_the_four_corners_of_the_cell() {
        // Level 2, tile (1, ., -1): its origin is block (128, ., -128), a cell is 4 blocks,
        // so cell (5, ., 7) has its lowest corner at x = 128 + 5*4 = 148 and
        // z = -128 + 7*4 = -100.
        let seed = 7;
        assert_eq!(corner_of(2, 1, -1, 5, 7), (148, -100));
        for ((x, z), (wx, wz)) in [
            ((5, 7), (148, -100)),
            ((0, 0), (128, -128)),
            ((31, 31), (252, -4)),
        ] {
            let top = cell_info(seed, 2, wx, wz).top();
            let rows = cell_column(seed, 2, 1, -1, x, z);
            assert_eq!(
                top_of(&rows),
                surface_cell(top, 2) as usize,
                "cell ({x}, {z})"
            );
        }
    }

    #[test]
    fn the_ground_cell_is_the_surface_water_is_above_it_and_filler_or_stone_below() {
        for level in 1..=MAX_LOD_LEVEL {
            let (tx, tz) = (-2, 5);
            let mut filler = 0;
            let mut water = 0;
            for z in 0..CHUNK_SIZE {
                for x in 0..CHUNK_SIZE {
                    let (wx, wz) = corner_of(level, tx, tz, x, z);
                    let info = cell_info(3, level, wx, wz);
                    let layers = crate::terrain::Layers::of(&info, &TEST_BLOCKS);
                    let rows = cell_column(3, level, tx, tz, x, z);
                    let ground = surface_cell(info.ground, level) as usize;
                    let top = surface_cell(info.top(), level) as usize;
                    assert_eq!(top_of(&rows), top, "level {level} ({x}, {z})");
                    assert_eq!(rows[ground], layers.surface, "level {level} ({x}, {z})");
                    for (row, block) in rows.iter().enumerate().take(top + 1).skip(ground + 1) {
                        assert_eq!(*block, WATER, "level {level} ({x}, {z}) row {row}");
                        water += 1;
                    }
                    for (row, block) in rows.iter().enumerate().take(ground) {
                        assert!(
                            *block == layers.filler || *block == layers.stone || *block == BEDROCK,
                            "level {level} ({x},{row},{z})"
                        );
                        filler += usize::from(*block == layers.filler);
                    }
                }
            }
            // The filler layer is 3 blocks: the cell under the surface is filler in most columns.
            assert!(filler > 0, "level {level}");
            let _ = water;
        }
    }

    #[test]
    fn cells_below_the_surface_follow_the_block_rule_at_their_top_block() {
        // Independent of `block_at_depth`: filler if the cell's highest block (capped one
        // below the ground) is within 3 blocks of the ground, else stone.
        let seed = 5;
        for level in 1..=MAX_LOD_LEVEL {
            let cell = cell_extent(level)[1];
            for z in (0..CHUNK_SIZE).step_by(3) {
                for x in (0..CHUNK_SIZE).step_by(3) {
                    let (wx, wz) = corner_of(level, 0, 0, x, z);
                    let info = cell_info(seed, level, wx, wz);
                    let layers = crate::terrain::Layers::of(&info, &TEST_BLOCKS);
                    let rows = cell_column(seed, level, 0, 0, x, z);
                    let ground_row = surface_cell(info.ground, level) as usize;
                    for (row, block) in rows.iter().enumerate().take(ground_row) {
                        if (row as i32) * cell <= WORLD_FLOOR_Y {
                            continue;
                        }
                        let highest = (row as i32 * cell + cell - 1).min(info.ground - 1);
                        let expected = if info.ground - highest <= 3 {
                            layers.filler
                        } else {
                            layers.stone
                        };
                        assert_eq!(*block, expected, "level {level} ({x},{row},{z})");
                    }
                }
            }
        }
    }

    /// The block of cell row `row` of a column with ground height `ground` and top `top` and
    /// cells `cell` blocks tall, grass over dirt, with water.
    fn column_block(ground: i32, top: i32, cell: i32, row: i64) -> BlockId {
        let column = CellColumn {
            base_row: 0,
            top_row: i64::from(round_to_cell(top, cell)),
            ground_row: i64::from(round_to_cell(ground, cell)),
            floor_row: WORLD_FLOOR_Y.div_euclid(cell).into(),
            ground,
            cell_height: cell,
            layers: crate::terrain::Layers {
                surface: GRASS,
                filler: DIRT,
                stone: STONE,
            },
            water: WATER,
        };
        cell_block(row, &column, BEDROCK)
    }

    #[test]
    fn hand_computed_columns() {
        // Height 21, cells of 4: the surface row is (21 + 2) / 4 = 5. Row 4 has its
        // highest block at 19, 2 below the surface: dirt. Row 3: block 15, 6 below: stone.
        assert_eq!(column_block(21, 21, 4, 5), GRASS);
        assert_eq!(column_block(21, 21, 4, 4), DIRT);
        assert_eq!(column_block(21, 21, 4, 3), STONE);
        // Height 9, cells of 2: surface row (9 + 1) / 2 = 5, whose cell reaches
        // block 11. Row 4 reaches block 9 = the surface, capped to 8 (never grass under the
        // top): dirt. Row 3: block 7, 2 below: dirt. Row 2: block 5, 4 below: stone.
        assert_eq!(column_block(9, 9, 2, 5), GRASS);
        assert_eq!(column_block(9, 9, 2, 4), DIRT);
        assert_eq!(column_block(9, 9, 2, 3), DIRT);
        assert_eq!(column_block(9, 9, 2, 2), STONE);
        // Cells of 1 are the plain layer rule: height 9, rows 8..=6 dirt, 5 stone.
        assert_eq!(column_block(9, 9, 1, 9), GRASS);
        assert_eq!(column_block(9, 9, 1, 6), DIRT);
        assert_eq!(column_block(9, 9, 1, 5), STONE);
    }

    #[test]
    fn hand_computed_columns_with_water() {
        // Ground 61 under water up to 64. Cells of 1: 62..=64 water, 61 the surface.
        for row in 62..=64 {
            assert_eq!(column_block(61, 64, 1, row), WATER);
        }
        assert_eq!(column_block(61, 64, 1, 61), GRASS);
        assert_eq!(column_block(61, 64, 1, 60), DIRT);
        // Cells of 4: ground row (61 + 2) / 4 = 15, top row (64 + 2) / 4 = 16: one
        // water cell on top of the surface cell; cells of 8: both are row 8, so
        // a shallow river rounds away and shows its bed.
        assert_eq!(column_block(61, 64, 4, 16), WATER);
        assert_eq!(column_block(61, 64, 4, 15), GRASS);
        assert_eq!(column_block(61, 64, 8, 8), GRASS);
        // A deep sea: ground 30, water 64, cells of 4: rows 9..=16 are water over the floor cell 8.
        assert_eq!(column_block(30, 64, 4, 16), WATER);
        assert_eq!(column_block(30, 64, 4, 9), WATER);
        assert_eq!(column_block(30, 64, 4, 8), GRASS);
    }

    #[test]
    fn tiles_are_fixed_to_the_world_grid() {
        let seed = 11;
        // Level 1: tile (1, ., 0) cell (0, 3) has its lowest corner at x = 64,
        // z = 3*2; tile (-1, ., 0) cell (31, 0) at x = -64 + 62 = -2, z = 0.
        assert_eq!(corner_of(1, 1, 0, 0, 3), (64, 6));
        assert_eq!(corner_of(1, -1, 0, 31, 0), (-2, 0));
        let east = cell_column(seed, 1, 1, 0, 0, 3);
        let west = cell_column(seed, 1, -1, 0, 31, 0);
        assert_eq!(
            top_of(&east),
            surface_cell(cell_info(seed, 1, 64, 6).top(), 1) as usize
        );
        assert_eq!(
            top_of(&west),
            surface_cell(cell_info(seed, 1, -2, 0).top(), 1) as usize
        );
    }

    #[test]
    fn level_zero_with_water_and_mountains_equals_the_chunk_in_every_layer_of_a_column() {
        // The cells of level 0 are the blocks of the tree-less chunk, layer by layer, over a
        // sea shore and a mountain: every column of chunks that has a span of 3 layers or more.
        let seed = 1;
        let mut checked = 0;
        'scan: for cz in -30..30 {
            for cx in -30..30 {
                let span = crate::terrain::column_span(seed, cx, cz);
                if span.end() - span.start() >= 2 {
                    for layer in span {
                        let pos = ChunkPos::new(cx, layer, cz);
                        let expected =
                            crate::terrain::generate_chunk_without_trees(seed, pos, &TEST_BLOCKS);
                        let tile = generate_lod_chunk(seed, TilePos::chunk(pos), &TEST_BLOCKS);
                        assert!(same(&expected, &tile), "{pos:?}");
                    }
                    checked += 1;
                    if checked == 3 {
                        break 'scan;
                    }
                }
            }
        }
        assert_eq!(checked, 3);
    }

    #[test]
    fn the_floor_row_cell_is_bedrock_at_every_level() {
        for level in 0..=MAX_LOD_LEVEL {
            let tile_layer =
                WORLD_FLOOR_Y.div_euclid(TilePos::new(level, ChunkPos::ORIGIN).height());
            let tile = lod(1, level, 4, tile_layer, -3);
            for z in 0..CHUNK_SIZE {
                for x in 0..CHUNK_SIZE {
                    assert_eq!(at(&tile, x, 0, z), BEDROCK, "level {level}");
                    assert_eq!(at(&tile, x, 1, z), STONE, "level {level}");
                    assert_eq!(at(&tile, x, CHUNK_SIZE - 1, z), STONE, "level {level}");
                }
            }
        }
    }

    #[test]
    fn layers_below_the_floor_are_bedrock_and_above_the_surface_are_air() {
        for level in 0..=MAX_LOD_LEVEL {
            let extent = TilePos::new(level, ChunkPos::ORIGIN).height();
            let floor_layer = WORLD_FLOOR_Y.div_euclid(extent);
            let below = lod(1, level, 0, floor_layer - 1, 0);
            assert!(LocalPos::all().all(|pos| below.get(pos) == BEDROCK));
            // The first layer that starts above the highest possible surface.
            let ceiling_layer = crate::terrain::MAX_SURFACE.div_euclid(extent) + 1;
            for layer in [ceiling_layer, ceiling_layer + 7, i32::MAX] {
                let above = lod(1, level, 0, layer, 0);
                assert!(
                    LocalPos::all().all(|pos| above.get(pos).is_air()),
                    "level {level}"
                );
            }
        }
    }

    #[test]
    fn layers_between_the_floor_and_the_surface_are_solid() {
        // Level 1, tile layer -1 spans blocks -64..0: all stone (floor is at -512).
        let tile = lod(1, 1, 0, -1, 0);
        assert!(LocalPos::all().all(|pos| tile.get(pos) == STONE));
    }

    #[test]
    fn extreme_positions_do_not_panic() {
        let extremes = [i32::MIN, i32::MIN + 1, -1, 0, 1, i32::MAX - 1, i32::MAX];
        for level in [0, 1, 3, MAX_LOD_LEVEL, MAX_LOD_LEVEL + 1, u8::MAX] {
            for x in extremes {
                for y in extremes {
                    for z in [i32::MIN, 0, i32::MAX] {
                        lod(1, level, x, y, z);
                    }
                }
            }
        }
    }

    #[test]
    fn generation_is_deterministic_and_depends_on_the_seed() {
        assert!(same(&lod(7, 2, 3, 0, -4), &lod(7, 2, 3, 0, -4)));
        assert!(!same(&lod(1, 2, 3, 0, -4), &lod(2, 2, 3, 0, -4)));
        // Neighbouring tiles differ (the terrain is not flat across 128 blocks).
        assert!(!same(&lod(1, 2, 0, 0, 0), &lod(1, 2, 1, 0, 0)));
    }

    /// Meshes a tile alone with the solid stand-in below, as a worker would.
    fn mesh_chunk(tile: &Chunk) -> ChunkMesh {
        let below = solid_chunk(BEDROCK);
        let mut mesh = ChunkMesh::default();
        build_tile_mesh_into(tile, &below, &identity_textures(), &mut mesh);
        mesh
    }

    #[test]
    fn tile_water_is_the_top_only_and_deep_at_the_stand_in() {
        let mut tile = Chunk::new();
        let textures = identity_textures().with_translucent(&[WATER]);
        // A block of water in the middle: only its top, in the water stream.
        tile.set(LocalPos::new(10, 10, 10).expect("inside the chunk"), WATER);
        let mut mesh = ChunkMesh::default();
        build_tile_mesh_into(&tile, &solid_chunk(BEDROCK), &textures, &mut mesh);
        assert_eq!(mesh.quad_count(), 0);
        assert_eq!(mesh.water.len(), 1);
        assert_eq!(mesh.water[0].face_index(), Face::PosY.index());
        assert_eq!(mesh.water[0].water_depth(), 1);
        // A column of water down to row 0 sits on the stand-in: deep.
        for y in 0..CHUNK_SIZE / 2 {
            tile.set(LocalPos::new(3, y, 3).expect("inside"), WATER);
        }
        build_tile_mesh_into(&tile, &solid_chunk(BEDROCK), &textures, &mut mesh);
        assert!(
            mesh.water
                .iter()
                .all(|q| q.face_index() == Face::PosY.index())
        );
        assert!(
            mesh.water
                .iter()
                .any(|q| q.water_depth() == crate::quad::MAX_WATER_DEPTH)
        );
    }

    fn mesh_tile(level: u8) -> ChunkMesh {
        mesh_chunk(&lod(1, level, 0, 0, 0))
    }

    #[test]
    fn tile_meshes_pack_to_the_same_quads_at_every_level() {
        for level in 0..=MAX_LOD_LEVEL {
            for tile in [
                lod(1, level, 0, 0, 0),
                lod(2, level, -3, 0, 4),
                solid_chunk(BEDROCK),
            ] {
                crate::quad::assert_packs_to_the_same_quads(&mesh_chunk(&tile));
            }
        }
    }

    const SIDES: [Face; 4] = [Face::PosX, Face::NegX, Face::PosZ, Face::NegZ];

    /// The cell column `(x, z)` that lies along border `side` at position `index`.
    fn border_column(side: Face, index: usize) -> (usize, usize) {
        match side {
            Face::NegX => (0, index),
            Face::PosX => (CHUNK_SIZE - 1, index),
            Face::NegZ => (index, 0),
            _ => (index, CHUNK_SIZE - 1),
        }
    }

    #[test]
    fn border_plane_quads_cover_every_border_column_from_row_zero_to_its_top() {
        for level in 1..=MAX_LOD_LEVEL {
            let tile = lod(1, level, 0, 0, 0);
            let mesh = mesh_tile(level);
            for side in SIDES {
                let plane = if matches!(side, Face::PosX | Face::PosZ) {
                    BORDER
                } else {
                    0
                };
                // Which unit squares of the border plane (position along it, row) are covered.
                let mut covered = HashSet::new();
                for quad in mesh.vertices.chunks_exact(VERTICES_PER_QUAD) {
                    let along_x = matches!(side, Face::PosX | Face::NegX);
                    let normal_axis = if along_x { 0 } else { 2 };
                    let along_axis = 2 - normal_axis;
                    if quad[0].face != side.index() || quad[0].position[normal_axis] != plane {
                        continue;
                    }
                    let along = quad.iter().map(|v| usize::from(v.position[along_axis]));
                    let rows = quad.iter().map(|v| usize::from(v.position[1]));
                    for index in along.clone().min().unwrap()..along.max().unwrap() {
                        for row in rows.clone().min().unwrap()..rows.clone().max().unwrap() {
                            covered.insert((index, row));
                        }
                    }
                }
                for index in 0..CHUNK_SIZE {
                    let (x, z) = border_column(side, index);
                    let height = top_row(&tile, x, z).unwrap() + 1;
                    for row in 0..CHUNK_SIZE {
                        assert_eq!(
                            covered.contains(&(index, row)),
                            row < height,
                            "level {level}, {side:?}, column {index}, row {row}"
                        );
                    }
                }
            }
            // The solid stand-in below leaves no bottom faces.
            assert_eq!(mesh.face_quads[usize::from(Face::NegY.index())], 0);
        }
    }

    #[test]
    fn skirt_quads_counts_only_quads_on_the_border_planes() {
        let single = |x, z| {
            let mut chunk = Chunk::new();
            chunk.set(LocalPos::new(x, 0, z).unwrap(), STONE);
            skirt_quads(&crate::mesh::build_mesh(&chunk, &identity_textures()))
        };
        // A lone block in a corner touches two border planes, the middle none.
        assert_eq!(single(0, 0), 2);
        assert_eq!(single(CHUNK_SIZE - 1, CHUNK_SIZE - 1), 2);
        assert_eq!(single(5, 5), 0);
    }

    #[test]
    fn skirts_are_part_of_the_side_groups() {
        let mesh = mesh_tile(2);
        let skirts = skirt_quads(&mesh);
        let sideways: u32 = SIDES
            .iter()
            .map(|face| mesh.face_quads[usize::from(face.index())])
            .sum();
        assert!(skirts > 0);
        assert!(skirts <= sideways as usize);
        assert!(skirts < mesh.quad_count());
    }

    /// The tile layer that holds the highest cell of a tile column: the layer with the surface
    /// of its crown (the lower layers are solid below it).
    fn crown_layer(seed: u32, level: u8, x: i32, z: i32) -> i32 {
        tile_layers(level)
            .rev()
            .find(|&layer| {
                let tile = lod(seed, level, x, layer, z);
                LocalPos::all().any(|pos| !tile.get(pos).is_air())
            })
            .unwrap()
    }

    /// The seeds of the skirt test.
    const SHARE_SEEDS: [u32; 5] = [1, 2, 3, 17, 99];

    /// Decision 0017: the most quads of a tile's crown layer over the seeds and tiles tested.
    /// Measured with the vertical cell cap of 2 (the test prints the numbers with
    /// `--nocapture`): the most was 2,290 quads at level 3 in rugged mountains, the mean 269
    /// (level 1), 456, 613 and 622 (levels 2 to 4); the bound is a round number above the most.
    const TILE_MAX_QUADS: usize = 3000;

    #[test]
    fn tiles_stay_far_cheaper_than_a_chunk_at_every_level() {
        for seed in SHARE_SEEDS {
            for level in 1..=MAX_LOD_LEVEL {
                for x in -1..=1 {
                    for z in -1..=1 {
                        let layer = crown_layer(seed, level, x, z);
                        let mesh = mesh_chunk(&lod(seed, level, x, layer, z));
                        let quads = mesh.quad_count();
                        let skirts = skirt_quads(&mesh);
                        println!(
                            "seed {seed} level {level} ({x},{z}) layer {layer}: {quads} quads, {skirts} skirts"
                        );
                        assert!(quads < TILE_MAX_QUADS, "seed {seed}, level {level}");
                        assert!(skirts <= quads);
                    }
                }
            }
        }
    }

    /// The mean top height difference in blocks across level borders over [`SHARE_SEEDS`] and
    /// the borders 0|1 to 3|4 with centre sampling (the code before decision 0019's step 4c,
    /// measured on `main`: 1.2945). Corner sampling alone measured 1.3805: the ledges are the
    /// rounding of a height to a cell of `2^level` blocks. With the vertical cell cap of 2 the
    /// mean is 0.7565 (58 percent); a cap of 1 would give 0.6635 and a cap of 4 0.8628, so the
    /// rest is the real difference between the box-filtered levels, not the rounding.
    const LEDGE_MEAN_CENTRE: f64 = 1.2945;

    /// The most of [`LEDGE_MEAN_CENTRE`] the mean ledge may be: 60 percent. The decision asked
    /// for 50; no cell height reaches it (see above).
    const LEDGE_MAX_SHARE: f64 = 0.6;

    /// The finer level of the coarsest border [`mean_ledge`] measures: the borders 0|1 to 3|4 that
    /// [`LEDGE_MEAN_CENTRE`] was measured on (the levels above 4 came later, decision 0019).
    const LEDGE_LAST_FINE_LEVEL: u8 = 3;

    /// The mean top height difference in blocks across level borders: for each border between
    /// a level `k` tile (west) and a level `k + 1` tile (east), every fine column along it is
    /// compared with the coarse column it touches.
    fn mean_ledge() -> f64 {
        let (mut sum, mut count) = (0_i64, 0_i64);
        for seed in SHARE_SEEDS {
            for level in 0..=LEDGE_LAST_FINE_LEVEL {
                for (cx, cz) in [(0, 0), (5, -2), (-3, 4)] {
                    for half in 0..2 {
                        // The coarse tile `(cx, cz)` of `level + 1`; the fine tile (west of it)
                        // is one of the two level `level` tiles along the coarse tile's side.
                        let fine_z = cz * 2 + half;
                        for z in 0..CHUNK_SIZE {
                            let fine =
                                cell_column(seed, level, cx * 2 - 1, fine_z, CHUNK_SIZE - 1, z);
                            let coarse_z = (half as usize * CHUNK_SIZE + z) / 2;
                            let coarse = cell_column(seed, level + 1, cx, cz, 0, coarse_z);
                            let fine_h = top_of(&fine) as i64 * i64::from(cell_extent(level)[1]);
                            let coarse_h =
                                top_of(&coarse) as i64 * i64::from(cell_extent(level + 1)[1]);
                            sum += (fine_h - coarse_h).abs();
                            count += 1;
                        }
                    }
                }
            }
        }
        sum as f64 / count as f64
    }

    #[test]
    fn ledges_across_level_borders_are_far_lower_than_with_centre_sampling() {
        let mean = mean_ledge();
        println!("mean ledge {mean:.4} blocks");
        assert!(mean <= LEDGE_MEAN_CENTRE * LEDGE_MAX_SHARE, "mean {mean}");
    }

    #[test]
    fn solid_chunk_is_all_one_block() {
        let chunk = solid_chunk(BEDROCK);
        assert!(LocalPos::all().all(|pos| chunk.get(pos) == BEDROCK));
    }

    #[test]
    fn a_level_above_the_maximum_is_the_same_tile_as_the_maximum() {
        let pos = ChunkPos::new(1, 0, -2);
        assert_eq!(
            TilePos::new(MAX_LOD_LEVEL + 1, pos),
            TilePos::new(MAX_LOD_LEVEL, pos)
        );
        assert_eq!(TilePos::new(u8::MAX, pos).level(), MAX_LOD_LEVEL);
        assert_eq!(TilePos::chunk(pos).level(), 0);
        assert_eq!(TilePos::chunk(pos).pos(), pos);
    }

    #[test]
    fn tile_layers_in_skips_the_layers_under_the_sea() {
        // Level 1 (layers of 64 blocks): the sea level is row 32, the first row of layer 1.
        for level in 1..=MAX_LOD_LEVEL {
            assert_eq!(tile_layers_in(level), 1..=2);
        }
    }

    #[test]
    fn tile_layer_bounds_count_the_kept_layers() {
        assert_eq!(tile_layer_bound(0), 1);
        assert_eq!(tile_layer_bound(1), 2);
        assert_eq!(tile_layer_bound(2), 2);
        assert_eq!(tile_layer_bound(3), 2);
        assert_eq!(tile_layer_bound(MAX_LOD_LEVEL), 2);
    }

    #[test]
    fn the_skipped_layers_are_solid_everywhere() {
        // Every layer of `tile_layers` under `tile_layers_in` is all solid, for tiles of every
        // level over several seeds and places: no face, so no job and no mesh is needed.
        for level in 1..=MAX_LOD_LEVEL {
            let kept = tile_layers_in(level);
            for seed in [1, 2, 273] {
                for (x, z) in [(0, 0), (-1, 2), (3, -3), (7, 5), (-9, -9)] {
                    for layer in tile_layers(level).filter(|l| l < kept.start()) {
                        let cells = lod(seed, level, x, layer, z);
                        assert!(
                            LocalPos::all().all(|p| !cells.get(p).is_air()),
                            "seed {seed} level {level} ({x}, {z}) layer {layer}"
                        );
                    }
                }
            }
        }
    }
}
