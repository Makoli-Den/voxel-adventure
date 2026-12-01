//! The graphics pipelines (chunk meshes, water and the overlay, and the shader-pack stages of
//! decision 0021: shadow, sky, additive and post), and the shader modules they are built from.

use ash::vk;

use super::context::Context;
use super::gpu::Gpu;
use super::interface;
use super::render_pass::RenderPass;
use crate::interface::{PipelineInterface, chunk, overlay, pack};
use crate::shader::{self, PipelineShaders, ShaderSources};
use crate::{DepthMode, RenderError};

/// Entry point name of every shader stage; GLSL always calls it `main`.
const ENTRY_POINT: &std::ffi::CStr = c"main";

/// A graphics pipeline and its layout (at most one push-constant range, and the descriptor set
/// layouts it was given).
///
/// Viewport and scissor are dynamic, so a window resize never rebuilds the pipeline.
pub struct Pipeline {
    device: ash::Device,
    layout: vk::PipelineLayout,
    handle: vk::Pipeline,
    /// The stages of the layout's push-constant range; empty without one.
    push_constant_stages: vk::ShaderStageFlags,
    /// The layout has the engine inputs at `pack::FRAME_SET`, so draws bind that set too.
    reads_frame_set: bool,
}

/// What differs between the pipelines the renderer builds.
struct Spec<'a> {
    /// What the pipeline provides to its shaders; turned into the vertex input state and the
    /// push-constant range (the shaders were checked against it when compiled).
    interface: &'static PipelineInterface,
    /// The descriptor set layouts of the pipeline layout, in set order: the chunk set's if
    /// `interface` lists resources of set 0, then set 1's for a pack stage; none otherwise.
    set_layouts: &'a [vk::DescriptorSetLayout],
    cull_mode: vk::CullModeFlags,
    depth: vk::PipelineDepthStencilStateCreateInfo<'static>,
    /// The colour attachment's blending; `None` for a pass without colour (shadow).
    blend: Option<vk::PipelineColorBlendAttachmentState>,
}

/// Which of the two mesh pipelines a pack stage replaces.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MeshKind {
    /// The opaque terrain, as [`Pipeline::chunk`].
    Opaque,
    /// The water, as [`Pipeline::water`].
    Water,
}

impl Pipeline {
    /// Compiles the chunk shaders of `shaders` and builds the opaque, depth-tested chunk
    /// pipeline for `render_pass`, testing depth the way `depth_mode` maps it.
    /// `set_layout` must be the layout built from `chunk::INTERFACE` (see
    /// `chunk_sets::ChunkSets`); it becomes set 0.
    pub fn chunk(
        device: &ash::Device,
        render_pass: &RenderPass,
        shaders: &ShaderSources,
        set_layout: vk::DescriptorSetLayout,
        depth_mode: DepthMode,
    ) -> Result<Self, RenderError> {
        let code = shader::load_pipeline_shaders(
            &shaders.chunk_vertex,
            &shaders.chunk_fragment,
            &chunk::INTERFACE,
        )?;
        let set_layouts = [set_layout];
        let spec = mesh_spec(
            MeshKind::Opaque,
            &chunk::INTERFACE,
            &set_layouts,
            depth_mode,
            false,
        );
        Self::new(device, render_pass, &spec, &code)
    }

    /// Compiles `chunk.vert` with the water fragment shader of `shaders` and builds the water
    /// pipeline (decision 0020, point 6): depth tested the way `depth_mode` maps it but not
    /// written, no culling (the surface is seen from below too), and alpha blending if
    /// `blending_supported` (see [`supports_blending`]); otherwise opaque. It shares the chunk
    /// pipeline's interface, so `set_layout` is the same set layout and its layout is
    /// compatible with the chunk layout for set 0 and the push constants.
    pub fn water(
        device: &ash::Device,
        render_pass: &RenderPass,
        shaders: &ShaderSources,
        set_layout: vk::DescriptorSetLayout,
        depth_mode: DepthMode,
        blending_supported: bool,
    ) -> Result<Self, RenderError> {
        let code = shader::load_pipeline_shaders(
            &shaders.chunk_vertex,
            &shaders.water_fragment,
            &chunk::INTERFACE,
        )?;
        let set_layouts = [set_layout];
        let spec = mesh_spec(
            MeshKind::Water,
            &chunk::INTERFACE,
            &set_layouts,
            depth_mode,
            blending_supported,
        );
        Self::new(device, render_pass, &spec, &code)
    }

