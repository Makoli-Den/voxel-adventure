# Roadmap

Status: plan, written 2026-12-01. Update the status column when a step lands; delete finished phases once their pages in `docs/crates/` describe the result.

Goal: a huge, good-looking world that runs at 90 FPS or more with shader-pack lighting on a mid-range machine, and "peak" performance: the render distance at which the frame budget (about 11 ms) is fully used by useful work and no optimisation lever is left that adds more than 5 percent distance.

## Rules for every step

- One step is one pull request: code, tests, the matching `docs/crates/*` page, and a measurement in `docs/benchmarks.md` (3 alternating runs before and after, same scene, same flight route).
- A step that changes a contract (vertex format, shader interface, file format) starts with a short ADR.
- Quiet window checks only (`--background`, hidden console); one independent review round per step; a stronger model only for Vulkan and sandbox security.
- Lighting and effects live in shader packs. The engine must run well without any pack.
- The core stays narrow: no effect code in `vox-world` or `vox-game`.

## Phases

| # | Phase | Steps | Depends on | Size | Agent |
|---|---|---|---|---|---|
| 0 | Measuring base | 0a GPU time per pass (timestamps around the chunk pass and the overlay) and a fixed benchmark route (`--route`) that flies a set path and prints per-second figures; 0b a frame-budget table in `docs/benchmarks.md` (where the 11 ms goes at horizon 2048, 4096, 8192) | none | S | tester, render-dev |
| 1 | Settings menu and the two sliders | 1a settings screen reachable from the Esc menu with two sliders: draw distance (horizon) and detail-reduction distance (full-detail radius); 1b settings saved to a file and read at start; sliders re-select tiles live; limits come from `max_horizon_for` and the renderer | none | S | world-dev |
| 2 | Terrain quality | 2a material lines with noise and slope (snow line, grass to stone) instead of one height; 2b beaches only on part of the coasts, banks of grass, stone or gravel otherwise; less sand and water overall (rarer lakes, bigger continents); 2c deep lakes, rivers and oceans (basin depth, river bed profile, ocean floor tens of blocks deep); 2d far tiles follow the same rules | none | M | world-dev |
| 3 | Draw model and memory | 3a ADR [0018](decisions/0018-draw-model.md): 8-byte packed quads, one mesh pool, vertex pulling, per-draw data in a storage buffer, indirect draws; 3b mesher emits packed quads (`ChunkQuad`), the renderer expands them at upload until 3d; 3c buddy sub-allocator as a pure, tested module; 3d the pool, the shared index buffer, the new shader contract (`interface/chunk.rs`, base shaders, shader check, 96-byte push constants) and freeing by returning pool ranges once per frame (fixes the 16-474 ms spikes when levels change), drawn by a loop of direct draws; 3e one multi-draw-indirect call where the device supports it, the loop otherwise. 3b and 3c run in parallel | 0 | L | render-dev (strong model), world-dev |
| 4 | Far horizon at scale | 4a targeted research: far terrain beyond 4 km (more LOD levels vs heightfield tiles) and seam smoothing; 4b ADR with numbers; 4c smooth level transitions (no stairs when flying up: finer level steps, height sampled as the cell maximum or smoothed, optional geomorphing); 4d lighter, prettier fog (starts late, fades by distance, sky-coloured, not tied to the edge); 4e S8 of decision 0015 (no holes while levels change); 4f raise the caps and the slider maximum to the measured peak | 0, 3 | L | architect, world-dev, render-dev |
| 5 | Transparent water | 5a ADR: separate water mesh per tile, drawn after the opaque pass with blending and no depth write, sorted by tile distance; 5b mesher splits water faces; 5c blend pass in the renderer; 5d far tiles with water; 5e underwater look (fog colour) | 3 | M | render-dev, world-dev |
| 6 | Shader-pack API and the reference pack | 6a ADR: pack passes (shadow, post), engine inputs (camera, depth, colour, sun direction, time of day, block texture array), limits checked by the shader check; 6b renderer pass graph and the inputs; 6c the pack format and `--pack` selection; 6d reference pack: sky and sun, then sun shadows, then screen-space ambient occlusion, then sun beams; 6e measure at 90 FPS on the reference pack | 3, 4, 5 | L | shader-dev (new), render-dev |
| 7 | Peak hunting | profile-driven rounds: take the biggest line in the frame budget table, fix it, measure, repeat until no lever is above 5 percent; Hi-Z culling, GPU culling and cave culling only when their triggers in decision 0015 are met; measure on a weaker device (S9) | all | open | render-dev, tester |

Order: 0 first. Then 1, 2 and 3 can run in parallel (different crates). 4 needs 0 and 3. 5 needs 3. 6 needs 3, 4, 5. 7 runs after each phase and at the end.

## Backlog (not scheduled)

- Mods: capability grants (S6) and limit measurement (S7) of decision 0014.
- Plants and flowers (need non-cube models), caves, world saving.
- Sub-pixel-accurate sorting of transparent faces, water flow.

## Open items that need an input

- A reference machine weaker than the development PC for "90 FPS" and for S9. Without it the weaker-hardware target is an estimate.
- The video the first Vercidium video points to for massive terrain: not found yet.
