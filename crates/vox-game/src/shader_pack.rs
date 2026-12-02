//! Shader packs as the game sees them (decision 0021): the `pack.json` manifest, the player's
//! choices for packs (which pack, which effects, which option values), the rows of the shader
//! pack page, and the renderer's [`ShaderPack`] built from a manifest and those choices.
//!
//! Pure: the pack's shader files come in through a reader closure, so every rule is a unit
//! test. Parsing validates everything once, so a [`PackManifest`] cannot hold a wrong id, a
//! stage outside the pack's namespace or an option whose default is not one of its values.

use std::collections::BTreeMap;
use std::fmt;

use semver::Version;
use serde::Deserialize;
use vox_mods::ApiVersion;
use vox_render::{
    Effect, EffectStages, Need, SHADER_API_VERSION, SHADOW_DISTANCE_RANGE, SHADOW_RESOLUTION_RANGE,
    ShaderPack, ShaderSource, SkippedEffect,
};
use vox_resources::{ResourceId, validate_namespace};

use crate::settings::KEY_VALUE_SEPARATOR;

/// The manifest's file name, in the root of a shader pack's folder.
pub const MANIFEST_FILE: &str = "pack.json";
/// The manifest layout this game reads.
pub const MANIFEST_FORMAT: u32 = 1;
/// Largest manifest that is parsed, 64 KiB, as for a mod's manifest: a real one is a few KiB.
pub const MAX_MANIFEST_BYTES: usize = 64 * 1024;
/// The UTF-8 byte order mark some Windows editors write; JSON parsers reject it.
const UTF8_BOM: &[u8] = b"\xEF\xBB\xBF";
/// The value of `shader_pack` in the settings that means "no pack", and so a pack id no pack
/// may have.
pub const NO_PACK: &str = "none";
/// The engine's own namespace; a pack may not take it (its files would be the built-in ones).
const ENGINE_NAMESPACE: &str = "core";
/// The option the renderer reads as the shadow map side in texels.
pub const SHADOW_RESOLUTION_OPTION: &str = "shadow_resolution";
/// The option the renderer reads as the width of the shadowed area in blocks.
pub const SHADOW_DISTANCE_OPTION: &str = "shadow_distance";
/// The shadow map side when the pack does not choose one: the size the cost budget of
/// decision 0021 is measured at.
const DEFAULT_SHADOW_RESOLUTION: u32 = 2048;
/// The shadowed width when the pack does not choose one, in blocks: the ground around the
/// player, 4 chunks to each side.
const DEFAULT_SHADOW_DISTANCE: u32 = 128;
/// The values of a built-in shadow option grow by this factor, from the bottom of the
/// renderer's range to its top.
const SHADOW_OPTION_FACTOR: u32 = 2;
/// The prefix GLSL reserves for its own macros (`GL_...`), refused for option names since the
/// name becomes a `#define`.
const GLSL_RESERVED_PREFIX: &str = "gl_";

/// The settings key of the chosen pack.
const SHADER_PACK_KEY: &str = "shader_pack";
/// The settings key prefix of an effect switch: `pack.<effect>=on|off`.
const EFFECT_KEY_PREFIX: &str = "pack.";
/// The settings key prefix of an option value: `pack.option.<name>=<value>`.
const OPTION_KEY_PREFIX: &str = "pack.option.";
/// The settings value of a switched-on effect.
const ON: &str = "on";
/// The settings value of a switched-off effect.
const OFF: &str = "off";

/// The stage names of `pack.json`, each a slot of [`EffectStages`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    Shadow,
    ShadowFragment,
    ChunkVertex,
    ChunkFragment,
    WaterVertex,
    WaterFragment,
    Sky,
    AdditiveVertex,
    AdditiveFragment,
    Post,
}

impl Stage {
    const ALL: [Self; 10] = [
        Self::Shadow,
        Self::ShadowFragment,
        Self::ChunkVertex,
        Self::ChunkFragment,
        Self::WaterVertex,
        Self::WaterFragment,
        Self::Sky,
        Self::AdditiveVertex,
        Self::AdditiveFragment,
        Self::Post,
    ];

    /// The key in `pack.json`.
    const fn name(self) -> &'static str {
        match self {
            Self::Shadow => "shadow",
            Self::ShadowFragment => "shadow_fragment",
            Self::ChunkVertex => "chunk_vertex",
            Self::ChunkFragment => "chunk_fragment",
            Self::WaterVertex => "water_vertex",
            Self::WaterFragment => "water_fragment",
            Self::Sky => "sky",
            Self::AdditiveVertex => "additive_vertex",
            Self::AdditiveFragment => "additive_fragment",
            Self::Post => "post",
        }
    }

    /// Puts `source` into the slot of `stages` this stage fills; a post pass is appended.
    fn fill(self, stages: &mut EffectStages, source: ShaderSource) {
        let slot = match self {
            Self::Shadow => &mut stages.shadow_vertex,
            Self::ShadowFragment => &mut stages.shadow_fragment,
            Self::ChunkVertex => &mut stages.chunk_vertex,
            Self::ChunkFragment => &mut stages.chunk_fragment,
            Self::WaterVertex => &mut stages.water_vertex,
            Self::WaterFragment => &mut stages.water_fragment,
            Self::Sky => &mut stages.sky,
            Self::AdditiveVertex => &mut stages.additive_vertex,
            Self::AdditiveFragment => &mut stages.additive_fragment,
            Self::Post => return stages.post.push(source),
        };
        *slot = Some(source);
    }
}

/// The name of a need in `pack.json`.
const fn need_name(need: Need) -> &'static str {
    match need {
        Need::SceneDepth => "scene_depth",
    }
}

