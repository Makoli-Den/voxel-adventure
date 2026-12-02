# Benchmarks

Baseline of the chunk mesher and the terrain generator, measured with `criterion`.
The point is to have numbers to compare against before any optimization (see
`docs/performance-notes.md`: we optimize by measurement). Re-run on the same machine after
a change and compare against the table below.

## How to run

```powershell
cargo bench -p vox-world                 # all cases, release-like `bench` profile
cargo bench -p vox-world --bench mesh    # same, without the (ignored) unit tests
cargo bench -p vox-world -- mesh/solid   # one case, filtered by name
```

The sizes of the meshes are printed once at the start, before the timings. Criterion keeps
the previous run in `target/criterion` and prints the change against it on the next run.
Benchmarks are not part of CI (CI runs fmt, clippy and tests only). Close other heavy
programs while measuring.

The bench profile inherits the release profile from the workspace `Cargo.toml`:
`lto = "thin"`, `codegen-units = 1`, default `opt-level = 3`, no `target-cpu` flags.

## What each case measures

All cases use one 32x32x32 chunk (32,768 blocks). The input chunk is built outside the timed
closure; inputs and outputs go through `std::hint::black_box`. Source:
`crates/vox-world/benches/mesh.rs`.

| Case | Input | What it tells us |
|---|---|---|
| `mesh/empty` | all air | Fixed cost of walking the block array: iterator, `get`, `is_air`. |
| `mesh/single_block` | one block in the middle | Same walk plus six emitted faces; shows the cost of a nearly empty mesh. |
| `mesh/terrain_seed_1` | `generate_terrain(1, &blocks)` | The realistic case: hills, air above, solid below. |
| `mesh/solid` | every block solid | Maximum number of neighbour checks with almost no output (only the outer shell). |
| `mesh/checkerboard` | blocks where `x + y + z` is even | Worst case: no two solid blocks touch, almost every face is emitted. |
| `terrain/generate_seed_1` | seed 1 | Cost of generating the chunk (noise, column fill, allocating the chunk). |
| `mesh_reused/terrain_seed_1`, `solid`, `checkerboard` | same chunks | `build_mesh_into` on one warmed-up mesh: the steady state of a worker, without allocation. |
| `mesh_neighbours/terrain_seed_1` | the origin terrain chunk with all six neighbouring terrain chunks present | `build_mesh_with_neighbours_into` on a warmed-up mesh: the cost of looking into neighbouring chunks, to compare with `mesh_reused/terrain_seed_1`. |
| `terrain/generate_chunk_far` | `generate_chunk(1, ChunkPos::new(3, 0, -2), &blocks)` | Chunk generation away from the origin, with a negative coordinate. |

Throughput is set to the number of blocks in the chunk, so "blocks per second" counts air
blocks too; it is a way to compare cases, not a count of solid blocks processed.

## Machine

| | |
|---|---|
| CPU | AMD Ryzen 7 7700 8-Core Processor (8 cores, 16 threads, 3.8 GHz base) |
| RAM | 47.1 GB |
| OS | Windows 11 Pro 10.0.26300 |
| Compiler | rustc 1.99.1 (58cf8f9c3 2026-10-13), cargo 1.99.1 |
| Criterion | 0.7.0 (0.8.2 needs Rust 1.86, the workspace minimum is 1.85) |
| Power plan | not recorded |

## Baseline

Time per chunk is the criterion median of the typical run out of three consecutive runs
(the median of the three medians). The spread column gives the lowest and highest median over
the three runs. Blocks per second is `32,768 / time`.

| Case | Median | Spread over 3 runs | Blocks/s | Quads | Vertices | Mesh bytes | Vertex cap/len | Index cap/len |
|---|---|---|---|---|---|---|---|---|
| `mesh/empty` | 10.96 us | 10.87 - 11.11 us | 2.99 G | 0 | 0 | 0 | 0 / 0 | 0 / 0 |
| `mesh/single_block` | 11.62 us | 11.43 - 12.39 us | 2.82 G | 6 | 24 | 288 | 32 / 24 | 48 / 36 |
| `mesh/terrain_seed_1` | 220.2 us | 206.6 - 227.6 us | 149 M | 4,848 | 19,392 | 232,704 | 32,768 / 19,392 | 49,152 / 29,088 |
| `mesh/solid` | 363.8 us | 344.6 - 366.9 us | 90.1 M | 6,144 | 24,576 | 294,912 | 32,768 / 24,576 | 49,152 / 36,864 |
| `mesh/checkerboard` | 1.97 ms | 1.91 - 2.82 ms | 16.6 M | 98,304 | 393,216 | 4,718,592 | 524,288 / 393,216 | 786,432 / 589,824 |
| `terrain/generate_seed_1` | 35.72 us | 35.70 - 35.89 us | 917 M | - | - | - | - | - |

Mesh bytes are vertices x 6 plus indices x 4. Capacity against length is read right after
`build_mesh` returns: `Vec` doubling leaves 25 to 41 percent of the reserved space unused
(terrain: 19,392 of 32,768 vertices, 59 percent used; the used mesh is 232,704 bytes, the
reserved memory 393,216 bytes).

### Noise

- Criterion confidence intervals of a single run are narrow (about 1 to 3 percent wide).
- Between runs the medians moved more than the intervals suggest: `mesh/terrain_seed_1`
  206.6, 220.2 and 227.6 us (about 10 percent from lowest to highest), `mesh/solid` 344.6 to
  366.9 us (6 percent). Criterion itself flagged these runs as changed (p < 0.05). A difference
  under about 10 percent between two runs is therefore not a real change.
- `mesh/checkerboard` is the noisiest: 1.97, 1.91 and then 2.82 ms in the third run (47 percent
  higher) with 5 to 10 percent outliers per run. We do not know the cause (allocator behaviour
  for multi-megabyte vectors, CPU clocks, background load). Treat the 1.9 to 2.0 ms figure as
  the typical one and re-run before drawing conclusions from this case.
- `mesh/empty`, `mesh/single_block` and `terrain/generate_seed_1` are stable within 2 to 7 percent.

## Reading the numbers

Fitting two unknowns to the `solid` and `checkerboard` cases (both subtract the 11 us walk)
gives roughly 1.2 ns per neighbour check and 19 ns per emitted quad. For the terrain chunk
this predicts about 118 us of neighbour checks, 91 us of quad emission and 11 us of walk,
which sums to the measured 220 us. This is a model fitted to three measurements, not a
profile; it says where the time probably goes, not by how much to the percent.

**The model was tested and its main claim did not hold** (see the first experiment below):
making the neighbour check cheaper did not speed up the case that consists almost only of
neighbour checks. Treat the 54 percent figure as wrong. The fit mixed the neighbour test with
everything else that scales with the number of solid blocks (reading the block, branching
per face), so the neighbour check alone is much cheaper than 1.2 ns, probably because the
compiler already removes most of its bounds work. Only a profiler can say where the time goes.

## Experiments

Each experiment is run with three benchmark runs before and three after on the same machine,
and the change is kept only if the whole range of the new runs lies outside the range of the old
ones. This section records the ones that were tried, including those that were rejected, so that
nobody repeats them without a new reason.

### 1. Neighbour test by flat index: rejected

Replaced the per-face `LocalPos::offset` (three `checked_add_signed` calls and a bounds check) by
index arithmetic on the flat block array: the neighbour is `index +- 1`, `+- 32` or `+- 1024`,
with a border test on the coordinate. The mesh was identical, vertex for vertex (a test compared
it with a plain reference mesher on 11 chunks), and the code was about 30 lines longer.

| Case | Before (3 runs, median) | After (3 runs, median) | Verdict |
|---|---|---|---|
| `mesh/terrain_seed_1` | 221.6 - 232.0 us | 194.7 - 217.1 us | faster by 2 to 12 percent, wide spread |
| `mesh/solid` | 356.9 - 372.5 us | 360.1 - 388.5 us | no gain, probably slightly slower |
| `mesh/checkerboard` | 1.94 - 2.09 ms | 2.02 - 2.79 ms | no gain (one noisy outlier) |

The decision rule needed both the terrain and the solid case to be clearly faster. `mesh/solid`
is almost nothing but neighbour checks, and it did not improve, so the cheap check is not where
the time goes. Not kept: the extra code buys nothing that can be measured reliably.

### 2. Reusing the output buffers: kept

`build_mesh_into(chunk, &mut mesh)` clears the mesh (`Vec::clear` keeps the capacity) and fills
it; `build_mesh` is a wrapper around it with a fresh `ChunkMesh`. The new cases `mesh_reused/*`
call it on one mesh created and warmed up outside the timed closure, which is what a worker
thread that meshes chunks all day does. Compared inside the same three runs (medians of each run,
range lowest - highest, runs on 2026-11-21; this session the machine ran 5 to 10 percent slower
than at the baseline, which is why `mesh/*` here is higher than in the baseline table):

| Case | Fresh `mesh/X` (3 runs) | Reused `mesh_reused/X` (3 runs) | Change at the median |
|---|---|---|---|
| terrain_seed_1 | 249.1 / 238.1 / 224.9 us (224.9 - 249.1) | 212.1 / 210.1 / 212.4 us (210.1 - 212.4) | -11 percent, ranges do not overlap |
| solid | 383.6 / 394.7 / 385.8 us (383.6 - 394.7) | 360.4 / 359.6 / 359.0 us (359.0 - 360.4) | -7 percent, ranges do not overlap |
| checkerboard | 2.74 / 2.56 / 2.47 ms (2.47 - 2.74) | 0.92 / 0.93 / 0.98 ms (0.92 - 0.98) | -63 percent, ranges do not overlap |

The conductor repeated the measurement independently in three more runs of the same session,
with the same direction: terrain 234 / 252 / 235 us fresh against 212 / 210 / 211 us reused (10 to
16 percent faster, ranges apart), solid 397 / 399 / 394 against 366 / 360 / 354 us (8 to 10 percent),
checkerboard 2.04 / 2.86 / 2.02 ms against 0.98 / 1.01 / 0.92 ms (52 to 65 percent).

The terrain case passes the rule (more than 10 percent and outside the noise), though only just:
11 percent at the median, and the fresh case had a wide spread (225 to 252 us across the two
measurements). The fresh figure also differs between sessions: the baseline table has 209 to 232 us
for the same case, so against the earlier fresh figures the reused terrain case (about 211 us) would
look like no gain at all. Read the terrain gain as modest and the comparison as valid only within
one session. The reused runs were very stable (within 1 percent). The big winner is the checkerboard: with 4.7 MB of output,
allocating, growing and page-faulting fresh vectors was most of its time. The gain is the cost
of growing and touching new memory, so it only exists for a caller that keeps its buffers; a
caller that needs a fresh mesh each time gets nothing. Next steps that follow from this: reserve
a capacity estimate for the first call, and note that reused meshes of different sizes keep
the largest capacity they ever reached.

### 3. Chunks next to each other (2026-11-21)

`generate_chunk` samples the noise at world coordinates and `build_mesh_with_neighbours_into`
reads the neighbouring chunk for faces on the border (decision 0006). `build_mesh_into` is now
the same function called with no neighbours. Medians of each of three consecutive runs on a
quiet machine, before and after the change (same session; the machine was 5 to 15 percent
slower than at the baseline above, and drifted during the last run, see below):

| Case | Before (3 runs) | After (3 runs) |
|---|---|---|
| `mesh/empty` | 11.91 / 12.08 / 12.37 us | 11.56 / 12.24 / 13.74 us |
| `mesh/single_block` | 11.63 / 11.96 / 12.07 us | 11.96 / 13.10 / 14.19 us |
| `mesh/terrain_seed_1` | 254.3 / 262.1 / 262.8 us | 217.9 / 242.2 / 251.6 us |
| `mesh/solid` | 399.2 / 409.3 / 413.1 us | 407.0 / 429.9 / 442.1 us |
| `mesh/checkerboard` | 2.05 / 2.28 / 2.87 ms | 1.96 / 2.47 / 2.98 ms |
| `mesh_reused/terrain_seed_1` | 224.2 / 226.5 / 230.6 us | 206.9 / 208.9 / 233.5 us |
| `mesh_reused/solid` | 379.6 / 385.0 / 387.1 us | 353.5 / 370.6 / 375.7 us |
| `mesh_reused/checkerboard` | 0.98 / 1.04 / 1.34 ms | 0.95 / 0.96 / 1.18 ms |
| `mesh_neighbours/terrain_seed_1` | new case | 197.8 / 222.5 / 247.6 us (1,642 quads) |
| `terrain/generate_seed_1` | 38.7 / 39.1 / 40.3 us | 46.3 / 48.2 / 49.2 us |
| `terrain/generate_chunk_far` | new case | 46.1 / 49.8 / 51.9 us |

- **The existing mesher cases are not distinguishable from noise.** The `mesh_reused/*` ranges
  overlap or lie lower. `mesh/single_block` and `mesh/solid` look a little higher after (13.1 - 14.2
  against 11.6 - 12.1 us, and 407 - 442 against 399 - 413 us), but `mesh/empty`, which runs none of
  the changed code, also moved up in the same runs (13.7 us in the last run), and the interleaved
  `mesh_reused/solid`, the same work without allocation, was lower. With three runs and 5 to 15 percent
  of drift this cannot be settled either way. The common path (a neighbour inside the chunk) is the
  same code as before.
