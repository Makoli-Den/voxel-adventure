# 0020. Transparent water

Status: proposed (roadmap phase 5). Builds on decisions 0017 (water, deep basins), 0018 (packed quads, mesh pool, indirect draws) and 0019 (levels up to 7, cells at most 2 blocks tall, haze).

## Context
- Water is a plain non-air block. The mesher shows a face only when it looks at air (`mesh.rs`), so sea beds and lake walls are never meshed and the water top is an opaque, textured lid (`base:textures/block/water.png`). Faces between water and water or rock are already gone.
- Liquid behaviour (physics, the edit ray) is chosen by name in `vox-game` (`WATER_NAME`). `blocks.json` has no block properties.
- After 0018 a mesh is one range of 8-byte `ChunkQuad`s in one pool, grouped by face, drawn by one indirect call. Word 0 bits 28..31 and word 1 bits 16..31 are free (20 bits).
- Far tiles do not mesh the layers under the sea (`tile_layers_in` starts at layer 1, sea level 64). A tile sits on a solid stand-in, so the sea in a tile is a lid over nothing.
- The owner wants transparent water whose depth is visible. The renderer has no transparency (`vox-render.md` section 8) and no depth input for shaders before phase 6.

## Decision
1. **Data, not names.** A block may declare `"translucent": true` in `blocks.json`; `base:water` does. The registry keeps the flag next to the face textures (`FaceTextures::is_translucent(id)`), so the mesher learns it with the table it already gets. Physics keeps its name lookup (out of scope).
2. **Face rules in the mesher.**
   - An opaque face is shown when it looks at air **or a translucent block**: the bed and submerged walls appear.
   - A translucent face is shown only when it looks at air. Water-water and water-rock faces stay hidden.
   - A missing neighbour counts as air for opaque faces (as today) but **hides** translucent side and bottom faces, so chunk borders at the edge of the loaded area do not draw underwater walls.
   - **Tiles: the water top (+Y) only.** Tiles are meshed alone, so two tiles would both draw side faces at their shared edge, a doubled band under the surface along every tile border.
