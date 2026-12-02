# Shader packs

The reference for shader pack authors. A shader pack adds lighting, shadows, a sky, glows and
screen effects to the game. The game runs without one: the built-in shaders draw flat face
shading, fog and a plain sky colour. Why the API looks like this: decision
[0021](decisions/0021-shader-pack-api.md).

Shader API version: **1.0** (`SHADER_API_VERSION` in `vox-render`).

## The folder

```
mypack/
  pack.json
  mypack/
    shaders/
      sky.frag
      lit.frag
```

- `pack.json` sits in the root of the folder.
- The pack's files are resources in the pack's own namespace: `mypack:shaders/sky.frag` is the
  file `mypack/mypack/shaders/sky.frag`. Paths use `[a-z0-9_.-]` and `/`.
- A pack can only name its own files. It cannot replace `core:shaders/*`: the built-in shaders
  stay loaded as the fallback.

Where the game looks:
- `packs/` next to `mods/` holds the installed packs, one folder each. The settings page offers
  every pack found there.
- `--pack DIR` with a `pack.json` in `DIR` runs that pack for this session and wins over the
  settings. With several, the last one runs. A `--pack` folder without `pack.json` is a plain
  resource pack, layered over the mods as before.

A pack that cannot be read or is refused is left out with a warning on the console and on the
shader pack page; the game runs on.

## pack.json

```json
{ "format": 1, "id": "mypack", "version": "0.1.0", "api": "1.0",
  "effects": [
    { "id": "sky", "default": true,
      "stages": { "sky": "mypack:shaders/sky.frag" } },
    { "id": "shadows", "default": true,
      "stages": { "shadow": "mypack:shaders/shadow.vert",
                  "chunk_fragment": "mypack:shaders/lit.frag" } },
    { "id": "ssao", "default": false, "needs": ["scene_depth"],
      "stages": { "post": "mypack:shaders/ssao.frag" } }
  ],
  "options": {
    "shadow_darkness": { "values": [0.3, 0.45, 0.6], "default": 0.45 },
    "shadow_resolution": { "values": [1024, 2048, 4096], "default": 2048 }
  } }
```

| Key | Meaning |
|---|---|
| `format` | always `1` |
| `id` | the pack's id and namespace: `[a-z0-9_]+`, not `core`, not `none`, not a Windows device name |
| `version` | the pack's own version, semantic versioning (`0.1.0`) |
| `api` | the shader API it was written for, `MAJOR.MINOR`. The game takes a pack with its own major and a minor up to its own; anything else is refused with a message naming both versions |
| `effects` | the effects, in order (post passes run in this order) |
| `options` | named values the player can choose, each a `#define` |

Unknown keys are errors. The file may be at most 64 KiB; a UTF-8 byte order mark is skipped.

### Effects

An effect is what the player switches on and off, and what the game skips as a whole when it
cannot run.

| Key | Meaning |
|---|---|
| `id` | `[a-z0-9_]+`, unique in the pack |
| `default` | on until the player switches it (default `false`) |
| `needs` | device facts the effect requires: only `scene_depth` (the depth buffer can be read in post passes) |
| `stages` | the stages it fills, stage name to file; at least one. `post` also takes a list of files, run in order as that many post passes |
| `additive_instances` | quads the `additive` stage draws, 1 to 4,096 |

An effect is **skipped**, with one warning naming it and the reason, when a need is missing,
when a stage file cannot be read, when a shader does not compile or fails the check, or when an
earlier switched-on effect already fills one of its replacing stages. The other effects run. The
shader pack page marks a skipped effect `(skipped)` and lists the reasons.

### Stages

| Stage | You give | Runs |
|---|---|---|
| `shadow` | vertex shader | depth-only pass over the chunk meshes, seen from the sun, into the shadow map |
| `shadow_fragment` | fragment shader | optional, with `shadow` |
| `chunk_vertex`, `chunk_fragment` | replace | the opaque terrain |
| `water_vertex`, `water_fragment` | replace | the water |
| `sky` | fragment shader | a screen triangle where nothing else was drawn, after the water |
| `additive_vertex`, `additive_fragment` | both | `additive_instances` quads (6 vertices each, no buffers), added to the colour, depth tested, no depth write |
| `post` | fragment shader, or a list of them | one screen pass per file, each reading the previous result; at most 8 in all switched-on effects (an effect that would pass 8 is skipped) |

