//! The Vulkan objects of the active shader pack (decision 0021): its pipelines, the extra
//! render passes, set 1, the shadow map and, with post passes, the screen-sized targets.
//!
//! Nothing here exists without a pack: the frame is then exactly the built-in one. All targets
//! are shared by both frames in flight; the render passes' dependencies order each frame's
//! writes after the previous frame's reads (`render_pass.rs`).

use ash::vk;

use super::context::Context;
use super::depth;
use super::frame_sets::{FrameSets, SetViews};
use super::gpu::Gpu;
use super::image::GpuImage;
use super::one_time::OneTimeCommands;
use super::pipeline::{MeshKind, Pipeline};
use super::render_pass::{ColorTarget, RenderPass, SHADOW_FORMAT};
use super::swapchain::Swapchain;
use crate::interface::pack::MAX_POST_PASSES;
use crate::pack_plan::{Capabilities, PackPlan};
use crate::{DepthMode, RenderError, ShaderSources};

/// Ping-pong images a post chain needs at most: pass `i` reads what pass `i - 1` wrote.
const PING_PONG_IMAGES: usize = 2;

/// The shadow map's side without a shadow stage: one texel at 1.0, "all lit".
const LIT_MAP_SIDE: u32 = 1;

/// The depth the shadow map is cleared to: the far end, so every comparison passes (lit).
const SHADOW_CLEAR_DEPTH: f32 = 1.0;

/// What the device allows a pack, tested once at startup.
#[derive(Clone, Copy, Debug)]
pub struct PackSupport {
    /// The effects' needs and the stages the window format allows.
    pub capabilities: Capabilities,
    /// The comparison filter of the shadow map: `LINEAR` where its format filters linearly.
    pub shadow_filter: vk::Filter,
}

impl PackSupport {
    /// Tests the device for windows of `format` with depth of `depth_format`.
    pub fn new(
        context: &Context,
        gpu: &Gpu,
        format: vk::Format,
        depth_format: vk::Format,
        blending: bool,
    ) -> Self {
        let features = |format| {
            // SAFETY: the physical device was enumerated from this live instance.
            unsafe {
                context
                    .instance()
                    .get_physical_device_format_properties(gpu.physical(), format)
            }
            .optimal_tiling_features
        };
        let post_target = vk::FormatFeatureFlags::COLOR_ATTACHMENT
            | vk::FormatFeatureFlags::SAMPLED_IMAGE
            | vk::FormatFeatureFlags::SAMPLED_IMAGE_FILTER_LINEAR;
        let linear_shadow =
            features(SHADOW_FORMAT).contains(vk::FormatFeatureFlags::SAMPLED_IMAGE_FILTER_LINEAR);
        Self {
            capabilities: Capabilities {
                scene_depth: depth::can_sample(context, gpu, depth_format),
                post: features(format).contains(post_target),
                blending,
            },
            shadow_filter: if linear_shadow {
                vk::Filter::LINEAR
            } else {
                vk::Filter::NEAREST
            },
        }
    }
}

/// What a pack's pipelines are built against.
pub struct PackContext<'a> {
    pub gpu: &'a Gpu,
    /// The main render pass every main-pass pipeline is built for.
    pub main_pass: &'a RenderPass,
    /// The chunk set's layout, set 0 of every pack pipeline.
    pub chunk_layout: vk::DescriptorSetLayout,
    pub depth_mode: DepthMode,
    pub support: PackSupport,
    /// The overlay shaders, for the overlay pipeline of the last post pass.
    pub shaders: &'a ShaderSources,
}

/// The pipelines of a pack; `None` keeps the built-in path.
struct PackPipelines {
    shadow: Option<Pipeline>,
    chunk: Option<Pipeline>,
    water: Option<Pipeline>,
    sky: Option<Pipeline>,
    /// The additive pipeline and its instance count.
    additive: Option<(Pipeline, u32)>,
    post: Vec<Pipeline>,
    /// The overlay, built for the post pass, drawn in the last one.
    post_overlay: Option<Pipeline>,
}

/// The passes only post passes need.
struct PostPasses {
    /// The main pass into the scene image.
    scene: RenderPass,
    /// A post pass into a ping-pong image.
    to_image: RenderPass,
    /// The last post pass, into the swapchain image.
    to_present: RenderPass,
}

