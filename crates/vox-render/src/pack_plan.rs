//! Turns a [`ShaderPack`] into the pipelines the frame runs (decision 0021, points 2 and 5):
//! which effects run, which stage each one fills, and every stage compiled and checked.
//!
//! Effects are taken in order. An effect is skipped as a whole, with a [`SkippedEffect`],
//! when a need is missing, a stage it fills is already filled by an earlier effect, a stage
//! cannot run on the device, or a shader fails to compile, check or link; the stages it
//! would have replaced keep the built-in shader. Pure (naga only, no graphics API), so it is
//! unit tested with a test pack.

use crate::interface::PipelineInterface;
use crate::interface::pack::{
    FULLSCREEN_VERTEX, FULLSCREEN_VERTEX_NAME, MAX_ADDITIVE_INSTANCES, MAX_POST_PASSES, MESH, POST,
    POST_WITH_DEPTH, SCREEN, SHADOW,
};
use crate::shader::{Defines, PipelineShaders, load_shaders};
use crate::shader_pack::{SHADOW_DISTANCE_RANGE, SHADOW_RESOLUTION_RANGE};
use crate::{Effect, Need, ShaderPack, ShaderSource, ShaderSources, SkippedEffect};

/// What the device and window allow, tested once by the backend.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Capabilities {
    /// The depth format can be sampled: the `scene_depth` need.
    pub(crate) scene_depth: bool,
    /// The window's format can be an offscreen target that is sampled: post passes.
    pub(crate) post: bool,
    /// The window's format can be blended: the additive stage.
    pub(crate) blending: bool,
}

/// A post pass: its shaders and whether it reads the depth buffer.
#[derive(Clone, Debug)]
pub(crate) struct PostPass {
    pub(crate) shaders: PipelineShaders,
    /// The effect declared the `scene_depth` need, so the depth buffer must be sampleable.
    pub(crate) reads_depth: bool,
}

/// The pipelines a pack adds or replaces; `None` keeps the built-in path (no pass for shadow,
/// sky and additive).
#[derive(Clone, Debug, Default)]
pub(crate) struct PackPlan {
    pub(crate) shadow: Option<PipelineShaders>,
    pub(crate) chunk: Option<PipelineShaders>,
    pub(crate) water: Option<PipelineShaders>,
    pub(crate) sky: Option<PipelineShaders>,
    /// The additive stage and its instance count.
    pub(crate) additive: Option<(PipelineShaders, u32)>,
    /// In the order they run.
    pub(crate) post: Vec<PostPass>,
    /// The shadow map side in texels, valid when `shadow` is set.
    pub(crate) shadow_resolution: u32,
    /// The shadow map's width in blocks, valid when `shadow` is set.
    pub(crate) shadow_distance: f32,
}

impl PackPlan {
    /// Whether no effect runs: the frame is then the built-in one and nothing is allocated.
    pub(crate) fn is_empty(&self) -> bool {
        self.shadow.is_none()
            && self.chunk.is_none()
            && self.water.is_none()
            && self.sky.is_none()
            && self.additive.is_none()
            && self.post.is_empty()
    }

    /// Whether a post pass samples the depth buffer.
    pub(crate) fn reads_scene_depth(&self) -> bool {
        self.post.iter().any(|pass| pass.reads_depth)
    }
}

/// A stage only one effect may fill.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Slot {
    Shadow,
    ChunkVertex,
    ChunkFragment,
    WaterVertex,
    WaterFragment,
    Sky,
    Additive,
}

impl Slot {
    const ALL: [Self; 7] = [
        Self::Shadow,
        Self::ChunkVertex,
        Self::ChunkFragment,
        Self::WaterVertex,
        Self::WaterFragment,
        Self::Sky,
        Self::Additive,
    ];