    /// Builds a pack's replacement for the chunk or the water pipeline from compiled `code`,
    /// with the fixed-function state of the pipeline it replaces. `set_layouts` are the chunk
    /// set's and set 1's layouts.
    pub fn pack_mesh(
        device: &ash::Device,
        render_pass: &RenderPass,
        code: &PipelineShaders,
        kind: MeshKind,
        set_layouts: &[vk::DescriptorSetLayout; 2],
        depth_mode: DepthMode,
        blending_supported: bool,
    ) -> Result<Self, RenderError> {
        let spec = mesh_spec(
            kind,
            &pack::MESH,
            set_layouts,
            depth_mode,
            blending_supported,
        );
        Self::new(device, render_pass, &spec, code)
    }

    /// Builds the shadow pipeline for the depth-only `shadow_pass`: no culling (the map sees
    /// faces from any side), nearer to the sun wins (standard depth, `LESS`), no colour.
    pub fn shadow(
        device: &ash::Device,
        shadow_pass: &RenderPass,
        code: &PipelineShaders,
        set_layouts: &[vk::DescriptorSetLayout; 2],
    ) -> Result<Self, RenderError> {
        let spec = Spec {
            interface: &pack::SHADOW,
            set_layouts,
            cull_mode: vk::CullModeFlags::NONE,
            depth: depth_tested(DepthMode::Standard),
            blend: None,
        };
        Self::new(device, shadow_pass, &spec, code)
    }

    /// Builds the sky pipeline: the engine's fullscreen triangle at the far depth, drawn only
    /// where the depth buffer still holds the far plane, without writing it.
    pub fn sky(
        device: &ash::Device,
        render_pass: &RenderPass,
        code: &PipelineShaders,
        set_layouts: &[vk::DescriptorSetLayout; 2],
        depth_mode: DepthMode,
    ) -> Result<Self, RenderError> {
        let spec = Spec {
            interface: &pack::SCREEN,
            set_layouts,
            cull_mode: vk::CullModeFlags::NONE,
            depth: depth_at_far_plane(depth_mode),
            blend: Some(opaque()),
        };
        Self::new(device, render_pass, &spec, code)
    }

    /// Builds the additive pipeline: quads added onto the image (`ONE, ONE`), depth tested
    /// without depth write, no culling. Only for a format that can blend.
    pub fn additive(
        device: &ash::Device,
        render_pass: &RenderPass,
        code: &PipelineShaders,
        set_layouts: &[vk::DescriptorSetLayout; 2],
        depth_mode: DepthMode,
    ) -> Result<Self, RenderError> {
        let spec = Spec {
            interface: &pack::SCREEN,
            set_layouts,
            cull_mode: vk::CullModeFlags::NONE,
            depth: depth_tested_read_only(depth_mode),
            blend: Some(additive()),
        };
        Self::new(device, render_pass, &spec, code)
    }

    /// Builds a post pipeline for `post_pass` (colour only): the fullscreen triangle, opaque.
    pub fn post(
        device: &ash::Device,
        post_pass: &RenderPass,
        code: &PipelineShaders,
        set_layouts: &[vk::DescriptorSetLayout; 2],
    ) -> Result<Self, RenderError> {
        let spec = Spec {
            interface: &pack::POST_WITH_DEPTH,
            set_layouts,
            cull_mode: vk::CullModeFlags::NONE,
            depth: depth_ignored(),
            blend: Some(opaque()),
        };
        Self::new(device, post_pass, &spec, code)
    }

