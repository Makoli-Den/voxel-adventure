# vox-world

## What it is for

The world core: blocks, chunks, the world that holds them, the terrain generator, level-of-detail
tiles, the chunk mesher, ray casting and the block registry. Everything here is plain data and
pure functions; the crate has no dependencies.

It deliberately knows nothing about Vulkan or any graphics API, files, mods, networking or the
names of the game's blocks. The mesher outputs plain vertex data; the generator takes block ids
from the caller (`TerrainBlocks`). Other crates depend on it, never the other way round.

## Concepts and data

| Type | Holds | Invariants |
|---|---|---|
| `BlockId(pub u16)` | A block number. `BlockId::AIR` is 0. | `#[repr(transparent)]`; a fresh chunk is all air. |
| `Chunk` | `CHUNK_SIZE`^3 = `CHUNK_VOLUME` (32,768) blocks in one flat `Box<[BlockId]>`. | Index = `x + 32 * z + 1024 * y`. 64 KiB per chunk. |
| `LocalPos` | A block position inside a chunk, three `u8`. | Every coordinate is below `CHUNK_SIZE` (32), so access never goes out of bounds. |
| `ChunkPos { x, y, z: i32 }` | A chunk position, in chunks. Chunk `y` is the "layer". | Block = `chunk * 32 + local`. |
| `World` | Loaded chunks in a `HashMap<ChunkPos, Chunk>`. | Storage only: the caller generates, meshes and unloads. |
| `Neighbours<'a>` | Six `Option<&Chunk>`, one per `Face`. | Indexed by `Face::index`; a missing chunk counts as air for the mesher. |
| `ChangedChunks` | Up to `MAX_CHANGED_CHUNKS` (4) chunk positions, no allocation. | The block's own chunk first, then neighbours in `Face::ALL` order. |
| `Face` | One of six directions. | `Face::ALL` = `[PosX, NegX, PosY, NegY, PosZ, NegZ]`, `index()` 0..=5 in that order. Opposite faces are neighbours. |
| `ChunkVertex` | `position: [u8; 3]`, `face: u8`, `texture: TextureLayer`. | `#[repr(C)]`, 6 bytes. Positions are 0..=32 (blocks, or cells for a tile). |
| `ChunkMesh` | `vertices`, `indices: Vec<u32>`, `face_quads: [u32; 6]`, `water: Vec<ChunkQuad>`. | Opaque quads are grouped by direction in `Face::ALL` order; `face_quads` sums to `quad_count()`. `water` holds the faces of translucent blocks, already packed, also in `Face::ALL` order, and is not counted by `quad_count()`. `is_empty()` is true when both streams are empty. |
| `ChunkQuad(pub [u32; 2])` | One merged quad in 8 bytes: cell x, y, z (5 bits each), width - 1 and height - 1 (5 bits each), face (3 bits), texture layer (16 bits). | Layout of decision 0018: word 0 bits 0..15 cell, 15..20 width - 1, 20..25 height - 1, 25..28 face; word 1 bits 0..16 layer, 16..22 water depth (`WATER_DEPTH_BITS` = 6, `MAX_WATER_DEPTH` = 63; zero on opaque quads); the rest zero. Width and height run along the face's U and V axes: +-X use (Z, Y), +-Y use (X, Z), +-Z use (X, Y). A positive face lies on the upper side of its cell. |
| `TerrainBlocks` | The ten ids the generator writes: grass, dirt, stone, sand, gravel, snow, water, log, leaves, bedrock. | Resolved by name by the caller. |
| `Biome` | `Ocean`, `River`, `Lake`, `Beach`, `Shingle`, `Plains`, `Forest`, `Desert`, `Mountains`, `SnowPeaks`. | `has_trees()` only for `Plains` and `Forest`. |
| `TilePos` | A level (0..=`MAX_LOD_LEVEL`) and a `ChunkPos` in that level's grid. | Private fields; `new` clamps the level, so equal tiles are equal map keys. |
| `BlockRegistry` | Names, ids and face textures of all blocks. | Always holds `core:air` (`AIR_NAME`) at id 0; ids follow registration order. |
| `FaceTextures` | `[TextureLayer; 6]` per block id, in `Face::ALL` order, and a translucent flag per block id. | Unknown id reads as `TextureLayer::MISSING` (0) and is not translucent. |
| `RayHit` | `block`, `id`, `face`, `distance`. | `id` is never air. |