    /// The stage's name as the manifest writes it.
    const fn name(self) -> &'static str {
        match self {
            Self::Shadow => "shadow",
            Self::ChunkVertex => "chunk_vertex",
            Self::ChunkFragment => "chunk_fragment",
            Self::WaterVertex => "water_vertex",
            Self::WaterFragment => "water_fragment",
            Self::Sky => "sky",
            Self::Additive => "additive",
        }
    }

    /// Whether `effect` fills this stage.
    fn filled_by(self, effect: &Effect) -> bool {
        let stages = &effect.stages;
        match self {
            Self::Shadow => stages.shadow_vertex.is_some() || stages.shadow_fragment.is_some(),
            Self::ChunkVertex => stages.chunk_vertex.is_some(),
            Self::ChunkFragment => stages.chunk_fragment.is_some(),
            Self::WaterVertex => stages.water_vertex.is_some(),
            Self::WaterFragment => stages.water_fragment.is_some(),
            Self::Sky => stages.sky.is_some(),
            Self::Additive => {
                stages.additive_vertex.is_some() || stages.additive_fragment.is_some()
            }
        }
    }
}

/// The shaders of the replacing stages so far: built-in or an earlier effect's.
struct Current<'a> {
    chunk_vertex: &'a ShaderSource,
    chunk_fragment: &'a ShaderSource,
    water_vertex: &'a ShaderSource,
    water_fragment: &'a ShaderSource,
}

/// Plans `pack` on a device with `capabilities`; `built_in` gives the stages no effect
/// replaces. Returns the plan and every skipped effect in order.
pub(crate) fn plan(
    pack: &ShaderPack,
    built_in: &ShaderSources,
    capabilities: Capabilities,
) -> (PackPlan, Vec<SkippedEffect>) {
    let fullscreen = ShaderSource {
        name: String::from(FULLSCREEN_VERTEX_NAME),
        text: String::from(FULLSCREEN_VERTEX),
    };
    let mut planner = Planner {
        pack,
        capabilities,
        fullscreen: &fullscreen,
        current: Current {
            chunk_vertex: &built_in.chunk_vertex,
            chunk_fragment: &built_in.chunk_fragment,
            water_vertex: &built_in.chunk_vertex,
            water_fragment: &built_in.water_fragment,
        },
        owners: [None; Slot::ALL.len()],
        plan: PackPlan {
            shadow_resolution: pack.shadow_resolution,
            shadow_distance: pack.shadow_distance,
            ..PackPlan::default()
        },
    };
    let mut skipped = Vec::new();
    for effect in &pack.effects {
        if let Err(reason) = planner.add(effect) {
            skipped.push(SkippedEffect {
                effect: effect.id.clone(),
                reason,
            });
        }
    }
    (planner.plan, skipped)
}

/// The state of [`plan`] between effects.
struct Planner<'a> {
    pack: &'a ShaderPack,
    capabilities: Capabilities,
    fullscreen: &'a ShaderSource,
    current: Current<'a>,
    /// Per [`Slot::ALL`] entry: the id of the effect that fills it.
    owners: [Option<&'a str>; Slot::ALL.len()],
    plan: PackPlan,
}

