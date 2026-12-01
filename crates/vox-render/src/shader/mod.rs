//! Compiling GLSL shaders to SPIR-V at runtime.
//!
//! The GLSL text comes from the caller ([`ShaderSources`]), which reads it from resource
//! packs instead of the binary, because shader packs replace the built-in shaders.
//! Compilation uses `naga`, which is pure Rust, so neither players nor pack authors need a
//! C++ toolchain or the Vulkan SDK. See `docs/decisions/0003-runtime-shader-compilation.md`
//! and `0013-resources-and-textures.md`.
//!
//! Every shader is validated by naga and then checked against what the pipeline
//! provides (`check`), so a pack shader that asks for more fails with a readable
//! error instead of producing an invalid pipeline. A line starting with `#extension` is
//! refused before parsing: shaders use core GLSL 450 only (decision 0021, point 4).

mod check;
mod sources;

use naga::back::spv;
use naga::front::glsl;
use naga::proc::{BoundsCheckPolicies, BoundsCheckPolicy};
use naga::valid::{Capabilities, ModuleInfo, ValidationFlags, Validator};
use naga::{Module, ShaderStage};

use crate::RenderError;
use crate::interface::PipelineInterface;

pub use sources::{ShaderSource, ShaderSources};

/// SPIR-V words of the vertex and fragment stage of one pipeline.
#[derive(Clone, Debug)]
pub(crate) struct PipelineShaders {
    /// The vertex stage.
    pub(crate) vertex: Vec<u32>,
    /// The fragment stage; `None` only for a depth-only pipeline (a shadow stage without one).
    pub(crate) fragment: Option<Vec<u32>>,
}

/// `#define`s handed to every stage of a shader pack (its options, decision 0021): name and
/// value, as naga's GLSL front end takes them.
pub(crate) type Defines = [(String, String)];

/// Compiles the vertex and fragment shaders of one built-in pipeline, without defines.
///
/// Both are validated, checked against `interface`, the description of what that
/// pipeline provides (see `crate::interface`), and checked against each other: every
/// fragment input must be a vertex output.
pub(crate) fn load_pipeline_shaders(
    vertex: &ShaderSource,
    fragment: &ShaderSource,
    interface: &PipelineInterface,
) -> Result<PipelineShaders, RenderError> {
    load_shaders(vertex, Some(fragment), interface, &[])
}

/// Compiles the vertex shader and, if there is one, the fragment shader of one pipeline with
/// `defines`, checked as [`load_pipeline_shaders`] does.
pub(crate) fn load_shaders(
    vertex: &ShaderSource,
    fragment: Option<&ShaderSource>,
    interface: &PipelineInterface,
    defines: &Defines,
) -> Result<PipelineShaders, RenderError> {
    let vertex = compile(vertex, ShaderStage::Vertex, interface, defines)?;
    let Some(fragment) = fragment else {
        return Ok(PipelineShaders {
            vertex: vertex.to_spirv()?,
            fragment: None,
        });
    };
    let fragment = compile(fragment, ShaderStage::Fragment, interface, defines)?;
    link(&vertex, &fragment)?;
    Ok(PipelineShaders {
        vertex: vertex.to_spirv()?,
        fragment: Some(fragment.to_spirv()?),
    })
}

/// Compiles one stage of `source` with `defines`.
fn compile(
    source: &ShaderSource,
    stage: ShaderStage,
    interface: &PipelineInterface,
    defines: &Defines,
) -> Result<Compiled, RenderError> {
    compile_with_defines(&source.text, stage, interface, &source.name, defines)
}

/// A validated shader module that passed the interface check of its stage.
struct Compiled {
    module: Module,
    info: ModuleInfo,
    /// Labels the shader in error messages, normally its resource id.
    name: String,
}

impl Compiled {
    /// Writes the module as SPIR-V 1.0 words.
    fn to_spirv(&self) -> Result<Vec<u32>, RenderError> {
        spv::write_vec(&self.module, &self.info, &spirv_options(), None)
            .map_err(|error| shader_error(&self.name, &error.to_string()))
    }
}

/// Parses and validates GLSL 450 (Vulkan style), then checks it against `interface`.
///
/// `name` labels the shader in error messages, normally its resource id.
#[cfg(test)]
fn compile_glsl(
    source: &str,
    stage: ShaderStage,
    interface: &PipelineInterface,
    name: &str,
) -> Result<Compiled, RenderError> {
    compile_with_defines(source, stage, interface, name, &[])
}

/// [`compile_glsl`] with `#define`s.
fn compile_with_defines(
    source: &str,
    stage: ShaderStage,
    interface: &PipelineInterface,
    name: &str,
    defines: &Defines,
) -> Result<Compiled, RenderError> {
    refuse_extensions(source).map_err(|message| shader_error(name, &message))?;
    let mut options = glsl::Options::from(stage);
    options.defines.extend(defines.iter().cloned());
    let module = glsl::Frontend::default()
        .parse(&options, source)
        .map_err(|errors| shader_error(name, &errors.emit_to_string(source)))?;
    // Validation catches mistakes the parser lets through, so a broken shader pack
    // fails here with a readable message instead of crashing the driver.
    let info = Validator::new(ValidationFlags::all(), allowed_capabilities())
        .validate(&module)
        .map_err(|error| shader_error(name, &error.emit_to_string_with_path(source, name)))?;
    check::check_stage(&module, stage, interface)
        .map_err(|message| shader_error(name, &message))?;
    Ok(Compiled {
        module,
        info,
        name: name.to_owned(),
    })
}

/// Refuses a line starting with `#extension` (spaces after the `#` allowed), naming its line
/// number: extensions would need device features the renderer does not enable, and naga's own
/// errors about them are hard to read.
///
/// Comments are blanked first (`without_comments`), so `/* x */ #extension` is caught and a
/// commented-out directive is not. Best effort: backslash line continuations are not joined.
fn refuse_extensions(source: &str) -> Result<(), String> {
    for (index, line) in without_comments(source).lines().enumerate() {
        let directive = line.trim_start().strip_prefix('#').map(str::trim_start);
        if directive.is_some_and(|directive| directive.starts_with("extension")) {
            return Err(format!(
                "line {}: `#extension` is not allowed, shaders use core GLSL 450 only",
                index + 1
            ));
        }
    }
    Ok(())
}

/// `source` with every `//` and `/* */` comment replaced by spaces, newlines kept, so line
/// numbers stay the same.
fn without_comments(source: &str) -> String {
    let mut out = String::with_capacity(source.len());
    let mut chars = source.chars().peekable();
    while let Some(c) = chars.next() {
        match (c, chars.peek()) {
            ('/', Some('/')) => {
                while chars.peek().is_some_and(|&next| next != '\n') {
                    chars.next();
                }
                out.push(' ');
            }
            ('/', Some('*')) => {
                chars.next();
                let mut previous = ' ';
                for inner in chars.by_ref() {
                    if inner == '\n' {
                        out.push('\n');
                    }
                    if previous == '*' && inner == '/' {
                        break;
                    }
                    previous = inner;
                }
                out.push(' ');
            }
            _ => out.push(c),
        }
    }
    out
}

/// Checks that the fragment stage only reads what the vertex stage writes.
fn link(vertex: &Compiled, fragment: &Compiled) -> Result<(), RenderError> {
    check::check_link(&vertex.module, &fragment.module).map_err(|message| {
        let message = format!("{message} (vertex shader: {})", vertex.name);
        shader_error(&fragment.name, &message)
    })
}