Units: world positions are `[i32; 3]` in blocks; `ChunkPos` is in chunks; `LocalPos` is 0..32
inside a chunk; a tile of level `k` is 32 cells of `cell_extent(k)` blocks per axis: `2^k` wide, at most
`MAX_VERTICAL_CELL` = 2 tall.

## Public API

```rust
impl ChunkPos {
    pub const fn containing(block: [i32; 3]) -> (ChunkPos, LocalPos); // floors: block -1 is chunk -1, local 31
    pub const fn origin(self) -> [i32; 3];                            // lowest block; saturates
    pub fn neighbour(self, face: Face) -> ChunkPos;                   // saturates
}
impl LocalPos {
    pub const fn new(x: usize, y: usize, z: usize) -> Option<LocalPos>; // None outside 0..32
    pub fn offset(self, offset: [i8; 3]) -> Option<LocalPos>;            // None if it leaves the chunk
    pub fn all() -> impl Iterator<Item = LocalPos>;                      // storage order
}
impl Chunk { pub fn new() -> Chunk; pub fn get(&self, pos: LocalPos) -> BlockId; pub fn set(&mut self, pos: LocalPos, block: BlockId); }
impl World {
    pub fn insert(&mut self, pos: ChunkPos, chunk: Chunk) -> Option<Chunk>; // returns the replaced chunk
    pub fn remove(&mut self, pos: ChunkPos) -> Option<Chunk>;
    pub fn get(&self, pos: ChunkPos) -> Option<&Chunk>;
    pub fn block_at(&self, pos: [i32; 3]) -> Option<BlockId>;               // None: chunk not loaded
    pub fn set_block(&mut self, pos: [i32; 3], block: BlockId) -> Option<ChangedChunks>;
    pub fn neighbours(&self, pos: ChunkPos) -> Neighbours<'_>;
}
pub fn chunks_touching(pos: [i32; 3]) -> ChangedChunks;
pub const fn contains_block_y(y: i32) -> bool;         // WORLD_FLOOR_Y <= y < WORLD_CEILING_Y
pub const fn contains_chunk_layer(layer: i32) -> bool; // LOWEST_CHUNK_LAYER..=HIGHEST_CHUNK_LAYER
```
`set_block` returns `None` (nothing written) outside `WORLD_FLOOR_Y..WORLD_CEILING_Y` or when the
chunk is not loaded. Otherwise it returns the **loaded** chunks whose mesh is stale; writing the
value already there returns an empty set. It does not protect the bedrock row: that rule lives in
the game. `chunks_touching` lists the same chunks whether loaded or not, so a caller can create
them before an edit.

```rust
pub fn generate_chunk(seed: u32, pos: ChunkPos, blocks: &TerrainBlocks) -> Chunk;
pub fn generate_column(seed: u32, cx: i32, cz: i32, layers: RangeInclusive<i32>, blocks: &TerrainBlocks) -> Vec<Chunk>;
pub fn column_span(seed: u32, cx: i32, cz: i32) -> RangeInclusive<i32>;
pub fn generate_terrain(seed: u32, blocks: &TerrainBlocks) -> Chunk;
pub fn spawn_point(seed: u32) -> [i32; 3];
pub fn biome_at(seed: u32, x: i32, z: i32) -> Biome;
```
- `generate_chunk`: same seed and position give the same chunk, trees included. Outside the world
  layers it returns a stand-in (all air above, all `bedrock` below) so it stays total; never store it.
- `generate_column`: the same chunks as `generate_chunk` per layer, lowest first, but the
  landscape and trees are computed once for the whole column.
- `column_span`: chunk layers of the column that can hold a visible face. Below it everything is
  non-air, above it air. Under water the span reaches the bed, but at most one chunk
  (`WATER_SPAN_DEPTH`, 32 blocks) under the surface, since deeper beds are hidden by the water
  (decision 0020); so a sea column has the layer under the surface. Valid only while terrain is a heightmap (no caves).
- `generate_terrain`: the chunk that holds `spawn_point(seed)`; for tests, examples and benchmarks.
- `spawn_point`: the block just above the nearest grassy column (no trunk), at least
  `SPAWN_MIN_ABOVE_SEA` (6) over the sea, searched on square rings; falls back to the origin column.

