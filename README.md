# Voxel Adventure (working title)

A voxel game: the open world, freedom of action and world generation of Minecraft, combined with the adventure, difficulty and boss fights of Terraria. The top priority is speed: the game must be extremely fast and run on old devices. Mods, texture packs and shader packs are part of the core.

> Status: very early. The game opens a window, picks a GPU through Vulkan, streams a circle of columns of a generated landscape (seas, rivers, lakes, mountains with snow, beaches, deserts, plains and forests with trees, see [decision 0017](docs/decisions/0017-biomes-water-trees.md); water is opaque for now and the player can swim in it) around the camera in full detail (only the chunk layers of a column that can show a face) and coarser level-of-detail tiles beyond it out to a far horizon of 2048 blocks (generated and meshed on worker threads, faces between chunks hidden, chunks outside the view skipped), draws it textured (with mipmaps, so distant terrain does not shimmer) and fades it into the sky with distance fog, so the edge of the terrain is never seen, and lets you fly or walk over it (depth buffer, per-face shading), with block definitions, textures and shaders read through layered resource packs at startup (shaders compiled then). Mods load in dependency order; their Lua scripts run in a sandbox and react to the player breaking and placing blocks (see [docs/mod-api.md](docs/mod-api.md)).

## Stack
- A custom engine in **Rust**, graphics on **Vulkan** (`ash`). The decision and its reasons: [docs/decisions/0001-rust-vulkan-own-engine.md](docs/decisions/0001-rust-vulkan-own-engine.md)
- Windowing with `winit`
- Shaders are GLSL files compiled to SPIR-V at runtime with `naga`, so shader packs need no build tools: [docs/decisions/0003-runtime-shader-compilation.md](docs/decisions/0003-runtime-shader-compilation.md)
- Mods run in a sandbox (WASM or Lua), content is described by data
- Rules for code, architecture and documentation: [CLAUDE.md](CLAUDE.md)
- Developer documentation (how the code works now, and the decisions behind it): [docs/README.md](docs/README.md)

## Repository layout
```
assets/          the engine's own resource pack; a file `assets/<namespace>/<path>` is the resource `namespace:path`
  core/shaders/  built-in GLSL shaders (`core:shaders/chunk.vert`, `chunk.frag`, `water.frag`, `overlay.vert`, `overlay.frag`), read and compiled when the game starts
mods/            the built-in mods folder; every mod is a folder `mods/<id>/` with a `mod.json` manifest and an `assets/` pack laid out like `assets/`
  base/mod.json  the manifest of the base game, which is itself a mod
  base/assets/base/blocks.json  the base game's block definitions (`base:blocks.json`), read when the game starts
  base/assets/base/textures/block/  16x16 PNG textures of the base blocks (placeholders), decoded when the game starts and drawn on the terrain
examples/mods/   example mods, not loaded unless asked for; `example_pillar` is a scripted mod (Lua) that grows placed stone into pillars
crates/
  vox-world/     blocks and the block registry, chunks, the world of chunks, meshing and demo terrain; knows nothing about rendering, mods or networking
  vox-resources/ virtual resource file system: `namespace:path` ids and layered packs; no dependencies
  vox-content/   content read from resource packs: the blocks file and block textures (PNG decoding, tile size, the generated missing texture); depends on `vox-resources`, `vox-world`, `serde`, `serde_json`, `png`
  vox-mods/      the mod system: the `mod.json` manifest, finding mods in a folder, dependency resolution into a load order, the Lua 5.4 sandbox that runs mod scripts with instruction, time and memory limits, and block events with the world handle scripts read and write through (see docs/mod-api.md); depends on `vox-resources`, `vox-world`, `serde`, `serde_json`, `semver`, `memchr`, `mlua` (Lua compiled from source with the C compiler of the Rust MSVC toolchain)
  vox-render/    rendering behind the `Renderer` trait; the only crate that touches Vulkan
  vox-game/      the executable: window, event loop, wires the layers together
docs/
  decisions/   records of decisions taken
  performance-notes.md
```
Crates for networking will appear once there is real code for them.

## Commands
```powershell
cargo run -p vox-game       # run the game
cargo test --workspace      # tests
cargo fmt --all --check     # formatting check
cargo clippy --workspace --all-targets -- -D warnings   # linter with zero warnings
cargo bench -p vox-world    # benchmarks, see docs/benchmarks.md (not run in CI)
```
Formatting, the linter and the tests must pass before every commit.

