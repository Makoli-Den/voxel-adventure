//! Where the game's resources come from: the stack of resource packs, and the shaders read
//! through it.
//!
//! The built-in pack is the `assets/` folder at the bottom (the engine's own resources, the
//! shaders); the `assets/` of every mod goes above it in load order (decision 0014) and every
//! `--pack` above those in command-line order (decision 0013). A folder with a `pack.json` is
//! a shader pack (decision 0021) instead: it is never stacked, so it cannot replace
//! `core:shaders/*`, and its files are read from its own folder in its own namespace.

use std::fs;
use std::path::{Path, PathBuf};

use vox_render::{ShaderSource, ShaderSources};
use vox_resources::{DirPack, PackStack, ResourceError, ResourceId};

use crate::shader_pack::{MANIFEST_FILE, MAX_MANIFEST_BYTES, PackManifest};

/// The root of the source tree, relative to this crate's directory. Temporary, like the shader
/// folder before it (decision 0003): the path is baked in at build time, so a copied executable
/// does not find the built-in pack or mods.
// TODO: look next to the executable once the game is packaged (a later packaging step).
const WORKSPACE_ROOT: &str = "../..";

/// The built-in pack, the engine's own `assets/` folder, inside [`WORKSPACE_ROOT`].
const BUILT_IN_PACK: &str = "assets";

/// The built-in mods folder, the `mods/` folder inside [`WORKSPACE_ROOT`], which holds the base
/// game.
const BUILT_IN_MODS: &str = "mods";

/// The installed shader packs, the `packs/` folder inside [`WORKSPACE_ROOT`], next to `mods/`.
const BUILT_IN_SHADER_PACKS: &str = "packs";

/// Resource id of the terrain vertex shader ([`ShaderSources::chunk_vertex`]).
const CHUNK_VERTEX_SHADER: &str = "core:shaders/chunk.vert";
/// Resource id of the terrain fragment shader ([`ShaderSources::chunk_fragment`]).
const CHUNK_FRAGMENT_SHADER: &str = "core:shaders/chunk.frag";
/// Resource id of the water fragment shader ([`ShaderSources::water_fragment`]).
const WATER_FRAGMENT_SHADER: &str = "core:shaders/water.frag";
/// Resource id of the overlay vertex shader ([`ShaderSources::overlay_vertex`]).
const OVERLAY_VERTEX_SHADER: &str = "core:shaders/overlay.vert";
/// Resource id of the overlay fragment shader ([`ShaderSources::overlay_fragment`]).
const OVERLAY_FRAGMENT_SHADER: &str = "core:shaders/overlay.frag";

/// The built-in pack from the source tree.
pub fn built_in_pack() -> DirPack {
    DirPack::new(workspace_path(BUILT_IN_PACK))
}

/// The built-in mods folder from the source tree, used when no `--mods` is given.
pub fn built_in_mods_dir() -> PathBuf {
    workspace_path(BUILT_IN_MODS)
}

/// The folder of the installed shader packs, one folder each.
pub fn built_in_shader_packs_dir() -> PathBuf {
    workspace_path(BUILT_IN_SHADER_PACKS)
}

/// A shader pack found on disk: its folder and its validated manifest.
#[derive(Clone, Debug)]
pub struct InstalledPack {
    /// The pack's folder; its files are `<root>/<id>/...`.
    pub root: PathBuf,
    /// The pack's `pack.json`.
    pub manifest: PackManifest,
}

/// Whether `root` is a shader pack: a folder with a `pack.json`.
pub fn is_shader_pack(root: &Path) -> bool {
    root.join(MANIFEST_FILE).is_file()
}

/// Reads the shader pack in `root`.
///
/// # Errors
/// The reason, naming the folder: the manifest cannot be read or is refused (a wrong `api`
/// among them).
pub fn read_shader_pack(root: &Path) -> Result<InstalledPack, String> {
    let path = root.join(MANIFEST_FILE);
    let refused = |why: String| format!("shader pack {} refused: {why}", describe_root(root));
    let size = fs::metadata(&path)
        .map_err(|e| refused(e.to_string()))?
        .len();
    if size > MAX_MANIFEST_BYTES as u64 {
        return Err(refused(format!(
            "{MANIFEST_FILE} is larger than {MAX_MANIFEST_BYTES} bytes"
        )));
    }
    let bytes = fs::read(&path).map_err(|e| refused(e.to_string()))?;
    let manifest = PackManifest::parse(&bytes).map_err(|e| refused(e.to_string()))?;
    Ok(InstalledPack {
        root: root.to_owned(),
        manifest,
    })
}