```rust
pub fn generate_lod_chunk(seed: u32, tile: TilePos, blocks: &TerrainBlocks) -> Chunk;
pub fn tile_layers(level: u8) -> RangeInclusive<i32>;    // layers that can hold terrain
pub fn tile_layers_in(level: u8) -> RangeInclusive<i32>; // minus the uniform layers under the sea
pub fn tile_layer_bound(level: u8) -> usize;             // mesh count per tile; 1 for level 0
pub const fn cell_size(level: u8) -> i32;                // 2^level (X and Z), level clamped to MAX_LOD_LEVEL
pub const fn cell_extent(level: u8) -> [i32; 3];         // cell size per axis [x, y, z]: [2^level, min(2^level, MAX_VERTICAL_CELL), 2^level]
pub const MAX_VERTICAL_CELL: i32;                        // 2 blocks; TilePos::height() = 32 * cell_extent[1]
pub fn solid_chunk(block: BlockId) -> Chunk;
pub fn build_tile_mesh_into(tile: &Chunk, below: &Chunk, textures: &FaceTextures, mesh: &mut ChunkMesh);
pub fn skirt_quads(mesh: &ChunkMesh) -> usize;
impl TilePos { pub const fn new(level: u8, pos: ChunkPos) -> TilePos; pub const fn chunk(pos: ChunkPos) -> TilePos;
               pub const fn extent(self) -> i32; pub const fn origin(self) -> [i32; 3]; }
pub fn build_mesh(chunk: &Chunk, textures: &FaceTextures) -> ChunkMesh;
pub fn build_mesh_into(chunk: &Chunk, textures: &FaceTextures, mesh: &mut ChunkMesh);
pub fn build_mesh_with_neighbours_into(chunk: &Chunk, neighbours: &Neighbours<'_>, textures: &FaceTextures, mesh: &mut ChunkMesh);
impl ChunkMesh { pub fn quad_count(&self) -> usize; pub fn is_empty(&self) -> bool; pub fn face_index_range(&self, face: Face) -> Range<u32>;
                 pub fn pack_quads(&self) -> Vec<ChunkQuad>; pub fn pack_quads_into(&self, out: &mut Vec<ChunkQuad>); }
impl ChunkQuad { pub const fn new(cell: [u8; 3], width: u8, height: u8, face: Face, texture: TextureLayer) -> ChunkQuad;
                 pub const fn with_water_depth(self, depth: u8) -> ChunkQuad; pub const fn water_depth(self) -> u8;
                 pub const fn cell/width/height/face_index/texture(self); pub fn face(self) -> Face;
                 pub fn corners(self) -> [[u8; 3]; 4]; } // corners: reference unpack, the old vertex positions
pub fn raycast(world: &World, origin: [f32; 3], direction: [f32; 3], max_distance: f32) -> Option<RayHit>;
pub fn raycast_with(block_at: impl Fn([i32; 3]) -> Option<BlockId>, origin: [f32; 3], direction: [f32; 3], max_distance: f32) -> Option<RayHit>;
impl RayHit { pub fn adjacent(&self) -> [i32; 3]; } // the cell where a placed block goes
impl BlockRegistry {
    pub fn register(&mut self, name: &str, textures: [TextureLayer; Face::COUNT]) -> Result<BlockId, RegistryError>;
    pub fn register_with(&mut self, name: &str, textures: [TextureLayer; Face::COUNT], translucent: bool) -> Result<BlockId, RegistryError>;
    pub fn id(&self, name: &str) -> Option<BlockId>;
    pub fn name(&self, id: BlockId) -> Option<&str>;
    pub fn face_textures(&self) -> &FaceTextures;
}
impl FaceTextures { pub fn from_layers(layers: Vec<[TextureLayer; Face::COUNT]>) -> Self; pub fn get(&self, block: BlockId, face: Face) -> TextureLayer;
                    pub fn with_translucent(self, blocks: &[BlockId]) -> Self; pub fn is_translucent(&self, block: BlockId) -> bool; }
```
- Tiles: a tile chunk holds **cells**, not blocks; the renderer scales its mesh by `cell_extent`.
  Tiles have no trees at any level.
- Packed quads: `pack_quads` derives the `ChunkQuad`s from the vertices, in the quad order of
  `vertices` (so grouped by face, `face_quads` applies). Tests check, for chunk meshes and tile
  meshes at every level, that `corners()` equals the four vertices and that face and layer match.
  The mesher still writes vertices and indices; the game packs them at upload
  (`pack_quads_into`) and the renderer takes only the packed form (decision 0018).
- Water stream: `water` is written directly as packed quads. Each carries the water depth under
  its top: the water cells counted down through the chunk and the chunk below, at most 63; a
  column still water where nothing is known below (no chunk below) gets 63, "deep". Greedy
  merging joins only quads with the same block and depth. `build_tile_mesh_into` keeps the
  water top (+Y) only, because tiles are meshed alone and two tiles would both draw the side
  faces at their shared edge; a column that is water down to the tile's lowest row sits on the
  solid stand-in and gets 63, "deep". Lake beds inside the tile keep their counted depth.
