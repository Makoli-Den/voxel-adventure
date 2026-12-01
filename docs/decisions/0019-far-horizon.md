# 0019. Far horizon at scale: more levels, flat steps, light fog

Status: proposed (roadmap phase 4, steps 4c to 4f). Builds on decisions 0015 (LOD tiles, fog, S8) and 0018 (packed quads, mesh pool).

## Context
- **The GPU is no longer the limit.** After phase 3 the route's chunk pass is 0.065-0.083 ms and a frame 0.20-0.21 ms at horizons 2048 and 4096 (`docs/benchmarks.md`, "Draw model"). Mesh payload at 4096 is 7.5 MiB of the 64 MiB pool (`MESH_POOL_BYTES`); `MAX_MESHES` is 8,192.
- **What bounds the horizon today** (code, not ADR text):
  - `MAX_HORIZON_BLOCKS` = 4096 (`streaming/lod.rs`), set when 0015's budgets were per-allocation.
  - `MAX_LOD_LEVEL` = 4: the outermost ring (level 4) ends at `2 * 4.375 * 512` = 4480 blocks at radius 8.
  - `MAX_LEAVES` = 3000, a proxy for the 4,096-allocation limit that 0018 removed. Since tiles of levels 1 and 2 count two layers (`tile_layer_bound`), the maximum settings (radius 16) are cut to a horizon of **1280**, not 3328.
  - The split ratio grows with the view radius (`view_radius / 2` tiles), so every ring holds `~9.4 * ratio^2` tiles: 231 at radius 8, about 700 at 16.
  - Depth: reversed Z on `D32_SFLOAT` has no practical cap; `D24_MAX_HORIZON` = 1024 on 24-bit devices.
  - World bounds: Y -512..512 only. Sideways the world is endless, so the bounds do not limit the horizon.
- **What the owner sees:**
  - The fog is heavy: a smoothstep from `0.6 * end`, so at 2048 the terrain is half fogged by about 1,630 blocks.
  - "Stairs" when flying up. Level `k` rounds heights to `2^k` blocks (16 at level 4), which gives terraces. Neighbouring levels point-sample different columns, so every level border is a ledge, and from above these show as concentric lines.
  - Holes while levels change (0015 S8 is not built).
- **Costs per tile** (measured): a tile job (generate and mesh) takes 0.21-0.24 ms on one of 15 workers. Generation is 33-45 us. A level-2 tile meshes in 122 us with 567 quads, a level-1 tile has 787 quads, and an upload takes 0.02 ms.
- **What far terrain looks like on screen:** the terrain is 16..160 blocks high (`MAX_SURFACE`). A 160-block mountain at 16 km covers 0.01 rad, about 6 px at 720p; at 32 km about 3 px. Beyond about 16 km a level adds only a few pixel rows.

## Decision