/// The shadow map with its framebuffer.
struct ShadowMap {
    device: ash::Device,
    framebuffer: vk::Framebuffer,
    image: GpuImage,
    side: u32,
}

impl Drop for ShadowMap {
    fn drop(&mut self) {
        // SAFETY: the owner drops this after the device went idle; the framebuffer goes before
        // the image it points at (a field, dropped after this body).
        unsafe { self.device.destroy_framebuffer(self.framebuffer, None) };
    }
}

/// The screen-sized targets of the post chain, rebuilt with the swapchain.
struct ScreenTargets {
    device: ash::Device,
    /// The scene image with the depth buffer, for the main pass.
    scene_framebuffer: vk::Framebuffer,
    /// One per ping-pong image.
    ping_framebuffers: Vec<vk::Framebuffer>,
    /// One per swapchain image, for the last post pass.
    present_framebuffers: Vec<vk::Framebuffer>,
    scene: GpuImage,
    ping: Vec<GpuImage>,
}

impl Drop for ScreenTargets {
    fn drop(&mut self) {
        // SAFETY: the owner drops this after the device went idle; the framebuffers go before
        // the images (fields, dropped after this body). Null handles are ignored.
        unsafe {
            let framebuffers = std::iter::once(self.scene_framebuffer)
                .chain(self.ping_framebuffers.drain(..))
                .chain(self.present_framebuffers.drain(..));
            for framebuffer in framebuffers {
                self.device.destroy_framebuffer(framebuffer, None);
            }
        }
    }
}

/// Everything the active pack added to the frame. Field order is drop order: pipelines, the
/// targets and sets they use, the shadow map, then the render passes.
pub struct PackState {
    pipelines: PackPipelines,
    targets: Option<ScreenTargets>,
    frame_sets: FrameSets,
    shadow_map: ShadowMap,
    post_passes: Option<PostPasses>,
    shadow_pass: RenderPass,
    /// The shadow map's width in blocks.
    shadow_distance: f32,
    /// A post pass samples the depth buffer.
    reads_depth: bool,
}

impl PackState {
    /// Builds the pack of `plan`. Its screen targets are made by [`Self::resize`], which the
    /// caller runs next with the current swapchain.
    pub fn new(context: &PackContext<'_>, plan: &PackPlan) -> Result<Self, RenderError> {
        let gpu = context.gpu;
        let device = gpu.device();
        let format = context.main_pass.format();
        let shadow_pass = RenderPass::shadow(device)?;
        let post_passes = if plan.post.is_empty() {
            None
        } else {
            Some(PostPasses {
                scene: RenderPass::main(
                    device,
                    format,
                    context.main_pass.depth_format(),
                    ColorTarget::Sampled,
                )?,
                to_image: RenderPass::post(device, format, ColorTarget::Sampled)?,
                to_present: RenderPass::post(device, format, ColorTarget::Present)?,
            })
        };
        let side = if plan.shadow.is_some() {
            plan.shadow_resolution
        } else {
            LIT_MAP_SIDE
        };
        let shadow_map = ShadowMap::new(gpu, &shadow_pass, side)?;
        if plan.shadow.is_none() {
            shadow_map.clear_once(gpu, &shadow_pass)?;
        }
        let frame_sets = FrameSets::new(gpu, plan.post.len(), context.support.shadow_filter)?;
        let layouts = [context.chunk_layout, frame_sets.layout()];
        let pipelines =
            PackPipelines::new(context, plan, &layouts, &shadow_pass, post_passes.as_ref())?;
        Ok(Self {
            pipelines,
            targets: None,
            frame_sets,
            shadow_map,
            post_passes,
            shadow_pass,
            shadow_distance: plan.shadow_distance,
            reads_depth: plan.reads_scene_depth(),
        })
    }

    /// Rebuilds the screen-sized targets for `swapchain` (none without post passes).
    ///
    /// # Safety
    /// The device must be idle: the old targets are destroyed.
    pub unsafe fn resize(
        &mut self,
        gpu: &Gpu,
        swapchain: Option<&Swapchain>,
    ) -> Result<(), RenderError> {
        self.targets = None;
        let (Some(passes), Some(swapchain)) = (&self.post_passes, swapchain) else {
            return Ok(());
        };
        let ping_count = (self.pipelines.post.len() - 1).min(PING_PONG_IMAGES);
        self.targets = Some(ScreenTargets::new(gpu, swapchain, passes, ping_count)?);
        Ok(())
    }