impl<'a> Planner<'a> {
    /// Adds `effect` to the plan, or leaves the plan as it was and says why not.
    fn add(&mut self, effect: &'a Effect) -> Result<(), String> {
        self.check_needs(effect)?;
        self.check_slots(effect)?;
        let stages = &effect.stages;
        let defines: &Defines = &self.pack.defines;
        // Compile everything first, so a failure leaves the plan untouched.
        let chunk_vertex = stages
            .chunk_vertex
            .as_ref()
            .unwrap_or(self.current.chunk_vertex);
        let chunk_fragment = stages
            .chunk_fragment
            .as_ref()
            .unwrap_or(self.current.chunk_fragment);
        let water_vertex = stages
            .water_vertex
            .as_ref()
            .unwrap_or(self.current.water_vertex);
        let water_fragment = stages
            .water_fragment
            .as_ref()
            .unwrap_or(self.current.water_fragment);
        let chunk = (stages.chunk_vertex.is_some() || stages.chunk_fragment.is_some())
            .then(|| compile(chunk_vertex, Some(chunk_fragment), &MESH, defines))
            .transpose()?;
        let water = (stages.water_vertex.is_some() || stages.water_fragment.is_some())
            .then(|| compile(water_vertex, Some(water_fragment), &MESH, defines))
            .transpose()?;
        let shadow = self.shadow(effect)?;
        let sky = stages
            .sky
            .as_ref()
            .map(|sky| compile(self.fullscreen, Some(sky), &SCREEN, defines))
            .transpose()?;
        let additive = self.additive(effect)?;
        let post = self.post(effect)?;

        // Commit.
        for slot in Slot::ALL {
            if slot.filled_by(effect) {
                self.owners[slot as usize] = Some(&effect.id);
            }
        }
        if chunk.is_some() {
            self.plan.chunk = chunk;
            (self.current.chunk_vertex, self.current.chunk_fragment) =
                (chunk_vertex, chunk_fragment);
        }
        if water.is_some() {
            self.plan.water = water;
            (self.current.water_vertex, self.current.water_fragment) =
                (water_vertex, water_fragment);
        }
        self.plan.shadow = shadow.or(self.plan.shadow.take());
        self.plan.sky = sky.or(self.plan.sky.take());
        self.plan.additive = additive.or(self.plan.additive.take());
        self.plan.post.extend(post);
        Ok(())
    }

    /// Fails if the device lacks a need of `effect`.
    fn check_needs(&self, effect: &Effect) -> Result<(), String> {
        for need in &effect.needs {
            match need {
                Need::SceneDepth if !self.capabilities.scene_depth => {
                    return Err(String::from(
                        "needs scene_depth, but this device cannot sample its depth buffer",
                    ));
                }
                Need::SceneDepth => {}
            }
        }
        Ok(())
    }

    /// Fails if an earlier effect fills a stage `effect` fills too.
    fn check_slots(&self, effect: &Effect) -> Result<(), String> {
        for slot in Slot::ALL {
            if let (true, Some(owner)) = (slot.filled_by(effect), self.owners[slot as usize]) {
                return Err(format!(
                    "the {} stage is already filled by effect `{owner}`",
                    slot.name()
                ));
            }
        }
        Ok(())
    }

    /// The effect's shadow stage, compiled, if it has one.
    fn shadow(&self, effect: &Effect) -> Result<Option<PipelineShaders>, String> {
        let stages = &effect.stages;
        let Some(vertex) = &stages.shadow_vertex else {
            return match stages.shadow_fragment {
                Some(_) => Err(String::from(
                    "a shadow fragment shader needs a shadow vertex shader",
                )),
                None => Ok(None),
            };
        };
        let resolution = self.pack.shadow_resolution;
        if !resolution.is_power_of_two() || !SHADOW_RESOLUTION_RANGE.contains(&resolution) {
            return Err(format!(
                "shadow_resolution {resolution} is not a power of two from {} to {}",
                SHADOW_RESOLUTION_RANGE.start(),
                SHADOW_RESOLUTION_RANGE.end()
            ));
        }
        let distance = self.pack.shadow_distance;
        if !SHADOW_DISTANCE_RANGE.contains(&distance) {
            return Err(format!(
                "shadow_distance {distance} is not from {} to {} blocks",
                SHADOW_DISTANCE_RANGE.start(),
                SHADOW_DISTANCE_RANGE.end()
            ));
        }
        let fragment = stages.shadow_fragment.as_ref();
        compile(vertex, fragment, &SHADOW, &self.pack.defines).map(Some)
    }