/// Every need a pack may name.
const NEEDS: [Need; 1] = [Need::SceneDepth];

/// Why a `pack.json` was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ManifestError {
    /// The file is larger than [`MAX_MANIFEST_BYTES`].
    TooLarge,
    /// `format` is not [`MANIFEST_FORMAT`].
    UnsupportedFormat(u64),
    /// Not JSON of the expected shape (an unknown key, a wrong type, a missing field).
    Json(String),
    /// The pack id is not a namespace, or is reserved.
    BadId(String, String),
    /// The version is not semantic versioning.
    BadVersion(String, String),
    /// `api` is not `MAJOR.MINOR`.
    BadApi(String),
    /// The pack needs a shader API this game does not have.
    UnsupportedApi(ApiVersion),
    /// An effect id is not a namespace-like name.
    BadEffectId(String),
    /// Two effects have the same id.
    DuplicateEffect(String),
    /// An effect fills no stage.
    NoStages(String),
    /// A stage name that does not exist (effect, stage).
    UnknownStage(String, String),
    /// A stage's file is not a resource id of the pack's own namespace (effect, text, why).
    BadStage(String, String, String),
    /// A need that does not exist (effect, need).
    UnknownNeed(String, String),
    /// An option name that cannot be a `#define` or a settings key.
    BadOptionName(String),
    /// Two options have the same name.
    DuplicateOption(String),
    /// An option without values.
    NoValues(String),
    /// An option whose default is not one of its values.
    DefaultNotAValue(String),
    /// A value of a shadow option the renderer cannot use (option, value).
    OutOfRange(String, String),
}

impl fmt::Display for ManifestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge => write!(
                f,
                "{MANIFEST_FILE} is larger than {MAX_MANIFEST_BYTES} bytes"
            ),
            Self::UnsupportedFormat(found) => write!(
                f,
                "format {found} is not supported, this game reads format {MANIFEST_FORMAT}"
            ),
            Self::Json(message) => write!(f, "{MANIFEST_FILE}: {message}"),
            Self::BadId(text, why) => write!(f, "invalid pack id `{text}`: {why}"),
            Self::BadVersion(text, why) => write!(f, "invalid version `{text}`: {why}"),
            Self::BadApi(text) => {
                write!(f, "invalid api `{text}`: expected MAJOR.MINOR like `1.0`")
            }
            Self::UnsupportedApi(found) => write!(
                f,
                "the pack needs shader API {found}, this game has {}.{} (same major, minor up to it)",
                SHADER_API_VERSION.0, SHADER_API_VERSION.1
            ),
            Self::BadEffectId(text) => {
                write!(f, "invalid effect id `{text}`: use [a-z0-9_]")
            }
            Self::DuplicateEffect(id) => write!(f, "effect `{id}` is declared twice"),
            Self::NoStages(id) => write!(f, "effect `{id}` fills no stage"),
            Self::UnknownStage(effect, stage) => {
                write!(f, "effect `{effect}`: unknown stage `{stage}`")
            }
            Self::BadStage(effect, text, why) => {
                write!(f, "effect `{effect}`: stage file `{text}`: {why}")
            }
            Self::UnknownNeed(effect, need) => {
                write!(f, "effect `{effect}`: unknown need `{need}`")
            }
            Self::BadOptionName(name) => write!(
                f,
                "invalid option name `{name}`: use [a-z0-9_], start with a letter, not `{GLSL_RESERVED_PREFIX}`"
            ),
            Self::DuplicateOption(name) => write!(f, "option `{name}` is declared twice"),
            Self::NoValues(name) => write!(f, "option `{name}` has no values"),
            Self::DefaultNotAValue(name) => {
                write!(f, "option `{name}`: the default is not one of the values")
            }
            Self::OutOfRange(name, value) => write!(
                f,
                "option `{name}`: value {value} is outside what the renderer takes ({})",
                shadow_range_text(name)
            ),
        }
    }
}

impl std::error::Error for ManifestError {}

/// The renderer's range of a shadow option, for messages.
fn shadow_range_text(name: &str) -> String {
    if name == SHADOW_RESOLUTION_OPTION {
        format!(
            "a power of two from {} to {}",
            SHADOW_RESOLUTION_RANGE.start(),
            SHADOW_RESOLUTION_RANGE.end()
        )
    } else {
        format!(
            "{} to {} blocks",
            SHADOW_DISTANCE_RANGE.start(),
            SHADOW_DISTANCE_RANGE.end()
        )
    }
}

/// One effect of a manifest, validated.
#[derive(Clone, Debug, PartialEq)]
pub struct PackEffect {
    /// The effect's id: `[a-z0-9_]+`, unique in the pack.
    pub id: String,
    /// Whether the effect is on when the player has not switched it.
    pub default: bool,
    /// What the device must offer.
    pub needs: Vec<Need>,
    /// The stages it fills and their files, all in the pack's namespace; never empty. `post`
    /// may appear several times, once per pass in order.
    stages: Vec<(Stage, ResourceId)>,
    /// How many quads the additive stage draws (0 when not given; the renderer then skips an
    /// additive effect with the reason).
    pub additive_instances: u32,
}

impl PackEffect {
    /// Whether the effect has a shadow pass, so the shadow options matter.
    fn has_shadow(&self) -> bool {
        self.stages.iter().any(|(stage, _)| *stage == Stage::Shadow)
    }
}

/// One option of a manifest: a name and the values the player can pick, as their text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackOption {
    /// The name: `[a-z][a-z0-9_]*`; the `#define` is the name in capitals.
    pub name: String,
    /// The values, as written in JSON (numbers); never empty.
    pub values: Vec<String>,
    /// The index of the default value.
    pub default: usize,
}