    /// Points set 1 at the current images.
    ///
    /// # Safety
    /// As [`FrameSets::point_at`]: no command buffer may use the sets (the device is idle).
    /// `block_textures` and `block_sampler` are the chunk set's, alive while bound;
    /// `swapchain` is the one [`Self::resize`] last saw.
    pub unsafe fn point_sets(
        &self,
        block_textures: vk::ImageView,
        block_sampler: vk::Sampler,
        swapchain: Option<&Swapchain>,
    ) {
        let previous: Vec<vk::ImageView> = match &self.targets {
            Some(targets) => (0..self.pipelines.post.len())
                .map(|pass| targets.previous(pass))
                .collect(),
            None => Vec::new(),
        };
        let scene_depth = swapchain
            .filter(|_| self.reads_depth)
            .and_then(|swapchain| swapchain.depth().sample_view());
        let views = SetViews {
            shadow_map: self.shadow_map.image.view(),
            block_textures,
            block_sampler,
            scene_color: self.targets.as_ref().map(|targets| targets.scene.view()),
            previous: &previous,
            scene_depth,
        };
        // SAFETY: forwarded from the caller. The shadow map and the targets live in `self`,
        // in the layouts their passes leave them in; the depth view belongs to the swapchain.
        unsafe { self.frame_sets.point_at(&views) };
    }

    /// Whether the depth buffer must be sampleable for this pack.
    pub fn reads_depth(&self) -> bool {
        self.reads_depth
    }

    /// The set-1 sets and `Frame` buffers.
    pub fn frame_sets(&self) -> &FrameSets {
        &self.frame_sets
    }

    /// The set-1 sets and `Frame` buffers, to write a frame's block.
    pub fn frame_sets_mut(&mut self) -> &mut FrameSets {
        &mut self.frame_sets
    }

    /// The shadow pipeline, its pass, its framebuffer, the map's side in texels and the width
    /// it covers in blocks; `None` without a shadow stage.
    pub fn shadow(&self) -> Option<ShadowPass<'_>> {
        self.pipelines.shadow.as_ref().map(|pipeline| ShadowPass {
            pipeline,
            render_pass: &self.shadow_pass,
            framebuffer: self.shadow_map.framebuffer,
            side: self.shadow_map.side,
            distance: self.shadow_distance,
        })
    }

    /// The pack's chunk pipeline, if it replaces the built-in one.
    pub fn chunk(&self) -> Option<&Pipeline> {
        self.pipelines.chunk.as_ref()
    }

    /// The pack's water pipeline, if it replaces the built-in one.
    pub fn water(&self) -> Option<&Pipeline> {
        self.pipelines.water.as_ref()
    }

    /// The sky pipeline, if the pack has one.
    pub fn sky(&self) -> Option<&Pipeline> {
        self.pipelines.sky.as_ref()
    }

    /// The additive pipeline and its instance count, if the pack has one.
    pub fn additive(&self) -> Option<(&Pipeline, u32)> {
        self.pipelines
            .additive
            .as_ref()
            .map(|(pipeline, instances)| (pipeline, *instances))
    }

    /// The post chain for swapchain image `image_index`, if the pack has post passes and its
    /// targets exist.
    pub fn post_chain(&self, image_index: u32) -> Option<PostChain<'_>> {
        let (passes, targets) = (self.post_passes.as_ref()?, self.targets.as_ref()?);
        Some(PostChain {
            scene: (&passes.scene, targets.scene_framebuffer),
            pipelines: &self.pipelines.post,
            overlay: self.pipelines.post_overlay.as_ref()?,
            to_image: &passes.to_image,
            to_present: &passes.to_present,
            ping_framebuffers: &targets.ping_framebuffers,
            // Indexing is safe: one framebuffer per swapchain image, and the driver only
            // returns indices below the image count.
            present_framebuffer: targets.present_framebuffers[image_index as usize],
        })
    }
}

/// The shadow pass of a frame.
pub struct ShadowPass<'a> {
    pub pipeline: &'a Pipeline,
    pub render_pass: &'a RenderPass,
    pub framebuffer: vk::Framebuffer,
    /// The map's side in texels.
    pub side: u32,
    /// The width the map covers in blocks.
    pub distance: f32,
}

