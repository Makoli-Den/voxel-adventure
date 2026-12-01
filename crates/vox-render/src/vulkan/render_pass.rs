//! The render passes of a frame (decision 0021, point 2): the main pass (colour + depth) into
//! the swapchain image or, with post passes, into the offscreen scene image; the depth-only
//! shadow pass; and the colour-only post pass into a ping-pong image or the swapchain image.
//!
//! Each kind's variants differ only in load and store operations and layouts, and carry the
//! same dependencies, so they are compatible: one pipeline serves every variant of its kind.
//! The targets are shared by both frames in flight; each pass's start dependency waits for the
//! earlier frame's reads of what it writes, and its end dependency makes its writes visible to
//! the fragment (and vertex) shaders that sample them next.

use ash::vk;

use crate::RenderError;

/// The format of the shadow map: 16-bit depth, which Vulkan 1.0 can always render to and
/// sample.
pub const SHADOW_FORMAT: vk::Format = vk::Format::D16_UNORM;

/// Where a pass's colour image goes after the pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColorTarget {
    /// To the presentation engine: the last pass of the frame into a swapchain image.
    Present,
    /// To a later pass's fragment shader: the scene image or a ping-pong image.
    Sampled,
}

impl ColorTarget {
    /// The image layout at the end of the pass.
    fn final_layout(self) -> vk::ImageLayout {
        match self {
            Self::Present => vk::ImageLayout::PRESENT_SRC_KHR,
            Self::Sampled => vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
        }
    }
}

/// A render pass with one subpass.
pub struct RenderPass {
    device: ash::Device,
    handle: vk::RenderPass,
    /// The surface format the pass was built for; its colour images must use it.
    format: vk::SurfaceFormatKHR,
    /// The depth format the pass was built for; depth images must use it.
    depth_format: vk::Format,
}

impl RenderPass {
    /// The main pass into swapchain images of `format`, with depth images of `depth_format`.
    pub fn new(
        device: &ash::Device,
        format: vk::SurfaceFormatKHR,
        depth_format: vk::Format,
    ) -> Result<Self, RenderError> {
        Self::main(device, format, depth_format, ColorTarget::Present)
    }

    /// The main pass: colour cleared to the fog colour, depth cleared to the far plane. Into
    /// the swapchain image (`Present`; the depth is thrown away), or into the scene image
    /// (`Sampled`; the depth is kept, read-only, for post passes).
    pub fn main(
        device: &ash::Device,
        format: vk::SurfaceFormatKHR,
        depth_format: vk::Format,
        target: ColorTarget,
    ) -> Result<Self, RenderError> {
        let (depth_store, depth_final) = match target {
            ColorTarget::Present => (
                vk::AttachmentStoreOp::DONT_CARE,
                vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL,
            ),
            ColorTarget::Sampled => (
                vk::AttachmentStoreOp::STORE,
                vk::ImageLayout::DEPTH_STENCIL_READ_ONLY_OPTIMAL,
            ),
        };
        let attachments = [
            color_attachment(format.format, vk::AttachmentLoadOp::CLEAR, target),
            depth_attachment(depth_format, depth_store, depth_final),
        ];
        let color_refs = [color_ref()];
        let depth_ref = depth_ref(1);
        let subpasses = [vk::SubpassDescription::default()
            .pipeline_bind_point(vk::PipelineBindPoint::GRAPHICS)
            .color_attachments(&color_refs)
            .depth_stencil_attachment(&depth_ref)];
        let dependencies = [main_start_dependency(), end_dependency(main_writes())];
        Self::build(
            device,
            &attachments,
            &subpasses,
            &dependencies,
            format,
            depth_format,
        )
    }

    /// The shadow pass: [`SHADOW_FORMAT`] depth only, cleared to 1 (far from the sun), kept,
    /// and left ready for sampling.
    pub fn shadow(device: &ash::Device) -> Result<Self, RenderError> {
        let attachments = [depth_attachment(
            SHADOW_FORMAT,
            vk::AttachmentStoreOp::STORE,
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
        )];
        let depth_ref = depth_ref(0);
        let subpasses = [vk::SubpassDescription::default()
            .pipeline_bind_point(vk::PipelineBindPoint::GRAPHICS)
            .depth_stencil_attachment(&depth_ref)];
        let writes = (
            vk::PipelineStageFlags::EARLY_FRAGMENT_TESTS
                | vk::PipelineStageFlags::LATE_FRAGMENT_TESTS,
            vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_READ
                | vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_WRITE,
        );
        let dependencies = [after_reads(writes), end_dependency(writes)];
        let no_color = vk::SurfaceFormatKHR::default();
        Self::build(
            device,
            &attachments,
            &subpasses,
            &dependencies,
            no_color,
            SHADOW_FORMAT,
        )
    }

