# Vercidium videos: what they teach us

Status: research note. Read in full from the English subtitles through Agent Reach (the speaker's words, not a summary of someone else). No engine code was changed. Numbers are the author's own, from his demo scene; his hardware is not given. Where we have our own number, it is marked "ours".

## Video 1: "I Optimised My Game Engine Up To 12000 FPS" (2024-03-17, 12 min)

https://www.youtube.com/watch?v=40JzyaOYJeY. The demo draws a dense city-like voxel map with OpenGL. Each step below is cumulative.

| Step | What he does | His result |
|---|---|---|
| 0 | One mesh per 32x32x32 chunk instead of one draw per voxel | start 50 FPS, 115 M triangles (12 per voxel) |
| 1 | Skip faces between two solid voxels, then merge equal flat faces (greedy) | 1.2 M triangles after hidden-face removal; 2,500 FPS after merging |
| 2 | Pack a vertex into 32 bits: 6-bit x, y, z; 3-bit normal index; 7-bit texture id (was 28 bytes) | 24 MB to 3.4 MB; 4,000 FPS |
| 3 | Instancing: one 4-vertex triangle-strip quad as the base model; per face only one 32-bit instance word (5-bit position, 5-bit length, direction, texture). The vertex shader stretches and rotates the base quad | 3.4 MB to 580 KB (6x); 6,500 FPS |
| 4 | One huge buffer for all chunks, one `glMultiDrawArraysIndirect` command; per-chunk world position in a storage buffer indexed by `gl_DrawID` | 12,000 FPS (CPU stops being the limit) |
| 5 | Six meshes per chunk, one per face direction; draw only the directions facing the player | 14,000 FPS |
| 6 | The face direction moves into the per-mesh storage buffer, which frees 5 bits: greedy merging in both directions | 79 K triangles; 177,000 FPS |

His closing claim: the speed comes from fewer triangles and less memory. The video also says three more optimisations for massive terrain exist and points to another video (not identified yet).

### How it compares to us

| Idea | Us today | Verdict |
|---|---|---|
| Hidden-face removal, greedy merge | done (merge in 2 dimensions, tiles with skirts) | done |
| Draw only the face directions that face the camera (his step 5) | done (S2a/S2b, 27 to 29 percent fewer triangles, ours) | done |
| Compact vertices | 6 bytes per vertex, but 4 vertices + 6 indices (u32) = 48 bytes per quad (ours) | **step 3 is the open gain: about 8 bytes per quad or less** |
| Instanced quad with one data word per face | not done | **do, together with the next row** |
| One big buffer, one indirect draw, per-mesh data in a storage buffer | not done: one allocation and 1 to 3 draws per mesh | **do next** (also targets the 25 ms free spike) |
| Direction removed from the vertex via the per-mesh buffer | not applicable yet | follows from the two rows above |

Caveats. His scene is draw-call-bound (OpenGL, thousands of chunks). We measured at about 1,000 meshes that draw calls are not our bottleneck (ours, `docs/performance-notes.md`), so the steady-state FPS gain of indirect drawing for us is unknown until the mesh count grows with the horizon. The memory cut and the free-spike fix are real for us regardless. His vertex shader unpacks bits; ours would need the same, and the shader-pack contract in `docs/crates/vox-render.md` would change (a decision record first).

## Video 2: "A Game Engine Built For Optimisation" (Vercidium)

https://www.youtube.com/watch?v=i6VVegoRuy0. About cheap god rays (beams of sunlight), not terrain.

- Two common methods: a sky-box brightness mask blurred away from the sun (cheap, beams vanish when you look away) and per-pixel ray marching through the depth buffer (correct, very slow).
- His third method, 70 times faster than ray marching: place camera-facing-the-sun planes with a sun-coloured gradient at random positions near the camera; sample 16 shadow-map points around each plane; show it only at the edge of shadows (opacity peaks when 8 of 16 samples are lit, zero when all or none are); average each plane's opacity over about a second to stop flicker (transform feedback to the CPU, then a storage buffer read by the vertex shader).
- For us: a candidate for the sun-beam look of the first reference screenshot once we have shadows. Needs a shadow map first. Not before the lighting milestone.

## Not read

- The video the first one points to for massive terrain. A search by title found no match for it by this author; "Optimized Chunks with LODs in Unity (530,841,600 voxels)" (VulkanVX, `eD2M05ruWBM`) returned `NOT_FOUND` for subtitles.
- His written posts are summarised in `performance-findings.md`.