- **Neighbour-aware meshing costs nothing that can be measured here.** `mesh_neighbours/terrain_seed_1`
  (198 - 248 us) lies inside the range of `mesh_reused/terrain_seed_1` (207 - 234 us). The runs of
  the neighbour case are wide (the ranges are 25 percent apart), so a difference of a few percent
  would not show. Note that the two cases do not produce the same output: with its neighbours the
  chunk has 1,642 quads instead of 4,848 (its sides are mostly hidden by the stone next to it), so
  there is less to write while more border faces take the slower path. The two effects may cancel.
- **Terrain generation was about 20 percent slower right after this change** (38.7 - 40.3 to
  46.3 - 49.2 us, ranges do not overlap). The cause was a hypothesis until experiment 4 below
  measured it: the per-block work in `fill_column`, not the noise. A first version of the noise with
  `div_euclid` and `rem_euclid` took 61 - 74 us, so the shift and mask (valid because every cell
  size is a power of two, a const assertion guards this) were kept. The numbers in the table above
  are from before experiment 4; see there for the final ones.

### 4. Filling a column by layers: kept

`fill_column` first decided the block of every height with a four-way `block_for`, a saturating add
and a `LocalPos::new`. It now works out the layer boundaries once per column (stone below
`stone_end`, dirt up to `dirt_end`, one grass block), clamped to the chunk, and fills each layer with
a plain loop. Output is identical (all terrain tests and pinned numbers pass unchanged). Three runs
before and after in the same session (medians of each run, range lowest - highest):

| Case | Before (3 runs) | After (3 runs) | Verdict |
|---|---|---|---|
| `terrain/generate_seed_1` | 45.3 / 44.2 / 44.9 us (44.2 - 45.3) | 29.3 / 29.4 / 26.8 us (26.8 - 29.4) | 35 to 40 percent faster, ranges apart |
| `terrain/generate_chunk_far` | 44.8 / 45.8 / 47.8 us (44.8 - 47.8) | 29.2 / 30.1 / 27.8 us (27.8 - 30.1) | 33 to 42 percent faster, ranges apart |

Both cases pass the keep rule. The new figures are also lower than the 38.7 - 40.3 us of before the
multi-chunk change (measured an hour earlier, so only roughly comparable): the old code branched
per block as well.

## What this does and does not tell us

- One machine, one CPU (a desktop Ryzen with a large cache). An old low-end device, which is
  the real target, will behave differently, especially for the memory-heavy checkerboard case.
- Single thread. Chunk meshing is meant to run on worker threads; contention for memory
  bandwidth and for the allocator is not measured.
- One chunk size (32) and one terrain seed. Other seeds change the number of faces by tens of
  percent, not by orders of magnitude.
- `mesh/*` and `mesh_reused/*` mesh a chunk without neighbours (outside is air). Only
  `mesh_neighbours/terrain_seed_1` looks into neighbouring chunks, and only for one terrain
  chunk surrounded by terrain. A chunk at a different height, beside air or beside a chunk
  that is not loaded, takes other paths.
- The vertices are not uploaded to a GPU; the benchmark ends at the `Vec`s. Page faults and
  allocator work for the fresh vectors are included, because every iteration allocates a new mesh.
- The terrain generator benchmark includes allocating and zeroing the chunk (64 KiB).
- Noise between runs is around 5 to 10 percent, and up to about 45 percent for the checkerboard.

## Frame time against chunk count (2026-11-24)

Measured with `--view-radius N` (release build, window 1280x720 default, static camera at the start
position, nothing culled: every chunk with a mesh is drawn each frame, frame limit off, 7 s per run,
RTX 4070 SUPER, one run each, so treat as rough). `gpu` is the upper-bound figure of the metrics.

| Radius | Chunks | Quads | FPS | 1% low | CPU work avg | GPU avg |
|---|---|---|---|---|---|---|
| 2 | 25 | 52 k | 3186 | 365 | 0.22 ms | 0.09 ms |
| 4 | 81 | 151 k | 1515 | 294 | 0.56 ms | 0.49 ms |
| 8 | 289 | 507 k | 518 | 160 | 1.68 ms | 1.86 ms |
| 16 | 1089 | 1.84 M | 163 | 97 | 5.91 ms | 6.11 ms |
| 30 | 3721 | 6.18 M | 52 | 31 | 18.97 ms | 19.35 ms |

Findings: the frame time grows linearly with the chunk count (about 5 us per chunk, about
3 ns per quad), so the cost is per drawn triangle, not a fixed overhead. "CPU work" tracks
"GPU" because the game waits for the GPU; the CPU is not the bottleneck. Hence the way to
more frames is to draw less: cull chunks outside the view, drop faces that cannot be seen,
and reduce detail with distance (see docs/performance-notes.md).

### After chunk frustum culling (same setup, same day)

| Radius | Chunks | FPS before | FPS after | GPU before | GPU after |
|---|---|---|---|---|---|
| 8 | 289 | 518 | 1051 | 1.86 ms | 0.79 ms |
| 16 | 1089 | 163 | 448 | 6.11 ms | 2.22 ms |
| 30 | 3721 | 52 | 168 | 19.35 ms | 5.89 ms |

Note: the tables above were measured with the square area that existed before chunk streaming; `--view-radius` now means a circle (about 79 percent as many chunks), so later figures are not directly comparable.

At radius 16 the start view draws 365 of 1089 chunks. The camera looks along one direction,
so a view that sees more of the area gains less; a flight around the world is not measured yet.
The remaining cost is still per drawn triangle (1.2 M triangles at radius 16): the next steps
are skipping faces that point away from the camera and reducing detail with distance.

## Streaming while flying (2026-11-24)