    /// Compiles the overlay shaders of `shaders` and builds the overlay pipeline for
    /// `render_pass`: no depth test or write, no culling, and alpha blending if
    /// `blending_supported` (see [`supports_blending`]); otherwise opaque.
    pub fn overlay(
        device: &ash::Device,
        render_pass: &RenderPass,
        shaders: &ShaderSources,
        blending_supported: bool,
    ) -> Result<Self, RenderError> {
        let code = shader::load_pipeline_shaders(
            &shaders.overlay_vertex,
            &shaders.overlay_fragment,
            &overlay::INTERFACE,
        )?;
        let spec = Spec {
            interface: &overlay::INTERFACE,
            set_layouts: &[],
            cull_mode: vk::CullModeFlags::NONE,
            depth: depth_ignored(),
            blend: Some(blend_if(blending_supported)),
        };
        Self::new(device, render_pass, &spec, &code)
    }

    /// Builds the pipeline of `spec` from `code`, SPIR-V that `crate::shader` compiled and
    /// checked against `spec.interface` (or a subset of it).
    fn new(
        device: &ash::Device,
        render_pass: &RenderPass,
        spec: &Spec,
        code: &PipelineShaders,
    ) -> Result<Self, RenderError> {
        let vertex = ShaderModule::new(device, &code.vertex)?;
        let fragment = code
            .fragment
            .as_deref()
            .map(|words| ShaderModule::new(device, words))
            .transpose()?;

        // Start with null handles: if a later call fails, `Drop` destroys whatever
        // was created so far (destroying a null handle is a no-op).
        let mut pipeline = Self {
            device: device.clone(),
            layout: vk::PipelineLayout::null(),
            handle: vk::Pipeline::null(),
            push_constant_stages: interface::push_constant_stages(spec.interface),
            reads_frame_set: spec.set_layouts.len() > pack::FRAME_SET as usize,
        };
        let push_ranges = interface::push_constant_ranges(spec.interface);
        let layout_info = vk::PipelineLayoutCreateInfo::default()
            .set_layouts(spec.set_layouts)
            .push_constant_ranges(&push_ranges);
        // SAFETY: the device is alive and the create info with its arrays outlives the call.
        // The set layouts are alive; there are at most two, below the four sets
        // (`maxBoundDescriptorSets`) every device supports.
        pipeline.layout = unsafe { device.create_pipeline_layout(&layout_info, None)? };
        pipeline.handle =
            pipeline.create_graphics(render_pass, spec, &vertex, fragment.as_ref())?;
        // The shader modules are dropped here; a built pipeline no longer needs them.
        Ok(pipeline)
    }

    /// The raw pipeline handle.
    pub fn handle(&self) -> vk::Pipeline {
        self.handle
    }

    /// The pipeline layout, needed to push constants.
    pub fn layout(&self) -> vk::PipelineLayout {
        self.layout
    }

    /// The stage flags every push to this layout must name: those of its only range.
    pub fn push_constant_stages(&self) -> vk::ShaderStageFlags {
        self.push_constant_stages
    }

    /// Whether the layout has set 1, the engine inputs of a pack stage.
    pub fn reads_frame_set(&self) -> bool {
        self.reads_frame_set
    }

    /// Builds the pipeline object from the two shader stages.
    fn create_graphics(
        &self,
        render_pass: &RenderPass,
        spec: &Spec,
        vertex: &ShaderModule,
        fragment: Option<&ShaderModule>,
    ) -> Result<vk::Pipeline, RenderError> {
        let mut stages = vec![stage_info(vk::ShaderStageFlags::VERTEX, vertex)];
        stages
            .extend(fragment.map(|fragment| stage_info(vk::ShaderStageFlags::FRAGMENT, fragment)));
        let bindings = interface::vertex_bindings(spec.interface);
        let attributes = interface::vertex_attributes(spec.interface);
        let vertex_input = vk::PipelineVertexInputStateCreateInfo::default()
            .vertex_binding_descriptions(&bindings)
            .vertex_attribute_descriptions(&attributes);
        let input_assembly = vk::PipelineInputAssemblyStateCreateInfo::default()
            .topology(vk::PrimitiveTopology::TRIANGLE_LIST);
        // Only the counts are fixed; the rectangles are set per frame (dynamic state).
        let viewport = vk::PipelineViewportStateCreateInfo::default()
            .viewport_count(1)
            .scissor_count(1);
        let dynamic_states = [vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR];
        let dynamic = vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dynamic_states);
        let rasterization = rasterization_state(spec.cull_mode);
        let multisample = vk::PipelineMultisampleStateCreateInfo::default()
            .rasterization_samples(vk::SampleCountFlags::TYPE_1);
        let blend_attachments: Vec<_> = spec.blend.into_iter().collect();
        let blend =
            vk::PipelineColorBlendStateCreateInfo::default().attachments(&blend_attachments);