impl PackOption {
    /// The `#define` name: the option name in capitals (`ssao_samples` -> `SSAO_SAMPLES`).
    pub fn define_name(&self) -> String {
        self.name.to_ascii_uppercase()
    }

    /// The index of the value the player chose in `settings`, or the default.
    fn chosen(&self, settings: &PackSettings) -> usize {
        settings
            .options
            .get(&self.name)
            .and_then(|value| self.values.iter().position(|known| known == value))
            .unwrap_or(self.default)
    }
}

/// A validated `pack.json`.
#[derive(Clone, Debug, PartialEq)]
pub struct PackManifest {
    /// The pack's id and the namespace of its files.
    pub id: String,
    /// The pack's own version.
    pub version: Version,
    /// The shader API it was written for; supported by this game.
    pub api: ApiVersion,
    /// The effects, in file order (post passes run in this order).
    pub effects: Vec<PackEffect>,
    /// The options, in file order; the shadow options are added with the renderer's values when
    /// an effect has a shadow stage and the pack does not declare them.
    pub options: Vec<PackOption>,
}

/// The manifest as written.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawManifest {
    /// Checked by [`FormatHeader`] first.
    #[serde(rename = "format")]
    _format: u32,
    id: String,
    version: String,
    api: String,
    #[serde(default)]
    effects: Vec<RawEffect>,
    #[serde(default)]
    options: Pairs<RawOption>,
}

/// An effect as written.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawEffect {
    id: String,
    #[serde(default)]
    default: bool,
    #[serde(default)]
    needs: Vec<String>,
    stages: Pairs<StageFiles>,
    #[serde(default)]
    additive_instances: u32,
}

/// A stage's file as written: one resource id, or a list of them for several post passes.
#[derive(Deserialize)]
#[serde(untagged)]
enum StageFiles {
    One(String),
    Many(Vec<String>),
}

/// An option as written.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawOption {
    values: Vec<serde_json::Number>,
    default: serde_json::Number,
}

/// Only `format`, read leniently first, so a future format says so instead of failing on an
/// unknown key.
#[derive(Deserialize)]
struct FormatHeader {
    format: Option<u64>,
}

/// A JSON object as its pairs in file order: a map type would keep only the last of two equal
/// keys without a word, and the order of options is the order of the page.
struct Pairs<V>(Vec<(String, V)>);

impl<V> Default for Pairs<V> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<'de, V: Deserialize<'de>> Deserialize<'de> for Pairs<V> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct PairsVisitor<V>(std::marker::PhantomData<V>);

        impl<'de, V: Deserialize<'de>> serde::de::Visitor<'de> for PairsVisitor<V> {
            type Value = Pairs<V>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an object")
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut pairs = Vec::new();
                while let Some(pair) = map.next_entry::<String, V>()? {
                    pairs.push(pair);
                }
                Ok(Pairs(pairs))
            }
        }

        deserializer.deserialize_map(PairsVisitor(std::marker::PhantomData))
    }
}

impl PackManifest {
    /// Parses and validates the bytes of a `pack.json`.
    ///
    /// # Errors
    /// The first [`ManifestError`] found.
    pub fn parse(json: &[u8]) -> Result<Self, ManifestError> {
        if json.len() > MAX_MANIFEST_BYTES {
            return Err(ManifestError::TooLarge);
        }
        let json = json.strip_prefix(UTF8_BOM).unwrap_or(json);
        if let Ok(FormatHeader {
            format: Some(found),
        }) = serde_json::from_slice(json)
        {
            if found != u64::from(MANIFEST_FORMAT) {
                return Err(ManifestError::UnsupportedFormat(found));
            }
        }
        let raw: RawManifest =
            serde_json::from_slice(json).map_err(|e| ManifestError::Json(e.to_string()))?;
        Self::from_raw(raw)
    }

    fn from_raw(raw: RawManifest) -> Result<Self, ManifestError> {
        let id = raw.id;
        validate_namespace(&id).map_err(|why| ManifestError::BadId(id.clone(), why.to_string()))?;
        if id == NO_PACK || id == ENGINE_NAMESPACE {
            return Err(ManifestError::BadId(id, "the name is reserved".to_owned()));
        }
        let version = Version::parse(&raw.version)
            .map_err(|e| ManifestError::BadVersion(raw.version.clone(), e.to_string()))?;
        let api = ApiVersion::parse(&raw.api).map_err(|_| ManifestError::BadApi(raw.api))?;
        let game = ApiVersion::new(SHADER_API_VERSION.0, SHADER_API_VERSION.1);
        if !api.is_supported_by(game) {
            return Err(ManifestError::UnsupportedApi(api));
        }
        let mut effects: Vec<PackEffect> = Vec::with_capacity(raw.effects.len());
        for effect in raw.effects {
            let effect = parse_effect(effect, &id)?;
            if effects.iter().any(|known| known.id == effect.id) {
                return Err(ManifestError::DuplicateEffect(effect.id));
            }
            effects.push(effect);
        }
        let mut options: Vec<PackOption> = Vec::with_capacity(raw.options.0.len());
        for (name, option) in raw.options.0 {
            let option = parse_option(name, option)?;
            if options.iter().any(|known| known.name == option.name) {
                return Err(ManifestError::DuplicateOption(option.name));
            }
            options.push(option);
        }
        if effects.iter().any(PackEffect::has_shadow) {
            for (name, default, range) in [
                (
                    SHADOW_RESOLUTION_OPTION,
                    DEFAULT_SHADOW_RESOLUTION,
                    (
                        *SHADOW_RESOLUTION_RANGE.start(),
                        *SHADOW_RESOLUTION_RANGE.end(),
                    ),
                ),
                (
                    SHADOW_DISTANCE_OPTION,
                    DEFAULT_SHADOW_DISTANCE,
                    (
                        *SHADOW_DISTANCE_RANGE.start() as u32,
                        *SHADOW_DISTANCE_RANGE.end() as u32,
                    ),
                ),
            ] {
                if !options.iter().any(|option| option.name == name) {
                    options.push(built_in_option(name, default, range));
                }
            }
        }
        Ok(Self {
            id,
            version,
            api,
            effects,
            options,
        })
    }
}

