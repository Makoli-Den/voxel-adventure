# vox-content

## What it is for

The layer between resource files and the core types. It reads blocks files through a
`PackStack`, fills a `BlockRegistry`, and builds the block texture array as RGBA8 pixels on the CPU.

It deliberately knows nothing about the GPU or Vulkan: it hands the renderer plain pixels. It
does not print or log; texture problems come back as `Warning` values. `vox-world` stays free of
parsers and files because this crate exists. It depends on `vox-resources`, `vox-world`, `serde`,
`serde_json` and `png`.

## Concepts and data

| Item | What it is | Invariants |
|---|---|---|
| Blocks file | JSON: `{ "format": 1, "blocks": [ { "name", "textures", "translucent" } ] }`. | Unknown keys at any level are rejected. `format` must equal `BLOCKS_FORMAT` (1). |
| Block name | Local in the file; the registry name is `<namespace of the file>:<name>`. | `<ns>:<name>` must be a valid `ResourceId`, and the name has no `/`. |
| `translucent` | Optional bool, default `false`. `base:water` sets it. | Stored in the registry (`FaceTextures::is_translucent`). The mesher shows the faces of other blocks next to a translucent block, hides faces between it and other blocks, and puts its own faces into `ChunkMesh::water` (decision 0020). A value that is not a bool is a `Parse` error. |
| Texture keys | `all`, `side`, `top`, `bottom`, each a resource id. | `top` -> `PosY`, `bottom` -> `NegY`, `side` -> the four horizontal faces; each falls back to `all`. Every face must end with a texture. |
| Texture list | `Vec<ResourceId>`, index = `TextureLayer`. | Entry 0 is `MISSING_TEXTURE` (`core:textures/missing.png`, never read). Then one entry per distinct id, in order of first use. At most `MAX_LAYERS` (256). |
| `BlockTextures` | `size`, `layer_count`, `pixels: Vec<u8>`. | RGBA8, rows top to bottom, layer after layer: `layer_count * size * size * 4` bytes. `size` is a power of two, at most `MAX_TILE_SIZE`. Layer 0 is the missing picture. |
| `Warning` | `texture: ResourceId`, `problem: TextureProblem`. | One per texture that could not be used. |
| `ContentError` | Why loading the blocks failed. | Every variant names the file, and the block where one is involved. |

A blocks file:

```json
{ "format": 1,
  "blocks": [
    { "name": "grass", "textures": { "top": "base:textures/block/grass_top.png",
                                     "bottom": "base:textures/block/dirt.png",
                                     "side": "base:textures/block/grass_side.png" } },
    { "name": "stone", "textures": { "all": "base:textures/block/stone.png" } } ] }
```

## Public API

```rust
pub fn load_content(stack: &PackStack) -> Result<(BlockRegistry, BlockTextures, Vec<Warning>), ContentError>;
pub fn load_content_from(stack: &PackStack, files: &[ResourceId]) -> Result<(BlockRegistry, BlockTextures, Vec<Warning>), ContentError>;
```
Everything the world needs in one call. `load_content` reads `BLOCKS_FILE` (`base:blocks.json`);
`load_content_from` reads one blocks file per mod, in load order. A broken blocks file is an
error; a broken texture is only a warning.

