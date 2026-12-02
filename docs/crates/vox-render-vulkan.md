# vox-render: Vulkan internals

The backend behind the `Renderer` trait, in `crates/vox-render/src/vulkan/`. The public
contract, frame anatomy and shader rules are on [vox-render.md](vox-render.md). This page
is for someone changing the backend.

## Rules of the folder

- The only place in the project where `unsafe` is allowed (`#![allow(unsafe_code)]` in
  `vulkan/mod.rs`). Every block has a `// SAFETY:` comment; every `unsafe fn` has a
  `# Safety` section.
- Target: plain Vulkan 1.0 (`API_VERSION`). Required device extensions
  (`REQUIRED_EXTENSIONS`): `VK_KHR_swapchain` and `VK_KHR_storage_buffer_storage_class` (naga
  writes the chunk shader's storage buffers in that SPIR-V storage class; core in Vulkan 1.1,
  enabled by name because the instance asks for 1.0). The only optional features enabled are
  `multiDrawIndirect` and `drawIndirectFirstInstance`, each only where the device has it
  (`draw_features`); they choose the `DrawPath`.
- Objects are built with null handles first, so a failed step lets `Drop` destroy what
  exists (destroying a null handle is a no-op).
- `NO_TIMEOUT` (`u64::MAX`) is used for every fence wait and image acquire.

## Modules