/// The post chain of a frame.
pub struct PostChain<'a> {
    /// The main pass into the scene image, and its framebuffer.
    pub scene: (&'a RenderPass, vk::Framebuffer),
    /// The post pipelines in order.
    pub pipelines: &'a [Pipeline],
    /// The overlay pipeline for the last post pass.
    pub overlay: &'a Pipeline,
    pub to_image: &'a RenderPass,
    pub to_present: &'a RenderPass,
    ping_framebuffers: &'a [vk::Framebuffer],
    present_framebuffer: vk::Framebuffer,
}

impl PostChain<'_> {
    /// The render pass and framebuffer post pass `pass` writes: the next ping-pong image, or
    /// the swapchain image for the last pass.
    pub fn output(&self, pass: usize) -> (&RenderPass, vk::Framebuffer) {
        if pass + 1 == self.pipelines.len() {
            (self.to_present, self.present_framebuffer)
        } else {
            (
                self.to_image,
                self.ping_framebuffers[pass % PING_PONG_IMAGES],
            )
        }
    }
}

impl PackPipelines {
    /// Builds every pipeline of `plan`; `layouts` are the chunk set's and set 1's.
    fn new(
        context: &PackContext<'_>,
        plan: &PackPlan,
        layouts: &[vk::DescriptorSetLayout; 2],
        shadow_pass: &RenderPass,
        post_passes: Option<&PostPasses>,
    ) -> Result<Self, RenderError> {
        let device = context.gpu.device();
        let main = context.main_pass;
        let mode = context.depth_mode;
        let blending = context.support.capabilities.blending;
        let mesh =
            |code, kind| Pipeline::pack_mesh(device, main, code, kind, layouts, mode, blending);
        let mut pipelines = Self {
            shadow: plan
                .shadow
                .as_ref()
                .map(|code| Pipeline::shadow(device, shadow_pass, code, layouts))
                .transpose()?,
            chunk: plan
                .chunk
                .as_ref()
                .map(|code| mesh(code, MeshKind::Opaque))
                .transpose()?,
            water: plan
                .water
                .as_ref()
                .map(|code| mesh(code, MeshKind::Water))
                .transpose()?,
            sky: plan
                .sky
                .as_ref()
                .map(|code| Pipeline::sky(device, main, code, layouts, mode))
                .transpose()?,
            additive: plan
                .additive
                .as_ref()
                .map(|(code, instances)| {
                    Pipeline::additive(device, main, code, layouts, mode).map(|p| (p, *instances))
                })
                .transpose()?,
            post: Vec::with_capacity(MAX_POST_PASSES),
            post_overlay: None,
        };
        if let Some(passes) = post_passes {
            for pass in &plan.post {
                let pipeline = Pipeline::post(device, &passes.to_image, &pass.shaders, layouts)?;
                pipelines.post.push(pipeline);
            }
            pipelines.post_overlay = Some(Pipeline::overlay(
                device,
                &passes.to_image,
                context.shaders,
                blending,
            )?);
        }
        Ok(pipelines)
    }
}

impl ShadowMap {
    /// A [`SHADOW_FORMAT`] map of `side` texels with its framebuffer for `shadow_pass`.
    fn new(gpu: &Gpu, shadow_pass: &RenderPass, side: u32) -> Result<Self, RenderError> {
        let extent = vk::Extent2D {
            width: side,
            height: side,
        };
        let usage = vk::ImageUsageFlags::DEPTH_STENCIL_ATTACHMENT | vk::ImageUsageFlags::SAMPLED;
        let image = GpuImage::new(
            gpu,
            SHADOW_FORMAT,
            extent,
            usage,
            vk::ImageAspectFlags::DEPTH,
        )?;
        let framebuffer = create_framebuffer(gpu.device(), shadow_pass, &[image.view()], extent)?;
        Ok(Self {
            device: gpu.device().clone(),
            framebuffer,
            image,
            side,
        })
    }