    /// The effect's additive stage, compiled, with its instance count, if it has one.
    fn additive(&self, effect: &Effect) -> Result<Option<(PipelineShaders, u32)>, String> {
        let stages = &effect.stages;
        let (vertex, fragment) = match (&stages.additive_vertex, &stages.additive_fragment) {
            (None, None) => return Ok(None),
            (Some(vertex), Some(fragment)) => (vertex, fragment),
            _ => {
                return Err(String::from(
                    "the additive stage needs a vertex and a fragment shader",
                ));
            }
        };
        if !self.capabilities.blending {
            return Err(String::from("the window's image format cannot blend"));
        }
        let instances = stages.additive_instances;
        if !(1..=MAX_ADDITIVE_INSTANCES).contains(&instances) {
            return Err(format!(
                "additive_instances {instances} is not from 1 to {MAX_ADDITIVE_INSTANCES}"
            ));
        }
        let shaders = compile(vertex, Some(fragment), &SCREEN, &self.pack.defines)?;
        Ok(Some((shaders, instances)))
    }

    /// The effect's post passes, compiled, in order (none if it has none).
    fn post(&self, effect: &Effect) -> Result<Vec<PostPass>, String> {
        let fragments = &effect.stages.post;
        if fragments.is_empty() {
            return Ok(Vec::new());
        }
        if !self.capabilities.post {
            return Err(String::from("the window's image format cannot be sampled"));
        }
        if self.plan.post.len() + fragments.len() > MAX_POST_PASSES {
            return Err(format!(
                "its {} post passes would make more than {MAX_POST_PASSES} post passes in all",
                fragments.len()
            ));
        }
        // The need is the effect's, so every pass of the effect may read the depth.
        let reads_depth = effect.needs.contains(&Need::SceneDepth);
        let interface = if reads_depth { &POST_WITH_DEPTH } else { &POST };
        fragments
            .iter()
            .map(|fragment| {
                let shaders = compile(
                    self.fullscreen,
                    Some(fragment),
                    interface,
                    &self.pack.defines,
                )?;
                Ok(PostPass {
                    shaders,
                    reads_depth,
                })
            })
            .collect()
    }
}

/// Compiles one pipeline's shaders, the error as its message.
fn compile(
    vertex: &ShaderSource,
    fragment: Option<&ShaderSource>,
    interface: &PipelineInterface,
    defines: &Defines,
) -> Result<PipelineShaders, String> {
    load_shaders(vertex, fragment, interface, defines).map_err(|error| error.to_string())
}

#[cfg(test)]
pub(crate) mod tests {
    use std::fs;
    use std::path::Path;

    use super::*;
    use crate::EffectStages;

    /// Where the test pack's shaders live, next to this crate's sources.
    const TEST_PACK: &str = "test-pack/shaders";

    /// Where the built-in shaders live in the source tree (the `core:shaders/` resources).
    const BUILT_IN_SHADERS: &str = "../../assets/core/shaders";

    fn read(folder: &str, file_name: &str, namespace: &str) -> ShaderSource {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(folder)
            .join(file_name);
        ShaderSource {
            name: format!("{namespace}:shaders/{file_name}"),
            text: fs::read_to_string(path).unwrap(),
        }
    }

    /// A test-pack shader.
    pub(crate) fn test_shader(file_name: &str) -> ShaderSource {
        read(TEST_PACK, file_name, "test")
    }

    /// The built-in shaders, as the game loads them.
    pub(crate) fn built_in() -> ShaderSources {
        let core = |name| read(BUILT_IN_SHADERS, name, "core");
        ShaderSources {
            chunk_vertex: core("chunk.vert"),
            chunk_fragment: core("chunk.frag"),
            water_fragment: core("water.frag"),
            overlay_vertex: core("overlay.vert"),
            overlay_fragment: core("overlay.frag"),
        }
    }

    fn effect(id: &str, stages: EffectStages) -> Effect {
        Effect {
            id: String::from(id),
            needs: Vec::new(),
            stages,
        }
    }