- Mesher: the `_into` forms clear and refill `mesh`, keeping its capacity. A missing neighbour
  counts as air, so a chunk meshed before its neighbour arrives must be meshed again.
  `face_index_range` is valid only for meshes of this mesher (or hand-built ones with consistent
  `face_quads`).
- Raycast: solid means "not air", water included. `None` for a zero or non-finite direction, a
  negative or non-finite distance, an origin beyond 2^24 blocks (`MAX_ORIGIN_COORDINATE`), or when
  the lookup returns `None` (an unloaded chunk stops the ray). An origin inside a solid block hits
  it at distance 0. `raycast_with` lets the caller say what a missing chunk holds.
- Registry: `register` errors are `EmptyName`, `DuplicateName` (also for `core:air`) and
  `TooManyBlocks`; a failed call changes nothing. `textures` is in `Face::ALL` order.
  `from_layers` checks nothing.

## How it works

**World bounds** (`bounds.rs`). `WORLD_FLOOR_Y` = -512 (one bedrock row), `WORLD_CEILING_Y` = 512
(first block that can never be set). Both lie on chunk borders (const asserts), so
`LOWEST_CHUNK_LAYER` = -16 and `HIGHEST_CHUNK_LAYER` = 15. Sideways the world is endless; far out
coordinates saturate.

**Noise** (`noise.rs`). Value noise on a power-of-two lattice, blended with smoothstep, summed in
`Fractal` fields of up to `MAX_OCTAVES` (4). The hash is Chris Wellons' `lowbias32` (`mix`). Only
integer hashing and `f32` `+ - * /` are used, no libm, so a seed gives the same world on every
platform.

**Landscape** (`landscape.rs`). `Landscape::column(x, z)` returns the ground height, the water
level and the biome of one world column; every generator, tile and span scan uses it.
- Height: a continent field (cells 1024/256/32) against `COAST` (0.36): land rises up to
  `LAND_RISE` (14) over `SEA_LEVEL` (64). Below the coast the sea floor falls over
  `OCEAN_SHELF_RANGE` (0.1) of the field, smoothly (gentle shelf, steep drop, flat floor), to
  `OCEAN_DEPTH` (48, down to `MIN_SURFACE`). Hills add `LAND_HILL_AMPLITUDE` (12) on land and
  `OCEAN_HILL_AMPLITUDE` (6) at sea. Mountains (mask between `MOUNTAIN_START` 0.52 and
  `MOUNTAIN_FULL` 0.68) add `MOUNTAIN_BASE_RISE` (18) plus ridges up to `MOUNTAIN_PEAK_RISE` (66).
  Rivers cut to `RIVER_DEPTH` (7) under the sea in the middle of the valley, where a field is within
  `RIVER_WIDTH` (0.05) of its middle. The ground is clamped to `MIN_SURFACE` (16) ..=
  `MAX_SURFACE` (160). Water is about 27 percent of the columns (measured, a test bounds it).
- Lakes: one candidate per `LAKE_CELL` (256) square, chance `LAKE_CHANCE_PER_256` (70), radius
  `LAKE_MIN_RADIUS` (14) plus up to `LAKE_EXTRA_RADIUS` (18), warped by noise, with a `LAKE_RIM`
  (5) rim and a bowl `LAKE_DEPTH` (10) deeper in the middle than the shore. The level is one under
  the lowest of five ground samples and must lie in `SEA_LEVEL + LAKE_MIN_GROUND_ABOVE_SEA` (68) ..=
  `LAKE_MAX_GROUND` (82: the lowest rock line of flat land, 84, minus a margin of 2). A lake stays inside its cell, so a column needs one lake lookup.
