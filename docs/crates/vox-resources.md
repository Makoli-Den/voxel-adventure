# vox-resources

## What it is for

The virtual resource file system. Every file the game loads (shaders, blocks files, textures, mod
files) is named by a `namespace:path` id and served by a stack of packs, where a higher pack
overrides a lower one file by file.

It deliberately knows nothing about what the bytes mean: no blocks, images, shaders or mods. It
has no dependencies, so any crate can use it. `vox-content`, `vox-mods` and `vox-game` depend on it.

## Concepts and data

| Type | Holds | Invariants |
|---|---|---|
| `ResourceId` | `namespace` and `path` strings. | Validated once by `parse`; an existing id is always valid. Text form `ns:a/b.png`. |
| `DirPack` | The root directory of one pack. | `ns:a/b.png` is the file `<root>/ns/a/b.png`. The root is not touched until a read. |
| `PackStack` | `Vec<DirPack>`, lowest priority first. | The highest pack that has a file serves it, as a whole. |
| `ResourceError` | `NotFound { id }`, `Io { id, source }`, `InvalidId { text, problem }`. | Hand-written, implements `Error`. |
| `IdProblem` | The first id rule a text breaks. | Carries the bad character where there is one. |

Id rules:
- Namespace: `[a-z0-9_]+`.
- Path: segments of `[a-z0-9_.-]+` separated by `/` (`PATH_SEPARATOR`). No empty segment, no
  segment ending with a dot (rules out `.`, `..` and `a.`), no leading `/`, no backslash.
- No Windows device name (`con`, `prn`, `aux`, `nul`, `com1`-`com9`, `lpt1`-`lpt9`) as the part of a
  namespace or segment before its first dot. `nul.txt` is rejected, `a.nul.txt` is fine.
- Lowercase only, so a pack behaves the same on case-insensitive file systems. A leading dot
  (`.hidden`) is allowed. The extension is part of the path; nothing is appended.

Namespaces in use: `core` for engine resources (shaders), `base` for the base game, and one per
mod (its id, checked with `validate_namespace`).

## Public API

```rust
impl ResourceId {
    pub fn parse(text: &str) -> Result<ResourceId, ResourceError>; // InvalidId on any broken rule
    pub fn namespace(&self) -> &str;
    pub fn path(&self) -> &str;
}
impl Display for ResourceId; impl FromStr for ResourceId;
pub fn validate_namespace(text: &str) -> Result<(), IdProblem>;
pub const NAMESPACE_SEPARATOR: char = ':';
pub const PATH_SEPARATOR: char = '/';
```
`parse` splits at the first `:`; a second `:` is a `BadPathChar(':')`. `validate_namespace` is the
namespace rule alone, shared with the mod loader.

```rust
impl DirPack {
    pub fn new(root: impl Into<PathBuf>) -> DirPack;
    pub fn root(&self) -> &Path;
    pub fn exists(&self) -> bool;
    pub fn read(&self, id: &ResourceId) -> Result<Option<Vec<u8>>, ResourceError>;
    pub fn contains(&self, id: &ResourceId) -> Result<bool, ResourceError>;
}
```
- A missing file (or a file where a directory of the path should be) is `Ok(None)` /
  `Ok(false)`. Any other failure is `Io`.
- A directory where the file should be is `Io` from `read`, but `contains` says `true`.
- A missing root reads as an empty pack. Startup code calls `exists` to warn about a mistyped path.

```rust
impl PackStack {
    pub fn new() -> PackStack;
    pub fn push(&mut self, pack: DirPack);          // above all packs already in the stack
    pub fn read(&self, id: &ResourceId) -> Result<Vec<u8>, ResourceError>;
    pub fn read_to_string(&self, id: &ResourceId) -> Result<String, ResourceError>;
    pub fn contains(&self, id: &ResourceId) -> Result<bool, ResourceError>;
    pub fn source_of(&self, id: &ResourceId) -> Result<&DirPack, ResourceError>;
    pub fn len(&self) -> usize; pub fn is_empty(&self) -> bool;
}
```
- `read`: from the top down, the first pack that has the file. `NotFound` if none. An `Io` error in
  a higher pack is returned as is; a lower pack does not hide a broken override.
- `read_to_string`: as `read`; bytes that are not UTF-8 give `Io` with kind `InvalidData`.
- `contains`: whether any pack has the file. It asks the packs lowest first, so an `Io` error in a
  lower pack is returned even when a higher pack has the file.
- `source_of`: the pack that serves the id, for messages.

## How it works

**Ids** (`id.rs`). `validate` splits at the first `:`, checks the namespace with
`validate_namespace`, then every path segment in order and returns the first `IdProblem`. The
allowed extra characters are named constants (`NAMESPACE_EXTRA_CHARS`, `PATH_EXTRA_CHARS`), the
device names are `RESERVED_NAMES`.

**Packs** (`pack.rs`). `DirPack::file_path` builds `namespace/path` and joins it to the root only
if every component is a plain name (`confined_path`). A valid id always passes; this is a second
line of defence in case the id rules ever loosen. A failure there is a debug assertion and reads
as "absent" in release.

**Override order.** The stack holds packs lowest first; `push` adds on top. The game builds it
in `vox-game/src/packs.rs`: the built-in `assets/` (engine resources such as `core:shaders/*`),
then the assets of every mod in load order (the base game is the mod in `mods/base/assets`), then
every `--pack` directory in command-line order, so a later `--pack` wins. A pack replaces whole files only: to
change one texture, a pack ships that one file and the rest comes from below. A pack may also
replace a whole data file such as `base:blocks.json`.

There is no cache, no directory listing and no `Pack` trait: everything is reached by a known id,
and `DirPack` is the only kind of pack.

## Performance

No hot path. Resources are read at startup (shaders, blocks file, textures, mod files), not per
frame. Each `read` costs up to one filesystem call per pack in the stack; `contains` and
`source_of` use `fs::metadata`. Nothing is measured, because nothing here has shown up as a cost.

## Decisions

- A separate dependency-free crate - shaders, content and mods all need it, and it must not know any of them - [0013](../decisions/0013-resources-and-textures.md)
- Strict lowercase ids with no `..`, no backslash and no device names - one id means one file on every OS, and ids cannot leave a pack - [0013](../decisions/0013-resources-and-textures.md)
- Whole-file override per resource, highest pack wins - simple, and a pack can replace one file - [0013](../decisions/0013-resources-and-textures.md)
- An error in a higher pack is not hidden by a lower one - a broken override should be seen - [0013](../decisions/0013-resources-and-textures.md)
- No `Pack` trait or zip packs until a second pack kind exists - KISS - [0013](../decisions/0013-resources-and-textures.md)
- Mods use their id as their namespace, with the same rule - [0014](../decisions/0014-mod-system.md)

## Limits and known gaps

- Packs are trusted local folders. Ids cannot leave the root, but a symlink inside a pack is
  followed (pinned by a unix-only test). Downloaded packs would need canonical-path checks or a
  ban on symlinks.
- `DirPack::read` has no size limit; callers that need one check it after reading
  (`vox-content` does for textures).
- Only directories: no zip packs, no listing of a pack's files.
- No hot reload: packs are read when the game starts.

## How to test

```powershell
cargo test -p vox-resources
```
Unit tests cover the id rules and the pack lookups; `tests/stack.rs` checks override order,
`source_of`, `NotFound`, UTF-8 errors and that a broken higher pack is not hidden. The two
fixture packs are in `crates/vox-resources/tests/fixtures/` (`low` and `high`). There are no
benchmarks.
