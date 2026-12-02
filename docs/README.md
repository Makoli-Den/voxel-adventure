# Documentation

Two kinds of pages live here: pages that describe the code as it is now, and pages that record
how it got there.

## Current truth

These pages describe the code today. A change to a public API, a behaviour, a quoted constant or
a mechanism updates the matching page in the same commit. Stale text is deleted, not annotated.
They hold no history. If a page and the code disagree, the code is right and the page is a bug.

| Page | What it covers |
|---|---|
| [architecture/overview.md](architecture/overview.md) | layers, crate dependencies, threads, one frame, the life of a chunk, speed mechanisms, glossary |
| [crates/vox-game.md](crates/vox-game.md) | the executable: startup, the frame, streaming, editing, physics, options, controls, HUD |
| [crates/vox-mods.md](crates/vox-mods.md) | the mod system for engine developers: manifest, discovery, resolution, sandbox, host API |
| [crates/vox-world.md](crates/vox-world.md) | blocks, chunks, the world, terrain and biomes, LOD tiles, the mesher, raycast |
| [crates/vox-render.md](crates/vox-render.md) | the `Renderer` trait, the frame, culling, fog, depth, textures, the shader contract, shader packs |
| [crates/vox-render-vulkan.md](crates/vox-render-vulkan.md) | the Vulkan internals: device, pipelines, frames in flight, memory, timing |
| [crates/vox-resources.md](crates/vox-resources.md) | resource ids and layered packs |
| [crates/vox-content.md](crates/vox-content.md) | the blocks file and the block texture array |
| [mod-api.md](mod-api.md) | the reference for mod authors: the Lua API, events, limits |
| [shader-packs.md](shader-packs.md) | the reference for shader pack authors: `pack.json`, stages, engine inputs, options, limits |

## Plans

| Page | What it is |
|---|---|
| [roadmap.md](roadmap.md) | the phases and steps ahead, their order and status |

## History and background

These pages are not rewritten to match the code.

| Page | What it is |
|---|---|
| [decisions/](decisions/) | architecture decision records (ADRs): context, decision, reasons, what was rejected |
| [benchmarks.md](benchmarks.md) | measurements, each with the date and machine they were taken on |
| [performance-notes.md](performance-notes.md) | the speed ideas the project follows and which are applied |
| [research/](research/) | findings from outside the project |

ADR rules:
- An ADR is immutable once accepted. Each has a `Status:` line near the top.
- A superseded ADR gets one line at the top, `Superseded by NNNN.`, and nothing else is
  rewritten.
- An ADR explains why. What the code does now is on the current-truth pages.

### Decisions

| ADR | Topic |
|---|---|
| [0001](decisions/0001-rust-vulkan-own-engine.md) | Rust and Vulkan, an own engine |
| [0002](decisions/0002-first-vulkan-slice.md) | the first Vulkan slice |
| [0003](decisions/0003-runtime-shader-compilation.md) | GLSL compiled at runtime with `naga` |
| [0004](decisions/0004-chunk-rendering.md) | chunk rendering |
| [0005](decisions/0005-present-mode-and-resize-deadlock.md) | present mode and the resize deadlock |
| [0006](decisions/0006-world-of-chunks.md) | the world of chunks |
| [0007](decisions/0007-many-chunk-meshes.md) | many chunk meshes |
| [0008](decisions/0008-frame-statistics.md) | frame statistics |
| [0009](decisions/0009-overlay-rectangles.md) | overlay rectangles |
| [0010](decisions/0010-chunk-streaming.md) | chunk streaming |
| [0011](decisions/0011-block-editing.md) | block editing |
| [0012](decisions/0012-player-physics.md) | player physics |
| [0013](decisions/0013-resources-and-textures.md) | resources, packs and textures |
| [0014](decisions/0014-mod-system.md) | the mod system |
| [0015](decisions/0015-deep-world-and-far-horizon.md) | deep world and far horizon (spans, LOD, fog) |
| [0016](decisions/0016-input-capture-and-menu.md) | input capture and the pause menu |
| [0017](decisions/0017-biomes-water-trees.md) | biomes, water and trees |

### Research

| Page | Topic |
|---|---|
| [research/voxel-rendering-techniques.md](research/voxel-rendering-techniques.md) | techniques behind very fast voxel renderers |
