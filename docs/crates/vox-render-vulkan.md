# vox-render: Vulkan internals

The backend behind the `Renderer` trait, in `crates/vox-render/src/vulkan/`. The public
contract, frame anatomy and shader rules are on [vox-render.md](vox-render.md). This page
is for someone changing the backend.

## Rules of the folder

- The only place in the project where `unsafe` is allowed (`#![allow(unsafe_code)]` in
  `vulkan/mod.rs`). Every block has a `// SAFETY:` comment; every `unsafe fn` has a
  `# Safety` section.
- Target: plain Vulkan 1.0 (`API_VERSION`). No device features are enabled; the only device
  extension is `VK_KHR_swapchain`.
- Objects are built with null handles first, so a failed step lets `Drop` destroy what
  exists (destroying a null handle is a no-op).
- `NO_TIMEOUT` (`u64::MAX`) is used for every fence wait and image acquire.

## Modules

| Module | Owns / does |
|---|---|
| `context.rs` | `Context` (entry, instance), `Surface`. Validation layer in debug builds if installed. |
| `gpu.rs` | `Gpu`: picks the device, one queue for graphics and present, memory properties, `TimestampClock`, `TextureLimits`. |
| `swapchain.rs` | `Swapchain`: images, views, one shared `DepthImage`, framebuffers. Format, present mode, extent, image count choice. |
| `depth.rs` | `depth_setup` (format and `DepthMode`), `DepthImage`. |
| `render_pass.rs` | `RenderPass`: one subpass, colour + depth, the frame-start dependency. |
| `pipeline.rs` | `Pipeline::chunk`, `Pipeline::overlay`, fixed-function state, `supports_blending`. |
| `interface.rs` | Vulkan vertex input, push range and descriptor bindings derived from `crate::interface`. |
| `frames.rs` | `Frames`, `FrameSlot`, `FRAMES_IN_FLIGHT`, `slot_index`, GPU time reading. |
| `retired.rs` | `Retired<T>` and the pure freeing policy. |
| `buffer.rs`, `memory.rs` | `Buffer::with_data`, `memory::allocate`, `find_memory_type`. |
| `mesh.rs`, `overlay.rs` | `GpuMesh`, `GpuOverlay`: serialise and upload. |
| `texture.rs`, `one_time.rs` | `TextureArray`, `BlockTextureSet`, `OneTimeCommands`. |
| `timestamps.rs` | Timestamp recording, `TimestampClock::elapsed` and `FrameTimes::read`. |
| `renderer.rs` | `VulkanRenderer`: owns everything, the frame loop, the trait impl. |

## Startup order

`VulkanRenderer::new`: `Context` -> `Surface` -> `Gpu` -> surface format -> depth format
and `DepthMode` -> `RenderPass` -> `BlockTextureSet` (from `chunk::INTERFACE`) -> chunk
`Pipeline` (shaders compiled and checked here) -> overlay `Pipeline` -> `Swapchain` (may be
`None` if the window has no area) -> missing texture uploaded and bound -> `Frames` ->
per-image semaphores.

**Field order is drop order.** `VulkanRenderer` declares its fields so that each object is
dropped before what it depends on: frames, meshes, overlay, retired buffers, swapchain,
pipelines, texture set, texture array, render pass, `Gpu`, `Surface`, `Context`, then the
window `Arc`. Do not reorder. `Drop for VulkanRenderer` waits for device idle first.

## Device and surface choices

| Choice | Rule | Where |
|---|---|---|
| GPU | must offer the swapchain extension and a queue family with graphics and present; discrete beats integrated beats other (`score_device`) | `gpu.rs` |
| Queue | one queue, index 0 of the first family with graphics and present | `gpu.rs` |
| Swapchain format | `B8G8R8A8_UNORM` if listed, else the first listed; a single `UNDEFINED` entry means any | `swapchain.rs` |
| Present mode | `MAILBOX` if offered, else `FIFO`; MAILBOX does not wait for vsync, so the game caps its frame rate | `swapchain.rs` |
| Image count | `min_image_count + 1`, capped at the maximum | `swapchain.rs` |
| Extent | the surface's `current_extent`, or the window size clamped when the surface reports `EXTENT_CHOSEN_BY_SWAPCHAIN` | `swapchain.rs` |
| Composite alpha | `OPAQUE` (required) | `swapchain.rs` |
| Depth format | first of `DEPTH_CANDIDATES` with optimal-tiling depth attachment support | `depth.rs` |
| Overlay blending | only if the swapchain format has `COLOR_ATTACHMENT_BLEND` with optimal tiling; else the overlay is opaque | `pipeline.rs` |

The swapchain format is chosen once. `Swapchain::new` re-checks it on every rebuild and fails
with `RenderError::Unsupported` if the surface no longer lists it.

## Render pass and pipelines