/// The optional features a shader may use: only those core Vulkan 1.0 always has.
///
/// Push constants (naga calls them "immediates") are core Vulkan 1.0 and need no
/// device feature. Anything added here must be enabled on the device first.
fn allowed_capabilities() -> Capabilities {
    Capabilities::IMMEDIATES
}

/// SPIR-V writer settings for Vulkan 1.0.
fn spirv_options() -> spv::Options<'static> {
    let mut options = spv::Options::default();
    // The default flips Y, because naga's own clip space points Y up. Our GLSL is
    // written for Vulkan clip space already, so it must reach the GPU unchanged.
    options
        .flags
        .remove(spv::WriterFlags::ADJUST_COORDINATE_SPACE);
    // The default does no bounds checking, and the device has no `robustBufferAccess`.
    // A shader from a pack that indexes past the end of an array, or loads a texel
    // (`texelFetch`) outside an image such as the block textures, would then read or
    // write outside its data on the GPU. `Restrict` clamps every index and coordinate
    // into range.
    options.bounds_check_policies = BoundsCheckPolicies {
        index: BoundsCheckPolicy::Restrict,
        buffer: BoundsCheckPolicy::Restrict,
        image_load: BoundsCheckPolicy::Restrict,
        binding_array: BoundsCheckPolicy::Restrict,
    };
    options
}