/// The shader packs in the folders inside `dir`, sorted by folder name, and a message for each
/// one that was refused. A missing `dir` holds no packs. A second pack with an id already found
/// is refused.
pub fn discover_shader_packs(dir: &Path) -> (Vec<InstalledPack>, Vec<String>) {
    let mut roots: Vec<PathBuf> = fs::read_dir(dir)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .filter(|path| is_shader_pack(path))
                .collect()
        })
        .unwrap_or_default();
    roots.sort();
    let mut packs = Vec::new();
    let mut problems = Vec::new();
    for root in roots {
        add_shader_pack(&mut packs, &mut problems, &root);
    }
    (packs, problems)
}

/// Reads the shader pack in `root` and adds it to `packs`, or a message to `problems`. A later
/// pack with the id of an earlier one replaces it, so a `--pack` wins over an installed copy.
pub fn add_shader_pack(packs: &mut Vec<InstalledPack>, problems: &mut Vec<String>, root: &Path) {
    match read_shader_pack(root) {
        Ok(pack) => {
            packs.retain(|known| known.manifest.id != pack.manifest.id);
            packs.push(pack);
        }
        Err(problem) => problems.push(problem),
    }
}

/// The shader packs the player can choose from.
#[derive(Clone, Debug, Default)]
pub struct ShaderPacks {
    /// The installed packs, then the `--pack` ones (which replace an installed pack of the same
    /// id).
    pub available: Vec<InstalledPack>,
    /// A message for every pack that was refused.
    pub problems: Vec<String>,
    /// The id of the last `--pack` shader pack: it runs this session, whatever the settings say.
    pub from_command_line: Option<String>,
}

/// The installed shader packs in `installed_dir`, and those among the `--pack` folders `given`.
pub fn shader_packs(installed_dir: &Path, given: &[PathBuf]) -> ShaderPacks {
    let (mut available, mut problems) = discover_shader_packs(installed_dir);
    let mut from_command_line = None;
    for root in given.iter().filter(|root| is_shader_pack(root)) {
        let before = problems.len();
        add_shader_pack(&mut available, &mut problems, root);
        if problems.len() == before {
            from_command_line = available.last().map(|pack| pack.manifest.id.clone());
        }
    }
    ShaderPacks {
        available,
        problems,
        from_command_line,
    }
}

/// The largest shader file a pack may hold, in bytes. Real shaders are a few KiB; the cap keeps
/// a hostile pack from making the game read a huge file into memory.
pub const MAX_SHADER_BYTES: u64 = 256 * 1024;

/// Reads the shader `id` from the shader pack in `root`, as text.
///
/// # Errors
/// Why it cannot: not in the pack, larger than [`MAX_SHADER_BYTES`], a link that leads out of
/// the pack folder, unreadable, or not UTF-8.
pub fn read_pack_shader(root: &Path, id: &ResourceId) -> Result<String, String> {
    let path = root.join(id.namespace()).join(id.path());
    let Ok(real) = path.canonicalize() else {
        return Err("no such file in the pack".to_owned());
    };
    let inside = root
        .canonicalize()
        .is_ok_and(|real_root| real.starts_with(real_root));
    if !inside {
        return Err("it lies outside the pack folder".to_owned());
    }
    let size = fs::metadata(&real).map_err(|e| e.to_string())?.len();
    if size > MAX_SHADER_BYTES {
        return Err(format!("it is larger than {MAX_SHADER_BYTES} bytes"));
    }
    let bytes = fs::read(&real).map_err(|e| e.to_string())?;
    String::from_utf8(bytes).map_err(|_| "it is not UTF-8".to_owned())
}

/// `relative` inside the source tree.
fn workspace_path(relative: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(WORKSPACE_ROOT)
        .join(relative)
}

/// `root` for messages: as given, plus the absolute path when that differs, so a relative
/// `--pack` path shows where it was looked for.
pub fn describe_root(root: &Path) -> String {
    match std::path::absolute(root) {
        Ok(absolute) if absolute != root => format!("{} ({})", root.display(), absolute.display()),
        _ => root.display().to_string(),
    }
}