`--fly 8` flies the camera sideways at 160 blocks per second (5 chunks per second, 4 times the
player's speed) for 8 seconds, release build, upload budget 4 per frame, one run per radius.
The first fill is the same as standing still: 44 ms (radius 8), 193 ms (16), 1.5 s (30).

| Radius | Flying: FPS | 1% low | 0.1% low | Worst frame | Standing: FPS | 1% low |
|---|---|---|---|---|---|---|
| 8 | 1809 | 328 | 191 | 12.7 ms | 2059 | 365 |
| 16 | 684 | 203 | 145 | 10.1 ms | 745 | 236 |
| 30 | 285 | 78 | 71 | 14.2 ms | 307 | 141 |

Streaming costs 7 to 10 percent of the frame rate while flying fast, and no frame is longer than
14 ms, so the budget of 4 uploads per frame does not cause stutter at these speeds. The
average job is about 0.5 to 0.6 ms on one of 15 workers and an upload about 0.11 ms. Not yet
measured: smaller budgets, a slower machine, and how far the camera can outrun the loading.

## Greedy meshing (2026-11-24)

`build_mesh_with_neighbours_into` now merges visible faces of the same block and direction in
one plane into rectangles (performance notes, item 8). The keep rule set beforehand: keep it
only if it gives fewer quads (cheaper to render) and is not more than about 2x slower to mesh.
Three consecutive runs of `cargo bench -p vox-world --bench mesh` for each version, same
machine, nothing else running; the table shows the median of the three run medians and the
lowest and highest run median. The old numbers come from the same binary built before the
change, run just before.

| Case | Per-face mesher | Greedy mesher | Quads before / after |
|---|---|---|---|
| `mesh/terrain_seed_1` | 262.3 us (249.9 - 322.5) | 185.4 us (182.6 - 186.4) | 4,848 / 760 |
| `mesh_reused/terrain_seed_1` | 224.9 us (220.8 - 294.7) | 187.5 us (183.6 - 191.4) | 4,848 / 760 |
| `mesh_neighbours/terrain_seed_1` (six neighbours) | 209.0 us (205.0 - 266.5) | 180.7 us (179.0 - 192.7) | 1,642 / 610 |
| `mesh/slab` (stone up to y = 8, new case) | not run | 108.2 us (107.8 - 109.4) | 3,072 / 6 |
| `mesh/solid` | 387.9 us (387.6 - 495.2) | 147.8 us (146.6 - 148.4) | 6,144 / 6 |
| `mesh_reused/solid` | 370.0 us (363.8 - 497.3) | 145.7 us (145.7 - 148.5) | 6,144 / 6 |
| `mesh/checkerboard` | 1.97 ms (1.96 - 2.32) | 2.55 ms (2.53 - 2.56) | 98,304 / 98,304 |
| `mesh_reused/checkerboard` | 0.93 ms (0.93 - 1.26) | 1.67 ms (1.65 - 1.74) | 98,304 / 98,304 |
| `mesh/empty` | 15.1 us (14.9 - 21.9) | 1.39 us (1.39 - 1.40) | 0 / 0 |
| `mesh/single_block` | 15.8 us (15.5 - 22.7) | 6.72 us (6.67 - 6.76) | 6 / 6 |
| `terrain/generate_seed_1` | 28.1 us | 27.7 us | unchanged |

- Terrain: 6.4 times fewer quads (4,848 to 760; with neighbours 1,642 to 610, 2.7 times) and
  `mesh/terrain_seed_1` is 29 percent faster to build (262.3 to 185.4 us). The reused-buffer
  variant, which is the one a worker uses, is 17 percent faster (224.9 to 187.5 us). Mesh bytes
  drop from 232,704 to 36,480. The quad counts are exact; the old runs had one slow run each
  (10 to 25 percent above the others), so the size of the time gain is not precise, and the
  reused figure is the more honest one. The rows for `mesh/slab`, `mesh_reused/solid` and
  `mesh_neighbours` come from the earlier greedy runs, before the empty-chunk early-out below;
  they were not re-run.
- Keep rule: fewer quads everywhere or equal (checkerboard cannot merge). No case is above
  2x the time of the per-face mesher now. The slowest is the checkerboard, where nothing
  merges: `mesh_reused/checkerboard` is 1.80 times (0.93 to 1.67 ms; the first greedy runs
  gave 1.65 times) and `mesh/checkerboard` 1.3 times (1.97 to 2.55 ms, not re-run). Greedy is
  kept.
- Empty and sparse chunks: the greedy mesher first made an empty chunk 6 times slower
  (92 us against 15 us) because it filled the mask for all 6 x 32 slices (196,608 cells).
  `solid_slices` now makes one linear pass that records which slices hold a solid block; an
  all-air chunk returns right after it, and slices without a block are skipped. Empty is
  1.39 us (11 times faster than the per-face mesher, 15.1 us) and a single block 6.7 us
  (2.3 times faster than 15.8 us). Chunks full of blocks pay the extra pass (about a microsecond
  or two, inside the noise of the solid and terrain figures).
- What made the first version too slow: it built a `LocalPos` for every cell and called the
  visibility test through the position (820 us for terrain, 3.3 times the old mesher,
  540 us for an empty chunk). Reading the block array directly with strides, walking the
  slice in memory order (the inner mask axis is the one with the smaller stride), and using
  the position-based test only on the border slice, gave the numbers above.
- The effect on frame time is not measured here; it needs the renderer (`--fly` or the
  stationary benchmark) and will be recorded when someone runs it.
- Texture layers per quad (2026-11-24, step S6a of decision 0013): `build_mesh*` now take a
  `FaceTextures` and look the layer up once per quad. One run of `--quick`, compared with the
  figures above: within noise (equal or slightly faster, the machine varied between sessions).
  `mesh/terrain_seed_1` 171.5 us (185.4), `mesh_reused/terrain_seed_1` 172.1 us (187.5),
  `mesh_reused/solid` 138.2 us (145.7), `mesh_reused/checkerboard` 1.62 ms (1.67),
  `mesh_neighbours/terrain_seed_1` 167.5 us (180.7). No same-session baseline was built.

### Frame time with greedy meshing (2026-11-24, release, standing still, same setup)

Command line for each row: `vox-game.exe --background --view-radius N` (release build, default
window size, 7 s, camera standing still).

| Radius | FPS before | FPS after | GPU before | GPU after | Triangles at radius 16 |
|---|---|---|---|---|---|
| 8 | 2059 | 3562 | 0.31 ms | 0.09 ms | |
| 16 | 745 | 1761 | 1.23 ms | 0.42 ms | 1.22 M to 0.26 M |
| 30 | 307 | 674 | 3.20 ms | 1.41 ms | |

The picture is identical to the per-face mesh (checked on a screenshot), as the coverage tests promise.

## Textured blocks (2026-11-24, step S7 of decision 0013)

The chunk shaders now sample the block texture array (one `texture()` call per fragment, UVs
derived from the position in the vertex shader) instead of a per-block colour. Command line:
`vox-game.exe --background --view-radius N` (release build, default window size, camera standing
still at the start position, 8 s per run, RTX 4070 SUPER). "Before" is `main` at the end of step S6
(palette colours), built from the same sources; before and after runs alternated, three each.
The figures are the run summaries' `gpu` (upper bound) and FPS.

| Radius | GPU before (3 runs) | GPU after (3 runs) | FPS before | FPS after |
|---|---|---|---|---|
| 8 (default) | 0.08, 0.09, 0.09 ms | 0.09, 0.09, 0.09 ms | 3596, 3545, 3545 | 3577, 3516, 3467 |
| 16 | 0.43, 0.43, 0.43 ms | 0.42, 0.42, 0.42 ms | 1746, 1735, 1740 | 1748, 1730, 1749 |

No measurable cost on this GPU: the differences are within the run-to-run spread, and the
summary prints the GPU time to 0.01 ms. The textures are 16x16 with five layers, so
they stay in the texture cache; a slow integrated GPU and larger packs (256x256 tiles) are not
measured yet, and distant terrain samples without mipmaps until step S8 (measured below).

### Mipmaps (2026-11-24, step S8 of decision 0013)

The block textures now have a full mip chain (built on the CPU with a 2x2 box filter),
sampled with `NEAREST` within a level and `LINEAR` between levels. Same command line,
machine and method as above; "before" is `main` at the end of step S7.

| Radius | GPU before (3 runs) | GPU after (3 runs) | FPS before | FPS after |
|---|---|---|---|---|
| 8 (default) | 0.09, 0.09, 0.09 ms | 0.09, 0.09, 0.09 ms | 3546, 3519, 3542 | 3512, 3538, 3579 |
| 16 | 0.42, 0.43, 0.42 ms | 0.43, 0.43, 0.42 ms | 1736, 1752, 1739 | 1737, 1728, 1717 |

No measurable cost on this GPU, although `LINEAR` between levels reads two texels instead of
one. A hypothesis, not measured: distant faces now read small levels, which are friendlier to
the texture cache, and that pays for the second read. The visible gain is the point: distant grass shows its average colour instead of a speckle of
single texels that changes as the camera moves. The chain adds a third to the texture
memory: for five 16x16 layers, 1700 bytes on top of the 5120-byte base level, built once
per upload. The slow-GPU caveat above still applies.

**Choosing the filters.** Screenshots of the same frame with three sampler settings (temporary
overrides, removed afterwards): `NEAREST` within a level with `NEAREST` between levels (NN),
`NEAREST` with `LINEAR` between levels (NL, chosen) and `LINEAR` with `LINEAR` (LL). Two
views at radius 16: the start position looking at the horizon (pitch -0.03) and a camera 3
blocks above the highest terrain (height 27, pitch -0.12). The figure is the share of
terrain pixels (the window below the panel) whose per-channel difference, converted to grey,
is 8 or more out of 255 (Pillow `ImageChops.difference`, then `convert("L")`).

| Views compared | Horizon | Low camera |
|---|---|---|
| NN vs NL | 1.1% | 1.6% |
| NL vs LL | 6.2% | 7.7% |
| NN vs LL | 8.8% | 10.8% |

`LINEAR` within a level softens textures visibly at middle distance; the mip mode changes
little in a still frame. NL is kept because it hides the line where one level hands over to
the next while the camera moves (not measured, the frames are stills).

## Fog and camera-relative drawing (2026-11-24, step S1 of decision 0015)

The chunk fragment shader now fades faces into the sky colour with the radial distance from
the camera (`smoothstep` from 60 percent of the fog end to the fog end, which lies
`(radius - 1.41) * 32` blocks away), chunks are placed relative to the camera, and the far
plane lies 1 block beyond the fog end instead of at 3000 blocks. Command line:
`vox-game.exe --background --view-radius N` standing still at the start position for 8 s, or
with `--fly 8` (flies sideways for 8 s, then quits); release build, default window size, RTX
4070 SUPER. The figures are the run summaries' `gpu` (upper bound, printed to 0.01 ms) and FPS;
runs alternated, three each.

**The fog shader alone.** The same build with and without a pack that replaces `chunk.frag` by
the fog-free one of `main` (`--pack DIR`), so culling and the far plane are identical:

| Radius | GPU without fog | GPU with fog | FPS without fog | FPS with fog |
|---|---|---|---|---|
| 8 | 0.08, 0.08, 0.08 ms | 0.08, 0.08, 0.08 ms | 3713, 3781, 3801 | 3813, 3721, 3746 |
| 12 | 0.22, 0.22, 0.22 ms | 0.23, 0.22, 0.23 ms | 2508, 2539, 2530 | 2551, 2543, 2554 |
| 16 | 0.43, 0.43, 0.43 ms | 0.43, 0.42, 0.43 ms | 1775, 1753, 1736 | 1754, 1762, 1766 |

No measurable cost: at most 0.01 ms at radius 12, the printing resolution (decision 0015 asks
for at most 0.01 ms at 8 and 5 percent at 16). One `length`, a multiply-add, a clamp, the
smoothstep polynomial and a `mix` per fragment.

**The whole step against `main`** (the far plane now culls the fully fogged outer ring: at the
start view, radius 8 draws 59 chunks and 71 k triangles instead of 67 and 80 k):

| Case | GPU before | GPU after | FPS before | FPS after | Worst frame before | Worst frame after |
|---|---|---|---|---|---|---|
| radius 8, standing | 0.09, 0.09, 0.09 ms | 0.08, 0.08, 0.08 ms | 3517, 3403, 3581 | 3655, 3597, 3754 | 9.7, 10.0, 10.6 ms | 8.7, 10.2, 9.7 ms |
| radius 12, standing | 0.22, 0.22, 0.23 ms | 0.22, 0.22, 0.23 ms | 2497, 2491, 2551 | 2497, 2474, 2501 | 9.6, 9.4, 10.1 ms | 9.8, 8.8, 10.0 ms |
| radius 16, standing | 0.42, 0.42, 0.42 ms | 0.43, 0.43, 0.43 ms | 1763, 1749, 1765 | 1749, 1709, 1757 | 9.5, 15.7, 8.4 ms | 9.5, 9.4, 9.1 ms |
| radius 8, `--fly 8` | 0.10, 0.10, 0.10 ms | 0.08, 0.08, 0.08 ms | 3395, 3281, 3398 | 3646, 3548, 3584 | 10.0, 9.9, 11.4 ms | 9.4, 9.7, 10.1 ms |
| radius 12, `--fly 8` | 0.21, 0.21, 0.21 ms | 0.23, 0.23, 0.23 ms | 2181, 2350, 2396 | 2400, 2462, 2466 | 10.1, 10.5, 9.4 ms | 8.6, 9.2, 8.5 ms |
| radius 16, `--fly 8` | 0.46, 0.45, 0.46 ms | 0.44, 0.44, 0.44 ms | 1635, 1663, 1662 | 1617, 1680, 1674 | 9.2, 9.4, 9.7 ms | 8.1, 10.1, 8.8 ms |

**Default radius.** Decision 0015 sets it to the largest of 8, 12 and 16 that keeps at least
2000 FPS standing and 1000 FPS flying here: radius 16 stands at about 1740 FPS, radius 12 at
about 2490 standing and 2440 flying, so `DEFAULT_VIEW_RADIUS` is now 12 (fog from about 203 to
339 blocks, 441 chunks loaded, filled in about 85 ms). On a slow GPU these figures do not hold;
step S9 measures one.

## Lua sandbox: build cost and state size (2026-11-24, step S4 of decision 0014)

`vox-mods` now depends on `mlua` 0.11.6 with Lua 5.4.8 compiled from source (`vendored`). The
game does not link `vox-mods` yet (`cargo tree -p vox-game -i vox-mods` finds nothing), so
the game's executable and its build are unchanged by this step. To see what the game will pay
in step S5, a tiny probe binary outside the workspace was built with the workspace's release
profile (`lto = "thin"`, `codegen-units = 1`) and the same `Cargo.lock`:

- **before:** `vox-mods` at `main` (S1), `main` calls `discover` on a folder;
- **after:** `vox-mods` of this step, `main` calls `discover`, then `ModHost::start`, and
  prints the statuses, the memory of each state and the messages.

Each build starts from an empty target folder with the crates already downloaded
(`cargo build --release --offline`); before and after alternated, three runs each.

| | Clean release build (3 runs) | Executable |
|---|---|---|
| before | 6.53, 6.45, 6.41 s | 333,824 bytes |
| after | 10.49, 10.39, 10.33 s | 743,936 bytes |

So Lua and `mlua` add about 3.9 s to a clean release build of a small binary and about
410 KB to the executable. After the security review the sandbox wraps most library functions
(and adds `memchr` for the plain `find`); one more clean build of the same probe took 11.07 s
(one run) and the executable grew to 813,056 bytes, so about 480 KB over the S1 probe. A clean build of the whole game takes far longer, so the share
will be smaller there; it is measured in S5, when the game links the crate. No CMake and no Lua
installation is needed: `cc` finds the MSVC C compiler that the Rust MSVC toolchain
requires, here without a developer command prompt (`cl` is not on the `PATH` of the shell
that built it). Not checked on a freshly installed machine.

**Memory of a state**, as counted by `mlua`'s allocator (`ModHost::used_memory`, the number
the `MAX_MOD_MEMORY` cap applies to), right after the entry script ran, no collection forced:

| Mod | Lua heap |
|---|---|
| empty entry script | 17,892 bytes (20,496 with the wrapped library of the first review) |
| the `hello` fixture (one `print`, one handler) | 19,073 bytes (21,741 with the wrapped library of the first review) |

This is the Lua heap only. The Rust side of each state (`mlua`'s bookkeeping, the hook and
log closures) is not counted; it is a few small allocations, not measured. Fifty mods would
need about 1 MB of Lua heap.

New crates in `Cargo.lock`: `mlua`, `mlua-sys`, `lua-src`, `luajit-src`, `which`, `bstr`,
`parking_lot`, `parking_lot_core`, `lock_api`, `scopeguard`, `rustc-hash`, `redox_syscall`.
`luajit-src` and `which` are build dependencies of `mlua-sys`'s `vendored` feature and are
compiled, but no LuaJIT is built; `redox_syscall` is only used on Redox and is not compiled
on Windows.

### Wall-clock overrun of single long-string instructions (2026-11-24, same machine)

The count hook checks the clock every `HOOK_INTERVAL` (1,000) instructions, so one call can run
past `MAX_CALL_WALL_TIME` (50 ms) by the time of that many instructions. That matters only for
single VM instructions whose cost grows with string length, which the count does not weigh.
Measured as one handler call after the strings were built at startup.

First measurement, with the 16 MiB cap of the first S4 draft, three runs each, debug and
release alike:

| Loop | Stopped by | Time of the call |
|---|---|---|
| `while true do end` | instructions | 0.6 to 1.1 ms |
| `local t = s .. s`, `s` of 2 MB | clock | 104 to 110 ms |
| `local t = s .. s`, `s` of 4 MB | clock | 206 to 209 ms |

The second review found a much worse instruction: `<` on two long strings full of `\0` bytes,
which Lua compares piece by piece with `strcoll`. The cap was lowered to 4 MiB, which keeps
every string under about 2 MB (building a string copies it). With the 4 MiB cap, three runs
each:

| Loop | Stopped by | Release | Debug |
|---|---|---|---|
| `while true do end` | instructions | 0.7 to 0.8 ms | 1.0 to 1.2 ms |
| `local t = s .. s`, `s` of 1 MB | clock | 67 to 69 ms | 66 to 72 ms |
| one `Z < Z`, `Z` = 0.95 M times `'a\0'` | (no loop) | 3.5 to 3.9 ms | 6.6 to 7.1 ms |
| one `Z < Z`, `Z` = 1.9 M times `'\0'` | (no loop) | 6.5 to 6.7 ms | 11.5 to 12.8 ms |
| `while true do local _ = Z < Z end`, `'a\0'` | clock | 0.69 to 0.70 s | 1.31 to 1.33 s |
| `while true do local _ = Z < Z end`, `'\0'` | clock | **1.25 to 1.27 s** | 2.35 to 2.39 s |

So the worst measured stall is about 1.3 s in a release build on this machine, about 25 times
the limit, before the mod is disabled; an old CPU takes longer. It is a one-time stall (the mod
is then off). The overrun is about `HOOK_INTERVAL` / (instructions per loop iteration) such
instructions, so a lower `HOOK_INTERVAL` or a lower cap shrinks it in proportion. Documented
as a residual risk for S7, which decides on the low-end device.

## Face groups in the mesh (S2a of decision 0015)

`ChunkMesh::face_quads` is filled once per face in `build_mesh_with_neighbours_into`, from the
growth of the index buffer while that face was meshed. The quads were already emitted face by
face, so the vertices and indices are grouped by direction with no change to the loops, and
`push_quad` is unchanged.

Method: `cargo bench -p vox-world --bench mesh` (full run, no `--quick`), three runs of the
code before (main, a second worktree) and three of the code after, alternating, on the same
machine. Medians of the three medians per case:

| Case | Before | After | Change | Runs before | Runs after |
|---|---|---|---|---|---|
| `mesh/empty` | 1.33 us | 1.32 us | -1.1% | 1.40 / 1.33 / 1.33 | 1.32 / 1.32 / 1.34 |
| `mesh/single_block` | 6.84 us | 6.63 us | -3.1% | 6.84 / 6.54 / 7.54 | 6.26 / 6.63 / 6.72 |
| `mesh/terrain_seed_1` | 182.3 us | 168.8 us | -7.4% | 182.3 / 177.3 / 205.0 | 168.8 / 170.0 / 167.9 |
| `mesh/slab` | 84.6 us | 83.6 us | -1.2% | 84.6 / 82.2 / 85.8 | 83.6 / 82.7 / 85.4 |
| `mesh/solid` | 140.5 us | 139.4 us | -0.8% | 147.0 / 137.5 / 140.5 | 139.4 / 141.3 / 139.2 |
| `mesh/checkerboard` | 2.87 ms | 2.73 ms | -4.8% | 2.87 / 2.55 / 3.04 | 2.73 / 2.82 / 2.62 |
| `mesh_reused/terrain_seed_1` | 176.0 us | 167.6 us | -4.8% | 176.8 / 174.5 / 176.0 | 167.6 / 194.2 / 167.1 |
| `mesh_reused/solid` | 139.7 us | 148.8 us | +6.5% | 139.7 / 137.3 / 143.0 | 138.9 / 204.8 / 148.8 |
| `mesh_reused/checkerboard` | 1.63 ms | 1.79 ms | +9.4% | 1.63 / 1.73 / 1.58 | 1.61 / 2.54 / 1.79 |
| `mesh_neighbours/terrain_seed_1` | 175.7 us | 173.6 us | -1.2% | 176.3 / 172.9 / 175.7 | 166.6 / 186.7 / 173.6 |
| `terrain/generate_seed_1` (control, code unchanged) | 26.5 us | 26.6 us | +0.5% | 26.4 / 26.5 / 36.5 | 25.6 / 26.6 / 27.8 |

Reading: the control moved 0.5 percent at the median but one of its runs was 38 percent above
the others, so a spread of that size is present in this setup. Seven of the ten mesh cases are
faster after (the terrain cases by 1 to 7 percent, which cannot be an effect of the change, so
it is noise or placement). The two reused cases that are slower at the median each owe it to a
single bad run after (204.8 us and 2.54 ms); their other two runs are within 1 to 7 percent of
the runs before (lowest runs: 138.9 vs 137.3 us, 1.61 vs 1.58 ms, which is +1.2 and +1.4
percent). So the criterion "within noise" is met in the sense that no case shows a difference
larger than the run-to-run spread, but the data cannot prove a cost below that spread; the
added work is three instructions per face (six times per chunk), not per quad.

## Per-direction culling (2026-11-24, step S2b of decision 0015)

The renderer draws, of each mesh in view, only the face directions the camera can be in front
of (one to three ranged draws per mesh instead of one draw of the whole mesh). Before is
`main` at the end of S1 and S2a (exported with `git archive` and built separately), after is
this step; release builds, default window size, RTX 4070 SUPER, start position.

**Picture.** One screenshot of each build at the start view (`--background --view-radius N`,
captured with `PrintWindow` after 4 s), compared pixel by pixel outside the HUD panel (the
full width below y = 300 and the strip right of x = 615, 356,700 pixels):

| Radius | Pixels that differ |
|---|---|
| 8 | 0 |
| 12 (default) | 0 |
| 16 | 0 |

Only the HUD numbers differ. One of the first radius-16 shots of the new build showed the
camera somewhere else (a different view, 216 instead of 224 chunks, its worst frame 22 ms); a
second shot of the same build, and a repeat of the old one, matched exactly. The terrain in
that shot was right, seen from another place, so it is not a rendering difference.
Hypothesis, not confirmed: the `--background` window received the focus once, the game
entered playing mode on that first focus event, and mouse or keys moved the camera.

**Triangles drawn** at the start view (HUD "Drawn" line, same shots):

| Radius | Chunks | Triangles before | Triangles after | Change |
|---|---|---|---|---|
| 8 | 59 | 71,354 | 51,810 | -27.4% |
| 12 | 132 | 155,918 | 111,650 | -28.4% |
| 16 | 224 | 261,848 | 186,244 | -28.9% |

Decision 0015 asks for at least 20 percent (expected 25 to 40): met. The camera stands above
the terrain, so all bottoms and the side faces turned away drop out; tops stay.

**Frame figures.** 8 s per run (`--fly 8` flies sideways for 8 s), the run summary's FPS,
`work` average and `gpu`, three runs each, before and after alternating. Median, then the
three runs:

| Case | FPS before | FPS after | Work before | Work after | GPU before | GPU after |
|---|---|---|---|---|---|---|
| radius 8, standing | 3559 (3499, 3559, 3635) | 3901 (3908, 3784, 3901) | 0.20 (0.20, 0.20, 0.20) ms | 0.18 (0.17, 0.18, 0.18) ms | 0.08 ms | 0.06 ms |
| radius 16, standing | 1675 (1719, 1675, 1615) | 2089 (2150, 2054, 2089) | 0.50 (0.49, 0.50, 0.53) ms | 0.39 (0.37, 0.39, 0.39) ms | 0.43 (0.43, 0.43, 0.44) ms | 0.29 ms |
| radius 8, `--fly 8` | 3555 (3560, 3555, 3485) | 3626 (3626, 3700, 3570) | 0.20 (0.20, 0.21, 0.20) ms | 0.19 (0.19, 0.19, 0.19) ms | 0.08 ms | 0.06 ms |
| radius 16, `--fly 8` | 1597 (1597, 1630, 1563) | 1980 (1980, 2019, 1941) | 0.53 (0.53, 0.53, 0.50) ms | 0.40 (0.41, 0.40, 0.39) ms | 0.45 ms | 0.30 ms |

FPS is not lower in any case (+2 to +25 percent), and `work` is lower, not higher. The GPU
time drops by about a third at radius 16 (0.43 to 0.29 ms standing), a little more than the
triangle count, while radius 8 is near the printing resolution. The lows moved within their
run-to-run spread (radius 16 flying, 0.1% low: 196 to 222 before, 182 to 220 after).

**CPU cost of the culling itself.** `work` includes `render_frame`'s wait for the GPU, so
the lighter GPU load hides the CPU side. An ignored timing test measures it apart:
`cargo test -p vox-render --release -- --ignored per_chunk_cpu_cost --nocapture`
(`vox-render/src/face_culling.rs`). It runs the renderer's per-chunk path over 197 surface
chunks (a circle of radius 8, one layer, face groups shaped like terrain: many tops, sides in
every direction, almost no bottoms) from a camera at the start height looking slightly down;
69 are in view and get 99 draws. Old path: relative origin, box, frustum test. New path: the
same plus `visible_ranges` and summing the drawn indices. Fastest of 14 rounds of 20,000
frames, three runs:

| Path | ns per mesh (3 runs) |
|---|---|
| old: frustum test only | 6.07, 6.15, 6.21 |
| new: frustum test and per-direction ranges | 8.22, 8.22, 8.26 |

About 2.1 ns more per mesh, 0.4 us per frame for 197 meshes, 0.2 percent of the 0.20 ms
`work` at radius 8: far below the 10 percent the decision allows. Not covered by the test:
the driver's cost of the extra `vkCmdDrawIndexed` calls (99 draws instead of 69 here, about
43 percent more). That part is only bounded by the frame figures above (`work` fell); it is
re-measured on a CPU-bound low-end device in S9.

## Vertical streaming by column span (2026-11-24, step S3b of decision 0015)

Development machine (RTX 4070 SUPER), release builds of `main` (before) and this step (after),
start view, 1280x720 window as the game opens it, alternating runs of 8 s each.

**Unchanged picture.** Every span is layer 0 today, so the loaded set and the meshes must not
change. The screenshots at the start view are pixel-identical outside the HUD panel at radius 8
and 12 (0 of 356,700 pixels differ). Drawn at the start view, before and after: radius 8, 59
chunks and 51,810 triangles; radius 12, 132 chunks and 111,650 triangles; loaded 197 and 441.

**Frame rate at radius 12** (three runs each):

| Case | FPS before | FPS after | `work` before | `work` after |
|---|---|---|---|---|
| standing | 3053 (3032, 3075, 3053) | 3075 (3026, 3075, 3081) | 0.25 ms | 0.25 ms |
| `--fly 8` | 2787 (2787, 2784, 2884) | 2848 (2848, 2839, 2885) | 0.27 ms | 0.27 ms |

Within the run spread. The column job (one layer plus the span scan) averaged 0.629 ms in a
`--fly 8` run at radius 12 with 15 workers.

**Edit that creates chunks.** An ignored timing test,
`cargo test -p vox-game --release -- --ignored the_cost_of_an_edit_that_creates_four_chunks --nocapture`
(`vox-game/src/editing.rs`), breaks block (0, -32, 0) under a streamed 3 x 3 area: the corner of
chunk (0, -1, 0), so the edit creates that chunk and the three behind its -X, -Y and -Z borders,
writes the block and remeshes the four chunks, as the game does on the main thread. Four is a
deliberate upper bound: in the game an edit creates at most 3 chunks (the hit block's chunk is
always present), so the game's worst case is cheaper than this. Median and
worst of 20 runs, three runs:

| Remesh of a missing neighbour | median | worst |
|---|---|---|
| generated (first version) | 1.69, 1.64, 1.65 ms | 1.95, 2.63, 2.11 ms |
| solid or air from the column's span, generated only outside the loaded columns | 0.91, 0.92, 0.86 ms | 1.10, 1.37, 1.13 ms |

The budget of decision 0015 is 2 ms, checked here on the development machine only; S9
re-measures it on the low-end device. Generating the up to five missing neighbours of each of
the four remeshed chunks (about 14 generations) was nearly half of the edit; reading the span
instead keeps the edit near 0.9 ms. The game logs every edit that created chunks
(`Edit: N chunks created, M remeshed in T ms`).

## LOD tile generation (step S4 of decision 0015)

`generate_lod_chunk` fills a chunk of 32 x 32 x 32 cells (cells of `2^level` blocks wide, at most 2 tall): one noise
sample per cell column, then one write per solid cell. A tile is meshed
alone (`build_tile_mesh_into`, solid bedrock chunk below), so its four sides become walls
(skirts).

Method: `cargo bench -p vox-world --bench mesh -- "generate_seed_1|generate_lod|lod_tile"`, one
full run (no `--quick`), nothing else running, seed 1, origin tile of the level. One run per
case, so there is no spread across runs; the control moved a lot against the older tables
(37 us here against 26 to 28 us in the sections above, same code), so only compare numbers
inside this table. The ratios to the control are indicative only: the control drifted by
about 35 percent against the older tables, which is larger than the differences between the
levels.

| Case | Median (range) | Notes |
|---|---|---|
| `terrain/generate_seed_1` (control, code unchanged) | 37.0 us (36.8 - 37.2) | one chunk, 1,024 samples |
| `terrain/generate_lod_level_1` | 45.4 us (45.2 - 45.5) | 1.23 x control |
| `terrain/generate_lod_level_2` | 39.5 us (39.3 - 39.6) | 1.07 x control |
| `terrain/generate_lod_level_4` | 32.6 us (32.5 - 32.8) | 0.88 x control |
| `mesh_reused/lod_tile_level_2` | 122.2 us (121.6 - 122.8) | 567 quads |

Reading: a tile costs about one chunk generation, as decision 0015 estimated. The noise cost is the
same 1,024 samples at every level; the finer levels fill more solid cells (level 1 reaches
rows up to about 12, level 4 only 0 and 1), which is a plausible reason why level 1 costs the
most (not isolated).
Generation plus mesh of a level-2 tile is about 160 us, near the 0.2 ms per tile of the
estimate.