    /// Runs the shadow pass once without draws: the map is cleared to the far end ("all lit")
    /// and left in the shader-read layout, for a pack without a shadow stage.
    fn clear_once(&self, gpu: &Gpu, shadow_pass: &RenderPass) -> Result<(), RenderError> {
        let commands = OneTimeCommands::begin(gpu)?;
        let clear = [shadow_clear_value()];
        let pass_info = vk::RenderPassBeginInfo::default()
            .render_pass(shadow_pass.handle())
            .framebuffer(self.framebuffer)
            .render_area(full_area(self.side, self.side))
            .clear_values(&clear);
        let device = gpu.device();
        // SAFETY: the command buffer is recording, outside a render pass; the framebuffer was
        // built for this pass and covers the render area.
        unsafe {
            device.cmd_begin_render_pass(
                commands.command_buffer(),
                &pass_info,
                vk::SubpassContents::INLINE,
            );
            device.cmd_end_render_pass(commands.command_buffer());
        }
        commands.submit_and_wait(())
    }
}

/// The shadow map's clear value.
pub fn shadow_clear_value() -> vk::ClearValue {
    vk::ClearValue {
        depth_stencil: vk::ClearDepthStencilValue {
            depth: SHADOW_CLEAR_DEPTH,
            stencil: 0,
        },
    }
}

/// The whole of a `width` by `height` image.
pub fn full_area(width: u32, height: u32) -> vk::Rect2D {
    vk::Rect2D {
        offset: vk::Offset2D { x: 0, y: 0 },
        extent: vk::Extent2D { width, height },
    }
}

impl ScreenTargets {
    /// The scene image, `ping_count` ping-pong images and every framebuffer of the post
    /// chain for `swapchain`.
    fn new(
        gpu: &Gpu,
        swapchain: &Swapchain,
        passes: &PostPasses,
        ping_count: usize,
    ) -> Result<Self, RenderError> {
        let device = gpu.device();
        let extent = swapchain.extent();
        let format = passes.scene.format().format;
        let color = || {
            let usage = vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::SAMPLED;
            GpuImage::new(gpu, format, extent, usage, vk::ImageAspectFlags::COLOR)
        };
        // Null and empty until created: `Drop` destroys whatever exists if a step fails.
        let mut targets = Self {
            device: device.clone(),
            scene_framebuffer: vk::Framebuffer::null(),
            ping_framebuffers: Vec::new(),
            present_framebuffers: Vec::new(),
            scene: color()?,
            ping: (0..ping_count).map(|_| color()).collect::<Result<_, _>>()?,
        };
        let depth = swapchain.depth().view();
        targets.scene_framebuffer = create_framebuffer(
            device,
            &passes.scene,
            &[targets.scene.view(), depth],
            extent,
        )?;
        for index in 0..ping_count {
            let view = targets.ping[index].view();
            let framebuffer = create_framebuffer(device, &passes.to_image, &[view], extent)?;
            targets.ping_framebuffers.push(framebuffer);
        }
        for &view in swapchain.views() {
            let framebuffer = create_framebuffer(device, &passes.to_present, &[view], extent)?;
            targets.present_framebuffers.push(framebuffer);
        }
        Ok(targets)
    }

    /// The image post pass `pass` reads as `previous`: the scene for the first, then the
    /// ping-pong image the pass before wrote.
    fn previous(&self, pass: usize) -> vk::ImageView {
        match pass.checked_sub(1) {
            None => self.scene.view(),
            Some(before) => self.ping[before % PING_PONG_IMAGES].view(),
        }
    }
}

/// A framebuffer of `attachments` (in the pass's order) for `render_pass`, `extent` in size.
fn create_framebuffer(
    device: &ash::Device,
    render_pass: &RenderPass,
    attachments: &[vk::ImageView],
    extent: vk::Extent2D,
) -> Result<vk::Framebuffer, RenderError> {
    let info = vk::FramebufferCreateInfo::default()
        .render_pass(render_pass.handle())
        .attachments(attachments)
        .width(extent.width)
        .height(extent.height)
        .layers(1);
    // SAFETY: the pass and the views are alive; the views have the pass's formats, one sample,
    // one level and one layer, and at least `extent` in size.
    Ok(unsafe { device.create_framebuffer(&info, None)? })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shadow_map_is_cleared_to_lit() {
        // SAFETY: the union was written as `depth_stencil` just now.
        let depth = unsafe { shadow_clear_value().depth_stencil.depth };
        assert_eq!(depth, SHADOW_CLEAR_DEPTH);
        assert_eq!(SHADOW_CLEAR_DEPTH, 1.0);
    }
}
