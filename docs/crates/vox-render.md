# vox-render

The rendering layer. This page describes the crate as the code is today. The Vulkan
internals (object ownership, synchronisation, memory, texture upload) are on
[vox-render-vulkan.md](vox-render-vulkan.md).

## 1. Purpose and layering

- `vox-render` is the **only crate that touches Vulkan** (through `ash` and `ash-window`).
  No Vulkan or naga type appears in its public API. `RenderError` wraps backend errors as
  `RenderError::Backend(Box<dyn Error>)`.
- The rest of the game talks to it through the `Renderer` trait and the
  `create_renderer` function. A fallback backend would be a second `Renderer`.
- It takes plain data only:

| Input | Type | Comes from |
|---|---|---|
| Tile meshes | packed quads `&[vox_world::ChunkQuad]` plus `face_quads` and `water_quads` with a `vox_world::TilePos` | the mesher in `vox-world` (`ChunkMesh::pack_quads_into`, called by the game) |
| Camera | `CameraView { view_projection, position }` | the game |
| Fog | `Fog { start, end, haze_half_distance, color }` | the game |
| Overlay | `&[OverlayRect]` | the game (HUD, menus, text as rectangles) |
| Block textures | `TextureLayers { size, layer_count, pixels }` | the game, from resource packs |
| Shaders | `ShaderSources` (GLSL text plus a name per stage) | the game, from resource packs |
| Shader pack | `ShaderPack { id, effects, defines, shadow_resolution, shadow_distance }` (section 7) | the game, from a pack's `pack.json` and settings |
| Sun | `Sun { direction, time_of_day }` | the game's day clock |

- The renderer reads no files. The game resolves shaders and textures through its packs
  (`core:shaders/chunk.vert` and so on) and hands over text and pixels.