3. **A second stream, the same range.** `ChunkMesh` gains `water: Vec<ChunkQuad>`, written as packed quads directly. The renderer gets `set_tile_mesh(tile, &quads, face_quads, water_quads)` with the water quads after the face groups: one pool range, one allocation, one retire, and the water is swapped in the same frame as its terrain (0019 S8 holds).
4. **Depth per quad.** A water quad carries `water_depth` in word 1 bits 16..22 (`WATER_DEPTH_BITS` = 6): the water cells under its top, counted down through this chunk and the neighbour below. A column still water at the bottom of what is known (a missing neighbour, the tile's stand-in) gets the maximum, 63 = "deep". Greedy merging joins only quads with the same depth. Opaque quads keep the bits zero, so the opaque contract does not change.
5. **Draws.** `build_draws` emits each visible mesh's opaque draws as today, then one water draw per mesh with water quads (no per-direction culling: water is nearly all +Y). Water draws go after the opaque commands in the same draw buffer (`MAX_DRAWS` shared) and are **sorted far to near by the squared distance of the tile box centre**. Within a mesh there is no sorting.
   - Why enough: water is almost always one layer per pixel (a surface seen from above), every layer has the same colour, and the depth test drops water behind terrain. A wrong order shows only where two water surfaces overlap on screen, a rare case with a small colour error.
6. **The water pass.** After the opaque draws, in the same subpass: bind the `water` pipeline, one indirect call over the water commands (a direct loop on `DirectLoop`).
   - State: depth test on with the mode's compare, **no depth write**, cull `NONE` (the surface is seen from below), the overlay's non-premultiplied "over" blend. Same descriptor set, same 96-byte push block. Without a blendable swapchain format the water is opaque, as the overlay is.
   - A fourth timestamp splits `gpu_water_time` from `gpu_chunk_time`.
7. **Shader.** `chunk.vert` stays the only vertex shader and adds one output, `layout(location = 4) flat out float v_water_depth` (depth cells x `cell.y`, in blocks). A new `core:shaders/water.frag` computes:
   - `path = depth / max(|v_offset.y| / length(v_offset), MIN_SINE)`: the light path through a flat-bottomed column at the view angle;
   - `alpha = max(SURFACE_ALPHA, 1 - exp2(-path / WATER_HALF_PATH))`, so shallow water shows the bed, deep or grazing water turns opaque, and a "deep" quad is opaque at once;
   - from below (`!gl_FrontFacing`) a fixed `UNDERSIDE_ALPHA`;
   - colour = water texture x face shade, then the same `fog_amount` as `chunk.frag` on the colour; alpha unchanged. The bed behind is fogged by the same distance, so far water fades into the sky like the land.
   - Constants start as `SURFACE_ALPHA` 0.3, `WATER_HALF_PATH` 4 blocks, `MIN_SINE` 0.05, `UNDERSIDE_ALPHA` 0.5, tuned by eye in 5c.
8. **Far tiles.** The +Y rule plus "deep at the stand-in" makes the far sea opaque water-coloured with no bed needed; lakes (levels 68..82, inside layer 1) show their beds. Shallow rivers cut into layer 0 read as deep at tile levels; accepted.
9. **Under water.** `Fog` gains `color`; the renderer pushes it (`FOG_COLOR_OFFSET` already exists) and **clears with it**, so fully fogged pixels equal the background. The game picks `UNDERWATER_FOG_COLOR` and `UNDERWATER_HAZE_HALF_DISTANCE` (start at 12 blocks) when the eye block is the liquid, the sky values otherwise. No new pass.

## Cost estimate (to be measured)
- **Opaque quads:** water covers about 27 percent of columns. The newly visible beds have about the density of land, so level-0 quads rise about 15 to 30 percent over water-heavy views; tiles add lake beds only, about 5 percent.
- **Water quads:** a flat surface merges well, but depth contours split it over sloping shores: about as many as the bed top quads under shallow water, 5 to 15 percent of the opaque quads.
- **GPU:** the opaque part follows the measured 0.19 ns per triangle, a few hundredths of a ms. The water pass is fill-bound: one layer, at most half the screen, one texture read and one `exp2` per fragment. Under 0.05 ms on the development GPU; about 0.3 to 1 ms on an old integrated GPU at 1080p (1 M blended fragments at 1 to 3 Gpix/s).
- **CPU:** a column count per water top and a second mask pass for water faces; mesher time +10 to 20 percent on water chunks. Sorting about 1,000 water draws costs tens of microseconds.

## Shader packs
- A pack may override `water.frag`. A pack that overrides `chunk.vert` must write `v_water_depth`, otherwise the base `water.frag` fails the link check at startup with a message. Both pages (`vox-render.md`, `mod-api.md`) say so.
- Phase 6 gives packs the depth buffer; a pack may then compute the exact path and ignore `v_water_depth`. The engine keeps the per-quad depth so it runs well without a pack.

## Steps
One PR per step, roadmap rules (3 alternating `--route` runs before and after, 2048 and 4096).

| Step | Content | Owner, files | Done when |
|---|---|---|---|
| 5a | This ADR | architect: `docs/decisions/` | accepted by the owner |
| 5c | `set_tile_mesh` with `water_quads`, the water pipeline and pass, sorted water draws, `water.frag`, the `v_water_depth` output, the 4th timestamp, `gpu_water_time`; the game passes 0 water quads | render-dev (strong model): `vox-render` (`draw_list.rs`, `vulkan/{pipeline,renderer,mesh,timestamps}.rs`, `interface/chunk.rs`, `stats.rs`, shader check), `assets/core/shaders/`, the `set_tile_mesh` call in `vox-game`; `vox-render.md`, `vox-render-vulkan.md`, `mod-api.md` | unit tests: far-to-near order, water commands after opaque ones, counts validated; shader test runs `water.frag` through the check; route: chunk pass within +5 percent of `main` (no water yet) |
| 5b | `translucent` in `blocks.json` and the registry, the face rules for chunks, `ChunkMesh::water` with depth bits; tiles keep water in the opaque stream; the game uploads `mesh.water` | world-dev: `vox-world` (`mesh.rs`, `quad.rs`, `registry.rs`), block parsing in `vox-content`, `mods/base/assets/base/blocks.json`, the upload call in `vox-game`; `vox-world.md`, `mod-api.md` | tests: no water-water or water-rock faces, the bed under a hand-built pool is meshed, depth values and "deep" pinned, quad counts re-pinned with the delta printed; `mesh` bench terrain within +20 percent; route: worst flying frame at most 11.1 ms, chunk plus water pass within +30 percent; screenshots: shore from 2 blocks up, lake from 30 up |
| 5d | Tiles: water top only, deep at the stand-in | world-dev: `vox-world/src/lod.rs`; `vox-world.md` | test: tile water quads are all +Y; route as 5b; screenshot from 300 up over the coast: no seam at the level-0 border, no sky through the far sea |
| 5e | `Fog::color`, clear with the fog colour, underwater fog in the game | render-dev: `vox-render` fog and clear; world-dev after it: `vox-game/src/view_distance.rs`; `vox-render.md`, `vox-game.md` | unit tests: fog colour pushed and cleared, underwater choice by eye block; screenshots under water looking up and level |

**Order:** 5b and 5c are built in parallel (different crates); 5c merges first, 5b wires the game after it. 5d follows 5b (shared mesher). 5e follows 5c and may run beside 5b and 5d. Window checks once per step that changes the look, with `--background` and a hidden console.

## Rejected
- **Sampling the depth buffer** for exact absorption: needs a depth copy or a second subpass with an input attachment, a costly read on old and tiled GPUs, and a pass structure phase 6 will define. Revisit there.
- **Tinting submerged opaque faces in the opaque pass:** changes the opaque contract and every pack's `chunk.frag`, and the far sea has no bed to tint.
- **A second pool or a separate water mesh per tile:** two allocations, two retires, and terrain and water could swap in different frames.
- **Constant alpha without depth:** no visible depth, which is the request.
- **Per-quad sorting or order-independent transparency:** cost every frame for a one-layer surface.
- **Dithered (screen-door) water without blending:** noisy at a distance; kept as an idea for devices that cannot blend.

## Risks
- The depth is vertical under the quad, not along the real ray, and capped at 63 cells: steep shores look slightly off. Exact paths wait for phase 6.
- Water quads split by depth contours may cost more than estimated on long shallow shores; 5b prints the counts.
- Fill cost of blending on old GPUs is unmeasured (S9).
- The physics still finds water by name; a second liquid needs a "liquid" property (a later ADR).