    /// The test pack: one effect per stage kind, every stage filled.
    pub(crate) fn test_pack() -> ShaderPack {
        let depth_tint = Effect {
            needs: vec![Need::SceneDepth],
            ..effect(
                "depth_tint",
                EffectStages {
                    post: vec![test_shader("depth_tint.frag")],
                    ..EffectStages::default()
                },
            )
        };
        ShaderPack {
            id: String::from("test"),
            effects: vec![
                effect(
                    "shadows",
                    EffectStages {
                        shadow_vertex: Some(test_shader("shadow.vert")),
                        chunk_fragment: Some(test_shader("lit.frag")),
                        water_fragment: Some(test_shader("lit_water.frag")),
                        ..EffectStages::default()
                    },
                ),
                effect(
                    "sky",
                    EffectStages {
                        sky: Some(test_shader("sky.frag")),
                        ..EffectStages::default()
                    },
                ),
                effect(
                    "sparks",
                    EffectStages {
                        additive_vertex: Some(test_shader("sparks.vert")),
                        additive_fragment: Some(test_shader("sparks.frag")),
                        additive_instances: 64,
                        ..EffectStages::default()
                    },
                ),
                depth_tint,
                effect(
                    "grayscale",
                    EffectStages {
                        post: vec![test_shader("grayscale.frag")],
                        ..EffectStages::default()
                    },
                ),
            ],
            defines: vec![(String::from("SHADOW_DARKNESS"), String::from("0.45"))],
            shadow_resolution: 2_048,
            shadow_distance: 128.0,
        }
    }

    const EVERYTHING: Capabilities = Capabilities {
        scene_depth: true,
        post: true,
        blending: true,
    };

    #[test]
    fn the_test_pack_fills_every_stage() {
        let (plan, skipped) = plan(&test_pack(), &built_in(), EVERYTHING);
        assert_eq!(skipped, []);
        assert!(
            plan.shadow
                .as_ref()
                .is_some_and(|shadow| shadow.fragment.is_none())
        );
        assert!(plan.chunk.is_some() && plan.water.is_some() && plan.sky.is_some());
        assert_eq!(
            plan.additive.as_ref().map(|(_, instances)| *instances),
            Some(64)
        );
        let reads_depth: Vec<bool> = plan.post.iter().map(|pass| pass.reads_depth).collect();
        assert_eq!(reads_depth, [true, false]);
        assert!(plan.reads_scene_depth());
    }

    #[test]
    fn a_missing_need_skips_only_that_effect_with_a_warning() {
        let capabilities = Capabilities {
            scene_depth: false,
            ..EVERYTHING
        };
        let (plan, skipped) = plan(&test_pack(), &built_in(), capabilities);
        assert_eq!(skipped.len(), 1);
        assert_eq!(skipped[0].effect, "depth_tint");
        assert!(skipped[0].reason.contains("scene_depth"), "{}", skipped[0]);
        assert_eq!(plan.post.len(), 1);
        assert!(!plan.reads_scene_depth());
        assert!(plan.shadow.is_some());
    }

    #[test]
    fn a_stage_filled_twice_skips_the_later_effect() {
        let mut pack = test_pack();
        pack.effects.push(effect(
            "second_sky",
            EffectStages {
                sky: Some(test_shader("sky.frag")),
                ..EffectStages::default()
            },
        ));
        let (_, skipped) = plan(&pack, &built_in(), EVERYTHING);
        assert_eq!(skipped.len(), 1);
        assert_eq!(skipped[0].effect, "second_sky");
        assert!(skipped[0].reason.contains("effect `sky`"), "{}", skipped[0]);
    }