### (a) Reach: more levels of the same blocky tiles
- `MAX_LOD_LEVEL` goes from 4 to **7**: cells of 128 blocks, root tiles 4,096 blocks wide. With a fixed split ratio of 4.375 tiles, ring `k` spans `140 * 2^k .. 280 * 2^k` blocks, so level 5 reaches 8,960 blocks, level 6 17,920 and level 7 35,840.
- **The split ratio stops growing with the radius past level 1.**
  - Level 1 keeps the radius rule (`R1 = radius / 2 + 0.375`), so the level-0 disc is unchanged.
  - Each level `k >= 2` uses `Rk = max(LOD_SPLIT_TILES, R(k-1) / 2 + 1)`, with `LOD_SPLIT_TILES` = 4.375 (today's value at radius 8, so the default selection does not change).
  - The `+ 1` keeps one parent tile of margin, so the balance rule (neighbouring leaves differ by at most one level) still holds; the existing balance tests decide.
  - A ring then holds about 231 tiles at every radius instead of growing with its square.
- **Cost of one more level at radius 8** (estimates from the measured per-tile figures):
  - about 231 tiles;
  - about 1.3 meshes per tile (the upper layer is often empty and never uploaded);
  - about 800 quads per tile (the level-1 figure; finer vertical cells, see (b), make far tiles look like level 1), so about 185 k quads and 1.4 MiB per ring;
  - about 55 ms of worker CPU per ring, 3.7 ms of wall time on 15 workers;
  - about +0.02 ms of chunk pass: a third of the ring is in view, and the GPU costs about 0.19 ns per triangle at 4096.

| Horizon | Levels | Leaves (radius 8) | Meshes (at most 2 per tile) | Quads (estimate) | Fill, worker CPU |
|---|---|---|---|---|---|
| 4096 | 0..4 | 1,165 (measured) | 1,396 (measured) | 0.9 M | 0.3 s |
| 8192 | 0..5 | ~1,410 | ≤ 2,800 | 1.1 M | 0.35 s |
| 16384 | 0..6 | ~1,640 | ≤ 3,300 | 1.3 M | 0.4 s |
| 32768 | 0..7 | ~1,870 | ≤ 3,750 | 1.5 M | 0.45 s |

- **Recommended: more levels, not coarser heightfield tiles.**
  - More levels keep one generator, one mesher, one shader and the packed-quad format; a tile still costs one job.
  - A wider tile (64 cells) breaks the 5-bit fields of `ChunkQuad`.
  - A heightfield mesh is a second pipeline with a different, smooth look (0015 rejected it, and nothing has changed).

### (b) Smooth transitions: no stairs
1. **Heights from cell corners.** A tile samples the landscape at the 33 x 33 cell corners (1,089 samples instead of 1,024 centre samples, +6 percent). A cell's height is the mean of its 4 corners, rounded to the vertical cell.
   - Corners of level `k+1` are a subset of the corners of level `k` (power-of-two grids), so both levels are built from the same samples. A level border no longer jumps by a whole independent sample.
   - The mean is a 2 x 2 box filter: it smooths without lifting the terrain, which a maximum would do (mountains would grow with distance).
2. **A vertical cell cap.** A cell is `2^k` blocks wide but at most `MAX_VERTICAL_CELL` = **2** blocks tall: `cell_extent(level) -> [i32; 3]` in `vox-world`.
   - Terraces are then at most 2 blocks at every level. A 2-block step at the start of ring `k >= 2` covers at most `2 / 560` rad, 2 px at 720p, and shrinks with every level.
   - A tile layer is `32 * 2` = 64 blocks tall, so `tile_layers_in` is layers 1..=2 at every level `>= 1` (sea level 64 to 191, above `MAX_SURFACE`).
   - If 4c3 measures more than 1,200 quads per far tile, the cap becomes 4 (decided by the numbers, recorded in the step).
3. **Skirts stay as they are.** A tile is meshed alone with walls down to its layer bottom; they close every crack at any level difference.
4. **The ring widths stay at the measured screen error.** A cell is about 4 px at 720p at the start of every ring. A larger `LOD_SPLIT_TILES` is a later, measured option (1.9 times the tiles for 3 px).
5. **Contract change:** the per-draw entry in `Draws` becomes two `vec4`s, `origin` (xyz, w 0) and `cell` (xyz the cell size per axis in blocks, w 0). That is 32 bytes per draw, 786 KB per frame slot at `MAX_DRAWS`. *(Changed by 0020: 1 MiB, `MAX_DRAWS` = 32,768.)* The shader computes `local = position * cell.xyz`, so a texture still repeats once per block. A per-axis scale cannot fit in `origin.w`, and deriving the vertical size in the shader would put a world rule into every shader pack.
6. **Geomorphing: rejected.**
   - A greedy quad spans many cells, so its corners have no single parent height.
   - Word 1 has 16 free bits: 4 bits per corner could move only the corners. The inside of a merged top would tilt, and the walls between tops would tear at T-junctions.
   - Working geomorphing needs per-cell quads (several times the quads, no greedy merge) or a heightfield mesh, and both levels kept during the blend.
7. **Dithered cross-fade: rejected for now.** Both levels are drawn in the band, and each draw needs a fade value. Trigger: 4c3's window check still shows ring lines.

### (c) Fog: a light haze plus a narrow edge fade
`amount = 1 - (1 - haze) * (1 - edge)`, both sky-coloured (`SKY_COLOR`, the clear colour, so a fully fogged pixel equals the sky):
- **Haze, by distance only:** `haze = 1 - exp2(-(d / HAZE_HALF_DISTANCE)^2)`, with `HAZE_HALF_DISTANCE` = 8192 blocks (tuned by eye in 4d).
  - It gives 8 percent at 2,048, 27 at 4,096, 50 at 8,192 and 94 at 16,384.
  - It is the same at every horizon, so moving the slider does not change the look of near terrain.
- **Edge fade:** `edge = smoothstep((1 - EDGE_FADE_FRACTION) * end, end, d)`, with `EDGE_FADE_FRACTION` = 0.15, replacing `FOG_START_FRACTION` 0.6. The end is unchanged (`horizon - 22.6`, so it stays complete before any missing terrain), and so is the far plane (end + 1).
  - The edge is hidden by a fade over the last 15 percent, not by a cut.
- **Push constants unchanged (96 bytes):** fog `w`, today always 0, carries `1 / HAZE_HALF_DISTANCE^2` (0 = no haze). `Fog` gains `haze_half_distance`.
- Cost: one `exp2` per fragment. S1 measured the smoothstep fog at no measurable cost.

### (d) No holes while levels change (0015 S8, made atomic)
- An old mesh leaves the renderer only in the frame its replacement group is uploaded. A group is the four children of a split, the parent of a merge, or the columns or tiles that cover a removed column's or tile's rectangle.
- Finished meshes of a group wait in the tracker's ready state (CPU memory) until the whole group is ready. Then the group is uploaded and the old meshes are removed in the same frame. So there are no holes and no overlap: two levels drawn over the same ground would z-fight at different heights.
- A group counts against the upload budget as one unit, like a column with many meshes today.
- If the selection changes again before a group is ready, the group is rebuilt from the tile rectangles (`lod::diff`). An old mesh outside the new keep range (beyond the horizon) leaves at once.
- Columns that a tile now covers stay until that tile is uploaded. This also gives columns the hysteresis S7 lacked.
- The meshes peak while both generations are kept (bounded by one crossing, at most 141 leaves at level 4: "S6 as built").

### (e) Caps and the order of measurement

| Constant | Today | New | Why |
|---|---|---|---|
| `MAX_LOD_LEVEL` (vox-world) | 4 | 7 | reach 32 km for the measurement; levels above the need are not selected |
| `MAX_HORIZON_BLOCKS` | 4096 | 32768 while measuring, then the measured peak | the slider top |
| `MAX_LEAVES` | 3000 | 6000 | below `MAX_MESHES` 8,192, keeping room for a crossing's retired ranges; counts meshes, a column as its measured average |
| `MAX_UPLOADS_PER_FRAME` | 4 | 16 | 0.02 ms per upload, so 0.3 ms per frame; a fill of about 3,750 meshes takes about 235 frames |
| `MESH_POOL_BYTES` | 64 MiB | unchanged | doubled to 128 MiB (the guaranteed `maxStorageBufferRange`) only if the measured payload goes above 32 MiB (the buddy worst case is 2 times) |
| `D24_MAX_HORIZON` | 1024 | unchanged | raising `NEAR` from 0.1 would clip walls at the player's 0.3-block half width |
| Depth on `D32_SFLOAT` | reversed | unchanged | the step at 32 km is far below a block (the 0015 formula) |
| World bounds Y ±512 | | unchanged | vertical only; they do not limit the horizon |
| Horizon slider | steps of 256 | steps of 256 up to 4096, 1024 above | 32768 / 256 would be 128 steps |

**Measurement order:**
- 4096 (the baseline) → 8192 → 16384 → 32768, at radius 8 and 16.
- Each with `--route`, 3 alternating runs, after 4e is merged (holes would spoil the worst frames).
- **The peak** is the largest horizon where all 3 runs pass. Above about 16 km the deciding factor is the look (pixel rows), not the cost; the window check says whether a level adds visible terrain.
- To pass, all 3 runs must have:
  - a worst flying frame of at most 11.1 ms;
  - 0 frames with uncovered area;
  - a fill of at most 3 s;
  - pool use of at most 50 percent;
  - meshes at most `MAX_LEAVES`.

Corrected: step 4c1's premise was wrong. Corner sampling does not lower the ledges (1.2945 on `main`, 1.3805 corner-sampled): they come from rounding heights to cells of `2^k` blocks. With cells at most 2 tall (4c3) the mean is 0.7565, 58 percent of today's, not 50 (a cap of 1 gives 0.6635, a cap of 4 gives 0.8628); the rest is the real difference between the box-filtered levels.

## Steps
One PR per step, each with the roadmap rules. The 3 alternating `--route` runs are at 2048 and 4096 unless stated. Every changed constant updates `docs/crates/*`.

| Step | Content | Owner, files | Done when |
|---|---|---|---|
| 4d | Haze plus edge fade, `Fog::haze_half_distance`, fog `w` meaning | render-dev: `chunk.frag`, `vox-render` fog and `interface/chunk.rs` docs, `vox-game/src/view_distance.rs`; `vox-render.md`, `vox-game.md` | unit tests: haze ≤ 10 percent at 2,048, edge 0 below `0.85 * end`, amount 1 at the end; chunk pass within +5 percent; one window check (start view and from 300 up at 2048 and 4096): no visible edge, near terrain clearer than `main` |
| 4c1 | Corner-sampled heights (mean of 4); `cell_extent(level)` added, still `2^k` on every axis | world-dev: `vox-world/src/lod.rs`, `vox-world.md` | test: ledge height across level borders over 5 seeds at most half of today's mean; `generate_lod_level_{1,2,4}` within +10 percent; triangles per level on the route within ±10 percent |
| 4c2 | `Draws` entry = `origin` + `cell` (per axis), from `cell_extent` | render-dev: `vox-render` draw list and `tile_box`, `interface/chunk.rs`, `chunk.vert`, shader check; `vox-render.md` | start view pixel-identical; chunk pass within +10 percent; shader test pins one repeat per block with an anisotropic cell |
| 4c3 | `MAX_VERTICAL_CELL` = 2, tile layers per level, the pinned counts | world-dev: `vox-world/src/lod.rs`, pinned counts in `streaming/lod.rs` tests; `vox-world.md` | test: no cell taller than 2 blocks; quads per far tile printed (≤ 1,200, otherwise cap 4); route at 4096: payload ≤ 24 MiB, chunk pass ≤ 0.15 ms, worst flying frame ≤ 11.1 ms; window check from 300 up shows no terraces or ring lines |
| 4e | S8, atomic group swap | world-dev: `streaming/tracker.rs`, `scheduler.rs`, `plan.rs`, `mod.rs`; an "uncovered" count in the `Route` line and the summary | pure test on a walk across borders of every level: zero uncovered area and zero overlap at every frame (mutation-checked); route: 0 uncovered frames in all runs, worst flying frame ≤ 11.1 ms |
| 4f | Split ratio past level 1, `MAX_LOD_LEVEL` 7, `MAX_LEAVES` 6000, uploads 16, the slider, then `MAX_HORIZON_BLOCKS` = the measured peak | world-dev: `vox-world` lod, `streaming/lod.rs`, `streaming/mod.rs`, `settings.rs`, `cli.rs`; `vox-game.md`, `benchmarks.md` | balance and cover tests for levels 0..7 at radii 1 to 16; the measurement order of (e) recorded; slider top = the peak |

**Order:**
- 4d runs in parallel with 4c1 (different crates).
- 4c2 follows 4d: both edit `interface/chunk.rs`.
- 4c3 needs 4c1 and 4c2.
- 4e can start after 4c1. It is world-dev's, after 4c1, but it shares no files with 4c2.
- 4f is last.
- Only 4e and 4f may touch `main.rs`, and one after the other.

## Rejected
- **Heightfield tiles or raymarching for the far terrain:** a second look and pipeline (as in 0015); taken only if 4c3's window check still shows stairs with 2-block cells.
- **Tiles of 64 cells:** need 6-bit position fields in `ChunkQuad` and double the job cost per tile.
- **Height as the cell maximum:** far mountains grow, and the silhouette changes at every level border.
- **Geomorphing and cross-fade:** see (b).
- **Fog tied to the horizon fraction (today):** the near look changes with the slider, and a long fade wastes most of the drawn distance.
- **Selecting by 3D distance:** lowers detail under a high camera, which the owner flies to look at.
- **A larger `NEAR` to lift the 24-bit cap:** clips walls.

## Risks
- Far levels point-sample biome and rock-line noise of 64-block cells with 128-block cells: speckled colours. They are fixed to the grid, so nothing shimmers, but they pop when a level changes.
- The quads per far tile are an estimate (800). The 2-block cap may cost more on mountains; 4c3 measures it.
- Atomic groups delay new detail until the whole group is ready. On a CPU with few cores this is slower coming in, not holes (S9).
- Above about 16 km a level costs memory and fill for a few pixel rows; the peak may be set by the look.
- Not verified: no validation-layer run on this machine; old GPUs (S9); `exp2` cost on fill-rate-bound GPUs.