/// A shadow option the pack did not declare: the values from `range.0` doubling up to
/// `range.1`, with `default` chosen.
fn built_in_option(name: &str, default: u32, range: (u32, u32)) -> PackOption {
    let mut values = Vec::new();
    let mut value = range.0;
    while value <= range.1 {
        values.push(value.to_string());
        value = value.saturating_mul(SHADOW_OPTION_FACTOR);
    }
    let default = values
        .iter()
        .position(|text| *text == default.to_string())
        .unwrap_or(0);
    PackOption {
        name: name.to_owned(),
        values,
        default,
    }
}

/// Validates one effect of the pack `pack_id`.
fn parse_effect(raw: RawEffect, pack_id: &str) -> Result<PackEffect, ManifestError> {
    let id = raw.id;
    if validate_namespace(&id).is_err() {
        return Err(ManifestError::BadEffectId(id));
    }
    let mut needs = Vec::with_capacity(raw.needs.len());
    for name in raw.needs {
        let need = NEEDS
            .into_iter()
            .find(|need| need_name(*need) == name)
            .ok_or_else(|| ManifestError::UnknownNeed(id.clone(), name))?;
        needs.push(need);
    }
    if raw.stages.0.is_empty() {
        return Err(ManifestError::NoStages(id));
    }
    let mut stages = Vec::with_capacity(raw.stages.0.len());
    for (name, files) in raw.stages.0 {
        let stage = Stage::ALL
            .into_iter()
            .find(|stage| stage.name() == name)
            .ok_or_else(|| ManifestError::UnknownStage(id.clone(), name.clone()))?;
        if stages.iter().any(|(known, _)| *known == stage) {
            return Err(ManifestError::UnknownStage(id, format!("{name} (twice)")));
        }
        let files = match files {
            StageFiles::One(file) => vec![file],
            StageFiles::Many(files) if stage == Stage::Post && !files.is_empty() => files,
            StageFiles::Many(_) => {
                return Err(ManifestError::BadStage(
                    id,
                    name,
                    "only `post` takes a list of files, and not an empty one".to_owned(),
                ));
            }
        };
        for file in files {
            let resource = ResourceId::parse(&file)
                .map_err(|e| ManifestError::BadStage(id.clone(), file.clone(), e.to_string()))?;
            if resource.namespace() != pack_id {
                return Err(ManifestError::BadStage(
                    id,
                    file,
                    format!("a pack's files live in its own namespace, `{pack_id}:`"),
                ));
            }
            stages.push((stage, resource));
        }
    }
    Ok(PackEffect {
        id,
        default: raw.default,
        needs,
        stages,
        additive_instances: raw.additive_instances,
    })
}

/// Whether `name` can be an option: a namespace-like name starting with a letter (a `#define`
/// cannot start with a digit), not GLSL's reserved prefix.
fn is_option_name(name: &str) -> bool {
    validate_namespace(name).is_ok()
        && name.starts_with(|c: char| c.is_ascii_lowercase())
        && !name.starts_with(GLSL_RESERVED_PREFIX)
}

/// Validates one option; the shadow options must hold values the renderer takes.
fn parse_option(name: String, raw: RawOption) -> Result<PackOption, ManifestError> {
    if !is_option_name(&name) {
        return Err(ManifestError::BadOptionName(name));
    }
    if raw.values.is_empty() {
        return Err(ManifestError::NoValues(name));
    }
    for value in &raw.values {
        if !shadow_value_fits(&name, value) {
            return Err(ManifestError::OutOfRange(name, value.to_string()));
        }
    }
    let values: Vec<String> = raw.values.iter().map(ToString::to_string).collect();
    let default = raw.default.to_string();
    let Some(default) = values.iter().position(|value| *value == default) else {
        return Err(ManifestError::DefaultNotAValue(name));
    };
    Ok(PackOption {
        name,
        values,
        default,
    })
}

/// Whether `value` suits the option `name`: anything for a pack's own option, the renderer's
/// range for the two shadow options.
fn shadow_value_fits(name: &str, value: &serde_json::Number) -> bool {
    match name {
        SHADOW_RESOLUTION_OPTION => value
            .as_u64()
            .and_then(|side| u32::try_from(side).ok())
            .is_some_and(|side| side.is_power_of_two() && SHADOW_RESOLUTION_RANGE.contains(&side)),
        SHADOW_DISTANCE_OPTION => value
            .as_f64()
            .is_some_and(|width| SHADOW_DISTANCE_RANGE.contains(&(width as f32))),
        _ => true,
    }
}

/// The player's shader pack choices as the settings file keeps them. Effects and options are
/// keyed by name only, so a choice carries over to another pack with an effect of that name.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PackSettings {
    /// The chosen pack's id; `None` is the built-in frame (`shader_pack=none`).
    pub shader_pack: Option<String>,
    /// Effect switches the player set; an effect not listed keeps its manifest default.
    pub effects: BTreeMap<String, bool>,
    /// Option values the player chose, as text; a value the pack does not offer counts as unset.
    pub options: BTreeMap<String, String>,
}

