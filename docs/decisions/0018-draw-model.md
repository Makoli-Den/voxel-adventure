# 0018. Draw model: packed quads, one mesh pool, indirect draws

Status: accepted, built (roadmap phase 3, steps 3b to 3e; measurements in `docs/benchmarks.md`, "Draw model"). Decision 0007 is marked `Superseded by 0018.`; the indirect-draw rejection of decision 0015 is overruled by this decision for the memory and freeing reasons below.

## Context
- **A quad costs 48 bytes:** 4 vertices of 6 bytes plus 6 `u32` indices (`interface/chunk.rs`, `docs/research/performance-findings.md`). At the maximum settings the meshes hold 74.7 MiB of payload, about 1.6 M quads (`docs/benchmarks.md`, LOD streaming).
- **One mesh is one buffer and one device allocation** (decision 0007): about 3,080 live plus retired allocations at the maximum, against the 4,096 Vulkan guarantees.
- **The GPU is not the problem:** the chunk pass takes 0.21 to 0.49 ms of the 11.1 ms frame on the route at horizons 2048 and 4096 (`docs/benchmarks.md`, frame budget). Draw calls have not shown up as a cost.
- **Spikes are the problem:** every route run has flying frames of 16 to 474 ms. A probe put 20 to 24 ms of a level-border crossing (68 columns and 191 tiles removed) into `remove_tile_mesh`, about 80 us per mesh: one driver free per mesh plus a fence poll per retire. The 474 ms frame was not isolated.
- Target: Vulkan 1.0. `multiDrawIndirect`, `drawIndirectFirstInstance` and `shaderDrawParameters` (`gl_DrawID`) are optional there.

## Decision

**1. The packed quad (8 bytes).** The mesher emits one `ChunkQuad` per greedy quad, two little-endian `u32` words:

| Word | Bits | Field | Range |
|---|---|---|---|
| 0 | 0..15 | cell x, y, z of the quad's lowest corner, 5 bits each | 0..=31 |
| 0 | 15..20 | width - 1, along the face's U axis | 1..=32 cells |
| 0 | 20..25 | height - 1, along the face's V axis | 1..=32 cells |
| 0 | 25..28 | face index, `Face::ALL` order | 0..=5 |
| 0 | 28..32 | reserved, zero | |
| 1 | 0..16 | texture layer (`TextureLayer`, `u16`) | today below `MAX_LAYERS` = 256 |
| 1 | 16..32 | reserved, zero (8 of them can carry ambient occlusion, 2 bits per corner, if a later decision adds it) | |

- The face plane lies on the cell's lower side for negative faces and on its upper side (+1 on the normal axis) for positive ones, so the plane at 32 needs no sixth bit. U and V are the unsigned axes of `FACE_U` and `FACE_V` that the vertex shader already uses for texture coordinates.
- **The fields fit every mesh, at every level.** Positions count cells inside one 32^3 mesh: a chunk (cell = 1 block) or one layer of a tile (cell = `2^level` blocks, `MAX_LOD_LEVEL` = 4, so 16 blocks). The level, the tile origin and the world bounds (Y -512..512, X and Z far beyond) never enter the quad; they go into the per-draw origin (point 3), computed in `f64` on the CPU as today. More levels (phase 4) change nothing. Only a mesh wider than 32 cells per axis would need 6-bit fields: then size moves to word 1 (16 free bits), position takes 3 of the 4 free bits of word 0.

**2. Mesher output stays graphics-free.** `vox-world` owns the layout: `ChunkQuad(pub [u32; 2])` with named shift and width constants, a `const fn` constructor and accessors. `ChunkMesh` becomes `quads: Vec<ChunkQuad>` plus `face_quads: [u32; 6]`; vertices and indices go away, `face_index_range` becomes `face_quad_range`. Quads stay grouped by face in `Face::ALL` order, so per-direction culling is unchanged. No `ash`, no `bytemuck`: the renderer writes the words with `to_le_bytes`, as it writes vertices today.

