# vox-game

The executable. It wires the layers together: it builds the pack stack, resolves the mods,
loads the content, opens the window, creates the renderer, streams the terrain around the camera
and runs the event loop. It owns the game's `World`, the player's camera and body, block editing,
the HUD and the pause menu.

Rules that do not need a window live in pure modules with unit tests (`cli`, `controls`,
`input_mode`, `physics`, `editing`, `selection`, `hud`, `settings`, `metrics`, `pacing`, `view_distance`,
`shader_pack`, `day_cycle`,
`streaming::{area, lod, plan, scheduler, swap, tracker}`). `main.rs` only applies their answers to the
window, the renderer and the threads.

## Modules

| Module | What it holds |
|---|---|
| `main.rs` | `App` (all game state), the event loop, the frame, the startup and exit lines |
| `cli` | `Options`, `parse`, `usage` |
| `startup` | `assemble`: mods found, resolved and stacked with their packs; `Startup` |
| `packs` | the built-in pack, mods and shader packs folders, `pack_stack`, `load_shaders`, shader pack discovery (`shader_packs`, `InstalledPack`, `read_pack_shader`) |
| `shader_pack` | `PackManifest` (`pack.json` parse and validation), `PackSettings` (the pack lines of the settings file), `build` (the renderer's `ShaderPack`), the page's rows (`rows`, `row_label`, `step`, `copy_row`) |
| `day_cycle` | `DayClock` (time of day), `sun_direction` |
| `content` | `Content`: registry, `TerrainBlocks`, placeable blocks, textures |
| `camera` | the flying camera and its projection |
| `controls` | held keys and queued requests (edit, slot, wheel) |
| `input_mode` | `InputMode` state machine: `AwaitingFocus`, `Playing`, `Paused` |
| `physics` | `Body`, `Space`, `is_solid`, `is_liquid` |
| `editing` | `plan`, `player_edit`, `apply_mod_edits`, `apply_streamed`, `EditedChunks` |
| `selection` | `Selection`: the block the place key puts down |
| `hud` | metrics panel, crosshair, pause menu and settings page as `OverlayRect`s, with their hit boxes |
| `settings` | `Settings` (view radius, horizon, day length), `Slider` (range, step, value mapping), the settings file |
| `metrics` | `FrameHistory`, `Summary` (FPS and lows) |
| `route` | `Route`: the `--route` benchmark flight and its per-second figure lines |
| `pacing` | `frame_interval`, `MAX_FRAME_TIME` |
| `view_distance` | `effective_horizon`, `fog`, `eye_fog`, `far_plane` |
| `mod_scripts` | console lines for mod statuses and messages |
| `streaming` | `ChunkStreamer` and its parts (see [Streaming](#streaming)) |

## Startup

1. **Command line.** `cli::parse`. `--help` prints the usage and exits with success. A bad
   argument prints the error and the usage and exits with code `EXIT_USAGE` (2).
2. **Mods and packs** (`startup::assemble`), before any window:
   - The built-in pack (`assets/`) must exist.
   - `discover` runs on every mods folder: the `--mods` folders, or the built-in `mods/` when
     none is given. All errors of all folders are collected.
   - `resolve` puts the mods in load order against `MOD_API_VERSION`.
   - `packs::pack_stack` stacks, bottom to top: `assets/`, each mod's `assets/` in load order,
     each `--pack` without a `pack.json` in command-line order. A `--pack` that is not a
     directory gives a warning. A `--pack` with a `pack.json` is a shader pack and is never
     stacked, so it cannot replace `core:shaders/*`.
   - For every mod in load order, `<id>:blocks.json` is looked up in the whole stack, so a
     later mod or a pack may supply or replace it.
   - Any error stops the game with every problem of the failing stage listed.
3. **Log line** `Mods: base, ...`.
4. **Shaders.** `packs::load_shaders` reads `core:shaders/chunk.vert`, `chunk.frag`,
   `water.frag`, `overlay.vert`, `overlay.frag` through the stack.
5. **Content.** `Content::new` loads every blocks file in load order (block ids follow that
   order), builds the texture array, and resolves the blocks the game needs by name
   (`base:grass`, `dirt`, `stone`, `sand`, `gravel`, `snow`, `water`, `log`, `leaves`,
   `bedrock`). A missing one stops the game. Placeable blocks are all blocks except air and
   bedrock; `base:stone` (`PLACE_BLOCK_NAME`) is selected at start. Log line
   `Content: N blocks, M textures`.
6. **Mod scripts.** `ModHost::start` runs each entry script once, in load order. One status
   line per scripted mod; a failing script disables only its mod (warning).
   **Shader packs** (`packs::shader_packs`): every folder with a `pack.json` in the built-in
   `packs/` folder, sorted, then every `--pack` shader pack; a later pack with the id of an
   earlier one replaces it. A pack that cannot be read or is refused (a wrong `api` among
   them) is left out with a message. The last valid `--pack` shader pack is the chosen pack
   for the session.
7. **Event loop.** Created with `ControlFlow::Poll`. `App::new` reads the settings file
   (see [Settings](#settings)), builds the `Terrain` (seed `WORLD_SEED` = 1) and places the
   camera above `vox_world::spawn_point`.
8. **Window and renderer** (`App::start`, on the first `resumed`):
   - the window opens; with `--background` it does not take the focus;
   - `create_renderer`, then `set_block_textures` (the CPU copy is dropped afterwards);
   - the horizon of the settings is clamped (`view_distance::effective_horizon`, see
     [Horizon and fog](#horizon-and-fog)); a note is printed if it was lowered;
   - fog and far plane are set from the view radius and the horizon;
   - the shader pack is applied (see [Shader packs](#shader-packs)); log line
     `Shader pack: <id>` or `none`;
   - `ChunkStreamer::new` starts the workers. No chunk is loaded yet: the first frames stream
     them in, nearest first.
9. **Exit.** The run summary is printed however the loop ended. An error stored in
   `App::error` exits with failure.

## One frame

`App::redraw`, on every `RedrawRequested`:

1. **Camera and body** (`update_camera`), with the frame time capped at `MAX_FRAME_TIME`
   (0.1 s):
   - walking and not paused: `Body::step` with the walk direction and jump, the camera follows
     the eye;
   - flying: the camera moves at `MOVE_SPEED` (40 blocks/s), clamped to `FLY_FLOOR` (-512) and
     `FLY_CEILING` (544); the body follows the eye;
   - `--fly`: always flies sideways at `FLY_SPEED` (160 blocks/s); the run ends after the
     given seconds;
   - `--route`: the camera is a pure function of the time since the first frame (`route::pose`):
     5 s standing at the start pose, 20 s of level flight along the start heading at
     `FLY_SPEED` (3,200 blocks), 10 s of one full turn on the spot (`ROUTE_SECONDS` = 35).
2. **Streaming** (`stream`): see [Applying a frame of streaming](#applying-a-frame-of-streaming).
3. **Selection**: number key and wheel steps since the last frame.
4. **Edit** (`edit`): at most one queued edit, see [Editing](#editing).
5. **Mod messages** are printed to stderr, tagged with the mod id.
6. **Render**: `render_frame`, then `stats()`. A `RenderError::DeviceLost` from any renderer
   call (frame, mesh upload, shader pack change) ends in `App::fail`, which writes
   `shader_pack=none` into the settings file at once if a pack is chosen (see
   [Shader packs](#shader-packs)) before the game exits with the error.
7. **Metrics**: the frame is recorded; the HUD is rebuilt every `REFRESH_INTERVAL` (500 ms).
   With `--route` the first frame of each new route second stores the previous second's line
   (`App::route_lines`, printed at exit, see [HUD](#hud)), and the game quits once the route
   time reaches `ROUTE_SECONDS`.

Between frames (`about_to_wait`): without the frame limit the next redraw is requested at once
(`Poll`). With the limit (L key) the loop sleeps until the next frame: `pacing::frame_interval`
is twice the monitor refresh (`FRAMES_PER_REFRESH`), at most `MAX_FRAMES_PER_SECOND` (240),
60 Hz when unknown. A minimized window sleeps until the next event.

Input mode (`input_mode`): Esc opens and closes the menu (and goes back from its settings page); losing the focus opens it; gaining the
focus does not close it. `--background` and `--fly` start in `AwaitingFocus` (no capture, no
menu) until the first focus. Opening the menu forgets held keys. While paused the walking body
stands still and the world keeps drawing.

## Streaming

The unit of full detail is a **column**: all chunks with one `(x, z)`. Of a column only its
**span** is generated and meshed: the chunk layers that can show a face
(`vox_world::column_span`). Below the span everything is solid, above it everything is air.
Far away the unit is a **tile** of level 1 to `MAX_LOD_LEVEL` (7); a tile keeps only its mesh.

### What is wanted (`area`, `lod`, `plan`)

- `area::wanted`: the circle of columns within the view radius, nearest first.
- `lod::select_tiles`: a quadtree over the horizon disc. Root tiles are level 7 (4,096 blocks).
  A tile splits while it is closer than its level's threshold in tiles of its own size, measured
  from the camera snapped to that level's grid (`split_thresholds`): level 1 uses
  `radius * SPLIT_RATIO_PER_RADIUS_CHUNK + SNAP_SLACK_TILES`, each coarser level
  `max(LOD_SPLIT_TILES, threshold below / 2 + PARENT_MARGIN_TILES)`. So from level 2 up every
  ring holds about 231 tiles at any radius (radius 8 at 32,768 blocks: 1,856 leaves). Leaves of level 0 are
  columns; coarser leaves are tiles. Neighbouring leaves differ by at most one level.
- Every layer in `tile_layers_in(level)` of a selected tile is a tile of its own and a job of
  its own (layers under the sea are skipped).
- `Plan` merges both. **Coverage rule:** a column is kept while it is a level-0 leaf, or while
  it is within `radius + UNLOAD_MARGIN` and no selected tile covers it. A tile is kept only
  while it is selected. A plan is built only when the camera enters another column.
- A key the plan no longer keeps is not removed while it covers ground that keys of the new plan
  will draw (`Plan::cover_keys`). See [Swapping levels](#swapping-levels-swap).
- With horizon 0 there are no tiles, only the circle.

### Who does the work (`scheduler`, `tracker`, `workers`, `job`)

- `Tracker<K, V>` (one for columns, one for tiles): queue, in flight, ready, loaded. A key is
  forgotten only when the plan stops keeping it. Results for keys no longer in flight are
  dropped.
- `Scheduler::next_jobs`: sends the nearer of the next column and the next tile, while
  in-flight plus ready is below the cap (`JOBS_PER_WORKER` x workers). Ties go to the column.
- `Scheduler::take_loaded`: hands out at most `MAX_UPLOADS_PER_FRAME` non-empty meshes per
  frame: finished swap groups first, then columns, tiles get the rest. A column or group with
  more meshes than the budget is taken alone. Empty meshes cost nothing and are never uploaded.
- `Workers`: a `std`-only pool, one thread per core minus one (at least one). Each worker keeps
  one scratch `ChunkMesh`. A dead worker is `StreamError::WorkerStopped`, which ends the game.
- `job::build_column`: generates the span (and the same layers of the four side columns once),
  meshes each layer with its neighbours: the span's own chunks above and below, the solid
  bedrock stand-in under the span, air above it. Marked `// HOT PATH`.
- `job::build_tile`: `generate_lod_chunk`, then `build_tile_mesh_into` with the solid stand-in
  below. The cells are dropped on the worker. Marked `// HOT PATH`.

### Swapping levels (`swap`)

When the plan changes, every loaded key it no longer keeps is stale. Each stale key needs every
key of the new plan that draws any of its ground (a column, or all layers of a tile). Stale
keys that share a needed key form one **group** (`swap::groups`). The needed keys of a stale key
come from `Plan::cover_keys_of`, which walks the plan's quadtree down only through nodes that hold
keys (`Plan::branches`), so a stale tile of level 7 costs a few lookups, not one per column of its
16,384.
- A group stays as it is until all its new keys are finished (loaded or waiting for upload).
  Then they are uploaded and the stale keys removed in the same `Changes`, so the ground is
  never bare and never drawn by two levels.
- A group costs the upload budget as one unit.
- Finished keys that wait for their group are not counted against the job cap, or a big group
  would block the jobs it waits for. They are held in CPU memory.
- A stale key whose ground the new plan does not draw (beyond the horizon) is in no group and
  is removed at once.
- A new plan rebuilds the groups from the loaded keys, so a change in the middle of a swap
  is handled as a fresh one.
- Columns under a new tile stay until that tile is uploaded; the removed column list of a
  `Changes` can therefore hold columns of an earlier plan.

### Applying a frame of streaming

`App::stream`, in this order:

1. `ChunkStreamer::update(camera chunk)` returns `Changes`.
2. Meshes of removed columns (every layer) and removed tiles leave the renderer first, so their
   pool ranges are retired before the uploads ask for new ones.
3. `editing::apply_streamed`:
   - removed columns: their span, their `EditedChunks` entries and **every** chunk of the
     column (also chunks an edit created) leave the world;
   - loaded columns: span inserted; each chunk inserted **unless the world already has one at
     that position** (the present chunk wins). Those positions are returned as `kept`.
4. Column meshes are uploaded except for `kept` positions; tile meshes are uploaded. Every
   upload (also a remesh after an edit) goes through `MeshUploader::upload`: the mesh is packed
   into 8-byte quads (`ChunkMesh::pack_quads_into`, into a reused buffer, the `water` quads of the
   mesh appended after them) on the main thread and handed over with its `face_quads` and the
   number of water quads (`Renderer::set_tile_mesh`, decisions 0018 and 0020). A full mesh
   pool (`RenderError::OutOfMeshMemory`) does not end the game: the tile keeps its previous mesh
   (or stays without one) and the first such case prints a warning to stderr; any other upload
   error is fatal.
5. `create_chunks_beside_edits`: for each column that just arrived, in every layer under its
   span where a side neighbour holds an **edited** chunk, the column's own chunk is generated
   and both are remeshed. This closes the wall of a tunnel dug across the border.

### Horizon and fog

- `effective_horizon` takes the smallest of: the `--horizon` request, `lod::max_horizon_for`
  the view radius (mesh budget), and `DepthMode::max_horizon` of the renderer
  (`D24_MAX_HORIZON` = 1024 blocks without a 32-bit float depth buffer, no limit with reversed
  Z).
- `max_horizon_for` bisects in steps of `HORIZON_STEP_BLOCKS` (256) for the largest horizon
  whose `mesh_cost` stays under `MAX_LEAVES` (6000) with a `LEAF_COUNT_SAFETY_PERCENT` (5)
  margin. Every radius the game allows keeps `MAX_HORIZON_BLOCKS`; only the selection's own
  clamp radii above 27 are cut (15,360 blocks at 30).
- `fog`: the end is the farther of `(radius - sqrt 2) * 32` (at least `MIN_FOG_END`, 32 blocks)
  and `horizon - HORIZON_INSET_BLOCKS` (about 22.6). The edge fade covers the last
  `EDGE_FADE_FRACTION` (0.15) before the end. A haze by distance alone, the same at every
  horizon, hides half a colour at `HAZE_HALF_DISTANCE` (6144 blocks): about 7 percent at
  2,048 blocks and 26 percent at 4,096. The colour is `Fog::SKY_COLOR`. The far plane is the fog end plus `FAR_PLANE_MARGIN` (1 block), so the renderer's
  frustum test skips what the fog would hide anyway.
- `eye_fog`, every frame in `update_camera`: when the block at the eye's cell is the liquid,
  the fog keeps its edge fade but takes `UNDERWATER_FOG_COLOR` (`[0.06, 0.20, 0.32]`) and a
  haze half at `UNDERWATER_HAZE_HALF_DISTANCE` (12 blocks); otherwise it is the air fog. The
  renderer clears with the fog colour, so under water the sky is water too. No hysteresis: the
  eye's cell changes exactly at the drawn surface.

### Settings

The Esc menu has three buttons: Resume, Settings, Quit. The settings page has two sliders, a
Shaders button (the shader pack page, see [Shader packs](#shader-packs)) and a Back button:

| Row | Setting | Range | Step |
|---|---|---|---|
| Draw distance | horizon in blocks (`Settings::horizon`) | 0 to the largest horizon `effective_horizon` allows at the current radius and the renderer's depth mode | `HORIZON_STEP_BLOCKS` (256) up to `HORIZON_COARSE_FROM_BLOCKS` (4096), `HORIZON_COARSE_STEP_BLOCKS` (1024) above |
| Full detail | radius in chunks (`Settings::view_radius`) | 0 to `MAX_VIEW_RADIUS` (16) | 1 |

- The horizon slider's top is `effective_horizon(MAX_HORIZON_BLOCKS, radius, depth limit)`:
  32,768, and 1024 (`D24_MAX_HORIZON`) without a 32-bit float depth buffer. `Settings::horizon`
  is the horizon the player wants; the slider shows and the game uses `Settings::shown_horizon`
  (the wanted one lowered to that top), so the wanted horizon comes back on a device or radius
  that allows it. Moving the horizon slider starts from the shown value.
- A slider stops at `min`, then a step at a time, and at `max` (`Slider::coarse` switches to the
  larger step from its value). Every stop is equally wide on the track; the arrow keys move one
  stop from the stop nearest the current value.
- The lower bounds (`MIN_VIEW_RADIUS`, `MIN_HORIZON_BLOCKS`, both 0) live in `cli` and serve
  the command line, the file and the sliders.
- A change applies at once (`App::set_slider`): horizon, fog and far plane are recomputed and
  `ChunkStreamer::set_view` makes the next `update` select the tiles again. What is loaded
  and still wanted stays; the rest leaves as in any plan change. Leaving the settings page or
  losing the focus ends a drag.
- The file `settings.txt` sits next to the executable: `view_radius=N`, `horizon=N`,
  `day_minutes=N` and the shader pack lines (`shader_pack=`, `pack.<effect>=`,
  `pack.option.<name>=`, see [Shader packs](#shader-packs)), one per line. A missing file, a
  missing key or a bad value gives the default (8 chunks, 4096 blocks, 20 minutes, no pack);
  numbers are limited to the ranges the command line accepts. `--view-radius` and
  `--horizon` win over the file for that run (`Options::view_radius_given`,
  `horizon_given`).
- It is written when the settings page is left for the main page (Back, Esc) and at exit,
  only if a slider moved or a shader pack row changed; a write error is a warning. Only the slider that moved is changed in the file
  (`App::stored`), so a value given on the command line is never saved.

### Shader packs

Decision 0021; the author reference is [docs/shader-packs.md](../shader-packs.md).

- **Choice.** `PackSettings::shader_pack` from the settings file (`shader_pack=<id>`, `none`
  by default); a `--pack` shader pack wins for the session and is not saved. An id that is not
  available gives a note and the built-in shaders.
- **Manifest** (`PackManifest::parse`): `format` 1, at most `MAX_MANIFEST_BYTES` (64 KiB),
  a BOM skipped, unknown keys refused. `id` a namespace, not `core` or `none`; `version`
  semver; `api` supported by `SHADER_API_VERSION` (same major, minor up to it), else
  `ManifestError::UnsupportedApi` naming both versions. Effects: unique `[a-z0-9_]+` ids, at
  least one stage, known stage names, every file in the pack's own namespace, known needs
  (`scene_depth`). Options: names `[a-z][a-z0-9_]*` not starting with `gl_`, numbers as
  values, the default among them; `shadow_resolution` and `shadow_distance` values must lie in
  `SHADOW_RESOLUTION_RANGE` (powers of two) and `SHADOW_DISTANCE_RANGE`. When an effect has a
  `shadow` stage and the pack does not declare them, both are added: doubling from the range's
  bottom to its top, defaults `DEFAULT_SHADOW_RESOLUTION` (2048) and `DEFAULT_SHADOW_DISTANCE`
  (128 blocks).
- **Build** (`shader_pack::build`): the switched-on effects (`pack.<effect>=on|off`, else the
  manifest's `default`) in file order, their files read from the pack's folder
  (`packs::read_pack_shader`); an unreadable file skips its effect. Every option is a define of
  its name in capitals with the chosen value (`pack.option.<name>=<value>`, else the default; a
  value the pack does not offer counts as unset).
- **Apply** (`App::apply_shader_pack`, at start and after every change on the page):
  `Renderer::set_shader_pack`; the skipped effects of the build and of the renderer and the
  refused packs become the page's notes, each printed once to stderr as a warning. A renderer
  error other than `DeviceLost` leaves the built-in frame with a note.
- **Page.** The settings page's **Shaders** button opens it: `Shader pack: <id>` (cycles
  `none` and the available packs), `Effect <id>: on|off` per effect (`(skipped)` when it does
  not run), `<option>: <value>` per option, Back, then the notes (yellow, first line of each,
  cut to the window, at most `MAX_NOTE_LINES` 8). Left/Right, a click or Enter change a row
  and apply at once. Only the changed row's key goes into the file (`shader_pack::copy_row`).
- **Pack files.** `read_pack_shader` refuses a shader file larger than `MAX_SHADER_BYTES`
  (256 KiB) and a path that, once links are resolved, leaves the pack folder.
- **Device loss.** `App::fail` (every error path; `is_device_lost` decides) calls
  `forget_pack_after_device_loss`, which writes `shader_pack=none` at once if a pack
  was chosen, so the next start runs the built-in shaders.
- **Sun.** `DayClock` starts at noon (0.5) and advances by the capped frame time; a day is
  `day_minutes` real minutes (the clock keeps the time in `f64` and gives the renderer an `f32`; settings file, default `DEFAULT_DAY_MINUTES` 20, 0 to
  `MAX_DAY_MINUTES` 1440, 0 keeps it noon). `sun_direction`: on the +X horizon at 0.25, highest
  at 0.5, on the -X horizon at 0.75, the path leaning `SUN_PATH_TILT` (0.35 rad) towards +Z.
  `Renderer::set_sun` every frame with the camera.

### Streaming constants

| Constant | Value | Where |
|---|---|---|
| `DEFAULT_VIEW_RADIUS` | 8 chunks | `cli` |
| `MAX_VIEW_RADIUS` | 16 chunks | `cli` |
| `DEFAULT_HORIZON_BLOCKS` | 4096 | `streaming::lod` |
| `MAX_HORIZON_BLOCKS` | 32768 | `streaming::lod` |
| `MAX_LEAVES` | 6000 meshes | `streaming::lod` |
| `RENDERER_MAX_MESHES` | 8,192 (equal to the renderer's `MAX_MESHES`); the old and new plan of a swap together measured 7,506 | `streaming::lod` |
| `HORIZON_STEP_BLOCKS` | 256 | `streaming::lod` |
| `HORIZON_COARSE_FROM_BLOCKS` / `HORIZON_COARSE_STEP_BLOCKS` | 4096 / 1024 | `settings` |
| `SPLIT_RATIO_PER_RADIUS_CHUNK` | 0.5 (level 1) | `streaming::lod` |
| `LOD_SPLIT_TILES` | 4.375 tiles (levels 2 and up) | `streaming::lod` |
| `PARENT_MARGIN_TILES` | 1.0 tile | `streaming::lod` |
| `SNAP_SLACK_TILES` | 0.375 | `streaming::lod` |
| `MIN_BALANCED_RADIUS` / `MAX_VIEW_RADIUS_CHUNKS` | 0 / 30 (selection clamp) | `streaming::lod` |
| `UNLOAD_MARGIN` | 1 chunk | `streaming::area` |
| `JOBS_PER_WORKER` | 2 | `streaming` |
| `MAX_UPLOADS_PER_FRAME` | 16 meshes | `streaming` |
| `EDGE_FADE_FRACTION` | 0.15 | `view_distance` |
| `HAZE_HALF_DISTANCE` | 6144 blocks | `view_distance` |
| `FAR_PLANE_MARGIN` | 1.0 block | `view_distance` |

## Editing

The left button queues a break, F queues a place. `Controls::take_edit` hands out one per frame,
break before place. The ray is cast only when an edit is queued.

1. **Ray**: from the eye along the look direction, up to `REACH` (6 blocks), through
   `editing::ray_sees`: the world's block; air in a missing chunk **above** a loaded column's
   span; the liquid counts as air (dig and build under water); anything else (below a span, an
   unloaded column) ends the ray without a hit.
2. **Plan** (`editing::plan`):
   - Break writes air into the hit block, unless it is in the bedrock row
     (`is_protected`: `y == WORLD_FLOOR_Y`, -512). A refused break does nothing at all.
   - Place writes the selected block into the cell in front of the hit face, unless the cell is
     outside the world height (`contains_block_y`), overlaps the player's box, or the ray
     started inside a block.
3. **Player write** (`player_edit`): `create_chunks_for_edit` first generates the missing
   chunks the edit touches, only inside the world's layers and only in loaded columns. If the
   cell already held the block, nothing happens and no event is sent. Otherwise the chunk is
   recorded in `EditedChunks` and the changed chunks (up to `MAX_CHANGED_CHUNKS`, 4) go into
   `StaleChunks`.
4. **Mods**: `ModHost::block_event` with `BlockBroken` (the old block) or `BlockPlaced` (the new
   block). Every handler sees the world after the player's write.
5. **Mod writes** (`apply_mod_edits`), in order: a protected cell or a no-op write is skipped;
   missing chunks are created as for the player; a write outside loaded columns is skipped.
   Mod writes send no events.
6. **Remesh**: every stale chunk once, with `streaming::remesh`. A missing neighbour is the solid
   stand-in under a loaded span, air above it, and generated only in an unloaded column. An
   empty mesh removes the chunk from the renderer.
7. An edit that created chunks prints `Edit: N chunks created, M remeshed in X ms`.

Edits are not saved. An unloaded column drops its chunks, edits included; it is generated again
when it returns.

## Physics

`Body` is an axis-aligned box: `PLAYER_WIDTH` 0.6, `PLAYER_HEIGHT` 1.8, eye
`EYE_BELOW_TOP` 0.2 under the top. It moves one axis at a time (Y, then X, then Z) with an exact
sweep, stops `SKIN` (0.001) short of a solid block and slides along walls. A frame is split into
sub-steps of at most 1/60 s.

What `is_solid` says, in this order:
- below `WORLD_FLOOR_Y`: solid;
- a column that is not loaded: solid at every height (the edge of the loaded area is a wall);
- at or above `WORLD_CEILING_Y` (512): air;
- a loaded block: solid unless air or the liquid;
- a missing chunk in a loaded column: solid at or below the span's top layer, air above.

| Constant | Value |
|---|---|
| `GRAVITY` | 32 blocks/s^2 |
| `JUMP_SPEED` | 9 blocks/s (peak about 1.2 blocks) |
| `WALK_SPEED` | 5 blocks/s |
| `TERMINAL_VELOCITY` | 50 blocks/s |
| `LIQUID_FALL_SPEED` | 3 blocks/s |
| `SWIM_SPEED` | 4 blocks/s |
| `LIQUID_WALK_FACTOR` | 0.6 |

Liquid (`base:water`): not solid. In it the body sinks at most `LIQUID_FALL_SPEED`, walks at
`WALK_SPEED * LIQUID_WALK_FACTOR`, and Space swims up; with the head out of the water Space is a
full jump, so the player can climb onto a bank. G switches to walking only when the box is free
of solid blocks; flying is always allowed.

## Command line

| Option | Effect |
|---|---|
| `--background` | open the window without taking the focus; start in `AwaitingFocus` |
| `--view-radius N` | full-detail radius in chunks, 0 to `MAX_VIEW_RADIUS` (16), default 8; wins over the settings file |
| `--horizon BLOCKS` | tile horizon, 0 to `MAX_HORIZON_BLOCKS` (32768), default 4096; 0 means no tiles; may be lowered at start; wins over the settings file |
| `--fly SECONDS` | fly sideways at `FLY_SPEED` (160 blocks/s), then quit |
| `--route` | fly the fixed benchmark route (see [One frame](#one-frame)), print a line per second, then quit; not with `--fly` |
| `--pack DIR` | layer a pack over the mods' assets; repeatable, a later one wins. With a `pack.json` in `DIR` it is a shader pack instead: the last one runs this session, over the settings |
| `--mods DIR` | load mods from DIR instead of `mods/`; repeatable; a mod id may appear in one folder only |
| `-h`, `--help` | print the usage |

`--pack` and `--mods` refuse an empty value or one starting with `--`.

## Controls

| Input | Playing | Menu open |
|---|---|---|
| W A S D | move | W/S select up/down |
| Space | fly up; walking: jump, swim up | - |
| Shift (either) | fly down; walking: nothing | - |
| Mouse motion | look (`LOOK_SENSITIVITY` 0.0025 rad/px) | hover selects a button |
| Left button | break (not the click that focused the window) | use the button under the cursor |
| F | place the selected block | - |
| 1-9, Numpad 1-9 | select placeable block 1 to 9 (ignored with Ctrl, Alt, Shift or Super held) | - |
| Wheel | cycle placeable blocks, wheel down is forward | - |
| G | toggle walking | - |
| L | toggle the frame limit | - |
| F3 | show or hide the metrics panel | - |
| Left / Right, A / D | - | settings page: move the selected slider one step; shader pack page: previous / next value of the selected row |
| Esc | open the menu | settings and shader pack pages: back; main page: close the menu |
| Up / Down, Enter | - | select, use the button or row (Enter on Back goes back) |
| Left button held | - | settings page: grab a slider and drag it; the value follows the cursor |

The right button has no use.

## HUD

The panel (top left, F3 hides it) is refreshed every 500 ms over the last 10 s of frames
(`LIVE_WINDOW`). The crosshair shows while playing; the menu replaces it while paused.

| Line | Meaning |
|---|---|
| `FPS` | frames divided by the time they took (`measuring...` before the first frame) |
| `1% low`, `0.1% low` | FPS over the slowest 1% and 0.1% of frames (at least one frame) |
| `Frame` | average and worst interval between frames |
| `Work` | average and worst time spent producing a frame, GPU wait included |
| `GPU` | average GPU time, an upper bound (`<=`), or `n/a` |
| `Passes` | GPU time of the chunk pass, the water pass and the overlay in the latest measured frame (not averaged), or `n/a` |
| `Drawn` | meshes drawn and triangles in the last frame |
| `Columns` | columns loaded and still queued |
| `Tiles` | tiles loaded and still queued |
| `Limit` | frame limit on or off |
| `Keys`, `Edit` | key reminders |
| `Place` | the selected block (name without `mod:`) |

Console: with `--route`, one line per route second, all printed at exit before the run summary
(a write to a redirected standard output blocked a frame for 76-242 ms every few seconds, which
the route measured as its own stalls): FPS, average frame interval and the
second's worst one, average `work`, average renderer recording time
(`RenderStats::cpu_record_time`), average GPU time with its parts in frame order: shadow, chunks, water, sky, additive, post,
overlay (over the frames that had one; the pack passes are about 0 without a pack), and the meshes and triangles of the second's last frame. The first
time nothing is queued, one line gives the fill time, mesh count and memory (the packed-quad
payload, `job::mesh_bytes`: 8 bytes per quad, water quads included),
average job and upload times and the worker count. At exit the run summary adds triangles per
tile level, the horizon, loaded counts, mesh memory and how often columns or tiles were waiting
after the first fill.

## Performance mechanisms

- Generation and meshing run on worker threads; the main thread only uploads.
- Only the span of a column is generated, stored and meshed.
- Far terrain is LOD tiles; the selection is capped by a mesh budget (`MAX_LEAVES`).
- Jobs go nearest first; uploads are capped per frame; removals come before uploads.
- Hysteresis (`UNLOAD_MARGIN`) stops rows from reloading at every chunk border.
- Plans are rebuilt only when the camera changes column.
- Workers reuse one scratch mesh; only the final exact-size copy is allocated.
- Edits remesh each changed chunk once; `remesh` uses spans instead of generating neighbours.
- `ModHost::block_event` costs nothing when no mod handles the event.
- The far plane sits just past the fog end, so the renderer culls what fog hides.
- The block ray is cast only when an edit was asked for.

## Limits

- Edits are not saved.
- A column that a tile now covers keeps its blocks, edits included, until that tile is
  uploaded, then leaves with them.
- The run summary and the route line have no "uncovered" count yet; the swap rule is checked by
  `scheduler` unit tests (no bare ground, no double cover at any frame of a walk).
- A mesh built next to an unloaded column does not know later writes there: a seam can show at
  the edge of the loaded area.
- The built-in pack and mods folder are found from the source tree at build time
  (`WORKSPACE_ROOT`); a copied executable does not find them.
- Physics keeps sub-block precision to about 4000 blocks from the origin (`SKIN`).

## Tests

- Unit tests in every pure module; streaming tests run real workers on a small radius
  (`streaming::test_blocks::SEED` = 273).
- `startup` and `content` tests use fixtures in `tests/fixtures/` (`mods/ruby`, `missing/lonely`,
  `cycle/ping`, `cycle/pong`).
- `tests/startup_errors.rs` runs the built binary with a missing dependency and checks it exits
  with an error before a window opens.
- `shader_pack`, `day_cycle` and `packs` tests cover the manifest rules, the build, the
  settings lines, the page rows and discovery with temporary pack folders.
- No test opens a window.

Why it is built this way: decisions 0010 (streaming), 0011 (editing), 0012 (physics),
0013 (packs and content), 0014 (mods), 0015 (deep world, LOD, fog), 0016 (input and menu),
0017 (landscape and water), 0019 (far horizon, fog), 0021 (shader packs) in [`docs/decisions/`](../decisions/).