        let create_info = vk::GraphicsPipelineCreateInfo::default()
            .stages(&stages)
            .vertex_input_state(&vertex_input)
            .input_assembly_state(&input_assembly)
            .viewport_state(&viewport)
            .rasterization_state(&rasterization)
            .multisample_state(&multisample)
            .depth_stencil_state(&spec.depth)
            .color_blend_state(&blend)
            .dynamic_state(&dynamic)
            .layout(self.layout)
            .render_pass(render_pass.handle())
            .subpass(0);

        // SAFETY: every handle belongs to this device and is alive, and all state
        // structs and arrays referenced by `create_info` outlive the call. Blending is
        // enabled only if the caller checked that the color format supports it.
        let created = unsafe {
            self.device
                .create_graphics_pipelines(vk::PipelineCache::null(), &[create_info], None)
        };
        // On failure ash returns the partial list; with a single pipeline it holds only null.
        let pipelines = created.map_err(|(_, error)| RenderError::from(error))?;
        pipelines
            .first()
            .copied()
            .ok_or(RenderError::Unsupported("the driver returned no pipeline"))
    }
}

impl Drop for Pipeline {
    fn drop(&mut self) {
        // SAFETY: the renderer waits for the device to go idle before dropping this,
        // so no command buffer still uses the pipeline. Null handles are ignored.
        unsafe {
            self.device.destroy_pipeline(self.handle, None);
            self.device.destroy_pipeline_layout(self.layout, None);
        }
    }
}

/// Whether color attachments of `format` can be blended on this GPU.
///
/// Vulkan 1.0 requires it for the common 8-bit formats (`B8G8R8A8_UNORM` among them),
/// but a surface may offer another format first; enabling blending without this
/// feature would make the pipeline or its draws invalid. See [`can_blend`].
pub fn supports_blending(context: &Context, gpu: &Gpu, format: vk::Format) -> bool {
    // SAFETY: the physical device was enumerated from this live instance.
    let properties = unsafe {
        context
            .instance()
            .get_physical_device_format_properties(gpu.physical(), format)
    };
    can_blend(properties)
}

/// Whether a swapchain image with these format properties can be blended into.
///
/// Only optimal tiling counts. Pipeline creation looks at the potential features (both
/// tilings together), but every draw with blending enabled needs the feature on the
/// image view it renders to (VUID-vkCmdDraw-blendEnable-04727), and swapchain images
/// use optimal tiling. Optimal alone satisfies both rules.
fn can_blend(properties: vk::FormatProperties) -> bool {
    properties
        .optimal_tiling_features
        .contains(vk::FormatFeatureFlags::COLOR_ATTACHMENT_BLEND)
}

/// Filled triangles culled by `cull_mode`, no depth bias.
fn rasterization_state(
    cull_mode: vk::CullModeFlags,
) -> vk::PipelineRasterizationStateCreateInfo<'static> {
    vk::PipelineRasterizationStateCreateInfo::default()
        .polygon_mode(vk::PolygonMode::FILL)
        .cull_mode(cull_mode)
        // The mesher winds faces counter-clockwise seen from outside (right-handed,
        // Y up). The camera matrix flips Y for Vulkan clip space, so the image is
        // upright, and the winding a viewer sees on screen stays counter-clockwise.
        // Vulkan defines the facing with framebuffer Y pointing down (the minus sign in
        // the spec's area formula), so on-screen counter-clockwise is COUNTER_CLOCKWISE.
        // Checked visually: with CLOCKWISE the far inside faces of the chunk show.
        // Without culling (the overlay) the facing does not matter.
        .front_face(vk::FrontFace::COUNTER_CLOCKWISE)
        .line_width(1.0)
}