    #[test]
    fn a_failing_shader_skips_its_effect_and_keeps_the_built_in_stage() {
        let mut pack = test_pack();
        let shadows = &mut pack.effects[0].stages;
        shadows.chunk_fragment.as_mut().unwrap().text = String::from("#version 450\nbroken");
        let (plan, skipped) = plan(&pack, &built_in(), EVERYTHING);
        assert_eq!(skipped[0].effect, "shadows");
        assert!(
            skipped[0].reason.contains("test:shaders/lit.frag"),
            "{}",
            skipped[0]
        );
        assert!(plan.chunk.is_none() && plan.shadow.is_none() && plan.water.is_none());
        assert!(plan.sky.is_some());
    }

    #[test]
    fn a_device_without_post_targets_or_blending_skips_those_effects() {
        let capabilities = Capabilities {
            post: false,
            blending: false,
            ..EVERYTHING
        };
        let (plan, skipped) = plan(&test_pack(), &built_in(), capabilities);
        let ids: Vec<&str> = skipped.iter().map(|s| s.effect.as_str()).collect();
        assert_eq!(ids, ["sparks", "depth_tint", "grayscale"]);
        assert!(plan.post.is_empty() && plan.additive.is_none());
    }

    #[test]
    fn at_most_eight_post_passes() {
        let mut pack = test_pack();
        let grayscale = pack.effects.last().unwrap().clone();
        pack.effects
            .extend(std::iter::repeat_n(grayscale, MAX_POST_PASSES));
        let (plan, skipped) = plan(&pack, &built_in(), EVERYTHING);
        assert_eq!(plan.post.len(), MAX_POST_PASSES);
        // Two in the pack already, so two of the eight copies are refused.
        assert_eq!(skipped.len(), 2);
        assert!(
            skipped[0].reason.contains("8 post passes"),
            "{}",
            skipped[0]
        );
    }

    #[test]
    fn an_effect_runs_all_its_post_passes_in_order_or_none() {
        let mut pack = test_pack();
        let grayscale = test_shader("grayscale.frag");
        pack.effects[3].stages.post.push(grayscale.clone());
        let (two_passes, skipped) = plan(&pack, &built_in(), EVERYTHING);
        assert_eq!(skipped, []);
        // Both passes of `depth_tint` may read the depth, then `grayscale`.
        let reads_depth: Vec<bool> = two_passes
            .post
            .iter()
            .map(|pass| pass.reads_depth)
            .collect();
        assert_eq!(reads_depth, [true, true, false]);

        // Seven more on the last effect: ten in all, so that whole effect is refused.
        let last = pack.effects.last_mut().unwrap();
        last.stages.post.extend(std::iter::repeat_n(grayscale, 7));
        let (plan, skipped) = plan(&pack, &built_in(), EVERYTHING);
        assert_eq!(plan.post.len(), 2);
        assert_eq!(skipped[0].effect, "grayscale");
        assert!(
            skipped[0].reason.contains("8 post passes"),
            "{}",
            skipped[0]
        );
    }

    #[test]
    fn shadow_settings_out_of_range_skip_the_shadow_effect() {
        for (resolution, distance) in [
            (1_000, 128.0),
            (8_192, 128.0),
            (2_048, 16.0),
            (2_048, f32::NAN),
        ] {
            let pack = ShaderPack {
                shadow_resolution: resolution,
                shadow_distance: distance,
                ..test_pack()
            };
            let (plan, skipped) = plan(&pack, &built_in(), EVERYTHING);
            assert_eq!(skipped[0].effect, "shadows", "{resolution} {distance}");
            assert!(plan.shadow.is_none());
        }
    }

    #[test]
    fn a_post_pass_reading_the_depth_without_the_need_fails_the_check() {
        let mut pack = test_pack();
        pack.effects[3].needs.clear();
        let (_, skipped) = plan(&pack, &built_in(), EVERYTHING);
        assert_eq!(skipped[0].effect, "depth_tint");
        assert!(skipped[0].reason.contains("binding 3"), "{}", skipped[0]);
    }

    /// Where the reference pack's shaders live (`packs/reference/`, decision 0021 point 8).
    const REFERENCE_PACK: &str = "../../packs/reference/reference/shaders";