fn shader_error(name: &str, message: &str) -> RenderError {
    RenderError::Shader(format!("{name}: {}", message.trim_end()))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use super::*;
    use crate::interface::chunk::INTERFACE as CHUNK;
    use crate::interface::overlay::INTERFACE as OVERLAY;
    use crate::interface::pack;

    /// First word of every SPIR-V module.
    const SPIRV_MAGIC: u32 = 0x0723_0203;

    /// Where the built-in shaders live in the source tree (the `core:shaders/` resources).
    const BUILT_IN_SHADERS: &str = "../../assets/core/shaders";

    /// The built-in shader file `file_name`, named the way the game names it.
    fn built_in(file_name: &str) -> ShaderSource {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(BUILT_IN_SHADERS)
            .join(file_name);
        ShaderSource {
            name: format!("core:shaders/{file_name}"),
            text: fs::read_to_string(path).unwrap(),
        }
    }

    fn assert_is_spirv(words: &[u32]) {
        assert!(words.len() > 5, "too short for a SPIR-V module");
        assert_eq!(words[0], SPIRV_MAGIC);
    }

    /// The error text of compiling `source` for the chunk pipeline, which must fail.
    fn compile_error(source: &str, stage: ShaderStage) -> String {
        compile_error_for(source, stage, &CHUNK)
    }

    /// The error text of compiling `source` for the pipeline `interface` describes,
    /// which must fail.
    fn compile_error_for(
        source: &str,
        stage: ShaderStage,
        interface: &PipelineInterface,
    ) -> String {
        match compile_glsl(source, stage, interface, "pack.glsl") {
            Ok(_) => panic!("the shader was accepted"),
            Err(error) => error.to_string(),
        }
    }

    /// Whether `source` compiles for the pipeline `interface` describes.
    fn compiles_for(source: &str, stage: ShaderStage, interface: &PipelineInterface) -> bool {
        compile_glsl(source, stage, interface, "pack.glsl").is_ok()
    }

    /// The error text of linking two chunk shaders that each compile, which must fail.
    fn link_error(vertex: &str, fragment: &str) -> String {
        link_error_for(vertex, fragment, &CHUNK)
    }

    /// The error text of linking two shaders that each compile for `interface`, which must fail.
    fn link_error_for(vertex: &str, fragment: &str, interface: &PipelineInterface) -> String {
        let vertex = compile_glsl(vertex, ShaderStage::Vertex, interface, "pack.vert").unwrap();
        let fragment =
            compile_glsl(fragment, ShaderStage::Fragment, interface, "pack.frag").unwrap();
        link(&vertex, &fragment).unwrap_err().to_string()
    }

    /// Compiles and links the real shader files `name.vert` and `name.frag`.
    fn assert_real_shaders_compile(name: &str, interface: &PipelineInterface) {
        let vertex = built_in(&format!("{name}.vert"));
        let fragment = built_in(&format!("{name}.frag"));
        let shaders = load_pipeline_shaders(&vertex, &fragment, interface).unwrap();
        assert_is_spirv(&shaders.vertex);
        assert_is_spirv(shaders.fragment.as_deref().unwrap());
    }

    #[test]
    fn real_shaders_compile_and_link() {
        assert_real_shaders_compile("chunk", &CHUNK);
        assert_real_shaders_compile("overlay", &OVERLAY);
        // The water pipeline: chunk.vert with water.frag (decision 0020).
        let shaders =
            load_pipeline_shaders(&built_in("chunk.vert"), &built_in("water.frag"), &CHUNK)
                .unwrap();
        assert_is_spirv(shaders.fragment.as_deref().unwrap());
    }

    #[test]
    fn a_pack_vertex_shader_without_the_water_depth_fails_the_water_link() {
        // A pack's chunk.vert from before decision 0020: no location 4.
        let old_vertex = built_in("chunk.vert")
            .text
            .replace("layout(location = 4) flat out float v_water_depth;", "")
            .replace(
                "v_water_depth = float((quad.y >> 16) & 63u) * draw.cell.y;",
                "",
            );
        let water = built_in("water.frag").text;
        let text = link_error(&old_vertex, &water);
        assert!(
            text.contains("pack.frag") && text.contains("location 4"),
            "{text}"
        );
        // The opaque pipeline does not read it, so it still links there.
        let vertex = compile_glsl(&old_vertex, ShaderStage::Vertex, &CHUNK, "pack.vert").unwrap();
        let fragment = compile_glsl(
            &built_in("chunk.frag").text,
            ShaderStage::Fragment,
            &CHUNK,
            "chunk.frag",
        )
        .unwrap();
        assert!(link(&vertex, &fragment).is_ok());
    }

    /// The `const float` named `name` in `source`, written `const float NAME = value;`.
    fn float_constant(source: &str, name: &str) -> f32 {
        let start = source
            .find(&format!("const float {name} = "))
            .unwrap_or_else(|| panic!("{name} is missing"));
        let body = &source[start..];
        body[body.find('=').unwrap() + 1..body.find(';').unwrap()]
            .trim()
            .parse()
            .unwrap()
    }

    /// The Rust copy of the built-in `water.frag`'s alpha (pinned line by line in
    /// `built_in_water_alpha_matches_the_documented_formula`), with its own constants.
    struct WaterAlpha {
        surface: f32,
        half_path: f32,
        min_sine: f32,
        underside: f32,
    }

    impl WaterAlpha {
        fn of_built_in() -> Self {
            let source = built_in("water.frag").text;
            Self {
                surface: float_constant(&source, "SURFACE_ALPHA"),
                half_path: float_constant(&source, "WATER_HALF_PATH"),
                min_sine: float_constant(&source, "MIN_SINE"),
                underside: float_constant(&source, "UNDERSIDE_ALPHA"),
            }
        }

        /// The alpha of a surface over `depth` blocks seen along `offset`, from above
        /// (`front_facing`) or below.
        fn alpha(&self, depth: f32, offset: [f32; 3], front_facing: bool) -> f32 {
            if !front_facing {
                return self.underside;
            }
            let length = offset.iter().map(|v| v * v).sum::<f32>().sqrt();
            let path = depth / (offset[1].abs() / length).max(self.min_sine);
            self.surface.max(1.0 - (-path / self.half_path).exp2())
        }
    }

    #[test]
    fn built_in_water_alpha_matches_the_documented_formula() {
        let source: String = built_in("water.frag")
            .text
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        for expression in [
            "floatpath=depth/max(abs(offset.y)/length(offset),MIN_SINE);",
            "returnmax(SURFACE_ALPHA,1.0-exp2(-path/WATER_HALF_PATH));",
            "floatalpha=gl_FrontFacing?water_alpha(v_water_depth,v_offset):UNDERSIDE_ALPHA;",
            "out_color=vec4(color,alpha);",
            // The same fog as chunk.frag, on the colour only.
            "floatt=clamp((distance-frame.fog.x)*frame.fog.z,0.0,1.0);",
            "floatedge=t*t*(3.0-2.0*t);",
            "floathaze=1.0-exp2(-distance*distance*frame.fog.w);",
            "return1.0-(1.0-haze)*(1.0-edge);",
            "mix(texel*v_shade,frame.fog_color.rgb,fog_amount(length(v_offset)))",
        ] {
            assert!(source.contains(expression), "water.frag lacks {expression}");
        }
        let vertex: String = built_in("chunk.vert")
            .text
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        // Word 1 bits 16..22, in cells, times the cell height: blocks.
        assert!(vertex.contains("v_water_depth=float((quad.y>>16)&63u)*draw.cell.y;"));
    }

    /// Decision 0020, point 7: shallow water shows the bed, deep or grazing water turns
    /// opaque, a "deep" quad is opaque at once, and the underside has a fixed alpha.
    #[test]
    fn water_depth_maps_to_alpha_as_decided() {
        let water = WaterAlpha::of_built_in();
        assert_eq!(
            (
                water.surface,
                water.half_path,
                water.min_sine,
                water.underside
            ),
            (0.45, 4.0, 0.05, 0.5)
        );
        let down = [0.0, -10.0, 0.0];
        // Straight down: the path is the depth; half hidden at the half path.
        assert_eq!(water.alpha(water.half_path, down, true), 0.5);
        // One block of water hides less than the floor, so the floor holds.
        assert_eq!(water.alpha(1.0, down, true), water.surface);
        assert_eq!(water.alpha(0.0, down, true), water.surface);
        // Deeper is more opaque, never less.
        let mut previous = 0.0;
        for depth in 0..=16 {
            let alpha = water.alpha(depth as f32, down, true);
            assert!(alpha >= previous, "depth {depth}");
            previous = alpha;
        }
        // At a shallow angle the same water hides more: sine 0.5 doubles the path.
        let slanted = [3.0_f32.sqrt(), -1.0, 0.0];
        assert!((water.alpha(2.0, slanted, true) - 0.5).abs() < 1e-6);
        // A grazing view is capped by the least sine, not divided by zero.
        let grazing = water.alpha(1.0, [100.0, 0.0, 0.0], true);
        assert!((grazing - (1.0 - (-20.0_f32 / 4.0).exp2())).abs() < 1e-6);
        // "Deep" (63 cells of a chunk) is opaque in 8-bit colour.
        assert!(water.alpha(63.0, down, true) * 255.0 > 254.5);
        // From below the depth does not count.
        assert_eq!(water.alpha(63.0, down, false), water.underside);
        assert_eq!(water.alpha(0.0, down, false), water.underside);
    }

    #[test]
    fn chunk_shaders_do_not_fit_the_overlay_pipeline() {
        let result =
            load_pipeline_shaders(&built_in("chunk.vert"), &built_in("chunk.frag"), &OVERLAY);
        assert!(matches!(result, Err(RenderError::Shader(_))));
    }

    #[test]
    fn array_indices_buffers_and_image_loads_are_bounds_checked() {
        let policies = spirv_options().bounds_check_policies;
        assert_eq!(policies.index, BoundsCheckPolicy::Restrict);
        assert_eq!(policies.buffer, BoundsCheckPolicy::Restrict);
        assert_eq!(policies.image_load, BoundsCheckPolicy::Restrict);
    }

    #[test]
    fn broken_glsl_reports_the_shader_name() {
        let source = "#version 450\nvoid main() { this is not glsl }\n";
        let Err(error) = compile_glsl(source, ShaderStage::Fragment, &CHUNK, "broken.frag") else {
            panic!("broken GLSL was accepted");
        };
        assert!(matches!(&error, RenderError::Shader(text) if text.contains("broken.frag")));
    }

    #[test]
    fn a_broken_pipeline_shader_is_named_by_its_source_name() {
        let broken = ShaderSource {
            name: "my_pack:shaders/chunk.vert".to_owned(),
            text: "#version 450
void main() { broken }
"
            .to_owned(),
        };
        let Err(error) = load_pipeline_shaders(&broken, &built_in("chunk.frag"), &CHUNK) else {
            panic!("a broken shader was accepted");
        };
        let text = error.to_string();
        assert!(matches!(error, RenderError::Shader(_)));
        assert!(text.contains("my_pack:shaders/chunk.vert"), "{text}");
    }

    #[test]
    fn push_constants_larger_than_the_range_are_rejected() {
        let source = "#version 450
            layout(push_constant) uniform Big { mat4 a; mat4 b; } big;
            void main() { gl_Position = big.a * big.b[0]; }";
        let text = compile_error(source, ShaderStage::Vertex);
        assert!(
            text.contains("pack.glsl") && text.contains("128 bytes"),
            "{text}"
        );
    }

    #[test]
    fn push_constants_of_exactly_the_range_are_accepted() {
        // 96 bytes: the matrix, the fog and its colour, like the built-in shaders.
        let source = "#version 450
            layout(push_constant) uniform Frame { mat4 m; vec4 fog; vec4 fog_color; } frame;
            void main() { gl_Position = frame.m * frame.fog * frame.fog_color; }";
        assert!(compiles_for(source, ShaderStage::Vertex, &CHUNK));
    }

    #[test]
    fn push_constants_one_vec4_past_the_range_are_rejected() {
        // 112 bytes: the per-mesh origin push that decision 0018 removed.
        let source = "#version 450
            layout(push_constant) uniform Draw {
                mat4 m; vec4 origin; vec4 fog; vec4 fog_color;
            } draw;
            void main() { gl_Position = draw.m * draw.origin + draw.fog_color; }";
        let text = compile_error(source, ShaderStage::Vertex);
        assert!(
            text.contains("112 bytes") && text.contains("96 bytes"),
            "{text}"
        );
    }

    #[test]
    fn chunk_push_constants_in_the_fragment_stage_are_accepted() {
        // The fragment stage reads the fog from the same block.
        let source = "#version 450
            layout(push_constant) uniform Draw { mat4 m; vec4 fog; vec4 fog_color; } draw;
            layout(location = 0) out vec4 out_color;
            void main() { out_color = draw.fog_color * draw.fog.x; }";
        assert!(compiles_for(source, ShaderStage::Fragment, &CHUNK));
    }

    /// The byte offset of every member of the push-constant block of the built-in shader
    /// `file_name`, in declaration order.
    fn built_in_push_offsets(file_name: &str, stage: ShaderStage) -> Vec<u32> {
        let source = built_in(file_name).text;
        let module = glsl::Frontend::default()
            .parse(&glsl::Options::from(stage), &source)
            .unwrap();
        let (_, block) = module
            .global_variables
            .iter()
            .find(|(_, global)| global.space == naga::AddressSpace::Immediate)
            .unwrap_or_else(|| panic!("{file_name} declares no push constants"));
        match &module.types[block.ty].inner {
            naga::TypeInner::Struct { members, .. } => {
                members.iter().map(|member| member.offset).collect()
            }
            other => panic!("{file_name}: the push constants are a {other:?}"),
        }
    }

    /// The built-in `chunk.frag` computes the fog exactly as the Rust copy in `crate::view`
    /// (`fog_amount`, behind `Fog::amount`) does, which pins the meaning of the pushed fog values. Compared
    /// with all whitespace removed, so formatting does not matter.
    #[test]
    fn built_in_chunk_fog_matches_the_documented_formula() {
        let source: String = built_in("chunk.frag")
            .text
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        for expression in [
            "floatt=clamp((distance-frame.fog.x)*frame.fog.z,0.0,1.0);",
            "floatedge=t*t*(3.0-2.0*t);",
            "floathaze=1.0-exp2(-distance*distance*frame.fog.w);",
            "return1.0-(1.0-haze)*(1.0-edge);",
            "mix(texel*v_shade,frame.fog_color.rgb,fog_amount(length(v_offset)))",
        ] {
            assert!(source.contains(expression), "chunk.frag lacks {expression}");
        }
    }

    /// The built-in `chunk.vert` unpacks, places and textures a vertex exactly as
    /// `interface/chunk.rs` documents and [`unpack`] below repeats: the quad and corner come
    /// from the vertex index, the draw entry from the instance index, the position in cells
    /// times the cell size per axis gives blocks, the vertex lies at the origin plus that, and
    /// the texture
    /// coordinates come from the blocks. Compared with all whitespace removed, so formatting
    /// does not matter.
    #[test]
    fn built_in_chunk_placement_and_uvs_match_the_documented_formula() {
        let source: String = built_in("chunk.vert")
            .text
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        for expression in [
            "uvec2quad=quads[uint(gl_VertexIndex)>>2];",
            "uintcorner=uint(gl_VertexIndex)&3u;",
            "Drawdraw=draws[gl_InstanceIndex];",
            "uvec3cell=uvec3(quad.x,quad.x>>5,quad.x>>10)&31u;",
            "uintface=min((quad.x>>25)&7u,5u);",
            "floatwidth=float((quad.x>>15)&31u);",
            "floatheight=float((quad.x>>20)&31u);",
            "vec3size=vec3(1.0)+width*abs(FACE_U[face])+height*abs(FACE_V[face]);",
            "vec3position=vec3(cell)+FACE_CORNERS[face*4u+corner]*size;",
            "vec3local=position*draw.cell.xyz;",
            "vec3offset=local+draw.origin.xyz;",
            "v_uv=vec2(dot(local,FACE_U[face]),dot(local,FACE_V[face]));",
            "v_layer=quad.y&65535u;",
        ] {
            assert!(source.contains(expression), "chunk.vert lacks {expression}");
        }
    }

    /// The documented formula, with the built-in tables, repeats the texture once per block
    /// with cells that differ per axis (decision 0019: 4 blocks wide, 2 tall): a greedy top of
    /// 3 x 2 cells spans 12 x 8 repeats, a side of 3 x 2 cells 8 x 6, and the corners land on
    /// whole numbers, as on a full-detail chunk.
    #[test]
    fn an_anisotropic_cell_repeats_the_texture_once_per_block() {
        use vox_world::Face;

        let source = built_in("chunk.vert").text;
        let (u_axes, v_axes) = (vec3_table(&source, "FACE_U"), vec3_table(&source, "FACE_V"));
        let cell = [4.0, 2.0, 4.0];
        // The Rust copy of the two lines pinned above.
        let uv = |cells: [u8; 3], face: Face| {
            let local: [f32; 3] = std::array::from_fn(|k| f32::from(cells[k]) * cell[k]);
            let i = usize::from(face.index());
            let dot = |axis: [f32; 3]| (0..3).map(|k| local[k] * axis[k]).sum::<f32>();
            [dot(u_axes[i]), dot(v_axes[i])]
        };
        // A top face (+Y) at cell row 5 from cell (7, 9) to (10, 11): 3 x 2 cells.
        let low = uv([7, 5, 9], Face::PosY);
        let high = uv([10, 5, 11], Face::PosY);
        assert_eq!([high[0] - low[0], high[1] - low[1]], [12.0, 8.0]);
        // A side face (+X) at cell column 4 from row 2 to 5 (6 blocks), cells 1 to 3 along Z.
        let low = uv([4, 2, 1], Face::PosX);
        let high = uv([4, 5, 3], Face::PosX);
        assert_eq!(
            [(high[0] - low[0]).abs(), (high[1] - low[1]).abs()],
            [8.0, 6.0]
        );
        for corner in [low, high, uv([31, 32, 0], Face::NegZ)] {
            assert!(
                corner.iter().all(|value| value.fract() == 0.0),
                "{corner:?}"
            );
        }
    }

    #[test]
    fn built_in_chunk_shaders_declare_the_documented_push_block() {
        use crate::interface::chunk::{FOG_COLOR_OFFSET, FOG_OFFSET, PUSH_CONSTANT_SIZE};
        let expected = vec![0, FOG_OFFSET, FOG_COLOR_OFFSET];
        for (file_name, stage) in [
            ("chunk.vert", ShaderStage::Vertex),
            ("chunk.frag", ShaderStage::Fragment),
            ("water.frag", ShaderStage::Fragment),
        ] {
            assert_eq!(
                built_in_push_offsets(file_name, stage),
                expected,
                "{file_name}"
            );
            let module = glsl::Frontend::default()
                .parse(&glsl::Options::from(stage), &built_in(file_name).text)
                .unwrap();
            assert_eq!(
                check::push_constant_size(&module),
                Ok(Some(PUSH_CONSTANT_SIZE)),
                "{file_name}"
            );
        }
    }

    #[test]
    fn unknown_vertex_input_location_is_rejected() {
        let source = "#version 450
            layout(location = 2) in uint extra;
            void main() { gl_Position = vec4(float(extra)); }";
        let text = compile_error(source, ShaderStage::Vertex);
        assert!(text.contains("location 2"), "{text}");
    }

    #[test]
    fn any_chunk_vertex_input_is_rejected() {
        // The chunk pipeline pulls its vertices from storage buffers (decision 0018): the
        // 6-byte vertex of earlier packs is gone.
        let source = "#version 450
            layout(location = 0) in uvec4 in_pos_face;
            void main() { gl_Position = vec4(in_pos_face); }";
        let text = compile_error(source, ShaderStage::Vertex);
        assert!(
            text.contains("location 0") && text.contains("no vertex inputs"),
            "{text}"
        );
    }

    /// A chunk vertex shader reading the quads with `qualifier` before `buffer`.
    fn quad_reader(qualifier: &str) -> String {
        format!(
            "#version 450
            layout(set = 0, binding = 2) {qualifier} buffer Quads {{ uvec2 quads[]; }};
            void main() {{ gl_Position = vec4(vec2(quads[gl_VertexIndex]), 0.0, 1.0); }}"
        )
    }

    /// Whether `words` contain the SPIR-V literal string `text` (nul-terminated, little-endian
    /// words, as SPIR-V stores strings).
    fn spirv_has_string(words: &[u32], text: &str) -> bool {
        let bytes: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
        let mut wanted = text.as_bytes().to_vec();
        wanted.push(0);
        bytes.windows(wanted.len()).any(|window| window == wanted)
    }

    /// Decision 0018, "Risks": naga writes read-only storage buffers as SPIR-V 1.0 with the
    /// `StorageBuffer` storage class, which needs `SPV_KHR_storage_buffer_storage_class`
    /// (the device extension `Gpu::new` requires), and decorates them `NonWritable`, so the
    /// vertex stage needs no `vertexPipelineStoresAndAtomics`.
    #[test]
    fn naga_writes_read_only_storage_buffers_for_vulkan_1_0() {
        /// SPIR-V 1.0 in the version word.
        const SPIRV_1_0: u32 = 0x0001_0000;
        /// `OpDecorate` with three words (target, decoration); `NonWritable` is decoration 24.
        const DECORATE_NON_WRITABLE: [u32; 3] = [3 << 16 | 71, 0, 24];
        let shaders =
            load_pipeline_shaders(&built_in("chunk.vert"), &built_in("chunk.frag"), &CHUNK)
                .unwrap();
        let words = &shaders.vertex;
        assert_eq!(words[1], SPIRV_1_0);
        assert!(spirv_has_string(
            words,
            "SPV_KHR_storage_buffer_storage_class"
        ));
        let non_writable = words
            .windows(3)
            .filter(|w| w[0] == DECORATE_NON_WRITABLE[0] && w[2] == DECORATE_NON_WRITABLE[2]);
        // Both buffers: the quads and the draw entries.
        assert!(non_writable.count() >= 2);
    }

    #[test]
    fn a_read_only_storage_buffer_in_the_chunk_vertex_shader_is_accepted() {
        assert!(compiles_for(
            &quad_reader("readonly"),
            ShaderStage::Vertex,
            &CHUNK
        ));
    }

    #[test]
    fn a_writable_storage_buffer_is_rejected() {
        // (A `writeonly` buffer is refused by naga's own validation already.)
        let source = "#version 450
            layout(set = 0, binding = 2) buffer Quads { uvec2 quads[]; };
            void main() { quads[gl_VertexIndex] = uvec2(1u); gl_Position = vec4(0.0); }";
        let text = compile_error(source, ShaderStage::Vertex);
        assert!(text.contains("`readonly buffer`"), "{text}");
        // Declared without readonly but only read: still refused, the declaration counts.
        let text = compile_error(&quad_reader(""), ShaderStage::Vertex);
        assert!(text.contains("`readonly buffer`"), "{text}");
    }

    #[test]
    fn a_storage_buffer_without_one_runtime_array_is_rejected() {
        // A fixed-size array or an extra member could read past the bound range.
        for block in [
            "uvec2 quads[4];",
            "uint count; uvec2 quads[];",
            "uvec2 first;",
        ] {
            let source = format!(
                "#version 450
                layout(set = 0, binding = 2) readonly buffer Quads {{ {block} }} q;
                void main() {{ gl_Position = vec4(0.0); }}"
            );
            let text = compile_error(&source, ShaderStage::Vertex);
            assert!(text.contains("`readonly buffer`"), "{block}: {text}");
        }
    }

    #[test]
    fn the_quads_in_the_fragment_stage_are_rejected() {
        let source = "#version 450
            layout(set = 0, binding = 2) readonly buffer Quads { uvec2 quads[]; };
            layout(location = 0) out vec4 out_color;
            void main() { out_color = vec4(quads[0].xyxy); }";
        let text = compile_error(source, ShaderStage::Fragment);
        assert!(
            text.contains("only available in the vertex stage"),
            "{text}"
        );
    }

    /// A chunk fragment shader sampling the block textures, with `declarations` replacing
    /// the two resource declarations of the documented interface.
    fn textured_fragment(declarations: &str) -> String {
        format!(
            "#version 450
            {declarations}
            layout(location = 0) out vec4 out_color;
            void main() {{
                out_color = texture(sampler2DArray(block_textures, block_sampler), vec3(0.5, 0.5, 1.0));
            }}"
        )
    }

    /// The declarations `crate::interface::chunk` documents.
    const BLOCK_TEXTURE_DECLARATIONS: &str = "
        layout(set = 0, binding = 0) uniform texture2DArray block_textures;
        layout(set = 0, binding = 1) uniform sampler block_sampler;";

    #[test]
    fn naga_accepts_a_separate_texture_array_and_sampler() {
        // Decision 0013 relies on this: naga parses, validates and writes SPIR-V for it.
        let source = textured_fragment(BLOCK_TEXTURE_DECLARATIONS);
        let compiled = compile_glsl(&source, ShaderStage::Fragment, &CHUNK, "pack.frag").unwrap();
        assert_is_spirv(&compiled.to_spirv().unwrap());
    }

    #[test]
    fn naga_rejects_a_combined_sampler2d_array_uniform() {
        // Pins the naga limitation behind the separate image and sampler (decision 0013).
        // If a naga upgrade starts accepting it, the interface may offer it too.
        let source = "#version 450
            layout(set = 0, binding = 0) uniform sampler2DArray block_textures;
            layout(location = 0) out vec4 out_color;
            void main() { out_color = texture(block_textures, vec3(0.5, 0.5, 1.0)); }";
        let options = glsl::Options::from(ShaderStage::Fragment);
        assert!(glsl::Frontend::default().parse(&options, source).is_err());
    }

    #[test]
    fn a_fragment_shader_may_declare_only_the_image() {
        let source = "#version 450
            layout(set = 0, binding = 0) uniform texture2DArray block_textures;
            layout(location = 0) out vec4 out_color;
            void main() { out_color = vec4(float(textureSize(block_textures, 0).z)); }";
        assert!(compiles_for(source, ShaderStage::Fragment, &CHUNK));
    }

    #[test]
    fn a_resource_at_an_unknown_binding_is_rejected() {
        let source = textured_fragment(
            "layout(set = 0, binding = 0) uniform texture2DArray block_textures;
             layout(set = 0, binding = 4) uniform sampler block_sampler;",
        );
        let text = compile_error(&source, ShaderStage::Fragment);
        assert!(
            text.contains("block_sampler") && text.contains("binding 4"),
            "{text}"
        );
        assert!(text.contains("set 0, binding 1 (`sampler`"), "{text}");
    }

    #[test]
    fn a_resource_in_another_set_is_rejected() {
        let source = textured_fragment(
            "layout(set = 1, binding = 0) uniform texture2DArray block_textures;
             layout(set = 0, binding = 1) uniform sampler block_sampler;",
        );
        let text = compile_error(&source, ShaderStage::Fragment);
        assert!(text.contains("set 1, binding 0"), "{text}");
    }

    #[test]
    fn swapped_image_and_sampler_bindings_are_rejected() {
        let source = textured_fragment(
            "layout(set = 0, binding = 1) uniform texture2DArray block_textures;
             layout(set = 0, binding = 0) uniform sampler block_sampler;",
        );
        let text = compile_error(&source, ShaderStage::Fragment);
        assert!(text.contains("must be declared as `"), "{text}");
    }

    #[test]
    fn a_texture_of_the_wrong_type_is_rejected() {
        // A plain 2D texture where the array is bound.
        let source = "#version 450
            layout(set = 0, binding = 0) uniform texture2D block_textures;
            layout(set = 0, binding = 1) uniform sampler block_sampler;
            layout(location = 0) out vec4 out_color;
            void main() { out_color = texture(sampler2D(block_textures, block_sampler), vec2(0.5)); }";
        let text = compile_error(source, ShaderStage::Fragment);
        assert!(text.contains("`texture2DArray`"), "{text}");
    }

    #[test]
    fn an_integer_texture_array_is_rejected() {
        // The image is UNORM: an integer view of it would be invalid.
        let source = "#version 450
            layout(set = 0, binding = 0) uniform utexture2DArray block_textures;
            layout(location = 0) out vec4 out_color;
            void main() { out_color = vec4(vec3(textureSize(block_textures, 0)), 1.0); }";
        let text = compile_error(source, ShaderStage::Fragment);
        assert!(text.contains("`texture2DArray`"), "{text}");
    }

    #[test]
    fn a_storage_buffer_where_the_textures_are_is_rejected() {
        let source = "#version 450
            layout(set = 0, binding = 0) readonly buffer Data { vec4 colors[]; } data;
            layout(location = 0) out vec4 out_color;
            void main() { out_color = data.colors[0]; }";
        let text = compile_error(source, ShaderStage::Fragment);
        assert!(
            text.contains("descriptor") && text.contains("`data`"),
            "{text}"
        );
    }

    #[test]
    fn a_uniform_buffer_is_rejected() {
        let source = "#version 450
            layout(set = 0, binding = 0) uniform Data { vec4 color; } data;
            layout(location = 0) out vec4 out_color;
            void main() { out_color = data.color; }";
        let text = compile_error(source, ShaderStage::Fragment);
        assert!(text.contains("descriptor"), "{text}");
    }

    #[test]
    fn textures_in_the_chunk_vertex_shader_are_rejected() {
        let source = "#version 450
            layout(set = 0, binding = 0) uniform texture2DArray block_textures;
            layout(set = 0, binding = 1) uniform sampler block_sampler;
            void main() {
                gl_Position = textureLod(sampler2DArray(block_textures, block_sampler), vec3(0.0), 0.0);
            }";
        let text = compile_error(source, ShaderStage::Vertex);
        assert!(
            text.contains("only available in the fragment stage"),
            "{text}"
        );
    }

    #[test]
    fn textures_in_the_overlay_shaders_are_rejected() {
        let fragment = textured_fragment(BLOCK_TEXTURE_DECLARATIONS);
        let text = compile_error_for(&fragment, ShaderStage::Fragment, &OVERLAY);
        assert!(text.contains("no descriptor resources"), "{text}");
        let vertex = "#version 450
            layout(set = 0, binding = 1) uniform sampler block_sampler;
            void main() { gl_Position = vec4(0.0); }";
        let text = compile_error_for(vertex, ShaderStage::Vertex, &OVERLAY);
        assert!(text.contains("no descriptor resources"), "{text}");
    }

    #[test]
    fn fragment_input_without_vertex_output_is_rejected() {
        let vertex = "#version 450
            layout(location = 0) out vec3 v_color;
            void main() { v_color = vec3(1.0); gl_Position = vec4(0.0); }";
        let fragment = "#version 450
            layout(location = 1) in vec3 v_light;
            layout(location = 0) out vec4 out_color;
            void main() { out_color = vec4(v_light, 1.0); }";
        let text = link_error(vertex, fragment);
        assert!(
            text.contains("pack.frag") && text.contains("location 1"),
            "{text}"
        );
    }

    #[test]
    fn fragment_input_of_another_type_is_rejected() {
        let vertex = "#version 450
            layout(location = 0) out vec3 v_color;
            void main() { v_color = vec3(1.0); gl_Position = vec4(0.0); }";
        let fragment = "#version 450
            layout(location = 0) in vec4 v_color;
            layout(location = 0) out vec4 out_color;
            void main() { out_color = v_color; }";
        let text = link_error(vertex, fragment);
        assert!(
            text.contains("location 0") && text.contains("type"),
            "{text}"
        );
    }

    #[test]
    fn overlay_vertex_shader_with_its_inputs_and_window_size_is_accepted() {
        let source = "#version 450
            layout(push_constant) uniform Screen { vec2 size; } screen;
            layout(location = 0) in vec2 position;
            layout(location = 1) in vec4 color;
            layout(location = 0) out vec4 v_color;
            void main() { v_color = color; gl_Position = vec4(position / screen.size, 0.0, 1.0); }";
        assert!(compiles_for(source, ShaderStage::Vertex, &OVERLAY));
    }

    #[test]
    fn overlay_unknown_vertex_input_location_is_rejected() {
        let source = "#version 450
            layout(location = 2) in vec2 extra;
            void main() { gl_Position = vec4(extra, 0.0, 1.0); }";
        let text = compile_error_for(source, ShaderStage::Vertex, &OVERLAY);
        assert!(
            text.contains("location 2") && text.contains("0, 1"),
            "{text}"
        );
    }

    #[test]
    fn overlay_color_as_integers_is_rejected() {
        // The color arrives normalized, as floats; the chunk pipeline's `uvec4` is wrong here.
        let source = "#version 450
            layout(location = 1) in uvec4 color;
            void main() { gl_Position = vec4(color); }";
        let text = compile_error_for(source, ShaderStage::Vertex, &OVERLAY);
        assert!(
            text.contains("location 1") && text.contains("`vec4`"),
            "{text}"
        );
    }

    #[test]
    fn overlay_position_as_vec3_is_rejected() {
        let source = "#version 450
            layout(location = 0) in vec3 position;
            void main() { gl_Position = vec4(position, 1.0); }";
        let text = compile_error_for(source, ShaderStage::Vertex, &OVERLAY);
        assert!(
            text.contains("location 0") && text.contains("`vec2`"),
            "{text}"
        );
    }

    #[test]
    fn overlay_push_constants_past_the_window_size_are_rejected() {
        // 16 bytes: the chunk pipeline would accept this, the overlay has only 8.
        let source = "#version 450
            layout(push_constant) uniform Screen { vec4 size; } screen;
            void main() { gl_Position = screen.size; }";
        assert!(compiles_for(source, ShaderStage::Vertex, &CHUNK));
        let text = compile_error_for(source, ShaderStage::Vertex, &OVERLAY);
        assert!(
            text.contains("16 bytes") && text.contains("8 bytes"),
            "{text}"
        );
    }

    #[test]
    fn overlay_push_constants_in_the_fragment_stage_are_rejected() {
        let source = "#version 450
            layout(push_constant) uniform Screen { vec2 size; } screen;
            layout(location = 0) out vec4 out_color;
            void main() { out_color = vec4(screen.size, 0.0, 1.0); }";
        let text = compile_error_for(source, ShaderStage::Fragment, &OVERLAY);
        assert!(text.contains("vertex stage"), "{text}");
    }

    #[test]
    fn overlay_fragment_input_without_vertex_output_is_rejected() {
        let vertex = "#version 450
            layout(location = 0) in vec2 position;
            layout(location = 1) in vec4 color;
            layout(location = 0) out vec4 v_color;
            void main() { v_color = color; gl_Position = vec4(position, 0.0, 1.0); }";
        let fragment = "#version 450
            layout(location = 1) in vec4 v_tint;
            layout(location = 0) out vec4 out_color;
            void main() { out_color = v_tint; }";
        let text = link_error_for(vertex, fragment, &OVERLAY);
        assert!(
            text.contains("pack.frag") && text.contains("location 1"),
            "{text}"
        );
    }

    /// The `vec3` entries of the GLSL array constant `name` in `source`, in order (one per
    /// face for the per-face tables). Expects the plain layout of the built-in shader:
    /// `const vec3 NAME[N] = vec3[N](vec3(a, b, c), ...);`.
    fn vec3_table(source: &str, name: &str) -> Vec<[f32; 3]> {
        let start = source
            .find(&format!("const vec3 {name}["))
            .unwrap_or_else(|| panic!("{name} is missing"));
        let body = &source[start..];
        let body = &body[body.find('(').unwrap() + 1..body.find(");").unwrap()];
        body.split("vec3(")
            .skip(1)
            .map(|entry| {
                let numbers: Vec<f32> = entry
                    .split(')')
                    .next()
                    .unwrap()
                    .split(',')
                    .map(|n| n.trim().parse().unwrap())
                    .collect();
                [numbers[0], numbers[1], numbers[2]]
            })
            .collect()
    }

    /// The number of entries of the GLSL `float` array constant `name` in `source`, written
    /// as `const float NAME[6] = float[6](a, b, ...);`.
    fn float_count(source: &str, name: &str) -> usize {
        let start = source
            .find(&format!("const float {name}["))
            .unwrap_or_else(|| panic!("{name} is missing"));
        let body = &source[start..];
        let body = &body[body.find('(').unwrap() + 1..body.find(");").unwrap()];
        body.split(',').count()
    }

    fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
        [
            a[1] * b[2] - a[2] * b[1],
            a[2] * b[0] - a[0] * b[2],
            a[0] * b[1] - a[1] * b[0],
        ]
    }

    /// The texture axes of the built-in `chunk.vert` (decision 0013, section "Textures"):
    /// side textures stand upright, and no face shows its texture mirrored from outside.
    #[test]
    fn built_in_chunk_uvs_are_upright_and_not_mirrored() {
        use vox_world::Face;

        let source = built_in("chunk.vert").text;
        assert_eq!(float_count(&source, "FACE_SHADE"), Face::COUNT);
        let u_axes = vec3_table(&source, "FACE_U");
        let v_axes = vec3_table(&source, "FACE_V");
        assert_eq!((u_axes.len(), v_axes.len()), (Face::COUNT, Face::COUNT));
        let down = [0.0, -1.0, 0.0];
        for face in Face::ALL {
            let index = usize::from(face.index());
            let (u, v) = (u_axes[index], v_axes[index]);
            let normal = face.offset().map(f32::from);
            // Picture right x picture down points into the face, away from the viewer
            // outside: the same handedness as the screen, so nothing is mirrored.
            assert_eq!(cross(u, v), normal.map(|n| -n), "{face:?} is mirrored");
            if normal[1] == 0.0 {
                assert_eq!(v, down, "{face:?} is not upright");
            }
        }
    }

    /// The tables `chunk.vert` unpacks a quad with.
    struct ShaderTables {
        corners: Vec<[f32; 3]>,
        u_axes: Vec<[f32; 3]>,
        v_axes: Vec<[f32; 3]>,
    }

    impl ShaderTables {
        fn of_built_in() -> Self {
            let source = built_in("chunk.vert").text;
            Self {
                corners: vec3_table(&source, "FACE_CORNERS"),
                u_axes: vec3_table(&source, "FACE_U"),
                v_axes: vec3_table(&source, "FACE_V"),
            }
        }
    }

    /// Reference unpack: corner `corner` of the packed quad `quad` in cells, its face and its
    /// layer, with the same arithmetic as the built-in `chunk.vert` (pinned line by line in
    /// `built_in_chunk_placement_and_uvs_match_the_documented_formula`) and its own tables.
    fn unpack(tables: &ShaderTables, quad: [u32; 2], corner: u32) -> ([f32; 3], u32, u32) {
        let x = quad[0];
        let cell = [x & 31, (x >> 5) & 31, (x >> 10) & 31];
        let face = ((x >> 25) & 7).min(5);
        let width = ((x >> 15) & 31) as f32;
        let height = ((x >> 20) & 31) as f32;
        let (u, v) = (tables.u_axes[face as usize], tables.v_axes[face as usize]);
        let size: [f32; 3] =
            std::array::from_fn(|k| 1.0 + width * u[k].abs() + height * v[k].abs());
        let unit = tables.corners[(face * 4 + corner) as usize];
        let position = std::array::from_fn(|k| cell[k] as f32 + unit[k] * size[k]);
        (position, face, quad[1] & 0xFFFF)
    }

    /// Chunks with every kind of face: generated terrain with ten block kinds, a checkerboard
    /// (the most quads) and a lone corner block.
    fn test_chunks() -> Vec<vox_world::Chunk> {
        use vox_world::{BlockId, Chunk, ChunkPos, LocalPos, TerrainBlocks, generate_chunk};
        let blocks = TerrainBlocks {
            grass: BlockId(1),
            dirt: BlockId(2),
            stone: BlockId(3),
            sand: BlockId(4),
            gravel: BlockId(5),
            snow: BlockId(6),
            water: BlockId(7),
            log: BlockId(8),
            leaves: BlockId(9),
            bedrock: BlockId(10),
        };
        let mut chunks: Vec<Chunk> = (-2..2)
            .map(|y| generate_chunk(1, ChunkPos::new(3, y, -5), &blocks))
            .collect();
        let mut checkerboard = Chunk::new();
        for pos in LocalPos::all() {
            if (pos.x() + pos.y() + pos.z()) % 2 == 0 {
                checkerboard.set(pos, BlockId(2));
            }
        }
        chunks.push(checkerboard);
        let mut corner = Chunk::new();
        if let Some(pos) = LocalPos::new(31, 31, 31) {
            corner.set(pos, BlockId(4));
        }
        chunks.push(corner);
        chunks
    }

    /// Decision 0018, point 5: for every quad of the test chunks, the shader's arithmetic and
    /// tables give the four corners, face and layer of the old 6-byte vertices, and the shared
    /// index buffer the old indices, so the winding is unchanged.
    #[test]
    fn the_shader_unpacks_every_quad_to_the_old_vertices_and_winding() {
        use vox_world::{Face, FaceTextures, TextureLayer, build_mesh};

        use crate::draw_list::quad_index_bytes;
        let tables = ShaderTables::of_built_in();
        assert_eq!(tables.corners.len(), Face::COUNT * 4);
        // A distinct layer for every face of every block, so a swapped face shows.
        let layers = (0..=10_u16)
            .map(|block| std::array::from_fn(|face| TextureLayer(block * 6 + face as u16)))
            .collect();
        let textures = FaceTextures::from_layers(layers);
        let mut quads_seen = 0;
        for chunk in test_chunks() {
            let mesh = build_mesh(&chunk, &textures);
            let quads = mesh.pack_quads();
            for (index, quad) in quads.iter().enumerate() {
                for corner in 0..4 {
                    let vertex = mesh.vertices[index * 4 + corner];
                    let (position, face, layer) = unpack(&tables, quad.0, corner as u32);
                    assert_eq!(position, vertex.position.map(f32::from), "quad {quad:?}");
                    assert_eq!(face, u32::from(vertex.face));
                    assert_eq!(layer, u32::from(vertex.texture.0));
                }
            }
            let indices: Vec<u8> = mesh.indices.iter().flat_map(|i| i.to_le_bytes()).collect();
            assert_eq!(quad_index_bytes(quads.len() as u32), indices);
            quads_seen += quads.len();
        }
        assert!(
            quads_seen > 98_304,
            "the checkerboard alone has 98,304 quads"
        );
    }

    /// A post fragment shader declaring the engine block with `members`.
    fn post_with_frame(members: &str) -> String {
        format!(
            "#version 450
            layout(set = 1, binding = 0, std140) uniform Engine {{ {members} }} frame;
            layout(location = 0) in vec2 v_uv;
            layout(location = 0) out vec4 out_color;
            void main() {{ out_color = vec4(v_uv, 0.0, 1.0); }}"
        )
    }

    #[test]
    fn a_prefix_of_the_frame_block_is_accepted() {
        let source = post_with_frame("mat4 a; mat4 b; mat4 c; vec4 camera;");
        assert!(compiles_for(&source, ShaderStage::Fragment, &pack::POST));
    }

    #[test]
    fn a_frame_block_larger_than_the_engine_s_is_rejected() {
        let members = "mat4 a; mat4 b; mat4 c; vec4 d; vec4 e; vec4 f; vec4 g; vec4 h; vec4 i; \
                       vec4 j; vec4 extra;";
        let source = post_with_frame(members);
        let text = compile_error_for(&source, ShaderStage::Fragment, &pack::POST);
        assert!(text.contains("larger than the engine's Frame"), "{text}");
    }

    #[test]
    fn a_frame_member_of_another_type_is_rejected() {
        let source = post_with_frame("mat4 a; vec4 not_a_matrix;");
        let text = compile_error_for(&source, ShaderStage::Fragment, &pack::POST);
        assert!(text.contains("`mat4` at byte 64"), "{text}");
    }

    #[test]
    fn an_unlisted_set_1_binding_is_rejected() {
        // `previous` is a post input; the sky has no previous pass.
        let source = "#version 450
            layout(set = 1, binding = 2) uniform texture2D previous;
            layout(set = 1, binding = 5) uniform sampler linear_clamp;
            layout(location = 0) in vec2 v_uv;
            layout(location = 0) out vec4 out_color;
            void main() { out_color = texture(sampler2D(previous, linear_clamp), v_uv); }";
        let text = compile_error_for(source, ShaderStage::Fragment, &pack::SCREEN);
        assert!(text.contains("set 1, binding 2 does not exist"), "{text}");
        assert!(compiles_for(source, ShaderStage::Fragment, &pack::POST));
    }

    #[test]
    fn naga_accepts_a_comparison_sampler_on_a_texture2d() {
        // Decision 0021's risk: shadows sample through `samplerShadow`, no manual compare.
        let source = "#version 450
            layout(set = 1, binding = 4) uniform texture2D shadow_map;
            layout(set = 1, binding = 6) uniform samplerShadow shadow_compare;
            layout(location = 0) in vec2 v_uv;
            layout(location = 0) out vec4 out_color;
            void main() {
                float lit = texture(sampler2DShadow(shadow_map, shadow_compare), vec3(v_uv, 0.5));
                out_color = vec4(lit);
            }";
        let fragment =
            compile_glsl(source, ShaderStage::Fragment, &pack::SCREEN, "sky.frag").unwrap();
        assert_is_spirv(&fragment.to_spirv().unwrap());
    }

    #[test]
    fn an_extension_line_is_refused_with_its_line_number() {
        let source =
            "#version 450\n\n  #  extension GL_EXT_nonuniform_qualifier : require\nvoid main() {}";
        let text = compile_error(source, ShaderStage::Fragment);
        assert!(
            text.contains("line 3: `#extension` is not allowed"),
            "{text}"
        );
    }

    #[test]
    fn an_extension_behind_a_comment_is_refused_and_a_commented_one_is_not() {
        let hidden = "#version 450\n/* a\n b */ #extension GL_EXT_foo : require\nvoid main() {}";
        let text = compile_error(hidden, ShaderStage::Fragment);
        assert!(text.contains("line 3: `#extension`"), "{text}");
        let commented = "#version 450\n// #extension GL_EXT_foo : require\n/* #extension x */\n\
                         layout(location = 0) out vec4 out_color;\n\
                         void main() { out_color = vec4(1.0); }";
        assert!(compiles_for(commented, ShaderStage::Fragment, &pack::POST));
    }

    /// A post shader reading `image` at set 1 `binding` with `read`.
    fn post_reading_depth(binding: u32, read: &str) -> String {
        format!(
            "#version 450
            layout(set = 1, binding = {binding}) uniform texture2D depth_image;
            layout(set = 1, binding = 5) uniform sampler linear_clamp;
            layout(location = 0) in vec2 v_uv;
            layout(location = 0) out vec4 out_color;
            void main() {{ out_color = vec4({read}); }}"
        )
    }

    #[test]
    fn depth_images_sampled_through_linear_clamp_are_rejected() {
        let filtered = "texture(sampler2D(depth_image, linear_clamp), v_uv).r";
        let fetched = "texelFetch(sampler2D(depth_image, linear_clamp), ivec2(0, 0), 0).r";
        for binding in [3, 4] {
            let source = post_reading_depth(binding, filtered);
            let text = compile_error_for(&source, ShaderStage::Fragment, &pack::POST_WITH_DEPTH);
            assert!(text.contains("sampled through linear_clamp"), "{text}");
            let source = post_reading_depth(binding, fetched);
            assert!(compiles_for(
                &source,
                ShaderStage::Fragment,
                &pack::POST_WITH_DEPTH
            ));
        }
        // The scene colour is not a depth image.
        let colour = post_reading_depth(1, filtered);
        assert!(compiles_for(&colour, ShaderStage::Fragment, &pack::POST));
    }

    #[test]
    fn a_second_fragment_output_is_rejected() {
        let source = "#version 450
            layout(location = 0) out vec4 out_color;
            layout(location = 1) out vec4 out_extra;
            void main() { out_color = vec4(1.0); out_extra = vec4(0.0); }";
        let text = compile_error_for(source, ShaderStage::Fragment, &pack::POST);
        assert!(text.contains("fragment output at location 1"), "{text}");
    }

    #[test]
    fn defines_reach_the_shader() {
        let source = "#version 450
            layout(location = 0) out vec4 out_color;
            void main() { out_color = vec4(STRENGTH); }";
        let defines = [(String::from("STRENGTH"), String::from("0.5"))];
        let stage = ShaderStage::Fragment;
        assert!(compile_with_defines(source, stage, &pack::POST, "a.frag", &defines).is_ok());
        assert!(compile_glsl(source, stage, &pack::POST, "a.frag").is_err());
    }
}