/// Stacks `built_in` at the bottom, then the `mod_assets` folders (one per mod, in load order),
/// then the `packs`, each over the previous one.
///
/// A mod's assets folder may be missing (a mod without resources), so only `packs` are checked.
///
/// Also returns the `packs` whose root is not a directory, so the caller can warn: such a
/// pack reads as empty, which is almost always a mistyped path.
pub fn pack_stack(
    built_in: DirPack,
    mod_assets: &[PathBuf],
    packs: &[PathBuf],
) -> (PackStack, Vec<PathBuf>) {
    let mut stack = PackStack::new();
    stack.push(built_in);
    for root in mod_assets {
        stack.push(DirPack::new(root));
    }
    let mut missing = Vec::new();
    for root in packs {
        let pack = DirPack::new(root);
        if !pack.exists() {
            missing.push(root.clone());
        }
        stack.push(pack);
    }
    (stack, missing)
}

/// Reads the five shaders from `stack`, each named by its resource id.
///
/// # Errors
/// [`ResourceError::NotFound`] naming the id of a shader no pack has, or
/// [`ResourceError::Io`] when one cannot be read or is not UTF-8.
pub fn load_shaders(stack: &PackStack) -> Result<ShaderSources, ResourceError> {
    Ok(ShaderSources {
        chunk_vertex: load_shader(stack, CHUNK_VERTEX_SHADER)?,
        chunk_fragment: load_shader(stack, CHUNK_FRAGMENT_SHADER)?,
        water_fragment: load_shader(stack, WATER_FRAGMENT_SHADER)?,
        overlay_vertex: load_shader(stack, OVERLAY_VERTEX_SHADER)?,
        overlay_fragment: load_shader(stack, OVERLAY_FRAGMENT_SHADER)?,
    })
}

