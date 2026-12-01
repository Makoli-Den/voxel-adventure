# vox-mods

The mod system: reading manifests, finding mods on disk, putting them in load order, and running
their Lua scripts in a sandbox. It depends on `vox-resources` (ids, namespaces) and `vox-world`
(`World`, `BlockRegistry`, `BlockId`), and knows nothing about rendering.

The reference for mod authors is [docs/mod-api.md](../mod-api.md). This page is for developers
of the engine.

## Modules

| Module | What it holds |
|---|---|
| `manifest` | `ModManifest`, `ModId`, `ApiVersion`, `Capability`, `MOD_API_VERSION` |
| `discover` | `discover`, `DiscoveredMod` |
| `resolve` | `resolve`: pure function from manifests to a load order |
| `sandbox` | `Sandbox`: one Lua 5.4 state with limits, the bounded log |
| `library` | the cut-down and charged standard library |
| `budget` | `Budget`: instructions, wall time, nesting depth, sticky spent state |
| `api` | the `vox` table, `vox.on`, `print`, `BlockEventKind` |
| `world_handle` | the event table, the world handle, `BlockEvent`, `BlockEdit` |
| `host` | `ModHost`: all running scripts, events in, writes and messages out |
| `text` | `printable`: bounded, single-line text from a mod |
| `error` | `ManifestProblem`, `ModError`, `ResolveError`, `ModFailure` |

## A mod on disk

```
<mods dir>/<id>/mod.json          the manifest (outside the pack, no pack can override it)
<mods dir>/<id>/assets/           the mod's resource pack, laid out like the built-in assets/
<mods dir>/<id>/assets/<id>/...   the mod's own namespace
```

## Manifest (`mod.json`)

Strict JSON: an unknown key is an error. A UTF-8 byte order mark is skipped. At most
`MAX_MANIFEST_BYTES` (64 KiB).

| Field | Required | Rule |
|---|---|---|
| `format` | yes | must be `MANIFEST_FORMAT` (1); read first, so another format gets its own message |
| `id` | yes | a namespace (same rule as a `ResourceId` namespace), not `core` (`RESERVED_MOD_ID`), equal to the folder name |
| `version` | yes | semver, for example `1.0.0` |
| `api` | yes | `MAJOR.MINOR`, plain decimals, no leading zeros |
| `dependencies` | no | object of mod id to semver requirement (`"^0.1"`); a repeated key is an error |
| `entry` | no | the entry script as a resource id in the mod's own namespace (`ruby:scripts/main.lua`); absent means a data-only mod |
| `capabilities` | no | list of `"world.read"`, `"world.write"`; a repeat is an error |

`ApiVersion::is_supported_by`: same major, and the mod's minor is not above the game's.
`MOD_API_VERSION` is 1.0. Major 0 has no special meaning.

## Discovery (`discover`)

- Every immediate subfolder with a `mod.json` is a mod; other folders and files are ignored.
- The result is ordered by folder name.
- Links are never followed: a mod folder, a `mod.json` or an `assets` that is a symbolic link or
  a junction is `ModError::Symlink`. `assets` may be absent; if present it must be a directory.
- Only manifests are read: no script runs and no asset is opened.
- All problems of a folder are returned together.

The game calls `discover` on every mods folder and treats an id found in two folders as an error
(it reaches `resolve` as a duplicate).

## Resolution (`resolve`)

Pure: no file system, no clock. The same manifests give the same order in any input order.

Checks, all problems collected:
1. duplicate ids (the lowest version stands for the id in later checks), and an API the game
   does not support;
2. each dependency: missing (`MissingDependency`) or outside the requirement
   (`VersionMismatch`);
3. cycles: one `Cycle` error per strongly connected component, with a shortest path.

Order: Kahn's algorithm, always taking the smallest ready id, so dependencies come first and
free mods are ordered by id. A missing dependency is not an edge, so it never shows as a cycle.

## The sandbox