Quads and skirts (the test `skirt_share_is_reported_and_below_the_adr_limit` prints them; a
skirt is a sideways quad on the tile's own border plane), seed 1, origin tile:

| Level | Quads | Skirt share |
|---|---|---|
| 1 | 787 | 18.9 percent |
| 2 | 567 | 14.3 percent (81 quads) |
| 3 | 320 | 17.5 percent |
| 4 | 31 | 96.8 percent |

Over 5 seeds and the 3 x 3 tiles around the origin the skirt share at levels 1 to 3 stays
under 26 percent (limit of the decision: 40), so neighbour-aware skirts are not needed. Level 4 is the exception in share only: with cells
of 16 blocks the whole tile is nearly flat (rows 0 and 1), so it is 23 to 45 quads over the same
tiles, and the share is meaningless; it is judged by its absolute cost. For comparison, a full
chunk of the same terrain is 760 quads. The outward half of the skirts is dropped at draw time
by the per-direction culling (S2b).

## Tile selection (step S6 of decision 0015)

One `select_tiles` call (the quadtree over the horizon disc, view radius 8), release build,
averaged over 49 cameras, three quiet runs read 25 to 29 us at 2048 and 51 to 52 us at 4096; one run during other work read 62 and 73 us (negative columns and tile borders included). Run with
`cargo test -p vox-game --release streaming::lod::tests::selection_cost -- --ignored --nocapture`.

| Horizon | Time per selection | Leaves |
|---|---|---|
| 2048 | 26 us | 927 |
| 4096 | 52 us | 1157 |

Far below the 1 ms the decision expected. The leaf counts are about 45 percent above the
estimate of the decision (650 and 800); see "S6 as built" in decision 0015.

## Tiles and reversed Z in the renderer (2026-11-24, step S5 of decision 0015)

Development machine (RTX 4070 SUPER), release builds of `main` (before, exported with
`git archive` and built apart) and this step (after), start view, the window as the game opens
it, alternating runs of 8 s each. The game still streams only full-detail chunks; tiles are
drawn only by the temporary check below.

**Picture at level 0.** Screenshots at the start view, compared outside the HUD panel (356,700
pixels): **3 pixels differ** at radius 8 and the same 3 at radius 12, isolated single pixels
on edges where two faces meet. With reversed Z switched off by a temporary edit (standard depth
on the same `D32_SFLOAT` buffer, everything else of this step in place) **0 pixels differ**, so
the tile path (cell size, mesh boxes, one map keyed by `TilePos`) is pixel-identical and the 3
pixels are depth ties at shared edges that the other depth mapping resolves the other way.

**Drawn at the start view.** The box of every mesh now spans only its vertices on Y (decision
0015 (c), applied to chunks too), so a few more chunks fail the frustum test and a few more top
groups fail the per-direction test; the picture does not change:

| Radius | Before | After |
|---|---|---|
| 8 | 59 chunks, 51,810 triangles | 56 meshes, 48,638 triangles (-6 percent) |
| 12 | 132 chunks, 111,650 triangles | 127 meshes, 106,904 triangles (-4 percent) |

**Frame rate** (three runs each, median first; the GPU column is the run summary's average):

| Case | FPS before | FPS after | GPU before | GPU after | `work` before | `work` after |
|---|---|---|---|---|---|---|
| radius 8 standing | 3337 (3393, 3337, 3290) | 3443 (3376, 3443, 3451) | 0.06 ms | 0.06 ms | 0.22 ms | 0.22 ms |
| radius 12 standing | 2618 (2632, 2617, 2618) | 2678 (2650, 2678, 2726) | 0.13 ms | 0.12 ms | 0.30 ms | 0.30 ms |
| radius 12 `--fly 8` | 2494 (2515, 2494, 2477) | 2580 (2580, 2568, 2581) | 0.16 ms | 0.13 ms | 0.33 ms | 0.31 ms |

Not lower anywhere; at radius 12 slightly higher, in line with the fewer triangles above (a
hypothesis: the runs do not isolate the cause). The radius-12 FPS of `main` here are lower
than in the S3b table above (same code), so compare only inside this table.

**Tiles next to chunks (temporary check, reverted).** A local edit uploaded level-2 tiles
(`generate_lod_chunk` + `build_tile_mesh_into` through `set_tile_mesh`) over every level-2 tile
around the camera that holds no loaded column, out to about 2,200 blocks, and filled the
remaining columns of the tiles that hold loaded ones with full-detail chunks, so tiles and
chunks meet along tile borders; fog off, far plane 4,000 blocks. With 423 tiles at radius 8
from the start view: 1,629 FPS, GPU 0.36 ms, last frame 77,144 triangles at level 0 and 181,578
at level 2 (`Run summary ... last frame triangles by level`). The screenshots show no crack
and no sky between chunks and tiles or between tiles; the 4-block walls of level-2 steps show
four texture repeats each (one per block), lined up with the chunks beside them; terrain up
to about 2,000 blocks away shows no z-fighting with reversed Z. The same far view with standard
depth forced differs in 884 pixels of the whole image and shows no visible fighting either:
level-2 faces are at least 4 blocks apart, more than the computed 2.5-block step at 2048, so
this scene does not provoke it.

## LOD streaming (2026-11-25, step S7 of decision 0015)

Development machine (RTX 4070 SUPER), release builds of `main` (exported with `git archive`
and built apart; its default radius was 12) and this step, start view, the window as the game
opens it (about 800 x 600), runs of 8 s each started with `--background` and a hidden console,
alternating between the cases (three rounds). FPS, 1% low, worst frame, GPU and triangles come
from the run summary (the triangles are those of the last frame, by level); meshes, MiB and the
fill time from the fill log line (`Streaming: ... loaded in ... ms (N meshes, X MiB)`). MiB is
the vertex and index payload of the streamed meshes, not the driver's allocation sizes. The
maximum case asks for `--view-radius 16 --horizon 4096`; the game lowers the horizon to 3328
for the mesh budget and says so on stderr.

| Case | FPS (median; runs) | 1% low | Worst frame | GPU | Triangles by level 0..3 (total) |
|---|---|---|---|---|---|
| `main` radius 12 standing | 2819 (2688, 2855, 2819) | 256-290 | 9.0-10.0 ms | 0.12 ms | 106,904 (level 0 only) |
| default (radius 8, horizon 2048) standing | 1898 (1898, 1927, 1865) | 239-250 | 10.5-12.3 ms | 0.31 ms | 72,994 / 63,350 / 43,848 / 16,208 (196,400) |
| radius 8, `--horizon 0` standing | 3142 (3083, 3142, 3474) | 228-281 | 9.5-11.0 ms | 0.06 ms | 48,638 (level 0 only) |
| maximum (radius 16, horizon 3328) standing | 846 (846, 815, 847) | 178-188 | 9.4-9.7 ms | 1.01-1.04 ms | 213,220 / 184,782 / 137,554 / 35,232 (570,788) |
| `main` radius 12 `--fly 8` | 2558 (2558, 2402, 2581) | 217-284 | 11.6-15.7 ms | 0.13 ms | about 110,000 |
| default `--fly 8` | 1762 (1762, 1713, 1807) | 190-232 | 13.9-15.6 ms | 0.30 ms | about 70,000 / 64,000 / 43,000 / 17,500 |
| maximum `--fly 8` | 826 (774, 828, 826) | 123-127 | 24.3-25.7 ms | 1.01-1.05 ms | about 213,000 / 186,000 / 140,000 / 35,000 |

| Case | Columns | Tiles | Meshes | Mesh MiB | Fill to the horizon |
|---|---|---|---|---|---|
| `main` radius 12 | 441 | 0 | 441 | not printed | 75-97 ms |
| default | 308 | 619 | 927 | 23.8 | 150-194 ms (median 190) |
| radius 8, `--horizon 0` | 197 | 0 | 197 | 5.4 | 41-48 ms |
| maximum | 996 | 1,827 | 2,823 | 74.7 | 641-655 ms (median 648) |

Average job on 15 workers: a column 0.53-0.61 ms, a tile 0.21-0.24 ms (the estimate was 0.2).
Uploads 0.08 ms each, 4 per frame shared by columns and tiles.

**Against the budget table of decision 0015 (e):**

| Budget | Default: limit / measured | Maximum: limit / measured |
|---|---|---|
| Triangles, full-detail area | 100 k / 73.0 k, met | 300 k / 213 k, met |
| Triangles, each LOD ring | 60 k / 63.4 k (level 1), 43.8 k, 16.2 k: **level 1 over by 6 percent** | 120 k / 184.8 k (level 1), 137.6 k (level 2), 35.2 k: **two rings over** |
| Triangles, total | 300 k / 196 k, met | 700 k / 571 k, met |
| FPS standing | 1500 / 1898, met | 600 / 846, met |
| `--fly 8` average / worst frame | 1000 / 16.7 ms; 1762 / 15.6 ms, met | 400 / 16.7 ms; 826 / **25.7 ms, worst frame missed** |
| Meshes | 1500 / 927, met | 3000 / 2,823 standing (2,913 uploads during the flying fill), met |
| GPU mesh memory | 64 MiB / 23.8 MiB payload only, unverified | 160 MiB / 74.7 MiB payload only, unverified |
| Fill time to the horizon | 1 s / 0.19 s, met | 3 s / 0.65 s, met |

The memory row counts vertex and index bytes, not what the driver allocates per mesh, so it is
not a verified GPU figure. Allocation count: at the maximum about 2,823 meshes are live and up
to about 260 more wait as retired buffers right after a level-border crossing, about 3,080
against the 4,096 `maxMemoryAllocationCount` Vulkan guarantees (decision 0007): the headroom is
about 1,000 allocations.

**Why the misses.**
- *Ring triangles.* The split ratio is `view_radius / 2`, so every ring is as many tiles wide as
  the full-detail circle is chunks: a ring's area, and its triangles, grow with the square of the
  radius (level 1: 63 k at radius 8, 185 k at 16, about 2.9 times). The per-ring limits (60 k and
  120 k) assumed a smaller growth; the totals, which set the frame time, are met. The skirts
  facing the camera (about half of a level's skirt quads, under 13 percent of its triangles,
  S4) cannot bring level 1 at radius 16 under 120 k, and neighbour-aware skirts are rejected in
  the decision. Left as measured; a ratio that does not grow with the radius, or per-ring limits
  that do, is a question for the decision, not for this step.
- *Worst frame flying at radius 16.* A temporary probe (reverted) timed the parts of a slow
  frame: the selection and the trackers take 0.4-0.7 ms; the frame where the camera crosses a
  level-2 border removes 68 columns and 191 tiles, and the renderer's `remove_tile_mesh` calls
  alone took 20-24 ms of it (about 80 us per mesh removed; when the GPU is still busy, the same
  cost moves into the next `render_frame`). Lighter crossings removed 68 columns and 18, 22 or 104
  tiles and took 11-17 ms. *Hypothesis, not isolated:* the cost is the driver freeing one
  allocation per mesh; `remove_tile_mesh` also polls the frame fences on every call, which the
  probe did not separate. Either way the fix belongs to the renderer (free retired meshes in
  bounded batches per frame, poll once per frame, or sub-allocate, the trigger of decision 0007),
  not to streaming. Accepted as a deviation from the table for now. At the default settings a crossing removes about 150
  meshes and the worst frame stays at 15.6 ms, close to the limit; `main` at radius 12 shows
  similar worst frames (11.6-15.7 ms).

**Holes during level changes (until S8).** A tile that leaves the selection is removed at once,
and so is a column that a tile now covers. After the first fill, `--fly 8` had tiles waiting in
391-395 of about 12,600-13,300 frames at the default settings (at most 103 at once) and in
685-698 of about 5,100-5,500 frames at the maximum (at most 191). These runs counted waiting
tiles only, so they are a **lower bound** on frames with holes: waiting columns (a removed
column's ground before its tile arrives, or the reverse) were not counted. The run summary now
counts columns and tiles together (`stats.waiting()`) and says "first fill not reached" when the
fill never completed; it was not re-measured. Standing, no frame had a tile waiting.

**What the extra full-detail columns cost.** The selection's level-0 leaves are loaded as columns
(308 instead of 197 at radius 8, see decision 0015 "S7 as built"), and the fog now ends near the
horizon, so the full-detail area draws 73 k triangles instead of 49 k at `--horizon 0`.

**Window checks** (screenshots in the session's scratchpad, not committed): the start view at the
default settings shows terrain out to the horizon line, the last rows fading into the sky over
a few pixels (from 60 blocks up the fog band from 1,215 to 2,025 blocks spans about 6 rows); from
300 blocks up (a temporary start position, reverted) the terrain reaches the horizon and fades
into the sky over a wide band with no edge, at radius 8 and at the maximum; with `--horizon 0`
from 300 blocks up everything is sky (the radius-8 fog ends at 210 blocks), the old behaviour. No crack
or band of sky is visible at the borders between levels. A count of pure sky-coloured pixels
below the horizon finds 6 single pixels at the start view, the same 6 at `--horizon 0` (sparkles
at T-junctions of the greedy mesh, not new), and 16 (radius 8) and 34 (maximum) isolated single
pixels from 300 blocks up, none forming a line or a hole.

## Frame budget on the benchmark route (2026-12-01, roadmap phase 0)

Development machine (RTX 4070 SUPER), release build, `vox-game --background --route --horizon H`
with a hidden console, the window as the game opens it (about 800 x 600), default radius 8,
seed 1, frame limit off. Three rounds, alternating 2048 and 4096. The route (`route.rs`) is
5 s standing at the start pose, 20 s of level flight at 160 blocks/s, then one full turn in
10 s. The figures are the per-second `Route` lines averaged over each part of the route; each
cell is the median of the three runs, the brackets give the three values where they spread.

**8192 was not measured:** `MAX_HORIZON_BLOCKS` caps `--horizon` at 4096, so the game refuses
8192. Raising the cap is step 4f of the roadmap.

| Horizon, part | FPS | Frame | Work (CPU, GPU wait included) | GPU total | Chunk pass | Overlay | Meshes | Triangles |
|---|---|---|---|---|---|---|---|---|
| 2048 standing | 2081 | 0.48 ms | 0.42 ms | 0.42 ms | 0.41 ms | < 0.01 ms | 362 | 246,808 |
| 2048 flying | 2550 | 0.44 ms | 0.38 ms | 0.34 ms | 0.33 ms | 0.01 ms | 283 | 208,407 |
| 2048 turning | 2723 | 0.38 ms (0.34-0.38) | 0.32 ms | 0.22 ms | 0.21 ms | 0.01 ms | 271 | 147,737 |
| 4096 standing | 1782 (1691-1845) | 0.56 ms (0.54-0.59) | 0.50 ms | 0.50 ms | 0.49 ms | 0.01 ms | 432 | 287,296 |
| 4096 flying | 2094 (1796-2167) | 0.52 ms (0.50-0.91) | 0.45 ms (0.45-0.78) | 0.41 ms | 0.40 ms | 0.01 ms | 344 | 246,686 |
| 4096 turning | 2485 | 0.41 ms | 0.35 ms | 0.31 ms | 0.30 ms | 0.01 ms | 330 | 190,190 |

Meshes and triangles are the average of the per-second values (the last frame of each second).

| Whole run (run summary) | 2048 | 4096 |
|---|---|---|
| FPS | 2552 (2510, 2552, 2611) | 2153 (1988, 2153, 2190) |
| 1% low | 342-485 | 150-348 |
| Worst frame | 16.4, 35.8, 16.9 ms | 44.1, 474.0, 21.1 ms |
| Tiles loaded at the end | 1,083 | 1,312 |
| Triangles by level 0..4, last frame | 99,158 / 29,710 / 30,358 / 12,452 / 0 | 99,158 / 29,710 / 30,358 / 29,624 / 26,066 |

**Where the 11.1 ms of a 90 FPS frame go.** At most 0.59 ms of it is used, about 5 percent:
- *GPU, chunk pass:* the largest line everywhere, 0.21-0.49 ms. It grows with the triangles
  drawn (147 k turning to 287 k standing). It is an upper bound: it includes the clear and the
  wait for the swapchain image (see `RenderStats::gpu_chunk_time`).
- *GPU, overlay:* about 0.01 ms; the HUD costs nothing measurable.
- *CPU:* `work` is within 0.1 ms of the GPU time and includes the fence wait, so the CPU part
  alone (camera, streaming, recording) is below about 0.1 ms on average; the difference between
  `frame` and `work` (about 0.06 ms) is the HUD rebuild, the title and the event loop.
- *Horizon 4096 against 2048:* levels 3 and 4 add 40 k triangles and 70 meshes at the start
  view and 0.08 ms of chunk pass standing.
- *Spikes, not averages, break the budget:* every run has worst frames above 11.1 ms while
  flying (16-474 ms). Earlier probes put such frames at level-border crossings that free
  hundreds of mesh buffers at once (see LOD streaming above); the 474 ms frame and the 4.07 ms
  second around it in one 4096 run were not isolated (a hypothesis: the same cause, or the
  machine). Bounded freeing is step 3e of the roadmap.
- The 2048 standing overlay rounds below 0.01 ms while the 4096 one reads 0.01 ms; at this size
  the difference is noise, not explained.

## Draw model: mesh pool and indirect draws (2026-12-01, steps 3d and 3e of decision 0018)

Development machine (RTX 4070 SUPER), release builds of `main` before the step (5381028,
exported with `git archive` and built apart, with only `route.rs` of this step copied in so its
lines show the worst frame per second) and of this step. `vox-game --background --route
--view-radius 8 --horizon H`, hidden console, the window as the game opens it, frame limit off,
three rounds alternating 2048 and 4096, all `main` runs first, then all runs of this step, no
other build meanwhile. "Flying" is route seconds 5 to 24; the worst flying frame is the largest
per-second worst frame among them. Payload, fill and upload come from the fill line.

| Figure | `main` 2048 | step 2048 | `main` 4096 | step 4096 |
|---|---|---|---|---|
| Worst flying frame (3 runs) | 17.1, 19.6, 15.6 ms | 8.1, 4.1, 7.8 ms | 18.6, 19.4, 18.6 ms | 8.1, 8.3, 7.8 ms |
| Worst frame, whole run | 17.1, 19.6, 15.6 ms | 9.7, 9.8, 9.2 ms | 18.6, 19.4, 18.6 ms | 8.2, 9.4, 9.2 ms |
| FPS, whole run | 2012-2018 | 4802-4933 | 1704-1709 | 4609-4645 |
| Frame / work, flying (average) | 0.49 / 0.44 ms | 0.20 / 0.16 ms | 0.58 / 0.54 ms | 0.21 / 0.17 ms |
| GPU chunk pass, flying | 0.42 ms | 0.065 ms | 0.51 ms | 0.075 ms |
| GPU chunk pass, turning | 0.50 ms | 0.073 ms | 0.58 ms | 0.083 ms |
| Mesh payload at the fill | 38.1 MiB | 6.4 MiB | 44.8 MiB | 7.5 MiB |
| Fill to the horizon | 167-173 ms | 107-113 ms | 200-212 ms | 123-125 ms |
| Average upload (packing included) | 0.076-0.080 ms | 0.019-0.020 ms | 0.076-0.080 ms | 0.016-0.019 ms |
| Meshes at the fill | 1,166 | 1,166 | 1,396 | 1,396 |

The triangles per level of the last frame are identical before and after (at 4096: 214,794 /
37,980 / 43,290 / 65,912 / 39,754). The start
view (`--view-radius 8 --horizon 2048`, a still taken without focus) differs in **0 pixels**
outside the metrics panel; inside it only the figures differ.

**Spikes.** Every flying second stays under the 11.1 ms of a 90 FPS frame in all six runs. The
probe of the LOD streaming section had put 20-24 ms of a crossing into `remove_tile_mesh`
(about 80 us per mesh). A temporary probe (reverted) on one 4096 run timed the removals of each
streaming frame and the pool release after each fence wait: 1,170 to 1,389 `remove_tile_mesh`
calls per crossing (every layer of every removed column, most without a mesh) took 31-65 us in
all, 0.03-0.05 us per call; the release returned up to 244 ranges in at most 9 us
(0.025-0.04 us per range, one outlier of 47 us for 83 ranges). Removal plus release is well under
1 us per mesh. The remaining worst frames of 8-10 ms fall in the first seconds (the hold, while
the first fill uploads) and at random seconds of the turn; *hypothesis, not isolated:* the fill
and the machine, since no crossing happens then.

**GPU chunk pass.** It fell about 6 times, from 0.42-0.58 ms to 0.065-0.083 ms, for the same
triangles. *Hypothesis, not isolated:* the meshes live in host-visible memory that the GPU reads
over the bus, and a quad is now 8 bytes instead of 48 (four 6-byte vertices and six indices); the
span is an upper bound that also holds the wait for the swapchain image.

**Indirect against the direct loop (step 3e).** The development GPU has `multiDrawIndirect` and
`drawIndirectFirstInstance`, so a frame is one `vkCmdDrawIndexedIndirect` (`draw_calls` = 1). A
temporary build (reverted) forced the direct loop, three runs at 4096: `cpu_record_time` (culling,
draw list, writing it and recording) averaged 0.054-0.055 ms flying and 0.058-0.060 ms standing
and turning, against 0.043-0.045 ms and 0.043-0.046 ms with the one indirect call. The chunk pass
was the same (0.075 ms flying). One of these direct-loop runs had a 12.5 ms flying frame; the two
others stayed at 3.1 and 8.3 ms.

**Maximum settings.** One run with `--view-radius 16 --horizon 4096` (the game lowers the horizon
to 1280 blocks for the mesh budget): 2,481 meshes and 15.4 MiB of payload at the fill, 16.9 MiB
at the end, worst frame 10.0 ms (8.2 ms flying), chunk pass 0.12-0.15 ms. The decision's target
of under 15 MiB at the maximum is **missed by about 2 MiB**: the payload is 6 times smaller by
construction (8 bytes per quad against 48), but today's maximum holds more quads (about 100 MiB in
the old format) than the 74.7 MiB measured for the decision. The 64 MiB pool keeps room for it
even with the buddy blocks' rounding (at most twice the payload).

**Not verified:** no Khronos validation layer is installed on this machine, so the step has no
validation-layer run. The allocation count (4 for meshes) follows from the code, not from a
driver query.

## Haze and edge fade (2026-12-01, step 4d of decision 0019)

The fog became a haze by distance (`HAZE_HALF_DISTANCE` = 6144 blocks) plus an edge fade over
the last 15 percent before the fog end (`EDGE_FADE_FRACTION`), one `exp2` more per fragment.
Command line: `vox-game.exe --background --route --view-radius 8 --horizon H`, H = 2048 and
4096, release build, RTX 4070 SUPER, three runs each, alternating with a build of `main`.

| Horizon | Chunk pass flying, `main` | Chunk pass flying, 4d | Turning, `main` | Turning, 4d |
|---|---|---|---|---|
| 2048 | 0.064-0.065 ms | 0.064 ms | 0.073-0.074 ms | 0.073 ms |
| 4096 | 0.074-0.075 ms | 0.075-0.076 ms | 0.081-0.084 ms | 0.083-0.084 ms |

The chunk pass is the same within the print resolution. Single worst frames of 23 ms (4d, 4096,
flying), 41.7 ms (`main`, 4096, turning) and 469.5 ms (4d, 4096, turning) appeared once each;
the other runs stayed at 2-10.5 ms. *Hypothesis, not isolated:* the machine, since the change is
in the fragment shader only and the CPU work per frame did not change.

**The value by eye.** Decision 0019 proposed 8192 blocks. From 300 blocks up at horizon 2048 that
gave about 4 percent at the edge, and the terrain ran clear into the narrow edge fade; 6144
(7 percent at 2048, 26 percent at 4096) hazes far mountains softly with no visible edge, and
near terrain stays as clear as before. The start view looks the same as `main` (the near
mountain is well inside both fogs).

## Vertical cell cap of 2 (2026-12-01, step 4c3 of decision 0019)

Tiles of level 2 and up have cells of `[2^k, 2, 2^k]` blocks (`MAX_VERTICAL_CELL`), so a tile
is 64 blocks tall at every level from 1 and has two meshes (`tile_layers_in` 1..=2). Release
build, RTX 4070 SUPER, `--background --route --view-radius 8 --horizon H`, three runs each,
alternating with a build of `main`.

| Horizon | Chunk pass flying, `main` | Chunk pass flying, 4c3 | Meshes after the fill | Payload at the end | Triangles by level 0..4 at the end, 4c3 |
|---|---|---|---|---|---|
| 2048 | 0.063 ms | 0.073-0.074 ms | 1,165 to 1,231 | 6.8 to 8.3 MiB | 214,794 / 37,754 / 63,290 / 80,660 / 0 |
| 4096 | 0.073 ms | 0.096-0.097 ms | 1,395 to 1,600 | 7.8 to 11.1 MiB | 214,794 / 37,754 / 63,290 / 125,902 / 95,904 |

Triangles of `main` at 4096: levels 2, 3, 4 had 41,430 / 61,636 / 37,500, so the far levels
cost 1.5 to 2.6 times the triangles. Quads of a tile's crown layer (unit test, 5 seeds, 9
tiles per level): mean 269 / 456 / 613 / 622 at levels 1 to 4 (`main`: 269 / 324 / 547 / 545),
at most 2,290 (`main`: 1,114). `generate_lod_level_{1,2,4}`: 152 / 162 / 158 us against 151 /
177 / 153 us on `main` (same session, no spread across runs). The mean ledge height across
level borders is 0.7565 blocks against 1.2945 (a cap of 1: 0.6635, a cap of 4: 0.8628).
Worst flying frames were 2.6 to 9.4 ms in all runs except single frames of 337 ms and 470 ms
(2 of 5 runs of 4c3 at 2048) and 231 ms (1 of 3 runs of `main` at 4096); the 4d section above
saw the same kind of spike on both builds. *Hypothesis, not isolated:* the machine.

## Route stalls: the console line (2026-12-01, step 4f of decision 0019)

Single frames of 230-474 ms appeared in route runs on `main` and on branches since phase 3 (see
the sections above). A temporary probe (reverted) timed every part of a frame (camera,
streaming update, removals, `apply_streamed`, uploads, `render_frame` split into fence wait,
acquire, recording, submit and present, then the metrics and HUD) and kept the frames over
6 ms in memory, printed at exit. Release build, RTX 4070 SUPER, `--background --route
--view-radius 8 --horizon H`, hidden console, 12 runs at 2048 and 4096.

- **Cause: the route's `println!`.** Every frame over 30 ms but one spent its time in the
  `println!` of the per-second `Route` line: 76, 103, 105, 235, 235 and 242 ms, about every
  6 s within a run (11.7, 17.7, 31.8 s). Standard output is redirected to a file, and the
  write blocked the main thread. Streaming, uploads and `render_frame` stayed under 1 ms on
  those frames. An earlier probe that printed with `eprintln!` itself caused thousands of
  such frames.
- **Fix:** the route keeps its lines in memory (`App::route_lines`) and prints them at exit,
  before the run summary.
- **After the fix**, 6 runs (3 at 2048, 3 at 4096): worst flying frame 7.3-8.2 ms, worst
  frame of the whole run 8.7-9.8 ms, against 3 of 6 probed runs with a 76-242 ms frame
  before.
- **Not ours:** the remaining frames of 6-8 ms (170 in 6 runs) wait in
  `vkAcquireNextImageKHR` (7.8-8.0 ms), the driver or the compositor handing out the next
  swapchain image to an uncapped background window. One frame of 35 ms was spent outside
  `redraw` (31 ms between two frames, in the event loop or the OS). The 9-12 ms frame at
  about 0.45 s is the first `render_frame` calls of the hold.

## Far horizon caps (2026-12-01, step 4f of decision 0019)

`MAX_LOD_LEVEL` 7, the fixed split ratio from level 2 (`LOD_SPLIT_TILES` 4.375),
`MAX_LEAVES` 6000, `MAX_UPLOADS_PER_FRAME` 16, the mesh pool at 128 MiB. Release build, RTX 4070
SUPER, `vox-game --background --route --view-radius R --horizon H`, hidden console, no other
build meanwhile, three rounds alternating the five cases. "Flying" is route seconds 5 to 24; the
payload and the fill come from the fill line, the meshes and MiB at the end from the summary.
None of the runs wrote a warning (a full mesh pool would).

| Case | Worst flying frame | Worst frame, whole run | Chunk pass, flying | Fill | Meshes at the fill | Payload at the fill / end | FPS |
|---|---|---|---|---|---|---|---|
| r8, 4096 | 7.7, 3.2, 8.1 ms | 9.2, 10.1, 8.9 ms | 0.096-0.097 ms | 116-127 ms | 1,600 | 10.4 / 11.1 MiB | 4257-4305 |
| r8, 8192 | 8.1, 8.2, 7.4 ms | 8.9, 9.7, 9.8 ms | 0.127-0.130 ms | 137-147 ms | 2,016 | 14.0 / 14.5 MiB | 3701-3754 |
| r8, 16384 | 8.4, 8.2, 8.9 ms | 8.9, 9.0, 9.7 ms | 0.193-0.194 ms | 153-159 ms | 2,466 | 18.1 / 18.8 MiB | 3172-3225 |
| r8, 32768 | 7.6, 3.1, 8.2 ms | 8.9, 9.7, 8.5 ms | 0.245-0.246 ms | 178-189 ms | 2,923 | 23.2 / 23.9 MiB | 2722-2744 |
| r16, 32768 | 8.4, 8.2, 7.9 ms | 9.3, 10.0, 10.0 ms | 0.324-0.327 ms | 281-292 ms | 3,860 | 30.9 / 32.5 MiB | 2281-2332 |

- **Peak: 32,768**, the decision's largest case. Every run passed: worst flying frame at most
  8.9 ms (the limit is 11.1), fill under 0.3 s, meshes at most 3,860 against `MAX_LEAVES` 6000
  and `MAX_MESHES` 8,192. The worst frames sit in the first second (the first `render_frame`
  calls) and in `vkAcquireNextImageKHR` (see "Route stalls" above).
- **Pool:** at radius 16 the payload reached 32.5 MiB, above the 32 MiB at which the buddy blocks
  (up to twice the payload) could fill the 64 MiB pool, so `MESH_POOL_BYTES` became 128 MiB (the
  guaranteed `maxStorageBufferRange`), as decision 0019 (e) allowed.
- **Uncovered frames** are not counted by the route (no such figure yet); the atomic swap keeps
  them at 0 by construction, checked by the `scheduler` walk tests.
- **Triangles by level at the end** (r8, 32768): 214,794 / 37,754 / 63,290 / 125,902 /
  154,266 / 126,914 / 153,830 / 162,184. A second draws at most 1.18 M triangles against
  0.57 M at 4096, and the chunk pass grows by 0.15 ms.
- **Leaves** (worst over many cameras, radius 8): 934 at 2048, 1,165 at 4096, 1,396 at 8192,
  1,627 at 16384, 1,856 at 32768, within 1 percent of the decision's estimates. From level 2
  each ring holds 231 tiles at every radius, so radius 16 at 4096 has 1,777 leaves instead of
  3,116.
- **Quads of a far tile's crown layer** (5 seeds, 9 tiles per level): mean 409, 180 and 56 at
  levels 5, 6 and 7 (at most 2,075), cheaper than levels 3 and 4 (613 and 622): far cells cover
  mostly sea and flat ground. A tile job (generation and mesh) averaged 0.44-0.50 ms in every
  case, 4096 to 32768, so the coarser levels cost no more per job; the 17 x 17 lake cells a
  level-7 tile scans (`LAKE_CELLS_PER_AXIS`) are not visible in it.

**A spike that was ours.** Before the fix below, every run at 16384 and 32768 had one frame of
16.8-19.3 ms at route second 17. A temporary probe (reverted) put 17.9 ms of it in
`ChunkStreamer::update`: `swap::groups` asked `Plan::cover_keys` for every column of every stale
key's footprint, 4,096 columns for a level-6 tile and 16,384 for level 7. `Plan::cover_keys_of`
now walks the plan's quadtree down only through nodes that hold keys (`Plan::branches`); a test
checks it against the column walk for every key of two other plans. After the fix the frame is
gone (second 17: 2.0-2.3 ms worst) and no streaming frame took over 3 ms.

**The look** (quiet window shots, no HUD, radius 8, from 300 blocks up): at 32,768 the land runs
on into the haze to the horizon line, with no ring lines and no holes; at 4096 the edge fade
shows sky below the horizon line. Far snow is speckled (point-sampled biomes, a known risk of
the decision). The start view is the same at both horizons (the near mountain fills it).

**Default horizon: 4096** (was 2048). On this machine it costs 0.1 ms of chunk pass, fills in
0.12 s and keeps every flying frame under 8.2 ms; far mountains then stand at the horizon
instead of the edge fade.

## Water pass without water (2026-12-02, step 5c of decision 0020)

The water pipeline, pass and fourth timestamp are in place; the game passes 0 water quads, so
the water pass records no draw. Release build, RTX 4070 SUPER, `vox-game --background --route
--view-radius 8 --horizon H`, hidden console, no other build meanwhile, three rounds
alternating `main` and this step. "Flying" is route seconds 5 to 24.

| Case | Build | Chunk pass, flying (mean per run) | Worst flying frame | FPS |
|---|---|---|---|---|
| r8, 2048 | `main` | 0.074, 0.073, 0.073 ms | 3.0, 3.0, 3.0 ms | 4844-4853 |
| r8, 2048 | 5c | 0.073, 0.073, 0.074 ms | 3.1, 3.0, 2.7 ms | 4822-4867 |
| r8, 4096 | `main` | 0.097, 0.098, 0.098 ms | 14.5, 2.9, 2.9 ms | 4333-4385 |
| r8, 4096 | 5c | 0.097, 0.098, 0.097 ms | 3.2, 3.5, 3.3 ms | 4361-4387 |

The chunk pass is unchanged. Quiet window shots (no HUD, start view and 300 blocks up) are
pixel-identical to `main`. A temporary hack (reverted) moved the +Y quads of the water texture
into the water stream: with depth 63 the picture stayed pixel-identical (alpha 0.99998); with
depth 4 and 1 the water turned see-through by the expected alpha (0.6 and the 0.3 floor, read
from the pixels against the sky, since the beds are not meshed before step 5b), and terrain in
front still hid it.

## Water quads and sea beds (2026-12-02, step 5b of decision 0020)

The mesher writes water quads with their depth, the game uploads them, and a sea column's span
reaches the layer under the surface so the beds are meshed. Release build, RTX 4070 SUPER,
`vox-game --background --route --view-radius 8 --horizon H`, hidden console, no other build
meanwhile, three rounds alternating `main` and this step. Chunk plus water pass, mean over
flying route seconds 5 to 24:

| Case | Build | Chunk + water pass | Worst flying frame |
|---|---|---|---|
| r8, 2048 | `main` | 0.073, 0.073, 0.074 ms | 2.9, 3.3, 3.0 ms |
| r8, 2048 | 5b | 0.076, 0.077, 0.076 ms | 3.4, 4.0, 3.1 ms |
| r8, 4096 | `main` | 0.098, 0.097, 0.098 ms | 3.1, 2.8, 3.1 ms |
| r8, 4096 | 5b | 0.100, 0.100, 0.100 ms | 3.5, 3.4, 3.2 ms |

About +3 percent; the route flies over land, so the water pass stays under 0.01 ms (the
`--route` line now prints `water`). An earlier run before the span change saw one flying frame
of 12.3 ms in a 5b round (the other seconds of that run: 3.0); `main` showed 14.5 ms once in the
5c round, so it is the known stall, not a step cost. Mesher, `mesh` bench, release: terrain
127 us on `main` and 127 us here (no water in the table); the synthetic all-stone chunk costs
+40 percent, the slab +25.

Quiet window shots (the start-position hack was reverted afterwards): over the sea from 300
blocks up the near water is the same deep blue as the far tile water, with the pale shallows
and the grey gravel flats showing along the coast. From 40 blocks over a shallow bay the depth
shows as steps from pale to deep blue, one step per water cell; rivers from 300 up are pale at
the banks and darker in the middle. No z-fighting, no seams between chunks, no water through
terrain. Known: a one-pixel dark line along the border of the full-detail disc, and a colour
step where the blended near water meets the opaque tile water; both are for step 5d.
`SURFACE_ALPHA` was raised from 0.3 to 0.45: at 0.3 the shallows read as dry gravel.

## Shader-pack passes without a pack (2026-12-02, step 6b of decision 0021)

The baseline for decision 0021, point 7: no pack is active, so the frame runs the built-in
passes plus four timestamps written back to back (the shadow, sky, additive and post ends) and
the main pass's new end dependency. Release build, RTX 4070 SUPER, `vox-game --background
--route --view-radius 8 --horizon H`, hidden console, no other build meanwhile, three rounds
alternating `main` and this step. Mean over flying route seconds 5 to 24:

| Case | Build | Chunk pass | GPU frame | Worst flying frame | FPS |
|---|---|---|---|---|---|
| r8, 2048 | `main` | 0.077, 0.076, 0.076 ms | 0.080, 0.080, 0.079 ms | 6.3, 3.6, 3.3 ms | 4743-4893 |
| r8, 2048 | 6b | 0.076, 0.076, 0.076 ms | 0.080, 0.081, 0.080 ms | 3.3, 3.2, 3.2 ms | 4757-4822 |
| r8, 4096 | `main` | 0.100, 0.100, 0.100 ms | 0.105, 0.102, 0.102 ms | 3.9, 3.5, 3.2 ms | 4313-4396 |
| r8, 4096 | 6b | 0.101, 0.100, 0.100 ms | 0.106, 0.104, 0.105 ms | 3.0, 11.2, 3.6 ms | 4335-4348 |

The chunk pass is unchanged; the whole GPU frame is within 0.003 ms (the extra timestamps are
the likely part; not isolated). Measured on the development GPU only: the cost of the new end
dependency on other drivers, tilers in particular, is unknown. The runs predate the growth of
`MAX_DRAWS` to 40,960 (shadow draws counted); without a pack the extra 0.4 MiB per slot is never
written. The 11.2 ms frame is a single stall of the kind `main` showed
before (14.5 ms in the 5c rounds). Quiet shots without the HUD: the start view is
pixel-identical to `main`; from 300 blocks up 25 to 42 pixels differ, less than two runs of
`main` differ from each other (50), so streaming order, not the frame. With the test pack
(`crates/vox-render/test-pack`, a temporary hook in the game, reverted) the start view shows
terraces and trees casting shadows away from a low sun, the gradient sky, the sparks, and with
the two post effects the depth tint and the grey picture under an untouched crosshair.

## Reference shader pack (2026-12-02, step 6d of decision 0021)

The cost of each effect of `packs/reference/` (see [shader packs](shader-packs.md#reference-pack)),
added in the order of decision 0021, point 8. Release build, RTX 4070 SUPER, `vox-game
--background --route --view-radius 8 --horizon 2048` with `--pack packs/reference`, hidden
console, `day_minutes=0` (noon all the way), no other build meanwhile, three rounds alternating
the configurations. The window is the size the game opens it (800 x 600 client): the resize in the
measuring script stretched the window to about 40,000 pixels high, past the GPU's 32,768 limit,
and the game then failed with "Initialization of an object has failed" (since fixed: it waits
until the window fits), so 1920 x 1080 was not measured; fragment work grows with the pixels, 4.3
times at 1920 x 1080. Mean over flying route seconds 5 to 24. "Pack passes" is the GPU frame
minus the chunk, water and overlay parts of the `Route` line: the shadow, sky, additive and post
passes plus their timestamps.

| Configuration | GPU frame | Chunk pass | Pack passes | Worst flying frame | FPS |
|---|---|---|---|---|---|
| no pack | 0.080, 0.081, 0.081 ms | 0.075, 0.075, 0.076 ms | 0.004, 0.005, 0.004 ms | 8.2, 7.7, 8.3 ms | 4553-4638 |
| `sky` | 0.083, 0.082, 0.082 ms | 0.076, 0.076, 0.076 ms | 0.004, 0.004, 0.004 ms | 8.2, 12.1, 8.0 ms | 4398-4586 |

`sky` costs about 0.002 ms (the lit terrain shader adds 0.001 to the chunk pass, the sky pass
is under the print resolution); budget 0.2 ms.

`shadows` (another session, so `sky` is measured again; the `pack.shadows` and
`pack.option.shadow_resolution` settings switch it):

| Configuration | GPU frame | Chunk pass | Pack passes | Worst flying frame | FPS |
|---|---|---|---|---|---|
| `sky` | 0.081, 0.081, 0.082 ms | 0.074, 0.073, 0.073 ms | 0.005, 0.005, 0.006 ms | 7.8, 4.8, 4.0 ms | 4419-4471 |
| `sky`, `shadows` 2048 | 0.144, 0.145, 0.145 ms | 0.084, 0.082, 0.084 ms | 0.056, 0.058, 0.057 ms | 7.8, 8.3, 8.2 ms | 3615-3657 |
| `sky`, `shadows` 4096 | 0.221, 0.219, 0.221 ms | 0.091, 0.090, 0.090 ms | 0.122, 0.121, 0.122 ms | 12.3, 8.2, 8.8 ms | 3065-3130 |

`shadows` at the default 2048 costs about 0.064 ms: 0.052 for the shadow pass (it does not grow
with the window) and 0.010 for the four lookups in the chunk pass (about 0.04 at 1920 x 1080);
at 4096 about 0.14 ms. Budget 1.5 ms at 2048. Quiet shots (`day_minutes=1`, start view): soft
shadow edges without acne on the sand terraces, short tree shadows in the afternoon, long
shadows across the beach at sunset; mountains beyond the 64 blocks of the map's half width cast
none.

`ssao` and `ssao_blur` (the two post passes; `pack.option.ssao_samples` switches the count):

| Configuration | GPU frame | Chunk pass | Pack passes | Worst flying frame | FPS |
|---|---|---|---|---|---|
| `sky`, `shadows` | 0.145, 0.143, 0.144 ms | 0.083, 0.083, 0.083 ms | 0.056, 0.057, 0.058 ms | 8.2, 7.9, 3.2 ms | 3669-3737 |
| + `ssao` 8, `ssao_blur` | 0.197, 0.197, 0.198 ms | 0.086, 0.085, 0.084 ms | 0.102, 0.101, 0.103 ms | 8.0, 8.0, 8.1 ms | 3223-3247 |
| + `ssao` 16, `ssao_blur` | 0.216, 0.214, 0.214 ms | 0.089, 0.087, 0.088 ms | 0.115, 0.114, 0.115 ms | 8.1, 8.2, 8.3 ms | 3072-3109 |

The two passes cost about 0.053 ms with 8 samples and 0.071 ms with 16, of which about 0.002
is the main pass writing the scene image instead of the window. All of it is per pixel: about
0.23 and 0.31 ms at 1920 x 1080 by the pixel ratio. Budget 1.5 ms. The fixed part (two full
screen passes) outweighs the samples at this size. Quiet shots: soft darkening at the foot of
every terrace step and under the trees, no grain after the blur; a darker line on the lower
floor behind steps that face away (the hidden wall's corner, which baked voxel occlusion would
darken too).

`beams` (3,200 quads). "Dusk" runs with `day_minutes=1`: the flying seconds go from about 0.58
to 0.9 of the day, through sunset into night, where long shadows make more quads partly lit:

| Configuration | GPU frame | Chunk pass | Pack passes | Worst flying frame | FPS |
|---|---|---|---|---|---|
| all but `beams`, noon | 0.198, 0.197, 0.197 ms | 0.087, 0.084, 0.085 ms | 0.100, 0.103, 0.103 ms | 7.9, 8.3, 7.9 ms | 3220-3238 |
| full pack, noon | 0.203, 0.202, 0.202 ms | 0.086, 0.086, 0.086 ms | 0.109, 0.108, 0.109 ms | 8.2, 7.5, 8.6 ms | 3138-3242 |
| all but `beams`, dusk | 0.223, 0.223, 0.223 ms | 0.084, 0.083, 0.082 ms | 0.131, 0.131, 0.131 ms | 7.5, 8.2, 3.6 ms | 3045-3113 |
| full pack, dusk | 0.224, 0.224, 0.227 ms | 0.083, 0.083, 0.084 ms | 0.132, 0.133, 0.135 ms | 8.4, 8.2, 8.1 ms | 3026-3110 |

`beams` costs about 0.005 ms at noon and 0.002 ms at dusk: the vertex shader's 16 lookups per
vertex, while quads that are not partly lit collapse and draw no pixels. Budget 0.5 ms. The full
pack holds 3,100 to 3,200 FPS on the route at 800 x 600; its per-pixel parts (the SSAO passes,
the lookups, the sky) would grow about 4.3 times at 1920 x 1080, which puts the whole frame
near 0.5 ms by that estimate, not measured. Dusk costs more than noon in the pack passes (0.03
ms), probably because the low sun's map takes in more chunks (not isolated).

Flicker: quiet shots 0.25 s apart at sunset with `day_minutes=1` (the sun 20 times faster than
the default day) change 9,000 to 17,000 pixels by more than 4 levels with `beams` and 4,000 to
5,000 without: the shafts follow the moving sun in steps of up to about 3 levels, smaller than the
shadows' own movement. With a standing sun nothing moves: the quads are fixed in the world and
the map is snapped to texels. Not checked: a slow flight through a forest at sunset (no scene
of that kind can be posed without input).

## Frame budget at 1080p with the reference pack (2026-12-02, step 6e of decision 0021, roadmap phase 7)

Release build, RTX 4070 SUPER (driver 621.14), `vox-game --background --route --view-radius R
--horizon H` with and without `--pack packs/reference`, hidden console, no other build
meanwhile, `day_minutes=0` (noon). The quiet window was resized right after it opened to a
1920 x 1080 client area (`SetWindowPos` with `SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE`;
`GetClientRect` read 1920x1080 in all 36 runs). Three rounds, every configuration once per round
in a fixed order, so runs of one configuration are minutes apart. Each cell is the median of
the three per-run means over flying route seconds 5 to 24 (the `Route` lines); the spread of the
three runs is at most 3 percent for every GPU figure below, except where stated. Pack options at
their defaults (shadow map 2048 over 128 blocks, 8 SSAO samples, 3,200 beam quads).

**Whole frame, by configuration** (GPU frame is the `gpu` figure of the line: the first to the
last timestamp):

| Case | No pack: GPU frame / FPS | Reference pack: GPU frame / FPS | Worst flying frame, no pack / pack |
|---|---|---|---|
| r8, horizon 4096 (default) | 0.172 ms / 3335 | 0.449 ms / 2000 | 7.3 / 8.6 ms |
| r8, horizon 16384 | 0.286 ms / 2559 | 0.553 ms / 1717 | 8.6 / 8.3 ms |
| r8, horizon 32768 | 0.376 ms / 2181 | 0.626 ms / 1527 | 12.7 / 9.4 ms |
| r16, horizon 4096 | 0.269 ms / 2667 | 0.530 ms / 1772 | 12.7 / 8.8 ms |

Worst flying frame is the largest per-second worst over the three runs. The two 12.7 ms frames
without a pack are single stalls in one run of three (the other two runs 2.8 to 8.4 ms), the kind
described under "Route stalls"; every flying frame with the pack stayed under 9.5 ms.

**Per pass** (ms, same cells; `overlay` is the HUD, `water` is the water draw):

| Case | shadow | chunks | water | sky | additive | post | overlay | Meshes | Triangles |
|---|---|---|---|---|---|---|---|---|---|
| r8, 4096, no pack | 0.000 | 0.162 | 0.003 | 0.000 | 0.000 | 0.000 | 0.004 | 533 | 540,832 |
| r8, 4096, pack | 0.064 | 0.183 | 0.011 | 0.009 | 0.017 | 0.156 | 0.010 | 533 | 540,896 |
| r8, 16384, no pack | 0.000 | 0.264 | 0.007 | 0.000 | 0.000 | 0.000 | 0.013 | 801 | 918,640 |
| r8, 16384, pack | 0.067 | 0.270 | 0.013 | 0.010 | 0.014 | 0.162 | 0.010 | 801 | 918,640 |
| r8, 32768, no pack | 0.000 | 0.354 | 0.013 | 0.000 | 0.000 | 0.000 | 0.011 | 947 | 1,187,600 |
| r8, 32768, pack | 0.062 | 0.314 | 0.015 | 0.009 | 0.015 | 0.194 | 0.012 | 947 | 1,187,600 |
| r16, 4096, no pack | 0.000 | 0.250 | 0.007 | 0.000 | 0.000 | 0.000 | 0.009 | 820 | 829,370 |
| r16, 4096, pack | 0.066 | 0.251 | 0.013 | 0.010 | 0.014 | 0.160 | 0.013 | 820 | 829,405 |

The passes are read from back-to-back timestamps, so they are upper bounds that include the
clear, the wait for the swapchain image (the chunk pass) and small neighbours' attribution:
`sky` reads 0.00 in some seconds and 0.02 in others, and the chunk pass at 32768 reads smaller
with the pack (0.314 ms) than without (0.354 ms), which is not explained. The pass columns sum to the GPU frame within 0.01 ms.
Standing and turning parts of the route at r8, 4096 with the pack: 0.444 and 0.527 ms (1978 and
1788 FPS); without: 0.188 and 0.189 ms.

**Each effect switched off in turn** (`pack.<effect>=off` in `settings.txt`, r8, horizon 4096):

| Configuration | GPU frame | Saved against the full pack | FPS | Worst flying frame |
|---|---|---|---|---|
| no pack | 0.172 ms | 0.277 ms | 3335 | 7.3 ms |
| full pack | 0.449 ms | - | 2000 | 8.6 ms |
| `sky` off | 0.436 ms | 0.013 ms | 2096 | 4.1 ms |
| `shadows` off | 0.348 ms | 0.101 ms | 2347 | 8.4 ms |
| `ssao` off | 0.277 ms | 0.172 ms | 2710 | 8.3 ms |
| `beams` off | 0.433 ms | 0.016 ms | 2069 | 8.3 ms |

The savings do not add up to the 0.277 ms the whole pack costs over no pack: `sky` off also
removes the lit terrain shader and the shadow lookups that live in it (the shadow pass still
runs), and `shadows` off leaves the lookups reading the "all lit" map.

**Frame budget at 1080p.** Where the 11.1 ms (90 FPS) go, r8, horizon 4096, full pack, flying;
the shares are of 11.1 ms:

| Line | ms | Share |
|---|---|---|
| GPU: chunks (terrain, with the lit shader and lookups, plus clear and acquire wait) | 0.183 | 1.6% |
| GPU: post, SSAO and its blur | 0.156 | 1.4% |
| GPU: shadow pass (2048 map, 128 blocks) | 0.064 | 0.6% |
| GPU: additive (beams), overlay, water, sky | 0.017 + 0.010 + 0.011 + 0.009 = 0.047 | 0.4% |
| GPU frame | 0.449 | 4.0% |
| CPU: recording the frame (`record`) | 0.080 | 0.7% |
| CPU: work (`work`, GPU wait included) | 0.467 | 4.2% |
| Whole frame (`frame`, the interval between frames) | 0.515 | 4.6% |
| Left | 10.6 | 95.4% |

**90 FPS holds with the full pack, with a wide margin** in all four cases: 1527 to 2000 FPS on
the route (17 to 22 times the target), the GPU frame 0.45 to 0.63 ms (4 to 6 percent of 11.1 ms)
and no flying frame over 9.5 ms. Decision 0021's pack budget of 4 ms is used to 0.28 ms
(7 percent). Against the no-pack frame the pack costs 2.6 times at 4096 and 1.7 times at 32768
on the GPU, a fixed 0.25 to 0.28 ms. Not covered: only this GPU and driver; the whole-run
worst frame of 13 to 21 ms in the run summaries includes the start and the first fill, as in the
sections above. The no-pack figures cannot be compared with the 6b baseline (0.105 ms at 800 x 600,
4096): the window is 4.3 times larger, and the chunk pass grew from 0.100 to 0.162 ms with it.

**The five biggest lines** (full pack, r8, 4096, 1080p), ranked, with the share of the 0.515 ms
frame, since nothing is above 5 percent of the 11.1 ms budget:

1. GPU chunk pass, 0.183 ms (36 percent of the frame); 0.314 ms (50 percent) at 32768. It grows
   with the triangles drawn (541 k to 1.19 M) and is the biggest line of every no-pack case.
   A lever above 5 percent: fewer triangles through culling and LOD (mesh and triangle counts at
   the far horizons), not a cheaper shader.
2. SSAO, two full-screen passes, 0.156 ms (30 percent); 0.194 ms at 32768. A lever above 5 percent
   at the pack level: half-resolution SSAO or one pass; its fill rate is per pixel, so it scales
   with the resolution (it saved 0.172 ms when off). It is the largest cost the pack adds.
3. CPU recording, 0.080 ms (16 percent); 0.111 ms at 32768. A lever above 5 percent of the frame
   in relative terms; it grows with draws, not with pixels, and is the share that stays on a
   weak GPU.
4. Shadow pass, 0.064 ms (12 percent); with its lookups `shadows` costs 0.101 ms (20 percent).
   Does not grow with the window or the horizon (0.062 to 0.067 across the cases). A lever
   above 5 percent: smaller map or distance (1024 or 64 blocks), but at 2048 it already costs
   little.
5. The gap between the frame and the GPU, 0.066 ms (13 percent): the HUD rebuild, the title and
   the event loop, as in phase 0. Not a lever for a GPU-bound weak device.

Under 5 percent of the frame: beams 0.016 ms (3 percent), sky 0.013 ms (3 percent), water and
overlay. None of these lines is a lever for the 90 FPS target on this machine; they matter for
the weaker reference device, which is still missing (roadmap, open items). Not measured: other
resolutions, the SSAO sample count and shadow options at 1080p (the earlier section estimates
them by the pixel ratio), and the dusk case.