/// Reads the shader `id` from `stack`.
fn load_shader(stack: &PackStack, id: &str) -> Result<ShaderSource, ResourceError> {
    let id = ResourceId::parse(id)?;
    let text = stack.read_to_string(&id)?;
    Ok(ShaderSource {
        name: id.to_string(),
        text,
    })
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    /// A pack directory under the system temp folder, removed again on drop.
    struct TempPack(PathBuf);

    impl TempPack {
        fn new(label: &str) -> Self {
            let root =
                std::env::temp_dir().join(format!("vox-game-packs-{label}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(&root).unwrap();
            Self(root)
        }

        fn write(&self, relative: &str, contents: impl AsRef<[u8]>) {
            let path = self.0.join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, contents).unwrap();
        }
    }

    impl Drop for TempPack {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn the_built_in_pack_has_every_shader_named_by_its_id() {
        let (stack, missing) = pack_stack(built_in_pack(), &[], &[]);
        assert!(missing.is_empty());
        let shaders = load_shaders(&stack).unwrap();
        assert_eq!(shaders.chunk_vertex.name, CHUNK_VERTEX_SHADER);
        assert_eq!(shaders.chunk_fragment.name, CHUNK_FRAGMENT_SHADER);
        assert_eq!(shaders.water_fragment.name, WATER_FRAGMENT_SHADER);
        assert_eq!(shaders.overlay_vertex.name, OVERLAY_VERTEX_SHADER);
        assert_eq!(shaders.overlay_fragment.name, OVERLAY_FRAGMENT_SHADER);
        assert!(shaders.chunk_vertex.text.contains("void main"));
    }

    #[test]
    fn the_reference_shader_pack_is_installed_and_reads_whole() {
        let (packs, problems) = discover_shader_packs(&built_in_shader_packs_dir());
        assert_eq!(problems, Vec::<String>::new());
        let reference = packs
            .iter()
            .find(|pack| pack.manifest.id == "reference")
            .unwrap();
        let settings = crate::shader_pack::PackSettings::parse("");
        let mut read = |id: &ResourceId| read_pack_shader(&reference.root, id);
        let (pack, skipped) = crate::shader_pack::build(&reference.manifest, &settings, &mut read);
        assert!(skipped.is_empty(), "{skipped:?}");
        let ids: Vec<&str> = pack.effects.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, ["sky", "shadows", "ssao", "beams"]);
        // Every stage compiles, passes the shader check and links with the built-in ones.
        let (stack, _) = pack_stack(built_in_pack(), &[], &[]);
        let built_in = load_shaders(&stack).unwrap();
        assert_eq!(vox_render::check_shader_pack(&pack, &built_in), []);
    }

    #[test]
    fn a_missing_shader_names_its_resource_id() {
        let empty = TempPack::new("empty");
        let (stack, _) = pack_stack(DirPack::new(&empty.0), &[], &[]);
        let error = load_shaders(&stack).unwrap_err().to_string();
        assert!(error.contains(CHUNK_VERTEX_SHADER), "{error}");
    }

    #[test]
    fn a_later_pack_overrides_one_shader_and_leaves_the_rest() {
        let first = TempPack::new("first");
        first.write("core/shaders/chunk.frag", "first");
        first.write("core/shaders/overlay.frag", "first overlay");
        let second = TempPack::new("second");
        second.write("core/shaders/chunk.frag", "second");
        let packs = [first.0.clone(), second.0.clone()];
        let (stack, missing) = pack_stack(built_in_pack(), &[], &packs);
        assert!(missing.is_empty());
        let shaders = load_shaders(&stack).unwrap();
        assert_eq!(shaders.chunk_fragment.text, "second");
        assert_eq!(shaders.overlay_fragment.text, "first overlay");
        assert!(shaders.chunk_vertex.text.contains("void main"));
    }

    #[test]
    fn a_shader_that_is_not_utf8_is_an_io_error() {
        let pack = TempPack::new("not-utf8");
        // 0xFF never occurs in UTF-8.
        pack.write("core/shaders/chunk.frag", [0xFF, 0xFE, 0xFD]);
        let (stack, _) = pack_stack(built_in_pack(), &[], std::slice::from_ref(&pack.0));
        let error = load_shaders(&stack).unwrap_err();
        assert!(
            matches!(&error, ResourceError::Io { id, .. } if id.to_string() == CHUNK_FRAGMENT_SHADER),
            "{error}"
        );
    }

    #[test]
    fn a_relative_root_is_described_with_its_absolute_path() {
        let text = describe_root(Path::new("some_pack"));
        let absolute = std::path::absolute("some_pack").unwrap();
        assert!(text.starts_with("some_pack"), "{text}");
        assert!(text.contains(&absolute.display().to_string()), "{text}");
        let absolute_text = describe_root(&absolute);
        assert_eq!(absolute_text, absolute.display().to_string());
    }

    #[test]
    fn a_pack_that_is_not_a_directory_is_reported_and_reads_as_empty() {
        let missing_root = std::env::temp_dir().join("vox-game-packs-no-such-directory");
        let (stack, missing) =
            pack_stack(built_in_pack(), &[], std::slice::from_ref(&missing_root));
        assert_eq!(missing, vec![missing_root]);
        assert!(load_shaders(&stack).is_ok());
    }

    #[test]
    fn the_stack_is_core_then_mods_then_packs() {
        let module = TempPack::new("order-mod");
        module.write("core/shaders/chunk.frag", "mod");
        module.write("core/shaders/overlay.frag", "mod overlay");
        let pack = TempPack::new("order-pack");
        pack.write("core/shaders/overlay.frag", "pack overlay");
        let (stack, missing) = pack_stack(
            built_in_pack(),
            std::slice::from_ref(&module.0),
            std::slice::from_ref(&pack.0),
        );
        assert!(missing.is_empty());
        assert_eq!(stack.len(), 3);
        let shaders = load_shaders(&stack).unwrap();
        // The mod overrides the engine, the pack overrides the mod.
        assert_eq!(shaders.chunk_fragment.text, "mod");
        assert_eq!(shaders.overlay_fragment.text, "pack overlay");
    }

    #[test]
    fn a_mod_without_an_assets_folder_is_not_reported() {
        let nowhere = std::env::temp_dir().join("vox-game-packs-mod-without-assets");
        let (stack, missing) = pack_stack(built_in_pack(), &[nowhere], &[]);
        assert!(missing.is_empty());
        assert_eq!(stack.len(), 2);
    }

    /// A minimal shader pack manifest with the id `id` and one sky effect.
    fn shader_manifest(id: &str, api: &str) -> String {
        format!(
            r#"{{ "format": 1, "id": "{id}", "version": "0.1.0", "api": "{api}",
                 "effects": [ {{ "id": "sky", "default": true,
                                 "stages": {{ "sky": "{id}:shaders/sky.frag" }} }} ] }}"#
        )
    }

    #[test]
    fn shader_packs_are_found_and_a_wrong_api_is_refused() {
        let dir = TempPack::new("shader-packs");
        dir.write("good/pack.json", shader_manifest("good", "1.0"));
        dir.write("good/good/shaders/sky.frag", "void main() {}");
        dir.write("future/pack.json", shader_manifest("future", "2.0"));
        dir.write("plain/core/shaders/chunk.frag", "not a shader pack");
        let (packs, problems) = discover_shader_packs(&dir.0);
        assert_eq!(packs.len(), 1);
        assert_eq!(packs[0].manifest.id, "good");
        assert_eq!(problems.len(), 1);
        assert!(
            problems[0].contains("future") && problems[0].contains("2.0"),
            "{problems:?}"
        );
        let sky = ResourceId::parse("good:shaders/sky.frag").unwrap();
        assert_eq!(
            read_pack_shader(&packs[0].root, &sky).unwrap(),
            "void main() {}"
        );
        let missing = ResourceId::parse("good:shaders/none.frag").unwrap();
        assert!(read_pack_shader(&packs[0].root, &missing).is_err());
        assert!(!is_shader_pack(&dir.0.join("plain")));
    }

    #[test]
    fn a_shader_over_the_size_cap_is_refused() {
        let dir = TempPack::new("big");
        dir.write("p/pack.json", shader_manifest("p", "1.0"));
        dir.write(
            "p/p/shaders/big.frag",
            vec![b' '; MAX_SHADER_BYTES as usize + 1],
        );
        dir.write("p/p/shaders/ok.frag", vec![b' '; MAX_SHADER_BYTES as usize]);
        let root = dir.0.join("p");
        let big = ResourceId::parse("p:shaders/big.frag").unwrap();
        let ok = ResourceId::parse("p:shaders/ok.frag").unwrap();
        assert!(
            read_pack_shader(&root, &big)
                .unwrap_err()
                .contains("larger")
        );
        assert!(read_pack_shader(&root, &ok).is_ok());
    }

    #[test]
    fn a_link_out_of_the_pack_folder_is_refused() {
        let dir = TempPack::new("link");
        dir.write("secret.frag", "void main() {}");
        dir.write("p/p/shaders/a.frag", "void main() {}");
        let root = dir.0.join("p");
        let link = root.join("p/shaders/leak.frag");
        #[cfg(unix)]
        let linked = std::os::unix::fs::symlink(dir.0.join("secret.frag"), &link).is_ok();
        #[cfg(windows)]
        let linked = std::os::windows::fs::symlink_file(dir.0.join("secret.frag"), &link).is_ok();
        // Creating a link may need a privilege (Windows): then there is nothing to check.
        if linked {
            let leak = ResourceId::parse("p:shaders/leak.frag").unwrap();
            let error = read_pack_shader(&root, &leak).unwrap_err();
            assert!(error.contains("outside"), "{error}");
        }
        let inside = ResourceId::parse("p:shaders/a.frag").unwrap();
        assert!(read_pack_shader(&root, &inside).is_ok());
    }

    #[test]
    fn a_later_pack_with_the_same_id_replaces_the_earlier_one() {
        let first = TempPack::new("shader-first");
        first.write("pack.json", shader_manifest("same", "1.0"));
        let second = TempPack::new("shader-second");
        second.write("pack.json", shader_manifest("same", "1.0"));
        let (mut packs, mut problems) = (Vec::new(), Vec::new());
        add_shader_pack(&mut packs, &mut problems, &first.0);
        add_shader_pack(&mut packs, &mut problems, &second.0);
        assert!(problems.is_empty());
        assert_eq!(packs.len(), 1);
        assert_eq!(packs[0].root, second.0);
    }

    #[test]
    fn a_command_line_shader_pack_is_chosen_and_a_refused_one_is_not() {
        let installed = TempPack::new("shader-installed");
        installed.write("one/pack.json", shader_manifest("one", "1.0"));
        let given = TempPack::new("shader-given");
        given.write("two/pack.json", shader_manifest("two", "1.0"));
        given.write("bad/pack.json", shader_manifest("bad", "9.0"));
        let roots = [
            given.0.join("two"),
            given.0.join("bad"),
            given.0.join("resource-pack"),
        ];
        let packs = shader_packs(&installed.0, &roots);
        let ids: Vec<_> = packs
            .available
            .iter()
            .map(|p| p.manifest.id.as_str())
            .collect();
        assert_eq!(ids, ["one", "two"]);
        assert_eq!(packs.from_command_line.as_deref(), Some("two"));
        assert_eq!(packs.problems.len(), 1);
    }

    #[test]
    fn a_missing_shader_packs_folder_holds_no_packs() {
        let (packs, problems) =
            discover_shader_packs(&std::env::temp_dir().join("vox-game-no-shader-packs"));
        assert!(packs.is_empty() && problems.is_empty());
    }

    #[test]
    fn the_built_in_mods_folder_holds_the_base_mod() {
        assert!(built_in_mods_dir().join("base").join("mod.json").is_file());
    }
}