| Module | Owns / does |
|---|---|
| `context.rs` | `Context` (entry, instance), `Surface`. Validation layer in debug builds if installed. |
| `gpu.rs` | `Gpu`: picks the device, one queue for graphics and present, memory properties, `TimestampClock`, `TextureLimits`, `DrawPath`. |
| `swapchain.rs` | `Swapchain`: images, views, one shared `DepthImage` (sampleable while a pack's post pass reads it), framebuffers. Format, present mode, extent, image count choice. |
| `depth.rs` | `depth_setup` (format and `DepthMode`), `can_sample`, `DepthImage` (with a depth-only `sample_view` when sampled). |
| `render_pass.rs` | `RenderPass::new`/`main` (colour + depth, into the window or the scene image), `shadow` (`D16_UNORM` only), `post` (colour only, into a ping-pong image or the window); their dependencies. |
| `pipeline.rs` | `Pipeline::chunk`, `water`, `overlay`, and the pack's `pack_mesh`, `shadow`, `sky`, `additive`, `post`; fixed-function state, `supports_blending`. |
| `image.rs` | `GpuImage`: a device-local 2D image, its memory and a view (scene, ping-pong, shadow map). |
| `frame_sets.rs` | `FrameSets`: set 1 of shader packs (layout, one set per slot for the scene stages and per post pass, the per-slot `Frame` buffers, `linear_clamp`, `shadow_compare`). |
| `pack.rs` | `PackSupport` (what the device allows a pack), `PackState` (the active pack's pipelines, extra passes, sets, shadow map and screen targets), `PostChain`, `ShadowPass`. |
| `interface.rs` | Vulkan vertex input, push range and descriptor bindings derived from `crate::interface`. |
| `frames.rs` | `Frames`, `FrameSlot`, `FRAMES_IN_FLIGHT`, `slot_index`, GPU time reading. |
| `retired.rs` | `Retired<T>` and the pure freeing policy. |
| `buffer.rs`, `memory.rs` | `Buffer::with_data`, `MappedBuffer` (mapped for life, `bytes_mut`), `memory::allocate`, `find_memory_type`. |
| `mesh.rs` | `MeshPool` (the pool buffer, the buddy allocator, retired ranges) and `GpuMesh` (a pool range, face groups, the water range after them, height). |
| `draws.rs` | `DrawBuffers`: per frame slot the draw entries and indirect commands of the frame. |
| `chunk_sets.rs` | `ChunkSets`: the chunk descriptor set layout, one set per frame slot, the sampler. |
| `overlay.rs` | `GpuOverlay`: one vertex buffer per overlay batch. |
| `texture.rs`, `one_time.rs` | `TextureArray`, `OneTimeCommands`. |
| `timestamps.rs` | Timestamp recording, `TimestampClock::elapsed` and `FrameTimes::read`. |
| `renderer.rs` | `VulkanRenderer`: owns everything, the frame loop, the trait impl. |

## Startup order

`VulkanRenderer::new`: `Context` -> `Surface` -> `Gpu` -> surface format -> depth format
and `DepthMode` -> `RenderPass` -> `MeshPool` -> shared index buffer -> `DrawBuffers` ->
`ChunkSets` (from `chunk::INTERFACE`; sampler and buffers written here) -> chunk `Pipeline`
(shaders compiled and checked here) -> water `Pipeline` -> overlay `Pipeline` -> `PackSupport`
(format features, nothing created) -> `Swapchain` (may be `None` if the window has no area or
is larger than `Gpu::max_screen_extent`) -> missing texture uploaded and bound -> `Frames` ->
per-image semaphores. No pack objects exist until `set_shader_pack`.

**Field order is drop order.** `VulkanRenderer` declares its fields so that each object is
dropped before what it depends on: frames, meshes, overlay, retired buffers, the pack (its
framebuffers use the swapchain's views, its pipeline layouts the chunk set layout), swapchain,
pipelines, chunk sets, texture array, mesh pool, index buffer, draw buffers, draw list, render
pass, `Gpu`, `Surface`, `Context`, then the window `Arc`. Do not reorder. Inside `PackState`:
pipelines, screen targets, set 1, shadow map, render passes. `Drop for
VulkanRenderer` waits for device idle first.

## Device and surface choices

| Choice | Rule | Where |
|---|---|---|
| GPU | must offer both `REQUIRED_EXTENSIONS` and a queue family with graphics and present; discrete beats integrated beats other (`score_device`) | `gpu.rs` |
| Draw path | `MultiDrawIndirect` if the device has `multiDrawIndirect` and `drawIndirectFirstInstance`, else `DirectLoop` (`draw_list::draw_path`) | `gpu.rs` |
| Queue | one queue, index 0 of the first family with graphics and present | `gpu.rs` |
| Swapchain format | `B8G8R8A8_UNORM` if listed, else the first listed; a single `UNDEFINED` entry means any | `swapchain.rs` |
| Present mode | `MAILBOX` if offered, else `FIFO`; MAILBOX does not wait for vsync, so the game caps its frame rate | `swapchain.rs` |
| Image count | `min_image_count + 1`, capped at the maximum | `swapchain.rs` |
| Extent | the surface's `current_extent`, or the window size clamped when the surface reports `EXTENT_CHOSEN_BY_SWAPCHAIN` | `swapchain.rs` |
| Composite alpha | `OPAQUE` (required) | `swapchain.rs` |
| Depth format | first of `DEPTH_CANDIDATES` with optimal-tiling depth attachment support | `depth.rs` |
| Overlay and water blending | only if the swapchain format has `COLOR_ATTACHMENT_BLEND` with optimal tiling; else both are opaque | `pipeline.rs` |
| Pack needs and stages (`PackSupport`) | `scene_depth`: the depth format has `SAMPLED_IMAGE`; post passes: the window format has `COLOR_ATTACHMENT`, `SAMPLED_IMAGE` and `SAMPLED_IMAGE_FILTER_LINEAR`; additive: blending as above; `shadow_compare` filters `LINEAR` only if `D16_UNORM` has `SAMPLED_IMAGE_FILTER_LINEAR` (all optimal tiling) | `pack.rs` |

The swapchain format is chosen once. `Swapchain::new` re-checks it on every rebuild and fails
with `RenderError::Unsupported` if the surface no longer lists it.

## Render pass and pipelines

- **Main render pass:** attachment 0 is the swapchain image (clear, store, `UNDEFINED` to
  `PRESENT_SRC_KHR`); attachment 1 is depth (clear, don't care, never stored). With a pack's
  post passes the same pass writes the scene image instead (`RenderPass::main` with
  `ColorTarget::Sampled`: colour to `SHADER_READ_ONLY_OPTIMAL`, depth stored and left
  `DEPTH_STENCIL_READ_ONLY_OPTIMAL`). Both variants carry the same two dependencies, so they
  are compatible and one pipeline serves both: the start dependency (`main_start_dependency`)
  orders the pass after the colour output wait, the previous frame's depth tests and its
  fragment shaders (post passes sampling the depth or scene image), because **the depth image,
  the scene image and the ping-pong images are shared by all frames in flight**; the end
  dependency makes the colour and depth writes visible to later vertex and fragment shader
  reads.
- **Shadow pass:** one `D16_UNORM` attachment (clear to 1.0, store, to
  `SHADER_READ_ONLY_OPTIMAL`); starts after the previous frame's shader reads of the map, ends
  with its writes visible to vertex and fragment shaders. Without a shadow stage it runs once
  at `set_shader_pack` on a 1x1 map (`OneTimeCommands`), which stays "all lit".
- **Post pass:** one colour attachment (nothing loaded, stored) to `SHADER_READ_ONLY_OPTIMAL`
  (a ping-pong image) or `PRESENT_SRC_KHR` (the last pass into the window); starts after the
  previous writes and shader reads of its image, ends with its writes visible to the next
  pass's fragment shader. No explicit image barriers in the frame.
- **All pipelines:** triangle list, dynamic viewport and scissor (a resize does not rebuild
  them), one sample, entry point `main`, one push range at offset 0, no pipeline cache. The
  chunk and water pipelines have no vertex input bindings (`vertex_bindings` is empty without
  attributes). The water pipeline has its own layout, built from the same set layout and push
  range; `record_meshes` binds the set and pushes again after binding it.

| State | Chunk | Water | Overlay |
|---|---|---|---|
| Shaders | `chunk.vert`, `chunk.frag` | `chunk.vert`, `water.frag` | `overlay.vert`, `overlay.frag` |
| Cull mode | `BACK`, front face `COUNTER_CLOCKWISE` | `NONE` (front face `COUNTER_CLOCKWISE` for `gl_FrontFacing`) | `NONE` |
| Depth | test and write, `LESS` (standard) or `GREATER` (reversed) | test as chunk, no write | off |
| Blend | opaque | as overlay | non-premultiplied "over"; alpha `ONE, ONE_MINUS_SRC_ALPHA` keeps the image alpha 1 |
| Descriptor set | `ChunkSets::layout()` at set 0, the set of the frame's slot | same | none |
| Push range | 96 bytes, vertex + fragment | same | 8 bytes, vertex |

A pack's pipelines (`pack.rs`) all have the layout [chunk set layout, `FrameSets::layout()`]:
the pack's chunk and water pipelines the state above; shadow: no fragment stage unless the pack
gives one, no colour attachment, cull `NONE`, depth `LESS` with write, the chunk push range;
sky: depth `GREATER_OR_EQUAL` (reversed) or `LESS_OR_EQUAL` without write, opaque, no push
range; additive: depth as water, `ONE + ONE` colour with the alpha kept, no push range; post:
built for the post pass, no depth, opaque, no push range; a second overlay pipeline is built
for the post pass when there are post passes. `record_meshes` binds the chunk set and, for a
pack pipeline (`Pipeline::reads_frame_set`), set 1 in the same call; sky, additive and post bind
set 1 alone.

## Frames in flight and synchronisation

| Object | Count | Purpose |
|---|---|---|
| Command pool | 1, `RESET_COMMAND_BUFFER` | per-frame command buffers |
| `FrameSlot` | `FRAMES_IN_FLIGHT` = 2 | `command_buffer`, `image_available`, `in_flight` fence (created signaled), optional `timestamps` pool |
| `render_finished` semaphore | one per swapchain image | present waits on it; indexed by image, not slot |

- Frame `k` always uses slot `slot_index(k)` = `k % FRAMES_IN_FLIGHT`. The slot is derived
  from `Frames::submitted`, never stored.
- The fence is reset only right before the submit that signals it, so a failure earlier in
  the frame never leaves it unsignaled.
- A swapchain rebuild waits for device idle, then replaces the swapchain (passing the old one
  as `old_swapchain`) and recreates the per-image semaphores.

## Retirement of mesh ranges and overlay buffers

`Retired<T>` holds `(stamp, item)` pairs: `PoolRange`s in `MeshPool`, overlay `Buffer`s in the
renderer. `stamp` = frames submitted when the item was retired; only frames `0..stamp` can read
it, because recording and submitting happen in one `render_frame` call. An item is released
when `can_free(stamp, completed)`, that is `completed >= stamp`: a range goes back to the buddy
allocator (`release_with`), a buffer is dropped.

| Moment | Frames proven finished | Function | Releases |
|---|---|---|---|
| After the slot fence wait in `render_frame` | `submitted + 1 - FRAMES_IN_FLIGHT` (saturating) | `completed_after_wait` | ranges and buffers |
| After `device_wait_idle` (swapchain rebuild, `set_block_textures`, `set_shader_pack`, a full pool in `upload_mesh`) | all submitted | `release_all_retired` | ranges and buffers |
| On an overlay retire, if a non-blocking poll finds both slot fences signaled | all submitted | `completed_when_polled` via `release_if_gpu_idle` | buffers |

With two frames in flight, a mesh replaced between frames `s - 1` and `s` is released at the
start of frame `s + 1`. Mesh retires do not poll fences (decision 0018): `remove_tile_mesh` is a
map removal and a list push. While no frames are drawn (minimized window) retired ranges pile
up; a full pool then waits for idle and releases them all. A range is written only after
allocation, and a range is free only once every frame that could read it finished, so writing a
new mesh while the GPU reads other ranges is safe without barriers (host-coherent memory, made
visible by the next submit).

## Memory

- `memory::allocate` makes one `vkAllocateMemory` per resource, from the first memory type
  with the wanted flags. Meshes are sub-allocated from the pool by the buddy allocator
  (`crate::pool_allocator`); there is no allocator crate.

| Resource | Memory | Filled by |
|---|---|---|
| Mesh pool (`MeshPool`, 128 MiB, `STORAGE_BUFFER`) | `HOST_VISIBLE` + `HOST_COHERENT`, mapped for life | `write_quads` into the mesh's range |
| Shared index buffer (2.25 MiB, `INDEX_BUFFER`) | same | map, copy, unmap (`Buffer::fill`), once |
| Draw buffers (`DrawBuffers`, one per slot, `STORAGE_BUFFER` + `INDIRECT_BUFFER`) | same, mapped for life | `DrawList::write_entries` and `write_commands` after the slot's fence wait |
| Overlay buffer (`GpuOverlay`) | same | map, copy, unmap (`Buffer::fill`) |
| Texture staging buffer | same, `TRANSFER_SRC` | same; dropped after the upload fence |
| Texture array | `DEVICE_LOCAL` | `vkCmdCopyBufferToImage` |
| Depth image | `DEVICE_LOCAL` | cleared each frame |
| Pack `Frame` buffers (`FrameSets`, one per slot, 304 bytes, `UNIFORM_BUFFER`) | `HOST_VISIBLE` + `HOST_COHERENT`, mapped for life | `frame_uniform::frame_bytes` after the slot's fence wait |
| Pack shadow map (`GpuImage`, `D16_UNORM`, side `shadow_resolution` or 1) | `DEVICE_LOCAL` | the shadow pass |
| Pack scene and ping-pong images (`GpuImage`, window format, window size; only with post passes) | `DEVICE_LOCAL` | the main pass and the post passes |

- Draw buffer layout: `ENTRIES_BYTES` (`MAX_DRAWS` x 32) of draw entries from offset 0, bound as the
  shader's `Draws` buffer with that range, then the commands from `COMMANDS_OFFSET`, 20 bytes
  each: the opaque ones, then the water ones, whose indirect call starts at
  `COMMANDS_OFFSET + water_start * 20`. Zero-byte buffers are refused (`RenderError::Unsupported`).
- Upload checks, because the device has no `robustBufferAccess`: `mesh_layout` checks that
  the face groups plus the water quads match the quads (so every draw range lies inside the
  mesh) and at most `MAX_MESH_QUADS` quads (so
  every draw stays inside the shared index buffer). Quad contents need no check: the shader's
  array indices are clamped (`BoundsCheckPolicy::Restrict`), so a bad face or layer cannot read
  out of range.

## Texture upload

`TextureArray::upload`:
1. `TextureLayers::validate` against `Gpu::texture_limits()` (crate limits lowered by the
   device's `maxImageDimension2D` and `maxImageArrayLayers`).
2. `MipChain::build` on the CPU.
3. Staging buffer with the whole chain; device-local image with `mip_level_count(size)`
   levels and a `TYPE_2D_ARRAY` view.
4. `OneTimeCommands`: barrier to `TRANSFER_DST_OPTIMAL`, one copy region per level (all
   layers), barrier to `SHADER_READ_ONLY_OPTIMAL` for the fragment stage; submit and wait on
   its own fence. If the wait fails and a device wait also fails, the staging buffer, image and
   command objects are leaked rather than freed while possibly in use.

`set_block_textures` then waits for device idle, points every chunk set at the new view
(`ChunkSets::point_at`), and drops the old array. The sampler, the pool and the draw buffers
are written into the sets once at creation and never change. The descriptor pool holds exactly
`FRAMES_IN_FLIGHT` sets.

## GPU timing

- Enabled only if the queue family's `timestampValidBits` is non-zero and
  `timestampPeriod` is positive and finite (`TimestampClock::new`).
- Per frame: reset the `TIMESTAMPS_PER_FRAME` (8) queries, write `FRAME_START_QUERY` at
  `TOP_OF_PIPE` before the first pass, then at `BOTTOM_OF_PIPE` `SHADOW_END_QUERY` (after the
  shadow pass), `CHUNKS_END_QUERY` (after the last opaque draw), `WATER_END_QUERY`,
  `SKY_END_QUERY`, `ADDITIVE_END_QUERY`, `POST_END_QUERY` (before the overlay) and
  `FRAME_END_QUERY` after the last pass. A pass the frame does not run still writes its query,
  right after the one before, so every frame has the same queries (without a pack four of them
  follow each other).
- `Frames::advance` flags the slot as measured after a successful submit.
  `Frames::take_gpu_time`, called right after that slot's fence wait, reads the four results as
  `TYPE_64` without the wait flag; `NOT_READY` yields `None`. `FrameTimes::read` turns them into
  the whole frame and one span per pass between neighbouring queries (shadow, chunks, water,
  sky, additive, post, overlay); one span that does not fit a `Duration` drops the whole
  measurement.
- `TimestampClock::elapsed` masks the difference to the valid bits (wrap-safe) and multiplies
  by the period.

## Known backend gaps

- No debug-utils messenger; validation output, when the layer is present, goes wherever the
  layer writes by default. No automated run under validation exists.
- Host-visible mesh pool and draw buffers, read over the bus on discrete GPUs; no staging.
- No validation-layer run of the storage-buffer path on this machine (no Khronos layer
  installed).
- No pipeline cache; built-in pipelines are built once at startup, a pack's in
  `set_shader_pack`; no format change handling.
- If the one-time clear of the 1x1 shadow map fails after its submit and the device wait fails
  too, the map is still dropped with the pack (only the command objects are leaked).
- Single queue; no transfer queue, no uploads from worker threads.