```rust
pub fn load_blocks(stack: &PackStack) -> Result<(BlockRegistry, Vec<ResourceId>), ContentError>;
pub fn load_blocks_from(stack: &PackStack, file: &ResourceId) -> Result<(BlockRegistry, Vec<ResourceId>), ContentError>;
pub fn load_blocks_many(stack: &PackStack, files: &[ResourceId]) -> Result<(BlockRegistry, Vec<ResourceId>), ContentError>;
```
- Returns the registry and the texture list. Block ids follow registration order: air is 0, then
  the blocks of the first file in file order, then the next file. **The order of `files` decides
  the ids**, so the caller must pass the same order every time (the mod loader's dependency order).
- Texture layers are shared by id across all files; `MAX_LAYERS` counts the total.
- Every file must exist; the caller filters with `PackStack::contains`. An empty `files` gives
  only air and the missing texture.
- The highest pack that has a blocks file replaces the whole file; blocks files are not merged
  across packs.
- Errors: `Read` (missing or unreadable), `Parse` (bad JSON or unknown key, with line and
  column), `UnsupportedFormat`, `InvalidName`, `InvalidTexture` (names the key; an invalid id is
  rejected even when another key overrides it), `MissingFace`, `Register` (duplicate in one file,
  or no id left), `TooManyTextures`, `FileListedTwice`, `DuplicateAcrossFiles` (names both files).

```rust
pub fn build_textures(stack: &PackStack, textures: &[ResourceId]) -> (BlockTextures, Vec<Warning>);
impl BlockTextures { pub fn layer(&self, layer: TextureLayer) -> Option<&[u8]>; }
```
`build_textures` never fails. Entry 0 of `textures` is ignored: layer 0 is always the generated
picture. Entries past `MAX_LAYERS` get no layer and a `NoLayerLeft` warning each. Warnings are
in layer order. `layer` returns `None` past the last layer.

Public constants: `BLOCKS_FILE`, `BLOCKS_FORMAT`, `MISSING_TEXTURE`, `MAX_LAYERS`,
`MAX_TILE_SIZE`, `MAX_TEXTURE_FILE_BYTES`, `DEFAULT_TILE_SIZE`, `BYTES_PER_PIXEL`.

## How it works

**Blocks file** (`blocks.rs`).
1. Read the file as text through the stack.
2. Parse only a `Header { format }` first, without `deny_unknown_fields`, so a file of a future
   format is reported as `UnsupportedFormat` and not as an unknown key.
3. Parse the full file with `deny_unknown_fields` and check the format again.
4. For each block: check the name, parse all four keys, reject a name already registered by
   another file, then give each face in `Face::ALL` order its layer and register the block. The
   clash check runs before any layer is handed out, so a rejected block takes no layer.

The layer allocator (`Layers`) starts with `MISSING_TEXTURE` at 0 and hands out the next layer on
the first use of each texture id. It refuses a layer once `MAX_LAYERS` are taken.

**Texture array** (`textures.rs`).
1. For each texture (layers 1 and up): read it through the stack (the highest pack wins, as a
   whole file), refuse files over `MAX_TEXTURE_FILE_BYTES` (1 MiB), decode the PNG with the
   decoder's memory capped at `DECODE_LIMIT_BYTES` (1 MiB).
2. Check the size from the header before any pixel buffer exists: square, a power of two, at most
   `MAX_TILE_SIZE` (256).
3. Normalize to RGBA8: palette and low bit depths are expanded, `tRNS` becomes alpha, 16-bit keeps
   the high byte, grayscale fills red, green and blue, a missing alpha is opaque.
4. The tile size is the largest size among the textures that loaded, or `DEFAULT_TILE_SIZE` (16)
   if none did. Smaller textures are scaled up by nearest neighbour (an integer factor), so a 32x
   pack that misses a texture still shows the 16x one without blur.
5. A texture that fails keeps its own layer, filled with the missing picture, plus a `Warning`.
   A corrupt texture in a high pack is not replaced by a good one from a lower pack: the author
   sees the mistake.

The missing picture is a 2 x 2 checker (`MISSING_CELLS_PER_SIDE`) of magenta (`MISSING_COLOR_A`,
top left) and black (`MISSING_COLOR_B`) at the tile size.

Memory bound: 256 layers of 256 x 256 RGBA8 is 64 MiB at most. The base game uses 15 layers of
16 x 16 (13 blocks, air included).

## Performance

No hot path: content is loaded once at startup. The costs that matter are bounded rather than
measured: file size and decoder memory per texture are capped, and the array size is capped by
`MAX_LAYERS` and `MAX_TILE_SIZE`. The GPU cost of sampling the array (none measurable with the
base 16 x 16 textures) is in
[benchmarks: Textured blocks](../benchmarks.md#textured-blocks-2026-11-24-step-s7-of-decision-0013)
and [Mipmaps](../benchmarks.md#mipmaps-2026-11-24-step-s8-of-decision-0013); large packs on a slow
GPU are not measured.

## Decisions

- Blocks are data in JSON through `serde_json` - modders know it, and serde was already in the tree - [0013](../decisions/0013-resources-and-textures.md)
- A separate crate between files and core types - `vox-world` stays dependency-free, the renderer stays free of parsers - [0013](../decisions/0013-resources-and-textures.md)
- One 2D array texture, one layer per texture, layer 0 the missing picture - texture repeat and mipmaps without atlas seams - [0013](../decisions/0013-resources-and-textures.md)
- `MAX_LAYERS` = 256, enforced at load - the array layer count every Vulkan device guarantees - [0013](../decisions/0013-resources-and-textures.md)
- The `png` crate, not `image` - one format, much less code - [0013](../decisions/0013-resources-and-textures.md)
- A broken blocks file is an error, a broken texture a warning - the game starts, the mistake is visible - [0013](../decisions/0013-resources-and-textures.md)
- One blocks file per mod, ids in mod load order, names prefixed with the file's namespace - [0014](../decisions/0014-mod-system.md)
- New blocks are appended to `base:blocks.json` - earlier ids and the pinned terrain fingerprints stay stable - [0015](../decisions/0015-deep-world-and-far-horizon.md), [0017](../decisions/0017-biomes-water-trees.md)

## Limits and known gaps

- Blocks are names and textures only: no properties (solid, transparent, liquid, hardness). The
  game decides such things by block name (for example `base:water`).
- Only blocks are data. Items, recipes and biomes are not loaded from files yet.
- Ids depend on file and mod order and nothing is saved; a world save will need a name-to-id table.
- Textures must be opaque in practice: the renderer has no alpha pass, and water is drawn opaque.
- 256 distinct textures is a hard cap across all mods together.
- One `Warning` per failed texture; the caller decides how to show it.

## How to test

```powershell
cargo test -p vox-content
```
Unit tests write temporary packs and in-memory PNGs (all colour types, 16-bit, interlaced,
truncated, crafted headers). `tests/base_assets.rs` loads the real `mods/base/assets` and pins
the ids the terrain fingerprints rely on (`base:grass` 1, `base:dirt` 2, `base:stone` 3,
`base:bedrock` 8, `base:water` 9, `base:gravel` 12). There are no benchmarks.