- **Render pass:** attachment 0 is the swapchain image (clear, store, `UNDEFINED` to
  `PRESENT_SRC_KHR`); attachment 1 is depth (clear, don't care, never stored). One external
  dependency (`frame_start_dependency`) orders the start of the pass after the colour
  output wait and after the previous frame's depth tests, because **one depth image is shared
  by all frames in flight**. No explicit image barriers in the frame.
- **Both pipelines:** triangle list, dynamic viewport and scissor (a resize does not rebuild
  them), one sample, entry point `main`, one push range at offset 0, no pipeline cache.

| State | Chunk | Overlay |
|---|---|---|
| Cull mode | `BACK`, front face `COUNTER_CLOCKWISE` | `NONE` |
| Depth | test and write, `LESS` (standard) or `GREATER` (reversed) | off |
| Blend | opaque | non-premultiplied "over"; alpha `ONE, ONE_MINUS_SRC_ALPHA` keeps the image alpha 1 |
| Descriptor set | `BlockTextureSet::layout()` at set 0 | none |
| Push range | 112 bytes, vertex + fragment | 8 bytes, vertex |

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

## Retirement of replaced buffers

`Retired<Buffer>` holds `(stamp, buffer)` pairs. `stamp` = frames submitted when the buffer
was retired; only frames `0..stamp` can read it, because recording and submitting happen in
one `render_frame` call. A buffer is freed when `can_free(stamp, completed)`, that is
`completed >= stamp`.

| Moment | Frames proven finished | Function |
|---|---|---|
| After the slot fence wait in `render_frame` | `submitted + 1 - FRAMES_IN_FLIGHT` (saturating) | `completed_after_wait` |
| After `device_wait_idle` (swapchain rebuild, `set_block_textures`) | all submitted | direct |
| On every retire, if a non-blocking poll finds both slot fences signaled | all submitted | `completed_when_polled` via `release_if_gpu_idle` |

With two frames in flight, a mesh replaced between frames `s - 1` and `s` is freed at the start
of frame `s + 1`. The poll keeps the list bounded while no frames are drawn (minimized window).
`release` frees every eligible buffer in one pass; there is no per-frame limit.

## Memory

- `memory::allocate` makes one `vkAllocateMemory` per resource, from the first memory type
  with the wanted flags. There is no sub-allocation and no allocator crate.

| Resource | Memory | Filled by |
|---|---|---|
| Mesh buffer (`GpuMesh`) | `HOST_VISIBLE` + `HOST_COHERENT` | map, copy, unmap (`Buffer::fill`) |
| Overlay buffer (`GpuOverlay`) | same | same |
| Texture staging buffer | same, `TRANSFER_SRC` | same; dropped after the upload fence |
| Texture array | `DEVICE_LOCAL` | `vkCmdCopyBufferToImage` |
| Depth image | `DEVICE_LOCAL` | cleared each frame |

- Mesh buffer layout (`MeshLayout`): vertices at 0, `index_offset` = vertex bytes rounded up
  to `INDEX_SIZE` (4), then little-endian `u32` indices. Usage `VERTEX_BUFFER | INDEX_BUFFER`.
  Zero-byte buffers are refused (`RenderError::Unsupported`).
- Upload checks, because the device has no `robustBufferAccess`: every index below the
  vertex count, at most `u32::MAX` indices, `FaceGroups::from_mesh` sums match, and the
  layout size does not overflow.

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

`set_block_textures` then waits for device idle, points the set at the new view
(`BlockTextureSet::point_at`), and drops the old array. The sampler and its binding are
written once at creation and never change. The descriptor pool holds exactly one set
(`MAX_SETS`).

## GPU timing

- Enabled only if the queue family's `timestampValidBits` is non-zero and
  `timestampPeriod` is positive and finite (`TimestampClock::new`).
- Per frame: reset the `TIMESTAMPS_PER_FRAME` (3) queries, write `FRAME_START_QUERY` at
  `TOP_OF_PIPE` before the render pass, `CHUNKS_END_QUERY` at `BOTTOM_OF_PIPE` inside it after
  the last mesh draw (before the overlay), and `FRAME_END_QUERY` at `BOTTOM_OF_PIPE` after it.
- `Frames::advance` flags the slot as measured after a successful submit.
  `Frames::take_gpu_time`, called right after that slot's fence wait, reads the three results as
  `TYPE_64` without the wait flag; `NOT_READY` yields `None`. `FrameTimes::read` turns them into
  the whole frame, the chunk pass (start to chunk end) and the overlay (chunk end to end);
  one span that does not fit a `Duration` drops the whole measurement.
- `TimestampClock::elapsed` masks the difference to the valid bits (wrap-safe) and multiplies
  by the period.

## Known backend gaps

- No debug-utils messenger; validation output, when the layer is present, goes wherever the
  layer writes by default. No automated run under validation exists.
- One allocation per buffer and image; host-visible vertex memory on discrete GPUs.
- All eligible retired buffers are freed in one go; `remove_tile_mesh` polls fences per call.
- No pipeline cache; no shader or pipeline rebuild after startup; no format change handling.
- Single queue; no transfer queue, no uploads from worker threads.