/// Nearer fragments win, and write their depth: LESS against a buffer cleared to 1 with
/// standard depth, GREATER against a buffer cleared to 0 with reversed depth
/// (`DepthMode::far_depth`). A fragment at exactly the stored depth loses in both modes.
fn depth_tested(mode: DepthMode) -> vk::PipelineDepthStencilStateCreateInfo<'static> {
    vk::PipelineDepthStencilStateCreateInfo::default()
        .depth_test_enable(true)
        .depth_write_enable(true)
        .depth_compare_op(nearer(mode))
}

/// The common state of the chunk and water pipelines, built-in or from a pack.
fn mesh_spec<'a>(
    kind: MeshKind,
    interface: &'static PipelineInterface,
    set_layouts: &'a [vk::DescriptorSetLayout],
    depth_mode: DepthMode,
    blending_supported: bool,
) -> Spec<'a> {
    match kind {
        MeshKind::Opaque => Spec {
            interface,
            set_layouts,
            cull_mode: vk::CullModeFlags::BACK,
            depth: depth_tested(depth_mode),
            blend: Some(opaque()),
        },
        MeshKind::Water => Spec {
            interface,
            set_layouts,
            cull_mode: vk::CullModeFlags::NONE,
            depth: depth_tested_read_only(depth_mode),
            blend: Some(blend_if(blending_supported)),
        },
    }
}

/// Passes only where the depth buffer still holds the far plane of `mode` (the clear value),
/// for a triangle drawn at exactly that depth, and never writes: `GREATER_OR_EQUAL` against 0
/// with reversed depth, `LESS_OR_EQUAL` against 1 with standard depth.
fn depth_at_far_plane(mode: DepthMode) -> vk::PipelineDepthStencilStateCreateInfo<'static> {
    let compare = match mode {
        DepthMode::Standard => vk::CompareOp::LESS_OR_EQUAL,
        DepthMode::Reversed => vk::CompareOp::GREATER_OR_EQUAL,
    };
    depth_tested_read_only(mode).depth_compare_op(compare)
}

/// Nearer fragments pass as in [`depth_tested`], but leave the depth buffer alone: water behind
/// terrain is hidden, and the water surfaces blended over each other do not hide one another.
fn depth_tested_read_only(mode: DepthMode) -> vk::PipelineDepthStencilStateCreateInfo<'static> {
    depth_tested(mode).depth_write_enable(false)
}

/// The compare op that passes a fragment nearer than the stored depth under `mode`.
fn nearer(mode: DepthMode) -> vk::CompareOp {
    match mode {
        DepthMode::Standard => vk::CompareOp::LESS,
        DepthMode::Reversed => vk::CompareOp::GREATER,
    }
}

/// Drawn over everything: no depth test and no depth write. The render pass still has a
/// depth attachment; the pipeline simply leaves it alone.
fn depth_ignored() -> vk::PipelineDepthStencilStateCreateInfo<'static> {
    vk::PipelineDepthStencilStateCreateInfo::default()
        .depth_test_enable(false)
        .depth_write_enable(false)
}

/// The fragment color replaces the image color.
fn opaque() -> vk::PipelineColorBlendAttachmentState {
    vk::PipelineColorBlendAttachmentState::default().color_write_mask(vk::ColorComponentFlags::RGBA)
}

/// [`alpha_blended`] if the swapchain format can blend, else [`opaque`] (alpha is then ignored).
fn blend_if(blending_supported: bool) -> vk::PipelineColorBlendAttachmentState {
    if blending_supported {
        alpha_blended()
    } else {
        opaque()
    }
}

/// Non-premultiplied "over": `color = src * src_alpha + dst * (1 - src_alpha)` and
/// `alpha = src_alpha + dst_alpha * (1 - src_alpha)`.
///
/// The alpha equation is Porter-Duff "over" for coverage: the image starts opaque (the
/// sky is cleared with alpha 1), and `a + 1 * (1 - a)` keeps it exactly 1, which is what
/// the opaque window composition expects. Taking `src_alpha` for the destination alpha
/// instead would leave a translucent value in the image wherever the overlay is.
fn alpha_blended() -> vk::PipelineColorBlendAttachmentState {
    vk::PipelineColorBlendAttachmentState::default()
        .blend_enable(true)
        .src_color_blend_factor(vk::BlendFactor::SRC_ALPHA)
        .dst_color_blend_factor(vk::BlendFactor::ONE_MINUS_SRC_ALPHA)
        .color_blend_op(vk::BlendOp::ADD)
        .src_alpha_blend_factor(vk::BlendFactor::ONE)
        .dst_alpha_blend_factor(vk::BlendFactor::ONE_MINUS_SRC_ALPHA)
        .alpha_blend_op(vk::BlendOp::ADD)
        .color_write_mask(vk::ColorComponentFlags::RGBA)
}