**3. Drawing: vertex pulling, one pool, per-draw data.**
- **One mesh pool:** one host-visible `STORAGE_BUFFER` of `MESH_POOL_BYTES` = 64 MiB (8 M quads; the maximum settings need about 12.5 MiB of payload). It stays under the 128 MiB `maxStorageBufferRange` every device has. Memory type as today; device-local memory with staging is a separate, measured step.
- **Sub-allocator: a buddy allocator over the pool**, in quads, blocks from `MIN_BLOCK_QUADS` = 32 (256 bytes; a level-4 tile has 23 to 45 quads) up to 131,072 quads (1 MiB, above the largest possible mesh of 98,304 quads, the checkerboard). Power-of-two free lists, split on allocation, merge with the buddy on free, O(log n) both ways, never defragmented, never grown. A pure, GPU-free module with unit tests. A full pool is a new `RenderError::OutOfMeshMemory`; the previous mesh is kept, as for any upload error today.
- **One shared index buffer** of the pattern `4q + {0, 1, 2, 2, 1, 3}` *(as built: `{0, 1, 2, 0, 2, 3}`, the old mesher's order for corners that go round the quad)* for 98,304 quads (2.25 MiB, built once). A draw uses `vertexOffset` = 4 x the first quad of its range in the pool, so `gl_VertexIndex >> 2` is the quad and `& 3` the corner. Four vertex shader runs per quad, as today. Index values stay below 393,216, far under the guaranteed `maxDrawIndexedIndexValue` of 2^24 - 1.
- **Per-draw data in a storage buffer**, one region per frame slot, written by the CPU after the slot's fence wait: `vec4 origin` per draw (tile origin relative to the camera in `xyz`, cell size in `w`; the same values the push constant carries today). The shader reads it with `gl_InstanceIndex`; every draw has `instanceCount` 1 and `firstInstance` = its draw number. Per draw, not per mesh, because the camera-relative origin changes every frame and the CPU already walks the meshes for culling.
- **Commands:** the CPU keeps frustum and per-direction culling and writes one `VkDrawIndexedIndirectCommand` per visible range (at most `MAX_DRAWS_PER_MESH` = 3 per mesh) into the slot's command region. Caps: `MAX_MESHES` = 8,192 (`set_tile_mesh` beyond it is an error), so at most 24,576 commands, 36 bytes each with the draw data, under 1 MiB per slot and under the 65,535 `maxDrawIndirectCount` guaranteed with `multiDrawIndirect`. *(Changed by 0020: one water draw per mesh more, `MAX_DRAWS` = 32,768.)*
- **Submission:** with `multiDrawIndirect` and `drawIndirectFirstInstance`, one `vkCmdDrawIndexedIndirect` with `drawCount` = the number of commands. Otherwise a CPU loop issues one `vkCmdDrawIndexed` per command from the same array: direct draws honour `firstInstance` in Vulkan 1.0 without any feature, and a loop of single indirect draws would need `drawIndirectFirstInstance` and buy nothing. Same shader, same data, one pure function picks the path from the features.

**4. Freeing without driver calls.** A replaced or removed mesh retires its pool range, stamped with the frame count as today (`Retired`). Once per frame, after the slot's fence wait, the ranges proven finished go back to the buddy allocator. No per-mesh buffer, no per-mesh `vkFreeMemory`, no fence poll on retire. A release is a few list operations; a crossing of about 260 meshes costs microseconds, so no per-frame budget is needed. Writing a new mesh into a free range while the GPU reads other ranges is safe: a range is free only after every frame that could read it has finished. Mesh allocations drop from about 3,080 to a fixed 4 (pool, index buffer, two frame-slot buffers).

**5. The shader contract** (`interface/chunk.rs`, `assets/core/shaders/chunk.vert` and `chunk.frag`, the shader check):
- **No vertex inputs.** The chunk interface has no attributes and no vertex stride; the check must accept that.
- **Set 0 gains two read-only storage buffers for the vertex stage:** binding 2 `readonly buffer Quads { uvec2 quads[]; }`, binding 3 `readonly buffer Draws { vec4 origin[]; }`. One descriptor set per frame slot (bindings 0 and 1, the textures, are the same in both). The check gets `ResourceKind::StorageBuffer` and rejects any write to it (vertex-stage stores need an optional feature).
- **Push constants shrink to 96 bytes:** matrix 0..64, fog 64..80, fog colour 80..96. The per-mesh origin push goes away.
- The placement rule stays: a vertex lies at `origin.xyz + corner * origin.w`, inside the tile box, faces not turned. Texture coordinates are unchanged. *(Changed by 0019: the `Draws` entry is `struct Draw { vec4 origin; vec4 cell; }`, 32 bytes, and a vertex lies at `origin.xyz + corner * cell.xyz`.)*
- A Rust reference unpack in `vox-render` (the same arithmetic as `chunk.vert`) is tested to give, for every quad of the test chunks, the four corners and winding the old mesher produced. Packs written for the 6-byte vertex stop loading with a `RenderError::Shader` that names the missing interface; no third-party pack exists yet.

## Steps (roadmap phase 3)
Measurements follow the roadmap rules: 3 alternating runs before and after, `--route` at horizons 2048 and 4096, plus `cargo bench -p vox-world --bench mesh` for 3b.

| Step | Content | Crate, agent | Done when |
|---|---|---|---|
| 3b | `ChunkQuad` and the packed mesher; the renderer expands quads to the old vertices and indices at upload (a temporary adapter, deleted in 3d) | `vox-world`, `vox-render` upload only; world-dev | mesh bytes = 8 x quads (test); `mesh_reused/terrain_seed_1` and `mesh_reused/checkerboard` not slower beyond noise; start view pixel-identical at radius 8 and 12; `docs/crates/vox-world.md` updated |
| 3c | Buddy allocator as a pure module, not wired (`expect(dead_code)` until 3d) | `vox-render`; render-dev | unit tests: split, merge back to one block, full pool, no overlap over 100,000 random operations against a reference model; an ignored timing test shows under 1 us per allocation and per free |
| 3d | Pool, shared index buffer, per-draw storage buffer, the new shader contract, range retirement, the direct-draw loop; adapter removed | `vox-render`, `assets/core/shaders`; render-dev (strongest model) | triangles per level identical and start view pixel-identical; GPU chunk pass within +10 percent of 0.21 to 0.49 ms; mesh payload at the maximum below 15 MiB (from 74.7); mesh allocations 4 (from about 3,080); `remove_tile_mesh` plus release under 5 us per mesh (from about 80); **worst flying frame on the route at most 11.1 ms at 2048 and 4096 in all 3 runs** (from 16 to 474 ms), or a probe shows the remaining spike lies outside the renderer and it is filed; validation layer clean on one debug run; `vox-render.md`, `vox-render-vulkan.md`, `interface/chunk.rs` docs updated; 0007 marked superseded |
| 3e | The multi-draw-indirect path and the feature check | `vox-render`; render-dev | `draw_calls` = 1 per frame on the development GPU; CPU recording time (new timing in the run summary) equal or lower at 4096; the path choice is unit tested; the direct loop stays as the fallback |

Order: 3b and 3c in parallel (different crates, no shared file). 3d needs both. 3e needs 3d. 3d is one author: the pool, the shader contract and the retirement touch the same files.

## Reasons
- 48 to 8 bytes per quad is 6 times less mesh memory and upload traffic, for the same triangles. The spike fix comes from the pool: freeing becomes list work, not driver work.
- Vertex pulling with `gl_InstanceIndex` as the draw number is the only way to reach per-draw data that works on plain Vulkan 1.0 with the same shader on both submission paths.
- A buddy allocator is about a hundred lines, merges free space without a defragmenter and is easy to test. Its waste (under 2 times, a quarter on average) is cheap with a 64 MiB pool and 12.5 MiB of payload.
- Per-draw origins written by the CPU keep today's `f64` camera-relative precision with no shader arithmetic on large numbers.

## Rejected
- **Instanced 4-vertex quads with a per-quad instance attribute** (Vercidium's step): `gl_InstanceIndex` is then the quad, so the mesh's origin needs `gl_DrawID` (Vulkan 1.1 or an extension) or an instance offset per draw (`drawIndirectFirstInstance`, optional, no fallback). Instances of 4 vertices are also reported to run poorly on some GPUs (not measured here).
- **Six vertices per quad without an index buffer:** 1.5 times the vertex shader work for a 2.25 MiB saving.
- **The mesh slot inside the quad:** the renderer would patch world data at upload and spend the spare bits.
- **Per-mesh origin in the storage buffer plus a split camera position in push constants:** saves a per-frame write of 16 bytes per draw, but needs 128 of 128 push bytes and integer camera math in every pack.
- **Keeping 6-byte vertices in a pool:** fixes the spike but keeps 48 bytes per quad, so the pool would need about 150 MiB at the maximum settings.
- **TLSF:** tighter fit, more code; take it only if measured waste pushes the pool past 75 percent. **Segregated free lists without merging:** fragment with no defragmenter. **VMA:** a C++ dependency for one pool. **Growing the pool or defragmenting:** not needed at 5 times headroom.
- **A per-frame free budget on the old model, or freeing in batches:** treats the symptom; per-mesh allocations would stay near the 4,096 limit.
- **GPU culling writing the commands, mesh shaders, device-local memory with staging:** not needed for the measured problem; decision 0015's triggers still apply.

## Risks
- naga must emit read-only storage buffers that Vulkan 1.0 accepts (SPIR-V 1.0 `BufferBlock`, not the `StorageBuffer` class that needs an extension). Check first in 3d with one shader and the validation layer; if naga cannot, require `VK_KHR_storage_buffer_storage_class` and say so in the error.
- Host-visible memory read by a discrete GPU crosses the bus every frame, as the vertex buffers do today; the GPU pass is 0.5 ms, so it is accepted until measured otherwise.
- The 474 ms spike may have a second cause; 3d's acceptance asks for a probe if it remains.
- Shader packs that move vertices must still stay in the tile box.
