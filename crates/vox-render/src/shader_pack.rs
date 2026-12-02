//! A shader pack as the renderer takes it (decision 0021): plain data the game builds from a
//! pack's `pack.json`, and the sun the shaders light the world with.
//!
//! The renderer knows passes and stages, not what an effect does. The game reads the manifest,
//! the settings and the shader files and hands over the enabled effects in file order; the
//! renderer compiles and checks every stage, skips an effect that cannot run (a missing need,
//! a stage that fails to compile or check, a stage another effect already fills) and reports
//! each skip as a [`SkippedEffect`].

use std::fmt;
use std::ops::RangeInclusive;

use crate::ShaderSource;

/// The shader API version (major, minor) this renderer implements: the set-1 inputs, the
/// `Frame` block and the stages of decision 0021. A new input or stage raises the minor
/// version, any removal or layout change the major one; the game refuses a pack asking for a
/// higher minor or another major.
pub const SHADER_API_VERSION: (u32, u32) = (1, 0);

/// Shadow map sides a pack may ask for, in texels; the side must also be a power of two.
pub const SHADOW_RESOLUTION_RANGE: RangeInclusive<u32> = 512..=4_096;

/// Widths of the area the shadow map covers that a pack may ask for, in blocks.
pub const SHADOW_DISTANCE_RANGE: RangeInclusive<f32> = 32.0..=512.0;

/// The active shader pack: its enabled effects in file order, its options as `#define`s and
/// the two options the renderer reads itself.
#[derive(Clone, Debug, PartialEq)]
pub struct ShaderPack {
    /// The pack's id, for messages.
    pub id: String,
    /// The enabled effects, in the order of the manifest; post passes run in this order.
    pub effects: Vec<Effect>,
    /// The pack's options as `#define`s (name, value), handed to every stage of the pack.
    pub defines: Vec<(String, String)>,
    /// The shadow map side in texels: a power of two in [`SHADOW_RESOLUTION_RANGE`]. Read only
    /// when an effect has a shadow stage.
    pub shadow_resolution: u32,
    /// The width of the area the shadow map covers, in blocks, centred on the camera; within
    /// [`SHADOW_DISTANCE_RANGE`]. Read only when an effect has a shadow stage.
    pub shadow_distance: f32,
}

/// One effect: the unit that is switched on and off, and skipped as a whole.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Effect {
    /// The effect's id, for messages.
    pub id: String,
    /// Device facts the effect requires; without one the effect is skipped.
    pub needs: Vec<Need>,
    /// The stages the effect fills.
    pub stages: EffectStages,
}

/// The stages one effect fills; `None` leaves a stage to the built-in shader or to another
/// effect. Two effects may not fill the same replacing stage: the later one is skipped.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EffectStages {
    /// The shadow pass's vertex shader: chunk meshes seen from the sun, depth only.
    pub shadow_vertex: Option<ShaderSource>,
    /// The shadow pass's optional fragment shader (only with `shadow_vertex`).
    pub shadow_fragment: Option<ShaderSource>,
    /// Replaces the opaque terrain's vertex shader.
    pub chunk_vertex: Option<ShaderSource>,
    /// Replaces the opaque terrain's fragment shader.
    pub chunk_fragment: Option<ShaderSource>,
    /// Replaces the water's vertex shader (built in: the chunk vertex shader).
    pub water_vertex: Option<ShaderSource>,
    /// Replaces the water's fragment shader.
    pub water_fragment: Option<ShaderSource>,
    /// The sky: a fragment shader drawn where nothing else is, after the water.
    pub sky: Option<ShaderSource>,
    /// The additive quads' vertex shader (needs `additive_fragment` too).
    pub additive_vertex: Option<ShaderSource>,
    /// The additive quads' fragment shader (needs `additive_vertex` too).
    pub additive_fragment: Option<ShaderSource>,
    /// How many quads the additive stage draws, 6 vertices each: 1 to 4,096.
    pub additive_instances: u32,
    /// The effect's post passes in the order they run: each a fragment shader over the whole
    /// screen reading the previous result. All effects together have at most eight.
    pub post: Vec<ShaderSource>,
}

/// A device fact an effect may require.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Need {
    /// The depth buffer can be sampled in post passes (its format has `SAMPLED_IMAGE`).
    SceneDepth,
}

/// An effect the renderer did not run, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkippedEffect {
    /// The effect's id.
    pub effect: String,
    /// What was missing or failed, with the compiler's or the check's message.
    pub reason: String,
}

impl fmt::Display for SkippedEffect {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "effect `{}` skipped: {}", self.effect, self.reason)
    }
}

/// The sun, as [`crate::Renderer::set_sun`] takes it; shaders read it from `Frame::sun`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sun {
    /// Unit direction from the ground towards the sun (world axes, +Y up). The renderer
    /// normalizes it; a zero or non-finite direction counts as straight up.
    pub direction: [f32; 3],
    /// Time of day from 0 to 1, 0 midnight, 0.5 noon.
    pub time_of_day: f32,
}

impl Sun {
    /// The sun straight overhead at noon: the state until the first `set_sun`.
    pub const NOON: Self = Self {
        direction: [0.0, 1.0, 0.0],
        time_of_day: 0.5,
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_skipped_effect_names_itself_and_the_reason() {
        let skipped = SkippedEffect {
            effect: String::from("ssao"),
            reason: String::from("needs scene_depth"),
        };
        assert_eq!(
            skipped.to_string(),
            "effect `ssao` skipped: needs scene_depth"
        );
    }
}