/// Adds the fragment colour to the image (`ONE, ONE`) and keeps the image alpha.
fn additive() -> vk::PipelineColorBlendAttachmentState {
    vk::PipelineColorBlendAttachmentState::default()
        .blend_enable(true)
        .src_color_blend_factor(vk::BlendFactor::ONE)
        .dst_color_blend_factor(vk::BlendFactor::ONE)
        .color_blend_op(vk::BlendOp::ADD)
        .src_alpha_blend_factor(vk::BlendFactor::ZERO)
        .dst_alpha_blend_factor(vk::BlendFactor::ONE)
        .alpha_blend_op(vk::BlendOp::ADD)
        .color_write_mask(vk::ColorComponentFlags::RGBA)
}

fn stage_info(
    stage: vk::ShaderStageFlags,
    module: &ShaderModule,
) -> vk::PipelineShaderStageCreateInfo<'static> {
    vk::PipelineShaderStageCreateInfo::default()
        .stage(stage)
        .module(module.handle)
        .name(ENTRY_POINT)
}

/// A compiled shader stage. Lives only while pipelines are being built.
struct ShaderModule {
    device: ash::Device,
    handle: vk::ShaderModule,
}

impl ShaderModule {
    /// Creates a shader module from SPIR-V words.
    fn new(device: &ash::Device, code: &[u32]) -> Result<Self, RenderError> {
        let create_info = vk::ShaderModuleCreateInfo::default().code(code);
        // SAFETY: the device is alive, and `code` is SPIR-V produced and validated by naga.
        // Vulkan also requires that the module uses only capabilities the device has
        // enabled, and the pipeline built from it requires that its interface matches
        // the pipeline layout and vertex input. Both hold because `shader::load_pipeline_shaders`
        // admits only core capabilities (push constants are the one optional naga
        // capability, and they are core Vulkan 1.0) AND checks the interface against the
        // pipeline's own description in `crate::interface`, the same one its layout's
        // push-constant range, its descriptor set layout and its vertex input state are
        // built from: only the descriptor resources it lists, of their kind, in their
        // stage, storage buffers read-only (naga decorates them NonWritable, so the vertex
        // stage needs no `vertexPipelineStoresAndAtomics`; their storage class needs
        // `VK_KHR_storage_buffer_storage_class`, which `Gpu::new` requires and enables);
        // push constants only in the described stages and within the range,
        // only the vertex attributes the pipeline feeds with their exact types, and
        // fragment inputs that the vertex stage writes. Do not widen either without
        // changing the device features or the pipeline.
        let handle = unsafe { device.create_shader_module(&create_info, None)? };
        Ok(Self {
            device: device.clone(),
            handle,
        })
    }
}

