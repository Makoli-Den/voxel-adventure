# Architecture overview

How the crates fit together, what happens in one frame and in the life of one chunk, and the
words the code uses. The rules behind this layout are in [CLAUDE.md](../../CLAUDE.md),
"Architecture".

## Layers

```
outer   vox-game        executable: window, event loop, streaming, editing, physics, HUD
           |
middle  vox-render      Vulkan, behind the Renderer trait
        vox-content     blocks files and block textures from packs
        vox-mods        manifests, load order, Lua sandbox
           |
core    vox-world       blocks, chunks, registry, generator, mesher, raycast
        vox-resources   mod:path ids and the pack stack
```

Dependencies point inward only:

| Crate | Depends on (workspace) | Knows nothing of |
|---|---|---|
| `vox-world` | none | graphics, files, mods, networking |
| `vox-resources` | none | what the bytes mean |
| `vox-content` | `vox-resources`, `vox-world` | graphics, mods |
| `vox-mods` | `vox-resources`, `vox-world` | graphics, the game |
| `vox-render` | `vox-world` | files, mods, the game |
| `vox-game` | all of the above | Vulkan (it uses only the `Renderer` trait) |

`vox-render` is the only crate that touches Vulkan. Everything else talks to it through the
`Renderer` trait and `create_renderer`, so another backend can replace it without changes
elsewhere. Shaders reach it as text (`ShaderSources`); it reads no files.

Crate pages: [vox-game](../crates/vox-game.md), [vox-mods](../crates/vox-mods.md),
[vox-render](../crates/vox-render.md), [vox-world](../crates/vox-world.md),
[vox-resources](../crates/vox-resources.md), [vox-content](../crates/vox-content.md).

## Threads

| Thread | Runs |
|---|---|
| Main | the event loop, input, camera and physics, the game's `World`, editing, all mod scripts, every `Renderer` call |
| Streaming workers | column and tile jobs: generation and meshing; one per core minus one, at least one |

Workers share nothing mutable with the main thread: each job gets the shared, read-only
`Terrain` and returns plain data over a channel. Mods are main-thread only (`ModHost` is not
`Send`). The renderer keeps `FRAMES_IN_FLIGHT` (2) frames on the GPU at once.

## One frame

1. Input events update `Controls` and the `InputMode`.
2. Camera moves (flying) or the body steps (walking) through the loaded blocks.
3. Streaming: finished jobs are collected; removed meshes leave the renderer; new columns enter
   the `World`; at most `MAX_UPLOADS_PER_FRAME` meshes are uploaded; new jobs are sent.
4. A queued edit: ray, plan, write, mod event, mod writes, remesh of each changed chunk.
5. Mod log lines are printed.
6. `render_frame`: per mesh, frustum test, then only the face directions the camera can see.
7. Frame times are recorded; the HUD overlay is rebuilt twice a second.