Frame order: shadow, then opaque, water, sky, additive, then the post passes, then the game's
menus and panel (never touched by a pack). A stage left empty keeps the built-in shader. The
chunk and water stages keep the built-in interface (set 0, the 96-byte push block, vertex
pulling); copy `assets/core/shaders/chunk.*` and `water.frag` as a start. Sky and post fragment
shaders read `layout(location = 0) in vec2 v_uv` (0 to 1 from the top-left), written by the
engine's own screen vertex shader.

### Options

```json
"options": { "ssao_samples": { "values": [4, 8, 16], "default": 8 } }
```

- The name is `[a-z][a-z0-9_]*`, not starting with `gl_`. The values are JSON numbers; the
  default must be one of them.
- Every option becomes a `#define` of the name in capitals with the chosen value, in every
  stage of the pack: `#define SSAO_SAMPLES 8`. Write values the way GLSL expects them
  (`0.45` for a float).
- Two names the engine reads itself:
  - `shadow_resolution`: the shadow map side in texels, a power of two from 512 to 4,096;
  - `shadow_distance`: the width of the shadowed area in blocks, centred on the camera, 32 to
    512.

  Their values must lie in these ranges. When an effect has a `shadow` stage and the pack does
  not declare them, the game adds them: 512 to 4,096 (default 2,048) and 32 to 512 blocks
  (default 128), doubling.

## Engine inputs (set 1)

Every pack stage may declare these, at these bindings only. Declare only what you use; a
binding not listed for the stage fails the check.

| Binding | GLSL | Content | Stages |
|---|---|---|---|
| 0 | `uniform Frame` (std140) | below | all |
| 1 | `texture2D` | `scene_color`: opaque, water and sky | post |
| 2 | `texture2D` | `previous`: the last post pass's output (the scene for the first) | post |
| 3 | `texture2D` | `scene_depth` | post of an effect with `needs: ["scene_depth"]` |
| 4 | `texture2D` | `shadow_map`: 0 at the sun, 1 away; "all lit" without a shadow stage | chunk, water, sky, additive, post |
| 5 | `sampler` | `linear_clamp`: linear, clamp to edge | where 1 to 4 are |
| 6 | `samplerShadow` | `shadow_compare`: 1.0 = lit, outside the map is lit | where 1 to 4 are |
| 7, 8 | `texture2DArray`, `sampler` | the block textures and their sampler | sky, additive, post |

Chunk, water and shadow stages read the block textures through set 0, as the built-in
shaders do. Read `shadow_map` and `scene_depth` with `texelFetch` or through `shadow_compare`
(`texture(sampler2DShadow(shadow_map, shadow_compare), vec3(uv, depth))`), never through
`linear_clamp`. A shader that samples `shadow_map` with `shadow_compare` cannot also read it
through a `sampler2D`.

### Frame

304 bytes, std140. A shader may declare any prefix of it; the member names are yours. Name the
block something other than `Frame`, which the built-in chunk shaders already use for their push
block.

| Byte | Type | Content |
|---|---|---|
| 0 | `mat4` | the camera's view-projection, camera-relative (no translation) |
| 64 | `mat4` | its inverse |
| 128 | `mat4` | the sun's view-projection, camera-relative (identity without a shadow stage) |
| 192 | `vec4` | camera position in blocks, each axis wrapped to 0..4,096 (for noise), `w` unused |
| 208 | `vec4` | unit direction towards the sun (`xyz`), `w` time of day |
| 224 | `vec4` | window width, height, 1/width, 1/height |
| 240 | `vec4` | fog, as the chunk push block: `x` edge fade start, `y` end (blocks), `z` 1 / (end - start) or 0, `w` 1 / haze half distance squared or 0 |
| 256 | `vec4` | fog colour |
| 272 | `vec4` | `x` seconds since start wrapped at 3,600, `y` the last frame time |
| 288 | `vec4` | `x` near plane in blocks, `y` 1 for reversed Z, 0 for standard |

