# 0021. Shader-pack API: fixed pass slots, engine inputs, packs that can be switched off

Status: proposed (roadmap phase 6, steps 6b to 6e). Builds on decisions 0003 (GLSL through naga, the shader check), 0013 (resource ids, `PackStack`), 0014 (manifest and API versioning of mods), 0015 and 0019 (camera-relative drawing, fog, reversed Z), 0018 (vertex pulling, storage-buffer rules) and the water pipeline of phase 5.

## Context
- The owner's rule: lighting, shadows, ambient occlusion, sun beams and the sky are **shader packs**. The game must not depend on them and must run fast with none. The built-in shaders stay simple: fixed face shading, fog, a clear colour for the sky.
- Today a "shader pack" is any `--pack` folder that overrides `core:shaders/*.{vert,frag}` file by file. There is one render pass (chunks, then overlay), no offscreen target, no depth that can be sampled, no shadow pass, and the chunk push block is 96 of the 128 guaranteed bytes. A broken pack shader is a fatal `RenderError::Shader`.
- The chunk pass costs 0.07 to 0.08 ms on the route (decision 0019), so at 90 FPS (11.1 ms) almost the whole frame is free for effects on the development GPU. Old devices are the constraint, not the mid GPU.

## Decision
**1. A pack is a folder with `pack.json`.** Same shape as a mod: the folder is one `DirPack` layered on the `PackStack` above the mods, and its files are resource ids in its own namespace (`reference:shaders/sky.frag`).
```json
{ "format": 1, "id": "reference", "version": "0.1.0", "api": "1.0",
  "effects": [ { "id": "shadows", "default": true, "needs": ["scene_depth"],
                 "stages": { "shadow": "reference:shaders/shadow.vert",
                             "chunk_fragment": "reference:shaders/chunk_lit.frag" } } ],
  "options": { "shadow_resolution": { "values": [1024, 2048, 4096], "default": 2048 },
               "ssao_samples": { "values": [4, 8, 16], "default": 8 } } }
```
- An **effect** is the unit that is switched on and off and that is skipped when the device lacks a need. Every stage belongs to exactly one effect; two enabled effects may not fill the same replacing stage (load error naming both). Post passes run in the order of the effects in the file.
- `api` is the **shader API version**, `SHADER_API_VERSION` = 1.0, with the mod rules: a new input or stage is a minor version, any removal or layout change a major one. A pack asking for a higher minor or another major is refused with a message.
- A pack's shaders never override `core:shaders/*`; the built-in files stay loaded as the fallback. (Overriding them by file still works, as any resource override does, but gets no fallback, needs or options. `docs/shader-packs.md` says so.)
- **Selection:** `packs/` next to `mods/` holds installed packs; the settings file has `shader_pack=<id>` (default `none`), `pack.<effect>=on|off` and `pack.option.<name>=<value>`. `--pack DIR` whose root has a `pack.json` makes it the active shader pack for the session and wins over the settings. One active shader pack at a time. The settings page lists the packs, a switch per effect and each option; a change rebuilds the pack pipelines once (device idle, a menu action).
- **Options become `#define`s** (naga's GLSL `defines`), so they cost nothing per frame. The engine reads two reserved options itself: `shadow_resolution` (shadow map side, a power of two from 512 to 4096) and `shadow_distance` (blocks covered, 32 to 512).

**2. Stages: fixed slots, not a free graph.** The renderer knows passes and inputs, never effects.

| Stage | Pack gives | Kind | Built-in when absent |
|---|---|---|---|
| `shadow` | vertex (+ optional fragment) | depth-only pass over chunk meshes from the sun, `D16_UNORM` | no pass, no shadow map bound (a 1x1 "all lit" map) |
| `chunk_vertex`, `chunk_fragment` | replace | opaque terrain, today's interface plus set 1 | `core:shaders/chunk.*` |
| `water_vertex`, `water_fragment` | replace | phase-5 water pass, plus set 1 | `core:shaders/water.*` |
| `sky` | fragment | fullscreen triangle after opaque and water at far depth, depth test only | the clear colour |
| `additive` | vertex + fragment, `instances` up to 4096 | quads (6 vertices each, no buffers) blended additively, depth test, no depth write | none |
| `post` | fragment, one per effect, at most 8 in total | fullscreen pass reading the previous result | none |

The frame: `shadow` -> render pass { opaque -> water -> sky -> additive } -> post chain -> overlay. With no `post` stage the main pass writes the swapchain as today and nothing new is allocated. With post passes the main pass writes `scene_color` (RGBA8 UNORM, gamma space as today; *decided in 6b:* the window's 8-bit format instead, see Risks), the chain ping-pongs between two more RGBA8 images, and the last pass writes the swapchain; the overlay is drawn after it, never touched by a pack. The post vertex shader is the engine's (one triangle covering the screen); a pass's output alpha is free for data, so SSAO writes `ao` into alpha and a following blur pass applies it.

**3. Engine inputs: one new descriptor set (set 1), the same for every pack stage.** Set 0 of the chunk and water pipelines and their 96-byte push block stay unchanged, so today's packs keep working.

| Binding | Content | Stages |
|---|---|---|
| 0 | `uniform Frame` (std140, below) | all |
| 1 | `scene_color` `texture2D` (the opaque + water + sky result) | post |
| 2 | `previous` `texture2D` (the last post output, `scene_color` for the first) | post |
| 3 | `scene_depth` `texture2D` (needs `scene_depth`) | post |
| 4 | `shadow_map` `texture2D` | chunk, water, sky, additive, post |
| 5 | `linear_clamp` `sampler`; 6 `shadow_compare` `samplerShadow` | where 1-4 are |
| 7, 8 | `block_textures` `texture2DArray`, `block_sampler` | sky, additive, post (chunk, water and shadow use set 0 as today) |

`Frame`: `view_projection`, `inverse_view_projection`, `light_view_projection` (all camera-relative, as decision 0015), `camera` (`xyz` position in blocks, wrapped to 4096 for noise, `w` unused), `sun` (`xyz` unit direction towards the sun, `w` time of day 0..1, 0 midnight), `resolution` (`w, h, 1/w, 1/h`), `fog` and `fog_color` (the push-block values), `time` (`x` seconds wrapped at 3600, `y` frame time), `depth` (`x` near, `y` 1 for reversed Z, 0 for standard). About 300 bytes, under the guaranteed 16 KiB uniform range. Water and sky never read `scene_depth`: it is the bound attachment then; soft water edges belong in a post pass.

The game sets the sun with a new `Renderer::set_sun(Sun { direction, time_of_day })`. The day clock and `sun_direction(time_of_day)` live in `vox-game` as world state (mobs will read it later); no light, shadow or effect code goes into `vox-world` or `vox-game`.

**4. What the shader check enforces** (extended from 0003 and 0018, per stage from the table above):
- only declared, listed resources at their set, binding, kind and stage; unused ones count;
- `Frame` declared no larger than the engine's block, as a prefix of it; storage buffers `readonly` with exactly one runtime-sized array (decision 0018); no storage images, no writes except colour output 0 (post, sky, additive) and depth;
- validator capabilities stay at push constants only, and a source line starting with `#extension` is refused with its line number (clearer than naga's own errors);
- `BoundsCheckPolicy::Restrict` for every access, as today.
- **Not enforced: loop bounds.** Termination is undecidable and a GPU hang becomes device loss. The game then sets `shader_pack=none` in the settings before it exits, so the next start runs the built-in path.

**5. Needs and fallback.** A need is a device fact the renderer can test: today only `scene_depth` (the chosen depth format has `SAMPLED_IMAGE`; the shadow map uses `D16_UNORM`, which Vulkan 1.0 always samples). An effect whose need is missing, or whose shader fails to load, compile or check, is **skipped with one warning naming the effect and the reason**; the rest of the pack runs. A failing replacing stage falls back to the built-in shader. Only a failing built-in shader stays fatal. New needs are added with the first effect that requires one.

**6. Shadows.** One orthographic map from the sun, centred on the camera, `shadow_distance` blocks wide, snapped to whole texels so it does not shimmer; only level-0 chunk meshes whose box meets the light frustum (`Frustum::may_see_box` with the light matrix) are drawn, with their entries after the camera's in the frame's draw buffer (shared `MAX_DRAWS`). Far tiles cast no shadows.

**7. Cost budget.** Target: **90 FPS or more on the benchmark route with the full reference pack at 1920x1080 on the development GPU**, default settings. Pack budget 4 ms GPU in total: sky 0.2, shadows 1.5 at 2048, SSAO 1.5, beams 0.5, the rest for the extra targets. Every pass gets its own timestamp pair and a line in `RenderStats` and the metrics panel. **Without a pack the frame must not get slower**: same route, 3 alternating runs, before 6b and after each step.

**8. Reference pack** (`packs/reference/`, in this order, each its own effect): (a) `sky`: gradient sky, sun disc, fog colour that meets the horizon, lit faces in `chunk_fragment` by sun angle and time of day; (b) `shadows`: shadow pass plus filtered lookups (`shadow_compare`, 4 taps) in the chunk and water fragment shaders; (c) `ssao`: depth-only SSAO with normals rebuilt from depth, `ssao_samples` taps, then a blur pass; (d) `beams`: Vercidium's plane method (`docs/research/vercidium-videos.md`) on the `additive` stage: camera-facing planes at hashed positions on a world grid near the camera, 16 shadow-map samples per plane in the vertex shader, opacity peaking at half-lit. His per-plane average over a second needs transform feedback, which we lack; world-anchored positions plus a distance fade replace it, and 6d measures whether they flicker.

## Steps
| Step | Owner | Files | Done when |
|---|---|---|---|
| 6b | render-dev, strongest model | `vox-render`: `interface/` (set 1, stages), `shader/check.rs`, `vulkan/` (targets, shadow pass, post chain, timestamps), public `ShaderPack` plain data and `set_sun`; `docs/crates/vox-render*.md` | a test pack with every stage loads and runs; check tests reject an unlisted binding, `#extension`, an oversized `Frame`, a writable buffer; a missing need skips the effect with a warning; no-pack route time unchanged (3 runs) |
| 6c | world-dev | `vox-game`: `shader_pack.rs` (manifest, selection, options to defines; pure, tested), `settings`, `hud`, `packs.rs`, `main.rs` (after 6b); `docs/crates/vox-game.md`, new `docs/shader-packs.md` (author reference, like `mod-api.md`), `docs/README.md` | `--pack` and `shader_pack=` select a pack; effect switches and options apply live; a wrong `api` is refused; device loss resets `shader_pack` |
| 6d | shader-dev | `packs/reference/` only | four PRs in the order of point 8, each with its GPU ms in `docs/benchmarks.md` and within its budget |
| 6e | tester | `docs/benchmarks.md` | the full pack holds 90 FPS on the route (3 runs); per-pass table; each effect off measured; a run with no pack equals the 6b baseline |

The manifest parser of 6c can start next to 6b; its `main.rs` wiring waits for 6b. 6d (a) can start once 6b and 6c land.

## Rejected
- **Effects in the engine (built-in shadows or SSAO):** breaks the owner's rule and puts effect code in the core.
- **A free render graph with named targets (Iris/OptiFine style):** the largest engine surface, the hardest to keep stable across API versions, and the reference pack does not need it.
- **Deferred shading with a G-buffer:** several full-screen targets of bandwidth on old devices; forward lighting plus depth covers sun light, shadows and SSAO.
- **Shader packs as plain overrides of `core:shaders/*`:** no fallback, no needs, no switches.
- **HDR float targets:** twice the bandwidth; waits for a linear-light decision.
- **Cascaded shadow maps:** one map first; cascades when measured artefacts call for them.
- **Screen-space radial or ray-marched beams as the reference:** the first vanishes when the sun leaves the screen, the second is about 70 times slower (Vercidium). A pack may still do either as a post pass.
- **Compute stages:** fragment passes cover every reference effect; compute adds storage images and a second kind of check.

## Risks
- naga's GLSL support for `samplerShadow` and `texture2D` depth sampling must be proven in 6b before the layout is frozen; if it fails, shadows use a plain `texture2D` with a manual compare.
  *Decided in 6b:* naga 28 accepts `texture(sampler2DShadow(shadow_map, shadow_compare), vec3(uv, ref))` on a `texture2D` and a `samplerShadow` with only push constants allowed, and writes SPIR-V (pinned by `naga_accepts_a_comparison_sampler_on_a_texture2d`); no manual compare. naga then treats `shadow_map` as a depth image, so the same shader cannot also read it through `sampler2D`. Depth images (`shadow_map`, `scene_depth`) are read with `texelFetch` or `shadow_compare`, since linear filtering of depth formats is not guaranteed; `shadow_compare` filters `LINEAR` only where `D16_UNORM` allows it.
- One depth image is shared by both frames in flight; sampling it in post needs the frame-start dependency to cover fragment-shader reads, or per-slot depth images (6b decides and records it).
  *Decided in 6b:* shared. One depth image, one scene image, two ping-pong images and one shadow map serve both frames in flight. Each render pass's start dependency waits for the previous frame's vertex and fragment shader reads of what it writes, and its end dependency makes its writes visible to the shaders that sample them next. Per-slot images would double the target memory for an overlap the single queue barely allows. To keep one pipeline per stage, the main pass into the window and into the scene image carry the same dependencies (render pass compatibility), and `scene_color` and the ping-pong images use the window's format (`B8G8R8A8_UNORM` where offered) instead of RGBA8; a window format that cannot be sampled with linear filtering skips the post effects.
- Shadow entries share `MAX_DRAWS` with the camera's draws; at maximum settings that may need a larger draw buffer.
  *Decided in 6b:* `MAX_DRAWS` counts one shadow draw per mesh (`MAX_MESHES` x 5 = 40,960, under the 65,535 every multi-draw device takes), so the list never fills; the draw buffers grow from about 1.6 to 2.0 MiB per frame slot.
- 90 FPS is measured on the development machine only; the weaker reference machine is still an open roadmap item.