Details: [vox-game, One frame](../crates/vox-game.md#one-frame).

## Life of a chunk

1. **Wanted.** The camera enters a new column. `Plan` lists the columns of the view radius and
   the level-0 leaves of the tile selection, nearest first.
2. **Generated** on a worker: `column_span` says which layers can show a face;
   `generate_column` builds only those layers; the four side columns are generated for the same
   layers so border faces are hidden correctly.
3. **Meshed** on the worker: the greedy mesher (`build_mesh_with_neighbours_into`) merges
   visible faces into quads, grouped by face direction, into a reused scratch buffer. The
   finished mesh is an exact-size copy.
4. **Handed out** by the scheduler within the upload budget. The chunk goes into the game's
   `World` (unless one is already there); the mesh goes to `Renderer::set_tile_mesh`.
5. **Uploaded**: the game packs the mesh into 8-byte quads (cell, size, face, texture layer)
   and the renderer copies them into a range of its one mesh pool (decision 0018).
6. **Drawn** every frame its box is in view: placed relative to the camera, culled per face
   direction, textured from the block texture array, faded by fog.
7. **Edited** (maybe): `World::set_block`, then a remesh on the main thread and a new upload.
   The old pool range is returned once no frame in flight can use it.
8. **Unloaded** when the plan no longer keeps its column: the chunk leaves the `World` and its
   mesh leaves the renderer. Edits are lost.

A far **tile** follows the same path with `generate_lod_chunk` and `build_tile_mesh_into`; it
keeps only its mesh, never blocks.

## Speed mechanisms

| Mechanism | One line | Details |
|---|---|---|
| Worker threads | generation and meshing never run on the main thread | [vox-game](../crates/vox-game.md#who-does-the-work-scheduler-tracker-workers-job) |
| Column spans | only layers that can show a face are generated, stored and meshed | [vox-game](../crates/vox-game.md#streaming) |
| LOD tiles | far terrain uses coarser cells; the selection is capped at `MAX_LEAVES` meshes | [vox-game](../crates/vox-game.md#what-is-wanted-area-lod-plan) |
| Nearest-first jobs | ground near the camera fills first | [vox-game](../crates/vox-game.md#who-does-the-work-scheduler-tracker-workers-job) |
| Upload budget | at most `MAX_UPLOADS_PER_FRAME` meshes per frame, columns first | [vox-game](../crates/vox-game.md#streaming-constants) |
| Hysteresis | columns unload one chunk beyond the radius | [vox-game](../crates/vox-game.md#what-is-wanted-area-lod-plan) |
| Hidden faces | faces between solid blocks, also across chunk borders, are never built | `vox-world` mesher |
| Greedy meshing | neighbouring equal faces merge into one quad | `vox-world` mesher |
| Packed quads | 8 bytes per quad, pulled by the vertex shader, no texture coordinates | `vox-render` `interface::chunk` |
| Frustum culling | meshes outside the view are not drawn | `vox-render` `frustum` |
| Per-direction culling | face groups that cannot face the camera are not drawn | `vox-render` `face_culling` |
| Fog and far plane | the far plane ends just past the fog, so hidden terrain is culled | [vox-game](../crates/vox-game.md#horizon-and-fog) |
| Camera-relative drawing | origins are subtracted on the CPU, so `f32` stays precise far out | `vox-render` `interface::chunk` |
| Reversed Z | a 32-bit float depth buffer keeps far hills apart | `vox-render` `depth_mode` |
| Deferred freeing | replaced GPU buffers are freed later, the CPU never waits | `vox-render` `vulkan::retired` |
| Reused scratch meshes | workers and edits mesh into buffers that keep their size | [vox-game](../crates/vox-game.md#performance-mechanisms) |
| Free events | a mod event nobody handles costs nothing | [vox-mods](../crates/vox-mods.md#the-host-api) |
| Mipmaps | distant faces sample averaged texels and do not shimmer | `vox-render` `mipmap` |

Measured numbers live in [docs/benchmarks.md](../benchmarks.md).

## Where content, mods and packs plug in

- **Packs.** Every file is a `ResourceId` (`namespace:path`) read through a `PackStack`. The
  stack, bottom to top: the engine's `assets/`, each mod's `assets/` in load order, each
  `--pack`. A higher pack overrides a lower one file by file: textures, blocks files, shaders
  (`core:shaders/*`).
- **Content.** Each mod's `<id>:blocks.json` is loaded in load order by `vox-content`. Block ids
  follow that order; names map to ids through the `BlockRegistry`. Texture paths in the blocks
  file become layers of one texture array. The game needs the `base:*` blocks the generator
  uses, so the `base` mod must be loaded.
- **Mods.** A folder with `mod.json`; `vox-mods` finds, orders and runs them. Scripts react to
  block events and write blocks through a world handle, inside a Lua sandbox with budgets. See
  [docs/mod-api.md](../mod-api.md).
- **Shader packs** are folders with a `pack.json` (`packs/` or `--pack`), never stacked: the
  game reads their effects and options, builds a `ShaderPack` and hands it to the renderer,
  which compiles and checks every stage and skips an effect that cannot run. A plain pack can
  still override `core:shaders/*` file by file, without fallback. See
  [docs/shader-packs.md](../shader-packs.md).

## Glossary

| Word | Meaning |
|---|---|
| block | one cube of the world, stored as a `BlockId` (`u16`); its name lives in the registry |
| chunk | 32 x 32 x 32 blocks (`CHUNK_SIZE`), addressed by `ChunkPos` |
| layer | a chunk `y` coordinate (chunk layer); for tiles, the tile `y` coordinate (tile layer) |
| column | every chunk with one `(x, z)`, from `LOWEST_CHUNK_LAYER` to `HIGHEST_CHUNK_LAYER`; the unit streaming loads |
| span | the chunk layers of a column that can show a face; below is solid, above is air |
| cell | one voxel of a tile: one block at level 0; `2^level` blocks wide and at most 2 tall at level `level` |
| tile | a chunk-shaped grid of 32^3 cells, addressed by `TilePos` (level and position); level 0 is a chunk |
| level | the LOD level of a tile, 0 to `MAX_LOD_LEVEL` (7) |
| horizon | how far tiles reach, in blocks, from the centre of the camera's column |
| pack | a folder of resources laid out as `<namespace>/<path>`, one layer of the `PackStack` |
| mod | a folder with `mod.json` and an optional `assets/` pack; may have a Lua entry script |
| namespace | the part of a resource id or block name before `:`; a mod's id is its namespace; `core` is the engine's |

World bounds: blocks from `WORLD_FLOOR_Y` (-512, the bedrock row) to `WORLD_CEILING_Y - 1`
(511). The sea surface is `SEA_LEVEL` (64).