    /// A post pass: colour only, every pixel overwritten (nothing loaded), into a ping-pong
    /// image (`Sampled`) or the swapchain image (`Present`).
    pub fn post(
        device: &ash::Device,
        format: vk::SurfaceFormatKHR,
        target: ColorTarget,
    ) -> Result<Self, RenderError> {
        let attachments = [color_attachment(
            format.format,
            vk::AttachmentLoadOp::DONT_CARE,
            target,
        )];
        let color_refs = [color_ref()];
        let subpasses = [vk::SubpassDescription::default()
            .pipeline_bind_point(vk::PipelineBindPoint::GRAPHICS)
            .color_attachments(&color_refs)];
        let writes = (
            vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
            vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
        );
        let dependencies = [after_reads(writes), end_dependency(writes)];
        let no_depth = vk::Format::UNDEFINED;
        Self::build(
            device,
            &attachments,
            &subpasses,
            &dependencies,
            format,
            no_depth,
        )
    }

    /// Creates the pass from its parts.
    fn build(
        device: &ash::Device,
        attachments: &[vk::AttachmentDescription],
        subpasses: &[vk::SubpassDescription],
        dependencies: &[vk::SubpassDependency],
        format: vk::SurfaceFormatKHR,
        depth_format: vk::Format,
    ) -> Result<Self, RenderError> {
        let create_info = vk::RenderPassCreateInfo::default()
            .attachments(attachments)
            .subpasses(subpasses)
            .dependencies(dependencies);
        // SAFETY: the device is alive and `create_info` with all arrays it points to
        // outlives the call. The subpass references only the given attachments, in the
        // layouts their usage allows.
        let handle = unsafe { device.create_render_pass(&create_info, None)? };
        Ok(Self {
            device: device.clone(),
            handle,
            format,
            depth_format,
        })
    }

    /// The raw render pass handle.
    pub fn handle(&self) -> vk::RenderPass {
        self.handle
    }

    /// The surface format colour images must have to be used with this pass.
    pub fn format(&self) -> vk::SurfaceFormatKHR {
        self.format
    }

    /// The format depth images must have to be used with this pass.
    pub fn depth_format(&self) -> vk::Format {
        self.depth_format
    }
}

impl Drop for RenderPass {
    fn drop(&mut self) {
        // SAFETY: the renderer waits for the device to go idle and destroys the
        // framebuffers and pipelines built on this pass first (field order of the owners).
        unsafe { self.device.destroy_render_pass(self.handle, None) };
    }
}

/// The colour attachment at index 0 in the colour-attachment layout.
fn color_ref() -> vk::AttachmentReference {
    vk::AttachmentReference {
        attachment: 0,
        layout: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
    }
}

/// The depth attachment at `index` in the depth-attachment layout.
fn depth_ref(index: u32) -> vk::AttachmentReference {
    vk::AttachmentReference {
        attachment: index,
        layout: vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL,
    }
}

/// A colour image of `format`, loaded by `load`, kept on store and handed on to `target`.
fn color_attachment(
    format: vk::Format,
    load: vk::AttachmentLoadOp,
    target: ColorTarget,
) -> vk::AttachmentDescription {
    vk::AttachmentDescription::default()
        .format(format)
        .samples(vk::SampleCountFlags::TYPE_1)
        .load_op(load)
        .store_op(vk::AttachmentStoreOp::STORE)
        .stencil_load_op(vk::AttachmentLoadOp::DONT_CARE)
        .stencil_store_op(vk::AttachmentStoreOp::DONT_CARE)
        // The previous contents are cleared or overwritten anyway.
        .initial_layout(vk::ImageLayout::UNDEFINED)
        .final_layout(target.final_layout())
}

/// A depth image of `format`, cleared on load, stored by `store` and left in `final_layout`.
fn depth_attachment(
    format: vk::Format,
    store: vk::AttachmentStoreOp,
    final_layout: vk::ImageLayout,
) -> vk::AttachmentDescription {
    vk::AttachmentDescription::default()
        .format(format)
        .samples(vk::SampleCountFlags::TYPE_1)
        .load_op(vk::AttachmentLoadOp::CLEAR)
        .store_op(store)
        .stencil_load_op(vk::AttachmentLoadOp::DONT_CARE)
        .stencil_store_op(vk::AttachmentStoreOp::DONT_CARE)
        .initial_layout(vk::ImageLayout::UNDEFINED)
        .final_layout(final_layout)
}