Positions are camera-relative: a chunk vertex shader works with offsets from the eye, as the
built-in one does.

**The sun.** The time of day runs from 0 (midnight) over 0.25 (sunrise, the sun on the eastern
horizon, +X) and 0.5 (noon, highest) to 0.75 (sunset, west, -X). The sun's path leans about 20
degrees towards +Z, so noon still casts short shadows. Below the horizon the direction points
down; a pack decides what night looks like. A day takes `day_minutes` real minutes (settings
file, default 20; 0 keeps it noon). The game starts at noon.

## What the check refuses

- a binding, set or kind the stage's list does not have;
- a `Frame` larger than the engine's, or one that is not a prefix of it;
- a storage buffer that is not `readonly`, any storage image, any output except colour location
  0 and `gl_FragDepth`;
- a line starting with `#extension` (with its line number).

Loops are not checked. A shader that never ends hangs the GPU and the device is lost; the game
then writes `shader_pack=none` into the settings before it exits, so the next start runs the
built-in shaders.

## Settings

The Esc menu's Settings page has a **Shaders** button that opens the shader pack page:

- `Shader pack: <id>`: cycles through `none` and every available pack;
- `Effect <id>: on|off`: one row per effect;
- `<option>: <value>`: one row per option, cycling through its values;
- the warnings: refused packs and skipped effects.

Left and Right (or a click, or Enter) change a row; the change applies at once (the GPU waits
for a moment while the pack is rebuilt). The settings file `settings.txt` keeps:

```
shader_pack=mypack
pack.ssao=on
pack.option.ssao_samples=16
day_minutes=20
```

Effects and options are stored by name, so a choice carries over to another pack with the same
names. A value the pack does not offer counts as unset.

## Limits

- One active pack at a time.
- At most 8 post passes in all switched-on effects, 4,096 additive quads per effect.
- Far terrain tiles cast no shadows; the shadow map covers `shadow_distance` blocks.
- Effects cannot read each other's output except through the post chain (`previous`).
- No compute shaders, no float render targets: post passes see the window's 8-bit colour.

## Reference pack

`packs/reference/` is the game's own pack (decision 0021, point 8) and a working example of
every stage kind. It is installed, so the settings page offers it; `--pack packs/reference`
runs it for one session. Each effect can be switched off on its own.

| Effect | Stages | What it does | GPU cost |
|---|---|---|---|
| `sky` | `sky`, `chunk_fragment`, `water_fragment` | a sky from the horizon to the zenith that follows the time of day (blue by day, warm towards the sun and violet away from it at sunrise and sunset, dark at night), a glow around the sun and its disc. Terrain and water get cool sky light, brighter on top (the built-in face shade), plus warm sunlight by the angle to the sun; light is summed on squared colours, roughly linear. They fade with the engine's haze into the sky's horizon colour, so far land meets the sky; under water the engine's fog colour stays. Water shows a glint of the sun | see [benchmarks](benchmarks.md#reference-shader-pack-2026-12-02-step-6d-of-decision-0021) |
| `shadows` | `shadow` | the sun's shadow map of the near chunks. The lookups (four filtered `shadow_compare` taps, a soft edge of about a fifth of a block) sit in the `sky` effect's terrain and water shaders, since two effects cannot both replace `chunk_fragment`: without `shadows` they read the engine's "all lit" map, so `shadows` needs `sky` to show and `sky` runs alone | same |
| `ssao` | `post` (two passes), needs `scene_depth` | ambient occlusion from the depth alone: the point and its face normal (snapped to the block axes) are rebuilt from the depth, `ssao_samples` points in the half sphere of 1 block above the face are compared with the depth there. Darkens corners and the floor along walls, fades out from 64 to 96 blocks. The pattern turns with a 4 x 4 pixel pattern; the first pass (`ssao.frag`) applies the factor and also stores it in alpha, the second (`ssao_blur.frag`) takes the grainy factor back out and applies its average over 4 x 4 pixels (four linear taps), which holds each turn of the pattern once, so the grain cancels | same |
| `beams` | `additive_vertex`, `additive_fragment`, 3,200 quads | shafts of sunlight after Vercidium's plane method: one quad per cell of a world grid around the camera (cells of 8 blocks, 160 x 64 x 160 blocks, most of it below the camera), 32 blocks long along the sun's direction through a hashed point of the cell, 2.5 wide, turned to face the camera. The vertex shader looks up 16 points around the quad in the shadow map; the quad shows by how partly lit they are (most at half), so only quads at a shadow's edge are drawn, and the fragment shader keeps the sunlit part. Quads fade near the camera, towards the grid's sides and towards the edge of the shadow map. The points are fixed in the world, so a quad does not change while the camera moves; his averaging over a second (transform feedback) is left out. Needs `shadows` | same |