impl Drop for ShaderModule {
    fn drop(&mut self) {
        // SAFETY: a shader module is only read while a pipeline is created from it, and
        // that call has returned by the time the module is dropped. Pipelines built from
        // it stay valid, so no GPU work depends on the module.
        unsafe { self.device.destroy_shader_module(self.handle, None) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn properties(
        optimal: vk::FormatFeatureFlags,
        linear: vk::FormatFeatureFlags,
    ) -> vk::FormatProperties {
        vk::FormatProperties {
            linear_tiling_features: linear,
            optimal_tiling_features: optimal,
            buffer_features: vk::FormatFeatureFlags::empty(),
        }
    }

    #[test]
    fn blending_needs_the_feature_with_optimal_tiling() {
        let blend = vk::FormatFeatureFlags::COLOR_ATTACHMENT_BLEND;
        let none = vk::FormatFeatureFlags::empty();
        assert!(can_blend(properties(blend, none)));
        assert!(can_blend(properties(blend, blend)));
        assert!(!can_blend(properties(none, none)));
    }

    #[test]
    fn blending_only_with_linear_tiling_falls_back_to_opaque() {
        let blend = vk::FormatFeatureFlags::COLOR_ATTACHMENT_BLEND;
        let only_attachment = vk::FormatFeatureFlags::COLOR_ATTACHMENT;
        assert!(!can_blend(properties(only_attachment, blend)));
    }

    #[test]
    fn overlay_color_is_blended_by_source_alpha() {
        let blend = alpha_blended();
        assert_eq!(blend.blend_enable, vk::TRUE);
        assert_eq!(blend.src_color_blend_factor, vk::BlendFactor::SRC_ALPHA);
        assert_eq!(
            blend.dst_color_blend_factor,
            vk::BlendFactor::ONE_MINUS_SRC_ALPHA
        );
        assert_eq!(blend.color_blend_op, vk::BlendOp::ADD);
    }

    #[test]
    fn overlay_keeps_the_image_alpha_opaque() {
        let blend = alpha_blended();
        assert_eq!(blend.src_alpha_blend_factor, vk::BlendFactor::ONE);
        assert_eq!(
            blend.dst_alpha_blend_factor,
            vk::BlendFactor::ONE_MINUS_SRC_ALPHA
        );
    }

    #[test]
    fn opaque_writes_all_channels_without_blending() {
        let blend = opaque();
        assert_eq!(blend.blend_enable, vk::FALSE);
        assert_eq!(blend.color_write_mask, vk::ColorComponentFlags::RGBA);
        assert_eq!(
            alpha_blended().color_write_mask,
            vk::ColorComponentFlags::RGBA
        );
    }

    #[test]
    fn the_overlay_does_not_touch_the_depth_buffer() {
        let depth = depth_ignored();
        assert_eq!(depth.depth_test_enable, vk::FALSE);
        assert_eq!(depth.depth_write_enable, vk::FALSE);
        assert_eq!(depth.stencil_test_enable, vk::FALSE);
        assert_eq!(
            depth_tested(DepthMode::Standard).depth_test_enable,
            vk::TRUE
        );
    }

    #[test]
    fn chunks_test_depth_towards_the_near_plane_of_each_mode() {
        let standard = depth_tested(DepthMode::Standard);
        assert_eq!(standard.depth_compare_op, vk::CompareOp::LESS);
        assert_eq!(standard.depth_write_enable, vk::TRUE);
        let reversed = depth_tested(DepthMode::Reversed);
        assert_eq!(reversed.depth_compare_op, vk::CompareOp::GREATER);
        assert_eq!(reversed.depth_write_enable, vk::TRUE);
        for mode in [DepthMode::Standard, DepthMode::Reversed] {
            let water = depth_tested_read_only(mode);
            assert_eq!(water.depth_test_enable, vk::TRUE);
            assert_eq!(water.depth_write_enable, vk::FALSE);
            assert_eq!(water.depth_compare_op, nearer(mode));
        }
        // The clear value is the far plane, which every nearer fragment passes against.
        assert!(0.5 < DepthMode::Standard.far_depth());
        assert!(0.5 > DepthMode::Reversed.far_depth());
    }

    #[test]
    fn the_sky_passes_only_on_the_far_plane_and_writes_no_depth() {
        let standard = depth_at_far_plane(DepthMode::Standard);
        assert_eq!(standard.depth_compare_op, vk::CompareOp::LESS_OR_EQUAL);
        let reversed = depth_at_far_plane(DepthMode::Reversed);
        assert_eq!(reversed.depth_compare_op, vk::CompareOp::GREATER_OR_EQUAL);
        assert_eq!(reversed.depth_write_enable, vk::FALSE);
        assert_eq!(reversed.depth_test_enable, vk::TRUE);
    }

    #[test]
    fn additive_quads_add_their_colour_and_keep_the_alpha() {
        let blend = additive();
        assert_eq!(blend.src_color_blend_factor, vk::BlendFactor::ONE);
        assert_eq!(blend.dst_color_blend_factor, vk::BlendFactor::ONE);
        assert_eq!(blend.src_alpha_blend_factor, vk::BlendFactor::ZERO);
        assert_eq!(blend.dst_alpha_blend_factor, vk::BlendFactor::ONE);
    }
}