## Controls
Fly over the generated terrain:

| Input | Action |
|---|---|
| W, A, S, D | move forward, left, back, right |
| Space / Shift | go up / go down |
| Mouse | look around (the cursor is hidden and captured while you play; no button needed) |
| Left mouse button | break the block under the crosshair (within a few blocks) |
| F | place the selected block on the face under the crosshair (stone at the start) |
| 1 to 9 (also on the numpad) | select the 1st to 9th placeable block (every block except air and bedrock, in the order of `blocks.json`; with fewer blocks the extra keys do nothing; ignored while Ctrl, Alt, Shift or Super is held) |
| Mouse wheel | cycle through all placeable blocks, wrapping around (the only way to reach blocks past the ninth) |
| G | switch between flying and walking (walking has gravity and collision; Space jumps, Shift does nothing) |
| L | turn the frame limit on or off |
| F3 | show or hide the metrics panel |
| Esc | open the pause menu, or close it again |

The pause menu (Resume, Quit) frees the cursor and stops the game's input and the walking body (the world keeps drawing); choose with Up/Down or W/S and Enter, or click. The window closing also quits. Losing the window focus opens the menu, and gaining it back does not close it, so the click that focuses the window never breaks a block: click Resume or press Esc or Enter. A movement key held while the menu opens is forgotten, so press it again after Resume. The right mouse button is unused for now.

Edits are not saved: a chunk that streams out of range and back in is generated again (decision 0011). The world is 1024 blocks deep: you can dig down to the bedrock floor at height -512 (it cannot be broken) and build up to height 511; the chunks under the terrain are created when a dig first reaches them (decision 0015). Flying is limited to the same heights, plus one chunk above the build limit.

Options: `--background` opens the window without taking the keyboard focus (useful for scripted checks; the cursor is not captured and no menu is shown until the window is focused for the first time), `--view-radius N` sets how many chunks around the camera are streamed in full detail, the part you can edit and walk on (0 to 16, default 8), `--horizon BLOCKS` sets how far the terrain reaches with coarser tiles beyond that (0 to 4096, default 2048; 0 draws only the full-detail circle; the game lowers it with a note on the console when the view radius would need too many meshes, as at radius 16, or when the GPU has no 32-bit depth buffer, where it stops at 1024), `--fly SECONDS` flies the camera sideways by itself and then quits (for measuring streaming), `--pack DIR` layers a resource pack laid out like `assets/` over the built-in one (repeatable, a later pack wins; for example `DIR/base/textures/block/stone.png` replaces the stone texture and `DIR/core/shaders/chunk.frag` the terrain fragment shader; a texture that is missing or cannot be used shows a magenta and black checker and prints a warning), `--mods DIR` loads the mods found in `DIR` instead of the built-in `mods/` folder (repeatable; it replaces the built-in folder, so leave out the `base` mod and the game stops; a mod id may appear in only one folder; the mods load in dependency order and their assets sit between the engine's `assets/` and the `--pack` directories; the load order is printed at startup, and a missing dependency, a cycle or a broken manifest stops the game with every problem listed; mod scripts print to the error output with the mod's id in front, and a script that fails is disabled with a warning while the game goes on; to try the example mods run `cargo run -p vox-game -- --mods mods --mods examples/mods`), `--help` lists the options.

## Frame metrics
A translucent panel in the top-left corner of the window shows live figures over the last ten seconds, refreshed twice a second: average FPS, the 1% and 0.1% lows (the average FPS of the slowest 1% and 0.1% of the frames, so they show stutter), the frame time, the time the game spent producing a frame, the GPU time (an upper bound, measured with timestamp queries) and how many chunks and triangles are drawn, plus a `Place` line with the selected block. F3 hides it, and with it the selected block: there is no other display of it yet. A summary of the whole run is printed when the game exits. The definitions are in `crates/vox-game/src/metrics.rs` and decision 0008.

The frame limit (about twice the monitor's refresh rate, at most 240 per second) is off by default, so the figures show what the game can really do and the GPU runs flat out; press L to turn the limit on, which spares the GPU and shows how much room is left.

## Performance principles
See [docs/performance-notes.md](docs/performance-notes.md).

## License
Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in this project by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.

## Contributing
Forks and collaboration are welcome. Please read [CLAUDE.md](CLAUDE.md) first: it describes the architecture and the code rules every change must follow.