/// The stages and accesses with which the main pass writes its images.
fn main_writes() -> (vk::PipelineStageFlags, vk::AccessFlags) {
    (
        vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT
            | vk::PipelineStageFlags::EARLY_FRAGMENT_TESTS
            | vk::PipelineStageFlags::LATE_FRAGMENT_TESTS,
        vk::AccessFlags::COLOR_ATTACHMENT_WRITE
            | vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_READ
            | vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_WRITE,
    )
}

/// Orders the start of the main pass after the work it must not overlap with.
///
/// Colour: the submit waits on the "image available" semaphore at the colour output stage.
/// Without this dependency the implicit layout transition could run at the top of the pipe,
/// before the presentation engine has released the image.
///
/// Depth and the scene image: one of each is shared by all frames in flight. Their clear must
/// wait until the previous frame's depth tests finished writing the depth (late fragment tests
/// at the latest) and its post passes finished sampling both (fragment shader).
fn main_start_dependency() -> vk::SubpassDependency {
    let (writes, accesses) = main_writes();
    vk::SubpassDependency {
        src_subpass: vk::SUBPASS_EXTERNAL,
        dst_subpass: 0,
        src_stage_mask: writes | vk::PipelineStageFlags::FRAGMENT_SHADER,
        dst_stage_mask: writes,
        src_access_mask: vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_WRITE,
        dst_access_mask: accesses,
        dependency_flags: vk::DependencyFlags::empty(),
    }
}

/// Orders the start of a pass that writes with `(stages, accesses)` after the earlier
/// frame's writes with the same stages and after every shader that sampled its image.
fn after_reads(
    (stages, accesses): (vk::PipelineStageFlags, vk::AccessFlags),
) -> vk::SubpassDependency {
    vk::SubpassDependency {
        src_subpass: vk::SUBPASS_EXTERNAL,
        dst_subpass: 0,
        src_stage_mask: stages | shader_reads(),
        dst_stage_mask: stages,
        src_access_mask: vk::AccessFlags::empty(),
        dst_access_mask: accesses,
        dependency_flags: vk::DependencyFlags::empty(),
    }
}

/// Makes the pass's writes with `(stages, accesses)` visible to the shaders that sample its
/// images afterwards. The presentation of a swapchain image waits on its semaphore instead.
fn end_dependency(
    (stages, accesses): (vk::PipelineStageFlags, vk::AccessFlags),
) -> vk::SubpassDependency {
    vk::SubpassDependency {
        src_subpass: 0,
        dst_subpass: vk::SUBPASS_EXTERNAL,
        src_stage_mask: stages,
        dst_stage_mask: shader_reads(),
        src_access_mask: accesses
            & (vk::AccessFlags::COLOR_ATTACHMENT_WRITE
                | vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_WRITE),
        dst_access_mask: vk::AccessFlags::SHADER_READ,
        dependency_flags: vk::DependencyFlags::empty(),
    }
}

/// The stages that sample pass outputs: vertex (an additive stage reading the shadow map) and
/// fragment shaders.
fn shader_reads() -> vk::PipelineStageFlags {
    vk::PipelineStageFlags::VERTEX_SHADER | vk::PipelineStageFlags::FRAGMENT_SHADER
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_main_pass_waits_for_the_previous_frame_s_samples_of_its_targets() {
        let start = main_start_dependency();
        assert!(
            start
                .src_stage_mask
                .contains(vk::PipelineStageFlags::FRAGMENT_SHADER)
        );
        assert!(
            start
                .src_stage_mask
                .contains(vk::PipelineStageFlags::LATE_FRAGMENT_TESTS)
        );
        assert!(
            start
                .dst_stage_mask
                .contains(vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT)
        );
    }

    #[test]
    fn pass_outputs_are_visible_to_the_shaders_that_sample_them() {
        let end = end_dependency(main_writes());
        assert_eq!(end.dst_subpass, vk::SUBPASS_EXTERNAL);
        assert_eq!(end.dst_access_mask, vk::AccessFlags::SHADER_READ);
        assert!(
            end.dst_stage_mask
                .contains(vk::PipelineStageFlags::VERTEX_SHADER)
        );
        assert!(
            !end.src_access_mask
                .contains(vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_READ)
        );
    }

    #[test]
    fn colour_goes_to_presentation_or_to_sampling() {
        assert_eq!(
            ColorTarget::Present.final_layout(),
            vk::ImageLayout::PRESENT_SRC_KHR
        );
        assert_eq!(
            ColorTarget::Sampled.final_layout(),
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL
        );
    }
}