    /// A reference-pack shader.
    fn reference_shader(file_name: &str) -> ShaderSource {
        read(REFERENCE_PACK, file_name, "reference")
    }

    /// The reference pack with every effect on and the default options, as its `pack.json`
    /// lists them (vox-game's `packs` tests read the manifest itself).
    fn reference_pack() -> ShaderPack {
        ShaderPack {
            id: String::from("reference"),
            effects: vec![
                effect(
                    "sky",
                    EffectStages {
                        sky: Some(reference_shader("sky.frag")),
                        chunk_fragment: Some(reference_shader("chunk_lit.frag")),
                        water_fragment: Some(reference_shader("water_lit.frag")),
                        ..EffectStages::default()
                    },
                ),
                effect(
                    "shadows",
                    EffectStages {
                        shadow_vertex: Some(reference_shader("shadow.vert")),
                        ..EffectStages::default()
                    },
                ),
                Effect {
                    needs: vec![Need::SceneDepth],
                    ..effect(
                        "ssao",
                        EffectStages {
                            post: vec![
                                reference_shader("ssao.frag"),
                                reference_shader("ssao_blur.frag"),
                            ],
                            ..EffectStages::default()
                        },
                    )
                },
                effect(
                    "beams",
                    EffectStages {
                        additive_vertex: Some(reference_shader("beams.vert")),
                        additive_fragment: Some(reference_shader("beams.frag")),
                        additive_instances: 3_200,
                        ..EffectStages::default()
                    },
                ),
            ],
            defines: [
                ("SHADOW_RESOLUTION", "2048"),
                ("SHADOW_DISTANCE", "128"),
                ("SSAO_SAMPLES", "8"),
            ]
            .map(|(name, value)| (String::from(name), String::from(value)))
            .to_vec(),
            shadow_resolution: 2_048,
            shadow_distance: 128.0,
        }
    }

    #[test]
    fn the_reference_pack_passes_the_check() {
        let (plan, skipped) = plan(&reference_pack(), &built_in(), EVERYTHING);
        assert_eq!(skipped, []);
        assert!(plan.chunk.is_some() && plan.water.is_some() && plan.sky.is_some());
        assert!(plan.shadow.is_some());
        let reads_depth: Vec<bool> = plan.post.iter().map(|pass| pass.reads_depth).collect();
        assert_eq!(reads_depth, [true, true]);
        assert_eq!(
            plan.additive.as_ref().map(|(_, instances)| *instances),
            Some(3_200)
        );
    }

    /// The text between the `BEGIN <block>` and `END <block>` lines of a reference shader.
    fn shared_block(file_name: &str, block: &str) -> String {
        let text = reference_shader(file_name).text;
        let start = text.find(&format!("// BEGIN {block}")).unwrap();
        let end = text.find(&format!("// END {block}")).unwrap();
        text[start..end].to_owned()
    }

    #[test]
    fn the_reference_shaders_share_one_sky_and_one_shadow_lookup() {
        let shared: [(&str, &[&str]); 2] = [
            (
                "SKY COMMON",
                &["sky.frag", "chunk_lit.frag", "water_lit.frag"],
            ),
            ("SHADOW COMMON", &["chunk_lit.frag", "water_lit.frag"]),
        ];
        for (block, files) in shared {
            let first = shared_block(files[0], block);
            for file_name in &files[1..] {
                let copy = shared_block(file_name, block);
                assert!(
                    copy == first,
                    "{block} of {file_name} differs from {}",
                    files[0]
                );
            }
        }
    }

    #[test]
    fn additive_instances_must_be_in_range() {
        let mut pack = test_pack();
        pack.effects[2].stages.additive_instances = MAX_ADDITIVE_INSTANCES + 1;
        let (plan, skipped) = plan(&pack, &built_in(), EVERYTHING);
        assert_eq!(skipped[0].effect, "sparks");
        assert!(plan.additive.is_none());
    }
}