- Biomes: under water `Ocean`/`River`/`Lake`. Dry ground above the rock line is `Mountains`, and
  `SnowPeaks` above the snow line. The rock line is `ROCK_LINE_BASE` (96) moved by a noise
  (`ROCK_LINE_SPREAD` 24 wide, cells of 64) and lowered up to `ROCK_SLOPE_DROP` (14) by the
  mountain strength, so steep range flanks are bare sooner. The snow line is `SNOW_LINE_BASE`
  (128) moved by a noise (`SNOW_LINE_SPREAD` 28) and raised up to `SNOW_RIDGE_RISE` (10) on sharp
  ridges. Grass never grows above `GRASS_MAX_GROUND` (107). Coastal land up to `BEACH_HEIGHT` (2)
  over the sea is a bank, by a noise of 64-block cells: sand `Beach` (below `BANK_SAND_BELOW`
  0.4, about a third of the banks), gravel `Shingle` (below `BANK_GRAVEL_BELOW` 0.55, about a
  quarter), else grass by the climate. The climate: `Desert` when temperature >=
  `DESERT_TEMPERATURE` (0.55) and humidity < `DESERT_HUMIDITY` (0.47), `Forest` when humidity >=
  `FOREST_HUMIDITY` (0.535), else `Plains`. Near and far columns come from the same function.

**Terrain** (`terrain.rs`). Per block at height `y` of a column with ground `h` and water level
`w`: above `max(h, w)` air, up to `w` water, `y == h` the biome surface block, `FILLER_DEPTH` (3)
filler blocks, then stone; bedrock at `WORLD_FLOOR_Y`. Surfaces: grass over dirt (plains, forest),
sand (beach, desert, floors under up to `SAND_DEPTH` (3) of water), gravel (shingle banks, floors
under deeper water), stone on mountains, snow over stone on snow peaks. Shortcuts skip all noise: a chunk entirely above
`MAX_SURFACE + TREE_MAX_HEIGHT` (169) is air, one entirely at or below `MIN_SURFACE - FILLER_DEPTH - 1`
(12) is stone.

**Trees** (`trees.rs`). Not stored: a hash decides. The world is cut into `TREE_CELL` (4) squares
with at most one trunk each. Forests keep `FOREST_CHANCE_PER_256` (175) of 256 candidates, plains
`PLAINS_CHANCE_PER_256` (15). Trunks are `MIN_TRUNK` (4) to `MAX_TRUNK` (7) logs under a leaf blob
of `LEAF_RADIUS` (2). A chunk collects every tree within `TREE_MARGIN` (2) of its columns and
stamps all logs, then all leaves, into air only, so neighbouring chunks agree without talking.

**Column span.** Lowest top (ground or water) over the 34 x 34 ring (`SPAN_BORDER` = 1), highest
top over the 32 x 32 columns, raised by `TREE_MAX_HEIGHT` (9) wherever a tree may stand in the
36 x 36 area. Clamped to the world layers.

**Level of detail** (`lod.rs`). A tile of level `k` is a `Chunk` of 32^3 cells of `cell_extent(k)` blocks (`2^k` wide, at most 2
tall), fixed to the world grid: a tile is `32 * 2^k` blocks wide (`TilePos::extent`) and
`32 * min(2^k, 2)` tall (`TilePos::height`), and `origin` uses both. From level 1 up, a tile samples the landscape at its 33 x 33 cell
corners (one row kept for the next, so each corner is sampled once) and a cell column takes the
mean of its 4 corners' ground and water level, rounded to the nearest block, and the biome of
its lowest corner; the height then rounds to the nearest 2-block cell, so the terraces of a far
tile are 2 blocks at every level. Corners of level `k + 1` are corners of level `k`, so neighbouring levels
share samples. Level 0 is the block itself. Cells are solid up to the top cell (nearest rounding, ties up), water between ground and top, the
ground cell is the surface block, cells below follow the same layer rule. `MAX_LOD_LEVEL` = 7
(cells of 128 x 2 x 128, tiles of 4,096 x 64 x 4,096 blocks). A tile and the corner just past it
are scanned for lakes as one area, so the landscape keeps `LAKE_CELLS_PER_AXIS` lake cells per
axis, derived from the widest tile: `32 * cell_size(MAX_LOD_LEVEL) / LAKE_CELL + 1` = 17. Every
level from 1 up needs `tile_layers` 0..=2 (`tile_layers_in` 1..=2, two meshes per tile). Measured
quads of a crown layer (5 seeds, 9 tiles per level): mean 270 (level 1), 456, 613, 622, 409, 180,
56 (levels 2 to 7), at most 2,290. A tile is meshed alone over a solid stand-in, so its sides become walls (skirts)
that close cracks between levels.

**Mesher** (`mesh.rs`). For each face in `Face::ALL` order, for each of 32 slices, the visible
block ids go into a stack 32 x 32 mask, which is cut greedily into rectangles of the same block.
A face is visible when its block is not air and the block it looks at is air (a missing neighbour
counts as air). With translucent blocks (decision 0020): an opaque face is also visible towards
a translucent block, so the sea bed and the walls under water are meshed; a translucent face is
visible only towards air, so water-water and water-rock faces are hidden; a missing neighbour
hides translucent side and bottom faces but not the water top. Visible translucent faces are
cut into the `water` stream, with the depth in the mask cell, instead of the opaque stream. One texture lookup per quad. UVs are not stored; corners are integers.