impl PackSettings {
    /// Reads the shader pack lines of the settings text; every other line is skipped, and so
    /// is a line it does not understand.
    pub fn parse(text: &str) -> Self {
        let mut settings = Self::default();
        for line in text.lines() {
            let Some((key, value)) = line.split_once(KEY_VALUE_SEPARATOR) else {
                continue;
            };
            let (key, value) = (key.trim(), value.trim());
            if key == SHADER_PACK_KEY {
                settings.shader_pack =
                    (value != NO_PACK && !value.is_empty()).then(|| value.to_owned());
            } else if let Some(name) = key.strip_prefix(OPTION_KEY_PREFIX) {
                settings.options.insert(name.to_owned(), value.to_owned());
            } else if let Some(effect) = key.strip_prefix(EFFECT_KEY_PREFIX) {
                match value {
                    ON => settings.effects.insert(effect.to_owned(), true),
                    OFF => settings.effects.insert(effect.to_owned(), false),
                    _ => None,
                };
            }
        }
        settings
    }

    /// The settings file lines of these choices.
    pub fn to_text(&self) -> String {
        let sep = KEY_VALUE_SEPARATOR;
        let pack = self.shader_pack.as_deref().unwrap_or(NO_PACK);
        let mut text = format!("{SHADER_PACK_KEY}{sep}{pack}\n");
        for (effect, on) in &self.effects {
            let value = if *on { ON } else { OFF };
            text.push_str(&format!("{EFFECT_KEY_PREFIX}{effect}{sep}{value}\n"));
        }
        for (name, value) in &self.options {
            text.push_str(&format!("{OPTION_KEY_PREFIX}{name}{sep}{value}\n"));
        }
        text
    }

    /// Whether `effect` is on: the player's switch, or the manifest's default.
    pub fn is_on(&self, effect: &PackEffect) -> bool {
        self.effects
            .get(&effect.id)
            .copied()
            .unwrap_or(effect.default)
    }
}

/// Reads one shader of a pack: its text, or why it cannot be read.
pub type ReadShader<'a> = dyn FnMut(&ResourceId) -> Result<String, String> + 'a;

/// The renderer's pack for `manifest` with the player's `settings`: the switched-on effects in
/// file order, every option as a `#define`, the shadow options as numbers. An effect whose file
/// `read` cannot deliver is left out and returned as skipped, as the renderer skips an effect
/// whose shader fails.
pub fn build(
    manifest: &PackManifest,
    settings: &PackSettings,
    read: &mut ReadShader<'_>,
) -> (ShaderPack, Vec<SkippedEffect>) {
    let mut effects = Vec::new();
    let mut skipped = Vec::new();
    for effect in manifest.effects.iter().filter(|e| settings.is_on(e)) {
        match load_stages(effect, read) {
            Ok(stages) => effects.push(Effect {
                id: effect.id.clone(),
                needs: effect.needs.clone(),
                stages,
            }),
            Err(reason) => skipped.push(SkippedEffect {
                effect: effect.id.clone(),
                reason,
            }),
        }
    }
    let chosen = |name: &str| {
        manifest
            .options
            .iter()
            .find(|option| option.name == name)
            .map(|option| option.values[option.chosen(settings)].clone())
    };
    let shadow_resolution = chosen(SHADOW_RESOLUTION_OPTION)
        .and_then(|text| text.parse().ok())
        .unwrap_or(DEFAULT_SHADOW_RESOLUTION);
    let shadow_distance = chosen(SHADOW_DISTANCE_OPTION)
        .and_then(|text| text.parse().ok())
        .unwrap_or(DEFAULT_SHADOW_DISTANCE as f32);
    let defines = manifest
        .options
        .iter()
        .map(|option| {
            let value = option.values[option.chosen(settings)].clone();
            (option.define_name(), value)
        })
        .collect();
    let pack = ShaderPack {
        id: manifest.id.clone(),
        effects,
        defines,
        shadow_resolution,
        shadow_distance,
    };
    (pack, skipped)
}

/// The stages of `effect` with their text, or why one cannot be read.
fn load_stages(effect: &PackEffect, read: &mut ReadShader<'_>) -> Result<EffectStages, String> {
    let mut stages = EffectStages {
        additive_instances: effect.additive_instances,
        ..EffectStages::default()
    };
    for (stage, id) in &effect.stages {
        let text = read(id).map_err(|why| format!("cannot read {id}: {why}"))?;
        stage.fill(
            &mut stages,
            ShaderSource {
                name: id.to_string(),
                text,
            },
        );
    }
    Ok(stages)
}

/// A row of the shader pack page, top to bottom.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PackRow {
    /// Which pack runs: none or an installed one.
    Choice,
    /// The switch of the effect at this index of the active manifest.
    Effect(usize),
    /// The value of the option at this index of the active manifest.
    Option(usize),
    /// Goes back to the settings page; always the last row.
    Back,
}

/// The rows of the page for the active pack (`None`: only the choice and back).
pub fn rows(manifest: Option<&PackManifest>) -> Vec<PackRow> {
    let mut rows = vec![PackRow::Choice];
    if let Some(manifest) = manifest {
        rows.extend((0..manifest.effects.len()).map(PackRow::Effect));
        rows.extend((0..manifest.options.len()).map(PackRow::Option));
    }
    rows.push(PackRow::Back);
    rows
}