One `Sandbox` per scripted mod: a Lua 5.4 state (`mlua`, Lua built from source), main thread
only (`ModHost` is not `Send`).

Opened libraries: `base`, `string`, `table`, `math`, `utf8`. Not opened: `io`, `os`, `package`
(no `require`), `debug`, `coroutine`. Code is loaded as text only (`ChunkMode::Text`); bytecode
is refused.

Removed or changed by `library::restrict`:
- Removed globals: `dofile`, `loadfile`, `load`, `collectgarbage`, `xpcall`, `warn`.
- `string`: only `byte`, `char`, `format`, `len`, `lower`, `rep`, `reverse`, `sub`, `upper` are
  kept (all charged). `find` is replaced by a plain-text search in Rust (`memchr::memmem`); its
  fourth argument is ignored. `dump` and the pattern functions are gone.
- `table`: every function charged; tables with `__index`, `__newindex` or `__len` in their
  metatable are refused.
- `utf8`: every function charged, including the iterator `utf8.codes` returns.
- `tonumber`: charged.
- `pcall`: re-raises a spent budget or a caught memory error instead of returning `false`.
- `setmetatable`: refuses a metatable with a `__gc` field.
- `print`: replaced by the bounded log (see `api`).

### Charging

A count hook charges `HOOK_INTERVAL` instructions every `HOOK_INTERVAL` VM instructions and
checks the clock. Library and host functions charge for work done in C:
- one instruction per argument and per result;
- one per `BYTES_PER_INSTRUCTION` (32) bytes of string arguments and results;
- `string.rep`: at least one per repetition, before it allocates;
- `table.insert`/`remove` with a position: the table length; `move`, `unpack`, `concat`: the
  element count; `sort`: `n log2 n` plus the bytes of string elements per comparison level;
- `utf8.codes` steps: the bytes moved over;
- world functions: one per argument plus `WORLD_LOOKUP_INSTRUCTIONS` (4), plus the name bytes.

Outside a host call the budget is zero, so no mod code runs between calls.

### Sticky budgets

Once a call runs out of instructions or time, or a memory error passes through a host function
or `pcall`, the `Budget` is marked spent for good:
- every later check raises again, and `pcall` re-raises;
- the hook switches to every instruction and every call, so nothing runs while the error
  unwinds;
- `Sandbox::run` refuses every later call and the host disables the mod.

A memory error raised by the VM can be hidden from `pcall` (a `__close` that raises another
error); the mod then keeps running, still held at its memory cap.

### Limits

All provisional until measured on a low-end device.

| Constant | Value | Meaning |
|---|---|---|
| `HOOK_INTERVAL` | 1,000 | instructions between two budget checks |
| `MAX_INSTRUCTIONS_PER_CALL` | 200,000 | one event handler call |
| `MAX_INSTRUCTIONS_AT_LOAD` | 10,000,000 | running the entry script |
| `MAX_CALL_WALL_TIME` | 50 ms | one event handler call |
| `MAX_LOAD_WALL_TIME` | 2 s | running the entry script |
| `MAX_HOST_CALL_DEPTH` | 16 | nesting of host functions that call back into Lua (`pcall`, `print`, charged library functions); an ordinary, catchable error |
| `MAX_MOD_MEMORY` | 4 MiB | memory cap of one Lua state |
| `MAX_LOG_LINES_PER_CALL` | 16 | `print` lines per call; the rest are counted |
| `MAX_LOG_LINE_BYTES` | 1024 | one log line |
| `BYTES_PER_INSTRUCTION` | 32 | bytes of C work per charged instruction |
| `MAX_SCRIPT_BYTES` | 1 MiB | entry script size |
| `MAX_EDITS_PER_CALL` | 64 | writes one mod may queue per handler call; one more disables the mod |
| `MAX_EDITS_PER_EVENT` | 256 (`MODS_AT_FULL_WRITES` 4 x 64) | writes of all mods per event; the rest are dropped with a log line |
| `MAX_FAILURE_MESSAGE_BYTES` | 4096 | a failure message, one line |
| `MAX_MANIFEST_BYTES` | 64 KiB | manifest size |

