# Performance findings for the far-world and 90 FPS goals

Status: research note, read-only. No engine code was changed. Builds on `voxel-rendering-techniques.md` (not repeated here) and on decision 0015.

How to read this: **read** means the page or README was opened in this session; **snippet** means only the search result text was seen; **carried** means it is in `voxel-rendering-techniques.md`, read in an earlier session, not re-read now. Numbers are the source's own unless marked "our estimate". Verdicts are suggestions for the conductor.

## 0. Our reference points (from the repo)

- Index type is `u32` (`crates/vox-render/src/vulkan/renderer.rs`, `vk::IndexType::UINT32`).
- A mesh costs about **48 bytes per quad**: 4 vertices of 6 bytes plus 6 indices of 4 bytes. Source: `docs/benchmarks.md`, baseline row `mesh/terrain_seed_1` (232,704 bytes for 4,848 quads).
- Greedy meshing of one 32^3 terrain chunk: about 220 us single-threaded, 364 us for a solid chunk (same row). The machine is the development PC, not comparable to the sources below.
- Removing a mesh from the renderer costs about 80 us (decision 0015, S7). A camera crossing a level border drops about 260 meshes in one frame (about 25 ms).

## 1. Ranked table

| # | Idea | Source(s) | Expected gain for us | Effort | Status | Verdict |
|---|---|---|---|---|---|---|
| 1 | Sub-allocate all meshes from a few large buffers, draw with indirect commands, free without per-mesh driver calls | cgerikj README (read); VMA README (read); Vulkan MDI sample (snippet); vulkan-guide GPU-driven page (snippet) | Likely removes most of the 25 ms churn frame (hypothesis: the per-allocation free is the cost). Steady-state FPS gain unknown, draw calls were measured not to matter | Medium | read + snippet | **do next** (for the churn spike) |
| 2 | Binary greedy meshing: 8-byte packed quads, vertex pulling | cgerikj README (read) | Mesh memory about 48 B to 8 B per quad (about 6x less; our estimate). Build time 50 to 200 us per chunk on a Ryzen 3800X (author). No triangle reduction | Medium-high (new mesher and shader) | read | maybe, after measuring upload and build share |
| 3 | Mesher scans only from each column's lowest to highest solid block (height bounds) | Vercidium "further optimisations" blog (read) | Part of the 0.89 to 0.48 ms step, not separated from the other changes. Our terrain sits in 8 to 24 blocks of height, so gain is probably modest (our estimate) | Low | read | maybe |
| 4 | Flat arrays, neighbour references fetched once per chunk, precomputed indices, inlining | Vercidium "voxel world optimisations" blog (read) | Author's steps: 20%, 10%, 5%, 3% of CPU mesh time (2019, C#). We already use flat arrays and neighbour-aware meshing | Low | read | maybe (check against a profile first) |
| 5 | 4-byte packed vertex (6-bit position per axis, texture, health, normal) | Vercidium blog and repo README (read) | Our vertex is already 6 bytes; a third less vertex memory. No GPU time figure | Low-medium | read | maybe, only with idea 2 |
| 6 | Hi-Z occlusion culling of chunks or tiles against last frame's depth | vidar.games Hi-Z post (snippet, 2026-11-08); Voxy traversal (DeepWiki snippet); CGIP 2025 two-pass HZB (snippet, abstract) | Unknown. In a Unity city scene the author reports 1,953 drawn objects against 12,364 (object counts, no frame times) | High | snippet | skip now (keep the decision 0015 trigger) |
| 7 | GPU compute culling that writes indirect commands | Vulkan MDI sample (snippet); Voxy MDIC pipeline (DeepWiki snippet); WoWee PR #45 (snippet) | CPU-side only. Needed far beyond our mesh count (decision 0015 trigger: over 3,000 meshes) | Medium-high | snippet | maybe later (trigger) |
| 8 | Coarse LOD first, then finer; nearest first inside each ring | Distant Horizons 1.16.5 release notes (snippet); DH forum answer (snippet) | Faster fill of the far rings. Our streaming is already nearest first, this changes the order | Low | snippet | maybe |
| 9 | Hide T-junction cracks by making quads about 1 px larger and computing vertices in eye space | cgerikj README (read) | Cracks hidden at no geometry cost. Our LOD uses skirts instead (decision 0015) | Low | read | maybe, only if window checks show cracks |
| 10 | Mesh simplification and clustered continuous LOD (clusterlod.h) | meshoptimizer README (read; the algorithms themselves not read) | For non-block meshes (models, mobs). Blocks stay on the block tiles | Medium | read (README only) | skip for tiles; maybe later for mod models |
| 11 | Store generated LOD data on disk | DH forum answer (snippet) | Saves regeneration time; decision 0015 rejects it, the generator is cheap | Medium | snippet | skip |
| 12 | Sparse voxel octree or DAG for far terrain | Whigham blog 2013 (snippet); Aokana (carried); Arnebäck thesis and FCC page (snippet, GI context) | Memory, not frame time. Octree depth grows with planet scale (author's point) | High | snippet / carried | skip (heightmap tiles are in place; no caves yet) |
| 13 | Geometry clipmaps for terrain | Hoppe, geomclipmap.pdf (snippet, abstract) | Heightfield only, cannot show block textures on the same path | High | snippet | skip (same reason decision 0015 rejects heightfield raymarching) |
| 14 | Transvoxel stitching for smooth terrain | transvoxel.org (snippet); Jerome notes (snippet); Lengyel PDF (snippet) | None for blocks. Smooth LOD is rejected in decision 0015 | High | snippet | skip |
| 15 | Mesh shaders | niagara README (read: an experiment repo, no numbers); earlier note: NVIDIA-specific | Unknown. Vendor support not checked now | High | read (README) | skip |
| 16 | Cave visibility graph | Tommo (carried); Sodium source (not read) | Large underground only. No caves exist | Medium | carried | skip (decision 0015) |
| 17 | Shadow and AO costs (cascades, SSAO, voxel cone) | none searched; DH forum answer mentions a cheap SSAO-like pass (snippet) | Unknown | - | not searched | open |
| 18 | Async uploads on a transfer queue, ring buffers | none searched; VMA README mentions thread safety only | Unknown | - | not searched | open |

## 2. Huge view distances (Distant Horizons, Voxy, related)

- **Distant Horizons, design** (snippets only; the GitHub repo `distant-horizons-team/distant-horizons` returned 404, so the GitLab release page is the source):
  - Release 1.16.5-a1.4 notes: the back end moved to a quadtree; LODs are generated at low detail first, then higher detail; the buffer builder is multi-threaded; simple culling LODs were added. https://newreleases.io/project/gitlab/distant-horizons-team/distant-horizons/release/1.16.5-a1.4 (snippet)
  - A 2024 forum answer from a developer: the LOD area is drawn as its own layer before the real chunks to keep float precision, the detail halves at each step (about twice the distance per step), and each detail level is stored in a database. https://www.answeroverflow.com/m/1235859250388008970 (snippet). Our camera-relative drawing (S1) already covers the precision part.
  - Relevance: the quadtree, the halving per ring and the camera-relative precision are already in decision 0015. New: coarse-first generation (idea 8). Storing LODs on disk is rejected (idea 11).
- **Voxy** (Minecraft LOD mod): the GitHub read of `MCRcortex/voxy` gives only its one-line description (read). The design comes from DeepWiki pages of two forks (snippets, auto-generated, not read): a GPU traversal of the LOD tree with a Hi-Z buffer, compute shaders that write draw commands, and one shared geometry buffer read by the shaders. https://deepwiki.com/m3t4f1v3/voxy/3-rendering-architecture (snippet)
- **Vercidium** (C#, Sector's Edge, 2019 to 2020). The written posts are the usable source; his videos are summarised in [vercidium-videos.md](vercidium-videos.md):
  - "Voxel World Optimisations" https://vercidium.com/blog/voxel-world-optimisations/ (read). Chunk meshing of one 32^3 chunk fell from 5.15 ms to 0.89 ms single-threaded; 807 chunks from 4158 ms to 722 ms. Packs a vertex into 32 bits. Meshes runs along X and Y, not full greedy.
  - "Further Voxel World Optimisations" https://vercidium.com/blog/further-voxel-world-optimisations/ (read). 0.48 ms per chunk (54% faster). Per-column min and max height arrays let the scan skip air; the loop order changes so that the innermost step is one array index. Multiplications per chunk fall from 65,536 to 1,056 (author's count).
  - Repo README https://github.com/Vercidium/voxel-mesh-generation (read via GitHub). Its runs-based merge gives about 20% more triangles than greedy and runs about 390% faster (author's claim). 12-thread table: 799 chunks in 421 ms single, 110 ms multi-threaded. The repo says it is outdated; the newer one is https://github.com/vercidium-patreon/meshing (read: a standalone greedy mesher, no numbers in the README).
  - Relevance: CPU meshing cost only. Our mesher is already flat and neighbour-aware. Use these as a checklist when the profile shows the mesher (ideas 3 and 4).

## 3. GPU-driven rendering, indirect draws, occlusion

- **One big buffer, one indirect draw** (cgerikj binary greedy meshing, read): all chunks are drawn in one call with an indirect multi-draw; faces facing away from the camera are not drawn. https://github.com/cgerikj/binary-greedy-meshing
- **VMA** (read, README only): the library hands out ranges of a few large memory blocks, respects alignment, and is thread-safe; the README says the number of memory blocks is limited, which is the reason for sub-allocation. Our decision 0007 is the same constraint (4,096 allocations). https://github.com/GPUOpen-LibrariesAndSDKs/VulkanMemoryAllocator (the virtual-allocator chapter was not read)
- **Vulkan sample** "Multi-draw indirect" (snippet; the page read was rate-limited): draw generation and frustum culling move to the GPU. https://docs.vulkan.org/samples/latest/samples/performance/multi_draw_indirect/README.html
- **Vulkan guide, GPU-driven engines** (snippet): one vertex buffer and one index buffer for the whole scene, with per-draw base offsets. https://github.com/vblanco20-1/vulkan-guide/blob/master/docs/gpudriven/gpu_driven_engines.md
- **Indirect buffer hazard** (WoWee PR #45, snippet, a hobby renderer): a host-mapped indirect buffer read while the GPU still uses it caused a race, as the author reports. Relevance: keep per-frame indirect buffers and barriers in mind. https://github.com/Kelsidavis/WoWee/pull/45
- **Hi-Z for chunks** (vidar.games, 2026-11-08, snippet; Unity URP): copy depth to a small texture with mips, test chunk boxes first, then objects. City scene: 1,953 drawn against 12,364 objects. Object counts only, no GPU time. https://vidar.games/posts/hiz-chunk-culling/
- **Two-pass HZB for dynamic voxel scenes** (CGIP 2025, snippet, abstract only, no numbers). https://doi.org/10.1109/cgip66596.2025.00009
- **Aokana** (carried): chunk selection pass, Hi-Z on 8x8 tiles with a re-test pass, a sparse voxel DAG. https://arxiv.org/html/2505.02017 (the snippet this session agrees with the earlier note)
- **Niagara** (Zeux, read: README only): an experiment repo for GPU culling, cone culling, occlusion culling and mesh shading. No numbers. https://github.com/zeux/niagara
- Our state: decision 0015 rejects indirect draws and Hi-Z now, with explicit triggers (over 3,000 meshes, or a submission cost above a quarter of the frame on the low-end device; or a measured hidden share above half the triangles).

## 4. Compact quads and meshing speed

- **Binary greedy meshing** (cgerikj, read): occupancy masks of 64-bit rows; faces culled 64 at a time; greedy merge with bit operations; chunks up to 64^3 with neighbour data.
  - Quad format: 4 bytes of 6-bit x, y, z, width, height and 4 bytes with the voxel type (8 bits used). Vertex pulling from a storage buffer.
  - Timing (author, Ryzen 3800X): 50 to 200 us per chunk; screenshot chunks 74 us single-threaded, 108 us in a pool. Version 2 is "several times faster" than version 1 (no multiplier given).
  - Our meshes: 48 bytes per quad. The format would cut mesh bytes about sixfold (our estimate). It does not reduce triangles, so GPU triangle time stays as it is.
- **Packed vertex** (Vercidium, read): position in 6 bits per axis, texture 5 bits, health 4, normal 3, in one 32-bit word; six vertices per quad. Our 6-byte vertex is already compact.
- **Quantisation tools** (meshoptimizer, read): 10-10-10 normals, half-float positions, index filtering. Useful only for imported models.
- Measured cost, to compare: the 220 us single-thread greedy chunk (section 0) is about 1 to 4 times the cgerikj range (74 us average is about 3 times), on a different CPU and chunk size. Not a like-for-like result.

## 5. Visibility and caves

- Cave culling by a per-chunk visibility graph (Tommo, carried): culls 50 to 99% of geometry inside caves; no gain on open terrain. Our world has no caves (decision 0015).
- Sodium's cave culling: the GitHub read of `CaffeineMC/sodium` returned the front page only. Not verified.
- A Reddit thread (2017, snippet) notes that stitched LOD can lose thin walls at coarse levels and that geomorphing needs no remesh. Low authority. A watch item for skirts and for any future mesh simplification.

## 6. LOD seams, skirts and popping

- Cracks: cgerikj hides T-junctions by making quads about 1 px larger and computing vertices in eye space (read). Our skirts (decision 0015) solve cracks differently; the S5 window check saw no cracks.
- Transvoxel (Lengyel 2009, snippet): transition cells between full and half resolution; the 512 sign cases reduce to 73 classes (Jerome notes, snippet). A smooth-terrain method, not for blocks.
- 0fps "A level of detail method for blocky voxels" (2018, snippet only; the read was rate-limited): describes POP-buffer style transitions for blocky voxels to avoid a visible jump. https://0fps.net/2018/03/03/a-level-of-detail-method-for-blocky-voxels/ Not read in full, so no claims are taken from it.

## 7. Far-terrain representations (octree, clipmap, DAG)

- Whigham 2013 (snippet): sparse voxel octrees need about 22 levels for a planet-sized cube; the author moved away from them for scale. http://johnwhigham.blogspot.com/2013/06/goodbye-octrees.html
- FCC/Chalmers comparison of octree and clipmap for voxel cone tracing (snippet): the clipmap uses less memory, the octree gives better detail. Context is global illumination, not terrain. https://www.fcc.chalmers.se/publication/comparing-a-clipmap-to-a-sparse-voxel-octree-for-global-illumination/
- Mfichman 2021 (snippet): caves are hard with heightmaps; voxel storage helps persistence and dynamic loading. Relevant to the caveat in decision 0015 section (a). https://blog.mfichman.net/2021/07/sparse-voxel-octrees.html
- Geometry clipmaps (Hoppe, snippet of the PDF abstract): nested regular grids around the viewer, refilled as the view moves. Heightfield only. https://hhoppe.com/geomclipmap.pdf

## 8. Shadows and AO

- Not searched in this session. One hint only: Distant Horizons uses a cheap screen-space AO pass for its LOD layer (forum answer, snippet). No cost numbers. Status: open.

## Open questions

1. Is the 25 ms churn frame really the driver's free call? A test: pool the meshes (no free) or free a bounded number per frame, then time the same border crossing.
2. Is mesh build on the critical path at all? Streaming runs on workers; mesh build matters for fill time and edits. Check the share before idea 2 or 3.
3. Can we use 16-bit indices for most meshes? A 32^3 checkerboard has far more than 65,535 vertices, so 16-bit needs a split or a fallback. Not measured.
4. Does ring-by-ring coarse-first generation (idea 8) fill the horizon faster than the current nearest-first order at the same worker count?
5. Hi-Z trigger: how many triangles are hidden on our real terrain at 2,048 blocks? Needs an occlusion experiment, not a source.

## Not verified

- Vercidium's "I Optimised My Game Engine Up To 12000 FPS" video: not used. A web search returned text from its YouTube page; I did not use it, per the owner's rule that the YouTube channel is paused. The written posts above stand in for it.
- Web channel: reads of three pages were rate-limited (see the source log), so the Hi-Z post, the 0fps LOD post and the Vulkan MDI sample are snippets only.
- Bobby mod: not searched.
- Voxy and Distant Horizons internals: snippets from DeepWiki and forum answers, auto-generated or secondary.
- Mesh shader vendor support: not checked in this session.
- Any GPU or frame-time number from an external source for our hardware: none exists in these sources.
- Shadows, AO and async upload costs: not searched.

## Source log

- Web search (Agent Reach `web search`, exa backend): several queries worked before the rate limit on `web read`. Their results are snippets. One query returned a YouTube page for the Vercidium video (excluded, see above).
- Web read (`web read`, jina backend): two Vercidium blog posts read. Three further reads (Hi-Z post, 0fps LOD post, Vulkan MDI sample) returned RATE_LIMITED with a retry wait of about an hour. All `web` calls were stopped after that.
- GitHub (`github read`, gh backend): read works. Read: vercidium-patreon/meshing, Vercidium/voxel-mesh-generation (outdated notice), MCRcortex/voxy (description only), cgerikj/binary-greedy-meshing, GPUOpen VMA, zeux/meshoptimizer, zeux/niagara, CaffeineMC/sodium (front page only). Not found (404): distant-horizons-team/distant-horizons. The GitHub search for voxel LOD renderers returned no items.
- Reddit (`reddit search`, opencli backend): one attempt returned no output within 100 seconds. Not retried. The Reddit items in this note came from web search snippets.
- YouTube: not used.