- Dependencies: `ash`, `ash-window`, `glam` (matrix inverse and the sun's shadow matrix),
  `naga` (`glsl-in`, `spv-out`), `raw-window-handle`, `vox-world`.
- `unsafe` is denied in the workspace and allowed only in `src/vulkan/`. Everything outside
  that folder is pure and unit tested without a GPU: `frustum.rs`, `face_culling.rs`,
  `tile_box.rs`, `view.rs`, `chunk_push.rs`, `draw_list.rs`, `pool_allocator.rs`,
  `depth_mode.rs`, `texture.rs`, `mipmap.rs`, `overlay.rs`, `stats.rs`, `shader_pack.rs`,
  `pack_plan.rs`, `frame_uniform.rs`, `interface/`, `shader/`.

## 2. The `Renderer` trait

Created by `create_renderer(window: Arc<W>, width, height, &ShaderSources)`. It picks a GPU,
compiles and checks all five shaders once, and returns `Box<dyn Renderer>`. It starts without a
shader pack. Errors: Vulkan
missing, `RenderError::NoSuitableGpu` (no GPU presents to the window with the device extensions
`VK_KHR_swapchain` and `VK_KHR_storage_buffer_storage_class`), `RenderError::Unsupported`, or
`RenderError::Shader`
naming the shader by `ShaderSource::name`. The renderer keeps the `Arc` so the window
outlives the surface.

| Method | Contract |
|---|---|
| `resize(width, height)` | Physical pixels. Only records the size; the swapchain is rebuilt on the next frame. A zero side pauses drawing. |
| `render_frame()` | Draws and presents one frame (section 3). **Waits** on the fence of the frame slot it reuses, so the CPU is at most `FRAMES_IN_FLIGHT` (2) frames ahead. A swapchain rebuild waits for the device to go idle. Returns `Ok` without drawing while minimized, while the window is larger than the GPU can draw into, while the swapchain cannot be rebuilt, or when the image is out of date. **Any error is final: drop the renderer.** A lost GPU is `RenderError::DeviceLost`, so the game can reset the shader pack before it exits. Dropping waits for the GPU and is always safe. |
| `device_name()` | The GPU name, or `"unknown GPU"` if the driver reports invalid text. |
| `set_tile_mesh(tile, &quads, face_quads, water_quads)` | Adds or replaces the mesh of a chunk (`TilePos::chunk(pos)`, level 0) or a level-of-detail tile, given as packed 8-byte quads (`ChunkQuad`) grouped by face in `Face::ALL` order, `face_quads[i]` of each, then `water_quads` water quads (decision 0020; the game passes 0 until the mesher writes them). Cells count **cells** of the tile, `0..=32` per axis at the corners; a cell is `vox_world::cell_extent(level)` blocks per axis (the axes may differ). No quads removes the entry. Copies the quads on the calling thread into a free range of the mesh pool (section 4); the replaced range returns to the pool a few frames later. Waits for the GPU only when the pool is full (then it waits for idle, returns every retired range and tries once more). Errors: `RenderError::InvalidMesh` (`face_quads` plus `water_quads` not adding up to the quads, more than `MAX_MESH_QUADS` = 98,304 quads), `RenderError::OutOfMeshMemory` (no free range even after the wait, or a new tile beyond `MAX_MESHES` = 8,192), or a backend error from the wait. **On error the previous mesh is kept.** |
| `remove_tile_mesh(tile)` | Removes the mesh if there is one and retires its pool range. Never waits, no driver call. |
| `set_camera(&CameraView)` | `view_projection` is column-major (`glam::Mat4::to_cols_array_2d()`), **without translation** (camera at the origin), mapping to Vulkan clip space (Y down, depth 0..1) with the depth direction `depth_mode()` reports. `position` is the eye in blocks (`f32`). Default: identity at the origin. |
| `set_fog(Fog)` | Faces fade into `Fog::color` with the radial distance, and the frame is cleared with it: a haze, half at `haze_half_distance` blocks, plus an edge fade between `start` and `end`. The edge fade is off unless `Fog::is_enabled` (finite, `end > start`, finite inverse span); the haze is off unless `haze_half_distance` is positive with a finite, non-zero `1 / haze_half_distance^2`. `Fog::amount(distance)` gives the fraction the built-in shader fogs. Default `Fog::OFF` (no fog, colour `Fog::SKY_COLOR` = `[0.53, 0.81, 0.92]`). Only stores the value, so the game sets it every frame. The overlay is never fogged. |
| `depth_mode()` | `DepthMode::Reversed` or `DepthMode::Standard`, fixed for the renderer's life. The game builds its projection to match and keeps its horizon within `DepthMode::max_horizon()`. |
| `set_overlay(&[OverlayRect])` | Replaces the overlay. Window pixels from the top-left, drawn in slice order, blended by alpha, re-mapped every frame to the current size. Rectangles with width or height `<= 0` are skipped; an empty slice (or nothing with area) removes the overlay. Never waits. Errors: `RenderError::InvalidOverlay` (a non-finite coordinate or size, more than `u32::MAX / 6` rectangles, out of memory) or a backend error. **The previous overlay is kept on error.** |
| `set_block_textures(&TextureLayers)` | Replaces the texture array. RGBA8, square power-of-two layers, base level only; the renderer builds the mips. **Waits for the GPU twice**: for its own upload fence, then for device idle before the swap. Meant for startup and pack reloads. Errors: `RenderError::InvalidTextures` (size not a power of two or above `TextureLayers::MAX_SIZE` = 256, layers 0 or above `TextureLayers::MAX_LAYERS` = 256 or the device limit, wrong pixel length, mip chain out of memory) before any GPU allocation; or a backend error. **The previous textures stay bound on error.** Until first called, a 2x2 magenta and black checker (`MISSING_SIZE`) is bound. |
| `set_shader_pack(Option<&ShaderPack>)` | Makes the pack active (`None`: the built-in frame). Compiles and checks every stage first (section 7); an effect that cannot run is skipped and returned as a `SkippedEffect { effect, reason }`, its stages keep the built-in shaders. Then **waits for device idle**, drops the old pack's objects and builds the new ones; rebuilds the swapchain if the depth image must start or stop being sampleable. With no effect left nothing is allocated. Errors: a backend error from the wait (nothing changed) or from creating the pack's objects (no pack is active then, the built-in frame keeps working). |
| `set_sun(Sun)` | Stores the sun for `Frame::sun` and the shadow pass. `direction` is normalized, a zero or non-finite one counts as straight up; default `Sun::NOON` (`[0, 1, 0]`, 0.5). Cheap. |
| `stats()` | A copy of `RenderStats` (section 5). Cheap. |

Coordinates and units in one place: quad cells in cells; tile origins and camera position
in blocks; overlay in window pixels; fog in blocks from the camera; texture size in pixels.

## 3. Frame anatomy

`VulkanRenderer::render_frame` in `src/vulkan/renderer.rs`:

1. Return if the window size is zero. If `needs_recreate`, rebuild the swapchain (device wait
   idle, free all retired buffers, recreate the per-image semaphores and the pack's screen
   targets); return if the surface has no area yet or is larger than the GPU can draw into
   (`Gpu::max_screen_extent`: the smaller of the 2D image and framebuffer limits; the window
   keeps its last picture until it shrinks).
2. Take the current slot (`submitted % FRAMES_IN_FLIGHT`) and wait on its fence
   (`NO_TIMEOUT`).
3. Read the GPU time of the frame that last used this slot, if it was measured.
4. Free retired overlay buffers and return retired mesh pool ranges that no unfinished frame
   can read (`retired::completed_after_wait`), once per frame however many meshes changed.
5. Acquire a swapchain image. `ERROR_OUT_OF_DATE_KHR` sets `needs_recreate` and returns `Ok`.
6. With a pack: the sun's matrix (if a shadow stage runs) and the `Frame` block are computed
   and written into the slot's `Frame` buffer (section 7). `build_draws` (below) fills the
   `DrawList`, `DrawBuffers::write` copies its entries and commands into the slot's draw buffer,
   then `record_frame`. The time from the sun's matrix to the end of the command buffer is
   `RenderStats::cpu_record_time`.
7. Submit: reset the fence right before `vkQueueSubmit`, wait on `image_available` at
   `COLOR_ATTACHMENT_OUTPUT`, signal the image's `render_finished` semaphore.
8. `Frames::advance` (frame counter +1, slot flagged as measured).
9. Present. Suboptimal or out of date sets `needs_recreate` for the next frame.

`build_draws`, for every mesh in the `HashMap<TilePos, GpuMesh>` (no particular order; only
the water draws are sorted):
- **Camera-relative placement** (`tile_box::placement`): the tile origin minus the camera
  position, computed in `f64` and rounded once to `f32` (`CameraView::relative`). The box
  spans the whole tile on X and Z (`CHUNK_SIZE` cells times the cell size of that axis,
  `cell_extent`; a far tile has cells of `[2^k, 2, 2^k]`) and on Y only the
  mesh's lowest to highest corner (`MeshHeight`, taken at upload from `ChunkQuad::corners`).
- **Frustum test** (`Frustum::may_see_box`): six planes extracted from the matrix
  (Gribb-Hartmann), the far plane included; a non-finite plane never culls.
- **Per-direction culling** (`face_culling::visible_ranges`): the mesh's quads are grouped by
  face in `Face::ALL` order (`FaceGroups`, in quads). A direction is skipped when the whole box
  lies behind its face planes (e.g. `+X` faces when `min.x > 0`). Neighbouring groups merge, so
  a mesh needs at most `MAX_DRAWS_PER_MESH` (3) quad ranges. A mesh with no visible direction
  and no water gets no draw and is not counted.
- **Water** (decision 0020): a mesh in view with water quads adds one water draw of all of them
  (no per-direction culling), collected apart (`DrawList::push_water`) with the squared distance
  of its box centre (`Placement::distance_squared`). After the loop `DrawList::append_water`
  sorts them far to near (in place, `sort_unstable_by` with `total_cmp`) and lists them after
  every opaque draw. Within a mesh there is no sorting.
- **Shadow draws** (only while a pack's shadow stage runs, decision 0021, point 6): after the
  water, one draw of all opaque quads of every chunk (level 0; tiles cast no shadows) whose box
  the sun's frustum may see (`Frustum::may_see_box` with the sun's matrix). `MAX_DRAWS`
  counts one per mesh (`SHADOW_DRAWS_PER_MESH`), so the list never fills.
- Each range becomes one `DrawCommand` (`indexCount` = 6 per quad, `firstIndex` 0,
  `vertexOffset` = 4 x the range's first quad in the pool, `instanceCount` 1, `firstInstance` =
  the draw's number) and one 32-byte entry: an `origin` `vec4` (relative to the camera, `w` 0)
  and a `cell` `vec4` (the cell size per axis in blocks, `w` 0).

`record_frame`, the fixed pass order of decision 0021 (the steps a pack adds are marked):

1. Begin the command buffer; if the slot has a query pool, reset it and write the start
   timestamp (`TOP_OF_PIPE`).
2. *Pack with a shadow stage:* the shadow pass (`record_shadow_pass`): clear the shadow map to
   1.0, viewport and scissor of the map's side, the shadow commands with the shadow pipeline
   (`record_meshes`). Then the shadow-end timestamp, written whether or not the pass ran, as
   every pass timestamp below.
3. Begin the main render pass, into the swapchain image, or into the scene image when the
   pack has post passes: clear colour to the fog colour with alpha 1 (`Fog::color_values`), depth to
   `DepthMode::far_depth()` (1.0 standard, 0.0 reversed). Set the dynamic viewport (depth
   `0..MAX_DEPTH`) and scissor to the full image.
4. If there are opaque commands (`record_meshes`): bind the chunk pipeline (the pack's if it
   replaces it), the slot's chunk set at `RESOURCE_SET` (0) and for a pack pipeline set 1
   right after it, the shared index buffer (`UINT32`), push the whole
   96-byte block (`frame_bytes`), then draw by the device's `DrawPath`:
   - `MultiDrawIndirect` (the device has `multiDrawIndirect` and
     `drawIndirectFirstInstance`): **one** `vkCmdDrawIndexedIndirect` over the opaque commands
     in the slot's draw buffer (stride `DRAW_COMMAND_BYTES` = 20).
   - `DirectLoop` (either feature missing): one `vkCmdDrawIndexed` per command with the same
     values; direct draws honour `firstInstance` without any feature.
5. Write the chunk-pass end timestamp (`BOTTOM_OF_PIPE`, inside the pass).
6. If there are water commands, `record_meshes` again with the water pipeline (the pack's if it
   replaces it): the same binds and push, then one indirect call from the first water command
   on (or a direct loop). Write the water-pass end timestamp.
7. *Pack with a sky:* bind the sky pipeline and set 1, draw the fullscreen triangle (3
   vertices). Sky-end timestamp.
8. *Pack with additive quads:* bind the additive pipeline and set 1, draw 6 vertices times
   `additive_instances` instances without buffers. Additive-end timestamp.
9. Without post passes: the post-end timestamp, the overlay if any (bind the overlay pipeline,
   push the image size, 8 bytes, `window_size_bytes`, one non-indexed draw of all rectangles),
   end the pass (it moves the image to the present layout).
   *With post passes:* end the main pass (scene image and depth to the shader-read layouts),
   then per post pass a colour-only render pass into the next ping-pong image (the last one
   into the swapchain image): bind its pipeline and its set 1, draw the fullscreen triangle. In
   the last one, after the draw, the post-end timestamp and the overlay (an overlay pipeline
   built for the post pass).
10. Write the end timestamp (`BOTTOM_OF_PIPE`), end the command buffer.

**Water pipeline** (`Pipeline::water`): `chunk.vert` with `water.frag`, the chunk pipeline's
interface, set layout and push block; depth test with the mode's compare but **no depth
write**, cull `NONE` (the surface is seen from below), the overlay's non-premultiplied "over"
blend. Without a blendable swapchain format it is opaque, as the overlay is.

**Chunk push constants** (`src/interface/chunk.rs`, one range for vertex and fragment, the same
values for every draw of a frame, pushed after each mesh pipeline bind):

| Bytes | Constant | GLSL | Content |
|---|---|---|---|
| 0..64 | (offset 0) | `mat4` | view-projection without translation, column-major |
| 64..80 | `FOG_OFFSET` | `vec4` | edge start, end, `1 / (end - start)` (all three zero when the edge fade is off), `1 / haze_half_distance^2` (zero for no haze) |
| 80..96 | `FOG_COLOR_OFFSET` | `vec4` | fog colour, alpha 1 (`Fog::color_values`, the same value as the clear colour) |

`PUSH_CONSTANT_SIZE` = 96, within `GUARANTEED_PUSH_CONSTANT_SIZE` = 128 (checked at compile
time). The per-draw origin and cell size live in the draws storage buffer (binding 3), not in push
constants. The overlay range is 8 bytes (`vec2` image size), vertex stage only.

**Fog.** The built-in `chunk.frag` computes, with `distance = length(v_offset)` (radial):
- the edge: `t = clamp((distance - fog.x) * fog.z, 0, 1)`, then `edge = t * t * (3 - 2t)`
  (smoothstep);
- the haze: `haze = 1 - exp2(-distance * distance * fog.w)`;
- the amount `1 - (1 - haze) * (1 - edge)`, mixed towards `fog_color`.

With the edge fade off `fog.z` is 0 and without haze `fog.w` is 0, so each part is 0 without
a branch. Because the fog colour equals the clear colour, a fully fogged face looks like the
background.

**Water look.** `chunk.vert` writes `v_water_depth` (location 4, `flat float`): the depth
cells in word 1 bits 16..22 of the quad times `cell.y`, in blocks (0 for opaque quads; 63
cells means "deep"). The built-in `water.frag`:
- `path = depth / max(|v_offset.y| / length(v_offset), MIN_SINE)`, the light path through a
  flat-bottomed column at the view angle;
- alpha `max(SURFACE_ALPHA, 1 - exp2(-path / WATER_HALF_PATH))` from above, `UNDERSIDE_ALPHA`
  from below (`!gl_FrontFacing`);
- colour: the texture times the face shade, fogged with the same `fog_amount` as
  `chunk.frag`; the alpha is not fogged.

| Constant | Value | Meaning |
|---|---|---|
| `SURFACE_ALPHA` | 0.45 | least alpha from above, so the shallowest water shows |
| `WATER_HALF_PATH` | 4 blocks | path that hides half of what lies behind |
| `MIN_SINE` | 0.05 | least sine of the view angle, a finite path at grazing views |
| `UNDERSIDE_ALPHA` | 0.5 | alpha seen from below |

A "deep" chunk quad (63 blocks) gives alpha 0.99998, opaque in 8-bit colour.

**Depth mode.** At startup the first depth format from `D32_SFLOAT`, `X8_D24_UNORM_PACK32`,
`D24_UNORM_S8_UINT` that supports depth attachments is chosen (`DEPTH_CANDIDATES`).
`D32_SFLOAT` gives **reversed Z**: near 1, far 0, clear 0, compare `GREATER`, no horizon
limit. The 24-bit formats give **standard** depth: near 0, far 1, clear 1, compare `LESS`,
horizon capped at `D24_MAX_HORIZON` = 1024 blocks (depth step under one block with near 0.1).
The frustum extraction works unchanged for both.

**Per-frame resources and synchronisation** (details in the Vulkan page):
- `FRAMES_IN_FLIGHT` = 2 slots, each with a command buffer, an `image_available` semaphore,
  an `in_flight` fence (created signaled) and, if the queue writes timestamps, a query pool
  of `TIMESTAMPS_PER_FRAME` (8) queries. One `render_finished` semaphore per swapchain image.
- **Retirement:** a replaced or removed mesh's pool range goes to the pool's
  `Retired<PoolRange>`, a replaced overlay buffer to `Retired<Buffer>`, each stamped with the
  number of frames submitted so far, and is released once that many frames are proven
  finished. Proof comes from the slot fence wait in `render_frame` (once per frame) and from
  any device wait idle; overlay retires also poll the slot fences without waiting.

## 4. Resources

**Meshes and GPU memory (decision 0018).** Every mesh lives in **one mesh pool**: a
host-visible, host-coherent `STORAGE_BUFFER` of `MESH_POOL_BYTES` = 128 MiB (the guaranteed
`maxStorageBufferRange`; the largest settings measured 32.5 MiB of payload, up to twice that in
buddy blocks), mapped for its
whole life. A device that reports a smaller `maxStorageBufferRange` (against the spec) gets a
pool shrunk to that limit in whole `MAX_BLOCK_QUADS` blocks (`pool_quads_for_limit`) and a
warning; not even one block fitting is `RenderError::OutOfMeshMemory` at creation. A mesh is a range of 8-byte packed quads in it (`ChunkQuad`: cell x, y, z, width - 1,
height - 1, face; texture layer; water depth; see `interface/chunk.rs`), the water quads after
the face groups, so the meshes at the maximum
settings (radius 16, horizon 32,768) take 31 to 33 MiB (measured). The vertex shader has no vertex inputs: it reads the quad with
`gl_VertexIndex >> 2` and the corner with `& 3`. Next to the pool: one **shared index buffer**
of `4q + {0, 1, 2, 0, 2, 3}` for `MAX_MESH_QUADS` = 98,304 quads (2.25 MiB, built once), and
per frame slot one **draw buffer** (`DrawBuffers`) holding `MAX_DRAWS` = 40,960 entries (32
bytes each, the shader's `Draws` buffer) and then as many indirect commands (20 bytes each),
about 2.0 MiB. `MAX_DRAWS` is `MAX_MESHES` times five: three opaque draws, one water draw and
one shadow draw per mesh, so the list never fills. Mesh memory is 4 allocations however many meshes exist (pool, index buffer, two
draw buffers), against about 3,080 with a buffer per mesh. The overlay is still one buffer per
batch. The depth image and the texture array have their own device-local allocations.

**Mesh pool allocator.** `pool_allocator.rs` is a buddy allocator over quad ranges, with no
graphics API. `PoolAllocator::allocate(quads)` returns a `PoolRange` (first quad, block size)
or `None` when the count is above `MAX_BLOCK_QUADS` or no free block is large enough;
`free(range)` merges the block with its free buddies and panics on a range that is not live.
Blocks are powers of two from `MIN_BLOCK_QUADS` = 32 to `MAX_BLOCK_QUADS` = 131,072 quads;
`MESH_POOL_QUADS` = 16 M quads. Free lists are linked through a per-slot array (one slot per 32
quads), so both calls are O(log n) with no allocation: about 9 ns per allocation and 16 ns per
free in release on the development machine (`pool_timing`, an ignored test). The pool is never
grown or defragmented; a mesh that finds no range is `RenderError::OutOfMeshMemory`.

**Block textures.** One `R8G8B8A8_UNORM` 2D array image, one layer per texture, device-local.
`MipChain::build` makes the full chain on the CPU (2x2 box filter, rounded half up, layers never
mixed, no premultiplied alpha, gamma-space averaging), `log2(size) + 1` levels. The sampler:
`NEAREST` within a level, `LINEAR` between levels, `REPEAT` on all axes, no anisotropy,
`max_lod` unclamped. Texture coordinates are not stored: `chunk.vert` derives them from the
position in blocks (`FACE_U`, `FACE_V`), so a texture repeats once per block at every level.

**Shaders.** GLSL 450 (Vulkan style) is compiled at startup with naga: parse, validate
(`ValidationFlags::all()`, only `Capabilities::IMMEDIATES`), check against the pipeline's
`PipelineInterface`, check the link between stages, write SPIR-V 1.0 with Y not flipped and
`BoundsCheckPolicy::Restrict` for indices, buffers, image loads and binding arrays (the device
has no `robustBufferAccess`). The same `PipelineInterface` builds the Vulkan vertex input,
push-constant range and descriptor set layout, so shader check and pipeline cannot drift.

What a shader pack may declare (anything else is a `RenderError::Shader` at startup):

| | Chunk and water pipelines | Overlay pipeline |
|---|---|---|
| Vertex inputs | none | location 0 `vec2` (pixels); location 1 `vec4` (colour, unorm) |
| Vertex built-ins | `gl_VertexIndex`, `gl_InstanceIndex` only | same |
| Push constants | at most 96 bytes, vertex and fragment | at most 8 bytes, vertex only |
| Descriptors | set 0: binding 0 `texture2DArray` and binding 1 `sampler` (fragment); binding 2 `readonly buffer` (the quads) and binding 3 `readonly buffer` (the per-draw entries, `struct Draw { vec4 origin; vec4 cell; }`) (vertex); any subset | none |
| Fragment inputs | each must be a vertex output at the same location with the same scalar or vector type; `chunk.vert` is linked with both `chunk.frag` and `water.frag`, so it must write `v_water_depth` (location 4) for the built-in `water.frag` | same |
| Not checked | interpolation qualifiers, fragment outputs | same |

Unused declarations count: a declared but unused resource that is not in the table is
rejected. A storage buffer must be `readonly` (vertex-stage writes need an optional feature)
and its block exactly one runtime-sized array (`T name[];`): indices into it are clamped to the
bound range, while a fixed-size array or another member could reach past it. The element type
is not compared. naga writes storage buffers in the SPIR-V `StorageBuffer` class, which is why the
renderer requires `VK_KHR_storage_buffer_storage_class` (pinned by a shader test). naga
rejects a combined `sampler2DArray` uniform; sample with
`texture(sampler2DArray(block_textures, block_sampler), vec3(uv, layer))`. A pack written for
the old 6-byte vertex fails with "the pipeline has no vertex inputs".

Rules the checker cannot enforce but culling relies on: a chunk vertex shader must place
vertices at `origin.xyz + corner * cell.xyz` without moving them out of the tile box, and must
not rotate or tilt faces. Otherwise frustum or per-direction culling drops visible geometry.
A shader test unpacks every quad of real chunk meshes with the built-in `chunk.vert`'s
arithmetic and tables and checks the corners, faces, layers and winding of the old vertices.
The swapchain prefers `B8G8R8A8_UNORM`: shaders work in gamma space.

## 5. Stats and timing

`RenderStats` (`src/stats.rs`) covers meshes only; the overlay adds no counts.

| Field | Meaning |
|---|---|
| `meshes_drawn` | meshes with at least one draw in the most recently recorded frame |
| `draw_calls` | draw calls in that frame: on the multi-draw indirect path one for the opaque and one for the water commands (each only if there are any), one per command (1 to 3 opaque per mesh, plus 1 for its water) on the direct loop |
| `triangles` | sum of index counts / 3 over the draw commands (saturating `u64`) |
| `triangles_per_level` | the same split by tile level, `[u64; LOD_LEVEL_COUNT]` (8 entries, 0 = chunks) |
| `gpu_time` | `Option<Duration>` between the start and end timestamps of the newest finished, read frame |
| `gpu_shadow_time` | the part of that frame up to the end of the pack's shadow pass (about 0 without one) |
| `gpu_chunk_time` | from there to the end of the last opaque mesh draw: clear, image wait, chunk and tile draws |
| `gpu_water_time` | from there to the end of the last water draw: the water pass |
| `gpu_sky_time`, `gpu_additive_time` | the pack's sky and additive quads (about 0 without) |
| `gpu_post_time` | the pack's post passes, with the end of the main pass when there are any (about 0 without) |
| `gpu_overlay_time` | the rest: the overlay draw and the end of the last render pass; the seven parts add up to `gpu_time` |
| `cpu_record_time` | CPU time of that frame from culling to the end of the command buffer (`build_draws`, writing the draw buffer, `record_frame`) |

Limits:
- Counts keep their previous values for calls that record nothing (minimized, rebuild,
  out-of-date image).
- The eight GPU fields come from the same frame and are all `Some` or all `None`.
- `gpu_time` lags the counts by about `FRAMES_IN_FLIGHT` frames, is `None` until the first
  read and forever on a queue without timestamps, and repeats the last value if a read fails.
- `gpu_time` is an **upper bound**: the start timestamp is at `TOP_OF_PIPE` while colour
  output waits for the swapchain image, and frames can overlap when the GPU is the bottleneck.
  It includes the overlay and excludes presentation. The same holds for `gpu_chunk_time`,
  which carries the image wait; with post passes the main pass writes the scene image and the
  wait moves to `gpu_post_time` (the last post pass writes the window). The other parts have
  none.
- The counts cover the camera's draws only: shadow draws add no meshes, draw calls or
  triangles.

## 6. Performance

- **What is measured to matter: triangles drawn.** Frame time grew linearly with drawn
  quads; every saving so far came from drawing fewer triangles (frustum culling, greedy
  meshing, per-direction culling, LOD).
- **Draw calls have not shown up as a cost.** Per-direction culling added about 43 percent
  more draws, and `work` still fell. Since decision 0018 a frame is one indirect call on the
  development GPU. Overdraw has not been measured.
- Texture sampling, mipmaps and fog: no measurable GPU cost on the development machine.
- `// HOT PATH:` spots: `build_draws`, `push_shadow_draws`, `record_frame`, `record_meshes`,
  `record_screen_draw`, `record_overlay`, `frame_uniform::frame_bytes`, `FrameSets::write_frame`,
  `DrawList::push`, `push_water`, `append_water`, `Placement::distance_squared`, `write_commands`, `write_entries`, `DrawBuffers::write`,
  `Frustum::may_see_box`, `visible_ranges`, `placement`, `tile_box`, `CameraView::relative`,
  `frame_bytes`, `window_size_bytes`, `RenderStats::count_mesh` and `count_draw`,
  `Retired::release_with`, `MeshPool::release`, `remove_tile_mesh`, `release_if_gpu_idle`, the
  allocator's `allocate` and `free`, and on upload `MeshPool::upload`, `write_quads`,
  `MeshHeight::of`.
- Benchmarks: [frame time against chunk count](../benchmarks.md#frame-time-against-chunk-count-2026-11-24),
  [greedy meshing frame time](../benchmarks.md#frame-time-with-greedy-meshing-2026-11-24-release-standing-still-same-setup),
  [textures](../benchmarks.md#textured-blocks-2026-11-24-step-s7-of-decision-0013),
  [fog and camera-relative drawing](../benchmarks.md#fog-and-camera-relative-drawing-2026-11-24-step-s1-of-decision-0015),
  [per-direction culling](../benchmarks.md#per-direction-culling-2026-11-24-step-s2b-of-decision-0015),
  [tiles and reversed Z](../benchmarks.md#tiles-and-reversed-z-in-the-renderer-2026-11-24-step-s5-of-decision-0015),
  [LOD streaming](../benchmarks.md#lod-streaming-2026-11-25-step-s7-of-decision-0015),
  [frame budget on the route](../benchmarks.md#frame-budget-on-the-benchmark-route-2026-12-01-roadmap-phase-0),
  [draw model](../benchmarks.md#draw-model-mesh-pool-and-indirect-draws-2026-12-01-steps-3d-and-3e-of-decision-0018),
  [shader-pack passes without a pack](../benchmarks.md#shader-pack-passes-without-a-pack-2026-12-02-step-6b-of-decision-0021).

## 7. Shader packs

Decision 0021. The renderer knows passes and stages, never effects. `src/shader_pack.rs` holds
the public plain data, `src/pack_plan.rs` decides what runs (pure, tested), `src/interface/pack.rs`
the stage interfaces, set 1 and `Frame`, `src/frame_uniform.rs` the `Frame` bytes and the sun's
matrix, `src/vulkan/pack.rs` the GPU objects.

**Public API.** `ShaderPack { id, effects, defines, shadow_resolution, shadow_distance }`;
`Effect { id, needs: Vec<Need>, stages: EffectStages }`; `EffectStages` has an
`Option<ShaderSource>` per stage (`shadow_vertex`, `shadow_fragment`, `chunk_vertex`,
`chunk_fragment`, `water_vertex`, `water_fragment`, `sky`, `additive_vertex`,
`additive_fragment`), `post: Vec<ShaderSource>` (the effect's post passes in order; at most
`MAX_POST_PASSES` = 8 in all effects, an effect that would pass it is skipped) and
`additive_instances`; `Need::SceneDepth`;
`SkippedEffect { effect, reason }` (`Display`: "effect `x` skipped: reason"); `Sun`;
`check_shader_pack(&ShaderPack, &ShaderSources) -> Vec<SkippedEffect>` runs the same compile,
check and link as `set_shader_pack` without a GPU, as if the device allowed every stage and need
(vox-game's tests check the reference pack's `pack.json` with it);
`SHADER_API_VERSION` = (1, 0); `SHADOW_RESOLUTION_RANGE` = 512..=4096 (a power of two),
`SHADOW_DISTANCE_RANGE` = 32..=512 blocks. `defines` become naga `#define`s in every stage of the
pack (built-in shaders compiled for the pack get them too). `RenderError::DeviceLost`
(Vulkan's `ERROR_DEVICE_LOST`, for example a pack shader that hangs the GPU) lets the game reset
the pack setting before it exits.

**Planning** (`pack_plan::plan`, effects in order; an effect is skipped whole, the plan stays
as before it):

| Skipped when | Reason text says |
|---|---|
| a need is missing (`SceneDepth`: the depth format has no `SAMPLED_IMAGE`) | `needs scene_depth, ...` |
| a replacing stage (`shadow`, `chunk_vertex`, `chunk_fragment`, `water_vertex`, `water_fragment`, `sky`, `additive`) is filled by an earlier effect | the stage and that effect |
| a post pass on a window format without colour attachment, sampling and linear filtering | `cannot be sampled` |
| additive quads on a format that cannot blend, `additive_instances` outside 1..=4096, only one of the two additive shaders | the cause |
| a shadow stage with `shadow_resolution` or `shadow_distance` out of range, a shadow fragment without vertex | the value |
| more than `MAX_POST_PASSES` = 8 post passes | the count |
| a shader fails to compile, check or link | the `RenderError::Shader` text |

The chunk pipeline of a pack is its `chunk_vertex` (or the current one) with its `chunk_fragment`
(or the current one), checked and linked together, so two effects may fill the two halves. The
water's built-in vertex shader is `chunk_vertex` of the built-in sources. A plan without any
effect allocates nothing.

**Stages and interfaces** (`interface/pack.rs`; no vertex inputs anywhere):

| Stage | Interface | Push constants | Pipeline |
|---|---|---|---|
| shadow | `SHADOW`: chunk set 0 + `Frame` | chunk block (96 bytes) | depth-only pass, `D16_UNORM`, no culling, `LESS` with write, cleared to 1 |
| chunk, water | `MESH`: chunk set 0 + `Frame`, `shadow_map`, both samplers | chunk block | as the built-in chunk and water pipelines, layout with set 1 |
| sky | `SCREEN`: `Frame`, `shadow_map`, both samplers, block textures and sampler | none | engine fullscreen triangle at the far depth, `GREATER_OR_EQUAL` (reversed) or `LESS_OR_EQUAL`, no depth write, opaque |
| additive | `SCREEN` | none | 6 vertices per instance, no buffers, depth tested without write, no culling, `ONE + ONE` colour, alpha kept |
| post | `POST`, or `POST_WITH_DEPTH` for an effect with `SceneDepth` | none | engine fullscreen triangle, colour-only pass, opaque |

Set 1 (the same layout for every pack pipeline, `FRAME_SET` = 1, bound right after the chunk
set):

| Binding | GLSL | Content |
|---|---|---|
| 0 | `uniform Frame` (std140) | `Frame`, below; one buffer per frame slot |
| 1 | `texture2D` | `scene_color` (post) |
| 2 | `texture2D` | `previous`: the scene for the first post pass, else the last post output |
| 3 | `texture2D` | `scene_depth` (post with the need; read-only depth layout) |
| 4 | `texture2D` | `shadow_map`: 0 at the sun, 1 away; a 1x1 map at 1.0 ("all lit") without a shadow stage |
| 5 | `sampler` | `linear_clamp`: linear, clamp to edge, no mips |
| 6 | `samplerShadow` | `shadow_compare`: `LESS_OR_EQUAL` (1.0 = lit), white border (outside the map is lit), `LINEAR` where `D16_UNORM` filters linearly, else `NEAREST` |
| 7, 8 | `texture2DArray`, `sampler` | the block textures and their sampler |

Read depth images (`shadow_map`, `scene_depth`) with `texelFetch` or through `shadow_compare`:
linear filtering of depth formats is not guaranteed. naga makes `shadow_map` a depth image once
a shader samples it through `sampler2DShadow(...)`; that shader can then not also read it
through `sampler2D`.

`Frame` (304 bytes, written once per frame while a pack is active; a shader may declare a
prefix, names free; the chunk push block is also called `Frame` in the built-in shaders, so a
pack names its uniform block differently):

| Byte | Member | Content |
|---|---|---|
| 0 | `mat4` | the camera's view-projection without translation |
| 64 | `mat4` | its inverse (zero if it has none) |
| 128 | `mat4` | the sun's matrix (identity without a shadow stage) |
| 192 | `vec4` | camera position in blocks, each axis wrapped to `0..CAMERA_WRAP` (4096) |
| 208 | `vec4` | unit direction to the sun, `w` time of day |
| 224 | `vec4` | `w, h, 1/w, 1/h` of the window |
| 240, 256 | `vec4`, `vec4` | the chunk push block's fog and fog colour |
| 272 | `vec4` | `x` seconds since start wrapped at `TIME_WRAP` (3600), `y` the last frame time |
| 288 | `vec4` | `x` the near plane in blocks (read back from the camera matrix), `y` 1 for reversed Z |

The engine's fullscreen vertex shader (`FULLSCREEN_VERTEX`, `engine:shaders/fullscreen.vert`)
writes `location 0 vec2 v_uv`, 0..1 from the top-left; sky and post fragment shaders read it.

**The sun's matrix** (`frame_uniform::light_view_projection`): an orthographic view along the
sun, `shadow_distance` blocks wide, centred on the camera, covering `shadow_distance` blocks
towards and away from the sun. The centre is snapped to whole texels in `f64` from the world
position, so a fixed world point keeps its texel while the camera moves (pinned by a test). It
maps camera-relative positions, like the camera's matrix.

**Check extensions** (decision 0021, point 4, `shader/check.rs` and `shader/mod.rs`): only
listed bindings; `Frame` no larger than the engine's and a prefix of it; fragment outputs only
colour location 0 and `gl_FragDepth` (no storage images can pass, since no interface lists
one); storage buffers read-only as before; a depth image (`shadow_map`, `scene_depth`) sampled through
`linear_clamp` is refused (best effort: image and sampler named directly, as naga's GLSL front
end writes them); a line starting with `#extension` after comments are blanked is refused with its
number. Loop bounds are not checked.

**Targets.** All shared by both frames in flight (decision 0021, *decided in 6b*): the depth
image (made sampleable only while a post pass reads it), the scene image and up to two
ping-pong images (the window's format, `COLOR_ATTACHMENT | SAMPLED`, rebuilt with the
swapchain), the shadow map. Without post passes nothing screen-sized is allocated.

**Test pack.** `crates/vox-render/test-pack/shaders/` holds small shaders for every stage kind,
used only by tests and quiet window checks: `shadow.vert`, `lit.frag` and `lit_water.frag`
(shadowed by `SHADOW_DARKNESS`, a define), `sky.frag`, `sparks.vert`/`.frag` (64 additive
glows on a world grid), `grayscale.frag` (post) and `depth_tint.frag` (post with `SceneDepth`).

**Reference pack.** `packs/reference/` (decision 0021, point 8; described in
[shader packs](../shader-packs.md#reference-pack)) is the game's own pack. `pack_plan.rs` plans
it with every effect on and checks that its shaders share one copy of the sky code and of the
shadow lookup.

## 8. Decisions

| Decision | Reason | ADR |
|---|---|---|
| Own engine on plain Vulkan 1.0 | old GPUs, full control | [0001](../decisions/0001-rust-vulkan-own-engine.md), [0002](../decisions/0002-first-vulkan-slice.md) |
| GLSL compiled at runtime by naga, checked against the pipeline | shader packs without a C++ toolchain; bad packs fail with a message | [0003](../decisions/0003-runtime-shader-compilation.md) |
| Host-visible buffers, back-face culling | simplest upload path; best on unified memory | [0004](../decisions/0004-chunk-rendering.md) |
| MAILBOX, FIFO fallback | FIFO hung during resizes on a test machine | [0005](../decisions/0005-present-mode-and-resize-deadlock.md) |
| Deferred freeing by fences | no stall per mesh change | [0007](../decisions/0007-many-chunk-meshes.md) (superseded by 0018) |
| Packed 8-byte quads pulled from one mesh pool, buddy allocator, per-draw entries in a storage buffer, one indirect draw with a direct-loop fallback | 6 times less mesh memory, freeing without driver calls, 4 mesh allocations | [0018](../decisions/0018-draw-model.md) |
| Draw counts and timestamp GPU time | optimise by measurement | [0008](../decisions/0008-frame-statistics.md) |
| Overlay as one batch of rectangles | renderer knows nothing about text | [0009](../decisions/0009-overlay-rectangles.md) |
| Texture array, UVs from positions, separate image and sampler, CPU mips | one bind for all blocks; naga limits | [0013](../decisions/0013-resources-and-textures.md) |
| Camera-relative drawing, fog, per-direction culling, tile meshes with cell size, reversed Z on `D32_SFLOAT` | precision and a far horizon at low cost | [0015](../decisions/0015-deep-world-and-far-horizon.md) |
| Fog as a light haze by distance plus a narrow edge fade | near terrain clear at every horizon, no visible edge | [0019](../decisions/0019-far-horizon.md) |
| Water quads after the opaque ones in the same pool range, one water draw per mesh sorted far to near, a blended pass without depth write, alpha from a per-quad depth | visible water depth for a one-layer surface at the cost of one sort per frame | [0020](../decisions/0020-transparent-water.md) |
| Shader packs as fixed stages (shadow, chunk, water, sky, additive, up to 8 post), engine inputs in set 1, effects skipped on a missing need or a failing shader, shared targets | effects without effect code in the core; no pack, no cost | [0021](../decisions/0021-shader-pack-api.md) |
| Per-draw entry of origin plus a cell size per axis (32 bytes) | flat far cells without a world rule in every shader pack | [0019](../decisions/0019-far-horizon.md) |

## 9. Limits and known gaps

- **The mesh pool is fixed** at 128 MiB, host-visible (read over the bus on discrete GPUs),
  never grown or defragmented. A full pool first waits for the GPU and returns retired ranges,
  then fails with `RenderError::OutOfMeshMemory` (the game then skips that mesh and warns once).
- **Devices without `VK_KHR_storage_buffer_storage_class` are not supported** (naga writes
  that storage class; core since Vulkan 1.1).
- Mesh upload runs on the calling thread; no staging, no transfer queue.
- **Transparency only for water**, one draw per mesh sorted by box centre: where two water
  surfaces overlap on screen the order may be wrong (a small colour error). The chunk pipeline
  is opaque, `chunk.frag` writes alpha 1, mips are not premultiplied. The water depth is
  vertical under the quad, not along the ray, and capped at 63 cells. **No lighting or
  shadows**: a fixed brightness per face (`FACE_SHADE`).
- No occlusion culling, no front-to-back order of the opaque draws; culling and the draw
  commands are built on the CPU every frame.
- Built-in shaders compile only in `create_renderer`; a shader pack compiles in
  `set_shader_pack` (device idle).
- Far tiles cast no shadows; casters more than `shadow_distance` blocks towards the sun are
  clipped.
- The main pass's end dependency (and the fragment-shader stage in its start dependency) is
  recorded with or without a pack; its cost was measured on the development GPU only.
- A window resize with an active pack rebuilds its targets; this path has no automated or
  window test yet.
- The surface format is chosen once; if the surface stops offering it, the rebuild fails
  with `RenderError::Unsupported`.
- **Validation layer:** enabled only in debug builds and only if
  `VK_LAYER_KHRONOS_validation` is installed; no debug messenger is set up. CI runs unit
  tests only; no test creates a Vulkan device.
- Errors from `render_frame` are not recoverable.

## 10. How to test

- `cargo test -p vox-render`: all unit tests and doc tests. None needs a GPU; they cover
  push layouts, culling, depth mode, shader checks against the real files in
  `assets/core/shaders/` (including the quad unpack against the old vertices and a Rust copy of
  `water.frag`'s depth-to-alpha rule), draw commands and the index pattern, the far-to-near
  water order, the water quad counts, the draw path choice, mip chains, overlay bytes, retirement, timestamp math
  and the pool allocator (100,000 random operations against a reference model). Shader packs:
  `pack_plan.rs` plans the test pack (every stage, no skip), each skip reason and the
  reference pack (no skip); the shader
  tests pin the check extensions and naga's `samplerShadow`; `frame_uniform.rs` pins the
  `Frame` values, the near plane and the shadow map's texel snapping.
- `cargo clippy -p vox-render -- -D warnings` and `cargo fmt` before every commit.
- Ignored timing test, CPU cost per mesh of the frustum test plus per-direction culling
  (`face_culling.rs`, module `timing`):
  `cargo test -p vox-render --release -- --ignored per_chunk_cpu_cost --nocapture`.
  It prints ns per mesh for the frustum-only path and the full path over about 200 synthetic
  surface chunks. It is a measurement, not a check.
- Ignored timing test of the mesh pool allocator (`pool_allocator.rs`):
  `cargo test -p vox-render --release -- --ignored pool_timing --nocapture`. It prints ns per
  allocation and per free for 4,096 mesh-sized ranges on the full pool.
- Picture and frame-time checks need the game window; follow the window rules in
  `CLAUDE.md` (`--background`, hidden console) and record results in
  [benchmarks.md](../benchmarks.md).