**Registry** (`registry.rs`). `names: Vec<String>` plus a `HashMap` back, and the face-texture
table. Ids are handed out in order, so the same block list always gives the same ids.

**Raycast** (`raycast.rs`). Amanatides-Woo voxel traversal; ties between axes go to X, then Y,
then Z, so exact corners are deterministic.

## Performance

`// HOT PATH:` markers: `Landscape::column`, `ColumnFill::new` (terrain), `generate_lod_chunk`,
`build_mesh_with_neighbours_into` and `solid_slices` (mesh). What makes them fast:
- Flat block array with fixed strides; the mesher walks it directly, the mask is a stack array,
  output vectors keep capacity (`build_mesh_into`), so a worker stops allocating.
- `solid_slices` pre-pass: an all-air chunk returns at once, empty slices are skipped.
- Greedy merging cuts quads about 12x on terrain (the pinned test: `GREEDY_QUADS` 246 against
  `NAIVE_QUADS` 2908 for `generate_terrain(1)`).
- Generate less: noise-free shortcuts for air and stone chunks, one landscape per column of chunks
  (`generate_column`), climate fields only sampled on dry land, mountain and river fields only on land.

Measured: an empty chunk meshes in about 1.4 us, the terrain chunk in about 160 to 185 us
([benchmarks: Greedy meshing](../benchmarks.md#greedy-meshing-2026-11-24)); a level-2 tile meshes in
about 122 us ([benchmarks: LOD tile generation](../benchmarks.md#lod-tile-generation-step-s4-of-decision-0015)).
Generation costs about 3 times more since the biome landscape: about 157 us per surface chunk with
trees and 135 us per `column_span`. Those figures are only in
[decision 0017, "Measured"](../decisions/0017-biomes-water-trees.md#measured-release-criterion---quick-same-machine-noisy-by-10-to-20-percent);
the generation rows of `docs/benchmarks.md` predate the landscape.

## Decisions

- Cubic chunks of 32 in a `HashMap`, terrain sampled at world coordinates, a missing neighbour meshed as air - no seams, any chunk alone in any order, no hollow edge - [0006](../decisions/0006-world-of-chunks.md)
- 6-byte vertex, quads grouped by `Face::ALL` order - small meshes, per-direction culling - [0004](../decisions/0004-chunk-rendering.md), [0015](../decisions/0015-deep-world-and-far-horizon.md)
- Registry with numeric ids, texture layer in the vertex - content as data, no GPU table - [0013](../decisions/0013-resources-and-textures.md)
- World bounds -512..512, column spans, LOD tiles with skirts - a deep world and a far horizon at low cost - [0015](../decisions/0015-deep-world-and-far-horizon.md)
- Landscape as a pure column function, hashed trees, lakes inside their cell - one definition of the world, no stored state - [0017](../decisions/0017-biomes-water-trees.md)
- `World` only stores; `set_block` reports stale meshes - editing stays in the game - [0011](../decisions/0011-block-editing.md)

## Limits and known gaps

- Terrain is a heightmap: no caves or overhangs. `column_span` relies on it.
- Water is an ordinary non-air block: the mesher hides faces between water and anything solid,
  and `raycast` stops at it. The game passes its own lookup to `raycast_with` to see through water.
  No water flow.
- No per-block properties (transparent, liquid, unbreakable): the core only knows "air or not".
- Biomes, trees and the landscape are code, not data (architecture rule 3 not yet met here).
- Nothing is saved; trees regenerate with their chunk. Ids depend on registration order.
- Chunks are always 64 KiB, even when uniform (no palette or uniform storage).
- Tiles ignore trees; shallow rivers and lakes round away at coarse levels. Beyond about 67
  million chunks coordinates saturate and the terrain is not meaningful.

## How to test and bench

```powershell
cargo test -p vox-world                          # unit tests and doc tests
cargo bench -p vox-world --bench mesh            # all criterion cases
cargo bench -p vox-world --bench mesh -- terrain # generation cases only (filter by name)
cargo test -p vox-world lod -- --nocapture       # prints tile quad and skirt counts
```
The terrain tests pin exact fingerprints and quad counts; when the generator or the mesher change
on purpose, the failure prints the new values to pin.