| Option | Values | Default | Meaning |
|---|---|---|---|
| `shadow_resolution` | 1024, 2048, 4096 | 2048 | the shadow map side in texels |
| `shadow_distance` | 64, 128, 256 | 128 | the width of the shadowed area in blocks, centred on the camera; shadows fade out from 80 percent of the way to its edge |
| `ssao_samples` | 4, 8, 16 | 8 | the points each pixel of `ssao` tests |

How it is built:
- The sky, terrain and water shaders share their sky code: the block between `BEGIN SKY COMMON`
  and `END SKY COMMON` is the same text in `sky.frag`, `chunk_lit.frag` and `water_lit.frag`
  (there is no `#include`; vox-render's tests compare the copies). Change one, copy it to all.
- The shadow lookup is shared the same way: `BEGIN SHADOW COMMON` to `END SHADOW COMMON` in
  `chunk_lit.frag` and `water_lit.frag`. It moves the point 1.5 texels along the face normal
  and allows a depth bias against acne of two 16-bit map steps at the largest shadow distance
  (0.031 blocks), and clamps the compared depth to 0..1 so
  the "all lit" map and the identity sun matrix give full light.
- `beams.vert` reads the shadow map with `textureLod(sampler2DShadow(...), ..., 0.0)`: a vertex
  shader has no derivatives for `texture`. naga types `gl_InstanceIndex` as unsigned, so it is
  converted with `int(...)`.
- The terrain shaders rebuild the face normal from the screen-space change of the position
  (`dFdx`, `dFdy`), so the built-in `chunk.vert` stays.
- The noon look stays close to the game without a pack: the day horizon is the engine's fog
  colour and a sunlit top comes out about as bright as the built-in shading.

## Example

`crates/vox-render/test-pack/shaders/` holds small shaders for every stage kind, used by the
engine's tests. A `pack.json` that runs some of them, with the shaders copied to
`testpack/testpack/shaders/`:

```json
{ "format": 1, "id": "testpack", "version": "0.1.0", "api": "1.0",
  "effects": [
    { "id": "sky", "default": true, "stages": { "sky": "testpack:shaders/sky.frag" } },
    { "id": "shadows", "default": true,
      "stages": { "shadow": "testpack:shaders/shadow.vert",
                  "chunk_fragment": "testpack:shaders/lit.frag",
                  "water_fragment": "testpack:shaders/lit_water.frag" } },
    { "id": "sparks", "default": false, "additive_instances": 64,
      "stages": { "additive_vertex": "testpack:shaders/sparks.vert",
                  "additive_fragment": "testpack:shaders/sparks.frag" } },
    { "id": "grayscale", "default": false,
      "stages": { "post": "testpack:shaders/grayscale.frag" } }
  ],
  "options": { "shadow_darkness": { "values": [0.3, 0.45, 0.6], "default": 0.45 } } }
```

Run it with `vox-game --pack testpack`.