/// The text of `row`. A switched-on effect the renderer skipped says so.
pub fn row_label(
    row: PackRow,
    manifest: Option<&PackManifest>,
    settings: &PackSettings,
    skipped: &[SkippedEffect],
) -> String {
    match (row, manifest) {
        (PackRow::Choice, _) => format!(
            "Shader pack: {}",
            manifest.map_or(NO_PACK, |manifest| manifest.id.as_str())
        ),
        (PackRow::Effect(index), Some(manifest)) => {
            let effect = &manifest.effects[index];
            let on = settings.is_on(effect);
            let state = if on { ON } else { OFF };
            let note = if on && skipped.iter().any(|s| s.effect == effect.id) {
                " (skipped)"
            } else {
                ""
            };
            format!("Effect {}: {state}{note}", effect.id)
        }
        (PackRow::Option(index), Some(manifest)) => {
            let option = &manifest.options[index];
            format!(
                "{}: {}",
                option.name,
                option.values[option.chosen(settings)]
            )
        }
        (PackRow::Back, _) | (_, None) => "Back".to_owned(),
    }
}

/// Moves `row` by `steps` values (negative goes back; values wrap around): the next pack of
/// `none` followed by `pack_ids`, the effect switched, the next option value. Returns whether
/// `settings` changed.
pub fn step(
    row: PackRow,
    steps: i32,
    pack_ids: &[&str],
    manifest: Option<&PackManifest>,
    settings: &mut PackSettings,
) -> bool {
    let wrap = |index: usize, len: usize| {
        (index as i64 + i64::from(steps)).rem_euclid(len as i64) as usize
    };
    match (row, manifest) {
        (PackRow::Choice, _) => {
            let current = settings
                .shader_pack
                .as_deref()
                .and_then(|id| pack_ids.iter().position(|known| *known == id))
                .map_or(0, |index| index + 1);
            let next = wrap(current, pack_ids.len() + 1);
            let chosen = next.checked_sub(1).map(|index| pack_ids[index].to_owned());
            let changed = chosen != settings.shader_pack;
            settings.shader_pack = chosen;
            changed
        }
        (PackRow::Effect(index), Some(manifest)) => {
            if steps == 0 {
                return false;
            }
            let effect = &manifest.effects[index];
            let on = settings.is_on(effect);
            settings.effects.insert(effect.id.clone(), !on);
            true
        }
        (PackRow::Option(index), Some(manifest)) => {
            let option = &manifest.options[index];
            let current = option.chosen(settings);
            let next = wrap(current, option.values.len());
            settings
                .options
                .insert(option.name.clone(), option.values[next].clone());
            next != current
        }
        (PackRow::Back, _) | (_, None) => false,
    }
}