Known residual: `..`, `==` and `<` on two long strings are one instruction each. The memory cap
bounds their cost and the clock stops a loop of them at the next check (measured worst case in
[docs/benchmarks.md](../benchmarks.md)).

## The host API

### `ModHost::start(&[DiscoveredMod]) -> (ModHost, Vec<ModStatus>)`

For each mod with an `entry`, in load order:
- `read_entry` reads `<mod dir>/assets/<id>/<path>` from the mod's own folder, never through
  the pack stack. Every path component must be a plain name and none may be a link.
- A fresh `Sandbox` runs the script under the load limits. `vox.on` works only during this run,
  so the set of handled events is fixed after startup.
- `ModStatus::Loaded` or `ModStatus::Disabled { failure }`. A failure disables only that mod.

Data-only mods get no state and no status.

### `ModHost::block_event(&BlockEvent, &World, &BlockRegistry) -> Vec<BlockEdit>`

- Returns at once, allocating nothing, if no running mod handles the event kind
  (`has_handler`).
- Calls each mod's handler in load order with a fresh event table
  `{ x, y, z, block = "ns:name" }` and a world handle.
- All handlers read the same `World`: writes are only queued.
- Returns the writes in load order, each mod's in its own order, capped at
  `MAX_EDITS_PER_EVENT`.
- A failing mod is removed from the host; its writes of that call are dropped and a
  `MessageKind::Disabled` is queued.

The game applies the writes, skips the bedrock row and no-op writes, and sends no events for
them (see [vox-game, Editing](vox-game.md#editing)).

### Events

| `BlockEventKind` | Lua name | `event.block` |
|---|---|---|
| `BlockBroken` | `block_broken` | the block that was there |
| `BlockPlaced` | `block_placed` | the block that was placed |

### World handle

A table with `get_block` and `set_block`, created in an `mlua` scope that ends with the call: a
handle kept by the script fails in the next call.

| Function | Capability | Returns |
|---|---|---|
| `world:get_block(x, y, z)` | `world.read` | the block name, or `nil` if the chunk is not in the game's `World` |
| `world:set_block(x, y, z, name)` | `world.write` | `true` (queued) or `false` if the chunk is not in the `World` |

Coordinates are integers within `i32` (a float without fraction is accepted, a string is not).
A wrong argument is an ordinary error. Three mistakes are recorded in the call's `CallRecord`
and disable the mod even if `pcall` catches them: a missing capability, an unknown block name,
and more than `MAX_EDITS_PER_CALL` writes. After a mistake both functions refuse every call.

### Messages

`ModHost::take_messages` drains `ModMessage { id, kind }`:
- `MessageKind::Log(line)`: a printed line, made one-line and cut to `MAX_LOG_LINE_BYTES`;
- `MessageKind::LinesDropped(n)`: lines over `MAX_LOG_LINES_PER_CALL` in one call;
- `MessageKind::Disabled(failure)`: the mod failed while running.

Other queries: `is_enabled(id)`, `has_handler(kind)`, `used_memory(id)`.

## Tests

- Unit tests in every module (`manifest`, `resolve`, `budget`, `sandbox`, `library`, `host`,
  `world_handle`, `api`, `text`, `discover`).
- `tests/discover.rs` with fixtures in `tests/fixtures/broken` and `tests/fixtures/chain`.
- The `host` tests run the script fixtures in `tests/fixtures/scripts/`: `endless_handler`,
  `endless_load`, `memory_bomb`, `pcall_loop`, `chatty`, `tamper`, `syntax`, `data_only`,
  `no_script`, `hello`.

Why it is built this way: decision 0014 in [`docs/decisions/`](../decisions/0014-mod-system.md).