/// Copies the setting of `row` from `from` to `to`, so the file only gets what the player
/// changed on the page (a pack given with `--pack` is not saved by toggling an effect).
pub fn copy_row(
    row: PackRow,
    manifest: Option<&PackManifest>,
    from: &PackSettings,
    to: &mut PackSettings,
) {
    match (row, manifest) {
        (PackRow::Choice, _) => to.shader_pack.clone_from(&from.shader_pack),
        (PackRow::Effect(index), Some(manifest)) => {
            let id = &manifest.effects[index].id;
            if let Some(on) = from.effects.get(id) {
                to.effects.insert(id.clone(), *on);
            }
        }
        (PackRow::Option(index), Some(manifest)) => {
            let name = &manifest.options[index].name;
            if let Some(value) = from.options.get(name) {
                to.options.insert(name.clone(), value.clone());
            }
        }
        (PackRow::Back, _) | (_, None) => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A manifest with an effect of every kind the tests need.
    const MANIFEST: &str = r#"{ "format": 1, "id": "test", "version": "0.1.0", "api": "1.0",
        "effects": [
            { "id": "sky", "default": true, "stages": { "sky": "test:shaders/sky.frag" } },
            { "id": "shadows", "default": true, "needs": ["scene_depth"],
              "stages": { "shadow": "test:shaders/shadow.vert",
                          "chunk_fragment": "test:shaders/lit.frag" } },
            { "id": "gray", "stages": { "post": "test:shaders/gray.frag" } },
            { "id": "blur",
              "stages": { "post": ["test:shaders/blur_x.frag", "test:shaders/blur_y.frag"] } }
        ],
        "options": { "darkness": { "values": [0.25, 0.45, 0.6], "default": 0.45 },
                     "shadow_resolution": { "values": [1024, 2048], "default": 1024 } } }"#;

    fn manifest() -> PackManifest {
        PackManifest::parse(MANIFEST.as_bytes()).unwrap()
    }

    /// The manifest text with `from` replaced by `to`, parsed.
    fn with(from: &str, to: &str) -> Result<PackManifest, ManifestError> {
        assert!(MANIFEST.contains(from), "{from}");
        PackManifest::parse(MANIFEST.replacen(from, to, 1).as_bytes())
    }

    /// A reader that returns the id as the shader text.
    fn echo(id: &ResourceId) -> Result<String, String> {
        Ok(id.to_string())
    }

    #[test]
    fn a_manifest_parses_with_effects_in_order_and_shadow_options_completed() {
        let manifest = manifest();
        assert_eq!(manifest.id, "test");
        assert_eq!(manifest.version, Version::new(0, 1, 0));
        let ids: Vec<_> = manifest.effects.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, ["sky", "shadows", "gray", "blur"]);
        assert_eq!(manifest.effects[1].needs, vec![Need::SceneDepth]);
        assert!(!manifest.effects[2].default);
        let names: Vec<_> = manifest.options.iter().map(|o| o.name.as_str()).collect();
        // Declared ones in file order; the missing shadow option is added by the game.
        assert_eq!(names, ["darkness", "shadow_resolution", "shadow_distance"]);
        let distance = &manifest.options[2];
        assert_eq!(distance.values, ["32", "64", "128", "256", "512"]);
        assert_eq!(distance.values[distance.default], "128");
    }

    #[test]
    fn a_pack_without_a_shadow_stage_gets_no_shadow_options() {
        let manifest = PackManifest::parse(
            br#"{ "format": 1, "id": "p", "version": "1.0.0", "api": "1.0",
                 "effects": [ { "id": "sky", "stages": { "sky": "p:sky.frag" } } ] }"#,
        )
        .unwrap();
        assert!(manifest.options.is_empty());
    }

    #[test]
    fn a_wrong_api_is_refused_with_both_versions() {
        for api in ["2.0", "1.1", "0.9"] {
            let error = with(r#""api": "1.0""#, &format!(r#""api": "{api}""#)).unwrap_err();
            assert!(matches!(error, ManifestError::UnsupportedApi(_)), "{api}");
            let text = error.to_string();
            assert!(text.contains(api) && text.contains("1.0"), "{text}");
        }
        assert!(matches!(
            with(r#""api": "1.0""#, r#""api": "1""#),
            Err(ManifestError::BadApi(_))
        ));
    }

    #[test]
    fn broken_manifests_are_refused() {
        let cases: [(&str, &str); 15] = [
            (
                r#"["test:shaders/blur_x.frag", "test:shaders/blur_y.frag"]"#,
                "[]",
            ),
            (
                r#""sky": "test:shaders/sky.frag""#,
                r#""sky": ["test:sky.frag"]"#,
            ),
            (r#""test:shaders/blur_y.frag""#, r#""core:blur_y.frag""#),
            (r#""format": 1"#, r#""format": 2"#),
            (r#""id": "test""#, r#""id": "Test""#),
            (r#""id": "test""#, r#""id": "none""#),
            (r#""version": "0.1.0""#, r#""version": "1""#),
            (r#""id": "gray""#, r#""id": "sky""#),
            (r#""sky": "test:shaders/sky.frag""#, r#""clouds": "test:x""#),
            (
                r#""sky": "test:shaders/sky.frag""#,
                r#""sky": "core:shaders/chunk.frag""#,
            ),
            (r#""sky": "test:shaders/sky.frag""#, r#""sky": "test:Bad""#),
            (r#"["scene_depth"]"#, r#"["ray_tracing"]"#),
            (r#""default": 0.45"#, r#""default": 0.5"#),
            (r#""darkness""#, r#""2dark""#),
            (r#"[1024, 2048]"#, r#"[1000, 2048]"#),
        ];
        for (from, to) in cases {
            assert!(with(from, to).is_err(), "{to}");
        }
        assert!(matches!(
            with(r#""format": 1"#, r#""format": 2"#),
            Err(ManifestError::UnsupportedFormat(2))
        ));
        assert!(matches!(
            with(
                r#""default": true, "stages""#,
                r#""default": true, "extra": 1, "stages""#
            ),
            Err(ManifestError::Json(_))
        ));
        assert!(matches!(
            with(
                r#""stages": { "post": "test:shaders/gray.frag" }"#,
                r#""stages": {}"#
            ),
            Err(ManifestError::NoStages(_))
        ));
        for (from, to) in [
            (
                r#""sky": "test:shaders/sky.frag""#,
                r#""sky": ["test:sky.frag"]"#,
            ),
            (
                r#"["test:shaders/blur_x.frag", "test:shaders/blur_y.frag"]"#,
                "[]",
            ),
        ] {
            assert!(
                matches!(with(from, to), Err(ManifestError::BadStage(..))),
                "{to}"
            );
        }
        assert!(matches!(
            with(r#""values": [1024, 2048]"#, r#""values": []"#),
            Err(ManifestError::NoValues(_))
        ));
        let big = vec![b' '; MAX_MANIFEST_BYTES + 1];
        assert_eq!(PackManifest::parse(&big), Err(ManifestError::TooLarge));
    }

    #[test]
    fn a_byte_order_mark_is_skipped() {
        let mut bytes = UTF8_BOM.to_vec();
        bytes.extend_from_slice(MANIFEST.as_bytes());
        assert_eq!(PackManifest::parse(&bytes).unwrap(), manifest());
    }

    #[test]
    fn options_become_capital_defines_with_the_chosen_values() {
        let mut settings = PackSettings::default();
        settings.options.insert("darkness".into(), "0.6".into());
        // A value the pack does not offer counts as unset.
        settings
            .options
            .insert("shadow_resolution".into(), "4096".into());
        let (pack, skipped) = build(&manifest(), &settings, &mut echo);
        assert!(skipped.is_empty());
        assert_eq!(
            pack.defines,
            vec![
                ("DARKNESS".to_owned(), "0.6".to_owned()),
                ("SHADOW_RESOLUTION".to_owned(), "1024".to_owned()),
                ("SHADOW_DISTANCE".to_owned(), "128".to_owned()),
            ]
        );
        assert_eq!(pack.shadow_resolution, 1024);
        assert_eq!(pack.shadow_distance, 128.0);
    }

    #[test]
    fn switched_on_effects_are_built_in_file_order_with_their_files() {
        let mut settings = PackSettings::default();
        settings.effects.insert("sky".into(), false);
        settings.effects.insert("gray".into(), true);
        settings.effects.insert("blur".into(), true);
        let (pack, _) = build(&manifest(), &settings, &mut echo);
        let ids: Vec<_> = pack.effects.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, ["shadows", "gray", "blur"]);
        let shadows = &pack.effects[0].stages;
        assert_eq!(
            shadows.shadow_vertex.as_ref().map(|s| s.text.as_str()),
            Some("test:shaders/shadow.vert")
        );
        assert_eq!(
            shadows.chunk_fragment.as_ref().map(|s| s.name.as_str()),
            Some("test:shaders/lit.frag")
        );
        assert!(shadows.sky.is_none());
        assert_eq!(pack.effects[1].stages.post.len(), 1);
        let blur: Vec<_> = pack.effects[2]
            .stages
            .post
            .iter()
            .map(|s| s.text.as_str())
            .collect();
        assert_eq!(
            blur,
            ["test:shaders/blur_x.frag", "test:shaders/blur_y.frag"]
        );
    }

    #[test]
    fn an_unreadable_file_skips_only_its_effect() {
        let mut read = |id: &ResourceId| {
            if id.path().contains("lit") {
                Err("not found".to_owned())
            } else {
                Ok(String::new())
            }
        };
        let (pack, skipped) = build(&manifest(), &PackSettings::default(), &mut read);
        assert_eq!(pack.effects.len(), 1);
        assert_eq!(skipped.len(), 1);
        assert_eq!(skipped[0].effect, "shadows");
        assert!(
            skipped[0].reason.contains("test:shaders/lit.frag"),
            "{}",
            skipped[0].reason
        );
    }

    #[test]
    fn settings_text_round_trips_and_ignores_other_lines() {
        let mut settings = PackSettings {
            shader_pack: Some("test".into()),
            ..PackSettings::default()
        };
        settings.effects.insert("gray".into(), true);
        settings.effects.insert("sky".into(), false);
        settings.options.insert("darkness".into(), "0.6".into());
        let text = format!(
            "view_radius=8\n{}junk\npack.bad=maybe\n",
            settings.to_text()
        );
        assert_eq!(PackSettings::parse(&text), settings);
        assert_eq!(
            PackSettings::parse("shader_pack=none\n"),
            PackSettings::default()
        );
        assert_eq!(PackSettings::parse(""), PackSettings::default());
        assert!(
            PackSettings::default()
                .to_text()
                .contains("shader_pack=none")
        );
    }

    #[test]
    fn the_page_rows_follow_the_active_pack() {
        assert_eq!(rows(None), vec![PackRow::Choice, PackRow::Back]);
        let manifest = manifest();
        let rows = rows(Some(&manifest));
        assert_eq!(rows.len(), 1 + 4 + 3 + 1);
        assert_eq!(rows[1], PackRow::Effect(0));
        assert_eq!(rows[5], PackRow::Option(0));
        assert_eq!(rows.last(), Some(&PackRow::Back));
    }

    #[test]
    fn stepping_the_choice_cycles_none_and_the_packs() {
        let mut settings = PackSettings::default();
        let ids = ["a", "b"];
        assert!(step(PackRow::Choice, 1, &ids, None, &mut settings));
        assert_eq!(settings.shader_pack.as_deref(), Some("a"));
        assert!(step(PackRow::Choice, 2, &ids, None, &mut settings));
        assert_eq!(settings.shader_pack, None);
        assert!(step(PackRow::Choice, -1, &ids, None, &mut settings));
        assert_eq!(settings.shader_pack.as_deref(), Some("b"));
        // Without packs there is nothing to choose.
        assert!(!step(
            PackRow::Choice,
            1,
            &[],
            None,
            &mut PackSettings::default()
        ));
    }

    #[test]
    fn stepping_switches_effects_and_cycles_option_values() {
        let manifest = manifest();
        let mut settings = PackSettings::default();
        assert!(step(
            PackRow::Effect(0),
            1,
            &[],
            Some(&manifest),
            &mut settings
        ));
        assert_eq!(settings.effects.get("sky"), Some(&false));
        let label = row_label(PackRow::Effect(0), Some(&manifest), &settings, &[]);
        assert_eq!(label, "Effect sky: off");
        assert!(step(
            PackRow::Option(0),
            1,
            &[],
            Some(&manifest),
            &mut settings
        ));
        assert_eq!(
            settings.options.get("darkness").map(String::as_str),
            Some("0.6")
        );
        assert!(step(
            PackRow::Option(0),
            1,
            &[],
            Some(&manifest),
            &mut settings
        ));
        assert_eq!(
            settings.options.get("darkness").map(String::as_str),
            Some("0.25")
        );
        let label = row_label(PackRow::Option(0), Some(&manifest), &settings, &[]);
        assert_eq!(label, "darkness: 0.25");
        assert!(!step(PackRow::Back, 1, &[], Some(&manifest), &mut settings));
    }

    #[test]
    fn a_skipped_effect_is_marked_on_its_row() {
        let manifest = manifest();
        let skipped = [SkippedEffect {
            effect: "shadows".into(),
            reason: "needs scene_depth".into(),
        }];
        let label = row_label(
            PackRow::Effect(1),
            Some(&manifest),
            &PackSettings::default(),
            &skipped,
        );
        assert_eq!(label, "Effect shadows: on (skipped)");
        let choice = row_label(
            PackRow::Choice,
            Some(&manifest),
            &PackSettings::default(),
            &[],
        );
        assert_eq!(choice, "Shader pack: test");
    }

    #[test]
    fn copy_row_takes_only_that_rows_setting() {
        let manifest = manifest();
        let mut session = PackSettings {
            shader_pack: Some("from_cli".into()),
            ..PackSettings::default()
        };
        step(PackRow::Effect(2), 1, &[], Some(&manifest), &mut session);
        let mut stored = PackSettings::default();
        copy_row(PackRow::Effect(2), Some(&manifest), &session, &mut stored);
        assert_eq!(
            stored.shader_pack, None,
            "the --pack choice stays out of the file"
        );
        assert_eq!(stored.effects.get("gray"), Some(&true));
        copy_row(PackRow::Choice, Some(&manifest), &session, &mut stored);
        assert_eq!(stored.shader_pack.as_deref(), Some("from_cli"));
    }
}
